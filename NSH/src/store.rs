//! Reactive application store built on NSH's fine-grained signals (`global::<AppStore>()`).
//!
//! Each NSH surface (and each headless `cargo test`) receives its own `AppStore` instance.
//! All reads are tracked at signal granularity; mutations update signals optimistically and
//! synchronize asynchronously with `mailstream::Mailstream`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use nsh_core::file_dialog::SaveDialog;
use nsh_core::prelude::*;

use crate::engine::{
    self, Account, CalendarAgenda, CalendarItem, Category, ChatSpaces, ChatThread, ChatUser,
    Conversation, Event, InvitationStatus, ListQuery, Mailbox, MailboxRole, Message, RemoteContent,
    SettingEntry, SettingValue, Settings, Status, Thread,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Mail,
    Chat,
    Calendar,
    Settings,
}

/// Which mailbox is currently selected in the Mail section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MailboxTarget {
    Unified(MailboxRole),
    AccountFolder {
        account: String,
        mailbox_id: String,
        name: String,
        role: MailboxRole,
    },
}

impl MailboxTarget {
    pub fn title(&self) -> String {
        match self {
            Self::Unified(role) => engine::role_label(*role).to_owned(),
            Self::AccountFolder { name, .. } => name.clone(),
        }
    }

    pub fn is_inbox(&self) -> bool {
        matches!(
            self,
            Self::Unified(MailboxRole::Inbox)
                | Self::AccountFolder {
                    role: MailboxRole::Inbox,
                    ..
                }
        )
    }

    pub fn to_query(&self, cached: bool) -> ListQuery {
        match self {
            Self::Unified(MailboxRole::Starred) => ListQuery {
                starred: true,
                limit: 60,
                cached,
                ..Default::default()
            },
            Self::Unified(MailboxRole::Inbox) => ListQuery {
                mailboxes: vec!["inbox".to_owned()],
                limit: 60,
                cached,
                ..Default::default()
            },
            Self::Unified(role) => ListQuery {
                mailboxes: vec![role_query_name(*role).to_owned()],
                limit: 60,
                cached,
                ..Default::default()
            },
            Self::AccountFolder {
                account,
                mailbox_id,
                ..
            } => ListQuery {
                account: Some(account.clone()),
                mailboxes: vec![mailbox_id.clone()],
                limit: 60,
                cached,
                ..Default::default()
            },
        }
    }
}

fn role_query_name(role: MailboxRole) -> &'static str {
    match role {
        MailboxRole::Inbox => "inbox",
        MailboxRole::Starred => "starred",
        MailboxRole::Sent => "sent",
        MailboxRole::Drafts => "drafts",
        MailboxRole::Archive => "archive",
        MailboxRole::All => "all",
        MailboxRole::Trash => "trash",
        MailboxRole::Junk => "junk",
        MailboxRole::Important => "important",
        MailboxRole::Other => "inbox",
    }
}

/// Virtualized row in the main conversation list.
#[derive(Clone, Debug, PartialEq)]
pub enum MailListRow {
    SectionHeader {
        key: String,
        title: String,
        count: usize,
        waiting: bool,
    },
    Bundle {
        category: Category,
        count: usize,
        unread: usize,
        senders: String,
        latest_when: String,
    },
    Conversation(Conversation),
}

impl MailListRow {
    pub fn key(&self) -> String {
        match self {
            Self::SectionHeader { key, .. } => format!("hdr:{key}"),
            Self::Bundle { category, .. } => format!("bundle:{category:?}"),
            Self::Conversation(c) => format!("conv:{}", c.id),
        }
    }
}

/// Active compose / reply / forward modal state.
#[derive(Clone, Debug, PartialEq)]
pub struct ComposeDraft {
    pub title: String,
    pub from: String,
    pub to: String,
    pub cc: String,
    pub subject: String,
    pub body: String,
    pub reply_id: Option<String>,
    pub reply_all: bool,
    pub forward_id: Option<String>,
    pub sending: bool,
    pub error: Option<String>,
}

/// Ephemeral toast banner with optional Undo step.
#[derive(Clone, Debug, PartialEq)]
pub struct ToastNotice {
    pub id: u64,
    pub message: String,
    pub undo: Option<u64>,
    pub is_error: bool,
}

/// Cached calendar state for one message's meeting invitation card.
#[derive(Clone, Debug, PartialEq)]
pub struct InvitationCardState {
    pub conversation: String,
    pub status: Option<InvitationStatus>,
    pub sending: Option<&'static str>,
    pub error: Option<String>,
    pub reading: bool,
    pub again: bool,
}

/// Appearance preference displayed in Settings & toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppearanceChoice {
    System,
    Light,
    Dark,
}

/// Application state stored per NSH surface via `global::<AppStore>()`.
#[derive(Clone)]
pub struct AppStore {
    pub booted: Signal<bool>,
    pub root_owner: Owner,
    pub section: Signal<Section>,
    pub sidebar_open: Signal<bool>,
    pub mailbox: Signal<MailboxTarget>,
    pub open_bundle: Signal<Option<Category>>,

    pub accounts: Signal<Vec<Account>>,
    pub mailboxes: Signal<HashMap<String, Vec<Mailbox>>>,
    pub status: Signal<Option<Status>>,

    pub conversations: Signal<Vec<Conversation>>,
    pub loading_list: Signal<bool>,
    pub list_error: Signal<Option<String>>,

    pub search_query: Signal<String>,
    pub search_active: Signal<bool>,
    pub search_results: Signal<Vec<Conversation>>,

    pub selected_id: Signal<Option<String>>,
    pub hovered_id: Signal<Option<String>>,
    pub active_thread: Signal<Option<Thread>>,
    pub loading_thread: Signal<bool>,
    pub thread_error: Signal<Option<String>>,
    pub quick_reply: Signal<String>,
    pub remote_content: Signal<HashMap<String, RemoteContent>>,
    pub remote_loaded: Signal<HashSet<String>>,
    pub remote_blocked_msgs: Signal<HashSet<String>>,
    pub unfolded_messages: Signal<HashMap<String, bool>>,
    pub headers_open: Signal<HashSet<String>>,
    pub quotes_open: Signal<HashSet<String>>,
    pub invitations: Signal<HashMap<String, InvitationCardState>>,
    pub compose: Signal<Option<ComposeDraft>>,
    pub toast: Signal<Option<ToastNotice>>,
    pub toast_seq: Signal<u64>,

    // Chat
    pub chat_spaces: Signal<Option<ChatSpaces>>,
    pub active_chat: Signal<Option<(String, String)>>,
    pub chat_thread: Signal<Option<ChatThread>>,
    pub chat_draft: Signal<String>,
    pub new_chat_open: Signal<bool>,
    pub chat_people: Signal<Vec<ChatUser>>,
    pub new_chat_query: Signal<String>,

    // Calendar
    pub calendar: Signal<Option<CalendarAgenda>>,
    pub selected_event_id: Signal<Option<String>>,

    // Settings & chrome
    pub settings: Signal<Option<Settings>>,
    pub appearance: Signal<AppearanceChoice>,
    pub fps_on: Signal<bool>,
}

impl Default for AppStore {
    fn default() -> Self {
        Self {
            booted: signal(false),
            root_owner: Owner::current(),
            section: signal(Section::Mail),
            sidebar_open: signal(true),
            mailbox: signal(MailboxTarget::Unified(MailboxRole::Inbox)),
            open_bundle: signal(None),

            accounts: signal(Vec::new()),
            mailboxes: signal(HashMap::new()),
            status: signal(None),

            conversations: signal(Vec::new()),
            loading_list: signal(true),
            list_error: signal(None),

            search_query: signal(String::new()),
            search_active: signal(false),
            search_results: signal(Vec::new()),

            selected_id: signal(None),
            hovered_id: signal(None),
            active_thread: signal(None),
            loading_thread: signal(false),
            thread_error: signal(None),
            quick_reply: signal(String::new()),
            remote_content: signal(HashMap::new()),
            remote_loaded: signal(HashSet::new()),
            remote_blocked_msgs: signal(HashSet::new()),
            unfolded_messages: signal(HashMap::new()),
            headers_open: signal(HashSet::new()),
            quotes_open: signal(HashSet::new()),
            invitations: signal(HashMap::new()),
            compose: signal(None),
            toast: signal(None),
            toast_seq: signal(0),

            chat_spaces: signal(None),
            active_chat: signal(None),
            chat_thread: signal(None),
            chat_draft: signal(String::new()),
            new_chat_open: signal(false),
            chat_people: signal(Vec::new()),
            new_chat_query: signal(String::new()),

            calendar: signal(None),
            selected_event_id: signal(None),

            settings: signal(None),
            appearance: signal(AppearanceChoice::System),
            fps_on: signal(false),
        }
    }
}

pub fn store() -> AppStore {
    global::<AppStore>().get_untracked()
}

/// Spawns an engine/store async task under the root `App` owner so re-rendering or recycling a
/// list row or closing a button/popover never cancels in-flight Mailstream engine requests.
pub fn spawn_app(fut: impl Future<Output = ()> + 'static) {
    let owner = store().root_owner;
    owner.run(|| {
        spawn(fut);
    });
}

/// Starts the engine bridge and triggers initial cached loads (called once on App mount).
pub fn bootstrap() {
    let s = store();
    if s.booted.get_untracked() {
        return;
    }
    s.booted.set(true);

    // Subscribe to live engine change events.
    let mut rx = engine::subscribe_events();
    spawn_app(async move {
        while let Some(change) = rx.recv().await {
            match change.event {
                Event::Conversations | Event::Mailboxes | Event::Previews | Event::Tags => {
                    reload_mail_list(true);
                    load_mailboxes();
                    if let Some(id) = store().selected_id.get_untracked() {
                        load_thread_silent(id);
                    }
                }
                Event::Sync => {
                    load_status();
                    reload_mail_list(true);
                    load_mailboxes();
                    if let Some(id) = store().selected_id.get_untracked() {
                        load_thread_silent(id);
                    }
                }
                Event::Problems => {
                    load_status();
                }
                Event::Accounts => {
                    load_accounts();
                    load_mailboxes();
                    load_status();
                    reload_mail_list(true);
                    load_calendar();
                }
                Event::Chat => {
                    load_chat_spaces();
                }
                Event::ChatMessages => {
                    if let Some((account, space)) = store().active_chat.get_untracked() {
                        load_chat_messages(account, space);
                    }
                }
                Event::Calendar => {
                    load_calendar();
                    refresh_invitations();
                }
                Event::Settings => {
                    load_settings();
                    if let Some(id) = store().selected_id.get_untracked() {
                        check_remote(id);
                    }
                }
                _ => {}
            }
        }
    });

    load_accounts();
    load_mailboxes();
    load_status();
    reload_mail_list(true);
    load_chat_spaces();
    load_calendar();
    load_settings();
}

pub fn load_accounts() {
    spawn_app(async move {
        if let Ok(accounts) = engine::engine().accounts().await {
            store().accounts.set(accounts);
        }
    });
}

pub fn load_status() {
    spawn_app(async move {
        if let Ok(status) = engine::engine().status().await {
            store().status.set(Some(status));
        }
    });
}

pub fn load_mailboxes() {
    spawn_app(async move {
        if let Ok(boxes) = engine::engine().mailboxes(None).await {
            store().mailboxes.set(boxes);
        }
    });
}

pub fn reload_mail_list(cached: bool) {
    let s = store();
    let target = s.mailbox.get_untracked();
    if s.conversations.with_untracked(|c| c.is_empty()) {
        s.loading_list.set(true);
    }
    spawn_app(async move {
        let query = target.to_query(cached);
        match engine::engine().list(query).await {
            Ok(listing) => {
                // Only apply if the user hasn't switched mailboxes while fetching.
                if store().mailbox.get_untracked() == target {
                    batch(|| {
                        store().conversations.set(listing.conversations);
                        store().loading_list.set(false);
                        store().list_error.set(None);
                    });
                }
            }
            Err(err) => {
                batch(|| {
                    store().loading_list.set(false);
                    store().list_error.set(Some(err.to_string()));
                });
            }
        }
    });
}

pub fn select_section(section: Section) {
    let s = store();
    s.section.set(section);
    match section {
        Section::Mail => {}
        Section::Chat => load_chat_spaces(),
        Section::Calendar => load_calendar(),
        Section::Settings => load_settings(),
    }
}

pub fn select_mailbox(target: MailboxTarget) {
    let s = store();
    batch(|| {
        s.section.set(Section::Mail);
        s.mailbox.set(target);
        s.open_bundle.set(None);
        s.search_active.set(false);
        s.search_query.set(String::new());
        s.selected_id.set(None);
        s.active_thread.set(None);
        s.conversations.set(Vec::new());
        s.loading_list.set(true);
    });
    reload_mail_list(true);
}

pub fn open_bundle(category: Category) {
    store().open_bundle.set(Some(category));
}

pub fn close_bundle() {
    store().open_bundle.set(None);
}

/// Computes the Smart Inbox rows (Waiting on You + Smart Bundles + date-grouped People),
/// or flat date-grouped rows for other mailboxes / search results.
pub fn build_mail_rows() -> Vec<MailListRow> {
    let s = store();
    let search_active = s.search_active.get();
    let target = s.mailbox.get();
    let list = if search_active {
        s.search_results.get()
    } else {
        s.conversations.get()
    };

    if list.is_empty() {
        return Vec::new();
    }

    let mut rows = Vec::new();
    let smart_inbox = !search_active && target.is_inbox();

    if smart_inbox {
        let waiting: Vec<Conversation> = list.iter().filter(|c| c.waiting).cloned().collect();
        if !waiting.is_empty() {
            rows.push(MailListRow::SectionHeader {
                key: "waiting".to_owned(),
                title: "Waiting on you".to_owned(),
                count: waiting.len(),
                waiting: true,
            });
            for c in waiting {
                rows.push(MailListRow::Conversation(c));
            }
        }

        // Group service categories (Notification, Newsletter, Invitation) into Smart Bundles.
        let mut bundle_rows = Vec::new();
        for cat in [
            Category::Notification,
            Category::Newsletter,
            Category::Invitation,
        ] {
            let matching: Vec<&Conversation> =
                list.iter().filter(|c| c.bundle() == Some(cat)).collect();
            if !matching.is_empty() {
                let unread = matching.iter().filter(|c| c.unread).count();
                let mut seen_senders: Vec<String> = Vec::new();
                for c in &matching {
                    let name = engine::conversation_sender(c);
                    if !seen_senders.contains(&name) && seen_senders.len() < 4 {
                        seen_senders.push(name);
                    }
                }
                let latest_when = matching
                    .first()
                    .map(|c| c.when.clone())
                    .unwrap_or_default();
                bundle_rows.push(MailListRow::Bundle {
                    category: cat,
                    count: matching.len(),
                    unread,
                    senders: seen_senders.join(", "),
                    latest_when,
                });
            }
        }

        if !bundle_rows.is_empty() {
            rows.push(MailListRow::SectionHeader {
                key: "bundles".to_owned(),
                title: "Bundles".to_owned(),
                count: bundle_rows.len(),
                waiting: false,
            });
            rows.extend(bundle_rows);
        }

        // Remaining People / untagged conversations grouped by date section.
        let people: Vec<Conversation> = list
            .iter()
            .filter(|c| !c.waiting && c.bundle().is_none())
            .cloned()
            .collect();
        append_date_grouped(&mut rows, &people);
    } else {
        append_date_grouped(&mut rows, &list);
    }

    rows
}

fn append_date_grouped(rows: &mut Vec<MailListRow>, list: &[Conversation]) {
    let mut current_section = String::new();
    for conv in list {
        let sec = if conv.section.is_empty() {
            "Messages".to_owned()
        } else {
            conv.section.clone()
        };
        if sec != current_section {
            let count = list
                .iter()
                .filter(|c| {
                    let s = if c.section.is_empty() {
                        "Messages"
                    } else {
                        c.section.as_str()
                    };
                    s == sec
                })
                .count();
            rows.push(MailListRow::SectionHeader {
                key: format!("date-{sec}"),
                title: sec.clone(),
                count,
                waiting: false,
            });
            current_section = sec;
        }
        rows.push(MailListRow::Conversation(conv.clone()));
    }
}

/// Conversations inside the currently open Smart Bundle layer.
pub fn bundle_conversations(category: Category) -> Vec<Conversation> {
    store()
        .conversations
        .get()
        .into_iter()
        .filter(|c| c.bundle() == Some(category))
        .collect()
}

pub fn select_conversation(id: String) {
    let s = store();
    let was_unread = s
        .conversations
        .with_untracked(|list| list.iter().find(|c| c.id == id).is_some_and(|c| c.unread));

    batch(|| {
        s.selected_id.set(Some(id.clone()));
        s.loading_thread.set(true);
        s.thread_error.set(None);
        s.quick_reply.set(String::new());
        s.unfolded_messages.set(HashMap::new());
        s.headers_open.set(HashSet::new());
        s.quotes_open.set(HashSet::new());
    });

    if was_unread {
        set_read(id.clone(), true);
    }

    check_remote(id.clone());
    load_thread(id, 200_000, false);
}

pub fn reload_active_thread(max_chars: u32) {
    let Some(id) = store().selected_id.get_untracked() else {
        return;
    };
    batch(|| {
        store().loading_thread.set(true);
        store().thread_error.set(None);
    });
    check_remote(id.clone());
    load_thread(id, max_chars, false);
}

fn load_thread(id: String, max_chars: u32, silent: bool) {
    spawn_app(async move {
        match engine::engine().show(id.clone(), max_chars, true).await {
            Ok(thread) => {
                if store().selected_id.get_untracked().as_deref() == Some(id.as_str()) {
                    let msgs = thread.messages.clone();
                    batch(|| {
                        store().active_thread.set(Some(thread));
                        store().loading_thread.set(false);
                        store().thread_error.set(None);
                    });
                    read_invitations(&id, &msgs);
                }
            }
            Err(err) => {
                if !silent
                    && store().selected_id.get_untracked().as_deref() == Some(id.as_str())
                {
                    let msg = err.to_string();
                    batch(|| {
                        store().loading_thread.set(false);
                        if store()
                            .active_thread
                            .with_untracked(|t| t.as_ref().is_none_or(|t| t.conversation.id != id))
                        {
                            store().thread_error.set(Some(msg.clone()));
                        }
                    });
                    show_toast(format!("Failed to load thread: {msg}"), None, true);
                }
            }
        }
    });
}

pub fn load_thread_silent(id: String) {
    load_thread(id, 200_000, true);
}

pub fn close_reader() {
    let s = store();
    batch(|| {
        s.selected_id.set(None);
        s.active_thread.set(None);
        s.loading_thread.set(false);
        s.thread_error.set(None);
        s.quick_reply.set(String::new());
    });
}

// MARK: - Reader helpers (remote content, folding, headers, invitations, attachments)

const TRUSTED_SENDERS_KEY: &str = "remoteContent.trustedSenders";

/// Queries the engine (`mail.remote`) to see whether conversation `id`'s senders are already
/// trusted for remote images/stylesheets/fonts.
pub fn check_remote(id: String) {
    spawn_app(async move {
        if let Ok(remote) = engine::engine().remote_content(id.clone()).await {
            store().remote_content.update(|map| {
                if map.get(&id) != Some(&remote) {
                    map.insert(id, remote);
                }
            });
        }
    });
}

/// Whether conversation `id` may load remote web content: either the engine trusts its senders or
/// the user clicked "Load Images" for this session.
pub fn remote_allowed(id: &str) -> bool {
    let s = store();
    s.remote_loaded.with(|set| set.contains(id))
        || s.remote_content
            .with(|map| map.get(id).is_some_and(|r| r.allowed))
}

/// Allows remote images for conversation `id` for the current session.
pub fn load_remote_content(id: String) {
    store().remote_loaded.update(|set| {
        set.insert(id);
    });
}

/// Permanently adds conversation `id`'s untrusted senders to `remoteContent.trustedSenders`.
pub fn trust_senders(id: String) {
    let senders: Vec<String> = store().remote_content.with_untracked(|map| {
        map.get(&id)
            .map(|r| r.untrusted.iter().map(|a| a.email.clone()).collect())
            .unwrap_or_default()
    });
    if senders.is_empty() {
        return;
    }
    spawn_app(async move {
        match engine::engine()
            .add_to_setting(TRUSTED_SENDERS_KEY.to_owned(), senders)
            .await
        {
            Ok(_) => check_remote(id),
            Err(err) => show_toast(format!("Couldn't trust sender: {err}"), None, true),
        }
    });
}

/// Records whether an HTML message's page references remote (`https:`) content that is being held
/// back so the remote-content bar appears only when needed.
pub fn set_message_remote_blocked(msg_id: String, blocked: bool) {
    let already = store()
        .remote_blocked_msgs
        .with_untracked(|set| set.contains(&msg_id));
    if already == blocked {
        return;
    }
    store().remote_blocked_msgs.update(|set| {
        if blocked {
            set.insert(msg_id);
        } else {
            set.remove(&msg_id);
        }
    });
}

/// Toggles expanded/collapsed state of a non-last message in a multi-message thread.
pub fn toggle_message_fold(msg_id: String, currently_open: bool) {
    store().unfolded_messages.update(|map| {
        map.insert(msg_id, !currently_open);
    });
}

/// Toggles expanded full headers (`From`/`To`/`Cc`/`Date`) on a message.
pub fn toggle_headers(msg_id: String) {
    store().headers_open.update(|set| {
        if !set.remove(&msg_id) {
            set.insert(msg_id);
        }
    });
}

/// Toggles quoted history (`•••`) on a message (returns the new open state).
pub fn toggle_quotes(msg_id: String) -> bool {
    let mut now_open = false;
    store().quotes_open.update(|set| {
        if set.remove(&msg_id) {
            now_open = false;
        } else {
            set.insert(msg_id);
            now_open = true;
        }
    });
    now_open
}

/// All lowercased addresses belonging to the user's connected accounts (shown as `"me"`).
pub fn own_addresses() -> HashSet<String> {
    store().accounts.with(|accounts| {
        let mut own = HashSet::new();
        for acc in accounts {
            own.insert(acc.id.to_ascii_lowercase());
            for identity in &acc.identities {
                own.insert(identity.email.to_ascii_lowercase());
            }
        }
        own
    })
}

/// Fetches calendar invitation status for any message carrying a meeting invitation.
pub fn read_invitations(conversation_id: &str, messages: &[Message]) {
    let mut to_read = Vec::new();
    store().invitations.update(|map| {
        for msg in messages.iter().filter(|m| m.invitation.is_some()) {
            if !map.contains_key(&msg.id) {
                map.insert(
                    msg.id.clone(),
                    InvitationCardState {
                        conversation: conversation_id.to_owned(),
                        status: None,
                        sending: None,
                        error: None,
                        reading: false,
                        again: false,
                    },
                );
                to_read.push(msg.id.clone());
            }
        }
    });
    for msg_id in to_read {
        read_invitation(msg_id);
    }
}

pub fn refresh_invitations() {
    let ids: Vec<String> = store()
        .invitations
        .with_untracked(|map| map.keys().cloned().collect());
    for id in ids {
        read_invitation(id);
    }
}

fn read_invitation(message_id: String) {
    let mut conv_id = None;
    store().invitations.update(|map| {
        if let Some(card) = map.get_mut(&message_id) {
            if card.reading {
                card.again = true;
            } else {
                card.reading = true;
                conv_id = Some(card.conversation.clone());
            }
        }
    });
    let Some(conv_id) = conv_id else { return };
    let asked = message_id.clone();
    spawn_app(async move {
        let result = engine::engine()
            .calendar_invitation(conv_id, asked)
            .await;
        let mut rerun = false;
        store().invitations.update(|map| {
            let Some(card) = map.get_mut(&message_id) else {
                return;
            };
            card.reading = false;
            match result {
                Ok(status) => {
                    card.status = Some(status);
                    if card.sending.is_none() {
                        card.error = None;
                    }
                }
                Err(err) => card.error = Some(err.to_string()),
            }
            rerun = std::mem::take(&mut card.again);
        });
        if rerun {
            read_invitation(message_id);
        }
    });
}

/// Sends a calendar RSVP (`"accepted"`, `"tentative"`, `"declined"`) for `message_id`'s invitation.
pub fn respond_invitation(message_id: String, response: &'static str) {
    let mut call_args = None;
    store().invitations.update(|map| {
        let Some(card) = map.get_mut(&message_id) else {
            return;
        };
        if card.sending.is_some() {
            return;
        }
        let Some(status) = card.status.as_ref() else {
            return;
        };
        let Some(target) = status.target.clone() else {
            return;
        };
        card.sending = Some(response);
        card.error = None;
        call_args = Some((
            card.conversation.clone(),
            status.account.clone(),
            status.calendar.clone(),
            target,
        ));
    });
    let Some((conv_id, account, calendar, target)) = call_args else {
        return;
    };
    let asked = message_id.clone();
    spawn_app(async move {
        let result = async {
            engine::engine()
                .calendar_respond(account, calendar, target, response.to_owned(), true)
                .await
                .map_err(|err| format!("Could not answer: {err}"))?;
            engine::engine()
                .calendar_invitation(conv_id, asked)
                .await
                .map_err(|err| err.to_string())
        }
        .await;
        store().invitations.update(|map| {
            let Some(card) = map.get_mut(&message_id) else {
                return;
            };
            card.sending = None;
            match result {
                Ok(status) => card.status = Some(status),
                Err(err) => card.error = Some(err),
            }
        });
    });
}

/// Opens a compose reply targeting a specific message in a thread (used by chat-log hover actions).
pub fn open_compose_reply_message(thread: &Thread, msg: &Message, all: bool) {
    let own = own_addresses();
    let is_mine = |a: &&engine::Address| own.contains(&a.normalized_email());
    let primary = if msg.from.iter().any(|a| is_mine(&a)) {
        &msg.to
    } else {
        &msg.from
    };
    let mut seen = HashSet::new();
    let mut to_addrs: Vec<String> = primary
        .iter()
        .filter(|a| !is_mine(a) && seen.insert(a.normalized_email()))
        .map(|a| a.email.clone())
        .collect();
    if to_addrs.is_empty() {
        for a in primary {
            if seen.insert(a.normalized_email()) {
                to_addrs.push(a.email.clone());
            }
        }
    }
    let cc_addrs: Vec<String> = if all {
        msg.to
            .iter()
            .chain(&msg.cc)
            .chain(&msg.from)
            .filter(|a| !is_mine(a) && seen.insert(a.normalized_email()))
            .map(|a| a.email.clone())
            .collect()
    } else {
        Vec::new()
    };
    let subject = mailstream::reply_subject(thread.conversation.subject.clone());
    store().compose.set(Some(ComposeDraft {
        title: if all { "Reply All" } else { "Reply" }.to_owned(),
        from: thread.conversation.account.clone(),
        to: to_addrs.join(", "),
        cc: cc_addrs.join(", "),
        subject,
        body: String::new(),
        reply_id: Some(thread.conversation.id.clone()),
        reply_all: all,
        forward_id: None,
        sending: false,
        error: None,
    }));
}

/// Opens a compose forward targeting a specific message in a thread.
pub fn open_compose_forward_message(thread: &Thread, msg: &Message) {
    let subject = mailstream::forward_subject(thread.conversation.subject.clone());
    let body = mailstream::forward_body(
        msg.from.clone(),
        msg.to.clone(),
        msg.cc.clone(),
        msg.date.clone(),
        thread.conversation.subject.clone(),
        msg.text.clone().unwrap_or_default(),
    );
    store().compose.set(Some(ComposeDraft {
        title: "Forward".to_owned(),
        from: thread.conversation.account.clone(),
        to: String::new(),
        cc: String::new(),
        subject,
        body,
        reply_id: None,
        reply_all: false,
        forward_id: Some(thread.conversation.id.clone()),
        sending: false,
        error: None,
    }));
}

/// Opens a downloaded attachment file in the system default application.
pub fn open_attachment(path: String) {
    if path.is_empty() {
        return;
    }
    spawn_app(async move {
        if let Err(err) = open_path(PathBuf::from(&path)).await {
            show_toast(format!("Could not open attachment: {err}"), None, true);
        }
    });
}

/// Prompts the user with a native save dialog and copies the attachment to the chosen destination.
pub fn save_attachment(path: String, filename: String) {
    if path.is_empty() {
        return;
    }
    spawn_app(async move {
        let mut dialog = SaveDialog::new().file_name(filename.clone());
        if let Some(home) = std::env::var_os("HOME") {
            let downloads = PathBuf::from(home).join("Downloads");
            if downloads.is_dir() {
                dialog = dialog.directory(downloads);
            }
        }
        match pick_save_path(dialog).await {
            Ok(Some(dest)) => match std::fs::copy(&path, &dest) {
                Ok(_) => show_toast(format!("Saved {filename}"), None, false),
                Err(err) => show_toast(format!("Could not save {filename}: {err}"), None, true),
            },
            Ok(None) => {}
            Err(err) => show_toast(format!("Could not ask where to save {filename}: {err}"), None, true),
        }
    });
}
pub fn toggle_star(id: String) {
    let s = store();
    let next = !s
        .conversations
        .with_untracked(|list| list.iter().find(|c| c.id == id).is_some_and(|c| c.starred));

    mutate_conversation(&id, |c| c.starred = next);
    if let Some(mut thread) = s.active_thread.get_untracked()
        && thread.conversation.id == id
    {
        for m in &mut thread.messages {
            m.starred = next;
        }
        s.active_thread.set(Some(thread));
    }

    spawn_app(async move {
        if let Err(err) = engine::engine().set_starred(vec![id.clone()], next).await {
            mutate_conversation(&id, |c| c.starred = !next);
            show_toast(format!("Star failed: {err}"), None, true);
        }
    });
}

pub fn set_read(id: String, read: bool) {
    mutate_conversation(&id, |c| c.unread = !read);
    spawn_app(async move {
        if let Err(err) = engine::engine().set_read(vec![id.clone()], read).await {
            mutate_conversation(&id, |c| c.unread = read);
            show_toast(format!("Read update failed: {err}"), None, true);
        }
    });
}

pub fn toggle_read(id: String) {
    let currently_unread = store()
        .conversations
        .with_untracked(|list| list.iter().find(|c| c.id == id).is_some_and(|c| c.unread));
    set_read(id, currently_unread);
}

pub fn archive(id: String) {
    remove_conversation_preserving_reader(&id);
    spawn_app(async move {
        match engine::engine().archive(vec![id.clone()]).await {
            Ok(res) => {
                show_toast("Archived conversation", res.undo, false);
            }
            Err(err) => {
                reload_mail_list(true);
                show_toast(format!("Archive failed: {err}"), None, true);
            }
        }
    });
}

pub fn trash(id: String) {
    remove_conversation_preserving_reader(&id);
    spawn_app(async move {
        match engine::engine().trash(vec![id.clone()], true).await {
            Ok(res) => {
                show_toast("Moved to Trash", res.undo, false);
            }
            Err(err) => {
                reload_mail_list(true);
                show_toast(format!("Trash failed: {err}"), None, true);
            }
        }
    });
}

pub fn restore(id: String) {
    remove_conversation_preserving_reader(&id);
    spawn_app(async move {
        match engine::engine().restore(vec![id.clone()]).await {
            Ok(res) => {
                show_toast("Restored to Inbox", res.undo, false);
            }
            Err(err) => {
                reload_mail_list(true);
                show_toast(format!("Restore failed: {err}"), None, true);
            }
        }
    });
}

pub fn toggle_waiting(id: String) {
    let next = !store()
        .conversations
        .with_untracked(|list| list.iter().find(|c| c.id == id).is_some_and(|c| c.waiting));
    mutate_conversation(&id, |c| c.waiting = next);
    spawn_app(async move {
        if let Err(err) = engine::engine()
            .tag(vec![id.clone()], None, Some(next), None, None, None)
            .await
        {
            mutate_conversation(&id, |c| c.waiting = !next);
            show_toast(format!("Tag update failed: {err}"), None, true);
        } else {
            show_toast(
                if next {
                    "Marked as Waiting on you"
                } else {
                    "Cleared Waiting on you"
                },
                None,
                false,
            );
        }
    });
}

pub fn undo_action(step: Option<u64>) {
    store().toast.set(None);
    spawn_app(async move {
        match engine::engine().undo(step).await {
            Ok(_) => {
                reload_mail_list(true);
                show_toast("Undone", None, false);
            }
            Err(err) => {
                show_toast(format!("Undo failed: {err}"), None, true);
            }
        }
    });
}

fn mutate_conversation(id: &str, f: impl Fn(&mut Conversation)) {
    let s = store();
    s.conversations.update(|list| {
        if let Some(c) = list.iter_mut().find(|c| c.id == id) {
            f(c);
        }
    });
    s.search_results.update(|list| {
        if let Some(c) = list.iter_mut().find(|c| c.id == id) {
            f(c);
        }
    });
}

/// Removes a conversation from the visible list without resetting scroll or violently closing
/// unrelated reader state (if the removed item was open, advances smoothly to the next item).
fn remove_conversation_preserving_reader(id: &str) {
    let s = store();
    let mut next_selection: Option<String> = None;
    let was_selected = s.selected_id.get_untracked().as_deref() == Some(id);

    s.conversations.update(|list| {
        if let Some(pos) = list.iter().position(|c| c.id == id) {
            list.remove(pos);
            if was_selected && !list.is_empty() {
                let idx = pos.min(list.len() - 1);
                next_selection = Some(list[idx].id.clone());
            }
        }
    });
    s.search_results.update(|list| list.retain(|c| c.id != id));

    if was_selected {
        if let Some(next_id) = next_selection {
            select_conversation(next_id);
        } else {
            close_reader();
        }
    }
}

/// Reply or forward mode triggered from context menu or keyboard shortcuts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplyMode {
    Reply,
    ReplyAll,
    Forward,
}

/// Looks up a conversation by id across the main list, active search results, or open thread.
pub fn find_conversation(id: &str) -> Option<Conversation> {
    let s = store();
    s.conversations
        .with_untracked(|list| list.iter().find(|c| c.id == id).cloned())
        .or_else(|| {
            s.search_results
                .with_untracked(|list| list.iter().find(|c| c.id == id).cloned())
        })
        .or_else(|| {
            s.active_thread.with_untracked(|t| {
                t.as_ref()
                    .filter(|th| th.conversation.id == id)
                    .map(|th| th.conversation.clone())
            })
        })
}

/// Optimistically patches a conversation in list, search results, and active thread.
pub fn mutate_conversation_by_id(id: &str, f: impl Fn(&mut Conversation)) {
    mutate_conversation(id, &f);
    let s = store();
    s.active_thread.update(|slot| {
        if let Some(thread) = slot
            && thread.conversation.id == id
        {
            f(&mut thread.conversation);
        }
    });
}

pub fn set_read_many(ids: Vec<String>, read: bool) {
    if ids.is_empty() {
        return;
    }
    for id in &ids {
        mutate_conversation_by_id(id, |c| c.unread = !read);
    }
    let count = ids.len();
    spawn_app(async move {
        match engine::engine().set_read(ids.clone(), read).await {
            Ok(res) => {
                if count > 1 {
                    let verb = if read { "Marked as read" } else { "Marked as unread" };
                    show_toast(format!("{verb} ({count})"), res.undo, false);
                }
            }
            Err(err) => {
                for id in &ids {
                    mutate_conversation_by_id(id, |c| c.unread = read);
                }
                show_toast(format!("Read update failed: {err}"), None, true);
            }
        }
    });
}

pub fn set_starred_many(ids: Vec<String>, starred: bool) {
    if ids.is_empty() {
        return;
    }
    let s = store();
    for id in &ids {
        mutate_conversation_by_id(id, |c| c.starred = starred);
    }
    if let Some(mut thread) = s.active_thread.get_untracked()
        && ids.iter().any(|id| id == &thread.conversation.id)
    {
        for m in &mut thread.messages {
            m.starred = starred;
        }
        s.active_thread.set(Some(thread));
    }
    let count = ids.len();
    spawn_app(async move {
        match engine::engine().set_starred(ids.clone(), starred).await {
            Ok(res) => {
                if count > 1 {
                    let verb = if starred { "Starred" } else { "Unstarred" };
                    show_toast(format!("{verb} {count} conversations"), res.undo, false);
                }
            }
            Err(err) => {
                for id in &ids {
                    mutate_conversation_by_id(id, |c| c.starred = !starred);
                }
                show_toast(format!("Star failed: {err}"), None, true);
            }
        }
    });
}

pub fn set_waiting_many(ids: Vec<String>, waiting: bool) {
    if ids.is_empty() {
        return;
    }
    for id in &ids {
        mutate_conversation_by_id(id, |c| c.waiting = waiting);
    }
    let count = ids.len();
    spawn_app(async move {
        match engine::engine()
            .tag(ids.clone(), None, Some(waiting), None, None, None)
            .await
        {
            Ok(res) => {
                let msg = if waiting {
                    if count == 1 {
                        "Marked as Waiting on you".to_owned()
                    } else {
                        format!("Marked {count} as Waiting on you")
                    }
                } else if count == 1 {
                    "Cleared Waiting on you".to_owned()
                } else {
                    format!("Cleared Waiting on you ({count})")
                };
                show_toast(msg, res.undo, false);
            }
            Err(err) => {
                for id in &ids {
                    mutate_conversation_by_id(id, |c| c.waiting = !waiting);
                }
                show_toast(format!("Tag update failed: {err}"), None, true);
            }
        }
    });
}

pub fn archive_many(ids: Vec<String>) {
    if ids.is_empty() {
        return;
    }
    for id in &ids {
        remove_conversation_preserving_reader(id);
    }
    let count = ids.len();
    spawn_app(async move {
        match engine::engine().archive(ids).await {
            Ok(res) => {
                let msg = if count == 1 {
                    "Archived conversation".to_owned()
                } else {
                    format!("Archived {count} conversations")
                };
                show_toast(msg, res.undo, false);
            }
            Err(err) => {
                reload_mail_list(true);
                show_toast(format!("Archive failed: {err}"), None, true);
            }
        }
    });
}

pub fn restore_many(ids: Vec<String>) {
    if ids.is_empty() {
        return;
    }
    for id in &ids {
        remove_conversation_preserving_reader(id);
    }
    let count = ids.len();
    spawn_app(async move {
        match engine::engine().restore(ids).await {
            Ok(res) => {
                let msg = if count == 1 {
                    "Restored to Inbox".to_owned()
                } else {
                    format!("Restored {count} conversations to Inbox")
                };
                show_toast(msg, res.undo, false);
            }
            Err(err) => {
                reload_mail_list(true);
                show_toast(format!("Restore failed: {err}"), None, true);
            }
        }
    });
}

pub fn trash_many(ids: Vec<String>) {
    if ids.is_empty() {
        return;
    }
    for id in &ids {
        remove_conversation_preserving_reader(id);
    }
    let count = ids.len();
    spawn_app(async move {
        match engine::engine().trash(ids, true).await {
            Ok(res) => {
                let msg = if count == 1 {
                    "Moved to Trash".to_owned()
                } else {
                    format!("Moved {count} conversations to Trash")
                };
                show_toast(msg, res.undo, false);
            }
            Err(err) => {
                reload_mail_list(true);
                show_toast(format!("Trash failed: {err}"), None, true);
            }
        }
    });
}

/// Opens Reply / Reply All / Forward for `id`, fetching the thread first if it is not open.
pub fn open_compose_for_conversation(id: String, mode: ReplyMode) {
    if let Some(thread) = store().active_thread.get_untracked()
        && thread.conversation.id == id
    {
        match mode {
            ReplyMode::Reply => open_compose_reply(&thread, false),
            ReplyMode::ReplyAll => open_compose_reply(&thread, true),
            ReplyMode::Forward => open_compose_forward(&thread),
        }
        return;
    }
    spawn_app(async move {
        match engine::engine().show(id, 200_000, false).await {
            Ok(thread) => match mode {
                ReplyMode::Reply => open_compose_reply(&thread, false),
                ReplyMode::ReplyAll => open_compose_reply(&thread, true),
                ReplyMode::Forward => open_compose_forward(&thread),
            },
            Err(err) => show_toast(format!("Failed to load thread: {err}"), None, true),
        }
    });
}

pub fn run_search(query: String) {
    let s = store();
    let trimmed = query.trim().to_owned();
    s.search_query.set(query);
    if trimmed.is_empty() {
        batch(|| {
            s.search_active.set(false);
            s.search_results.set(Vec::new());
        });
        return;
    }
    s.search_active.set(true);
    spawn_app(async move {
        match engine::engine()
            .search(trimmed.clone(), None, 50, true, true)
            .await
        {
            Ok(listing) => {
                if store().search_query.get_untracked().trim() == trimmed {
                    store().search_results.set(listing.conversations);
                }
            }
            Err(err) => {
                show_toast(format!("Search failed: {err}"), None, true);
            }
        }
    });
}

pub fn clear_search() {
    let s = store();
    batch(|| {
        s.search_query.set(String::new());
        s.search_active.set(false);
        s.search_results.set(Vec::new());
    });
}

pub fn refresh_all() {
    show_toast("Syncing mail…", None, false);
    spawn_app(async move {
        let _ = engine::engine().refresh().await;
        reload_mail_list(false);
        load_mailboxes();
    });
}

pub fn open_compose_new() {
    crate::ui::compose::open_new();
}

pub fn open_compose_reply(thread: &Thread, all: bool) {
    crate::ui::compose::open_reply(thread, all);
}

pub fn open_compose_forward(thread: &Thread) {
    crate::ui::compose::open_forward(thread);
}

pub fn move_quick_reply_to_compose() {
    let s = store();
    let Some(thread) = s.active_thread.get_untracked() else {
        return;
    };
    let body = s.quick_reply.get_untracked();
    s.quick_reply.set(String::new());
    crate::ui::compose::open_moved_reply(&thread, body, false);
}

pub fn send_compose() {
    crate::ui::compose::send_active();
}

pub fn send_quick_reply() {
    let s = store();
    let body = s.quick_reply.get_untracked().trim().to_owned();
    let Some(thread) = s.active_thread.get_untracked() else {
        return;
    };
    if body.is_empty() {
        return;
    }
    s.quick_reply.set(String::new());
    let id = thread.conversation.id.clone();
    spawn_app(async move {
        match engine::engine().reply(id.clone(), body, false, None, true).await {
            Ok(_) => {
                show_toast("Reply sent", None, false);
                load_thread_silent(id);
            }
            Err(err) => {
                show_toast(format!("Reply failed: {err}"), None, true);
            }
        }
    });
}

// MARK: - Chat

pub fn load_chat_spaces() {
    spawn_app(async move {
        if let Ok(spaces) = engine::engine().chat_spaces(None).await {
            store().chat_spaces.set(Some(spaces));
        }
    });
}

pub fn refresh_chat() {
    spawn_app(async move {
        let _ = engine::engine().chat_refresh().await;
        load_chat_spaces();
        if let Some((account, space)) = store().active_chat.get_untracked() {
            if let Ok(thread) = engine::engine()
                .chat_open(account.clone(), space.clone())
                .await
                && store().active_chat.get_untracked() == Some((account, space))
            {
                store().chat_thread.set(Some(thread));
            }
        }
    });
}

pub fn load_more_chat_spaces(on_done: impl FnOnce(bool) + 'static) {
    spawn_app(async move {
        let ok = engine::engine().chat_more(None).await.is_ok();
        if ok {
            load_chat_spaces();
        }
        on_done(ok);
    });
}

pub fn open_chat_space(account: String, space: String) {
    let s = store();
    batch(|| {
        s.new_chat_open.set(false);
        s.active_chat.set(Some((account.clone(), space.clone())));
    });
    spawn_app(async move {
        if let Ok(thread) = engine::engine()
            .chat_open(account.clone(), space.clone())
            .await
            && store().active_chat.get_untracked() == Some((account, space))
        {
            store().chat_thread.set(Some(thread));
        }
    });
}

pub fn close_chat_space() {
    let s = store();
    batch(|| {
        s.active_chat.set(None);
        s.chat_thread.set(None);
    });
    spawn_app(async move {
        let _ = engine::engine().chat_close().await;
    });
}

pub fn load_earlier_chat_messages(
    account: String,
    space: String,
    on_done: impl FnOnce() + 'static,
) {
    spawn_app(async move {
        if let Ok(thread) = engine::engine()
            .chat_earlier(account.clone(), space.clone())
            .await
            && store().active_chat.get_untracked() == Some((account, space))
        {
            store().chat_thread.set(Some(thread));
        }
        on_done();
    });
}

pub(crate) fn load_chat_messages(account: String, space: String) {
    spawn_app(async move {
        if let Ok(thread) = engine::engine()
            .chat_messages(account.clone(), space.clone())
            .await
            && store().active_chat.get_untracked() == Some((account, space))
        {
            store().chat_thread.set(Some(thread));
        }
    });
}

pub fn send_chat_message() {
    let s = store();
    let text = s.chat_draft.get_untracked().trim().to_owned();
    let Some((account, space)) = s.active_chat.get_untracked() else {
        return;
    };
    if text.is_empty() {
        return;
    }
    s.chat_draft.set(String::new());
    spawn_app(async move {
        match engine::engine()
            .chat_send(account.clone(), space.clone(), text, None, true)
            .await
        {
            Ok(()) => {
                load_chat_messages(account, space);
            }
            Err(err) => {
                show_toast(format!("Chat send failed: {err}"), None, true);
            }
        }
    });
}

/// Switches to Mail and searches all conversations exchanged with `address` (MS-331).
pub fn search_mail_with(address: String) {
    let s = store();
    batch(|| {
        s.section.set(Section::Mail);
        s.open_bundle.set(None);
        s.selected_id.set(None);
        s.active_thread.set(None);
        if !matches!(s.mailbox.get_untracked(), MailboxTarget::Unified(_)) {
            s.mailbox.set(MailboxTarget::Unified(MailboxRole::Inbox));
        }
    });
    run_search(address);
}

pub fn open_new_chat_picker() {
    let s = store();
    s.new_chat_open.set(true);
    s.new_chat_query.set(String::new());
    let account = s.chat_spaces.with_untracked(|cs| {
        cs.as_ref()
            .and_then(|c| c.accounts.first())
            .map(|a| a.id.clone())
    });
    if let Some(account) = account {
        spawn_app(async move {
            if let Ok(people) = engine::engine().chat_people(account).await {
                store().chat_people.set(people.people);
            }
        });
    }
}

pub fn start_chat_with(person: String) {
    let s = store();
    let account = s.chat_spaces.with_untracked(|cs| {
        cs.as_ref()
            .and_then(|c| c.accounts.first())
            .map(|a| a.id.clone())
    });
    s.new_chat_open.set(false);
    let Some(account) = account else {
        show_toast("No Chat account connected", None, true);
        return;
    };
    spawn_app(async move {
        match engine::engine()
            .chat_start(account.clone(), vec![person])
            .await
        {
            Ok(started) => {
                load_chat_spaces();
                open_chat_space(started.account, started.space);
            }
            Err(err) => {
                show_toast(format!("Could not start chat: {err}"), None, true);
            }
        }
    });
}

// MARK: - Calendar

/// Days back from today loaded into the calendar store (matches `GPUI/src/calendar.rs::PAST_DAYS`).
pub const CALENDAR_PAST_DAYS: u64 = 7;
/// Days ahead from today loaded into the calendar store (matches `GPUI/src/calendar.rs::DAYS`).
pub const CALENDAR_FUTURE_DAYS: u64 = 60;

pub fn load_calendar() {
    spawn_app(async move {
        let today = chrono::Local::now().date_naive();
        let from = (today - chrono::Days::new(CALENDAR_PAST_DAYS))
            .format("%Y-%m-%d")
            .to_string();
        let days = (CALENDAR_PAST_DAYS + CALENDAR_FUTURE_DAYS + 1) as u32;
        match engine::engine().calendar_events(Some(from), days).await {
            Ok(agenda) => {
                let was_empty = store().calendar.with_untracked(|c| c.is_none());
                let first_upcoming = agenda
                    .events
                    .iter()
                    .find(|e| {
                        if let Some(day) = e.start_day.as_deref().and_then(|d| d.parse::<chrono::NaiveDate>().ok()) {
                            let end_day = e
                                .end_day
                                .as_deref()
                                .and_then(|d| d.parse::<chrono::NaiveDate>().ok())
                                .and_then(|d| d.pred_opt())
                                .unwrap_or(day);
                            end_day >= today
                        } else {
                            chrono::DateTime::parse_from_rfc3339(&e.end)
                                .map(|dt| dt.with_timezone(&chrono::Local).date_naive() >= today)
                                .unwrap_or(true)
                        }
                    })
                    .or_else(|| agenda.events.first())
                    .map(|e| e.id.clone());
                let current_sel = store().selected_event_id.get_untracked();
                let sel_still_exists = current_sel
                    .as_deref()
                    .is_some_and(|id| agenda.events.iter().any(|e| e.id == id));
                store().calendar.set(Some(agenda));
                if !sel_still_exists {
                    if was_empty {
                        store().selected_event_id.set(first_upcoming);
                    } else if current_sel.is_some() {
                        store().selected_event_id.set(None);
                    }
                }
            }
            Err(err) => {
                show_toast(format!("Could not read the calendar: {err}"), None, true);
            }
        }
    });
}

pub fn refresh_calendar() {
    spawn_app(async move {
        match engine::engine().calendar_refresh().await {
            Ok(()) => load_calendar(),
            Err(err) => show_toast(format!("Could not refresh the calendar: {err}"), None, true),
        }
    });
}

pub fn toggle_calendar_visibility(account: String, calendar: String, shown: bool) {
    set_calendars_visibility(vec![(account, calendar, shown)]);
}

pub fn set_calendars_visibility(changes: Vec<(String, String, bool)>) {
    if changes.is_empty() {
        return;
    }
    store().calendar.update(|cal| {
        if let Some(agenda) = cal {
            for (acc_id, cal_id, shown) in &changes {
                if let Some(acc) = agenda.accounts.iter_mut().find(|a| a.id == *acc_id)
                    && let Some(c) = acc.calendars.iter_mut().find(|c| c.id == *cal_id)
                {
                    c.shown = *shown;
                }
            }
        }
    });
    spawn_app(async move {
        for (account, calendar, shown) in changes {
            if let Err(err) = engine::engine().calendar_show(account, calendar, shown).await {
                show_toast(format!("Calendar update failed: {err}"), None, true);
                load_calendar();
                return;
            }
        }
        load_calendar();
    });
}

pub fn add_shared_calendar(
    account: String,
    calendar: String,
    on_done: impl FnOnce(Result<mailstream::CalendarInfo, String>) + 'static,
) {
    spawn_app(async move {
        let res = engine::engine()
            .calendar_add(account, calendar)
            .await
            .map_err(|e| e.to_string());
        if res.is_ok() {
            load_calendar();
        }
        on_done(res);
    });
}

pub fn remove_shared_calendar(account: String, calendar: String, name: String) {
    store().calendar.update(|cal| {
        if let Some(agenda) = cal
            && let Some(acc) = agenda.accounts.iter_mut().find(|a| a.id == account)
        {
            acc.calendars.retain(|c| c.id != calendar);
        }
    });
    spawn_app(async move {
        match engine::engine().calendar_remove(account, calendar, true).await {
            Ok(()) => {
                show_toast(format!("Removed {name}"), None, false);
                load_calendar();
            }
            Err(err) => {
                show_toast(format!("Could not remove {name}: {err}"), None, true);
                load_calendar();
            }
        }
    });
}

pub fn respond_calendar_event(
    account: String,
    calendar: String,
    id: String,
    title: String,
    response: &'static str,
    on_done: impl FnOnce(Result<(), String>) + 'static,
) {
    spawn_app(async move {
        let res = engine::engine()
            .calendar_respond(account, Some(calendar), id, response.to_owned(), true)
            .await
            .map_err(|e| e.to_string());
        match &res {
            Ok(()) => load_calendar(),
            Err(err) => show_toast(format!("Could not answer \"{title}\": {err}"), None, true),
        }
        on_done(res);
    });
}

pub fn create_calendar_event(
    account: String,
    calendar: String,
    draft: mailstream::CalendarDraft,
    on_done: impl FnOnce(Result<CalendarItem, String>) + 'static,
) {
    spawn_app(async move {
        let res = engine::engine()
            .calendar_create(account, Some(calendar), draft)
            .await
            .map_err(|e| e.to_string());
        if let Ok(item) = &res {
            store().selected_event_id.set(Some(item.id.clone()));
            show_toast("Event created", None, false);
            load_calendar();
        }
        on_done(res);
    });
}

pub fn update_calendar_event(
    account: String,
    calendar: String,
    id: String,
    draft: mailstream::CalendarDraft,
    on_done: impl FnOnce(Result<CalendarItem, String>) + 'static,
) {
    spawn_app(async move {
        let res = engine::engine()
            .calendar_update(account, calendar, id, draft)
            .await
            .map_err(|e| e.to_string());
        if let Ok(item) = &res {
            store().selected_event_id.set(Some(item.id.clone()));
            show_toast("Event saved", None, false);
            load_calendar();
        }
        on_done(res);
    });
}

pub fn delete_calendar_event(
    account: String,
    calendar: String,
    id: String,
    title: String,
    on_done: impl FnOnce(Result<(), String>) + 'static,
) {
    spawn_app(async move {
        let res = engine::engine()
            .calendar_delete(account, calendar, id.clone(), true)
            .await
            .map_err(|e| e.to_string());
        match &res {
            Ok(()) => {
                if store().selected_event_id.get_untracked().as_deref() == Some(id.as_str()) {
                    store().selected_event_id.set(None);
                }
                show_toast(format!("Deleted \"{title}\""), None, false);
                load_calendar();
            }
            Err(err) => {
                show_toast(format!("Could not delete \"{title}\": {err}"), None, true);
            }
        }
        on_done(res);
    });
}

pub fn connect_calendar_account(
    account: String,
    on_done: impl FnOnce(Result<(), String>) + 'static,
) {
    spawn_app(async move {
        let res = engine::engine()
            .connect_account(account, "calendar".to_owned())
            .await
            .map(|_| ())
            .map_err(|e| e.to_string());
        match &res {
            Ok(()) => {
                show_toast("Calendar connected", None, false);
                load_calendar();
            }
            Err(err) => {
                show_toast(format!("Could not connect calendar: {err}"), None, true);
            }
        }
        on_done(res);
    });
}

// MARK: - Settings

pub fn load_settings() {
    spawn_app(async move {
        if let Ok(settings) = engine::engine().settings().await {
            if let Some(SettingValue::Flag { enabled }) = settings
                .settings
                .iter()
                .find(|e| e.key == "gpui.showFrameRate")
                .map(|e| &e.value)
                && store().fps_on.get_untracked() != *enabled
            {
                set_fps(*enabled);
            }
            store().settings.set(Some(settings));
        }
    });
}

pub fn set_bool_setting(key: String, enabled: bool) {
    spawn_app(async move {
        match engine::engine()
            .set_setting(key, SettingValue::Flag { enabled })
            .await
        {
            Ok(_) => load_settings(),
            Err(err) => show_toast(format!("Setting failed: {err}"), None, true),
        }
    });
}

pub fn set_choice_setting(key: String, text: String) {
    spawn_app(async move {
        match engine::engine()
            .set_setting(key, SettingValue::Text { text })
            .await
        {
            Ok(_) => load_settings(),
            Err(err) => show_toast(format!("Setting failed: {err}"), None, true),
        }
    });
}

pub fn set_number_setting(key: String, value: i64) {
    spawn_app(async move {
        match engine::engine()
            .set_setting(key, SettingValue::Number { value })
            .await
        {
            Ok(_) => load_settings(),
            Err(err) => show_toast(format!("Setting failed: {err}"), None, true),
        }
    });
}

pub fn reset_setting(key: String) {
    spawn_app(async move {
        match engine::engine().reset_setting(key).await {
            Ok(_) => load_settings(),
            Err(err) => show_toast(format!("Setting reset failed: {err}"), None, true),
        }
    });
}

pub fn set_text_setting(key: String, text: String) {
    set_choice_setting(key, text);
}

pub fn set_addresses_setting(key: String, addresses: Vec<String>) {
    spawn_app(async move {
        match engine::engine()
            .set_setting(key, SettingValue::Addresses { addresses })
            .await
        {
            Ok(_) => load_settings(),
            Err(err) => show_toast(format!("Setting failed: {err}"), None, true),
        }
    });
}

pub fn set_strings_setting(key: String, values: Vec<String>) {
    spawn_app(async move {
        match engine::engine()
            .set_setting(key, SettingValue::Strings { values })
            .await
        {
            Ok(_) => load_settings(),
            Err(err) => show_toast(format!("Setting failed: {err}"), None, true),
        }
    });
}

pub fn retag_all() {
    spawn_app(async move {
        match engine::engine().retag().await {
            Ok(()) => {
                show_toast("Re-tagging all conversations started", None, false);
                load_status();
            }
            Err(err) => show_toast(format!("Re-tag failed: {err}"), None, true),
        }
    });
}

/// Navigates directly to a conversation opened from an OS notification click.
pub fn open_notification_mail(conversation_id: String) {
    let s = store();
    batch(|| {
        s.section.set(Section::Mail);
        s.open_bundle.set(None);
        s.search_active.set(false);
        s.search_query.set(String::new());
    });
    select_conversation(conversation_id);
}

/// Navigates directly to a Google Chat space opened from an OS notification click.
pub fn open_notification_chat(account: String, space: String) {
    let s = store();
    s.section.set(Section::Chat);
    load_chat_spaces();
    open_chat_space(account, space);
}

pub fn set_appearance(choice: AppearanceChoice) {
    store().appearance.set(choice);
    let app = match choice {
        AppearanceChoice::System => Appearance::System,
        AppearanceChoice::Light => Appearance::Light,
        AppearanceChoice::Dark => Appearance::Dark,
    };
    set_color_scheme(app);
}

pub fn set_fps(enabled: bool) {
    store().fps_on.set(enabled);
    set_fps_enabled(enabled);
}

pub fn toggle_fps() {
    let next = !store().fps_on.get_untracked();
    set_fps(next);
}

// MARK: - Toast

pub fn show_toast(message: impl Into<String>, undo: Option<u64>, is_error: bool) {
    let s = store();
    let next_id = s.toast_seq.get_untracked().wrapping_add(1);
    s.toast_seq.set(next_id);
    s.toast.set(Some(ToastNotice {
        id: next_id,
        message: message.into(),
        undo,
        is_error,
    }));
    spawn_app(async move {
        timer(Duration::from_millis(4500)).await;
        if store()
            .toast
            .with_untracked(|t| t.as_ref().is_some_and(|n| n.id == next_id))
        {
            store().toast.set(None);
        }
    });
}

/// Total unread count across accounts for a unified mailbox role.
pub fn unified_badge(role: MailboxRole) -> u32 {
    store().mailboxes.with(|map| {
        map.values()
            .flat_map(|boxes| boxes.iter())
            .filter(|b| b.role == role)
            .filter_map(|b| match b.role {
                MailboxRole::Drafts => b.total,
                MailboxRole::Inbox | MailboxRole::Starred | MailboxRole::Other => b.unread,
                _ => None,
            })
            .filter_map(|n| u32::try_from(n).ok())
            .sum()
    })
}

/// Convenience helper for looking up a calendar item by id.
pub fn selected_calendar_item() -> Option<CalendarItem> {
    let id = store().selected_event_id.get()?;
    store()
        .calendar
        .with(|cal| cal.as_ref()?.events.iter().find(|e| e.id == id).cloned())
}

/// Convenience helper for looking up a setting entry by key.
pub fn setting_entry(key: &str) -> Option<SettingEntry> {
    store()
        .settings
        .with(|s| s.as_ref()?.settings.iter().find(|e| e.key == key).cloned())
}
