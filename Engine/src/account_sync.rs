//! Signed-in accounts across device sync (MS-376): the account records of accounts.json, and the
//! refresh token each one signs in with together with the OAuth client that issued it, so a
//! device that joins a group (a headless server included) uses the accounts without a browser.
//!
//! Records are plain entries of the group (`v1/account/<address>`), merged like settings: the
//! latest change wins and removing writes a tombstone, which every device follows by signing
//! the account out. Credentials never enter the group in the clear. Each device keeps an X25519
//! credential key in its own credential store (the Keychain on macOS, the 0600 file on Linux,
//! DPAPI on Windows; [`Keychain::device_key`]) and announces its public half signed with its
//! endpoint key (`v1/devkey/<endpoint id>`). A device holding an account's refresh token seals it
//! to each other device's key (`v1/cred/<recipient>/<address>`): an ephemeral X25519 key, a
//! blake3-derived AES-256-GCM key, the recipient and account as associated data. The group's
//! store, its blobs and the cloud drop hold only ciphertext; the ticket and `peer-sync/` alone
//! open nothing.
//!
//! A credential is sent again when it was issued anew, which `credentials.json` records per
//! account: a sign-in, connecting a service or signing in again, and a refresh that handed back a
//! new refresh token (MS-524; Microsoft's rotate on every refresh, Google's don't), the latter at
//! most once a day per account ([`ROTATED_RESEND`]), so the group's devices end up on the newest
//! token without passing one on every hour.
//!
//! Removing a device (MS-396) withdraws what was sealed to it, and the device that removed it
//! makes the cloud drop a new key, which every device seals on to the others the same way
//! (`v1/drop/<recipient>`), so the drop moves where the removed device can't read it.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use curve25519_dalek::montgomery::MontgomeryPoint;
use futures::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::accounts::AccountRecord;
use crate::keychain::{Keychain, SignIns};
use crate::oauth::{OAuthClient, Provider};
use crate::model::{now, parse_iso8601};
use crate::peer_sync::{
    PeerSync, PushRegistration, SealedCredential, SealedDropKey, SealedPushConfig, Snapshot, hex, unhex,
};
use crate::push::PushSettings;
use crate::{EngineError, files};

const MAGIC: &[u8; 4] = b"msc1";
const NONCE: usize = 12;
const KEY_CONTEXT: &str = "mailstream device sync credential v1";
const FILE: &str = "credentials.json";
/// Associated-data slot name for sealed push relay settings (`v1/push/<recipient>`, MS-444).
const PUSH_ACCOUNT: &str = "#push";
/// How long after an account's credential was last issued a refresh token rotated here goes to
/// the group again (MS-524), in ms. Each device that takes one refreshes with it at once and gets
/// another rotated token; resending each would pass tokens back and forth for ever.
pub(crate) const ROTATED_RESEND: u64 = 24 * 60 * 60 * 1000;
/// What a sealed credential holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Credential {
    pub refresh_token: String,
    /// The client that issued it, the only one that can redeem it.
    pub client: OAuthClient,
}

/// Where the accounts device sync bridges live: the engine's, or a headless sync node's
/// accounts.json and sign-ins.
pub(crate) trait AccountHost: Send + Sync {
    /// The credential store the sign-ins and this device's credential key are kept in.
    fn keychain(&self) -> &Keychain;
    fn accounts(&self) -> Vec<AccountRecord>;
    /// Keeps `record` as another device has it, with the credential and shared push registration
    /// it sent, if any.
    fn adopt(
        &self,
        record: AccountRecord,
        credential: Option<Credential>,
        push_registration: Option<&PushRegistration>,
    ) -> Result<(), String>;
    /// Signs out of `id`, which another device removed.
    fn remove(&self, id: String) -> BoxFuture<'_, Result<(), String>>;
    /// Host-provided push relay config (from Info.plist / config.json), if any (MS-444).
    fn host_push_settings(&self) -> Option<PushSettings> {
        None
    }
    /// Active push relay config on this device (host or synced), if any (MS-444).
    fn push_settings(&self) -> Option<PushSettings> {
        None
    }
    /// Adopts push relay config received from the sync group (MS-444).
    fn adopt_push_settings(&self, _settings: PushSettings) -> Result<(), String> {
        Ok(())
    }
    /// Local push registrations (`account -> (kind, id, expires_iso)`) for signed-in accounts.
    fn push_registrations(&self) -> BTreeMap<String, (String, String, String)> {
        BTreeMap::new()
    }
    /// Adopts shared push registrations from the sync group into local `push.json`.
    fn adopt_push_registrations(&self, _incoming: &BTreeMap<String, PushRegistration>) {}
}

/// Writes `credential` into `sign_ins` for `account` of `provider`; the client is offered for
/// the provider's next sign-in unless one is already.
pub(crate) fn adopt_sign_in(sign_ins: &mut SignIns, account: &str, provider: Provider, credential: &Credential) {
    sign_ins.refresh_tokens.insert(account.into(), credential.refresh_token.clone());
    sign_ins.clients.insert(account.into(), credential.client.clone());
    sign_ins.last_clients.entry(provider.as_str().into()).or_insert_with(|| credential.client.clone());
}

/// This device's credential key.
pub(crate) struct CredentialKey {
    secret: [u8; 32],
    public: [u8; 32],
}

impl CredentialKey {
    /// The key kept in `keychain`, made and kept the first time.
    pub fn load_or_create(keychain: &Keychain) -> Result<Self, String> {
        let secret = match keychain.device_key().map_err(|error| error.to_string())? {
            Some(secret) => secret,
            None => {
                let mut secret = [0u8; 32];
                getrandom::fill(&mut secret).map_err(|error| error.to_string())?;
                keychain.store_device_key(&secret).map_err(|error| error.to_string())?;
                secret
            }
        };
        Ok(Self::from_secret(secret))
    }

    fn from_secret(secret: [u8; 32]) -> Self {
        Self { secret, public: MontgomeryPoint::mul_base_clamped(secret).to_bytes() }
    }

    pub fn public(&self) -> [u8; 32] {
        self.public
    }

    /// What `sealed` holds for `recipient` (this device's endpoint id) and `account`; `None` for
    /// anything not sealed to this key for them.
    pub fn open<T: DeserializeOwned>(&self, recipient: &str, account: &str, sealed: &str) -> Option<T> {
        let data = base64::engine::general_purpose::STANDARD.decode(sealed).ok()?;
        let rest = data.strip_prefix(MAGIC.as_slice())?;
        if rest.len() < 32 + NONCE {
            return None;
        }
        let (ephemeral, rest) = rest.split_at(32);
        let (nonce, ciphertext) = rest.split_at(NONCE);
        let ephemeral: [u8; 32] = ephemeral.try_into().ok()?;
        let shared = MontgomeryPoint(ephemeral).mul_clamped(self.secret).to_bytes();
        let cipher = cipher(&shared, &ephemeral, &self.public)?;
        let aad = aad(recipient, account);
        let plain = cipher.decrypt(Nonce::from_slice(nonce), Payload { msg: ciphertext, aad: aad.as_bytes() }).ok()?;
        serde_json::from_slice(&plain).ok()
    }
}

/// `value` sealed to the device `recipient` whose credential key is `to`, for `account`.
pub(crate) fn seal(to: &[u8; 32], recipient: &str, account: &str, value: &impl Serialize) -> Result<String, String> {
    let mut ephemeral_secret = [0u8; 32];
    getrandom::fill(&mut ephemeral_secret).map_err(|error| error.to_string())?;
    let ephemeral = MontgomeryPoint::mul_base_clamped(ephemeral_secret).to_bytes();
    let shared = MontgomeryPoint(*to).mul_clamped(ephemeral_secret).to_bytes();
    let cipher = cipher(&shared, &ephemeral, to).ok_or("That device's credential key is not usable.")?;
    let mut nonce = [0u8; NONCE];
    getrandom::fill(&mut nonce).map_err(|error| error.to_string())?;
    let plain = serde_json::to_vec(value).map_err(|error| error.to_string())?;
    let aad = aad(recipient, account);
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce), Payload { msg: &plain, aad: aad.as_bytes() })
        .map_err(|_| "Couldn't encrypt the credential.".to_string())?;
    Ok(base64::engine::general_purpose::STANDARD.encode([MAGIC.as_slice(), &ephemeral, &nonce, &ciphertext].concat()))
}

/// The AES key of one sealing; `None` when the exchange gave the all-zero point (a key of low
/// order, which only a forged key gives).
fn cipher(shared: &[u8; 32], ephemeral: &[u8; 32], recipient_key: &[u8; 32]) -> Option<Aes256Gcm> {
    if shared.iter().all(|byte| *byte == 0) {
        return None;
    }
    let material = [shared.as_slice(), ephemeral, recipient_key].concat();
    Some(Aes256Gcm::new(&blake3::derive_key(KEY_CONTEXT, &material).into()))
}

fn aad(recipient: &str, account: &str) -> String {
    format!("{}{recipient}/{account}", std::str::from_utf8(MAGIC).expect("ascii"))
}

/// `peer-sync/credentials.json`: when the credential this device holds for each account was
/// issued (Unix ms), whichever group it is in: by a sign-in here, or as another device sent it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Issued {
    #[serde(default)]
    issued: BTreeMap<String, u64>,
    /// Hash of the push relay settings this device last issued or adopted (MS-444).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    push_hash: Option<String>,
    /// When those push relay settings were issued, Unix ms.
    #[serde(default, skip_serializing_if = "is_zero")]
    push_at: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

fn push_hash(settings: &PushSettings) -> String {
    let bytes = serde_json::to_vec(settings).unwrap_or_default();
    hex(blake3::hash(&bytes).as_bytes())
}

impl Issued {
    fn path(support_directory: &Path) -> PathBuf {
        support_directory.join("peer-sync").join(FILE)
    }

    fn read(support_directory: &Path) -> Self {
        std::fs::read(Self::path(support_directory))
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default()
    }

    /// Applies `change` to the file as it is now, writing it back when `change` says it changed
    /// it. Sign-ins, refreshes and passes write it from their own tasks: one at a time, so none
    /// undoes another's.
    fn update(support_directory: &Path, change: impl FnOnce(&mut Self) -> bool) -> Result<bool, EngineError> {
        static WRITING: Mutex<()> = Mutex::new(());
        let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
        let mut issued = Self::read(support_directory);
        if !change(&mut issued) {
            return Ok(false);
        }
        let data = serde_json::to_vec_pretty(&issued).map_err(|error| EngineError::failed(error.to_string()))?;
        files::replace(&support_directory.join("peer-sync"), &Self::path(support_directory), &data)
            .map_err(|error| EngineError::failed(error.to_string()))?;
        Ok(true)
    }
}

/// Records that `account` signed in here at `at` (Unix ms), so its new credential goes to the
/// group's devices.
pub(crate) fn signed_in(support_directory: &Path, account: &str, at: u64) -> Result<(), EngineError> {
    Issued::update(support_directory, |issued| {
        issued.issued.insert(account.to_string(), at);
        true
    })
    .map(drop)
}

/// Records that a refresh here at `at` (Unix ms) replaced `account`'s refresh token, unless its
/// credential was issued less than [`ROTATED_RESEND`] before; whether it did, so the new token
/// goes to the group's devices.
pub(crate) fn rotated(support_directory: &Path, account: &str, at: u64) -> Result<bool, EngineError> {
    Issued::update(support_directory, |issued| {
        if issued.issued.get(account).is_some_and(|last| at < last.saturating_add(ROTATED_RESEND)) {
            return false;
        }
        issued.issued.insert(account.to_string(), at);
        true
    })
}

/// One pass over the group's accounts, after the settings: what [`reconcile`] needs.
pub(crate) struct Pass<'a> {
    pub sync: &'a PeerSync,
    pub host: &'a dyn AccountHost,
    pub support_directory: &'a Path,
    /// This device's endpoint id.
    pub me: &'a str,
    /// The records as last reconciled (`None`: removed), with their group timestamps.
    pub bridged: &'a BTreeMap<String, crate::peer_sync::Stamped<Option<Value>>>,
    /// Last modification time of `accounts.json` in Unix ms, if present.
    pub local_modified_ms: Option<u64>,
    /// Set until this device's first reconcile with a group it joined: records the group lacks
    /// are pushed as older than anything a device wrote ([`crate::device_sync`]'s `JOIN_AT`).
    pub joining: bool,
    pub join_at: u64,
}

/// What a pass did.
pub(crate) struct Reconciled {
    /// The records to bridge from now on, with their group timestamps.
    pub bridged: BTreeMap<String, crate::peer_sync::Stamped<Option<Value>>>,
    /// The cloud drop's key as this device has it now.
    pub drop_key: DropKey,
}
/// The cloud drop's key as a device has it (MS-396).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DropKey {
    /// No device was removed: the drop's keys come from the group's write key alone.
    Original,
    /// The key made after the latest removal.
    Rotated([u8; 32]),
    /// A device was removed and this one hasn't got the key made after it yet: the drop waits
    /// rather than going where the removed device reads.
    Waiting,
}

impl DropKey {
    /// Before this device holds the key: [`DropKey::Original`] while no device was removed.
    pub fn without_key(snapshot: &Snapshot) -> Self {
        if snapshot.removed.is_empty() && snapshot.drop_keys.is_empty() { Self::Original } else { Self::Waiting }
    }
}

/// Brings this device's accounts and the group's together: announces this device's credential
/// key, pushes local record changes and removals, takes the group's (signing out of accounts
/// removed elsewhere, adopting credentials sealed to this device), and seals this device's
/// credentials to the devices that may have them.
pub(crate) async fn reconcile(
    pass: Pass<'_>,
    next_at: &mut (dyn FnMut(u64) -> u64 + Send),
) -> Result<Reconciled, EngineError> {
    let key = CredentialKey::load_or_create(pass.host.keychain()).map_err(EngineError::failed)?;
    let sync = pass.sync;
    let mut snapshot = sync.core_snapshot().await.map_err(map_error)?;
    let mut wrote = sync.announce_device_key(&key.public()).await.map_err(map_error)?;
    let mut issued = Issued::read(pass.support_directory);
    let local = local_records(pass.host);

    // This device's record changes and removals.
    let ids: BTreeSet<String> = local.keys().chain(pass.bridged.keys()).cloned().collect();
    for id in &ids {
        let doc_key = format!("v1/account/{id}");
        if snapshot.pending.contains(&doc_key) {
            continue;
        }
        let mine = local.get(id).cloned();
        let remote = snapshot.accounts.get(id);
        let base = pass.bridged.get(id);
        let edit_at = pass.local_modified_ms.unwrap_or_else(now_ms);
        // Signed in here after another device removed it, or held here without this device ever
        // having synced it: this device's working sign-in wins over the removal.
        let revived = mine.is_some()
            && remote.is_some_and(|remote| {
                remote.value.is_none() && (base.is_none() || issued.issued.get(id).is_some_and(|at| *at > remote.at))
            });
        let at = if revived {
            let remote_at = remote.map_or(0, |r| r.at);
            if let Some(base) = base {
                let sign_in_at = issued.issued.get(id).copied().unwrap_or(edit_at);
                Some(sign_in_at.max(edit_at).max(base.at + 1).max(remote_at + 1))
            } else {
                Some(next_at(remote_at))
            }
        } else {
            crate::device_sync::causal_write_at(&mine, base, remote, edit_at, pass.joining, mine.is_some())
        };
        if let Some(at) = at {
            wrote |= sync.set_account(id, mine, at).await.map_err(map_error)?;
        }
    }
    if wrote {
        snapshot = sync.core_snapshot().await.map_err(map_error)?;
    }

    // The group's records, and credentials sealed to this device.
    let mut bridged = BTreeMap::new();
    let mut issued_changed = false;
    for (id, stamped) in &snapshot.accounts {
        if snapshot.pending.contains(&format!("v1/account/{id}")) {
            if let Some(previous) = pass.bridged.get(id) {
                bridged.insert(id.clone(), previous.clone());
            }
            continue;
        }
        let mine = local.get(id);
        match &stamped.value {
            None => {
                if mine.is_some() {
                    pass.host.remove(id.clone()).await.map_err(EngineError::failed)?;
                }
                bridged.insert(id.clone(), stamped.clone());
            }
            Some(value) => {
                let Ok(record) = serde_json::from_value::<AccountRecord>(value.clone()) else { continue };
                if record.id != *id {
                    continue;
                }
                let slot = format!("{}/{id}", pass.me);
                let credential = snapshot
                    .credentials
                    .get(&slot)
                    .filter(|sealed| sealed.to == hex(&key.public()))
                    .filter(|sealed| issued.issued.get(id).is_none_or(|have| sealed.issued > *have))
                    .and_then(|sealed| Some((sealed.issued, key.open::<Credential>(pass.me, id, sealed.sealed.as_deref()?)?)));
                if mine == Some(value) && credential.is_none() {
                    bridged.insert(id.clone(), stamped.clone());
                    continue;
                }
                // A record this device lacks comes with a credential, or not yet.
                if mine.is_none() && credential.is_none() {
                    continue;
                }
                let at = credential.as_ref().map(|(at, _)| *at);
                pass.host
                    .adopt(record, credential.map(|(_, credential)| credential), snapshot.push_registrations.get(id))
                    .map_err(EngineError::failed)?;
                if let Some(at) = at {
                    issued.issued.insert(id.clone(), at);
                    issued_changed = true;
                }
                bridged.insert(id.clone(), stamped.clone());
            }
        }
    }
    pass.host.adopt_push_registrations(&snapshot.push_registrations);
    // Adopt sealed push relay settings addressed to this device once any pending `v1/pushreg/`
    // entries have downloaded, unless overridden by a local host config (Info.plist / config.json).
    let pending_pushreg = snapshot.pending.iter().any(|key| key.starts_with("v1/pushreg/"));
    if !pending_pushreg
        && !snapshot.pending.contains(&format!("v1/push/{}", pass.me))
        && pass.host.host_push_settings().is_none()
        && let Some(sealed) = snapshot.push_configs.get(pass.me)
        && sealed.to == hex(&key.public())
        && let Some(ciphertext) = sealed.sealed.as_deref()
        && let Some(settings) = key.open::<PushSettings>(pass.me, PUSH_ACCOUNT, ciphertext)
        && settings.is_configured()
        && (pass.host.push_settings().is_none() || sealed.issued > issued.push_at)
    {
        pass.host.adopt_push_settings(settings.clone()).map_err(EngineError::failed)?;
        issued.push_at = sealed.issued;
        issued.push_hash = Some(push_hash(&settings));
        issued_changed = true;
    }

    let recipients = recipients(&snapshot, pass.me);

    // Seal this device's push relay settings to every admitted device in the group, and withdraw
    // slots of removed devices (MS-444).
    if let Some(settings) = pass.host.push_settings().filter(PushSettings::is_configured) {
        let digest = push_hash(&settings);
        if issued.push_hash.as_deref() != Some(digest.as_str()) {
            let max_issued = snapshot.push_configs.values().map(|s| s.issued.max(s.at)).max().unwrap_or(0);
            issued.push_at = next_at(max_issued);
            issued.push_hash = Some(digest);
            issued_changed = true;
        }
        let mine = issued.push_at.max(pass.join_at);
        for (recipient, to) in &recipients {
            if snapshot.pending.contains(&format!("v1/push/{recipient}")) {
                continue;
            }
            let existing = snapshot.push_configs.get(recipient);
            let send = match existing {
                None => true,
                Some(existing) if existing.sealed.is_none() => mine > existing.at,
                Some(existing) => existing.issued < mine || (existing.issued == mine && existing.to != hex(to)),
            };
            if !send {
                continue;
            }
            let sealed = SealedPushConfig {
                to: hex(to),
                sealed: Some(seal(to, recipient, PUSH_ACCOUNT, &settings).map_err(EngineError::failed)?),
                issued: mine,
                at: next_at(existing.map_or(0, |existing| existing.at)),
            };
            sync.set_push_config(recipient, &sealed).await.map_err(map_error)?;
        }
    }
    for (recipient, existing) in &snapshot.push_configs {
        if existing.sealed.is_none() || snapshot.pending.contains(&format!("v1/push/{recipient}")) {
            continue;
        }
        if snapshot.removed.contains_key(recipient) {
            let withdrawn = SealedPushConfig {
                to: existing.to.clone(),
                sealed: None,
                issued: existing.issued,
                at: next_at(existing.at),
            };
            sync.set_push_config(recipient, &withdrawn).await.map_err(map_error)?;
        }
    }

    // Publish fresher local push registrations so paired devices share Graph subscriptions and
    // Gmail watch expiry metadata (MS-444).
    let current_time = now();
    for (account, (kind, id, expires)) in pass.host.push_registrations() {
        if snapshot.pending.contains(&format!("v1/pushreg/{account}")) {
            continue;
        }
        if snapshot.accounts.get(&account).is_none_or(|stamped| stamped.value.is_none()) {
            continue;
        }
        let Some(local_exp) = parse_iso8601(&expires) else { continue };
        if local_exp <= current_time {
            continue;
        }
        let existing = snapshot.push_registrations.get(&account);
        let publish = match existing {
            None => true,
            Some(existing) => {
                let remote_exp = parse_iso8601(&existing.expires).unwrap_or(0.0);
                local_exp > remote_exp
                    || ((existing.kind != kind || existing.id != id) && local_exp >= remote_exp)
            }
        };
        if publish {
            let reg = PushRegistration { kind, id, expires, at: next_at(existing.map_or(0, |e| e.at)) };
            sync.set_push_registration(&account, &reg).await.map_err(map_error)?;
        }
    }

    if issued_changed {
        // A sign-in or refresh since this pass read the file stays.
        Issued::update(pass.support_directory, |current| {
            for (account, at) in &issued.issued {
                let kept = current.issued.entry(account.clone()).or_default();
                *kept = (*kept).max(*at);
            }
            current.push_hash = issued.push_hash.clone();
            current.push_at = issued.push_at;
            true
        })?;
    }

    // This device's credentials, sealed to each device that may have them; withdrawn for
    // accounts removed and from devices removed from the group (MS-396).
    let sign_ins = pass.host.keychain().load().map_err(|error| EngineError::failed(error.to_string()))?;
    // `recipients` was computed above.
    for record in pass.host.accounts() {
        let (Some(refresh_token), Some(client)) =
            (sign_ins.refresh_tokens.get(&record.id), sign_ins.clients.get(&record.id))
        else {
            continue;
        };
        if snapshot.accounts.get(&record.id).is_none_or(|stamped| stamped.value.is_none()) {
            continue;
        }
        let credential = Credential { refresh_token: refresh_token.clone(), client: client.clone() };
        // Held from before device sync knew of it: older than any sign-in.
        let mine = issued.issued.get(&record.id).copied().unwrap_or(pass.join_at);
        for (recipient, to) in &recipients {
            let slot = format!("{recipient}/{}", record.id);
            if snapshot.pending.contains(&format!("v1/cred/{slot}")) {
                continue;
            }
            let existing = snapshot.credentials.get(&slot);
            let send = match existing {
                None => true,
                Some(existing) if existing.sealed.is_none() => mine > existing.at,
                Some(existing) => existing.issued < mine || (existing.issued == mine && existing.to != hex(to)),
            };
            if !send {
                continue;
            }
            let sealed = SealedCredential {
                to: hex(to),
                sealed: Some(seal(to, recipient, &record.id, &credential).map_err(EngineError::failed)?),
                issued: mine,
                at: next_at(existing.map_or(0, |existing| existing.at)),
            };
            sync.set_credential(recipient, &record.id, &sealed).await.map_err(map_error)?;
        }
    }
    for (slot, existing) in &snapshot.credentials {
        let Some((recipient, account)) = slot.split_once('/') else { continue };
        if existing.sealed.is_none() || snapshot.pending.contains(&format!("v1/cred/{slot}")) {
            continue;
        }
        let removed = snapshot.accounts.get(account).is_some_and(|stamped| stamped.value.is_none())
            || snapshot.removed.contains_key(recipient);
        if removed {
            let withdrawn = SealedCredential {
                to: existing.to.clone(),
                sealed: None,
                issued: existing.issued,
                at: next_at(existing.at),
            };
            sync.set_credential(recipient, account, &withdrawn).await.map_err(map_error)?;
        }
    }
    let drop_key = seal_drop_key(sync, &snapshot, &key, pass.me, next_at).await?;
    Ok(Reconciled { bridged, drop_key })
}

/// What the account a drop key is sealed for is named in its associated data.
fn drop_account(epoch: u64) -> String {
    format!("#drop/{epoch}")
}

/// The cloud drop key of the latest removal (MS-396), sealed on to every device that gets the
/// accounts and to this one: opened from this device's slot, or made here when this device made
/// that removal and has none yet. A removal re-admitted since doesn't bring an older key back.
async fn seal_drop_key(
    sync: &PeerSync,
    snapshot: &Snapshot,
    key: &CredentialKey,
    me: &str,
    next_at: &mut (dyn FnMut(u64) -> u64 + Send),
) -> Result<DropKey, EngineError> {
    let removal = snapshot.removed.values().max_by_key(|removal| removal.at);
    let sealed_epoch = snapshot.drop_keys.values().map(|sealed| sealed.epoch).max();
    let Some(epoch) = removal.map(|removal| removal.at).max(sealed_epoch) else { return Ok(DropKey::Original) };
    if snapshot.pending.contains(&format!("v1/drop/{me}")) {
        return Ok(DropKey::Waiting);
    }
    let opened = snapshot
        .drop_keys
        .get(me)
        .filter(|sealed| sealed.epoch == epoch && sealed.to == hex(&key.public()))
        .and_then(|sealed| key.open::<String>(me, &drop_account(epoch), &sealed.sealed))
        .and_then(|secret| <[u8; 32]>::try_from(unhex(&secret)?).ok());
    let drop_key = match opened {
        Some(drop_key) => drop_key,
        None if removal.is_some_and(|removal| removal.at == epoch && removal.by == me) => {
            let mut drop_key = [0u8; 32];
            getrandom::fill(&mut drop_key).map_err(|error| EngineError::failed(error.to_string()))?;
            drop_key
        }
        None => return Ok(DropKey::Waiting),
    };
    let mut holders = recipients(snapshot, me);
    holders.push((me.to_string(), key.public()));
    for (recipient, to) in holders {
        if snapshot.pending.contains(&format!("v1/drop/{recipient}")) {
            continue;
        }
        let existing = snapshot.drop_keys.get(&recipient);
        if existing.is_some_and(|existing| existing.epoch == epoch && existing.to == hex(&to)) {
            continue;
        }
        let sealed = SealedDropKey {
            to: hex(&to),
            sealed: seal(&to, &recipient, &drop_account(epoch), &hex(&drop_key)).map_err(EngineError::failed)?,
            epoch,
            at: next_at(existing.map_or(0, |existing| existing.at)),
        };
        sync.set_drop_key(&recipient, &sealed).await.map_err(map_error)?;
    }
    Ok(DropKey::Rotated(drop_key))
}

/// The devices this device seals its credentials to, with their verified credential keys.
fn recipients(snapshot: &Snapshot, me: &str) -> Vec<(String, [u8; 32])> {
    snapshot
        .device_keys
        .iter()
        .filter(|(id, _)| id.as_str() != me && receives(snapshot, id))
        .filter_map(|(id, announced)| Some((id.clone(), announced.verified(id)?)))
        .collect()
}

/// Whether the device `id` gets the group's accounts (MS-376, the user's choice 1D): a device of
/// the group admitted it (MS-380), which takes a one-time pairing code, none removed it since
/// (MS-396), and it announced a credential key.
pub(crate) fn receives(snapshot: &Snapshot, id: &str) -> bool {
    snapshot.admitted.contains_key(id)
        && snapshot.device_keys.get(id).is_some_and(|announced| announced.verified(id).is_some())
}

/// Whether `host` has every account `snapshot` holds, each with a saved sign-in.
pub(crate) fn received(snapshot: &Snapshot, host: &dyn AccountHost) -> bool {
    let Ok(sign_ins) = host.keychain().load() else { return false };
    let local: BTreeSet<String> = host.accounts().into_iter().map(|record| record.id).collect();
    snapshot
        .accounts
        .iter()
        .filter(|(_, stamped)| stamped.value.is_some())
        .all(|(id, _)| local.contains(id) && sign_ins.refresh_tokens.contains_key(id))
}

/// Whether each of `host`'s accounts with a saved sign-in is sealed to every other device that
/// gets the accounts, in `snapshot`.
pub(crate) fn handed_over(snapshot: &Snapshot, me: &str, host: &dyn AccountHost) -> bool {
    let Ok(sign_ins) = host.keychain().load() else { return false };
    let recipients = recipients(snapshot, me);
    host.accounts().iter().filter(|record| sign_ins.refresh_tokens.contains_key(&record.id)).all(|record| {
        recipients.iter().all(|(recipient, key)| {
            snapshot
                .credentials
                .get(&format!("{recipient}/{}", record.id))
                .is_some_and(|sealed| sealed.sealed.is_some() && sealed.to == hex(key))
        })
    })
}

/// This device's records as the group keeps them, by id.
fn local_records(host: &dyn AccountHost) -> BTreeMap<String, Value> {
    host.accounts()
        .into_iter()
        .filter_map(|record| Some((record.id.clone(), serde_json::to_value(&record).ok()?)))
        .collect()
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

fn map_error(error: crate::peer_sync::PeerSyncError) -> EngineError {
    EngineError::failed(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credential() -> Credential {
        Credential {
            refresh_token: "1//refresh".into(),
            client: OAuthClient { id: "client".into(), secret: Some("secret".into()) },
        }
    }

    #[test]
    fn only_the_recipient_opens_a_credential_for_its_slot() {
        let recipient = CredentialKey::from_secret([3; 32]);
        let other = CredentialKey::from_secret([4; 32]);
        let sealed = seal(&recipient.public(), "device-b", "me@x.com", &credential()).unwrap();
        // Nothing of the token or the client secret shows.
        let raw = base64::engine::general_purpose::STANDARD.decode(&sealed).unwrap();
        assert!(!raw.windows(7).any(|window| window == b"refresh" || window == b"secret\""));
        assert_eq!(recipient.open("device-b", "me@x.com", &sealed), Some(credential()));
        // Another device's key, another slot or another account opens nothing.
        assert_eq!(other.open::<Credential>("device-b", "me@x.com", &sealed), None);
        assert_eq!(recipient.open::<Credential>("device-c", "me@x.com", &sealed), None);
        assert_eq!(recipient.open::<Credential>("device-b", "you@x.com", &sealed), None);
        // A damaged one neither.
        let mut damaged = raw.clone();
        *damaged.last_mut().unwrap() ^= 1;
        let damaged = base64::engine::general_purpose::STANDARD.encode(damaged);
        assert_eq!(recipient.open::<Credential>("device-b", "me@x.com", &damaged), None);
        // A key of low order is refused rather than sealed to.
        assert!(seal(&[0; 32], "device-b", "me@x.com", &credential()).is_err());
    }

    #[test]
    fn a_rotated_token_goes_out_at_most_once_a_day() {
        let directory = std::env::temp_dir().join(format!("mailstream-issued-{}-{}", std::process::id(), crate::testkit::unique()));
        // Held from before device sync recorded anything: the first rotation goes out.
        assert!(rotated(&directory, "me@x.com", 1_000).unwrap());
        assert!(!rotated(&directory, "me@x.com", 1_000 + ROTATED_RESEND - 1).unwrap());
        assert!(rotated(&directory, "me@x.com", 1_000 + ROTATED_RESEND).unwrap());
        // A sign-in counts as issued too; other accounts keep their own day.
        signed_in(&directory, "me@x.com", 5 * ROTATED_RESEND).unwrap();
        assert!(!rotated(&directory, "me@x.com", 5 * ROTATED_RESEND + 1).unwrap());
        assert!(rotated(&directory, "you@x.com", 5 * ROTATED_RESEND + 1).unwrap());
        let issued = Issued::read(&directory).issued;
        assert_eq!((issued["me@x.com"], issued["you@x.com"]), (5 * ROTATED_RESEND, 5 * ROTATED_RESEND + 1));
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn keeps_the_key_in_the_credential_store() {
        let name = format!("mailstream-credkey-{}-{}", std::process::id(), crate::testkit::unique());
        let directory = std::env::temp_dir().join(&name);
        let keychain = Keychain::new(format!("dev.mailstream.test.{name}"), &directory);
        let first = CredentialKey::load_or_create(&keychain).unwrap();
        let again = CredentialKey::load_or_create(&keychain).unwrap();
        assert_eq!(first.public(), again.public());
        assert_ne!(first.public(), [0; 32]);
        keychain.forget_device_key().unwrap();
        assert_ne!(CredentialKey::load_or_create(&keychain).unwrap().public(), first.public());
        keychain.forget_device_key().unwrap();
        let _ = std::fs::remove_dir_all(directory);
    }
}
