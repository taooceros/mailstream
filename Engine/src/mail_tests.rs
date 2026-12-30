//! The mail commands end to end: an engine in a throwaway folder, signed in through a test
//! Keychain item, against fake Gmail and Graph servers answering what the providers answer.
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::{Value, json};

use crate::testkit::{FakeRequest, FakeServer, Reply, call, cleanup, engine_for, token_reply, wait_until};
use crate::{Engine, OAuthConfig, gmail};

pub(crate) const BASE_MS: i64 = 1_790_000_000_000;

// MARK: - Gmail

pub(crate) fn encode(text: &str) -> String {
    URL_SAFE_NO_PAD.encode(text)
}

pub(crate) fn header(name: &str, value: &str) -> Value {
    json!({ "name": name, "value": value })
}

/// The fake mailbox: 60 inbox messages (two of them one sender's repeated alert), one sent
/// reply to the newest, and one archived message with a file that only a search finds.
pub(crate) fn gmail_metadata() -> HashMap<String, Value> {
    let mut messages = HashMap::new();
    for n in 0..60 {
        let id = format!("i{n:02}");
        let (from, subject) = match n {
            0 => ("Ann <ann@x.com>".to_string(), "Lunch?".to_string()),
            1 | 2 => ("Alerts <alerts@x.com>".to_string(), "Security alert".to_string()),
            _ => (format!("Person {n} <p{n}@x.com>"), format!("Topic {n}")),
        };
        let mut labels = vec!["INBOX"];
        if n < 3 {
            labels.push("UNREAD");
        }
        if n == 5 {
            labels.push("STARRED");
        }
        messages.insert(
            id.clone(),
            json!({
                "id": id, "threadId": format!("t-{id}"), "labelIds": labels,
                "internalDate": (BASE_MS - n * 3_600_000).to_string(), "sizeEstimate": 100,
                "payload": { "mimeType": if n == 0 { "multipart/mixed" } else { "text/plain" }, "headers": [
                    header("From", &from), header("To", "Me <me@gmail.com>"), header("Subject", &subject),
                    header("Message-ID", &format!("<{id}@x>")),
                ]},
            }),
        );
    }
    messages.insert(
        "s0".into(),
        json!({
            "id": "s0", "threadId": "t-i00", "labelIds": ["SENT"], "internalDate": (BASE_MS + 60_000).to_string(),
            "payload": { "mimeType": "text/plain", "headers": [
                header("From", "me@gmail.com"), header("To", "Ann <ann@x.com>"), header("Subject", "Re: Lunch?"),
                header("Message-ID", "<s0@x>"), header("In-Reply-To", "<i00@x>"),
            ]},
        }),
    );
    messages.insert(
        "a0".into(),
        json!({
            "id": "a0", "threadId": "t-a0", "labelIds": [], "internalDate": (BASE_MS - 90 * 3_600_000).to_string(),
            "payload": { "mimeType": "multipart/mixed", "headers": [
                header("From", "Dee <dee@x.com>"), header("To", "me@gmail.com"), header("Subject", "Archived invoice"),
                header("Message-ID", "<a0@x>"),
            ]},
        }),
    );
    messages
}

pub(crate) fn gmail_full(id: &str) -> Value {
    if id == "i00" {
        return json!({ "id": id, "payload": {
            "mimeType": "multipart/mixed", "headers": [header("Cc", "Cy <cy@x.com>")],
            "parts": [
                { "mimeType": "multipart/related", "parts": [
                    { "mimeType": "multipart/alternative", "parts": [
                        { "mimeType": "text/plain", "body": { "data": encode("Hi, lunch at noon?\n\nOn Mon, Bob wrote:\n> old") } },
                        { "mimeType": "text/html", "body": { "data": encode("<p>Hi, lunch <img src=\"cid:logo@x\"></p>") } },
                    ]},
                    { "mimeType": "image/png", "filename": "logo.png", "headers": [header("Content-ID", "<logo@x>")], "body": { "data": encode("png") } },
                ]},
                { "mimeType": "application/pdf", "filename": "menu.pdf", "body": { "attachmentId": "att1" } },
            ],
        }});
    }
    json!({ "id": id, "payload": { "mimeType": "text/plain", "body": { "data": encode(&format!("Body of {id}")) } } })
}

/// Gmail's batch answer for the sub-requests in `request`'s body.
pub(crate) fn gmail_batch(request: &FakeRequest, metadata: &HashMap<String, Value>) -> Reply {
    gmail_batch_with_unread(request, metadata, 3)
}

pub(crate) fn gmail_batch_with_unread(
    request: &FakeRequest,
    metadata: &HashMap<String, Value>,
    inbox_unread: i64,
) -> Reply {
    let text = request.text();
    let mut parts = String::new();
    let mut number = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Content-ID: <m") {
            number = rest.trim_end_matches('>').parse::<usize>().ok();
        }
        let Some(target) = line.strip_prefix("GET ") else { continue };
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let id = path.rsplit('/').next().unwrap();
        let body = if path.contains("/labels/") {
            Some(json!({ "messagesTotal": 10, "messagesUnread": if id == "INBOX" { inbox_unread } else { 0 } }))
        } else if query.contains("format=full") {
            metadata.get(id).map(|message| {
                let files = match &message["payload"]["parts"] {
                    Value::Array(parts) => json!(parts),
                    _ if id == "i00" || id == "a0" => json!([{ "filename": "menu.pdf" }]),
                    _ => json!([]),
                };
                json!({ "id": id, "payload": { "parts": files } })
            })
        } else {
            metadata.get(id).cloned()
        };
        let status = if body.is_some() { "200 OK" } else { "404 Not Found" };
        parts.push_str(&format!(
            "--resp\r\nContent-Type: application/http\r\nContent-ID: <response-m{}>\r\n\r\nHTTP/1.1 {status}\r\nContent-Type: application/json\r\n\r\n{}\r\n",
            number.unwrap(),
            body.unwrap_or(json!({ "error": { "message": "Not Found" } }))
        ));
    }
    parts.push_str("--resp--\r\n");
    Reply::bytes(200, parts.into_bytes()).header("Content-Type", "multipart/mixed; boundary=resp")
}

pub(crate) struct GmailCounters {
    pub tokens: AtomicUsize,
    pub labels: AtomicUsize,
    pub listings: AtomicUsize,
}

pub(crate) fn gmail_server(counters: Arc<GmailCounters>) -> FakeServer {
    let metadata = gmail_metadata();
    FakeServer::start(move |request| {
        if request.path == "/token" {
            return token_reply(&counters.tokens);
        }
        gmail_reply(request, &counters, &metadata)
    })
}

/// What the fake Gmail answers `request` with, `metadata` its messages; the token endpoint aside.
pub(crate) fn gmail_reply(request: &FakeRequest, counters: &GmailCounters, metadata: &HashMap<String, Value>) -> Reply {
    let path = request.path.as_str();
    if path == "/batch/gmail/v1" {
        return gmail_batch(request, metadata);
    }
    let Some(resource) = path.strip_prefix("/gmail/v1/users/me/") else {
        return Reply::status(404, json!({ "error": { "message": "No such path" } }));
    };
    match resource {
        "profile" => Reply::json(json!({ "emailAddress": "me@gmail.com", "historyId": "100" })),
        "settings/sendAs" => {
            Reply::json(json!({ "sendAs": [{ "sendAsEmail": "me@gmail.com", "displayName": "Me Gmail", "isPrimary": true }] }))
        }
        "labels" => {
            // The first answer refuses the token: the engine drops it and refreshes once.
            if counters.labels.fetch_add(1, Ordering::SeqCst) == 0 {
                return Reply::status(401, json!({ "error": { "message": "Invalid Credentials" } }));
            }
            Reply::json(json!({ "labels": [
                { "id": "INBOX", "name": "INBOX", "type": "system" }, { "id": "SENT", "name": "SENT", "type": "system" },
                { "id": "TRASH", "name": "TRASH", "type": "system" }, { "id": "SPAM", "name": "SPAM", "type": "system" },
                { "id": "CATEGORY_SOCIAL", "name": "CATEGORY_SOCIAL", "type": "system" },
                { "id": "Label_1", "name": "Receipts", "type": "user" },
            ]}))
        }
        "history" => Reply::json(json!({ "historyId": "101" })),
        "messages" => {
            // The first listing is throttled once: the engine waits as asked and repeats.
            if counters.listings.fetch_add(1, Ordering::SeqCst) == 0 {
                return Reply::status(429, json!({ "error": { "message": "Slow down" } })).header("Retry-After", "0");
            }
            let ids: Vec<String> = match (request.param("labelIds"), request.param("q"), request.param("pageToken")) {
                (Some("INBOX"), _, None) => (0..50).map(|n| format!("i{n:02}")).collect(),
                (Some("INBOX"), _, Some("p2")) => (50..60).map(|n| format!("i{n:02}")).collect(),
                (Some("SENT"), _, _) => vec!["s0".into()],
                (None, Some("invoice"), _) => vec!["a0".into()],
                (None, Some(_), _) => vec!["i10".into(), "s0".into()],
                _ => vec![],
            };
            let next = (request.param("labelIds") == Some("INBOX") && request.param("pageToken").is_none()).then_some("p2");
            let items: Vec<Value> = ids.iter().map(|id| json!({ "id": id })).collect();
            Reply::json(json!({ "messages": items, "nextPageToken": next, "resultSizeEstimate": ids.len() }))
        }
        "messages/i00/attachments/att1" => Reply::json(json!({ "data": encode("%PDF") })),
        other => match other.strip_prefix("messages/") {
            Some(id) if request.param("format") == Some("full") => Reply::json(gmail_full(id)),
            _ => Reply::status(404, json!({ "error": { "message": "Not Found" } })),
        },
    }
}

pub(crate) fn ids(listing: &Value) -> Vec<String> {
    listing["conversations"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap().to_string()).collect()
}

#[test]
fn lists_shows_and_searches_gmail_and_serves_the_cache_without_asking_again() {
    let counters = Arc::new(GmailCounters {
        tokens: AtomicUsize::new(0),
        labels: AtomicUsize::new(0),
        listings: AtomicUsize::new(0),
    });
    let server = gmail_server(counters.clone());
    let (engine, config) = engine_for(&server, &[("me@gmail.com", "google")]);
    wait_until("mailboxes", || {
        call(&engine, "mailboxes", json!({})).unwrap()["me@gmail.com"].as_array().is_some_and(|boxes| !boxes.is_empty())
    });
    // A 401 dropped the access token and the engine refreshed once more.
    assert_eq!(counters.tokens.load(Ordering::SeqCst), 2);
    let boxes = call(&engine, "mailboxes", json!({ "account": "ME@gmail.com" })).unwrap();
    let roles: Vec<&str> = boxes["me@gmail.com"].as_array().unwrap().iter().map(|b| b["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["inbox", "sent", "all", "junk", "trash", "other"]);
    assert_eq!(boxes["me@gmail.com"][5]["name"], "Receipts");
    wait_until("counts", || call(&engine, "mailboxes", json!({})).unwrap()["me@gmail.com"][0]["unread"] == json!(3));

    let first = call(&engine, "mail.list", json!({ "limit": 25 })).unwrap();
    let conversations = first["conversations"].as_array().unwrap();
    assert_eq!(conversations.len(), 25);
    assert_eq!(first["failures"], json!([]));
    let lunch = &conversations[0];
    assert_eq!(lunch["id"], "me@gmail.com|i00@x");
    assert_eq!(lunch["subject"], "Lunch?");
    assert_eq!(lunch["messageCount"], 2);
    assert_eq!(lunch["participants"], json!(["Ann", "me"]));
    // The user's reply is the latest message.
    assert_eq!((lunch["from"].clone(), lunch["fromMe"].clone()), (json!("me@gmail.com"), json!(true)));
    assert_eq!(lunch["mailboxes"], json!(["inbox", "sent"]));
    assert_eq!((lunch["unread"].clone(), lunch["hasAttachment"].clone()), (json!(true), json!(true)));
    assert_eq!(lunch["date"], crate::model::iso8601(crate::model::date_from_unix((BASE_MS + 60_000) as f64 / 1000.0)));
    // One sender's repeated alert shows as one row.
    let alert = conversations.iter().find(|c| c["subject"] == "Security alert").unwrap();
    assert_eq!(alert["messageCount"], 2);
    assert!(conversations.iter().any(|c| c["starred"] == json!(true)));

    // Paging reaches the second page of the provider's listing.
    let mut all = ids(&first);
    let mut next = first["next"].as_str().map(String::from);
    while let Some(cursor) = next {
        let page = call(&engine, "mail.list", json!({ "limit": 25, "cursor": cursor })).unwrap();
        all.extend(ids(&page));
        next = page["next"].as_str().map(String::from);
    }
    assert_eq!(all.len(), 59);
    assert_eq!(all.iter().collect::<std::collections::HashSet<_>>().len(), 59);
    let unread = call(&engine, "mail.list", json!({ "unread": true, "limit": 50 })).unwrap();
    // The merged alert takes its oldest message's id, as Swift's `Conversation(thread:)` does.
    assert_eq!(ids(&unread), ["me@gmail.com|i00@x", "me@gmail.com|i02@x"]);

    // What is held serves the list without a request.
    let before = server.count();
    let cached = call(&engine, "mail.list", json!({ "cached": true, "limit": 25 })).unwrap();
    assert_eq!(ids(&cached), ids(&first));
    assert_eq!(server.count(), before);

    let shown = call(&engine, "mail.show", json!({ "id": "me@gmail.com|i00@x", "html": true, "max-chars": 10 })).unwrap();
    let messages = shown["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    let first_message = &messages[0];
    assert_eq!(first_message["id"], "i00");
    assert_eq!(first_message["text"], "Hi, lunch ");
    assert_eq!(first_message["truncated"], true);
    assert_eq!(first_message["cc"], json!(["Cy <cy@x.com>"]));
    let html = first_message["html"].as_str().unwrap();
    assert!(html.starts_with("<p>Hi, lunch <img src=\"file://") && html.contains("/messages-v2/") && html.ends_with("/0-logo.png\"></p>"), "{html}");
    let attachments = first_message["attachments"].as_array().unwrap();
    assert_eq!(attachments.len(), 1);
    assert_eq!((attachments[0]["filename"].as_str(), attachments[0]["mime"].as_str()), (Some("menu.pdf"), Some("application/pdf")));
    assert_eq!(std::fs::read(attachments[0]["path"].as_str().unwrap()).unwrap(), b"%PDF");
    assert_eq!(messages[1]["text"], "Body of s0");
    assert_eq!(messages[1]["role"], "sent");

    let previews =
        call(&engine, "mail.previews", json!({ "ids": ["me@gmail.com|i00@x", "me@gmail.com|i03@x"] })).unwrap();
    assert_eq!(previews, json!({ "me@gmail.com|i00@x": "Body of s0", "me@gmail.com|i03@x": "Body of i03" }));

    let found = call(&engine, "mail.search", json!({ "query": "lunch OR topic" })).unwrap();
    // Inbox and sent are both hit, so no context loads (as in Swift): the reply stands alone.
    assert_eq!(ids(&found), ["me@gmail.com|s0@x", "me@gmail.com|i10@x"]);
    assert!(found.get("next").is_none());

    // Remote content (MS-364): the lunch thread's sender is someone the user answered; the
    // alert's sender is no one they wrote to.
    let lunch_remote = call(&engine, "mail.remote", json!({ "id": "me@gmail.com|i00@x" })).unwrap();
    assert_eq!(lunch_remote, json!({ "allowed": true, "untrusted": [] }));
    let alert_remote = call(&engine, "mail.remote", json!({ "id": alert["id"] })).unwrap();
    assert_eq!(alert_remote["allowed"], false);
    assert_eq!(alert_remote["untrusted"].as_array().unwrap().len(), 1, "{alert_remote}");
    assert_eq!(call(&engine, "mail.remote", json!({ "id": "nope" })).unwrap_err().code, "unknown_conversation");

    assert_eq!(call(&engine, "mail.show", json!({ "id": "nope" })).unwrap_err().code, "unknown_conversation");
    assert_eq!(call(&engine, "mail.list", json!({ "cursor": "x" })).unwrap_err().code, "usage");
    assert_eq!(call(&engine, "mail.list", json!({ "mailbox": "Nope" })).unwrap_err().code, "unknown_mailbox");
    assert_eq!(call(&engine, "mail.list", json!({ "account": "x@y.z" })).unwrap_err().code, "unknown_account");
    assert_eq!(call(&engine, "mail.previews", json!({ "ids": [] })).unwrap_err().code, "usage");
    let receipts = call(&engine, "mail.list", json!({ "mailbox": "receipts", "account": "me@gmail.com" })).unwrap();
    assert_eq!(receipts["conversations"], json!([]));
    std::thread::sleep(Duration::from_millis(2500));
    let envelope_cache = gmail::cache_file(&config.cache_directory, "me@gmail.com");
    assert!(envelope_cache.exists(), "the envelope cache was saved");
    drop(engine);

    // Next launch, offline: mail.db and the content cache answer.
    let mut offline = config.clone();
    offline.endpoints = crate::testkit::config(OAuthConfig::default()).endpoints.clone();
    offline.oauth.token_endpoint = Some("http://127.0.0.1:9/token".into());
    let engine = Engine::start(offline);
    wait_until("restored mailboxes", || call(&engine, "mailboxes", json!({})).unwrap()["me@gmail.com"].is_array());
    let again = call(&engine, "mail.list", json!({ "cached": true, "limit": 25 })).unwrap();
    assert_eq!(ids(&again), ids(&first));
    let shown_again = call(&engine, "mail.show", json!({ "id": "me@gmail.com|i00@x" })).unwrap();
    assert_eq!(shown_again["messages"][0]["text"], "Hi, lunch at noon?\n\nOn Mon, Bob wrote:\n> old");
    assert_eq!(shown_again["messages"][0]["attachments"][0]["filename"], "menu.pdf");
    assert_eq!(call(&engine, "mailboxes", json!({})).unwrap()["me@gmail.com"][0]["unread"], 3);
    call(&engine, "accounts.remove", json!({ "account": "me@gmail.com", "yes": true })).unwrap();
    assert!(!envelope_cache.exists(), "signing out drops the envelope cache");
    assert_eq!(call(&engine, "mailboxes", json!({})).unwrap(), json!({}));
    drop(engine);
    cleanup(&config);
}

/// A quick Gmail search answers without the attachment check of mail it hasn't shown before,
/// which the full search then makes; a search of the mail held asks nothing (MS-352).
#[test]
fn searches_quickly_then_fully_and_matches_held_mail() {
    let counters = Arc::new(GmailCounters {
        tokens: AtomicUsize::new(0),
        labels: AtomicUsize::new(0),
        listings: AtomicUsize::new(0),
    });
    let checks = Arc::new(AtomicUsize::new(0));
    let server = {
        let (counters, checks, metadata) = (counters.clone(), checks.clone(), gmail_metadata());
        FakeServer::start(move |request| {
            if request.path == "/token" {
                return token_reply(&counters.tokens);
            }
            let text = request.text();
            if request.path == "/batch/gmail/v1" && text.contains("format=full") && text.contains("/messages/a0?") {
                checks.fetch_add(1, Ordering::SeqCst);
            }
            gmail_reply(request, &counters, &metadata)
        })
    };
    let (engine, config) = engine_for(&server, &[("me@gmail.com", "google")]);
    wait_until("mailboxes", || {
        call(&engine, "mailboxes", json!({})).unwrap()["me@gmail.com"].as_array().is_some_and(|boxes| !boxes.is_empty())
    });

    let quick = call(&engine, "mail.search", json!({ "query": "invoice", "quick": true })).unwrap();
    assert_eq!(ids(&quick), ["me@gmail.com|a0@x"]);
    assert_eq!(quick["conversations"][0]["hasAttachment"], false);
    assert_eq!(checks.load(Ordering::SeqCst), 0, "a quick search checks no attachments");
    let full = call(&engine, "mail.search", json!({ "query": "invoice" })).unwrap();
    assert_eq!(ids(&full), ["me@gmail.com|a0@x"]);
    assert_eq!(full["conversations"][0]["hasAttachment"], true);
    assert_eq!(checks.load(Ordering::SeqCst), 1, "the full search checks what the quick one left");
    call(&engine, "mail.search", json!({ "query": "invoice" })).unwrap();
    assert_eq!(checks.load(Ordering::SeqCst), 1, "once checked, it stays checked");

    call(&engine, "mail.list", json!({ "limit": 25 })).unwrap();
    let before = server.count();
    let held = call(&engine, "mail.search", json!({ "query": "lunch", "cached": true })).unwrap();
    assert_eq!(server.count(), before, "a held search asks nothing");
    assert!(ids(&held).contains(&"me@gmail.com|i00@x".to_string()), "{held}");
    assert!(held["conversations"].as_array().unwrap().iter().all(|c| c["subject"].as_str().unwrap().contains("Lunch")));
    let none = call(&engine, "mail.search", json!({ "query": "lunch is:unread", "cached": true })).unwrap();
    assert_eq!(none["conversations"], json!([]));
    drop(engine);
    cleanup(&config);
}

#[test]
fn searches_gmail_over_imap_reuses_connection_and_reconnects_when_dropped() {
    use crate::fake_imap::{FakeImapConfig, FakeImapMessage, FakeImapServer};
    use crate::testkit::{mail_account, server_config, sign_in_all};

    let counters = Arc::new(GmailCounters {
        tokens: AtomicUsize::new(0),
        labels: AtomicUsize::new(0),
        listings: AtomicUsize::new(0),
    });
    let rest_searches = Arc::new(AtomicUsize::new(0));
    let server = {
        let (counters, rest_searches, metadata) = (counters.clone(), rest_searches.clone(), gmail_metadata());
        FakeServer::start(move |request| {
            if request.path == "/token" {
                return token_reply(&counters.tokens);
            }
            if request.path == "/gmail/v1/users/me/messages" && request.param("q").is_some() {
                rest_searches.fetch_add(1, Ordering::SeqCst);
            }
            gmail_reply(request, &counters, &metadata)
        })
    };

    let imap = FakeImapServer::start(FakeImapConfig {
        all_mail_name: "[Gmail]/所有邮件".into(),
        reject_first_token: Some("at2".into()),
        messages: vec![
            FakeImapMessage {
                uid: 101,
                msg_id: 0x11be0a6e39d8e501,
                thr_id: 0x22be0a6e39d8e500,
                labels: vec!["\\Inbox".into(), "\\Important".into(), "Receipts".into()],
                flags: vec!["\\Flagged".into()],
                internal_date: "14-Nov-2026 08:00:00 +0000".into(),
                size: 4096,
                bodystructure: r#"(("TEXT" "PLAIN" ("CHARSET" "UTF-8") NIL NIL "7BIT" 12 1 NIL NIL NIL)("APPLICATION" "PDF" ("NAME" "invoice.pdf") NIL NIL "BASE64" 512 NIL ("ATTACHMENT" ("FILENAME" "invoice.pdf")) NIL) "MIXED" ("BOUNDARY" "m") NIL NIL)"#.into(),
                headers: vec![
                    ("From".into(), "Vendor <billing@x.com>".into()),
                    ("To".into(), "Me <me@gmail.com>".into()),
                    ("Subject".into(), "=?UTF-8?B?5Y+R56Wo?= #1".into()),
                    ("Message-ID".into(), "<inv1@x>".into()),
                ],
                raw: None,
            },
            FakeImapMessage {
                uid: 102,
                msg_id: 0x11be0a6e39d8e502,
                thr_id: 0x22be0a6e39d8e500,
                labels: vec!["\\Sent".into()],
                flags: vec!["\\Seen".into()],
                internal_date: "14-Nov-2026 09:00:00 +0000".into(),
                size: 512,
                bodystructure: r#"(("TEXT" "HTML" ("CHARSET" "UTF-8") NIL NIL "7BIT" 20 1 NIL NIL NIL)("IMAGE" "PNG" ("NAME" "logo.png") "<logo@x>" NIL "BASE64" 64 NIL ("INLINE" ("FILENAME" "logo.png")) NIL) "RELATED" ("BOUNDARY" "r") NIL NIL)"#.into(),
                headers: vec![
                    ("From".into(), "me@gmail.com".into()),
                    ("To".into(), "Vendor <billing@x.com>".into()),
                    ("Subject".into(), "Re: =?UTF-8?B?5Y+R56Wo?= #1".into()),
                    ("Message-ID".into(), "<inv2@x>".into()),
                    ("In-Reply-To".into(), "<inv1@x>".into()),
                ],
                raw: None,
            },
            FakeImapMessage {
                uid: 103,
                msg_id: 0x11be0a6e39d8e503,
                thr_id: 0x22be0a6e39d8e503,
                labels: vec!["\\Inbox".into()],
                flags: vec!["\\Seen".into()],
                internal_date: "14-Nov-2026 10:00:00 +0000".into(),
                size: 256,
                bodystructure: r#"("TEXT" "PLAIN" ("CHARSET" "UTF-8") NIL NIL "7BIT" 10 1 NIL NIL NIL)"#.into(),
                headers: vec![
                    ("From".into(), "Bob <bob@x.com>".into()),
                    ("To".into(), "Me <me@gmail.com>".into()),
                    ("Subject".into(), "Unrelated".into()),
                    ("Message-ID".into(), "<bob@x>".into()),
                ],
                raw: None,
            },
        ],
        matches: Box::new(|query, msg| {
            if query.contains("发票") { msg.uid == 101 || msg.uid == 102 } else { msg.uid == 103 }
        }),
        ..FakeImapConfig::default()
    });

    let mut config = server_config(&server);
    config.endpoints.gmail.imap = Some(imap.endpoint.clone());
    sign_in_all(&config, &[mail_account("me@gmail.com", "google")]);
    let engine = Engine::start(config.clone());
    wait_until("mailboxes", || {
        call(&engine, "mailboxes", json!({})).unwrap()["me@gmail.com"].as_array().is_some_and(|boxes| !boxes.is_empty())
    });

    let found = call(&engine, "mail.search", json!({ "query": "发票 \"paid\"" })).unwrap();
    assert_eq!(rest_searches.load(Ordering::SeqCst), 0, "IMAP search must not touch Gmail REST messages?q=");
    assert_eq!(imap.last_query.lock().unwrap().as_deref(), Some("发票 \"paid\""));
    assert_eq!(imap.last_user.lock().unwrap().as_deref(), Some("me@gmail.com"));
    assert_eq!(imap.last_token.lock().unwrap().as_deref(), Some("at3"), "rejected token refreshed once");
    assert_eq!(ids(&found), ["me@gmail.com|inv1@x"]);
    let conv = &found["conversations"][0];
    assert_eq!(conv["subject"], "发票 #1");
    assert_eq!(conv["messageCount"], 2);
    assert_eq!(conv["unread"], true);
    assert_eq!(conv["starred"], true);
    assert_eq!(conv["hasAttachment"], true);
    assert_eq!(conv["mailboxes"], json!(["inbox", "sent"]));

    let shown = call(&engine, "mail.show", json!({ "id": "me@gmail.com|inv1@x" })).unwrap();
    assert_eq!(shown["messages"][0]["id"], "11be0a6e39d8e501");
    assert_eq!(shown["messages"][1]["id"], "11be0a6e39d8e502");

    // Second search reuses the existing IMAP connection without reconnecting.
    let second = call(&engine, "mail.search", json!({ "query": "unrelated" })).unwrap();
    assert_eq!(ids(&second), ["me@gmail.com|bob@x"]);
    assert_eq!(second["conversations"][0]["hasAttachment"], false);
    let before_second = imap.connections.load(Ordering::SeqCst);
    assert!((2..=3).contains(&before_second), "failed auth + 1–2 pooled connections, got {before_second}");
    assert_eq!(imap.connections.load(Ordering::SeqCst), before_second);
    assert_eq!(imap.searches.load(Ordering::SeqCst), 2);
    assert_eq!(imap.fetches.load(Ordering::SeqCst), 2);

    // Simulate an idle disconnect on the next search: client reconnects seamlessly.
    imap.config.drop_once_on_search.store(true, Ordering::SeqCst);
    let third = call(&engine, "mail.search", json!({ "query": "unrelated" })).unwrap();
    assert_eq!(ids(&third), ["me@gmail.com|bob@x"]);
    assert_eq!(imap.connections.load(Ordering::SeqCst), before_second + 1);

    drop(engine);
    cleanup(&config);
}

#[test]
fn falls_back_to_gmail_api_when_imap_disabled_or_fails() {
    use crate::fake_imap::{FakeImapConfig, FakeImapServer};
    use crate::testkit::{mail_account, server_config, sign_in_all};

    let counters = Arc::new(GmailCounters {
        tokens: AtomicUsize::new(0),
        labels: AtomicUsize::new(0),
        listings: AtomicUsize::new(0),
    });
    let server = gmail_server(counters.clone());

    // 1. Admin disabled IMAP (auth rejected): falls back to Gmail REST API.
    let disabled_imap = FakeImapServer::start(FakeImapConfig { reject_auth: true, ..FakeImapConfig::default() });
    let mut config = server_config(&server);
    config.endpoints.gmail.imap = Some(disabled_imap.endpoint.clone());
    sign_in_all(&config, &[mail_account("me@gmail.com", "google")]);
    let engine = Engine::start(config.clone());
    wait_until("mailboxes", || {
        call(&engine, "mailboxes", json!({})).unwrap()["me@gmail.com"].as_array().is_some_and(|boxes| !boxes.is_empty())
    });
    let found = call(&engine, "mail.search", json!({ "query": "invoice" })).unwrap();
    assert_eq!(ids(&found), ["me@gmail.com|a0@x"]);
    drop(engine);
    cleanup(&config);

    // 2. UID SEARCH returns NO: must fall back to Gmail REST API instead of returning empty results.
    let failing_search_imap = FakeImapServer::start(FakeImapConfig { fail_search: true, ..FakeImapConfig::default() });
    let mut config = server_config(&server);
    config.endpoints.gmail.imap = Some(failing_search_imap.endpoint.clone());
    sign_in_all(&config, &[mail_account("me@gmail.com", "google")]);
    let engine = Engine::start(config.clone());
    wait_until("mailboxes", || {
        call(&engine, "mailboxes", json!({})).unwrap()["me@gmail.com"].as_array().is_some_and(|boxes| !boxes.is_empty())
    });
    let found = call(&engine, "mail.search", json!({ "query": "invoice" })).unwrap();
    assert_eq!(ids(&found), ["me@gmail.com|a0@x"]);
    assert_eq!(failing_search_imap.connections.load(Ordering::SeqCst), 1, "query NO does not reconnect");
    drop(engine);
    cleanup(&config);
}

#[test]
fn imap_search_probes_dead_sessions_runs_concurrently_reuses_quick_and_keeps_above_100() {
    use crate::fake_imap::{FakeImapConfig, FakeImapMessage, FakeImapServer};
    use crate::testkit::{mail_account, server_config, sign_in_all};
    use futures::executor::block_on;

    let counters = Arc::new(GmailCounters {
        tokens: AtomicUsize::new(0),
        labels: AtomicUsize::new(0),
        listings: AtomicUsize::new(0),
    });
    let rest_searches = Arc::new(AtomicUsize::new(0));
    let server = {
        let (counters, rest_searches, metadata) = (counters.clone(), rest_searches.clone(), gmail_metadata());
        FakeServer::start(move |request| {
            if request.path == "/token" {
                return token_reply(&counters.tokens);
            }
            if request.path == "/gmail/v1/users/me/messages" && request.param("q").is_some() {
                rest_searches.fetch_add(1, Ordering::SeqCst);
            }
            gmail_reply(request, &counters, &metadata)
        })
    };

    let messages: Vec<FakeImapMessage> = (1u32..=150)
        .map(|uid| FakeImapMessage {
            uid,
            msg_id: 0x2000_0000_0000_0000 + u64::from(uid),
            thr_id: 0x3000_0000_0000_0000 + u64::from(uid),
            labels: vec!["\\Inbox".into()],
            flags: vec!["\\Seen".into()],
            internal_date: format!("14-Nov-2026 10:{:02}:{:02} +0000", uid / 60, uid % 60),
            size: 256,
            bodystructure: r#"("TEXT" "PLAIN" ("CHARSET" "UTF-8") NIL NIL "7BIT" 10 1 NIL NIL NIL)"#.into(),
            headers: vec![
                ("From".into(), "Bob <bob@x.com>".into()),
                ("To".into(), "Me <me@gmail.com>".into()),
                ("Subject".into(), format!("Report #{uid}")),
                ("Message-ID".into(), format!("<r{uid}@x>")),
            ],
                raw: None,
        })
        .collect();

    let imap = FakeImapServer::start(FakeImapConfig {
        refuse_query: Some("invoice".into()),
        search_delay: Duration::from_millis(80),
        messages,
        matches: Box::new(|query, msg| match query {
            "small" => msg.uid <= 10,
            "many" => true,
            "q1" => msg.uid == 1,
            "q2" => msg.uid == 2,
            "q3" => msg.uid == 3,
            _ => false,
        }),
        ..FakeImapConfig::default()
    });

    let mut config = server_config(&server);
    config.endpoints.gmail.imap = Some(imap.endpoint.clone());
    sign_in_all(&config, &[mail_account("me@gmail.com", "google")]);
    let engine = Engine::start(config.clone());
    wait_until("mailboxes", || {
        call(&engine, "mailboxes", json!({})).unwrap()["me@gmail.com"].as_array().is_some_and(|boxes| !boxes.is_empty())
    });

    // 1. Quick search holds UIDs: when all matches fit in the quick screenful, the full search
    //    that follows does neither another UID SEARCH nor another UID FETCH.
    let quick_small = call(&engine, "mail.search", json!({ "query": "small", "limit": 25, "quick": true })).unwrap();
    assert_eq!(quick_small["conversations"].as_array().unwrap().len(), 10);
    assert_eq!((imap.connections.load(Ordering::SeqCst), imap.searches.load(Ordering::SeqCst), imap.fetches.load(Ordering::SeqCst)), (1, 1, 1));
    let full_small = call(&engine, "mail.search", json!({ "query": "small", "limit": 100 })).unwrap();
    assert_eq!(ids(&full_small), ids(&quick_small));
    assert_eq!((imap.searches.load(Ordering::SeqCst), imap.fetches.load(Ordering::SeqCst)), (1, 1));
    assert_eq!(imap.noops.load(Ordering::SeqCst), 0, "freshly used session skips NOOP");

    // 2. Above 100 results: quick fetches 25, and full with limit 200 fetches only the remaining
    //    125 (in two 100-UID chunks) without repeating UID SEARCH or truncating at 100.
    let quick_many = call(&engine, "mail.search", json!({ "query": "many", "limit": 25, "quick": true })).unwrap();
    assert_eq!(quick_many["conversations"].as_array().unwrap().len(), 25);
    assert_eq!(quick_many["conversations"][0]["id"], "me@gmail.com|r150@x");
    let full_many = call(&engine, "mail.search", json!({ "query": "many", "limit": 200 })).unwrap();
    let many_ids = ids(&full_many);
    assert_eq!(many_ids.len(), 150, "IMAP search must not truncate at 100");
    assert_eq!((many_ids.first().unwrap().as_str(), many_ids.last().unwrap().as_str()), ("me@gmail.com|r150@x", "me@gmail.com|r1@x"));
    assert_eq!(imap.searches.load(Ordering::SeqCst), 2, "full search reused quick's UID SEARCH");
    assert_eq!(imap.fetches.load(Ordering::SeqCst), 4, "1 quick chunk + 2 chunks for remaining 125");

    // 3. A single BAD/NO query falls back to REST without reconnecting or disabling IMAP.
    let fallback = call(&engine, "mail.search", json!({ "query": "invoice" })).unwrap();
    assert_eq!(ids(&fallback), ["me@gmail.com|a0@x"]);
    assert_eq!(rest_searches.load(Ordering::SeqCst), 1);
    assert_eq!(imap.connections.load(Ordering::SeqCst), 1, "query BAD keeps the session");
    let still_imap = call(&engine, "mail.search", json!({ "query": "q1" })).unwrap();
    assert_eq!(ids(&still_imap), ["me@gmail.com|r1@x"]);
    assert_eq!(rest_searches.load(Ordering::SeqCst), 1, "next query still uses IMAP");

    // 4. Idle connection is probed with NOOP; a half-dead connection (never closes, never answers)
    //    is replaced within PROBE_TIMEOUT instead of stalling for SEARCH_TIMEOUT.
    let noops_before = imap.noops.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(550));
    let probed = call(&engine, "mail.search", json!({ "query": "q2" })).unwrap();
    assert_eq!(ids(&probed), ["me@gmail.com|r2@x"]);
    assert_eq!((imap.noops.load(Ordering::SeqCst) - noops_before, imap.connections.load(Ordering::SeqCst)), (1, 1));

    imap.silence_before.store(1, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(550));
    let started = std::time::Instant::now();
    let recovered = call(&engine, "mail.search", json!({ "query": "q3" })).unwrap();
    assert_eq!(ids(&recovered), ["me@gmail.com|r3@x"]);
    assert!(started.elapsed() < Duration::from_secs(5), "half-dead session recovered in {:?}", started.elapsed());
    assert_eq!(imap.connections.load(Ordering::SeqCst), 2);
    assert_eq!(rest_searches.load(Ordering::SeqCst), 1);

    // 5. Concurrent searches on the same account run side by side over pooled connections.
    let (f1, f2, f3) = (
        engine.call("mail.search", json!({ "query": "q1" })),
        engine.call("mail.search", json!({ "query": "q2" })),
        engine.call("mail.search", json!({ "query": "q3" })),
    );
    let (r1, r2, r3) = block_on(async { tokio::join!(f1, f2, f3) });
    assert_eq!(ids(&r1.unwrap()), ["me@gmail.com|r1@x"]);
    assert_eq!(ids(&r2.unwrap()), ["me@gmail.com|r2@x"]);
    assert_eq!(ids(&r3.unwrap()), ["me@gmail.com|r3@x"]);
    assert!(imap.peak_in_flight_searches.load(Ordering::SeqCst) >= 2, "same-account searches overlapped");
    assert_eq!(rest_searches.load(Ordering::SeqCst), 1);

    drop(engine);
    cleanup(&config);
}

// MARK: - Graph

pub(crate) fn graph_message(id: &str, conversation: &str, from: (&str, &str), subject: &str, minutes: i64) -> Value {
    let date = crate::model::iso8601(crate::model::date_from_unix((BASE_MS / 1000 + minutes * 60) as f64));
    json!({
        "id": id, "conversationId": conversation, "internetMessageId": format!("<{id}@outlook>"), "subject": subject,
        "from": { "emailAddress": { "name": from.0, "address": from.1 } },
        "toRecipients": [{ "emailAddress": { "name": "Me", "address": "me@outlook.com" } }],
        "receivedDateTime": date, "isRead": id != "g3", "flag": { "flagStatus": "notFlagged" }, "isDraft": false,
        "hasAttachments": id == "g2",
    })
}

pub(crate) fn graph_server(tokens: Arc<AtomicUsize>) -> FakeServer {
    FakeServer::start(move |request| {
        if request.path == "/token" {
            return token_reply(&tokens);
        }
        graph_reply(request)
    })
}

/// What the fake Graph answers `request` with; the token endpoint aside.
pub(crate) fn graph_reply(request: &FakeRequest) -> Reply {
    let path = request.path.as_str();
    assert!(request.header("Prefer").is_some_and(|prefer| prefer.contains("IdType=\"ImmutableId\"")), "{path}");
    assert_eq!(request.method, "GET", "receiving mail only reads: {path}");
    let Some(resource) = path.strip_prefix("/v1.0/") else {
        return Reply::status(404, json!({ "error": { "message": "No such path" } }));
    };
    let folder = |id: &str, name: &str, unread: i64, children: i64| {
        json!({ "id": id, "displayName": name, "childFolderCount": children, "unreadItemCount": unread, "totalItemCount": 9 })
    };
    let well_known = [
        ("inbox", "F-inbox"), ("sentitems", "F-sent"), ("drafts", "F-drafts"), ("deleteditems", "F-trash"),
        ("junkemail", "F-junk"), ("archive", "F-archive"), ("conversationhistory", "F-history"),
    ];
    match resource {
        "me" => Reply::json(json!({ "displayName": "Me Outlook", "mail": "me@outlook.com" })),
        "me/mailFolders" => Reply::json(json!({ "value": [
            folder("F-inbox", "Inbox", 2, 1), folder("F-sent", "Sent Items", 0, 0), folder("F-drafts", "Drafts", 0, 0),
            folder("F-trash", "Deleted Items", 0, 0), folder("F-junk", "Junk Email", 0, 0),
            folder("F-archive", "Archive", 0, 0), folder("F-history", "Conversation History", 0, 0),
        ]})),
        "me/mailFolders/F-inbox/childFolders" => Reply::json(json!({ "value": [folder("F-projects", "Projects", 0, 0)] })),
        "me/mailFolders/F-inbox/messages" => Reply::json(json!({ "value": [
            graph_message("g3", "c1", ("Bob", "bob@x.com"), "RE: Plan", 30),
            graph_message("g2", "c2", ("Carol", "carol@x.com"), "Photos", 20),
            graph_message("g1", "c1", ("Bob", "bob@x.com"), "Plan", 0),
        ]})),
        "me/mailFolders/F-sent/messages" => Reply::json(json!({ "value": [
            graph_message("g4", "c1", ("Me", "me@outlook.com"), "RE: Plan", 10),
        ]})),
        "me/messages" => {
            assert_eq!(request.param("$search"), Some("\"photos\""));
            let mut hit = graph_message("g2", "c2", ("Carol", "carol@x.com"), "Photos", 20);
            hit["parentFolderId"] = json!("F-inbox");
            let mut junk = graph_message("g9", "c9", ("Spam", "spam@x.com"), "Photos!!", 25);
            junk["parentFolderId"] = json!("F-junk");
            Reply::json(json!({ "value": [hit, junk] }))
        }
        "me/messages/g2" => Reply::json(json!({
            "body": { "contentType": "html", "content": "<p>See <img src=\"cid:img1\"></p>" },
            "ccRecipients": [], "replyTo": [], "hasAttachments": true,
            "internetMessageHeaders": [{ "name": "References", "value": "<g1@outlook>" }],
        })),
        "me/messages/g2/attachments" => Reply::json(json!({ "value": [
            { "@odata.type": "#microsoft.graph.fileAttachment", "id": "a1", "name": "photo.jpg",
              "contentType": "image/jpeg", "contentId": "img1", "isInline": true, "contentBytes": STANDARD.encode("jpg") },
            { "@odata.type": "#microsoft.graph.itemAttachment", "id": "a2", "name": "Fwd" },
        ]})),
        "me/messages/g2/attachments/a2" => Reply::json(json!({ "item": {
            "subject": "Old photos", "from": { "emailAddress": { "name": "Dan", "address": "dan@x.com" } },
            "body": { "contentType": "text", "content": "Inner text" },
        }})),
        other => {
            if let Some(name) = other.strip_prefix("me/mailFolders/")
                && let Some((_, id)) = well_known.iter().find(|(known, _)| *known == name)
            {
                return Reply::json(json!({ "id": id }));
            }
            if let Some(id) = other.strip_prefix("me/messages/") {
                return Reply::json(json!({ "body": { "contentType": "text", "content": format!("Text of {id}") } }));
            }
            if other.starts_with("me/mailFolders/") && other.ends_with("/messages") {
                return Reply::json(json!({ "value": [] }));
            }
            Reply::status(404, json!({ "error": { "message": "Not found" } }))
        }
    }
}

#[test]
fn lists_shows_and_searches_outlook() {
    let tokens = Arc::new(AtomicUsize::new(0));
    let server = graph_server(tokens.clone());
    let (engine, config) = engine_for(&server, &[("me@outlook.com", "microsoft")]);
    wait_until("mailboxes", || {
        call(&engine, "mailboxes", json!({})).unwrap()["me@outlook.com"].as_array().is_some_and(|boxes| !boxes.is_empty())
    });
    let boxes = call(&engine, "mailboxes", json!({})).unwrap();
    let names: Vec<(&str, &str)> = boxes["me@outlook.com"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| (b["role"].as_str().unwrap(), b["name"].as_str().unwrap()))
        .collect();
    assert_eq!(
        names,
        [("inbox", "Inbox"), ("sent", "Sent"), ("drafts", "Drafts"), ("archive", "Archive"), ("junk", "Spam"), ("trash", "Trash"), ("other", "Inbox/Projects")]
    );
    let listing = call(&engine, "mail.list", json!({})).unwrap();
    assert_eq!(ids(&listing), ["me@outlook.com|g1@outlook", "me@outlook.com|g2@outlook"]);
    let plan = &listing["conversations"][0];
    assert_eq!((plan["messageCount"].clone(), plan["unread"].clone()), (json!(3), json!(true)));
    assert_eq!(plan["participants"], json!(["Bob", "me"]));
    assert_eq!(listing["next"], Value::Null);

    let shown = call(&engine, "mail.show", json!({ "id": "me@outlook.com|g2@outlook", "html": true })).unwrap();
    let message = &shown["messages"][0];
    let html = message["html"].as_str().unwrap();
    assert!(html.starts_with("<p>See <img src=\"file://") && html.contains("0-photo.jpg"), "{html}");
    assert!(html.ends_with(
        "<div class=\"ms-attached-message\"><div class=\"ms-attached-headline\">Attached message from &quot;Dan&quot; &lt;dan@x.com&gt;: Old photos</div><div class=\"ms-plain\">Inner text\n</div></div>"
    ));
    assert_eq!(message["attachments"], json!([]));
    assert_eq!(call(&engine, "mail.previews", json!({ "ids": ["me@outlook.com|g1@outlook"] })).unwrap()["me@outlook.com|g1@outlook"], "Text of g3");

    let found = call(&engine, "mail.search", json!({ "query": "photos" })).unwrap();
    assert_eq!(ids(&found), ["me@outlook.com|g2@outlook"]);
    drop(engine);
    cleanup(&config);
}

// MARK: - Accounts on their own (MS-278)

/// How a provider of `two_providers` answers: as usual, never (the connection stays open), or
/// failing (503).
#[derive(Clone, Copy, Default, PartialEq)]
enum Outage {
    #[default]
    None,
    Hang,
    Fail,
}

#[derive(Default)]
struct Outages {
    /// Outlook's requests (`/v1.0/`).
    outlook: Mutex<Outage>,
    /// Every request, the token endpoint's too.
    all: Mutex<Outage>,
    /// Gmail's inbox has a new message, `n0`, at its top.
    fresh: AtomicBool,
}

/// Gmail and Outlook on one server, answering as `gmail_server` and `graph_server` do unless
/// `outages` says otherwise.
fn two_providers(outages: Arc<Outages>) -> FakeServer {
    let counters = GmailCounters { tokens: AtomicUsize::new(0), labels: AtomicUsize::new(0), listings: AtomicUsize::new(0) };
    let mut metadata = gmail_metadata();
    let fresh = json!({
        "id": "n0", "threadId": "t-n0", "labelIds": ["INBOX", "UNREAD"], "internalDate": (BASE_MS + 3_600_000).to_string(),
        "payload": { "mimeType": "text/plain", "headers": [
            header("From", "New <new@x.com>"), header("To", "Me <me@gmail.com>"), header("Subject", "Just in"),
            header("Message-ID", "<n0@x>"),
        ]},
    });
    metadata.insert("n0".into(), fresh);
    FakeServer::start(move |request| {
        let outlook = request.path.starts_with("/v1.0/");
        let outage = match *outages.all.lock().unwrap() {
            Outage::None if outlook => *outages.outlook.lock().unwrap(),
            all => all,
        };
        match outage {
            Outage::Hang => return Reply::bytes(200, Vec::new()).after(Duration::from_secs(3600)),
            Outage::Fail => return Reply::status(503, json!({ "error": { "message": "Service unavailable" } })),
            Outage::None => {}
        }
        if request.path == "/token" {
            return token_reply(&counters.tokens);
        }
        if outlook {
            return graph_reply(request);
        }
        if outages.fresh.load(Ordering::SeqCst)
            && request.path == "/gmail/v1/users/me/messages"
            && request.param("labelIds") == Some("INBOX")
            && request.param("pageToken").is_none()
        {
            let ids = std::iter::once("n0".to_string()).chain((0..49).map(|n| format!("i{n:02}")));
            let items: Vec<Value> = ids.map(|id| json!({ "id": id })).collect();
            return Reply::json(json!({ "messages": items, "nextPageToken": "p2" }));
        }
        gmail_reply(request, &counters, &metadata)
    })
}

const BOTH: [(&str, &str); 2] = [("me@gmail.com", "google"), ("me@outlook.com", "microsoft")];

/// The unified inbox's conversation ids as the engine holds them (`cached`, what front ends
/// show), none while it can't list yet.
fn held(engine: &Engine, limit: usize) -> Vec<String> {
    call(engine, "mail.list", json!({ "cached": true, "limit": limit })).map(|listing| ids(&listing)).unwrap_or_default()
}

/// `status`'s line for `account`: whether its mailboxes loaded, and its problem.
fn account_status(engine: &Engine, account: &str) -> (bool, Value) {
    let status = call(engine, "status", json!({})).unwrap();
    let line = status["accounts"].as_array().unwrap().iter().find(|line| line["id"] == account).unwrap().clone();
    (line["mailboxesLoaded"] == json!(true), line["problem"].clone())
}

/// Whether `event` arrives within 5 s.
fn heard(events: &mpsc::Receiver<&'static str>, event: &str) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
        match events.recv_timeout(left) {
            Ok(heard) if heard == event => return true,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    false
}

#[test]
fn an_account_that_never_answers_holds_up_no_other() {
    let outages = Arc::new(Outages::default());
    *outages.outlook.lock().unwrap() = Outage::Hang;
    let server = two_providers(outages.clone());
    let (engine, config) = engine_for(&server, &BOTH);
    // Gmail's inbox lists while Outlook's first requests still wait for an answer.
    wait_until("Gmail's inbox", || held(&engine, 25).contains(&"me@gmail.com|i00@x".to_string()));
    assert_eq!(account_status(&engine, "me@gmail.com"), (true, Value::Null));
    assert_eq!(account_status(&engine, "me@outlook.com"), (false, Value::Null));
    drop(engine);
    cleanup(&config);
}

#[test]
fn an_account_that_fails_says_so_on_its_own_and_loads_once_it_answers() {
    let outages = Arc::new(Outages::default());
    *outages.outlook.lock().unwrap() = Outage::Fail;
    let server = two_providers(outages.clone());
    let (engine, config) = engine_for(&server, &BOTH);
    wait_until("Gmail's inbox", || held(&engine, 25).contains(&"me@gmail.com|i00@x".to_string()));
    wait_until("Outlook's problem", || account_status(&engine, "me@outlook.com").1 == json!("Service unavailable"));
    assert_eq!(account_status(&engine, "me@gmail.com"), (true, Value::Null));

    // A refresh tries the account again; it loads, and its problem goes.
    *outages.outlook.lock().unwrap() = Outage::None;
    call(&engine, "refresh", json!({})).unwrap();
    wait_until("Outlook's inbox", || held(&engine, 25).contains(&"me@outlook.com|g1@outlook".to_string()));
    wait_until("Outlook's problem gone", || account_status(&engine, "me@outlook.com") == (true, Value::Null));

    // New mail in one account shows, and front ends hear of it, while another never answers.
    std::thread::sleep(Duration::from_millis(300));
    let (sender, events) = mpsc::channel();
    engine.subscribe(move |event| {
        let _ = sender.send(event);
    });
    *outages.outlook.lock().unwrap() = Outage::Hang;
    outages.fresh.store(true, Ordering::SeqCst);
    call(&engine, "refresh", json!({})).unwrap();
    assert!(heard(&events, "conversations"), "the new mail was announced");
    assert_eq!(held(&engine, 25)[0], "me@gmail.com|n0@x");
    drop(engine);
    cleanup(&config);
}

/// MS-537: a Gmail account whose listing Gmail refuses for load said "Refreshing this mailbox
/// timed out." after 90 s. It now says at once that Gmail is rate-limiting it, and until when.
#[test]
fn a_rate_limited_gmail_account_says_so_at_once() {
    let counters = GmailCounters { tokens: AtomicUsize::new(0), labels: AtomicUsize::new(0), listings: AtomicUsize::new(0) };
    let metadata = gmail_metadata();
    let resume = (chrono::Utc::now() + chrono::TimeDelta::minutes(20)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let server = FakeServer::start(move |request| {
        if request.path == "/token" {
            return token_reply(&counters.tokens);
        }
        if request.path == "/gmail/v1/users/me/messages" {
            return Reply::status(
                429,
                json!({ "error": {
                    "code": 429,
                    "message": format!("User-rate limit exceeded.  Retry after {resume}"),
                    "errors": [{ "reason": "rateLimitExceeded" }],
                } }),
            );
        }
        gmail_reply(request, &counters, &metadata)
    });
    let (engine, config) = engine_for(&server, &[("me@gmail.com", "google")]);
    let limited = |text: &str| text.starts_with("Gmail is rate-limiting this account; it takes requests again after ");
    wait_until("mailboxes", || {
        call(&engine, "mailboxes", json!({})).unwrap()["me@gmail.com"].as_array().is_some_and(|boxes| !boxes.is_empty())
    });
    let start = std::time::Instant::now();
    let listing = call(&engine, "mail.list", json!({ "account": "me@gmail.com", "mailbox": "inbox" })).unwrap();
    assert!(start.elapsed() < Duration::from_secs(5), "listing took {:?}", start.elapsed());
    let failures = listing["failures"].as_array().unwrap();
    assert!(failures.iter().any(|failure| failure.as_str().is_some_and(|text| text.contains(" Inbox: Gmail is rate-limiting"))), "{listing}");
    wait_until("the account's problem", || account_status(&engine, "me@gmail.com").1.as_str().is_some_and(limited));
    drop(engine);
    cleanup(&config);
}

#[test]
fn expired_token_reports_needs_reauth_and_reauth_recovers_in_place() {
    let expired = Arc::new(AtomicBool::new(false));
    let expired_flag = expired.clone();
    let fresh = Arc::new(AtomicBool::new(false));
    let fresh_flag = fresh.clone();
    let counters = GmailCounters { tokens: AtomicUsize::new(0), labels: AtomicUsize::new(0), listings: AtomicUsize::new(0) };
    let mut metadata = gmail_metadata();
    metadata.insert(
        "n0".into(),
        json!({
            "id": "n0", "threadId": "t-n0", "labelIds": ["INBOX", "UNREAD"], "internalDate": (BASE_MS + 3_600_000).to_string(),
            "payload": { "mimeType": "text/plain", "headers": [
                header("From", "New <new@x.com>"), header("To", "Me <me@gmail.com>"), header("Subject", "Recovered"),
                header("Message-ID", "<n0@x>"),
            ]},
        }),
    );
    let claims = base64::Engine::encode(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        json!({ "email": "me@gmail.com", "name": "Me" }).to_string(),
    );
    let id_token = format!("e30.{claims}.sig");
    let server = FakeServer::start(move |request| {
        if request.path == "/token" {
            let form = request.form();
            if form.get("grant_type").map(String::as_str) == Some("authorization_code") {
                expired_flag.store(false, Ordering::SeqCst);
                return Reply::json(json!({
                    "access_token": "at-reauthed",
                    "expires_in": 3600,
                    "refresh_token": "rt-reauthed",
                    "scope": "openid email https://mail.google.com/ https://www.googleapis.com/auth/calendar.readonly",
                    "id_token": id_token,
                }));
            }
            if expired_flag.load(Ordering::SeqCst) {
                return Reply::status(
                    400,
                    json!({ "error": "invalid_grant", "error_description": "Token has been expired or revoked." }),
                );
            }
            return token_reply(&counters.tokens);
        }
        if expired_flag.load(Ordering::SeqCst) {
            return Reply::status(401, json!({ "error": { "message": "Invalid Credentials" } }));
        }
        if fresh_flag.load(Ordering::SeqCst)
            && request.path == "/gmail/v1/users/me/messages"
            && request.param("labelIds") == Some("INBOX")
            && request.param("pageToken").is_none()
        {
            let ids = std::iter::once("n0".to_string()).chain((0..49).map(|n| format!("i{n:02}")));
            let items: Vec<Value> = ids.map(|id| json!({ "id": id })).collect();
            return Reply::json(json!({ "messages": items, "nextPageToken": "p2" }));
        }
        gmail_reply(request, &counters, &metadata)
    });

    let port = crate::testkit::free_port();
    let mut cfg = crate::testkit::server_config(&server);
    cfg.oauth.redirect_port = port;
    cfg.oauth.open_url = crate::testkit::redirecting_browser(port, "code=reauth-code");
    let account = json!({
        "id": "me@gmail.com",
        "provider": "google",
        "label": "Personal",
        "scopes": ["openid", "email", "https://mail.google.com/", "https://www.googleapis.com/auth/calendar.readonly"],
    });
    crate::testkit::sign_in_all(&cfg, &[account]);
    // Give the saved Google client a secret so `accounts.reauth` can reuse it directly.
    let kc = crate::keychain::Keychain::new(cfg.keychain_service.clone(), cfg.keychain_directory.clone());
    let mut sign_ins = kc.load().unwrap();
    sign_ins.clients.insert(
        "me@gmail.com".into(),
        crate::OAuthClient { id: "google-client".into(), secret: Some("google-secret".into()) },
    );
    kc.store(&sign_ins).unwrap();

    let engine = Engine::start(cfg.clone());
    wait_until("initial inbox", || held(&engine, 25).contains(&"me@gmail.com|i00@x".to_string()));

    // Refresh token expires: API returns 401 -> refresh gets invalid_grant -> status flags needsReauth.
    expired.store(true, Ordering::SeqCst);
    call(&engine, "refresh", json!({})).unwrap();
    wait_until("needsReauth status", || {
        let status = call(&engine, "status", json!({})).unwrap();
        let line = status["accounts"].as_array().unwrap().iter().find(|a| a["id"] == "me@gmail.com").unwrap();
        line["needsReauth"] == json!(true)
            && line["problem"].as_str().is_some_and(|p| p.contains("sign in again"))
    });

    // Re-authenticating in place updates the refresh token, keeps the label & calendar scope,
    // clears problem/needsReauth immediately, and fetches fresh mail.
    fresh.store(true, Ordering::SeqCst);
    let updated = call(&engine, "accounts.reauth", json!({ "account": "me@gmail.com" })).unwrap();
    assert_eq!(updated["label"], json!("Personal"));
    assert!(updated["services"].as_array().unwrap().contains(&json!("calendar")));
    assert_eq!(kc.load().unwrap().refresh_tokens["me@gmail.com"], "rt-reauthed");

    wait_until("problem cleared after reauth", || {
        let status = call(&engine, "status", json!({})).unwrap();
        let line = status["accounts"].as_array().unwrap().iter().find(|a| a["id"] == "me@gmail.com").unwrap();
        line["needsReauth"] == json!(false) && line["problem"].is_null()
    });
    wait_until("fresh mail fetched after reauth", || held(&engine, 25).contains(&"me@gmail.com|n0@x".to_string()));
    drop(engine);
    cleanup(&cfg);
}

#[test]
fn the_cached_list_shows_before_any_provider_answers() {
    let outages = Arc::new(Outages::default());
    let server = two_providers(outages.clone());
    let (engine, config) = engine_for(&server, &BOTH);
    wait_until("both inboxes", || {
        let held = held(&engine, 25);
        held.contains(&"me@gmail.com|i00@x".to_string()) && held.contains(&"me@outlook.com|g1@outlook".to_string())
    });
    // mail.db's writer catches up.
    std::thread::sleep(Duration::from_secs(1));
    drop(engine);

    // Next launch, every provider (and the token endpoint) keeps its connections open forever.
    *outages.all.lock().unwrap() = Outage::Hang;
    let engine = Arc::new(Engine::start(config.clone()));
    wait_until("restored mailboxes", || {
        let boxes = call(&engine, "mailboxes", json!({})).unwrap();
        boxes["me@gmail.com"].is_array() && boxes["me@outlook.com"].is_array()
    });
    // A front end's first list: a page longer than what is held, which asks no provider for more.
    let (sender, answer) = mpsc::channel();
    let asking = engine.clone();
    std::thread::spawn(move || {
        let _ = sender.send(held(&asking, 100));
    });
    let listed = answer.recv_timeout(Duration::from_secs(3)).expect("the held list answers at once");
    assert!(listed.contains(&"me@gmail.com|i00@x".to_string()) && listed.contains(&"me@outlook.com|g1@outlook".to_string()), "{listed:?}");
    cleanup(&config);
}

#[test]
fn fetches_gmail_body_over_imap_before_api_and_falls_back_when_missing() {
    use crate::fake_imap::{FakeImapConfig, FakeImapMessage, FakeImapServer};
    use crate::testkit::{mail_account, server_config, sign_in_all};

    let counters = Arc::new(GmailCounters {
        tokens: AtomicUsize::new(0),
        labels: AtomicUsize::new(0),
        listings: AtomicUsize::new(0),
    });
    let full_ids = Arc::new(Mutex::new(Vec::<String>::new()));
    let attachment_requests = Arc::new(AtomicUsize::new(0));
    let mut metadata = gmail_metadata();
    let msg_id_1 = 0x11be0a6e39d8e501u64;
    let id_1 = format!("{msg_id_1:x}");
    let msg_id_2 = 0x11be0a6e39d8e502u64;
    let id_2 = format!("{msg_id_2:x}");
    metadata.insert(
        id_1.clone(),
        json!({
            "id": id_1, "threadId": "t-imap-1", "labelIds": ["INBOX"],
            "internalDate": BASE_MS.to_string(), "sizeEstimate": 4096,
            "payload": { "mimeType": "multipart/mixed", "headers": [
                header("From", "Ann <ann@x.com>"), header("To", "Me <me@gmail.com>"),
                header("Subject", "IMAP Body"), header("Message-ID", "<imap1@x>"),
            ]},
        }),
    );
    metadata.insert(
        id_2.clone(),
        json!({
            "id": id_2, "threadId": "t-imap-2", "labelIds": ["INBOX"],
            "internalDate": (BASE_MS - 60_000).to_string(), "sizeEstimate": 512,
            "payload": { "mimeType": "text/plain", "headers": [
                header("From", "Bob <bob@x.com>"), header("To", "Me <me@gmail.com>"),
                header("Subject", "Nil Body"), header("Message-ID", "<imap2@x>"),
            ]},
        }),
    );
    metadata.insert(
        "7a0".into(),
        json!({
            "id": "7a0", "threadId": "t-trash", "labelIds": ["TRASH"],
            "internalDate": (BASE_MS - 120_000).to_string(), "sizeEstimate": 256,
            "payload": { "mimeType": "text/plain", "headers": [
                header("From", "Dee <dee@x.com>"), header("To", "Me <me@gmail.com>"),
                header("Subject", "Trashed"), header("Message-ID", "<trash@x>"),
            ]},
        }),
    );

    let server = {
        let (counters, metadata, full_ids, attachment_requests, id_1, id_2) = (
            counters.clone(),
            metadata.clone(),
            full_ids.clone(),
            attachment_requests.clone(),
            id_1.clone(),
            id_2.clone(),
        );
        FakeServer::start(move |request| {
            if request.path == "/token" {
                return token_reply(&counters.tokens);
            }
            if request.path == "/batch/gmail/v1" {
                return gmail_batch(request, &metadata);
            }
            if request.path == "/gmail/v1/users/me/messages" {
                let ids: Vec<String> = match (request.param("labelIds"), request.param("q")) {
                    (Some("INBOX"), _) => vec![id_1.clone(), id_2.clone()],
                    (Some("TRASH"), _) => vec!["7a0".into()],
                    _ => vec![],
                };
                let items: Vec<Value> = ids.iter().map(|id| json!({ "id": id })).collect();
                return Reply::json(json!({ "messages": items, "resultSizeEstimate": items.len() }));
            }
            if request.path.contains("/attachments/") {
                attachment_requests.fetch_add(1, Ordering::SeqCst);
            } else if let Some(id) = request.path.strip_prefix("/gmail/v1/users/me/messages/")
                && request.param("format") == Some("full")
            {
                full_ids.lock().unwrap().push(id.to_string());
            }
            gmail_reply(request, &counters, &metadata)
        })
    };

    let raw_1 = concat!(
        "From: Ann <ann@x.com>\r\n",
        "To: Me <me@gmail.com>\r\n",
        "Cc: Cy <cy@x.com>\r\n",
        "Reply-To: Ann Reply <ann-reply@x.com>\r\n",
        "References: <ref0@x>\r\n",
        "Subject: IMAP Body\r\n",
        "Message-ID: <imap1@x>\r\n",
        "Content-Type: multipart/mixed; boundary=\"mix\"\r\n\r\n",
        "--mix\r\n",
        "Content-Type: multipart/related; boundary=\"rel\"\r\n\r\n",
        "--rel\r\n",
        "Content-Type: multipart/alternative; boundary=\"alt\"\r\n\r\n",
        "--alt\r\n",
        "Content-Type: text/plain; charset=utf-8\r\n\r\n",
        "Hello via IMAP\r\n",
        "--alt\r\n",
        "Content-Type: text/html; charset=utf-8\r\n\r\n",
        "<p>Hello <img src=\"cid:logo@x\"></p>\r\n",
        "--alt--\r\n",
        "--rel\r\n",
        "Content-Type: image/png; name=\"logo.png\"\r\n",
        "Content-ID: <logo@x>\r\n",
        "Content-Transfer-Encoding: base64\r\n\r\n",
        "cG5n\r\n",
        "--rel--\r\n",
        "--mix\r\n",
        "Content-Type: application/pdf\r\n",
        "Content-Disposition: attachment; filename=\"menu.pdf\"\r\n",
        "Content-Transfer-Encoding: base64\r\n\r\n",
        "JVBERg==\r\n",
        "--mix--\r\n"
    );

    let imap = FakeImapServer::start(FakeImapConfig {
        messages: vec![
            FakeImapMessage {
                uid: 101,
                msg_id: msg_id_1,
                thr_id: 0x22be0a6e39d8e501,
                labels: vec!["\\Inbox".into()],
                flags: vec!["\\Seen".into()],
                internal_date: "14-Nov-2026 08:00:00 +0000".into(),
                size: raw_1.len() as u32,
                bodystructure: r#"(("TEXT" "PLAIN" ("CHARSET" "UTF-8") NIL NIL "7BIT" 14 1 NIL NIL NIL)("APPLICATION" "PDF" ("NAME" "menu.pdf") NIL NIL "BASE64" 8 NIL ("ATTACHMENT" ("FILENAME" "menu.pdf")) NIL) "MIXED" ("BOUNDARY" "mix") NIL NIL)"#.into(),
                headers: vec![
                    ("From".into(), "Ann <ann@x.com>".into()),
                    ("To".into(), "Me <me@gmail.com>".into()),
                    ("Subject".into(), "IMAP Body".into()),
                    ("Message-ID".into(), "<imap1@x>".into()),
                ],
                raw: Some(raw_1.as_bytes().to_vec()),
            },
            FakeImapMessage {
                uid: 102,
                msg_id: msg_id_2,
                thr_id: 0x22be0a6e39d8e502,
                labels: vec!["\\Inbox".into()],
                flags: vec!["\\Seen".into()],
                internal_date: "14-Nov-2026 07:59:00 +0000".into(),
                size: 512,
                bodystructure: r#"("TEXT" "PLAIN" ("CHARSET" "UTF-8") NIL NIL "7BIT" 10 1 NIL NIL NIL)"#.into(),
                headers: vec![
                    ("From".into(), "Bob <bob@x.com>".into()),
                    ("To".into(), "Me <me@gmail.com>".into()),
                    ("Subject".into(), "Nil Body".into()),
                    ("Message-ID".into(), "<imap2@x>".into()),
                ],
                raw: None,
            },
        ],
        ..FakeImapConfig::default()
    });

    let mut config = server_config(&server);
    config.endpoints.gmail.imap = Some(imap.endpoint.clone());
    sign_in_all(&config, &[mail_account("me@gmail.com", "google")]);
    let engine = Engine::start(config.clone());
    wait_until("mailboxes", || {
        call(&engine, "mailboxes", json!({})).unwrap()["me@gmail.com"].as_array().is_some_and(|boxes| !boxes.is_empty())
    });
    call(&engine, "mail.list", json!({ "limit": 25 })).unwrap();

    // 1. Message with raw MIME on IMAP loads without touching REST format=full or attachments.
    let shown = call(&engine, "mail.show", json!({ "id": "me@gmail.com|imap1@x", "html": true })).unwrap();
    assert!(!full_ids.lock().unwrap().contains(&id_1), "IMAP body must avoid REST format=full: {:?}", full_ids.lock().unwrap());
    assert_eq!(attachment_requests.load(Ordering::SeqCst), 0, "IMAP body must avoid REST attachment fetch");
    let fetches_after_1 = imap.body_fetches.load(Ordering::SeqCst);
    assert!(fetches_after_1 >= 1);
    let msg = &shown["messages"][0];
    assert_eq!(msg["text"], "Hello via IMAP");
    assert_eq!(msg["cc"][0], "Cy <cy@x.com>");
    let html = msg["html"].as_str().unwrap();
    assert!(html.starts_with("<p>Hello <img src=\"file://") && html.ends_with("/0-logo.png\"></p>"), "{html}");
    let att_path = msg["attachments"][0]["path"].as_str().unwrap();
    assert_eq!(std::fs::read(att_path).unwrap(), b"%PDF");

    // 2. Message returning BODY[] NIL falls back to REST format=full without disabling IMAP.
    let shown_2 = call(&engine, "mail.show", json!({ "id": "me@gmail.com|imap2@x" })).unwrap();
    assert_eq!(shown_2["messages"][0]["text"], format!("Body of {id_2}"));
    assert!(full_ids.lock().unwrap().contains(&id_2), "BODY[] NIL must fall back to REST format=full");

    // Second show of imap1 hits cache without fetching over IMAP or REST again.
    let fetches_before_repeat = imap.body_fetches.load(Ordering::SeqCst);
    call(&engine, "mail.show", json!({ "id": "me@gmail.com|imap1@x" })).unwrap();
    assert_eq!(imap.body_fetches.load(Ordering::SeqCst), fetches_before_repeat);

    // 3. Message in Trash skips All Mail IMAP and falls back to REST format=full.
    let trash = call(&engine, "mail.list", json!({ "mailbox": "trash" })).unwrap();
    let trash_id = trash["conversations"][0]["id"].as_str().unwrap();
    let shown_trash = call(&engine, "mail.show", json!({ "id": trash_id })).unwrap();
    assert_eq!(shown_trash["messages"][0]["text"], "Body of 7a0");
    assert!(full_ids.lock().unwrap().contains(&"7a0".to_string()));
    assert_eq!(imap.body_fetches.load(Ordering::SeqCst), fetches_before_repeat);
    drop(engine);
    cleanup(&config);
}

/// When fetching older pages fails transiently (leaving the page empty while the provider still
/// has more mail), `mail.list` must keep the caller's `next` cursor so a later retry loads the
/// older messages instead of stopping pagination permanently (MS-415).
#[test]
fn paging_preserves_cursor_on_transient_failure_and_recovers() {
    let fail_page_two = Arc::new(AtomicBool::new(true));
    let failing = fail_page_two.clone();
    let tokens = Arc::new(AtomicUsize::new(0));
    let base_url = Arc::new(std::sync::OnceLock::<String>::new());
    let base_for_handler = base_url.clone();
    let server = FakeServer::start(move |request| {
        if request.path == "/token" {
            return token_reply(&tokens);
        }
        let Some(resource) = request.path.strip_prefix("/v1.0/") else {
            return Reply::status(404, json!({ "error": { "message": "Not found" } }));
        };
        match resource {
            "me" => Reply::json(json!({ "displayName": "Me", "mail": "me@outlook.com" })),
            "me/mailFolders" => Reply::json(json!({ "value": [
                { "id": "F-inbox", "displayName": "Inbox", "childFolderCount": 0, "totalItemCount": 80, "unreadItemCount": 0 },
                { "id": "F-sent", "displayName": "Sent Items", "childFolderCount": 0, "totalItemCount": 0, "unreadItemCount": 0 },
            ]})),
            "me/mailFolders/inbox" => Reply::json(json!({ "id": "F-inbox" })),
            "me/mailFolders/sentitems" => Reply::json(json!({ "id": "F-sent" })),
            "me/mailFolders/F-inbox/messages" => {
                let page = request.param("page").and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
                if page == 1 && failing.load(Ordering::SeqCst) {
                    return Reply::status(403, json!({ "error": { "message": "Forbidden temporarily" } }));
                }
                let start = page * 50;
                let end = (start + 50).min(80);
                let value: Vec<Value> = (start..end)
                    .map(|n| graph_message(&format!("m{n:03}"), &format!("c{n:03}"), ("Person", "p@x.com"), &format!("Topic {n}"), -(n as i64)))
                    .collect();
                let mut body = json!({ "value": value });
                if end < 80 {
                    body["@odata.nextLink"] = json!(format!("{}/v1.0/me/mailFolders/F-inbox/messages?page={}", base_for_handler.get().unwrap(), page + 1));
                }
                Reply::json(body)
            }
            other if other.starts_with("me/mailFolders/") && other.ends_with("/messages") => {
                Reply::json(json!({ "value": [] }))
            }
            other if other.starts_with("me/messages/") => {
                Reply::json(json!({ "body": { "contentType": "text", "content": "ok" } }))
            }
            _ => Reply::status(404, json!({ "error": { "message": "Not found" } })),
        }
    });
    base_url.set(server.base.clone()).unwrap();

    let (engine, config) = engine_for(&server, &[("me@outlook.com", "microsoft")]);
    wait_until("mailboxes", || {
        call(&engine, "mailboxes", json!({})).unwrap()["me@outlook.com"].as_array().is_some_and(|boxes| !boxes.is_empty())
    });

    let first = call(&engine, "mail.list", json!({ "limit": 50 })).unwrap();
    assert_eq!(ids(&first).len(), 50);
    let cursor = first["next"].as_str().expect("first page must carry a next cursor").to_string();

    // Transient failure on page 2 returns an empty page with a failure message, yet preserves `next`.
    let failed = call(&engine, "mail.list", json!({ "limit": 50, "cursor": cursor })).unwrap();
    assert_eq!(ids(&failed).len(), 0);
    assert!(!failed["failures"].as_array().unwrap().is_empty(), "{failed}");
    assert_eq!(failed["next"].as_str(), Some(cursor.as_str()), "cursor must be kept when more mail remains");

    // Once the provider recovers, retrying with the preserved cursor loads the remaining 30 messages.
    fail_page_two.store(false, Ordering::SeqCst);
    let second = call(&engine, "mail.list", json!({ "limit": 50, "cursor": cursor })).unwrap();
    assert_eq!(ids(&second).len(), 30);
    assert_eq!(second["failures"], json!([]));
    assert!(second["next"].is_null(), "reached end of mailbox: {second}");
    drop(engine);
    cleanup(&config);
}

/// When mail.db holds >6 pages (350 envelopes) with a stale cursor and no in-memory restart
/// cursor yet, paging past the cached mail recovers via a fresh first page, catches up past all
/// 350 already-cached envelopes without tripping `AGENT_PAGE_ROUNDS`, and returns the older mail
/// (MS-415).
#[test]
fn paging_recovers_stale_disk_cursor_past_more_than_six_cached_pages() {
    use crate::cache::{CachedListing, MailCache};
    use crate::model::{Address, Envelope, Mailbox, MailboxKey, MailboxRole, date_from_unix};
    use std::collections::BTreeSet;

    let mut cached_envelopes = Vec::new();
    for n in 0..350 {
        let id = format!("old{n:03}");
        cached_envelopes.push(Arc::new(Envelope {
            id: id.clone(),
            thread: Some(format!("c-{id}")),
            message_id: Some(format!("{id}@outlook")),
            in_reply_to: Vec::new(),
            flags: BTreeSet::new(),
            subject: format!("Archive {n}"),
            from: vec![Address::new(Some(format!("Person {n}")), &format!("p{n}@x.com"))],
            to: vec![Address::new(Some("Me".into()), "me@outlook.com")],
            date: Some(date_from_unix((BASE_MS / 1000 - (n as i64) * 60) as f64)),
            size: 100,
            has_attachment: Some(false),
            tags: BTreeSet::new(),
            provider_category: None,
            important: false,
        }));
    }

    let tokens = Arc::new(AtomicUsize::new(0));
    let base_url = Arc::new(std::sync::OnceLock::<String>::new());
    let base_for_handler = base_url.clone();
    let server = FakeServer::start(move |request| {
        if request.path == "/token" {
            return token_reply(&tokens);
        }
        let Some(resource) = request.path.strip_prefix("/v1.0/") else {
            return Reply::status(404, json!({ "error": { "message": "Not found" } }));
        };
        match resource {
            "me" => Reply::json(json!({ "displayName": "Me", "mail": "me@outlook.com" })),
            "me/mailFolders" => Reply::json(json!({ "value": [
                { "id": "F-inbox", "displayName": "Inbox", "childFolderCount": 0, "totalItemCount": 0, "unreadItemCount": 0 },
                { "id": "F-sent", "displayName": "Sent Items", "childFolderCount": 0, "totalItemCount": 0, "unreadItemCount": 0 },
                { "id": "F-projects", "displayName": "Projects", "childFolderCount": 0, "totalItemCount": 400, "unreadItemCount": 0 },
            ]})),
            "me/mailFolders/inbox" => Reply::json(json!({ "id": "F-inbox" })),
            "me/mailFolders/sentitems" => Reply::json(json!({ "id": "F-sent" })),
            "me/mailFolders/F-projects/messages" => {
                if request.param("stale").is_some() {
                    return Reply::status(410, json!({ "error": { "message": "Expired skiptoken" } }));
                }
                let page = request.param("page").and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
                let start = page * 50;
                let end = (start + 50).min(400);
                let value: Vec<Value> = (start..end)
                    .map(|n| graph_message(&format!("old{n:03}"), &format!("c-old{n:03}"), ("Person", "p@x.com"), &format!("Archive {n}"), -(n as i64)))
                    .collect();
                let mut body = json!({ "value": value });
                if end < 400 {
                    body["@odata.nextLink"] = json!(format!("{}/v1.0/me/mailFolders/F-projects/messages?page={}", base_for_handler.get().unwrap(), page + 1));
                }
                Reply::json(body)
            }
            other if other.starts_with("me/mailFolders/") && other.ends_with("/messages") => {
                Reply::json(json!({ "value": [] }))
            }
            other if other.starts_with("me/messages/") => {
                Reply::json(json!({ "body": { "contentType": "text", "content": "ok" } }))
            }
            _ => Reply::status(404, json!({ "error": { "message": "Not found" } })),
        }
    });
    base_url.set(server.base.clone()).unwrap();

    let config = crate::testkit::server_config(&server);
    crate::testkit::sign_in_all(&config, &[crate::testkit::mail_account("me@outlook.com", "microsoft")]);
    let stale_link = format!("{}/v1.0/me/mailFolders/F-projects/messages?stale=1", server.base);
    {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let cache = MailCache::new(config.support_directory.join("mail.db"), config.cache_directory.clone());
            cache.save_mailboxes(
                &[
                    Mailbox { account: "me@outlook.com".into(), id: "F-inbox".into(), name: "Inbox".into(), role: MailboxRole::Inbox, unread: None, total: None },
                    Mailbox { account: "me@outlook.com".into(), id: "F-sent".into(), name: "Sent".into(), role: MailboxRole::Sent, unread: None, total: None },
                    Mailbox { account: "me@outlook.com".into(), id: "F-projects".into(), name: "Projects".into(), role: MailboxRole::Other, unread: None, total: None },
                ],
                "me@outlook.com",
            );
            cache.save_listing(
                CachedListing { envelopes: cached_envelopes, next: Some(stale_link) },
                &MailboxKey::new("me@outlook.com", "F-projects"),
            );
            cache.flush().await;
        });
    }

    let engine = Engine::start(config.clone());
    wait_until("mailboxes", || {
        call(&engine, "mailboxes", json!({})).unwrap()["me@outlook.com"].as_array().is_some_and(|boxes| boxes.len() >= 3)
    });

    let cached = call(&engine, "mail.list", json!({ "mailbox": "F-projects", "account": "me@outlook.com", "cached": true, "limit": 200 })).unwrap();
    assert_eq!(ids(&cached).len(), 200);
    let c200 = cached["next"].as_str().unwrap().to_string();
    let cached2 = call(&engine, "mail.list", json!({ "mailbox": "F-projects", "account": "me@outlook.com", "cached": true, "limit": 200, "cursor": c200 })).unwrap();
    assert_eq!(ids(&cached2).len(), 150);
    let c350 = cached2["next"].as_str().expect("cached listing still has disk cursor").to_string();

    // Hits stale cursor (410), restarts from page 1, catches up past all 7 cached pages, and
    // returns the 50 older conversations (350..400) in one call.
    let older = call(&engine, "mail.list", json!({ "mailbox": "F-projects", "account": "me@outlook.com", "limit": 100, "cursor": c350 })).unwrap();
    assert_eq!(ids(&older).len(), 50, "expected all 50 older conversations after catch-up: {older}");
    assert_eq!(older["failures"], json!([]));
    assert!(older["next"].is_null());
    assert_eq!(older["conversations"][0]["id"], "me@outlook.com|old350@outlook");
    assert_eq!(older["conversations"][49]["id"], "me@outlook.com|old399@outlook");
    drop(engine);
    cleanup(&config);
}

/// New-mail watch (`mail.watch` / `subscribe_new_mail`, MS-452): ignores startup baseline, own
/// mail, already-read mail, drafts, restored/undone mail, and page-2 backfill, while emitting
/// newly arrived unread incoming mail and new replies in existing threads with snippets.
#[test]
fn watch_notifies_only_newly_arrived_unread_incoming_inbox_mail() {
    struct BoxState {
        inbox: Vec<Value>,
        trash: Vec<Value>,
        next_link: Option<String>,
    }

    fn msg(
        id: &str,
        conv: &str,
        from: (&str, &str),
        subject: &str,
        offset_secs: i64,
        is_read: bool,
        is_draft: bool,
    ) -> Value {
        let mut m = graph_message(id, conv, from, subject, offset_secs);
        m["isRead"] = json!(is_read);
        m["isDraft"] = json!(is_draft);
        m
    }

    let state = Arc::new(Mutex::new(BoxState {
        inbox: vec![
            msg("m1", "c1", ("Ann", "ann@x.com"), "Thread one", 0, false, false),
            msg("m0", "c0", ("Bob", "bob@x.com"), "Older", -120, false, false),
        ],
        trash: vec![msg("tr1", "ctr1", ("Trash Sender", "tr@x.com"), "Old trash", -300, false, false)],
        next_link: None,
    }));
    let server_state = state.clone();
    let tokens = Arc::new(AtomicUsize::new(0));
    let server = FakeServer::start(move |request| {
        if request.path == "/token" {
            return token_reply(&tokens);
        }
        let Some(resource) = request.path.strip_prefix("/v1.0/") else {
            return Reply::status(404, json!({ "error": { "message": "Not found" } }));
        };
        let mut st = server_state.lock().unwrap();
        match resource {
            "me" => Reply::json(json!({ "displayName": "Me", "mail": "me@outlook.com" })),
            "me/mailFolders" => Reply::json(json!({ "value": [
                { "id": "F-inbox", "displayName": "Inbox", "childFolderCount": 0, "totalItemCount": st.inbox.len(), "unreadItemCount": st.inbox.len() },
                { "id": "F-sent", "displayName": "Sent Items", "childFolderCount": 0, "totalItemCount": 0, "unreadItemCount": 0 },
                { "id": "F-archive", "displayName": "Archive", "childFolderCount": 0, "totalItemCount": 0, "unreadItemCount": 0 },
                { "id": "F-trash", "displayName": "Deleted Items", "childFolderCount": 0, "totalItemCount": st.trash.len(), "unreadItemCount": st.trash.len() },
            ]})),
            "me/mailFolders/inbox" => Reply::json(json!({ "id": "F-inbox" })),
            "me/mailFolders/sentitems" => Reply::json(json!({ "id": "F-sent" })),
            "me/mailFolders/archive" => Reply::json(json!({ "id": "F-archive" })),
            "me/mailFolders/deleteditems" => Reply::json(json!({ "id": "F-trash" })),
            "me/mailFolders/F-inbox/messages" => {
                let mut body = json!({ "value": st.inbox });
                if let Some(next) = &st.next_link {
                    body["@odata.nextLink"] = json!(next);
                }
                Reply::json(body)
            }
            "me/mailFolders/F-trash/messages" => Reply::json(json!({ "value": st.trash })),
            other if other.starts_with("me/mailFolders/") && other.ends_with("/messages") => {
                Reply::json(json!({ "value": [] }))
            }
            other if other.starts_with("me/messages/") && other.ends_with("/move") => {
                let id = other.trim_start_matches("me/messages/").trim_end_matches("/move");
                let body: Value = serde_json::from_str(&request.text()).unwrap_or(Value::Null);
                let dest = body["destinationId"].as_str().unwrap_or("").to_string();
                if dest == "F-inbox"
                    && let Some(pos) = st.trash.iter().position(|m| m["id"] == id)
                {
                    let moved = st.trash.remove(pos);
                    st.inbox.push(moved);
                } else if dest == "F-archive"
                    && let Some(pos) = st.inbox.iter().position(|m| m["id"] == id)
                {
                    st.inbox.remove(pos);
                }
                Reply::json(json!({ "id": id }))
            }
            other if other.starts_with("me/messages/") => {
                let id = other.trim_start_matches("me/messages/");
                Reply::json(json!({
                    "body": { "contentType": "text", "content": format!("Hello from {id}") },
                    "ccRecipients": [], "attachments": [],
                }))
            }
            _ => Reply::status(404, json!({ "error": { "message": "Not found" } })),
        }
    });

    let (engine, config) = engine_for(&server, &[("me@outlook.com", "microsoft")]);
    let mut rx = engine.subscribe_new_mail();

    // Wait for initial baseline fetch to complete; startup mail must not notify.
    wait_until("initial inbox loaded", || {
        call(&engine, "mail.list", json!({ "cached": true })).ok().is_some_and(|listed| ids(&listed).len() == 2)
    });
    std::thread::sleep(Duration::from_millis(150));
    assert!(rx.try_recv().is_err(), "startup baseline must not emit new-mail notifications");

    // 1. Mix of valid new mail, reply in existing thread, own-sent mail, already-read mail, and draft.
    {
        let mut st = state.lock().unwrap();
        st.inbox.insert(0, msg("m-own", "c-own", ("Me", "me@outlook.com"), "Note to self", 10, false, false));
        st.inbox.insert(0, msg("m-read", "c-read", ("Cam", "cam@x.com"), "Already read", 20, true, false));
        st.inbox.insert(0, msg("m-draft", "c-draft", ("Dan", "dan@x.com"), "Draft", 30, false, true));
        st.inbox.insert(0, msg("m-new", "c-new", ("Eve", "eve@x.com"), "New alert", 40, false, false));
        st.inbox.insert(0, msg("m-reply", "c1", ("Ann", "ann@x.com"), "Re: Thread one", 50, false, false));
    }
    let _ = call(&engine, "mail.list", json!({})).unwrap();

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let first = rt.block_on(async { tokio::time::timeout(Duration::from_secs(5), rx.recv()).await }).unwrap().unwrap();
    let second = rt.block_on(async { tokio::time::timeout(Duration::from_secs(5), rx.recv()).await }).unwrap().unwrap();
    // Chronological order: m-new (offset +40) then m-reply (offset +50).
    assert_eq!(first.message_id, "m-new");
    assert_eq!(first.conversation_id, "me@outlook.com|m-new@outlook");
    assert_eq!(first.account, "me@outlook.com");
    assert_eq!(first.subject, "New alert");
    assert_eq!(first.from.as_ref().map(|a| a.text()).as_deref(), Some("Eve <eve@x.com>"));
    assert_eq!(first.snippet.as_deref(), Some("Hello from m-new"));
    assert!(first.unread);

    // New reply keeps the existing thread's conversation id and carries the reply's message id/snippet.
    assert_eq!(second.message_id, "m-reply");
    assert_eq!(second.conversation_id, "me@outlook.com|m1@outlook");
    assert_eq!(second.subject, "Re: Thread one");
    assert_eq!(second.snippet.as_deref(), Some("Hello from m-reply"));

    // The conversationId is immediately usable with `mail.show`.
    let shown = call(&engine, "mail.show", json!({ "id": first.conversation_id })).unwrap();
    assert_eq!(shown["id"], json!(first.conversation_id));

    // No spurious events for own/read/draft or a repeat refresh.
    let _ = call(&engine, "mail.list", json!({})).unwrap();
    std::thread::sleep(Duration::from_millis(150));
    assert!(rx.try_recv().is_err(), "own/read/draft/duplicate must not emit");

    // 2. Restoring an unread message from Trash to Inbox must not emit.
    let trash = call(&engine, "mail.list", json!({ "mailbox": "trash" })).unwrap();
    let trash_id = trash["conversations"][0]["id"].as_str().unwrap().to_string();
    call(&engine, "mail.restore", json!({ "ids": [trash_id] })).unwrap();
    let _ = call(&engine, "mail.list", json!({})).unwrap();
    std::thread::sleep(Duration::from_millis(150));
    assert!(rx.try_recv().is_err(), "restoring from trash must not emit");

    // 3. Page-2 unread backfill sliding up when `next.is_some()` must not emit.
    {
        let mut st = state.lock().unwrap();
        st.next_link = Some(format!("{}/v1.0/me/mailFolders/F-inbox/messages?page=2", server.base));
    }
    let _ = call(&engine, "mail.list", json!({})).unwrap();
    {
        let mut st = state.lock().unwrap();
        // Simulate archiving top mail and an older unread page-2 email sliding onto page 1.
        st.inbox.push(msg("m-page2", "c-page2", ("Old", "old@x.com"), "Page 2 backfill", -9999, false, false));
    }
    let _ = call(&engine, "mail.list", json!({})).unwrap();
    std::thread::sleep(Duration::from_millis(150));
    assert!(rx.try_recv().is_err(), "older page-2 backfill must not emit");

    // One-shot `mail.watch` rejects with `usage`.
    let err = call(&engine, "mail.watch", json!({})).unwrap_err();
    assert_eq!(err.code, "usage");

    drop(engine);
    cleanup(&config);
}

#[cfg(unix)]
#[test]
fn watch_over_control_socket_streams_events_and_validates_account() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;

    let a_inbox = Arc::new(Mutex::new(vec![graph_message("a0", "ca0", ("Init", "i@x.com"), "Init A", 0)]));
    let b_inbox = Arc::new(Mutex::new(vec![graph_message("b0", "cb0", ("Init", "i@x.com"), "Init B", 0)]));
    let (a_ref, b_ref) = (a_inbox.clone(), b_inbox.clone());
    let tokens = Arc::new(AtomicUsize::new(0));
    let server = FakeServer::start(move |request| {
        if request.path == "/token" {
            let who = request.text();
            let tok = if who.contains("rt-a") { "at-a" } else { "at-b" };
            tokens.fetch_add(1, Ordering::SeqCst);
            return Reply::json(json!({ "access_token": tok, "expires_in": 3599 }));
        }
        let is_a = request.header("authorization").is_some_and(|v| v.contains("at-a"));
        let Some(resource) = request.path.strip_prefix("/v1.0/") else {
            return Reply::status(404, json!({ "error": { "message": "Not found" } }));
        };
        match resource {
            "me" if is_a => Reply::json(json!({ "displayName": "A", "mail": "a@outlook.com" })),
            "me" => Reply::json(json!({ "displayName": "B", "mail": "b@outlook.com" })),
            "me/mailFolders" => Reply::json(json!({ "value": [
                { "id": "F-inbox", "displayName": "Inbox", "childFolderCount": 0, "totalItemCount": 1, "unreadItemCount": 1 },
                { "id": "F-sent", "displayName": "Sent Items", "childFolderCount": 0, "totalItemCount": 0, "unreadItemCount": 0 },
            ]})),
            "me/mailFolders/inbox" => Reply::json(json!({ "id": "F-inbox" })),
            "me/mailFolders/sentitems" => Reply::json(json!({ "id": "F-sent" })),
            "me/mailFolders/F-inbox/messages" => {
                let list = if is_a { a_ref.lock().unwrap().clone() } else { b_ref.lock().unwrap().clone() };
                Reply::json(json!({ "value": list }))
            }
            other if other.starts_with("me/mailFolders/") && other.ends_with("/messages") => {
                Reply::json(json!({ "value": [] }))
            }
            other if other.starts_with("me/messages/") => {
                let id = other.trim_start_matches("me/messages/");
                Reply::json(json!({ "body": { "contentType": "text", "content": format!("Snippet {id}") }, "ccRecipients": [], "attachments": [] }))
            }
            _ => Reply::status(404, json!({ "error": { "message": "Not found" } })),
        }
    });

    let mut config = crate::testkit::server_config(&server);
    config.control_socket = true;
    crate::testkit::sign_in_all(
        &config,
        &[
            crate::testkit::mail_account("a@outlook.com", "microsoft"),
            crate::testkit::mail_account("b@outlook.com", "microsoft"),
        ],
    );
    // Distinguish the two accounts' refresh tokens so the fake server knows which account is asking.
    {
        let kc = crate::keychain::Keychain::new(config.keychain_service.clone(), config.keychain_directory.clone());
        let mut sign_ins = kc.load().unwrap();
        sign_ins.refresh_tokens.insert("a@outlook.com".into(), "rt-a".into());
        sign_ins.refresh_tokens.insert("b@outlook.com".into(), "rt-b".into());
        kc.store(&sign_ins).unwrap();
    }
    let socket = crate::control::socket_path(&config.support_directory);
    let engine = Engine::start(config.clone());
    wait_until("socket ready", || UnixStream::connect(&socket).is_ok());
    wait_until("both inboxes seeded", || {
        call(&engine, "mail.list", json!({ "cached": true })).ok().is_some_and(|listed| ids(&listed).len() == 2)
    });

    // Invalid --account fails immediately on line 1.
    {
        let mut bad = UnixStream::connect(&socket).unwrap();
        bad.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        bad.write_all(b"{\"command\":\"mail.watch\",\"args\":{\"account\":\"nope@x.com\"}}\n").unwrap();
        let mut reader = BufReader::new(bad);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["ok"], json!(false));
        assert_eq!(v["error"]["code"], json!("unknown_account"));
    }

    // Unfiltered watcher (keeps write open, like `mailstream mail watch`) + filtered watcher (half-closed, like `nc -U`).
    let mut all_stream = UnixStream::connect(&socket).unwrap();
    all_stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    all_stream.write_all(b"{\"command\":\"mail.watch\",\"args\":{}}\n").unwrap();
    let mut all_reader = BufReader::new(all_stream);
    let mut handshake = String::new();
    all_reader.read_line(&mut handshake).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&handshake).unwrap()["result"]["watching"], json!(true));

    let mut a_stream = UnixStream::connect(&socket).unwrap();
    a_stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    a_stream.write_all(b"{\"command\":\"mail.watch\",\"args\":{\"account\":\"A@Outlook.com\"}}\n").unwrap();
    a_stream.shutdown(std::net::Shutdown::Write).unwrap();
    let mut a_reader = BufReader::new(a_stream);
    let mut handshake_a = String::new();
    a_reader.read_line(&mut handshake_a).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&handshake_a).unwrap()["result"]["watching"], json!(true));

    // Deliver new mail to b first, then a.
    {
        let mut b = b_inbox.lock().unwrap();
        let mut m = graph_message("b1", "cb1", ("Bob", "bob@x.com"), "For B", 60);
        m["isRead"] = json!(false);
        b.insert(0, m);
    }
    let _ = call(&engine, "mail.list", json!({ "account": "b@outlook.com" })).unwrap();
    {
        let mut a = a_inbox.lock().unwrap();
        let mut m = graph_message("a1", "ca1", ("Alice", "alice@x.com"), "For A", 70);
        m["isRead"] = json!(false);
        a.insert(0, m);
    }
    let _ = call(&engine, "mail.list", json!({ "account": "a@outlook.com" })).unwrap();

    let mut line1 = String::new();
    all_reader.read_line(&mut line1).unwrap();
    let mut line2 = String::new();
    all_reader.read_line(&mut line2).unwrap();
    let r1 = &serde_json::from_str::<Value>(&line1).unwrap()["result"];
    let r2 = &serde_json::from_str::<Value>(&line2).unwrap()["result"];
    assert_eq!((&r1["account"], &r1["messageId"]), (&json!("b@outlook.com"), &json!("b1")));
    assert_eq!((&r2["account"], &r2["messageId"]), (&json!("a@outlook.com"), &json!("a1")));

    let mut a_line = String::new();
    a_reader.read_line(&mut a_line).unwrap();
    let ra = &serde_json::from_str::<Value>(&a_line).unwrap()["result"];
    assert_eq!((&ra["account"], &ra["messageId"], &ra["snippet"]), (&json!("a@outlook.com"), &json!("a1"), &json!("Snippet a1")));

    drop(engine);
    cleanup(&config);
}

/// MS-505: `Mail::refresh()` (used by polling, foreground resume, push reconnect and the
/// `refresh` command) refreshes both default mailboxes (Inbox + Sent) and any non-default
/// folder currently viewed (`active_keys`), matching `refresh_account_now`.
#[test]
fn refresh_includes_active_non_default_mailbox() {
    let metadata = Arc::new(Mutex::new(gmail_metadata()));
    let trash_ids = Arc::new(Mutex::new(Vec::<String>::new()));
    let trash_requests = Arc::new(AtomicUsize::new(0));
    let (metadata_s, trash_ids_s, trash_requests_s) = (metadata.clone(), trash_ids.clone(), trash_requests.clone());
    let tokens = Arc::new(AtomicUsize::new(0));
    let server = FakeServer::start(move |request| {
        if request.path == "/token" {
            return token_reply(&tokens);
        }
        if request.path == "/batch/gmail/v1" {
            return gmail_batch(request, &metadata_s.lock().unwrap());
        }
        match request.path.strip_prefix("/gmail/v1/users/me/") {
            Some("profile") => Reply::json(json!({ "emailAddress": "me@gmail.com", "historyId": "100" })),
            Some("settings/sendAs") => {
                Reply::json(json!({ "sendAs": [{ "sendAsEmail": "me@gmail.com", "isPrimary": true }] }))
            }
            Some("labels") => Reply::json(json!({ "labels": [
                { "id": "INBOX", "name": "INBOX", "type": "system" },
                { "id": "SENT", "name": "SENT", "type": "system" },
                { "id": "TRASH", "name": "TRASH", "type": "system" },
            ]})),
            Some("history") => Reply::json(json!({ "historyId": "100" })),
            Some("messages") => {
                let ids: Vec<String> = match request.param("labelIds") {
                    Some("INBOX") => vec!["i00".into()],
                    Some("SENT") => vec!["s0".into()],
                    Some("TRASH") => {
                        trash_requests_s.fetch_add(1, Ordering::SeqCst);
                        trash_ids_s.lock().unwrap().clone()
                    }
                    _ => Vec::new(),
                };
                let items: Vec<Value> = ids.iter().map(|id| json!({ "id": id })).collect();
                Reply::json(json!({ "messages": items, "resultSizeEstimate": ids.len() }))
            }
            _ => Reply::status(404, json!({})),
        }
    });

    let (engine, config) = engine_for(&server, &[("me@gmail.com", "google")]);
    wait_until("initial inbox loaded", || {
        call(&engine, "mail.list", json!({ "cached": true })).ok().is_some_and(|v| !ids(&v).is_empty())
    });

    // Viewing Trash records TRASH in `active_keys` (initially empty).
    let listed = call(&engine, "mail.list", json!({ "mailbox": "trash" })).unwrap();
    assert!(ids(&listed).is_empty());
    let requests_before = trash_requests.load(Ordering::SeqCst);

    // Deliver a new message into Trash on the server, then invoke `refresh` (which calls `Mail::refresh`).
    metadata.lock().unwrap().insert(
        "tr1".into(),
        json!({
            "id": "tr1",
            "threadId": "t-tr1",
            "labelIds": ["TRASH"],
            "internalDate": (BASE_MS + 120_000).to_string(),
            "sizeEstimate": 100,
            "payload": { "mimeType": "text/plain", "headers": [
                header("From", "Trasher <tr@x.com>"),
                header("To", "me@gmail.com"),
                header("Subject", "Deleted elsewhere"),
                header("Message-ID", "<tr1@x>"),
            ]},
        }),
    );
    trash_ids.lock().unwrap().push("tr1".into());

    call(&engine, "refresh", json!({})).unwrap();
    wait_until("refresh fetches active non-default Trash mailbox", || {
        trash_requests.load(Ordering::SeqCst) > requests_before
            && call(&engine, "mail.list", json!({ "mailbox": "trash", "cached": true }))
                .ok()
                .is_some_and(|v| {
                    v["conversations"]
                        .as_array()
                        .is_some_and(|list| list.iter().any(|c| c["subject"] == json!("Deleted elsewhere")))
                })
    });

    drop(engine);
    cleanup(&config);
}

/// MS-507: Gmail `IMAP IDLE` `* N EXISTS` triggers immediate inbox refresh (skipping `PUSH_GATHER`),
/// subject-only OTP notifies without waiting for slow body download, body-only OTP extracts via
/// interactive preview fetch, `notifications.otp` controls bypass of `notifications.mail = "important"`,
/// periodic RFC 2177 `DONE` + re-`IDLE` reuses the connection, and foreground/network transitions
/// pause and reconnect IDLE cleanly.
#[test]
fn gmail_imap_idle_exists_triggers_immediate_otp_refresh_and_bypasses_important_filter() {
    use base64::Engine as _;
    use crate::answers::Category;
    use crate::fake_imap::{FakeImapConfig, FakeImapMessage, FakeImapServer};
    use crate::testkit::{mail_account, server_config, sign_in_all};

    let inbox_ids = Arc::new(Mutex::new(vec!["a0".to_string()]));
    let metadata = Arc::new(Mutex::new(HashMap::from([(
        "a0".to_string(),
        json!({
            "id": "a0",
            "threadId": "t-a0",
            "labelIds": ["INBOX"],
            "internalDate": BASE_MS.to_string(),
            "sizeEstimate": 100,
            "payload": { "mimeType": "text/plain", "headers": [
                header("From", "Ann <ann@x.com>"),
                header("To", "me@gmail.com"),
                header("Subject", "Initial thread"),
                header("Message-ID", "<a0@x>"),
            ]},
        }),
    )])));
    let bodies = Arc::new(Mutex::new(HashMap::<String, String>::from([(
        "a0".to_string(),
        "Initial body".to_string(),
    )])));
    let slow_body_id = Arc::new(Mutex::new(Option::<String>::None));
    let tokens = Arc::new(AtomicUsize::new(0));

    let server = {
        let (inbox_ids, metadata, bodies, slow_body_id, tokens) = (
            inbox_ids.clone(),
            metadata.clone(),
            bodies.clone(),
            slow_body_id.clone(),
            tokens.clone(),
        );
        FakeServer::start(move |request| {
            if request.path == "/token" {
                return token_reply(&tokens);
            }
            if request.path == "/batch/gmail/v1" {
                let snapshot = metadata.lock().unwrap().clone();
                return gmail_batch(request, &snapshot);
            }
            match request.path.strip_prefix("/gmail/v1/users/me/") {
                Some("profile") => Reply::json(json!({ "emailAddress": "me@gmail.com", "historyId": "100" })),
                Some("settings/sendAs") => Reply::json(json!({
                    "sendAs": [{ "sendAsEmail": "me@gmail.com", "displayName": "Me", "isDefault": true, "isPrimary": true, "verificationStatus": "accepted" }]
                })),
                Some("labels") => Reply::json(json!({ "labels": [
                    { "id": "INBOX", "name": "INBOX", "type": "system" },
                    { "id": "SENT", "name": "SENT", "type": "system" },
                ]})),
                Some("history") => Reply::json(json!({ "historyId": "100" })),
                Some("messages") => {
                    let ids: Vec<String> = match request.param("labelIds") {
                        Some("INBOX") => inbox_ids.lock().unwrap().clone(),
                        _ => Vec::new(),
                    };
                    let items: Vec<Value> = ids.iter().map(|id| json!({ "id": id })).collect();
                    Reply::json(json!({ "messages": items, "resultSizeEstimate": items.len() }))
                }
                Some(rest) if let Some(id) = rest.strip_prefix("messages/") => {
                    if request.param("format") == Some("full") {
                        if slow_body_id.lock().unwrap().as_deref() == Some(id) {
                            std::thread::sleep(Duration::from_secs(2));
                        }
                        let text = bodies
                            .lock()
                            .unwrap()
                            .get(id)
                            .cloned()
                            .unwrap_or_else(|| format!("Body of {id}"));
                        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(text);
                        Reply::json(json!({
                            "id": id,
                            "payload": { "mimeType": "text/plain", "body": { "data": encoded } }
                        }))
                    } else {
                        Reply::status(404, json!({}))
                    }
                }
                _ => Reply::status(404, json!({})),
            }
        })
    };

    let imap = FakeImapServer::start(FakeImapConfig {
        idle: true,
        idle_refresh: Duration::from_millis(250),
        messages: vec![FakeImapMessage {
            uid: 1,
            msg_id: 0xa0,
            thr_id: 0xa0,
            labels: vec!["\\Inbox".into()],
            flags: vec!["\\Seen".into()],
            internal_date: "14-Nov-2026 08:00:00 +0000".into(),
            size: 100,
            bodystructure: r#"("TEXT" "PLAIN" ("CHARSET" "UTF-8") NIL NIL "7BIT" 12 1 NIL NIL NIL)"#.into(),
            headers: vec![
                ("From".into(), "Ann <ann@x.com>".into()),
                ("To".into(), "me@gmail.com".into()),
                ("Subject".into(), "Initial thread".into()),
                ("Message-ID".into(), "<a0@x>".into()),
            ],
            raw: None,
        }],
        ..FakeImapConfig::default()
    });

    let mut config = server_config(&server);
    config.endpoints.gmail.imap = Some(imap.endpoint.clone());
    sign_in_all(&config, &[mail_account("me@gmail.com", "google")]);
    let engine = Engine::start(config.clone());
    let mut rx = engine.subscribe_new_mail();

    wait_until("initial inbox seeded", || {
        call(&engine, "mail.list", json!({ "cached": true })).ok().is_some_and(|v| ids(&v).len() == 1)
    });
    wait_until("IMAP IDLE entered", || imap.idle_entries.load(Ordering::SeqCst) >= 1);

    // 1. RFC 2177 periodic DONE + re-IDLE happens on the existing IDLE session without leaking connections.
    let conns_after_idle = imap.connections.load(Ordering::SeqCst);
    wait_until("RFC 2177 DONE + re-IDLE cycle", || {
        imap.idle_dones.load(Ordering::SeqCst) >= 1 && imap.idle_entries.load(Ordering::SeqCst) >= 2
    });
    // Server keepalive (`* OK Still here`) must not disconnect or emit spurious notifications.
    imap.push_raw("* OK Still here\r\n");
    assert_eq!(
        imap.connections.load(Ordering::SeqCst),
        conns_after_idle,
        "periodic DONE + re-IDLE should reuse the same TCP session"
    );

    // 2. Subject-only OTP: EXISTS triggers immediate refresh (skipping PUSH_GATHER = 500ms) and
    //    broadcasts without waiting for the 2-second slow body fetch.
    *slow_body_id.lock().unwrap() = Some("b1".into());
    metadata.lock().unwrap().insert(
        "b1".into(),
        json!({
            "id": "b1",
            "threadId": "t-b1",
            "labelIds": ["INBOX", "UNREAD", "CATEGORY_UPDATES"],
            "internalDate": (BASE_MS + 60_000).to_string(),
            "sizeEstimate": 256,
            "payload": { "mimeType": "text/plain", "headers": [
                header("From", "GitHub <noreply@github.com>"),
                header("To", "me@gmail.com"),
                header("Subject", "Your verification code is 482910"),
                header("Message-ID", "<b1@github.com>"),
            ]},
        }),
    );
    inbox_ids.lock().unwrap().insert(0, "b1".into());

    let started = std::time::Instant::now();
    imap.push_exists(2);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let subj_mail = rt
        .block_on(async { tokio::time::timeout(Duration::from_secs(3), rx.recv()).await })
        .expect("subject OTP arrived promptly via IMAP IDLE")
        .unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(1200),
        "subject OTP should not wait for 2s body download or 500ms PUSH_GATHER (took {elapsed:?})"
    );
    assert_eq!(subj_mail.message_id, "b1");
    assert_eq!(subj_mail.otp_code.as_deref(), Some("482910"));
    assert_eq!(subj_mail.category, Some(Category::Notification));

    // Default `notifications.mail = "important"` + `notifications.otp = true` bypasses Category::Notification.
    let item = engine
        .format_mail_notification(&subj_mail)
        .expect("OTP bypasses important mode filter");
    assert_eq!(item.title, "验证码 482910 · GitHub");
    assert_eq!(item.otp_code.as_deref(), Some("482910"));

    // Turning `notifications.otp = false` disables OTP passthrough.
    call(&engine, "config.set", json!({ "key": "notifications.otp", "value": "false" })).unwrap();
    assert!(engine.format_mail_notification(&subj_mail).is_none());
    call(&engine, "config.set", json!({ "key": "notifications.otp", "value": "true" })).unwrap();

    // 3. Body-only OTP: EXISTS triggers refresh + Priority::Interactive preview fetch + OTP extraction.
    metadata.lock().unwrap().insert(
        "b2".into(),
        json!({
            "id": "b2",
            "threadId": "t-b2",
            "labelIds": ["INBOX", "UNREAD", "CATEGORY_UPDATES"],
            "internalDate": (BASE_MS + 120_000).to_string(),
            "sizeEstimate": 256,
            "payload": { "mimeType": "text/plain", "headers": [
                header("From", "OpenAI <noreply@openai.com>"),
                header("To", "me@gmail.com"),
                header("Subject", "Sign in to your account"),
                header("Message-ID", "<b2@openai.com>"),
            ]},
        }),
    );
    bodies.lock().unwrap().insert(
        "b2".into(),
        "Hello,\n\nPlease use this verification code: 739-201\n\nExpires in 10 minutes.".into(),
    );
    inbox_ids.lock().unwrap().insert(0, "b2".into());

    imap.push_exists(3);
    let body_mail = rt
        .block_on(async { tokio::time::timeout(Duration::from_secs(5), rx.recv()).await })
        .expect("body OTP arrived via IMAP IDLE")
        .unwrap();
    assert_eq!(body_mail.message_id, "b2");
    assert_eq!(body_mail.otp_code.as_deref(), Some("739201"));
    let body_item = engine
        .format_mail_notification(&body_mail)
        .expect("body OTP bypasses important mode filter");
    assert_eq!(body_item.title, "验证码 739201 · OpenAI");
    assert_eq!(body_item.otp_code.as_deref(), Some("739201"));

    // 4. Foreground pause/resume and network-change reconnect.
    engine.set_foreground(false);
    std::thread::sleep(Duration::from_millis(80));
    let entries_while_bg = imap.idle_entries.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(350));
    assert_eq!(
        imap.idle_entries.load(Ordering::SeqCst),
        entries_while_bg,
        "IMAP IDLE must stay paused while backgrounded"
    );

    engine.set_foreground(true);
    wait_until("IMAP IDLE reconnects on foreground resume", || {
        imap.idle_entries.load(Ordering::SeqCst) > entries_while_bg
    });

    let conns_before_net = imap.connections.load(Ordering::SeqCst);
    let entries_before_net = imap.idle_entries.load(Ordering::SeqCst);
    engine.notify_network_change();
    wait_until("IMAP IDLE reconnects on network change", || {
        imap.connections.load(Ordering::SeqCst) > conns_before_net
            && imap.idle_entries.load(Ordering::SeqCst) > entries_before_net
    });

    drop(engine);
    cleanup(&config);
}

/// MS-507: When IMAP is disabled on a Gmail/Workspace account (auth rejected) or server lacks
/// `IDLE` capability, the IDLE watcher backs off silently without affecting normal REST sync or
/// reporting account errors.
#[test]
fn gmail_imap_idle_silently_backs_off_when_imap_disabled() {
    use crate::fake_imap::{FakeImapConfig, FakeImapServer};
    use crate::testkit::{mail_account, server_config, sign_in_all};

    let counters = Arc::new(GmailCounters {
        tokens: AtomicUsize::new(0),
        labels: AtomicUsize::new(0),
        listings: AtomicUsize::new(0),
    });
    let server = gmail_server(counters);
    let disabled_imap = FakeImapServer::start(FakeImapConfig {
        idle: true,
        reject_auth: true,
        ..FakeImapConfig::default()
    });

    let mut config = server_config(&server);
    config.endpoints.gmail.imap = Some(disabled_imap.endpoint.clone());
    sign_in_all(&config, &[mail_account("me@gmail.com", "google")]);
    let engine = Engine::start(config.clone());

    wait_until("REST inbox loads despite disabled IMAP", || {
        call(&engine, "mail.list", json!({ "cached": true })).ok().is_some_and(|v| !ids(&v).is_empty())
    });
    std::thread::sleep(Duration::from_millis(250));
    let status = call(&engine, "status", json!({})).unwrap();
    assert_eq!(status["accounts"][0]["problem"], Value::Null, "disabled IMAP IDLE must not report account problem");
    assert_eq!(disabled_imap.idle_entries.load(Ordering::SeqCst), 0);
    // At most initial auth + 1 token refresh retry for IDLE (+ 1 pair if listing tried IMAP), no spin loop.
    assert!(
        disabled_imap.connections.load(Ordering::SeqCst) <= 4,
        "disabled IMAP must back off instead of spinning, got {} connections",
        disabled_imap.connections.load(Ordering::SeqCst)
    );

    drop(engine);
    cleanup(&config);
}

#[test]
fn outlook_html_errors_are_summarized_and_transient_hiccups_do_not_falsely_disconnect() {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Ok,
        Html502,
        Html503CountsOnly,
        Html502Once,
        Auth401,
    }
    let mode = Arc::new(Mutex::new(Mode::Html502));
    let mode_for_server = mode.clone();
    let html_502_once_remaining = Arc::new(AtomicUsize::new(0));
    let once_for_server = html_502_once_remaining.clone();
    let tokens = AtomicUsize::new(0);
    let server = FakeServer::start(move |request| {
        if request.path == "/token" {
            if *mode_for_server.lock().unwrap() == Mode::Auth401 {
                return Reply::status(
                    400,
                    json!({ "error": "invalid_grant", "error_description": "Token has been expired or revoked." }),
                );
            }
            return token_reply(&tokens);
        }
        let current = *mode_for_server.lock().unwrap();
        let html_502 = "<!DOCTYPE html><html><head><title>502 Bad Gateway</title></head><body><h1>502 Bad Gateway</h1></body></html>";
        let html_503 = "<!DOCTYPE html><html><head><title>Service Unavailable</title></head><body><h2>Service Unavailable</h2></body></html>";
        match current {
            Mode::Html502 => {
                return Reply::bytes(502, html_502.as_bytes().to_vec()).header("Content-Type", "text/html; charset=utf-8");
            }
            Mode::Html503CountsOnly if request.path.contains("/mailFolders") && !request.path.contains("/messages") => {
                return Reply::bytes(503, html_503.as_bytes().to_vec()).header("Content-Type", "text/html");
            }
            Mode::Html502Once if request.path.contains("/messages") => {
                if once_for_server.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
                    return Reply::bytes(502, html_502.as_bytes().to_vec()).header("Content-Type", "text/html");
                }
            }
            Mode::Auth401 => {
                return Reply::status(401, json!({ "error": { "message": "InvalidAuthenticationToken" } }));
            }
            _ => {}
        }
        graph_reply(request)
    });

    let (engine, config) = engine_for(&server, &[("codex@outlook.com", "microsoft")]);

    // 1. Startup HTML 502 is summarized cleanly (zero raw HTML markup) and never sets needsReauth.
    wait_until("clean HTML 502 problem on startup", || {
        let status = call(&engine, "status", json!({})).unwrap();
        let line = &status["accounts"][0];
        line["problem"] == json!("502 Bad Gateway") && line["needsReauth"] == json!(false)
    });

    // 2. Once Outlook recovers, foreground recovery retry heals the account automatically without
    //    requiring a manual `refresh`.
    *mode.lock().unwrap() = Mode::Ok;
    wait_until("automatic recovery after transient HTML 502", || {
        account_status(&engine, "codex@outlook.com") == (true, Value::Null)
            && held(&engine, 25).contains(&"codex@outlook.com|g1@outlook".to_string())
    });

    // 3. Background folder-count refresh hitting an HTML 503 never flips a connected account to
    //    "can't connect".
    *mode.lock().unwrap() = Mode::Html503CountsOnly;
    {
        let _guard = engine.runtime.enter();
        engine.core.mail.refresh_counts(true);
    }
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(account_status(&engine, "codex@outlook.com"), (true, Value::Null));

    // 4. A single transient HTML 502 during an automatic background refresh (covering all 4
    //    attempts of the first pass, then recovering before the quick grace retry) does NOT show
    //    a false "can't connect" banner.
    html_502_once_remaining.store(4, Ordering::SeqCst);
    *mode.lock().unwrap() = Mode::Html502Once;
    {
        let _guard = engine.runtime.enter();
        engine.core.mail.clone().refresh_background();
    }
    wait_until("grace retry succeeds after transient blip", || html_502_once_remaining.load(Ordering::SeqCst) == 0);
    std::thread::sleep(Duration::from_millis(350));
    assert_eq!(account_status(&engine, "codex@outlook.com"), (true, Value::Null));

    // 5. A sustained HTML 502 across the grace retry DOES surface the clean summary (never HTML),
    //    and auto-recovers once the server returns to normal.
    *mode.lock().unwrap() = Mode::Html502;
    {
        let _guard = engine.runtime.enter();
        engine.core.mail.clone().refresh_background();
    }
    wait_until("sustained HTML 502 surfaces clean problem", || {
        let status = call(&engine, "status", json!({})).unwrap();
        let line = &status["accounts"][0];
        line["problem"] == json!("502 Bad Gateway") && line["needsReauth"] == json!(false)
    });
    *mode.lock().unwrap() = Mode::Ok;
    wait_until("auto-recovers from sustained HTML 502", || {
        account_status(&engine, "codex@outlook.com") == (true, Value::Null)
    });

    // 6. Genuine auth failure on a background refresh still flags needsReauth immediately.
    *mode.lock().unwrap() = Mode::Auth401;
    {
        let _guard = engine.runtime.enter();
        engine.core.mail.clone().refresh_background();
    }
    wait_until("genuine auth expiry flags needsReauth immediately", || {
        let status = call(&engine, "status", json!({})).unwrap();
        let line = &status["accounts"][0];
        line["needsReauth"] == json!(true)
    });

    drop(engine);
    cleanup(&config);
}

/// A transient background hiccup hidden by the grace retry (MS-522) must not show as a sync
/// error, while a surfaced failure does and a later successful sync clears it (MS-559).
#[test]
fn transient_background_failure_does_not_set_sync_error_until_surfaced() {
    let tokens = AtomicUsize::new(0);
    let fail_remaining = Arc::new(AtomicUsize::new(0));
    let failed = Arc::new(AtomicUsize::new(0));
    let inbox_requests = Arc::new(AtomicUsize::new(0));
    let server = {
        let (fail_remaining, failed, inbox_requests) =
            (fail_remaining.clone(), failed.clone(), inbox_requests.clone());
        FakeServer::start(move |request| {
            if request.path == "/token" {
                return token_reply(&tokens);
            }
            if request.path == "/v1.0/me/mailFolders/F-inbox/messages" {
                inbox_requests.fetch_add(1, Ordering::SeqCst);
                if fail_remaining
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                    .is_ok()
                {
                    failed.fetch_add(1, Ordering::SeqCst);
                    return Reply::status(503, json!({ "error": { "message": "Service unavailable" } }));
                }
            }
            graph_reply(request)
        })
    };
    let (engine, config) = engine_for(&server, &[("me@outlook.com", "microsoft")]);
    wait_until("initial inbox", || {
        !held(&engine, 25).is_empty()
            && call(&engine, "status", json!({})).unwrap()["sync"]["loading"] == json!(false)
    });
    std::thread::sleep(Duration::from_millis(200));

    // One transient background hiccup (all four attempts of the pass fail): the grace retry hides
    // the account problem and the sync error must stay hidden too.
    let before = inbox_requests.load(Ordering::SeqCst);
    fail_remaining.store(4, Ordering::SeqCst);
    {
        let _guard = engine.runtime.enter();
        engine.core.mail.clone().refresh_background();
    }
    wait_until("transient failure answered", || failed.load(Ordering::SeqCst) >= 4);
    wait_until("background pass ends", || call(&engine, "status", json!({})).unwrap()["sync"]["loading"] == json!(false));
    let status = call(&engine, "status", json!({})).unwrap();
    assert_eq!(status["sync"]["lastError"], Value::Null);
    assert_eq!(status["accounts"][0]["problem"], Value::Null);
    // The grace retry makes one successful request after the failing pass; wait for it to be
    // handled before the next phase so it cannot consume the next failure.
    wait_until("grace retry answered", || inbox_requests.load(Ordering::SeqCst) >= before + 5);
    std::thread::sleep(Duration::from_millis(100));

    // An explicit refresh surfaces the failure; a later successful background pass clears it.
    fail_remaining.store(4, Ordering::SeqCst);
    call(&engine, "refresh", json!({})).unwrap();
    wait_until("surfaced sync error", || {
        call(&engine, "status", json!({})).unwrap()["sync"]["lastError"]
            .as_str()
            .is_some_and(|text| text.contains("Service unavailable"))
    });
    wait_until("explicit refresh ends", || call(&engine, "status", json!({})).unwrap()["sync"]["loading"] == json!(false));
    {
        let _guard = engine.runtime.enter();
        engine.core.mail.clone().refresh_background();
    }
    wait_until("successful sync clears error", || {
        let status = call(&engine, "status", json!({})).unwrap();
        status["sync"]["lastError"] == Value::Null && status["accounts"][0]["problem"] == Value::Null
    });
    drop(engine);
    cleanup(&config);
}

/// An older overlapping first-page request that fails after a newer pass already succeeded must
/// not set a sync error or an account problem (MS-559).
#[test]
fn an_older_passes_failure_after_a_newer_sync_success_is_ignored() {
    let tokens = AtomicUsize::new(0);
    let phase = Arc::new(AtomicBool::new(false));
    let inbox_calls = Arc::new(AtomicUsize::new(0));
    let server = {
        let (phase, inbox_calls) = (phase.clone(), inbox_calls.clone());
        FakeServer::start(move |request| {
            if request.path == "/token" {
                return token_reply(&tokens);
            }
            if phase.load(Ordering::SeqCst) && request.path == "/v1.0/me/mailFolders/F-inbox/messages" {
                let call_number = inbox_calls.fetch_add(1, Ordering::SeqCst) + 1;
                if call_number == 1 {
                    return Reply::status(403, json!({ "error": { "message": "Forbidden" } }))
                        .after(Duration::from_millis(1200));
                }
            }
            graph_reply(request)
        })
    };
    let (engine, config) = engine_for(&server, &[("me@outlook.com", "microsoft")]);
    wait_until("initial inbox", || {
        !held(&engine, 25).is_empty()
            && call(&engine, "status", json!({})).unwrap()["sync"]["loading"] == json!(false)
    });
    std::thread::sleep(Duration::from_millis(200));
    phase.store(true, Ordering::SeqCst);
    {
        let _guard = engine.runtime.enter();
        engine.core.mail.clone().refresh_background();
    }
    wait_until("older inbox request in flight", || inbox_calls.load(Ordering::SeqCst) == 1);
    {
        let _guard = engine.runtime.enter();
        engine.core.mail.clone().refresh_background();
    }
    wait_until("newer pass answered", || inbox_calls.load(Ordering::SeqCst) == 2);
    std::thread::sleep(Duration::from_millis(300));
    let status = call(&engine, "status", json!({})).unwrap();
    assert_eq!(status["sync"]["lastError"], Value::Null, "the newer pass succeeded cleanly");
    wait_until("older pass finished", || {
        call(&engine, "status", json!({})).unwrap()["sync"]["loading"] == json!(false)
    });
    let status = call(&engine, "status", json!({})).unwrap();
    assert_eq!(status["sync"]["lastError"], Value::Null);
    assert_eq!(status["accounts"][0]["problem"], Value::Null);
    drop(engine);
    cleanup(&config);
}

/// A request-specific 4xx failure (a stale page token) is reported by the listing that asked,
/// not as a sync error on the sidebar (MS-559).
#[test]
fn a_request_specific_failure_is_not_a_sync_error() {
    let counters = Arc::new(GmailCounters {
        tokens: AtomicUsize::new(0),
        labels: AtomicUsize::new(0),
        listings: AtomicUsize::new(0),
    });
    let metadata = gmail_metadata();
    let server = {
        let counters = counters.clone();
        FakeServer::start(move |request| {
            if request.path == "/token" {
                return token_reply(&counters.tokens);
            }
            if request.path == "/gmail/v1/users/me/messages"
                && request.param("labelIds") == Some("INBOX")
                && request.param("pageToken") == Some("p2")
            {
                return Reply::status(400, json!({ "error": { "message": "Invalid page token" } }));
            }
            gmail_reply(request, &counters, &metadata)
        })
    };
    let (engine, config) = engine_for(&server, &[("me@gmail.com", "google")]);
    wait_until("initial inbox", || {
        !held(&engine, 25).is_empty()
            && call(&engine, "status", json!({})).unwrap()["sync"]["loading"] == json!(false)
    });
    let listing = call(&engine, "mail.list", json!({ "limit": 100 })).unwrap();
    assert!(
        listing["failures"].as_array().unwrap().iter().any(|failure| failure.as_str().is_some_and(|text| text.contains("Invalid page token"))),
        "{listing}"
    );
    let status = call(&engine, "status", json!({})).unwrap();
    assert_eq!(status["sync"]["lastError"], Value::Null);
    assert_eq!(status["accounts"][0]["problem"], Value::Null);
    drop(engine);
    cleanup(&config);
}

/// Counts asked for while an account's are being read run once after them, never alongside
/// (MS-549).
#[test]
fn overlapping_count_refreshes_coalesce_into_one_more() {
    let counters = Arc::new(GmailCounters { tokens: AtomicUsize::new(0), labels: AtomicUsize::new(0), listings: AtomicUsize::new(0) });
    let (reads, running, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let server = {
        let (counters, reads, running, most) = (counters.clone(), reads.clone(), running.clone(), most.clone());
        let metadata = gmail_metadata();
        FakeServer::start(move |request| {
            if request.path == "/token" {
                return token_reply(&counters.tokens);
            }
            if request.path == "/batch/gmail/v1" && request.text().contains("/labels/") {
                reads.fetch_add(1, Ordering::SeqCst);
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(300));
                running.fetch_sub(1, Ordering::SeqCst);
            }
            gmail_reply(request, &counters, &metadata)
        })
    };
    let (engine, config) = engine_for(&server, &[("me@gmail.com", "google")]);
    wait_until("the first counts", || reads.load(Ordering::SeqCst) > 0 && running.load(Ordering::SeqCst) == 0);
    std::thread::sleep(Duration::from_millis(500));
    let before = reads.load(Ordering::SeqCst);
    {
        let _guard = engine.runtime.enter();
        for _ in 0..3 {
            engine.core.mail.refresh_counts(true);
        }
    }
    wait_until("the follow-up count", || reads.load(Ordering::SeqCst) == before + 2 && running.load(Ordering::SeqCst) == 0);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(reads.load(Ordering::SeqCst), before + 2, "three overlapping refreshes read twice");
    assert_eq!(most.load(Ordering::SeqCst), 1, "one account's counts never run alongside each other");
    drop(engine);
    cleanup(&config);
}
