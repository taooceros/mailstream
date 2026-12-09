//! New Chat form aligned with `GPUI/src/chat.rs::render_form`:
//! supports searching by name or email across Chat partners (`chat_people`) and contacts
//! (`search_contacts`), selecting one person (DM) or multiple people (group chat), and switching
//! Chat accounts when multiple accounts are connected.

use std::collections::HashSet;
use std::time::Duration;

use nsh_base::input;
use nsh_core::prelude::*;

use mailstream_nsh_core::design::{Colors, icon_button, icons, island_shadow, pill_button};
use mailstream_nsh_core::engine;
use mailstream_nsh_core::store;
use mailstream_nsh_core::swipe::COMPACT_WIDTH;
use crate::avatar::chat_avatar;
use crate::state::{NewChatPerson, chat_state, open_space};

const SEARCH_DELAY: Duration = Duration::from_millis(120);
const MAX_SUGGESTIONS: u32 = 8;

/// Opens the New Chat island, picking the default start-capable account and fetching its partners.
pub fn open_new_chat_form() {
    let s = store::store();
    let cs = chat_state();

    let default_acc = s.chat_spaces.with_untracked(|opt| {
        let sp = opt.as_ref()?;
        sp.accounts
            .iter()
            .find(|a| a.can_start)
            .or_else(|| sp.accounts.first())
            .map(|a| a.id.clone())
    });

    batch(|| {
        s.new_chat_open.set(true);
        s.new_chat_query.set(String::new());
        cs.new_chat_account.set(default_acc.clone());
        cs.new_chat_selected.set(Vec::new());
        cs.new_chat_contacts.set(Vec::new());
        cs.new_chat_starting.set(false);
        cs.new_chat_error.set(None);
        cs.open_thread_id.set(None);
    });

    if let Some(account) = default_acc {
        load_partners(account);
    }
}

pub fn close_new_chat_form() {
    let s = store::store();
    let cs = chat_state();
    batch(|| {
        s.new_chat_open.set(false);
        s.new_chat_query.set(String::new());
        cs.new_chat_selected.set(Vec::new());
        cs.new_chat_contacts.set(Vec::new());
        cs.new_chat_error.set(None);
    });
}

fn load_partners(account: String) {
    store::spawn_app(async move {
        if let Ok(people) = engine::engine().chat_people(account.clone()).await
            && chat_state().new_chat_account.get_untracked().as_deref() == Some(account.as_str())
        {
            store::store().chat_people.set(people.people);
        }
    });
}

fn on_query_changed(raw: String) {
    let s = store::store();
    let cs = chat_state();
    let next_gen = cs.new_chat_gen.get_untracked().wrapping_add(1);
    batch(|| {
        s.new_chat_query.set(raw.clone());
        cs.new_chat_gen.set(next_gen);
        cs.new_chat_error.set(None);
        cs.new_chat_contacts.set(Vec::new());
    });

    let trimmed = raw.trim().to_owned();
    if trimmed.is_empty() {
        return;
    }

    store::spawn_app(async move {
        timer(SEARCH_DELAY).await;
        if chat_state().new_chat_gen.get_untracked() != next_gen {
            return;
        }
        if let Ok(found) = engine::engine()
            .search_contacts(trimmed, MAX_SUGGESTIONS)
            .await
            && chat_state().new_chat_gen.get_untracked() == next_gen
        {
            let people = found
                .into_iter()
                .map(NewChatPerson::from_person)
                .collect();
            chat_state().new_chat_contacts.set(people);
        }
    });
}

fn build_suggestions() -> Vec<NewChatPerson> {
    let s = store::store();
    let cs = chat_state();
    let query = s.new_chat_query.get().trim().to_lowercase();
    let selected = cs.new_chat_selected.get();
    let partners: Vec<NewChatPerson> = s
        .chat_people
        .get()
        .iter()
        .filter_map(NewChatPerson::from_chat_user)
        .collect();
    let contacts = cs.new_chat_contacts.get();

    let mut seen: HashSet<String> = selected
        .iter()
        .map(|p| p.email.to_ascii_lowercase())
        .collect();

    let matched_partners = partners.into_iter().filter(|p| {
        query.is_empty()
            || p.email.to_ascii_lowercase().contains(&query)
            || p.name
                .as_deref()
                .is_some_and(|n| n.to_ascii_lowercase().contains(&query))
    });
    let matched_contacts = contacts.into_iter().filter(|_| !query.is_empty());

    let mut list: Vec<NewChatPerson> = matched_partners
        .chain(matched_contacts)
        .filter(|p| seen.insert(p.email.to_ascii_lowercase()))
        .collect();

    if !query.is_empty()
        && let Some(exact) = list
            .iter()
            .position(|p| p.email.eq_ignore_ascii_case(&query))
    {
        let item = list.remove(exact);
        list.insert(0, item);
    }

    list.truncate(MAX_SUGGESTIONS as usize);
    list
}

fn add_selected_person(person: NewChatPerson) {
    let s = store::store();
    let cs = chat_state();
    batch(|| {
        cs.new_chat_selected.update(|list| {
            if !list
                .iter()
                .any(|p| p.email.eq_ignore_ascii_case(&person.email))
            {
                list.push(person);
            }
        });
        let next_gen = cs.new_chat_gen.get_untracked().wrapping_add(1);
        cs.new_chat_gen.set(next_gen);
        cs.new_chat_contacts.set(Vec::new());
        cs.new_chat_error.set(None);
        s.new_chat_query.set(String::new());
    });
}

fn start_conversation() {
    let s = store::store();
    let cs = chat_state();

    if cs.new_chat_starting.get_untracked() {
        return;
    }

    let mut people = cs.new_chat_selected.get_untracked();
    let typed = s.new_chat_query.get_untracked().trim().to_owned();
    if people.is_empty() && typed.contains('@') && !typed.contains(char::is_whitespace) {
        people.push(NewChatPerson {
            name: None,
            email: typed,
            avatar_url: None,
        });
    }
    if people.is_empty() {
        cs.new_chat_error
            .set(Some("Add at least one person or email address.".to_owned()));
        return;
    }

    let account = cs.new_chat_account.get_untracked().or_else(|| {
        s.chat_spaces.with_untracked(|opt| {
            opt.as_ref()
                .and_then(|sp| sp.accounts.first())
                .map(|a| a.id.clone())
        })
    });
    let Some(account) = account else {
        cs.new_chat_error
            .set(Some("No Chat account connected.".to_owned()));
        return;
    };

    batch(|| {
        cs.new_chat_starting.set(true);
        cs.new_chat_error.set(None);
    });

    let emails: Vec<String> = people.into_iter().map(|p| p.email).collect();
    store::spawn_app(async move {
        let res = engine::engine().chat_start(account, emails).await;
        let cs = chat_state();
        cs.new_chat_starting.set(false);
        match res {
            Ok(started) => {
                store::load_chat_spaces();
                if store::store().new_chat_open.get_untracked() {
                    close_new_chat_form();
                    open_space(started.account, started.space);
                }
            }
            Err(err) => {
                cs.new_chat_error.set(Some(err.to_string()));
            }
        }
    });
}

/// Full-height New Chat island shown beside (wide) or over (compact) the space list.
pub fn new_chat_island() -> View {
    let s = store::store();
    let cs = chat_state();

    view()
        .flex_1()
        .rounded(px(14.0))
        .bg(Colors::background())
        .border_1()
        .border_color(Colors::card_border())
        .shadow(island_shadow())
        .overflow_hidden()
        .test_id("new-chat-panel")
        // Header bar
        .child(
            view()
                .h(px(48.0))
                .px(px(14.0))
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
                        .child(dynamic(move || {
                            let compact =
                                window().width.0 > 0.0 && window().width.0 < COMPACT_WIDTH;
                            icon_button(
                                if compact {
                                    icons::CHEVRON_LEFT
                                } else {
                                    icons::CLOSE
                                },
                                16.0,
                                Colors::glyph(),
                                "Close New Chat",
                                close_new_chat_form,
                            )
                            .test_id("new-chat-close")
                            .into_element()
                        }))
                        .child(
                            text("New Chat")
                                .text_size(px(15.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(Colors::text()),
                        ),
                ),
        )
        // Centered form body
        .child(
            scroll().flex_1().child(
                view().w_full().items_center().px(px(24.0)).py(px(24.0)).child(
                    view()
                        .w_full()
                        .max_w(px(540.0))
                        .gap(px(14.0))
                        .child(
                            text("Start a conversation")
                                .text_size(px(21.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(Colors::text()),
                        )
                        // Account switcher when >1 Google Chat account is connected
                        .child(dynamic(move || {
                            let accounts = s.chat_spaces.with(|opt| {
                                opt.as_ref().map(|sp| sp.accounts.clone()).unwrap_or_default()
                            });
                            if accounts.len() <= 1 {
                                return None;
                            }
                            let selected_acc = cs.new_chat_account.get();
                            let mut row = view()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    text("From")
                                        .text_size(px(12.5))
                                        .text_color(Colors::muted()),
                                );
                            for acc in accounts {
                                let is_sel = selected_acc.as_deref() == Some(acc.id.as_str());
                                let acc_id = acc.id.clone();
                                row = row.child(
                                    view()
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .rounded(px(8.0))
                                        .bg(if is_sel {
                                            Colors::selection()
                                        } else {
                                            Colors::fill()
                                        })
                                        .border_1()
                                        .border_color(if is_sel {
                                            Colors::selected_rim()
                                        } else {
                                            Colors::line()
                                        })
                                        .cursor(Cursor::Pointer)
                                        .on_press(move || {
                                            batch(|| {
                                                chat_state()
                                                    .new_chat_account
                                                    .set(Some(acc_id.clone()));
                                                chat_state().new_chat_error.set(None);
                                                store::store().chat_people.set(Vec::new());
                                            });
                                            load_partners(acc_id.clone());
                                        })
                                        .child(
                                            text(acc.label)
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(Colors::text()),
                                        ),
                                );
                            }
                            Some(row.into_element())
                        }))
                        // Tokenized recipient input field
                        .child(
                            view()
                                .min_h(px(42.0))
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(10.0))
                                .bg(Colors::chip())
                                .border_1()
                                .border_color(Colors::line())
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.0))
                                .child(dynamic(move || {
                                    let selected = cs.new_chat_selected.get();
                                    selected
                                        .into_iter()
                                        .enumerate()
                                        .map(|(idx, person)| {
                                            let email_rm = person.email.clone();
                                            let label = person.label().to_owned();
                                            view()
                                                .pl(px(8.0))
                                                .pr(px(4.0))
                                                .py(px(3.0))
                                                .rounded(px(7.0))
                                                .bg(Colors::selection())
                                                .flex_row()
                                                .items_center()
                                                .gap(px(4.0))
                                                .test_id(&format!("new-chat-chip-{idx}"))
                                                .child(
                                                    text(label)
                                                        .text_size(px(12.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(Colors::text()),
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
                                                        .on_press(move || {
                                                            chat_state().new_chat_selected.update(
                                                                |list| {
                                                                    list.retain(|p| {
                                                                        !p.email.eq_ignore_ascii_case(
                                                                            &email_rm,
                                                                        )
                                                                    });
                                                                },
                                                            );
                                                        })
                                                        .child(
                                                            text("✕")
                                                                .text_size(px(10.5))
                                                                .text_color(Colors::muted()),
                                                        ),
                                                )
                                                .into_element()
                                        })
                                        .collect::<Vec<_>>()
                                }))
                                .child(
                                    input()
                                        .flex_1()
                                        .min_w(px(180.0))
                                        .h(px(28.0))
                                        .bg(transparent_black())
                                        .text_size(px(13.0))
                                        .text_color(Colors::text())
                                        .placeholder_color(Colors::placeholder_hsla)
                                        .placeholder("Name or email address…")
                                        .value(move || s.new_chat_query.get())
                                        .on_change(move |v: &str| on_query_changed(v.to_owned()))
                                        .on_submit(move |v: &str| {
                                            let typed = v.trim().to_owned();
                                            if typed.is_empty() {
                                                start_conversation();
                                            } else if typed.contains('@')
                                                && !typed.contains(char::is_whitespace)
                                            {
                                                add_selected_person(NewChatPerson {
                                                    name: None,
                                                    email: typed,
                                                    avatar_url: None,
                                                });
                                            } else if let Some(first) =
                                                build_suggestions().into_iter().next()
                                            {
                                                add_selected_person(first);
                                            }
                                        })
                                        .test_id("new-chat-input"),
                                ),
                        )
                        // Live people suggestions list
                        .child(dynamic(move || {
                            let suggestions = build_suggestions();
                            if suggestions.is_empty() {
                                return None;
                            }
                            let mut col = view().gap(px(2.0)).test_id("new-chat-suggestions");
                            for (idx, person) in suggestions.into_iter().enumerate() {
                                let chosen = person.clone();
                                let label = person.label().to_owned();
                                let has_name = person.name.is_some();
                                let email = person.email.clone();
                                let av = mailstream::avatar(label.clone(), email.clone());

                                col = col.child(
                                    view()
                                        .h(px(44.0))
                                        .px(px(10.0))
                                        .rounded(px(9.0))
                                        .flex_row()
                                        .items_center()
                                        .gap(px(10.0))
                                        .cursor(Cursor::Pointer)
                                        .when(idx == 0, |v| v.bg(Colors::selection()))
                                        .when(idx != 0, |v| v.hover(|st| st.bg(Colors::hover())))
                                        .test_id(&format!("new-chat-suggestion-{idx}"))
                                        .on_press(move || add_selected_person(chosen.clone()))
                                        .child(chat_avatar(
                                            &email,
                                            person.avatar_url.as_deref(),
                                            &av,
                                            &label,
                                            30.0,
                                        ))
                                        .child(
                                            text(label)
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(Colors::text())
                                                .number_of_lines(1),
                                        )
                                        .when(has_name, |v| {
                                            v.child(
                                                text(email)
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .text_size(px(12.0))
                                                    .text_color(Colors::muted())
                                                    .number_of_lines(1),
                                            )
                                        }),
                                );
                            }
                            Some(col.into_element())
                        }))
                        // Hint / error banner
                        .child(dynamic(move || {
                            let err = cs.new_chat_error.get();
                            let starting = cs.new_chat_starting.get();
                            let count = cs.new_chat_selected.with(|v| v.len());
                            let can_start = cs.new_chat_account.with(|acc| {
                                let Some(acc_id) = acc else { return true };
                                s.chat_spaces.with(|opt| {
                                    opt.as_ref()
                                        .and_then(|sp| {
                                            sp.accounts.iter().find(|a| &a.id == acc_id)
                                        })
                                        .is_none_or(|a| a.can_start)
                                })
                            });

                            if let Some(msg) = err {
                                return view()
                                    .p(px(10.0))
                                    .rounded(px(8.0))
                                    .bg(Colors::danger_fill())
                                    .child(
                                        text(msg)
                                            .text_size(px(12.0))
                                            .text_color(Colors::danger()),
                                    )
                                    .into_element();
                            }

                            let note = if starting {
                                "Starting conversation…".to_owned()
                            } else if count > 1 {
                                format!("Starts a group chat with these {count} people.")
                            } else if !can_start {
                                "This account can only reopen existing direct messages; connect Chat in full in Settings to start new chats.".to_owned()
                            } else {
                                "Opens your direct message with this person, or starts one."
                                    .to_owned()
                            };

                            text(note)
                                .text_size(px(12.0))
                                .text_color(Colors::muted())
                                .into_element()
                        }))
                        // Footer Cancel / Start buttons
                        .child(
                            view()
                                .flex_row()
                                .justify_end()
                                .gap(px(8.0))
                                .child(pill_button(None, "Cancel", false, close_new_chat_form))
                                .child(dynamic(move || {
                                    let starting = cs.new_chat_starting.get();
                                    let has_people =
                                        !cs.new_chat_selected.with(|v| v.is_empty())
                                            || s.new_chat_query.with(|q| q.contains('@'));
                                    pill_button(
                                        None,
                                        if starting { "Starting…" } else { "Start" },
                                        has_people && !starting,
                                        start_conversation,
                                    )
                                    .test_id("new-chat-start")
                                    .into_element()
                                })),
                        ),
                ),
            ),
        )
}
