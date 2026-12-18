//! Google Chat space list island: header with unread count + Refresh + always-visible New Chat,
//! top search filter, real contact avatars, auto-loading pagination at bottom, and connect CTA.
//! Header, search field and rows follow the mail list island (`mail::list`) so the two lists
//! read as one design: title on the tray, a floating capsule for actions, flat rows that lift
//! on hover and take the selected card + rim when open.

use nsh_base::input;
use nsh_core::prelude::*;

use mailstream_nsh_core::design::{
    Colors, account_color, card_shadow, icon, icon_button, icons, island_shadow, pill_button,
    tag_chip,
};
use mailstream_nsh_core::engine::{self, ChatSpace, ChatSpaceKind};
use mailstream_nsh_core::store;
use mailstream_nsh_core::swipe;
use crate::avatar::chat_avatar;
use crate::new_chat::open_new_chat_form;
use crate::state::{chat_state, load_more_spaces, open_space};

fn filtered_space_keys() -> Vec<(String, String)> {
    let s = store::store();
    let cs = chat_state();
    let q = cs.space_query.with_untracked(|v| v.trim().to_lowercase());
    s.chat_spaces.with_untracked(|opt| {
        let Some(sp) = opt else {
            return Vec::new();
        };
        sp.spaces
            .iter()
            .filter(|item| q.is_empty() || matches_query(item, &q))
            .map(|item| (item.account.clone(), item.space.clone()))
            .collect()
    })
}

/// Moves keyboard focus through the visible Chat space list (`j`/`k`/`↓`/`↑`).
pub fn move_space_focus(delta: isize) {
    let keys = filtered_space_keys();
    if keys.is_empty() {
        return;
    }
    let cs = chat_state();
    let s = store::store();
    let current = cs
        .focused_space
        .get_untracked()
        .filter(|k| keys.contains(k))
        .or_else(|| s.active_chat.get_untracked().filter(|k| keys.contains(k)));
    let next_idx = match current.and_then(|cur| keys.iter().position(|k| k == &cur)) {
        Some(idx) => {
            let max = (keys.len() - 1) as isize;
            (idx as isize + delta).clamp(0, max) as usize
        }
        None => {
            if delta >= 0 {
                0
            } else {
                keys.len() - 1
            }
        }
    };
    cs.focused_space.set(Some(keys[next_idx].clone()));
}

/// Opens the keyboard-focused Chat space (`Enter` / `O`).
pub fn open_focused_space() {
    let keys = filtered_space_keys();
    if keys.is_empty() {
        return;
    }
    let cs = chat_state();
    let target = cs
        .focused_space
        .get_untracked()
        .filter(|k| keys.contains(k))
        .or_else(|| keys.first().cloned());
    if let Some((account, space)) = target {
        cs.focused_space.set(Some((account.clone(), space.clone())));
        open_space(account, space);
    }
}

/// Focuses the Chat space search field (`/` / `mod+f`).
pub fn focus_search() {
    if let Some(r) = chat_state().search_input_ref.get_untracked() {
        r.focus();
    }
}

/// Removes keyboard focus from the Chat space search field.
pub fn blur_search() {
    if let Some(r) = chat_state().search_input_ref.get_untracked() {
        r.blur();
    }
}

pub fn spaces_island() -> View {
    let s = store::store();
    let cs = chat_state();
    let search_handle = element_ref();
    cs.search_input_ref.set(Some(search_handle));

    view()
        .w(move || {
            if mailstream_nsh_core::layout::is_compact() {
                relative(1.0)
            } else {
                px(310.0).into()
            }
        })
        .flex_shrink_0()
        .rounded(mailstream_nsh_core::layout::island_radius)
        .bg(Colors::tray())
        .border(mailstream_nsh_core::layout::island_border)
        .border_color(Colors::card_border())
        .when(!mailstream_nsh_core::layout::is_mobile(), |v| v.shadow(island_shadow()))
        .overflow_hidden()
        .test_id("chat-spaces-island")
        // Header row (title on the tray + floating action capsule, like the mail list header)
        .child(
            view()
                .h(px(50.0))
                .px(px(14.0))
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .flex_1()
                        .min_w(px(0.0))
                        .child(dynamic(move || {
                            mailstream_nsh_core::layout::is_compact().then(|| {
                                icon_button(
                                    icons::MENU,
                                    17.0,
                                    Colors::glyph(),
                                    "Open mailboxes",
                                    swipe::toggle_compact_drawer,
                                )
                                .test_id("chat-compact-menu")
                                .into_element()
                            })
                        }))
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .gap(px(1.0))
                                .child(
                                    text("Google Chat")
                                        .text_size(px(15.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(Colors::text())
                                        .number_of_lines(1),
                                )
                                .child(dynamic(move || {
                                    let query = cs.space_query.get();
                                    let q = query.trim().to_lowercase();
                                    let subtitle = s.chat_spaces.with(|opt| {
                                        let Some(sp) = opt else {
                                            return Some("Loading…".to_owned());
                                        };
                                        if !q.is_empty() {
                                            let matches = sp
                                                .spaces
                                                .iter()
                                                .filter(|item| matches_query(item, &q))
                                                .count();
                                            return Some(if matches == 1 {
                                                "1 conversation".to_owned()
                                            } else {
                                                format!("{matches} conversations")
                                            });
                                        }
                                        let unread =
                                            sp.spaces.iter().filter(|item| item.unread).count();
                                        (unread > 0).then(|| format!("{unread} unread"))
                                    });
                                    subtitle.map(|sub| {
                                        text(sub)
                                            .text_size(px(11.0))
                                            .text_color(Colors::muted())
                                            .number_of_lines(1)
                                            .into_element()
                                    })
                                })),
                        ),
                )
                .child(
                    view()
                        .h(px(34.0))
                        .px(px(4.0))
                        .rounded_full()
                        .bg(Colors::capsule())
                        .border_1()
                        .border_color(Colors::card_border())
                        .shadow(card_shadow())
                        .flex_row()
                        .items_center()
                        .gap(px(2.0))
                        .child(
                            icon_button(
                                icons::REFRESH,
                                16.0,
                                Colors::glyph(),
                                "Refresh chat",
                                store::refresh_chat,
                            )
                            .test_id("chat-refresh-btn"),
                        )
                        .child(
                            view()
                                .h(px(28.0))
                                .pl(px(7.0))
                                .pr(px(10.0))
                                .rounded_full()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .cursor(Cursor::Pointer)
                                .label("New Chat")
                                .role(AccessibilityRole::Button)
                                .test_id("chat-new-btn")
                                .hover(|st| st.bg(Colors::hover()))
                                .active(|st| st.bg(Colors::pressed()))
                                .on_press(open_new_chat_form)
                                .child(icon(icons::ADD, 16.0, Colors::accent()))
                                .child(
                                    text("New Chat")
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(Colors::accent())
                                        .number_of_lines(1),
                                ),
                        ),
                ),
        )
        // Search field (same metrics as the mail list's)
        .child(
            view()
                .px(px(12.0))
                .pb(px(8.0))
                .child(
                    view()
                        .h(px(32.0))
                        .px(px(10.0))
                        .rounded(px(9.0))
                        .bg(Colors::background())
                        .border_1()
                        .border_color(Colors::card_border())
                        .flex_row()
                        .items_center()
                        .gap(px(7.0))
                        .child(icon(icons::SEARCH, 15.0, Colors::muted()))
                        .child(
                            input()
                                .element_ref(&search_handle)
                                .flex_1()
                                .h(px(28.0))
                                .bg(transparent_black())
                                .text_size(px(12.5))
                                .text_color(Colors::text())
                                .placeholder_color(Colors::placeholder_hsla)
                                .placeholder("Search conversations…")
                                .value(move || cs.space_query.get())
                                .on_change(move |v: &str| cs.space_query.set(v.to_owned()))
                                .test_id("chat-search-input"),
                        )
                        .child(dynamic(move || {
                            let has_query = !cs.space_query.with(|q| q.is_empty());
                            has_query.then(|| {
                                view()
                                    .w(px(20.0))
                                    .h(px(20.0))
                                    .rounded(px(5.0))
                                    .items_center()
                                    .justify_center()
                                    .cursor(Cursor::Pointer)
                                    .hover(|st| st.bg(Colors::hover()))
                                    .test_id("chat-search-clear")
                                    .on_press(move || cs.space_query.set(String::new()))
                                    .child(icon(icons::CLOSE, 12.0, Colors::muted()))
                                    .into_element()
                            })
                        })),
                ),
        )
        // Scrollable space list with bottom auto-pagination
        .child(
            scroll()
                .flex_1()
                .test_id("chat-spaces-scroll")
                .on_scroll(move |ev: &ScrollEvent| {
                    let near_bottom = ev.content_size.height.0 > 0.0
                        && ev.offset.y.0 + ev.size.height.0 + 120.0 >= ev.content_size.height.0;
                    if near_bottom {
                        load_more_spaces();
                    }
                })
                .child(
                    view()
                        .px(px(6.0))
                        .pb(px(6.0))
                        .gap(px(2.0))
                        .child(dynamic(move || {
                            let query = cs.space_query.get();
                            let q = query.trim().to_lowercase();
                            let Some(spaces_res) = s.chat_spaces.get() else {
                                return vec![
                            view()
                                .p(px(24.0))
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    text("Loading chats…")
                                        .text_size(px(13.0))
                                        .text_color(Colors::muted()),
                                )
                                .into_element(),
                        ];
                    };

                    if spaces_res.accounts.is_empty() {
                        return vec![no_chat_accounts_notice().into_element()];
                    }

                    let multi_account = spaces_res.accounts.len() > 1;
                    let account_order: Vec<String> = s
                        .accounts
                        .with(|list| list.iter().map(|a| a.id.clone()).collect());

                    let filtered: Vec<ChatSpace> = spaces_res
                        .spaces
                        .into_iter()
                        .filter(|sp| q.is_empty() || matches_query(sp, &q))
                        .collect();

                    if filtered.is_empty() {
                        if !q.is_empty() {
                            return vec![
                                view()
                                    .p(px(24.0))
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(icon(icons::SEARCH, 24.0, Colors::faint()))
                                    .child(
                                        text("No conversations match.")
                                            .text_size(px(13.0))
                                            .text_color(Colors::muted()),
                                    )
                                    .into_element(),
                            ];
                        }
                        return vec![
                            view()
                                .p(px(24.0))
                                .items_center()
                                .gap(px(10.0))
                                .child(icon(icons::FORUM, 26.0, Colors::faint()))
                                .child(
                                    text("No chat spaces yet")
                                        .text_size(px(13.0))
                                        .text_color(Colors::muted()),
                                )
                                .child(pill_button(
                                    Some(icons::ADD),
                                    "New Chat",
                                    false,
                                    open_new_chat_form,
                                ))
                                .into_element(),
                        ];
                    }

                    let items: Vec<AnyElement> = filtered
                        .into_iter()
                        .map(|sp| {
                            let dot = multi_account.then(|| {
                                let idx = account_order
                                    .iter()
                                    .position(|a| a == &sp.account)
                                    .unwrap_or(0);
                                account_color(idx)
                            });
                            space_row(sp, dot).into_element()
                        })
                        .collect();
                    items
                        }))
                        .child(dynamic(move || {
                            let query = cs.space_query.get();
                            let has_more = query.trim().is_empty()
                                && s.chat_spaces.with(|r| r.as_ref().is_some_and(|res| res.more));
                            if !has_more {
                                return None;
                            }
                            let loading_more = cs.loading_more_spaces.get();
                            Some(
                                view()
                                    .py(px(8.0))
                                    .items_center()
                                    .child(
                                        view()
                                            .px(px(12.0))
                                            .py(px(5.0))
                                            .rounded(px(8.0))
                                            .bg(Colors::fill())
                                            .cursor(Cursor::Pointer)
                                            .hover(|st| st.bg(Colors::hover()))
                                            .test_id("chat-load-more-spaces")
                                            .on_press(load_more_spaces)
                                            .child(
                                                text(if loading_more {
                                                    "Loading more conversations…"
                                                } else {
                                                    "Load more conversations"
                                                })
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(Colors::muted()),
                                            ),
                                    )
                                    .into_element(),
                            )
                        })),
                ),
        )
}

fn matches_query(sp: &ChatSpace, query_lower: &str) -> bool {
    sp.title.to_lowercase().contains(query_lower)
        || sp.preview.to_lowercase().contains(query_lower)
}

fn no_chat_accounts_notice() -> View {
    let s = store::store();
    let cs = chat_state();

    let connectable: Vec<(String, String)> = s.accounts.with(|accounts| {
        accounts
            .iter()
            .filter(|a| a.connectable.iter().any(|svc| svc == "chat"))
            .map(|a| (a.id.clone(), a.label.clone()))
            .collect()
    });
    let connecting = cs.connecting_account.get();
    let connect_err = cs.connect_error.get();

    let note = if connectable.is_empty() {
        "No Google Chat accounts. Google Chat needs a Google Workspace account; add one in Settings to use Chat."
    } else {
        "Google Chat is not connected yet. Connect it for a Google account to see conversations."
    };

    let mut box_el = view()
        .p(px(20.0))
        .items_center()
        .gap(px(10.0))
        .child(icon(icons::FORUM, 26.0, Colors::faint()))
        .child(
            text(note)
                .text_center()
                .text_size(px(12.5))
                .text_color(Colors::muted()),
        );

    for (acc_id, label) in connectable {
        let busy = connecting.is_some();
        let is_this = connecting.as_deref() == Some(acc_id.as_str());
        let btn_label = if is_this {
            "Waiting for Browser…".to_owned()
        } else {
            format!("Connect Chat for {label}…")
        };
        let id_click = acc_id.clone();
        box_el = box_el.child(pill_button(None, btn_label, !busy, move || {
            if chat_state().connecting_account.get_untracked().is_some() {
                return;
            }
            let target = id_click.clone();
            batch(|| {
                chat_state().connecting_account.set(Some(target.clone()));
                chat_state().connect_error.set(None);
            });
            store::spawn_app(async move {
                let res = engine::engine()
                    .connect_account(target, "chat".to_owned())
                    .await;
                chat_state().connecting_account.set(None);
                match res {
                    Ok(_) => store::load_chat_spaces(),
                    Err(err) => chat_state()
                        .connect_error
                        .set(Some(format!("Could not connect Chat: {err}"))),
                }
            });
        }));
    }

    if let Some(err) = connect_err {
        box_el = box_el.child(
            text(err)
                .text_center()
                .text_size(px(12.0))
                .text_color(Colors::danger()),
        );
    }

    box_el
}

fn space_row(sp: ChatSpace, account_dot: Option<AdaptiveColor>) -> View {
    let s = store::store();
    let cs = chat_state();
    let acc = sp.account.clone();
    let space_id = sp.space.clone();
    let key_check = (acc.clone(), space_id.clone());
    let key_border = key_check.clone();
    let key_press = key_check.clone();
    let tid = format!("chat-space-{}", sp.space.replace('/', "-"));

    let kind_badge = match sp.kind {
        ChatSpaceKind::Dm => None,
        ChatSpaceKind::Group => Some("Group"),
        ChatSpaceKind::Space => Some("Space"),
        ChatSpaceKind::Bot => Some("App"),
    };

    let avatar_email = if sp.avatar_key.contains('@') {
        sp.avatar_key.as_str()
    } else {
        ""
    };

    view()
        .key(format!("{}|{}", sp.account, sp.space))
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(10.0))
        .border_1()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .cursor(Cursor::Pointer)
        .test_id(&tid)
        .bg(move || {
            if s.active_chat.get().as_ref() == Some(&key_check) {
                Colors::selected_card()
            } else if cs.focused_space.get().as_ref() == Some(&key_check) {
                Colors::hover()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .border_color(move || {
            if s.active_chat.get().as_ref() == Some(&key_border)
                || cs.focused_space.get().as_ref() == Some(&key_border)
            {
                Colors::selected_rim()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .hover(|st| st.bg(Colors::half_lifted()))
        .on_press(move || {
            cs.focused_space.set(Some(key_press.clone()));
            open_space(acc.clone(), space_id.clone());
        })
        // Unread dot gutter + avatar, the same leading column as mail rows
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .child(view().w(px(6.0)).h(px(6.0)).rounded_full().bg(if sp.unread {
                    Colors::accent()
                } else {
                    AdaptiveColor::TRANSPARENT
                }))
                .child(chat_avatar(
                    avatar_email,
                    sp.avatar_url.as_deref(),
                    &sp.avatar,
                    &sp.title,
                    34.0,
                )),
        )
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
                                            FontWeight::BOLD
                                        } else {
                                            FontWeight::SEMIBOLD
                                        })
                                        .text_color(Colors::text())
                                        .number_of_lines(1),
                                )
                                .when_some(kind_badge, |v, badge| {
                                    v.child(
                                        tag_chip(badge, Colors::chip(), Colors::muted())
                                            .flex_shrink_0(),
                                    )
                                }),
                        )
                        .child(
                            view()
                                .flex_shrink_0()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .when_some(account_dot, |v, dot_color| {
                                    v.child(
                                        view()
                                            .w(px(6.0))
                                            .h(px(6.0))
                                            .rounded_full()
                                            .bg(dot_color),
                                    )
                                })
                                .child(
                                    text(sp.date)
                                        .text_size(px(11.0))
                                        .text_color(if sp.unread {
                                            Colors::accent()
                                        } else {
                                            Colors::muted()
                                        }),
                                ),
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
