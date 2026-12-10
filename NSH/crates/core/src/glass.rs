//! Liquid Glass on the Mac (MS-488), as GPUI's window has it (`GPUI/src/glass.rs`, MS-242).
//!
//! macOS 26's `NSGlassEffectView` (nsh's `glassEffect`) fills the shell under everything else in
//! a transparent window, so the desktop shows through the sidebar and the gaps around the islands
//! in the system's glass, tinted warm for the appearance ([`Colors::glass_tint`]); the floating
//! toolbar capsules are glass of their own ([`capsule`]). An older Mac blurs the desktop with the
//! window's sidebar material (`NSVisualEffectView`, nsh's window `backdrop`) under a wash of the
//! window color ([`Colors::window_wash`]), and its capsules stay opaque. Other platforms keep the
//! opaque window color.

use nsh_core::{
    GlassEffect,
    desktop::{Backdrop, WindowAttributes},
    prelude::*,
};

use crate::design::{Colors, adaptive};

/// The window's corners, which clip the glass: macOS 26's for a window without a toolbar.
const WINDOW_CORNER: f32 = 16.0;

/// What the window draws behind its islands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Material {
    /// Liquid Glass over the desktop (macOS 26 and later).
    Glass,
    /// The desktop blurred by the sidebar material under a wash (an older Mac).
    Blur,
    /// The opaque window color (everywhere else).
    Opaque,
}

/// This platform's [`Material`]; on the Mac, whether AppKit has `NSGlassEffectView`, looked up
/// once at run time (as nsh itself does) so the app still launches on an older macOS.
pub fn material() -> Material {
    #[cfg(target_os = "macos")]
    {
        use std::sync::LazyLock;

        use nsh_platform_macos::objc2::runtime::AnyClass;

        static GLASS: LazyLock<bool> =
            LazyLock::new(|| AnyClass::get(c"NSGlassEffectView").is_some());
        if *GLASS {
            Material::Glass
        } else {
            Material::Blur
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        Material::Opaque
    }
}

/// Makes the window see-through where its [`Material`] needs it: transparent over the glass, or
/// with the sidebar material behind its content.
pub fn configure_window(attrs: &mut WindowAttributes) {
    match material() {
        Material::Glass => attrs.transparent = Some(true),
        Material::Blur => attrs.backdrop = Some(Backdrop::Sidebar),
        Material::Opaque => {}
    }
}

/// What the shell paints behind its islands: nothing over the glass, a wash over the blur, the
/// window color elsewhere.
pub fn window_fill() -> AdaptiveColor {
    match material() {
        Material::Glass => adaptive(0, 0),
        Material::Blur => Colors::window_wash(),
        Material::Opaque => Colors::window(),
    }
}

/// The window's glass, under a wash of the window color ([`Colors::glass_wash`]): a view filling
/// the shell under its other children, where the [`Material`] is glass.
pub fn window_glass() -> Option<View> {
    (material() == Material::Glass).then(|| {
        view()
            .absolute()
            .inset_0()
            .rounded(px(WINDOW_CORNER))
            .glass_effect(GlassEffect::Regular)
            .glass_tint_color(Some(Colors::glass_tint()))
            .test_id("window-glass")
            .child(
                view()
                    .absolute()
                    .inset_0()
                    .rounded(px(WINDOW_CORNER))
                    .bg(Colors::glass_wash()),
            )
    })
}

/// A floating toolbar capsule's surface: glass tinted like the capsule where the window is glass
/// (macOS 26's toolbar groups), the opaque [`Colors::capsule`] elsewhere.
pub fn capsule<S: Styled>(capsule: S) -> S {
    if material() == Material::Glass {
        capsule
            .glass_effect(GlassEffect::Regular)
            .glass_tint_color(Some(Colors::capsule_glass_tint()))
    } else {
        capsule.bg(Colors::capsule())
    }
}
