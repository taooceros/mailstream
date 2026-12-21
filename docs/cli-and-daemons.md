# CLI, Headless Daemons & Local Protocol

Every action Mailstream can perform—listing, searching, reading, tagging, archiving, drafting, sending, Google Chat, Calendar, and device sync—is exposed through the bundled `mailstream` CLI.

## Installing the CLI Binary

Nightly downloads already include `mailstream`:

- **macOS:** Symlink the binary inside the app bundle:
  ```sh
  ln -s '/Applications/Mailstream NSH.app/Contents/MacOS/mailstream' ~/.local/bin/mailstream
  ```
- **Linux desktop tarball:** Extract `mailstream` beside `mailstream-nsh` (or symlink it into `~/.local/bin`).
- **Windows zip:** `mailstream.exe` is beside `mailstream-nsh.exe`; add that folder to your `PATH`.
- **Headless Linux servers:** Download the static musl tarball (`mailstream-linux-x86_64.tar.gz` or `mailstream-linux-aarch64.tar.gz`) from GitHub Releases and place `mailstream` in `/usr/local/bin/`.

Run `mailstream commands` to dump the full JSON schema of every command and argument, or `mailstream help <command>` for one command's usage.

> **Note:** On macOS and Linux desktops, `config …` edits `settings.json` directly. Other commands talk to the running app (or `mailstream daemon`) over `control.sock`. If nothing is listening on the socket and a desktop session is available, the CLI currently launches Mailstream GPUI in the background; keep Mailstream NSH open to target it directly.

---

## Common Commands

```sh
# Status, sync health, and accounts
mailstream status
mailstream accounts list

# List unread inbox conversations
mailstream mail list --mailbox inbox --unread --limit 10

# Stream newly arrived unread inbox mail as NDJSON
mailstream mail watch
mailstream mail watch --account you@gmail.com --exec 'notify-send "$MAILSTREAM_FROM" "$MAILSTREAM_SUBJECT"'

# Search across accounts and inspect a conversation (including HTML)
mailstream mail search "invoice" --account you@gmail.com
mailstream mail show '<conversation-id>' --html

# Triage and tagging
mailstream mail archive '<id>'
mailstream mail star '<id>'
mailstream mail tag '<id>' --category newsletter
mailstream mail tag '<id>' '<id2>' --add-labels Finance --remove-labels Travel

# Send a reply (--yes is required for sending mail/chat and signing out)
mailstream mail reply '<id>' --body "Thanks, received!" --yes

# Google Chat
mailstream chat spaces
mailstream chat messages you@gmail.com spaces/AAAA
mailstream chat send you@gmail.com spaces/AAAA --text "On my way" --yes

# Calendar (list, show/hide, subscribe/unsubscribe, create, update, delete)
mailstream calendar events --days 7
mailstream calendar show you@gmail.com --calendar colleague@example.com
mailstream calendar show you@gmail.com --calendar colleague@example.com --off
mailstream calendar add you@gmail.com --calendar colleague@example.com
mailstream calendar remove you@gmail.com --calendar colleague@example.com --yes
mailstream calendar create you@gmail.com --title "Lunch" --start 2026-11-10T12:00 --location "Cafe"
mailstream calendar update you@gmail.com --calendar you@gmail.com --id <event-id> --title "Team lunch"
mailstream calendar delete you@gmail.com --calendar you@gmail.com --id <event-id> --yes

# Device sync
mailstream sync status
mailstream sync pair-ticket
mailstream sync join '<pairing-code>'
```

Every command prints JSON on stdout. Errors print `{"error": {"code", "message"}}` on stderr with exit code `1` (general), `2` (usage), or `3` (`unavailable` / `not_running`).

---

## Headless Engine Daemon (Linux Servers)

The standalone static musl `mailstream` binary runs Mailstream's full engine without a GUI, keeping signed-in accounts, calendars, and Google Chat in sync for scripts and AI agents:

```sh
mailstream daemon --data-dir /var/lib/mailstream

# In another shell, point commands at the same data directory
export MAILSTREAM_DATA_DIR=/var/lib/mailstream
mailstream accounts add google --client-id <id> --client-secret <secret>
mailstream mail list --unread --limit 10
mailstream calendar events --days 7
```

The data directory stores everything: `settings.json`, `accounts.json`, `mail.db`, `peer-sync/`, the credentials file (mode `0600`), `cache/`, and `control.sock`. Only one Mailstream process (daemon or GUI app) can serve a data directory at a time; a second exits with `busy`. On a server without a desktop session, running a command when no daemon is running fails immediately with `not_running`.

### Signing in on a headless server

`accounts add` and `accounts connect` print a `{"event":"signIn","url":...}` JSON line to the daemon's stdout. Because the OAuth redirect returns to `http://localhost:49152` on the server, forward that port when opening the URL from your laptop:

```sh
ssh -L 49152:localhost:49152 <server>
```

`--join <ticket>` and `--cloud <url>` are also supported on `mailstream daemon`.

---

## Headless Sync Daemon (Always-On iroh Node)

If you only want an always-on device-sync relay without mail accounts, OAuth tokens, or Keychain/Secret Service on the server, run `mailstream sync daemon`:

```sh
# First run: join an existing sync group using a one-time pairing code from a paired device
mailstream sync daemon --data-dir /var/lib/mailstream-sync --join '<pairing-code>'

# Subsequent runs: reuse persisted keys and state in --data-dir (or $MAILSTREAM_DATA_DIR)
mailstream sync daemon --data-dir /var/lib/mailstream-sync

# Inspect status or mint a pairing code for a new device (valid for 10 minutes)
mailstream sync status --data-dir /var/lib/mailstream-sync
mailstream sync pair-ticket --data-dir /var/lib/mailstream-sync
```

Pass `--cloud https://mailstream-sync-drop.<you>.workers.dev` to also enable the optional [Cloudflare sync fallback](self-hosting.md#5-cloudflare-fallback-for-device-sync-optional).

### How device sync & peer mail bodies work

- Devices sync only with devices admitted into the group; knowing a group ID grants no access. Keep the device that minted the pairing code online during the first join so it can admit the new device.
- Before spending Gmail or Outlook REST API quota on a message body or attachment, a device checks already-connected admitted peers over encrypted peer-to-peer links (`mailstream/mail/1`), then Gmail IMAP (`BODY.PEEK[]` when configured), then other peers, and finally falls back to the provider REST API.
- Labels, read state, and deletions always come directly from the mail provider. Mail bodies are never stored in the sync group document or the Cloudflare fallback.
- A full `mailstream daemon` can also serve cached mail bodies to peers; the lightweight `mailstream sync daemon` stores no mail. Run `mailstream sync status` to see bodies served and estimated Gmail quota saved.

### Example `systemd` unit

Save as `/etc/systemd/system/mailstream-sync.service` (or swap `ExecStart` to `/usr/local/bin/mailstream daemon --data-dir /var/lib/mailstream` and `StateDirectory=mailstream` for the full engine daemon):

```ini
[Unit]
Description=Mailstream Headless Sync Daemon
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
DynamicUser=yes
StateDirectory=mailstream-sync
StateDirectoryMode=0700
ExecStart=/usr/local/bin/mailstream sync daemon --data-dir /var/lib/mailstream-sync
Restart=on-failure
RestartSec=5

[Install]
WantedBy=multi-user.target
```

---

## Control Socket Protocol

Local IPC uses newline-delimited JSON over a private Unix domain socket (mode `0600`)—or a Windows named pipe—inside the Mailstream data directory:

- **macOS:** `~/Library/Application Support/Mailstream/control.sock`
- **Linux:** `${XDG_DATA_HOME:-~/.local/share}/Mailstream/control.sock`
- **Custom:** `$MAILSTREAM_DATA_DIR/control.sock`

Request:
```json
{"command": "mail.list", "args": {"unread": true}}
```

Response:
```json
{"ok": true, "result": { ... }}
```
