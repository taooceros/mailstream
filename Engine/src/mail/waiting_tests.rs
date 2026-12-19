//! "Waiting on you" past the loaded listings (MS-548), end to end against fake Gmail and Graph
//! servers: tags waiting on mail the inbox's first page doesn't reach (as tags synced from
//! another device are) list with `mail.list --waiting` once looked up at the provider, only while
//! that mail is still in the inbox and the newest of its thread; what was found is kept in
//! mail.db and not asked for again, follows archive and undo, and never joins the inbox's pages.
use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::Engine;
use crate::mail_tests::{BASE_MS, gmail_batch, graph_message, header, ids};
use crate::testkit::{FakeServer, Reply, call, cleanup, engine_for, token_reply, wait_until};

/// What the server was asked: Gmail's Message-ID searches, Graph's Message-ID and conversation
/// filters, and any inbox page past the first.
type Asked = Arc<Mutex<Vec<String>>>;

const DAY_MS: i64 = 86_400_000;

fn gmail_message(id: &str, thread: &str, labels: &[&str], from: &str, subject: &str, days: i64) -> Value {
    json!({
        "id": id, "threadId": thread, "labelIds": labels, "internalDate": (BASE_MS - days * DAY_MS).to_string(),
        "sizeEstimate": 100, "payload": { "mimeType": "text/plain", "headers": [
            header("From", from), header("To", "Me <me@gmail.com>"), header("Subject", subject),
            header("Message-ID", &format!("<{id}@x>")),
        ]},
    })
}

/// The inbox's first page holds Bob's note; its second page, never fetched, Ann's question (`w1`)
/// and Carl's request (`w2`), which the user has answered since (`s2`). Dan's ask (`w3`) was
/// archived.
fn gmail_server(asked: Asked) -> FakeServer {
    let messages = [
        gmail_message("i1", "t-i1", &["INBOX"], "Bob <bob@x.com>", "Note", 0),
        gmail_message("w1", "t-w1", &["INBOX"], "Ann <ann@x.com>", "Can you review?", 30),
        gmail_message("w2", "t-w2", &["INBOX"], "Carl <carl@x.com>", "Need a form", 40),
        gmail_message("s2", "t-w2", &["SENT"], "Me <me@gmail.com>", "Re: Need a form", 39),
        gmail_message("w3", "t-w3", &[], "Dan <dan@x.com>", "Sign this", 50),
    ];
    let mut metadata: HashMap<String, Value> =
        messages.iter().map(|message| (message["id"].as_str().unwrap().to_string(), message.clone())).collect();
    let minimal = |message: &Value| json!({ "id": message["id"], "labelIds": message["labelIds"], "internalDate": message["internalDate"] });
    metadata.insert("t-w1".into(), json!({ "messages": [minimal(&messages[1])] }));
    metadata.insert("t-w2".into(), json!({ "messages": [minimal(&messages[2]), minimal(&messages[3])] }));
    let tokens = AtomicUsize::new(0);
    FakeServer::start(move |request| {
        let path = request.path.as_str();
        if path == "/token" {
            return token_reply(&tokens);
        }
        if path == "/batch/gmail/v1" {
            return gmail_batch(request, &metadata);
        }
        if request.method == "POST" {
            return Reply::json(json!({}));
        }
        let Some(resource) = path.strip_prefix("/gmail/v1/users/me/") else {
            return Reply::status(404, json!({ "error": { "message": "No such path" } }));
        };
        match resource {
            "profile" => Reply::json(json!({ "emailAddress": "me@gmail.com", "historyId": "100" })),
            "settings/sendAs" => {
                Reply::json(json!({ "sendAs": [{ "sendAsEmail": "me@gmail.com", "displayName": "Me", "isPrimary": true }] }))
            }
            "labels" => Reply::json(json!({ "labels": [
                { "id": "INBOX", "name": "INBOX", "type": "system" }, { "id": "SENT", "name": "SENT", "type": "system" },
                { "id": "DRAFT", "name": "DRAFT", "type": "system" }, { "id": "TRASH", "name": "TRASH", "type": "system" },
                { "id": "SPAM", "name": "SPAM", "type": "system" },
            ]})),
            "history" => Reply::json(json!({ "historyId": "101" })),
            "messages" => {
                let (ids, next): (Vec<&str>, Option<&str>) =
                    match (request.param("labelIds"), request.param("q"), request.param("pageToken")) {
                        (Some("INBOX"), Some(query), _) => {
                            asked.lock().unwrap().push(query.to_string());
                            let found = ["w1", "w2"].into_iter().filter(|id| query.contains(&format!("rfc822msgid:{id}@x")));
                            (found.collect(), None)
                        }
                        (Some("INBOX"), None, None) => (vec!["i1"], Some("inbox-2")),
                        (Some("INBOX"), None, Some(token)) => {
                            asked.lock().unwrap().push(format!("page {token}"));
                            (vec!["w1", "w2"], None)
                        }
                        (None, Some(_), _) => (vec!["w1", "w2", "w3"], None),
                        _ => (vec![], None),
                    };
                let items: Vec<Value> = ids.iter().map(|id| json!({ "id": id })).collect();
                Reply::json(json!({ "messages": items, "nextPageToken": next, "resultSizeEstimate": ids.len() }))
            }
            _ => Reply::status(404, json!({ "error": { "message": "Not Found" } })),
        }
    })
}

fn waiting(engine: &Engine, cached: bool) -> Value {
    call(engine, "mail.list", json!({ "waiting": true, "cached": cached, "limit": 50 })).unwrap()
}

#[test]
fn gmail_lists_waiting_mail_past_the_loaded_inbox() {
    let asked: Asked = Arc::default();
    let server = gmail_server(asked.clone());
    let (engine, config) = engine_for(&server, &[("me@gmail.com", "google")]);
    // No omp: tagging fails and leaves the tags below as they are.
    call(&engine, "config.set", json!({ "key": "aiTagging.ompPath", "value": "/nonexistent/omp" })).unwrap();
    wait_until("the inbox's first page", || {
        call(&engine, "mail.list", json!({ "cached": true })).is_ok_and(|listing| ids(&listing) == ["me@gmail.com|i1@x"])
    });
    // Tags as another device would sync them: the conversations are known here only from a search.
    call(&engine, "mail.search", json!({ "query": "older" })).unwrap();
    let older: Vec<String> = ["w1", "w2", "w3"].iter().map(|id| format!("me@gmail.com|{id}@x")).collect();
    let tagged = call(&engine, "mail.tag", json!({ "ids": older, "category": "people", "waiting": true })).unwrap();
    assert_eq!(tagged["failed"], json!([]), "{tagged}");

    // One search for every waiting tag the inbox hasn't loaded: Ann's question is still waiting
    // in the inbox; Carl's was answered and Dan's archived.
    let listing = waiting(&engine, false);
    assert_eq!(ids(&listing), ["me@gmail.com|w1@x"]);
    assert_eq!(listing["conversations"][0]["waiting"], true);
    assert_eq!(listing["conversations"][0]["subject"], "Can you review?");
    let searches = asked.lock().unwrap().clone();
    assert_eq!(searches.len(), 1, "{searches:?}");
    for id in ["w1", "w2", "w3"] {
        assert!(searches[0].contains(&format!("rfc822msgid:{id}@x")), "{searches:?}");
    }
    // Held, not asked for again; the inbox's own pages stay as the provider has them.
    assert_eq!(ids(&waiting(&engine, true)), ["me@gmail.com|w1@x"]);
    assert_eq!(ids(&call(&engine, "mail.list", json!({ "cached": true })).unwrap()), ["me@gmail.com|i1@x"]);

    // Archive lets it go at once; undo holds it again, without asking.
    let archived = call(&engine, "mail.archive", json!({ "ids": ["me@gmail.com|w1@x"] })).unwrap();
    assert_eq!(archived["failed"], json!([]), "{archived}");
    assert_eq!(ids(&waiting(&engine, true)), Vec::<String>::new());
    call(&engine, "mail.undo", json!({ "step": archived["undo"] })).unwrap();
    assert_eq!(ids(&waiting(&engine, true)), ["me@gmail.com|w1@x"]);
    assert_eq!(ids(&call(&engine, "mail.list", json!({ "cached": true })).unwrap()), ["me@gmail.com|i1@x"]);
    std::thread::sleep(Duration::from_millis(1500));
    drop(engine);

    // Next launch: mail.db holds it, so it lists before and without any request.
    let engine = Engine::start(config.clone());
    wait_until("restored mailboxes", || call(&engine, "mailboxes", json!({})).unwrap()["me@gmail.com"].is_array());
    wait_until("the held waiting mail", || ids(&waiting(&engine, true)) == ["me@gmail.com|w1@x"]);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(asked.lock().unwrap().len(), 1, "{:?}", asked.lock().unwrap());
    drop(engine);
    cleanup(&config);
}

/// The inbox's first page holds Bob's plan, with more after it; Ann's question (`gw`) waits
/// further down, and Carl's (`gx`) got a newer answer in its conversation.
fn graph_server(asked: Asked) -> FakeServer {
    let tokens = AtomicUsize::new(0);
    FakeServer::start(move |request| {
        let path = request.path.as_str();
        if path == "/token" {
            return token_reply(&tokens);
        }
        let ann = ("Ann", "ann@x.com");
        let carl = ("Carl", "carl@x.com");
        if path == "/v1.0/$batch" {
            let batch: Value = serde_json::from_slice(&request.body).unwrap();
            let responses: Vec<Value> = batch["requests"]
                .as_array()
                .unwrap()
                .iter()
                .map(|sub| {
                    let url = sub["url"].as_str().unwrap();
                    let query = url.strip_prefix("/me/messages?").unwrap_or_else(|| panic!("only lookups: {url}"));
                    let filter = query.split('&').find_map(|pair| pair.strip_prefix("$filter=")).unwrap();
                    let filter = percent_encoding::percent_decode_str(filter).decode_utf8().unwrap().to_string();
                    asked.lock().unwrap().push(filter.clone());
                    let dated = |id: &str, minutes: i64, folder: &str| {
                        let date = crate::model::iso8601(crate::model::date_from_unix((BASE_MS / 1000 + minutes * 60) as f64));
                        json!({ "id": id, "receivedDateTime": date, "isDraft": false, "parentFolderId": folder })
                    };
                    let value = match filter.as_str() {
                        "conversationId eq 'cw'" => json!([dated("gw", -3000, "F-inbox")]),
                        "conversationId eq 'cx'" => json!([dated("gx", -4000, "F-inbox"), dated("gy", -3900, "F-sent")]),
                        other => panic!("{other}"),
                    };
                    json!({ "id": sub["id"], "status": 200, "body": { "value": value } })
                })
                .collect();
            return Reply::json(json!({ "responses": responses }));
        }
        let Some(resource) = path.strip_prefix("/v1.0/") else {
            return Reply::status(404, json!({ "error": { "message": "No such path" } }));
        };
        let folder = |id: &str, name: &str| json!({ "id": id, "displayName": name, "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 3 });
        let well_known = [
            ("inbox", "F-inbox"), ("sentitems", "F-sent"), ("drafts", "F-drafts"), ("deleteditems", "F-trash"),
            ("junkemail", "F-junk"), ("archive", "F-archive"),
        ];
        match resource {
            "me" => Reply::json(json!({ "displayName": "Me", "mail": "me@outlook.com" })),
            "me/mailFolders" => Reply::json(json!({ "value": [
                folder("F-inbox", "Inbox"), folder("F-sent", "Sent Items"), folder("F-drafts", "Drafts"),
                folder("F-trash", "Deleted Items"), folder("F-junk", "Junk Email"), folder("F-archive", "Archive"),
            ]})),
            "me/messages" => {
                let mut found = [graph_message("gw", "cw", ann, "Can you review?", -3000), graph_message("gx", "cx", carl, "Form", -4000)];
                for message in &mut found {
                    message["parentFolderId"] = json!("F-inbox");
                }
                Reply::json(json!({ "value": found }))
            }
            "me/mailFolders/F-inbox/messages" => match request.param("$filter") {
                Some(filter) => {
                    asked.lock().unwrap().push(filter.to_string());
                    let found: Vec<Value> = [("gw", "cw", ann), ("gx", "cx", carl)]
                        .into_iter()
                        .filter(|(id, _, _)| filter.contains(&format!("internetMessageId eq '<{id}@outlook>'")))
                        .map(|(id, conversation, from)| graph_message(id, conversation, from, "Asked", -3000))
                        .collect();
                    Reply::json(json!({ "value": found }))
                }
                None => Reply::json(json!({
                    "value": [graph_message("g1", "c1", ("Bob", "bob@x.com"), "Plan", 0)],
                    "@odata.nextLink": "http://127.0.0.1:9/v1.0/me/mailFolders/F-inbox/messages?page=2",
                })),
            },
            other => {
                if let Some(name) = other.strip_prefix("me/mailFolders/")
                    && let Some((_, id)) = well_known.iter().find(|(known, _)| *known == name)
                {
                    return Reply::json(json!({ "id": id }));
                }
                if other.starts_with("me/mailFolders/") && other.ends_with("/messages") {
                    return Reply::json(json!({ "value": [] }));
                }
                Reply::status(404, json!({ "error": { "message": "Not found" } }))
            }
        }
    })
}

#[test]
fn outlook_lists_waiting_mail_past_the_loaded_inbox() {
    let asked: Asked = Arc::default();
    let server = graph_server(asked.clone());
    let (engine, config) = engine_for(&server, &[("me@outlook.com", "microsoft")]);
    call(&engine, "config.set", json!({ "key": "aiTagging.ompPath", "value": "/nonexistent/omp" })).unwrap();
    wait_until("the inbox's first page", || {
        call(&engine, "mail.list", json!({ "cached": true })).is_ok_and(|listing| ids(&listing) == ["me@outlook.com|g1@outlook"])
    });
    call(&engine, "mail.search", json!({ "query": "asked" })).unwrap();
    let older = ["me@outlook.com|gw@outlook", "me@outlook.com|gx@outlook"];
    let tagged = call(&engine, "mail.tag", json!({ "ids": older, "category": "people", "waiting": true })).unwrap();
    assert_eq!(tagged["failed"], json!([]), "{tagged}");

    // One Message-ID filter of the inbox, then one lookup per conversation found: Carl's has a
    // newer message, so only Ann's lists.
    let listing = waiting(&engine, false);
    assert_eq!(ids(&listing), ["me@outlook.com|gw@outlook"]);
    let mut filters = asked.lock().unwrap().clone();
    filters.sort();
    assert_eq!(
        filters,
        [
            "conversationId eq 'cw'",
            "conversationId eq 'cx'",
            "internetMessageId eq '<gw@outlook>' or internetMessageId eq '<gx@outlook>'",
        ]
    );
    assert_eq!(ids(&waiting(&engine, true)), ["me@outlook.com|gw@outlook"]);
    assert_eq!(asked.lock().unwrap().len(), 3);
    drop(engine);
    cleanup(&config);
}
