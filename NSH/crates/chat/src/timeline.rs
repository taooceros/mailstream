//! Google Chat space timeline, Thread Island (MS-329), GPUI `message_log` layout (MS-326),
//! rich ChatBlock markup rendering, emoji reactions, hover action capsules, DM Mail With (MS-331),
//! and right-click message action sheet (MS-436).

use nsh_core::prelude::*;

use mailstream_nsh_core::design::{
    Colors, icon, icon_button, icons, island_shadow, pill_button, popover_shadow, tag_chip,
};
use mailstream_nsh_core::engine::{ChatBlock, ChatBlockKind, ChatSpace, ChatSpaceKind, ChatSpan};
use mailstream_nsh_core::store;
use mailstream_nsh_core::swipe;
use crate::avatar::{chat_avatar, thread_face_stack};
use crate::composer::chat_composer;
use crate::media::{render_chat_attachment, render_local_attachment};
use crate::state::{
    MessageSheetTarget, PendingStatus, QUICK_REACTIONS, Surface, ThreadReplies, TimelineMsg,
    chat_state, close_space, close_thread, compute_runs, discard_pending, layout_space,
    load_earlier_messages, open_thread, retry_pending, toggle_reaction,
};

const ICON_COPY: &str = include_str!("../../../../GPUI/assets/icons/content_copy.svg");

/// Window width above which the Thread Island sits beside the space timeline instead of overlaying.
const THREAD_BESIDE_WINDOW_WIDTH: f32 = 1040.0;

fn copy_text(content: String) {
    if content.trim().is_empty() {
        return;
    }
    store::spawn_app(async move {
        let _ = set_clipboard_text(content).await;
        store::show_toast("Copied", None, false);
    });
}

fn current_space(account: &str, space_id: &str) -> Option<ChatSpace> {
    store::store().chat_spaces.with(|opt| {
        opt.as_ref()?
            .spaces
            .iter()
            .find(|sp| sp.account == account && sp.space == space_id)
            .cloned()
    })
}

fn partner_address(account: &str, space_id: &str) -> Option<String> {
    let space = current_space(account, space_id)?;
    if space.kind != ChatSpaceKind::Dm {
        return None;
    }
    if space.avatar_key.contains('@') {
        return Some(space.avatar_key);
    }
    store::store().chat_thread.with(|opt| {
        let th = opt.as_ref()?;
        th.members
            .iter()
            .find_map(|m| m.email.clone().filter(|e| !e.is_empty()))
    })
}

fn space_kind_label(kind: ChatSpaceKind) -> &'static str {
    match kind {
        ChatSpaceKind::Dm => "Direct message",
        ChatSpaceKind::Group => "Group chat",
        ChatSpaceKind::Space => "Space",
        ChatSpaceKind::Bot => "App",
    }
}

/// Space workspace: main timeline island + optional right-side Thread Island (beside or overlaid).
pub fn space_workspace() -> View {
    let cs = chat_state();

    view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .gap(px(10.0))
        .relative()
        .child(main_timeline_island())
        .child(dynamic(move || {
            let thread_id = cs.open_thread_id.get()?;
            let beside = window().width.0 >= THREAD_BESIDE_WINDOW_WIDTH;
            if beside {
                Some(
                    swipe::swipe_back_page(
                        "chat-thread-swipe",
                        || true,
                        || 360.0,
                        false,
                        close_thread,
                        thread_island(thread_id, true),
                    )
                    .w(px(360.0))
                    .flex_shrink_0()
                    .into_element(),
                )
            } else {
                Some(
                    swipe::swipe_back_page(
                        "chat-thread-swipe",
                        || true,
                        || window().width.0.max(360.0),
                        true,
                        close_thread,
                        thread_island(thread_id, false),
                    )
                    .absolute()
                    .inset_0()
                    .into_element(),
                )
            }
        }))
}

fn main_timeline_island() -> View {
    let s = store::store();
    let cs = chat_state();
    let scrolled_down = signal(false);

    view()
        .flex_1()
        .min_w(px(0.0))
        .rounded(mailstream_nsh_core::layout::island_radius)
        .bg(Colors::background())
        .border(mailstream_nsh_core::layout::island_border)
        .border_color(Colors::card_border())
        .when(!mailstream_nsh_core::layout::is_mobile(), |v| v.shadow(island_shadow()))
        .overflow_hidden()
        .test_id("chat-timeline-island")
        // Header bar (Close/Back, title, Mail With button for DM, count)
        .child(
            view()
                .h(px(48.0))
                .px(px(14.0))
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .border_b_1()
                .border_color(Colors::line())
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .flex_1()
                        .min_w(px(0.0))
                        .child(dynamic(move || {
                            let active = s.active_chat.get();
                            let compact = mailstream_nsh_core::layout::is_compact();
                            active.map(|_| {
                                icon_button(
                                    if compact {
                                        icons::CHEVRON_LEFT
                                    } else {
                                        icons::CLOSE
                                    },
                                    16.0,
                                    Colors::glyph(),
                                    "Back to spaces",
                                    close_space,
                                )
                                .test_id("chat-close-btn")
                                .into_element()
                            })
                        }))
                        .child(
                            text(move || {
                                if let Some((acc, sp)) = s.active_chat.get() {
                                    if let Some(space) = current_space(&acc, &sp) {
                                        return space.title;
                                    }
                                    if let Some(title) = s
                                        .chat_thread
                                        .with(|t| t.as_ref().and_then(|th| th.title.clone()))
                                    {
                                        return title;
                                    }
                                    return sp;
                                }
                                "Select a conversation".to_owned()
                            })
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(15.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(Colors::text())
                            .number_of_lines(1),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .flex_shrink_0()
                        // DM "Mail with …" button (MS-331)
                        .child(dynamic(move || {
                            let (acc, sp) = s.active_chat.get()?;
                            let email = partner_address(&acc, &sp)?;
                            let title = current_space(&acc, &sp)
                                .map(|space| space.title)
                                .unwrap_or_else(|| email.clone());
                            let email_click = email.clone();
                            Some(
                                pill_button(
                                    Some(icons::MAIL),
                                    format!("Mail with {title}"),
                                    false,
                                    move || store::search_mail_with(email_click.clone()),
                                )
                                .test_id("chat-mail-with")
                                .into_element(),
                            )
                        }))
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
                ),
        )
        // Scrollable message timeline
        .child(
            scroll()
                .flex_1()
                .on_scroll(move |ev: &ScrollEvent| {
                    if ev.offset.y.0 > 80.0 {
                        scrolled_down.set(true);
                    } else if ev.offset.y.0 <= 36.0 && scrolled_down.get_untracked() {
                        load_earlier_messages();
                    }
                })
                .child(view().w_full().items_center().px(px(20.0)).py(px(16.0)).child(
                    view()
                        .w_full()
                        .max_w(px(760.0))
                        .child(dynamic(move || {
                            let Some((acc, sp)) = s.active_chat.get() else {
                                return vec![
                                    view()
                                        .py(px(64.0))
                                        .items_center()
                                        .justify_center()
                                        .gap(px(8.0))
                                        .child(icon(icons::FORUM, 32.0, Colors::faint()))
                                        .child(
                                            text("Pick a space on the left or click New Chat")
                                                .text_size(px(13.5))
                                                .text_color(Colors::muted()),
                                        )
                                        .into_element(),
                                ];
                            };

                            let Some(thread) = s.chat_thread.get() else {
                                return vec![
                                    view()
                                        .py(px(40.0))
                                        .items_center()
                                        .child(
                                            text("Loading messages…")
                                                .text_size(px(13.0))
                                                .text_color(Colors::muted()),
                                        )
                                        .into_element(),
                                ];
                            };

                            let pending = cs.pending_messages.get();
                            let loading_earlier =
                                cs.loading_earlier.get() || thread.loading_earlier;
                            let space_meta = current_space(&acc, &sp);
                            let layout = layout_space(
                                &thread.messages,
                                &pending,
                                &acc,
                                &sp,
                                thread.last_read.as_deref(),
                            );

                            let mut elements: Vec<AnyElement> = Vec::new();
                            elements.push(
                                space_heading(
                                    &acc,
                                    space_meta.as_ref(),
                                    thread.title.as_deref(),
                                    thread.members.len(),
                                    thread.failure.as_deref().filter(|_| !layout.all.is_empty()),
                                )
                                .into_element(),
                            );

                            if let Some(err) = thread
                                .failure
                                .as_deref()
                                .filter(|_| layout.all.is_empty())
                            {
                                elements.push(
                                    view()
                                        .py(px(20.0))
                                        .child(
                                            text(format!("Could not load messages: {err}"))
                                                .text_size(px(13.0))
                                                .text_color(Colors::danger()),
                                        )
                                        .into_element(),
                                );
                            } else if thread.more {
                                elements.push(
                                    view()
                                        .py(px(8.0))
                                        .items_center()
                                        .child(
                                            pill_button(
                                                None,
                                                if loading_earlier {
                                                    "Loading earlier messages…"
                                                } else {
                                                    "Load earlier messages"
                                                },
                                                false,
                                                load_earlier_messages,
                                            )
                                            .test_id("chat-load-earlier"),
                                        )
                                        .into_element(),
                                );
                            }

                            if layout.shown.is_empty() && thread.failure.is_none() {
                                elements.push(
                                    view()
                                        .py(px(24.0))
                                        .child(
                                            text("No messages yet.")
                                                .text_size(px(13.0))
                                                .text_color(Colors::muted()),
                                        )
                                        .into_element(),
                                );
                            }

                            for (pos, &entry_ix) in layout.shown.iter().enumerate() {
                                let Some(msg) = layout.all.get(entry_ix) else {
                                    continue;
                                };
                                let Some(run) = layout.runs.get(pos) else {
                                    continue;
                                };
                                let new_marker =
                                    layout.first_unread.as_deref() == Some(msg.id.as_str());
                                let replies = msg
                                    .thread
                                    .as_deref()
                                    .filter(|_| !msg.thread_reply)
                                    .and_then(|tid| layout.threads.get(tid));

                                elements.push(
                                    message_row(
                                        &acc,
                                        msg,
                                        run,
                                        Surface::Log,
                                        new_marker.then(|| {
                                            divider(
                                                "New".to_owned(),
                                                Colors::accent(),
                                                Colors::accent(),
                                            )
                                        }),
                                        replies,
                                    )
                                    .into_element(),
                                );
                            }

                            elements
                        })),
                )),
        )
        // Composer (only when a space is selected)
        .child(dynamic(move || {
            let (acc, sp) = s.active_chat.get()?;
            let title = current_space(&acc, &sp)
                .map(|space| space.title)
                .unwrap_or_else(|| "space".to_owned());
            Some(chat_composer(Surface::Log, format!("Message {title}…")).into_element())
        }))
}

/// Right-side independent Thread Island (MS-329): shows starter message, reply count divider,
/// full reply stream, and its own thread reply composer.
fn thread_island(thread_id: String, beside: bool) -> View {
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
        .test_id("chat-thread-island")
        // Header bar
        .child(
            view()
                .h(px(48.0))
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
                        .gap(px(6.0))
                        .child(
                            icon_button(
                                if beside {
                                    icons::CLOSE
                                } else {
                                    icons::CHEVRON_LEFT
                                },
                                16.0,
                                Colors::glyph(),
                                "Close thread",
                                close_thread,
                            )
                            .test_id("chat-thread-close"),
                        )
                        .child(
                            text("Thread")
                                .text_size(px(14.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(Colors::text()),
                        ),
                )
                .child(dynamic({
                    let tid = thread_id.clone();
                    move || {
                        let Some((acc, sp)) = s.active_chat.get() else {
                            return None;
                        };
                        let thread = s.chat_thread.get()?;
                        let pending = cs.pending_messages.get();
                        let layout = layout_space(
                            &thread.messages,
                            &pending,
                            &acc,
                            &sp,
                            thread.last_read.as_deref(),
                        );
                        let count = layout.threads.get(&tid).map_or(0, |r| r.indices.len());
                        let label = if count == 1 {
                            "1 reply".to_owned()
                        } else {
                            format!("{count} replies")
                        };
                        Some(
                            text(label)
                                .text_size(px(11.5))
                                .text_color(Colors::muted())
                                .into_element(),
                        )
                    }
                })),
        )
        // Thread message list
        .child(
            scroll().flex_1().child(
                view().px(px(12.0)).py(px(12.0)).child(dynamic({
                    let tid = thread_id.clone();
                    move || {
                        let Some((acc, sp)) = s.active_chat.get() else {
                            return Vec::new();
                        };
                        let Some(thread) = s.chat_thread.get() else {
                            return Vec::new();
                        };
                        let pending = cs.pending_messages.get();
                        let layout = layout_space(
                            &thread.messages,
                            &pending,
                            &acc,
                            &sp,
                            thread.last_read.as_deref(),
                        );

                        let starter_ix = layout
                            .all
                            .iter()
                            .position(|m| !m.thread_reply && m.thread.as_deref() == Some(&tid));
                        let reply_indices: Vec<usize> = layout
                            .threads
                            .get(&tid)
                            .map(|r| r.indices.clone())
                            .unwrap_or_default();
                        let reply_count = reply_indices.len();

                        let mut entries: Vec<usize> = Vec::with_capacity(1 + reply_count);
                        if let Some(st) = starter_ix {
                            entries.push(st);
                        }
                        entries.extend(reply_indices);

                        let runs =
                            compute_runs(entries.iter().filter_map(|&ix| layout.all.get(ix)), None);

                        let mut items: Vec<AnyElement> = Vec::new();
                        if starter_ix.is_none() {
                            items.push(
                                view()
                                    .pb(px(10.0))
                                    .child(
                                        text("The message that started this thread is older than the messages loaded.")
                                            .text_size(px(12.0))
                                            .text_color(Colors::muted()),
                                    )
                                    .into_element(),
                            );
                        }

                        for (pos, &entry_ix) in entries.iter().enumerate() {
                            let Some(msg) = layout.all.get(entry_ix) else {
                                continue;
                            };
                            let Some(run) = runs.get(pos) else {
                                continue;
                            };
                            let marker = (starter_ix.is_some() && pos == 1).then(|| {
                                let label = if reply_count == 1 {
                                    "1 reply".to_owned()
                                } else {
                                    format!("{reply_count} replies")
                                };
                                divider(label, Colors::muted(), Colors::line())
                            });
                            items.push(
                                message_row(&acc, msg, run, Surface::Thread, marker, None)
                                    .into_element(),
                            );
                        }

                        items
                    }
                })),
            ),
        )
        // Independent thread composer
        .child(chat_composer(Surface::Thread, "Reply in thread…".to_owned()))
}

fn space_heading(
    account: &str,
    space: Option<&ChatSpace>,
    thread_title: Option<&str>,
    member_count: usize,
    refresh_failure: Option<&str>,
) -> View {
    let title = space
        .map(|s| s.title.clone())
        .or_else(|| thread_title.map(str::to_owned))
        .unwrap_or_else(|| "Conversation".to_owned());

    let mut pills = view()
        .mt(px(8.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(tag_chip(
            space.map_or("Space", |s| space_kind_label(s.kind)),
            Colors::chip(),
            Colors::muted(),
        ));

    if space.is_some_and(|s| matches!(s.kind, ChatSpaceKind::Group | ChatSpaceKind::Space))
        && member_count > 0
    {
        pills = pills.child(tag_chip(
            format!("{} people", member_count + 1),
            Colors::chip(),
            Colors::muted(),
        ));
    }

    let multi_acc = store::store()
        .chat_spaces
        .with(|opt| opt.as_ref().is_some_and(|s| s.accounts.len() > 1));
    if multi_acc {
        pills = pills.child(tag_chip(account.to_owned(), Colors::chip(), Colors::muted()));
    }

    view()
        .pb(px(14.0))
        .border_b_1()
        .border_color(Colors::line())
        .mb(px(8.0))
        .child(
            text(title)
                .text_size(px(21.0))
                .font_weight(FontWeight::BOLD)
                .text_color(Colors::text()),
        )
        .child(pills)
        .when_some(refresh_failure.map(str::to_owned), |v, err| {
            v.child(
                text(format!("Couldn't update: {err}"))
                    .mt(px(6.0))
                    .text_size(px(12.0))
                    .text_color(Colors::danger()),
            )
        })
}

fn divider(label: String, fg: AdaptiveColor, line: AdaptiveColor) -> View {
    view()
        .py(px(10.0))
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .child(view().flex_1().h(px(1.0)).bg(line))
        .child(
            text(label)
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg),
        )
        .child(view().flex_1().h(px(1.0)).bg(line))
}

/// Renders one message row matching `GPUI/src/message_log.rs` & `GPUI/src/chat.rs`:
/// day divider, optional marker, 1-hour run grouping, right-aligned own messages, rich body,
/// media/attachments, reactions, collapsed thread summary, and hover floating action capsule.
fn message_row(
    account: &str,
    msg: &TimelineMsg,
    run: &mailstream_nsh_core::engine::ChatRun,
    surface: Surface,
    marker: Option<View>,
    replies: Option<&ThreadReplies>,
) -> View {
    let cs = chat_state();
    let hovered = signal(false);
    let mine = msg.mine;
    let continued = run.continued;
    let is_sending = matches!(msg.status, Some(PendingStatus::Sending));
    let tag = match surface {
        Surface::Log => "log",
        Surface::Thread => "thread",
    };

    let avatar_email = if msg.sender_email.is_empty() && mine {
        account
    } else {
        msg.sender_email.as_str()
    };

    let time_label = match &msg.status {
        None => msg.time.clone(),
        Some(PendingStatus::Sending) => "Sending…".to_owned(),
        Some(PendingStatus::Failed(_)) => "Not sent".to_owned(),
    };

    // Gutter: avatar for run start, hover-revealed time for continued messages
    let lead: AnyElement = if continued {
        let t = time_label.clone();
        view()
            .pt(px(3.0))
            .child(dynamic(move || {
                if !hovered.get() {
                    return view().h(px(14.0)).into_element();
                }
                text(t.clone())
                    .text_size(px(10.5))
                    .text_color(Colors::muted())
                    .into_element()
            }))
            .into_element()
    } else {
        chat_avatar(
            avatar_email,
            msg.avatar_url.as_deref(),
            &msg.avatar,
            &msg.sender_name,
            32.0,
        )
        .into_element()
    };

    let mut gutter = view().w(px(42.0)).flex_shrink_0().flex_row();
    if mine {
        gutter = gutter.justify_end();
    }
    gutter = gutter.child(lead);

    // Message content column (max 75% width, matching `log::SHARE`, right-aligned for `mine`)
    let mut col = view()
        .flex_1()
        .min_w(px(0.0))
        .max_w(relative(0.76))
        .gap(px(4.0));
    if mine {
        col = col.items_end();
    }

    // Run header (sender name + time, mirrored for own messages)
    if !continued {
        let mut head = view()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .min_w(px(0.0))
            .child(
                text(msg.sender_name.clone())
                    .text_size(px(13.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(Colors::text())
                    .number_of_lines(1),
            )
            .child(
                text(time_label)
                    .text_size(px(11.0))
                    .text_color(Colors::muted())
                    .flex_shrink_0(),
            );
        if mine {
            head = head.flex_row_reverse();
        }
        col = col.child(head);
    }

    // Orphaned thread reply banner in main log when starter wasn't loaded
    if surface == Surface::Log
        && msg.thread_reply
        && let Some(tid) = msg.thread.clone()
    {
        col = col.child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .cursor(Cursor::Pointer)
                .on_press(move || open_thread(tid.clone()))
                .child(
                    text("↳ Replied in a thread")
                        .text_size(px(11.5))
                        .text_color(Colors::muted()),
                )
                .child(
                    text("View thread")
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(Colors::accent()),
                ),
        );
    }

    // Rich body (ChatBlock / ChatSpan) or plain fallback
    let failed = matches!(msg.status, Some(PendingStatus::Failed(_)));
    if !msg.body.is_empty() {
        col = col.child(render_chat_blocks(&msg.body, msg.edited, failed, mine));
    } else if msg.card {
        col = col.child(
            text("Card message")
                .text_size(px(13.5))
                .italic()
                .text_color(Colors::muted()),
        );
    } else if !msg.plain_text.is_empty() {
        col = col.child(
            text(msg.plain_text.clone())
                .text_size(px(13.5))
                .text_color(if failed {
                    Colors::muted()
                } else {
                    Colors::text()
                })
                .selectable(true),
        );
    }

    // Wire attachments (inline images, video preview/player, file tiles)
    if !msg.attachments.is_empty() {
        let mut att_wrap = view()
            .pt(px(4.0))
            .flex_row()
            .flex_wrap()
            .gap(px(8.0));
        if mine {
            att_wrap = att_wrap.justify_end();
        }
        for (idx, att) in msg.attachments.iter().enumerate() {
            att_wrap = att_wrap.child(render_chat_attachment(account, &msg.id, idx, att));
        }
        col = col.child(att_wrap);
    }

    // Local optimistic attachments (for pending outgoing sends)
    if !msg.local_attachments.is_empty() {
        let mut att_wrap = view()
            .pt(px(4.0))
            .flex_row()
            .flex_wrap()
            .gap(px(8.0));
        if mine {
            att_wrap = att_wrap.justify_end();
        }
        for att in &msg.local_attachments {
            att_wrap = att_wrap.child(render_local_attachment(att));
        }
        col = col.child(att_wrap);
    }

    // Failed send retry / delete controls
    if let Some(PendingStatus::Failed(reason)) = &msg.status {
        let retry_id = msg.id.clone();
        let discard_id = msg.id.clone();
        let mut err_row = view()
            .pt(px(4.0))
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0));
        if mine {
            err_row = err_row.justify_end();
        }
        err_row = err_row
            .child(
                text(format!("Not sent: {reason}"))
                    .text_size(px(11.5))
                    .text_color(Colors::danger()),
            )
            .child(
                pill_button(None, "Retry", false, move || retry_pending(&retry_id))
                    .test_id(&format!("chat-retry-{}", msg.id)),
            )
            .child(
                view()
                    .px(px(6.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .cursor(Cursor::Pointer)
                    .hover(|st| st.bg(Colors::hover()))
                    .on_press(move || discard_pending(&discard_id))
                    .child(
                        text("Delete")
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(Colors::accent()),
                    ),
            );
        col = col.child(err_row);
    }

    // Interactive emoji reactions bar
    let react_msg_id = msg.id.clone();
    col = col.child(dynamic(move || {
        let chips = cs
            .reactions
            .with(|map| map.get(&react_msg_id).cloned().unwrap_or_default());
        if chips.is_empty() {
            return None;
        }
        let mut bar = view()
            .pt(px(3.0))
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(5.0))
            .test_id(&format!("chat-reactions-{react_msg_id}"));
        if mine {
            bar = bar.justify_end();
        }
        for chip in chips {
            let mid = react_msg_id.clone();
            let emo = chip.emoji.clone();
            let reacted = chip.reacted_by_me;
            bar = bar.child(
                view()
                    .px(px(7.0))
                    .py(px(2.5))
                    .rounded(px(12.0))
                    .bg(if reacted {
                        Colors::accent_soft()
                    } else {
                        Colors::fill()
                    })
                    .border_1()
                    .border_color(if reacted {
                        Colors::selected_rim()
                    } else {
                        Colors::line()
                    })
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .cursor(Cursor::Pointer)
                    .hover(|st| st.bg(Colors::hover()))
                    .test_id(&format!("chat-reaction-{mid}-{}", chip.emoji))
                    .on_press(move || toggle_reaction(&mid, &emo))
                    .child(text(chip.emoji).text_size(px(12.0)))
                    .child(
                        text(chip.count.to_string())
                            .text_size(px(11.0))
                            .font_weight(if reacted {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if reacted {
                                Colors::accent()
                            } else {
                                Colors::muted()
                            }),
                    ),
            );
        }
        Some(bar.into_element())
    }));

    // Quick emoji reaction picker popover (inline under the message when opened)
    let picker_msg_id = msg.id.clone();
    col = col.child(dynamic(move || {
        let open = cs
            .reaction_picker_for
            .with(|slot| slot.as_ref() == Some(&(surface, picker_msg_id.clone())));
        if !open {
            return None;
        }
        let mut bar = view()
            .mt(px(4.0))
            .px(px(6.0))
            .py(px(4.0))
            .rounded(px(12.0))
            .bg(Colors::capsule())
            .border_1()
            .border_color(Colors::card_border())
            .shadow(popover_shadow())
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .test_id(&format!("chat-emoji-picker-{picker_msg_id}"));
        for &emoji in QUICK_REACTIONS {
            let mid = picker_msg_id.clone();
            bar = bar.child(
                view()
                    .w(px(28.0))
                    .h(px(28.0))
                    .rounded(px(7.0))
                    .items_center()
                    .justify_center()
                    .cursor(Cursor::Pointer)
                    .hover(|st| st.bg(Colors::hover()))
                    .test_id(&format!("chat-pick-{mid}-{emoji}"))
                    .on_press(move || toggle_reaction(&mid, emoji))
                    .child(text(emoji).text_size(px(15.0))),
            );
        }
        bar = bar.child(icon_button(
            icons::CLOSE,
            12.0,
            Colors::muted(),
            "Close emoji picker",
            || chat_state().reaction_picker_for.set(None),
        ));
        Some(bar.into_element())
    }));

    // Collapsed thread replies summary (MS-329) under starter messages in main log
    if surface == Surface::Log
        && let Some(rep) = replies
        && let Some(tid) = msg.thread.clone()
    {
        let count = rep.indices.len();
        let count_label = if count == 1 {
            "1 reply".to_owned()
        } else {
            format!("{count} replies")
        };
        let last_label = rep.last.clone();
        col = col.child(
            view()
                .mt(px(4.0))
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(8.0))
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .cursor(Cursor::Pointer)
                .hover(|st| st.bg(Colors::hover()))
                .test_id(&format!("chat-replies-{}", msg.id))
                .on_press(move || open_thread(tid.clone()))
                .child(thread_face_stack(&rep.faces))
                .child(
                    text(count_label)
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Colors::accent()),
                )
                .when(!last_label.is_empty(), |v| {
                    v.child(
                        text(format!("Last reply {last_label}"))
                            .text_size(px(11.5))
                            .text_color(Colors::muted()),
                    )
                }),
        );
    }

    let mut row_body = view()
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(10.0))
        .flex_row()
        .items_start()
        .gap(px(8.0))
        .when(is_sending, |v| v.opacity(0.62))
        .hover(|st| st.bg(Colors::hover()))
        .child(gutter)
        .child(col);
    if mine {
        row_body = row_body.flex_row_reverse();
    }

    // Hover action capsule (React / Reply in Thread / Copy)
    let hover_msg_id = msg.id.clone();
    let hover_thread = (surface == Surface::Log && msg.status.is_none())
        .then(|| msg.thread.clone())
        .flatten();
    let hover_copy = msg.plain_text.clone();

    let sheet_target = MessageSheetTarget {
        surface,
        message_id: msg.id.clone(),
        sender_name: msg.sender_name.clone(),
        time: msg.time.clone(),
        plain_text: msg.plain_text.clone(),
        thread_id: hover_thread.clone(),
        reply_count: replies.map_or(0, |r| r.indices.len()),
        is_failed: failed,
    };

    let sheet_target_long = sheet_target.clone();
    let row_el = view()
        .relative()
        .pt(px(if continued { 2.0 } else { 10.0 }))
        .test_id(&format!("chat-msg-{tag}-{}", msg.id))
        .on_mouse_enter(move |_: &MouseEvent| hovered.set(true))
        .on_mouse_leave(move |_: &MouseEvent| hovered.set(false))
        .on_context_menu(move |_: &ContextMenuEvent| {
            chat_state().message_sheet.set(Some(sheet_target.clone()));
        })
        .when(!os().is_desktop(), |v| {
            v.on_long_press(move |_: &PressEvent| {
                haptic(Haptic::Impact(HapticImpact::Medium));
                chat_state().message_sheet.set(Some(sheet_target_long.clone()));
            })
        })
        .child(row_body)
        .child(dynamic(move || {
            if !hovered.get() {
                return None;
            }
            let mid_react = hover_msg_id.clone();
            let thread_opt = hover_thread.clone();
            let copy_str = hover_copy.clone();

            let mut capsule = view()
                .flex_row()
                .items_center()
                .gap(px(2.0))
                .p(px(2.0))
                .rounded(px(9.0))
                .bg(Colors::capsule())
                .border_1()
                .border_color(Colors::card_border())
                .shadow(popover_shadow())
                .test_id(&format!("chat-hover-actions-{mid_react}"))
                // Quick react toggle
                .child(
                    view()
                        .w(px(28.0))
                        .h(px(26.0))
                        .rounded(px(7.0))
                        .items_center()
                        .justify_center()
                        .cursor(Cursor::Pointer)
                        .role(AccessibilityRole::Button)
                        .label("Add reaction")
                        .test_id(&format!("chat-react-{mid_react}"))
                        .hover(|st| st.bg(Colors::hover()))
                        .on_press(move || {
                            let target = (surface, mid_react.clone());
                            chat_state().reaction_picker_for.update(|slot| {
                                if slot.as_ref() == Some(&target) {
                                    *slot = None;
                                } else {
                                    *slot = Some(target);
                                }
                            });
                        })
                        .child(text("☺").text_size(px(14.0)).text_color(Colors::glyph())),
                );

            if let Some(tid) = thread_opt {
                let tid_click = tid.clone();
                capsule = capsule.child(
                    view()
                        .h(px(26.0))
                        .px(px(8.0))
                        .rounded(px(7.0))
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .cursor(Cursor::Pointer)
                        .role(AccessibilityRole::Button)
                        .label("Reply in Thread")
                        .test_id(&format!("chat-reply-thread-{hover_msg_id}"))
                        .hover(|st| st.bg(Colors::hover()))
                        .on_press(move || open_thread(tid_click.clone()))
                        .child(icon(icons::REPLY, 14.0, Colors::accent()))
                        .child(
                            text("Reply")
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(Colors::accent()),
                        ),
                );
            }

            if !copy_str.trim().is_empty() {
                capsule = capsule.child(
                    icon_button(
                        ICON_COPY,
                        13.5,
                        Colors::glyph(),
                        "Copy text",
                        move || copy_text(copy_str.clone()),
                    )
                    .w(px(26.0))
                    .h(px(26.0))
                    .test_id(&format!("chat-copy-{hover_msg_id}")),
                );
            }

            let pos = view().absolute().top(px(0.0));
            let pos = if mine {
                pos.left(px(10.0))
            } else {
                pos.right(px(10.0))
            };
            Some(pos.child(capsule).into_element())
        }));

    let mut outer = view().w_full();
    if !run.divider.is_empty() {
        outer = outer.child(divider(run.divider.clone(), Colors::muted(), Colors::line()));
    }
    if let Some(m) = marker {
        outer = outer.child(m);
    }
    outer.child(row_el)
}

// MARK: - Rich ChatBlock / ChatSpan renderer (aligned with GPUI/src/chat.rs::Body)

fn render_chat_blocks(blocks: &[ChatBlock], edited: bool, failed: bool, mine: bool) -> View {
    let mut col = view().max_w(relative(1.0)).min_w(px(0.0));
    if mine {
        col = col.items_end();
    }
    let last_text_ix = blocks
        .iter()
        .rposition(|b| matches!(b.kind, ChatBlockKind::Paragraph));

    for (index, block) in blocks.iter().enumerate() {
        let gap = if index == 0 {
            0.0
        } else if block.tight {
            2.0
        } else {
            6.0
        };
        let append_edited = edited && last_text_ix == Some(index);

        let content: AnyElement = match block.kind {
            ChatBlockKind::Paragraph => {
                render_spans(&block.spans, 13.5, false, failed, append_edited).into_element()
            }
            ChatBlockKind::Heading { level } => {
                let size = match level {
                    1 => 17.5,
                    2 => 16.0,
                    3 => 14.5,
                    _ => 13.5,
                };
                render_spans(&block.spans, size, true, failed, false).into_element()
            }
            ChatBlockKind::Code => {
                let code_text: String = block.spans.iter().map(|s| s.text.as_str()).collect();
                view()
                    .w_full()
                    .px(px(11.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(Colors::chip())
                    .border_1()
                    .border_color(Colors::line())
                    .child(
                        text(code_text)
                            .font_family("Menlo")
                            .text_size(px(12.0))
                            .text_color(Colors::text())
                            .selectable(true),
                    )
                    .into_element()
            }
            ChatBlockKind::Rule => view()
                .w_full()
                .my(px(4.0))
                .h(px(1.0))
                .bg(Colors::line())
                .into_element(),
            ChatBlockKind::Table => {
                let mut table = view()
                    .w_full()
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(Colors::line())
                    .overflow_hidden();
                for (r, row_cells) in block.rows.iter().enumerate() {
                    let mut row_view = view().w_full().flex_row();
                    if r == 0 {
                        row_view = row_view.bg(Colors::chip());
                    } else {
                        row_view = row_view.border_t_1().border_color(Colors::line());
                    }
                    for (c, cell) in row_cells.iter().enumerate() {
                        let mut cell_view = view()
                            .flex_1()
                            .min_w(px(0.0))
                            .px(px(8.0))
                            .py(px(4.0));
                        if c > 0 {
                            cell_view = cell_view.border_l_1().border_color(Colors::line());
                        }
                        cell_view = cell_view.child(render_spans(cell, 12.5, r == 0, failed, false));
                        row_view = row_view.child(cell_view);
                    }
                    table = table.child(row_view);
                }
                table.into_element()
            }
        };

        let mut wrapped = view().max_w(relative(1.0)).min_w(px(0.0)).child(content);
        if block.indent > 0 {
            let marker = block.marker.clone().unwrap_or_else(|| "•".to_owned());
            wrapped = view()
                .max_w(relative(1.0))
                .min_w(px(0.0))
                .pl(px(16.0 * (block.indent.saturating_sub(1)) as f32))
                .flex_row()
                .items_start()
                .child(
                    text(marker)
                        .w(px(18.0))
                        .flex_shrink_0()
                        .text_size(px(13.5))
                        .text_color(Colors::muted()),
                )
                .child(view().flex_1().min_w(px(0.0)).child(wrapped));
        }
        for _ in 0..block.quote {
            wrapped = view()
                .max_w(relative(1.0))
                .min_w(px(0.0))
                .border_l(px(3.0))
                .border_l_color(Colors::line())
                .pl(px(10.0))
                .child(wrapped);
        }
        col = col.child(wrapped.mt(px(gap)));
    }

    if edited && last_text_ix.is_none() {
        col = col.child(
            text("(edited)")
                .text_size(px(12.0))
                .text_color(Colors::faint()),
        );
    }

    col
}

fn render_spans(
    spans: &[ChatSpan],
    size_pt: f32,
    force_bold: bool,
    failed: bool,
    append_edited: bool,
) -> Text {
    let base_color = if failed { Colors::muted() } else { Colors::text() };
    let mut paragraph = text("")
        .text_size(px(size_pt))
        .text_color(base_color)
        .selectable(true);

    for span in spans {
        let mut piece = text(span.text.clone());
        if force_bold || span.style.bold || span.style.mention {
            piece = piece.font_weight(if span.style.bold || force_bold {
                FontWeight::BOLD
            } else {
                FontWeight::SEMIBOLD
            });
        }
        if span.style.italic {
            piece = piece.italic();
        }
        if span.style.strike {
            piece = piece.line_through();
        }
        if span.style.code {
            piece = piece
                .font_family("Menlo")
                .text_size(px(size_pt * 0.9))
                .text_color(Colors::waiting());
        }
        if span.style.mention {
            piece = piece.text_color(Colors::accent());
        }
        if let Some(url) = &span.style.link {
            let href = url.clone();
            piece = piece
                .text_color(Colors::accent())
                .underline()
                .cursor(Cursor::Pointer)
                .on_press(move || {
                    let target = href.clone();
                    store::spawn_app(async move {
                        let _ = open_url(target).await;
                    });
                });
        }
        paragraph = paragraph.child(piece);
    }

    if append_edited {
        paragraph = paragraph.child(
            text(" (edited)")
                .text_size(px(11.5))
                .text_color(Colors::faint()),
        );
    }

    paragraph
}

/// Right-click / context action sheet for a Chat message (aligned with GPUI MS-436).
pub fn message_sheet_overlay() -> impl IntoElement {
    let cs = chat_state();
    dynamic(move || {
        let target = cs.message_sheet.get()?;
        let preview = {
            let collapsed = target
                .plain_text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if collapsed.is_empty() {
                "Message".to_owned()
            } else {
                collapsed
            }
        };

        let mut quick_row = view()
            .px(px(12.0))
            .py(px(8.0))
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(4.0));
        for &emoji in QUICK_REACTIONS {
            let mid = target.message_id.clone();
            quick_row = quick_row.child(
                view()
                    .w(px(36.0))
                    .h(px(34.0))
                    .rounded(px(9.0))
                    .bg(Colors::fill())
                    .items_center()
                    .justify_center()
                    .cursor(Cursor::Pointer)
                    .hover(|st| st.bg(Colors::hover()))
                    .on_press(move || {
                        toggle_reaction(&mid, emoji);
                        chat_state().message_sheet.set(None);
                    })
                    .child(text(emoji).text_size(px(16.0))),
            );
        }

        let mut actions = view().p(px(8.0)).gap(px(2.0));
        if target.surface == Surface::Log
            && let Some(tid) = target.thread_id.clone()
        {
            let count_note = (target.reply_count > 0).then(|| {
                if target.reply_count == 1 {
                    "1 reply".to_owned()
                } else {
                    format!("{} replies", target.reply_count)
                }
            });
            actions = actions.child(sheet_action_row(
                "chat-sheet-reply",
                icons::REPLY,
                Colors::accent(),
                "Reply in Thread",
                Colors::text(),
                count_note,
                move || {
                    chat_state().message_sheet.set(None);
                    open_thread(tid.clone());
                },
            ));
        }

        if !target.plain_text.trim().is_empty() {
            let copy = target.plain_text.clone();
            actions = actions.child(sheet_action_row(
                "chat-sheet-copy",
                ICON_COPY,
                Colors::glyph(),
                "Copy Text",
                Colors::text(),
                None,
                move || {
                    chat_state().message_sheet.set(None);
                    copy_text(copy.clone());
                },
            ));
        }

        if target.is_failed {
            let rid = target.message_id.clone();
            let did = target.message_id.clone();
            actions = actions
                .child(sheet_action_row(
                    "chat-sheet-retry",
                    icons::REFRESH,
                    Colors::accent(),
                    "Retry",
                    Colors::text(),
                    None,
                    move || {
                        chat_state().message_sheet.set(None);
                        retry_pending(&rid);
                    },
                ))
                .child(sheet_action_row(
                    "chat-sheet-delete",
                    icons::DELETE,
                    Colors::danger(),
                    "Delete",
                    Colors::danger(),
                    None,
                    move || {
                        chat_state().message_sheet.set(None);
                        discard_pending(&did);
                    },
                ));
        }

        let win_w = window().width.0;
        let safe = safe_area();
        let sheet_w = if win_w > 0.0 {
            (win_w - safe.left.0 - safe.right.0 - 24.0).clamp(260.0, 380.0)
        } else {
            360.0
        };
        Some(
            view()
                .absolute()
                .inset_0()
                .bg(Colors::scrim())
                .items_center()
                .justify_end()
                .pb(px(safe.bottom.0 + 16.0))
                .test_id("chat-message-sheet")
                .on_press(|| chat_state().message_sheet.set(None))
                .child(
                    view()
                        .w(px(sheet_w))
                        .rounded(px(16.0))
                        .bg(Colors::background())
                        .border_1()
                        .border_color(Colors::card_border())
                        .shadow(popover_shadow())
                        .overflow_hidden()
                        .on_press(|| {})
                        .child(
                            view()
                                .px(px(14.0))
                                .pt(px(12.0))
                                .pb(px(10.0))
                                .border_b_1()
                                .border_color(Colors::line())
                                .gap(px(3.0))
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            text(target.sender_name)
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(Colors::text()),
                                        )
                                        .child(
                                            text(target.time)
                                                .text_size(px(11.0))
                                                .text_color(Colors::muted()),
                                        ),
                                )
                                .child(
                                    text(preview)
                                        .text_size(px(12.0))
                                        .text_color(Colors::muted())
                                        .number_of_lines(2),
                                ),
                        )
                        .child(quick_row)
                        .child(view().h(px(1.0)).bg(Colors::line()))
                        .child(actions),
                )
                .into_element(),
        )
    })
}

fn sheet_action_row(
    tid: &'static str,
    glyph: &'static str,
    glyph_color: AdaptiveColor,
    label: &'static str,
    label_color: AdaptiveColor,
    trailing: Option<String>,
    on_press: impl Fn() + 'static,
) -> View {
    let mobile = !os().is_desktop();
    view()
        .h(if mobile { px(44.0) } else { px(38.0) })
        .px(if mobile { px(12.0) } else { px(10.0) })
        .rounded(px(8.0))
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .cursor(Cursor::Pointer)
        .test_id(tid)
        .hover(|st| st.bg(Colors::hover()))
        .active(|st| st.bg(Colors::pressed()))
        .on_press(on_press)
        .child(icon(glyph, 16.0, glyph_color))
        .child(
            text(label)
                .flex_1()
                .min_w(px(0.0))
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(label_color),
        )
        .when_some(trailing, |v, note| {
            v.child(
                text(note)
                    .text_size(px(11.5))
                    .text_color(Colors::muted()),
            )
        })
}
