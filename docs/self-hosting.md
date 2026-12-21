# OAuth, Push Relay & Sync Fallback Setup

Mailstream connects directly from your device to Google and Microsoft APIs. Nightly builds ship **without** bundled OAuth client IDs or push relay settings, so you provide your own credentials when connecting accounts.

## Quick Option: macOS Setup Helper

If you are building or configuring on macOS, the interactive helper creates the Google Cloud project/topic, prompts for your OAuth credentials, stores secrets in the login keychain (`dev.mailstream.build`), and deploys the optional push relay:

```sh
./scripts/setup.sh
```

For Linux, Windows, Android, or manual configuration of nightly builds, follow the sections below.

---

## 1. Google Cloud (Gmail, Chat, Contacts & Calendar)

1. Open [Google Cloud Console](https://console.cloud.google.com/) and create or pick a project.
2. Enable the APIs you plan to use:
   - **Gmail API** (required for Gmail)
   - **Google Chat API** (optional — configure an app name, avatar URL, and description under *Google Chat API ▸ Configuration*)
   - **People API** (optional — sender contact avatars)
   - **Google Calendar API** (optional — Calendar integration)
   - **Google Pub/Sub API** (optional — only needed for real-time push notifications)
3. Configure the **OAuth consent screen** (*External* is fine for personal use) and create an OAuth Client ID of type **Desktop app**.
4. Publish the consent screen (*Audience ▸ Publish app*) so refresh tokens do not expire after 7 days.
5. Save the **Client ID** and **Client secret**.

If you want Gmail push notifications, also create a Pub/Sub topic named `gmail-push` and grant `roles/pubsub.publisher` to `gmail-api-push@system.gserviceaccount.com`.

## 2. Microsoft Entra ID (Outlook & Microsoft 365)

1. Register an application in [Microsoft Entra ID](https://entra.microsoft.com/) supporting **personal and organizational accounts**.
2. Add a **Web** redirect URI: `http://localhost:49152`.
3. Under **API permissions ▸ Microsoft Graph ▸ Delegated**, add:
   - `User.Read`
   - `Mail.ReadWrite`
   - `Mail.Send`
   - `Contacts.Read` (optional — avatars)
   - `Calendars.ReadWrite` (optional — Calendar integration)
4. Under **Certificates & secrets**, create a new client secret and save its value.

Signing in requests mail scopes first; contacts, Google Chat, and calendar scopes are requested when you connect them per account in **Settings ▸ Accounts**.

## 3. Providing Credentials to Mailstream

Nightly builds accept OAuth credentials in two ways:

- **In the app UI (easiest for desktop):** Open **Settings ▸ Accounts**, choose Google or Microsoft, and enter your Client ID and Client secret when prompted.
- **In `config.json` (required for push relay and Android FCM, or for pre-seeding installs):** Place a JSON file containing any of the keys below in your platform's Mailstream data directory (or beside the executable on Linux and Windows):

| Platform | Default `config.json` location |
| :--- | :--- |
| **macOS** | `~/Library/Application Support/Mailstream/config.json` |
| **Linux** | `${XDG_DATA_HOME:-~/.local/share}/Mailstream/config.json` |
| **Windows** | `%APPDATA%\Mailstream\config.json` |
| **Custom** | `$MAILSTREAM_DATA_DIR/config.json` |

```json
{
  "MSGoogleClientID": "<your-google-client-id>",
  "MSGoogleClientSecret": "<your-google-client-secret>",
  "MSMicrosoftClientID": "<your-microsoft-client-id>",
  "MSMicrosoftClientSecret": "<your-microsoft-client-secret>",
  "MSPushURL": "https://mailstream-push.<you>.workers.dev",
  "MSPushToken": "<random-hex-token>",
  "MSGraphClientState": "<random-hex-token>",
  "MSGmailTopic": "projects/<your-project>/topics/gmail-push"
}
```

Optional Android FCM wake fields (only needed if you build Android with background silent push): `MSFcmAppId`, `MSFcmApiKey`, `MSFcmProjectId`, and `MSFcmSenderId`.

> On macOS, if you already ran `./scripts/setup.sh`, you can export those keychain items into `config.json` with:
> ```sh
> ./scripts/app-config.sh "$HOME/Library/Application Support/Mailstream/config.json"
> ```

On Linux, macOS, and Windows, omitting the push keys is fine—Mailstream falls back to background polling (`sync.pollSeconds`, default 90 seconds) and optional Gmail IMAP IDLE wakeup.

---

## 4. Push Relay (Optional Cloudflare Worker)

For instant push notifications from Gmail Pub/Sub and Microsoft Graph webhooks (plus optional Android FCM wakes), deploy the stateless relay in [`Push/`](../Push/):

- On **macOS**, after running `./scripts/setup.sh` (which stores secrets in the login keychain under `dev.mailstream.build`), deploy with:
  ```sh
  cd Push && ./deploy.sh
  ```
- On **other platforms**, deploy with `npx --yes wrangler@4 deploy` inside `Push/`, set the secrets `APP_TOKEN`, `GRAPH_CLIENT_STATE`, and `PUBSUB_TOKEN` (plus optional `FCM_SERVICE_ACCOUNT`) via `wrangler secret put`, point your Gmail Pub/Sub push subscription at `https://<worker>/gmail?token=<PUBSUB_TOKEN>`, and add the matching values to `config.json`.

The relay forwards change IDs only (account address / history ID / Graph subscription ID) over WebSocket. It stores no message content or OAuth tokens.

---

## 5. Cloudflare Fallback for Device Sync (Optional)

Device sync uses encrypted peer-to-peer connections ([iroh](https://iroh.computer)). Without an always-on node, a change reaches another device only when both are online at the same time.

The optional Worker in [`SyncDrop/`](../SyncDrop/) closes that gap on the Cloudflare Workers Free plan by keeping an AES-256-GCM encrypted copy of synced settings (trusted senders, preferences, and device list) per sync group. Only devices admitted to the sync group can read or replace copies; mail bodies are never uploaded to the Worker. It is **off** for new sync groups until enabled.

Deploy once with your Cloudflare account:

```sh
cd SyncDrop
npx --yes wrangler@4 login
npx --yes wrangler@4 deploy    # prints https://mailstream-sync-drop.<you>.workers.dev
```

Enable it once for your sync group (paired and newly joined devices inherit the setting automatically) in **Settings ▸ Device sync ▸ Cloudflare fallback**, or via the CLI:

```sh
mailstream sync cloud-enable https://mailstream-sync-drop.<you>.workers.dev
mailstream sync cloud-disable   # turns it off for the group and deletes stored copies
```

For local testing without a Cloudflare account, run `npx --yes wrangler@4 dev` inside `SyncDrop/` and pass `http://127.0.0.1:8787` to `mailstream sync cloud-enable`.
