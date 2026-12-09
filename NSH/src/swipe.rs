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
    collections::VecDeque,
    rc::Rc,
    sync::OnceLock,
    time::{Duration, Instant},
};

#[cfg(target_os = "macos")]
use std::process::Command;

use nsh_core::{
    PanActivation, PanDirection, WheelDelta, WheelEvent,
    element::{AnimatedValue, PanEvent, Spring},
    prelude::*,
};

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
        match self.bounds {
            Some((min, max)) => offset.clamp(min, max),
            None => self.direction * (self.direction * offset).max(0.0),
        }
    }

    fn lifted(&mut self, now: Instant, coast: bool) -> Step {
        match self.state {
            State::Tracking => {
                self.state = if coast { State::Coasting } else { State::Idle };
                self.coast_until = coast.then(|| now + COAST_COOLDOWN);
                let velocity = self.velocity(now);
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
                gesture.start_bounded(can_start && self.preferences.enabled, allowed_dir, bounds, now);
                Step::Pass
            }
            SwipePhase::Cancelled => gesture.cancel(),
            SwipePhase::Moved => gesture.moved(dx, dy, now),
            SwipePhase::Ended => gesture.lifted(now, true),
        }
    }

    /// Feeds an NSH [`WheelEvent`] from `on_wheel`.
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
        self.feed_stream_delta(dx, dy, now, can_start, allowed_dir, bounds)
    }

    fn feed_stream_delta(
        &self,
        dx: f32,
        dy: f32,
        now: Instant,
        can_start: bool,
        allowed_dir: f32,
        bounds: Option<(f32, f32)>,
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
                now,
            );
        }

        gesture.moved(dx, dy, now)
    }

    /// Called when no further `WheelEvent` arrived within [`WHEEL_IDLE`]: settles any active
    /// tracking gesture and enters coasting to swallow trailing momentum.
    pub fn idle_release(&self, now: Instant) -> Step {
        let mut gesture = self.gesture.borrow_mut();
        gesture.lifted(now, true)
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
        self.gesture.start_bounded(can_start, allowed_dir, bounds, now);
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
    let end = d.x.spring(-DRAWER_WIDTH, drawer_spring(None));
    spawn(async move {
        if end.await && d.epoch.get_untracked() == next_epoch {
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
        let end = d.x.spring(-DRAWER_WIDTH, drawer_spring(Some(velocity)));
        spawn(async move {
            if end.await && d.epoch.get_untracked() == next_epoch {
                d.visible.set(false);
            }
        });
    }
}

// MARK: - Reusable Swipe-Back Page Container

/// Wraps a dismissible page/layer (Reader, Smart Bundle, Search view, Chat timeline, Calendar
/// event detail) with unified two-finger trackpad swipe (`on_wheel`) and horizontal mouse/touch
/// drag (`pan_values` + `PanActivation::direction(PanDirection::Right)`), driving a native 120Hz
/// `AnimatedValue` + `Spring` (`PAGE` 300ms).
pub fn swipe_back_page(
    test_id: &'static str,
    enabled: impl Fn() -> bool + Copy + 'static,
    width_hint: impl Fn() -> f32 + Copy + 'static,
    open_from_right: bool,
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

    // Clamped translation: pages only slide rightward (>= 0) when dismissing.
    let clamped_x = offset.interpolate(&[0.0, 2400.0], &[0.0, 2400.0]);
    let measured_width = Rc::new(Cell::new(width_hint().max(240.0)));
    let wheel_swipe = Rc::new(BackSwipe::default());
    let wheel_gen = Rc::new(Cell::new(0u64));
    let closing_gen = Rc::new(Cell::new(0u64));

    let finish_settle = {
        let measured_width = measured_width.clone();
        let closing_gen = closing_gen.clone();
        let on_close = on_close.clone();
        move |pos: f32, velocity: f32| {
            let width = measured_width.get().max(1.0);
            let pos = pos.clamp(0.0, width);
            let (dismiss, target) = settle(pos, velocity, width);
            let epoch = closing_gen.get().wrapping_add(1);
            closing_gen.set(epoch);
            if dismiss {
                let end = offset.spring(target.max(width), page_spring(Some(velocity)));
                let on_close = on_close.clone();
                let closing_gen = closing_gen.clone();
                spawn(async move {
                    if end.await && closing_gen.get() == epoch {
                        on_close();
                        offset.set(0.0);
                    }
                });
            } else {
                let _ = offset.spring(0.0, page_spring(Some(velocity)));
            }
        }
    };

    let finish_pan = finish_settle.clone();
    let finish_wheel = finish_settle;
    let wheel_for_pan_start = wheel_swipe.clone();
    let wheel_gen_for_pan_start = wheel_gen.clone();
    let closing_gen_for_pan = closing_gen.clone();
    let width_for_layout = measured_width.clone();

    view()
        .flex_1()
        .min_w(px(0.0))
        .test_id(test_id)
        .bind_translate_x(&clamped_x)
        .on_layout(move |bounds: &Bounds<Points>| {
            if bounds.size.width.0 > 1.0 {
                width_for_layout.set(bounds.size.width.0);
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
        })
        .on_pan_end(move |e: &PanEvent| {
            if !enabled() {
                offset.set(0.0);
                return;
            }
            if e.cancelled {
                let _ = offset.spring(0.0, page_spring(None));
                return;
            }
            let pos = e.value_x.unwrap_or(e.translation.x.0).max(0.0);
            finish_pan(pos, e.velocity_x);
        })
        .on_wheel({
            let wheel_swipe = wheel_swipe;
            let wheel_gen = wheel_gen;
            let measured_width = measured_width;
            let closing_gen = closing_gen;
            move |e: &WheelEvent| {
                let width = measured_width.get().max(1.0);
                let step = wheel_swipe.feed_wheel(
                    e,
                    Instant::now(),
                    enabled(),
                    1.0,
                    Some((0.0, width)),
                );
                match step {
                    Step::Drag(x) => {
                        closing_gen.set(closing_gen.get().wrapping_add(1));
                        offset.set(x.max(0.0));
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
                    }
                    Step::Pass | Step::Consume => {}
                }
            }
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
    let wheel_for_pan = wheel_swipe.clone();
    let wheel_gen_for_pan = wheel_gen.clone();

    view()
        .absolute()
        .left(px(0.0))
        .top(px(0.0))
        .bottom(px(0.0))
        .w(px(20.0))
        .test_id("compact-drawer-edge")
        .pointer_events(move || {
            let compact = window().width.0 > 0.0 && window().width.0 < COMPACT_WIDTH;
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
            let compact = window().width.0 > 0.0 && window().width.0 < COMPACT_WIDTH;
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
        .on_wheel(move |e: &WheelEvent| {
            let compact = window().width.0 > 0.0 && window().width.0 < COMPACT_WIDTH;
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
        let clamped_x = d.x.interpolate(&[-DRAWER_WIDTH, 0.0], &[-DRAWER_WIDTH, 0.0]);
        let scrim_opacity = d.x.interpolate(&[-DRAWER_WIDTH, 0.0], &[0.0, 1.0]);
        let wheel_swipe = Rc::new(BackSwipe::default());
        let wheel_gen = Rc::new(Cell::new(0u64));
        let wheel_for_pan = wheel_swipe.clone();
        let wheel_gen_for_pan = wheel_gen.clone();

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
                .on_wheel(move |e: &WheelEvent| {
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
                        .w(px(DRAWER_WIDTH))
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
pub fn swipeable_row(
    conv_id: String,
    unread: bool,
    starred: bool,
    can_archive: bool,
    enabled: impl Fn() -> bool + Copy + 'static,
    row_content: View,
) -> View {
    let s = store::store();
    let drag_x = animated_value(0.0);
    let clamped_x = drag_x.interpolate(&[-ROW_MAX_DRAG, ROW_MAX_DRAG], &[-ROW_MAX_DRAG, ROW_MAX_DRAG]);

    // Opaque backing under the sliding row content: transparent at rest so the tray hairline and
    // flat row aesthetic stay 100% untouched, opaque as soon as the row begins sliding.
    let card_cover = drag_x.interpolate(&[-6.0, -1.0, 0.0, 1.0, 6.0], &[1.0, 1.0, 0.0, 1.0, 1.0]);

    // Reveal opacities for leading (right swipe) and trailing (left swipe) action strips.
    let read_opacity = drag_x.interpolate(&[0.0, 14.0, 68.0, 145.0, 165.0], &[0.0, 0.5, 1.0, 1.0, 0.0]);
    let star_opacity = drag_x.interpolate(&[140.0, 165.0, ROW_MAX_DRAG], &[0.0, 1.0, 1.0]);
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

    let wheel_swipe = Rc::new(BackSwipe::default());
    let wheel_gen = Rc::new(Cell::new(0u64));
    let committed = Rc::new(Cell::new(false));

    let settle_action = {
        let conv_id = conv_id.clone();
        let committed = committed.clone();
        move |pos: f32, velocity: f32| {
            if committed.get() {
                return;
            }
            match settle_row_swipe(pos, velocity, can_archive) {
                RowSwipeDecision::ToggleRead => {
                    store::toggle_read(conv_id.clone());
                    store::show_toast(
                        if unread {
                            "Marked as read"
                        } else {
                            "Marked as unread"
                        },
                        None,
                        false,
                    );
                    let _ = drag_x.spring(0.0, row_spring(Some(velocity)));
                }
                RowSwipeDecision::ToggleStar => {
                    store::toggle_star(conv_id.clone());
                    store::show_toast(
                        if starred { "Removed star" } else { "Starred" },
                        None,
                        false,
                    );
                    let _ = drag_x.spring(0.0, row_spring(Some(velocity)));
                }
                RowSwipeDecision::Archive => {
                    committed.set(true);
                    let end = drag_x.spring(-ROW_MAX_DRAG, row_spring(Some(velocity)));
                    let id = conv_id.clone();
                    spawn(async move {
                        let _ = end.await;
                        store::archive(id);
                    });
                }
                RowSwipeDecision::Trash => {
                    committed.set(true);
                    let end = drag_x.spring(-ROW_MAX_DRAG, row_spring(Some(velocity)));
                    let id = conv_id.clone();
                    spawn(async move {
                        let _ = end.await;
                        store::trash(id);
                    });
                }
                RowSwipeDecision::None => {
                    let _ = drag_x.spring(0.0, row_spring(Some(velocity)));
                }
            }
        }
    };

    let settle_pan = settle_action.clone();
    let settle_wheel = settle_action;
    let wheel_for_pan = wheel_swipe.clone();
    let wheel_gen_for_pan = wheel_gen.clone();
    let id_for_hover_pan = conv_id.clone();
    let id_for_hover_wheel = conv_id.clone();
    let s_pan = s.clone();
    let s_wheel = s;

    view()
        .relative()
        .overflow_hidden()
        .rounded(px(10.0))
        .test_id(&format!("swipe-row-{conv_id}"))
        // Leading (right-swipe) reveal: Read/Unread
        .child(
            view()
                .absolute()
                .inset_0()
                .rounded(px(10.0))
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
                .rounded(px(10.0))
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
                    .rounded(px(10.0))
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
                .rounded(px(10.0))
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
        )
        // Sliding foreground row card
        .child(
            view()
                .relative()
                .rounded(px(10.0))
                .bind_translate_x(&clamped_x)
                .pan_values(Some(&drag_x), None)
                .pan_activation(PanActivation::horizontal(px(10.0), px(10.0)))
                .pan_enabled(enabled)
                .on_pan_start(move |_: &PanEvent| {
                    wheel_for_pan.reset();
                    wheel_gen_for_pan.set(wheel_gen_for_pan.get().wrapping_add(1));
                    drag_x.stop();
                    if s_pan.hovered_id.get_untracked().as_deref()
                        == Some(id_for_hover_pan.as_str())
                    {
                        s_pan.hovered_id.set(None);
                    }
                })
                .on_pan_end(move |e: &PanEvent| {
                    if !enabled() {
                        drag_x.set(0.0);
                        return;
                    }
                    if e.cancelled {
                        let _ = drag_x.spring(0.0, row_spring(None));
                        return;
                    }
                    let pos = e
                        .value_x
                        .unwrap_or(e.translation.x.0)
                        .clamp(-ROW_MAX_DRAG, ROW_MAX_DRAG);
                    settle_pan(pos, e.velocity_x);
                })
                .on_wheel(move |e: &WheelEvent| {
                    let step = wheel_swipe.feed_wheel(
                        e,
                        Instant::now(),
                        enabled(),
                        0.0,
                        Some((-ROW_MAX_DRAG, ROW_MAX_DRAG)),
                    );
                    match step {
                        Step::Drag(x) => {
                            if s_wheel.hovered_id.get_untracked().as_deref()
                                == Some(id_for_hover_wheel.as_str())
                            {
                                s_wheel.hovered_id.set(None);
                            }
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
                            let _ = drag_x.spring(0.0, row_spring(None));
                        }
                        Step::Pass | Step::Consume => {}
                    }
                })
                // Solid card backdrop visible only while sliding so revealed colors never bleed through.
                .child(
                    view()
                        .absolute()
                        .inset_0()
                        .rounded(px(10.0))
                        .bg(Colors::card())
                        .bind_opacity(&card_cover)
                        .pointer_events(PointerEvents::None),
                )
                .child(row_content),
        )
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
}
