//! Conversation row right-click context menu modeled on `GPUI/src/ui/menu.rs`.
//!
//! Uses NSH's native desktop popup menu (`popup_menu_at`) with icons, separators, and multi-select
//! awareness: right-clicking a row inside an active multi-selection applies the chosen action to
//! every selected conversation in one batch call.

use nsh_core::element::desktop::{MenuItem, popup_menu_at};
use nsh_core::prelude::*;

use mailstream_nsh_core::design::{icon_uri, icons};
use mailstream_nsh_core::engine::Conversation;
use mailstream_nsh_core::store::{self, ReplyMode};
use mailstream_nsh_core::tags;
use crate::list;

/// Opens the native context menu for conversation `id` at window coordinates `at`.
pub fn open_for_row(id: String, at: Point<Points>) {
    let Some(conversation) = store::find_conversation(&id) else {
        return;
    };

    // On a multi-selected row, act on all selected conversations (matching GPUI MS-305).
    let targets: Vec<Conversation> = if list::is_multi_selected(&id) {
        let picked: Vec<Conversation> = list::selected_ids()
            .into_iter()
            .filter_map(|cid| store::find_conversation(&cid))
            .collect();
        if picked.is_empty() {
            vec![conversation]
        } else {
            picked
        }
    } else {
        vec![conversation]
    };

    let target_ids: Vec<String> = targets.iter().map(|c| c.id.clone()).collect();
    let any = |pred: fn(&Conversation) -> bool| targets.iter().any(pred);
    let all = |pred: fn(&Conversation) -> bool| targets.iter().all(pred);

    let mut items: Vec<MenuItem> = Vec::new();
    // Group 0: Resolve Waiting on You directly at top level when any target is waiting
    if targets.iter().any(|c| c.waiting) {
        let wait_ids: Vec<String> = targets
            .iter()
            .filter(|c| c.waiting)
            .map(|c| c.id.clone())
            .collect();
        items.push(
            MenuItem::new("Resolve Waiting on You")
                .icon(icon_uri(icons::CHECK_CIRCLE))
                .on_select(move || store::set_waiting_many(wait_ids.clone(), false)),
        );
        items.push(MenuItem::separator());
    }

    // Group 1: Reply / Reply All / Forward (single conversation only)
    if targets.len() == 1 {
        let cid_reply = target_ids[0].clone();
        let cid_reply_all = target_ids[0].clone();
        let cid_fwd = target_ids[0].clone();
        items.push(
            MenuItem::new("Reply")
                .icon(icon_uri(icons::REPLY))
                .on_select(move || {
                    store::open_compose_for_conversation(cid_reply.clone(), ReplyMode::Reply);
                }),
        );
        items.push(
            MenuItem::new("Reply All")
                .icon(icon_uri(icons::REPLY_ALL))
                .on_select(move || {
                    store::open_compose_for_conversation(
                        cid_reply_all.clone(),
                        ReplyMode::ReplyAll,
                    );
                }),
        );
        items.push(
            MenuItem::new("Forward")
                .icon(icon_uri(icons::FORWARD))
                .on_select(move || {
                    store::open_compose_for_conversation(cid_fwd.clone(), ReplyMode::Forward);
                }),
        );
        items.push(MenuItem::separator());
    }

    // Group 2: Read / Unread & Star / Unstar
    let mark_read = any(|c| c.unread);
    let read_ids = target_ids.clone();
    items.push(
        MenuItem::new(if mark_read {
            "Mark as Read"
        } else {
            "Mark as Unread"
        })
        .icon(icon_uri(if mark_read {
            icons::MARK_READ
        } else {
            icons::MARK_UNREAD
        }))
        .on_select(move || store::set_read_many(read_ids.clone(), mark_read)),
    );

    let unstar = all(|c| c.starred);
    let star_ids = target_ids.clone();
    items.push(
        MenuItem::new(if unstar { "Unstar" } else { "Star" })
            .icon(icon_uri(if unstar {
                icons::STAR_FILL
            } else {
                icons::STAR
            }))
            .on_select(move || store::set_starred_many(star_ids.clone(), !unstar)),
    );

    items.push(MenuItem::separator());

    // Group 3: Waiting on you & Tag…
    let can_wait_or_resolve = targets.iter().any(|c| c.waiting || c.can_mark_waiting());
    let resolve_waiting = targets.iter().any(|c| c.waiting);
    if can_wait_or_resolve && !resolve_waiting {
        let wait_ids: Vec<String> = targets
            .iter()
            .filter(|c| c.can_mark_waiting())
            .map(|c| c.id.clone())
            .collect();
        items.push(
            MenuItem::new("Mark as Waiting on You")
                .icon(icon_uri(icons::SCHEDULE))
                .on_select(move || store::set_waiting_many(wait_ids.clone(), true)),
        );
    }

    let tag_ids = target_ids.clone();
    items.push(
        MenuItem::new("Tag…")
            .icon(icon_uri(icons::LABEL))
            .on_select(move || tags::open_for(tag_ids.clone(), Some((at.x.0, at.y.0)))),
    );

    items.push(MenuItem::separator());

    // Group 4: Archive / Move to Inbox / Move to Trash
    if any(Conversation::can_archive) {
        let arch_ids: Vec<String> = targets
            .iter()
            .filter(|c| c.can_archive())
            .map(|c| c.id.clone())
            .collect();
        items.push(
            MenuItem::new("Archive")
                .icon(icon_uri(icons::ARCHIVE))
                .on_select(move || {
                    list::clear_selection();
                    store::archive_many(arch_ids.clone());
                }),
        );
    }

    if any(Conversation::can_restore) {
        let rest_ids: Vec<String> = targets
            .iter()
            .filter(|c| c.can_restore())
            .map(|c| c.id.clone())
            .collect();
        items.push(
            MenuItem::new("Move to Inbox")
                .icon(icon_uri(icons::MOVE_INBOX))
                .on_select(move || {
                    list::clear_selection();
                    store::restore_many(rest_ids.clone());
                }),
        );
    }

    let trash_ids = target_ids;
    items.push(
        MenuItem::new("Move to Trash")
            .icon(icon_uri(icons::DELETE))
            .destructive(true)
            .on_select(move || {
                list::clear_selection();
                store::trash_many(trash_ids.clone());
            }),
    );

    let _ = popup_menu_at(items, at);
}
