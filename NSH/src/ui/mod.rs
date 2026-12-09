//! Root island shell modeled 1:1 on `GPUI/src/ui/mod.rs`:
//! - Sidebar (or collapsed icon rail) sits directly on the warm window backdrop under macOS
//!   traffic lights — no redundant top mode bar.
//! - Content areas (Mail list, right-side Reader, Chat, Calendar, Settings) float as full-height
//!   rounded islands with 10pt window padding and 10pt gaps.
//! - Responsive compact mode (`window().width < 680pt`) hides the desktop sidebar and overlays
//!   the reader over the list for mobile/narrow windows.

pub mod avatars;
pub mod calendar;
pub mod chat;
pub mod compose;
pub mod invitation;
pub mod list;
pub mod menu;
pub mod reader;
pub mod settings;
pub mod sidebar;
pub mod tags;

use nsh_core::keymap::When;
use nsh_core::{
    desktop::{TitleBarOptions, TitleBarStyle, WindowAttributes},
    element::desktop::current_window,
    prelude::*,
};

use crate::design::{Colors, popover_shadow};
use crate::store::{self, Section};
use crate::swipe::{self, COMPACT_WIDTH};

/// Whether the app runs on a mobile platform (Android / iOS) with edge-to-edge system bars.
pub fn is_mobile() -> bool {
    !os().is_desktop()
}

/// Whether the viewport is narrow enough for single-pane + slide-over drawer layout.
/// On mobile, starts compact even before the first layout resize reports `window().width`.
pub fn is_compact() -> bool {
    let w = window().width.0;
    if w <= 0.0 {
        is_mobile()
    } else {
        w < COMPACT_WIDTH
    }
}

/// Outer corner radius for top-level workspace islands (flush edge-to-edge on compact mobile).
pub fn island_radius() -> Length {
    if is_mobile() && is_compact() {
        px(0.0).into()
    } else {
        px(14.0).into()
    }
}

/// Outer border width for top-level workspace islands (borderless flush on compact mobile).
pub fn island_border() -> AbsoluteLength {
    if is_mobile() && is_compact() {
        px(0.0).into()
    } else {
        px(1.0).into()
    }
}

/// Unified hierarchical back/dismiss handler shared by Android hardware/gesture Back and Escape.
/// Returns `true` when an overlay, subpage, detail pane, or non-root section was closed, and
/// `false` only at the root Mail Inbox so Android can exit/minimize the app naturally.
pub fn handle_back_action() -> bool {
    let st = store::store();
    if tags::is_open() {
        tags::close();
        return true;
    }
    if swipe::is_compact_drawer_open() {
        swipe::close_compact_drawer();
        return true;
    }
    if compose::is_open() && !compose::is_minimized() && compose::handle_escape() {
        return true;
    }
    match st.section.get_untracked() {
        Section::Settings => {
            if settings::handle_back() {
                return true;
            }
            store::close_settings();
            true
        }
        Section::Chat => {
            if chat::handle_back() {
                return true;
            }
            if is_compact() {
                store::select_section(Section::Mail);
                return true;
            }
            false
        }
        Section::Calendar => {
            if calendar::handle_back() {
                return true;
            }
            if is_compact() {
                store::select_section(Section::Mail);
                return true;
            }
            false
        }
        Section::Mail => {
            if st.search_active.get_untracked() || !st.search_query.get_untracked().is_empty() {
                list::blur_search();
                store::clear_search();
                return true;
            }
            if list::clear_selection() {
                return true;
            }
            if st.open_bundle.get_untracked().is_some() {
                store::close_bundle();
                return true;
            }
            if st.selected_id.get_untracked().is_some() {
                store::close_reader();
                return true;
            }
            false
        }
    }
}

pub fn shell() -> impl IntoElement {
    let s = store::store();

    // Native hidden title bar with macOS traffic lights integrated into the sidebar band.
    if os().is_desktop() {
        let mut bar = TitleBarOptions::default();
        bar.style = TitleBarStyle::Hidden;
        bar.height = Some(px(46.0));
        let mut attrs = WindowAttributes::default();
        attrs.title_bar = Some(bar);
        current_window().set(attrs);
    }
    // Keyboard shortcuts matching GPUI / Gmail conventions (`When::NotEditing` never hijacks
    // focused text inputs or web views).
    let nav_opts = KeyOptions {
        when: When::NotEditing,
        repeat: true,
        ..Default::default()
    };
    let mail_opts = KeyOptions {
        when: When::NotEditing,
        ..Default::default()
    };
    let mail_browse_ready = || {
        let st = store::store();
        st.section.get_untracked() == Section::Mail
            && st.compose.get_untracked().is_none()
            && !tags::is_open()
    };

    on_key("cmd+n", |_| store::open_compose_new());
    compose::bind_global_keys();
    on_key("cmd+r", |_| store::refresh_all());
    on_key("cmd+\\", |_| {
        if is_compact() {
            swipe::toggle_compact_drawer();
        } else {
            store::store().sidebar_open.update(|v| *v = !*v);
        }
    });
    on_key("cmd+,", |_| store::select_section(Section::Settings));
    on_key_with("mod+z", mail_opts, move |_| {
        if mail_browse_ready() {
            store::undo_action(None);
        }
    });
    on_key_with("mod+a", mail_opts, move |_| {
        if mail_browse_ready() {
            list::select_all_visible();
        }
    });
    on_key_with("j", nav_opts, move |_| {
        if mail_browse_ready() {
            list::move_focus(1, false);
        }
    });
    on_key_with("down", nav_opts, move |_| {
        if mail_browse_ready() {
            list::move_focus(1, false);
        }
    });
    on_key_with("k", nav_opts, move |_| {
        if mail_browse_ready() {
            list::move_focus(-1, false);
        }
    });
    on_key_with("up", nav_opts, move |_| {
        if mail_browse_ready() {
            list::move_focus(-1, false);
        }
    });
    on_key_with("shift+down", nav_opts, move |_| {
        if mail_browse_ready() {
            list::move_focus(1, true);
        }
    });
    on_key_with("shift+up", nav_opts, move |_| {
        if mail_browse_ready() {
            list::move_focus(-1, true);
        }
    });
    on_key_with("enter", mail_opts, move |_| {
        if mail_browse_ready() {
            list::open_focused();
        }
    });
    on_key_with("o", mail_opts, move |_| {
        if mail_browse_ready() {
            list::open_focused();
        }
    });
    on_key_with("e", mail_opts, move |_| {
        if mail_browse_ready() {
            let ids = list::action_target_ids();
            if !ids.is_empty() {
                list::clear_selection();
                store::archive_many(ids);
            }
        }
    });
    on_key_with("shift+3", mail_opts, move |_| {
        if mail_browse_ready() {
            let ids = list::action_target_ids();
            if !ids.is_empty() {
                list::clear_selection();
                store::trash_many(ids);
            }
        }
    });
    on_key_with("mod+backspace", mail_opts, move |_| {
        if mail_browse_ready() {
            let ids = list::action_target_ids();
            if !ids.is_empty() {
                list::clear_selection();
                store::trash_many(ids);
            }
        }
    });
    on_key_with("s", mail_opts, move |_| {
        if mail_browse_ready() {
            let ids = list::action_target_ids();
            if !ids.is_empty() {
                let all_starred = ids
                    .iter()
                    .filter_map(|id| store::find_conversation(id))
                    .all(|c| c.starred);
                store::set_starred_many(ids, !all_starred);
            }
        }
    });
    on_key_with("u", mail_opts, move |_| {
        if mail_browse_ready() {
            let ids = list::action_target_ids();
            if !ids.is_empty() {
                let any_unread = ids
                    .iter()
                    .filter_map(|id| store::find_conversation(id))
                    .any(|c| c.unread);
                store::set_read_many(ids, any_unread);
            }
        }
    });
    on_key_with("d", mail_opts, move |_| {
        if mail_browse_ready() {
            let ids: Vec<String> = list::action_target_ids()
                .into_iter()
                .filter(|id| {
                    store::find_conversation(id).is_some_and(|c| c.can_mark_waiting())
                })
                .collect();
            if !ids.is_empty() {
                let any_waiting = ids
                    .iter()
                    .filter_map(|id| store::find_conversation(id))
                    .any(|c| c.waiting);
                store::set_waiting_many(ids, !any_waiting);
            }
        }
    });
    on_key_with("l", mail_opts, move |_| {
        if mail_browse_ready() {
            let ids = list::action_target_ids();
            if !ids.is_empty() {
                tags::open_for(ids, None);
            }
        }
    });
    on_key_with("r", mail_opts, move |_| {
        if mail_browse_ready()
            && let Some(id) = list::action_target_ids().into_iter().next()
        {
            store::open_compose_for_conversation(id, store::ReplyMode::Reply);
        }
    });
    on_key_with("a", mail_opts, move |_| {
        if mail_browse_ready()
            && let Some(id) = list::action_target_ids().into_iter().next()
        {
            store::open_compose_for_conversation(id, store::ReplyMode::ReplyAll);
        }
    });
    on_key_with("f", mail_opts, move |_| {
        if mail_browse_ready()
            && let Some(id) = list::action_target_ids().into_iter().next()
        {
            store::open_compose_for_conversation(id, store::ReplyMode::Forward);
        }
    });
    on_key_with("/", mail_opts, move |_| {
        if mail_browse_ready() {
            list::focus_search();
        }
    });
    on_key_with("c", mail_opts, move |_| {
        if mail_browse_ready() {
            store::open_compose_new();
        }
    });
    let always_opts = KeyOptions {
        when: When::Always,
        ..Default::default()
    };
    on_back_press(handle_back_action);
    on_key_with("escape", always_opts, |_| {
        let st = store::store();
        if tags::is_open() {
            tags::close();
        } else if swipe::is_compact_drawer_open() {
            swipe::close_compact_drawer();
        } else if compose::handle_escape() {
            // Handled by active compose column/popover
        } else if st.section.get_untracked() == Section::Settings {
            if !settings::handle_back() && is_compact() {
                store::close_settings();
            }
        } else if st.search_active.get_untracked() || !st.search_query.get_untracked().is_empty() {
            list::blur_search();
            store::clear_search();
        } else if list::clear_selection() {
            // Multi-selection cleared.
        } else if st.open_bundle.get_untracked().is_some() {
            store::close_bundle();
        } else if st.selected_id.get_untracked().is_some() {
            store::close_reader();
        } else {
            list::blur_search();
        }
    });
    view()
        .flex_1()
        .flex_row()
        .bg(move || {
            if is_mobile() && is_compact() {
                match s.section.get() {
                    Section::Mail if s.selected_id.get().is_none() => Colors::tray(),
                    _ => Colors::background(),
                }
            } else {
                Colors::window()
            }
        })
        .relative()
        // Left navigation: full sidebar or collapsed rail (hidden on compact mobile viewports)
        .child(dynamic(move || {
            if is_compact() {
                return None;
            }
            let fold_for_compose =
                compose::is_docked() && window().width.0 > 0.0 && window().width.0 < 1360.0;
            if s.sidebar_open.get() && !fold_for_compose {
                Some(sidebar::sidebar().into_element())
            } else {
                Some(sidebar::rail().into_element())
            }
        }))
        // Full-height workspace: desktop floats rounded islands with 10pt window padding;
        // mobile fills edge-to-edge cleanly inside the system safe area and above the keyboard.
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .pt(move || {
                    let safe = safe_area().top.0;
                    let margin = if is_mobile() && is_compact() { 0.0 } else { 10.0 };
                    px(safe + margin)
                })
                .pb(move || {
                    let bottom = safe_area().bottom.0.max(keyboard_height().0);
                    let margin = if is_mobile() && is_compact() { 0.0 } else { 10.0 };
                    px(bottom + margin)
                })
                .pr(move || {
                    let safe = safe_area().right.0;
                    let margin = if is_mobile() && is_compact() { 0.0 } else { 10.0 };
                    px(safe + margin)
                })
                .pl(move || {
                    let safe = safe_area().left.0;
                    let margin = if is_mobile() && is_compact() {
                        0.0
                    } else if is_compact() {
                        10.0
                    } else {
                        0.0
                    };
                    px(safe + margin)
                })
                .flex_row()
                .child(compose::compose_docked_leading())
                .child(dynamic(move || match s.section.get() {
                    Section::Mail => mail_workspace().into_element(),
                    Section::Chat => chat::chat_view().into_element(),
                    Section::Calendar => calendar::calendar_view().into_element(),
                    Section::Settings => settings::settings_view().into_element(),
                }))
                .child(compose::compose_docked_trailing()),
        )
        .child(swipe::compact_drawer_edge())
        .child(swipe::compact_drawer_overlay(sidebar::sidebar))
        // Floating Tag & Category editor popover
        .child(tags::tag_editor_overlay())
        // Floating / compact Compose sheet & minimized bottom-right capsule
        .child(compose::compose_overlay())
        // Floating Toast banner with Undo
        .child(toast_banner())
}

fn mail_workspace() -> View {
    let s = store::store();
    let mail_width = move || {
        let win_w = window().width.0;
        let total = if win_w > 0.0 { win_w } else { 1240.0 };
        let safe = safe_area();
        let safe_h = safe.left.0 + safe.right.0;
        if is_compact() {
            let margin = if is_mobile() { 0.0 } else { 20.0 };
            (total - safe_h - margin).max(0.0)
        } else {
            let fold_for_compose =
                compose::is_docked() && win_w > 0.0 && win_w < 1360.0;
            let sidebar_w = if s.sidebar_open.get() && !fold_for_compose { 220.0 } else { 68.0 };
            let compose_w = if compose::is_docked() {
                compose::compose_store().width.get() + 10.0
            } else {
                0.0
            };
            (total - safe_h - sidebar_w - compose_w - 10.0).max(0.0)
        }
    };

    // Tracks whether the open reader is actively being swiped/dismissed so wide split mode expands
    // the underlying Inbox immediately (one single layout pass, zero per-frame reflow) while the
    // reader glides off at 120Hz on the GPU.
    let reader_swipe_active = signal(false);
    effect(move || {
        let _ = s.selected_id.get();
        reader_swipe_active.set(false);
    });

    view()
        .flex_1()
        .min_w(px(0.0))
        .relative()
        .overflow_hidden()
        // Inbox list stays mounted continuously underneath the reader:
        // - Single-column (no thread open) or compact or while reader is being swiped/dismissed:
        //   fills full `mail_width()` so swiping the reader away reveals the live full-width inbox
        //   immediately with zero blank gap and zero snap-jump on close.
        // - Wide two-pane at rest: takes `split_list_width(mail_width())` beside the reader.
        .child(
            view()
                .absolute()
                .top(px(0.0))
                .bottom(px(0.0))
                .left(px(0.0))
                .w(move || {
                    let total = mail_width();
                    if s.selected_id.get().is_none() || is_compact() || reader_swipe_active.get() {
                        Length::from(px(total))
                    } else {
                        Length::from(px(list::split_list_width(total)))
                    }
                })
                .child(list::mail_list_island()),
        )
        // Draggable split handle between list and reader (wide mode at rest only, matching GPUI).
        .child(dynamic(move || {
            if s.selected_id.get().is_none() || is_compact() || reader_swipe_active.get() {
                return None;
            }
            Some(
                list::split_handle(mail_width)
                    .absolute()
                    .top(px(0.0))
                    .bottom(px(0.0))
                    .left(move || px(list::split_list_width(mail_width())))
                    .into_element(),
            )
        }))
        // Reading pane island layered above the list so sliding right or left reveals the live
        // full-width Inbox underneath at 120Hz with zero reflow of either pane during the gesture.
        .child(dynamic(move || {
            if s.selected_id.get().is_none() {
                return None;
            }
            let compact = is_compact();
            let on_progress = move |progress: swipe::SwipeProgress| {
                let active = !matches!(progress, swipe::SwipeProgress::Idle);
                if reader_swipe_active.get_untracked() != active {
                    reader_swipe_active.set(active);
                }
            };
            if compact {
                Some(
                    swipe::swipe_back_page_with_progress(
                        "reader-swipe",
                        || true,
                        || window().width.0.max(360.0),
                        true,
                        on_progress,
                        store::close_reader,
                        reader::reader_island(),
                    )
                    .absolute()
                    .inset_0()
                    .into_element(),
                )
            } else {
                Some(
                    view()
                        .absolute()
                        .top(px(0.0))
                        .bottom(px(0.0))
                        .left(move || {
                            px(list::split_list_width(mail_width()) + list::SPLIT_GAP)
                        })
                        .w(move || {
                            let total = mail_width();
                            let lw = list::split_list_width(total);
                            px((total - lw - list::SPLIT_GAP).max(0.0))
                        })
                        .child(swipe::swipe_back_page_with_progress(
                            "reader-swipe",
                            || true,
                            move || {
                                let total = mail_width();
                                let lw = list::split_list_width(total);
                                (total - lw - list::SPLIT_GAP).max(380.0)
                            },
                            false,
                            on_progress,
                            store::close_reader,
                            reader::reader_island(),
                        ))
                        .into_element(),
                )
            }
        }))
}

fn toast_banner() -> impl IntoElement {
    let s = store::store();

    dynamic(move || {
        let notice = s.toast.get()?;
        let undo_step = notice.undo;
        Some(
            view()
                .absolute()
                .bottom(move || px(20.0 + safe_area().bottom.0.max(keyboard_height().0)))
                .left(px(0.0))
                .right(px(0.0))
                .items_center()
                .pointer_events(PointerEvents::BoxNone)
                .child(
                    view()
                        .px(px(16.0))
                        .py(px(10.0))
                        .rounded(px(12.0))
                        .bg(if notice.is_error {
                            Colors::danger()
                        } else {
                            Colors::toast()
                        })
                        .shadow(popover_shadow())
                        .flex_row()
                        .items_center()
                        .gap(px(12.0))
                        .test_id("toast-banner")
                        .child(
                            text(notice.message)
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if notice.is_error {
                                    Colors::on_accent()
                                } else {
                                    Colors::on_toast()
                                }),
                        )
                        .when_some(undo_step, |v, step| {
                            v.child(
                                view()
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
                                    .cursor(Cursor::Pointer)
                                    .hover(|st| st.opacity(0.8))
                                    .on_press(move || store::undo_action(Some(step)))
                                    .child(
                                        text("Undo")
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(Colors::toast_action()),
                                    ),
                            )
                        }),
                ),
        )
    })
}
