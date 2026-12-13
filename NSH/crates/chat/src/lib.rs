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

use nsh_core::keymap::When;
use nsh_core::prelude::*;

use mailstream_nsh_core::shortcuts;
use mailstream_nsh_core::store;
use mailstream_nsh_core::swipe;
use crate::media::image_lightbox_overlay;
use crate::new_chat::{close_new_chat_form, new_chat_island};
pub use crate::new_chat::open_new_chat_form;
pub use crate::spaces::focus_search;
use crate::spaces::{blur_search, move_space_focus, open_focused_space, spaces_island};
use crate::state::{chat_state, close_space, close_thread};
pub use crate::state::open_thread;
use crate::timeline::{message_sheet_overlay, space_workspace};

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
        blur_search();
        cs.space_query.set(String::new());
        true
    } else {
        false
    }
}

/// Whether Chat currently has an open overlay, thread, new-chat form, or space that `mod+w`
/// should close instead of closing the application window (reactive).
pub fn can_close_tracked() -> bool {
    let cs = chat_state();
    let st = store::store();
    cs.lightbox_image.with(Option::is_some)
        || cs.message_sheet.with(Option::is_some)
        || cs.reaction_picker_for.with(Option::is_some)
        || cs.open_thread_id.with(Option::is_some)
        || st.new_chat_open.get()
        || st.active_chat.with(Option::is_some)
}

/// Closes the active Chat overlay, thread, new-chat form, or open space (`mod+w`), matching
/// `GPUI/src/chat.rs::close_space`.
pub fn handle_close() -> bool {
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
    } else {
        false
    }
}

fn chat_list_ready() -> bool {
    let cs = chat_state();
    !shortcuts::is_help_open()
        && cs.lightbox_image.get_untracked().is_none()
        && cs.message_sheet.get_untracked().is_none()
        && cs.reaction_picker_for.get_untracked().is_none()
}

pub fn chat_view() -> View {
    let s = store::store();
    let cs = chat_state();

    // Chat-scoped keyboard shortcuts aligned with `GPUI/src/chat.rs` (active only while the Chat
    // section is mounted).
    let list_opts = KeyOptions {
        when: When::NotEditing,
        ..Default::default()
    };
    let nav_opts = KeyOptions {
        when: When::NotEditing,
        repeat: true,
        ..Default::default()
    };
    let always_opts = KeyOptions {
        when: When::Always,
        ..Default::default()
    };
    on_key("mod+n", |_| {
        if !shortcuts::is_help_open() {
            open_new_chat_form();
        }
    });
    on_key("mod+r", |_| {
        if !shortcuts::is_help_open() {
            store::refresh_chat();
        }
    });
    on_key_with("j", nav_opts, |_| {
        if chat_list_ready() {
            move_space_focus(1);
        }
    });
    on_key_with("down", nav_opts, |_| {
        if chat_list_ready() {
            move_space_focus(1);
        }
    });
    on_key_with("k", nav_opts, |_| {
        if chat_list_ready() {
            move_space_focus(-1);
        }
    });
    on_key_with("up", nav_opts, |_| {
        if chat_list_ready() {
            move_space_focus(-1);
        }
    });
    on_key_with("enter", list_opts, |_| {
        if chat_list_ready() {
            open_focused_space();
        }
    });
    on_key_with("o", list_opts, |_| {
        if chat_list_ready() {
            open_focused_space();
        }
    });
    on_key_with("/", list_opts, |_| {
        if chat_list_ready() {
            focus_search();
        }
    });
    on_key_with("mod+f", always_opts, |_| {
        if chat_list_ready() {
            focus_search();
        }
    });
    on_key_with("mod+[", list_opts, |_| {
        if !shortcuts::is_help_open() {
            let _ = handle_back();
        }
    });
    on_key_with("escape", always_opts, |_| {
        if shortcuts::is_help_open() {
            shortcuts::close_help();
            return;
        }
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
            let compact = mailstream_nsh_core::layout::is_compact();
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
