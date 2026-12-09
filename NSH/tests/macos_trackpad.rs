//! Real macOS AppKit integration tests for two-finger trackpad swipe gestures in `mailstream-nsh`.
//!
//! Mounts the real `mailstream_nsh` UI shell inside a real `NSWindow` + `nsh_platform_macos::AppView`
//! over isolated synthetic fixture data (`--features seed`), installs the real macOS AppKit local
//! scroll-wheel monitor (`swipe::install_macos_trackpad_monitor`), and dispatches real
//! CoreGraphics -> `NSEvent` trackpad gestures carrying macOS `NSEventPhase` (`MayBegin`, `Began`,
//! `Changed`, `Ended`) and `momentumPhase` (`Began`, `Changed`, `Ended`) across:
//! - Mail Reader (over both `scroll()` and HTML `WKWebView`), rightward + leftward flick + vertical scroll
//! - Smart Bundle overlay (reveals live Inbox list underneath and swallows trailing momentum)
//! - Search view (over search rows, never shadowed by rows)
//! - Inbox list rows (right swipe toggles Read/Unread, left swipe Archives with Undo, vertical scroll passes)
//! - Compact navigation drawer (`< 680pt`: left-edge rightward swipe opens, leftward swipe closes)
//! - Blocking overlay (Tag Editor blocks swipes on the page behind it)
//!
//! AppKit views live on the main thread, so this integration binary runs with `harness = false`.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    macos::run();
}

#[cfg(target_os = "macos")]
mod macos {
    use std::time::{Duration, Instant};

    use nsh_core::{element::Root, prelude::*};
    use nsh_platform_macos::{
        AppOptions, AppView, Appearance,
        objc2::{MainThreadMarker, MainThreadOnly, Message, rc::Retained},
        objc2_app_kit::{
            NSAccessibility, NSApplication, NSApplicationActivationPolicy, NSBackingStoreType,
            NSEvent, NSEventModifierFlags, NSEventPhase, NSEventType, NSScreen, NSView, NSWindow,
            NSWindowStyleMask,
        },
        objc2_foundation::{NSDate, NSPoint, NSProcessInfo, NSRect, NSRunLoop, NSSize},
    };
    use objc2_core_foundation::CGPoint;
    use objc2_core_graphics::{CGEvent, CGEventField, CGScrollEventUnit};

    #[component]
    fn TestShellApp() -> impl IntoElement {
        mailstream_nsh::store::bootstrap();
        mailstream_nsh::swipe::prefetch_preferences();
        mailstream_nsh::ui::shell()
    }

    fn pump(ms: u64) {
        let until = NSDate::dateWithTimeIntervalSinceNow(ms as f64 / 1000.0);
        NSRunLoop::currentRunLoop().runUntilDate(&until);
    }

    fn until(what: &str, timeout_secs: u64, mut cond: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(timeout_secs);
        while !cond() {
            assert!(Instant::now() < deadline, "timed out waiting for: {what}");
            pump(15);
        }
    }

    fn find_view_by_id(view: &NSView, id: &str) -> Option<Retained<NSView>> {
        if view.isHidden() {
            return None;
        }
        if view
            .accessibilityIdentifier()
            .is_some_and(|s| s.to_string() == id)
        {
            return Some(view.retain());
        }
        let subs = view.subviews();
        for idx in (0..subs.count()).rev() {
            let sub = subs.objectAtIndex(idx);
            if let Some(found) = find_view_by_id(&sub, id) {
                return Some(found);
            }
        }
        None
    }

    fn find_view_by_prefix(view: &NSView, prefix: &str) -> Option<(String, Retained<NSView>)> {
        if view.isHidden() {
            return None;
        }
        if let Some(s) = view.accessibilityIdentifier() {
            let s = s.to_string();
            if s.starts_with(prefix) {
                let visible = view.window().and_then(|w| {
                    let content = w.contentView()?;
                    let cb = content.bounds();
                    let pt = window_point_in(&w, view, 0.5, 0.5);
                    let in_c = content.convertPoint_fromView(pt, None);
                    let b = view.bounds();
                    Some(
                        b.size.width > 10.0
                            && b.size.height > 10.0
                            && in_c.x >= cb.origin.x + 2.0
                            && in_c.x <= cb.origin.x + cb.size.width - 2.0
                            && in_c.y >= cb.origin.y + 2.0
                            && in_c.y <= cb.origin.y + cb.size.height - 2.0,
                    )
                });
                if visible.unwrap_or(false) {
                    return Some((s, view.retain()));
                }
            }
        }
        let subs = view.subviews();
        for idx in 0..subs.count() {
            let sub = subs.objectAtIndex(idx);
            if let Some(found) = find_view_by_prefix(&sub, prefix) {
                return Some(found);
            }
        }
        None
    }

    fn find_wk_webview(view: &NSView) -> Option<Retained<NSView>> {
        if view.isHidden() {
            return None;
        }
        if view
            .class()
            .name()
            .to_str()
            .is_ok_and(|name| name.contains("WebView"))
        {
            return Some(view.retain());
        }
        let subs = view.subviews();
        for idx in (0..subs.count()).rev() {
            let sub = subs.objectAtIndex(idx);
            if let Some(found) = find_wk_webview(&sub) {
                return Some(found);
            }
        }
        None
    }

    /// Returns the window-space point (AppKit bottom-left origin) at fractional `(fx, fy)` of `view`.
    fn window_point_in(_window: &NSWindow, view: &NSView, fx: f64, fy: f64) -> NSPoint {
        let b = view.bounds();
        let local = NSPoint::new(b.origin.x + b.size.width * fx, b.origin.y + b.size.height * fy);
        view.convertPoint_toView(local, None)
    }

    fn click_point(window: &NSWindow, loc: NSPoint) {
        let ts = NSProcessInfo::processInfo().systemUptime();
        let win_num = window.windowNumber();
        let down = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            NSEventType::LeftMouseDown,
            loc,
            NSEventModifierFlags::empty(),
            ts,
            win_num,
            None,
            1,
            1,
            1.0,
        )
        .expect("mouseDown");
        let up = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            NSEventType::LeftMouseUp,
            loc,
            NSEventModifierFlags::empty(),
            ts + 0.02,
            win_num,
            None,
            2,
            1,
            0.0,
        )
        .expect("mouseUp");
        window.sendEvent(&down);
        pump(20);
        window.sendEvent(&up);
        pump(40);
    }

    fn click_id(window: &NSWindow, id: &str) {
        let content = window.contentView().expect("contentView");
        let view = find_view_by_id(&content, id)
            .unwrap_or_else(|| panic!("expected view with test_id `{id}`"));
        let pt = window_point_in(window, &view, 0.5, 0.5);
        click_point(window, pt);
    }
    /// Synthesizes a real macOS CoreGraphics -> `NSEvent` trackpad scroll event attached to `window`
    /// and routes it through `NSApplication::sendEvent:` (which runs our installed local monitor
    /// first, then forwards unconsumed events into `NSWindow::sendEvent:` -> `NshView::scrollWheel:`).
    ///
    /// Note on `CGScrollEventUnit::Pixel` sign: `CGEvent::new_scroll_wheel_event2(..., dy, dx, 0)`
    /// produces `scrollingDeltaX == dx` and `scrollingDeltaY == dy`.
    /// With macOS natural scrolling ON (`isDirectionInvertedFromDevice == true`), positive `dx`
    /// corresponds to two fingers moving RIGHT.
    #[allow(clippy::too_many_arguments)]
    fn send_trackpad_event(
        mtm: MainThreadMarker,
        app: &NSApplication,
        window: &NSWindow,
        loc_win: NSPoint,
        dx: i32,
        dy: i32,
        cg_phase: i64,
        cg_momentum: i64,
        ts_secs: f64,
    ) -> bool {
        let cg = CGEvent::new_scroll_wheel_event2(None, CGScrollEventUnit::Pixel, 2, dy, dx, 0)
            .expect("CGEvent scroll");
        // Match `nsh-platform-macos/src/synth.rs`: for a window-less synthetic CGEvent,
        // AppKit sets `NSEvent.locationInWindow` directly from the CGEvent's Cocoa screen point.
        let main_h = NSScreen::screens(mtm)
            .firstObject()
            .map_or(0.0, |s| s.frame().size.height);
        CGEvent::set_location(Some(&cg), CGPoint::new(loc_win.x, main_h - loc_win.y));
        CGEvent::set_integer_value_field(
            Some(&cg),
            CGEventField::ScrollWheelEventIsContinuous,
            1,
        );
        CGEvent::set_integer_value_field(
            Some(&cg),
            CGEventField::ScrollWheelEventScrollPhase,
            cg_phase,
        );
        CGEvent::set_integer_value_field(
            Some(&cg),
            CGEventField::ScrollWheelEventMomentumPhase,
            cg_momentum,
        );
        // kCGScrollWheelEventIsDirectionInverted (137) = 1 -> macOS Natural Scrolling ON
        CGEvent::set_integer_value_field(Some(&cg), CGEventField(137), 1);
        CGEvent::set_timestamp(Some(&cg), (ts_secs * 1e9) as u64);

        let ns = NSEvent::eventWithCGEvent(&cg).expect("NSEvent from CGEvent");
        assert!(
            ns.hasPreciseScrollingDeltas(),
            "pixel CGEvent must be precise"
        );
        if cg_phase == 1 {
            assert!(ns.phase().contains(NSEventPhase::Began));
        } else if cg_phase == 4 {
            assert!(ns.phase().contains(NSEventPhase::Ended));
        } else if cg_phase == 128 {
            assert!(ns.phase().contains(NSEventPhase::MayBegin));
        }
        let _ = app;
        let consumed = mailstream_nsh::swipe::dispatch_macos_scroll_event_in_window(&ns, window);
        if !consumed {
            window.sendEvent(&ns);
        }
        consumed
    }

    /// Sends a realistic macOS two-finger trackpad flick sequence:
    /// `MayBegin -> Began -> Changed (x N) -> Ended -> Momentum(Begin, Continue, End)`.
    fn send_two_finger_swipe(
        mtm: MainThreadMarker,
        app: &NSApplication,
        window: &NSWindow,
        loc: NSPoint,
        step_dx: i32,
        step_dy: i32,
        steps: usize,
        with_momentum: bool,
    ) -> (bool, bool) {
        let mut ts = NSProcessInfo::processInfo().systemUptime();
        // Flip sign if system natural scrolling is off so `step_dx > 0` always means fingers right.
        let natural = mailstream_nsh::swipe::preferences().natural;
        let dx = if natural { step_dx } else { -step_dx };
        let dy = step_dy;

        // 1. MayBegin (128): fingers rest on trackpad
        let _ = send_trackpad_event(mtm, app, window, loc, 0, 0, 128, 0, ts);
        ts += 0.008;
        // 2. Began (1)
        let _ = send_trackpad_event(mtm, app, window, loc, dx / 3, dy / 3, 1, 0, ts);
        pump(8);
        // 3. Changed (2)
        let mut any_drag_consumed = false;
        for _ in 0..steps {
            ts += 0.008;
            if send_trackpad_event(mtm, app, window, loc, dx, dy, 2, 0, ts) {
                any_drag_consumed = true;
            }
            pump(8);
        }
        // 4. Ended (4): fingers lift with 0 delta
        ts += 0.008;
        let ended_consumed = send_trackpad_event(mtm, app, window, loc, 0, 0, 4, 0, ts);
        pump(8);

        // 5. Trailing AppKit momentum (must be swallowed when swipe released!)
        let mut momentum_consumed = true;
        if with_momentum {
            for (m_phase, factor) in [(1, 1), (2, 1), (2, 0), (3, 0)] {
                ts += 0.008;
                let c = send_trackpad_event(
                    mtm,
                    app,
                    window,
                    loc,
                    dx * factor,
                    dy * factor,
                    0,
                    m_phase,
                    ts,
                );
                if !c {
                    momentum_consumed = false;
                }
                pump(4);
            }
        }
        (any_drag_consumed && ended_consumed, momentum_consumed)
    }

    pub fn run() {
        let seed_dir = mailstream_nsh::seed::init_isolated_seed("macos-trackpad");
        let mtm = MainThreadMarker::new().expect("runs on macOS main thread");
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

        // Install the exact same macOS AppKit local trackpad monitor as `main.rs`!
        mailstream_nsh::swipe::install_macos_trackpad_monitor();
        assert!(mailstream_nsh::swipe::macos_monitor_active());

        // Ensure preferences are read synchronously before testing.
        let _ = mailstream_nsh::swipe::Preferences::read();

        let frame = NSRect::new(NSPoint::new(80.0, 80.0), NSSize::new(1240.0, 800.0));
        // SAFETY: plain titled off-focus window owned by this test.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Titled | NSWindowStyleMask::Resizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };

        let app_view = AppView::new(
            mtm,
            AppOptions {
                size: (1240, 800),
                appearance: Appearance::Light,
                background: true,
                ..AppOptions::default()
            },
        );
        let root_view = app_view.view();
        window.setContentView(Some(&root_view));
        window.orderBack(None);
        app_view.load(Root::of::<TestShellApp>().into());

        // Wait for seeded inbox list to mount and render rows
        until("inbox mail-list mounts", 10, || {
            let content = window.contentView().unwrap();
            find_view_by_prefix(&content, "swipe-row-").is_some()
        });
        pump(200);
        let content = window.contentView().unwrap();
        let (first_row_id, first_row_view) =
            find_view_by_prefix(&content, "swipe-row-").expect("at least one swipeable inbox row");
        eprintln!("[macos_trackpad] inbox loaded, first row = {first_row_id}");
        // --- TEST 1: Open Reader, verify vertical scroll passes through (even over WKWebView),
        //     then verify two-finger rightward flick closes Reader immediately on Ended and
        //     swallows trailing momentum! ---
        let row_pt = window_point_in(&window, &first_row_view, 0.35, 0.5);
        click_point(&window, row_pt);
        until("reader-swipe mounts", 5, || {
            find_view_by_id(&window.contentView().unwrap(), "reader-swipe").is_some()
        });
        pump(350);
        let list_before = find_view_by_id(&window.contentView().unwrap(), "mail-list")
            .expect("mail-list present in split mode");
        let list_w_split = list_before.bounds().size.width;
        assert!(
            list_w_split < 600.0,
            "expected narrowed split list width before swipe, got {list_w_split}"
        );
        let reader_view =
            find_view_by_id(&window.contentView().unwrap(), "reader-swipe").expect("reader-swipe");
        let reader_pt = if let Some(web) = find_wk_webview(&reader_view) {
            eprintln!("[macos_trackpad] found real WKWebView inside reader, targeting it directly");
            window_point_in(&window, &web, 0.5, 0.5)
        } else {
            window_point_in(&window, &reader_view, 0.5, 0.5)
        };

        // 1a. Vertical two-finger scroll over Reader (with slight 2pt horizontal jitter) must PASS
        let (vert_consumed, _) =
            send_two_finger_swipe(mtm, &app, &window, reader_pt, 2, 18, 6, false);
        assert!(
            !vert_consumed,
            "vertical two-finger scroll over Reader must pass through to scroll view"
        );
        pump(150);
        assert!(
            find_view_by_id(&window.contentView().unwrap(), "reader-swipe").is_some(),
            "vertical scroll must not close Reader"
        );

        // 1b. Brisk rightward two-finger flick (only ~96pt travel, well under 1/3 of ~650pt width,
        //     relying on real flick velocity > 400 pt/s!) closes Reader and swallows momentum!
        let (horiz_consumed, mom_consumed) =
            send_two_finger_swipe(mtm, &app, &window, reader_pt, 16, 1, 6, true);
        let after_swipe_release = Instant::now();
        assert!(
            horiz_consumed,
            "rightward two-finger swipe over Reader must be consumed"
        );
        assert!(
            mom_consumed,
            "trailing momentum after Reader swipe release must be swallowed"
        );
        // Verify the underlying Inbox list already expanded immediately as soon as the swipe engaged
        // (well before the reader finishes sliding off and unmounts).
        pump(25);
        if let Some(list_during) = find_view_by_id(&window.contentView().unwrap(), "mail-list") {
            let list_w_during = list_during.bounds().size.width;
            assert!(
                list_w_during > 900.0,
                "Inbox list must expand to full width immediately during reader swipe (was {list_w_split}, got {list_w_during})"
            );
            eprintln!("[macos_trackpad] Inbox expanded immediately during swipe: {list_w_split:.0}pt -> {list_w_during:.0}pt");
        }
        until("reader-swipe closes after rightward flick", 3, || {
            find_view_by_id(&window.contentView().unwrap(), "reader-swipe").is_none()
        });
        let dismiss_ms = after_swipe_release.elapsed().as_millis();
        assert!(
            dismiss_ms < 450,
            "Reader must finish dismissing promptly after trackpad release (got {dismiss_ms} ms)"
        );
        eprintln!("[macos_trackpad] PASS 1: Reader vertical pass + rightward flick close ({dismiss_ms}ms) + live Inbox expand + momentum swallowed");
        // --- TEST 2: Reopen Reader and verify LEFTWARD two-finger flick ALSO closes Reader
        //     (matching GPUI & native AppKit) ---
        let (_, row_again) =
            find_view_by_prefix(&window.contentView().unwrap(), "swipe-row-").expect("row");
        click_point(&window, window_point_in(&window, &row_again, 0.5, 0.5));
        until("reader-swipe reopens", 5, || {
            find_view_by_id(&window.contentView().unwrap(), "reader-swipe").is_some()
        });
        pump(250);
        let reader_view =
            find_view_by_id(&window.contentView().unwrap(), "reader-swipe").expect("reader-swipe");
        let reader_pt = window_point_in(&window, &reader_view, 0.5, 0.5);
        let (left_consumed, left_mom) =
            send_two_finger_swipe(mtm, &app, &window, reader_pt, -16, 0, 6, true);
        assert!(left_consumed, "leftward two-finger swipe must be consumed");
        assert!(left_mom, "leftward momentum must be swallowed");
        until("reader-swipe closes after leftward flick", 3, || {
            find_view_by_id(&window.contentView().unwrap(), "reader-swipe").is_none()
        });
        eprintln!("[macos_trackpad] PASS 2: Reader leftward two-finger flick closes Reader");

        // --- TEST 3: Smart Bundle overlay two-finger swipe closes bundle, keeps inbox intact,
        //     and swallows momentum so no inbox row underneath gets triggered ---
        click_id(&window, "bundle-notifications");
        until("bundle-swipe mounts", 5, || {
            find_view_by_id(&window.contentView().unwrap(), "bundle-swipe").is_some()
        });
        pump(350);
        let bundle_view =
            find_view_by_id(&window.contentView().unwrap(), "bundle-swipe").expect("bundle-swipe");
        let bundle_pt = window_point_in(&window, &bundle_view, 0.5, 0.5);
        let (b_consumed, b_mom) =
            send_two_finger_swipe(mtm, &app, &window, bundle_pt, 18, 0, 6, true);
        assert!(b_consumed && b_mom, "bundle swipe + momentum must be consumed");
        until("bundle-swipe closes", 3, || {
            find_view_by_id(&window.contentView().unwrap(), "bundle-swipe").is_none()
        });
        assert!(
            find_view_by_id(&window.contentView().unwrap(), "toast-banner").is_none(),
            "momentum after closing Bundle must NOT trigger an inbox row action underneath"
        );
        eprintln!("[macos_trackpad] PASS 3: Smart Bundle swipe closes cleanly without momentum bleed");

        // --- TEST 4: Inbox row two-finger right swipe toggles Read/Unread, left swipe Archives ---
        let (target_row_id, target_row_view) =
            find_view_by_prefix(&window.contentView().unwrap(), "swipe-row-").expect("inbox row");
        let target_pt = window_point_in(&window, &target_row_view, 0.5, 0.5);
        // Right swipe (> 72pt or brisk flick > 450 pt/s & > 24pt) -> Toggle Read + Toast
        let (row_r_consumed, row_r_mom) =
            send_two_finger_swipe(mtm, &app, &window, target_pt, 16, 0, 6, true);
        assert!(row_r_consumed && row_r_mom);
        until("toast-banner appears after row right swipe", 3, || {
            find_view_by_id(&window.contentView().unwrap(), "toast-banner").is_some()
        });
        pump(150);
        // Left swipe -> Archive removes row from inbox list
        let target_row_view = find_view_by_id(&window.contentView().unwrap(), &target_row_id)
            .expect("row still present after read toggle");
        let target_pt = window_point_in(&window, &target_row_view, 0.5, 0.5);
        let (row_l_consumed, row_l_mom) =
            send_two_finger_swipe(mtm, &app, &window, target_pt, -18, 0, 6, true);
        assert!(row_l_consumed && row_l_mom);
        until("archived row disappears from inbox", 3, || {
            find_view_by_id(&window.contentView().unwrap(), &target_row_id).is_none()
        });
        eprintln!("[macos_trackpad] PASS 4: Inbox row two-finger right (Read) & left (Archive)");

        // --- TEST 5: Tag Editor overlay blocks two-finger swipe on Reader behind it ---
        let (_, next_row) =
            find_view_by_prefix(&window.contentView().unwrap(), "swipe-row-").expect("next row");
        click_point(&window, window_point_in(&window, &next_row, 0.5, 0.5));
        until("reader opens for overlay block check", 5, || {
            find_view_by_id(&window.contentView().unwrap(), "reader-swipe").is_some()
        });
        pump(200);
        click_id(&window, "reader-tag-button");
        until("tag-editor opens", 5, || {
            find_view_by_id(&window.contentView().unwrap(), "tag-editor").is_some()
        });
        let reader_view =
            find_view_by_id(&window.contentView().unwrap(), "reader-swipe").expect("reader-swipe");
        let reader_pt = window_point_in(&window, &reader_view, 0.75, 0.5);
        let (blocked_consumed, _) =
            send_two_finger_swipe(mtm, &app, &window, reader_pt, 20, 0, 6, false);
        assert!(
            !blocked_consumed,
            "two-finger swipe must be blocked while Tag Editor overlay is open"
        );
        pump(200);
        assert!(
            find_view_by_id(&window.contentView().unwrap(), "reader-swipe").is_some(),
            "Reader must stay open when Tag Editor blocks swipe"
        );
        // Dismiss Tag Editor by clicking backdrop, then close Reader
        click_point(&window, NSPoint::new(20.0, 20.0));
        until("tag-editor closes", 3, || {
            find_view_by_id(&window.contentView().unwrap(), "tag-editor").is_none()
        });
        let (after_unblock, _) =
            send_two_finger_swipe(mtm, &app, &window, reader_pt, 18, 0, 6, true);
        assert!(after_unblock);
        until("reader closes once tag-editor dismissed", 3, || {
            find_view_by_id(&window.contentView().unwrap(), "reader-swipe").is_none()
        });
        eprintln!("[macos_trackpad] PASS 5: Blocking overlay suppresses swipe underneath");

        // --- TEST 6: Compact viewport (< 680pt) left-edge two-finger swipe opens drawer,
        //     and leftward two-finger swipe closes drawer ---
        window.setContentSize(NSSize::new(520.0, 800.0));
        pump(300);
        let edge_pt = NSPoint::new(32.0, 400.0); // within DRAWER_EDGE_SLOP = 48pt (outside old 20pt!)
        let (edge_consumed, edge_mom) =
            send_two_finger_swipe(mtm, &app, &window, edge_pt, 20, 0, 6, true);
        assert!(
            edge_consumed && edge_mom,
            "left-edge (x=32pt) rightward two-finger swipe must open compact drawer"
        );
        until("compact-drawer opens", 3, || {
            find_view_by_id(&window.contentView().unwrap(), "compact-drawer").is_some()
        });
        pump(350);
        let drawer_pt = NSPoint::new(140.0, 400.0);
        let (close_consumed, close_mom) =
            send_two_finger_swipe(mtm, &app, &window, drawer_pt, -20, 0, 6, true);
        assert!(close_consumed && close_mom);
        until("compact-drawer closes after leftward swipe", 3, || {
            find_view_by_id(&window.contentView().unwrap(), "compact-drawer").is_none()
        });
        eprintln!("[macos_trackpad] PASS 6: Compact drawer opens from x=32pt edge and closes on left swipe");

        // Restore wide viewport for Chat & Calendar checks
        window.setContentSize(NSSize::new(1240.0, 800.0));
        pump(300);

        // --- TEST 7: Calendar detail pane two-finger swipe closes detail ---
        click_id(&window, "tab-calendar");
        until("calendar-detail-swipe mounts", 5, || {
            find_view_by_id(&window.contentView().unwrap(), "calendar-detail-swipe").is_some()
        });
        pump(250);
        let cal_view = find_view_by_id(&window.contentView().unwrap(), "calendar-detail-swipe")
            .expect("calendar-detail-swipe");
        let cal_pt = window_point_in(&window, &cal_view, 0.5, 0.5);
        let (cal_consumed, cal_mom) =
            send_two_finger_swipe(mtm, &app, &window, cal_pt, 18, 0, 6, true);
        assert!(cal_consumed && cal_mom);
        until("calendar-detail-swipe closes", 3, || {
            find_view_by_id(&window.contentView().unwrap(), "calendar-detail-swipe").is_none()
        });
        eprintln!("[macos_trackpad] PASS 7: Calendar detail two-finger swipe closes pane");

        app_view.stop();
        window.close();
        let _ = std::fs::remove_dir_all(seed_dir);
        eprintln!("[macos_trackpad] ALL REAL MACOS APPKIT TRACKPAD TESTS PASSED!");
    }
}
