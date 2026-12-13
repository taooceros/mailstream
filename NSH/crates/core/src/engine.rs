//! Process-global bridge to Mailstream's Rust engine (`FFI/` -> `Engine/`).
//!
//! `Mailstream` methods return executor-agnostic futures backed by the engine's own tokio runtime,
//! so NSH's `spawn(async move { ... })` awaits them directly on the engine thread without extra
//! executors or thread hops. Engine push events arrive through [`subscribe_events`] over an
//! unbounded `futures_channel::mpsc` channel.

use std::sync::{Arc, LazyLock};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
pub use mailstream::{
    Account, Address, Attachment, AutoReadEntry, AutoReadLog, AutoReadReason, Avatar,
    BatchFailure, BatchResult, CalendarAgenda, CalendarItem, CalendarPerson, Category, Change,
    ChatAccount, ChatAttachment, ChatBlock, ChatBlockKind, ChatMessage, ChatRun, ChatRunEntry,
    ChatSpace, ChatSpaceKind, ChatSpaces, ChatSpan, ChatStyle, ChatThread, ChatUser, Conversation,
    DeviceSyncStatus, Draft, Event, EventListener, InlineParts, InvitationStatus, ListQuery,
    Listing, MailError, MailWebView, Mailbox, MailboxRole, Mailstream, MeetingInvitation, Message,
    NewChat, NewMail, NotificationItem, OAuthClientInfo, Person, Provider, RemoteContent,
    ReplyOverrides, SettingEntry, SettingValue, Settings, Status, SyncCloud, SyncDevice, SyncMail,
    SyncScope, SyncTicket, TaggingStatus, Thread,
};

static ENGINE: LazyLock<Arc<Mailstream>> = LazyLock::new(Mailstream::new);

/// The process's shared Mailstream engine (started once on first use).
pub fn engine() -> &'static Mailstream {
    &ENGINE
}

struct ChannelListener {
    tx: UnboundedSender<Change>,
}

impl EventListener for ChannelListener {
    fn on_event(&self, change: Change) {
        let _ = self.tx.send(change);
    }
}

/// Subscribes to live engine change events (`mail`, `chat`, `calendar`, `settings`, `accounts`, …)
/// as an async stream consumable inside `nsh_core::prelude::spawn`.
pub fn subscribe_events() -> UnboundedReceiver<Change> {
    let (tx, rx) = unbounded_channel();
    engine().subscribe_any_thread(Arc::new(ChannelListener { tx }));
    rx
}

/// Readable display title for a mailbox role (matching GPUI's `RoleExt`).
pub fn role_label(role: MailboxRole) -> &'static str {
    match role {
        MailboxRole::Junk => "Junk",
        other => other.title(),
    }
}

/// Smart Inbox bundle title.
pub fn category_label(category: Category) -> &'static str {
    match category {
        Category::People => "People",
        Category::Notification => "Notifications",
        Category::Newsletter => "Newsletters",
        Category::Invitation => "Invitations",
    }
}

/// Primary sender label for a conversation row.
pub fn conversation_sender(conv: &Conversation) -> String {
    if conv.from_me {
        if !conv.peers.is_empty() {
            return conv
                .peers
                .iter()
                .map(Address::display_name)
                .collect::<Vec<_>>()
                .join(", ");
        }
        let others: Vec<&str> = conv
            .participants
            .iter()
            .map(String::as_str)
            .filter(|p| *p != "me")
            .collect();
        if !others.is_empty() {
            return others.join(", ");
        }
        return "me".to_owned();
    }
    if !conv.participants.is_empty() {
        return conv.participants.join(", ");
    }
    match &conv.from {
        Some(from) => from.display_name().to_owned(),
        None => "(unknown)".to_owned(),
    }
}
