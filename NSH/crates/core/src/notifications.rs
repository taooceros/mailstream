//! macOS & desktop system notification bridge for Mailstream NSH, aligned with
//! `GPUI/src/notifications.rs`.
//!
//! Subscribes to the engine's `on_new_mail` and `on_new_chat` live push streams, applies the
//! shared `notifications.*` settings and persistent deduplication (`notified.json`) via the
//! engine, delivers native OS notifications through NSH's `show_notification`, keeps the Dock
//! unread badge in sync, and activates the main window and navigates directly to the target
//! conversation or chat space when a notification is clicked.

use std::cell::RefCell;

use nsh_core::element::desktop::WindowRef;
use nsh_core::notifications::{Notification, NotificationPermission};
use nsh_core::prelude::*;
use tokio::sync::mpsc::unbounded_channel;

use crate::engine::{self, MailboxRole, NewChat, NewMail};
use crate::store::{self, Section};

#[derive(Clone)]
struct NotificationState {
    started: Signal<bool>,
    permission: Signal<NotificationPermission>,
    main_window: Signal<Option<WindowRef>>,
}

impl Default for NotificationState {
    fn default() -> Self {
        Self {
            started: signal(false),
            permission: signal(NotificationPermission::Default),
            main_window: signal(None),
        }
    }
}

fn state() -> NotificationState {
    global::<NotificationState>().get_untracked()
}

/// Attaches the primary user [`WindowRef`] so notification clicks can bring the window forward
/// and check whether it is already active.
pub fn attach_window(win: WindowRef) {
    state().main_window.set(Some(win));
}

/// Current OS notification permission as a reactive signal (for Settings → Notifications).
pub fn permission() -> NotificationPermission {
    state().permission.get()
}

/// Queries the current OS notification permission without prompting the user.
pub fn refresh_permission() {
    store::spawn_app(async move {
        let perm = notification_permission().await;
        state().permission.set(perm);
    });
}

/// Explicitly asks macOS / the OS for notification permission and updates the Settings indicator.
pub fn request_permission() {
    store::spawn_app(async move {
        let perm = request_notification_permission().await;
        state().permission.set(perm);
    });
}

enum Incoming {
    Mail(NewMail),
    Chat(NewChat),
}

fn is_shots_mode() -> bool {
    #[cfg(any(feature = "seed", test))]
    {
        mailstream_engine::shots::running()
    }
    #[cfg(not(any(feature = "seed", test)))]
    {
        false
    }
}

fn main_window_focused() -> bool {
    state()
        .main_window
        .with_untracked(|w| w.as_ref().and_then(WindowRef::state).is_some_and(|st| st.focused))
}

fn activate_main_window() {
    if let Some(win) = state().main_window.get_untracked() {
        win.show();
        win.focus();
    }
}

/// Starts OS notification delivery, press routing, and Dock badge synchronization (idempotent per
/// NSH surface).
pub fn start() {
    let ns = state();
    if ns.started.get_untracked() {
        return;
    }
    ns.started.set(true);

    refresh_permission();

    // Listen for clicks on delivered OS notifications (including launches triggered by a press).
    store::spawn_app(async move {
        loop {
            let pressed_id = next_notification_press().await;
            if pressed_id.is_empty() {
                break;
            }
            handle_notification_press(&pressed_id);
        }
    });

    if is_shots_mode() {
        return;
    }

    // Keep the macOS Dock badge synchronized with the unified Inbox unread count.
    let s = store::store();
    let owner = s.root_owner;
    owner.run(|| {
        let last_badge = RefCell::new(None::<u32>);
        effect(move || {
            let unread = store::unified_badge(MailboxRole::Inbox);
            let mut prev = last_badge.borrow_mut();
            if *prev != Some(unread) {
                *prev = Some(unread);
                set_badge(unread);
            }
        });
    });

    // Subscribe to engine new-mail and new-chat streams.
    let (tx, mut rx) = unbounded_channel::<Incoming>();
    let tx_mail = tx.clone();
    engine::engine().on_new_mail(move |mail| {
        let _ = tx_mail.send(Incoming::Mail(mail));
    });
    engine::engine().on_new_chat(move |chat| {
        let _ = tx.send(Incoming::Chat(chat));
    });

    store::spawn_app(async move {
        while let Some(incoming) = rx.recv().await {
            handle_incoming(incoming).await;
        }
    });
}

async fn ensure_permission() -> bool {
    let current = notification_permission().await;
    state().permission.set(current);
    match current {
        NotificationPermission::Granted => true,
        NotificationPermission::Default => {
            let asked = request_notification_permission().await;
            state().permission.set(asked);
            asked == NotificationPermission::Granted
        }
        NotificationPermission::Denied | NotificationPermission::Unavailable => false,
    }
}

async fn handle_incoming(incoming: Incoming) {
    let eng = engine::engine();
    let window_active = main_window_focused();
    let s = store::store();

    match incoming {
        Incoming::Mail(mail) => {
            let Some(item) = eng.format_mail_notification(&mail) else {
                return;
            };
            let viewing = window_active
                && s.section.get_untracked() == Section::Mail
                && s.selected_id.get_untracked().as_deref() == Some(mail.conversation_id.as_str());
            if viewing {
                // Record as seen so a later background wake never re-notifies it.
                let _ = eng.claim_notification(&item.dedup_id);
                return;
            }
            if !eng.claim_notification(&item.dedup_id) {
                return;
            }
            if !ensure_permission().await {
                return;
            }
            let _ = show_notification(Notification::new(item.tag, item.title, item.body)).await;
        }
        Incoming::Chat(chat) => {
            let Some(item) = eng.format_chat_notification(&chat) else {
                return;
            };
            let viewing = window_active
                && s.section.get_untracked() == Section::Chat
                && s.active_chat
                    .with_untracked(|active| active.as_ref() == Some(&(chat.account.clone(), chat.space.clone())));
            if viewing {
                let _ = eng.claim_notification(&item.dedup_id);
                return;
            }
            if !eng.claim_notification(&item.dedup_id) {
                return;
            }
            if !ensure_permission().await {
                return;
            }
            let _ = show_notification(Notification::new(item.tag, item.title, item.body)).await;
        }
    }
}

/// Parsed destination from an engine notification tag (`mail:<id>` or `chat:<account>\n<space>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotificationRoute {
    Mail { conversation_id: String },
    Chat { account: String, space: String },
}

impl NotificationRoute {
    pub fn parse(tag: &str) -> Option<Self> {
        if let Some(conv_id) = tag.strip_prefix("mail:") {
            if conv_id.is_empty() {
                return None;
            }
            return Some(Self::Mail {
                conversation_id: conv_id.to_owned(),
            });
        }
        if let Some(rest) = tag.strip_prefix("chat:")
            && let Some((account, space)) = rest.split_once('\n')
            && !account.is_empty()
            && !space.is_empty()
        {
            return Some(Self::Chat {
                account: account.to_owned(),
                space: space.to_owned(),
            });
        }
        None
    }
}

/// Parses a notification tag (`mail:<conversation_id>` or `chat:<account>\n<space>`), activates
/// the main window, and navigates directly to the corresponding conversation or chat space.
///
/// Returns `true` when the tag matched a known Mailstream notification route.
pub fn handle_notification_press(tag: &str) -> bool {
    let Some(route) = NotificationRoute::parse(tag) else {
        return false;
    };
    activate_main_window();
    match route {
        NotificationRoute::Mail { conversation_id } => {
            store::open_notification_mail(conversation_id);
        }
        NotificationRoute::Chat { account, space } => {
            store::open_notification_chat(account, space);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::NotificationRoute;

    #[test]
    fn parses_mail_and_chat_notification_tags() {
        assert_eq!(
            NotificationRoute::parse("mail:c-design-42"),
            Some(NotificationRoute::Mail {
                conversation_id: "c-design-42".to_owned()
            })
        );
        assert_eq!(
            NotificationRoute::parse("chat:sam@example.com\nspaces/nsh-design"),
            Some(NotificationRoute::Chat {
                account: "sam@example.com".to_owned(),
                space: "spaces/nsh-design".to_owned()
            })
        );
        assert_eq!(NotificationRoute::parse("mail:"), None);
        assert_eq!(NotificationRoute::parse("chat:sam@example.com"), None);
        assert_eq!(NotificationRoute::parse("chat:\nspaces/a"), None);
        assert_eq!(NotificationRoute::parse("unknown:123"), None);
    }
}
