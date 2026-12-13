//! Native macOS (and desktop) application menu bar wired via NSH's `set_application_menu`,
//! aligned with `GPUI/src/lib.rs::menus()` and extended with `Mailbox` navigation.
//!
//! Menu structure:
//! - **Mailstream**: About, Settings… (`⌘,`), Hide / Hide Others / Show All, Quit (`⌘Q`)
//! - **File**: New Message (`⌘N`), New Chat (`⇧⌘N`), Close Draft / Close Window (`⌘W`)
//! - **Edit**: Undo, Redo, Cut, Copy, Paste, Select All, Find… (`⌘F`)
//! - **View**: Show/Hide Sidebar (`⌘\`), Back (`⌘[`), Mail (`⌘1`), Chat (`⌘2`), Calendar (`⌘3`),
//!   Settings (`⌘4`), Show Frame Rate (`⇧⌘P`), Full Screen
//! - **Mailbox**: Get New Mail (`⌘R`), Re-tag All Mail (`⇧⌘T`), Inbox / Starred / Drafts / Sent /
//!   Archive / Trash
//! - **Message**: Reply (`⇧⌘R`), Reply All (`⌥⌘R`), Forward (`⇧⌘F`), Mark as Read/Unread (`⇧⌘U`),
//!   Star/Unstar (`⇧⌘L`), Waiting on You (`⇧⌘D`), Tag… (`⇧⌘G`), Archive (`⇧⌘E`), Move to Inbox
//!   (`⇧⌘I`), Move to Trash (`⌘⌫`)
//! - **Window**: Minimize, Zoom, Close
//!
//! Only modifier-keyed shortcuts are assigned to native `NSMenuItem`s so single-letter Gmail
//! shortcuts (`e`, `r`, `s`, `u`, `d`, `l`, `c`, `/`) continue to run via `When::NotEditing`
//! keymaps without ever hijacking text fields or WebViews.

use nsh_core::desktop::MenuRole;
use nsh_core::element::desktop::{MenuItem, set_application_menu};
use nsh_core::prelude::*;

use crate::engine::MailboxRole;
use crate::store::{self, MailboxTarget, ReplyMode, Section};
use crate::swipe::{self, COMPACT_WIDTH};
use crate::ui::{compose, list, tags};

#[derive(Clone, Copy, PartialEq, Eq)]
struct MenuState {
    section: Section,
    sidebar_open: bool,
    fps_on: bool,
    compose_open: bool,
    has_message: bool,
    can_go_back: bool,
    read_label: &'static str,
    star_label: &'static str,
    waiting_label: &'static str,
    can_waiting: bool,
    can_archive: bool,
    can_restore: bool,
}

/// Installs the reactive native desktop application menu bar under the root owner.
pub fn install() {
    let s = store::store();
    let owner = s.root_owner;
    owner.run(|| {
        // Memoize the derived menu state so switching between conversations with identical
        // read/star/waiting/archive flags never rebuilds the native NSMenu bar.
        let menu_state = computed(move || {
            let section = s.section.get();
            let sidebar_open = s.sidebar_open.get();
            let fps_on = s.fps_on.get();
            let selected_id = s.selected_id.get();
            let open_bundle = s.open_bundle.get();
            let search_active = s.search_active.get();
            let compose_open = compose::is_open();

            let in_mail = section == Section::Mail;
            let has_message = in_mail && selected_id.is_some();
            let can_go_back =
                in_mail && (selected_id.is_some() || open_bundle.is_some() || search_active);

            let selected_conv = selected_id
                .as_deref()
                .and_then(store::find_conversation);
            let read_label = match selected_conv.as_ref() {
                Some(c) if c.unread => "Mark as Read",
                Some(_) => "Mark as Unread",
                None => "Mark as Read/Unread",
            };
            let star_label = match selected_conv.as_ref() {
                Some(c) if c.starred => "Unstar",
                Some(_) => "Star",
                None => "Star/Unstar",
            };
            let waiting_label = match selected_conv.as_ref() {
                Some(c) if c.waiting => "Resolve Waiting on You",
                _ => "Waiting on You",
            };
            let can_waiting = selected_conv
                .as_ref()
                .is_none_or(|c| c.waiting || c.can_mark_waiting());
            let can_archive = selected_conv
                .as_ref()
                .is_none_or(|c| c.can_archive());
            let can_restore = selected_conv
                .as_ref()
                .is_some_and(|c| c.can_restore());

            MenuState {
                section,
                sidebar_open,
                fps_on,
                compose_open,
                has_message,
                can_go_back,
                read_label,
                star_label,
                waiting_label,
                can_waiting,
                can_archive,
                can_restore,
            }
        });

        effect(move || {
            let MenuState {
                section,
                sidebar_open,
                fps_on,
                compose_open,
                has_message,
                can_go_back,
                read_label,
                star_label,
                waiting_label,
                can_waiting,
                can_archive,
                can_restore,
            } = menu_state.get();

            let menus = vec![
                // 1. Mailstream (App menu)
                MenuItem::submenu(
                    "Mailstream",
                    [
                        MenuItem::role(MenuRole::About).label("About Mailstream"),
                        MenuItem::separator(),
                        MenuItem::new("Settings…")
                            .shortcut("mod+,")
                            .on_select(|| store::select_section(Section::Settings)),
                        MenuItem::separator(),
                        MenuItem::role(MenuRole::Hide).label("Hide Mailstream"),
                        MenuItem::role(MenuRole::HideOthers),
                        MenuItem::role(MenuRole::ShowAll),
                        MenuItem::separator(),
                        MenuItem::role(MenuRole::Quit).label("Quit Mailstream"),
                    ],
                ),
                // 2. File
                MenuItem::submenu(
                    "File",
                    [
                        MenuItem::new("New Message")
                            .shortcut("mod+n")
                            .on_select(store::open_compose_new),
                        MenuItem::new("New Chat")
                            .shortcut("mod+shift+n")
                            .on_select(|| {
                                store::select_section(Section::Chat);
                                store::open_new_chat_picker();
                            }),
                        MenuItem::separator(),
                        if compose_open {
                            MenuItem::new("Close Draft")
                                .shortcut("mod+w")
                                .on_select(compose::request_close_active)
                        } else {
                            MenuItem::role(MenuRole::Close).label("Close Window")
                        },
                    ],
                ),
                // 3. Edit
                MenuItem::submenu(
                    "Edit",
                    [
                        MenuItem::role(MenuRole::Undo),
                        MenuItem::role(MenuRole::Redo),
                        MenuItem::separator(),
                        MenuItem::role(MenuRole::Cut),
                        MenuItem::role(MenuRole::Copy),
                        MenuItem::role(MenuRole::Paste),
                        MenuItem::role(MenuRole::SelectAll),
                        MenuItem::separator(),
                        MenuItem::new("Find…")
                            .shortcut("mod+f")
                            .on_select(|| {
                                store::select_section(Section::Mail);
                                list::focus_search();
                            }),
                    ],
                ),
                // 4. View
                MenuItem::submenu(
                    "View",
                    [
                        MenuItem::new(if sidebar_open {
                            "Hide Sidebar"
                        } else {
                            "Show Sidebar"
                        })
                        .shortcut("mod+\\")
                        .checked(sidebar_open)
                        .on_select(|| {
                            let compact =
                                window().width.0 > 0.0 && window().width.0 < COMPACT_WIDTH;
                            if compact {
                                swipe::toggle_compact_drawer();
                            } else {
                                store::store().sidebar_open.update(|v| *v = !*v);
                            }
                        }),
                        MenuItem::new("Back")
                            .shortcut("mod+[")
                            .disabled(!can_go_back)
                            .on_select(go_back),
                        MenuItem::separator(),
                        MenuItem::new("Mail")
                            .shortcut("mod+1")
                            .checked(section == Section::Mail)
                            .on_select(|| store::select_section(Section::Mail)),
                        MenuItem::new("Chat")
                            .shortcut("mod+2")
                            .checked(section == Section::Chat)
                            .on_select(|| store::select_section(Section::Chat)),
                        MenuItem::new("Calendar")
                            .shortcut("mod+3")
                            .checked(section == Section::Calendar)
                            .on_select(|| store::select_section(Section::Calendar)),
                        MenuItem::new("Settings")
                            .shortcut("mod+4")
                            .checked(section == Section::Settings)
                            .on_select(|| store::select_section(Section::Settings)),
                        MenuItem::separator(),
                        MenuItem::new("Show Frame Rate")
                            .shortcut("mod+shift+p")
                            .checked(fps_on)
                            .on_select(store::toggle_fps),
                        MenuItem::separator(),
                        MenuItem::role(MenuRole::ToggleFullScreen),
                    ],
                ),
                // 5. Mailbox
                MenuItem::submenu(
                    "Mailbox",
                    [
                        MenuItem::new("Get New Mail")
                            .shortcut("mod+r")
                            .on_select(store::refresh_all),
                        MenuItem::new("Re-tag All Mail")
                            .shortcut("mod+shift+t")
                            .on_select(store::retag_all),
                        MenuItem::separator(),
                        mailbox_item("Inbox", MailboxRole::Inbox, "mod+alt+1"),
                        mailbox_item("Starred", MailboxRole::Starred, "mod+alt+2"),
                        mailbox_item("Drafts", MailboxRole::Drafts, "mod+alt+3"),
                        mailbox_item("Sent", MailboxRole::Sent, "mod+alt+4"),
                        mailbox_item("Archive", MailboxRole::Archive, "mod+alt+5"),
                        mailbox_item("Trash", MailboxRole::Trash, "mod+alt+6"),
                    ],
                ),
                // 6. Message
                MenuItem::submenu(
                    "Message",
                    [
                        MenuItem::new("Reply")
                            .shortcut("mod+shift+r")
                            .disabled(!has_message)
                            .on_select(|| reply_active(ReplyMode::Reply)),
                        MenuItem::new("Reply All")
                            .shortcut("mod+alt+r")
                            .disabled(!has_message)
                            .on_select(|| reply_active(ReplyMode::ReplyAll)),
                        MenuItem::new("Forward")
                            .shortcut("mod+shift+f")
                            .disabled(!has_message)
                            .on_select(|| reply_active(ReplyMode::Forward)),
                        MenuItem::separator(),
                        MenuItem::new(read_label)
                            .shortcut("mod+shift+u")
                            .disabled(!has_message)
                            .on_select(toggle_read_active),
                        MenuItem::new(star_label)
                            .shortcut("mod+shift+l")
                            .disabled(!has_message)
                            .on_select(toggle_star_active),
                        MenuItem::new(waiting_label)
                            .shortcut("mod+shift+d")
                            .disabled(!has_message || !can_waiting)
                            .on_select(toggle_waiting_active),
                        MenuItem::new("Tag…")
                            .shortcut("mod+shift+g")
                            .disabled(!has_message)
                            .on_select(tag_active),
                        MenuItem::separator(),
                        MenuItem::new("Archive")
                            .shortcut("mod+shift+e")
                            .disabled(!has_message || !can_archive)
                            .on_select(archive_active),
                        MenuItem::new("Move to Inbox")
                            .shortcut("mod+shift+i")
                            .disabled(!has_message || !can_restore)
                            .on_select(restore_active),
                        MenuItem::new("Move to Trash")
                            .shortcut("mod+backspace")
                            .disabled(!has_message)
                            .on_select(trash_active),
                    ],
                ),
                // 7. Window
                MenuItem::submenu(
                    "Window",
                    [
                        MenuItem::role(MenuRole::Minimize),
                        MenuItem::role(MenuRole::Zoom),
                        MenuItem::separator(),
                        MenuItem::role(MenuRole::Close),
                    ],
                ),
            ];

            set_application_menu(Some(menus));
        });
    });
}

fn mailbox_item(label: &'static str, role: MailboxRole, shortcut: &'static str) -> MenuItem {
    MenuItem::new(label)
        .shortcut(shortcut)
        .on_select(move || store::select_mailbox(MailboxTarget::Unified(role)))
}

fn go_back() {
    let st = store::store();
    if st.selected_id.get_untracked().is_some() {
        store::close_reader();
    } else if st.open_bundle.get_untracked().is_some() {
        store::close_bundle();
    } else if st.search_active.get_untracked() || !st.search_query.get_untracked().is_empty() {
        list::blur_search();
        store::clear_search();
    }
}

fn reply_active(mode: ReplyMode) {
    if let Some(id) = list::action_target_ids().into_iter().next() {
        store::open_compose_for_conversation(id, mode);
    }
}

fn toggle_read_active() {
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

fn toggle_star_active() {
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

fn toggle_waiting_active() {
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

fn tag_active() {
    let ids = list::action_target_ids();
    if !ids.is_empty() {
        tags::open_for(ids, None);
    }
}

fn archive_active() {
    let ids = list::action_target_ids();
    if !ids.is_empty() {
        list::clear_selection();
        store::archive_many(ids);
    }
}

fn restore_active() {
    let ids = list::action_target_ids();
    if !ids.is_empty() {
        list::clear_selection();
        store::restore_many(ids);
    }
}

fn trash_active() {
    let ids = list::action_target_ids();
    if !ids.is_empty() {
        list::clear_selection();
        store::trash_many(ids);
    }
}
