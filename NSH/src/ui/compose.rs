//! Floating Compose / Reply / Forward modal overlay using native NSH text inputs.

use nsh_base::input;
use nsh_core::prelude::*;

use crate::design::{Colors, icon, icon_button, icons, pill_button, popover_shadow};
use crate::store;

pub fn compose_modal() -> impl IntoElement {
    let s = store::store();
    dynamic(move || {
        let draft = s.compose.get()?;
        Some(compose_sheet(draft.title, draft.from, draft.sending, draft.error))
    })
}

fn compose_sheet(
    title: String,
    from: String,
    sending: bool,
    error: Option<String>,
) -> View {
    let s = store::store();

    view()
        .absolute()
        .inset_0()
        .bg(Colors::scrim())
        .items_center()
        .justify_center()
        .p(px(24.0))
        .test_id("compose-modal")
        .child(
            view()
                .w(px(600.0))
                .max_w(relative(0.92))
                .rounded(px(16.0))
                .bg(Colors::background())
                .border_1()
                .border_color(Colors::border())
                .shadow(popover_shadow())
                .overflow_hidden()
                // Header
                .child(
                    view()
                        .h(px(48.0))
                        .px(px(16.0))
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(Colors::line())
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(icon(icons::COMPOSE, 16.0, Colors::accent()))
                                .child(
                                    text(title)
                                        .text_size(px(14.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(Colors::text()),
                                ),
                        )
                        .child(icon_button(
                            icons::CLOSE,
                            16.0,
                            Colors::glyph(),
                            "Discard draft",
                            move || s.compose.set(None),
                        )),
                )
                // Form fields
                .child(
                    view()
                        .px(px(16.0))
                        .py(px(12.0))
                        .gap(px(8.0))
                        .child(field_row("From", text(if from.is_empty() { "Default account".to_owned() } else { from }).text_size(px(13.0)).text_color(Colors::muted())))
                        .child(field_row(
                            "To",
                            input()
                                .flex_1()
                                .h(px(30.0))
                                .text_size(px(13.0))
                                .text_color(Colors::text())
                                .placeholder_color(Colors::placeholder_hsla)
                                .placeholder("recipient@example.com")
                                .value(move || {
                                    s.compose
                                        .with(|d| d.as_ref().map(|x| x.to.clone()).unwrap_or_default())
                                })
                                .on_change(move |v: &str| {
                                    s.compose.update(|d| {
                                        if let Some(x) = d {
                                            x.to = v.to_owned();
                                        }
                                    });
                                })
                                .test_id("compose-to"),
                        ))
                        .child(field_row(
                            "Cc",
                            input()
                                .flex_1()
                                .h(px(30.0))
                                .text_size(px(13.0))
                                .text_color(Colors::text())
                                .placeholder_color(Colors::placeholder_hsla)
                                .placeholder("Optional")
                                .value(move || {
                                    s.compose
                                        .with(|d| d.as_ref().map(|x| x.cc.clone()).unwrap_or_default())
                                })
                                .on_change(move |v: &str| {
                                    s.compose.update(|d| {
                                        if let Some(x) = d {
                                            x.cc = v.to_owned();
                                        }
                                    });
                                }),
                        ))
                        .child(field_row(
                            "Subject",
                            input()
                                .flex_1()
                                .h(px(30.0))
                                .text_size(px(13.0))
                                .text_color(Colors::text())
                                .placeholder_color(Colors::placeholder_hsla)
                                .placeholder("Subject")
                                .value(move || {
                                    s.compose.with(|d| {
                                        d.as_ref().map(|x| x.subject.clone()).unwrap_or_default()
                                    })
                                })
                                .on_change(move |v: &str| {
                                    s.compose.update(|d| {
                                        if let Some(x) = d {
                                            x.subject = v.to_owned();
                                        }
                                    });
                                })
                                .test_id("compose-subject"),
                        ))
                        .child(
                            input()
                                .multiline(true)
                                .h(px(210.0))
                                .p(px(11.0))
                                .mt(px(4.0))
                                .rounded(px(10.0))
                                .bg(Colors::fill())
                                .border_1()
                                .border_color(Colors::line())
                                .text_size(px(13.5))
                                .text_color(Colors::text())
                                .placeholder_color(Colors::placeholder_hsla)
                                .placeholder("Write your message…")
                                .value(move || {
                                    s.compose.with(|d| {
                                        d.as_ref().map(|x| x.body.clone()).unwrap_or_default()
                                    })
                                })
                                .on_change(move |v: &str| {
                                    s.compose.update(|d| {
                                        if let Some(x) = d {
                                            x.body = v.to_owned();
                                        }
                                    });
                                })
                                .test_id("compose-body"),
                        )
                        .when_some(error, |v, err| {
                            v.child(
                                view()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .bg(Colors::danger_fill())
                                    .child(
                                        text(err)
                                            .text_size(px(12.0))
                                            .text_color(Colors::danger()),
                                    ),
                            )
                        }),
                )
                // Footer actions
                .child(
                    view()
                        .h(px(52.0))
                        .px(px(16.0))
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .border_t_1()
                        .border_color(Colors::line())
                        .child(pill_button(None, "Discard", false, move || {
                            s.compose.set(None);
                        }))
                        .child(pill_button(
                            Some(icons::SEND),
                            if sending { "Sending…" } else { "Send" },
                            true,
                            store::send_compose,
                        )),
                ),
        )
}

fn field_row(label: &'static str, field: impl IntoElement) -> View {
    view()
        .h(px(34.0))
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .border_b_1()
        .border_color(Colors::line())
        .child(
            text(label)
                .w(px(56.0))
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(Colors::muted()),
        )
        .child(field)
}
