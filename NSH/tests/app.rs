//! End-to-end headless NSH tests running the real `mailstream-nsh` App component against the
//! real Mailstream Rust engine seeded with isolated synthetic data.

use std::sync::Once;

use nsh_core::prelude::Size;
use nsh_core::element::px;
use nsh_engine::{EngineConfig, Root};
use nsh_testing::Headless;

static INIT: Once = Once::new();

fn ensure_seed() {
    INIT.call_once(|| {
        let _ = mailstream_nsh::seed::init_isolated_seed("test");
    });
}

fn start_app() -> Headless {
    ensure_seed();
    let mut cfg = EngineConfig::new(Root::of::<mailstream_nsh::App>());
    cfg.viewport = Size {
        width: px(1240.0),
        height: px(800.0),
    };
    #[cfg(target_os = "macos")]
    {
        Headless::start_with_text_engine(cfg, nsh_platform_macos::CoreTextEngine::default)
            .expect("headless app starts with CoreText")
    }
    #[cfg(not(target_os = "macos"))]
    {
        Headless::start(cfg).expect("headless app starts")
    }
}

#[test]
fn inbox_bundle_reader_chat_calendar_settings_flow() {
    let mut app = start_app();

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
