//! One signed-in account's mail server: Gmail or Microsoft Graph, as the Swift engine's
//! `MailBackend` (`Sources/MailstreamKit/Backend/MailBackend.swift`) reads them. Mailbox and
//! message ids are the provider's own and are what listings and mail.db store.
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use crate::api::{ApiError, Priority};
use crate::gmail::{Gmail, GmailEndpoints};
use crate::graph::Graph;
use crate::model::{Address, Envelope, Mailbox, MessageContent};

/// Where the providers' REST APIs live; tests point them at a local server.
#[derive(Clone, Debug)]
pub struct Endpoints {
    pub gmail: GmailEndpoints,
    pub graph: String,
    /// Google Chat's root (`https://chat.googleapis.com/v1/`).
    pub chat: String,
    /// Google People: contacts, other contacts and the domain directory (contact photos).
    pub people: String,
    /// Google Calendar's root (`https://www.googleapis.com/calendar/v3/`); Outlook calendars are
    /// under `graph`.
    pub calendar: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            gmail: GmailEndpoints::default(),
            graph: crate::graph::ROOT.into(),
            chat: crate::chat_api::ROOT.into(),
            people: "https://people.googleapis.com/v1/".into(),
            calendar: crate::calendar_api::GOOGLE_ROOT.into(),
        }
    }
}

/// Unread and total counts by mailbox id; a mailbox left out keeps the counts it had.
pub type Counts = HashMap<String, (Option<i64>, Option<i64>)>;

/// One page of a mailbox, newest first.
#[derive(Clone, Debug)]
pub struct EnvelopePage {
    pub envelopes: Vec<Envelope>,
    /// The cursor of the next older page; nil at the end.
    pub next: Option<String>,
}

/// A search result: the message and the mailbox it lists under.
#[derive(Clone, Debug)]
pub struct SearchHit {
    pub mailbox: String,
    pub envelope: Envelope,
}

/// What the provider said of a message it sent: Gmail answers the sent copy's id and thread,
/// Outlook nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SentCopy {
    pub id: Option<String>,
    pub thread: Option<String>,
}

/// An account's primary sending identity and any verified send-as aliases.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub primary: Address,
    pub aliases: Vec<Address>,
}

/// The flags a change sets or clears.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flag {
    Seen,
    Flagged,
}

pub enum Backend {
    Gmail(Gmail),
    Graph(Graph),
}

impl Backend {
    /// The account's primary sending address and any verified send-as aliases.
    pub async fn identity(&self) -> Result<Identity, ApiError> {
        match self {
            Self::Gmail(gmail) => gmail.identity().await,
            Self::Graph(graph) => graph.identity().await,
        }
    }

    /// Every mailbox, roles resolved, without counts.
    pub async fn mailboxes(&self) -> Result<Vec<Mailbox>, ApiError> {
        match self {
            Self::Gmail(gmail) => gmail.mailboxes().await,
            Self::Graph(graph) => graph.mailboxes(false).await,
        }
    }

    /// Mailbox counts by id. Gmail reads only the labels changed since its last count unless
    /// `full` (MS-549); Graph reads every folder's in one listing either way.
    pub async fn counts(&self, full: bool) -> Result<Counts, ApiError> {
        match self {
            Self::Gmail(gmail) => gmail.counts(full).await,
            Self::Graph(graph) => Ok(graph
                .mailboxes(true)
                .await?
                .into_iter()
                .map(|mailbox| (mailbox.id, (mailbox.unread, mailbox.total)))
                .collect()),
        }
    }

    /// Newest first; `cursor` is nil for the first page, else the previous page's `next`.
    pub async fn envelopes(
        &self,
        mailbox: &str,
        cursor: Option<&str>,
        page_size: usize,
        priority: Priority,
    ) -> Result<EnvelopePage, ApiError> {
        match self {
            Self::Gmail(gmail) => gmail.envelopes(mailbox, cursor, page_size, priority).await,
            Self::Graph(graph) => graph.envelopes(mailbox, cursor, page_size, priority).await,
        }
    }

    /// Reconciles cached envelopes older than page 1 against what the backend's local history
    /// cache knows right now (zero network). Returns updates only for ids that left `mailbox`
    /// (`None`) or whose metadata changed (`Some`).
    pub async fn reconcile_cached(
        &self,
        mailbox: &str,
        envelopes: &[Arc<Envelope>],
    ) -> HashMap<String, Option<Arc<Envelope>>> {
        match self {
            Self::Gmail(gmail) => gmail.reconcile_cached(mailbox, envelopes).await,
            Self::Graph(_) => HashMap::new(),
        }
    }

    pub fn clear_imap_cooldown(&self) {
        if let Self::Gmail(gmail) = self {
            gmail.clear_imap_cooldown();
        }
    }

    /// Messages anywhere but spam and trash matching `query` in the provider's own syntax.
    /// `quick`: Gmail leaves the attachment check of messages it hasn't shown before for later
    /// (Outlook's answer carries it anyway).
    pub async fn search(&self, query: &str, page_size: usize, quick: bool) -> Result<Vec<SearchHit>, ApiError> {
        match self {
            Self::Gmail(gmail) => gmail.search(query, page_size, quick).await,
            Self::Graph(graph) => graph.search(query, page_size).await,
        }
    }

    /// The messages in `mailbox` whose Message-ID (`Envelope::message_id`) is among
    /// `message_ids` and that are still the newest of their thread, leaving out mail in the
    /// mailboxes `skip` (drafts, trash, junk): mail still waiting where it was (MS-548). A few
    /// requests for all of them: searches by Message-ID in chunks, then one batch for the
    /// threads of what they found.
    pub async fn latest_in(
        &self,
        mailbox: &str,
        message_ids: &[String],
        skip: &[String],
        priority: Priority,
    ) -> Result<Vec<Envelope>, ApiError> {
        match self {
            Self::Gmail(gmail) => gmail.latest_in(mailbox, message_ids, skip, priority).await,
            Self::Graph(graph) => graph.latest_in(mailbox, message_ids, skip, priority).await,
        }
    }

    /// The threads among `threads` (Gmail's threads, Outlook's conversations) holding a message
    /// outside the mailboxes `own` (the user's Sent and Drafts): someone answered them.
    pub async fn answered(&self, threads: &[String], own: &[String]) -> Result<HashSet<String>, ApiError> {
        match self {
            Self::Gmail(gmail) => gmail.answered(threads, own).await,
            Self::Graph(graph) => graph.answered(threads, own).await,
        }
    }

    /// The full message; parts it shows inline or offers as attachments are written into
    /// `directory`, and its HTML references them under `url_base`. Never marks it read.
    pub async fn content(
        &self,
        id: &str,
        directory: PathBuf,
        url_base: String,
        priority: Priority,
    ) -> Result<MessageContent, ApiError> {
        match self {
            Self::Gmail(gmail) => gmail.content(id, directory, url_base, priority).await,
            Self::Graph(graph) => graph.content(id, directory, url_base, priority).await,
        }
    }

    /// The full message over IMAP when available (Gmail only, MS-400), costing no REST quota.
    pub async fn imap_content(
        &self,
        mailbox: &str,
        id: &str,
        directory: PathBuf,
        url_base: String,
        priority: Priority,
    ) -> Option<MessageContent> {
        match self {
            Self::Gmail(gmail) => gmail.imap_content(mailbox, id, directory, url_base, priority).await,
            Self::Graph(_) => None,
        }
    }

    pub async fn set_flag(&self, flag: Flag, on: bool, ids: &[String]) -> Result<(), ApiError> {
        match self {
            Self::Gmail(gmail) => gmail.set_flag(flag, on, ids).await,
            Self::Graph(graph) => graph.set_flag(flag, on, ids).await,
        }
    }

    /// Moves to another mailbox of this account; moving to the `All` mailbox archives.
    pub async fn move_to(&self, ids: &[String], from: &str, to: &str) -> Result<(), ApiError> {
        match self {
            Self::Gmail(gmail) => gmail.move_to(ids, from, to).await,
            Self::Graph(graph) => graph.move_to(ids, to).await,
        }
    }

    /// Deletes for good; only called for messages already in the trash.
    pub async fn delete(&self, ids: &[String]) -> Result<(), ApiError> {
        match self {
            Self::Gmail(gmail) => gmail.delete(ids).await,
            Self::Graph(graph) => graph.delete(ids).await,
        }
    }

    /// Sends and files the copy in Sent. Not idempotent: never repeated.
    pub async fn send(&self, message: &crate::mime::OutgoingMessage) -> Result<SentCopy, ApiError> {
        match self {
            Self::Gmail(gmail) => gmail.send(message).await,
            Self::Graph(graph) => graph.send(message).await,
        }
    }
}

/// The account's authorized requests: Gmail's carry its per-user quota budget, Graph's stay
/// within Outlook's four requests at a time.
pub fn api(account: &str, provider: crate::Provider, tokens: Arc<crate::tokens::Tokens>) -> crate::api::Api {
    match provider {
        crate::Provider::Google => crate::api::Api::gmail(account, tokens),
        crate::Provider::Microsoft => crate::api::Api::graph(account, tokens),
    }
}

/// A backend for `api`'s account on `provider`.
pub fn make(api: Arc<crate::api::Api>, provider: crate::Provider, endpoints: &Endpoints, cache_root: &std::path::Path) -> Backend {
    match provider {
        crate::Provider::Google => Backend::Gmail(Gmail::new(api, Arc::new(endpoints.gmail.clone()), cache_root)),
        crate::Provider::Microsoft => Backend::Graph(Graph::new(api, endpoints.graph.as_str().into())),
    }
}
