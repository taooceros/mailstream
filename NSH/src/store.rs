//! Reactive application store built on NSH's fine-grained signals (`global::<AppStore>()`).
//!
//! Each NSH surface (and each headless `cargo test`) receives its own `AppStore` instance.
//! All reads are tracked at signal granularity; mutations update signals optimistically and
//! synchronize asynchronously with `mailstream::Mailstream`.

use std::collections::HashMap;
use std::time::Duration;

use nsh_core::prelude::*;

use crate::engine::{
    self, Account, CalendarAgenda, CalendarItem, Category, ChatSpaces, ChatThread, ChatUser,
    Conversation, Draft, Event, ListQuery, Mailbox, MailboxRole, ReplyOverrides, SettingEntry,
    SettingValue, Settings, Status, Thread,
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
    pub quick_reply: Signal<String>,
    pub show_remote_images: Signal<bool>,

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
            quick_reply: signal(String::new()),
            show_remote_images: signal(false),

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
fn spawn_app(fut: impl std::future::Future<Output = ()> + 'static) {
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
                Event::Conversations | Event::Mailboxes | Event::Previews | Event::Sync | Event::Tags => {
                    reload_mail_list(true);
                    load_mailboxes();
                    if let Some(id) = store().selected_id.get_untracked() {
                        load_thread_silent(id);
                    }
                }
                Event::Accounts => {
                    load_accounts();
                    load_mailboxes();
                    reload_mail_list(true);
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
                }
                Event::Settings => {
                    load_settings();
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
        s.quick_reply.set(String::new());
        s.show_remote_images.set(false);
    });

    if was_unread {
        set_read(id.clone(), true);
    }

    spawn_app(async move {
        match engine::engine().show(id.clone(), 200_000, true).await {
            Ok(thread) => {
                if store().selected_id.get_untracked().as_deref() == Some(id.as_str()) {
                    batch(|| {
                        store().active_thread.set(Some(thread));
                        store().loading_thread.set(false);
                    });
                }
            }
            Err(err) => {
                if store().selected_id.get_untracked().as_deref() == Some(id.as_str()) {
                    store().loading_thread.set(false);
                }
                show_toast(format!("Failed to load thread: {err}"), None, true);
            }
        }
    });
}

fn load_thread_silent(id: String) {
    spawn_app(async move {
        if let Ok(thread) = engine::engine().show(id.clone(), 200_000, true).await
            && store().selected_id.get_untracked().as_deref() == Some(id.as_str())
        {
            store().active_thread.set(Some(thread));
        }
    });
}

pub fn close_reader() {
    let s = store();
    batch(|| {
        s.selected_id.set(None);
        s.active_thread.set(None);
        s.loading_thread.set(false);
        s.quick_reply.set(String::new());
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
    let from = store()
        .accounts
        .with_untracked(|a| a.first().map(|acc| acc.id.clone()).unwrap_or_default());
    store().compose.set(Some(ComposeDraft {
        title: "New Message".to_owned(),
        from,
        to: String::new(),
        cc: String::new(),
        subject: String::new(),
        body: String::new(),
        reply_id: None,
        reply_all: false,
        forward_id: None,
        sending: false,
        error: None,
    }));
}

pub fn open_compose_reply(thread: &Thread, all: bool) {
    let latest = thread.messages.last();
    let to = latest
        .map(|m| m.sender().email.clone())
        .unwrap_or_default();
    let subject = mailstream::reply_subject(thread.conversation.subject.clone());
    store().compose.set(Some(ComposeDraft {
        title: if all { "Reply All" } else { "Reply" }.to_owned(),
        from: thread.conversation.account.clone(),
        to,
        cc: String::new(),
        subject,
        body: String::new(),
        reply_id: Some(thread.conversation.id.clone()),
        reply_all: all,
        forward_id: None,
        sending: false,
        error: None,
    }));
}

pub fn open_compose_forward(thread: &Thread) {
    let subject = mailstream::forward_subject(thread.conversation.subject.clone());
    store().compose.set(Some(ComposeDraft {
        title: "Forward".to_owned(),
        from: thread.conversation.account.clone(),
        to: String::new(),
        cc: String::new(),
        subject,
        body: String::new(),
        reply_id: None,
        reply_all: false,
        forward_id: Some(thread.conversation.id.clone()),
        sending: false,
        error: None,
    }));
}

pub fn send_compose() {
    let Some(mut draft) = store().compose.get_untracked() else {
        return;
    };
    if draft.sending {
        return;
    }
    let to_list = mailstream::parse_recipients(draft.to.clone()).recipients;
    let cc_list = mailstream::parse_recipients(draft.cc.clone()).recipients;
    if to_list.is_empty() && draft.reply_id.is_none() {
        draft.error = Some("Add at least one recipient.".to_owned());
        store().compose.set(Some(draft));
        return;
    }
    draft.sending = true;
    draft.error = None;
    store().compose.set(Some(draft.clone()));

    spawn_app(async move {
        let res = if let Some(reply_id) = draft.reply_id.clone() {
            let overrides = ReplyOverrides {
                from: (!draft.from.is_empty()).then_some(draft.from.clone()),
                to: (!to_list.is_empty()).then_some(to_list),
                cc: (!cc_list.is_empty()).then_some(cc_list),
                bcc: None,
                subject: (!draft.subject.is_empty()).then_some(draft.subject.clone()),
                attachments: None,
                message: None,
            };
            engine::engine()
                .reply(reply_id, draft.body.clone(), draft.reply_all, Some(overrides), true)
                .await
        } else {
            let mail_draft = Draft {
                from: draft.from.clone(),
                to: to_list,
                cc: cc_list,
                bcc: Vec::new(),
                subject: draft.subject.clone(),
                body: draft.body.clone(),
                attachments: Vec::new(),
                forward: draft.forward_id.clone(),
                forward_message: None,
            };
            engine::engine().send(mail_draft, true).await
        };

        match res {
            Ok(_) => {
                store().compose.set(None);
                show_toast("Message sent", None, false);
                reload_mail_list(true);
            }
            Err(err) => {
                store().compose.update(|slot| {
                    if let Some(d) = slot {
                        d.sending = false;
                        d.error = Some(err.to_string());
                    }
                });
            }
        }
    });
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
            let first = spaces
                .spaces
                .first()
                .map(|sp| (sp.account.clone(), sp.space.clone()));
            store().chat_spaces.set(Some(spaces));
            if store().active_chat.get_untracked().is_none()
                && let Some((acc, sp)) = first
            {
                open_chat_space(acc, sp);
            }
        }
    });
}

pub fn open_chat_space(account: String, space: String) {
    store()
        .active_chat
        .set(Some((account.clone(), space.clone())));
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

fn load_chat_messages(account: String, space: String) {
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

pub fn load_calendar() {
    spawn_app(async move {
        if let Ok(agenda) = engine::engine().calendar_events(None, 14).await {
            let first_id = agenda.events.first().map(|e| e.id.clone());
            store().calendar.set(Some(agenda));
            if store().selected_event_id.get_untracked().is_none() {
                store().selected_event_id.set(first_id);
            }
        }
    });
}

pub fn toggle_calendar_visibility(account: String, calendar: String, shown: bool) {
    spawn_app(async move {
        match engine::engine().calendar_show(account, calendar, shown).await {
            Ok(()) => load_calendar(),
            Err(err) => show_toast(format!("Calendar update failed: {err}"), None, true),
        }
    });
}

// MARK: - Settings

pub fn load_settings() {
    spawn_app(async move {
        if let Ok(settings) = engine::engine().settings().await {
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

pub fn set_appearance(choice: AppearanceChoice) {
    store().appearance.set(choice);
    let app = match choice {
        AppearanceChoice::System => Appearance::System,
        AppearanceChoice::Light => Appearance::Light,
        AppearanceChoice::Dark => Appearance::Dark,
    };
    set_color_scheme(app);
}

pub fn toggle_fps() {
    let next = !store().fps_on.get_untracked();
    store().fps_on.set(next);
    set_fps_enabled(next);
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
