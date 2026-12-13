//! AI tags synced with the server (MS-172), for every Gmail and Outlook account but those
//! `aiTagging.localOnlyAccounts` lists (MS-341): a conversation's tag lives on its messages as
//! provider tags (Gmail user labels, Outlook categories) named as the app shows them: People,
//! Notifications, Newsletters, Invitations and Waiting on you, and each topic label as
//! `Mailstream/<topic>` (in Gmail a label nested under Mailstream). The five names have no prefix:
//! names match the account's labels in any case, so a label of that name the user already has
//! is the one used. Labels and categories are never deleted; a change only puts them on messages
//! or takes them off.
//!
//! Both ways, going by the conversation's latest message (the tag's key, `tagging::key`):
//! - the server has a tag this engine lacks: it is taken from there, topic labels included, and
//!   the AI tagger leaves the conversation alone, so each conversation is tagged once across the
//!   user's devices;
//! - a tag made or corrected here (`synced` false, topic labels included) goes to the server,
//!   onto every message of the conversation, replacing the other names sync owns there;
//! - the server changed a tag already synced (another device, or the user in Gmail or Outlook):
//!   the server's category, ask and topic labels win; a tag taken off there altogether stays here
//!   and isn't put back;
//! - an ask that lapsed here (`waitingUntil`) takes Waiting on you off the server.
//!
//! The waiting deadline stays on the device that tagged (a label per date would flood the
//! label list), and every label sync doesn't own stays as it is.
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::model::{Conversation, Date, MessageRef};
use crate::tagging::{Category, ConversationTag, label_text};

/// The provider tag of a conversation waiting on the user (the list's "Waiting on you").
pub const WAITING: &str = "Waiting on you";

/// The names sync puts on messages or takes off besides topic labels (`TOPIC_PREFIX`); other
/// labels are never touched.
pub const NAMES: [&str; 5] = ["People", "Notifications", "Newsletters", "Invitations", WAITING];

/// What a topic label's provider tag starts with: `Mailstream/Finance`.
pub const TOPIC_PREFIX: &str = "Mailstream/";

/// The provider tag of `category`, as the list's sections name it.
pub fn category_name(category: Category) -> &'static str {
    match category {
        Category::People => NAMES[0],
        Category::Notification => NAMES[1],
        Category::Newsletter => NAMES[2],
        Category::Invitation => NAMES[3],
    }
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// The topic label a provider tag names (`Mailstream/<topic>`, the prefix in any case).
fn topic(tag: &str) -> Option<String> {
    let rest = tag.get(..TOPIC_PREFIX.len()).filter(|prefix| prefix.eq_ignore_ascii_case(TOPIC_PREFIX))?;
    label_text(&tag[rest.len()..])
}

/// Sync puts `tag` on messages or takes it off: one of `NAMES` or a topic label.
fn owned(tag: &str) -> bool {
    NAMES.iter().any(|name| same(tag, name)) || topic(tag).is_some()
}

/// The same topic labels, in any order and case.
pub(crate) fn same_topics(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().all(|label| b.iter().any(|other| same(label, other)))
}

/// What a message's provider tags say: the categories named (in `Category::ALL` order), whether
/// it waits on the user, and its topic labels (at most two, in the server's order).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerTag {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<Category>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waiting: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<String>,
}

impl ServerTag {
    /// Same categories, waiting flag, and topic labels (in any order and case).
    pub fn same_as(&self, other: &Self) -> bool {
        self.categories == other.categories && self.waiting == other.waiting && same_topics(&self.topics, &other.topics)
    }

    /// Whether this server tag matches `local` as synced at `now`.
    pub fn matches_local(&self, local: &ConversationTag, now: Date) -> bool {
        let waiting = local.is_waiting(now);
        self.categories == [local.category]
            && (self.waiting && local.category != Category::Newsletter) == waiting
            && same_topics(&self.topics, &local.labels)
    }

    /// The server tag that `local` represents at `now`.
    pub fn from_local(local: &ConversationTag, now: Date) -> Self {
        Self {
            categories: vec![local.category],
            waiting: local.is_waiting(now),
            topics: local.labels.clone(),
        }
    }
}

pub fn server_tag(tags: &BTreeSet<String>) -> ServerTag {
    let named = |name: &str| tags.iter().any(|tag| same(tag, name));
    let mut topics: Vec<String> = Vec::new();
    for label in tags.iter().filter_map(|tag| topic(tag)) {
        if topics.len() < 2 && !topics.iter().any(|kept| same(kept, &label)) {
            topics.push(label);
        }
    }
    ServerTag {
        categories: Category::ALL.into_iter().filter(|category| named(category_name(*category))).collect(),
        waiting: named(WAITING),
        topics,
    }
}

/// The names `tag` puts on the server at `now`: its category, Waiting on you while it waits, and
/// its topic labels.
pub fn names(tag: &ConversationTag, now: Date) -> Vec<String> {
    let mut names = vec![category_name(tag.category).to_string()];
    if tag.is_waiting(now) {
        names.push(WAITING.to_string());
    }
    names.extend(tag.labels.iter().map(|label| format!("{TOPIC_PREFIX}{label}")));
    names
}

/// What one conversation needs.
#[derive(Debug, PartialEq)]
pub enum Step {
    Keep,
    /// Take this tag from the server.
    Adopt(ConversationTag),
    /// Put the local tag on the server.
    Push,
}

/// The step for a conversation tagged `local` here whose latest message carries `server`.
/// `adopt_untagged` is false while retagging, when the tagger tags afresh and its tags replace
/// the server's.
pub fn reconcile(local: Option<&ConversationTag>, server: &BTreeSet<String>, now: Date, adopt_untagged: bool) -> Step {
    let server = server_tag(server);
    let Some(local) = local else {
        let Some(&category) = server.categories.first() else { return Step::Keep };
        if !adopt_untagged {
            return Step::Keep;
        }
        return Step::Adopt(ConversationTag {
            category,
            to_respond: server.waiting && category != Category::Newsletter,
            labels: server.topics,
            waiting_until: None,
            // Two categories on the server: this one goes back alone.
            synced: server.categories.len() == 1,
            manual: false,
        });
    };
    if !local.synced {
        return Step::Push;
    }
    // Taken off on the server: left here, and not put back.
    if server.categories.is_empty() {
        return Step::Keep;
    }
    let waiting = local.is_waiting(now);
    if server.categories == [local.category] {
        if server.waiting && local.to_respond && !waiting {
            return Step::Push;
        }
    } else if server.categories.contains(&local.category) {
        // Two devices tagged at once: ours goes back alone; the other takes it from there.
        return Step::Push;
    }
    let category = if server.categories.contains(&local.category) { local.category } else { server.categories[0] };
    let to_respond = server.waiting && category != Category::Newsletter;
    let topics_unchanged = same_topics(&local.labels, &server.topics);
    let tag = ConversationTag {
        category,
        to_respond,
        labels: if topics_unchanged { local.labels.clone() } else { server.topics },
        // A deadline only this device knows holds while the server agrees the ask waits.
        waiting_until: if to_respond && waiting { local.waiting_until } else { None },
        synced: true,
        // Only Waiting on you changed on the server: the user's manual choice here stays theirs.
        manual: local.manual && category == local.category && topics_unchanged,
    };
    let unchanged = tag.category == local.category && to_respond == waiting && topics_unchanged;
    if unchanged { Step::Keep } else { Step::Adopt(tag) }
}

/// Maximum number of pre-edit stale server tags retained per conversation while waiting for a
/// paired device's delayed server push (MS-516).
const MAX_STALE_BASELINES: usize = 8;

/// Pre-edit server tag baseline persisted in `mail.db` (`tag_remote_baselines`, MS-516) when a
/// tag is adopted via iroh (`sync_apply_remote`) and has not yet been confirmed on the server.
///
/// Prevents a delayed server push on the originating device (> `PUSH_GRACE`, offline, throttled,
/// or restarted) from causing a paired device to adopt stale server tags and bounce them back
/// with a newer LWW timestamp, while still adopting genuine external edits made directly on the
/// server (e.g. Gmail web UI or another non-Mailstream client).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteBaseline {
    /// Known server tag states that pre-date the remote-adopted tag.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stale: Vec<ServerTag>,
    /// Whether this device has already observed a pre-edit server state for the conversation.
    /// When false (e.g. iroh synced before the first server listing loaded), the first
    /// non-matching server tag observed is captured into `stale` rather than adopted.
    #[serde(rename = "observedServer", default, skip_serializing_if = "std::ops::Not::not")]
    pub observed_server: bool,
}

impl RemoteBaseline {
    pub fn is_stale(&self, server: &ServerTag) -> bool {
        self.stale.iter().any(|known| known.same_as(server))
    }

    pub fn add_stale(&mut self, server: ServerTag) {
        if server.categories.is_empty() || self.is_stale(&server) {
            return;
        }
        if self.stale.len() >= MAX_STALE_BASELINES {
            // Preserve index 0 (the earliest known pre-edit server baseline) and evict the oldest
            // intermediate entry so the original server tag is never lost during repeated edits.
            self.stale.remove(1);
        }
        self.stale.push(server);
    }

    pub fn retain_not_matching(&mut self, local: &ConversationTag, now: Date) {
        self.stale.retain(|known| !known.matches_local(local, now));
    }
}

/// Outcome of checking a remote-adopted tag's [`RemoteBaseline`] against the current server tags
/// before running [`reconcile`] (MS-516).
#[derive(Debug, PartialEq, Eq)]
pub enum RemoteReconcile {
    /// The server now matches the local remote-adopted tag: confirm and drop the baseline.
    Confirmed,
    /// The server still shows a known stale baseline (or no tag, or we just captured the initial
    /// server tag): keep the local tag; persist the updated baseline when `Some`.
    Keep(Option<RemoteBaseline>),
    /// The server shows a genuinely different tag outside the known stale baseline: drop the
    /// baseline and let [`reconcile`] decide (`Step::Adopt` or `Step::Push`).
    Changed,
}

pub fn reconcile_remote(
    local: &ConversationTag,
    server: &BTreeSet<String>,
    baseline: &RemoteBaseline,
    in_grace: bool,
    now: Date,
) -> RemoteReconcile {
    let server = server_tag(server);
    if server.matches_local(local, now) {
        return RemoteReconcile::Confirmed;
    }
    if !baseline.observed_server {
        let mut updated = baseline.clone();
        updated.observed_server = true;
        if !server.categories.is_empty() {
            updated.add_stale(server);
        }
        return RemoteReconcile::Keep(Some(updated));
    }
    if in_grace {
        return RemoteReconcile::Keep(None);
    }
    if server.categories.is_empty() || baseline.is_stale(&server) {
        return RemoteReconcile::Keep(None);
    }
    RemoteReconcile::Changed
}

/// One message's change towards `desired`: the names to add, and those of its tags sync owns
/// (`NAMES`, topic labels) to take off (as the server spells them), names matching in any case.
pub fn change(current: &BTreeSet<String>, desired: &[String]) -> (Vec<String>, Vec<String>) {
    let add = desired.iter().filter(|name| !current.iter().any(|tag| same(tag, name))).cloned().collect();
    let remove = current
        .iter()
        .filter(|tag| owned(tag) && !desired.iter().any(|name| same(tag, name)))
        .cloned()
        .collect();
    (add, remove)
}

/// Like [`change`], also removing any owned tags in `extra_remove` that are absent from `desired`
/// (from an earlier unconfirmed push that may or may not have landed before a newer edit).
pub fn change_with_extra(
    current: &BTreeSet<String>,
    extra_remove: &BTreeSet<String>,
    desired: &[String],
) -> (Vec<String>, Vec<String>) {
    let (add, mut remove) = change(current, desired);
    for tag in extra_remove {
        if owned(tag)
            && !desired.iter().any(|name| same(tag, name))
            && !remove.iter().any(|name| same(tag, name))
        {
            remove.push(tag.clone());
        }
    }
    (add, remove)
}

/// `before` with `remove` taken off and `add` put on, names matching in any case; what stays
/// keeps its place and spelling.
pub fn retagged(before: &[String], add: &[String], remove: &[String]) -> Vec<String> {
    let mut after: Vec<String> =
        before.iter().filter(|tag| !remove.iter().any(|name| same(tag, name))).cloned().collect();
    for name in add {
        if !after.iter().any(|tag| same(tag, name)) {
            after.push(name.clone());
        }
    }
    after
}

/// Locator and last-known server tags of one non-draft message in a pending tag push (MS-515).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPushMessage {
    pub account: String,
    pub mailbox: String,
    pub id: String,
    /// Provider tags confirmed on the server when the push was queued (skips redundant adds).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub tags: BTreeSet<String>,
    /// Owned provider tags that may also be on the server from an unconfirmed earlier edit
    /// (ensures they are removed if absent from the latest desired tag set).
    #[serde(rename = "extraRemove", default, skip_serializing_if = "BTreeSet::is_empty")]
    pub extra_remove: BTreeSet<String>,
}

impl PendingPushMessage {
    pub fn message_ref(&self) -> MessageRef {
        MessageRef { account: self.account.clone(), mailbox: self.mailbox.clone(), id: self.id.clone() }
    }
}

/// Persisted target of a tag push (`tag_pending_pushes` in `mail.db`, MS-515) so manual or CLI
/// edits on non-Inbox conversations still reach Gmail / Outlook after a restart or failed push.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPush {
    pub account: String,
    pub messages: Vec<PendingPushMessage>,
}

impl PendingPush {
    pub fn from_conversation(conversation: &Conversation) -> Self {
        let messages = conversation
            .messages
            .iter()
            .filter(|message| !message.envelope.is_draft())
            .map(|message| PendingPushMessage {
                account: message.account().to_string(),
                mailbox: message.mailbox().to_string(),
                id: message.id().to_string(),
                tags: message.envelope.tags.clone(),
                extra_remove: BTreeSet::new(),
            })
            .collect();
        Self { account: conversation.account.clone(), messages }
    }

    /// Merges an earlier unlanded push target with a fresh snapshot of the same conversation so
    /// edits made while a previous push was in flight (or optimistic envelopes cached before a
    /// crash) neither skip needed `add`s nor leave stale owned tags behind.
    pub fn merge(existing: &Self, fresh: Self) -> Self {
        let messages = fresh
            .messages
            .into_iter()
            .map(|mut next| {
                let Some(prev) = existing
                    .messages
                    .iter()
                    .find(|msg| msg.account == next.account && msg.id == next.id)
                else {
                    return next;
                };
                let confirmed: BTreeSet<String> = next
                    .tags
                    .iter()
                    .filter(|tag| prev.tags.iter().any(|old| same(old, tag)))
                    .cloned()
                    .collect();
                let mut extra_remove: BTreeSet<String> = BTreeSet::new();
                for tag in prev.tags.iter().chain(&prev.extra_remove).chain(&next.tags).chain(&next.extra_remove) {
                    if owned(tag)
                        && !confirmed.iter().any(|kept| same(kept, tag))
                        && !extra_remove.iter().any(|kept| same(kept, tag))
                    {
                        extra_remove.insert(tag.clone());
                    }
                }
                next.tags = confirmed;
                next.extra_remove = extra_remove;
                next
            })
            .collect();
        Self { account: fresh.account, messages }
    }
}

/// A conversation whose tag goes to the server.
#[derive(Clone, Debug)]
pub struct Push {
    pub key: String,
    /// The tag pushed; it counts as synced only while the local tag is still this one.
    pub tag: ConversationTag,
    pub target: PendingPush,
    /// The names it puts on every message (`names`).
    pub names: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: Date = 800_000_000.0;

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    fn strings(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    fn tag(category: Category, to_respond: bool, synced: bool) -> ConversationTag {
        ConversationTag { category, to_respond, labels: vec!["Finance".into()], waiting_until: None, synced, manual: false }
    }

    #[test]
    fn reads_the_servers_tags_in_any_case() {
        assert_eq!(
            server_tag(&set(&["newsletters", "Work", "WAITING ON YOU", "mailstream/Travel", "Mailstream/", "Mailstream"])),
            ServerTag { categories: vec![Category::Newsletter], waiting: true, topics: strings(&["Travel"]) }
        );
        assert_eq!(server_tag(&set(&["Receipts"])), ServerTag { categories: vec![], waiting: false, topics: vec![] });
        // At most two topics, each once.
        assert_eq!(
            server_tag(&set(&["Mailstream/A", "Mailstream/a", "Mailstream/B", "Mailstream/C"])).topics,
            strings(&["A", "B"])
        );
    }

    #[test]
    fn names_carry_the_topic_labels() {
        let mut waiting = tag(Category::People, true, false);
        waiting.labels.push("Travel".into());
        assert_eq!(names(&waiting, NOW), strings(&["People", WAITING, "Mailstream/Finance", "Mailstream/Travel"]));
        assert_eq!(names(&tag(Category::Newsletter, false, false), NOW), strings(&["Newsletters", "Mailstream/Finance"]));
    }

    #[test]
    fn adopts_what_the_server_has_and_pushes_what_it_lacks() {
        // Untagged here, tagged there: taken over with its topics, so the tagger leaves it alone.
        let adopted = reconcile(None, &set(&["people", WAITING, "Mailstream/Travel"]), NOW, true);
        assert_eq!(
            adopted,
            Step::Adopt(ConversationTag {
                category: Category::People,
                to_respond: true,
                labels: strings(&["Travel"]),
                waiting_until: None,
                synced: true,
                manual: false,
            })
        );
        // Newsletters never wait; retagging tags afresh; nothing there leaves it to the tagger,
        // topics alone included.
        assert!(matches!(
            reconcile(None, &set(&["Newsletters", WAITING]), NOW, true),
            Step::Adopt(ConversationTag { to_respond: false, .. })
        ));
        assert_eq!(reconcile(None, &set(&["People"]), NOW, false), Step::Keep);
        assert_eq!(reconcile(None, &set(&["Work"]), NOW, true), Step::Keep);
        assert_eq!(reconcile(None, &set(&["Mailstream/Travel"]), NOW, true), Step::Keep);
        // A tag made or corrected here goes there, whatever the server has.
        assert_eq!(reconcile(Some(&tag(Category::People, false, false)), &set(&["Notifications"]), NOW, true), Step::Push);
        assert_eq!(reconcile(Some(&tag(Category::People, false, false)), &set(&[]), NOW, true), Step::Push);
        assert_eq!(
            reconcile(Some(&tag(Category::People, false, false)), &set(&["People", "Mailstream/Finance"]), NOW, true),
            Step::Push
        );
    }

    #[test]
    fn follows_the_server_once_synced() {
        let synced = tag(Category::People, false, true);
        assert_eq!(reconcile(Some(&synced), &set(&["People", "mailstream/FINANCE"]), NOW, true), Step::Keep);
        // Taken off there altogether: left here, never put back.
        assert_eq!(reconcile(Some(&synced), &set(&["Work"]), NOW, true), Step::Keep);
        assert_eq!(reconcile(Some(&synced), &set(&["Mailstream/Travel"]), NOW, true), Step::Keep);
        // Changed there: the server wins, topic labels as they are there.
        assert_eq!(
            reconcile(Some(&synced), &set(&["Notifications", WAITING, "Mailstream/Finance"]), NOW, true),
            Step::Adopt(ConversationTag {
                category: Category::Notification,
                to_respond: true,
                labels: strings(&["Finance"]),
                waiting_until: None,
                synced: true,
                manual: false,
            })
        );
        // A topic added, or taken off, on another device.
        let mut two = synced.clone();
        two.labels = strings(&["Finance", "Travel"]);
        assert_eq!(
            reconcile(Some(&synced), &set(&["People", "Mailstream/Finance", "Mailstream/Travel"]), NOW, true),
            Step::Adopt(ConversationTag { labels: strings(&["Finance", "Travel"]), ..synced.clone() })
        );
        assert_eq!(reconcile(Some(&two), &set(&["People", "Mailstream/Travel", "Mailstream/Finance"]), NOW, true), Step::Keep);
        assert_eq!(
            reconcile(Some(&two), &set(&["People", "Mailstream/Travel"]), NOW, true),
            Step::Adopt(ConversationTag { labels: strings(&["Travel"]), ..synced.clone() })
        );
        assert_eq!(
            reconcile(Some(&synced), &set(&["People"]), NOW, true),
            Step::Adopt(ConversationTag { labels: vec![], ..synced.clone() })
        );
        // Resolved on another device.
        let mut waiting = ConversationTag { manual: true, ..tag(Category::People, true, true) };
        waiting.waiting_until = Some(NOW + 3600.0);
        assert!(matches!(
            reconcile(Some(&waiting), &set(&["People", "Mailstream/Finance"]), NOW, true),
            Step::Adopt(ConversationTag { to_respond: false, waiting_until: None, manual: true, .. })
        ));
        // Still waiting there: the deadline only this device knows stays.
        assert_eq!(reconcile(Some(&waiting), &set(&["People", WAITING, "Mailstream/Finance"]), NOW, true), Step::Keep);
        // Lapsed here: Waiting on you comes off the server.
        waiting.waiting_until = Some(NOW - 1.0);
        assert_eq!(reconcile(Some(&waiting), &set(&["People", WAITING, "Mailstream/Finance"]), NOW, true), Step::Push);
        assert_eq!(reconcile(Some(&waiting), &set(&["People", "Mailstream/Finance"]), NOW, true), Step::Keep);
        // Two categories (two devices at once): ours goes back alone.
        assert_eq!(reconcile(Some(&synced), &set(&["People", "Newsletters"]), NOW, true), Step::Push);
    }

    #[test]
    fn changes_only_the_names_sync_owns() {
        let current = set(&["notifications", "Work", WAITING, "Mailstream/Old", "mailstream/finance", "Mailstream"]);
        assert_eq!(
            change(&current, &strings(&["People", "Mailstream/Finance"])),
            (strings(&["People"]), strings(&["Mailstream/Old", WAITING, "notifications"]))
        );
        assert_eq!(
            change(&current, &strings(&["Notifications", WAITING, "Mailstream/Old", "Mailstream/Finance"])),
            (vec![], vec![])
        );
        assert_eq!(
            retagged(&strings(&["Red category", "newsletters"]), &strings(&["People", "red CATEGORY"]), &strings(&["Newsletters"])),
            strings(&["Red category", "People"])
        );
    }

    #[test]
    fn merges_unconfirmed_pending_pushes_without_losing_stale_owned_tags() {
        let msg = |tags: &[&str]| PendingPushMessage {
            account: "me@gmail.com".into(),
            mailbox: "[Gmail]/All Mail".into(),
            id: "a1".into(),
            tags: set(tags),
            extra_remove: BTreeSet::new(),
        };
        let original = PendingPush { account: "me@gmail.com".into(), messages: vec![msg(&["People", "Receipts", "Mailstream/Old"])] };
        // Edit 1 optimistically retagged envelope to Notifications + Mailstream/Mid while in flight.
        let optimistic =
            PendingPush { account: "me@gmail.com".into(), messages: vec![msg(&["Notifications", "Receipts", "Mailstream/Mid"])] };
        let merged = PendingPush::merge(&original, optimistic);
        assert_eq!(merged.messages[0].tags, set(&["Receipts"]));
        // Edit 2 wants Invitations + Mailstream/New: must add desired and remove BOTH original and optimistic owned tags, never Receipts.
        let (add, remove) =
            change_with_extra(&merged.messages[0].tags, &merged.messages[0].extra_remove, &strings(&["Invitations", "Mailstream/New"]));
        assert_eq!(add, strings(&["Invitations", "Mailstream/New"]));
        assert_eq!(
            remove.into_iter().collect::<BTreeSet<_>>(),
            set(&["People", "Notifications", "Mailstream/Old", "Mailstream/Mid"])
        );
        // Reverting back to People + Mailstream/Old still adds People + Mailstream/Old (in case Edit 1 landed) and removes Edit 1's labels.
        let (add_revert, remove_revert) =
            change_with_extra(&merged.messages[0].tags, &merged.messages[0].extra_remove, &strings(&["People", "Mailstream/Old"]));
        assert_eq!(add_revert, strings(&["People", "Mailstream/Old"]));
        assert_eq!(remove_revert.into_iter().collect::<BTreeSet<_>>(), set(&["Notifications", "Mailstream/Mid"]));
        // Merging identical snapshots keeps extra_remove empty.
        let unchanged = PendingPush::merge(&original, original.clone());
        assert_eq!(unchanged, original);
    }

    #[test]
    fn pending_push_from_conversation_skips_drafts_and_roundtrips_json() {
        use std::sync::Arc;
        use crate::model::{Envelope, MailMessage, MailboxKey, MailboxRole};

        let make = |id: &str, mailbox: &str, draft: bool, tags: &[&str]| MailMessage {
            key: Arc::new(MailboxKey::new("me@gmail.com", mailbox)),
            envelope: Arc::new(Envelope {
                id: id.into(),
                thread: Some("t-1".into()),
                message_id: Some(format!("{id}@x")),
                in_reply_to: vec![],
                flags: Envelope::flags(true, false, draft),
                subject: "Archived thread".into(),
                from: vec![],
                to: vec![],
                date: Some(NOW),
                size: 0,
                has_attachment: None,
                tags: set(tags),
                provider_category: None,
                important: false,
            }),
            role: if draft { MailboxRole::Drafts } else { MailboxRole::All },
        };
        let conv = Conversation::new(
            "me@gmail.com|a1@x".into(),
            "me@gmail.com".into(),
            vec![
                make("a1", "ALL", false, &["People", "Receipts"]),
                make("a2", "SENT", false, &["People"]),
                make("d3", "DRAFT", true, &["People"]),
            ],
        );
        let target = PendingPush::from_conversation(&conv);
        assert_eq!(target.account, "me@gmail.com");
        assert_eq!(target.messages.len(), 2);
        assert_eq!(target.messages[0].id, "a1");
        assert_eq!(target.messages[0].mailbox, "ALL");
        assert_eq!(target.messages[0].tags, set(&["People", "Receipts"]));
        assert_eq!(target.messages[1].id, "a2");
        assert_eq!(target.messages[1].mailbox, "SENT");
        let encoded = serde_json::to_vec(&target).unwrap();
        let decoded: PendingPush = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded, target);
    }

    #[test]
    fn remote_baseline_blocks_stale_server_tags_past_grace_and_adopts_external_edits() {
        let remote = ConversationTag {
            category: Category::Invitation,
            to_respond: true,
            labels: strings(&["Tax"]),
            waiting_until: None,
            synced: true,
            manual: true,
        };
        let mut baseline = RemoteBaseline { observed_server: true, stale: Vec::new() };
        baseline.add_stale(server_tag(&set(&["People", "Mailstream/Work"])));

        // Even after PUSH_GRACE expires (`in_grace = false`), stale pre-edit server tags are kept.
        assert_eq!(
            reconcile_remote(&remote, &set(&["people", "mailstream/WORK"]), &baseline, false, NOW),
            RemoteReconcile::Keep(None)
        );
        // Empty server tags are also kept without clearing the baseline.
        assert_eq!(reconcile_remote(&remote, &set(&["INBOX"]), &baseline, false, NOW), RemoteReconcile::Keep(None));

        // Genuine external server edit (different category or topics) is detected once past grace.
        assert_eq!(
            reconcile_remote(&remote, &set(&["Newsletters"]), &baseline, true, NOW),
            RemoteReconcile::Keep(None)
        );
        assert_eq!(
            reconcile_remote(&remote, &set(&["Newsletters"]), &baseline, false, NOW),
            RemoteReconcile::Changed
        );
        assert_eq!(
            reconcile_remote(&remote, &set(&["People", "Mailstream/Personal"]), &baseline, false, NOW),
            RemoteReconcile::Changed
        );
        assert_eq!(
            reconcile_remote(&remote, &set(&["People", WAITING, "Mailstream/Work"]), &baseline, false, NOW),
            RemoteReconcile::Changed
        );

        // Once the originating device's push lands, server confirms immediately (even inside grace).
        assert_eq!(
            reconcile_remote(&remote, &set(&["invitations", WAITING, "mailstream/tax"]), &baseline, true, NOW),
            RemoteReconcile::Confirmed
        );
    }

    #[test]
    fn remote_baseline_captures_first_unseen_server_tag_and_preserves_original_across_many_edits() {
        let remote = tag(Category::Invitation, false, true);
        let unseen = RemoteBaseline::default();

        // First server observation captures the pre-existing stale tag instead of adopting it.
        let RemoteReconcile::Keep(Some(captured)) =
            reconcile_remote(&remote, &set(&["People", "Mailstream/Old"]), &unseen, false, NOW)
        else {
            panic!("expected initial server tag capture");
        };
        assert!(captured.observed_server);
        assert_eq!(captured.stale, vec![server_tag(&set(&["People", "Mailstream/Old"]))]);
        assert_eq!(
            reconcile_remote(&remote, &set(&["People", "Mailstream/Old"]), &captured, false, NOW),
            RemoteReconcile::Keep(None)
        );
        assert_eq!(
            reconcile_remote(&remote, &set(&["Notifications"]), &captured, false, NOW),
            RemoteReconcile::Changed
        );

        // Chained edits past MAX_STALE_BASELINES keep index 0 (original pre-edit tag) intact.
        let mut many = captured;
        for i in 0..12 {
            many.add_stale(server_tag(&set(&["Notifications", &format!("Mailstream/T{i}")])));
        }
        assert_eq!(many.stale.len(), MAX_STALE_BASELINES);
        assert!(many.is_stale(&server_tag(&set(&["People", "Mailstream/Old"]))));
        assert!(many.is_stale(&server_tag(&set(&["Notifications", "Mailstream/T11"]))));

        // JSON round-trip.
        let encoded = serde_json::to_vec(&many).unwrap();
        let decoded: RemoteBaseline = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded, many);
    }
}

