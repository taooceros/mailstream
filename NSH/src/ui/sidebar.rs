//! Sidebar tree and collapsed navigation rail modeled 1:1 on `GPUI/src/ui/sidebar.rs`:
//! sits directly on the warm window backdrop under the macOS traffic lights, with Unified
//! Mailboxes, Google Chat, Calendar, per-account folders/labels, and Settings.

use nsh_core::{element::desktop::title_bar, prelude::*};

use crate::design::{Colors, icon, icon_button, icons};
use crate::engine::{self, MailboxRole, Provider};
use crate::store::{self, MailboxTarget, Section};

const UNIFIED_ROLES: [MailboxRole; 7] = [
    MailboxRole::Inbox,
    MailboxRole::Starred,
    MailboxRole::Drafts,
    MailboxRole::Sent,
    MailboxRole::Archive,
    MailboxRole::Junk,
    MailboxRole::Trash,
];

fn role_icon(role: MailboxRole) -> &'static str {
    match role {
        MailboxRole::Inbox => icons::INBOX,
        MailboxRole::Starred => icons::STAR,
        MailboxRole::Drafts => icons::DRAFT,
        MailboxRole::Sent => icons::SEND,
        MailboxRole::Archive => icons::ARCHIVE,
        MailboxRole::Junk => icons::REPORT,
        MailboxRole::Trash => icons::DELETE,
        _ => icons::FOLDER,
    }
}

/// Full sidebar (`220pt`), sitting flush on `Colors::window()` beside the rounded islands.
pub fn sidebar() -> View {
    let s = store::store();

    view()
        .w(px(220.0))
        .flex_shrink_0()
        // Top draggable band aligned with macOS traffic lights + sidebar collapse button
        .child(
            view()
                .h(px(46.0))
                .flex_row()
                .items_center()
                .justify_end()
                .window_drag(true)
                .pl(move || title_bar().left + px(8.0))
                .pr(px(8.0))
                .child(
                    view().window_drag(false).child(icon_button(
                        icons::SIDEBAR,
                        17.0,
                        Colors::glyph(),
                        "Hide Sidebar",
                        move || s.sidebar_open.set(false),
                    )),
                ),
        )
        .child(
            scroll().flex_1().child(
                view()
                    .px(px(10.0))
                    .pb(px(12.0))
                    .gap(px(2.0))
                    .child(group_title("Mailboxes"))
                    .child(UNIFIED_ROLES.into_iter().map(unified_row))
                    .child(view().h(px(8.0)))
                    .child(section_row(
                        "Chat",
                        icons::FORUM,
                        Section::Chat,
                        "tab-chat",
                        move || {
                            s.chat_spaces.with(|cs| {
                                cs.as_ref()
                                    .map(|c| c.spaces.iter().filter(|sp| sp.unread).count() as u32)
                                    .unwrap_or(0)
                            })
                        },
                    ))
                    .child(section_row(
                        "Calendar",
                        icons::CALENDAR,
                        Section::Calendar,
                        "tab-calendar",
                        || 0,
                    ))
                    // Per-account folders/labels
                    .child(view().mt(px(10.0)).gap(px(4.0)).child(dynamic(move || {
                        let accounts = s.accounts.get();
                        let boxes_map = s.mailboxes.get();
                        if accounts.is_empty() {
                            return Vec::new();
                        }
                        let mut out: Vec<AnyElement> =
                            vec![group_title("Accounts").into_element()];
                        for (idx, acc) in accounts.into_iter().enumerate() {
                            let title = if acc.label.is_empty() {
                                acc.id.clone()
                            } else {
                                acc.label.clone()
                            };
                            let acc_id = acc.id.clone();
                            let dot_color = account_dot_color(idx);
                            let custom_boxes: Vec<_> = boxes_map
                                .get(&acc.id)
                                .cloned()
                                .unwrap_or_default()
                                .into_iter()
                                .filter(|b| {
                                    matches!(
                                        b.role,
                                        MailboxRole::Inbox
                                            | MailboxRole::Other
                                            | MailboxRole::Important
                                    )
                                })
                                .collect();

                            let mut group = view().mt(px(4.0)).gap(px(1.5)).child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .px(px(10.0))
                                    .py(px(3.0))
                                    .child(
                                        view()
                                            .w(px(7.0))
                                            .h(px(7.0))
                                            .rounded_full()
                                            .bg(dot_color),
                                    )
                                    .child(
                                        text(title)
                                            .flex_1()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(Colors::muted())
                                            .number_of_lines(1),
                                    )
                                    .child(
                                        text(match acc.provider {
                                            Provider::Google => "Gmail",
                                            Provider::Microsoft => "Outlook",
                                        })
                                        .text_size(px(10.5))
                                        .text_color(Colors::faint()),
                                    ),
                            );

                            for b in custom_boxes {
                                let target = MailboxTarget::AccountFolder {
                                    account: acc_id.clone(),
                                    mailbox_id: b.id.clone(),
                                    name: b.name.clone(),
                                    role: b.role,
                                };
                                let unread = b
                                    .unread
                                    .and_then(|n| u32::try_from(n).ok())
                                    .unwrap_or(0);
                                let glyph = if b.role == MailboxRole::Inbox {
                                    icons::INBOX
                                } else if acc.provider == Provider::Google {
                                    icons::LABEL
                                } else {
                                    icons::FOLDER
                                };
                                group = group.child(folder_row(target, b.name, glyph, unread));
                            }
                            out.push(group.into_element());
                        }
                        out
                    })))
                    .child(view().h(px(10.0)))
                    .child(section_row(
                        "Settings",
                        icons::LAYERS,
                        Section::Settings,
                        "tab-settings",
                        || 0,
                    )),
            ),
        )
}

/// Narrow navigation rail (`68pt`) shown when the sidebar is collapsed (matching `GPUI/src/ui/sidebar.rs`).
pub fn rail() -> View {
    let s = store::store();

    view()
        .w(px(68.0))
        .flex_shrink_0()
        .items_center()
        .child(
            view()
                .h(px(46.0))
                .w(relative(1.0))
                .pt(px(28.0))
                .pb(px(4.0))
                .items_center()
                .justify_center()
                .window_drag(true)
                .child(
                    view().window_drag(false).child(icon_button(
                        icons::SIDEBAR,
                        17.0,
                        Colors::glyph(),
                        "Show Sidebar",
                        move || s.sidebar_open.set(true),
                    )),
                ),
        )
        .child(
            scroll().flex_1().w(relative(1.0)).child(
                view()
                    .w(relative(1.0))
                    .px(px(6.0))
                    .py(px(6.0))
                    .gap(px(4.0))
                    .items_center()
                    .child(
                        [
                            MailboxRole::Inbox,
                            MailboxRole::Starred,
                            MailboxRole::Sent,
                            MailboxRole::Archive,
                            MailboxRole::Trash,
                        ]
                        .into_iter()
                        .map(|role| {
                            let target = MailboxTarget::Unified(role);
                            let target_check = target.clone();
                            let target_press = target.clone();
                            rail_item(
                                engine::role_label(role),
                                role_icon(role),
                                move || s.section.get() == Section::Mail && s.mailbox.get() == target_check,
                                move || store::unified_badge(role),
                                move || store::select_mailbox(target_press.clone()),
                            )
                        }),
                    )
                    .child(rail_item(
                        "Chat",
                        icons::FORUM,
                        move || s.section.get() == Section::Chat,
                        move || {
                            s.chat_spaces.with(|cs| {
                                cs.as_ref()
                                    .map(|c| c.spaces.iter().filter(|sp| sp.unread).count() as u32)
                                    .unwrap_or(0)
                            })
                        },
                        move || store::select_section(Section::Chat),
                    ))
                    .child(rail_item(
                        "Calendar",
                        icons::CALENDAR,
                        move || s.section.get() == Section::Calendar,
                        || 0,
                        move || store::select_section(Section::Calendar),
                    ))
                    .child(rail_item(
                        "Settings",
                        icons::LAYERS,
                        move || s.section.get() == Section::Settings,
                        || 0,
                        move || store::select_section(Section::Settings),
                    )),
            ),
        )
}

fn rail_item(
    label: &'static str,
    svg_raw: &'static str,
    selected: impl Fn() -> bool + 'static,
    badge: impl Fn() -> u32 + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> View {
    view()
        .w(px(54.0))
        .py(px(7.0))
        .rounded(px(10.0))
        .items_center()
        .justify_center()
        .gap(px(3.0))
        .cursor(Cursor::Pointer)
        .relative()
        .bg(move || {
            if selected() {
                Colors::selection()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .hover(|st| st.bg(Colors::hover()))
        .active(|st| st.bg(Colors::pressed()))
        .on_press(on_press)
        .child(icon(svg_raw, 18.0, Colors::glyph()))
        .child(
            text(label)
                .text_size(px(10.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(Colors::muted())
                .number_of_lines(1),
        )
        .child(dynamic(move || {
            let count = badge();
            (count > 0).then(|| {
                view()
                    .absolute()
                    .top(px(3.0))
                    .right(px(5.0))
                    .px(px(4.5))
                    .py(px(0.5))
                    .rounded_full()
                    .bg(Colors::accent())
                    .child(
                        text(count.to_string())
                            .text_size(px(9.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(Colors::on_accent()),
                    )
            })
        }))
}

pub fn account_dot_color(index: usize) -> AdaptiveColor {
    match index % 4 {
        0 => Colors::accent(),
        1 => Colors::waiting(),
        2 => Colors::success(),
        _ => Colors::star(),
    }
}

fn group_title(label: &'static str) -> View {
    view().px(px(10.0)).pt(px(6.0)).pb(px(3.0)).child(
        text(label)
            .text_size(px(11.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(Colors::muted()),
    )
}

fn unified_row(role: MailboxRole) -> View {
    let s = store::store();
    let target = MailboxTarget::Unified(role);
    let target_check = target.clone();
    let target_press = target.clone();
    let label = engine::role_label(role);

    view()
        .h(px(30.0))
        .px(px(10.0))
        .rounded(px(8.0))
        .flex_row()
        .items_center()
        .gap(px(9.0))
        .cursor(Cursor::Pointer)
        .test_id(&format!("mailbox-{}", label.to_lowercase()))
        .role(AccessibilityRole::Button)
        .bg(move || {
            if s.section.get() == Section::Mail && s.mailbox.get() == target_check {
                Colors::selection()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .hover(|st| st.bg(Colors::hover()))
        .active(|st| st.bg(Colors::pressed()))
        .on_press(move || store::select_mailbox(target_press.clone()))
        .child(icon(role_icon(role), 16.0, Colors::glyph()))
        .child(
            text(label)
                .flex_1()
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(Colors::text())
                .number_of_lines(1),
        )
        .child(dynamic(move || {
            let count = store::unified_badge(role);
            (count > 0).then(|| badge_pill(count))
        }))
}

fn section_row(
    label: &'static str,
    svg_raw: &'static str,
    target: Section,
    tid: &'static str,
    badge: impl Fn() -> u32 + Copy + 'static,
) -> View {
    let s = store::store();
    view()
        .h(px(30.0))
        .px(px(10.0))
        .rounded(px(8.0))
        .flex_row()
        .items_center()
        .gap(px(9.0))
        .cursor(Cursor::Pointer)
        .test_id(tid)
        .role(AccessibilityRole::Button)
        .bg(move || {
            if s.section.get() == target {
                Colors::selection()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .hover(|st| st.bg(Colors::hover()))
        .active(|st| st.bg(Colors::pressed()))
        .on_press(move || store::select_section(target))
        .child(icon(svg_raw, 16.0, Colors::glyph()))
        .child(
            text(label)
                .flex_1()
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(Colors::text())
                .number_of_lines(1),
        )
        .child(dynamic(move || {
            let count = badge();
            (count > 0).then(|| badge_pill(count))
        }))
}

fn folder_row(target: MailboxTarget, name: String, glyph: &'static str, unread: u32) -> View {
    let s = store::store();
    let target_check = target.clone();
    let target_press = target.clone();

    view()
        .h(px(28.0))
        .pl(px(18.0))
        .pr(px(10.0))
        .rounded(px(8.0))
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .cursor(Cursor::Pointer)
        .role(AccessibilityRole::Button)
        .bg(move || {
            if s.section.get() == Section::Mail && s.mailbox.get() == target_check {
                Colors::selection()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .hover(|st| st.bg(Colors::hover()))
        .active(|st| st.bg(Colors::pressed()))
        .on_press(move || store::select_mailbox(target_press.clone()))
        .child(icon(glyph, 14.5, Colors::muted()))
        .child(
            text(name)
                .flex_1()
                .text_size(px(12.5))
                .text_color(Colors::text())
                .number_of_lines(1),
        )
        .when(unread > 0, |v| {
            v.child(
                text(unread.to_string())
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(Colors::muted()),
            )
        })
}

fn badge_pill(count: u32) -> View {
    view()
        .px(px(6.5))
        .py(px(1.0))
        .rounded_full()
        .bg(Colors::capsule())
        .border_1()
        .border_color(Colors::card_border())
        .child(
            text(count.to_string())
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(Colors::muted()),
        )
}
