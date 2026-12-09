//! Right-side Thread Reading Pane with native WKWebView HTML rendering, attachment chips,
//! message actions, and an inline Quick Reply composer.

use nsh_base::input;
use nsh_core::prelude::*;

use crate::design::{
    Colors, avatar_circle, format_bytes, icon, icon_button, icons, island_shadow, pill_button,
    tag_chip,
};
use crate::engine::{InlineParts, MailWebView, Message, Thread};
use crate::store;

/// Reading pane island shown beside the conversation list when a thread is selected.
pub fn reader_island() -> impl IntoElement {
    let s = store::store();

    view()
        .flex_1()
        .min_w(px(420.0))
        .rounded(px(14.0))
        .bg(Colors::background())
        .border_1()
        .border_color(Colors::card_border())
        .shadow(island_shadow())
        .overflow_hidden()
        .test_id("reader-pane")
        .child(dynamic(move || {
            let loading = s.loading_thread.get();
            let thread = s.active_thread.get();
            match thread {
                Some(thread) => thread_view(thread).into_element(),
                None if loading => view()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .child(
                        text("Loading conversation…")
                            .text_size(px(13.5))
                            .text_color(Colors::muted()),
                    )
                    .into_element(),
                None => view().flex_1().into_element(),
            }
        }))
}

fn thread_view(thread: Thread) -> View {
    let s = store::store();
    let id = thread.conversation.id.clone();
    let id_star = id.clone();
    let id_arch = id.clone();
    let id_trash = id.clone();
    let id_read = id.clone();
    let id_wait = id.clone();

    let starred = thread.messages.iter().any(|m| m.starred);
    let is_waiting = s.conversations.with_untracked(|list| {
        list.iter()
            .find(|c| c.id == id)
            .is_some_and(|c| c.waiting)
    });
    let can_restore = s.conversations.with_untracked(|list| {
        list.iter()
            .find(|c| c.id == id)
            .is_some_and(|c| c.can_restore())
    });

    let thread_reply = thread.clone();
    let thread_reply_all = thread.clone();
    let thread_fwd = thread.clone();
    let subject = if thread.conversation.subject.is_empty() {
        "(No Subject)".to_owned()
    } else {
        thread.conversation.subject.clone()
    };
    let count = thread.messages.len();
    let account_label = thread.conversation.account.clone();
    let messages = thread.messages.clone();

    view()
        .flex_1()
        // Action toolbar
        .child(
            view()
                .h(px(46.0))
                .px(px(12.0))
                .flex_row()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(Colors::line())
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(icon_button(
                            icons::CLOSE,
                            16.0,
                            Colors::glyph(),
                            "Close reader",
                            store::close_reader,
                        ))
                        .child(icon_button(
                            if starred { icons::STAR_FILL } else { icons::STAR },
                            16.0,
                            if starred { Colors::star() } else { Colors::glyph() },
                            "Star",
                            move || store::toggle_star(id_star.clone()),
                        ))
                        .child(icon_button(
                            icons::MARK_UNREAD,
                            16.0,
                            Colors::glyph(),
                            "Mark unread",
                            move || store::set_read(id_read.clone(), false),
                        ))
                        .child(icon_button(
                            icons::SCHEDULE,
                            16.0,
                            if is_waiting { Colors::waiting() } else { Colors::glyph() },
                            "Toggle Waiting on you",
                            move || store::toggle_waiting(id_wait.clone()),
                        ))
                        .child(if can_restore {
                            icon_button(
                                icons::MOVE_INBOX,
                                16.0,
                                Colors::glyph(),
                                "Restore to Inbox",
                                move || store::restore(id_arch.clone()),
                            )
                        } else {
                            icon_button(
                                icons::ARCHIVE,
                                16.0,
                                Colors::glyph(),
                                "Archive",
                                move || store::archive(id_arch.clone()),
                            )
                        })
                        .child(icon_button(
                            icons::DELETE,
                            16.0,
                            Colors::danger(),
                            "Trash",
                            move || store::trash(id_trash.clone()),
                        )),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(pill_button(Some(icons::REPLY), "Reply", false, move || {
                            store::open_compose_reply(&thread_reply, false);
                        }))
                        .child(pill_button(
                            Some(icons::REPLY_ALL),
                            "Reply All",
                            false,
                            move || {
                                store::open_compose_reply(&thread_reply_all, true);
                            },
                        ))
                        .child(pill_button(
                            Some(icons::FORWARD),
                            "Forward",
                            false,
                            move || {
                                store::open_compose_forward(&thread_fwd);
                            },
                        )),
                ),
        )
        // Scrollable subject + message cards
        .child(
            scroll()
                .flex_1()
                .child(
                    view()
                        .px(px(18.0))
                        .py(px(16.0))
                        .gap(px(14.0))
                        // Thread subject header
                        .child(
                            view()
                                .gap(px(6.0))
                                .child(
                                    text(subject)
                                        .text_size(px(18.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(Colors::text())
                                        .test_id("reader-subject"),
                                )
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(tag_chip(
                                            format!(
                                                "{count} {}",
                                                if count == 1 { "message" } else { "messages" }
                                            ),
                                            Colors::chip(),
                                            Colors::muted(),
                                        ))
                                        .child(tag_chip(
                                            account_label,
                                            Colors::chip(),
                                            Colors::muted(),
                                        ))
                                        .when(is_waiting, |v| {
                                            v.child(tag_chip(
                                                "Waiting on you",
                                                Colors::waiting_fill(),
                                                Colors::on_waiting_fill(),
                                            ))
                                        }),
                                ),
                        )
                        // Message cards
                        .child(messages.into_iter().map(message_card)),
                ),
        )
        // Inline Quick Reply composer
        .child(quick_reply_bar())
}

fn message_card(msg: Message) -> View {
    let sender = msg.sender();
    let sender_name = sender.display_name().to_owned();
    let sender_email = sender.email.clone();
    let to_summary = if msg.to.is_empty() {
        String::new()
    } else {
        format!(
            "to {}",
            msg.to
                .iter()
                .map(|a| a.display_name())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let initials = if msg.avatar.initial.is_empty() {
        sender_name
            .chars()
            .next()
            .unwrap_or('?')
            .to_uppercase()
            .to_string()
    } else {
        msg.avatar.initial.clone()
    };
    let slot = msg.avatar.slot;
    let when = if !msg.when.is_empty() {
        msg.when.clone()
    } else {
        msg.date.clone().unwrap_or_default()
    };
    let attachments = msg.attachments.clone();
    let html_body = msg.html_body().map(str::to_owned);
    let plain_body = msg
        .text
        .clone()
        .or_else(|| msg.error.clone())
        .unwrap_or_default();

    view()
        .p(px(14.0))
        .rounded(px(12.0))
        .bg(Colors::fill())
        .border_1()
        .border_color(Colors::line())
        .gap(px(10.0))
        // Message header
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(avatar_circle(initials, slot, 32.0))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(1.5))
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    text(sender_name)
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(Colors::text())
                                        .number_of_lines(1),
                                )
                                .child(
                                    text(format!("<{sender_email}>"))
                                        .text_size(px(11.5))
                                        .text_color(Colors::muted())
                                        .number_of_lines(1),
                                ),
                        )
                        .when(!to_summary.is_empty(), |v| {
                            v.child(
                                text(to_summary)
                                    .text_size(px(11.5))
                                    .text_color(Colors::muted())
                                    .number_of_lines(1),
                            )
                        }),
                )
                .child(
                    text(when)
                        .text_size(px(11.5))
                        .text_color(Colors::muted()),
                ),
        )
        // Attachments bar
        .when(!attachments.is_empty(), |v| {
            v.child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(6.0))
                    .child(attachments.into_iter().map(|att| {
                        view()
                            .px(px(9.0))
                            .py(px(5.0))
                            .rounded(px(8.0))
                            .bg(Colors::background())
                            .border_1()
                            .border_color(Colors::card_border())
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(icon(icons::ATTACH, 14.0, Colors::accent()))
                            .child(
                                text(att.filename)
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(Colors::text())
                                    .number_of_lines(1),
                            )
                            .child(
                                text(format_bytes(att.size))
                                    .text_size(px(11.0))
                                    .text_color(Colors::muted()),
                            )
                    })),
            )
        })
        // Body: Native WKWebView for HTML messages, crisp native text for plain text.
        .child(match html_body {
            Some(html) => html_message_view(html, plain_body).into_element(),
            None => view()
                .pt(px(2.0))
                .child(
                    text(plain_body)
                        .text_size(px(13.5))
                        .text_color(Colors::text())
                        .selectable(true),
                )
                .into_element(),
        })
}

/// Renders an HTML email inside NSH's native `WebView` (`WKWebView` on macOS) with auto-sizing
/// height reported via `window.nsh.postMessage`, styled with Mailstream's shared `mail_html.rs`.
fn html_message_view(raw_html: String, plain_fallback: String) -> View {
    let height = signal(px(150.0));
    let web_ok = signal(true);
    spawn(async move {
        web_ok.set(web_view_available().await);
    });

    let raw_for_web = raw_html.clone();
    view().child(dynamic(move || {
        if !web_ok.get() {
            return view()
                .pt(px(2.0))
                .child(
                    text(plain_fallback.clone())
                        .text_size(px(13.5))
                        .text_color(Colors::text())
                        .selectable(true),
                )
                .into_element();
        }
        let raw_html = raw_for_web.clone();
        let web_ref = element_ref();
        let document = move || {
            let remote = store::store().show_remote_images.get();
            mailstream::mail_web_document(raw_html.clone(), InlineParts::Files, remote)
        };

        let measure_script = format!(
            "{}\n(() => {{\
              const postHeight = () => {{\
                const h = Math.max(document.body ? document.body.scrollHeight : 0,\
                                   document.documentElement ? document.documentElement.scrollHeight : 0);\
                if (h > 20 && window.nsh) window.nsh.postMessage('height:' + Math.ceil(h + 14));\
              }};\
              try {{\
                const read = {};\
                if (typeof read === 'string' && window.nsh) window.nsh.postMessage('colours:' + read);\
              }} catch (_) {{}}\
              postHeight();\
              setTimeout(postHeight, 160);\
              if (typeof ResizeObserver !== 'undefined' && document.body) {{\
                new ResizeObserver(postHeight).observe(document.body);\
              }}\
            }})();",
            mailstream::mail_web_script(MailWebView::WebKit),
            mailstream::MAIL_WEB_COLOURS,
        );

        view()
            .rounded(px(8.0))
            .overflow_hidden()
            .bg(Colors::background())
            .border_1()
            .border_color(Colors::card_border())
            .px(px(10.0))
            .py(px(6.0))
            .child(
                web_view_html(document, None)
                    .element_ref(&web_ref)
                    .h(move || height.get())
                    .scrollable(false)
                    .injected_java_script(measure_script)
                    .on_message(move |msg: &str| {
                        if let Some(val) = msg.strip_prefix("height:")
                            && let Ok(h) = val.parse::<f32>()
                        {
                            height.set(px(h.clamp(70.0, 1400.0)));
                        } else if let Some(payload) = msg.strip_prefix("colours:") {
                            let theme = if dark() {
                                mailstream::HtmlTheme {
                                    dark: true,
                                    surface: 0x231E1B,
                                    text: 0xF6EFE7,
                                    link: 0x0A84FF,
                                }
                            } else {
                                mailstream::HtmlTheme {
                                    dark: false,
                                    surface: 0xFFFDF9,
                                    text: 0x2B2420,
                                    link: 0x007AFF,
                                }
                            };
                            if let Some(moved) =
                                mailstream::mail_web_recolour(payload.to_owned(), theme)
                            {
                                web_ref.inject_java_script(&moved.script);
                            }
                        }
                    }),
            )
            .into_element()
    }))
}

fn quick_reply_bar() -> View {
    let s = store::store();

    view()
        .px(px(14.0))
        .py(px(10.0))
        .border_t_1()
        .border_color(Colors::line())
        .bg(Colors::background())
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            input()
                .flex_1()
                .h(px(34.0))
                .px(px(11.0))
                .rounded(px(9.0))
                .bg(Colors::fill())
                .border_1()
                .border_color(Colors::border())
                .text_size(px(13.0))
                .text_color(Colors::text())
                .placeholder_color(Colors::placeholder_hsla)
                .placeholder("Quick reply…")
                .return_key_type(ReturnKeyType::Send)
                .value(move || s.quick_reply.get())
                .on_change(move |v: &str| s.quick_reply.set(v.to_owned()))
                .on_submit(move |_: &str| store::send_quick_reply())
                .test_id("quick-reply-input"),
        )
        .child(pill_button(Some(icons::SEND), "Send", true, store::send_quick_reply))
}
