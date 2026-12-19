//! Synthetic fixture data for `--seed` runs and headless `cargo test` verification.
//!
//! Writes a realistic Gmail + Outlook dataset (mail, Smart Inbox bundles, waiting-on-you items,
//! rich HTML + plain-text threads, Google Chat spaces, Calendar events, settings) into an isolated
//! temporary directory under `/tmp` and activates `mailstream_engine::shots` so no real accounts,
//! Keychain entries or personal mail are ever touched.

#![cfg(any(feature = "seed", test))]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{Duration, Local, NaiveTime, TimeZone};
use mailstream_engine::cache::{CachedListing, MailCache};
use mailstream_engine::chat_model::{ChatAccount, ChatMessagePage, ChatSpaceKey, ChatSpaceList};
use mailstream_engine::model::{Account, Envelope, Mailbox, MailboxKey, MessageContent, MessageRef};
use serde_json::{Value, json};

const REFERENCE: f64 = 978_307_200.0;
const GMAIL: &str = "sam@example.com";
const OUTLOOK: &str = "sam.lee@contoso.example";
const ME: &str = "Sam Lee";

fn parse<T: serde::de::DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).expect("synthetic fixture matches engine model")
}

fn person(name: &str, email: &str) -> Value {
    json!({ "name": name, "email": email })
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
        - REFERENCE
}

fn at(days: i64, hour: u32, minute: u32) -> f64 {
    let day = Local::now().date_naive() + Duration::days(days);
    let time = day.and_time(NaiveTime::from_hms_opt(hour, minute, 0).expect("valid time"));
    let local = Local
        .from_local_datetime(&time)
        .earliest()
        .expect("local datetime");
    local.timestamp() as f64 - REFERENCE
}

fn day_str(days: i64) -> String {
    (Local::now().date_naive() + Duration::days(days))
        .format("%Y-%m-%d")
        .to_string()
}

/// Initializes an isolated temp folder under `/tmp`, seeds synthetic mail/chat/calendar/settings,
/// and starts `mailstream_engine::shots` before `Mailstream::new()` is called.
pub fn init_isolated_seed(tag: &str) -> PathBuf {
    #[cfg(target_os = "macos")]
    let base = PathBuf::from("/tmp");
    #[cfg(not(target_os = "macos"))]
    let base = std::env::temp_dir();

    let home = base.join(format!("mailstream-nsh-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).expect("create isolated seed dir");

    #[cfg(unix)]
    unsafe {
        #[cfg(target_os = "macos")]
        std::env::set_var("HOME", &home);
        #[cfg(not(target_os = "macos"))]
        {
            std::env::set_var("XDG_DATA_HOME", home.join("data"));
            std::env::set_var("XDG_CACHE_HOME", home.join("cache"));
        }
    }

    #[cfg(target_os = "windows")]
    let (support, cache) = (home.join("support"), home.join("cache"));
    #[cfg(not(target_os = "windows"))]
    let (support, cache) = (
        mailstream_engine::support_directory(),
        mailstream_engine::cache_directory(),
    );

    write_fixture(&support, &cache);
    mailstream_engine::shots::start_in(&support, Some(&cache));
    home
}

fn write_fixture(support: &Path, cache_dir: &Path) {
    std::fs::create_dir_all(support).expect("support dir");
    std::fs::create_dir_all(cache_dir).expect("cache dir");

    let accounts_json = json!([
        {
            "id": GMAIL,
            "provider": "google",
            "label": "Personal",
            "displayName": ME,
            "scopes": [
                "openid",
                "email",
                "profile",
                "https://mail.google.com/",
                "https://www.googleapis.com/auth/chat.messages.readonly",
                "https://www.googleapis.com/auth/calendar.readonly",
                "https://www.googleapis.com/auth/calendar.events",
                "https://www.googleapis.com/auth/calendar.calendarlist",
            ],
        },
        {
            "id": OUTLOOK,
            "provider": "microsoft",
            "label": "Work",
            "displayName": ME,
            "scopes": [
                "openid",
                "email",
                "profile",
                "offline_access",
                "https://graph.microsoft.com/Mail.ReadWrite",
                "https://graph.microsoft.com/Calendars.ReadWrite",
            ],
        },
    ]);
    std::fs::write(
        support.join("accounts.json"),
        serde_json::to_string_pretty(&accounts_json).expect("encode accounts"),
    )
    .expect("write accounts.json");

    let settings = json!({
        "aiTagging.enabled": true,
        "aiTagging.ompPath": "/nonexistent/nsh-seed-omp",
        "remoteContent.trustedSenders": ["jordan.park@northwind.example"],
    });
    std::fs::write(
        support.join("settings.json"),
        serde_json::to_string_pretty(&settings).expect("encode settings"),
    )
    .expect("write settings.json");

    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("seed runtime");
    rt.block_on(async {
        let db = MailCache::new(support.join("mail.db"), cache_dir.to_path_buf());
        write_mail(&db, cache_dir);
        write_chat(&db, cache_dir);
        write_calendar(&db);
        db.flush().await;
    });
}

struct SeedMsg {
    account: &'static str,
    mailbox: &'static str,
    id: &'static str,
    thread: &'static str,
    from: (&'static str, &'static str),
    to: (&'static str, &'static str),
    cc: &'static [(&'static str, &'static str)],
    subject: &'static str,
    mins_ago: f64,
    unread: bool,
    starred: bool,
    text: &'static str,
    html: Option<String>,
    attachments: &'static [(&'static str, &'static str, i64)],
    invitation: Option<Value>,
    tag: Option<(&'static str, bool, &'static [&'static str])>,
}

/// Encodes a valid solid-colour RGB PNG in pure std (uncompressed zlib block), used for synthetic
/// `mscid://` inline images and image attachment thumbnails without extra dependencies.
fn solid_png(width: u32, height: u32, r: u8, g: u8, b: u8) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    fn adler32(bytes: &[u8]) -> u32 {
        let (mut a, mut b) = (1u32, 0u32);
        for &byte in bytes {
            a = (a + u32::from(byte)) % 65_521;
            b = (b + a) % 65_521;
        }
        (b << 16) | a
    }
    fn chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(tag);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }

    let mut raw = Vec::with_capacity((height as usize) * (1 + (width as usize) * 3));
    for y in 0..height {
        raw.push(0);
        let shade = ((y * 32) / height.max(1)) as u8;
        for _ in 0..width {
            raw.push(r.saturating_sub(shade));
            raw.push(g.saturating_sub(shade / 2));
            raw.push(b);
        }
    }
    let mut zlib = vec![0x78, 0x01];
    let mut pos = 0;
    while pos < raw.len() {
        let take = (raw.len() - pos).min(65_535);
        let last = pos + take == raw.len();
        zlib.push(u8::from(last));
        let len = take as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(&raw[pos..pos + take]);
        pos += take;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut png, b"IHDR", &ihdr);
    chunk(&mut png, b"IDAT", &zlib);
    chunk(&mut png, b"IEND", &[]);
    png
}

fn long_newsletter_html(inline_banner_url: &str) -> String {
    let mut body = format!(
        "<!doctype html><html><body style=\"font-family:-apple-system,system-ui,sans-serif;\">\
         <h2 style=\"margin:0 0 8px 0;color:#b45309;\">Rust Weekly #592</h2>\
         <img src=\"{inline_banner_url}\" alt=\"Inline issue banner\" style=\"display:block;width:100%;height:72px;object-fit:cover;border-radius:8px;margin:8px 0 12px 0;\" />\
         <img src=\"https://rustweekly.example/issues/592/hero.png\" alt=\"Remote hero\" style=\"display:block;max-width:100%;margin-bottom:10px;\" />\
         <p>Highlights from this week in systems &amp; UI engineering (<a href=\"https://rustweekly.example/issues/592\">read online</a>):</p>"
    );
    for i in 1..=14 {
        body.push_str(&format!(
            "<section style=\"margin:14px 0;padding:12px 14px;border:1px solid #e4ddd4;border-radius:8px;\">\
             <h3 style=\"margin:0 0 6px 0;font-size:15px;\">Article #{i}: Native Shell &amp; 120Hz Rendering Notes</h3>\
             <p style=\"margin:0 0 6px 0;\">Fine-grained signals in Rust avoid full-tree reconciliation while keeping AppKit, UIKit, GTK4, and Win32 surfaces synchronized with zero-copy Taffy layout passes.</p>\
             <p style=\"margin:0;color:#7a6f67;font-size:12.5px;\">Section {i} of 14 · Benchmark delta: -1.8 ms p99 frame interval.</p>\
             </section>"
        ));
    }
    body.push_str(
        "<footer style=\"margin-top:16px;padding-top:12px;border-top:1px solid #e4ddd4;color:#7a6f67;\">\
         End of Issue #592 — Full Archive\
         </footer></body></html>",
    );
    body
}

fn write_mail(db: &MailCache, cache_dir: &Path) {
    let t = now();
    // Seed a real cached inline image for `mscid://` testing (`InlineParts::Served`).
    let parts_dir = MailCache::parts_folder(cache_dir);
    let inline_msg_dir = parts_dir.join("a1b2c3d4");
    let _ = std::fs::create_dir_all(&inline_msg_dir);
    let _ = std::fs::write(inline_msg_dir.join("banner.png"), solid_png(320, 72, 217, 107, 67));
    let inline_banner_url = format!("{}a1b2c3d4/banner.png", MailCache::folder_url(&parts_dir));

    let cache_accounts: Vec<Account> = [(GMAIL, "google", "Personal"), (OUTLOOK, "microsoft", "Work")]
        .into_iter()
        .map(|(id, provider, label)| {
            parse(json!({
                "name": id,
                "label": label,
                "provider": provider,
                "identity": { "name": ME, "email": id },
            }))
        })
        .collect();
    db.save_accounts(&cache_accounts);

    let gmail_boxes: Vec<Mailbox> = vec![
        parse(json!({ "account": GMAIL, "id": "INBOX", "name": "Inbox", "role": "inbox", "unread": 4, "total": 9 })),
        parse(json!({ "account": GMAIL, "id": "STARRED", "name": "Starred", "role": "starred", "unread": 1, "total": 2 })),
        parse(json!({ "account": GMAIL, "id": "SENT", "name": "Sent", "role": "sent" })),
        parse(json!({ "account": GMAIL, "id": "DRAFT", "name": "Drafts", "role": "drafts" })),
        parse(json!({ "account": GMAIL, "id": "ALL", "name": "All Mail", "role": "all" })),
        parse(json!({ "account": GMAIL, "id": "SPAM", "name": "Spam", "role": "junk" })),
        parse(json!({ "account": GMAIL, "id": "TRASH", "name": "Trash", "role": "trash" })),
        parse(json!({ "account": GMAIL, "id": "Design Reviews", "name": "Design Reviews", "role": "other", "unread": 1, "total": 2 })),
        // Mailstream's own synced AI category / waiting / topic labels — must be filtered out of sidebar folders.
        parse(json!({ "account": GMAIL, "id": "Label_ms_root", "name": "Mailstream", "role": "other" })),
        parse(json!({ "account": GMAIL, "id": "Label_ms_fin", "name": "Mailstream/Finance", "role": "other", "unread": 2, "total": 5 })),
        parse(json!({ "account": GMAIL, "id": "Label_ms_work", "name": "Mailstream/Engineering", "role": "other", "unread": 1, "total": 3 })),
        parse(json!({ "account": GMAIL, "id": "Label_ms_people", "name": "People", "role": "other" })),
        parse(json!({ "account": GMAIL, "id": "Label_ms_notif", "name": "Notifications", "role": "other" })),
        parse(json!({ "account": GMAIL, "id": "Label_ms_news", "name": "Newsletters", "role": "other" })),
        parse(json!({ "account": GMAIL, "id": "Label_ms_inv", "name": "Invitations", "role": "other" })),
        parse(json!({ "account": GMAIL, "id": "Label_ms_wait", "name": "Waiting on you", "role": "other" })),
    ];
    db.save_mailboxes(&gmail_boxes, GMAIL);

    let outlook_boxes: Vec<Mailbox> = vec![
        parse(json!({ "account": OUTLOOK, "id": "AAMk-inbox", "name": "Inbox", "role": "inbox", "unread": 1, "total": 1 })),
        parse(json!({ "account": OUTLOOK, "id": "AAMk-sent", "name": "Sent", "role": "sent" })),
        parse(json!({ "account": OUTLOOK, "id": "AAMk-archive", "name": "Archive", "role": "archive" })),
        parse(json!({ "account": OUTLOOK, "id": "AAMk-trash", "name": "Trash", "role": "trash" })),
    ];
    db.save_mailboxes(&outlook_boxes, OUTLOOK);

    let messages = vec![
        SeedMsg {
            account: GMAIL,
            mailbox: "INBOX",
            id: "m-design-1",
            thread: "t-design",
            from: ("Jordan Park", "jordan.park@northwind.example"),
            to: (ME, GMAIL),
            cc: &[("Devon Kim", "devon@northwind.example")],
            subject: "Native Shell prototype review & Friday demo",
            mins_ago: 95.0,
            unread: false,
            starred: true,
            text: "Hey Sam,\n\nWe tried longbridge/nsh on macOS AppKit and the frame times stayed rock solid at 120 Hz. Attached the updated architecture notes.",
            html: Some(
                "<!doctype html><html><body><p>Hey Sam,</p><p>We tried <strong>longbridge/nsh</strong> on macOS AppKit and the frame times stayed rock solid at <strong>120 Hz</strong>. Attached the updated architecture notes.</p><p>Could you review the layout density before Friday's demo?</p></body></html>".to_owned(),
            ),
            attachments: &[
                ("nsh-architecture.pdf", "application/pdf", 248_320),
                ("layout-preview.png", "image/png", 18_400),
            ],
            invitation: None,
            tag: None,
        },
        SeedMsg {
            account: GMAIL,
            mailbox: "INBOX",
            id: "m-design-2",
            thread: "t-design",
            from: ("Devon Kim", "devon@northwind.example"),
            to: (ME, GMAIL),
            cc: &[("Jordan Park", "jordan.park@northwind.example")],
            subject: "Re: Native Shell prototype review & Friday demo",
            mins_ago: 36.0,
            unread: true,
            starred: true,
            text: "I verified the virtual list recycling and native WKWebView rendering too. Sam — can you sign off on the sidebar & reading pane proportions today?",
            html: Some(
                "<!doctype html><html><body><p>I verified the <code>virtual_list</code> recycling and native <code>WKWebView</code> rendering too.</p><div style=\"background:#f6efe6;border-left:3px solid #007aff;padding:10px 14px;border-radius:6px;margin:10px 0;\"><strong>Action needed:</strong> Sam — can you sign off on the sidebar &amp; reading pane proportions today?</div><blockquote class=\"gmail_quote\">On Thu, Jordan Park wrote: We tried longbridge/nsh on macOS AppKit...</blockquote></body></html>".to_owned(),
            ),
            attachments: &[],
            invitation: None,
            tag: None,
        },
        SeedMsg {
            account: GMAIL,
            mailbox: "INBOX",
            id: "m-design-3",
            thread: "t-design",
            from: (ME, GMAIL),
            to: ("Jordan Park", "jordan.park@northwind.example"),
            cc: &[("Devon Kim", "devon@northwind.example")],
            subject: "Re: Native Shell prototype review & Friday demo",
            mins_ago: 18.0,
            unread: false,
            starred: true,
            text: "Looks great! Let's lock the island padding at 10pt and verify uncapped WebView height before Friday's demo.",
            html: None,
            attachments: &[],
            invitation: None,
            tag: Some(("people", true, &["design", "nsh"])),
        },
        SeedMsg {
            account: OUTLOOK,
            mailbox: "AAMk-inbox",
            id: "m-q4",
            thread: "t-q4",
            from: ("Dana White", "dana@contoso.example"),
            to: (ME, OUTLOOK),
            cc: &[],
            subject: "Q4 Desktop & Mobile Roadmap Sign-off",
            mins_ago: 42.0,
            unread: true,
            starred: false,
            text: "Hi Sam,\n\nPlease confirm whether we are targeting macOS, Windows, Linux, iOS, and Android from one shared Rust UI crate next quarter.",
            html: Some(
                "<!doctype html><html><body><p>Hi Sam,</p><p>Please confirm whether we are targeting <strong>macOS, Windows, Linux, iOS, and Android</strong> from one shared Rust UI crate next quarter.</p><ul><li>Shared Turso local cache &amp; Rust Engine</li><li>Native platform views via Native Shell</li><li>Sub-8ms frame budget at 120fps</li></ul><p>Best,<br>Dana</p></body></html>".to_owned(),
            ),
            attachments: &[(
                "q4-roadmap.xlsx",
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                64_100,
            )],
            invitation: None,
            tag: Some(("people", true, &["roadmap"])),
        },
        SeedMsg {
            account: GMAIL,
            mailbox: "INBOX",
            id: "m-cjk",
            thread: "t-cjk",
            from: ("王小明", "xiaoming.wang@example.cn"),
            to: (ME, GMAIL),
            cc: &[],
            subject: "周末徒步路线确认",
            mins_ago: 130.0,
            unread: false,
            starred: false,
            text: "Sam 你好，\n\n周六上午 8:30 在北门集合，预计全程 12 公里，天气晴朗温度适宜。路线详情见 https://maps.example.cn/trail-12k 。需要我帮忙带能量胶吗？\n\n在 2026年12月7日 写道：\n> 周六几点在哪里集合？需要带什么装备吗？",
            html: None,
            attachments: &[],
            invitation: None,
            tag: Some(("people", false, &["weekend"])),
        },
        SeedMsg {
            account: GMAIL,
            mailbox: "INBOX",
            id: "m-priya",
            thread: "t-priya",
            from: ("Priya Shah", "priya@example.org"),
            to: (ME, GMAIL),
            cc: &[],
            subject: "Benchmark numbers from MacBook Pro M4",
            mins_ago: 260.0,
            unread: true,
            starred: false,
            text: "Quick update: cold launch dropped under 140 ms and idle RSS is 58 MB on the native AppKit backend.",
            html: Some(
                "<!doctype html><html><body><p>Quick update:</p><table style=\"border-collapse:collapse;width:100%;font-size:13px;\"><tr style=\"border-bottom:1px solid #ddd;\"><th align=\"left\" style=\"padding:6px;\">Metric</th><th align=\"right\" style=\"padding:6px;\">NSH AppKit</th></tr><tr><td style=\"padding:6px;\">Cold Launch</td><td align=\"right\" style=\"padding:6px;\"><strong>138 ms</strong></td></tr><tr><td style=\"padding:6px;\">Idle Memory</td><td align=\"right\" style=\"padding:6px;\"><strong>58 MB</strong></td></tr><tr><td style=\"padding:6px;\">Scroll p99</td><td align=\"right\" style=\"padding:6px;\"><strong>4.2 ms</strong></td></tr></table></body></html>".to_owned(),
            ),
            attachments: &[],
            invitation: None,
            tag: Some(("people", false, &["perf"])),
        },
        SeedMsg {
            account: GMAIL,
            mailbox: "INBOX",
            id: "m-gh-0",
            thread: "t-gh-1",
            from: ("GitHub", "notifications@github.com"),
            to: (ME, GMAIL),
            cc: &[("Platform Team", "platform@northwind.example")],
            subject: "[longbridge/nsh] Release v0.8.1 published",
            mins_ago: 120.0,
            unread: false,
            starred: false,
            text: "Release candidate v0.8.1-rc1 passed all macOS and Linux smoke checks.",
            html: None,
            attachments: &[],
            invitation: None,
            tag: None,
        },
        SeedMsg {
            account: GMAIL,
            mailbox: "INBOX",
            id: "m-gh-1",
            thread: "t-gh-1",
            from: ("GitHub", "notifications@github.com"),
            to: (ME, GMAIL),
            cc: &[("Platform Team", "platform@northwind.example")],
            subject: "[longbridge/nsh] Release v0.8.1 published",
            mins_ago: 55.0,
            unread: true,
            starred: false,
            text: "longbridge/nsh v0.8.1 is now available with CoreText measurement improvements and macOS AppKit virtual list updates.",
            html: Some(
                "<!doctype html><html><body><div style=\"padding:12px;border:1px solid #d0d7de;border-radius:8px;\"><h3 style=\"margin:0 0 8px 0;\">longbridge/nsh v0.8.1</h3><p style=\"margin:0;\">Native Shell 0.8.1 brings improved macOS AppKit layout, CoreText metrics, and faster headless tests.</p></div></body></html>".to_owned(),
            ),
            attachments: &[],
            invitation: None,
            tag: Some(("notification", false, &["github"])),
        },
        SeedMsg {
            account: GMAIL,
            mailbox: "INBOX",
            id: "m-linear",
            thread: "t-linear",
            from: ("Linear", "notifications@linear.app"),
            to: (ME, GMAIL),
            cc: &[],
            subject: "MS-474 delegated to mac-omp",
            mins_ago: 185.0,
            unread: false,
            starred: false,
            text: "Hongtao Zhang delegated MS-474 (https://github.com/longbridge/nsh) to mac-omp.",
            html: None,
            attachments: &[],
            invitation: None,
            tag: Some(("notification", false, &["linear"])),
        },
        SeedMsg {
            account: GMAIL,
            mailbox: "INBOX",
            id: "m-news-1",
            thread: "t-news-1",
            from: ("Rust Weekly", "digest@rustweekly.example"),
            to: (ME, GMAIL),
            cc: &[],
            subject: "Issue #592: Native cross-platform UI in pure Rust",
            mins_ago: 320.0,
            unread: true,
            starred: false,
            text: "This week: fine-grained signals in Rust, zero-copy layout with Taffy 0.16, and native view trees on macOS & iOS.",
            html: Some(long_newsletter_html(&inline_banner_url)),
            attachments: &[],
            invitation: None,
            tag: Some(("newsletter", false, &["rust"])),
        },
        SeedMsg {
            account: GMAIL,
            mailbox: "INBOX",
            id: "m-invite-1",
            thread: "t-invite-1",
            from: ("Alex Rivera", "alex.rivera@example.org"),
            to: (ME, GMAIL),
            cc: &[],
            subject: "Invitation: NSH Architecture Walkthrough @ Fri 2pm",
            mins_ago: 210.0,
            unread: false,
            starred: false,
            text: "You have been invited to NSH Architecture Walkthrough on Friday at 2:00 PM in Studio B.",
            html: None,
            attachments: &[("invite.ics", "text/calendar", 1_420)],
            invitation: Some(json!({
                "method": "request",
                "uid": "nsh-walkthrough@example.org",
                "title": "NSH Architecture Walkthrough",
                "start": at(1, 14, 0),
                "end": at(1, 15, 0),
                "location": "Studio B",
                "organizer": { "name": "Alex Rivera", "email": "alex.rivera@example.org" },
            })),
            tag: Some(("invitation", false, &["meeting"])),
        },
        SeedMsg {
            account: GMAIL,
            mailbox: "SENT",
            id: "m-sent-1",
            thread: "t-sent-1",
            from: (ME, GMAIL),
            to: ("Jordan Park", "jordan.park@northwind.example"),
            cc: &[],
            subject: "Shared Mailstream Turso cache notes",
            mins_ago: 410.0,
            unread: false,
            starred: false,
            text: "Hi Jordan,\n\nSharing the notes on how Mailstream shares one Turso local database across frontends via FFI.",
            html: None,
            attachments: &[],
            invitation: None,
            tag: Some(("people", false, &[])),
        },
    ];
    let mut listings: HashMap<(&'static str, &'static str), Vec<Arc<Envelope>>> = HashMap::new();
    let mut tags = HashMap::new();

    for msg in &messages {
        let mut flags = Vec::new();
        if !msg.unread {
            flags.push("seen");
        }
        if msg.starred {
            flags.push("flagged");
        }
        let message_id = format!("{}@nsh.example", msg.id);
        let env: Arc<Envelope> = Arc::new(parse(json!({
            "id": msg.id,
            "thread": msg.thread,
            "messageID": message_id,
            "inReplyTo": [],
            "flags": flags,
            "subject": msg.subject,
            "from": [person(msg.from.0, msg.from.1)],
            "to": [person(msg.to.0, msg.to.1)],
            "date": t - msg.mins_ago * 60.0,
            "size": 2048 + msg.text.len(),
            "hasAttachment": !msg.attachments.is_empty(),
        })));
        listings
            .entry((msg.account, msg.mailbox))
            .or_default()
            .push(env.clone());

        if msg.starred && msg.account == GMAIL {
            listings
                .entry((GMAIL, "STARRED"))
                .or_default()
                .push(env.clone());
        }

        let snippet: String = msg
            .text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(140)
            .collect();
        let atts: Vec<Value> = msg
            .attachments
            .iter()
            .enumerate()
            .map(|(idx, (name, mime, size))| {
                json!({
                    "part": idx + 2,
                    "filename": name,
                    "mime": mime,
                    "size": size,
                    "inline": false,
                    "storedName": name,
                })
            })
            .collect();
        let cc_json: Vec<Value> = msg.cc.iter().map(|&(n, e)| person(n, e)).collect();
        let mut content_json = json!({
            "text": msg.text,
            "html": msg.html,
            "cc": cc_json,
            "replyTo": [],
            "references": [],
            "attachments": atts,
            "snippet": snippet,
        });
        if let Some(inv) = &msg.invitation {
            content_json["invitation"] = inv.clone();
        }
        let content: MessageContent = parse(content_json);
        let msg_ref = MessageRef {
            account: msg.account.into(),
            mailbox: msg.mailbox.into(),
            id: msg.id.into(),
        };
        db.save_content(&content, &msg_ref);

        // Materialize synthetic attachment files on disk so thumbnails, Open, and Save work.
        for &(name, mime, _) in msg.attachments {
            let dest = db.attachment_path(name, &msg_ref);
            if let Some(parent) = dest.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if mime.starts_with("image/") {
                let _ = std::fs::write(&dest, solid_png(96, 96, 59, 125, 216));
            } else {
                let _ = std::fs::write(&dest, format!("Synthetic Mailstream fixture: {name}\n"));
            }
        }
        if let Some((category, waiting, labels)) = msg.tag {
            let until = if waiting { Some(t + 3.0 * 86_400.0) } else { None };
            let tag_val = json!({
                "category": category,
                "toRespond": waiting,
                "until": until,
                "labels": labels,
                "synced": false,
            });
            tags.insert(message_id, parse(tag_val));
        }
    }

    // In `MAILSTREAM_BENCH` runs, seed 180 extra inbox conversations so the virtual list spans
    // >11,000 px and exercises real cell recycling across the full 4,000 px benchmark travel.
    if std::env::var_os("MAILSTREAM_BENCH").is_some() {
        let senders = [
            ("Jordan Park", "jordan.park@northwind.example"),
            ("Dana White", "dana.white@contoso.example"),
            ("Priya Shah", "priya.shah@northwind.example"),
            ("Alex Rivera", "alex.rivera@example.com"),
            ("王小明", "xiaoming@example.cn"),
            ("Elena Rostova", "elena@acme.example"),
            ("Marcus Chen", "marcus.chen@northwind.example"),
            ("Sofia Lind", "sofia.lind@contoso.example"),
        ];
        let topics = ["perf", "design", "roadmap", "infra", "release", "review"];
        for i in 0..180usize {
            let (name, email) = senders[i % senders.len()];
            let account = if i % 3 == 0 { OUTLOOK } else { GMAIL };
            let id = format!("bench-msg-{i:03}");
            let thread = format!("bench-thr-{i:03}");
            let message_id = format!("{id}@nsh.example");
            let unread = i % 4 == 0;
            let starred = i % 7 == 0;
            let has_att = i % 5 == 0;
            let mut flags = Vec::new();
            if !unread {
                flags.push("seen");
            }
            if starred {
                flags.push("flagged");
            }
            let subject = format!(
                "Thread #{:03}: 120Hz scroll benchmark — {} & native layout pass",
                i + 1,
                topics[i % topics.len()]
            );
            let body = format!(
                "Hi Sam, synthetic benchmark message #{i} exercising avatar circles, unread dots, \
                 topic chips, snippets, and virtual list cell recycling on macOS."
            );
            let mins_ago = 300.0 + (i as f64) * 95.0;
            let env: Arc<Envelope> = Arc::new(parse(json!({
                "id": id,
                "thread": thread,
                "messageID": message_id,
                "inReplyTo": [],
                "flags": flags,
                "subject": subject,
                "from": [person(name, email)],
                "to": [person(ME, account)],
                "date": t - mins_ago * 60.0,
                "size": 2048 + body.len(),
                "hasAttachment": has_att,
            })));
            listings
                .entry((account, "INBOX"))
                .or_default()
                .push(env);
            let content: MessageContent = parse(json!({
                "text": body,
                "html": Value::Null,
                "cc": [],
                "replyTo": [],
                "references": [],
                "attachments": [],
                "snippet": body,
            }));
            db.save_content(
                &content,
                &MessageRef {
                    account: account.into(),
                    mailbox: "INBOX".into(),
                    id: id.into(),
                },
            );
            let label = topics[i % topics.len()];
            let tag_val = json!({
                "category": "people",
                "toRespond": false,
                "until": Value::Null,
                "labels": if i % 2 == 0 { vec![label] } else { vec![] },
                "synced": false,
            });
            tags.insert(message_id, parse(tag_val));
        }
    }

    for ((account, mailbox), mut envelopes) in listings {
        envelopes.sort_by(|a, b| b.date.partial_cmp(&a.date).unwrap_or(std::cmp::Ordering::Equal));
        db.save_listing(
            CachedListing {
                envelopes,
                next: None,
            },
            &MailboxKey::new(account, mailbox),
        );
    }

    // An older question still waiting in the Gmail inbox, past what its listing has loaded: the
    // engine found it by its tag (MS-548) and holds it, so "Waiting on you" lists it too.
    let held_id = "msg-held-visa";
    let held_message_id = format!("{held_id}@nsh.example");
    let held: Envelope = parse(json!({
        "id": held_id,
        "thread": "thr-held-visa",
        "messageID": held_message_id,
        "inReplyTo": [],
        "flags": ["seen"],
        "subject": "Visa support letter — can you sign?",
        "from": [person("Priya Shah", "priya.shah@northwind.example")],
        "to": [person(ME, GMAIL)],
        "date": t - 26.0 * 86_400.0,
        "size": 2048,
        "hasAttachment": false,
    }));
    let held_text = "Hi Sam,\n\nThe consulate needs your signature on the support letter before my appointment. Could you sign and send it back?\n\nThanks,\nPriya";
    db.save_content(
        &parse(json!({
            "text": held_text, "html": Value::Null, "cc": [], "replyTo": [], "references": [], "attachments": [],
            "snippet": held_text.split_whitespace().collect::<Vec<_>>().join(" "),
        })),
        &MessageRef { account: GMAIL.into(), mailbox: "INBOX".into(), id: held_id.into() },
    );
    tags.insert(
        held_message_id.clone(),
        parse(json!({ "category": "people", "toRespond": true, "labels": ["travel"] })),
    );
    db.save_waiting_mail(&json!({
        "found": [{ "account": GMAIL, "mailbox": "INBOX", "envelopes": [held] }],
        "checked": { held_message_id: t },
    }));

    db.save_tags(tags);
}

fn write_chat(db: &MailCache, cache_dir: &Path) {
    let t = now();
    let accounts: Vec<ChatAccount> = vec![parse(json!({ "name": GMAIL, "email": GMAIL }))];
    db.save_chat_accounts(&accounts);

    // Materialize a real contact avatar PNG and an inline chat preview image in the engine cache.
    let avatar_dir = cache_dir.join("seed-avatars");
    let _ = std::fs::create_dir_all(&avatar_dir);
    let jordan_avatar_path = avatar_dir.join("jordan.png");
    let _ = std::fs::write(&jordan_avatar_path, solid_png(72, 72, 59, 125, 216));
    let jordan_avatar_url = format!("file://{}", jordan_avatar_path.display());

    let img_resource = "spaces/dm-jordan/attachments/ui-preview";
    let img_name = "chat-island-preview.png";
    let img_dir = cache_dir
        .join("chat-media")
        .join(mailstream_engine::cache::hash(&[GMAIL, img_resource]));
    let _ = std::fs::create_dir_all(&img_dir);
    let _ = std::fs::write(img_dir.join(img_name), solid_png(320, 192, 46, 139, 110));

    let users = [
        (ME, GMAIL, None),
        (
            "Jordan Park",
            "jordan.park@northwind.example",
            Some(jordan_avatar_url.as_str()),
        ),
        ("Devon Kim", "devon@northwind.example", None),
        ("Priya Shah", "priya@example.org", None),
    ];
    let user = |n: usize| {
        let mut obj = json!({
            "name": format!("users/{n}"),
            "displayName": users[n].0,
            "email": users[n].1,
            "bot": false,
        });
        if let Some(url) = users[n].2 {
            obj["avatarUrl"] = json!(url);
        }
        obj
    };
    let mk_msg = |space: &str,
                  n: usize,
                  sender: usize,
                  created: f64,
                  text: &str,
                  thread: Option<String>,
                  thread_reply: bool,
                  attachments: Vec<Value>| {
        json!({
            "name": format!("{space}/messages/m{n}"),
            "sender": user(sender),
            "created": created,
            "text": text,
            "thread": thread.unwrap_or_else(|| format!("{space}/threads/t{n}")),
            "threadReply": thread_reply,
            "mine": sender == 0,
            "card": false,
            "attachments": attachments,
        })
    };

    let dm = "spaces/dm-jordan";
    let dm_msgs = vec![
        // Yesterday messages to show date dividers
        mk_msg(
            dm,
            1,
            1,
            at(-1, 16, 10),
            "Morning Sam! Just saw *MS-479* on Linear — excited for the `NSH` Chat parity pass.",
            None,
            false,
            vec![],
        ),
        // Second message from Jordan within 1 hour -> grouped (continued = true)
        mk_msg(
            dm,
            2,
            1,
            at(-1, 16, 14),
            "Attached the latest island layout spec and screenshot preview below.",
            None,
            false,
            vec![
                json!({
                    "name": img_name,
                    "contentType": "image/png",
                    "resource": img_resource,
                }),
                json!({
                    "name": "nsh-chat-spec.pdf",
                    "contentType": "application/pdf",
                    "url": "https://drive.google.com/file/d/nsh-chat-spec/view",
                }),
            ],
        ),
        // Today: own reply (right-aligned) + consecutive follow-up within 1 hour
        mk_msg(
            dm,
            3,
            0,
            t - 18.0 * 60.0,
            "Wiring it directly to our Rust `mailstream` FFI crate — zero JS VM needed.",
            None,
            false,
            vec![],
        ),
        mk_msg(
            dm,
            4,
            0,
            t - 15.0 * 60.0,
            "Thread island, reactions, and _Mail With_ jump are all live too.",
            None,
            false,
            vec![],
        ),
        // Unread incoming message (places "New" divider) with a video attachment card
        mk_msg(
            dm,
            5,
            1,
            t - 5.0 * 60.0,
            "Have you tried the new NSH macOS build yet? Curious how AppKit + CoreText feels.",
            None,
            false,
            vec![json!({
                "name": "thread-island-demo.mp4",
                "contentType": "video/mp4",
                "resource": "spaces/dm-jordan/attachments/demo-video",
            })],
        ),
    ];

    let team = "spaces/design-team";
    let team_thread = format!("{team}/threads/t1");
    let team_msgs = vec![
        mk_msg(
            team,
            1,
            2,
            t - 50.0 * 60.0,
            "Virtual list hit *120fps* on ProMotion with the warm linen island palette!",
            Some(team_thread.clone()),
            false,
            vec![],
        ),
        // 3 replies in thread t1 -> folded under m1 in main log, expanded in Thread Island (MS-329)
        mk_msg(
            team,
            2,
            1,
            t - 42.0 * 60.0,
            "Nice! Does the right-side thread island animate smoothly on trackpad swipe?",
            Some(team_thread.clone()),
            true,
            vec![],
        ),
        mk_msg(
            team,
            3,
            0,
            t - 36.0 * 60.0,
            "Yes — uses the same critically damped `Spring::new(300.0)` as the mail reader.",
            Some(team_thread.clone()),
            true,
            vec![],
        ),
        mk_msg(
            team,
            4,
            3,
            t - 30.0 * 60.0,
            "Verified light and dark palettes match GPUI token-for-token.",
            Some(team_thread),
            true,
            vec![],
        ),
        mk_msg(
            team,
            5,
            3,
            t - 12.0 * 60.0,
            "And native WKWebView sits right inside the layout.",
            None,
            false,
            vec![],
        ),
    ];

    let release = "spaces/release-crew";
    let release_msgs = vec![mk_msg(
        release,
        1,
        3,
        t - 95.0 * 60.0,
        "Nightly build artifacts verified. https://example.org/releases/v0.8.1",
        None,
        false,
        vec![],
    )];

    let priya_dm = "spaces/dm-priya";
    let priya_msgs = vec![mk_msg(
        priya_dm,
        1,
        3,
        at(-2, 11, 20),
        "Let me know when the new screenshots are up on Linear!",
        None,
        false,
        vec![],
    )];

    let spaces = vec![
        json!({
            "name": dm,
            "kind": "dm",
            "title": "Jordan Park",
            "members": [user(1)],
            "lastActive": t - 300.0,
            "lastRead": t - 900.0,
            "unread": 1,
            "latest": dm_msgs.last().cloned(),
        }),
        json!({
            "name": team,
            "kind": "group",
            "title": "Design & UI Architecture",
            "members": [user(1), user(2), user(3)],
            "lastActive": t - 720.0,
            "lastRead": t - 720.0,
            "unread": 0,
            "latest": team_msgs.last().cloned(),
        }),
        json!({
            "name": release,
            "kind": "space",
            "title": "Release Crew",
            "members": [user(2), user(3)],
            "lastActive": t - 5700.0,
            "lastRead": t - 5700.0,
            "unread": 0,
            "latest": release_msgs.last().cloned(),
        }),
        json!({
            "name": priya_dm,
            "kind": "dm",
            "title": "Priya Shah",
            "members": [user(3)],
            "lastActive": at(-2, 11, 20),
            "lastRead": at(-2, 11, 20),
            "unread": 0,
            "latest": priya_msgs.last().cloned(),
        }),
    ];
    let list: ChatSpaceList = parse(json!({ "me": "users/0", "more": false, "spaces": spaces }));
    db.save_chat_spaces(&list, GMAIL);

    let keys: Vec<ChatSpaceKey> = [dm, team, release, priya_dm]
        .map(|s| ChatSpaceKey {
            account: GMAIL.into(),
            space: s.into(),
        })
        .into();
    db.save_chat_recent(&keys);

    let page_dm: ChatMessagePage =
        parse(json!({ "messages": dm_msgs, "more": false, "lastRead": t - 900.0 }));
    db.save_chat_messages(&page_dm, &keys[0]);
    let page_team: ChatMessagePage =
        parse(json!({ "messages": team_msgs, "more": false, "lastRead": t - 720.0 }));
    db.save_chat_messages(&page_team, &keys[1]);
    let page_rel: ChatMessagePage =
        parse(json!({ "messages": release_msgs, "more": true, "lastRead": t - 5700.0 }));
    db.save_chat_messages(&page_rel, &keys[2]);
    let page_priya: ChatMessagePage =
        parse(json!({ "messages": priya_msgs, "more": false, "lastRead": at(-2, 11, 20) }));
    db.save_chat_messages(&page_priya, &keys[3]);
}

fn write_calendar(db: &MailCache) {
    let t = now();
    let cal = json!({
        "fetched": t,
        "format": 2,
        "calendars": [
            { "id": "work", "name": "Work", "color": "#007aff", "primary": true, "writable": true, "access": "owner", "selected": true, "shown": true },
            { "id": "personal", "name": "Personal", "color": "#34c759", "writable": true, "access": "owner", "selected": true, "shown": true },
            { "id": "team@northwind.example", "name": "Northwind Team", "color": "#af52de", "writable": false, "access": "reader", "selected": true, "shown": true }
        ],
        "parts": {
            "work": {
                "from": day_str(-7),
                "until": day_str(61),
                "sync": "shots",
                "events": [
                    {
                        "id": "ev-upnext",
                        "calendar": "work",
                        "title": "Quick Standup",
                        "start": t + 12.0 * 60.0,
                        "end": t + 42.0 * 60.0,
                        "location": "Google Meet",
                        "meetingUrl": "https://meet.google.com/nsh-standup-live",
                        "notes": "Daily engineering sync and demo check-in.",
                        "mine": true,
                        "response": "accepted",
                        "attendees": [
                            { "name": "Jordan Park", "email": "jordan.park@northwind.example", "response": "accepted" }
                        ]
                    },
                    {
                        "id": "ev-1",
                        "calendar": "work",
                        "title": "NSH Architecture Review",
                        "start": at(0, 10, 0),
                        "end": at(0, 11, 0),
                        "location": "Studio B · Video Call",
                        "meetingUrl": "https://meet.google.com/nsh-arch-rev",
                        "link": "https://calendar.google.com/event?eid=ev-1",
                        "notes": "Walk through Native Shell AppKit frontend, FFI bridge, and cross-platform roadmap.",
                        "mine": true,
                        "response": "accepted",
                        "attendees": [
                            { "name": "Jordan Park", "email": "jordan.park@northwind.example", "response": "accepted" },
                            { "name": "Devon Kim", "email": "devon@northwind.example", "response": "accepted" }
                        ]
                    },
                    {
                        "id": "ev-2",
                        "calendar": "work",
                        "title": "120fps Frame Budget Sync",
                        "start": at(0, 14, 30),
                        "end": at(0, 15, 15),
                        "location": "Meet",
                        "meetingUrl": "https://meet.google.com/frame-budget",
                        "response": "accepted",
                        "mine": false
                    },
                    {
                        "id": "ev-3",
                        "calendar": "work",
                        "title": "Q4 Roadmap Sign-off",
                        "start": at(1, 11, 0),
                        "end": at(1, 12, 0),
                        "location": "Main Conference Room",
                        "meetingUrl": "https://zoom.us/j/987654321",
                        "response": "needsAction",
                        "mine": false,
                        "organizer": { "name": "Jordan Park", "email": "jordan.park@northwind.example" },
                        "attendees": [
                            { "name": "Jordan Park", "email": "jordan.park@northwind.example", "response": "accepted" },
                            { "name": "Sam Lee", "email": GMAIL, "response": "needsAction" }
                        ]
                    },
                    {
                        "id": "ev-walkthrough",
                        "calendar": "work",
                        "title": "NSH Architecture Walkthrough",
                        "uid": "nsh-walkthrough@example.org",
                        "start": at(1, 14, 0),
                        "end": at(1, 15, 0),
                        "location": "Studio B",
                        "organizer": { "name": "Alex Rivera", "email": "alex.rivera@example.org" },
                        "response": "needsAction",
                        "mine": false
                    },
                    {
                        "id": "ev-future",
                        "calendar": "work",
                        "title": "Q1 Launch Readiness Review",
                        "start": at(35, 10, 0),
                        "end": at(35, 11, 0),
                        "location": "Boardroom",
                        "mine": true,
                        "response": "accepted"
                    }
                ]
            },
            "personal": {
                "from": day_str(-7),
                "until": day_str(61),
                "sync": "shots",
                "events": [
                    {
                        "id": "ev-overlap",
                        "calendar": "personal",
                        "title": "Design System Crit",
                        "start": at(0, 10, 30),
                        "end": at(0, 11, 30),
                        "location": "Zoom",
                        "meetingUrl": "https://zoom.us/j/112233445",
                        "mine": true,
                        "response": "accepted"
                    },
                    {
                        "id": "ev-4",
                        "calendar": "personal",
                        "title": "Weekend Trail Hike",
                        "start": at(2, 8, 30),
                        "end": at(2, 12, 30),
                        "location": "North Gate Trailhead",
                        "mine": true,
                        "response": "accepted"
                    },
                    {
                        "id": "ev-5",
                        "calendar": "personal",
                        "title": "Design Offsite",
                        "start": at(0, 0, 0),
                        "end": at(2, 0, 0),
                        "allDay": true,
                        "startDay": day_str(0),
                        "endDay": day_str(2),
                        "mine": true
                    }
                ]
            },
            "team@northwind.example": {
                "from": day_str(-7),
                "until": day_str(61),
                "sync": "shots",
                "events": [
                    {
                        "id": "ev-shared",
                        "calendar": "team@northwind.example",
                        "title": "All-Hands Town Hall",
                        "start": at(0, 16, 0),
                        "end": at(0, 17, 0),
                        "location": "Main Auditorium",
                        "mine": false,
                        "response": "accepted"
                    }
                ]
            }
        }
    });
    mailstream_engine::shots::set_google_calendars(vec![
        json!({ "id": "work", "summary": "Work", "backgroundColor": "#007aff", "primary": true, "accessRole": "owner", "selected": true }),
        json!({ "id": "personal", "summary": "Personal", "backgroundColor": "#34c759", "primary": false, "accessRole": "owner", "selected": true }),
        json!({ "id": "team@northwind.example", "summary": "Northwind Team", "backgroundColor": "#af52de", "primary": false, "accessRole": "reader", "selected": true }),
    ]);
    db.save_calendar(&parse(cal), GMAIL);
}
