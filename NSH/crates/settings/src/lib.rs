//! Settings view aligned with `GPUI/src/settings.rs` and `GPUI/src/settings_list.rs`:
//! - Appearance & Runtime (System/Light/Dark theme + NSH 120Hz performance monitor HUD)
//! - Connected Accounts with Google/Microsoft OAuth sign-in form, per-service authorization
//!   status & incremental consent (`Mail`, `Contacts`, `Chat`, `Calendar`), per-account sync
//!   error banners, inline rename, and confirmed removal
//! - Device Sync (iroh sync group: enable/pause toggle, this device + Sync Now, paired devices
//!   with confirmed removal, one-time pairing code with live countdown and clipboard copy, join
//!   by pairing code, Cloudflare Worker fallback, and confirmed group reset)
//! - Full grouped `settings.json` editor without truncation (Sync, Notifications + OS permission
//!   status, AI tagging + tagging device picker + server-sync toggles + Re-tag All, Auto-read +
//!   Recently Marked Read undo log, Remote content + Trusted Senders pill manager, Layout,
//!   Performance, and any uncategorized keys) with boolean switches, choice pills, validated
//!   number/text inputs, per-setting Reset, and searchable full-list sub-pages
//! - Engine Status card (version, last refresh, push state, AI tagging status, sync error)
use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, Utc};
use nsh_base::input;
use nsh_core::notifications::NotificationPermission;
use nsh_core::platform::Os;
use nsh_core::prelude::*;

use mailstream_nsh_core::design::{Colors, account_color, icon, icon_button, icons, island_shadow, tag_chip};
use mailstream_nsh_core::engine::{
    self, Account, AutoReadEntry, AutoReadLog, AutoReadReason, Category, DeviceSyncStatus,
    OAuthClientInfo, Provider, SettingEntry, SettingValue, SyncDevice, SyncMail, SyncScope,
    SyncTicket, TaggingStatus,
};
use mailstream_nsh_core::notifications;
use mailstream_nsh_core::store::{self, AppearanceChoice, READER_RENDERER_KEY, ReaderRenderer};
use mailstream_nsh_core::swipe;

#[cfg(target_os = "macos")]
const MONO_FONT: &str = "Menlo";
#[cfg(not(target_os = "macos"))]
const MONO_FONT: &str = "monospace";

/// Maximum number of items previewed inline before showing "View All (N)" (matching GPUI MS-422).
const PREVIEW_LIMIT: usize = 5;

const FLUTTER_ONLY: &str = "flutter.";
const NSH_ONLY: &str = "nsh.";
const AI_TAGGING: &str = "aiTagging.enabled";
const TAGGING_DEVICES_MODE: &str = "aiTagging.devicesMode";
const TAGGING_DEVICES: &str = "aiTagging.devices";
const LOCAL_ONLY_ACCOUNTS: &str = "aiTagging.localOnlyAccounts";
const AUTO_READ: &str = "autoRead.enabled";
const AUTO_READ_DAYS: &str = "autoRead.days";
const AUTO_READ_LOG_ERR: &str = "autoRead.log";

/// Sections of `settings.json` by key prefix, matching `GPUI/src/settings.rs::SECTIONS`.
const SECTIONS: &[(&str, &str, &[&str])] = &[
    (
        "Sync",
        "Background mail and chat polling intervals.",
        &["sync.", "chat."],
    ),
    (
        "Notifications",
        "System notifications for incoming mail, verification codes, and Google Chat.",
        &["notifications."],
    ),
    (
        "AI tagging",
        "Automatic inbox categorization, tagging device scope, and server label sync.",
        &["aiTagging."],
    ),
    (
        "Auto-read",
        "Automatically mark stale notifications and newsletters as read.",
        &["autoRead."],
    ),
    (
        "Remote content",
        "Senders allowed to load remote images, fonts, and stylesheets automatically.",
        &["remoteContent."],
    ),
    (
        "Layout",
        "Saved pane proportions shared with GPUI.",
        &["gpui.listWidth", "gpui.calendarWidth"],
    ),
    (
        "Performance",
        "Frame-rate overlay synced with NSH's 120Hz performance HUD.",
        &["gpui.showFrameRate"],
    ),
];

/// Friendly setting titles matching `GPUI/src/settings.rs::title`.
pub fn setting_title(key: &str) -> &str {
    match key {
        "aiTagging.enabled" => "Sort and flag mail with AI",
        "aiTagging.devicesMode" => "Tagging devices",
        "aiTagging.devices" => "Selected tagging devices",
        "aiTagging.backend" => "Tagged by",
        "aiTagging.model" => "Model",
        "aiTagging.ompPath" => "omp executable",
        "aiTagging.batchSize" => "Batch size",
        "aiTagging.passLimit" => "Conversations per pass",
        "aiTagging.backoffSeconds" => "Wait after a failed run",
        "aiTagging.localOnlyAccounts" => "Sync tags with the server",
        "autoRead.enabled" => "Mark stale notifications and newsletters read",
        "autoRead.days" => "Days before marking read",
        "remoteContent.trustedSenders" => "Trusted senders",
        "sync.pollSeconds" => "Mail polling",
        "sync.pushPollSeconds" => "Polling while push is connected",
        "chat.pollSeconds" => "Google Chat polling",
        "notifications.enabled" => "System notifications",
        "notifications.mail" => "Mail notifications",
        "notifications.chat" => "Google Chat notifications",
        "notifications.otp" => "Verification code alerts",
        "gpui.showFrameRate" => "Show frame rate",
        "gpui.listWidth" => "List width (‰ of the window)",
        "gpui.calendarWidth" => "Calendar width (‰ of the window)",
        "nsh.readerRenderer" => "HTML mail renderer",
        other => other,
    }
}

fn choice_title<'a>(key: &str, word: &'a str) -> &'a str {
    match (key, word) {
        (_, "apple") => "Apple Intelligence",
        ("notifications.mail", "important") => "Important",
        ("notifications.mail", "all") => "All mail",
        ("notifications.mail", "off") => "Off",
        (_, "all") => "All devices",
        (_, "selected") => "Selected devices",
        ("nsh.readerRenderer", "blitz") => "Blitz",
        ("nsh.readerRenderer", "webview") => "WebView",
        (_, other) => other,
    }
}

fn service_title(service: &str) -> &'static str {
    match service {
        "mail" => "Mail",
        "contacts" => "Contacts",
        "chat" => "Chat",
        "calendar" => "Calendar",
        _ => "Service",
    }
}

fn provider_name(provider: Provider) -> &'static str {
    match provider {
        Provider::Google => "Google",
        Provider::Microsoft => "Microsoft",
    }
}

fn provider_key(provider: Provider) -> &'static str {
    match provider {
        Provider::Google => "google",
        Provider::Microsoft => "microsoft",
    }
}

fn in_section(key: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|p| key.starts_with(p))
}

fn shown_key(key: &str) -> bool {
    !key.starts_with(FLUTTER_ONLY) && !key.starts_with(NSH_ONLY) && key != TAGGING_DEVICES
}

fn parse_added_addresses(typed: &str) -> Vec<String> {
    typed
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn format_auto_read_detail(entry: &AutoReadEntry) -> String {
    let marked = Some(mailstream::list_date(Some(entry.at.clone())))
        .filter(|d| !d.is_empty())
        .map(|d| format!("marked {d}"));
    [
        Some(
            if entry.category == Category::Newsletter {
                "Newsletter"
            } else {
                "Notification"
            }
            .to_owned(),
        ),
        Some(
            if entry.reason == AutoReadReason::Superseded {
                "a newer one from the same sender arrived"
            } else {
                "unread too long"
            }
            .to_owned(),
        ),
        marked,
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ")
}

fn short_id(id: &str) -> String {
    let count = id.chars().count();
    if count <= 14 {
        return id.to_owned();
    }
    let head: String = id.chars().take(8).collect();
    let tail: String = id.chars().skip(count - 4).collect();
    format!("{head}…{tail}")
}

/// Under a paired device that lacks a sync protocol this one speaks (MS-529).
const OUTDATED_DEVICE: &str = "Runs an older Mailstream: update it on that device to keep syncing.";

fn platform_label(platform: &str) -> &str {
    match platform {
        "macos" => "macOS",
        "linux" => "Linux",
        "windows" => "Windows",
        "android" => "Android",
        other => other,
    }
}

// MARK: - Private Settings UI State

#[derive(Clone, Debug, PartialEq)]
struct ClientFormMeta {
    provider: Provider,
    suggested: Option<OAuthClientInfo>,
    /// When set, submitting the form re-authenticates this existing account in place.
    reauth_account: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
enum AuthAction {
    Add,
    Reauth(String),
    Connect(String, String),
}

#[derive(Clone, Debug, PartialEq)]
struct SigningInState {
    provider: Provider,
    action: AuthAction,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FullListKind {
    AutoRead,
    Addresses { key: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SyncBusy {
    Toggle,
    Pair,
    Join,
    Reset,
    Remove,
    Now,
    Cloud,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PairCode {
    code: String,
    expires: Option<DateTime<Utc>>,
}

impl PairCode {
    fn from_ticket(ticket: SyncTicket) -> Self {
        let expires = DateTime::parse_from_rfc3339(&ticket.expires_at)
            .ok()
            .map(|at| at.with_timezone(&Utc));
        Self {
            code: ticket.ticket,
            expires,
        }
    }

    /// Remaining validity duration, or `None` once expired.
    fn left_at(&self, now: DateTime<Utc>) -> Option<chrono::Duration> {
        self.expires
            .map(|at| at - now)
            .filter(|left| *left > chrono::Duration::zero())
    }
}

#[derive(Clone)]
struct SettingsUiState {
    loaded_aux: Signal<bool>,
    // Text/number draft inputs (kept outside outer row dynamic so typing never blurs)
    draft_values: Signal<HashMap<String, String>>,
    focused_key: Signal<Option<String>>,
    add_address_drafts: Signal<HashMap<String, String>>,
    field_errors: Signal<HashMap<String, String>>,

    // Accounts management state
    client_form: Signal<Option<ClientFormMeta>>,
    client_id_draft: Signal<String>,
    client_secret_draft: Signal<String>,
    client_error: Signal<Option<String>>,
    signing_in: Signal<Option<SigningInState>>,
    auth_attempt: Signal<u64>,
    renaming_account: Signal<Option<String>>,
    rename_draft: Signal<String>,
    confirming_remove: Signal<Option<String>>,
    account_note: Signal<Option<(String, bool)>>,

    // Auxiliary engine views
    retag_started: Signal<bool>,
    auto_read_log: Signal<Option<AutoReadLog>>,
    // Device sync (Sync Group) transient UI state
    sync_busy: Signal<Option<SyncBusy>>,
    sync_error: Signal<Option<String>>,
    sync_ticket: Signal<Option<PairCode>>,
    ticket_gen: Signal<u64>,
    ticket_tick: Signal<u64>,
    ticket_copied: Signal<bool>,
    join_draft: Signal<String>,
    sync_confirm_reset: Signal<bool>,
    sync_confirm_remove: Signal<Option<String>>,
    cloud_url_draft: Signal<String>,
    cloud_url_synced: Signal<String>,
    cloud_url_focused: Signal<bool>,
    cloud_error: Signal<Option<String>>,

    // Full-list searchable subpage (GPUI `settings_list.rs` parity)
    full_list: Signal<Option<FullListKind>>,
    list_filter: Signal<String>,
    list_add_draft: Signal<String>,
}

impl Default for SettingsUiState {
    fn default() -> Self {
        Self {
            loaded_aux: signal(false),
            draft_values: signal(HashMap::new()),
            focused_key: signal(None),
            add_address_drafts: signal(HashMap::new()),
            field_errors: signal(HashMap::new()),

            client_form: signal(None),
            client_id_draft: signal(String::new()),
            client_secret_draft: signal(String::new()),
            client_error: signal(None),
            signing_in: signal(None),
            auth_attempt: signal(0),
            renaming_account: signal(None),
            rename_draft: signal(String::new()),
            confirming_remove: signal(None),
            account_note: signal(None),

            retag_started: signal(false),
            auto_read_log: signal(None),
            sync_busy: signal(None),
            sync_error: signal(None),
            sync_ticket: signal(None),
            ticket_gen: signal(0),
            ticket_tick: signal(0),
            ticket_copied: signal(false),
            join_draft: signal(String::new()),
            sync_confirm_reset: signal(false),
            sync_confirm_remove: signal(None),
            cloud_url_draft: signal(String::new()),
            cloud_url_synced: signal(String::new()),
            cloud_url_focused: signal(false),
            cloud_error: signal(None),

            full_list: signal(None),
            list_filter: signal(String::new()),
            list_add_draft: signal(String::new()),
        }
    }
}

fn ui_state() -> SettingsUiState {
    global::<SettingsUiState>().get_untracked()
}

fn ensure_auxiliary_loaded() {
    let st = ui_state();
    if !st.loaded_aux.get_untracked() {
        st.loaded_aux.set(true);
        store::load_settings();
        store::load_accounts();
        store::load_status();
        load_auto_read_log();
        store::load_device_sync();
        notifications::refresh_permission();
    }
}

fn load_auto_read_log() {
    store::spawn_app(async move {
        if let Ok(log) = engine::engine().auto_read_log().await {
            ui_state().auto_read_log.set(Some(log));
        }
    });
}

// MARK: - Settings Mutations

fn write_setting(key: String, value: Option<SettingValue>) {
    let st = ui_state();
    let k_for_res = key.clone();
    if let Some(SettingValue::Flag { enabled }) = &value
        && key == "gpui.showFrameRate"
    {
        store::set_fps(*enabled);
    }
    if let Some(SettingValue::Text { text }) = &value
        && key == READER_RENDERER_KEY
    {
        store::set_reader_renderer(ReaderRenderer::from_name(Some(text)));
    }
    store::spawn_app(async move {
        let res = match value {
            Some(v) => engine::engine().set_setting(key.clone(), v).await,
            None => engine::engine().reset_setting(key.clone()).await,
        };
        match res {
            Ok(updated) => {
                st.field_errors.update(|m| {
                    m.remove(&k_for_res);
                });
                st.draft_values.update(|m| {
                    m.remove(&k_for_res);
                });
                if k_for_res == "gpui.showFrameRate"
                    && let SettingValue::Flag { enabled } = updated.value
                {
                    store::set_fps(enabled);
                }
                if k_for_res == READER_RENDERER_KEY
                    && let SettingValue::Text { text } = &updated.value
                {
                    store::set_reader_renderer(ReaderRenderer::from_name(Some(text)));
                }
                store::load_settings();
                if k_for_res.starts_with("autoRead.") {
                    load_auto_read_log();
                }
            }
            Err(err) => {
                let msg = err.to_string();
                st.field_errors.update(|m| {
                    m.insert(k_for_res, msg);
                });
                store::load_settings();
            }
        }
    });
}

fn commit_number_or_text(key: String) {
    let st = ui_state();
    let Some(entry) = store::setting_entry(&key) else {
        return;
    };
    let typed = st
        .draft_values
        .with_untracked(|m| m.get(&key).cloned())
        .unwrap_or_else(|| match &entry.value {
            SettingValue::Number { value } => value.to_string(),
            SettingValue::Text { text } => text.clone(),
            _ => String::new(),
        });
    let trimmed = typed.trim().to_owned();
    match &entry.value {
        SettingValue::Number { value } => match trimmed.parse::<i64>() {
            Ok(n) if n == *value => {
                st.field_errors.update(|m| {
                    m.remove(&key);
                });
            }
            Ok(n) => {
                if let Some(min) = entry.minimum
                    && n < min
                {
                    st.field_errors.update(|m| {
                        m.insert(key.clone(), format!("Must be at least {min}."));
                    });
                    return;
                }
                if let Some(max) = entry.maximum
                    && n > max
                {
                    st.field_errors.update(|m| {
                        m.insert(key.clone(), format!("Must be at most {max}."));
                    });
                    return;
                }
                write_setting(key, Some(SettingValue::Number { value: n }));
            }
            Err(_) => {
                st.field_errors.update(|m| {
                    m.insert(key, "Enter a whole number.".to_owned());
                });
            }
        },
        SettingValue::Text { text } => {
            if *text == trimmed {
                st.field_errors.update(|m| {
                    m.remove(&key);
                });
                return;
            }
            write_setting(key, Some(SettingValue::Text { text: trimmed }));
        }
        _ => {}
    }
}

fn add_addresses_to(key: String, raw: String) {
    let added = parse_added_addresses(raw.trim());
    if added.is_empty() {
        return;
    }
    let Some(entry) = store::setting_entry(&key) else {
        return;
    };
    let SettingValue::Addresses { mut addresses } = entry.value else {
        return;
    };
    addresses.extend(added);
    write_setting(key, Some(SettingValue::Addresses { addresses }));
}

fn undo_auto_read(ids: Vec<String>) {
    let st = ui_state();
    store::spawn_app(async move {
        match engine::engine().undo_auto_read(Some(ids)).await {
            Ok(result) => {
                if let Some(first) = result.failed.first() {
                    st.field_errors.update(|m| {
                        m.insert(AUTO_READ_LOG_ERR.to_owned(), first.message.clone());
                    });
                } else {
                    st.field_errors.update(|m| {
                        m.remove(AUTO_READ_LOG_ERR);
                    });
                }
                load_auto_read_log();
                store::reload_mail_list(true);
            }
            Err(err) => {
                let msg = err.to_string();
                st.field_errors.update(|m| {
                    m.insert(AUTO_READ_LOG_ERR.to_owned(), msg);
                });
            }
        }
    });
}

fn trigger_retag() {
    let st = ui_state();
    st.retag_started.set(true);
    store::spawn_app(async move {
        match engine::engine().retag().await {
            Ok(()) => {
                st.field_errors.update(|m| {
                    m.remove(AI_TAGGING);
                });
                store::load_status();
                store::show_toast("Re-tagging all conversations started", None, false);
            }
            Err(err) => {
                st.retag_started.set(false);
                let msg = err.to_string();
                st.field_errors.update(|m| {
                    m.insert(AI_TAGGING.to_owned(), msg);
                });
            }
        }
    });
}

// MARK: - Account OAuth, Service Permissions, Rename, Remove

fn open_client_form(provider: Provider) {
    open_client_form_for(provider, None);
}

fn open_client_form_for(provider: Provider, reauth_account: Option<String>) {
    let st = ui_state();
    st.account_note.set(None);
    st.client_error.set(None);
    let prov_str = provider_key(provider).to_owned();
    store::spawn_app(async move {
        let suggested = engine::engine()
            .suggested_client(prov_str)
            .await
            .ok()
            .flatten();
        let initial_id = suggested.as_ref().map(|c| c.id.clone()).unwrap_or_default();
        batch(|| {
            st.client_id_draft.set(initial_id);
            st.client_secret_draft.set(String::new());
            st.client_error.set(None);
            st.client_form.set(Some(ClientFormMeta {
                provider,
                suggested,
                reauth_account,
            }));
        });
    });
}

fn cancel_client_form() {
    let st = ui_state();
    batch(|| {
        st.client_form.set(None);
        st.client_id_draft.set(String::new());
        st.client_secret_draft.set(String::new());
        st.client_error.set(None);
    });
}

fn submit_client_form() {
    let st = ui_state();
    let Some(meta) = st.client_form.get_untracked() else {
        return;
    };
    let id = st.client_id_draft.get_untracked().trim().to_owned();
    let secret = st.client_secret_draft.get_untracked().trim().to_owned();
    let saved_secret = meta
        .suggested
        .as_ref()
        .is_some_and(|c| c.has_secret && c.id == id);

    if id.is_empty() {
        st.client_error
            .set(Some("Enter your OAuth client's ID to sign in.".to_owned()));
        return;
    }
    if meta.provider == Provider::Google && secret.is_empty() && !saved_secret {
        st.client_error.set(Some(
            "Google needs the client secret too; the Cloud Console shows it next to the client ID."
                .to_owned(),
        ));
        return;
    }

    let provider = meta.provider;
    let reauth_account = meta.reauth_account.clone();
    let next_attempt = st.auth_attempt.get_untracked().wrapping_add(1);
    batch(|| {
        st.client_form.set(None);
        st.client_error.set(None);
        st.account_note.set(None);
        st.auth_attempt.set(next_attempt);
        st.signing_in.set(Some(SigningInState {
            provider,
            action: match &reauth_account {
                Some(acc) => AuthAction::Reauth(acc.clone()),
                None => AuthAction::Add,
            },
        }));
    });

    let prov_str = provider_key(provider).to_owned();
    let secret_opt = (!secret.is_empty()).then_some(secret);
    store::spawn_app(async move {
        let is_reauth = reauth_account.is_some();
        let res = match reauth_account {
            Some(acc) => {
                engine::engine()
                    .reauth_account(acc, Some(id), secret_opt)
                    .await
            }
            None => {
                engine::engine()
                    .add_account(prov_str, Some(id), secret_opt)
                    .await
            }
        };
        if st.auth_attempt.get_untracked() != next_attempt {
            return;
        }
        st.signing_in.set(None);
        match res {
            Ok(account) => {
                let verb = if is_reauth { "Signed in again" } else { "Signed in" };
                st.account_note
                    .set(Some((format!("{verb} as {}.", account.id), false)));
                store::load_accounts();
                store::load_mailboxes();
                store::load_status();
                store::reload_mail_list(true);
                store::load_chat_spaces();
                store::load_calendar();
            }
            Err(err) => {
                st.account_note.set(Some((err.to_string(), true)));
            }
        }
    });
}

fn reauth_account(account: Account) {
    let st = ui_state();
    let next_attempt = st.auth_attempt.get_untracked().wrapping_add(1);
    let account_id = account.id.clone();
    let provider = account.provider;
    batch(|| {
        st.client_form.set(None);
        st.client_error.set(None);
        st.auth_attempt.set(next_attempt);
        st.account_note.set(None);
        st.signing_in.set(Some(SigningInState {
            provider,
            action: AuthAction::Reauth(account_id.clone()),
        }));
    });

    store::spawn_app(async move {
        let res = engine::engine()
            .reauth_account(account_id.clone(), None, None)
            .await;
        if st.auth_attempt.get_untracked() != next_attempt {
            return;
        }
        st.signing_in.set(None);
        match res {
            Ok(acc) => {
                st.account_note
                    .set(Some((format!("Signed in again as {}.", acc.id), false)));
                store::load_accounts();
                store::load_mailboxes();
                store::load_status();
                store::reload_mail_list(true);
                store::load_chat_spaces();
                store::load_calendar();
            }
            Err(err) => {
                if err.code() == "missing_client" {
                    open_client_form_for(provider, Some(account_id));
                }
                st.account_note.set(Some((err.to_string(), true)));
            }
        }
    });
}

fn connect_service(account: Account, service: String) {
    let st = ui_state();
    let next_attempt = st.auth_attempt.get_untracked().wrapping_add(1);
    let account_id = account.id.clone();
    let title = service_title(&service);
    batch(|| {
        st.auth_attempt.set(next_attempt);
        st.account_note.set(None);
        st.signing_in.set(Some(SigningInState {
            provider: account.provider,
            action: AuthAction::Connect(account_id.clone(), service.clone()),
        }));
    });

    store::spawn_app(async move {
        let res = engine::engine().connect_account(account_id, service).await;
        if st.auth_attempt.get_untracked() != next_attempt {
            return;
        }
        st.signing_in.set(None);
        match res {
            Ok(acc) => {
                st.account_note
                    .set(Some((format!("{title} connected for {}.", acc.id), false)));
                store::load_accounts();
                store::load_status();
                store::load_chat_spaces();
                store::load_calendar();
            }
            Err(err) => {
                st.account_note.set(Some((err.to_string(), true)));
            }
        }
    });
}

fn stop_waiting_auth() {
    let st = ui_state();
    let next = st.auth_attempt.get_untracked().wrapping_add(1);
    batch(|| {
        st.auth_attempt.set(next);
        st.signing_in.set(None);
    });
}

fn start_rename(account: &Account) {
    let st = ui_state();
    batch(|| {
        st.confirming_remove.set(None);
        st.rename_draft.set(account.label.clone());
        st.renaming_account.set(Some(account.id.clone()));
    });
}

fn cancel_rename() {
    let st = ui_state();
    batch(|| {
        st.renaming_account.set(None);
        st.rename_draft.set(String::new());
    });
}

fn commit_rename(account_id: String) {
    let st = ui_state();
    let label = st.rename_draft.get_untracked().trim().to_owned();
    cancel_rename();
    let unchanged = store::store()
        .accounts
        .with_untracked(|rows| rows.iter().any(|a| a.id == account_id && a.label == label));
    if unchanged {
        return;
    }
    store::spawn_app(async move {
        match engine::engine().rename_account(account_id, label).await {
            Ok(_) => {
                st.account_note.set(None);
                store::load_accounts();
            }
            Err(err) => {
                st.account_note.set(Some((err.to_string(), true)));
            }
        }
    });
}

fn confirm_remove_account(account_id: String) {
    let st = ui_state();
    st.confirming_remove.set(None);
    let shown_id = account_id.clone();
    store::spawn_app(async move {
        match engine::engine().remove_account(account_id, true).await {
            Ok(()) => {
                st.account_note
                    .set(Some((format!("Removed {shown_id}."), false)));
                store::load_accounts();
                store::load_mailboxes();
                store::load_status();
                store::reload_mail_list(true);
            }
            Err(err) => {
                st.account_note.set(Some((err.to_string(), true)));
            }
        }
    });
}

fn open_full_list(kind: FullListKind) {
    let st = ui_state();
    batch(|| {
        st.list_filter.set(String::new());
        st.list_add_draft.set(String::new());
        st.full_list.set(Some(kind));
    });
}

fn close_full_list() {
    ui_state().full_list.set(None);
}

// MARK: - Device Sync (Sync Group) Actions

fn sync_cloud_url_from(status: &DeviceSyncStatus) {
    let st = ui_state();
    if st.cloud_url_focused.get_untracked() {
        return;
    }
    let saved = status.cloud.url.clone().unwrap_or_default();
    if st.cloud_url_synced.get_untracked() != saved {
        batch(|| {
            st.cloud_url_draft.set(saved.clone());
            st.cloud_url_synced.set(saved);
            st.cloud_error.set(None);
        });
    }
}

fn apply_device_sync_status(status: DeviceSyncStatus) {
    let s = store::store();
    sync_cloud_url_from(&status);
    batch(|| {
        s.device_sync.set(Some(status));
        s.device_sync_error.set(None);
    });
}

fn start_ticket_countdown(ticket: PairCode) {
    let st = ui_state();
    let expires = ticket.expires;
    let next_gen = st.ticket_gen.get_untracked().wrapping_add(1);
    batch(|| {
        st.ticket_gen.set(next_gen);
        st.sync_ticket.set(Some(ticket));
        st.ticket_copied.set(false);
        st.ticket_tick.update(|n| *n = n.wrapping_add(1));
    });
    if expires.is_some_and(|at| at > Utc::now()) {
        store::spawn_app(async move {
            loop {
                timer(Duration::from_secs(1)).await;
                let st = ui_state();
                if st.ticket_gen.get_untracked() != next_gen {
                    break;
                }
                st.ticket_tick.update(|n| *n = n.wrapping_add(1));
                if !expires.is_some_and(|at| at > Utc::now()) {
                    break;
                }
            }
        });
    }
}

fn clear_sync_ticket() {
    let st = ui_state();
    let next_gen = st.ticket_gen.get_untracked().wrapping_add(1);
    batch(|| {
        st.ticket_gen.set(next_gen);
        st.sync_ticket.set(None);
        st.ticket_copied.set(false);
    });
}

fn run_sync_action<F>(
    busy: SyncBusy,
    work: F,
    refresh_all: bool,
    after: impl FnOnce() + 'static,
) where
    F: Future<Output = Result<DeviceSyncStatus, mailstream::MailError>> + 'static,
{
    let st = ui_state();
    if st.sync_busy.get_untracked().is_some() {
        return;
    }
    batch(|| {
        st.sync_busy.set(Some(busy));
        st.sync_error.set(None);
    });
    store::spawn_app(async move {
        let res = work.await;
        let st = ui_state();
        st.sync_busy.set(None);
        match res {
            Ok(status) => {
                apply_device_sync_status(status);
                after();
                if refresh_all {
                    store::refresh_after_sync_change();
                }
            }
            Err(err) => {
                st.sync_error.set(Some(err.to_string()));
            }
        }
    });
}

fn toggle_device_sync(enable: bool) {
    let st = ui_state();
    if st.sync_busy.get_untracked().is_some() {
        return;
    }
    batch(|| {
        st.sync_confirm_reset.set(false);
        st.sync_confirm_remove.set(None);
    });
    if !enable {
        clear_sync_ticket();
    }
    run_sync_action(
        SyncBusy::Toggle,
        async move {
            if enable {
                engine::engine().sync_enable().await
            } else {
                engine::engine().sync_disable().await
            }
        },
        true,
        || {},
    );
}

fn pair_device() {
    let st = ui_state();
    if st.sync_busy.get_untracked().is_some() {
        return;
    }
    let needs_enable = store::store()
        .device_sync
        .with_untracked(|status| status.as_ref().is_none_or(|s| !s.enabled));
    batch(|| {
        st.sync_busy.set(Some(SyncBusy::Pair));
        st.sync_confirm_reset.set(false);
        st.sync_confirm_remove.set(None);
        st.sync_error.set(None);
        st.ticket_copied.set(false);
    });
    store::spawn_app(async move {
        let res: Result<(DeviceSyncStatus, SyncTicket), mailstream::MailError> = async {
            if needs_enable {
                engine::engine().sync_enable().await?;
            }
            let ticket = engine::engine().sync_pair_ticket().await?;
            let status = engine::engine().sync_status().await?;
            Ok((status, ticket))
        }
        .await;
        let st = ui_state();
        st.sync_busy.set(None);
        match res {
            Ok((status, ticket)) => {
                apply_device_sync_status(status);
                start_ticket_countdown(PairCode::from_ticket(ticket));
            }
            Err(err) => {
                st.sync_error.set(Some(err.to_string()));
            }
        }
    });
}

fn copy_sync_ticket() {
    let st = ui_state();
    let Some(code) = st
        .sync_ticket
        .with_untracked(|ticket| ticket.as_ref().map(|t| t.code.clone()))
    else {
        return;
    };
    st.ticket_copied.set(true);
    store::spawn_app(async move {
        let _ = set_clipboard_text(code).await;
        store::show_toast("Pairing code copied", None, false);
    });
}

fn join_sync() {
    let st = ui_state();
    if st.sync_busy.get_untracked().is_some() {
        return;
    }
    let ticket = st.join_draft.get_untracked().trim().to_owned();
    if ticket.is_empty() {
        st.sync_error.set(Some(
            "Paste a pairing code from another device to join its sync group.".to_owned(),
        ));
        return;
    }
    batch(|| {
        st.sync_confirm_reset.set(false);
        st.sync_confirm_remove.set(None);
    });
    run_sync_action(
        SyncBusy::Join,
        async move { engine::engine().sync_join(ticket).await },
        true,
        || {
            let st = ui_state();
            clear_sync_ticket();
            batch(|| {
                st.join_draft.set(String::new());
                st.cloud_error.set(None);
            });
            store::show_toast("Joined sync group", None, false);
        },
    );
}

fn sync_now() {
    run_sync_action(
        SyncBusy::Now,
        async { engine::engine().sync_now().await },
        true,
        || {},
    );
}

fn reset_sync_group() {
    let st = ui_state();
    if st.sync_busy.get_untracked().is_some() {
        return;
    }
    st.sync_confirm_reset.set(false);
    run_sync_action(
        SyncBusy::Reset,
        async { engine::engine().sync_reset(true).await },
        true,
        || {
            clear_sync_ticket();
            ui_state().cloud_error.set(None);
            store::show_toast("Sync group reset", None, false);
        },
    );
}

fn remove_sync_device(id: String) {
    run_sync_action(
        SyncBusy::Remove,
        async move { engine::engine().sync_remove(id).await },
        true,
        || {
            ui_state().sync_confirm_remove.set(None);
            store::show_toast("Device removed from sync group", None, false);
        },
    );
}

fn toggle_cloud_drop(enable: bool) {
    let st = ui_state();
    if st.sync_busy.get_untracked().is_some() {
        return;
    }
    let url = st.cloud_url_draft.get_untracked().trim().to_owned();
    if enable && url.is_empty() {
        st.cloud_error
            .set(Some("Enter your Cloudflare Worker's URL first.".to_owned()));
        return;
    }
    batch(|| {
        st.sync_busy.set(Some(SyncBusy::Cloud));
        st.cloud_error.set(None);
    });
    store::spawn_app(async move {
        let res = if enable {
            engine::engine().sync_cloud_enable(url).await
        } else {
            engine::engine().sync_cloud_disable().await
        };
        let st = ui_state();
        st.sync_busy.set(None);
        match res {
            Ok(status) => {
                apply_device_sync_status(status);
            }
            Err(err) => {
                st.cloud_error.set(Some(err.to_string()));
            }
        }
    });
}

fn device_sync_status_line(status: &DeviceSyncStatus) -> String {
    if !status.available {
        status
            .problem
            .as_ref()
            .map_or_else(|| "Unavailable.".to_owned(), |problem| format!("Unavailable · {problem}"))
    } else if status.enabled {
        match &status.last_sync {
            Some(at) => format!("On · Last synced {}", mailstream::message_date(Some(at.clone()))),
            None if status.devices.len() > 1 => "On · Paired".to_owned(),
            None => "On · Waiting for another device to join".to_owned(),
        }
    } else if status.paused {
        "Paused · Local changes wait until you turn sync back on.".to_owned()
    } else {
        "Off · Not connected to any relay or sync group.".to_owned()
    }
}

fn cloud_drop_status_line(status: &DeviceSyncStatus, busy: bool) -> String {
    let cloud = &status.cloud;
    let date = |at: &String| mailstream::message_date(Some(at.clone()));
    if busy {
        "Contacting the Worker…".to_owned()
    } else if !cloud.enabled {
        "Off · Changes reach another device only while both are online.".to_owned()
    } else if !status.enabled {
        "On · Waits until device sync is on again.".to_owned()
    } else {
        match (&cloud.last_upload, &cloud.last_received) {
            (Some(up), Some(down)) => {
                format!("On · Uploaded {} · Received {}", date(up), date(down))
            }
            (Some(up), None) => format!("On · Uploaded {}", date(up)),
            (None, Some(down)) => format!("On · Received {}", date(down)),
            (None, None) => "On".to_owned(),
        }
    }
}

fn pair_countdown_label(left: Option<chrono::Duration>) -> String {
    match left {
        Some(left) => format!(
            "Pairing code · expires in {}:{:02}",
            left.num_minutes(),
            left.num_seconds() % 60
        ),
        None => "Pairing code expired".to_owned(),
    }
}

fn sync_mail_summary(mail: &SyncMail) -> Option<String> {
    if mail.messages == 0 {
        return None;
    }
    let noun = if mail.messages == 1 { "message" } else { "messages" };
    if mail.gmail_units > 0 {
        Some(format!(
            "Synced {} {noun} directly from paired devices (~{} Gmail quota units saved)",
            mail.messages, mail.gmail_units
        ))
    } else {
        Some(format!(
            "Synced {} {noun} directly from paired devices",
            mail.messages
        ))
    }
}

// MARK: - Back Navigation & Root Settings View

/// Handles in-Settings back navigation (subpages, inline forms, confirmations).
/// Returns `true` when an inner layer was closed, or `false` when Settings itself should exit.
pub fn handle_back() -> bool {
    let st = ui_state();
    if st.full_list.get_untracked().is_some() {
        close_full_list();
        return true;
    }
    if st.sync_confirm_reset.get_untracked() {
        st.sync_confirm_reset.set(false);
        return true;
    }
    if st.sync_confirm_remove.get_untracked().is_some() {
        st.sync_confirm_remove.set(None);
        return true;
    }
    if st.confirming_remove.get_untracked().is_some() {
        st.confirming_remove.set(None);
        return true;
    }
    if st.renaming_account.get_untracked().is_some() {
        cancel_rename();
        return true;
    }
    if st.client_form.get_untracked().is_some() {
        cancel_client_form();
        return true;
    }
    false
}

pub fn settings_view() -> View {
    ensure_auxiliary_loaded();
    let st = ui_state();

    view()
        .flex_1()
        .min_w(px(0.0))
        .rounded(mailstream_nsh_core::layout::island_radius)
        .bg(Colors::background())
        .border(mailstream_nsh_core::layout::island_border)
        .border_color(Colors::card_border())
        .when(!mailstream_nsh_core::layout::is_mobile(), |v| v.shadow(island_shadow()))
        .overflow_hidden()
        .test_id("settings-view")
        .child(dynamic(move || match st.full_list.get() {
            Some(kind) => full_list_subpage(kind).into_element(),
            None => main_settings_page().into_element(),
        }))
}

fn main_settings_page() -> View {
    let s = store::store();
    let st = ui_state();

    view()
        .flex_1()
        .child(
            view()
                .h(px(46.0))
                .px(move || if mailstream_nsh_core::layout::is_compact() { px(12.0) } else { px(18.0) })
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .border_b_1()
                .border_color(Colors::line())
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .flex_1()
                        .min_w(px(0.0))
                        .child(dynamic(move || {
                            mailstream_nsh_core::layout::is_compact().then(|| {
                                icon_button(
                                    icons::CHEVRON_LEFT,
                                    18.0,
                                    Colors::glyph(),
                                    "Back",
                                    store::close_settings,
                                )
                                .test_id("settings-back")
                                .into_element()
                            })
                        }))
                        .child(
                            text("Settings")
                                .text_size(px(15.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(Colors::text())
                                .number_of_lines(1),
                        ),
                )
                .child(dynamic(move || {
                    if mailstream_nsh_core::layout::is_compact() {
                        icon_button(
                            icons::SIDEBAR,
                            17.0,
                            Colors::glyph(),
                            "Show Sidebar",
                            swipe::toggle_compact_drawer,
                        )
                        .test_id("settings-compact-menu")
                        .into_element()
                    } else {
                        text("Native Shell (longbridge/nsh) · Shared Mailstream Engine")
                            .text_size(px(11.5))
                            .text_color(Colors::muted())
                            .into_element()
                    }
                })),
        )
        .child(
            scroll().flex_1().child(
                view()
                    .p(move || if mailstream_nsh_core::layout::is_compact() { px(12.0) } else { px(20.0) })
                    .max_w(px(780.0))
                    .gap(move || if mailstream_nsh_core::layout::is_compact() { px(12.0) } else { px(18.0) })
                    // 1. Appearance & Runtime
                    .child(appearance_card())
                    // 2. Connected Accounts & OAuth
                    .child(accounts_card())
                    // 3. Device Sync (Sync Group)
                    .child(device_sync_card())
                    // 3. Settings issues & all categorized Engine Settings (no truncation)
                    .child(dynamic(move || {
                        let Some(settings) = s.settings.get() else {
                            return vec![
                                settings_card(
                                    "Engine Settings",
                                    "Loading settings.json from the shared engine…",
                                )
                                .into_element(),
                            ];
                        };

                        let mut out: Vec<AnyElement> = Vec::new();

                        // Settings file parse/validation warnings
                        for issue in &settings.issues {
                            out.push(error_banner(issue.clone()).into_element());
                        }

                        // Categorized sections matching GPUI/src/settings.rs
                        for (title, subtitle, prefixes) in SECTIONS {
                            let entries: Vec<SettingEntry> = settings
                                .settings
                                .iter()
                                .filter(|e| shown_key(&e.key) && in_section(&e.key, prefixes))
                                .cloned()
                                .collect();
                            let is_notifications = prefixes.contains(&"notifications.");
                            let is_ai_tagging = prefixes.contains(&"aiTagging.");
                            let is_auto_read = prefixes.contains(&"autoRead.");

                            if entries.is_empty() && !is_notifications {
                                continue;
                            }

                            let mut card = settings_card(title, subtitle);

                            if is_ai_tagging {
                                card = card.child(dynamic(move || {
                                    let problem = s.status.with(|status| {
                                        let st = status.as_ref()?;
                                        st.ai_tagging
                                            .failed
                                            .then(|| st.ai_tagging.status.clone())
                                            .flatten()
                                    });
                                    problem.map(|msg| error_banner(msg).into_element())
                                }));
                            }

                            if is_notifications {
                                card = card.child(notification_permission_row());
                            }

                            for entry in entries {
                                card = card.child(setting_row(entry));
                            }

                            if is_ai_tagging {
                                card = card.child(retag_row());
                            }

                            if is_auto_read {
                                card = card.child(auto_read_preview_block());
                            }

                            out.push(card.into_element());
                        }

                        // Any uncategorized future keys so nothing is ever dropped
                        let rest: Vec<SettingEntry> = settings
                            .settings
                            .iter()
                            .filter(|e| {
                                shown_key(&e.key)
                                    && !SECTIONS.iter().any(|(_, _, p)| in_section(&e.key, p))
                            })
                            .cloned()
                            .collect();
                        if !rest.is_empty() {
                            let mut other_card = settings_card(
                                "Other Settings",
                                "Additional settings from settings.json.",
                            );
                            for entry in rest {
                                other_card = other_card.child(setting_row(entry));
                            }
                            out.push(other_card.into_element());
                        }

                        // 4. Engine Status card
                        out.push(status_card().into_element());

                        // 5. settings.json path footer
                        out.push(
                            text(format!(
                                "Saved in {}, shared with Mailstream and `mailstream config`.",
                                settings.file
                            ))
                            .text_size(px(11.5))
                            .text_color(Colors::muted())
                            .px(px(4.0))
                            .into_element(),
                        );

                        // Keep auxiliary state subscribed gently
                        let _ = st.loaded_aux.get_untracked();

                        out
                    })),
            ),
        )
}

// MARK: - Appearance & Runtime Card

fn appearance_card() -> View {
    let s = store::store();
    let runtime_desc = match os() {
        Os::Android => "Native Android views with 120Hz animation engine.",
        Os::Ios => "Native iOS views with 120Hz display link.",
        Os::Linux => "Native Linux views with shared Mailstream engine.",
        Os::Windows => "Native Windows views with shared Mailstream engine.",
        _ => "Native macOS AppKit views with CoreText layout and 120Hz display link.",
    };
    settings_card("Appearance & Runtime", runtime_desc)
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .py(px(6.0))
                .border_t_1()
                .border_color(Colors::line())
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            text("Theme")
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(Colors::text()),
                        )
                        .child(sync_scope_badge(SyncScope::Device)),
                )
                .child(
                    view()
                        .flex_row()
                        .gap(px(4.0))
                        .p(px(3.0))
                        .rounded(px(9.0))
                        .bg(Colors::chip())
                        .child(appearance_pill("System", AppearanceChoice::System))
                        .child(appearance_pill("Light", AppearanceChoice::Light))
                        .child(appearance_pill("Dark", AppearanceChoice::Dark)),
                ),
        )
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .py(px(6.0))
                .border_t_1()
                .border_color(Colors::line())
                .child(
                    view()
                        .flex_1()
                        .min_w(px(160.0))
                        .gap(px(2.0))
                        .child(
                            view()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    text("HTML Mail Renderer")
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(Colors::text()),
                                )
                                .child(sync_scope_badge(SyncScope::Device)),
                        )
                        .child(
                            text("Blitz draws HTML in Rust for single-scroll reading; WebView uses the platform browser engine.")
                                .text_size(px(11.5))
                                .text_color(Colors::muted()),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .gap(px(4.0))
                        .p(px(3.0))
                        .rounded(px(9.0))
                        .bg(Colors::chip())
                        .child(reader_renderer_pill(ReaderRenderer::Blitz))
                        .child(reader_renderer_pill(ReaderRenderer::WebView)),
                ),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .py(px(6.0))
                .border_t_1()
                .border_color(Colors::line())
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(2.0))
                        .child(
                            view()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    text("Performance Monitor (FPS / Main / Core)")
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(Colors::text()),
                                )
                                .child(sync_scope_badge(SyncScope::Device)),
                        )
                        .child(
                            text("Shows live NSH frame time, drop rate, CPU and memory HUD.")
                                .text_size(px(11.5))
                                .text_color(Colors::muted()),
                        ),
                )
                .child(toggle_pill(
                    move || s.fps_on.get(),
                    || {
                        let next = !store::store().fps_on.get_untracked();
                        store::set_fps(next);
                        write_setting(
                            "gpui.showFrameRate".to_owned(),
                            Some(SettingValue::Flag { enabled: next }),
                        );
                    },
                )),
        )
}

// MARK: - Accounts Card

fn accounts_card() -> View {
    let s = store::store();
    let st = ui_state();

    settings_card(
        "Accounts",
        "Sign in to Google or Microsoft in your browser with your OAuth client. Connect Contacts, Chat, or Calendar per account when needed.",
    )
    .child(dynamic(move || {
        let accounts = s.accounts.get();
        let problems: HashMap<String, (String, bool)> = s.status.with(|status| {
            status
                .as_ref()
                .map(|st| {
                    st.accounts
                        .iter()
                        .filter_map(|a| Some((a.id.clone(), (a.problem.clone()?, a.needs_reauth))))
                        .collect()
                })
                .unwrap_or_default()
        });
        let renaming_id = st.renaming_account.get();
        let confirming_id = st.confirming_remove.get();
        let busy_signing = st.signing_in.get().is_some();

        if accounts.is_empty() {
            return vec![
                view()
                    .py(px(10.0))
                    .border_t_1()
                    .border_color(Colors::line())
                    .gap(px(2.0))
                    .child(
                        text("No accounts signed in.")
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(Colors::text()),
                    )
                    .child(
                        text("Sign in below to bring in mail, contacts, Google Chat, and calendar.")
                            .text_size(px(12.0))
                            .text_color(Colors::muted()),
                    )
                    .into_element(),
            ];
        }

        accounts
            .into_iter()
            .enumerate()
            .map(|(index, acc)| {
                let problem = problems.get(&acc.id).cloned();
                let is_renaming = renaming_id.as_deref() == Some(acc.id.as_str());
                let is_confirming = confirming_id.as_deref() == Some(acc.id.as_str());
                account_row(index, acc, problem, is_renaming, is_confirming, busy_signing)
                    .into_element()
            })
            .collect()
    }))
    // Add account buttons or active browser sign-in progress bar
    .child(dynamic(move || {
        if let Some(waiting) = st.signing_in.get() {
            let msg = match &waiting.action {
                AuthAction::Connect(account, service) => format!(
                    "Waiting for {} to allow {} for {account} in your browser…",
                    provider_name(waiting.provider),
                    service_title(service)
                ),
                AuthAction::Reauth(account) => format!(
                    "Waiting for {} sign-in for {account} in your browser…",
                    provider_name(waiting.provider)
                ),
                AuthAction::Add => format!(
                    "Waiting for the {} sign-in in your browser…",
                    provider_name(waiting.provider)
                ),
            };
            view()
                .pt(px(8.0))
                .border_t_1()
                .border_color(Colors::line())
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    text(msg)
                        .text_size(px(12.0))
                        .text_color(Colors::muted())
                        .flex_1(),
                )
                .child(
                    action_button("Stop Waiting", ButtonTone::Secondary, stop_waiting_auth)
                        .test_id("stop-waiting-auth"),
                )
                .into_element()
        } else {
            let form_open = st.client_form.get().is_some();
            view()
                .pt(px(8.0))
                .border_t_1()
                .border_color(Colors::line())
                .flex_row()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    action_button_disabled(
                        "Google Account…",
                        ButtonTone::Secondary,
                        form_open,
                        || open_client_form(Provider::Google),
                    )
                    .test_id("add-google-account"),
                )
                .child(
                    action_button_disabled(
                        "Microsoft Account…",
                        ButtonTone::Secondary,
                        form_open,
                        || open_client_form(Provider::Microsoft),
                    )
                    .test_id("add-microsoft-account"),
                )
                .into_element()
        }
    }))
    // Inline OAuth client configuration form
    .child(dynamic(move || {
        st.client_form
            .get()
            .map(|meta| oauth_client_form(meta).into_element())
    }))
    // Feedback note (signed in / connected / removed / error)
    .child(dynamic(move || {
        st.account_note.get().map(|(msg, is_error)| {
            text(msg)
                .text_size(px(12.0))
                .text_color(if is_error {
                    Colors::danger()
                } else {
                    Colors::success()
                })
                .pt(px(2.0))
                .into_element()
        })
    }))
}

fn account_row(
    index: usize,
    acc: Account,
    problem: Option<(String, bool)>,
    is_renaming: bool,
    is_confirming: bool,
    busy_signing: bool,
) -> View {
    let needs_reauth = problem.as_ref().is_some_and(|(_, reauth)| *reauth);
    let st = ui_state();
    let display_title = if acc.label.is_empty() {
        acc.id.clone()
    } else {
        format!("{} · {}", acc.label, acc.id)
    };
    let mut detail_parts = vec![provider_name(acc.provider).to_owned()];
    if let Some(name) = acc.name.as_ref().filter(|n| !n.is_empty()) {
        detail_parts.push(name.clone());
    }
    detail_parts.push(acc.id.clone());
    let detail = detail_parts.join(" · ");

    let id_for_rename = acc.id.clone();
    let id_for_remove = acc.id.clone();
    let id_for_confirm = acc.id.clone();
    let acc_for_rename = acc.clone();
    let acc_for_reauth = acc.clone();
    let acc_for_reauth_banner = acc.clone();

    let header_title: AnyElement = if is_renaming {
        let id_submit = id_for_rename.clone();
        view()
            .flex_1()
            .min_w(px(0.0))
            .h(px(28.0))
            .px(px(8.0))
            .rounded(px(7.0))
            .bg(Colors::background())
            .border_1()
            .border_color(Colors::accent())
            .justify_center()
            .child(
                input()
                    .h(px(24.0))
                    .text_size(px(12.5))
                    .text_color(Colors::text())
                    .placeholder_color(Colors::placeholder_hsla)
                    .placeholder(acc.id.clone())
                    .value(move || st.rename_draft.get())
                    .on_change(move |v: &str| st.rename_draft.set(v.to_owned()))
                    .on_submit(move |_: &str| commit_rename(id_submit.clone()))
                    .test_id(&format!("rename-input-{}", acc.id)),
            )
            .into_element()
    } else {
        text(display_title.clone())
            .text_size(px(13.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(Colors::text())
            .into_element()
    };

    let row_actions: AnyElement = if is_renaming {
        let id_save = id_for_rename.clone();
        view()
            .flex_row()
            .gap(px(6.0))
            .child(
                action_button("Cancel", ButtonTone::Secondary, cancel_rename)
                    .test_id(&format!("rename-cancel-{}", acc.id)),
            )
            .child(
                action_button("Save", ButtonTone::Primary, move || {
                    commit_rename(id_save.clone())
                })
                .test_id(&format!("rename-save-{}", acc.id)),
            )
            .into_element()
    } else {
        let mut actions = view().flex_row().gap(px(6.0));
        if !needs_reauth {
            actions = actions.child(
                action_button_disabled(
                    "Sign In Again",
                    ButtonTone::PlainAccent,
                    busy_signing,
                    move || reauth_account(acc_for_reauth.clone()),
                )
                .test_id(&format!("reauth-account-{}", acc.id)),
            );
        }
        actions
            .child(
                action_button("Rename", ButtonTone::PlainAccent, move || {
                    start_rename(&acc_for_rename)
                })
                .test_id(&format!("rename-account-{}", acc.id)),
            )
            .child(
                action_button_disabled(
                    "Remove…",
                    ButtonTone::PlainDanger,
                    busy_signing,
                    move || {
                        cancel_rename();
                        ui_state()
                            .confirming_remove
                            .set(Some(id_for_remove.clone()));
                    },
                )
                .test_id(&format!("remove-account-{}", acc.id)),
            )
            .into_element()
    };

    // Authorized services badges + incremental consent buttons
    let mut service_chips: Vec<AnyElement> = acc
        .services
        .iter()
        .map(|svc| {
            view()
                .px(px(7.0))
                .py(px(2.5))
                .rounded(px(6.0))
                .bg(Colors::background())
                .border_1()
                .border_color(Colors::line())
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(icon(icons::CHECK_CIRCLE, 12.0, Colors::success()))
                .child(
                    text(service_title(svc))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(Colors::text()),
                )
                .into_element()
        })
        .collect();

    for svc in &acc.connectable {
        let partly = acc.services.contains(svc);
        let label = if partly {
            format!("Allow Full {}", service_title(svc))
        } else {
            format!("Connect {}…", service_title(svc))
        };
        let acc_clone = acc.clone();
        let svc_clone = svc.clone();
        let tid = format!("connect-{}-{}", acc.id, svc);
        service_chips.push(
            action_button_disabled(label, ButtonTone::PlainAccent, busy_signing, move || {
                connect_service(acc_clone.clone(), svc_clone.clone())
            })
            .test_id(&tid)
            .into_element(),
        );
    }

    let mut row = view()
        .py(px(10.0))
        .border_t_1()
        .border_color(Colors::line())
        .gap(px(8.0))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_start()
                .justify_between()
                .gap(px(8.0))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_start()
                        .gap(px(10.0))
                        .child(
                            view()
                                .w(px(9.0))
                                .h(px(9.0))
                                .mt(px(5.0))
                                .rounded_full()
                                .bg(account_color(index))
                                .flex_shrink_0(),
                        )
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .gap(px(4.0))
                                .child(header_title)
                                .child(
                                    text(detail)
                                        .text_size(px(11.5))
                                        .text_color(Colors::muted()),
                                )
                                .child(
                                    view()
                                        .flex_row()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(5.0))
                                        .pt(px(2.0))
                                        .child(service_chips),
                                ),
                        ),
                )
                .child(row_actions),
        );

    if let Some((err, expired)) = problem {
        if expired {
            row = row.child(
                view()
                    .px(px(12.0))
                    .py(px(9.0))
                    .rounded(px(9.0))
                    .bg(Colors::danger_fill())
                    .border_1()
                    .border_color(Colors::danger().opacity(0.45))
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .test_id(&format!("reauth-banner-{}", acc.id))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(180.0))
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(icon(icons::REPORT, 14.0, Colors::danger()))
                            .child(
                                text("Sign-in expired. Sign in again to resume syncing without losing local data or settings.")
                                    .flex_1()
                                    .text_size(px(12.0))
                                    .text_color(Colors::text()),
                            ),
                    )
                    .child(
                        action_button_disabled(
                            "Sign In Again",
                            ButtonTone::Primary,
                            busy_signing,
                            move || reauth_account(acc_for_reauth_banner.clone()),
                        )
                        .test_id(&format!("reauth-account-{}", acc.id)),
                    ),
            );
        } else {
            row = row.child(error_banner(format!("Sync error: {err}")));
        }
    }

    if is_confirming {
        let remove_confirm_id = id_for_confirm.clone();
        row = row.child(
            view()
                .p(px(12.0))
                .rounded(px(9.0))
                .bg(Colors::danger_fill())
                .border_1()
                .border_color(Colors::danger())
                .gap(px(6.0))
                .child(
                    text(format!("Remove {display_title}?"))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Colors::text()),
                )
                .child(
                    text(format!(
                        "Mailstream signs out of {} and deletes its saved sign-in. Mail on the server is not affected; you can add the account again later.",
                        acc.id
                    ))
                    .text_size(px(11.5))
                    .text_color(Colors::muted()),
                )
                .child(
                    view()
                        .flex_row()
                        .justify_end()
                        .gap(px(6.0))
                        .pt(px(2.0))
                        .child(
                            action_button("Cancel", ButtonTone::Secondary, || {
                                ui_state().confirming_remove.set(None);
                            })
                            .test_id(&format!("remove-cancel-{}", acc.id)),
                        )
                        .child(
                            action_button("Remove", ButtonTone::Danger, move || {
                                confirm_remove_account(remove_confirm_id.clone());
                            })
                            .test_id(&format!("remove-confirm-{}", acc.id)),
                        ),
                ),
        );
    }

    row
}

fn oauth_client_form(meta: ClientFormMeta) -> View {
    let st = ui_state();
    let google = meta.provider == Provider::Google;
    let id_label = if google { "Client ID" } else { "Application ID" };
    let id_placeholder = if google {
        "Client ID"
    } else {
        "Application (client) ID"
    };
    let secret_placeholder = if meta.suggested.as_ref().is_some_and(|c| c.has_secret) {
        "Saved; leave empty to keep it"
    } else if google {
        "Client secret"
    } else {
        "Empty for a public client"
    };

    let mut box_view = view()
        .mt(px(4.0))
        .p(px(14.0))
        .rounded(px(10.0))
        .bg(Colors::background())
        .border_1()
        .border_color(Colors::border())
        .gap(px(8.0))
        .test_id("oauth-client-form")
        .child(
            text(match &meta.reauth_account {
                Some(acc) => format!("Sign in again as {acc}"),
                None => format!("Sign in with {}", provider_name(meta.provider)),
            })
            .text_size(px(13.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(Colors::text()),
        )
        .child(
            text(if google {
                "The client ID and secret of your Google Cloud OAuth client (type Desktop app). Mailstream then opens Google's sign-in in your browser."
            } else {
                "The application ID of your Microsoft Entra app, and its secret unless it is a public client. Mailstream then opens Microsoft's sign-in in your browser."
            })
            .text_size(px(12.0))
            .text_color(Colors::muted()),
        );

    if meta.suggested.is_some() {
        box_view = box_view.child(
            text("Filled in with the client you signed in with last; change it to use another.")
                .text_size(px(11.5))
                .text_color(Colors::muted()),
        );
    }

    let compact = mailstream_nsh_core::layout::is_compact();
    let id_input = view()
        .flex_1()
        .min_w(px(0.0))
        .h(px(30.0))
        .px(px(8.0))
        .rounded(px(7.0))
        .bg(Colors::fill())
        .border_1()
        .border_color(Colors::border())
        .justify_center()
        .child(
            input()
                .h(px(26.0))
                .text_size(px(12.5))
                .text_color(Colors::text())
                .placeholder_color(Colors::placeholder_hsla)
                .placeholder(id_placeholder)
                .value(move || st.client_id_draft.get())
                .on_change(move |v: &str| st.client_id_draft.set(v.to_owned()))
                .on_submit(move |_: &str| submit_client_form())
                .test_id("oauth-client-id"),
        );
    let secret_input = view()
        .flex_1()
        .min_w(px(0.0))
        .h(px(30.0))
        .px(px(8.0))
        .rounded(px(7.0))
        .bg(Colors::fill())
        .border_1()
        .border_color(Colors::border())
        .justify_center()
        .child(
            input()
                .h(px(26.0))
                .text_size(px(12.5))
                .text_color(Colors::text())
                .placeholder_color(Colors::placeholder_hsla)
                .placeholder(secret_placeholder)
                .masked(true)
                .value(move || st.client_secret_draft.get())
                .on_change(move |v: &str| {
                    st.client_secret_draft.set(v.to_owned())
                })
                .on_submit(move |_: &str| submit_client_form())
                .test_id("oauth-client-secret"),
        );
    let id_row = if compact {
        view()
            .gap(px(4.0))
            .child(
                text(format!("{id_label}:"))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(Colors::text()),
            )
            .child(id_input)
    } else {
        view()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .child(
                text(format!("{id_label}:"))
                    .w(px(104.0))
                    .flex_shrink_0()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(Colors::text()),
            )
            .child(id_input)
    };
    let secret_row = if compact {
        view()
            .gap(px(4.0))
            .child(
                text("Client secret:")
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(Colors::text()),
            )
            .child(secret_input)
    } else {
        view()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .child(
                text("Client secret:")
                    .w(px(104.0))
                    .flex_shrink_0()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(Colors::text()),
            )
            .child(secret_input)
    };

    box_view
        .child(id_row)
        .child(secret_row)
        .child(dynamic(move || {
            st.client_error.get().map(|err| {
                text(err)
                    .text_size(px(11.5))
                    .text_color(Colors::danger())
                    .into_element()
            })
        }))
        .child(
            view()
                .flex_row()
                .justify_end()
                .gap(px(8.0))
                .pt(px(4.0))
                .child(
                    action_button("Cancel", ButtonTone::Secondary, cancel_client_form)
                        .test_id("oauth-client-cancel"),
                )
                .child(
                    action_button(
                        "Continue in Browser",
                        ButtonTone::Primary,
                        submit_client_form,
                    )
                    .test_id("oauth-client-continue"),
                ),
        )
}

// MARK: - Device Sync (Sync Group) Card

fn device_sync_card() -> View {
    let s = store::store();
    let st = ui_state();

    effect(move || {
        if let Some(status) = s.device_sync.get() {
            sync_cloud_url_from(&status);
        }
    });

    settings_card(
        "Device sync",
        "Syncs accounts, synced settings, AI tags, archived started threads, calendar visibility, and auto-read state directly between your devices with iroh; sign-ins travel encrypted for each device. Settings marked \"This device\" stay local. Off until enabled or paired, so Mailstream does not connect to a relay on its own.",
    )
    .test_id("device-sync-card")
    // 1. Loading / Status / Master switch / This device / Paired devices
    .child(dynamic(move || {
        let Some(status) = s.device_sync.get() else {
            return vec![
                view()
                    .py(px(10.0))
                    .border_t_1()
                    .border_color(Colors::line())
                    .child(
                        text("Loading device sync…")
                            .text_size(px(12.0))
                            .text_color(Colors::muted()),
                    )
                    .into_element(),
            ];
        };

        let busy = st.sync_busy.get();
        let available = status.available;
        let interactive = available && busy.is_none();
        let grouped = status.namespace.is_some();
        let enabled = status.enabled;
        let confirming_remove = st.sync_confirm_remove.get();

        let mut rows: Vec<AnyElement> = Vec::new();

        // Problem banner (when available; unavailable already explains in the status line)
        if available
            && let Some(problem) = status.problem.as_ref()
        {
            rows.push(error_banner(problem.clone()).into_element());
        }

        // Master switch row
        let status_line = device_sync_status_line(&status);
        let mut toggle_meta = view()
            .flex_1()
            .min_w(px(0.0))
            .gap(px(2.0))
            .child(
                text("Cross-device settings sync")
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(Colors::text()),
            )
            .child(
                text(status_line)
                    .text_size(px(11.5))
                    .text_color(Colors::muted())
                    .test_id("device-sync-status"),
            );
        if let Some(mail_note) = sync_mail_summary(&status.mail) {
            toggle_meta = toggle_meta.child(
                text(mail_note)
                    .text_size(px(11.0))
                    .text_color(Colors::muted()),
            );
        }
        rows.push(
            view()
                .py(px(10.0))
                .border_t_1()
                .border_color(Colors::line())
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(toggle_meta)
                .child(
                    toggle_pill_disabled(
                        move || enabled,
                        !interactive,
                        move || toggle_device_sync(!enabled),
                    )
                    .test_id("device-sync-toggle"),
                )
                .into_element(),
        );

        // This device + Sync Now row
        let this_device = status
            .endpoint_id
            .as_ref()
            .and_then(|id| status.devices.iter().find(|d| &d.id == id));
        let this_title =
            this_device.map_or_else(|| "This device".to_owned(), |d| d.name.clone());
        let mut this_detail = match (this_device, &status.endpoint_id) {
            (Some(device), Some(id)) => {
                format!("{} · ID {}", platform_label(&device.platform), short_id(id))
            }
            (None, Some(id)) => {
                format!(
                    "{} · ID {}",
                    platform_label(std::env::consts::OS),
                    short_id(id)
                )
            }
            (_, None) => "Endpoint ID appears once device sync opens.".to_owned(),
        };
        if let Some(ns) = status.namespace.as_deref() {
            this_detail.push_str(&format!(" · Group {}", short_id(ns)));
        }
        let sync_now_label = if busy == Some(SyncBusy::Now) {
            "Syncing…"
        } else {
            "Sync Now"
        };
        let sync_now_enabled = interactive && enabled;
        rows.push(
            view()
                .py(px(10.0))
                .border_t_1()
                .border_color(Colors::line())
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(2.0))
                        .child(
                            text(this_title)
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(Colors::text())
                                .number_of_lines(1),
                        )
                        .child(
                            text(this_detail)
                                .text_size(px(11.5))
                                .text_color(Colors::muted()),
                        ),
                )
                .child(
                    action_button_disabled(
                        sync_now_label,
                        ButtonTone::Secondary,
                        !sync_now_enabled,
                        sync_now,
                    )
                    .test_id("sync-now"),
                )
                .into_element(),
        );

        // Paired devices list (when grouped)
        if grouped {
            let peers: Vec<&SyncDevice> = status
                .devices
                .iter()
                .filter(|d| Some(&d.id) != status.endpoint_id.as_ref())
                .collect();
            let mut devices_block = view()
                .py(px(10.0))
                .border_t_1()
                .border_color(Colors::line())
                .gap(px(8.0))
                .child(
                    text("Paired devices")
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Colors::muted()),
                );
            if peers.is_empty() {
                devices_block = devices_block.child(
                    text(if status.paused {
                        "Paired devices show again once you turn sync back on."
                    } else {
                        "No other devices paired yet. Create a pairing code below or paste one from another device."
                    })
                    .text_size(px(12.0))
                    .text_color(Colors::muted()),
                );
            } else {
                for peer in peers {
                    let seen = mailstream::message_date(Some(peer.last_seen.clone()));
                    let mut meta = format!(
                        "{} · ID {} · Last synced {seen}",
                        platform_label(&peer.platform),
                        short_id(&peer.id)
                    );
                    if peer.accounts {
                        meta.push_str(" · Has your accounts");
                    }
                    if let Some(version) = &peer.version {
                        meta.push_str(&format!(" · {version}"));
                    }
                    let peer_id = peer.id.clone();
                    let peer_id_btn = peer_id.clone();
                    let is_confirming = confirming_remove.as_deref() == Some(peer.id.as_str());

                    let mut peer_text = view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(2.0))
                        .child(
                            text(peer.name.clone())
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(Colors::text())
                                .number_of_lines(1),
                        )
                        .child(text(meta).text_size(px(11.5)).text_color(Colors::muted()));
                    if peer.outdated {
                        peer_text = peer_text.child(
                            text(OUTDATED_DEVICE).text_size(px(11.5)).text_color(Colors::danger()),
                        );
                    }
                    let mut peer_row = view().gap(px(8.0)).child(
                        view()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(peer_text)
                            .child(
                                action_button_disabled(
                                    "Remove…",
                                    ButtonTone::PlainDanger,
                                    !interactive,
                                    move || {
                                        let st = ui_state();
                                        batch(|| {
                                            st.sync_confirm_remove.set(Some(peer_id_btn.clone()));
                                            st.sync_confirm_reset.set(false);
                                        });
                                    },
                                )
                                .test_id(&format!("remove-sync-{peer_id}")),
                            ),
                    );

                    if is_confirming {
                        let confirm_id = peer.id.clone();
                        let removing_label = if busy == Some(SyncBusy::Remove) {
                            "Removing…"
                        } else {
                            "Remove Device"
                        };
                        peer_row = peer_row.child(
                            view()
                                .p(px(12.0))
                                .rounded(px(9.0))
                                .bg(Colors::danger_fill())
                                .border_1()
                                .border_color(Colors::danger())
                                .gap(px(6.0))
                                .child(
                                    text(format!("Remove {}?", peer.name))
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(Colors::text()),
                                )
                                .child(
                                    text("It stops syncing with your other devices, can't get mail from them and gets no new sign-ins; your other devices keep syncing. It keeps the sign-ins it already has: to cut it off, remove Mailstream's access in your Google or Microsoft account settings. You can pair it again later.")
                                        .text_size(px(11.5))
                                        .text_color(Colors::muted()),
                                )
                                .child(
                                    view()
                                        .flex_row()
                                        .justify_end()
                                        .gap(px(6.0))
                                        .pt(px(2.0))
                                        .child(
                                            action_button("Cancel", ButtonTone::Secondary, || {
                                                ui_state().sync_confirm_remove.set(None);
                                            })
                                            .test_id("remove-sync-cancel"),
                                        )
                                        .child(
                                            action_button_disabled(
                                                removing_label,
                                                ButtonTone::Danger,
                                                !interactive,
                                                move || remove_sync_device(confirm_id.clone()),
                                            )
                                            .test_id("remove-sync-confirm"),
                                        ),
                                ),
                        );
                    }

                    devices_block = devices_block.child(peer_row);
                }
            }
            rows.push(devices_block.into_element());
        }

        rows
    }))
    // 2. Cloudflare Worker fallback (mounted stably while grouped so typing never loses focus)
    .child(dynamic(move || {
        let grouped = s
            .device_sync
            .with(|status| status.as_ref().is_some_and(|st| st.namespace.is_some()));
        if !grouped {
            return None;
        }
        Some(cloud_drop_section().into_element())
    }))
    // 3. Pair another device & Join by pairing code (mounted stably once status loads)
    .child(dynamic(move || {
        let loaded = s.device_sync.with(|status| status.is_some());
        if !loaded {
            return None;
        }
        Some(pair_and_join_section().into_element())
    }))
    // 4. Reset sync group (when grouped)
    .child(dynamic(move || {
        let status = s.device_sync.get()?;
        if status.namespace.is_none() {
            return None;
        }
        let busy = st.sync_busy.get();
        let interactive = status.available && busy.is_none();
        let confirming = st.sync_confirm_reset.get();

        if confirming {
            let reset_label = if busy == Some(SyncBusy::Reset) {
                "Resetting…"
            } else {
                "Reset Sync Group"
            };
            Some(
                view()
                    .pt(px(10.0))
                    .border_t_1()
                    .border_color(Colors::line())
                    .child(
                        view()
                            .p(px(12.0))
                            .rounded(px(9.0))
                            .bg(Colors::danger_fill())
                            .border_1()
                            .border_color(Colors::danger())
                            .gap(px(6.0))
                            .child(
                                text("Reset sync group?")
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(Colors::text()),
                            )
                            .child(
                                text("Starts a new sync group carrying over your synced settings and accounts; pair every other device again. To drop just one device, remove it under Paired devices instead.")
                                    .text_size(px(11.5))
                                    .text_color(Colors::muted()),
                            )
                            .child(
                                view()
                                    .flex_row()
                                    .justify_end()
                                    .gap(px(6.0))
                                    .pt(px(2.0))
                                    .child(
                                        action_button("Cancel", ButtonTone::Secondary, || {
                                            ui_state().sync_confirm_reset.set(false);
                                        })
                                        .test_id("reset-sync-cancel"),
                                    )
                                    .child(
                                        action_button_disabled(
                                            reset_label,
                                            ButtonTone::Danger,
                                            !interactive,
                                            reset_sync_group,
                                        )
                                        .test_id("reset-sync-confirm"),
                                    ),
                            ),
                    )
                    .into_element(),
            )
        } else {
            Some(
                view()
                    .py(px(10.0))
                    .border_t_1()
                    .border_color(Colors::line())
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .gap(px(2.0))
                            .child(
                                text("Reset sync group")
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(Colors::text()),
                            )
                            .child(
                                text("Start over with a new group that every device must pair with again.")
                                    .text_size(px(11.5))
                                    .text_color(Colors::muted()),
                            ),
                    )
                    .child(
                        action_button_disabled(
                            "Reset Sync Group…",
                            ButtonTone::PlainDanger,
                            !interactive,
                            || {
                                let st = ui_state();
                                batch(|| {
                                    st.sync_confirm_reset.set(true);
                                    st.sync_confirm_remove.set(None);
                                });
                            },
                        )
                        .test_id("reset-sync"),
                    )
                    .into_element(),
            )
        }
    }))
    // 5. Device sync error feedback
    .child(dynamic(move || {
        let err = st.sync_error.get().or_else(|| s.device_sync_error.get())?;
        Some(
            text(err)
                .text_size(px(11.5))
                .text_color(Colors::danger())
                .pt(px(2.0))
                .test_id("device-sync-error")
                .into_element(),
        )
    }))
}

fn cloud_drop_section() -> View {
    let s = store::store();
    let st = ui_state();

    view()
        .py(px(10.0))
        .border_t_1()
        .border_color(Colors::line())
        .gap(px(8.0))
        .child(dynamic(move || {
            let Some(status) = s.device_sync.get() else {
                return None;
            };
            let busy = st.sync_busy.get();
            let interactive = status.available && busy.is_none();
            let on = status.cloud.enabled;
            let state_text = cloud_drop_status_line(&status, busy == Some(SyncBusy::Cloud));
            Some(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .gap(px(2.0))
                            .child(
                                text("Cloudflare fallback")
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(Colors::text()),
                            )
                            .child(
                                text(state_text)
                                    .text_size(px(11.5))
                                    .text_color(Colors::muted())
                                    .test_id("cloud-drop-status"),
                            ),
                    )
                    .child(
                        toggle_pill_disabled(
                            move || on,
                            !interactive,
                            move || toggle_cloud_drop(!on),
                        )
                        .test_id("cloud-drop-toggle"),
                    )
                    .into_element(),
            )
        }))
        .child(
            view()
                .h(px(30.0))
                .px(px(8.0))
                .rounded(px(7.0))
                .bg(Colors::background())
                .border_1()
                .border_color(move || {
                    if st.cloud_url_focused.get() {
                        Colors::accent()
                    } else {
                        Colors::border()
                    }
                })
                .justify_center()
                .child(
                    input()
                        .h(px(26.0))
                        .text_size(px(12.0))
                        .text_color(Colors::text())
                        .placeholder_color(Colors::placeholder_hsla)
                        .placeholder(
                            "Worker URL, like https://mailstream-sync-drop.<you>.workers.dev",
                        )
                        .value(move || st.cloud_url_draft.get())
                        .on_focus(move || st.cloud_url_focused.set(true))
                        .on_blur(move || st.cloud_url_focused.set(false))
                        .on_change(move |v: &str| {
                            st.cloud_url_draft.set(v.to_owned());
                            st.cloud_error.set(None);
                        })
                        .on_submit(move |_: &str| toggle_cloud_drop(true))
                        .test_id("cloud-drop-url"),
                ),
        )
        .child(
            text("Shared across this sync group: turning this on or off applies to every device in the group, and devices that join inherit it. Keeps an encrypted copy of the synced settings and accounts on a Cloudflare Worker (SyncDrop/ in the Mailstream repository), so devices that are never online at the same time still sync. The Worker sees only ciphertext under ids derived from this sync group; turning this off or resetting the group deletes stored copies. Off for new groups until turned on.")
                .text_size(px(11.5))
                .text_color(Colors::muted()),
        )
        .child(dynamic(move || {
            let problem = st.cloud_error.get().or_else(|| {
                s.device_sync
                    .with(|status| status.as_ref().and_then(|st| st.cloud.problem.clone()))
            })?;
            Some(
                text(problem)
                    .text_size(px(11.5))
                    .text_color(Colors::danger())
                    .test_id("cloud-drop-error")
                    .into_element(),
            )
        }))
}

fn pair_and_join_section() -> View {
    let s = store::store();
    let st = ui_state();

    view()
        .py(px(10.0))
        .border_t_1()
        .border_color(Colors::line())
        .gap(px(12.0))
        // Pair another device / active pairing code
        .child(dynamic(move || {
            let available = s
                .device_sync
                .with(|status| status.as_ref().is_some_and(|st| st.available));
            let busy = st.sync_busy.get();
            let interactive = available && busy.is_none();

            match st.sync_ticket.get() {
                Some(ticket) => {
                    let _ = st.ticket_tick.get();
                    let left = ticket.left_at(Utc::now());
                    let live = left.is_some();
                    let title = pair_countdown_label(left);
                    let detail = if live {
                        "Paste it on your other device and click Join, or run `mailstream sync join '<code>'` there. It works once, and this device must stay open until the other one joins. The device that joins also gets your signed-in accounts, without signing in again."
                    } else {
                        "Codes work once, for 10 minutes. Create a new one when the other device is ready."
                    };
                    let copied = st.ticket_copied.get();

                    let primary_btn = if live {
                        action_button(
                            if copied { "Copied" } else { "Copy" },
                            ButtonTone::Primary,
                            copy_sync_ticket,
                        )
                        .test_id("copy-sync-ticket")
                    } else {
                        action_button_disabled(
                            "New Code",
                            ButtonTone::Primary,
                            !interactive,
                            pair_device,
                        )
                        .test_id("new-sync-ticket")
                    };

                    view()
                        .p(px(12.0))
                        .rounded(px(9.0))
                        .bg(Colors::background())
                        .border_1()
                        .border_color(Colors::line())
                        .gap(px(8.0))
                        .test_id("sync-ticket-box")
                        .child(
                            text(title)
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(Colors::text()),
                        )
                        .child(
                            text(detail)
                                .text_size(px(11.5))
                                .text_color(Colors::muted()),
                        )
                        .child(
                            view()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    view()
                                        .flex_1()
                                        .min_w(px(180.0))
                                        .h(px(28.0))
                                        .px(px(8.0))
                                        .rounded(px(6.0))
                                        .bg(Colors::fill())
                                        .border_1()
                                        .border_color(Colors::line())
                                        .justify_center()
                                        .child(
                                            text(ticket.code)
                                                .font_family(MONO_FONT)
                                                .text_size(px(11.0))
                                                .text_color(if live {
                                                    Colors::text()
                                                } else {
                                                    Colors::muted()
                                                })
                                                .number_of_lines(1)
                                                .test_id("sync-ticket-code"),
                                        ),
                                )
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(primary_btn)
                                        .child(
                                            action_button(
                                                "Done",
                                                ButtonTone::Secondary,
                                                clear_sync_ticket,
                                            )
                                            .test_id("done-sync-ticket"),
                                        ),
                                ),
                        )
                        .into_element()
                }
                None => {
                    let pair_label = if busy == Some(SyncBusy::Pair) {
                        "Creating…"
                    } else {
                        "Pair Another Device"
                    };
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(200.0))
                                .gap(px(2.0))
                                .child(
                                    text("Pair another device")
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(Colors::text()),
                                )
                                .child(
                                    text("Creates a one-time code for your other device, valid for 10 minutes. The device that joins with it also gets your signed-in accounts.")
                                        .text_size(px(11.5))
                                        .text_color(Colors::muted()),
                                ),
                        )
                        .child(
                            action_button_disabled(
                                pair_label,
                                ButtonTone::Secondary,
                                !interactive,
                                pair_device,
                            )
                            .test_id("pair-device"),
                        )
                        .into_element()
                }
            }
        }))
        // Join an existing sync group (stable input outside dynamic so typing never blurs)
        .child(
            view()
                .gap(px(6.0))
                .child(
                    text("Or paste a pairing code from a device already in a sync group:")
                        .text_size(px(11.5))
                        .text_color(Colors::muted()),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .h(px(30.0))
                                .px(px(8.0))
                                .rounded(px(7.0))
                                .bg(Colors::background())
                                .border_1()
                                .border_color(Colors::border())
                                .justify_center()
                                .child(
                                    input()
                                        .h(px(26.0))
                                        .text_size(px(12.0))
                                        .text_color(Colors::text())
                                        .placeholder_color(Colors::placeholder_hsla)
                                        .placeholder("Paste a pairing code from another device")
                                        .value(move || st.join_draft.get())
                                        .on_change(move |v: &str| {
                                            st.join_draft.set(v.to_owned());
                                        })
                                        .on_submit(move |_: &str| join_sync())
                                        .test_id("join-sync-input"),
                                ),
                        )
                        .child(dynamic(move || {
                            let available = s
                                .device_sync
                                .with(|status| status.as_ref().is_some_and(|st| st.available));
                            let busy = st.sync_busy.get();
                            let interactive = available && busy.is_none();
                            let join_label = if busy == Some(SyncBusy::Join) {
                                "Joining…"
                            } else {
                                "Join"
                            };
                            action_button_disabled(
                                join_label,
                                ButtonTone::Secondary,
                                !interactive,
                                join_sync,
                            )
                            .test_id("join-sync-btn")
                            .into_element()
                        })),
                ),
        )
}

// MARK: - Notification Permission Row

fn notification_permission_row() -> View {
    view()
        .py(px(8.0))
        .border_t_1()
        .border_color(Colors::line())
        .child(dynamic(move || {
            let perm = notifications::permission();
            let (os_name, settings_hint) = match os() {
                Os::Android => (
                    "Android",
                    "Blocked in Android App Settings → Notifications → Mailstream NSH.",
                ),
                Os::Ios => (
                    "iOS",
                    "Blocked in iOS Settings → Notifications → Mailstream NSH.",
                ),
                Os::MacOs => (
                    "macOS",
                    "Blocked in macOS System Settings → Notifications → Mailstream NSH.",
                ),
                _ => (
                    "System",
                    "Blocked in your system notification settings for Mailstream NSH.",
                ),
            };
            let (badge_text, badge_color, desc, show_request) = match perm {
                NotificationPermission::Granted => (
                    "Allowed",
                    Colors::success(),
                    format!("{os_name} notification permission is granted."),
                    false,
                ),
                NotificationPermission::Default => (
                    "Not requested",
                    Colors::muted(),
                    format!("Allow {os_name} notifications so new mail and chat alerts can appear."),
                    true,
                ),
                NotificationPermission::Denied => (
                    "Denied",
                    Colors::danger(),
                    settings_hint.to_owned(),
                    false,
                ),
                NotificationPermission::Unavailable => (
                    "Unavailable",
                    Colors::muted(),
                    "OS notifications require running the packaged Mailstream NSH app.".to_owned(),
                    false,
                ),
            };
            let mut row = view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(2.0))
                        .child(
                            text(format!("{os_name} Notification Permission"))
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(Colors::text()),
                        )
                        .child(
                            text(desc)
                                .text_size(px(11.5))
                                .text_color(Colors::muted()),
                        ),
                );
            if show_request {
                row = row.child(
                    action_button(
                        "Allow Notifications",
                        ButtonTone::Secondary,
                        notifications::request_permission,
                    )
                    .test_id("request-notification-permission"),
                );
            } else {
                row = row.child(tag_chip(badge_text, Colors::background(), badge_color));
            }
            row.into_element()
        }))
}

// MARK: - Generic & Specialized Setting Rows

fn setting_row(entry: SettingEntry) -> View {
    if entry.key == TAGGING_DEVICES_MODE {
        return tagging_devices_row(entry);
    }
    if entry.key == LOCAL_ONLY_ACCOUNTS {
        return sync_accounts_row(entry);
    }

    let key = entry.key.clone();
    let range = entry
        .minimum
        .zip(entry.maximum)
        .map(|(lo, hi)| format!("{lo}–{hi}"));
    let key_for_reset = key.clone();
    let key_for_err = key.clone();

    let addresses_value = match &entry.value {
        SettingValue::Addresses { addresses } => Some(addresses.clone()),
        _ => None,
    };

    let control: Option<AnyElement> = match &entry.value {
        SettingValue::Flag { enabled } => {
            let current = *enabled;
            let k = key.clone();
            Some(
                toggle_pill(move || current, move || {
                    write_setting(
                        k.clone(),
                        Some(SettingValue::Flag { enabled: !current }),
                    );
                })
                .test_id(&format!("setting-toggle-{key}"))
                .into_element(),
            )
        }
        SettingValue::Text { text: current } if !entry.choices.is_empty() => {
            let choices = entry.choices.clone();
            let current = current.clone();
            let k = key.clone();
            Some(
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(4.0))
                    .child(choices.into_iter().map(move |word| {
                        let selected = word == current;
                        let k = k.clone();
                        let next = word.clone();
                        let label = choice_title(&k, &word).to_owned();
                        let tid = format!("setting-choice-{k}={word}");
                        view()
                            .px(px(9.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .cursor(Cursor::Pointer)
                            .bg(if selected {
                                Colors::accent()
                            } else {
                                Colors::background()
                            })
                            .border_1()
                            .border_color(if selected {
                                Colors::accent()
                            } else {
                                Colors::line()
                            })
                            .test_id(&tid)
                            .on_press(move || {
                                if !selected {
                                    write_setting(
                                        k.clone(),
                                        Some(SettingValue::Text { text: next.clone() }),
                                    );
                                }
                            })
                            .child(
                                text(label)
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if selected {
                                        Colors::on_accent()
                                    } else {
                                        Colors::text()
                                    }),
                            )
                    }))
                    .into_element(),
            )
        }
        SettingValue::Number { value } => {
            let suffix = key.ends_with("Seconds").then_some("s");
            Some(setting_text_field(key.clone(), value.to_string(), 110.0, "", suffix))
        }
        SettingValue::Text { text: current } => {
            let placeholder = if key == "aiTagging.ompPath" {
                "From the login shell's PATH"
            } else {
                ""
            };
            Some(setting_text_field(
                key.clone(),
                current.clone(),
                220.0,
                placeholder,
                None,
            ))
        }
        SettingValue::Addresses { .. } => None,
        SettingValue::Strings { values } => {
            let summary = if values.is_empty() {
                "None".to_owned()
            } else {
                values.join(", ")
            };
            Some(tag_chip(summary, Colors::background(), Colors::muted()).into_element())
        }
    };

    let reset_btn = entry.changed.then(move || {
        let tid = format!("setting-reset-{key_for_reset}");
        action_button("Reset", ButtonTone::PlainAccent, move || {
            write_setting(key_for_reset.clone(), None);
        })
        .test_id(&tid)
    });

    let stack_control = mailstream_nsh_core::layout::is_compact()
        && !matches!(entry.value, SettingValue::Flag { .. })
        && (control.is_some() || reset_btn.is_some());
    let header = if stack_control {
        let mut ctrl_row = view()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0));
        if let Some(ctrl) = control {
            ctrl_row = ctrl_row.child(ctrl);
        }
        if let Some(reset) = reset_btn {
            ctrl_row = ctrl_row.child(reset);
        }
        view()
            .gap(px(8.0))
            .child(setting_label(&entry, range))
            .child(ctrl_row)
    } else {
        let mut row = view()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(setting_label(&entry, range));
        if let Some(ctrl) = control {
            row = row.child(ctrl);
        }
        if let Some(reset) = reset_btn {
            row = row.child(reset);
        }
        row
    };

    let mut row = view()
        .py(px(10.0))
        .border_t_1()
        .border_color(Colors::line())
        .gap(px(6.0))
        .child(header);
    if let Some(addresses) = addresses_value {
        row = row.child(addresses_editor(key, addresses));
    }

    row.child(field_error_line(key_for_err))
}

fn sync_scope_label(scope: SyncScope) -> &'static str {
    if scope.is_synced() {
        "Synced across devices"
    } else {
        "This device"
    }
}

fn sync_scope_badge(scope: SyncScope) -> View {
    let (bg, fg, tid) = if scope.is_synced() {
        (Colors::accent_soft(), Colors::accent(), "setting-scope-synced")
    } else {
        (Colors::chip(), Colors::muted(), "setting-scope-device")
    };
    tag_chip(sync_scope_label(scope), bg, fg).test_id(tid)
}

fn setting_label(entry: &SettingEntry, range: Option<String>) -> View {
    let meta_key = match range {
        Some(r) => format!("{} · {r}", entry.key),
        None => entry.key.clone(),
    };
    view()
        .flex_1()
        .min_w(px(0.0))
        .gap(px(2.0))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    text(setting_title(&entry.key).to_owned())
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(Colors::text()),
                )
                .child(sync_scope_badge(entry.sync_scope)),
        )
        .child(
            text(entry.summary.clone())
                .text_size(px(11.5))
                .text_color(Colors::muted()),
        )
        .child(
            text(meta_key)
                .text_size(px(10.5))
                .text_color(Colors::faint()),
        )
}

fn setting_text_field(
    key: String,
    engine_value: String,
    width: f32,
    placeholder: &'static str,
    suffix: Option<&'static str>,
) -> AnyElement {
    let st = ui_state();
    let k_val = key.clone();
    let k_chg = key.clone();
    let k_sub = key.clone();
    let k_foc = key.clone();
    let k_blur = key.clone();
    let tid = format!("setting-input-{key}");

    let mut box_row = view()
        .w(px(width))
        .max_w(relative(1.0))
        .h(px(28.0))
        .px(px(8.0))
        .rounded(px(7.0))
        .bg(Colors::background())
        .border_1()
        .border_color(Colors::border())
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .flex_shrink_0()
        .child(
            input()
                .flex_1()
                .min_w(px(0.0))
                .h(px(24.0))
                .text_size(px(12.0))
                .text_color(Colors::text())
                .placeholder_color(Colors::placeholder_hsla)
                .placeholder(placeholder)
                .value(move || {
                    st.draft_values
                        .with(|m| m.get(&k_val).cloned())
                        .unwrap_or_else(|| engine_value.clone())
                })
                .on_focus(move || {
                    st.focused_key.set(Some(k_foc.clone()));
                })
                .on_change(move |v: &str| {
                    let v = v.to_owned();
                    let k = k_chg.clone();
                    st.draft_values.update(|m| {
                        m.insert(k, v);
                    });
                })
                .on_submit(move |_: &str| {
                    commit_number_or_text(k_sub.clone());
                })
                .on_blur(move || {
                    if st.focused_key.get_untracked().as_deref() == Some(k_blur.as_str()) {
                        st.focused_key.set(None);
                    }
                    commit_number_or_text(k_blur.clone());
                })
                .test_id(&tid),
        );

    if let Some(sfx) = suffix {
        box_row = box_row.child(
            text(sfx)
                .text_size(px(11.5))
                .text_color(Colors::muted()),
        );
    }

    box_row.into_element()
}

fn addresses_editor(key: String, addresses: Vec<String>) -> View {
    let st = ui_state();
    let total = addresses.len();
    let shown_count = total.min(PREVIEW_LIMIT);
    let hidden = total.saturating_sub(shown_count);
    let shown = &addresses[..shown_count];

    let mut container = view().pt(px(4.0)).gap(px(8.0));

    if !shown.is_empty() {
        let chips: Vec<AnyElement> = shown
            .iter()
            .map(|addr| {
                let remaining: Vec<String> = addresses
                    .iter()
                    .filter(|a| *a != addr)
                    .cloned()
                    .collect();
                let k = key.clone();
                let addr_label = addr.clone();
                let tid = format!("remove-address-{key}-{addr}");
                view()
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .bg(Colors::background())
                    .border_1()
                    .border_color(Colors::line())
                    .flex_row()
                    .items_center()
                    .gap(px(5.0))
                    .child(
                        text(addr_label)
                            .text_size(px(11.5))
                            .text_color(Colors::text()),
                    )
                    .child(
                        view()
                            .w(px(16.0))
                            .h(px(16.0))
                            .rounded(px(4.0))
                            .items_center()
                            .justify_center()
                            .cursor(Cursor::Pointer)
                            .hover(|s| s.bg(Colors::hover()))
                            .test_id(&tid)
                            .on_press(move || {
                                write_setting(
                                    k.clone(),
                                    Some(SettingValue::Addresses {
                                        addresses: remaining.clone(),
                                    }),
                                );
                            })
                            .child(icon(icons::CLOSE, 11.0, Colors::muted())),
                    )
                    .into_element()
            })
            .collect();
        container = container.child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(chips),
        );
    }

    if hidden > 0 {
        let open_key = key.clone();
        container = container.child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    text(format!("Showing {shown_count} of {total} (+{hidden} more)"))
                        .text_size(px(11.5))
                        .text_color(Colors::muted()),
                )
                .child(
                    action_button(
                        format!("View All ({total})"),
                        ButtonTone::Secondary,
                        move || open_full_list(FullListKind::Addresses { key: open_key.clone() }),
                    )
                    .test_id(&format!("view-all-{key}")),
                ),
        );
    }

    let k_val = key.clone();
    let k_chg = key.clone();
    let k_sub = key.clone();
    let k_btn = key.clone();

    container.child(
        view()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .max_w(px(260.0))
                    .h(px(28.0))
                    .px(px(8.0))
                    .rounded(px(7.0))
                    .bg(Colors::background())
                    .border_1()
                    .border_color(Colors::border())
                    .justify_center()
                    .child(
                        input()
                            .h(px(24.0))
                            .text_size(px(12.0))
                            .text_color(Colors::text())
                            .placeholder_color(Colors::placeholder_hsla)
                            .placeholder("Add address (comma-separated)")
                            .value(move || {
                                st.add_address_drafts
                                    .with(|m| m.get(&k_val).cloned())
                                    .unwrap_or_default()
                            })
                            .on_change(move |v: &str| {
                                let k = k_chg.clone();
                                let v = v.to_owned();
                                st.add_address_drafts.update(|m| {
                                    m.insert(k, v);
                                });
                            })
                            .on_submit(move |v: &str| {
                                let k = k_sub.clone();
                                let raw = v.to_owned();
                                st.add_address_drafts.update(|m| {
                                    m.remove(&k);
                                });
                                add_addresses_to(k, raw);
                            })
                            .test_id(&format!("add-address-input-{key}")),
                    ),
            )
            .child(
                action_button("Add", ButtonTone::Secondary, move || {
                    let k = k_btn.clone();
                    let raw = st
                        .add_address_drafts
                        .with_untracked(|m| m.get(&k).cloned())
                        .unwrap_or_default();
                    st.add_address_drafts.update(|m| {
                        m.remove(&k);
                    });
                    add_addresses_to(k, raw);
                })
                .test_id(&format!("add-address-btn-{key}")),
            ),
    )
}

// MARK: - AI Tagging Specialized Rows

fn sync_accounts_row(entry: SettingEntry) -> View {
    let local_only: Vec<String> = match &entry.value {
        SettingValue::Addresses { addresses } => addresses.clone(),
        _ => Vec::new(),
    };
    let s = store::store();

    let mut rows: Vec<(String, String)> = s.accounts.with_untracked(|accounts| {
        accounts
            .iter()
            .filter(|a| a.services.iter().any(|svc| svc == "mail"))
            .map(|a| {
                let what = if a.provider == Provider::Google {
                    "Gmail labels"
                } else {
                    "Outlook categories"
                };
                let title = if a.label.is_empty() {
                    a.id.clone()
                } else {
                    a.label.clone()
                };
                (a.id.to_lowercase(), format!("{title} · {what}"))
            })
            .collect()
    });
    for addr in &local_only {
        if !rows.iter().any(|(a, _)| a == addr) {
            rows.push((addr.clone(), format!("{addr} · not signed in")));
        }
    }

    let mut container = view()
        .py(px(10.0))
        .border_t_1()
        .border_color(Colors::line())
        .gap(px(6.0))
        .child(setting_label(&entry, None));

    if rows.is_empty() {
        container = container.child(
            text("Sign in to a Gmail or Outlook account to sync its tags.")
                .text_size(px(11.5))
                .text_color(Colors::muted()),
        );
    } else {
        for (addr, label) in rows {
            let is_synced = !local_only.contains(&addr);
            let next: Vec<String> = if is_synced {
                local_only
                    .iter()
                    .cloned()
                    .chain([addr.clone()])
                    .collect()
            } else {
                local_only
                    .iter()
                    .filter(|a| **a != addr)
                    .cloned()
                    .collect()
            };
            container = container.child(
                view()
                    .pt(px(4.0))
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        text(label)
                            .text_size(px(12.0))
                            .text_color(Colors::text()),
                    )
                    .child(toggle_pill(move || is_synced, move || {
                        write_setting(
                            LOCAL_ONLY_ACCOUNTS.to_owned(),
                            Some(SettingValue::Addresses {
                                addresses: next.clone(),
                            }),
                        );
                    })),
            );
        }
    }

    container.child(field_error_line(LOCAL_ONLY_ACCOUNTS.to_owned()))
}

fn tagging_devices_row(entry: SettingEntry) -> View {
    let mode = match &entry.value {
        SettingValue::Text { text } => text.clone(),
        _ => "selected".to_owned(),
    };
    let choices = entry.choices.clone();
    let mode_for_buttons = mode.clone();
    let changed = entry.changed;

    let mode_buttons = view()
        .flex_row()
        .flex_wrap()
        .gap(px(4.0))
        .child(choices.into_iter().map(move |word| {
            let chosen = word == mode_for_buttons;
            let next = word.clone();
            let label = choice_title(TAGGING_DEVICES_MODE, &word).to_owned();
            view()
                .px(px(9.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .cursor(Cursor::Pointer)
                .bg(if chosen {
                    Colors::accent()
                } else {
                    Colors::background()
                })
                .border_1()
                .border_color(if chosen {
                    Colors::accent()
                } else {
                    Colors::line()
                })
                .test_id(&format!("setting-choice-{TAGGING_DEVICES_MODE}={word}"))
                .on_press(move || {
                    if !chosen {
                        write_setting(
                            TAGGING_DEVICES_MODE.to_owned(),
                            Some(SettingValue::Text { text: next.clone() }),
                        );
                    }
                })
                .child(
                    text(label)
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if chosen {
                            Colors::on_accent()
                        } else {
                            Colors::text()
                        }),
                )
        }));

    let header = if mailstream_nsh_core::layout::is_compact() {
        let mut ctrl_row = view()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .child(mode_buttons);
        if changed {
            ctrl_row = ctrl_row.child(action_button("Reset", ButtonTone::PlainAccent, || {
                write_setting(TAGGING_DEVICES_MODE.to_owned(), None);
            }));
        }
        view()
            .gap(px(8.0))
            .child(setting_label(&entry, None))
            .child(ctrl_row)
    } else {
        let mut row = view()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(setting_label(&entry, None))
            .child(mode_buttons);
        if changed {
            row = row.child(action_button("Reset", ButtonTone::PlainAccent, || {
                write_setting(TAGGING_DEVICES_MODE.to_owned(), None);
            }));
        }
        row
    };
    let mut row = view()
        .py(px(10.0))
        .border_t_1()
        .border_color(Colors::line())
        .gap(px(6.0))
        .child(header);

    if mode == "selected" {
        let s = store::store();
        row = row.child(dynamic(move || {
            let selected: Vec<String> = store::setting_entry(TAGGING_DEVICES)
                .and_then(|e| match e.value {
                    SettingValue::Strings { values } => Some(values),
                    _ => None,
                })
                .unwrap_or_default();
            let status = s.device_sync.get();
            let me = status.as_ref().and_then(|s| s.endpoint_id.as_deref());
            let mut rows: Vec<(String, String)> = Vec::new();

            if let Some(status) = status.as_ref() {
                let mut known: Vec<&SyncDevice> = status.devices.iter().collect();
                known.sort_by(|a, b| {
                    let a_me = me.is_some_and(|id| id.eq_ignore_ascii_case(&a.id));
                    let b_me = me.is_some_and(|id| id.eq_ignore_ascii_case(&b.id));
                    b_me.cmp(&a_me)
                        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                        .then_with(|| a.id.cmp(&b.id))
                });
                for device in known {
                    let id = device.id.to_lowercase();
                    let is_me = me.is_some_and(|m| m.eq_ignore_ascii_case(&id));
                    let label = if is_me {
                        format!(
                            "{} (This device) · {}",
                            device.name,
                            platform_label(&device.platform)
                        )
                    } else {
                        format!("{} · {}", device.name, platform_label(&device.platform))
                    };
                    rows.push((id, label));
                }
            }
            if let Some(my_id) = me {
                let my_lower = my_id.to_lowercase();
                if !rows.iter().any(|(id, _)| *id == my_lower) {
                    rows.push((
                        my_lower,
                        format!(
                            "This device · {} · ID {}",
                            platform_label(std::env::consts::OS),
                            short_id(my_id)
                        ),
                    ));
                }
            }
            for saved in &selected {
                let lower = saved.to_lowercase();
                if !rows.iter().any(|(id, _)| *id == lower) {
                    rows.push((
                        lower,
                        format!("Device {} · not in current sync list", short_id(saved)),
                    ));
                }
            }

            let mut list = view().pt(px(4.0)).gap(px(5.0));
            for (id, label) in rows {
                let is_on = selected.iter().any(|s| s.eq_ignore_ascii_case(&id));
                let next: Vec<String> = if is_on {
                    selected
                        .iter()
                        .filter(|s| !s.eq_ignore_ascii_case(&id))
                        .cloned()
                        .collect()
                } else {
                    selected.iter().cloned().chain([id.clone()]).collect()
                };
                list = list.child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            text(label)
                                .text_size(px(12.0))
                                .text_color(Colors::text()),
                        )
                        .child(toggle_pill(move || is_on, move || {
                            write_setting(
                                TAGGING_DEVICES.to_owned(),
                                Some(SettingValue::Strings {
                                    values: next.clone(),
                                }),
                            );
                        })),
                );
            }
            if selected.is_empty() {
                list = list.child(
                    text("No devices selected. Automatic AI tagging is paused on all devices; existing and server tags still display and sync.")
                        .text_size(px(11.5))
                        .text_color(Colors::muted()),
                );
            }
            if let Some(hint) = status.as_ref().and_then(|st| {
                if st.enabled {
                    None
                } else if st.paused {
                    Some("Device sync is paused — turn it on above to see all paired devices.")
                } else {
                    Some("Enable Device sync above to see and pick your paired devices.")
                }
            }) {
                list = list.child(
                    text(hint)
                        .text_size(px(11.5))
                        .text_color(Colors::muted()),
                );
            }
            list.into_element()
        }));
    }

    row.child(field_error_line(TAGGING_DEVICES_MODE.to_owned()))
}

fn retag_row() -> View {
    let s = store::store();
    let st = ui_state();

    view()
        .py(px(10.0))
        .border_t_1()
        .border_color(Colors::line())
        .child(dynamic(move || {
            let ai_on = store::setting_entry(AI_TAGGING)
                .is_some_and(|e| matches!(e.value, SettingValue::Flag { enabled: true }));
            let active_here = s
                .status
                .with(|status| status.as_ref().is_none_or(|st| st.ai_tagging.active_here));
            let started = st.retag_started.get();
            let disabled = !ai_on || !active_here || started;
            let note = if started {
                "Re-tagging started."
            } else if ai_on && !active_here {
                "This device is not selected for AI tagging. Run Re-tag on a selected tagging device."
            } else {
                "Tag every conversation again, replacing the tags the model gave before."
            };

            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    text(note)
                        .text_size(px(11.5))
                        .text_color(Colors::muted())
                        .flex_1(),
                )
                .child(
                    action_button_disabled(
                        "Re-tag All Conversations",
                        ButtonTone::Secondary,
                        disabled,
                        trigger_retag,
                    )
                    .test_id("retag-all-btn"),
                )
                .into_element()
        }))
}

// MARK: - Auto-Read Log Preview

fn auto_read_preview_block() -> impl IntoElement {
    let st = ui_state();
    dynamic(move || {
        let log = st.auto_read_log.get()?;
        let enabled = store::setting_entry(AUTO_READ)
            .is_some_and(|e| matches!(e.value, SettingValue::Flag { enabled: true }));
        if log.entries.is_empty() && !enabled {
            return None;
        }
        let days = store::setting_entry(AUTO_READ_DAYS)
            .and_then(|e| match e.value {
                SettingValue::Number { value } => Some(value),
                _ => None,
            })
            .unwrap_or(log.days);
        let count = log.entries.len();
        let shown_count = count.min(PREVIEW_LIMIT);
        let hidden = count.saturating_sub(shown_count);
        let summary = if count == 0 {
            format!(
                "Nothing yet. Unread notifications and newsletters older than {days} days show here once marked read."
            )
        } else {
            format!(
                "{count} conversation{}. Marking one unread keeps auto-read away from it until new mail arrives.",
                if count == 1 { "" } else { "s" }
            )
        };
        let all_ids: Vec<String> = log.entries.iter().map(|e| e.id.clone()).collect();

        let mut block = view()
            .pt(px(10.0))
            .border_t_1()
            .border_color(Colors::line())
            .gap(px(8.0))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .gap(px(2.0))
                            .child(
                                text("Recently marked read")
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(Colors::text()),
                            )
                            .child(
                                text(summary)
                                    .text_size(px(11.5))
                                    .text_color(Colors::muted()),
                            ),
                    )
                    .when(count > 0, |v| {
                        v.child(action_button(
                            "Mark All Unread",
                            ButtonTone::Secondary,
                            move || undo_auto_read(all_ids.clone()),
                        ))
                    }),
            )
            .child(field_error_line(AUTO_READ_LOG_ERR.to_owned()));

        for entry in log.entries.iter().take(shown_count) {
            block = block.child(auto_read_entry_row(entry));
        }

        if hidden > 0 {
            block = block.child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .pt(px(4.0))
                    .child(
                        text(format!("Showing {shown_count} latest of {count}"))
                            .text_size(px(11.5))
                            .text_color(Colors::muted()),
                    )
                    .child(
                        action_button(
                            format!("View All ({count})"),
                            ButtonTone::Secondary,
                            || open_full_list(FullListKind::AutoRead),
                        )
                        .test_id("auto-read-view-all"),
                    ),
            );
        }

        Some(block.into_element())
    })
}

fn auto_read_entry_row(entry: &AutoReadEntry) -> View {
    let sender = if entry.sender.is_empty() {
        "(Unknown sender)".to_owned()
    } else {
        entry.sender.clone()
    };
    let subject = entry.subject.clone();
    let detail = format_auto_read_detail(entry);
    let id = entry.id.clone();

    view()
        .py(px(6.0))
        .px(px(10.0))
        .rounded(px(8.0))
        .bg(Colors::background())
        .border_1()
        .border_color(Colors::line())
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.0))
                .child(
                    view()
                        .flex_row()
                        .gap(px(8.0))
                        .child(
                            text(sender)
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(Colors::text())
                                .number_of_lines(1),
                        )
                        .child(
                            text(subject)
                                .text_size(px(12.0))
                                .text_color(Colors::text())
                                .number_of_lines(1)
                                .flex_1(),
                        ),
                )
                .child(
                    text(detail)
                        .text_size(px(11.0))
                        .text_color(Colors::muted())
                        .number_of_lines(1),
                ),
        )
        .child(icon_button(
            icons::MARK_UNREAD,
            15.0,
            Colors::glyph(),
            "Mark Unread",
            move || undo_auto_read(vec![id.clone()]),
        ))
}

// MARK: - Searchable Full-List Sub-Page (`GPUI/src/settings_list.rs` parity)

fn full_list_subpage(kind: FullListKind) -> View {
    let st = ui_state();
    let title = match &kind {
        FullListKind::AutoRead => "Recently marked read".to_owned(),
        FullListKind::Addresses { key } => setting_title(key).to_owned(),
    };
    let filter_placeholder = match &kind {
        FullListKind::AutoRead => "Filter by sender, subject, or reason…",
        FullListKind::Addresses { .. } => "Filter addresses…",
    };

    let mut page = view()
        .flex_1()
        .child(
            view()
                .h(px(46.0))
                .px(px(14.0))
                .flex_row()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(Colors::line())
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            icon_button(
                                icons::CHEVRON_LEFT,
                                18.0,
                                Colors::glyph(),
                                "Back to Settings",
                                close_full_list,
                            )
                            .test_id("settings-list-back"),
                        )
                        .child(
                            text(title)
                                .text_size(px(15.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(Colors::text()),
                        ),
                ),
        )
        // Static filter input (outside dynamic list so typing preserves focus)
        .child(
            view()
                .px(px(18.0))
                .py(px(10.0))
                .border_b_1()
                .border_color(Colors::line())
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    view()
                        .flex_1()
                        .h(px(30.0))
                        .px(px(10.0))
                        .rounded(px(8.0))
                        .bg(Colors::fill())
                        .border_1()
                        .border_color(Colors::border())
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(icon(icons::SEARCH, 14.0, Colors::muted()))
                        .child(
                            input()
                                .flex_1()
                                .h(px(26.0))
                                .text_size(px(12.5))
                                .text_color(Colors::text())
                                .placeholder_color(Colors::placeholder_hsla)
                                .placeholder(filter_placeholder)
                                .value(move || st.list_filter.get())
                                .on_change(move |v: &str| st.list_filter.set(v.to_owned()))
                                .test_id("settings-list-filter"),
                        ),
                ),
        );

    if let FullListKind::Addresses { key } = &kind {
        let k_sub = key.clone();
        let k_btn = key.clone();
        page = page.child(
            view()
                .px(px(18.0))
                .py(px(8.0))
                .border_b_1()
                .border_color(Colors::line())
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    view()
                        .flex_1()
                        .h(px(30.0))
                        .px(px(10.0))
                        .rounded(px(8.0))
                        .bg(Colors::fill())
                        .border_1()
                        .border_color(Colors::border())
                        .justify_center()
                        .child(
                            input()
                                .h(px(26.0))
                                .text_size(px(12.5))
                                .text_color(Colors::text())
                                .placeholder_color(Colors::placeholder_hsla)
                                .placeholder("Add address (comma-separated)")
                                .value(move || st.list_add_draft.get())
                                .on_change(move |v: &str| st.list_add_draft.set(v.to_owned()))
                                .on_submit(move |v: &str| {
                                    let raw = v.to_owned();
                                    st.list_add_draft.set(String::new());
                                    add_addresses_to(k_sub.clone(), raw);
                                })
                                .test_id("settings-list-add-input"),
                        ),
                )
                .child(
                    action_button("Add", ButtonTone::Primary, move || {
                        let raw = st.list_add_draft.get_untracked();
                        st.list_add_draft.set(String::new());
                        add_addresses_to(k_btn.clone(), raw);
                    })
                    .test_id("settings-list-add-btn"),
                ),
        );
    }

    page.child(
        scroll().flex_1().child(
            view()
                .p(px(18.0))
                .gap(px(8.0))
                .child(dynamic(move || {
                    let needle = st.list_filter.get().trim().to_lowercase();
                    match &kind {
                        FullListKind::AutoRead => {
                            let Some(log) = st.auto_read_log.get() else {
                                return vec![
                                    text("Loading…")
                                        .text_size(px(12.5))
                                        .text_color(Colors::muted())
                                        .into_element(),
                                ];
                            };
                            let filtered: Vec<&AutoReadEntry> = log
                                .entries
                                .iter()
                                .filter(|e| {
                                    needle.is_empty()
                                        || e.sender.to_lowercase().contains(&needle)
                                        || e.subject.to_lowercase().contains(&needle)
                                })
                                .collect();
                            if filtered.is_empty() {
                                return vec![
                                    text("No matching auto-read conversations.")
                                        .text_size(px(12.5))
                                        .text_color(Colors::muted())
                                        .into_element(),
                                ];
                            }
                            filtered
                                .into_iter()
                                .map(|entry| auto_read_entry_row(entry).into_element())
                                .collect()
                        }
                        FullListKind::Addresses { key } => {
                            let addresses: Vec<String> = store::setting_entry(key)
                                .and_then(|e| match e.value {
                                    SettingValue::Addresses { addresses } => Some(addresses),
                                    _ => None,
                                })
                                .unwrap_or_default();
                            let filtered: Vec<String> = addresses
                                .iter()
                                .filter(|a| {
                                    needle.is_empty() || a.to_lowercase().contains(&needle)
                                })
                                .cloned()
                                .collect();
                            if filtered.is_empty() {
                                return vec![
                                    text("No matching addresses.")
                                        .text_size(px(12.5))
                                        .text_color(Colors::muted())
                                        .into_element(),
                                ];
                            }
                            filtered
                                .into_iter()
                                .map(|addr| {
                                    let remaining: Vec<String> = addresses
                                        .iter()
                                        .filter(|a| *a != &addr)
                                        .cloned()
                                        .collect();
                                    let k = key.clone();
                                    view()
                                        .px(px(12.0))
                                        .py(px(8.0))
                                        .rounded(px(8.0))
                                        .bg(Colors::fill())
                                        .border_1()
                                        .border_color(Colors::line())
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            text(addr)
                                                .text_size(px(12.5))
                                                .text_color(Colors::text()),
                                        )
                                        .child(action_button(
                                            "Remove",
                                            ButtonTone::PlainDanger,
                                            move || {
                                                write_setting(
                                                    k.clone(),
                                                    Some(SettingValue::Addresses {
                                                        addresses: remaining.clone(),
                                                    }),
                                                );
                                            },
                                        ))
                                        .into_element()
                                })
                                .collect()
                        }
                    }
                })),
        ),
    )
}

// MARK: - Engine Status Card

fn status_card() -> View {
    let s = store::store();
    settings_card("Status", "Live engine version, sync health, and AI tagger state.").child(
        dynamic(move || {
            let Some(status) = s.status.get() else {
                return vec![
                    text("Loading engine status…")
                        .text_size(px(12.0))
                        .text_color(Colors::muted())
                        .into_element(),
                ];
            };
            let refreshed = if status.sync.loading {
                "Refreshing now".to_owned()
            } else {
                status
                    .sync
                    .last_refresh
                    .as_deref()
                    .map(|at| mailstream::message_date(Some(at.to_owned())))
                    .unwrap_or_else(|| "Not yet".to_owned())
            };
            let tagging = match &status.ai_tagging {
                TaggingStatus { enabled: false, .. } => "Off".to_owned(),
                TaggingStatus {
                    active_here: false, ..
                } => "Synced only (tagged by selected devices)".to_owned(),
                TaggingStatus { status: None, .. } => "On".to_owned(),
                TaggingStatus {
                    status: Some(line), ..
                } => line.clone(),
            };
            let mut rows = vec![
                ("Version", status.version.clone(), false),
                ("Last refresh", refreshed, false),
                (
                    "Push",
                    if status.sync.push_connected {
                        "Connected"
                    } else {
                        "Not connected"
                    }
                    .to_owned(),
                    false,
                ),
                ("AI tagging", tagging, false),
            ];
            if let Some(err) = status.sync.last_error {
                rows.push(("Sync error", err, true));
            }
            rows.into_iter()
                .map(|(label, value, is_err)| {
                    view()
                        .py(px(7.0))
                        .border_t_1()
                        .border_color(Colors::line())
                        .flex_row()
                        .items_center()
                        .gap(px(12.0))
                        .child(
                            text(label)
                                .w(px(96.0))
                                .flex_shrink_0()
                                .text_size(px(12.0))
                                .text_color(Colors::muted()),
                        )
                        .child(
                            text(value)
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(px(12.5))
                                .text_color(if is_err {
                                    Colors::danger()
                                } else {
                                    Colors::text()
                                }),
                        )
                        .into_element()
                })
                .collect()
        }),
    )
}

// MARK: - Shared UI Primitives

fn settings_card(title: &'static str, subtitle: &'static str) -> View {
    view()
        .p(move || if mailstream_nsh_core::layout::is_compact() { px(12.0) } else { px(16.0) })
        .rounded(px(12.0))
        .bg(Colors::fill())
        .border_1()
        .border_color(Colors::line())
        .gap(px(6.0))
        .child(
            view()
                .gap(px(2.0))
                .pb(px(2.0))
                .child(
                    text(title)
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Colors::text()),
                )
                .child(
                    text(subtitle)
                        .text_size(px(12.0))
                        .text_color(Colors::muted()),
                ),
        )
}

fn error_banner(msg: String) -> View {
    view()
        .px(px(12.0))
        .py(px(8.0))
        .rounded(px(8.0))
        .bg(Colors::danger_fill())
        .border_1()
        .border_color(Colors::danger())
        .child(
            text(msg)
                .text_size(px(12.0))
                .text_color(Colors::danger()),
        )
}

fn field_error_line(key: String) -> impl IntoElement {
    let st = ui_state();
    dynamic(move || {
        let err = st.field_errors.with(|m| m.get(&key).cloned())?;
        Some(
            text(err)
                .text_size(px(11.5))
                .text_color(Colors::danger())
                .into_element(),
        )
    })
}

fn appearance_pill(label: &'static str, choice: AppearanceChoice) -> View {
    let s = store::store();
    view()
        .h(px(26.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .items_center()
        .justify_center()
        .cursor(Cursor::Pointer)
        .bg(move || {
            if s.appearance.get() == choice {
                Colors::background()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .on_press(move || store::set_appearance(choice))
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(Colors::text()),
        )
}

fn reader_renderer_pill(choice: ReaderRenderer) -> View {
    let s = store::store();
    let test_id = format!("reader-renderer-{}", choice.as_setting_value());
    view()
        .h(px(26.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .items_center()
        .justify_center()
        .cursor(Cursor::Pointer)
        .test_id(&test_id)
        .bg(move || {
            if s.reader_renderer.get() == choice {
                Colors::background()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .on_press(move || store::save_reader_renderer(choice))
        .child(
            text(choice.title())
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(Colors::text()),
        )
}

fn toggle_pill(is_on: impl Fn() -> bool + Copy + 'static, on_toggle: impl Fn() + 'static) -> View {
    toggle_pill_disabled(is_on, false, on_toggle)
}

fn toggle_pill_disabled(
    is_on: impl Fn() -> bool + Copy + 'static,
    disabled: bool,
    on_toggle: impl Fn() + 'static,
) -> View {
    view()
        .w(px(40.0))
        .h(px(22.0))
        .p(px(2.0))
        .rounded_full()
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .bg(move || {
            if is_on() {
                Colors::accent()
            } else {
                Colors::border()
            }
        })
        .when(disabled, |v| v.opacity(0.45))
        .when(!disabled, |v| v.cursor(Cursor::Pointer).on_press(on_toggle))
        .child(
            view()
                .w(px(18.0))
                .h(px(18.0))
                .rounded_full()
                .bg(Colors::on_accent())
                .ml(move || if is_on() { px(18.0) } else { px(0.0) }),
        )
}

#[derive(Clone, Copy)]
enum ButtonTone {
    Primary,
    Secondary,
    Danger,
    PlainAccent,
    PlainDanger,
}

fn action_button(
    label: impl Into<SharedString>,
    tone: ButtonTone,
    on_press: impl Fn() + 'static,
) -> View {
    action_button_disabled(label, tone, false, on_press)
}

fn action_button_disabled(
    label: impl Into<SharedString>,
    tone: ButtonTone,
    disabled: bool,
    on_press: impl Fn() + 'static,
) -> View {
    let label: SharedString = label.into();
    let (bg, fg, border) = match tone {
        ButtonTone::Primary => (Colors::accent(), Colors::on_accent(), Some(Colors::accent())),
        ButtonTone::Secondary => (Colors::background(), Colors::text(), Some(Colors::border())),
        ButtonTone::Danger => (Colors::danger(), Colors::on_accent(), Some(Colors::danger())),
        ButtonTone::PlainAccent => (AdaptiveColor::TRANSPARENT, Colors::accent(), None),
        ButtonTone::PlainDanger => (AdaptiveColor::TRANSPARENT, Colors::danger(), None),
    };

    let mut btn = view()
        .h(px(26.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .bg(bg)
        .role(AccessibilityRole::Button)
        .when_some(border, |v, b| v.border_1().border_color(b))
        .when(disabled, |v| v.opacity(0.45))
        .when(!disabled, |v| {
            v.cursor(Cursor::Pointer)
                .hover(|s| s.opacity(0.86))
                .on_press(on_press)
        });

    btn = btn.child(
        text(label)
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(fg)
            .number_of_lines(1),
    );
    btn
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_non_flutter_engine_settings_are_shown_without_truncation() {
        let defaults = mailstream::setting_defaults();
        let shown: Vec<&SettingEntry> = defaults.iter().filter(|e| shown_key(&e.key)).collect();
        assert!(
            shown.len() > 14,
            "expected all non-flutter engine settings (>14), got {}",
            shown.len()
        );
        assert!(shown.iter().all(|e| !e.key.starts_with("flutter.")));
        assert!(shown.iter().any(|e| e.key == "notifications.mail"));
        assert!(shown.iter().any(|e| e.key == "notifications.otp"));
        assert_ne!(setting_title("notifications.otp"), "notifications.otp");
        assert!(shown.iter().any(|e| e.key == "autoRead.days"));
        assert!(shown.iter().any(|e| e.key == "remoteContent.trustedSenders"));
        assert!(shown.iter().any(|e| e.key == "gpui.listWidth"));
        assert!(shown.iter().any(|e| e.key == "gpui.showFrameRate"));
    }

    #[test]
    fn engine_settings_expose_declarative_sync_scope_labels() {
        let defaults = mailstream::setting_defaults();
        let scope_of = |key: &str| {
            defaults
                .iter()
                .find(|entry| entry.key == key)
                .unwrap_or_else(|| panic!("missing setting {key}"))
                .sync_scope
        };
        assert_eq!(scope_of("aiTagging.enabled"), SyncScope::UserScalar);
        assert_eq!(scope_of("autoRead.enabled"), SyncScope::UserScalar);
        assert_eq!(scope_of("remoteContent.trustedSenders"), SyncScope::UserSet);
        assert_eq!(scope_of("notifications.mail"), SyncScope::Device);
        assert_eq!(scope_of("sync.pollSeconds"), SyncScope::Device);
        assert_eq!(scope_of("aiTagging.model"), SyncScope::Device);
        assert_eq!(scope_of("nsh.readerRenderer"), SyncScope::Device);
        assert_eq!(sync_scope_label(SyncScope::UserScalar), "Synced across devices");
        assert_eq!(sync_scope_label(SyncScope::UserSet), "Synced across devices");
        assert_eq!(sync_scope_label(SyncScope::Device), "This device");
    }

    #[test]
    fn parses_comma_and_whitespace_separated_trusted_senders() {
        assert_eq!(
            parse_added_addresses("a@example.com, b@example.com  c@example.com\nd@example.com"),
            vec![
                "a@example.com",
                "b@example.com",
                "c@example.com",
                "d@example.com"
            ]
        );
        assert!(parse_added_addresses(" ,  \n ").is_empty());
    }

    #[test]
    fn device_sync_status_and_cloud_lines_cover_all_states() {
        let mut status = DeviceSyncStatus {
            available: false,
            enabled: false,
            paused: false,
            endpoint_id: None,
            namespace: None,
            devices: vec![],
            last_sync: None,
            problem: Some("Another process holds sync".to_owned()),
            cloud: mailstream_nsh_core::engine::SyncCloud::default(),
            mail: SyncMail::default(),
        };
        assert_eq!(
            device_sync_status_line(&status),
            "Unavailable · Another process holds sync"
        );

        status.available = true;
        status.problem = None;
        assert_eq!(
            device_sync_status_line(&status),
            "Off · Not connected to any relay or sync group."
        );

        status.paused = true;
        assert_eq!(
            device_sync_status_line(&status),
            "Paused · Local changes wait until you turn sync back on."
        );

        status.paused = false;
        status.enabled = true;
        assert_eq!(
            device_sync_status_line(&status),
            "On · Waiting for another device to join"
        );

        status.devices.push(SyncDevice {
            id: "dev-a".to_owned(),
            name: "Mac".to_owned(),
            platform: "macos".to_owned(),
            last_seen: "2026-12-09T10:00:00Z".to_owned(),
            accounts: true,
            version: Some("0.1.630".to_owned()),
            outdated: false,
        });
        status.devices.push(SyncDevice {
            id: "dev-b".to_owned(),
            name: "Pixel".to_owned(),
            platform: "android".to_owned(),
            last_seen: "2026-12-09T10:01:00Z".to_owned(),
            accounts: true,
            version: None,
            outdated: false,
        });
        assert_eq!(device_sync_status_line(&status), "On · Paired");

        // Cloud drop status lines
        assert_eq!(
            cloud_drop_status_line(&status, false),
            "Off · Changes reach another device only while both are online."
        );
        assert_eq!(
            cloud_drop_status_line(&status, true),
            "Contacting the Worker…"
        );
        status.cloud.enabled = true;
        assert_eq!(cloud_drop_status_line(&status, false), "On");
        status.enabled = false;
        assert_eq!(
            cloud_drop_status_line(&status, false),
            "On · Waits until device sync is on again."
        );

        // Pairing countdown + peer mail summary
        assert_eq!(
            pair_countdown_label(Some(chrono::Duration::seconds(545))),
            "Pairing code · expires in 9:05"
        );
        assert_eq!(pair_countdown_label(None), "Pairing code expired");
        assert_eq!(sync_mail_summary(&SyncMail::default()), None);
        assert_eq!(
            sync_mail_summary(&SyncMail {
                messages: 3,
                gmail_units: 180
            }),
            Some("Synced 3 messages directly from paired devices (~180 Gmail quota units saved)".to_owned())
        );
    }
}
