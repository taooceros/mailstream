//! Device sync between one user's machines (MS-348, MS-359): an iroh-docs document, the sync
//! group, of which every paired device holds a full replica. Devices reach each other over iroh
//! (QUIC, direct or through a relay, found through number 0's DNS address lookup), reconcile their
//! replicas whenever they meet and pass new entries on live through iroh-gossip; the values ride
//! in iroh-blobs. Nothing is stored on a server, so a change reaches another device once both
//! have been online at the same time (directly or through a third device of the group), or
//! through the optional cloud drop (`cloud_drop.rs`, MS-374), which carries encrypted copies.
//!
//! Everything lives in `peer-sync/` in the engine's support folder:
//! - `lock`: the one process with sync open holds it (redb opens its stores for one process
//!   only); another gets [`PeerSyncError::Busy`].
//! - `endpoint.key`: this device's iroh secret key; its public half, the `EndpointId`, is the
//!   device's address and name in the group.
//! - `docs/`: iroh-docs' store (`docs.redb`) and this device's author key (`default-author`),
//!   which signs what it writes.
//! - `blobs/`: iroh-blobs' store with the entries' values.
//! - `loro/<group id>.loro` (MS-530): the group's Loro replica (`loro_store.rs`), beside iroh-docs.
//! - `sync.json`: `{"namespace": …, "relayUrl": …, "paused": …, "admission": …}`: the group this
//!   device is in, a relay to use instead of number 0's public ones, whether sync is paused, and
//!   whether the group's devices were admitted (below).
//!
//! The group's entries are one key per item, each value JSON with its own time (Unix ms):
//! - `v1/trusted/<lowercased address>`: `{"trusted": true|false, "at": …}`; untrusting writes
//!   `trusted: false` (a tombstone), never deletes.
//! - `v1/setting/<key>`: `{"value": <json>, "at": …}`.
//! - `v1/meta/device/<endpoint id>`: `{"name": …, "platform": …, "lastSeen": …, "version": …,
//!   "protocols": […]}`: `version` the app's (left out outside an app), `protocols` the sync
//!   protocols it speaks (PROTOCOLS, MS-529); a record without them is from before MS-529.
//! - `v1/admit/<endpoint id>`: `{"by": <endpoint id>, "at": …}`: device `by` admitted it; with
//!   `"removed": true`, device `by` removed it from the group (MS-396). The latest `at` holds.
//! - `v1/account/<lowercased address>` (MS-376): `{"record": <accounts.json record>|null, "at": …}`;
//!   removing writes `record: null`.
//! - `v1/devkey/<endpoint id>`: `{"key": …, "signature": …, "at": …}`, the device's X25519
//!   credential key, signed with its endpoint key ([`DeviceKey`]); entries whose signature
//!   doesn't verify are left out.
//! - `v1/cred/<recipient endpoint id>/<account>`: a refresh token and its OAuth client sealed to
//!   that device's credential key ([`SealedCredential`], `account_sync.rs`).
//! - `v1/drop/<recipient endpoint id>` (MS-396): the cloud drop key of the latest removal, sealed
//!   to that device's credential key like a credential ([`SealedDropKey`], `account_sync.rs`).
//! - `v1/cloud` (MS-419): `{"enabled": true|false, "url"?: …, "at": …}`, the group's optional
//!   Cloudflare fallback setting (`CloudConfig`). Latest `at` wins.
//! - `v1/tag/<blake3-32-hex>` (MS-503): `{"key": <tagging::key>, "tag": <SyncedTag>|null, "at": …}`,
//!   cross-device conversation tags (category, waiting + deadline, topic labels, manual flag);
//!   `tag: null` is a tombstone.
//! - `v1/tag-epoch` (MS-503): `{"at": …}`, latest `mail.retag` clear timestamp; tag entries with
//!   `at <= epoch` are superseded.
//! - `v1/state/<domain>/<blake3-32-hex>` (MS-509): `{"domain": …, "key": …, "value": <json>|null, "at": …}`,
//!   unified user-synced application state (e.g. `started`, `calendar`, `autoread`); `value: null`
//!   is a tombstone.
//!
//! Each device writes with its own author, so a key holds one entry per device that wrote it.
//! Readers take the entry with the latest `at` (`lastSeen` for devices), on a tie the one of the
//! larger author key, so every replica that holds the same entries reads the same state, and an
//! old `trusted: true` from a device that was offline never outvotes a newer tombstone.
//!
//! Moving to Loro (MS-527, MS-530): a device of this build keeps the group's entries in a Loro
//! replica too and syncs it with the group's other such devices over `mailstream/loro/1`
//! (`loro_sync.rs`), behind the same gate. Every write goes to both stores, the replica keyed by
//! this device's endpoint id; every read takes both stores' entries and ranks them as above, so
//! the two copies of a value read as one. Devices from before (`docs/1` only in their record,
//! MS-529) keep syncing over iroh-docs and are asked to update. The first time a device opens a
//! group it copies what iroh-docs holds into the replica, under the authors that wrote it there.
//! A Loro session waits on nothing the docs actor serves, so a stuck iroh-docs (MS-528) can't
//! hold up the replica's sync. While every device the group lets in speaks `loro/1`, this device
//! dials nobody over iroh-docs and keeps it open only for devices from before, which still reach
//! it; one that needs iroh-docs turns dialing back on at the next reconciliation
//! ([`Inner::sync_docs`]). iroh-docs goes once every device speaks `loro/1` (MS-531).
//!
//! A device reconciles with every device the group lists under `v1/meta/device/`, not only the
//! ones iroh-docs remembers: iroh-docs 0.101 remembers a peer only after a reconciliation it
//! counts as successful, and it counts one as failed when closing the connection afterwards
//! fails, which often happens although every entry crossed.
//!
//! Admission (MS-380): iroh-docs serves a group to any device that names its id, iroh-blobs a
//! value to any device that names its hash, and the group's id is no secret (settings and `sync
//! status` show it). So the protocols the group rides on (docs, blobs, gossip) serve only the
//! devices whose latest `v1/admit/` entry admits them ([`Gate`]), and a device reconciles only
//! with those. Only holders of the group's write key can write entries, and admissions travel
//! only through the gate: the cloud drop neither carries nor merges them. A device joins with a
//! one-time pairing code another device of the group made (MS-376, `sync_invite.rs`): it presents
//! the code's secret at that device's door, ALPN `mailstream/admit/1` ([`Door`]), which admits it
//! and only then hands over the group's ticket, write key included. Holding the write key alone
//! admits nobody, so a ticket copied before MS-376 pairs nothing. A device whose group predates
//! MS-380 admits every device the group lists the first time it opens it (`admission` in
//! `sync.json`), so existing groups keep syncing.
//!
//! Removing a device (MS-396, [`PeerSync::remove_device`]) records its removal under
//! `v1/admit/`: every device that reads it shuts the gate on it and ends its connections, both
//! ways ([`GateHooks`]), so it neither reaches nor is served any of the group's protocols, and the
//! engine stops sealing credentials to it. It still holds the group's write key, but what it
//! writes can only reach another device through the gate. The one other use of that key, the
//! cloud drop, then takes a key the removing device makes and seals to each other device
//! (`v1/drop/`), so even an entry passed on to the removed device before every device heard of
//! the removal opens nothing. A device that was offline when another removed it lets it in until
//! it hears of the removal. Pairing it again with a code admits it anew.
//!
//! The engine bridges this to settings.json (MS-360) and the signed-in accounts (MS-376); this
//! module knows nothing of either. It also serves the engine's own protocols between admitted
//! devices behind the same gate ([`Service`], MS-394: mail bodies), without knowing what they
//! carry.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use futures::{Stream, StreamExt};
use iroh::endpoint::{AfterHandshakeOutcome, BeforeConnectOutcome, Connection, EndpointHooks, VarInt, presets};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl, SecretKey};
use iroh_blobs::api::Store as BlobStore;
use iroh_blobs::Hash;
use iroh_blobs::api::downloader::Shuffled;
use iroh_blobs::api::blobs::BlobStatus;
use iroh_blobs::store::GcConfig;
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::store::fs::options::Options as BlobOptions;
use iroh_docs::api::Doc;
use iroh_docs::api::protocol::{AddrInfoOptions, ShareMode};
use iroh_docs::engine::{LiveEvent, ProtectCallbackHandler};
use iroh_docs::protocol::Docs;
use iroh_docs::store::Query;
use iroh_docs::{AuthorId, Capability, ContentStatus, DocTicket, NamespaceId, NamespaceSecret};
use iroh_gossip::net::Gossip;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use crate::files;
use crate::loro_store::{self, Entry as LoroEntry, LoroGroup};
use crate::loro_sync::{self, LoroProtocol, LoroSync, Replica};
use crate::signal::{ProcessSignal, next_wake};
use crate::sync_invite::{Code, Invites};
use crate::tagging::SyncedTag;

/// The folder in the support folder.
const FOLDER: &str = "peer-sync";
/// Every key the group holds starts with this.
const PREFIX: &str = "v1/";
const TRUSTED: &str = "v1/trusted/";
const SETTING: &str = "v1/setting/";
const DEVICE: &str = "v1/meta/device/";
/// The sync protocols this build speaks, which every device writes into its record (MS-529): a
/// device lacking one of them is out of date and asked to update. `loro/1` is the Loro replica
/// beside iroh-docs (MS-530); iroh-docs goes once every device speaks it (MS-531).
pub const PROTOCOLS: &[&str] = &["docs/1", LORO];
/// The Loro replica's protocol in device records (MS-530).
const LORO: &str = "loro/1";
const ADMITTED: &str = "v1/admit/";
/// The door's ALPN ([`Door`]).
const ADMIT_ALPN: &[u8] = b"mailstream/admit/1";
/// The most a door request or answer holds.
const ADMIT_LIMIT: usize = 4096;
/// How long a device waits for another to answer at the door.
const ADMIT_WAIT: Duration = Duration::from_secs(10);
/// How long a connection from a device not admitted yet waits for its admission ([`Gate::admits`]).
const ADMIT_GRACE: Duration = Duration::from_secs(10);
const ACCOUNT: &str = "v1/account/";
const DEVICE_KEY: &str = "v1/devkey/";
const CREDENTIAL: &str = "v1/cred/";
const DROP_KEY: &str = "v1/drop/";
const CLOUD: &str = "v1/cloud";
const PUSH_CONFIG: &str = "v1/push/";
const PUSH_REG: &str = "v1/pushreg/";
pub(crate) const TAG: &str = "v1/tag/";
pub(crate) const TAG_EPOCH: &str = "v1/tag-epoch";
pub(crate) const STATE: &str = "v1/state/";
/// What the cloud drop's secret is derived from besides the group's write key and the drop key.
const DROP_SECRET_CONTEXT: &str = "mailstream device sync drop secret v2";
/// What a device signs to announce its credential key: this, its endpoint id, the key and when.
const DEVICE_KEY_CONTEXT: &[u8] = b"mailstream device sync credential key v1";
/// How often unreferenced values are deleted from `blobs/`.
const GC_INTERVAL: Duration = Duration::from_secs(3600);
/// How often to look whether the machine slept.
const WAKE_CHECK: Duration = Duration::from_secs(10);
/// How often a foreground device in an active multi-device group retries `start_sync` and
/// missing-blob recovery so peers that slept or hit a transient drop catch up automatically (MS-505).
const RECONCILE_INTERVAL: Duration = Duration::from_secs(60);
/// How long a ticket waits for the relay, whose address it then carries.
const ONLINE_WAIT: Duration = Duration::from_secs(5);

/// Why sync can't do what was asked.
#[derive(Clone, Debug, PartialEq)]
pub enum PeerSyncError {
    /// Another process on this machine has sync open on the same folder.
    Busy,
    /// This device is in no sync group yet.
    NoGroup,
    /// The disk, iroh or a ticket refused.
    Failed(String),
}

impl fmt::Display for PeerSyncError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => formatter.write_str("Another Mailstream process on this machine has device sync open."),
            Self::NoGroup => formatter.write_str("This device is in no sync group yet."),
            Self::Failed(message) => formatter.write_str(message),
        }
    }
}

fn failed(error: impl fmt::Display) -> PeerSyncError {
    PeerSyncError::Failed(format!("{error:#}"))
}

type Result<T, E = PeerSyncError> = std::result::Result<T, E>;

/// A value with the time it was set, Unix ms.
#[derive(Clone, Debug, PartialEq)]
pub struct Stamped<T> {
    pub value: T,
    pub at: u64,
}

/// A device of the group, as it last described itself.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub name: String,
    /// `macos`, `linux`, `windows`.
    pub platform: String,
    /// Unix ms.
    pub last_seen: u64,
    /// The app's version; None from tools, tests and devices from before MS-529.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The sync protocols it speaks; empty from devices from before MS-529.
    #[serde(default)]
    pub protocols: Vec<String>,
}

impl Device {
    /// Whether it lacks a sync protocol this build speaks, and so should update (MS-529).
    pub fn outdated(&self) -> bool {
        PROTOCOLS.iter().any(|protocol| !self.protocols.iter().any(|spoken| spoken == protocol))
    }
}

/// The group's state as this replica reads it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    /// By lowercased address; `false` is a tombstone.
    pub trusted: BTreeMap<String, Stamped<bool>>,
    pub settings: BTreeMap<String, Stamped<Value>>,
    /// By endpoint id.
    pub devices: BTreeMap<String, Device>,
    /// Who admitted each device, by endpoint id (MS-380); devices removed since are left out.
    pub admitted: BTreeMap<String, Admission>,
    /// Who removed each device removed from the group, by endpoint id (MS-396).
    pub removed: BTreeMap<String, Admission>,
    /// Account records (accounts.json's) by lowercased address; `None` is a tombstone.
    pub accounts: BTreeMap<String, Stamped<Option<Value>>>,
    /// Credential keys by endpoint id, each verified against its device's endpoint key.
    pub device_keys: BTreeMap<String, DeviceKey>,
    /// Sealed credentials by `<recipient endpoint id>/<account>`.
    pub credentials: BTreeMap<String, SealedCredential>,
    /// Sealed cloud drop keys by recipient endpoint id (MS-396).
    pub drop_keys: BTreeMap<String, SealedDropKey>,
    /// The group's optional Cloudflare fallback setting (MS-419).
    pub cloud: Option<CloudConfig>,
    /// Push relay config sealed to each device's credential key, by recipient endpoint id (MS-444).
    pub push_configs: BTreeMap<String, SealedPushConfig>,
    /// Shared push registration metadata (Gmail watch / Graph subscription), by account (MS-444).
    pub push_registrations: BTreeMap<String, PushRegistration>,
    /// Conversation tags by `tagging::key(conversation)`; `None` is a tombstone (MS-503).
    pub tags: BTreeMap<String, Stamped<Option<SyncedTag>>>,
    /// Latest group-wide `mail.retag` clear timestamp (Unix ms); tag entries with `at <= epoch`
    /// are superseded (MS-503).
    pub tag_epoch: Option<u64>,
    /// Unified application-owned user state entries (`v1/state/<domain>/<hash>`), grouped by
    /// domain then logical key; `None` is a tombstone (MS-509).
    pub states: BTreeMap<String, BTreeMap<String, Stamped<Option<Value>>>>,
    /// Keys left out above because a value is still downloading: what they hold is unknown,
    /// not absent.
    pub pending: BTreeSet<String>,
}

/// Only the tag subset of [`Snapshot`], read without touching other prefixes (MS-503).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TagsSnapshot {
    pub tags: BTreeMap<String, Stamped<Option<SyncedTag>>>,
    pub tag_epoch: Option<u64>,
    /// Tag or tag-epoch doc keys whose blobs are still downloading.
    pub pending: BTreeSet<String>,
}

/// Stable ASCII key in the sync group document for a conversation tag key (`tagging::key`).
pub fn tag_entry_key(tag_key: &str) -> String {
    format!("{TAG}{}", tag_key_hash(tag_key))
}

fn tag_key_hash(tag_key: &str) -> String {
    blake3::hash(tag_key.as_bytes()).to_hex()[..32].to_string()
}
/// Only the user-state subset of [`Snapshot`] (`v1/state/*`), read without touching other prefixes (MS-509).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StatesSnapshot {
    pub entries: BTreeMap<String, BTreeMap<String, Stamped<Option<Value>>>>,
    /// `v1/state/...` doc keys whose blobs are still downloading.
    pub pending: BTreeSet<String>,
}

/// Stable ASCII key in the sync group document for a user-state entry (`v1/state/<domain>/<hash>`).
pub fn state_entry_key(domain: &str, key: &str) -> String {
    format!("{STATE}{domain}/{}", state_key_hash(key))
}

fn state_key_hash(key: &str) -> String {
    blake3::hash(key.as_bytes()).to_hex()[..32].to_string()
}

/// How a device came into the group, or left it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Admission {
    /// The endpoint id of the device that admitted it, or removed it.
    pub by: String,
    /// Unix ms.
    pub at: u64,
    /// `by` removed it from the group (MS-396).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

/// The cloud drop key made after the removal at `epoch`, sealed to one device's credential key
/// (MS-396, `account_sync.rs`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SealedDropKey {
    /// The recipient's credential key it is sealed to, hex.
    pub to: String,
    pub sealed: String,
    /// The `at` of the removal it was made after: the latest removal's is the one in use.
    pub epoch: u64,
    /// When it was sealed, Unix ms: the latest wins.
    pub at: u64,
}

/// Push relay settings sealed to one device's credential key (`v1/push/<recipient>`, MS-444).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SealedPushConfig {
    /// The recipient's credential key it is sealed to, hex.
    pub to: String,
    /// The sealed [`crate::push::PushSettings`]; `None` once withdrawn (device removed).
    pub sealed: Option<String>,
    /// When the push settings inside were issued, Unix ms.
    pub issued: u64,
    /// When it was sealed, Unix ms: the latest wins.
    pub at: u64,
}

/// Shared push registration metadata for an account (`v1/pushreg/<account>`, MS-444): lets paired
/// devices reuse one Graph subscription id and avoid redundant Gmail watches.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PushRegistration {
    /// `"gmail"` or `"graph"`.
    pub kind: String,
    /// Pub/Sub topic (Gmail) or subscription id (Graph).
    pub id: String,
    /// ISO 8601 UTC expiration timestamp.
    pub expires: String,
    /// When it was written, Unix ms: the latest wins.
    pub at: u64,
}

/// A device's X25519 credential key (MS-376), signed with the endpoint key whose public half is
/// the device's endpoint id, so no other device can announce a key in its name, also when the
/// cloud drop carries the entry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceKey {
    /// The public key, hex.
    pub key: String,
    /// The endpoint key's signature over [`DEVICE_KEY_CONTEXT`], the endpoint id, the key and
    /// `at`, hex.
    pub signature: String,
    pub at: u64,
}

impl DeviceKey {
    fn message(endpoint_id: &EndpointId, key: &[u8; 32], at: u64) -> Vec<u8> {
        [DEVICE_KEY_CONTEXT, endpoint_id.as_bytes(), key, &at.to_be_bytes()].concat()
    }

    fn signed(secret: &SecretKey, key: &[u8; 32], at: u64) -> Self {
        let signature = secret.sign(&Self::message(&secret.public(), key, at));
        Self { key: hex(key), signature: hex(&signature.to_bytes()), at }
    }

    /// The public key, when the signature is `endpoint_id`'s.
    pub fn verified(&self, endpoint_id: &str) -> Option<[u8; 32]> {
        let id = EndpointId::from_str(endpoint_id).ok()?;
        let key: [u8; 32] = unhex(&self.key)?.try_into().ok()?;
        let signature: [u8; 64] = unhex(&self.signature)?.try_into().ok()?;
        id.verify(&Self::message(&id, &key, self.at), &iroh::Signature::from_bytes(&signature)).ok()?;
        Some(key)
    }
}

/// A refresh token and its client sealed to one device's credential key (`account_sync.rs`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SealedCredential {
    /// The recipient's credential key it is sealed to, hex: a device whose key changed needs
    /// another.
    pub to: String,
    /// The sealed credential; `None` once withdrawn (its account was removed).
    pub sealed: Option<String>,
    /// When the credential inside was issued (its sign-in), Unix ms.
    pub issued: u64,
    /// When it was sealed, Unix ms: the latest wins.
    pub at: u64,
}

/// The sync group's Cloudflare fallback setting (`v1/cloud`, MS-419).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudConfig {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// When it was set, Unix ms: the latest wins.
    pub at: u64,
}

/// What sync is doing.
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    /// This device's endpoint id.
    pub endpoint_id: String,
    /// The group's id; `None` before creating or joining one.
    pub namespace: Option<String>,
    pub paused: bool,
}

impl Status {
    /// Whether this device syncs a group: in one and not paused.
    pub fn syncing(&self) -> bool {
        self.namespace.is_some() && !self.paused
    }
}

/// What `peer-sync/` holds while sync isn't open, read without binding an endpoint
/// ([`PeerSync::stored`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stored {
    /// This device's endpoint id; `None` before sync first opened.
    pub endpoint_id: Option<String>,
    pub namespace: Option<String>,
    pub paused: bool,
}

impl Stored {
    /// Whether opening sync would rejoin a group: in one and not paused.
    pub fn syncing(&self) -> bool {
        self.namespace.is_some() && !self.paused
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct TrustedValue {
    trusted: bool,
    at: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SettingValue {
    value: Value,
    at: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct AccountValue {
    record: Option<Value>,
    at: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct TagValue {
    key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tag: Option<SyncedTag>,
    at: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct TagEpochValue {
    at: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct StateValue {
    domain: String,
    key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    value: Option<Value>,
    at: u64,
}

/// `sync.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SyncFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    namespace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    paused: bool,
    /// The group's devices were admitted: this device made or joined the group with admission
    /// (MS-380), or admitted the devices its older group listed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    admission: bool,
    /// The device that admitted this one at its door (`import`), kept on disk until its own
    /// admission entry is readable so a restart mid-sync does not shut it out (MS-491).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    vouched: Option<String>,
}

impl SyncFile {
    fn read(directory: &Path) -> Result<Self> {
        match std::fs::read(directory.join("sync.json")) {
            Ok(data) => serde_json::from_slice(&data).map_err(|error| failed(format!("peer-sync/sync.json: {error}"))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(failed(error)),
        }
    }

    fn write(&self, directory: &Path) -> Result<()> {
        let data = serde_json::to_vec_pretty(self).map_err(failed)?;
        files::replace(directory, &directory.join("sync.json"), &data).map_err(failed)
    }
}

/// How the endpoint reaches other devices.
#[derive(Clone)]
pub enum Network {
    /// Number 0's address lookup and relays, or the relay `sync.json` names.
    Public,
    /// 127.0.0.1 only, devices found through a lookup the test shares: no relay or DNS.
    #[cfg(test)]
    Loopback(iroh::address_lookup::MemoryLookup),
    /// Loopback as a device from before MS-380: it neither admits nor asks, and lets every
    /// device sync.
    #[cfg(test)]
    BeforeAdmission(iroh::address_lookup::MemoryLookup),
    /// Loopback as a device from before MS-530: iroh-docs only, no Loro replica.
    #[cfg(test)]
    DocsOnly(iroh::address_lookup::MemoryLookup),
}

/// A protocol the engine serves to the group's admitted devices beside the group's own (MS-394),
/// behind the same gate ([`Gated`]); what it carries is the engine's business.
pub trait Service: Send + Sync + 'static {
    fn alpn(&self) -> &'static [u8];
    /// Serves `connection`, from a device the gate let in, until it ends. Connections last, so
    /// it asks `link.allows` again before each request.
    fn serve(&self, connection: Connection, link: Link) -> BoxFuture<'static, ()>;
    /// Sync opened, the network changed or the machine woke (`Some`: dial the group's devices
    /// now), or sync is closing (`None`: let go of every connection).
    fn online(&self, link: Option<Link>);
}

/// What a [`Service`] reaches the group through while sync is open: the admitted devices, and
/// connections to them. Holds sync weakly: once it closed, nobody is admitted and nothing dials.
#[derive(Clone)]
pub struct Link {
    inner: Weak<Inner>,
}

impl Link {
    /// The other devices the group admitted now.
    pub fn members(&self) -> Vec<EndpointId> {
        let Some(inner) = self.inner.upgrade() else { return Vec::new() };
        let me = inner.endpoint().id();
        inner.gate.members().into_iter().filter(|id| *id != me).collect()
    }

    /// Whether `id` is admitted now.
    pub fn allows(&self, id: &EndpointId) -> bool {
        self.inner.upgrade().is_some_and(|inner| inner.gate.allows(id))
    }

    /// Connects to admitted device `id` on `alpn`; any other device is refused here.
    pub async fn connect(&self, id: EndpointId, alpn: &[u8]) -> Result<Connection> {
        let endpoint = {
            let inner = self.inner.upgrade().ok_or_else(|| failed("Device sync closed."))?;
            if !inner.gate.allows(&id) {
                return Err(failed("Not a device of this sync group."));
            }
            inner.endpoint().clone()
        };
        endpoint.connect(EndpointAddr::new(id), alpn).await.map_err(failed)
    }

    /// How many remote changes became readable so far ([`PeerSync::changes`]).
    pub fn changes(&self) -> u64 {
        self.inner.upgrade().map_or(0, |inner| *inner.changes.borrow())
    }

    /// The group's state ([`PeerSync::snapshot`]).
    pub async fn snapshot(&self) -> Result<Snapshot> {
        let inner = self.inner.upgrade().ok_or(PeerSyncError::NoGroup)?;
        let group = inner.group.lock().await;
        let doc = group.doc.as_ref().ok_or(PeerSyncError::NoGroup)?;
        inner.read_core(doc).await
    }
}

/// Sync open on one support folder. Call [`PeerSync::shutdown`] before opening it again.
pub struct PeerSync {
    inner: Arc<Inner>,
    /// Realigning after network changes and wakes.
    watchers: Vec<JoinHandle<()>>,
}

struct Inner {
    directory: PathBuf,
    /// Held until dropped.
    _lock: File,
    router: Router,
    blobs: FsStore,
    docs: Docs,
    author: AuthorId,
    group: tokio::sync::Mutex<Group>,
    /// Who may sync the group.
    gate: Arc<Gate>,
    /// Counts remote changes that became readable.
    changes: watch::Sender<u64>,
    /// A device from before MS-380 ([`Network::BeforeAdmission`]).
    #[cfg(test)]
    legacy: bool,
    /// A device from before MS-530 ([`Network::DocsOnly`]).
    #[cfg(test)]
    docs_only: bool,
    /// The group's Loro replica, as the router serves it (MS-530).
    loro: LoroProtocol,
    /// Whether this device dials the group's devices over iroh-docs ([`Inner::sync_docs`]).
    docs_dialing: AtomicBool,
    /// One-time pairing codes this device issued (MS-376), redeemed at the admission door.
    invites: Arc<Invites>,
    /// The engine's protocols served beside the group's ([`Service`]).
    services: Vec<Arc<dyn Service>>,
    /// This, for the services' [`Link`]s.
    this: Weak<Inner>,
    /// Serializes missing-blob recovery passes so rapid realigns don't duplicate downloads.
    missing_download: tokio::sync::Mutex<()>,
    /// Monotonic counter bumped whenever remote tag / tag-epoch entries may have arrived.
    tag_changes: AtomicU64,
    /// Content-addressed cache of parsed `TagValue` blobs (BLAKE3 hashes are immutable).
    parsed_tags: StdMutex<HashMap<Hash, TagValue>>,
    /// Monotonic counter bumped whenever remote `v1/state/*` entries may have arrived (MS-509).
    state_changes: AtomicU64,
    /// Content-addressed cache of parsed `StateValue` blobs (BLAKE3 hashes are immutable).
    parsed_states: StdMutex<HashMap<Hash, StateValue>>,
}

/// The group this device is in, if any.
struct Group {
    file: SyncFile,
    doc: Option<Doc>,
    /// Follows the doc's events.
    events: Option<JoinHandle<()>>,
    /// The group's Loro replica beside `doc` (MS-530).
    loro: Option<LoroState>,
}

/// The group's Loro replica and what keeps it: saving, and following other devices' changes.
struct LoroState {
    sync: Arc<LoroSync>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for LoroState {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        self.sync.shutdown();
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if let Some(events) = self.events.take() {
            events.abort();
        }
    }
}

impl PeerSync {
    /// Opens sync in `support_directory/peer-sync`, creating this device's keys the first time,
    /// and rejoins the group it is in unless paused. Call on a tokio runtime.
    pub async fn open(support_directory: &Path) -> Result<Self> {
        Self::open_on(support_directory, Network::Public).await
    }

    pub(crate) async fn open_on(support_directory: &Path, network: Network) -> Result<Self> {
        Self::open_with(support_directory, network, Vec::new()).await
    }

    /// [`PeerSync::open_on`], serving `services` to the group's admitted devices too.
    pub(crate) async fn open_with(support_directory: &Path, network: Network, services: Vec<Arc<dyn Service>>) -> Result<Self> {
        Self::open_with_foreground(support_directory, network, services, None).await
    }

    /// [`PeerSync::open_with`], pausing network/wake watchers while `foreground` is `false` (MS-454).
    pub(crate) async fn open_with_foreground(
        support_directory: &Path,
        network: Network,
        services: Vec<Arc<dyn Service>>,
        foreground: Option<watch::Receiver<bool>>,
    ) -> Result<Self> {
        Self::open_with_options(support_directory, network, services, foreground, RECONCILE_INTERVAL).await
    }

    #[cfg(test)]
    pub(crate) async fn open_with_reconcile_interval(
        support_directory: &Path,
        network: Network,
        foreground: Option<watch::Receiver<bool>>,
        reconcile_interval: Duration,
    ) -> Result<Self> {
        Self::open_with_options(support_directory, network, Vec::new(), foreground, reconcile_interval).await
    }

    async fn open_with_options(
        support_directory: &Path,
        network: Network,
        services: Vec<Arc<dyn Service>>,
        foreground: Option<watch::Receiver<bool>>,
        reconcile_interval: Duration,
    ) -> Result<Self> {
        let directory = support_directory.join(FOLDER);
        std::fs::create_dir_all(directory.join("docs")).map_err(failed)?;
        std::fs::create_dir_all(directory.join("blobs")).map_err(failed)?;
        let lock = File::options().create(true).truncate(false).write(true).open(directory.join("lock")).map_err(failed)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(PeerSyncError::Busy),
            Err(TryLockError::Error(error)) => return Err(failed(error)),
        }
        let file = SyncFile::read(&directory)?;
        let secret = secret_key(&directory)?;

        let (protect, protected) = ProtectCallbackHandler::new();
        let mut options = BlobOptions::new(&directory.join("blobs"));
        options.gc = Some(GcConfig { interval: GC_INTERVAL, add_protected: Some(protected) });
        let blobs = FsStore::load_with_opts(directory.join("blobs").join("blobs.db"), options).await.map_err(failed)?;
        let loro = LoroProtocol::default();
        let gate = Arc::new(Gate::new((*blobs).clone(), loro.clone()));
        #[cfg(test)]
        let legacy = matches!(network, Network::BeforeAdmission(_));
        #[cfg(test)]
        let docs_only = matches!(network, Network::DocsOnly(_));
        #[cfg(test)]
        {
            gate.state.write().expect("gate lock").open = legacy;
        }
        let endpoint = match bind(secret, network.clone(), file.relay_url.as_deref(), GateHooks { gate: gate.clone() }).await {
            Ok(endpoint) => endpoint,
            Err(error) => {
                blobs.shutdown().await.ok();
                return Err(error);
            }
        };
        let gossip = Gossip::builder().spawn(endpoint.clone());
        let docs = match Docs::persistent(directory.join("docs"))
            .protect_handler(protect)
            .spawn(endpoint.clone(), (*blobs).clone(), gossip.clone())
            .await
        {
            Ok(docs) => docs,
            Err(error) => {
                blobs.shutdown().await.ok();
                endpoint.close().await;
                return Err(failed(error));
            }
        };
        let author = match docs.author_default().await {
            Ok(author) => author,
            Err(error) => {
                ProtocolHandler::shutdown(&docs).await;
                blobs.shutdown().await.ok();
                endpoint.close().await;
                return Err(failed(error));
            }
        };
        let invites = Arc::new(Invites::default());
        let door = Door { gate: gate.clone(), docs: docs.clone(), author, me: endpoint.id(), invites: invites.clone() };
        // Every protocol of the group, and the engine's, passes the gate; the door stands outside it.
        let inner = Arc::new_cyclic(|this: &Weak<Inner>| {
            let mut router = Router::builder(endpoint)
                .accept(iroh_blobs::ALPN, Gated { gate: gate.clone(), protocol: iroh_blobs::BlobsProtocol::new(&blobs, None) })
                .accept(iroh_gossip::ALPN, Gated { gate: gate.clone(), protocol: gossip })
                .accept(iroh_docs::ALPN, Gated { gate: gate.clone(), protocol: docs.clone() })
                .accept(loro_sync::ALPN, Gated { gate: gate.clone(), protocol: loro.clone() })
                .accept(ADMIT_ALPN, door);
            for service in &services {
                let served = Served { service: service.clone(), link: Link { inner: this.clone() } };
                router = router.accept(service.alpn(), Gated { gate: gate.clone(), protocol: served });
            }
            Inner {
                directory,
                _lock: lock,
                router: router.spawn(),
                blobs,
                docs,
                author,
                group: tokio::sync::Mutex::new(Group { file, doc: None, events: None, loro: None }),
                gate,
                changes: watch::channel(0).0,
                #[cfg(test)]
                legacy,
                #[cfg(test)]
                docs_only,
                loro,
                docs_dialing: AtomicBool::new(true),
                invites,
                services,
                this: this.clone(),
                missing_download: tokio::sync::Mutex::new(()),
                tag_changes: AtomicU64::new(1),
                parsed_tags: StdMutex::new(HashMap::new()),
                state_changes: AtomicU64::new(1),
                parsed_states: StdMutex::new(HashMap::new()),
            }
        });
        let sync = Self { watchers: watch_network(&inner, foreground, reconcile_interval), inner };
        #[cfg(test)]
        if let Network::Loopback(lookup) | Network::BeforeAdmission(lookup) | Network::DocsOnly(lookup) = network {
            lookup.add_endpoint_info(sync.loopback_addr());
        }
        let reopened = {
            let mut group = sync.inner.group.lock().await;
            match group.file.namespace.as_deref().map(NamespaceId::from_str) {
                Some(Ok(namespace)) => sync.inner.reopen(&mut group, namespace).await,
                Some(Err(error)) => Err(failed(format!("peer-sync/sync.json: {error}"))),
                None => Ok(()),
            }
        };
        if let Err(error) = reopened {
            sync.shutdown().await;
            return Err(error);
        }
        sync.inner.services_online();
        Ok(sync)
    }

    /// Closes the stores and the endpoint and releases the folder.
    pub async fn shutdown(self) {
        for watcher in &self.watchers {
            watcher.abort();
        }
        let inner = &self.inner;
        for service in &inner.services {
            service.online(None);
        }
        {
            let mut group = inner.group.lock().await;
            if let Some(events) = group.events.take() {
                events.abort();
            }
            inner.close_loro(&mut group);
        }
        inner.router.shutdown().await.ok();
        inner.blobs.shutdown().await.ok();
    }

    pub async fn status(&self) -> Status {
        let group = self.inner.group.lock().await;
        Status {
            endpoint_id: self.inner.endpoint().id().to_string(),
            namespace: group.doc.as_ref().map(|doc| doc.id().to_string()),
            paused: group.file.paused,
        }
    }

    /// Counts the remote changes that became readable; read [`PeerSync::snapshot`] when it
    /// moves.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.inner.changes.subscribe()
    }

    /// Monotonic counter bumped whenever remote tag / tag-epoch entries may have changed.
    pub fn tag_changes(&self) -> u64 {
        self.inner.tag_changes.load(Ordering::Acquire)
    }

    /// Monotonic counter bumped whenever remote `v1/state/*` entries may have changed (MS-509).
    pub fn state_changes(&self) -> u64 {
        self.inner.state_changes.load(Ordering::Acquire)
    }

    /// Starts a new group with this device in it, carrying over what the current group holds
    /// (trusted senders, settings and account records, at their times; no credential keys or
    /// sealed credentials, which belong to the old group's devices), and leaves the current one:
    /// devices that were in it are no longer reached or admitted (pair them again). Returns the group's id.
    pub async fn create_group(&self) -> Result<String> {
        let inner = &self.inner;
        let mut group = inner.group.lock().await;
        let carried = match &group.doc {
            Some(doc) => Some(inner.read(doc).await?),
            None => None,
        };
        let doc = inner.docs.create().await.map_err(failed)?;
        let namespace = doc.id();
        if let Some(carried) = carried {
            for (address, trusted) in carried.trusted {
                let value = TrustedValue { trusted: trusted.value, at: trusted.at };
                inner.put(&doc, format!("{TRUSTED}{address}"), &value).await?;
            }
            for (key, setting) in carried.settings {
                let value = SettingValue { value: setting.value, at: setting.at };
                inner.put(&doc, format!("{SETTING}{key}"), &value).await?;
            }
            for (id, account) in carried.accounts {
                let value = AccountValue { record: account.value, at: account.at };
                inner.put(&doc, format!("{ACCOUNT}{id}"), &value).await?;
            }
            let tag_epoch = carried.tag_epoch.unwrap_or(0);
            if let Some(epoch) = carried.tag_epoch {
                inner.put(&doc, TAG_EPOCH.to_string(), &TagEpochValue { at: epoch }).await?;
            }
            for (key, tag) in carried.tags {
                if tag.at > tag_epoch {
                    let value = TagValue { key: key.clone(), tag: tag.value, at: tag.at };
                    inner.put(&doc, tag_entry_key(&key), &value).await?;
                }
            }
            for (domain, entries) in carried.states {
                for (key, stamped) in entries {
                    let value = StateValue { domain: domain.clone(), key: key.clone(), value: stamped.value, at: stamped.at };
                    inner.put(&doc, state_entry_key(&domain, &key), &value).await?;
                }
            }
        }
        if !inner.legacy() {
            let me = inner.endpoint().id();
            inner.admit(&doc, me, me, false).await?;
        }
        group.file.admission = !inner.legacy();
        let events = doc.subscribe().await.map_err(failed)?;
        inner.replace(&mut group, doc, events).await?;
        if !group.file.paused {
            let doc = group.doc.as_ref().expect("just set");
            doc.start_sync(Vec::new()).await.map_err(failed)?;
        }
        drop(group);
        inner.services_online();
        Ok(namespace.to_string())
    }

    /// A one-time pairing code for another device (MS-376): this device's address, the group's
    /// id and a secret this device redeems once within [`crate::sync_invite::LIFETIME`]; with
    /// when it expires, Unix ms. It holds no group key.
    pub async fn invite(&self) -> Result<(String, u64)> {
        let group = self.inner.group.lock().await;
        let doc = group.doc.as_ref().ok_or(PeerSyncError::NoGroup)?;
        let endpoint = self.inner.endpoint();
        if !endpoint.addr().relay_urls().any(|_| true) {
            tokio::time::timeout(ONLINE_WAIT, endpoint.online()).await.ok();
        }
        let (secret, expires) = self.inner.invites.issue().map_err(failed)?;
        let code = crate::sync_invite::Code::new(endpoint.addr(), &doc.id().to_string(), &secret);
        Ok((code.to_string(), expires))
    }

    /// How many pairing codes this device issued are still redeemable.
    pub fn open_invites(&self) -> usize {
        self.inner.invites.open()
    }

    /// Joins the group of pairing `code` ([`PeerSync::invite`], MS-376), resuming sync if paused:
    /// asks the device that made it, at its door, to admit this device and hand over the group,
    /// then syncs with it. The group this device was in, if another, is deleted from it. A device
    /// of the code's group asks the door too: another device may have removed it (MS-396) without
    /// it hearing so, and the door admits it anew.
    pub async fn join(&self, code: &str) -> Result<()> {
        let code: Code = code.parse().map_err(PeerSyncError::Failed)?;
        let secret = code.secret().ok_or_else(|| failed("Not a Mailstream pairing code."))?;
        let inner = &self.inner;
        {
            let mut group = inner.group.lock().await;
            if group.file.paused {
                group.file.paused = false;
                group.file.write(&inner.directory)?;
            }
        }
        let request = AdmitRequest::Invite { secret: hex(&secret) };
        let ticket = tokio::time::timeout(ADMIT_WAIT, ask(inner.endpoint(), code.issuer.clone(), &request))
            .await
            .map_err(|_| failed("The device that made this pairing code didn't answer; it must be running and online."))??;
        let ticket = DocTicket::from_str(&ticket).map_err(failed)?;
        inner.import(ticket, code.issuer.id).await
    }

    /// The group id named by pairing `code`, validated without joining it.
    pub fn code_namespace(code: &str) -> Result<String> {
        code.parse::<Code>().map(|code| code.namespace).map_err(PeerSyncError::Failed)
    }

    /// A ticket as devices from before MS-376 shared it: the group's write key and this device's
    /// addresses.
    #[cfg(test)]
    pub(crate) async fn legacy_ticket(&self) -> Result<String> {
        let group = self.inner.group.lock().await;
        let doc = group.doc.as_ref().ok_or(PeerSyncError::NoGroup)?;
        Ok(share(doc).await?.to_string())
    }

    /// Joins with a ticket from [`PeerSync::legacy_ticket`], as devices did before MS-376.
    #[cfg(test)]
    pub(crate) async fn join_legacy(&self, ticket: &str) -> Result<()> {
        let ticket = DocTicket::from_str(ticket).map_err(failed)?;
        let by = ticket.nodes.first().map(|node| node.id).ok_or_else(|| failed("A ticket names no device."))?;
        self.inner.import(ticket, by).await
    }

    /// Reads the group and endpoint id in `support_directory/peer-sync` without opening sync:
    /// opening binds an iroh endpoint, which reaches number 0's relays and publishes this
    /// device's address, so the engine opens sync only while it syncs a group (MS-370).
    pub fn stored(support_directory: &Path) -> Result<Stored> {
        let directory = support_directory.join(FOLDER);
        let file = SyncFile::read(&directory)?;
        let endpoint_id = read_secret_key(&directory)?.map(|key| key.public().to_string());
        Ok(Stored { endpoint_id, namespace: file.namespace, paused: file.paused })
    }

    /// Reads this device's persisted endpoint id without opening sync or reading `sync.json`.
    pub fn stored_endpoint_id(support_directory: &Path) -> Option<String> {
        let directory = support_directory.join(FOLDER);
        read_secret_key(&directory).ok().flatten().map(|key| key.public().to_string())
    }

    /// Whether another process has sync open on `support_directory`; asks the lock only, so
    /// call it while this process hasn't opened sync there.
    pub fn busy(support_directory: &Path) -> bool {
        File::options()
            .write(true)
            .open(support_directory.join(FOLDER).join("lock"))
            .is_ok_and(|lock| matches!(lock.try_lock(), Err(TryLockError::WouldBlock)))
    }

    /// Stops syncing until [`PeerSync::resume`], also after a restart. Writes still go to this
    /// replica and reach the group on resuming.
    pub async fn pause(&self) -> Result<()> {
        let mut group = self.inner.group.lock().await;
        if let Some(doc) = &group.doc {
            doc.leave().await.map_err(failed)?;
        }
        self.inner.loro.set_serving(false);
        if let Some(loro) = &group.loro {
            loro.sync.shutdown();
        }
        group.file.paused = true;
        group.file.write(&self.inner.directory)
    }

    pub async fn resume(&self) -> Result<()> {
        let mut group = self.inner.group.lock().await;
        group.file.paused = false;
        group.file.write(&self.inner.directory)?;
        self.inner.loro.set_serving(group.loro.is_some());
        drop(group);
        self.inner.realign().await;
        Ok(())
    }

    /// Tells iroh the network changed and reconciles with every known device now. Sync does this
    /// itself after a network change or a wake.
    pub async fn realign(&self) {
        self.inner.realign().await;
    }

    /// The group's state.
    pub async fn snapshot(&self) -> Result<Snapshot> {
        let group = self.inner.group.lock().await;
        let doc = group.doc.as_ref().ok_or(PeerSyncError::NoGroup)?;
        self.inner.read(doc).await
    }

    /// The group's non-tag state (settings, accounts, devices, admissions, push, cloud),
    /// skipping `v1/tag/*` blobs so status and settings/account reconciles stay O(1) in tag count.
    pub async fn core_snapshot(&self) -> Result<Snapshot> {
        let group = self.inner.group.lock().await;
        let doc = group.doc.as_ref().ok_or(PeerSyncError::NoGroup)?;
        self.inner.read_core(doc).await
    }

    /// Only the group's tags and retag epoch (`v1/tag/*` and `v1/tag-epoch`).
    pub async fn tags_snapshot(&self) -> Result<TagsSnapshot> {
        let group = self.inner.group.lock().await;
        let doc = group.doc.as_ref().ok_or(PeerSyncError::NoGroup)?;
        self.inner.read_tags(doc).await
    }

    /// Only the group's unified user-state entries (`v1/state/*`, MS-509).
    pub async fn states_snapshot(&self) -> Result<StatesSnapshot> {
        let group = self.inner.group.lock().await;
        let doc = group.doc.as_ref().ok_or(PeerSyncError::NoGroup)?;
        self.inner.read_states(doc).await
    }

    /// Records `address` (any case) as trusted or not at `at` (Unix ms); `false` when the group
    /// already holds a value from `at` or later, which stays.
    pub async fn set_trusted(&self, address: &str, trusted: bool, at: u64) -> Result<bool> {
        let key = format!("{TRUSTED}{}", address.trim().to_lowercase());
        self.set(key, &TrustedValue { trusted, at }, at).await
    }

    /// Records setting `key` as `value` at `at` (Unix ms); `false` when the group already holds
    /// a value from `at` or later, which stays.
    pub async fn set_setting(&self, key: &str, value: Value, at: u64) -> Result<bool> {
        self.set(format!("{SETTING}{key}"), &SettingValue { value, at }, at).await
    }

    /// Records account `id`'s record (`None`: removed) at `at` (Unix ms); `false` when the group
    /// already holds a value from `at` or later, which stays.
    pub async fn set_account(&self, id: &str, record: Option<Value>, at: u64) -> Result<bool> {
        self.set(format!("{ACCOUNT}{id}"), &AccountValue { record, at }, at).await
    }

    /// Announces `key` as this device's credential key, signed with its endpoint key; `false`
    /// when the group already holds it.
    pub async fn announce_device_key(&self, key: &[u8; 32]) -> Result<bool> {
        let inner = &self.inner;
        let secret = inner.endpoint().secret_key().clone();
        let entry = format!("{DEVICE_KEY}{}", secret.public());
        let group = inner.group.lock().await;
        let doc = group.doc.as_ref().ok_or(PeerSyncError::NoGroup)?;
        let current = inner.collect(doc, Select::Exact(&entry)).await?;
        let mut latest = 0;
        for found in &current {
            if let Some(Record::DeviceKey(announced)) = &found.record {
                if announced.key == hex(key) {
                    return Ok(false);
                }
                latest = latest.max(announced.at);
            }
        }
        let announced = DeviceKey::signed(&secret, key, now_ms().max(latest + 1));
        inner.put(doc, entry, &announced).await?;
        Ok(true)
    }

    /// Records `credential` for `recipient` (an endpoint id) and `account`; `false` when the
    /// group already holds one sealed at `credential.at` or later, which stays.
    pub async fn set_credential(&self, recipient: &str, account: &str, credential: &SealedCredential) -> Result<bool> {
        self.set(format!("{CREDENTIAL}{recipient}/{account}"), credential, credential.at).await
    }

    async fn set(&self, key: String, value: &impl Serialize, at: u64) -> Result<bool> {
        let inner = &self.inner;
        let group = inner.group.lock().await;
        let doc = group.doc.as_ref().ok_or(PeerSyncError::NoGroup)?;
        let current = inner.collect(doc, Select::Exact(&key)).await?;
        if current.iter().any(|found| found.record.as_ref().is_some_and(|record| record.at() >= at)) {
            return Ok(false);
        }
        inner.put(doc, key, value).await?;
        Ok(true)
    }

    /// Records drop key `sealed` for `recipient` (an endpoint id); `false` when the group already
    /// holds one sealed at `sealed.at` or later, which stays.
    pub async fn set_drop_key(&self, recipient: &str, sealed: &SealedDropKey) -> Result<bool> {
        self.set(format!("{DROP_KEY}{recipient}"), sealed, sealed.at).await
    }

    /// Records the group's Cloudflare fallback setting (MS-419); `false` when the group already
    /// holds one from `config.at` or later, which stays.
    pub async fn set_cloud(&self, config: &CloudConfig) -> Result<bool> {
        self.set(CLOUD.to_string(), config, config.at).await
    }

    /// Records sealed push config for `recipient` (an endpoint id); `false` when the group already
    /// holds one from `config.at` or later, which stays (MS-444).
    pub async fn set_push_config(&self, recipient: &str, config: &SealedPushConfig) -> Result<bool> {
        self.set(format!("{PUSH_CONFIG}{recipient}"), config, config.at).await
    }

    /// Records shared push registration metadata for `account`; `false` when the group already
    /// holds one from `registration.at` or later, which stays (MS-444).
    pub async fn set_push_registration(&self, account: &str, registration: &PushRegistration) -> Result<bool> {
        self.set(format!("{PUSH_REG}{account}"), registration, registration.at).await
    }

    /// Records conversation tag `key` (`None`: tombstone) at `at` (Unix ms); `false` when the
    /// group already holds an entry from `at` or later, which stays (MS-503).
    pub async fn set_tag(&self, key: &str, tag: Option<SyncedTag>, at: u64) -> Result<bool> {
        let doc_key = tag_entry_key(key);
        self.set(doc_key, &TagValue { key: key.to_string(), tag, at }, at).await
    }

    /// Batch-records multiple conversation tags under one group lock; returns keys written.
    pub async fn set_tags(&self, writes: Vec<(String, Option<SyncedTag>, u64)>) -> Result<Vec<String>> {
        if writes.is_empty() {
            return Ok(Vec::new());
        }
        let inner = &self.inner;
        let group = inner.group.lock().await;
        let doc = group.doc.as_ref().ok_or(PeerSyncError::NoGroup)?;
        let mut written = Vec::new();
        for (key, tag, at) in writes {
            let doc_key = tag_entry_key(&key);
            let current = inner.collect(doc, Select::Exact(&doc_key)).await?;
            if current.iter().any(|found| found.record.as_ref().is_some_and(|record| record.at() >= at)) {
                continue;
            }
            inner.put(doc, doc_key, &TagValue { key: key.clone(), tag, at }).await?;
            written.push(key);
        }
        Ok(written)
    }

    /// Records the group-wide `mail.retag` clear epoch `at` (Unix ms); `false` when the group
    /// already holds an epoch from `at` or later (MS-503).
    pub async fn set_tag_epoch(&self, at: u64) -> Result<bool> {
        self.set(TAG_EPOCH.to_string(), &TagEpochValue { at }, at).await
    }

    /// Records one unified user-state entry (`None`: tombstone) under `v1/state/<domain>/<hash>`
    /// at `at` (Unix ms); `false` when the group already holds an entry from `at` or later (MS-509).
    pub async fn set_state(&self, domain: &str, key: &str, value: Option<Value>, at: u64) -> Result<bool> {
        let doc_key = state_entry_key(domain, key);
        self.set(doc_key, &StateValue { domain: domain.to_string(), key: key.to_string(), value, at }, at).await
    }

    /// Batch-records multiple unified user-state entries under one group lock; returns `(domain, key)`
    /// pairs that were written (MS-509).
    pub async fn set_states(&self, writes: Vec<(String, String, Option<Value>, u64)>) -> Result<Vec<(String, String)>> {
        if writes.is_empty() {
            return Ok(Vec::new());
        }
        let inner = &self.inner;
        let group = inner.group.lock().await;
        let doc = group.doc.as_ref().ok_or(PeerSyncError::NoGroup)?;
        let mut written = Vec::new();
        for (domain, key, value, at) in writes {
            let doc_key = state_entry_key(&domain, &key);
            let current = inner.collect(doc, Select::Exact(&doc_key)).await?;
            if current.iter().any(|found| found.record.as_ref().is_some_and(|record| record.at() >= at)) {
                continue;
            }
            inner.put(doc, doc_key, &StateValue { domain: domain.clone(), key: key.clone(), value, at }).await?;
            written.push((domain, key));
        }
        Ok(written)
    }

    /// Removes device `id` (an endpoint id) from the group (MS-396): records its removal, so
    /// every device that reads it lets it in no more and ends its connections. The engine then
    /// withdraws the credentials sealed to it and makes the cloud drop a new key it never gets
    /// (`account_sync.rs`). This device can't remove itself.
    pub async fn remove_device(&self, id: &str) -> Result<()> {
        let inner = &self.inner;
        let me = inner.endpoint().id();
        let group = inner.group.lock().await;
        let doc = group.doc.as_ref().ok_or(PeerSyncError::NoGroup)?;
        let snapshot = inner.read_core(doc).await?;
        let device = EndpointId::from_str(id.trim())
            .ok()
            .filter(|device| snapshot.admitted.contains_key(&device.to_string()) || snapshot.devices.contains_key(&device.to_string()))
            .ok_or_else(|| failed(format!("No device {} in this sync group.", id.trim())))?;
        if device == me {
            return Err(failed("This is this device: turn device sync off here, or reset the group, instead."));
        }
        if snapshot.removed.contains_key(&device.to_string()) {
            return Ok(());
        }
        inner.admit(doc, device, me, true).await?;
        inner.gate.load(doc).await;
        if !group.file.paused {
            // The other devices hear of it now, not at their next reconciliation.
            let peers = inner.peers(doc).await;
            inner.dial_loro(&peers);
            inner.sync_docs(doc, peers).await?;
        }
        Ok(())
    }

    /// What the cloud drop derives its keys from (MS-374): the group's write key, which every
    /// device of the group holds (a ticket hands it over), and once a device was removed, the
    /// drop key the engine opened for the latest removal (MS-396, `account_sync.rs`). `None`
    /// outside a group or while paused (iroh-docs starts syncing a document it shares).
    pub async fn drop_secret(&self, drop_key: Option<&[u8; 32]>) -> Result<Option<[u8; 32]>> {
        let group = self.inner.group.lock().await;
        let Some(doc) = group.doc.as_ref().filter(|_| !group.file.paused) else { return Ok(None) };
        let Some(secret) = write_secret(doc).await? else { return Ok(None) };
        Ok(Some(match drop_key {
            Some(key) => blake3::derive_key(DROP_SECRET_CONTEXT, &[secret.to_bytes().as_slice(), key].concat()),
            None => secret.to_bytes(),
        }))
    }

    /// Writes what `incoming` (another device's state, as the cloud drop carried it) holds that
    /// is newer than this replica's, each value at its own time, as syncing with that device
    /// would have; this device's own description stays. Admissions and `pending` are ignored:
    /// admissions cross only between admitted devices. Returns whether anything was written.
    pub async fn merge(&self, incoming: &Snapshot) -> Result<bool> {
        let inner = &self.inner;
        let group = inner.group.lock().await;
        let doc = group.doc.as_ref().ok_or(PeerSyncError::NoGroup)?;
        let current = inner.read(doc).await?;
        let newer = |at: u64, have: Option<u64>| have.is_none_or(|have| at > have);
        let mut wrote = false;
        for (address, trusted) in &incoming.trusted {
            if newer(trusted.at, current.trusted.get(address).map(|have| have.at)) {
                let value = TrustedValue { trusted: trusted.value, at: trusted.at };
                inner.put(doc, format!("{TRUSTED}{address}"), &value).await?;
                wrote = true;
            }
        }
        for (key, setting) in &incoming.settings {
            if newer(setting.at, current.settings.get(key).map(|have| have.at)) {
                let value = SettingValue { value: setting.value.clone(), at: setting.at };
                inner.put(doc, format!("{SETTING}{key}"), &value).await?;
                wrote = true;
            }
        }
        let me = inner.endpoint().id().to_string();
        for (id, device) in incoming.devices.iter().filter(|(id, _)| **id != me) {
            if newer(device.last_seen, current.devices.get(id).map(|have| have.last_seen)) {
                inner.put(doc, format!("{DEVICE}{id}"), device).await?;
                wrote = true;
            }
        }
        for (id, account) in &incoming.accounts {
            if newer(account.at, current.accounts.get(id).map(|have| have.at)) {
                let value = AccountValue { record: account.value.clone(), at: account.at };
                inner.put(doc, format!("{ACCOUNT}{id}"), &value).await?;
                wrote = true;
            }
        }
        for (id, key) in incoming.device_keys.iter().filter(|(id, _)| **id != me) {
            if key.verified(id).is_some() && newer(key.at, current.device_keys.get(id).map(|have| have.at)) {
                inner.put(doc, format!("{DEVICE_KEY}{id}"), key).await?;
                wrote = true;
            }
        }
        for (slot, credential) in &incoming.credentials {
            if newer(credential.at, current.credentials.get(slot).map(|have| have.at)) {
                inner.put(doc, format!("{CREDENTIAL}{slot}"), credential).await?;
                wrote = true;
            }
        }
        if let Some(cloud) = &incoming.cloud
            && newer(cloud.at, current.cloud.as_ref().map(|have| have.at))
        {
            inner.put(doc, CLOUD.to_string(), cloud).await?;
            wrote = true;
        }
        for (recipient, config) in &incoming.push_configs {
            if newer(config.at, current.push_configs.get(recipient).map(|have| have.at)) {
                inner.put(doc, format!("{PUSH_CONFIG}{recipient}"), config).await?;
                wrote = true;
            }
        }
        for (account, registration) in &incoming.push_registrations {
            if newer(registration.at, current.push_registrations.get(account).map(|have| have.at)) {
                inner.put(doc, format!("{PUSH_REG}{account}"), registration).await?;
                wrote = true;
            }
        }
        let mut tag_wrote = false;
        if let Some(epoch) = incoming.tag_epoch
            && newer(epoch, current.tag_epoch)
        {
            inner.put(doc, TAG_EPOCH.to_string(), &TagEpochValue { at: epoch }).await?;
            wrote = true;
            tag_wrote = true;
        }
        let effective_epoch = current.tag_epoch.max(incoming.tag_epoch).unwrap_or(0);
        for (key, tag) in &incoming.tags {
            if tag.at > effective_epoch && newer(tag.at, current.tags.get(key).map(|have| have.at)) {
                let value = TagValue { key: key.clone(), tag: tag.value.clone(), at: tag.at };
                inner.put(doc, tag_entry_key(key), &value).await?;
                wrote = true;
                tag_wrote = true;
            }
        }
        if tag_wrote {
            inner.tag_changes.fetch_add(1, Ordering::Release);
        }
        let mut state_wrote = false;
        for (domain, entries) in &incoming.states {
            for (key, stamped) in entries {
                let have = current.states.get(domain).and_then(|map| map.get(key)).map(|have| have.at);
                if newer(stamped.at, have) {
                    let value = StateValue {
                        domain: domain.clone(),
                        key: key.clone(),
                        value: stamped.value.clone(),
                        at: stamped.at,
                    };
                    inner.put(doc, state_entry_key(domain, key), &value).await?;
                    wrote = true;
                    state_wrote = true;
                }
            }
        }
        if state_wrote {
            inner.state_changes.fetch_add(1, Ordering::Release);
        }
        Ok(wrote)
    }

    /// Where the loopback endpoint listens, for the tests' shared lookup.
    #[cfg(test)]
    pub(crate) fn loopback_addr(&self) -> EndpointAddr {
        let endpoint = self.inner.endpoint();
        endpoint.bound_sockets().into_iter().fold(EndpointAddr::new(endpoint.id()), EndpointAddr::with_ip_addr)
    }

    /// The endpoint, for the tests' devices that dial whatever they like.
    #[cfg(test)]
    pub(crate) fn endpoint(&self) -> Endpoint {
        self.inner.endpoint().clone()
    }

    /// Why the group's Loro replica couldn't be saved, until it can (MS-530).
    pub fn store_problem(&self) -> Option<String> {
        self.inner.loro.current().and_then(|sync| sync.replica().save_problem())
    }

    /// Whether this device dials the group's devices over iroh-docs (MS-530).
    #[cfg(test)]
    pub(crate) fn docs_dialing(&self) -> bool {
        self.inner.docs_dialing.load(Ordering::Acquire)
    }

    /// The Loro replica's entries under `prefix` (MS-530); empty without one.
    #[cfg(test)]
    pub(crate) fn loro_entries(&self, prefix: &str) -> Vec<LoroEntry> {
        self.inner.loro.current().map(|sync| sync.replica().entries(prefix)).unwrap_or_default()
    }

    /// Lets this device dial, and serve, any device, as a device modified to ignore its own
    /// gate would ([`GateHooks`]): the tests' strangers and removed devices, which only the
    /// group's devices' gates may stop.
    #[cfg(test)]
    pub(crate) fn dial_anyone(&self) {
        self.inner.gate.state.write().expect("gate lock").open = true;
    }

    /// Syncs group `namespace` read-only with `peers`, as a device that knows only the group's
    /// id would (shown in settings and `sync status`): the tests' stranger.
    #[cfg(test)]
    pub(crate) async fn watch(&self, namespace: &str, peers: Vec<EndpointAddr>) -> Result<()> {
        let namespace = NamespaceId::from_str(namespace).map_err(failed)?;
        let inner = &self.inner;
        let mut group = inner.group.lock().await;
        self.dial_anyone();
        let doc = inner.docs.import_namespace(Capability::Read(namespace)).await.map_err(failed)?;
        let events = doc.subscribe().await.map_err(failed)?;
        doc.start_sync(peers).await.map_err(failed)?;
        group.events = Some(follow(events, inner.changes.clone(), inner.gate.clone(), doc.clone(), inner.this.clone()));
        group.doc = Some(doc);
        Ok(())
    }

}

impl Drop for PeerSync {
    fn drop(&mut self) {
        for watcher in &self.watchers {
            watcher.abort();
        }
    }
}

impl Inner {
    fn endpoint(&self) -> &Endpoint {
        self.router.endpoint()
    }

    fn blob_store(&self) -> &BlobStore {
        &self.blobs
    }

    /// `doc`'s Loro replica, while it is the group's.
    fn replica(&self, doc: &Doc) -> Option<Arc<Replica>> {
        self.loro.replica_for(&doc.id().to_string())
    }

    /// Dials `peers` over Loro too, while syncing.
    fn dial_loro(&self, peers: &[EndpointAddr]) {
        if self.loro.serving()
            && let Some(sync) = self.loro.current()
        {
            sync.dial(peers.iter().cloned());
        }
    }

    /// Whether some device among `peers` still needs iroh-docs: it speaks no `loro/1` (MS-529,
    /// MS-530), or hasn't described itself yet; always while this device has no Loro replica.
    async fn docs_needed(&self, doc: &Doc, peers: &[EndpointAddr]) -> bool {
        if self.replica(doc).is_none() {
            return true;
        }
        let Ok(found) = self.collect(doc, Select::Prefix(DEVICE)).await else { return true };
        let mut newest: HashMap<String, (u64, [u8; 32], bool)> = HashMap::new();
        for Found { key, author, record } in found {
            let Some(Record::Device(device)) = record else { continue };
            let speaks = device.protocols.iter().any(|protocol| protocol == LORO);
            let rank = (device.last_seen, author);
            let id = key[DEVICE.len()..].to_string();
            if newest.get(&id).is_none_or(|(at, by, _)| rank > (*at, *by)) {
                newest.insert(id, (rank.0, rank.1, speaks));
            }
        }
        peers.iter().any(|peer| !newest.get(&peer.id.to_string()).is_some_and(|(_, _, speaks)| *speaks))
    }

    /// Syncs `doc` over iroh-docs with `peers` while one of them needs it ([`Inner::docs_needed`]).
    /// Once every one speaks Loro, iroh-docs stays open without dialing anyone: a device from
    /// before Loro still reaches this one and syncs, and nothing crosses twice between the others
    /// (MS-530). A device that needs it again turns dialing back on at the next reconciliation.
    async fn sync_docs(&self, doc: &Doc, peers: Vec<EndpointAddr>) -> Result<()> {
        let needed = self.docs_needed(doc, &peers).await;
        let was = self.docs_dialing.swap(needed, Ordering::AcqRel);
        if needed {
            doc.start_sync(peers).await.map_err(failed)
        } else if was {
            doc.leave().await.ok();
            doc.start_sync(Vec::new()).await.map_err(failed)
        } else {
            Ok(())
        }
    }

    /// The sync protocols this device writes into its record (MS-529).
    fn protocols(&self) -> Vec<String> {
        #[cfg(test)]
        if self.docs_only {
            return vec!["docs/1".to_string()];
        }
        PROTOCOLS.iter().map(|protocol| protocol.to_string()).collect()
    }

    /// Opens `doc`'s Loro replica beside it (MS-530) and serves it unless sync is paused. The
    /// first time, it takes in every value iroh-docs holds, each under the author that wrote it
    /// there, so the group's state is whole in Loro from the start; devices that do this at once
    /// write the same values under the same keys, which merge into one.
    async fn open_loro(&self, group: &mut Group, doc: &Doc) -> Result<()> {
        #[cfg(test)]
        if self.docs_only {
            return Ok(());
        }
        self.close_loro(group);
        let namespace = doc.id().to_string();
        let first = !LoroGroup::exists(&self.directory, &namespace);
        let me = self.endpoint().id();
        let store = LoroGroup::open(&self.directory, &namespace, loro_store::peer_id(me.as_bytes())).map_err(failed)?;
        let replica = Replica::new(store, namespace);
        if first {
            let copied: Vec<LoroEntry> = gather(self.blob_store(), doc, Select::Prefix(PREFIX), None, &|_, _| Want::Value)
                .await?
                .into_iter()
                .filter_map(|raw| Some(LoroEntry { key: raw.key, author: hex(&raw.author), value: raw.value? }))
                .collect();
            if !copied.is_empty() {
                replica.put_many(&copied).map_err(failed)?;
            }
            replica.save_now().map_err(failed)?;
        }
        let sync = LoroSync::new(replica.clone(), self.endpoint().clone());
        let tasks = vec![replica.spawn_saver(), follow_loro(replica.imports(), self.this.clone(), doc.clone())];
        group.loro = Some(LoroState { sync: sync.clone(), tasks });
        self.loro.set(Some(sync));
        self.loro.set_serving(!group.file.paused);
        Ok(())
    }

    /// Saves and closes the group's Loro replica, if open.
    fn close_loro(&self, group: &mut Group) {
        self.loro.set_serving(false);
        self.loro.set(None);
        if let Some(loro) = group.loro.take() {
            let _ = loro.sync.replica().save_now();
        }
    }

    /// Opens the group `sync.json` names, rejoining it unless paused. A group from before MS-380
    /// gets its devices admitted: every device it lists, once.
    async fn reopen(&self, group: &mut Group, namespace: NamespaceId) -> Result<()> {
        let Some(doc) = self.docs.open(namespace).await.map_err(failed)? else {
            return Ok(());
        };
        let events = doc.subscribe().await.map_err(failed)?;
        group.events = Some(follow(events, self.changes.clone(), self.gate.clone(), doc.clone(), self.this.clone()));
        self.open_loro(group, &doc).await?;
        self.describe(&doc).await?;
        if !group.file.admission && !self.legacy() {
            let me = self.endpoint().id();
            let loro = self.replica(&doc);
            let admitted = listed(&doc, loro.as_deref(), ADMITTED).await;
            for id in listed(&doc, loro.as_deref(), DEVICE).await.difference(&admitted) {
                self.admit(&doc, *id, me, false).await?;
            }
            group.file.admission = true;
            group.file.write(&self.directory)?;
        }
        self.gate.load(&doc).await;
        if !self.legacy() {
            let mut vouched = group.file.vouched.as_deref().and_then(|s| EndpointId::from_str(s).ok());
            if vouched.is_none() {
                // Fall back to who admitted this device (`v1/admit/<me>.by`), which `import`
                // wrote locally, so devices upgraded from before `sync.json` persisted `vouched`
                // also recover without re-pairing (MS-491).
                let me = self.endpoint().id();
                if let Ok(found) = self.collect(&doc, Select::Exact(&format!("{ADMITTED}{me}"))).await {
                    vouched = found
                        .into_iter()
                        .filter_map(|f| match f.record {
                            Some(Record::Admitted(a)) if !a.removed => Some((a.at, a.by)),
                            _ => None,
                        })
                        .max_by_key(|(at, _)| *at)
                        .and_then(|(_, by)| EndpointId::from_str(&by).ok())
                        .filter(|by| *by != me);
                }
            }
            if let Some(by) = vouched {
                if self.gate.allows(&by) {
                    if group.file.vouched.take().is_some() {
                        group.file.write(&self.directory).ok();
                    }
                } else {
                    self.gate.vouch(doc.id(), by);
                }
            }
        }
        let active_doc = if !group.file.paused {
            let peers = self.peers(&doc).await;
            self.dial_loro(&peers);
            self.sync_docs(&doc, peers).await?;
            Some(doc.clone()).filter(|_| self.docs_dialing.load(Ordering::Acquire))
        } else {
            None
        };
        group.doc = Some(doc);
        self.tag_changes.fetch_add(1, Ordering::Release);
        self.state_changes.fetch_add(1, Ordering::Release);
        if let Some(doc) = active_doc {
            self.spawn_missing_downloads(doc, Vec::new());
        }
        Ok(())
    }

    /// Makes `doc` the group, deleting the previous one, and records it in `sync.json`.
    async fn replace(
        &self,
        group: &mut Group,
        doc: Doc,
        events: impl Stream<Item = std::result::Result<LiveEvent, impl Send + 'static>> + Send + 'static,
    ) -> Result<()> {
        if let Some(events) = group.events.take() {
            events.abort();
            let _ = events.await;
        }
        self.close_loro(group);
        if let Some(previous) = group.doc.take() {
            previous.leave().await.ok();
            let id = previous.id();
            let _ = previous.close().await;
            let _ = self.missing_download.lock().await;
            self.docs.drop_doc(id).await.map_err(failed)?;
            LoroGroup::remove(&self.directory, &id.to_string()).map_err(failed)?;
        }
        group.events = Some(follow(events, self.changes.clone(), self.gate.clone(), doc.clone(), self.this.clone()));
        self.open_loro(group, &doc).await?;
        self.describe(&doc).await?;
        self.gate.load(&doc).await;
        group.file.vouched = None;
        group.file.namespace = Some(doc.id().to_string());
        group.doc = Some(doc);
        self.tag_changes.fetch_add(1, Ordering::Release);
        self.state_changes.fetch_add(1, Ordering::Release);
        group.file.write(&self.directory)
    }

    /// Records this device's name, platform and the time in the group.
    async fn describe(&self, doc: &Doc) -> Result<()> {
        let device = Device {
            name: device_name(),
            platform: std::env::consts::OS.to_string(),
            last_seen: now_ms(),
            version: crate::bundle::short_version(),
            protocols: self.protocols(),
        };
        self.put(doc, format!("{DEVICE}{}", self.endpoint().id()), &device).await
    }

    async fn put(&self, doc: &Doc, key: String, value: &impl Serialize) -> Result<()> {
        let (loro, me) = (self.replica(doc), self.endpoint().id().to_string());
        put(doc, self.author, loro.as_deref().map(|loro| (loro, me.as_str())), key, value).await
    }

    /// Records device `id` as admitted, or `removed`, by device `by`.
    async fn admit(&self, doc: &Doc, id: EndpointId, by: EndpointId, removed: bool) -> Result<()> {
        let (loro, me) = (self.replica(doc), self.endpoint().id().to_string());
        admit(self.blob_store(), doc, self.author, loro.as_deref().map(|loro| (loro, me.as_str())), id, by, removed).await
    }

    /// Whether this is a device from before MS-380 ([`Network::BeforeAdmission`]).
    fn legacy(&self) -> bool {
        #[cfg(test)]
        return self.legacy;
        #[cfg(not(test))]
        false
    }

    async fn realign(&self) {
        self.endpoint().network_change().await;
        let doc = {
            let group = self.group.lock().await;
            let Some(doc) = group.doc.as_ref().filter(|_| !group.file.paused) else { return };
            self.services_online();
            // Failures wait for the next change or wake.
            let peers = self.peers(doc).await;
            self.dial_loro(&peers);
            if self.sync_docs(doc, peers).await.is_ok() {
                self.describe(doc).await.ok();
            }
            doc.clone()
        };
        if self.docs_dialing.load(Ordering::Acquire) {
            self.spawn_missing_downloads(doc, Vec::new());
        }
    }

    /// Lightweight foreground catch-up (MS-505): reconciles with admitted peers and fetches any
    /// missing blobs without resetting active QUIC/relay sockets (`network_change`) or rewriting
    /// `v1/meta/device/`. Skips work when not in a group, paused, or alone in the group.
    async fn reconcile_peers(&self) {
        let doc = {
            let group = self.group.lock().await;
            let Some(doc) = group.doc.as_ref().filter(|_| !group.file.paused) else { return };
            let peers = self.peers(doc).await;
            if peers.is_empty() {
                return;
            }
            self.dial_loro(&peers);
            let _ = self.sync_docs(doc, peers).await;
            doc.clone()
        };
        if self.docs_dialing.load(Ordering::Acquire) {
            self.spawn_missing_downloads(doc, Vec::new());
        }
    }

    /// Tells the services sync is open, now on the current network.
    fn services_online(&self) {
        for service in &self.services {
            service.online(Some(Link { inner: self.this.clone() }));
        }
    }

    /// Makes `ticket`'s group this device's, as device `by` admitted it, and syncs with the
    /// devices it names. Records its own admission, so it syncs before `by`'s record of it
    /// arrives, and lets `by` in, which dials it as soon as it admitted it.
    async fn import(&self, ticket: DocTicket, by: EndpointId) -> Result<()> {
        let DocTicket { capability, nodes } = ticket;
        let mut group = self.group.lock().await;
        let doc = match group.doc.as_ref().filter(|doc| doc.id() == capability.id()) {
            Some(doc) => doc.clone(),
            None => {
                let doc = self.docs.import_namespace(capability).await.map_err(failed)?;
                let events = doc.subscribe().await.map_err(failed)?;
                group.file.admission = !self.legacy();
                self.replace(&mut group, doc.clone(), events).await?;
                doc
            }
        };
        if !self.legacy() {
            let me = self.endpoint().id();
            self.gate.vouch(doc.id(), by);
            self.admit(&doc, me, by, false).await?;
            self.gate.add(doc.id(), me);
            if group.file.vouched.as_deref() != Some(&by.to_string()) {
                group.file.vouched = Some(by.to_string());
                group.file.write(&self.directory)?;
            }
        }
        let mut extra_peers: Vec<EndpointId> = nodes.iter().map(|n| n.id).collect();
        extra_peers.push(by);
        self.dial_loro(&nodes);
        // Joining, it knows nothing of the group's devices yet: dial over both.
        self.docs_dialing.store(true, Ordering::Release);
        doc.start_sync(nodes).await.map_err(failed)?;
        drop(group);
        self.tag_changes.fetch_add(1, Ordering::Release);
        self.state_changes.fetch_add(1, Ordering::Release);
        self.services_online();
        self.spawn_missing_downloads(doc, extra_peers);
        Ok(())
    }

    /// Re-downloads blobs for entries already in `doc` whose content is missing from `blobs`.
    /// `iroh-docs` only queues downloads on `RemoteInsert` and forgets failures across restarts,
    /// leaving `docs.redb` synced (`sent=0 recv=0`) while `read()` hides missing keys as pending
    /// (MS-491). Admissions are fetched first so `gate.load` unlocks the rest of the group.
    fn spawn_missing_downloads(&self, doc: Doc, extra_peers: Vec<EndpointId>) {
        let Some(inner) = self.this.upgrade() else { return };
        tokio::spawn(async move {
            let Ok(_guard) = inner.missing_download.try_lock() else { return };
            let (admit_hashes, other_hashes) = collect_missing_hashes(inner.blob_store(), &doc).await;
            if admit_hashes.is_empty() && other_hashes.is_empty() {
                return;
            }
            let me = inner.endpoint().id();
            let candidate_peers = |inner: &Inner| {
                let mut set = inner.gate.members();
                set.extend(extra_peers.iter().copied());
                set.remove(&me);
                set.into_iter().collect::<Vec<_>>()
            };
            let downloader = inner.blobs.downloader(inner.endpoint());
            let download_batch = |hashes: Vec<Hash>, peers: Vec<EndpointId>| {
                let downloader = downloader.clone();
                async move {
                    if hashes.is_empty() || peers.is_empty() {
                        return false;
                    }
                    let mut any = false;
                    let mut tasks = futures::stream::iter(hashes.into_iter().map(|hash| {
                        let downloader = downloader.clone();
                        let peers = peers.clone();
                        async move {
                            tokio::time::timeout(
                                Duration::from_secs(15),
                                downloader.download(hash, Shuffled::new(peers)),
                            )
                            .await
                            .is_ok_and(|res| res.is_ok())
                        }
                    }))
                    .buffer_unordered(8);
                    while let Some(ok) = tasks.next().await {
                        any |= ok;
                    }
                    any
                }
            };
            if download_batch(admit_hashes, candidate_peers(&inner)).await {
                inner.gate.load(&doc).await;
                inner.changes.send_modify(|count| *count += 1);
            }
            if download_batch(other_hashes, candidate_peers(&inner)).await {
                inner.gate.load(&doc).await;
                inner.tag_changes.fetch_add(1, Ordering::Release);
                inner.state_changes.fetch_add(1, Ordering::Release);
                inner.changes.send_modify(|count| *count += 1);
            }
        });
    }

    /// The other admitted devices of the group, by the descriptions they wrote plus vouched/admitted
    /// gate members; iroh-docs adds the ones it synced with itself.
    async fn peers(&self, doc: &Doc) -> Vec<EndpointAddr> {
        let me = self.endpoint().id();
        let mut devices = listed(doc, self.replica(doc).as_deref(), DEVICE).await;
        devices.extend(self.gate.members());
        devices.into_iter().filter(|id| *id != me && self.gate.allows(id)).map(EndpointAddr::new).collect()
    }

    /// The entries of `query`. Values that aren't the JSON their key calls for are left out.
    async fn collect(&self, doc: &Doc, select: Select<'_>) -> Result<Vec<Found>> {
        collect(self.blob_store(), doc, select, self.replica(doc).as_deref()).await
    }

    async fn read(&self, doc: &Doc) -> Result<Snapshot> {
        let mut snapshot = self.read_core(doc).await?;
        let tags = self.read_tags(doc).await?;
        snapshot.tags = tags.tags;
        snapshot.tag_epoch = tags.tag_epoch;
        snapshot.pending.extend(tags.pending);
        let states = self.read_states(doc).await?;
        snapshot.states = states.entries;
        snapshot.pending.extend(states.pending);
        Ok(snapshot)
    }

    async fn read_core(&self, doc: &Doc) -> Result<Snapshot> {
        let mut snapshot = Snapshot::default();
        let mut newest: BTreeMap<String, ((u64, [u8; 32]), Record)> = BTreeMap::new();
        let loro = self.replica(doc);
        let want = |key: &str, _: &Hash| {
            if key.starts_with(TAG) || key == TAG_EPOCH || key.starts_with(STATE) { Want::Skip } else { Want::Value }
        };
        for raw in gather(self.blob_store(), doc, Select::Prefix(PREFIX), loro.as_deref(), &want).await? {
            let Some(value) = &raw.value else {
                snapshot.pending.insert(raw.key);
                continue;
            };
            let Some(record) = Record::parse(&raw.key, value) else { continue };
            let rank = (record.at(), raw.author);
            if newest.get(&raw.key).is_none_or(|(kept, _)| rank > *kept) {
                newest.insert(raw.key, (rank, record));
            }
        }
        for (key, (_, record)) in newest {
            if snapshot.pending.contains(&key) {
                continue;
            }
            // `Record::parse` checked the prefix.
            match record {
                Record::Trusted(value) => {
                    let stamped = Stamped { value: value.trusted, at: value.at };
                    snapshot.trusted.insert(key[TRUSTED.len()..].to_string(), stamped);
                }
                Record::Setting(value) => {
                    let stamped = Stamped { value: value.value, at: value.at };
                    snapshot.settings.insert(key[SETTING.len()..].to_string(), stamped);
                }
                Record::Device(device) => {
                    snapshot.devices.insert(key[DEVICE.len()..].to_string(), device);
                }
                Record::Admitted(admission) if admission.removed => {
                    snapshot.removed.insert(key[ADMITTED.len()..].to_string(), admission);
                }
                Record::Admitted(admission) => {
                    snapshot.admitted.insert(key[ADMITTED.len()..].to_string(), admission);
                }
                Record::Account(value) => {
                    let stamped = Stamped { value: value.record, at: value.at };
                    snapshot.accounts.insert(key[ACCOUNT.len()..].to_string(), stamped);
                }
                Record::DeviceKey(announced) => {
                    snapshot.device_keys.insert(key[DEVICE_KEY.len()..].to_string(), announced);
                }
                Record::Credential(credential) => {
                    snapshot.credentials.insert(key[CREDENTIAL.len()..].to_string(), credential);
                }
                Record::DropKey(sealed) => {
                    snapshot.drop_keys.insert(key[DROP_KEY.len()..].to_string(), sealed);
                }
                Record::Cloud(config) => {
                    snapshot.cloud = Some(config);
                }
                Record::PushConfig(sealed) => {
                    snapshot.push_configs.insert(key[PUSH_CONFIG.len()..].to_string(), sealed);
                }
                Record::PushReg(registration) => {
                    snapshot.push_registrations.insert(key[PUSH_REG.len()..].to_string(), registration);
                }
                Record::Tag(_) | Record::TagEpoch(_) | Record::State(_) => {}
            }
        }
        Ok(snapshot)
    }

    async fn read_tags(&self, doc: &Doc) -> Result<TagsSnapshot> {
        let mut out = TagsSnapshot::default();
        let mut best_epoch: Option<(u64, [u8; 32])> = None;
        for Found { key, author, record } in self.collect(doc, Select::Exact(TAG_EPOCH)).await? {
            let Some(Record::TagEpoch(epoch)) = record else {
                out.pending.insert(key);
                continue;
            };
            let rank = (epoch.at, author);
            if best_epoch.is_none_or(|kept| rank > kept) {
                best_epoch = Some(rank);
            }
        }
        if !out.pending.contains(TAG_EPOCH)
            && let Some((at, _)) = best_epoch
        {
            out.tag_epoch = Some(at);
        }

        let loro = self.replica(doc);
        let want = |_: &str, hash: &Hash| {
            if self.parsed_tags.lock().expect("tag cache lock").contains_key(hash) { Want::Cached } else { Want::Value }
        };
        let raws = gather(self.blob_store(), doc, Select::Prefix(TAG), loro.as_deref(), &want).await?;
        let mut newest: BTreeMap<String, ((u64, [u8; 32]), TagValue)> = BTreeMap::new();
        let mut seen_hashes = HashSet::new();
        for raw in raws {
            let Some(suffix) = raw.key.strip_prefix(TAG) else { continue };
            seen_hashes.insert(raw.hash);
            let cached = self.parsed_tags.lock().expect("tag cache lock").get(&raw.hash).cloned();
            let value = match cached {
                Some(val) => {
                    if tag_key_hash(&val.key) != suffix {
                        continue;
                    }
                    val
                }
                None => {
                    let Some(data) = &raw.value else {
                        out.pending.insert(raw.key);
                        continue;
                    };
                    let Ok(val) = serde_json::from_slice::<TagValue>(data) else { continue };
                    if tag_key_hash(&val.key) != suffix {
                        continue;
                    }
                    self.parsed_tags.lock().expect("tag cache lock").insert(raw.hash, val.clone());
                    val
                }
            };
            let rank = (value.at, raw.author);
            if newest.get(&raw.key).is_none_or(|(kept, _)| rank > *kept) {
                newest.insert(raw.key, (rank, value));
            }
        }
        self.parsed_tags.lock().expect("tag cache lock").retain(|hash, _| seen_hashes.contains(hash));
        for (doc_key, (_, value)) in newest {
            if out.pending.contains(&doc_key) {
                continue;
            }
            out.tags.insert(value.key, Stamped { value: value.tag, at: value.at });
        }
        Ok(out)
    }

    async fn read_states(&self, doc: &Doc) -> Result<StatesSnapshot> {
        let mut out = StatesSnapshot::default();
        let loro = self.replica(doc);
        let want = |_: &str, hash: &Hash| {
            if self.parsed_states.lock().expect("state cache lock").contains_key(hash) { Want::Cached } else { Want::Value }
        };
        let raws = gather(self.blob_store(), doc, Select::Prefix(STATE), loro.as_deref(), &want).await?;
        let mut newest: BTreeMap<String, ((u64, [u8; 32]), StateValue)> = BTreeMap::new();
        let mut seen_hashes = HashSet::new();
        for raw in raws {
            let Some(rest) = raw.key.strip_prefix(STATE) else { continue };
            let Some((domain, suffix)) = rest.split_once('/') else { continue };
            seen_hashes.insert(raw.hash);
            let cached = self.parsed_states.lock().expect("state cache lock").get(&raw.hash).cloned();
            let value = match cached {
                Some(val) => {
                    if val.domain != domain || state_key_hash(&val.key) != suffix {
                        continue;
                    }
                    val
                }
                None => {
                    let Some(data) = &raw.value else {
                        out.pending.insert(raw.key.clone());
                        continue;
                    };
                    let Ok(val) = serde_json::from_slice::<StateValue>(data) else { continue };
                    if val.domain != domain || state_key_hash(&val.key) != suffix {
                        continue;
                    }
                    self.parsed_states.lock().expect("state cache lock").insert(raw.hash, val.clone());
                    val
                }
            };
            let rank = (value.at, raw.author);
            if newest.get(&raw.key).is_none_or(|(kept, _)| rank > *kept) {
                newest.insert(raw.key, (rank, value));
            }
        }
        self.parsed_states.lock().expect("state cache lock").retain(|hash, _| seen_hashes.contains(hash));
        for (doc_key, (_, value)) in newest {
            if out.pending.contains(&doc_key) {
                continue;
            }
            out.entries
                .entry(value.domain)
                .or_default()
                .insert(value.key, Stamped { value: value.value, at: value.at });
        }
        Ok(out)
    }
}

/// One device's entry for a key: its author's bytes and, once downloaded, its value.
struct Found {
    key: String,
    author: [u8; 32],
    record: Option<Record>,
}

/// An entry's value, as its key calls for.
enum Record {
    Trusted(TrustedValue),
    Setting(SettingValue),
    Device(Device),
    Admitted(Admission),
    Account(AccountValue),
    DeviceKey(DeviceKey),
    Credential(SealedCredential),
    DropKey(SealedDropKey),
    Cloud(CloudConfig),
    PushConfig(SealedPushConfig),
    PushReg(PushRegistration),
    Tag(TagValue),
    TagEpoch(TagEpochValue),
    State(StateValue),
}

impl Record {
    /// `None` for keys outside the scheme, values that aren't the JSON their key calls for and
    /// credential keys whose signature isn't their device's.
    fn parse(key: &str, data: &[u8]) -> Option<Self> {
        if key.starts_with(TRUSTED) {
            serde_json::from_slice(data).ok().map(Self::Trusted)
        } else if key.starts_with(SETTING) {
            serde_json::from_slice(data).ok().map(Self::Setting)
        } else if key.starts_with(DEVICE) {
            serde_json::from_slice(data).ok().map(Self::Device)
        } else if key.starts_with(ADMITTED) {
            serde_json::from_slice(data).ok().map(Self::Admitted)
        } else if key.starts_with(ACCOUNT) {
            serde_json::from_slice(data).ok().map(Self::Account)
        } else if let Some(endpoint_id) = key.strip_prefix(DEVICE_KEY) {
            let announced: DeviceKey = serde_json::from_slice(data).ok()?;
            announced.verified(endpoint_id)?;
            Some(Self::DeviceKey(announced))
        } else if key.starts_with(CREDENTIAL) {
            serde_json::from_slice(data).ok().map(Self::Credential)
        } else if key.starts_with(DROP_KEY) {
            serde_json::from_slice(data).ok().map(Self::DropKey)
        } else if key == CLOUD {
            serde_json::from_slice(data).ok().map(Self::Cloud)
        } else if key.starts_with(PUSH_CONFIG) {
            serde_json::from_slice(data).ok().map(Self::PushConfig)
        } else if key.starts_with(PUSH_REG) {
            serde_json::from_slice(data).ok().map(Self::PushReg)
        } else if let Some(hash) = key.strip_prefix(TAG) {
            let value: TagValue = serde_json::from_slice(data).ok()?;
            (tag_key_hash(&value.key) == hash).then_some(Self::Tag(value))
        } else if key == TAG_EPOCH {
            serde_json::from_slice(data).ok().map(Self::TagEpoch)
        } else if let Some(rest) = key.strip_prefix(STATE) {
            let (domain, hash) = rest.split_once('/')?;
            let value: StateValue = serde_json::from_slice(data).ok()?;
            (value.domain == domain && state_key_hash(&value.key) == hash).then_some(Self::State(value))
        } else {
            None
        }
    }

    /// When it was written, Unix ms.
    fn at(&self) -> u64 {
        match self {
            Self::Trusted(value) => value.at,
            Self::Setting(value) => value.at,
            Self::Device(device) => device.last_seen,
            Self::Admitted(admission) => admission.at,
            Self::Account(value) => value.at,
            Self::DeviceKey(announced) => announced.at,
            Self::Credential(credential) => credential.at,
            Self::DropKey(key) => key.at,
            Self::Cloud(config) => config.at,
            Self::PushConfig(config) => config.at,
            Self::PushReg(registration) => registration.at,
            Self::Tag(value) => value.at,
            Self::TagEpoch(epoch) => epoch.at,
            Self::State(value) => value.at,
        }
    }
}

/// Counts the group's remote changes once readable, and lets in (or shuts out) the devices `doc`
/// admits (or removed) as those entries become readable.
///
/// Never awaits the doc itself: iroh-docs' actor waits on the live actor to take each inserted
/// entry's event, and the live actor on this loop to take it, so a doc read here wedges all
/// three once a large sync fills their channels. The gate reloads in a task of its own instead,
/// once per burst of admissions and downloads, and counts a change after each reload so what
/// follows the changes sees the devices it lets in.
fn follow<E: Send + 'static>(
    events: impl Stream<Item = std::result::Result<LiveEvent, E>> + Send + 'static,
    changes: watch::Sender<u64>,
    gate: Arc<Gate>,
    doc: Doc,
    inner: Weak<Inner>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let reload = Arc::new(Notify::new());
        let loader = tokio::spawn({
            let (reload, doc, changes) = (reload.clone(), doc.clone(), changes.clone());
            async move {
                loop {
                    reload.notified().await;
                    gate.load(&doc).await;
                    changes.send_modify(|count| *count += 1);
                }
            }
        });
        // Aborting `follow` drops this future, and with it the loader.
        let _loader = AbortOnDrop(loader);
        let mut events = pin!(events);
        while let Some(event) = events.next().await {
            let admission = matches!(
                &event,
                Ok(LiveEvent::InsertLocal { entry } | LiveEvent::InsertRemote { entry, .. })
                    if entry.key().starts_with(ADMITTED.as_bytes())
            );
            // A value that finished downloading may be an admission's or a removal's.
            if admission || matches!(event, Ok(LiveEvent::ContentReady { .. })) {
                reload.notify_one();
            }
            if let Ok(
                LiveEvent::InsertRemote { ref entry, content_status: ContentStatus::Complete, .. },
            ) = event
            {
                let key = entry.key();
                if (key.starts_with(TAG.as_bytes()) || key == TAG_EPOCH.as_bytes())
                    && let Some(inner) = inner.upgrade()
                {
                    inner.tag_changes.fetch_add(1, Ordering::Release);
                }
                if key.starts_with(STATE.as_bytes())
                    && let Some(inner) = inner.upgrade()
                {
                    inner.state_changes.fetch_add(1, Ordering::Release);
                }
                changes.send_modify(|count| *count += 1);
            } else if let Ok(LiveEvent::ContentReady { .. }) = event {
                if let Some(inner) = inner.upgrade() {
                    inner.tag_changes.fetch_add(1, Ordering::Release);
                    inner.state_changes.fetch_add(1, Ordering::Release);
                }
                changes.send_modify(|count| *count += 1);
            } else if let Ok(LiveEvent::SyncFinished(sync)) = event
                && sync.result.is_ok()
                && let Some(inner) = inner.upgrade()
            {
                inner.spawn_missing_downloads(doc.clone(), vec![sync.peer]);
            }
        }
    })
}

/// Follows the Loro replica's imports (MS-530) as [`follow`] does iroh-docs' remote changes:
/// counts them, reloads the gate (admissions and removals arrive here too) and dials the devices
/// it now lets in. Runs beside the sync, never inside a session, so nothing waits on a session.
fn follow_loro(mut imports: watch::Receiver<u64>, inner: Weak<Inner>, doc: Doc) -> JoinHandle<()> {
    tokio::spawn(async move {
        while imports.changed().await.is_ok() {
            let Some(inner) = inner.upgrade() else { return };
            inner.gate.load(&doc).await;
            inner.tag_changes.fetch_add(1, Ordering::Release);
            inner.state_changes.fetch_add(1, Ordering::Release);
            inner.changes.send_modify(|count| *count += 1);
            let me = inner.endpoint().id();
            let members: Vec<EndpointAddr> =
                inner.gate.members().into_iter().filter(|id| *id != me).map(EndpointAddr::new).collect();
            inner.dial_loro(&members);
        }
    })
}

/// Aborts its task when dropped.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Realigns after each network change and wake while `inner` lives, and runs a low-frequency
/// foreground peer-sync catch-up (`reconcile_interval`) so peers that slept or hit transient
/// network drops automatically reconnect without spinning in the background (MS-505).
fn watch_network(
    inner: &Arc<Inner>,
    foreground: Option<watch::Receiver<bool>>,
    reconcile_interval: Duration,
) -> Vec<JoinHandle<()>> {
    let weak: Weak<Inner> = Arc::downgrade(inner);
    let fg_changes = foreground.clone();
    let changes = tokio::spawn(async move {
        let Some(mut posts) = ProcessSignal::NETWORK_CHANGE.posts() else { return };
        while posts.next().await {
            if fg_changes.as_ref().is_some_and(|fg| !*fg.borrow()) {
                continue;
            }
            let Some(inner) = weak.upgrade() else { return };
            inner.realign().await;
        }
    });
    let weak = Arc::downgrade(inner);
    let mut fg_wakes = foreground.clone();
    let wakes = tokio::spawn(async move {
        loop {
            if let Some(fg) = fg_wakes.as_mut()
                && !crate::polling::wait_foreground(fg).await
            {
                return;
            }
            tokio::select! {
                () = next_wake(WAKE_CHECK) => {
                    if fg_wakes.as_ref().is_some_and(|fg| !*fg.borrow()) {
                        continue;
                    }
                    let Some(inner) = weak.upgrade() else { return };
                    inner.realign().await;
                }
                res = async {
                    match fg_wakes.as_mut() {
                        Some(fg) => fg.changed().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if res.is_err() {
                        return;
                    }
                }
            }
        }
    });
    let weak = Arc::downgrade(inner);
    let mut fg_reconcile = foreground;
    let reconcile = tokio::spawn(async move {
        loop {
            if let Some(fg) = fg_reconcile.as_mut()
                && !crate::polling::wait_foreground(fg).await
            {
                return;
            }
            tokio::select! {
                () = tokio::time::sleep(reconcile_interval) => {
                    if fg_reconcile.as_ref().is_some_and(|fg| !*fg.borrow()) {
                        continue;
                    }
                    let Some(inner) = weak.upgrade() else { return };
                    inner.reconcile_peers().await;
                }
                res = async {
                    match fg_reconcile.as_mut() {
                        Some(fg) => fg.changed().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if res.is_err() {
                        return;
                    }
                }
            }
        }
    });
    vec![changes, wakes, reconcile]
}

/// Who may sync the group (MS-380): the devices it admitted and didn't remove since (MS-396).
/// Every protocol the group rides on asks it before serving a connection, and ends the
/// connection once it no longer lets the device in ([`Gated`]).
#[derive(Debug)]
struct Gate {
    state: RwLock<GateState>,
    /// Wakes connections waiting to be let in, or watching for their device's removal.
    changed: Notify,
    /// Where the admissions' values are.
    blobs: BlobStore,
    /// The Loro replica, which holds admissions too (MS-530).
    loro: LoroProtocol,
}

#[derive(Debug, Default)]
struct GateState {
    /// The group open now.
    namespace: Option<NamespaceId>,
    admitted: BTreeSet<EndpointId>,
    /// The device that admitted this one at its door ([`Inner::import`]), let in before its own
    /// admission arrives: it dials this one as soon as it admitted it.
    vouched: BTreeSet<EndpointId>,
    /// Devices explicitly removed from the group; `vouch` will not re-admit them on reopen.
    removed: BTreeSet<EndpointId>,
    /// Lets every device in, as before MS-380 ([`Network::BeforeAdmission`]).
    #[cfg(test)]
    open: bool,
}

impl Gate {
    fn new(blobs: BlobStore, loro: LoroProtocol) -> Self {
        Self { state: RwLock::default(), changed: Notify::new(), blobs, loro }
    }

    fn allows(&self, id: &EndpointId) -> bool {
        let state = self.state.read().expect("gate lock");
        #[cfg(test)]
        if state.open {
            return true;
        }
        state.namespace.is_some() && (state.admitted.contains(id) || state.vouched.contains(id))
    }

    /// Whether `id` is let in now or within [`ADMIT_GRACE`]: a device that joins connects while
    /// it asks to be admitted, and a device hears who else was admitted in the same
    /// reconciliation after which they fetch values from it.
    async fn admits(&self, id: &EndpointId) -> bool {
        let admitted = async {
            loop {
                let mut changed = pin!(self.changed.notified());
                changed.as_mut().enable();
                if self.allows(id) {
                    return;
                }
                changed.await;
            }
        };
        tokio::time::timeout(ADMIT_GRACE, admitted).await.is_ok()
    }

    /// Returns once `id` is no longer let in.
    async fn shut_out(&self, id: &EndpointId) {
        loop {
            let mut changed = pin!(self.changed.notified());
            changed.as_mut().enable();
            if !self.allows(id) {
                return;
            }
            changed.await;
        }
    }

    fn namespace(&self) -> Option<NamespaceId> {
        self.state.read().expect("gate lock").namespace
    }

    /// The devices let in now: those the group admitted, and the one that admitted this device.
    fn members(&self) -> BTreeSet<EndpointId> {
        let state = self.state.read().expect("gate lock");
        if state.namespace.is_none() {
            return BTreeSet::new();
        }
        state.admitted.union(&state.vouched).copied().collect()
    }

    /// Lets in the devices `doc` admits, by the latest readable `v1/admit/` entry of each, and no
    /// others. A device whose entry is still downloading stays as it was.
    async fn load(&self, doc: &Doc) {
        let loro = self.loro.replica_for(&doc.id().to_string());
        let Ok(found) = collect(&self.blobs, doc, Select::Prefix(ADMITTED), loro.as_deref()).await else { return };
        let mut latest: BTreeMap<EndpointId, ((u64, [u8; 32]), bool)> = BTreeMap::new();
        let mut pending = BTreeSet::new();
        for Found { key, author, record } in found {
            let Some(id) = key.strip_prefix(ADMITTED).and_then(|id| EndpointId::from_str(id).ok()) else { continue };
            match record {
                Some(Record::Admitted(admission)) => {
                    let rank = (admission.at, author);
                    if latest.get(&id).is_none_or(|(kept, _)| rank > *kept) {
                        latest.insert(id, (rank, admission.removed));
                    }
                }
                Some(_) => {}
                None => {
                    pending.insert(id);
                }
            }
        }
        let mut state = self.state.write().expect("gate lock");
        if state.namespace != Some(doc.id()) {
            state.vouched.clear();
            state.admitted.clear();
            state.removed.clear();
        }
        let admitted = latest
            .iter()
            .filter(|(id, (_, removed))| !removed && !pending.contains(*id))
            .map(|(id, _)| *id)
            .chain(pending.iter().copied().filter(|id| state.admitted.contains(id)))
            .collect();
        let removed: BTreeSet<EndpointId> =
            latest.iter().filter(|(id, (_, removed))| *removed && !pending.contains(*id)).map(|(id, _)| *id).collect();
        state.vouched.retain(|id| !removed.contains(id));
        state.namespace = Some(doc.id());
        state.admitted = admitted;
        state.removed = removed;
        drop(state);
        self.changed.notify_waiters();
    }

    /// Lets in `id` before its admission is read back from the group.
    fn add(&self, namespace: NamespaceId, id: EndpointId) {
        let mut state = self.state.write().expect("gate lock");
        if state.namespace == Some(namespace) {
            state.admitted.insert(id);
        }
        drop(state);
        self.changed.notify_waiters();
    }

    /// Lets in `id`, which admitted this device ([`GateState::vouched`]).
    fn vouch(&self, namespace: NamespaceId, id: EndpointId) {
        let mut state = self.state.write().expect("gate lock");
        if state.namespace == Some(namespace) && !state.removed.contains(&id) {
            state.vouched.insert(id);
        }
        drop(state);
        self.changed.notify_waiters();
    }
}

/// A protocol of the group, served only to the devices the gate lets in. iroh-docs serves a
/// group to whoever names its id, iroh-blobs a value to whoever names its hash, and gossip
/// passes new entries on to its neighbours.
#[derive(Debug)]
struct Gated<P> {
    gate: Arc<Gate>,
    protocol: P,
}

impl<P: ProtocolHandler> ProtocolHandler for Gated<P> {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        if !self.gate.admits(&connection.remote_id()).await {
            connection.close(VarInt::from_u32(403), b"not admitted to this sync group");
            return Ok(());
        }
        self.protocol.accept(connection).await
    }

    async fn shutdown(&self) {
        self.protocol.shutdown().await;
    }
}

/// A [`Service`] as a protocol of the router, behind the gate ([`Gated`]).
struct Served {
    service: Arc<dyn Service>,
    link: Link,
}

impl fmt::Debug for Served {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Served").field("alpn", &String::from_utf8_lossy(self.service.alpn())).finish()
    }
}

impl ProtocolHandler for Served {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        self.service.serve(connection, self.link.clone()).await;
        Ok(())
    }
}

/// Holds the endpoint's connections, both ways, to the gate: every protocol but the door
/// (MS-396). [`Gated`] serves only admitted devices, but this device also dials the devices
/// iroh-docs and gossip remember, and a connection carries entries both ways whoever opened it.
/// So it dials none the gate shuts out, and ends any connection once the gate shuts its device
/// out (a removal), also one a protocol keeps open (gossip's) or this device opened.
#[derive(Debug)]
struct GateHooks {
    gate: Arc<Gate>,
}

impl EndpointHooks for GateHooks {
    async fn before_connect(&self, remote: &EndpointAddr, alpn: &[u8]) -> BeforeConnectOutcome {
        if alpn == ADMIT_ALPN || self.gate.allows(&remote.id) {
            BeforeConnectOutcome::Accept
        } else {
            BeforeConnectOutcome::Reject
        }
    }

    async fn after_handshake(&self, connection: &Connection) -> AfterHandshakeOutcome {
        if connection.alpn() != ADMIT_ALPN {
            let remote = connection.remote_id();
            // A weak handle: the connection still closes once its protocol drops it.
            let watched = connection.weak_handle();
            let (gate, closed) = (self.gate.clone(), watched.closed());
            tokio::spawn(async move {
                let removed = async {
                    // [`Gated`] turns away an incoming connection never let in.
                    if gate.admits(&remote).await {
                        gate.shut_out(&remote).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                };
                tokio::select! {
                    _ = closed => {}
                    () = removed => {
                        if let Some(connection) = watched.upgrade() {
                            connection.close(VarInt::from_u32(403), b"removed from this sync group");
                        }
                    }
                }
            });
        }
        AfterHandshakeOutcome::accept()
    }
}

/// What a device asks the door ([`Door`]) for: to be admitted, with one variant per way in, so a
/// way can be added or dropped on its own.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum AdmitRequest {
    /// A one-time pairing code the device at the door made (MS-376): its secret, hex.
    Invite { secret: String },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum AdmitAnswer {
    /// The group's ticket: its write key and the admitting device's addresses.
    Admitted { ticket: String },
    Refused(String),
}

/// The door (MS-380), ALPN `mailstream/admit/1`, outside the gate: a device that presents a
/// pairing code this device made and nobody used yet is recorded under `v1/admit/`, let in and
/// handed the group's ticket.
#[derive(Debug, Clone)]
struct Door {
    gate: Arc<Gate>,
    docs: Docs,
    author: AuthorId,
    /// This device.
    me: EndpointId,
    /// The pairing codes this device issued.
    invites: Arc<Invites>,
}

impl ProtocolHandler for Door {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let (mut send, mut recv) = connection.accept_bi().await.map_err(AcceptError::from_err)?;
        let request = recv.read_to_end(ADMIT_LIMIT).await.map_err(AcceptError::from_err)?;
        let answer = self.answer(connection.remote_id(), &request).await;
        send.write_all(&serde_json::to_vec(&answer).map_err(AcceptError::from_err)?).await.map_err(AcceptError::from_err)?;
        send.finish().map_err(AcceptError::from_err)?;
        // The asking device closes once it read the answer.
        connection.closed().await;
        Ok(())
    }
}

impl Door {
    async fn answer(&self, asking: EndpointId, request: &[u8]) -> AdmitAnswer {
        let Some(namespace) = self.gate.namespace() else {
            return AdmitAnswer::Refused(PeerSyncError::NoGroup.to_string());
        };
        let redeemed = match serde_json::from_slice(request) {
            Ok(AdmitRequest::Invite { secret }) => match unhex(&secret).and_then(|secret| <[u8; 32]>::try_from(secret).ok()) {
                Some(secret) => self.invites.redeem(&secret).map_err(|refused| refused.to_string()),
                None => Err("Not a Mailstream pairing code.".to_string()),
            },
            Err(_) => Err("Not a Mailstream pairing request; update Mailstream on this device.".to_string()),
        };
        if let Err(refused) = redeemed {
            return AdmitAnswer::Refused(refused);
        }
        match self.admit(namespace, asking).await {
            Ok(ticket) => AdmitAnswer::Admitted { ticket },
            Err(error) => AdmitAnswer::Refused(error.to_string()),
        }
    }

    /// Records `id` as admitted by this device, lets it in and answers the group's ticket. A
    /// device removed before is admitted anew.
    async fn admit(&self, namespace: NamespaceId, id: EndpointId) -> Result<String> {
        let doc = self.docs.open(namespace).await.map_err(failed)?.ok_or(PeerSyncError::NoGroup)?;
        if !self.gate.allows(&id) {
            let (loro, me) = (self.gate.loro.replica_for(&namespace.to_string()), self.me.to_string());
            admit(&self.gate.blobs, &doc, self.author, loro.as_deref().map(|loro| (loro, me.as_str())), id, self.me, false).await?;
            self.gate.add(namespace, id);
        }
        Ok(share(&doc).await?.to_string())
    }
}

/// `doc`'s ticket: its write key and this device's relay and addresses.
async fn share(doc: &Doc) -> Result<DocTicket> {
    doc.share(ShareMode::Write, AddrInfoOptions::RelayAndAddresses).await.map_err(failed)
}

/// Which of the group's keys to read.
#[derive(Clone, Copy)]
enum Select<'a> {
    Prefix(&'a str),
    Exact(&'a str),
}

impl Select<'_> {
    fn query(self) -> Query {
        match self {
            Self::Prefix(prefix) => Query::key_prefix(prefix).build(),
            Self::Exact(key) => Query::key_exact(key).build(),
        }
    }

    fn matches(self, key: &str) -> bool {
        match self {
            Self::Prefix(prefix) => key.starts_with(prefix),
            Self::Exact(exact) => key == exact,
        }
    }
}

/// What a reader wants of an entry, decided before its value is read.
enum Want {
    Skip,
    Value,
    /// The reader holds this value already (its hash names it).
    Cached,
}

/// One device's value for a key, from iroh-docs or the Loro replica (MS-530).
struct Raw {
    key: String,
    author: [u8; 32],
    /// The value's BLAKE3 hash, as iroh-blobs names it.
    hash: Hash,
    /// None while iroh-docs still downloads it, or when the reader holds it ([`Want::Cached`]).
    value: Option<Vec<u8>>,
}

/// The entries of `select` from both stores: iroh-docs' and, beside it, the group's Loro replica
/// (MS-530). Each device writes its values to both, so a key holds a copy from each; readers rank
/// them by `at` as before. A value iroh-docs still downloads holds up its key (the reader counts
/// it pending) only when the replica has no value for that key.
async fn gather(
    blobs: &BlobStore,
    doc: &Doc,
    select: Select<'_>,
    loro: Option<&Replica>,
    want: &(dyn Fn(&str, &Hash) -> Want + Sync),
) -> Result<Vec<Raw>> {
    let blobs = blobs.blobs();
    let mut found = Vec::new();
    let mut entries = pin!(doc.get_many(select.query()).await.map_err(failed)?);
    while let Some(entry) = entries.next().await {
        let entry = entry.map_err(failed)?;
        let Ok(key) = std::str::from_utf8(entry.key()) else { continue };
        let hash = entry.content_hash();
        let (value, cached) = match want(key, &hash) {
            Want::Skip => continue,
            Want::Cached => (None, true),
            Want::Value => match blobs.status(hash).await {
                Ok(BlobStatus::Complete { .. }) => (blobs.get_bytes(hash).await.ok().map(|bytes| bytes.to_vec()), false),
                _ => (None, false),
            },
        };
        found.push((Raw { key: key.to_string(), author: *entry.author().as_bytes(), hash, value }, cached));
    }
    if let Some(replica) = loro {
        let prefix = match select {
            Select::Prefix(prefix) | Select::Exact(prefix) => prefix,
        };
        let mut held = HashSet::new();
        for entry in replica.entries(prefix) {
            if !select.matches(&entry.key) {
                continue;
            }
            let Some(author) = unhex(&entry.author).and_then(|bytes| <[u8; 32]>::try_from(bytes).ok()) else { continue };
            let hash = Hash::new(&entry.value);
            let (value, cached) = match want(&entry.key, &hash) {
                Want::Skip => continue,
                Want::Cached => (None, true),
                Want::Value => (Some(entry.value), false),
            };
            held.insert(entry.key.clone());
            found.push((Raw { key: entry.key, author, hash, value }, cached));
        }
        found.retain(|(raw, cached)| raw.value.is_some() || *cached || !held.contains(&raw.key));
    }
    Ok(found.into_iter().map(|(raw, _)| raw).collect())
}

/// The entries of `select`. Values that aren't the JSON their key calls for are left out.
async fn collect(blobs: &BlobStore, doc: &Doc, select: Select<'_>, loro: Option<&Replica>) -> Result<Vec<Found>> {
    let mut found = Vec::new();
    for raw in gather(blobs, doc, select, loro, &|_, _| Want::Value).await? {
        let record = match &raw.value {
            Some(value) => match Record::parse(&raw.key, value) {
                Some(record) => Some(record),
                None => continue,
            },
            None => None,
        };
        found.push(Found { key: raw.key, author: raw.author, record });
    }
    Ok(found)
}
/// Content hashes of `v1/` entries in `doc` that are not complete in `blobs`, split into
/// `v1/admit/` hashes (fetched first to unlock the gate) and everything else.
async fn collect_missing_hashes(blobs: &BlobStore, doc: &Doc) -> (Vec<Hash>, Vec<Hash>) {
    let blobs = blobs.blobs();
    let Ok(entries) = doc.get_many(Query::key_prefix(PREFIX).build()).await else {
        return (Vec::new(), Vec::new());
    };
    let mut entries = pin!(entries);
    let mut admit = BTreeSet::new();
    let mut other = BTreeSet::new();
    while let Some(Ok(entry)) = entries.next().await {
        let hash = entry.content_hash();
        if matches!(blobs.status(hash).await, Ok(BlobStatus::Complete { .. })) {
            continue;
        }
        if entry.key().starts_with(ADMITTED.as_bytes()) {
            admit.insert(hash);
        } else {
            other.insert(hash);
        }
    }
    other.retain(|hash| !admit.contains(hash));
    (admit.into_iter().collect(), other.into_iter().collect())
}


/// The latest time among `found`'s readable values; 0 for none.
fn latest_at(found: &[Found]) -> u64 {
    found.iter().filter_map(|found| found.record.as_ref().map(Record::at)).max().unwrap_or(0)
}

/// Records device `id` as admitted, or `removed` (MS-396), by device `by`: later than any record
/// of it the group holds, so it holds whatever the clocks of the devices that wrote those.
async fn admit(
    blobs: &BlobStore,
    doc: &Doc,
    author: AuthorId,
    mirror: Mirror<'_>,
    id: EndpointId,
    by: EndpointId,
    removed: bool,
) -> Result<()> {
    let key = admit_key(id);
    let at = now_ms().max(latest_at(&collect(blobs, doc, Select::Exact(&key), mirror.map(|(loro, _)| loro)).await?) + 1);
    put(doc, author, mirror, key, &Admission { by: by.to_string(), at, removed }).await
}

/// Asks `member` at its door to admit this device: the group's ticket, or `Err` with the reason
/// it refused.
async fn ask(endpoint: &Endpoint, member: EndpointAddr, request: &AdmitRequest) -> Result<String> {
    let connection = endpoint.connect(member, ADMIT_ALPN).await.map_err(failed)?;
    let (mut send, mut recv) = connection.open_bi().await.map_err(failed)?;
    send.write_all(&serde_json::to_vec(request).map_err(failed)?).await.map_err(failed)?;
    send.finish().map_err(failed)?;
    let answer = recv.read_to_end(ADMIT_LIMIT).await.map_err(failed);
    connection.close(VarInt::from_u32(0), b"");
    match serde_json::from_slice(&answer?).map_err(failed)? {
        AdmitAnswer::Admitted { ticket } => Ok(ticket),
        AdmitAnswer::Refused(reason) => Err(PeerSyncError::Failed(reason)),
    }
}

/// `doc`'s write key; `None` for a group this device can only read.
async fn write_secret(doc: &Doc) -> Result<Option<NamespaceSecret>> {
    let ticket = doc.share(ShareMode::Write, AddrInfoOptions::Id).await.map_err(failed)?;
    match ticket.capability {
        Capability::Write(secret) => Ok(Some(secret)),
        Capability::Read(_) => Ok(None),
    }
}

/// The devices named by the group's keys under `prefix`, whatever their values; every iroh-docs
/// entry carries the group's signature, and the Loro replica holds only what admitted devices
/// sent.
async fn listed(doc: &Doc, loro: Option<&Replica>, prefix: &str) -> BTreeSet<EndpointId> {
    let mut ids: BTreeSet<EndpointId> = loro
        .map(|replica| replica.entries(prefix))
        .unwrap_or_default()
        .iter()
        .filter_map(|entry| EndpointId::from_str(entry.key.strip_prefix(prefix)?).ok())
        .collect();
    if let Ok(entries) = doc.get_many(Query::key_prefix(prefix).build()).await {
        let mut entries = pin!(entries);
        while let Some(Ok(entry)) = entries.next().await {
            let id = std::str::from_utf8(entry.key()).ok().and_then(|key| key.strip_prefix(prefix));
            if let Some(id) = id.and_then(|id| EndpointId::from_str(id).ok()) {
                ids.insert(id);
            }
        }
    }
    ids
}

fn admit_key(id: EndpointId) -> String {
    format!("{ADMITTED}{id}")
}

/// The group's Loro replica and this device's endpoint id (hex), its author there (MS-530).
type Mirror<'a> = Option<(&'a Replica, &'a str)>;

/// Writes `value` for `key` as this device: to iroh-docs as `author`, and to the Loro replica.
async fn put(doc: &Doc, author: AuthorId, mirror: Mirror<'_>, key: String, value: &impl Serialize) -> Result<()> {
    let data = serde_json::to_vec(value).map_err(failed)?;
    if let Some((loro, me)) = mirror {
        loro.put(&key, me, &data).map_err(failed)?;
    }
    doc.set_bytes(author, key, data).await.map_err(failed)?;
    Ok(())
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn unhex(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    (0..text.len()).step_by(2).map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok()).collect()
}

/// This device's iroh key, made the first time.
fn secret_key(directory: &Path) -> Result<SecretKey> {
    if let Some(key) = read_secret_key(directory)? {
        return Ok(key);
    }
    let key = SecretKey::generate();
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(directory.join("endpoint.key")).map_err(failed)?;
    std::io::Write::write_all(&mut file, &key.to_bytes()).and_then(|()| file.sync_all()).map_err(failed)?;
    Ok(key)
}

/// This device's iroh key, if made.
fn read_secret_key(directory: &Path) -> Result<Option<SecretKey>> {
    match std::fs::read(directory.join("endpoint.key")) {
        Ok(data) => {
            let bytes: [u8; 32] = data.try_into().map_err(|_| failed("peer-sync/endpoint.key is damaged."))?;
            Ok(Some(SecretKey::from_bytes(&bytes)))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(failed(error)),
    }
}

async fn bind(secret: SecretKey, network: Network, relay_url: Option<&str>, hooks: GateHooks) -> Result<Endpoint> {
    let builder = match network {
        Network::Public => {
            let builder = Endpoint::builder(presets::N0);
            match relay_url {
                Some(url) => {
                    let url = RelayUrl::from_str(url).map_err(|error| failed(format!("peer-sync/sync.json relayUrl: {error}")))?;
                    builder.relay_mode(RelayMode::custom([url]))
                }
                None => builder,
            }
        }
        #[cfg(test)]
        Network::Loopback(lookup) | Network::BeforeAdmission(lookup) | Network::DocsOnly(lookup) => Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")
            .map_err(failed)?
            .address_lookup(lookup),
    };
    builder.secret_key(secret).hooks(hooks).bind().await.map_err(failed)
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

/// The machine's name, as other devices list it.
fn device_name() -> String {
    #[cfg(unix)]
    {
        let mut buffer = [0u8; 256];
        // SAFETY: writes at most `buffer.len()` bytes into a live buffer.
        if unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) } == 0 {
            let end = buffer.iter().position(|byte| *byte == 0).unwrap_or(buffer.len());
            let name = String::from_utf8_lossy(&buffer[..end]);
            let name = name.trim_end_matches(".local");
            if !name.is_empty() {
                return name.to_string();
            }
        }
    }
    #[cfg(windows)]
    if let Ok(name) = std::env::var("COMPUTERNAME") {
        return name;
    }
    std::env::consts::OS.to_string()
}
