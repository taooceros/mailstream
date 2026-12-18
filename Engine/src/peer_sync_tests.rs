//! Device sync (`peer_sync.rs`) between two support folders on the loopback interface: pairing,
//! edits made while both are offline converging once they reconnect, and one process per folder.
use std::time::{Duration, Instant};

use iroh::address_lookup::MemoryLookup;
use serde_json::json;

use crate::OAuthConfig;
use crate::peer_sync::{Network, PeerSync, PeerSyncError, Snapshot, Stamped};
use crate::sync_invite::Code;
use crate::testkit::{TestConfig, config};

async fn open(config: &TestConfig, lookup: &MemoryLookup) -> PeerSync {
    let sync = PeerSync::open_on(&config.support_directory, Network::Loopback(lookup.clone())).await.unwrap();
    lookup.add_endpoint_info(sync.loopback_addr());
    sync
}

/// Waits up to 20 s for `sync`'s snapshot to satisfy `done`, and returns it.
async fn until(what: &str, sync: &PeerSync, done: impl Fn(&Snapshot) -> bool) -> Snapshot {
    let start = Instant::now();
    loop {
        let snapshot = sync.snapshot().await.unwrap();
        if done(&snapshot) {
            return snapshot;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "timed out waiting for {what}: {snapshot:#?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn trusted(snapshot: &Snapshot, address: &str) -> Option<Stamped<bool>> {
    snapshot.trusted.get(address).cloned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paired_devices_converge_after_editing_offline() {
    let (folder_a, folder_b) = (config(OAuthConfig::default()), config(OAuthConfig::default()));
    let lookup = MemoryLookup::new();
    let a = open(&folder_a, &lookup).await;
    let b = open(&folder_b, &lookup).await;
    assert_eq!(b.snapshot().await, Err(PeerSyncError::NoGroup));

    // A starts the group and B joins it with a pairing code of A's.
    a.create_group().await.unwrap();
    assert!(a.set_trusted("Alice@Example.com", true, 1_000).await.unwrap());
    assert!(a.set_setting("autoRead.days", json!(3), 1_000).await.unwrap());
    b.join(&a.invite().await.unwrap().0).await.unwrap();
    let mut changes = b.changes();
    let (id_a, id_b) = (a.status().await.endpoint_id, b.status().await.endpoint_id);
    let paired = until("B to get A's entries", &b, |snapshot| {
        trusted(snapshot, "alice@example.com").is_some()
            && snapshot.settings.contains_key("autoRead.days")
            && snapshot.devices.contains_key(&id_a)
            && snapshot.devices.contains_key(&id_b)
    })
    .await;
    assert_eq!(trusted(&paired, "alice@example.com"), Some(Stamped { value: true, at: 1_000 }));
    assert_eq!(paired.devices[&id_a].platform, std::env::consts::OS);
    assert!(!paired.devices[&id_a].outdated(), "a device of this build speaks its protocols");
    until("A to see B", &a, |snapshot| snapshot.devices.contains_key(&id_b)).await;
    assert_eq!(a.status().await.namespace, b.status().await.namespace);
    assert!(*changes.borrow_and_update() > 0, "B counted A's entries as changes");

    // Both go offline and edit.
    a.pause().await.unwrap();
    b.pause().await.unwrap();
    assert!(a.status().await.paused);
    // A untrusts Alice (a tombstone), trusts Bob and changes a setting.
    assert!(a.set_trusted("alice@example.com", false, 2_000).await.unwrap());
    assert!(a.set_trusted("bob@example.com", true, 2_100).await.unwrap());
    assert!(a.set_setting("autoRead.days", json!(5), 2_000).await.unwrap());
    // B, still holding A's old `true`, trusts Alice again before A untrusted her, sets the
    // same setting earlier than A, trusts Carol and sets another setting.
    assert!(b.set_trusted("alice@example.com", true, 1_500).await.unwrap());
    assert!(b.set_setting("autoRead.days", json!(7), 1_800).await.unwrap());
    assert!(b.set_trusted("carol@example.com", true, 2_050).await.unwrap());
    assert!(b.set_setting("aiTagging.enabled", json!(true), 2_200).await.unwrap());
    // Offline, nothing crossed.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(trusted(&a.snapshot().await.unwrap(), "carol@example.com"), None);
    assert_eq!(trusted(&b.snapshot().await.unwrap(), "bob@example.com"), None);

    // Back online, both reach the same state: the newest value of each key, so A's tombstone
    // stays and B's older `true` doesn't bring Alice back.
    a.resume().await.unwrap();
    b.resume().await.unwrap();
    let converged = |snapshot: &Snapshot| {
        trusted(snapshot, "alice@example.com") == Some(Stamped { value: false, at: 2_000 })
            && trusted(snapshot, "bob@example.com") == Some(Stamped { value: true, at: 2_100 })
            && trusted(snapshot, "carol@example.com") == Some(Stamped { value: true, at: 2_050 })
            && snapshot.settings.get("autoRead.days") == Some(&Stamped { value: json!(5), at: 2_000 })
            && snapshot.settings.get("aiTagging.enabled") == Some(&Stamped { value: json!(true), at: 2_200 })
    };
    let on_a = until("A to converge", &a, converged).await;
    let on_b = until("B to converge", &b, converged).await;
    assert_eq!((on_a.trusted, on_a.settings), (on_b.trusted, on_b.settings));

    // Connected, a new entry reaches the other device by itself.
    assert!(a.set_trusted("erin@example.com", true, 3_000).await.unwrap());
    until("B to get A's live change", &b, |snapshot| trusted(snapshot, "erin@example.com").is_some()).await;

    // A write older than what the group holds is dropped.
    assert!(!b.set_trusted("ALICE@example.com", true, 1_999).await.unwrap());
    assert_eq!(trusted(&b.snapshot().await.unwrap(), "alice@example.com"), Some(Stamped { value: false, at: 2_000 }));

    a.shutdown().await;
    b.shutdown().await;
}

/// Waits `quiet` and checks `stranger` read none of the group's entries, not even their keys.
async fn reads_nothing(stranger: &PeerSync, quiet: Duration) {
    tokio::time::sleep(quiet).await;
    let seen = stranger.snapshot().await.unwrap();
    assert_eq!(seen, Snapshot::default(), "a device that knows only the group's id read the group");
}

/// MS-380: a device that knows only the group's id (settings and `sync status` show it) and
/// reaches its devices reads nothing, before or after a live change; a pairing code still pairs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_knows_only_the_group_id_reads_nothing() {
    let (folder_a, folder_b, folder_c) =
        (config(OAuthConfig::default()), config(OAuthConfig::default()), config(OAuthConfig::default()));
    let lookup = MemoryLookup::new();
    let (a, b, c) = (open(&folder_a, &lookup).await, open(&folder_b, &lookup).await, open(&folder_c, &lookup).await);
    let namespace = a.create_group().await.unwrap();
    assert!(a.set_trusted("alice@example.com", true, 1_000).await.unwrap());
    assert!(a.set_setting("autoRead.days", json!(3), 1_000).await.unwrap());
    b.join(&a.invite().await.unwrap().0).await.unwrap();
    until("B to get A's entries", &b, |snapshot| trusted(snapshot, "alice@example.com").is_some()).await;
    let (id_a, id_b) = (a.status().await.endpoint_id, b.status().await.endpoint_id);
    let admitted = until("B to read both admissions", &b, |snapshot| {
        snapshot.admitted.contains_key(&id_a) && snapshot.admitted.contains_key(&id_b)
    })
    .await;
    assert_eq!(admitted.admitted[&id_a].by, id_a, "A admitted itself making the group");
    let admitted = until("A to admit B", &a, |snapshot| snapshot.admitted.contains_key(&id_b)).await;
    assert_eq!(admitted.admitted[&id_b].by, id_a, "A admitted B at its door");

    c.watch(&namespace, vec![a.loopback_addr(), b.loopback_addr()]).await.unwrap();
    reads_nothing(&c, Duration::from_secs(2)).await;
    assert!(a.set_trusted("bob@example.com", true, 2_000).await.unwrap());
    until("B to get A's live change", &b, |snapshot| trusted(snapshot, "bob@example.com").is_some()).await;
    c.realign().await;
    reads_nothing(&c, Duration::from_secs(2)).await;

    a.shutdown().await;
    b.shutdown().await;
    c.shutdown().await;
}

/// MS-380: a group paired before admission keeps syncing once its devices run this version: each
/// admits the devices the group lists the first time it opens it, and a stranger reads nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_group_from_before_admission_keeps_syncing_after_the_upgrade() {
    let (folder_a, folder_b, folder_c) =
        (config(OAuthConfig::default()), config(OAuthConfig::default()), config(OAuthConfig::default()));
    let lookup = MemoryLookup::new();
    let before = |folder: &TestConfig| {
        let (directory, lookup) = (folder.support_directory.clone(), lookup.clone());
        async move { PeerSync::open_on(&directory, Network::BeforeAdmission(lookup)).await.unwrap() }
    };
    let (a, b) = (before(&folder_a).await, before(&folder_b).await);
    let namespace = a.create_group().await.unwrap();
    assert!(a.set_trusted("alice@example.com", true, 1_000).await.unwrap());
    b.join_legacy(&a.legacy_ticket().await.unwrap()).await.unwrap();
    let (id_a, id_b) = (a.status().await.endpoint_id, b.status().await.endpoint_id);
    until("B to get A's entries", &b, |snapshot| trusted(snapshot, "alice@example.com").is_some()).await;
    let paired = until("A to see B", &a, |snapshot| snapshot.devices.contains_key(&id_b)).await;
    assert!(paired.admitted.is_empty(), "devices from before MS-380 admit no one");
    a.shutdown().await;
    b.shutdown().await;

    let (a, b) = (open(&folder_a, &lookup).await, open(&folder_b, &lookup).await);
    let both = |snapshot: &Snapshot| snapshot.admitted.contains_key(&id_a) && snapshot.admitted.contains_key(&id_b);
    until("A to admit both", &a, both).await;
    until("B to admit both", &b, both).await;
    assert!(a.set_trusted("bob@example.com", true, 2_000).await.unwrap());
    until("B to get A's change after the upgrade", &b, |snapshot| trusted(snapshot, "bob@example.com").is_some()).await;
    assert!(b.set_trusted("carol@example.com", true, 2_100).await.unwrap());
    until("A to get B's change after the upgrade", &a, |snapshot| trusted(snapshot, "carol@example.com").is_some()).await;

    let c = open(&folder_c, &lookup).await;
    c.watch(&namespace, vec![a.loopback_addr(), b.loopback_addr()]).await.unwrap();
    reads_nothing(&c, Duration::from_secs(2)).await;
    a.shutdown().await;
    b.shutdown().await;
    c.shutdown().await;
}

/// MS-376 on MS-380's door: a pairing code admits one device, once; a used, forged or old-style
/// one admits nobody, and a device that holds the group's write key without a code reads nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pairing_code_admits_one_device_once() {
    let folders = [(); 4].map(|()| config(OAuthConfig::default()));
    let lookup = MemoryLookup::new();
    let (a, b) = (open(&folders[0], &lookup).await, open(&folders[1], &lookup).await);
    let (c, d) = (open(&folders[2], &lookup).await, open(&folders[3], &lookup).await);
    let namespace = a.create_group().await.unwrap();
    assert!(a.set_trusted("alice@example.com", true, 1_000).await.unwrap());
    let (code, _) = a.invite().await.unwrap();
    assert_eq!(a.open_invites(), 1);
    b.join(&code).await.unwrap();
    assert_eq!(a.open_invites(), 0);
    let (id_b, id_c, id_d) = (b.status().await.endpoint_id, c.status().await.endpoint_id, d.status().await.endpoint_id);
    until("B to get A's entries", &b, |snapshot| trusted(snapshot, "alice@example.com").is_some()).await;
    until("A to admit B", &a, |snapshot| snapshot.admitted.contains_key(&id_b)).await;

    let used = c.join(&code).await.unwrap_err().to_string();
    assert!(used.contains("used already"), "{used}");
    let forged = Code::new(a.loopback_addr(), &namespace, &[7; 32]).to_string();
    assert!(c.join(&forged).await.is_err());
    let old = c.join(&a.legacy_ticket().await.unwrap()).await.unwrap_err().to_string();
    assert!(old.contains("old device sync ticket"), "{old}");
    // D holds the write key, as an old ticket gave it, but nobody admitted it.
    d.join_legacy(&a.legacy_ticket().await.unwrap()).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(trusted(&d.snapshot().await.unwrap(), "alice@example.com"), None, "D read the group without a code");
    let admitted = a.snapshot().await.unwrap().admitted;
    assert!(!admitted.contains_key(&id_c) && !admitted.contains_key(&id_d));

    for sync in [a, b, c, d] {
        sync.shutdown().await;
    }
}

/// MS-396: removing a device shuts it out of every device that heard of the removal, its open
/// connections both ways included: it gets none of the group's new entries, its own reach
/// nobody, and the others keep syncing. Pairing it again brings it back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_device_is_shut_out_until_paired_again() {
    let folders = [(); 3].map(|()| config(OAuthConfig::default()));
    let lookup = MemoryLookup::new();
    let (a, b, c) = (open(&folders[0], &lookup).await, open(&folders[1], &lookup).await, open(&folders[2], &lookup).await);
    a.create_group().await.unwrap();
    assert!(a.set_trusted("alice@example.com", true, 1_000).await.unwrap());
    b.join(&a.invite().await.unwrap().0).await.unwrap();
    c.join(&a.invite().await.unwrap().0).await.unwrap();
    let (id_a, id_b, id_c) = (a.status().await.endpoint_id, b.status().await.endpoint_id, c.status().await.endpoint_id);
    let all = |snapshot: &Snapshot| [&id_a, &id_b, &id_c].iter().all(|id| snapshot.admitted.contains_key(*id));
    for sync in [&a, &b, &c] {
        until("every device to admit all three", sync, all).await;
    }
    // Connected, live entries reach C.
    assert!(b.set_trusted("bob@example.com", true, 2_000).await.unwrap());
    until("C to get B's live change", &c, |snapshot| trusted(snapshot, "bob@example.com").is_some()).await;

    // Neither an unknown device nor this one can be removed.
    assert!(a.remove_device("not-a-device").await.is_err());
    assert!(a.remove_device(&id_a).await.is_err());

    a.remove_device(&id_c).await.unwrap();
    let removed = a.snapshot().await.unwrap();
    assert!(!removed.admitted.contains_key(&id_c));
    assert_eq!(removed.removed[&id_c].by, id_a);
    until("B to hear of the removal", &b, |snapshot| {
        snapshot.removed.contains_key(&id_c) && !snapshot.admitted.contains_key(&id_c)
    })
    .await;

    // A and B keep syncing; C, still connected to both a moment ago and now dialing past its own
    // gate, gets nothing new, and what it writes with the group's key it still holds reaches
    // neither.
    c.dial_anyone();
    assert!(a.set_trusted("carol@example.com", true, 3_000).await.unwrap());
    until("B to get A's change after the removal", &b, |snapshot| trusted(snapshot, "carol@example.com").is_some()).await;
    assert!(c.set_trusted("mallory@example.com", true, 3_100).await.unwrap());
    c.realign().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let on_c = c.snapshot().await.unwrap();
    assert_eq!(trusted(&on_c, "carol@example.com"), None, "C got an entry written after its removal");
    for sync in [&a, &b] {
        assert_eq!(trusted(&sync.snapshot().await.unwrap(), "mallory@example.com"), None, "C's entry reached the group");
    }

    // Paired again with a code of B's, C is admitted anew and catches up.
    c.join(&b.invite().await.unwrap().0).await.unwrap();
    until("C to catch up once paired again", &c, |snapshot| trusted(snapshot, "carol@example.com").is_some()).await;
    until("A to admit C again", &a, |snapshot| snapshot.admitted.contains_key(&id_c) && !snapshot.removed.contains_key(&id_c))
        .await;
    for sync in [a, b, c] {
        sync.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_process_holds_a_folder_and_reopens_it_as_it_was() {
    let folder = config(OAuthConfig::default());
    let lookup = MemoryLookup::new();
    let sync = open(&folder, &lookup).await;
    let namespace = sync.create_group().await.unwrap();
    assert!(sync.set_trusted("dave@example.com", true, 3_000).await.unwrap());
    sync.pause().await.unwrap();
    let before = sync.status().await;

    // A second open of the same folder (another app, the CLI) is refused while the first holds it.
    let second = PeerSync::open_on(&folder.support_directory, Network::Loopback(lookup.clone())).await;
    assert_eq!(second.err(), Some(PeerSyncError::Busy));

    // Once closed, the folder reopens as the same device in the same group, still paused.
    sync.shutdown().await;
    let sync = open(&folder, &lookup).await;
    let after = sync.status().await;
    assert_eq!(after.endpoint_id, before.endpoint_id);
    assert_eq!(after.namespace, Some(namespace.clone()));
    assert!(after.paused);
    let snapshot = sync.snapshot().await.unwrap();
    assert_eq!(trusted(&snapshot, "dave@example.com"), Some(Stamped { value: true, at: 3_000 }));
    assert!(snapshot.devices.contains_key(&after.endpoint_id));

    // A new group carries over what the old one held.
    let renewed = sync.create_group().await.unwrap();
    assert_ne!(renewed, namespace);
    assert_eq!(trusted(&sync.snapshot().await.unwrap(), "dave@example.com"), Some(Stamped { value: true, at: 3_000 }));
    sync.shutdown().await;
}

/// Closing sync releases the blob store's runtime and the endpoint's sockets (MS-378): pausing
/// and resuming device sync closes and reopens it, which before left another set of
/// `iroh-blob-store-*` threads and UDP sockets behind each time. Counts this process's threads
/// and sockets, so it reruns itself alone in a child process: the other tests open endpoints and
/// stores meanwhile.
#[cfg(unix)]
#[test]
fn closing_releases_threads_and_sockets() {
    const CHILD: &str = "MAILSTREAM_TEST_CLOSING_RELEASES";
    if std::env::var_os(CHILD).is_none() {
        let name = format!("{}::closing_releases_threads_and_sockets", module_path!().split_once("::").unwrap().1);
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([name.as_str(), "--exact", "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert!(output.status.success() && stdout.contains("1 passed"), "child run failed:\n{stdout}\n{stderr}");
        return;
    }
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).max_blocking_threads(2).enable_all().build().unwrap();
    runtime.block_on(async {
        let (folder_a, folder_b) = (config(OAuthConfig::default()), config(OAuthConfig::default()));
        let lookup = MemoryLookup::new();
        // B stays open and paired, so each time A opens it rejoins the group and reaches B.
        let b = open(&folder_b, &lookup).await;
        let a = open(&folder_a, &lookup).await;
        a.create_group().await.unwrap();
        b.join(&a.invite().await.unwrap().0).await.unwrap();
        let id_b = b.status().await.endpoint_id;
        until("A to see B", &a, |snapshot| snapshot.devices.contains_key(&id_b)).await;
        a.shutdown().await;
        // What the process holds with A closed once: everything lazily set up is there now.
        let before = settled(None).await;
        for round in 0..4 {
            let a = open(&folder_a, &lookup).await;
            assert!(a.set_setting("round", json!(round), 10_000 + round).await.unwrap());
            until("B to get A's round", &b, |snapshot| snapshot.settings.get("round").map(|setting| &setting.value) == Some(&json!(round))).await;
            a.shutdown().await;
        }
        let after = settled(Some(before)).await;
        assert!(after.0 <= before.0 && after.1 <= before.1, "(threads, sockets) grew from {before:?} to {after:?} closing A four more times");
        b.shutdown().await;
    });
}

/// This process's (threads, sockets) once they stop falling, or once they are back at `target`:
/// a closed store's threads and an endpoint's sockets go shortly after it closes.
#[cfg(unix)]
async fn settled(target: Option<(usize, usize)>) -> (usize, usize) {
    let start = Instant::now();
    let mut last = (threads(), sockets());
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let now = (threads(), sockets());
        let done = match target {
            Some(target) => now.0 <= target.0 && now.1 <= target.1,
            None => now == last,
        };
        if done || start.elapsed() > Duration::from_secs(15) {
            return now;
        }
        last = now;
    }
}

#[cfg(target_os = "linux")]
fn threads() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().count()
}

#[cfg(target_os = "macos")]
fn threads() -> usize {
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
    // SAFETY: `info` is a writable `proc_taskinfo` of `size` bytes.
    let written = unsafe { libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDTASKINFO, 0, (&raw mut info).cast(), size) };
    assert_eq!(written, size, "proc_pidinfo");
    info.pti_threadnum as usize
}

/// The sockets among this process's open files, of any kind.
#[cfg(unix)]
fn sockets() -> usize {
    let descriptors: Vec<i32> =
        std::fs::read_dir("/dev/fd").unwrap().filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok()).collect();
    descriptors
        .into_iter()
        .filter(|&fd| {
            let mut stat: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: `stat` is a writable `struct stat`; a descriptor closed meanwhile fails.
            unsafe { libc::fstat(fd, &mut stat) == 0 && stat.st_mode & libc::S_IFMT == libc::S_IFSOCK }
        })
        .count()
}

/// Reopening a replica whose `docs.redb` already has remote entries while `blobs/` lost them
/// (including `v1/admit/<issuer>`) must keep the issuer vouched and re-download the missing blobs
/// instead of stalling forever with `sent=0 recv=0` (MS-491).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reopen_recovers_missing_blobs_and_persists_vouched_issuer() {
    let (folder_a, folder_b) = (config(OAuthConfig::default()), config(OAuthConfig::default()));
    let lookup = MemoryLookup::new();
    let a = open(&folder_a, &lookup).await;
    let b = open(&folder_b, &lookup).await;

    a.create_group().await.unwrap();
    assert!(a.set_trusted("alice@example.com", true, 1_000).await.unwrap());
    assert!(a.set_setting("autoRead.days", json!(4), 1_000).await.unwrap());
    b.join(&a.invite().await.unwrap().0).await.unwrap();
    let id_a = a.status().await.endpoint_id;
    until("B to get A's entries", &b, |snapshot| {
        trusted(snapshot, "alice@example.com").is_some()
            && snapshot.settings.contains_key("autoRead.days")
            && snapshot.devices.contains_key(&id_a)
    })
    .await;
    b.shutdown().await;

    // Wipe B's blob store while keeping docs.redb and sync.json: every remote entry is now in
    // docs.redb with a missing blob, including A's admission and device description.
    std::fs::remove_dir_all(folder_b.support_directory.join("peer-sync").join("blobs")).unwrap();

    let b = open(&folder_b, &lookup).await;
    let recovered = until("B to recover missing blobs from A after reopen", &b, |snapshot| {
        trusted(snapshot, "alice@example.com") == Some(Stamped { value: true, at: 1_000 })
            && snapshot.settings.get("autoRead.days") == Some(&Stamped { value: json!(4), at: 1_000 })
            && snapshot.devices.contains_key(&id_a)
            && snapshot.admitted.contains_key(&id_a)
    })
    .await;
    assert!(recovered.pending.is_empty(), "all missing blobs recovered: {recovered:#?}");
    a.shutdown().await;
    b.shutdown().await;
}

async fn open_as(config: &TestConfig, lookup: &MemoryLookup, network: fn(MemoryLookup) -> Network) -> PeerSync {
    let sync = PeerSync::open_on(&config.support_directory, network(lookup.clone())).await.unwrap();
    lookup.add_endpoint_info(sync.loopback_addr());
    sync
}

/// MS-530: two devices with the Loro replica sync over it. Whatever B's replica holds under A's
/// endpoint id came over Loro: iroh-docs knows A by its docs author, and copying iroh-docs' values
/// into the replica keeps that author.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn devices_with_loro_sync_over_it() {
    let (folder_a, folder_b) = (config(OAuthConfig::default()), config(OAuthConfig::default()));
    let lookup = MemoryLookup::new();
    let a = open(&folder_a, &lookup).await;
    let b = open(&folder_b, &lookup).await;
    a.create_group().await.unwrap();
    b.join(&a.invite().await.unwrap().0).await.unwrap();
    assert!(a.set_trusted("alice@example.com", true, 1_000).await.unwrap());

    let id_a = a.status().await.endpoint_id;
    let start = Instant::now();
    while !b.loro_entries("v1/trusted/").iter().any(|entry| entry.author == id_a) {
        assert!(start.elapsed() < Duration::from_secs(20), "B's replica never got A's own write");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let snapshot = until("B to read it", &b, |snapshot| trusted(snapshot, "alice@example.com").is_some()).await;
    assert_eq!(trusted(&snapshot, "alice@example.com"), Some(Stamped { value: true, at: 1_000 }));
    assert!(!snapshot.devices[&id_a].outdated());
    let id_b = b.status().await.endpoint_id;
    until("A to see B", &a, |snapshot| snapshot.devices.contains_key(&id_b)).await;

    // Both speak Loro: neither dials the other over iroh-docs any more, and a change still crosses.
    a.realign().await;
    b.realign().await;
    assert!(!a.docs_dialing() && !b.docs_dialing());
    assert!(b.set_setting("autoRead.days", json!(7), 2_000).await.unwrap());
    let seen = until("A to get B's change over Loro", &a, |snapshot| snapshot.settings.contains_key("autoRead.days")).await;
    assert_eq!(seen.settings["autoRead.days"], Stamped { value: json!(7), at: 2_000 });
    a.shutdown().await;
    b.shutdown().await;
}

/// MS-530: a device from before Loro and one with it, in one group, sync both ways over iroh-docs,
/// and the new one lists the old one as needing an update (MS-529).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_from_before_loro_keeps_syncing_and_shows_as_outdated() {
    let (folder_new, folder_old) = (config(OAuthConfig::default()), config(OAuthConfig::default()));
    let lookup = MemoryLookup::new();
    let new = open(&folder_new, &lookup).await;
    let old = open_as(&folder_old, &lookup, Network::DocsOnly).await;
    new.create_group().await.unwrap();
    old.join(&new.invite().await.unwrap().0).await.unwrap();
    let id_old = old.status().await.endpoint_id;

    assert!(new.set_trusted("alice@example.com", true, 1_000).await.unwrap());
    assert!(old.set_setting("autoRead.days", json!(5), 2_000).await.unwrap());
    until("the old device to get the new one's write", &old, |snapshot| trusted(snapshot, "alice@example.com").is_some()).await;
    let seen = until("the new device to get the old one's write", &new, |snapshot| {
        snapshot.settings.contains_key("autoRead.days") && snapshot.devices.contains_key(&id_old)
    })
    .await;
    assert_eq!(seen.settings["autoRead.days"], Stamped { value: json!(5), at: 2_000 });
    assert!(seen.devices[&id_old].outdated(), "it speaks no loro/1");
    assert!(old.loro_entries("v1/").is_empty(), "a device from before MS-530 has no replica");
    new.realign().await;
    assert!(new.docs_dialing(), "a device of the group speaks iroh-docs only");
    new.shutdown().await;
    old.shutdown().await;
}

/// MS-530: opening a group from before Loro copies what iroh-docs holds into the new replica.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn opening_a_group_from_before_loro_copies_it_into_the_replica() {
    let folder = config(OAuthConfig::default());
    let lookup = MemoryLookup::new();
    let old = open_as(&folder, &lookup, Network::DocsOnly).await;
    old.create_group().await.unwrap();
    assert!(old.set_setting("autoRead.days", json!(3), 1_000).await.unwrap());
    assert!(old.set_trusted("bob@example.com", false, 1_500).await.unwrap());
    old.shutdown().await;

    let new = open(&folder, &lookup).await;
    let copied: Vec<String> = new.loro_entries("v1/").into_iter().map(|entry| entry.key).collect();
    assert!(copied.contains(&"v1/setting/autoRead.days".to_string()), "{copied:?}");
    assert!(copied.contains(&"v1/trusted/bob@example.com".to_string()), "{copied:?}");
    let snapshot = new.snapshot().await.unwrap();
    assert_eq!(snapshot.settings["autoRead.days"], Stamped { value: json!(3), at: 1_000 });
    new.shutdown().await;
}

/// MS-529: a device record from before versions were recorded reads as outdated, so its device is
/// asked to update; one listing every protocol this build speaks does not.
#[test]
fn a_device_record_without_this_builds_protocols_is_outdated() {
    use crate::peer_sync::{Device, PROTOCOLS};

    let old: Device = serde_json::from_str(r#"{"name":"Pixel","platform":"android","lastSeen":1}"#).unwrap();
    assert!(old.outdated());
    let current = Device { protocols: PROTOCOLS.iter().map(|p| p.to_string()).collect(), ..old.clone() };
    assert!(!current.outdated());
    let partial = Device { protocols: vec!["docs/0".into()], ..old };
    assert!(partial.outdated());
}

/// Joining a group that already holds many entries used to wedge sync for good: the docs actor
/// waited on the live actor, the live actor on the events `follow` had not taken, and `follow`
/// on a read only the docs actor could answer. 300 entries already wedged it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "slow: ~7 s of loopback sync; CI's engine-slow-tests runs it"]
async fn slow_joining_a_group_with_many_entries_takes_them_all_and_stays_responsive() {
    use crate::tagging::{Category, SyncedTag};

    const TAGS: usize = 300;
    let (folder_a, folder_b) = (config(OAuthConfig::default()), config(OAuthConfig::default()));
    let lookup = MemoryLookup::new();
    let a = open(&folder_a, &lookup).await;
    let b = open(&folder_b, &lookup).await;
    a.create_group().await.unwrap();
    let tag = SyncedTag { category: Category::Newsletter, to_respond: false, labels: Vec::new(), waiting_until: None, manual: false };
    let writes = (0..TAGS).map(|n| (format!("<msg-{n}@mail.example.com>"), Some(tag.clone()), 1_000)).collect();
    a.set_tags(writes).await.unwrap();

    b.join(&a.invite().await.unwrap().0).await.unwrap();
    let start = Instant::now();
    loop {
        let tags = tokio::time::timeout(Duration::from_secs(3), b.tags_snapshot())
            .await
            .expect("B's sync stopped answering while taking the group's entries")
            .unwrap()
            .tags;
        if tags.len() == TAGS {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "B took {} of {TAGS} tags", tags.len());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let status = tokio::time::timeout(Duration::from_secs(3), b.status()).await.expect("B's status stopped answering");
    assert!(status.namespace.is_some());
    a.shutdown().await;
    b.shutdown().await;
}

/// MS-503: conversation tags (including `<msg@id>` and `/` fallback keys), tombstones and
/// `v1/tag-epoch` sync between paired replicas, survive `create_group` carryover (dropping
/// pre-epoch tags), and stay isolated from `core_snapshot()`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tags_and_retag_epoch_sync_with_special_keys_and_reset_carryover() {
    use crate::tagging::{Category, SyncedTag};

    let (folder_a, folder_b) = (config(OAuthConfig::default()), config(OAuthConfig::default()));
    let lookup = MemoryLookup::new();
    let a = open(&folder_a, &lookup).await;
    let b = open(&folder_b, &lookup).await;

    a.create_group().await.unwrap();
    b.join(&a.invite().await.unwrap().0).await.unwrap();

    let msg_key = "<msg/special+1@mail.example.com>";
    let fallback_key = "me@gmail.com/INBOX/42";
    let tag_a = SyncedTag {
        category: Category::People,
        to_respond: true,
        labels: vec!["Finance".into(), "Tax".into()],
        waiting_until: Some(850_000_000.0),
        manual: true,
    };
    let tag_b = SyncedTag {
        category: Category::Invitation,
        to_respond: false,
        labels: vec!["Travel".into()],
        waiting_until: None,
        manual: false,
    };
    assert!(a.set_tag(msg_key, Some(tag_a.clone()), 1_000).await.unwrap());
    assert!(a.set_tag(fallback_key, Some(tag_b.clone()), 1_500).await.unwrap());
    // Older write is rejected.
    assert!(!a.set_tag(msg_key, None, 999).await.unwrap());

    let seen_b = until("B to receive both tags", &b, |s| {
        s.tags.get(msg_key).and_then(|t| t.value.as_ref()) == Some(&tag_a)
            && s.tags.get(fallback_key).and_then(|t| t.value.as_ref()) == Some(&tag_b)
    })
    .await;
    assert_eq!(seen_b.tags[msg_key].at, 1_000);
    assert_eq!(seen_b.tags[fallback_key].at, 1_500);

    // `core_snapshot()` skips tags while `tags_snapshot()` reads them.
    let core = b.core_snapshot().await.unwrap();
    assert!(core.tags.is_empty());
    assert_eq!(core.tag_epoch, None);
    let tags_only = b.tags_snapshot().await.unwrap();
    assert_eq!(tags_only.tags.len(), 2);

    // Tombstone + retag epoch sync to B.
    assert!(a.set_tag(msg_key, None, 2_000).await.unwrap());
    assert!(a.set_tag_epoch(3_000).await.unwrap());
    assert!(a.set_tag(fallback_key, Some(tag_a.clone()), 3_500).await.unwrap());
    let after_epoch = until("B to receive tombstone, epoch and post-epoch tag", &b, |s| {
        s.tag_epoch == Some(3_000)
            && s.tags.get(msg_key) == Some(&Stamped { value: None, at: 2_000 })
            && s.tags.get(fallback_key) == Some(&Stamped { value: Some(tag_a.clone()), at: 3_500 })
    })
    .await;
    assert_eq!(after_epoch.tag_epoch, Some(3_000));

    // `create_group` (sync.reset) carries over `tag_epoch` and post-epoch tags, dropping pre-epoch ones.
    a.create_group().await.unwrap();
    let carried = a.tags_snapshot().await.unwrap();
    assert_eq!(carried.tag_epoch, Some(3_000));
    assert!(!carried.tags.contains_key(msg_key), "pre-epoch tag should not be carried over");
    assert_eq!(carried.tags.get(fallback_key), Some(&Stamped { value: Some(tag_a), at: 3_500 }));

    a.shutdown().await;
    b.shutdown().await;
}

/// MS-505: `watch_network`'s foreground periodic reconcile automatically reconnects to a peer that
/// became reachable later (without `realign()` or the peer pushing), and pauses while backgrounded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn foreground_periodic_reconcile_reconnects_and_pauses_in_background() {
    let (folder_a, folder_b) = (config(OAuthConfig::default()), config(OAuthConfig::default()));
    let lookup_a = MemoryLookup::new();
    let (fg_tx, fg_rx) = tokio::sync::watch::channel(true);

    let a = PeerSync::open_with_reconcile_interval(
        &folder_a.support_directory,
        Network::Loopback(lookup_a.clone()),
        Some(fg_rx),
        Duration::from_millis(250),
    )
    .await
    .unwrap();
    let b = open(&folder_b, &lookup_a).await;

    a.create_group().await.unwrap();
    b.join(&a.invite().await.unwrap().0).await.unwrap();
    let b_id = b.loopback_addr().id;
    let id_b = b.status().await.endpoint_id;
    until("A sees B in group", &a, |snapshot| snapshot.devices.contains_key(&id_b)).await;
    // Background A, restart B on an isolated lookup (so B cannot dial A on its own), and write
    // a new entry on B. While A is backgrounded, periodic reconcile must stay paused.
    let _ = fg_tx.send(false);
    lookup_a.remove_endpoint_info(b_id);
    b.shutdown().await;
    let b = PeerSync::open_with_reconcile_interval(
        &folder_b.support_directory,
        Network::Loopback(MemoryLookup::new()),
        None,
        Duration::from_secs(3600),
    )
    .await
    .unwrap();
    lookup_a.set_endpoint_info(b.loopback_addr());
    assert!(b.set_trusted("while-bg@example.com", true, 5_000).await.unwrap());
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(
        trusted(&a.snapshot().await.unwrap(), "while-bg@example.com"),
        None,
        "periodic reconcile must stay paused while backgrounded"
    );

    // Returning A to foreground resumes periodic reconcile and pulls B's entry automatically.
    let _ = fg_tx.send(true);
    until("A's periodic foreground reconcile pulls B's update after foreground return", &a, |snapshot| {
        trusted(snapshot, "while-bg@example.com") == Some(Stamped { value: true, at: 5_000 })
    })
    .await;

    // While A stays in foreground, B pauses (dropping gossip), writes a new entry, and resumes on
    // its isolated lookup (unable to dial A): A's steady-state periodic tick pulls it on its own.
    b.pause().await.unwrap();
    assert!(b.set_trusted("steady-fg@example.com", true, 6_000).await.unwrap());
    b.resume().await.unwrap();
    until("A's steady-state periodic foreground tick pulls B's update", &a, |snapshot| {
        trusted(snapshot, "steady-fg@example.com") == Some(Stamped { value: true, at: 6_000 })
    })
    .await;

    a.shutdown().await;
    b.shutdown().await;
}

/// MS-509: unified `v1/state/<domain>/<hash>` channel supports arbitrary logical keys, LWW writes,
/// tombstones, `merge`, and `create_group` carryover without affecting `core_snapshot`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unified_user_state_channel_syncs_lww_tombstones_merge_and_reset_carryover() {
    let lookup = MemoryLookup::new();
    let (folder_a, folder_b) = (config(OAuthConfig::default()), config(OAuthConfig::default()));
    let a = open(&folder_a, &lookup).await;
    let b = open(&folder_b, &lookup).await;

    a.create_group().await.unwrap();
    b.join(&a.invite().await.unwrap().0).await.unwrap();

    let started_key = "me@gmail.com\u{1F}thread/with+slashes==";
    let cal_key = "me@gmail.com\u{1F}en.usa#holiday@group.v.calendar.google.com";
    let auto_key = "<msg/42@mail.example.com>";

    let written = a
        .set_states(vec![
            ("started".into(), started_key.into(), Some(json!(true)), 1_000),
            ("calendar".into(), cal_key.into(), Some(json!(false)), 1_100),
            ("autoread".into(), auto_key.into(), Some(json!(true)), 1_200),
        ])
        .await
        .unwrap();
    assert_eq!(written.len(), 3);
    // Older write is rejected by LWW.
    assert!(!a.set_state("calendar", cal_key, Some(json!(true)), 1_050).await.unwrap());
    // `core_snapshot` stays O(1) and skips `v1/state/*`.
    assert!(a.core_snapshot().await.unwrap().states.is_empty());

    until("B to receive all three v1/state domains", &b, |snapshot| {
        snapshot.states.get("started").and_then(|m| m.get(started_key))
            == Some(&Stamped { value: Some(json!(true)), at: 1_000 })
            && snapshot.states.get("calendar").and_then(|m| m.get(cal_key))
                == Some(&Stamped { value: Some(json!(false)), at: 1_100 })
            && snapshot.states.get("autoread").and_then(|m| m.get(auto_key))
                == Some(&Stamped { value: Some(json!(true)), at: 1_200 })
    })
    .await;

    // B writes a newer tombstone for `started` and toggles `calendar` back to true.
    assert!(b.set_state("started", started_key, None, 2_000).await.unwrap());
    assert!(b.set_state("calendar", cal_key, Some(json!(true)), 2_100).await.unwrap());

    until("A to observe B's tombstone and newer calendar choice", &a, |snapshot| {
        snapshot.states.get("started").and_then(|m| m.get(started_key))
            == Some(&Stamped { value: None, at: 2_000 })
            && snapshot.states.get("calendar").and_then(|m| m.get(cal_key))
                == Some(&Stamped { value: Some(json!(true)), at: 2_100 })
    })
    .await;

    // `merge` applies newer incoming states and ignores older ones.
    let mut incoming = Snapshot::default();
    incoming.states.entry("calendar".into()).or_default().insert(
        cal_key.into(),
        Stamped { value: Some(json!(false)), at: 1_500 }, // older than 2_100 -> ignored
    );
    incoming.states.entry("autoread".into()).or_default().insert(
        "<merged@example.com>".into(),
        Stamped { value: Some(json!(true)), at: 2_500 },
    );
    assert!(a.merge(&incoming).await.unwrap());
    let states_a = a.states_snapshot().await.unwrap();
    assert_eq!(
        states_a.entries["calendar"].get(cal_key),
        Some(&Stamped { value: Some(json!(true)), at: 2_100 })
    );
    assert_eq!(
        states_a.entries["autoread"].get("<merged@example.com>"),
        Some(&Stamped { value: Some(json!(true)), at: 2_500 })
    );

    // `create_group` (sync.reset) carries over `v1/state/*`.
    a.create_group().await.unwrap();
    let carried = a.states_snapshot().await.unwrap();
    assert_eq!(carried.entries["started"].get(started_key), Some(&Stamped { value: None, at: 2_000 }));
    assert_eq!(carried.entries["calendar"].get(cal_key), Some(&Stamped { value: Some(json!(true)), at: 2_100 }));
    assert_eq!(
        carried.entries["autoread"].get("<merged@example.com>"),
        Some(&Stamped { value: Some(json!(true)), at: 2_500 })
    );

    a.shutdown().await;
    b.shutdown().await;
}
