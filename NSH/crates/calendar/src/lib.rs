//! Full Mailstream Calendar module for NSH, aligned with `GPUI/src/calendar.rs` and
//! `GPUI/src/calendar/{agenda,grid,detail,editor,model}.rs`:
//! - Agenda (60-day grouped list + week strip), Day (1-day 24h grid), and Week (7-day 24h grid)
//! - Up Next meeting card + live 15-second clock refresh (current time red line & countdown)
//! - Google Calendar keyboard shortcuts (`a`/`d`/`w`/`t`/`n`/`p`/`j`/`k`/`←`/`→`/`↑`/`↓`/`Enter`/`Esc`/`⌘N`/`⌘R`)
//! - Event detail side panel, Week floating event popover, and full-window event page with RSVP & Join call
//! - New / Edit / Delete event editor (`calendar_create`, `calendar_update`, `calendar_delete`)
//! - Shared / subscribed calendar management (`calendar_add`, `calendar_remove`) & account notice banners

mod agenda;
mod detail;
mod editor;
mod grid;
pub mod model;

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use chrono::{Local, NaiveDate, NaiveDateTime};
use mailstream::{CalendarAccount, CalendarItem};
use nsh_core::keymap::When;
use nsh_core::prelude::*;

use mailstream_nsh_core::store::{self, Section};
use mailstream_nsh_core::swipe::{self, COMPACT_WIDTH};
use model::{Event, EventKey};

pub const ICON_VIDEO: &str = include_str!("../../../../GPUI/assets/icons/videocam.svg");
pub const ICON_VIDEO_FILL: &str = include_str!("../../../../GPUI/assets/icons/videocam_fill.svg");
pub const ICON_OPEN_IN_FULL: &str = include_str!("../../../../GPUI/assets/icons/open_in_full.svg");
pub const ICON_OPEN_IN_NEW: &str = include_str!("../../../../GPUI/assets/icons/open_in_new.svg");
pub const ICON_TODAY: &str = include_str!("../../../../GPUI/assets/icons/today.svg");
pub const ICON_PRIORITY_HIGH: &str = include_str!("../../../../GPUI/assets/icons/priority_high.svg");

/// Clock refresh interval for the current time line, Up Next countdown, and day rollover.
const CLOCK_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalendarViewMode {
    Agenda,
    Day,
    Week,
}

impl CalendarViewMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Agenda => "Agenda",
            Self::Day => "Day",
            Self::Week => "Week",
        }
    }
}

#[derive(Clone)]
pub struct CalendarUiState {
    pub view: Signal<CalendarViewMode>,
    pub focus_day: Signal<NaiveDate>,
    pub clock_tick: Signal<u64>,
    pub clock_started: Signal<bool>,
    pub page_open: Signal<bool>,
    pub week_popover_event: Signal<Option<String>>,
    pub week_popover_pos: Signal<Option<(f32, f32)>>,
    pub calendar_list_open: Signal<bool>,
    pub collapsed: Signal<HashSet<String>>,
    pub adding_account: Signal<Option<String>>,
    pub add_input: Signal<String>,
    pub add_busy: Signal<bool>,
    pub add_error: Signal<Option<String>>,
    pub removing_calendar: Signal<Option<(String, String)>>,
    pub dismissed_unconnected: Signal<HashSet<String>>,
    pub dismissed_errors: Signal<HashSet<String>>,
    pub connecting_account: Signal<Option<String>>,
    pub answering: Signal<HashMap<EventKey, &'static str>>,
    pub editor: Signal<Option<editor::EditorState>>,
    pub confirm_delete: Signal<Option<CalendarItem>>,
    pub scroll_to_now_seq: Signal<u64>,
    pub last_applied_scroll_seq: Signal<u64>,
    pub timeline_scroll_ref: ElementRef,
    pub agenda_scroll_ref: ElementRef,
    pub calendars_btn_ref: ElementRef,
}

impl Default for CalendarUiState {
    fn default() -> Self {
        Self {
            view: signal(CalendarViewMode::Agenda),
            focus_day: signal(Local::now().date_naive()),
            clock_tick: signal(0),
            clock_started: signal(false),
            page_open: signal(false),
            week_popover_event: signal(None),
            week_popover_pos: signal(None),
            calendar_list_open: signal(false),
            collapsed: signal(HashSet::new()),
            adding_account: signal(None),
            add_input: signal(String::new()),
            add_busy: signal(false),
            add_error: signal(None),
            removing_calendar: signal(None),
            dismissed_unconnected: signal(HashSet::new()),
            dismissed_errors: signal(HashSet::new()),
            connecting_account: signal(None),
            answering: signal(HashMap::new()),
            editor: signal(None),
            confirm_delete: signal(None),
            scroll_to_now_seq: signal(1),
            last_applied_scroll_seq: signal(0),
            timeline_scroll_ref: element_ref(),
            agenda_scroll_ref: element_ref(),
            calendars_btn_ref: element_ref(),
        }
    }
}

pub fn ui() -> CalendarUiState {
    global::<CalendarUiState>().get_untracked()
}

fn notice_key(account: &CalendarAccount) -> String {
    format!(
        "{}\n{}\n{}",
        account.id,
        account.granted,
        account.problem.as_deref().unwrap_or_default()
    )
}

pub fn account_notice_visible(account: &CalendarAccount) -> bool {
    let st = ui();
    if !account.granted {
        st.dismissed_unconnected
            .with(|set| !set.contains(&account.id))
    } else if account.problem.is_some() {
        let key = notice_key(account);
        st.dismissed_errors.with(|set| !set.contains(&key))
    } else {
        false
    }
}

pub fn dismiss_account_notice(account: &CalendarAccount) {
    let st = ui();
    if !account.granted {
        let id = account.id.clone();
        st.dismissed_unconnected.update(|set| {
            set.insert(id);
        });
    } else if account.problem.is_some() {
        let key = notice_key(account);
        st.dismissed_errors.update(|set| {
            set.insert(key);
        });
    }
}

pub fn dismiss_all_notices() {
    let accounts = store::store()
        .calendar
        .with_untracked(|c| c.as_ref().map(|a| a.accounts.clone()).unwrap_or_default());
    for acc in &accounts {
        if account_notice_visible(acc) {
            dismiss_account_notice(acc);
        }
    }
}

pub fn is_section_collapsed(key: &str) -> bool {
    ui().collapsed.with(|set| set.contains(key))
}

pub fn toggle_section_collapsed(key: String) {
    ui().collapsed.update(|set| {
        if !set.remove(&key) {
            set.insert(key);
        }
    });
}

pub fn parsed_events() -> Vec<Event> {
    store::store().calendar.with(|cal| {
        cal.as_ref()
            .map(|a| a.events.iter().cloned().filter_map(Event::new).collect())
            .unwrap_or_default()
    })
}

pub fn parsed_events_untracked() -> Vec<Event> {
    store::store().calendar.with_untracked(|cal| {
        cal.as_ref()
            .map(|a| a.events.iter().cloned().filter_map(Event::new).collect())
            .unwrap_or_default()
    })
}

pub fn accounts_untracked() -> Vec<CalendarAccount> {
    store::store()
        .calendar
        .with_untracked(|c| c.as_ref().map(|a| a.accounts.clone()).unwrap_or_default())
}

pub fn has_calendars() -> bool {
    store::store()
        .calendar
        .with(|c| c.as_ref().is_some_and(|a| a.accounts.iter().any(|acc| acc.granted)))
}

pub fn can_create_event() -> bool {
    store::store().calendar.with(|c| {
        c.as_ref().is_some_and(|a| {
            a.accounts
                .iter()
                .any(|acc| acc.granted && acc.writable && acc.calendars.iter().any(|c| c.writable))
        })
    })
}

pub fn open_event(id: String) {
    let st = ui();
    batch(|| {
        store::store().selected_event_id.set(Some(id.clone()));
        if st.view.get_untracked() == CalendarViewMode::Week {
            st.week_popover_event.set(Some(id));
        } else {
            st.week_popover_event.set(None);
        }
    });
}

pub fn open_week_event(id: String, pos: Option<(f32, f32)>) {
    let st = ui();
    batch(|| {
        store::store().selected_event_id.set(Some(id.clone()));
        st.week_popover_pos.set(pos);
        st.week_popover_event.set(Some(id));
    });
}

pub fn open_event_page(id: String) {
    let st = ui();
    batch(|| {
        store::store().selected_event_id.set(Some(id));
        st.week_popover_event.set(None);
        st.page_open.set(true);
    });
}

pub fn close_event_page() {
    ui().page_open.set(false);
}

pub fn close_selected_event() {
    let st = ui();
    batch(|| {
        st.page_open.set(false);
        st.week_popover_event.set(None);
        st.week_popover_pos.set(None);
        store::store().selected_event_id.set(None);
    });
}

pub fn close_week_popover() {
    let st = ui();
    batch(|| {
        st.week_popover_event.set(None);
        st.week_popover_pos.set(None);
        if st.view.get_untracked() == CalendarViewMode::Week && !st.page_open.get_untracked() {
            store::store().selected_event_id.set(None);
        }
    });
}

pub fn set_view(mode: CalendarViewMode) {
    let st = ui();
    if st.page_open.get_untracked() {
        return;
    }
    let prev = st.view.get_untracked();
    if prev == mode {
        return;
    }
    batch(|| {
        if mode == CalendarViewMode::Week {
            st.week_popover_event.set(None);
            store::store().selected_event_id.set(None);
        } else if prev == CalendarViewMode::Week {
            st.week_popover_event.set(None);
        }
        st.view.set(mode);
        if prev == CalendarViewMode::Agenda && mode != CalendarViewMode::Agenda {
            st.scroll_to_now_seq.update(|n| *n += 1);
        }
    });
}

pub fn show_day(day: NaiveDate) {
    let st = ui();
    batch(|| {
        st.focus_day.set(day);
        st.week_popover_event.set(None);
        st.view.set(CalendarViewMode::Day);
        st.scroll_to_now_seq.update(|n| *n += 1);
    });
}

pub fn page_step(delta: i64) {
    let st = ui();
    if st.page_open.get_untracked() {
        return;
    }
    let mode = st.view.get_untracked();
    if mode == CalendarViewMode::Agenda {
        return;
    }
    let shift = if mode == CalendarViewMode::Week {
        delta * 7
    } else {
        delta
    };
    batch(|| {
        if mode == CalendarViewMode::Week {
            st.week_popover_event.set(None);
            store::store().selected_event_id.set(None);
        }
        st.focus_day.update(|d| *d = model::shift_day(*d, shift));
    });
}

pub fn go_today() {
    let st = ui();
    if st.page_open.get_untracked() {
        return;
    }
    let mode = st.view.get_untracked();
    batch(|| {
        if mode == CalendarViewMode::Week {
            st.week_popover_event.set(None);
            store::store().selected_event_id.set(None);
        }
        st.focus_day.set(Local::now().date_naive());
        if mode == CalendarViewMode::Agenda {
            st.agenda_scroll_ref.scroll_to_offset(px(0.0), false);
        } else {
            st.scroll_to_now_seq.update(|n| *n += 1);
        }
    });
}

pub fn step_event(delta: isize) {
    let st = ui();
    let events = parsed_events_untracked();
    if events.is_empty() {
        return;
    }
    let mode = st.view.get_untracked();
    let focus = st.focus_day.get_untracked();
    let (from, until) = match mode {
        CalendarViewMode::Agenda => (Local::now().date_naive(), None),
        CalendarViewMode::Day => (focus, Some(model::next_day(focus))),
        CalendarViewMode::Week => {
            let start = model::week_of(focus);
            (start, Some(model::shift_day(start, 7)))
        }
    };
    let mut days = model::agenda_days(&events, from);
    if let Some(until) = until {
        days.retain(|(day, _)| *day < until);
    }
    let shown = model::in_order(&days);
    let order: Vec<usize> = shown.iter().map(|(ix, _)| *ix).collect();
    let opened_id = store::store().selected_event_id.get_untracked();
    let opened_key = opened_id.as_deref().and_then(|id| {
        events
            .iter()
            .find(|e| e.item.id == id)
            .map(|e| e.key.clone())
    });
    let Some(next_ix) = model::stepped(&order, &events, opened_key.as_ref(), delta) else {
        return;
    };
    let next_id = events[next_ix].item.id.clone();
    open_event(next_id);
}

pub fn respond_to_event(item: &CalendarItem, response: &'static str) {
    let st = ui();
    let key = EventKey::from_item(item);
    if st.answering.with_untracked(|m| m.contains_key(&key)) {
        return;
    }
    st.answering.update(|m| {
        m.insert(key.clone(), response);
    });
    let key_done = key.clone();
    store::respond_calendar_event(
        item.account.clone(),
        item.calendar.clone(),
        item.id.clone(),
        item.title.clone(),
        response,
        move |_| {
            ui().answering.update(|m| {
                m.remove(&key_done);
            });
        },
    );
}

pub fn open_external_url(url: String) {
    if url.trim().is_empty() {
        return;
    }
    store::spawn_app(async move {
        if !open_url(url).await {
            store::show_toast("Could not open link", None, true);
        }
    });
}

pub fn open_new_event(span: Option<(NaiveDateTime, NaiveDateTime)>) {
    editor::open_new(span);
}

pub fn open_edit_event(item: CalendarItem) {
    editor::open_edit(item);
}

pub fn ask_delete_event(item: CalendarItem) {
    ui().confirm_delete.set(Some(item));
}

pub fn set_all_calendars(shown: bool) {
    let changes: Vec<(String, String, bool)> = accounts_untracked()
        .into_iter()
        .filter(|a| a.granted)
        .flat_map(|a| {
            let acc = a.id;
            a.calendars
                .into_iter()
                .filter(move |c| c.shown != shown)
                .map(move |c| (acc.clone(), c.id, shown))
        })
        .collect();
    store::set_calendars_visibility(changes);
}

pub fn set_account_calendars(account: &str, shown: bool) {
    let changes: Vec<(String, String, bool)> = accounts_untracked()
        .into_iter()
        .filter(|a| a.id == account && a.granted)
        .flat_map(|a| {
            let acc = a.id;
            a.calendars
                .into_iter()
                .filter(move |c| c.shown != shown)
                .map(move |c| (acc.clone(), c.id, shown))
        })
        .collect();
    store::set_calendars_visibility(changes);
}

pub fn solo_calendar(account: &str, calendar: &str) {
    let accounts = accounts_untracked();
    let already_solo = accounts
        .iter()
        .filter(|a| a.granted)
        .flat_map(|a| a.calendars.iter().map(move |c| (a.id.as_str(), c.id.as_str(), c.shown)))
        .all(|(acc, cal, shown)| shown == (acc == account && cal == calendar));
    if already_solo {
        set_all_calendars(true);
        return;
    }
    let changes: Vec<(String, String, bool)> = accounts
        .into_iter()
        .filter(|a| a.granted)
        .flat_map(|a| {
            let acc = a.id;
            let is_acc = acc == account;
            let target_cal = calendar.to_owned();
            a.calendars.into_iter().filter_map(move |c| {
                let want = is_acc && c.id == target_cal;
                (c.shown != want).then_some((acc.clone(), c.id, want))
            })
        })
        .collect();
    store::set_calendars_visibility(changes);
}

pub fn start_add_calendar(account: String) {
    let st = ui();
    batch(|| {
        st.removing_calendar.set(None);
        st.add_error.set(None);
        st.add_input.set(String::new());
        st.adding_account.set(Some(account));
    });
}

pub fn cancel_add_calendar() {
    let st = ui();
    batch(|| {
        st.adding_account.set(None);
        st.add_input.set(String::new());
        st.add_error.set(None);
    });
}

pub fn submit_add_calendar() {
    let st = ui();
    let Some(account) = st.adding_account.get_untracked() else {
        return;
    };
    let typed = st.add_input.get_untracked().trim().to_owned();
    if typed.is_empty() || st.add_busy.get_untracked() {
        return;
    }
    batch(|| {
        st.add_busy.set(true);
        st.add_error.set(None);
    });
    store::add_shared_calendar(account, typed, move |res| {
        let st = ui();
        batch(|| {
            st.add_busy.set(false);
            match res {
                Ok(info) => {
                    st.adding_account.set(None);
                    st.add_input.set(String::new());
                    store::show_toast(format!("Added {}", info.name), None, false);
                }
                Err(err) => {
                    st.add_error.set(Some(err));
                }
            }
        });
    });
}

pub fn connect_calendar(account: String) {
    let st = ui();
    if st.connecting_account.get_untracked().is_some() {
        return;
    }
    st.connecting_account.set(Some(account.clone()));
    store::connect_calendar_account(account, move |_| {
        ui().connecting_account.set(None);
    });
}

fn ensure_clock_running() {
    let st = ui();
    if st.clock_started.get_untracked() {
        return;
    }
    st.clock_started.set(true);
    store::spawn_app(async move {
        loop {
            timer(CLOCK_INTERVAL).await;
            if store::store().section.get_untracked() == Section::Calendar {
                ui().clock_tick.update(|n| *n = n.wrapping_add(1));
            }
        }
    });
}

fn modal_blocking_keys() -> bool {
    let st = ui();
    mailstream_nsh_core::shortcuts::is_help_open()
        || st.editor.get_untracked().is_some()
        || st.confirm_delete.get_untracked().is_some()
        || st.adding_account.get_untracked().is_some()
        || st.removing_calendar.get_untracked().is_some()
        || store::store().compose.get_untracked().is_some()
}

fn register_calendar_shortcuts() {
    let opts = KeyOptions {
        when: When::NotEditing,
        ..Default::default()
    };
    let nav_opts = KeyOptions {
        when: When::NotEditing,
        repeat: true,
        ..Default::default()
    };
    let always_opts = KeyOptions {
        when: When::Always,
        ..Default::default()
    };

    on_key_with("a", opts, |_| {
        if !modal_blocking_keys() {
            set_view(CalendarViewMode::Agenda);
        }
    });
    on_key_with("d", opts, |_| {
        if !modal_blocking_keys() {
            set_view(CalendarViewMode::Day);
        }
    });
    on_key_with("w", opts, |_| {
        if !modal_blocking_keys() {
            let compact = window().width.0 > 0.0 && window().width.0 < COMPACT_WIDTH;
            if !compact {
                set_view(CalendarViewMode::Week);
            }
        }
    });
    on_key_with("t", opts, |_| {
        if !modal_blocking_keys() {
            go_today();
        }
    });
    on_key_with("n", opts, |_| {
        if !modal_blocking_keys() {
            page_step(1);
        }
    });
    on_key_with("right", nav_opts, |_| {
        if !modal_blocking_keys() {
            page_step(1);
        }
    });
    on_key_with("p", opts, |_| {
        if !modal_blocking_keys() {
            page_step(-1);
        }
    });
    on_key_with("left", nav_opts, |_| {
        if !modal_blocking_keys() {
            page_step(-1);
        }
    });
    on_key_with("j", nav_opts, |_| {
        if !modal_blocking_keys() {
            if ui().view.get_untracked() == CalendarViewMode::Agenda {
                step_event(1);
            } else {
                page_step(1);
            }
        }
    });
    on_key_with("k", nav_opts, |_| {
        if !modal_blocking_keys() {
            if ui().view.get_untracked() == CalendarViewMode::Agenda {
                step_event(-1);
            } else {
                page_step(-1);
            }
        }
    });
    on_key_with("down", nav_opts, |_| {
        if !modal_blocking_keys() {
            step_event(1);
        }
    });
    on_key_with("up", nav_opts, |_| {
        if !modal_blocking_keys() {
            step_event(-1);
        }
    });
    on_key_with("enter", opts, |_| {
        if !modal_blocking_keys()
            && !ui().page_open.get_untracked()
            && let Some(id) = store::store().selected_event_id.get_untracked()
        {
            open_event_page(id);
        }
    });
    on_key_with("mod+[", opts, |_| {
        if !modal_blocking_keys() {
            let _ = handle_back();
        }
    });
    on_key("mod+n", |_| {
        if !modal_blocking_keys() {
            open_new_event(None);
        }
    });
    on_key("mod+r", |_| {
        if !modal_blocking_keys() {
            store::refresh_calendar();
        }
    });
    on_key_with("escape", always_opts, |_| {
        if mailstream_nsh_core::shortcuts::is_help_open() {
            mailstream_nsh_core::shortcuts::close_help();
            return;
        }
        let _ = handle_back();
    });
}

/// Whether the Calendar section has an open modal, event page, popover, or detail pane that
/// `mod+w` should close instead of closing the application window (reactive).
pub fn can_close_tracked() -> bool {
    let st = ui();
    st.editor.with(Option::is_some)
        || st.confirm_delete.with(Option::is_some)
        || st.adding_account.with(Option::is_some)
        || st.removing_calendar.with(Option::is_some)
        || st.page_open.get()
        || st.week_popover_event.with(Option::is_some)
        || store::store().selected_event_id.with(Option::is_some)
}

/// Closes the active Calendar modal or open event (`mod+w`), matching `GPUI/src/calendar.rs`.
pub fn handle_close() -> bool {
    let st = ui();
    if st.editor.get_untracked().is_some() {
        st.editor.set(None);
        true
    } else if st.confirm_delete.get_untracked().is_some() {
        st.confirm_delete.set(None);
        true
    } else if st.adding_account.get_untracked().is_some() {
        cancel_add_calendar();
        true
    } else if st.removing_calendar.get_untracked().is_some() {
        st.removing_calendar.set(None);
        true
    } else if st.page_open.get_untracked() {
        close_event_page();
        true
    } else if st.week_popover_event.get_untracked().is_some() {
        close_week_popover();
        true
    } else if store::store().selected_event_id.get_untracked().is_some() {
        close_selected_event();
        true
    } else {
        false
    }
}

/// Handles back/escape navigation inside the Calendar section.
/// Returns `true` when an overlay, modal, page, popover, detail pane, or drawer was closed.
pub fn handle_back() -> bool {
    let st = ui();
    if st.editor.get_untracked().is_some() {
        st.editor.set(None);
        true
    } else if st.confirm_delete.get_untracked().is_some() {
        st.confirm_delete.set(None);
        true
    } else if st.adding_account.get_untracked().is_some() {
        cancel_add_calendar();
        true
    } else if st.removing_calendar.get_untracked().is_some() {
        st.removing_calendar.set(None);
        true
    } else if st.calendar_list_open.get_untracked() {
        st.calendar_list_open.set(false);
        true
    } else if st.page_open.get_untracked() {
        close_event_page();
        true
    } else if st.week_popover_event.get_untracked().is_some() {
        close_week_popover();
        true
    } else if store::store().selected_event_id.get_untracked().is_some() {
        close_selected_event();
        true
    } else if swipe::is_compact_drawer_open() {
        swipe::close_compact_drawer();
        true
    } else {
        false
    }
}

/// Root Calendar workspace rendered when `Section::Calendar` is active.
pub fn calendar_view() -> View {
    ensure_clock_running();
    register_calendar_shortcuts();

    let s = store::store();
    let st = ui();

    view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .gap(px(10.0))
        .relative()
        // Left calendars panel on desktop (hidden on compact widths, where the header button opens it)
        .child(dynamic(move || {
            let compact = mailstream_nsh_core::layout::is_compact();
            (!compact).then(agenda::calendars_sidebar)
        }))
        // Main calendar island (Header + Views bar + Agenda / Day / Week body)
        .child(agenda::calendar_main_island())
        // Right event detail island in Agenda & Day views (Week view uses a floating popover instead)
        .child(dynamic(move || {
            let mode = st.view.get();
            if mode == CalendarViewMode::Week || s.selected_event_id.get().is_none() {
                return None;
            }
            let compact = mailstream_nsh_core::layout::is_compact();
            if compact {
                Some(
                    swipe::swipe_back_page(
                        "calendar-detail-swipe",
                        || true,
                        || window().width.0.max(360.0),
                        true,
                        close_selected_event,
                        detail::event_detail_island(true),
                    )
                    .absolute()
                    .inset_0()
                    .into_element(),
                )
            } else {
                Some(
                    view()
                        .w(px(360.0))
                        .flex_shrink_0()
                        .child(swipe::swipe_back_page(
                            "calendar-detail-swipe",
                            || true,
                            || 360.0,
                            false,
                            close_selected_event,
                            detail::event_detail_island(false),
                        ))
                        .into_element(),
                )
            }
        }))
        // Overlays (Calendars popover, Week event popover, Full-window event page, Editor & Delete modals)
        .child(agenda::calendars_popover_overlay())
        .child(detail::week_event_popover_overlay())
        .child(detail::event_full_page_overlay())
        .child(editor::event_editor_overlay())
        .child(editor::delete_confirm_overlay())
}
