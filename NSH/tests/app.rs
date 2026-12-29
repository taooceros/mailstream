//! End-to-end headless NSH tests running the real `mailstream-nsh` App component against the
//! real Mailstream Rust engine seeded with isolated synthetic data.

use std::sync::{Mutex, MutexGuard, Once};
use std::time::Duration;

use nsh_core::element::px;
use nsh_core::geometry::point;
use nsh_core::platform::{Lifecycle, Network, NetworkKind, Os};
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

fn start_app_with_os(target_os: Os) -> (Headless, MutexGuard<'static, ()>) {
    let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    ensure_seed();
    let mut cfg = EngineConfig::new(Root::of::<mailstream_nsh::App>());
    cfg.viewport = Size {
        width: px(1240.0),
        height: px(800.0),
    };
    cfg.environment.os = target_os;
    #[cfg(target_os = "macos")]
    let app = Headless::start_with_text_engine(cfg, nsh_platform_macos::CoreTextEngine::default)
        .expect("headless app starts with CoreText");
    #[cfg(not(target_os = "macos"))]
    let app = Headless::start(cfg).expect("headless app starts");
    (app, guard)
}

fn start_app() -> (Headless, MutexGuard<'static, ()>) {
    start_app_with_os(Os::MacOs)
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

    // 5. Compose column opens cleanly and closes empty draft.
    app.press("id:compose-button").expect("open compose column");
    app.wait_for("New Message").expect("compose column header renders");
    app.press("id:compose-close").expect("close empty compose draft");

    // 6. Chat tab shows spaces, messages, and New Chat launcher.
    app.press("id:tab-chat").expect("switch to Chat");
    app.wait_for("Google Chat").expect("Chat view renders");
    app.wait_for("Design & UI Architecture").expect("Chat spaces render");
    app.press("New Chat").expect("open New Chat panel");
    app.wait_for("Start a conversation").expect("New Chat picker renders");

    // 7. Calendar tab shows upcoming events and detail pane.
    app.press("id:tab-calendar").expect("switch to Calendar");
    app.wait_for("Agenda").expect("Calendar view switcher renders");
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
    // Fast settle check: post-release reader dismiss must complete well under 450ms (not wait ~1s for subpixel spring rest).
    app.press("Native Shell prototype review & Friday demo")
        .expect("reopen thread for timing check");
    app.wait_for("nsh-architecture.pdf").expect("reader reopens");
    app.drag("id:reader-swipe", point(px(320.0), px(0.0)), DragOptions::default())
        .expect("drag reader right to close (timed)");
    let after_release = std::time::Instant::now();
    app.wait_for_gone("id:reader-swipe", Duration::from_millis(450))
        .expect("reader should close promptly after release without stalling ~1s");
    assert!(
        after_release.elapsed() < Duration::from_millis(450),
        "post-release reader dismiss took too long: {:?}",
        after_release.elapsed()
    );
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

    // 2b. Reader swipe-back via leftward trackpad wheel swipe (matches GPUI either-side dismiss)
    app.press("Native Shell prototype review & Friday demo")
        .expect("reopen thread for leftward swipe");
    app.wait_for("nsh-architecture.pdf").expect("reader reopens");
    app.wheel("id:reader-swipe", point(px(140.0), px(0.0)))
        .expect("leftward trackpad swipe step 1");
    app.wheel("id:reader-swipe", point(px(180.0), px(0.0)))
        .expect("leftward trackpad swipe step 2");
    app.wait_for_gone("id:reader-swipe", Duration::from_secs(2))
        .expect("reader should close after leftward trackpad swipe");

    // 3. Smart Bundle overlay swipe-back keeps inbox mounted underneath
    app.press("id:bundle-notifications").expect("open Notifications bundle");
    app.wait_for("Release v0.8.1 published").expect("bundle renders");
    app.drag("id:bundle-swipe", point(px(260.0), px(0.0)), DragOptions::default())
        .expect("drag bundle right");
    app.wait_for_gone("id:bundle-swipe", Duration::from_secs(2))
        .expect("bundle overlay should unmount after swipe close");
    app.wait_for("Waiting on you")
        .expect("underlying inbox list remains intact after bundle swipe");

    // 4. Search view swipe-back via two-finger trackpad wheel swipe
    app.type_text("id:search-input", "prototype").expect("type search query");
    app.wait_for("Search").expect("search view active");
    app.wheel("id:search-swipe", point(px(-380.0), px(0.0)))
        .expect("wheel swipe dismisses search view");
    app.wait_for("Waiting on you")
        .expect("returned to Smart Inbox after trackpad swipe");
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
    app.wait(Duration::from_millis(250))
        .expect("wait for initial sync banner settle");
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

#[test]
fn multi_select_context_menu_tags_split_shortcuts_and_sidebar_folding() {
    let (mut app, _guard) = start_app();

    app.wait_for("Waiting on you").expect("inbox loads");
    app.wait_for("Native Shell prototype review & Friday demo")
        .expect("first thread loads");
    app.wait_for("Q4 Desktop & Mobile Roadmap Sign-off")
        .expect("second thread loads");

    // 1. Sidebar sync status & account folding
    assert!(
        app.screen().layout("id:sidebar-sync-status").unwrap().is_some(),
        "sidebar sync status footer renders"
    );
    app.wait_for("Design Reviews").expect("account folder visible initially");
    // Mailstream's own internal / AI-synced labels must NEVER be shown as sidebar folders.
    for forbidden in [
        "Mailstream",
        "Mailstream/Finance",
        "Mailstream/Engineering",
        "People",
        "Notifications",
        "Newsletters",
        "Invitations",
        "Waiting on you",
    ] {
        let in_sidebar = app
            .screen()
            .layout(&format!("id:sidebar >> {forbidden}"))
            .unwrap_or(None);
        assert!(
            in_sidebar.is_none(),
            "Mailstream internal tag `{forbidden}` should not appear as a sidebar folder"
        );
    }
    app.press("id:account-toggle-0").expect("collapse Personal account");
    assert!(
        !app.screen().texts().iter().any(|t| *t == "Design Reviews"),
        "collapsing account hides its folders"
    );
    app.press("id:account-toggle-0").expect("re-expand Personal account");
    app.wait_for("Design Reviews").expect("account folder restored");

    // 2. Gmail-style shortcuts (`j`, `o`, `c`, `Escape`, `/`) without hijacking input
    app.press_key("j").expect("j moves focus");
    app.press_key("o").expect("o opens focused thread");
    app.wait_for("nsh-architecture.pdf").expect("reader opens via keyboard");
    app.press_key("c").expect("c opens compose");
    app.wait_for("New Message").expect("compose modal opens via c");
    app.press_key("escape").expect("escape closes compose");
    assert!(
        !app.screen().texts().iter().any(|t| *t == "New Message"),
        "compose closes on Escape"
    );

    // Typing `c` into the focused search bar must NOT open Compose.
    app.type_text("id:search-input", "roadmap").expect("type into search");
    assert!(
        !app.screen().texts().iter().any(|t| *t == "New Message"),
        "typing in search input does not trigger single-key shortcuts"
    );
    app.press("Clear search").expect("clear search");
    app.wait_for("Waiting on you").expect("inbox returns after clearing search");

    // 3. Resizable split handle renders in wide split mode & adjusts list width on drag
    let before_split = app
        .screen()
        .layout("id:list-split")
        .expect("query list-split")
        .expect("list-split handle present when reader is open");
    app.drag(
        "id:list-split",
        point(px(90.0), px(0.0)),
        DragOptions::default(),
    )
    .expect("drag split handle right");
    let after_split = app
        .screen()
        .layout("id:list-split")
        .expect("query list-split after drag")
        .expect("list-split still present");
    assert!(
        after_split.bounds.origin.x.0 > before_split.bounds.origin.x.0 + 40.0,
        "dragging split handle should widen list pane ({} -> {})",
        before_split.bounds.origin.x.0,
        after_split.bounds.origin.x.0
    );

    // 4. Multi-select via `mod+a` (Select All) shows batch action bar; right-click applies to all.
    app.press_key("mod+a").expect("select all visible conversations");
    app.wait_for("5 selected").expect("selection bar appears");
    assert!(
        app.screen().layout("id:selection-bar").unwrap().is_some(),
        "bulk selection bar renders"
    );
    app.right_click("id:mail-list >> Native Shell prototype review & Friday demo")
        .expect("right-click inside multi-selection");
    let multi_entries = app.menu().expect("multi-select context menu is open");
    let multi_labels: Vec<&str> = multi_entries.iter().map(|e| e.label.as_str()).collect();
    assert!(
        !multi_labels.contains(&"Reply"),
        "multi-select menu hides single-thread Reply: {multi_labels:?}"
    );
    assert!(multi_labels.contains(&"Tag…"), "multi-select menu has Tag…: {multi_labels:?}");
    assert!(multi_labels.contains(&"Archive"), "multi-select menu has Archive: {multi_labels:?}");
    app.close_menu().expect("close multi-select context menu");

    app.press_key("escape").expect("escape clears selection");
    assert!(
        app.screen().layout("id:selection-bar").unwrap().is_none(),
        "selection bar hides after Escape"
    );

    // 5. Right-click context menu on a single conversation row -> open Tag editor -> add topic label
    app.right_click("id:mail-list >> Native Shell prototype review & Friday demo")
        .expect("right-click row");
    let entries = app.menu().expect("context menu is open");
    let labels: Vec<&str> = entries.iter().map(|e| e.label.as_str()).collect();
    assert!(labels.contains(&"Reply"), "menu has Reply: {labels:?}");
    assert!(labels.contains(&"Reply All"), "menu has Reply All: {labels:?}");
    assert!(labels.contains(&"Forward"), "menu has Forward: {labels:?}");
    assert!(labels.contains(&"Tag…"), "menu has Tag…: {labels:?}");
    assert!(labels.contains(&"Archive"), "menu has Archive: {labels:?}");
    assert!(labels.contains(&"Move to Trash"), "menu has Move to Trash: {labels:?}");

    app.choose_menu_item("Tag…").expect("choose Tag… from context menu");
    app.wait_for("Category").expect("tag editor popover opens");
    assert!(
        app.screen().layout("id:tag-editor").unwrap().is_some(),
        "tag editor overlay renders"
    );
    app.type_text("id:tag-input", "priority").expect("type new topic label");
    app.press("id:tag-create").expect("create new topic label");
    app.wait_for("priority").expect("new topic label appears");
    app.press_key("escape").expect("escape closes tag editor");
    assert!(
        app.screen().layout("id:tag-editor").unwrap().is_none(),
        "tag editor closes on Escape"
    );

    // 6. Reader header Tag… chip opens tag editor too
    app.press("id:reader-tag-button").expect("click Tag… in reader header");
    app.wait_for("Category").expect("tag editor opens from reader header");
    app.press_key("escape").expect("close tag editor from reader");
}

#[test]
fn compose_column_multi_draft_from_bcc_discard_and_placement() {
    let (mut app, _guard) = start_app();

    app.wait_for("Waiting on you").expect("inbox loads");

    // Open docked Compose Column
    app.press("id:compose-button").expect("open compose");
    app.wait_for("id:compose-column").expect("docked compose column opens");
    app.wait_for("New Message").expect("draft title renders");

    // Switch From account via From picker
    app.press("id:compose-from").expect("open From picker");
    app.wait_for("id:compose-from-menu").expect("From dropdown opens");
    app.press("id:compose-from-option-1").expect("pick Work account");
    app.wait_for("sam.lee@contoso.example")
        .expect("From reflects selected account");

    // Reveal Bcc field
    app.press("id:compose-show-bcc").expect("reveal Bcc");
    app.wait_for("id:compose-bcc").expect("Bcc input renders");

    // Edit subject so draft becomes dirty, then add a second draft tab
    app.type_text("id:compose-subject", "Weekly Sync")
        .expect("type subject");
    app.press("id:compose-new").expect("open second draft tab");
    app.wait_for("id:compose-tabs").expect("multi-draft tab bar renders");
    app.wait_for("Weekly Sync").expect("first tab shows live subject title");

    // Minimize to bottom-right capsule showing draft count, then restore
    app.press("id:compose-minimize").expect("minimize compose column");
    app.wait_for("id:compose-minimized")
        .expect("minimized capsule renders");
    app.wait_for("2 drafts").expect("capsule shows draft count");
    app.press("id:compose-restore").expect("restore compose column");
    app.wait_for("id:compose-column").expect("column restores");

    // Float over window and dock back
    app.press("id:compose-float").expect("float compose");
    app.wait_for("id:compose-floating")
        .expect("floating compose card renders");
    app.press("id:compose-float").expect("dock compose back");
    app.wait_for("id:compose-column").expect("docked column returns");

    // Switch to dirty tab 0 -> closing asks for discard confirmation
    app.press("id:compose-tab-0").expect("select dirty tab");
    app.press("id:compose-close").expect("request close dirty tab");
    app.wait_for("Discard this message?")
        .expect("discard protection bar appears");
    app.press("id:compose-keep").expect("keep editing");
    app.wait_for_gone("id:compose-discard-confirm", Duration::from_secs(2))
        .expect("confirm bar dismissed");

    // Confirm discard closes dirty tab, then clean tab closes immediately
    app.press("id:compose-close").expect("request close again");
    app.wait_for("id:compose-confirm-discard")
        .expect("confirm discard button visible");
    app.press("id:compose-confirm-discard")
        .expect("confirm discard dirty tab");
    app.press("id:compose-close").expect("close remaining clean tab");
    app.wait_for_gone("id:compose-column", Duration::from_secs(2))
        .expect("compose column closes completely");
}

#[test]
fn compose_contact_autocomplete_chips_and_backspace() {
    let (mut app, _guard) = start_app();

    app.wait_for("Waiting on you").expect("inbox loads");
    app.press("id:compose-button").expect("open compose");
    app.wait_for("id:compose-to").expect("To input ready");

    // Typing matches seeded contacts via engine().search_contacts
    app.type_text("id:compose-to", "jor").expect("type contact query");
    app.wait_for("id:compose-suggestions")
        .expect("contact suggestions dropdown opens");
    app.wait_for("Jordan Park").expect("Jordan Park suggested");

    // Pressing Enter turns highlighted contact into a recipient chip
    app.press_key("enter").expect("accept highlighted contact");
    app.wait_for("id:recipient-chip-to-0")
        .expect("recipient chip created");
    app.wait_for_gone("id:compose-suggestions", Duration::from_secs(2))
        .expect("suggestions close after selection");

    // Arrow navigation picks a second contact
    app.type_text("id:compose-to", "d").expect("type second query");
    app.wait_for("id:compose-suggestions")
        .expect("second suggestions list opens");
    app.press_key("down").expect("highlight next suggestion");
    app.press_key("enter").expect("accept second contact");
    app.wait_for("id:recipient-chip-to-1")
        .expect("second recipient chip created");

    // Backspace on empty input removes the last chip
    app.press_key("backspace").expect("backspace deletes last chip");
    app.wait_for_gone("id:recipient-chip-to-1", Duration::from_secs(2))
        .expect("second chip removed by backspace");
    app.wait_for("id:recipient-chip-to-0")
        .expect("first chip stays intact");
}

#[test]
fn compose_move_quick_reply_attachments_drop_format_and_send() {
    let (mut app, _guard) = start_app();

    app.wait_for("Waiting on you").expect("inbox loads");

    // Open a Today thread (leaving "Waiting on you" untouched for other tests),
    // type quick reply, and move it into Compose Column.
    app.press("Benchmark numbers from MacBook Pro M4")
        .expect("open thread");
    app.wait_for("id:quick-reply-input").expect("quick reply bar renders");
    app.type_text("id:quick-reply-input", "Looks great, shipping today!")
        .expect("type quick reply");
    app.press("id:quick-reply-move")
        .expect("move quick reply to compose column");
    app.wait_for("id:compose-column")
        .expect("compose column opens with moved reply");
    app.wait_for("Reply").expect("Reply title renders");
    app.wait_for("id:recipient-chip-to-0")
        .expect("reply recipient chip populated");

    // Markdown formatting toolbar / shortcut updates body
    app.press("id:fmt-bold").expect("apply bold formatting");
    app.press("id:fmt-link").expect("insert markdown link");

    // Drag-and-drop a real temp file onto Compose Column
    let tmp_file = std::env::temp_dir().join(format!(
        "mailstream-nsh-drop-test-{}.txt",
        std::process::id()
    ));
    std::fs::write(&tmp_file, b"attachment payload for compose test").expect("write temp file");
    let uri = format!("file://{}", tmp_file.to_string_lossy());
    app.drop_files("id:compose-column", vec![uri])
        .expect("drop file onto compose column");
    app.wait_for("id:compose-attachment-0")
        .expect("dropped attachment pill renders");

    // Remove and re-drop to verify removal button works
    app.press("id:compose-attachment-remove-0")
        .expect("remove attachment");
    app.wait_for_gone("id:compose-attachment-0", Duration::from_secs(2))
        .expect("attachment pill removed");
    let uri2 = format!("file://{}", tmp_file.to_string_lossy());
    app.drop_files("id:compose-column", vec![uri2])
        .expect("re-drop file for sending");
    app.wait_for("id:compose-attachment-0")
        .expect("attachment pill ready for send");

    // Send with Cmd+Enter
    app.press_key("cmd+enter").expect("send with Cmd+Enter");
    app.wait_for("Message sent").expect("sent toast appears");
    app.wait_for_gone("id:compose-column", Duration::from_secs(3))
        .expect("compose column closes after send");

    let _ = std::fs::remove_file(&tmp_file);
}

#[test]
fn quick_reply_supports_newlines_and_enter_sends() {
    let (mut app, _guard) = start_app();

    app.wait_for("Waiting on you").expect("inbox loads");
    app.press("Benchmark numbers from MacBook Pro M4")
        .expect("open thread");
    app.wait_for("id:quick-reply-input")
        .expect("quick reply bar renders");

    app.type_text("id:quick-reply-input", "Line one")
        .expect("type first line");
    app.press_key("shift+enter")
        .expect("Shift+Enter inserts a newline");
    app.type_text("id:quick-reply-input", "Line two")
        .expect("type second line");
    let text = app
        .screen()
        .input_text("id:quick-reply-input")
        .expect("read quick reply text")
        .unwrap_or_default()
        .to_owned();
    assert_eq!(
        text, "Line one\nLine two",
        "Shift+Enter should insert a newline in quick reply"
    );
    assert!(
        app.screen().layout("id:reader-pane").unwrap().is_some(),
        "a newline in quick reply must not send or close the reader"
    );

    app.press_key("enter").expect("Enter sends quick reply");
    app.wait_for("Reply sent").expect("sent toast appears");
    let after = app
        .screen()
        .input_text("id:quick-reply-input")
        .expect("read quick reply text after send")
        .unwrap_or_default()
        .to_owned();
    assert!(
        after.is_empty(),
        "Enter should send and clear the quick reply, got {after:?}"
    );
}

#[test]
fn chat_search_thread_island_media_reactions_mail_with_and_compact_flow() {
    let (mut app, _guard) = start_app();

    app.wait_for("Waiting on you").expect("inbox loads");
    app.press("id:tab-chat").expect("switch to Chat");
    app.wait_for("Google Chat").expect("Chat renders");
    app.wait_for("Jordan Park").expect("DM space renders");
    app.wait_for("Design & UI Architecture")
        .expect("Group space renders");
    app.wait_for("Release Crew").expect("Space renders");

    // 1. Space list top search filter + clear button
    app.type_text("id:chat-search-input", "Release")
        .expect("type chat search query");
    app.wait_for("1 conversation")
        .expect("search subtitle shows 1 matching conversation");
    app.wait_for("Release Crew")
        .expect("matching space stays visible");
    assert!(
        !app.screen().texts().iter().any(|t| *t == "Jordan Park"),
        "non-matching space should be filtered out"
    );
    app.press("id:chat-search-clear")
        .expect("clear chat search");
    app.wait_for("Jordan Park")
        .expect("all spaces reappear after clearing search");

    // 2. Space timeline pagination button (`more: true` in Release Crew)
    app.press("id:chat-space-spaces-release-crew")
        .expect("open Release Crew space");
    app.wait_for("id:chat-load-earlier")
        .expect("Load earlier messages control renders when more=true");

    // 3. Thread Island (MS-329): replies folded under starter, open in right-side Thread Island,
    //    interactive reactions toggle, and close cleanly.
    app.press("id:chat-space-spaces-design-team")
        .expect("open Design & UI Architecture space");
    app.wait_for("id:chat-replies-spaces/design-team/messages/m1")
        .expect("collapsed thread reply summary renders under starter message");
    app.wait_for("3 replies")
        .expect("reply count renders in collapsed summary");
    assert!(
        !app.screen()
            .texts()
            .iter()
            .any(|t| t.contains("Verified light and dark palettes match GPUI")),
        "thread replies should be folded out of the main timeline"
    );

    // Toggle existing emoji reaction (🎉: 2 -> 1 -> 2)
    app.wait_for("id:chat-reaction-spaces/design-team/messages/m1-🎉")
        .expect("seeded reaction chip renders");
    app.press("id:chat-reaction-spaces/design-team/messages/m1-🎉")
        .expect("toggle reaction off");
    app.wait(Duration::from_millis(80)).expect("reaction updates");
    app.press("id:chat-reaction-spaces/design-team/messages/m1-🎉")
        .expect("toggle reaction back on");

    // Open right-side Thread Island
    app.press("id:chat-replies-spaces/design-team/messages/m1")
        .expect("open Thread Island");
    app.wait_for("id:chat-thread-island")
        .expect("Thread Island mounts");
    app.wait_for("Verified light and dark palettes match GPUI token-for-token.")
        .expect("thread reply renders inside Thread Island");
    app.wait_for("id:chat-thread-input")
        .expect("independent thread composer renders");
    app.press("id:chat-thread-close")
        .expect("close Thread Island");
    app.wait_for_gone("id:chat-thread-island", Duration::from_secs(2))
        .expect("Thread Island closes");

    // 4. DM timeline: date dividers, "New" divider, inline image + lightbox, PDF tile, video card,
    //    formatting control, and DM "Mail with" jump to Mail search (MS-331).
    app.press("id:chat-space-spaces-dm-jordan")
        .expect("open Jordan Park DM");
    app.wait_for("Yesterday").expect("Yesterday date divider renders");
    app.wait_for("Today").expect("Today date divider renders");
    app.wait_for("New").expect("New unread divider renders");
    app.wait_for("chat-island-preview.png")
        .expect("inline image attachment renders");
    app.wait_for("nsh-chat-spec.pdf")
        .expect("PDF attachment tile renders");
    app.wait_for("thread-island-demo.mp4")
        .expect("video attachment preview card renders");
    app.wait_for("id:chat-mail-with")
        .expect("Mail with button renders on DM");

    // Inline image opens lightbox preview
    app.press("id:chat-image-spaces/dm-jordan/messages/m2-0")
        .expect("open inline image lightbox");
    app.wait_for("id:chat-image-lightbox")
        .expect("image lightbox opens");
    app.press("id:chat-image-lightbox")
        .expect("dismiss image lightbox");
    app.wait_for_gone("id:chat-image-lightbox", Duration::from_secs(2))
        .expect("image lightbox closes");

    // Composer formatting helper inserts Google Chat markup
    app.type_text("id:chat-input", "hi")
        .expect("type message draft");
    app.press("id:chat-fmt-bold")
        .expect("click bold formatting button");

    // DM "Mail with Jordan Park" jumps straight to Mail search for Jordan Park
    app.press("id:chat-mail-with")
        .expect("click Mail with Jordan Park");
    app.wait_for("Native Shell prototype review & Friday demo")
        .expect("Mail search shows threads exchanged with Jordan Park");

    // 5. Compact narrow viewport: single-column list + conversation overlay + New Chat search
    app.press("id:tab-chat").expect("return to Chat");
    app.press("id:chat-close-btn")
        .expect("close active space before testing compact list");
    app.set_viewport(Size {
        width: px(520.0),
        height: px(800.0),
    })
    .expect("resize to compact width");
    app.wait(Duration::from_millis(120)).expect("compact layout");
    app.wait_for("id:chat-spaces-island")
        .expect("space list shows full width in compact mode");
    app.press("id:chat-space-spaces-dm-jordan")
        .expect("open space overlay in compact mode");
    app.wait_for("id:chat-timeline-island")
        .expect("timeline overlay opens over space list");
    app.press("id:chat-close-btn")
        .expect("close timeline overlay in compact mode");
    app.wait_for_gone("id:chat-timeline-island", Duration::from_secs(2))
        .expect("timeline overlay unmounts back to space list");

    // New Chat launcher always available + searches people by name/email
    app.press("id:chat-new-btn")
        .expect("open New Chat form");
    app.wait_for("Start a conversation")
        .expect("New Chat form opens");
    app.type_text("id:new-chat-input", "Priya")
        .expect("filter people by name");
    app.wait_for("priya@example.org")
        .expect("matching contact email appears in suggestions");
    app.press("id:new-chat-suggestion-0")
        .expect("select suggested person");
    app.wait_for("id:new-chat-chip-0")
        .expect("selected person chip renders");
}

#[test]
fn calendar_agenda_day_week_rsvp_editor_and_shared_calendars() {
    let (mut app, _guard) = start_app();

    app.wait_for("Waiting on you").expect("inbox loads");
    app.press("id:tab-calendar").expect("switch to Calendar");

    // 1. 60-day Agenda view with grouped days, Up Next card, and My/Other calendars
    app.wait_for("id:calendar-up-next").expect("Up Next card renders for upcoming meeting");
    app.wait_for("NSH Architecture Review").expect("today event renders");
    app.wait_for("Q1 Launch Readiness Review")
        .expect("event 35 days out renders inside 60-day window");
    app.wait_for("My calendars").expect("owned calendars group renders");
    app.wait_for("Other calendars").expect("shared calendars group renders");
    app.wait_for("Northwind Team").expect("shared calendar row renders");

    // 2. Detail pane shows RSVP buttons for needsAction invitation + Join video button
    app.press("id:calendar-event-row-ev-3").expect("select invited event");
    app.wait_for("id:calendar-rsvp-accepted").expect("RSVP Going button renders");
    app.wait_for("id:calendar-rsvp-tentative").expect("RSVP Maybe button renders");
    app.wait_for("id:calendar-rsvp-declined").expect("RSVP Decline button renders");
    app.wait_for("id:calendar-detail-join").expect("Join video call button renders");
    app.press("id:calendar-rsvp-accepted").expect("RSVP Going");
    app.wait(Duration::from_millis(250)).expect("RSVP settles");

    // 3. Expand to full-window event page and return via Back / Esc
    app.press("id:calendar-expand").expect("open full-window event page");
    app.wait_for("id:calendar-event-page").expect("full-window event page renders");
    app.press("id:calendar-page-back").expect("close full-window event page");
    app.wait_for_gone("id:calendar-event-page", Duration::from_secs(2))
        .expect("full-window event page closes");

    // 4. Switch between Day, Week, and Agenda via Google Calendar shortcuts (`d`, `w`, `a`, `t`)
    app.press_key("d").expect("shortcut d switches to Day view");
    app.wait_for("id:calendar-day-grid").expect("Day time grid renders");
    app.wait_for("id:calendar-now-line").expect("Current time red line renders in Day view");
    app.wait_for("id:calendar-all-day-band").expect("All-day event band renders in Day view");
    app.wait_for("id:calendar-grid-event-ev-1").expect("Day grid event card renders");
    app.wait_for("id:calendar-grid-event-ev-overlap").expect("Overlapping event card renders");

    app.press_key("w").expect("shortcut w switches to Week view");
    app.wait_for("id:calendar-week-grid").expect("Week time grid renders");
    app.wait_for("id:calendar-now-line").expect("Current time red line renders in Week view");
    app.press("id:calendar-grid-event-ev-1").expect("click event in Week view");
    app.wait_for("id:calendar-week-popover").expect("Week floating event popover renders");
    app.press_key("escape").expect("Esc closes Week popover");
    app.wait_for_gone("id:calendar-week-popover", Duration::from_secs(2))
        .expect("Week popover closes on Escape");

    // Page next/prev and Today (`n`/`right`, `left`, `t`)
    app.press_key("right").expect("advance next week");
    app.wait(Duration::from_millis(80)).expect("week advances");
    app.press_key("t").expect("shortcut t returns to Today");
    app.wait_for("id:calendar-now-line").expect("Today returns to current week with red line");
    app.press_key("a").expect("shortcut a returns to Agenda");
    app.wait_for("id:calendar-up-next").expect("Agenda view restored");

    // 5. Create a new event via Event Editor (`calendar_create`)
    app.press("id:calendar-new").expect("open New event editor");
    app.wait_for("id:calendar-editor-modal").expect("event editor opens");
    app.type_text("id:event-editor-title", "NSH Calendar Parity Demo")
        .expect("type event title");
    app.type_text("id:event-editor-location", "Room 404")
        .expect("type location");
    app.press("id:event-editor-save").expect("save new event");
    app.wait_for_gone("id:calendar-editor-modal", Duration::from_secs(3))
        .expect("editor closes after create");
    app.wait_for("NSH Calendar Parity Demo")
        .expect("newly created event appears in agenda");

    // 6. Edit and then delete the newly created event (`calendar_update` + `calendar_delete`)
    app.press("id:calendar-detail-edit").expect("open Edit event dialog");
    app.wait_for("id:calendar-editor-modal").expect("edit dialog opens");
    app.type_text("id:event-editor-location", " · Updated")
        .expect("append location");
    app.press("id:event-editor-save").expect("save edited event");
    app.wait_for_gone("id:calendar-editor-modal", Duration::from_secs(3))
        .expect("edit dialog closes");

    app.press("id:calendar-detail-delete").expect("open Delete confirmation");
    app.wait_for("id:calendar-delete-modal").expect("delete confirmation renders");
    app.press("id:event-delete-confirm").expect("confirm event delete");
    app.wait_for_gone("id:calendar-delete-modal", Duration::from_secs(3))
        .expect("delete confirmation closes");

    // 7. Add and remove a shared Google calendar (`calendar_add` + `calendar_remove`)
    app.press("id:side-add-calendar").expect("open Add calendar form");
    app.type_text("id:side-add-calendar-input", "alex@northwind.example")
        .expect("type shared calendar email");
    app.press("id:side-add-calendar-confirm").expect("submit Add calendar");
    app.wait_for("id:side-remove-btn-alex@northwind.example")
        .expect("added shared calendar appears in sidebar");

    app.press("id:side-remove-btn-alex@northwind.example")
        .expect("click remove on shared calendar");
    app.wait_for("id:side-remove-confirm-alex@northwind.example")
        .expect("remove calendar confirm shows");
    app.press("id:side-remove-confirm-alex@northwind.example")
        .expect("confirm remove shared calendar");
    app.wait_for_gone("id:side-cal-alex@northwind.example", Duration::from_secs(3))
        .expect("removed shared calendar disappears from sidebar");
}

#[test]
fn settings_accounts_oauth_menu_bar_and_trusted_senders_flow() {
    let (mut app, _guard) = start_app();

    app.wait_for("Waiting on you").expect("inbox loads");

    // 1. Native desktop menu bar shortcuts navigate across sections (`⌘2` Chat, `⌘3` Calendar, `⌘,` Settings).
    app.press_key("cmd+2").expect("menu shortcut cmd+2 switches to Chat");
    app.wait_for("Google Chat").expect("Chat section opens via menu shortcut");
    app.press_key("cmd+3").expect("menu shortcut cmd+3 switches to Calendar");
    app.wait_for("id:calendar-up-next")
        .expect("Calendar section opens via menu shortcut");
    app.press_key("cmd+,").expect("menu shortcut cmd+, opens Settings");
    app.wait_for("Appearance & Runtime").expect("Settings opens via cmd+,");

    // 2. All engine settings categories render without the old 14-item truncation.
    app.wait_for("Accounts").expect("Accounts card renders");
    app.wait_for("Sync").expect("Sync section renders");
    app.wait_for("Notifications").expect("Notifications section renders");
    app.wait_for("AI tagging").expect("AI tagging section renders");
    app.wait_for("Auto-read").expect("Auto-read section renders");
    app.wait_for("Remote content").expect("Remote content section renders");
    app.wait_for("Layout").expect("Layout section renders");
    app.wait_for("Performance").expect("Performance section renders");
    app.wait_for("Status").expect("Status card renders");
    app.wait_for("Mail notifications")
        .expect("settings past the old 14-item cutoff render");
    app.wait_for("Verification code alerts")
        .expect("notifications.otp renders in Notifications section");
    app.wait_for("Show frame rate")
        .expect("gpui.showFrameRate renders in Performance section");

    // 3. Choice setting + Reset restores default.
    app.press("id:setting-choice-notifications.mail=all")
        .expect("choose All mail notifications");
    app.wait_for("id:setting-reset-notifications.mail")
        .expect("Reset button appears for modified choice setting");
    app.press("id:setting-reset-notifications.mail")
        .expect("reset notifications.mail to default");
    app.wait_for_gone("id:setting-reset-notifications.mail", Duration::from_secs(3))
        .expect("Reset button disappears after restoring default");

    // 3b. OTP verification code toggle syncs bidirectionally with the engine (MS-508).
    app.press("id:setting-toggle-notifications.otp")
        .expect("toggle notifications.otp off");
    app.wait_for("id:setting-reset-notifications.otp")
        .expect("Reset button appears when notifications.otp differs from default true");
    app.press("id:setting-toggle-notifications.otp")
        .expect("toggle notifications.otp back on");
    app.wait_for_gone("id:setting-reset-notifications.otp", Duration::from_secs(3))
        .expect("Reset button disappears when notifications.otp matches default true");

    // 4. Number setting validation error on non-integer input.
    app.type_text("id:setting-input-autoRead.days", "abc")
        .expect("type invalid text into number setting");
    app.press_key("enter").expect("submit invalid number");
    app.wait_for("Enter a whole number.")
        .expect("validation error renders under invalid number setting");

    // 5. Trusted senders: add 5 more addresses (total 6 > PREVIEW_LIMIT 5) -> View All searchable subpage -> Back.
    app.wait_for("jordan.park@northwind.example")
        .expect("seeded trusted sender pill renders");
    app.type_text(
        "id:add-address-input-remoteContent.trustedSenders",
        "one@example.com, two@example.com, three@example.com, four@example.com, five@example.com",
    )
    .expect("type multiple trusted senders");
    app.press("id:add-address-btn-remoteContent.trustedSenders")
        .expect("add trusted senders");
    app.wait_for("id:view-all-remoteContent.trustedSenders")
        .expect("View All button appears once trusted senders exceed preview limit");
    app.press("id:view-all-remoteContent.trustedSenders")
        .expect("open full trusted senders list subpage");
    app.wait_for("id:settings-list-filter")
        .expect("searchable full list subpage opens");
    app.type_text("id:settings-list-filter", "five@")
        .expect("filter trusted senders");
    app.wait_for("five@example.com")
        .expect("filtered trusted sender remains visible");
    app.press("id:settings-list-back")
        .expect("return from full list subpage to Settings");
    app.wait_for("Appearance & Runtime")
        .expect("returned to main Settings view");
    // Restore trusted senders default via Reset, then restore seeded trusted sender so other tests stay isolated.
    app.press("id:setting-reset-remoteContent.trustedSenders")
        .expect("reset trusted senders");
    app.wait_for_gone("id:view-all-remoteContent.trustedSenders", Duration::from_secs(3))
        .expect("View All button disappears after reset");
    app.type_text(
        "id:add-address-input-remoteContent.trustedSenders",
        "jordan.park@northwind.example",
    )
    .expect("restore seeded trusted sender");
    app.press("id:add-address-btn-remoteContent.trustedSenders")
        .expect("submit restored trusted sender");
    app.wait_for("jordan.park@northwind.example")
        .expect("seeded trusted sender restored");

    // 6. Accounts OAuth client form validation, inline rename, and remove confirmation cancel.
    app.wait_for("Personal · sam@example.com")
        .expect("Google account renders");
    app.wait_for("Work · sam.lee@contoso.example")
        .expect("Microsoft account renders");
    app.press("id:add-google-account")
        .expect("open Google OAuth client form");
    app.wait_for("Sign in with Google")
        .expect("Google OAuth client form renders");
    app.press("id:oauth-client-continue")
        .expect("submit empty OAuth client form");
    app.wait_for("Enter your OAuth client's ID to sign in.")
        .expect("empty client ID validation error shows");
    app.type_text("id:oauth-client-id", "test-client-id.apps.googleusercontent.com")
        .expect("type Google client ID without secret");
    app.press("id:oauth-client-continue")
        .expect("submit Google client without secret");
    app.wait_for(
        "Google needs the client secret too; the Cloud Console shows it next to the client ID.",
    )
    .expect("missing Google client secret validation error shows");
    app.press("id:oauth-client-cancel")
        .expect("cancel Google OAuth client form");
    app.wait_for_gone("id:oauth-client-form", Duration::from_secs(2))
        .expect("OAuth client form closes on cancel");

    app.press("id:add-microsoft-account")
        .expect("open Microsoft OAuth client form");
    app.wait_for("Sign in with Microsoft")
        .expect("Microsoft OAuth client form renders");
    app.press("id:oauth-client-cancel")
        .expect("cancel Microsoft OAuth client form");

    // Remove confirmation dialog opens and cancels cleanly without removing account.
    app.press("id:remove-account-sam.lee@contoso.example")
        .expect("click Remove on Work account");
    app.wait_for("Remove Work · sam.lee@contoso.example?")
        .expect("inline remove confirmation renders");
    app.press("id:remove-cancel-sam.lee@contoso.example")
        .expect("cancel account removal");
    app.wait_for_gone("id:remove-confirm-sam.lee@contoso.example", Duration::from_secs(2))
        .expect("remove confirmation closes");

    // Inline rename opens and cancels cleanly.
    app.press("id:rename-account-sam@example.com")
        .expect("open inline rename for Personal account");
    app.wait_for("id:rename-input-sam@example.com")
        .expect("rename input renders");
    app.press("id:rename-cancel-sam@example.com")
        .expect("cancel rename");
    app.wait_for_gone("id:rename-input-sam@example.com", Duration::from_secs(2))
        .expect("rename input closes");
}

#[test]
fn expired_token_notice_and_in_place_reauth_flow() {
    let (mut app, _guard) = start_app();
    app.wait_for("Waiting on you").expect("inbox loads");

    // 1. Simulate expired Google refresh token and trigger refresh.
    mailstream_engine::shots::set_outage(
        mailstream_engine::Provider::Google,
        mailstream_engine::shots::Outage::AuthExpired,
    );
    app.press("id:refresh-mail").expect("trigger refresh");
    app.wait_for("Personal needs to sign in again")
        .expect("inbox banner surfaces expired sign-in");
    app.wait_for("id:account-notice-reauth")
        .expect("inbox banner offers direct Sign In Again button");

    // 2. Settings > Accounts surfaces the expired banner and lets the user re-authenticate in place.
    app.press("id:tab-settings").expect("switch to Settings");
    app.wait_for("id:reauth-banner-sam@example.com")
        .expect("expired account banner renders in Settings");
    app.wait_for("id:reauth-account-sam@example.com")
        .expect("Sign In Again button renders on expired account");
    app.press("id:reauth-account-sam@example.com")
        .expect("re-authenticate Personal in place from Settings");
    app.wait_for("Signed in again as sam@example.com.")
        .expect("reauth confirmation renders");
    app.wait_for_gone("id:reauth-banner-sam@example.com", Duration::from_secs(3))
        .expect("expired banner clears after reauth");
    app.wait_for("Personal · sam@example.com")
        .expect("account label preserved after reauth");

    // 3. Back in Mail, the account notice banner is gone.
    app.press("Inbox >> nth=0").expect("return to Mail");
    app.wait_for_gone("id:account-notice", Duration::from_secs(3))
        .expect("inbox auth notice clears after reauth");

    // 4. Trigger expiry again and re-authenticate directly from the Mail inbox banner.
    mailstream_engine::shots::set_outage(
        mailstream_engine::Provider::Google,
        mailstream_engine::shots::Outage::AuthExpired,
    );
    app.press("id:refresh-mail").expect("trigger second refresh");
    app.wait_for("id:account-notice-reauth")
        .expect("inbox banner reappears on second expiry");
    app.press("id:account-notice-reauth")
        .expect("re-authenticate directly from inbox banner");
    app.wait_for_gone("id:account-notice", Duration::from_secs(3))
        .expect("inbox banner clears after direct banner reauth");
}

#[test]
fn device_sync_group_create_pair_join_cloud_remove_pause_reset_flow() {
    let (mut app, _guard) = start_app();

    app.wait_for("Waiting on you").expect("inbox loads");
    app.press("id:tab-settings").expect("switch to Settings");
    app.wait_for("id:device-sync-card").expect("Device sync card renders");
    app.wait_for("Off · Not connected to any relay or sync group.")
        .expect("initial off status renders");

    // 1. Enable sync group via master switch.
    app.press("id:device-sync-toggle").expect("enable device sync");
    app.wait_for("On · Waiting for another device to join")
        .expect("sync group enabled");
    app.wait_for("Paired devices").expect("paired devices section appears");
    app.wait_for("Cloudflare fallback").expect("Cloudflare fallback appears");
    app.wait_for("Reset sync group").expect("reset row appears");

    // 2. Generate a one-time pairing code, copy it, and dismiss it.
    app.press("id:pair-device").expect("create pairing code");
    app.wait_for("id:sync-ticket-box").expect("pairing code box renders");
    app.wait_for("id:sync-ticket-code").expect("pairing code text renders");
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|t| t.starts_with("mailstream-pair-")),
        "expected mailstream-pair- code on screen"
    );
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|t| t.starts_with("Pairing code · expires in ")),
        "expected live countdown header on screen"
    );
    app.press("id:copy-sync-ticket").expect("copy pairing code");
    app.wait_for("Copied").expect("copy button updates to Copied");
    app.press("id:done-sync-ticket").expect("dismiss pairing code");
    app.wait_for_gone("id:sync-ticket-box", Duration::from_secs(2))
        .expect("pairing code box closes");

    // 3. Join validation on empty input, then join a valid sync group (which clears the input).
    app.press("id:join-sync-btn").expect("join with empty code");
    app.wait_for("Paste a pairing code from another device to join its sync group.")
        .expect("empty join validation error renders");
    app.type_text(
        "id:join-sync-input",
        "mailstream-pair-eyJpc3N1ZXIiOnsiaWQiOiI3ZTRkOWExYzhiMmYwZTZhM2Q1YyJ9LCJuYW1lc3BhY2UiOiJzaG90In0",
    )
    .expect("type valid pairing code");
    app.press("id:join-sync-btn").expect("join sync group");
    app.wait_for("Sam's MacBook Pro").expect("paired peer appears after join");
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|t| t.contains("Has your accounts")),
        "expected peer accounts indicator on screen"
    );
    app.press("id:sync-now").expect("trigger Sync Now");
    app.wait(Duration::from_millis(150)).expect("sync now settles");
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|t| t.starts_with("On · Last synced ")),
        "expected On · Last synced status after Sync Now"
    );

    // 5. Cloudflare fallback toggle on & off.
    app.press("id:cloud-drop-toggle").expect("enable Cloudflare fallback");
    app.wait_for_gone(
        "Off · Changes reach another device only while both are online.",
        Duration::from_secs(3),
    )
    .expect("Cloudflare fallback leaves Off state");
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|t| t.starts_with("On · Uploaded ")),
        "expected Cloudflare fallback uploaded status"
    );
    app.press("id:cloud-drop-toggle").expect("disable Cloudflare fallback");
    app.wait_for("Off · Changes reach another device only while both are online.")
        .expect("Cloudflare fallback returns to off");

    // 6. Remove a paired device (cancel once, then confirm).
    app.press("id:remove-sync-shot9b8c7d6e5f4a3b2c1d0e")
        .expect("open remove peer confirmation");
    app.wait_for("Remove Sam's MacBook Pro?")
        .expect("remove peer confirmation dialog renders");
    app.press("id:remove-sync-cancel").expect("cancel peer removal");
    app.wait_for_gone("id:remove-sync-confirm", Duration::from_secs(2))
        .expect("remove confirmation closes on cancel");
    app.press("id:remove-sync-shot9b8c7d6e5f4a3b2c1d0e")
        .expect("reopen remove peer confirmation");
    app.press("id:remove-sync-confirm").expect("confirm peer removal");
    app.wait_for_gone("Sam's MacBook Pro", Duration::from_secs(3))
        .expect("removed peer disappears from list");

    // 7. Pause & resume sync group via toggle.
    app.press("id:device-sync-toggle").expect("pause device sync");
    app.wait_for("Paused · Local changes wait until you turn sync back on.")
        .expect("paused status renders");
    app.wait_for("Paired devices show again once you turn sync back on.")
        .expect("paused paired devices notice renders");
    app.press("id:device-sync-toggle").expect("resume device sync");
    app.wait_for_gone(
        "Paused · Local changes wait until you turn sync back on.",
        Duration::from_secs(3),
    )
    .expect("resumed from paused state");
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|t| t.starts_with("On · Last synced ")),
        "expected On · Last synced status after resuming"
    );

    // 8. Reset sync group (cancel once, then confirm) and verify compact Android viewport layout.
    app.press("id:reset-sync").expect("open reset confirmation");
    app.wait_for("Reset sync group?").expect("reset confirmation renders");
    app.press("id:reset-sync-cancel").expect("cancel reset");
    app.wait_for_gone("id:reset-sync-confirm", Duration::from_secs(2))
        .expect("reset confirmation closes");
    app.press("id:reset-sync").expect("reopen reset confirmation");
    app.press("id:reset-sync-confirm").expect("confirm reset sync group");
    app.wait_for(
        "No other devices paired yet. Create a pairing code below or paste one from another device.",
    )
    .expect("reset clears peers and starts fresh group");
    // 9. Verify invalid pairing code is rejected by the engine (also proves prior join cleared input).
    app.type_text("id:join-sync-input", "not-a-valid-ticket")
        .expect("type invalid pairing code");
    app.press("id:join-sync-btn").expect("submit invalid pairing code");
    app.wait_for("Not a Mailstream pairing code.")
        .expect("engine rejects invalid pairing code");
    app.set_viewport(Size {
        width: px(390.0),
        height: px(844.0),
    })
    .expect("resize to Android compact viewport");
    app.wait(Duration::from_millis(100)).expect("compact layout settles");
    app.wait_for("id:device-sync-card")
        .expect("Device sync card remains usable in compact viewport");
}

fn start_android_phone_app() -> (Headless, MutexGuard<'static, ()>) {
    let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    ensure_seed();
    let mut cfg = EngineConfig::new(Root::of::<mailstream_nsh::App>());
    cfg.viewport = Size {
        width: px(390.0),
        height: px(844.0),
    };
    cfg.environment.os = Os::Android;
    cfg.environment.safe_area = nsh_core::geometry::Edges {
        top: px(52.0),
        right: px(0.0),
        bottom: px(24.0),
        left: px(0.0),
    };
    #[cfg(target_os = "macos")]
    let app = Headless::start_with_text_engine(cfg, nsh_platform_macos::CoreTextEngine::default)
        .expect("headless android phone app starts with CoreText");
    #[cfg(not(target_os = "macos"))]
    let app = Headless::start(cfg).expect("headless android phone app starts");
    (app, guard)
}

#[test]
fn android_phone_layout_safe_area_and_settings_exit_flow() {
    let (mut app, _guard) = start_android_phone_app();

    // 1. Compact inbox loads with top bar positioned strictly below Android status bar safe area.
    app.wait_for("Waiting on you").expect("mobile inbox loads");
    let menu_layout = app
        .screen()
        .layout("id:mail-compact-menu")
        .expect("query compact sidebar button")
        .expect("compact sidebar button renders");
    let menu_bounds = menu_layout.bounds;
    assert!(
        menu_bounds.origin.y.0 >= 52.0 && !menu_layout.clipped,
        "header menu button must clear top safe_area (52pt) without clipping: {menu_layout:?}"
    );
    let compose_layout = app
        .screen()
        .layout("id:compose-button")
        .expect("query compose button")
        .expect("compose button renders");
    let compose_bounds = compose_layout.bounds;
    assert!(
        compose_bounds.origin.y.0 >= 52.0
            && compose_bounds.origin.x.0 + compose_bounds.size.width.0 <= 390.5
            && !compose_layout.clipped,
        "compose button must clear top safe_area and stay inside 390pt width: {compose_layout:?}"
    );
    // 1b. Mail list and rows span the full 390pt viewport edge-to-edge (no desktop side gaps)
    //     and use Gmail-style adaptive 3-line phone row sizing (>= 76pt tall).
    let list_bounds = app
        .screen()
        .layout("id:mail-list")
        .expect("query mail list layout")
        .expect("mail list renders")
        .bounds;
    assert!(
        list_bounds.origin.x.0 <= 0.5 && list_bounds.size.width.0 >= 389.5,
        "mail list must span full 390pt Android width without side gaps: {list_bounds:?}"
    );
    let sender_bounds = app
        .screen()
        .layout("id:mail-list >> Jordan Park")
        .expect("query phone row sender layout")
        .expect("phone row sender renders")
        .bounds;
    let subject_bounds = app
        .screen()
        .layout("id:mail-list >> Native Shell prototype review & Friday demo")
        .expect("query phone row subject layout")
        .expect("phone row subject renders")
        .bounds;
    assert!(
        subject_bounds.origin.y.0 > sender_bounds.origin.y.0 + 16.0
            && subject_bounds.origin.x.0 >= 68.0
            && subject_bounds.origin.x.0 + subject_bounds.size.width.0 <= 376.0,
        "phone row must place subject on its own line below sender with 42pt avatar column: sender={sender_bounds:?}, subject={subject_bounds:?}"
    );
    let bundle_bounds = app
        .screen()
        .layout("id:bundle-newsletters")
        .expect("query bundle row layout")
        .expect("bundle row renders")
        .bounds;
    assert!(
        bundle_bounds.origin.x.0 <= 1.0 && bundle_bounds.size.width.0 >= 388.0,
        "phone bundle row must be full-width edge-to-edge: {bundle_bounds:?}"
    );
    assert!(
        bundle_bounds.size.height.0 >= 62.0,
        "phone bundle row must use adaptive mobile height (>= 62pt): {bundle_bounds:?}"
    );

    // 2. Opening a conversation on 390pt phone fits within viewport (no 380pt min_w overflow)
    //    and Android Back button closes reader back to Inbox.
    app.press("Native Shell prototype review & Friday demo")
        .expect("open thread on phone");
    app.wait_for("id:reader-pane").expect("reader opens");
    let reader_bounds = app
        .screen()
        .layout("id:reader-pane")
        .expect("query reader bounds")
        .expect("reader bounds")
        .bounds;
    assert!(
        reader_bounds.size.width.0 <= 390.5 && reader_bounds.origin.y.0 >= 52.0,
        "reader must fit 390pt phone width and clear top safe_area: {reader_bounds:?}"
    );
    app.back().expect("android back closes reader");
    app.wait_for_gone("id:reader-pane", Duration::from_secs(2))
        .expect("reader closed via Android Back");

    // 3. Open compact drawer -> navigate to Settings -> exit via visible Back button.
    app.press("id:mail-compact-menu").expect("open compact drawer");
    app.wait_for("id:tab-settings").expect("drawer shows Settings");
    app.press("id:tab-settings").expect("enter Settings");
    app.wait_for("Appearance & Runtime").expect("Settings renders");
    let settings_bounds = app
        .screen()
        .layout("id:settings-view")
        .expect("query settings bounds")
        .expect("settings bounds")
        .bounds;
    assert!(
        settings_bounds.origin.y.0 >= 52.0
            && settings_bounds.origin.y.0 + settings_bounds.size.height.0 <= 820.5
            && settings_bounds.size.width.0 <= 390.5,
        "settings must stay within safe area (y>=52, bottom<=820, w<=390): {settings_bounds:?}"
    );
    let back_layout = app
        .screen()
        .layout("id:settings-back")
        .expect("query settings Back button")
        .expect("settings Back button visible");
    let back_bounds = back_layout.bounds;
    assert!(
        back_bounds.origin.y.0 >= 52.0 && !back_layout.clipped,
        "settings Back button must clear status bar safe_area without clipping: {back_layout:?}"
    );
    app.press("id:settings-back").expect("tap Settings Back button");
    app.wait_for("Waiting on you")
        .expect("tapping Settings Back returns to Mail Inbox");

    // 4. Re-enter Settings -> open OAuth form -> Android Back closes form first, then exits Settings.
    app.press("id:mail-compact-menu").expect("reopen compact drawer");
    app.wait_for("id:tab-settings").expect("drawer shows Settings");
    app.press("id:tab-settings").expect("re-enter Settings");
    app.wait_for("id:add-google-account").expect("Settings Accounts card renders");
    app.press("id:add-google-account").expect("open Google OAuth form");
    app.wait_for("id:oauth-client-form").expect("OAuth form renders");
    app.back().expect("first Android Back closes OAuth form");
    app.wait_for_gone("id:oauth-client-form", Duration::from_secs(2))
        .expect("OAuth form closed by Android Back");
    app.wait_for("id:settings-back")
        .expect("still in Settings after closing inner form");
    app.back().expect("second Android Back exits Settings");
    app.wait_for("Waiting on you")
        .expect("second Android Back returned from Settings to Mail Inbox");

    // 5. Calendar on phone has compact sidebar menu button and Android Back returns to Mail.
    app.press("id:mail-compact-menu").expect("open drawer for Calendar");
    app.wait_for("id:tab-calendar").expect("drawer shows Calendar");
    app.press("id:tab-calendar").expect("enter Calendar");
    app.wait_for("id:calendar-compact-menu")
        .expect("Calendar header shows compact sidebar menu button");
    app.back().expect("Android Back exits Calendar to Mail");
    app.wait_for("Waiting on you")
        .expect("returned to Mail Inbox from Calendar");
}

#[test]
fn blitz_renderer_quote_folding_settings_and_android_mail_webview() {
    // 1. Desktop: default renderer is Blitz, with live quote folding and Blitz <-> WebView switch.
    {
        let (mut app, _guard) = start_app();
        app.wait_for("Native Shell prototype review & Friday demo")
            .expect("inbox loads");
        app.press("Native Shell prototype review & Friday demo")
            .expect("open HTML thread");
        app.wait_for("id:reader-renderer-switch")
            .expect("renderer switch mounts for HTML thread");
        app.wait_for("id:blitz-body-m-design-2")
            .expect("Blitz renderer mounts by default");
        app.wait_for("id:fold-m-design-2")
            .expect("Blitz detects quoted history and shows fold toggle");
        app.press("id:fold-m-design-2")
            .expect("expand Blitz quoted history");
        app.press("id:fold-m-design-2")
            .expect("collapse Blitz quoted history");

        // Right-click Blitz body -> Select All -> Cmd+C: verifies dynamic `mod+c` keybinding
        // activates on Blitz selection and writes both clean plain text and semantic HTML to the
        // clipboard, and that the context menu then exposes `Copy` (MS-514).
        app.wait_for("id:blitz-surface-m-design-2")
            .expect("Blitz surface mounts");
        let _ = app.wait(Duration::from_millis(250));
        app.right_click("id:blitz-surface-m-design-2")
            .expect("right-click Blitz surface");
        let _ = app.wait(Duration::from_millis(100));
        app.choose_menu_item("Select All")
            .expect("choose Select All from Blitz context menu");
        let _ = app.wait(Duration::from_millis(200));
        app.press_key("cmd+c").expect("Cmd+C copies Blitz selection");
        let _ = app.wait(Duration::from_millis(200));
        let copied = app
            .screen()
            .clipboard_item()
            .cloned()
            .expect("clipboard populated by Blitz Cmd+C");
        assert!(
            copied.text.contains("virtual_list") && copied.text.contains("Action needed"),
            "unexpected copied Blitz text: {:?}",
            copied.text
        );
        assert!(
            copied
                .html
                .as_deref()
                .is_some_and(|h| h.contains("<code>virtual_list</code>") && h.contains("<strong>Action needed:</strong>")),
            "expected semantic HTML on clipboard: {:?}",
            copied.html
        );
        app.right_click("id:blitz-surface-m-design-2")
            .expect("right-click selected Blitz surface");
        let _ = app.wait(Duration::from_millis(100));
        let menu = app.menu().expect("context menu opens while Blitz has selection");
        assert!(
            menu.iter().any(|item| item.label == "Copy"),
            "expected Copy action in context menu: {:?}",
            menu
        );
        app.close_menu().expect("close context menu");

        // Switch live to WebView and back to Blitz from reader header pill.
        app.press("id:reader-switch-webview")
            .expect("switch reader to WebView");
        app.wait_for("id:mail-webview-m-design-2")
            .expect("WebView mounts after switching");
        app.wait_for_gone("id:blitz-body-m-design-2", Duration::from_secs(2))
            .expect("Blitz body unmounts in WebView mode");
        app.press("id:reader-switch-blitz")
            .expect("switch reader back to Blitz");
        app.wait_for("id:blitz-body-m-design-2")
            .expect("Blitz remounts cleanly");

        // Settings exposes HTML Mail Renderer switcher under Appearance & Runtime.
        app.press("id:tab-settings").expect("open Settings");
        app.wait_for("HTML Mail Renderer")
            .expect("HTML Mail Renderer row renders in Settings");
        app.wait_for("id:reader-renderer-blitz")
            .expect("Blitz pill in Settings");
        app.wait_for("id:reader-renderer-webview")
            .expect("WebView pill in Settings");
        app.press("id:reader-renderer-webview")
            .expect("select WebView from Settings");
        app.press("id:reader-renderer-blitz")
            .expect("restore Blitz from Settings");
    }

    // 2. Android viewport: Blitz works by default and switching to WebView mounts our zero-patch
    //    native("mail-webview") component.
    {
        let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        ensure_seed();
        let mut cfg = EngineConfig::new(Root::of::<mailstream_nsh::App>());
        cfg.viewport = Size {
            width: px(390.0),
            height: px(844.0),
        };
        cfg.environment.os = Os::Android;
        cfg.environment.safe_area = nsh_core::EdgeInsets {
            top: px(52.0),
            right: px(0.0),
            bottom: px(24.0),
            left: px(0.0),
        };
        #[cfg(target_os = "macos")]
        let mut app =
            Headless::start_with_text_engine(cfg, nsh_platform_macos::CoreTextEngine::default)
                .expect("headless android app starts");
        #[cfg(not(target_os = "macos"))]
        let mut app = Headless::start(cfg).expect("headless android app starts");

        app.wait_for("Native Shell prototype review & Friday demo")
            .expect("android inbox loads");
        app.press("Native Shell prototype review & Friday demo")
            .expect("open HTML thread on android");
        app.wait_for("id:blitz-body-m-design-2")
            .expect("Blitz renders HTML mail on Android");
        app.press("id:reader-switch-webview")
            .expect("switch Android reader to native MailWebView");
        app.wait_for("id:mail-webview-m-design-2")
            .expect("Android native mail-webview component mounts");
        app.press("id:reader-switch-blitz")
            .expect("restore Blitz on Android");
        app.wait_for("id:blitz-body-m-design-2")
            .expect("Blitz remounts on Android");
        drop(guard);
    }
}

#[test]
fn mail_list_scroll_bottom_pagination_and_updates_preserve_scroll_position() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    ensure_seed();
    use mailstream_nsh_core::engine::{Category, Conversation, MailboxRole};
    use mailstream_nsh_core::store::{self, MailboxTarget};
    use nsh_core::prelude::*;

    fn make_conv(idx: usize, prefix: &str, category: Option<Category>) -> Conversation {
        let id = format!("{prefix}-{idx:03}");
        Conversation {
            id: id.clone(),
            account: "sam@example.com".to_owned(),
            subject: format!("Thread {prefix} #{idx:03}"),
            date: Some(format!(
                "2026-12-09T{:02}:{:02}:00Z",
                23usize.saturating_sub(idx / 60),
                59usize.saturating_sub(idx % 60),
            )),
            from: None,
            from_me: false,
            peers: Vec::new(),
            participants: vec![format!("Sender {idx:03}")],
            message_count: 1,
            unread: idx % 3 == 0,
            starred: false,
            has_attachment: false,
            mailboxes: vec![MailboxRole::Inbox],
            snippet: Some(format!("Snippet for {id}")),
            category,
            waiting: false,
            labels: Vec::new(),
            categorizing: false,
            started: false,
            tag: String::new(),
            title: format!("Thread {prefix} #{idx:03}"),
            when: "10:00".to_owned(),
            section: "Today".to_owned(),
            avatar: Default::default(),
        }
    }

    #[derive(Default)]
    struct Harness;

    impl Component for Harness {
        type Props = ();
        type Event = NoEvent;

        fn view(_props: Self::Props, _scope: Scope<Self::Event>) -> impl IntoElement {
            nsh_core::element::desktop::window()
                .id("main")
                .default_size(size(px(900.0), px(460.0)))
                .content(|| {
            let s = store::store();
            if s.conversations.with_untracked(|c| c.is_empty()) {
                let mut page1: Vec<Conversation> = Vec::new();
                let mut w0 = make_conv(0, "inbox", Some(Category::People));
                w0.waiting = true;
                page1.push(w0);
                for i in 1..6 {
                    page1.push(make_conv(i, "inbox", Some(Category::Notification)));
                }
                for i in 6..12 {
                    page1.push(make_conv(i, "inbox", Some(Category::Newsletter)));
                }
                for i in 12..40 {
                    let mut c = make_conv(i, "inbox", Some(Category::People));
                    c.section = if i < 22 { "Today" } else { "Yesterday" }.to_owned();
                    if i % 4 == 0 {
                        c.labels = vec!["Project".to_owned()];
                    }
                    page1.push(c);
                }
                batch(|| {
                    s.mailbox.set(MailboxTarget::Unified(MailboxRole::Inbox));
                    s.conversations.set(page1);
                    s.next_cursor.set(Some("cursor-page-2".to_owned()));
                    s.loading_list.set(false);
                    s.loading_more.set(false);
                    s.list_error.set(None);
                });
            }

            view()
                .flex_1()
                .child(
                    view()
                        .flex_row()
                        .h(px(28.0))
                        .gap(px(4.0))
                        .child(
                            view()
                                .px(px(6.0))
                                .test_id("btn-append-page")
                                .on_press(|| {
                                    let s = store::store();
                                    batch(|| {
                                        s.loading_more.set(false);
                                        s.conversations.update(|list| {
                                            let start = list.len();
                                            list.push(make_conv(
                                                start,
                                                "inbox",
                                                Some(Category::Invitation),
                                            ));
                                            for i in (start + 1)..(start + 40) {
                                                let mut c = make_conv(
                                                    i,
                                                    "inbox",
                                                    Some(Category::People),
                                                );
                                                c.section = "Earlier".to_owned();
                                                list.push(c);
                                            }
                                        });
                                        s.next_cursor.set(Some("cursor-page-3".to_owned()));
                                    });
                                })
                                .child(text("Append")),
                        )
                        .child(
                            view()
                                .px(px(6.0))
                                .test_id("btn-toggle-loading")
                                .on_press(|| {
                                    let s = store::store();
                                    s.loading_list.update(|v| *v = !*v);
                                })
                                .child(text("Loading")),
                        )
                        .child(
                            view()
                                .px(px(6.0))
                                .test_id("btn-mutate-row")
                                .on_press(|| {
                                    let s = store::store();
                                    s.conversations.update(|list| {
                                        if let Some(c) = list.get_mut(35) {
                                            c.starred = !c.starred;
                                            c.unread = !c.unread;
                                        }
                                    });
                                })
                                .child(text("Mutate")),
                        )
                        .child(
                            view()
                                .px(px(6.0))
                                .test_id("btn-switch-sent")
                                .on_press(|| {
                                    let s = store::store();
                                    let sent: Vec<Conversation> = (0..30)
                                        .map(|i| make_conv(i, "sent", Some(Category::People)))
                                        .collect();
                                    batch(|| {
                                        s.mailbox.set(MailboxTarget::Unified(MailboxRole::Sent));
                                        s.conversations.set(sent);
                                        s.next_cursor.set(None);
                                    });
                                })
                                .child(text("Sent")),
                        )
                        .child(
                            view()
                                .px(px(6.0))
                                .test_id("btn-clear-all")
                                .on_press(|| {
                                    store::store().conversations.set(Vec::new());
                                })
                                .child(text("Clear")),
                        ),
                )
                .child(mailstream_nsh_mail::list::mail_list_island())
                })
        }
    }

    let mut cfg = EngineConfig::new(Root::of::<Harness>());
    cfg.viewport = Size {
        width: px(900.0),
        height: px(460.0),
    };
    cfg.environment.os = Os::MacOs;
    #[cfg(target_os = "macos")]
    let mut app = Headless::start_with_text_engine(cfg, nsh_platform_macos::CoreTextEngine::default)
        .expect("headless mail-list harness starts");
    #[cfg(not(target_os = "macos"))]
    let mut app = Headless::start(cfg).expect("headless mail-list harness starts");
    let track_batches = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let batch_creates = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let batch_deletes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let scroll_recreates = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    {
        let track = track_batches.clone();
        let creates = batch_creates.clone();
        let deletes = batch_deletes.clone();
        let recreates = scroll_recreates.clone();
        app.observe(move |_step, batch| {
            if !track.load(std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            for item in &batch.items {
                match item {
                    nsh_core::MountItem::Create { kind, .. } => {
                        creates.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if matches!(kind, nsh_core::ViewKind::Scroll) {
                            recreates.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                    nsh_core::MountItem::Delete { .. } => {
                        deletes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    _ => {}
                }
            }
        });
    }

    app.wait_for("Thread inbox #000").expect("first page renders");
    let is_in_list_viewport = |app: &Headless, label: &str| -> bool {
        let Some(list_box) = app.screen().layout("id:mail-list").ok().flatten() else {
            return false;
        };
        let Some(item_box) = app
            .screen()
            .layout(&format!("id:mail-list >> {label}"))
            .ok()
            .flatten()
        else {
            return false;
        };
        !item_box.clipped
            && item_box.bounds.origin.y.0 >= list_box.bounds.origin.y.0 - 2.0
            && item_box.bounds.origin.y.0
                < list_box.bounds.origin.y.0 + list_box.bounds.size.height.0
    };

    // 1. Scroll down to the bottom of page 1.
    app.scroll("id:mail-list", px(4000.0))
        .expect("scroll mail list to bottom");
    app.wait_for("Thread inbox #039")
        .expect("last row of page 1 becomes visible");
    assert!(
        !is_in_list_viewport(&app, "Thread inbox #000"),
        "top row must be scrolled out of view before pagination"
    );
    let y_before = app
        .screen()
        .layout("id:mail-list >> Thread inbox #039")
        .expect("query bottom row")
        .expect("bottom row visible")
        .bounds
        .origin
        .y
        .0;

    // 2. Append page 2 (simulating on_load_more pagination completion): must NOT bounce to top
    //    and must NOT tear down & recreate the virtualized list cells.
    batch_creates.store(0, std::sync::atomic::Ordering::Relaxed);
    batch_deletes.store(0, std::sync::atomic::Ordering::Relaxed);
    scroll_recreates.store(0, std::sync::atomic::Ordering::Relaxed);
    track_batches.store(true, std::sync::atomic::Ordering::Relaxed);
    app.press("id:btn-append-page")
        .expect("append page 2");
    app.wait(Duration::from_millis(80)).expect("settle after page 2");
    track_batches.store(false, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        scroll_recreates.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "pagination must never recreate the ScrollView"
    );
    assert!(
        batch_deletes.load(std::sync::atomic::Ordering::Relaxed) < 150,
        "pagination must not dispose/recreate all mounted list cells (got {} deletes)",
        batch_deletes.load(std::sync::atomic::Ordering::Relaxed),
    );
    assert!(
        !is_in_list_viewport(&app, "Thread inbox #000"),
        "pagination must NOT bounce scroll back to top row #000"
    );
    let y_after_page = app
        .screen()
        .layout("id:mail-list >> Thread inbox #039")
        .expect("query row #039 after pagination")
        .expect("row #039 must remain in view after page 2 loads")
        .bounds
        .origin
        .y
        .0;
    assert!(
        (y_after_page - y_before).abs() < 40.0,
        "row #039 jumped unexpectedly on pagination: before={y_before}, after={y_after_page}"
    );

    // 3. Background loading_list toggle must emit zero list cell churn and preserve scroll.
    batch_creates.store(0, std::sync::atomic::Ordering::Relaxed);
    batch_deletes.store(0, std::sync::atomic::Ordering::Relaxed);
    track_batches.store(true, std::sync::atomic::Ordering::Relaxed);
    app.press("id:btn-toggle-loading")
        .expect("loading_list = true");
    app.press("id:btn-toggle-loading")
        .expect("loading_list = false");
    app.wait(Duration::from_millis(40)).expect("settle after loading_list toggle");
    track_batches.store(false, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        batch_deletes.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "toggling loading_list on a non-empty list must not tear down any list views"
    );

    // 4. Live row mutation must NOT bounce to top.
    app.press("id:btn-mutate-row")
        .expect("mutate conversation row");
    app.wait(Duration::from_millis(80)).expect("settle after live updates");
    assert!(
        !is_in_list_viewport(&app, "Thread inbox #000"),
        "loading_list / live row updates must NOT bounce scroll back to top"
    );
    assert!(
        is_in_list_viewport(&app, "Thread inbox #039"),
        "row #039 must stay visible after background loading toggle and row mutation"
    );
    // 4. Continue scrolling down into page 2 rows.
    app.scroll("id:mail-list", px(4000.0))
        .expect("scroll down into page 2");
    app.wait_for("Thread inbox #079")
        .expect("last row of page 2 is reachable");

    // 5. Switching mailbox resets scroll to the top of the new mailbox.
    app.press("id:btn-switch-sent")
        .expect("switch to Sent mailbox");
    app.wait_for("Thread sent #000")
        .expect("switching mailbox shows top row of Sent");
    assert!(
        is_in_list_viewport(&app, "Thread sent #000"),
        "switching mailbox should reset scroll to the top of Sent"
    );

    // 6. Clearing all conversations transitions cleanly to empty state.
    app.press("id:btn-clear-all")
        .expect("clear conversations");
    app.wait_for("No conversations")
        .expect("empty state renders when mailbox has 0 conversations");
}

#[test]
fn chat_spaces_bottom_pagination_and_reader_refresh_preserve_scroll_position() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    ensure_seed();
    use mailstream_nsh_core::engine::{ChatAccount, ChatSpace, ChatSpaceKind, ChatSpaces};
    use mailstream_nsh_core::store;
    use nsh_core::prelude::*;

    fn make_space(idx: usize) -> ChatSpace {
        ChatSpace {
            account: "sam@example.com".to_owned(),
            space: format!("spaces/sp-{idx:03}"),
            kind: ChatSpaceKind::Space,
            title: format!("Room #{idx:03}"),
            preview: format!("Latest message in room #{idx:03}"),
            date: "10:00".to_owned(),
            section: "Today".to_owned(),
            activity: None,
            unread: idx % 4 == 0,
            attachment: false,
            avatar_key: format!("room{idx}@example.com"),
            avatar_name: format!("Room #{idx:03}"),
            avatar_color_key: format!("spaces/sp-{idx:03}"),
            avatar_url: None,
            avatar: Default::default(),
        }
    }

    #[derive(Default)]
    struct ChatSpacesHarness;

    impl Component for ChatSpacesHarness {
        type Props = ();
        type Event = NoEvent;

        fn view(_props: Self::Props, _scope: Scope<Self::Event>) -> impl IntoElement {
            nsh_core::element::desktop::window()
                .id("chat-scroll-harness")
                .default_size(size(px(960.0), px(420.0)))
                .content(|| {
                    let s = store::store();
                    if s.chat_spaces.with_untracked(|r| r.is_none()) {
                        s.chat_spaces.set(Some(ChatSpaces {
                            accounts: vec![ChatAccount {
                                id: "sam@example.com".to_owned(),
                                label: "Sam".to_owned(),
                                can_start: true,
                                unread: 0,
                            }],
                            loading: false,
                            spaces: (0..30).map(make_space).collect(),
                            more: false,
                        }));
                    }
                    let controls = view()
                        .h(px(28.0))
                        .flex_row()
                        .gap(px(4.0))
                        .child(
                            view()
                                .test_id("btn-chat-append")
                                .on_press(|| {
                                    let s = store::store();
                                    s.chat_spaces.update(|res| {
                                        if let Some(r) = res.as_mut() {
                                            let start = r.spaces.len();
                                            for i in start..start + 20 {
                                                r.spaces.push(make_space(i));
                                            }
                                            r.more = true;
                                        }
                                    });
                                })
                                .child(text("append")),
                        );
                    view()
                        .flex_1()
                        .child(controls)
                        .child(mailstream_nsh::ui::chat::chat_view())
                })
        }
    }

    let mut cfg = EngineConfig::new(Root::of::<ChatSpacesHarness>());
    cfg.viewport = Size {
        width: px(960.0),
        height: px(420.0),
    };
    cfg.environment.os = Os::MacOs;
    #[cfg(target_os = "macos")]
    let mut app = Headless::start_with_text_engine(cfg, nsh_platform_macos::CoreTextEngine::default)
        .expect("chat spaces harness starts");
    #[cfg(not(target_os = "macos"))]
    let mut app = Headless::start(cfg).expect("chat spaces harness starts");

    app.wait_for("Room #000").expect("first space renders");
    app.scroll("id:chat-spaces-scroll", px(4000.0))
        .expect("scroll chat spaces to bottom");
    app.wait_for("Room #029").expect("last space of page 1 visible");
    let y_before = app
        .screen()
        .layout("id:chat-space-spaces-sp-029")
        .expect("query last space")
        .expect("last space visible")
        .bounds
        .origin
        .y
        .0;

    app.press("id:btn-chat-append").expect("append page 2 spaces");
    app.wait(Duration::from_millis(60)).expect("settle after chat page 2");
    let y_after = app
        .screen()
        .layout("id:chat-space-spaces-sp-029")
        .expect("query room #029 after append")
        .expect("room #029 stays rendered")
        .bounds
        .origin
        .y
        .0;
    assert!(
        (y_after - y_before).abs() < 30.0,
        "chat spaces pagination must not bounce scroll: before={y_before}, after={y_after}"
    );
}

#[test]
fn compose_drag_reposition_and_resize() {
    let (mut app, _guard) = start_app();

    app.wait_for("Waiting on you").expect("inbox loads");
    app.press("id:compose-button").expect("open compose column");
    app.wait_for("id:compose-column").expect("docked compose renders");

    // 1. Docked trailing compose: dragging resize handle left widens the column, right narrows it.
    let w0 = app
        .screen()
        .layout("id:compose-column")
        .expect("query compose-column")
        .expect("compose-column visible")
        .bounds
        .size
        .width
        .0;
    app.drag(
        "id:compose-resize-handle",
        point(px(-90.0), px(0.0)),
        DragOptions::default(),
    )
    .expect("drag trailing resize handle left");
    let w_wider = app
        .screen()
        .layout("id:compose-column")
        .expect("query compose-column wider")
        .expect("compose-column visible")
        .bounds
        .size
        .width
        .0;
    assert!(
        w_wider > w0 + 60.0,
        "dragging trailing resize handle left should widen compose: before={w0}, after={w_wider}"
    );

    app.drag(
        "id:compose-resize-handle",
        point(px(120.0), px(0.0)),
        DragOptions::default(),
    )
    .expect("drag trailing resize handle right");
    let w_narrower = app
        .screen()
        .layout("id:compose-column")
        .expect("query compose-column narrower")
        .expect("compose-column visible")
        .bounds
        .size
        .width
        .0;
    assert!(
        w_narrower < w_wider - 80.0,
        "dragging trailing resize handle right should narrow compose: wider={w_wider}, narrower={w_narrower}"
    );

    // 2. Docked leading compose (swapped): dragging resize handle right widens the column.
    app.press("id:compose-swap").expect("swap compose to leading side");
    app.wait_for("id:compose-column").expect("leading compose renders");
    let w_lead_before = app
        .screen()
        .layout("id:compose-column")
        .expect("query leading compose")
        .expect("leading compose visible")
        .bounds
        .size
        .width
        .0;
    app.drag(
        "id:compose-resize-handle",
        point(px(80.0), px(0.0)),
        DragOptions::default(),
    )
    .expect("drag leading resize handle right");
    let w_lead_after = app
        .screen()
        .layout("id:compose-column")
        .expect("query leading compose after drag")
        .expect("leading compose visible")
        .bounds
        .size
        .width
        .0;
    assert!(
        w_lead_after > w_lead_before + 50.0,
        "dragging leading resize handle right should widen compose: before={w_lead_before}, after={w_lead_after}"
    );

    // 3. Floating compose: dragging the title bar moves the card cleanly across the window
    // without remounting or losing pointer capture.
    app.press("id:compose-float").expect("float compose card");
    app.wait_for("id:compose-floating").expect("floating compose renders");
    let before = app
        .screen()
        .layout("id:compose-floating")
        .expect("query compose-floating")
        .expect("compose-floating visible")
        .bounds;
    app.drag(
        "id:compose-title-bar",
        point(px(-160.0), px(-110.0)),
        DragOptions::default(),
    )
    .expect("drag floating compose title bar");
    let moved = app
        .screen()
        .layout("id:compose-floating")
        .expect("query compose-floating after drag")
        .expect("compose-floating visible")
        .bounds;
    assert!(
        moved.origin.x.0 < before.origin.x.0 - 100.0
            && moved.origin.y.0 < before.origin.y.0 - 60.0,
        "dragging title bar should move floating compose: before={before:?}, moved={moved:?}"
    );
    assert!(
        (moved.size.width.0 - before.size.width.0).abs() < 1.0
            && (moved.size.height.0 - before.size.height.0).abs() < 1.0,
        "moving floating compose must preserve size: before={before:?}, moved={moved:?}"
    );

    // 4. Dragging past the top-left edge clamps at the inset and remains immediately draggable back.
    app.drag(
        "id:compose-title-bar",
        point(px(-1500.0), px(-1500.0)),
        DragOptions::default(),
    )
    .expect("drag floating compose past top-left");
    let clamped = app
        .screen()
        .layout("id:compose-floating")
        .expect("query clamped floating compose")
        .expect("compose-floating visible")
        .bounds;
    assert!(
        (clamped.origin.x.0 - 10.0).abs() < 1.5 && (clamped.origin.y.0 - 10.0).abs() < 1.5,
        "floating compose should clamp to 10pt edge inset: clamped={clamped:?}"
    );
    app.drag(
        "id:compose-title-bar",
        point(px(140.0), px(90.0)),
        DragOptions::default(),
    )
    .expect("drag floating compose back down-right");
    let back = app
        .screen()
        .layout("id:compose-floating")
        .expect("query floating compose after return drag")
        .expect("compose-floating visible")
        .bounds;
    assert!(
        back.origin.x.0 > clamped.origin.x.0 + 90.0 && back.origin.y.0 > clamped.origin.y.0 + 50.0,
        "floating compose should move back smoothly after clamping: clamped={clamped:?}, back={back:?}"
    );

    // 5. Dragging the top-left resize handle grows the floating card while anchoring bottom-right.
    let br_before = (
        back.origin.x.0 + back.size.width.0,
        back.origin.y.0 + back.size.height.0,
    );
    app.drag(
        "id:compose-float-resize",
        point(px(-70.0), px(-50.0)),
        DragOptions::default(),
    )
    .expect("drag top-left resize handle");
    let resized = app
        .screen()
        .layout("id:compose-floating")
        .expect("query floating compose after resize")
        .expect("compose-floating visible")
        .bounds;
    assert!(
        resized.size.width.0 > back.size.width.0 + 40.0
            && resized.size.height.0 > back.size.height.0 + 30.0,
        "top-left resize handle should grow floating compose: before={back:?}, after={resized:?}"
    );
    let br_after = (
        resized.origin.x.0 + resized.size.width.0,
        resized.origin.y.0 + resized.size.height.0,
    );
    assert!(
        (br_after.0 - br_before.0).abs() < 2.0 && (br_after.1 - br_before.1).abs() < 2.0,
        "top-left resize must keep bottom-right anchored: before={br_before:?}, after={br_after:?}"
    );

    // 6. Clicking buttons inside the floating title bar still works (TouchClaim::on_move doesn't steal taps).
    app.press("id:compose-float").expect("re-dock compose via title bar button");
    app.wait_for("id:compose-column").expect("compose re-docked");
    app.press("id:compose-close").expect("close empty compose draft");
    app.wait_for_gone("id:compose-column", Duration::from_secs(2))
        .expect("compose closed");
}

#[test]
fn mobile_and_desktop_lifecycle_bridge_updates_engine_foreground() {
    let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    ensure_seed();

    // Mobile (Android): Background pauses the engine, Active resumes it.
    {
        let mut cfg = EngineConfig::new(Root::of::<mailstream_nsh::App>());
        cfg.viewport = Size {
            width: px(412.0),
            height: px(892.0),
        };
        cfg.environment.os = Os::Android;
        cfg.environment.network = Network::new(NetworkKind::Wifi);
        #[cfg(target_os = "macos")]
        let mut app = Headless::start_with_text_engine(cfg, nsh_platform_macos::CoreTextEngine::default)
            .expect("mobile headless app starts");
        #[cfg(not(target_os = "macos"))]
        let mut app = Headless::start(cfg).expect("mobile headless app starts");
        app.wait_for("Waiting on you").expect("mobile inbox loads");
        assert!(
            mailstream_nsh::engine::engine().is_foreground(),
            "engine starts in foreground"
        );

        app.set_environment("android-background", |e| {
            e.lifecycle = Lifecycle::Background;
        })
        .expect("move mobile app to background");
        assert!(
            !mailstream_nsh::engine::engine().is_foreground(),
            "mobile Background must call Engine::set_foreground(false)"
        );

        app.set_environment("android-active", |e| {
            e.lifecycle = Lifecycle::Active;
        })
        .expect("resume mobile app to active");
        assert!(
            mailstream_nsh::engine::engine().is_foreground(),
            "mobile Active return must call Engine::set_foreground(true)"
        );

        app.set_environment("android-cellular", |e| {
            e.network = Network::new(NetworkKind::Cellular);
        })
        .expect("switch network Wifi -> Cellular");
        app.set_environment("android-offline", |e| {
            e.network = Network::new(NetworkKind::None);
        })
        .expect("drop offline");
        app.set_environment("android-back-online", |e| {
            e.network = Network::new(NetworkKind::Wifi);
        })
        .expect("recover network None -> Wifi");
    }

    // Desktop (macOS): occluded/hidden Background keeps the desktop engine foregrounded so Push,
    // notifications, and iroh sync with mobile peers keep running; returning Active & wake succeed.
    {
        let mut cfg = EngineConfig::new(Root::of::<mailstream_nsh::App>());
        cfg.viewport = Size {
            width: px(1240.0),
            height: px(800.0),
        };
        cfg.environment.os = Os::MacOs;
        #[cfg(target_os = "macos")]
        let mut app = Headless::start_with_text_engine(cfg, nsh_platform_macos::CoreTextEngine::default)
            .expect("desktop headless app starts");
        #[cfg(not(target_os = "macos"))]
        let mut app = Headless::start(cfg).expect("desktop headless app starts");
        app.wait_for("Waiting on you").expect("desktop inbox loads");

        app.set_environment("macos-occluded", |e| {
            e.lifecycle = Lifecycle::Background;
        })
        .expect("occlude desktop app");
        assert!(
            mailstream_nsh::engine::engine().is_foreground(),
            "desktop occlusion must not pause the engine"
        );

        app.set_environment("macos-active", |e| {
            e.lifecycle = Lifecycle::Active;
        })
        .expect("reactivate desktop app");
        app.set_environment("macos-wake", |e| {
            e.wake_count = e.wake_count.wrapping_add(1);
        })
        .expect("desktop wake from sleep");
        assert!(mailstream_nsh::engine::engine().is_foreground());
    }

    drop(guard);
}

#[test]
fn active_search_refreshes_after_engine_conversation_events() {
    let (mut app, _guard) = start_app();

    app.wait_for("Native Shell prototype review & Friday demo")
        .expect("inbox loads");
    app.type_text("id:search-input", "prototype")
        .expect("enter search query");
    app.wait_for("Native Shell prototype review & Friday demo")
        .expect("search results show matching conversation");

    // Archive the search hit via context menu (removes it optimistically), then Undo so the engine
    // emits Event::Conversations: active search must silently refresh and show the restored hit.
    app.right_click("Native Shell prototype review & Friday demo")
        .expect("right-click search result");
    app.choose_menu_item("Archive")
        .expect("archive search result from context menu");
    app.wait_for("Undo").expect("archive shows Undo toast");
    app.wait_for_gone(
        "Native Shell prototype review & Friday demo",
        Duration::from_secs(2),
    )
    .expect("archived hit removed from active search results");
    app.press("Undo").expect("press Undo");
    app.wait_for("Native Shell prototype review & Friday demo")
        .expect("Event::Conversations must refresh active search results after Undo");
}

#[test]
fn resolve_waiting_on_you_top_level_on_android_and_desktop() {
    let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    ensure_seed();

    // 1. Android phone viewport (390×844): one-tap Resolve directly on Waiting-on-you row,
    //    top-level Reader toolbar, clickable Reader waiting pill, and Tag sheet — zero submenus.
    {
        let mut cfg = EngineConfig::new(Root::of::<mailstream_nsh::App>());
        cfg.viewport = Size {
            width: px(390.0),
            height: px(844.0),
        };
        cfg.environment.os = Os::Android;
        #[cfg(target_os = "macos")]
        let mut app = Headless::start_with_text_engine(
            cfg,
            nsh_platform_macos::CoreTextEngine::default,
        )
        .expect("android phone headless app starts");
        #[cfg(not(target_os = "macos"))]
        let mut app = Headless::start(cfg).expect("android phone headless app starts");

        app.wait_for("Waiting on you").expect("Android inbox loads Waiting on you");
        app.wait_for("Native Shell prototype review & Friday demo")
            .expect("Waiting conversation renders");

        // Direct Level-1 Resolve pill on the Waiting-on-you row itself (no hover / long-press / submenu)
        let resolve_btn = app
            .screen()
            .layout("id:row-resolve-sam@example.com|m-design-1@nsh.example")
            .expect("query row-resolve button")
            .expect("Waiting-on-you row renders inline Resolve button on Android");
        assert!(
            resolve_btn.bounds.origin.x.0 + resolve_btn.bounds.size.width.0 <= 390.0,
            "row Resolve button fits inside 390px phone viewport: {:?}",
            resolve_btn.bounds
        );
        app.press("id:row-resolve-sam@example.com|m-design-1@nsh.example")
            .expect("tap inline Resolve button on Android Waiting-on-you row");
        app.wait_for("Resolved Waiting on you")
            .expect("inline row Resolve shows confirmation toast");
        assert!(
            app.screen().layout("id:reader-pane").unwrap().is_none(),
            "tapping inline row Resolve must not open the reader"
        );

        // Undo restores the Waiting-on-you item so we can verify Reader & Tag sheet flows too
        app.wait_for("Undo").expect("Resolve toast offers Undo");
        app.press("Undo").expect("undo inline Resolve");
        app.wait_for("id:row-resolve-sam@example.com|m-design-1@nsh.example")
            .expect("Undo restores Waiting-on-you row and inline Resolve button");
        app.press("Native Shell prototype review & Friday demo")
            .expect("open waiting conversation in Android Reader");
        app.wait_for("id:reader-resolve-button")
            .expect("Reader top-level toolbar shows Resolve button");
        app.wait_for("id:reader-waiting-pill")
            .expect("Reader header shows clickable Waiting on you · Resolve pill");

        let tb_btn = app
            .screen()
            .layout("id:reader-resolve-button")
            .unwrap()
            .expect("reader-resolve-button layout");
        assert!(
            tb_btn.bounds.origin.x.0 + tb_btn.bounds.size.width.0 <= 390.0,
            "reader toolbar Resolve button fits inside 390px viewport: {:?}",
            tb_btn.bounds
        );

        // Tap clickable Waiting-on-you pill -> immediately resolves & updates toolbar live
        app.press("id:reader-waiting-pill")
            .expect("tap Waiting on you · Resolve pill in Reader");
        app.wait_for_gone("id:reader-waiting-pill", Duration::from_secs(2))
            .expect("Waiting on you pill disappears immediately on resolve");
        app.wait_for("id:reader-waiting-button")
            .expect("toolbar switches live to Mark as Waiting on you button");

        // Mark back as Waiting on you from toolbar -> both Resolve controls reappear live
        app.press("id:reader-waiting-button")
            .expect("re-mark Waiting on you from Reader toolbar");
        app.wait_for("id:reader-resolve-button")
            .expect("toolbar switches live back to Resolve button");
        app.wait_for("id:reader-waiting-pill")
            .expect("Waiting on you pill reappears live");

        // Resolve directly from Reader top-level toolbar button
        app.press("id:reader-resolve-button")
            .expect("tap Resolve button in Reader top-level toolbar");
        app.wait_for_gone("id:reader-waiting-pill", Duration::from_secs(2))
            .expect("toolbar Resolve clears Waiting on you live");
        app.wait_for("id:reader-waiting-button")
            .expect("toolbar updates to Mark as Waiting on you after resolve");

        // Tag sheet also exposes top-level Mark / Resolve Waiting on you
        app.press("id:reader-tag-button")
            .expect("open Tag sheet from Reader");
        app.wait_for("id:tag-waiting-toggle")
            .expect("Tag sheet shows top-level Waiting on you toggle");
        app.press("id:tag-waiting-toggle")
            .expect("mark Waiting on you from Tag sheet");
        app.wait_for("Resolve Waiting on you")
            .expect("Tag sheet toggle switches to Resolve Waiting on you");
        app.press("id:tag-waiting-toggle")
            .expect("resolve Waiting on you from Tag sheet");
        app.wait_for_gone("id:reader-waiting-pill", Duration::from_secs(2))
            .expect("Tag sheet Resolve clears Waiting on you");

        // Restore seeded waiting state via Undo so subsequent tests see clean fixture
        app.press("Undo").expect("restore seeded waiting state");
        app.wait_for("id:reader-waiting-pill")
            .expect("Undo restores waiting state");
    }

    // 2. Desktop (1240×800): top-level context menu puts Resolve Waiting on You first,
    //    and row inline Resolve pill works in one click without hover or opening the reader.
    {
        let mut cfg = EngineConfig::new(Root::of::<mailstream_nsh::App>());
        cfg.viewport = Size {
            width: px(1240.0),
            height: px(800.0),
        };
        cfg.environment.os = Os::MacOs;
        #[cfg(target_os = "macos")]
        let mut app = Headless::start_with_text_engine(
            cfg,
            nsh_platform_macos::CoreTextEngine::default,
        )
        .expect("desktop headless app starts");
        #[cfg(not(target_os = "macos"))]
        let mut app = Headless::start(cfg).expect("desktop headless app starts");

        app.wait_for("Waiting on you").expect("desktop inbox loads");
        app.right_click("id:mail-list >> Q4 Desktop & Mobile Roadmap Sign-off")
            .expect("right-click Waiting-on-you row");
        let entries = app.menu().expect("context menu opens");
        assert_eq!(
            entries.first().map(|e| e.label.as_str()),
            Some("Resolve Waiting on You"),
            "Resolve Waiting on You must be the first top-level context menu item: {:?}",
            entries.iter().map(|e| &e.label).collect::<Vec<_>>()
        );
        app.choose_menu_item("Resolve Waiting on You")
            .expect("resolve Waiting on you from top-level context menu");
        app.wait_for("Resolved Waiting on you")
            .expect("context menu Resolve confirms via toast");

        // Click inline Resolve button directly on the remaining desktop Waiting-on-you row
        // (no hover or secondary menu required)
        app.press("id:mail-list >> label:Resolve Waiting on you")
            .expect("click inline Resolve button on desktop row");
        app.wait_for_gone("Waiting on you", Duration::from_secs(2))
            .expect("resolving the last Waiting-on-you row clears the Waiting on you section");
        assert!(
            app.screen().layout("id:reader-pane").unwrap().is_none(),
            "clicking desktop inline Resolve must not open the reader"
        );

        // Restore both seeded waiting items via Undo
        app.press("Undo").expect("restore second waiting item");
        app.wait_for("Waiting on you").expect("Waiting on you restored");
        app.press_key("mod+z").expect("restore first waiting item");
    }

    drop(guard);
}

#[test]
fn android_long_press_secondary_menu_mail_bundle_multi_select_and_chat() {
    let (mut app, _guard) = start_android_phone_app();

    // 1. Long-pressing a single conversation row opens the bottom secondary menu without opening reader.
    app.wait_for("Waiting on you").expect("mobile inbox loads");
    app.long_press("id:mail-list >> Native Shell prototype review & Friday demo")
        .expect("long-press conversation row on Android");
    app.wait_for("id:mail-context-menu")
        .expect("Android secondary menu sheet opens");
    assert!(
        app.screen().layout("id:reader-pane").unwrap().is_none(),
        "long-press must not open the reading pane"
    );

    let sheet_bounds = app
        .screen()
        .layout("id:mail-context-menu")
        .expect("query sheet layout")
        .expect("sheet renders")
        .bounds;
    assert!(
        sheet_bounds.origin.x.0 >= 0.0
            && sheet_bounds.origin.x.0 + sheet_bounds.size.width.0 <= 390.5
            && sheet_bounds.origin.y.0 + sheet_bounds.size.height.0 <= 844.0 - 24.0 + 0.5,
        "Android secondary menu sheet must stay inside 390×844 safe area (bottom >= 24pt): {sheet_bounds:?}"
    );
    app.wait_for("id:mail-menu-reply").expect("Reply quick tile renders");
    app.wait_for("id:mail-menu-reply-all").expect("Reply All quick tile renders");
    app.wait_for("id:mail-menu-forward").expect("Forward quick tile renders");
    app.wait_for("id:mail-menu-resolve-waiting")
        .expect("Resolve Waiting on You action renders");
    app.wait_for("id:mail-menu-tag").expect("Tag action renders");
    app.wait_for("id:mail-menu-select").expect("Select action renders");
    app.wait_for("id:mail-menu-archive").expect("Archive action renders");
    app.wait_for("id:mail-menu-trash").expect("Move to Trash action renders");

    // Android Back dismisses the secondary menu while keeping Inbox open.
    app.back().expect("Android Back dismisses secondary menu");
    app.wait_for_gone("id:mail-context-menu", Duration::from_secs(2))
        .expect("secondary menu closed on Android Back");
    app.wait_for("Waiting on you").expect("inbox remains visible after menu dismiss");

    // 2. Tag… from secondary menu closes the menu and opens the Tag editor overlay.
    app.long_press("id:mail-list >> Native Shell prototype review & Friday demo")
        .expect("long-press row to open Tag editor");
    app.wait_for("id:mail-menu-tag").expect("Tag… action visible");
    app.press("id:mail-menu-tag").expect("choose Tag… from Android menu");
    app.wait_for_gone("id:mail-context-menu", Duration::from_secs(2))
        .expect("secondary menu closes when opening Tag editor");
    app.wait_for("id:tag-editor").expect("Tag editor opens from secondary menu");
    app.back().expect("Android Back closes Tag editor");
    app.wait_for_gone("id:tag-editor", Duration::from_secs(2))
        .expect("Tag editor closed");

    // 3. Select & multi-select long press applies batch menu (no Reply, shows count & Clear Selection).
    app.long_press("id:mail-list >> Native Shell prototype review & Friday demo")
        .expect("long-press first row to select");
    app.wait_for("id:mail-menu-select").expect("Select action visible");
    app.press("id:mail-menu-select").expect("select first conversation");
    app.wait_for("1 selected").expect("selection bar shows 1 selected");

    app.long_press("id:mail-list >> Q4 Desktop & Mobile Roadmap Sign-off")
        .expect("long-press second unselected row to add to selection");
    app.wait_for("id:mail-menu-select").expect("Select action visible for second row");
    app.press("id:mail-menu-select").expect("select second conversation");
    app.wait_for("2 selected").expect("selection bar shows 2 selected");

    app.long_press("id:mail-list >> Native Shell prototype review & Friday demo")
        .expect("long-press inside active multi-selection");
    app.wait_for("2 conversations").expect("multi-select header shows conversation count");
    assert!(
        app.screen().layout("id:mail-menu-reply").unwrap().is_none(),
        "multi-select secondary menu must hide single-thread Reply"
    );
    app.wait_for("Clear Selection").expect("multi-select menu offers Clear Selection");
    app.press("id:mail-menu-select").expect("clear selection from secondary menu");
    app.wait_for_gone("id:selection-bar", Duration::from_secs(2))
        .expect("selection bar hides after Clear Selection");

    // 4. Smart Bundle row long press opens bundle secondary menu and Open enters the bundle layer,
    //    where long-pressing a bundled conversation also opens its secondary menu.
    app.long_press("id:bundle-notifications")
        .expect("long-press Notifications bundle row");
    app.wait_for("id:mail-menu-bundle-open")
        .expect("bundle secondary menu offers Open Notifications");
    app.wait_for("id:mail-menu-bundle-archive")
        .expect("bundle secondary menu offers Archive All");
    app.press("id:mail-menu-bundle-open")
        .expect("open Notifications bundle from secondary menu");
    app.wait_for("Release v0.8.1 published")
        .expect("bundle layer opens");
    app.long_press("id:bundle-list >> Release v0.8.1 published")
        .expect("long-press conversation inside bundle layer");
    app.wait_for("id:mail-context-menu")
        .expect("secondary menu opens inside bundle layer");
    app.back().expect("first Back closes secondary menu");
    app.wait_for_gone("id:mail-context-menu", Duration::from_secs(2))
        .expect("menu closes inside bundle");
    app.back().expect("second Back closes bundle layer");
    app.wait_for("Waiting on you").expect("back on Inbox");

    // 5. Chat message long press on Android opens the Chat message action sheet and Back closes it.
    app.press("id:mail-compact-menu").expect("open compact drawer");
    app.wait_for("id:tab-chat").expect("Chat nav item visible");
    app.press("id:tab-chat").expect("switch to Chat");
    app.wait_for("id:chat-space-spaces-design-team").expect("Chat spaces render");
    app.press("id:chat-space-spaces-design-team").expect("open Chat space");
    app.wait_for("id:chat-msg-log-spaces/design-team/messages/m1")
        .expect("seeded Chat message renders");
    app.long_press("id:chat-msg-log-spaces/design-team/messages/m1")
        .expect("long-press chat message on Android");
    app.wait_for("id:chat-message-sheet")
        .expect("Chat message action sheet opens on Android long-press");
    app.wait_for("id:chat-sheet-reply")
        .expect("Chat message sheet offers Reply in Thread");
    app.wait_for("id:chat-sheet-copy")
        .expect("Chat message sheet offers Copy Text");
    app.back().expect("Android Back closes chat message sheet");
    app.wait_for_gone("id:chat-message-sheet", Duration::from_secs(2))
        .expect("chat message sheet dismissed on Back");

    // 6. Wide Android tablet viewport (1024×768): long-press on recycled row opens anchored popover.
    app.press("id:chat-back-spaces")
        .or_else(|_| app.back())
        .expect("leave chat timeline");
    app.back().expect("return from Chat to Mail");
    app.wait_for("Waiting on you").expect("back on Mail inbox");
    app.set_viewport(Size {
        width: px(1024.0),
        height: px(768.0),
    })
    .expect("resize to Android tablet viewport");
    app.wait(Duration::from_millis(120)).expect("tablet layout settles");
    app.long_press("id:mail-list >> Native Shell prototype review & Friday demo")
        .expect("long-press recycled row on Android tablet");
    app.wait_for("id:mail-context-menu")
        .expect("anchored floating secondary menu opens on Android tablet");
    let popover_bounds = app
        .screen()
        .layout("id:mail-context-menu")
        .expect("query tablet popover layout")
        .expect("tablet popover renders")
        .bounds;
    assert!(
        popover_bounds.size.width.0 <= 280.0
            && popover_bounds.origin.x.0 >= 0.0
            && popover_bounds.origin.x.0 + popover_bounds.size.width.0 <= 1024.5,
        "tablet secondary menu should render as compact floating popover inside 1024pt width: {popover_bounds:?}"
    );
    app.back().expect("Android Back closes tablet popover");
    app.wait_for_gone("id:mail-context-menu", Duration::from_secs(2))
        .expect("tablet popover closed");
}

#[test]
fn archive_and_trash_preserve_reader_and_advance_focus() {
    let (mut app, _guard) = start_app();

    app.wait_for("Native Shell prototype review & Friday demo")
        .expect("inbox loads");
    app.wait_for("Q4 Desktop & Mobile Roadmap Sign-off")
        .expect("second conversation loads");

    // Open the first conversation in the reading pane.
    app.press("id:mail-list >> Native Shell prototype review & Friday demo")
        .expect("open first conversation");
    app.wait_for("id:reader-pane").expect("reader opens");

    // Archive a DIFFERENT conversation via context menu: the open reader must stay on the first
    // conversation untouched.
    app.right_click("id:mail-list >> Q4 Desktop & Mobile Roadmap Sign-off")
        .expect("right-click second conversation");
    app.choose_menu_item("Archive")
        .expect("archive unrelated conversation");
    app.wait_for_gone(
        "id:mail-list >> Q4 Desktop & Mobile Roadmap Sign-off",
        Duration::from_secs(2),
    )
    .expect("unrelated archived row leaves list");
    assert!(
        app.screen().layout("id:reader-pane").unwrap().is_some(),
        "archiving an unrelated row must keep the reading pane open"
    );
    app.wait_for("id:reader-pane >> Native Shell prototype review & Friday demo")
        .expect("open reader stays on original conversation");

    // Restore the second conversation so we can verify sequential archiving of the open thread.
    app.wait_for("Undo").expect("archive toast offers Undo");
    app.press("Undo").expect("restore second conversation");
    app.wait_for("id:mail-list >> Q4 Desktop & Mobile Roadmap Sign-off")
        .expect("second conversation restored");

    // Archive the currently open conversation via `e`: the reading pane must stay open and
    // advance cleanly to the next visible conversation (with focus synced so a second `e` works).
    app.press_key("e").expect("archive open conversation via e");
    app.wait_for_gone(
        "id:mail-list >> Native Shell prototype review & Friday demo",
        Duration::from_secs(2),
    )
    .expect("archived open conversation leaves list");
    assert!(
        app.screen().layout("id:reader-pane").unwrap().is_some(),
        "archiving the open conversation must keep the reading pane open on the next conversation"
    );
    app.wait_for("id:reader-pane >> Q4 Desktop & Mobile Roadmap Sign-off")
        .expect("reader advances to next visible conversation");
    app.wait_for("Archived conversation")
        .expect("first archive toast appears");

    // Pressing `mod+backspace` trashes the newly advanced conversation (proving focused_id synced
    // and Trash also keeps the reading pane open).
    app.press_key("mod+backspace")
        .expect("trash advanced conversation via mod+backspace");
    app.wait_for_gone(
        "id:mail-list >> Q4 Desktop & Mobile Roadmap Sign-off",
        Duration::from_secs(2),
    )
    .expect("mod+backspace trashes the newly advanced conversation");
    assert!(
        app.screen().layout("id:reader-pane").unwrap().is_some(),
        "reader stays open after trash"
    );

    // Wait for the Trash toast so its Undo step is registered, then undo both actions cleanly.
    app.wait_for("Moved to Trash").expect("trash toast appears");
    app.press("Undo").expect("undo trash");
    app.wait_for("id:mail-list >> Q4 Desktop & Mobile Roadmap Sign-off")
        .expect("trashed conversation restored");
    app.wait_for("Undone").expect("trash undo finishes");
    app.press_key("mod+z").expect("undo archive");
    app.wait_for("id:mail-list >> Native Shell prototype review & Friday demo")
        .expect("archived conversation restored");
}

fn run_unified_shortcuts_flow(target_os: Os) {
    let (mut app, _guard) = start_app_with_os(target_os);

    app.wait_for("Native Shell prototype review & Friday demo")
        .expect("inbox loads");

    // 1. Keyboard Shortcuts Help overlay (`?` = shift+/), showing platform-adapted keycaps.
    app.press_key("shift+/").expect("open shortcuts help via ?");
    app.wait_for("id:shortcuts-help-modal")
        .expect("shortcuts help modal opens");
    app.wait_for("Keyboard Shortcuts")
        .expect("shortcuts help title renders");
    if target_os == Os::MacOs {
        app.wait_for("⌘↩").expect("macOS keycap renders");
    } else {
        app.wait_for("Ctrl+Enter").expect("Linux keycap renders");
    }
    // While help is open, single-key Mail shortcuts must not mutate conversations.
    app.press_key("e").expect("e while help open is ignored");
    app.press_key("escape").expect("Escape closes shortcuts help");
    app.wait_for_gone("id:shortcuts-help-modal", Duration::from_secs(2))
        .expect("shortcuts help closes on Escape");
    app.wait_for("id:mail-list >> Native Shell prototype review & Friday demo")
        .expect("conversation untouched while help was open");

    // `mod+/` also toggles the help overlay.
    app.press_key("mod+/").expect("open shortcuts help via mod+/");
    app.wait_for("id:shortcuts-help-modal")
        .expect("shortcuts help opens via mod+/");
    app.press_key("mod+w").expect("mod+w closes shortcuts help");
    app.wait_for_gone("id:shortcuts-help-modal", Duration::from_secs(2))
        .expect("shortcuts help closes on mod+w");

    // 2. Mail navigation: `j` focuses first row, `space` opens reader, `mod+w` closes reader.
    app.press_key("j").expect("focus first conversation");
    app.press_key("space")
        .expect("open focused conversation with Space");
    app.wait_for("id:reader-pane").expect("reader opens on Space");
    app.press_key("mod+w").expect("close reader via mod+w");
    app.wait_for_gone("id:reader-pane", Duration::from_secs(2))
        .expect("mod+w closes reader without closing window");

    // Reopen via Enter, go back via `mod+[`.
    app.press_key("enter").expect("reopen focused conversation");
    app.wait_for("id:reader-pane").expect("reader reopens");
    app.press_key("mod+[").expect("close reader via mod+[");
    app.wait_for_gone("id:reader-pane", Duration::from_secs(2))
        .expect("mod+[ closes reader");

    // 3. Unified Mail reply/forward modifier shortcuts (`mod+r` Reply, `mod+shift+r` Reply All,
    // `mod+shift+f` Forward) — aligned with AppKit & GPUI.
    app.press_key("mod+r").expect("Reply via mod+r");
    app.wait_for("id:compose-body").expect("compose opens for Reply");
    app.wait_for("Reply").expect("Reply title renders");
    app.press_key("mod+w").expect("close Reply draft via mod+w");
    app.wait_for_gone("id:compose-body", Duration::from_secs(2))
        .expect("Reply draft closes on mod+w");

    app.press_key("mod+shift+r").expect("Reply All via mod+shift+r");
    app.wait_for("id:compose-body")
        .expect("compose opens for Reply All");
    app.wait_for("Reply All").expect("Reply All title renders");
    app.press_key("mod+w").expect("close Reply All draft");
    app.wait_for_gone("id:compose-body", Duration::from_secs(2))
        .expect("Reply All draft closes");

    app.press_key("mod+shift+f").expect("Forward via mod+shift+f");
    app.wait_for("id:compose-body")
        .expect("compose opens for Forward");
    app.wait_for("Forward").expect("Forward title renders");
    app.press_key("mod+w").expect("close Forward draft");
    app.wait_for_gone("id:compose-body", Duration::from_secs(2))
        .expect("Forward draft closes");

    // 4. Unified Archive modifier (`ctrl+cmd+a` on macOS, `mod+shift+e` on Linux) + `mod+z` Undo.
    let archive_key = if target_os == Os::MacOs {
        "ctrl+cmd+a"
    } else {
        "mod+shift+e"
    };
    app.press_key(archive_key).expect("archive via modifier shortcut");
    app.wait_for_gone(
        "id:mail-list >> Native Shell prototype review & Friday demo",
        Duration::from_secs(2),
    )
    .expect("conversation archived via unified modifier shortcut");
    app.wait_for("Archived conversation")
        .expect("archive toast appears");
    app.press_key("mod+z").expect("undo archive via mod+z");
    app.wait_for("id:mail-list >> Native Shell prototype review & Friday demo")
        .expect("conversation restored via mod+z");

    // 5. Compose `mod+n` + Markdown formatting (`mod+b`, `mod+i`) on both macOS and Linux.
    app.press_key("mod+n").expect("open new compose via mod+n");
    app.wait_for("id:compose-body").expect("new compose opens");
    app.type_text("id:compose-body", "hello")
        .expect("type compose body");
    app.press_key("mod+b").expect("insert bold markers via mod+b");
    app.press_key("mod+i").expect("insert italic markers via mod+i");
    let body_text = app
        .screen()
        .input_text("id:compose-body")
        .expect("read compose body value")
        .unwrap_or_default()
        .to_owned();
    assert!(
        body_text.contains("**") && body_text.contains("*"),
        "mod+b / mod+i should format compose body on {target_os:?}, got {body_text:?}"
    );
    // Dirty draft: `mod+w` opens discard confirmation; Escape dismisses confirm bar.
    app.press_key("mod+w").expect("mod+w asks discard confirmation");
    app.wait_for("Discard").expect("discard confirmation renders");
    app.press("Discard").expect("discard test draft");
    app.wait_for_gone("id:compose-body", Duration::from_secs(2))
        .expect("draft discarded");

    // 6. Section switching + Chat shortcuts (`mod+2`, `j`, `enter`, `mod+n`, `mod+w`).
    app.press_key("mod+2").expect("switch to Chat via mod+2");
    app.wait_for("Google Chat").expect("Chat section renders");
    app.wait_for("Design & UI Architecture")
        .expect("Chat spaces load");
    app.press_key("j").expect("focus first Chat space via j");
    app.press_key("enter").expect("open focused Chat space via Enter");
    app.wait_for("id:chat-input").expect("Chat space opens");
    app.press_key("mod+w").expect("close Chat space via mod+w");
    app.wait_for_gone("id:chat-input", Duration::from_secs(2))
        .expect("Chat space closes on mod+w");
    app.press_key("mod+n").expect("open New Chat via mod+n");
    app.wait_for("Start a conversation")
        .expect("New Chat form opens");
    app.press_key("mod+[").expect("close New Chat via mod+[");
    app.wait_for_gone("Start a conversation", Duration::from_secs(2))
        .expect("New Chat closes on mod+[");

    // 7. Calendar shortcuts (`mod+3`, `d`, `a`, `mod+n` event editor, `mod+w` close).
    app.press_key("mod+3").expect("switch to Calendar via mod+3");
    app.wait_for("Agenda").expect("Calendar renders");
    app.press_key("mod+n").expect("open New Event via mod+n");
    app.wait_for("id:calendar-editor-modal")
        .expect("Calendar event editor opens");
    app.press_key("mod+w").expect("close Calendar editor via mod+w");
    app.wait_for_gone("id:calendar-editor-modal", Duration::from_secs(2))
        .expect("Calendar event editor closes on mod+w");

    // 8. Settings (`mod+,` opens, `mod+w` closes back to previous section).
    app.press_key("mod+,").expect("open Settings via mod+,");
    app.wait_for("Appearance & Runtime")
        .expect("Settings renders");
    app.press_key("mod+w").expect("close Settings via mod+w");
    app.wait_for("Agenda")
        .expect("Settings returns to previous Calendar section on mod+w");

    // Back to Mail via `mod+1`.
    app.press_key("mod+1").expect("return to Mail via mod+1");
    app.wait_for("Waiting on you").expect("Mail inbox renders");
}

#[test]
fn unified_shortcuts_work_on_macos_and_linux() {
    run_unified_shortcuts_flow(Os::MacOs);
    run_unified_shortcuts_flow(Os::Linux);
}

#[test]
fn shortcuts_input_focus_guards_do_not_hijack_typing() {
    let (mut app, _guard) = start_app_with_os(Os::MacOs);

    app.wait_for("Native Shell prototype review & Friday demo")
        .expect("inbox loads");

    // Open a conversation so a target message exists in both list and reader.
    app.press("id:mail-list >> Native Shell prototype review & Friday demo")
        .expect("open conversation");
    app.wait_for("id:reader-pane").expect("reader opens");

    // 1. Focus Search via `mod+f` and press single-key + modifier Mail shortcuts while editing.
    app.press_key("mod+f").expect("focus search via mod+f");
    app.type_text("id:search-input", "proto")
        .expect("type query in search input");
    for key in ["e", "r", "s", "u", "d", "l", "c", "shift+/", "mod+r", "mod+backspace"] {
        app.press_key(key)
            .expect("key while search input focused");
    }
    assert!(
        app.screen().layout("id:compose-body").unwrap().is_none(),
        "typing r/c/mod+r in search must not open Compose"
    );
    assert!(
        app.screen().layout("id:shortcuts-help-modal").unwrap().is_none(),
        "typing ? in search must not open Shortcuts Help"
    );
    assert!(
        app.screen().layout("id:reader-pane").unwrap().is_some(),
        "pressing e/mod+backspace in search must not archive or trash the open conversation"
    );

    // Clear search with Escape, leaving reader open.
    app.press_key("escape").expect("Escape clears search");
    app.wait_for("id:mail-list >> Native Shell prototype review & Friday demo")
        .expect("conversation still intact in inbox after typing in search");

    // 2. Focus Quick Reply: single keys must type normally, `mod+b` formats Markdown,
    // `mod+shift+o` moves reply to Compose Column, and Escape unfocuses before closing reader.
    app.wait_for("id:quick-reply-input")
        .expect("quick reply bar mounts");
    app.type_text("id:quick-reply-input", "sounds good")
        .expect("type quick reply");
    app.press_key("e").expect("e in quick reply types instead of archiving");
    app.press_key("mod+b").expect("mod+b formats quick reply");
    let qr_text = app
        .screen()
        .input_text("id:quick-reply-input")
        .expect("read quick reply text")
        .unwrap_or_default()
        .to_owned();
    assert!(
        qr_text.contains("**"),
        "mod+b should insert bold Markdown in quick reply, got {qr_text:?}"
    );
    assert!(
        app.screen().layout("id:mail-list >> Native Shell prototype review & Friday demo").unwrap().is_some(),
        "typing in quick reply must not archive conversation"
    );
    // First Escape blurs Quick Reply without closing the reader; second Escape closes reader.
    app.press_key("escape").expect("first Escape blurs quick reply");
    assert!(
        app.screen().layout("id:reader-pane").unwrap().is_some(),
        "first Escape should blur Quick Reply and keep reader open"
    );
    app.press_key("escape").expect("second Escape closes reader");
    app.wait_for_gone("id:reader-pane", Duration::from_secs(2))
        .expect("second Escape closes reader");
}
