//! Mailstream front end built with Native Shell (`longbridge/nsh`), sharing the Rust engine
//! (`Engine/` + `FFI/`) with Mailstream's other front ends.

pub use mailstream_nsh_core::{design, engine, notifications, store, swipe};

pub mod desktop_menu;
#[cfg(any(feature = "seed", test))]
pub mod seed;
#[cfg(all(target_os = "macos", feature = "seed"))]
pub mod shots;
pub mod ui;
pub mod updates;
use nsh_core::{
    element::desktop::{current_window, window as app_window},
    prelude::*,
};

/// Exports [`App`] to `nsh` CLI runners (`nsh.json` `"root": "App"`).
#[native_module("mailstream/native")]
fn native(registry: &mut Registry) {
    registry.register::<App>();
}

/// Root NSH component: declares the primary desktop window (or full surface on mobile/web) and
/// bootstraps the shared Mailstream engine bridge.
#[component]
pub fn App() -> impl IntoElement {
    store::bootstrap();
    ui::compose::register_hooks();
    swipe::prefetch_preferences();
    desktop_menu::install();
    updates::start();
    let mut win = app_window()
        .id("main")
        .title("Mailstream")
        .default_size(size(px(1240.0), px(800.0)));
    if let Some((x, y)) = std::env::var("MAILSTREAM_BENCH_POS")
        .ok()
        .and_then(|s| s.split_once(',').and_then(|(a, b)| Some((a.parse::<f32>().ok()?, b.parse::<f32>().ok()?))))
    {
        win = win
            .default_position(nsh_core::desktop::WindowPosition::At(point(px(x), px(y))))
            .restore_bounds(false);
    }
    win.content(|| {
        notifications::attach_window(current_window());
        notifications::start();
        ui::shell()
    })
}
