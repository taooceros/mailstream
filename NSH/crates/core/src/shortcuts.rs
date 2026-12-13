//! Unified Mailstream keyboard shortcut helpers, platform-aware keycap labels, shared Markdown
//! inline formatting, and the `?` / `mod+/` Keyboard Shortcuts reference overlay.

use nsh_core::keymap::{Keystroke, apple_keys};
use nsh_core::platform::Os;
use nsh_core::prelude::*;

use crate::design::{Colors, icon_button, icons, popover_shadow};
use crate::layout::is_compact;

/// Whether the active surface follows Apple keyboard conventions (`⌘`/`⇧`/`⌥`/`⌃`).
pub fn is_apple_os_for(target_os: Os) -> bool {
    apple_keys(target_os, false)
}

/// Whether the current NSH environment follows Apple keyboard conventions.
pub fn is_apple_os() -> bool {
    is_apple_os_for(os())
}

/// Canonical menu/display shortcut for Archive on `target_os`: `⌃⌘A` on macOS (matching AppKit
/// and GPUI), `Ctrl+Shift+E` on Linux/Windows. Single-key `E` works everywhere.
pub fn archive_menu_shortcut_for(target_os: Os) -> &'static str {
    if is_apple_os_for(target_os) {
        "ctrl+cmd+a"
    } else {
        "mod+shift+e"
    }
}

pub fn archive_menu_shortcut() -> &'static str {
    archive_menu_shortcut_for(os())
}

/// Canonical menu/display shortcut for Toggle Sidebar on `target_os`: `⌃⌘S` on macOS (matching
/// AppKit and GPUI), `Ctrl+\` on Linux/Windows. `mod+\` works everywhere.
pub fn sidebar_menu_shortcut_for(target_os: Os) -> &'static str {
    if is_apple_os_for(target_os) {
        "ctrl+cmd+s"
    } else {
        "mod+\\"
    }
}

pub fn sidebar_menu_shortcut() -> &'static str {
    sidebar_menu_shortcut_for(os())
}

/// Canonical Paste Plain Text shortcut on `target_os`: `⌥⇧⌘V` on macOS (matching AppKit and GPUI),
/// `Ctrl+Shift+V` on Linux/Windows.
pub fn paste_plain_shortcut_for(target_os: Os) -> &'static str {
    if is_apple_os_for(target_os) {
        "cmd+alt+shift+v"
    } else {
        "ctrl+shift+v"
    }
}

pub fn paste_plain_shortcut() -> &'static str {
    paste_plain_shortcut_for(os())
}

/// Formats an `nsh/keymap` keystroke specification for display on `target_os`
/// (e.g. `"mod+enter"` -> `"⌘↩"` on macOS, `"Ctrl+Enter"` on Linux/Windows).
pub fn key_label_for(spec: &str, target_os: Os) -> String {
    match spec {
        "shift+/" => return "?".to_owned(),
        "shift+3" => return "#".to_owned(),
        _ => {}
    }
    let apple = is_apple_os_for(target_os);
    Keystroke::parse(spec, target_os)
        .map(|ks| ks.label(target_os, apple))
        .unwrap_or_else(|_| spec.to_owned())
}

/// Formats an `nsh/keymap` keystroke specification for the current platform.
pub fn key_label(spec: &str) -> String {
    key_label_for(spec, os())
}

/// Formats a button tooltip / accessibility label with its platform-aware shortcut hint.
pub fn with_shortcut(label: &str, spec: &str) -> String {
    format!("{label} ({})", key_label(spec))
}

// MARK: - Keyboard Shortcuts Help Overlay (`?` / `mod+/`)

#[derive(Clone)]
struct ShortcutsHelpStore {
    open: Signal<bool>,
}

impl Default for ShortcutsHelpStore {
    fn default() -> Self {
        Self {
            open: signal(false),
        }
    }
}

fn help_store() -> ShortcutsHelpStore {
    global::<ShortcutsHelpStore>().get_untracked()
}

pub fn is_help_open() -> bool {
    help_store().open.get_untracked()
}

pub fn is_help_open_tracked() -> bool {
    help_store().open.get()
}

pub fn open_help() {
    help_store().open.set(true);
}

pub fn close_help() {
    help_store().open.set(false);
}

pub fn toggle_help() {
    help_store().open.update(|v| *v = !*v);
}

struct ShortcutRow {
    action: &'static str,
    keys: &'static [&'static str],
}

struct ShortcutGroup {
    title: &'static str,
    rows: Vec<ShortcutRow>,
}

fn shortcut_groups(target_os: Os) -> Vec<ShortcutGroup> {
    let apple = is_apple_os_for(target_os);
    let archive_keys: &'static [&'static str] = if apple {
        &["e", "ctrl+cmd+a"]
    } else {
        &["e", "mod+shift+e"]
    };
    let sidebar_keys: &'static [&'static str] = if apple {
        &["ctrl+cmd+s", "mod+\\"]
    } else {
        &["mod+\\"]
    };
    let paste_plain_keys: &'static [&'static str] = if apple {
        &["cmd+alt+shift+v"]
    } else {
        &["ctrl+shift+v"]
    };

    vec![
        ShortcutGroup {
            title: "Mail Navigation",
            rows: vec![
                ShortcutRow { action: "Next / Previous conversation", keys: &["j", "k"] },
                ShortcutRow { action: "Extend multi-selection", keys: &["shift+down", "shift+up"] },
                ShortcutRow { action: "Open focused conversation", keys: &["enter", "space"] },
                ShortcutRow { action: "Select all visible", keys: &["mod+a"] },
                ShortcutRow { action: "Search mail", keys: &["/", "mod+f"] },
                ShortcutRow { action: "Go back / Clear selection", keys: &["escape", "mod+["] },
                ShortcutRow { action: "Close open pane", keys: &["mod+w"] },
            ],
        },
        ShortcutGroup {
            title: "Mail Actions",
            rows: vec![
                ShortcutRow { action: "New message", keys: &["c", "mod+n"] },
                ShortcutRow { action: "Reply", keys: &["r", "mod+r"] },
                ShortcutRow { action: "Reply all", keys: &["a", "mod+shift+r"] },
                ShortcutRow { action: "Forward", keys: &["f", "mod+shift+f"] },
                ShortcutRow { action: "Archive", keys: archive_keys },
                ShortcutRow { action: "Move to Inbox", keys: &["mod+shift+i"] },
                ShortcutRow { action: "Move to Trash", keys: &["mod+backspace", "shift+3"] },
                ShortcutRow { action: "Star / Unstar", keys: &["s", "mod+shift+l"] },
                ShortcutRow { action: "Mark read / unread", keys: &["u", "mod+shift+u"] },
                ShortcutRow { action: "Waiting on you / Resolve", keys: &["d", "mod+shift+d"] },
                ShortcutRow { action: "Tag & category", keys: &["l", "mod+shift+g"] },
                ShortcutRow { action: "Undo last action", keys: &["mod+z"] },
                ShortcutRow { action: "Get new mail", keys: &["mod+shift+n"] },
            ],
        },
        ShortcutGroup {
            title: "Compose & Quick Reply",
            rows: vec![
                ShortcutRow { action: "Send message", keys: &["mod+enter"] },
                ShortcutRow { action: "Attach files", keys: &["mod+shift+a"] },
                ShortcutRow { action: "Move quick reply to compose", keys: &["mod+shift+o"] },
                ShortcutRow { action: "Close draft", keys: &["mod+w"] },
                ShortcutRow { action: "Next / Previous field", keys: &["tab", "shift+tab"] },
                ShortcutRow { action: "Bold / Italic", keys: &["mod+b", "mod+i"] },
                ShortcutRow { action: "Link / Strikethrough / Code", keys: &["mod+k", "mod+shift+x", "mod+e"] },
                ShortcutRow { action: "Paste plain text", keys: paste_plain_keys },
            ],
        },
        ShortcutGroup {
            title: "Google Chat",
            rows: vec![
                ShortcutRow { action: "Next / Previous space", keys: &["j", "k"] },
                ShortcutRow { action: "Open focused space", keys: &["enter"] },
                ShortcutRow { action: "Search conversations", keys: &["/", "mod+f"] },
                ShortcutRow { action: "New chat", keys: &["mod+n"] },
                ShortcutRow { action: "Refresh chat", keys: &["mod+r"] },
                ShortcutRow { action: "Back / Close space", keys: &["mod+[", "mod+w"] },
                ShortcutRow { action: "Bold / Italic / Strike / Code", keys: &["mod+b", "mod+i", "mod+shift+x", "mod+e"] },
            ],
        },
        ShortcutGroup {
            title: "Calendar",
            rows: vec![
                ShortcutRow { action: "Agenda / Day / Week view", keys: &["a", "d", "w"] },
                ShortcutRow { action: "Jump to today", keys: &["t"] },
                ShortcutRow { action: "Next / Previous period", keys: &["n", "p"] },
                ShortcutRow { action: "Next / Previous event", keys: &["down", "up"] },
                ShortcutRow { action: "Open event details", keys: &["enter"] },
                ShortcutRow { action: "New event / Refresh", keys: &["mod+n", "mod+r"] },
                ShortcutRow { action: "Save event in editor", keys: &["mod+enter"] },
                ShortcutRow { action: "Back / Close event", keys: &["mod+[", "mod+w"] },
            ],
        },
        ShortcutGroup {
            title: "Global & Views",
            rows: vec![
                ShortcutRow { action: "Mail / Chat / Calendar / Settings", keys: &["mod+1", "mod+2", "mod+3", "mod+4"] },
                ShortcutRow { action: "Switch unified mailbox", keys: &["mod+alt+1", "mod+alt+6"] },
                ShortcutRow { action: "Toggle sidebar", keys: sidebar_keys },
                ShortcutRow { action: "New chat from anywhere", keys: &["mod+alt+n"] },
                ShortcutRow { action: "Settings", keys: &["mod+,"] },
                ShortcutRow { action: "Re-tag all mail", keys: &["mod+shift+t"] },
                ShortcutRow { action: "Toggle frame rate HUD", keys: &["mod+alt+p"] },
                ShortcutRow { action: "Keyboard shortcuts", keys: &["shift+/", "mod+/"] },
            ],
        },
    ]
}

fn keycap(label: String) -> View {
    view()
        .h(px(22.0))
        .min_w(px(22.0))
        .px(px(6.0))
        .rounded(px(5.0))
        .bg(Colors::chip())
        .border_1()
        .border_color(Colors::line())
        .items_center()
        .justify_center()
        .child(
            text(label)
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(Colors::text())
                .number_of_lines(1),
        )
}

fn render_group(group: ShortcutGroup, target_os: Os) -> View {
    let rows = group.rows.iter().map(|row| {
        let caps = row
            .keys
            .iter()
            .map(|spec| keycap(key_label_for(spec, target_os)));
        view()
            .py(px(5.0))
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                text(row.action)
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(12.5))
                    .text_color(Colors::text())
                    .number_of_lines(1),
            )
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .flex_shrink_0()
                    .gap(px(4.0))
                    .child(caps),
            )
    });

    view()
        .p(px(12.0))
        .rounded(px(11.0))
        .bg(Colors::tray())
        .border_1()
        .border_color(Colors::line())
        .gap(px(2.0))
        .child(
            text(group.title)
                .pb(px(4.0))
                .text_size(px(11.0))
                .font_weight(FontWeight::BOLD)
                .text_color(Colors::muted())
                .number_of_lines(1),
        )
        .child(rows)
}

/// Modal Keyboard Shortcuts reference overlay (`?` / `mod+/`).
pub fn shortcuts_help_overlay() -> impl IntoElement {
    let st = help_store();

    dynamic(move || {
        if !st.open.get() {
            return None;
        }
        let target_os = os();
        let compact = is_compact();
        let groups = shortcut_groups(target_os);
        let subtitle = if is_apple_os_for(target_os) {
            "Single-key shortcuts pause automatically while typing."
        } else {
            "Ctrl shortcuts work across views; single-key shortcuts pause while typing."
        };

        let body = if compact {
            view()
                .p(px(14.0))
                .gap(px(10.0))
                .child(groups.into_iter().map(|g| render_group(g, target_os)))
        } else {
            let mut left = Vec::new();
            let mut right = Vec::new();
            for (i, g) in groups.into_iter().enumerate() {
                // Balance heights: Mail Navigation + Mail Actions on left; Compose + Chat +
                // Calendar + Global on right (or split 0,1,2 vs 3,4,5).
                if i < 2 || i == 4 {
                    left.push(render_group(g, target_os));
                } else {
                    right.push(render_group(g, target_os));
                }
            }
            view()
                .p(px(16.0))
                .flex_row()
                .items_start()
                .gap(px(12.0))
                .child(view().flex_1().min_w(px(0.0)).gap(px(12.0)).child(left))
                .child(view().flex_1().min_w(px(0.0)).gap(px(12.0)).child(right))
        };

        Some(
            overlay()
                .inset_0()
                .on_cancel(close_help)
                .child(
                    view()
                        .flex_1()
                        .bg(Colors::scrim())
                        .items_center()
                        .justify_center()
                        .p(px(20.0))
                        .on_press(close_help)
                        .test_id("shortcuts-help-backdrop")
                        .child(
                            view()
                                .w(if compact { px(420.0) } else { px(820.0) })
                                .max_w(relative(0.95))
                                .h(if compact { px(580.0) } else { px(660.0) })
                                .max_h(relative(0.88))
                                .rounded(px(16.0))
                                .bg(Colors::background())
                                .border_1()
                                .border_color(Colors::border())
                                .shadow(popover_shadow())
                                .overflow_hidden()
                                .on_press(|| {})
                                .test_id("shortcuts-help-modal")
                                // Header
                                .child(
                                    view()
                                        .px(px(18.0))
                                        .py(px(12.0))
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(12.0))
                                        .border_b_1()
                                        .border_color(Colors::line())
                                        .child(
                                            view()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .gap(px(2.0))
                                                .child(
                                                    text("Keyboard Shortcuts")
                                                        .text_size(px(15.0))
                                                        .font_weight(FontWeight::BOLD)
                                                        .text_color(Colors::text())
                                                        .number_of_lines(1),
                                                )
                                                .child(
                                                    text(subtitle)
                                                        .text_size(px(11.5))
                                                        .text_color(Colors::muted())
                                                        .number_of_lines(1),
                                                ),
                                        )
                                        .child(
                                            icon_button(
                                                icons::CLOSE,
                                                16.0,
                                                Colors::glyph(),
                                                "Close shortcuts (Esc)",
                                                close_help,
                                            )
                                            .test_id("shortcuts-help-close"),
                                        ),
                                )
                                // Scrollable shortcut grid
                                .child(scroll().flex_1().child(body)),
                        ),
                ),
        )
    })
}

// MARK: - Shared UTF-16 Markdown inline formatting (Compose + Quick Reply)

/// Converts a UTF-16 code unit offset into a valid UTF-8 byte offset in `text`, clamping to end.
pub fn utf16_to_byte(text: &str, utf16_offset: u32) -> usize {
    let target = utf16_offset as usize;
    let mut u16_pos = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        if u16_pos >= target {
            return byte_idx;
        }
        u16_pos += ch.len_utf16();
    }
    text.len()
}

/// Converts a UTF-8 byte offset in `text` into a UTF-16 code unit offset.
pub fn byte_to_utf16(text: &str, byte_offset: usize) -> u32 {
    let clamped = byte_offset.min(text.len());
    let mut u16_pos = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        if byte_idx >= clamped {
            break;
        }
        u16_pos += ch.len_utf16();
    }
    u16_pos as u32
}

/// Replaces the UTF-16 selection `sel` in `text` with `replacement`, returning updated text and
/// caret selection placed after the inserted text.
pub fn replace_selection(text: &str, sel: (u32, u32), replacement: &str) -> (String, (u32, u32)) {
    let (s_u16, e_u16) = if sel.0 <= sel.1 { sel } else { (sel.1, sel.0) };
    let start = utf16_to_byte(text, s_u16);
    let end = utf16_to_byte(text, e_u16);
    let mut out = String::with_capacity(text.len() - (end - start) + replacement.len());
    out.push_str(&text[..start]);
    out.push_str(replacement);
    out.push_str(&text[end..]);
    let caret = byte_to_utf16(&out, start + replacement.len());
    (out, (caret, caret))
}

/// Wraps (or unwraps) the selection `sel` (UTF-16 `(start, end)`) in `marker`
/// (`**`, `*`, `~~`, `` ` ``), returning the updated text and updated UTF-16 selection.
pub fn wrap_selection(text: &str, sel: (u32, u32), marker: &str) -> (String, (u32, u32)) {
    let (s_u16, e_u16) = if sel.0 <= sel.1 { sel } else { (sel.1, sel.0) };
    let start = utf16_to_byte(text, s_u16);
    let end = utf16_to_byte(text, e_u16);
    let m = marker.len();

    if start == end {
        let pos = start;
        if pos >= m
            && text.get(pos - m..pos) == Some(marker)
            && text.get(pos..pos + m) == Some(marker)
        {
            let mut out = String::with_capacity(text.len() - 2 * m);
            out.push_str(&text[..pos - m]);
            out.push_str(&text[pos + m..]);
            let caret = byte_to_utf16(&out, pos - m);
            return (out, (caret, caret));
        }
        let mut out = String::with_capacity(text.len() + 2 * m);
        out.push_str(&text[..pos]);
        out.push_str(marker);
        out.push_str(marker);
        out.push_str(&text[pos..]);
        let caret = byte_to_utf16(&out, pos + m);
        return (out, (caret, caret));
    }

    let selected = &text[start..end];
    let surrounding_match = if marker == "*" {
        let left = text[..start].bytes().rev().take_while(|&b| b == b'*').count();
        let right = text[end..].bytes().take_while(|&b| b == b'*').count();
        matches!(left.min(right), 1 | 3)
    } else {
        start >= m
            && text.get(start - m..start) == Some(marker)
            && text.get(end..end + m) == Some(marker)
    };

    if surrounding_match {
        let mut out = String::with_capacity(text.len() - 2 * m);
        out.push_str(&text[..start - m]);
        out.push_str(selected);
        out.push_str(&text[end + m..]);
        let new_start = byte_to_utf16(&out, start - m);
        let new_end = byte_to_utf16(&out, end - m);
        (out, (new_start, new_end))
    } else if selected.len() > 2 * m
        && selected.starts_with(marker)
        && selected.ends_with(marker)
        && !selected[m..selected.len() - m].contains(marker)
    {
        let inner = &selected[m..selected.len() - m];
        let mut out = String::with_capacity(text.len() - 2 * m);
        out.push_str(&text[..start]);
        out.push_str(inner);
        out.push_str(&text[end..]);
        let new_start = byte_to_utf16(&out, start);
        let new_end = byte_to_utf16(&out, start + inner.len());
        (out, (new_start, new_end))
    } else {
        let mut out = String::with_capacity(text.len() + 2 * m);
        out.push_str(&text[..start]);
        out.push_str(marker);
        out.push_str(selected);
        out.push_str(marker);
        out.push_str(&text[end..]);
        let new_start = byte_to_utf16(&out, start + m);
        let new_end = byte_to_utf16(&out, end + m);
        (out, (new_start, new_end))
    }
}

/// Inserts a Markdown link `[label](url)`: wraps the selection as `[selected](url)` with `url`
/// selected, or inserts `[](url)` with the caret inside `[]` when nothing is selected.
pub fn insert_link(text: &str, sel: (u32, u32)) -> (String, (u32, u32)) {
    let (s_u16, e_u16) = if sel.0 <= sel.1 { sel } else { (sel.1, sel.0) };
    let start = utf16_to_byte(text, s_u16);
    let end = utf16_to_byte(text, e_u16);

    if start == end {
        let mut out = String::with_capacity(text.len() + 7);
        out.push_str(&text[..start]);
        out.push_str("[](url)");
        out.push_str(&text[end..]);
        let caret = byte_to_utf16(&out, start + 1);
        (out, (caret, caret))
    } else {
        let selected = &text[start..end];
        let link = format!("[{selected}](url)");
        let url_start = start + 1 + selected.len() + 2;
        let mut out = String::with_capacity(text.len() + 7);
        out.push_str(&text[..start]);
        out.push_str(&link);
        out.push_str(&text[end..]);
        let new_start = byte_to_utf16(&out, url_start);
        let new_end = byte_to_utf16(&out, url_start + 3);
        (out, (new_start, new_end))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_labels_adapt_to_platform() {
        assert_eq!(key_label_for("mod+enter", Os::MacOs), "⌘↩");
        assert_eq!(key_label_for("mod+enter", Os::Linux), "Ctrl+Enter");
        assert_eq!(key_label_for("mod+shift+n", Os::MacOs), "⇧⌘N");
        assert_eq!(key_label_for("mod+shift+n", Os::Linux), "Ctrl+Shift+N");
        assert_eq!(key_label_for("ctrl+cmd+a", Os::MacOs), "⌃⌘A");
        assert_eq!(key_label_for("mod+backspace", Os::MacOs), "⌘⌫");
        assert_eq!(key_label_for("mod+backspace", Os::Windows), "Ctrl+Backspace");
        assert_eq!(key_label_for("shift+/", Os::MacOs), "?");
        assert_eq!(key_label_for("shift+3", Os::Linux), "#");
    }

    #[test]
    fn platform_menu_shortcuts_parse_cleanly() {
        for target in [Os::MacOs, Os::Linux, Os::Windows] {
            assert!(Keystroke::parse(archive_menu_shortcut_for(target), target).is_ok());
            assert!(Keystroke::parse(sidebar_menu_shortcut_for(target), target).is_ok());
            assert!(Keystroke::parse(paste_plain_shortcut_for(target), target).is_ok());
            for group in shortcut_groups(target) {
                for row in group.rows {
                    for spec in row.keys {
                        assert!(
                            Keystroke::parse(spec, target).is_ok(),
                            "invalid shortcut spec {spec:?} for {target:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn replace_selection_handles_utf16() {
        let (out, sel) = replace_selection("hi 😀 there", (3, 5), "plain");
        assert_eq!(out, "hi plain there");
        assert_eq!(sel, (8, 8));
    }
}
