//! What the engine has fetched, kept as the Swift engine's `MailCache` and `MailDatabase` keep
//! it (`Sources/MailstreamKit/Store/MailCache.swift`, `MailDatabase.swift`): accounts,
//! mailboxes, every listed envelope with its paging cursor, message content, AI tags and Google
//! Chat (accounts, space lists, recent spaces' messages) in the
//! Turso database Application Support/Mailstream/mail.db, with the same tables, keys and JSON
//! values; attachments and inline parts as files under ~/Library/Caches. Every process with an
//! engine opens the file through Turso's multi-process WAL, as the Swift engine does.
//!
//! Writes are queued in call order to one writer task, which also encodes, so the last write
//! for a row wins and callers never wait. Reads go to their own connection.
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use tokio::sync::{OnceCell, mpsc, oneshot};
use turso::Value as SqlValue;

use crate::calendar::CalendarCopy;
use crate::calendar_api::CalendarPart;
use crate::chat_model::{ChatAccount, ChatMessagePage, ChatSpaceKey, ChatSpaceList};
use crate::model::{Account, Envelope, Mailbox, MailboxKey, MessageContent, MessageRef};
use crate::peer_sync::Stamped;
use crate::signal::ProcessSignal;
use crate::tagging::{ConversationTag, SyncedTag};
use crate::tagsync::{PendingPush, RemoteBaseline};

pub const CONTENT_VERSION: u32 = 3;
pub const SCHEME: &str = "mscid";

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS state (key TEXT PRIMARY KEY, value BLOB NOT NULL);
    CREATE TABLE IF NOT EXISTS mailboxes (key TEXT PRIMARY KEY, value BLOB NOT NULL);
    CREATE TABLE IF NOT EXISTS contents (key TEXT PRIMARY KEY, value BLOB NOT NULL);
    CREATE TABLE IF NOT EXISTS chat_spaces (key TEXT PRIMARY KEY, value BLOB NOT NULL);
    CREATE TABLE IF NOT EXISTS chat_messages (key TEXT PRIMARY KEY, value BLOB NOT NULL);
    CREATE TABLE IF NOT EXISTS calendars (key TEXT PRIMARY KEY, value BLOB NOT NULL);
    CREATE TABLE IF NOT EXISTS tags (key TEXT PRIMARY KEY, value BLOB NOT NULL);
    CREATE TABLE IF NOT EXISTS tag_meta (key TEXT PRIMARY KEY, updated_at INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS tag_bridged (key TEXT PRIMARY KEY, at INTEGER NOT NULL, value BLOB);
    CREATE TABLE IF NOT EXISTS tag_pending_pushes (key TEXT PRIMARY KEY, value BLOB NOT NULL);
    CREATE TABLE IF NOT EXISTS tag_remote_baselines (key TEXT PRIMARY KEY, value BLOB NOT NULL);
    CREATE TABLE IF NOT EXISTS listings (key TEXT PRIMARY KEY, next TEXT);
    CREATE TABLE IF NOT EXISTS envelopes (
        listing TEXT NOT NULL, position INTEGER NOT NULL, id TEXT NOT NULL, value BLOB NOT NULL,
        PRIMARY KEY (listing, id));
    CREATE INDEX IF NOT EXISTS envelopes_order ON envelopes (listing, position);
";

/// Tables holding one JSON value per key.
#[derive(Clone, Copy)]
enum Table {
    State,
    Mailboxes,
    Contents,
    ChatSpaces,
    ChatMessages,
    Calendars,
}

impl Table {
    fn name(self) -> &'static str {
        match self {
            Self::State => "state",
            Self::Mailboxes => "mailboxes",
            Self::Contents => "contents",
            Self::ChatSpaces => "chat_spaces",
            Self::ChatMessages => "chat_messages",
            Self::Calendars => "calendars",
        }
    }
}

/// The first 16 bytes of the SHA-256 of `parts` joined by U+001F, in hex: how the Swift engine
/// names rows and folders.
pub fn hash(parts: &[&str]) -> String {
    let digest = Sha256::digest(parts.join("\u{1F}").as_bytes());
    digest[..16].iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A mailbox's listing as last loaded: its envelopes, newest first, and the cursor of the page
/// after them.
#[derive(Clone, Debug, Default)]
pub struct CachedListing {
    pub envelopes: Vec<Arc<Envelope>>,
    pub next: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct TagBridgedMeta {
    namespace: String,
    epoch: u64,
}

/// All tag state restored from `mail.db` on startup or cross-process reload.
#[derive(Default)]
pub struct LoadedTags {
    pub tags: HashMap<String, ConversationTag>,
    pub meta: HashMap<String, u64>,
    pub epoch: u64,
    pub pending_pushes: HashMap<String, PendingPush>,
    pub remote_baselines: HashMap<String, RemoteBaseline>,
}

/// Atomic tag update written in one SQLite transaction (`MailCache::apply_tag_batch`).
#[derive(Default)]
pub struct TagChangeBatch {
    pub clear_all: bool,
    pub upsert: HashMap<String, (ConversationTag, Option<u64>)>,
    pub remove: Vec<String>,
    pub pending_upsert: HashMap<String, PendingPush>,
    pub pending_remove: Vec<String>,
    pub baseline_upsert: HashMap<String, RemoteBaseline>,
    pub baseline_remove: Vec<String>,
    pub epoch: Option<u64>,
}

enum Write {
    Value { table: Table, key: String, value: Vec<u8> },
    Remove { table: Table, key: String },
    Listing { key: String, listing: CachedListing },
    /// AI tags, encoded, written over the same keys.
    Tags(Vec<(String, Vec<u8>)>),
    ClearTags,
    TagBatch {
        clear_all: bool,
        upsert: Vec<(String, Vec<u8>, Option<u64>)>,
        remove: Vec<String>,
        pending_upsert: Vec<(String, Vec<u8>)>,
        pending_remove: Vec<String>,
        baseline_upsert: Vec<(String, Vec<u8>)>,
        baseline_remove: Vec<String>,
        epoch: Option<u64>,
    },
    TagBridged {
        namespace: String,
        epoch: u64,
        clear_existing: bool,
        upsert: Vec<(String, u64, Option<Vec<u8>>)>,
        remove: Vec<String>,
    },
    Flush(oneshot::Sender<()>),
    Checkpoint(oneshot::Sender<()>),
}

/// The opened database, or why it could not open (it is then left alone, as the Swift engine
/// leaves it).
type Opened = Option<turso::Database>;

struct Database {
    path: PathBuf,
    opened: OnceCell<Opened>,
    reader: tokio::sync::Mutex<Option<turso::Connection>>,
}

impl Database {
    async fn database(&self) -> Option<&turso::Database> {
        self.opened
            .get_or_init(|| async {
                match open(&self.path).await {
                    Ok(database) => Some(database),
                    Err(error) => {
                        eprintln!("Mailstream database {}: {error}", self.path.display());
                        None
                    }
                }
            })
            .await
            .as_ref()
    }

    async fn connection(&self) -> Option<turso::Connection> {
        let connection = self.database().await?.connect().ok()?;
        // Another process writing holds the WAL briefly; wait for it rather than fail.
        let _ = connection.busy_timeout(Duration::from_millis(2000));
        Some(connection)
    }

    /// `body` on the reading connection; nil when the database cannot open or `body` fails.
    async fn read<T>(&self, body: impl AsyncFnOnce(&turso::Connection) -> turso::Result<T>) -> Option<T> {
        let mut reader = self.reader.lock().await;
        if reader.is_none() {
            *reader = self.connection().await;
        }
        let connection = reader.as_ref()?;
        match body(connection).await {
            Ok(value) => Some(value),
            Err(error) => {
                eprintln!("Mailstream database: {error}");
                None
            }
        }
    }
}

async fn open(path: &Path) -> Result<turso::Database, String> {
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    }
    let path = path.to_str().ok_or("the path is not UTF-8")?;
    let builder = turso::Builder::new_local(path);
    // Every Mailstream process on a Mac shares mail.db; Turso's Windows file layer has no shared
    // WAL, and there the front end is the only process that opens it.
    #[cfg(not(windows))]
    let builder = builder.experimental_multiprocess_wal(true);
    let database = builder
        .build()
        .await
        .map_err(|error| error.to_string())?;
    let connection = database.connect().map_err(|error| error.to_string())?;
    let _ = connection.busy_timeout(Duration::from_millis(2000));
    connection.execute_batch(SCHEMA).await.map_err(|error| error.to_string())?;
    Ok(database)
}

fn blob(value: SqlValue) -> Option<Vec<u8>> {
    match value {
        SqlValue::Blob(bytes) => Some(bytes),
        SqlValue::Text(text) => Some(text.into_bytes()),
        _ => None,
    }
}

fn text(value: SqlValue) -> Option<String> {
    match value {
        SqlValue::Text(text) => Some(text),
        SqlValue::Blob(bytes) => String::from_utf8(bytes).ok(),
        _ => None,
    }
}

/// JSON as Swift's `JSONEncoder` writes it.
fn encode<T: Serialize + ?Sized>(value: &T) -> Vec<u8> {
    crate::json::encode(value, false, true)
}

pub struct MailCache {
    /// Files: attachments and inline parts, the Gmail envelope caches.
    pub root: PathBuf,
    database: Arc<Database>,
    writes: mpsc::UnboundedSender<Write>,
}

impl MailCache {
    /// `database` is mail.db; `root` the folder of files (`~/Library/Caches/dev.mailstream.Mailstream`).
    /// Starts the writer on the current runtime.
    pub fn new(database: PathBuf, root: PathBuf) -> Self {
        let database =
            Arc::new(Database { path: database, opened: OnceCell::new(), reader: tokio::sync::Mutex::new(None) });
        let (writes, queue) = mpsc::unbounded_channel();
        tokio::spawn(Self::writer(database.clone(), queue));
        Self { root, database, writes }
    }

    async fn writer(database: Arc<Database>, mut queue: mpsc::UnboundedReceiver<Write>) {
        let mut connection: Option<turso::Connection> = None;
        while let Some(write) = queue.recv().await {
            match write {
                Write::Flush(done) => {
                    let _ = done.send(());
                    continue;
                }
                Write::Checkpoint(done) => {
                    if let Some(db) = connection.as_ref() {
                        match db.query("PRAGMA wal_checkpoint(PASSIVE)", ()).await {
                            Ok(mut rows) => {
                                while let Ok(Some(_)) = rows.next().await {}
                            }
                            Err(error) => {
                                eprintln!("Mailstream database checkpoint: {error}");
                            }
                        }
                    }
                    let _ = done.send(());
                    continue;
                }
                _ => {}
            }
            // Tag writes tell every Mailstream process to read the tags again, landed or not,
            // as the Swift engine's `MailCache.saveTags` does.
            let signals = match &write {
                Write::Tags(_) | Write::ClearTags => true,
                Write::TagBatch { clear_all, upsert, remove, epoch, .. } => {
                    *clear_all || !upsert.is_empty() || !remove.is_empty() || epoch.is_some()
                }
                _ => false,
            };
            if connection.is_none() {
                connection = database.connection().await;
            }
            let Some(db) = connection.as_ref() else {
                if signals {
                    ProcessSignal::TAGS.post();
                }
                continue;
            };
            let result = match write {
                Write::Value { table, key, value } => db
                    .execute(
                        &format!(
                            "INSERT INTO {} (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                            table.name()
                        ),
                        vec![SqlValue::Text(key), SqlValue::Blob(value)],
                    )
                    .await
                    .map(drop),
                Write::Remove { table, key } => db
                    .execute(&format!("DELETE FROM {} WHERE key = ?", table.name()), vec![SqlValue::Text(key)])
                    .await
                    .map(drop),
                Write::Listing { key, listing } => Self::replace_listing(db, key, listing).await,
                Write::Tags(tags) => Self::set_tags(db, tags).await,
                Write::ClearTags => Self::clear_tags_tx(db, None).await,
                Write::TagBatch {
                    clear_all,
                    upsert,
                    remove,
                    pending_upsert,
                    pending_remove,
                    baseline_upsert,
                    baseline_remove,
                    epoch,
                } => {
                    Self::write_tag_batch(
                        db,
                        clear_all,
                        upsert,
                        remove,
                        pending_upsert,
                        pending_remove,
                        baseline_upsert,
                        baseline_remove,
                        epoch,
                    )
                    .await
                }
                Write::TagBridged { namespace, epoch, clear_existing, upsert, remove } => {
                    Self::write_tag_bridged(db, namespace, epoch, clear_existing, upsert, remove).await
                }
                Write::Flush(_) | Write::Checkpoint(_) => unreachable!("answered above"),
            };
            if let Err(error) = result {
                eprintln!("Mailstream database: {error}");
            }
            if signals {
                ProcessSignal::TAGS.post();
            }
        }
    }

    /// Writes these tags, leaving the others: each process writes only what it changed, so one
    /// never overwrites another's changes with its older copy.
    async fn set_tags(db: &turso::Connection, tags: Vec<(String, Vec<u8>)>) -> turso::Result<()> {
        db.execute("BEGIN", ()).await?;
        let result = async {
            let mut insert = db.prepare("INSERT OR REPLACE INTO tags (key, value) VALUES (?, ?)").await?;
            for (key, value) in tags {
                insert.execute(vec![SqlValue::Text(key), SqlValue::Blob(value)]).await?;
            }
            db.execute("COMMIT", ()).await.map(drop)
        }
        .await;
        if result.is_err() {
            let _ = db.execute("ROLLBACK", ()).await;
        }
        result
    }

    async fn clear_tags_tx(db: &turso::Connection, epoch: Option<u64>) -> turso::Result<()> {
        Self::write_tag_batch(db, true, Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), epoch).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn write_tag_batch(
        db: &turso::Connection,
        clear_all: bool,
        upsert: Vec<(String, Vec<u8>, Option<u64>)>,
        remove: Vec<String>,
        pending_upsert: Vec<(String, Vec<u8>)>,
        pending_remove: Vec<String>,
        baseline_upsert: Vec<(String, Vec<u8>)>,
        baseline_remove: Vec<String>,
        epoch: Option<u64>,
    ) -> turso::Result<()> {
        db.execute("BEGIN", ()).await?;
        let result = async {
            if clear_all {
                db.execute("DELETE FROM tags", ()).await?;
                db.execute("DELETE FROM tag_meta", ()).await?;
                db.execute("DELETE FROM tag_pending_pushes", ()).await?;
                db.execute("DELETE FROM tag_remote_baselines", ()).await?;
            }
            if !remove.is_empty() {
                let mut del_tag = db.prepare("DELETE FROM tags WHERE key = ?").await?;
                let mut del_meta = db.prepare("DELETE FROM tag_meta WHERE key = ?").await?;
                let mut del_pending = db.prepare("DELETE FROM tag_pending_pushes WHERE key = ?").await?;
                let mut del_baseline = db.prepare("DELETE FROM tag_remote_baselines WHERE key = ?").await?;
                for key in remove {
                    del_tag.execute(vec![SqlValue::Text(key.clone())]).await?;
                    del_meta.execute(vec![SqlValue::Text(key.clone())]).await?;
                    del_pending.execute(vec![SqlValue::Text(key.clone())]).await?;
                    del_baseline.execute(vec![SqlValue::Text(key)]).await?;
                }
            }
            if !pending_remove.is_empty() {
                let mut del_pending = db.prepare("DELETE FROM tag_pending_pushes WHERE key = ?").await?;
                for key in pending_remove {
                    del_pending.execute(vec![SqlValue::Text(key)]).await?;
                }
            }
            if !baseline_remove.is_empty() {
                let mut del_baseline = db.prepare("DELETE FROM tag_remote_baselines WHERE key = ?").await?;
                for key in baseline_remove {
                    del_baseline.execute(vec![SqlValue::Text(key)]).await?;
                }
            }
            if !upsert.is_empty() {
                let mut ins_tag = db.prepare("INSERT OR REPLACE INTO tags (key, value) VALUES (?, ?)").await?;
                let mut ins_meta = db.prepare("INSERT OR REPLACE INTO tag_meta (key, updated_at) VALUES (?, ?)").await?;
                for (key, value, updated_at) in upsert {
                    ins_tag.execute(vec![SqlValue::Text(key.clone()), SqlValue::Blob(value)]).await?;
                    if let Some(at) = updated_at {
                        ins_meta.execute(vec![SqlValue::Text(key), SqlValue::Integer(at as i64)]).await?;
                    }
                }
            }
            if !pending_upsert.is_empty() {
                let mut ins_pending = db.prepare("INSERT OR REPLACE INTO tag_pending_pushes (key, value) VALUES (?, ?)").await?;
                for (key, value) in pending_upsert {
                    ins_pending.execute(vec![SqlValue::Text(key), SqlValue::Blob(value)]).await?;
                }
            }
            if !baseline_upsert.is_empty() {
                let mut ins_baseline = db.prepare("INSERT OR REPLACE INTO tag_remote_baselines (key, value) VALUES (?, ?)").await?;
                for (key, value) in baseline_upsert {
                    ins_baseline.execute(vec![SqlValue::Text(key), SqlValue::Blob(value)]).await?;
                }
            }
            if let Some(epoch) = epoch {
                db.execute(
                    "INSERT INTO state (key, value) VALUES ('tagEpoch', ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                    vec![SqlValue::Blob(encode(&epoch))],
                )
                .await?;
            }
            db.execute("COMMIT", ()).await.map(drop)
        }
        .await;
        if result.is_err() {
            let _ = db.execute("ROLLBACK", ()).await;
        }
        result
    }

    async fn write_tag_bridged(
        db: &turso::Connection,
        namespace: String,
        epoch: u64,
        clear_existing: bool,
        upsert: Vec<(String, u64, Option<Vec<u8>>)>,
        remove: Vec<String>,
    ) -> turso::Result<()> {
        db.execute("BEGIN", ()).await?;
        let result = async {
            if clear_existing {
                db.execute("DELETE FROM tag_bridged", ()).await?;
            }
            if !remove.is_empty() {
                let mut del = db.prepare("DELETE FROM tag_bridged WHERE key = ?").await?;
                for key in remove {
                    del.execute(vec![SqlValue::Text(key)]).await?;
                }
            }
            if !upsert.is_empty() {
                let mut ins = db.prepare("INSERT OR REPLACE INTO tag_bridged (key, at, value) VALUES (?, ?, ?)").await?;
                for (key, at, value) in upsert {
                    let val = value.map_or(SqlValue::Null, SqlValue::Blob);
                    ins.execute(vec![SqlValue::Text(key), SqlValue::Integer(at as i64), val]).await?;
                }
            }
            let meta = TagBridgedMeta { namespace, epoch };
            db.execute(
                "INSERT INTO state (key, value) VALUES ('tagBridgedMeta', ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                vec![SqlValue::Blob(encode(&meta))],
            )
            .await?;
            db.execute("COMMIT", ()).await.map(drop)
        }
        .await;
        if result.is_err() {
            let _ = db.execute("ROLLBACK", ()).await;
        }
        result
    }

    async fn replace_listing(db: &turso::Connection, key: String, listing: CachedListing) -> turso::Result<()> {
        db.execute("BEGIN", ()).await?;
        let result = async {
            db.execute(
                "INSERT INTO listings (key, next) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET next = excluded.next",
                vec![SqlValue::Text(key.clone()), listing.next.map_or(SqlValue::Null, SqlValue::Text)],
            )
            .await?;
            db.execute("DELETE FROM envelopes WHERE listing = ?", vec![SqlValue::Text(key.clone())]).await?;
            let mut seen = std::collections::HashSet::new();
            let mut insert = db.prepare("INSERT INTO envelopes (listing, position, id, value) VALUES (?, ?, ?, ?)").await?;
            for (position, envelope) in listing.envelopes.iter().enumerate() {
                if !seen.insert(envelope.id.as_str()) {
                    continue;
                }
                insert
                    .execute(vec![
                        SqlValue::Text(key.clone()),
                        SqlValue::Integer(position as i64),
                        SqlValue::Text(envelope.id.clone()),
                        SqlValue::Blob(encode(envelope.as_ref())),
                    ])
                    .await?;
            }
            db.execute("COMMIT", ()).await.map(drop)
        }
        .await;
        if result.is_err() {
            let _ = db.execute("ROLLBACK", ()).await;
        }
        result
    }

    /// Returns once every write queued before the call has landed.
    pub async fn flush(&self) {
        let (done, landed) = oneshot::channel();
        if self.writes.send(Write::Flush(done)).is_ok() {
            let _ = landed.await;
        }
    }

    /// Lands every queued write and runs a passive WAL checkpoint so recent writes are flushed
    /// into `mail.db` before the OS can suspend or kill a backgrounded process (MS-454).
    pub async fn checkpoint(&self) {
        let (done, landed) = oneshot::channel();
        if self.writes.send(Write::Checkpoint(done)).is_ok() {
            let _ = landed.await;
        }
    }

    async fn value(&self, table: Table, key: &str) -> Option<Vec<u8>> {
        let sql = format!("SELECT value FROM {} WHERE key = ?", table.name());
        let key = key.to_string();
        self.database
            .read(async move |db| {
                let mut rows = db.query(&sql, vec![SqlValue::Text(key)]).await?;
                Ok(match rows.next().await? {
                    Some(row) => blob(row.get_value(0)?),
                    None => None,
                })
            })
            .await
            .flatten()
    }

    async fn read<T: DeserializeOwned>(&self, table: Table, key: &str) -> Option<T> {
        let data = self.value(table, key).await?;
        serde_json::from_slice(&data).ok()
    }

    fn write<T: Serialize + ?Sized>(&self, value: &T, table: Table, key: String) {
        let _ = self.writes.send(Write::Value { table, key, value: encode(value) });
    }

    // MARK: Accounts

    pub async fn load_accounts(&self) -> Option<Vec<Account>> {
        self.read(Table::State, "accounts").await
    }

    pub fn save_accounts(&self, accounts: &[Account]) {
        self.write(accounts, Table::State, "accounts".into());
    }

    // MARK: Auto-read

    /// What auto-read marked read and may still undo, and the messages it is done with
    /// (`mail::autoread`); one row every process shares.
    pub async fn load_auto_read<T: DeserializeOwned>(&self) -> Option<T> {
        self.read(Table::State, "autoRead").await
    }

    pub fn save_auto_read<T: Serialize>(&self, value: &T) {
        self.write(value, Table::State, "autoRead".into());
    }

    // MARK: Mail from other devices

    /// What this device took from the group's other devices instead of the provider
    /// (`peer_mail`, MS-394).
    pub async fn load_peer_mail<T: DeserializeOwned>(&self) -> Option<T> {
        self.read(Table::State, "peerMail").await
    }

    pub fn save_peer_mail<T: Serialize>(&self, value: &T) {
        self.write(value, Table::State, "peerMail".into());
    }

    // MARK: Conversations the user started

    /// What the inbox knows of the conversations the user started (`mail::started`).
    pub async fn load_started_threads<T: DeserializeOwned>(&self) -> Option<T> {
        self.read(Table::State, "startedThreads").await
    }

    pub fn save_started_threads<T: Serialize>(&self, value: &T) {
        self.write(value, Table::State, "startedThreads".into());
    }

    // MARK: Tags

    pub async fn load_tags(&self) -> HashMap<String, ConversationTag> {
        let rows = self
            .database
            .read(async |db| {
                let mut rows = db.query("SELECT key, value FROM tags", ()).await?;
                let mut out = Vec::new();
                while let Some(row) = rows.next().await? {
                    if let (Some(key), Some(value)) = (text(row.get_value(0)?), blob(row.get_value(1)?)) {
                        out.push((key, value));
                    }
                }
                Ok(out)
            })
            .await
            .unwrap_or_default();
        rows.into_iter().filter_map(|(key, value)| Some((key, serde_json::from_slice(&value).ok()?))).collect()
    }

    /// Writes the tags that changed, then tells every Mailstream process to read them again.
    pub fn save_tags(&self, changed: HashMap<String, ConversationTag>) {
        let rows = changed.into_iter().map(|(key, tag)| (key, encode(&tag))).collect();
        let _ = self.writes.send(Write::Tags(rows));
    }

    /// Forgets every tag, then tells every Mailstream process.
    pub fn clear_tags(&self) {
        let _ = self.writes.send(Write::ClearTags);
    }

    /// Loads all tags alongside their local edit timestamps (`tag_meta`), latest retag epoch,
    /// and any persisted pending non-Inbox server pushes (`tag_pending_pushes`, MS-515).
    pub async fn load_tags_full(&self) -> LoadedTags {
        self.database
            .read(async |db| {
                let mut tags = HashMap::new();
                let mut rows = db.query("SELECT key, value FROM tags", ()).await?;
                while let Some(row) = rows.next().await? {
                    if let (Some(key), Some(value)) = (text(row.get_value(0)?), blob(row.get_value(1)?))
                        && let Ok(tag) = serde_json::from_slice(&value)
                    {
                        tags.insert(key, tag);
                    }
                }
                drop(rows);

                let mut meta = HashMap::new();
                let mut rows = db.query("SELECT key, updated_at FROM tag_meta", ()).await?;
                while let Some(row) = rows.next().await? {
                    if let (Some(key), SqlValue::Integer(at)) = (text(row.get_value(0)?), row.get_value(1)?)
                        && at > 0
                    {
                        meta.insert(key, at as u64);
                    }
                }
                drop(rows);

                let mut epoch = 0u64;
                let mut rows = db.query("SELECT value FROM state WHERE key = 'tagEpoch'", ()).await?;
                if let Some(row) = rows.next().await?
                    && let Some(data) = blob(row.get_value(0)?)
                    && let Ok(parsed) = serde_json::from_slice::<u64>(&data)
                {
                    epoch = parsed;
                }
                drop(rows);

                let mut pending_pushes = HashMap::new();
                let mut rows = db.query("SELECT key, value FROM tag_pending_pushes", ()).await?;
                while let Some(row) = rows.next().await? {
                    if let (Some(key), Some(value)) = (text(row.get_value(0)?), blob(row.get_value(1)?))
                        && let Ok(target) = serde_json::from_slice(&value)
                    {
                        pending_pushes.insert(key, target);
                    }
                }
                drop(rows);

                let mut remote_baselines = HashMap::new();
                let mut rows = db.query("SELECT key, value FROM tag_remote_baselines", ()).await?;
                while let Some(row) = rows.next().await? {
                    if let (Some(key), Some(value)) = (text(row.get_value(0)?), blob(row.get_value(1)?))
                        && let Ok(baseline) = serde_json::from_slice(&value)
                    {
                        remote_baselines.insert(key, baseline);
                    }
                }
                Ok(LoadedTags { tags, meta, epoch, pending_pushes, remote_baselines })
            })
            .await
            .unwrap_or_default()
    }

    /// Atomically writes tag updates (with optional per-key edit timestamps), removals, and/or
    /// a new retag epoch, then signals other Mailstream processes.
    pub fn apply_tag_changes(
        &self,
        clear_all: bool,
        upsert: HashMap<String, (ConversationTag, Option<u64>)>,
        remove: Vec<String>,
        epoch: Option<u64>,
    ) {
        self.apply_tag_batch(TagChangeBatch { clear_all, upsert, remove, epoch, ..Default::default() });
    }

    /// Atomically writes tag, pending-push (`tag_pending_pushes`, MS-515), and remote-baseline
    /// (`tag_remote_baselines`, MS-516) updates in one SQLite transaction.
    pub fn apply_tag_batch(&self, batch: TagChangeBatch) {
        let rows = batch.upsert.into_iter().map(|(key, (tag, at))| (key, encode(&tag), at)).collect();
        let pending_rows = batch.pending_upsert.into_iter().map(|(key, target)| (key, encode(&target))).collect();
        let baseline_rows = batch.baseline_upsert.into_iter().map(|(key, baseline)| (key, encode(&baseline))).collect();
        let _ = self.writes.send(Write::TagBatch {
            clear_all: batch.clear_all,
            upsert: rows,
            remove: batch.remove,
            pending_upsert: pending_rows,
            pending_remove: batch.pending_remove,
            baseline_upsert: baseline_rows,
            baseline_remove: batch.baseline_remove,
            epoch: batch.epoch,
        });
    }

    /// Forgets every tag and records the retag epoch `epoch`, then signals every Mailstream process.
    pub fn clear_tags_at(&self, epoch: u64) {
        self.apply_tag_changes(true, HashMap::new(), Vec::new(), Some(epoch));
    }

    /// Loads the persisted per-sync-group bridged tag baseline from `mail.db`.
    pub async fn load_tag_bridged(&self) -> (Option<String>, u64, BTreeMap<String, Stamped<Option<SyncedTag>>>) {
        self.database
            .read(async |db| {
                let mut namespace = None;
                let mut epoch = 0u64;
                let mut rows = db.query("SELECT value FROM state WHERE key = 'tagBridgedMeta'", ()).await?;
                if let Some(row) = rows.next().await?
                    && let Some(data) = blob(row.get_value(0)?)
                    && let Ok(meta) = serde_json::from_slice::<TagBridgedMeta>(&data)
                {
                    namespace = Some(meta.namespace);
                    epoch = meta.epoch;
                }
                drop(rows);

                let mut entries = BTreeMap::new();
                let mut rows = db.query("SELECT key, at, value FROM tag_bridged", ()).await?;
                while let Some(row) = rows.next().await? {
                    let Some(key) = text(row.get_value(0)?) else { continue };
                    let SqlValue::Integer(at) = row.get_value(1)? else { continue };
                    let value = match row.get_value(2)? {
                        SqlValue::Null => None,
                        other => match blob(other).and_then(|bytes| serde_json::from_slice::<SyncedTag>(&bytes).ok()) {
                            Some(tag) => Some(tag),
                            None => continue,
                        },
                    };
                    entries.insert(key, Stamped { value, at: at.max(0) as u64 });
                }
                Ok((namespace, epoch, entries))
            })
            .await
            .unwrap_or_default()
    }

    /// Persists an incremental delta of bridged tag baseline rows for `namespace`.
    pub fn save_tag_bridged_delta(
        &self,
        namespace: String,
        epoch: u64,
        clear_existing: bool,
        upsert: Vec<(String, u64, Option<SyncedTag>)>,
        remove: Vec<String>,
    ) {
        let rows = upsert.into_iter().map(|(k, at, v)| (k, at, v.map(|t| encode(&t)))).collect();
        let _ = self.writes.send(Write::TagBridged { namespace, epoch, clear_existing, upsert: rows, remove });
    }

    // MARK: Listings

    fn listing_key(key: &MailboxKey) -> String {
        hash(&[&key.account, &key.mailbox])
    }

    pub async fn load_listing(&self, key: &MailboxKey) -> Option<CachedListing> {
        let key = Self::listing_key(key);
        let (values, next) = self
            .database
            .read(async move |db| {
                let mut listing = db.query("SELECT next FROM listings WHERE key = ?", vec![SqlValue::Text(key.clone())]).await?;
                let Some(row) = listing.next().await? else { return Ok(None) };
                let next = text(row.get_value(0)?);
                drop(listing);
                let mut rows = db
                    .query("SELECT value FROM envelopes WHERE listing = ? ORDER BY position", vec![SqlValue::Text(key)])
                    .await?;
                let mut values = Vec::new();
                while let Some(row) = rows.next().await? {
                    if let Some(value) = blob(row.get_value(0)?) {
                        values.push(value);
                    }
                }
                Ok(Some((values, next)))
            })
            .await
            .flatten()?;
        let envelopes =
            values.iter().filter_map(|value| serde_json::from_slice::<Envelope>(value).ok().map(Arc::new)).collect();
        Some(CachedListing { envelopes, next })
    }

    pub fn save_listing(&self, listing: CachedListing, key: &MailboxKey) {
        let _ = self.writes.send(Write::Listing { key: Self::listing_key(key), listing });
    }

    // MARK: Mailboxes

    pub async fn load_mailboxes(&self, account: &str) -> Option<Vec<Mailbox>> {
        self.read(Table::Mailboxes, &hash(&[account])).await
    }

    pub fn save_mailboxes(&self, mailboxes: &[Mailbox], account: &str) {
        self.write(mailboxes, Table::Mailboxes, hash(&[account]));
    }

    // MARK: Message content

    pub fn message_key(message: &MessageRef) -> String {
        hash(&[&message.account, &message.mailbox, &message.id])
    }

    pub fn message_directory(&self, message: &MessageRef) -> PathBuf {
        Self::parts_folder(&self.root).join(Self::message_key(message))
    }

    /// The folder of every message's inline parts and attachments under the cache folder `root`
    /// (the readers' inline images come from here, `FFI/src/mail_html.rs`).
    pub fn parts_folder(root: &Path) -> PathBuf {
        root.join("messages-v2")
    }

    /// Where the reader's scheme handler serves `message`'s inline parts from.
    pub fn part_url_base(message: &MessageRef) -> String {
        Self::key_url_base(&Self::message_key(message))
    }

    /// [`Self::part_url_base`] of the message stored under `key` ([`Self::message_key`]).
    pub fn key_url_base(key: &str) -> String {
        format!("{SCHEME}://{key}/")
    }

    /// The message's directory as a `file:` URL with a trailing slash ([`Self::folder_url`]).
    pub fn message_directory_url(&self, message: &MessageRef) -> String {
        Self::folder_url(&self.message_directory(message))
    }

    /// `folder` as a `file:` URL with a trailing slash, as `URL.absoluteString` writes a
    /// directory and the engine writes inline parts into bodies.
    pub fn folder_url(folder: &Path) -> String {
        format!("file://{}/", crate::assembly::path_encoded(&crate::files::url_path(folder)))
    }

    fn content_key(message: &MessageRef) -> String {
        format!("v{CONTENT_VERSION}:{}", Self::message_key(message))
    }

    pub async fn load_content(&self, message: &MessageRef) -> Option<MessageContent> {
        self.read(Table::Contents, &Self::content_key(message)).await
    }

    pub fn save_content(&self, content: &MessageContent, message: &MessageRef) {
        self.write(content, Table::Contents, Self::content_key(message));
    }

    /// Which of `messages` have content stored, as their [`Self::message_key`]s.
    pub async fn stored_contents(&self, messages: &[MessageRef]) -> std::collections::HashSet<String> {
        let mut stored = std::collections::HashSet::new();
        for chunk in messages.chunks(500) {
            let keys: Vec<SqlValue> = chunk.iter().map(|message| SqlValue::Text(Self::content_key(message))).collect();
            let sql = format!("SELECT key FROM contents WHERE key IN ({})", vec!["?"; keys.len()].join(","));
            let found = self
                .database
                .read(async move |db| {
                    let mut rows = db.query(&sql, keys).await?;
                    let mut found = Vec::new();
                    while let Some(row) = rows.next().await? {
                        if let Some(key) = text(row.get_value(0)?) {
                            found.push(key);
                        }
                    }
                    Ok(found)
                })
                .await
                .unwrap_or_default();
            let prefix = format!("v{CONTENT_VERSION}:");
            stored.extend(found.into_iter().filter_map(|key| key.strip_prefix(&prefix).map(str::to_string)));
        }
        stored
    }

    pub fn attachment_path(&self, stored_name: &str, message: &MessageRef) -> PathBuf {
        self.message_directory(message).join(stored_name)
    }

    // MARK: Chat

    pub async fn load_chat_accounts(&self) -> Option<Vec<ChatAccount>> {
        self.read(Table::State, "chatAccounts").await
    }

    pub fn save_chat_accounts(&self, accounts: &[ChatAccount]) {
        self.write(accounts, Table::State, "chatAccounts".into());
    }

    pub async fn load_chat_spaces(&self, account: &str) -> Option<ChatSpaceList> {
        self.read(Table::ChatSpaces, &hash(&[account])).await
    }

    pub fn save_chat_spaces(&self, list: &ChatSpaceList, account: &str) {
        self.write(list, Table::ChatSpaces, hash(&[account]));
    }

    /// Spaces whose messages are kept, most recently opened first.
    pub async fn load_chat_recent(&self) -> Option<Vec<ChatSpaceKey>> {
        self.read(Table::State, "chatRecent").await
    }

    pub fn save_chat_recent(&self, keys: &[ChatSpaceKey]) {
        self.write(keys, Table::State, "chatRecent".into());
    }

    fn chat_messages_key(key: &ChatSpaceKey) -> String {
        hash(&[&key.account, &key.space])
    }

    pub async fn load_chat_messages(&self, key: &ChatSpaceKey) -> Option<ChatMessagePage> {
        self.read(Table::ChatMessages, &Self::chat_messages_key(key)).await
    }

    pub fn save_chat_messages(&self, page: &ChatMessagePage, key: &ChatSpaceKey) {
        self.write(page, Table::ChatMessages, Self::chat_messages_key(key));
    }

    pub fn remove_chat_messages(&self, key: &ChatSpaceKey) {
        let _ = self.writes.send(Write::Remove { table: Table::ChatMessages, key: Self::chat_messages_key(key) });
    }

    // MARK: Calendars

    /// An account's calendars and each one's events as last fetched: the list in one row, each
    /// calendar's events in a row of their own.
    pub async fn load_calendar(&self, account: &str) -> Option<CalendarCopy> {
        let mut copy: CalendarCopy = self.read(Table::Calendars, &hash(&[account])).await?;
        for calendar in &copy.calendars {
            if let Some(part) = self.read::<CalendarPart>(Table::Calendars, &hash(&[account, &calendar.id])).await {
                copy.parts.insert(calendar.id.clone(), part);
            }
        }
        Some(copy)
    }

    /// The list and every calendar's events.
    pub fn save_calendar(&self, copy: &CalendarCopy, account: &str) {
        self.save_calendar_list(copy, account);
        for (calendar, part) in &copy.parts {
            self.save_calendar_part(part, account, calendar);
        }
    }

    /// The list alone: the calendars, which show, when fetched.
    pub fn save_calendar_list(&self, copy: &CalendarCopy, account: &str) {
        self.write(&copy.list_row(), Table::Calendars, hash(&[account]));
    }

    pub fn save_calendar_part(&self, part: &CalendarPart, account: &str, calendar: &str) {
        self.write(part, Table::Calendars, hash(&[account, calendar]));
    }

    pub fn remove_calendar_part(&self, account: &str, calendar: &str) {
        let _ = self.writes.send(Write::Remove { table: Table::Calendars, key: hash(&[account, calendar]) });
    }

    /// The list and the events of `calendars`.
    pub fn remove_calendar<'a>(&self, account: &str, calendars: impl Iterator<Item = &'a str>) {
        for calendar in calendars {
            self.remove_calendar_part(account, calendar);
        }
        let _ = self.writes.send(Write::Remove { table: Table::Calendars, key: hash(&[account]) });
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::model::{Address, MailboxRole};

    pub(crate) fn envelope(id: &str, date: f64) -> Envelope {
        Envelope {
            id: id.into(),
            thread: None,
            message_id: Some(format!("{id}@x")),
            in_reply_to: vec![],
            flags: Envelope::flags(false, false, false),
            subject: format!("Subject {id}"),
            from: vec![Address::new(Some("Ann".into()), "ann@x.com")],
            to: vec![Address::new(None, "me@x.com")],
            date: Some(date),
            size: 0,
            has_attachment: Some(false),
            tags: Default::default(),
            provider_category: None,
            important: false,
        }
    }

    #[test]
    fn names_rows_as_the_swift_engine() {
        // MailCache.hash("a@b.c", "INBOX") in the Swift engine.
        assert_eq!(hash(&["a@b.c", "INBOX"]).len(), 32);
        assert_eq!(hash(&["x"]), "2d711642b726b04401627ca9fbac32f5");
    }

    #[tokio::test]
    async fn keeps_listings_mailboxes_and_content() {
        let directory = std::env::temp_dir().join(format!("mailstream-cache-{}-{}", std::process::id(), crate::testkit::unique()));
        let cache = MailCache::new(directory.join("mail.db"), directory.join("files"));
        let key = MailboxKey::new("me@x.com", "INBOX");
        assert!(cache.load_listing(&key).await.is_none());
        let envelopes = vec![Arc::new(envelope("b", 20.0)), Arc::new(envelope("a", 10.0)), Arc::new(envelope("b", 20.0))];
        cache.save_listing(CachedListing { envelopes, next: Some("page2".into()) }, &key);
        let boxes = vec![Mailbox {
            account: "me@x.com".into(),
            id: "INBOX".into(),
            name: "Inbox".into(),
            role: MailboxRole::Inbox,
            unread: Some(3),
            total: None,
        }];
        cache.save_mailboxes(&boxes, "me@x.com");
        cache.flush().await;
        let listing = cache.load_listing(&key).await.unwrap();
        let ids: Vec<&str> = listing.envelopes.iter().map(|envelope| envelope.id.as_str()).collect();
        assert_eq!((ids, listing.next.as_deref()), (vec!["b", "a"], Some("page2")));
        assert_eq!(cache.load_mailboxes("me@x.com").await.unwrap(), boxes);
        cache.save_listing(CachedListing { envelopes: vec![], next: None }, &key);
        cache.flush().await;
        let listing = cache.load_listing(&key).await.unwrap();
        assert!(listing.envelopes.is_empty() && listing.next.is_none());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn checkpoint_flushes_queued_writes_and_runs_wal_checkpoint() {
        let directory = std::env::temp_dir().join(format!("mailstream-cache-ckpt-{}-{}", std::process::id(), crate::testkit::unique()));
        let db_path = directory.join("mail.db");
        let cache = MailCache::new(db_path.clone(), directory.join("files"));
        let key = MailboxKey::new("me@x.com", "INBOX");
        cache.save_listing(CachedListing { envelopes: vec![Arc::new(envelope("c1", 42.0))], next: None }, &key);
        cache.checkpoint().await;
        let loaded = cache.load_listing(&key).await.expect("listing persisted after checkpoint");
        assert_eq!(loaded.envelopes.len(), 1);
        assert_eq!(loaded.envelopes[0].id, "c1");
        assert!(db_path.exists());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn persists_and_clears_pending_pushes() {
        use std::collections::BTreeSet;
        use crate::tagging::Category;
        use crate::tagsync::{PendingPush, PendingPushMessage};

        let directory = std::env::temp_dir().join(format!("mailstream-cache-pending-{}-{}", std::process::id(), crate::testkit::unique()));
        let db_path = directory.join("mail.db");
        let cache = MailCache::new(db_path.clone(), directory.join("files"));
        let tag = ConversationTag {
            category: Category::Notification,
            to_respond: true,
            labels: vec!["Finance".into()],
            waiting_until: None,
            synced: false,
            manual: true,
        };
        let target = PendingPush {
            account: "me@gmail.com".into(),
            messages: vec![PendingPushMessage {
                account: "me@gmail.com".into(),
                mailbox: "ALL".into(),
                id: "a1".into(),
                tags: BTreeSet::from(["People".to_string(), "Receipts".to_string()]),
                extra_remove: BTreeSet::from(["Waiting on you".to_string()]),
            }],
        };
        let baseline = RemoteBaseline {
            observed_server: true,
            stale: vec![crate::tagsync::server_tag(&BTreeSet::from(["People".to_string()]))],
        };
        cache.apply_tag_batch(TagChangeBatch {
            upsert: HashMap::from([("<a1@x>".into(), (tag.clone(), Some(1234)))]),
            pending_upsert: HashMap::from([("<a1@x>".into(), target.clone())]),
            baseline_upsert: HashMap::from([("<a1@x>".into(), baseline.clone())]),
            ..Default::default()
        });
        cache.flush().await;

        let reopened = MailCache::new(db_path.clone(), directory.join("files"));
        let loaded = reopened.load_tags_full().await;
        assert_eq!(loaded.tags.get("<a1@x>"), Some(&tag));
        assert_eq!(loaded.meta.get("<a1@x>"), Some(&1234));
        assert_eq!(loaded.pending_pushes.get("<a1@x>"), Some(&target));
        assert_eq!(loaded.remote_baselines.get("<a1@x>"), Some(&baseline));

        // Marking synced and dropping pending push + baseline removes only those side rows.
        let mut synced_tag = tag.clone();
        synced_tag.synced = true;
        reopened.apply_tag_batch(TagChangeBatch {
            upsert: HashMap::from([("<a1@x>".into(), (synced_tag.clone(), None))]),
            pending_remove: vec!["<a1@x>".into()],
            baseline_remove: vec!["<a1@x>".into()],
            ..Default::default()
        });
        reopened.flush().await;
        let loaded = reopened.load_tags_full().await;
        assert_eq!(loaded.tags.get("<a1@x>"), Some(&synced_tag));
        assert_eq!(loaded.meta.get("<a1@x>"), Some(&1234));
        assert!(loaded.pending_pushes.is_empty());
        assert!(loaded.remote_baselines.is_empty());

        // `clear_tags_at` clears `tag_pending_pushes` and `tag_remote_baselines` atomically as well.
        reopened.apply_tag_batch(TagChangeBatch {
            upsert: HashMap::from([("<a1@x>".into(), (tag, Some(2000)))]),
            pending_upsert: HashMap::from([("<a1@x>".into(), target)]),
            baseline_upsert: HashMap::from([("<a1@x>".into(), baseline)]),
            ..Default::default()
        });
        reopened.clear_tags_at(3000);
        reopened.flush().await;
        let loaded = reopened.load_tags_full().await;
        assert!(loaded.tags.is_empty());
        assert!(loaded.pending_pushes.is_empty());
        assert!(loaded.remote_baselines.is_empty());
        assert_eq!(loaded.epoch, 3000);


        std::fs::remove_dir_all(directory).unwrap();
    }

    /// mail.db as the Swift engine keeps it, checked across engines by `scripts/mail-db-interop.sh`:
    /// each engine writes `Tests/Fixtures/mail-db-interop.json` into a throwaway home
    /// (`MAILSTREAM_INTEROP=write`), then reads the home the other one wrote (`=read`); the Swift
    /// side is `MailDatabaseInteropTests`. Without the variable the test does nothing, so it never
    /// touches the person's own mail.db.
    #[tokio::test]
    async fn reads_and_writes_what_the_swift_engine_does() {
        #[derive(serde::Deserialize)]
        struct Key {
            account: String,
            mailbox: String,
        }
        #[derive(serde::Deserialize)]
        struct Listing {
            key: Key,
            envelopes: Vec<Envelope>,
            next: Option<String>,
        }
        #[derive(serde::Deserialize)]
        struct Ref {
            account: String,
            mailbox: String,
            id: String,
        }
        #[derive(serde::Deserialize)]
        struct Content {
            r#ref: Ref,
            content: MessageContent,
        }
        #[derive(serde::Deserialize)]
        struct ChatPage {
            key: ChatSpaceKey,
            page: ChatMessagePage,
        }
        #[derive(serde::Deserialize)]
        struct Chat {
            accounts: Vec<ChatAccount>,
            recent: Vec<ChatSpaceKey>,
            spaces: HashMap<String, ChatSpaceList>,
            messages: Vec<ChatPage>,
        }
        #[derive(serde::Deserialize)]
        struct Fixture {
            accounts: Vec<Account>,
            mailboxes: HashMap<String, Vec<Mailbox>>,
            listings: Vec<Listing>,
            tags: HashMap<String, ConversationTag>,
            contents: Vec<Content>,
            chat: Chat,
        }
        let Ok(mode) = std::env::var("MAILSTREAM_INTEROP") else { return };
        let home = std::env::var("HOME").unwrap();
        let config = crate::Config::for_this_app();
        assert!(config.support_directory.starts_with(&home), "mail.db must be in the throwaway home");
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../Tests/Fixtures/mail-db-interop.json");
        let fixture: Fixture = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let cache = MailCache::new(config.support_directory.join("mail.db"), config.cache_directory.clone());
        let message = |item: &Content| MessageRef {
            account: item.r#ref.account.clone(),
            mailbox: item.r#ref.mailbox.clone(),
            id: item.r#ref.id.clone(),
        };
        if mode == "write" {
            cache.save_accounts(&fixture.accounts);
            for (account, mailboxes) in &fixture.mailboxes {
                cache.save_mailboxes(mailboxes, account);
            }
            for listing in &fixture.listings {
                let envelopes = listing.envelopes.iter().cloned().map(Arc::new).collect();
                let key = MailboxKey::new(&listing.key.account, &listing.key.mailbox);
                cache.save_listing(CachedListing { envelopes, next: listing.next.clone() }, &key);
            }
            for item in &fixture.contents {
                cache.save_content(&item.content, &message(item));
            }
            cache.save_chat_accounts(&fixture.chat.accounts);
            cache.save_chat_recent(&fixture.chat.recent);
            for (account, list) in &fixture.chat.spaces {
                cache.save_chat_spaces(list, account);
            }
            for item in &fixture.chat.messages {
                cache.save_chat_messages(&item.page, &item.key);
            }
            cache.save_tags(fixture.tags.clone());
            cache.flush().await;
        }
        assert_eq!(cache.load_accounts().await.as_ref(), Some(&fixture.accounts));
        for (account, mailboxes) in &fixture.mailboxes {
            assert_eq!(cache.load_mailboxes(account).await.as_ref(), Some(mailboxes), "mailboxes of {account}");
        }
        assert_eq!(cache.load_tags().await, fixture.tags);
        for listing in &fixture.listings {
            let loaded = cache.load_listing(&MailboxKey::new(&listing.key.account, &listing.key.mailbox)).await.unwrap();
            let envelopes: Vec<Envelope> = loaded.envelopes.iter().map(|envelope| (**envelope).clone()).collect();
            assert_eq!((envelopes, loaded.next), (listing.envelopes.clone(), listing.next.clone()), "{}", listing.key.mailbox);
        }
        for item in &fixture.contents {
            assert_eq!(cache.load_content(&message(item)).await.as_ref(), Some(&item.content), "{}", item.r#ref.id);
        }
        assert_eq!(cache.load_chat_accounts().await.as_ref(), Some(&fixture.chat.accounts));
        assert_eq!(cache.load_chat_recent().await.as_ref(), Some(&fixture.chat.recent));
        for (account, list) in &fixture.chat.spaces {
            assert_eq!(cache.load_chat_spaces(account).await.as_ref(), Some(list), "chat spaces of {account}");
        }
        for item in &fixture.chat.messages {
            assert_eq!(cache.load_chat_messages(&item.key).await.as_ref(), Some(&item.page), "chat messages of {}", item.key.space);
        }
    }
}
