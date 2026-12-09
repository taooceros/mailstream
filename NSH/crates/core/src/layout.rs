//! Responsive viewport and workspace island metrics shared across all NSH UI crates.

use nsh_core::prelude::*;

use crate::swipe::COMPACT_WIDTH;

/// Whether the app runs on a mobile platform (Android / iOS) with edge-to-edge system bars.
pub fn is_mobile() -> bool {
    !os().is_desktop()
}

/// Whether the viewport is narrow enough for single-pane + slide-over drawer layout.
/// On mobile, starts compact even before the first layout resize reports `window().width`.
pub fn is_compact() -> bool {
    let w = window().width.0;
    if w <= 0.0 {
        is_mobile()
    } else {
        w < COMPACT_WIDTH
    }
}

/// Outer corner radius for top-level workspace islands (flush edge-to-edge on compact mobile).
pub fn island_radius() -> Length {
    if is_mobile() && is_compact() {
        px(0.0).into()
    } else {
        px(14.0).into()
    }
}

/// Outer border width for top-level workspace islands (borderless flush on compact mobile).
pub fn island_border() -> AbsoluteLength {
    if is_mobile() && is_compact() {
        px(0.0).into()
    } else {
        px(1.0).into()
    }
}
