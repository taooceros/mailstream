//! Multi-draft Compose Column state, contact completion, recipient chip handling, reply/forward
//! preparation, and sending lifecycle — modeled on `GPUI/src/compose.rs` and
//! `GPUI/src/compose/column.rs`.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use nsh_core::prelude::*;

use mailstream_nsh_core::design::{icons};
use mailstream_nsh_core::engine::{self, Account, Address, Draft, Person, ReplyOverrides, Thread};
use mailstream_nsh_core::store;

use super::attachments::{self, Attachments};
use super::format;

pub const DEFAULT_COLUMN_WIDTH: f32 = 476.0;
pub const MIN_COLUMN_WIDTH: f32 = 360.0;
pub const MAX_COLUMN_WIDTH: f32 = 640.0;
pub const FLOAT_WIDTH: f32 = 540.0;
pub const FLOAT_HEIGHT: f32 = 580.0;
pub const MIN_FLOAT: f32 = 340.0;
pub const MAX_FLOAT: f32 = 820.0;
pub const FLOAT_MARGIN: f32 = 20.0;
pub const FLOAT_EDGE_INSET: f32 = 10.0;

const COMPLETION_DELAY: Duration = Duration::from_millis(90);
const MAX_SUGGESTIONS: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftKind {
    New,
    Reply,
    ReplyAll,
    Forward,
}

impl DraftKind {
    pub fn title(self) -> &'static str {
        match self {
            Self::New => "New Message",
            Self::Reply => "Reply",
            Self::ReplyAll => "Reply All",
            Self::Forward => "Forward",
        }
    }

    pub fn glyph(self) -> &'static str {
        match self {
            Self::New => icons::COMPOSE,
            Self::Reply => icons::REPLY,
            Self::ReplyAll => icons::REPLY_ALL,
            Self::Forward => icons::FORWARD,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecipientField {
    To,
    Cc,
    Bcc,
}

impl RecipientField {
    pub fn label(self) -> &'static str {
        match self {
            Self::To => "To",
            Self::Cc => "Cc",
            Self::Bcc => "Bcc",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::To => "to",
            Self::Cc => "cc",
            Self::Bcc => "bcc",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusField {
    None,
    To,
    Cc,
    Bcc,
    Subject,
    Body,
}

/// One parsed recipient pill in To / Cc / Bcc.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecipientChip {
    pub name: Option<String>,
    pub email: String,
    pub raw: String,
}

impl RecipientChip {
    pub fn from_raw(raw: &str) -> Option<Self> {
        let trimmed = raw.trim().trim_matches(|c| c == ',' || c == ';').trim();
        if trimmed.is_empty() {
            return None;
        }
        let addr = mailstream::address_text::read(trimmed);
        let email = if addr.email.is_empty() {
            trimmed.to_owned()
        } else {
            addr.email
        };
        let name = addr.name.filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case(&email));
        Some(Self {
            name,
            email,
            raw: trimmed.to_owned(),
        })
    }

    pub fn from_address(addr: &Address) -> Self {
        let name = addr
            .name
            .clone()
            .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case(&addr.email));
        let raw = format_person_parts(name.as_deref(), &addr.email);
        Self {
            name,
            email: addr.email.clone(),
            raw,
        }
    }

    pub fn from_person(person: &Person) -> Self {
        let name = person
            .name
            .clone()
            .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case(&person.email));
        let raw = format_person_parts(name.as_deref(), &person.email);
        Self {
            name,
            email: person.email.clone(),
            raw,
        }
    }

    pub fn display(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.email)
    }

    pub fn serialized(&self) -> String {
        format_person_parts(self.name.as_deref(), &self.email)
    }
}

pub fn format_person_parts(name: Option<&str>, email: &str) -> String {
    match name.filter(|n| !n.is_empty()) {
        Some(n) if n.contains([',', ';', '"', '<', '>']) => {
            format!("\"{}\" <{email}>", n.replace('"', "'"))
        }
        Some(n) => format!("{n} <{email}>"),
        None => email.to_owned(),
    }
}

/// Reply metadata so `mail.reply` preserves thread headers and original HTML quote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplyMeta {
    pub conversation: String,
    pub message: Option<String>,
    pub all: bool,
}

/// One send-as option shown in the From picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FromOption {
    pub account_index: usize,
    pub account_title: String,
    pub name: Option<String>,
    pub email: String,
}

pub fn from_options(accounts: &[Account]) -> Vec<FromOption> {
    let mut options = Vec::new();
    let mut seen = HashSet::new();
    for (account_index, account) in accounts.iter().enumerate() {
        let account_title = if account.label.is_empty() {
            account.id.clone()
        } else {
            account.label.clone()
        };
        let identities: Vec<Address> = if account.identities.is_empty() {
            vec![Address::new(account.name.clone(), &account.id)]
        } else {
            account.identities.clone()
        };
        for identity in identities {
            let key = identity.normalized_email();
            if seen.insert(key) {
                options.push(FromOption {
                    account_index,
                    account_title: account_title.clone(),
                    name: identity.name.clone().filter(|n| !n.is_empty()),
                    email: identity.email,
                });
            }
        }
    }
    options
}

pub fn selected_from_option<'a>(
    options: &'a [FromOption],
    from: Option<&str>,
) -> Option<&'a FromOption> {
    let from = from?;
    options.iter().find(|o| o.email.eq_ignore_ascii_case(from))
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContactSuggestions {
    pub draft_id: u64,
    pub field: RecipientField,
    pub people: Vec<Person>,
    pub highlighted: usize,
}

/// One draft tab with fine-grained signals so typing never unmounts or resets `Input` focus.
#[derive(Clone)]
pub struct DraftTab {
    pub id: u64,
    pub kind: DraftKind,
    pub title: String,
    pub from: Signal<Option<String>>,
    pub from_locked: bool,
    pub from_chosen: Signal<bool>,
    pub from_resolved: bool,
    pub reply: Option<ReplyMeta>,
    pub forward: Option<(String, Option<String>)>,

    pub initial_to: Vec<String>,
    pub initial_cc: Vec<String>,
    pub initial_subject: String,
    pub initial_body: String,

    pub to_chips: Signal<Vec<RecipientChip>>,
    pub to_input: Signal<String>,
    pub cc_chips: Signal<Vec<RecipientChip>>,
    pub cc_input: Signal<String>,
    pub bcc_chips: Signal<Vec<RecipientChip>>,
    pub bcc_input: Signal<String>,
    pub show_bcc: Signal<bool>,
    pub subject: Signal<String>,
    pub body: Signal<String>,
    pub body_selection: Signal<(u32, u32)>,

    pub attachments: Signal<Attachments>,
    pub invalid_fields: Signal<Vec<RecipientField>>,
    pub sending: Signal<bool>,
    pub error: Signal<Option<String>>,
    pub confirming_discard: Signal<bool>,

    // Native ElementRefs for programmatic focus and selection restoration
    pub to_ref: ElementRef,
    pub cc_ref: ElementRef,
    pub bcc_ref: ElementRef,
    pub subject_ref: ElementRef,
    pub body_ref: ElementRef,
}

impl PartialEq for DraftTab {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl DraftTab {
    pub fn chips_signal(&self, field: RecipientField) -> Signal<Vec<RecipientChip>> {
        match field {
            RecipientField::To => self.to_chips,
            RecipientField::Cc => self.cc_chips,
            RecipientField::Bcc => self.bcc_chips,
        }
    }

    pub fn input_signal(&self, field: RecipientField) -> Signal<String> {
        match field {
            RecipientField::To => self.to_input,
            RecipientField::Cc => self.cc_input,
            RecipientField::Bcc => self.bcc_input,
        }
    }

    pub fn field_ref(&self, field: RecipientField) -> ElementRef {
        match field {
            RecipientField::To => self.to_ref,
            RecipientField::Cc => self.cc_ref,
            RecipientField::Bcc => self.bcc_ref,
        }
    }

    /// Combines chips and any pending typed text for a field into a comma-separated recipient string.
    pub fn combined_recipients(&self, field: RecipientField) -> String {
        let mut parts: Vec<String> = self
            .chips_signal(field)
            .with_untracked(|chips| chips.iter().map(RecipientChip::serialized).collect());
        let typed = self.input_signal(field).get_untracked();
        let trimmed = typed.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_owned());
        }
        parts.join(", ")
    }

    /// Normalized serialized list for comparing against initial reply plan.
    fn normalized_field_list(&self, field: RecipientField) -> Vec<String> {
        let combined = self.combined_recipients(field);
        mailstream::parse_recipients(combined).recipients
    }

    /// Whether closing this draft would discard user edits or attachments.
    pub fn has_draft(&self) -> bool {
        let to_now = self.normalized_field_list(RecipientField::To);
        let cc_now = self.normalized_field_list(RecipientField::Cc);
        let bcc_has = !self.bcc_chips.with_untracked(|c| c.is_empty())
            || !self.bcc_input.with_untracked(|s| s.trim().is_empty());
        let to_typed = !self.to_input.with_untracked(|s| s.trim().is_empty());
        let cc_typed = !self.cc_input.with_untracked(|s| s.trim().is_empty());
        let subject_now = self.subject.get_untracked();
        let body_now = self.body.get_untracked();
        let has_files = !self.attachments.with_untracked(|a| a.is_empty());

        to_now != self.initial_to
            || cc_now != self.initial_cc
            || to_typed
            || cc_typed
            || bcc_has
            || subject_now != self.initial_subject
            || body_now != self.initial_body
            || has_files
    }

    /// Dynamic tab/capsule label: subject, else `"To: ..."`, else the draft's base title.
    pub fn tab_title(&self) -> String {
        let subj = self.subject.get();
        let subj = subj.trim();
        if !subj.is_empty() {
            return subj.to_owned();
        }
        let to_label = self.to_chips.with(|chips| {
            if let Some(first) = chips.first() {
                if chips.len() > 1 {
                    format!("{}, +{}", first.display(), chips.len() - 1)
                } else {
                    first.display().to_owned()
                }
            } else {
                String::new()
            }
        });
        if !to_label.is_empty() {
            return format!("To: {to_label}");
        }
        let typed = self.to_input.get();
        let typed = typed.trim();
        if !typed.is_empty() {
            return format!("To: {typed}");
        }
        self.title.clone()
    }

    /// Focuses To when empty, otherwise the body editor.
    pub fn focus_first(&self) {
        let s = store::store();
        s.quick_reply_focused.set(false);
        s.search_focused.set(false);
        let to_empty = self.to_chips.with_untracked(|c| c.is_empty())
            && self.to_input.with_untracked(|s| s.trim().is_empty());
        if to_empty {
            self.focus_field(FocusField::To);
        } else {
            self.focus_field(FocusField::Body);
        }
    }

    /// Moves focus to the next field in To -> Cc -> (Bcc) -> Subject -> Body order.
    pub fn focus_next_after(&self, current: FocusField) {
        let show_bcc = self.show_bcc.get_untracked();
        let next = match current {
            FocusField::To => FocusField::Cc,
            FocusField::Cc => {
                if show_bcc {
                    FocusField::Bcc
                } else {
                    FocusField::Subject
                }
            }
            FocusField::Bcc => FocusField::Subject,
            FocusField::Subject => FocusField::Body,
            FocusField::Body | FocusField::None => FocusField::To,
        };
        self.focus_field(next);
    }

    /// Moves focus to the previous field in Body -> Subject -> (Bcc) -> Cc -> To order.
    pub fn focus_prev_before(&self, current: FocusField) {
        let show_bcc = self.show_bcc.get_untracked();
        let prev = match current {
            FocusField::To | FocusField::None => FocusField::Body,
            FocusField::Cc => FocusField::To,
            FocusField::Bcc => FocusField::Cc,
            FocusField::Subject => {
                if show_bcc {
                    FocusField::Bcc
                } else {
                    FocusField::Cc
                }
            }
            FocusField::Body => FocusField::Subject,
        };
        self.focus_field(prev);
    }

    fn focus_field(&self, field: FocusField) {
        compose_store().focused_field.set(field);
        match field {
            FocusField::To => self.to_ref.focus(),
            FocusField::Cc => self.cc_ref.focus(),
            FocusField::Bcc => self.bcc_ref.focus(),
            FocusField::Subject => self.subject_ref.focus(),
            FocusField::Body => self.body_ref.focus(),
            FocusField::None => {}
        }
    }
}

/// Moves focus to the next (or previous, when `backwards` is true) field in the active draft.
pub fn step_focus(backwards: bool) {
    let cs = compose_store();
    let Some(tab) = active_tab_untracked() else {
        return;
    };
    if !backwards && accept_highlighted_suggestion() {
        return;
    }
    let current = cs.focused_field.get_untracked();
    if !backwards {
        let recipient = match current {
            FocusField::To => Some(RecipientField::To),
            FocusField::Cc => Some(RecipientField::Cc),
            FocusField::Bcc => Some(RecipientField::Bcc),
            _ => None,
        };
        if let Some(rf) = recipient {
            let _ = commit_recipient_input(&tab, rf);
        }
        tab.focus_next_after(current);
    } else {
        tab.focus_prev_before(current);
    }
}

/// Per-surface compose column store backed by `global::<ComposeStore>()`.
#[derive(Clone)]
pub struct ComposeStore {
    pub tabs: Signal<Vec<DraftTab>>,
    pub active: Signal<usize>,
    pub next_id: Signal<u64>,
    pub stashed: Signal<bool>,
    pub floating: Signal<bool>,
    pub swapped: Signal<bool>,
    pub width: Signal<f32>,
    pub float_origin: Signal<Option<(f32, f32)>>,
    pub float_size: Signal<(f32, f32)>,

    pub picking_from: Signal<bool>,
    pub suggestions: Signal<Option<ContactSuggestions>>,
    pub lookup_gen: Signal<u64>,
    pub contacts_unavailable: Signal<bool>,
    pub dragging_files: Signal<bool>,
    pub focused_field: Signal<FocusField>,
}

impl Default for ComposeStore {
    fn default() -> Self {
        Self {
            tabs: signal(Vec::new()),
            active: signal(0),
            next_id: signal(1),
            stashed: signal(false),
            floating: signal(false),
            swapped: signal(false),
            width: signal(DEFAULT_COLUMN_WIDTH),
            float_origin: signal(None),
            float_size: signal((FLOAT_WIDTH, FLOAT_HEIGHT)),

            picking_from: signal(false),
            suggestions: signal(None),
            lookup_gen: signal(0),
            contacts_unavailable: signal(false),
            dragging_files: signal(false),
            focused_field: signal(FocusField::None),
        }
    }
}

pub fn compose_store() -> ComposeStore {
    global::<ComposeStore>().get_untracked()
}

pub fn is_open() -> bool {
    !compose_store().tabs.with(|t| t.is_empty())
}

pub fn is_open_untracked() -> bool {
    !compose_store().tabs.with_untracked(|t| t.is_empty())
}

pub fn is_docked() -> bool {
    let cs = compose_store();
    !cs.tabs.with(|t| t.is_empty()) && !cs.stashed.get() && !cs.floating.get()
}

pub fn is_floating() -> bool {
    let cs = compose_store();
    !cs.tabs.with(|t| t.is_empty()) && !cs.stashed.get() && cs.floating.get()
}

pub fn is_minimized() -> bool {
    let cs = compose_store();
    !cs.tabs.with(|t| t.is_empty()) && cs.stashed.get()
}

pub fn is_minimized_untracked() -> bool {
    let cs = compose_store();
    !cs.tabs.with_untracked(|t| t.is_empty()) && cs.stashed.get_untracked()
}

pub fn active_tab() -> Option<DraftTab> {
    let cs = compose_store();
    let idx = cs.active.get();
    cs.tabs.with(|tabs| tabs.get(idx).cloned())
}

pub fn active_tab_untracked() -> Option<DraftTab> {
    let cs = compose_store();
    let idx = cs.active.get_untracked();
    cs.tabs.with_untracked(|tabs| tabs.get(idx).cloned())
}

fn alloc_draft_id() -> u64 {
    let cs = compose_store();
    let id = cs.next_id.get_untracked();
    cs.next_id.set(id + 1);
    id
}

fn default_from_email() -> Option<String> {
    let accounts = store::store().accounts.get_untracked();
    let opts = from_options(&accounts);
    opts.first().map(|o| o.email.clone())
}

fn create_tab(
    kind: DraftKind,
    from: Option<String>,
    from_locked: bool,
    from_chosen: bool,
    from_resolved: bool,
    reply: Option<ReplyMeta>,
    forward: Option<(String, Option<String>)>,
    to_addrs: Vec<Address>,
    cc_addrs: Vec<Address>,
    subject: String,
    body: String,
) -> DraftTab {
    let owner = store::store().root_owner;
    owner.run(|| {
        let to_chips: Vec<RecipientChip> = to_addrs.iter().map(RecipientChip::from_address).collect();
        let cc_chips: Vec<RecipientChip> = cc_addrs.iter().map(RecipientChip::from_address).collect();
        let initial_to = mailstream::parse_recipients(
            to_chips
                .iter()
                .map(RecipientChip::serialized)
                .collect::<Vec<_>>()
                .join(", "),
        )
        .recipients;
        let initial_cc = mailstream::parse_recipients(
            cc_chips
                .iter()
                .map(RecipientChip::serialized)
                .collect::<Vec<_>>()
                .join(", "),
        )
        .recipients;

        let tab = DraftTab {
            id: alloc_draft_id(),
            kind,
            title: kind.title().to_owned(),
            from: signal(from),
            from_locked,
            from_chosen: signal(from_chosen),
            from_resolved,
            reply,
            forward,
            initial_to,
            initial_cc,
            initial_subject: subject.clone(),
            initial_body: body.clone(),
            to_chips: signal(to_chips),
            to_input: signal(String::new()),
            cc_chips: signal(cc_chips),
            cc_input: signal(String::new()),
            bcc_chips: signal(Vec::new()),
            bcc_input: signal(String::new()),
            show_bcc: signal(false),
            subject: signal(subject),
            body: signal(body),
            body_selection: signal((0, 0)),
            attachments: signal(Attachments::default()),
            invalid_fields: signal(Vec::new()),
            sending: signal(false),
            error: signal(None),
            confirming_discard: signal(false),
            to_ref: element_ref(),
            cc_ref: element_ref(),
            bcc_ref: element_ref(),
            subject_ref: element_ref(),
            body_ref: element_ref(),
        };

        let cs = compose_store();
        cs.picking_from.set(false);
        cs.suggestions.set(None);
        cs.tabs.update(|tabs| {
            tabs.push(tab.clone());
            cs.active.set(tabs.len() - 1);
        });
        cs.stashed.set(false);
        tab
    })
}

/// Opens a new message tab; reuses the active tab when it is already a blank New Message
/// (matching GPUI `ComposeColumn::new_message`).
pub fn open_new() {
    let cs = compose_store();
    if let Some(tab) = active_tab_untracked() {
        if tab.kind == DraftKind::New && tab.reply.is_none() && !tab.from_locked && !tab.has_draft() {
            cs.stashed.set(false);
            tab.focus_first();
            return;
        }
    }
    open_new_tab();
}

/// Always opens a fresh New Message tab (used by the `+` tab button).
pub fn open_new_tab() {
    let tab = create_tab(
        DraftKind::New,
        default_from_email(),
        false,
        true,
        true,
        None,
        None,
        Vec::new(),
        Vec::new(),
        String::new(),
        String::new(),
    );
    tab.focus_first();
}

/// Computes Reply / Reply-All recipients matching GPUI `ShownMessage::reply_recipients`.
fn compute_reply_recipients(thread: &Thread, all: bool) -> (Vec<Address>, Vec<Address>) {
    let accounts = store::store().accounts.get_untracked();
    let mut own: HashSet<String> = HashSet::new();
    for acc in &accounts {
        own.insert(acc.id.to_ascii_lowercase());
        for id in &acc.identities {
            own.insert(id.normalized_email());
        }
    }

    let Some(msg) = thread.messages.last() else {
        return (Vec::new(), Vec::new());
    };
    let mine = |a: &&Address| own.contains(&a.normalized_email());
    let primary = if msg.from.iter().any(|a| mine(&a)) {
        &msg.to
    } else {
        &msg.from
    };
    let mut seen = HashSet::new();
    let mut to: Vec<Address> = primary
        .iter()
        .filter(|a| !mine(a) && seen.insert(a.normalized_email()))
        .cloned()
        .collect();
    if to.is_empty() {
        to = primary
            .iter()
            .filter(|a| seen.insert(a.normalized_email()))
            .cloned()
            .collect();
    }
    let cc = if all {
        msg.to
            .iter()
            .chain(&msg.cc)
            .filter(|a| !mine(a) && seen.insert(a.normalized_email()))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    (to, cc)
}

fn resolve_reply_from(thread: &Thread) -> (String, bool) {
    let accounts = store::store().accounts.get_untracked();
    let picked = mailstream::reply_from(
        accounts,
        thread.conversation.account.clone(),
        thread.messages.clone(),
        None,
    );
    if !picked.is_empty() {
        (picked, true)
    } else {
        (thread.conversation.account.clone(), false)
    }
}

/// Opens a Reply or Reply All tab in the Compose Column.
pub fn open_reply(thread: &Thread, all: bool) {
    open_moved_reply(thread, String::new(), all);
}

/// Moves a reply (with optional pre-typed quick-reply body) into the Compose Column.
pub fn open_moved_reply(thread: &Thread, body: String, all: bool) {
    let (to, cc) = compute_reply_recipients(thread, all);
    let (from, from_resolved) = resolve_reply_from(thread);
    let subject = mailstream::reply_subject(thread.conversation.subject.clone());
    let latest_id = thread.messages.last().map(|m| m.id.clone());
    let tab = create_tab(
        if all { DraftKind::ReplyAll } else { DraftKind::Reply },
        Some(from),
        false,
        false,
        from_resolved,
        Some(ReplyMeta {
            conversation: thread.conversation.id.clone(),
            message: latest_id,
            all,
        }),
        None,
        to,
        cc,
        subject,
        body,
    );
    tab.focus_first();
}

/// Opens a Forward tab with a formatted forwarded-message header and quoted text.
pub fn open_forward(thread: &Thread) {
    let subject = mailstream::forward_subject(thread.conversation.subject.clone());
    let latest = thread.messages.last();
    let latest_id = latest.map(|m| m.id.clone());
    let quoted = latest
        .map(|msg| {
            let text = msg.text.clone().unwrap_or_default();
            mailstream::forward_body(
                msg.from.clone(),
                msg.to.clone(),
                msg.cc.clone(),
                msg.date.clone(),
                thread.conversation.subject.clone(),
                text,
            )
        })
        .unwrap_or_default();
    let body = if quoted.is_empty() {
        String::new()
    } else {
        format!("\n\n{quoted}")
    };
    let tab = create_tab(
        DraftKind::Forward,
        Some(thread.conversation.account.clone()),
        true, // Forwards keep sending account locked, matching GPUI
        true,
        true,
        None,
        Some((thread.conversation.id.clone(), latest_id)),
        Vec::new(),
        Vec::new(),
        subject,
        body,
    );
    tab.focus_first();
}

pub fn select_tab(index: usize) {
    let cs = compose_store();
    let len = cs.tabs.with_untracked(|t| t.len());
    if index >= len {
        return;
    }
    cs.active.set(index);
    cs.stashed.set(false);
    cs.picking_from.set(false);
    cs.suggestions.set(None);
    if let Some(tab) = active_tab_untracked() {
        tab.focus_first();
    }
}

/// Closes a tab immediately if clean, otherwise switches to it and opens the discard confirm bar.
pub fn request_close_tab(index: usize) {
    let cs = compose_store();
    let Some(tab) = cs.tabs.with_untracked(|t| t.get(index).cloned()) else {
        return;
    };
    if tab.sending.get_untracked() {
        return;
    }
    if index != cs.active.get_untracked() {
        select_tab(index);
    }
    if tab.has_draft() {
        tab.confirming_discard.set(true);
    } else {
        force_remove_tab(tab.id);
    }
}

pub fn request_close_active() {
    let cs = compose_store();
    if cs.tabs.with_untracked(|t| t.is_empty()) || cs.stashed.get_untracked() {
        return;
    }
    request_close_tab(cs.active.get_untracked());
}

pub fn force_remove_tab(draft_id: u64) {
    let cs = compose_store();
    cs.picking_from.set(false);
    cs.suggestions.update(|s| {
        if s.as_ref().is_some_and(|x| x.draft_id == draft_id) {
            *s = None;
        }
    });
    let mut removed_idx = None;
    cs.tabs.update(|tabs| {
        if let Some(pos) = tabs.iter().position(|t| t.id == draft_id) {
            tabs.remove(pos);
            removed_idx = Some(pos);
        }
    });
    if let Some(pos) = removed_idx {
        let len = cs.tabs.with_untracked(|t| t.len());
        if len == 0 {
            cs.active.set(0);
            cs.stashed.set(false);
        } else {
            let cur = cs.active.get_untracked();
            if pos < cur || cur >= len {
                cs.active.set(cur.saturating_sub(1).min(len - 1));
            }
            if !cs.stashed.get_untracked()
                && let Some(tab) = active_tab_untracked()
            {
                tab.focus_first();
            }
        }
    }
}

pub fn minimize() {
    let cs = compose_store();
    cs.picking_from.set(false);
    cs.suggestions.set(None);
    cs.stashed.set(true);
}

pub fn restore() {
    let cs = compose_store();
    cs.stashed.set(false);
    if let Some(tab) = active_tab_untracked() {
        tab.focus_first();
    }
}

pub fn toggle_floating() {
    let cs = compose_store();
    cs.picking_from.set(false);
    cs.suggestions.set(None);
    cs.floating.update(|v| *v = !*v);
}

pub fn toggle_swapped() {
    compose_store().swapped.update(|v| *v = !*v);
}

pub fn set_column_width(width: f32) {
    compose_store()
        .width
        .set(width.clamp(MIN_COLUMN_WIDTH, MAX_COLUMN_WIDTH));
}

/// Clamped `(left, top, width, height)` for the floating compose card within a viewport of
/// `(viewport_w, viewport_h)`.
pub fn clamp_float_rect(
    origin: Option<(f32, f32)>,
    size: (f32, f32),
    viewport_w: f32,
    viewport_h: f32,
) -> (f32, f32, f32, f32) {
    let vw = viewport_w.max(640.0);
    let vh = viewport_h.max(480.0);
    let max_w = (vw - 2.0 * FLOAT_MARGIN).clamp(MIN_FLOAT, MAX_FLOAT);
    let max_h = (vh - 2.0 * FLOAT_MARGIN).clamp(MIN_FLOAT, MAX_FLOAT);
    let w = size.0.clamp(MIN_FLOAT, max_w);
    let h = size.1.clamp(MIN_FLOAT, max_h);
    let (ox, oy) = origin.unwrap_or((vw - FLOAT_MARGIN - w, vh - FLOAT_MARGIN - h));
    let left = ox.clamp(FLOAT_EDGE_INSET, (vw - w - FLOAT_EDGE_INSET).max(FLOAT_EDGE_INSET));
    let top = oy.clamp(FLOAT_EDGE_INSET, (vh - h - FLOAT_EDGE_INSET).max(FLOAT_EDGE_INSET));
    (left, top, w, h)
}

/// Computes the clamped `(left, top)` origin while dragging the floating compose card.
pub fn drag_float_origin(
    pointer_x: f32,
    pointer_y: f32,
    grab_x: f32,
    grab_y: f32,
    size: (f32, f32),
    viewport_w: f32,
    viewport_h: f32,
) -> (f32, f32) {
    let (left, top, _, _) = clamp_float_rect(
        Some((pointer_x - grab_x, pointer_y - grab_y)),
        size,
        viewport_w,
        viewport_h,
    );
    (left, top)
}

/// Computes the new `((left, top), (width, height))` while resizing the floating compose card
/// from its top-left corner, keeping `(anchor_right, anchor_bottom)` fixed.
pub fn resize_float_from_top_left(
    pointer_x: f32,
    pointer_y: f32,
    grab_x: f32,
    grab_y: f32,
    anchor_right: f32,
    anchor_bottom: f32,
    viewport_w: f32,
    viewport_h: f32,
) -> ((f32, f32), (f32, f32)) {
    let vw = viewport_w.max(640.0);
    let vh = viewport_h.max(480.0);
    let max_w = (vw - 2.0 * FLOAT_MARGIN)
        .clamp(MIN_FLOAT, MAX_FLOAT)
        .min((anchor_right - FLOAT_EDGE_INSET).max(MIN_FLOAT));
    let max_h = (vh - 2.0 * FLOAT_MARGIN)
        .clamp(MIN_FLOAT, MAX_FLOAT)
        .min((anchor_bottom - FLOAT_EDGE_INSET).max(MIN_FLOAT));
    let want_w = anchor_right - (pointer_x - grab_x);
    let want_h = anchor_bottom - (pointer_y - grab_y);
    let w = want_w.clamp(MIN_FLOAT, max_w);
    let h = want_h.clamp(MIN_FLOAT, max_h);
    ((anchor_right - w, anchor_bottom - h), (w, h))
}

/// Escape layered dismissal matching GPUI: popovers/confirm bar first, then empty draft closes,
/// while dirty drafts stay open. Returns `true` if Escape was handled by compose.
pub fn handle_escape() -> bool {
    let cs = compose_store();
    if cs.tabs.with_untracked(|t| t.is_empty()) || cs.stashed.get_untracked() {
        return false;
    }
    let Some(tab) = active_tab_untracked() else {
        return false;
    };
    if cs.suggestions.with_untracked(|s| s.is_some())
        || cs.picking_from.get_untracked()
        || tab.confirming_discard.get_untracked()
    {
        cs.suggestions.set(None);
        cs.picking_from.set(false);
        tab.confirming_discard.set(false);
        return true;
    }
    if tab.has_draft() || tab.sending.get_untracked() {
        // Keep dirty draft open, just unfocus
        tab.to_ref.blur();
        tab.cc_ref.blur();
        tab.bcc_ref.blur();
        tab.subject_ref.blur();
        tab.body_ref.blur();
        return true;
    }
    force_remove_tab(tab.id);
    true
}

// MARK: - Recipients & Contact Completion

pub fn on_recipient_text_change(tab: &DraftTab, field: RecipientField, new_text: &str) {
    tab.invalid_fields.update(|inv| inv.retain(|f| *f != field));
    tab.error.set(None);

    // Split on comma or semicolon outside quotes/angle brackets to auto-create recipient chips.
    let parts = mailstream::split_recipients(new_text.to_owned());
    if parts.len() > 1 {
        let mut added = false;
        let last = parts.last().cloned().unwrap_or_default();
        for part in &parts[..parts.len() - 1] {
            if let Some(chip) = RecipientChip::from_raw(part) {
                tab.chips_signal(field).update(|chips| {
                    if !chips
                        .iter()
                        .any(|c| c.email.eq_ignore_ascii_case(&chip.email))
                    {
                        chips.push(chip);
                    }
                });
                added = true;
            }
        }
        tab.input_signal(field).set(last.trim_start().to_owned());
        if added {
            compose_store().suggestions.set(None);
        }
    } else {
        tab.input_signal(field).set(new_text.to_owned());
    }

    trigger_contact_search(tab, field);
}

pub fn commit_recipient_input(tab: &DraftTab, field: RecipientField) -> bool {
    let raw = tab.input_signal(field).get_untracked();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let parts = mailstream::split_recipients(trimmed.to_owned());
    let mut committed = false;
    for part in parts {
        if let Some(chip) = RecipientChip::from_raw(&part) {
            tab.chips_signal(field).update(|chips| {
                if !chips
                    .iter()
                    .any(|c| c.email.eq_ignore_ascii_case(&chip.email))
                {
                    chips.push(chip);
                }
            });
            committed = true;
        }
    }
    tab.input_signal(field).set(String::new());
    compose_store().suggestions.set(None);
    committed
}

pub fn pop_last_recipient_chip(tab: &DraftTab, field: RecipientField) {
    if !tab.input_signal(field).with_untracked(|s| s.is_empty()) {
        return;
    }
    tab.chips_signal(field).update(|chips| {
        chips.pop();
    });
}

pub fn remove_recipient_chip(tab: &DraftTab, field: RecipientField, index: usize) {
    tab.chips_signal(field).update(|chips| {
        if index < chips.len() {
            chips.remove(index);
        }
    });
}

fn taken_emails(tab: &DraftTab) -> HashSet<String> {
    let mut taken = HashSet::new();
    for field in [RecipientField::To, RecipientField::Cc, RecipientField::Bcc] {
        tab.chips_signal(field).with_untracked(|chips| {
            for c in chips {
                taken.insert(c.email.to_ascii_lowercase());
            }
        });
    }
    taken
}

fn trigger_contact_search(tab: &DraftTab, field: RecipientField) {
    let cs = compose_store();
    if cs.contacts_unavailable.get_untracked() {
        return;
    }
    let query = tab.input_signal(field).get_untracked().trim().to_owned();
    let generation = cs.lookup_gen.get_untracked() + 1;
    cs.lookup_gen.set(generation);

    if query.is_empty() {
        cs.suggestions.set(None);
        return;
    }

    let draft_id = tab.id;
    let taken = taken_emails(tab);
    let limit = (MAX_SUGGESTIONS + taken.len()).min(12) as u32;

    store::spawn_app(async move {
        timer(COMPLETION_DELAY).await;
        if compose_store().lookup_gen.get_untracked() != generation {
            return;
        }
        match engine::engine().search_contacts(query, limit).await {
            Ok(people) => {
                let cs = compose_store();
                if cs.lookup_gen.get_untracked() != generation {
                    return;
                }
                let filtered: Vec<Person> = people
                    .into_iter()
                    .filter(|p| !taken.contains(&p.email.to_ascii_lowercase()))
                    .take(MAX_SUGGESTIONS)
                    .collect();
                if filtered.is_empty() {
                    cs.suggestions.set(None);
                } else {
                    cs.suggestions.set(Some(ContactSuggestions {
                        draft_id,
                        field,
                        people: filtered,
                        highlighted: 0,
                    }));
                }
            }
            Err(err) => {
                let cs = compose_store();
                if err.code() == "unknown_command" {
                    cs.contacts_unavailable.set(true);
                }
                cs.suggestions.set(None);
            }
        }
    });
}

pub fn move_suggestion_highlight(delta: isize) -> bool {
    let cs = compose_store();
    let mut moved = false;
    cs.suggestions.update(|slot| {
        if let Some(s) = slot
            && !s.people.is_empty()
        {
            let n = s.people.len() as isize;
            s.highlighted = (s.highlighted as isize + delta).rem_euclid(n) as usize;
            moved = true;
        }
    });
    moved
}

pub fn accept_highlighted_suggestion() -> bool {
    let cs = compose_store();
    let Some(s) = cs.suggestions.get_untracked() else {
        return false;
    };
    let Some(person) = s.people.get(s.highlighted).cloned() else {
        return false;
    };
    let Some(tab) = active_tab_untracked().filter(|t| t.id == s.draft_id) else {
        cs.suggestions.set(None);
        return false;
    };
    pick_suggestion(&tab, s.field, &person);
    true
}

pub fn pick_suggestion(tab: &DraftTab, field: RecipientField, person: &Person) {
    let chip = RecipientChip::from_person(person);
    tab.chips_signal(field).update(|chips| {
        if !chips
            .iter()
            .any(|c| c.email.eq_ignore_ascii_case(&chip.email))
        {
            chips.push(chip);
        }
    });
    tab.input_signal(field).set(String::new());
    compose_store().suggestions.set(None);
    tab.field_ref(field).focus();
}

// MARK: - Attachments

pub fn attach_paths_to_active(paths: Vec<PathBuf>) {
    let Some(tab) = active_tab_untracked() else {
        return;
    };
    if tab.sending.get_untracked() || paths.is_empty() {
        return;
    }
    let mut result = Ok(());
    tab.attachments.update(|att| {
        result = att.add(paths);
    });
    match result {
        Ok(()) => tab.error.set(None),
        Err(msg) => tab.error.set(Some(msg)),
    }
}

pub fn pick_files_for_active() {
    let Some(tab) = active_tab_untracked() else {
        return;
    };
    if tab.sending.get_untracked() {
        return;
    }
    let draft_id = tab.id;
    store::spawn_app(async move {
        match attachments::pick_files_dialog().await {
            Ok(Some(paths)) => {
                if let Some(t) = compose_store()
                    .tabs
                    .with_untracked(|tabs| tabs.iter().find(|x| x.id == draft_id).cloned())
                {
                    let mut res = Ok(());
                    t.attachments.update(|a| res = a.add(paths));
                    match res {
                        Ok(()) => t.error.set(None),
                        Err(e) => t.error.set(Some(e)),
                    }
                }
            }
            Ok(None) => {}
            Err(err) => {
                if let Some(t) = compose_store()
                    .tabs
                    .with_untracked(|tabs| tabs.iter().find(|x| x.id == draft_id).cloned())
                {
                    t.error.set(Some(format!("Could not open the file chooser: {err}")));
                }
            }
        }
    });
}

pub fn handle_file_drop(event: &FileDropEvent) {
    compose_store().dragging_files.set(false);
    let mut paths = attachments::paths_from_file_uris(&event.uris);
    for file in &event.files {
        let bytes = file.data.bytes();
        if !bytes.is_empty() {
            match attachments::save_temp_file(&file.name, bytes) {
                Ok(p) => paths.push(p),
                Err(msg) => {
                    if let Some(tab) = active_tab_untracked() {
                        tab.error.set(Some(msg));
                    }
                    return;
                }
            }
        }
    }
    if !paths.is_empty() {
        attach_paths_to_active(paths);
    }
}

pub fn handle_paste(tab: &DraftTab, event: &PasteEvent) {
    if tab.sending.get_untracked() {
        return;
    }
    let mut paths = attachments::paths_from_file_uris(&event.uris);
    for file in &event.files {
        if !file.data.is_empty() {
            match attachments::save_temp_file(&file.name, &file.data) {
                Ok(p) => paths.push(p),
                Err(msg) => {
                    tab.error.set(Some(msg));
                    return;
                }
            }
        }
    }
    if !paths.is_empty() {
        let mut res = Ok(());
        tab.attachments.update(|a| res = a.add(paths));
        match res {
            Ok(()) => tab.error.set(None),
            Err(msg) => tab.error.set(Some(msg)),
        }
    }
}

// MARK: - Formatting

pub fn apply_format_wrap(marker: &str) {
    let Some(tab) = active_tab_untracked() else {
        return;
    };
    if tab.sending.get_untracked() {
        return;
    }
    let current = tab.body.get_untracked();
    let sel = tab.body_selection.get_untracked();
    let (updated, new_sel) = format::wrap_selection(&current, sel, marker);
    tab.body.set(updated);
    tab.body_selection.set(new_sel);
    tab.body_ref.focus();
    tab.body_ref.set_selection(new_sel.0, new_sel.1);
}

pub fn apply_format_link() {
    let Some(tab) = active_tab_untracked() else {
        return;
    };
    if tab.sending.get_untracked() {
        return;
    }
    let current = tab.body.get_untracked();
    let sel = tab.body_selection.get_untracked();
    let (updated, new_sel) = format::insert_link(&current, sel);
    tab.body.set(updated);
    tab.body_selection.set(new_sel);
    tab.body_ref.focus();
    tab.body_ref.set_selection(new_sel.0, new_sel.1);
}

/// Pastes clipboard plain text directly into the active draft's body (`⌥⇧⌘V` on macOS,
/// `Ctrl+Shift+V` elsewhere), matching `GPUI/src/compose.rs::PastePlainText`.
pub fn paste_plain_text() {
    let Some(tab) = active_tab_untracked() else {
        return;
    };
    if tab.sending.get_untracked() {
        return;
    }
    let draft_id = tab.id;
    store::spawn_app(async move {
        let plain = clipboard_text().await;
        if plain.is_empty() {
            return;
        }
        let Some(t) = compose_store()
            .tabs
            .with_untracked(|tabs| tabs.iter().find(|x| x.id == draft_id).cloned())
        else {
            return;
        };
        if t.sending.get_untracked() {
            return;
        }
        let current = t.body.get_untracked();
        let sel = t.body_selection.get_untracked();
        let (updated, new_sel) = format::replace_selection(&current, sel, &plain);
        t.body.set(updated);
        t.body_selection.set(new_sel);
        t.body_ref.focus();
        t.body_ref.set_selection(new_sel.0, new_sel.1);
    });
}

// MARK: - Sending

pub fn send_active() {
    let Some(tab) = active_tab_untracked() else {
        return;
    };
    send_tab(tab);
}

pub fn send_tab(tab: DraftTab) {
    if tab.sending.get_untracked() {
        return;
    }
    tab.confirming_discard.set(false);
    compose_store().suggestions.set(None);
    compose_store().picking_from.set(false);

    let Some(from) = tab.from.get_untracked().filter(|f| !f.is_empty()) else {
        tab.error
            .set(Some("Add an account in Mailstream to send from.".to_owned()));
        return;
    };

    tab.invalid_fields.set(Vec::new());
    let mut lists = Vec::with_capacity(3);
    for field in [RecipientField::To, RecipientField::Cc, RecipientField::Bcc] {
        let combined = tab.combined_recipients(field);
        match mailstream::parse_recipients(combined) {
            mailstream::Recipients {
                recipients,
                invalid: None,
            } => lists.push(recipients),
            mailstream::Recipients {
                invalid: Some(bad), ..
            } => {
                tab.invalid_fields.set(vec![field]);
                if field == RecipientField::Bcc {
                    tab.show_bcc.set(true);
                }
                tab.error.set(Some(format!(
                    "{}: “{bad}” is not an email address.",
                    field.label()
                )));
                tab.field_ref(field).focus();
                return;
            }
        }
    }
    let [to, cc, bcc]: [Vec<String>; 3] = lists.try_into().expect("three recipient lists");
    if to.is_empty() {
        tab.invalid_fields.set(vec![RecipientField::To]);
        tab.error
            .set(Some("Add at least one recipient.".to_owned()));
        tab.to_ref.focus();
        return;
    }

    let subject = tab.subject.get_untracked().trim().to_owned();
    let body = tab.body.get_untracked();
    let attachment_paths = tab.attachments.with_untracked(|a| a.paths());
    let draft_id = tab.id;
    let reply_meta = tab.reply.clone();
    let forward_meta = tab.forward.clone();
    let from_override = (tab.from_chosen.get_untracked() || tab.from_resolved).then_some(from.clone());
    let to_changed = to != tab.initial_to;
    let cc_changed = cc != tab.initial_cc;
    let subject_changed = subject != tab.initial_subject;

    tab.sending.set(true);
    tab.error.set(None);

    store::spawn_app(async move {
        let res = if let Some(reply) = reply_meta {
            let conv_id = reply.conversation.clone();
            let overrides = ReplyOverrides {
                from: from_override,
                to: to_changed.then_some(to),
                cc: cc_changed.then_some(cc),
                bcc: (!bcc.is_empty()).then_some(bcc),
                subject: subject_changed.then_some(subject),
                attachments: (!attachment_paths.is_empty()).then_some(attachment_paths),
                message: reply.message,
            };
            engine::engine()
                .reply(conv_id.clone(), body, reply.all, Some(overrides), true)
                .await
                .map(|_| Some(conv_id))
        } else {
            let (forward, forward_message) = forward_meta
                .filter(|_| body.contains("---------- Forwarded message ---------"))
                .map(|(conv, msg)| (Some(conv), msg))
                .unwrap_or((None, None));
            let mail_draft = Draft {
                from,
                to,
                cc,
                bcc,
                subject,
                body,
                attachments: attachment_paths,
                forward,
                forward_message,
            };
            engine::engine().send(mail_draft, true).await.map(|_| None)
        };

        match res {
            Ok(reply_conv) => {
                force_remove_tab(draft_id);
                store::show_toast("Message sent", None, false);
                store::reload_mail_list(true);
                if let Some(conv_id) = reply_conv
                    && store::store()
                        .selected_id
                        .get_untracked()
                        .as_deref()
                        == Some(conv_id.as_str())
                {
                    store::load_thread_silent(conv_id);
                }
            }
            Err(err) => {
                tab.sending.set(false);
                tab.error.set(Some(err.to_string()));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_float_rect_defaults_to_bottom_right_and_clamps_edges() {
        let (l, t, w, h) = clamp_float_rect(None, (FLOAT_WIDTH, FLOAT_HEIGHT), 1240.0, 800.0);
        assert_eq!((w, h), (FLOAT_WIDTH, FLOAT_HEIGHT));
        assert_eq!((l, t), (1240.0 - FLOAT_MARGIN - FLOAT_WIDTH, 800.0 - FLOAT_MARGIN - FLOAT_HEIGHT));

        let (l2, t2, _, _) = clamp_float_rect(Some((-500.0, -300.0)), (w, h), 1240.0, 800.0);
        assert_eq!((l2, t2), (FLOAT_EDGE_INSET, FLOAT_EDGE_INSET));

        let (l3, t3, _, _) = clamp_float_rect(Some((5000.0, 5000.0)), (w, h), 1240.0, 800.0);
        assert_eq!((l3, t3), (1240.0 - w - FLOAT_EDGE_INSET, 800.0 - h - FLOAT_EDGE_INSET));
    }

    #[test]
    fn resize_float_preserves_bottom_right_anchor_and_bounds() {
        let anchor = (1220.0, 780.0);
        let ((l, t), (w, h)) = resize_float_from_top_left(
            600.0,
            150.0,
            5.0,
            5.0,
            anchor.0,
            anchor.1,
            1240.0,
            800.0,
        );
        assert!((l + w - anchor.0).abs() < 0.01);
        assert!((t + h - anchor.1).abs() < 0.01);
        assert_eq!((w, h), (625.0, 635.0));

        // Dragging past top-left stops at FLOAT_EDGE_INSET without moving bottom-right.
        let ((l_min, t_min), (w_max, h_max)) = resize_float_from_top_left(
            -400.0,
            -400.0,
            0.0,
            0.0,
            anchor.0,
            anchor.1,
            1240.0,
            800.0,
        );
        assert!(l_min >= FLOAT_EDGE_INSET - 0.01);
        assert!(t_min >= FLOAT_EDGE_INSET - 0.01);
        assert!((l_min + w_max - anchor.0).abs() < 0.01);
        assert!((t_min + h_max - anchor.1).abs() < 0.01);
    }
}
