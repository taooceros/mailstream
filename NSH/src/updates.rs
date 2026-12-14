//! Self-updates of the macOS app through NSH's own updater (`nsh/updater`, MS-523).
//!
//! The bundles CI publishes (`scripts/nsh-bundle.sh` with `NSH_UPDATES=1`, `.github/workflows/
//! publish-nsh-update.yml`) carry `Contents/Resources/nsh/assets/nsh-updater.json`: the app's id
//! and version, the signed feed in the `updates` release and its Ed25519 public key. NSH checks
//! the feed's signature against that key and the archive's size and SHA-256, asks in its built-in
//! Sparkle-style window (or installs on quit, once the user chose automatic updates there) and
//! swaps the `.app` in place. Local installs (`scripts/install.sh`), `cargo run` and `--seed`
//! runs of plain builds carry no configuration: they never check and show no menu item.

use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::sync::LazyLock;
use std::time::Duration;

use nsh_core::prelude::*;
use nsh_core::runtime::{UpdatePromptOptions, prompt_for_update};

use crate::store;

/// The first quiet check waits for launch to settle (the inbox loading, the engine syncing).
const FIRST_CHECK: Duration = Duration::from_secs(30);
/// Quiet checks after that, for an app left running for days.
const INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// The bundle's NSH assets folder when it holds an update configuration, else `None`. The
/// runner reads `asset:/nsh-updater.json` from here (`AppOptions::asset_base`), and the updater
/// finds the installation beside it (`<App>.app/Contents/Resources/nsh`).
#[cfg(target_os = "macos")]
pub fn assets_dir() -> Option<PathBuf> {
    static DIR: LazyLock<Option<PathBuf>> = LazyLock::new(|| {
        let exe = std::env::current_exe().ok()?;
        // <App>.app/Contents/MacOS/<executable>
        let dir = exe.parent()?.parent()?.join("Resources/nsh/assets");
        dir.join("nsh-updater.json").is_file().then_some(dir)
    });
    DIR.clone()
}

/// Only the macOS app updates itself so far.
#[cfg(not(target_os = "macos"))]
pub fn assets_dir() -> Option<PathBuf> {
    None
}

/// Whether this run updates itself (the menu's Check for Updates…).
pub fn enabled() -> bool {
    assets_dir().is_some()
}

/// Starts the quiet checks: shown only when there is a version the user has not skipped, never
/// when up to date or offline.
pub fn start() {
    if !enabled() {
        return;
    }
    store::spawn_app(async {
        timer(FIRST_CHECK).await;
        loop {
            prompt_for_update(UpdatePromptOptions::default().quiet(true)).await;
            timer(INTERVAL).await;
        }
    });
}

/// Check for Updates…: tells the user every outcome, up to date and failures included.
pub fn check_now() {
    store::spawn_app(async {
        prompt_for_update(UpdatePromptOptions::default()).await;
    });
}
