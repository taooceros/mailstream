//! Sidebar tree and collapsed navigation rail modeled 1:1 on `GPUI/src/ui/sidebar.rs`:
//! sits directly on the warm window backdrop under the macOS traffic lights, with Unified
//! Mailboxes (Inbox expanding into per-account inboxes), Google Chat, Calendar, collapsible
//! per-account folders/labels with connection problem warnings, Settings, and a live sync status
//! footer.

use std::collections::HashSet;
use std::f32::consts::FRAC_PI_2;

use nsh_core::{element::desktop::title_bar, prelude::*};

use mailstream_nsh_core::design::{Colors, account_color, icon, icon_button, icons};
use mailstream_nsh_core::engine::{self, MailboxRole, Provider};
use mailstream_nsh_core::store::{self, MailboxTarget, Section};

const UNIFIED_ROLES: [MailboxRole; 7] = [
    MailboxRole::Inbox,
    MailboxRole::Starred,
    MailboxRole::Drafts,
    MailboxRole::Sent,
    MailboxRole::Archive,
    MailboxRole::Junk,
    MailboxRole::Trash,
];
/// Returns `true` for the labels earlier versions put on the server for AI tags (`People`,
/// `Notifications`, `Newsletters`, `Invitations`, `Waiting on you`, `Mailstream`, and
/// `Mailstream/<topic>`; MS-172, no longer written since MS-538, and left on the server). These
/// are Mailstream tags rather than user mail folders and must never be listed as folders in the
/// sidebar.
pub fn is_mailstream_tag_label(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.eq_ignore_ascii_case("Mailstream") {
        return true;
    }
    const TOPIC_PREFIX: &str = "Mailstream/";
    if trimmed
        .get(..TOPIC_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(TOPIC_PREFIX))
    {
        return true;
    }
    const MANAGED: [&str; 5] = [
        "People",
        "Notifications",
        "Newsletters",
        "Invitations",
        "Waiting on you",
    ];
    MANAGED.iter().any(|m| trimmed.eq_ignore_ascii_case(m))
}

#[derive(Clone)]
struct SidebarUiState {
    collapsed: Signal<HashSet<String>>,
}

impl Default for SidebarUiState {
    fn default() -> Self {
        // Keep unified Inbox children folded initially (compact top list); Accounts start open.
        let mut initial = HashSet::new();
        initial.insert("unified:inbox".to_owned());
        Self {
            collapsed: signal(initial),
        }
    }
}

fn sidebar_state() -> SidebarUiState {
    global::<SidebarUiState>().get_untracked()
}

fn is_expanded(key: &str) -> bool {
    sidebar_state().collapsed.with(|set| !set.contains(key))
}

fn toggle_expanded(key: &str) {
    let key = key.to_owned();
    sidebar_state().collapsed.update(|set| {
        if !set.remove(&key) {
            set.insert(key);
        }
    });
}

fn account_problem(account_id: &str) -> Option<(String, bool)> {
    store::store().status.with(|st| {
        st.as_ref()?
            .accounts
            .iter()
            .find(|a| a.id == account_id)
            .and_then(|a| Some((a.problem.clone()?, a.needs_reauth)))
    })
}

fn tooltip_bubble(msg: String) -> View {
    view()
        .px(px(8.0))
        .py(px(5.0))
        .rounded(px(6.0))
        .bg(Colors::toast())
        .child(
            text(msg)
                .text_size(px(11.0))
                .text_color(Colors::on_toast()),
        )
}

fn disclosure_chevron(expanded: bool) -> View {
    view()
        .w(px(16.0))
        .h(px(16.0))
        .items_center()
        .justify_center()
        .rotate(Radians(if expanded { FRAC_PI_2 } else { 0.0 }))
        .child(icon(icons::CHEVRON_RIGHT, 14.0, Colors::muted()))
}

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

/// Full sidebar (`220pt`), sitting flush on the window's material (`glass::window_fill`, Liquid
/// Glass on macOS 26) beside the rounded islands.
pub fn sidebar() -> View {
    let s = store::store();

    view()
        .w(move || px(220.0 + safe_area().left.0))
        .pl(move || safe_area().left)
        .flex_shrink_0()
        .test_id("sidebar")
        // Top band aligned with macOS traffic lights (or below Android/iOS status bar safe area)
        .child(
            view()
                .pt(move || safe_area().top)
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
                                move || {
                                    if mailstream_nsh_core::layout::is_compact() {
                                        mailstream_nsh_core::swipe::close_compact_drawer();
                                    } else {
                                        s.sidebar_open.set(false);
                                    }
                                },
                            )),
                        ),
                ),
        )
        .child(
            scroll().flex_1().child(
                view()
                    .px(px(10.0))
                    .pb(px(12.0))
                    .gap(px(2.0))
                    .child(group_title("Mailboxes"))
                    .child(UNIFIED_ROLES.into_iter().map(unified_section))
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
                    // Collapsible per-account folders/labels
                    .child(view().mt(px(10.0)).gap(px(4.0)).child(dynamic(move || {
                        let accounts = s.accounts.get();
                        let boxes_map = s.mailboxes.get();
                        if accounts.is_empty() {
                            return Vec::new();
                        }
                        let section_open = is_expanded("section:accounts");
                        let mut out: Vec<AnyElement> = vec![
                            view()
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .cursor(Cursor::Pointer)
                                .test_id("accounts-section-toggle")
                                .hover(|st| st.bg(Colors::hover()))
                                .on_press(|| toggle_expanded("section:accounts"))
                                .child(
                                    text("Accounts")
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(Colors::muted()),
                                )
                                .child(disclosure_chevron(section_open))
                                .into_element(),
                        ];

                        if !section_open {
                            return out;
                        }

                        for (idx, acc) in accounts.into_iter().enumerate() {
                            let title = if acc.label.is_empty() {
                                acc.id.clone()
                            } else {
                                acc.label.clone()
                            };
                            let acc_id = acc.id.clone();
                            let acc_key = format!("account:{}", acc.id);
                            let acc_key_press = acc_key.clone();
                            let expanded = is_expanded(&acc_key);
                            let dot_color = account_color(idx);
                            let problem = account_problem(&acc.id);
                            let custom_boxes: Vec<_> = boxes_map
                                .get(&acc.id)
                                .cloned()
                                .unwrap_or_default()
                                .into_iter()
                                .filter(|b| match b.role {
                                    MailboxRole::Inbox | MailboxRole::Important => true,
                                    MailboxRole::Other => !is_mailstream_tag_label(&b.name),
                                    _ => false,
                                })
                                .collect();

                            let mut group = view().mt(px(2.0)).gap(px(1.5)).child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(7.0))
                                    .cursor(Cursor::Pointer)
                                    .test_id(&format!("account-toggle-{idx}"))
                                    .hover(|st| st.bg(Colors::hover()))
                                    .on_press(move || toggle_expanded(&acc_key_press))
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
                                            .text_color(Colors::text())
                                            .number_of_lines(1),
                                    )
                                    .when_some(problem, |v, (prob, needs_reauth)| {
                                        let tip = if needs_reauth {
                                            "Sign-in expired — sign in again in Settings > Accounts".to_owned()
                                        } else {
                                            format!("Can't connect: {prob}")
                                        };
                                        v.child(
                                            view()
                                                .tooltip(tooltip_bubble(tip))
                                                .child(icon(icons::REPORT, 13.0, Colors::danger())),
                                        )
                                    })
                                    .child(
                                        text(match acc.provider {
                                            Provider::Google => "Gmail",
                                            Provider::Microsoft => "Outlook",
                                        })
                                        .text_size(px(10.5))
                                        .text_color(Colors::faint()),
                                    )
                                    .child(disclosure_chevron(expanded)),
                            );

                            if expanded {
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
        // Real-time sync status & error footer
        .child(sync_status_footer())
}

/// Live sync status & error strip pinned at the bottom of the sidebar.
fn sync_status_footer() -> View {
    let s = store::store();

    view()
        .px(px(12.0))
        .pt(px(9.0))
        .pb(move || px(9.0 + safe_area().bottom.0))
        .border_t_1()
        .border_color(Colors::line())
        .test_id("sidebar-sync-status")
        .child(dynamic(move || {
            let status = s.status.get();
            let Some(status) = status else {
                return view()
                    .flex_row()
                    .items_center()
                    .gap(px(7.0))
                    .child(
                        view()
                            .w(px(7.0))
                            .h(px(7.0))
                            .rounded_full()
                            .bg(Colors::faint()),
                    )
                    .child(
                        text("Connecting…")
                            .text_size(px(11.0))
                            .text_color(Colors::muted()),
                    );
            };

            let reauth_acc = status
                .accounts
                .iter()
                .find(|a| a.needs_reauth)
                .map(|a| {
                    let label = if a.label.is_empty() {
                        a.id.clone()
                    } else {
                        a.label.clone()
                    };
                    (a.id.clone(), label)
                });
            let account_err = status
                .accounts
                .iter()
                .find_map(|a| a.problem.as_ref().map(|p| (a.label.as_str(), p.as_str())));

            if status.sync.loading {
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(7.0))
                    .child(
                        view()
                            .w(px(7.0))
                            .h(px(7.0))
                            .rounded_full()
                            .bg(Colors::accent()),
                    )
                    .child(
                        text("Syncing…")
                            .flex_1()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(Colors::text()),
                    )
            } else if let Some((acc_id, acc_name)) = reauth_acc {
                sync_reauth_row(acc_id, format!("{acc_name}: sign in again"))
            } else if let Some(err) = status.sync.last_error.as_deref() {
                sync_error_row(err.to_owned())
            } else if let Some((acc_name, prob)) = account_err {
                let label = if acc_name.is_empty() {
                    prob.to_owned()
                } else {
                    format!("{acc_name}: {prob}")
                };
                sync_error_row(label)
            } else {
                let (dot, label) = if status.sync.push_connected {
                    (Colors::success(), "Live")
                } else {
                    (Colors::muted(), "Synced")
                };
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .cursor(Cursor::Pointer)
                    .on_press(store::refresh_all)
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap(px(7.0))
                            .child(view().w(px(7.0)).h(px(7.0)).rounded_full().bg(dot))
                            .child(
                                text(label)
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(Colors::muted()),
                            ),
                    )
                    .child(icon(icons::REFRESH, 13.0, Colors::faint()))
            }
        }))
}

fn sync_error_row(message: String) -> View {
    view()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .tooltip(tooltip_bubble(message.clone()))
        .child(icon(icons::REPORT, 13.5, Colors::danger()))
        .child(
            text(message)
                .flex_1()
                .text_size(px(11.0))
                .text_color(Colors::danger())
                .number_of_lines(1),
        )
        .child(
            view()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(5.0))
                .cursor(Cursor::Pointer)
                .hover(|st| st.bg(Colors::hover()))
                .on_press(store::refresh_all)
                .child(
                    text("Retry")
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Colors::accent()),
                ),
        )
}

fn sync_reauth_row(account_id: String, message: String) -> View {
    view()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .tooltip(tooltip_bubble(message.clone()))
        .child(icon(icons::REPORT, 13.5, Colors::danger()))
        .child(
            text(message)
                .flex_1()
                .text_size(px(11.0))
                .text_color(Colors::danger())
                .number_of_lines(1),
        )
        .child(
            view()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(5.0))
                .cursor(Cursor::Pointer)
                .hover(|st| st.bg(Colors::hover()))
                .on_press(move || store::reauth_account(account_id.clone()))
                .child(
                    text("Sign In")
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Colors::accent()),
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
                                move || {
                                    s.section.get() == Section::Mail
                                        && s.mailbox.get() == target_check
                                },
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

fn group_title(label: &'static str) -> View {
    view().px(px(10.0)).pt(px(6.0)).pb(px(3.0)).child(
        text(label)
            .text_size(px(11.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(Colors::muted()),
    )
}

fn unified_section(role: MailboxRole) -> View {
    if role != MailboxRole::Inbox {
        return unified_row(role);
    }
    let s = store::store();
    view()
        .gap(px(1.5))
        .child(unified_row(role))
        .child(dynamic(move || {
            let accounts = s.accounts.get();
            if accounts.len() <= 1 || !is_expanded("unified:inbox") {
                return Vec::new();
            }
            let boxes_map = s.mailboxes.get();
            accounts
                .into_iter()
                .enumerate()
                .filter_map(|(idx, acc)| {
                    let inbox = boxes_map
                        .get(&acc.id)?
                        .iter()
                        .find(|b| b.role == MailboxRole::Inbox)?;
                    let title = if acc.label.is_empty() {
                        acc.id.clone()
                    } else {
                        acc.label.clone()
                    };
                    let unread = inbox
                        .unread
                        .and_then(|n| u32::try_from(n).ok())
                        .unwrap_or(0);
                    let target = MailboxTarget::AccountFolder {
                        account: acc.id.clone(),
                        mailbox_id: inbox.id.clone(),
                        name: title.clone(),
                        role: MailboxRole::Inbox,
                    };
                    Some(
                        account_inbox_row(
                            target,
                            title,
                            account_color(idx),
                            unread,
                            account_problem(&acc.id),
                        )
                        .into_element(),
                    )
                })
                .collect()
        }))
}

fn account_inbox_row(
    target: MailboxTarget,
    title: String,
    dot_color: AdaptiveColor,
    unread: u32,
    problem: Option<(String, bool)>,
) -> View {
    let s = store::store();
    let target_check = target.clone();
    let target_press = target;

    view()
        .h(px(28.0))
        .pl(px(22.0))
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
        .child(view().w(px(7.0)).h(px(7.0)).rounded_full().bg(dot_color))
        .child(
            text(title)
                .flex_1()
                .text_size(px(12.5))
                .text_color(Colors::text())
                .number_of_lines(1),
        )
        .when_some(problem, |v, (prob, needs_reauth)| {
            let tip = if needs_reauth {
                "Sign-in expired — sign in again in Settings > Accounts".to_owned()
            } else {
                format!("Can't connect: {prob}")
            };
            v.child(
                view()
                    .tooltip(tooltip_bubble(tip))
                    .child(icon(icons::REPORT, 13.0, Colors::danger())),
            )
        })

        .when(unread > 0, |v| v.child(count_label(unread)))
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
            (count > 0).then(|| count_label(count))
        }))
        .when(role == MailboxRole::Inbox, |v| {
            v.child(dynamic(move || {
                let multi = s.accounts.with(|accs| accs.len() > 1);
                if !multi {
                    return None;
                }
                let open = is_expanded("unified:inbox");
                Some(
                    view()
                        .w(px(20.0))
                        .h(px(20.0))
                        .rounded(px(5.0))
                        .items_center()
                        .justify_center()
                        .cursor(Cursor::Pointer)
                        .test_id("unified-inbox-toggle")
                        .hover(|st| st.bg(Colors::hover()))
                        .on_press(|| toggle_expanded("unified:inbox"))
                        .child(disclosure_chevron(open)),
                )
            }))
        })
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
            (count > 0).then(|| count_label(count))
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
        .when(unread > 0, |v| v.child(count_label(unread)))
}

/// Trailing unread count, set as quiet tabular text like Material's navigation-drawer badge
/// label, so every sidebar row (unified, section, account and folder) reads the same way.
fn count_label(count: u32) -> View {
    view().min_w(px(18.0)).items_end().child(
        text(count.to_string())
            .text_size(px(11.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(Colors::muted())
            .number_of_lines(1),
    )
}

#[cfg(test)]
mod tests {
    use super::is_mailstream_tag_label;

    #[test]
    fn filters_mailstream_internal_and_ai_synced_tags_only() {
        for internal in [
            "Mailstream",
            "mailstream",
            "Mailstream/Finance",
            "mailstream/Work",
            "Mailstream/Receipts/2026",
            "People",
            "people",
            "Notifications",
            "Newsletters",
            "Invitations",
            "Waiting on you",
            "WAITING ON YOU",
        ] {
            assert!(
                is_mailstream_tag_label(internal),
                "expected `{internal}` to be hidden as a Mailstream tag"
            );
        }
        for user_folder in [
            "Design Reviews",
            "Receipts",
            "Work",
            "Projects/2026",
            "Mailstream Notes",
            "Important",
        ] {
            assert!(
                !is_mailstream_tag_label(user_folder),
                "expected user folder `{user_folder}` to remain visible"
            );
        }
    }
}
