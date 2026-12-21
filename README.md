<p align="center">
  <img src="Resources/AppIcon.png" width="128" height="128" alt="Mailstream Icon">
</p>

<h1 align="center">Mailstream</h1>

<p align="center">
  <strong>A fast, direct-to-provider email client for Gmail and Outlook—built for humans and AI agents.</strong>
</p>

<p align="center">
  <a href="#download-nightly">Download</a> •
  <a href="#quick-start">Quick Start</a> •
  <a href="#features">Features</a> •
  <a href="#cli--automation">CLI & Agents</a> •
  <a href="#architecture">Architecture</a> •
  <a href="#building-from-source">Build</a> •
  <a href="docs/self-hosting.md">OAuth & Push</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/mailstream-gpui-dark.png">
    <img src="docs/assets/mailstream-gpui-light.png" alt="Mailstream desktop window on macOS (synthetic demo mail; GPUI screenshot)" width="100%">
  </picture>
</p>

---

## Why Mailstream?

- **Direct privacy, zero middleman:** Talks directly from your device to Gmail API (with optional IMAP IDLE wakeup and pooled IMAP search), Microsoft Graph, and Google Chat over HTTPS. Credentials stay in your OS keychain (macOS Keychain, Windows DPAPI, Android app-private storage, or a `0600` file on Linux). Remote images are blocked for untrusted senders and HTML bodies render in sandboxed views with scripts disabled.
- **Fast local-first engine:** Shared multithreaded Rust engine backed by an embedded [Turso](https://github.com/tursodatabase/turso) SQLite WAL database (`mail.db`). Launches straight from disk cache with pre-warmed readers and virtualized lists.
- **On-device triage & instant OTP alerts:** Categorizes mail into **Notifications**, **Newsletters**, and **Invitations**, flags messages **Waiting on you** with one-tap resolve, extracts verification codes locally for TimeSensitive notifications with **Copy**, and supports Apple Intelligence or local `omp` tagging with per-device compute control.
- **Encrypted cross-device sync:** Syncs settings, trusted senders, and tags peer-to-peer over [iroh](https://iroh.computer) (and shares downloaded mail bodies directly between paired devices to save REST API quota). An optional Cloudflare Worker fallback ([`SyncDrop/`](SyncDrop/)) keeps encrypted settings in sync when devices are never online together.
- **Unified Mail, Chat & Calendar:** Google Chat spaces and DMs alongside multi-account Google/Outlook Calendar (agenda, day, and week timelines, event creation/editing, one-click Meet/Teams join, and inline RSVP).
- **Agent-first CLI:** Drive every action—mail, search, `watch`, chat, calendar, and sync—from the bundled `mailstream` binary or the local JSON control socket.

---

## Download Nightly

**NSH** (`NSH/`, Native Shell) is the primary front end across macOS, Linux, Windows, and Android. **GPUI** (`GPUI/`) and **AppKit** (`Sources/MailstreamKit/`) remain maintained; **Flutter** (`Flutter/`) is paused and no longer updated.

Rolling nightly builds are published from `main` to [GitHub Releases (`nightly`)](https://github.com/taooceros/mailstream/releases/tag/nightly):

| Platform | Artifact | Requirements & Notes |
| :--- | :--- | :--- |
| **macOS** (Apple Silicon) | `Mailstream-NSH-macos-arm64.dmg` | macOS 26+. Signed (not notarized); clear quarantine once before first launch (below). |
| **Linux Desktop** | `Mailstream-NSH-linux-x86_64.tar.gz`<br>`Mailstream-NSH-linux-aarch64.tar.gz` | glibc 2.39+, GTK 4.14+ (built on Ubuntu 24.04). Includes `mailstream-nsh` and `mailstream`. |
| **Windows** (x64) | `Mailstream-NSH-windows-x86_64.zip` | Windows 10/11 x64. Unsigned `mailstream-nsh.exe` and `mailstream.exe`. |
| **Android** (arm64-v8a) | `mailstream-nsh-arm64-release.apk` | arm64-v8a. Signed with release keystore when configured, else a CI debug keystore. |
| **Linux Headless CLI** | `mailstream-linux-x86_64.tar.gz`<br>`mailstream-linux-aarch64.tar.gz` | Static musl `mailstream` binary for `mailstream daemon` and `mailstream sync daemon`. |

### macOS First Launch & Updates

Drag **Mailstream NSH.app** to `/Applications`, then clear the quarantine attribute once:

```sh
xattr -dr com.apple.quarantine "/Applications/Mailstream NSH.app"
```

The macOS nightly automatically checks for signed updates shortly after launch and every 6 hours, or manually via **Mailstream ▸ Check for Updates…**.

---

## Quick Start

Nightly builds ship **without** bundled OAuth client IDs or push relay settings, so you bring your own Google and/or Microsoft app credentials.

1. **Create OAuth credentials (one-time):** Follow [OAuth, Push Relay & Sync Fallback Setup](docs/self-hosting.md) to create a Google Desktop OAuth client and/or Microsoft Entra ID app registration.
2. **Launch Mailstream and sign in:** On first launch, **Settings** opens automatically. Choose Google or Microsoft, enter your Client ID and Client secret when prompted, and complete sign-in in your browser.
   - *Optional:* Place those keys (plus push relay or Android FCM settings) in `config.json` instead—see [Providing Credentials](docs/self-hosting.md#3-providing-credentials-to-mailstream). Without a push relay, Mailstream polls every 90 seconds by default (`sync.pollSeconds`) and can use Gmail IMAP IDLE.
3. **Optional — link the CLI:** On macOS, symlink the bundled binary into your `PATH` (Linux tarballs and Windows zips ship `mailstream` right beside `mailstream-nsh`):
   ```sh
   ln -s '/Applications/Mailstream NSH.app/Contents/MacOS/mailstream' ~/.local/bin/mailstream
   ```

Your local cache lives in `~/Library/Application Support/Mailstream/mail.db` (macOS), `${XDG_DATA_HOME:-~/.local/share}/Mailstream/mail.db` (Linux), or `%APPDATA%\Mailstream\mail.db` (Windows).

---

## Features

- **Reader choice:** Toggle between the native platform WebView (`WKWebView` on macOS, WebKitGTK on Linux, WebView2 on Windows, native `MailWebView` on Android) and the built-in Blitz HTML renderer right in the conversation header.
- **Triage & Compose:** Single-key shortcuts, multi-draft compose column with contact autocomplete, attachments, Markdown formatting (including HTML-to-Markdown paste), and trackpad/row swipe actions.
- **Multi-account Search:** Fast search (`/` or `⌘F`/`Ctrl+F`) across the local cache, server bodies, and pooled Gmail IMAP search.
- **Calendar & Chat:** Integrated Google Chat spaces/threads and Google/Outlook Calendar agenda, day, and week views with event editing and inline invitation RSVPs.
- **Privacy & Sync:** Details on data flow and third-party requests are documented in [PRIVACY.md](PRIVACY.md).

---

## CLI & Automation

```sh
mailstream status                                            # App & sync health
mailstream mail list --mailbox inbox --unread --limit 10     # Recent unread mail
mailstream mail watch --account you@gmail.com                # Stream new unread mail (NDJSON)
mailstream mail search "invoice" --account you@gmail.com     # Cross-account search
mailstream mail archive '<id>'                               # Triage actions
mailstream mail reply '<id>' --body "Received!" --yes        # Sending requires --yes
mailstream calendar events --days 7                          # Unified calendar agenda
mailstream sync status                                       # Device sync state
```

Every command outputs JSON. For full `chat`, `calendar`, `sync`, and `config` commands, running headless Linux servers (`mailstream daemon` and `mailstream sync daemon` with `systemd`), peer mail-body sharing, and the `control.sock` protocol, see **[docs/cli-and-daemons.md](docs/cli-and-daemons.md)**.

---

## Architecture

```
NSH (Primary)  |  GPUI  |  AppKit  |  Flutter (paused)
                         │ UniFFI / FFI (FFI/)
                    Rust Engine (Engine/)
  Tokio · Sync · IMAP · Turso SQLite · OAuth · iroh/Loro Sync
   Local AI tagging · OTP extraction · Control socket (IPC)
                         │ HTTPS / WebSockets
       Gmail API  ·  Microsoft Graph  ·  Google Chat
```

| Path | Role |
| :--- | :--- |
| `NSH/`, `NSH/crates/*`, `NSH/android/` | Primary cross-platform Native Shell UI (`core`, `mail`, `reader`, `compose`, `chat`, `calendar`, `settings`). |
| `GPUI/` | Maintained GPUI desktop front end (macOS, Linux, Windows). See [`GPUI/README.md`](GPUI/README.md). |
| `Sources/MailstreamKit/`, `Sources/CTurso/` | Maintained native Swift/AppKit macOS front end and C Turso bridge. |
| `Flutter/` | Paused desktop front end (kept in-repo; no longer built or updated). |
| `FFI/` | UniFFI bridge exposing typed async APIs, HTML helpers, and live change notifications. |
| `Engine/` | Core Rust engine, Turso database (`turso = 0.8.3`), CLI binary (`mailstream`), and headless daemons. |
| `Push/` | Optional stateless Cloudflare Worker relay for Gmail Pub/Sub, Graph webhooks, and Android FCM wakes. |
| `SyncDrop/` | Optional Cloudflare Worker for AES-256-GCM encrypted device-sync fallback copies. |

---

## Building from Source

Prerequisites: **Rust** (stable, Cargo) and **Python 3**, plus:
- **macOS:** macOS 26+ and Xcode Command Line Tools.
- **Linux:** `libgtk-4-dev libfontconfig1-dev pkg-config libclang-dev` (Ubuntu/Debian), or `devenv shell` (NixOS).
- **Windows:** Visual Studio 2022 (C++ desktop workload).
- **Android:** Rust `aarch64-linux-android` target, Android NDK, and SDK build-tools.

```sh
# Desktop (macOS, Linux, or Windows): builds NSH and the CLI binary
cargo build --release -p mailstream-nsh -p mailstream-engine --bin mailstream-nsh --bin mailstream

# Android: arm64-v8a APK (uses a debug keystore when ANDROID_USE_DEBUG_KEYSTORE=1)
ANDROID_USE_DEBUG_KEYSTORE=1 ./NSH/build-apk.sh release
```

> **Maintainers:** Installing locally into `/Applications` or `~/.local/opt` from a clean `jj` checkout at `main` uses `./scripts/install.sh --fresh nsh` (or `gpui`).

---

## Keyboard Shortcuts

Press **`?`** (or **`⌘/`** / **`Ctrl+/`**) anywhere in Mailstream NSH for the full interactive overlay. Highlights:

| Action | Shortcut (macOS / Linux & Windows) |
| :--- | :--- |
| Mail / Chat / Calendar / Settings | `⌘1`–`⌘4` / `Ctrl+1`–`4` |
| Next / Previous conversation | `j` / `k` |
| Open / Back | `Return` or `Space` / `Esc` or `⌘[` (`Ctrl+[`) |
| Search | `/` or `⌘F` (`Ctrl+F`) |
| New message / Send | `c` or `⌘N` / `⌘↩` (`Ctrl+Enter`) |
| Reply / Reply all / Forward | `r` / `a` / `f` |
| Archive / Trash | `e` / `⌘⌫` or `#` (`Ctrl+Backspace` or `#`) |
| Read-unread / Star / Waiting on you / Tag | `u` / `s` / `d` / `l` |
| Calendar: Agenda / Day / Week / Today | `a` / `d` / `w` / `t` (`p`/`n` for prev/next) |
| Settings | `⌘,` / `Ctrl+,` |

---

## Documentation

- [OAuth, Push Relay & Sync Fallback Setup](docs/self-hosting.md) — Google Cloud, Microsoft Entra ID, `config.json`, `Push/`, and `SyncDrop/`.
- [CLI, Headless Daemons & Local Protocol](docs/cli-and-daemons.md) — Full CLI guide, `mailstream daemon`, `mailstream sync daemon`, `systemd`, and `control.sock`.
- [Privacy Policy](PRIVACY.md) — What data leaves your device and where it goes.

---

## License

Mailstream is open-source software licensed under the MIT License.
