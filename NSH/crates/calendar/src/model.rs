//! Calendar model, time formatting, agenda grouping, Up Next, RSVP state, and Day/Week overlap
//! layout math — aligned 1:1 with `GPUI/src/calendar/model.rs`.

use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Datelike, Days, Duration, Local, NaiveDate, TimeZone, Timelike};
use mailstream::{CalendarAccount, CalendarItem, CalendarPerson};
use nsh_core::prelude::AdaptiveColor;

use mailstream_nsh_core::design::{avatar_color, hex_color};

/// How long before a meeting the Up Next card offers to join it.
pub const UP_NEXT_LEAD: Duration = Duration::minutes(30);

/// Minutes in a day by the clock.
pub const DAY_MINUTES: i64 = 24 * 60;

/// The shortest an event is drawn on the timeline, so a short one still fits its title.
pub const MIN_EVENT_MINUTES: i64 = 20;

/// Days ahead the agenda displays from today.
pub const DAYS: i64 = 60;

/// Days back fetched alongside for Day/Week navigation.
pub const PAST_DAYS: i64 = 7;

/// Unique key for an event across accounts and calendars.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct EventKey {
    pub account: String,
    pub calendar: String,
    pub id: String,
}

impl EventKey {
    pub fn from_item(item: &CalendarItem) -> Self {
        Self {
            account: item.account.clone(),
            calendar: item.calendar.clone(),
            id: item.id.clone(),
        }
    }
}

/// An event with local start/end timestamps resolved for layout and display.
#[derive(Clone, Debug)]
pub struct Event {
    pub item: CalendarItem,
    pub key: EventKey,
    pub start: DateTime<Local>,
    pub end: DateTime<Local>,
}

impl Event {
    pub fn new(item: CalendarItem) -> Option<Self> {
        let days = (item.start_day.as_deref(), item.end_day.as_deref());
        let (start, end) = match days {
            (Some(first), Some(after)) if item.all_day => {
                (midnight(first.parse().ok()?), midnight(after.parse().ok()?))
            }
            _ => (parse_time(&item.start)?, parse_time(&item.end)?),
        };
        let key = EventKey::from_item(&item);
        Some(Self {
            item,
            key,
            start,
            end,
        })
    }

    /// The last day it covers: ending at midnight, the day before; a moment-long one, its own.
    pub fn last_day(&self) -> NaiveDate {
        if self.end > self.start {
            (self.end - Duration::microseconds(1)).date_naive()
        } else {
            self.start.date_naive()
        }
    }

    pub fn declined(&self) -> bool {
        self.item.response.as_deref() == Some("declined")
    }

    /// Goes in the all-day row above the hours: all-day events and those lasting 24h or more.
    pub fn in_all_day_row(&self) -> bool {
        self.item.all_day || self.end - self.start >= Duration::hours(24)
    }
}

fn parse_time(time: &str) -> Option<DateTime<Local>> {
    DateTime::parse_from_rfc3339(time)
        .ok()
        .map(|time| time.with_timezone(&Local))
}

/// `day`'s local midnight.
pub fn midnight(day: NaiveDate) -> DateTime<Local> {
    let start = day.and_hms_opt(0, 0, 0).expect("midnight exists");
    Local
        .from_local_datetime(&start)
        .earliest()
        .unwrap_or_else(|| Local.from_utc_datetime(&start))
}

/// The day after `day`.
pub fn next_day(day: NaiveDate) -> NaiveDate {
    day + Days::new(1)
}

/// Shift `day` by signed `days`.
pub fn shift_day(day: NaiveDate, days: i64) -> NaiveDate {
    if days >= 0 {
        day + Days::new(days as u64)
    } else {
        day - Days::new(days.unsigned_abs())
    }
}

/// The Sunday starting the week that `day` belongs to.
pub fn week_of(day: NaiveDate) -> NaiveDate {
    day - Days::new(u64::from(day.weekday().num_days_from_sunday()))
}

/// Seven consecutive days starting from `start`.
pub fn week_days(start: NaiveDate) -> [NaiveDate; 7] {
    std::array::from_fn(|i| start + Days::new(i as u64))
}

/// Groups events by day from `from` onward; all-day events first per day, then by start time.
pub fn agenda_days(events: &[Event], from: NaiveDate) -> Vec<(NaiveDate, Vec<usize>)> {
    let mut by_day: BTreeMap<NaiveDate, Vec<usize>> = BTreeMap::new();
    for (index, event) in events.iter().enumerate() {
        let last = event.last_day();
        let mut day = event.start.date_naive().max(from);
        while day <= last {
            by_day.entry(day).or_default().push(index);
            day = next_day(day);
        }
    }
    by_day
        .into_iter()
        .map(|(day, mut indices)| {
            indices.sort_by(|&a, &b| {
                let (a, b) = (&events[a], &events[b]);
                b.item
                    .all_day
                    .cmp(&a.item.all_day)
                    .then(a.start.cmp(&b.start))
            });
            (day, indices)
        })
        .collect()
}

/// Flattened navigation order for ↑/↓ stepping (deduplicating multi-day events on first appearance).
pub fn in_order(days: &[(NaiveDate, Vec<usize>)]) -> Vec<(usize, NaiveDate)> {
    let mut seen = HashSet::new();
    days.iter()
        .flat_map(|(day, indices)| indices.iter().map(move |&index| (index, *day)))
        .filter(|(index, _)| seen.insert(*index))
        .collect()
}

/// Returns the event index `step` (+1 / -1) from `opened` in `order`.
pub fn stepped(
    order: &[usize],
    events: &[Event],
    opened: Option<&EventKey>,
    step: isize,
) -> Option<usize> {
    if order.is_empty() {
        return None;
    }
    let at = opened.and_then(|key| order.iter().position(|&index| &events[index].key == key));
    let target = match at {
        None => {
            if step > 0 {
                0
            } else {
                order.len() - 1
            }
        }
        Some(at) => (at as isize + step).clamp(0, order.len() as isize - 1) as usize,
    };
    Some(order[target])
}

/// Agenda day section title: `Today · Tuesday, December 8`, `Tomorrow · ...`, etc.
pub fn agenda_title(day: NaiveDate, today: NaiveDate) -> String {
    let date = day.format("%A, %B %-d");
    if day == today {
        format!("Today · {date}")
    } else if day == next_day(today) {
        format!("Tomorrow · {date}")
    } else if day.year() == today.year() {
        date.to_string()
    } else {
        day.format("%A, %B %-d, %Y").to_string()
    }
}

/// Agenda day summary: `4 events · 3h 30m`.
pub fn day_summary(events: &[Event], indices: &[usize], day: NaiveDate) -> String {
    let count = if indices.len() == 1 {
        "1 event".to_owned()
    } else {
        format!("{} events", indices.len())
    };
    let booked = booked_minutes(events, &layout_day(events, indices.iter().copied(), day));
    if booked > 0 {
        format!("{count} · {}", short_duration(booked))
    } else {
        count
    }
}

/// A timed event placed on a day's 24-hour grid with parallel overlap column info.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub event: usize,
    pub top: i64,
    pub bottom: i64,
    pub column: usize,
    pub columns: usize,
    pub span: usize,
}

pub fn clock_minutes(time: DateTime<Local>) -> i64 {
    i64::from(time.hour() * 60 + time.minute())
}

/// Greedy column-packing algorithm for overlapping timed events on `day` (identical to GPUI).
pub fn layout_day(
    events: &[Event],
    candidates: impl IntoIterator<Item = usize>,
    day: NaiveDate,
) -> Vec<Placement> {
    let (start, next) = (midnight(day), midnight(next_day(day)));
    let mut pieces: Vec<(usize, i64, i64)> = Vec::new();
    for index in candidates {
        let event = &events[index];
        if event.in_all_day_row() {
            continue;
        }
        let moment = event.end <= event.start;
        let on_day = if moment {
            event.start >= start && event.start < next
        } else {
            event.end > start && event.start < next
        };
        if !on_day {
            continue;
        }
        let top = (if event.start < start {
            0
        } else {
            clock_minutes(event.start)
        })
        .min(DAY_MINUTES - MIN_EVENT_MINUTES);
        let end = if event.end < next {
            clock_minutes(event.end)
        } else {
            DAY_MINUTES
        };
        pieces.push((index, top, end.max(top + MIN_EVENT_MINUTES).min(DAY_MINUTES)));
    }
    pieces.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then(b.2.cmp(&a.2))
            .then_with(|| events[a.0].item.title.cmp(&events[b.0].item.title))
    });

    let mut out = Vec::with_capacity(pieces.len());
    let mut group: Vec<((usize, i64, i64), usize)> = Vec::new();
    let mut column_ends: Vec<i64> = Vec::new();
    let mut group_end = 0;

    let flush = |group: &mut Vec<((usize, i64, i64), usize)>,
                 column_ends: &mut Vec<i64>,
                 out: &mut Vec<Placement>| {
        let columns = column_ends.len();
        for &((event, top, bottom), column) in group.iter() {
            let mut span = 1;
            while column + span < columns
                && !group
                    .iter()
                    .any(|&((_, t, b), c)| c == column + span && t < bottom && b > top)
            {
                span += 1;
            }
            out.push(Placement {
                event,
                top,
                bottom,
                column,
                columns,
                span,
            });
        }
        group.clear();
        column_ends.clear();
    };

    for piece in pieces {
        if !group.is_empty() && piece.1 >= group_end {
            flush(&mut group, &mut column_ends, &mut out);
        }
        let column = match column_ends.iter().position(|&end| end <= piece.1) {
            Some(column) => {
                column_ends[column] = piece.2;
                column
            }
            None => {
                column_ends.push(piece.2);
                column_ends.len() - 1
            }
        };
        group.push((piece, column));
        group_end = if group.len() == 1 {
            piece.2
        } else {
            group_end.max(piece.2)
        };
    }
    if !group.is_empty() {
        flush(&mut group, &mut column_ends, &mut out);
    }
    out
}

/// Total booked minutes on a day (overlaps counted once, declined events excluded).
pub fn booked_minutes(events: &[Event], placements: &[Placement]) -> i64 {
    let mut spans: Vec<(i64, i64)> = placements
        .iter()
        .filter(|p| !events[p.event].declined())
        .map(|p| (p.top, p.bottom))
        .collect();
    spans.sort_unstable();
    let (mut minutes, mut end) = (0, 0);
    for (top, bottom) in spans {
        let from = top.max(end);
        if bottom > from {
            minutes += bottom - from;
        }
        end = end.max(bottom);
    }
    minutes
}

/// Marks committed own-calendar events whose real timestamps overlap.
pub fn day_conflicts(events: &[Event], placements: &[Placement]) -> Vec<bool> {
    let committed = |event: &Event| {
        event.item.own
            && matches!(
                event.item.response.as_deref(),
                None | Some("accepted" | "organizer")
            )
    };
    let mut out = vec![false; placements.len()];
    for (i, a) in placements.iter().enumerate() {
        let first = &events[a.event];
        if a.columns < 2 || !committed(first) {
            continue;
        }
        for (j, b) in placements.iter().enumerate().skip(i + 1) {
            let second = &events[b.event];
            if b.columns < 2 || !committed(second) {
                continue;
            }
            if first.start < second.end && second.start < first.end {
                out[i] = true;
                out[j] = true;
            }
        }
    }
    out
}

/// All-day / multi-day bar placement across day columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AllDayPlacement {
    pub event: usize,
    pub first: usize,
    pub last: usize,
    pub row: usize,
}

/// Packs all-day and ≥24h events into stacked horizontal rows across `days`.
pub fn layout_all_day(
    events: &[Event],
    candidates: impl IntoIterator<Item = usize>,
    days: &[NaiveDate],
) -> (Vec<AllDayPlacement>, usize) {
    let Some(&start) = days.first() else {
        return (Vec::new(), 0);
    };
    let mut placed: Vec<(usize, i64, i64)> = Vec::new();
    for index in candidates {
        let event = &events[index];
        if !event.in_all_day_row() {
            continue;
        }
        let first = (event.start.date_naive() - start).num_days();
        let last = (event.last_day() - start).num_days();
        if last < 0 || first >= days.len() as i64 {
            continue;
        }
        placed.push((index, first.max(0), last.min(days.len() as i64 - 1)));
    }
    placed.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then(b.2.cmp(&a.2))
            .then_with(|| events[a.0].item.title.cmp(&events[b.0].item.title))
    });
    let mut row_ends: Vec<i64> = Vec::new();
    let mut out = Vec::with_capacity(placed.len());
    for (event, first, last) in placed {
        let row = match row_ends.iter().position(|&end| end < first) {
            Some(row) => {
                row_ends[row] = last;
                row
            }
            None => {
                row_ends.push(last);
                row_ends.len() - 1
            }
        };
        out.push(AllDayPlacement {
            event,
            first: first as usize,
            last: last as usize,
            row,
        });
    }
    (out, row_ends.len())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Upcoming,
    Invited,
    Past,
    Declined,
}

pub fn look(event: &Event, now: DateTime<Local>) -> Look {
    if event.declined() {
        Look::Declined
    } else if event.end <= now {
        Look::Past
    } else if event.item.own
        && matches!(
            event.item.response.as_deref(),
            Some("needsAction" | "tentative")
        )
    {
        Look::Invited
    } else {
        Look::Upcoming
    }
}

pub fn time_range(start: DateTime<Local>, end: DateTime<Local>) -> String {
    if (start.hour() < 12) == (end.hour() < 12) {
        format!("{} – {}", start.format("%-I:%M"), clock(end))
    } else {
        format!("{} – {}", clock(start), clock(end))
    }
}

pub fn day_title(day: NaiveDate) -> String {
    day.format("%A, %B %-d, %Y").to_string()
}

pub fn week_title(start: NaiveDate) -> String {
    let end = start + Days::new(6);
    if start.year() != end.year() {
        format!("{} – {}", start.format("%B %-d, %Y"), end.format("%B %-d, %Y"))
    } else if start.month() != end.month() {
        format!("{} – {}", start.format("%B %-d"), end.format("%B %-d, %Y"))
    } else {
        format!("{} – {}, {}", start.format("%B %-d"), end.day(), end.year())
    }
}

pub fn synced_note(from: NaiveDate, until: NaiveDate) -> String {
    let last = until.pred_opt().unwrap_or(until);
    format!(
        "Only {} – {} is synced",
        from.format("%b %-d"),
        last.format("%b %-d")
    )
}

pub fn short_duration(minutes: i64) -> String {
    let (hours, minutes) = (minutes / 60, minutes % 60);
    match (hours, minutes) {
        (0, minutes) => format!("{minutes}m"),
        (hours, 0) => format!("{hours}h"),
        (hours, minutes) => format!("{hours}h {minutes}m"),
    }
}

pub fn clock(time: DateTime<Local>) -> String {
    time.format("%-I:%M %p").to_string()
}

pub fn hour_label(hour: u32) -> String {
    match hour {
        0 => "12 AM".to_owned(),
        1..=11 => format!("{hour} AM"),
        12 => "12 PM".to_owned(),
        h => format!("{} PM", h - 12),
    }
}

pub fn meeting_label(url: &str) -> &'static str {
    let host = url
        .split("://")
        .nth(1)
        .unwrap_or(url)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .to_lowercase();
    if host.contains("zoom.") {
        "Zoom"
    } else if host.contains("teams.") {
        "Teams"
    } else if host.contains("webex.") {
        "Webex"
    } else {
        "Meet"
    }
}

/// The meeting the Up Next card offers at `now`: soonest starting within 30m, else ongoing.
pub fn up_next(events: &[Event], now: DateTime<Local>) -> Option<usize> {
    let mut soonest: Option<usize> = None;
    let mut current: Option<usize> = None;
    for (index, event) in events.iter().enumerate() {
        if event.item.all_day || event.declined() || event.end <= now {
            continue;
        }
        if event.item.meeting_url.is_none() && event.item.attendees.is_empty() {
            continue;
        }
        if event.start > now {
            if event.start - now <= UP_NEXT_LEAD
                && soonest.is_none_or(|s| event.start < events[s].start)
            {
                soonest = Some(index);
            }
        } else if current.is_none_or(|c| event.start > events[c].start) {
            current = Some(index);
        }
    }
    soonest.or(current)
}

pub fn up_next_label(event: &Event, now: DateTime<Local>) -> String {
    if event.start <= now {
        return "Now".into();
    }
    let seconds = (event.start - now).num_seconds();
    format!("In {}m", (seconds + 59) / 60)
}

/// RSVP values and labels (matching GPUI).
pub const REPLIES: [(&str, &str); 3] = [
    ("accepted", "Going"),
    ("tentative", "Maybe"),
    ("declined", "Decline"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplyState {
    pub answerable: bool,
    pub chosen: Option<&'static str>,
    pub sending: Option<&'static str>,
    pub invited: bool,
}

pub fn reply_state(
    item: &CalendarItem,
    account: Option<&CalendarAccount>,
    sending: Option<&'static str>,
) -> ReplyState {
    let response = item.response.as_deref();
    let answered = REPLIES
        .iter()
        .map(|(value, _)| *value)
        .find(|value| Some(*value) == response);
    let guest = response == Some("needsAction") || answered.is_some();
    let answerable =
        guest && item.own && account.is_some_and(|account| account.granted && account.writable);
    ReplyState {
        answerable,
        chosen: sending.or(answered),
        sending: if answerable { sending } else { None },
        invited: answerable && response == Some("needsAction"),
    }
}

pub fn response_label(response: Option<&str>) -> &'static str {
    match response {
        Some("accepted") => "Going",
        Some("tentative") => "Maybe",
        Some("declined") => "Declined",
        Some("needsAction") => "Invited",
        Some("organizer") => "Organizer",
        _ => "",
    }
}

pub fn event_guests(item: &CalendarItem) -> Vec<(&CalendarPerson, bool)> {
    let organizer = item.organizer.as_ref();
    let key = organizer
        .and_then(|o| o.email.as_deref())
        .map(str::to_lowercase);
    let is_organizer = |person: &CalendarPerson| {
        key.as_ref().is_some_and(|key| {
            person.email.as_deref().map(str::to_lowercase).as_ref() == Some(key)
        })
    };
    let mut out = Vec::with_capacity(item.attendees.len() + 1);
    if let Some(organizer) = organizer.filter(|_| !item.attendees.iter().any(is_organizer)) {
        out.push((organizer, true));
    }
    out.extend(
        item.attendees
            .iter()
            .map(|person| (person, is_organizer(person))),
    );
    out
}

pub fn others(item: &CalendarItem) -> Vec<&CalendarPerson> {
    let account = item.account.to_lowercase();
    item.attendees
        .iter()
        .filter(|person| person.email.as_deref().map(str::to_lowercase) != Some(account.clone()))
        .collect()
}

pub fn guest_summary(guests: &[CalendarPerson]) -> String {
    let mut counts = [0usize; 4];
    for person in guests {
        let slot = match person.response.as_deref() {
            Some("accepted") => 0,
            Some("tentative") => 1,
            Some("declined") => 2,
            _ => 3,
        };
        counts[slot] += 1;
    }
    ["Going", "Maybe", "Declined", "Invited"]
        .iter()
        .zip(counts)
        .filter(|(_, count)| *count > 0)
        .map(|(label, count)| format!("{count} {label}"))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Stable account fallback color when a calendar doesn't specify `#rrggbb`.
pub fn account_color(index: usize) -> AdaptiveColor {
    avatar_color(index as u32)
}

/// Calendar color for an event (falling back to its account color).
pub fn event_color(item: &CalendarItem, accounts: &[CalendarAccount]) -> AdaptiveColor {
    if item.color.is_some() {
        return hex_color(item.color.as_deref());
    }
    let idx = accounts
        .iter()
        .position(|a| a.id == item.account)
        .unwrap_or(0);
    account_color(idx)
}

/// Parses `#rrggbb` into `(r, g, b)` components for custom alpha tinting.
pub fn parse_hex_rgb(hex: Option<&str>) -> Option<(u8, u8, u8)> {
    let digits = hex?.trim().strip_prefix('#')?;
    if digits.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(digits, 16).ok()?;
    Some((((v >> 16) & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, (v & 0xFF) as u8))
}

/// Builds a subtle tinted background `AdaptiveColor` from a calendar `#rrggbb` hex string.
pub fn tinted_calendar_bg(hex: Option<&str>, light_alpha: u8, dark_alpha: u8) -> AdaptiveColor {
    let (r, g, b) = parse_hex_rgb(hex).unwrap_or((0x00, 0x7A, 0xFF));
    let pack = |a: u8| {
        ((u32::from(a)) << 24) | ((u32::from(r)) << 16) | ((u32::from(g)) << 8) | u32::from(b)
    };
    mailstream_nsh_core::design::adaptive(pack(light_alpha), pack(dark_alpha))
}

/// Guest initials + avatar slot for `mailstream_nsh_core::avatars::avatar`.
pub fn person_avatar_meta(person: &CalendarPerson) -> (String, String, u32) {
    let email = person.email.clone().unwrap_or_default();
    let label = person
        .name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or(person.email.as_deref())
        .unwrap_or("?");
    let initials: String = label
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase();
    let initials = if initials.is_empty() {
        "?".to_owned()
    } else {
        initials
    };
    let key = if email.is_empty() {
        label.to_lowercase()
    } else {
        email.to_lowercase()
    };
    let slot = mailstream::stable_slot(&key, mailstream::AVATAR_SLOTS);
    (email, initials, slot)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_item(id: &str, start: &str, end: &str) -> CalendarItem {
        CalendarItem {
            account: "me@example.com".into(),
            calendar: "work".into(),
            calendar_name: Some("Work".into()),
            color: Some("#007aff".into()),
            id: id.into(),
            title: id.into(),
            start: start.into(),
            end: end.into(),
            all_day: false,
            start_day: None,
            end_day: None,
            location: None,
            meeting_url: None,
            organizer: None,
            attendees: Vec::new(),
            response: Some("accepted".into()),
            notes: None,
            notes_cut: false,
            link: None,
            uid: None,
            series: None,
            mine: true,
            editable: true,
            own: true,
        }
    }

    fn rfc(day: NaiveDate, h: u32, m: u32) -> String {
        Local
            .from_local_datetime(&day.and_hms_opt(h, m, 0).unwrap())
            .earliest()
            .unwrap()
            .to_rfc3339()
    }

    #[test]
    fn overlapping_events_pack_into_parallel_columns_and_detect_conflicts() {
        let d = NaiveDate::from_ymd_opt(2026, 12, 8).unwrap();
        let events: Vec<Event> = vec![
            Event::new(mk_item("a", &rfc(d, 9, 0), &rfc(d, 10, 30))).unwrap(),
            Event::new(mk_item("b", &rfc(d, 9, 30), &rfc(d, 11, 0))).unwrap(),
            Event::new(mk_item("c", &rfc(d, 10, 30), &rfc(d, 11, 30))).unwrap(),
        ];
        let placed = layout_day(&events, 0..events.len(), d);
        assert_eq!(placed.len(), 3);
        assert_eq!(placed[0].columns, 2);
        assert_eq!(placed[0].column, 0);
        assert_eq!(placed[1].column, 1);
        assert_eq!(placed[2].column, 0);
        let conflicts = day_conflicts(&events, &placed);
        assert_eq!(conflicts, vec![true, true, true]);
        assert_eq!(booked_minutes(&events, &placed), 150);
    }

    #[test]
    fn up_next_picks_soonest_meeting_within_lead_or_ongoing() {
        let d = NaiveDate::from_ymd_opt(2026, 12, 8).unwrap();
        let now = Local
            .from_local_datetime(&d.and_hms_opt(10, 0, 0).unwrap())
            .earliest()
            .unwrap();
        let mut soon = mk_item("soon", &rfc(d, 10, 15), &rfc(d, 11, 0));
        soon.meeting_url = Some("https://meet.google.com/xyz".into());
        let mut ongoing = mk_item("now", &rfc(d, 9, 30), &rfc(d, 10, 30));
        ongoing.meeting_url = Some("https://zoom.us/j/123".into());
        let events = vec![Event::new(ongoing).unwrap(), Event::new(soon).unwrap()];
        assert_eq!(up_next(&events, now), Some(1));
        assert_eq!(up_next_label(&events[1], now), "In 15m");
        assert_eq!(up_next_label(&events[0], now), "Now");
    }
}
