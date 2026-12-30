//! Receiving mail, as the Swift engine's `MailStore` and its control commands do it
//! (`Sources/MailstreamKit/Store/MailStore.swift`, `Control/MailStore+Control.swift`,
//! `Control/ControlService.swift`): the accounts with their identities and mailboxes, every
//! mailbox's listing (memory, then mail.db, then the provider), conversations threaded from them,
//! and the commands `mailboxes`, `mail.list`, `mail.search`, `mail.show` and `mail.previews`.
//!
//! Listings paint from mail.db before any request: a listing read from disk is kept in memory,
//! fetched pages merge into it and are written back whole, so mail once fetched stays listed and
//! a cached listing is served without asking the provider again.
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use futures::future::{BoxFuture, Shared};
use futures::stream::{FuturesUnordered, StreamExt};
use futures::FutureExt;
use serde_json::{Map, Value, json};

use crate::accounts::Accounts;
use crate::answers;
use crate::api::{Api, ApiError, Priority};
use crate::backend::{Backend, Endpoints};
use crate::cache::{CachedListing, MailCache};
use crate::commands::Arguments;
use crate::content::Contents;
use crate::model::{
    Account, Address, Conversation, DISTANT_FUTURE, DISTANT_PAST, Date, Envelope, MailMessage, Mailbox, MailboxKey,
    MailboxRole, date_from_unix, iso8601, now, unix_seconds,
};
use crate::settings::{Setting, Settings};
use crate::tokens::Tokens;
use crate::tagging::{Candidates, Category, ConversationTag, Tagging};
use crate::{EngineError, Events, threader};

mod actions;
mod autoread;
pub use autoread::AutoReadReason;
mod contacts;
mod overlay;
mod pending;
mod sending;
pub use sending::pick_reply_from;
mod started;
mod undo;
mod waiting;
#[cfg(test)]
mod action_tests;
#[cfg(test)]
mod autoread_tests;
#[cfg(test)]
mod interop_tests;
#[cfg(test)]
mod pending_tests;
#[cfg(test)]
mod started_tests;
#[cfg(test)]
mod undo_tests;
#[cfg(test)]
mod waiting_tests;

pub const PAGE_SIZE: usize = 50;
/// Page fetches one listing request may make past the mail already kept, so a rare filter
/// cannot page through a whole mailbox.
const AGENT_PAGE_ROUNDS: usize = 6;
/// Extra rounds allowed while a restarted stale cursor walks past envelopes already kept in
/// mail.db (`!grew`), so a listing with several cached pages still reaches older mail in one
/// request without risking an unbounded loop.
const AGENT_CATCH_UP_ROUNDS: usize = 40;
/// Conversations `mail.*` commands remember by id while the engine runs.
const KNOWN_LIMIT: usize = 5000;
/// How long push notifications for one account gather before the pass that picks them up.
const PUSH_GATHER: std::time::Duration = std::time::Duration::from_millis(500);
/// How long after a push pass the account is looked at once more. A notification can come
/// before the provider lists what it reports, and Gmail drops a mailbox's notifications beyond
/// one a second: mail sent from another client is a burst of changes (the draft saved, then
/// gone, the sent copy added), so its sent copy often lists only after the pass for the draft's
/// notification, and no notification of its own follows (MS-282).
const PUSH_SETTLE: std::time::Duration = std::time::Duration::from_secs(2);
/// Hard upper bound for one mailbox's first-page fetch so a single stalled backend call can
/// never wedge `refresh_keys` (`is_loading()` / `Polling`) or `mailstream mail list`.
const FIRST_PAGE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);
/// Hard upper bound for account identity / mailbox / count fetches so a stalled provider can
/// never leave `state.connecting` locked or starve background tasks (MS-521).
const ACCOUNT_LOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
/// Hard upper bound for one account's provider search so `mail.search` never hangs indefinitely
/// or leaks control-socket connections (MS-521).
const SEARCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
/// Quick retry before showing a "can't connect" banner after a single transient background error
/// on an already-connected account.
const TRANSIENT_GRACE_RETRY: std::time::Duration =
    std::time::Duration::from_millis(if cfg!(test) { 150 } else { 5_000 });
/// Initial recovery retry delay once an account has a transient connection problem; doubles up to
/// `TRANSIENT_RECOVERY_MAX` while in the foreground instead of waiting out `sync.pushPollSeconds`.
const TRANSIENT_RECOVERY_BASE: std::time::Duration =
    std::time::Duration::from_millis(if cfg!(test) { 200 } else { 30_000 });
const TRANSIENT_RECOVERY_MAX: std::time::Duration =
    std::time::Duration::from_millis(if cfg!(test) { 800 } else { 120_000 });

/// RAII guard that ensures `state.passes` is always decremented when a refresh pass exits,
/// even on panic or cancellation, so `is_loading()` never permanently disables `Polling`.
struct PassGuard {
    mail: Arc<Mail>,
    completed: bool,
}

impl Drop for PassGuard {
    fn drop(&mut self) {
        let mut state = self.mail.state();
        state.passes = state.passes.saturating_sub(1);
        if state.passes == 0 {
            if self.completed {
                state.last_refresh = Some(now());
            }
            drop(state);
            self.mail.events.emit_soon("sync");
        }
    }
}

/// RAII guard ensuring `state.connecting` is always cleared even if `connect_account` panics or
/// is cancelled (MS-521).
struct ConnectingGuard {
    mail: Arc<Mail>,
    account: String,
    active: bool,
}

impl Drop for ConnectingGuard {
    fn drop(&mut self) {
        if self.active {
            self.mail.state().connecting.remove(&self.account);
        }
    }
}

/// What a refresh pass of one account fetches (MS-550).
#[derive(Clone, Copy, PartialEq, Eq)]
enum RefreshScope {
    /// The default list's first pages (and a viewed mailbox's) and the counts.
    Full,
    /// The same first pages without the counts: the settle pass after a change.
    Lists,
    /// Only the inbox's first page: a background wake looking for new mail to notify.
    Inbox,
}

/// RAII guard ensuring `state.immediate_running` / `immediate_queued` are always cleared even if
/// an IMAP IDLE immediate-refresh task panics or is cancelled (MS-521).
struct ImmediateGuard {
    mail: Arc<Mail>,
    account: String,
    active: bool,
}

impl Drop for ImmediateGuard {
    fn drop(&mut self) {
        if self.active {
            let mut state = self.mail.state();
            state.immediate_running.remove(&self.account);
            state.immediate_queued.remove(&self.account);
        }
    }
}

#[derive(Clone, Debug, Default)]
struct Listing {
    envelopes: Vec<Arc<Envelope>>,
    /// The cursor of the page after `envelopes`; nil at the end.
    next: Option<String>,
    /// The latest first page's cursor, which paging falls back to when `next`, kept on disk,
    /// has gone stale.
    restart: Option<String>,
}

impl Listing {
    /// Adds the envelopes not listed yet after the listed ones, in the order given.
    fn append_unknown(&mut self, more: Vec<Envelope>) {
        let known: HashSet<String> = self.envelopes.iter().map(|envelope| envelope.id.clone()).collect();
        self.envelopes.extend(more.into_iter().filter(|envelope| !known.contains(&envelope.id)).map(Arc::new));
    }
}

/// A conversation a command handed out, with the mailboxes it was listed from (what Archive
/// moves it out of).
#[derive(Clone, Debug)]
struct Known {
    conversation: Conversation,
    primary: HashSet<MailboxKey>,
}

#[derive(Default)]
struct State {
    accounts: Vec<Account>,
    mailboxes: HashMap<String, Vec<Mailbox>>,
    listings: HashMap<MailboxKey, Listing>,
    /// First-page requests made per mailbox; only the latest one's answer is applied.
    first_page_requests: HashMap<MailboxKey, u64>,
    /// Highest first-page request ticket that succeeded per mailbox: an older pass's failure
    /// arriving after a newer successful answer is stale and changes nothing (MS-559).
    first_page_success: HashMap<MailboxKey, u64>,
    apis: HashMap<String, Arc<Api>>,
    backends: HashMap<String, Arc<Backend>>,
    /// Conversations handed out by commands, so later ones can address them by id.
    known: HashMap<String, Known>,
    known_order: VecDeque<String>,
    /// The latest surfaced connection failure (its account, its message), until that account
    /// loads again. Request-specific failures (400/404, a stale cursor or a folder gone) are not
    /// sync errors: the list or action that asked reports them.
    problem: Option<(String, String)>,
    /// Why each account's mail could not load (`ApiError::cuts_off`), until it loads again: the
    /// account's own "can't connect", which `status` hands every front end.
    account_problems: HashMap<String, AccountProblem>,
    /// Accounts that have completed at least one live mail load in this session.
    ever_loaded: HashSet<String>,
    /// Consecutive transient failures since the last successful load, per account.
    transient_failures: HashMap<String, u32>,
    /// Scheduled foreground recovery retry task per account.
    retry_tasks: HashMap<String, tokio::task::AbortHandle>,
    /// Accounts whose identity and mailboxes are loading (`connect_account`).
    connecting: HashSet<String>,
    /// Refresh passes running (the Swift engine's `isLoading` while any runs): the `sync` event
    /// follows the count leaving and reaching zero, and polling skips a turn while it is not.
    passes: usize,
    /// When the default list last finished refreshing, for `status`.
    last_refresh: Option<Date>,
    /// Every account's first load finished: identities are known and a reconnecting push socket
    /// has a list to catch up.
    connected: bool,
    /// Accounts push reported a change of, waiting out the coalescing delay (`PUSH_GATHER`);
    /// notifying the handle wakes the waiter immediately (e.g. on Gmail `IMAP IDLE` `EXISTS`).
    refresh_waiters: HashMap<String, Arc<tokio::sync::Notify>>,
    /// Accounts whose counts are being read, each with the count asked for meanwhile (`true`:
    /// full), which runs once that one is done (MS-549).
    counting: HashMap<String, Option<bool>>,
    /// Accounts currently running an immediate (`IMAP IDLE`) refresh pass.
    immediate_running: HashSet<String>,
    /// Accounts that received another immediate wakeup while a pass was already in flight.
    immediate_queued: HashSet<String>,
    /// Push passes started per account; only an account's latest one looks again (`PUSH_SETTLE`).
    push_passes: HashMap<String, u64>,
    /// When each account's latest immediate (`IMAP IDLE`) pass finished: a push notification
    /// within `PUSH_SETTLE` of it only schedules the settle pass (MS-550).
    immediate_done: HashMap<String, tokio::time::Instant>,
    /// Dedicated Gmail `INBOX` `IMAP IDLE` watcher task per Google account (MS-507).
    idle_tasks: HashMap<String, tokio::task::AbortHandle>,
    /// Mailboxes of the latest non-search `mail.list` call, refreshed alongside `default_keys` on
    /// account push/peer nudges so viewing Trash or another folder stays live (MS-444).
    active_keys: Vec<MailboxKey>,
    /// The conversations the user started that the inbox lists.
    started: started::Started,
    /// Inbox mail waiting on the user past the loaded listings (MS-548).
    waiting: waiting::Held,
    /// Mail sent from here that Sent doesn't list yet, listed with it.
    pending: Vec<pending::Pending>,
    /// Local user mutations held over stale listing and unread-count fetches (MS-429).
    overlay: overlay::LocalOverlay,
    /// Inbox mailboxes whose first live network page has established their baseline (MS-452).
    inbox_seeded: HashSet<MailboxKey>,
    /// Message ids already seen in each account's inbox (including restored/undone mail), so
    /// `mail.watch` notifies only once per newly arrived message and ignores restores.
    seen_inbox_ids: HashMap<String, HashSet<String>>,
    /// Oldest date on the latest seeded first page of an inbox that still has further pages
    /// (`next.is_some()`), kept monotonically non-decreasing so older unread mail sliding up from
    /// page 2 after an archive/delete is never mistaken for new mail.
    inbox_floor: HashMap<MailboxKey, Date>,
}

type CacheRead = Shared<BoxFuture<'static, ()>>;

/// Conversations for a command: one page of them, the mailboxes they came from, the providers
/// that failed and where the next page starts.
struct AgentListing {
    conversations: Vec<Conversation>,
    primary: HashSet<MailboxKey>,
    failures: Vec<String>,
    next: Option<Cursor>,
    /// Conversations the user started that the provider is to be asked about.
    due: Vec<started::ThreadKey>,
}

/// The position after a conversation in a newest-first listing: its date and id, written
/// `<milliseconds since 1970>|<conversation id>`.
#[derive(Clone)]
struct Cursor {
    date: f64,
    id: String,
}

impl Cursor {
    fn after(conversation: &Conversation) -> Self {
        Self { date: conversation.latest_date.unwrap_or(DISTANT_PAST), id: conversation.id.clone() }
    }

    fn parse(text: &str) -> Option<Self> {
        let (millis, id) = text.split_once('|')?;
        let millis: i64 = millis.parse().ok()?;
        Some(Self { date: date_from_unix(millis as f64 / 1000.0), id: id.into() })
    }

    fn text(&self) -> String {
        format!("{}|{}", (unix_seconds(self.date) * 1000.0).round() as i64, self.id)
    }

    /// Where the page after this cursor starts in `conversations`.
    fn start(&self, conversations: &[Conversation]) -> usize {
        if let Some(index) = conversations.iter().position(|conversation| conversation.id == self.id) {
            return index + 1;
        }
        conversations
            .iter()
            .position(|conversation| conversation.latest_date.unwrap_or(DISTANT_PAST) < self.date)
            .unwrap_or(conversations.len())
    }
}

pub struct Mail {
    cache: Arc<MailCache>,
    contents: Arc<Contents>,
    tokens: Arc<Tokens>,
    accounts: Arc<Accounts>,
    settings: Arc<Settings>,
    events: Arc<Events>,
    endpoints: Endpoints,
    state: Mutex<State>,
    /// Reads of mailbox listings from mail.db, in flight or done, so each is read at most once
    /// and a later caller awaits the read in flight.
    cache_reads: Mutex<HashMap<MailboxKey, CacheRead>>,
    /// The AI tags of the default list's conversations.
    tagging: Arc<Tagging>,
    /// `contacts.search`'s people, loaded again once they are a minute old.
    contacts: contacts::ContactsLoad,
    /// Marking stale notifications and newsletters read (`autoRead.*`).
    auto_read: autoread::AutoRead,
    /// The steps `mail.undo` can take back.
    undo: undo::Undo,
    /// Live stream of newly arrived unread inbox messages for `mail.watch` (MS-452).
    new_mail: tokio::sync::broadcast::Sender<answers::NewMail>,
    /// Signaled once cached accounts/mailboxes/listings have been restored from `mail.db`.
    cache_loaded: tokio::sync::watch::Sender<bool>,
    /// Whether the host app is in the foreground (MS-454; pauses Gmail `IMAP IDLE` in background).
    foreground: tokio::sync::watch::Receiver<bool>,
    /// Generation counter bumped on network changes and system wakes to rebuild `IMAP IDLE` sockets.
    idle_reconnect: tokio::sync::watch::Sender<u64>,
    /// Callback invoked when local user-synced mail state (`startedThreads`, `autoRead.handled`)
    /// changes, waking [`crate::device_sync::DeviceSync`] (MS-509).
    on_state_change: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Mail {
    /// Starts mail.db's writer on the current runtime. `tool_environment` and `apple_tagger` are
    /// the AI tagger's (`Config::tool_environment`, `Config::apple_tagger`).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        database: PathBuf,
        cache_root: PathBuf,
        endpoints: Endpoints,
        tokens: Arc<Tokens>,
        accounts: Arc<Accounts>,
        settings: Arc<Settings>,
        events: Arc<Events>,
        tool_environment: Option<HashMap<String, String>>,
        apple_tagger: PathBuf,
        foreground: tokio::sync::watch::Receiver<bool>,
    ) -> Self {
        let cache = Arc::new(MailCache::new(database, cache_root));
        let previews = events.clone();
        let peers = crate::peer_mail::PeerMail::new(cache.clone(), accounts.clone());
        let contents = Arc::new(Contents::new(cache.clone(), peers, move || previews.emit_soon("previews")));
        let tagging =
            Tagging::new(cache.clone(), contents.clone(), settings.clone(), events.clone(), tool_environment, apple_tagger);
        let (new_mail, _) = tokio::sync::broadcast::channel(256);
        let (cache_loaded, _) = tokio::sync::watch::channel(false);
        let (idle_reconnect, _) = tokio::sync::watch::channel(0u64);
        Self {
            cache,
            contents,
            tokens,
            accounts,
            settings,
            events,
            endpoints,
            state: Mutex::new(State::default()),
            cache_reads: Mutex::new(HashMap::new()),
            tagging,
            contacts: contacts::ContactsLoad::default(),
            auto_read: autoread::AutoRead::new(),
            undo: undo::Undo::default(),
            new_mail,
            cache_loaded,
            foreground,
            idle_reconnect,
            on_state_change: Mutex::new(None),
        }
    }
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("mail lock")
    }


    /// Mail bodies between this engine and the group's other devices (MS-394), served through
    /// device sync.
    pub(crate) fn peer_mail(&self) -> Arc<crate::peer_mail::PeerMail> {
        self.contents.peers()
    }

    /// Registers a listener invoked whenever local synced mail state changes (MS-509).
    pub(crate) fn on_state_change(&self, listener: impl Fn() + Send + Sync + 'static) {
        *self.on_state_change.lock().expect("mail state change lock") = Some(Arc::new(listener));
    }

    pub(super) fn notify_state_change(&self) {
        let cb = self.on_state_change.lock().expect("mail state change lock").clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    pub async fn flush(&self) {
        self.cache.flush().await;
    }

    /// Flushes queued writes and runs a passive WAL checkpoint on `mail.db` (MS-454).
    pub async fn checkpoint(&self) {
        self.cache.checkpoint().await;
    }

    /// Subscribes to newly arrived unread inbox mail events (`mailstream mail watch`, MS-452).
    pub fn subscribe_new_mail(&self) -> tokio::sync::broadcast::Receiver<answers::NewMail> {
        self.new_mail.subscribe()
    }

    /// Waits until cached accounts/mailboxes from `mail.db` have been loaded into memory.
    pub async fn wait_cache_loaded(&self) {
        let mut rx = self.cache_loaded.subscribe();
        let _ = rx.wait_for(|loaded| *loaded).await;
    }

    /// Seeds new-mail inbox baseline from cached listings restored from `mail.db` (MS-443) so a
    /// cold-started Android FCM wake detects mail newer than the pre-kill snapshot without
    /// changing normal foreground startup baseline behavior.
    pub async fn seed_inbox_from_cache(self: &Arc<Self>) {
        self.wait_cache_loaded().await;
        let inbox_keys: Vec<MailboxKey> = Self::unified_mailboxes(&self.state(), MailboxRole::Inbox);
        if !inbox_keys.is_empty() {
            self.load_cached_listings(&inbox_keys).await;
        }
        let mut state = self.state();
        for key in inbox_keys {
            if state.inbox_seeded.contains(&key) {
                continue;
            }
            let Some(cached) = state.listings.get(&key) else { continue };
            if cached.envelopes.is_empty() {
                continue;
            }
            let ids: Vec<String> = cached.envelopes.iter().map(|e| e.id.clone()).collect();
            let floor = cached
                .next
                .is_some()
                .then(|| cached.envelopes.iter().filter_map(|e| e.date).reduce(f64::min))
                .flatten();
            state.seen_inbox_ids.entry(key.account.clone()).or_default().extend(ids);
            if let Some(oldest) = floor {
                state.inbox_floor.insert(key.clone(), oldest);
            }
            state.inbox_seeded.insert(key);
        }
    }

    /// Fetches inbox first pages for `accounts` now and waits for completion (MS-443 background
    /// FCM wake pass).
    pub async fn refresh_accounts_now(self: &Arc<Self>, accounts: &[String]) {
        for account in accounts {
            // The wake only needs to know whether the inbox has new mail (MS-550).
            if !self.refresh_account_pass(account, RefreshScope::Inbox).await {
                // Account not loaded from cache yet: connect it first.
                let none = HashSet::new();
                self.clone().connect_account(account.clone(), &none).await;
            }
        }
    }
    /// Streaming subscription for `mail.watch`, optionally filtered to one account.
    pub(crate) fn watch(&self, args: &Arguments) -> Result<tokio::sync::mpsc::UnboundedReceiver<Value>, EngineError> {
        let account = self.account_filter(args)?;
        let mut rx = self.new_mail.subscribe();
        let (tx, out) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(item) => {
                        if account.as_ref().is_some_and(|filter| filter != &item.account) {
                            continue;
                        }
                        if tx.send(answers::json(&item)).is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        Ok(out)
    }

    /// Marks `ids` as already known in `account`'s inbox so local moves into inbox (`mail.restore`,
    /// `mail.undo`) never emit false new-mail notifications.
    pub(super) fn record_seen_inbox(&self, account: &str, ids: impl IntoIterator<Item = String>) {
        self.state().seen_inbox_ids.entry(account.to_string()).or_default().extend(ids);
    }

    /// Whether `mailbox` of `account` has the inbox role.
    pub(super) fn is_inbox_mailbox(&self, account: &str, mailbox: &str) -> bool {
        let key = MailboxKey::new(account, mailbox);
        Self::role(&self.state(), &key) == MailboxRole::Inbox
    }

    // MARK: - Startup and accounts

    /// Paints the signed-in accounts from mail.db (identities, mailboxes, tags, listings) and
    /// fetches what it held afresh, while every account loads its identity and mailboxes and
    /// fetches its inboxes' first pages on its own (MS-278).
    pub async fn start(self: Arc<Self>) {
        let peer_wake = Arc::downgrade(&self);
        self.contents.peers().on_change(move |account| {
            if let Some(mail) = peer_wake.upgrade() {
                mail.refresh_account(account);
            }
        });
        let weak = Arc::downgrade(&self);
        self.tagging.start(move || weak.upgrade().map(|mail| mail.tag_candidates()).unwrap_or_default());
        self.start_auto_read();
        // As each rebuild of the Swift engine's list does (`MailStore.prefetchCount`): the default
        // list's newest conversations get their preview lines loaded, so a list read a moment
        // later carries them instead of leaving them to `mail.previews`.
        let weak = Arc::downgrade(&self);
        self.events.listen(move |event| {
            if event == "conversations"
                && let Some(mail) = weak.upgrade()
            {
                mail.prefetch_default_snippets();
            }
        });
        self.tagging.restore().await;
        self.restore_started().await;
        let cached = self.cache.load_accounts().await.unwrap_or_default();
        let restored = self.signed_in_accounts(&cached);
        {
            let mut state = self.state();
            state.accounts = restored.clone();
            // Nothing to connect: accounts signed in from now on are the user's as they load.
            state.connected = restored.is_empty();
        }
        self.start_imap_idle_signals();
        self.sync_gmail_idle_watchers();
        if restored.is_empty() {
            let _ = self.cache_loaded.send(true);
            return;
        }
        self.events.emit_soon("accounts");
        let names: Vec<String> = restored.iter().map(|account| account.name.clone()).collect();
        self.load_cached_mailboxes(&names).await;
        let _ = self.cache_loaded.send(true);
        self.contents.peers().wait_startup(std::time::Duration::from_secs(2)).await;
        let held = Self::default_keys(&self.state());
        self.clone().refresh_keys(held.clone(), false);
        self.clone().connect(names, held.into_iter().collect()).await;
        self.sync_gmail_idle_watchers();
    }

    /// Connects every account of `names` (`connect_account`), all at once; `fetching`: the
    /// mailboxes a refresh already fetches.
    async fn connect(self: Arc<Self>, names: Vec<String>, fetching: HashSet<MailboxKey>) {
        futures::future::join_all(names.into_iter().map(|name| self.clone().connect_account(name, &fetching))).await;
        self.state().connected = true;
        self.tagging.schedule();
    }

    /// Loads `name`'s identity and mailboxes, then fetches its default-list mailboxes but
    /// `fetching`'s and its counts: each account on its own, so one that is slow or can't connect
    /// holds up no other. An account already connecting is left to that.
    async fn connect_account(self: Arc<Self>, name: String, fetching: &HashSet<MailboxKey>) {
        if !self.state().connecting.insert(name.clone()) {
            return;
        }
        let mut connecting = ConnectingGuard { mail: self.clone(), account: name.clone(), active: true };
        self.load_account(&name).await;
        let (accounts, keys) = {
            let mut state = self.state();
            state.connecting.remove(&name);
            connecting.active = false;
            let keys: Vec<MailboxKey> = Self::default_keys(&state)
                .into_iter()
                .filter(|key| key.account == name && !fetching.contains(key))
                .collect();
            (state.accounts.clone(), keys)
        };
        self.cache.save_accounts(&accounts);
        self.refresh_account_counts(name, true);
        self.refresh_keys(keys, false);
    }

    /// The default list changed: front ends list again, the tagger looks at it a moment later
    /// (and finds nothing to tag until every account has connected). Callers may hold the lock.
    fn conversations_changed(&self) {
        self.events.emit_soon("conversations");
        self.tagging.schedule();
    }

    /// Loads the preview lines of the default list's `PREFETCH_COUNT` newest conversations in the
    /// background.
    fn prefetch_default_snippets(&self) {
        const PREFETCH_COUNT: usize = 40;
        let latest: Vec<crate::model::MessageRef> = {
            let state = self.state();
            let primary = Self::unified_mailboxes(&state, MailboxRole::Inbox);
            let context: Vec<MailboxKey> =
                Self::default_keys(&state).into_iter().filter(|key| !primary.contains(key)).collect();
            let fetched: Vec<(MailboxKey, Vec<Arc<Envelope>>)> =
                primary.iter().map(|key| (key.clone(), Self::loaded_envelopes(&state, key))).collect();
            let listed = Self::threads(&state, &fetched, &context, Vec::new(), true);
            listed.conversations.iter().take(PREFETCH_COUNT).map(|conversation| conversation.latest().message_ref()).collect()
        };
        let messages = latest
            .into_iter()
            .map(|message| {
                let backend = self.backend(&message.account);
                (message, backend)
            })
            .collect();
        self.contents.prefetch(messages);
    }

    /// What the tagger may tag: the default list's conversations with a message in an inbox,
    /// once every account has connected (`MailStore.scheduleTagging`).
    fn tag_candidates(&self) -> Candidates {
        let state = self.state();
        if !state.connected {
            return Candidates::default();
        }
        let primary = Self::unified_mailboxes(&state, MailboxRole::Inbox);
        let context: Vec<MailboxKey> = Self::default_keys(&state).into_iter().filter(|key| !primary.contains(key)).collect();
        let fetched: Vec<(MailboxKey, Vec<Arc<Envelope>>)> =
            primary.iter().map(|key| (key.clone(), Self::loaded_envelopes(&state, key))).collect();
        let listed = Self::threads(&state, &fetched, &context, Vec::new(), true);
        let conversations = listed
            .conversations
            .into_iter()
            .filter(|conversation| {
                conversation.messages.iter().any(|message| message.role == MailboxRole::Inbox && primary.contains(&message.key))
            })
            .collect();
        Candidates { conversations, own: Self::own_addresses(&state) }
    }

    pub(crate) fn tagging(&self) -> &Arc<Tagging> {
        &self.tagging
    }

    /// `status`'s accounts: the mail store's, whether their mailboxes have loaded, and why their
    /// mail could not load just now.
    pub(crate) fn account_statuses(&self) -> Vec<answers::AccountStatus> {
        let state = self.state();
        state
            .accounts
            .iter()
            .map(|account| {
                let problem = state.account_problems.get(&account.name);
                answers::AccountStatus {
                    id: account.name.clone(),
                    label: account.label.clone(),
                    provider: account.provider,
                    mailboxes_loaded: state.mailboxes.get(&account.name).is_some_and(|list| !list.is_empty()),
                    problem: problem.map(|p| p.message.clone()),
                    needs_reauth: problem.is_some_and(|p| p.needs_reauth),
                }
            })
            .collect()
    }

    /// The latest surfaced failure, until that account's next successful load clears it.
    pub(crate) fn problem(&self) -> Option<String> {
        self.state().problem.as_ref().map(|(_, message)| message.clone())
    }

    /// The signed-in accounts in sidebar order, with the identities `known` has, else the name
    /// and address the sign-in reported.
    fn signed_in_accounts(&self, known: &[Account]) -> Vec<Account> {
        let known_by_name: HashMap<&str, &Account> = known.iter().rev().map(|account| (account.name.as_str(), account)).collect();
        self.accounts
            .list()
            .into_iter()
            .map(|record| {
                let prior = known_by_name.get(record.id.as_str()).copied();
                Account {
                    identity: Some(
                        prior
                            .and_then(|account| account.identity.clone())
                            .unwrap_or_else(|| Address::new(record.display_name.clone(), &record.id)),
                    ),
                    aliases: prior.map(|account| account.aliases.clone()).unwrap_or_default(),
                    name: record.id,
                    label: record.label,
                    provider: record.provider,
                }
            })
            .collect()
    }

    /// Sending identities for `id` (primary first, then any verified send-as aliases).
    pub(crate) fn account_identities(&self, id: &str) -> Vec<Address> {
        self.state().accounts.iter().find(|account| account.name == id).map(Account::identities).unwrap_or_default()
    }

    /// Follows sign-ins, removals and renames: added accounts load, removed ones drop their
    /// mailboxes, listings, content and backends. An account without mailboxes loads again.
    pub fn accounts_changed(self: &Arc<Self>) {
        let (load, removed, problem_removed) = {
            let mut state = self.state();
            let next = self.signed_in_accounts(&state.accounts);
            let before: HashSet<String> = state.accounts.iter().map(|account| account.name.clone()).collect();
            let load: Vec<String> = next
                .iter()
                .map(|account| account.name.clone())
                .filter(|name| !before.contains(name) || state.mailboxes.get(name).is_none_or(Vec::is_empty))
                .collect();
            let mut removed = HashSet::new();
            let mut problem_removed = false;
            if next != state.accounts {
                removed = before.into_iter().filter(|name| !next.iter().any(|account| &account.name == name)).collect();
                state.accounts = next;
                self.cache.save_accounts(&state.accounts);
                for name in &removed {
                    state.mailboxes.remove(name);
                    state.apis.remove(name);
                    state.backends.remove(name);
                    state.account_problems.remove(name);
                    state.ever_loaded.remove(name);
                    state.transient_failures.remove(name);
                    if let Some(handle) = state.retry_tasks.remove(name) {
                        handle.abort();
                    }
                    if let Some(handle) = state.idle_tasks.remove(name) {
                        handle.abort();
                    }
                }
                state.listings.retain(|key, _| !removed.contains(&key.account));
                state.pending.retain(|pending| !removed.contains(&pending.key.account));
                state.first_page_requests.retain(|key, _| !removed.contains(&key.account));
                state.first_page_success.retain(|key, _| !removed.contains(&key.account));
                state.active_keys.retain(|key| !removed.contains(&key.account));
                if state.problem.as_ref().is_some_and(|(owner, _)| removed.contains(owner)) {
                    state.problem = None;
                    problem_removed = true;
                }
                state.overlay.forget_accounts(&removed);
                state.inbox_seeded.retain(|key| !removed.contains(&key.account));
                state.inbox_floor.retain(|key, _| !removed.contains(&key.account));
                for name in &removed {
                    state.seen_inbox_ids.remove(name);
                }
                state.known.retain(|_, known| !removed.contains(&known.conversation.account));
                let known = &state.known;
                let order: VecDeque<String> = state.known_order.iter().filter(|id| known.contains_key(*id)).cloned().collect();
                state.known_order = order;
            }
            (load, removed, problem_removed)
        };
        if problem_removed {
            self.events.emit_soon("problems");
        }
        if !removed.is_empty() {
            self.cache_reads.lock().expect("cache reads").retain(|key, _| !removed.contains(&key.account));
            self.contents.forget(&removed);
            self.events.emit_soon("mailboxes");
            self.conversations_changed();
        }
        self.sync_gmail_idle_watchers();
        if load.is_empty() {
            return;
        }
        let mail = self.clone();
        tokio::spawn(async move {
            mail.load_cached_mailboxes(&load).await;
            let none = HashSet::new();
            futures::future::join_all(load.into_iter().map(|name| mail.clone().connect_account(name, &none))).await;
        });
    }

    async fn load_cached_mailboxes(&self, names: &[String]) {
        let loads = names.iter().map(|name| async move { (name, self.cache.load_mailboxes(name).await) });
        let mut changed = false;
        for (name, list) in futures::future::join_all(loads).await {
            let Some(list) = list else { continue };
            let mut state = self.state();
            if !state.mailboxes.contains_key(name) {
                state.mailboxes.insert(name.clone(), sorted(list));
                changed = true;
            }
        }
        if changed {
            self.events.emit_soon("mailboxes");
        }
    }

    /// Where attachments, inline parts and Gmail's envelope caches live.
    pub fn cache_root(&self) -> PathBuf {
        self.cache.root.clone()
    }

    /// mail.db and the cache folder, which other stores (chat) keep their data in too.
    pub fn cache(&self) -> Arc<MailCache> {
        self.cache.clone()
    }

    /// The account's authorized requests, one per account (their concurrency limits and quota
    /// budget are the account's); nil once it is signed out. Other stores (contacts, avatars,
    /// chat) send through this too.
    pub fn api(&self, account: &str) -> Option<Arc<Api>> {
        if let Some(api) = self.state().apis.get(account) {
            return Some(api.clone());
        }
        let record = self.accounts.record(account)?;
        let api = Arc::new(crate::backend::api(account, record.provider, self.tokens.clone()));
        Some(self.state().apis.entry(account.to_string()).or_insert(api).clone())
    }

    /// The account's mail backend; nil once it is signed out.
    pub fn backend(&self, account: &str) -> Option<Arc<Backend>> {
        if let Some(backend) = self.state().backends.get(account) {
            return Some(backend.clone());
        }
        let record = self.accounts.record(account)?;
        let api = self.api(account)?;
        let backend = Arc::new(crate::backend::make(api, record.provider, &self.endpoints, &self.cache.root));
        Some(self.state().backends.entry(account.to_string()).or_insert(backend).clone())
    }

    async fn load_account(self: &Arc<Self>, name: &str) {
        let Some(backend) = self.backend(name) else { return };
        let started_at = self.state().overlay.clock();
        let (identity, fresh) = tokio::join!(
            async {
                tokio::time::timeout(ACCOUNT_LOAD_TIMEOUT, backend.identity())
                    .await
                    .unwrap_or_else(|_| Err(ApiError::new(0, "Loading this account timed out.")))
            },
            async {
                tokio::time::timeout(ACCOUNT_LOAD_TIMEOUT, backend.mailboxes())
                    .await
                    .unwrap_or_else(|_| Err(ApiError::new(0, "Loading mailboxes timed out.")))
            },
        );
        match fresh {
            Ok(fresh) => {
                let mut state = self.state();
                if !state.accounts.iter().any(|account| account.name == name) {
                    return;
                }
                let keep_unread = state.overlay.unread_stale(name, started_at);
                let previous: HashMap<String, Mailbox> =
                    state.mailboxes.get(name).into_iter().flatten().map(|mailbox| (mailbox.id.clone(), mailbox.clone())).collect();
                let built: Vec<Mailbox> = fresh
                    .into_iter()
                    .map(|mut mailbox| {
                        let old = previous.get(&mailbox.id);
                        mailbox.unread = if keep_unread {
                            old.and_then(|old| old.unread).or(mailbox.unread)
                        } else {
                            mailbox.unread.or(old.and_then(|old| old.unread))
                        };
                        mailbox.total = mailbox.total.or(old.and_then(|old| old.total));
                        mailbox
                    })
                    .collect();
                self.cache.save_mailboxes(&built, name);
                state.mailboxes.insert(name.to_string(), sorted(built));
                drop(state);
                self.events.emit_soon("mailboxes");
            }
            Err(error) => {
                self.report(name, &error);
                if error.cuts_off() {
                    let _ = self.account_failed(name, &error, false);
                }
            }
        }
        if let Ok(identity) = identity {
            let mut state = self.state();
            if let Some(account) = state.accounts.iter_mut().find(|account| account.name == name)
                && (account.identity.as_ref() != Some(&identity.primary) || account.aliases != identity.aliases)
            {
                account.identity = Some(identity.primary);
                account.aliases = identity.aliases;
                drop(state);
                // Conversations say "me" for the user's own addresses.
                self.events.emit_soon("accounts");
                self.conversations_changed();
            }
        }
    }

    /// Every account's mailbox counts, fetched now: all of them with `full` (start, the
    /// `refresh` command, the long timer), else Gmail's changed since its last count (MS-549).
    pub fn refresh_counts(self: &Arc<Self>, full: bool) {
        let names: Vec<String> = self.state().accounts.iter().map(|account| account.name.clone()).collect();
        for name in names {
            self.refresh_account_counts(name, full);
        }
    }

    /// `name`'s counts (`Backend::counts`). One read per account at a time: those asked for
    /// while it runs become one more after it, full if any of them was.
    fn refresh_account_counts(self: &Arc<Self>, name: String, full: bool) {
        let Some(backend) = self.backend(&name) else { return };
        {
            let mut state = self.state();
            if let Some(queued) = state.counting.get_mut(&name) {
                *queued = Some(queued.unwrap_or(false) || full);
                return;
            }
            state.counting.insert(name.clone(), None);
        }
        let mail = self.clone();
        tokio::spawn(async move {
            let mut full = full;
            loop {
                mail.read_counts(&name, &backend, full).await;
                let mut state = mail.state();
                match state.counting.get_mut(&name).and_then(Option::take) {
                    Some(next) => full = next,
                    None => {
                        state.counting.remove(&name);
                        return;
                    }
                }
            }
        });
    }

    async fn read_counts(self: &Arc<Self>, name: &str, backend: &Backend, full: bool) {
        let started_at = self.state().overlay.clock();
        let counts = match tokio::time::timeout(ACCOUNT_LOAD_TIMEOUT, backend.counts(full))
            .await
            .unwrap_or_else(|_| Err(ApiError::new(0, "Refreshing mailbox counts timed out.")))
        {
            Ok(counts) => counts,
            Err(error) => {
                // Background sidebar count polls only surface genuine auth expiry; transient
                // gateway/network hiccups on folder counts never mark a working account
                // disconnected (MS-522).
                if error.needs_reauth() {
                    let _ = self.account_failed(name, &error, true);
                }
                return;
            }
        };
        if counts.is_empty() {
            return;
        }
        let mut state = self.state();
        let keep_unread = state.overlay.unread_stale(name, started_at);
        let Some(list) = state.mailboxes.get(name) else { return };
        let mut updated = list.clone();
        for mailbox in &mut updated {
            if let Some((unread, total)) = counts.get(&mailbox.id) {
                if !keep_unread {
                    mailbox.unread = unread.or(mailbox.unread);
                }
                mailbox.total = total.or(mailbox.total);
            }
        }
        if Some(&updated) == state.mailboxes.get(name) {
            return;
        }
        self.cache.save_mailboxes(&updated, name);
        state.mailboxes.insert(name.to_string(), updated);
        drop(state);
        self.events.emit_soon("mailboxes");
    }

    /// A refresh of the default list is running.
    pub fn is_loading(&self) -> bool {
        self.state().passes > 0
    }

    /// When the default list last finished refreshing.
    pub fn last_refresh(&self) -> Option<Date> {
        self.state().last_refresh
    }

    /// Every account's first load has finished.
    pub fn is_connected(&self) -> bool {
        self.state().connected
    }

    // MARK: - Lookup

    fn mailbox<'a>(state: &'a State, key: &MailboxKey) -> Option<&'a Mailbox> {
        state.mailboxes.get(&key.account)?.iter().find(|mailbox| mailbox.id == key.mailbox)
    }

    fn mailbox_with_role<'a>(state: &'a State, account: &str, role: MailboxRole) -> Option<&'a Mailbox> {
        state.mailboxes.get(account)?.iter().find(|mailbox| mailbox.role == role)
    }

    fn role(state: &State, key: &MailboxKey) -> MailboxRole {
        Self::mailbox(state, key).map_or(MailboxRole::Other, |mailbox| mailbox.role)
    }

    /// Each account's mailbox for `role`; Gmail has no Archive, so its All Mail stands in.
    fn unified_mailboxes(state: &State, role: MailboxRole) -> Vec<MailboxKey> {
        state
            .accounts
            .iter()
            .filter_map(|account| {
                Self::mailbox_with_role(state, &account.name, role)
                    .or_else(|| (role == MailboxRole::Archive).then(|| Self::mailbox_with_role(state, &account.name, MailboxRole::All)).flatten())
                    .map(Mailbox::key)
            })
            .collect()
    }

    /// Lowercased addresses of every account, to say "me".
    fn own_addresses(state: &State) -> HashSet<String> {
        state
            .accounts
            .iter()
            .flat_map(|account| {
                [account.name.clone(), account.email().to_lowercase()]
                    .into_iter()
                    .chain(account.aliases.iter().map(Address::normalized_email))
            })
            .collect()
    }

    /// The mailboxes the default list shows (every inbox) and those that thread into it (sent).
    fn default_keys(state: &State) -> Vec<MailboxKey> {
        let primary = Self::unified_mailboxes(state, MailboxRole::Inbox);
        let context = Self::context_keys(state, &primary);
        primary.into_iter().chain(context).collect()
    }

    /// Inbox and sent of the accounts of `keys`, so conversations show both directions; none
    /// for trash, junk, drafts and All Mail alone.
    fn context_keys(state: &State, keys: &[MailboxKey]) -> Vec<MailboxKey> {
        let roles: HashSet<MailboxRole> = keys.iter().map(|key| Self::role(state, key)).collect();
        if roles.iter().all(|role| matches!(role, MailboxRole::Trash | MailboxRole::Junk | MailboxRole::Drafts | MailboxRole::All)) {
            return Vec::new();
        }
        let mut accounts: Vec<&str> = keys.iter().map(|key| key.account.as_str()).collect();
        accounts.sort();
        accounts.dedup();
        accounts
            .into_iter()
            .flat_map(|account| {
                [MailboxRole::Inbox, MailboxRole::Sent]
                    .into_iter()
                    .filter_map(move |role| Self::mailbox_with_role(state, account, role).map(Mailbox::key))
            })
            .filter(|key| !keys.contains(key))
            .collect()
    }

    /// The listing of `key` as held, with the mail sent from here that it doesn't list yet.
    fn loaded_envelopes(state: &State, key: &MailboxKey) -> Vec<Arc<Envelope>> {
        let mut envelopes = state.listings.get(key).map(|listing| listing.envelopes.clone()).unwrap_or_default();
        envelopes.extend(state.pending.iter().filter(|pending| pending.key == *key).map(|pending| pending.envelope.clone()));
        envelopes
    }

    fn has_next_page(state: &State, key: &MailboxKey) -> bool {
        state.listings.get(key).is_some_and(|listing| listing.next.is_some())
    }

    /// The tag `conversation` lists under while tagging is on: its AI tag, its waiting flag
    /// lapsed by now, else the provisional one the provider's sorting gives (`tagging::provisional`).
    fn tag(&self, conversation: &Conversation) -> Option<ConversationTag> {
        self.tagging.listed_tag(conversation)
    }

    // MARK: - Listings

    /// Reads the mail.db listings of mailboxes not loaded yet, all at once, and awaits reads
    /// already in flight.
    async fn load_cached_listings(self: &Arc<Self>, keys: &[MailboxKey]) {
        let reads: Vec<CacheRead> = {
            let state = self.state();
            let mut reads = self.cache_reads.lock().expect("cache reads");
            keys.iter()
                .filter_map(|key| {
                    if let Some(read) = reads.get(key) {
                        return Some(read.clone());
                    }
                    if state.listings.contains_key(key) {
                        return None;
                    }
                    let (mail, target) = (self.clone(), key.clone());
                    let key = target.clone();
                    let read: CacheRead = tokio::spawn(async move {
                        let Some(cached) = mail.cache.load_listing(&key).await else { return };
                        let mut state = mail.state();
                        if state.listings.contains_key(&key) || !state.accounts.iter().any(|account| account.name == key.account) {
                            return;
                        }
                        state.listings.insert(key.clone(), Listing { envelopes: cached.envelopes, next: cached.next, restart: None });
                        let shown = Self::default_keys(&state).contains(&key);
                        drop(state);
                        if shown {
                            mail.conversations_changed();
                        }
                    })
                    .map(drop)
                    .boxed()
                    .shared();
                    reads.insert(target, read.clone());
                    Some(read)
                })
                .collect()
        };
        futures::future::join_all(reads).await;
    }

    /// Explicit refresh (`refresh` command / Try Again): fetches the default list's mailboxes
    /// (plus any active non-default mailbox) and reports failures immediately.
    pub fn refresh(self: Arc<Self>) {
        self.refresh_with_mode(false);
    }

    /// Automatic background refresh (periodic polling, push reconnect, network change): tolerates
    /// a single transient gateway/network hiccup on an already-connected account by scheduling a
    /// quick retry before showing a "can't connect" banner (MS-522).
    pub fn refresh_background(self: Arc<Self>) {
        self.refresh_with_mode(true);
    }

    fn refresh_with_mode(self: Arc<Self>, background: bool) {
        let (keys, unloaded) = {
            let mut state = self.state();
            if !background && state.problem.take().is_some() {
                self.events.emit_soon("problems");
            }
            let unloaded: Vec<String> = state
                .accounts
                .iter()
                .map(|account| account.name.clone())
                .filter(|name| state.mailboxes.get(name).is_none_or(Vec::is_empty) && !state.connecting.contains(name))
                .collect();
            let mut keys = Self::default_keys(&state);
            for key in &state.active_keys {
                if state.accounts.iter().any(|known| known.name == key.account) && !keys.contains(key) {
                    keys.push(key.clone());
                }
            }
            (keys, unloaded)
        };
        for name in unloaded {
            let mail = self.clone();
            tokio::spawn(async move {
                let none = HashSet::new();
                mail.connect_account(name, &none).await;
            });
        }
        self.refresh_keys(keys, background);
    }

    /// One refresh pass: `keys`' first pages fetched afresh, after reading those not loaded yet
    /// from mail.db. `is_loading` holds while any pass runs.
    fn refresh_keys(self: Arc<Self>, keys: Vec<MailboxKey>, background: bool) {
        if keys.is_empty() {
            return;
        }
        {
            let mut state = self.state();
            state.passes += 1;
            if state.passes == 1 {
                self.events.emit_soon("sync");
            }
        }
        tokio::spawn(async move {
            let mut guard = PassGuard { mail: self.clone(), completed: false };
            self.load_cached_listings(&keys).await;
            self.fetch_first_pages(&keys, background).await;
            guard.completed = true;
            // Gmail's labels whose counts the pages' history pull saw change (MS-549); Graph's
            // counts cost a full folder listing and follow the counts timer.
            let mut gmail: Vec<&str> = keys
                .iter()
                .map(|key| key.account.as_str())
                .filter(|account| self.backend(account).is_some_and(|backend| matches!(*backend, Backend::Gmail(_))))
                .collect();
            gmail.sort_unstable();
            gmail.dedup();
            for account in gmail {
                self.refresh_account_counts(account.to_string(), false);
            }
        });
    }

    /// Picks up a change push reported for `account`: its mailboxes in the default list and its
    /// counts. Bursts (a sync touching many messages) coalesce into one pass half a second later,
    /// and the latest pass looks again once the change has settled (`PUSH_SETTLE`).
    pub fn refresh_account(self: &Arc<Self>, account: &str) {
        let wake = {
            let mut state = self.state();
            if state.refresh_waiters.contains_key(account) {
                return;
            }
            let wake = Arc::new(tokio::sync::Notify::new());
            state.refresh_waiters.insert(account.to_string(), wake.clone());
            wake
        };
        let (mail, account) = (self.clone(), account.to_string());
        tokio::spawn(async move {
            tokio::select! {
                () = tokio::time::sleep(PUSH_GATHER) => {}
                () = wake.notified() => {}
            }
            let (pass, covered) = {
                let mut state = mail.state();
                state.refresh_waiters.remove(&account);
                // An `IMAP IDLE` pass running or just done saw this change already: only the
                // settle pass is left to take (MS-550).
                let covered = state.immediate_running.contains(&account)
                    || state.immediate_done.get(&account).is_some_and(|done| done.elapsed() < PUSH_SETTLE);
                let passes = state.push_passes.entry(account.clone()).or_default();
                *passes += 1;
                (*passes, covered)
            };
            if !covered && !mail.refresh_account_now(&account).await {
                return;
            }
            tokio::time::sleep(PUSH_SETTLE).await;
            // A later notification's pass looks again after itself.
            if mail.state().push_passes.get(&account) == Some(&pass) {
                mail.refresh_account_pass(&account, RefreshScope::Lists).await;
            }
        });
    }

    /// Triggers an immediate inbox refresh for `account` without waiting out `PUSH_GATHER`
    /// (used by Gmail `IMAP IDLE` `* N EXISTS` wakeups, MS-507). If a push-gather timer is
    /// already pending for `account`, wakes it immediately; rapid bursts while a refresh is in
    /// flight coalesce into one follow-up pass.
    pub fn refresh_account_immediately(self: &Arc<Self>, account: &str) {
        {
            let mut state = self.state();
            if let Some(waiter) = state.refresh_waiters.get(account) {
                waiter.notify_one();
                return;
            }
            if !state.immediate_running.insert(account.to_string()) {
                state.immediate_queued.insert(account.to_string());
                return;
            }
        }
        let (mail, account) = (self.clone(), account.to_string());
        tokio::spawn(async move {
            let mut guard = ImmediateGuard { mail: mail.clone(), account: account.clone(), active: true };
            let mut last_pass;
            let mut ok;
            loop {
                last_pass = {
                    let mut state = mail.state();
                    let passes = state.push_passes.entry(account.clone()).or_default();
                    *passes += 1;
                    *passes
                };
                ok = mail.refresh_account_now(&account).await;
                let rerun = {
                    let mut state = mail.state();
                    if ok && state.immediate_queued.remove(&account) {
                        true
                    } else {
                        state.immediate_done.insert(account.clone(), tokio::time::Instant::now());
                        state.immediate_running.remove(&account);
                        state.immediate_queued.remove(&account);
                        guard.active = false;
                        false
                    }
                };
                if !rerun {
                    break;
                }
            }
            if !ok {
                return;
            }
            tokio::time::sleep(PUSH_SETTLE).await;
            if mail.state().push_passes.get(&account) == Some(&last_pass) {
                mail.refresh_account_pass(&account, RefreshScope::Lists).await;
            }
        });
    }

    /// Rebuilds Gmail `IMAP IDLE` sockets after a platform network transition (MS-507).
    pub fn network_changed(&self) {
        if !*self.foreground.borrow() {
            return;
        }
        self.idle_reconnect.send_modify(|generation| *generation = generation.wrapping_add(1));
    }

    /// Watches OS wake-from-sleep and network-change signals to rebuild Gmail `IMAP IDLE` sockets.
    fn start_imap_idle_signals(self: &Arc<Self>) {
        if !self.endpoints.gmail.imap.as_ref().is_some_and(|ep| ep.idle) {
            return;
        }
        let mail = Arc::downgrade(self);
        let mut fg = self.foreground.clone();
        tokio::spawn(async move {
            loop {
                if !crate::polling::wait_foreground(&mut fg).await {
                    return;
                }
                tokio::select! {
                    () = crate::signal::next_wake(std::time::Duration::from_secs(10)) => {
                        if *fg.borrow() {
                            if let Some(mail) = mail.upgrade() {
                                mail.network_changed();
                            } else {
                                return;
                            }
                        }
                    }
                    res = fg.changed() => {
                        if res.is_err() {
                            return;
                        }
                    }
                }
            }
        });
        let mail = Arc::downgrade(self);
        tokio::spawn(async move {
            let Some(mut changes) = crate::signal::ProcessSignal::NETWORK_CHANGE.posts() else { return };
            while changes.next().await {
                let Some(mail) = mail.upgrade() else { return };
                mail.network_changed();
            }
        });
    }

    /// Ensures every signed-in Gmail account has one dedicated `INBOX` `IMAP IDLE` task when the
    /// Gmail endpoint enables IDLE, and aborts tasks for accounts no longer signed in.
    fn sync_gmail_idle_watchers(self: &Arc<Self>) {
        if !self.endpoints.gmail.imap.as_ref().is_some_and(|ep| ep.idle) {
            let mut state = self.state();
            for (_, handle) in state.idle_tasks.drain() {
                handle.abort();
            }
            return;
        }
        let to_spawn: Vec<String> = {
            let mut state = self.state();
            let gmail_accounts: HashSet<String> = state
                .accounts
                .iter()
                .filter(|account| account.provider == crate::Provider::Google)
                .map(|account| account.name.clone())
                .collect();
            state.idle_tasks.retain(|name, handle| {
                let keep = gmail_accounts.contains(name);
                if !keep {
                    handle.abort();
                }
                keep
            });
            gmail_accounts
                .into_iter()
                .filter(|name| !state.idle_tasks.contains_key(name))
                .collect()
        };
        for name in to_spawn {
            let Some(backend) = self.backend(&name) else { continue };
            if !matches!(*backend, Backend::Gmail(_)) {
                continue;
            }
            let foreground = self.foreground.clone();
            let reconnect = self.idle_reconnect.subscribe();
            let weak = Arc::downgrade(self);
            let account_name = name.clone();
            let handle = tokio::spawn(async move {
                if let Backend::Gmail(gmail) = &*backend {
                    gmail
                        .run_imap_idle(
                            foreground,
                            reconnect,
                            Arc::new(move || {
                                if let Some(mail) = weak.upgrade() {
                                    mail.refresh_account_immediately(&account_name);
                                }
                            }),
                        )
                        .await;
                }
            })
            .abort_handle();
            let mut state = self.state();
            if state.accounts.iter().any(|account| account.name == name)
                && !state.idle_tasks.contains_key(&name)
            {
                state.idle_tasks.insert(name, handle);
            } else {
                handle.abort();
            }
        }
    }

    /// `account`'s mailboxes in the default list (plus any non-default mailbox currently viewed)
    /// and its counts, fetched now; false when the account is gone.
    async fn refresh_account_now(self: &Arc<Self>, account: &str) -> bool {
        self.refresh_account_pass(account, RefreshScope::Full).await
    }

    /// `account`'s first pages and counts as far as `scope` asks; false when the account is gone.
    async fn refresh_account_pass(self: &Arc<Self>, account: &str, scope: RefreshScope) -> bool {
        let keys: Vec<MailboxKey> = {
            let state = self.state();
            if !state.accounts.iter().any(|known| known.name == account) {
                return false;
            }
            if scope == RefreshScope::Inbox {
                Self::mailbox_with_role(&state, account, MailboxRole::Inbox).map(Mailbox::key).into_iter().collect()
            } else {
                let mut keys: Vec<MailboxKey> =
                    Self::default_keys(&state).into_iter().filter(|key| key.account == account).collect();
                for key in &state.active_keys {
                    if key.account == account && !keys.contains(key) {
                        keys.push(key.clone());
                    }
                }
                keys
            }
        };
        self.fetch_first_pages(&keys, true).await;
        if scope == RefreshScope::Full {
            // After the pages, whose history pull tells Gmail which labels' counts changed.
            self.refresh_account_counts(account.to_string(), false);
        }
        true
    }

    /// First pages of `keys`, and the keys that failed. Each page is taken in as it arrives, so a
    /// slow or failing mailbox holds up no other (MS-278); an account can't connect from its first
    /// answer that says so (`account_failed`) and has loaded once its pages are all in without one
    /// (`account_loaded`). A key's page is taken in only if no later request for it was made, so a
    /// slow older pass never overwrites a newer one; its answer still tells whether the account
    /// connects.
    async fn fetch_first_pages(self: &Arc<Self>, keys: &[MailboxKey], background: bool) -> HashMap<MailboxKey, ApiError> {
        let mut tickets = HashMap::new();
        let started_at = {
            let mut state = self.state();
            for key in keys {
                let ticket = state.first_page_requests.entry(key.clone()).or_insert(0);
                *ticket += 1;
                tickets.insert(key.clone(), *ticket);
            }
            state.overlay.clock()
        };
        let asked: Vec<(MailboxKey, Arc<Backend>)> =
            keys.iter().filter_map(|key| self.backend(&key.account).map(|backend| (key.clone(), backend))).collect();
        // Per account: its pages still out, and whether one was cut off.
        let mut accounts: HashMap<String, (usize, bool)> = HashMap::new();
        for (key, _) in &asked {
            accounts.entry(key.account.clone()).or_default().0 += 1;
        }
        let mut jobs: FuturesUnordered<_> = asked
            .into_iter()
            .map(|(key, backend)| async move {
                let result = tokio::time::timeout(
                    FIRST_PAGE_TIMEOUT,
                    backend.envelopes(&key.mailbox, None, PAGE_SIZE, Priority::Interactive),
                )
                .await
                .unwrap_or_else(|_| Err(ApiError::new(0, "Refreshing this mailbox timed out.")));
                (key, backend, result)
            })
            .collect();
        let mut failures = HashMap::new();
        while let Some((key, backend, result)) = jobs.next().await {
            // Reconcile older cached envelopes against the backend's history cache before locking
            // `Mail::state` (zero network; drops older Gmail mail moved to Trash/Archive, MS-444).
            let reconciled = match &result {
                Ok(page) if page.next.is_some() => {
                    let candidates: Vec<Arc<Envelope>> = {
                        let state = self.state();
                        let latest = state.first_page_requests.get(&key) == tickets.get(&key);
                        if !latest {
                            Vec::new()
                        } else if let Some(before) = state.listings.get(&key) {
                            let oldest =
                                page.envelopes.iter().filter_map(|e| e.date).reduce(f64::min).unwrap_or(DISTANT_PAST);
                            let ids: HashSet<&str> = page.envelopes.iter().map(|e| e.id.as_str()).collect();
                            before
                                .envelopes
                                .iter()
                                .filter(|e| !ids.contains(e.id.as_str()) && e.date.unwrap_or(DISTANT_PAST) < oldest)
                                .cloned()
                                .collect()
                        } else {
                            Vec::new()
                        }
                    };
                    if candidates.is_empty() {
                        HashMap::new()
                    } else {
                        backend.reconcile_cached(&key.mailbox, &candidates).await
                    }
                }
                _ => HashMap::new(),
            };
            // Only the latest request's page is taken in; any answer says whether the account
            // connects, unless a newer request for the mailbox already succeeded.
            let ticket = tickets[&key];
            let mut notifications = Vec::new();
            let mut superseded = false;
            let result = {
                let mut state = self.state();
                if !state.accounts.iter().any(|account| account.name == key.account) {
                    continue;
                }
                if result.is_ok() {
                    let done = state.first_page_success.entry(key.clone()).or_insert(0);
                    *done = (*done).max(ticket);
                } else if state.first_page_success.get(&key).is_some_and(|done| *done > ticket) {
                    superseded = true;
                }
                let latest = state.first_page_requests.get(&key) == Some(&ticket);
                result.map(|page| {
                    if latest {
                        let (merged, arrived) =
                            self.merge_first_page(&mut state, page.envelopes, page.next, &key, started_at, &reconciled);
                        notifications = arrived;
                        let settled = self.settle_pending(&mut state, &key);
                        if merged || settled {
                            if Self::default_keys(&state).contains(&key) {
                                self.conversations_changed();
                            } else {
                                self.events.emit_soon("conversations");
                            }
                        }
                    }
                })
            };
            if !notifications.is_empty() {
                self.clone().publish_new_mail(notifications);
            }
            let tally = accounts.get_mut(&key.account).expect("every asked account is counted");
            tally.0 -= 1;
            if let Err(error) = result {
                if !superseded {
                    // Said at once: the account's other pages may wait out their own timeouts.
                    // Count at most one transient failure per account per pass so an account
                    // with multiple mailboxes in `keys` still gets its single-pass grace retry.
                    let surfaced = error.cuts_off() && {
                        let already_failed = tally.1;
                        tally.1 = true;
                        if !already_failed || error.needs_reauth() {
                            self.account_failed(&key.account, &error, background)
                        } else {
                            false
                        }
                    };
                    if surfaced {
                        self.report(&key.account, &error);
                    }
                }
                failures.insert(key.clone(), error);
            }
            if *tally == (0, false) {
                self.account_loaded(&key.account);
            }
        }
        failures
    }

    /// Returns whether anything changed (so an unchanged mailbox costs nothing) and any newly
    /// arrived unread inbox messages to broadcast to `mail.watch` subscribers.
    fn merge_first_page(
        &self,
        state: &mut State,
        envelopes: Vec<Envelope>,
        next: Option<String>,
        key: &MailboxKey,
        fetch_started_at: u64,
        reconciled: &HashMap<String, Option<Arc<Envelope>>>,
    ) -> (bool, Vec<(crate::model::MessageRef, answers::NewMail)>) {
        let before = state.listings.get(key);
        let mut listing = Listing { envelopes: envelopes.into_iter().map(Arc::new).collect(), next: next.clone(), restart: next.clone() };
        let page_oldest = listing.envelopes.iter().filter_map(|envelope| envelope.date).reduce(f64::min);
        let fresh_ids: HashSet<String> = listing.envelopes.iter().map(|envelope| envelope.id.clone()).collect();
        if next.is_some()
            && let Some(before) = before
        {
            let oldest = page_oldest.unwrap_or(DISTANT_PAST);
            let ids: HashSet<&str> = listing.envelopes.iter().map(|envelope| envelope.id.as_str()).collect();
            let older: Vec<Arc<Envelope>> = before
                .envelopes
                .iter()
                .filter(|envelope| !ids.contains(envelope.id.as_str()) && envelope.date.unwrap_or(DISTANT_PAST) < oldest)
                .filter_map(|envelope| match reconciled.get(&envelope.id) {
                    Some(Some(updated)) => Some(updated.clone()),
                    Some(None) => None,
                    None => Some(envelope.clone()),
                })
                .collect();
            // Paging resumes after the older mail kept when the first page reaches it. Past a
            // gap (more new mail than a page) it goes on from the first page.
            if !older.is_empty() && before.envelopes.iter().any(|envelope| ids.contains(envelope.id.as_str())) {
                listing.next = before.next.clone();
            }
            listing.envelopes.extend(older);
        }
        state.overlay.apply(key, &mut listing.envelopes, fetch_started_at, true);
        let arrivals = self.detect_new_inbox_mail(state, key, &listing.envelopes, &fresh_ids, next.is_some(), page_oldest);
        let unchanged = state.listings.get(key).is_some_and(|before| {
            before.next == listing.next
                && before.envelopes.len() == listing.envelopes.len()
                && before.envelopes.iter().zip(&listing.envelopes).all(|(a, b)| a == b)
        });
        if unchanged {
            if let Some(kept) = state.listings.get_mut(key) {
                kept.restart = next;
            }
            return (false, Vec::new());
        }
        self.cache.save_listing(CachedListing { envelopes: listing.envelopes.clone(), next: listing.next.clone() }, key);
        state.listings.insert(key.clone(), listing);
        let notifications = if arrivals.is_empty() || self.new_mail.receiver_count() == 0 {
            Vec::new()
        } else {
            self.build_new_mail(state, key, arrivals)
        };
        (true, notifications)
    }

    /// Updates inbox baseline/seen ids and returns newly arrived unread incoming envelopes.
    fn detect_new_inbox_mail(
        &self,
        state: &mut State,
        key: &MailboxKey,
        envelopes: &[Arc<Envelope>],
        fresh_ids: &HashSet<String>,
        has_next: bool,
        page_oldest: Option<Date>,
    ) -> Vec<Arc<Envelope>> {
        if Self::role(state, key) != MailboxRole::Inbox {
            return Vec::new();
        }
        if !state.inbox_seeded.contains(key) {
            let seen = state.seen_inbox_ids.entry(key.account.clone()).or_default();
            for envelope in envelopes {
                seen.insert(envelope.id.clone());
            }
            if has_next && let Some(oldest) = page_oldest {
                state.inbox_floor.insert(key.clone(), oldest);
            }
            state.inbox_seeded.insert(key.clone());
            return Vec::new();
        }
        let prev_floor = state.inbox_floor.get(key).copied();
        let own = Self::own_addresses(state);
        let seen = state.seen_inbox_ids.entry(key.account.clone()).or_default();
        let mut arrivals = Vec::new();
        for envelope in envelopes {
            if !fresh_ids.contains(&envelope.id) {
                seen.insert(envelope.id.clone());
                continue;
            }
            if !seen.insert(envelope.id.clone()) {
                continue;
            }
            if envelope.is_seen() || envelope.is_draft() {
                continue;
            }
            if envelope.from.iter().any(|address| own.contains(&address.normalized_email())) {
                continue;
            }
            if let Some(floor) = prev_floor
                && !envelope.date.is_some_and(|date| date > floor)
            {
                continue;
            }
            arrivals.push(envelope.clone());
        }
        if has_next {
            if let Some(oldest) = page_oldest {
                state.inbox_floor.insert(key.clone(), prev_floor.map_or(oldest, |prev| prev.max(oldest)));
            }
        } else {
            state.inbox_floor.remove(key);
        }
        arrivals
    }

    /// Builds `NewMail` records in chronological order, remembering each conversation so `mail show`
    /// and actions work immediately on its `conversationId`.
    fn build_new_mail(
        &self,
        state: &mut State,
        key: &MailboxKey,
        mut arrivals: Vec<Arc<Envelope>>,
    ) -> Vec<(crate::model::MessageRef, answers::NewMail)> {
        arrivals.sort_by(|a, b| {
            let (da, db) = (a.date.unwrap_or(DISTANT_PAST), b.date.unwrap_or(DISTANT_PAST));
            da.total_cmp(&db).then_with(|| a.id.cmp(&b.id))
        });
        let primary_keys: Vec<MailboxKey> = Self::unified_mailboxes(state, MailboxRole::Inbox)
            .into_iter()
            .filter(|k| k.account == key.account)
            .collect();
        let context: Vec<MailboxKey> = Self::default_keys(state)
            .into_iter()
            .filter(|k| k.account == key.account && !primary_keys.contains(k))
            .collect();
        let fetched: Vec<(MailboxKey, Vec<Arc<Envelope>>)> =
            primary_keys.iter().map(|k| (k.clone(), Self::loaded_envelopes(state, k))).collect();
        let listed = Self::threads(state, &fetched, &context, Vec::new(), true);
        let primary_set: HashSet<MailboxKey> = primary_keys.into_iter().collect();

        let mut out = Vec::with_capacity(arrivals.len());
        for envelope in arrivals {
            let conversation = listed
                .conversations
                .iter()
                .find(|c| c.messages.iter().any(|m| *m.key == *key && m.id() == envelope.id));
            let fallback;
            let conversation = match conversation {
                Some(found) => found,
                None => {
                    fallback = Conversation::thread(vec![MailMessage {
                        key: Arc::new(key.clone()),
                        envelope: envelope.clone(),
                        role: MailboxRole::Inbox,
                    }]);
                    &fallback
                }
            };
            remember(state, conversation, &primary_set);
            let tag = self.tag(conversation);
            let msg_ref = crate::model::MessageRef {
                account: key.account.clone(),
                mailbox: key.mailbox.clone(),
                id: envelope.id.clone(),
            };
            let subject = if envelope.subject.is_empty() {
                conversation.subject.clone()
            } else {
                envelope.subject.clone()
            };
            let snippet = self.contents.snippet(&msg_ref).filter(|s| !s.is_empty());
            let body_text = self.contents.body_text(&msg_ref);
            let otp_code = crate::otp::extract(&subject, body_text.as_deref().or(snippet.as_deref()));
            out.push((
                msg_ref,
                answers::NewMail {
                    conversation_id: conversation.id.clone(),
                    message_id: envelope.id.clone(),
                    account: key.account.clone(),
                    subject,
                    date: envelope.date.map(iso8601),
                    from: envelope.from.first().cloned(),
                    unread: !envelope.is_seen(),
                    starred: envelope.is_flagged(),
                    has_attachment: envelope.has_attachment == Some(true),
                    snippet,
                    category: tag.as_ref().map(|tag| tag.category),
                    waiting: tag.as_ref().is_some_and(|tag| tag.to_respond),
                    labels: tag.map(|tag| tag.labels).unwrap_or_default(),
                    otp_code,
                },
            ));
        }
        out
    }

    /// Broadcasts subject-matched OTP arrivals immediately without waiting for body download, and
    /// fetches missing previews/bodies for remaining arrivals at `Priority::Interactive` (bounded
    /// by a short timeout) before extracting any body OTP and broadcasting in chronological order.
    fn publish_new_mail(self: Arc<Self>, items: Vec<(crate::model::MessageRef, answers::NewMail)>) {
        let mut pending = Vec::new();
        for (msg_ref, item) in items {
            if item.otp_code.is_some() {
                let _ = self.new_mail.send(item);
            } else {
                pending.push((msg_ref, item));
            }
        }
        if pending.is_empty() {
            return;
        }
        tokio::spawn(async move {
            let enriched = futures::future::join_all(pending.into_iter().map(|(msg_ref, mut item)| {
                let mail = self.clone();
                async move {
                    if item.snippet.is_none() || item.otp_code.is_none() {
                        let backend = mail.backend(&msg_ref.account);
                        if let Ok((snippet, full_text)) = tokio::time::timeout(
                            std::time::Duration::from_secs(3),
                            mail.contents.preview_with_text(&msg_ref, backend, Priority::Interactive),
                        )
                        .await
                        {
                            if item.snippet.is_none()
                                && let Some(snippet) = snippet
                                && !snippet.is_empty()
                            {
                                item.snippet = Some(snippet);
                            }
                            if item.otp_code.is_none() {
                                item.otp_code = crate::otp::extract(
                                    &item.subject,
                                    full_text.as_deref().or(item.snippet.as_deref()),
                                );
                            }
                        }
                    }
                    item
                }
            }))
            .await;
            for item in enriched {
                let _ = self.new_mail.send(item);
            }
        });
    }

    /// The next page of each of `keys` that has one, fetched at once and kept in mail.db with
    /// the cursor after it; answers the keys whose page failed and whether any mailbox gained new
    /// envelopes (as opposed to only restarting or catching up past already-cached ones).
    async fn fetch_next_pages(self: &Arc<Self>, keys: &[MailboxKey]) -> (HashMap<MailboxKey, ApiError>, bool) {
        let (jobs, started_at): (Vec<(MailboxKey, String)>, u64) = {
            let state = self.state();
            let jobs = keys
                .iter()
                .filter_map(|key| state.listings.get(key).and_then(|listing| listing.next.clone()).map(|next| (key.clone(), next)))
                .collect();
            (jobs, state.overlay.clock())
        };
        let mut running: FuturesUnordered<_> = jobs
            .into_iter()
            .filter_map(|(key, cursor)| self.backend(&key.account).map(|backend| (key, cursor, backend)))
            .map(|(key, cursor, backend)| async move {
                let result = tokio::time::timeout(
                    FIRST_PAGE_TIMEOUT,
                    backend.envelopes(&key.mailbox, Some(&cursor), PAGE_SIZE, Priority::Interactive),
                )
                .await
                .unwrap_or_else(|_| Err(ApiError::new(0, "Loading more messages timed out.")));
                (key, cursor, result)
            })
            .collect();
        let mut grew = false;
        let mut failures = HashMap::new();
        let mut needs_first_page: Vec<(MailboxKey, String)> = Vec::new();
        while let Some((key, cursor, result)) = running.next().await {
            let mut state = self.state();
            let s = &mut *state;
            let Some(listing) = s.listings.get_mut(&key) else { continue };
            if listing.next.as_deref() != Some(cursor.as_str()) {
                continue;
            }
            match result {
                Ok(page) => {
                    let count = listing.envelopes.len();
                    listing.append_unknown(page.envelopes);
                    listing.next = page.next;
                    s.overlay.apply(&key, &mut listing.envelopes, started_at, false);
                    grew |= listing.envelopes.len() != count;
                    let kept = CachedListing { envelopes: listing.envelopes.clone(), next: listing.next.clone() };
                    self.cache.save_listing(kept, &key);
                    grew |= self.settle_pending(&mut state, &key);
                    drop(state);
                    self.account_loaded(&key.account);
                }
                Err(error) => {
                    // A cursor kept on disk went stale: page on from the first page's instead.
                    if [400, 404, 410].contains(&error.status) {
                        if let Some(restart) = listing.restart.clone()
                            && restart != cursor
                        {
                            listing.next = Some(restart);
                            let kept = CachedListing { envelopes: listing.envelopes.clone(), next: listing.next.clone() };
                            self.cache.save_listing(kept, &key);
                            continue;
                        }
                        if listing.restart.is_none() {
                            needs_first_page.push((key, cursor));
                            continue;
                        }
                    }
                    drop(state);
                    self.report(&key.account, &error);
                    if error.cuts_off() {
                        let _ = self.account_failed(&key.account, &error, false);
                    }
                    failures.insert(key, error);
                }
            }
        }
        // Mailboxes loaded straight from mail.db had no fresh first page yet: fetch page 1 to
        // replace the stale disk cursor with a live restart token.
        if !needs_first_page.is_empty() {
            let restart_started_at = self.state().overlay.clock();
            let mut restarts: FuturesUnordered<_> = needs_first_page
                .into_iter()
                .filter_map(|(key, stale)| self.backend(&key.account).map(|backend| (key, stale, backend)))
                .map(|(key, stale, backend)| async move {
                    let result = tokio::time::timeout(
                        FIRST_PAGE_TIMEOUT,
                        backend.envelopes(&key.mailbox, None, PAGE_SIZE, Priority::Interactive),
                    )
                    .await
                    .unwrap_or_else(|_| Err(ApiError::new(0, "Refreshing this mailbox timed out.")));
                    (key, stale, result)
                })
                .collect();
            while let Some((key, stale, result)) = restarts.next().await {
                match result {
                    Ok(page) => {
                        let mut state = self.state();
                        let s = &mut *state;
                        let Some(listing) = s.listings.get_mut(&key) else { continue };
                        if listing.next.as_deref() != Some(stale.as_str()) {
                            continue;
                        }
                        let before_len = listing.envelopes.len();
                        let fresh: Vec<Arc<Envelope>> = page.envelopes.into_iter().map(Arc::new).collect();
                        let fresh_ids: HashSet<&str> = fresh.iter().map(|e| e.id.as_str()).collect();
                        let oldest = fresh.iter().filter_map(|e| e.date).reduce(f64::min).unwrap_or(DISTANT_PAST);
                        let older: Vec<Arc<Envelope>> = listing
                            .envelopes
                            .iter()
                            .filter(|e| !fresh_ids.contains(e.id.as_str()) && e.date.unwrap_or(DISTANT_PAST) <= oldest)
                            .cloned()
                            .collect();
                        let mut merged = fresh;
                        merged.extend(older);
                        s.overlay.apply(&key, &mut merged, restart_started_at, false);
                        listing.envelopes = merged;
                        listing.next = page.next.clone();
                        listing.restart = page.next;
                        grew |= listing.envelopes.len() != before_len;
                        let kept = CachedListing { envelopes: listing.envelopes.clone(), next: listing.next.clone() };
                        self.cache.save_listing(kept, &key);
                        grew |= self.settle_pending(&mut state, &key);
                    }
                    Err(error) => {
                        self.report(&key.account, &error);
                        if error.cuts_off() {
                            let _ = self.account_failed(&key.account, &error, false);
                        }
                        failures.insert(key, error);
                    }
                }
            }
        }
        if grew {
            let shown = Self::default_keys(&self.state());
            if keys.iter().any(|key| shown.contains(key)) {
                self.conversations_changed();
            }
        }
        (failures, grew)
    }

    fn messages(state: &State, key: &MailboxKey, envelopes: &[Arc<Envelope>]) -> Vec<MailMessage> {
        let role = Self::role(state, key);
        let shared = Arc::new(key.clone());
        envelopes.iter().map(|envelope| MailMessage { key: shared.clone(), envelope: envelope.clone(), role }).collect()
    }

    /// Threads `fetched` (the listed mailboxes) with `context`'s loaded mail. `inboxes` (every
    /// listed mailbox is an inbox) adds the conversations the user started and folds one
    /// sender's repeats.
    fn threads(
        state: &State,
        fetched: &[(MailboxKey, Vec<Arc<Envelope>>)],
        context: &[MailboxKey],
        failures: Vec<String>,
        inboxes: bool,
    ) -> AgentListing {
        let mut primary_keys: Vec<&(MailboxKey, Vec<Arc<Envelope>>)> = fetched.iter().collect();
        primary_keys.sort_by(|a, b| a.0.cmp(&b.0));
        let primary: Vec<MailMessage> =
            primary_keys.iter().flat_map(|(key, envelopes)| Self::messages(state, key, envelopes)).collect();
        let context: Vec<MailMessage> =
            context.iter().flat_map(|key| Self::messages(state, key, &Self::loaded_envelopes(state, key))).collect();
        let due = std::cell::RefCell::new(Vec::new());
        // Inboxes also list the conversations the user started.
        let admit = |conversation: &Conversation| {
            inboxes && started::started_key(conversation).is_some_and(|key| state.started.lists(&key, &mut due.borrow_mut()))
        };
        let threaded = threader::conversations(primary, context, &admit);
        let conversations = if inboxes { threader::merge_repeats(threaded) } else { threaded };
        AgentListing {
            conversations,
            primary: fetched.iter().map(|(key, _)| key.clone()).collect(),
            failures,
            next: None,
            due: due.into_inner(),
        }
    }

    /// One page of `keys`' conversations that pass `include`, newest first. Unless `cached`, the
    /// first page fetches the providers' first pages, and every page fetches further pages until
    /// it is complete: every mailbox with more mail has been listed back past the page's oldest
    /// conversation, Sent too for inboxes, which list the conversations the user started. A
    /// mailbox whose page failed is not asked again for this listing. `cached` answers what is
    /// held without a request, so a front end's list never waits on a provider (MS-278).
    async fn agent_listing(
        self: &Arc<Self>,
        keys: &[MailboxKey],
        cursor: Option<&Cursor>,
        limit: usize,
        cached: bool,
        include: &(dyn Fn(&State, &Conversation) -> bool + Sync),
    ) -> AgentListing {
        let mut failures: Vec<String> = keys
            .iter()
            .filter(|key| self.accounts.record(&key.account).is_none())
            .map(|key| format!("{}: signed out", key.account))
            .collect();
        let context = Self::context_keys(&self.state(), keys);
        let all: Vec<MailboxKey> = keys.iter().chain(&context).cloned().collect();
        self.load_cached_listings(&all).await;
        if cursor.is_none() && !cached {
            let failed = self.fetch_first_pages(&all, false).await;
            let state = self.state();
            for key in keys {
                if let Some(error) = failed.get(key) {
                    let name = Self::mailbox(&state, key).map_or(key.mailbox.as_str(), Mailbox::display_name);
                    failures.push(format!("{} {}: {}", key.account, name, error.message));
                }
            }
        }
        failures.sort();
        let mut given_up: HashSet<MailboxKey> = HashSet::new();
        let mut seen_cursors: HashSet<(MailboxKey, String)> = HashSet::new();
        let mut round = 0;
        let mut catch_up_rounds = 0;
        loop {
            let step = {
                let state = self.state();
                let inboxes = !keys.is_empty() && keys.iter().all(|key| Self::role(&state, key) == MailboxRole::Inbox);
                let paged: Vec<&MailboxKey> = keys
                    .iter()
                    .chain(context.iter().filter(|key| inboxes && Self::role(&state, key) == MailboxRole::Sent))
                    .collect();
                let fetched: Vec<(MailboxKey, Vec<Arc<Envelope>>)> =
                    keys.iter().map(|key| (key.clone(), Self::loaded_envelopes(&state, key))).collect();
                let listed = Self::threads(&state, &fetched, &context, failures.clone(), inboxes);
                let matching: Vec<Conversation> =
                    listed.conversations.iter().filter(|conversation| include(&state, conversation)).cloned().collect();
                let start = cursor.map_or(0, |cursor| cursor.start(&matching));
                let end = (start + limit).min(matching.len());
                // The page's oldest date when the page is full; a short page needs every
                // mailbox exhausted.
                let floor = (start + limit <= matching.len()).then(|| matching[end - 1].latest_date.unwrap_or(DISTANT_PAST));
                let short: Vec<MailboxKey> = paged
                    .iter()
                    .copied()
                    .filter(|key| {
                        if cached || given_up.contains(*key) || !Self::has_next_page(&state, key) {
                            return false;
                        }
                        let Some(floor) = floor else { return true };
                        let oldest = Self::loaded_envelopes(&state, key)
                            .iter()
                            .filter_map(|envelope| envelope.date)
                            .reduce(f64::min)
                            .unwrap_or(DISTANT_FUTURE);
                        oldest > floor
                    })
                    .cloned()
                    .collect();
                if short.is_empty() || round == AGENT_PAGE_ROUNDS || catch_up_rounds == AGENT_CATCH_UP_ROUNDS {
                    let page: Vec<Conversation> = matching[start..end].to_vec();
                    let more = matching.len() > end || paged.iter().any(|key| Self::has_next_page(&state, key));
                    // Never drop the caller's cursor while more mail remains: an empty page from
                    // a transient failure, a catch-up cap, or newly fetched mail that merged into
                    // existing threads must still let the next request continue.
                    let next = if more { page.last().map(Cursor::after).or_else(|| cursor.cloned()) } else { None };
                    Ok(AgentListing { conversations: page, next, ..listed })
                } else {
                    let mut ask = Vec::with_capacity(short.len());
                    for key in short {
                        let Some(next) = state.listings.get(&key).and_then(|listing| listing.next.clone()) else {
                            continue;
                        };
                        if seen_cursors.insert((key.clone(), next)) {
                            ask.push(key);
                        } else {
                            given_up.insert(key);
                        }
                    }
                    if ask.is_empty() {
                        let page: Vec<Conversation> = matching[start..end].to_vec();
                        let more = matching.len() > end || paged.iter().any(|key| Self::has_next_page(&state, key));
                        let next = if more { page.last().map(Cursor::after).or_else(|| cursor.cloned()) } else { None };
                        Ok(AgentListing { conversations: page, next, ..listed })
                    } else {
                        Err(ask)
                    }
                }
            };
            match step {
                Ok(mut listing) => {
                    self.check_started(std::mem::take(&mut listing.due));
                    return listing;
                }
                Err(short) => {
                    let (failed, grew) = self.fetch_next_pages(&short).await;
                    let state = self.state();
                    for (key, error) in failed {
                        let name = Self::mailbox(&state, &key).map_or(key.mailbox.as_str(), Mailbox::display_name);
                        failures.push(format!("{} {}: {}", key.account, name, error.message));
                        given_up.insert(key);
                    }
                    failures.sort();
                    if grew {
                        round += 1;
                    } else {
                        catch_up_rounds += 1;
                    }
                }
            }
        }
    }

    /// The providers' search over every mailbox of `accounts` but trash and junk; with `held`,
    /// the mail already loaded instead (`held_search`), and with `quick`, Gmail's answer without
    /// the attachment check of messages it hasn't shown before (MS-352).
    async fn agent_search(
        self: &Arc<Self>,
        accounts: &[String],
        query: &str,
        page_size: usize,
        held: bool,
        quick: bool,
    ) -> AgentListing {
        self.agent_search_with_timeout(accounts, query, page_size, held, quick, SEARCH_TIMEOUT).await
    }

    async fn agent_search_with_timeout(
        self: &Arc<Self>,
        accounts: &[String],
        query: &str,
        page_size: usize,
        held: bool,
        quick: bool,
        timeout: std::time::Duration,
    ) -> AgentListing {
        let jobs: Vec<(String, Arc<Backend>)> =
            accounts.iter().filter_map(|account| self.backend(account).map(|backend| (account.clone(), backend))).collect();
        let mut failures: Vec<String> = accounts
            .iter()
            .filter(|account| !jobs.iter().any(|(name, _)| name == *account))
            .map(|account| format!("{account}: signed out"))
            .collect();
        // The screenshot mode's stand-in provider holds no mail (MS-331).
        #[cfg(feature = "shots")]
        let held = held || crate::shots::running();
        let mut running: FuturesUnordered<_> = jobs
            .into_iter()
            .map(|(account, backend)| async move {
                if held {
                    let hits = self.held_search(&account, query).await;
                    return (account, Ok(hits));
                }
                let result = tokio::time::timeout(timeout, backend.search(query, page_size, quick))
                    .await
                    .unwrap_or_else(|_| Err(ApiError::new(0, "Searching this account timed out.")));
                (account, result)
            })
            .collect();
        let mut fetched: Vec<(MailboxKey, Vec<Arc<Envelope>>)> = Vec::new();
        while let Some((account, result)) = running.next().await {
            match result {
                Ok(hits) => {
                    let state = self.state();
                    for hit in hits {
                        let key = MailboxKey::new(&account, &hit.mailbox);
                        let Some(role) = Self::mailbox(&state, &key).map(|mailbox| mailbox.role) else { continue };
                        if matches!(role, MailboxRole::Trash | MailboxRole::Junk) {
                            continue;
                        }
                        match fetched.iter_mut().find(|(known, _)| *known == key) {
                            Some((_, envelopes)) => envelopes.push(Arc::new(hit.envelope)),
                            None => fetched.push((key, vec![Arc::new(hit.envelope)])),
                        }
                    }
                }
                Err(error) => failures.push(format!("{account}: {}", error.message)),
            }
        }
        failures.sort();
        let primary: Vec<MailboxKey> = fetched.iter().map(|(key, _)| key.clone()).collect();
        let context: Vec<MailboxKey> = Self::context_keys(&self.state(), &primary)
            .into_iter()
            .filter(|key| !primary.contains(key))
            .collect();
        self.load_cached_listings(&context).await;
        Self::threads(&self.state(), &fetched, &context, failures, false)
    }

    /// What mail.db lists of `account` that matches `query` (`held_match`): no provider is asked.
    async fn held_search(self: &Arc<Self>, account: &str, query: &str) -> Vec<crate::backend::SearchHit> {
        let keys: Vec<MailboxKey> =
            self.state().mailboxes.get(account).into_iter().flatten().map(|mailbox| MailboxKey::new(account, &mailbox.id)).collect();
        self.load_cached_listings(&keys).await;
        let state = self.state();
        keys.iter()
            .filter_map(|key| Some((key, state.listings.get(key)?)))
            .flat_map(|(key, listing)| listing.envelopes.iter().map(move |envelope| (key, envelope)))
            .filter(|(_, envelope)| held_match(envelope, query))
            .map(|(key, envelope)| crate::backend::SearchHit { mailbox: key.mailbox.clone(), envelope: Envelope::clone(envelope) })
            .collect()
    }

    // MARK: - Commands

    pub(crate) async fn run(self: &Arc<Self>, command: &str, args: &Arguments) -> Result<Value, EngineError> {
        match command {
            "mailboxes" => self.mailboxes_command(args),
            "mail.list" => self.list(args, None).await,
            "mail.search" => {
                let query = args.required("query")?;
                self.list(args, Some(query)).await
            }
            "mail.show" => self.show(args).await,
            "mail.remote" => {
                let (allowed, untrusted) = self.remote_content(&args.required("id")?)?;
                Ok(answers::json(&answers::RemoteContent { allowed, untrusted }))
            }
            "mail.previews" => self.previews(args).await,
            "mail.read" | "mail.star" | "mail.archive" | "mail.trash" | "mail.restore" => self.act(command, args).await,
            "mail.autoread" | "mail.autoread.undo" => self.auto_read_command(command, args).await,
            "mail.undo" => self.undo_command(args).await,
            "mail.send" => self.send_command(args).await,
            "mail.reply" => self.reply_command(args).await,
            "mail.watch" => Err(EngineError::usage(
                "`mail.watch` is a streaming command; use `mailstream mail watch` over the control socket.",
            )),
            _ => unreachable!("{command} is a mail command"),
        }
    }

    fn unknown_account(id: &str) -> EngineError {
        EngineError::new("unknown_account", format!("No account {id}; `mailstream accounts list` shows them."))
    }

    /// The `account` filter's account, when the mail store has it.
    fn account_filter(&self, args: &Arguments) -> Result<Option<String>, EngineError> {
        let Some(id) = args.string("account").map(|id| id.to_lowercase()) else { return Ok(None) };
        if !self.state().accounts.iter().any(|account| account.name == id) {
            return Err(Self::unknown_account(&id));
        }
        Ok(Some(id))
    }

    fn account_names(&self, args: &Arguments) -> Result<Vec<String>, EngineError> {
        Ok(match self.account_filter(args)? {
            Some(id) => vec![id],
            None => self.state().accounts.iter().map(|account| account.name.clone()).collect(),
        })
    }

    fn mailboxes_command(&self, args: &Arguments) -> Result<Value, EngineError> {
        let names = self.account_names(args)?;
        let state = self.state();
        let mut out = Map::new();
        for name in names {
            let boxes: Vec<answers::Mailbox> = state
                .mailboxes
                .get(&name)
                .into_iter()
                .flatten()
                .map(|mailbox| answers::Mailbox {
                    id: mailbox.id.clone(),
                    name: mailbox.display_name().into(),
                    role: mailbox.role,
                    unread: mailbox.unread,
                    total: mailbox.total,
                })
                .collect();
            out.insert(name, answers::json(&boxes));
        }
        Ok(Value::Object(out))
    }

    fn mailbox_keys(&self, args: &Arguments) -> Result<Vec<MailboxKey>, EngineError> {
        let account = self.account_filter(args)?;
        let names = args.list("mailbox").unwrap_or_else(|| vec!["inbox".into()]);
        let state = self.state();
        let mut keys: Vec<MailboxKey> = Vec::new();
        for name in names {
            match MailboxRole::named(&name.to_lowercase()).filter(|role| *role != MailboxRole::Other) {
                Some(role) => {
                    let boxes: Vec<MailboxKey> = Self::unified_mailboxes(&state, role)
                        .into_iter()
                        .filter(|key| account.as_ref().is_none_or(|account| &key.account == account))
                        .collect();
                    if boxes.is_empty() {
                        let within = account.as_ref().map(|account| format!(" in {account}")).unwrap_or_default();
                        return Err(EngineError::new("unknown_mailbox", format!("No {} mailbox{within}.", role.as_str())));
                    }
                    keys.extend(boxes);
                }
                None => {
                    let matches: Vec<MailboxKey> = state
                        .accounts
                        .iter()
                        .filter(|known| account.as_ref().is_none_or(|account| &known.name == account))
                        .flat_map(|known| state.mailboxes.get(&known.name).into_iter().flatten())
                        .filter(|mailbox| mailbox.id == name || mailbox.name.to_lowercase() == name.to_lowercase())
                        .map(Mailbox::key)
                        .collect();
                    if matches.is_empty() {
                        return Err(EngineError::new(
                            "unknown_mailbox",
                            format!("No mailbox \"{name}\"; use a role or an id from `mailstream mailboxes`."),
                        ));
                    }
                    keys.extend(matches);
                }
            }
        }
        let mut seen = HashSet::new();
        keys.retain(|key| seen.insert(key.clone()));
        Ok(keys)
    }

    async fn list(self: &Arc<Self>, args: &Arguments, query: Option<String>) -> Result<Value, EngineError> {
        let limit = args.int("limit").unwrap_or(25).clamp(1, 200) as usize;
        // Unknown categories filter nothing, as the Swift engine's `MailCategory(rawValue:)` reads them.
        let category = args.string("category").and_then(|name| Category::named(&name));
        let (unread, starred, waiting) = (args.bool("unread"), args.bool("starred"), args.bool("waiting"));
        let include = move |_: &State, conversation: &Conversation| {
            if unread && !conversation.is_unread {
                return false;
            }
            if starred && !conversation.is_flagged {
                return false;
            }
            if category.is_none() && !waiting {
                return true;
            }
            let tag = self.tag(conversation);
            if let Some(category) = category
                && tag.as_ref().map(|tag| tag.category) != Some(category)
            {
                return false;
            }
            !waiting || tag.is_some_and(|tag| tag.to_respond)
        };
        let listing = match &query {
            Some(query) => {
                let accounts = self.account_names(args)?;
                let (held, quick) = (args.bool("cached"), args.bool("quick"));
                let mut listing = self.agent_search(&accounts, query, limit.clamp(25, 200), held, quick).await;
                let state = self.state();
                listing.conversations =
                    listing.conversations.into_iter().filter(|conversation| include(&state, conversation)).take(limit).collect();
                drop(state);
                listing
            }
            None => {
                let cursor = match args.string("cursor") {
                    Some(text) => {
                        Some(Cursor::parse(&text).ok_or_else(|| EngineError::usage("--cursor: not a `next` from mail list."))?)
                    }
                    None => None,
                };
                let keys = self.mailbox_keys(args)?;
                let inboxes = {
                    let state = self.state();
                    keys.iter().all(|key| Self::role(&state, key) == MailboxRole::Inbox)
                };
                if waiting && inboxes {
                    // Every waiting conversation at once, loaded or not (MS-548).
                    self.waiting_listing(&keys, cursor.as_ref(), limit, args.bool("cached"), &include).await
                } else {
                    if cursor.is_none() {
                        self.state().active_keys = keys.clone();
                    }
                    self.agent_listing(&keys, cursor.as_ref(), limit, args.bool("cached"), &include).await
                }
            }
        };
        if listing.primary.is_empty() && !listing.failures.is_empty() {
            return Err(EngineError::new("provider", listing.failures.join("; ")));
        }
        let conversations: Vec<answers::Conversation> = {
            let mut state = self.state();
            for conversation in &listing.conversations {
                remember(&mut state, conversation, &listing.primary);
            }
            listing.conversations.iter().map(|conversation| self.summary(&state, conversation, &listing.primary)).collect()
        };
        // Previews missing now load in the background; `mail.previews` waits for them. A search's
        // don't: its results are mostly mail not loaded, and Gmail's quota would go on bodies of
        // rows nobody looks at; the front end asks for the rows it shows (MS-352).
        if query.is_none() {
            let prefetch = listing
                .conversations
                .iter()
                .map(|conversation| {
                    let latest = conversation.latest().message_ref();
                    let backend = self.backend(&latest.account);
                    (latest, backend)
                })
                .collect();
            self.contents.prefetch(prefetch);
        }
        let mut answer = answers::json(&answers::Listing {
            conversations,
            failures: listing.failures,
            next: listing.next.map(|cursor| cursor.text()),
        });
        // Searches have no pages.
        if query.is_some() {
            answer.as_object_mut().expect("a listing is an object").remove("next");
        }
        Ok(answer)
    }

    /// `conversation` as lists show it, listed from the mailboxes `primary`.
    fn summary(&self, state: &State, conversation: &Conversation, primary: &HashSet<MailboxKey>) -> answers::Conversation {
        let own = Self::own_addresses(state);
        let latest = conversation.latest();
        let mut seen = HashSet::new();
        let participants: Vec<String> = conversation
            .messages
            .iter()
            .flat_map(|message| message.envelope.from.iter())
            .filter(|address| seen.insert(address.normalized_email()))
            .map(|address| if own.contains(&address.normalized_email()) { "me".into() } else { address.display_name() })
            .collect();
        let mut roles: Vec<MailboxRole> = conversation.messages.iter().map(|message| message.role).collect();
        roles.sort_by_key(|role| role.as_str());
        roles.dedup();
        let real_tag = self.tagging.tag_for(conversation);
        let tag = real_tag.clone().or_else(|| self.tag(conversation));
        let started = started::is_started(conversation, primary);
        let categorizing = self.tagging.is_enabled() && real_tag.is_none() && !started;
        answers::Conversation {
            id: conversation.id.clone(),
            account: conversation.account.clone(),
            subject: conversation.subject.clone(),
            date: conversation.latest_date.map(iso8601),
            from: latest.envelope.from.first().cloned(),
            from_me: latest.is_from_user(&own),
            peers: conversation_peers(conversation, &own),
            participants,
            message_count: conversation.messages.len() as u32,
            unread: conversation.is_unread,
            starred: conversation.is_flagged,
            has_attachment: conversation.has_attachment,
            mailboxes: roles,
            snippet: self.contents.snippet(&conversation.latest().message_ref()),
            category: tag.as_ref().map(|tag| tag.category),
            waiting: tag.as_ref().is_some_and(|tag| tag.to_respond),
            labels: tag.map(|tag| tag.labels).unwrap_or_default(),
            categorizing,
            started,
            tag: String::new(),
            title: String::new(),
            when: String::new(),
            section: String::new(),
            avatar: Default::default(),
        }
    }

    /// A conversation handed out before, or one of the default list's.
    pub(crate) fn lookup(&self, id: &str) -> Result<Conversation, EngineError> {
        self.known(id).map(|known| known.conversation)
    }

    /// `lookup`'s conversation with the mailboxes it was listed from: the default list's for
    /// one of its conversations.
    fn known(&self, id: &str) -> Result<Known, EngineError> {
        let state = self.state();
        if let Some(found) = state.known.get(id) {
            return Ok(found.clone());
        }
        let keys = Self::default_keys(&state);
        let primary = Self::unified_mailboxes(&state, MailboxRole::Inbox);
        let context: Vec<MailboxKey> = keys.iter().filter(|key| !primary.contains(key)).cloned().collect();
        let fetched: Vec<(MailboxKey, Vec<Arc<Envelope>>)> =
            primary.iter().map(|key| (key.clone(), Self::loaded_envelopes(&state, key))).collect();
        let listed = Self::threads(&state, &fetched, &context, Vec::new(), true);
        if let Some(conversation) = listed.conversations.into_iter().find(|conversation| conversation.id == id) {
            return Ok(Known { conversation, primary: primary.into_iter().collect() });
        }
        Err(EngineError::new(
            "unknown_conversation",
            format!(
                "Unknown conversation {id}. Ids come from `mail list`, `mail search` or `mail show`, and are remembered while the app runs."
            ),
        ))
    }

    async fn previews(self: &Arc<Self>, args: &Arguments) -> Result<Value, EngineError> {
        let ids = args.list("ids").unwrap_or_default();
        if ids.is_empty() {
            return Err(EngineError::usage("Give at least one conversation id."));
        }
        let mut jobs = Vec::with_capacity(ids.len());
        for id in ids {
            let latest = self.lookup(&id)?.latest().message_ref();
            jobs.push((id, latest));
        }
        let answers = futures::future::join_all(jobs.into_iter().map(|(id, latest)| async move {
            let backend = self.backend(&latest.account);
            (id, self.contents.preview(&latest, backend).await)
        }))
        .await;
        Ok(Value::Object(answers.into_iter().map(|(id, snippet)| (id, json!(snippet))).collect()))
    }

    async fn show(self: &Arc<Self>, args: &Arguments) -> Result<Value, EngineError> {
        let known = self.known(&args.required("id")?)?;
        let conversation = &known.conversation;
        let max_chars = args.int("max-chars").unwrap_or(20_000).max(0) as usize;
        let html = args.bool("html");
        let bodies = futures::future::join_all(conversation.messages.iter().map(|message| async move {
            let reference = message.message_ref();
            let backend = self.backend(&reference.account);
            self.contents.load(&reference, backend).await
        }))
        .await;
        let summary = {
            let state = self.state();
            self.summary(&state, conversation, &known.primary)
        };
        let messages: Vec<Value> = conversation
            .messages
            .iter()
            .zip(bodies)
            .map(|(message, body)| self.message_json(message, body, max_chars, html))
            .collect();
        let mut out = answers::json(&summary);
        out["messages"] = Value::Array(messages);
        Ok(out)
    }

    fn message_json(
        &self,
        message: &MailMessage,
        body: Result<Arc<crate::model::MessageContent>, String>,
        max_chars: usize,
        html: bool,
    ) -> Value {
        let envelope = &message.envelope;
        let mut item = answers::Message {
            id: envelope.id.clone(),
            mailbox: message.mailbox().into(),
            role: message.role,
            from: envelope.from.clone(),
            to: envelope.to.clone(),
            cc: Vec::new(),
            delivered_to: Vec::new(),
            date: envelope.date.map(iso8601),
            subject: envelope.subject.clone(),
            unread: !envelope.is_seen(),
            starred: envelope.is_flagged(),
            text: None,
            truncated: false,
            attachments: Vec::new(),
            html: None,
            error: None,
            invitation: None,
            when: String::new(),
            time: String::new(),
            avatar: Default::default(),
            divider: String::new(),
            continued: false,
        };
        match body {
            Ok(content) => {
                let text = content
                    .text
                    .clone()
                    .filter(|text| !text.is_empty())
                    .or_else(|| content.html.as_deref().map(crate::text::strip_html))
                    .unwrap_or_default();
                let (shown, truncated) = crate::text::prefix_characters(&text, max_chars);
                let reference = message.message_ref();
                item.cc = content.cc.clone();
                item.delivered_to = content.delivered_to.clone();
                item.text = Some(shown.into());
                item.truncated = truncated;
                if html && let Some(body) = &content.html {
                    // Inline parts point at the reader's `mscid:` scheme; other clients read the cached files.
                    item.html = Some(
                        body.replace(&MailCache::part_url_base(&reference), &self.cache.message_directory_url(&reference)),
                    );
                }
                item.attachments = content
                    .attachments
                    .iter()
                    .filter(|attachment| !attachment.inline)
                    .map(|attachment| answers::Attachment {
                        filename: attachment.filename.clone(),
                        mime: attachment.mime.clone(),
                        size: attachment.size,
                        path: self.cache.attachment_path(&attachment.stored_name, &reference).to_string_lossy().into(),
                    })
                    .collect();
                item.invitation = self.invitation_of(&content, &reference).as_ref().map(crate::ics::Invitation::answer);
                answers::json(&item)
            }
            Err(message) => {
                item.error = Some(message);
                // A body that did not load has none of its fields.
                let mut json = answers::json(&item);
                let fields = json.as_object_mut().expect("a message is an object");
                for field in ["cc", "truncated", "attachments"] {
                    fields.remove(field);
                }
                json
            }
        }
    }

    /// The invitation message `message` of conversation `id` carries, and the account it came to.
    pub(crate) async fn invitation(
        self: &Arc<Self>,
        id: &str,
        message: &str,
    ) -> Result<(String, Option<crate::ics::Invitation>), EngineError> {
        let conversation = self.lookup(id)?;
        let found = conversation.messages.iter().find(|candidate| candidate.id() == message).ok_or_else(|| {
            EngineError::new("unknown_message", format!("No message {message} in conversation {id}."))
        })?;
        let reference = found.message_ref();
        let content = self
            .contents
            .load(&reference, self.backend(&reference.account))
            .await
            .map_err(|error| EngineError::new("content_failed", error))?;
        let invitation = self.invitation_of(&content, &reference);
        Ok((reference.account, invitation))
    }

    /// The invitation read when the message was fetched, or from its `.ics` part when it was
    /// fetched before invitations were read (or by the Swift engine).
    fn invitation_of(&self, content: &crate::model::MessageContent, reference: &crate::model::MessageRef) -> Option<crate::ics::Invitation> {
        content.invitation.clone().or_else(|| {
            let part = content.attachments.iter().find(|part| crate::ics::is_calendar(&part.mime, &part.filename))?;
            crate::ics::parse(&std::fs::read(self.cache.attachment_path(&part.stored_name, reference)).ok()?)
        })
    }

    // MARK: - Remote content

    /// Lowercased addresses the user has written to in loaded listings: recipients of sent mail.
    fn correspondents(state: &State) -> HashSet<String> {
        let own = Self::own_addresses(state);
        let mut out = HashSet::new();
        for (key, listing) in &state.listings {
            let sent = Self::role(state, key) == MailboxRole::Sent;
            for envelope in &listing.envelopes {
                if sent || envelope.from.iter().any(|address| own.contains(&address.normalized_email())) {
                    out.extend(envelope.to.iter().map(Address::normalized_email));
                }
            }
        }
        out
    }

    /// Whether remote images and fonts of conversation `id` load on their own, and the senders
    /// that keep them from it: the "known senders" policy of most mail clients. Mail from the
    /// user's own addresses, from anyone they have written to, or from a sender they chose to
    /// trust (`remoteContent.trustedSenders`) loads remote content; junk never does.
    pub fn remote_content(&self, id: &str) -> Result<(bool, Vec<Address>), EngineError> {
        let conversation = self.lookup(id)?;
        let state = self.state();
        let own = Self::own_addresses(&state);
        let trusted: HashSet<String> = match self.settings.value(Setting::TrustedSenders) {
            Value::Array(senders) => senders.iter().filter_map(|sender| sender.as_str().map(str::to_lowercase)).collect(),
            _ => HashSet::new(),
        };
        // Replies inside this thread count too, so a search result's sender is known before the
        // sent mailbox holding the reply is loaded.
        let mut known = Self::correspondents(&state);
        for message in conversation.messages.iter().filter(|message| message.is_from_user(&own)) {
            known.extend(message.envelope.to.iter().map(Address::normalized_email));
        }
        let mut seen = HashSet::new();
        let untrusted: Vec<Address> = conversation
            .messages
            .iter()
            .flat_map(|message| message.envelope.from.iter())
            .filter(|sender| {
                let email = sender.normalized_email();
                !own.contains(&email) && !known.contains(&email) && !trusted.contains(&email) && seen.insert(email)
            })
            .cloned()
            .collect();
        let junk = conversation.messages.iter().any(|message| message.role == MailboxRole::Junk);
        Ok((!junk && untrusted.is_empty(), untrusted))
    }

    // MARK: - Reporting

    fn report(&self, account: &str, error: &ApiError) {
        if !error.cuts_off() {
            return;
        }
        self.state().problem = Some((account.to_string(), format!("{account}: {}", error.message)));
        self.events.emit_soon("problems");
    }

    /// `account` can't get its mail (`ApiError::cuts_off`): `status` says so for it alone until
    /// its mail loads again; `problems` announces the change.
    ///
    /// Genuine auth failures (`needs_reauth`) and non-transient errors report immediately. A single
    /// transient failure during a `background` refresh on an already-connected account schedules a
    /// quick retry (`TRANSIENT_GRACE_RETRY`) without flipping the account to "can't connect"; if
    /// the retry also fails (or on explicit refresh / startup), the problem is surfaced and
    /// foreground recovery retries continue with bounded backoff so the account self-heals without
    /// waiting out `sync.pushPollSeconds` (MS-522).
    fn account_failed(self: &Arc<Self>, account: &str, error: &ApiError, background: bool) -> bool {
        let (emit, schedule_delay, surfaced) = {
            let mut state = self.state();
            if !state.accounts.iter().any(|known| known.name == account) {
                return false;
            }
            if error.needs_reauth() || !error.is_transient() {
                state.transient_failures.remove(account);
                if let Some(handle) = state.retry_tasks.remove(account) {
                    handle.abort();
                }
                let next = AccountProblem { message: error.message.clone(), needs_reauth: error.needs_reauth() };
                let changed = state.account_problems.insert(account.into(), next.clone()).as_ref() != Some(&next);
                (changed, None, true)
            } else {
                let count = state.transient_failures.entry(account.into()).or_insert(0);
                *count = count.saturating_add(1);
                let count = *count;
                let suppress = background
                    && count == 1
                    && state.ever_loaded.contains(account)
                    && !state.account_problems.contains_key(account);
                let changed = if suppress {
                    false
                } else {
                    let next = AccountProblem { message: error.message.clone(), needs_reauth: false };
                    state.account_problems.insert(account.into(), next.clone()).as_ref() != Some(&next)
                };
                let delay = if state.retry_tasks.contains_key(account) {
                    None
                } else if suppress {
                    Some(TRANSIENT_GRACE_RETRY)
                } else {
                    let shift = count.saturating_sub(if background { 2 } else { 1 }).min(4);
                    let base_ms = TRANSIENT_RECOVERY_BASE.as_millis() as u64;
                    let max_ms = TRANSIENT_RECOVERY_MAX.as_millis() as u64;
                    Some(std::time::Duration::from_millis((base_ms << shift).min(max_ms)))
                };
                (changed, delay, !suppress)
            }
        };
        if emit {
            self.events.emit_soon("problems");
        }
        if let Some(delay) = schedule_delay {
            self.schedule_transient_retry(account, delay);
        }
        surfaced
    }

    /// Schedules one foreground-only retry for `account` after `delay`.
    fn schedule_transient_retry(self: &Arc<Self>, account: &str, delay: std::time::Duration) {
        let weak = Arc::downgrade(self);
        let name = account.to_string();
        let mut fg = self.foreground.clone();
        let handle = tokio::spawn(async move {
            if !crate::polling::wait_foreground(&mut fg).await {
                return;
            }
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                res = fg.changed() => {
                    if res.is_err() || !*fg.borrow() {
                        if let Some(mail) = weak.upgrade() {
                            mail.state().retry_tasks.remove(&name);
                        }
                        return;
                    }
                }
            }
            let Some(mail) = weak.upgrade() else { return };
            let (still_present, needs_connect, already_connecting) = {
                let mut state = mail.state();
                state.retry_tasks.remove(&name);
                let still_present = state.accounts.iter().any(|known| known.name == name);
                let needs_connect = state.mailboxes.get(&name).is_none_or(Vec::is_empty);
                let already_connecting = state.connecting.contains(&name);
                (still_present, needs_connect, already_connecting)
            };
            if !still_present || already_connecting {
                return;
            }
            if needs_connect {
                let none = HashSet::new();
                mail.connect_account(name, &none).await;
            } else {
                mail.refresh_account_now(&name).await;
            }
        })
        .abort_handle();
        let mut state = self.state();
        if state.accounts.iter().any(|known| known.name == account) && !state.retry_tasks.contains_key(account) {
            state.retry_tasks.insert(account.to_string(), handle);
        } else {
            handle.abort();
        }
    }

    /// `account`'s mail loaded: its problem and transient failure state clear.
    fn account_loaded(&self, account: &str) {
        let cleared = {
            let mut state = self.state();
            state.ever_loaded.insert(account.to_string());
            state.transient_failures.remove(account);
            if let Some(handle) = state.retry_tasks.remove(account) {
                handle.abort();
            }
            let mut cleared = state.account_problems.remove(account).is_some();
            if state.problem.as_ref().is_some_and(|(owner, _)| owner == account) {
                state.problem = None;
                cleared = true;
            }
            cleared
        };
        if cleared {
            self.events.emit_soon("problems");
        }
    }

    /// `account` received fresh credentials (local re-sign-in or device sync): clear its stale
    /// connection/auth problem immediately, wake Gmail IDLE watchers, and refresh its mail now.
    pub fn account_reauthenticated(self: &Arc<Self>, account: &str) {
        let (cleared, needs_connect, already_connecting) = {
            let mut state = self.state();
            if !state.accounts.iter().any(|known| known.name == account) {
                return;
            }
            state.transient_failures.remove(account);
            if let Some(handle) = state.retry_tasks.remove(account) {
                handle.abort();
            }
            let mut cleared = state.account_problems.remove(account).is_some();
            if state.problem.as_ref().is_some_and(|(owner, _)| owner == account) {
                state.problem = None;
                cleared = true;
            }

            let needs_connect = state.mailboxes.get(account).is_none_or(Vec::is_empty);
            let already_connecting = state.connecting.contains(account);
            (cleared, needs_connect, already_connecting)
        };
        if cleared {
            self.events.emit_soon("problems");
        }
        if let Some(backend) = self.backend(account) {
            backend.clear_imap_cooldown();
        }
        self.idle_reconnect.send_modify(|generation| *generation = generation.wrapping_add(1));
        if already_connecting {
            return;
        }
        let mail = self.clone();
        let name = account.to_string();
        tokio::spawn(async move {
            if needs_connect {
                let none = HashSet::new();
                mail.connect_account(name, &none).await;
            } else {
                mail.refresh_account_now(&name).await;
            }
        });
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AccountProblem {
    message: String,
    needs_reauth: bool,
}


fn remember(state: &mut State, conversation: &Conversation, primary: &HashSet<MailboxKey>) {
    let known = Known { conversation: conversation.clone(), primary: primary.clone() };
    if state.known.insert(conversation.id.clone(), known).is_none() {
        state.known_order.push_back(conversation.id.clone());
    }
    while state.known_order.len() > KNOWN_LIMIT {
        if let Some(oldest) = state.known_order.pop_front() {
            state.known.remove(&oldest);
        }
    }
}
/// Whom the user's latest message went to when `from_me` is true: its non-own recipients in
/// order (deduplicated), or the last other sender in the thread if it only names the user.
fn conversation_peers(conversation: &Conversation, own: &HashSet<String>) -> Vec<Address> {
    let latest = conversation.latest();
    if !latest.is_from_user(own) {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let recipients: Vec<Address> = latest
        .envelope
        .to
        .iter()
        .filter(|address| !own.contains(&address.normalized_email()) && seen.insert(address.normalized_email()))
        .cloned()
        .collect();
    if !recipients.is_empty() {
        return recipients;
    }
    conversation
        .messages
        .iter()
        .rev()
        .flat_map(|message| message.envelope.from.iter())
        .find(|address| !own.contains(&address.normalized_email()))
        .cloned()
        .into_iter()
        .collect()
}


/// Whether held mail, `envelope`, matches a search for `query` (MS-352): each of its words is in
/// the subject or a sender's or recipient's name or address, ignoring case; with an `OR` between
/// words, any one of them. `from:`, `to:`, `cc:` and `subject:` read as their value; any other
/// operator (`is:unread`, `has:attachment`) asks what headers don't hold, so nothing matches and
/// the provider's answer is the first.
fn held_match(envelope: &Envelope, query: &str) -> bool {
    let mut words: Vec<String> = Vec::new();
    let mut any = false;
    for word in query.split_whitespace() {
        match word {
            "OR" => any = true,
            "AND" => {}
            _ => {
                let word = word.trim_matches(|c| matches!(c, '"' | '(' | ')' | '{' | '}'));
                let word = match word.split_once(':') {
                    Some(("from" | "to" | "cc" | "subject", value)) => value,
                    Some(_) => return false,
                    None => word,
                };
                if !word.is_empty() {
                    words.push(word.to_lowercase());
                }
            }
        }
    }
    let people = envelope.from.iter().chain(&envelope.to);
    let fields: Vec<String> = std::iter::once(envelope.subject.as_str())
        .chain(people.flat_map(|person| person.name.as_deref().into_iter().chain([person.email.as_str()])))
        .map(str::to_lowercase)
        .collect();
    let found = |word: &String| fields.iter().any(|field| field.contains(word.as_str()));
    !words.is_empty() && if any { words.iter().any(found) } else { words.iter().all(found) }
}

/// Sidebar order: by role, then name.
fn sorted(mut list: Vec<Mailbox>) -> Vec<Mailbox> {
    list.sort_by(|a, b| {
        (a.role.sort_order(), a.display_name().to_lowercase()).cmp(&(b.role.sort_order(), b.display_name().to_lowercase()))
    });
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_reads_cursors() {
        let cursor = Cursor { date: date_from_unix(1_700_000_000.1234), id: "a@b.c|<m@x>".into() };
        assert_eq!(cursor.text(), "1700000000123|a@b.c|<m@x>");
        let parsed = Cursor::parse(&cursor.text()).unwrap();
        assert_eq!(parsed.id, "a@b.c|<m@x>");
        assert!((unix_seconds(parsed.date) - 1_700_000_000.123).abs() < 1e-6);
        assert!(Cursor::parse("nope").is_none());
    }

    #[test]
    fn matches_held_mail_by_subject_and_people() {
        let envelope = Envelope {
            id: "m1".into(),
            thread: None,
            message_id: None,
            in_reply_to: Vec::new(),
            flags: Default::default(),
            subject: "Lunch on Friday".into(),
            from: vec![Address::new(Some("Ann Lee".into()), "ann@x.com")],
            to: vec![Address::new(None, "me@y.com")],
            date: None,
            size: 0,
            has_attachment: None,
            tags: Default::default(),
            provider_category: None,
            important: false,
        };
        assert!(held_match(&envelope, "lunch"));
        assert!(held_match(&envelope, "Friday ann"));
        assert!(held_match(&envelope, "from:ann@x.com"));
        assert!(held_match(&envelope, "dinner OR \"lunch\""));
        assert!(!held_match(&envelope, "lunch dinner"));
        assert!(!held_match(&envelope, "lunch is:unread"));
        assert!(!held_match(&envelope, "  "));
    }

    #[test]
    fn conversation_peers_picks_recipients_or_group_before_prior_sender() {
        let msg = |id: &str, role: MailboxRole, from: Vec<Address>, to: Vec<Address>| MailMessage {
            key: Arc::new(MailboxKey::new("me@x.com", if role == MailboxRole::Sent { "SENT" } else { "INBOX" })),
            envelope: Arc::new(Envelope {
                id: id.into(),
                thread: None,
                message_id: None,
                in_reply_to: Vec::new(),
                flags: Default::default(),
                subject: "Subj".into(),
                from,
                to,
                date: None,
                size: 0,
                has_attachment: None,
                tags: Default::default(),
                provider_category: None,
                important: false,
            }),
            role,
        };
        let me = Address::new(Some("Me".into()), "me@x.com");
        let alice = Address::new(Some("Alice".into()), "alice@x.com");
        let bob = Address::new(Some("Bob".into()), "bob@x.com");
        let group = Address::new(Some("Design Team".into()), "design@x.com");
        let own: HashSet<String> = ["me@x.com".to_string()].into_iter().collect();

        // Sent to multiple people: lists every recipient, deduplicated and without me.
        let multi = Conversation::thread(vec![msg(
            "m1",
            MailboxRole::Sent,
            vec![me.clone()],
            vec![me.clone(), alice.clone(), bob.clone(), Address::new(None, "ALICE@x.com")],
        )]);
        assert_eq!(conversation_peers(&multi, &own), vec![alice.clone(), bob.clone()]);

        // Reply in a group-addressed thread: shows the group rather than the earlier sender.
        let grouped = Conversation::thread(vec![
            msg("m1", MailboxRole::Inbox, vec![alice.clone()], vec![group.clone(), me.clone()]),
            msg("m2", MailboxRole::Sent, vec![me.clone()], vec![group.clone(), me.clone()]),
        ]);
        assert_eq!(conversation_peers(&grouped, &own), vec![group.clone()]);

        // Sent with only self in To: falls back to the last other sender.
        let fallback = Conversation::thread(vec![
            msg("m1", MailboxRole::Inbox, vec![bob.clone()], vec![me.clone()]),
            msg("m2", MailboxRole::Sent, vec![me.clone()], vec![me.clone()]),
        ]);
        assert_eq!(conversation_peers(&fallback, &own), vec![bob]);

        // Incoming latest message: peers stays empty.
        let incoming = Conversation::thread(vec![msg("m1", MailboxRole::Inbox, vec![alice], vec![me])]);
        assert!(conversation_peers(&incoming, &own).is_empty());
    }

    #[test]
    fn pass_guard_clears_loading_when_task_panics() {
        use crate::testkit::{FakeServer, Reply, cleanup, server_config};
        let server = FakeServer::start(|_| Reply::status(404, json!({})));
        let config = server_config(&server);
        let engine = crate::Engine::start(config.clone());
        let mail = engine.core.mail.clone();
        mail.state().passes = 1;
        assert!(mail.is_loading());

        let mail_for_task = mail.clone();
        let join = engine.runtime.block_on(async move {
            tokio::spawn(async move {
                let _guard = PassGuard { mail: mail_for_task, completed: false };
                panic!("simulated refresh pass panic");
            })
            .await
        });
        assert!(join.is_err());
        assert!(!mail.is_loading(), "is_loading() must return to false after a panicked pass");
        assert!(mail.state().last_refresh.is_none(), "aborted pass must not advance last_refresh");
        drop(mail);
        drop(engine);
        cleanup(&config);
    }

    #[test]
    fn immediate_and_connecting_guards_clear_state_on_panic() {
        use crate::testkit::{FakeServer, Reply, cleanup, server_config};
        let server = FakeServer::start(|_| Reply::status(404, json!({})));
        let config = server_config(&server);
        let engine = crate::Engine::start(config.clone());
        let mail = engine.core.mail.clone();
        {
            let mut state = mail.state();
            state.connecting.insert("uw@example.edu".into());
            state.immediate_running.insert("uw@example.edu".into());
            state.immediate_queued.insert("uw@example.edu".into());
        }
        let mail_for_task = mail.clone();
        let join = engine.runtime.block_on(async move {
            tokio::spawn(async move {
                let _c = ConnectingGuard { mail: mail_for_task.clone(), account: "uw@example.edu".into(), active: true };
                let _i = ImmediateGuard { mail: mail_for_task, account: "uw@example.edu".into(), active: true };
                panic!("simulated task panic");
            })
            .await
        });
        assert!(join.is_err());
        let state = mail.state();
        assert!(!state.connecting.contains("uw@example.edu"));
        assert!(!state.immediate_running.contains("uw@example.edu"));
        assert!(!state.immediate_queued.contains("uw@example.edu"));
        drop(state);
        drop(mail);
        drop(engine);
        cleanup(&config);
    }

    /// An `IMAP IDLE` wake followed by the push notification of the same change is one full pass
    /// (lists, one history pull, counts) and one settle pass that only lists; a background wake
    /// lists only the inbox (MS-550).
    #[test]
    fn idle_and_push_for_one_change_refresh_once_and_settle_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use crate::testkit::{FakeServer, Reply, cleanup, engine_for, token_reply, wait_until};

        #[derive(Default)]
        struct Asked {
            inbox: AtomicUsize,
            sent: AtomicUsize,
            history: AtomicUsize,
            counts: AtomicUsize,
        }
        let asked = Arc::new(Asked::default());
        let server = {
            let (asked, tokens) = (asked.clone(), AtomicUsize::new(0));
            FakeServer::start(move |request| match request.path.as_str() {
                "/token" => token_reply(&tokens),
                "/gmail/v1/users/me/profile" => Reply::json(json!({ "emailAddress": "me@gmail.com", "historyId": "100" })),
                "/gmail/v1/users/me/settings/sendAs" => Reply::json(json!({ "sendAs": [] })),
                "/gmail/v1/users/me/labels" => Reply::json(json!({ "labels": [
                    { "id": "INBOX", "name": "INBOX", "type": "system" },
                    { "id": "SENT", "name": "SENT", "type": "system" },
                ]})),
                "/gmail/v1/users/me/messages" => {
                    // One inbox message, whose fetch sets the history baseline pulls start from.
                    match request.param("labelIds") {
                        Some("INBOX") => {
                            asked.inbox.fetch_add(1, Ordering::SeqCst);
                            Reply::json(json!({ "messages": [{ "id": "m1" }], "resultSizeEstimate": 1 }))
                        }
                        Some("SENT") => {
                            asked.sent.fetch_add(1, Ordering::SeqCst);
                            Reply::json(json!({ "messages": [], "resultSizeEstimate": 0 }))
                        }
                        _ => Reply::json(json!({ "messages": [], "resultSizeEstimate": 0 })),
                    }
                }
                // Every pull adds inbox mail, so every count that follows one reads Inbox.
                "/gmail/v1/users/me/history" => {
                    asked.history.fetch_add(1, Ordering::SeqCst);
                    Reply::json(json!({
                        "historyId": "101",
                        "history": [{ "messagesAdded": [{ "message": { "labelIds": ["INBOX"] } }] }],
                    }))
                }
                "/batch/gmail/v1" => {
                    let mut answer = String::new();
                    let mut number = 0;
                    for line in request.text().lines() {
                        if let Some(rest) = line.strip_prefix("Content-ID: <m") {
                            number = rest.trim_end_matches('>').parse::<usize>().unwrap();
                        }
                        let Some(target) = line.strip_prefix("GET ") else { continue };
                        let body = if target.contains("/labels/") {
                            asked.counts.fetch_add(1, Ordering::SeqCst);
                            json!({ "messagesTotal": 4, "messagesUnread": 2 })
                        } else {
                            json!({
                                "id": "m1", "threadId": "t1", "labelIds": ["INBOX"],
                                "internalDate": "1790000000000", "sizeEstimate": 100,
                                "payload": { "mimeType": "text/plain", "headers": [
                                    { "name": "From", "value": "Ann <ann@x.com>" },
                                    { "name": "Subject", "value": "Hello" },
                                ]},
                            })
                        };
                        answer.push_str(&format!(
                            "--resp\r\nContent-Type: application/http\r\nContent-ID: <response-m{number}>\r\n\r\nHTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{body}\r\n"
                        ));
                    }
                    answer.push_str("--resp--\r\n");
                    Reply::bytes(200, answer.into_bytes()).header("Content-Type", "multipart/mixed; boundary=resp")
                }
                _ => Reply::status(404, json!({})),
            })
        };
        let (engine, config) = engine_for(&server, &[("me@gmail.com", "google")]);
        let mail = engine.core.mail.clone();
        wait_until("connected and counted", || {
            let state = mail.state();
            state.connected && state.passes == 0 && state.counting.is_empty()
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        let take = || {
            [&asked.inbox, &asked.sent, &asked.history, &asked.counts].map(|counter| counter.swap(0, Ordering::SeqCst))
        };
        take();

        {
            let _runtime = engine.runtime.enter();
            mail.refresh_account_immediately("me@gmail.com");
            mail.refresh_account("me@gmail.com");
        }
        // Past the push's gather and settle (0.5 s + 2 s) and the count after the full pass.
        std::thread::sleep(std::time::Duration::from_millis(3500));
        // [inbox lists, sent lists, history pulls, label counts]
        assert_eq!(take(), [2, 2, 2, 1], "one full pass and one list-only settle pass");

        let accounts = vec!["me@gmail.com".to_string()];
        let waking = mail.clone();
        engine.runtime.block_on(async move { waking.refresh_accounts_now(&accounts).await });
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(take(), [1, 0, 1, 0], "a background wake lists only the inbox");

        drop(mail);
        drop(engine);
        cleanup(&config);
    }

    #[test]
    fn agent_search_times_out_stalled_account_without_blocking_others() {
        use crate::testkit::{FakeServer, Reply, cleanup, engine_for, wait_until};
        let server = FakeServer::start(|req| match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/token") => Reply::json(json!({ "access_token": "at", "expires_in": 3600 })),
            ("GET", "/gmail/v1/users/me/profile") => {
                Reply::json(json!({ "emailAddress": "uw@example.edu", "historyId": "1" }))
            }
            ("GET", "/gmail/v1/users/me/settings/sendAs") => Reply::json(json!({ "sendAs": [] })),
            ("GET", "/gmail/v1/users/me/labels") => {
                Reply::json(json!({ "labels": [{ "id": "INBOX", "name": "INBOX", "type": "system" }] }))
            }
            ("GET", "/gmail/v1/users/me/messages") if req.param("q") == Some("hello") => {
                // Stall far beyond the search timeout.
                Reply::json(json!({ "messages": [] })).after(std::time::Duration::from_secs(5))
            }
            ("GET", "/gmail/v1/users/me/messages") => Reply::json(json!({ "messages": [] })),
            ("GET", "/gmail/v1/users/me/history") => Reply::json(json!({ "historyId": "1" })),
            _ => Reply::status(404, json!({})),
        });
        let (engine, config) = engine_for(&server, &[("uw@example.edu", "google")]);
        wait_until("mailboxes loaded", || engine.core.mail.state().mailboxes.contains_key("uw@example.edu"));

        let mail = engine.core.mail.clone();
        let start = std::time::Instant::now();
        let listing = engine.runtime.block_on(async move {
            mail.agent_search_with_timeout(
                &["uw@example.edu".to_string()],
                "hello",
                25,
                false,
                true,
                std::time::Duration::from_millis(120),
            )
            .await
        });
        let elapsed = start.elapsed();
        assert!(elapsed < std::time::Duration::from_secs(2), "search took {elapsed:?}");
        assert!(
            listing.failures.iter().any(|f| f.contains("uw@example.edu") && f.contains("timed out")),
            "expected timeout failure, got {:?}",
            listing.failures
        );
        drop(engine);
        cleanup(&config);
    }
}
