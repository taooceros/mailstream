//! Mailstream's warm Material Design tokens, adaptive light/dark palettes, Material SVG icons,
//! and reusable styled primitives for Native Shell (`nsh-core`).
//!
//! Colors match `GPUI/src/design.rs` (warm linen and cocoa neutrals with system accent/status hues)
//! using [`AdaptiveColor`] so macOS switches light and dark natively without re-rendering.

use nsh_core::prelude::*;

/// Converts `0xAARRGGBB` (Mailstream's Flutter/GPUI token format) to NSH [`Rgba`].
pub const fn argb(value: u32) -> Rgba {
    rgba(value.rotate_left(8))
}

/// An [`AdaptiveColor`] built from `0xAARRGGBB` light and dark tokens.
pub fn adaptive(light: u32, dark: u32) -> AdaptiveColor {
    AdaptiveColor::new(argb(light), argb(dark))
}

/// Core color roles matching `GPUI/src/design.rs` (`LIGHT` / `DARK`).
pub struct Colors;

impl Colors {
    /// Window chrome behind islands and sidebar, where the window has no material of its own
    /// (`glass::window_fill`).
    pub fn window() -> AdaptiveColor {
        adaptive(0xFFF1EBE3, 0xFF16120F)
    }
    /// The warm tint of the Mac window's Liquid Glass (`glass.rs`), as GPUI's
    /// (`Palette::glass_tint`): it turns the glass's hue toward the app's linen and cocoa.
    pub fn glass_tint() -> AdaptiveColor {
        adaptive(0x73FBEFDF, 0x802A1F17)
    }
    /// A wash of [`Colors::window`] over the window's Liquid Glass (`glass.rs`): the tint sets
    /// only the glass's hue, so a bright desktop would otherwise show through a dark window as
    /// bright as itself and drown the sidebar's muted text.
    pub fn glass_wash() -> AdaptiveColor {
        adaptive(0x40F1EBE3, 0x9916120F)
    }
    /// The wash of [`Colors::window`] over an older Mac's sidebar material (`glass.rs`), so the
    /// window keeps its warmth where there is no glass to tint.
    pub fn window_wash() -> AdaptiveColor {
        adaptive(0x99F1EBE3, 0x9916120F)
    }
    /// Main elevated surfaces (reading pane, modals, sheets, inputs).
    pub fn background() -> AdaptiveColor {
        adaptive(0xFFFFFDF9, 0xFF231E1B)
    }
    /// List island tray (one step quieter than `background`).
    pub fn tray() -> AdaptiveColor {
        adaptive(0xFFF8F3EC, 0xFF1C1815)
    }
    /// Card resting on the tray.
    pub fn card() -> AdaptiveColor {
        adaptive(0xFFFFFDF9, 0xFF2A2420)
    }
    /// Card lifted on hover.
    pub fn half_lifted() -> AdaptiveColor {
        adaptive(0xFFFFFCF7, 0xFF2D2723)
    }
    /// Selected card surface.
    pub fn selected_card() -> AdaptiveColor {
        adaptive(0xFFFFFBF4, 0xFF332B26)
    }
    /// Primary text label.
    pub fn text() -> AdaptiveColor {
        adaptive(0xFF2B2420, 0xFFF6EFE7)
    }
    /// Secondary text (snippets, dates, counts).
    pub fn muted() -> AdaptiveColor {
        adaptive(0xFF7A6F67, 0xFFA59B92)
    }
    /// Icon and toolbar glyphs.
    pub fn glyph() -> AdaptiveColor {
        adaptive(0xFF564A42, 0xFFDDD4CA)
    }
    /// Placeholders and disabled glyphs.
    pub fn faint() -> AdaptiveColor {
        adaptive(0x592B2420, 0x59F6EFE7)
    }
    /// Placeholder color as reactive [`Hsla`] for `nsh_base::Input::placeholder_color`.
    pub fn placeholder_hsla() -> Hsla {
        if dark() {
            argb(0x59F6EFE7).into()
        } else {
            argb(0x592B2420).into()
        }
    }
    /// Hairline dividers and rims.
    pub fn line() -> AdaptiveColor {
        adaptive(0xFFEEE6DC, 0xFF3B342E)
    }
    /// Control borders and outlines.
    pub fn border() -> AdaptiveColor {
        adaptive(0xFFD8CEC3, 0xFF5C524A)
    }
    /// Subtle island/card outline.
    pub fn card_border() -> AdaptiveColor {
        adaptive(0x1F3C2A1C, 0x1FFFEEDD)
    }
    /// Selected card rim.
    pub fn selected_rim() -> AdaptiveColor {
        adaptive(0x52007AFF, 0x660A84FF)
    }
    /// Quiet fill (message cards, composer boxes, search bar).
    pub fn fill() -> AdaptiveColor {
        adaptive(0xFFF4EDE4, 0xFF2D2723)
    }
    /// Pill/chip surface.
    pub fn chip() -> AdaptiveColor {
        adaptive(0x126B4524, 0x1AFFE8D0)
    }
    /// Sidebar active item fill.
    pub fn selection() -> AdaptiveColor {
        adaptive(0x1C6B4524, 0x26FFE8D0)
    }
    /// Hover wash on buttons/sidebar items.
    pub fn hover() -> AdaptiveColor {
        adaptive(0x106B4524, 0x16FFE8D0)
    }
    /// Press wash.
    pub fn pressed() -> AdaptiveColor {
        adaptive(0x206B4524, 0x26FFE8D0)
    }
    /// System accent (blue).
    pub fn accent() -> AdaptiveColor {
        adaptive(0xFF007AFF, 0xFF0A84FF)
    }
    /// Soft accent wash.
    pub fn accent_soft() -> AdaptiveColor {
        adaptive(0x1A007AFF, 0x290A84FF)
    }
    /// Text on accent fill.
    pub fn on_accent() -> AdaptiveColor {
        adaptive(0xFFFFFFFF, 0xFFFFFFFF)
    }
    /// "Waiting on you" indigo.
    pub fn waiting() -> AdaptiveColor {
        adaptive(0xFF5856D6, 0xFF8E8CFF)
    }
    pub fn waiting_fill() -> AdaptiveColor {
        adaptive(0xFFECEBFB, 0xFF26254D)
    }
    pub fn on_waiting_fill() -> AdaptiveColor {
        adaptive(0xFF3634A3, 0xFFD0CFFF)
    }
    /// Destructive red.
    pub fn danger() -> AdaptiveColor {
        adaptive(0xFFFF3B30, 0xFFFF453A)
    }
    pub fn danger_fill() -> AdaptiveColor {
        adaptive(0x1AFF3B30, 0x29FF453A)
    }
    /// Starred gold.
    pub fn star() -> AdaptiveColor {
        adaptive(0xFFF5A623, 0xFFFFB800)
    }
    /// Success green.
    pub fn success() -> AdaptiveColor {
        adaptive(0xFF1E8E3E, 0xFF34C759)
    }
    /// Toast surface (inverted contrast).
    pub fn toast() -> AdaptiveColor {
        adaptive(0xFF332B26, 0xFFEFE7DD)
    }
    pub fn on_toast() -> AdaptiveColor {
        adaptive(0xFFF8F2EA, 0xFF2B2420)
    }
    pub fn toast_action() -> AdaptiveColor {
        adaptive(0xFF5AC8FA, 0xFF007AFF)
    }
    /// Floating toolbar capsule surface.
    pub fn capsule() -> AdaptiveColor {
        adaptive(0xFFFFFDF9, 0xFF312A26)
    }
    /// The tint of a toolbar capsule's Liquid Glass (`glass::capsule`): the capsule's own color,
    /// thinned so the glass lens still shows.
    pub fn capsule_glass_tint() -> AdaptiveColor {
        adaptive(0x8CFFFDF9, 0x8C312A26)
    }
    /// Scrim behind modals.
    pub fn scrim() -> AdaptiveColor {
        adaptive(0x521E1611, 0x800B0907)
    }
}

/// Shadow for main content islands (reactive to dark mode).
pub fn island_shadow() -> Vec<BoxShadow> {
    if dark() {
        vec![
            BoxShadow {
                offset_x: px(0.0),
                offset_y: px(1.0),
                blur: px(2.0),
                spread: px(0.0),
                color: argb(0x4D000000).into(),
                inset: false,
            },
            BoxShadow {
                offset_x: px(0.0),
                offset_y: px(4.0),
                blur: px(16.0),
                spread: px(0.0),
                color: argb(0x59000000).into(),
                inset: false,
            },
        ]
    } else {
        vec![
            BoxShadow {
                offset_x: px(0.0),
                offset_y: px(0.5),
                blur: px(1.5),
                spread: px(0.0),
                color: argb(0x103C2A1C).into(),
                inset: false,
            },
            BoxShadow {
                offset_x: px(0.0),
                offset_y: px(4.0),
                blur: px(14.0),
                spread: px(0.0),
                color: argb(0x143C2A1C).into(),
                inset: false,
            },
        ]
    }
}

/// Shadow for modals and floating overlays.
pub fn popover_shadow() -> Vec<BoxShadow> {
    vec![BoxShadow {
        offset_x: px(0.0),
        offset_y: px(8.0),
        blur: px(28.0),
        spread: px(0.0),
        color: if dark() { argb(0x80000000) } else { argb(0x363C2A1C) }.into(),
        inset: false,
    }]
}

/// Subtle shadow for cards resting on the tray.
pub fn card_shadow() -> Vec<BoxShadow> {
    vec![BoxShadow {
        offset_x: px(0.0),
        offset_y: px(1.0),
        blur: px(3.0),
        spread: px(0.0),
        color: if dark() { argb(0x33000000) } else { argb(0x123C2A1C) }.into(),
        inset: false,
    }]
}

/// Stable warm Material palette for sender avatars (12 slots, matching `mailstream::AVATAR_SLOTS`).
const AVATAR_BG: [(u32, u32); 12] = [
    (0xFFD96B43, 0xFFC75B34), // terracotta
    (0xFF3B7DD8, 0xFF4A8CE8), // cobalt
    (0xFF2E8B6E, 0xFF39A080), // sage
    (0xFF7B5AC4, 0xFF8E6ED9), // iris
    (0xFFC47F27, 0xFFD99338), // ochre
    (0xFFBF4E6A, 0xFFD45E7B), // rose
    (0xFF2D8596, 0xFF3A9BAE), // teal
    (0xFF5D7A3C, 0xFF71944B), // olive
    (0xFF8F5A45, 0xFFA66C55), // sienna
    (0xFF4B6CB7, 0xFF5D80CC), // slate blue
    (0xFF9C519C, 0xFFB362B3), // plum
    (0xFF3C8272, 0xFF4B9987), // pine
];

pub fn avatar_color(slot: u32) -> AdaptiveColor {
    let (l, d) = AVATAR_BG[(slot as usize) % AVATAR_BG.len()];
    adaptive(l, d)
}

/// Material tonal container for an accent hue (icon badges, soft chips): a light wash of the hue
/// in light mode and a slightly stronger one on the dark surfaces.
pub fn tonal(color: AdaptiveColor) -> AdaptiveColor {
    AdaptiveColor::new(color.light.opacity(0.13), color.dark.opacity(0.22))
}

/// Stable accent dot color per connected account index (matching `GPUI/src/design.rs`): the one
/// account palette the sidebar, list, chat, compose and settings all share.
pub fn account_color(index: usize) -> AdaptiveColor {
    const ACCOUNT_DOTS: [(u32, u32); 6] = [
        (0xFF007AFF, 0xFF0A84FF), // blue
        (0xFF34C759, 0xFF30D158), // green
        (0xFFFF9500, 0xFFFF9F0A), // orange
        (0xFFAF52DE, 0xFFBF5AF2), // purple
        (0xFFFF2D55, 0xFFFF375F), // pink
        (0xFF5AC8FA, 0xFF64D2FF), // cyan
    ];
    let (l, d) = ACCOUNT_DOTS[index % ACCOUNT_DOTS.len()];
    adaptive(l, d)
}

/// Parses a `#rrggbb` calendar color into an [`AdaptiveColor`], falling back to accent.
pub fn hex_color(hex: Option<&str>) -> AdaptiveColor {
    let Some(s) = hex else { return Colors::accent() };
    let trimmed = s.trim().trim_start_matches('#');
    if trimmed.len() == 6
        && let Ok(v) = u32::from_str_radix(trimmed, 16)
    {
        return AdaptiveColor::rgb(v, v);
    }
    Colors::accent()
}

/// Material Symbol SVG icons bundled directly from `GPUI/assets/icons/`.
pub mod icons {
    pub const INBOX: &str = include_str!("../../../../GPUI/assets/icons/inbox.svg");
    pub const STAR: &str = include_str!("../../../../GPUI/assets/icons/star.svg");
    pub const STAR_FILL: &str = include_str!("../../../../GPUI/assets/icons/star_fill.svg");
    pub const DRAFT: &str = include_str!("../../../../GPUI/assets/icons/draft.svg");
    pub const SEND: &str = include_str!("../../../../GPUI/assets/icons/send.svg");
    pub const ARCHIVE: &str = include_str!("../../../../GPUI/assets/icons/archive.svg");
    pub const REPORT: &str = include_str!("../../../../GPUI/assets/icons/report.svg");
    pub const DELETE: &str = include_str!("../../../../GPUI/assets/icons/delete.svg");
    pub const FOLDER: &str = include_str!("../../../../GPUI/assets/icons/folder.svg");
    pub const LABEL: &str = include_str!("../../../../GPUI/assets/icons/label.svg");
    pub const MAIL: &str = include_str!("../../../../GPUI/assets/icons/mail.svg");
    pub const FORUM: &str = include_str!("../../../../GPUI/assets/icons/forum.svg");
    pub const CALENDAR: &str = include_str!("../../../../GPUI/assets/icons/calendar_month_fill.svg");
    pub const SEARCH: &str = include_str!("../../../../GPUI/assets/icons/search.svg");
    pub const COMPOSE: &str = include_str!("../../../../GPUI/assets/icons/edit_square.svg");
    pub const REFRESH: &str = include_str!("../../../../GPUI/assets/icons/refresh.svg");
    pub const SIDEBAR: &str = include_str!("../../../../GPUI/assets/icons/left_panel_close.svg");
    pub const REPLY: &str = include_str!("../../../../GPUI/assets/icons/reply.svg");
    pub const REPLY_ALL: &str = include_str!("../../../../GPUI/assets/icons/reply_all.svg");
    pub const FORWARD: &str = include_str!("../../../../GPUI/assets/icons/forward.svg");
    pub const MARK_READ: &str = include_str!("../../../../GPUI/assets/icons/mark_email_read.svg");
    pub const MARK_UNREAD: &str = include_str!("../../../../GPUI/assets/icons/mark_email_unread.svg");
    pub const MOVE_INBOX: &str = include_str!("../../../../GPUI/assets/icons/move_to_inbox.svg");
    pub const ATTACH: &str = include_str!("../../../../GPUI/assets/icons/attach_file.svg");
    pub const CLOSE: &str = include_str!("../../../../GPUI/assets/icons/close.svg");
    pub const CHEVRON_LEFT: &str = include_str!("../../../../GPUI/assets/icons/chevron_left.svg");
    pub const CHEVRON_RIGHT: &str = include_str!("../../../../GPUI/assets/icons/chevron_right.svg");
    pub const SCHEDULE: &str = include_str!("../../../../GPUI/assets/icons/schedule.svg");
    pub const NOTIFICATIONS: &str = include_str!("../../../../GPUI/assets/icons/notifications_fill.svg");
    pub const NEWSPAPER: &str = include_str!("../../../../GPUI/assets/icons/newspaper_fill.svg");
    pub const GROUP: &str = include_str!("../../../../GPUI/assets/icons/group_fill.svg");
    pub const PERSON: &str = include_str!("../../../../GPUI/assets/icons/person.svg");
    pub const LOCATION: &str = include_str!("../../../../GPUI/assets/icons/location_on.svg");
    pub const ADD: &str = include_str!("../../../../GPUI/assets/icons/add.svg");
    pub const CHECK: &str = include_str!("../../../../GPUI/assets/icons/check.svg");
    pub const CHECK_CIRCLE: &str = include_str!("../../../../GPUI/assets/icons/check_circle.svg");
    pub const LAYERS: &str = include_str!("../../../../GPUI/assets/icons/layers.svg");
    pub const MENU: &str = include_str!("../../../../GPUI/assets/icons/menu.svg");
    pub const MINIMIZE: &str = include_str!("../../../../GPUI/assets/icons/minimize.svg");
    pub const FLOAT: &str = include_str!("../../../../GPUI/assets/icons/picture_in_picture.svg");
    pub const DOCK: &str = include_str!("../../../../GPUI/assets/icons/right_panel_open.svg");
    pub const SWAP: &str = include_str!("../../../../GPUI/assets/icons/swap_horiz.svg");
    pub const OPEN_IN_NEW: &str = include_str!("../../../../GPUI/assets/icons/open_in_new.svg");
}

/// Encodes an inline Material SVG as a `data:image/svg+xml` URI with `fill="currentColor"` so
/// NSH decodes it synchronously on frame 1 and tints it reactively via `.text_color(..)`.
pub fn icon_uri(raw: &str) -> String {
    use std::cell::RefCell;
    use std::collections::HashMap;
    thread_local! {
        static CACHE: RefCell<HashMap<Box<str>, String>> = RefCell::new(HashMap::new());
    }
    CACHE.with(|cache| {
        if let Some(hit) = cache.borrow().get(raw) {
            return hit.clone();
        }
        let body = if raw.contains("fill=") {
            raw.to_owned()
        } else {
            raw.replacen("<svg ", "<svg fill=\"currentColor\" ", 1)
        };
        let uri = format!("data:image/svg+xml,{}", body.replace('#', "%23"));
        cache.borrow_mut().insert(raw.into(), uri.clone());
        uri
    })
}

fn tintable_svg(raw: &str) -> String {
    icon_uri(raw)
}

/// Crisp vector icon drawn at native device pixels, inheriting `color` reactively across light/dark.
pub fn icon(raw: &str, size_pt: f32, color: AdaptiveColor) -> Svg {
    svg(tintable_svg(raw))
        .w(px(size_pt))
        .h(px(size_pt))
        .text_color(color)
}

/// Circular letter avatar with stable per-sender color slot.
pub fn avatar_circle(initials: String, slot: u32, size_pt: f32) -> View {
    let font_size = (size_pt * 0.42).clamp(10.0, 18.0);
    view()
        .w(px(size_pt))
        .h(px(size_pt))
        .rounded_full()
        .bg(avatar_color(slot))
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .child(
            text(initials)
                .text_size(px(font_size))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(Colors::on_accent())
                .number_of_lines(1),
        )
}

/// Compact icon button with hover/press washes.
pub fn icon_button(
    svg_raw: &str,
    size_pt: f32,
    tint: AdaptiveColor,
    tooltip_label: impl Into<SharedString>,
    on_press: impl Fn() + 'static,
) -> View {
    view()
        .w(px(30.0))
        .h(px(30.0))
        .rounded(px(8.0))
        .items_center()
        .justify_center()
        .cursor(Cursor::Pointer)
        .label(tooltip_label.into())
        .role(AccessibilityRole::Button)
        .hover(|s| s.bg(Colors::hover()))
        .active(|s| s.bg(Colors::pressed()))
        .on_press(on_press)
        .child(icon(svg_raw, size_pt, tint))
}

/// Compact pill button with optional icon and label.
pub fn pill_button(
    svg_raw: Option<&str>,
    label: impl Into<SharedString>,
    primary: bool,
    on_press: impl Fn() + 'static,
) -> View {
    let label: SharedString = label.into();
    let fg = if primary { Colors::on_accent() } else { Colors::text() };
    let bg = if primary { Colors::accent() } else { Colors::capsule() };
    let mut el = view()
        .h(px(30.0))
        .px(px(11.0))
        .rounded(px(9.0))
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .bg(bg)
        .cursor(Cursor::Pointer)
        .role(AccessibilityRole::Button)
        .when(!primary, |v| {
            v.border_1()
                .border_color(Colors::card_border())
                .hover(|s| s.bg(Colors::hover()))
                .active(|s| s.bg(Colors::pressed()))
        })
        .when(primary, |v| {
            v.hover(|s| s.opacity(0.92)).active(|s| s.opacity(0.84))
        })
        .on_press(on_press);
    if let Some(raw) = svg_raw {
        el = el.child(icon(raw, 15.0, fg));
    }
    el.child(
        text(label)
            .text_size(px(12.5))
            .font_weight(if primary { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
            .text_color(fg)
            .number_of_lines(1),
    )
}

/// Small tag / badge chip.
pub fn tag_chip(label: impl Into<SharedString>, bg: AdaptiveColor, fg: AdaptiveColor) -> View {
    let label: SharedString = label.into();
    view()
        .px(px(6.5))
        .py(px(1.5))
        .rounded(px(5.0))
        .bg(bg)
        .items_center()
        .justify_center()
        .child(
            text(label)
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg)
                .number_of_lines(1),
        )
}

/// Formats byte sizes compactly (`14 KB`, `2.4 MB`).
pub fn format_bytes(bytes: i64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{} KB", (bytes + 512) / 1024)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}
