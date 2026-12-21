//! Gmail over its REST API, read as the Swift engine's `GmailBackend` reads it
//! (`Sources/MailstreamKit/Backend/GmailBackend.swift`). Mailbox ids are label ids plus the
//! virtual `ALL` (All Mail: everything but spam and trash). Envelopes' immutable fields are kept
//! by message id in the same per-account JSON file under Caches, their labels kept current
//! through the mailbox history, so a refresh or relaunch fetches metadata only for messages it
//! has never seen.
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::api::{self, Api, ApiError, GooglePage, Listing, Priority, Request};
use crate::assembly::{AttachedMessage, MessageAssembly, Segment, combine};
use crate::backend::{Counts, EnvelopePage, SearchHit};
use crate::model::{Address, DISTANT_PAST, Envelope, Mailbox, MailboxRole, MessageContent, ProviderCategory, date_from_unix};
use crate::text;

mod changes;
mod imap;

pub const ALL_MAIL: &str = "ALL";

/// Where Gmail's REST API and IMAP server live: the REST root, its batch endpoint (whose
/// sub-requests name paths under the root), and the IMAP host (`None` disables IMAP, e.g. in
/// offline or HTTP-only test setups).
#[derive(Clone, Debug)]
pub struct ImapEndpoint {
    pub host: String,
    pub port: u16,
    pub tls: bool,
    /// Maintain a dedicated `IMAP IDLE` connection on `INBOX` for sub-second new-mail wakeups.
    pub idle: bool,
    /// RFC 2177 periodic `DONE` + re-`IDLE` interval (23 minutes in production).
    pub idle_refresh: Duration,
}

#[derive(Clone, Debug)]
pub struct GmailEndpoints {
    pub root: String,
    pub batch: String,
    pub imap: Option<ImapEndpoint>,
}

impl Default for GmailEndpoints {
    fn default() -> Self {
        Self {
            root: "https://gmail.googleapis.com/gmail/v1/users/me/".into(),
            batch: "https://gmail.googleapis.com/batch/gmail/v1".into(),
            imap: Some(ImapEndpoint {
                host: "imap.gmail.com".into(),
                port: 993,
                tls: true,
                idle: true,
                idle_refresh: Duration::from_secs(23 * 60),
            }),
        }
    }
}

impl GmailEndpoints {
    fn url(&self, path: &str, query: &[(&str, &str)]) -> String {
        api::url(&self.root, path, query)
    }

    /// The root's path, which batch sub-requests start with.
    fn path(&self) -> String {
        reqwest::Url::parse(&self.root).map(|url| url.path().to_string()).unwrap_or_else(|_| "/".into())
    }

    fn batch_host(&self) -> String {
        reqwest::Url::parse(&self.batch).ok().and_then(|url| url.host_str().map(String::from)).unwrap_or_default()
    }
}

/// The signed-out `account`'s envelope cache file.
pub fn cache_file(root: &std::path::Path, account: &str) -> PathBuf {
    root.join("gmail-envelopes-v1").join(format!("{}.json", crate::cache::hash(&[account])))
}

pub struct Gmail {
    api: Arc<Api>,
    endpoints: Arc<GmailEndpoints>,
    cache: Arc<EnvelopeCache>,
    imap: Arc<imap::ImapClient>,
}

const ROLES: [(&str, MailboxRole); 7] = [
    ("INBOX", MailboxRole::Inbox),
    ("SENT", MailboxRole::Sent),
    ("DRAFT", MailboxRole::Drafts),
    ("TRASH", MailboxRole::Trash),
    ("SPAM", MailboxRole::Junk),
    ("STARRED", MailboxRole::Starred),
    ("IMPORTANT", MailboxRole::Important),
];

/// System labels whose counts no front end shows (MS-549).
const UNCOUNTED: [&str; 3] = ["SENT", "SPAM", "TRASH"];

/// The labels a message deleted for good may have left when the cache doesn't know it.
const DELETED_FROM: [&str; 4] = ["INBOX", "DRAFT", "TRASH", "SPAM"];

/// Whether a front end shows the count of label `id` (`name` for a user label): not Sent, Spam
/// or Trash and not the old `Mailstream/…` AI labels the sidebars hide (MS-549).
fn counted(id: &str, name: Option<&str>) -> bool {
    if UNCOUNTED.contains(&id) {
        return false;
    }
    if ROLES.iter().any(|(role, _)| *role == id) {
        return true;
    }
    name.is_some_and(|name| !name.starts_with("Mailstream/"))
}

/// Gmail's inbox categories (the tabs), as the system labels it puts on each message and the
/// search that finds them over IMAP, whose `X-GM-LABELS` leaves them out.
const CATEGORIES: [(&str, ProviderCategory, &str); 5] = [
    ("CATEGORY_PERSONAL", ProviderCategory::Personal, "category:primary"),
    ("CATEGORY_SOCIAL", ProviderCategory::Social, "category:social"),
    ("CATEGORY_PROMOTIONS", ProviderCategory::Promotions, "category:promotions"),
    ("CATEGORY_UPDATES", ProviderCategory::Updates, "category:updates"),
    ("CATEGORY_FORUMS", ProviderCategory::Forums, "category:forums"),
];

/// `resultSizeEstimate` is always present, so a list with no matches still answers `{…}`.
const LIST_FIELDS: &str = "messages(id),nextPageToken,resultSizeEstimate";

#[derive(Deserialize)]
struct MessageItem {
    id: String,
}

#[derive(Clone, Debug, Deserialize)]
struct GmailMessage {
    id: String,
    #[serde(rename = "threadId")]
    thread_id: Option<String>,
    #[serde(rename = "labelIds")]
    label_ids: Option<Vec<String>>,
    #[serde(rename = "internalDate")]
    internal_date: Option<String>,
    #[serde(rename = "sizeEstimate")]
    size_estimate: Option<i64>,
    payload: Option<Part>,
}

/// A thread's messages' labels (`threads.get`, `format=minimal`).
#[derive(Deserialize)]
struct ThreadLabels {
    #[serde(default)]
    messages: Vec<LabelsOnly>,
}

#[derive(Deserialize)]
struct LabelsOnly {
    #[serde(rename = "labelIds", default)]
    label_ids: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct Part {
    #[serde(rename = "mimeType")]
    mime_type: Option<String>,
    filename: Option<String>,
    headers: Option<Vec<Header>>,
    body: Option<Body>,
    parts: Option<Vec<Part>>,
}

#[derive(Clone, Debug, Deserialize)]
struct Header {
    name: String,
    value: String,
}

#[derive(Clone, Debug, Deserialize)]
struct Body {
    #[serde(rename = "attachmentId")]
    attachment_id: Option<String>,
    data: Option<String>,
}

impl Part {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.as_ref()?.iter().find(|header| header.name.eq_ignore_ascii_case(name)).map(|header| header.value.as_str())
    }

    fn headers(&self, name: &str) -> Vec<&str> {
        self.headers
            .as_ref()
            .into_iter()
            .flatten()
            .filter(|header| header.name.eq_ignore_ascii_case(name))
            .map(|header| header.value.as_str())
            .collect()
    }

    /// Whether some part below this one is a named file.
    fn has_file(&self) -> bool {
        self.parts.iter().flatten().any(|part| part.filename.as_deref().is_some_and(|name| !name.is_empty()) || part.has_file())
    }
}

#[derive(Deserialize)]
struct LabelList {
    labels: Option<Vec<Label>>,
}

#[derive(Clone, Deserialize)]
struct Label {
    id: String,
    name: String,
    #[serde(rename = "type")]
    kind: Option<String>,
}

impl Gmail {
    pub fn new(api: Arc<Api>, endpoints: Arc<GmailEndpoints>, cache_root: &std::path::Path) -> Self {
        let imap = Arc::new(imap::ImapClient::new(api.clone(), endpoints.clone()));
        let file = cache_file(cache_root, &api.account);
        let cache = Arc::new(EnvelopeCache::new(api.clone(), endpoints.clone(), imap.clone(), file));
        Self { api, endpoints, cache, imap }
    }

    /// Runs a dedicated `IMAP IDLE` watcher on `INBOX` for this account (MS-507), invoking
    /// `on_exists` whenever `* N EXISTS` announces new mail. Silently backs off if IMAP is
    /// disabled or unavailable; pauses in background and reconnects on foreground/network/wake.
    pub async fn run_imap_idle(
        &self,
        foreground: tokio::sync::watch::Receiver<bool>,
        reconnect: tokio::sync::watch::Receiver<u64>,
        on_exists: Arc<dyn Fn() + Send + Sync>,
    ) {
        self.imap.run_idle_loop(foreground, reconnect, on_exists).await;
    }

    /// Clears any temporary IMAP disable cooldown (e.g. after re-authenticating an account).
    pub fn clear_imap_cooldown(&self) {
        self.imap.clear_disabled();
    }

    pub async fn identity(&self) -> Result<crate::backend::Identity, ApiError> {
        #[derive(Deserialize)]
        struct Profile {
            #[serde(rename = "emailAddress")]
            email_address: String,
        }
        #[derive(Deserialize)]
        struct SendAsList {
            #[serde(rename = "sendAs")]
            send_as: Option<Vec<SendAs>>,
        }
        #[derive(Deserialize)]
        struct SendAs {
            #[serde(rename = "sendAsEmail")]
            send_as_email: String,
            #[serde(rename = "displayName")]
            display_name: Option<String>,
            #[serde(rename = "isPrimary")]
            is_primary: Option<bool>,
            #[serde(rename = "isDefault")]
            is_default: Option<bool>,
            #[serde(rename = "verificationStatus")]
            verification_status: Option<String>,
        }
        let profile_url = self.endpoints.url("profile", &[]);
        let send_as_url = self.endpoints.url("settings/sendAs", &[]);
        let (profile, send_as) = tokio::join!(
            self.api.get::<Profile>(&profile_url, Priority::Interactive, 1),
            self.api.get::<SendAsList>(&send_as_url, Priority::Interactive, 1),
        );
        let email = profile?.email_address;
        let entries = send_as?.send_as.unwrap_or_default();
        let usable: Vec<&SendAs> = entries
            .iter()
            .filter(|entry| {
                !entry.send_as_email.is_empty()
                    && entry.verification_status.as_deref().is_none_or(|status| status.eq_ignore_ascii_case("accepted"))
            })
            .collect();
        let as_address = |entry: &SendAs| {
            let name = entry.display_name.as_deref().unwrap_or("").trim_matches(' ').to_string();
            Address::new((!name.is_empty()).then_some(name), entry.send_as_email.clone())
        };
        let primary_entry = usable
            .iter()
            .copied()
            .find(|entry| entry.is_default == Some(true))
            .or_else(|| usable.iter().copied().find(|entry| entry.is_primary == Some(true)))
            .or_else(|| usable.iter().copied().find(|entry| entry.send_as_email.eq_ignore_ascii_case(&email)));
        let primary = primary_entry.map(as_address).unwrap_or_else(|| Address::new(None, email.clone()));
        let mut aliases: Vec<Address> = Vec::new();
        let mut seen: HashSet<String> = [primary.normalized_email()].into_iter().collect();
        for entry in usable {
            let address = as_address(entry);
            if seen.insert(address.normalized_email()) {
                aliases.push(address);
            }
        }
        if seen.insert(email.to_lowercase()) {
            aliases.push(Address::new(None, email));
        }
        Ok(crate::backend::Identity { primary, aliases })
    }

    pub async fn mailboxes(&self) -> Result<Vec<Mailbox>, ApiError> {
        let account = &self.api.account;
        let labels = self.cache.labels(Priority::Interactive).await?;
        let mut boxes: Vec<Mailbox> = labels
            .into_iter()
            .filter_map(|label| {
                if let Some((_, role)) = ROLES.iter().find(|(id, _)| *id == label.id) {
                    return Some(Mailbox {
                        account: account.clone(),
                        id: label.id,
                        name: role.title().into(),
                        role: *role,
                        unread: None,
                        total: None,
                    });
                }
                (label.kind.as_deref() == Some("user")).then(|| Mailbox {
                    account: account.clone(),
                    id: label.id,
                    name: label.name,
                    role: MailboxRole::Other,
                    unread: None,
                    total: None,
                })
            })
            .collect();
        boxes.push(Mailbox {
            account: account.clone(),
            id: ALL_MAIL.into(),
            name: MailboxRole::All.title().into(),
            role: MailboxRole::All,
            unread: None,
            total: None,
        });
        Ok(boxes)
    }

    /// The unread and total counts of the labels a front end shows (`counted`): every one with
    /// `full` or when it is not known what changed, else only those history pulls changed since
    /// the last count (MS-549).
    pub async fn counts(&self, full: bool) -> Result<Counts, ApiError> {
        #[derive(Deserialize)]
        struct Tally {
            #[serde(rename = "messagesTotal")]
            messages_total: Option<i64>,
            #[serde(rename = "messagesUnread")]
            messages_unread: Option<i64>,
        }
        let changed = self.cache.take_changed_labels().await;
        let names = self.cache.known_names();
        let ids: Vec<String> = match (changed, names) {
            (Some(changed), Some(names)) if !full => {
                changed.into_iter().filter(|id| counted(id, names.get(id).map(String::as_str))).collect()
            }
            _ => match self.cache.labels(Priority::Background).await {
                Ok(labels) => labels
                    .into_iter()
                    .filter(|label| {
                        counted(&label.id, (label.kind.as_deref() == Some("user")).then_some(label.name.as_str()))
                    })
                    .map(|label| label.id)
                    .collect(),
                Err(error) => {
                    self.cache.forget_changed_labels().await;
                    return Err(error);
                }
            },
        };
        if ids.is_empty() {
            return Ok(Counts::new());
        }
        let query = api::form_encoded([("fields", "messagesTotal,messagesUnread")]);
        let tallies: HashMap<String, Tally> =
            match batch_get(&self.api, &self.endpoints, "labels", &ids, &query, 1, Priority::Background).await {
                Ok(tallies) => tallies,
                Err(error) => {
                    self.cache.forget_changed_labels().await;
                    return Err(error);
                }
            };
        Ok(tallies.into_iter().map(|(id, tally)| (id, (tally.messages_unread, tally.messages_total))).collect())
    }

    pub async fn envelopes(
        &self,
        mailbox: &str,
        cursor: Option<&str>,
        page_size: usize,
        priority: Priority,
    ) -> Result<EnvelopePage, ApiError> {
        let size = api::page_size(page_size, 500);
        let mut query = scope(mailbox);
        query.push(("maxResults", &size));
        query.push(("fields", LIST_FIELDS));
        if let Some(cursor) = cursor {
            query.push(("pageToken", cursor));
        }
        let (ids, next) = self.listing(self.endpoints.url("messages", &query), priority).await?;
        Ok(EnvelopePage { envelopes: self.cache.envelopes(&ids, priority).await?, next })
    }

    /// Reconciles cached envelopes older than page 1 against what the history-synchronized
    /// envelope cache knows right now (zero network). Returns updates only for ids that left
    /// `mailbox` (`None`) or whose flags/tags/category changed (`Some`).
    pub async fn reconcile_cached(
        &self,
        mailbox: &str,
        envelopes: &[Arc<Envelope>],
    ) -> HashMap<String, Option<Arc<Envelope>>> {
        self.cache.reconcile(mailbox, envelopes).await
    }

    /// No label filter: Gmail then searches everything but spam and trash, as its web search does.
    /// On the REST fallback, `quick` leaves out the attachment check of messages not seen before
    /// (MS-352); over IMAP, `BODYSTRUCTURE` already carries it and `quick` holds the matched UIDs
    /// so the full search that follows only fetches the rest (MS-371).
    pub async fn search(&self, query: &str, page_size: usize, quick: bool) -> Result<Vec<SearchHit>, ApiError> {
        if self.endpoints.imap.is_some()
            && let Ok(messages) = self.imap.search(query, page_size.clamp(1, 500), quick).await
            && let Ok(hits) = self.cache.imap_hits(messages, Priority::Interactive).await
        {
            return Ok(hits);
        }
        self.search_api(query, page_size, quick).await
    }

    async fn search_api(&self, query: &str, page_size: usize, quick: bool) -> Result<Vec<SearchHit>, ApiError> {
        let size = api::page_size(page_size, 500);
        let url = self.endpoints.url("messages", &[("q", query), ("maxResults", &size), ("fields", LIST_FIELDS)]);
        let (ids, _) = self.listing(url, Priority::Interactive).await?;
        self.cache.hits(&ids, Priority::Interactive, !quick).await
    }

    /// The threads among `threads` holding a message under none of the labels `own` (the user's
    /// Sent and Drafts): someone answered them. Threads gone since are left out.
    pub async fn answered(&self, threads: &[String], own: &[String]) -> Result<HashSet<String>, ApiError> {
        let query = "format=minimal&fields=messages(labelIds)";
        let found: HashMap<String, ThreadLabels> =
            batch_get(&self.api, &self.endpoints, "threads", threads, query, 40, Priority::Background).await?;
        Ok(found
            .into_iter()
            .filter(|(_, thread)| thread.messages.iter().any(|message| !message.label_ids.iter().any(|label| own.contains(label))))
            .map(|(id, _)| id)
            .collect())
    }

    /// `Backend::latest_in`: one `messages.list` per [`MESSAGE_ID_CHUNK`] ids searching them by
    /// `rfc822msgid:` within `mailbox`, envelopes from the cache, then one batch of `threads.get`
    /// (minimal) for the threads found.
    pub async fn latest_in(
        &self,
        mailbox: &str,
        message_ids: &[String],
        skip: &[String],
        priority: Priority,
    ) -> Result<Vec<Envelope>, ApiError> {
        #[derive(Deserialize)]
        struct Thread {
            #[serde(default)]
            messages: Vec<Dated>,
        }
        #[derive(Deserialize)]
        struct Dated {
            id: String,
            #[serde(rename = "labelIds", default)]
            label_ids: Vec<String>,
            #[serde(rename = "internalDate")]
            internal_date: Option<String>,
        }
        let searchable: Vec<&String> = message_ids.iter().filter(|id| searchable_message_id(id)).collect();
        let searches = searchable.chunks(MESSAGE_ID_CHUNK).map(|chunk| {
            let query = chunk.iter().map(|id| format!("rfc822msgid:{id}")).collect::<Vec<_>>().join(" OR ");
            let mut params = scope(mailbox);
            params.push(("q", &query));
            params.push(("maxResults", "100"));
            params.push(("fields", LIST_FIELDS));
            let url = self.endpoints.url("messages", &params);
            async move { self.listing(url, priority).await.map(|(ids, _)| ids) }
        });
        let found: Vec<String> = futures::future::try_join_all(searches).await?.into_iter().flatten().collect();
        if found.is_empty() {
            return Ok(Vec::new());
        }
        let envelopes = self.cache.envelopes(&found, priority).await?;
        let threads: Vec<String> =
            envelopes.iter().filter_map(|envelope| envelope.thread.clone()).collect::<BTreeSet<_>>().into_iter().collect();
        let query = "format=minimal&fields=messages(id,labelIds,internalDate)";
        let threads: HashMap<String, Thread> =
            batch_get(&self.api, &self.endpoints, "threads", &threads, query, 10, priority).await?;
        Ok(envelopes
            .into_iter()
            .filter(|envelope| {
                let Some(thread) = envelope.thread.as_ref().and_then(|thread| threads.get(thread)) else { return false };
                let newest = thread
                    .messages
                    .iter()
                    .filter(|message| !message.label_ids.iter().any(|label| skip.contains(label)))
                    .max_by_key(|message| message.internal_date.as_deref().and_then(|date| date.parse::<i64>().ok()));
                newest.is_some_and(|message| message.id == envelope.id)
            })
            .collect())
    }

    /// Lists message ids, bringing cached labels up to date meanwhile.
    async fn listing(&self, url: String, priority: Priority) -> Result<(Vec<String>, Option<String>), ApiError> {
        // A refused page answers at once rather than after the history pull.
        let ((), page) =
            tokio::try_join!(self.cache.clone().synchronize(priority), self.api.get::<GooglePage<MessageItem>>(&url, priority, 5))?;
        let next = page.token().map(String::from);
        Ok((page.items().into_iter().map(|item| item.id).collect(), next))
    }

    pub async fn content(
        &self,
        id: &str,
        directory: PathBuf,
        url_base: String,
        priority: Priority,
    ) -> Result<MessageContent, ApiError> {
        let url = self.endpoints.url(&format!("messages/{}", api::percent_encoded(id)), &[("format", "full")]);
        let message: GmailMessage = self.api.get(&url, priority, 60).await?;
        let Some(payload) = message.payload else {
            return Err(ApiError::malformed(format!("Gmail returned message {id} without content")));
        };
        let fetched = self.attachment_data(&payload, id, priority).await?;
        let assembly = MessageAssembly::new(directory, url_base).map_err(|error| ApiError::new(0, error.to_string()))?;
        let mut renderer = Renderer { assembly, fetched, next_index: 0 };
        let body = renderer.render(&payload, false);
        let html = body.as_ref().filter(|body| body.primary).and_then(|body| body.html.clone());
        let text = body.and_then(|body| body.text);
        let mut content = renderer.assembly.finish(
            html,
            text,
            text::parse_address_list(payload.header("Cc").unwrap_or("")),
            text::parse_address_list(payload.header("Reply-To").unwrap_or("")),
            text::parse_message_id_list(payload.header("References")),
        );
        content.delivered_to = text::delivery_addresses(payload.headers("X-Original-To"), payload.headers("Delivered-To"));
        Ok(content)
    }

    /// The full message fetched from Gmail's `[Gmail]/All Mail` over IMAP (`BODY.PEEK[]`), costing
    /// no REST quota (MS-400); `None` when IMAP is off/unavailable or All Mail lacks it (e.g.
    /// Trash or Spam).
    pub async fn imap_content(
        &self,
        mailbox: &str,
        id: &str,
        directory: PathBuf,
        url_base: String,
        priority: Priority,
    ) -> Option<MessageContent> {
        if matches!(mailbox, "TRASH" | "SPAM") {
            return None;
        }
        let msg_id = u64::from_str_radix(id, 16).ok()?;
        let raw = self.imap.body(msg_id, priority).await.ok().flatten()?;
        tokio::task::spawn_blocking(move || crate::mime_parse::parse_message(&raw, directory, url_base).ok())
            .await
            .ok()
            .flatten()
    }

    /// Bodies Gmail left out of the message (`body.attachmentId`), by attachment id.
    async fn attachment_data(&self, payload: &Part, message: &str, priority: Priority) -> Result<HashMap<String, Vec<u8>>, ApiError> {
        fn collect(part: &Part, wanted: &mut Vec<String>) {
            match &part.parts {
                Some(parts) if !parts.is_empty() => parts.iter().for_each(|child| collect(child, wanted)),
                _ => {
                    if let Some(id) = part.body.as_ref().and_then(|body| body.attachment_id.clone()) {
                        wanted.push(id);
                    }
                }
            }
        }
        let mut wanted = Vec::new();
        collect(payload, &mut wanted);
        let fetches = wanted.into_iter().map(|attachment| async move {
            let path = format!("messages/{}/attachments/{}", api::percent_encoded(message), api::percent_encoded(&attachment));
            let body: Body = self.api.get(&self.endpoints.url(&path, &[]), priority, 20).await?;
            Ok::<_, ApiError>((attachment, body.data.and_then(|data| text::base64_url_decode(&data)).unwrap_or_default()))
        });
        Ok(futures::future::try_join_all(fetches).await?.into_iter().collect())
    }
}

/// Message-IDs searched in one `messages.list` (`Gmail::latest_in`).
const MESSAGE_ID_CHUNK: usize = 20;

/// Whether `id` goes into a Gmail search as it is: no space, quote, parenthesis or brace that
/// the search syntax would read.
fn searchable_message_id(id: &str) -> bool {
    !id.is_empty() && !id.chars().any(|c| c.is_whitespace() || matches!(c, '"' | '(' | ')' | '{' | '}'))
}

/// Query parameters naming `mailbox`; All Mail is the unfiltered listing.
fn scope(mailbox: &str) -> Vec<(&'static str, &str)> {
    match mailbox {
        ALL_MAIL => vec![],
        "TRASH" | "SPAM" => vec![("labelIds", mailbox), ("includeSpamTrash", "true")],
        _ => vec![("labelIds", mailbox)],
    }
}

// MARK: - Batch requests

/// `GET <collection>/<id>?<query>` for every id through Gmail's batch endpoint, one batch at a
/// time, each as large as `batch_size` lets it. Sub-requests Gmail throttles or fails
/// transiently are sent again. Answers are keyed by id; ids that no longer exist are left out.
/// `unit_cost` is one sub-request's quota units.
///
/// Sub-requests one batch carries: at most `parts` (the priority's share of sub-requests in
/// flight, `Api::batch_parts`), and few enough that `unit_cost * count <=
/// QuotaBudget::GMAIL_BATCH_UNITS`. Gmail runs a batch's parts at once and refuses those past
/// the user's concurrent request limit, so batches stay small, as Google advises (MS-546).
fn batch_size(unit_cost: u32, parts: usize) -> usize {
    ((crate::api::QuotaBudget::GMAIL_BATCH_UNITS / unit_cost.max(1)) as usize).clamp(1, parts.max(1))
}

async fn batch_get<T: serde::de::DeserializeOwned>(
    api: &Api,
    endpoints: &GmailEndpoints,
    collection: &str,
    ids: &[String],
    query: &str,
    unit_cost: u32,
    priority: Priority,
) -> Result<HashMap<String, T>, ApiError> {
    let mut found: HashMap<String, T> = HashMap::new();
    let root_path = endpoints.path();
    let send = |pending: Vec<(usize, String)>| {
        let root_path = &root_path;
        async move {
            let boundary = format!("batch_{}", random_hex(32, false));
            let mut body = String::new();
            for (number, id) in &pending {
                body.push_str(&format!(
                    "--{boundary}\r\nContent-Type: application/http\r\nContent-ID: <m{number}>\r\n\r\nGET {root_path}{collection}/{}?{query}\r\n\r\n",
                    api::percent_encoded(id)
                ));
            }
            body.push_str(&format!("--{boundary}--\r\n"));
            let request =
                Request::post(endpoints.batch.clone(), &format!("multipart/mixed; boundary={boundary}"), body.into_bytes());
            let response = api.send_parts(request, priority, Some(true), unit_cost * pending.len() as u32, pending.len()).await?;
            let Some(response_boundary) = text::header_parameter("boundary", response.content_type.as_deref()) else {
                return Err(ApiError::new(response.status, "Gmail answered a batch request without parts"));
            };
            Ok(api::multipart_parts(&response.body, &response_boundary))
        }
    };
    let size = batch_size(unit_cost, api.batch_parts(priority, 50));
    api.batch(ids.to_vec(), size, "Gmail", true, priority, send, |id, part| match part.status {
        200 => {
            let value =
                serde_json::from_slice::<T>(&part.body).map_err(|error| ApiError::unexpected_answer(&endpoints.batch_host(), error))?;
            found.insert(id, value);
            Ok(())
        }
        404 => Ok(()),
        status => Err(ApiError::from_body(status, &part.body)),
    })
    .await?;
    Ok(found)
}

/// `count` random hex digits, lowercase unless not `lowercase`.
pub fn random_hex(count: usize, lowercase: bool) -> String {
    let mut bytes = vec![0u8; count.div_ceil(2)];
    let _ = getrandom::fill(&mut bytes);
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let hex = &hex[..count];
    if lowercase { hex.to_string() } else { hex.to_uppercase() }
}

// MARK: - Envelope cache

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
    envelope: Envelope,
    labels: BTreeSet<String>,
}

impl Entry {
    /// The envelope as its labels have it: the flags, the user labels' names as its tags, and
    /// the inbox category and Important marker Gmail gave it.
    fn current(&self, names: &HashMap<String, String>) -> Envelope {
        let mut envelope = self.envelope.clone();
        envelope.flags = Envelope::flags(
            !self.labels.contains("UNREAD"),
            self.labels.contains("STARRED"),
            self.labels.contains("DRAFT"),
        );
        envelope.tags = self.labels.iter().filter_map(|id| names.get(id).cloned()).collect();
        envelope.provider_category =
            CATEGORIES.iter().find(|(label, _, _)| self.labels.contains(*label)).map(|(_, category, _)| *category);
        envelope.important = self.labels.contains("IMPORTANT");
        envelope
    }

    /// User label ids (`Label_…`) this entry carries that `names` lacks.
    fn unknown_labels<'a>(&'a self, names: &'a HashMap<String, String>) -> impl Iterator<Item = &'a str> {
        self.labels.iter().filter(|id| id.starts_with("Label_") && !names.contains_key(*id)).map(String::as_str)
    }

    /// The entry as a search hit, in the mailbox its labels list it under: Inbox, Sent or Drafts
    /// when it carries that label, else All Mail.
    fn hit(&self, names: &HashMap<String, String>) -> SearchHit {
        let mailbox = ["INBOX", "SENT", "DRAFT"].into_iter().find(|label| self.labels.contains(*label));
        SearchHit { mailbox: mailbox.unwrap_or(ALL_MAIL).to_string(), envelope: self.current(names) }
    }

    /// Whether a message with this entry's labels currently belongs to `mailbox` (matching
    /// [`scope`]'s Gmail query semantics: messages in Trash or Spam only list there).
    fn in_mailbox(&self, mailbox: &str) -> bool {
        match mailbox {
            ALL_MAIL => !self.labels.contains("TRASH") && !self.labels.contains("SPAM"),
            "TRASH" | "SPAM" => self.labels.contains(mailbox),
            _ => self.labels.contains(mailbox) && !self.labels.contains("TRASH") && !self.labels.contains("SPAM"),
        }
    }
}

/// The user labels' names by id, any label ids still absent after that read, and when it ran.
#[derive(Clone)]
struct LabelNames {
    names: Arc<HashMap<String, String>>,
    missing: HashSet<String>,
    read: std::time::Instant,
}

/// Label ids already absent from `GET /labels` wait this long before asking again.
const NAMES_REFRESH: Duration = Duration::from_secs(60);

#[derive(Serialize, Deserialize)]
struct Snapshot {
    #[serde(rename = "historyID")]
    history_id: u64,
    entries: HashMap<String, Entry>,
}

/// Newest messages kept on disk; older ones are fetched again if a listing reaches them.
const STORED_LIMIT: usize = 10_000;

type Fetch = Shared<BoxFuture<'static, Result<Arc<HashMap<String, Entry>>, ApiError>>>;

/// A metadata fetch in flight: its number among the cache's fetches and its priority.
struct Loading {
    number: u64,
    priority: Priority,
    fetch: Fetch,
}

type Pull = Shared<BoxFuture<'static, Result<(), ApiError>>>;
/// Hard upper bound for one shared history pull or envelope-metadata fetch so a stalled
/// network/IMAP call can never wedge `state.running` or `state.loading` for all subsequent
/// refreshes of the account.
const CACHE_OP_TIMEOUT: Duration = Duration::from_secs(90);

/// How long a history pull waits before asking, so the listings of one refresh pass (inbox and
/// sent start together) share it rather than each pulling (MS-550).
const PULL_GATHER: Duration = Duration::from_millis(20);

#[derive(Default)]
struct CacheState {
    loaded: bool,
    save_scheduled: bool,
    entries: HashMap<String, Entry>,
    /// Message ids observed as permanently deleted during this run (`messagesDeleted` or `forget`).
    deleted: HashSet<String>,
    /// Metadata fetches in flight, by the ids they fetch, and how many were started.
    loading: HashMap<String, Loading>,
    fetches: u64,
    history_id: Option<u64>,
    /// Ids each change to `entries` touched (nil: all), by generation, so metadata fetched while
    /// a change landed is not cached with labels that change missed.
    generation: u64,
    touched: VecDeque<(u64, Option<HashSet<String>>)>,
    /// Callers that asked for a history pull; the running pull answers those up to `covers`.
    tickets: u64,
    running: Option<(u64, Pull)>,
    /// The running pull has not asked yet (`PULL_GATHER`): callers arriving now join it.
    gathering: bool,
    /// Label ids whose counts history pulls changed since the counts last took them (nil: not
    /// known, so every count is read again; MS-549).
    changed_labels: Option<HashSet<String>>,
}

impl CacheState {
    fn advance(&mut self, ids: Option<HashSet<String>>) {
        self.generation += 1;
        self.touched.push_back((self.generation, ids));
        while self.touched.len() > 32 {
            self.touched.pop_front();
        }
    }

    /// Ids changed after generation `since`; nil when that is everything or no longer known.
    fn changed(&self, since: u64) -> Option<HashSet<String>> {
        if since >= self.generation {
            return Some(HashSet::new());
        }
        let first = self.touched.front()?;
        if first.0 > since + 1 {
            return None;
        }
        let mut ids = HashSet::new();
        for (generation, changed) in &self.touched {
            if *generation > since {
                ids.extend(changed.as_ref()?.iter().cloned());
            }
        }
        Some(ids)
    }

    fn reset(&mut self) {
        self.entries.clear();
        self.deleted.clear();
        self.history_id = None;
        self.changed_labels = None;
        self.advance(None);
    }
}

struct EnvelopeCache {
    api: Arc<Api>,
    endpoints: Arc<GmailEndpoints>,
    /// Fetches the envelopes of messages not seen before, the REST API those IMAP can't (MS-395).
    imap: Arc<imap::ImapClient>,
    file: PathBuf,
    state: Mutex<CacheState>,
    names: std::sync::Mutex<Option<LabelNames>>,
}

impl EnvelopeCache {
    fn new(api: Arc<Api>, endpoints: Arc<GmailEndpoints>, imap: Arc<imap::ImapClient>, file: PathBuf) -> Self {
        Self { api, endpoints, imap, file, state: Mutex::new(CacheState::default()), names: std::sync::Mutex::new(None) }
    }

    /// Every label of the mailbox, system ones included; the user labels' names are kept for
    /// the envelopes' tags.
    async fn labels(&self, priority: Priority) -> Result<Vec<Label>, ApiError> {
        let url = self.endpoints.url("labels", &[("fields", "labels(id,name,type)")]);
        let labels = self.api.get::<LabelList>(&url, priority, 1).await?.labels.unwrap_or_default();
        let names = labels
            .iter()
            .filter(|label| label.kind.as_deref() == Some("user"))
            .map(|label| (label.id.clone(), label.name.clone()))
            .collect();
        *self.names.lock().expect("label names") =
            Some(LabelNames { names: Arc::new(names), missing: HashSet::new(), read: std::time::Instant::now() });
        Ok(labels)
    }

    /// The user labels' names, read once and again whenever `entries` carry a user label id not
    /// yet seen (label ids still absent after a read are throttled for [`NAMES_REFRESH`]).
    async fn names(&self, entries: &[Entry], priority: Priority) -> Result<Arc<HashMap<String, String>>, ApiError> {
        let known = self.names.lock().expect("label names").clone();
        if let Some(known) = known {
            let fresh = known.read.elapsed() < NAMES_REFRESH;
            let needs_refresh = entries.iter().any(|entry| {
                entry.unknown_labels(&known.names).any(|id| !fresh || !known.missing.contains(id))
            });
            if !needs_refresh {
                return Ok(known.names);
            }
        }
        self.labels(priority).await?;
        let mut slot = self.names.lock().expect("label names");
        let Some(current) = slot.as_mut() else { return Ok(Arc::default()) };
        let still_missing: Vec<String> = entries
            .iter()
            .flat_map(|entry| entry.unknown_labels(&current.names))
            .map(str::to_owned)
            .collect();
        current.missing.extend(still_missing);
        Ok(current.names.clone())
    }

    /// The label ids whose counts changed since the last call (nil: not known, as without a
    /// history baseline), starting a new tally.
    async fn take_changed_labels(&self) -> Option<HashSet<String>> {
        let mut state = self.state.lock().await;
        let changed = state.changed_labels.replace(HashSet::new());
        state.history_id.and(changed)
    }

    /// Counts that were taken could not be read: the next count reads every label.
    async fn forget_changed_labels(&self) {
        self.state.lock().await.changed_labels = None;
    }

    /// The user labels' names as last read, if read at all.
    fn known_names(&self) -> Option<Arc<HashMap<String, String>>> {
        self.names.lock().expect("label names").as_ref().map(|known| known.names.clone())
    }

    /// Reads the disk snapshot once, before anything else touches the entries.
    fn load(&self, state: &mut CacheState) {
        if state.loaded {
            return;
        }
        state.loaded = true;
        let Some(snapshot) = std::fs::read(&self.file).ok().and_then(|data| serde_json::from_slice::<Snapshot>(&data).ok())
        else {
            return;
        };
        state.history_id = Some(snapshot.history_id);
        state.entries = snapshot.entries;
    }

    /// Writes the snapshot a moment after a change, so a burst of changes is one write.
    fn schedule_save(self: &Arc<Self>, state: &mut CacheState) {
        if state.save_scheduled {
            return;
        }
        state.save_scheduled = true;
        let cache = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            if let Some(cache) = cache.upgrade() {
                cache.save().await;
            }
        });
    }

    async fn save(&self) {
        let (history_id, mut kept) = {
            let mut state = self.state.lock().await;
            state.save_scheduled = false;
            (state.history_id, state.entries.clone())
        };
        let file = self.file.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let Some(history_id) = history_id else {
                let _ = std::fs::remove_file(&file);
                return;
            };
            if kept.len() > STORED_LIMIT {
                let mut newest: Vec<(String, Entry)> = kept.into_iter().collect();
                newest.sort_by(|a, b| {
                    let date = |entry: &Entry| entry.envelope.date.unwrap_or(DISTANT_PAST);
                    date(&b.1).total_cmp(&date(&a.1))
                });
                newest.truncate(STORED_LIMIT);
                kept = newest.into_iter().collect();
            }
            let data = crate::json::encode(&Snapshot { history_id, entries: kept }, false, true);
            if let Some(directory) = file.parent() {
                let _ = crate::files::replace(directory, &file, &data);
            }
        })
        .await;
    }

    /// Applies every label change and deletion since the last pull. A pull already running
    /// answers callers that arrived before it asked; later ones get a pull of their own.
    async fn synchronize(self: Arc<Self>, priority: Priority) -> Result<(), ApiError> {
        let pull = {
            let mut state = self.state.lock().await;
            self.load(&mut state);
            state.tickets += 1;
            let ticket = state.tickets;
            loop {
                let Some((covers, running)) = state.running.clone() else { break };
                if state.gathering {
                    state.running = Some((ticket, running.clone()));
                    drop(state);
                    return running.await;
                }
                drop(state);
                if covers >= ticket {
                    return running.await;
                }
                let _ = running.await;
                state = self.state.lock().await;
            }
            if state.history_id.is_none() {
                return Ok(());
            }
            let cache = self.clone();
            let task = tokio::spawn(async move {
                tokio::time::sleep(PULL_GATHER).await;
                cache.state.lock().await.gathering = false;
                let inner = cache.clone();
                let work = tokio::spawn(async move {
                    tokio::time::timeout(CACHE_OP_TIMEOUT, inner.pull_pages(priority))
                        .await
                        .unwrap_or_else(|_| Err(ApiError::new(0, "Gmail history sync timed out.")))
                });
                let result = work
                    .await
                    .unwrap_or_else(|error| Err(ApiError::new(0, format!("Gmail history sync failed: {error}"))));
                cache.state.lock().await.running = None;
                result
            });
            let pull: Pull = async move {
                task.await
                    .unwrap_or_else(|error| Err(ApiError::new(0, format!("Gmail history sync failed: {error}"))))
            }
            .boxed()
            .shared();
            state.running = Some((state.tickets, pull.clone()));
            state.gathering = true;
            pull
        };
        pull.await
    }

    async fn pull_pages(self: &Arc<Self>, priority: Priority) -> Result<(), ApiError> {
        #[derive(Deserialize)]
        struct Page {
            #[serde(flatten)]
            records: GooglePage<Record>,
            #[serde(rename = "historyId")]
            history_id: Option<String>,
        }
        #[derive(Deserialize)]
        struct Record {
            #[serde(rename = "labelsAdded")]
            labels_added: Option<Vec<Change>>,
            #[serde(rename = "labelsRemoved")]
            labels_removed: Option<Vec<Change>>,
            #[serde(rename = "messagesDeleted")]
            messages_deleted: Option<Vec<Change>>,
            #[serde(rename = "messagesAdded")]
            messages_added: Option<Vec<Added>>,
        }
        #[derive(Deserialize)]
        struct Added {
            message: AddedMessage,
        }
        #[derive(Deserialize)]
        struct AddedMessage {
            #[serde(rename = "labelIds")]
            label_ids: Option<Vec<String>>,
        }
        #[derive(Deserialize)]
        struct Change {
            message: MessageItem,
            #[serde(rename = "labelIds")]
            label_ids: Option<Vec<String>>,
        }
        let Some(start) = self.state.lock().await.history_id else { return Ok(()) };
        let mut records: Vec<Record> = Vec::new();
        let mut latest = start;
        let mut page_token: Option<String> = None;
        let start_text = start.to_string();
        for _ in 0..10 {
            let mut query = vec![
                ("startHistoryId", start_text.as_str()),
                ("historyTypes", "labelAdded"),
                ("historyTypes", "labelRemoved"),
                ("historyTypes", "messageDeleted"),
                ("historyTypes", "messageAdded"),
                ("maxResults", "500"),
                (
                    "fields",
                    "history(labelsAdded(message(id),labelIds),labelsRemoved(message(id),labelIds),messagesDeleted(message(id)),messagesAdded(message(labelIds))),nextPageToken,historyId",
                ),
            ];
            if let Some(token) = &page_token {
                query.push(("pageToken", token));
            }
            let page: Page = match self.api.get(&self.endpoints.url("history", &query), priority, 2).await {
                Ok(page) => page,
                Err(error) if error.status == 404 => {
                    let mut state = self.state.lock().await;
                    state.reset();
                    self.schedule_save(&mut state);
                    return Ok(());
                }
                Err(error) => return Err(error),
            };
            if let Some(id) = page.history_id.and_then(|id| id.parse::<u64>().ok()) {
                latest = latest.max(id);
            }
            let next = page.records.token().map(String::from);
            records.extend(page.records.items());
            let Some(next) = next else {
                let mut state = self.state.lock().await;
                let mut ids = HashSet::new();
                // Labels whose counts these changes moved.
                let mut labels = HashSet::new();
                for record in records {
                    for change in record.labels_added.unwrap_or_default() {
                        let added = change.label_ids.unwrap_or_default();
                        labels.extend(added.iter().cloned());
                        if let Some(entry) = state.entries.get_mut(&change.message.id) {
                            entry.labels.extend(added);
                        }
                        ids.insert(change.message.id);
                    }
                    for change in record.labels_removed.unwrap_or_default() {
                        let removed = change.label_ids.unwrap_or_default();
                        if let Some(entry) = state.entries.get_mut(&change.message.id) {
                            for label in &removed {
                                entry.labels.remove(label);
                            }
                        }
                        labels.extend(removed);
                        ids.insert(change.message.id);
                    }
                    for change in record.messages_added.unwrap_or_default() {
                        labels.extend(change.message.label_ids.unwrap_or_default());
                    }
                    for change in record.messages_deleted.unwrap_or_default() {
                        match state.entries.remove(&change.message.id) {
                            Some(entry) => labels.extend(entry.labels),
                            // Not cached: where mail is deleted for good from (an expired Trash
                            // or Spam message, a saved draft) or the inbox it may have sat in.
                            None => labels.extend(DELETED_FROM.iter().map(|id| (*id).to_string())),
                        }
                        state.deleted.insert(change.message.id.clone());
                        ids.insert(change.message.id);
                    }
                }
                if let Some(changed) = &mut state.changed_labels {
                    changed.extend(labels);
                }
                state.history_id = Some(latest);
                // A pull that changed nothing leaves fetches in flight current.
                if !ids.is_empty() {
                    state.advance(Some(ids));
                    self.schedule_save(&mut state);
                }
                return Ok(());
            };
            page_token = Some(next);
        }
        // More change than a refetch costs.
        let mut state = self.state.lock().await;
        state.reset();
        self.schedule_save(&mut state);
        Ok(())
    }

    async fn envelopes(self: &Arc<Self>, ids: &[String], priority: Priority) -> Result<Vec<Envelope>, ApiError> {
        let entries = self.lookup(ids, priority, true).await?;
        let names = self.names(&entries, priority).await?;
        Ok(entries.iter().map(|entry| entry.current(&names)).collect())
    }

    /// Reconciles cached envelopes older than page 1 against the history-synchronized entries
    /// already held in memory (zero network).
    async fn reconcile(&self, mailbox: &str, envelopes: &[Arc<Envelope>]) -> HashMap<String, Option<Arc<Envelope>>> {
        if envelopes.is_empty() {
            return HashMap::new();
        }
        let names = self.names.lock().expect("label names").as_ref().map(|known| known.names.clone());
        let state = self.state.lock().await;
        if !state.loaded {
            return HashMap::new();
        }
        let mut updates = HashMap::new();
        for envelope in envelopes {
            if state.deleted.contains(&envelope.id) {
                updates.insert(envelope.id.clone(), None);
                continue;
            }
            let Some(entry) = state.entries.get(&envelope.id) else { continue };
            if !entry.in_mailbox(mailbox) {
                updates.insert(envelope.id.clone(), None);
                continue;
            }
            if let Some(names) = &names {
                let current = entry.current(names);
                if *envelope.as_ref() != current {
                    updates.insert(envelope.id.clone(), Some(Arc::new(current)));
                }
            }
        }
        updates
    }

    /// The envelopes as search hits (`Entry::hit`). `attachments` as `lookup` takes it.
    async fn hits(self: &Arc<Self>, ids: &[String], priority: Priority, attachments: bool) -> Result<Vec<SearchHit>, ApiError> {
        let entries = self.lookup(ids, priority, attachments).await?;
        let names = self.names(&entries, priority).await?;
        Ok(entries.iter().map(|entry| entry.hit(&names)).collect())
    }

    async fn imap_hits(
        self: &Arc<Self>,
        messages: Vec<imap::ImapMessage>,
        priority: Priority,
    ) -> Result<Vec<SearchHit>, ApiError> {
        let (entries, names) = self.imap_entries(messages, priority).await?;
        Ok(entries.iter().map(|entry| entry.hit(&names)).collect())
    }

    /// Messages IMAP fetched as entries, with the user labels' ids for their names, as the REST
    /// API lists them, and the inbox category cached for them when IMAP's answer lacks one.
    async fn imap_entries(
        self: &Arc<Self>,
        messages: Vec<imap::ImapMessage>,
        priority: Priority,
    ) -> Result<(Vec<Entry>, Arc<HashMap<String, String>>), ApiError> {
        let has_user_labels = messages.iter().any(|msg| !msg.user_labels.is_empty());
        let names = if has_user_labels {
            let known = self.names.lock().expect("label names").clone();
            let needs_refresh = match &known {
                None => true,
                Some(known) => {
                    let fresh = known.read.elapsed() < NAMES_REFRESH;
                    messages.iter().flat_map(|msg| msg.user_labels.iter()).any(|name| {
                        !known.names.values().any(|k| k == name || k.eq_ignore_ascii_case(name))
                            && (!fresh || !known.missing.contains(&name.to_lowercase()))
                    })
                }
            };
            if needs_refresh {
                self.labels(priority).await?;
                let mut slot = self.names.lock().expect("label names");
                if let Some(current) = slot.as_mut() {
                    let still_missing: Vec<String> = messages
                        .iter()
                        .flat_map(|msg| msg.user_labels.iter())
                        .filter(|name| !current.names.values().any(|k| k == *name || k.eq_ignore_ascii_case(name)))
                        .map(|name| name.to_lowercase())
                        .collect();
                    current.missing.extend(still_missing);
                    current.names.clone()
                } else {
                    Arc::default()
                }
            } else {
                known.map(|k| k.names).unwrap_or_default()
            }
        } else {
            self.names.lock().expect("label names").as_ref().map(|k| k.names.clone()).unwrap_or_default()
        };

        let by_name: HashMap<&str, &str> = names.iter().map(|(id, name)| (name.as_str(), id.as_str())).collect();
        let mut state = self.state.lock().await;
        self.load(&mut state);
        let entries: Vec<Entry> = messages
            .into_iter()
            .map(|msg| {
                let mut labels = msg.system_labels;
                for name in &msg.user_labels {
                    if let Some(id) = by_name.get(name.as_str()).copied().or_else(|| {
                        names.iter().find(|(_, known)| known.eq_ignore_ascii_case(name)).map(|(id, _)| id.as_str())
                    }) {
                        labels.insert(id.to_string());
                    }
                }
                if let Some(cached) = state.entries.get(&msg.id) {
                    for (category, _, _) in CATEGORIES {
                        if cached.labels.contains(category) {
                            labels.insert(category.into());
                        }
                    }
                }
                let envelope = Envelope {
                    id: msg.id,
                    thread: msg.thread,
                    message_id: msg.message_id,
                    in_reply_to: msg.in_reply_to,
                    flags: BTreeSet::new(),
                    subject: msg.subject,
                    from: msg.from,
                    to: msg.to,
                    date: msg.date,
                    size: msg.size,
                    has_attachment: msg.has_attachment,
                    tags: BTreeSet::new(),
                    provider_category: None,
                    important: false,
                };
                Entry { envelope, labels }
            })
            .collect();
        Ok((entries, names))
    }

    /// Entries of `ids` in that order, fetching metadata for the ones not cached; messages that
    /// no longer exist are left out. Ids another caller is already fetching share that fetch,
    /// unless it runs in the background and this caller is interactive: someone waiting on a
    /// list doesn't wait out background work's rate limiting (MS-546).
    /// A multipart/mixed message has attachments only if a part carries a file name, which
    /// metadata doesn't show: `attachments` checks those not checked yet, else they stay
    /// unknown (`has_attachment` None) until a lookup that does.
    async fn lookup(self: &Arc<Self>, ids: &[String], priority: Priority, attachments: bool) -> Result<Vec<Entry>, ApiError> {
        let waits: Vec<Fetch> = {
            let mut state = self.state.lock().await;
            self.load(&mut state);
            let unknown: Vec<&String> = ids.iter().filter(|id| !state.entries.contains_key(*id)).collect();
            let missing: Vec<String> = unknown
                .iter()
                .filter(|id| {
                    state.loading.get(**id).is_none_or(|loading| {
                        loading.priority == Priority::Background && priority == Priority::Interactive
                    })
                })
                .map(|id| (*id).clone())
                .collect();
            if !missing.is_empty() {
                state.fetches += 1;
                let number = state.fetches;
                let cache = self.clone();
                let ids = missing.clone();
                let task = tokio::spawn(async move {
                    let inner = cache.clone();
                    let work_ids = ids.clone();
                    let work = tokio::spawn(async move {
                        tokio::time::timeout(CACHE_OP_TIMEOUT, inner.fetch_chunks(&work_ids, priority, attachments))
                            .await
                            .unwrap_or_else(|_| Err(ApiError::new(0, "Gmail envelope fetch timed out.")))
                    });
                    let result = work
                        .await
                        .unwrap_or_else(|error| Err(ApiError::new(0, format!("Gmail envelope fetch failed: {error}"))));
                    let mut state = cache.state.lock().await;
                    for id in &ids {
                        // An interactive fetch may have taken over the id meanwhile.
                        if state.loading.get(id).is_some_and(|loading| loading.number == number) {
                            state.loading.remove(id);
                        }
                    }
                    result.map(Arc::new)
                });
                let fetch: Fetch = async move {
                    task.await
                        .unwrap_or_else(|error| Err(ApiError::new(0, format!("Gmail envelope fetch failed: {error}"))))
                }
                .boxed()
                .shared();
                for id in missing {
                    state.loading.insert(id, Loading { number, priority, fetch: fetch.clone() });
                }
            }
            let mut waits: Vec<Fetch> = Vec::new();
            for id in unknown {
                if let Some(Loading { fetch, .. }) = state.loading.get(id)
                    && !waits.iter().any(|known| known.ptr_eq(fetch))
                {
                    waits.push(fetch.clone());
                }
            }
            waits
        };
        let mut fetched: HashMap<String, Entry> = HashMap::new();
        for wait in waits {
            for (id, entry) in wait.await?.iter() {
                fetched.entry(id.clone()).or_insert_with(|| entry.clone());
            }
        }
        let mut entries: Vec<Entry> = {
            let state = self.state.lock().await;
            ids.iter().filter_map(|id| state.entries.get(id).or_else(|| fetched.get(id)).cloned()).collect()
        };
        if !attachments {
            return Ok(entries);
        }
        let unchecked: Vec<String> =
            entries.iter().filter(|entry| entry.envelope.has_attachment.is_none()).map(|entry| entry.envelope.id.clone()).collect();
        if !unchecked.is_empty() {
            let with_files = self.with_files(&unchecked, priority).await?;
            let mut state = self.state.lock().await;
            for entry in entries.iter_mut().filter(|entry| entry.envelope.has_attachment.is_none()) {
                let has = Some(with_files.contains(&entry.envelope.id));
                entry.envelope.has_attachment = has;
                if let Some(cached) = state.entries.get_mut(&entry.envelope.id) {
                    cached.envelope.has_attachment = has;
                }
            }
            self.schedule_save(&mut state);
        }
        Ok(entries)
    }


    async fn fetch_chunks(
        self: &Arc<Self>,
        ids: &[String],
        priority: Priority,
        attachments: bool,
    ) -> Result<HashMap<String, Entry>, ApiError> {
        // The baseline comes first: history from it replays any change racing the fetch.
        if self.state.lock().await.history_id.is_none() {
            let baseline = self.history_id(priority).await?;
            let mut state = self.state.lock().await;
            if state.history_id.is_none() {
                state.history_id = baseline;
            }
        }
        // Fifty at a time, each stored as it lands: a refusal or quit midway keeps what came before.
        let mut fetched = HashMap::new();
        for chunk in ids.chunks(50) {
            let since = self.state.lock().await.generation;
            let mut entries = self.imap_lookup(chunk, priority).await;
            let missing: Vec<String> =
                chunk.iter().filter(|id| !entries.iter().any(|entry| entry.envelope.id == **id)).cloned().collect();
            if !missing.is_empty() {
                entries.extend(self.api_entries(&missing, priority, attachments).await?);
            }
            let mut state = self.state.lock().await;
            let stale = state.changed(since);
            for entry in entries {
                let id = entry.envelope.id.clone();
                if let Some(stale) = &stale
                    && !stale.contains(&id)
                    && !state.entries.contains_key(&id)
                {
                    state.deleted.remove(&id);
                    state.entries.insert(id.clone(), entry.clone());
                }
                fetched.insert(id, entry);
            }
            self.schedule_save(&mut state);
        }
        Ok(fetched)
    }

    /// Entries of the messages among `ids` that IMAP finds, which costs no quota (MS-395); none
    /// when IMAP is unavailable. Gmail's message ids are its `X-GM-MSGID`s in hex.
    async fn imap_lookup(self: &Arc<Self>, ids: &[String], priority: Priority) -> Vec<Entry> {
        let numeric: Vec<u64> = ids.iter().filter_map(|id| u64::from_str_radix(id, 16).ok()).collect();
        match self.imap.messages(&numeric, priority).await {
            Ok(messages) if !messages.is_empty() => {
                self.imap_entries(messages, priority).await.map(|(entries, _)| entries).unwrap_or_default()
            }
            _ => Vec::new(),
        }
    }

    /// Entries of `ids` from the REST API's metadata (20 units each). A multipart/mixed message
    /// takes the attachment check (60 more) when `attachments`, else its attachments stay unknown.
    async fn api_entries(&self, ids: &[String], priority: Priority, attachments: bool) -> Result<Vec<Entry>, ApiError> {
        let messages = self.metadata(ids, &metadata_query(), 20, priority).await?;
        let mixed: Vec<String> = messages
            .iter()
            .filter(|message| {
                message.payload.as_ref().and_then(|payload| payload.mime_type.as_deref()).map(str::to_lowercase).as_deref()
                    == Some("multipart/mixed")
            })
            .map(|message| message.id.clone())
            .collect();
        let with_files = if attachments && !mixed.is_empty() { Some(self.with_files(&mixed, priority).await?) } else { None };
        Ok(messages
            .iter()
            .map(|message| {
                let has_attachment = match &with_files {
                    Some(with_files) => Some(with_files.contains(&message.id)),
                    None => (!mixed.contains(&message.id)).then_some(false),
                };
                entry(message, has_attachment)
            })
            .collect())
    }

    /// The mailbox's current history id.
    async fn history_id(&self, priority: Priority) -> Result<Option<u64>, ApiError> {
        #[derive(Deserialize)]
        struct Profile {
            #[serde(rename = "historyId")]
            history_id: Option<String>,
        }
        let url = self.endpoints.url("profile", &[("fields", "historyId")]);
        let profile: Profile = self.api.get(&url, priority, 1).await?;
        Ok(profile.history_id.and_then(|id| id.parse().ok()))
    }

    /// Which of `ids`, multipart/mixed messages, carry a file: a part with a file name.
    async fn with_files(&self, ids: &[String], priority: Priority) -> Result<HashSet<String>, ApiError> {
        Ok(self
            .metadata(ids, &parts_query(), 60, priority)
            .await?
            .into_iter()
            .filter(|message| message.payload.as_ref().is_some_and(Part::has_file))
            .map(|message| message.id)
            .collect())
    }

    async fn metadata(&self, ids: &[String], query: &str, unit_cost: u32, priority: Priority) -> Result<Vec<GmailMessage>, ApiError> {
        let found: HashMap<String, GmailMessage> =
            batch_get(&self.api, &self.endpoints, "messages", ids, query, unit_cost, priority).await?;
        Ok(found.into_values().collect())
    }
}

fn metadata_query() -> String {
    let mut query: Vec<(&str, &str)> = vec![("format", "metadata")];
    for header in ["From", "To", "Subject", "Message-ID", "In-Reply-To", "References"] {
        query.push(("metadataHeaders", header));
    }
    query.push(("fields", "id,threadId,labelIds,historyId,internalDate,sizeEstimate,payload(mimeType,headers)"));
    api::form_encoded(query)
}

/// The part tree's file names, two levels deep, without bodies or headers.
fn parts_query() -> String {
    api::form_encoded([("format", "full"), ("fields", "id,payload(parts(filename,parts(filename)))")])
}

fn entry(message: &GmailMessage, has_attachment: Option<bool>) -> Entry {
    let payload = message.payload.as_ref();
    let header = |name: &str| payload.and_then(|payload| payload.header(name));
    let in_reply_to = text::parse_message_id_list(header("In-Reply-To"));
    let in_reply_to = if in_reply_to.is_empty() {
        text::parse_message_id_list(header("References")).into_iter().last().into_iter().collect()
    } else {
        in_reply_to
    };
    let envelope = Envelope {
        id: message.id.clone(),
        thread: message.thread_id.clone(),
        message_id: header("Message-ID").map(text::normalize_message_id).filter(|id| !id.is_empty()),
        in_reply_to,
        flags: BTreeSet::new(),
        subject: text::decode_header(header("Subject").unwrap_or("")),
        from: text::parse_address_list(header("From").unwrap_or("")),
        to: text::parse_address_list(header("To").unwrap_or("")),
        date: message.internal_date.as_deref().and_then(|ms| ms.parse::<f64>().ok()).map(|ms| date_from_unix(ms / 1000.0)),
        size: message.size_estimate.unwrap_or(0),
        has_attachment,
        // Named from the labels as the envelope is read (`Entry::current`), as are these.
        tags: BTreeSet::new(),
        provider_category: None,
        important: false,
    };
    Entry { envelope, labels: message.label_ids.iter().flatten().cloned().collect() }
}

// MARK: - Content


/// Walks a `format=full` payload: picks the HTML and plain bodies, stores every other part
/// through `MessageAssembly` in part order, and renders forwarded messages inline.
struct Renderer {
    assembly: MessageAssembly,
    fetched: HashMap<String, Vec<u8>>,
    next_index: i64,
}

impl Renderer {
    fn render(&mut self, part: &Part, related: bool) -> Option<Segment> {
        let mime = part.mime_type.as_deref().unwrap_or("").to_lowercase();
        if mime.starts_with("multipart/") {
            let children = part.parts.as_deref().unwrap_or(&[]);
            if mime == "multipart/alternative" {
                let segments = self.render_all(children, false);
                let html = segments.iter().rev().find(|segment| segment.primary).and_then(|segment| segment.html.clone());
                let text = segments.iter().rev().find(|segment| segment.text.is_some()).and_then(|segment| segment.text.clone());
                return (html.is_some() || text.is_some()).then(|| Segment { primary: html.is_some(), html, text });
            }
            let is_related = mime == "multipart/related";
            let segments = self.render_all(children, is_related);
            return combine(segments);
        }
        if mime == "message/rfc822" {
            return self.attached_message(part);
        }
        let disposition = part.header("Content-Disposition").unwrap_or("").to_lowercase();
        let filename = part.filename.as_deref().unwrap_or("");
        if (mime == "text/plain" || mime == "text/html") && !disposition.starts_with("attachment") && filename.is_empty() {
            let charset = text::header_parameter("charset", part.header("Content-Type"));
            let decoded = text::decode_charset(&self.data(part).unwrap_or_default(), charset.as_deref());
            return Some(if mime == "text/html" {
                Segment { html: Some(decoded), text: None, primary: true }
            } else {
                Segment { html: None, text: Some(decoded), primary: false }
            });
        }
        let bytes = self.data(part)?;
        let inline = disposition.starts_with("inline");
        // Images placed inline between bodies (Apple Mail) rather than referenced from the HTML.
        let placed = inline && !related && mime.starts_with("image/");
        let index = self.next_index;
        self.next_index += 1;
        let content_id = part.header("Content-ID").map(String::from).or_else(|| placed.then(|| format!("ms-part-{index}")));
        let attachment = self.assembly.store(
            &bytes,
            index,
            (!filename.is_empty()).then_some(filename),
            &mime,
            content_id.as_deref(),
            inline,
        );
        let cid = attachment.content_id.filter(|cid| placed && text::escape_html(cid) == *cid)?;
        Some(Segment { html: Some(format!("<p><img src=\"cid:{cid}\" style=\"max-width:100%\"></p>")), text: None, primary: false })
    }

    fn render_all(&mut self, parts: &[Part], related: bool) -> Vec<Segment> {
        parts.iter().filter_map(|part| self.render(part, related)).collect()
    }

    /// A forwarded message: rendered below a headline when Gmail spelled out its parts, else
    /// offered as an `.eml` attachment.
    fn attached_message(&mut self, part: &Part) -> Option<Segment> {
        let nested = part.parts.as_deref().unwrap_or(&[]);
        if nested.is_empty() {
            let bytes = self.data(part)?;
            let filename = part.filename.as_deref().filter(|name| !name.is_empty()).unwrap_or("message.eml");
            self.assembly.store(&bytes, self.next_index, Some(filename), "message/rfc822", None, false);
            self.next_index += 1;
            return None;
        }
        let source = std::iter::once(part).chain(nested.iter()).find(|candidate| candidate.header("From").is_some());
        let inner = if nested.len() == 1 { self.render(&nested[0], false) } else { combine(self.render_all(nested, false)) };
        let inner_html = inner.as_ref().filter(|inner| inner.primary).and_then(|inner| inner.html.clone());
        let inner_text = inner
            .as_ref()
            .and_then(|inner| inner.text.clone())
            .or_else(|| inner_html.as_deref().map(text::strip_html))
            .unwrap_or_default();
        let from = text::parse_address_list(source.and_then(|source| source.header("From")).unwrap_or(""));
        let subject = text::decode_header(source.and_then(|source| source.header("Subject")).unwrap_or(""));
        let attached = AttachedMessage::new(from.first(), &subject, inner_html.as_deref(), &inner_text);
        Some(Segment { primary: attached.has_html, html: Some(attached.html), text: Some(attached.text) })
    }

    fn data(&self, part: &Part) -> Option<Vec<u8>> {
        let body = part.body.as_ref()?;
        if let Some(data) = &body.data {
            return text::base64_url_decode(data);
        }
        body.attachment_id.as_ref().and_then(|id| self.fetched.get(id).cloned())
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_alternatives_inline_images_and_forwards() {
        let directory = std::env::temp_dir().join(format!("mailstream-gmail-render-{}", std::process::id()));
        let encode = |text: &str| base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, text);
        let payload: Part = serde_json::from_value(serde_json::json!({
            "mimeType": "multipart/mixed",
            "parts": [
                { "mimeType": "multipart/alternative", "parts": [
                    { "mimeType": "text/plain", "headers": [{ "name": "Content-Type", "value": "text/plain; charset=utf-8" }], "body": { "data": encode("Hello") } },
                    { "mimeType": "text/html", "body": { "data": encode("<p>Hello</p>") } },
                ]},
                { "mimeType": "image/png", "filename": "a.png", "headers": [{ "name": "Content-Disposition", "value": "inline" }], "body": { "data": encode("png") } },
                { "mimeType": "message/rfc822", "parts": [
                    { "mimeType": "text/plain", "headers": [{ "name": "From", "value": "Bob <b@x.com>" }, { "name": "Subject", "value": "Old" }], "body": { "data": encode("Earlier") } },
                ]},
            ],
        }))
        .unwrap();
        let mut renderer = Renderer {
            assembly: MessageAssembly::new(directory.clone(), "mscid://k/".into()).unwrap(),
            fetched: HashMap::new(),
            next_index: 0,
        };
        let body = renderer.render(&payload, false).unwrap();
        assert!(body.primary);
        assert_eq!(
            body.html.as_deref(),
            Some(
                "<p>Hello</p><p><img src=\"cid:ms-part-0\" style=\"max-width:100%\"></p><div class=\"ms-attached-message\"><div class=\"ms-attached-headline\">Attached message from &quot;Bob&quot; &lt;b@x.com&gt;: Old</div><div class=\"ms-plain\">Earlier\n</div></div>"
            )
        );
        assert_eq!(body.text.as_deref(), Some("Hello\n\n---------- Attached message from \"Bob\" <b@x.com>: Old ----------\nEarlier"));
        let content = renderer.assembly.finish(body.html, body.text, vec![], vec![], vec![]);
        assert!(content.html.unwrap().contains("mscid://k/0-a.png"));
        assert!(content.attachments.is_empty());
        std::fs::remove_dir_all(directory).unwrap();
    }

    /// A `Gmail` for the account `sign_in_all` signed in under `config`, over `imap`, with an
    /// envelope cache of its own in `cache`.
    fn gmail_for(config: &crate::Config, imap: Option<ImapEndpoint>, cache: &str) -> Gmail {
        let keychain = crate::keychain::Keychain::new(config.keychain_service.clone(), config.keychain_directory.clone());
        let oauth = Arc::new(crate::oauth::OAuth::new(config.oauth.clone()));
        let signed_in = HashMap::from([(
            "me@gmail.com".to_string(),
            crate::tokens::SignedIn { provider: crate::Provider::Google, scopes: vec!["https://mail.google.com/".into()] },
        )]);
        let tokens = Arc::new(crate::tokens::Tokens::new(keychain, oauth, config.built_in_clients.clone(), signed_in));
        let api = Arc::new(Api::gmail("me@gmail.com", tokens));
        let endpoints = GmailEndpoints { imap, ..config.endpoints.gmail.clone() };
        Gmail::new(api, Arc::new(endpoints), &config.cache_directory.join(cache))
    }

    #[tokio::test]
    async fn imap_search_maps_ids_thread_tags_important_flags_and_attachments() {
        use std::sync::atomic::AtomicUsize;
        use crate::fake_imap::{FakeImapConfig, FakeImapMessage, FakeImapServer};
        use crate::testkit::{FakeServer, Reply, cleanup, mail_account, server_config, sign_in_all, token_reply};

        let tokens = Arc::new(AtomicUsize::new(0));
        let server = {
            let tokens = tokens.clone();
            FakeServer::start(move |req| {
                if req.path == "/token" {
                    return token_reply(&tokens);
                }
                if req.path == "/gmail/v1/users/me/labels" {
                    return Reply::json(serde_json::json!({
                        "labels": [
                            { "id": "INBOX", "name": "INBOX", "type": "system" },
                            { "id": "Label_1", "name": "Receipts", "type": "user" },
                            { "id": "Label_2", "name": "Bills \"Q4\" \\ 2026", "type": "user" }
                        ]
                    }));
                }
                Reply::status(404, serde_json::json!({}))
            })
        };
        let imap = FakeImapServer::start(FakeImapConfig {
            messages: vec![FakeImapMessage {
                uid: 42,
                msg_id: 0x11be0a6e39d8e501,
                thr_id: 0x22be0a6e39d8e500,
                labels: vec!["\\Inbox".into(), "\\Important".into(), "Receipts".into(), "Bills \"Q4\" \\ 2026".into()],
                flags: vec!["\\Flagged".into()],
                internal_date: "14-Nov-2026 08:00:00 +0000".into(),
                size: 4096,
                bodystructure: r#"(("TEXT" "PLAIN" ("CHARSET" "UTF-8") NIL NIL "7BIT" 12 1 NIL NIL NIL)("APPLICATION" "PDF" ("NAME" "invoice.pdf") NIL NIL "BASE64" 512 NIL ("ATTACHMENT" ("FILENAME" "invoice.pdf")) NIL) "MIXED" ("BOUNDARY" "m") NIL NIL)"#.into(),
                headers: vec![
                    ("From".into(), "Vendor <billing@x.com>".into()),
                    ("To".into(), "Me <me@gmail.com>".into()),
                    ("Subject".into(), "Receipt".into()),
                    ("Message-ID".into(), "<r42@x>".into()),
                ],
                raw: None,
            }],
            ..FakeImapConfig::default()
        });
        let config = server_config(&server);
        sign_in_all(&config, &[mail_account("me@gmail.com", "google")]);
        let gmail = gmail_for(&config, Some(imap.endpoint.clone()), "imap");

        let hits = gmail.search("Receipt", 25, true).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].mailbox, "INBOX");
        let env = &hits[0].envelope;
        assert_eq!(env.id, "11be0a6e39d8e501");
        assert_eq!(env.thread.as_deref(), Some("22be0a6e39d8e500"));
        assert!(env.important);
        assert!(env.is_flagged());
        assert!(!env.is_seen());
        assert_eq!(env.has_attachment, Some(true));
        assert_eq!(env.size, 4096);
        assert!(env.tags.contains("Receipts"));
        assert!(env.tags.contains("Bills \"Q4\" \\ 2026"), "{:?}", env.tags);
        cleanup(&config);
    }

    /// A listing's messages not seen before take their envelopes from IMAP: no `messages.get`
    /// batch, and the envelopes the REST API gives, inbox categories included. IMAP failing, or
    /// lacking a message (All Mail leaves out Trash), leaves the message to the REST API (MS-395).
    #[tokio::test]
    async fn listing_fetches_unseen_envelopes_over_imap_as_the_api_gives_them() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use serde_json::{Value, json};
        use crate::fake_imap::{FakeImapConfig, FakeImapMessage, FakeImapServer};
        use crate::mail_tests::{gmail_batch, header};
        use crate::testkit::{FakeServer, Reply, cleanup, mail_account, server_config, sign_in_all, token_reply};

        // 14-Nov-2026 08:00:00 UTC.
        const START: i64 = 1_794_643_200;
        const MIXED_FILE: &str = r#"(("TEXT" "PLAIN" ("CHARSET" "UTF-8") NIL NIL "7BIT" 12 1 NIL NIL NIL)("APPLICATION" "PDF" ("NAME" "menu.pdf") NIL NIL "BASE64" 512 NIL ("ATTACHMENT" ("FILENAME" "menu.pdf")) NIL) "MIXED" ("BOUNDARY" "m") NIL NIL)"#;
        const MIXED_TEXT: &str = r#"(("TEXT" "PLAIN" ("CHARSET" "UTF-8") NIL NIL "7BIT" 12 1 NIL NIL NIL)("TEXT" "HTML" ("CHARSET" "UTF-8") NIL NIL "7BIT" 12 1 NIL NIL NIL) "MIXED" ("BOUNDARY" "m") NIL NIL)"#;
        const PLAIN: &str = r#"("TEXT" "PLAIN" ("CHARSET" "UTF-8") NIL NIL "7BIT" 10 1 NIL NIL NIL)"#;
        let categories = ["CATEGORY_SOCIAL", "CATEGORY_SOCIAL", "CATEGORY_PROMOTIONS", "CATEGORY_PROMOTIONS", "CATEGORY_UPDATES"]
            .into_iter()
            .chain(["CATEGORY_FORUMS", "CATEGORY_PERSONAL", "CATEGORY_PERSONAL", "CATEGORY_PERSONAL"])
            .map(Some)
            .chain([None]);
        let categories: Vec<Option<&str>> = categories.collect();

        let mut metadata: HashMap<String, Value> = HashMap::new();
        let mut inbox = Vec::new();
        let mut on_imap = Vec::new();
        let mut searches_finding: HashMap<u32, &str> = HashMap::new();
        for n in 0..50u32 {
            let msg_id = 0x18a0_0000_0000_0000u64 + u64::from(n);
            let thread = 0x28a0_0000_0000_0000u64 + u64::from(n / 2);
            let id = format!("{msg_id:x}");
            let sent = n % 10 == 9;
            let (unread, starred, important, receipt) = (!sent && n % 3 == 0, n % 7 == 0, n % 5 == 0, n % 4 == 0);
            let category = categories[n as usize % 10];

            let mut labels = vec![if sent { "SENT" } else { "INBOX" }];
            let mut imap_labels = vec![if sent { "\\Sent" } else { "\\Inbox" }.to_string()];
            let mut flags = Vec::new();
            if unread {
                labels.push("UNREAD");
            } else {
                flags.push("\\Seen".to_string());
            }
            if starred {
                labels.push("STARRED");
                imap_labels.push("\\Starred".into());
                flags.push("\\Flagged".into());
            }
            if important {
                labels.push("IMPORTANT");
                imap_labels.push("\\Important".into());
            }
            if receipt {
                labels.push("Label_1");
                imap_labels.push("Receipts".into());
            }
            if let Some(category) = category {
                labels.push(category);
                let search = CATEGORIES.iter().find(|(label, _, _)| *label == category).map(|(_, _, search)| *search);
                searches_finding.insert(100 + n, search.unwrap());
            }

            let mut headers = vec![
                ("From", format!("Person {n} <p{n}@x.com>")),
                ("To", "Me <me@gmail.com>".to_string()),
                ("Subject", format!("Topic {n}")),
                ("Message-ID", format!("<m{n}@x>")),
            ];
            if n % 2 == 1 {
                headers.push(("In-Reply-To", format!("<m{}@x>", n - 1)));
            }
            let (mime, parts, bodystructure) = match n % 6 {
                0 => ("multipart/mixed", json!([{ "filename": "" }, { "filename": "menu.pdf" }]), MIXED_FILE),
                1 => ("multipart/mixed", json!([{ "filename": "" }, { "filename": "" }]), MIXED_TEXT),
                _ => ("text/plain", Value::Null, PLAIN),
            };
            metadata.insert(
                id.clone(),
                json!({
                    "id": id, "threadId": format!("{thread:x}"), "labelIds": labels,
                    "internalDate": ((START + i64::from(n) * 60) * 1000).to_string(), "sizeEstimate": 1000 + n,
                    "payload": {
                        "mimeType": mime, "parts": parts,
                        "headers": headers.iter().map(|(name, value)| header(name, value)).collect::<Vec<_>>(),
                    },
                }),
            );
            on_imap.push(FakeImapMessage {
                uid: 100 + n,
                msg_id,
                thr_id: thread,
                labels: imap_labels,
                flags,
                internal_date: format!("14-Nov-2026 08:{n:02}:00 +0000"),
                size: 1000 + n,
                bodystructure: bodystructure.into(),
                headers: headers.into_iter().map(|(name, value)| (name.to_string(), value)).collect(),
                raw: None,
            });
            inbox.push(id);
        }
        // In Trash, which IMAP's All Mail leaves out.
        metadata.insert(
            "7a0".into(),
            json!({
                "id": "7a0", "threadId": "7a0", "labelIds": ["TRASH"], "internalDate": (START * 1000).to_string(),
                "payload": { "mimeType": "text/plain", "headers": [header("From", "Dee <dee@x.com>"), header("Subject", "Deleted")] },
            }),
        );

        let (tokens, batches) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let server = {
            let (tokens, batches, metadata, inbox) = (tokens.clone(), batches.clone(), metadata.clone(), inbox.clone());
            FakeServer::start(move |request| {
                if request.path == "/token" {
                    return token_reply(&tokens);
                }
                if request.path == "/batch/gmail/v1" {
                    batches.fetch_add(1, Ordering::SeqCst);
                    return gmail_batch(request, &metadata);
                }
                match request.path.strip_prefix("/gmail/v1/users/me/") {
                    Some("labels") => Reply::json(json!({ "labels": [
                        { "id": "INBOX", "name": "INBOX", "type": "system" }, { "id": "SENT", "name": "SENT", "type": "system" },
                        { "id": "TRASH", "name": "TRASH", "type": "system" }, { "id": "Label_1", "name": "Receipts", "type": "user" },
                    ]})),
                    Some("profile" | "history") => Reply::json(json!({ "historyId": "100" })),
                    Some("messages") => {
                        let ids: Vec<&str> = match request.param("labelIds") {
                            Some("INBOX") => inbox.iter().map(String::as_str).collect(),
                            Some("TRASH") => vec!["7a0"],
                            _ => vec![],
                        };
                        let items: Vec<Value> = ids.iter().map(|id| json!({ "id": id })).collect();
                        Reply::json(json!({ "messages": items, "resultSizeEstimate": ids.len() }))
                    }
                    _ => Reply::status(404, json!({ "error": { "message": "Not Found" } })),
                }
            })
        };
        let imap = FakeImapServer::start(FakeImapConfig {
            messages: on_imap,
            matches: Box::new(move |query, msg| searches_finding.get(&msg.uid) == Some(&query)),
            ..FakeImapConfig::default()
        });
        let failing = FakeImapServer::start(FakeImapConfig { fail_search: true, ..FakeImapConfig::default() });
        let config = server_config(&server);
        sign_in_all(&config, &[mail_account("me@gmail.com", "google")]);

        let over_imap = gmail_for(&config, Some(imap.endpoint.clone()), "imap");
        let page = over_imap.envelopes("INBOX", None, 50, Priority::Interactive).await.unwrap().envelopes;
        assert_eq!(page.len(), 50);
        assert_eq!(batches.load(Ordering::SeqCst), 0, "no messages.get batch");
        assert_eq!(
            (imap.lookups.load(Ordering::SeqCst), imap.fetches.load(Ordering::SeqCst)),
            (6, 1),
            "one search by id, one fetch, one search per category"
        );

        let over_api = gmail_for(&config, None, "api");
        let expected = over_api.envelopes("INBOX", None, 50, Priority::Interactive).await.unwrap().envelopes;
        assert!(batches.load(Ordering::SeqCst) > 0);
        assert_eq!(page, expected);
        // What both agree on is all there.
        let first = &page[0];
        assert_eq!((first.id.as_str(), first.thread.as_deref()), ("18a0000000000000", Some("28a0000000000000")));
        assert_eq!(page[1].thread, first.thread);
        assert_eq!(page[1].in_reply_to, ["m0@x"]);
        assert!(first.important && first.is_flagged() && !first.is_seen() && first.tags.contains("Receipts"));
        assert_eq!((first.has_attachment, page[1].has_attachment, page[2].has_attachment), (Some(true), Some(false), Some(false)));
        let in_category = |category| page.iter().filter(|envelope| envelope.provider_category == category).count();
        assert_eq!(in_category(Some(ProviderCategory::Social)), 10);
        assert_eq!(in_category(Some(ProviderCategory::Personal)), 15);
        assert_eq!(in_category(None), 5);

        let fallback = gmail_for(&config, Some(failing.endpoint.clone()), "fallback");
        assert_eq!(fallback.envelopes("INBOX", None, 50, Priority::Interactive).await.unwrap().envelopes, expected);
        assert_eq!(failing.lookups.load(Ordering::SeqCst), 1);

        let before = batches.load(Ordering::SeqCst);
        let trash = over_imap.envelopes("TRASH", None, 50, Priority::Interactive).await.unwrap().envelopes;
        assert_eq!(trash.iter().map(|envelope| envelope.subject.as_str()).collect::<Vec<_>>(), ["Deleted"]);
        assert!(batches.load(Ordering::SeqCst) > before, "IMAP lacks it: the REST API answers");
        cleanup(&config);
    }

    #[test]
    fn batch_size_keeps_each_batch_within_gmail_burst_and_its_share_of_parts() {
        assert_eq!(batch_size(1, 50), 50);
        assert_eq!(batch_size(20, 50), 50);
        assert_eq!(batch_size(40, 50), 25);
        assert_eq!(batch_size(60, 50), 16);
        assert_eq!(batch_size(20, 10), 10);
        assert_eq!(batch_size(60, 20), 16);
        assert!(25 * 40 <= crate::api::QuotaBudget::GMAIL_BATCH_UNITS);
        assert!(16 * 60 <= crate::api::QuotaBudget::GMAIL_BATCH_UNITS);
    }

    /// MS-546: Gmail refuses a batch's parts past the user's concurrent request limit. Batches
    /// stay within their priority's share of sub-requests, refused parts go again by themselves,
    /// and an interactive lookup doesn't wait on a background fetch of the same messages that
    /// Gmail keeps refusing.
    #[tokio::test(flavor = "multi_thread")]
    async fn crowded_batches_stay_small_and_leave_interactive_lookups_alone() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use serde_json::{Value, json};
        use crate::testkit::{FakeServer, Reply, cleanup, mail_account, server_config, sign_in_all, token_reply};

        const CROWDED: &str = r#"{"error":{"code":429,"message":"Too many concurrent requests for user.","errors":[{"message":"Too many concurrent requests for user.","domain":"usageLimits","reason":"rateLimitExceeded"}],"status":"RESOURCE_EXHAUSTED"}}"#;
        let sizes: Arc<std::sync::Mutex<Vec<usize>>> = Arc::default();
        let stuck = Arc::new(AtomicUsize::new(0));
        let server = {
            let (sizes, stuck, tokens) = (sizes.clone(), stuck.clone(), AtomicUsize::new(0));
            FakeServer::start(move |request| match request.path.as_str() {
                "/token" => token_reply(&tokens),
                "/gmail/v1/users/me/profile" => Reply::json(json!({ "historyId": "100" })),
                "/batch/gmail/v1" => {
                    let text = request.text();
                    let refuses_all = text.contains("/messages/stuck?");
                    if refuses_all {
                        stuck.fetch_add(1, Ordering::SeqCst);
                    }
                    let mut sizes = sizes.lock().unwrap();
                    // The account's other clients are busy: the very first batch gets five parts in.
                    let first = sizes.is_empty();
                    let (mut answer, mut number, mut count) = (String::new(), 0, 0);
                    for line in text.lines() {
                        if let Some(rest) = line.strip_prefix("Content-ID: <m") {
                            number = rest.trim_end_matches('>').parse::<usize>().unwrap();
                        }
                        let Some(target) = line.strip_prefix("GET ") else { continue };
                        let id = target.split('?').next().unwrap().rsplit('/').next().unwrap();
                        count += 1;
                        let (status, body) = if refuses_all || (first && count > 5) {
                            ("429 Too Many Requests", CROWDED.to_string())
                        } else {
                            let message = json!({
                                "id": id, "threadId": id, "labelIds": ["INBOX"], "internalDate": "1700000000000",
                                "payload": { "mimeType": "text/plain", "headers": [{ "name": "Subject", "value": id }] },
                            });
                            ("200 OK", message.to_string())
                        };
                        answer.push_str(&format!(
                            "--resp\r\nContent-Type: application/http\r\nContent-ID: <response-m{number}>\r\n\r\nHTTP/1.1 {status}\r\nContent-Type: application/json\r\n\r\n{body}\r\n"
                        ));
                    }
                    sizes.push(count);
                    answer.push_str("--resp--\r\n");
                    Reply::bytes(200, answer.into_bytes()).header("Content-Type", "multipart/mixed; boundary=resp")
                }
                _ => Reply::status(404, json!({ "error": { "message": "Not Found" } })),
            })
        };
        let config = server_config(&server);
        sign_in_all(&config, &[mail_account("me@gmail.com", "google")]);
        let gmail = gmail_for(&config, None, "crowded");
        let ids = |prefix: &str| (0..30).map(|n| format!("{prefix}{n}")).collect::<Vec<String>>();

        // Background: ten parts a batch; the five refused go again by themselves, and the
        // crowded account halves the background share for the batches after (MS-552).
        let found: HashMap<String, Value> =
            batch_get(&gmail.api, &gmail.endpoints, "messages", &ids("b"), "format=metadata", 20, Priority::Background).await.unwrap();
        assert_eq!(found.len(), 30);
        assert_eq!(*sizes.lock().unwrap(), [10, 5, 5, 5, 5, 5]);
        // Interactive: twenty.
        let found: HashMap<String, Value> =
            batch_get(&gmail.api, &gmail.endpoints, "messages", &ids("i"), "format=metadata", 20, Priority::Interactive).await.unwrap();
        assert_eq!(found.len(), 30);
        assert_eq!(sizes.lock().unwrap()[6..], [20, 10]);

        // A background lookup Gmail keeps refusing holds "c1" and "c2"; an interactive one
        // fetches them itself instead of waiting out the background one's retries.
        let background = {
            let (cache, wanted) = (gmail.cache.clone(), vec!["stuck".to_string(), "c1".into(), "c2".into()]);
            tokio::spawn(async move { cache.lookup(&wanted, Priority::Background, false).await })
        };
        while stuck.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let start = std::time::Instant::now();
        let entries = gmail.cache.lookup(&["c1".to_string(), "c2".into()], Priority::Interactive, false).await.unwrap();
        assert_eq!(entries.iter().map(|entry| entry.envelope.id.as_str()).collect::<Vec<_>>(), ["c1", "c2"]);
        assert!(start.elapsed() < Duration::from_secs(3), "waited {:?} on the background fetch", start.elapsed());
        background.abort();
        cleanup(&config);
    }

    /// Dropping a caller awaiting `EnvelopeCache::synchronize` must not leave `state.running`
    /// stuck, because the history pull runs on its own spawned task and clears `running` on
    /// completion.
    #[tokio::test]
    async fn synchronize_clears_running_after_caller_cancellation() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use serde_json::json;
        use crate::testkit::{FakeServer, Reply, cleanup, mail_account, server_config, sign_in_all, token_reply};

        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let token_calls = AtomicUsize::new(0);
        let server = FakeServer::start(move |req| match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/token") => token_reply(&token_calls),
            ("GET", "/gmail/v1/users/me/history") => {
                let n = seen.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    std::thread::sleep(Duration::from_millis(80));
                }
                Reply::json(json!({ "historyId": (101 + n).to_string() }))
            }
            _ => Reply::status(404, json!({})),
        });
        let config = server_config(&server);
        sign_in_all(&config, &[mail_account("me@gmail.com", "google")]);
        let gmail = gmail_for(&config, None, "cancel");
        {
            let mut state = gmail.cache.state.lock().await;
            state.loaded = true;
            state.history_id = Some(100);
        }

        // Cancel the first caller while the history pull is still in flight.
        let cancelled = tokio::time::timeout(
            Duration::from_millis(15),
            gmail.cache.clone().synchronize(Priority::Interactive),
        )
        .await;
        assert!(cancelled.is_err(), "first caller should time out before the 80ms server reply");

        // Wait for the detached pull task (`PULL_GATHER`, then the 80 ms reply) to clear `state.running`.
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(
            gmail.cache.state.lock().await.running.is_none(),
            "state.running must be cleared even when the initiating caller was dropped"
        );

        // A subsequent synchronize runs cleanly and observes the next historyId.
        gmail.cache.clone().synchronize(Priority::Interactive).await.unwrap();
        assert_eq!(gmail.cache.state.lock().await.history_id, Some(102));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        cleanup(&config);
    }

    /// Listings that start together (one refresh pass's inbox and sent) share one history pull;
    /// one asking after that pull went out gets its own (MS-550).
    #[tokio::test]
    async fn listings_started_together_share_one_history_pull() {
        use std::sync::atomic::AtomicUsize;
        use serde_json::json;
        use crate::testkit::{FakeServer, Reply, cleanup, mail_account, server_config, sign_in_all, token_reply};

        let pulls = Arc::new(AtomicUsize::new(0));
        let server = {
            let (pulls, tokens) = (pulls.clone(), AtomicUsize::new(0));
            FakeServer::start(move |request| match request.path.as_str() {
                "/token" => token_reply(&tokens),
                "/gmail/v1/users/me/history" => {
                    pulls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Reply::json(json!({ "historyId": "100" })).after(Duration::from_millis(200))
                }
                _ => Reply::status(404, json!({})),
            })
        };
        let config = server_config(&server);
        sign_in_all(&config, &[mail_account("me@gmail.com", "google")]);
        let gmail = gmail_for(&config, None, "pull");
        {
            let mut state = gmail.cache.state.lock().await;
            state.loaded = true;
            state.history_id = Some(100);
        }
        let pull = || gmail.cache.clone().synchronize(Priority::Interactive);
        let (inbox, sent) = tokio::join!(pull(), pull());
        inbox.unwrap();
        sent.unwrap();
        assert_eq!(pulls.load(std::sync::atomic::Ordering::SeqCst), 1, "one pass, one pull");

        // A caller arriving while the pull is out still needs a pull of its own after it.
        let first = pull();
        let later = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            pull().await
        };
        let (first, later) = tokio::join!(first, later);
        first.unwrap();
        later.unwrap();
        assert_eq!(pulls.load(std::sync::atomic::Ordering::SeqCst), 3);
        cleanup(&config);
    }

    /// Counts read every shown label once, then only those a history pull saw change, and never
    /// Sent, Spam, Trash or the old `Mailstream/…` labels (MS-549).
    #[tokio::test]
    async fn counts_read_only_shown_labels_that_changed() {
        use std::sync::atomic::AtomicUsize;
        use serde_json::json;
        use crate::testkit::{FakeServer, Reply, cleanup, mail_account, server_config, sign_in_all, token_reply};

        let asked: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let lists = Arc::new(AtomicUsize::new(0));
        let server = {
            let (asked, lists, tokens) = (asked.clone(), lists.clone(), AtomicUsize::new(0));
            FakeServer::start(move |request| match request.path.as_str() {
                "/token" => token_reply(&tokens),
                "/gmail/v1/users/me/labels" => {
                    lists.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Reply::json(json!({ "labels": [
                        { "id": "INBOX", "name": "INBOX", "type": "system" },
                        { "id": "SENT", "name": "SENT", "type": "system" },
                        { "id": "TRASH", "name": "TRASH", "type": "system" },
                        { "id": "STARRED", "name": "STARRED", "type": "system" },
                        { "id": "CATEGORY_SOCIAL", "name": "CATEGORY_SOCIAL", "type": "system" },
                        { "id": "Label_1", "name": "Receipts", "type": "user" },
                        { "id": "Label_2", "name": "Mailstream/Newsletters", "type": "user" },
                    ]}))
                }
                "/gmail/v1/users/me/history" => Reply::json(json!({
                    "historyId": "101",
                    "history": [
                        { "messagesAdded": [{ "message": { "labelIds": ["INBOX", "UNREAD", "CATEGORY_PERSONAL"] } }] },
                        { "labelsAdded": [{ "message": { "id": "m1" }, "labelIds": ["SENT", "Label_2"] }] },
                    ],
                })),
                "/batch/gmail/v1" => {
                    let mut answer = String::new();
                    let mut number = 0;
                    for line in request.text().lines() {
                        if let Some(rest) = line.strip_prefix("Content-ID: <m") {
                            number = rest.trim_end_matches('>').parse::<usize>().unwrap();
                        }
                        let Some(target) = line.strip_prefix("GET ") else { continue };
                        let id = target.split('?').next().unwrap().rsplit('/').next().unwrap();
                        asked.lock().unwrap().push(id.to_string());
                        answer.push_str(&format!(
                            "--resp\r\nContent-Type: application/http\r\nContent-ID: <response-m{number}>\r\n\r\nHTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{}\r\n",
                            json!({ "messagesTotal": 4, "messagesUnread": 2 })
                        ));
                    }
                    answer.push_str("--resp--\r\n");
                    Reply::bytes(200, answer.into_bytes()).header("Content-Type", "multipart/mixed; boundary=resp")
                }
                _ => Reply::status(404, json!({})),
            })
        };
        let config = server_config(&server);
        sign_in_all(&config, &[mail_account("me@gmail.com", "google")]);
        let gmail = gmail_for(&config, None, "counts");
        {
            let mut state = gmail.cache.state.lock().await;
            state.loaded = true;
            state.history_id = Some(100);
        }
        let take = || {
            let mut ids = std::mem::take(&mut *asked.lock().unwrap());
            ids.sort();
            ids
        };
        let lists_now = || lists.load(std::sync::atomic::Ordering::SeqCst);

        // Nothing known yet: every shown label.
        let counts = gmail.counts(false).await.unwrap();
        assert_eq!(take(), ["INBOX", "Label_1", "STARRED"]);
        assert_eq!(counts.get("INBOX"), Some(&(Some(2), Some(4))));
        assert_eq!(lists_now(), 1);

        // A pull that added inbox mail and put Sent and an old AI label on another: only Inbox.
        gmail.cache.clone().synchronize(Priority::Interactive).await.unwrap();
        gmail.counts(false).await.unwrap();
        assert_eq!(take(), ["INBOX"]);
        assert_eq!(lists_now(), 1, "a changed-only count lists no labels");

        // Nothing changed since: nothing asked.
        assert!(gmail.counts(false).await.unwrap().is_empty());
        assert!(take().is_empty());

        // A full count reads every shown label again.
        gmail.counts(true).await.unwrap();
        assert_eq!(take(), ["INBOX", "Label_1", "STARRED"]);
        cleanup(&config);
    }
}
