//! Reactive application store built on NSH's fine-grained signals (`global::<AppStore>()`).
//!
//! Each NSH surface (and each headless `cargo test`) receives its own `AppStore` instance.
//! All reads are tracked at signal granularity; mutations update signals optimistically and
//! synchronize asynchronously with `mailstream::Mailstream`.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use nsh_core::file_dialog::SaveDialog;
use nsh_core::platform::{Lifecycle, Network, NetworkKind};
use nsh_core::prelude::*;
use crate::engine::{
    self, Account, CalendarAgenda, CalendarItem, Category, ChatSpaces, ChatThread, ChatUser,
    Conversation, DeviceSyncStatus, Event, InvitationStatus, ListQuery, Mailbox, MailboxRole,
    Message, RemoteContent, SettingEntry, SettingValue, Settings, Status, SyncScope, Thread,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Mail,
    Chat,
    Calendar,
    Settings,
}

/// Conversations requested per page (matching `GPUI/src/state.rs::PAGE`).
pub const PAGE_SIZE: u32 = 100;
/// Maximum per-request cached listing chunk size (engine clamps `limit` to 200).
const MAX_REFRESH_LIMIT: usize = 200;
/// Upper bound on total loaded conversations re-read in chunks from local engine cache on refresh.
const MAX_CACHED_REFRESH_ITEMS: usize = 5_000;
/// A mailbox fetched within this window is served from memory on navigation without refetching.
const LIST_FRESH: Duration = Duration::from_secs(90);
/// Consecutive older-mail pages that add no visible rows (e.g. all folded into Smart Bundles)
/// before automatic paging pauses and leaves further loading to the "Load older mail" footer.
const AUTO_EMPTY_PAGES: u8 = 3;
/// Minimum visible rows in Smart Inbox before initial load automatically fetches older pages
/// when `next` is available (prevents an inbox mostly folded into bundles from looking truncated).
const MIN_INITIAL_VISIBLE_ROWS: usize = 24;

/// Which scrolling view requested the next older page of the active mailbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PagedView {
    List,
    Bundle,
}

/// Which mailbox is currently selected in the Mail section.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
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

    pub fn to_query(&self, limit: u32, cursor: Option<String>, cached: bool) -> ListQuery {
        match self {
            Self::Unified(role) => ListQuery {
                mailboxes: vec![role_query_name(*role).to_owned()],
                limit,
                cursor,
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
                limit,
                cursor,
                cached,
                ..Default::default()
            },
        }
    }
}

/// Per-mailbox cached listing and pagination state (mirrors `GPUI/src/state.rs::List`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CachedMailboxList {
    pub conversations: Vec<Conversation>,
    pub next: Option<String>,
    pub fetched: Option<Instant>,
    pub loading: bool,
    pub stale: bool,
    pub fetching: bool,
    pub loading_more: bool,
    pub more_generation: u64,
    pub empty_pages: Option<(PagedView, usize, u8)>,
    pub more_error: Option<String>,
    pub error: Option<String>,
}
impl CachedMailboxList {
    /// Whether `view` (currently `shown` rows) may ask for the next older page automatically
    /// (`manual = false`) or on explicit footer click (`manual = true`).
    pub fn next_cursor(&self, view: PagedView, shown: usize, manual: bool) -> Option<String> {
        let cursor = self.next.as_ref()?;
        if self.loading_more {
            return None;
        }
        if !manual {
            if self.more_error.is_some() {
                return None;
            }
            if matches!(
                self.empty_pages,
                Some((v, len, count)) if v == view && len == shown && count >= AUTO_EMPTY_PAGES
            ) {
                return None;
            }
        }
        Some(cursor.clone())
    }

    /// Merges a refreshed first page while preserving already-loaded older pages when `keep_tail`
    /// is true (full page with `next.is_some()`), mirroring `GPUI/src/state.rs::apply_first_page`.
    pub fn apply_first_page(
        &mut self,
        conversations: Vec<Conversation>,
        next: Option<String>,
        asked: bool,
        keep_tail: bool,
    ) {
        let tail: Vec<Conversation> = if keep_tail {
            let oldest = conversations
                .last()
                .and_then(|c| c.date.as_deref());
            let fresh: HashSet<String> = conversations.iter().map(|c| c.id.clone()).collect();
            std::mem::take(&mut self.conversations)
                .into_iter()
                .filter(|c| {
                    !fresh.contains(&c.id)
                        && oldest.is_some_and(|oldest| {
                            c.date.as_deref().is_none_or(|d| d <= oldest)
                        })
                })
                .collect()
        } else {
            Vec::new()
        };
        self.conversations = conversations;
        self.empty_pages = None;
        self.more_error = None;
        if asked {
            self.fetched = Some(Instant::now());
        }
        if tail.is_empty() {
            self.next = next;
        } else {
            self.conversations.extend(tail);
            if self.next.is_none() {
                self.next = next;
            }
        }
    }

    /// Appends an older page (`cursor` pagination), deduplicating by conversation id.
    pub fn apply_more_page(
        &mut self,
        conversations: Vec<Conversation>,
        next: Option<String>,
        failures: &[String],
    ) -> bool {
        let known: HashSet<String> = self.conversations.iter().map(|c| c.id.clone()).collect();
        let before = self.conversations.len();
        self.conversations
            .extend(conversations.into_iter().filter(|c| !known.contains(&c.id)));
        let added = self.conversations.len() > before;
        if added {
            self.more_generation = self.more_generation.wrapping_add(1);
        }
        self.next = next;
        self.more_error = (!added && !failures.is_empty()).then(|| failures.join("; "));
        added
    }

    /// Updates consecutive-empty-page tracking after an older page arrives; returns whether
    /// automatic paging should immediately continue with the next page.
    pub fn finish_more_view(
        &mut self,
        view: PagedView,
        before_shown: usize,
        after_shown: usize,
    ) -> bool {
        if after_shown > before_shown || self.next.is_none() {
            self.empty_pages = None;
            return false;
        }
        let count = match self.empty_pages {
            Some((v, len, count)) if v == view && len == after_shown => count.saturating_add(1),
            _ => 1,
        };
        self.empty_pages = Some((view, after_shown, count));
        self.more_error.is_none() && count < AUTO_EMPTY_PAGES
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
/// Smart Inbox collapsible bundle target: either a service category or newly arrived mail
/// waiting for AI categorization (MS-497).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SmartBundle {
    Category(Category),
    Categorizing,
}

impl SmartBundle {
    pub fn key(self) -> String {
        match self {
            Self::Category(cat) => format!("bundle:{cat:?}"),
            Self::Categorizing => "bundle:Categorizing".to_owned(),
        }
    }

    pub fn parse_key(key: &str) -> Option<Self> {
        match key {
            "bundle:Notification" => Some(Self::Category(Category::Notification)),
            "bundle:Newsletter" => Some(Self::Category(Category::Newsletter)),
            "bundle:Invitation" => Some(Self::Category(Category::Invitation)),
            "bundle:People" => Some(Self::Category(Category::People)),
            "bundle:Categorizing" => Some(Self::Categorizing),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Category(cat) => engine::category_label(cat),
            Self::Categorizing => "Categorizing",
        }
    }

    pub fn matches(self, c: &Conversation) -> bool {
        if c.waiting {
            return false;
        }
        match self {
            Self::Categorizing => c.categorizing,
            Self::Category(cat) => !c.categorizing && c.bundle() == Some(cat),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum MailListRow {
    SectionHeader {
        key: String,
        title: String,
        count: usize,
        waiting: bool,
    },
    Bundle {
        bundle: SmartBundle,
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
            Self::Bundle { bundle, .. } => bundle.key(),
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

/// HTML email body renderer used by the NSH reading pane (`nsh.readerRenderer`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReaderRenderer {
    Blitz,
    WebView,
}

impl ReaderRenderer {
    pub const ALL: [ReaderRenderer; 2] = [ReaderRenderer::Blitz, ReaderRenderer::WebView];

    pub fn title(self) -> &'static str {
        match self {
            ReaderRenderer::Blitz => "Blitz",
            ReaderRenderer::WebView => "WebView",
        }
    }

    pub fn as_setting_value(self) -> &'static str {
        match self {
            ReaderRenderer::Blitz => "blitz",
            ReaderRenderer::WebView => "webview",
        }
    }

    /// Parses `"webview"` / `"webKit"` (case-insensitive) as `WebView`; anything else as `Blitz`.
    pub fn from_name(name: Option<&str>) -> Self {
        match name.map(str::trim) {
            Some(v)
                if v.eq_ignore_ascii_case("webview")
                    || v.eq_ignore_ascii_case("webkit") =>
            {
                ReaderRenderer::WebView
            }
            _ => ReaderRenderer::Blitz,
        }
    }
}

pub const READER_RENDERER_KEY: &str = "nsh.readerRenderer";

fn env_reader_renderer() -> Option<ReaderRenderer> {
    std::env::var("MAILSTREAM_READER_RENDERER")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(|v| ReaderRenderer::from_name(Some(&v)))
}

static READER_RENDERER_SAVE_SEQ: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static READER_RENDERER_SAVES_IN_FLIGHT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Application state stored per NSH surface via `global::<AppStore>()`.
#[derive(Clone)]
pub struct AppStore {
    pub booted: Signal<bool>,
    pub root_owner: Owner,
    pub section: Signal<Section>,
    pub previous_section: Signal<Section>,
    pub sidebar_open: Signal<bool>,
    pub mailbox: Signal<MailboxTarget>,
    pub open_bundle: Signal<Option<SmartBundle>>,

    pub accounts: Signal<Vec<Account>>,
    pub mailboxes: Signal<HashMap<String, Vec<Mailbox>>>,
    pub status: Signal<Option<Status>>,
    pub reauthing_account: Signal<Option<String>>,

    pub conversations: Signal<Vec<Conversation>>,
    /// Every conversation waiting on the user in each inbox (`mail.list --waiting`), however far
    /// its list has loaded: the Smart Inbox's "Waiting on you" adds those past `conversations`
    /// (MS-548).
    pub waiting_held: Signal<HashMap<MailboxTarget, Vec<Conversation>>>,
    pub list_cache: Signal<HashMap<MailboxTarget, CachedMailboxList>>,
    pub next_cursor: Signal<Option<String>>,
    pub loading_list: Signal<bool>,
    pub loading_more: Signal<bool>,
    pub more_error: Signal<Option<String>>,
    pub list_error: Signal<Option<String>>,
    pub search_query: Signal<String>,
    pub search_active: Signal<bool>,
    pub search_focused: Signal<bool>,
    pub search_results: Signal<Vec<Conversation>>,
    pub search_refreshing: Signal<bool>,
    pub search_refresh_stale: Signal<bool>,
    pub selected_id: Signal<Option<String>>,
    pub focused_id: Signal<Option<String>>,
    pub hovered_id: Signal<Option<String>>,
    pub removing: Signal<HashSet<String>>,
    pub active_thread: Signal<Option<Thread>>,
    pub loading_thread: Signal<bool>,
    pub thread_error: Signal<Option<String>>,
    pub quick_reply: Signal<String>,
    pub quick_reply_focused: Signal<bool>,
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
    pub device_sync: Signal<Option<DeviceSyncStatus>>,
    pub device_sync_error: Signal<Option<String>>,
    pub appearance: Signal<AppearanceChoice>,
    pub fps_on: Signal<bool>,
    pub reader_renderer: Signal<ReaderRenderer>,
    pub blitz_has_selection: Signal<bool>,
}

impl Default for AppStore {
    fn default() -> Self {
        Self {
            booted: signal(false),
            root_owner: Owner::current(),
            section: signal(Section::Mail),
            previous_section: signal(Section::Mail),
            sidebar_open: signal(true),
            mailbox: signal(MailboxTarget::Unified(MailboxRole::Inbox)),
            open_bundle: signal(None),

            accounts: signal(Vec::new()),
            mailboxes: signal(HashMap::new()),
            status: signal(None),
            reauthing_account: signal(None),

            conversations: signal(Vec::new()),
            waiting_held: signal(HashMap::new()),
            list_cache: signal(HashMap::new()),
            next_cursor: signal(None),
            loading_list: signal(true),
            loading_more: signal(false),
            more_error: signal(None),
            list_error: signal(None),
            search_query: signal(String::new()),
            search_active: signal(false),
            search_focused: signal(false),
            search_results: signal(Vec::new()),
            search_refreshing: signal(false),
            search_refresh_stale: signal(false),
            selected_id: signal(None),
            focused_id: signal(None),
            hovered_id: signal(None),
            removing: signal(HashSet::new()),
            active_thread: signal(None),
            loading_thread: signal(false),
            thread_error: signal(None),
            quick_reply: signal(String::new()),
            quick_reply_focused: signal(false),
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
            device_sync: signal(None),
            device_sync_error: signal(None),
            appearance: signal(AppearanceChoice::System),
            fps_on: signal(false),
            reader_renderer: signal(env_reader_renderer().unwrap_or(ReaderRenderer::Blitz)),
            blitz_has_selection: signal(false),
        }
    }
}

pub fn store() -> AppStore {
    global::<AppStore>().get_untracked()
}

/// Whether a Mail-view inline text input (Search or Quick Reply) currently holds keyboard focus.
pub fn is_editing_mail_input() -> bool {
    let s = store();
    s.search_focused.get_untracked() || s.quick_reply_focused.get_untracked()
}

/// Reactive version of [`is_editing_mail_input`] for desktop menu validation.
pub fn is_editing_mail_input_tracked() -> bool {
    let s = store();
    s.search_focused.get() || s.quick_reply_focused.get()
}

/// Spawns an engine/store async task under the root `App` owner so re-rendering or recycling a
/// list row or closing a button/popover never cancels in-flight Mailstream engine requests.
pub fn spawn_app(fut: impl Future<Output = ()> + 'static) {
    let owner = store().root_owner;
    owner.run(|| {
        spawn(fut);
    });
}

/// Action produced by [`LifecycleTracker::update`] when the host app's visibility changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LifecycleAction {
    None,
    /// Mobile host moved to the background: pause engine polling/Push/iroh and checkpoint DB.
    EnterBackground,
    /// Host returned from background to active: ensure engine foreground and catch up UI state.
    ResumeFromBackground,
}

/// Tracks `nsh_core::prelude::lifecycle()` transitions without firing redundant startup loads.
///
/// On desktop (`is_desktop == true`), macOS/Linux/Windows report `Lifecycle::Background` whenever
/// the window is hidden, minimized, or covered by another app; the desktop engine stays in
/// foreground mode so Push, OS notifications, Dock badges, and iroh sync with mobile peers keep
/// working, while returning to `Active` still invalidates stale folder caches and refreshes the UI.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LifecycleTracker {
    initialized: bool,
    was_background: bool,
    is_desktop: bool,
}

impl LifecycleTracker {
    pub(crate) fn new(is_desktop: bool) -> Self {
        Self {
            initialized: false,
            was_background: false,
            is_desktop,
        }
    }

    pub(crate) fn update(&mut self, current: Lifecycle) -> LifecycleAction {
        if !self.initialized {
            self.initialized = true;
            if current == Lifecycle::Background {
                self.was_background = true;
                return if self.is_desktop {
                    LifecycleAction::None
                } else {
                    LifecycleAction::EnterBackground
                };
            }
            return LifecycleAction::None;
        }
        match current {
            Lifecycle::Background => {
                let entering = !self.was_background;
                self.was_background = true;
                if entering && !self.is_desktop {
                    LifecycleAction::EnterBackground
                } else {
                    LifecycleAction::None
                }
            }
            Lifecycle::Active => {
                if self.was_background {
                    self.was_background = false;
                    LifecycleAction::ResumeFromBackground
                } else {
                    LifecycleAction::None
                }
            }
            Lifecycle::Inactive => LifecycleAction::None,
        }
    }
}

/// Tracks `nsh_core::prelude::network()` transitions to detect real route changes and offline →
/// online recoveries while ignoring startup's initial `Unknown -> <kind>` path-monitor answer.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct NetworkTracker {
    previous: Option<Network>,
}

impl NetworkTracker {
    pub(crate) fn update(&mut self, current: Network) -> bool {
        let Some(prev) = self.previous.replace(current) else {
            return false;
        };
        let became_online = !prev.online() && current.online();
        let route_changed = current.online()
            && prev.kind != NetworkKind::Unknown
            && current.kind != NetworkKind::Unknown
            && (prev.kind != current.kind || prev.expensive != current.expensive);
        became_online || route_changed
    }
}

/// Tracks desktop sleep/wake increments from `nsh_core::prelude::wake_count()`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct WakeTracker {
    previous: Option<u32>,
}

impl WakeTracker {
    pub(crate) fn update(&mut self, current: u32) -> bool {
        match self.previous.replace(current) {
            Some(prev) => current != prev,
            None => false,
        }
    }
}

/// Starts the engine bridge and triggers initial cached loads (called once on App mount).
pub fn bootstrap() {
    let s = store();
    if s.booted.get_untracked() {
        return;
    }
    s.booted.set(true);

    #[cfg(target_os = "macos")]
    s.root_owner.run(|| {
        effect(move || {
            if s.reader_renderer.get() == ReaderRenderer::WebView {
                nsh_platform_macos::warm_mail_webview();
            }
        });
    });
    // Bridge platform lifecycle, network route switches, and desktop sleep/wake into the engine.
    let is_desktop = try_os().map_or(true, |o| o.is_desktop());
    s.root_owner.run(|| {
        let lifecycle_tracker = Cell::new(LifecycleTracker::new(is_desktop));
        effect(move || {
            let current = lifecycle();
            untracked(|| {
                let mut tracker = lifecycle_tracker.get();
                let action = tracker.update(current);
                lifecycle_tracker.set(tracker);
                match action {
                    LifecycleAction::None => {}
                    LifecycleAction::EnterBackground => {
                        engine::engine().set_foreground(false);
                    }
                    LifecycleAction::ResumeFromBackground => {
                        engine::engine().set_foreground(true);
                        invalidate_other_list_caches();
                        reload_mail_list(false);
                        load_mailboxes();
                        load_device_sync();
                        refresh_active_search();
                    }
                }
            });
        });

        let network_tracker = Cell::new(NetworkTracker::default());
        effect(move || {
            let current = network();
            untracked(|| {
                let mut tracker = network_tracker.get();
                let changed = tracker.update(current);
                network_tracker.set(tracker);
                if changed {
                    invalidate_other_list_caches();
                    if !is_shots_mode() {
                        engine::engine().notify_network_change();
                    }
                }
            });
        });

        let wake_tracker = Cell::new(WakeTracker::default());
        effect(move || {
            let current = wake_count();
            untracked(|| {
                let mut tracker = wake_tracker.get();
                let woke = tracker.update(current);
                wake_tracker.set(tracker);
                if woke {
                    invalidate_other_list_caches();
                    if !is_shots_mode() {
                        engine::engine().notify_network_change();
                    }
                    load_device_sync();
                }
            });
        });
    });

    // Subscribe to live engine change events.
    let mut rx = engine::subscribe_events();
    spawn_app(async move {
        while let Some(change) = rx.recv().await {
            match change.event {
                Event::Conversations | Event::Mailboxes | Event::Previews | Event::Tags => {
                    invalidate_other_list_caches();
                    reload_mail_list(true);
                    load_mailboxes();
                    refresh_active_search();
                    if let Some(id) = store().selected_id.get_untracked() {
                        load_thread_silent(id);
                    }
                }
                Event::Sync => {
                    invalidate_other_list_caches();
                    load_status();
                    reload_mail_list(true);
                    load_mailboxes();
                    refresh_active_search();
                    if let Some(id) = store().selected_id.get_untracked() {
                        load_thread_silent(id);
                    }
                }
                Event::Problems => {
                    load_status();
                }
                Event::Accounts => {
                    invalidate_other_list_caches();
                    load_accounts();
                    load_mailboxes();
                    load_status();
                    reload_mail_list(true);
                    refresh_active_search();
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
                    load_settings_inner(true);
                    if let Some(id) = store().selected_id.get_untracked() {
                        check_remote(id);
                    }
                }
                Event::DeviceSync => {
                    load_device_sync();
                    load_status();
                }
                _ => {}
            }
        }
    });

    load_accounts();
    load_mailboxes();
    load_status();
    load_mail_list(false);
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

/// Syncs the active reactive signals from `list_cache` for `target` if it is currently selected.
fn sync_active_list_signals(target: &MailboxTarget) {
    let s = store();
    if s.mailbox.get_untracked() != *target {
        return;
    }
    let snapshot = s
        .list_cache
        .with_untracked(|map| map.get(target).cloned().unwrap_or_default());
    let is_loading = snapshot.loading || snapshot.fetching;
    batch(|| {
        if s.conversations.with_untracked(|cur| *cur != snapshot.conversations) {
            s.conversations.set(snapshot.conversations);
        }
        if s.next_cursor.with_untracked(|cur| *cur != snapshot.next) {
            s.next_cursor.set(snapshot.next);
        }
        if s.loading_list.get_untracked() != is_loading {
            s.loading_list.set(is_loading);
        }
        if s.loading_more.get_untracked() != snapshot.loading_more {
            s.loading_more.set(snapshot.loading_more);
        }
        if s.more_error.with_untracked(|cur| *cur != snapshot.more_error) {
            s.more_error.set(snapshot.more_error);
        }
        if s.list_error.with_untracked(|cur| *cur != snapshot.error) {
            s.list_error.set(snapshot.error);
        }
    });
}

/// Whether the process is running in synthetic `--seed` / `shots` mode whose stand-in HTTP
/// provider intentionally refuses live reads (`cached: false`).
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

/// Clears `fetched` freshness timestamps on cached mailboxes other than `keep` (or all when
/// `keep` is `None`), retaining their in-memory conversation rows for instant display when
/// switching folders while ensuring `load_mail_list(false)` immediately refreshes from the engine.
pub(crate) fn invalidate_list_cache_freshness(
    map: &mut HashMap<MailboxTarget, CachedMailboxList>,
    keep: Option<&MailboxTarget>,
) {
    for (target, entry) in map.iter_mut() {
        if keep.is_none_or(|active| target != active) {
            entry.fetched = None;
        }
    }
}

fn invalidate_other_list_caches() {
    let s = store();
    let active = s.mailbox.get_untracked();
    s.list_cache.update(|map| {
        invalidate_list_cache_freshness(map, Some(&active));
    });
}

/// Walks local engine cache in chunks of up to [`MAX_REFRESH_LIMIT`] (the engine's per-call cap)
/// until `wanted` conversations are collected or the cache ends, so deep scroll tails beyond
/// 100/200 rows refresh cleanly instead of remaining frozen in memory.
pub(crate) async fn collect_cached_pages<F, Fut>(
    wanted: usize,
    mut fetch_page: F,
) -> Result<crate::engine::Listing, crate::engine::MailError>
where
    F: FnMut(u32, Option<String>) -> Fut,
    Fut: Future<Output = Result<crate::engine::Listing, crate::engine::MailError>>,
{
    let target_count = wanted.max(1);
    let mut collected = Vec::new();
    let mut seen = HashSet::new();
    let mut cursor: Option<String> = None;
    let mut last_next: Option<String> = None;
    let mut failures = Vec::new();

    while collected.len() < target_count {
        let chunk_limit = (target_count - collected.len()).min(MAX_REFRESH_LIMIT) as u32;
        let listing = fetch_page(chunk_limit, cursor.clone()).await?;
        let raw_len = listing.conversations.len();
        last_next = listing.next.clone();
        failures.extend(listing.failures);

        let mut added = 0usize;
        for conv in listing.conversations {
            if seen.insert(conv.id.clone()) {
                collected.push(conv);
                added += 1;
            }
        }

        let Some(next_cursor) = listing.next else {
            break;
        };
        if raw_len < chunk_limit as usize || added == 0 || cursor.as_deref() == Some(next_cursor.as_str()) {
            break;
        }
        cursor = Some(next_cursor);
    }

    Ok(crate::engine::Listing {
        conversations: collected,
        next: last_next,
        failures,
    })
}

/// Loads the active mailbox: serves cached memory immediately, reads what the engine holds
/// (`cached: true`), and fetches live provider updates (`cached: false`) unless freshly fetched.
pub fn load_mail_list(force: bool) {
    let s = store();
    let target = s.mailbox.get_untracked();
    let fresh = s.list_cache.with_untracked(|map| {
        map.get(&target)
            .and_then(|list| list.fetched)
            .is_some_and(|at| at.elapsed() < LIST_FRESH)
    });
    if !force && fresh {
        sync_active_list_signals(&target);
        return;
    }
    read_mail_list(target.clone());
    if !is_shots_mode() {
        fetch_mail_list(target);
    }
}

/// Re-reads the active mailbox from local engine cache (`cached: true`), or forces a live fetch
/// when `cached == false`. Preserves already-loaded older pages on refresh.
pub fn reload_mail_list(cached: bool) {
    let target = store().mailbox.get_untracked();
    if cached || is_shots_mode() {
        read_mail_list(target);
    } else {
        read_mail_list(target.clone());
        fetch_mail_list(target);
    }
}

fn read_mail_list(target: MailboxTarget) {
    let s = store();
    if target.is_inbox() {
        read_waiting(target.clone());
    }
    let mut wanted = PAGE_SIZE as usize;
    let mut more_gen = 0u64;
    let mut should_start = true;
    s.list_cache.update(|map| {
        let entry = map.entry(target.clone()).or_default();
        if entry.loading {
            entry.stale = true;
            should_start = false;
            return;
        }
        wanted = entry
            .conversations
            .len()
            .max(PAGE_SIZE as usize)
            .min(MAX_CACHED_REFRESH_ITEMS);
        more_gen = entry.more_generation;
        entry.loading = true;
        entry.stale = false;
    });
    if !should_start {
        return;
    }
    if s.mailbox.get_untracked() == target
        && s.conversations.with_untracked(|c| c.is_empty())
    {
        s.loading_list.set(true);
    }
    spawn_app(async move {
        let result = collect_cached_pages(wanted, |chunk_limit, cursor| {
            let query = target.to_query(chunk_limit, cursor, true);
            async move { engine::engine().list(query).await }
        })
        .await;
        apply_first_page_result(target, result, wanted, false, Some(more_gen));
    });
}

/// Reads every conversation of the inbox `target` waiting on the user from what the engine holds;
/// the engine looks up the ones its listings haven't reached in the background and says
/// `conversations` once it has them (MS-548).
fn read_waiting(target: MailboxTarget) {
    spawn_app(async move {
        let mut query = target.to_query(MAX_REFRESH_LIMIT as u32, None, true);
        query.waiting = true;
        let Ok(mut listing) = engine::engine().list(query).await else {
            return;
        };
        store().removing.with_untracked(|removing| {
            if !removing.is_empty() {
                listing.conversations.retain(|c| !removing.contains(&c.id));
            }
        });
        store().waiting_held.update(|map| {
            if map.get(&target) != Some(&listing.conversations) {
                map.insert(target, listing.conversations);
            }
        });
    });
}

/// The conversations the mail list shows: search results, or the selected mailbox's list, the
/// Smart Inbox's followed by the conversations waiting on the user that it hasn't loaded
/// (MS-548); and whether they make a Smart Inbox.
fn shown_conversations(tracked: bool) -> (Vec<Conversation>, bool) {
    let s = store();
    let (search_active, target) = if tracked {
        (s.search_active.get(), s.mailbox.get())
    } else {
        (s.search_active.get_untracked(), s.mailbox.get_untracked())
    };
    if search_active {
        let list = if tracked { s.search_results.get() } else { s.search_results.get_untracked() };
        return (list, false);
    }
    let list = if tracked { s.conversations.get() } else { s.conversations.get_untracked() };
    if !target.is_inbox() {
        return (list, false);
    }
    let held = |map: &HashMap<MailboxTarget, Vec<Conversation>>| with_held_waiting(list, map.get(&target).map_or(&[], Vec::as_slice));
    let list = if tracked { s.waiting_held.with(held) } else { s.waiting_held.with_untracked(held) };
    (list, true)
}

/// `list` followed by the waiting conversations of `held` it doesn't have.
pub fn with_held_waiting(mut list: Vec<Conversation>, held: &[Conversation]) -> Vec<Conversation> {
    let loaded: HashSet<String> = list.iter().map(|c| c.id.clone()).collect();
    list.extend(held.iter().filter(|c| c.waiting && !loaded.contains(&c.id)).cloned());
    list
}

fn fetch_mail_list(target: MailboxTarget) {
    let s = store();
    let mut should_start = true;
    s.list_cache.update(|map| {
        let entry = map.entry(target.clone()).or_default();
        if entry.fetching {
            should_start = false;
            return;
        }
        entry.fetching = true;
    });
    if !should_start {
        return;
    }
    spawn_app(async move {
        let query = target.to_query(PAGE_SIZE, None, false);
        let result = engine::engine().list(query).await;
        apply_first_page_result(target, result, PAGE_SIZE as usize, true, None);
    });
}

fn apply_first_page_result(
    target: MailboxTarget,
    result: Result<crate::engine::Listing, crate::engine::MailError>,
    wanted: usize,
    asked: bool,
    more_gen: Option<u64>,
) {
    let s = store();
    let mut rerun_read = false;
    let mut refresh_tail = false;
    s.list_cache.update(|map| {
        let entry = map.entry(target.clone()).or_default();
        if asked {
            entry.fetching = false;
        } else {
            entry.loading = false;
            rerun_read = std::mem::take(&mut entry.stale);
        }
        match result {
            Ok(mut listing) => {
                let raw_len = listing.conversations.len();
                s.removing.with_untracked(|removing| {
                    if !removing.is_empty() {
                        listing.conversations.retain(|c| !removing.contains(&c.id));
                    }
                });
                let covered_loaded = !asked
                    && more_gen.is_some_and(|g| entry.more_generation == g)
                    && entry.conversations.len() <= wanted;
                let keep_tail = !covered_loaded && listing.next.is_some() && raw_len >= wanted;
                entry.apply_first_page(listing.conversations, listing.next, asked, keep_tail);
                entry.error = None;
                // When a live page-1 fetch preserved loaded older pages (> PAGE_SIZE), refresh
                // the full loaded range from the newly reconciled local engine cache.
                if asked && keep_tail && entry.conversations.len() > raw_len {
                    refresh_tail = true;
                }
            }
            Err(err) => {
                if asked || entry.conversations.is_empty() {
                    entry.error = Some(err.to_string());
                }
            }
        }
    });
    sync_active_list_signals(&target);
    if rerun_read || refresh_tail {
        read_mail_list(target.clone());
    }
    if s.mailbox.get_untracked() == target
        && target.is_inbox()
        && !s.search_active.get_untracked()
        && s.open_bundle.get_untracked().is_none()
    {
        let shown = view_row_count(PagedView::List);
        let has_more = s.next_cursor.with_untracked(|n| n.is_some());
        if has_more && shown < MIN_INITIAL_VISIBLE_ROWS {
            load_more_mail(PagedView::List, false);
        }
    }
}

/// Visible row count of `view` for pagination progress tracking (untracked).
pub fn view_row_count(view: PagedView) -> usize {
    let s = store();
    match view {
        PagedView::List => {
            let (list, smart_inbox) = shown_conversations(false);
            build_mail_rows_from(&list, smart_inbox).len()
        }
        PagedView::Bundle => match s.open_bundle.get_untracked() {
            Some(bundle) => s.conversations.with_untracked(|list| {
                list.iter().filter(|c| bundle.matches(c)).count()
            }),
            None => 0,
        },
    }
}

/// Loads the next older page of conversations for the active mailbox using `next_cursor`.
pub fn load_more_mail(view: PagedView, manual: bool) {
    let s = store();
    if s.search_active.get_untracked() {
        return;
    }
    let target = s.mailbox.get_untracked();
    let shown = view_row_count(view);
    let mut cursor_to_fetch: Option<String> = None;
    s.list_cache.update(|map| {
        let Some(entry) = map.get_mut(&target) else {
            return;
        };
        let Some(cursor) = entry.next_cursor(view, shown, manual) else {
            return;
        };
        entry.loading_more = true;
        entry.more_error = None;
        if manual {
            entry.empty_pages = None;
        }
        cursor_to_fetch = Some(cursor);
    });
    let Some(cursor) = cursor_to_fetch else {
        return;
    };
    sync_active_list_signals(&target);
    spawn_app(async move {
        let query = target.to_query(PAGE_SIZE, Some(cursor), is_shots_mode());
        let result = engine::engine().list(query).await;
        let mut succeeded = false;
        store().list_cache.update(|map| {
            let Some(entry) = map.get_mut(&target) else {
                return;
            };
            entry.loading_more = false;
            match result {
                Ok(mut listing) => {
                    store().removing.with_untracked(|removing| {
                        if !removing.is_empty() {
                            listing.conversations.retain(|c| !removing.contains(&c.id));
                        }
                    });
                    entry.apply_more_page(
                        listing.conversations,
                        listing.next,
                        &listing.failures,
                    );
                    succeeded = true;
                }
                Err(err) => {
                    entry.more_error = Some(err.to_string());
                }
            }
        });
        sync_active_list_signals(&target);
        if succeeded && store().mailbox.get_untracked() == target {
            let after_shown = view_row_count(view);
            let keep_going = {
                let mut next = false;
                store().list_cache.update(|map| {
                    if let Some(entry) = map.get_mut(&target) {
                        next = entry.finish_more_view(view, shown, after_shown);
                    }
                });
                next
            };
            if keep_going {
                load_more_mail(view, false);
            }
        }
    });
}

pub fn select_section(section: Section) {
    let s = store();
    let prev = s.section.get_untracked();
    if section == Section::Settings && prev != Section::Settings {
        s.previous_section.set(prev);
    }
    s.section.set(section);
    match section {
        Section::Mail => {}
        Section::Chat => load_chat_spaces(),
        Section::Calendar => load_calendar(),
        Section::Settings => {
            load_settings();
            load_device_sync();
        }
    }
}

pub fn close_settings() {
    let s = store();
    let prev = s.previous_section.get_untracked();
    let target = if prev == Section::Settings {
        Section::Mail
    } else {
        prev
    };
    select_section(target);
}

pub fn select_mailbox(target: MailboxTarget) {
    let s = store();
    let cached_snapshot = s
        .list_cache
        .with_untracked(|map| map.get(&target).cloned());
    batch(|| {
        s.section.set(Section::Mail);
        s.mailbox.set(target);
        s.open_bundle.set(None);
        s.search_active.set(false);
        s.search_query.set(String::new());
        s.selected_id.set(None);
        s.active_thread.set(None);
        if let Some(snap) = cached_snapshot {
            s.conversations.set(snap.conversations);
            s.next_cursor.set(snap.next);
            s.loading_list.set(snap.loading || snap.fetching);
            s.loading_more.set(snap.loading_more);
            s.more_error.set(snap.more_error);
            s.list_error.set(snap.error);
        } else {
            s.conversations.set(Vec::new());
            s.next_cursor.set(None);
            s.loading_list.set(true);
            s.loading_more.set(false);
            s.more_error.set(None);
            s.list_error.set(None);
        }
    });
    load_mail_list(false);
}
pub fn open_bundle(bundle: SmartBundle) {
    store().open_bundle.set(Some(bundle));
}

pub fn close_bundle() {
    store().open_bundle.set(None);
}

/// Computes the Smart Inbox rows (Waiting on You + Smart Bundles + date-grouped People),
/// or flat date-grouped rows for other mailboxes / search results.
pub fn build_mail_rows() -> Vec<MailListRow> {
    let (list, smart_inbox) = shown_conversations(true);
    build_mail_rows_from(&list, smart_inbox)
}

/// Pure row builder for Smart Inbox or flat date-grouped mailbox lists (testable without UI state).
pub fn build_mail_rows_from(list: &[Conversation], smart_inbox: bool) -> Vec<MailListRow> {
    if list.is_empty() {
        return Vec::new();
    }

    let mut rows = Vec::new();

    if smart_inbox {
        let mut waiting: Vec<Conversation> = Vec::new();
        let mut categorizing: Vec<&Conversation> = Vec::new();
        let mut bundle_order: Vec<Category> = Vec::new();
        let mut bundle_members: HashMap<Category, Vec<&Conversation>> = HashMap::new();
        let mut people: Vec<Conversation> = Vec::new();

        for c in list {
            if c.waiting {
                waiting.push(c.clone());
                continue;
            }
            if c.categorizing {
                categorizing.push(c);
                continue;
            }
            if let Some(cat) = c.bundle() {
                let members = bundle_members.entry(cat).or_default();
                if members.is_empty() {
                    bundle_order.push(cat);
                }
                members.push(c);
            } else {
                people.push(c.clone());
            }
        }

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

        let make_bundle_row = |bundle: SmartBundle, matching: &[&Conversation]| -> MailListRow {
            let unread = matching.iter().filter(|c| c.unread).count();
            let mut seen_senders: Vec<String> = Vec::new();
            for c in matching {
                let name = engine::conversation_sender(c);
                if !seen_senders.contains(&name) && seen_senders.len() < 4 {
                    seen_senders.push(name);
                }
            }
            let latest_when = matching
                .first()
                .map(|c| c.when.clone())
                .unwrap_or_default();
            MailListRow::Bundle {
                bundle,
                count: matching.len(),
                unread,
                senders: seen_senders.join(", "),
                latest_when,
            }
        };

        // Newly arrived untagged mail folds into Categorizing first, then service categories
        // (Notification, Newsletter, Invitation) newest-bundle-first.
        let mut bundle_rows = Vec::new();
        if !categorizing.is_empty() {
            bundle_rows.push(make_bundle_row(SmartBundle::Categorizing, &categorizing));
        }
        for cat in bundle_order {
            let Some(matching) = bundle_members.get(&cat) else {
                continue;
            };
            if matching.is_empty() {
                continue;
            }
            bundle_rows.push(make_bundle_row(SmartBundle::Category(cat), matching));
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

        append_date_grouped(&mut rows, &people);
    } else {
        append_date_grouped(&mut rows, list);
    }

    rows
}

fn append_date_grouped(rows: &mut Vec<MailListRow>, list: &[Conversation]) {
    let mut idx = 0;
    let mut group_idx = 0usize;
    while idx < list.len() {
        let sec = if list[idx].section.is_empty() {
            "Messages"
        } else {
            list[idx].section.as_str()
        };
        let start = idx;
        while idx < list.len() {
            let cur = if list[idx].section.is_empty() {
                "Messages"
            } else {
                list[idx].section.as_str()
            };
            if cur != sec {
                break;
            }
            idx += 1;
        }
        let count = idx - start;
        rows.push(MailListRow::SectionHeader {
            key: format!("date-{sec}-{group_idx}"),
            title: sec.to_owned(),
            count,
            waiting: false,
        });
        group_idx += 1;
        for conv in &list[start..idx] {
            rows.push(MailListRow::Conversation(conv.clone()));
        }
    }
}

/// Conversations inside the currently open Smart Bundle layer (excludes Waiting items, matching GPUI).
pub fn bundle_conversations(bundle: SmartBundle) -> Vec<Conversation> {
    store()
        .conversations
        .get()
        .into_iter()
        .filter(|c| bundle.matches(c))
        .collect()
}

pub fn select_conversation(id: String) {
    let s = store();
    let was_unread = s
        .conversations
        .with_untracked(|list| list.iter().find(|c| c.id == id).is_some_and(|c| c.unread));

    batch(|| {
        if s.selected_id.with_untracked(|cur| cur.as_deref() != Some(id.as_str())) {
            s.selected_id.set(Some(id.clone()));
        }
        if !s.loading_thread.get_untracked() {
            s.loading_thread.set(true);
        }
        if s.thread_error.with_untracked(Option::is_some) {
            s.thread_error.set(None);
        }
        if s.quick_reply.with_untracked(|q| !q.is_empty()) {
            s.quick_reply.set(String::new());
        }
        if s.unfolded_messages.with_untracked(|m| !m.is_empty()) {
            s.unfolded_messages.set(HashMap::new());
        }
        if s.headers_open.with_untracked(|m| !m.is_empty()) {
            s.headers_open.set(HashSet::new());
        }
        if s.quotes_open.with_untracked(|m| !m.is_empty()) {
            s.quotes_open.set(HashSet::new());
        }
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
                        let st = store();
                        if st.active_thread.with_untracked(|cur| cur.as_ref() != Some(&thread)) {
                            st.active_thread.set(Some(thread));
                        }
                        if st.loading_thread.get_untracked() {
                            st.loading_thread.set(false);
                        }
                        if st.thread_error.with_untracked(|cur| cur.is_some()) {
                            st.thread_error.set(None);
                        }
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
    archive_many(vec![id]);
}

pub fn trash(id: String) {
    trash_many(vec![id]);
}

pub fn restore(id: String) {
    restore_many(vec![id]);
}

pub fn resolve_waiting(id: String) {
    set_waiting_many(vec![id], false);
}

pub fn toggle_waiting(id: String) {
    let next = !find_conversation(&id).is_some_and(|c| c.waiting);
    set_waiting_many(vec![id], next);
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
    s.list_cache.update(|map| {
        for cached in map.values_mut() {
            if let Some(c) = cached.conversations.iter_mut().find(|c| c.id == id) {
                f(c);
            }
        }
    });
    if s.search_results
        .with_untracked(|list| list.iter().any(|c| c.id == id))
    {
        s.search_results.update(|list| {
            if let Some(c) = list.iter_mut().find(|c| c.id == id) {
                f(c);
            }
        });
    }
    if s.waiting_held
        .with_untracked(|map| map.values().flatten().any(|c| c.id == id))
    {
        s.waiting_held.update(|map| {
            for c in map.values_mut().flatten().filter(|c| c.id == id) {
                f(c);
            }
        });
    }
}

/// Picks the next visible conversation after removing `removed_ids` from `visible_ids`: the first
/// staying conversation after the last removed item, else the nearest staying item before the first.
pub(crate) fn next_visible_after_removal(
    visible_ids: &[String],
    removed_ids: &HashSet<&str>,
) -> Option<String> {
    let last = visible_ids
        .iter()
        .rposition(|id| removed_ids.contains(id.as_str()));
    let first = visible_ids
        .iter()
        .position(|id| removed_ids.contains(id.as_str()));
    last.and_then(|last| {
        visible_ids[last + 1..]
            .iter()
            .find(|id| !removed_ids.contains(id.as_str()))
    })
    .or_else(|| {
        first.and_then(|first| {
            visible_ids[..first]
                .iter()
                .rev()
                .find(|id| !removed_ids.contains(id.as_str()))
        })
    })
    .cloned()
}

/// Ordered conversation IDs currently visible in the active mail list, open Smart Bundle, or search.
fn active_visible_conversation_ids() -> Vec<String> {
    let s = store();
    if let Some(bundle) = s.open_bundle.get_untracked() {
        return s.conversations.with_untracked(|list| {
            list.iter()
                .filter(|c| bundle.matches(c))
                .map(|c| c.id.clone())
                .collect()
        });
    }
    let (list, smart_inbox) = shown_conversations(false);
    build_mail_rows_from(&list, smart_inbox)
        .into_iter()
        .filter_map(|row| match row {
            MailListRow::Conversation(c) => Some(c.id),
            _ => None,
        })
        .collect()
}

fn clear_removing(ids: &[String]) {
    store().removing.update(|set| {
        for id in ids {
            set.remove(id);
        }
    });
}

/// Removes `ids` from the active lists in one batch without resetting scroll or closing an
/// unrelated reader; if the open conversation (or keyboard focus) was among `ids`, advances
/// smoothly to the next staying conversation in the active view (main list, Smart Bundle, or
/// search results) in a single step (MS-472).
fn remove_conversations_preserving_reader(ids: &[String]) {
    let s = store();
    let gone: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let visible_ids = active_visible_conversation_ids();
    let selected_removed = s
        .selected_id
        .get_untracked()
        .as_deref()
        .is_some_and(|id| gone.contains(id));
    let focused_removed = s
        .focused_id
        .get_untracked()
        .as_deref()
        .is_some_and(|id| gone.contains(id));
    let next_id = if selected_removed || focused_removed {
        next_visible_after_removal(&visible_ids, &gone)
    } else {
        None
    };

    let active_target = s.mailbox.get_untracked();
    batch(|| {
        s.removing.update(|set| {
            set.extend(ids.iter().cloned());
        });
        s.conversations
            .update(|list| list.retain(|c| !gone.contains(c.id.as_str())));
        s.list_cache.update(|map| {
            if let Some(cached) = map.get_mut(&active_target) {
                cached
                    .conversations
                    .retain(|c| !gone.contains(c.id.as_str()));
            }
            invalidate_list_cache_freshness(map, Some(&active_target));
        });
        s.search_results
            .update(|list| list.retain(|c| !gone.contains(c.id.as_str())));
        s.waiting_held.update(|map| {
            for list in map.values_mut() {
                list.retain(|c| !gone.contains(c.id.as_str()));
            }
        });
        if selected_removed || focused_removed {
            s.focused_id.set(next_id.clone());
        }
    });

    if selected_removed {
        if let Some(next_id) = next_id {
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
            s.waiting_held
                .with_untracked(|map| map.values().flatten().find(|c| c.id == id).cloned())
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
                if !res.failed.is_empty() {
                    for f in &res.failed {
                        mutate_conversation_by_id(&f.id, |c| c.waiting = !waiting);
                    }
                    let err = res
                        .failed
                        .first()
                        .map(|f| f.message.as_str())
                        .unwrap_or("unknown error");
                    show_toast(format!("Tag update failed: {err}"), None, true);
                    return;
                }
                let msg = if waiting {
                    if count == 1 {
                        "Marked as Waiting on you".to_owned()
                    } else {
                        format!("Marked {count} as Waiting on you")
                    }
                } else if count == 1 {
                    "Resolved Waiting on you".to_owned()
                } else {
                    format!("Resolved Waiting on you ({count})")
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
    remove_conversations_preserving_reader(&ids);
    let count = ids.len();
    spawn_app(async move {
        let result = engine::engine().archive(ids.clone()).await;
        clear_removing(&ids);
        match result {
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
                refresh_active_search();
                show_toast(format!("Archive failed: {err}"), None, true);
            }
        }
    });
}

pub fn restore_many(ids: Vec<String>) {
    if ids.is_empty() {
        return;
    }
    remove_conversations_preserving_reader(&ids);
    let count = ids.len();
    spawn_app(async move {
        let result = engine::engine().restore(ids.clone()).await;
        clear_removing(&ids);
        match result {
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
                refresh_active_search();
                show_toast(format!("Restore failed: {err}"), None, true);
            }
        }
    });
}

pub fn trash_many(ids: Vec<String>) {
    if ids.is_empty() {
        return;
    }
    remove_conversations_preserving_reader(&ids);
    let count = ids.len();
    spawn_app(async move {
        let result = engine::engine().trash(ids.clone(), true).await;
        clear_removing(&ids);
        match result {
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
                refresh_active_search();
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
            Ok(mut listing) => {
                let st = store();
                st.removing.with_untracked(|removing| {
                    if !removing.is_empty() {
                        listing.conversations.retain(|c| !removing.contains(&c.id));
                    }
                });
                if st.search_query.get_untracked().trim() == trimmed {
                    st.search_results.set(listing.conversations);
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
        s.search_refresh_stale.set(false);
    });
}

/// Silently re-runs the active local cached search (`search_active == true`) when mail/tag/sync
/// state changes, coalescing rapid bursts so search rows never stay stale.
pub fn refresh_active_search() {
    let s = store();
    if !s.search_active.get_untracked() {
        return;
    }
    let trimmed = s.search_query.get_untracked().trim().to_owned();
    if trimmed.is_empty() {
        return;
    }
    if s.search_refreshing.get_untracked() {
        s.search_refresh_stale.set(true);
        return;
    }
    s.search_refreshing.set(true);
    s.search_refresh_stale.set(false);
    spawn_app(async move {
        let res = engine::engine()
            .search(trimmed.clone(), None, 50, true, true)
            .await;
        let st = store();
        st.search_refreshing.set(false);
        let rerun = st.search_refresh_stale.get_untracked();
        st.search_refresh_stale.set(false);
        if let Ok(mut listing) = res {
            st.removing.with_untracked(|removing| {
                if !removing.is_empty() {
                    listing.conversations.retain(|c| !removing.contains(&c.id));
                }
            });
            if st.search_active.get_untracked()
                && st.search_query.get_untracked().trim() == trimmed
                && st.search_results.with_untracked(|cur| *cur != listing.conversations)
            {
                st.search_results.set(listing.conversations);
            }
        }
        if rerun {
            refresh_active_search();
        }
    });
}

pub fn refresh_all() {
    show_toast("Syncing mail…", None, false);
    invalidate_other_list_caches();
    spawn_app(async move {
        let _ = engine::engine().refresh().await;
        reload_mail_list(false);
        load_mailboxes();
        refresh_active_search();
    });
}

/// Re-authenticates an existing account in place (from the inbox notice banner or sidebar).
/// Falls back to opening Settings when no saved OAuth client/secret is available (`missing_client`).
pub fn reauth_account(account_id: String) {
    let s = store();
    if s.reauthing_account.get_untracked().is_some() {
        return;
    }
    s.reauthing_account.set(Some(account_id.clone()));
    show_toast("Opening browser to sign in again…", None, false);
    spawn_app(async move {
        let res = engine::engine()
            .reauth_account(account_id.clone(), None, None)
            .await;
        store().reauthing_account.set(None);
        match res {
            Ok(acc) => {
                let name = if acc.label.is_empty() {
                    acc.id.clone()
                } else {
                    acc.label.clone()
                };
                show_toast(format!("Signed in again as {name}."), None, false);
                load_accounts();
                load_mailboxes();
                load_status();
                reload_mail_list(true);
                load_chat_spaces();
                load_calendar();
            }
            Err(err) => {
                if err.code() == "missing_client" {
                    select_section(Section::Settings);
                }
                show_toast(err.to_string(), None, true);
            }
        }
    });
}

/// Callbacks registered once by `mailstream-nsh-compose` so `store` and other UI crates can
/// trigger compose actions without depending on the compose crate.
#[derive(Clone, Copy)]
pub struct ComposeHooks {
    pub open_new: fn(),
    pub open_reply: fn(&Thread, bool),
    pub open_forward: fn(&Thread),
    pub open_moved_reply: fn(&Thread, String, bool),
    pub send_active: fn(),
}

static COMPOSE_HOOKS: std::sync::OnceLock<ComposeHooks> = std::sync::OnceLock::new();

pub fn register_compose_hooks(hooks: ComposeHooks) {
    let _ = COMPOSE_HOOKS.set(hooks);
}

pub fn open_compose_new() {
    if let Some(h) = COMPOSE_HOOKS.get() {
        (h.open_new)();
    }
}

pub fn open_compose_reply(thread: &Thread, all: bool) {
    if let Some(h) = COMPOSE_HOOKS.get() {
        (h.open_reply)(thread, all);
    }
}

pub fn open_compose_forward(thread: &Thread) {
    if let Some(h) = COMPOSE_HOOKS.get() {
        (h.open_forward)(thread);
    }
}

pub fn move_quick_reply_to_compose() {
    let s = store();
    let Some(thread) = s.active_thread.get_untracked() else {
        return;
    };
    let body = s.quick_reply.get_untracked();
    s.quick_reply.set(String::new());
    s.quick_reply_focused.set(false);
    if let Some(h) = COMPOSE_HOOKS.get() {
        (h.open_moved_reply)(&thread, body, false);
    }
}

pub fn send_compose() {
    if let Some(h) = COMPOSE_HOOKS.get() {
        (h.send_active)();
    }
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

pub fn load_chat_messages(account: String, space: String) {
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
                    if was_empty && !crate::layout::is_compact() {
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
/// Whether any setting that alters how mail list rows or Smart Bundles render changed between
/// `prev` and `next` (e.g. toggling `aiTagging.enabled` remotely via Sync Group).
pub(crate) fn list_affecting_settings_changed(prev: &Settings, next: &Settings) -> bool {
    const KEYS: [&str; 3] = [
        "aiTagging.enabled",
        "aiTagging.devicesMode",
        "aiTagging.devices",
    ];
    fn lookup<'a>(settings: &'a Settings, key: &str) -> Option<&'a SettingValue> {
        settings
            .settings
            .iter()
            .find(|e| e.key == key)
            .map(|e| &e.value)
    }
    KEYS.iter().any(|key| lookup(prev, key) != lookup(next, key))
}

pub fn load_settings() {
    load_settings_inner(false);
}

fn load_settings_inner(from_event: bool) {
    let seq_before = READER_RENDERER_SAVE_SEQ.load(std::sync::atomic::Ordering::SeqCst);
    spawn_app(async move {
        if let Ok(settings) = engine::engine().settings().await {
            let prev_settings = store().settings.get_untracked();
            if let Some(SettingValue::Flag { enabled }) = settings
                .settings
                .iter()
                .find(|e| e.key == "gpui.showFrameRate")
                .map(|e| &e.value)
                && store().fps_on.get_untracked() != *enabled
            {
                set_fps(*enabled);
            }
            if env_reader_renderer().is_none()
                && READER_RENDERER_SAVES_IN_FLIGHT.load(std::sync::atomic::Ordering::SeqCst) == 0
                && READER_RENDERER_SAVE_SEQ.load(std::sync::atomic::Ordering::SeqCst) == seq_before
                && let Some(SettingValue::Text { text }) = settings
                    .settings
                    .iter()
                    .find(|e| e.key == READER_RENDERER_KEY)
                    .map(|e| &e.value)
            {
                let next = ReaderRenderer::from_name(Some(text));
                if store().reader_renderer.get_untracked() != next {
                    set_reader_renderer(next);
                }
            }
            let should_reload_list = match prev_settings.as_ref() {
                Some(prev) => list_affecting_settings_changed(prev, &settings),
                None => from_event,
            };
            store().settings.set(Some(settings));
            if should_reload_list {
                invalidate_other_list_caches();
                reload_mail_list(true);
                refresh_active_search();
            }
        }
    });
}

pub fn load_device_sync() {
    spawn_app(async move {
        match engine::engine().sync_status().await {
            Ok(status) => {
                let s = store();
                batch(|| {
                    s.device_sync.set(Some(status));
                    s.device_sync_error.set(None);
                });
            }
            Err(err) => {
                store().device_sync_error.set(Some(err.to_string()));
            }
        }
    });
}

/// Reloads settings, accounts, mailboxes, mail list, chat, calendar, and status after a sync
/// group change that may have delivered synced accounts or preferences from peers.
pub fn refresh_after_sync_change() {
    invalidate_other_list_caches();
    load_settings();
    load_accounts();
    load_mailboxes();
    load_status();
    reload_mail_list(true);
    refresh_active_search();
    load_chat_spaces();
    load_calendar();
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

pub fn set_reader_renderer(renderer: ReaderRenderer) {
    READER_RENDERER_SAVE_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    store().reader_renderer.set(renderer);
}

pub fn save_reader_renderer(renderer: ReaderRenderer) {
    set_reader_renderer(renderer);
    READER_RENDERER_SAVES_IN_FLIGHT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    spawn_app(async move {
        let res = engine::engine()
            .set_setting(
                READER_RENDERER_KEY.to_owned(),
                SettingValue::Text {
                    text: renderer.as_setting_value().to_owned(),
                },
            )
            .await;
        READER_RENDERER_SAVES_IN_FLIGHT.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        match res {
            Ok(_) => load_settings(),
            Err(err) => show_toast(format!("Setting failed: {err}"), None, true),
        }
    });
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

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_conv(
        id: &str,
        date: &str,
        section: &str,
        category: Option<Category>,
        waiting: bool,
    ) -> Conversation {
        Conversation {
            id: id.to_owned(),
            account: "sam@example.com".to_owned(),
            subject: format!("Subject {id}"),
            date: Some(date.to_owned()),
            from: None,
            from_me: false,
            peers: Vec::new(),
            participants: vec!["Sender".to_owned()],
            message_count: 1,
            unread: false,
            starred: false,
            has_attachment: false,
            mailboxes: vec![MailboxRole::Inbox],
            snippet: Some("Preview".to_owned()),
            category,
            waiting,
            labels: Vec::new(),
            categorizing: false,
            started: false,
            tag: String::new(),
            title: format!("Subject {id}"),
            when: "10:00".to_owned(),
            section: section.to_owned(),
            avatar: Default::default(),
        }
    }

    #[test]
    fn first_page_keeps_loaded_tail_and_more_page_deduplicates() {
        let mut list = CachedMailboxList::default();
        let page1: Vec<Conversation> = (0..100)
            .map(|i| {
                fake_conv(
                    &format!("c-{i:03}"),
                    &format!("2026-12-09T{:02}:{:02}:00Z", 23 - (i / 60), 59 - (i % 60)),
                    "Today",
                    Some(Category::People),
                    false,
                )
            })
            .collect();
        list.apply_first_page(page1.clone(), Some("cursor-2".to_owned()), true, false);
        assert_eq!(list.conversations.len(), 100);
        assert_eq!(list.next.as_deref(), Some("cursor-2"));

        let page2: Vec<Conversation> = (95..150)
            .map(|i| {
                fake_conv(
                    &format!("c-{i:03}"),
                    &format!("2026-12-08T{:02}:{:02}:00Z", 23 - (i / 60), 59 - (i % 60)),
                    "Yesterday",
                    Some(Category::People),
                    false,
                )
            })
            .collect();
        assert!(list.apply_more_page(page2, Some("cursor-3".to_owned()), &[]));
        assert_eq!(list.conversations.len(), 150, "older page appends without duplicates");
        assert_eq!(list.next.as_deref(), Some("cursor-3"));

        // Refreshing page 1 with keep_tail=true preserves the 50 older conversations.
        list.apply_first_page(page1, Some("cursor-2".to_owned()), false, true);
        assert_eq!(
            list.conversations.len(),
            150,
            "background refresh must not truncate previously loaded older pages"
        );
        assert_eq!(list.next.as_deref(), Some("cursor-3"));
    }

    #[test]
    fn auto_empty_pages_pauses_after_limit_and_manual_resumes() {
        let mut list = CachedMailboxList {
            next: Some("cur".to_owned()),
            ..Default::default()
        };
        assert!(list.finish_more_view(PagedView::List, 10, 10));
        assert!(list.finish_more_view(PagedView::List, 10, 10));
        assert!(
            !list.finish_more_view(PagedView::List, 10, 10),
            "pauses auto paging after AUTO_EMPTY_PAGES empty pages"
        );
        assert!(list.next_cursor(PagedView::List, 10, false).is_none());
        assert_eq!(
            list.next_cursor(PagedView::List, 10, true).as_deref(),
            Some("cur"),
            "manual click still loads older mail"
        );
    }

    #[test]
    fn waiting_on_you_adds_held_waiting_conversations_once() {
        let loaded = vec![
            fake_conv("w1", "2026-12-09T12:00:00Z", "Today", Some(Category::People), true),
            fake_conv("p1", "2026-12-09T10:00:00Z", "Today", Some(Category::People), false),
        ];
        // The engine's waiting list repeats a loaded one, and holds one resolved a moment ago.
        let held = vec![
            fake_conv("w1", "2026-12-09T12:00:00Z", "Today", Some(Category::People), true),
            fake_conv("w9", "2026-10-20T09:00:00Z", "October", Some(Category::People), true),
            fake_conv("r9", "2026-10-19T09:00:00Z", "October", Some(Category::People), false),
        ];
        let rows = build_mail_rows_from(&with_held_waiting(loaded, &held), true);
        let ids: Vec<&str> = rows
            .iter()
            .filter_map(|row| match row {
                MailListRow::Conversation(c) => Some(c.id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(ids, ["w1", "w9", "p1"]);
        assert!(matches!(
            &rows[0],
            MailListRow::SectionHeader { waiting: true, count: 2, .. }
        ));
    }

    #[test]
    fn smart_inbox_does_not_drop_or_duplicate_waiting_and_bundles() {
        let convs = vec![
            fake_conv("w1", "2026-12-09T12:00:00Z", "Today", Some(Category::Notification), true),
            fake_conv("n1", "2026-12-09T11:00:00Z", "Today", Some(Category::Notification), false),
            fake_conv("p1", "2026-12-09T10:00:00Z", "Today", Some(Category::People), false),
            fake_conv("u1", "2026-12-09T09:00:00Z", "Today", None, false),
        ];
        let rows = build_mail_rows_from(&convs, true);
        let conv_ids: Vec<&str> = rows
            .iter()
            .filter_map(|r| match r {
                MailListRow::Conversation(c) => Some(c.id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(conv_ids, vec!["w1", "p1", "u1"]);
        let notif_bundle = rows.iter().find_map(|r| match r {
            MailListRow::Bundle {
                bundle: SmartBundle::Category(Category::Notification),
                count,
                ..
            } => Some(*count),
            _ => None,
        });
        assert_eq!(
            notif_bundle,
            Some(1),
            "waiting notification stays in Waiting on you and is not duplicated in bundle"
        );
    }

    #[test]
    fn smart_inbox_folds_categorizing_conversations_into_bundle() {
        let mut pending_people = fake_conv("c1", "2026-12-09T12:00:00Z", "Today", Some(Category::People), false);
        pending_people.categorizing = true;
        let mut pending_none = fake_conv("c2", "2026-12-09T11:30:00Z", "Today", None, false);
        pending_none.categorizing = true;
        let tagged_people = fake_conv("p1", "2026-12-09T10:00:00Z", "Today", Some(Category::People), false);
        let tagged_notif = fake_conv("n1", "2026-12-09T09:00:00Z", "Today", Some(Category::Notification), false);

        let convs = vec![pending_people, pending_none, tagged_people, tagged_notif];
        let rows = build_mail_rows_from(&convs, true);

        let conv_ids: Vec<&str> = rows
            .iter()
            .filter_map(|r| match r {
                MailListRow::Conversation(c) => Some(c.id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(conv_ids, vec!["p1"], "pending mail must not flood the main People list");

        let bundles: Vec<(SmartBundle, usize)> = rows
            .iter()
            .filter_map(|r| match r {
                MailListRow::Bundle { bundle, count, .. } => Some((*bundle, *count)),
                _ => None,
            })
            .collect();
        assert_eq!(
            bundles,
            vec![
                (SmartBundle::Categorizing, 2),
                (SmartBundle::Category(Category::Notification), 1),
            ]
        );
    }

    #[test]
    fn starred_unified_query_targets_starred_mailbox() {
        let q = MailboxTarget::Unified(MailboxRole::Starred).to_query(PAGE_SIZE, None, true);
        assert_eq!(q.mailboxes, vec!["starred"]);
        assert_eq!(q.limit, PAGE_SIZE);
    }

    #[test]
    fn invalidate_list_cache_clears_other_folders_fetched_while_keeping_rows() {
        let inbox = MailboxTarget::Unified(MailboxRole::Inbox);
        let archive = MailboxTarget::Unified(MailboxRole::Archive);
        let trash = MailboxTarget::Unified(MailboxRole::Trash);
        let now = Instant::now();
        let mut map = HashMap::new();
        map.insert(
            inbox.clone(),
            CachedMailboxList {
                conversations: vec![fake_conv("i1", "2026-12-09T12:00:00Z", "Today", None, false)],
                fetched: Some(now),
                ..Default::default()
            },
        );
        map.insert(
            archive.clone(),
            CachedMailboxList {
                conversations: vec![fake_conv("a1", "2026-12-09T11:00:00Z", "Today", None, false)],
                fetched: Some(now),
                ..Default::default()
            },
        );
        map.insert(
            trash.clone(),
            CachedMailboxList {
                conversations: vec![fake_conv("t1", "2026-12-09T10:00:00Z", "Today", None, false)],
                fetched: Some(now),
                ..Default::default()
            },
        );

        invalidate_list_cache_freshness(&mut map, Some(&inbox));

        assert!(map[&inbox].fetched.is_some(), "active mailbox keeps fetched timestamp");
        assert!(map[&archive].fetched.is_none(), "archive cache must be invalidated");
        assert!(map[&trash].fetched.is_none(), "trash cache must be invalidated");
        assert_eq!(map[&archive].conversations.len(), 1, "archive rows stay cached for instant navigation display");
        assert_eq!(map[&trash].conversations.len(), 1, "trash rows stay cached for instant navigation display");
    }

    #[test]
    fn collect_cached_pages_refreshes_deep_tail_beyond_200_and_drops_deleted_rows() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let mut list = CachedMailboxList::default();
        // Simulate 350 loaded conversations across 4 pages.
        let initial: Vec<Conversation> = (0..350)
            .map(|i| {
                let mut c = fake_conv(
                    &format!("c-{i:03}"),
                    &format!("2026-12-{:02}T{:02}:{:02}:00Z", 20 - (i / 144), 23 - ((i % 144) / 6), 59 - (i % 6)),
                    "Earlier",
                    Some(Category::People),
                    false,
                );
                c.unread = true;
                c
            })
            .collect();
        list.apply_first_page(initial[0..100].to_vec(), Some("cur-100".into()), true, false);
        list.apply_more_page(initial[100..200].to_vec(), Some("cur-200".into()), &[]);
        list.apply_more_page(initial[200..300].to_vec(), Some("cur-300".into()), &[]);
        list.apply_more_page(initial[300..350].to_vec(), Some("cur-350".into()), &[]);
        assert_eq!(list.conversations.len(), 350);

        // On remote sync: c-250 was marked read, c-320 was starred, and c-340 was archived/removed.
        let mut engine_cache = initial.clone();
        engine_cache[250].unread = false;
        engine_cache[320].starred = true;
        engine_cache.remove(340); // 349 items left in cache, with older pages still on server.

        let calls = std::cell::RefCell::new(Vec::<(u32, Option<String>)>::new());
        let listing = rt
            .block_on(collect_cached_pages(350, |limit, cursor| {
                calls.borrow_mut().push((limit, cursor.clone()));
                let start = cursor
                    .as_deref()
                    .and_then(|c| c.strip_prefix("idx:"))
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(0);
                let end = (start + limit as usize).min(engine_cache.len());
                let page = engine_cache[start..end].to_vec();
                let next = Some(format!("idx:{end}"));
                async move {
                    Ok(crate::engine::Listing {
                        conversations: page,
                        next,
                        failures: Vec::new(),
                    })
                }
            }))
            .unwrap();

        assert_eq!(calls.borrow().len(), 2, "350 items read in 2 chunks (200 + 150)");
        assert_eq!(calls.borrow()[0].0, 200);
        assert_eq!(calls.borrow()[1].0, 150);
        assert_eq!(listing.conversations.len(), 349);

        // Applying full cached refresh (keep_tail = false) updates deep rows and drops removed c-340.
        list.apply_first_page(listing.conversations, listing.next, false, false);
        assert_eq!(list.conversations.len(), 349);
        assert!(
            !list.conversations.iter().find(|c| c.id == "c-250").unwrap().unread,
            "conversation beyond 200 must pick up read status change"
        );
        assert!(
            list.conversations.iter().find(|c| c.id == "c-320").unwrap().starred,
            "conversation beyond 300 must pick up starred status change"
        );
        assert!(
            !list.conversations.iter().any(|c| c.id == "c-340"),
            "archived/deleted conversation in deep tail must be removed"
        );
        assert_eq!(list.next.as_deref(), Some("idx:349"));
    }

    #[test]
    fn lifecycle_network_and_wake_trackers_avoid_startup_noise_and_trigger_on_transitions() {
        // Mobile lifecycle: Active startup is no-op; Background pauses; Background -> Active resumes.
        let mut mobile = LifecycleTracker::new(false);
        assert_eq!(mobile.update(Lifecycle::Active), LifecycleAction::None);
        assert_eq!(mobile.update(Lifecycle::Inactive), LifecycleAction::None);
        assert_eq!(mobile.update(Lifecycle::Active), LifecycleAction::None);
        assert_eq!(mobile.update(Lifecycle::Background), LifecycleAction::EnterBackground);
        assert_eq!(mobile.update(Lifecycle::Background), LifecycleAction::None);
        assert_eq!(mobile.update(Lifecycle::Inactive), LifecycleAction::None);
        assert_eq!(mobile.update(Lifecycle::Active), LifecycleAction::ResumeFromBackground);
        assert_eq!(mobile.update(Lifecycle::Active), LifecycleAction::None);

        // Desktop lifecycle: hidden/occluded Background keeps engine foreground, but returning to Active refreshes.
        let mut desktop = LifecycleTracker::new(true);
        assert_eq!(desktop.update(Lifecycle::Active), LifecycleAction::None);
        assert_eq!(desktop.update(Lifecycle::Background), LifecycleAction::None);
        assert_eq!(desktop.update(Lifecycle::Active), LifecycleAction::ResumeFromBackground);

        // Network tracker: ignores initial report and startup Unknown -> Wifi; triggers on route switch & recovery.
        let mut net = NetworkTracker::default();
        assert!(!net.update(Network::new(NetworkKind::Unknown)));
        assert!(!net.update(Network::new(NetworkKind::Wifi)));
        assert!(net.update(Network::new(NetworkKind::Cellular)));
        assert!(net.update(Network::new(NetworkKind::Wifi)));
        assert!(!net.update(Network::new(NetworkKind::None)));
        assert!(net.update(Network::new(NetworkKind::Wifi)));
        assert!(!net.update(Network::new(NetworkKind::Wifi).constrained(true)));
        assert!(net.update(Network::new(NetworkKind::Wifi).expensive(true)));

        // Wake tracker: ignores initial 0, triggers on every increment.
        let mut wake = WakeTracker::default();
        assert!(!wake.update(0));
        assert!(!wake.update(0));
        assert!(wake.update(1));
        assert!(!wake.update(1));
        assert!(wake.update(2));
    }

    #[test]
    fn list_affecting_settings_changed_detects_ai_tagging_toggle_only() {
        let make = |ai_enabled: bool, fps: bool| Settings {
            file: String::new(),
            settings: vec![
                SettingEntry {
                    key: "aiTagging.enabled".into(),
                    value: SettingValue::Flag { enabled: ai_enabled },
                    default_value: SettingValue::Flag { enabled: true },
                    changed: !ai_enabled,
                    summary: String::new(),
                    minimum: None,
                    maximum: None,
                    choices: Vec::new(),
                    sync_scope: SyncScope::UserScalar,
                },
                SettingEntry {
                    key: "gpui.showFrameRate".into(),
                    value: SettingValue::Flag { enabled: fps },
                    default_value: SettingValue::Flag { enabled: false },
                    changed: fps,
                    summary: String::new(),
                    minimum: None,
                    maximum: None,
                    choices: Vec::new(),
                    sync_scope: SyncScope::Device,
                },
            ],
            issues: Vec::new(),
        };
        assert!(!list_affecting_settings_changed(&make(true, false), &make(true, true)));
        assert!(list_affecting_settings_changed(&make(true, false), &make(false, false)));
    }

    #[test]
    fn next_visible_after_removal_advances_cleanly_for_single_and_batch_removals() {
        let visible: Vec<String> = ["a", "b", "c", "d", "e"]
            .into_iter()
            .map(String::from)
            .collect();

        // Removing a middle item picks the following item.
        assert_eq!(
            next_visible_after_removal(&visible, &HashSet::from(["b"])).as_deref(),
            Some("c")
        );
        // Removing the last item falls back to the nearest preceding item.
        assert_eq!(
            next_visible_after_removal(&visible, &HashSet::from(["e"])).as_deref(),
            Some("d")
        );
        // Batch-removing non-contiguous or contiguous runs skips all removed items in one step.
        assert_eq!(
            next_visible_after_removal(&visible, &HashSet::from(["b", "c"])).as_deref(),
            Some("d")
        );
        assert_eq!(
            next_visible_after_removal(&visible, &HashSet::from(["c", "d", "e"])).as_deref(),
            Some("b")
        );
        // Removing every visible item returns None.
        assert_eq!(
            next_visible_after_removal(&visible, &HashSet::from(["a", "b", "c", "d", "e"])),
            None
        );
    }
}
