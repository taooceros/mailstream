//! Enhanced Google Chat composer shared by the main space timeline and the Thread Island:
//! - Multiline auto-growing input (`Enter` sends unless IME composing; `Shift+Enter` adds newline).
//! - Google Chat markup formatting shortcuts (`⌘B` bold `*`, `⌘I` italic `_`, `⌘E` code `` ` ``,
//!   `⌘⇧X` strikethrough `~`) + compact formatting controls.
//! - Native file attachment picker (`icons::ATTACH`) and drag-and-drop file attachment strip.

use nsh_base::input;
use nsh_core::file_dialog::OpenDialog;
use nsh_core::keymap::When;
use nsh_core::prelude::*;

use mailstream_nsh_core::design::{Colors, format_bytes, icon, icon_button, icons};
use mailstream_nsh_core::shortcuts;
use mailstream_nsh_core::store;
use crate::state::{
    Surface, add_composer_files, chat_state, file_url_to_path, remove_composer_attachment,
    send_message, wrap_chat_markup,
};

pub fn chat_composer(surface: Surface, placeholder: String) -> View {
    let s = store::store();
    let cs = chat_state();
    let draft_sig = match surface {
        Surface::Log => s.chat_draft,
        Surface::Thread => cs.thread_draft,
    };
    let att_sig = match surface {
        Surface::Log => cs.main_attachments,
        Surface::Thread => cs.thread_attachments,
    };
    let (input_tid, send_tid, attach_tid, fmt_prefix) = match surface {
        Surface::Log => ("chat-input", "chat-send", "chat-attach", "chat-fmt"),
        Surface::Thread => (
            "chat-thread-input",
            "chat-thread-send",
            "chat-thread-attach",
            "chat-thread-fmt",
        ),
    };

    let dragging = signal(false);
    let composing = signal(false);
    let focused = signal(false);
    let selection = signal((0u32, 0u32));
    let controlled_sel = signal((0u32, 0u32));

    let apply_format = move |marker: &'static str| {
        let current = draft_sig.get_untracked();
        let (start, end) = selection.get_untracked();
        // If selection is still at (0, 0) while text is non-empty and never moved, place at end.
        let (s0, e0) = if start == 0 && end == 0 && !current.is_empty() {
            let end_u16: u32 = current.chars().map(|c| c.len_utf16() as u32).sum();
            (end_u16, end_u16)
        } else {
            (start, end)
        };
        let (next, next_sel) = wrap_chat_markup(&current, s0, e0, marker);
        batch(|| {
            draft_sig.set(next);
            selection.set(next_sel);
            controlled_sel.set(next_sel);
        });
    };

    let open_picker = move || {
        store::spawn_app(async move {
            let dialog = OpenDialog::files()
                .multiple(true)
                .button_label("Attach");
            if let Ok(Some(paths)) = pick_paths(dialog).await
                && !paths.is_empty()
            {
                add_composer_files(surface, paths);
            }
        });
    };

    view()
        .px(px(14.0))
        .pt(px(8.0))
        .pb(px(12.0))
        .border_t_1()
        .border_color(Colors::line())
        .bg(Colors::background())
        .on_file_drag_enter(move |_: &FileDragEvent| dragging.set(true))
        .on_file_drag_leave(move || dragging.set(false))
        .on_file_drop(move |ev: &FileDropEvent| {
            dragging.set(false);
            let paths = ev
                .uris
                .iter()
                .filter_map(|u| file_url_to_path(u))
                .collect::<Vec<_>>();
            if !paths.is_empty() {
                add_composer_files(surface, paths);
            }
        })
        // Drop zone banner while dragging files over the composer
        .child(dynamic(move || {
            dragging.get().then(|| {
                view()
                    .mb(px(8.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(9.0))
                    .bg(Colors::accent_soft())
                    .border_1()
                    .border_color(Colors::accent())
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(icon(icons::ATTACH, 15.0, Colors::accent()))
                    .child(
                        text("Drop files to attach to message")
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(Colors::accent()),
                    )
                    .into_element()
            })
        }))
        // Pending local attachments strip
        .child(dynamic(move || {
            let files = att_sig.get();
            (!files.is_empty()).then(|| {
                let mut row = view().mb(px(8.0)).flex_row().flex_wrap().gap(px(6.0));
                for att in files {
                    let id = att.id;
                    let is_img = att.mime.starts_with("image/") && att.path.exists();
                    let thumb_src = att.path.to_string_lossy().into_owned();
                    let size_str = format_bytes(att.size as i64);
                    row = row.child(
                        view()
                            .pl(px(7.0))
                            .pr(px(5.0))
                            .py(px(4.0))
                            .rounded(px(8.0))
                            .bg(Colors::fill())
                            .border_1()
                            .border_color(Colors::line())
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .test_id(&format!("chat-composer-att-{id}"))
                            .child(if is_img {
                                image(thumb_src)
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .rounded(px(4.0))
                                    .object_fit(ResizeMode::Cover)
                                    .into_element()
                            } else {
                                icon(icons::ATTACH, 14.0, Colors::accent()).into_element()
                            })
                            .child(
                                text(att.name)
                                    .max_w(px(160.0))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(Colors::text())
                                    .number_of_lines(1),
                            )
                            .child(
                                text(size_str)
                                    .text_size(px(10.5))
                                    .text_color(Colors::muted()),
                            )
                            .child(
                                view()
                                    .w(px(18.0))
                                    .h(px(18.0))
                                    .rounded(px(4.0))
                                    .items_center()
                                    .justify_center()
                                    .cursor(Cursor::Pointer)
                                    .hover(|st| st.bg(Colors::hover()))
                                    .on_press(move || remove_composer_attachment(surface, id))
                                    .child(icon(icons::CLOSE, 12.0, Colors::muted())),
                            ),
                    );
                }
                row.into_element()
            })
        }))
        // Bind Google Chat formatting shortcuts via keymap only while this composer has focus so
        // `mod+b`/`mod+i`/`mod+shift+x`/`mod+e` work consistently on macOS, Linux, Windows, and
        // headless tests without colliding with Mail browse or native text fields.
        .child(dynamic(move || {
            if focused.get() {
                let always = KeyOptions {
                    when: When::Always,
                    ..Default::default()
                };
                on_key_with("mod+b", always, move |_| apply_format("*"));
                on_key_with("mod+i", always, move |_| apply_format("_"));
                on_key_with("mod+shift+x", always, move |_| apply_format("~"));
                on_key_with("mod+e", always, move |_| apply_format("`"));
            }
            None::<View>
        }))
        // Rounded composer surface
        .child(
            view()
                .rounded(px(11.0))
                .bg(Colors::chip())
                .border_1()
                .border_color(move || {
                    if dragging.get() {
                        Colors::accent()
                    } else {
                        Colors::line()
                    }
                })
                .px(px(8.0))
                .py(px(6.0))
                .gap(px(4.0))
                .child(
                    view()
                        .flex_row()
                        .items_end()
                        .gap(px(6.0))
                        .child(
                            icon_button(
                                icons::ATTACH,
                                16.0,
                                Colors::glyph(),
                                "Attach files",
                                open_picker,
                            )
                            .test_id(attach_tid),
                        )
                        .child(
                            input()
                                .flex_1()
                                .min_h(px(30.0))
                                .max_h(px(120.0))
                                .px(px(6.0))
                                .py(px(4.0))
                                .bg(transparent_black())
                                .text_size(px(13.5))
                                .text_color(Colors::text())
                                .placeholder_color(Colors::placeholder_hsla)
                                .placeholder(placeholder)
                                .multiline(true)
                                .submit_behavior(SubmitBehavior::Submit)
                                .return_key_type(ReturnKeyType::Send)
                                .value(move || draft_sig.get())
                                .selected_range(move || controlled_sel.get())
                                .on_focus(move || focused.set(true))
                                .on_blur(move || focused.set(false))
                                .on_change(move |v: &str| draft_sig.set(v.to_owned()))
                                .on_selection_change(move |sel: &Selection| {
                                    selection.set((sel.start, sel.end));
                                })
                                .on_composition_change(move |comp: &Composition| {
                                    composing.set(comp.composing);
                                })
                                .on_submit(move |_: &str| {
                                    if !composing.get_untracked() {
                                        send_message(surface);
                                    }
                                })
                                .test_id(input_tid),
                        )
                        .child(dynamic(move || {
                            let can_send = !draft_sig.with(|d| d.trim().is_empty())
                                || att_sig.with(|a| !a.is_empty());
                            view()
                                .w(px(30.0))
                                .h(px(30.0))
                                .rounded(px(8.0))
                                .items_center()
                                .justify_center()
                                .bg(if can_send {
                                    Colors::accent()
                                } else {
                                    Colors::fill()
                                })
                                .when(can_send, |v| {
                                    v.cursor(Cursor::Pointer)
                                        .hover(|st| st.opacity(0.9))
                                        .on_press(move || send_message(surface))
                                })
                                .role(AccessibilityRole::Button)
                                .label("Send message")
                                .test_id(send_tid)
                                .child(icon(
                                    icons::SEND,
                                    15.0,
                                    if can_send {
                                        Colors::on_accent()
                                    } else {
                                        Colors::faint()
                                    },
                                ))
                                .into_element()
                        })),
                )
                // Quiet formatting micro-bar (`⌘B`/`Ctrl+B`, `⌘I`, `⇧⌘X`, `⌘E`)
                .child(
                    view()
                        .pl(px(36.0))
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(fmt_button(
                            format!("{fmt_prefix}-bold"),
                            "B",
                            shortcuts::with_shortcut("Bold", "mod+b"),
                            true,
                            false,
                            move || apply_format("*"),
                        ))
                        .child(fmt_button(
                            format!("{fmt_prefix}-italic"),
                            "I",
                            shortcuts::with_shortcut("Italic", "mod+i"),
                            false,
                            true,
                            move || apply_format("_"),
                        ))
                        .child(fmt_button(
                            format!("{fmt_prefix}-strike"),
                            "S",
                            shortcuts::with_shortcut("Strikethrough", "mod+shift+x"),
                            false,
                            false,
                            move || apply_format("~"),
                        ))
                        .child(fmt_button(
                            format!("{fmt_prefix}-code"),
                            "</>",
                            shortcuts::with_shortcut("Inline code", "mod+e"),
                            false,
                            false,
                            move || apply_format("`"),
                        )),
                ),
        )
}

fn fmt_button(
    tid: String,
    label: &'static str,
    tip: String,
    bold: bool,
    italic: bool,
    on_press: impl Fn() + 'static,
) -> View {
    let mut lbl = text(label)
        .text_size(px(11.0))
        .text_color(Colors::muted());
    if bold {
        lbl = lbl.font_weight(FontWeight::BOLD);
    } else {
        lbl = lbl.font_weight(FontWeight::MEDIUM);
    }
    if italic {
        lbl = lbl.italic();
    }
    if label == "S" {
        lbl = lbl.line_through();
    }
    view()
        .h(px(20.0))
        .px(px(6.0))
        .rounded(px(5.0))
        .items_center()
        .justify_center()
        .cursor(Cursor::Pointer)
        .role(AccessibilityRole::Button)
        .label(tip)
        .test_id(&tid)
        .hover(|st| st.bg(Colors::hover()))
        .on_press(on_press)
        .child(lbl)
}
