//! Settings view aligned with `GPUI/src/settings.rs` and `GPUI/src/settings_list.rs`:
//! - Appearance & Runtime (System/Light/Dark theme + NSH 120Hz performance monitor HUD)
//! - Connected Accounts with Google/Microsoft OAuth sign-in form, per-service authorization
//!   status & incremental consent (`Mail`, `Contacts`, `Chat`, `Calendar`), per-account sync
//!   error banners, inline rename, and confirmed removal
//! - Full grouped `settings.json` editor without truncation (Sync, Notifications + macOS OS
//!   permission status, AI tagging + tagging device picker + server-sync toggles + Re-tag All,
//!   Auto-read + Recently Marked Read undo log, Remote content + Trusted Senders pill manager,
//!   Layout, Performance, and any uncategorized keys) with boolean switches, choice pills,
//!   validated number/text inputs, per-setting Reset, and searchable full-list sub-pages
//! - Engine Status card (version, last refresh, push state, AI tagging status, sync error)

use std::collections::HashMap;

use nsh_base::input;
use nsh_core::notifications::NotificationPermission;
use nsh_core::prelude::*;

use crate::design::{Colors, account_color, icon, icon_button, icons, island_shadow, tag_chip};
use crate::engine::{
    self, Account, AutoReadEntry, AutoReadLog, AutoReadReason, Category, DeviceSyncStatus,
    OAuthClientInfo, Provider, SettingEntry, SettingValue, SyncDevice, TaggingStatus,
};
use crate::notifications;
use crate::store::{self, AppearanceChoice};

/// Maximum number of items previewed inline before showing "View All (N)" (matching GPUI MS-422).
const PREVIEW_LIMIT: usize = 5;

const FLUTTER_ONLY: &str = "flutter.";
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
        "macOS desktop notifications for incoming mail and Google Chat.",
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
        "gpui.showFrameRate" => "Show frame rate",
        "gpui.listWidth" => "List width (‰ of the window)",
        "gpui.calendarWidth" => "Calendar width (‰ of the window)",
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
    !key.starts_with(FLUTTER_ONLY) && key != TAGGING_DEVICES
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
}

#[derive(Clone, Debug, PartialEq)]
struct SigningInState {
    provider: Provider,
    connecting: Option<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FullListKind {
    AutoRead,
    Addresses { key: String },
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
    device_sync: Signal<Option<DeviceSyncStatus>>,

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
            device_sync: signal(None),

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
        load_device_sync();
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

fn load_device_sync() {
    store::spawn_app(async move {
        if let Ok(status) = engine::engine().sync_status().await {
            ui_state().device_sync.set(Some(status));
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
    let next_attempt = st.auth_attempt.get_untracked().wrapping_add(1);
    batch(|| {
        st.client_form.set(None);
        st.client_error.set(None);
        st.account_note.set(None);
        st.auth_attempt.set(next_attempt);
        st.signing_in.set(Some(SigningInState {
            provider,
            connecting: None,
        }));
    });

    let prov_str = provider_key(provider).to_owned();
    let secret_opt = (!secret.is_empty()).then_some(secret);
    store::spawn_app(async move {
        let res = engine::engine()
            .add_account(prov_str, Some(id), secret_opt)
            .await;
        if st.auth_attempt.get_untracked() != next_attempt {
            return;
        }
        st.signing_in.set(None);
        match res {
            Ok(account) => {
                st.account_note
                    .set(Some((format!("Signed in as {}.", account.id), false)));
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
            connecting: Some((account_id.clone(), service.clone())),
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

// MARK: - Root Settings View

pub fn settings_view() -> impl IntoElement {
    ensure_auxiliary_loaded();
    let st = ui_state();

    view()
        .flex_1()
        .rounded(px(14.0))
        .bg(Colors::background())
        .border_1()
        .border_color(Colors::card_border())
        .shadow(island_shadow())
        .overflow_hidden()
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
                .px(px(18.0))
                .flex_row()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(Colors::line())
                .child(
                    text("Settings")
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Colors::text()),
                )
                .child(
                    text("Native Shell (longbridge/nsh) · Shared Mailstream Engine")
                        .text_size(px(11.5))
                        .text_color(Colors::muted()),
                ),
        )
        .child(
            scroll().flex_1().child(
                view()
                    .p(px(20.0))
                    .max_w(px(780.0))
                    .gap(px(18.0))
                    // 1. Appearance & Runtime
                    .child(appearance_card())
                    // 2. Connected Accounts & OAuth
                    .child(accounts_card())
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
    settings_card(
        "Appearance & Runtime",
        "Native macOS AppKit views with CoreText layout and 120Hz display link.",
    )
    .child(
        view()
            .flex_row()
            .items_center()
            .justify_between()
            .py(px(6.0))
            .border_t_1()
            .border_color(Colors::line())
            .child(
                text("Theme")
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(Colors::text()),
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
            .items_center()
            .justify_between()
            .py(px(6.0))
            .border_t_1()
            .border_color(Colors::line())
            .child(
                view()
                    .gap(px(2.0))
                    .child(
                        text("Performance Monitor (FPS / Main / Core)")
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(Colors::text()),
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
        let problems: HashMap<String, String> = s.status.with(|status| {
            status
                .as_ref()
                .map(|st| {
                    st.accounts
                        .iter()
                        .filter_map(|a| Some((a.id.clone(), a.problem.clone()?)))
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
            let msg = match &waiting.connecting {
                Some((account, service)) => format!(
                    "Waiting for {} to allow {} for {account} in your browser…",
                    provider_name(waiting.provider),
                    service_title(service)
                ),
                None => format!(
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
    problem: Option<String>,
    is_renaming: bool,
    is_confirming: bool,
    busy_signing: bool,
) -> View {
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
        view()
            .flex_row()
            .gap(px(6.0))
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
                .items_start()
                .justify_between()
                .gap(px(12.0))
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

    if let Some(err) = problem {
        row = row.child(error_banner(format!("Sync error: {err}")));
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
            text(format!("Sign in with {}", provider_name(meta.provider)))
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

    box_view
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(
                    text(format!("{id_label}:"))
                        .w(px(104.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(Colors::text()),
                )
                .child(
                    view()
                        .flex_1()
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
                        ),
                ),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(
                    text("Client secret:")
                        .w(px(104.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(Colors::text()),
                )
                .child(
                    view()
                        .flex_1()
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
                        ),
                ),
        )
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

// MARK: - Notification Permission Row

fn notification_permission_row() -> View {
    view()
        .py(px(8.0))
        .border_t_1()
        .border_color(Colors::line())
        .child(dynamic(move || {
            let perm = notifications::permission();
            let (badge_text, badge_color, desc, show_request) = match perm {
                NotificationPermission::Granted => (
                    "Allowed",
                    Colors::success(),
                    "macOS notification permission is granted.",
                    false,
                ),
                NotificationPermission::Default => (
                    "Not requested",
                    Colors::muted(),
                    "Allow macOS notifications so new mail and chat alerts can appear.",
                    true,
                ),
                NotificationPermission::Denied => (
                    "Denied",
                    Colors::danger(),
                    "Blocked in macOS System Settings → Notifications → Mailstream NSH.",
                    false,
                ),
                NotificationPermission::Unavailable => (
                    "Unavailable",
                    Colors::muted(),
                    "OS notifications require running the packaged Mailstream NSH.app bundle.",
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
                            text("macOS Notification Permission")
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

    let mut header = view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(setting_label(&entry, range));

    if let Some(ctrl) = control {
        header = header.child(ctrl);
    }
    if let Some(reset) = reset_btn {
        header = header.child(reset);
    }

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
            text(setting_title(&entry.key).to_owned())
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(Colors::text()),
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
                    .w(px(240.0))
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

    let mut header = view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(setting_label(&entry, None))
        .child(mode_buttons);

    if changed {
        header = header.child(action_button("Reset", ButtonTone::PlainAccent, || {
            write_setting(TAGGING_DEVICES_MODE.to_owned(), None);
        }));
    }

    let mut row = view()
        .py(px(10.0))
        .border_t_1()
        .border_color(Colors::line())
        .gap(px(6.0))
        .child(header);

    if mode == "selected" {
        let st = ui_state();
        row = row.child(dynamic(move || {
            let selected: Vec<String> = store::setting_entry(TAGGING_DEVICES)
                .and_then(|e| match e.value {
                    SettingValue::Strings { values } => Some(values),
                    _ => None,
                })
                .unwrap_or_default();
            let status = st.device_sync.get();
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
                                .w(px(110.0))
                                .text_size(px(12.0))
                                .text_color(Colors::muted()),
                        )
                        .child(
                            text(value)
                                .text_size(px(12.5))
                                .text_color(if is_err {
                                    Colors::danger()
                                } else {
                                    Colors::text()
                                })
                                .flex_1(),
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
        .p(px(16.0))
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

fn toggle_pill(is_on: impl Fn() -> bool + Copy + 'static, on_toggle: impl Fn() + 'static) -> View {
    view()
        .w(px(40.0))
        .h(px(22.0))
        .p(px(2.0))
        .rounded_full()
        .cursor(Cursor::Pointer)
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
        .on_press(on_toggle)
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
        assert!(shown.iter().any(|e| e.key == "autoRead.days"));
        assert!(shown.iter().any(|e| e.key == "remoteContent.trustedSenders"));
        assert!(shown.iter().any(|e| e.key == "gpui.listWidth"));
        assert!(shown.iter().any(|e| e.key == "gpui.showFrameRate"));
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
}
