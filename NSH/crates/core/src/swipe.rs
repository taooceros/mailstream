//! Unified trackpad two-finger horizontal swipe and mouse/touch drag gesture system for NSH,
//! mirroring `GPUI/src/swipe.rs` and driving NSH 0.8.1's native 120Hz `AnimatedValue` + `Spring`
//! animation graph.
//!
//! Covers:
//! - Trackpad two-finger horizontal swipes (`on_wheel`, honoring macOS
//!   `AppleEnableSwipeNavigateWithScrolls` and `com.apple.swipescrolldirection`, locking only when
//!   horizontal movement exceeds `1.5x` vertical past `SWIPE_DECISION`, releasing on idle with
//!   1/3-width or flick velocity settlement, and swallowing trailing momentum).
//! - Mouse/touch horizontal drags (`pan_values` + `PanActivation` on the native UI thread, leaving
//!   vertical scrolls, text selection, inputs, and buttons untouched).
//! - Reusable wrappers:
//!   - [`swipe_back_page`]: Reader, Smart Bundle overlay, Search view, Chat timeline, Calendar detail.
//!   - [`compact_drawer_overlay`] & [`compact_drawer_edge`]: narrow-viewport slide-over sidebar drawer.
//!   - [`swipeable_row`]: inbox row horizontal swipe actions (Read/Unread, Star, Archive, Trash + Undo).

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    rc::Rc,
    sync::{
        Arc, LazyLock, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

#[cfg(target_os = "macos")]
use std::process::Command;

use nsh_core::{
    PanActivation, PanDirection, WheelDelta, WheelEvent,
    element::{AnimatedValue, PanEvent, Spring},
    prelude::*,
};
use tokio::sync::mpsc;

use crate::design::{Colors, icon, icons, popover_shadow};
use crate::store;

/// Window width below which NSH switches to compact single-pane + slide-over drawer layout.
pub const COMPACT_WIDTH: f32 = 680.0;
/// Compact slide-over navigation drawer width in logical points.
pub const DRAWER_WIDTH: f32 = 220.0;
/// Distance from the left window edge where a rightward swipe can pull out the compact drawer.
pub const DRAWER_EDGE_SLOP: f32 = 48.0;

/// Movement it takes to tell a sideways trackpad swipe from a scroll.
const SWIPE_DECISION: f32 = 6.0;
/// Movement before a mouse drag locks horizontally.
const MOUSE_DRAG_SLOP: f32 = 6.0;
/// How much more sideways than vertical the initial movement must be to claim the gesture.
const SIDEWAYS: f32 = 1.5;
/// A pointer resting this long before lifting flicks nothing.
const STILL: Duration = Duration::from_millis(100);
/// Trailing window over which release velocity is measured.
const VELOCITY_WINDOW: Duration = Duration::from_millis(60);
/// Events arriving closer than this coalesce into one velocity sample.
const MIN_SAMPLE_DT: Duration = Duration::from_millis(1);
/// Minimum time span across samples needed to compute a release velocity.
const MIN_VELOCITY_SPAN: Duration = Duration::from_millis(4);
/// Quiet interval after which a phase-less trackpad wheel stream settles as released.
const WHEEL_IDLE: Duration = Duration::from_millis(105);
/// Cooldown after a trackpad swipe settles during which trailing momentum deltas are swallowed.
const COAST_COOLDOWN: Duration = Duration::from_millis(420);

/// Horizontal distance required to trigger a standard row swipe action.
const ROW_ACTION_THRESHOLD: f32 = 72.0;
/// Horizontal distance required to escalate to the secondary (deep) row swipe action.
const ROW_DEEP_THRESHOLD: f32 = 165.0;
/// Minimum velocity (pt/s) for a brisk row flick to commit an action.
const ROW_FLICK_VELOCITY: f32 = 450.0;
/// Minimum distance (pt) required alongside a brisk row flick.
const ROW_FLICK_DISTANCE: f32 = 24.0;
/// Maximum horizontal travel for a swipeable list row.
const ROW_MAX_DRAG: f32 = 220.0;

/// Critically damped page spring matching `GPUI::design::motion::PAGE` (300 ms response).
pub fn page_spring(velocity: Option<f32>) -> Spring {
    let mut s = Spring::new(300.0).damping_ratio(1.0);
    s.velocity = velocity;
    s
}

/// Snappy critically damped spring for dismissing a page off-screen (220 ms response):
/// carries release velocity naturally while clearing the viewport edge in ~160–260 ms.
pub fn dismiss_spring(velocity: Option<f32>) -> Spring {
    let mut s = Spring::new(220.0).damping_ratio(1.0);
    s.velocity = velocity;
    s
}

/// Critically damped drawer spring matching `GPUI::design::motion::DRAWER` (280 ms response).
pub fn drawer_spring(velocity: Option<f32>) -> Spring {
    let mut s = Spring::new(280.0).damping_ratio(1.0);
    s.velocity = velocity;
    s
}

/// Snappy spring for conversation row swipe snap-back / dismissal.
pub fn row_spring(velocity: Option<f32>) -> Spring {
    let mut s = Spring::new(240.0).damping_ratio(0.95);
    s.velocity = velocity;
    s
}

/// Computes when a critically damped spring (`response_ms`) moving from `from` to `to` with
/// initial `velocity` (pt/s) visually clears the edge: either crossing `to` (fast flick) or
/// coming within `4.0 pt` of `to` (already past the island's rounded rim).
///
/// NSH's `AnimationEnd` waits for `REST_DISPLACEMENT = 0.001` & `REST_VELOCITY = 0.001` (~900–1100ms
/// for a 600pt page slide, ~700ms AFTER the page is already off-screen). Closing at visual arrival
/// makes page/drawer dismissal feel immediate (~140–260ms) while the native 120Hz spring glides smoothly.
pub fn spring_dismiss_duration(from: f32, to: f32, velocity: f32, response_ms: f32) -> Duration {
    let x0 = from - to;
    if x0.abs() <= 4.0 {
        return Duration::from_millis(16);
    }
    let response_s = (response_ms / 1000.0).max(0.05);
    let omega = std::f32::consts::TAU / response_s;
    let v0 = if velocity.is_finite() { velocity } else { 0.0 };
    let c2 = v0 + omega * x0;
    const STEP_S: f32 = 0.004;
    const MAX_S: f32 = 0.28;
    let mut t = STEP_S;
    while t < MAX_S {
        let decay = (-omega * t).exp();
        let x = (x0 + c2 * t) * decay;
        // Arrived once it crosses `to` (fast flick) or is within 4pt of clearing the viewport edge.
        if x * x0 <= 0.0 || x.abs() <= 4.0 {
            return Duration::from_secs_f32(t.max(0.04));
        }
        t += STEP_S;
    }
    Duration::from_secs_f32(MAX_S)
}

/// Live swipe lifecycle reported by [`swipe_back_page_with_progress`] so wide split layouts
/// (e.g. `mail_workspace`) can expand the underlying Inbox immediately without per-frame reflow.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SwipeProgress {
    /// Resting in place (`offset == 0`).
    Idle,
    /// Actively dragged/swiped by trackpad or mouse.
    Dragging(f32),
    /// Released past threshold or flicked: gliding off-screen to dismiss.
    Dismissing,
}
/// Result of feeding one input sample to [`BackSwipe`] or [`MouseDrag`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    /// Not a swipe: let the event pass through untouched (e.g. vertical scroll).
    Pass,
    /// Part of a swipe with no visual update (e.g. trailing momentum after release).
    Consume,
    /// Actively tracking 1:1 with the pointer at `offset` logical points (positive = right).
    Drag(f32),
    /// Fingers lifted or button released with `velocity` in points/sec (positive = right).
    Release { offset: f32, velocity: f32 },
    /// Gesture cancelled: spring back from `offset`.
    Cancel(f32),
}

/// Explicit phase for unit testing and phase-aware trackpad feeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwipePhase {
    Started,
    Moved,
    Ended,
    Cancelled,
}

/// macOS AppKit trackpad scroll / momentum phase mapped from `NSEventPhase`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackpadPhase {
    MayBegin,
    Began,
    Changed,
    Ended,
    Cancelled,
    None,
}

/// One precise scroll-wheel sample from a macOS trackpad or Magic Mouse.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackpadScroll {
    pub phase: TrackpadPhase,
    pub momentum: TrackpadPhase,
    /// Raw AppKit `scrollingDeltaX` / `scrollingDeltaY` in logical points.
    pub raw_dx: f32,
    pub raw_dy: f32,
    /// Live `NSEvent::isDirectionInvertedFromDevice()` (`true` = Natural Scrolling ON).
    pub natural: bool,
    pub timestamp: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Idle,
    Undecided,
    Ignoring,
    Tracking,
    /// After release: swallows trailing trackpad momentum events so the flick never scrolls
    /// whatever sits underneath or starts a second swipe.
    Coasting,
}

/// Shared horizontal gesture state machine ported from `GPUI/src/swipe.rs`.
struct Gesture {
    state: State,
    decision: f32,
    offset: f32,
    direction: f32,
    allowed_dir: f32,
    bounds: Option<(f32, f32)>,
    /// When true, once the gesture locks to a direction (+1 or -1), `offset` cannot cross back
    /// past `0.0` to the opposite side (matching `GPUI/src/swipe.rs` for page back-swipes).
    lock_side: bool,
    travel: (f32, f32),
    samples: VecDeque<(Instant, f32)>,
    last: Instant,
    coast_until: Option<Instant>,
}

impl Gesture {
    fn new(decision: f32) -> Self {
        Self {
            state: State::Idle,
            decision,
            offset: 0.0,
            direction: 1.0,
            allowed_dir: 0.0,
            bounds: None,
            lock_side: false,
            travel: (0.0, 0.0),
            samples: VecDeque::new(),
            last: Instant::now(),
            coast_until: None,
        }
    }

    fn start_bounded(
        &mut self,
        can_start: bool,
        allowed_dir: f32,
        bounds: Option<(f32, f32)>,
        lock_side: bool,
        now: Instant,
    ) {
        self.state = if can_start {
            State::Undecided
        } else {
            State::Ignoring
        };
        self.offset = 0.0;
        self.allowed_dir = allowed_dir;
        self.bounds = bounds;
        self.lock_side = lock_side;
        self.travel = (0.0, 0.0);
        self.samples.clear();
        self.last = now;
        self.coast_until = None;
    }

    fn cancel(&mut self) -> Step {
        let tracking = self.state == State::Tracking;
        self.state = State::Idle;
        self.samples.clear();
        self.coast_until = None;
        if tracking {
            Step::Cancel(self.offset)
        } else {
            Step::Pass
        }
    }

    fn record_sample(&mut self, now: Instant, offset: f32) {
        if let Some(back) = self.samples.back_mut()
            && now.saturating_duration_since(back.0) < MIN_SAMPLE_DT
        {
            *back = (now, offset);
        } else {
            self.samples.push_back((now, offset));
        }
        while self.samples.len() > 2
            && self
                .samples
                .get(1)
                .is_some_and(|&(next, _)| now.saturating_duration_since(next) > VELOCITY_WINDOW)
        {
            self.samples.pop_front();
        }
    }

    fn velocity(&self, now: Instant) -> f32 {
        if now.saturating_duration_since(self.last) > STILL {
            return 0.0;
        }
        let Some(&(newest_t, newest_x)) = self.samples.back() else {
            return 0.0;
        };
        let mut oldest = (newest_t, newest_x);
        let mut prev_t = newest_t;
        for &(t, x) in self.samples.iter().rev().skip(1) {
            if newest_t.saturating_duration_since(t) > VELOCITY_WINDOW
                || prev_t.saturating_duration_since(t) > STILL
            {
                break;
            }
            oldest = (t, x);
            prev_t = t;
        }
        let span = newest_t.saturating_duration_since(oldest.0);
        if span < MIN_VELOCITY_SPAN {
            return 0.0;
        }
        (newest_x - oldest.1) / span.as_secs_f32()
    }

    fn moved(&mut self, dx: f32, dy: f32, now: Instant) -> Step {
        match self.state {
            State::Idle | State::Ignoring => Step::Pass,
            State::Coasting => {
                self.last = now;
                Step::Consume
            }
            State::Undecided => {
                self.travel.0 += dx;
                self.travel.1 += dy;
                self.last = now;
                if self.travel.0.hypot(self.travel.1) <= self.decision {
                    return Step::Pass;
                }
                if self.travel.0.abs() <= self.travel.1.abs() * SIDEWAYS
                    || (self.allowed_dir != 0.0 && self.travel.0 * self.allowed_dir <= 0.0)
                {
                    self.state = State::Ignoring;
                    return Step::Pass;
                }
                self.state = State::Tracking;
                self.direction = if self.travel.0 > 0.0 { 1.0 } else { -1.0 };
                self.offset = self.clamp_offset(self.travel.0);
                self.samples.clear();
                self.samples.push_back((now, self.offset));
                Step::Drag(self.offset)
            }
            State::Tracking => {
                self.last = now;
                self.offset = self.clamp_offset(self.offset + dx);
                self.record_sample(now, self.offset);
                Step::Drag(self.offset)
            }
        }
    }

    fn clamp_offset(&self, offset: f32) -> f32 {
        let clamped = if self.lock_side || self.bounds.is_none() {
            self.direction * (self.direction * offset).max(0.0)
        } else {
            offset
        };
        match self.bounds {
            Some((min, max)) => clamped.clamp(min, max),
            None => clamped,
        }
    }

    fn lifted(&mut self, now: Instant, coast: bool) -> Step {
        self.lifted_at(now, now, coast)
    }

    /// Idle-timeout release for phase-less wheel streams: evaluates velocity as of the last
    /// received motion sample (`self.last`), avoiding `WHEEL_IDLE > STILL` zeroing flick speed.
    fn lifted_idle(&mut self, now: Instant, coast: bool) -> Step {
        let velocity_at = self.last;
        self.lifted_at(velocity_at, now, coast)
    }

    fn lifted_at(&mut self, velocity_at: Instant, coast_from: Instant, coast: bool) -> Step {
        match self.state {
            State::Tracking => {
                self.state = if coast { State::Coasting } else { State::Idle };
                self.coast_until = coast.then(|| coast_from + COAST_COOLDOWN);
                self.last = coast_from;
                let velocity = self.velocity(velocity_at);
                self.samples.clear();
                Step::Release {
                    offset: self.offset,
                    velocity,
                }
            }
            State::Coasting => {
                self.state = State::Idle;
                self.coast_until = None;
                Step::Consume
            }
            State::Idle | State::Undecided | State::Ignoring => {
                self.state = State::Idle;
                self.coast_until = None;
                Step::Pass
            }
        }
    }
}

/// System trackpad swipe settings read once off the main thread (`AppleEnableSwipeNavigateWithScrolls`
/// and `com.apple.swipescrolldirection`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preferences {
    /// "Swipe between pages" with two fingers is enabled.
    pub enabled: bool,
    /// Natural scrolling: content follows fingers (`true` by default on macOS).
    pub natural: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            enabled: true,
            natural: true,
        }
    }
}

impl Preferences {
    /// Reads macOS global trackpad defaults (blocking; call off the main thread).
    #[cfg(target_os = "macos")]
    pub fn read() -> Self {
        let flag = |key: &str| {
            Command::new("/usr/bin/defaults")
                .args(["read", "-g", key])
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).trim() != "0")
                .unwrap_or(true)
        };
        Self {
            enabled: flag("AppleEnableSwipeNavigateWithScrolls"),
            natural: flag("com.apple.swipescrolldirection"),
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn read() -> Self {
        Self::default()
    }
}

static PREFS: OnceLock<Preferences> = OnceLock::new();

/// Warms macOS trackpad preferences on a background thread so the UI thread never shells out.
pub fn prefetch_preferences() {
    if PREFS.get().is_some() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("nsh-swipe-prefs".into())
        .spawn(|| {
            let _ = PREFS.get_or_init(Preferences::read);
        });
}

/// Returns cached trackpad preferences (defaults to enabled + natural until the background read finishes).
pub fn preferences() -> Preferences {
    PREFS.get().copied().unwrap_or_default()
}

/// Two-finger trackpad horizontal swipe recognizer supporting both phase-driven events and
/// NSH's continuous [`WheelEvent`] streams.
pub struct BackSwipe {
    gesture: RefCell<Gesture>,
    pub preferences: Preferences,
}

impl Default for BackSwipe {
    fn default() -> Self {
        Self::with_preferences(preferences())
    }
}

impl BackSwipe {
    pub fn with_preferences(preferences: Preferences) -> Self {
        Self {
            gesture: RefCell::new(Gesture::new(SWIPE_DECISION)),
            preferences,
        }
    }

    /// Feeds an explicit phase-driven trackpad event (`dx` in raw content-delta direction,
    /// positive when fingers move right under natural scrolling).
    pub fn step_bounded(
        &self,
        phase: SwipePhase,
        raw_dx: f32,
        dy: f32,
        now: Instant,
        can_start: bool,
        allowed_dir: f32,
        bounds: Option<(f32, f32)>,
    ) -> Step {
        let dx = if self.preferences.natural {
            raw_dx
        } else {
            -raw_dx
        };
        let mut gesture = self.gesture.borrow_mut();
        match phase {
            SwipePhase::Started => {
                gesture.start_bounded(
                    can_start && self.preferences.enabled,
                    allowed_dir,
                    bounds,
                    false,
                    now,
                );
                Step::Pass
            }
            SwipePhase::Cancelled => gesture.cancel(),
            SwipePhase::Moved => gesture.moved(dx, dy, now),
            SwipePhase::Ended => gesture.lifted(now, true),
        }
    }

    /// Feeds a real macOS AppKit trackpad `NSEvent` sample carrying both `phase` and
    /// `momentumPhase`, plus live `isDirectionInvertedFromDevice()`.
    pub fn feed_trackpad(
        &self,
        sample: TrackpadScroll,
        can_start: bool,
        allowed_dir: f32,
        bounds: Option<(f32, f32)>,
        lock_side: bool,
    ) -> Step {
        let dx = if sample.natural {
            sample.raw_dx
        } else {
            -sample.raw_dx
        };
        let dy = sample.raw_dy;

        if sample.momentum != TrackpadPhase::None {
            let mut gesture = self.gesture.borrow_mut();
            if gesture.state != State::Coasting {
                return Step::Pass;
            }
            if matches!(
                sample.momentum,
                TrackpadPhase::Ended | TrackpadPhase::Cancelled
            ) {
                gesture.state = State::Idle;
                gesture.coast_until = None;
            }
            return Step::Consume;
        }

        match sample.phase {
            TrackpadPhase::MayBegin => {
                let mut gesture = self.gesture.borrow_mut();
                gesture.start_bounded(
                    can_start && self.preferences.enabled,
                    allowed_dir,
                    bounds,
                    lock_side,
                    sample.timestamp,
                );
                Step::Pass
            }
            TrackpadPhase::Began => {
                let mut gesture = self.gesture.borrow_mut();
                gesture.start_bounded(
                    can_start && self.preferences.enabled,
                    allowed_dir,
                    bounds,
                    lock_side,
                    sample.timestamp,
                );
                if dx != 0.0 || dy != 0.0 {
                    gesture.moved(dx, dy, sample.timestamp)
                } else {
                    Step::Pass
                }
            }
            TrackpadPhase::Changed => {
                let mut gesture = self.gesture.borrow_mut();
                gesture.moved(dx, dy, sample.timestamp)
            }
            TrackpadPhase::Ended => {
                let mut gesture = self.gesture.borrow_mut();
                if gesture.state == State::Tracking && (dx != 0.0 || dy != 0.0) {
                    let _ = gesture.moved(dx, dy, sample.timestamp);
                }
                gesture.lifted(sample.timestamp, true)
            }
            TrackpadPhase::Cancelled => {
                let mut gesture = self.gesture.borrow_mut();
                gesture.cancel()
            }
            TrackpadPhase::None => self.feed_stream_delta(
                dx,
                dy,
                sample.timestamp,
                can_start,
                allowed_dir,
                bounds,
                lock_side,
            ),
        }
    }

    /// Whether the recognizer is currently in `Coasting` (swallowing post-release momentum).
    pub fn is_coasting(&self) -> bool {
        self.gesture.borrow().state == State::Coasting
    }

    /// Whether the recognizer is actively tracking a horizontal swipe.
    pub fn is_tracking(&self) -> bool {
        self.gesture.borrow().state == State::Tracking
    }

    /// Feeds an NSH [`WheelEvent`] from `on_wheel` (used on non-macOS and headless tests).
    ///
    /// NSH's macOS backend negates AppKit's `scrollingDeltaX` so `WheelDelta::Points.x` moves the
    /// scroll offset (`< 0` when fingers move right with natural scrolling on). Mouse wheels emit
    /// `WheelDelta::Lines` and always pass through.
    pub fn feed_wheel(
        &self,
        event: &WheelEvent,
        now: Instant,
        can_start: bool,
        allowed_dir: f32,
        bounds: Option<(f32, f32)>,
    ) -> Step {
        self.feed_wheel_with_lock(event, now, can_start, allowed_dir, bounds, false)
    }

    fn feed_wheel_with_lock(
        &self,
        event: &WheelEvent,
        now: Instant,
        can_start: bool,
        allowed_dir: f32,
        bounds: Option<(f32, f32)>,
        lock_side: bool,
    ) -> Step {
        let WheelDelta::Points(delta) = event.delta else {
            return Step::Pass;
        };
        // Convert scroll-offset delta into finger movement (positive = fingers moved right).
        let dx = if self.preferences.natural {
            -delta.x.0
        } else {
            delta.x.0
        };
        let dy = -delta.y.0;
        self.feed_stream_delta(dx, dy, now, can_start, allowed_dir, bounds, lock_side)
    }

    fn feed_stream_delta(
        &self,
        dx: f32,
        dy: f32,
        now: Instant,
        can_start: bool,
        allowed_dir: f32,
        bounds: Option<(f32, f32)>,
        lock_side: bool,
    ) -> Step {
        let mut gesture = self.gesture.borrow_mut();

        // Expire coasting once momentum has paused past WHEEL_IDLE or COAST_COOLDOWN elapsed.
        if gesture.state == State::Coasting {
            let gap = now.saturating_duration_since(gesture.last);
            let expired = gesture.coast_until.is_some_and(|until| now >= until);
            if gap > WHEEL_IDLE || expired {
                gesture.state = State::Idle;
                gesture.coast_until = None;
            } else {
                gesture.last = now;
                return Step::Consume;
            }
        }

        // If a previous stream stopped quietly (e.g. Ignored vertical scroll), start fresh.
        if matches!(gesture.state, State::Ignoring | State::Undecided)
            && now.saturating_duration_since(gesture.last) > WHEEL_IDLE
        {
            gesture.state = State::Idle;
        }

        if gesture.state == State::Idle {
            gesture.start_bounded(
                can_start && self.preferences.enabled,
                allowed_dir,
                bounds,
                lock_side,
                now,
            );
        }

        gesture.moved(dx, dy, now)
    }

    /// Called when no further `WheelEvent` arrived within [`WHEEL_IDLE`]: settles any active
    /// tracking gesture (preserving flick velocity as of the last movement sample) and enters
    /// coasting to swallow trailing momentum.
    pub fn idle_release(&self, now: Instant) -> Step {
        let mut gesture = self.gesture.borrow_mut();
        gesture.lifted_idle(now, true)
    }

    /// Resets the gesture state machine immediately (e.g. when a mouse drag takes over).
    pub fn reset(&self) {
        let mut gesture = self.gesture.borrow_mut();
        gesture.state = State::Idle;
        gesture.samples.clear();
        gesture.coast_until = None;
    }
}

/// Mouse horizontal drag state machine matching `GPUI/src/swipe.rs::MouseDrag`.
pub struct MouseDrag {
    gesture: Gesture,
    at: Option<(f32, f32)>,
}

impl Default for MouseDrag {
    fn default() -> Self {
        Self {
            gesture: Gesture::new(MOUSE_DRAG_SLOP),
            at: None,
        }
    }
}

impl MouseDrag {
    pub fn press(&mut self, at: (f32, f32), can_start: bool, now: Instant) {
        self.press_bounded(at, can_start, 0.0, None, now);
    }

    pub fn press_bounded(
        &mut self,
        at: (f32, f32),
        can_start: bool,
        allowed_dir: f32,
        bounds: Option<(f32, f32)>,
        now: Instant,
    ) {
        self.gesture
            .start_bounded(can_start, allowed_dir, bounds, false, now);
        self.at = Some(at);
    }

    pub fn move_to(&mut self, at: (f32, f32), held: bool, now: Instant) -> Step {
        let Some(last) = self.at else {
            return Step::Pass;
        };
        if !held {
            self.at = None;
            return self.gesture.lifted(now, false);
        }
        self.at = Some(at);
        self.gesture.moved(at.0 - last.0, at.1 - last.1, now)
    }

    pub fn release(&mut self, now: Instant) -> Step {
        if self.at.take().is_none() {
            return Step::Pass;
        }
        self.gesture.lifted(now, false)
    }
}

/// Where a released page `width` wide settles: past 1/3 of its width, or flicked onward
/// (`velocity > 400 pt/s` with `distance > 20 pt`), dismisses off that edge; otherwise springs
/// back to `0.0`. Returns `(dismiss, target_offset)`.
pub fn settle(offset: f32, velocity: f32, width: f32) -> (bool, f32) {
    let width = width.max(1.0);
    let distance = offset.abs();
    let onward = if offset < 0.0 { -velocity } else { velocity };
    let back = distance > width / 3.0 || (onward > 400.0 && distance > 20.0);
    let target = if !back {
        0.0
    } else if offset < 0.0 {
        -width
    } else {
        width
    };
    (back, target)
}

/// Decides whether releasing a dragged compact navigation drawer at `offset` (`[-width, 0.0]`)
/// with `velocity` (pt/s, positive = right/open) settles open (`true`) or closed (`false`).
pub fn drawer_settle(offset: f32, velocity: f32, width: f32, started_open: bool) -> bool {
    let width = width.max(1.0);
    let offset = offset.clamp(-width, 0.0);
    let visible = width + offset;
    if velocity > 400.0 && visible > 20.0 {
        return true;
    }
    if velocity < -400.0 && -offset > 20.0 {
        return false;
    }
    if started_open {
        -offset <= width / 3.0
    } else {
        visible > width / 3.0
    }
}

/// Outcome decided when a swipeable inbox row is released.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowSwipeDecision {
    None,
    ToggleRead,
    ToggleStar,
    Archive,
    Trash,
}

/// Pure threshold evaluator for conversation row horizontal swipe actions.
pub fn settle_row_swipe(offset: f32, velocity: f32, can_archive: bool) -> RowSwipeDecision {
    if offset > ROW_DEEP_THRESHOLD {
        return RowSwipeDecision::ToggleStar;
    }
    if offset > ROW_ACTION_THRESHOLD
        || (velocity > ROW_FLICK_VELOCITY && offset > ROW_FLICK_DISTANCE)
    {
        return RowSwipeDecision::ToggleRead;
    }
    if offset < -ROW_DEEP_THRESHOLD {
        return RowSwipeDecision::Trash;
    }
    if offset < -ROW_ACTION_THRESHOLD
        || (velocity < -ROW_FLICK_VELOCITY && offset < -ROW_FLICK_DISTANCE)
    {
        return if can_archive {
            RowSwipeDecision::Archive
        } else {
            RowSwipeDecision::Trash
        };
    }
    RowSwipeDecision::None
}

// MARK: - Compact Drawer Global State (private to `swipe.rs`, zero changes needed in `store.rs`)

#[derive(Clone)]
struct DrawerState {
    /// Mounted & visible (open, opening, dragging, or animating closed).
    visible: Signal<bool>,
    /// Actively being dragged from the left edge so the edge strip stays mounted through release.
    edge_dragging: Signal<bool>,
    /// Native animated horizontal position in `[-DRAWER_WIDTH, 0.0]`.
    x: AnimatedValue,
    /// Monotonic generation counter to cancel stale close completions.
    epoch: Signal<u64>,
}

impl Default for DrawerState {
    fn default() -> Self {
        Self {
            visible: signal(false),
            edge_dragging: signal(false),
            x: animated_value(-DRAWER_WIDTH),
            epoch: signal(0),
        }
    }
}

fn drawer_state() -> DrawerState {
    global::<DrawerState>().get_untracked()
}

/// Whether the compact slide-over navigation drawer is currently visible.
pub fn is_compact_drawer_open() -> bool {
    drawer_state().visible.get_untracked()
}

/// Opens the compact slide-over navigation drawer with a 120Hz spring.
pub fn open_compact_drawer() {
    let d = drawer_state();
    let was_visible = d.visible.get_untracked();
    d.epoch.update(|g| *g = g.wrapping_add(1));
    if !was_visible {
        d.x.set(-DRAWER_WIDTH);
        d.visible.set(true);
    }
    let _ = d.x.spring(0.0, drawer_spring(None));
}

/// Closes the compact slide-over navigation drawer with a 120Hz spring.
pub fn close_compact_drawer() {
    let d = drawer_state();
    if !d.visible.get_untracked() {
        return;
    }
    let next_epoch = d.epoch.get_untracked().wrapping_add(1);
    d.epoch.set(next_epoch);
    let _ = d.x.spring(-DRAWER_WIDTH, drawer_spring(None));
    let wait = spring_dismiss_duration(0.0, -DRAWER_WIDTH, 0.0, 280.0);
    spawn(async move {
        timer(wait).await;
        if d.epoch.get_untracked() == next_epoch {
            d.x.stop();
            d.visible.set(false);
        }
    });
}

/// Toggles the compact slide-over navigation drawer.
pub fn toggle_compact_drawer() {
    if is_compact_drawer_open() {
        close_compact_drawer();
    } else {
        open_compact_drawer();
    }
}

fn settle_drawer_animation(d: DrawerState, pos: f32, velocity: f32, started_open: bool) {
    let next_epoch = d.epoch.get_untracked().wrapping_add(1);
    d.epoch.set(next_epoch);
    if drawer_settle(pos, velocity, DRAWER_WIDTH, started_open) {
        d.visible.set(true);
        let _ = d.x.spring(0.0, drawer_spring(Some(velocity)));
    } else {
        let _ = d.x.spring(-DRAWER_WIDTH, drawer_spring(Some(velocity)));
        let wait = spring_dismiss_duration(pos, -DRAWER_WIDTH, velocity, 280.0);
        spawn(async move {
            timer(wait).await;
            if d.epoch.get_untracked() == next_epoch {
                d.x.stop();
                d.visible.set(false);
            }
        });
    }
}

// MARK: - Cross-Thread Trackpad Target Registry (macOS native NSEvent monitor <-> NSH engine)

static MACOS_MONITOR_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Whether the native macOS AppKit `NSEvent` local scroll-wheel monitor is installed.
///
/// When active (real macOS app runs), `NSH` captures raw two-finger trackpad gestures with full
/// `NSEvent.phase` / `NSEvent.momentumPhase` / `isDirectionInvertedFromDevice` fidelity directly
/// before AppKit's responder chain and disables `.on_wheel(...)` on swipe wrappers so
/// `nsh-platform-macos`'s `WheelLatch` never hijacks vertical scrolling.
pub fn macos_monitor_active() -> bool {
    MACOS_MONITOR_ACTIVE.load(Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SwipeKind {
    Page,
    DrawerOpen,
    DrawerEdge,
    Row,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum TrackpadCommand {
    Drag(f32),
    Release { offset: f32, velocity: f32 },
    Cancel,
}

#[derive(Clone)]
struct TargetHandle {
    id: u64,
    view_id: String,
    kind: SwipeKind,
    enabled: Arc<AtomicBool>,
    width: Arc<AtomicU32>,
    tx: mpsc::UnboundedSender<TrackpadCommand>,
}

impl TargetHandle {
    fn width(&self) -> f32 {
        f32::from_bits(self.width.load(Ordering::Relaxed)).max(1.0)
    }

    fn set_width(&self, w: f32) {
        if w.is_finite() && w > 1.0 {
            self.width.store(w.to_bits(), Ordering::Relaxed);
        }
    }
}

#[derive(Default)]
struct SwipeRegistry {
    targets: HashMap<u64, TargetHandle>,
}

static NEXT_TARGET_ID: AtomicU64 = AtomicU64::new(1);
static SWIPE_REGISTRY: LazyLock<Mutex<SwipeRegistry>> =
    LazyLock::new(|| Mutex::new(SwipeRegistry::default()));

fn register_trackpad_target(
    view_id: String,
    kind: SwipeKind,
    initial_width: f32,
    enabled_fn: impl Fn() -> bool + 'static,
    mut on_cmd: impl FnMut(TrackpadCommand) + 'static,
) -> Arc<AtomicU32> {
    let width_bits = Arc::new(AtomicU32::new(initial_width.max(1.0).to_bits()));
    if !macos_monitor_active() {
        let _ = (&view_id, kind, &enabled_fn, &mut on_cmd);
        return width_bits;
    }
    let id = NEXT_TARGET_ID.fetch_add(1, Ordering::Relaxed);
    let enabled_flag = Arc::new(AtomicBool::new(enabled_fn()));
    let (tx, mut rx) = mpsc::unbounded_channel::<TrackpadCommand>();

    let handle = TargetHandle {
        id,
        view_id,
        kind,
        enabled: enabled_flag.clone(),
        width: width_bits.clone(),
        tx,
    };
    if let Ok(mut reg) = SWIPE_REGISTRY.lock() {
        reg.targets.insert(id, handle);
    }
    effect(move || {
        enabled_flag.store(enabled_fn(), Ordering::Relaxed);
    });

    spawn(async move {
        while let Some(mut cmd) = rx.recv().await {
            // Coalesce bursty Drag updates so 120Hz trackpad tracking never lags behind, while
            // preserving every Release / Cancel transition in order.
            while let Ok(next) = rx.try_recv() {
                match (cmd, next) {
                    (TrackpadCommand::Drag(_), TrackpadCommand::Drag(x)) => {
                        cmd = TrackpadCommand::Drag(x);
                    }
                    (TrackpadCommand::Drag(_), other) => {
                        cmd = other;
                    }
                    (prev, next) => {
                        on_cmd(prev);
                        cmd = next;
                    }
                }
            }
            on_cmd(cmd);
        }
    });

    cleanup(move || {
        if let Ok(mut reg) = SWIPE_REGISTRY.lock() {
            reg.targets.remove(&id);
        }
    });

    width_bits
}

#[cfg(target_os = "macos")]
fn is_swipe_target_id(id: &str) -> bool {
    id.starts_with("swipe-row-")
        || matches!(
            id,
            "search-swipe"
                | "reader-swipe"
                | "bundle-swipe"
                | "chat-swipe"
                | "calendar-detail-swipe"
                | "compact-drawer"
                | "compact-drawer-edge"
        )
}

#[cfg(target_os = "macos")]
fn lookup_enabled_target(view_id: &str) -> Option<TargetHandle> {
    if !is_swipe_target_id(view_id) {
        return None;
    }
    let reg = SWIPE_REGISTRY.lock().ok()?;
    reg.targets
        .values()
        .filter(|t| t.view_id == view_id && t.enabled.load(Ordering::Relaxed))
        .max_by_key(|t| t.id)
        .cloned()
}

#[cfg(target_os = "macos")]
fn is_blocking_overlay(id: &str) -> bool {
    matches!(
        id,
        "tag-editor-overlay"
            | "tag-editor"
            | "compose-floating"
            | "compose-minimized"
            | "compose-column"
            | "chat-image-lightbox"
            | "chat-message-sheet"
            | "calendar-list-popover"
            | "calendar-week-popover"
            | "calendar-editor-modal"
            | "calendar-delete-modal"
            | "toast-banner"
    )
}

// MARK: - Reusable Swipe-Back Page Container

/// Wraps a dismissible page/layer (Reader, Smart Bundle, Search view, Chat timeline, Calendar
/// event detail) with unified two-finger trackpad swipe (`on_wheel` / AppKit local monitor) and
/// horizontal mouse/touch drag (`pan_values` + `PanActivation::direction(PanDirection::Right)`),
/// driving a native 120Hz `AnimatedValue` + `Spring` (`PAGE` 300ms).
pub fn swipe_back_page(
    test_id: &'static str,
    enabled: impl Fn() -> bool + Copy + 'static,
    width_hint: impl Fn() -> f32 + Copy + 'static,
    open_from_right: bool,
    on_close: impl Fn() + Clone + 'static,
    child: impl IntoElement,
) -> View {
    swipe_back_page_with_progress(
        test_id,
        enabled,
        width_hint,
        open_from_right,
        |_| {},
        on_close,
        child,
    )
}

/// Like [`swipe_back_page`], also notifying `on_progress` as gestures begin, drag, dismiss, or
/// settle back to rest so the underlying split pane can expand live underneath the sliding page.
pub fn swipe_back_page_with_progress(
    test_id: &'static str,
    enabled: impl Fn() -> bool + Copy + 'static,
    width_hint: impl Fn() -> f32 + Copy + 'static,
    open_from_right: bool,
    on_progress: impl Fn(SwipeProgress) + Clone + 'static,
    on_close: impl Fn() + Clone + 'static,
    child: impl IntoElement,
) -> View {
    let initial = if open_from_right {
        width_hint().max(240.0)
    } else {
        0.0
    };
    let offset = animated_value(initial);
    if open_from_right {
        let _ = offset.spring(0.0, page_spring(None));
    }

    // Pages slide either right (> 0) or left (< 0) on two-finger trackpad swipe, matching GPUI.
    let clamped_x = offset.interpolate(&[-2400.0, 2400.0], &[-2400.0, 2400.0]);
    let measured_width = Rc::new(Cell::new(width_hint().max(240.0)));
    let wheel_swipe = Rc::new(BackSwipe::default());
    let wheel_gen = Rc::new(Cell::new(0u64));
    let closing_gen = Rc::new(Cell::new(0u64));

    let finish_settle = {
        let measured_width = measured_width.clone();
        let closing_gen = closing_gen.clone();
        let on_close = on_close.clone();
        let on_progress = on_progress.clone();
        move |pos: f32, velocity: f32| {
            let width = measured_width.get().max(1.0);
            let pos = pos.clamp(-width, width);
            let (dismiss, target) = settle(pos, velocity, width);
            let epoch = closing_gen.get().wrapping_add(1);
            closing_gen.set(epoch);
            if dismiss {
                on_progress(SwipeProgress::Dismissing);
                let dest = if target < 0.0 {
                    target.min(-width)
                } else {
                    target.max(width)
                };
                let _ = offset.spring(dest, dismiss_spring(Some(velocity)));
                let wait = spring_dismiss_duration(pos, dest, velocity, 220.0);
                let on_close = on_close.clone();
                let on_progress = on_progress.clone();
                let closing_gen = closing_gen.clone();
                spawn(async move {
                    timer(wait).await;
                    if closing_gen.get() == epoch {
                        offset.stop();
                        on_close();
                        on_progress(SwipeProgress::Idle);
                        offset.set(0.0);
                    }
                });
            } else {
                let _ = offset.spring(0.0, page_spring(Some(velocity)));
                let wait = spring_dismiss_duration(pos, 0.0, velocity, 300.0);
                let on_progress = on_progress.clone();
                let closing_gen = closing_gen.clone();
                spawn(async move {
                    timer(wait).await;
                    if closing_gen.get() == epoch {
                        on_progress(SwipeProgress::Idle);
                    }
                });
            }
        }
    };

    let finish_trackpad = finish_settle.clone();
    let closing_gen_trackpad = closing_gen.clone();
    let progress_trackpad = on_progress.clone();
    let trackpad_width = register_trackpad_target(
        test_id.to_owned(),
        SwipeKind::Page,
        measured_width.get(),
        enabled,
        move |cmd| match cmd {
            TrackpadCommand::Drag(x) => {
                closing_gen_trackpad.set(closing_gen_trackpad.get().wrapping_add(1));
                progress_trackpad(SwipeProgress::Dragging(x));
                offset.set(x);
            }
            TrackpadCommand::Release { offset: pos, velocity } => {
                finish_trackpad(pos, velocity);
            }
            TrackpadCommand::Cancel => {
                let epoch = closing_gen_trackpad.get().wrapping_add(1);
                closing_gen_trackpad.set(epoch);
                let _ = offset.spring(0.0, page_spring(None));
                let progress = progress_trackpad.clone();
                let closing_gen = closing_gen_trackpad.clone();
                spawn(async move {
                    timer(Duration::from_millis(240)).await;
                    if closing_gen.get() == epoch {
                        progress(SwipeProgress::Idle);
                    }
                });
            }
        },
    );

    let finish_pan = finish_settle.clone();
    let finish_wheel = finish_settle;
    let wheel_for_pan_start = wheel_swipe.clone();
    let wheel_gen_for_pan_start = wheel_gen.clone();
    let closing_gen_for_pan = closing_gen.clone();
    let closing_gen_for_pan_end = closing_gen.clone();
    let progress_for_pan_start = on_progress.clone();
    let progress_for_pan_end = on_progress.clone();
    let progress_for_wheel = on_progress;
    let width_for_layout = measured_width.clone();

    view()
        .flex_1()
        .min_w(px(0.0))
        .test_id(test_id)
        .bind_translate_x(&clamped_x)
        .on_layout(move |bounds: &Bounds<Points>| {
            if bounds.size.width.0 > 1.0 {
                width_for_layout.set(bounds.size.width.0);
                trackpad_width.store(bounds.size.width.0.to_bits(), Ordering::Relaxed);
            }
        })
        .pan_values(Some(&offset), None)
        .pan_activation(
            PanActivation::default()
                .direction(PanDirection::Right)
                .active_offset_x(px(8.0))
                .fail_offset_y(px(10.0)),
        )
        .pan_enabled(enabled)
        .on_pan_start(move |_: &PanEvent| {
            wheel_for_pan_start.reset();
            wheel_gen_for_pan_start.set(wheel_gen_for_pan_start.get().wrapping_add(1));
            closing_gen_for_pan.set(closing_gen_for_pan.get().wrapping_add(1));
            offset.stop();
            progress_for_pan_start(SwipeProgress::Dragging(8.0));
        })
        .on_pan_end(move |e: &PanEvent| {
            if !enabled() {
                offset.set(0.0);
                progress_for_pan_end(SwipeProgress::Idle);
                return;
            }
            if e.cancelled {
                let epoch = closing_gen_for_pan_end.get().wrapping_add(1);
                closing_gen_for_pan_end.set(epoch);
                let _ = offset.spring(0.0, page_spring(None));
                let progress = progress_for_pan_end.clone();
                let closing_gen = closing_gen_for_pan_end.clone();
                spawn(async move {
                    timer(Duration::from_millis(240)).await;
                    if closing_gen.get() == epoch {
                        progress(SwipeProgress::Idle);
                    }
                });
                return;
            }
            let pos = e.value_x.unwrap_or(e.translation.x.0).max(0.0);
            finish_pan(pos, e.velocity_x);
        })
        .when(!macos_monitor_active(), |v| {
            v.on_wheel({
                let wheel_swipe = wheel_swipe;
                let wheel_gen = wheel_gen;
                let measured_width = measured_width;
                let closing_gen = closing_gen;
                move |e: &WheelEvent| {
                    let width = measured_width.get().max(1.0);
                    let step = wheel_swipe.feed_wheel_with_lock(
                        e,
                        Instant::now(),
                        enabled(),
                        0.0,
                        Some((-width, width)),
                        true,
                    );
                    match step {
                        Step::Drag(x) => {
                            closing_gen.set(closing_gen.get().wrapping_add(1));
                            progress_for_wheel(SwipeProgress::Dragging(x));
                            offset.set(x);
                            let epoch = wheel_gen.get().wrapping_add(1);
                            wheel_gen.set(epoch);
                            let wheel_swipe = wheel_swipe.clone();
                            let wheel_gen = wheel_gen.clone();
                            let finish_wheel = finish_wheel.clone();
                            spawn(async move {
                                timer(WHEEL_IDLE).await;
                                if wheel_gen.get() != epoch {
                                    return;
                                }
                                if let Step::Release { offset: pos, velocity } =
                                    wheel_swipe.idle_release(Instant::now())
                                {
                                    finish_wheel(pos, velocity);
                                }
                            });
                        }
                        Step::Release { offset: pos, velocity } => {
                            finish_wheel(pos, velocity);
                        }
                        Step::Cancel(_) => {
                            let _ = offset.spring(0.0, page_spring(None));
                            progress_for_wheel(SwipeProgress::Idle);
                        }
                        Step::Pass | Step::Consume => {}
                    }
                }
            })
        })
        .child(child)
}

// MARK: - Compact Slide-Over Navigation Drawer

/// Left-edge swipe target active on compact viewports (`window().width < COMPACT_WIDTH`).
/// Dragging or swiping right from the left edge pulls the sidebar drawer out 1:1 with the pointer.
pub fn compact_drawer_edge() -> impl IntoElement {
    let d = drawer_state();
    let wheel_swipe = Rc::new(BackSwipe::default());
    let wheel_gen = Rc::new(Cell::new(0u64));

    let d_start = d.clone();
    let d_end = d.clone();
    let d_wheel = d.clone();
    let d_ptr = d.clone();
    let d_enabled = d.clone();
    let d_trackpad_en = d.clone();
    let d_trackpad = d.clone();
    let wheel_for_pan = wheel_swipe.clone();
    let wheel_gen_for_pan = wheel_gen.clone();

    let _ = register_trackpad_target(
        "compact-drawer-edge".to_owned(),
        SwipeKind::DrawerEdge,
        DRAWER_WIDTH,
        move || {
            let compact = crate::layout::is_compact();
            compact && !d_trackpad_en.visible.get()
        },
        move |cmd| match cmd {
            TrackpadCommand::Drag(delta) => {
                d_trackpad.epoch.update(|g| *g = g.wrapping_add(1));
                d_trackpad.visible.set(true);
                let pos = (-DRAWER_WIDTH + delta).clamp(-DRAWER_WIDTH, 0.0);
                d_trackpad.x.set(pos);
            }
            TrackpadCommand::Release { offset: delta, velocity } => {
                let pos = (-DRAWER_WIDTH + delta).clamp(-DRAWER_WIDTH, 0.0);
                settle_drawer_animation(d_trackpad.clone(), pos, velocity, false);
            }
            TrackpadCommand::Cancel => {
                settle_drawer_animation(d_trackpad.clone(), -DRAWER_WIDTH, 0.0, false);
            }
        },
    );
    view()
        .absolute()
        .left(px(0.0))
        .top(move || safe_area().top + px(54.0))
        .bottom(px(0.0))
        .w(px(20.0))
        .test_id("compact-drawer-edge")
        .pointer_events(move || {
            let compact = crate::layout::is_compact();
            if compact && (!d_ptr.visible.get() || d_ptr.edge_dragging.get()) {
                PointerEvents::Auto
            } else {
                PointerEvents::None
            }
        })
        .pan_values(Some(&d.x), None)
        .pan_activation(
            PanActivation::default()
                .direction(PanDirection::Right)
                .active_offset_x(px(6.0))
                .fail_offset_y(px(12.0)),
        )
        .pan_enabled(move || {
            let compact = crate::layout::is_compact();
            compact && (!d_enabled.visible.get() || d_enabled.edge_dragging.get())
        })
        .on_pan_start(move |_: &PanEvent| {
            wheel_for_pan.reset();
            wheel_gen_for_pan.set(wheel_gen_for_pan.get().wrapping_add(1));
            d_start.epoch.update(|g| *g = g.wrapping_add(1));
            d_start.x.stop();
            d_start.edge_dragging.set(true);
            d_start.visible.set(true);
        })
        .on_pan_end(move |e: &PanEvent| {
            d_end.edge_dragging.set(false);
            if e.cancelled {
                settle_drawer_animation(d_end.clone(), -DRAWER_WIDTH, 0.0, false);
                return;
            }
            let pos = e
                .value_x
                .unwrap_or(-DRAWER_WIDTH + e.translation.x.0)
                .clamp(-DRAWER_WIDTH, 0.0);
            settle_drawer_animation(d_end.clone(), pos, e.velocity_x, false);
        })
        .when(!macos_monitor_active(), |v| {
            v.on_wheel(move |e: &WheelEvent| {
                let compact = crate::layout::is_compact();
                let can_start = compact && !d_wheel.visible.get_untracked();
                let step = wheel_swipe.feed_wheel(
                    e,
                    Instant::now(),
                    can_start,
                    1.0,
                    Some((0.0, DRAWER_WIDTH)),
                );
                match step {
                    Step::Drag(delta) => {
                        d_wheel.epoch.update(|g| *g = g.wrapping_add(1));
                        d_wheel.visible.set(true);
                        let pos = (-DRAWER_WIDTH + delta).clamp(-DRAWER_WIDTH, 0.0);
                        d_wheel.x.set(pos);
                        let epoch = wheel_gen.get().wrapping_add(1);
                        wheel_gen.set(epoch);
                        let wheel_swipe = wheel_swipe.clone();
                        let wheel_gen = wheel_gen.clone();
                        let d_idle = d_wheel.clone();
                        spawn(async move {
                            timer(WHEEL_IDLE).await;
                            if wheel_gen.get() != epoch {
                                return;
                            }
                            if let Step::Release { offset: delta, velocity } =
                                wheel_swipe.idle_release(Instant::now())
                            {
                                let pos = (-DRAWER_WIDTH + delta).clamp(-DRAWER_WIDTH, 0.0);
                                settle_drawer_animation(d_idle, pos, velocity, false);
                            }
                        });
                    }
                    Step::Release { offset: delta, velocity } => {
                        let pos = (-DRAWER_WIDTH + delta).clamp(-DRAWER_WIDTH, 0.0);
                        settle_drawer_animation(d_wheel.clone(), pos, velocity, false);
                    }
                    Step::Cancel(_) => {
                        settle_drawer_animation(d_wheel.clone(), -DRAWER_WIDTH, 0.0, false);
                    }
                    Step::Pass | Step::Consume => {}
                }
            })
        })
}

/// Renders the compact slide-over sidebar drawer and scrim when visible on narrow viewports.
/// Supports tapping the scrim, dragging left, or two-finger trackpad swiping left to close.
pub fn compact_drawer_overlay(sidebar_content: impl Fn() -> View + 'static) -> impl IntoElement {
    let d = drawer_state();
    let s = store::store();

    // Auto-close the compact drawer whenever the user switches section or mailbox, or resizes wide.
    let initialized = Rc::new(Cell::new(false));
    effect(move || {
        let _ = s.section.get();
        let _ = s.mailbox.get();
        if initialized.replace(true) && is_compact_drawer_open() {
            close_compact_drawer();
        }
    });
    effect(move || {
        let open = s.sidebar_open.get();
        let w = window().width.0;
        if !open && w > 0.0 && w < COMPACT_WIDTH && is_compact_drawer_open() {
            close_compact_drawer();
            s.sidebar_open.set(true);
        }
    });
    effect(move || {
        let w = window().width.0;
        if w >= COMPACT_WIDTH && is_compact_drawer_open() {
            drawer_state().visible.set(false);
            drawer_state().x.set(-DRAWER_WIDTH);
        }
    });

    dynamic(move || {
        if !d.visible.get() {
            return None;
        }
        let d_pan = d.clone();
        let d_wheel = d.clone();
        let d_trackpad = d.clone();
        let clamped_x = d.x.interpolate(&[-DRAWER_WIDTH, 0.0], &[-DRAWER_WIDTH, 0.0]);
        let scrim_opacity = d.x.interpolate(&[-DRAWER_WIDTH, 0.0], &[0.0, 1.0]);
        let wheel_swipe = Rc::new(BackSwipe::default());
        let wheel_gen = Rc::new(Cell::new(0u64));
        let wheel_for_pan = wheel_swipe.clone();
        let wheel_gen_for_pan = wheel_gen.clone();

        let _ = register_trackpad_target(
            "compact-drawer".to_owned(),
            SwipeKind::DrawerOpen,
            DRAWER_WIDTH,
            || true,
            move |cmd| match cmd {
                TrackpadCommand::Drag(delta) => {
                    d_trackpad.epoch.update(|g| *g = g.wrapping_add(1));
                    let pos = delta.clamp(-DRAWER_WIDTH, 0.0);
                    d_trackpad.x.set(pos);
                }
                TrackpadCommand::Release { offset: delta, velocity } => {
                    let pos = delta.clamp(-DRAWER_WIDTH, 0.0);
                    settle_drawer_animation(d_trackpad.clone(), pos, velocity, true);
                }
                TrackpadCommand::Cancel => {
                    let _ = d_trackpad.x.spring(0.0, drawer_spring(None));
                }
            },
        );
        Some(
            view()
                .absolute()
                .inset_0()
                .test_id("compact-drawer")
                .pan_values(Some(&d.x), None)
                .pan_activation(
                    PanActivation::default()
                        .direction(PanDirection::Left)
                        .active_offset_x(px(8.0))
                        .fail_offset_y(px(12.0)),
                )
                .on_pan_start(move |_: &PanEvent| {
                    wheel_for_pan.reset();
                    wheel_gen_for_pan.set(wheel_gen_for_pan.get().wrapping_add(1));
                    d_pan.epoch.update(|g| *g = g.wrapping_add(1));
                    d_pan.x.stop();
                })
                .on_pan_end({
                    let d_end = d.clone();
                    move |e: &PanEvent| {
                        if e.cancelled {
                            let _ = d_end.x.spring(0.0, drawer_spring(None));
                            return;
                        }
                        let pos = e
                            .value_x
                            .unwrap_or(e.translation.x.0)
                            .clamp(-DRAWER_WIDTH, 0.0);
                        settle_drawer_animation(d_end.clone(), pos, e.velocity_x, true);
                    }
                })
                .when(!macos_monitor_active(), |v| {
                    v.on_wheel(move |e: &WheelEvent| {
                        let step = wheel_swipe.feed_wheel(
                            e,
                            Instant::now(),
                            true,
                            -1.0,
                            Some((-DRAWER_WIDTH, 0.0)),
                        );
                        match step {
                            Step::Drag(delta) => {
                                d_wheel.epoch.update(|g| *g = g.wrapping_add(1));
                                let pos = delta.clamp(-DRAWER_WIDTH, 0.0);
                                d_wheel.x.set(pos);
                                let epoch = wheel_gen.get().wrapping_add(1);
                                wheel_gen.set(epoch);
                                let wheel_swipe = wheel_swipe.clone();
                                let wheel_gen = wheel_gen.clone();
                                let d_idle = d_wheel.clone();
                                spawn(async move {
                                    timer(WHEEL_IDLE).await;
                                    if wheel_gen.get() != epoch {
                                        return;
                                    }
                                    if let Step::Release { offset: delta, velocity } =
                                        wheel_swipe.idle_release(Instant::now())
                                    {
                                        let pos = delta.clamp(-DRAWER_WIDTH, 0.0);
                                        settle_drawer_animation(d_idle, pos, velocity, true);
                                    }
                                });
                            }
                            Step::Release { offset: delta, velocity } => {
                                let pos = delta.clamp(-DRAWER_WIDTH, 0.0);
                                settle_drawer_animation(d_wheel.clone(), pos, velocity, true);
                            }
                            Step::Cancel(_) => {
                                let _ = d_wheel.x.spring(0.0, drawer_spring(None));
                            }
                            Step::Pass | Step::Consume => {}
                        }
                    })
                })
                // Dimmed scrim behind the drawer
                .child(
                    view()
                        .absolute()
                        .inset_0()
                        .bg(Colors::scrim())
                        .bind_opacity(&scrim_opacity)
                        .cursor(Cursor::Pointer)
                        .test_id("compact-drawer-scrim")
                        .on_press(close_compact_drawer),
                )
                // Sliding sidebar panel
                .child(
                    view()
                        .absolute()
                        .left(px(0.0))
                        .top(px(0.0))
                        .bottom(px(0.0))
                        .w(move || px(DRAWER_WIDTH + safe_area().left.0))
                        .flex_row()
                        .bg(Colors::window())
                        .border_r_1()
                        .border_color(Colors::card_border())
                        .shadow(popover_shadow())
                        .bind_translate_x(&clamped_x)
                        .child(sidebar_content()),
                ),
        )
    })
}

// MARK: - Swipeable Inbox Row (Row Swipe Actions)

/// Wraps a conversation list row with horizontal swipe actions:
/// - Swipe right (`> 72pt`): Toggle Read/Unread (deep swipe `> 165pt`: Toggle Star).
/// - Swipe left (`< -72pt`): Archive (or Trash if not archivable; deep swipe `< -165pt`: Trash),
///   paired with the engine's Undo toast.
///
/// Uses `PanActivation::horizontal` so vertical scrolling in `virtual_list` and the resting
/// floating hover capsule remain completely unaffected.
/// Per-row metadata read by a recycled [`swipeable_row_recycled`] cell when a swipe gesture runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwipeRowMeta {
    pub id: String,
    pub unread: bool,
    pub starred: bool,
    pub can_archive: bool,
}

static NEXT_SWIPE_SLOT: AtomicU64 = AtomicU64::new(1);

pub fn swipeable_row(
    conv_id: String,
    unread: bool,
    starred: bool,
    can_archive: bool,
    enabled: impl Fn() -> bool + Copy + 'static,
    row_content: View,
) -> View {
    let row_test_id = format!("swipe-row-{conv_id}");
    let meta = computed(move || {
        Some(SwipeRowMeta {
            id: conv_id.clone(),
            unread,
            starred,
            can_archive,
        })
    });
    swipeable_row_inner(row_test_id, meta, enabled, row_content)
}

/// Recycled inbox row swipe wrapper for virtualized list cells: mounts once per reusable cell
/// slot with lazy reveal strips (zero hidden strip views, SVGs, or interpolations at rest or
/// during vertical scrolling) and reads the slot's current [`SwipeRowMeta`] only when swiped.
pub fn swipeable_row_recycled(
    meta: Memo<Option<SwipeRowMeta>>,
    enabled: impl Fn() -> bool + Copy + 'static,
    row_content: View,
) -> View {
    let slot = NEXT_SWIPE_SLOT.fetch_add(1, Ordering::Relaxed);
    let row_test_id = format!("swipe-row-slot-{slot}");
    swipeable_row_inner(row_test_id, meta, enabled, row_content)
}

fn swipeable_row_inner(
    row_test_id: String,
    meta: Memo<Option<SwipeRowMeta>>,
    enabled: impl Fn() -> bool + Copy + 'static,
    row_content: View,
) -> View {
    let s = store::store();
    let drag_x = animated_value(0.0);
    let clamped_x = drag_x.interpolate(&[-ROW_MAX_DRAG, ROW_MAX_DRAG], &[-ROW_MAX_DRAG, ROW_MAX_DRAG]);
    let strips_mounted = signal(false);
    let swipe_epoch = Rc::new(Cell::new(0u64));

    let wheel_swipe = Rc::new(BackSwipe::default());
    let wheel_gen = Rc::new(Cell::new(0u64));
    let committed = Rc::new(Cell::new(false));

    // Reset transient swipe state if this recycled cell switches to another conversation.
    let last_conv_id = Rc::new(RefCell::new(
        meta.with_untracked(|m| m.as_ref().map(|m| m.id.clone()).unwrap_or_default()),
    ));
    let committed_reset = committed.clone();
    let epoch_reset = swipe_epoch.clone();
    effect(move || {
        let changed = meta.with(|m| {
            let next = m.as_ref().map(|m| m.id.as_str()).unwrap_or("");
            let mut prev = last_conv_id.borrow_mut();
            if prev.as_str() != next {
                prev.clear();
                prev.push_str(next);
                true
            } else {
                false
            }
        });
        if changed && (strips_mounted.get_untracked() || committed_reset.get()) {
            epoch_reset.set(epoch_reset.get().wrapping_add(1));
            committed_reset.set(false);
            drag_x.stop();
            drag_x.set(0.0);
            strips_mounted.set(false);
        }
    });

    let snap_back = {
        let swipe_epoch = swipe_epoch.clone();
        move |velocity: Option<f32>| {
            let ep = swipe_epoch.get().wrapping_add(1);
            swipe_epoch.set(ep);
            let end = drag_x.spring(0.0, row_spring(velocity));
            let swipe_epoch = swipe_epoch.clone();
            spawn(async move {
                let _ = end.await;
                if swipe_epoch.get() == ep {
                    strips_mounted.set(false);
                }
            });
        }
    };

    let settle_action = {
        let committed = committed.clone();
        let snap_back = snap_back.clone();
        let swipe_epoch = swipe_epoch.clone();
        move |pos: f32, velocity: f32| {
            if committed.get() {
                return;
            }
            let Some(m) = meta.get_untracked() else {
                snap_back(Some(velocity));
                return;
            };
            match settle_row_swipe(pos, velocity, m.can_archive) {
                RowSwipeDecision::ToggleRead => {
                    store::toggle_read(m.id);
                    store::show_toast(
                        if m.unread {
                            "Marked as read"
                        } else {
                            "Marked as unread"
                        },
                        None,
                        false,
                    );
                    snap_back(Some(velocity));
                }
                RowSwipeDecision::ToggleStar => {
                    store::toggle_star(m.id);
                    store::show_toast(
                        if m.starred { "Removed star" } else { "Starred" },
                        None,
                        false,
                    );
                    snap_back(Some(velocity));
                }
                RowSwipeDecision::Archive => {
                    committed.set(true);
                    let ep = swipe_epoch.get().wrapping_add(1);
                    swipe_epoch.set(ep);
                    let end = drag_x.spring(-ROW_MAX_DRAG, row_spring(Some(velocity)));
                    let id = m.id;
                    spawn(async move {
                        let _ = end.await;
                        store::archive(id);
                    });
                }
                RowSwipeDecision::Trash => {
                    committed.set(true);
                    let ep = swipe_epoch.get().wrapping_add(1);
                    swipe_epoch.set(ep);
                    let end = drag_x.spring(-ROW_MAX_DRAG, row_spring(Some(velocity)));
                    let id = m.id;
                    spawn(async move {
                        let _ = end.await;
                        store::trash(id);
                    });
                }
                RowSwipeDecision::None => {
                    snap_back(Some(velocity));
                }
            }
        }
    };

    let clear_hover = {
        let s = s.clone();
        move || {
            let cur_id = meta.with_untracked(|m| m.as_ref().map(|m| m.id.clone()));
            if let Some(cid) = cur_id
                && s.hovered_id.get_untracked().as_deref() == Some(cid.as_str())
            {
                s.hovered_id.set(None);
            }
        }
    };

    let settle_pan = settle_action.clone();
    let settle_trackpad = settle_action.clone();
    let settle_wheel = settle_action;
    let snap_pan = snap_back.clone();
    let snap_trackpad = snap_back.clone();
    let snap_wheel = snap_back;
    let clear_hover_pan = clear_hover.clone();
    let clear_hover_trackpad = clear_hover.clone();
    let clear_hover_wheel = clear_hover;
    let epoch_pan = swipe_epoch.clone();
    let epoch_trackpad = swipe_epoch.clone();
    let epoch_wheel = swipe_epoch;
    let wheel_for_pan = wheel_swipe.clone();
    let wheel_gen_for_pan = wheel_gen.clone();

    let _ = register_trackpad_target(
        row_test_id.clone(),
        SwipeKind::Row,
        ROW_MAX_DRAG,
        enabled,
        move |cmd| match cmd {
            TrackpadCommand::Drag(x) => {
                epoch_trackpad.set(epoch_trackpad.get().wrapping_add(1));
                if !strips_mounted.get_untracked() {
                    strips_mounted.set(true);
                }
                clear_hover_trackpad();
                drag_x.set(x);
            }
            TrackpadCommand::Release { offset: pos, velocity } => {
                settle_trackpad(pos, velocity);
            }
            TrackpadCommand::Cancel => {
                snap_trackpad(None);
            }
        },
    );

    let row_radius = move || {
        if crate::layout::is_touch_compact() {
            px(0.0)
        } else {
            px(10.0)
        }
    };

    view()
        .relative()
        .overflow_hidden()
        .rounded(row_radius)
        .test_id(&row_test_id)
        // Action reveal strips are mounted lazily ONLY while this row is actively sliding.
        .child(dynamic(move || {
            if !strips_mounted.get() {
                return None;
            }
            let m = meta.get()?;
            let unread = m.unread;
            let starred = m.starred;
            let can_archive = m.can_archive;
            let read_opacity =
                drag_x.interpolate(&[0.0, 14.0, 68.0, 145.0, 165.0], &[0.0, 0.5, 1.0, 1.0, 0.0]);
            let star_opacity =
                drag_x.interpolate(&[140.0, 165.0, ROW_MAX_DRAG], &[0.0, 1.0, 1.0]);
            let archive_opacity = if can_archive {
                drag_x.interpolate(&[-165.0, -145.0, -68.0, -14.0, 0.0], &[0.0, 1.0, 1.0, 0.5, 0.0])
            } else {
                drag_x.interpolate(&[-1.0, 0.0], &[0.0, 0.0])
            };
            let trash_opacity = if can_archive {
                drag_x.interpolate(&[-ROW_MAX_DRAG, -165.0, -140.0], &[1.0, 1.0, 0.0])
            } else {
                drag_x.interpolate(&[-68.0, -14.0, 0.0], &[1.0, 0.5, 0.0])
            };
            Some(
                view()
                    .absolute()
                    .inset_0()
                    .pointer_events(PointerEvents::None)
                    // Leading (right-swipe) reveal: Read/Unread
                    .child(
                        view()
                            .absolute()
                            .inset_0()
                            .rounded(row_radius)
                            .bg(Colors::accent())
                            .bind_opacity(&read_opacity)
                            .px(px(16.0))
                            .flex_row()
                            .items_center()
                            .justify_start()
                            .gap(px(6.0))
                            .pointer_events(PointerEvents::None)
                            .child(icon(
                                if unread {
                                    icons::MARK_READ
                                } else {
                                    icons::MARK_UNREAD
                                },
                                16.0,
                                Colors::on_accent(),
                            ))
                            .child(
                                text(if unread { "Read" } else { "Unread" })
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(Colors::on_accent()),
                            ),
                    )
                    // Deep leading (right-swipe) reveal: Star
                    .child(
                        view()
                            .absolute()
                            .inset_0()
                            .rounded(row_radius)
                            .bg(Colors::star())
                            .bind_opacity(&star_opacity)
                            .px(px(16.0))
                            .flex_row()
                            .items_center()
                            .justify_start()
                            .gap(px(6.0))
                            .pointer_events(PointerEvents::None)
                            .child(icon(icons::STAR_FILL, 16.0, Colors::on_accent()))
                            .child(
                                text(if starred { "Unstar" } else { "Star" })
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(Colors::on_accent()),
                            ),
                    )
                    // Trailing (left-swipe) reveal: Archive
                    .when(can_archive, |v| {
                        v.child(
                            view()
                                .absolute()
                                .inset_0()
                                .rounded(row_radius)
                                .bg(Colors::success())
                                .bind_opacity(&archive_opacity)
                                .px(px(16.0))
                                .flex_row()
                                .items_center()
                                .justify_end()
                                .gap(px(6.0))
                                .pointer_events(PointerEvents::None)
                                .child(
                                    text("Archive")
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(Colors::on_accent()),
                                )
                                .child(icon(icons::ARCHIVE, 16.0, Colors::on_accent())),
                        )
                    })
                    // Trailing (deep left-swipe or non-archivable) reveal: Trash
                    .child(
                        view()
                            .absolute()
                            .inset_0()
                            .rounded(row_radius)
                            .bg(Colors::danger())
                            .bind_opacity(&trash_opacity)
                            .px(px(16.0))
                            .flex_row()
                            .items_center()
                            .justify_end()
                            .gap(px(6.0))
                            .pointer_events(PointerEvents::None)
                            .child(
                                text("Trash")
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(Colors::on_accent()),
                            )
                            .child(icon(icons::DELETE, 16.0, Colors::on_accent())),
                    ),
            )
        }))
        // Sliding foreground row card
        .child(
            view()
                .relative()
                .rounded(row_radius)
                .bind_translate_x(&clamped_x)
                .pan_values(Some(&drag_x), None)
                .pan_activation(PanActivation::horizontal(px(10.0), px(10.0)))
                .pan_enabled(enabled)
                .on_pan_start(move |_: &PanEvent| {
                    wheel_for_pan.reset();
                    wheel_gen_for_pan.set(wheel_gen_for_pan.get().wrapping_add(1));
                    epoch_pan.set(epoch_pan.get().wrapping_add(1));
                    drag_x.stop();
                    if !strips_mounted.get_untracked() {
                        strips_mounted.set(true);
                    }
                    clear_hover_pan();
                })
                .on_pan_end(move |e: &PanEvent| {
                    if !enabled() {
                        drag_x.set(0.0);
                        strips_mounted.set(false);
                        return;
                    }
                    if e.cancelled {
                        snap_pan(None);
                        return;
                    }
                    let pos = e
                        .value_x
                        .unwrap_or(e.translation.x.0)
                        .clamp(-ROW_MAX_DRAG, ROW_MAX_DRAG);
                    settle_pan(pos, e.velocity_x);
                })
                .when(!macos_monitor_active(), |v| {
                    v.on_wheel(move |e: &WheelEvent| {
                        let step = wheel_swipe.feed_wheel(
                            e,
                            Instant::now(),
                            enabled(),
                            0.0,
                            Some((-ROW_MAX_DRAG, ROW_MAX_DRAG)),
                        );
                        match step {
                            Step::Drag(x) => {
                                epoch_wheel.set(epoch_wheel.get().wrapping_add(1));
                                if !strips_mounted.get_untracked() {
                                    strips_mounted.set(true);
                                }
                                clear_hover_wheel();
                                drag_x.set(x);
                                let epoch = wheel_gen.get().wrapping_add(1);
                                wheel_gen.set(epoch);
                                let wheel_swipe = wheel_swipe.clone();
                                let wheel_gen = wheel_gen.clone();
                                let settle_wheel = settle_wheel.clone();
                                spawn(async move {
                                    timer(WHEEL_IDLE).await;
                                    if wheel_gen.get() != epoch {
                                        return;
                                    }
                                    if let Step::Release { offset: pos, velocity } =
                                        wheel_swipe.idle_release(Instant::now())
                                    {
                                        settle_wheel(pos, velocity);
                                    }
                                });
                            }
                            Step::Release { offset: pos, velocity } => {
                                settle_wheel(pos, velocity);
                            }
                            Step::Cancel(_) => {
                                snap_wheel(None);
                            }
                            Step::Pass | Step::Consume => {}
                        }
                    })
                })
                // Solid card backdrop mounted only while sliding so revealed colors never bleed through.
                .child(dynamic(move || {
                    if !strips_mounted.get() {
                        return None;
                    }
                    let card_cover =
                        drag_x.interpolate(&[-6.0, -1.0, 0.0, 1.0, 6.0], &[1.0, 1.0, 0.0, 1.0, 1.0]);
                    Some(
                        view()
                            .absolute()
                            .inset_0()
                            .rounded(row_radius)
                            .bg(Colors::card())
                            .bind_opacity(&card_cover)
                            .pointer_events(PointerEvents::None),
                    )
                }))
                .child(row_content),
        )
}

// MARK: - Native macOS AppKit Two-Finger Trackpad Monitor

#[cfg(target_os = "macos")]
pub use macos_trackpad::{
    dispatch_macos_scroll_event, dispatch_macos_scroll_event_in_window,
    install_macos_trackpad_monitor,
};

#[cfg(target_os = "macos")]
mod macos_trackpad {
    use std::{
        cell::{Cell, RefCell},
        ptr::NonNull,
        time::{Duration, Instant},
    };

    use block2::RcBlock;
    use dispatch2::{DispatchQueue, DispatchTime};
    use nsh_platform_macos::{
        objc2::{MainThreadMarker, Message, rc::Retained, runtime::AnyObject},
        objc2_app_kit::{
            NSAccessibility, NSEvent, NSEventMask, NSEventModifierFlags, NSEventPhase,
            NSEventType, NSScreen, NSScrollView, NSView, NSWindow,
        },
    };
    use objc2_core_foundation::CGPoint;
    use objc2_core_graphics::{CGEvent, CGEventField, CGScrollEventUnit};
    use objc2_quartz_core::CALayer;

    use super::{
        BackSwipe, DRAWER_EDGE_SLOP, DRAWER_WIDTH, MACOS_MONITOR_ACTIVE, Ordering, ROW_MAX_DRAG,
        Step, SwipeKind, TargetHandle, TrackpadCommand, TrackpadPhase, TrackpadScroll, WHEEL_IDLE,
        is_blocking_overlay, lookup_enabled_target, preferences,
    };

    enum CandidateTarget {
        Single(TargetHandle),
        LeftEdgeOverRow {
            drawer: TargetHandle,
            row: TargetHandle,
        },
    }

    impl CandidateTarget {
        fn params(&self) -> (f32, Option<(f32, f32)>, bool) {
            match self {
                Self::Single(t) => match t.kind {
                    SwipeKind::Page => {
                        let w = t.width().max(240.0);
                        (0.0, Some((-w, w)), true)
                    }
                    SwipeKind::DrawerOpen => (-1.0, Some((-DRAWER_WIDTH, 0.0)), false),
                    SwipeKind::DrawerEdge => (1.0, Some((0.0, DRAWER_WIDTH)), false),
                    SwipeKind::Row => (0.0, Some((-ROW_MAX_DRAG, ROW_MAX_DRAG)), false),
                },
                Self::LeftEdgeOverRow { .. } => (0.0, Some((-ROW_MAX_DRAG, DRAWER_WIDTH)), false),
            }
        }

        fn lock_for(&self, offset: f32) -> TargetHandle {
            match self {
                Self::Single(t) => t.clone(),
                Self::LeftEdgeOverRow { drawer, row } => {
                    if offset >= 0.0 {
                        drawer.clone()
                    } else {
                        row.clone()
                    }
                }
            }
        }
    }

    struct MonitorState {
        monitor: Option<Retained<AnyObject>>,
        swipe: BackSwipe,
        candidate: Option<CandidateTarget>,
        candidate_at: Option<(Instant, f64, f64)>,
        locked: Option<TargetHandle>,
        passed_to_appkit: bool,
        ts_anchor: Option<(f64, Instant)>,
        phaseless_gen: u64,
    }

    impl MonitorState {
        fn new() -> Self {
            Self {
                monitor: None,
                swipe: BackSwipe::with_preferences(preferences()),
                candidate: None,
                candidate_at: None,
                locked: None,
                passed_to_appkit: false,
                ts_anchor: None,
                phaseless_gen: 0,
            }
        }

        fn event_instant(&mut self, ts_secs: f64) -> Instant {
            let now = Instant::now();
            if !ts_secs.is_finite() || ts_secs <= 0.0 {
                return now;
            }
            let (base_ts, base_inst) = *self.ts_anchor.get_or_insert((ts_secs, now));
            let delta = ts_secs - base_ts;
            if delta >= 0.0 && delta < 86_400.0 * 365.0 {
                base_inst + Duration::from_secs_f64(delta)
            } else {
                self.ts_anchor = Some((ts_secs, now));
                now
            }
        }
    }

    thread_local! {
        static STATE: RefCell<MonitorState> = RefCell::new(MonitorState::new());
        static IN_CANCEL: Cell<bool> = const { Cell::new(false) };
    }

    /// Installs the process-wide AppKit local scroll-wheel monitor on the main thread.
    /// Safe to call multiple times (idempotent).
    pub fn install_macos_trackpad_monitor() {
        MACOS_MONITOR_ACTIVE.store(true, Ordering::Relaxed);
        if MainThreadMarker::new().is_none() {
            log::warn!("swipe: install_macos_trackpad_monitor must be called on the main thread");
            return;
        }
        STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            if st.monitor.is_some() {
                return;
            }
            let block = RcBlock::new(|event: NonNull<NSEvent>| -> *mut NSEvent {
                // SAFETY: AppKit passes a valid non-null NSEvent for local monitor callbacks.
                let borrowed = unsafe { event.as_ref() };
                if dispatch_macos_scroll_event(borrowed) {
                    std::ptr::null_mut()
                } else {
                    event.as_ptr()
                }
            });
            // SAFETY: local monitor returns either the original event or null (consumed) and is
            // kept alive for the lifetime of the process in main-thread TLS.
            st.monitor = unsafe {
                NSEvent::addLocalMonitorForEventsMatchingMask_handler(
                    NSEventMask::ScrollWheel,
                    &block,
                )
            };
        });
    }

    fn map_phase(phase: NSEventPhase) -> TrackpadPhase {
        if phase.contains(NSEventPhase::MayBegin) {
            TrackpadPhase::MayBegin
        } else if phase.contains(NSEventPhase::Began) {
            TrackpadPhase::Began
        } else if phase.contains(NSEventPhase::Ended) {
            TrackpadPhase::Ended
        } else if phase.contains(NSEventPhase::Cancelled) {
            TrackpadPhase::Cancelled
        } else if phase.contains(NSEventPhase::Changed) || phase.contains(NSEventPhase::Stationary)
        {
            TrackpadPhase::Changed
        } else {
            TrackpadPhase::None
        }
    }

    enum HitResult {
        Blocked,
        Target(TargetHandle),
    }

    fn is_horizontal_scroll_view(view: &NSView) -> bool {
        let Some(scroll) = view.downcast_ref::<NSScrollView>() else {
            return false;
        };
        let clip_w = scroll.contentSize().width;
        scroll
            .documentView()
            .is_some_and(|doc| doc.frame().size.width > clip_w + 1.0)
    }

    fn walk_views(
        view: &NSView,
        loc_win: objc2_core_foundation::CGPoint,
        root_layer: Option<&CALayer>,
        pt_in_root: CGPoint,
    ) -> Option<HitResult> {
        if view.isHidden() {
            return None;
        }
        let (inside, width) = if let (Some(root), Some(layer)) = (root_layer, view.layer()) {
            if layer.isHidden() || layer.opacity() <= 0.001 {
                return None;
            }
            let local = layer.convertPoint_fromLayer(pt_in_root, Some(root));
            let b = layer.bounds();
            let inside = local.x >= b.origin.x
                && local.x <= b.origin.x + b.size.width
                && local.y >= b.origin.y
                && local.y <= b.origin.y + b.size.height;
            if layer.masksToBounds() && !inside {
                return None;
            }
            (inside, b.size.width as f32)
        } else {
            let p = view.convertPoint_fromView(loc_win, None);
            let b = view.bounds();
            let inside = p.x >= b.origin.x
                && p.x <= b.origin.x + b.size.width
                && p.y >= b.origin.y
                && p.y <= b.origin.y + b.size.height;
            (inside, b.size.width as f32)
        };

        // Walk topmost-first so overlays, bundles, threads, and rows win over views underneath.
        let subviews = view.subviews();
        for idx in (0..subviews.count()).rev() {
            let sub = subviews.objectAtIndex(idx);
            if let Some(hit) = walk_views(&sub, loc_win, root_layer, pt_in_root) {
                return Some(hit);
            }
        }

        if !inside {
            return None;
        }

        if is_horizontal_scroll_view(view) {
            return Some(HitResult::Blocked);
        }

        if let Some(id_ns) = view.accessibilityIdentifier() {
            let id = id_ns.to_string();
            if !id.is_empty() {
                if is_blocking_overlay(&id) {
                    return Some(HitResult::Blocked);
                }
                if id != "compact-drawer-edge"
                    && let Some(target) = lookup_enabled_target(&id)
                {
                    target.set_width(width);
                    return Some(HitResult::Target(target));
                }
            }
        }

        None
    }

    fn hit_test_target(window: &NSWindow, event: &NSEvent) -> Option<CandidateTarget> {
        if window.attachedSheet().is_some() || window.level() != 0 {
            return None;
        }
        let content = window.contentView()?;
        let loc_win = event.locationInWindow();
        let pt_in_content = content.convertPoint_fromView(loc_win, None);
        let cb = content.bounds();
        if pt_in_content.x < cb.origin.x
            || pt_in_content.x > cb.origin.x + cb.size.width
            || pt_in_content.y < cb.origin.y
            || pt_in_content.y > cb.origin.y + cb.size.height
        {
            return None;
        }
        let x_from_left = (pt_in_content.x - cb.origin.x) as f32;
        let root_layer = content.layer();
        let root_y = match root_layer.as_deref() {
            Some(rl) if content.isFlipped() != rl.isGeometryFlipped() => {
                cb.size.height - pt_in_content.y
            }
            _ => pt_in_content.y,
        };
        let hit = walk_views(
            &content,
            loc_win,
            root_layer.as_deref(),
            CGPoint::new(pt_in_content.x, root_y),
        );

        match hit {
            Some(HitResult::Blocked) => None,
            Some(HitResult::Target(t)) if matches!(t.kind, SwipeKind::Page | SwipeKind::DrawerOpen) => {
                Some(CandidateTarget::Single(t))
            }
            Some(HitResult::Target(row)) => {
                if x_from_left <= DRAWER_EDGE_SLOP
                    && let Some(drawer) = lookup_enabled_target("compact-drawer-edge")
                {
                    Some(CandidateTarget::LeftEdgeOverRow { drawer, row })
                } else {
                    Some(CandidateTarget::Single(row))
                }
            }
            None => {
                if x_from_left <= DRAWER_EDGE_SLOP {
                    lookup_enabled_target("compact-drawer-edge").map(CandidateTarget::Single)
                } else {
                    None
                }
            }
        }
    }

    fn find_nsh_root(view: &NSView) -> Option<Retained<NSView>> {
        if view.class().name().to_str() == Ok("NshView") {
            return Some(view.retain());
        }
        let subviews = view.subviews();
        for idx in 0..subviews.count() {
            let sub = subviews.objectAtIndex(idx);
            if sub.class().name().to_str() == Ok("NshView") {
                return Some(sub);
            }
        }
        None
    }

    /// Sends a zero-delta `NSEventPhase::Cancelled` scroll event directly to `nsh-platform-macos`'s
    /// root `NshView` so any in-progress `MayBegin`/`Began` scroll gesture cleans up immediately.
    fn cancel_appkit_scroll(window: &NSWindow, original: &NSEvent) {
        let Some(content) = window.contentView() else {
            return;
        };
        let Some(root) = find_nsh_root(&content) else {
            return;
        };
        let Some(cg) = CGEvent::new_scroll_wheel_event2(None, CGScrollEventUnit::Pixel, 2, 0, 0, 0)
        else {
            return;
        };
        let loc_win = original.locationInWindow();
        let main_h = NSScreen::screens(MainThreadMarker::from(window))
            .firstObject()
            .map_or(0.0, |s| s.frame().size.height);
        CGEvent::set_location(Some(&cg), CGPoint::new(loc_win.x, main_h - loc_win.y));
        // kCGScrollPhaseCancelled = 8
        CGEvent::set_integer_value_field(
            Some(&cg),
            CGEventField::ScrollWheelEventScrollPhase,
            8,
        );
        CGEvent::set_timestamp(Some(&cg), (original.timestamp() * 1e9) as u64);
        let Some(cancel_ns) = NSEvent::eventWithCGEvent(&cg) else {
            return;
        };
        IN_CANCEL.set(true);
        let pt_in_content = content.convertPoint_fromView(loc_win, None);
        if let Some(hit) = content.hitTest(pt_in_content) {
            hit.scrollWheel(&cancel_ns);
            if !std::ptr::eq(Retained::as_ptr(&hit), Retained::as_ptr(&root)) {
                root.scrollWheel(&cancel_ns);
            }
        } else {
            root.scrollWheel(&cancel_ns);
        }
        IN_CANCEL.set(false);
    }

    fn schedule_phaseless_idle_release(epoch: u64) {
        let when = DispatchTime::NOW.time(WHEEL_IDLE.as_nanos() as i64);
        let _ = DispatchQueue::main().after(when, move || {
            STATE.with(|cell| {
                let mut st = cell.borrow_mut();
                if st.phaseless_gen != epoch {
                    return;
                }
                if let Step::Release { offset, velocity } = st.swipe.idle_release(Instant::now()) {
                    if let Some(target) = st.locked.take() {
                        let _ = target
                            .tx
                            .send(TrackpadCommand::Release { offset, velocity });
                    }
                    st.candidate = None;
                    st.passed_to_appkit = false;
                }
            });
        });
    }

    /// Processes one AppKit `NSEvent` of type `ScrollWheel` on the main thread.
    /// Returns `true` when the horizontal swipe gesture consumed the event (so AppKit / NSH
    /// must NOT scroll or rubber-band with it), or `false` to pass it through untouched.
    pub fn dispatch_macos_scroll_event(event: &NSEvent) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        dispatch_macos_scroll_event_inner(event, event.window(mtm))
    }

    /// Like [`dispatch_macos_scroll_event`], but supplies `window` explicitly for synthetic
    /// CoreGraphics scroll events whose `CGEvent` was not tagged by WindowServer with a window.
    pub fn dispatch_macos_scroll_event_in_window(event: &NSEvent, window: &NSWindow) -> bool {
        dispatch_macos_scroll_event_inner(event, Some(window.retain()))
    }

    fn dispatch_macos_scroll_event_inner(
        event: &NSEvent,
        window_opt: Option<Retained<NSWindow>>,
    ) -> bool {
        if IN_CANCEL.get() {
            return false;
        }
        if MainThreadMarker::new().is_none() {
            return false;
        }
        if event.r#type() != NSEventType::ScrollWheel || !event.hasPreciseScrollingDeltas() {
            return false;
        }

        let phase = map_phase(event.phase());
        let momentum = map_phase(event.momentumPhase());

        STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            // Refresh cached preferences once background read completes.
            st.swipe.preferences = preferences();

            // Consume trailing momentum after a swipe release regardless of window/modifiers so
            // momentum never leaks into a newly revealed view underneath.
            if momentum != TrackpadPhase::None {
                let ts = st.event_instant(event.timestamp());
                let sample = TrackpadScroll {
                    phase,
                    momentum,
                    raw_dx: event.scrollingDeltaX() as f32,
                    raw_dy: event.scrollingDeltaY() as f32,
                    natural: event.isDirectionInvertedFromDevice(),
                    timestamp: ts,
                };
                let step = st.swipe.feed_trackpad(sample, false, 0.0, None, false);
                return matches!(step, Step::Consume);
            }

            let blocked_mods = NSEventModifierFlags::Control
                | NSEventModifierFlags::Command
                | NSEventModifierFlags::Option;
            if event.modifierFlags().intersects(blocked_mods) && !st.swipe.is_tracking() {
                return false;
            }

            let Some(window) = window_opt else {
                return false;
            };

            // Resolve candidate target at the beginning of each trackpad gesture (or fresh
            // phase-less stream), reusing `MayBegin`'s hit-test when `Began` arrives immediately
            // at the same pointer location.
            let is_start = matches!(phase, TrackpadPhase::MayBegin | TrackpadPhase::Began)
                || (phase == TrackpadPhase::None && st.candidate.is_none());
            if is_start {
                let loc = event.locationInWindow();
                let now = Instant::now();
                let reuse = phase == TrackpadPhase::Began
                    && st.candidate_at.is_some_and(|(at, lx, ly)| {
                        now.duration_since(at) <= Duration::from_millis(150)
                            && (loc.x - lx).abs() <= 2.0
                            && (loc.y - ly).abs() <= 2.0
                    });
                if !reuse {
                    st.candidate = hit_test_target(&window, event);
                    st.candidate_at = Some((now, loc.x, loc.y));
                }
                st.locked = None;
                if phase == TrackpadPhase::MayBegin {
                    st.passed_to_appkit = false;
                } else if phase == TrackpadPhase::Began && st.candidate.is_none() {
                    st.passed_to_appkit = false;
                }
            }
            let (can_start, allowed_dir, bounds, lock_side) = match &st.candidate {
                Some(cand) => {
                    let (dir, b, lock) = cand.params();
                    (true, dir, b, lock)
                }
                None => (false, 0.0, None, false),
            };

            let ts = st.event_instant(event.timestamp());
            let sample = TrackpadScroll {
                phase,
                momentum,
                raw_dx: event.scrollingDeltaX() as f32,
                raw_dy: event.scrollingDeltaY() as f32,
                natural: event.isDirectionInvertedFromDevice(),
                timestamp: ts,
            };

            let step = st
                .swipe
                .feed_trackpad(sample, can_start, allowed_dir, bounds, lock_side);

            match step {
                Step::Pass => {
                    if matches!(
                        phase,
                        TrackpadPhase::MayBegin | TrackpadPhase::Began | TrackpadPhase::Changed
                    ) {
                        st.passed_to_appkit = true;
                    } else if matches!(phase, TrackpadPhase::Ended | TrackpadPhase::Cancelled) {
                        st.passed_to_appkit = false;
                        st.candidate = None;
                        st.locked = None;
                    }
                    false
                }
                Step::Consume => true,
                Step::Drag(offset) => {
                    if st.locked.is_none() {
                        if let Some(cand) = &st.candidate {
                            st.locked = Some(cand.lock_for(offset));
                        }
                        if st.passed_to_appkit {
                            st.passed_to_appkit = false;
                            cancel_appkit_scroll(&window, event);
                        }
                    }
                    if let Some(target) = &st.locked {
                        let _ = target.tx.send(TrackpadCommand::Drag(offset));
                    }
                    if phase == TrackpadPhase::None {
                        st.phaseless_gen = st.phaseless_gen.wrapping_add(1);
                        let epoch = st.phaseless_gen;
                        schedule_phaseless_idle_release(epoch);
                    }
                    true
                }
                Step::Release { offset, velocity } => {
                    st.phaseless_gen = st.phaseless_gen.wrapping_add(1);
                    if let Some(target) = st.locked.take() {
                        let _ = target
                            .tx
                            .send(TrackpadCommand::Release { offset, velocity });
                    }
                    st.candidate = None;
                    st.passed_to_appkit = false;
                    true
                }
                Step::Cancel(_) => {
                    st.phaseless_gen = st.phaseless_gen.wrapping_add(1);
                    if let Some(target) = st.locked.take() {
                        let _ = target.tx.send(TrackpadCommand::Cancel);
                    }
                    st.candidate = None;
                    st.passed_to_appkit = false;
                    true
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::geometry::point;

    fn wheel_pts(dx: f32, dy: f32) -> WheelEvent {
        WheelEvent::new(
            point(px(100.0), px(100.0)),
            point(px(100.0), px(100.0)),
            WheelDelta::Points(point(px(dx), px(dy))),
            Default::default(),
        )
    }

    #[test]
    fn vertical_scroll_passes_and_horizontal_locks() {
        let swipe = BackSwipe::with_preferences(Preferences {
            enabled: true,
            natural: true,
        });
        let t0 = Instant::now();

        // Vertical scroll: ignored to end
        assert_eq!(
            swipe.step_bounded(SwipePhase::Started, 0.0, 0.0, t0, true, 1.0, None),
            Step::Pass
        );
        assert_eq!(
            swipe.step_bounded(
                SwipePhase::Moved,
                1.0,
                12.0,
                t0 + Duration::from_millis(8),
                true,
                1.0,
                None
            ),
            Step::Pass
        );
        // Subsequent horizontal motion in the same vertical gesture stays ignored
        assert_eq!(
            swipe.step_bounded(
                SwipePhase::Moved,
                40.0,
                0.0,
                t0 + Duration::from_millis(16),
                true,
                1.0,
                None
            ),
            Step::Pass
        );
        assert_eq!(
            swipe.step_bounded(
                SwipePhase::Ended,
                0.0,
                0.0,
                t0 + Duration::from_millis(24),
                true,
                1.0,
                None
            ),
            Step::Pass
        );

        // Horizontal > 1.5x vertical past SWIPE_DECISION locks and tracks 1:1
        let t1 = t0 + Duration::from_millis(200);
        swipe.step_bounded(SwipePhase::Started, 0.0, 0.0, t1, true, 1.0, Some((0.0, 400.0)));
        assert_eq!(
            swipe.step_bounded(
                SwipePhase::Moved,
                3.0,
                0.0,
                t1 + Duration::from_millis(8),
                true,
                1.0,
                Some((0.0, 400.0))
            ),
            Step::Pass
        );
        assert_eq!(
            swipe.step_bounded(
                SwipePhase::Moved,
                6.0,
                2.0,
                t1 + Duration::from_millis(16),
                true,
                1.0,
                Some((0.0, 400.0))
            ),
            Step::Drag(9.0)
        );
        assert_eq!(
            swipe.step_bounded(
                SwipePhase::Moved,
                45.0,
                1.0,
                t1 + Duration::from_millis(32),
                true,
                1.0,
                Some((0.0, 400.0))
            ),
            Step::Drag(54.0)
        );
        match swipe.step_bounded(
            SwipePhase::Ended,
            0.0,
            0.0,
            t1 + Duration::from_millis(40),
            true,
            1.0,
            Some((0.0, 400.0)),
        ) {
            Step::Release { offset, velocity } => {
                assert!((offset - 54.0).abs() < 0.01);
                assert!(velocity > 400.0, "expected flick velocity, got {velocity}");
            }
            other => panic!("expected Release, got {other:?}"),
        }
        // Trailing momentum events are swallowed
        assert_eq!(
            swipe.step_bounded(
                SwipePhase::Moved,
                18.0,
                0.0,
                t1 + Duration::from_millis(48),
                true,
                1.0,
                Some((0.0, 400.0))
            ),
            Step::Consume
        );
    }

    #[test]
    fn preferences_natural_and_enabled_honored() {
        let t0 = Instant::now();

        // Disabled preference blocks trackpad swipes
        let disabled = BackSwipe::with_preferences(Preferences {
            enabled: false,
            natural: true,
        });
        assert_eq!(
            disabled.feed_wheel(&wheel_pts(-40.0, 0.0), t0, true, 1.0, Some((0.0, 400.0))),
            Step::Pass
        );

        // Natural scrolling ON: NSH negative scroll-offset delta = fingers right (+dx)
        let natural = BackSwipe::with_preferences(Preferences {
            enabled: true,
            natural: true,
        });
        assert_eq!(
            natural.feed_wheel(&wheel_pts(-30.0, 0.0), t0, true, 1.0, Some((0.0, 400.0))),
            Step::Drag(30.0)
        );

        // Natural scrolling OFF: NSH positive scroll-offset delta = fingers right (+dx)
        let classic = BackSwipe::with_preferences(Preferences {
            enabled: true,
            natural: false,
        });
        assert_eq!(
            classic.feed_wheel(&wheel_pts(30.0, 0.0), t0, true, 1.0, Some((0.0, 400.0))),
            Step::Drag(30.0)
        );

        // Mouse wheel notches (Lines) always pass through
        let lines = WheelEvent::new(
            point(px(50.0), px(50.0)),
            point(px(50.0), px(50.0)),
            WheelDelta::Lines(point(-5.0, 0.0)),
            Default::default(),
        );
        assert_eq!(
            natural.feed_wheel(&lines, t0 + Duration::from_millis(500), true, 1.0, None),
            Step::Pass
        );
    }

    #[test]
    fn wheel_stream_coasting_swallows_momentum_then_recovers() {
        let swipe = BackSwipe::with_preferences(Preferences::default());
        let t0 = Instant::now();

        assert_eq!(
            swipe.feed_wheel(&wheel_pts(-40.0, 0.0), t0, true, 1.0, Some((0.0, 400.0))),
            Step::Drag(40.0)
        );
        assert!(matches!(
            swipe.idle_release(t0 + Duration::from_millis(20)),
            Step::Release { offset, .. } if (offset - 40.0).abs() < 0.01
        ));
        // Momentum right after settle is swallowed
        assert_eq!(
            swipe.feed_wheel(
                &wheel_pts(-20.0, 0.0),
                t0 + Duration::from_millis(50),
                true,
                1.0,
                Some((0.0, 400.0))
            ),
            Step::Consume
        );
        // After a quiet pause > WHEEL_IDLE, a new gesture starts cleanly
        assert_eq!(
            swipe.feed_wheel(
                &wheel_pts(-35.0, 0.0),
                t0 + Duration::from_millis(300),
                true,
                1.0,
                Some((0.0, 400.0))
            ),
            Step::Drag(35.0)
        );
    }

    #[test]
    fn settle_and_drawer_settle_match_gpui_thresholds() {
        // Past 1/3 width closes
        assert_eq!(settle(140.0, 0.0, 390.0), (true, 390.0));
        // Under 1/3 width at rest springs back
        assert_eq!(settle(100.0, 0.0, 390.0), (false, 0.0));
        // Brisk flick past 20pt closes even under 1/3 width
        assert_eq!(settle(30.0, 520.0, 390.0), (true, 390.0));
        // Tiny flick <= 20pt does not dismiss accidentally
        assert_eq!(settle(15.0, 800.0, 390.0), (false, 0.0));

        // Drawer opening from closed
        assert!(drawer_settle(-150.0, 0.0, 240.0, false)); // visible = 90 > 80
        assert!(!drawer_settle(-180.0, 0.0, 240.0, false)); // visible = 60 <= 80
        assert!(drawer_settle(-210.0, 500.0, 240.0, false)); // flick right, visible = 30 > 20

        // Drawer closing from open
        assert!(!drawer_settle(-90.0, 0.0, 240.0, true)); // dragged 90 > 80 -> closes
        assert!(drawer_settle(-60.0, 0.0, 240.0, true)); // dragged 60 <= 80 -> stays open
        assert!(!drawer_settle(-30.0, -500.0, 240.0, true)); // flick left > 20 -> closes
    }

    #[test]
    fn row_swipe_decisions_and_mouse_drag() {
        assert_eq!(settle_row_swipe(40.0, 0.0, true), RowSwipeDecision::None);
        assert_eq!(settle_row_swipe(85.0, 0.0, true), RowSwipeDecision::ToggleRead);
        assert_eq!(settle_row_swipe(180.0, 0.0, true), RowSwipeDecision::ToggleStar);
        assert_eq!(settle_row_swipe(-85.0, 0.0, true), RowSwipeDecision::Archive);
        assert_eq!(settle_row_swipe(-180.0, 0.0, true), RowSwipeDecision::Trash);
        assert_eq!(settle_row_swipe(-85.0, 0.0, false), RowSwipeDecision::Trash);
        assert_eq!(settle_row_swipe(-30.0, -500.0, true), RowSwipeDecision::Archive);

        let mut drag = MouseDrag::default();
        let t0 = Instant::now();
        drag.press((100.0, 100.0), true, t0);
        assert_eq!(drag.move_to((104.0, 100.0), true, t0 + Duration::from_millis(8)), Step::Pass);
        assert_eq!(
            drag.move_to((120.0, 102.0), true, t0 + Duration::from_millis(16)),
            Step::Drag(20.0)
        );
        assert!(matches!(
            drag.release(t0 + Duration::from_millis(24)),
            Step::Release { offset, .. } if (offset - 20.0).abs() < 0.01
        ));
    }

    #[test]
    fn macos_trackpad_phases_preserve_flick_velocity_and_swallow_momentum() {
        let swipe = BackSwipe::with_preferences(Preferences {
            enabled: true,
            natural: true,
        });
        let t0 = Instant::now();
        let sample = |phase, momentum, raw_dx, raw_dy, ms, natural| TrackpadScroll {
            phase,
            momentum,
            raw_dx,
            raw_dy,
            natural,
            timestamp: t0 + Duration::from_millis(ms),
        };

        // MayBegin passes through cleanly without locking
        assert_eq!(
            swipe.feed_trackpad(
                sample(TrackpadPhase::MayBegin, TrackpadPhase::None, 0.0, 0.0, 0, true),
                true,
                0.0,
                Some((-500.0, 500.0)),
                true,
            ),
            Step::Pass
        );
        // Began with tiny movement stays undecided
        assert_eq!(
            swipe.feed_trackpad(
                sample(TrackpadPhase::Began, TrackpadPhase::None, 4.0, 0.5, 8, true),
                true,
                0.0,
                Some((-500.0, 500.0)),
                true,
            ),
            Step::Pass
        );
        // Changed crosses SWIPE_DECISION (> 6pt, > 1.5x vertical) -> locks right
        assert_eq!(
            swipe.feed_trackpad(
                sample(TrackpadPhase::Changed, TrackpadPhase::None, 16.0, 1.0, 16, true),
                true,
                0.0,
                Some((-500.0, 500.0)),
                true,
            ),
            Step::Drag(20.0)
        );
        assert_eq!(
            swipe.feed_trackpad(
                sample(TrackpadPhase::Changed, TrackpadPhase::None, 30.0, 0.0, 32, true),
                true,
                0.0,
                Some((-500.0, 500.0)),
                true,
            ),
            Step::Drag(50.0)
        );
        // Fingers lift with zero delta -> immediate Release with real flick velocity!
        match swipe.feed_trackpad(
            sample(TrackpadPhase::Ended, TrackpadPhase::None, 0.0, 0.0, 40, true),
            true,
            0.0,
            Some((-500.0, 500.0)),
            true,
        ) {
            Step::Release { offset, velocity } => {
                assert!((offset - 50.0).abs() < 0.01);
                assert!(
                    velocity > 1000.0,
                    "expected brisk flick velocity > 1000 pt/s, got {velocity}"
                );
                assert_eq!(settle(offset, velocity, 500.0), (true, 500.0));
            }
            other => panic!("expected Release on Ended, got {other:?}"),
        }
        assert!(swipe.is_coasting());

        // All trailing AppKit momentum events are swallowed until momentum Ended
        assert_eq!(
            swipe.feed_trackpad(
                sample(TrackpadPhase::None, TrackpadPhase::Began, 22.0, 0.0, 48, true),
                true,
                0.0,
                Some((-500.0, 500.0)),
                true,
            ),
            Step::Consume
        );
        assert_eq!(
            swipe.feed_trackpad(
                sample(TrackpadPhase::None, TrackpadPhase::Changed, 12.0, 0.0, 64, true),
                true,
                0.0,
                Some((-500.0, 500.0)),
                true,
            ),
            Step::Consume
        );
        assert_eq!(
            swipe.feed_trackpad(
                sample(TrackpadPhase::None, TrackpadPhase::Ended, 0.0, 0.0, 200, true),
                true,
                0.0,
                Some((-500.0, 500.0)),
                true,
            ),
            Step::Consume
        );
        assert!(!swipe.is_coasting());

        // Next gesture: leftward swipe also works when lock_side = true and never crosses 0
        assert_eq!(
            swipe.feed_trackpad(
                sample(TrackpadPhase::Began, TrackpadPhase::None, -24.0, 0.0, 260, true),
                true,
                0.0,
                Some((-500.0, 500.0)),
                true,
            ),
            Step::Drag(-24.0)
        );
        // Reversing right past 0 clamps at 0 instead of flipping sides
        assert_eq!(
            swipe.feed_trackpad(
                sample(TrackpadPhase::Changed, TrackpadPhase::None, 40.0, 0.0, 276, true),
                true,
                0.0,
                Some((-500.0, 500.0)),
                true,
            ),
            Step::Drag(0.0)
        );
    }

    #[test]
    fn idle_release_preserves_flick_velocity_past_wheel_idle() {
        let swipe = BackSwipe::with_preferences(Preferences::default());
        let t0 = Instant::now();
        // Simulate a fast two-finger flick on a phase-less wheel stream (30pt over 16ms = 1875pt/s)
        assert_eq!(
            swipe.feed_wheel(&wheel_pts(-15.0, 0.0), t0, true, 0.0, Some((-500.0, 500.0))),
            Step::Drag(15.0)
        );
        assert_eq!(
            swipe.feed_wheel(
                &wheel_pts(-30.0, 0.0),
                t0 + Duration::from_millis(16),
                true,
                0.0,
                Some((-500.0, 500.0))
            ),
            Step::Drag(45.0)
        );
        // Even though WHEEL_IDLE (105ms) > STILL (100ms), idle_release evaluates velocity at
        // the last movement sample so flick-to-close triggers properly.
        match swipe.idle_release(t0 + Duration::from_millis(16) + WHEEL_IDLE) {
            Step::Release { offset, velocity } => {
                assert!((offset - 45.0).abs() < 0.01);
                assert!(
                    velocity > 400.0,
                    "idle_release must preserve flick velocity (>400), got {velocity}"
                );
                assert_eq!(settle(offset, velocity, 500.0), (true, 500.0));
            }
            other => panic!("expected Release, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod spring_arrival_tests {
    use super::*;

    #[test]
    fn brisk_flick_dismisses_rapidly_instead_of_waiting_for_subpixel_rest() {
        // Brisk two-finger flick on a 650pt reader (~100pt travel, 1800 pt/s velocity).
        let dur = spring_dismiss_duration(100.0, 650.0, 1800.0, 220.0);
        assert!(
            dur <= Duration::from_millis(260),
            "brisk flick should clear edge quickly, got {dur:?}"
        );
        // Drag past 1/3 with zero release velocity still settles well under 290ms (vs ~950ms).
        let slow = spring_dismiss_duration(260.0, 650.0, 0.0, 220.0);
        assert!(
            slow <= Duration::from_millis(290),
            "slow release should settle promptly, got {slow:?}"
        );
    }
}
