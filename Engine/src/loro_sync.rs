//! Device sync over Loro (MS-530): two admitted devices that meet exchange their replicas'
//! versions, then whatever the other lacks, and keep pushing changes to each other while
//! connected. `peer_sync.rs` serves it behind the group's gate, so only admitted devices talk.
//!
//! Wire (ALPN [`ALPN`]): one bidirectional stream per connection, opened by the device that
//! dialed, carrying frames `[u32 BE length][kind][payload]`:
//! - [`HELLO`]: the group id (64 hex characters) and then the sender's version; the first frame
//!   each way. A device of another group gets nothing and the connection ends.
//! - [`UPDATES`]: `[u32 BE length of the version][the sender's version after them][Loro updates]`.
//!
//! Each side tracks what the other holds at least (`theirs`): its hello merged with every version
//! it sent or received since, so a change crosses once and is never echoed back.
//!
//! Nothing here waits on another task while holding the document: the session reads frames in a
//! task of its own, imports and exports synchronously, and only then awaits the network, so a
//! slow or stuck peer can stall its own session and nothing else (iroh-docs could, MS-528).
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock, Weak};
use std::time::Duration;

use iroh::endpoint::{Connection, RecvStream, SendStream, VarInt};
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh::{Endpoint, EndpointAddr, EndpointId};
use loro::VersionVector;
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;

use crate::loro_store::{Entry, LoroGroup};

pub(crate) const ALPN: &[u8] = b"mailstream/loro/1";
const HELLO: u8 = 0;
const UPDATES: u8 = 1;
/// Largest frame accepted: a whole group's history with room to spare.
const MAX_FRAME: usize = 64 << 20;
/// Changes are saved at most this often.
const SAVE_DELAY: Duration = Duration::from_millis(250);
/// A group id: 32 bytes as hex.
const NAMESPACE_LEN: usize = 64;

/// What failed, for `peer_sync.rs` to report.
type Result<T, E = String> = std::result::Result<T, E>;

/// One group's document with what follows it: a change counter and saving.
pub(crate) struct Replica {
    group: LoroGroup,
    namespace: String,
    changes: watch::Sender<u64>,
    /// Counts imports that brought something new: other devices' changes only.
    imports: watch::Sender<u64>,
    save: Notify,
    save_problem: StdMutex<Option<String>>,
}

impl Replica {
    pub fn new(group: LoroGroup, namespace: String) -> Arc<Self> {
        debug_assert_eq!(namespace.len(), NAMESPACE_LEN);
        Arc::new(Self {
            group,
            namespace,
            changes: watch::channel(0).0,
            imports: watch::channel(0).0,
            save: Notify::new(),
            save_problem: StdMutex::new(None),
        })
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// Records `value` as `author`'s for `key` ([`LoroGroup::put`]).
    pub fn put(&self, key: &str, author: &str, value: &[u8]) -> Result<()> {
        self.group.put(key, author, value)?;
        self.changed();
        Ok(())
    }

    /// Records many entries at once ([`LoroGroup::put_many`]).
    pub fn put_many(&self, entries: &[Entry]) -> Result<()> {
        self.group.put_many(entries)?;
        self.changed();
        Ok(())
    }

    /// Takes in another replica's updates; true when they brought anything new.
    pub fn import(&self, updates: &[u8]) -> Result<bool> {
        let new = self.group.import(updates)?;
        if new {
            self.changed();
            self.imports.send_modify(|count| *count += 1);
        }
        Ok(new)
    }

    /// Counts imports that brought other devices' changes.
    pub fn imports(&self) -> watch::Receiver<u64> {
        self.imports.subscribe()
    }

    pub fn entries(&self, prefix: &str) -> Vec<Entry> {
        self.group.entries(prefix)
    }

    pub fn version(&self) -> VersionVector {
        self.group.version()
    }

    pub fn updates_since(&self, theirs: &VersionVector) -> Result<Vec<u8>> {
        self.group.updates_since(theirs)
    }

    /// Counts the changes, local and remote.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    fn changed(&self) {
        self.changes.send_modify(|count| *count += 1);
        self.save.notify_one();
    }

    /// Writes the document to disk now.
    pub fn save_now(&self) -> Result<()> {
        let saved = self.group.save();
        *self.save_problem.lock().expect("save problem lock") = saved.as_ref().err().cloned();
        saved
    }

    /// Why the last save failed, until one succeeds.
    pub fn save_problem(&self) -> Option<String> {
        self.save_problem.lock().expect("save problem lock").clone()
    }

    /// Saves after changes, at most every [`SAVE_DELAY`], until aborted or the replica is gone.
    pub fn spawn_saver(self: &Arc<Self>) -> JoinHandle<()> {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                {
                    let Some(replica) = weak.upgrade() else { return };
                    replica.save.notified().await;
                }
                tokio::time::sleep(SAVE_DELAY).await;
                let Some(replica) = weak.upgrade() else { return };
                let _ = replica.save_now();
            }
        })
    }
}

/// Syncs one replica with the devices it dials and the ones that dial it.
pub(crate) struct LoroSync {
    replica: Arc<Replica>,
    endpoint: Endpoint,
    /// Live sessions by device.
    live: StdMutex<HashMap<EndpointId, usize>>,
    /// Sessions this device dialed.
    dialed: StdMutex<Vec<JoinHandle<()>>>,
    /// Connections of the sessions other devices dialed.
    accepted: StdMutex<Vec<Connection>>,
    this: Weak<LoroSync>,
}

/// Counts a session as live while it runs.
struct Live {
    sync: Arc<LoroSync>,
    id: EndpointId,
}

impl Live {
    fn new(sync: Arc<LoroSync>, id: EndpointId) -> Self {
        *sync.live.lock().expect("live lock").entry(id).or_default() += 1;
        Self { sync, id }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        let mut live = self.sync.live.lock().expect("live lock");
        if let Some(count) = live.get_mut(&self.id) {
            *count -= 1;
            if *count == 0 {
                live.remove(&self.id);
            }
        }
    }
}

impl LoroSync {
    pub fn new(replica: Arc<Replica>, endpoint: Endpoint) -> Arc<Self> {
        Arc::new_cyclic(|this| Self {
            replica,
            endpoint,
            live: StdMutex::new(HashMap::new()),
            dialed: StdMutex::new(Vec::new()),
            accepted: StdMutex::new(Vec::new()),
            this: this.clone(),
        })
    }

    pub fn replica(&self) -> &Arc<Replica> {
        &self.replica
    }

    /// The devices it has a session with now.
    pub fn connected(&self) -> Vec<EndpointId> {
        self.live.lock().expect("live lock").keys().copied().collect()
    }

    /// Dials each of `peers` it has no session with yet; sessions run until either side ends them.
    pub fn dial(&self, peers: impl IntoIterator<Item = EndpointAddr>) {
        let Some(this) = self.this.upgrade() else { return };
        let me = self.endpoint.id();
        let mut dialed = self.dialed.lock().expect("dialed lock");
        dialed.retain(|task| !task.is_finished());
        for addr in peers {
            let id = addr.id;
            if id == me || self.live.lock().expect("live lock").contains_key(&id) {
                continue;
            }
            let live = Live::new(this.clone(), id);
            dialed.push(tokio::spawn(async move {
                let _live = live;
                let sync = &_live.sync;
                let Ok(connection) = sync.endpoint.connect(addr, ALPN).await else { return };
                let _ = session(&sync.replica, &connection, true).await;
                connection.close(VarInt::from_u32(0), b"done");
            }));
        }
    }

    /// Runs the session of a device that dialed this one.
    pub async fn accept(&self, connection: Connection) {
        let Some(this) = self.this.upgrade() else { return };
        {
            let mut accepted = self.accepted.lock().expect("accepted lock");
            accepted.retain(|connection| connection.close_reason().is_none());
            accepted.push(connection.clone());
        }
        let _live = Live::new(this, connection.remote_id());
        let _ = session(&self.replica, &connection, false).await;
    }

    /// Ends every session, dialed and accepted.
    pub fn shutdown(&self) {
        for task in self.dialed.lock().expect("dialed lock").drain(..) {
            task.abort();
        }
        for connection in self.accepted.lock().expect("accepted lock").drain(..) {
            connection.close(VarInt::from_u32(0), b"sync closed");
        }
    }
}

impl LoroProtocol {
    /// The replica of group `namespace`, while it is the one served.
    pub fn replica_for(&self, namespace: &str) -> Option<Arc<Replica>> {
        let current = self.current.read().expect("loro protocol lock");
        current.as_ref().filter(|sync| sync.replica.namespace() == namespace).map(|sync| sync.replica.clone())
    }

    /// The sync served now, if any.
    pub fn current(&self) -> Option<Arc<LoroSync>> {
        self.current.read().expect("loro protocol lock").clone()
    }

    /// Whether other devices are served (false while sync is paused); the replica stays readable.
    pub fn set_serving(&self, serving: bool) {
        self.serving.store(serving, Ordering::Release);
    }

    pub fn serving(&self) -> bool {
        self.serving.load(Ordering::Acquire)
    }
}

/// The router's handler for [`ALPN`]: hands each connection to the group's sync, if any.
#[derive(Clone, Default)]
pub(crate) struct LoroProtocol {
    current: Arc<RwLock<Option<Arc<LoroSync>>>>,
    serving: Arc<AtomicBool>,
}

impl LoroProtocol {
    /// Makes `sync` the group's from now on (None: no group); [`LoroProtocol::set_serving`]
    /// decides whether other devices reach it.
    pub fn set(&self, sync: Option<Arc<LoroSync>>) {
        *self.current.write().expect("loro protocol lock") = sync;
    }
}

impl fmt::Debug for LoroProtocol {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("LoroProtocol")
    }
}

impl ProtocolHandler for LoroProtocol {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let sync = self.current().filter(|_| self.serving());
        match sync {
            Some(sync) => sync.accept(connection).await,
            None => connection.close(VarInt::from_u32(404), b"not syncing"),
        }
        Ok(())
    }
}

/// One session over `connection`: hellos, then updates both ways until either side ends it.
async fn session(replica: &Replica, connection: &Connection, dialer: bool) -> Result<()> {
    let (mut send, recv) = if dialer { connection.open_bi().await } else { connection.accept_bi().await }
        .map_err(|error| error.to_string())?;
    let mut hello = replica.namespace().as_bytes().to_vec();
    hello.extend(replica.version().encode());
    write_frame(&mut send, HELLO, &hello).await?;

    let (frames_tx, mut frames) = mpsc::channel(16);
    let reader = tokio::spawn(read_frames(recv, frames_tx));
    let _reader = AbortOnDrop(reader);
    let mut theirs = match frames.recv().await {
        Some((HELLO, payload)) if payload.len() >= NAMESPACE_LEN => {
            if payload[..NAMESPACE_LEN] != *replica.namespace().as_bytes() {
                connection.close(VarInt::from_u32(403), b"another sync group");
                return Err("another sync group".into());
            }
            VersionVector::decode(&payload[NAMESPACE_LEN..]).map_err(|error| error.to_string())?
        }
        _ => return Err("no hello".into()),
    };
    let mut changes = replica.changes();
    loop {
        let ours = replica.version();
        let updates = replica.updates_since(&theirs)?;
        if !updates.is_empty() {
            let version = ours.encode();
            let mut payload = Vec::with_capacity(4 + version.len() + updates.len());
            payload.extend((version.len() as u32).to_be_bytes());
            payload.extend(version);
            payload.extend(updates);
            write_frame(&mut send, UPDATES, &payload).await?;
        }
        theirs.merge(&ours);
        tokio::select! {
            frame = frames.recv() => match frame {
                Some((UPDATES, payload)) => {
                    let (after, updates) = split_updates(&payload)?;
                    replica.import(updates)?;
                    theirs.merge(&after);
                }
                Some(_) => return Err("unexpected frame".into()),
                None => return Ok(()),
            },
            changed = changes.changed() => if changed.is_err() {
                return Ok(());
            },
        }
    }
}

fn split_updates(payload: &[u8]) -> Result<(VersionVector, &[u8])> {
    let length = payload.get(..4).ok_or("short updates frame")?;
    let length = u32::from_be_bytes(length.try_into().expect("four bytes")) as usize;
    let version = payload.get(4..4 + length).ok_or("short updates frame")?;
    let version = VersionVector::decode(version).map_err(|error| error.to_string())?;
    Ok((version, &payload[4 + length..]))
}

async fn write_frame(send: &mut SendStream, kind: u8, payload: &[u8]) -> Result<()> {
    let mut frame = Vec::with_capacity(5 + payload.len());
    frame.extend(((payload.len() + 1) as u32).to_be_bytes());
    frame.push(kind);
    frame.extend_from_slice(payload);
    send.write_all(&frame).await.map_err(|error| error.to_string())
}

/// Passes `recv`'s frames on until it ends or sends one that is too large.
async fn read_frames(mut recv: RecvStream, frames: mpsc::Sender<(u8, Vec<u8>)>) {
    loop {
        let mut length = [0u8; 4];
        if recv.read_exact(&mut length).await.is_err() {
            return;
        }
        let length = u32::from_be_bytes(length) as usize;
        if length == 0 || length > MAX_FRAME {
            return;
        }
        let mut frame = vec![0u8; length];
        if recv.read_exact(&mut frame).await.is_err() {
            return;
        }
        let payload = frame.split_off(1);
        if frames.send((frame[0], payload)).await.is_err() {
            return;
        }
    }
}

/// Aborts its task when dropped.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use iroh::address_lookup::MemoryLookup;
    use iroh::endpoint::presets;
    use iroh::protocol::Router;
    use iroh::{RelayMode, SecretKey};

    use super::*;
    use crate::OAuthConfig;
    use crate::testkit::{TestConfig, config};

    const GROUP: &str = "997b86bfdc1623c762df08456a2d02f053e50ea16d4a0ab3177af06eae4a74cc";
    const OTHER: &str = "0000000000000000000000000000000000000000000000000000000000000001";

    struct Device {
        sync: Arc<LoroSync>,
        router: Router,
        author: String,
        _folder: TestConfig,
    }

    impl Device {
        fn addr(&self) -> EndpointAddr {
            let endpoint = self.router.endpoint();
            endpoint.bound_sockets().into_iter().fold(EndpointAddr::new(endpoint.id()), EndpointAddr::with_ip_addr)
        }

        fn put(&self, key: &str, value: &str) {
            self.sync.replica().put(key, &self.author, value.as_bytes()).unwrap();
        }

        fn keys(&self, prefix: &str) -> Vec<String> {
            self.sync.replica().entries(prefix).into_iter().map(|entry| entry.key).collect()
        }
    }

    async fn device(lookup: &MemoryLookup, namespace: &str) -> Device {
        let folder = config(OAuthConfig::default());
        let secret = SecretKey::generate();
        let peer = crate::loro_store::peer_id(secret.public().as_bytes());
        let endpoint = iroh::Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")
            .unwrap()
            .address_lookup(lookup.clone())
            .secret_key(secret)
            .bind()
            .await
            .unwrap();
        let replica = Replica::new(LoroGroup::open(&folder.support_directory, namespace, peer).unwrap(), namespace.into());
        let sync = LoroSync::new(replica, endpoint.clone());
        let protocol = LoroProtocol::default();
        protocol.set(Some(sync.clone()));
        protocol.set_serving(true);
        let router = Router::builder(endpoint).accept(ALPN, protocol).spawn();
        let device = Device { author: router.endpoint().id().to_string(), sync, router, _folder: folder };
        lookup.add_endpoint_info(device.addr());
        device
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(10), "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn devices_that_meet_exchange_what_they_hold_and_then_every_change_live() {
        let lookup = MemoryLookup::new();
        let (a, b) = (device(&lookup, GROUP).await, device(&lookup, GROUP).await);
        a.put("v1/setting/autoRead.days", r#"{"value":3,"at":1}"#);
        b.put("v1/trusted/alice@example.com", r#"{"trusted":true,"at":2}"#);

        b.sync.dial([a.addr()]);
        until("both to hold both entries", || a.keys("v1/").len() == 2 && b.keys("v1/").len() == 2).await;

        // While connected, a change on either side reaches the other, a burst of them included.
        a.put("v1/cloud", r#"{"enabled":true,"at":3}"#);
        until("B to get A's live change", || b.keys("v1/cloud").len() == 1).await;
        for n in 0..300 {
            b.put(&format!("v1/tag/{n:04}"), r#"{"tag":null,"at":4}"#);
        }
        until("A to get B's 300 tags", || a.keys("v1/tag/").len() == 300).await;
        assert_eq!(a.sync.connected(), [b.router.endpoint().id()]);
        // Nothing is echoed back: both end at the same version.
        until("the versions to match", || a.sync.replica().version() == b.sync.replica().version()).await;

        a.router.shutdown().await.unwrap();
        b.sync.shutdown();
        b.router.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_device_of_another_group_gets_nothing_and_gives_nothing() {
        let lookup = MemoryLookup::new();
        let (a, stranger) = (device(&lookup, GROUP).await, device(&lookup, OTHER).await);
        a.put("v1/setting/autoRead.days", r#"{"value":3,"at":1}"#);
        stranger.put("v1/setting/autoRead.days", r#"{"value":9,"at":9}"#);

        stranger.sync.dial([a.addr()]);
        until("the stranger's session to end", || stranger.sync.connected().is_empty()).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(a.sync.replica().entries("v1/").len(), 1);
        assert_eq!(stranger.sync.replica().entries("v1/").len(), 1);

        a.router.shutdown().await.unwrap();
        stranger.router.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn changes_are_saved_and_survive_reopening() {
        let folder = config(OAuthConfig::default());
        let replica = Replica::new(LoroGroup::open(&folder.support_directory, GROUP, 7).unwrap(), GROUP.into());
        let saver = replica.spawn_saver();
        replica.put("v1/cloud", "aa", br#"{"at":1}"#).unwrap();
        let directory = folder.support_directory.clone();
        until("the save", || LoroGroup::exists(&directory, GROUP)).await;
        saver.abort();
        drop(replica);
        let reopened = LoroGroup::open(&folder.support_directory, GROUP, 7).unwrap();
        assert_eq!(reopened.get("v1/cloud", "aa").as_deref(), Some(&br#"{"at":1}"#[..]));
    }
}
