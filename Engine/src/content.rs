//! Message bodies and list previews, as the Swift engine's `ContentStore`
//! (`Sources/MailstreamKit/Store/ContentStore.swift`): one shared load per message (mail.db
//! first, then direct low-latency peer (`peer_mail`, MS-400), then Gmail IMAP body, then
//! remaining peers (`peer_mail`, MS-394), else the provider REST API, whose answer is cached),
//! the bodies recently read in memory, and the preview of every message loaded so far.
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use futures::future::{BoxFuture, Shared};

use crate::api::Priority;
use crate::backend::Backend;
use crate::cache::MailCache;
use crate::model::{MessageContent, MessageRef};
use crate::peer_mail::PeerMail;
use crate::text;

/// Bodies kept in memory. Prefetched bodies only fill free room, as the coldest, so they never
/// push out a body a reader used.
const CAPACITY: usize = 80;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// An interactive load took over from this prefetch.
    Replaced,
    Failed(String),
}

type Load = Shared<BoxFuture<'static, Result<Arc<MessageContent>, LoadError>>>;

struct Task {
    load: Load,
    priority: Priority,
    id: u64,
    abort: tokio::task::AbortHandle,
}

#[derive(Default)]
struct State {
    snippets: HashMap<MessageRef, String>,
    bodies: HashMap<MessageRef, Arc<MessageContent>>,
    /// Coldest first.
    order: VecDeque<MessageRef>,
    tasks: HashMap<MessageRef, Task>,
    next_task: u64,
    /// Bodies of mail being sent from here, which the provider doesn't have under these ids
    /// (`mail::pending`): served until released, never evicted.
    held: HashMap<MessageRef, Arc<MessageContent>>,
    /// Bumped by `forget`, so loads in flight then don't bring a removed account's mail back.
    generation: u64,
}

pub struct Contents {
    cache: Arc<MailCache>,
    peers: Arc<PeerMail>,
    state: Mutex<State>,
    /// Called when a preview arrives or changes.
    on_previews: Box<dyn Fn() + Send + Sync>,
}

impl Contents {
    pub fn new(cache: Arc<MailCache>, peers: Arc<PeerMail>, on_previews: impl Fn() + Send + Sync + 'static) -> Self {
        Self { cache, peers, state: Mutex::new(State::default()), on_previews: Box::new(on_previews) }
    }

    pub(crate) fn peers(&self) -> Arc<PeerMail> {
        self.peers.clone()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("contents lock")
    }

    pub fn snippet(&self, message: &MessageRef) -> Option<String> {
        self.state().snippets.get(message).cloned()
    }

    /// Plain-text body of `message` if already held in memory (zero I/O).
    pub fn body_text(&self, message: &MessageRef) -> Option<String> {
        let state = self.state();
        state.held.get(message).or_else(|| state.bodies.get(message)).and_then(|body| body.text.clone())
    }

    /// The message's content, from memory, mail.db or the provider.
    pub async fn load(self: &Arc<Self>, message: &MessageRef, backend: Option<Arc<Backend>>) -> Result<Arc<MessageContent>, String> {
        {
            let state = self.state();
            if let Some(body) = state.held.get(message).or_else(|| state.bodies.get(message)) {
                return Ok(body.clone());
            }
        }
        let generation = self.state().generation;
        let content = self.finish(message, self.task(message, Priority::Interactive, backend)).await?;
        let mut state = self.state();
        if state.generation == generation {
            remember(&mut state, message, content.clone(), false);
        }
        Ok(content)
    }

    /// The preview of `message`, loading the message in the background when none is known.
    pub async fn preview(self: &Arc<Self>, message: &MessageRef, backend: Option<Arc<Backend>>) -> Option<String> {
        if let Some(snippet) = self.snippet(message) {
            return Some(snippet);
        }
        let load = self.task(message, Priority::Background, backend);
        match self.finish(message, load).await {
            Ok(content) => Some(content.snippet.clone()),
            Err(_) => self.snippet(message),
        }
    }

    /// Loads `message` at `priority` and returns `(snippet, full_plain_text)` for new-mail
    /// enrichment and OTP extraction. Uses `Priority::Interactive` for newly arrived inbox mail so
    /// it never queues behind background list prefetches.
    pub async fn preview_with_text(
        self: &Arc<Self>,
        message: &MessageRef,
        backend: Option<Arc<Backend>>,
        priority: Priority,
    ) -> (Option<String>, Option<String>) {
        {
            let state = self.state();
            if let Some(body) = state.held.get(message).or_else(|| state.bodies.get(message)) {
                let snippet = (!body.snippet.is_empty()).then(|| body.snippet.clone());
                return (snippet, body.text.clone());
            }
        }
        let generation = self.state().generation;
        let load = self.task(message, priority, backend);
        match self.finish(message, load).await {
            Ok(content) => {
                if priority != Priority::Background {
                    let mut state = self.state();
                    if state.generation == generation {
                        remember(&mut state, message, content.clone(), true);
                    }
                }
                let snippet = (!content.snippet.is_empty()).then(|| content.snippet.clone());
                (snippet, content.text.clone())
            }
            Err(_) => (self.snippet(message).filter(|s| !s.is_empty()), None),
        }
    }

    /// Loads the latest message of each conversation listed in the background, for previews.
    pub fn prefetch(self: &Arc<Self>, messages: Vec<(MessageRef, Option<Arc<Backend>>)>) {
        for (message, backend) in messages {
            if !self.state().snippets.contains_key(&message) {
                let _ = self.task(&message, Priority::Background, backend);
            }
        }
    }

    /// Awaits `load`; a prefetch an interactive load replaced hands over to that load.
    async fn finish(&self, message: &MessageRef, mut load: Load) -> Result<Arc<MessageContent>, String> {
        loop {
            match load.await {
                Ok(content) => return Ok(content),
                Err(LoadError::Failed(message)) => return Err(message),
                Err(LoadError::Replaced) => {
                    let state = self.state();
                    if let Some(next) = state.tasks.get(message) {
                        load = next.load.clone();
                    } else if let Some(body) = state.bodies.get(message) {
                        return Ok(body.clone());
                    } else {
                        return Err("The load was cancelled.".into());
                    }
                }
            }
        }
    }

    /// One shared load per message, assembled and cached off the caller; its preview is
    /// published when it lands. An interactive request replaces a running prefetch.
    fn task(self: &Arc<Self>, message: &MessageRef, priority: Priority, backend: Option<Arc<Backend>>) -> Load {
        let mut state = self.state();
        if let Some(running) = state.tasks.get(message)
            && (running.priority == Priority::Interactive || priority == Priority::Background)
        {
            return running.load.clone();
        }
        if let Some(replaced) = state.tasks.remove(message) {
            replaced.abort.abort();
        }
        state.next_task += 1;
        let id = state.next_task;
        let (contents, target) = (self.clone(), message.clone());
        let handle = tokio::spawn(async move {
            let result = Self::fetch(&contents.cache, &contents.peers, &target, backend, priority).await.map(Arc::new);
            let mut state = contents.state();
            if state.tasks.get(&target).is_none_or(|task| task.id != id) {
                // Replaced or forgotten meanwhile.
                return result;
            }
            state.tasks.remove(&target);
            if let Ok(content) = &result {
                let changed = state.snippets.get(&target) != Some(&content.snippet);
                if changed {
                    state.snippets.insert(target.clone(), content.snippet.clone());
                }
                if priority == Priority::Background {
                    remember(&mut state, &target, content.clone(), true);
                }
                drop(state);
                if changed {
                    (contents.on_previews)();
                }
            }
            result
        });
        let abort = handle.abort_handle();
        let load: Load = async move {
            match handle.await {
                Ok(result) => result.map_err(LoadError::Failed),
                Err(_) => Err(LoadError::Replaced),
            }
        }
        .boxed()
        .shared();
        state.tasks.insert(message.clone(), Task { load: load.clone(), priority, id, abort });
        load
    }

    async fn fetch(
        cache: &MailCache,
        peers: &PeerMail,
        message: &MessageRef,
        backend: Option<Arc<Backend>>,
        priority: Priority,
    ) -> Result<MessageContent, String> {
        if let Some(mut cached) = cache.load_content(message).await {
            // Previews follow the current `snippet`, not the one the cache was written with.
            cached.snippet = text::snippet(cached.text.as_deref().unwrap_or(""));
            return Ok(cached);
        }
        let Some(backend) = backend else { return Err("The account is no longer signed in.".into()) };
        let gmail = matches!(*backend, Backend::Gmail(_));
        let (direct, asked) = peers.fetch_direct(message, gmail, priority).await;
        if let Some(mut taken) = direct {
            taken.snippet = text::snippet(taken.text.as_deref().unwrap_or(""));
            return Ok(taken);
        }
        let directory = cache.message_directory(message);
        let url_base = MailCache::part_url_base(message);
        if let Some(content) = backend.imap_content(&message.mailbox, &message.id, directory.clone(), url_base.clone(), priority).await {
            cache.save_content(&content, message);
            return Ok(content);
        }
        if let Some(mut taken) = peers.fetch_fallback(message, gmail, priority, &asked).await {
            taken.snippet = text::snippet(taken.text.as_deref().unwrap_or(""));
            return Ok(taken);
        }
        let content = backend.content(&message.id, directory, url_base, priority).await.map_err(|error| error.message)?;
        cache.save_content(&content, message);
        Ok(content)
    }

    /// Serves `content` (and its preview) for `message`, which only this engine has, until
    /// `release`.
    pub fn hold(&self, message: MessageRef, content: MessageContent) {
        let mut state = self.state();
        state.snippets.insert(message.clone(), content.snippet.clone());
        state.held.insert(message, Arc::new(content));
    }

    /// Forgets what `hold` kept for `message`; `copy`, the provider's copy of it, takes its preview
    /// when it has none yet, so the list's line doesn't blank while that loads.
    pub fn release(&self, message: &MessageRef, copy: Option<&MessageRef>) {
        let mut state = self.state();
        let Some(content) = state.held.remove(message) else { return };
        state.snippets.remove(message);
        if let Some(copy) = copy {
            state.snippets.entry(copy.clone()).or_insert_with(|| content.snippet.clone());
        }
    }

    /// Drops everything of `removed` accounts: bodies, previews and loads in flight.
    pub fn forget(&self, removed: &HashSet<String>) {
        let mut state = self.state();
        state.generation += 1;
        state.tasks.retain(|message, task| {
            let keep = !removed.contains(&message.account);
            if !keep {
                task.abort.abort();
            }
            keep
        });
        state.bodies.retain(|message, _| !removed.contains(&message.account));
        state.order.retain(|message| !removed.contains(&message.account));
        state.snippets.retain(|message, _| !removed.contains(&message.account));
        state.held.retain(|message, _| !removed.contains(&message.account));
    }
}

/// A body a reader used goes in as the newest; a prefetched one only into free room, as the
/// coldest.
fn remember(state: &mut State, message: &MessageRef, content: Arc<MessageContent>, prefetched: bool) {
    if prefetched {
        if state.bodies.contains_key(message) || state.order.len() >= CAPACITY {
            return;
        }
        state.order.push_front(message.clone());
    } else {
        if state.bodies.contains_key(message) {
            state.order.retain(|known| known != message);
        }
        state.order.push_back(message.clone());
    }
    state.bodies.insert(message.clone(), content);
    while state.order.len() > CAPACITY {
        if let Some(coldest) = state.order.pop_front() {
            state.bodies.remove(&coldest);
        }
    }
}
