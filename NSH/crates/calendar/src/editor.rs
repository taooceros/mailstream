//! New / Edit / Delete calendar event dialogs — aligned with `GPUI/src/calendar/editor.rs`:
//! - Calendar chooser across writable shown calendars
//! - Title, All-day toggle, Start/End date & time with quick steppers (keeping duration when start moves)
//! - Location, Guests list with live contact suggestions (`engine().search_contacts`), Notes
//! - Diff-only updates for existing events (`calendar_update`) & full drafts for new events (`calendar_create`)
//! - Confirmation modal for deleting events (`calendar_delete`)

use std::time::Duration as Wait;

use chrono::{DateTime, Duration, Local, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use mailstream::{CalendarAccount, CalendarDraft, CalendarItem, Person, Provider};
use nsh_base::input;
use nsh_core::keymap::When;
use nsh_core::prelude::*;

use mailstream_nsh_core::design::{
    Colors, hex_color, icon, icon_button, icons, pill_button, popover_shadow, tag_chip,
};
use mailstream_nsh_core::engine;
use mailstream_nsh_core::store;

use super::model;

const SUGGESTIONS: u32 = 6;
const SEARCH_DELAY: Wait = Wait::from_millis(150);

#[derive(Clone, Debug, PartialEq)]
pub struct CalendarChoice {
    pub account: String,
    pub calendar: String,
    pub label: String,
    pub color: Option<String>,
    pub provider: Provider,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FormSnapshot {
    pub title: String,
    pub location: String,
    pub notes: String,
    pub all_day: bool,
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    pub guests: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EditorState {
    pub session: u64,
    pub editing: Option<CalendarItem>,
    pub initial: Option<FormSnapshot>,
    pub choices: Vec<CalendarChoice>,
    pub chosen_index: usize,
    pub time_zone: String,
    pub title: String,
    pub all_day: bool,
    pub start_date: String,
    pub start_time: String,
    pub end_date: String,
    pub end_time: String,
    pub location: String,
    pub guests: Vec<String>,
    pub guest_input: String,
    pub suggestions: Vec<Person>,
    pub search_gen: u64,
    pub notes: String,
    pub saving: bool,
    pub error: Option<String>,
}

static NEXT_SESSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_session() -> u64 {
    NEXT_SESSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn next_hour() -> NaiveDateTime {
    let now = Local::now().naive_local();
    now.with_minute(0)
        .and_then(|t| t.with_second(0))
        .and_then(|t| t.with_nanosecond(0))
        .unwrap_or(now)
        + Duration::hours(1)
}

fn guests_of(event: &CalendarItem) -> Vec<String> {
    let account = event.account.to_lowercase();
    event
        .attendees
        .iter()
        .filter_map(|p| p.email.clone())
        .filter(|email| email.to_lowercase() != account)
        .collect()
}

fn writable_choices(accounts: &[CalendarAccount]) -> (Vec<CalendarChoice>, usize) {
    let many_accounts = accounts.iter().filter(|a| a.granted && a.writable).count() > 1;
    let mut choices = Vec::new();
    let mut primary_idx = None;
    for acc in accounts {
        if !(acc.granted && acc.writable) {
            continue;
        }
        for cal in acc.calendars.iter().filter(|c| c.writable && c.shown) {
            if primary_idx.is_none() && cal.primary {
                primary_idx = Some(choices.len());
            }
            let label = if many_accounts && cal.name != acc.id {
                format!("{} · {}", cal.name, acc.id)
            } else {
                cal.name.clone()
            };
            choices.push(CalendarChoice {
                account: acc.id.clone(),
                calendar: cal.id.clone(),
                label,
                color: cal.color.clone(),
                provider: acc.provider,
            });
        }
    }
    if choices.is_empty() {
        for acc in accounts {
            if !(acc.granted && acc.writable) {
                continue;
            }
            for cal in acc.calendars.iter().filter(|c| c.writable) {
                if primary_idx.is_none() && cal.primary {
                    primary_idx = Some(choices.len());
                }
                choices.push(CalendarChoice {
                    account: acc.id.clone(),
                    calendar: cal.id.clone(),
                    label: cal.name.clone(),
                    color: cal.color.clone(),
                    provider: acc.provider,
                });
            }
        }
    }
    (choices, primary_idx.unwrap_or(0))
}

fn format_date(dt: NaiveDateTime) -> String {
    dt.format("%Y-%m-%d").to_string()
}

fn format_time(dt: NaiveDateTime) -> String {
    dt.format("%H:%M").to_string()
}

fn parse_date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok()
}

fn parse_time_str(s: &str) -> Option<NaiveTime> {
    let t = s.trim();
    NaiveTime::parse_from_str(t, "%H:%M")
        .or_else(|_| NaiveTime::parse_from_str(t, "%-H:%M"))
        .or_else(|_| NaiveTime::parse_from_str(t, "%I:%M %p"))
        .or_else(|_| NaiveTime::parse_from_str(t, "%-I:%M %p"))
        .ok()
}

fn is_email(text: &str) -> bool {
    if text.contains(|c: char| c.is_whitespace() || ",;<>".contains(c)) {
        return false;
    }
    let mut parts = text.split('@');
    let (Some(local), Some(domain), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let mut labels = domain.rsplitn(2, '.');
    !local.is_empty()
        && matches!(
            (labels.next(), labels.next()),
            (Some(top), Some(host)) if !top.is_empty() && !host.is_empty()
        )
}

fn when_key(all_day: bool, start: NaiveDateTime, end: NaiveDateTime) -> [String; 3] {
    if all_day {
        [
            start.format("%Y-%m-%d").to_string(),
            end.format("%Y-%m-%d").to_string(),
            "all-day".into(),
        ]
    } else {
        [
            start.format("%Y-%m-%dT%H:%M").to_string(),
            end.format("%Y-%m-%dT%H:%M").to_string(),
            "timed".into(),
        ]
    }
}

fn normalized(emails: &[String]) -> Vec<String> {
    let mut out: Vec<String> = emails.iter().map(|e| e.to_lowercase()).collect();
    out.sort();
    out
}

fn build_draft(
    form: &FormSnapshot,
    existing: Option<(&CalendarItem, &FormSnapshot)>,
) -> CalendarDraft {
    let title = form.title.trim().to_owned();
    let location = form.location.trim().to_owned();
    let notes = form.notes.trim_end().to_owned();
    let [start, end, _] = when_key(form.all_day, form.start, form.end);
    let Some((event, initial)) = existing else {
        return CalendarDraft {
            title: Some(title),
            start: Some(start),
            end: Some(end),
            all_day: form.all_day,
            location: (!location.is_empty()).then_some(location),
            notes: (!notes.is_empty()).then_some(notes),
            attendees: (!form.guests.is_empty()).then(|| form.guests.clone()),
        };
    };
    let time_changed = when_key(form.all_day, form.start, form.end)
        != when_key(initial.all_day, initial.start, initial.end);
    let guests_changed = normalized(&form.guests) != normalized(&initial.guests);
    CalendarDraft {
        title: (title != event.title).then_some(title),
        start: time_changed.then_some(start),
        end: time_changed.then_some(end),
        all_day: time_changed && form.all_day,
        location: (location != event.location.as_deref().unwrap_or("")).then_some(location),
        notes: (!event.notes_cut && notes != event.notes.as_deref().unwrap_or("")).then_some(notes),
        attendees: guests_changed.then(|| form.guests.clone()),
    }
}

fn is_empty_draft(d: &CalendarDraft) -> bool {
    d.title.is_none()
        && d.start.is_none()
        && d.location.is_none()
        && d.notes.is_none()
        && d.attendees.is_none()
}

/// Opens the New Event modal, optionally pre-filled with a start/end span.
pub fn open_new(span: Option<(NaiveDateTime, NaiveDateTime)>) {
    let (accounts, time_zone) = store::store().calendar.with_untracked(|cal| match cal {
        Some(a) => (a.accounts.clone(), a.time_zone.clone()),
        None => (Vec::new(), String::new()),
    });
    let (choices, chosen_index) = writable_choices(&accounts);
    if choices.is_empty() {
        store::show_toast(
            "Connect a writable calendar account before creating events.",
            None,
            true,
        );
        return;
    }
    let (start, end) = span.unwrap_or_else(|| {
        let s = next_hour();
        (s, s + Duration::hours(1))
    });

    super::ui().editor.set(Some(EditorState {
        session: next_session(),
        editing: None,
        initial: None,
        choices,
        chosen_index,
        time_zone,
        title: String::new(),
        all_day: false,
        start_date: format_date(start),
        start_time: format_time(start),
        end_date: format_date(end),
        end_time: format_time(end),
        location: String::new(),
        guests: Vec::new(),
        guest_input: String::new(),
        suggestions: Vec::new(),
        search_gen: 0,
        notes: String::new(),
        saving: false,
        error: None,
    }));
}

/// Opens the Edit Event modal for an existing editable `CalendarItem`.
pub fn open_edit(item: CalendarItem) {
    let time_zone = store::store()
        .calendar
        .with_untracked(|c| c.as_ref().map(|a| a.time_zone.clone()).unwrap_or_default());

    let (all_day, start, end) = if item.all_day {
        let first = item
            .start_day
            .as_deref()
            .and_then(|d| d.parse::<NaiveDate>().ok())
            .unwrap_or_else(|| Local::now().date_naive());
        let last = item
            .end_day
            .as_deref()
            .and_then(|d| d.parse::<NaiveDate>().ok())
            .and_then(|d| d.pred_opt())
            .unwrap_or(first)
            .max(first);
        let nine = NaiveTime::from_hms_opt(9, 0, 0).expect("time");
        let ten = NaiveTime::from_hms_opt(10, 0, 0).expect("time");
        (true, first.and_time(nine), last.and_time(ten))
    } else {
        let parse_local = |s: &str| {
            DateTime::parse_from_rfc3339(s)
                .ok()
                .map(|dt| dt.with_timezone(&Local).naive_local())
        };
        let s = parse_local(&item.start).unwrap_or_else(next_hour);
        let e = parse_local(&item.end).unwrap_or_else(|| s + Duration::hours(1));
        (false, s, e)
    };

    let guests = guests_of(&item);
    let initial = FormSnapshot {
        title: item.title.clone(),
        location: item.location.clone().unwrap_or_default(),
        notes: item.notes.clone().unwrap_or_default(),
        all_day,
        start,
        end,
        guests: guests.clone(),
    };

    super::ui().editor.set(Some(EditorState {
        session: next_session(),
        title: item.title.clone(),
        location: item.location.clone().unwrap_or_default(),
        notes: item.notes.clone().unwrap_or_default(),
        editing: Some(item),
        initial: Some(initial),
        choices: Vec::new(),
        chosen_index: 0,
        time_zone,
        all_day,
        start_date: format_date(start),
        start_time: format_time(start),
        end_date: format_date(end),
        end_time: format_time(end),
        guests,
        guest_input: String::new(),
        suggestions: Vec::new(),
        search_gen: 0,
        saving: false,
        error: None,
    }));
}

fn shift_start_days(delta: i64) {
    super::ui().editor.update(|slot| {
        let Some(ed) = slot else { return };
        let Some(sd) = parse_date(&ed.start_date) else {
            return;
        };
        let edate = parse_date(&ed.end_date).unwrap_or(sd);
        let span_days = (edate - sd).num_days().max(0);
        let next_s = model::shift_day(sd, delta);
        let next_e = model::shift_day(next_s, span_days);
        ed.start_date = next_s.format("%Y-%m-%d").to_string();
        ed.end_date = next_e.format("%Y-%m-%d").to_string();
        ed.error = None;
    });
}

fn shift_start_minutes(delta_mins: i64) {
    super::ui().editor.update(|slot| {
        let Some(ed) = slot else { return };
        let (Some(sd), Some(st)) = (parse_date(&ed.start_date), parse_time_str(&ed.start_time))
        else {
            return;
        };
        let start = sd.and_time(st);
        let end = parse_date(&ed.end_date)
            .and_then(|d| parse_time_str(&ed.end_time).map(|t| d.and_time(t)))
            .unwrap_or_else(|| start + Duration::hours(1));
        let len = (end - start).max(Duration::minutes(15));
        let next_s = start + Duration::minutes(delta_mins);
        let next_e = next_s + len;
        ed.start_date = format_date(next_s);
        ed.start_time = format_time(next_s);
        ed.end_date = format_date(next_e);
        ed.end_time = format_time(next_e);
        ed.error = None;
    });
}

fn shift_end_minutes(delta_mins: i64) {
    super::ui().editor.update(|slot| {
        let Some(ed) = slot else { return };
        let (Some(d), Some(t)) = (parse_date(&ed.end_date), parse_time_str(&ed.end_time)) else {
            return;
        };
        let next_e = d.and_time(t) + Duration::minutes(delta_mins);
        ed.end_date = format_date(next_e);
        ed.end_time = format_time(next_e);
        ed.error = None;
    });
}

fn on_guest_input_change(value: String) {
    let mut search_gen = 0u64;
    let query = value.trim().to_owned();
    super::ui().editor.update(|slot| {
        let Some(ed) = slot else { return };
        ed.guest_input = value;
        ed.error = None;
        ed.search_gen = ed.search_gen.wrapping_add(1);
        search_gen = ed.search_gen;
        if query.is_empty() {
            ed.suggestions.clear();
        }
    });
    if query.is_empty() {
        return;
    }
    store::spawn_app(async move {
        timer(SEARCH_DELAY).await;
        let still_valid = super::ui()
            .editor
            .with_untracked(|s| s.as_ref().is_some_and(|e| e.search_gen == search_gen));
        if !still_valid {
            return;
        }
        let found = engine::engine()
            .search_contacts(query, SUGGESTIONS)
            .await
            .unwrap_or_default();
        super::ui().editor.update(|slot| {
            let Some(ed) = slot else { return };
            if ed.search_gen != search_gen {
                return;
            }
            let taken = normalized(&ed.guests);
            ed.suggestions = found
                .into_iter()
                .filter(|p| !taken.contains(&p.email.to_lowercase()))
                .collect();
        });
    });
}

fn commit_typed_guests() -> bool {
    let mut ok = true;
    super::ui().editor.update(|slot| {
        let Some(ed) = slot else { return };
        let typed = ed.guest_input.trim().to_owned();
        if typed.is_empty() {
            return;
        }
        if !typed.contains('@')
            && let Some(first) = ed.suggestions.first().map(|p| p.email.clone())
        {
            if !ed.guests.iter().any(|g| g.eq_ignore_ascii_case(&first)) {
                ed.guests.push(first);
            }
            ed.guest_input.clear();
            ed.suggestions.clear();
            ed.error = None;
            return;
        }
        let parts: Vec<&str> = typed
            .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
            .filter(|p| !p.is_empty())
            .collect();
        let mut bad = Vec::new();
        for part in parts {
            if is_email(part) {
                if !ed.guests.iter().any(|g| g.eq_ignore_ascii_case(part)) {
                    ed.guests.push(part.to_owned());
                }
            } else {
                bad.push(part.to_owned());
            }
        }
        ed.guest_input = bad.join(" ");
        ed.suggestions.clear();
        if let Some(first_bad) = bad.first() {
            ed.error = Some(format!("\"{first_bad}\" is not an email address."));
            ok = false;
        } else {
            ed.error = None;
        }
    });
    ok
}

fn add_guest_email(email: String) {
    super::ui().editor.update(|slot| {
        let Some(ed) = slot else { return };
        if !ed.guests.iter().any(|g| g.eq_ignore_ascii_case(&email)) {
            ed.guests.push(email);
        }
        ed.guest_input.clear();
        ed.suggestions.clear();
        ed.error = None;
    });
}

fn remove_guest_email(email: &str) {
    super::ui().editor.update(|slot| {
        if let Some(ed) = slot {
            ed.guests.retain(|g| !g.eq_ignore_ascii_case(email));
        }
    });
}

fn submit_editor() {
    if !commit_typed_guests() {
        return;
    }
    let Some(ed) = super::ui().editor.get_untracked() else {
        return;
    };
    if ed.saving {
        return;
    }
    if ed.title.trim().is_empty() {
        set_editor_error("Give the event a title.");
        return;
    }
    let Some(sd) = parse_date(&ed.start_date) else {
        set_editor_error("Start date must be YYYY-MM-DD.");
        return;
    };
    let Some(edate) = parse_date(&ed.end_date) else {
        set_editor_error("End date must be YYYY-MM-DD.");
        return;
    };
    let (start_dt, end_dt) = if ed.all_day {
        if edate < sd {
            set_editor_error("The event ends before it starts.");
            return;
        }
        let nine = NaiveTime::from_hms_opt(9, 0, 0).expect("time");
        let ten = NaiveTime::from_hms_opt(10, 0, 0).expect("time");
        (sd.and_time(nine), edate.and_time(ten))
    } else {
        let Some(st) = parse_time_str(&ed.start_time) else {
            set_editor_error("Start time must be HH:MM (24h or AM/PM).");
            return;
        };
        let Some(et) = parse_time_str(&ed.end_time) else {
            set_editor_error("End time must be HH:MM (24h or AM/PM).");
            return;
        };
        let s = sd.and_time(st);
        let e = edate.and_time(et);
        if e <= s {
            set_editor_error("The event ends before it starts.");
            return;
        }
        (s, e)
    };

    let form = FormSnapshot {
        title: ed.title.clone(),
        location: ed.location.clone(),
        notes: ed.notes.clone(),
        all_day: ed.all_day,
        start: start_dt,
        end: end_dt,
        guests: ed.guests.clone(),
    };

    let draft = build_draft(&form, ed.editing.as_ref().zip(ed.initial.as_ref()));
    if ed.editing.is_some() && is_empty_draft(&draft) {
        super::ui().editor.set(None);
        return;
    }

    super::ui().editor.update(|slot| {
        if let Some(x) = slot {
            x.saving = true;
            x.error = None;
        }
    });

    match ed.editing {
        Some(item) => {
            store::update_calendar_event(item.account, item.calendar, item.id, draft, |res| {
                match res {
                    Ok(_) => super::ui().editor.set(None),
                    Err(err) => super::ui().editor.update(|slot| {
                        if let Some(x) = slot {
                            x.saving = false;
                            x.error = Some(err);
                        }
                    }),
                }
            });
        }
        None => {
            let Some(choice) = ed.choices.get(ed.chosen_index).cloned() else {
                set_editor_error("Select a calendar.");
                return;
            };
            store::create_calendar_event(choice.account, choice.calendar, draft, |res| {
                match res {
                    Ok(_) => super::ui().editor.set(None),
                    Err(err) => super::ui().editor.update(|slot| {
                        if let Some(x) = slot {
                            x.saving = false;
                            x.error = Some(err);
                        }
                    }),
                }
            });
        }
    }
}

fn set_editor_error(msg: &str) {
    let msg = msg.to_owned();
    super::ui().editor.update(|slot| {
        if let Some(ed) = slot {
            ed.saving = false;
            ed.error = Some(msg);
        }
    });
}

/// Modal overlay for creating or editing a calendar event.
/// Mounted once per open session so typing in text fields never unmounts/refocuses inputs.
pub fn event_editor_overlay() -> impl IntoElement {
    let st = super::ui();
    let session_sig = computed(move || st.editor.with(|s| s.as_ref().map(|e| e.session)));

    dynamic(move || {
        let _session = session_sig.get()?;
        let initial = st.editor.get_untracked()?;
        let is_edit = initial.editing.is_some();
        let heading = if is_edit { "Edit event" } else { "New event" };
        let notes_cut = initial.editing.as_ref().is_some_and(|e| e.notes_cut);
        let is_series = initial.editing.as_ref().is_some_and(|e| e.series.is_some());
        let tz = initial.time_zone.clone();
        let edit_cal_label = initial.editing.as_ref().map(|e| {
            let n = e.calendar_name.clone().unwrap_or_else(|| e.calendar.clone());
            if n == e.account {
                n
            } else {
                format!("{n} · {}", e.account)
            }
        });

        // `mod+enter` saves the event from anywhere inside the editor (matching GPUI
        // `calendar/editor.rs`).
        on_key_with(
            "mod+enter",
            KeyOptions {
                when: When::Always,
                ..Default::default()
            },
            |_| submit_editor(),
        );

        Some(
            overlay()
                .inset_0()
                .on_cancel(move || st.editor.set(None))
                .child(
                    view()
                        .flex_1()
                        .bg(Colors::scrim())
                        .items_center()
                        .justify_center()
                        .pt(move || px(24.0 + safe_area().top.0))
                        .pb(move || px(24.0 + safe_area().bottom.0.max(keyboard_height().0)))
                        .pl(move || px(16.0 + safe_area().left.0))
                        .pr(move || px(16.0 + safe_area().right.0))
                        .test_id("calendar-editor-modal")
                        .child(
                            view()
                                .w(px(560.0))
                                .max_w(relative(0.94))
                                .h(px(620.0))
                                .max_h(relative(0.90))
                                .rounded(px(16.0))
                                .bg(Colors::background())
                                .border_1()
                                .border_color(Colors::border())
                                .shadow(popover_shadow())
                                .overflow_hidden()
                                // Header
                                .child(
                                    view()
                                        .h(px(48.0))
                                        .px(px(16.0))
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .border_b_1()
                                        .border_color(Colors::line())
                                        .child(
                                            view()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(8.0))
                                                .child(icon(icons::CALENDAR, 16.0, Colors::accent()))
                                                .child(
                                                    text(heading)
                                                        .text_size(px(14.5))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(Colors::text()),
                                                ),
                                        )
                                        .child(icon_button(
                                            icons::CLOSE,
                                            16.0,
                                            Colors::glyph(),
                                            "Cancel",
                                            move || st.editor.set(None),
                                        )),
                                )
                                // Scrollable form fields
                                .child(
                                    scroll().flex_1().child(
                                        view()
                                            .p(px(16.0))
                                            .gap(px(11.0))
                                            // Title
                                            .child(form_row(
                                                "Title",
                                                input()
                                                    .flex_1()
                                                    .h(px(32.0))
                                                    .px(px(10.0))
                                                    .rounded(px(8.0))
                                                    .bg(Colors::fill())
                                                    .border_1()
                                                    .border_color(Colors::line())
                                                    .text_size(px(13.5))
                                                    .text_color(Colors::text())
                                                    .placeholder_color(Colors::placeholder_hsla)
                                                    .placeholder("Event title")
                                                    .value(move || {
                                                        st.editor.with(|s| {
                                                            s.as_ref()
                                                                .map(|x| x.title.clone())
                                                                .unwrap_or_default()
                                                        })
                                                    })
                                                    .on_change(move |v: &str| {
                                                        st.editor.update(|s| {
                                                            if let Some(x) = s {
                                                                x.title = v.to_owned();
                                                                x.error = None;
                                                            }
                                                        })
                                                    })
                                                    .test_id("event-editor-title"),
                                            ))
                                            // Calendar picker (reactive selection) or fixed label on edit
                                            .child(form_row(
                                                "Calendar",
                                                if let Some(lbl) = edit_cal_label {
                                                    text(lbl)
                                                        .text_size(px(13.0))
                                                        .text_color(Colors::muted())
                                                        .into_element()
                                                } else {
                                                    let chosen_sig = computed(move || {
                                                        st.editor.with(|s| {
                                                            s.as_ref().map(|x| x.chosen_index).unwrap_or(0)
                                                        })
                                                    });
                                                    let choices = initial.choices.clone();
                                                    view()
                                                        .flex_row()
                                                        .flex_wrap()
                                                        .gap(px(6.0))
                                                        .child(dynamic(move || {
                                                            let chosen_idx = chosen_sig.get();
                                                            choices
                                                                .iter()
                                                                .cloned()
                                                                .enumerate()
                                                                .map(|(idx, ch)| {
                                                                    let selected = idx == chosen_idx;
                                                                    let dot = hex_color(ch.color.as_deref());
                                                                    view()
                                                                        .h(px(28.0))
                                                                        .px(px(9.0))
                                                                        .rounded(px(8.0))
                                                                        .bg(if selected {
                                                                            Colors::selection()
                                                                        } else {
                                                                            Colors::fill()
                                                                        })
                                                                        .border_1()
                                                                        .border_color(if selected {
                                                                            Colors::selected_rim()
                                                                        } else {
                                                                            Colors::line()
                                                                        })
                                                                        .flex_row()
                                                                        .items_center()
                                                                        .gap(px(6.0))
                                                                        .cursor(Cursor::Pointer)
                                                                        .on_press(move || {
                                                                            st.editor.update(|s| {
                                                                                if let Some(x) = s {
                                                                                    x.chosen_index = idx;
                                                                                }
                                                                            })
                                                                        })
                                                                        .child(
                                                                            view()
                                                                                .w(px(8.0))
                                                                                .h(px(8.0))
                                                                                .rounded_full()
                                                                                .bg(dot),
                                                                        )
                                                                        .child(
                                                                            text(ch.label)
                                                                                .text_size(px(12.0))
                                                                                .font_weight(if selected {
                                                                                    FontWeight::SEMIBOLD
                                                                                } else {
                                                                                    FontWeight::MEDIUM
                                                                                })
                                                                                .text_color(Colors::text()),
                                                                        )
                                                                        .into_element()
                                                                })
                                                                .collect::<Vec<_>>()
                                                        }))
                                                        .into_element()
                                                },
                                            ))
                                            // All-day toggle + timezone
                                            .child(form_row("All day", {
                                                let all_day_sig = computed(move || {
                                                    st.editor.with(|s| s.as_ref().is_some_and(|x| x.all_day))
                                                });
                                                view()
                                                    .flex_row()
                                                    .items_center()
                                                    .justify_between()
                                                    .child(
                                                        view()
                                                            .flex_row()
                                                            .items_center()
                                                            .gap(px(7.0))
                                                            .cursor(Cursor::Pointer)
                                                            .test_id("event-editor-all-day")
                                                            .on_press(move || {
                                                                st.editor.update(|s| {
                                                                    if let Some(x) = s {
                                                                        x.all_day = !x.all_day;
                                                                        x.error = None;
                                                                    }
                                                                })
                                                            })
                                                            .child(dynamic(move || {
                                                                let checked = all_day_sig.get();
                                                                view()
                                                                    .w(px(16.0))
                                                                    .h(px(16.0))
                                                                    .rounded(px(4.0))
                                                                    .border_1()
                                                                    .border_color(if checked {
                                                                        Colors::accent()
                                                                    } else {
                                                                        Colors::border()
                                                                    })
                                                                    .when(checked, |v| {
                                                                        v.bg(Colors::accent())
                                                                            .items_center()
                                                                            .justify_center()
                                                                            .child(icon(
                                                                                icons::CHECK,
                                                                                12.0,
                                                                                Colors::on_accent(),
                                                                            ))
                                                                    })
                                                                    .into_element()
                                                            }))
                                                            .child(
                                                                text("All-day event")
                                                                    .text_size(px(12.5))
                                                                    .text_color(Colors::text()),
                                                            ),
                                                    )
                                                    .when(!tz.is_empty(), |v| {
                                                        v.child(
                                                            text(tz)
                                                                .text_size(px(11.0))
                                                                .text_color(Colors::muted()),
                                                        )
                                                    })
                                            }))
                                            // Start Date & Time
                                            .child(form_row("Starts", {
                                                let all_day_sig = computed(move || {
                                                    st.editor.with(|s| s.as_ref().is_some_and(|x| x.all_day))
                                                });
                                                view()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(6.0))
                                                    .child(mini_step("-1d", move || shift_start_days(-1)))
                                                    .child(
                                                        input()
                                                            .w(px(116.0))
                                                            .h(px(30.0))
                                                            .px(px(8.0))
                                                            .rounded(px(7.0))
                                                            .bg(Colors::fill())
                                                            .border_1()
                                                            .border_color(Colors::line())
                                                            .text_size(px(12.5))
                                                            .text_color(Colors::text())
                                                            .value(move || {
                                                                st.editor.with(|s| {
                                                                    s.as_ref()
                                                                        .map(|x| x.start_date.clone())
                                                                        .unwrap_or_default()
                                                                })
                                                            })
                                                            .on_change(move |v: &str| {
                                                                st.editor.update(|s| {
                                                                    if let Some(x) = s {
                                                                        x.start_date = v.to_owned();
                                                                        x.error = None;
                                                                    }
                                                                })
                                                            })
                                                            .test_id("event-editor-start-date"),
                                                    )
                                                    .child(mini_step("+1d", move || shift_start_days(1)))
                                                    .child(dynamic(move || {
                                                        (!all_day_sig.get()).then(|| {
                                                            view()
                                                                .flex_row()
                                                                .items_center()
                                                                .gap(px(6.0))
                                                                .child(
                                                                    input()
                                                                        .w(px(78.0))
                                                                        .h(px(30.0))
                                                                        .px(px(8.0))
                                                                        .rounded(px(7.0))
                                                                        .bg(Colors::fill())
                                                                        .border_1()
                                                                        .border_color(Colors::line())
                                                                        .text_size(px(12.5))
                                                                        .text_color(Colors::text())
                                                                        .value(move || {
                                                                            st.editor.with(|s| {
                                                                                s.as_ref()
                                                                                    .map(|x| x.start_time.clone())
                                                                                    .unwrap_or_default()
                                                                            })
                                                                        })
                                                                        .on_change(move |v: &str| {
                                                                            st.editor.update(|s| {
                                                                                if let Some(x) = s {
                                                                                    x.start_time = v.to_owned();
                                                                                    x.error = None;
                                                                                }
                                                                            })
                                                                        })
                                                                        .test_id("event-editor-start-time"),
                                                                )
                                                                .child(mini_step("-30m", move || {
                                                                    shift_start_minutes(-30)
                                                                }))
                                                                .child(mini_step("+30m", move || {
                                                                    shift_start_minutes(30)
                                                                }))
                                                                .into_element()
                                                        })
                                                    }))
                                            }))
                                            // End Date & Time
                                            .child(form_row("Ends", {
                                                let all_day_sig = computed(move || {
                                                    st.editor.with(|s| s.as_ref().is_some_and(|x| x.all_day))
                                                });
                                                view()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(6.0))
                                                    .child(
                                                        input()
                                                            .w(px(116.0))
                                                            .h(px(30.0))
                                                            .px(px(8.0))
                                                            .rounded(px(7.0))
                                                            .bg(Colors::fill())
                                                            .border_1()
                                                            .border_color(Colors::line())
                                                            .text_size(px(12.5))
                                                            .text_color(Colors::text())
                                                            .value(move || {
                                                                st.editor.with(|s| {
                                                                    s.as_ref()
                                                                        .map(|x| x.end_date.clone())
                                                                        .unwrap_or_default()
                                                                })
                                                            })
                                                            .on_change(move |v: &str| {
                                                                st.editor.update(|s| {
                                                                    if let Some(x) = s {
                                                                        x.end_date = v.to_owned();
                                                                        x.error = None;
                                                                    }
                                                                })
                                                            })
                                                            .test_id("event-editor-end-date"),
                                                    )
                                                    .child(dynamic(move || {
                                                        (!all_day_sig.get()).then(|| {
                                                            view()
                                                                .flex_row()
                                                                .items_center()
                                                                .gap(px(6.0))
                                                                .child(
                                                                    input()
                                                                        .w(px(78.0))
                                                                        .h(px(30.0))
                                                                        .px(px(8.0))
                                                                        .rounded(px(7.0))
                                                                        .bg(Colors::fill())
                                                                        .border_1()
                                                                        .border_color(Colors::line())
                                                                        .text_size(px(12.5))
                                                                        .text_color(Colors::text())
                                                                        .value(move || {
                                                                            st.editor.with(|s| {
                                                                                s.as_ref()
                                                                                    .map(|x| x.end_time.clone())
                                                                                    .unwrap_or_default()
                                                                            })
                                                                        })
                                                                        .on_change(move |v: &str| {
                                                                            st.editor.update(|s| {
                                                                                if let Some(x) = s {
                                                                                    x.end_time = v.to_owned();
                                                                                    x.error = None;
                                                                                }
                                                                            })
                                                                        })
                                                                        .test_id("event-editor-end-time"),
                                                                )
                                                                .child(mini_step("-30m", move || {
                                                                    shift_end_minutes(-30)
                                                                }))
                                                                .child(mini_step("+30m", move || {
                                                                    shift_end_minutes(30)
                                                                }))
                                                                .into_element()
                                                        })
                                                    }))
                                            }))
                                            // Location
                                            .child(form_row(
                                                "Location",
                                                input()
                                                    .flex_1()
                                                    .h(px(30.0))
                                                    .px(px(10.0))
                                                    .rounded(px(8.0))
                                                    .bg(Colors::fill())
                                                    .border_1()
                                                    .border_color(Colors::line())
                                                    .text_size(px(13.0))
                                                    .text_color(Colors::text())
                                                    .placeholder_color(Colors::placeholder_hsla)
                                                    .placeholder("Add a place or a link")
                                                    .value(move || {
                                                        st.editor.with(|s| {
                                                            s.as_ref()
                                                                .map(|x| x.location.clone())
                                                                .unwrap_or_default()
                                                        })
                                                    })
                                                    .on_change(move |v: &str| {
                                                        st.editor.update(|s| {
                                                            if let Some(x) = s {
                                                                x.location = v.to_owned();
                                                            }
                                                        })
                                                    })
                                                    .test_id("event-editor-location"),
                                            ))
                                            // Guests + contact suggestions
                                            .child(form_row("Guests", {
                                                let guests_sig = computed(move || {
                                                    st.editor.with(|s| {
                                                        s.as_ref().map(|x| x.guests.clone()).unwrap_or_default()
                                                    })
                                                });
                                                let sugg_sig = computed(move || {
                                                    st.editor.with(|s| {
                                                        s.as_ref()
                                                            .map(|x| x.suggestions.clone())
                                                            .unwrap_or_default()
                                                    })
                                                });
                                                view()
                                                    .gap(px(6.0))
                                                    .child(dynamic(move || {
                                                        let guests = guests_sig.get();
                                                        (!guests.is_empty()).then(|| {
                                                            view()
                                                                .flex_row()
                                                                .flex_wrap()
                                                                .gap(px(5.0))
                                                                .child(guests.into_iter().map(|g| {
                                                                    let g_rm = g.clone();
                                                                    view()
                                                                        .h(px(24.0))
                                                                        .px(px(8.0))
                                                                        .rounded(px(12.0))
                                                                        .bg(Colors::chip())
                                                                        .flex_row()
                                                                        .items_center()
                                                                        .gap(px(5.0))
                                                                        .child(
                                                                            text(g)
                                                                                .text_size(px(11.5))
                                                                                .text_color(Colors::text()),
                                                                        )
                                                                        .child(
                                                                            view()
                                                                                .cursor(Cursor::Pointer)
                                                                                .on_press(move || {
                                                                                    remove_guest_email(&g_rm)
                                                                                })
                                                                                .child(icon(
                                                                                    icons::CLOSE,
                                                                                    11.0,
                                                                                    Colors::muted(),
                                                                                )),
                                                                        )
                                                                }))
                                                                .into_element()
                                                        })
                                                    }))
                                                    .child(
                                                        view()
                                                            .flex_row()
                                                            .items_center()
                                                            .gap(px(6.0))
                                                            .child(
                                                                input()
                                                                    .flex_1()
                                                                    .h(px(30.0))
                                                                    .px(px(10.0))
                                                                    .rounded(px(8.0))
                                                                    .bg(Colors::fill())
                                                                    .border_1()
                                                                    .border_color(Colors::line())
                                                                    .text_size(px(12.5))
                                                                    .text_color(Colors::text())
                                                                    .placeholder_color(
                                                                        Colors::placeholder_hsla,
                                                                    )
                                                                    .placeholder("Name or email address")
                                                                    .value(move || {
                                                                        st.editor.with(|s| {
                                                                            s.as_ref()
                                                                                .map(|x| x.guest_input.clone())
                                                                                .unwrap_or_default()
                                                                        })
                                                                    })
                                                                    .on_change(move |v: &str| {
                                                                        on_guest_input_change(v.to_owned())
                                                                    })
                                                                    .on_submit(move |_: &str| {
                                                                        let _ = commit_typed_guests();
                                                                    })
                                                                    .test_id("event-editor-guest"),
                                                            )
                                                            .child(pill_button(
                                                                None,
                                                                "Add",
                                                                false,
                                                                move || {
                                                                    let _ = commit_typed_guests();
                                                                },
                                                            )),
                                                    )
                                                    .child(dynamic(move || {
                                                        let suggestions = sugg_sig.get();
                                                        (!suggestions.is_empty()).then(|| {
                                                            view()
                                                                .rounded(px(8.0))
                                                                .bg(Colors::card())
                                                                .border_1()
                                                                .border_color(Colors::line())
                                                                .p(px(4.0))
                                                                .gap(px(2.0))
                                                                .child(suggestions.into_iter().map(
                                                                    |person| {
                                                                        let em = person.email.clone();
                                                                        let disp = person
                                                                            .name
                                                                            .filter(|n| !n.is_empty())
                                                                            .map(|n| format!("{n} · {}", person.email))
                                                                            .unwrap_or_else(|| person.email.clone());
                                                                        view()
                                                                            .px(px(8.0))
                                                                            .py(px(5.0))
                                                                            .rounded(px(6.0))
                                                                            .cursor(Cursor::Pointer)
                                                                            .hover(|h| h.bg(Colors::hover()))
                                                                            .on_press(move || {
                                                                                add_guest_email(em.clone())
                                                                            })
                                                                            .child(
                                                                                text(disp)
                                                                                    .text_size(px(12.0))
                                                                                    .text_color(Colors::text())
                                                                                    .number_of_lines(1),
                                                                            )
                                                                    },
                                                                ))
                                                                .into_element()
                                                        })
                                                    }))
                                            }))
                                            // Notes
                                            .child(form_row(
                                                "Notes",
                                                if notes_cut {
                                                    view()
                                                        .p(px(10.0))
                                                        .rounded(px(8.0))
                                                        .bg(Colors::fill())
                                                        .child(
                                                            text("This event's description was shortened here; edit it in your web calendar to avoid truncating it.")
                                                                .text_size(px(12.0))
                                                                .text_color(Colors::muted()),
                                                        )
                                                        .into_element()
                                                } else {
                                                    input()
                                                        .multiline(true)
                                                        .h(px(96.0))
                                                        .p(px(9.0))
                                                        .rounded(px(8.0))
                                                        .bg(Colors::fill())
                                                        .border_1()
                                                        .border_color(Colors::line())
                                                        .text_size(px(12.5))
                                                        .text_color(Colors::text())
                                                        .placeholder_color(Colors::placeholder_hsla)
                                                        .placeholder("Add a description")
                                                        .value(move || {
                                                            st.editor.with(|s| {
                                                                s.as_ref()
                                                                    .map(|x| x.notes.clone())
                                                                    .unwrap_or_default()
                                                            })
                                                        })
                                                        .on_change(move |v: &str| {
                                                            st.editor.update(|s| {
                                                                if let Some(x) = s {
                                                                    x.notes = v.to_owned();
                                                                }
                                                            })
                                                        })
                                                        .test_id("event-editor-notes")
                                                        .into_element()
                                                },
                                            ))
                                            .when(is_series, |v| {
                                                v.child(tag_chip(
                                                    "Changes apply to this occurrence only",
                                                    Colors::chip(),
                                                    Colors::muted(),
                                                ))
                                            })
                                            .child(dynamic(move || {
                                                let err = st.editor.with(|s| s.as_ref().and_then(|x| x.error.clone()));
                                                err.map(|e| {
                                                    view()
                                                        .px(px(10.0))
                                                        .py(px(7.0))
                                                        .rounded(px(8.0))
                                                        .bg(Colors::danger_fill())
                                                        .child(
                                                            text(e)
                                                                .text_size(px(12.0))
                                                                .text_color(Colors::danger()),
                                                        )
                                                        .into_element()
                                                })
                                            })),
                                    ),
                                )
                                // Footer
                                .child(
                                    view()
                                        .h(px(52.0))
                                        .px(px(16.0))
                                        .border_t_1()
                                        .border_color(Colors::line())
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            pill_button(None, "Cancel", false, move || {
                                                st.editor.set(None)
                                            })
                                            .test_id("event-editor-cancel"),
                                        )
                                        .child(
                                            view()
                                                .h(px(30.0))
                                                .px(px(14.0))
                                                .rounded(px(9.0))
                                                .bg(Colors::accent())
                                                .items_center()
                                                .justify_center()
                                                .cursor(Cursor::Pointer)
                                                .role(AccessibilityRole::Button)
                                                .test_id("event-editor-save")
                                                .hover(|h| h.opacity(0.92))
                                                .on_press(submit_editor)
                                                .child(
                                                    text(move || {
                                                        let saving = st
                                                            .editor
                                                            .with(|s| s.as_ref().is_some_and(|x| x.saving));
                                                        if saving {
                                                            "Saving…"
                                                        } else if is_edit {
                                                            "Save"
                                                        } else {
                                                            "Create"
                                                        }
                                                    })
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(Colors::on_accent()),
                                                ),
                                        ),
                                ),
                        ),
                ),
        )
    })
}

/// Confirmation dialog for deleting an editable event (`calendar_delete`).
pub fn delete_confirm_overlay() -> impl IntoElement {
    let st = super::ui();

    dynamic(move || {
        let item = st.confirm_delete.get()?;
        let others = model::others(&item);
        let note = if !others.is_empty() {
            let count = others.len();
            if item.series.is_some() {
                format!(
                    "Only this occurrence will be deleted. {} guest{} will be notified.",
                    count,
                    if count == 1 { "" } else { "s" }
                )
            } else {
                format!(
                    "{} guest{} will be notified that this event was cancelled.",
                    count,
                    if count == 1 { "" } else { "s" }
                )
            }
        } else if item.series.is_some() {
            "Only this occurrence of the recurring event will be deleted.".to_owned()
        } else {
            "This event will be permanently removed from your calendar.".to_owned()
        };

        let acc = item.account.clone();
        let cal = item.calendar.clone();
        let id = item.id.clone();
        let title = item.title.clone();

        Some(
            overlay()
                .inset_0()
                .on_cancel(move || st.confirm_delete.set(None))
                .child(
                    view()
                        .flex_1()
                        .bg(Colors::scrim())
                        .items_center()
                        .justify_center()
                        .pt(move || px(24.0 + safe_area().top.0))
                        .pb(move || px(24.0 + safe_area().bottom.0.max(keyboard_height().0)))
                        .pl(move || px(16.0 + safe_area().left.0))
                        .pr(move || px(16.0 + safe_area().right.0))
                        .test_id("calendar-delete-modal")
                        .child(
                            view()
                                .w(px(400.0))
                                .max_w(relative(0.9))
                                .p(px(18.0))
                                .rounded(px(15.0))
                                .bg(Colors::background())
                                .border_1()
                                .border_color(Colors::border())
                                .shadow(popover_shadow())
                                .gap(px(12.0))
                                .child(
                                    text(format!("Delete \"{}\"?", item.title))
                                        .text_size(px(15.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(Colors::text()),
                                )
                                .child(
                                    text(note)
                                        .text_size(px(13.0))
                                        .text_color(Colors::muted()),
                                )
                                .child(
                                    view()
                                        .pt(px(4.0))
                                        .flex_row()
                                        .justify_end()
                                        .gap(px(8.0))
                                        .child(
                                            pill_button(None, "Cancel", false, move || {
                                                st.confirm_delete.set(None)
                                            })
                                            .test_id("event-delete-cancel"),
                                        )
                                        .child(
                                            view()
                                                .h(px(30.0))
                                                .px(px(13.0))
                                                .rounded(px(9.0))
                                                .bg(Colors::danger())
                                                .items_center()
                                                .justify_center()
                                                .cursor(Cursor::Pointer)
                                                .test_id("event-delete-confirm")
                                                .on_press(move || {
                                                    st.confirm_delete.set(None);
                                                    st.page_open.set(false);
                                                    st.week_popover_event.set(None);
                                                    store::delete_calendar_event(
                                                        acc.clone(),
                                                        cal.clone(),
                                                        id.clone(),
                                                        title.clone(),
                                                        |_| {},
                                                    );
                                                })
                                                .child(
                                                    text("Delete")
                                                        .text_size(px(12.5))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(Colors::on_accent()),
                                                ),
                                        ),
                                ),
                        ),
                ),
        )
    })
}

fn form_row(label: &'static str, field: impl IntoElement) -> View {
    view()
        .flex_row()
        .items_start()
        .gap(px(10.0))
        .child(
            view().w(px(68.0)).flex_shrink_0().pt(px(6.0)).items_end().child(
                text(label)
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(Colors::muted()),
            ),
        )
        .child(view().flex_1().min_w(px(0.0)).child(field))
}

fn mini_step(label: &'static str, on_press: impl Fn() + 'static) -> View {
    view()
        .h(px(26.0))
        .px(px(6.0))
        .rounded(px(6.0))
        .bg(Colors::chip())
        .items_center()
        .justify_center()
        .cursor(Cursor::Pointer)
        .hover(|h| h.bg(Colors::hover()))
        .on_press(on_press)
        .child(
            text(label)
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(Colors::muted()),
        )
}
