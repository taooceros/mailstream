//! Virtualized conversation list island modeled 1:1 on `GPUI/src/ui/list.rs` and `toolbar.rs`:
//! full-height warm tray island with floating `[Refresh | Compose]` capsule, embedded search bar,
//! high-density two-line rows with hairline separators, lifted hover/selected states, floating
//! hover action capsule, and a layered Smart Bundle overlay keeping the inbox list mounted beneath.

use nsh_base::input;
use nsh_core::prelude::*;

use crate::design::{
    Colors, avatar_circle, card_shadow, icon, icon_button, icons, island_shadow, tag_chip,
};
use crate::engine::{self, Category, Conversation};
use crate::store::{self, MailListRow};
use crate::ui::sidebar::account_dot_color;
use crate::swipe;

fn bundle_icon(category: Category) -> &'static str {
    match category {
        Category::Notification => icons::NOTIFICATIONS,
        Category::Newsletter => icons::NEWSPAPER,
        Category::Invitation => icons::CALENDAR,
        Category::People => icons::PERSON,
    }
}

fn bundle_accent(category: Category) -> AdaptiveColor {
    match category {
        Category::Notification => Colors::accent(),
        Category::Newsletter => Colors::star(),
        Category::Invitation => Colors::waiting(),
        Category::People => Colors::glyph(),
    }
}

/// Main mail list island (full window height, with Smart Bundle overlay layer above it).
pub fn mail_list_island() -> impl IntoElement {
    let s = store::store();
    let rows = computed(store::build_mail_rows);

    view()
        .flex_1()
        .min_w(px(340.0))
        .rounded(px(14.0))
        .bg(Colors::tray())
        .border_1()
        .border_color(Colors::card_border())
        .shadow(island_shadow())
        .overflow_hidden()
        .relative()
        .child(
            // Underlying list column (stays mounted while a Smart Bundle layer sits above it;
            // swipe right exits active Search back to the main list).
            swipe::swipe_back_page(
                "search-swipe",
                move || s.search_active.get() && s.open_bundle.get().is_none(),
                || 420.0,
                false,
                store::clear_search,
                view()
                    .flex_1()
                    .child(list_header())
                    .child(search_bar())
                    .child(
                    view().flex_1().child(dynamic(move || {
                        let loading = s.loading_list.get();
                        let err = s.list_error.get();
                        let empty = rows.with(|r| r.is_empty());

                        if let Some(msg) = err
                            && empty
                        {
                            return empty_state("Could not load mail", msg).into_element();
                        }
                        if loading && empty {
                            return empty_state("Loading…", "Reading from local Turso cache")
                                .into_element();
                        }
                        if empty {
                            let title = if s.search_active.get() {
                                "No matches"
                            } else {
                                "No conversations"
                            };
                            let detail = if s.search_active.get() {
                                "Try a different keyword or sender."
                            } else {
                                "All caught up in this mailbox."
                            };
                            return empty_state(title, detail).into_element();
                        }

                        virtual_list(
                            move || rows.with(|r| r.len()),
                            move |at| mail_row_cell(rows, at),
                        )
                        .keys(move || rows.with(|r| r.iter().map(MailListRow::key).collect::<Vec<_>>()))
                        .estimated_item_size(px(62.0))
                        .content_padding_x(px(6.0))
                        .content_padding_y(px(4.0))
                        .flex_1()
                        .test_id("mail-list")
                        .into_element()
                    })),
                    ),
            ),
        )
        // Layered Smart Bundle sheet floating above the inbox list.
        .child(dynamic(move || s.open_bundle.get().map(bundle_layer)))
}

/// GPUI-style island title row: draggable top band, mailbox title + unread count, and a floating
/// capsule holding Refresh and Compose.
fn list_header() -> View {
    let s = store::store();

    view()
        .h(px(50.0))
        .px(px(14.0))
        .flex_row()
        .items_center()
        .justify_between()
        .window_drag(true)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .window_drag(false)
                .child(dynamic(move || {
                    if s.search_active.get() {
                        Some(icon_button(
                            icons::CHEVRON_LEFT,
                            18.0,
                            Colors::glyph(),
                            "Back",
                            store::clear_search,
                        ))
                    } else if window().width.0 > 0.0 && window().width.0 < swipe::COMPACT_WIDTH {
                        Some(icon_button(
                            icons::SIDEBAR,
                            17.0,
                            Colors::glyph(),
                            "Show Sidebar",
                            swipe::toggle_compact_drawer,
                        ))
                    } else {
                        None
                    }
                }))
                .child(
                    view()
                        .gap(px(1.0))
                        .child(
                            text(move || {
                                if s.search_active.get() {
                                    "Search".to_owned()
                                } else {
                                    s.mailbox.get().title()
                                }
                            })
                            .text_size(px(15.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(Colors::text())
                            .number_of_lines(1),
                        )
                        .child(
                            text(move || {
                                if s.search_active.get() {
                                    format!("“{}”", s.search_query.get())
                                } else {
                                    let unread = s.conversations.with(|c| {
                                        c.iter().filter(|conv| conv.unread).count()
                                    });
                                    let total = s.conversations.with(|c| c.len());
                                    if unread > 0 {
                                        format!("{unread} unread · {total} threads")
                                    } else {
                                        format!("{total} threads")
                                    }
                                }
                            })
                            .text_size(px(11.0))
                            .text_color(Colors::muted())
                            .number_of_lines(1),
                        ),
                ),
        )
        // Floating toolbar capsule (`GPUI/src/ui/toolbar.rs`: Refresh + Compose)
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
                .window_drag(false)
                .child(icon_button(
                    icons::REFRESH,
                    16.0,
                    Colors::glyph(),
                    "Get New Mail",
                    store::refresh_all,
                ))
                .child(
                    view()
                        .w(px(30.0))
                        .h(px(30.0))
                        .rounded(px(8.0))
                        .items_center()
                        .justify_center()
                        .cursor(Cursor::Pointer)
                        .test_id("compose-button")
                        .label("New Message")
                        .role(AccessibilityRole::Button)
                        .hover(|st| st.bg(Colors::hover()))
                        .active(|st| st.bg(Colors::pressed()))
                        .on_press(store::open_compose_new)
                        .child(icon(icons::COMPOSE, 16.0, Colors::glyph())),
                ),
        )
}

fn search_bar() -> View {
    let s = store::store();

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
                        .flex_1()
                        .h(px(28.0))
                        .text_size(px(12.5))
                        .text_color(Colors::text())
                        .placeholder_color(Colors::placeholder_hsla)
                        .placeholder("Search mail…")
                        .return_key_type(ReturnKeyType::Search)
                        .value(move || s.search_query.get())
                        .on_change(move |v: &str| store::run_search(v.to_owned()))
                        .on_submit(move |v: &str| store::run_search(v.to_owned()))
                        .test_id("search-input"),
                )
                .child(dynamic(move || {
                    (!s.search_query.get().is_empty()).then(|| {
                        icon_button(
                            icons::CLOSE,
                            14.0,
                            Colors::muted(),
                            "Clear search",
                            store::clear_search,
                        )
                    })
                })),
        )
}

fn mail_row_cell(rows: Memo<Vec<MailListRow>>, at: Position) -> impl IntoElement {
    view().child(dynamic(move || {
        let idx = at.index();
        let (row, has_rule) = rows.with(|list| {
            let cur = list.get(idx).cloned();
            let next_is_conv = matches!(
                list.get(idx + 1),
                Some(MailListRow::Conversation(_) | MailListRow::Bundle { .. })
            );
            (cur, next_is_conv)
        });
        match row {
            Some(MailListRow::SectionHeader {
                title,
                count,
                waiting,
                ..
            }) => section_header_row(title, count, waiting).into_element(),
            Some(MailListRow::Bundle {
                category,
                count,
                unread,
                senders,
                latest_when,
            }) => bundle_row(category, count, unread, senders, latest_when, has_rule)
                .into_element(),
            Some(MailListRow::Conversation(conv)) => {
                let s = store::store();
                let id = conv.id.clone();
                let unread = conv.unread;
                let starred = conv.starred;
                let can_archive = conv.can_archive();
                swipe::swipeable_row(
                    id,
                    unread,
                    starred,
                    can_archive,
                    move || !s.search_active.get() && s.open_bundle.get().is_none(),
                    conversation_row(conv, has_rule),
                )
                .into_element()
            }
            None => view().into_element(),
        }
    }))
}

fn section_header_row(title: String, count: usize, waiting: bool) -> View {
    view()
        .h(px(28.0))
        .px(px(10.0))
        .pt(px(6.0))
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .when(waiting, |v| {
            v.child(icon(icons::SCHEDULE, 13.5, Colors::waiting()))
        })
        .child(
            text(title)
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if waiting {
                    Colors::waiting()
                } else {
                    Colors::muted()
                }),
        )
        .child(
            text(format!("{count}"))
                .text_size(px(11.0))
                .text_color(Colors::faint()),
        )
}

fn bundle_row(
    category: Category,
    count: usize,
    unread: usize,
    senders: String,
    latest_when: String,
    rule: bool,
) -> View {
    let accent = bundle_accent(category);
    let label = engine::category_label(category);

    view()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(10.0))
        .relative()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .cursor(Cursor::Pointer)
        .test_id(&format!("bundle-{}", label.to_lowercase()))
        .hover(|st| st.bg(Colors::half_lifted()))
        .active(|st| st.bg(Colors::pressed()))
        .on_press(move || store::open_bundle(category))
        .child(
            view()
                .w(px(34.0))
                .h(px(34.0))
                .rounded_full()
                .bg(Colors::chip())
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .child(icon(bundle_icon(category), 17.0, accent)),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(1.5))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    text(label)
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(Colors::text()),
                                )
                                .when(unread > 0, |v| {
                                    v.child(tag_chip(
                                        format!("{unread} new"),
                                        Colors::accent_soft(),
                                        Colors::accent(),
                                    ))
                                })
                                .when(unread == 0, |v| {
                                    v.child(
                                        text(format!("{count}"))
                                            .text_size(px(11.5))
                                            .text_color(Colors::muted()),
                                    )
                                }),
                        )
                        .child(
                            text(latest_when)
                                .text_size(px(11.0))
                                .text_color(Colors::muted()),
                        ),
                )
                .child(
                    text(senders)
                        .text_size(px(12.0))
                        .text_color(Colors::muted())
                        .number_of_lines(1),
                ),
        )
        .child(icon(icons::CHEVRON_RIGHT, 16.0, Colors::faint()))
        .when(rule, |v| {
            v.child(
                view()
                    .absolute()
                    .left(px(54.0))
                    .right(px(10.0))
                    .bottom(px(0.0))
                    .h(px(1.0))
                    .bg(Colors::line()),
            )
        })
}

/// Two-line high-density Mailstream row matching `GPUI/src/ui/list.rs::render_row`:
/// rests flat on the tray with an indented hairline, half-lifts on hover with a floating action
/// capsule over its trailing edge, and lifts as a rimmed card when selected.
pub fn conversation_row(conv: Conversation, rule: bool) -> View {
    let s = store::store();
    let id = conv.id.clone();
    let id_sel = id.clone();
    let id_sel_border = id.clone();
    let id_hover = id.clone();
    let id_hover_border = id.clone();
    let id_enter = id.clone();
    let id_leave = id.clone();
    let id_open = id.clone();
    let id_star = id.clone();
    let id_arch = id.clone();
    let id_trash = id.clone();
    let id_read = id.clone();
    let id_rule = id.clone();
    let id_rule_hover = id.clone();

    let sender = engine::conversation_sender(&conv);
    let subject = if !conv.title.is_empty() {
        conv.title.clone()
    } else if !conv.subject.is_empty() {
        conv.subject.clone()
    } else {
        "(no subject)".to_owned()
    };
    let snippet = conv.snippet.clone().unwrap_or_default();
    let initials = if conv.avatar.initial.is_empty() {
        sender.chars().next().unwrap_or('?').to_uppercase().to_string()
    } else {
        conv.avatar.initial.clone()
    };
    let slot = conv.avatar.slot;
    let unread = conv.unread;
    let starred = conv.starred;
    let waiting = conv.waiting;
    let msg_count = conv.message_count;
    let has_attachment = conv.has_attachment;
    let can_archive = conv.can_archive();
    let when = conv.when.clone();
    let first_topic = conv.labels.first().cloned();
    let account_idx = s.accounts.with_untracked(|accs| {
        if accs.len() > 1 {
            accs.iter().position(|a| a.id == conv.account)
        } else {
            None
        }
    });

    view()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(10.0))
        .border_1()
        .relative()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .cursor(Cursor::Pointer)
        .test_id(&format!("conv-{}", conv.id))
        .bg(move || {
            if s.selected_id.get().as_deref() == Some(id_sel.as_str()) {
                Colors::selected_card()
            } else if s.hovered_id.get().as_deref() == Some(id_hover.as_str()) {
                Colors::half_lifted()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .border_color(move || {
            if s.selected_id.get().as_deref() == Some(id_sel_border.as_str()) {
                Colors::selected_rim()
            } else if s.hovered_id.get().as_deref() == Some(id_hover_border.as_str()) {
                Colors::card_border()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .on_mouse_enter(move |_: &MouseEvent| {
            s.hovered_id.set(Some(id_enter.clone()));
        })
        .on_mouse_leave(move |_: &MouseEvent| {
            if s.hovered_id.get_untracked().as_deref() == Some(id_leave.as_str()) {
                s.hovered_id.set(None);
            }
        })
        .on_press(move || store::select_conversation(id_open.clone()))
        // Unread dot + circular avatar (`GPUI`: 34pt avatar with small leading blue dot)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .child(
                    view()
                        .w(px(6.0))
                        .h(px(6.0))
                        .rounded_full()
                        .bg(if unread {
                            Colors::accent()
                        } else {
                            AdaptiveColor::TRANSPARENT
                        }),
                )
                .child(avatar_circle(initials, slot, 34.0)),
        )
        // Two-line body
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.0))
                // Line 1: Senders, thread count, waiting indicator, attachment/account dot, date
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
                                    text(sender)
                                        .text_size(px(13.0))
                                        .font_weight(if unread {
                                            FontWeight::BOLD
                                        } else {
                                            FontWeight::SEMIBOLD
                                        })
                                        .text_color(Colors::text())
                                        .number_of_lines(1),
                                )
                                .when(msg_count > 1, |v| {
                                    v.child(
                                        text(format!("{msg_count}"))
                                            .text_size(px(11.0))
                                            .text_color(Colors::muted()),
                                    )
                                })
                                .when(waiting, |v| {
                                    v.child(icon(icons::REPLY, 13.0, Colors::waiting()))
                                }),
                        )
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .when(has_attachment, |v| {
                                    v.child(icon(icons::ATTACH, 13.0, Colors::muted()))
                                })
                                .when_some(account_idx, |v, idx| {
                                    v.child(
                                        view()
                                            .w(px(6.0))
                                            .h(px(6.0))
                                            .rounded_full()
                                            .bg(account_dot_color(idx)),
                                    )
                                })
                                .child(
                                    text(when)
                                        .text_size(px(11.0))
                                        .font_weight(if unread {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if unread {
                                            Colors::accent()
                                        } else {
                                            Colors::muted()
                                        }),
                                ),
                        ),
                )
                // Line 2: Subject — Snippet + topic tag + star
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
                                .overflow_hidden()
                                .when(!conv.tag.is_empty(), |v| {
                                    v.child(
                                        text(conv.tag.clone())
                                            .flex_shrink_0()
                                            .mr(px(4.0))
                                            .text_size(px(12.0))
                                            .text_color(Colors::muted())
                                            .number_of_lines(1),
                                    )
                                })
                                .child(
                                    text(subject)
                                        .flex_shrink_0()
                                        .max_w(relative(0.75))
                                        .text_size(px(12.0))
                                        .font_weight(if unread {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(Colors::text())
                                        .number_of_lines(1),
                                )
                                .when(!snippet.is_empty(), |v| {
                                    v.child(
                                        text(format!("  —  {snippet}"))
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .text_size(px(12.0))
                                            .text_color(Colors::muted())
                                            .number_of_lines(1),
                                    )
                                }),
                        )
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .when_some(first_topic, |v, topic| {
                                    v.child(tag_chip(topic, Colors::chip(), Colors::muted()))
                                })
                                .when(starred, |v| {
                                    v.child(icon(icons::STAR_FILL, 13.0, Colors::star()))
                                }),
                        ),
                ),
        )
        // Floating hover action capsule over the trailing edge (ONLY on the hovered row)
        .child(dynamic({
            let id_check = id.clone();
            move || {
                let is_hovered = s.hovered_id.get().as_deref() == Some(id_check.as_str());
                if !is_hovered {
                    return None;
                }
                let id_arch = id_arch.clone();
                let id_trash = id_trash.clone();
                let id_read = id_read.clone();
                let id_star = id_star.clone();
                Some(
                    view()
                        .absolute()
                        .right(px(8.0))
                        .top(px(13.0))
                        .h(px(30.0))
                        .px(px(4.0))
                        .rounded_full()
                        .bg(Colors::capsule())
                        .border_1()
                        .border_color(Colors::card_border())
                        .shadow(card_shadow())
                        .flex_row()
                        .items_center()
                        .gap(px(2.0))
                        .when(can_archive, |v| {
                            v.child(mini_action(icons::ARCHIVE, Colors::glyph(), "Archive", move || {
                                store::archive(id_arch.clone())
                            }))
                        })
                        .child(mini_action(
                            if unread { icons::MARK_READ } else { icons::MARK_UNREAD },
                            Colors::glyph(),
                            "Toggle read",
                            move || store::toggle_read(id_read.clone()),
                        ))
                        .child(mini_action(icons::DELETE, Colors::danger(), "Trash", move || {
                            store::trash(id_trash.clone())
                        }))
                        .child(mini_action(
                            if starred { icons::STAR_FILL } else { icons::STAR },
                            if starred { Colors::star() } else { Colors::glyph() },
                            "Star",
                            move || store::toggle_star(id_star.clone()),
                        )),
                )
            }
        }))
        // Indented hairline rule (hidden when row is selected or hovered)
        .when(rule, |v| {
            v.child(dynamic(move || {
                let lifted = s.selected_id.get().as_deref() == Some(id_rule.as_str())
                    || s.hovered_id.get().as_deref() == Some(id_rule_hover.as_str());
                (!lifted).then(|| {
                    view()
                        .absolute()
                        .left(px(60.0))
                        .right(px(10.0))
                        .bottom(px(0.0))
                        .h(px(1.0))
                        .bg(Colors::line())
                })
            }))
        })
}

fn mini_action(
    raw_svg: &str,
    tint: AdaptiveColor,
    label: &'static str,
    on_press: impl Fn() + 'static,
) -> View {
    view()
        .w(px(24.0))
        .h(px(24.0))
        .rounded_full()
        .items_center()
        .justify_center()
        .cursor(Cursor::Pointer)
        .label(label)
        .hover(|st| st.bg(Colors::hover()))
        .on_press(on_press)
        .child(icon(raw_svg, 14.5, tint))
}

/// Layered Smart Bundle view floating directly above the inbox list while preserving the list beneath.
fn bundle_layer(category: Category) -> View {
    let items = computed(move || store::bundle_conversations(category));
    let label = engine::category_label(category);
    let accent = bundle_accent(category);

    swipe::swipe_back_page(
        "bundle-swipe",
        || true,
        || 420.0,
        true,
        store::close_bundle,
        view()
            .flex_1()
            .bg(Colors::tray())
        .child(
            view()
                .h(px(50.0))
                .px(px(12.0))
                .flex_row()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(Colors::line())
                .bg(Colors::background())
                .window_drag(true)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .window_drag(false)
                        .child(
                            view()
                                .h(px(28.0))
                                .px(px(8.0))
                                .rounded(px(8.0))
                                .flex_row()
                                .items_center()
                                .gap(px(3.0))
                                .cursor(Cursor::Pointer)
                                .test_id("bundle-back")
                                .hover(|st| st.bg(Colors::hover()))
                                .on_press(store::close_bundle)
                                .child(icon(icons::CHEVRON_LEFT, 16.0, Colors::glyph()))
                                .child(
                                    text("Inbox")
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(Colors::glyph()),
                                ),
                        )
                        .child(icon(bundle_icon(category), 16.0, accent))
                        .child(
                            text(label)
                                .text_size(px(15.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(Colors::text()),
                        ),
                )
                .child(
                    text(move || format!("{} conversations", items.with(|i| i.len())))
                        .text_size(px(11.5))
                        .text_color(Colors::muted()),
                ),
        )
        .child(
            virtual_list(
                move || items.with(|list| list.len()),
                move |at| {
                    view().child(dynamic(move || {
                        let (item, has_rule) = items.with(|list| {
                            (list.get(at.index()).cloned(), at.index() + 1 < list.len())
                        });
                        item.map(|c| conversation_row(c, has_rule))
                    }))
                },
            )
            .keys(move || items.with(|list| list.iter().map(|c| c.id.clone()).collect::<Vec<_>>()))
            .estimated_item_size(px(62.0))
            .content_padding_x(px(6.0))
            .content_padding_y(px(6.0))
            .flex_1()
            .test_id("bundle-list"),
        ),
    )
    .absolute()
    .inset_0()
}

fn empty_state(title: &'static str, detail: impl Into<SharedString>) -> View {
    let detail: SharedString = detail.into();
    view()
        .flex_1()
        .items_center()
        .justify_center()
        .p(px(28.0))
        .gap(px(6.0))
        .child(icon(icons::MAIL, 32.0, Colors::faint()))
        .child(
            text(title)
                .text_size(px(14.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(Colors::text()),
        )
        .child(
            text(detail)
                .text_size(px(12.5))
                .text_color(Colors::muted()),
        )
}
