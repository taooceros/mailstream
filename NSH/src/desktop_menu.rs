//! Native macOS (and desktop) application menu bar wired via NSH's `set_application_menu`,
//! aligned with `GPUI/src/lib.rs::menus()` and extended with `Mailbox` navigation.
//!
//! Menu structure (unified with `GPUI/src/lib.rs::menus()` and AppKit `AppDelegate.swift`):
//! - **Mailstream**: About, Check for Updates… (published macOS bundles only, `updates`),
//!   Settings… (`⌘,`), Hide / Hide Others / Show All, Quit (`⌘Q`)
//! - **File**: New Message (`⌘N`), New Chat (`⌥⌘N`), Close Draft / Conversation / Window (`⌘W`)
//! - **Edit**: Undo, Redo, Cut, Copy, Paste, Select All, Find… (`⌘F`)
//! - **View**: Show/Hide Sidebar (`⌃⌘S` on macOS, `Ctrl+\` elsewhere), Back (`⌘[`), Mail (`⌘1`),
//!   Chat (`⌘2`), Calendar (`⌘3`), Settings (`⌘4`), Show Frame Rate (`⌥⌘P`), Full Screen
//! - **Mailbox**: Get New Mail (`⇧⌘N`), Re-tag All Mail (`⇧⌘T`), Inbox / Starred / Drafts / Sent /
//!   Archive / Trash
//! - **Message**: Reply (`⌘R`), Reply All (`⇧⌘R`), Forward (`⇧⌘F`), Mark as Read/Unread (`⇧⌘U`),
//!   Star/Unstar (`⇧⌘L`), Waiting on You (`⇧⌘D`), Tag… (`⇧⌘G`), Archive (`⌃⌘A` on macOS,
//!   `Ctrl+Shift+E` elsewhere), Move to Inbox (`⇧⌘I`), Move to Trash (`⌘⌫`)
//! - **Window**: Minimize, Zoom, Close
//! - **Help**: Keyboard Shortcuts (`⌘/` / `?`)
//!
//! Only modifier-keyed shortcuts are assigned to native menu items, and `Message` items carry
//! `When::NotEditing` plus reactive text-focus guards so single-letter Gmail shortcuts and
//! editing shortcuts (`⌘⌫`, `⌘A`, `⌘Z`) never hijack focused text fields or WebViews.

use nsh_core::desktop::MenuRole;
use nsh_core::element::desktop::{MenuItem, set_application_menu};
use nsh_core::keymap::When;
use nsh_core::prelude::*;

use crate::engine::MailboxRole;
use crate::store::{self, MailboxTarget, ReplyMode, Section};
use crate::ui::{self, calendar, chat, compose, list, shortcuts};
use crate::updates;

#[derive(Clone, Copy, PartialEq, Eq)]
struct MenuState {
    section: Section,
    sidebar_open: bool,
    fps_on: bool,
    close_label: Option<&'static str>,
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
            let compose_active = compose::is_open() && !compose::is_minimized();
            let editing_input = store::is_editing_mail_input_tracked();
            let help_open = shortcuts::is_help_open_tracked();
            let close_label = ui::in_app_close_label_tracked();

            let in_mail = section == Section::Mail;
            let targets = if in_mail {
                list::action_target_ids_tracked()
            } else {
                Vec::new()
            };
            let has_message =
                in_mail && !compose_active && !editing_input && !help_open && !targets.is_empty();
            let can_go_back = help_open
                || match section {
                    Section::Mail => {
                        selected_id.is_some() || open_bundle.is_some() || search_active
                    }
                    Section::Chat => chat::can_close_tracked(),
                    Section::Calendar => calendar::can_close_tracked(),
                    Section::Settings => true,
                };

            let target_convs: Vec<_> = targets
                .iter()
                .filter_map(|id| store::find_conversation(id))
                .collect();
            let read_label = if target_convs.is_empty() {
                "Mark as Read/Unread"
            } else if target_convs.iter().any(|c| c.unread) {
                "Mark as Read"
            } else {
                "Mark as Unread"
            };
            let star_label = if target_convs.is_empty() {
                "Star/Unstar"
            } else if target_convs.iter().all(|c| c.starred) {
                "Unstar"
            } else {
                "Star"
            };
            let waiting_label = if target_convs.iter().any(|c| c.waiting) {
                "Resolve Waiting on You"
            } else {
                "Waiting on You"
            };
            let can_waiting = target_convs.is_empty()
                || target_convs
                    .iter()
                    .any(|c| c.waiting || c.can_mark_waiting());
            let can_archive = target_convs.is_empty() || target_convs.iter().any(|c| c.can_archive());
            let can_restore = target_convs.iter().any(|c| c.can_restore());

            MenuState {
                section,
                sidebar_open,
                fps_on,
                close_label,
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
                close_label,
                has_message,
                can_go_back,
                read_label,
                star_label,
                waiting_label,
                can_waiting,
                can_archive,
                can_restore,
            } = menu_state.get();

            let sidebar_key = shortcuts::sidebar_menu_shortcut();
            let archive_key = shortcuts::archive_menu_shortcut();

            let menus = vec![
                // 1. Mailstream (App menu)
                MenuItem::submenu(
                    "Mailstream",
                    [MenuItem::role(MenuRole::About).label("About Mailstream")]
                        .into_iter()
                        .chain(updates::enabled().then(|| {
                            MenuItem::new("Check for Updates…").on_select(updates::check_now)
                        }))
                        .chain([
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
                        ]),
                ),
                // 2. File
                MenuItem::submenu(
                    "File",
                    [
                        MenuItem::new("New Message")
                            .shortcut("mod+n")
                            .on_select(store::open_compose_new),
                        MenuItem::new("New Chat")
                            .shortcut("mod+alt+n")
                            .on_select(|| {
                                store::select_section(Section::Chat);
                                store::open_new_chat_picker();
                            }),
                        MenuItem::separator(),
                        if let Some(label) = close_label {
                            MenuItem::new(label)
                                .shortcut("mod+w")
                                .on_select(|| {
                                    let _ = ui::handle_close_in_app();
                                })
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
                            .on_select(ui::focus_active_search),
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
                        .shortcut(sidebar_key)
                        .checked(sidebar_open)
                        .on_select(ui::toggle_sidebar),
                        MenuItem::new("Back")
                            .shortcut("mod+[")
                            .shortcut_when(When::NotEditing)
                            .disabled(!can_go_back)
                            .on_select(ui::go_back),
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
                            .shortcut("mod+alt+p")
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
                            .shortcut("mod+shift+n")
                            .on_select(ui::refresh_active_section),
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
                            .shortcut("mod+r")
                            .shortcut_when(When::NotEditing)
                            .disabled(!has_message)
                            .on_select(|| {
                                if ui::mail_browse_ready() {
                                    ui::reply_active(ReplyMode::Reply);
                                }
                            }),
                        MenuItem::new("Reply All")
                            .shortcut("mod+shift+r")
                            .shortcut_when(When::NotEditing)
                            .disabled(!has_message)
                            .on_select(|| {
                                if ui::mail_browse_ready() {
                                    ui::reply_active(ReplyMode::ReplyAll);
                                }
                            }),
                        MenuItem::new("Forward")
                            .shortcut("mod+shift+f")
                            .shortcut_when(When::NotEditing)
                            .disabled(!has_message)
                            .on_select(|| {
                                if ui::mail_browse_ready() {
                                    ui::reply_active(ReplyMode::Forward);
                                }
                            }),
                        MenuItem::separator(),
                        MenuItem::new(read_label)
                            .shortcut("mod+shift+u")
                            .shortcut_when(When::NotEditing)
                            .disabled(!has_message)
                            .on_select(|| {
                                if ui::mail_browse_ready() {
                                    ui::toggle_read_active();
                                }
                            }),
                        MenuItem::new(star_label)
                            .shortcut("mod+shift+l")
                            .shortcut_when(When::NotEditing)
                            .disabled(!has_message)
                            .on_select(|| {
                                if ui::mail_browse_ready() {
                                    ui::toggle_star_active();
                                }
                            }),
                        MenuItem::new(waiting_label)
                            .shortcut("mod+shift+d")
                            .shortcut_when(When::NotEditing)
                            .disabled(!has_message || !can_waiting)
                            .on_select(|| {
                                if ui::mail_browse_ready() {
                                    ui::toggle_waiting_active();
                                }
                            }),
                        MenuItem::new("Tag…")
                            .shortcut("mod+shift+g")
                            .shortcut_when(When::NotEditing)
                            .disabled(!has_message)
                            .on_select(|| {
                                if ui::mail_browse_ready() {
                                    ui::tag_active();
                                }
                            }),
                        MenuItem::separator(),
                        MenuItem::new("Archive")
                            .shortcut(archive_key)
                            .shortcut_when(When::NotEditing)
                            .disabled(!has_message || !can_archive)
                            .on_select(|| {
                                if ui::mail_browse_ready() {
                                    ui::archive_active();
                                }
                            }),
                        MenuItem::new("Move to Inbox")
                            .shortcut("mod+shift+i")
                            .shortcut_when(When::NotEditing)
                            .disabled(!has_message || !can_restore)
                            .on_select(|| {
                                if ui::mail_browse_ready() {
                                    ui::restore_active();
                                }
                            }),
                        MenuItem::new("Move to Trash")
                            .shortcut("mod+backspace")
                            .shortcut_when(When::NotEditing)
                            .disabled(!has_message)
                            .on_select(|| {
                                if ui::mail_browse_ready() {
                                    ui::trash_active();
                                }
                            }),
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
                // 8. Help
                MenuItem::submenu(
                    "Help",
                    [MenuItem::new("Keyboard Shortcuts")
                        .shortcut("mod+/")
                        .on_select(shortcuts::toggle_help)],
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
