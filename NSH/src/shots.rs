//! Scripted background screenshot runner for `mailstream-nsh --shots` on macOS (MS-486).
//!
//! Mounts the real `mailstream-nsh` UI shell in a real AppKit `NSWindow` + `AppView` over
//! isolated synthetic fixture data (`--features seed`), running under
//! `NSApplicationActivationPolicy::Prohibited` and ordered behind other windows (`orderBack`) so
//! it never steals keyboard focus, activates, or opens a Dock icon. Captures the window server's
//! composited surface (`CGWindowListCreateImageFromArray`, falling back to AppKit
//! `cacheDisplayInRect:toBitmapImageRep:` if the screen is locked) to 2x Retina PNGs. The window is
//! see-through over its Liquid Glass (`glass.rs`), so a fixed stand-in desktop sits behind it and
//! goes into each capture ([`desktop_stand_in`]).

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use nsh_core::{element::Root, prelude::*};
use nsh_platform_macos::{
    AppOptions, AppView, Appearance,
    objc2::{AnyThread, MainThreadMarker, MainThreadOnly, Message, rc::Retained, runtime::AnyObject},
    objc2_app_kit::{
        NSAccessibility, NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua,
        NSAppearanceNameDarkAqua, NSApplication, NSApplicationActivationPolicy, NSBackingStoreType,
        NSBitmapImageFileType, NSBitmapImageRep, NSBitmapImageRepPropertyKey, NSEvent,
        NSEventModifierFlags, NSEventType, NSScreen, NSTextField, NSTextView, NSView, NSWindow,
        NSWindowOrderingMode, NSWindowStyleMask,
    },
    objc2_foundation::{
        NSArray, NSDate, NSDictionary, NSPoint, NSProcessInfo, NSRect, NSRunLoop, NSSize, NSString,
    },
};
use objc2_core_foundation::{CFArray, CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColor, CGColorSpace, CGContext, CGEvent, CGEventField, CGImage,
    CGImageAlphaInfo, CGImageByteOrderInfo, CGScrollEventUnit,
};
use objc2_quartz_core::{CAGradientLayer, CATransaction};

pub struct ShotsConfig {
    pub script: PathBuf,
    pub out: PathBuf,
    pub size: (i32, i32),
    pub dark: bool,
    pub keep: bool,
}

#[component]
fn ShotsShellApp() -> impl IntoElement {
    crate::store::bootstrap();
    crate::swipe::prefetch_preferences();
    crate::desktop_menu::install();
    crate::ui::shell()
}

pub fn run(cfg: ShotsConfig) -> ExitCode {
    let script_text = match std::fs::read_to_string(&cfg.script) {
        Ok(text) => text,
        Err(err) => {
            eprintln!("nsh-shots: cannot read {}: {err}", cfg.script.display());
            return ExitCode::from(1);
        }
    };
    if let Err(err) = std::fs::create_dir_all(&cfg.out) {
        eprintln!("nsh-shots: cannot create {}: {err}", cfg.out.display());
        return ExitCode::from(1);
    }

    let seed_dir = crate::seed::init_isolated_seed("shots");
    if cfg.keep {
        eprintln!("nsh-shots: seed dir {}", seed_dir.display());
    }

    let exit_code = match run_inner(&cfg, &script_text) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("nsh-shots: {err}");
            ExitCode::from(1)
        }
    };

    if !cfg.keep {
        let _ = std::fs::remove_dir_all(&seed_dir);
    }
    exit_code
}

fn run_inner(cfg: &ShotsConfig, script_text: &str) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("nsh-shots must run on the macOS main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);

    crate::swipe::install_macos_trackpad_monitor();
    let _ = crate::swipe::Preferences::read();

    let appearance_name = if cfg.dark {
        // SAFETY: immutable AppKit appearance name constant.
        unsafe { NSAppearanceNameDarkAqua }
    } else {
        // SAFETY: immutable AppKit appearance name constant.
        unsafe { NSAppearanceNameAqua }
    };
    let ns_appearance = NSAppearance::appearanceNamed(appearance_name);
    app.setAppearance(ns_appearance.as_deref());

    let (w, h) = (cfg.size.0.max(320) as f64, cfg.size.1.max(240) as f64);
    let screen_frame = NSScreen::screens(mtm)
        .firstObject()
        .map(|s| s.visibleFrame())
        .unwrap_or_else(|| NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1440.0, 900.0)));
    let origin = NSPoint::new(
        (screen_frame.origin.x + (screen_frame.size.width - w).max(0.0) * 0.5).round(),
        (screen_frame.origin.y + (screen_frame.size.height - h).max(0.0) * 0.5).round(),
    );
    let frame = NSRect::new(origin, NSSize::new(w, h));
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable;

    // SAFETY: plain titled background window owned and closed by this runner.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            style,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str("Mailstream"));
    window.setAppearance(ns_appearance.as_deref());

    let nsh_appearance = if cfg.dark {
        Appearance::Dark
    } else {
        Appearance::Light
    };
    let app_view = AppView::new(
        mtm,
        AppOptions {
            title: "Mailstream".to_owned(),
            app_id: "dev.mailstream.Mailstream".to_owned(),
            size: cfg.size,
            appearance: nsh_appearance,
            background: true,
            ..AppOptions::default()
        },
    );
    let root_view = app_view.view();
    window.setContentView(Some(&root_view));
    window.orderBack(None);
    let desktop = desktop_stand_in(mtm, frame, cfg.dark);
    app_view.load(Root::of::<ShotsShellApp>().into());

    // Wait for initial UI shell to mount before running script commands.
    wait_until("initial inbox shell", 15_000, || {
        window
            .contentView()
            .is_some_and(|c| find_view(&c, "id:mail-list").is_some())
    })?;
    pump(200);

    let suffix = if cfg.dark { "dark" } else { "light" };
    let mut step_err: Option<String> = None;

    for (line_no, raw) in script_text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Err(err) = exec_line(mtm, &app, &window, &desktop, line, &cfg.out, suffix) {
            step_err = Some(format!("line {} (`{line}`): {err}", line_no + 1));
            break;
        }
    }

    app_view.stop();
    window.close();
    desktop.close();
    pump(30);

    match step_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

fn exec_line(
    mtm: MainThreadMarker,
    app: &NSApplication,
    window: &NSWindow,
    desktop: &NSWindow,
    line: &str,
    out_dir: &Path,
    suffix: &str,
) -> Result<(), String> {
    let mut parts = line.split_whitespace();
    let cmd = parts.next().ok_or("empty command")?;
    let rest = line[cmd.len()..].trim();

    match cmd {
        "wait" => {
            let ms: u64 = rest
                .parse()
                .map_err(|_| format!("invalid wait ms: `{rest}`"))?;
            pump(ms);
            Ok(())
        }
        "wait-for" => {
            let (target, timeout_ms) = parse_target_and_timeout(rest, 10_000)?;
            wait_until(&format!("view `{target}`"), timeout_ms, || {
                window
                    .contentView()
                    .is_some_and(|c| find_view(&c, &target).is_some())
            })
        }
        "wait-gone" => {
            let (target, timeout_ms) = parse_target_and_timeout(rest, 5_000)?;
            wait_until(&format!("view `{target}` gone"), timeout_ms, || {
                window
                    .contentView()
                    .is_none_or(|c| find_view(&c, &target).is_none())
            })
        }
        "shot" => {
            let name = parts.next().ok_or("shot requires NAME")?;
            if name.contains('/') || name.contains("..") {
                return Err(format!("invalid shot name `{name}`"));
            }
            CATransaction::flush();
            pump(70);
            let bytes = capture_window(window, desktop)?;
            let path = out_dir.join(format!("{name}-{suffix}.png"));
            std::fs::write(&path, bytes)
                .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
            println!("{}", path.display());
            Ok(())
        }
        "press" => {
            let target = unquote(rest);
            if target.is_empty() {
                return Err("press requires TARGET".into());
            }
            let content = window.contentView().ok_or("window has no contentView")?;
            let view = find_view(&content, &target)
                .ok_or_else(|| format!("target `{target}` not found"))?;
            // A native text view's `mouseDown:` tracks the mouse in a nested loop until the
            // matching mouse-up; a synchronous `sendEvent` runs it before the up is sent and
            // blocks there. Focus the field directly instead, as a click would.
            if focus_text_input(&view, window) {
                pump(120);
                return Ok(());
            }
            let pt = window_point_in(&view, 0.5, 0.5);
            click_point(window, pt, false, 1, NSEventModifierFlags::empty());
            pump(250);
            Ok(())
        }
        "click" => {
            let x: f64 = parts
                .next()
                .ok_or("click requires X Y")?
                .parse()
                .map_err(|_| "invalid click X")?;
            let y: f64 = parts
                .next()
                .ok_or("click requires X Y")?
                .parse()
                .map_err(|_| "invalid click Y")?;
            let mut right = false;
            let mut count = 1isize;
            let mut mods = NSEventModifierFlags::empty();
            for token in parts {
                match token {
                    "right" => right = true,
                    "double" => count = 2,
                    "secondary" | "cmd" | "command" => mods |= NSEventModifierFlags::Command,
                    "shift" => mods |= NSEventModifierFlags::Shift,
                    "alt" | "option" => mods |= NSEventModifierFlags::Option,
                    "ctrl" | "control" => mods |= NSEventModifierFlags::Control,
                    other => return Err(format!("unknown click modifier `{other}`")),
                }
            }
            let pt = top_left_to_window(window, x, y)?;
            click_point(window, pt, right, count, mods);
            pump(250);
            Ok(())
        }
        "move" => {
            let x: f64 = parts
                .next()
                .ok_or("move requires X Y")?
                .parse()
                .map_err(|_| "invalid move X")?;
            let y: f64 = parts
                .next()
                .ok_or("move requires X Y")?
                .parse()
                .map_err(|_| "invalid move Y")?;
            let pt = top_left_to_window(window, x, y)?;
            let ts = NSProcessInfo::processInfo().systemUptime();
            let ev = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                NSEventType::MouseMoved,
                pt,
                NSEventModifierFlags::empty(),
                ts,
                window.windowNumber(),
                None,
                0,
                0,
                0.0,
            )
            .ok_or("cannot create MouseMoved event")?;
            window.sendEvent(&ev);
            pump(150);
            Ok(())
        }
        "scroll" => {
            let x: f64 = parts
                .next()
                .ok_or("scroll requires X Y DY [DX]")?
                .parse()
                .map_err(|_| "invalid scroll X")?;
            let y: f64 = parts
                .next()
                .ok_or("scroll requires X Y DY [DX]")?
                .parse()
                .map_err(|_| "invalid scroll Y")?;
            let dy: i32 = parts
                .next()
                .ok_or("scroll requires X Y DY [DX]")?
                .parse()
                .map_err(|_| "invalid scroll DY")?;
            let dx: i32 = parts
                .next()
                .map(|s| s.parse::<i32>())
                .transpose()
                .map_err(|_| "invalid scroll DX")?
                .unwrap_or(0);
            let pt = top_left_to_window(window, x, y)?;
            send_scroll(mtm, app, window, pt, -dx, -dy)?;
            pump(200);
            Ok(())
        }
        "key" => {
            let combos: Vec<&str> = parts.collect();
            if combos.is_empty() {
                return Err("key requires at least one COMBO".into());
            }
            for combo in combos {
                send_key_combo(window, combo)?;
                pump(80);
            }
            pump(150);
            Ok(())
        }
        "type" => {
            if rest.is_empty() {
                return Err("type requires TEXT".into());
            }
            for ch in rest.chars() {
                let s = ch.to_string();
                send_key_event(window, &s, 0, NSEventModifierFlags::empty())?;
                pump(15);
            }
            pump(150);
            Ok(())
        }
        "size" => {
            let w: f64 = parts
                .next()
                .ok_or("size requires W H")?
                .parse()
                .map_err(|_| "invalid size W")?;
            let h: f64 = parts
                .next()
                .ok_or("size requires W H")?
                .parse()
                .map_err(|_| "invalid size H")?;
            let content = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, h));
            let new_size = window.frameRectForContentRect(content).size;
            let old = window.frame();
            let top_left = NSPoint::new(old.origin.x, old.origin.y + old.size.height - new_size.height);
            window.setFrame_display(NSRect::new(top_left, new_size), true);
            pump(250);
            Ok(())
        }
        other => Err(format!("unknown command `{other}`")),
    }
}

fn unquote(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn parse_target_and_timeout(rest: &str, default_ms: u64) -> Result<(String, u64), String> {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return Err("missing TARGET".into());
    }
    if let Some((before, last)) = trimmed.rsplit_once(char::is_whitespace) {
        if let Ok(ms) = last.parse::<u64>() {
            let target = unquote(before);
            if !target.is_empty() {
                return Ok((target, ms));
            }
        }
    }
    Ok((unquote(trimmed), default_ms))
}

fn pump(ms: u64) {
    let until = NSDate::dateWithTimeIntervalSinceNow(ms as f64 / 1000.0);
    NSRunLoop::currentRunLoop().runUntilDate(&until);
}

fn wait_until(what: &str, timeout_ms: u64, mut cond: impl FnMut() -> bool) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while !cond() {
        if Instant::now() >= deadline {
            return Err(format!("timed out after {timeout_ms}ms waiting for {what}"));
        }
        pump(20);
    }
    Ok(())
}

fn top_left_to_window(window: &NSWindow, x: f64, y: f64) -> Result<NSPoint, String> {
    let content = window.contentView().ok_or("window has no contentView")?;
    let b = content.bounds();
    let local = NSPoint::new(x, b.size.height - y);
    Ok(content.convertPoint_toView(local, None))
}

fn window_point_in(view: &NSView, fx: f64, fy: f64) -> NSPoint {
    let b = view.bounds();
    let local = NSPoint::new(b.origin.x + b.size.width * fx, b.origin.y + b.size.height * fy);
    view.convertPoint_toView(local, None)
}

fn is_visible_in_window(view: &NSView) -> bool {
    if view.isHidden() || view.alphaValue() <= 0.01 {
        return false;
    }
    let b = view.bounds();
    if b.size.width <= 1.0 || b.size.height <= 1.0 {
        return false;
    }
    let Some(w) = view.window() else {
        return false;
    };
    let Some(content) = w.contentView() else {
        return false;
    };
    let cb = content.bounds();
    let pt = window_point_in(view, 0.5, 0.5);
    let in_c = content.convertPoint_fromView(pt, None);
    in_c.x >= cb.origin.x
        && in_c.x <= cb.origin.x + cb.size.width
        && in_c.y >= cb.origin.y
        && in_c.y <= cb.origin.y + cb.size.height
}

/// Focuses the native text field or text view hosted under `view`'s center, if there is one.
///
/// A native input's editor sits in a pad, which may be hosted above the element's own view
/// rather than in its subtree, and its `mouseDown:` tracks the mouse in a nested loop until the
/// matching mouse-up; a synchronous `sendEvent` runs that loop before the up is sent and blocks
/// there. Focus the editor directly instead, as a click would.
fn focus_text_input(view: &NSView, window: &NSWindow) -> bool {
    let b = view.bounds();
    let center = NSPoint::new(b.origin.x + b.size.width * 0.5, b.origin.y + b.size.height * 0.5);
    let point = view.convertPoint_toView(center, None);
    let Some(content) = window.contentView() else {
        return false;
    };
    focus_text_input_at(&content, point, window)
}

fn focus_text_input_at(view: &NSView, point: NSPoint, window: &NSWindow) -> bool {
    let editable = view
        .downcast_ref::<NSTextField>()
        .is_some_and(|field| field.isEditable())
        || view
            .downcast_ref::<NSTextView>()
            .is_some_and(|text| text.isEditable());
    if editable && !view.isHiddenOrHasHiddenAncestor() {
        let r = view.convertRect_toView(view.bounds(), None);
        if point.x >= r.origin.x
            && point.x < r.origin.x + r.size.width
            && point.y >= r.origin.y
            && point.y < r.origin.y + r.size.height
        {
            return window.makeFirstResponder(Some(view));
        }
    }
    let subs = view.subviews();
    for idx in 0..subs.count() {
        if focus_text_input_at(&subs.objectAtIndex(idx), point, window) {
            return true;
        }
    }
    false
}

fn find_view(root: &NSView, target: &str) -> Option<Retained<NSView>> {
    if let Some(id) = target.strip_prefix("id:") {
        find_view_by_id(root, id)
    } else if let Some(prefix) = target.strip_prefix("prefix:") {
        find_view_by_prefix(root, prefix)
    } else {
        find_view_by_text(root, target)
    }
}

fn find_view_by_id(view: &NSView, id: &str) -> Option<Retained<NSView>> {
    if view.isHidden() {
        return None;
    }
    if view
        .accessibilityIdentifier()
        .is_some_and(|s| s.to_string() == id)
        && is_visible_in_window(view)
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

fn find_view_by_prefix(view: &NSView, prefix: &str) -> Option<Retained<NSView>> {
    if view.isHidden() {
        return None;
    }
    if view
        .accessibilityIdentifier()
        .is_some_and(|s| s.to_string().starts_with(prefix))
        && is_visible_in_window(view)
    {
        return Some(view.retain());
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

fn find_view_by_text(view: &NSView, needle: &str) -> Option<Retained<NSView>> {
    if view.isHidden() {
        return None;
    }
    let matches_text = view
        .accessibilityTitle()
        .is_some_and(|s| s.to_string().contains(needle))
        || view
            .accessibilityLabel()
            .is_some_and(|s| s.to_string().contains(needle))
        || view
            .accessibilityValue()
            .and_then(|v| v.downcast::<NSString>().ok())
            .is_some_and(|s| s.to_string().contains(needle));
    if matches_text && is_visible_in_window(view) {
        return Some(view.retain());
    }
    let subs = view.subviews();
    for idx in 0..subs.count() {
        let sub = subs.objectAtIndex(idx);
        if let Some(found) = find_view_by_text(&sub, needle) {
            return Some(found);
        }
    }
    None
}

fn click_point(
    window: &NSWindow,
    loc: NSPoint,
    right: bool,
    click_count: isize,
    mods: NSEventModifierFlags,
) {
    let ts = NSProcessInfo::processInfo().systemUptime();
    let win_num = window.windowNumber();
    let (down_type, up_type) = if right {
        (NSEventType::RightMouseDown, NSEventType::RightMouseUp)
    } else {
        (NSEventType::LeftMouseDown, NSEventType::LeftMouseUp)
    };
    for step in 1..=click_count.max(1) {
        if let Some(down) = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            down_type,
            loc,
            mods,
            ts + (step as f64 - 1.0) * 0.05,
            win_num,
            None,
            step * 2 - 1,
            step,
            1.0,
        ) {
            window.sendEvent(&down);
        }
        pump(20);
        if let Some(up) = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            up_type,
            loc,
            mods,
            ts + (step as f64 - 1.0) * 0.05 + 0.02,
            win_num,
            None,
            step * 2,
            step,
            0.0,
        ) {
            window.sendEvent(&up);
        }
        pump(40);
    }
}

fn send_scroll(
    mtm: MainThreadMarker,
    app: &NSApplication,
    window: &NSWindow,
    loc_win: NSPoint,
    dx: i32,
    dy: i32,
) -> Result<(), String> {
    let cg = CGEvent::new_scroll_wheel_event2(None, CGScrollEventUnit::Pixel, 2, dy, dx, 0)
        .ok_or("cannot create CGEvent scroll")?;
    let main_h = NSScreen::screens(mtm)
        .firstObject()
        .map_or(0.0, |s| s.frame().size.height);
    let frame = window.frame();
    CGEvent::set_location(
        Some(&cg),
        CGPoint::new(frame.origin.x + loc_win.x, main_h - (frame.origin.y + loc_win.y)),
    );
    CGEvent::set_integer_value_field(Some(&cg), CGEventField::ScrollWheelEventIsContinuous, 1);
    let ev = NSEvent::eventWithCGEvent(&cg).ok_or("cannot convert CGEvent to NSEvent")?;
    if let Some(content) = window.contentView()
        && let Some(hit) = content.hitTest(loc_win)
    {
        hit.scrollWheel(&ev);
    } else {
        app.sendEvent(&ev);
    }
    Ok(())
}

fn send_key_combo(window: &NSWindow, combo: &str) -> Result<(), String> {
    let mut mods = NSEventModifierFlags::empty();
    let parts: Vec<&str> = combo.split('-').collect();
    let key_part = *parts.last().ok_or("empty key combo")?;
    for &m in &parts[..parts.len() - 1] {
        match m.to_ascii_lowercase().as_str() {
            "secondary" | "cmd" | "command" => mods |= NSEventModifierFlags::Command,
            "shift" => mods |= NSEventModifierFlags::Shift,
            "alt" | "option" => mods |= NSEventModifierFlags::Option,
            "ctrl" | "control" => mods |= NSEventModifierFlags::Control,
            other => return Err(format!("unknown key modifier `{other}`")),
        }
    }
    let (chars, code): (&str, u16) = match key_part.to_ascii_lowercase().as_str() {
        "escape" | "esc" => ("\u{1b}", 53),
        "enter" | "return" => ("\r", 36),
        "tab" => ("\t", 48),
        "backspace" | "delete" => ("\u{7f}", 51),
        "space" => (" ", 49),
        "up" => ("\u{f700}", 126),
        "down" => ("\u{f701}", 125),
        "left" => ("\u{f702}", 123),
        "right" => ("\u{f703}", 124),
        "," => (",", 43),
        "." => (".", 47),
        "/" => ("/", 44),
        s if s.chars().count() == 1 => (key_part, 0),
        other => return Err(format!("unknown key `{other}`")),
    };
    send_key_event(window, chars, code, mods)
}

fn send_key_event(
    window: &NSWindow,
    chars: &str,
    key_code: u16,
    mods: NSEventModifierFlags,
) -> Result<(), String> {
    let ts = NSProcessInfo::processInfo().systemUptime();
    let ns_chars = NSString::from_str(chars);
    let down = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown,
        NSPoint::ZERO,
        mods,
        ts,
        window.windowNumber(),
        None,
        &ns_chars,
        &ns_chars,
        false,
        key_code,
    )
    .ok_or("cannot create KeyDown event")?;
    let up = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyUp,
        NSPoint::ZERO,
        mods,
        ts + 0.01,
        window.windowNumber(),
        None,
        &ns_chars,
        &ns_chars,
        false,
        key_code,
    )
    .ok_or("cannot create KeyUp event")?;
    window.sendEvent(&down);
    pump(10);
    window.sendEvent(&up);
    Ok(())
}

// MARK: - Window screenshot capture (composited window server surface + in-process fallback)

type CreateImageFromArray = unsafe extern "C" fn(
    CGRect,
    *const CFArray,
    u32,
) -> *mut CGImage;

const IMAGE_BEST_RESOLUTION: u32 = 1 << 3;

fn capture_window(window: &NSWindow, desktop: &NSWindow) -> Result<Vec<u8>, String> {
    composited(window, desktop).or_else(|why| {
        eprintln!("nsh-shots: falling back to in-process draw ({why})");
        drawn(window)
    })
}

/// A stand-in desktop under the shots window (MS-488). The window is see-through over its Liquid
/// Glass (`glass.rs`), which shows what lies behind it: captured alone the glass sits over nothing
/// (flat gray), and over the real desktop it would show the user's wallpaper. A fixed gradient
/// keeps shots deterministic and private; [`composited`] moves it under the window and captures
/// the two together.
fn desktop_stand_in(mtm: MainThreadMarker, frame: NSRect, dark: bool) -> Retained<NSWindow> {
    // SAFETY: plain borderless background window owned and closed by this runner.
    let desktop = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { desktop.setReleasedWhenClosed(false) };
    desktop.setIgnoresMouseEvents(true);
    desktop.setHasShadow(false);
    // Sky, lavender and dusk, from the top left to the bottom right, dimmer for dark mode.
    let stops: [(f64, f64, f64); 3] = if dark {
        [(0.11, 0.16, 0.32), (0.27, 0.17, 0.33), (0.45, 0.24, 0.18)]
    } else {
        [(0.55, 0.71, 0.92), (0.78, 0.66, 0.88), (0.97, 0.75, 0.58)]
    };
    let colors: Vec<CFRetained<CGColor>> = stops
        .iter()
        .map(|&(r, g, b)| CGColor::new_srgb(r, g, b, 1.0))
        .collect();
    // SAFETY: a CGColor is a Core Foundation object, which Objective-C collections hold as ids.
    let objects: Vec<&AnyObject> = colors
        .iter()
        .map(|c| unsafe { &*(&**c as *const CGColor).cast::<AnyObject>() })
        .collect();
    let gradient = CAGradientLayer::new();
    // SAFETY: `colors` takes an array of CGColors.
    unsafe { gradient.setColors(Some(&NSArray::from_slice(&objects))) };
    gradient.setStartPoint(CGPoint::new(0.0, 1.0));
    gradient.setEndPoint(CGPoint::new(1.0, 0.0));
    if let Some(view) = desktop.contentView() {
        // A layer-hosting view: the layer first, then `wantsLayer`.
        view.setLayer(Some(&gradient));
        view.setWantsLayer(true);
    }
    desktop
}

fn composited(window: &NSWindow, desktop: &NSWindow) -> Result<Vec<u8>, String> {
    desktop.setFrame_display(window.frame(), true);
    desktop.orderWindow_relativeTo(NSWindowOrderingMode::Below, window.windowNumber());
    CATransaction::flush();
    pump(30);
    // SAFETY: `dlsym` with `RTLD_DEFAULT` and a NUL-terminated symbol name only looks it up.
    let symbol = unsafe {
        libc::dlsym(
            libc::RTLD_DEFAULT,
            c"CGWindowListCreateImageFromArray".as_ptr(),
        )
    };
    if symbol.is_null() {
        return Err("CGWindowListCreateImageFromArray unavailable".into());
    }
    // SAFETY: CoreGraphics's exported symbol has this exact signature.
    let create: CreateImageFromArray = unsafe { std::mem::transmute(symbol) };
    let view = window.contentView().ok_or("window has no contentView")?;
    let mtm = MainThreadMarker::from(window);
    let primary = NSScreen::screens(mtm)
        .firstObject()
        .ok_or("no NSScreen available")?
        .frame();
    let frame = window.convertRectToScreen(view.convertRect_toView(view.bounds(), None));
    let rect = CGRect::new(
        CGPoint::new(
            frame.origin.x,
            primary.size.height - frame.origin.y - frame.size.height,
        ),
        CGSize::new(frame.size.width, frame.size.height),
    );

    let mut windows = Vec::new();
    front_to_back(window, &mut windows);
    windows.push(desktop.retain());
    let mut ids: Vec<u32> = Vec::new();
    for id in windows.iter().map(|w| w.windowNumber() as u32) {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let mut values: Vec<*const std::ffi::c_void> = ids
        .iter()
        .map(|&id| id as usize as *const std::ffi::c_void)
        .collect();
    // SAFETY: CFArray holds integer window numbers directly with null callbacks.
    let array = unsafe {
        CFArray::new(
            None,
            values.as_mut_ptr(),
            values.len() as isize,
            std::ptr::null(),
        )
    }
    .ok_or("cannot construct CFArray for window list")?;

    // SAFETY: returns a +1 owned CGImage or null.
    let raw_image = unsafe { create(rect, &*array, IMAGE_BEST_RESOLUTION) };
    let image = std::ptr::NonNull::new(raw_image)
        .ok_or("window server returned null CGImage")?;
    // SAFETY: we own the +1 reference returned by `CGWindowListCreateImageFromArray`.
    let image = unsafe { CFRetained::from_raw(image) };
    if is_blank(&image) {
        return Err("composited image is blank (screen locked or window not composited)".into());
    }
    let rep = NSBitmapImageRep::initWithCGImage(
        <NSBitmapImageRep as AnyThread>::alloc(),
        &image,
    );
    encode_png(&rep)
}

fn drawn(window: &NSWindow) -> Result<Vec<u8>, String> {
    let view = window.contentView().ok_or("window has no contentView")?;
    let bounds = view.bounds();
    let rep = view
        .bitmapImageRepForCachingDisplayInRect(bounds)
        .ok_or("bitmapImageRepForCachingDisplayInRect returned None")?;
    view.cacheDisplayInRect_toBitmapImageRep(bounds, &rep);
    encode_png(&rep)
}

fn front_to_back(window: &NSWindow, windows: &mut Vec<Retained<NSWindow>>) {
    if let Some(sheet) = window.attachedSheet() {
        front_to_back(&sheet, windows);
    }
    if let Some(children) = window.childWindows() {
        for child in children.to_vec().iter().rev() {
            if child.isVisible() {
                front_to_back(child, windows);
            }
        }
    }
    if !windows.iter().any(|w| std::ptr::eq(&**w, window)) {
        windows.push(window.retain());
    }
}

fn is_blank(image: &CGImage) -> bool {
    const SIDE: usize = 32;
    let Some(space) = CGColorSpace::new_device_rgb() else {
        return false;
    };
    let mut pixels = [0u8; SIDE * SIDE * 4];
    // SAFETY: `pixels` backs the 32x32 RGBA context for the duration of the draw call.
    unsafe {
        let Some(context) = CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(),
            SIDE,
            SIDE,
            8,
            SIDE * 4,
            Some(&space),
            CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0,
        ) else {
            return false;
        };
        CGContext::draw_image(
            Some(&context),
            CGRect::new(CGPoint::ZERO, CGSize::new(SIDE as f64, SIDE as f64)),
            Some(image),
        );
    }
    pixels
        .chunks_exact(4)
        .all(|px| px[3] == 0 || px[..3] == [0, 0, 0])
}

fn encode_png(rep: &NSBitmapImageRep) -> Result<Vec<u8>, String> {
    let properties = NSDictionary::<NSBitmapImageRepPropertyKey, AnyObject>::new();
    // SAFETY: empty property dictionary is valid for PNG encoding.
    let data =
        unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &properties) };
    Ok(data.ok_or("PNG encoding failed")?.to_vec())
}
