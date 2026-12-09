//! Google Chat view aligned with `GPUI/src/chat.rs` & `GPUI/src/message_log.rs`:
//! - Space list with top search filter, real avatars, unread counters, New Chat launcher,
//!   and automatic bottom pagination.
//! - Responsive two-pane desktop layout & narrow-viewport single-column list + slide-over
//!   conversation/thread overlays with swipe-back gestures.
//! - Right-side Thread Island (MS-329) with collapsed reply summaries and independent thread
//!   composer.
//! - Message log with date dividers, 1-hour same-sender grouping, right-aligned own messages,
//!   rich Google Chat markup, inline images, video previews, file attachment tiles, interactive
//!   emoji reactions, hover quick actions, and DM "Mail with …" jump to Mail search (MS-331).

mod avatar;
mod composer;
mod media;
mod new_chat;
mod spaces;
mod state;
mod timeline;

use nsh_core::prelude::*;

use crate::store;
use crate::swipe;
use crate::ui::chat::media::image_lightbox_overlay;
use crate::ui::chat::new_chat::{close_new_chat_form, new_chat_island};
pub use crate::ui::chat::new_chat::open_new_chat_form;
use crate::ui::chat::spaces::spaces_island;
use crate::ui::chat::state::{chat_state, close_space, close_thread};
pub use crate::ui::chat::state::open_thread;
use crate::ui::chat::timeline::{message_sheet_overlay, space_workspace};

/// Handles back/escape navigation inside the Chat section.
/// Returns `true` when an overlay, thread, composer, active space, or filter was closed.
pub fn handle_back() -> bool {
    let cs = chat_state();
    let st = store::store();
    if cs.lightbox_image.get_untracked().is_some() {
        cs.lightbox_image.set(None);
        true
    } else if cs.message_sheet.get_untracked().is_some() {
        cs.message_sheet.set(None);
        true
    } else if cs.reaction_picker_for.get_untracked().is_some() {
        cs.reaction_picker_for.set(None);
        true
    } else if cs.open_thread_id.get_untracked().is_some() {
        close_thread();
        true
    } else if st.new_chat_open.get_untracked() {
        close_new_chat_form();
        true
    } else if st.active_chat.get_untracked().is_some() {
        close_space();
        true
    } else if !cs.space_query.with_untracked(|q| q.is_empty()) {
        cs.space_query.set(String::new());
        true
    } else {
        false
    }
}

pub fn chat_view() -> impl IntoElement {
    let s = store::store();
    let cs = chat_state();

    // Chat-scoped keyboard shortcuts (active only while the Chat section is mounted).
    on_key("cmd+n", |_| open_new_chat_form());
    on_key("cmd+r", |_| store::refresh_chat());
    on_key("escape", |_| {
        let _ = handle_back();
    });
    view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .gap(px(10.0))
        .relative()
        .child(spaces_island())
        .child(dynamic(move || {
            let compact = crate::ui::is_compact();
            let new_chat = s.new_chat_open.get();
            let has_chat = s.active_chat.get().is_some();

            if compact {
                if !new_chat && !has_chat {
                    return None;
                }
                let content = if new_chat {
                    new_chat_island()
                } else {
                    space_workspace()
                };
                Some(
                    swipe::swipe_back_page(
                        "chat-swipe",
                        move || cs.open_thread_id.get().is_none(),
                        || window().width.0.max(360.0),
                        true,
                        move || {
                            if store::store().new_chat_open.get_untracked() {
                                close_new_chat_form();
                            } else {
                                close_space();
                            }
                        },
                        content,
                    )
                    .absolute()
                    .inset_0()
                    .into_element(),
                )
            } else {
                let content = if new_chat {
                    new_chat_island()
                } else {
                    space_workspace()
                };
                Some(
                    swipe::swipe_back_page(
                        "chat-swipe",
                        move || {
                            (s.active_chat.get().is_some() || s.new_chat_open.get())
                                && cs.open_thread_id.get().is_none()
                        },
                        || (window().width.0 - 320.0).max(400.0),
                        false,
                        move || {
                            if store::store().new_chat_open.get_untracked() {
                                close_new_chat_form();
                            } else {
                                close_space();
                            }
                        },
                        content,
                    )
                    .into_element(),
                )
            }
        }))
        .child(image_lightbox_overlay())
        .child(message_sheet_overlay())
}
