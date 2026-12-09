//! Google Chat view: space list with New Chat launcher, virtualized message timeline, and
//! live message composer wired to `mailstream::Mailstream`.

use nsh_base::input;
use nsh_core::prelude::*;

use crate::design::{
    Colors, card_shadow, icon, icon_button, icons, island_shadow, pill_button, tag_chip,
};
use crate::engine::{ChatMessage, ChatSpace, ChatSpaceKind};
use crate::store;
use crate::swipe::{self, COMPACT_WIDTH};
use crate::ui::avatars;

fn close_active_chat() {
    let s = store::store();
    batch(|| {
        s.active_chat.set(None);
        s.chat_thread.set(None);
    });
}

pub fn chat_view() -> impl IntoElement {
    let s = store::store();

    view()
        .flex_1()
        .flex_row()
        .gap(px(10.0))
        .relative()
        .child(spaces_island())
        .child(dynamic(move || {
            let compact = window().width.0 > 0.0 && window().width.0 < COMPACT_WIDTH;
            let has_chat = s.active_chat.get().is_some();
            if compact {
                if !has_chat {
                    return None;
                }
                Some(
                    swipe::swipe_back_page(
                        "chat-swipe",
                        || true,
                        || window().width.0.max(360.0),
                        true,
                        close_active_chat,
                        chat_timeline_island(),
                    )
                    .absolute()
                    .inset_0()
                    .into_element(),
                )
            } else {
                Some(
                    swipe::swipe_back_page(
                        "chat-swipe",
                        move || s.active_chat.get().is_some(),
                        || (window().width.0 - 320.0).max(400.0),
                        false,
                        close_active_chat,
                        chat_timeline_island(),
                    )
                    .into_element(),
                )
            }
        }))
}

fn spaces_island() -> View {
    let s = store::store();
    let compact = window().width.0 > 0.0 && window().width.0 < COMPACT_WIDTH;

    view()
        .when(compact, |v| v.flex_1())
        .when(!compact, |v| v.w(px(310.0)).flex_shrink_0())
        .rounded(px(14.0))
        .bg(Colors::tray())
        .border_1()
        .border_color(Colors::card_border())
        .shadow(island_shadow())
        .overflow_hidden()
        .child(
            view()
                .h(px(46.0))
                .px(px(14.0))
                .flex_row()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(Colors::line())
                .bg(Colors::background())
                .child(
                    text("Google Chat")
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Colors::text()),
                )
                .child(pill_button(
                    Some(icons::ADD),
                    "New Chat",
                    true,
                    store::open_new_chat_picker,
                )),
        )
        // New conversation inline picker (always accessible so users can start a chat anytime).
        .child(dynamic(move || {
            s.new_chat_open.get().then(new_chat_panel)
        }))
        .child(
            scroll().flex_1().child(
                view().p(px(8.0)).gap(px(4.0)).child(dynamic(move || {
                    let spaces = s
                        .chat_spaces
                        .with(|cs| cs.as_ref().map(|c| c.spaces.clone()).unwrap_or_default());
                    if spaces.is_empty() {
                        return vec![
                            view()
                                .p(px(24.0))
                                .items_center()
                                .gap(px(6.0))
                                .child(icon(icons::FORUM, 26.0, Colors::faint()))
                                .child(
                                    text("No chat spaces yet")
                                        .text_size(px(13.0))
                                        .text_color(Colors::muted()),
                                )
                                .into_element(),
                        ];
                    }
                    spaces.into_iter().map(|sp| space_row(sp).into_element()).collect()
                })),
            ),
        )
}

fn new_chat_panel() -> View {
    let s = store::store();

    view()
        .p(px(10.0))
        .border_b_1()
        .border_color(Colors::line())
        .bg(Colors::fill())
        .gap(px(8.0))
        .test_id("new-chat-panel")
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text("Start a conversation")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Colors::text()),
                )
                .child(icon_button(
                    icons::CLOSE,
                    14.0,
                    Colors::muted(),
                    "Close new chat",
                    move || s.new_chat_open.set(false),
                )),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    input()
                        .flex_1()
                        .h(px(30.0))
                        .px(px(9.0))
                        .rounded(px(8.0))
                        .bg(Colors::background())
                        .border_1()
                        .border_color(Colors::border())
                        .text_size(px(12.5))
                        .text_color(Colors::text())
                        .placeholder_color(Colors::placeholder_hsla)
                        .placeholder("Email address…")
                        .value(move || s.new_chat_query.get())
                        .on_change(move |v: &str| s.new_chat_query.set(v.to_owned()))
                        .on_submit(move |v: &str| {
                            let target = v.trim().to_owned();
                            if !target.is_empty() {
                                store::start_chat_with(target);
                            }
                        }),
                )
                .child(pill_button(None, "Start", true, move || {
                    let target = s.new_chat_query.get_untracked().trim().to_owned();
                    if !target.is_empty() {
                        store::start_chat_with(target);
                    }
                })),
        )
        .child(dynamic(move || {
            let people = s.chat_people.get();
            (!people.is_empty()).then(|| {
                view().gap(px(3.0)).child(people.into_iter().take(5).map(|person| {
                    let key = person.email.clone().unwrap_or_else(|| person.id.clone());
                    let label = person.name.clone();
                    let initials = if person.avatar.initial.is_empty() {
                        "?".to_owned()
                    } else {
                        person.avatar.initial.clone()
                    };
                    let slot = person.avatar.slot;
                    let email = person
                        .email
                        .as_deref()
                        .unwrap_or(&person.avatar_key)
                        .to_owned();
                    let photo_url = person.avatar_url.clone();
                    view()
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .cursor(Cursor::Pointer)
                        .hover(|st| st.bg(Colors::hover()))
                        .on_press(move || store::start_chat_with(key.clone()))
                        .child(avatars::avatar_with_url(
                            &email,
                            photo_url.as_deref(),
                            &initials,
                            slot,
                            24.0,
                        ))
                        .child(
                            text(label)
                                .text_size(px(12.5))
                                .text_color(Colors::text())
                                .number_of_lines(1),
                        )
                }))
            })
        }))
}

fn space_row(sp: ChatSpace) -> View {
    let s = store::store();
    let acc = sp.account.clone();
    let space_id = sp.space.clone();
    let key_check = (acc.clone(), space_id.clone());
    let key_border = key_check.clone();
    let initials = if sp.avatar.initial.is_empty() {
        sp.title
            .chars()
            .next()
            .unwrap_or('#')
            .to_uppercase()
            .to_string()
    } else {
        sp.avatar.initial.clone()
    };
    let slot = sp.avatar.slot;
    let kind_badge = match sp.kind {
        ChatSpaceKind::Dm => None,
        ChatSpaceKind::Group => Some("Group"),
        ChatSpaceKind::Space => Some("Space"),
        ChatSpaceKind::Bot => Some("Bot"),
    };

    view()
        .px(px(10.0))
        .py(px(9.0))
        .rounded(px(10.0))
        .border_1()
        .shadow(card_shadow())
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .cursor(Cursor::Pointer)
        .bg(move || {
            if s.active_chat.get().as_ref() == Some(&key_check) {
                Colors::selected_card()
            } else {
                Colors::card()
            }
        })
        .border_color(move || {
            if s.active_chat.get().as_ref() == Some(&key_border) {
                Colors::selected_rim()
            } else {
                Colors::card_border()
            }
        })
        .hover(|st| st.bg(Colors::half_lifted()))
        .on_press(move || store::open_chat_space(acc.clone(), space_id.clone()))
        .child(avatars::avatar_with_url(
            &sp.avatar_key,
            sp.avatar_url.as_deref(),
            &initials,
            slot,
            34.0,
        ))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    text(sp.title)
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .text_size(px(13.0))
                                        .font_weight(if sp.unread {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(Colors::text())
                                        .number_of_lines(1),
                                )
                                .when_some(kind_badge, |v, badge| {
                                    v.child(tag_chip(badge, Colors::chip(), Colors::muted()).flex_shrink_0())
                                }),
                        )
                        .child(
                            text(sp.date)
                                .flex_shrink_0()
                                .text_size(px(11.0))
                                .text_color(if sp.unread { Colors::accent() } else { Colors::muted() }),
                        ),
                )
                .child(
                    text(sp.preview)
                        .text_size(px(12.0))
                        .text_color(Colors::muted())
                        .number_of_lines(1),
                ),
        )
}

fn chat_timeline_island() -> View {
    let s = store::store();

    view()
        .flex_1()
        .rounded(px(14.0))
        .bg(Colors::background())
        .border_1()
        .border_color(Colors::card_border())
        .shadow(island_shadow())
        .overflow_hidden()
        .child(
            view()
                .h(px(46.0))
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
                        .gap(px(6.0))
                        .child(dynamic(move || {
                            s.active_chat.get().map(|_| {
                                icon_button(
                                    icons::CHEVRON_LEFT,
                                    17.0,
                                    Colors::glyph(),
                                    "Back to spaces",
                                    close_active_chat,
                                )
                            })
                        }))
                        .child(
                            text(move || {
                                s.chat_thread.with(|t| {
                                    t.as_ref()
                                        .and_then(|th| th.title.clone())
                                        .unwrap_or_else(|| "Select a conversation".to_owned())
                                })
                            })
                            .text_size(px(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(Colors::text()),
                        ),
                )
                .child(
                    text(move || {
                        s.chat_thread.with(|t| {
                            t.as_ref()
                                .map(|th| format!("{} messages", th.messages.len()))
                                .unwrap_or_default()
                        })
                    })
                    .text_size(px(11.5))
                    .text_color(Colors::muted()),
                ),
        )
        .child(
            scroll().flex_1().child(
                view().p(px(16.0)).gap(px(10.0)).child(dynamic(move || {
                    let thread = s.chat_thread.get();
                    match thread {
                        Some(th) => th
                            .messages
                            .into_iter()
                            .map(|m| chat_bubble(m).into_element())
                            .collect(),
                        None => vec![
                            view()
                                .p(px(40.0))
                                .items_center()
                                .justify_center()
                                .child(
                                    text("Pick a space on the left or click New Chat")
                                        .text_size(px(13.5))
                                        .text_color(Colors::muted()),
                                )
                                .into_element(),
                        ],
                    }
                })),
            ),
        )
        // Composer
        .child(
            view()
                .px(px(14.0))
                .py(px(10.0))
                .border_t_1()
                .border_color(Colors::line())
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
                        .placeholder("Message…")
                        .return_key_type(ReturnKeyType::Send)
                        .value(move || s.chat_draft.get())
                        .on_change(move |v: &str| s.chat_draft.set(v.to_owned()))
                        .on_submit(move |_: &str| store::send_chat_message())
                        .test_id("chat-input"),
                )
                .child(pill_button(
                    Some(icons::SEND),
                    "Send",
                    true,
                    store::send_chat_message,
                )),
        )
}

fn chat_bubble(msg: ChatMessage) -> View {
    let initials = if msg.sender.avatar.initial.is_empty() {
        msg.sender
            .name
            .chars()
            .next()
            .unwrap_or('?')
            .to_uppercase()
            .to_string()
    } else {
        msg.sender.avatar.initial.clone()
    };
    let slot = msg.sender.avatar.slot;

    view()
        .flex_row()
        .items_start()
        .gap(px(10.0))
        .when(msg.mine, |v| v.justify_end())
        .when(!msg.mine, |v| {
            let email = msg
                .sender
                .email
                .as_deref()
                .unwrap_or(&msg.sender.avatar_key);
            v.child(avatars::avatar_with_url(
                email,
                msg.sender.avatar_url.as_deref(),
                &initials,
                slot,
                30.0,
            ))
        })
        .child(
            view()
                .max_w(px(520.0))
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(12.0))
                .bg(if msg.mine { Colors::accent() } else { Colors::fill() })
                .when(!msg.mine, |v| {
                    v.border_1().border_color(Colors::line())
                })
                .gap(px(3.0))
                .when(!msg.mine, |v| {
                    v.child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                text(msg.sender.name)
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(Colors::text()),
                            )
                            .child(
                                text(msg.time.clone())
                                    .text_size(px(10.5))
                                    .text_color(Colors::muted()),
                            ),
                    )
                })
                .child(
                    text(msg.text)
                        .text_size(px(13.5))
                        .text_color(if msg.mine {
                            Colors::on_accent()
                        } else {
                            Colors::text()
                        })
                        .selectable(true),
                )
                .when(msg.mine && !msg.time.is_empty(), |v| {
                    v.child(
                        text(msg.time)
                            .text_size(px(10.5))
                            .text_color(Colors::on_accent().opacity(0.75)),
                    )
                }),
        )
}
