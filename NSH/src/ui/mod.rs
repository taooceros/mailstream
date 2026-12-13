//! Root island shell modeled 1:1 on `GPUI/src/ui/mod.rs`:
//! - Sidebar (or collapsed icon rail) sits directly on the warm window backdrop under macOS
//!   traffic lights — no redundant top mode bar.
//! - Content areas (Mail list, right-side Reader, Chat, Calendar, Settings) float as full-height
//!   rounded islands with 10pt window padding and 10pt gaps.
//! - Responsive compact mode (`window().width < 680pt`) hides the desktop sidebar and overlays
//!   the reader over the list for mobile/narrow windows.

pub use mailstream_nsh_calendar as calendar;
pub use mailstream_nsh_chat as chat;
pub use mailstream_nsh_compose as compose;
pub use mailstream_nsh_core::{avatars, glass, invitation, layout::*, shortcuts, tags};
pub use mailstream_nsh_mail::{list, menu, sidebar};
pub use mailstream_nsh_reader as reader;
pub use mailstream_nsh_settings as settings;
use nsh_core::keymap::When;
use nsh_core::{
    desktop::{TitleBarOptions, TitleBarStyle, WindowAttributes},
    element::desktop::current_window,
    prelude::*,
};

use crate::design::{Colors, popover_shadow};
use crate::engine::MailboxRole;
use crate::store::{self, MailboxTarget, ReplyMode, Section};
use crate::swipe;

/// Whether Mail list/reader shortcuts may fire right now (no active compose, modal, or inline text
/// field). Shared by the root keymap and `desktop_menu.rs`.
pub(crate) fn mail_browse_ready() -> bool {
    let st = store::store();
    st.section.get_untracked() == Section::Mail
        && st.compose.get_untracked().is_none()
        && !(compose::is_open_untracked() && !compose::is_minimized_untracked())
        && !store::is_editing_mail_input()
        && !menu::is_open()
        && !tags::is_open()
        && !shortcuts::is_help_open()
}

pub(crate) fn toggle_sidebar() {
    if is_compact() {
        swipe::toggle_compact_drawer();
    } else {
        store::store().sidebar_open.update(|v| *v = !*v);
    }
}

pub(crate) fn refresh_active_section() {
    match store::store().section.get_untracked() {
        Section::Chat => store::refresh_chat(),
        Section::Calendar => store::refresh_calendar(),
        Section::Mail | Section::Settings => store::refresh_all(),
    }
}

pub(crate) fn focus_active_search() {
    if shortcuts::is_help_open() {
        shortcuts::close_help();
    }
    match store::store().section.get_untracked() {
        Section::Chat => chat::focus_search(),
        Section::Mail => list::focus_search(),
        Section::Calendar | Section::Settings => {
            store::select_section(Section::Mail);
            list::focus_search();
        }
    }
}

pub(crate) fn go_back() {
    if shortcuts::is_help_open() {
        shortcuts::close_help();
        return;
    }
    if menu::is_open() {
        menu::close();
        return;
    }
    if tags::is_open() {
        tags::close();
        return;
    }
    let st = store::store();
    match st.section.get_untracked() {
        Section::Mail => {
            if st.selected_id.get_untracked().is_some() {
                store::close_reader();
            } else if st.open_bundle.get_untracked().is_some() {
                store::close_bundle();
            } else if st.search_active.get_untracked() || !st.search_query.get_untracked().is_empty()
            {
                list::blur_search();
                store::clear_search();
            }
        }
        Section::Chat => {
            let _ = chat::handle_back();
        }
        Section::Calendar => {
            let _ = calendar::handle_back();
        }
        Section::Settings => {
            if !settings::handle_back() {
                store::close_settings();
            }
        }
    }
}

/// Reactive label for the in-app `mod+w` target (`None` when `mod+w` should close the window).
pub(crate) fn in_app_close_label_tracked() -> Option<&'static str> {
    if shortcuts::is_help_open_tracked() {
        return Some("Close Shortcuts");
    }
    if compose::is_open() && !compose::is_minimized() {
        return Some("Close Draft");
    }
    let s = store::store();
    match s.section.get() {
        Section::Settings => Some("Close Settings"),
        Section::Chat => chat::can_close_tracked().then_some("Close Chat"),
        Section::Calendar => calendar::can_close_tracked().then_some("Close Event"),
        Section::Mail => s.selected_id.with(Option::is_some).then_some("Close Conversation"),
    }
}

/// Closes the active overlay, compose draft, Settings, Chat space, Calendar event, or Mail reader
/// (`mod+w`, matching GPUI MS-69). Returns `false` only when nothing in-app is open.
pub(crate) fn handle_close_in_app() -> bool {
    if shortcuts::is_help_open() {
        shortcuts::close_help();
        return true;
    }
    if compose::is_open_untracked() && !compose::is_minimized_untracked() {
        compose::request_close_active();
        return true;
    }
    let st = store::store();
    match st.section.get_untracked() {
        Section::Settings => {
            if !settings::handle_back() {
                store::close_settings();
            }
            true
        }
        Section::Chat => chat::handle_close(),
        Section::Calendar => calendar::handle_close(),
        Section::Mail => {
            if reader::blur_quick_reply() && !st.quick_reply.with_untracked(|q| q.trim().is_empty())
            {
                return true;
            }
            if st.selected_id.get_untracked().is_some() {
                store::close_reader();
                true
            } else {
                false
            }
        }
    }
}

pub(crate) fn reply_active(mode: ReplyMode) {
    if let Some(id) = list::action_target_ids().into_iter().next() {
        store::open_compose_for_conversation(id, mode);
    }
}

pub(crate) fn toggle_read_active() {
    let ids = list::action_target_ids();
    if ids.is_empty() {
        return;
    }
    let any_unread = ids
        .iter()
        .filter_map(|id| store::find_conversation(id))
        .any(|c| c.unread);
    store::set_read_many(ids, any_unread);
}

pub(crate) fn toggle_star_active() {
    let ids = list::action_target_ids();
    if ids.is_empty() {
        return;
    }
    let all_starred = ids
        .iter()
        .filter_map(|id| store::find_conversation(id))
        .all(|c| c.starred);
    store::set_starred_many(ids, !all_starred);
}

pub(crate) fn toggle_waiting_active() {
    let ids: Vec<String> = list::action_target_ids()
        .into_iter()
        .filter(|id| {
            store::find_conversation(id).is_some_and(|c| c.waiting || c.can_mark_waiting())
        })
        .collect();
    if ids.is_empty() {
        return;
    }
    let any_waiting = ids
        .iter()
        .filter_map(|id| store::find_conversation(id))
        .any(|c| c.waiting);
    let target_ids: Vec<String> = if any_waiting {
        ids.into_iter()
            .filter(|id| store::find_conversation(id).is_some_and(|c| c.waiting))
            .collect()
    } else {
        ids
    };
    store::set_waiting_many(target_ids, !any_waiting);
}

pub(crate) fn tag_active() {
    let ids = list::action_target_ids();
    if !ids.is_empty() {
        tags::open_for(ids, None);
    }
}

pub(crate) fn archive_active() {
    let ids: Vec<String> = list::action_target_ids()
        .into_iter()
        .filter(|id| store::find_conversation(id).is_none_or(|c| c.can_archive()))
        .collect();
    if !ids.is_empty() {
        list::clear_selection();
        store::archive_many(ids);
    }
}

pub(crate) fn restore_active() {
    let ids: Vec<String> = list::action_target_ids()
        .into_iter()
        .filter(|id| store::find_conversation(id).is_some_and(|c| c.can_restore()))
        .collect();
    if !ids.is_empty() {
        list::clear_selection();
        store::restore_many(ids);
    }
}

pub(crate) fn trash_active() {
    let ids = list::action_target_ids();
    if !ids.is_empty() {
        list::clear_selection();
        store::trash_many(ids);
    }
}

/// Unified hierarchical back/dismiss handler shared by Android hardware/gesture Back and Escape.
/// Returns `true` when an overlay, subpage, detail pane, or non-root section was closed, and
/// `false` only at the root Mail Inbox so Android can exit/minimize the app naturally.
pub fn handle_back_action() -> bool {
    let st = store::store();
    if shortcuts::is_help_open() {
        shortcuts::close_help();
        return true;
    }
    if menu::is_open() {
        menu::close();
        return true;
    }
    if tags::is_open() {
        tags::close();
        return true;
    }
    if swipe::is_compact_drawer_open() {
        swipe::close_compact_drawer();
        return true;
    }
    if compose::is_open_untracked() && !compose::is_minimized_untracked() && compose::handle_escape()
    {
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
            if reader::blur_quick_reply() {
                return true;
            }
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
    compose::register_hooks();
    let s = store::store();
    // Native hidden title bar with macOS traffic lights integrated into the sidebar band, over the
    // window's material (Liquid Glass on macOS 26, `glass.rs`).
    if os().is_desktop() {
        let mut bar = TitleBarOptions::default();
        bar.style = TitleBarStyle::Hidden;
        bar.height = Some(px(46.0));
        let mut attrs = WindowAttributes::default();
        attrs.title_bar = Some(bar);
        glass::configure_window(&mut attrs);
        current_window().set(attrs);
    }
    // Unified Mailstream keyboard shortcuts aligned with GPUI, AppKit, and Gmail conventions.
    // Single-key and Mail actions use `When::NotEditing` plus `mail_browse_ready()` so they never
    // hijack focused text inputs, compose drafts, search boxes, quick reply, or web views.
    let nav_opts = KeyOptions {
        when: When::NotEditing,
        repeat: true,
        ..Default::default()
    };
    let mail_opts = KeyOptions {
        when: When::NotEditing,
        ..Default::default()
    };
    let always_opts = KeyOptions {
        when: When::Always,
        ..Default::default()
    };

    // Global & view navigation shortcuts (cross-platform `mod+` = ⌘ on macOS, Ctrl elsewhere).
    on_key("mod+n", |_| store::open_compose_new());
    on_key("mod+alt+n", |_| {
        store::select_section(Section::Chat);
        store::open_new_chat_picker();
    });
    compose::bind_global_keys();
    on_key("mod+shift+n", |_| refresh_active_section());
    on_key("mod+shift+t", |_| store::retag_all());
    on_key("mod+\\", |_| toggle_sidebar());
    if shortcuts::is_apple_os() {
        on_key("ctrl+cmd+s", |_| toggle_sidebar());
    }
    on_key("mod+,", |_| store::select_section(Section::Settings));
    on_key("mod+1", |_| store::select_section(Section::Mail));
    on_key("mod+2", |_| store::select_section(Section::Chat));
    on_key("mod+3", |_| store::select_section(Section::Calendar));
    on_key("mod+4", |_| store::select_section(Section::Settings));
    on_key("mod+alt+1", |_| {
        store::select_mailbox(MailboxTarget::Unified(MailboxRole::Inbox))
    });
    on_key("mod+alt+2", |_| {
        store::select_mailbox(MailboxTarget::Unified(MailboxRole::Starred))
    });
    on_key("mod+alt+3", |_| {
        store::select_mailbox(MailboxTarget::Unified(MailboxRole::Drafts))
    });
    on_key("mod+alt+4", |_| {
        store::select_mailbox(MailboxTarget::Unified(MailboxRole::Sent))
    });
    on_key("mod+alt+5", |_| {
        store::select_mailbox(MailboxTarget::Unified(MailboxRole::Archive))
    });
    on_key("mod+alt+6", |_| {
        store::select_mailbox(MailboxTarget::Unified(MailboxRole::Trash))
    });
    on_key("mod+alt+p", |_| store::toggle_fps());
    on_key_with("mod+/", always_opts, |_| shortcuts::toggle_help());
    on_key_with("shift+/", mail_opts, |_| {
        if !compose::is_open_untracked() || compose::is_minimized_untracked() {
            shortcuts::toggle_help();
        }
    });
    on_key_with("mod+f", always_opts, |_| {
        if !compose::is_open_untracked() || compose::is_minimized_untracked() {
            focus_active_search();
        }
    });
    on_key_with("mod+[", mail_opts, |_| {
        if !store::is_editing_mail_input() {
            go_back();
        }
    });

    // Mail navigation & multi-selection shortcuts
    on_key_with("mod+z", mail_opts, |_| {
        if mail_browse_ready() {
            store::undo_action(None);
        }
    });
    on_key_with("mod+a", mail_opts, |_| {
        if reader::select_all_active_blitz() {
            return;
        }
        if mail_browse_ready() {
            list::select_all_visible();
        }
    });
    on_key_with("j", nav_opts, |_| {
        if mail_browse_ready() {
            list::move_focus(1, false);
        }
    });
    on_key_with("down", nav_opts, |_| {
        if mail_browse_ready() {
            list::move_focus(1, false);
        }
    });
    on_key_with("k", nav_opts, |_| {
        if mail_browse_ready() {
            list::move_focus(-1, false);
        }
    });
    on_key_with("up", nav_opts, |_| {
        if mail_browse_ready() {
            list::move_focus(-1, false);
        }
    });
    on_key_with("shift+down", nav_opts, |_| {
        if mail_browse_ready() {
            list::move_focus(1, true);
        }
    });
    on_key_with("shift+up", nav_opts, |_| {
        if mail_browse_ready() {
            list::move_focus(-1, true);
        }
    });
    on_key_with("enter", mail_opts, |_| {
        if mail_browse_ready() {
            list::open_focused();
        }
    });
    on_key_with("space", mail_opts, |_| {
        if mail_browse_ready() {
            list::open_focused();
        }
    });
    on_key_with("o", mail_opts, |_| {
        if mail_browse_ready() {
            list::open_focused();
        }
    });

    // Mail conversation action shortcuts (single-key Gmail + AppKit/GPUI modifier equivalents)
    on_key_with("e", mail_opts, |_| {
        if mail_browse_ready() {
            archive_active();
        }
    });
    on_key_with("mod+shift+e", mail_opts, |_| {
        if mail_browse_ready() {
            archive_active();
        }
    });
    if shortcuts::is_apple_os() {
        on_key_with("ctrl+cmd+a", mail_opts, |_| {
            if mail_browse_ready() {
                archive_active();
            }
        });
    }
    on_key_with("mod+shift+i", mail_opts, |_| {
        if mail_browse_ready() {
            restore_active();
        }
    });
    on_key_with("shift+3", mail_opts, |_| {
        if mail_browse_ready() {
            trash_active();
        }
    });
    on_key_with("mod+backspace", mail_opts, |_| {
        if mail_browse_ready() {
            trash_active();
        }
    });
    on_key_with("mod+delete", mail_opts, |_| {
        if mail_browse_ready() {
            trash_active();
        }
    });
    on_key_with("s", mail_opts, |_| {
        if mail_browse_ready() {
            toggle_star_active();
        }
    });
    on_key_with("mod+shift+l", mail_opts, |_| {
        if mail_browse_ready() {
            toggle_star_active();
        }
    });
    on_key_with("u", mail_opts, |_| {
        if mail_browse_ready() {
            toggle_read_active();
        }
    });
    on_key_with("mod+shift+u", mail_opts, |_| {
        if mail_browse_ready() {
            toggle_read_active();
        }
    });
    on_key_with("d", mail_opts, |_| {
        if mail_browse_ready() {
            toggle_waiting_active();
        }
    });
    on_key_with("mod+shift+d", mail_opts, |_| {
        if mail_browse_ready() {
            toggle_waiting_active();
        }
    });
    on_key_with("l", mail_opts, |_| {
        if mail_browse_ready() {
            tag_active();
        }
    });
    on_key_with("mod+shift+g", mail_opts, |_| {
        if mail_browse_ready() {
            tag_active();
        }
    });
    on_key_with("r", mail_opts, |_| {
        if mail_browse_ready() {
            reply_active(ReplyMode::Reply);
        }
    });
    on_key_with("mod+r", mail_opts, |_| {
        if mail_browse_ready() {
            reply_active(ReplyMode::Reply);
        }
    });
    on_key_with("a", mail_opts, |_| {
        if mail_browse_ready() {
            reply_active(ReplyMode::ReplyAll);
        }
    });
    on_key_with("mod+shift+r", mail_opts, |_| {
        if mail_browse_ready() {
            reply_active(ReplyMode::ReplyAll);
        }
    });
    on_key_with("f", mail_opts, |_| {
        if mail_browse_ready() {
            reply_active(ReplyMode::Forward);
        }
    });
    on_key_with("mod+shift+f", mail_opts, |_| {
        if mail_browse_ready() {
            reply_active(ReplyMode::Forward);
        }
    });
    on_key_with("/", mail_opts, |_| {
        if mail_browse_ready() {
            list::focus_search();
        }
    });
    on_key_with("c", mail_opts, |_| {
        if mail_browse_ready() {
            store::open_compose_new();
        }
    });
    on_back_press(handle_back_action);
    on_key_with("escape", always_opts, |_| {
        let st = store::store();
        if shortcuts::is_help_open() {
            shortcuts::close_help();
        } else if menu::is_open() {
            menu::close();
        } else if tags::is_open() {
            tags::close();
        } else if swipe::is_compact_drawer_open() {
            swipe::close_compact_drawer();
        } else if compose::handle_escape() {
            // Handled by active compose column/popover
        } else if st.section.get_untracked() == Section::Settings {
            if !settings::handle_back() {
                store::close_settings();
            }
        } else if reader::blur_quick_reply() {
            // Quick Reply unfocused; next Escape closes the reader.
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
                    Section::Mail if s.selected_id.with(Option::is_none) => Colors::tray(),
                    _ => Colors::background(),
                }
            } else {
                glass::window_fill()
            }
        })
        .relative()
        // The window's Liquid Glass under everything else (macOS 26).
        .when_some(glass::window_glass(), |shell, glass| shell.child(glass))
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
        // Mobile / Android long-press secondary menu sheet & popover
        .child(menu::context_menu_overlay())
        // Floating Tag & Category editor popover
        .child(tags::tag_editor_overlay())
        // Floating / compact Compose sheet & minimized bottom-right capsule
        .child(compose::compose_overlay())
        // Floating Toast banner with Undo
        .child(toast_banner())
        // Keyboard Shortcuts reference overlay (`?` / `mod+/`)
        .child(shortcuts::shortcuts_help_overlay())
        // Bind `mod+w` only while an in-app pane/draft/overlay is open so root `mod+w` still
        // closes the window via `MenuRole::Close` (matching GPUI MS-69).
        .child(dynamic(move || {
            if in_app_close_label_tracked().is_some() {
                on_key_with("mod+w", always_opts, |_| {
                    let _ = handle_close_in_app();
                });
            }
            None::<View>
        }))
        // Bind `mod+c` only while a Blitz HTML body holds an active text selection so native
        // selectable text (headers, plain-text messages, chat) keeps its default platform Copy
        // shortcut and macOS Edit -> Copy validation accurately tracks Blitz selection (MS-514).
        .child(dynamic(move || {
            if s.blitz_has_selection.get() {
                on_key_with("mod+c", mail_opts, move |_| {
                    let _ = reader::copy_active_selection();
                });
            }
            None::<View>
        }))
        // Floating Performance Monitor HUD on Windows (macOS uses nsh-platform-macos native HUD)
        .child(windows_perf_hud())
}


#[cfg(not(target_os = "windows"))]
fn windows_perf_hud() -> impl IntoElement {
    view()
}

#[cfg(target_os = "windows")]
fn windows_perf_hud() -> impl IntoElement {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::Instant;

    #[derive(Clone, Default, PartialEq)]
    struct PerfStats {
        fps: f32,
        p50_ms: f32,
        p99_ms: f32,
        over_pct: f32,
        samples: usize,
    }

    struct Sampler {
        running: bool,
        last_frame: Option<Instant>,
        window_start: Instant,
        gaps_ms: Vec<f32>,
    }

    let s = store::store();
    let stats = signal(PerfStats::default());
    let expanded = signal(true);
    let sampler = Rc::new(RefCell::new(Sampler {
        running: false,
        last_frame: None,
        window_start: Instant::now(),
        gaps_ms: Vec::with_capacity(180),
    }));

    fn tick(sampler: Rc<RefCell<Sampler>>, stats: Signal<PerfStats>) {
        request_animation_frame(move |_| {
            if !store::store().fps_on.get_untracked() {
                let mut sm = sampler.borrow_mut();
                sm.running = false;
                sm.last_frame = None;
                sm.gaps_ms.clear();
                return;
            }
            let now = Instant::now();
            let publish = {
                let mut sm = sampler.borrow_mut();
                if let Some(prev) = sm.last_frame {
                    let dt = (now - prev).as_secs_f32() * 1000.0;
                    if dt > 0.1 && dt < 2000.0 {
                        sm.gaps_ms.push(dt);
                    }
                }
                sm.last_frame = Some(now);
                let elapsed = (now - sm.window_start).as_secs_f32();
                if elapsed >= 0.5 && !sm.gaps_ms.is_empty() {
                    let mut sorted = sm.gaps_ms.clone();
                    sorted.sort_by(|a, b| a.total_cmp(b));
                    let n = sorted.len();
                    let p50 = sorted[n / 2];
                    let p99 = sorted[((n - 1) * 99) / 100];
                    let over = sorted.iter().filter(|&&g| g > 16.7).count();
                    let out = PerfStats {
                        fps: n as f32 / elapsed,
                        p50_ms: p50,
                        p99_ms: p99,
                        over_pct: (over as f32 / n as f32) * 100.0,
                        samples: n,
                    };
                    sm.gaps_ms.clear();
                    sm.window_start = now;
                    Some(out)
                } else {
                    None
                }
            };
            if let Some(out) = publish {
                stats.set(out);
            }
            tick(sampler, stats);
        });
    }

    let sampler_eff = sampler.clone();
    effect(move || {
        if s.fps_on.get() {
            let should_start = {
                let mut sm = sampler_eff.borrow_mut();
                if !sm.running {
                    sm.running = true;
                    sm.last_frame = None;
                    sm.window_start = Instant::now();
                    sm.gaps_ms.clear();
                    true
                } else {
                    false
                }
            };
            if should_start {
                tick(sampler_eff.clone(), stats);
            }
        }
    });

    view()
        .absolute()
        .top(px(46.0))
        .right(px(16.0))
        .child(dynamic(move || {
            if !s.fps_on.get() {
                return None;
            }
            let st = stats.get();
            let is_exp = expanded.get();
            let summary = if st.samples == 0 {
                "FPS --".to_owned()
            } else if is_exp {
                format!(
                    "{:.0} fps  ·  p50 {:.1}ms  ·  p99 {:.1}ms  ·  >16ms {:.0}%",
                    st.fps, st.p50_ms, st.p99_ms, st.over_pct
                )
            } else {
                format!("{:.0} fps", st.fps)
            };
            let dot_color = if st.samples == 0 {
                Colors::muted()
            } else if st.p99_ms <= 12.5 {
                Colors::success()
            } else if st.p99_ms <= 20.0 {
                Colors::waiting()
            } else {
                Colors::danger()
            };
            Some(
                view()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(999.0))
                    .bg(Colors::toast())
                    .border(px(1.0))
                    .border_color(Colors::line())
                    .shadow(popover_shadow())
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .cursor(Cursor::Pointer)
                    .test_id("windows-perf-hud")
                    .on_press(move || expanded.update(|v| *v = !*v))
                    .child(
                        view()
                            .w(px(7.0))
                            .h(px(7.0))
                            .rounded_full()
                            .bg(dot_color),
                    )
                    .child(
                        text(summary)
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(Colors::on_toast()),
                    )
                    .into_element(),
            )
        }))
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
    let has_reader = computed(move || s.selected_id.with(Option::is_some));
    let reader_swipe_active = signal(false);
    effect(move || {
        let _ = has_reader.get();
        if reader_swipe_active.get_untracked() {
            reader_swipe_active.set(false);
        }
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
                    if !has_reader.get() || is_compact() || reader_swipe_active.get() {
                        Length::from(px(total))
                    } else {
                        Length::from(px(list::split_list_width(total)))
                    }
                })
                .child(list::mail_list_island()),
        )
        // Draggable split handle between list and reader (wide mode at rest only, matching GPUI).
        .child(dynamic(move || {
            if !has_reader.get() || is_compact() || reader_swipe_active.get() {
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
            if !has_reader.get() {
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
