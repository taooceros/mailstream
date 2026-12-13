//! AI tags synced with Gmail labels and Outlook categories end to end (MS-172), topic labels
//! as `Mailstream/<topic>` and on by default (MS-341): an engine in a throwaway folder against a
//! fake Gmail that keeps its labels, its messages' labels and their history, and a fake Outlook
//! that keeps its messages' categories, tagging with the fake omp of `tagging_tests`. Also the
//! providers' own sorting as the tagger's hint and the lists' provisional tag (MS-336), which
//! never reaches the server.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::mail_tests::{BASE_MS, gmail_batch, graph_message, header};
use crate::tagging_tests::{counts, fake_omp};
use crate::testkit::{FakeServer, Reply, call, cleanup, engine_for, token_reply, wait_until};

/// The fake mailbox: user labels by id, each message's label ids, and the history since 100.
pub(crate) struct Gmail {
    pub(crate) labels: BTreeMap<String, String>,
    pub(crate) messages: BTreeMap<String, BTreeSet<String>>,
    pub(crate) history: Vec<(u64, Value)>,
    pub(crate) made: usize,
}

impl Gmail {
    fn history_id(&self) -> u64 {
        100 + self.history.len() as u64
    }

    /// A label change, as Gmail records it in the history.
    pub(crate) fn relabel(&mut self, id: &str, add: &[&str], remove: &[&str]) {
        let labels = self.messages.get_mut(id).unwrap();
        labels.extend(add.iter().map(|label| label.to_string()));
        for label in remove {
            labels.remove(*label);
        }
        let message = json!({ "id": id });
        let next = self.history_id() + 1;
        self.history.push((next, json!({
            "labelsAdded": [{ "message": message, "labelIds": add }],
            "labelsRemoved": [{ "message": message, "labelIds": remove }],
        })));
    }

    pub(crate) fn label(&self, name: &str) -> Option<String> {
        self.labels.iter().find(|(_, known)| known.as_str() == name).map(|(id, _)| id.clone())
    }

    /// The user labels' names on `id`.
    pub(crate) fn names(&self, id: &str) -> BTreeSet<String> {
        self.messages[id].iter().filter_map(|label| self.labels.get(label).cloned()).collect()
    }

    fn metadata(&self) -> HashMap<String, Value> {
        self.messages
            .iter()
            .enumerate()
            .map(|(n, (id, labels))| {
                let value = match id.chars().next().zip(id.get(1..)) {
                    Some((prefix @ ('r' | 's' | 't'), parent)) => {
                        let parent_id = format!("i{parent}");
                        let step = (prefix as u8 - b'q') as i64;
                        let index = parent.parse::<i64>().unwrap_or(0);
                        json!({
                            "id": id, "threadId": format!("t-{parent_id}"), "labelIds": labels,
                            "internalDate": (BASE_MS + step * 3_600_000 - index * 60_000).to_string(),
                            "sizeEstimate": 100,
                            "payload": { "mimeType": "text/plain", "headers": [
                                header("From", &format!("Person {parent} <p{parent}@x.com>")),
                                header("To", "Me <me@gmail.com>"),
                                header("Subject", &format!("Re: Topic {parent}")),
                                header("Message-ID", &format!("<{id}@x>")),
                                header("In-Reply-To", &format!("<{parent_id}@x>")),
                            ]},
                        })
                    }
                    _ => json!({
                        "id": id, "threadId": format!("t-{id}"), "labelIds": labels,
                        "internalDate": (BASE_MS - n as i64 * 3_600_000).to_string(), "sizeEstimate": 100,
                        "payload": { "mimeType": "text/plain", "headers": [
                            header("From", &format!("Person {n} <p{n}@x.com>")), header("To", "Me <me@gmail.com>"),
                            header("Subject", &format!("Topic {n}")), header("Message-ID", &format!("<{id}@x>")),
                        ]},
                    }),
                };
                (id.clone(), value)
            })
            .collect()
    }
}

/// Gmail as the engine calls it: labels listed and made, messages listed, read in batches and
/// relabelled, and the history of those changes.
fn server(gmail: Arc<Mutex<Gmail>>) -> FakeServer {
    server_with_fail(gmail, Arc::new(std::sync::atomic::AtomicBool::new(false)))
}

pub(crate) fn server_with_fail(
    gmail: Arc<Mutex<Gmail>>,
    fail_modify: Arc<std::sync::atomic::AtomicBool>,
) -> FakeServer {
    let tokens = AtomicUsize::new(0);
    FakeServer::start(move |request| {
        let path = request.path.as_str();
        if path == "/token" {
            return token_reply(&tokens);
        }
        let mut gmail = gmail.lock().unwrap();
        if path == "/batch/gmail/v1" {
            return gmail_batch(request, &gmail.metadata());
        }
        let Some(resource) = path.strip_prefix("/gmail/v1/users/me/") else {
            return Reply::status(404, json!({ "error": { "message": "No such path" } }));
        };
        match (request.method.as_str(), resource) {
            ("GET", "profile") => Reply::json(json!({ "emailAddress": "me@gmail.com", "historyId": gmail.history_id().to_string() })),
            ("GET", "settings/sendAs") => Reply::json(json!({ "sendAs": [{ "sendAsEmail": "me@gmail.com", "isPrimary": true }] })),
            ("GET", "labels") => {
                let mut labels = vec![json!({ "id": "INBOX", "name": "INBOX", "type": "system" })];
                if gmail.messages.values().any(|set| set.contains("SENT")) {
                    labels.push(json!({ "id": "SENT", "name": "SENT", "type": "system" }));
                }
                labels.extend(gmail.labels.iter().map(|(id, name)| json!({ "id": id, "name": name, "type": "user" })));
                Reply::json(json!({ "labels": labels }))
            }
            ("POST", "labels") => {
                if fail_modify.load(std::sync::atomic::Ordering::SeqCst) {
                    return Reply::status(500, json!({ "error": { "message": "Temporary server failure" } }));
                }
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                let name = body["name"].as_str().unwrap().to_string();
                if gmail.labels.values().any(|known| known.to_lowercase() == name.to_lowercase()) {
                    return Reply::status(409, json!({ "error": { "message": "Label name exists or conflicts" } }));
                }
                assert_eq!((body["labelListVisibility"].as_str(), body["messageListVisibility"].as_str()), (Some("labelShow"), Some("show")));
                gmail.made += 1;
                let id = format!("Label_{}", 10 + gmail.made);
                gmail.labels.insert(id.clone(), name.clone());
                Reply::json(json!({ "id": id, "name": name, "type": "user" }))
            }
            ("POST", "messages/batchModify") => {
                if fail_modify.load(std::sync::atomic::Ordering::SeqCst) {
                    return Reply::status(500, json!({ "error": { "message": "Temporary server failure" } }));
                }
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                let strings = |key: &str| -> Vec<String> {
                    body[key].as_array().unwrap().iter().map(|value| value.as_str().unwrap().to_string()).collect()
                };
                let (add, remove) = (strings("addLabelIds"), strings("removeLabelIds"));
                for id in strings("ids") {
                    let add: Vec<&str> = add.iter().map(String::as_str).collect();
                    let remove: Vec<&str> = remove.iter().map(String::as_str).collect();
                    gmail.relabel(&id, &add, &remove);
                }
                Reply::bytes(204, Vec::new())
            }
            ("GET", "history") => {
                let start: u64 = request.param("startHistoryId").unwrap().parse().unwrap();
                let records: Vec<&Value> = gmail.history.iter().filter(|(id, _)| *id > start).map(|(_, record)| record).collect();
                Reply::json(json!({ "history": records, "historyId": gmail.history_id().to_string() }))
            }
            ("GET", "messages") => {
                let ids: Vec<Value> = match request.param("labelIds") {
                    Some(label) => gmail
                        .messages
                        .iter()
                        .filter(|(_, labels)| labels.contains(label))
                        .map(|(id, _)| json!({ "id": id }))
                        .collect(),
                    None => gmail
                        .messages
                        .iter()
                        .filter(|(_, labels)| !labels.contains("TRASH") && !labels.contains("SPAM"))
                        .map(|(id, _)| json!({ "id": id }))
                        .collect(),
                };
                Reply::json(json!({ "messages": ids, "resultSizeEstimate": ids.len() }))
            }
            _ => Reply::status(404, json!({ "error": { "message": "Not Found" } })),
        }
    })
}

fn list(engine: &crate::Engine) -> Vec<Value> {
    let listed = call(engine, "mail.list", json!({ "limit": 100, "cached": true })).unwrap();
    listed["conversations"].as_array().unwrap().clone()
}

/// The conversation of message `n` as listed: (category, waiting).
fn tag(engine: &crate::Engine, n: usize) -> (Value, Value) {
    let conversation = listed(engine, n);
    (conversation["category"].clone(), conversation["waiting"].clone())
}

fn listed(engine: &crate::Engine, n: usize) -> Value {
    let id = format!("me@gmail.com|i{n}@x");
    list(engine).into_iter().find(|conversation| conversation["id"] == id.as_str()).unwrap()
}

/// The topic labels of message `n`'s conversation as listed.
fn topics(engine: &crate::Engine, n: usize) -> Value {
    listed(engine, n)["labels"].clone()
}

#[test]
fn syncs_tags_with_gmail_labels_both_ways() {
    let names = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<BTreeSet<_>>();
    // i0 already carries the user's own `newsletters` label and a topic (another device tagged
    // it); i4 carries `Receipts`, which sync never touches; the user also has an `INVITATIONS`
    // label. No account is set to sync: every account does unless listed as local only.
    let gmail = Arc::new(Mutex::new(Gmail {
        labels: BTreeMap::from([
            ("Label_1".into(), "newsletters".into()),
            ("Label_2".into(), "Receipts".into()),
            ("Label_3".into(), "INVITATIONS".into()),
            ("Label_4".into(), "Mailstream/Travel".into()),
        ]),
        messages: (0..5)
            .map(|n| {
                let mut labels = BTreeSet::from(["INBOX".to_string()]);
                match n {
                    0 => labels.extend(["Label_1".to_string(), "Label_4".to_string()]),
                    4 => labels.extend(["Label_2".to_string()]),
                    _ => {}
                };
                (format!("i{n}"), labels)
            })
            .collect(),
        history: Vec::new(),
        made: 0,
    }));
    let server = server(gmail.clone());
    let (engine, config) = engine_for(&server, &[("me@gmail.com", "google")]);
    let dir = config.support_directory.parent().unwrap().join("omp");
    std::fs::create_dir_all(&dir).unwrap();
    let omp = fake_omp(&dir);
    call(&engine, "config.set", json!({ "key": "aiTagging.enabled", "value": "false" })).unwrap();
    call(&engine, "config.set", json!({ "key": "aiTagging.ompPath", "value": omp.display().to_string() })).unwrap();
    call(&engine, "config.set", json!({ "key": "aiTagging.devicesMode", "value": "all" })).unwrap();
    wait_until("the inbox", || call(&engine, "mail.list", json!({ "limit": 100, "cached": true })).is_ok_and(|listed| {
        listed["conversations"].as_array().unwrap().len() == 5
    }));

    // The conversation another device tagged takes the server's tag and topic and is not sent
    // to the model; the model's tags and topics go to Gmail, in labels made for the names Gmail
    // lacked, a topic's under a Mailstream label made for it.
    call(&engine, "config.set", json!({ "key": "aiTagging.enabled", "value": "true" })).unwrap();
    wait_until("tags on the server", || {
        let gmail = gmail.lock().unwrap();
        gmail.names("i1") == names(&["People", "Waiting on you", "Mailstream/Work"])
            && gmail.names("i4") == names(&["Notifications", "Receipts"])
    });
    assert_eq!(counts(&dir), [4]);
    assert_eq!(tag(&engine, 0), (json!("newsletter"), json!(false)));
    assert_eq!(topics(&engine, 0), json!(["Travel"]));
    assert_eq!(tag(&engine, 1), (json!("people"), json!(true)));
    {
        let gmail = gmail.lock().unwrap();
        // The lapsed ask doesn't wait; the conversation the model skipped stays bare.
        assert_eq!(gmail.names("i2"), names(&["People"]));
        assert_eq!(gmail.names("i3"), names(&[]));
        assert_eq!(gmail.names("i0"), names(&["Mailstream/Travel", "newsletters"]));
        let made: BTreeSet<String> = gmail.labels.values().cloned().collect();
        assert_eq!(
            made,
            names(&[
                "INVITATIONS", "Mailstream", "Mailstream/Travel", "Mailstream/Work", "Notifications", "People", "Receipts",
                "Waiting on you", "newsletters",
            ])
        );
        // The parent before its child.
        assert!(gmail.label("Mailstream").unwrap() < gmail.label("Mailstream/Work").unwrap());
    }

    // Changed in Gmail (another device, or the user there): the server's tag and topics win
    // here, a topic taken off there included.
    std::thread::sleep(Duration::from_millis(1500));
    {
        let mut gmail = gmail.lock().unwrap();
        let people = gmail.label("People").unwrap();
        gmail.relabel("i2", &["Label_3", "Label_4"], &[&people]);
    }
    call(&engine, "refresh", json!({})).unwrap();
    wait_until("the server's change", || {
        tag(&engine, 2) == (json!("invitation"), json!(false)) && topics(&engine, 2) == json!(["Travel"])
    });
    std::thread::sleep(Duration::from_millis(1500));
    gmail.lock().unwrap().relabel("i2", &[], &["Label_4"]);
    call(&engine, "refresh", json!({})).unwrap();
    wait_until("the topic taken off", || topics(&engine, 2) == json!([]));
    assert_eq!(tag(&engine, 2), (json!("invitation"), json!(false)));

    // A correction here goes there, into the user's own label of that name; so do topics
    // added and taken off here.
    let i4 = "me@gmail.com|i4@x";
    call(&engine, "mail.tag", json!({ "ids": [i4], "category": "newsletter" })).unwrap();
    wait_until("the correction on the server", || gmail.lock().unwrap().names("i4") == names(&["Receipts", "newsletters"]));
    call(&engine, "mail.tag", json!({ "ids": [i4], "add-labels": ["Finance"] })).unwrap();
    wait_until("the topic on the server", || {
        gmail.lock().unwrap().names("i4") == names(&["Mailstream/Finance", "Receipts", "newsletters"])
    });
    call(&engine, "mail.tag", json!({ "ids": [i4], "remove-labels": ["finance"] })).unwrap();
    wait_until("the topic off the server", || gmail.lock().unwrap().names("i4") == names(&["Receipts", "newsletters"]));

    // Taken off in Gmail altogether: the tag stays here and is not put back.
    std::thread::sleep(Duration::from_millis(1500));
    let histories = || server.requests.lock().unwrap().iter().filter(|request| request.path.ends_with("/history")).count();
    let before = histories();
    {
        let mut gmail = gmail.lock().unwrap();
        let gone = ["People", "Waiting on you", "Mailstream/Work"].map(|name| gmail.label(name).unwrap());
        gmail.relabel("i1", &[], &gone.each_ref().map(String::as_str));
    }
    call(&engine, "refresh", json!({})).unwrap();
    wait_until("the removal read", || histories() > before);
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(tag(&engine, 1), (json!("people"), json!(true)));
    assert_eq!(topics(&engine, 1), json!(["Work"]));
    assert_eq!(gmail.lock().unwrap().names("i1"), names(&[]));

    // Local only for the account: corrections stay here.
    call(&engine, "config.set", json!({ "key": "aiTagging.localOnlyAccounts", "value": "[\"Me@Gmail.com\"]" })).unwrap();
    call(&engine, "mail.tag", json!({ "ids": ["me@gmail.com|i3@x"], "category": "people", "labels": ["Home"] })).unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(gmail.lock().unwrap().names("i3"), names(&[]));

    // No label was ever deleted.
    assert!(server.requests.lock().unwrap().iter().all(|request| request.method != "DELETE"));
    assert_eq!(gmail.lock().unwrap().labels.len(), 10);
    drop(engine);
    cleanup(&config);
}

/// Two devices, each an engine with a data folder of its own, on one Gmail account: what one
/// tags, or the user corrects there, category and topics, shows on the other (MS-341).
#[test]
fn two_devices_share_tags_through_gmail() {
    let gmail = Arc::new(Mutex::new(Gmail {
        labels: BTreeMap::new(),
        messages: (0..5).map(|n| (format!("i{n}"), BTreeSet::from(["INBOX".to_string()]))).collect(),
        history: Vec::new(),
        made: 0,
    }));
    let server = server(gmail.clone());
    let start = |omp: fn(&std::path::Path) -> std::path::PathBuf| {
        let (engine, config) = engine_for(&server, &[("me@gmail.com", "google")]);
        let dir = config.support_directory.parent().unwrap().join("omp");
        std::fs::create_dir_all(&dir).unwrap();
        call(&engine, "config.set", json!({ "key": "aiTagging.enabled", "value": "false" })).unwrap();
        call(&engine, "config.set", json!({ "key": "aiTagging.ompPath", "value": omp(&dir).display().to_string() })).unwrap();
        call(&engine, "config.set", json!({ "key": "aiTagging.devicesMode", "value": "all" })).unwrap();
        wait_until("the inbox", || call(&engine, "mail.list", json!({ "limit": 100, "cached": true })).is_ok_and(|listed| {
            listed["conversations"].as_array().unwrap().len() == 5
        }));
        (engine, config, dir)
    };
    // The laptop tags with its model; the desktop's model is unreachable, so all it shows it
    // took from the server.
    let (laptop, laptop_config, laptop_omp) = start(fake_omp);
    let (desktop, desktop_config, _) = start(offline_omp);
    call(&laptop, "config.set", json!({ "key": "aiTagging.enabled", "value": "true" })).unwrap();
    wait_until("the laptop's tags on the server", || gmail.lock().unwrap().names("i4").contains("Notifications"));
    call(&desktop, "refresh", json!({})).unwrap();
    call(&desktop, "config.set", json!({ "key": "aiTagging.enabled", "value": "true" })).unwrap();
    let same = |n: usize| (tag(&desktop, n), topics(&desktop, n)) == (tag(&laptop, n), topics(&laptop, n));
    wait_until("the laptop's tags on the desktop", || [0, 1, 3, 4].into_iter().all(same));
    assert_eq!(tag(&desktop, 4).0, "notification");
    assert_eq!(topics(&desktop, 0), json!(["Work"]));
    assert_eq!(counts(&laptop_omp), [5]);

    // Corrected on the desktop: the laptop follows once it hears from Gmail.
    std::thread::sleep(Duration::from_millis(1500));
    let i0 = "me@gmail.com|i0@x";
    call(&desktop, "mail.tag", json!({ "ids": [i0], "category": "invitation", "add-labels": ["Trip"] })).unwrap();
    wait_until("the correction on the server", || gmail.lock().unwrap().names("i0").contains("Mailstream/Trip"));
    call(&laptop, "refresh", json!({})).unwrap();
    wait_until("the correction on the laptop", || {
        tag(&laptop, 0) == (json!("invitation"), json!(true)) && topics(&laptop, 0) == json!(["Trip", "Work"])
    });
    drop((laptop, desktop));
    cleanup(&laptop_config);
    cleanup(&desktop_config);
}

/// Outlook as the engine calls it: the inbox, its messages with their categories, and `$batch`
/// reading and replacing categories. Every request that changes something is a PATCH of
/// `categories` inside `$batch`.
fn outlook(categories: Arc<Mutex<BTreeMap<String, Vec<String>>>>) -> FakeServer {
    let tokens = AtomicUsize::new(0);
    FakeServer::start(move |request| {
        let path = request.path.as_str();
        if path == "/token" {
            return token_reply(&tokens);
        }
        let Some(resource) = path.strip_prefix("/v1.0/") else {
            return Reply::status(404, json!({ "error": { "message": "No such path" } }));
        };
        let mut categories = categories.lock().unwrap();
        let message = |id: &str, conversation: &str, minutes: i64, categories: &[String]| {
            let mut message = graph_message(id, conversation, ("Bob", "bob@x.com"), &format!("Topic {id}"), minutes);
            message["categories"] = json!(categories);
            message["inferenceClassification"] = json!(if id == "g1" { "focused" } else { "other" });
            message
        };
        match (request.method.as_str(), resource) {
            ("GET", "me") => Reply::json(json!({ "displayName": "Me", "mail": "me@outlook.com" })),
            ("GET", "me/mailFolders") => Reply::json(json!({ "value": [
                { "id": "F-inbox", "displayName": "Inbox", "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 2 },
            ]})),
            ("GET", "me/mailFolders/inbox") => Reply::json(json!({ "id": "F-inbox" })),
            ("GET", "me/mailFolders/F-inbox/messages") => Reply::json(json!({ "value": [
                message("g2", "c2", 20, &categories["g2"]),
                message("g1", "c1", 0, &categories["g1"]),
            ]})),
            ("POST", "$batch") => {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                let responses: Vec<Value> = body["requests"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|sub| {
                        let url = sub["url"].as_str().unwrap();
                        let id = url.trim_start_matches("/me/messages/").split('?').next().unwrap();
                        match sub["method"].as_str().unwrap() {
                            "GET" => {
                                assert_eq!(url, format!("/me/messages/{id}?$select=categories"));
                                json!({ "id": sub["id"], "status": 200, "body": { "categories": categories[id] } })
                            }
                            method => {
                                assert_eq!((method, url), ("PATCH", format!("/me/messages/{id}").as_str()));
                                let names = sub["body"]["categories"].as_array().unwrap();
                                assert_eq!(sub["body"].as_object().unwrap().len(), 1, "only categories change");
                                categories.insert(id.to_string(), names.iter().map(|name| name.as_str().unwrap().to_string()).collect());
                                json!({ "id": sub["id"], "status": 200, "body": {} })
                            }
                        }
                    })
                    .collect();
                Reply::json(json!({ "responses": responses }))
            }
            ("GET", other) if other.starts_with("me/messages/") => {
                Reply::json(json!({ "body": { "contentType": "text", "content": "Text" } }))
            }
            ("GET", other) if other.starts_with("me/mailFolders/") && other.ends_with("/messages") => {
                Reply::json(json!({ "value": [] }))
            }
            _ => Reply::status(404, json!({ "error": { "message": "Not found" } })),
        }
    })
}

#[test]
fn syncs_tags_with_outlook_categories() {
    let names = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
    // g1 carries the user's own category, and `people` with a topic from another device. Every
    // account syncs unless listed as local only.
    let categories = Arc::new(Mutex::new(BTreeMap::from([
        ("g1".to_string(), names(&["Red category", "people", "Mailstream/Bills"])),
        ("g2".to_string(), names(&["Blue category"])),
    ])));
    let server = outlook(categories.clone());
    let (engine, config) = engine_for(&server, &[("me@outlook.com", "microsoft")]);
    let dir = config.support_directory.parent().unwrap().join("omp");
    std::fs::create_dir_all(&dir).unwrap();
    let omp = fake_omp(&dir);
    call(&engine, "config.set", json!({ "key": "aiTagging.enabled", "value": "false" })).unwrap();
    call(&engine, "config.set", json!({ "key": "aiTagging.ompPath", "value": omp.display().to_string() })).unwrap();
    call(&engine, "config.set", json!({ "key": "aiTagging.devicesMode", "value": "all" })).unwrap();
    let listed = || call(&engine, "mail.list", json!({ "limit": 10, "cached": true })).map(|listed| listed["conversations"].clone());
    wait_until("the inbox", || listed().is_ok_and(|conversations| conversations.as_array().unwrap().len() == 2));

    // g1 takes the server's tag and topic; only g2 goes to the model, and its tag and topic join
    // its categories.
    call(&engine, "config.set", json!({ "key": "aiTagging.enabled", "value": "true" })).unwrap();
    wait_until("categories", || {
        categories.lock().unwrap()["g2"] == names(&["Blue category", "People", "Waiting on you", "Mailstream/Work"])
    });
    assert_eq!(counts(&dir), [1]);
    let conversations = listed().unwrap();
    assert_eq!(
        (&conversations[1]["category"], &conversations[1]["waiting"], &conversations[1]["labels"]),
        (&json!("people"), &json!(false), &json!(["Bills"]))
    );

    // A correction replaces the old name however it was spelled, and keeps the user's own; a
    // topic taken off here comes off there.
    let g1 = "me@outlook.com|g1@outlook";
    call(&engine, "mail.tag", json!({ "ids": [g1], "category": "notification" })).unwrap();
    wait_until("the correction", || categories.lock().unwrap()["g1"] == names(&["Red category", "Mailstream/Bills", "Notifications"]));
    call(&engine, "mail.tag", json!({ "ids": [g1], "remove-labels": ["Bills"] })).unwrap();
    wait_until("the topic taken off", || categories.lock().unwrap()["g1"] == names(&["Red category", "Notifications"]));
    drop(engine);
    cleanup(&config);
}

/// An omp that writes each prompt to `<dir>/prompts` and fails, so nothing gets an AI tag.
fn offline_omp(dir: &std::path::Path) -> std::path::PathBuf {
    let path = dir.join("offline-omp");
    crate::omp::tests::script(
        &path,
        &format!("for last; do :; done\nprintf '%s\\n' \"$last\" >> {}/prompts\necho 'Error: offline' >&2; exit 1", dir.display()),
    );
    path
}

fn tagging_failed(engine: &crate::Engine) -> bool {
    call(engine, "status", json!({})).unwrap()["aiTagging"]["failed"] == json!(true)
}

#[test]
fn stands_in_with_gmail_categories_until_the_model_answers() {
    let names = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<BTreeSet<_>>();
    // i0-i4 carry Gmail's five inbox categories, i1 also Important; i5 none, as in a Workspace
    // account without categories.
    let categories = ["CATEGORY_PERSONAL", "CATEGORY_UPDATES", "CATEGORY_PROMOTIONS", "CATEGORY_SOCIAL", "CATEGORY_FORUMS"];
    let gmail = Arc::new(Mutex::new(Gmail {
        labels: BTreeMap::new(),
        messages: (0..6)
            .map(|n| {
                let mut labels = BTreeSet::from(["INBOX".to_string()]);
                labels.extend(categories.get(n).map(|label| label.to_string()));
                if n == 1 {
                    labels.insert("IMPORTANT".into());
                }
                (format!("i{n}"), labels)
            })
            .collect(),
        history: Vec::new(),
        made: 0,
    }));
    let server = server(gmail.clone());
    let (engine, config) = engine_for(&server, &[("me@gmail.com", "google")]);
    let dir = config.support_directory.parent().unwrap().join("omp");
    std::fs::create_dir_all(&dir).unwrap();
    let offline = offline_omp(&dir);
    call(&engine, "config.set", json!({ "key": "aiTagging.enabled", "value": "false" })).unwrap();
    call(&engine, "config.set", json!({ "key": "aiTagging.ompPath", "value": offline.display().to_string() })).unwrap();
    call(&engine, "config.set", json!({ "key": "aiTagging.devicesMode", "value": "all" })).unwrap();
    wait_until("the inbox", || call(&engine, "mail.list", json!({ "limit": 100, "cached": true })).is_ok_and(|listed| {
        listed["conversations"].as_array().unwrap().len() == 6
    }));
    // Off: no tags at all, provisional ones included.
    assert_eq!(tag(&engine, 0), (Value::Null, json!(false)));

    // On, with the model unreachable: the lists group by Gmail's categories at once.
    call(&engine, "config.set", json!({ "key": "aiTagging.enabled", "value": "true" })).unwrap();
    wait_until("the failed run", || tagging_failed(&engine));
    let stand_ins: Vec<Value> = (0..6).map(|n| tag(&engine, n).0).collect();
    assert_eq!(stand_ins, [json!("people"), json!("notification"), json!("newsletter"), json!("newsletter"), json!("newsletter"), Value::Null]);
    assert!((0..6).all(|n| tag(&engine, n).1 == json!(false)));
    let newsletters = call(&engine, "mail.list", json!({ "limit": 100, "cached": true, "category": "newsletter" })).unwrap();
    assert_eq!(newsletters["conversations"].as_array().unwrap().len(), 3);
    // The model was told, as hints.
    let prompts = std::fs::read_to_string(dir.join("prompts")).unwrap();
    let prompt = prompts.split("today: ").last().unwrap();
    for hint in ["personal", "updates", "promotions", "social", "forums"] {
        assert!(prompt.contains(&format!("\"providerCategory\":\"{hint}\"")), "{prompt}");
    }
    assert_eq!((prompt.matches("providerCategory").count(), prompt.matches("\"important\":true").count()), (5, 1), "{prompt}");
    // Provisional tags are never saved, synced or acted on (auto-read goes by `tag_for`).
    let mail = engine.core.mail.clone();
    let conversation = |n: usize| mail.lookup(&format!("me@gmail.com|i{n}@x")).unwrap();
    assert!(mail.tagging().tag_for(&conversation(2)).is_none());
    std::thread::sleep(Duration::from_millis(1500));
    assert!(gmail.lock().unwrap().labels.is_empty(), "no label was made for a provisional tag");
    assert!(server.requests.lock().unwrap().iter().all(|request| !request.path.ends_with("batchModify")));

    // Gmail recategorizes: the history brings the change.
    {
        let mut gmail = gmail.lock().unwrap();
        gmail.relabel("i5", &["CATEGORY_PROMOTIONS"], &[]);
        gmail.relabel("i2", &["CATEGORY_PERSONAL"], &["CATEGORY_PROMOTIONS"]);
    }
    call(&engine, "refresh", json!({})).unwrap();
    wait_until("the new categories", || tag(&engine, 5).0 == "newsletter" && tag(&engine, 2).0 == "people");

    // Marking a provisional conversation waiting keeps its category as the user's tag, which
    // then syncs like any correction.
    let answer = call(&engine, "mail.tag", json!({ "ids": ["me@gmail.com|i0@x"], "waiting": true })).unwrap();
    assert_eq!(answer["done"][0]["category"], "people");
    wait_until("the correction on the server", || gmail.lock().unwrap().names("i0") == names(&["People", "Waiting on you"]));

    // The model answers: its tags replace the provisional ones; the one it skips keeps its
    // stand-in, still off the server.
    let omp = fake_omp(&dir);
    call(&engine, "config.set", json!({ "key": "aiTagging.ompPath", "value": omp.display().to_string() })).unwrap();
    wait_until("the model's tags", || tag(&engine, 5).0 == "notification");
    assert_eq!(counts(&dir), [5]);
    // i1 people waiting, i2 people (its ask lapsed), i3 skipped, i4 and i5 notifications.
    assert_eq!(tag(&engine, 1), (json!("people"), json!(true)));
    assert_eq!(tag(&engine, 3), (json!("newsletter"), json!(false)));
    assert_eq!(tag(&engine, 4), (json!("notification"), json!(false)));
    wait_until("the model's tags on the server", || gmail.lock().unwrap().names("i4") == names(&["Notifications"]));
    assert_eq!(gmail.lock().unwrap().names("i3"), names(&[]));
    drop(engine);
    cleanup(&config);
}

#[test]
fn stands_in_with_outlook_focused_inbox() {
    let categories = Arc::new(Mutex::new(BTreeMap::from([("g1".to_string(), vec![]), ("g2".to_string(), vec![])])));
    let server = outlook(categories);
    let (engine, config) = engine_for(&server, &[("me@outlook.com", "microsoft")]);
    let dir = config.support_directory.parent().unwrap().join("omp");
    std::fs::create_dir_all(&dir).unwrap();
    let offline = offline_omp(&dir);
    call(&engine, "config.set", json!({ "key": "aiTagging.enabled", "value": "false" })).unwrap();
    call(&engine, "config.set", json!({ "key": "aiTagging.ompPath", "value": offline.display().to_string() })).unwrap();
    call(&engine, "config.set", json!({ "key": "aiTagging.devicesMode", "value": "all" })).unwrap();
    let listed = || call(&engine, "mail.list", json!({ "limit": 10, "cached": true }));
    wait_until("the inbox", || listed().is_ok_and(|listed| listed["conversations"].as_array().unwrap().len() == 2));
    call(&engine, "config.set", json!({ "key": "aiTagging.enabled", "value": "true" })).unwrap();
    wait_until("the failed run", || tagging_failed(&engine));
    let listed = listed().unwrap();
    let category = |id: &str| {
        let conversations = listed["conversations"].as_array().unwrap();
        conversations.iter().find(|conversation| conversation["id"] == format!("me@outlook.com|{id}@outlook")).unwrap()["category"].clone()
    };
    // Focused is people, Other notifications.
    assert_eq!((category("g1"), category("g2")), (json!("people"), json!("notification")));
    let prompts = std::fs::read_to_string(dir.join("prompts")).unwrap();
    assert!(prompts.contains("\"providerCategory\":\"focused\"") && prompts.contains("\"providerCategory\":\"other\""), "{prompts}");
    drop(engine);
    cleanup(&config);
}

#[test]
fn keeps_manual_category_and_topics_when_a_reply_arrives() {
    let names = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<BTreeSet<_>>();
    let gmail = Arc::new(Mutex::new(Gmail {
        labels: BTreeMap::new(),
        messages: (0..5).map(|n| (format!("i{n}"), BTreeSet::from(["INBOX".to_string()]))).collect(),
        history: Vec::new(),
        made: 0,
    }));
    let server = server(gmail.clone());
    let (engine, config) = engine_for(&server, &[("me@gmail.com", "google")]);
    let dir = config.support_directory.parent().unwrap().join("omp");
    std::fs::create_dir_all(&dir).unwrap();
    let omp = fake_omp(&dir);
    call(&engine, "config.set", json!({ "key": "aiTagging.enabled", "value": "false" })).unwrap();
    call(&engine, "config.set", json!({ "key": "aiTagging.ompPath", "value": omp.display().to_string() })).unwrap();
    call(&engine, "config.set", json!({ "key": "aiTagging.devicesMode", "value": "all" })).unwrap();
    wait_until("the inbox", || call(&engine, "mail.list", json!({ "limit": 100, "cached": true })).is_ok_and(|listed| {
        listed["conversations"].as_array().unwrap().len() == 5
    }));

    call(&engine, "config.set", json!({ "key": "aiTagging.enabled", "value": "true" })).unwrap();
    wait_until("initial tags", || {
        let gmail = gmail.lock().unwrap();
        gmail.names("i3").contains("Notifications") && gmail.names("i4").contains("Notifications")
    });
    assert_eq!(counts(&dir), [5]);

    // i3 gets manual category + topic; i4 gets only `waiting` changed (still AI's category).
    let c3 = "me@gmail.com|i3@x";
    let c4 = "me@gmail.com|i4@x";
    call(&engine, "mail.tag", json!({ "ids": [c3], "category": "invitation", "add-labels": ["Finance"], "waiting": false })).unwrap();
    call(&engine, "mail.tag", json!({ "ids": [c4], "waiting": true })).unwrap();
    wait_until("manual edits on the server", || {
        let gmail = gmail.lock().unwrap();
        gmail.names("i3") == names(&["Invitations", "Mailstream/Finance"])
            && gmail.names("i4") == names(&["Notifications", "Waiting on you"])
    });

    // Replies arrive in both threads: r3 (newest -> item 1 in fake_omp: people, toRespond=true,
    // label "Work") and r4 (item 2: people, lapsed ask -> waiting=false).
    {
        let mut gmail = gmail.lock().unwrap();
        gmail.messages.insert("r3".into(), BTreeSet::from(["INBOX".into()]));
        gmail.messages.insert("r4".into(), BTreeSet::from(["INBOX".into()]));
    }
    call(&engine, "refresh", json!({})).unwrap();
    wait_until("replies tagged", || counts(&dir).len() == 2);
    assert_eq!(counts(&dir), [5, 2]);
    wait_until("carried and retagged labels on server", || {
        let gmail = gmail.lock().unwrap();
        gmail.names("r3") == names(&["Invitations", "Waiting on you", "Mailstream/Finance"])
            && gmail.names("r4") == names(&["People"])
    });
    // c3 kept user's Invitation + Finance while AI re-judged waiting=true; c4 was re-judged.
    assert_eq!(tag(&engine, 3), (json!("invitation"), json!(true)));
    assert_eq!(topics(&engine, 3), json!(["Finance"]));
    assert_eq!(tag(&engine, 4), (json!("people"), json!(false)));
    assert_eq!(topics(&engine, 4), json!([]));

    // Switch c3 to newsletter and get a second reply s3: manual flag persists across replies,
    // keeping newsletter + Finance and forcing waiting=false despite fake_omp saying toRespond=true.
    call(&engine, "mail.tag", json!({ "ids": [c3], "category": "newsletter" })).unwrap();
    wait_until("newsletter on server", || {
        gmail.lock().unwrap().names("r3") == names(&["Newsletters", "Mailstream/Finance"])
    });
    {
        let mut gmail = gmail.lock().unwrap();
        gmail.messages.insert("s3".into(), BTreeSet::from(["INBOX".into()]));
    }
    call(&engine, "refresh", json!({})).unwrap();
    wait_until("second reply tagged", || counts(&dir).len() == 3);
    assert_eq!(counts(&dir), [5, 2, 1]);
    wait_until("second reply carried on server", || {
        gmail.lock().unwrap().names("s3") == names(&["Newsletters", "Mailstream/Finance"])
    });
    assert_eq!(tag(&engine, 3), (json!("newsletter"), json!(false)));
    assert_eq!(topics(&engine, 3), json!(["Finance"]));

    // Third reply t3 arrives already carrying another device's AI labels (People + Waiting + Work):
    // sync adopts it through `carry`, keeps user's Newsletter + Finance, and pushes them back
    // without calling omp.
    {
        let mut gmail = gmail.lock().unwrap();
        let people = gmail.label("People").unwrap();
        let waiting = gmail.label("Waiting on you").unwrap();
        let work = gmail.label("Mailstream/Work").unwrap();
        gmail.messages.insert("t3".into(), BTreeSet::from(["INBOX".into(), people, waiting, work]));
    }
    call(&engine, "refresh", json!({})).unwrap();
    wait_until("server-adopted reply corrected", || {
        gmail.lock().unwrap().names("t3") == names(&["Newsletters", "Mailstream/Finance"])
    });
    assert_eq!(counts(&dir), [5, 2, 1]);
    assert_eq!(tag(&engine, 3), (json!("newsletter"), json!(false)));
    assert_eq!(topics(&engine, 3), json!(["Finance"]));

    drop(engine);
    cleanup(&config);
}

#[test]
fn selected_tagging_devices_only_run_model_on_chosen_peers() {
    use crate::Engine;
    use crate::peer_sync::Network;
    use crate::testkit::{mail_account, server_config, sign_in_all};
    use iroh::address_lookup::MemoryLookup;

    let gmail = Arc::new(Mutex::new(Gmail {
        labels: BTreeMap::new(),
        messages: (0..5).map(|n| (format!("i{n}"), BTreeSet::from(["INBOX".to_string()]))).collect(),
        history: Vec::new(),
        made: 0,
    }));
    let fake = server(gmail.clone());
    let lookup = MemoryLookup::new();

    let start = |omp: fn(&std::path::Path) -> std::path::PathBuf| {
        let mut config = server_config(&fake);
        config.device_sync = Some(Network::Loopback(lookup.clone()));
        sign_in_all(&config, &[mail_account("me@gmail.com", "google")]);
        let engine = Engine::start(config.clone());
        let dir = config.support_directory.parent().unwrap().join("omp");
        std::fs::create_dir_all(&dir).unwrap();
        call(&engine, "config.set", json!({ "key": "aiTagging.enabled", "value": "false" })).unwrap();
        call(&engine, "config.set", json!({ "key": "aiTagging.ompPath", "value": omp(&dir).display().to_string() })).unwrap();
        wait_until("the inbox", || {
            call(&engine, "mail.list", json!({ "limit": 100, "cached": true }))
                .is_ok_and(|listed| listed["conversations"].as_array().unwrap().len() == 5)
        });
        (engine, config, dir)
    };

    let (laptop, laptop_config, laptop_omp) = start(fake_omp);
    let (phone, phone_config, phone_omp) = start(offline_omp);

    // Pair laptop and phone in a sync group.
    let enabled_laptop = call(&laptop, "sync.enable", json!({})).unwrap();
    let laptop_id = enabled_laptop["endpointId"].as_str().unwrap().to_string();
    let ticket = call(&laptop, "sync.pair_ticket", json!({})).unwrap()["ticket"].as_str().unwrap().to_string();
    let joined_phone = call(&phone, "sync.join", json!({ "ticket": ticket })).unwrap();
    let phone_id = joined_phone["endpointId"].as_str().unwrap().to_string();
    wait_until("both devices see 2 peers", || {
        call(&laptop, "sync.status", json!({})).unwrap()["devices"].as_array().unwrap().len() == 2
            && call(&phone, "sync.status", json!({})).unwrap()["devices"].as_array().unwrap().len() == 2
    });

    // Select only the laptop to run AI tagging, then enable AI tagging across the group.
    call(&laptop, "config.set", json!({ "key": "aiTagging.devicesMode", "value": "selected" })).unwrap();
    call(&laptop, "config.set", json!({ "key": "aiTagging.devices", "value": laptop_id })).unwrap();
    wait_until("phone receives device selection", || {
        call(&phone, "config.get", json!({ "key": "aiTagging.devicesMode" })).unwrap()["value"] == json!("selected")
            && call(&phone, "config.get", json!({ "key": "aiTagging.devices" })).unwrap()["value"] == json!([laptop_id])
    });
    call(&laptop, "config.set", json!({ "key": "aiTagging.enabled", "value": "true" })).unwrap();

    // Laptop runs omp and pushes tags; phone stays activeHere=false, never invokes omp, shows no error,
    // and still displays tags synced from the server.
    wait_until("laptop tags land on server", || gmail.lock().unwrap().names("i4").contains("Notifications"));
    wait_until("phone receives enabled=true while inactive here", || {
        call(&phone, "status", json!({})).unwrap()["aiTagging"]
            == json!({ "enabled": true, "activeHere": false, "status": null, "failed": false })
    });
    call(&phone, "refresh", json!({})).unwrap();
    let same = |n: usize| (tag(&phone, n), topics(&phone, n)) == (tag(&laptop, n), topics(&laptop, n));
    wait_until("phone adopts laptop tags from Gmail", || [0, 1, 3, 4].into_iter().all(same));
    assert_eq!(counts(&laptop_omp), [5]);
    assert!(counts(&phone_omp).is_empty(), "unselected device must not run omp");
    assert_eq!(
        call(&phone, "status", json!({})).unwrap()["aiTagging"],
        json!({ "enabled": true, "activeHere": false, "status": null, "failed": false })
    );

    // Unselected phone can still manually edit tags and sync them to Gmail, but cannot run mail.retag.
    let err = call(&phone, "mail.retag", json!({})).unwrap_err();
    assert_eq!((err.code.as_str(), err.message.as_str()), ("disabled", crate::tagging::NOT_TAGGER_MESSAGE));
    call(&phone, "mail.tag", json!({ "ids": ["me@gmail.com|i0@x"], "category": "invitation", "add-labels": ["Trip"] })).unwrap();
    wait_until("phone manual edit reaches server", || gmail.lock().unwrap().names("i0").contains("Mailstream/Trip"));

    // Multi-select: adding phone makes both activeHere=true (phone hits its offline omp and fails);
    // removing phone clears its failure immediately without touching its displayed tags.
    call(&laptop, "config.add", json!({ "key": "aiTagging.devices", "values": [phone_id.clone()] })).unwrap();
    wait_until("phone becomes active and fails on offline omp", || {
        let st = call(&phone, "status", json!({})).unwrap()["aiTagging"].clone();
        st["activeHere"] == json!(true) && st["failed"] == json!(true)
    });
    call(&laptop, "config.remove", json!({ "key": "aiTagging.devices", "values": [phone_id] })).unwrap();
    wait_until("phone failure clears once unselected", || {
        call(&phone, "status", json!({})).unwrap()["aiTagging"]
            == json!({ "enabled": true, "activeHere": false, "status": null, "failed": false })
    });
    assert_eq!(tag(&phone, 0).0, "invitation");

    // Empty selection in selected mode: neither device runs AI tagging, tags stay visible.
    call(&laptop, "config.set", json!({ "key": "aiTagging.devices", "value": "" })).unwrap();
    wait_until("laptop becomes inactive with empty selection", || {
        call(&laptop, "status", json!({})).unwrap()["aiTagging"]
            == json!({ "enabled": true, "activeHere": false, "status": null, "failed": false })
    });
    assert_eq!(call(&laptop, "mail.retag", json!({})).unwrap_err().code, "disabled");
    assert_eq!(tag(&laptop, 4).0, "notification");

    // Switching back to "all" re-activates both devices.
    call(&laptop, "config.set", json!({ "key": "aiTagging.devicesMode", "value": "all" })).unwrap();
    wait_until("laptop active again under all", || {
        call(&laptop, "status", json!({})).unwrap()["aiTagging"]["activeHere"] == json!(true)
    });

    drop((laptop, phone));
    cleanup(&laptop_config);
    cleanup(&phone_config);
}

/// MS-503: iroh tag sync and Gmail provider `tagsync` coexist cleanly on paired devices:
/// - Device A pushes each tag to Gmail once; Device B adopts via iroh without duplicate `batchModify`
///   pushes or ping-pong loops (even past `PUSH_GRACE`).
/// - `manual` synced over iroh is carried over when a new reply arrives on Device B.
/// - A label edited directly in Gmail web UI is adopted and synced over iroh without looping.
#[test]
fn iroh_and_provider_tagsync_coexist_without_loops_or_duplicate_pushes() {
    use crate::peer_sync::Network;
    use iroh::address_lookup::MemoryLookup;

    let gmail = Arc::new(Mutex::new(Gmail {
        labels: BTreeMap::new(),
        messages: (0..4).map(|n| (format!("i{n}"), BTreeSet::from(["INBOX".into()]))).collect(),
        history: Vec::new(),
        made: 0,
    }));
    let srv = server(gmail.clone());
    let lookup = MemoryLookup::new();
    let make_device = |name: &str| {
        let mut cfg = crate::testkit::server_config(&srv);
        cfg.device_sync = Some(Network::Loopback(lookup.clone()));
        crate::testkit::sign_in_all(&cfg, &[crate::testkit::mail_account("me@gmail.com", "google")]);
        let omp_dir = cfg.support_directory.parent().unwrap().join(format!("omp-{name}"));
        std::fs::create_dir_all(&omp_dir).unwrap();
        let omp = fake_omp(&omp_dir);
        let engine = crate::Engine::start(cfg.clone());
        call(&engine, "config.set", json!({ "key": "aiTagging.enabled", "value": "false" })).unwrap();
        call(&engine, "config.set", json!({ "key": "aiTagging.ompPath", "value": omp.display().to_string() })).unwrap();
        (engine, cfg)
    };
    let (dev_a, cfg_a) = make_device("a");
    let (dev_b, cfg_b) = make_device("b");

    let enabled_a = call(&dev_a, "sync.enable", json!({})).unwrap();
    let id_a = enabled_a["endpointId"].as_str().unwrap().to_string();
    let ticket = call(&dev_a, "sync.pair_ticket", json!({})).unwrap()["ticket"].as_str().unwrap().to_string();
    call(&dev_b, "sync.join", json!({ "ticket": ticket })).unwrap();
    wait_until("both paired", || {
        call(&dev_a, "sync.status", json!({})).unwrap()["devices"].as_array().unwrap().len() == 2
            && call(&dev_b, "sync.status", json!({})).unwrap()["devices"].as_array().unwrap().len() == 2
    });

    // Wait for both devices to load all 4 inbox conversations.
    let list_of = |engine: &crate::Engine| -> Vec<Value> {
        call(engine, "mail.list", json!({ "limit": 20, "cached": true })).unwrap()["conversations"]
            .as_array()
            .unwrap()
            .clone()
    };
    wait_until("both load inbox", || list_of(&dev_a).len() == 4 && list_of(&dev_b).len() == 4);

    // Only device A runs AI tagging; Gmail tagsync stays enabled on BOTH devices.
    call(&dev_a, "config.set", json!({ "key": "aiTagging.devicesMode", "value": "selected" })).unwrap();
    call(&dev_a, "config.set", json!({ "key": "aiTagging.devices", "value": id_a })).unwrap();
    call(&dev_a, "config.set", json!({ "key": "aiTagging.enabled", "value": "true" })).unwrap();

    // Device B receives AI tags over iroh immediately (WITHOUT calling `refresh` on B!).
    wait_until("A pushes to Gmail and B adopts via iroh", || {
        gmail.lock().unwrap().names("i3").contains("Notifications")
            && list_of(&dev_b)[0]["category"] == json!("people")
            && list_of(&dev_b)[3]["category"] == json!("notification")
    });

    let modify_count = || {
        srv.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|req| req.path.ends_with("/messages/batchModify"))
            .count()
    };

    // Device A manually retags i0 -> Invitation + ["Tax"]; Gmail gets updated by A, and B gets it via iroh.
    let before_manual = modify_count();
    call(&dev_a, "mail.tag", json!({ "ids": ["me@gmail.com|i0@x"], "category": "invitation", "labels": ["Tax"] })).unwrap();
    wait_until("manual tag reaches Gmail and B via iroh", || {
        gmail.lock().unwrap().names("i0").contains("Invitations")
            && gmail.lock().unwrap().names("i0").contains("Mailstream/Tax")
            && list_of(&dev_b)[0]["category"] == json!("invitation")
            && list_of(&dev_b)[0]["labels"] == json!(["Tax"])
    });
    let after_manual = modify_count();
    assert_eq!(after_manual, before_manual + 1, "only A should push manual edit to Gmail (no duplicate from B)");

    // Wait past PUSH_GRACE (1s in tests) and refresh B: no duplicate batchModify and no ping-pong!
    std::thread::sleep(Duration::from_millis(1200));
    call(&dev_b, "refresh", json!({})).unwrap();
    call(&dev_a, "refresh", json!({})).unwrap();
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(modify_count(), after_manual, "no duplicate Gmail pushes or loops after PUSH_GRACE");
    assert_eq!(list_of(&dev_a)[0]["category"], json!("invitation"));
    assert_eq!(list_of(&dev_b)[0]["category"], json!("invitation"));

    // Verify `manual: true` reached B's mail.db via iroh.
    let saved_b = dev_b.runtime.block_on(async {
        dev_b.core.mail.flush().await;
        crate::cache::MailCache::new(cfg_b.support_directory.join("mail.db"), cfg_b.cache_directory.clone())
            .load_tags()
            .await
    });
    let key0 = crate::tagging::key(&dev_b.core.mail.lookup("me@gmail.com|i0@x").unwrap());
    assert!(saved_b[&key0].manual, "manual flag must sync to B over iroh");

    // Direct Gmail web UI label change on i3 (Notifications -> Newsletters) is adopted by A and synced to B via iroh.
    let news_id = {
        let mut g = gmail.lock().unwrap();
        let notif = g.label("Notifications").unwrap();
        let news = format!("L{}", g.made + 1);
        g.made += 1;
        g.labels.insert(news.clone(), "Newsletters".into());
        g.relabel("i3", &[&news], &[&notif]);
        news
    };
    let _ = news_id;
    call(&dev_a, "refresh", json!({})).unwrap();
    wait_until("Gmail web UI edit propagates from A to B via iroh", || {
        list_of(&dev_a)[3]["category"] == json!("newsletter")
            && list_of(&dev_b)[3]["category"] == json!("newsletter")
    });
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(modify_count(), after_manual, "adopting Gmail web UI edit must not bounce back to Gmail");

    drop((dev_a, dev_b));
    cleanup(&cfg_a);
    cleanup(&cfg_b);
}

/// MS-515: manual/CLI tag edits and undos on non-Inbox conversations (Archive / All Mail, Sent)
/// persist their push targets in `mail.db` and still push to Gmail after an app restart when the
/// original push failed or the app exited before it landed.
#[test]
fn pushes_non_inbox_manual_tags_to_gmail_after_restart() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let names = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<BTreeSet<_>>();
    let fail_modify = Arc::new(AtomicBool::new(false));
    let gmail = Arc::new(Mutex::new(Gmail {
        labels: BTreeMap::from([
            ("Label_1".into(), "People".into()),
            ("Label_2".into(), "Receipts".into()),
            ("Label_3".into(), "Mailstream/Old".into()),
        ]),
        messages: BTreeMap::from([
            ("i0".into(), BTreeSet::from(["INBOX".into()])),
            // Archived message: not in INBOX, carries prior server tag + user label Receipts.
            ("a1".into(), BTreeSet::from(["Label_1".into(), "Label_2".into(), "Label_3".into()])),
            // Sent-only message: not in INBOX (avoid r/s/t prefix which `metadata()` treats as replies).
            ("m1".into(), BTreeSet::from(["SENT".into()])),
        ]),
        history: Vec::new(),
        made: 0,
    }));
    let srv = server_with_fail(gmail.clone(), fail_modify.clone());
    let (engine, config) = engine_for(&srv, &[("me@gmail.com", "google")]);
    let dir = config.support_directory.parent().unwrap().join("omp");
    std::fs::create_dir_all(&dir).unwrap();
    let offline = offline_omp(&dir);
    // Keep AI tagger offline (or device unselected) so only manual/CLI edits touch the server.
    call(&engine, "config.set", json!({ "key": "aiTagging.enabled", "value": "true" })).unwrap();
    call(&engine, "config.set", json!({ "key": "aiTagging.ompPath", "value": offline.display().to_string() })).unwrap();
    call(&engine, "config.set", json!({ "key": "aiTagging.devicesMode", "value": "selected" })).unwrap();
    call(&engine, "config.set", json!({ "key": "aiTagging.devices", "value": "" })).unwrap();

    // Load Inbox, then list All Mail so archived a1 and sent s1 become known conversations.
    wait_until("inbox loaded", || {
        call(&engine, "mail.list", json!({ "limit": 20, "cached": true }))
            .is_ok_and(|listed| listed["conversations"].as_array().unwrap().len() == 1)
    });
    let all_mail = call(&engine, "mail.list", json!({ "mailbox": "all", "limit": 20 })).unwrap();
    let all_ids: BTreeSet<String> = all_mail["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    assert!(all_ids.contains("me@gmail.com|a1@x"), "{all_ids:?}");
    let sent_mail = call(&engine, "mail.list", json!({ "mailbox": "sent", "limit": 20 })).unwrap();
    let sent_ids: BTreeSet<String> = sent_mail["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    assert!(sent_ids.contains("me@gmail.com|m1@x"), "all={all_ids:?} sent={sent_ids:?}");

    // Simulate server failure so pushes cannot land before restart.
    fail_modify.store(true, Ordering::SeqCst);
    let modify_attempts = || {
        srv.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|req| req.path.ends_with("/labels") && req.method == "POST" || req.path.ends_with("/messages/batchModify"))
            .count()
    };
    let before = modify_attempts();

    // Edit archived a1 twice while offline: first Notification+Finance, then Invitation+Trip.
    call(
        &engine,
        "mail.tag",
        json!({ "ids": ["me@gmail.com|a1@x"], "category": "notification", "labels": ["Finance"], "waiting": true }),
    )
    .unwrap();
    wait_until("first push attempt fails", || modify_attempts() > before);
    call(
        &engine,
        "mail.tag",
        json!({ "ids": ["me@gmail.com|a1@x"], "category": "invitation", "labels": ["Trip"], "waiting": false }),
    )
    .unwrap();

    // Edit sent m1 twice and undo the second edit while offline (exercises `put_back` across restart).
    call(&engine, "mail.tag", json!({ "ids": ["me@gmail.com|m1@x"], "category": "people", "labels": ["Work"], "waiting": true }))
        .unwrap();
    let second = call(
        &engine,
        "mail.tag",
        json!({ "ids": ["me@gmail.com|m1@x"], "category": "newsletter", "labels": ["Digest"] }),
    )
    .unwrap();
    let step = second["undo"].as_i64().expect("undo step for second edit");
    call(&engine, "mail.undo", json!({ "step": step })).unwrap();

    // Wait briefly and confirm nothing landed on Gmail while failing.
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(gmail.lock().unwrap().names("a1"), names(&["People", "Receipts", "Mailstream/Old"]));
    assert_eq!(gmail.lock().unwrap().names("m1"), names(&[]));

    // Flush mail.db and shut down Engine #1 (simulated app quit/restart).
    engine.runtime.block_on(engine.core.mail.flush());
    drop(engine);

    // Verify mail.db persisted both unsynced tags AND their pending push targets.
    {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let loaded = rt.block_on(async {
            crate::cache::MailCache::new(config.support_directory.join("mail.db"), config.cache_directory.clone())
                .load_tags_full()
                .await
        });
        assert!(!loaded.tags["a1@x"].synced);
        assert!(!loaded.tags["m1@x"].synced);
        assert!(loaded.pending_pushes.contains_key("a1@x"));
        assert!(loaded.pending_pushes.contains_key("m1@x"));
    }

    // Server recovers; start Engine #2 on the same data folder WITHOUT opening Archive or Sent.
    fail_modify.store(false, Ordering::SeqCst);
    let restarted = crate::Engine::start(config.clone());
    wait_until("restarted engine pushes non-Inbox tags to Gmail", || {
        let g = gmail.lock().unwrap();
        g.names("a1") == names(&["Invitations", "Mailstream/Trip", "Receipts"])
            && g.names("m1") == names(&["People", "Waiting on you", "Mailstream/Work"])
    });

    // Verify mail.db marks both synced and cleans up `tag_pending_pushes`.
    wait_until("mail.db marks synced and cleans pending pushes", || {
        restarted.runtime.block_on(async {
            restarted.core.mail.flush().await;
            let loaded = crate::cache::MailCache::new(
                config.support_directory.join("mail.db"),
                config.cache_directory.clone(),
            )
            .load_tags_full()
            .await;
            loaded.tags.get("a1@x").is_some_and(|t| t.synced)
                && loaded.tags.get("m1@x").is_some_and(|t| t.synced)
                && loaded.pending_pushes.is_empty()
        })
    });

    drop(restarted);
    cleanup(&config);
}

/// MS-515: manual/CLI tag edits on non-Inbox Outlook conversations (Archive folder) persist in
/// `mail.db` and push Outlook categories after an app restart when the original push failed.
#[test]
fn pushes_non_inbox_manual_tags_to_outlook_after_restart() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let names = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
    let fail_batch = Arc::new(AtomicBool::new(false));
    let categories = Arc::new(Mutex::new(BTreeMap::from([
        ("g1".to_string(), names(&[])),
        ("a1".to_string(), names(&["Red category", "people", "Mailstream/Old"])),
    ])));

    let srv = {
        let categories = categories.clone();
        let fail_batch = fail_batch.clone();
        let tokens = AtomicUsize::new(0);
        FakeServer::start(move |request| {
            let path = request.path.as_str();
            if path == "/token" {
                return token_reply(&tokens);
            }
            let Some(resource) = path.strip_prefix("/v1.0/") else {
                return Reply::status(404, json!({ "error": { "message": "No such path" } }));
            };
            let mut categories = categories.lock().unwrap();
            let make_message = |id: &str, conversation: &str, minutes: i64, cats: &[String]| {
                let mut message = graph_message(id, conversation, ("Bob", "bob@x.com"), &format!("Topic {id}"), minutes);
                message["categories"] = json!(cats);
                message
            };
            match (request.method.as_str(), resource) {
                ("GET", "me") => Reply::json(json!({ "displayName": "Me", "mail": "me@outlook.com" })),
                ("GET", "me/mailFolders") => Reply::json(json!({ "value": [
                    { "id": "F-inbox", "displayName": "Inbox", "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 1 },
                    { "id": "F-archive", "displayName": "Archive", "childFolderCount": 0, "unreadItemCount": 0, "totalItemCount": 1 },
                ]})),
                ("GET", "me/mailFolders/inbox") => Reply::json(json!({ "id": "F-inbox" })),
                ("GET", "me/mailFolders/archive") => Reply::json(json!({ "id": "F-archive" })),
                ("GET", "me/mailFolders/F-inbox/messages") => Reply::json(json!({ "value": [
                    make_message("g1", "c1", 20, &categories["g1"]),
                ]})),
                ("GET", "me/mailFolders/F-archive/messages") => Reply::json(json!({ "value": [
                    make_message("a1", "ca1", 0, &categories["a1"]),
                ]})),
                ("POST", "$batch") => {
                    if fail_batch.load(Ordering::SeqCst) {
                        return Reply::status(500, json!({ "error": { "message": "Temporary Graph failure" } }));
                    }
                    let body: Value = serde_json::from_slice(&request.body).unwrap();
                    let responses: Vec<Value> = body["requests"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|sub| {
                            let url = sub["url"].as_str().unwrap();
                            let id = url.trim_start_matches("/me/messages/").split('?').next().unwrap();
                            match sub["method"].as_str().unwrap() {
                                "GET" => json!({ "id": sub["id"], "status": 200, "body": { "categories": categories[id] } }),
                                _ => {
                                    let names = sub["body"]["categories"].as_array().unwrap();
                                    categories.insert(
                                        id.to_string(),
                                        names.iter().map(|name| name.as_str().unwrap().to_string()).collect(),
                                    );
                                    json!({ "id": sub["id"], "status": 200, "body": {} })
                                }
                            }
                        })
                        .collect();
                    Reply::json(json!({ "responses": responses }))
                }
                ("GET", other) if other.starts_with("me/mailFolders/") && other.ends_with("/messages") => {
                    Reply::json(json!({ "value": [] }))
                }
                _ => Reply::status(404, json!({ "error": { "message": "Not found" } })),
            }
        })
    };

    let (engine, config) = engine_for(&srv, &[("me@outlook.com", "microsoft")]);
    let dir = config.support_directory.parent().unwrap().join("omp");
    std::fs::create_dir_all(&dir).unwrap();
    let offline = offline_omp(&dir);
    call(&engine, "config.set", json!({ "key": "aiTagging.enabled", "value": "true" })).unwrap();
    call(&engine, "config.set", json!({ "key": "aiTagging.ompPath", "value": offline.display().to_string() })).unwrap();
    call(&engine, "config.set", json!({ "key": "aiTagging.devicesMode", "value": "selected" })).unwrap();
    call(&engine, "config.set", json!({ "key": "aiTagging.devices", "value": "" })).unwrap();

    wait_until("outlook inbox loaded", || {
        call(&engine, "mail.list", json!({ "limit": 10, "cached": true }))
            .is_ok_and(|listed| listed["conversations"].as_array().unwrap().len() == 1)
    });
    let archived = call(&engine, "mail.list", json!({ "account": "me@outlook.com", "mailbox": "F-archive", "limit": 10 })).unwrap();
    assert_eq!(archived["conversations"][0]["id"], json!("me@outlook.com|a1@outlook"));

    fail_batch.store(true, Ordering::SeqCst);
    let batch_calls = || srv.requests.lock().unwrap().iter().filter(|req| req.path.ends_with("/$batch")).count();
    let before = batch_calls();

    call(
        &engine,
        "mail.tag",
        json!({ "ids": ["me@outlook.com|a1@outlook"], "category": "notification", "labels": ["Bills"], "waiting": true }),
    )
    .unwrap();
    wait_until("outlook batch push fails", || batch_calls() > before);
    assert_eq!(categories.lock().unwrap()["a1"], names(&["Red category", "people", "Mailstream/Old"]));

    engine.runtime.block_on(engine.core.mail.flush());
    drop(engine);

    // Server recovers; restart Engine #2 on the same data folder WITHOUT opening Archive.
    fail_batch.store(false, Ordering::SeqCst);
    let restarted = crate::Engine::start(config.clone());
    wait_until("restarted engine pushes non-Inbox categories to Outlook", || {
        categories.lock().unwrap()["a1"] == names(&["Red category", "Notifications", "Waiting on you", "Mailstream/Bills"])
    });
    wait_until("mail.db marks outlook tag synced and cleans pending push", || {
        restarted.runtime.block_on(async {
            restarted.core.mail.flush().await;
            let loaded = crate::cache::MailCache::new(
                config.support_directory.join("mail.db"),
                config.cache_directory.clone(),
            )
            .load_tags_full()
            .await;
            loaded.tags.get("a1@outlook").is_some_and(|t| t.synced) && loaded.pending_pushes.is_empty()
        })
    });

    drop(restarted);
    cleanup(&config);
}

/// MS-516: when Device A edits a tag and syncs it to Device B over iroh, a server push delayed
/// past `PUSH_GRACE` (throttled / offline / refused / restarted) must NOT cause Device B to adopt
/// stale server tags and bounce them back to overwrite Device A — even across Device B restarts or
/// chained edits — while genuine external server edits (Gmail web UI) are still adopted.
#[test]
fn delayed_remote_tag_push_past_grace_survives_stale_server_and_allows_external_edit() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::peer_sync::Network;
    use iroh::address_lookup::MemoryLookup;

    let fail_modify = Arc::new(AtomicBool::new(false));
    let gmail = Arc::new(Mutex::new(Gmail {
        labels: BTreeMap::from([
            ("L1".into(), "People".into()),
            ("L2".into(), "Mailstream/Work".into()),
            ("L3".into(), "Mailstream/Old".into()),
            ("L4".into(), "Notifications".into()),
        ]),
        messages: BTreeMap::from([
            ("i0".into(), BTreeSet::from(["INBOX".into(), "L1".into(), "L2".into()])),
            ("i1".into(), BTreeSet::from(["INBOX".into(), "L1".into(), "L3".into()])),
            ("i2".into(), BTreeSet::from(["INBOX".into(), "L4".into()])),
        ]),
        history: Vec::new(),
        made: 0,
    }));
    let srv = server_with_fail(gmail.clone(), fail_modify.clone());
    let lookup = MemoryLookup::new();
    let make_device = |name: &str| {
        let mut cfg = crate::testkit::server_config(&srv);
        cfg.device_sync = Some(Network::Loopback(lookup.clone()));
        crate::testkit::sign_in_all(&cfg, &[crate::testkit::mail_account("me@gmail.com", "google")]);
        let omp_dir = cfg.support_directory.parent().unwrap().join(format!("omp-{name}"));
        std::fs::create_dir_all(&omp_dir).unwrap();
        let omp = offline_omp(&omp_dir);
        let engine = crate::Engine::start(cfg.clone());
        call(&engine, "config.set", json!({ "key": "aiTagging.enabled", "value": "false" })).unwrap();
        call(&engine, "config.set", json!({ "key": "aiTagging.ompPath", "value": omp.display().to_string() })).unwrap();
        (engine, cfg)
    };
    let (dev_a, cfg_a) = make_device("a");
    let (dev_b, cfg_b) = make_device("b");

    call(&dev_a, "sync.enable", json!({})).unwrap();
    let ticket = call(&dev_a, "sync.pair_ticket", json!({})).unwrap()["ticket"].as_str().unwrap().to_string();
    call(&dev_b, "sync.join", json!({ "ticket": ticket })).unwrap();
    wait_until("both paired", || {
        call(&dev_a, "sync.status", json!({})).unwrap()["devices"].as_array().unwrap().len() == 2
            && call(&dev_b, "sync.status", json!({})).unwrap()["devices"].as_array().unwrap().len() == 2
    });

    let list_of = |engine: &crate::Engine| -> Vec<Value> {
        call(engine, "mail.list", json!({ "limit": 20, "cached": true }))
            .ok()
            .and_then(|v| v["conversations"].as_array().cloned())
            .unwrap_or_default()
    };
    let find = |engine: &crate::Engine, id: &str| -> Value {
        list_of(engine).into_iter().find(|c| c["id"] == json!(id)).unwrap_or(Value::Null)
    };
    wait_until("both load inbox", || list_of(&dev_a).len() == 3 && list_of(&dev_b).len() == 3);

    // Enable tagging (with no automatic tagger device selected) so both devices adopt server tags.
    call(&dev_a, "config.set", json!({ "key": "aiTagging.devicesMode", "value": "selected" })).unwrap();
    call(&dev_a, "config.set", json!({ "key": "aiTagging.devices", "value": "" })).unwrap();
    call(&dev_a, "config.set", json!({ "key": "aiTagging.enabled", "value": "true" })).unwrap();
    wait_until("both adopt initial server tags", || {
        find(&dev_a, "me@gmail.com|i0@x")["category"] == json!("people")
            && find(&dev_a, "me@gmail.com|i0@x")["labels"] == json!(["Work"])
            && find(&dev_b, "me@gmail.com|i0@x")["category"] == json!("people")
            && find(&dev_b, "me@gmail.com|i0@x")["labels"] == json!(["Work"])
            && find(&dev_b, "me@gmail.com|i1@x")["labels"] == json!(["Old"])
            && find(&dev_b, "me@gmail.com|i2@x")["category"] == json!("notification")
    });

    // 1. Server push on A starts failing (offline / throttled / 500 -> PUSH_RETRY).
    //    A makes chained edits on i0 (People/Work -> Notification/Mid -> Invitation/Tax/waiting)
    //    and edits i1 (People/Old -> Newsletter/Digest). B receives them via iroh.
    fail_modify.store(true, Ordering::SeqCst);
    call(
        &dev_a,
        "mail.tag",
        json!({ "ids": ["me@gmail.com|i0@x"], "category": "notification", "labels": ["Mid"] }),
    )
    .unwrap();
    wait_until("B receives intermediate i0 edit via iroh", || {
        find(&dev_b, "me@gmail.com|i0@x")["category"] == json!("notification")
            && find(&dev_b, "me@gmail.com|i0@x")["labels"] == json!(["Mid"])
    });
    call(
        &dev_a,
        "mail.tag",
        json!({ "ids": ["me@gmail.com|i0@x"], "category": "invitation", "labels": ["Tax"], "waiting": true }),
    )
    .unwrap();
    call(
        &dev_a,
        "mail.tag",
        json!({ "ids": ["me@gmail.com|i1@x"], "category": "newsletter", "labels": ["Digest"] }),
    )
    .unwrap();
    wait_until("B receives latest edits via iroh while Gmail stays stale", || {
        find(&dev_b, "me@gmail.com|i0@x")["category"] == json!("invitation")
            && find(&dev_b, "me@gmail.com|i0@x")["labels"] == json!(["Tax"])
            && find(&dev_b, "me@gmail.com|i0@x")["waiting"] == json!(true)
            && find(&dev_b, "me@gmail.com|i1@x")["category"] == json!("newsletter")
            && find(&dev_b, "me@gmail.com|i1@x")["labels"] == json!(["Digest"])
    });
    assert_eq!(gmail.lock().unwrap().names("i0"), BTreeSet::from(["People".into(), "Mailstream/Work".into()]));

    // Wait past PUSH_GRACE (1s in tests) and force B to refresh + run sync_server against stale Gmail.
    std::thread::sleep(Duration::from_millis(1200));
    call(&dev_b, "refresh", json!({})).unwrap();
    call(&dev_a, "refresh", json!({})).unwrap();
    std::thread::sleep(Duration::from_millis(1300));

    // Neither B nor A may revert to stale People/Work or People/Old!
    assert_eq!(find(&dev_b, "me@gmail.com|i0@x")["category"], json!("invitation"));
    assert_eq!(find(&dev_b, "me@gmail.com|i0@x")["labels"], json!(["Tax"]));
    assert_eq!(find(&dev_b, "me@gmail.com|i0@x")["waiting"], json!(true));
    assert_eq!(find(&dev_b, "me@gmail.com|i1@x")["category"], json!("newsletter"));
    assert_eq!(find(&dev_b, "me@gmail.com|i1@x")["labels"], json!(["Digest"]));
    assert_eq!(find(&dev_a, "me@gmail.com|i0@x")["category"], json!("invitation"));
    assert_eq!(find(&dev_a, "me@gmail.com|i0@x")["labels"], json!(["Tax"]));
    assert_eq!(find(&dev_a, "me@gmail.com|i1@x")["category"], json!("newsletter"));

    // 2. Restart Device B while Device A's push is STILL blocked (Gmail still stale).
    //    Persisted `tag_remote_baselines` must continue protecting A's edits after restart.
    dev_b.runtime.block_on(dev_b.core.mail.flush());
    drop(dev_b);
    let dev_b = crate::Engine::start(cfg_b.clone());
    wait_until("restarted B reloads inbox and pairs", || {
        list_of(&dev_b).len() == 3
            && call(&dev_b, "sync.status", json!({})).unwrap()["devices"].as_array().unwrap().len() == 2
    });
    call(&dev_b, "refresh", json!({})).unwrap();
    std::thread::sleep(Duration::from_millis(1300));
    assert_eq!(find(&dev_b, "me@gmail.com|i0@x")["category"], json!("invitation"));
    assert_eq!(find(&dev_b, "me@gmail.com|i0@x")["labels"], json!(["Tax"]));
    assert_eq!(find(&dev_b, "me@gmail.com|i1@x")["category"], json!("newsletter"));
    assert_eq!(find(&dev_a, "me@gmail.com|i0@x")["category"], json!("invitation"));
    assert_eq!(find(&dev_a, "me@gmail.com|i1@x")["category"], json!("newsletter"));

    // 3. Server recovers and Device A restarts (clearing in-memory PUSH_RETRY) and finally pushes.
    //    Device B refreshes, confirms the server matches, and clears `tag_remote_baselines`.
    fail_modify.store(false, Ordering::SeqCst);
    dev_a.runtime.block_on(dev_a.core.mail.flush());
    drop(dev_a);
    let dev_a = crate::Engine::start(cfg_a.clone());
    wait_until("restarted A reloads inbox and pushes delayed edits to Gmail", || {
        let g = gmail.lock().unwrap();
        list_of(&dev_a).len() == 3
            && g.names("i0") == BTreeSet::from(["Invitations".into(), "Waiting on you".into(), "Mailstream/Tax".into()])
            && g.names("i1") == BTreeSet::from(["Newsletters".into(), "Mailstream/Digest".into()])
    });
    call(&dev_b, "refresh", json!({})).unwrap();
    wait_until("B confirms server tags and clears persisted baselines", || {
        dev_b.runtime.block_on(async {
            dev_b.core.mail.flush().await;
            let loaded = crate::cache::MailCache::new(
                cfg_b.support_directory.join("mail.db"),
                cfg_b.cache_directory.clone(),
            )
            .load_tags_full()
            .await;
            !loaded.remote_baselines.contains_key("i0@x") && !loaded.remote_baselines.contains_key("i1@x")
        })
    });

    // 4a. After confirmation, even an exact external revert back to original People/Work on Gmail
    //     web UI is genuinely adopted by B and synced to A.
    {
        let mut g = gmail.lock().unwrap();
        let inv = g.label("Invitations").unwrap();
        let wait = g.label("Waiting on you").unwrap();
        let tax = g.label("Mailstream/Tax").unwrap();
        g.relabel("i0", &["L1", "L2"], &[&inv, &wait, &tax]);
    }
    std::thread::sleep(Duration::from_millis(1200));
    call(&dev_b, "refresh", json!({})).unwrap();
    wait_until("external Gmail web UI revert on i0 adopted by B and synced to A", || {
        find(&dev_b, "me@gmail.com|i0@x")["category"] == json!("people")
            && find(&dev_b, "me@gmail.com|i0@x")["labels"] == json!(["Work"])
            && find(&dev_b, "me@gmail.com|i0@x")["waiting"] == json!(false)
            && find(&dev_a, "me@gmail.com|i0@x")["category"] == json!("people")
            && find(&dev_a, "me@gmail.com|i0@x")["labels"] == json!(["Work"])
    });

    // 4b. External Gmail web UI edit to a third tag BEFORE B ever saw A's push on Gmail:
    //     A edits i2 (Notifications -> Invitation/Trip) and pushes to Gmail; B receives via iroh
    //     (baseline = [Notifications]) without refreshing Gmail. User then edits i2 on Gmail web
    //     UI to Newsletters/Web. Past PUSH_GRACE, B refreshes and adopts Newsletters/Web!
    call(
        &dev_a,
        "mail.tag",
        json!({ "ids": ["me@gmail.com|i2@x"], "category": "invitation", "labels": ["Trip"] }),
    )
    .unwrap();
    wait_until("A pushes i2 to Gmail and B adopts via iroh", || {
        gmail.lock().unwrap().names("i2") == BTreeSet::from(["Invitations".into(), "Mailstream/Trip".into()])
            && find(&dev_b, "me@gmail.com|i2@x")["category"] == json!("invitation")
            && find(&dev_b, "me@gmail.com|i2@x")["labels"] == json!(["Trip"])
    });
    {
        let mut g = gmail.lock().unwrap();
        let inv = g.label("Invitations").unwrap();
        let trip = g.label("Mailstream/Trip").unwrap();
        let news = g.label("Newsletters").unwrap();
        let web_id = format!("L{}", 50 + g.made);
        g.made += 1;
        g.labels.insert(web_id.clone(), "Mailstream/Web".into());
        g.relabel("i2", &[&news, &web_id], &[&inv, &trip]);
    }
    std::thread::sleep(Duration::from_millis(1200));
    call(&dev_b, "refresh", json!({})).unwrap();
    wait_until("external Gmail web edit on i2 adopted by B before seeing Trip and synced to A", || {
        find(&dev_b, "me@gmail.com|i2@x")["category"] == json!("newsletter")
            && find(&dev_b, "me@gmail.com|i2@x")["labels"] == json!(["Web"])
            && find(&dev_a, "me@gmail.com|i2@x")["category"] == json!("newsletter")
            && find(&dev_a, "me@gmail.com|i2@x")["labels"] == json!(["Web"])
    });

    drop((dev_a, dev_b));
    cleanup(&cfg_a);
    cleanup(&cfg_b);
}

/// MS-517: partial tag edits (`--waiting`, `--add-labels`, `--remove-labels`) on non-Inbox
/// conversations that only have server tags on their envelope (not yet stored in `mail.db`)
/// adopt those server tags as the edit base instead of erroring or overwriting with provisional.
#[test]
fn partial_edits_on_server_tagged_non_inbox_conversations_preserve_server_tags() {
    let names = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<BTreeSet<_>>();
    let gmail = Arc::new(Mutex::new(Gmail {
        labels: BTreeMap::from([
            ("Label_1".into(), "Notifications".into()),
            ("Label_2".into(), "Waiting on you".into()),
            ("Label_3".into(), "Mailstream/Finance".into()),
            ("Label_4".into(), "Invitations".into()),
            ("Label_5".into(), "Mailstream/Trip".into()),
            ("Label_6".into(), "People".into()),
            ("Label_7".into(), "Mailstream/Work".into()),
        ]),
        messages: BTreeMap::from([
            ("i0".into(), BTreeSet::from(["INBOX".into()])),
            // Archived, no provisional hint: server has Notifications + Waiting + Finance.
            ("a1".into(), BTreeSet::from(["Label_1".into(), "Label_2".into(), "Label_3".into()])),
            // Archived, WITH CATEGORY_PERSONAL (provisional = People): server has Invitations + Waiting + Trip.
            (
                "a2".into(),
                BTreeSet::from(["CATEGORY_PERSONAL".into(), "Label_4".into(), "Label_2".into(), "Label_5".into()]),
            ),
            // Archived, no provisional hint: server has People + Work.
            ("a3".into(), BTreeSet::from(["Label_6".into(), "Label_7".into()])),
            // Archived, for localOnlyAccounts check: server has Notifications + Finance.
            ("a4".into(), BTreeSet::from(["Label_1".into(), "Label_3".into()])),
        ]),
        history: Vec::new(),
        made: 0,
    }));
    let srv = server(gmail.clone());
    let (engine, config) = engine_for(&srv, &[("me@gmail.com", "google")]);
    let dir = config.support_directory.parent().unwrap().join("omp");
    std::fs::create_dir_all(&dir).unwrap();
    let offline = offline_omp(&dir);
    call(&engine, "config.set", json!({ "key": "aiTagging.enabled", "value": "true" })).unwrap();
    call(&engine, "config.set", json!({ "key": "aiTagging.ompPath", "value": offline.display().to_string() })).unwrap();
    call(&engine, "config.set", json!({ "key": "aiTagging.devicesMode", "value": "selected" })).unwrap();
    call(&engine, "config.set", json!({ "key": "aiTagging.devices", "value": "" })).unwrap();

    wait_until("inbox loaded", || {
        call(&engine, "mail.list", json!({ "limit": 20, "cached": true }))
            .is_ok_and(|listed| listed["conversations"].as_array().unwrap().len() == 1)
    });
    let all_mail = call(&engine, "mail.list", json!({ "mailbox": "all", "limit": 20 })).unwrap();
    let all_ids: BTreeSet<String> = all_mail["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    for id in ["me@gmail.com|a1@x", "me@gmail.com|a2@x", "me@gmail.com|a3@x", "me@gmail.com|a4@x"] {
        assert!(all_ids.contains(id), "missing {id} in {all_ids:?}");
    }

    // 1. Partial --waiting false on a1 (no provisional): adopts Notifications + Finance, clears Waiting.
    let res1 = call(&engine, "mail.tag", json!({ "ids": ["me@gmail.com|a1@x"], "waiting": false })).unwrap();
    assert_eq!(res1["failed"], json!([]));
    assert_eq!(res1["done"][0]["category"], json!("notification"));
    assert_eq!(res1["done"][0]["waiting"], json!(false));
    assert_eq!(res1["done"][0]["labels"], json!(["Finance"]));

    // 2. Partial --add-labels on a2 (has CATEGORY_PERSONAL provisional = people): must NOT overwrite
    //    server category Invitations or drop Trip.
    let res2 = call(&engine, "mail.tag", json!({ "ids": ["me@gmail.com|a2@x"], "add-labels": ["Urgent"] })).unwrap();
    assert_eq!(res2["failed"], json!([]));
    assert_eq!(res2["done"][0]["category"], json!("invitation"));
    assert_eq!(res2["done"][0]["waiting"], json!(true));
    assert_eq!(res2["done"][0]["labels"], json!(["Urgent", "Trip"]));

    // 3. Partial --remove-labels on a3 (no provisional): adopts People + Work, removes Work;
    //    undo restores People + Work.
    let res3 = call(&engine, "mail.tag", json!({ "ids": ["me@gmail.com|a3@x"], "remove-labels": ["Work"] })).unwrap();
    assert_eq!(res3["failed"], json!([]));
    assert_eq!(res3["done"][0]["category"], json!("people"));
    assert_eq!(res3["done"][0]["waiting"], json!(false));
    assert_eq!(res3["done"][0]["labels"], json!([]));

    wait_until("partial edits pushed to Gmail", || {
        let g = gmail.lock().unwrap();
        g.names("a1") == names(&["Notifications", "Mailstream/Finance"])
            && g.names("a2") == names(&["Invitations", "Waiting on you", "Mailstream/Urgent", "Mailstream/Trip"])
            && g.names("a3") == names(&["People"])
    });

    let step = res3["undo"].as_i64().expect("undo step for a3");
    call(&engine, "mail.undo", json!({ "step": step })).unwrap();
    let after_undo = call(&engine, "mail.list", json!({ "mailbox": "all", "limit": 20 })).unwrap();
    let a3 = after_undo["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == json!("me@gmail.com|a3@x"))
        .expect("a3 in all mail");
    assert_eq!(a3["category"], json!("people"));
    assert_eq!(a3["labels"], json!(["Work"]));

    // 4. When account is in aiTagging.localOnlyAccounts, server tags are NOT adopted as edit base.
    call(&engine, "config.set", json!({ "key": "aiTagging.localOnlyAccounts", "value": "me@gmail.com" })).unwrap();
    let res4 = call(&engine, "mail.tag", json!({ "ids": ["me@gmail.com|a4@x"], "waiting": true })).unwrap();
    assert_eq!(res4["done"], json!([]));
    assert_eq!(res4["failed"].as_array().unwrap().len(), 1);
    assert!(res4["failed"][0]["message"].as_str().unwrap().contains("has no AI tag yet"));

    drop(engine);
    cleanup(&config);
}

