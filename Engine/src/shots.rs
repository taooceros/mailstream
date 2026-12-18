//! The screenshot mode's provider (MS-265; GPUI's `--shots`, `scripts/shots.py`), built only with
//! the `shots` feature, so installed apps carry none of it.
//!
//! The screenshot mode paints synthetic mail from a fresh data folder. [`start`] signs every
//! account of that folder in with fake sign-ins kept in memory ([`SERVICE`], `keychain.rs`) and
//! runs a stand-in provider on the loopback interface (`fake_server`); from then on
//! [`crate::Config::for_this_app`] points the engine's providers and token endpoint there, with no
//! push relay. The stand-in takes mail changes as a provider would (Gmail's message changes and
//! sending, Graph's message changes in `$batch` and `sendMail`), so marking read, starring,
//! archiving and sending succeed and show what follows them. It holds no mail: every read is
//! refused with a 400, which the engine treats as a failed refresh and keeps what the data folder
//! has, so nothing it shows is replaced. The one read it answers is whether conversations the
//! user started were answered (Gmail's threads, Graph's messages of a conversation, in batches):
//! never, so they list in the inbox. Chat changes are refused too; calendar events, and the Google
//! account's calendar list the seed gives ([`set_google_calendars`]), are kept in memory. Searches
//! never reach it: the engine searches the mail its data folder lists instead, as it does for the
//! held matches it shows before a provider answers (`Mail::held_search`, MS-331, MS-352).
//!
//! Sign-ins and connecting a service (`accounts.connect`, MS-306) go through [`consent`] instead
//! of a browser: it allows everything asked, as a person ticking every box would, and redirects
//! back at once, so the screens after a sign-in can be shot. No browser opens.
//!
//! [`set_outage`] makes one provider never answer, or fail, for screenshots of an account that
//! can't connect while the others go on (MS-278).
//!
//! Device sync (`sync.*`, MS-361) has no network here: [`device_sync`] answers it from memory,
//! starting off with no group. Enabling starts a group of this device alone, any ticket without
//! whitespace joins a group with a second device, and a reset leaves this one alone again, so
//! the Settings window's states can be shot.
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::answers::{self, DeviceSyncStatus, SyncCloud, SyncDevice, SyncTicket};
use crate::commands::Arguments;
use crate::{EngineError, Events, model};

use crate::accounts::Accounts;
use crate::fake_server::{self, FakeRequest, FakeServer, Reply};
use crate::keychain::SignIns;
use crate::{Config, OAuthClient, Provider, push};

/// The sign-ins the engine reads while the screenshot mode runs: in memory only, never a
/// Keychain item or a file.
pub const SERVICE: &str = "dev.mailstream.Mailstream.shots";

static PROVIDER: OnceLock<FakeServer> = OnceLock::new();
/// The engine's data folder, whose accounts.json says what each account was granted so far.
static SUPPORT: OnceLock<PathBuf> = OnceLock::new();
/// The engine's cache folder when overridden directly (needed on Windows where `dirs::cache_dir`
/// queries Win32 known folders instead of environment variables).
static CACHE: OnceLock<PathBuf> = OnceLock::new();
/// The last sign-in [`consent`] allowed: the account (`login_hint`, else a new one) and the
/// scopes asked for.
static CONSENTED: Mutex<Option<(String, String)>> = Mutex::new(None);
/// The account a sign-in without `login_hint` (a new account) signs in to.
const NEW_ACCOUNT: &str = "new@example.com";
static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
static OUTAGES: Mutex<Vec<(Provider, Outage)>> = Mutex::new(Vec::new());

/// How the stand-in answers a provider's requests (the token endpoint, which every provider
/// shares, answers whatever this says).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outage {
    /// As above.
    Answer,
    /// Never: the engine gives up on each request after its 30 s.
    Hang,
    /// 503, the provider failing.
    Fail,
    /// 401 on API requests and `invalid_grant` on token refresh, simulating an expired/revoked
    /// refresh token until `accounts.reauth` completes.
    AuthExpired,
}

/// From now on, `provider`'s requests get `outage`.
pub fn set_outage(provider: Provider, outage: Outage) {
    let mut outages = OUTAGES.lock().expect("outages lock");
    outages.retain(|(known, _)| *known != provider);
    outages.push((provider, outage));
}

/// The in-memory sign-ins under [`SERVICE`].
pub(crate) static SIGN_INS: LazyLock<Mutex<SignIns>> = LazyLock::new(Default::default);
/// The in-memory device-sync credential key under [`SERVICE`].
pub(crate) static DEVICE_KEY: LazyLock<Mutex<Option<[u8; 32]>>> = LazyLock::new(Default::default);

/// Starts the provider and signs in every account of the accounts.json in `support` (the
/// engine's data folder). Call before the engine starts; a second call changes nothing.
pub fn start(support: &Path) {
    start_in(support, None);
}

/// Starts the provider with explicit support and optional cache folders (used on Windows where
/// `dirs::data_dir`/`dirs::cache_dir` ignore environment variables).
pub fn start_in(support: &Path, cache: Option<&Path>) {
    if PROVIDER.get().is_some() {
        return;
    }
    let mut signed_in = SignIns::default();
    for record in Accounts::new(support).list() {
        let secret = (record.provider == Provider::Google).then(|| "shots-secret".into());
        signed_in.refresh_tokens.insert(record.id.clone(), format!("shots-{}", record.id));
        signed_in.clients.insert(record.id, OAuthClient { id: "shots".into(), secret });
    }
    *SIGN_INS.lock().expect("sign-ins lock") = signed_in;
    *DEVICE_KEY.lock().expect("device-key lock") = None;
    SUPPORT.set(support.to_path_buf()).ok();
    if let Some(cache) = cache {
        CACHE.set(cache.to_path_buf()).ok();
    }
    PROVIDER.set(FakeServer::start(answer)).ok();
}

/// `config` on the provider once [`start`] ran; as it is before.
pub(crate) fn config(mut config: Config) -> Config {
    let Some(server) = PROVIDER.get() else { return config };
    if let Some(support) = SUPPORT.get() {
        config.support_directory = support.clone();
        config.keychain_directory = support.clone();
    }
    if let Some(cache) = CACHE.get() {
        config.cache_directory = cache.clone();
    }
    config.keychain_service = SERVICE.into();
    config.oauth.token_endpoint = Some(format!("{}/token", server.base));
    config.endpoints = fake_server::endpoints(&server.base);
    config.push = push::PushConfig::default();
    config.device_sync = None;
    config.oauth.open_url = Arc::new(consent);
    // A port of its own, so a run never meets the app's sign-in or another run's.
    config.oauth.redirect_port =
        std::net::TcpListener::bind(("127.0.0.1", 0)).and_then(|listener| listener.local_addr()).map_or(0, |address| address.port());
    config
}

/// [`start`] ran: the engine's providers are the stand-in.
pub fn running() -> bool {
    PROVIDER.get().is_some()
}

/// The screenshot mode's browser: allows the sign-in page at `url` everything it asks and
/// redirects to the engine's listener with a code, which the stand-in's token endpoint redeems
/// ([`token`]).
fn consent(url: &str) {
    let Ok(url) = reqwest::Url::parse(url) else { return };
    let query: HashMap<String, String> = url.query_pairs().into_owned().collect();
    let account = query.get("login_hint").cloned().unwrap_or_else(|| NEW_ACCOUNT.into());
    *CONSENTED.lock().expect("consent lock") = Some((account, query.get("scope").cloned().unwrap_or_default()));
    let Some(port) = query.get("redirect_uri").and_then(|uri| reqwest::Url::parse(uri).ok()?.port()) else { return };
    let state = query.get("state").cloned().unwrap_or_default();
    std::thread::spawn(move || {
        if let Ok(mut connection) = std::net::TcpStream::connect(("127.0.0.1", port)) {
            let request = format!("GET /?code=shots&state={state} HTTP/1.1\r\nHost: localhost\r\n\r\n");
            let _ = connection.write_all(request.as_bytes());
            let _ = std::io::Read::read_to_end(&mut connection, &mut Vec::new());
        }
    });
}

/// The token endpoint: a refresh gets an access token; a sign-in's code what [`consent`]
/// allowed on top of what the account had (Google's `include_granted_scopes`), with an id token
/// naming the account.
fn token(request: &FakeRequest) -> Reply {
    if request.form().get("grant_type").map(String::as_str) != Some("authorization_code") {
        if let Some(account) = request.form().get("refresh_token").and_then(|rt| rt.strip_prefix("shots-"))
            && let Some(record) = SUPPORT.get().and_then(|support| Accounts::new(support).record(account))
        {
            let expired = OUTAGES
                .lock()
                .expect("outages lock")
                .iter()
                .any(|(known, outage)| *known == record.provider && *outage == Outage::AuthExpired);
            if expired {
                return Reply::status(
                    400,
                    json!({ "error": "invalid_grant", "error_description": "Token has been expired or revoked." }),
                );
            }
        }
        return Reply::json(json!({ "access_token": "shots", "expires_in": 3600 }));
    }
    let Some((account, asked)) = CONSENTED.lock().expect("consent lock").take() else {
        return Reply::status(400, json!({ "error": "invalid_grant", "error_description": "No sign-in to redeem." }));
    };
    let existing = SUPPORT.get().and_then(|support| Accounts::new(support).record(&account));
    if let Some(record) = &existing {
        let mut outages = OUTAGES.lock().expect("outages lock");
        outages.retain(|(known, outage)| !(*known == record.provider && *outage == Outage::AuthExpired));
    }
    let mut scopes = existing.map(|record| record.scopes).unwrap_or_default();
    for scope in asked.split(' ').filter(|scope| !scope.is_empty()) {
        if !scopes.iter().any(|known| known == scope) {
            scopes.push(scope.to_string());
        }
    }
    // As a consent that asks for no profile: no name, so the account keeps its own.
    let claims = json!({ "email": account }).to_string();
    let id_token = format!("e30.{}.sig", base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, claims));
    Reply::json(json!({
        "access_token": "shots", "expires_in": 3600, "refresh_token": format!("shots-{account}"),
        "scope": scopes.join(" "), "id_token": id_token,
    }))
}

/// What the provider answered so far, one line per request (`200 POST /gmail/v1/…`), a Graph
/// `$batch`'s sub-requests indented under it.
pub fn log() -> Vec<String> {
    LOG.lock().expect("log lock").clone()
}

fn answer(request: &FakeRequest) -> Reply {
    let (method, path) = (request.method.as_str(), request.path.as_str());
    let provider = if path.starts_with("/v1.0/") { Provider::Microsoft } else { Provider::Google };
    let outage = OUTAGES.lock().expect("outages lock").iter().find(|(known, _)| *known == provider).map(|(_, outage)| *outage);
    match outage.filter(|_| path != "/token") {
        Some(Outage::Hang) => {
            LOG.lock().expect("log lock").push(format!("--- {method} {path} (never answered)"));
            return Reply::bytes(200, Vec::new()).after(Duration::from_secs(24 * 3600));
        }
        Some(Outage::Fail) => {
            LOG.lock().expect("log lock").push(format!("503 {method} {path}"));
            return Reply::status(503, json!({ "error": { "message": "The service is unavailable." } }));
        }
        Some(Outage::AuthExpired) => {
            LOG.lock().expect("log lock").push(format!("401 {method} {path}"));
            return Reply::status(401, json!({ "error": { "message": "Request had invalid authentication credentials." } }));
        }
        Some(Outage::Answer) | None => {}

    }
    let mut lines = Vec::new();
    let reply = match (method, path) {
        ("POST", "/token") => token(request),
        ("POST", "/upload/gmail/v1/users/me/messages/send") => Reply::json(json!({ "id": "shots-sent" })),
        ("POST", _) if path.starts_with("/gmail/v1/users/me/messages/") => Reply::json(json!({})),
        ("POST", "/v1.0/me/sendMail") => Reply::bytes(202, Vec::new()),
        ("POST", "/v1.0/$batch") => graph_batch(request, &mut lines),
        ("POST", "/batch/gmail/v1") => gmail_batch(request, &mut lines),
        ("GET", "/v1.0/me/mailFolders/AAMk-archive/messages") => archive_page(request),
        ("GET", _) if path.starts_with("/v1.0/me/messages/arch-") => {
            Reply::json(json!({ "body": { "contentType": "text", "content": "Archived project update from earlier this quarter." } }))
        }
        _ => calendar_reply(method, path, request).unwrap_or_else(refused),
    };
    let mut log = LOG.lock().expect("log lock");
    log.push(format!("{} {method} {path}", reply.status));
    log.extend(lines);
    reply
}

/// Gmail's batch: a thread holds nothing but the user's mail; any other read is refused.
fn gmail_batch(request: &FakeRequest, lines: &mut Vec<String>) -> Reply {
    let text = String::from_utf8_lossy(&request.body);
    let mut parts = String::new();
    let mut number = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Content-ID: <m") {
            number = rest.trim_end_matches('>').parse::<usize>().ok();
        }
        let (Some(target), Some(number)) = (line.strip_prefix("GET "), number) else { continue };
        let (status, body) =
            if target.contains("/threads/") { ("200 OK", json!({ "messages": [] })) } else { ("400 Bad Request", refusal()) };
        lines.push(format!("  {status} GET {target}"));
        parts.push_str(&format!(
            "--shots\r\nContent-Type: application/http\r\nContent-ID: <response-m{number}>\r\n\r\nHTTP/1.1 {status}\r\nContent-Type: application/json\r\n\r\n{body}\r\n"
        ));
    }
    parts.push_str("--shots--\r\n");
    Reply::bytes(200, parts.into_bytes()).header("Content-Type", "multipart/mixed; boundary=shots")
}

/// Graph's `$batch`: changes to messages succeed, and a conversation's messages are none;
/// anything else is refused.
fn graph_batch(request: &FakeRequest, lines: &mut Vec<String>) -> Reply {
    let Ok(batch) = serde_json::from_slice::<Value>(&request.body) else { return refused() };
    let responses: Vec<Value> = batch["requests"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|sub| {
            let (method, url) = (sub["method"].as_str().unwrap_or_default(), sub["url"].as_str().unwrap_or_default());
            let change = method != "GET" && url.starts_with("/me/messages/");
            let conversation = method == "GET" && url.starts_with("/me/messages?");
            let (status, body) = if change {
                (200, json!({}))
            } else if conversation {
                (200, json!({ "value": [] }))
            } else {
                (400, refusal())
            };
            lines.push(format!("  {status} {method} {url}"));
            json!({ "id": sub["id"], "status": status, "body": body })
        })
        .collect();
    Reply::json(json!({ "responses": responses }))
}

fn refusal() -> Value {
    json!({ "error": { "code": 400, "message": "The screenshot mode's provider holds no mail." } })
}

fn refused() -> Reply {
    Reply::status(400, refusal())
}

/// Synthetic multi-page Outlook Archive listing (220 messages across 5 pages) so `shots.py` can
/// exercise scroll-to-bottom older-mail loading end to end without touching the seeded Inbox.
fn archive_page(request: &FakeRequest) -> Reply {
    let page = request.param("page").and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
    const TOTAL: usize = 220;
    const SIZE: usize = 50;
    let start = page * SIZE;
    let end = (start + SIZE).min(TOTAL);
    let now = model::now();
    let senders = [
        ("Dana White", "dana@contoso.example"),
        ("Evan Ross", "evan@contoso.example"),
        ("Jordan Park", "jordan.park@northwind.example"),
        ("Priya Shah", "priya@example.org"),
    ];
    let value: Vec<Value> = (start..end)
        .map(|n| {
            let (name, email) = senders[n % senders.len()];
            let id = format!("arch-{n:03}");
            // Spread across recent days through ~3 months ago so date groups advance across pages.
            let date = model::iso8601(now - (n as f64 + 1.0) * 10.0 * 3600.0);
            json!({
                "id": id,
                "conversationId": format!("c-{id}"),
                "internetMessageId": format!("<{id}@contoso.example>"),
                "subject": format!("Archived report #{:03}", n + 1),
                "from": { "emailAddress": { "name": name, "address": email } },
                "toRecipients": [{ "emailAddress": { "name": "Sam Lee", "address": "sam.lee@contoso.example" } }],
                "receivedDateTime": date,
                "isRead": true,
                "flag": { "flagStatus": "notFlagged" },
                "isDraft": false,
                "hasAttachments": false,
            })
        })
        .collect();
    let mut body = json!({ "value": value });
    if end < TOTAL
        && let Some(server) = PROVIDER.get()
    {
        body["@odata.nextLink"] =
            json!(format!("{}/v1.0/me/mailFolders/AAMk-archive/messages?page={}", server.base, page + 1));
    }
    Reply::json(body)
}

#[derive(Default)]
struct CalendarStore {
    next_id: usize,
    google: HashMap<String, Vec<Value>>,
    graph: HashMap<String, Vec<Value>>,
    /// The Google account's calendar list, once the seed gave it ([`set_google_calendars`]);
    /// until then `calendarList` is refused.
    google_list: Option<Vec<Value>>,
}

static CALENDAR: LazyLock<Mutex<CalendarStore>> = LazyLock::new(Default::default);

/// The Google account's calendar list as the seed painted it, as Google answers `calendarList`
/// (MS-310). From then on the stand-in answers the list with it and takes calendars added to it
/// (each holding two meetings of its owner) and removed from it; a calendar asked for what
/// changed since its sync token has no changes, so the seeded events stay.
pub fn set_google_calendars(entries: Vec<Value>) {
    CALENDAR.lock().expect("calendar lock").google_list = Some(entries);
}

/// Two meetings of `owner`'s on their calendar, added to the list: tomorrow and the day after.
fn owner_meetings(owner: &str) -> Vec<Value> {
    let at = |days: i64, hour: f64| {
        let midnight = crate::calendar_api::local_midnight(&crate::calendar_api::local_day(days)).unwrap_or_else(model::now);
        model::iso8601(midnight + hour * 3600.)
    };
    [("Office hours", 1, 10.), ("Quarterly planning", 2, 14.)]
        .into_iter()
        .enumerate()
        .map(|(n, (title, days, hour))| {
            json!({ "id": format!("shots-owner-{n}"), "status": "confirmed", "summary": title,
                    "start": { "dateTime": at(days, hour) }, "end": { "dateTime": at(days, hour + 1.) },
                    "organizer": { "email": owner, "self": true } })
        })
        .collect()
}

/// Google's `calendarList`, once the seed gave it: listed, added to, removed from.
fn calendar_list_reply(method: &str, rest: &str, request: &FakeRequest) -> Option<Reply> {
    let mut store = CALENDAR.lock().expect("calendar lock");
    let CalendarStore { google, google_list, .. } = &mut *store;
    let list = google_list.as_mut()?;
    Some(match (method, rest) {
        ("GET", "") => Reply::json(json!({ "items": list })),
        ("POST", "") => {
            let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
            let Some(id) = body["id"].as_str().filter(|id| !id.is_empty()) else { return Some(refused()) };
            // Every Google calendar id is an address (a person's, `…@group.calendar.google.com`):
            // anything else is a calendar Google doesn't have.
            if !id.contains('@') {
                return Some(Reply::status(404, json!({ "error": { "code": 404, "message": "Not Found" } })));
            }
            let entry = json!({ "id": id, "summary": id, "backgroundColor": "#039be5", "accessRole": "reader", "selected": true });
            list.retain(|kept| kept["id"] != id);
            list.push(entry.clone());
            google.entry(id.to_string()).or_insert_with(|| owner_meetings(id));
            Reply::json(entry)
        }
        ("DELETE", id) if id.starts_with('/') => {
            list.retain(|kept| kept["id"] != id[1..]);
            Reply::status(204, Value::Null)
        }
        _ => return None,
    })
}

fn merge(target: &mut Value, patch: &Value) {
    match (target, patch) {
        (Value::Object(target), Value::Object(patch)) => {
            for (key, value) in patch {
                if value.is_null() {
                    target.remove(key);
                } else {
                    merge(target.entry(key).or_insert(Value::Null), value);
                }
            }
        }
        (target, patch) => *target = patch.clone(),
    }
}

fn calendar_reply(method: &str, path: &str, request: &FakeRequest) -> Option<Reply> {
    if let Some(rest) = path.strip_prefix("/calendar/v3/users/me/calendarList") {
        return calendar_list_reply(method, rest, request);
    }
    if let Some(rest) = path.strip_prefix("/calendar/v3/calendars/") {
        let mut parts = rest.split('/');
        let cal_id = parts.next()?;
        if parts.next() != Some("events") {
            return None;
        }
        let event_id = parts.next();
        if parts.next().is_some() {
            return None;
        }
        let mut store = CALENDAR.lock().expect("calendar lock");
        return Some(match (method, event_id) {
            // Nothing changed since the token: the seeded events stay.
            ("GET", None) if request.param("syncToken").is_some() => {
                Reply::json(json!({ "items": [], "nextSyncToken": request.param("syncToken") }))
            }
            ("GET", None) => {
                let items = store.google.get(cal_id).cloned().unwrap_or_default();
                Reply::json(json!({ "items": items }))
            }
            ("POST", None) => {
                let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
                store.next_id += 1;
                let id = format!("shots-event-{}", store.next_id);
                let mut event = json!({ "id": id, "organizer": { "email": cal_id, "self": true } });
                merge(&mut event, &body);
                normalize_google_times(&mut event);
                store.google.entry(cal_id.to_string()).or_default().push(event.clone());
                Reply::json(event)
            }
            ("GET", Some(id)) => store
                .google
                .get(cal_id)
                .and_then(|events| events.iter().find(|e| e["id"] == id))
                .cloned()
                .map(Reply::json)
                .unwrap_or_else(|| Reply::status(404, json!({ "error": { "code": 404, "message": "Not Found" } }))),
            ("PATCH" | "PUT", Some(id)) => {
                let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
                if let Some(event) = store.google.get_mut(cal_id).and_then(|events| events.iter_mut().find(|e| e["id"] == id)) {
                    merge(event, &body);
                    normalize_google_times(event);
                    Reply::json(event.clone())
                } else {
                    Reply::status(404, json!({ "error": { "code": 404, "message": "Not Found" } }))
                }
            }
            ("DELETE", Some(id)) => {
                if let Some(events) = store.google.get_mut(cal_id) {
                    if let Some(pos) = events.iter().position(|e| e["id"] == id) {
                        events.remove(pos);
                        return Some(Reply::status(204, Value::Null));
                    }
                }
                Reply::status(404, json!({ "error": { "code": 404, "message": "Not Found" } }))
            }
            _ => return None,
        });
    }

    if let Some(rest) = path.strip_prefix("/v1.0/me/calendars/") {
        let mut parts = rest.split('/');
        let cal_id = parts.next()?;
        let resource = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        let mut store = CALENDAR.lock().expect("calendar lock");
        return match (method, resource) {
            ("GET", "calendarView") => {
                let value = store.graph.get(cal_id).cloned().unwrap_or_default();
                Some(Reply::json(json!({ "value": value })))
            }
            ("POST", "events") => {
                let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
                store.next_id += 1;
                let id = format!("shots-event-{}", store.next_id);
                let mut event = json!({
                    "id": id,
                    "isOrganizer": true,
                    "bodyPreview": body["body"]["content"]
                });
                merge(&mut event, &body);
                store.graph.entry(cal_id.to_string()).or_default().push(event.clone());
                Some(Reply::json(event))
            }
            _ => None,
        };
    }

    if let Some(id) = path.strip_prefix("/v1.0/me/events/") {
        if id.contains('/') {
            return None;
        }
        let mut store = CALENDAR.lock().expect("calendar lock");
        return Some(match method {
            "GET" => store
                .graph
                .values()
                .flat_map(|events| events.iter())
                .find(|e| e["id"] == id)
                .cloned()
                .map(Reply::json)
                .unwrap_or_else(|| Reply::status(404, json!({ "error": { "message": "Not found" } }))),
            "PATCH" => {
                let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
                if let Some(event) = store.graph.values_mut().flat_map(|events| events.iter_mut()).find(|e| e["id"] == id) {
                    merge(event, &body);
                    Reply::json(event.clone())
                } else {
                    Reply::status(404, json!({ "error": { "message": "Not found" } }))
                }
            }
            "DELETE" => {
                for events in store.graph.values_mut() {
                    if let Some(pos) = events.iter().position(|e| e["id"] == id) {
                        events.remove(pos);
                        return Some(Reply::status(204, Value::Null));
                    }
                }
                Reply::status(404, json!({ "error": { "message": "Not found" } }))
            }
            _ => return None,
        });
    }

    None
}

fn normalize_google_times(event: &mut Value) {
    for key in ["start", "end"] {
        if let Some(dt) = event.get_mut(key).and_then(|v| v.get_mut("dateTime")) {
            if let Some(s) = dt.as_str() {
                if !s.ends_with('Z') && !s.contains('+') && s.len() == 19 {
                    *dt = Value::String(format!("{s}Z"));
                }
            }
        }
    }
}

#[derive(Default)]
struct DeviceSyncMock {
    grouped: bool,
    paused: bool,
    joined_peer: bool,
    last_sync_secs: Option<f64>,
    cloud_url: Option<String>,
    cloud_enabled: bool,
    cloud_upload_secs: Option<f64>,
}

static DEVICE_SYNC: LazyLock<Mutex<DeviceSyncMock>> = LazyLock::new(Default::default);

fn now_unix() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64()
}

/// The device endpoint ID reported for this device in screenshot mode.
pub(crate) const THIS_DEVICE_ID: &str = "shot7e4d9a1c8b2f0e6a3d5c";

impl DeviceSyncMock {
    fn status(&self) -> DeviceSyncStatus {
        let now = now_unix();
        let this_id = THIS_DEVICE_ID.to_string();
        let mut devices = Vec::new();
        if self.grouped {
            devices.push(SyncDevice {
                id: this_id.clone(),
                name: "Workstation".into(),
                platform: std::env::consts::OS.into(),
                last_seen: model::iso8601(model::date_from_unix(now)),
                accounts: true,
                version: Some("0.1.630".into()),
                outdated: false,
            });
            if self.joined_peer {
                devices.push(SyncDevice {
                    id: "shot9b8c7d6e5f4a3b2c1d0e".into(),
                    name: "Sam's MacBook Pro".into(),
                    platform: "macos".into(),
                    last_seen: model::iso8601(model::date_from_unix(now - 120.0)),
                    accounts: true,
                    version: None,
                    outdated: true,
                });
            }
        }
        DeviceSyncStatus {
            available: true,
            enabled: self.grouped && !self.paused,
            paused: self.paused,
            endpoint_id: Some(this_id),
            namespace: self.grouped.then(|| "shotgroup0123456789abcdef".into()),
            devices,
            last_sync: self.last_sync_secs.map(|s| model::iso8601(model::date_from_unix(s))),
            problem: None,
            cloud: SyncCloud {
                enabled: self.cloud_enabled,
                url: Some(self.cloud_url.clone().unwrap_or_else(|| crate::cloud_drop::DEFAULT_WORKER_URL.to_owned())),
                last_upload: self.cloud_upload_secs.map(|s| model::iso8601(model::date_from_unix(s))),
                last_received: (self.cloud_enabled && self.joined_peer)
                    .then(|| model::iso8601(model::date_from_unix(now - 600.0))),
                problem: None,
            },
            mail: Default::default(),
        }
    }
}

/// Handles `sync.*` commands in `--shots` mode with an in-memory sync group (MS-361).
pub(crate) fn device_sync(command: &str, args: &Arguments, events: &Events) -> Result<Value, EngineError> {
    let mut mock = DEVICE_SYNC.lock().expect("device sync mock lock");
    let now = now_unix();
    match command {
        "sync.status" => Ok(answers::json(&mock.status())),
        "sync.enable" => {
            mock.grouped = true;
            mock.paused = false;
            events.emit("deviceSync");
            Ok(answers::json(&mock.status()))
        }
        "sync.disable" => {
            mock.paused = true;
            events.emit("deviceSync");
            Ok(answers::json(&mock.status()))
        }
        "sync.pair_ticket" => {
            if !mock.grouped {
                return Err(EngineError::new("no_group", "Device sync is not enabled yet."));
            }
            // `MAILSTREAM_SHOTS_PAIR_SECONDS` shortens a code's 10 minutes, to shoot it expired.
            let lifetime = std::env::var("MAILSTREAM_SHOTS_PAIR_SECONDS")
                .ok()
                .and_then(|seconds| seconds.parse::<f64>().ok())
                .unwrap_or(600.0);
            Ok(answers::json(&SyncTicket {
                ticket: "mailstream-pair-eyJpc3N1ZXIiOnsiaWQiOiI3ZTRkOWExYzhiMmYwZTZhM2Q1YyJ9LCJuYW1lc3BhY2UiOiJzaG90In0"
                    .into(),
                expires_at: model::iso8601(model::date_from_unix(now + lifetime)),
            }))
        }
        "sync.join" => {
            let ticket = args.required("ticket")?;
            // Any code-shaped text pairs here; old tickets and other text get the real refusal.
            if !ticket.trim().starts_with("mailstream-pair-") {
                let refused = ticket.parse::<crate::sync_invite::Code>().err().unwrap_or_default();
                return Err(EngineError::failed(refused));
            }
            mock.grouped = true;
            mock.paused = false;
            mock.joined_peer = true;
            mock.last_sync_secs = Some(now);
            mock.cloud_enabled = false;
            mock.cloud_url = None;
            mock.cloud_upload_secs = None;
            events.emit("deviceSync");
            Ok(answers::json(&mock.status()))
        }
        "sync.reset" => {
            if !args.bool("yes") {
                return Err(EngineError::new(
                    "confirm",
                    "Would create a new sync group and drop older devices until paired again (local settings stay). Re-run with --yes.",
                ));
            }
            mock.grouped = true;
            mock.paused = false;
            mock.joined_peer = false;
            mock.last_sync_secs = Some(now);
            mock.cloud_enabled = false;
            mock.cloud_url = None;
            mock.cloud_upload_secs = None;
            events.emit("deviceSync");
            Ok(answers::json(&mock.status()))
        }
        "sync.remove" => {
            let device = args.required("device")?;
            if !mock.joined_peer || device != "shot9b8c7d6e5f4a3b2c1d0e" {
                return Err(EngineError::failed(format!("No device {device} in this sync group.")));
            }
            mock.joined_peer = false;
            events.emit("deviceSync");
            Ok(answers::json(&mock.status()))
        }
        "sync.now" => {
            if !mock.grouped {
                return Err(EngineError::new("no_group", "Device sync is not enabled yet."));
            }
            if mock.paused {
                return Err(EngineError::new(
                    "paused",
                    "Device sync is paused; enable it first (`mailstream sync enable`).",
                ));
            }
            mock.last_sync_secs = Some(now);
            events.emit("deviceSync");
            Ok(answers::json(&mock.status()))
        }
        "sync.cloud_enable" => {
            if !mock.grouped {
                return Err(EngineError::new("no_group", "This device is in no sync group yet."));
            }
            let url = args
                .string("url")
                .filter(|url| !url.trim().is_empty())
                .or_else(|| mock.cloud_url.clone())
                .unwrap_or_else(|| crate::cloud_drop::DEFAULT_WORKER_URL.to_owned());
            let url = url.trim().trim_end_matches('/');
            if !url.starts_with("https://") {
                return Err(EngineError::new("invalid", "The Worker's URL must start with https://."));
            }
            mock.cloud_url = Some(url.to_string());
            mock.cloud_enabled = true;
            mock.cloud_upload_secs = Some(now);
            events.emit("deviceSync");
            Ok(answers::json(&mock.status()))
        }
        "sync.cloud_disable" => {
            if !mock.grouped {
                return Err(EngineError::new("no_group", "This device is in no sync group yet."));
            }
            mock.cloud_enabled = false;
            mock.cloud_upload_secs = None;
            events.emit("deviceSync");
            Ok(answers::json(&mock.status()))
        }
        _ => unreachable!("{command} is a sync command"),
    }
}
