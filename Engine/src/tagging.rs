//! AI tags of the inbox conversations, as the Swift engine's `TagStore` keeps them
//! (`Sources/MailstreamKit/Store/TagStore.swift`, `Model/Tags.swift`, the `mail.tag` and
//! `mail.retag` commands of `Control/ControlService.swift`): the user's `omp` CLI, or Apple
//! Intelligence as `aiTagging.backend` says (`omp.rs`), tags the default list's untagged
//! conversations, newest first, one pass at a time, a second after the list last changed, in
//! batches of `aiTagging.batchSize` up to `aiTagging.passLimit` per pass, waiting
//! `aiTagging.backoffSeconds` after a failure, which `status` reports and the `problems` event
//! announces. It runs as the `aiTagging.*` settings say, following settings.json as it changes.
//!
//! Every Mailstream process keeps its own copy of the tags in memory, writes only what it
//! changed to mail.db's `tags` table and reads them all again when any process says it wrote
//! (`ProcessSignal::TAGS`), so a tag set in one engine shows in the others, Swift or Rust.
//!
//! For every account but those `aiTagging.localOnlyAccounts` lists (MS-341), each pass first
//! syncs the tags, topic labels included, with the server as Gmail labels or Outlook categories
//! (`tagsync`): a conversation the server already tags takes that tag and is not sent to the
//! model, and tags made here go there.
//!
//! How the provider itself sorted the mail (Gmail's inbox categories and Important, Outlook's
//! Focused Inbox; MS-336) goes to the model as a hint, and lists show a conversation the tagger
//! has not answered under the category that sorting suggests (`provisional`) until it does.
//!
//! A tag whose category or topic labels the user set by hand (`manual`, MS-342) stays theirs
//! when a new message changes the conversation's key: the new message keeps their category and
//! topics (`carry`), and only whether it waits on the user is judged again, by the tagger or by
//! another device's tag on the server; until then lists show the user's tag, not waiting.
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::answers::{BatchFailure, TagResult, Tagged};
use crate::cache::{LoadedTags, MailCache, TagChangeBatch};
use crate::commands::Arguments;
use crate::content::Contents;
use crate::model::{Conversation, Date, MailMessage, MailboxRole, ProviderCategory, now};
use crate::omp::{self, Backend, Item, Options, Tagger, Tools};
use crate::peer_sync::Stamped;
use crate::settings::{Setting, Settings};
use crate::signal::ProcessSignal;
use crate::tagsync::{self, PendingPush, Push, RemoteBaseline, RemoteReconcile, ServerTag, Step};
use crate::{EngineError, Events};

/// Smart Inbox bucket assigned by the AI tagger.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, uniffi::Enum)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    /// Written by a person to the user; stays in the main list.
    People,
    /// Automated: receipts, alerts, security notices, shipping, service mail.
    Notification,
    /// Marketing, promotions, digests, mailing-list newsletters.
    Newsletter,
    /// Calendar invitations, event RSVPs and their responses.
    Invitation,
}

impl Category {
    pub const ALL: [Category; 4] = [Self::People, Self::Notification, Self::Newsletter, Self::Invitation];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::People => "people",
            Self::Notification => "notification",
            Self::Newsletter => "newsletter",
            Self::Invitation => "invitation",
        }
    }

    /// The category whose raw value is exactly `name`.
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|category| category.as_str() == name)
    }
}

/// The tagger's verdict on a conversation, as mail.db keeps it (the Swift engine's
/// `ConversationTag`, dates as seconds since 2001).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConversationTag {
    pub category: Category,
    /// The latest incoming message needs the user's reply or action and is not from the user.
    /// Newsletters never do.
    #[serde(rename = "toRespond")]
    pub to_respond: bool,
    /// At most two short topic labels, e.g. "Finance", "Travel".
    pub labels: Vec<String>,
    /// When the ask lapses: the day after its deadline or event, or after a routine ask goes
    /// stale. None keeps it waiting until resolved or answered.
    #[serde(rename = "waitingUntil", default, skip_serializing_if = "Option::is_none")]
    pub waiting_until: Option<Date>,
    /// The server has this tag as it is here (`tagsync`); false for a tag made or corrected
    /// here and not yet on the server, and for every tag of an account that doesn't sync.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub synced: bool,
    /// The user set its category or topic labels by hand (`edit`): a new message in the
    /// conversation keeps them (`carry`). Kept on this device only; the server has no such tag.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub manual: bool,
}

impl ConversationTag {
    /// `to_respond`, unless the ask has lapsed by `now`.
    pub fn is_waiting(&self, now: Date) -> bool {
        self.to_respond && self.waiting_until.is_none_or(|until| now < until)
    }
}

/// The cross-device state of a conversation's tag synced over iroh (`v1/tag/*`, MS-503):
/// everything in [`ConversationTag`] except the purely local provider-sync flag `synced`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncedTag {
    pub category: Category,
    pub to_respond: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_until: Option<Date>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub manual: bool,
}

impl SyncedTag {
    pub fn from_tag(tag: &ConversationTag) -> Self {
        Self {
            category: tag.category,
            to_respond: tag.to_respond,
            labels: tag.labels.clone(),
            waiting_until: tag.waiting_until,
            manual: tag.manual,
        }
    }

    pub fn into_tag(self, synced: bool) -> ConversationTag {
        ConversationTag {
            category: self.category,
            to_respond: self.to_respond,
            labels: self.labels,
            waiting_until: self.waiting_until,
            synced,
            manual: self.manual,
        }
    }
}

/// Why tag edits and retagging are refused while tagging is off.
pub const OFF_MESSAGE: &str = "AI tagging is off (aiTagging.enabled).";
/// Why retagging is refused on a device not selected to run AI tagging.
pub const NOT_TAGGER_MESSAGE: &str =
    "This device is not selected for AI tagging (aiTagging.devicesMode / aiTagging.devices); run Re-tag on a selected tagging device.";

/// Settings whose change deserves another try at once: a fixed omp or model, another backend.
const RETRY_SETTINGS: [Setting; 5] = [
    Setting::AiTaggingBackend,
    Setting::AiTaggingModel,
    Setting::AiTaggingOmpPath,
    Setting::AiTaggingPassLimit,
    Setting::AiTaggingBackoffSeconds,
];

/// A list change waits this long for the next before tagging.
const DEBOUNCE: Duration = Duration::from_secs(1);
/// After a push, the server's tags of that conversation are not taken back for this long: a
/// listing fetched before the push may still land and show them as they were.
const PUSH_GRACE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 60 });
/// A push the server refused is tried again after this long, or once the tag changes.
const PUSH_RETRY: Duration = Duration::from_secs(600);

/// What a pass may tag: the default list's conversations with a message in a listed inbox,
/// newest first, and the user's lowercased addresses.
#[derive(Default)]
pub struct Candidates {
    pub conversations: Vec<Conversation>,
    pub own: HashSet<String>,
}

type Source = Box<dyn Fn() -> Candidates + Send + Sync>;
/// Puts tags on the server (`Mail::push_tags`); answers the keys that landed.
type Pusher = Box<dyn Fn(Vec<Push>) -> BoxFuture<'static, HashSet<String>> + Send + Sync>;

#[derive(Default)]
struct State {
    /// Keyed by `key`, so a new message in a conversation re-tags it; read through `tag_for`.
    tags: HashMap<String, ConversationTag>,
    /// Short user-facing progress or failure text; None when idle.
    status: Option<String>,
    /// `status` is the last run's failure.
    failed: bool,
    enabled: bool,
    /// `enabled` and this device is allowed by `aiTagging.devicesMode` / `aiTagging.devices`.
    active_here: bool,
    /// The `RETRY_SETTINGS` values last seen.
    retry_values: Vec<Value>,
    /// Keys the model was asked about but skipped; automatic passes leave them alone.
    attempted: HashSet<String>,
    /// Counts this process's changes, so a reload that raced one drops its older copy.
    edits: u64,
    backoff_until: Option<Instant>,
    debounce: Option<tokio::task::JoinHandle<()>>,
    /// The pass in flight, and whether another was requested since it started (`CoalescedTask`).
    pass: Option<tokio::task::JoinHandle<()>>,
    pending: bool,
    /// What passes offer, as of the last `schedule` (`TagStore.candidates`); threading the list
    /// is not redone for each pass, so a retag costs no more than in the Swift engine.
    candidates: Arc<Candidates>,
    /// `candidates` reflects the list's last change; false until first read, and after a
    /// change while tagging was off.
    fresh: bool,
    /// The `aiTagging.localOnlyAccounts` value last seen.
    sync_value: Value,
    /// Keys pushed lately (`PUSH_GRACE`).
    pushed: HashMap<String, Instant>,
    /// Pushes the server refused: the tag, and when (`PUSH_RETRY`).
    refused: HashMap<String, (ConversationTag, Instant)>,
    /// `retag_all` cleared the tags and the tagger has not caught up: the server's tags are
    /// not taken meanwhile, so the new ones replace them.
    retagging: bool,
    /// Per-key Unix ms timestamp of the last local or synced change to `tags` (`tag_meta` table).
    /// Keys loaded from a pre-MS-503 `mail.db` without `tag_meta` are absent (0).
    tag_updated_at: HashMap<String, u64>,
    /// Latest `mail.retag` clear epoch (Unix ms); 0 if never retagged.
    tag_epoch: u64,
    /// Keys changed locally since the last `DeviceSync` reconcile.
    dirty_tags: HashSet<String>,
    /// `tag_epoch` advanced locally since the last `DeviceSync` reconcile.
    dirty_epoch: bool,
    /// Full diff against `tag_bridged` is needed (startup, reload from another process, or race).
    full_sync_needed: bool,
    /// Persisted targets of manual/CLI edits and undos (`tag_pending_pushes`, MS-515) so provider
    /// `tagsync` uploads non-Inbox edits even after an app restart or failed push.
    pending_pushes: HashMap<String, PendingPush>,
    /// Persisted pre-edit server tag baselines for tags adopted via iroh (`tag_remote_baselines`,
    /// MS-516), preventing stale server tags from overwriting delayed remote pushes past
    /// `PUSH_GRACE` or across restarts while still adopting genuine external server edits.
    remote_baselines: HashMap<String, RemoteBaseline>,
    /// Grace deadline after adopting a remote `tag_epoch` via iroh, preventing `tagsync` from
    /// resurrecting stale pre-retag provider labels before the retagging device updates the server.
    remote_retag_until: Option<Instant>,
}

impl State {
    fn next_edit_at(&self, key: &str) -> u64 {
        let prev = self.tag_updated_at.get(key).copied().unwrap_or(0);
        now_ms().max(self.tag_epoch + 1).max(prev + 1)
    }

    fn next_epoch(&self) -> u64 {
        let max_tag = self.tag_updated_at.values().copied().max().unwrap_or(0);
        now_ms().max(self.tag_epoch + 1).max(max_tag + 1)
    }

    fn in_remote_retag_grace(&self) -> bool {
        self.remote_retag_until.is_some_and(|until| Instant::now() < until)
    }
}

/// Lightweight probe of whether `Tagging` has unsynced local changes.
pub(crate) struct TagSyncProbe {
    pub full_sync_needed: bool,
    pub dirty_epoch: bool,
    pub has_dirty_tags: bool,
}

/// Incremental local tag changes for the fast sync path.
pub(crate) struct DirtyTagSnapshot {
    pub dirty_epoch: bool,
    pub tag_epoch: u64,
    pub keys: Vec<(String, Option<SyncedTag>, u64)>,
}

/// Full local tag state for a full sync reconcile.
pub(crate) struct LocalTagSnapshot {
    pub tags: HashMap<String, SyncedTag>,
    pub updated_at: HashMap<String, u64>,
    pub tag_epoch: u64,
}

pub struct Tagging {
    cache: Arc<MailCache>,
    contents: Arc<Contents>,
    settings: Arc<Settings>,
    events: Arc<Events>,
    tools: Arc<Tools>,
    tagger: Tagger,
    runtime: tokio::runtime::Handle,
    state: Mutex<State>,
    /// The conversations to offer, set once mail starts.
    source: OnceLock<Source>,
    pusher: OnceLock<Pusher>,
    /// Held by the pass running. A pass aborted between awaits finishes that stretch before it
    /// stops; the next one waits for it, so passes never overlap (`CoalescedTask`).
    running: tokio::sync::Mutex<()>,
    /// Ensures `mail.db` tags/meta/epoch are loaded once before either `Mail::start` or
    /// `DeviceSync::reconcile` inspects them.
    restored: tokio::sync::OnceCell<()>,
    /// Notifies `DeviceSync` when local tags or `tag_epoch` change (MS-503).
    on_sync: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl Tagging {
    /// Call on the engine's runtime. Follows the `aiTagging.*` settings from now on. omp runs in
    /// `tool_environment`, else the login shell's (`Config::tool_environment`); `apple_tagger`
    /// is the Apple Intelligence helper (`Config::apple_tagger`).
    pub fn new(
        cache: Arc<MailCache>,
        contents: Arc<Contents>,
        settings: Arc<Settings>,
        events: Arc<Events>,
        tool_environment: Option<HashMap<String, String>>,
        apple_tagger: std::path::PathBuf,
    ) -> Arc<Self> {
        let tools = Arc::new(tool_environment.map_or_else(Tools::new, Tools::fixed));
        let tagger = Tagger::new(tools.clone(), cache.root.clone(), apple_tagger);
        let enabled = settings.value(Setting::AiTaggingEnabled) == Value::Bool(true);
        let state = State {
            enabled,
            active_here: enabled && allows_this_device(&settings),
            retry_values: RETRY_SETTINGS.iter().map(|setting| settings.value(*setting)).collect(),
            sync_value: settings.value(Setting::AiTaggingLocalOnlyAccounts),
            ..State::default()
        };
        let tagging = Arc::new(Self {
            cache,
            contents,
            settings,
            events: events.clone(),
            tools,
            tagger,
            runtime: tokio::runtime::Handle::current(),
            state: Mutex::new(state),
            source: OnceLock::new(),
            pusher: OnceLock::new(),
            running: tokio::sync::Mutex::new(()),
            restored: tokio::sync::OnceCell::new(),
            on_sync: OnceLock::new(),
        });
        let weak: Weak<Self> = Arc::downgrade(&tagging);
        events.listen(move |event| {
            if (event == "settings" || event == "deviceSync")
                && let Some(tagging) = weak.upgrade()
            {
                tagging.settings_changed();
            }
        });
        tagging
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("tagging lock")
    }

    /// Registers a callback invoked whenever local tags or the retag epoch change (`DeviceSync`).
    pub(crate) fn on_sync_change(&self, notify: impl Fn() + Send + Sync + 'static) {
        let _ = self.on_sync.set(Box::new(notify));
    }

    fn notify_sync(&self) {
        if let Some(notify) = self.on_sync.get() {
            notify();
        }
    }

    /// Starts offering `source`'s conversations, putting the sync accounts' tags on the server
    /// through `pusher`, and reading the tags other processes write.
    pub fn start(
        self: &Arc<Self>,
        source: impl Fn() -> Candidates + Send + Sync + 'static,
        pusher: impl Fn(Vec<Push>) -> BoxFuture<'static, HashSet<String>> + Send + Sync + 'static,
    ) {
        if self.source.set(Box::new(source)).is_err() {
            return;
        }
        let _ = self.pusher.set(Box::new(pusher));
        if self.state().active_here {
            self.tools.start();
        }
        let weak = Arc::downgrade(self);
        self.runtime.spawn(async move {
            let Some(mut posts) = ProcessSignal::TAGS.posts() else { return };
            while posts.next().await {
                let Some(tagging) = weak.upgrade() else { return };
                tagging.reload().await;
            }
        });
    }

    /// Adds the tags, edit timestamps, retag epoch and pending pushes saved in mail.db, keeping
    /// any already made. Idempotent so both `Mail::start` and `DeviceSync` can await it safely
    /// without racing.
    pub async fn restore(&self) {
        self.restored
            .get_or_init(|| async {
                let LoadedTags { tags: saved, meta, epoch, pending_pushes, remote_baselines } =
                    self.cache.load_tags_full().await;
                let had_tags = !saved.is_empty();
                {
                    let mut state = self.state();
                    if epoch > state.tag_epoch {
                        state.tag_epoch = epoch;
                    }
                    for (key, tag) in saved {
                        if state.tags.contains_key(&key) {
                            continue;
                        }
                        let at = meta.get(&key).copied().unwrap_or(0);
                        if state.tag_epoch > 0 && at <= state.tag_epoch {
                            continue;
                        }
                        state.tags.insert(key.clone(), tag);
                        if at > 0 {
                            state.tag_updated_at.insert(key, at);
                        }
                    }
                    let mut stale_pending = Vec::new();
                    for (key, target) in pending_pushes {
                        if state.pending_pushes.contains_key(&key) {
                            continue;
                        }
                        if state.tags.get(&key).is_some_and(|tag| !tag.synced) {
                            state.pending_pushes.insert(key, target);
                        } else {
                            stale_pending.push(key);
                        }
                    }
                    let mut stale_baselines = Vec::new();
                    for (key, baseline) in remote_baselines {
                        if state.remote_baselines.contains_key(&key) {
                            continue;
                        }
                        if state.tags.get(&key).is_some_and(|tag| tag.synced) {
                            state.remote_baselines.insert(key, baseline);
                        } else {
                            stale_baselines.push(key);
                        }
                    }
                    if !stale_pending.is_empty() || !stale_baselines.is_empty() {
                        state.edits += 1;
                        self.cache.apply_tag_batch(TagChangeBatch {
                            pending_remove: stale_pending,
                            baseline_remove: stale_baselines,
                            ..Default::default()
                        });
                    }
                    state.full_sync_needed = true;
                }
                if had_tags {
                    self.events.emit_soon("tags");
                }
                self.notify_sync();
            })
            .await;
    }

    /// Reads the tags again from mail.db, where every process saves its changes as it makes them.
    async fn reload(&self) {
        self.cache.flush().await;
        let edits = self.state().edits;
        let LoadedTags { tags: saved, meta, epoch, pending_pushes, remote_baselines } =
            self.cache.load_tags_full().await;
        let mut state = self.state();
        // A change made meanwhile is still on its way to disk; its save signals another reload.
        if edits != state.edits
            || (saved == state.tags
                && meta == state.tag_updated_at
                && epoch == state.tag_epoch
                && pending_pushes == state.pending_pushes
                && remote_baselines == state.remote_baselines)
        {
            return;
        }
        state.tags = saved;
        state.tag_updated_at = meta;
        state.tag_epoch = epoch;
        state.pending_pushes = pending_pushes;
        state.remote_baselines = remote_baselines;
        state.full_sync_needed = true;
        drop(state);
        self.events.emit_soon("tags");
        self.notify_sync();
    }

    /// Drops persisted pending pushes belonging to accounts that were signed out.
    pub(crate) fn forget_pending_pushes(&self, accounts: &HashSet<String>) {
        let mut state = self.state();
        let removed: Vec<String> = state
            .pending_pushes
            .iter()
            .filter(|(_, target)| accounts.iter().any(|account| account.eq_ignore_ascii_case(&target.account)))
            .map(|(key, _)| key.clone())
            .collect();
        if removed.is_empty() {
            return;
        }
        for key in &removed {
            state.pending_pushes.remove(key);
        }
        state.edits += 1;
        self.cache.apply_tag_batch(TagChangeBatch { pending_remove: removed, ..Default::default() });
    }

    /// Writes `synced = true` flag updates and deletes landed `tag_pending_pushes` /
    /// `tag_remote_baselines` rows atomically without altering `tag_meta` or waking `DeviceSync`.
    fn save_synced(
        &self,
        state: &mut State,
        changed: HashMap<String, ConversationTag>,
        drop_pending: Vec<String>,
        drop_baselines: Vec<String>,
    ) {
        let upsert = changed.into_iter().map(|(key, tag)| (key, (tag, None))).collect();
        state.edits += 1;
        self.cache.apply_tag_batch(TagChangeBatch {
            upsert,
            pending_remove: drop_pending,
            baseline_remove: drop_baselines,
            ..Default::default()
        });
    }

    // MARK: - DeviceSync bridge helpers (MS-503)

    pub(crate) async fn load_tag_bridged(&self) -> (Option<String>, u64, BTreeMap<String, Stamped<Option<SyncedTag>>>) {
        self.cache.load_tag_bridged().await
    }

    pub(crate) fn save_tag_bridged_delta(
        &self,
        namespace: String,
        epoch: u64,
        clear_existing: bool,
        upsert: Vec<(String, u64, Option<SyncedTag>)>,
        remove: Vec<String>,
    ) {
        self.cache.save_tag_bridged_delta(namespace, epoch, clear_existing, upsert, remove);
    }

    pub(crate) async fn flush_cache(&self) {
        self.cache.flush().await;
    }

    pub(crate) fn sync_probe(&self) -> TagSyncProbe {
        let state = self.state();
        TagSyncProbe {
            full_sync_needed: state.full_sync_needed,
            dirty_epoch: state.dirty_epoch,
            has_dirty_tags: !state.dirty_tags.is_empty(),
        }
    }

    pub(crate) fn sync_take_dirty(&self) -> DirtyTagSnapshot {
        let state = self.state();
        let keys = state
            .dirty_tags
            .iter()
            .map(|key| {
                let tag = state.tags.get(key).map(SyncedTag::from_tag);
                let at = state.tag_updated_at.get(key).copied().unwrap_or(0);
                (key.clone(), tag, at)
            })
            .collect();
        DirtyTagSnapshot { dirty_epoch: state.dirty_epoch, tag_epoch: state.tag_epoch, keys }
    }

    pub(crate) fn sync_snapshot_local(&self) -> LocalTagSnapshot {
        let state = self.state();
        let tags = state.tags.iter().map(|(k, v)| (k.clone(), SyncedTag::from_tag(v))).collect();
        LocalTagSnapshot {
            tags,
            updated_at: state.tag_updated_at.clone(),
            tag_epoch: state.tag_epoch,
        }
    }

    /// Marks incrementally pushed keys/epoch clean when no concurrent local edit superseded them.
    pub(crate) fn sync_mark_pushed(
        &self,
        observed_epoch: u64,
        published_epoch: Option<u64>,
        pushed: &[(String, Option<SyncedTag>, u64, u64)],
    ) -> bool {
        let mut state = self.state();
        let mut raced = false;
        let mut db_upsert = HashMap::new();
        let mut db_epoch = None;
        if let Some(epoch) = published_epoch {
            if state.tag_epoch == observed_epoch {
                if epoch > state.tag_epoch {
                    state.tag_epoch = epoch;
                    db_epoch = Some(epoch);
                }
                state.dirty_epoch = false;
            } else {
                raced = true;
            }
        }
        for (key, expected_tag, observed_at, published_at) in pushed {
            let current_tag = state.tags.get(key).map(SyncedTag::from_tag);
            let current_at = state.tag_updated_at.get(key).copied().unwrap_or(0);
            if current_tag == *expected_tag && current_at == *observed_at {
                state.dirty_tags.remove(key);
                if expected_tag.is_some() && *published_at > current_at {
                    state.tag_updated_at.insert(key.clone(), *published_at);
                    if let Some(tag) = state.tags.get(key).cloned() {
                        db_upsert.insert(key.clone(), (tag, Some(*published_at)));
                    }
                }
            } else {
                raced = true;
            }
        }
        let wrote_db = !db_upsert.is_empty() || db_epoch.is_some();
        if wrote_db {
            state.edits += 1;
            self.cache.apply_tag_changes(false, db_upsert, Vec::new(), db_epoch);
        }
        drop(state);
        if raced {
            self.notify_sync();
        }
        wrote_db
    }

    /// Applies remote tag sync outcomes atomically while preserving any concurrent local edits.
    /// Returns `true` if `mail.db` was written.
    pub(crate) fn sync_apply_remote(
        &self,
        adopt_epoch: Option<u64>,
        upsert: HashMap<String, (SyncedTag, u64)>,
        timestamp_only: HashMap<String, u64>,
        remove: Vec<String>,
        observed_tags: &HashMap<String, SyncedTag>,
        observed_updated: &HashMap<String, u64>,
        observed_epoch: u64,
    ) -> bool {
        let mut state = self.state();
        let mut db_upsert: HashMap<String, (ConversationTag, Option<u64>)> = HashMap::new();
        let mut db_remove: Vec<String> = Vec::new();
        let mut db_pending_remove: Vec<String> = Vec::new();
        let mut db_baseline_upsert: HashMap<String, RemoteBaseline> = HashMap::new();
        let mut db_baseline_remove: Vec<String> = Vec::new();
        let mut db_epoch: Option<u64> = None;
        let mut visible_changed = false;
        let mut raced = false;

        if let Some(epoch) = adopt_epoch {
            if state.tag_epoch == observed_epoch && epoch > state.tag_epoch {
                state.tag_epoch = epoch;
                state.remote_retag_until = Some(Instant::now() + PUSH_GRACE);
                db_epoch = Some(epoch);
                visible_changed = true;
            } else if state.tag_epoch > epoch {
                raced = true;
            }
        }

        for key in remove {
            let observed_at = observed_updated.get(&key).copied().unwrap_or(0);
            let current_at = state.tag_updated_at.get(&key).copied().unwrap_or(0);
            let current_tag = state.tags.get(&key).map(SyncedTag::from_tag);
            if current_at != observed_at || current_tag != observed_tags.get(&key).cloned() {
                raced = true;
                continue;
            }
            if state.tags.remove(&key).is_some() {
                visible_changed = true;
            }
            state.tag_updated_at.remove(&key);
            state.dirty_tags.remove(&key);
            state.pending_pushes.remove(&key);
            state.remote_baselines.remove(&key);
            state.attempted.remove(&key);
            db_remove.push(key);
        }

        let now_inst = Instant::now();
        let at = now();
        let candidates = state.candidates.clone();
        let candidate_tags: HashMap<String, &BTreeSet<String>> = if upsert.is_empty() {
            HashMap::new()
        } else {
            candidates
                .conversations
                .iter()
                .map(|conv| (key(conv), &conv.latest().envelope.tags))
                .collect()
        };
        for (key, (synced_tag, remote_at)) in upsert {
            let observed_at = observed_updated.get(&key).copied().unwrap_or(0);
            let current_at = state.tag_updated_at.get(&key).copied().unwrap_or(0);
            if current_at != observed_at && current_at > remote_at {
                raced = true;
                continue;
            }
            if state.tag_epoch > remote_at {
                raced = true;
                continue;
            }
            let tag = synced_tag.into_tag(true);
            let prev_tag = state.tags.get(&key).cloned();
            let changed_value = prev_tag.as_ref().map(SyncedTag::from_tag) != Some(SyncedTag::from_tag(&tag));
            let envelope_server = candidate_tags.get(&key).map(|tags| tagsync::server_tag(tags));
            let prev_pending = state.pending_pushes.remove(&key);
            if prev_pending.is_some() {
                db_pending_remove.push(key.clone());
            }
            if envelope_server.as_ref().is_some_and(|server| server.matches_local(&tag, at)) {
                if state.remote_baselines.remove(&key).is_some() {
                    db_baseline_remove.push(key.clone());
                }
            } else {
                let mut baseline = state.remote_baselines.get(&key).cloned().unwrap_or_default();
                if let Some(server) = envelope_server {
                    baseline.observed_server = true;
                    baseline.add_stale(server);
                }
                if let Some(prev) = prev_tag {
                    if prev.synced {
                        baseline.observed_server = true;
                        baseline.add_stale(ServerTag::from_local(&prev, at));
                        if prev.to_respond && prev.category != Category::Newsletter && !prev.is_waiting(at) {
                            baseline.add_stale(ServerTag {
                                categories: vec![prev.category],
                                waiting: true,
                                topics: prev.labels.clone(),
                            });
                        }
                    } else {
                        baseline.add_stale(ServerTag::from_local(&prev, at));
                        if let Some(pending) = prev_pending
                            && let Some(latest) = pending.messages.last()
                        {
                            baseline.add_stale(tagsync::server_tag(&latest.tags));
                        }
                    }
                }
                baseline.retain_not_matching(&tag, at);
                state.remote_baselines.insert(key.clone(), baseline.clone());
                db_baseline_upsert.insert(key.clone(), baseline);
            }
            state.tags.insert(key.clone(), tag.clone());
            state.tag_updated_at.insert(key.clone(), remote_at);
            state.pushed.insert(key.clone(), now_inst);
            state.attempted.insert(key.clone());
            state.dirty_tags.remove(&key);
            db_upsert.insert(key, (tag, Some(remote_at)));
            if changed_value {
                visible_changed = true;
            }
        }

        for (key, remote_at) in timestamp_only {
            let observed_at = observed_updated.get(&key).copied().unwrap_or(0);
            let current_at = state.tag_updated_at.get(&key).copied().unwrap_or(0);
            if current_at != observed_at {
                raced = true;
                continue;
            }
            if state.tag_epoch > remote_at {
                raced = true;
                continue;
            }
            if let Some(existing) = state.tags.get(&key).cloned() {
                if current_at != remote_at {
                    state.tag_updated_at.insert(key.clone(), remote_at);
                    db_upsert.insert(key.clone(), (existing, Some(remote_at)));
                }
                state.dirty_tags.remove(&key);
            }
        }

        let mut remaining_dirty = HashSet::new();
        for key in std::mem::take(&mut state.dirty_tags) {
            let observed_present = observed_tags.contains_key(&key);
            let observed_at = observed_updated.get(&key).copied().unwrap_or(0);
            let current_present = state.tags.contains_key(&key);
            let current_at = state.tag_updated_at.get(&key).copied().unwrap_or(0);
            if current_present != observed_present || current_at != observed_at {
                raced = true;
                remaining_dirty.insert(key);
            }
        }
        state.dirty_tags = remaining_dirty;
        if state.tag_epoch == observed_epoch || Some(state.tag_epoch) == adopt_epoch {
            state.dirty_epoch = false;
        } else {
            raced = true;
        }
        state.full_sync_needed = raced;

        let wrote_db = !db_upsert.is_empty()
            || !db_remove.is_empty()
            || !db_pending_remove.is_empty()
            || !db_baseline_upsert.is_empty()
            || !db_baseline_remove.is_empty()
            || db_epoch.is_some();
        if wrote_db {
            state.edits += 1;
            self.cache.apply_tag_batch(TagChangeBatch {
                upsert: db_upsert,
                remove: db_remove,
                pending_remove: db_pending_remove,
                baseline_upsert: db_baseline_upsert,
                baseline_remove: db_baseline_remove,
                epoch: db_epoch,
                ..Default::default()
            });
        }
        drop(state);
        if visible_changed {
            self.events.emit_soon("tags");
        }
        if raced {
            self.notify_sync();
        }
        wrote_db
    }
    /// The `aiTagging.enabled` setting as last read.
    pub fn is_enabled(&self) -> bool {
        self.state().enabled
    }

    /// Whether this device runs AI tagging (`aiTagging.enabled` and allowed by
    /// `aiTagging.devicesMode` / `aiTagging.devices`).
    pub fn is_active_here(&self) -> bool {
        self.state().active_here
    }

    /// What tagging is doing or why it stopped; None while idle.
    pub fn status(&self) -> Option<String> {
        self.state().status.clone()
    }

    /// `status` is a failure: the last run failed, and passes wait out the backoff.
    pub fn failed(&self) -> bool {
        self.state().failed
    }

    /// Sets the status line; a failure showing up or going away is a `problems` event.
    fn set_status(&self, state: &mut State, status: Option<String>, failed: bool) {
        state.status = status;
        if state.failed != failed {
            state.failed = failed;
            self.events.emit_soon("problems");
        }
    }

    /// The conversation's tag while tagging is on, with `to_respond` false once the ask lapsed:
    /// the tagger's verdict, the user's (`kept`), or a Mailstream tag already synced on the
    /// server (`tagsync`), never the provisional provider guess, so what acts on mail (auto-read,
    /// Smart Inbox curation) goes by real tags alone.
    pub fn tag_for(&self, conversation: &Conversation) -> Option<ConversationTag> {
        self.lookup(conversation, false)
    }

    /// The tag lists show and filter by: `tag_for`, else the provisional one until the tagger
    /// answers.
    pub fn listed_tag(&self, conversation: &Conversation) -> Option<ConversationTag> {
        self.lookup(conversation, true)
    }

    fn lookup(&self, conversation: &Conversation, stand_in: bool) -> Option<ConversationTag> {
        let state = self.state();
        if !state.enabled {
            return None;
        }
        let adopt_untagged = !state.retagging && !state.in_remote_retag_grace();
        let kept = kept(&state.tags, conversation, &key(conversation));
        drop(state);
        if let Some(mut tag) = kept {
            tag.to_respond = tag.is_waiting(now());
            return Some(tag);
        }
        if adopt_untagged
            && !self.local_only_accounts().contains(&conversation.account.to_lowercase())
            && let Step::Adopt(tag) = tagsync::reconcile(None, &conversation.latest().envelope.tags, now(), true)
        {
            return Some(tag);
        }
        if stand_in { provisional(conversation) } else { None }
    }

    // MARK: - Settings

    fn settings_changed(self: &Arc<Self>) {
        let enabled = self.settings.value(Setting::AiTaggingEnabled) == Value::Bool(true);
        let active_here = enabled && allows_this_device(&self.settings);
        let values: Vec<Value> = RETRY_SETTINGS.iter().map(|setting| self.settings.value(*setting)).collect();
        let sync_value = self.settings.value(Setting::AiTaggingLocalOnlyAccounts);
        let (retry, sync) = {
            let mut state = self.state();
            let changed = state.retry_values != values;
            state.retry_values = values;
            let sync = state.sync_value != sync_value;
            state.sync_value = sync_value;
            (changed, sync)
        };
        self.apply(enabled, active_here);
        if retry {
            self.retry();
        } else if sync && self.is_enabled() {
            self.request();
        }
    }

    /// The lowercased addresses of the accounts whose tags stay on this device; every other
    /// account's sync with the server.
    fn local_only_accounts(&self) -> HashSet<String> {
        let value = self.settings.value(Setting::AiTaggingLocalOnlyAccounts);
        value.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_lowercase).collect()
    }

    fn apply(self: &Arc<Self>, enabled: bool, active_here: bool) {
        let mut state = self.state();
        if state.enabled == enabled && state.active_here == active_here {
            return;
        }
        let was_enabled = state.enabled;
        let was_active = state.active_here;
        state.enabled = enabled;
        state.active_here = active_here;
        state.attempted.clear();
        state.backoff_until = None;
        if let Some(debounce) = state.debounce.take() {
            debounce.abort();
        }
        if !enabled {
            state.retagging = false;
            Self::cancel(&mut state);
            self.set_status(&mut state, None, false);
            drop(state);
            if was_enabled {
                self.events.emit_soon("tags");
            }
            return;
        }
        if was_active && !active_here {
            state.retagging = false;
            Self::cancel(&mut state);
            self.set_status(&mut state, None, false);
            drop(state);
            if !was_enabled {
                self.events.emit_soon("tags");
            }
            self.request();
            return;
        }
        drop(state);
        if !was_enabled {
            self.events.emit_soon("tags");
        }
        if active_here && (!was_enabled || !was_active) {
            self.tools.start();
        }
        self.request();
    }

    fn retry(self: &Arc<Self>) {
        let active = {
            let mut state = self.state();
            state.attempted.clear();
            state.backoff_until = None;
            state.active_here
        };
        if active {
            self.request();
        }
    }

    // MARK: - Passes

    /// Tags the list a second after the last call, when tagging is on.
    pub fn schedule(self: &Arc<Self>) {
        let mut state = self.state();
        if !state.enabled {
            state.fresh = false;
            return;
        }
        if let Some(debounce) = state.debounce.take() {
            debounce.abort();
        }
        let weak = Arc::downgrade(self);
        state.debounce = Some(self.runtime.spawn(async move {
            tokio::time::sleep(DEBOUNCE).await;
            if let Some(tagging) = weak.upgrade() {
                tagging.state().fresh = false;
                tagging.state().debounce = None;
                tagging.request();
            }
        }));
    }

    /// Runs a pass soon, or once more after the one in flight.
    fn request(self: &Arc<Self>) {
        let mut state = self.state();
        state.pending = true;
        if state.pass.is_some() {
            return;
        }
        let tagging = self.clone();
        state.pass = Some(self.runtime.spawn(async move {
            let _running = tagging.running.lock().await;
            loop {
                {
                    let mut state = tagging.state();
                    if !state.pending {
                        state.pass = None;
                        return;
                    }
                    state.pending = false;
                }
                tagging.pass().await;
            }
        }));
    }

    /// Stops the pass in flight, its omp with it, and any requested after it.
    fn cancel(state: &mut State) {
        state.pending = false;
        if let Some(pass) = state.pass.take() {
            pass.abort();
        }
    }

    /// Syncs the tags with the server, then tags the newest untagged candidates in batches, one
    /// omp process at a time, and puts the new tags on the server.
    async fn pass(&self) {
        if !self.state().enabled {
            return;
        }
        self.sync_server().await;
        let (enabled, active_here, backoff) = {
            let state = self.state();
            (state.enabled, state.active_here, state.backoff_until)
        };
        if !enabled || !active_here {
            let mut state = self.state();
            state.retagging = false;
            self.set_status(&mut state, None, false);
            return;
        }
        if backoff.is_some_and(|until| until > Instant::now()) {
            return;
        }
        let text = |setting| self.settings.value(setting).as_str().unwrap_or_default().to_string();
        let number = |setting| self.settings.value(setting).as_u64().unwrap_or(1).max(1) as usize;
        let options = Options {
            backend: Backend::named(&text(Setting::AiTaggingBackend)),
            model: text(Setting::AiTaggingModel),
            executable: text(Setting::AiTaggingOmpPath),
        };
        let (items, carried) = self.untagged_items(number(Setting::AiTaggingPassLimit));
        if items.is_empty() {
            self.state().retagging = false;
        }
        let mut remaining = items.len();
        for batch in items.chunks(number(Setting::AiTaggingBatchSize)) {
            let progress = format!("Tagging {remaining} conversation{}…", if remaining == 1 { "" } else { "s" });
            self.set_status(&mut self.state(), Some(progress), false);
            match self.tagger.tag(batch, &options).await {
                Ok(verdicts) => {
                    let mut state = self.state();
                    let batch_at = now_ms().max(state.tag_epoch + 1);
                    // A tag the user set or another device synced meanwhile stays as it is.
                    let mut changed = HashMap::new();
                    let mut drop_baselines = Vec::new();
                    for (key, verdict) in verdicts {
                        if state.tags.contains_key(&key) {
                            continue;
                        }
                        let tag = match carried.get(&key) {
                            Some(previous) => carry(previous, verdict),
                            None => verdict,
                        };
                        let prev = state.tag_updated_at.get(&key).copied().unwrap_or(0);
                        let at = batch_at.max(prev + 1);
                        state.tags.insert(key.clone(), tag.clone());
                        state.tag_updated_at.insert(key.clone(), at);
                        state.dirty_tags.insert(key.clone());
                        if state.remote_baselines.remove(&key).is_some() {
                            drop_baselines.push(key.clone());
                        }
                        changed.insert(key, (tag, Some(at)));
                    }
                    state.attempted.extend(batch.iter().map(|item| item.id.clone()));
                    let has_changes = !changed.is_empty();
                    if has_changes {
                        state.edits += 1;
                        self.cache.apply_tag_batch(TagChangeBatch {
                            upsert: changed,
                            baseline_remove: drop_baselines,
                            ..Default::default()
                        });
                    }
                    drop(state);
                    if has_changes {
                        self.events.emit_soon("tags");
                        self.notify_sync();
                    }
                    remaining -= batch.len();
                }
                Err(message) => {
                    let backoff = self.settings.value(Setting::AiTaggingBackoffSeconds).as_u64().unwrap_or(0);
                    {
                        let mut state = self.state();
                        self.set_status(&mut state, Some(format!("AI tagging failed: {message}")), true);
                        state.backoff_until = Some(Instant::now() + Duration::from_secs(backoff));
                    }
                    self.sync_server().await;
                    return;
                }
            }
        }
        self.set_status(&mut self.state(), None, false);
        if !items.is_empty() {
            self.sync_server().await;
        }
    }

    /// What passes offer, read again after the list changed.
    fn candidates(&self) -> Arc<Candidates> {
        let Some(source) = self.source.get() else { return Arc::default() };
        if !self.state().fresh {
            let candidates = Arc::new(source());
            let mut state = self.state();
            state.candidates = candidates;
            state.fresh = true;
        }
        self.state().candidates.clone()
    }

    /// The newest untagged candidates, up to `limit`, as the tagger is asked about them, and by
    /// key the tag the user set by hand before the latest message of each that has one
    /// (`carried_from`).
    fn untagged_items(&self, limit: usize) -> (Vec<Item>, HashMap<String, ConversationTag>) {
        let candidates = self.candidates();
        // Picks under the lock, builds the items (snippets, addresses) after it, so commands
        // that take the lock meanwhile (a burst of retags) don't wait on that work.
        let (picked, carried) = {
            let state = self.state();
            let mut keys = HashSet::new();
            let mut picked = Vec::new();
            let mut carried = HashMap::new();
            for (index, conversation) in candidates.conversations.iter().enumerate() {
                if picked.len() >= limit {
                    break;
                }
                let key = key(conversation);
                if state.tags.contains_key(&key) || state.attempted.contains(&key) || !keys.insert(key.clone()) {
                    continue;
                }
                if let Some(previous) = carried_from(conversation, &key, &state.tags) {
                    carried.insert(key.clone(), previous.clone());
                }
                picked.push((index, key));
            }
            (picked, carried)
        };
        let items = picked
            .into_iter()
            .map(|(index, key)| self.item(&candidates.conversations[index], key, &candidates.own))
            .collect();
        (items, carried)
    }

    /// Brings the syncing accounts' tags and the server's together (`tagsync`): takes the tags
    /// the server has and this engine lacks or has older, then puts this engine's new ones there.
    async fn sync_server(&self) {
        let local_only = self.local_only_accounts();
        let candidates = self.candidates();
        let at = now();
        let (pushes, adopted_any) = {
            let mut guard = self.state();
            let state = &mut *guard;
            state.pushed.retain(|_, pushed| pushed.elapsed() < PUSH_GRACE);
            state.refused.retain(|_, (_, refused)| refused.elapsed() < PUSH_RETRY);
            let adopt_untagged = !state.retagging && !state.in_remote_retag_grace();
            let mut adopted = HashMap::new();
            let mut pushes = Vec::new();
            let mut keys = HashSet::new();
            let mut drop_pending = Vec::new();
            let mut upsert_baselines = HashMap::new();
            let mut drop_baselines = Vec::new();
            for conversation in &candidates.conversations {
                if local_only.contains(&conversation.account.to_lowercase()) {
                    continue;
                }
                let key = key(conversation);
                if !keys.insert(key.clone()) {
                    continue;
                }
                let local = state.tags.get(&key).cloned();
                let server_tags = &conversation.latest().envelope.tags;
                if let Some(local_tag) = &local
                    && local_tag.synced
                    && let Some(baseline) = state.remote_baselines.get(&key).cloned()
                {

                    match tagsync::reconcile_remote(
                        local_tag,
                        server_tags,
                        &baseline,
                        state.pushed.contains_key(&key),
                        at,
                    ) {
                        RemoteReconcile::Confirmed => {
                            state.remote_baselines.remove(&key);
                            drop_baselines.push(key.clone());
                            if state.pending_pushes.remove(&key).is_some() {
                                drop_pending.push(key);
                            }
                            continue;
                        }
                        RemoteReconcile::Keep(updated) => {
                            if let Some(updated) = updated {
                                state.remote_baselines.insert(key.clone(), updated.clone());
                                upsert_baselines.insert(key.clone(), updated);
                            }
                            if state.pending_pushes.remove(&key).is_some() {
                                drop_pending.push(key);
                            }
                            continue;
                        }
                        RemoteReconcile::Changed => {
                            state.remote_baselines.remove(&key);
                            drop_baselines.push(key.clone());
                        }
                    }
                } else if local.as_ref().is_some_and(|tag| tag.synced) && state.pushed.contains_key(&key) {
                    if state.pending_pushes.remove(&key).is_some() {
                        drop_pending.push(key);
                    }
                    continue;
                }
                let tag = match tagsync::reconcile(local.as_ref(), server_tags, at, adopt_untagged) {
                    Step::Keep => {
                        if local.as_ref().is_none_or(|tag| tag.synced) && state.pending_pushes.remove(&key).is_some() {
                            drop_pending.push(key);
                        }
                        continue;
                    }
                    Step::Adopt(tag) => {
                        // Another device tagged a new message in a conversation the user tagged
                        // by hand here: their category and topics stay, and go back to the
                        // server where it differs.
                        let previous = if local.is_none() { carried_from(conversation, &key, &state.tags) } else { None };
                        let tag = match previous {
                            Some(previous) => carry(previous, tag),
                            None => tag,
                        };
                        let updated_at = state.next_edit_at(&key);
                        state.tags.insert(key.clone(), tag.clone());
                        state.tag_updated_at.insert(key.clone(), updated_at);
                        state.dirty_tags.insert(key.clone());
                        adopted.insert(key.clone(), (tag.clone(), Some(updated_at)));
                        if tag.synced {
                            if state.pending_pushes.remove(&key).is_some() {
                                drop_pending.push(key);
                            }
                            continue;
                        }
                        tag
                    }
                    Step::Push => {
                        let Some(tag) = local else { continue };
                        tag
                    }
                };
                if state.refused.get(&key).is_some_and(|(refused, _)| *refused == tag) {
                    continue;
                }
                let names = tagsync::names(&tag, at);
                let fresh = PendingPush::from_conversation(conversation);
                let target = match state.pending_pushes.get(&key) {
                    Some(existing) => PendingPush::merge(existing, fresh),
                    None => fresh,
                };
                pushes.push(Push { key, tag, target, names });
            }
            // Also push manual edits/undos on non-Inbox conversations (Archive, Search, Sent, etc.),
            // including those restored from `mail.db` after a restart (MS-515).
            let extra: Vec<(String, PendingPush)> = state
                .pending_pushes
                .iter()
                .filter(|(key, _)| !keys.contains(*key))
                .map(|(k, target)| (k.clone(), target.clone()))
                .collect();
            for (key, target) in extra {
                if local_only.contains(&target.account.to_lowercase()) {
                    drop_pending.push(key);
                    continue;
                }
                let Some(tag) = state.tags.get(&key).cloned() else {
                    drop_pending.push(key);
                    continue;
                };
                if tag.synced {
                    drop_pending.push(key);
                    continue;
                }
                if state.refused.get(&key).is_some_and(|(refused, _)| *refused == tag) {
                    continue;
                }
                let names = tagsync::names(&tag, at);
                pushes.push(Push { key, tag, target, names });
            }
            for key in &drop_pending {
                state.pending_pushes.remove(key);
            }
            let adopted_any = !adopted.is_empty();
            if adopted_any || !drop_pending.is_empty() || !upsert_baselines.is_empty() || !drop_baselines.is_empty() {
                state.edits += 1;
                self.cache.apply_tag_batch(TagChangeBatch {
                    upsert: adopted,
                    pending_remove: drop_pending,
                    baseline_upsert: upsert_baselines,
                    baseline_remove: drop_baselines,
                    ..Default::default()
                });
                if adopted_any {
                    self.events.emit_soon("tags");
                }
            }
            (pushes, adopted_any)
        };
        if adopted_any {
            self.notify_sync();
        }
        let Some(pusher) = self.pusher.get() else { return };
        if pushes.is_empty() {
            return;
        }
        let sent: Vec<(String, ConversationTag)> = pushes.iter().map(|push| (push.key.clone(), push.tag.clone())).collect();
        let landed = pusher(pushes).await;
        let mut state = self.state();
        let mut synced = HashMap::new();
        let mut drop_pending = Vec::new();
        let mut drop_baselines = Vec::new();
        for (key, tag) in sent {
            if !landed.contains(&key) {
                state.refused.insert(key, (tag, Instant::now()));
                continue;
            }
            state.refused.remove(&key);
            state.pushed.insert(key.clone(), Instant::now());
            // A correction made meanwhile is still to go, so keep its pending push target intact.
            if let Some(current) = state.tags.get_mut(&key)
                && *current == tag
                && !current.synced
            {
                current.synced = true;
                synced.insert(key.clone(), current.clone());
                if state.pending_pushes.remove(&key).is_some() {
                    drop_pending.push(key.clone());
                }
                if state.remote_baselines.remove(&key).is_some() {
                    drop_baselines.push(key);
                }
            } else if state.tags.get(&key).is_none_or(|current| current.synced) {
                if state.pending_pushes.remove(&key).is_some() {
                    drop_pending.push(key.clone());
                }
                if state.remote_baselines.remove(&key).is_some() {
                    drop_baselines.push(key);
                }
            }
        }
        // The listed envelopes now carry the pushed tags.
        state.fresh = false;
        if !synced.is_empty() || !drop_pending.is_empty() || !drop_baselines.is_empty() {
            self.save_synced(&mut state, synced, drop_pending, drop_baselines);
        }
    }

    fn item(&self, conversation: &Conversation, key: String, own: &HashSet<String>) -> Item {
        let from_user: Vec<bool> = conversation.messages.iter().map(|message| message.is_from_user(own)).collect();
        let first_incoming = from_user.iter().position(|from_user| !from_user);
        let incoming = conversation.latest_incoming(own).unwrap_or_else(|| conversation.latest());
        let sender = incoming.envelope.from.first();
        Item {
            id: key,
            sender_name: sender.map(|sender| sender.display_name()).unwrap_or_default(),
            sender_email: sender.map(|sender| sender.email.clone()).unwrap_or_default(),
            user_in_to: incoming.envelope.to.iter().any(|address| own.contains(&address.normalized_email())),
            subject: conversation.subject.clone(),
            snippet: self.contents.snippet(&incoming.message_ref()).unwrap_or_default(),
            date: incoming.envelope.date,
            message_count: conversation.messages.len(),
            user_replied: first_incoming.is_some_and(|index| from_user[index + 1..].contains(&true)),
            latest_from_user: from_user.last().copied().unwrap_or(false),
            provider_category: incoming.envelope.provider_category,
            important: incoming.envelope.important,
        }
    }

    // MARK: - Corrections

    /// Corrects the conversation's tag; None leaves a part as it is. A conversation the tagger
    /// has not judged needs a category, or a provisional one, which the correction then keeps
    /// as the user's; newsletters never wait on the user. A category or labels given are the
    /// user's from then on (`manual`). For an account that syncs, the correction goes to the
    /// server in a pass that follows.
    pub fn edit(
        self: &Arc<Self>,
        conversation: &Conversation,
        category: Option<Category>,
        waiting: Option<bool>,
        labels: Option<&[String]>,
    ) -> Result<ConversationTag, String> {
        let local_only = self.local_only_accounts().contains(&conversation.account.to_lowercase());
        let state = self.state();
        if !state.enabled {
            return Err(OFF_MESSAGE.into());
        }
        let key = key(conversation);
        let existing = Self::existing_tag(&state, conversation, &key, local_only);
        let Some(mut tag) = existing.clone().or_else(|| {
            category.or_else(|| provisional(conversation).map(|tag| tag.category)).map(|category| ConversationTag {
                category,
                to_respond: false,
                labels: Vec::new(),
                waiting_until: None,
                synced: false,
                manual: false,
            })
        }) else {
            return Err(format!("{} has no AI tag yet; give a category.", conversation.id));
        };
        if let Some(category) = category {
            tag.category = category;
        }
        if waiting == Some(true) && tag.category == Category::Newsletter {
            return Err("Newsletters cannot wait on you.".into());
        }
        if let Some(waiting) = waiting {
            tag.to_respond = waiting;
            tag.waiting_until = None;
        }
        if tag.category == Category::Newsletter {
            tag.to_respond = false;
        }
        if let Some(labels) = labels {
            tag.labels = labels.iter().filter_map(|label| label_text(label)).take(2).collect();
        }
        let before_synced = existing.as_ref().map(SyncedTag::from_tag);
        if existing.as_ref() != Some(&tag) {
            tag.synced = false;
        }
        // After the comparison: the server has nothing new to take when only this changes.
        if category.is_some() || labels.is_some() {
            tag.manual = true;
        }
        let changed_for_sync = before_synced.as_ref() != Some(&SyncedTag::from_tag(&tag))
            || !state.tags.contains_key(&key);
        self.store(state, conversation, key, tag.clone(), changed_for_sync, local_only);
        tag.to_respond = tag.is_waiting(now());
        Ok(tag)
    }

    /// The tag currently held for `conversation`, its waiting flag as stored (not lapsed):
    /// locally kept (`kept`), else adopted from the envelope's server tags when the account syncs
    /// and tagging is not in a retag pass or remote retag grace window.
    fn existing_tag(
        state: &State,
        conversation: &Conversation,
        key: &str,
        local_only: bool,
    ) -> Option<ConversationTag> {
        kept(&state.tags, conversation, key).or_else(|| {
            if !local_only
                && !state.retagging
                && !state.in_remote_retag_grace()
                && let Step::Adopt(tag) = tagsync::reconcile(None, &conversation.latest().envelope.tags, now(), true)
            {
                Some(tag)
            } else {
                None
            }
        })
    }

    /// The tag kept for the conversation (`kept`), else adopted from its envelope's server tags,
    /// its waiting flag as stored (not lapsed).
    fn stored(&self, conversation: &Conversation) -> Option<ConversationTag> {
        let local_only = self.local_only_accounts().contains(&conversation.account.to_lowercase());
        let state = self.state();
        Self::existing_tag(&state, conversation, &key(conversation), local_only)
    }

    /// Puts back `before`, a tag a correction replaced (`mail.undo`, MS-280); for an account that
    /// syncs, it goes to the server again in a pass that follows.
    pub fn put_back(self: &Arc<Self>, conversation: &Conversation, mut before: ConversationTag) -> Result<(), String> {
        let local_only = self.local_only_accounts().contains(&conversation.account.to_lowercase());
        let state = self.state();
        if !state.enabled {
            return Err(OFF_MESSAGE.into());
        }
        let key = key(conversation);
        if state.tags.get(&key) == Some(&before) {
            return Ok(());
        }
        before.synced = false;
        self.store(state, conversation, key, before, true, local_only);
        Ok(())
    }

    /// Keeps a tag made here (a correction or its undo), tells the front ends, notifies device
    /// sync, and sends it to the server when the account syncs and it is not there yet.
    fn store(
        self: &Arc<Self>,
        mut state: MutexGuard<'_, State>,
        conversation: &Conversation,
        key: String,
        tag: ConversationTag,
        changed_for_sync: bool,
        local_only: bool,
    ) {
        let updated_at = if changed_for_sync {
            let at = state.next_edit_at(&key);
            state.tag_updated_at.insert(key.clone(), at);
            state.dirty_tags.insert(key.clone());
            Some(at)
        } else {
            None
        };
        let mut pending_upsert = HashMap::new();
        let mut pending_remove = Vec::new();
        if !tag.synced && !local_only {
            let fresh = PendingPush::from_conversation(conversation);
            let target = match state.pending_pushes.get(&key) {
                Some(existing) => PendingPush::merge(existing, fresh),
                None => fresh,
            };
            state.pending_pushes.insert(key.clone(), target.clone());
            pending_upsert.insert(key.clone(), target);
        } else if state.pending_pushes.remove(&key).is_some() {
            pending_remove.push(key.clone());
        }
        let mut baseline_remove = Vec::new();
        if state.remote_baselines.remove(&key).is_some() {
            baseline_remove.push(key.clone());
        }
        state.tags.insert(key.clone(), tag.clone());
        state.attempted.insert(key.clone());
        state.edits += 1;
        self.cache.apply_tag_batch(TagChangeBatch {
            upsert: HashMap::from([(key, (tag.clone(), updated_at))]),
            pending_upsert,
            pending_remove,
            baseline_remove,
            ..Default::default()
        });
        drop(state);
        self.events.emit_soon("tags");
        if changed_for_sync {
            self.notify_sync();
        }
        if !tag.synced && !local_only {
            self.request();
        }
    }

    /// Forgets every tag and tags the list again, ignoring any failure backoff.
    pub fn retag_all(self: &Arc<Self>) {
        {
            let mut state = self.state();
            let epoch = state.next_epoch();
            state.tags.clear();
            state.tag_updated_at.clear();
            state.dirty_tags.clear();
            state.pending_pushes.clear();
            state.remote_baselines.clear();
            state.tag_epoch = epoch;
            state.dirty_epoch = true;
            state.attempted.clear();
            state.backoff_until = None;
            state.edits += 1;
            state.retagging = true;
            self.cache.clear_tags_at(epoch);
            if let Some(debounce) = state.debounce.take() {
                debounce.abort();
            }
            // `CoalescedTask.restart`: the pass in flight stops, a fresh one follows.
            if let Some(pass) = state.pass.take() {
                pass.abort();
            }
            self.set_status(&mut state, None, false);
        }
        self.events.emit_soon("tags");
        self.notify_sync();
        self.request();
    }

    // MARK: - Commands

    /// `mail.tag`; `lookup` finds a conversation by the id a listing gave. Answers with the
    /// conversations whose tag changed and the tag each had before, for undo.
    pub(crate) fn tag_command(
        self: &Arc<Self>,
        args: &Arguments,
        lookup: impl Fn(&str) -> Result<Conversation, EngineError>,
    ) -> Result<(TagResult, Vec<(Conversation, ConversationTag)>), EngineError> {
        let category = match args.string("category") {
            Some(name) => {
                Some(Category::named(&name).ok_or_else(|| EngineError::usage(format!("Unknown category {name}.")))?)
            }
            None => None,
        };
        let waiting = args.flag("waiting");
        let labels = args.list("labels");
        let (add, remove) = (args.list("add-labels"), args.list("remove-labels"));
        if category.is_none() && waiting.is_none() && labels.is_none() && add.is_none() && remove.is_none() {
            return Err(EngineError::usage("Give --category, --waiting, --labels, --add-labels or --remove-labels."));
        }
        if labels.is_some() && (add.is_some() || remove.is_some()) {
            return Err(EngineError::usage("Give --labels or --add-labels and --remove-labels, not both."));
        }
        let (mut done, mut failed, mut replaced) = (Vec::new(), Vec::new(), Vec::new());
        for id in args.list("ids").unwrap_or_default() {
            let edited = lookup(&id).map_err(|error| error.message).and_then(|conversation| {
                let before = self.stored(&conversation);
                let merged;
                let labels = match (&add, &remove) {
                    (None, None) => labels.as_deref(),
                    _ => {
                        merged = edited_labels(
                            before.as_ref().map_or(&[][..], |tag| &tag.labels),
                            add.as_deref().unwrap_or_default(),
                            remove.as_deref().unwrap_or_default(),
                        );
                        Some(&merged[..])
                    }
                };
                let tag = self.edit(&conversation, category, waiting, labels)?;
                Ok((conversation, before, tag))
            });
            match edited {
                Ok((conversation, before, tag)) => {
                    if let Some(before) = before
                        && self.stored(&conversation).as_ref() != Some(&before)
                    {
                        replaced.push((conversation, before));
                    }
                    done.push(Tagged { id, category: tag.category, waiting: tag.to_respond, labels: tag.labels })
                }
                Err(message) => failed.push(BatchFailure { id, code: None, message }),
            }
        }
        Ok((TagResult { done, failed, undo: None }, replaced))
    }

    /// `mail.retag`.
    pub(crate) fn run(self: &Arc<Self>, command: &str) -> Result<Value, EngineError> {
        match command {
            "mail.retag" => {
                if !self.is_enabled() {
                    return Err(EngineError::new("disabled", OFF_MESSAGE));
                }
                if !self.is_active_here() {
                    return Err(EngineError::new("disabled", NOT_TAGGER_MESSAGE));
                }
                self.retag_all();
                Ok(json!({ "started": true }))
            }
            _ => unreachable!("{command} is a tagging command"),
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

fn local_device_id(settings: &Settings) -> Option<String> {
    #[cfg(feature = "shots")]
    if crate::shots::running() {
        return Some(crate::shots::THIS_DEVICE_ID.to_string());
    }
    crate::peer_sync::PeerSync::stored_endpoint_id(settings.file().directory())
}

/// Whether this device is permitted to run AI tagging according to `aiTagging.devicesMode` and
/// `aiTagging.devices`.
fn allows_this_device(settings: &Settings) -> bool {
    if settings.value(Setting::AiTaggingDevicesMode).as_str() != Some("selected") {
        return true;
    }
    let Some(me) = local_device_id(settings) else {
        return false;
    };
    settings
        .value(Setting::AiTaggingDevices)
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|id| id.eq_ignore_ascii_case(&me))
}

/// A topic label as kept: trimmed, at most `omp::MAX_LABEL_LENGTH` characters; None when empty.
pub(crate) fn label_text(label: &str) -> Option<String> {
    let text = crate::text::prefix_characters(label.trim(), omp::MAX_LABEL_LENGTH).0.trim_end();
    (!text.is_empty()).then(|| text.to_owned())
}

/// A conversation's topic labels after `mail.tag --add-labels --remove-labels` (MS-339):
/// `current` without those removed, then each added one it lacks put first, so the latest shows
/// in lists; the first two are kept. Labels match by their text as kept, case aside. Front ends
/// show the change with it before the engine answers.
pub fn edited_labels(current: &[String], add: &[String], remove: &[String]) -> Vec<String> {
    let key = |label: &str| label_text(label).map(|text| text.to_lowercase());
    let gone: Vec<String> = remove.iter().filter_map(|label| key(label)).collect();
    let mut labels: Vec<String> =
        current.iter().filter(|label| key(label).is_none_or(|text| !gone.contains(&text))).cloned().collect();
    for label in add.iter().rev() {
        if let Some(text) = label_text(label)
            && !labels.iter().any(|kept| key(kept).as_deref() == Some(&text.to_lowercase()))
        {
            labels.insert(0, text);
        }
    }
    labels.truncate(2);
    labels
}

/// The stand-in tag of a conversation the tagger has not answered, from how the provider sorted
/// its latest message the user didn't send: Gmail's Primary is people, Updates notifications,
/// Promotions, Social and Forums newsletters; Outlook's Focused is people, Other notifications.
/// None when the provider didn't sort it (a Gmail account without inbox categories). Lists
/// group by it; it is never saved, synced to the server or acted on.
pub fn provisional(conversation: &Conversation) -> Option<ConversationTag> {
    let received =
        conversation.messages.iter().rev().find(|message| message.role != MailboxRole::Sent && !message.envelope.is_draft())?;
    let category = match received.envelope.provider_category? {
        ProviderCategory::Personal | ProviderCategory::Focused => Category::People,
        ProviderCategory::Updates | ProviderCategory::Other => Category::Notification,
        ProviderCategory::Promotions | ProviderCategory::Social | ProviderCategory::Forums => Category::Newsletter,
    };
    Some(ConversationTag { category, to_respond: false, labels: Vec::new(), waiting_until: None, synced: false, manual: false })
}

/// The conversation's latest message, so a new reply re-tags it.
pub fn key(conversation: &Conversation) -> String {
    message_key(conversation.latest()).into_owned()
}

/// What a conversation whose latest message is `message` is keyed by (`key`).
fn message_key(message: &MailMessage) -> Cow<'_, str> {
    match &message.envelope.message_id {
        Some(id) => Cow::Borrowed(id),
        None => Cow::Owned(format!("{}/{}/{}", message.account(), message.mailbox(), message.id())),
    }
}

/// The tag kept for the conversation keyed `latest` (`key`), its waiting flag as stored (not
/// lapsed): its own, else, while the tagger has not judged that message, the category and topic
/// labels the user set by hand before it came (`carried_from`), not waiting yet.
fn kept(tags: &HashMap<String, ConversationTag>, conversation: &Conversation, latest: &str) -> Option<ConversationTag> {
    if let Some(tag) = tags.get(latest) {
        return Some(tag.clone());
    }
    let previous = carried_from(conversation, latest, tags)?;
    Some(ConversationTag { to_respond: false, waiting_until: None, synced: false, ..previous.clone() })
}

/// The tag of the newest message before the conversation's latest (keyed `latest`) that has
/// one, when the user set it by hand (`manual`).
fn carried_from<'a>(
    conversation: &Conversation,
    latest: &str,
    tags: &'a HashMap<String, ConversationTag>,
) -> Option<&'a ConversationTag> {
    conversation
        .messages
        .iter()
        .rev()
        .map(message_key)
        .filter(|key| key.as_ref() != latest)
        .find_map(|key| tags.get(key.as_ref()))
        .filter(|tag| tag.manual)
}

/// The tag of a conversation's new latest message when the user had set its tag by hand
/// (`previous`): their category and topic labels, still theirs, waiting on them as `verdict`
/// says (the tagger's, or the server's when another device tagged the message first);
/// newsletters never wait. Synced when the server's verdict already shows the user's tag.
fn carry(previous: &ConversationTag, verdict: ConversationTag) -> ConversationTag {
    let waits = verdict.to_respond && previous.category != Category::Newsletter;
    ConversationTag {
        category: previous.category,
        to_respond: waits,
        labels: previous.labels.clone(),
        waiting_until: if waits { verdict.waiting_until } else { None },
        synced: verdict.synced
            && verdict.category == previous.category
            && tagsync::same_topics(&verdict.labels, &previous.labels),
        manual: true,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::model::{Envelope, MailboxKey};

    fn message(id: &str, message_id: Option<&str>) -> MailMessage {
        MailMessage {
            key: Arc::new(MailboxKey::new("me@x.com", "INBOX")),
            envelope: Arc::new(Envelope {
                id: id.into(),
                thread: None,
                message_id: message_id.map(str::to_string),
                in_reply_to: vec![],
                flags: BTreeSet::new(),
                subject: "Topic".into(),
                from: vec![],
                to: vec![],
                date: None,
                size: 0,
                has_attachment: None,
                tags: BTreeSet::new(),
                provider_category: None,
                important: false,
            }),
            role: MailboxRole::Inbox,
        }
    }

    fn tag(category: Category, labels: &[&str], to_respond: bool, manual: bool) -> ConversationTag {
        ConversationTag {
            category,
            to_respond,
            labels: labels.iter().map(|s| s.to_string()).collect(),
            waiting_until: None,
            synced: false,
            manual,
        }
    }

    #[test]
    fn manual_flag_serde_is_backward_compatible() {
        let old = r#"{"category":"people","toRespond":true,"labels":["Work"]}"#;
        let decoded: ConversationTag = serde_json::from_str(old).unwrap();
        assert!(!decoded.manual);
        let encoded_ai = serde_json::to_string(&decoded).unwrap();
        assert!(!encoded_ai.contains("manual"), "{encoded_ai}");

        let mut manual = decoded;
        manual.manual = true;
        let encoded_manual = serde_json::to_string(&manual).unwrap();
        assert!(encoded_manual.contains(r#""manual":true"#), "{encoded_manual}");
        let roundtrip: ConversationTag = serde_json::from_str(&encoded_manual).unwrap();
        assert!(roundtrip.manual);
    }

    #[test]
    fn carries_only_manual_tags_to_new_latest_message() {
        let m1 = message("1", Some("<1@x>"));
        let m2 = message("2", Some("<2@x>"));
        let m3 = message("3", None);
        let conv = Conversation::new("me@x.com|<1@x>".into(), "me@x.com".into(), vec![m1, m2]);

        let manual_tag = ConversationTag {
            waiting_until: Some(900_000_000.0),
            synced: true,
            ..tag(Category::Invitation, &["Finance", "Tax"], true, true)
        };
        let tags = HashMap::from([("<1@x>".into(), manual_tag.clone())]);

        // Before the new reply is tagged, `kept` holds the user's category and labels, not waiting.
        let pending = kept(&tags, &conv, "<2@x>").unwrap();
        assert_eq!(pending.category, Category::Invitation);
        assert_eq!(pending.labels, vec!["Finance", "Tax"]);
        assert!(!pending.to_respond);
        assert_eq!(pending.waiting_until, None);
        assert!(!pending.synced);
        assert!(pending.manual);

        // Non-manual tags never carry to a new reply.
        let ai_tags = HashMap::from([("<1@x>".into(), tag(Category::Invitation, &["Finance"], true, false))]);
        assert_eq!(carried_from(&conv, "<2@x>", &ai_tags), None);
        assert_eq!(kept(&ai_tags, &conv, "<2@x>"), None);

        // A newer AI tag between the manual tag and the latest message stops carry-over.
        let conv3 = Conversation::new(
            "me@x.com|<1@x>".into(),
            "me@x.com".into(),
            vec![message("1", Some("<1@x>")), message("2", Some("<2@x>")), m3],
        );
        let superseded = HashMap::from([
            ("<1@x>".into(), manual_tag.clone()),
            ("<2@x>".into(), tag(Category::People, &[], false, false)),
        ]);
        assert_eq!(carried_from(&conv3, "me@x.com/INBOX/3", &superseded), None);

        // `carry` keeps user's category and topics, takes AI's waiting & deadline, stays manual.
        let ai_verdict = ConversationTag {
            waiting_until: Some(999_000_000.0),
            synced: false,
            ..tag(Category::People, &["Work"], true, false)
        };
        let carried = carry(&manual_tag, ai_verdict);
        assert_eq!(carried.category, Category::Invitation);
        assert_eq!(carried.labels, vec!["Finance", "Tax"]);
        assert!(carried.to_respond);
        assert_eq!(carried.waiting_until, Some(999_000_000.0));
        assert!(!carried.synced);
        assert!(carried.manual);

        // Newsletter never waits even when AI says to_respond.
        let newsletter = tag(Category::Newsletter, &["Deals"], false, true);
        let carried_news = carry(
            &newsletter,
            ConversationTag { waiting_until: Some(999_000_000.0), ..tag(Category::People, &[], true, false) },
        );
        assert_eq!(carried_news.category, Category::Newsletter);
        assert!(!carried_news.to_respond);
        assert_eq!(carried_news.waiting_until, None);
        assert!(carried_news.manual);

        // Server verdict already matching user's category & topics (any order/case) stays synced.
        let matching_server = ConversationTag {
            synced: true,
            ..tag(Category::Invitation, &["tax", "FINANCE"], false, false)
        };
        assert!(carry(&manual_tag, matching_server).synced);
        let differing_server = ConversationTag {
            synced: true,
            ..tag(Category::People, &["Finance", "Tax"], false, false)
        };
        assert!(!carry(&manual_tag, differing_server).synced);
    }
}
