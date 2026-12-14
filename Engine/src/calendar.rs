//! Calendars and the `calendar.*` commands: every account whose sign-in grants calendar access
//! (Google Calendar, Outlook through Graph) with every calendar in its list (its own, and others'
//! shared with it or subscribed to) and the events of those shown from a week back to two months
//! on, recurring events expanded. Which calendars show is the person's choice (`calendar.show`),
//! kept with the account; until they choose, as the provider shows them. Only shown calendars
//! are fetched. Each account's list and each calendar's events are kept in mail.db, so the
//! calendar paints at once; while that copy is younger than [`FRESH`] nothing is fetched. A
//! timer fetches accounts whose copy got older (a Google calendar asks only for what changed
//! since, by its sync token); `calendar.refresh` fetches now. Front ends re-read on `calendar`.
//! Meeting invitations in mail are matched to their events and answered in [`invitation`];
//! events the account organizes are added, changed and deleted in [`edit`]; calendars shared with
//! a Google account are added to its list and removed in [`list`].
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::accounts::{AccountRecord, Accounts};
use crate::answers::{self, CalendarAccount, CalendarAgenda, CalendarDays, CalendarItem};
use crate::api::{ApiError, Priority};
use crate::calendar_api::{CalendarEvent, CalendarInfo, CalendarPart, CalendarRemote, local_day, local_midnight, local_zone};
use crate::cache::MailCache;
use crate::commands::Arguments;
use crate::mail::Mail;
use crate::model::{Date, iso8601, now};
use crate::state_sync::{LocalState, RemoteStateUpdate, UserStateHost};
use crate::{EngineError, Events};
mod edit;
mod invitation;
mod list;

/// How long a fetched copy serves before the timer fetches it again.
const FRESH: f64 = 5.0 * 60.0;
/// How often the timer looks for copies that got old.
const CHECK: Duration = Duration::from_secs(60);
/// Hard upper bound for one account's calendar refresh so a stalled provider can never leave
/// `account.fetching` stuck true indefinitely (MS-521).
const CALENDAR_FETCH_TIMEOUT: Duration = Duration::from_secs(90);

/// RAII guard ensuring `account.fetching` is cleared even if `CalendarStore::fetch` panics or is
/// cancelled (MS-521).
struct FetchGuard {
    store: Arc<CalendarStore>,
    account: String,
    active: bool,
}

impl Drop for FetchGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut state = self.store.state();
        if let Some(account) = state.accounts.get_mut(&self.account) {
            account.fetching = false;
        }
        drop(state);
        self.store.events.emit_soon("calendar");
    }
}
/// The window fetched: from this many days back to this many on, counted from today.
const PAST_DAYS: i64 = 7;
const FUTURE_DAYS: i64 = 60;

/// What mail.db keeps per account: its calendars and the person's choices of which show, in
/// one row, and each calendar's events (`parts`, by calendar id) in a row of its own.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CalendarCopy {
    pub fetched: Date,
    pub calendars: Vec<CalendarInfo>,
    /// Calendars the person turned on (true) or off here, by id, over what the provider shows.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub choices: BTreeMap<String, bool>,
    /// [`COPY_FORMAT`] when it was fetched: a copy from an older one paints, then is fetched.
    #[serde(default)]
    pub format: u32,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub parts: HashMap<String, CalendarPart>,
}

impl CalendarCopy {
    /// The events of the calendars shown.
    pub fn events(&self) -> impl Iterator<Item = &CalendarEvent> {
        self.calendars.iter().filter(|calendar| calendar.shown).filter_map(|calendar| self.parts.get(&calendar.id)).flat_map(|part| &part.events)
    }

    /// The account's own calendar's events, while it is shown: where its invitations are.
    pub fn own_events(&self) -> &[CalendarEvent] {
        self.calendars
            .iter()
            .find(|calendar| calendar.primary && calendar.shown)
            .and_then(|calendar| self.parts.get(&calendar.id))
            .map_or(&[], |part| &part.events)
    }

    /// The account's own calendar's id.
    pub fn own_calendar(&self) -> Option<&str> {
        self.calendars.iter().find(|calendar| calendar.primary).map(|calendar| calendar.id.as_str())
    }

    /// The row mail.db keeps the list in: everything but the events.
    pub fn list_row(&self) -> impl Serialize + '_ {
        #[derive(Serialize)]
        struct Row<'a> {
            fetched: Date,
            calendars: &'a [CalendarInfo],
            #[serde(skip_serializing_if = "BTreeMap::is_empty")]
            choices: &'a BTreeMap<String, bool>,
            format: u32,
        }
        Row { fetched: self.fetched, calendars: &self.calendars, choices: &self.choices, format: self.format }
    }
}

/// Bumped when fetches start keeping something copies made before lack (1: which calendars
/// may be written and which events the account organizes; 2: every calendar in the list, each
/// with its own events and sync token).
const COPY_FORMAT: u32 = 2;

#[derive(Default)]
struct AccountState {
    copy: Option<CalendarCopy>,
    fetching: bool,
    /// The last fetch's failure, until one succeeds.
    problem: Option<String>,
    /// Changes made from here: a fetch that started before one may answer without it.
    writes: u64,
}

#[derive(Default)]
struct State {
    accounts: HashMap<String, AccountState>,
    /// Events asked of the provider for invitations the fetched window does not hold, by
    /// account and meeting, with when they were asked.
    lookups: HashMap<(String, String), (Date, Option<CalendarEvent>)>,
    /// Local edit timestamps (Unix ms) for calendar choices, used by device sync (MS-509).
    edited_at: HashMap<(String, String), u64>,
    /// Calendar choices explicitly removed locally (`calendar.remove`), awaiting tombstone sync.
    tombstones: HashMap<(String, String), u64>,
    /// Synced calendar visibility choices received before an account's `CalendarCopy` was loaded.
    pending_choices: HashMap<String, BTreeMap<String, bool>>,
}

pub struct CalendarStore {
    mail: Arc<Mail>,
    cache: Arc<MailCache>,
    accounts: Arc<Accounts>,
    events: Arc<Events>,
    google: String,
    graph: String,
    state: Mutex<State>,
    /// Wakes the timer: accounts changed.
    wake: tokio::sync::Notify,
    foreground: tokio::sync::watch::Receiver<bool>,
    /// Signaled once `sync_accounts` has loaded cached copies from `mail.db` at least once.
    accounts_loaded: tokio::sync::watch::Sender<bool>,
    /// Callback invoked when local `calendar.choices` changes, waking `DeviceSync` (MS-509).
    on_state_change: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl CalendarStore {
    pub fn new(
        mail: Arc<Mail>,
        google: String,
        graph: String,
        accounts: Arc<Accounts>,
        events: Arc<Events>,
        foreground: tokio::sync::watch::Receiver<bool>,
    ) -> Self {
        let (accounts_loaded, _) = tokio::sync::watch::channel(false);
        Self {
            cache: mail.cache(),
            mail,
            accounts,
            events,
            google,
            graph,
            state: Mutex::new(State::default()),
            wake: tokio::sync::Notify::new(),
            foreground,
            accounts_loaded,
            on_state_change: Mutex::new(None),
        }
    }

    /// Registers a listener invoked whenever local synced `calendar.choices` changes (MS-509).
    pub(crate) fn on_state_change(&self, listener: impl Fn() + Send + Sync + 'static) {
        *self.on_state_change.lock().expect("calendar state change lock") = Some(Arc::new(listener));
    }

    fn notify_state_change(&self) {
        let cb = self.on_state_change.lock().expect("calendar state change lock").clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    fn record_choice_edit(&self, state: &mut State, account: &str, calendar: &str) {
        let pair = (account.to_lowercase(), calendar.to_string());
        state.tombstones.remove(&pair);
        state.edited_at.insert(pair, now_ms());
    }

    fn record_choice_removal(&self, state: &mut State, account: &str, calendar: &str) {
        let pair = (account.to_lowercase(), calendar.to_string());
        state.edited_at.remove(&pair);
        state.tombstones.insert(pair, now_ms());
    }

    /// Unified device-sync state host for `calendar.choices` (`v1/state/calendar/*`, MS-509).
    pub(crate) fn state_host(self: &Arc<Self>) -> Arc<dyn UserStateHost> {
        Arc::new(CalendarStateHost(self.clone()))
    }
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("calendar lock")
    }

    #[cfg(test)]
    pub async fn flush(&self) {
        self.cache.flush().await;
    }

    /// The accounts whose sign-in grants calendar access, in the sidebar's order.
    fn calendar_accounts(&self) -> Vec<AccountRecord> {
        self.accounts.list().into_iter().filter(AccountRecord::has_calendars).collect()
    }

    /// Paints every calendar account from mail.db, then fetches those whose copy is missing or
    /// old, and again whenever one gets old.
    pub async fn start(self: Arc<Self>) {
        self.sync_accounts().await;
        let store = self.clone();
        let mut fg = self.foreground.clone();
        tokio::spawn(async move {
            loop {
                if !crate::polling::wait_foreground(&mut fg).await {
                    return;
                }
                store.fetch_due(|_| false);
                tokio::select! {
                    () = tokio::time::sleep(CHECK) => {}
                    () = store.wake.notified() => {}
                    res = fg.changed() => {
                        if res.is_err() {
                            return;
                        }
                    }
                }
            }
        });
    }

    /// Signed-in accounts changed: removed ones drop their copy, added ones paint and fetch.
    pub fn accounts_changed(self: &Arc<Self>) {
        let store = self.clone();
        tokio::spawn(async move {
            store.sync_accounts().await;
            store.wake.notify_one();
        });
    }

    /// `account` received fresh credentials: clear any previous calendar error and fetch now.
    pub fn account_reauthenticated(self: &Arc<Self>, account: &str) {
        let cleared = {
            let mut state = self.state();
            state
                .accounts
                .get_mut(account)
                .is_some_and(|entry| entry.problem.take().is_some())
        };
        if cleared {
            self.events.emit_soon("calendar");
        }
        self.fetch_due(|name| name == account);
    }


    /// Follows accounts.json: drops what belongs to accounts gone or no longer granted, and
    /// reads the copies of those new here.
    async fn sync_accounts(&self) {
        let names: HashSet<String> = self.calendar_accounts().into_iter().map(|record| record.id).collect();
        let (gone, added): (usize, Vec<String>) = {
            let mut state = self.state();
            let gone: Vec<String> = state.accounts.keys().filter(|name| !names.contains(*name)).cloned().collect();
            for name in &gone {
                if let Some(copy) = state.accounts.remove(name).and_then(|account| account.copy) {
                    self.cache.remove_calendar(name, copy.calendars.iter().map(|calendar| calendar.id.as_str()));
                }
            }
            state.lookups.retain(|(account, _), _| names.contains(account));
            (gone.len(), names.iter().filter(|name| !state.accounts.contains_key(*name)).cloned().collect())
        };
        if gone == 0 && added.is_empty() {
            let _ = self.accounts_loaded.send(true);
            return;
        }
        for name in added {
            let mut copy = self.cache.load_calendar(&name).await;
            let mut state = self.state();
            if names.contains(&name) && !state.accounts.contains_key(&name) {
                if let Some(loaded) = &mut copy
                    && let Some(pending) = state.pending_choices.remove(&name)
                {
                    for (cal_id, shown) in pending {
                        loaded.choices.insert(cal_id.clone(), shown);
                        if let Some(info) = loaded.calendars.iter_mut().find(|c| c.id == cal_id) {
                            info.shown = shown;
                        }
                    }
                    self.cache.save_calendar_list(loaded, &name);
                }
                state.accounts.insert(name, AccountState { copy, ..AccountState::default() });
            }
        }
        let _ = self.accounts_loaded.send(true);
        self.events.emit_soon("calendar");
    }
    /// Fetches every account whose copy is missing, older than [`FRESH`] or lacks a shown
    /// calendar's events of today's window, and those `force` picks whatever their age.
    fn fetch_due(self: &Arc<Self>, force: impl Fn(&str) -> bool) {
        let records: HashMap<String, crate::Provider> =
            self.calendar_accounts().into_iter().map(|record| (record.id, record.provider)).collect();
        let (from, until) = window();
        let due: Vec<(String, crate::Provider, bool)> = {
            let mut state = self.state();
            let time = now();
            let mut due = Vec::new();
            for (name, account) in state.accounts.iter_mut() {
                let Some(&provider) = records.get(name) else { continue };
                let old = account.copy.as_ref().is_none_or(|copy| {
                    time - copy.fetched >= FRESH
                        || copy.fetched > time
                        || copy.format < COPY_FORMAT
                        || copy.calendars.iter().filter(|calendar| calendar.shown).any(|calendar| {
                            copy.parts.get(&calendar.id).is_none_or(|part| part.from != from || part.until != until)
                        })
                });
                let forced = force(name);
                if account.fetching || !(forced || old) {
                    continue;
                }
                account.fetching = true;
                due.push((name.clone(), provider, forced));
            }
            due
        };
        if due.is_empty() {
            return;
        }
        self.events.emit_soon("calendar");
        for (name, provider, forced) in due {
            let store = self.clone();
            tokio::spawn(async move { store.fetch(name, provider, forced).await });
        }
    }

    async fn fetch(self: Arc<Self>, name: String, provider: crate::Provider, interactive: bool) {
        let mut guard = FetchGuard { store: self.clone(), account: name.clone(), active: true };
        loop {
            let Some((writes, choices, mut parts)) = ({
                let state = self.state();
                state.accounts.get(&name).map(|account| {
                    let copy = account.copy.as_ref();
                    let mut choices = copy.map(|copy| copy.choices.clone()).unwrap_or_default();
                    if let Some(pending) = state.pending_choices.get(&name) {
                        for (cal_id, &shown) in pending {
                            choices.insert(cal_id.clone(), shown);
                        }
                    }
                    (account.writes, choices, copy.map(|copy| copy.parts.clone()).unwrap_or_default())
                })
            }) else {
                return;
            };
            let (from, until) = window();
            let result = match self.mail.api(&name) {
                Some(api) => {
                    let remote = CalendarRemote {
                        api: &api,
                        provider,
                        google: &self.google,
                        graph: &self.graph,
                        priority: if interactive { Priority::Interactive } else { Priority::Background },
                    };
                    tokio::time::timeout(
                        CALENDAR_FETCH_TIMEOUT,
                        fetch_calendars(&remote, &choices, &mut parts, &from, &until),
                    )
                    .await
                    .unwrap_or_else(|_| Err(crate::api::ApiError::new(0, "Refreshing calendar timed out.")))
                    .map_err(|error| error.message)
                }
                None => Err(format!("{name} needs to sign in again (Settings > Accounts).")),
            };
            let mut state = self.state();
            // A fetch that outlived its account's sign-out.
            let Some(account) = state.accounts.get_mut(&name) else {
                guard.active = false;
                return;
            };
            if account.writes != writes {
                // Changed from here meanwhile: this answer may predate the change.
                drop(state);
                continue;
            }
            account.fetching = false;
            guard.active = false;
            match result {
                Ok((calendars, fetched)) => {
                    // Calendars gone from the list (unsubscribed, sharing taken back) go with their events.
                    let listed: HashSet<&str> = calendars.iter().map(|calendar| calendar.id.as_str()).collect();
                    let gone: Vec<String> = parts.keys().filter(|id| !listed.contains(id.as_str())).cloned().collect();
                    for id in gone {
                        parts.remove(&id);
                        self.cache.remove_calendar_part(&name, &id);
                    }
                    let copy = CalendarCopy { fetched: now(), calendars, choices, format: COPY_FORMAT, parts };
                    self.cache.save_calendar_list(&copy, &name);
                    for id in &fetched {
                        self.cache.save_calendar_part(&copy.parts[id], &name, id);
                    }
                    account.copy = Some(copy);
                    account.problem = None;
                    state.pending_choices.remove(&name);
                }
                Err(message) => account.problem = Some(message),
            }
            drop(state);
            self.events.emit_soon("calendar");
            return;
        }
    }

    /// The calls for `api`'s account, asked for by someone waiting on them.
    fn remote<'a>(&'a self, api: &'a crate::api::Api, provider: crate::Provider) -> CalendarRemote<'a> {
        CalendarRemote { api, provider, google: &self.google, graph: &self.graph, priority: Priority::Interactive }
    }

    /// An account's events changed from here: `edit` brings its copy up to date at once, and a
    /// fetch follows (one already under way fetches again).
    fn changed(self: &Arc<Self>, account: &str, edit: impl FnOnce(&mut CalendarCopy)) {
        {
            let mut state = self.state();
            let Some(entry) = state.accounts.get_mut(account) else { return };
            entry.writes += 1;
            if let Some(copy) = &mut entry.copy {
                edit(copy);
                self.cache.save_calendar(copy, account);
            }
        }
        self.events.emit_soon("calendar");
        self.fetch_due(|name| name == account);
    }

    // MARK: - Commands

    pub async fn run(self: &Arc<Self>, command: &str, args: &Arguments) -> Result<Value, EngineError> {
        let only = match args.string("account") {
            Some(account) => {
                let id = account.to_lowercase();
                if self.accounts.record(&id).is_none() {
                    return Err(EngineError::new(
                        "unknown_account",
                        format!("No account {id}; `mailstream accounts list` shows them."),
                    ));
                }
                Some(id)
            }
            None => None,
        };
        match command {
            "calendar.events" => self.list(only.as_deref(), args),
            "calendar.invitation" => self.invitation(args).await,
            "calendar.respond" => self.respond(only.as_deref(), args).await,
            "calendar.create" | "calendar.update" | "calendar.delete" | "calendar.show" | "calendar.add" | "calendar.remove" => {
                let account = only.ok_or_else(|| EngineError::usage("account is required."))?;
                match command {
                    "calendar.show" => self.show(&account, &args.required("calendar")?, !args.bool("off")),
                    "calendar.add" => self.add(&account, args).await,
                    "calendar.remove" => self.remove(&account, args).await,
                    _ => self.edit(command, &account, args).await,
                }
            }
            "calendar.refresh" => {
                if let Some(id) = &only
                    && !self.state().accounts.contains_key(id)
                {
                    return Err(EngineError::new(
                        "no_calendar",
                        format!("{id} has not connected its calendar (Settings > Accounts)."),
                    ));
                }
                self.fetch_due(|name| only.as_deref().is_none_or(|only| only == name));
                Ok(json!({ "started": true }))
            }
            _ => unreachable!("{command} is a calendar command"),
        }
    }

    /// `calendar.show`: shows `calendar` of `account` (or hides it), keeping the choice; a
    /// calendar shown without events of today's window is fetched now.
    fn show(self: &Arc<Self>, account: &str, calendar: &str, shown: bool) -> Result<Value, EngineError> {
        let unknown = || EngineError::new("not_found", format!("{account} has no calendar {calendar}; `mailstream calendar events` lists them."));
        {
            let mut state = self.state();
            let entry = state.accounts.get_mut(account).ok_or_else(|| {
                EngineError::new("no_calendar", format!("{account} has not connected its calendar (Settings > Accounts)."))
            })?;
            let copy = entry.copy.as_mut().ok_or_else(unknown)?;
            let info = copy.calendars.iter_mut().find(|info| info.id == calendar).ok_or_else(unknown)?;
            info.shown = shown;
            copy.choices.insert(calendar.to_string(), shown);
            // A fetch under way asks again with this choice.
            entry.writes += 1;
            self.cache.save_calendar_list(copy, account);
            self.record_choice_edit(&mut state, account, calendar);
        }
        self.events.emit_soon("calendar");
        self.fetch_due(|_| false);
        self.notify_state_change();
        Ok(json!({ "calendar": calendar, "shown": shown }))
    }

    /// The accounts (with whether each may read its calendars, and change them) and the events
    /// overlapping `days` days from `from` (today by default), earliest first, each saying
    /// whether the account may change it (`editable`); this computer's time zone, which new
    /// events take; and the days fetched (`synced`, from `from` up to, not including, `until`):
    /// no others hold events.
    fn list(&self, only: Option<&str>, args: &Arguments) -> Result<Value, EngineError> {
        let from = args.string("from").unwrap_or_else(|| local_day(0));
        let days = args.int("days").unwrap_or(FUTURE_DAYS).clamp(1, 366);
        let (Some(start), Some(end)) = (local_midnight(&from), chrono::NaiveDate::parse_from_str(&from, "%Y-%m-%d").ok())
        else {
            return Err(EngineError::usage("from must be a day: 2026-11-08."));
        };
        let end = local_midnight(&(end + chrono::Duration::days(days)).format("%Y-%m-%d").to_string()).unwrap_or(start);
        let state = self.state();
        let mut accounts = Vec::new();
        let mut events: Vec<(Date, CalendarItem)> = Vec::new();
        for record in self.accounts.list() {
            if only.is_some_and(|only| only != record.id) {
                continue;
            }
            let account = state.accounts.get(&record.id);
            let copy = account.and_then(|account| account.copy.as_ref());
            accounts.push(CalendarAccount {
                id: record.id.clone(),
                label: record.label.clone(),
                provider: record.provider,
                granted: account.is_some(),
                writable: account.is_some() && record.can_edit_calendars(),
                list_editable: account.is_some() && record.can_change_calendar_list(),
                loading: account.is_some_and(|account| account.fetching),
                problem: account.and_then(|account| account.problem.clone()),
                fetched: copy.map(|copy| iso8601(copy.fetched)),
                calendars: copy.map_or(Vec::new(), |copy| copy.calendars.clone()),
            });
            let Some(copy) = copy else { continue };
            let calendars: HashMap<&str, &CalendarInfo> =
                copy.calendars.iter().map(|calendar| (calendar.id.as_str(), calendar)).collect();
            for event in copy.events() {
                if event.overlaps(start, end) {
                    let calendar = calendars.get(event.calendar.as_str()).copied();
                    events.push((event.start, event.item(&record.id, calendar, editable(&record, calendar, event))));
                }
            }
        }
        // All-day events first on their day, then by start.
        events.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| b.1.all_day.cmp(&a.1.all_day)));
        let loading = state.accounts.values().any(|account| account.fetching);
        Ok(answers::json(&CalendarAgenda {
            accounts,
            loading,
            events: events.into_iter().map(|(_, event)| event).collect(),
            time_zone: local_zone(),
            synced: {
                let (from, until) = window();
                CalendarDays { from, until }
            },
        }))
    }
}

/// The days fetched, from a week back up to, not including, 61 days on: `2026-11-08`.
fn window() -> (String, String) {
    (local_day(-PAST_DAYS), local_day(FUTURE_DAYS + 1))
}

/// The account's calendar list, each shown as `choices` say (else as the provider shows it),
/// and the events of those shown, each from its copy in `parts` (Google asks only what changed
/// since), which takes them; with the ids of the calendars fetched. A calendar the account may
/// no longer read (sharing taken back) is left empty rather than failing the rest.
async fn fetch_calendars(
    remote: &CalendarRemote<'_>,
    choices: &BTreeMap<String, bool>,
    parts: &mut HashMap<String, CalendarPart>,
    from: &str,
    until: &str,
) -> Result<(Vec<CalendarInfo>, Vec<String>), ApiError> {
    let mut calendars = remote.calendars().await?;
    for calendar in &mut calendars {
        if let Some(&shown) = choices.get(&calendar.id) {
            calendar.shown = shown;
        }
    }
    let shown: Vec<&CalendarInfo> = calendars.iter().filter(|calendar| calendar.shown).collect();
    let asked: Vec<_> = shown.iter().map(|calendar| remote.events(calendar, from, until, parts.get(&calendar.id).cloned())).collect();
    let results = futures::future::join_all(asked).await;
    let mut fetched = Vec::with_capacity(shown.len());
    for (calendar, result) in shown.iter().zip(results) {
        let part = match result {
            Ok(part) => part,
            Err(error) if matches!(error.status, 403 | 404) => CalendarPart::empty(from, until),
            Err(error) => return Err(error),
        };
        parts.insert(calendar.id.clone(), part);
        fetched.push(calendar.id.clone());
    }
    Ok((calendars, fetched))
}

/// Whether `record` may change or delete `event`: it organizes it, on a calendar it may write
/// to, and its sign-in lets it change events.
fn editable(record: &AccountRecord, calendar: Option<&CalendarInfo>, event: &CalendarEvent) -> bool {
    event.mine && calendar.is_some_and(|calendar| calendar.writable) && record.can_edit_calendars()
}

struct CalendarStateHost(Arc<CalendarStore>);

fn encode_calendar_key(account: &str, calendar_id: &str) -> String {
    format!("{}\u{1F}{calendar_id}", account.to_lowercase())
}

fn decode_calendar_key(key: &str) -> Option<(String, String)> {
    let (account, calendar_id) = key.split_once('\u{1F}')?;
    if account.is_empty() || calendar_id.is_empty() {
        return None;
    }
    Some((account.to_lowercase(), calendar_id.to_string()))
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

impl UserStateHost for CalendarStateHost {
    fn domain(&self) -> &'static str {
        "calendar"
    }

    fn can_tombstone(&self, key: &str) -> bool {
        let Some((account, _)) = decode_calendar_key(key) else { return false };
        self.0.state().accounts.get(&account).is_some_and(|entry| entry.copy.is_some())
    }

    fn prepare(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if !*self.0.accounts_loaded.borrow() {
                self.0.sync_accounts().await;
            }
        })
    }

    fn local_snapshot(&self) -> BoxFuture<'_, LocalState> {
        Box::pin(async move {
            let state = self.0.state();
            let mut local = LocalState::default();
            for (account, entry) in &state.accounts {
                let Some(copy) = &entry.copy else { continue };
                for (cal_id, &shown) in &copy.choices {
                    let pair = (account.to_lowercase(), cal_id.clone());
                    let at = state.edited_at.get(&pair).copied().unwrap_or(0);
                    local.entries.insert(encode_calendar_key(account, cal_id), (Value::Bool(shown), at));
                }
            }
            for (account, pending) in &state.pending_choices {
                for (cal_id, &shown) in pending {
                    let pair = (account.to_lowercase(), cal_id.clone());
                    let at = state.edited_at.get(&pair).copied().unwrap_or(0);
                    local
                        .entries
                        .entry(encode_calendar_key(account, cal_id))
                        .or_insert((Value::Bool(shown), at));
                }
            }
            for ((account, cal_id), &at) in &state.tombstones {
                let key = encode_calendar_key(account, cal_id);
                if !local.entries.contains_key(&key) {
                    local.tombstones.insert(key, at);
                }
            }
            local
        })
    }

    fn apply_remote(&self, updates: Vec<RemoteStateUpdate>) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let mut state = self.0.state();
            let mut changed = false;
            let mut need_fetch = false;
            for update in updates {
                let Some((account, cal_id)) = decode_calendar_key(&update.key) else { continue };
                let pair = (account.clone(), cal_id.clone());
                match update.value {
                    Some(Value::Bool(shown)) => {
                        state.tombstones.remove(&pair);
                        state.edited_at.insert(pair, update.at);
                        if let Some(entry) = state.accounts.get_mut(&account) {
                            if let Some(copy) = entry.copy.as_mut() {
                                let prev = copy.choices.insert(cal_id.clone(), shown);
                                let mut cal_changed = prev != Some(shown);
                                if let Some(info) = copy.calendars.iter_mut().find(|c| c.id == cal_id)
                                    && info.shown != shown
                                {
                                    info.shown = shown;
                                    cal_changed = true;
                                }
                                if cal_changed {
                                    entry.writes += 1;
                                    self.0.cache.save_calendar_list(copy, &account);
                                    changed = true;
                                    if shown {
                                        need_fetch = true;
                                    }
                                }
                            } else {
                                let prev = state.pending_choices.entry(account).or_default().insert(cal_id, shown);
                                if prev != Some(shown) {
                                    changed = true;
                                    if shown {
                                        need_fetch = true;
                                    }
                                }
                            }
                        } else {
                            state.pending_choices.entry(account).or_default().insert(cal_id, shown);
                        }
                    }
                    None => {
                        state.edited_at.remove(&pair);
                        state.tombstones.remove(&pair);
                        if let Some(entry) = state.accounts.get_mut(&account)
                            && let Some(copy) = entry.copy.as_mut()
                        {
                            if copy.choices.remove(&cal_id).is_some() {
                                entry.writes += 1;
                                self.0.cache.save_calendar_list(copy, &account);
                                changed = true;
                            }
                        } else if let Some(pending) = state.pending_choices.get_mut(&account) {
                            pending.remove(&cal_id);
                        }
                    }
                    _ => {}
                }
            }
            drop(state);
            if changed {
                self.0.events.emit_soon("calendar");
            }
            if need_fetch {
                self.0.fetch_due(|_| false);
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{FakeServer, Reply, cleanup, server_config, sign_in_all, wait_until};

    #[test]
    fn fetch_guard_clears_fetching_when_task_panics() {
        let server = FakeServer::start(|_| Reply::status(404, serde_json::json!({})));
        let config = server_config(&server);
        sign_in_all(
            &config,
            &[serde_json::json!({
                "id": "outlook@example.com",
                "provider": "microsoft",
                "label": "Outlook",
                "scopes": ["openid", "https://graph.microsoft.com/Mail.ReadWrite", "https://graph.microsoft.com/Calendars.ReadWrite"]
            })],
        );
        let engine = crate::Engine::start(config.clone());
        let calendar = engine.core.calendar.clone();
        wait_until("calendar account registered", || calendar.state().accounts.contains_key("outlook@example.com"));
        calendar.state().accounts.get_mut("outlook@example.com").unwrap().fetching = true;
        let store = calendar.clone();
        let join = engine.runtime.block_on(async move {
            tokio::spawn(async move {
                let _guard = FetchGuard { store, account: "outlook@example.com".into(), active: true };
                panic!("simulated calendar fetch panic");
            })
            .await
        });
        assert!(join.is_err());
        assert!(!calendar.state().accounts["outlook@example.com"].fetching);
        drop(calendar);
        drop(engine);
        cleanup(&config);
    }
}
