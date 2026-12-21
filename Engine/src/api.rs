//! Authorized HTTPS requests for one account, as the Swift engine's `API`
//! (`Sources/MailstreamKit/Backend/API.swift`) sends them. A 401 drops the access token and
//! refreshes once; rate limiting (429, or Google's 403 rate-limit reasons, which never ran)
//! waits as long as the provider asks (Retry-After, or the time Google's message names) and
//! repeats, but only within the request's `patience`: past it the request fails at once with
//! `ApiError::rate_limited`, which says until when, rather than running into a caller's timeout
//! (MS-537). A Gmail refusal (a request that spends quota) also pauses the account's
//! `QuotaBudget`, so other Gmail requests fail fast instead of asking again meanwhile; Chat,
//! Calendar or Contacts limiting the account leave its mail alone. Gmail refusing a request
//! because too many of the user's requests ran at once (`Retry::Crowded`) is no sign of spent
//! quota: that request alone is sent again shortly, and Gmail's sub-requests in flight are
//! bounded per priority so batches stay under that limit (MS-546). The background share gives
//! way when the account is crowded (MS-552): it halves on every such refusal and grows back a
//! part per successful batch, shrinks to `YIELDING_PARTS` while interactive requests wait or
//! run, and its crowded requests wait longer before going again. 5xx and dropped
//! connections repeat only requests that may run twice. Every request gives up after `HTTP`'s
//! 30 s, and one that ran out of time is not sent again: a provider that stops answering costs
//! each request one wait, and the next refresh asks again (MS-278). Concurrency is bounded per
//! priority so background prefetch never starves interactive reads, and a request with a `cost`
//! spends it from the account's budget on every attempt once it holds a permit.
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use regex::Regex;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::sync::{Mutex, Notify, Semaphore};
use tokio::time::Instant;

use crate::tokens::{TokenError, Tokens};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Priority {
    Interactive,
    Background,
}

/// A request a provider refused (or that never got an answer): the HTTP status, 0 without one,
/// and the provider's message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
    /// True when the refusal came from an HTML error page (gateway, WAF, reverse proxy, IIS/Front
    /// Door, Cloudflare) rather than a structured provider API response.
    html: bool,
}

impl ApiError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self { status, message: message.into(), html: false }
    }

    /// A refusal from the error answer `body`: its structured provider message, or a clean
    /// single-line summary when the server returned an HTML error page or plain text.
    pub fn from_body(status: u16, body: &[u8]) -> Self {
        Self::from_response(status, None, body)
    }

    /// Like [`Self::from_body`], also honoring the response's `Content-Type` header so HTML error
    /// pages are never dumped raw into UI banners.
    pub fn from_response(status: u16, content_type: Option<&str>, body: &[u8]) -> Self {
        let content_type_html = is_html_content_type(content_type);
        if let Some(parsed) = ErrorBody::parse(body) {
            if let Some(raw) = parsed.message() {
                if is_html_text(&raw) {
                    return Self { status, message: summarize_html(&raw, status), html: true };
                }
                return Self { status, message: sanitize_plain(&raw, status), html: false };
            }
            if let Some(code) = parsed.code() {
                return Self { status, message: format!("The server answered {status} ({code})"), html: false };
            }
        }
        let raw = if let Ok(unquoted) = serde_json::from_slice::<String>(body) {
            unquoted
        } else {
            let capped = &body[..body.len().min(MAX_ERROR_SCAN_BYTES)];
            String::from_utf8_lossy(capped).into_owned()
        };
        if content_type_html || is_html_text(&raw) {
            return Self { status, message: summarize_html(&raw, status), html: true };
        }
        Self { status, message: sanitize_plain(&raw, status), html: false }
    }

    /// An answer that came back but does not say what it should; the request itself succeeded.
    pub fn malformed(message: impl Into<String>) -> Self {
        Self::new(200, message)
    }

    /// `service` refuses the account's requests for load for `delay` from now (MS-537).
    pub fn rate_limited(service: &str, delay: Duration) -> Self {
        let resume = if delay < Duration::from_secs(60) {
            format!("in {} s", delay.as_secs().max(1))
        } else {
            let at = chrono::Local::now() + chrono::TimeDelta::from_std(delay).unwrap_or_default();
            format!("after {}", at.format("%H:%M"))
        };
        Self::new(429, format!("{service} is rate-limiting this account; it takes requests again {resume}."))
    }

    pub fn unexpected_answer(host: &str, error: impl fmt::Display) -> Self {
        Self::malformed(format!("Unexpected answer from {host}: {error}"))
    }

    /// A 2xx response that returned HTML instead of JSON (e.g. a gateway error page or captive
    /// portal).
    pub fn unexpected_html(host: &str, status: u16, body: &[u8]) -> Self {
        let capped = &body[..body.len().min(MAX_ERROR_SCAN_BYTES)];
        let text = String::from_utf8_lossy(capped);
        let message = match extract_html_summary(&text) {
            Some(summary) => format!("Unexpected HTML response from {host}: {summary}"),
            None => format!("Unexpected HTML response from {host}"),
        };
        Self { status, message, html: true }
    }

    /// True when this error came from an HTML page rather than a structured provider API reply.
    pub fn is_html(&self) -> bool {
        self.html
    }

    /// The account can't get its mail at all, rather than one request being refused: no answer
    /// (timed out, no connection), the provider failing or limiting it, or its sign-in refused.
    /// A 400 or 404 (a stale cursor, a folder gone) concerns that request alone.
    pub fn cuts_off(&self) -> bool {
        matches!(self.status, 0 | 401 | 403 | 429 | 500..=599)
    }

    /// The provider refused the account's credentials (expired/revoked refresh token or 401 after
    /// refresh): retrying without signing in again will keep failing. An HTML 401 page from a
    /// proxy/gateway is treated as transient rather than revoked OAuth credentials.
    pub fn needs_reauth(&self) -> bool {
        self.status == 401 && !self.html
    }

    /// A temporary transport, gateway, rate-limit, or server failure that may clear on its own
    /// without user re-authentication.
    pub fn is_transient(&self) -> bool {
        matches!(self.status, 0 | 429 | 500..=599) || (self.html && matches!(self.status, 401 | 403))
    }
}

/// Cap on bytes inspected when summarizing an error body (large enough to reach `<title>` /
/// `<h1>` past inline `<style>` blocks on Azure Front Door / Cloudflare / IIS pages).
const MAX_ERROR_SCAN_BYTES: usize = 65_536;
const MAX_ERROR_CHARS: usize = 200;
const MAX_HTML_SUMMARY_CHARS: usize = 120;

static HTML_TITLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<title[^>]*>(.*?)</title>").unwrap());
static HTML_HEADING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<h[12][^>]*>(.*?)</h[12]>").unwrap());
static HTML_TAGS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());

pub(crate) fn is_html_content_type(content_type: Option<&str>) -> bool {
    let Some(ct) = content_type else { return false };
    let mime = ct.split(';').next().unwrap_or("").trim();
    mime.eq_ignore_ascii_case("text/html") || mime.eq_ignore_ascii_case("application/xhtml+xml")
}

pub(crate) fn is_html_text(text: &str) -> bool {
    let trimmed = text.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}');
    if !trimmed.contains('<') {
        return false;
    }
    let lower: String = trimmed.chars().take(512).flat_map(char::to_lowercase).collect();
    if [
        "<!doctype html",
        "<!doctype ",
        "<html",
        "<head",
        "<body",
        "<title",
        "<meta",
        "<style",
        "<script",
        "<center",
        "<h1",
        "<h2",
        "<div",
        "<p>",
        "<p ",
        "<?xml",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
    {
        return true;
    }
    ["<!doctype html", "<html", "</html>", "</head>", "</body>", "</title>"].iter().any(|marker| lower.contains(marker))
}

fn collapse_and_cap(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0;
    let mut last_was_space = true;
    for ch in text.chars() {
        if ch.is_whitespace() || ch.is_control() {
            if !last_was_space {
                if count >= max_chars {
                    out.push('…');
                    return out;
                }
                out.push(' ');
                count += 1;
                last_was_space = true;
            }
        } else {
            if count >= max_chars {
                if out.ends_with(' ') {
                    out.pop();
                }
                out.push('…');
                return out;
            }
            out.push(ch);
            count += 1;
            last_was_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn clean_html_fragment(fragment: &str) -> String {
    let without_tags = HTML_TAGS.replace_all(fragment, " ");
    let decoded = crate::text::decode_entities(&without_tags);
    collapse_and_cap(&decoded, MAX_HTML_SUMMARY_CHARS)
}

fn is_generic_html_title(title: &str) -> bool {
    matches!(
        title.to_ascii_lowercase().as_str(),
        "error"
            | "http error"
            | "runtime error"
            | "server error"
            | "untitled"
            | "microsoft"
            | "outlook"
            | "azure"
            | "iis"
            | "iis windows server"
    )
}

fn extract_html_summary(html: &str) -> Option<String> {
    let title = HTML_TITLE
        .captures(html)
        .and_then(|cap| cap.get(1))
        .map(|m| clean_html_fragment(m.as_str()))
        .filter(|s| !s.is_empty());
    if let Some(t) = title.as_deref()
        && !is_generic_html_title(t)
    {
        return Some(t.to_string());
    }
    for cap in HTML_HEADING.captures_iter(html) {
        if let Some(m) = cap.get(1) {
            let heading = clean_html_fragment(m.as_str());
            if !heading.is_empty() && !is_generic_html_title(&heading) {
                return Some(heading);
            }
        }
    }
    let visible = collapse_and_cap(&crate::text::strip_html(html), MAX_HTML_SUMMARY_CHARS);
    if !visible.is_empty() {
        return Some(visible);
    }
    title
}

pub(crate) fn summarize_html(html: &str, status: u16) -> String {
    let reason = reqwest::StatusCode::from_u16(status).ok().and_then(|code| code.canonical_reason());
    match extract_html_summary(html) {
        Some(summary) if status > 0 => {
            let code_str = status.to_string();
            if summary.starts_with(&code_str) {
                summary
            } else if reason.is_some_and(|r| summary.eq_ignore_ascii_case(r)) {
                format!("{status} {summary}")
            } else {
                format!("The server answered {status} ({summary})")
            }
        }
        Some(summary) => summary,
        None => match reason {
            Some(reason) => format!("The server answered {status} {reason}"),
            None => format!("The server answered {status}"),
        },
    }
}

fn sanitize_plain(raw: &str, status: u16) -> String {
    let text = collapse_and_cap(raw, MAX_ERROR_CHARS);
    if text.is_empty() { format!("The server answered {status}") } else { text }
}


impl fmt::Display for ApiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ApiError {}

impl From<TokenError> for ApiError {
    fn from(error: TokenError) -> Self {
        match error {
            TokenError::SignInAgain(message) => Self::new(401, message),
            TokenError::Failed(message) => Self::new(0, message),
        }
    }
}

/// The error answer Google and Graph share: `{"error": {"message": …}}`, plus Google's
/// `status` and `errors[].reason`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ErrorBody {
    error: Option<ErrorDetail>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct ErrorDetail {
    #[serde(default)]
    code: Option<serde_json::Value>,
    message: Option<String>,
    status: Option<String>,
    errors: Option<Vec<ErrorReason>>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct ErrorReason {
    reason: Option<String>,
}

impl ErrorBody {
    pub fn parse(body: &[u8]) -> Option<Self> {
        serde_json::from_slice(body).ok()
    }

    pub fn message(&self) -> Option<String> {
        self.error.as_ref()?.message.clone().filter(|message| !message.trim().is_empty())
    }

    pub fn code(&self) -> Option<String> {
        let code = self.error.as_ref()?.code.as_ref()?.as_str()?.trim();
        (!code.is_empty() && !code.eq_ignore_ascii_case("UnknownError")).then(|| code.to_string())
    }

    /// Gmail's "Too many concurrent requests for user": more of the user's requests ran at once,
    /// from every client of the account, than Gmail takes. Its reason is `rateLimitExceeded`
    /// like a quota refusal; only the message tells them apart.
    fn is_concurrency_limit(&self) -> bool {
        self.message().is_some_and(|message| message.to_ascii_lowercase().contains("concurrent requests"))
    }

    /// Google refuses over-quota requests with 403 and one of these reasons; nothing ran.
    fn is_rate_limit(&self) -> bool {
        let Some(error) = &self.error else { return false };
        error.status.as_deref() == Some("RESOURCE_EXHAUSTED")
            || error.errors.iter().flatten().any(|reason| {
                matches!(reason.reason.as_deref(), Some("rateLimitExceeded" | "userRateLimitExceeded" | "quotaExceeded"))
            })
    }
}

/// Why a refused request may be sent again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retry {
    /// 429, or Google's 403 rate-limit reasons: refused for load, nothing ran.
    Throttled,
    /// 429 "Too many concurrent requests for user": too many of the user's requests ran at
    /// once; nothing ran, and the quota is not the cause.
    Crowded,
    /// 5xx: the provider failed, perhaps after running it.
    ServerError,
}

/// How an answer of `status` with error answer `body` may be repeated; nil when it may not.
pub fn retry(status: u16, body: &[u8]) -> Option<Retry> {
    match status {
        429 | 403 if ErrorBody::parse(body).is_some_and(|body| body.is_concurrency_limit()) => Some(Retry::Crowded),
        429 => Some(Retry::Throttled),
        403 if ErrorBody::parse(body).is_some_and(|body| body.is_rate_limit()) => Some(Retry::Throttled),
        500..=599 => Some(Retry::ServerError),
        _ => None,
    }
}

/// Attempts at a request the provider keeps throttling before giving up.
const RATE_LIMIT_ATTEMPTS: u32 = 6;

/// How long a request waits out rate limiting, all its attempts together, before it fails with
/// [`ApiError::rate_limited`]: someone waiting on a list learns why within seconds instead of
/// meeting a timeout (MS-537); background work, which nobody watches, waits longer.
fn patience(priority: Priority) -> Duration {
    match priority {
        Priority::Interactive => Duration::from_secs(10),
        Priority::Background => Duration::from_secs(30),
    }
}

/// The longest rate limiting a provider is taken at its word for.
const MAX_THROTTLE: Duration = Duration::from_secs(3600);

/// How long to wait before the attempt after `attempt`: the provider's Retry-After (seconds),
/// else the time Google's message names ("User-rate limit exceeded. Retry after
/// 2026-12-18T08:12:34.567Z"), else exponential from half a second, capped at 8 s.
fn retry_delay(attempt: u32, retry_after: Option<f64>, body: &[u8]) -> Duration {
    retry_after
        .map(|seconds| Duration::from_secs_f64(seconds.min(MAX_THROTTLE.as_secs_f64())))
        .or_else(|| retry_after_in_body(body))
        .unwrap_or_else(|| Duration::from_millis((500u64 << (attempt - 1).min(5)).min(8000)))
        .min(MAX_THROTTLE)
}

/// How long a request of `priority` refused because too many of the user's requests ran at
/// once waits before `attempt + 1`: what the provider asks, else interactive requests go again
/// after 0.5, 1, 2… s as `retry_delay` and background ones step further aside, 2, 4, 8, 16 s
/// with up to a quarter more at random, so devices sharing the account don't come back together
/// (MS-552).
fn crowded_delay(priority: Priority, attempt: u32, retry_after: Option<f64>, body: &[u8]) -> Duration {
    if priority == Priority::Interactive || retry_after.is_some() || retry_after_in_body(body).is_some() {
        return retry_delay(attempt, retry_after, body);
    }
    let base = 2000u64 << (attempt - 1).min(3);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |now| now.subsec_nanos());
    Duration::from_millis(base + u64::from(nanos) % (base / 4 + 1))
}

/// A Retry-After header's wait in seconds: a number, or an HTTP date.
fn retry_after_seconds(value: &str) -> Option<f64> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<f64>() {
        return seconds.is_finite().then_some(seconds.max(0.0));
    }
    let at = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    Some((at.with_timezone(&chrono::Utc) - chrono::Utc::now()).num_milliseconds().max(0) as f64 / 1000.0)
}

/// The wait until the time a Google error message names ("Retry after <RFC 3339 time>").
fn retry_after_in_body(body: &[u8]) -> Option<Duration> {
    static RETRY_AFTER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)retry after (\d{4}-\d{2}-\d{2}T[0-9:.]+(?:Z|[+-]\d{2}:\d{2}))").unwrap());
    let message = ErrorBody::parse(body)?.message()?;
    let at = chrono::DateTime::parse_from_rfc3339(&RETRY_AFTER.captures(&message)?[1]).ok()?;
    (at.with_timezone(&chrono::Utc) - chrono::Utc::now()).to_std().ok()
}

/// Who refused `url`, for rate-limit messages: the Google or Microsoft API it names, else
/// `fallback`.
fn service_for(url: &str, fallback: &'static str) -> &'static str {
    let host = reqwest::Url::parse(url).ok().and_then(|url| url.host_str().map(str::to_ascii_lowercase));
    match host.as_deref() {
        Some("gmail.googleapis.com") => "Gmail",
        Some("chat.googleapis.com") => "Google Chat",
        Some("people.googleapis.com") => "Google Contacts",
        Some("www.googleapis.com") if url.contains("/calendar/") => "Google Calendar",
        Some("graph.microsoft.com") => "Outlook",
        _ => fallback,
    }
}

/// Hard Tokio timeout wrapping each HTTP attempt (above `HTTP`'s 30 s client timeout) so a
/// stalled hyper/h2 future can never hold a concurrency permit indefinitely (MS-521).
const REQUEST_HARD_TIMEOUT: Duration = Duration::from_secs(35);

/// One request: method, URL, headers and body.
#[derive(Clone, Debug)]
pub struct Request {
    pub method: reqwest::Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

impl Request {
    pub fn get(url: impl Into<String>) -> Self {
        Self { method: reqwest::Method::GET, url: url.into(), headers: Vec::new(), body: None }
    }

    pub fn post(url: impl Into<String>, content_type: &str, body: Vec<u8>) -> Self {
        Self {
            method: reqwest::Method::POST,
            url: url.into(),
            headers: vec![("Content-Type".into(), content_type.into())],
            body: Some(body),
        }
    }

    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    fn host(&self) -> String {
        reqwest::Url::parse(&self.url).ok().and_then(|url| url.host_str().map(String::from)).unwrap_or_else(|| "the server".into())
    }
}

/// An answer in the 200s.
pub struct Response {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

/// A client that times out every request after `timeout`, sending `user_agent` when given. Every
/// HTTP client of the engine is made here.
pub(crate) fn client(timeout: Duration, user_agent: Option<&str>) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(timeout.min(Duration::from_secs(15)))
        .tcp_keepalive(Duration::from_secs(30))
        .http2_keep_alive_interval(Duration::from_secs(30))
        .http2_keep_alive_timeout(Duration::from_secs(15))
        .http2_keep_alive_while_idle(true)
        .pool_max_idle_per_host(8);
    if let Some(user_agent) = user_agent {
        builder = builder.user_agent(user_agent);
    }
    builder.build().expect("the HTTP client builds")
}

/// One HTTP client for every account and for OAuth token requests: connections and TLS sessions
/// are shared, and every request times out after 30 s. Made at the first request, as loading the
/// system's root certificates takes a while (~75 ms), which engine start should not wait for.
pub(crate) static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| client(Duration::from_secs(30), None));

/// `name=value&…` with values percent-encoded (RFC 3986 unreserved characters kept), names as
/// they are (Graph's `$select` keeps its `$`).
pub fn form_encoded<N: fmt::Display, V: AsRef<str>>(fields: impl IntoIterator<Item = (N, V)>) -> String {
    fields.into_iter().map(|(name, value)| format!("{name}={}", percent_encoded(value.as_ref()))).collect::<Vec<_>>().join("&")
}

const UNRESERVED: &percent_encoding::AsciiSet =
    &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

/// Everything but the unreserved characters as `%XX`: safe as a path segment or query value.
pub fn percent_encoded(text: &str) -> String {
    percent_encoding::utf8_percent_encode(text, UNRESERVED).to_string()
}

/// `base` + `path`, then `query` form-encoded.
pub fn url(base: &str, path: &str, query: &[(&str, &str)]) -> String {
    if query.is_empty() { format!("{base}{path}") } else { format!("{base}{path}?{}", form_encoded(query.iter().copied())) }
}

/// A page size query value kept within the provider's 1…`max`.
pub fn page_size(requested: usize, max: usize) -> String {
    requested.clamp(1, max).to_string()
}

/// A provider's per-user quota as a token bucket: each request spends its cost, waiting while
/// the bucket is low. Background requests leave `reserve` units for interactive ones. A refusal
/// for load pauses and empties it.
pub struct QuotaBudget {
    capacity: f64,
    per_second: f64,
    reserve: f64,
    state: Mutex<BudgetState>,
}

struct BudgetState {
    available: f64,
    updated: Instant,
    paused_until: Instant,
}

impl QuotaBudget {
    /// Maximum units one Gmail batch request may spend, so no batch exceeds the burst.
    pub const GMAIL_BATCH_UNITS: u32 = 1000;

    pub fn new(per_minute: u32, burst: u32, reserve: u32) -> Self {
        let now = Instant::now();
        Self {
            capacity: f64::from(burst),
            per_second: f64::from(per_minute) / 60.0,
            reserve: f64::from(reserve),
            state: Mutex::new(BudgetState { available: f64::from(burst), updated: now, paused_until: now }),
        }
    }

    /// Gmail's per-user quota as Google publishes it since 2026-05-01: 6,000 units a minute,
    /// `messages.get` 20 units (60 with `format=full`), every request's cost from the table at
    /// <https://developers.google.com/workspace/gmail/api/reference/quota> (MS-356). In any
    /// minute at most `per_minute + burst` units go out: 4,500 + 1,200 stays under 6,000, and the
    /// 150-unit reserve leaves room for message opens while a 1,000-unit batch runs.
    pub fn gmail() -> Self {
        Self::new(4500, 1200, 150)
    }

    /// Nothing is spent for `delay`, and the bucket refills from empty afterwards.
    pub async fn pause(&self, delay: Duration) {
        let mut state = self.state.lock().await;
        let until = Instant::now() + delay;
        if until > state.paused_until {
            state.paused_until = until;
        }
        state.available = 0.0;
        state.updated = state.paused_until;
    }

    /// Spends `cost`, waiting while the bucket is low. A pause is waited out only when it ends
    /// within `patience`; otherwise this answers at once with the pause's end.
    pub async fn spend(&self, cost: u32, priority: Priority, patience: Duration) -> Result<(), Instant> {
        let cost = f64::from(cost).min(self.capacity);
        let floor = if priority == Priority::Background { self.reserve } else { 0.0 };
        let deadline = Instant::now().checked_add(patience);
        loop {
            let wait = {
                let mut state = self.state.lock().await;
                let now = Instant::now();
                if now < state.paused_until {
                    if deadline.is_some_and(|deadline| state.paused_until > deadline) {
                        return Err(state.paused_until);
                    }
                    state.paused_until - now
                } else {
                    let elapsed = now.saturating_duration_since(state.updated).as_secs_f64();
                    state.updated = now;
                    state.available = self.capacity.min(state.available + self.per_second * elapsed);
                    if state.available - cost >= floor
                        || (floor > 0.0 && cost > self.capacity - floor && state.available >= self.capacity)
                    {
                        state.available -= cost;
                        return Ok(());
                    }
                    let target = if floor > 0.0 && cost > self.capacity - floor { self.capacity } else { cost + floor };
                    let missing = target - state.available;
                    Duration::from_millis((missing / self.per_second * 1000.0) as u64 + 5)
                }
            };
            tokio::time::sleep(wait).await;
        }
    }
}

/// Gmail sub-requests in flight at once per account, interactive and background: a batch counts
/// each of its parts, as Gmail runs them at once. Gmail refuses a user's requests past an
/// unpublished number running at once, counting every client of the account ("Too many
/// concurrent requests for user": a 50-part batch had 12 parts refused while the app ran,
/// MS-546), so a batch carries at most its priority's share and the two together stay well
/// under that. Gmail's quota, not these, bounds throughput: 75 units a second is under four
/// 20-unit `messages.get` a second.
const GMAIL_PARTS: (u32, u32) = (20, 10);

/// The most background sub-requests in flight while interactive requests of the same account
/// wait or run (MS-552).
const YIELDING_PARTS: u32 = 2;

/// How long a crowded background share stays shrunk before it grows again.
const CROWDED_CALM: Duration = Duration::from_secs(30);

/// Crowded refusals within this of the last halving belong to the same crowd and halve no
/// further: one batch's refused parts arrive together.
const CROWDED_SAME: Duration = Duration::from_secs(1);

/// Sub-requests one lane has in flight, against a limit that may move (MS-552): an adaptive
/// lane (Gmail's background) halves its limit when the account is crowded, keeps it for
/// `CROWDED_CALM`, then grows it by one per successful batch back to `most`.
struct Parts {
    most: u32,
    adaptive: bool,
    state: std::sync::Mutex<PartsState>,
    /// Woken whenever parts are freed or the limit may have grown.
    changed: Notify,
}

struct PartsState {
    in_flight: u32,
    limit: u32,
    /// When the limit last halved; it grows again only `CROWDED_CALM` after.
    halved: Option<Instant>,
}

/// Parts held by one request, given back when it ends.
struct PartsPermit<'a> {
    parts: &'a Parts,
    taken: u32,
}

impl Drop for PartsPermit<'_> {
    fn drop(&mut self) {
        self.parts.state.lock().unwrap().in_flight -= self.taken;
        self.parts.changed.notify_waiters();
    }
}

impl Parts {
    fn new(most: u32, adaptive: bool) -> Self {
        let state = PartsState { in_flight: 0, limit: most, halved: None };
        Self { most, adaptive, state: std::sync::Mutex::new(state), changed: Notify::new() }
    }

    /// The most parts in flight now; at most `YIELDING_PARTS` when `yielding`.
    fn limit(&self, yielding: bool) -> u32 {
        let limit = self.state.lock().unwrap().limit;
        if yielding { limit.min(YIELDING_PARTS) } else { limit }
    }

    /// Takes `parts` (at most the current limit) once they fit under the limit; `yielding`
    /// says, each time it looks, whether interactive requests wait or run.
    async fn acquire(&self, parts: u32, yielding: impl Fn() -> bool) -> PartsPermit<'_> {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut state = self.state.lock().unwrap();
                let limit = if yielding() { state.limit.min(YIELDING_PARTS) } else { state.limit };
                let taken = parts.clamp(1, limit);
                if state.in_flight + taken <= limit {
                    state.in_flight += taken;
                    return PartsPermit { parts: self, taken };
                }
            }
            changed.await;
        }
    }

    /// The account's user had too many requests running: halve the limit, at least 1.
    fn crowded(&self) {
        if !self.adaptive {
            return;
        }
        let mut state = self.state.lock().unwrap();
        let now = Instant::now();
        if state.halved.is_some_and(|halved| now.saturating_duration_since(halved) < CROWDED_SAME) {
            return;
        }
        state.limit = (state.limit / 2).max(1);
        state.halved = Some(now);
    }

    /// A batch went through uncrowded: grow the limit by one once the calm period is over.
    fn succeeded(&self) {
        if !self.adaptive {
            return;
        }
        let mut state = self.state.lock().unwrap();
        if state.limit >= self.most || state.halved.is_some_and(|halved| halved.elapsed() < CROWDED_CALM) {
            return;
        }
        state.limit += 1;
        drop(state);
        self.changed.notify_waiters();
    }
}

/// One priority's share of an account's connections.
struct Lane {
    requests: Semaphore,
    /// Sub-requests in flight, for providers that count a batch's parts (Gmail); None: a batch
    /// counts once.
    parts: Option<Parts>,
}

impl Lane {
    fn new(requests: usize, parts: Option<Parts>) -> Self {
        Self { requests: Semaphore::new(requests), parts }
    }
}

/// Counts an interactive request as waiting or running until dropped.
struct Busy<'a>(&'a Api);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        if self.0.interactive_busy.fetch_sub(1, Ordering::SeqCst) == 1
            && let Some(parts) = &self.0.background.parts
        {
            parts.changed.notify_waiters();
        }
    }
}

/// Authorized requests for one account.
pub struct Api {
    pub account: String,
    tokens: Arc<Tokens>,
    /// Gmail's per-user quota; only requests with a cost spend it or pause it.
    budget: Option<QuotaBudget>,
    interactive: Lane,
    background: Lane,
    /// Interactive requests waiting for a slot or in flight: background parts yield to them.
    interactive_busy: AtomicUsize,
    /// Who refused, in rate-limit messages, when the URL doesn't name a known API.
    service: &'static str,
}

impl Api {
    /// Outlook refuses more than four requests at once per mailbox, so Graph accounts take 3 + 1;
    /// Gmail takes 6 + 3 requests carrying at most `GMAIL_PARTS` sub-requests, with its quota
    /// budget.
    pub fn gmail(account: &str, tokens: Arc<Tokens>) -> Self {
        let interactive = Lane::new(6, Some(Parts::new(GMAIL_PARTS.0, false)));
        let background = Lane::new(3, Some(Parts::new(GMAIL_PARTS.1, true)));
        Self::new(account, tokens, Some(QuotaBudget::gmail()), interactive, background, "Gmail")
    }

    pub fn graph(account: &str, tokens: Arc<Tokens>) -> Self {
        Self::new(account, tokens, None, Lane::new(3, None), Lane::new(1, None), "Outlook")
    }

    fn new(
        account: &str,
        tokens: Arc<Tokens>,
        budget: Option<QuotaBudget>,
        interactive: Lane,
        background: Lane,
        service: &'static str,
    ) -> Self {
        Self { account: account.into(), tokens, budget, interactive, background, service, interactive_busy: AtomicUsize::new(0) }
    }

    fn lane(&self, priority: Priority) -> &Lane {
        if priority == Priority::Interactive { &self.interactive } else { &self.background }
    }

    fn yielding(&self, priority: Priority) -> bool {
        priority == Priority::Background && self.interactive_busy.load(Ordering::SeqCst) > 0
    }

    /// The most sub-requests one batch of `priority` should carry now: its lane's current
    /// share of sub-requests in flight, capped at `most`.
    pub fn batch_parts(&self, priority: Priority, most: usize) -> usize {
        let lane = self.lane(priority);
        lane.parts.as_ref().map_or(most, |parts| most.min(parts.limit(self.yielding(priority)) as usize)).max(1)
    }

    /// Too many of the user's requests ran at once: background work makes room (MS-552).
    fn crowded(&self) {
        if let Some(parts) = &self.background.parts {
            parts.crowded();
        }
    }

    /// A request or batch of `priority` went through without being crowded.
    fn uncrowded(&self, priority: Priority) {
        if priority == Priority::Background
            && let Some(parts) = &self.background.parts
        {
            parts.succeeded();
        }
    }

    /// A current access token for this account, refreshing if expired.
    pub async fn token(&self) -> Result<String, ApiError> {
        self.tokens.token(&self.account).await.map_err(ApiError::from)
    }

    /// Drops `token` after a provider refused it so the next `token()` refreshes.
    pub fn reject_token(&self, token: &str) {
        self.tokens.reject(token, &self.account);
    }

    /// GETs `url` and decodes its JSON answer.
    pub async fn get<T: DeserializeOwned>(&self, url: &str, priority: Priority, cost: u32) -> Result<T, ApiError> {
        self.decode(Request::get(url), priority, cost).await
    }

    pub async fn decode<T: DeserializeOwned>(
        &self,
        request: Request,
        priority: Priority,
        cost: u32,
    ) -> Result<T, ApiError> {
        self.decode_with(request, priority, None, cost).await
    }

    /// Like [`Self::decode`], marking the request repeatable on 5xx / connect drops (e.g. a
    /// read-only Graph `POST $batch`).
    pub async fn decode_idempotent<T: DeserializeOwned>(
        &self,
        request: Request,
        priority: Priority,
        cost: u32,
    ) -> Result<T, ApiError> {
        self.decode_with(request, priority, Some(true), cost).await
    }

    async fn decode_with<T: DeserializeOwned>(
        &self,
        request: Request,
        priority: Priority,
        idempotent: Option<bool>,
        cost: u32,
    ) -> Result<T, ApiError> {
        let host = request.host();
        let response = self.send(request, priority, idempotent, cost).await?;
        serde_json::from_slice(&response.body).map_err(|error| {
            let head = &response.body[..response.body.len().min(1024)];
            if is_html_content_type(response.content_type.as_deref()) || is_html_text(&String::from_utf8_lossy(head)) {
                ApiError::unexpected_html(&host, response.status, &response.body)
            } else {
                ApiError::unexpected_answer(&host, error)
            }
        })
    }

    /// Sends `request`; any status outside 200–299 fails. `idempotent` defaults to every
    /// method but POST. `cost` is the request's units of the provider's per-user quota.
    pub async fn send(
        &self,
        request: Request,
        priority: Priority,
        idempotent: Option<bool>,
        cost: u32,
    ) -> Result<Response, ApiError> {
        self.send_parts(request, priority, idempotent, cost, 1).await
    }

    /// Like [`Self::send`] for a batch request carrying `parts` sub-requests, which count
    /// against the lane's sub-requests in flight where the provider counts them.
    pub async fn send_parts(
        &self,
        request: Request,
        priority: Priority,
        idempotent: Option<bool>,
        cost: u32,
        parts: usize,
    ) -> Result<Response, ApiError> {
        let repeatable = idempotent.unwrap_or(request.method != reqwest::Method::POST);
        let lane = self.lane(priority);
        let _busy = (priority == Priority::Interactive).then(|| {
            self.interactive_busy.fetch_add(1, Ordering::SeqCst);
            Busy(self)
        });
        let patience = patience(priority);
        let mut refreshed = false;
        let mut attempt = 0u32;
        // Time spent waiting out rate limiting so far.
        let mut throttled = Duration::ZERO;
        loop {
            attempt += 1;
            if let Some(budget) = &self.budget
                && cost > 0
                && let Err(until) = budget.spend(cost, priority, patience.saturating_sub(throttled)).await
            {
                return Err(ApiError::rate_limited(self.service, until.saturating_duration_since(Instant::now())));
            }
            let token = self.tokens.token(&self.account).await.map_err(ApiError::from)?;
            // Hold the concurrency permit only across the actual HTTP round-trip, never across
            // quota waits, token refreshes, or retry backoffs so one retrying request cannot
            // starve sibling requests on the same account (MS-521).
            let transport = {
                let cancelled = |_| ApiError::new(0, "The request was cancelled.");
                let _parts = match &lane.parts {
                    Some(lane_parts) => Some(lane_parts.acquire(parts as u32, || self.yielding(priority)).await),
                    None => None,
                };
                let _permit = lane.requests.acquire().await.map_err(cancelled)?;
                let mut builder = HTTP.request(request.method.clone(), &request.url).bearer_auth(&token);
                for (name, value) in &request.headers {
                    builder = builder.header(name, value);
                }
                if let Some(body) = &request.body {
                    builder = builder.body(body.clone());
                }
                tokio::time::timeout(REQUEST_HARD_TIMEOUT, async move {
                    let response = builder.send().await?;
                    let status = response.status().as_u16();
                    let header = |name: &str| response.headers().get(name).and_then(|value| value.to_str().ok()).map(String::from);
                    let content_type = header("content-type");
                    let retry_after = header("retry-after").and_then(|value| retry_after_seconds(&value));
                    let body = response.bytes().await?.to_vec();
                    Ok::<_, reqwest::Error>((status, content_type, retry_after, body))
                })
                .await
            };
            let (status, content_type, retry_after, body) = match transport {
                Ok(Ok(reply)) => reply,
                // A timeout already waited the client's whole 30 s: no second wait.
                Ok(Err(error))
                    if repeatable && attempt < 3 && !error.is_timeout() && (error.is_connect() || error.is_request()) =>
                {
                    tokio::time::sleep(Duration::from_millis(300 * u64::from(attempt))).await;
                    continue;
                }
                Ok(Err(error)) => return Err(ApiError::new(0, network_message(&error))),
                Err(_) => return Err(ApiError::new(0, "The request timed out.")),
            };
            match status {
                200..=299 => {
                    // A batch's own parts may still be crowded: `batch` judges those.
                    if parts <= 1 {
                        self.uncrowded(priority);
                    }
                    return Ok(Response { status, content_type, body });
                }
                401 if !refreshed => {
                    refreshed = true;
                    self.tokens.reject(&token, &self.account);
                }
                _ => match retry(status, &body) {
                    Some(Retry::Throttled) => {
                        let delay = retry_delay(attempt, retry_after, &body);
                        // Only Gmail's own refusals pause its quota: Chat or Calendar limiting
                        // the account leave mail alone (MS-537).
                        if cost > 0
                            && let Some(budget) = &self.budget
                        {
                            budget.pause(delay).await;
                        }
                        if attempt >= RATE_LIMIT_ATTEMPTS || throttled + delay > patience {
                            return Err(ApiError::rate_limited(service_for(&request.url, self.service), delay));
                        }
                        throttled += delay;
                        tokio::time::sleep(delay).await;
                    }
                    // Too many of the user's requests ran at once: this one alone waits and
                    // goes again; the quota is fine, so other requests carry on (MS-546).
                    Some(Retry::Crowded) => {
                        self.crowded();
                        let delay = crowded_delay(priority, attempt, retry_after, &body);
                        if attempt >= RATE_LIMIT_ATTEMPTS || throttled + delay > patience {
                            return Err(ApiError::rate_limited(service_for(&request.url, self.service), delay));
                        }
                        throttled += delay;
                        tokio::time::sleep(delay).await;
                    }
                    // A server error repeats only a request that may run twice, and is no sign
                    // of load: the budget keeps spending.
                    Some(Retry::ServerError) if repeatable && attempt < 4 => {
                        tokio::time::sleep(retry_delay(attempt, retry_after, &[]).min(Duration::from_secs(30))).await;
                    }
                    _ => return Err(ApiError::from_response(status, content_type.as_deref(), &body)),
                },
            }
        }
    }

    /// Sends `items` `size` at a time, one chunk after another: `send` sends one chunk, its items
    /// numbered from 1, as one batch request and answers what each sub-request got. Sub-requests
    /// refused for load, or left unanswered, are sent again after the longest wait among them
    /// (`retry_delay`), until none are left; server errors too when the sub-requests are
    /// `repeatable`. Only quota refusals pause the account's budget, for the longest wait they
    /// ask: sub-requests refused because too many ran at once, unanswered or failed leave the
    /// account's other requests alone (MS-546); those refused because too many ran at once
    /// make the account's background work give way (MS-552), and a background chunk carries
    /// at most the background lane's current share (`batch_parts`), `size` at most. A chunk
    /// whose waits would outlast the
    /// `priority`'s patience fails with [`ApiError::rate_limited`]. `answered` takes every other
    /// answer, the successful ones included; its error fails the whole batch.
    #[allow(clippy::too_many_arguments, reason = "each is one aspect of the batch")]
    pub async fn batch<Item, Send, Fut>(
        &self,
        items: Vec<Item>,
        size: usize,
        service: &str,
        repeatable: bool,
        priority: Priority,
        send: Send,
        mut answered: impl FnMut(Item, Part) -> Result<(), ApiError>,
    ) -> Result<(), ApiError>
    where
        Item: Clone,
        Send: Fn(Vec<(usize, Item)>) -> Fut,
        Fut: Future<Output = Result<Vec<Part>, ApiError>>,
    {
        let patience = patience(priority);
        let mut items = items.into_iter().peekable();
        while items.peek().is_some() {
            let size = self.batch_parts(priority, size.max(1));
            let mut pending: Vec<(usize, Item)> = items.by_ref().take(size).enumerate().map(|(index, item)| (index + 1, item)).collect();
            let mut attempt = 0;
            let mut throttled = Duration::ZERO;
            while !pending.is_empty() {
                attempt += 1;
                let mut delay: Option<Duration> = None;
                let mut quota: Option<Duration> = None;
                let mut crowded = false;
                for part in send(pending.clone()).await? {
                    let Some(index) = pending.iter().position(|(number, _)| *number == part.number) else { continue };
                    let reason = retry(part.status, &part.body);
                    if matches!(reason, Some(Retry::Throttled | Retry::Crowded))
                        || (reason == Some(Retry::ServerError) && repeatable)
                    {
                        let wait = if reason == Some(Retry::Crowded) {
                            crowded = true;
                            crowded_delay(priority, attempt, part.retry_after, &part.body)
                        } else {
                            retry_delay(attempt, part.retry_after, &part.body)
                        };
                        delay = Some(delay.map_or(wait, |longest| longest.max(wait)));
                        if reason == Some(Retry::Throttled) {
                            quota = Some(quota.map_or(wait, |longest| longest.max(wait)));
                        }
                        continue;
                    }
                    let (_, item) = pending.remove(index);
                    answered(item, part)?;
                }
                if crowded {
                    self.crowded();
                } else {
                    self.uncrowded(priority);
                }
                if pending.is_empty() {
                    break;
                }
                let delay = delay.unwrap_or_else(|| retry_delay(attempt, None, &[]));
                if let Some(budget) = &self.budget
                    && let Some(quota) = quota
                {
                    budget.pause(quota).await;
                }
                if attempt >= RATE_LIMIT_ATTEMPTS || throttled + delay > patience {
                    return Err(ApiError::rate_limited(service, delay));
                }
                throttled += delay;
                tokio::time::sleep(delay).await;
            }
        }
        Ok(())
    }
}

fn network_message(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "The request timed out.".into()
    } else if error.is_connect() {
        "Could not connect to the server.".into()
    } else {
        let mut message = error.to_string();
        let mut source = std::error::Error::source(error);
        while let Some(inner) = source {
            message = format!("{message}: {inner}");
            source = inner.source();
        }
        message
    }
}

// MARK: - Listings

/// One page of a listing: what it holds and where the next page is.
pub trait Listing {
    type Item;
    /// The next page's URL, nil on the last page; `first` is the first page's.
    fn next(&self, first: &str) -> Option<String>;
    fn items(self) -> Vec<Self::Item>;
}

/// A page of a Google listing. Google names a listing's items after what they are, so `items`
/// answers to each of those names; the next page is the first one with the page's token.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GooglePage<T> {
    #[serde(
        alias = "messages",
        alias = "history",
        alias = "spaces",
        alias = "memberships",
        alias = "connections",
        alias = "otherContacts",
        alias = "people"
    )]
    pub items: Option<Vec<T>>,
    pub next_page_token: Option<String>,
}

impl<T> GooglePage<T> {
    /// The next page's token; Chat answers an empty one on the last page.
    pub fn token(&self) -> Option<&str> {
        self.next_page_token.as_deref().filter(|token| !token.is_empty())
    }
}

impl<T> Listing for GooglePage<T> {
    type Item = T;

    fn next(&self, first: &str) -> Option<String> {
        let separator = if first.contains('?') { '&' } else { '?' };
        self.token().map(|token| format!("{first}{separator}pageToken={}", percent_encoded(token)))
    }

    fn items(self) -> Vec<T> {
        self.items.unwrap_or_default()
    }
}

/// A page of a Graph listing: `value`, and the next page's whole URL.
#[derive(Deserialize)]
pub struct GraphPage<T> {
    pub value: Vec<T>,
    #[serde(rename = "@odata.nextLink")]
    pub next: Option<String>,
}

impl<T> Listing for GraphPage<T> {
    type Item = T;

    fn next(&self, _first: &str) -> Option<String> {
        self.next.clone()
    }

    fn items(self) -> Vec<T> {
        self.value
    }
}

/// Every page of a listing from `first`, at most `limit` pages: `fetch` reads one (nil: the
/// provider refused it, which ends the listing). Nil when the first page was refused.
pub async fn pages<Page, Fetch, Fut>(first: String, limit: usize, fetch: Fetch) -> Result<Option<Vec<Page::Item>>, ApiError>
where
    Page: Listing,
    Fetch: Fn(String) -> Fut,
    Fut: Future<Output = Result<Option<Page>, ApiError>>,
{
    let mut found = Vec::new();
    let mut url = first.clone();
    for index in 0..limit {
        let Some(page) = fetch(url).await? else { return Ok((index > 0).then_some(found)) };
        let following = page.next(&first);
        found.extend(page.items());
        match following {
            Some(following) => url = following,
            None => break,
        }
    }
    Ok(Some(found))
}

// MARK: - Batch answers

/// What one sub-request of a batch got: its number in the batch, its status, how long it asks
/// to wait before the next attempt and its body.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub number: usize,
    pub status: u16,
    pub retry_after: Option<f64>,
    pub body: Vec<u8>,
}

/// Splits a multipart/mixed batch answer (Google's) into its HTTP responses; the number comes
/// from the `Content-ID` (`<response-m3>`) of the sub-request each answers.
pub fn multipart_parts(data: &[u8], boundary: &str) -> Vec<Part> {
    static CONTENT_ID: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"(?i)content-id:\s*<[^>]*?(\d+)>").unwrap());
    let text = String::from_utf8_lossy(data).replace("\r\n", "\n");
    let mut parts = Vec::new();
    for chunk in text.split(&format!("--{boundary}")).skip(1) {
        if chunk.starts_with("--") {
            break;
        }
        let Some((headers, response)) = chunk.split_once("\n\n") else { continue };
        let Some(number) = CONTENT_ID.captures(headers).and_then(|found| found[1].parse().ok()) else { continue };
        let status_line = response.split('\n').next().unwrap_or("");
        let Some(status) = status_line.split(' ').filter(|piece| !piece.is_empty()).nth(1).and_then(|code| code.parse().ok())
        else {
            continue;
        };
        let body = response.split_once("\n\n").map_or("", |(_, body)| body);
        parts.push(Part { number, status, retry_after: None, body: body.as_bytes().to_vec() });
    }
    parts
}

/// The sub-requests' answers of a JSON batch answer (Graph's `$batch`): `responses`, each with
/// its sub-request's `id`, `status`, `headers` and `body`.
pub fn json_parts(answer: &serde_json::Value) -> Vec<Part> {
    let Some(responses) = answer["responses"].as_array() else { return Vec::new() };
    responses
        .iter()
        .filter_map(|item| {
            let number = item["id"].as_str()?.parse().ok()?;
            let retry_after = item["headers"].as_object().and_then(|headers| {
                let (_, value) = headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("Retry-After"))?;
                retry_after_seconds(value.as_str()?)
            });
            let body = match &item["body"] {
                serde_json::Value::Null => Vec::new(),
                serde_json::Value::String(text) => text.as_bytes().to_vec(),
                other => serde_json::to_vec(other).expect("JSON encodes"),
            };

            Some(Part { number, status: item["status"].as_u64().unwrap_or(0) as u16, retry_after, body })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_refusals_like_the_swift_engine() {
        assert_eq!(retry(429, b""), Some(Retry::Throttled));
        let quota = br#"{"error":{"code":403,"message":"Quota","errors":[{"reason":"userRateLimitExceeded"}]}}"#;
        assert_eq!(retry(403, quota), Some(Retry::Throttled));
        assert_eq!(retry(403, br#"{"error":{"message":"Forbidden"}}"#), None);
        assert_eq!(retry(503, b""), Some(Retry::ServerError));
        assert_eq!(ApiError::from_body(404, br#"{"error":{"message":"Not Found"}}"#).message, "Not Found");
        assert_eq!(ApiError::from_body(502, b"").message, "The server answered 502");
        assert_eq!(form_encoded([("$select", "id,name"), ("q", "from:a b")]), "$select=id%2Cname&q=from%3Aa%20b");
        assert_eq!(form_encoded([("scope", "openid https://x/y"), ("a", "b~c-d.e_f*")]), "scope=openid%20https%3A%2F%2Fx%2Fy&a=b~c-d.e_f%2A");
    }

    #[test]
    fn summarizes_html_error_pages_and_distinguishes_transient_from_auth() {
        // 1. Standard nginx / Azure 502 Bad Gateway HTML.
        let bad_gateway = b"<html>\r\n<head><title>502 Bad Gateway</title></head>\r\n<body><center><h1>502 Bad Gateway</h1></center></body></html>";
        let err = ApiError::from_response(502, Some("text/html; charset=utf-8"), bad_gateway);
        assert_eq!(err.message, "502 Bad Gateway");
        assert!(err.is_html() && err.is_transient() && !err.needs_reauth());

        // 2. IIS / Exchange Online 503 Service Unavailable HTML.
        let iis_503 = b"<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01//EN\" \"http://www.w3.org/TR/html4/strict.dtd\"><HTML><HEAD><TITLE>Service Unavailable</TITLE></HEAD><BODY><h2>Service Unavailable</h2><p>HTTP Error 503.</p></BODY></HTML>";
        let err = ApiError::from_body(503, iis_503);
        assert_eq!(err.message, "503 Service Unavailable");
        assert!(err.is_html() && err.is_transient() && !err.needs_reauth());

        // 3. Azure Front Door 503 with generic <title>Error</title> and real message in <h2>.
        let front_door = b"<!DOCTYPE html><html><head><title>Error</title><style>body{margin:0;font-family:sans-serif}</style></head><body><h2>Our services aren&#39;t available right now</h2><p>Ref A: 1234</p></body></html>";
        let err = ApiError::from_body(503, front_door);
        assert_eq!(err.message, "The server answered 503 (Our services aren't available right now)");
        assert!(err.is_html() && err.is_transient());

        // 4. Cloudflare 403 challenge HTML (inline CSS + JS stripped, never raw HTML).
        let cf_403 = b"<!DOCTYPE html><html lang=\"en-US\"><head><title>Attention Required! | Cloudflare</title><style>body{background:#fff}</style><script>window._cf=1;</script></head><body><h1>Sorry, you have been blocked</h1></body></html>";
        let err = ApiError::from_response(403, Some("text/html"), cf_403);
        assert_eq!(err.message, "The server answered 403 (Attention Required! | Cloudflare)");
        assert!(err.is_html() && err.is_transient() && !err.needs_reauth());

        // 5. Cloudflare 520 HTML error page.
        let cf_520 = b"<!DOCTYPE html><html><head><title>graph.microsoft.com | 520: Web server is returning an unknown error</title></head><body></body></html>";
        let err = ApiError::from_body(520, cf_520);
        assert_eq!(err.message, "The server answered 520 (graph.microsoft.com | 520: Web server is returning an unknown error)");
        assert!(err.is_html() && err.is_transient());

        // 6. Microsoft Graph JSON error wrapping an HTML error page inside error.message.
        let wrapped = serde_json::json!({
            "error": {
                "code": "UnknownError",
                "message": "<!DOCTYPE html><html><head><title>502 Bad Gateway</title></head><body><h1>502 Bad Gateway</h1></body></html>"
            }
        });
        let err = ApiError::from_response(502, Some("application/json"), &serde_json::to_vec(&wrapped).unwrap());
        assert_eq!(err.message, "502 Bad Gateway");
        assert!(err.is_html() && err.is_transient());

        // 7. HTML 401 from an intermediate gateway is transient and does NOT mark credentials revoked,
        //    whereas a structured JSON 401 or empty 401 DOES require re-authentication.
        let html_401 = b"<!DOCTYPE html><html><head><title>401 Unauthorized</title></head><body></body></html>";
        let gateway_401 = ApiError::from_response(401, Some("text/html"), html_401);
        assert_eq!(gateway_401.message, "401 Unauthorized");
        assert!(gateway_401.is_html() && gateway_401.is_transient() && !gateway_401.needs_reauth());

        let json_401 = ApiError::from_body(401, br#"{"error":{"message":"InvalidAuthenticationToken"}}"#);
        assert_eq!(json_401.message, "InvalidAuthenticationToken");
        assert!(!json_401.is_html() && !json_401.is_transient() && json_401.needs_reauth());

        let empty_401 = ApiError::from_body(401, b"");
        assert!(!empty_401.is_html() && empty_401.needs_reauth());

        // 8. Script/style-only HTML falls back to HTTP status reason without leaking tags.
        let empty_html = b"<html><head><style>.a{color:red}</style></head><body><script>x=1</script></body></html>";
        let err = ApiError::from_response(504, Some("text/html"), empty_html);
        assert_eq!(err.message, "The server answered 504 Gateway Timeout");
        assert!(!err.message.contains('<'));

        // 9. Graph $batch string HTML sub-response body is unwrapped cleanly.
        let batch_answer = serde_json::json!({
            "responses": [{ "id": "1", "status": 503, "body": "<html><head><title>503 Service Unavailable</title></head></html>" }]
        });
        let parts = json_parts(&batch_answer);
        let err = ApiError::from_body(parts[0].status, &parts[0].body);
        assert_eq!(err.message, "503 Service Unavailable");
        assert!(err.is_html() && err.is_transient());

        // 10. Unexpected 200 HTML response (e.g. captive portal) is summarized cleanly.
        let portal = b"<!DOCTYPE html><html><head><title>Sign in to Wi-Fi</title></head><body>Login</body></html>";
        let err = ApiError::unexpected_html("graph.microsoft.com", 200, portal);
        assert_eq!(err.message, "Unexpected HTML response from graph.microsoft.com: Sign in to Wi-Fi");
        assert!(err.is_html());

        // 11. Multi-byte UTF-8 plain text is collapsed & capped on char boundaries; angle-bracketed
        //     addresses in plain text are not misclassified as HTML.
        let addr_err = ApiError::from_body(400, b"Unknown sender <alice@example.com>\nplease check");
        assert_eq!(addr_err.message, "Unknown sender <alice@example.com> please check");
        assert!(!addr_err.is_html());

        let long_zh = "网络网关错误".repeat(50);
        let capped = ApiError::from_body(500, long_zh.as_bytes());
        assert!(capped.message.ends_with('…'));
        assert!(!capped.message.contains('\u{FFFD}'));
        assert_eq!(capped.message.chars().count(), MAX_ERROR_CHARS + 1);
    }


    #[test]
    fn reads_google_and_graph_listings() {
        let page: GooglePage<u32> = serde_json::from_str(r#"{"messages":[1,2],"nextPageToken":"t/1","resultSizeEstimate":2}"#).unwrap();
        assert_eq!(page.next("https://x/m?q=a"), Some("https://x/m?q=a&pageToken=t%2F1".into()));
        assert_eq!(page.items(), [1, 2]);
        let page: GooglePage<u32> = serde_json::from_str(r#"{"otherContacts":[3],"nextPageToken":""}"#).unwrap();
        assert_eq!((page.next("https://x/c"), page.items()), (None, vec![3]));
        // Gmail's history page carries its history id beside the listing.
        #[derive(Deserialize)]
        struct History {
            #[serde(flatten)]
            records: GooglePage<u32>,
            #[serde(rename = "historyId")]
            history_id: String,
        }
        let page: History = serde_json::from_str(r#"{"history":[4],"nextPageToken":"n","historyId":"9"}"#).unwrap();
        assert_eq!((page.history_id.as_str(), page.records.next("https://x/h?a=b")), ("9", Some("https://x/h?a=b&pageToken=n".into())));
        assert_eq!(page.records.items(), [4]);
        let page: GraphPage<u32> = serde_json::from_str(r#"{"value":[5],"@odata.nextLink":"https://g/next"}"#).unwrap();
        assert_eq!((page.next("https://g/first"), page.items()), (Some("https://g/next".into()), vec![5]));
    }

    #[test]
    fn splits_batch_answers() {
        let body = "--b\r\nContent-Type: application/http\r\nContent-ID: <response-m2>\r\n\r\nHTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"id\":\"x\"}\r\n--b\r\nContent-ID: <response-m1>\r\n\r\nHTTP/1.1 404 Not Found\r\n\r\n{}\r\n--b\r\n\r\nHTTP/1.1 200 OK\r\n\r\n{}\r\n--b--\r\n";
        let parts = multipart_parts(body.as_bytes(), "b");
        assert_eq!(parts.len(), 2, "the part without a Content-ID is left out");
        assert_eq!((parts[0].number, parts[0].status, String::from_utf8_lossy(&parts[0].body).trim()), (2, 200, "{\"id\":\"x\"}"));
        assert_eq!((parts[1].number, parts[1].status), (1, 404));
        let answer = serde_json::json!({ "responses": [
            { "id": "2", "status": 429, "headers": { "retry-after": "3" } },
            { "id": "1", "status": 200, "body": { "categories": ["A"] } },
        ]});
        let parts = json_parts(&answer);
        assert_eq!((parts[0].number, parts[0].status, parts[0].retry_after, parts[0].body.is_empty()), (2, 429, Some(3.0), true));
        assert_eq!((parts[1].number, parts[1].retry_after, parts[1].body.as_slice()), (1, None, br#"{"categories":["A"]}"#.as_slice()));
    }

    /// An `Api` whose account is never asked for a token: `batch` sends nothing itself.
    fn tokenless_api() -> Api {
        let name = format!("mailstream-api-{}-{}", std::process::id(), crate::testkit::unique());
        let keychain = crate::keychain::Keychain::new(format!("dev.mailstream.test.{name}"), std::env::temp_dir().join(name));
        let oauth = Arc::new(crate::oauth::OAuth::new(crate::oauth::OAuthConfig::default()));
        let tokens = Tokens::new(keychain, oauth, crate::BuiltInClients::new(), std::collections::HashMap::new());
        Api::graph("me@x.com", Arc::new(tokens))
    }

    #[tokio::test(start_paused = true)]
    async fn batches_send_again_only_what_was_throttled_or_unanswered() {
        let api = tokenless_api();
        let sent: std::sync::Mutex<Vec<Vec<(usize, &str)>>> = Default::default();
        let send = |pending: Vec<(usize, &'static str)>| {
            let attempt = sent.lock().unwrap().len();
            sent.lock().unwrap().push(pending.clone());
            async move {
                let part = |number: usize, status: u16, retry_after: Option<f64>| Part { number, status, retry_after, body: b"{}".to_vec() };
                Ok(match attempt {
                    // a throttled for 2 s, b done, c unanswered.
                    0 => vec![part(1, 429, Some(2.0)), part(2, 200, None)],
                    // b answered again is no longer pending: left alone.
                    1 => vec![part(2, 200, None), part(1, 200, None), part(3, 200, None)],
                    // The next chunk: d fails for good, as servers errors do when not repeatable.
                    _ => vec![part(1, 503, None)],
                })
            }
        };
        let mut answered = Vec::new();
        let start = Instant::now();
        let error = api
            .batch(vec!["a", "b", "c", "d"], 3, "Microsoft Graph", false, Priority::Background, send, |item, part| {
                answered.push((item, part.status));
                if part.status == 200 { Ok(()) } else { Err(ApiError::new(part.status, "failed")) }
            })
            .await
            .unwrap_err();
        assert_eq!(error.status, 503);
        assert_eq!(answered, [("b", 200), ("a", 200), ("c", 200), ("d", 503)]);
        assert_eq!(*sent.lock().unwrap(), [vec![(1, "a"), (2, "b"), (3, "c")], vec![(1, "a"), (3, "c")], vec![(1, "d")]]);
        assert!(start.elapsed() >= Duration::from_secs(2), "waited the Retry-After");
    }

    /// MS-546: Gmail refusing a batch's parts because too many of the user's requests ran at
    /// once paused the account's whole quota, so background batches kept every interactive
    /// request waiting until its list timed out. Those parts now go again by themselves; only
    /// quota refusals pause the budget.
    #[tokio::test(start_paused = true)]
    async fn crowded_batch_parts_go_again_without_pausing_the_quota() {
        let crowded: &'static [u8] = br#"{"error":{"code":429,"message":"Too many concurrent requests for user.","errors":[{"message":"Too many concurrent requests for user.","domain":"usageLimits","reason":"rateLimitExceeded"}],"status":"RESOURCE_EXHAUSTED"}}"#;
        let quota: &'static [u8] =
            br#"{"error":{"code":429,"message":"User-rate limit exceeded.","errors":[{"reason":"rateLimitExceeded"}],"status":"RESOURCE_EXHAUSTED"}}"#;
        assert_eq!(retry(429, crowded), Some(Retry::Crowded));
        assert_eq!(retry(429, quota), Some(Retry::Throttled));
        // Parts 2 and 3 of a full chunk are refused with `body`; sent again, they go through.
        let refusing = |body: &'static [u8]| {
            move |pending: Vec<(usize, &'static str)>| {
                let full = pending.len() == 3;
                async move {
                    Ok(pending
                        .iter()
                        .map(|&(number, _)| {
                            let refused = full && number > 1;
                            let body = if refused { body.to_vec() } else { b"{}".to_vec() };
                            Part { number, status: if refused { 429 } else { 200 }, retry_after: None, body }
                        })
                        .collect())
                }
            }
        };
        let mut api = tokenless_api();
        api.budget = Some(QuotaBudget::gmail());
        let mut answered = Vec::new();
        api.batch(vec!["a", "b", "c"], 3, "Gmail", true, Priority::Background, refusing(crowded), |item, _| {
            answered.push(item);
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(answered, ["a", "b", "c"]);
        // The bucket is still full: an interactive 1,000-unit batch spends at once.
        let budget = api.budget.as_ref().unwrap();
        let start = Instant::now();
        budget.spend(QuotaBudget::GMAIL_BATCH_UNITS, Priority::Interactive, Duration::ZERO).await.unwrap();
        assert_eq!(start.elapsed(), Duration::ZERO);

        // A quota refusal does pause and empty it.
        let mut api = tokenless_api();
        api.budget = Some(QuotaBudget::gmail());
        api.batch(vec!["a", "b", "c"], 3, "Gmail", true, Priority::Background, refusing(quota), |_, _| Ok(())).await.unwrap();
        let start = Instant::now();
        api.budget.as_ref().unwrap().spend(QuotaBudget::GMAIL_BATCH_UNITS, Priority::Interactive, Duration::ZERO).await.unwrap();
        assert!(start.elapsed() >= Duration::from_secs(10), "refilled from empty in {:?}", start.elapsed());
    }

    #[tokio::test(start_paused = true)]
    async fn budgets_spend_and_pause() {
        let patience = Duration::from_secs(10);
        let budget = QuotaBudget::new(60, 10, 2);
        let start = Instant::now();
        budget.spend(10, Priority::Interactive, patience).await.unwrap();
        assert!(start.elapsed() < Duration::from_millis(10));
        // Background spending leaves the reserve: 2 units back at 1 a second, plus the cost.
        budget.spend(1, Priority::Background, patience).await.unwrap();
        assert!(start.elapsed() >= Duration::from_secs(3));
        budget.pause(Duration::from_secs(5)).await;
        let paused = Instant::now();
        budget.spend(1, Priority::Interactive, patience).await.unwrap();
        assert!(paused.elapsed() >= Duration::from_secs(5));
        // A pause longer than the caller's patience answers at once with its end.
        budget.pause(Duration::from_secs(60)).await;
        let paused = Instant::now();
        let until = budget.spend(1, Priority::Interactive, patience).await.unwrap_err();
        assert_eq!(paused.elapsed(), Duration::ZERO);
        assert_eq!(until, paused + Duration::from_secs(60));
    }

    #[tokio::test(start_paused = true)]
    async fn gmail_budget_stays_below_published_minute_limit() {
        // Worst-case 60 s window with interactive small requests: burst (1200) + 60s * 75/s <= 5700 < 6000.
        let budget = QuotaBudget::gmail();
        let start = Instant::now();
        let mut interactive_spent = 0u32;
        while start.elapsed() < Duration::from_secs(60) {
            budget.spend(20, Priority::Interactive, Duration::ZERO).await.unwrap();
            if start.elapsed() < Duration::from_secs(60) {
                interactive_spent += 20;
            }
        }
        assert!(interactive_spent <= 6000, "spent {interactive_spent} interactive units in 60s");
        assert!(interactive_spent >= 5500, "spent only {interactive_spent} interactive units in 60s");

        // Background 1,000-unit batches also pace cleanly without hitting the minute limit.
        let budget = QuotaBudget::gmail();
        let start = Instant::now();
        let mut batch_spent = 0u32;
        while start.elapsed() < Duration::from_secs(60) {
            budget.spend(QuotaBudget::GMAIL_BATCH_UNITS, Priority::Background, Duration::ZERO).await.unwrap();
            if start.elapsed() < Duration::from_secs(60) {
                batch_spent += QuotaBudget::GMAIL_BATCH_UNITS;
            }
        }
        assert!(batch_spent <= 6000, "spent {batch_spent} batch units in 60s");
        assert!(batch_spent >= 5000, "spent only {batch_spent} batch units in 60s");
    }

    /// Google's front end (`server: ESF`) follows full DATA frames with padding-only ones, which
    /// carry no data. h2 0.4.20 took at most 100 of those over a connection's life, then closed
    /// it with `too_many_data_frames`, failing what was in flight ("error decoding response body",
    /// MS-297); the patched copy in `Engine/vendor/h2` lets data earn them back. One connection
    /// here answers 150 requests, each with an empty frame between its data and its end.
    #[tokio::test]
    async fn http2_connections_outlast_empty_data_frames() {
        const BODY: usize = 1024;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut connection = h2::server::handshake(socket).await.unwrap();
            while let Some(Ok((_, mut respond))) = connection.accept().await {
                let mut body = respond.send_response(http::Response::new(()), false).unwrap();
                body.send_data(vec![b'x'; BODY].into(), false).unwrap();
                body.send_data(bytes::Bytes::new(), false).unwrap();
                body.send_data(bytes::Bytes::new(), true).unwrap();
            }
        });
        let client = reqwest::Client::builder().http2_prior_knowledge().build().unwrap();
        for request in 1..=150 {
            let response = client.get(format!("http://{address}/")).send().await.unwrap();
            let body = response.bytes().await.unwrap_or_else(|error| panic!("request {request}: {error:?}"));
            assert_eq!(body.len(), BODY);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn retry_pause_releases_semaphore_permit_for_concurrent_requests() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use crate::oauth::{OAuth, OAuthClient, OAuthConfig, Provider};
        use crate::testkit::{FakeServer, Reply};
        use crate::tokens::SignedIn;

        let name = format!("mailstream-api-permit-{}-{}", std::process::id(), crate::testkit::unique());
        let dir = std::env::temp_dir().join(&name);
        let keychain = crate::keychain::Keychain::new(format!("dev.mailstream.test.{name}"), &dir);
        let oauth = Arc::new(OAuth::new(OAuthConfig::default()));
        let tokens = Arc::new(Tokens::new(keychain, oauth, crate::BuiltInClients::new(), std::collections::HashMap::new()));
        tokens
            .install(
                "me@x.com",
                SignedIn { provider: Provider::Microsoft, scopes: vec![] },
                &OAuthClient { id: "c".into(), secret: None },
                "rt",
                "at",
                3600,
            )
            .unwrap();
        let api = Arc::new(Api::graph("me@x.com", tokens)); // 1 background permit

        let slow_calls = Arc::new(AtomicUsize::new(0));
        let counted = slow_calls.clone();
        let server = FakeServer::start(move |req| {
            if req.path == "/slow" {
                let n = counted.fetch_add(1, Ordering::SeqCst) + 1;
                if n == 1 {
                    return Reply::status(429, serde_json::json!({ "error": { "message": "throttled" } }))
                        .header("Retry-After", "1");
                }
                return Reply::json(serde_json::json!({ "ok": true }));
            }
            Reply::json(serde_json::json!({ "fast": true }))
        });

        let api_slow = api.clone();
        let slow_url = format!("{}/slow", server.base);
        let slow_task = tokio::spawn(async move {
            api_slow.send(Request::get(slow_url), Priority::Background, Some(true), 0).await
        });

        // Wait until the first request has hit 429 and entered its 1 s Retry-After pause.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while slow_calls.load(Ordering::SeqCst) == 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;

        let start = std::time::Instant::now();
        let fast = api
            .send(Request::get(format!("{}/fast", server.base)), Priority::Background, Some(true), 0)
            .await
            .unwrap();
        let elapsed = start.elapsed();
        assert_eq!(fast.status, 200);
        assert!(
            elapsed < Duration::from_millis(500),
            "second background request waited {elapsed:?} for the first request's Retry-After pause"
        );
        assert_eq!(slow_task.await.unwrap().unwrap().status, 200);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// MS-537: a Gmail account whose Chat requests were throttled kept its mail requests waiting
    /// on the quota pause, and one Gmail refused for twenty minutes waited until listing timed out
    /// after 90 s. Chat's refusal now leaves mail alone, and Gmail's fails at once with when it
    /// ends; mail requests meanwhile fail without asking Gmail again.
    #[tokio::test(flavor = "multi_thread")]
    async fn rate_limits_fail_fast_and_stay_with_the_service_that_set_them() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use crate::oauth::{OAuth, OAuthClient, OAuthConfig, Provider};
        use crate::testkit::{FakeServer, Reply};
        use crate::tokens::SignedIn;

        let name = format!("mailstream-api-limits-{}-{}", std::process::id(), crate::testkit::unique());
        let dir = std::env::temp_dir().join(&name);
        let keychain = crate::keychain::Keychain::new(format!("dev.mailstream.test.{name}"), &dir);
        let oauth = Arc::new(OAuth::new(OAuthConfig::default()));
        let tokens = Arc::new(Tokens::new(keychain, oauth, crate::BuiltInClients::new(), std::collections::HashMap::new()));
        tokens
            .install(
                "me@gmail.com",
                SignedIn { provider: Provider::Google, scopes: vec![] },
                &OAuthClient { id: "c".into(), secret: None },
                "rt",
                "at",
                3600,
            )
            .unwrap();
        let api = Arc::new(Api::gmail("me@gmail.com", tokens));

        let chat_calls = Arc::new(AtomicUsize::new(0));
        let mail_calls = Arc::new(AtomicUsize::new(0));
        let (chat, mail) = (chat_calls.clone(), mail_calls.clone());
        let resume = (chrono::Utc::now() + chrono::TimeDelta::minutes(20)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let server = FakeServer::start(move |req| match req.path.as_str() {
            "/chat" if chat.fetch_add(1, Ordering::SeqCst) == 0 => {
                Reply::status(429, serde_json::json!({ "error": { "message": "throttled" } })).header("Retry-After", "2")
            }
            "/quota" => Reply::status(
                429,
                serde_json::json!({ "error": {
                    "code": 429,
                    "message": format!("User-rate limit exceeded.  Retry after {resume}"),
                    "errors": [{ "reason": "rateLimitExceeded" }],
                } }),
            ),
            "/mail" => {
                mail.fetch_add(1, Ordering::SeqCst);
                Reply::json(serde_json::json!({ "ok": true }))
            }
            _ => Reply::json(serde_json::json!({ "ok": true })),
        });
        let url = |path: &str| format!("{}{path}", server.base);

        // Chat (no quota cost) is throttled for 2 s and waits it out by itself.
        let chat_api = api.clone();
        let chat_url = url("/chat");
        let chat_task = tokio::spawn(async move { chat_api.send(Request::get(chat_url), Priority::Interactive, None, 0).await });
        while chat_calls.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        let start = std::time::Instant::now();
        api.send(Request::get(url("/mail")), Priority::Interactive, None, 5).await.unwrap();
        assert!(start.elapsed() < Duration::from_millis(500), "mail waited {:?} on Chat's rate limit", start.elapsed());

        // Gmail refuses for twenty minutes: the request fails at once and says until when.
        let start = std::time::Instant::now();
        let error = api.send(Request::get(url("/quota")), Priority::Interactive, None, 5).await.err().expect("rate limited");
        assert!(start.elapsed() < Duration::from_secs(2), "waited {:?}", start.elapsed());
        assert_eq!(error.status, 429);
        assert!(error.message.starts_with("Gmail is rate-limiting this account; it takes requests again after "), "{}", error.message);
        assert!(error.is_transient() && error.cuts_off());

        // Meanwhile mail requests, background ones too, fail without asking Gmail again...
        for priority in [Priority::Interactive, Priority::Background] {
            let error = api.send(Request::get(url("/mail")), priority, None, 5).await.err().expect("rate limited");
            assert_eq!(error.status, 429);
        }
        assert_eq!(mail_calls.load(Ordering::SeqCst), 1);
        // ...while requests outside Gmail's quota still go through.
        api.send(Request::get(url("/calendar")), Priority::Interactive, None, 0).await.unwrap();
        assert_eq!(chat_task.await.unwrap().unwrap().status, 200);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// MS-552: the background share halves when the account is crowded (once per crowd), stays
    /// there for `CROWDED_CALM`, then grows a part per uncrowded batch back to its most; while
    /// interactive requests wait or run it is at most `YIELDING_PARTS`.
    #[tokio::test(start_paused = true)]
    async fn background_share_halves_when_crowded_and_grows_back() {
        let parts = Parts::new(10, true);
        parts.crowded();
        parts.crowded();
        assert_eq!(parts.limit(false), 5, "one crowd halves once");
        tokio::time::advance(CROWDED_SAME).await;
        parts.crowded();
        assert_eq!(parts.limit(false), 2);
        parts.succeeded();
        assert_eq!(parts.limit(false), 2, "no growth while calm");
        tokio::time::advance(CROWDED_CALM).await;
        for _ in 0..20 {
            parts.succeeded();
        }
        assert_eq!((parts.limit(false), parts.limit(true)), (10, YIELDING_PARTS));
        // A request larger than the limit takes the whole limit, and the next waits for it.
        let held = parts.acquire(30, || true).await;
        assert_eq!(held.taken, YIELDING_PARTS);
        let next = tokio::time::timeout(Duration::from_secs(1), parts.acquire(1, || true));
        assert!(next.await.is_err(), "the yielding share is full");
        drop(held);
        assert_eq!(parts.acquire(1, || true).await.taken, 1);
        let fixed = Parts::new(20, false);
        fixed.crowded();
        assert_eq!(fixed.limit(false), 20, "the interactive share never shrinks");
    }

    /// MS-552: two devices on one Gmail account run background batches against a server that
    /// refuses sub-requests past the user's concurrent limit. An interactive request still gets
    /// through within a few seconds, and every background item is eventually answered.
    #[tokio::test(flavor = "multi_thread")]
    async fn crowded_account_lets_interactive_requests_through_and_finishes_background_work() {
        use crate::oauth::{OAuth, OAuthClient, OAuthConfig, Provider};
        use crate::testkit::{FakeServer, Reply};
        use crate::tokens::SignedIn;

        const USER_LIMIT: usize = 8;
        const LATENCY: Duration = Duration::from_millis(150);
        // When each part the server accepted ends: the user's sub-requests in flight are those
        // not yet ended, whichever device sent them.
        let running: Arc<std::sync::Mutex<Vec<std::time::Instant>>> = Default::default();
        let admit = {
            let running = running.clone();
            move || {
                let now = std::time::Instant::now();
                let mut running = running.lock().unwrap();
                running.retain(|end| *end > now);
                let admitted = running.len() < USER_LIMIT;
                if admitted {
                    running.push(now + LATENCY);
                }
                admitted
            }
        };
        let crowded = serde_json::json!({ "error": { "code": 429, "message": "Too many concurrent requests for user.", "errors": [{ "reason": "rateLimitExceeded" }], "status": "RESOURCE_EXHAUSTED" } });
        let server = FakeServer::start(move |request| {
            if request.path == "/first" {
                return if admit() { Reply::json(serde_json::json!({ "ok": true })) } else { Reply::status(429, crowded.clone()) }
                    .after(LATENCY);
            }
            let numbers: Vec<u64> = serde_json::from_slice(&request.body).unwrap();
            let responses: Vec<_> = numbers
                .iter()
                .map(|number| {
                    let id = number.to_string();
                    if admit() {
                        serde_json::json!({ "id": id, "status": 200, "body": {} })
                    } else {
                        serde_json::json!({ "id": id, "status": 429, "body": crowded })
                    }
                })
                .collect();
            Reply::json(serde_json::json!({ "responses": responses })).after(LATENCY)
        });

        let name = format!("mailstream-api-crowd-{}-{}", std::process::id(), crate::testkit::unique());
        let dir = std::env::temp_dir().join(&name);
        let device = |index: usize| {
            let keychain = crate::keychain::Keychain::new(format!("dev.mailstream.test.{name}.{index}"), dir.join(index.to_string()));
            let oauth = Arc::new(OAuth::new(OAuthConfig::default()));
            let tokens = Arc::new(Tokens::new(keychain, oauth, crate::BuiltInClients::new(), std::collections::HashMap::new()));
            let signed_in = SignedIn { provider: Provider::Google, scopes: vec![] };
            tokens.install("me@gmail.com", signed_in, &OAuthClient { id: "c".into(), secret: None }, "rt", "at", 3600).unwrap();
            Arc::new(Api::gmail("me@gmail.com", tokens))
        };
        let devices = [device(0), device(1)];

        let mut background = Vec::new();
        for api in &devices {
            for task in 0..3 {
                let (api, url) = (api.clone(), format!("{}/batch", server.base));
                background.push(tokio::spawn(async move {
                    let items: Vec<usize> = (0..20).map(|item| task * 100 + item).collect();
                    let send = |pending: Vec<(usize, usize)>| {
                        let (api, url) = (&api, &url);
                        async move {
                            let numbers: Vec<usize> = pending.iter().map(|(number, _)| *number).collect();
                            let request = Request::post(url.clone(), "application/json", serde_json::to_vec(&numbers).unwrap());
                            let response = api.send_parts(request, Priority::Background, Some(true), 0, pending.len()).await?;
                            Ok(json_parts(&serde_json::from_slice(&response.body).unwrap()))
                        }
                    };
                    let mut answered = Vec::new();
                    api.batch(items, 10, "Gmail", true, Priority::Background, send, |item, _| {
                        answered.push(item);
                        Ok(())
                    })
                    .await
                    .map(|()| answered.len())
                }));
            }
        }

        // Let the crowd build, then ask for the first page.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let start = std::time::Instant::now();
        let first = devices[0].send(Request::get(format!("{}/first", server.base)), Priority::Interactive, None, 0).await;
        let elapsed = start.elapsed();
        assert_eq!(first.unwrap().status, 200);
        assert!(elapsed < Duration::from_secs(4), "the interactive request took {elapsed:?}");

        for task in background {
            assert_eq!(task.await.unwrap().unwrap(), 20, "every background item answered");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
