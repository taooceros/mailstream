//! "Waiting on you" past the loaded listings (MS-548): the Smart Inbox lists every inbox
//! conversation whose tag waits on the user, however far this device has paged its inbox. Tags
//! reach every device of the group (device sync) while each device lists only the mail it has
//! loaded, so a waiting tag whose message no loaded listing holds is looked up at the provider:
//! a search by Message-ID per inbox and chunk of tags, then one batch for the threads it found
//! (`Backend::latest_in`), at interactive priority, since the list waits on it. A message found
//! still in the inbox and still the newest of its thread is held here, by inbox, and kept in
//! mail.db (`waitingMail`) with when each tag was looked up, so a launch or a refresh lists it
//! without asking again; a tag is looked up again after `RECHECK`.
//!
//! Held mail lists only with `mail.list --waiting` over inboxes, threaded with the loaded mail;
//! the inbox's own pages never list it, so paging stays as the provider has it. It follows the
//! user's actions as listed mail does (`actions.rs`), Gmail's history drops what left the inbox
//! elsewhere at no cost (`reconcile_waiting`), and what a listing reaches or whose tag stops
//! waiting is let go.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::{AgentListing, Cursor, Mail, State};
use crate::api::Priority;
use crate::model::{Conversation, Date, Envelope, Mailbox, MailboxKey, MailboxRole, now};

/// How long a tag looked up, found or not, waits before it is looked up again.
const RECHECK: f64 = 60.0 * 60.0;
/// How long after a failed lookup the providers are asked again.
const RETRY: f64 = 60.0;

/// Inbox mail waiting on the user that the listings haven't reached.
#[derive(Debug, Default)]
pub(super) struct Held {
    /// What lookups found, by inbox.
    found: HashMap<MailboxKey, Vec<Arc<Envelope>>>,
    /// When each waiting tag (`tagging::key`) was last looked up, found or not.
    checked: HashMap<String, Date>,
    checking: bool,
    /// No lookup before this, after one failed.
    retry_at: Option<Date>,
    /// Whether `waitingMail` has been read from mail.db.
    restored: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    found: Vec<SavedInbox>,
    checked: HashMap<String, Date>,
}

#[derive(Serialize, Deserialize)]
struct SavedInbox {
    account: String,
    mailbox: String,
    envelopes: Vec<Envelope>,
}

impl Held {
    pub(super) fn envelopes(&self, key: &MailboxKey) -> &[Arc<Envelope>] {
        self.found.get(key).map_or(&[], Vec::as_slice)
    }

    /// Changes the held envelopes `ids` of `key` in place; whether any was held.
    pub(super) fn update(&mut self, key: &MailboxKey, ids: &HashSet<&str>, change: &impl Fn(&mut Envelope)) -> bool {
        let Some(held) = self.found.get_mut(key) else { return false };
        let mut changed = false;
        for envelope in held.iter_mut().filter(|envelope| ids.contains(envelope.id.as_str())) {
            let mut updated = (**envelope).clone();
            change(&mut updated);
            *envelope = Arc::new(updated);
            changed = true;
        }
        changed
    }

    /// Lets go of the envelopes `ids` of `key`; whether any was held.
    pub(super) fn remove(&mut self, key: &MailboxKey, ids: &[String]) -> bool {
        let Some(held) = self.found.get_mut(key) else { return false };
        let before = held.len();
        held.retain(|envelope| !ids.contains(&envelope.id));
        before != held.len()
    }

    /// Holds `envelope` of `key` (an action's undo putting back mail older than the listing).
    pub(super) fn insert(&mut self, key: &MailboxKey, envelope: Arc<Envelope>) {
        let held = self.found.entry(key.clone()).or_default();
        if !held.iter().any(|kept| kept.id == envelope.id) {
            held.push(envelope);
        }
    }
}

impl Mail {
    async fn ensure_waiting_restored(&self) {
        if self.state().waiting.restored {
            return;
        }
        let saved: Saved = self.cache.load_waiting_mail().await.unwrap_or_default();
        let mut state = self.state();
        let held = &mut state.waiting;
        if held.restored {
            return;
        }
        held.restored = true;
        for inbox in saved.found {
            let key = MailboxKey::new(&inbox.account, &inbox.mailbox);
            for envelope in inbox.envelopes {
                held.insert(&key, Arc::new(envelope));
            }
        }
        for (tag, at) in saved.checked {
            held.checked.entry(tag).or_insert(at);
        }
    }

    pub(super) fn save_waiting(&self, state: &State) {
        let held = &state.waiting;
        let saved = Saved {
            found: held
                .found
                .iter()
                .filter(|(_, envelopes)| !envelopes.is_empty())
                .map(|(key, envelopes)| SavedInbox {
                    account: key.account.clone(),
                    mailbox: key.mailbox.clone(),
                    envelopes: envelopes.iter().map(|envelope| (**envelope).clone()).collect(),
                })
                .collect(),
            checked: held.checked.clone(),
        };
        self.cache.save_waiting_mail(&saved);
    }

    /// Lets go of held mail a listing holds now, whose tag no longer waits or whose account is
    /// gone, and of the lookups of tags that no longer wait; answers the waiting tags to look up
    /// now: those of mail no listing holds that weren't looked up within `RECHECK`. A tag of a
    /// message without a Message-ID (`<account>/<mailbox>/<id>`) can't be searched for and is
    /// left out.
    fn prune_waiting(&self, state: &mut State, waiting: &HashSet<String>) -> Vec<String> {
        let listed: HashSet<&str> = state
            .listings
            .values()
            .flat_map(|listing| listing.envelopes.iter().filter_map(|envelope| envelope.message_id.as_deref()))
            .collect();
        let own_keys: Vec<String> = state.accounts.iter().map(|account| format!("{}/", account.name)).collect();
        let at = now();
        let held = &mut state.waiting;
        let mut changed = false;
        for (key, envelopes) in &mut held.found {
            let in_listing: HashSet<&str> = state
                .listings
                .get(key)
                .map(|listing| listing.envelopes.iter().map(|envelope| envelope.id.as_str()).collect())
                .unwrap_or_default();
            let before = envelopes.len();
            envelopes.retain(|envelope| {
                !in_listing.contains(envelope.id.as_str())
                    && envelope.message_id.as_ref().is_some_and(|message_id| waiting.contains(message_id))
            });
            changed |= before != envelopes.len();
        }
        let before = held.found.len();
        held.found.retain(|key, envelopes| {
            !envelopes.is_empty() && state.accounts.iter().any(|account| account.name == key.account)
        });
        changed |= before != held.found.len();
        let before = held.checked.len();
        held.checked.retain(|tag, _| waiting.contains(tag));
        changed |= before != held.checked.len();
        let mut due: Vec<String> = waiting
            .iter()
            .filter(|tag| {
                !listed.contains(tag.as_str())
                    && !own_keys.iter().any(|prefix| tag.starts_with(prefix.as_str()))
                    && held.checked.get(*tag).is_none_or(|checked| at - checked > RECHECK)
            })
            .cloned()
            .collect();
        due.sort();
        if changed {
            self.save_waiting(state);
        }
        due
    }

    /// Updates held Gmail mail from the history the account's listings keep current, dropping
    /// what left the inbox (zero network; `Backend::reconcile_cached`).
    async fn reconcile_waiting(&self) {
        let held: Vec<(MailboxKey, Vec<Arc<Envelope>>)> =
            self.state().waiting.found.iter().map(|(key, envelopes)| (key.clone(), envelopes.clone())).collect();
        let mut updates = Vec::new();
        for (key, envelopes) in held {
            let Some(backend) = self.backend(&key.account) else { continue };
            let changed = backend.reconcile_cached(&key.mailbox, &envelopes).await;
            if !changed.is_empty() {
                updates.push((key, changed));
            }
        }
        if updates.is_empty() {
            return;
        }
        let mut state = self.state();
        for (key, changed) in updates {
            let Some(envelopes) = state.waiting.found.get_mut(&key) else { continue };
            envelopes.retain_mut(|envelope| match changed.get(&envelope.id) {
                Some(Some(updated)) => {
                    *envelope = updated.clone();
                    true
                }
                Some(None) => false,
                None => true,
            });
        }
        self.save_waiting(&state);
    }

    /// Looks up `due` in the background unless a lookup is running or failed a moment ago; the
    /// inbox lists again once held mail changed.
    fn check_waiting(self: &Arc<Self>, due: Vec<String>) {
        if !self.start_waiting_lookup(&due) {
            return;
        }
        let mail = self.clone();
        tokio::spawn(async move { mail.look_up_waiting(due).await });
    }

    fn start_waiting_lookup(&self, due: &[String]) -> bool {
        if due.is_empty() {
            return false;
        }
        let mut state = self.state();
        let held = &mut state.waiting;
        if held.checking || held.retry_at.is_some_and(|at| now() < at) {
            return false;
        }
        held.checking = true;
        true
    }

    /// Asks every inbox for `due` at once (`Backend::latest_in`): what an inbox answers replaces
    /// what was held of `due` there; the tags count as looked up once every inbox answered.
    async fn look_up_waiting(self: &Arc<Self>, due: Vec<String>) {
        let inboxes: Vec<(MailboxKey, Vec<String>)> = {
            let state = self.state();
            Self::unified_mailboxes(&state, MailboxRole::Inbox)
                .into_iter()
                .map(|key| {
                    let skip: Vec<String> = [MailboxRole::Drafts, MailboxRole::Trash, MailboxRole::Junk]
                        .into_iter()
                        .filter_map(|role| Self::mailbox_with_role(&state, &key.account, role).map(|mailbox| mailbox.id.clone()))
                        .collect();
                    (key, skip)
                })
                .collect()
        };
        let asks: Vec<_> = inboxes
            .into_iter()
            .filter_map(|(key, skip)| self.backend(&key.account).map(|backend| (key, backend, skip)))
            .collect();
        let due = &due;
        let answers = futures::future::join_all(asks.into_iter().map(|(key, backend, skip)| async move {
            let found = backend.latest_in(&key.mailbox, due, &skip, Priority::Interactive).await;
            (key, found)
        }))
        .await;
        let mut state = self.state();
        let at = now();
        let mut failed = false;
        let mut changed = false;
        for (key, found) in answers {
            let Ok(found) = found else {
                failed = true;
                continue;
            };
            let listed: HashSet<&str> = state
                .listings
                .get(&key)
                .map(|listing| listing.envelopes.iter().map(|envelope| envelope.id.as_str()).collect())
                .unwrap_or_default();
            let found: Vec<Arc<Envelope>> =
                found.into_iter().filter(|envelope| !listed.contains(envelope.id.as_str())).map(Arc::new).collect();
            let held = state.waiting.found.entry(key).or_default();
            let before: Vec<Arc<Envelope>> = held.clone();
            held.retain(|envelope| envelope.message_id.as_ref().is_none_or(|message_id| !due.contains(message_id)));
            for envelope in found {
                if !held.iter().any(|kept| kept.id == envelope.id) {
                    held.push(envelope);
                }
            }
            changed |= *held != before;
        }
        let held = &mut state.waiting;
        held.checking = false;
        if failed {
            held.retry_at = Some(at + RETRY);
        } else {
            held.retry_at = None;
            for tag in due {
                held.checked.insert(tag.clone(), at);
            }
        }
        self.save_waiting(&state);
        drop(state);
        if changed {
            self.conversations_changed();
        }
    }

    /// `mail.list --waiting` over inboxes: every conversation of `keys` that passes `include`,
    /// newest first, from the loaded listings and the mail held here alike, paged by `cursor`
    /// alone. Unless `cached`, the providers' first pages are fetched first and the waiting tags
    /// due are looked up before it answers; with `cached`, they are looked up in the background.
    pub(super) async fn waiting_listing(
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
        self.ensure_waiting_restored().await;
        self.tagging.restore().await;
        if !cached {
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
        self.reconcile_waiting().await;
        let waiting = self.tagging.waiting_keys();
        let due = self.prune_waiting(&mut self.state(), &waiting);
        if cached {
            self.check_waiting(due);
        } else if self.start_waiting_lookup(&due) {
            self.look_up_waiting(due).await;
        }
        let mut listing = {
            let state = self.state();
            let fetched: Vec<(MailboxKey, Vec<Arc<Envelope>>)> = keys
                .iter()
                .map(|key| {
                    let mut envelopes = Self::loaded_envelopes(&state, key);
                    envelopes.extend(state.waiting.envelopes(key).iter().cloned());
                    (key.clone(), envelopes)
                })
                .collect();
            let listed = Self::threads(&state, &fetched, &context, failures, true);
            let matching: Vec<Conversation> =
                listed.conversations.iter().filter(|conversation| include(&state, conversation)).cloned().collect();
            let start = cursor.map_or(0, |cursor| cursor.start(&matching));
            let end = (start + limit).min(matching.len());
            let page: Vec<Conversation> = matching[start..end].to_vec();
            let next = if matching.len() > end { page.last().map(Cursor::after) } else { None };
            AgentListing { conversations: page, next, ..listed }
        };
        self.check_started(std::mem::take(&mut listing.due));
        listing
    }
}
