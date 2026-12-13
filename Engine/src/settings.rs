//! settings.json and the `config.*` commands, as the Swift engine has them
//! (`Sources/MailstreamKit/Control/Settings.swift`). The file holds only the settings changed
//! from their default, as a flat object of dotted keys; it is followed as it changes, whoever
//! edits it (a front end, `mailstream config`, an agent or an editor).
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

pub use crate::answers::SyncScope;
use crate::answers::{self, SettingEntry, SettingValue};
use crate::EngineError;
use crate::files;

/// Keys earlier versions wrote that mean nothing now: read without an issue and dropped when the
/// file is next written. `aiTagging.syncAccounts` listed the accounts that synced tags, until
/// every account did (`aiTagging.localOnlyAccounts`, MS-341).
const RETIRED: [&str; 1] = ["aiTagging.syncAccounts"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Setting {
    AiTaggingEnabled,
    AiTaggingDevicesMode,
    AiTaggingDevices,
    AiTaggingBackend,
    AiTaggingModel,
    AiTaggingOmpPath,
    AiTaggingBatchSize,
    AiTaggingPassLimit,
    AiTaggingBackoffSeconds,
    AiTaggingLocalOnlyAccounts,
    TrustedSenders,
    PollSeconds,
    PushPollSeconds,
    ChatPollSeconds,
    FlutterShowFrameRate,
    FlutterListWidth,
    FlutterCalendarWidth,
    GpuiShowFrameRate,
    GpuiListWidth,
    GpuiCalendarWidth,
    NshReaderRenderer,
    AutoReadEnabled,
    AutoReadDays,
    NotificationsEnabled,
    NotificationsMail,
    NotificationsChat,
    NotificationsOtp,
}

#[derive(Clone, Copy)]
enum Kind {
    Bool,
    Int(i64, i64),
    Text,
    /// One of the given words.
    Choice(&'static [&'static str]),
    /// Lowercased email addresses, kept sorted and unique.
    Addresses,
    /// Lowercased non-empty tokens without whitespace (e.g. device IDs), kept sorted and unique.
    Strings,
}

/// The valid values settings.json sets, by setting.
pub type Values = BTreeMap<Setting, Value>;

impl Setting {
    pub const ALL: [Setting; 27] = [
        Self::AiTaggingEnabled,
        Self::AiTaggingDevicesMode,
        Self::AiTaggingDevices,
        Self::AiTaggingBackend,
        Self::AiTaggingModel,
        Self::AiTaggingOmpPath,
        Self::AiTaggingBatchSize,
        Self::AiTaggingPassLimit,
        Self::AiTaggingBackoffSeconds,
        Self::AiTaggingLocalOnlyAccounts,
        Self::TrustedSenders,
        Self::PollSeconds,
        Self::PushPollSeconds,
        Self::ChatPollSeconds,
        Self::FlutterShowFrameRate,
        Self::FlutterListWidth,
        Self::FlutterCalendarWidth,
        Self::GpuiShowFrameRate,
        Self::GpuiListWidth,
        Self::GpuiCalendarWidth,
        Self::NshReaderRenderer,
        Self::AutoReadEnabled,
        Self::AutoReadDays,
        Self::NotificationsEnabled,
        Self::NotificationsMail,
        Self::NotificationsChat,
        Self::NotificationsOtp,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::AiTaggingEnabled => "aiTagging.enabled",
            Self::AiTaggingDevicesMode => "aiTagging.devicesMode",
            Self::AiTaggingDevices => "aiTagging.devices",
            Self::AiTaggingBackend => "aiTagging.backend",
            Self::AiTaggingModel => "aiTagging.model",
            Self::AiTaggingOmpPath => "aiTagging.ompPath",
            Self::AiTaggingBatchSize => "aiTagging.batchSize",
            Self::AiTaggingPassLimit => "aiTagging.passLimit",
            Self::AiTaggingBackoffSeconds => "aiTagging.backoffSeconds",
            Self::AiTaggingLocalOnlyAccounts => "aiTagging.localOnlyAccounts",
            Self::TrustedSenders => "remoteContent.trustedSenders",
            Self::PollSeconds => "sync.pollSeconds",
            Self::PushPollSeconds => "sync.pushPollSeconds",
            Self::ChatPollSeconds => "chat.pollSeconds",
            Self::FlutterShowFrameRate => "flutter.showFrameRate",
            Self::FlutterListWidth => "flutter.listWidth",
            Self::FlutterCalendarWidth => "flutter.calendarWidth",
            Self::GpuiShowFrameRate => "gpui.showFrameRate",
            Self::GpuiListWidth => "gpui.listWidth",
            Self::GpuiCalendarWidth => "gpui.calendarWidth",
            Self::NshReaderRenderer => "nsh.readerRenderer",
            Self::AutoReadEnabled => "autoRead.enabled",
            Self::AutoReadDays => "autoRead.days",
            Self::NotificationsEnabled => "notifications.enabled",
            Self::NotificationsMail => "notifications.mail",
            Self::NotificationsChat => "notifications.chat",
            Self::NotificationsOtp => "notifications.otp",
        }
    }

    /// What the key holds, its default, its cross-device sync scope and its description: the one
    /// place a setting is described.
    fn descriptor(self) -> (Kind, Value, SyncScope, &'static str) {
        match self {
            Self::AiTaggingEnabled => (
                Kind::Bool,
                json!(true),
                SyncScope::UserScalar,
                "Sort the inbox into People, Notifications, Newsletters and Invitations with AI, and flag mail waiting on your reply or action. Synced across paired devices when Device sync is on.",
            ),
            Self::AiTaggingDevicesMode => (
                Kind::Choice(&["all", "selected"]),
                json!("selected"),
                SyncScope::UserScalar,
                "Which paired devices run AI tagging: all lets every device tag; selected runs AI tagging only on the devices in aiTagging.devices (other devices still show and sync tags from the server). The default is selected with no device, so no device runs AI tagging until you pick one or choose all. Synced across paired devices when Device sync is on.",
            ),
            Self::AiTaggingDevices => (
                Kind::Strings,
                json!([]),
                SyncScope::UserScalar,
                "Paired device IDs allowed to run AI tagging when aiTagging.devicesMode is selected. Empty means no device runs AI tagging automatically while tags still display and sync. Synced across paired devices when Device sync is on.",
            ),
            Self::AiTaggingBackend => (
                Kind::Choice(&["omp", "apple"]),
                json!("omp"),
                SyncScope::Device,
                "Who tags: omp runs the model aiTagging.model names; apple runs Apple Intelligence's on-device model (macOS 26 or later, Apple Intelligence on).",
            ),
            Self::AiTaggingModel => (
                Kind::Text,
                json!("smol"),
                SyncScope::Device,
                "omp model role or model id the tagger runs (`omp --model`).",
            ),
            Self::AiTaggingOmpPath => (
                Kind::Text,
                json!(""),
                SyncScope::Device,
                "Path of the omp executable; empty picks the newest omp on the login shell's PATH.",
            ),
            Self::AiTaggingBatchSize => (
                Kind::Int(1, 100),
                json!(20),
                SyncScope::Device,
                "Conversations sent to the model per run.",
            ),
            Self::AiTaggingPassLimit => (
                Kind::Int(1, 2000),
                json!(150),
                SyncScope::Device,
                "Most conversations one tagging pass looks at, newest first.",
            ),
            Self::AiTaggingBackoffSeconds => (
                Kind::Int(0, 86_400),
                json!(300),
                SyncScope::Device,
                "Wait after a failed tagging run before tagging automatically again.",
            ),
            Self::AiTaggingLocalOnlyAccounts => (
                Kind::Addresses,
                json!([]),
                SyncScope::UserScalar,
                "Accounts whose AI tags stay on this device. Every other Gmail and Outlook account's tags sync with the server both ways, so your other devices show them and don't tag that mail again: as labels or categories named People, Notifications, Newsletters, Invitations and Waiting on you (an existing one of that name is used, in any case), and topic labels as Mailstream/<topic>. Labels are never deleted. Synced across paired devices when Device sync is on.",
            ),
            Self::TrustedSenders => (
                Kind::Addresses,
                json!([]),
                SyncScope::UserSet,
                "Senders whose remote images and fonts always load, besides your own addresses and people you wrote to. Synced across paired devices when Device sync is on.",
            ),
            Self::PollSeconds => (
                Kind::Int(15, 3600),
                json!(90),
                SyncScope::Device,
                "Mail polling interval while push is not connected.",
            ),
            Self::PushPollSeconds => (
                Kind::Int(60, 86_400),
                json!(900),
                SyncScope::Device,
                "Safety-net polling interval while push is connected.",
            ),
            Self::ChatPollSeconds => (
                Kind::Int(5, 3600),
                json!(10),
                SyncScope::Device,
                "Google Chat polling interval.",
            ),
            Self::FlutterShowFrameRate => (
                Kind::Bool,
                json!(false),
                SyncScope::Device,
                "Show the frame rate and the slowest recent frame in a corner of Mailstream Flutter's window (also View ▸ Show Frame Rate).",
            ),
            Self::FlutterListWidth => (
                Kind::Int(100, 900),
                json!(400),
                SyncScope::Device,
                "Width of the mail or chat list beside an open conversation in Mailstream Flutter, in thousandths of the window's width beside the sidebar. Drag the gap between them to change it; double-click the gap to reset.",
            ),
            Self::FlutterCalendarWidth => (
                Kind::Int(100, 900),
                json!(500),
                SyncScope::Device,
                "Width of the calendar beside an open event in Mailstream Flutter, in thousandths of the window's width beside the sidebar. Drag the gap between them to change it; double-click the gap to reset.",
            ),
            Self::GpuiShowFrameRate => (
                Kind::Bool,
                json!(false),
                SyncScope::Device,
                "Show the frame rate and the slowest recent frame in a corner of Mailstream GPUI's window (also Ctrl+Alt+P, ⌥⌘P on the Mac).",
            ),
            Self::GpuiListWidth => (
                Kind::Int(100, 900),
                json!(400),
                SyncScope::Device,
                "Width of the mail list beside an open conversation in Mailstream GPUI, in thousandths of the window's width beside the sidebar. Drag the gap between them to change it; double-click the gap to reset.",
            ),
            Self::GpuiCalendarWidth => (
                Kind::Int(100, 900),
                json!(400),
                SyncScope::Device,
                "Width of the calendar beside an open event in Mailstream GPUI, in thousandths of the window's width beside the sidebar. Drag the gap between them to change it; double-click the gap to reset.",
            ),
            Self::NshReaderRenderer => (
                Kind::Choice(&["blitz", "webview"]),
                json!("blitz"),
                SyncScope::Device,
                "HTML mail renderer in Mailstream NSH: blitz draws mail in Rust for fast single-scroll reading; webview uses the platform WebView (WKWebView on macOS, MailWebView on Android).",
            ),
            Self::AutoReadEnabled => (
                Kind::Bool,
                json!(false),
                SyncScope::UserScalar,
                "Mark stale notifications and newsletters (ads, promotions) read on their own, as AI tagging sorts them: unread ones older than autoRead.days, and a newsletter once its sender sends a newer one. Never mail waiting on you, starred mail, people, invitations or threads you wrote in. Mailstream Flutter offers Undo. Synced across paired devices when Device sync is on.",
            ),
            Self::AutoReadDays => (
                Kind::Int(1, 90),
                json!(3),
                SyncScope::UserScalar,
                "Days an unread notification or newsletter waits before auto-read marks it read. Synced across paired devices when Device sync is on.",
            ),
            Self::NotificationsEnabled => (
                Kind::Bool,
                json!(true),
                SyncScope::Device,
                "Show OS notifications on this device for newly arrived mail and Google Chat messages.",
            ),
            Self::NotificationsMail => (
                Kind::Choice(&["important", "all", "off"]),
                json!("important"),
                SyncScope::Device,
                "Which incoming inbox mail raises OS notifications: important (People, Waiting on you and untagged mail; skips Newsletters and Notifications), all, or off.",
            ),
            Self::NotificationsChat => (
                Kind::Bool,
                json!(true),
                SyncScope::Device,
                "Show OS notifications on this device for newly arrived Google Chat messages.",
            ),
            Self::NotificationsOtp => (
                Kind::Bool,
                json!(true),
                SyncScope::Device,
                "Always raise OS notifications for incoming verification codes (OTP), even when notifications.mail is important, and highlight the code in the notification title.",
            ),
        }
    }

    fn kind(self) -> Kind {
        self.descriptor().0
    }

    pub fn default_value(self) -> Value {
        self.descriptor().1
    }

    pub fn sync_scope(self) -> SyncScope {
        self.descriptor().2
    }

    /// Every setting synced across paired devices (`UserScalar` or `UserSet`).
    pub fn synced() -> impl Iterator<Item = Setting> {
        Self::ALL.into_iter().filter(|setting| setting.sync_scope().is_synced())
    }

    /// Every setting synced as a scalar value under `v1/setting/<key>`.
    pub fn user_scalars() -> impl Iterator<Item = Setting> {
        Self::ALL.into_iter().filter(|setting| setting.sync_scope() == SyncScope::UserScalar)
    }

    /// Every setting synced as an element-level set with tombstones.
    pub fn user_sets() -> impl Iterator<Item = Setting> {
        Self::ALL.into_iter().filter(|setting| setting.sync_scope() == SyncScope::UserSet)
    }

    pub fn named(key: &str) -> Option<Setting> {
        Self::ALL.into_iter().find(|setting| setting.key() == key)
    }

    /// The setting, or a message naming close matches.
    fn find(key: &str) -> Result<Setting, String> {
        Self::named(key).ok_or_else(|| {
            let lowered = key.to_lowercase();
            let close: Vec<_> = Self::ALL
                .iter()
                .map(|setting| setting.key())
                .filter(|name| name.to_lowercase().contains(&lowered))
                .collect();
            let hint = if close.is_empty() { String::new() } else { format!(" Did you mean {}?", close.join(", ")) };
            format!("Unknown setting \"{key}\".{hint} `mailstream config list` shows them all.")
        })
    }

    /// The value in effect given the file's valid `values`: the default when the key is absent.
    pub fn value(self, values: &Values) -> Value {
        values.get(&self).cloned().unwrap_or_else(|| self.default_value())
    }

    /// `value` checked against the kind and normalized.
    pub fn validate(self, value: &Value) -> Result<Value, EngineError> {
        let key = self.key();
        match self.kind() {
            Kind::Bool => value
                .as_bool()
                .map(Value::Bool)
                .ok_or_else(|| EngineError::invalid_setting(format!("{key} must be true or false."))),
            Kind::Int(low, high) => {
                let int =
                    integer(value).ok_or_else(|| EngineError::invalid_setting(format!("{key} must be an integer.")))?;
                if !(low..=high).contains(&int) {
                    return Err(EngineError::invalid_setting(format!("{key} must be between {low} and {high}.")));
                }
                Ok(json!(int))
            }
            Kind::Text => value
                .as_str()
                .map(|text| json!(text.trim()))
                .ok_or_else(|| EngineError::invalid_setting(format!("{key} must be a string."))),
            Kind::Choice(words) => value
                .as_str()
                .map(|text| text.trim().to_lowercase())
                .filter(|word| words.contains(&word.as_str()))
                .map(Value::String)
                .ok_or_else(|| EngineError::invalid_setting(format!("{key} must be one of {}.", words.join(", ")))),
            Kind::Addresses => {
                let strings: Option<Vec<&str>> =
                    value.as_array().and_then(|items| items.iter().map(Value::as_str).collect());
                let strings = strings.ok_or_else(|| {
                    EngineError::invalid_setting(format!("{key} must be an array of email addresses."))
                })?;
                let mut addresses: Vec<String> = strings.iter().map(|text| text.trim().to_lowercase()).collect();
                if let Some(bad) =
                    addresses.iter().find(|address| !address.contains('@') || address.contains(char::is_whitespace))
                {
                    return Err(EngineError::invalid_setting(format!("{key}: \"{bad}\" is not an email address.")));
                }
                addresses.sort();
                addresses.dedup();
                Ok(json!(addresses))
            }
            Kind::Strings => {
                let strings: Option<Vec<&str>> =
                    value.as_array().and_then(|items| items.iter().map(Value::as_str).collect());
                let strings = strings.ok_or_else(|| {
                    EngineError::invalid_setting(format!("{key} must be an array of strings."))
                })?;
                let mut items: Vec<String> = strings.iter().map(|text| text.trim().to_lowercase()).collect();
                if let Some(bad) = items.iter().find(|item| item.is_empty() || item.contains(char::is_whitespace)) {
                    return Err(EngineError::invalid_setting(format!("{key}: \"{bad}\" is not a valid ID.")));
                }
                items.sort();
                items.dedup();
                Ok(json!(items))
            }
        }
    }

    /// A value typed on a command line: `true`/`off`, `120`, text, or for addresses a JSON array
    /// or comma-separated list.
    pub fn parse(self, text: &str) -> Result<Value, EngineError> {
        let trimmed = text.trim();
        let key = self.key();
        match self.kind() {
            Kind::Bool => typed_bool(trimmed)
                .map(Value::Bool)
                .ok_or_else(|| EngineError::invalid_setting(format!("{key} must be true or false, not \"{text}\"."))),
            Kind::Int(..) => {
                let int: i64 = trimmed
                    .parse()
                    .map_err(|_| EngineError::invalid_setting(format!("{key} must be an integer, not \"{text}\".")))?;
                self.validate(&json!(int))
            }
            Kind::Text | Kind::Choice(_) => self.validate(&json!(text)),
            Kind::Addresses | Kind::Strings => {
                if trimmed.starts_with('[')
                    && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
                {
                    return self.validate(&parsed);
                }
                let parts: Vec<&str> = trimmed.split(',').filter(|part| !part.trim().is_empty()).collect();
                self.validate(&json!(parts))
            }
        }
    }

    /// JSON Schema of this setting.
    fn schema(self) -> Value {
        let (kind, default, sync_scope, summary) = self.descriptor();
        let mut out = Map::new();
        out.insert("description".into(), json!(summary));
        out.insert("default".into(), default);
        out.insert("x-syncScope".into(), json!(sync_scope));
        match kind {
            Kind::Bool => {
                out.insert("type".into(), json!("boolean"));
            }
            Kind::Int(low, high) => {
                out.insert("type".into(), json!("integer"));
                out.insert("minimum".into(), json!(low));
                out.insert("maximum".into(), json!(high));
            }
            Kind::Text => {
                out.insert("type".into(), json!("string"));
            }
            Kind::Choice(words) => {
                out.insert("type".into(), json!("string"));
                out.insert("enum".into(), json!(words));
            }
            Kind::Addresses => {
                out.insert("type".into(), json!("array"));
                out.insert("items".into(), json!({ "type": "string", "format": "email" }));
                out.insert("uniqueItems".into(), json!(true));
            }
            Kind::Strings => {
                out.insert("type".into(), json!("array"));
                out.insert("items".into(), json!({ "type": "string" }));
                out.insert("uniqueItems".into(), json!(true));
            }
        }
        Value::Object(out)
    }

    /// JSON Schema of the whole file.
    pub fn file_schema() -> Value {
        let properties: Map<String, Value> =
            Self::ALL.iter().map(|setting| (setting.key().to_string(), setting.schema())).collect();
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "Mailstream settings",
            "description": "~/Library/Application Support/Mailstream/settings.json. Only settings changed from their default need to be present; the app applies edits immediately.",
            "type": "object",
            "additionalProperties": false,
            "properties": properties,
        })
    }

    /// The setting as `config` commands answer it, given the file's valid `values`.
    pub fn entry(self, values: &Values) -> SettingEntry {
        let (kind, default, sync_scope, summary) = self.descriptor();
        let name = match kind {
            Kind::Bool => "boolean",
            Kind::Int(..) => "integer",
            Kind::Text | Kind::Choice(_) => "string",
            Kind::Addresses => "array of email addresses",
            Kind::Strings => "array of strings",
        };
        let typed = |value: &Value| SettingValue::of(name, value).expect("settings hold values of their kind");
        let (minimum, maximum) = match kind {
            Kind::Int(low, high) => (Some(low), Some(high)),
            _ => (None, None),
        };
        SettingEntry {
            key: self.key().into(),
            value: typed(&self.value(values)),
            default_value: typed(&default),
            changed: values.contains_key(&self),
            summary: summary.into(),
            minimum,
            maximum,
            choices: match kind {
                Kind::Choice(words) => words.iter().map(|word| word.to_string()).collect(),
                _ => Vec::new(),
            },
            sync_scope,
        }
    }

    /// Every setting as `config.list` answers it before settings.json is read: each at its
    /// default, with its range. Front ends size their first frames from it.
    pub fn defaults() -> Vec<SettingEntry> {
        let values = Values::new();
        Self::ALL.iter().map(|setting| setting.entry(&values)).collect()
    }
}

/// An integer, or a double that holds one exactly (as the Swift engine's `JSON.int`).
fn integer(value: &Value) -> Option<i64> {
    if let Some(int) = value.as_i64() {
        return Some(int);
    }
    let double = value.as_f64()?;
    (double.round() == double && double.abs() < 1e15).then_some(double as i64)
}

/// `true`/`yes`/`on`/`1` or their opposites, any case.
pub fn typed_bool(word: &str) -> Option<bool> {
    match word.to_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

/// Reading and writing settings.json.
pub struct SettingsFile {
    directory: PathBuf,
    path: PathBuf,
    write_lock: Mutex<()>,
}

impl SettingsFile {
    pub fn new(directory: &Path) -> Self {
        Self { directory: directory.to_path_buf(), path: directory.join("settings.json"), write_lock: Mutex::new(()) }
    }

    /// Last modification time of `settings.json` in Unix ms, if present.
    pub fn modified_ms(&self) -> Option<u64> {
        files::modified_ms(&self.path)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// The file's object as written; empty when there is no file.
    pub fn read_raw(&self) -> Result<Map<String, Value>, EngineError> {
        let data = match std::fs::read(&self.path) {
            Ok(data) => data,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
            Err(error) => return Err(EngineError::failed(error.to_string())),
        };
        if data.iter().all(|byte| matches!(byte, b' ' | b'\n' | b'\r' | b'\t')) {
            return Ok(Map::new());
        }
        let path = self.path.display();
        match serde_json::from_slice::<Value>(&data) {
            Ok(Value::Object(object)) => Ok(object),
            Ok(_) => Err(EngineError::invalid_setting(format!("{path} must hold a JSON object."))),
            Err(error) => Err(EngineError::invalid_setting(format!("{path} is not valid JSON: {error}"))),
        }
    }

    /// Valid values by setting, plus a message for each key that is unknown or invalid (those
    /// fall back to their default).
    pub fn read(&self) -> (Values, Vec<String>) {
        match self.read_raw() {
            Ok(raw) => parse_raw(&raw),
            Err(error) => (Values::new(), vec![error.message]),
        }
    }

    /// Sets (or with `None`, removes) one key, keeping everything else in the file as it was but
    /// `RETIRED` keys. Writing a default value removes the key, so the file lists only real changes.
    pub fn update(&self, setting: Setting, value: Option<&Value>) -> Result<(), EngineError> {
        self.update_returning(setting, value).map(drop)
    }

    /// Like [`Self::update`], returning `(before, after, values)` from the same locked transaction.
    fn update_returning(&self, setting: Setting, value: Option<&Value>) -> Result<(Value, Value, Values), EngineError> {
        let _guard = self.write_lock.lock().expect("settings file lock");
        let mut raw = self.read_raw()?;
        let before = setting.value(&parse_raw(&raw).0);
        for key in RETIRED {
            raw.remove(key);
        }
        let normalized = value.map(|value| setting.validate(value)).transpose()?;
        apply_setting(&mut raw, setting, normalized);
        self.persist(&raw)?;
        let values = parse_raw(&raw).0;
        let after = setting.value(&values);
        Ok((before, after, values))
    }

    /// Applies `updates` in one atomic write only if `settings.json` still equals `expected_raw`.
    /// Returns `Ok(false)` if another writer edited `settings.json` in the meantime.
    pub(crate) fn update_batch_if_unchanged(
        &self,
        expected_raw: &Map<String, Value>,
        updates: &[(Setting, Value)],
    ) -> Result<bool, EngineError> {
        let _guard = self.write_lock.lock().expect("settings file lock");
        let mut raw = self.read_raw()?;
        if &raw != expected_raw {
            return Ok(false);
        }
        if updates.is_empty() {
            return Ok(true);
        }
        for key in RETIRED {
            raw.remove(key);
        }
        for (setting, value) in updates {
            let normalized = setting.validate(value)?;
            apply_setting(&mut raw, *setting, Some(normalized));
        }
        self.persist(&raw)?;
        Ok(true)
    }

    fn persist(&self, raw: &Map<String, Value>) -> Result<(), EngineError> {
        let mut data = crate::json::encode(raw, true, false);
        data.push(b'\n');
        files::replace(&self.directory, &self.path, &data).map_err(|error| EngineError::failed(error.to_string()))
    }
}
fn parse_raw(raw: &Map<String, Value>) -> (Values, Vec<String>) {
    let mut values = Values::new();
    let mut issues = Vec::new();
    for (key, value) in raw {
        let Some(setting) = Setting::named(key) else {
            if !RETIRED.contains(&key.as_str()) {
                issues.push(format!("Unknown setting \"{key}\" is ignored."));
            }
            continue;
        };
        match setting.validate(value) {
            Ok(valid) => {
                values.insert(setting, valid);
            }
            Err(error) => issues.push(format!("{} The default applies.", error.message)),
        }
    }
    (values, issues)
}

fn apply_setting(raw: &mut Map<String, Value>, setting: Setting, normalized: Option<Value>) {
    match normalized {
        Some(normalized) if normalized != setting.default_value() => {
            raw.insert(setting.key().into(), normalized);
        }
        _ => {
            raw.remove(setting.key());
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum EditKey {
    Setting(Setting),
    Trusted(String),
}

/// The settings in effect, following settings.json as it changes.
pub struct Settings {
    file: SettingsFile,
    state: Mutex<(Values, Vec<String>)>,
    /// In-process edit times (Unix ms) recorded by `config.*`.
    edited_at: Mutex<BTreeMap<EditKey, u64>>,
}

impl Settings {
    pub fn new(directory: &Path) -> Self {
        let file = SettingsFile::new(directory);
        let state = Mutex::new(file.read());
        Self { file, state, edited_at: Mutex::new(BTreeMap::new()) }
    }

    pub fn file(&self) -> &SettingsFile {
        &self.file
    }

    /// When `setting` was last modified via `config.*` in this process, in Unix ms.
    pub(crate) fn setting_edited_at(&self, setting: Setting) -> Option<u64> {
        self.edited_at.lock().expect("settings edits lock").get(&EditKey::Setting(setting)).copied()
    }

    /// When `address` (trusted sender) was last added or removed via `config.*` in this process.
    pub(crate) fn trusted_edited_at(&self, address: &str) -> Option<u64> {
        self.edited_at
            .lock()
            .expect("settings edits lock")
            .get(&EditKey::Trusted(address.trim().to_lowercase()))
            .copied()
    }

    fn write_setting(&self, setting: Setting, value: Option<&Value>) -> Result<Value, EngineError> {
        let (before, after, values) = self.file.update_returning(setting, value)?;
        if before != after {
            let at = now_ms();
            let mut edits = self.edited_at.lock().expect("settings edits lock");
            if setting.sync_scope() == SyncScope::UserSet {
                let norm = |value: &Value| -> Vec<String> {
                    strings(value).into_iter().map(|a| a.trim().to_lowercase()).collect()
                };
                let (old, new) = (norm(&before), norm(&after));
                for address in old.iter().filter(|a| !new.contains(a)).chain(new.iter().filter(|a| !old.contains(a))) {
                    edits.insert(EditKey::Trusted(address.clone()), at);
                }
            } else {
                edits.insert(EditKey::Setting(setting), at);
            }
        }
        Ok(answers::json(&setting.entry(&values)))
    }
    /// Problems with the file as last read: unknown keys, invalid values, broken JSON.
    pub fn issues(&self) -> Vec<String> {
        self.state.lock().expect("settings lock").1.clone()
    }

    /// `setting`'s value in effect: the file's, else the default.
    pub fn value(&self, setting: Setting) -> Value {
        setting.value(&self.state.lock().expect("settings lock").0)
    }

    /// Reads the file again; true when the values or the issues changed.
    pub fn reload(&self) -> bool {
        let next = self.file.read();
        let mut state = self.state.lock().expect("settings lock");
        if *state == next {
            return false;
        }
        *state = next;
        true
    }

    /// A `config.*` command. Its arguments are read as the request gave them, like the Swift
    /// engine's `CommandID.Local.run`.
    pub fn run(&self, command: &str, args: &Map<String, Value>) -> Result<Value, EngineError> {
        let setting =
            || Setting::find(args.get("key").and_then(Value::as_str).unwrap_or("")).map_err(EngineError::usage);
        let file = &self.file;
        Ok(match command {
            "config.list" => {
                let (values, issues) = file.read();
                answers::json(&answers::Settings {
                    file: file.path.display().to_string(),
                    settings: Setting::ALL.iter().map(|setting| setting.entry(&values)).collect(),
                    issues,
                })
            }
            "config.get" => answers::json(&setting()?.entry(&file.read().0)),
            "config.set" => {
                let setting = setting()?;
                let value = setting.parse(args.get("value").and_then(Value::as_str).unwrap_or(""))?;
                self.write_setting(setting, Some(&value))?
            }
            "config.reset" => self.write_setting(setting()?, None)?,
            "config.add" | "config.remove" => {
                let setting = setting()?;
                if !matches!(setting.kind(), Kind::Addresses | Kind::Strings) {
                    return Err(EngineError::usage(format!("{} is not a list setting.", setting.key())));
                }
                let words: Vec<&str> = args
                    .get("values")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .flat_map(|word| word.split(',').filter(|part| !part.is_empty()))
                    .collect();
                let given = strings(&setting.validate(&json!(words))?);
                let current = strings(&setting.value(&file.read().0));
                let next: Vec<String> = if command == "config.add" {
                    current.into_iter().chain(given).collect()
                } else {
                    current.into_iter().filter(|address| !given.contains(address)).collect()
                };
                self.write_setting(setting, Some(&json!(next)))?
            }
            "config.schema" => Setting::file_schema(),
            "config.path" => json!({ "path": file.path.display().to_string(), "exists": file.path.exists() }),
            _ => unreachable!("{command} is a config command"),
        })
    }
}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect()
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mailstream-settings-{}-{}", std::process::id(), crate::testkit::unique()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn run(settings: &Settings, command: &str, args: Value) -> Result<Value, EngineError> {
        settings.run(command, args.as_object().unwrap())
    }

    #[test]
    fn validates_and_normalizes_like_the_swift_engine() {
        let poll = Setting::PollSeconds;
        assert_eq!(poll.validate(&json!(120.0)).unwrap(), json!(120));
        assert_eq!(poll.validate(&json!(5)).err().unwrap().message, "sync.pollSeconds must be between 15 and 3600.");
        assert_eq!(poll.validate(&json!("x")).err().unwrap().message, "sync.pollSeconds must be an integer.");
        assert_eq!(poll.parse(" abc ").err().unwrap().message, "sync.pollSeconds must be an integer, not \" abc \".");
        assert_eq!(Setting::AiTaggingEnabled.parse("Off").unwrap(), json!(false));
        assert_eq!(
            Setting::AiTaggingEnabled.parse("maybe").err().unwrap().message,
            "aiTagging.enabled must be true or false, not \"maybe\"."
        );
        assert_eq!(Setting::AiTaggingModel.parse("  big \n").unwrap(), json!("big"));
        assert_eq!(Setting::AiTaggingBackend.parse(" Apple ").unwrap(), json!("apple"));
        assert_eq!(
            Setting::AiTaggingBackend.validate(&json!("gpt")).err().unwrap().message,
            "aiTagging.backend must be one of omp, apple."
        );
        let senders = Setting::TrustedSenders;
        assert_eq!(senders.parse("B@x.com, a@x.com,,b@X.com").unwrap(), json!(["a@x.com", "b@x.com"]));
        assert_eq!(senders.parse(r#"["Z@y.org"]"#).unwrap(), json!(["z@y.org"]));
        let error = senders.parse("a@x.com, nope").err().unwrap();
        assert_eq!(
            (error.code.as_str(), error.message.as_str()),
            ("invalid_setting", "remoteContent.trustedSenders: \"nope\" is not an email address.")
        );
        assert_eq!(
            senders.validate(&json!(["a@b.c", 1])).err().unwrap().message,
            "remoteContent.trustedSenders must be an array of email addresses."
        );
        assert_eq!(Setting::AiTaggingDevicesMode.parse(" Selected ").unwrap(), json!("selected"));
        assert_eq!(
            Setting::AiTaggingDevicesMode.validate(&json!("none")).err().unwrap().message,
            "aiTagging.devicesMode must be one of all, selected."
        );
        assert_eq!(Setting::AiTaggingDevices.parse("DevB, deva,,DEVB").unwrap(), json!(["deva", "devb"]));
        assert_eq!(Setting::AiTaggingDevices.parse("").unwrap(), json!([]));
        assert_eq!(
            Setting::AiTaggingDevices.validate(&json!(["bad id"])).err().unwrap().message,
            "aiTagging.devices: \"bad id\" is not a valid ID."
        );
        let error = Setting::find("poll").err().unwrap();
        assert_eq!(
            error,
            "Unknown setting \"poll\". Did you mean sync.pollSeconds, sync.pushPollSeconds, chat.pollSeconds? `mailstream config list` shows them all."
        );
    }

    #[test]
    fn writes_only_changes_and_keeps_unknown_keys() {
        let dir = temp();
        let path = dir.join("settings.json");
        // A retired key raises no issue and is gone once the file is written.
        std::fs::write(&path, "{\"other\": [1, 2], \"sync.pollSeconds\": 7, \"aiTagging.syncAccounts\": [\"a@x.com\"]}")
            .unwrap();
        let settings = Settings::new(&dir);
        assert_eq!(
            settings.issues(),
            vec![
                "Unknown setting \"other\" is ignored.".to_string(),
                "sync.pollSeconds must be between 15 and 3600. The default applies.".to_string(),
            ]
        );
        let entry = run(&settings, "config.set", json!({ "key": "sync.pollSeconds", "value": "120" })).unwrap();
        assert_eq!((entry["value"].clone(), entry["changed"].clone()), (json!(120), json!(true)));
        run(&settings, "config.add", json!({ "key": "remoteContent.trustedSenders", "values": ["B@x.com,a@x.com"] }))
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\n  \"other\" : [\n    1,\n    2\n  ],\n  \"remoteContent.trustedSenders\" : [\n    \"a@x.com\",\n    \"b@x.com\"\n  ],\n  \"sync.pollSeconds\" : 120\n}\n"
        );
        // A default value deletes the key, as does reset.
        run(&settings, "config.set", json!({ "key": "sync.pollSeconds", "value": "90" })).unwrap();
        run(
            &settings,
            "config.remove",
            json!({ "key": "remoteContent.trustedSenders", "values": ["a@x.com", "b@x.com"] }),
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\n  \"other\" : [\n    1,\n    2\n  ]\n}\n");
        assert!(settings.reload());
        assert_eq!(settings.issues(), vec!["Unknown setting \"other\" is ignored.".to_string()]);
        let error =
            run(&settings, "config.add", json!({ "key": "sync.pollSeconds", "values": ["a@b.c"] })).err().unwrap();
        assert_eq!((error.code.as_str(), error.message.as_str()), ("usage", "sync.pollSeconds is not a list setting."));
        std::fs::write(&path, "{ broken").unwrap();
        let error = run(&settings, "config.reset", json!({ "key": "sync.pollSeconds" })).err().unwrap();
        assert_eq!(error.code, "invalid_setting");
        assert!(settings.reload());
        assert!(settings.issues()[0].contains("is not valid JSON"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lists_every_setting_and_the_schema() {
        let dir = temp();
        let settings = Settings::new(&dir);
        let list = run(&settings, "config.list", json!({})).unwrap();
        assert_eq!(list["settings"].as_array().unwrap().len(), Setting::ALL.len());
        assert_eq!(
            list["settings"][1],
            json!({
                "key": "aiTagging.devicesMode", "value": "selected", "default": "selected", "changed": false,
                "summary": Setting::AiTaggingDevicesMode.descriptor().3, "type": "string", "choices": ["all", "selected"],
                "syncScope": "userScalar",
            })
        );
        assert_eq!(
            list["settings"][2],
            json!({
                "key": "aiTagging.devices", "value": [], "default": [], "changed": false,
                "summary": Setting::AiTaggingDevices.descriptor().3, "type": "array of strings",
                "syncScope": "userScalar",
            })
        );
        assert_eq!(
            list["settings"][3],
            json!({
                "key": "aiTagging.backend", "value": "omp", "default": "omp", "changed": false,
                "summary": Setting::AiTaggingBackend.descriptor().3, "type": "string", "choices": ["omp", "apple"],
                "syncScope": "device",
            })
        );
        assert_eq!(
            list["settings"][6],
            json!({
                "key": "aiTagging.batchSize", "value": 20, "default": 20, "changed": false,
                "summary": "Conversations sent to the model per run.", "type": "integer", "minimum": 1, "maximum": 100,
                "syncScope": "device",
            })
        );
        assert_eq!(run(&settings, "config.path", json!({})).unwrap()["exists"], json!(false));
        let schema = run(&settings, "config.schema", json!({})).unwrap();
        assert_eq!(schema["properties"]["remoteContent.trustedSenders"]["items"]["format"], json!("email"));
        assert_eq!(schema["properties"]["remoteContent.trustedSenders"]["x-syncScope"], json!("userSet"));
        assert_eq!(schema["properties"]["aiTagging.backend"]["enum"], json!(["omp", "apple"]));
        assert_eq!(schema["properties"]["aiTagging.backend"]["x-syncScope"], json!("device"));
        assert_eq!(schema["properties"]["aiTagging.devicesMode"]["enum"], json!(["all", "selected"]));
        assert_eq!(schema["properties"]["aiTagging.devices"]["items"]["type"], json!("string"));
        assert_eq!(
            Setting::user_scalars().collect::<Vec<_>>(),
            vec![
                Setting::AiTaggingEnabled,
                Setting::AiTaggingDevicesMode,
                Setting::AiTaggingDevices,
                Setting::AiTaggingLocalOnlyAccounts,
                Setting::AutoReadEnabled,
                Setting::AutoReadDays,
            ]
        );
        assert_eq!(Setting::user_sets().collect::<Vec<_>>(), vec![Setting::TrustedSenders]);
        for setting in Setting::ALL {
            if setting.key().starts_with("notifications.")
                || setting.key().starts_with("sync.")
                || setting.key().starts_with("chat.")
                || setting.key().starts_with("gpui.")
                || setting.key().starts_with("flutter.")
                || setting.key().starts_with("nsh.")
            {
                assert_eq!(setting.sync_scope(), SyncScope::Device, "{}", setting.key());
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
