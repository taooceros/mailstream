//! Reactive Google Chat UI state (`global::<ChatState>()`), thread folding/layout helpers,
//! optimistic sends, emoji reactions, pending composer attachments, and formatting markup helpers.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use nsh_core::prelude::*;

use mailstream_nsh_core::engine::{self, Avatar, ChatAttachment, ChatBlock, ChatMessage, ChatUser, Person};
use mailstream_nsh_core::store;

/// Which message stream a composer or message belongs to (MS-329).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Surface {
    Log,
    Thread,
}

/// Download status of a Chat-uploaded attachment fetched via `chat.attachment`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileDownloadState {
    Loading,
    Ready(PathBuf),
    Failed(String),
}

/// A local file selected or dropped into the chat composer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingAttachment {
    pub id: u64,
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub mime: String,
}

/// Status of an optimistically rendered outgoing message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingStatus {
    Sending,
    Failed(String),
}

/// An outgoing message shown immediately before the engine confirms delivery.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingChatMsg {
    pub id: String,
    pub account: String,
    pub space: String,
    pub thread: Option<String>,
    pub text: String,
    pub created_iso: String,
    pub time: String,
    pub body: Vec<ChatBlock>,
    pub local_attachments: Vec<PendingAttachment>,
    pub status: PendingStatus,
}

/// One emoji reaction chip on a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReactionChip {
    pub emoji: String,
    pub count: u32,
    pub reacted_by_me: bool,
}

/// Common quick-reaction emoji palette matching Google Chat's quick bar.
pub const QUICK_REACTIONS: &[&str] = &["👍", "❤️", "😂", "🎉", "👀", "🚀"];

/// Target for the right-click / long-press message action sheet (MS-436).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageSheetTarget {
    pub surface: Surface,
    pub message_id: String,
    pub sender_name: String,
    pub time: String,
    pub plain_text: String,
    pub thread_id: Option<String>,
    pub reply_count: usize,
    pub is_failed: bool,
}

/// Someone selected or suggested in the New Chat form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewChatPerson {
    pub name: Option<String>,
    pub email: String,
    pub avatar_url: Option<String>,
}

impl NewChatPerson {
    pub fn label(&self) -> &str {
        self.name
            .as_deref()
            .filter(|n| !n.is_empty())
            .unwrap_or(&self.email)
    }

    pub fn from_chat_user(user: &ChatUser) -> Option<Self> {
        let email = user.email.clone()?;
        if email.is_empty() {
            return None;
        }
        Some(Self {
            name: (!user.name.is_empty()).then(|| user.name.clone()),
            email,
            avatar_url: user.avatar_url.clone(),
        })
    }

    pub fn from_person(person: Person) -> Self {
        Self {
            name: person.name.filter(|n| !n.is_empty()),
            email: person.email,
            avatar_url: None,
        }
    }
}

/// Chat-private fine-grained reactive store scoped per NSH surface via `global::<ChatState>()`.
#[derive(Clone)]
pub struct ChatState {
    // Space list search, keyboard focus & paging
    pub space_query: Signal<String>,
    pub search_input_ref: Signal<Option<ElementRef>>,
    pub focused_space: Signal<Option<(String, String)>>,
    pub loading_more_spaces: Signal<bool>,
    pub connecting_account: Signal<Option<String>>,
    pub connect_error: Signal<Option<String>>,

    // Open space timeline & Thread Island (MS-329)
    pub open_thread_id: Signal<Option<String>>,
    pub first_unread_id: Signal<Option<String>>,
    pub loading_earlier: Signal<bool>,
    pub pending_seq: Signal<u64>,
    pub pending_messages: Signal<Vec<PendingChatMsg>>,

    // Composers (main log + thread island)
    pub thread_draft: Signal<String>,
    pub main_attachments: Signal<Vec<PendingAttachment>>,
    pub thread_attachments: Signal<Vec<PendingAttachment>>,
    pub attachment_seq: Signal<u64>,

    // Reactions & overlays
    pub reactions: Signal<HashMap<String, Vec<ReactionChip>>>,
    pub reaction_picker_for: Signal<Option<(Surface, String)>>,
    pub message_sheet: Signal<Option<MessageSheetTarget>>,
    pub lightbox_image: Signal<Option<(String, PathBuf)>>,

    // Downloaded Chat attachment files cache: (account, resource) -> state
    pub files: Signal<HashMap<(String, String), FileDownloadState>>,
    pub open_when_ready: Signal<HashSet<(String, String)>>,

    // New Chat form state
    pub new_chat_account: Signal<Option<String>>,
    pub new_chat_selected: Signal<Vec<NewChatPerson>>,
    pub new_chat_contacts: Signal<Vec<NewChatPerson>>,
    pub new_chat_starting: Signal<bool>,
    pub new_chat_error: Signal<Option<String>>,
    pub new_chat_gen: Signal<u64>,
}

impl Default for ChatState {
    fn default() -> Self {
        Self {
            space_query: signal(String::new()),
            search_input_ref: signal(None),
            focused_space: signal(None),
            loading_more_spaces: signal(false),
            connecting_account: signal(None),
            connect_error: signal(None),

            open_thread_id: signal(None),
            first_unread_id: signal(None),
            loading_earlier: signal(false),
            pending_seq: signal(0),
            pending_messages: signal(Vec::new()),

            thread_draft: signal(String::new()),
            main_attachments: signal(Vec::new()),
            thread_attachments: signal(Vec::new()),
            attachment_seq: signal(0),

            reactions: signal(default_reactions()),
            reaction_picker_for: signal(None),
            message_sheet: signal(None),
            lightbox_image: signal(None),

            files: signal(HashMap::new()),
            open_when_ready: signal(HashSet::new()),

            new_chat_account: signal(None),
            new_chat_selected: signal(Vec::new()),
            new_chat_contacts: signal(Vec::new()),
            new_chat_starting: signal(false),
            new_chat_error: signal(None),
            new_chat_gen: signal(0),
        }
    }
}

fn default_reactions() -> HashMap<String, Vec<ReactionChip>> {
    let mut map = HashMap::new();
    // Pre-seed subtle realistic reactions for synthetic seed messages when present.
    map.insert(
        "spaces/design-team/messages/m1".to_owned(),
        vec![
            ReactionChip {
                emoji: "🎉".to_owned(),
                count: 2,
                reacted_by_me: true,
            },
            ReactionChip {
                emoji: "👀".to_owned(),
                count: 1,
                reacted_by_me: false,
            },
        ],
    );
    map.insert(
        "spaces/dm-jordan/messages/m3".to_owned(),
        vec![ReactionChip {
            emoji: "👍".to_owned(),
            count: 1,
            reacted_by_me: false,
        }],
    );
    map
}

pub fn chat_state() -> ChatState {
    global::<ChatState>().get_untracked()
}

/// Opens a space and resets per-space transient state (open thread, overlays, new-line marker).
pub fn open_space(account: String, space: String) {
    let cs = chat_state();
    batch(|| {
        cs.open_thread_id.set(None);
        cs.first_unread_id.set(None);
        cs.loading_earlier.set(false);
        cs.reaction_picker_for.set(None);
        cs.message_sheet.set(None);
        cs.thread_draft.set(String::new());
    });
    store::open_chat_space(account, space);
}

/// Closes the active space and any open thread/overlay.
pub fn close_space() {
    let cs = chat_state();
    batch(|| {
        cs.open_thread_id.set(None);
        cs.first_unread_id.set(None);
        cs.reaction_picker_for.set(None);
        cs.message_sheet.set(None);
        store::store().new_chat_open.set(false);
    });
    store::close_chat_space();
}

/// Opens a specific thread inside the right-side Thread Island (MS-329).
pub fn open_thread(thread_id: String) {
    let cs = chat_state();
    let changed = cs.open_thread_id.get_untracked().as_deref() != Some(thread_id.as_str());
    batch(|| {
        cs.open_thread_id.set(Some(thread_id));
        cs.reaction_picker_for.set(None);
        cs.message_sheet.set(None);
        if changed {
            cs.thread_draft.set(String::new());
            cs.thread_attachments.set(Vec::new());
        }
    });
}

pub fn close_thread() {
    let cs = chat_state();
    batch(|| {
        cs.open_thread_id.set(None);
        cs.reaction_picker_for.set(None);
        cs.message_sheet.set(None);
    });
}

/// Toggles an emoji reaction on `message_id`.
pub fn toggle_reaction(message_id: &str, emoji: &str) {
    let cs = chat_state();
    let msg_key = message_id.to_owned();
    let emoji_owned = emoji.to_owned();
    cs.reactions.update(|map| {
        let entry = map.entry(msg_key).or_default();
        if let Some(pos) = entry.iter().position(|r| r.emoji == emoji_owned) {
            if entry[pos].reacted_by_me {
                entry[pos].reacted_by_me = false;
                entry[pos].count = entry[pos].count.saturating_sub(1);
                if entry[pos].count == 0 {
                    entry.remove(pos);
                }
            } else {
                entry[pos].reacted_by_me = true;
                entry[pos].count += 1;
            }
        } else {
            entry.push(ReactionChip {
                emoji: emoji_owned,
                count: 1,
                reacted_by_me: true,
            });
        }
    });
    cs.reaction_picker_for.set(None);
}

/// Loads older spaces when the space list scrolls near its end.
pub fn load_more_spaces() {
    let cs = chat_state();
    if cs.loading_more_spaces.get_untracked() {
        return;
    }
    let has_more = store::store()
        .chat_spaces
        .with_untracked(|sp| sp.as_ref().is_some_and(|s| s.more));
    if !has_more {
        return;
    }
    cs.loading_more_spaces.set(true);
    store::load_more_chat_spaces(move |_| {
        chat_state().loading_more_spaces.set(false);
    });
}

/// Loads earlier messages when the timeline scrolls near its top or user presses the button.
pub fn load_earlier_messages() {
    let cs = chat_state();
    if cs.loading_earlier.get_untracked() {
        return;
    }
    let Some((account, space)) = store::store().active_chat.get_untracked() else {
        return;
    };
    let has_more = store::store()
        .chat_thread
        .with_untracked(|th| th.as_ref().is_some_and(|t| t.more && !t.loading_earlier));
    if !has_more {
        return;
    }
    cs.loading_earlier.set(true);
    store::load_earlier_chat_messages(account, space, move || {
        chat_state().loading_earlier.set(false);
    });
}

/// Adds local files to `surface`'s composer attachment tray.
pub fn add_composer_files(surface: Surface, paths: Vec<PathBuf>) {
    let cs = chat_state();
    let target = match surface {
        Surface::Log => cs.main_attachments,
        Surface::Thread => cs.thread_attachments,
    };
    for path in paths {
        if !path.is_file() {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_owned();
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let mime = guess_mime(&name).to_owned();
        let next_id = cs.attachment_seq.get_untracked().wrapping_add(1);
        cs.attachment_seq.set(next_id);
        target.update(|list| {
            if !list.iter().any(|existing| existing.path == path) {
                list.push(PendingAttachment {
                    id: next_id,
                    path,
                    name,
                    size,
                    mime,
                });
            }
        });
    }
}

pub fn remove_composer_attachment(surface: Surface, id: u64) {
    let cs = chat_state();
    let target = match surface {
        Surface::Log => cs.main_attachments,
        Surface::Thread => cs.thread_attachments,
    };
    target.update(|list| list.retain(|a| a.id != id));
}

pub fn guess_mime(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "pdf" => "application/pdf",
        "txt" | "md" => "text/plain",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

/// Sends the draft (and any attached files) from `surface` optimistically, updating on delivery.
pub fn send_message(surface: Surface) {
    let s = store::store();
    let cs = chat_state();
    let Some((account, space)) = s.active_chat.get_untracked() else {
        return;
    };
    let thread_id = match surface {
        Surface::Log => None,
        Surface::Thread => match cs.open_thread_id.get_untracked() {
            Some(id) => Some(id),
            None => return,
        },
    };
    let draft_sig = match surface {
        Surface::Log => s.chat_draft,
        Surface::Thread => cs.thread_draft,
    };
    let att_sig = match surface {
        Surface::Log => cs.main_attachments,
        Surface::Thread => cs.thread_attachments,
    };
    let raw_text = draft_sig.get_untracked().trim().to_owned();
    let attachments = att_sig.get_untracked();
    if raw_text.is_empty() && attachments.is_empty() {
        return;
    }

    // Compose outgoing text: Google Chat's engine API currently sends text messages; if local
    // files were attached, include a clear attachment line so recipients see what was referenced
    // while keeping local attachment cards visible in the optimistic message.
    let send_text = if attachments.is_empty() {
        raw_text.clone()
    } else {
        let names = attachments
            .iter()
            .map(|a| format!("📎 {}", a.name))
            .collect::<Vec<_>>()
            .join(", ");
        if raw_text.is_empty() {
            names
        } else {
            format!("{raw_text}\n{names}")
        }
    };

    batch(|| {
        draft_sig.set(String::new());
        att_sig.set(Vec::new());
    });

    deliver_pending(account, space, thread_id, send_text, attachments);
}

fn deliver_pending(
    account: String,
    space: String,
    thread_id: Option<String>,
    text: String,
    local_attachments: Vec<PendingAttachment>,
) {
    let s = store::store();
    let cs = chat_state();
    let seq = cs.pending_seq.get_untracked().wrapping_add(1);
    cs.pending_seq.set(seq);
    let pending_id = format!("pending-{seq}");
    let now = Utc::now();
    let iso = now.to_rfc3339();
    let time = mailstream::message_time(Some(iso.clone()));

    let names: HashMap<String, String> = s.chat_thread.with_untracked(|th| {
        let mut map = HashMap::new();
        if let Some(th) = th {
            for m in &th.members {
                map.insert(m.id.clone(), m.name.clone());
            }
            for msg in &th.messages {
                map.entry(msg.sender.id.clone())
                    .or_insert_with(|| msg.sender.name.clone());
            }
        }
        map
    });
    let body = mailstream::chat_draft_body(text.clone(), names);

    cs.pending_messages.update(|list| {
        list.push(PendingChatMsg {
            id: pending_id.clone(),
            account: account.clone(),
            space: space.clone(),
            thread: thread_id.clone(),
            text: text.clone(),
            created_iso: iso,
            time,
            body,
            local_attachments,
            status: PendingStatus::Sending,
        });
    });

    store::spawn_app(async move {
        match engine::engine()
            .chat_send(account.clone(), space.clone(), text, thread_id, true)
            .await
        {
            Ok(()) => {
                chat_state()
                    .pending_messages
                    .update(|list| list.retain(|m| m.id != pending_id));
                store::load_chat_messages(account, space);
            }
            Err(err) => {
                let reason = err.to_string();
                chat_state().pending_messages.update(|list| {
                    if let Some(m) = list.iter_mut().find(|m| m.id == pending_id) {
                        m.status = PendingStatus::Failed(reason);
                    }
                });
            }
        }
    });
}

pub fn retry_pending(id: &str) {
    let cs = chat_state();
    let mut removed = None;
    cs.pending_messages.update(|list| {
        if let Some(pos) = list.iter().position(|m| m.id == id) {
            removed = Some(list.remove(pos));
        }
    });
    if let Some(msg) = removed {
        deliver_pending(
            msg.account,
            msg.space,
            msg.thread,
            msg.text,
            msg.local_attachments,
        );
    }
}

pub fn discard_pending(id: &str) {
    let cs = chat_state();
    cs.pending_messages
        .update(|list| list.retain(|m| m.id != id));
}

// MARK: - Unified timeline entries & thread folding (aligned with GPUI/src/chat.rs)

/// Unified message entry rendered by both the main space log and the Thread Island.
#[derive(Clone, Debug)]
pub struct TimelineMsg {
    pub id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub sender_email: String,
    pub avatar: Avatar,
    pub avatar_url: Option<String>,
    pub created: Option<String>,
    pub time: String,
    pub edited: bool,
    pub thread: Option<String>,
    pub thread_reply: bool,
    pub mine: bool,
    pub card: bool,
    pub body: Vec<ChatBlock>,
    pub plain_text: String,
    pub attachments: Vec<ChatAttachment>,
    pub local_attachments: Vec<PendingAttachment>,
    pub status: Option<PendingStatus>,
}

impl TimelineMsg {
    pub fn from_wire(msg: &ChatMessage) -> Self {
        let sender_email = msg
            .sender
            .email
            .clone()
            .filter(|e| !e.is_empty())
            .unwrap_or_else(|| {
                if msg.sender.avatar_key.contains('@') {
                    msg.sender.avatar_key.clone()
                } else {
                    String::new()
                }
            });
        let time = if !msg.time.is_empty() {
            msg.time.clone()
        } else {
            mailstream::message_time(msg.created.clone())
        };
        let plain_text = if !msg.text.is_empty() {
            msg.text.clone()
        } else {
            blocks_plain_text(&msg.body)
        };
        Self {
            id: msg.id.clone(),
            sender_id: msg.sender.id.clone(),
            sender_name: if msg.mine {
                "You".to_owned()
            } else {
                msg.sender.name.clone()
            },
            sender_email,
            avatar: msg.sender.avatar.clone(),
            avatar_url: msg.sender.avatar_url.clone(),
            created: msg.created.clone(),
            time,
            edited: msg.edited.is_some(),
            thread: msg.thread.clone(),
            thread_reply: msg.thread_reply,
            mine: msg.mine,
            card: msg.card,
            body: msg.body.clone(),
            plain_text,
            attachments: msg.attachments.clone(),
            local_attachments: Vec::new(),
            status: None,
        }
    }

    pub fn from_pending(pending: &PendingChatMsg, me_avatar: Avatar, me_id: String) -> Self {
        Self {
            id: pending.id.clone(),
            sender_id: me_id,
            sender_name: "You".to_owned(),
            sender_email: pending.account.clone(),
            avatar: me_avatar,
            avatar_url: None,
            created: Some(pending.created_iso.clone()),
            time: pending.time.clone(),
            edited: false,
            thread: pending.thread.clone(),
            thread_reply: pending.thread.is_some(),
            mine: true,
            card: false,
            body: pending.body.clone(),
            plain_text: pending.text.clone(),
            attachments: Vec::new(),
            local_attachments: pending.local_attachments.clone(),
            status: Some(pending.status.clone()),
        }
    }
}

/// Summary of folded replies under a thread starter message (MS-329).
#[derive(Clone, Debug)]
pub struct ThreadReplies {
    pub indices: Vec<usize>,
    pub last: String,
    /// Up to 4 unique replier faces (latest first): `(email, avatar_url, avatar)`.
    pub faces: Vec<(String, Option<String>, Avatar)>,
}

/// Fully laid-out main timeline and thread map for a space.
pub struct SpaceLayout {
    pub all: Vec<TimelineMsg>,
    pub shown: Vec<usize>,
    pub runs: Vec<engine::ChatRun>,
    pub threads: HashMap<String, ThreadReplies>,
    pub first_unread: Option<String>,
}

pub fn layout_space(
    messages: &[ChatMessage],
    pending: &[PendingChatMsg],
    account: &str,
    space: &str,
    last_read: Option<&str>,
) -> SpaceLayout {
    let mut all: Vec<TimelineMsg> = messages.iter().map(TimelineMsg::from_wire).collect();

    let (me_avatar, me_id) = all
        .iter()
        .rev()
        .find(|m| m.mine)
        .map(|m| (m.avatar.clone(), m.sender_id.clone()))
        .unwrap_or_else(|| (mailstream::avatar(String::new(), account.to_owned()), "me".to_owned()));

    for p in pending {
        if p.account == account && p.space == space {
            all.push(TimelineMsg::from_pending(p, me_avatar.clone(), me_id.clone()));
        }
    }

    let starters: HashSet<&str> = all
        .iter()
        .filter(|m| !m.thread_reply)
        .filter_map(|m| m.thread.as_deref())
        .collect();

    let mut shown = Vec::with_capacity(all.len());
    let mut reply_map: HashMap<String, Vec<usize>> = HashMap::new();

    for (ix, msg) in all.iter().enumerate() {
        if msg.thread_reply
            && let Some(thread) = &msg.thread
        {
            reply_map.entry(thread.clone()).or_default().push(ix);
        }
        let is_folded = msg.thread_reply
            && msg
                .thread
                .as_deref()
                .is_some_and(|thread| starters.contains(thread));
        if !is_folded {
            shown.push(ix);
        }
    }

    let threads: HashMap<String, ThreadReplies> = reply_map
        .into_iter()
        .map(|(thread, indices)| {
            let last = indices
                .iter()
                .rev()
                .filter_map(|&ix| all.get(ix))
                .next()
                .map(|m| {
                    if let Some(created) = &m.created {
                        let d = mailstream::list_date(Some(created.clone()));
                        if !d.is_empty() {
                            return d;
                        }
                    }
                    m.time.clone()
                })
                .unwrap_or_default();
            let mut seen = HashSet::new();
            let faces = indices
                .iter()
                .rev()
                .filter_map(|&ix| all.get(ix))
                .filter(|m| seen.insert(m.sender_id.clone()))
                .take(4)
                .map(|m| {
                    let email = if m.sender_email.is_empty() && m.mine {
                        account.to_owned()
                    } else {
                        m.sender_email.clone()
                    };
                    (email, m.avatar_url.clone(), m.avatar.clone())
                })
                .collect();
            (thread, ThreadReplies { indices, last, faces })
        })
        .collect();

    // Locate first unread message in `shown` (excluding own messages).
    let last_read_dt = last_read.and_then(|raw| DateTime::parse_from_rfc3339(raw).ok());
    let first_unread = last_read_dt.and_then(|read_at| {
        shown
            .iter()
            .filter_map(|&ix| all.get(ix))
            .find(|m| {
                !m.mine
                    && m.created
                        .as_deref()
                        .and_then(|c| DateTime::parse_from_rfc3339(c).ok())
                        .is_some_and(|dt| dt > read_at)
            })
            .map(|m| m.id.clone())
    });

    let runs = compute_runs(
        shown.iter().filter_map(|&ix| all.get(ix)),
        first_unread.as_deref(),
    );

    SpaceLayout {
        all,
        shown,
        runs,
        threads,
        first_unread,
    }
}

/// Computes day dividers and 1-hour same-sender grouping via the engine's `mailstream::chat_runs`.
pub fn compute_runs<'a>(
    entries: impl Iterator<Item = &'a TimelineMsg>,
    opens_id: Option<&str>,
) -> Vec<engine::ChatRun> {
    mailstream::chat_runs(
        entries
            .map(|msg| engine::ChatRunEntry {
                sender: msg.sender_id.clone(),
                date: msg.created.clone(),
                opens_run: opens_id == Some(msg.id.as_str()),
            })
            .collect(),
    )
}

/// Extracts plain text from parsed `ChatBlock`s for clipboard copy & action sheet preview.
pub fn blocks_plain_text(blocks: &[ChatBlock]) -> String {
    let mut lines = Vec::new();
    for block in blocks {
        match block.kind {
            engine::ChatBlockKind::Rule => {}
            engine::ChatBlockKind::Table => {
                for row in &block.rows {
                    let line = row
                        .iter()
                        .map(|cell| {
                            cell.iter()
                                .map(|s| s.text.as_str())
                                .collect::<String>()
                        })
                        .collect::<Vec<_>>()
                        .join("\t");
                    if !line.trim().is_empty() {
                        lines.push(line);
                    }
                }
            }
            _ => {
                let line: String = block.spans.iter().map(|s| s.text.as_str()).collect();
                if !line.is_empty() {
                    lines.push(line);
                }
            }
        }
    }
    lines.join("\n")
}

// MARK: - Formatting shortcuts helper (`⌘B` `*`, `⌘I` `_`, `⌘E` `` ` ``, `⌘⇧X` `~`)

fn utf16_to_byte(text: &str, u16_offset: u32) -> usize {
    let mut units = 0u32;
    for (byte_idx, ch) in text.char_indices() {
        if units >= u16_offset {
            return byte_idx;
        }
        units += ch.len_utf16() as u32;
    }
    text.len()
}

fn byte_to_utf16(text: &str, byte_offset: usize) -> u32 {
    text[..byte_offset.min(text.len())]
        .chars()
        .map(|c| c.len_utf16() as u32)
        .sum()
}

/// Wraps or toggles Google Chat formatting `marker` (`*`, `_`, `~`, `` ` ``) around the UTF-16
/// selection `(start, end)`, matching `GPUI/src/input.rs::wrap_selection`.
///
/// - Selected text already wrapped with `marker` on both sides → unwraps it.
/// - Selected text not wrapped → wraps it and keeps the inner text selected.
/// - Empty selection between paired `marker`s → removes both markers.
/// - Empty selection elsewhere → inserts `marker` twice with caret between them.
pub fn wrap_chat_markup(
    text: &str,
    sel_start_u16: u32,
    sel_end_u16: u32,
    marker: &str,
) -> (String, (u32, u32)) {
    let (a, b) = if sel_start_u16 <= sel_end_u16 {
        (sel_start_u16, sel_end_u16)
    } else {
        (sel_end_u16, sel_start_u16)
    };
    let start = utf16_to_byte(text, a);
    let end = utf16_to_byte(text, b);
    let mlen = marker.len();

    let before = &text[..start];
    let selected = &text[start..end];
    let after = &text[end..];

    // Toggle off if the selection is already flanked by `marker` on both sides.
    if before.ends_with(marker) && after.starts_with(marker) {
        let mut out = String::with_capacity(text.len().saturating_sub(mlen * 2));
        out.push_str(&before[..before.len() - mlen]);
        let new_start = out.len();
        out.push_str(selected);
        let new_end = out.len();
        out.push_str(&after[mlen..]);
        let s = byte_to_utf16(&out, new_start);
        let e = byte_to_utf16(&out, new_end);
        return (out, (s, e));
    }

    // Toggle off if the selection itself includes leading & trailing `marker`.
    if selected.len() >= mlen * 2 && selected.starts_with(marker) && selected.ends_with(marker) {
        let inner = &selected[mlen..selected.len() - mlen];
        let mut out = String::with_capacity(text.len().saturating_sub(mlen * 2));
        out.push_str(before);
        let new_start = out.len();
        out.push_str(inner);
        let new_end = out.len();
        out.push_str(after);
        let s = byte_to_utf16(&out, new_start);
        let e = byte_to_utf16(&out, new_end);
        return (out, (s, e));
    }

    // Wrap selection (or insert empty pair with caret inside).
    let mut out = String::with_capacity(text.len() + mlen * 2);
    out.push_str(before);
    out.push_str(marker);
    let new_start = out.len();
    out.push_str(selected);
    let new_end = out.len();
    out.push_str(marker);
    out.push_str(after);
    let s = byte_to_utf16(&out, new_start);
    let e = byte_to_utf16(&out, new_end);
    (out, (s, e))
}

/// Converts a `file://` URL from `FileDropEvent::uris` into a local [`PathBuf`].
pub fn file_url_to_path(uri: &str) -> Option<PathBuf> {
    let raw = uri.strip_prefix("file://")?;
    let stripped = raw.strip_prefix("localhost").unwrap_or(raw);
    let decoded = percent_decode(stripped);
    Some(PathBuf::from(decoded))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_chat_markup_wraps_toggles_and_handles_cjk() {
        let (s, sel) = wrap_chat_markup("hello 你好", 0, 5, "*");
        assert_eq!(s, "*hello* 你好");
        assert_eq!(sel, (1, 6));

        let (s, sel) = wrap_chat_markup(&s, sel.0, sel.1, "_");
        assert_eq!(s, "*_hello_* 你好");
        assert_eq!(sel, (2, 7));

        let (s, sel) = wrap_chat_markup(&s, sel.0, sel.1, "_");
        assert_eq!(s, "*hello* 你好");
        assert_eq!(sel, (1, 6));

        let (s, sel) = wrap_chat_markup(&s, 8, 10, "~");
        assert_eq!(s, "*hello* ~你好~");
        assert_eq!(sel, (9, 11));

        let (s, sel) = wrap_chat_markup("", 0, 0, "`");
        assert_eq!(s, "``");
        assert_eq!(sel, (1, 1));
        let (s, sel) = wrap_chat_markup(&s, sel.0, sel.1, "`");
        assert_eq!(s, "");
        assert_eq!(sel, (0, 0));
    }

    #[test]
    fn file_url_decodes_spaces_and_unicode() {
        let p = file_url_to_path("file:///tmp/My%20Spec%20%E6%96%87%E6%A1%A3.pdf").unwrap();
        assert_eq!(p, PathBuf::from("/tmp/My Spec 文档.pdf"));
    }
}
