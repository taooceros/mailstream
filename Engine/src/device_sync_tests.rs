//! End-to-end tests of `device_sync` bridging `PeerSync` and `settings.json` across full
//! `Engine` instances on the loopback interface (MS-360).
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use iroh::address_lookup::MemoryLookup;
use serde_json::{Value, json};

use crate::keychain::Keychain;
use crate::mail_tests::{GmailCounters, gmail_server};
use crate::oauth::OAuthClient;
use crate::peer_sync::{Network, PeerSync};
use crate::testkit::{TestConfig, call, config, mail_account, sign_in_all};
use crate::{Engine, OAuthConfig, run_settings_command};

fn sync_config(lookup: &MemoryLookup) -> TestConfig {
    let mut cfg = config(OAuthConfig::default());
    cfg.device_sync = Some(Network::Loopback(lookup.clone()));
    cfg
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(30), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn setting_value(engine: &Engine, key: &str) -> Value {
    call(engine, "config.get", json!({ "key": key })).unwrap()["value"].clone()
}

#[test]
fn paired_engines_sync_whitelisted_settings_and_remote_content() {
    let lookup = MemoryLookup::new();
    let cfg_a = sync_config(&lookup);
    let counters = Arc::new(GmailCounters {
        tokens: AtomicUsize::new(0),
        labels: AtomicUsize::new(0),
        listings: AtomicUsize::new(0),
    });
    let server = gmail_server(counters);
    let mut cfg_b = crate::testkit::server_config(&server);
    cfg_b.device_sync = Some(Network::Loopback(lookup.clone()));
    sign_in_all(&cfg_b, &[mail_account("me@gmail.com", "google")]);

    // Pre-existing machine-local settings on both engines must never be overwritten.
    run_settings_command(&cfg_a.support_directory, "config.set", json!({ "key": "gpui.listWidth", "value": "350" }).as_object().unwrap()).unwrap();
    run_settings_command(&cfg_a.support_directory, "config.set", json!({ "key": "sync.pollSeconds", "value": "120" }).as_object().unwrap()).unwrap();
    run_settings_command(&cfg_b.support_directory, "config.set", json!({ "key": "gpui.listWidth", "value": "520" }).as_object().unwrap()).unwrap();
    run_settings_command(&cfg_b.support_directory, "config.set", json!({ "key": "aiTagging.model", "value": "big" }).as_object().unwrap()).unwrap();

    let engine_a = Engine::start(cfg_a.clone());
    let engine_b = Engine::start(cfg_b.clone());

    let (b_tx, b_events) = mpsc::channel();
    engine_b.subscribe(move |event| {
        let _ = b_tx.send(event);
    });

    // Wait for B to load its inbox so we can test `mail.remote_content` on alerts@x.com.
    until("B to load mailboxes", || {
        call(&engine_b, "mailboxes", json!({})).unwrap()["me@gmail.com"]
            .as_array()
            .is_some_and(|boxes| !boxes.is_empty())
    });
    let listing = call(&engine_b, "mail.list", json!({ "limit": 10 })).unwrap();
    let alert_id = listing["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["subject"] == "Security alert")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (allowed, untrusted) = engine_b.remote_content(&alert_id).unwrap();
    assert!(!allowed);
    assert_eq!(untrusted.len(), 1);
    assert_eq!(untrusted[0].normalized_email(), "alerts@x.com");

    // Before pairing, both report available = true, enabled = false.
    let status_a = call(&engine_a, "sync.status", json!({})).unwrap();
    assert_eq!((status_a["available"].clone(), status_a["enabled"].clone()), (json!(true), json!(false)));

    // A enables sync and generates a pairing ticket; B joins with it.
    let enabled_a = call(&engine_a, "sync.enable", json!({})).unwrap();
    assert_eq!(enabled_a["enabled"], json!(true));
    let ticket = call(&engine_a, "sync.pair_ticket", json!({}))
        .unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_string();
    let joined_b = call(&engine_b, "sync.join", json!({ "ticket": ticket })).unwrap();
    assert_eq!(joined_b["enabled"], json!(true));
    assert_eq!(joined_b["namespace"], enabled_a["namespace"]);

    until("both engines to see 2 devices", || {
        let a_devs = call(&engine_a, "sync.status", json!({})).unwrap()["devices"].as_array().unwrap().len();
        let b_devs = call(&engine_b, "sync.status", json!({})).unwrap()["devices"].as_array().unwrap().len();
        a_devs == 2 && b_devs == 2
    });
    while b_events.try_recv().is_ok() {}

    // A trusts alerts@x.com and changes whitelisted settings; B applies them and allows remote content.
    call(&engine_a, "config.add", json!({ "key": "remoteContent.trustedSenders", "values": ["alerts@x.com"] })).unwrap();
    call(&engine_a, "config.set", json!({ "key": "autoRead.enabled", "value": "true" })).unwrap();
    call(&engine_a, "config.set", json!({ "key": "autoRead.days", "value": "7" })).unwrap();
    call(&engine_a, "config.set", json!({ "key": "aiTagging.enabled", "value": "false" })).unwrap();
    call(&engine_a, "config.set", json!({ "key": "aiTagging.devicesMode", "value": "selected" })).unwrap();
    call(&engine_a, "config.add", json!({ "key": "aiTagging.devices", "values": ["dev-alpha", "dev-beta"] })).unwrap();
    call(&engine_a, "config.add", json!({ "key": "aiTagging.localOnlyAccounts", "values": ["me@gmail.com"] })).unwrap();

    until("B to receive all whitelisted settings from A", || {
        setting_value(&engine_b, "remoteContent.trustedSenders") == json!(["alerts@x.com"])
            && setting_value(&engine_b, "autoRead.enabled") == json!(true)
            && setting_value(&engine_b, "autoRead.days") == json!(7)
            && setting_value(&engine_b, "aiTagging.enabled") == json!(false)
            && setting_value(&engine_b, "aiTagging.devicesMode") == json!("selected")
            && setting_value(&engine_b, "aiTagging.devices") == json!(["dev-alpha", "dev-beta"])
            && setting_value(&engine_b, "aiTagging.localOnlyAccounts") == json!(["me@gmail.com"])
    });
    let mut saw_settings_event = false;
    while let Ok(event) = b_events.try_recv() {
        if event == "settings" {
            saw_settings_event = true;
        }
    }
    assert!(saw_settings_event, "B should emit \"settings\" when remote updates land");

    let (allowed, untrusted) = engine_b.remote_content(&alert_id).unwrap();
    assert!(allowed, "trusted sender from A must allow remote content on B");
    assert!(untrusted.is_empty());

    // Machine-local settings stayed independent on both sides.
    assert_eq!(setting_value(&engine_a, "gpui.listWidth"), json!(350));
    assert_eq!(setting_value(&engine_a, "sync.pollSeconds"), json!(120));
    assert_eq!(setting_value(&engine_a, "aiTagging.model"), json!("smol"));
    assert_eq!(setting_value(&engine_b, "gpui.listWidth"), json!(520));
    assert_eq!(setting_value(&engine_b, "sync.pollSeconds"), json!(90));
    assert_eq!(setting_value(&engine_b, "aiTagging.model"), json!("big"));

    // A untrusts alerts@x.com; B removes it and blocks remote content again.
    call(&engine_a, "config.remove", json!({ "key": "remoteContent.trustedSenders", "values": ["alerts@x.com"] })).unwrap();
    until("B to remove alerts@x.com", || {
        setting_value(&engine_b, "remoteContent.trustedSenders") == json!([])
    });
    let (allowed, _) = engine_b.remote_content(&alert_id).unwrap();
    assert!(!allowed);

    // Direct edit to B's settings.json (like `mailstream config` / editor) propagates to A.
    let mut raw_b: Value = serde_json::from_str(&std::fs::read_to_string(cfg_b.support_directory.join("settings.json")).unwrap()).unwrap();
    raw_b["autoRead.days"] = json!(14);
    std::fs::write(cfg_b.support_directory.join("settings.json"), serde_json::to_string_pretty(&raw_b).unwrap()).unwrap();
    until("A to pick up B's settings.json edit", || {
        setting_value(&engine_a, "autoRead.days") == json!(14)
    });

    // Disable (pause) on B stops sync until re-enabled.
    let disabled = call(&engine_b, "sync.disable", json!({})).unwrap();
    assert_eq!((disabled["paused"].clone(), disabled["enabled"].clone()), (json!(true), json!(false)));
    call(&engine_a, "config.add", json!({ "key": "remoteContent.trustedSenders", "values": ["carol@x.com"] })).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(setting_value(&engine_b, "remoteContent.trustedSenders"), json!([]));

    call(&engine_b, "sync.enable", json!({})).unwrap();
    call(&engine_b, "sync.now", json!({})).unwrap();
    until("B to sync carol@x.com after resume", || {
        setting_value(&engine_b, "remoteContent.trustedSenders") == json!(["carol@x.com"])
    });

    // Reset requires confirmation and isolates into a new namespace while keeping carried settings.
    let confirm_err = call(&engine_b, "sync.reset", json!({})).unwrap_err();
    assert_eq!(confirm_err.code, "confirm");
    let reset_b = call(&engine_b, "sync.reset", json!({ "yes": true })).unwrap();
    assert_ne!(reset_b["namespace"], enabled_a["namespace"]);
    assert_eq!(setting_value(&engine_b, "remoteContent.trustedSenders"), json!(["carol@x.com"]));
    call(&engine_a, "config.add", json!({ "key": "remoteContent.trustedSenders", "values": ["dan@x.com"] })).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(setting_value(&engine_b, "remoteContent.trustedSenders"), json!(["carol@x.com"]));

    drop(engine_b);
    drop(engine_a);
}

#[test]
fn second_engine_on_same_folder_reports_busy_and_recovers_after_first_drops() {
    let lookup = MemoryLookup::new();
    let cfg = sync_config(&lookup);
    let first = Engine::start(cfg.clone());
    let enabled = call(&first, "sync.enable", json!({})).unwrap();
    assert_eq!(enabled["enabled"], json!(true));

    let second = Engine::start(cfg.clone());
    let status = call(&second, "sync.status", json!({})).unwrap();
    assert_eq!(status["available"], json!(false));
    let err = call(&second, "sync.enable", json!({})).unwrap_err();
    assert_eq!(err.code, "busy");

    // Once first drops and releases `peer-sync/lock`, second can take over.
    drop(first);
    let recovered = call(&second, "sync.enable", json!({})).unwrap();
    assert_eq!((recovered["available"].clone(), recovered["enabled"].clone()), (json!(true), json!(true)));
    drop(second);
}

#[test]
fn sync_stays_closed_without_a_group_and_while_paused() {
    let lookup = MemoryLookup::new();
    let cfg = sync_config(&lookup);
    let folder = cfg.support_directory.join("peer-sync");

    // Never enabled or paired: no endpoint is bound, so no relay is reached (MS-370).
    let engine = Engine::start(cfg.clone());
    std::thread::sleep(Duration::from_millis(300));
    let idle = call(&engine, "sync.status", json!({})).unwrap();
    assert_eq!(
        (idle["available"].clone(), idle["enabled"].clone(), idle["endpointId"].clone()),
        (json!(true), json!(false), Value::Null)
    );
    assert!(!folder.exists(), "sync.status must not open device sync");
    assert_eq!(call(&engine, "sync.now", json!({})).unwrap_err().code, "no_group");
    assert_eq!(call(&engine, "sync.pair_ticket", json!({})).unwrap_err().code, "no_group");
    let disabled = call(&engine, "sync.disable", json!({})).unwrap();
    assert_eq!((disabled["available"].clone(), disabled["enabled"].clone()), (json!(true), json!(false)));
    assert!(!folder.exists(), "commands without a group must not open device sync");

    // Enabling opens it; pausing closes it again and releases `peer-sync/lock`.
    let enabled = call(&engine, "sync.enable", json!({})).unwrap();
    assert_eq!(enabled["enabled"], json!(true));
    assert!(PeerSync::busy(&cfg.support_directory));
    let paused = call(&engine, "sync.disable", json!({})).unwrap();
    assert_eq!(
        (paused["available"].clone(), paused["paused"].clone(), paused["endpointId"].clone()),
        (json!(true), json!(true), enabled["endpointId"].clone())
    );
    assert!(!PeerSync::busy(&cfg.support_directory), "pausing must close device sync");
    drop(engine);

    // A paused device stays closed across a restart until enabled.
    let engine = Engine::start(cfg.clone());
    std::thread::sleep(Duration::from_millis(300));
    let status = call(&engine, "sync.status", json!({})).unwrap();
    assert_eq!((status["available"].clone(), status["paused"].clone()), (json!(true), json!(true)));
    assert_eq!(status["namespace"], enabled["namespace"]);
    assert!(!PeerSync::busy(&cfg.support_directory), "a paused device must not open device sync");
    assert_eq!(call(&engine, "sync.now", json!({})).unwrap_err().code, "paused");
    let resumed = call(&engine, "sync.enable", json!({})).unwrap();
    assert_eq!((resumed["enabled"].clone(), resumed["namespace"].clone()), (json!(true), enabled["namespace"].clone()));
    drop(engine);
}

#[test]
fn offline_cli_edit_syncs_after_restart() {
    let lookup = MemoryLookup::new();
    let cfg_a = sync_config(&lookup);
    let cfg_b = sync_config(&lookup);

    let engine_a = Engine::start(cfg_a.clone());
    let engine_b = Engine::start(cfg_b.clone());
    call(&engine_a, "sync.enable", json!({})).unwrap();
    let ticket = call(&engine_a, "sync.pair_ticket", json!({}))
        .unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_string();
    call(&engine_b, "sync.join", json!({ "ticket": ticket })).unwrap();

    call(&engine_a, "config.add", json!({ "key": "remoteContent.trustedSenders", "values": ["alice@x.com"] })).unwrap();
    until("B to receive alice@x.com", || {
        setting_value(&engine_b, "remoteContent.trustedSenders") == json!(["alice@x.com"])
    });

    // Stop A and edit its settings.json offline (as `mailstream config` does).
    drop(engine_a);
    run_settings_command(
        &cfg_a.support_directory,
        "config.remove",
        json!({ "key": "remoteContent.trustedSenders", "values": ["alice@x.com"] }).as_object().unwrap(),
    )
    .unwrap();
    run_settings_command(
        &cfg_a.support_directory,
        "config.add",
        json!({ "key": "remoteContent.trustedSenders", "values": ["bob@x.com"] }).as_object().unwrap(),
    )
    .unwrap();

    // Restart A: persisted bridged.json lets it detect the offline removal + addition and push both.
    let engine_a2 = Engine::start(cfg_a.clone());
    until("B to converge to bob@x.com without alice@x.com", || {
        setting_value(&engine_b, "remoteContent.trustedSenders") == json!(["bob@x.com"])
    });

    drop(engine_a2);
    drop(engine_b);
}

#[test]
fn joining_device_merges_its_settings_and_the_group_wins_conflicts() {
    let lookup = MemoryLookup::new();
    let cfg_a = sync_config(&lookup);
    let cfg_b = sync_config(&lookup);

    let engine_a = Engine::start(cfg_a.clone());
    let engine_b = Engine::start(cfg_b.clone());

    // A's group: autoRead.days 7, aiTagging off, alice trusted, carol trusted and then untrusted.
    call(&engine_a, "sync.enable", json!({})).unwrap();
    call(&engine_a, "config.set", json!({ "key": "autoRead.days", "value": "7" })).unwrap();
    call(&engine_a, "config.set", json!({ "key": "aiTagging.enabled", "value": "false" })).unwrap();
    call(&engine_a, "config.add", json!({ "key": "remoteContent.trustedSenders", "values": ["alice@x.com", "carol@x.com"] }))
        .unwrap();
    let bridged_carol = || {
        let data = std::fs::read(cfg_a.support_directory.join("peer-sync/bridged.json")).unwrap_or_default();
        serde_json::from_slice::<Value>(&data).ok().map(|bridged| bridged["trusted"]["carol@x.com"].clone())
    };
    until("A to trust carol@x.com in its group", || bridged_carol() == Some(json!(true)));
    call(&engine_a, "config.remove", json!({ "key": "remoteContent.trustedSenders", "values": ["carol@x.com"] })).unwrap();
    until("A to untrust carol@x.com in its group", || bridged_carol() == Some(json!(false)));

    // B, in no group yet, set its own: autoRead.days 14 (conflicts with the group), autoRead on
    // (only B), bob trusted (only B) and carol trusted (the group untrusted her).
    call(&engine_b, "config.set", json!({ "key": "autoRead.days", "value": "14" })).unwrap();
    call(&engine_b, "config.set", json!({ "key": "autoRead.enabled", "value": "true" })).unwrap();
    call(&engine_b, "config.add", json!({ "key": "remoteContent.trustedSenders", "values": ["bob@x.com", "carol@x.com"] }))
        .unwrap();

    let ticket = call(&engine_a, "sync.pair_ticket", json!({}))
        .unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_string();
    call(&engine_b, "sync.join", json!({ "ticket": ticket })).unwrap();

    let merged_trusted = json!(["alice@x.com", "bob@x.com"]);
    until("both engines to hold the merged settings", || {
        // The group's values never give way to the joining device's.
        assert_eq!(setting_value(&engine_a, "autoRead.days"), json!(7));
        assert_eq!(setting_value(&engine_a, "aiTagging.enabled"), json!(false));
        assert!(
            !setting_value(&engine_a, "remoteContent.trustedSenders")
                .as_array()
                .unwrap()
                .contains(&json!("carol@x.com"))
        );
        [&engine_a, &engine_b].iter().all(|engine| {
            setting_value(engine, "autoRead.days") == json!(7)
                && setting_value(engine, "autoRead.enabled") == json!(true)
                && setting_value(engine, "aiTagging.enabled") == json!(false)
                && setting_value(engine, "remoteContent.trustedSenders") == merged_trusted
        })
    });

    // After the merge, B's own edits are newer than the group's again.
    call(&engine_b, "config.set", json!({ "key": "autoRead.days", "value": "21" })).unwrap();
    call(&engine_b, "config.add", json!({ "key": "remoteContent.trustedSenders", "values": ["carol@x.com"] }))
        .unwrap();
    until("A to take B's edits after the merge", || {
        setting_value(&engine_a, "autoRead.days") == json!(21)
            && setting_value(&engine_a, "remoteContent.trustedSenders")
                == json!(["alice@x.com", "bob@x.com", "carol@x.com"])
    });

    drop(engine_b);
    drop(engine_a);
}

#[test]
fn invalid_synced_keys_in_settings_file_do_not_wipe_group_or_local_edit() {
    let lookup = MemoryLookup::new();
    let cfg_a = sync_config(&lookup);
    let cfg_b = sync_config(&lookup);

    let engine_a = Engine::start(cfg_a.clone());
    let engine_b = Engine::start(cfg_b.clone());
    let (a_tx, a_events) = mpsc::channel();
    engine_a.subscribe(move |event| {
        let _ = a_tx.send(event);
    });

    call(&engine_a, "sync.enable", json!({})).unwrap();
    let ticket = call(&engine_a, "sync.pair_ticket", json!({}))
        .unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_string();
    call(&engine_b, "sync.join", json!({ "ticket": ticket })).unwrap();

    call(
        &engine_a,
        "config.add",
        json!({ "key": "remoteContent.trustedSenders", "values": ["alice@x.com", "bob@x.com"] }),
    )
    .unwrap();
    call(&engine_a, "config.set", json!({ "key": "autoRead.days", "value": "7" })).unwrap();
    until("B to receive initial trustedSenders and autoRead.days", || {
        setting_value(&engine_b, "remoteContent.trustedSenders") == json!(["alice@x.com", "bob@x.com"])
            && setting_value(&engine_b, "autoRead.days") == json!(7)
    });
    while a_events.try_recv().is_ok() {}

    // Hand-edit A's settings.json with one malformed address, an out-of-range autoRead.days,
    // and a valid change to aiTagging.enabled (MS-368).
    let path_a = cfg_a.support_directory.join("settings.json");
    std::fs::write(
        &path_a,
        serde_json::to_string_pretty(&json!({
            "remoteContent.trustedSenders": ["alice@x.com", "bob@x.com", "missing-at-sign"],
            "autoRead.days": 999,
            "aiTagging.enabled": false,
        }))
        .unwrap(),
    )
    .unwrap();

    // Valid keys still bridge, proving A ran reconcile; invalid keys report a problem and sit out.
    until("B to receive aiTagging.enabled and A to report the invalid settings", || {
        setting_value(&engine_b, "aiTagging.enabled") == json!(false)
            && call(&engine_a, "sync.status", json!({})).unwrap()["problem"].is_string()
    });
    let problem = call(&engine_a, "sync.status", json!({})).unwrap()["problem"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(problem.contains("remoteContent.trustedSenders"), "unexpected problem: {problem}");
    assert!(problem.contains("autoRead.days"), "unexpected problem: {problem}");
    let mut saw_device_sync_event = false;
    while let Ok(event) = a_events.try_recv() {
        if event == "deviceSync" {
            saw_device_sync_event = true;
        }
    }
    assert!(saw_device_sync_event, "A should emit \"deviceSync\" when problem appears");

    // B must NOT lose its trusted senders or reset autoRead.days to default 3.
    assert_eq!(setting_value(&engine_b, "remoteContent.trustedSenders"), json!(["alice@x.com", "bob@x.com"]));
    assert_eq!(setting_value(&engine_b, "autoRead.days"), json!(7));

    // Remote edits from B arrive while A's file still has invalid keys: valid keys apply on A,
    // while A's raw invalid entries stay untouched rather than being overwritten.
    call(&engine_b, "config.remove", json!({ "key": "remoteContent.trustedSenders", "values": ["alice@x.com"] }))
        .unwrap();
    call(&engine_b, "config.add", json!({ "key": "remoteContent.trustedSenders", "values": ["carol@x.com"] }))
        .unwrap();
    call(&engine_b, "config.set", json!({ "key": "autoRead.days", "value": "14" })).unwrap();
    call(&engine_b, "config.set", json!({ "key": "autoRead.enabled", "value": "true" })).unwrap();
    until("A to apply valid remote autoRead.enabled", || {
        setting_value(&engine_a, "autoRead.enabled") == json!(true)
    });
    let raw_mid: Value = serde_json::from_str(&std::fs::read_to_string(&path_a).unwrap()).unwrap();
    assert_eq!(
        raw_mid["remoteContent.trustedSenders"],
        json!(["alice@x.com", "bob@x.com", "missing-at-sign"])
    );
    assert_eq!(raw_mid["autoRead.days"], json!(999));
    assert_eq!(setting_value(&engine_b, "remoteContent.trustedSenders"), json!(["bob@x.com", "carol@x.com"]));
    assert_eq!(setting_value(&engine_b, "autoRead.days"), json!(14));

    // Fix A's file: repair the mistyped address to dave@x.com and set autoRead.days to 30.
    // Kept baseline entries (alice, bob) let B's tombstone for alice and addition of carol merge
    // cleanly with A's new dave@x.com, and A's new 30 overrides B's 14.
    while a_events.try_recv().is_ok() {}
    let mut raw_fixed = raw_mid;
    raw_fixed["remoteContent.trustedSenders"] = json!(["alice@x.com", "bob@x.com", "dave@x.com"]);
    raw_fixed["autoRead.days"] = json!(30);
    std::fs::write(&path_a, serde_json::to_string_pretty(&raw_fixed).unwrap()).unwrap();

    until("both engines to converge after settings.json is fixed", || {
        let expected = json!(["bob@x.com", "carol@x.com", "dave@x.com"]);
        setting_value(&engine_a, "remoteContent.trustedSenders") == expected
            && setting_value(&engine_b, "remoteContent.trustedSenders") == expected
            && setting_value(&engine_a, "autoRead.days") == json!(30)
            && setting_value(&engine_b, "autoRead.days") == json!(30)
            && call(&engine_a, "sync.status", json!({})).unwrap()["problem"].is_null()
    });
    let mut saw_clear_event = false;
    while let Ok(event) = a_events.try_recv() {
        if event == "deviceSync" {
            saw_clear_event = true;
        }
    }
    assert!(saw_clear_event, "A should emit \"deviceSync\" when problem clears");

    drop(engine_b);
    drop(engine_a);
}

/// Every file under `directory` whose bytes contain `needle`.
fn files_containing(directory: &std::path::Path, needle: &[u8]) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(directory) else { return found };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_containing(&path, needle));
        } else if std::fs::read(&path).is_ok_and(|data| data.windows(needle.len()).any(|window| window == needle)) {
            found.push(path);
        }
    }
    found
}

fn account_ids(engine: &Engine) -> Vec<String> {
    call(engine, "accounts.list", json!({})).unwrap().as_array().unwrap().iter().map(|a| a["id"].as_str().unwrap().to_string()).collect()
}

/// MS-376: a device that joins gets the group's accounts and their refresh tokens without
/// signing in; the tokens cross only sealed to its own key; renames and removals follow.
#[test]
fn joining_device_gets_accounts_with_tokens_sealed_to_it() {
    let lookup = MemoryLookup::new();
    let cfg_a = sync_config(&lookup);
    let cfg_b = sync_config(&lookup);
    sign_in_all(&cfg_a, &[mail_account("me@gmail.com", "google")]);
    let keychain = |cfg: &TestConfig| Keychain::new(cfg.keychain_service.clone(), cfg.keychain_directory.clone());
    let mut sign_ins = keychain(&cfg_a).load().unwrap();
    let client = OAuthClient { id: "client".into(), secret: Some("secret".into()) };
    sign_ins.last_clients.insert("google".into(), client.clone());
    keychain(&cfg_a).store(&sign_ins).unwrap();

    let engine_a = Engine::start(cfg_a.clone());
    let engine_b = Engine::start(cfg_b.clone());
    assert!(account_ids(&engine_b).is_empty());

    call(&engine_a, "sync.enable", json!({})).unwrap();
    let ticket = call(&engine_a, "sync.pair_ticket", json!({})).unwrap()["ticket"].as_str().unwrap().to_string();
    call(&engine_b, "sync.join", json!({ "ticket": ticket })).unwrap();

    until("B to get A's account", || account_ids(&engine_b) == ["me@gmail.com"]);
    let received = keychain(&cfg_b).load().unwrap();
    assert_eq!(received.refresh_tokens["me@gmail.com"], "rt-me@gmail.com");
    assert_eq!(received.clients["me@gmail.com"], client);
    assert_eq!(received.last_clients["google"], client);
    let record = &call(&engine_b, "accounts.list", json!({})).unwrap()[0];
    assert_eq!((record["provider"].as_str(), record["services"][0].as_str()), (Some("google"), Some("mail")));

    // Neither device's group store, blobs or bridge files hold the token or the client secret.
    for cfg in [&cfg_a, &cfg_b] {
        let folder = cfg.support_directory.join("peer-sync");
        assert!(files_containing(&folder, b"rt-me@gmail.com").is_empty(), "{:?}", files_containing(&folder, b"rt-me@gmail.com"));
        assert!(files_containing(&folder, b"\"secret\"").is_empty());
        // The account record itself is in the group.
        assert!(!files_containing(&folder, b"me@gmail.com").is_empty());
    }

    // A rename follows; then a removal signs B out and deletes its saved token.
    call(&engine_a, "accounts.rename", json!({ "account": "me@gmail.com", "label": "Work" })).unwrap();
    until("B to take the new label", || {
        call(&engine_b, "accounts.list", json!({})).unwrap()[0]["label"] == json!("Work")
    });
    call(&engine_a, "accounts.remove", json!({ "account": "me@gmail.com", "yes": true })).unwrap();
    until("B to sign out of the removed account", || account_ids(&engine_b).is_empty());
    until("B to delete the token", || !keychain(&cfg_b).load().unwrap().refresh_tokens.contains_key("me@gmail.com"));

    drop(engine_b);
    drop(engine_a);
}

/// MS-524: a refresh token one device got anew, from a refresh that rotated it or from signing
/// in again (`accounts.reauth`), reaches the other devices of the group.
#[test]
fn new_refresh_tokens_reach_the_other_devices() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::testkit::{FakeServer, Reply};

    let id_token = format!(
        "e30.{}.sig",
        base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, br#"{"email":"me@outlook.com"}"#)
    );
    let rotate = Arc::new(AtomicBool::new(false));
    let rotating = rotate.clone();
    // A's token endpoint: refreshes expire at once, so each token asked for refreshes.
    let server = FakeServer::start(move |request| {
        if request.form().get("grant_type").map(String::as_str) == Some("authorization_code") {
            Reply::json(json!({
                "access_token": "at", "expires_in": 3599, "refresh_token": "rt-again",
                "scope": "openid Mail.ReadWrite", "id_token": id_token,
            }))
        } else if rotating.load(Ordering::SeqCst) {
            Reply::json(json!({ "access_token": "at", "expires_in": 0, "refresh_token": "rt-rotated" }))
        } else {
            Reply::json(json!({ "access_token": "at", "expires_in": 0 }))
        }
    });
    // B's never rotates: B's token changes only as A sends it.
    let server_b = FakeServer::start(|_| Reply::json(json!({ "access_token": "at", "expires_in": 3599 })));
    let lookup = MemoryLookup::new();
    let port = crate::testkit::free_port();
    let mut cfg_a = config(OAuthConfig {
        redirect_port: port,
        token_endpoint: Some(format!("{}/token", server.base)),
        sign_in_timeout: Duration::from_secs(10),
        open_url: crate::testkit::redirecting_browser(port, "code=c"),
    });
    cfg_a.device_sync = Some(Network::Loopback(lookup.clone()));
    let mut cfg_b = config(OAuthConfig { token_endpoint: Some(format!("{}/token", server_b.base)), ..OAuthConfig::default() });
    cfg_b.device_sync = Some(Network::Loopback(lookup.clone()));
    sign_in_all(&cfg_a, &[mail_account("me@outlook.com", "microsoft")]);
    let token = |cfg: &TestConfig| {
        Keychain::new(cfg.keychain_service.clone(), cfg.keychain_directory.clone())
            .load()
            .unwrap()
            .refresh_tokens
            .get("me@outlook.com")
            .cloned()
    };

    let engine_a = Engine::start(cfg_a.clone());
    let engine_b = Engine::start(cfg_b.clone());
    call(&engine_a, "sync.enable", json!({})).unwrap();
    let ticket = call(&engine_a, "sync.pair_ticket", json!({})).unwrap()["ticket"].as_str().unwrap().to_string();
    call(&engine_b, "sync.join", json!({ "ticket": ticket })).unwrap();
    until("B to get A's token", || token(&cfg_b).as_deref() == Some("rt-me@outlook.com"));

    // A refresh on A hands back a new refresh token.
    rotate.store(true, Ordering::SeqCst);
    engine_a.runtime.block_on(engine_a.core.tokens.token("me@outlook.com")).unwrap();
    assert_eq!(token(&cfg_a).as_deref(), Some("rt-rotated"));
    until("B to get the token A's refresh rotated", || token(&cfg_b).as_deref() == Some("rt-rotated"));

    rotate.store(false, Ordering::SeqCst);
    call(&engine_a, "accounts.reauth", json!({ "account": "me@outlook.com" })).unwrap();
    assert_eq!(token(&cfg_a).as_deref(), Some("rt-again"));
    until("B to get the token A signed in again with", || token(&cfg_b).as_deref() == Some("rt-again"));

    drop(engine_b);
    drop(engine_a);
}

/// MS-396: `sync.remove` takes a device out of the status, withdraws the sign-ins sealed to it
/// and seals it no new ones, and the group's changes stop reaching it while the other devices
/// keep syncing.
#[test]
fn removing_a_device_withdraws_its_sign_ins_and_stops_its_sync() {
    let lookup = MemoryLookup::new();
    let (cfg_a, cfg_b, cfg_c) = (sync_config(&lookup), sync_config(&lookup), sync_config(&lookup));
    sign_in_all(&cfg_a, &[mail_account("me@gmail.com", "google")]);
    let engine_a = Engine::start(cfg_a.clone());
    let engine_b = Engine::start(cfg_b.clone());
    let engine_c = Engine::start(cfg_c.clone());
    call(&engine_a, "sync.enable", json!({})).unwrap();
    for (engine, cfg) in [(&engine_b, &cfg_b), (&engine_c, &cfg_c)] {
        let ticket = call(&engine_a, "sync.pair_ticket", json!({})).unwrap()["ticket"].as_str().unwrap().to_string();
        call(engine, "sync.join", json!({ "ticket": ticket })).unwrap();
        until("the device to get A's account", || account_ids(engine) == ["me@gmail.com"]);
        until("the device to get A's sealed token", || {
            crate::keychain::Keychain::new(cfg.keychain_service.clone(), cfg.keychain_directory.clone())
                .load()
                .unwrap()
                .refresh_tokens
                .contains_key("me@gmail.com")
        });
    }
    let id = |engine: &Engine| call(engine, "sync.status", json!({})).unwrap()["endpointId"].as_str().unwrap().to_string();
    let (id_b, id_c) = (id(&engine_b), id(&engine_c));
    let listed = |engine: &Engine| -> Vec<String> {
        let status = call(engine, "sync.status", json!({})).unwrap();
        status["devices"].as_array().unwrap().iter().map(|device| device["id"].as_str().unwrap().to_string()).collect()
    };
    until("A to list all three devices", || listed(&engine_a).len() == 3);

    let unknown = call(&engine_a, "sync.remove", json!({ "device": "nobody" })).unwrap_err();
    assert!(unknown.message.contains("No device"), "{}", unknown.message);
    let status = call(&engine_a, "sync.remove", json!({ "device": id_c })).unwrap();
    let devices: Vec<&str> = status["devices"].as_array().unwrap().iter().map(|device| device["id"].as_str().unwrap()).collect();
    assert!(devices.contains(&id_b.as_str()) && !devices.contains(&id_c.as_str()), "{devices:?}");
    until("B to stop listing C", || !listed(&engine_b).contains(&id_c));

    // A's next change reaches B, not C.
    call(&engine_a, "config.set", json!({ "key": "autoRead.days", "value": "9" })).unwrap();
    until("B to take A's change", || setting_value(&engine_b, "autoRead.days") == json!(9));
    call(&engine_c, "sync.now", json!({})).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    assert_ne!(setting_value(&engine_c, "autoRead.days"), json!(9), "C got a change made after its removal");

    // In A's replica, the sign-in sealed to C is withdrawn; B's stays.
    drop(engine_c);
    drop(engine_b);
    drop(engine_a);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let sync = PeerSync::open_on(&cfg_a.support_directory, Network::Loopback(lookup.clone())).await.unwrap();
        let snapshot = sync.snapshot().await.unwrap();
        assert_eq!(snapshot.credentials[&format!("{id_c}/me@gmail.com")].sealed, None, "C's sign-in wasn't withdrawn");
        assert!(snapshot.credentials[&format!("{id_b}/me@gmail.com")].sealed.is_some());
        sync.shutdown().await;
    });
}

#[test]
fn causal_write_at_respects_real_edit_time_and_clock_skew() {
    use crate::device_sync::causal_write_at;
    use crate::peer_sync::Stamped;

    let stamped = |v: i64, at: u64| Stamped { value: json!(v), at };

    // Unchanged local value pushes nothing.
    assert_eq!(causal_write_at(&json!(7), Some(&stamped(7, 1000)), Some(&stamped(7, 1000)), 2000, false, true), None);

    // Offline local edit made at 1500 vs concurrent newer remote edit at 2000 (base was 7 @ 1000):
    // local edit keeps its real time 1500 rather than forcing remote.at + 1, so 2000 wins.
    assert_eq!(
        causal_write_at(&json!(14), Some(&stamped(7, 1000)), Some(&stamped(21, 2000)), 1500, false, true),
        Some(1500)
    );

    // Offline local edit made at 2500 vs concurrent older remote edit at 2000: 2500 > 2000 wins.
    assert_eq!(
        causal_write_at(&json!(14), Some(&stamped(7, 1000)), Some(&stamped(21, 2000)), 2500, false, true),
        Some(2500)
    );

    // Causal edit after observing a clock-skewed remote value (base.at == remote.at == 9000):
    // floored at base.at + 1 so the user's explicit post-sync edit still supersedes it.
    assert_eq!(
        causal_write_at(&json!(30), Some(&stamped(21, 9000)), Some(&stamped(21, 9000)), 3000, false, true),
        Some(9001)
    );

    // Legacy bridged entry (at == 0) matching remote's value still inherits remote.at as floor.
    assert_eq!(
        causal_write_at(&json!(30), Some(&stamped(21, 0)), Some(&stamped(21, 9000)), 3000, false, true),
        Some(9001)
    );

    // Joining stamps pre-existing local values at JOIN_AT (1) only when the group lacks the key.
    assert_eq!(causal_write_at(&json!(14), None, None, 3000, true, true), Some(1));
    assert_eq!(causal_write_at(&json!(14), None, Some(&stamped(7, 1000)), 3000, true, true), None);
}

/// MS-429: an older offline edit on one device must never overwrite a newer edit made on another
/// device when the offline device reconnects, and a newer offline edit must win over an older one.
#[test]
fn offline_edit_ordering_respects_newest_change_across_peers() {
    use std::time::SystemTime;

    let lookup = MemoryLookup::new();
    let cfg_a = sync_config(&lookup);
    let cfg_b = sync_config(&lookup);

    let engine_a = Engine::start(cfg_a.clone());
    let engine_b = Engine::start(cfg_b.clone());
    call(&engine_a, "sync.enable", json!({})).unwrap();
    let ticket = call(&engine_a, "sync.pair_ticket", json!({}))
        .unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_string();
    call(&engine_b, "sync.join", json!({ "ticket": ticket })).unwrap();

    // Establish synced baseline (autoRead.days = 7, plus autoRead.enabled at default false).
    call(&engine_a, "config.set", json!({ "key": "autoRead.days", "value": "7" })).unwrap();
    until("both devices to hold baseline autoRead.days = 7", || {
        setting_value(&engine_b, "autoRead.days") == json!(7)
    });

    // 1. A goes offline and edits autoRead.days = 14 at T - 60s (older than B's edit at T).
    drop(engine_a);
    run_settings_command(
        &cfg_a.support_directory,
        "config.set",
        json!({ "key": "autoRead.days", "value": "14" }).as_object().unwrap(),
    )
    .unwrap();
    let path_a = cfg_a.support_directory.join("settings.json");
    std::fs::File::options()
        .write(true)
        .open(&path_a)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(60))
        .unwrap();

    // B makes a newer edit (autoRead.days = 21) at now.
    call(&engine_b, "config.set", json!({ "key": "autoRead.days", "value": "21" })).unwrap();

    // A restarts and reconnects: B's newer 21 must win on both devices.
    let engine_a = Engine::start(cfg_a.clone());
    until("A to adopt B's newer autoRead.days = 21", || setting_value(&engine_a, "autoRead.days") == json!(21));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(setting_value(&engine_b, "autoRead.days"), json!(21), "A's older offline edit must not clobber B");

    // 2. Concurrent edit to a previously-default setting: B sets autoRead.enabled = true at T,
    //    A was offline and edited autoRead.days = 30 at T + 5s (newer than B's 21): A's 30 wins.
    drop(engine_a);
    call(&engine_b, "config.set", json!({ "key": "autoRead.days", "value": "10" })).unwrap();
    run_settings_command(
        &cfg_a.support_directory,
        "config.set",
        json!({ "key": "autoRead.days", "value": "30" }).as_object().unwrap(),
    )
    .unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path_a)
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(5))
        .unwrap();

    let engine_a = Engine::start(cfg_a.clone());
    until("B to adopt A's newer autoRead.days = 30", || setting_value(&engine_b, "autoRead.days") == json!(30));
    assert_eq!(setting_value(&engine_a, "autoRead.days"), json!(30));

    drop(engine_a);
    drop(engine_b);
}

/// MS-454: staying in the background suspends the iroh endpoint without pausing the group on disk,
/// and returning to the foreground reopens it and resumes syncing with peers.
#[test]
fn background_suspends_iroh_endpoint_and_foreground_reopens_and_syncs() {
    let lookup = MemoryLookup::new();
    let cfg_a = sync_config(&lookup);
    let cfg_b = sync_config(&lookup);

    let engine_a = Engine::start(cfg_a.clone());
    engine_a.set_device_sync_suspend_delay(Duration::from_millis(150));
    let engine_b = Engine::start(cfg_b.clone());

    call(&engine_a, "sync.enable", json!({})).unwrap();
    let ticket = call(&engine_a, "sync.pair_ticket", json!({}))
        .unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_string();
    call(&engine_b, "sync.join", json!({ "ticket": ticket })).unwrap();
    call(&engine_a, "config.set", json!({ "key": "autoRead.days", "value": "5" })).unwrap();
    until("initial sync baseline", || setting_value(&engine_b, "autoRead.days") == json!(5));
    assert!(engine_a.is_device_sync_endpoint_open());

    // Device A enters background: after the grace period its iroh endpoint closes cleanly,
    // while sync.json stays unpaused.
    engine_a.set_foreground(false);
    until("A suspends iroh endpoint in background", || !engine_a.is_device_sync_endpoint_open());
    let stored = crate::peer_sync::PeerSync::stored(&cfg_a.support_directory).unwrap();
    assert!(!stored.paused, "background suspension must not mark the group paused on disk");
    assert!(stored.namespace.is_some());

    // Device B edits a setting while A is suspended in background.
    call(&engine_b, "config.set", json!({ "key": "autoRead.days", "value": "19" })).unwrap();
    std::thread::sleep(Duration::from_millis(250));
    assert!(!engine_a.is_device_sync_endpoint_open(), "A must remain suspended while backgrounded");

    // Device A returns to foreground: iroh endpoint reopens and syncs B's update.
    engine_a.set_foreground(true);
    until("A reopens iroh endpoint on foreground", || engine_a.is_device_sync_endpoint_open());
    until("A receives B's setting after foreground resume", || setting_value(&engine_a, "autoRead.days") == json!(19));

    drop(engine_a);
    drop(engine_b);
}

/// MS-503: paired engines sync AI verdicts (`waitingUntil`, `toRespond`, topic `labels`), manual
/// `mail.tag` edits (including non-Inbox archived conversations and `manual: true`), `mail.undo`
/// reversals, `localOnlyAccounts` tags, and emit `"tags"` when `aiTagging.enabled` turns off.
#[test]
fn paired_engines_sync_ai_manual_non_inbox_waiting_until_undo_and_disable_event() {
    use crate::tagging::{Category, ConversationTag};
    use crate::tagging_tests::fake_omp;

    let lookup = MemoryLookup::new();
    let counters = Arc::new(GmailCounters {
        tokens: AtomicUsize::new(0),
        labels: AtomicUsize::new(0),
        listings: AtomicUsize::new(0),
    });
    let server = gmail_server(counters);
    let make_cfg = || {
        let mut cfg = crate::testkit::server_config(&server);
        cfg.device_sync = Some(Network::Loopback(lookup.clone()));
        sign_in_all(&cfg, &[mail_account("me@gmail.com", "google")]);
        cfg
    };
    let (cfg_a, cfg_b) = (make_cfg(), make_cfg());
    let omp_dir = cfg_a.support_directory.parent().unwrap().join("omp");
    std::fs::create_dir_all(&omp_dir).unwrap();
    let omp = fake_omp(&omp_dir);

    let engine_a = Engine::start(cfg_a.clone());
    let engine_b = Engine::start(cfg_b.clone());
    let (b_tx, b_events) = mpsc::channel();
    engine_b.subscribe(move |event| {
        let _ = b_tx.send(event);
    });

    // Pair A and B; put me@gmail.com in localOnlyAccounts so Gmail tagsync never touches the server,
    // and restrict AI tagging to A alone.
    let enabled_a = call(&engine_a, "sync.enable", json!({})).unwrap();
    let id_a = enabled_a["endpointId"].as_str().unwrap().to_string();
    let ticket = call(&engine_a, "sync.pair_ticket", json!({})).unwrap()["ticket"].as_str().unwrap().to_string();
    call(&engine_b, "sync.join", json!({ "ticket": ticket })).unwrap();
    until("both engines see 2 devices", || {
        call(&engine_a, "sync.status", json!({})).unwrap()["devices"].as_array().unwrap().len() == 2
            && call(&engine_b, "sync.status", json!({})).unwrap()["devices"].as_array().unwrap().len() == 2
    });

    call(&engine_a, "config.set", json!({ "key": "aiTagging.enabled", "value": "false" })).unwrap();
    call(&engine_a, "config.add", json!({ "key": "aiTagging.localOnlyAccounts", "values": ["me@gmail.com"] })).unwrap();
    call(&engine_a, "config.set", json!({ "key": "aiTagging.devicesMode", "value": "selected" })).unwrap();
    call(&engine_a, "config.set", json!({ "key": "aiTagging.devices", "value": id_a })).unwrap();
    call(&engine_a, "config.set", json!({ "key": "aiTagging.ompPath", "value": omp.display().to_string() })).unwrap();
    call(&engine_a, "config.set", json!({ "key": "aiTagging.batchSize", "value": "10" })).unwrap();
    call(&engine_a, "config.set", json!({ "key": "aiTagging.passLimit", "value": "10" })).unwrap();

    until("both engines load inbox and B receives settings", || {
        call(&engine_a, "mail.list", json!({ "limit": 15 }))
            .is_ok_and(|l| l["conversations"].as_array().unwrap().len() >= 10)
            && call(&engine_b, "mail.list", json!({ "limit": 15 }))
                .is_ok_and(|l| l["conversations"].as_array().unwrap().len() >= 10)
            && setting_value(&engine_b, "aiTagging.localOnlyAccounts") == json!(["me@gmail.com"])
    });
    while b_events.try_recv().is_ok() {}

    // 1. AI tagging on A syncs over iroh to B (even for localOnlyAccounts!), emitting `"tags"` on B.
    call(&engine_a, "config.set", json!({ "key": "aiTagging.enabled", "value": "true" })).unwrap();
    until("B receives AI tags from A over iroh", || {
        let list = call(&engine_b, "mail.list", json!({ "limit": 15, "cached": true })).unwrap();
        let convs = list["conversations"].as_array().unwrap();
        convs[0]["category"] == json!("people")
            && convs[0]["labels"] == json!(["Work"])
            && convs[1]["category"] == json!("people")
            && convs[1]["waiting"] == json!(false)
            && convs[3]["category"] == json!("notification")
    });
    let mut saw_tags = false;
    while let Ok(ev) = b_events.try_recv() {
        if ev == "tags" {
            saw_tags = true;
        }
    }
    assert!(saw_tags, "B must emit \"tags\" when iroh tag updates arrive");

    // 2. `waitingUntil` (both future and past lapsed) syncs verbatim to B's mail.db.
    let list_a = call(&engine_a, "mail.list", json!({ "limit": 15, "cached": true })).unwrap()["conversations"]
        .as_array()
        .unwrap()
        .clone();
    let id1 = list_a[1]["id"].as_str().unwrap().to_string();
    let key1 = crate::tagging::key(&engine_a.core.mail.lookup(&id1).unwrap());
    let id4 = list_a[4]["id"].as_str().unwrap().to_string();
    let key4 = crate::tagging::key(&engine_a.core.mail.lookup(&id4).unwrap());
    let past_deadline = crate::model::now() - 60.0;
    let future_deadline = crate::model::now() + 7200.0;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    engine_a.runtime.block_on(async {
        let c = crate::cache::MailCache::new(cfg_a.support_directory.join("mail.db"), cfg_a.cache_directory.clone());
        let lapsed = ConversationTag {
            category: Category::People,
            to_respond: true,
            labels: vec!["Lapsed".into()],
            waiting_until: Some(past_deadline),
            synced: false,
            manual: false,
        };
        let active = ConversationTag {
            category: Category::People,
            to_respond: true,
            labels: vec!["Urgent".into()],
            waiting_until: Some(future_deadline),
            synced: false,
            manual: false,
        };
        c.apply_tag_changes(
            false,
            std::collections::HashMap::from([
                (key1.clone(), (lapsed, Some(now_ms + 50))),
                (key4.clone(), (active, Some(now_ms + 50))),
            ]),
            vec![],
            None,
        );
        c.flush().await;
    });
    until("B receives both lapsed and future waitingUntil from A", || {
        let convs = call(&engine_b, "mail.list", json!({ "limit": 15, "cached": true })).unwrap()["conversations"]
            .as_array()
            .unwrap()
            .clone();
        convs[1]["labels"] == json!(["Lapsed"])
            && convs[1]["waiting"] == json!(false)
            && convs[4]["labels"] == json!(["Urgent"])
            && convs[4]["waiting"] == json!(true)
    });
    let saved_b = engine_b.runtime.block_on(async {
        engine_b.core.mail.flush().await;
        crate::cache::MailCache::new(cfg_b.support_directory.join("mail.db"), cfg_b.cache_directory.clone())
            .load_tags()
            .await
    });
    assert_eq!(saved_b[&key1].waiting_until, Some(past_deadline));
    assert_eq!(saved_b[&key4].waiting_until, Some(future_deadline));

    // 3. Manual `mail.tag` on a NON-INBOX archived conversation (`a0` via search "invoice") syncs
    //    to B with `manual: true`, and `mail.undo` reverts it on B too.
    let search_a = call(&engine_a, "mail.search", json!({ "query": "invoice" })).unwrap();
    let archived_id = search_a["conversations"][0]["id"].as_str().unwrap().to_string();
    let search_b = call(&engine_b, "mail.search", json!({ "query": "invoice" })).unwrap();
    assert_eq!(search_b["conversations"][0]["id"].as_str().unwrap(), archived_id);
    let archived_key = crate::tagging::key(&engine_a.core.mail.lookup(&archived_id).unwrap());

    call(
        &engine_a,
        "mail.tag",
        json!({ "ids": [archived_id.clone()], "category": "invitation", "waiting": true, "labels": ["Finance", "Tax"] }),
    )
    .unwrap();
    until("B receives non-Inbox manual tag with manual=true", || {
        let conv = engine_b.core.mail.lookup(&archived_id).unwrap();
        engine_b.core.mail.tagging().tag_for(&conv).is_some_and(|t| {
            t.category == Category::Invitation
                && t.to_respond
                && t.labels == vec!["Finance", "Tax"]
                && t.manual
        })
    });

    // Edit again then undo on A -> B reverts to the Invitation/Finance/Tax tag.
    call(
        &engine_a,
        "mail.tag",
        json!({ "ids": [archived_id.clone()], "category": "newsletter", "labels": ["Promo"] }),
    )
    .unwrap();
    until("B receives second manual edit on archived conv", || {
        let conv = engine_b.core.mail.lookup(&archived_id).unwrap();
        engine_b.core.mail.tagging().tag_for(&conv).is_some_and(|t| t.category == Category::Newsletter)
    });
    call(&engine_a, "mail.undo", json!({})).unwrap();
    until("B reverts archived conv tag after mail.undo on A", || {
        let conv = engine_b.core.mail.lookup(&archived_id).unwrap();
        engine_b.core.mail.tagging().tag_for(&conv).is_some_and(|t| {
            t.category == Category::Invitation
                && t.to_respond
                && t.labels == vec!["Finance", "Tax"]
                && t.manual
        })
    });
    let saved_b = engine_b.runtime.block_on(async {
        engine_b.core.mail.flush().await;
        crate::cache::MailCache::new(cfg_b.support_directory.join("mail.db"), cfg_b.cache_directory.clone())
            .load_tags()
            .await
    });
    assert!(saved_b[&archived_key].manual);

    // 4. Disabling `aiTagging.enabled` on A emits `"tags"` on B (not just `"settings"`).
    while b_events.try_recv().is_ok() {}
    call(&engine_a, "config.set", json!({ "key": "aiTagging.enabled", "value": "false" })).unwrap();
    until("B turns tagging off", || {
        setting_value(&engine_b, "aiTagging.enabled") == json!(false)
            && call(&engine_b, "mail.list", json!({ "limit": 5, "cached": true })).unwrap()["conversations"][0]["category"]
                == Value::Null
    });
    until("B emits \"tags\" when aiTagging.enabled turns off", || {
        let mut found = false;
        while let Ok(ev) = b_events.try_recv() {
            if ev == "tags" {
                found = true;
            }
        }
        found
    });

    drop(engine_b);
    drop(engine_a);
}

/// MS-503: offline tag edits resolve via causal LWW (older offline edits never clobber newer ones),
/// and `mail.retag` broadcasts a clear epoch that prevents offline devices from resurrecting old
/// tags while still keeping genuine post-retag edits.
#[test]
fn tag_offline_lww_and_retag_epoch_prevent_resurrection() {
    use crate::tagging::{Category, ConversationTag};
    use std::collections::HashMap;

    let lookup = MemoryLookup::new();
    let counters = Arc::new(GmailCounters {
        tokens: AtomicUsize::new(0),
        labels: AtomicUsize::new(0),
        listings: AtomicUsize::new(0),
    });
    let server = gmail_server(counters);
    let make_cfg = || {
        let mut cfg = crate::testkit::server_config(&server);
        cfg.device_sync = Some(Network::Loopback(lookup.clone()));
        sign_in_all(&cfg, &[mail_account("me@gmail.com", "google")]);
        cfg
    };
    let (cfg_a, cfg_b) = (make_cfg(), make_cfg());

    let engine_a = Engine::start(cfg_a.clone());
    let engine_b = Engine::start(cfg_b.clone());
    call(&engine_a, "sync.enable", json!({})).unwrap();
    let ticket = call(&engine_a, "sync.pair_ticket", json!({})).unwrap()["ticket"].as_str().unwrap().to_string();
    call(&engine_b, "sync.join", json!({ "ticket": ticket })).unwrap();
    call(&engine_a, "config.add", json!({ "key": "aiTagging.localOnlyAccounts", "values": ["me@gmail.com"] })).unwrap();
    call(&engine_a, "config.set", json!({ "key": "aiTagging.devicesMode", "value": "selected" })).unwrap();
    call(&engine_a, "config.set", json!({ "key": "aiTagging.enabled", "value": "true" })).unwrap();
    until("both engines load inbox and settings", || {
        call(&engine_a, "mail.list", json!({ "limit": 5 }))
            .is_ok_and(|l| l["conversations"].as_array().unwrap().len() >= 3)
            && call(&engine_b, "mail.list", json!({ "limit": 5 }))
                .is_ok_and(|l| l["conversations"].as_array().unwrap().len() >= 3)
            && setting_value(&engine_b, "aiTagging.enabled") == json!(true)
    });
    let convs = call(&engine_a, "mail.list", json!({ "limit": 5, "cached": true })).unwrap()["conversations"]
        .as_array()
        .unwrap()
        .clone();
    let id0 = convs[0]["id"].as_str().unwrap().to_string();
    let id1 = convs[1]["id"].as_str().unwrap().to_string();
    let id2 = convs[2]["id"].as_str().unwrap().to_string();
    let key0 = crate::tagging::key(&engine_a.core.mail.lookup(&id0).unwrap());
    let key1 = crate::tagging::key(&engine_a.core.mail.lookup(&id1).unwrap());
    let key2 = crate::tagging::key(&engine_a.core.mail.lookup(&id2).unwrap());

    // Establish synced baseline on conv 0 and conv 1.
    call(&engine_a, "mail.tag", json!({ "ids": [id0.clone()], "category": "people", "labels": ["Base"] })).unwrap();
    call(&engine_a, "mail.tag", json!({ "ids": [id1.clone()], "category": "notification", "labels": ["Old"] })).unwrap();
    until("B holds baseline tags", || {
        let list = call(&engine_b, "mail.list", json!({ "limit": 5, "cached": true })).unwrap();
        list["conversations"][0]["labels"] == json!(["Base"])
            && list["conversations"][1]["labels"] == json!(["Old"])
    });

    // 1. Offline LWW: A goes offline and edits conv 0 at T - 60s; B edits conv 0 at now -> B wins.
    drop(engine_a);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let stale_tag = ConversationTag {
        category: Category::Newsletter,
        to_respond: false,
        labels: vec!["StaleA".into()],
        waiting_until: None,
        synced: false,
        manual: true,
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let c = crate::cache::MailCache::new(cfg_a.support_directory.join("mail.db"), cfg_a.cache_directory.clone());
        c.apply_tag_changes(false, HashMap::from([(key0.clone(), (stale_tag, Some(now_ms - 60_000)))]), vec![], None);
        c.flush().await;
    });
    call(&engine_b, "mail.tag", json!({ "ids": [id0.clone()], "category": "invitation", "labels": ["FreshB"] })).unwrap();

    let engine_a = Engine::start(cfg_a.clone());
    until("A adopts B's newer FreshB over A's older offline edit", || {
        let Ok(list) = call(&engine_a, "mail.list", json!({ "limit": 5 })) else { return false };
        let convs = list["conversations"].as_array().unwrap();
        !convs.is_empty() && convs[0]["category"] == json!("invitation") && convs[0]["labels"] == json!(["FreshB"])
    });
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        call(&engine_b, "mail.list", json!({ "limit": 5, "cached": true })).unwrap()["conversations"][0]["labels"],
        json!(["FreshB"]),
        "A's older offline edit must never overwrite B"
    );

    // 2. Offline LWW reverse: A goes offline and edits conv 0 at T + 5s (newer than B) -> A wins.
    drop(engine_a);
    call(&engine_b, "mail.tag", json!({ "ids": [id0.clone()], "category": "people", "labels": ["MidB"] })).unwrap();
    let newer_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 5_000;
    let newer_tag = ConversationTag {
        category: Category::Notification,
        to_respond: true,
        labels: vec!["NewerA".into()],
        waiting_until: None,
        synced: false,
        manual: true,
    };
    rt.block_on(async {
        let c = crate::cache::MailCache::new(cfg_a.support_directory.join("mail.db"), cfg_a.cache_directory.clone());
        c.apply_tag_changes(false, HashMap::from([(key0.clone(), (newer_tag, Some(newer_at)))]), vec![], None);
        c.flush().await;
    });
    let engine_a = Engine::start(cfg_a.clone());
    until("A loads inbox and B adopts A's newer offline tag NewerA", || {
        call(&engine_a, "mail.list", json!({ "limit": 5 })).is_ok()
            && call(&engine_b, "mail.list", json!({ "limit": 5, "cached": true })).unwrap()["conversations"][0]["labels"]
                == json!(["NewerA"])
    });

    // 3. `mail.retag` epoch: B goes offline holding old tags on conv 0 & conv 1.
    //    A runs `mail.retag`, tags ONLY conv 0 post-retag (leaving conv 1 untagged).
    //    B also makes a genuine post-retag edit on conv 2 while offline.
    //    When B comes back online: conv 1 is cleared (never resurrected!), conv 0 adopts A's
    //    post-retag tag, and conv 2's post-retag edit syncs to A!
    drop(engine_b);
    call(&engine_a, "config.set", json!({ "key": "aiTagging.devicesMode", "value": "all" })).unwrap();
    call(&engine_a, "mail.retag", json!({})).unwrap();
    call(&engine_a, "mail.tag", json!({ "ids": [id0.clone()], "category": "people", "labels": ["AfterRetag"] })).unwrap();

    let post_epoch_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 10_000;
    let post_b_tag = ConversationTag {
        category: Category::Invitation,
        to_respond: false,
        labels: vec!["PostEpochB".into()],
        waiting_until: None,
        synced: false,
        manual: true,
    };
    rt.block_on(async {
        let c = crate::cache::MailCache::new(cfg_b.support_directory.join("mail.db"), cfg_b.cache_directory.clone());
        c.apply_tag_changes(false, HashMap::from([(key2.clone(), (post_b_tag, Some(post_epoch_at)))]), vec![], None);
        c.flush().await;
    });

    let engine_b = Engine::start(cfg_b.clone());
    until("B adopts A's retag epoch and post-retag tag, and A receives B's post-retag edit", || {
        let Ok(list_b) = call(&engine_b, "mail.list", json!({ "limit": 5 })) else { return false };
        let convs_b = list_b["conversations"].as_array().unwrap();
        let list_a = call(&engine_a, "mail.list", json!({ "limit": 5, "cached": true })).unwrap();
        let convs_a = list_a["conversations"].as_array().unwrap();
        convs_b.len() >= 3
            && convs_b[0]["labels"] == json!(["AfterRetag"])
            && convs_b[1]["labels"] == json!([])
            && convs_a[2]["labels"] == json!(["PostEpochB"])
    });
    std::thread::sleep(Duration::from_millis(300));
    let saved_a = engine_a.runtime.block_on(async {
        engine_a.core.mail.flush().await;
        crate::cache::MailCache::new(cfg_a.support_directory.join("mail.db"), cfg_a.cache_directory.clone())
            .load_tags()
            .await
    });
    let saved_b = engine_b.runtime.block_on(async {
        engine_b.core.mail.flush().await;
        crate::cache::MailCache::new(cfg_b.support_directory.join("mail.db"), cfg_b.cache_directory.clone())
            .load_tags()
            .await
    });
    assert!(!saved_a.contains_key(&key1), "old pre-retag tag on conv 1 must not resurrect on A");
    assert!(!saved_b.contains_key(&key1), "old pre-retag tag on conv 1 must be cleared on B");

    drop(engine_b);
    drop(engine_a);
}

/// MS-516: a freshly joined device that receives a remote tag over iroh before its server listing
/// has observed the pre-edit tag must capture the stale server tag as its baseline rather than
/// adopting it after `PUSH_GRACE`, while still adopting a later genuine external server edit.
#[test]
fn freshly_joined_device_preserves_delayed_remote_tag_past_grace() {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::tagsync_tests::{Gmail, server_with_fail};

    let fail_modify = Arc::new(AtomicBool::new(false));
    let gmail = Arc::new(Mutex::new(Gmail {
        labels: BTreeMap::from([
            ("L1".into(), "People".into()),
            ("L2".into(), "Mailstream/Old".into()),
            ("L3".into(), "Newsletters".into()),
        ]),
        messages: BTreeMap::from([("i0".into(), BTreeSet::from(["INBOX".into(), "L1".into(), "L2".into()]))]),
        history: Vec::new(),
        made: 0,
    }));
    let srv = server_with_fail(gmail.clone(), fail_modify.clone());
    let lookup = MemoryLookup::new();
    let make_cfg = || {
        let mut cfg = crate::testkit::server_config(&srv);
        cfg.device_sync = Some(Network::Loopback(lookup.clone()));
        sign_in_all(&cfg, &[mail_account("me@gmail.com", "google")]);
        cfg
    };
    let (cfg_a, cfg_b) = (make_cfg(), make_cfg());

    // Device A starts alone, adopts server tag People/Old, then loses write access to Gmail and
    // manually edits i0 -> Invitation/Fresh.
    let engine_a = Engine::start(cfg_a.clone());
    call(&engine_a, "sync.enable", json!({})).unwrap();
    call(&engine_a, "config.set", json!({ "key": "aiTagging.devicesMode", "value": "selected" })).unwrap();
    call(&engine_a, "config.set", json!({ "key": "aiTagging.devices", "value": "" })).unwrap();
    call(&engine_a, "config.set", json!({ "key": "aiTagging.enabled", "value": "true" })).unwrap();
    until("A loads i0 and adopts People/Old", || {
        call(&engine_a, "mail.list", json!({ "limit": 5, "cached": true })).is_ok_and(|l| {
            l["conversations"].as_array().is_some_and(|c| {
                c.len() == 1 && c[0]["category"] == json!("people") && c[0]["labels"] == json!(["Old"])
            })
        })
    });

    fail_modify.store(true, Ordering::SeqCst);
    call(
        &engine_a,
        "mail.tag",
        json!({ "ids": ["me@gmail.com|i0@x"], "category": "invitation", "labels": ["Fresh"] }),
    )
    .unwrap();
    let ticket = call(&engine_a, "sync.pair_ticket", json!({})).unwrap()["ticket"].as_str().unwrap().to_string();

    // Brand-new Device B joins while Gmail STILL holds stale People/Old.
    let engine_b = Engine::start(cfg_b.clone());
    call(&engine_b, "sync.join", json!({ "ticket": ticket })).unwrap();
    until("B joins, loads i0, and holds A's remote Invitation/Fresh", || {
        call(&engine_b, "mail.list", json!({ "limit": 5, "cached": true })).is_ok_and(|l| {
            l["conversations"].as_array().is_some_and(|c| {
                c.len() == 1 && c[0]["category"] == json!("invitation") && c[0]["labels"] == json!(["Fresh"])
            })
        })
    });

    // Wait past PUSH_GRACE (1s in tests) and refresh B repeatedly against stale Gmail People/Old.
    std::thread::sleep(Duration::from_millis(1200));
    call(&engine_b, "refresh", json!({})).unwrap();
    std::thread::sleep(Duration::from_millis(1300));
    call(&engine_b, "refresh", json!({})).unwrap();
    std::thread::sleep(Duration::from_millis(1300));

    let a_tag = &call(&engine_a, "mail.list", json!({ "limit": 5, "cached": true })).unwrap()["conversations"][0];
    let b_tag = &call(&engine_b, "mail.list", json!({ "limit": 5, "cached": true })).unwrap()["conversations"][0];
    assert_eq!(b_tag["category"], json!("invitation"));
    assert_eq!(b_tag["labels"], json!(["Fresh"]));
    assert_eq!(a_tag["category"], json!("invitation"));
    assert_eq!(a_tag["labels"], json!(["Fresh"]));

    // Genuine external server edit (People/Old -> Newsletters on Gmail web UI) IS adopted by B.
    gmail.lock().unwrap().relabel("i0", &["L3"], &["L1", "L2"]);
    call(&engine_b, "refresh", json!({})).unwrap();
    until("genuine external Gmail edit adopted by B and synced to A", || {
        let a = call(&engine_a, "mail.list", json!({ "limit": 5, "cached": true })).unwrap();
        let b = call(&engine_b, "mail.list", json!({ "limit": 5, "cached": true })).unwrap();
        b["conversations"][0]["category"] == json!("newsletter")
            && a["conversations"][0]["category"] == json!("newsletter")
    });

    drop(engine_b);
    drop(engine_a);
}

/// MS-509: every `SyncScope::Device` setting (notifications, AI runtime parameters, polling
/// intervals, renderer and layout preferences) stays strictly local and never enters the group.
#[test]
fn device_local_settings_never_enter_sync_group() {
    use crate::settings::{Setting, SyncScope};

    let lookup = MemoryLookup::new();
    let (cfg_a, cfg_b) = (sync_config(&lookup), sync_config(&lookup));
    let engine_a = Engine::start(cfg_a.clone());
    let engine_b = Engine::start(cfg_b.clone());

    call(&engine_a, "sync.enable", json!({})).unwrap();
    let ticket = call(&engine_a, "sync.pair_ticket", json!({}))
        .unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_string();
    call(&engine_b, "sync.join", json!({ "ticket": ticket })).unwrap();
    until("both engines paired", || {
        call(&engine_a, "sync.status", json!({})).unwrap()["devices"].as_array().unwrap().len() == 2
            && call(&engine_b, "sync.status", json!({})).unwrap()["devices"].as_array().unwrap().len() == 2
    });

    let local_edits = [
        ("notifications.enabled", "false"),
        ("notifications.mail", "off"),
        ("notifications.chat", "false"),
        ("notifications.otp", "false"),
        ("aiTagging.backend", "apple"),
        ("aiTagging.model", "large"),
        ("aiTagging.ompPath", "/custom/omp"),
        ("aiTagging.batchSize", "42"),
        ("aiTagging.passLimit", "300"),
        ("aiTagging.backoffSeconds", "600"),
        ("sync.pollSeconds", "180"),
        ("sync.pushPollSeconds", "1800"),
        ("chat.pollSeconds", "30"),
        ("nsh.readerRenderer", "webview"),
        ("gpui.showFrameRate", "true"),
        ("gpui.listWidth", "510"),
        ("gpui.calendarWidth", "520"),
        ("flutter.showFrameRate", "true"),
        ("flutter.listWidth", "530"),
        ("flutter.calendarWidth", "540"),
    ];
    for (key, value) in local_edits {
        assert_eq!(Setting::named(key).unwrap().sync_scope(), SyncScope::Device, "{key}");
        call(&engine_a, "config.set", json!({ "key": key, "value": value })).unwrap();
    }
    // Also flip one synced setting as a barrier so we know A -> B sync has completed.
    call(&engine_a, "config.set", json!({ "key": "autoRead.days", "value": "9" })).unwrap();
    until("B receives barrier synced setting", || setting_value(&engine_b, "autoRead.days") == json!(9));

    // Every device-local setting on B must stay at its default.
    for (key, _) in local_edits {
        let setting = Setting::named(key).unwrap();
        assert_eq!(setting_value(&engine_b, key), setting.default_value(), "{key} leaked to B");
    }

    // Inspect the raw PeerSync doc on A: zero `SyncScope::Device` keys in `v1/setting/*`.
    drop(engine_b);
    drop(engine_a);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let snap = rt.block_on(async {
        let peer = PeerSync::open_on(&cfg_a.support_directory, Network::Loopback(MemoryLookup::new()))
            .await
            .unwrap();
        let snap = peer.snapshot().await.unwrap();
        peer.shutdown().await;
        snap
    });
    for key in snap.settings.keys() {
        let setting = Setting::named(key).unwrap();
        assert_eq!(setting.sync_scope(), SyncScope::UserScalar, "unexpected setting {key} in sync group");
    }
}

/// Combined Gmail + Google Calendar fake server for testing `startedThreads`, `calendar.choices`,
/// and `autoRead.handled` sync across paired engines (MS-509).
pub(crate) fn user_state_server(
    mail_mutations: Arc<std::sync::Mutex<Vec<Value>>>,
    calendar_fetches: Arc<std::sync::Mutex<Vec<String>>>,
) -> crate::testkit::FakeServer {
    use crate::calendar_api::{local_day, local_midnight};
    use crate::mail_tests::{gmail_batch, header};
    use crate::model::iso8601;
    use crate::testkit::{FakeRequest, FakeServer, Reply, token_reply};

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as f64;
    let day = 86_400_000.0;
    let cal_at = |days: i64, hour: f64| iso8601(local_midnight(&local_day(days)).unwrap() + hour * 3600.0);

    let mut metadata: std::collections::HashMap<String, Value> = [
        // Fresh + stale newsletters from the same sender, plus a 5-day-old notification, plus an unanswered started thread.
        json!({
            "id": "n1", "threadId": "t-n1", "labelIds": ["INBOX", "UNREAD"],
            "internalDate": ((now_ms - 0.1 * day) as i64).to_string(), "sizeEstimate": 100,
            "payload": { "mimeType": "text/plain", "headers": [
                header("From", "Shop <deals@shop.com>"), header("To", "Me <me@gmail.com>"),
                header("Subject", "Weekend sale"), header("Message-ID", "<n1@x>"),
            ]},
        }),
        json!({
            "id": "n2", "threadId": "t-n2", "labelIds": ["INBOX", "UNREAD"],
            "internalDate": ((now_ms - 1.0 * day) as i64).to_string(), "sizeEstimate": 100,
            "payload": { "mimeType": "text/plain", "headers": [
                header("From", "Shop <deals@shop.com>"), header("To", "Me <me@gmail.com>"),
                header("Subject", "Flash sale"), header("Message-ID", "<n2@x>"),
            ]},
        }),
        json!({
            "id": "a1", "threadId": "t-a1", "labelIds": ["INBOX", "UNREAD"],
            "internalDate": ((now_ms - 5.0 * day) as i64).to_string(), "sizeEstimate": 100,
            "payload": { "mimeType": "text/plain", "headers": [
                header("From", "Bank <alerts@bank.com>"), header("To", "Me <me@gmail.com>"),
                header("Subject", "Statement ready"), header("Message-ID", "<a1@x>"),
            ]},
        }),
        json!({
            "id": "s2", "threadId": "t5", "labelIds": ["SENT"],
            "internalDate": ((now_ms - 0.05 * day) as i64).to_string(), "sizeEstimate": 100,
            "payload": { "mimeType": "text/plain", "headers": [
                header("From", "Me <me@gmail.com>"), header("To", "Ann <ann@x.com>"),
                header("Subject", "Kickoff"), header("Message-ID", "<s2@x>"),
            ]},
        }),
    ]
    .into_iter()
    .map(|msg| (msg["id"].as_str().unwrap().to_string(), msg))
    .collect();
    metadata.insert("t5".into(), json!({ "messages": [{ "labelIds": ["SENT"] }] }));

    let tokens = AtomicUsize::new(0);
    FakeServer::start(move |request: &FakeRequest| {
        let path = request.path.as_str();
        if path == "/token" {
            return token_reply(&tokens);
        }
        if path == "/batch/gmail/v1" {
            return gmail_batch(request, &metadata);
        }
        if let Some(cal_path) = path.strip_prefix("/calendar/v3/") {
            return match cal_path {
                "users/me/calendarList" => Reply::json(json!({ "items": [
                    { "id": "me@gmail.com", "summary": "Me", "backgroundColor": "#9fe1e7", "primary": true, "selected": true },
                    { "id": "holidays@group", "summary": "Holidays", "backgroundColor": "#f83a22", "selected": false },
                ]})),
                "calendars/me@gmail.com/events" => {
                    calendar_fetches.lock().unwrap().push("me@gmail.com".into());
                    Reply::json(json!({ "items": [
                        { "id": "standup", "status": "confirmed", "summary": "Standup",
                          "start": { "dateTime": cal_at(1, 10.0) }, "end": { "dateTime": cal_at(1, 10.5) } },
                    ]}))
                }
                "calendars/holidays@group/events" => {
                    calendar_fetches.lock().unwrap().push("holidays@group".into());
                    Reply::json(json!({ "items": [
                        { "id": "festival", "status": "confirmed", "summary": "Festival",
                          "start": { "dateTime": cal_at(1, 14.0) }, "end": { "dateTime": cal_at(1, 15.0) } },
                    ]}))
                }
                _ => Reply::status(404, json!({ "error": { "message": "Not found" } })),
            };
        }
        if request.method == "POST" {
            if let Ok(body) = serde_json::from_slice::<Value>(&request.body) {
                mail_mutations.lock().unwrap().push(body);
            }
            return Reply::json(json!({}));
        }
        let Some(resource) = path.strip_prefix("/gmail/v1/users/me/") else {
            return Reply::status(404, json!({ "error": { "message": "No such path" } }));
        };
        match resource {
            "profile" => Reply::json(json!({ "emailAddress": "me@gmail.com", "historyId": "100" })),
            "settings/sendAs" => Reply::json(json!({
                "sendAs": [{ "sendAsEmail": "me@gmail.com", "displayName": "Me", "isPrimary": true }]
            })),
            "labels" => Reply::json(json!({ "labels": [
                { "id": "INBOX", "name": "INBOX", "type": "system" },
                { "id": "SENT", "name": "SENT", "type": "system" },
                { "id": "TRASH", "name": "TRASH", "type": "system" },
            ]})),
            "history" => Reply::json(json!({ "historyId": "101" })),
            "messages" => {
                let ids: Vec<&str> = match request.param("labelIds") {
                    Some("INBOX") => vec!["n1", "n2", "a1"],
                    Some("SENT") => vec!["s2"],
                    _ => vec![],
                };
                let items: Vec<Value> = ids.iter().map(|id| json!({ "id": id })).collect();
                Reply::json(json!({ "messages": items, "resultSizeEstimate": ids.len() }))
            }
            _ => Reply::status(404, json!({ "error": { "message": "Not Found" } })),
        }
    })
}

/// MS-509: live cross-device sync of `startedThreads` (archive + undo tombstone),
/// `calendar.choices` (visibility + on-demand event fetch), and `autoRead.handled` (dedup set
/// synced without syncing local `entries`, preventing re-auto-read after undo).
#[test]
fn user_state_domains_sync_live_started_calendar_and_autoread() {
    use crate::oauth::GOOGLE_CALENDARS;

    let mutations = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let cal_fetches = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let server = user_state_server(mutations.clone(), cal_fetches.clone());
    let lookup = MemoryLookup::new();

    let account = json!({
        "id": "me@gmail.com",
        "provider": "google",
        "label": "Personal",
        "scopes": ["openid", "https://mail.google.com/", GOOGLE_CALENDARS],
    });
    let mut cfg_a = crate::testkit::server_config(&server);
    cfg_a.device_sync = Some(Network::Loopback(lookup.clone()));
    sign_in_all(&cfg_a, std::slice::from_ref(&account));

    let mut cfg_b = crate::testkit::server_config(&server);
    cfg_b.device_sync = Some(Network::Loopback(lookup.clone()));
    sign_in_all(&cfg_b, std::slice::from_ref(&account));

    let engine_a = Engine::start(cfg_a.clone());
    let engine_b = Engine::start(cfg_b.clone());

    // Disable real omp and server label writes so only device sync carries tags/states.
    for engine in [&engine_a, &engine_b] {
        call(engine, "config.set", json!({ "key": "aiTagging.ompPath", "value": "/nonexistent/omp" })).unwrap();
        call(engine, "config.set", json!({ "key": "aiTagging.localOnlyAccounts", "value": "[\"me@gmail.com\"]" })).unwrap();
    }

    // Pair A and B.
    call(&engine_a, "sync.enable", json!({})).unwrap();
    let ticket = call(&engine_a, "sync.pair_ticket", json!({}))
        .unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_string();
    call(&engine_b, "sync.join", json!({ "ticket": ticket })).unwrap();
    until("both engines paired", || {
        call(&engine_a, "sync.status", json!({})).unwrap()["devices"].as_array().unwrap().len() == 2
            && call(&engine_b, "sync.status", json!({})).unwrap()["devices"].as_array().unwrap().len() == 2
    });

    // Wait until both A and B list the started thread "Kickoff" and initial calendar "Standup".
    let has_subject = |engine: &Engine, subject: &str| -> bool {
        call(engine, "mail.list", json!({ "limit": 20 }))
            .ok()
            .and_then(|l| l["conversations"].as_array().cloned())
            .is_some_and(|convs| convs.iter().any(|c| c["subject"] == subject))
    };
    until("A and B list Kickoff", || has_subject(&engine_a, "Kickoff") && has_subject(&engine_b, "Kickoff"));
    until("A and B load initial calendar", || {
        let a = call(&engine_a, "calendar.events", json!({})).unwrap();
        let b = call(&engine_b, "calendar.events", json!({})).unwrap();
        a["events"].as_array().is_some_and(|e| e.iter().any(|ev| ev["title"] == "Standup"))
            && b["events"].as_array().is_some_and(|e| e.iter().any(|ev| ev["title"] == "Standup"))
    });

    // --- 1. `startedThreads`: archive on A -> disappears from B; undo on A -> returns on B. ---
    let kickoff_id = call(&engine_a, "mail.list", json!({ "limit": 20, "cached": true }))
        .unwrap()["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["subject"] == "Kickoff")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let archived = call(&engine_a, "mail.archive", json!({ "ids": [kickoff_id] })).unwrap();
    let undo_step = archived["undo"].as_u64().unwrap();
    assert!(!has_subject(&engine_a, "Kickoff"));
    until("B drops archived started thread Kickoff", || !has_subject(&engine_b, "Kickoff"));

    // Undo archive on A -> tombstone syncs -> Kickoff reappears on B.
    call(&engine_a, "mail.undo", json!({ "step": undo_step })).unwrap();
    until("B restores Kickoff after undo tombstone", || has_subject(&engine_b, "Kickoff"));

    // --- 2. `calendar.choices`: show hidden calendar & hide primary on A -> B fetches & updates. ---
    cal_fetches.lock().unwrap().clear();
    call(&engine_a, "calendar.show", json!({ "account": "me@gmail.com", "calendar": "holidays@group" })).unwrap();
    call(&engine_a, "calendar.show", json!({ "account": "me@gmail.com", "calendar": "me@gmail.com", "off": true })).unwrap();
    until("B applies calendar choices and fetches Festival on demand", || {
        let agenda = call(&engine_b, "calendar.events", json!({})).unwrap();
        let titles: Vec<&str> = agenda["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|ev| ev["title"].as_str())
            .collect();
        let cals = agenda["accounts"][0]["calendars"].as_array().unwrap();
        let primary_shown = cals.iter().find(|c| c["id"] == "me@gmail.com").and_then(|c| c["shown"].as_bool());
        let holidays_shown = cals.iter().find(|c| c["id"] == "holidays@group").and_then(|c| c["shown"].as_bool());
        primary_shown == Some(false) && holidays_shown == Some(true) && titles == vec!["Festival"]
    });

    // --- 3. `autoRead.handled`: A auto-reads & undoes; B receives handled set without local log
    //        and never re-marks those conversations read. ---
    let cid = |m: &str| format!("me@gmail.com|{m}@x");
    for (m, cat) in [("n1", "newsletter"), ("n2", "newsletter"), ("a1", "notification")] {
        call(&engine_a, "mail.tag", json!({ "ids": [cid(m)], "category": cat, "waiting": false })).unwrap();
    }
    until("B receives tags for n1/n2/a1", || {
        let list = call(&engine_b, "mail.list", json!({ "limit": 20, "cached": true })).unwrap();
        let convs = list["conversations"].as_array().unwrap();
        convs.iter().any(|c| c["id"] == cid("n2") && c["category"] == "newsletter")
            && convs.iter().any(|c| c["id"] == cid("a1") && c["category"] == "notification")
    });

    // Pause B while A runs auto-read and undoes `n2`, so B doesn't race A's 2s debounce timer
    // locally; A keeps `a1` in its local `entries` display log while both `n2@x` and `a1@x` live
    // in `handled`. When B resumes, B must receive `handled` (and `autoRead.enabled = true`)
    // WITHOUT syncing A's local `entries` log, and must never re-mark `n2` or `a1` read.
    call(&engine_b, "sync.disable", json!({})).unwrap();
    mutations.lock().unwrap().clear();
    call(&engine_a, "config.set", json!({ "key": "autoRead.enabled", "value": "true" })).unwrap();
    until("A auto-reads n2 and a1", || {
        call(&engine_a, "mail.autoread", json!({})).unwrap()["entries"].as_array().unwrap().len() == 2
    });
    // Undo only `n2` on A: A's local display log still keeps `a1`, while both keys stay in `handled`.
    call(&engine_a, "mail.autoread.undo", json!({ "ids": [cid("n2")] })).unwrap();
    assert_eq!(call(&engine_a, "mail.autoread", json!({})).unwrap()["entries"].as_array().unwrap().len(), 1);

    // Resume sync on B and wait for B to receive both `autoRead.enabled = true` and `handled`.
    call(&engine_b, "sync.enable", json!({})).unwrap();
    until("B receives autoRead.enabled and synced handled keys", || {
        if setting_value(&engine_b, "autoRead.enabled") != json!(true) {
            return false;
        }
        let saved: Option<Value> = engine_b.runtime.block_on(async {
            let c = crate::cache::MailCache::new(cfg_b.support_directory.join("mail.db"), cfg_b.cache_directory.clone());
            c.load_auto_read().await
        });
        saved
            .and_then(|v| v["handled"].as_array().cloned())
            .is_some_and(|h| h.contains(&json!("n2@x")) && h.contains(&json!("a1@x")))
    });
    // Local display log `entries` must NOT be synced to B (A still has `a1` in its log, B has none).
    assert_eq!(call(&engine_b, "mail.autoread", json!({})).unwrap()["entries"], json!([]));
    // Trigger a fresh auto-read pass on B with `autoRead.days = 1`: B must NOT re-mark n2/a1 read.
    mutations.lock().unwrap().clear();
    call(&engine_b, "config.set", json!({ "key": "autoRead.days", "value": "1" })).unwrap();
    std::thread::sleep(Duration::from_millis(2600));
    let after = mutations.lock().unwrap().clone();
    assert!(after.is_empty(), "B must not re-auto-read undone keys synced from A; got {after:?}");

    drop(engine_b);
    drop(engine_a);
}
