//! Unified user-level LWW state sync bridge over `v1/state/<domain>/<hash>` (MS-509).
//!
//! Application-owned user states that providers cannot represent (`startedThreads`,
//! `calendar.choices`, `autoRead.handled`, and future user-scoped state domains) each implement
//! [`UserStateHost`] and share one causal LWW/tombstone reconciliation loop and on-disk baseline
//! (`peer-sync/state-bridged.json`), instead of duplicating `Snapshot`/`Contents`/`reconcile_*`
//! plumbing per feature.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::device_sync::causal_write_at;
use crate::peer_sync::{self, PeerSync, PeerSyncError, Stamped};
use crate::{EngineError, files};

const STATE_BRIDGE_FILE: &str = "state-bridged.json";

/// Local state snapshot of one user-state domain at reconcile time.
#[derive(Clone, Debug, Default)]
pub(crate) struct LocalState {
    /// Currently active local entries: logical key -> `(value, local edit timestamp Unix ms; 0 if unknown)`.
    pub entries: BTreeMap<String, (Value, u64)>,
    /// Keys explicitly removed locally with their deletion timestamp (Unix ms).
    pub tombstones: BTreeMap<String, u64>,
}

/// One winning remote state change to apply locally without triggering a sync feedback loop.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RemoteStateUpdate {
    pub key: String,
    /// `Some(value)` to upsert; `None` for a tombstone (deletion/undo).
    pub value: Option<Value>,
    pub at: u64,
}

/// One domain of application-owned user state synced across paired devices (`v1/state/<domain>/*`).
pub(crate) trait UserStateHost: Send + Sync + 'static {
    /// Short stable ASCII domain name (e.g. `"started"`, `"calendar"`, `"autoread"`).
    fn domain(&self) -> &'static str;

    /// Whether a key present in the bridged baseline as `Some(..)` but absent from
    /// [`LocalState::entries`] (and not in [`LocalState::tombstones`]) should be published as a
    /// local tombstone.
    ///
    /// Return `false` for FIFO-evicted monotonic sets (`autoread`) or for keys belonging to an
    /// account not currently loaded on this device (`calendar`).
    fn can_tombstone(&self, _key: &str) -> bool {
        true
    }

    /// Ensures the domain's local cache has finished loading from disk before reconcile inspects
    /// it, preventing cold-start races from publishing false tombstones.
    fn prepare(&self) -> BoxFuture<'_, ()>;

    /// Reads the domain's current local state.
    fn local_snapshot(&self) -> BoxFuture<'_, LocalState>;

    /// Applies winning remote entries to local memory and `mail.db`, emitting the domain's UI
    /// event as needed without waking device sync in a loop.
    fn apply_remote(&self, updates: Vec<RemoteStateUpdate>) -> BoxFuture<'_, ()>;
}

/// Persisted last-reconciled `v1/state/*` baseline in `peer-sync/state-bridged.json`.
#[derive(Clone, Debug, Default, PartialEq)]
struct StateBridged {
    namespace: Option<String>,
    domains: BTreeMap<String, BTreeMap<String, Stamped<Option<Value>>>>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StateBridgedDisk {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    namespace: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    domains: BTreeMap<String, BTreeMap<String, StateBridgedEntry>>,
}

#[derive(Serialize, Deserialize)]
struct StateBridgedEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    value: Option<Value>,
    at: u64,
}

impl StateBridged {
    fn path(support_directory: &Path) -> PathBuf {
        support_directory.join("peer-sync").join(STATE_BRIDGE_FILE)
    }

    fn read(support_directory: &Path) -> Self {
        let Ok(data) = std::fs::read(Self::path(support_directory)) else {
            return Self::default();
        };
        let Ok(disk) = serde_json::from_slice::<StateBridgedDisk>(&data) else {
            return Self::default();
        };
        let domains = disk
            .domains
            .into_iter()
            .map(|(domain, entries)| {
                let mapped = entries
                    .into_iter()
                    .map(|(k, e)| (k, Stamped { value: e.value, at: e.at }))
                    .collect();
                (domain, mapped)
            })
            .collect();
        Self { namespace: disk.namespace, domains }
    }

    fn write(&self, support_directory: &Path) -> Result<(), EngineError> {
        let domains = self
            .domains
            .iter()
            .map(|(domain, entries)| {
                let mapped = entries
                    .iter()
                    .map(|(k, s)| (k.clone(), StateBridgedEntry { value: s.value.clone(), at: s.at }))
                    .collect();
                (domain.clone(), mapped)
            })
            .collect();
        let disk = StateBridgedDisk { namespace: self.namespace.clone(), domains };
        let dir = support_directory.join("peer-sync");
        let data = serde_json::to_vec(&disk).map_err(|error| EngineError::failed(error.to_string()))?;
        files::replace(&dir, &Self::path(support_directory), &data)
            .map_err(|error| EngineError::failed(error.to_string()))
    }
}

/// In-memory bridge bookkeeping for all unified `v1/state/*` domains.
#[derive(Default)]
pub(crate) struct StateBridgedState {
    loaded: bool,
    data: StateBridged,
    last_remote_gen: u64,
    last_local_gen: u64,
}

impl StateBridgedState {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Reconciles every attached [`UserStateHost`] against `sync`'s `v1/state/*` entries in one pass.
/// Returns `true` while any remote state blob is still downloading (so `joining` waits).
pub(crate) async fn reconcile(
    sync: &PeerSync,
    support_directory: &Path,
    namespace: &str,
    joining: bool,
    local_gen: u64,
    hosts: &[Arc<dyn UserStateHost>],
    state: &mut StateBridgedState,
    last_at: &mut u64,
) -> Result<bool, EngineError> {
    if hosts.is_empty() {
        return Ok(false);
    }
    if !state.loaded {
        state.data = StateBridged::read(support_directory);
        state.loaded = true;
    }
    let mut namespace_switched = false;
    if state.data.namespace.as_deref() != Some(namespace) {
        state.data = StateBridged { namespace: Some(namespace.to_string()), domains: BTreeMap::new() };
        state.last_remote_gen = 0;
        state.last_local_gen = 0;
        namespace_switched = true;
    }

    let remote_gen = sync.state_changes();
    let need_work =
        namespace_switched || joining || state.last_remote_gen != remote_gen || state.last_local_gen != local_gen;
    if !need_work {
        return Ok(false);
    }

    for host in hosts {
        host.prepare().await;
    }

    let mut remote = sync.states_snapshot().await.map_err(map_error)?;
    let mut locals: HashMap<&'static str, LocalState> = HashMap::with_capacity(hosts.len());
    let mut pushes: Vec<(String, String, Option<Value>, u64)> = Vec::new();

    // 1. Collect causal local writes/tombstones across all domains.
    for host in hosts {
        let domain = host.domain();
        let local = host.local_snapshot().await;
        let bridged_domain = state.data.domains.get(domain);
        let remote_domain = remote.entries.get(domain);

        let mut candidates: BTreeSet<String> = local.entries.keys().cloned().collect();
        candidates.extend(local.tombstones.keys().cloned());
        if let Some(bridged) = bridged_domain {
            candidates.extend(bridged.keys().cloned());
        }

        for key in candidates {
            if remote.pending.contains(&peer_sync::state_entry_key(domain, &key)) {
                continue;
            }
            let (local_opt, local_at) = if let Some((val, at)) = local.entries.get(&key) {
                (Some(val.clone()), *at)
            } else if let Some(&at) = local.tombstones.get(&key) {
                (None, at)
            } else {
                if !host.can_tombstone(&key) {
                    continue;
                }
                (None, 0)
            };

            let base = bridged_domain.and_then(|map| map.get(&key));
            let remote_entry = remote_domain.and_then(|map| map.get(&key));
            let edit_at = if local_at > 0 { local_at } else { now_ms() };

            if let Some(at) =
                causal_write_at(&local_opt, base, remote_entry, edit_at, joining, local_opt.is_some())
            {
                pushes.push((domain.to_string(), key, local_opt, at));
            }
        }
        locals.insert(domain, local);
    }

    // 2. Batch-write local changes to iroh-docs under one lock.
    if !pushes.is_empty() {
        let written: HashSet<(String, String)> =
            sync.set_states(pushes.clone()).await.map_err(map_error)?.into_iter().collect();
        for (domain, key, value, at) in pushes {
            if written.contains(&(domain.clone(), key.clone())) {
                remote.entries.entry(domain).or_default().insert(key, Stamped { value, at });
                *last_at = (*last_at).max(at);
            }
        }
    }

    // 3. Adopt winning remote values per domain and compute the updated bridged baseline.
    let mut next_domains = state.data.domains.clone();
    for host in hosts {
        let domain = host.domain();
        let local = locals.remove(domain).unwrap_or_default();
        let prev_domain = state.data.domains.get(domain);
        let mut next_domain: BTreeMap<String, Stamped<Option<Value>>> = BTreeMap::new();
        let mut updates: Vec<RemoteStateUpdate> = Vec::new();

        if let Some(remote_domain) = remote.entries.get(domain) {
            for (key, stamped) in remote_domain {
                if remote.pending.contains(&peer_sync::state_entry_key(domain, key)) {
                    continue;
                }
                next_domain.insert(key.clone(), stamped.clone());
                let local_val = local.entries.get(key).map(|(value, _)| value);
                if stamped.value.as_ref() != local_val {
                    updates.push(RemoteStateUpdate {
                        key: key.clone(),
                        value: stamped.value.clone(),
                        at: stamped.at,
                    });
                }
            }
        }
        // Keep bridged baselines for keys whose remote blobs are still downloading.
        if let Some(prev) = prev_domain {
            for (key, prev_entry) in prev {
                if remote.pending.contains(&peer_sync::state_entry_key(domain, key)) {
                    next_domain.entry(key.clone()).or_insert_with(|| prev_entry.clone());
                }
            }
        }

        if !updates.is_empty() {
            host.apply_remote(updates).await;
        }
        if next_domain.is_empty() {
            next_domains.remove(domain);
        } else {
            next_domains.insert(domain.to_string(), next_domain);
        }
    }

    if namespace_switched || next_domains != state.data.domains {
        state.data.namespace = Some(namespace.to_string());
        state.data.domains = next_domains;
        state.data.write(support_directory)?;
    }
    state.last_remote_gen = remote_gen;
    state.last_local_gen = local_gen;
    Ok(!remote.pending.is_empty())
}

fn map_error(error: PeerSyncError) -> EngineError {
    match error {
        PeerSyncError::Busy => EngineError::new("busy", error.to_string()),
        PeerSyncError::NoGroup => EngineError::new("no_group", error.to_string()),
        PeerSyncError::Failed(message) => EngineError::failed(message),
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}
