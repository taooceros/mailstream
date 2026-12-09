//! End-to-end headless NSH tests running the real `mailstream-nsh` App component against the
//! real Mailstream Rust engine seeded with isolated synthetic data.

use std::sync::{Mutex, MutexGuard, Once};
use std::time::Duration;

use nsh_core::element::px;
use nsh_core::geometry::point;
use nsh_core::platform::Os;
use nsh_core::prelude::Size;
use nsh_engine::{EngineConfig, Root};
use nsh_testing::{DragOptions, Headless};

static INIT: Once = Once::new();
static SERIAL: Mutex<()> = Mutex::new(());

fn ensure_seed() {
    INIT.call_once(|| {
        let _ = mailstream_nsh::seed::init_isolated_seed("test");
    });
}

fn start_app() -> (Headless, MutexGuard<'static, ()>) {
    let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    ensure_seed();
    let mut cfg = EngineConfig::new(Root::of::<mailstream_nsh::App>());
    cfg.viewport = Size {
        width: px(1240.0),
        height: px(800.0),
    };
    cfg.environment.os = Os::MacOs;
    #[cfg(target_os = "macos")]
    let app = Headless::start_with_text_engine(cfg, nsh_platform_macos::CoreTextEngine::default)
        .expect("headless app starts with CoreText");
    #[cfg(not(target_os = "macos"))]
    let app = Headless::start(cfg).expect("headless app starts");
    (app, guard)
}

#[test]
fn inbox_bundle_reader_chat_calendar_settings_flow() {
    let (mut app, _guard) = start_app();

    // 1. Smart Inbox loads waiting-on-you, bundles, and people conversations.
    app.wait_for("Waiting on you").expect("Waiting on you header renders");
    app.wait_for("Native Shell prototype review & Friday demo")
        .expect("Waiting thread renders");
    app.wait_for("Notifications").expect("Notifications bundle renders");
    app.wait_for("Newsletters").expect("Newsletters bundle renders");

    // 2. Single-column default: reader pane is absent until a conversation is clicked.
    assert!(
        !app.screen().texts().iter().any(|t| t.contains("Quick reply")),
        "reader pane should stay closed until a conversation is opened"
    );

    // 3. Opening a conversation displays the right-side reading pane.
    app.press("Native Shell prototype review & Friday demo")
        .expect("select conversation");
    app.wait_for("nsh-architecture.pdf")
        .expect("reader shows attachment");

    // 4. Opening a Smart Bundle shows the bundle layer above the list; Back returns to Inbox.
    app.press("id:bundle-notifications").expect("open Notifications bundle");
    app.wait_for("Release v0.8.1 published")
        .expect("bundle conversation renders");
    app.press("id:bundle-back").expect("close bundle layer");
    app.wait_for("Waiting on you")
        .expect("underlying inbox list is still intact");

    // 5. Compose modal opens cleanly and discards.
    app.press("id:compose-button").expect("open compose modal");
    app.wait_for("New Message").expect("compose modal header renders");
    app.press("Discard").expect("close compose modal");

    // 6. Chat tab shows spaces, messages, and New Chat launcher.
    app.press("id:tab-chat").expect("switch to Chat");
    app.wait_for("Google Chat").expect("Chat view renders");
    app.wait_for("Design & UI Architecture").expect("Chat spaces render");
    app.press("New Chat").expect("open New Chat panel");
    app.wait_for("Start a conversation").expect("New Chat picker renders");

    // 7. Calendar tab shows upcoming events and detail pane.
    app.press("id:tab-calendar").expect("switch to Calendar");
    app.wait_for("Upcoming 14 Days").expect("Calendar agenda renders");
    app.wait_for("NSH Architecture Review").expect("Calendar event renders");

    // 8. Settings tab shows accounts, theme switcher, and engine settings.
    app.press("id:tab-settings").expect("switch to Settings");
    app.wait_for("Appearance & Runtime").expect("Settings renders");
    app.wait_for("Personal · sam@example.com").expect("Connected account renders");
}

#[test]
fn swipe_gestures_close_reader_bundle_search_chat_and_calendar() {
    let (mut app, _guard) = start_app();

    app.wait_for("Waiting on you").expect("inbox loads");

    // 1. Reader swipe-back via horizontal mouse drag
    app.press("Native Shell prototype review & Friday demo")
        .expect("open thread");
    app.wait_for("nsh-architecture.pdf").expect("reader opens");
    app.drag("id:reader-swipe", point(px(320.0), px(0.0)), DragOptions::default())
        .expect("drag reader right to close");
    app.wait_for_gone("id:reader-swipe", Duration::from_secs(2))
        .expect("reader should close after rightward drag past 1/3 width");

    // 2. Reader swipe-back via two-finger trackpad horizontal wheel swipe
    app.press("Native Shell prototype review & Friday demo")
        .expect("reopen thread");
    app.wait_for("nsh-architecture.pdf").expect("reader reopens");
    // Natural scrolling ON: negative x wheel delta = fingers swiping right
    app.wheel("id:reader-swipe", point(px(-140.0), px(0.0)))
        .expect("trackpad swipe step 1");
    app.wheel("id:reader-swipe", point(px(-180.0), px(0.0)))
        .expect("trackpad swipe step 2");
    app.wait_for_gone("id:reader-swipe", Duration::from_secs(2))
        .expect("reader should close after rightward trackpad swipe");

    // 3. Smart Bundle overlay swipe-back keeps inbox mounted underneath
    app.press("id:bundle-notifications").expect("open Notifications bundle");
    app.wait_for("Release v0.8.1 published").expect("bundle renders");
    app.drag("id:bundle-swipe", point(px(260.0), px(0.0)), DragOptions::default())
        .expect("drag bundle right");
    app.wait_for_gone("id:bundle-swipe", Duration::from_secs(2))
        .expect("bundle overlay should unmount after swipe close");
    app.wait_for("Waiting on you")
        .expect("underlying inbox list remains intact after bundle swipe");

    // 4. Search view swipe-back exits search back to Inbox
    app.type_text("id:search-input", "prototype").expect("type search query");
    app.wait_for("Search").expect("search view active");
    app.drag("id:search-swipe", point(px(260.0), px(0.0)), DragOptions::default())
        .expect("drag search view right to exit");
    app.wait_for("Waiting on you").expect("returned to Smart Inbox after search swipe");

    // 5. Chat timeline swipe-back closes active conversation
    app.press("id:tab-chat").expect("switch to Chat");
    app.wait_for("Design & UI Architecture").expect("chat space renders");
    app.press("Design & UI Architecture").expect("open chat space");
    app.wait(Duration::from_millis(200)).expect("chat thread loads");
    app.drag("id:chat-swipe", point(px(340.0), px(0.0)), DragOptions::default())
        .expect("drag chat timeline right to close");
    app.wait_for("Select a conversation")
        .expect("chat timeline returns to empty selection state");

    // 6. Calendar event detail swipe-back closes detail pane
    app.press("id:tab-calendar").expect("switch to Calendar");
    app.wait_for("NSH Architecture Review").expect("calendar renders");
    app.wait_for("id:calendar-detail-swipe").expect("calendar detail renders");
    app.drag(
        "id:calendar-detail-swipe",
        point(px(220.0), px(0.0)),
        DragOptions::default(),
    )
    .expect("drag calendar event detail right to close");
    app.wait_for_gone("id:calendar-detail-swipe", Duration::from_secs(2))
        .expect("calendar event detail pane should close after swipe");
}

#[test]
fn row_swipe_actions_toggle_read_and_archive_with_undo() {
    let (mut app, _guard) = start_app();

    app.wait_for("Native Shell prototype review & Friday demo")
        .expect("inbox loads");

    // Right swipe on a row toggles read/unread and displays feedback toast
    app.drag(
        "Native Shell prototype review & Friday demo",
        point(px(110.0), px(0.0)),
        DragOptions::default(),
    )
    .expect("swipe row right");
    app.wait_for("id:toast-banner").expect("right swipe displays feedback toast");
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|t| t.contains("Marked as read") || t.contains("Marked as unread")),
        "right row swipe should toggle read status with feedback toast"
    );

    // Left swipe on a row archives it with an Undo toast, and Undo restores it
    app.drag(
        "Native Shell prototype review & Friday demo",
        point(px(-120.0), px(0.0)),
        DragOptions::default(),
    )
    .expect("swipe row left to archive");
    app.wait_for("Undo").expect("archive shows Undo toast");
    app.press("Undo").expect("press Undo");
    app.wait_for("Native Shell prototype review & Friday demo")
        .expect("Undo restores archived conversation");
}

#[test]
fn compact_drawer_edge_drag_and_reader_overlay_swipe() {
    let (mut app, _guard) = start_app();

    app.wait_for("Waiting on you").expect("inbox loads");
    app.set_viewport(Size {
        width: px(520.0),
        height: px(800.0),
    })
    .expect("switch to compact viewport");
    app.wait(Duration::from_millis(100)).expect("layout compact");

    // Pull drawer open from left edge
    app.drag(
        "id:compact-drawer-edge",
        point(px(160.0), px(0.0)),
        DragOptions::default(),
    )
    .expect("drag compact drawer from left edge");
    app.wait_for("Mailboxes").expect("compact sidebar drawer opens");

    // Close drawer by swiping it left
    app.drag(
        "id:compact-drawer",
        point(px(-150.0), px(0.0)),
        DragOptions::default(),
    )
    .expect("swipe drawer left to close");
    app.wait_for_gone("id:compact-drawer", Duration::from_secs(2))
        .expect("compact drawer should close after leftward swipe");

    // Open reader overlay in compact mode and swipe it off to reveal the list underneath
    app.press("Native Shell prototype review & Friday demo")
        .expect("open thread in compact mode");
    app.wait_for("nsh-architecture.pdf").expect("compact reader opens");
    app.drag("id:reader-swipe", point(px(260.0), px(0.0)), DragOptions::default())
        .expect("swipe compact reader right");
    app.wait_for_gone("id:reader-swipe", Duration::from_secs(2))
        .expect("compact reader should close after rightward swipe");
    app.wait_for("Waiting on you")
        .expect("compact inbox list reappears underneath");
}

#[test]
fn reader_chat_log_folding_headers_quotes_and_invitations() {
    let (mut app, _guard) = start_app();

    app.wait_for("Waiting on you").expect("inbox loads");

    // 1. Multi-message People thread renders in chat-log mode with own & peer messages,
    //    attachment tiles (PDF + PNG thumbnail), and expandable full headers.
    app.press("Native Shell prototype review & Friday demo")
        .expect("open people chat-log thread");
    app.wait_for("nsh-architecture.pdf")
        .expect("PDF attachment tile renders");
    app.wait_for("layout-preview.png")
        .expect("image attachment tile renders");
    app.wait_for("18 KB · Image")
        .expect("image attachment detail renders");
    app.wait_for(
        "Looks great! Let's lock the island padding at 10pt and verify uncapped WebView height before Friday's demo.",
    )
    .expect("own plain-text reply renders in chat log");

    // Expanding recipients opens full headers (From / To / Cc / Date).
    app.press("id:recipients-m-design-1")
        .expect("expand full headers");
    app.wait_for("Jordan Park <jordan.park@northwind.example>")
        .expect("full From address shows in expanded headers");
    app.wait_for("Devon Kim <devon@northwind.example>")
        .expect("full Cc address shows in expanded headers");

    // 2. Plain-text email with quoted history folds quotes behind `•••` toggle.
    app.press("周末徒步路线确认").expect("open plain-text CJK thread");
    app.wait_for("text:https://maps.example.cn/trail-12k")
        .expect("written plain body with link renders");
    assert!(
        !app.screen()
            .texts()
            .iter()
            .any(|t| t.contains("需要带什么装备吗")),
        "quoted history should be folded by default"
    );
    app.press("id:fold-m-cjk").expect("expand quoted history");
    app.wait_for("在 2026年12月7日 写道：\n> 周六几点在哪里集合？需要带什么装备吗？")
        .expect("expanded quoted history renders after clicking •••");
    app.press("id:fold-m-cjk").expect("collapse quoted history");

    // 3. Non-People multi-message thread folds older read messages until clicked.
    app.press("id:bundle-notifications")
        .expect("open Notifications bundle");
    app.wait_for("Release v0.8.1 published")
        .expect("notification thread visible");
    app.press("Release v0.8.1 published")
        .expect("select multi-message notification thread");
    app.wait_for("2 messages")
        .expect("reader opens 2-message notification thread");
    // Expanding older folded message reveals its recipients toggle (`to me · cc Platform Team`).
    app.press("id:message-header-m-gh-0")
        .expect("expand folded older message");
    app.wait_for("to me · cc Platform Team")
        .expect("expanded older message shows recipients line");
    app.press("id:bundle-back").expect("return to inbox");

    // 4. Meeting invitation email renders invitation card, hides invite.ics, and supports RSVP.
    app.press("id:bundle-invitations")
        .expect("open Invitations bundle");
    app.wait_for("text:Invitation: NSH Architecture Walkthrough @ Fri 2pm")
        .expect("invitation thread visible");
    app.press("text:Invitation: NSH Architecture Walkthrough @ Fri 2pm")
        .expect("open invitation thread");
    app.wait_for("Organized by Alex Rivera <alex.rivera@example.org>")
        .expect("invitation card renders organizer");
    app.wait_for("Studio B")
        .expect("invitation card renders location");
    assert!(
        !app.screen()
            .texts()
            .iter()
            .any(|t| t.contains("invite.ics")),
        "invite.ics attachment should be hidden when invitation card is shown"
    );
    app.wait_for("Going?")
        .expect("invitation card loads calendar status and shows RSVP controls");
    app.wait_for("Accept").expect("Accept button renders");
    app.wait_for("Tentative").expect("Tentative button renders");
    app.wait_for("Decline").expect("Decline button renders");
    // Clicking Accept dispatches `calendar_respond` to the engine (shots stand-in returns Not Found
    // for read-only seeded Google events, which the card surfaces inline without crashing).
    app.press("id:invitation-accepted-m-invite-1")
        .expect("click Accept on invitation card");
    app.wait_for("Could not answer: Not Found")
        .expect("invitation card surfaces engine RSVP response");
}
