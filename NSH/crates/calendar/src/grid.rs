//! Day (1-day) and Week (7-day) 24-hour time grid views — aligned with `GPUI/src/calendar/grid.rs`:
//! - Pinned day headers with booked-hours load bar (clicking a week day opens it in Day view)
//! - Synced range warning banner when viewing days outside `agenda.synced`
//! - Pinned All-Day / multi-day event row above the hours
//! - 24-hour scrollable timeline with left hour gutter, hour/half-hour lines, Today column tint
//! - Live current-time red indicator line with red dot and gutter clock badge (15s refresh)
//! - Parallel overlapping timed event cards using `model::layout_day` & conflict rim detection
//! - Clicking a card opens the side detail pane (Day) or floating popover card (Week)
//! - Clicking free time slots offers quick event creation at that day & hour

use chrono::{DateTime, Local, NaiveDate, NaiveTime};
use mailstream::CalendarAccount;
use nsh_core::prelude::*;

use mailstream_nsh_core::design::{Colors, card_shadow, icon};
use mailstream_nsh_core::store;

use super::agenda::day_header_cell;
use super::model::{self, AllDayPlacement, Event, Look, Placement};
use super::{CalendarViewMode, ICON_VIDEO_FILL};

const GUTTER_WIDTH: f32 = 58.0;
const HOUR_HEIGHT: f32 = 60.0;
const INSET: f32 = 12.0;
const PER_MINUTE: f32 = HOUR_HEIGHT / 60.0;
const TIMELINE_HEIGHT: f32 = 24.0 * HOUR_HEIGHT + 2.0 * INSET;
const ALL_DAY_ROW_HEIGHT: f32 = 24.0;
const ALL_DAY_ROW_GAP: f32 = 3.0;
const MAX_ALL_DAY_ROWS: usize = 3;

/// Renders the Day or Week time grid inside the main calendar island.
pub fn time_grid(mode: CalendarViewMode, today: NaiveDate, now: DateTime<Local>) -> View {
    let s = store::store();
    let st = super::ui();

    let focus_day = st.focus_day.get();
    let days: Vec<NaiveDate> = match mode {
        CalendarViewMode::Week => model::week_days(model::week_of(focus_day)).to_vec(),
        _ => vec![focus_day],
    };
    let day_count = days.len();

    let (accounts, events, synced, tz) = s.calendar.with(|cal| match cal {
        Some(agenda) => {
            let evs: Vec<Event> = agenda
                .events
                .iter()
                .cloned()
                .filter_map(Event::new)
                .collect();
            let synced = agenda
                .synced
                .from
                .parse::<NaiveDate>()
                .ok()
                .zip(agenda.synced.until.parse::<NaiveDate>().ok());
            (agenda.accounts.clone(), evs, synced, agenda.time_zone.clone())
        }
        None => (Vec::new(), Vec::new(), None, String::new()),
    });

    // Gather candidate events intersecting the displayed day span
    let span_start = model::midnight(days[0]);
    let span_end = model::midnight(model::next_day(days[day_count - 1]));
    let candidates: Vec<usize> = events
        .iter()
        .enumerate()
        .filter(|(_, ev)| {
            if ev.end > ev.start {
                ev.end > span_start && ev.start < span_end
            } else {
                ev.start >= span_start && ev.start < span_end
            }
        })
        .map(|(i, _)| i)
        .collect();

    let timed: Vec<Vec<Placement>> = days
        .iter()
        .map(|&d| model::layout_day(&events, candidates.iter().copied(), d))
        .collect();
    let conflicts: Vec<Vec<bool>> = timed
        .iter()
        .map(|p| model::day_conflicts(&events, p))
        .collect();
    let booked: Vec<i64> = timed
        .iter()
        .map(|p| model::booked_minutes(&events, p))
        .collect();
    let (all_day, all_day_rows) = model::layout_all_day(&events, candidates.iter().copied(), &days);

    // Check if any displayed day falls outside synced range
    let unsynced_banner = synced.and_then(|(from, until)| {
        let out_of_range = days.iter().any(|&d| d < from || d >= until);
        out_of_range.then(|| model::synced_note(from, until))
    });

    // Auto-scroll timeline to current hour (or 8 AM) when triggered by view switch / Today
    let scroll_seq = st.scroll_to_now_seq.get();
    let scroll_ref = st.timeline_scroll_ref;
    let target_scroll_y = if days.contains(&today) {
        let mins = model::clock_minutes(now) as f32;
        ((INSET + mins * PER_MINUTE) - 120.0).max(0.0)
    } else {
        INSET + 8.0 * HOUR_HEIGHT
    };
    let last_applied = signal(0u64);
    if last_applied.get_untracked() != scroll_seq {
        last_applied.set(scroll_seq);
        let sref = scroll_ref;
        store::spawn_app(async move {
            timer(std::time::Duration::from_millis(16)).await;
            sref.scroll_to_offset(px(target_scroll_y), false);
        });
    }

    let now_minutes = model::clock_minutes(now) as f32;
    let now_y = INSET + now_minutes * PER_MINUTE;
    let now_label = model::clock(now);
    let today_col = days.iter().position(|&d| d == today);

    view()
        .flex_1()
        .min_h(px(0.0))
        .test_id(if mode == CalendarViewMode::Week {
            "calendar-week-grid"
        } else {
            "calendar-day-grid"
        })
        // Synced range banner (when paged past the fetched 60-day window)
        .when_some(unsynced_banner, |v, note| {
            v.child(
                view()
                    .flex_shrink_0()
                    .px(px(14.0))
                    .py(px(5.0))
                    .bg(Colors::fill())
                    .border_b_1()
                    .border_color(Colors::line())
                    .items_center()
                    .child(
                        text(note)
                            .text_size(px(11.5))
                            .text_color(Colors::muted()),
                    ),
            )
        })
        // Pinned day headers row
        .child(
            view()
                .flex_shrink_0()
                .flex_row()
                .items_center()
                .bg(Colors::background())
                .border_b_1()
                .border_color(Colors::line())
                .py(px(4.0))
                .child(
                    view()
                        .w(px(GUTTER_WIDTH))
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .child(
                            text(short_tz(&tz))
                                .text_size(px(10.0))
                                .text_color(Colors::faint())
                                .number_of_lines(1),
                        ),
                )
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .child(days.iter().enumerate().map(|(i, &day)| {
                            let is_today = day == today;
                            let clickable = mode == CalendarViewMode::Week;
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .px(px(2.0))
                                .when(clickable, |cell| {
                                    cell.cursor(Cursor::Pointer)
                                        .rounded(px(8.0))
                                        .hover(|h| h.bg(Colors::hover()))
                                        .on_press(move || super::show_day(day))
                                })
                                .child(day_header_cell(day, is_today, booked[i]))
                        })),
                ),
        )
        // Pinned All-Day event band (when there is at least one all-day / ≥24h event)
        .when(all_day_rows > 0, |v| {
            v.child(all_day_band(
                mode,
                day_count,
                &events,
                &accounts,
                &all_day,
                all_day_rows,
            ))
        })
        // Scrollable 24-hour timeline
        .child(
            scroll()
                .flex_1()
                .element_ref(&scroll_ref)
                .child(
                    view()
                        .h(px(TIMELINE_HEIGHT))
                        .flex_row()
                        .relative()
                        // Left hour scale gutter
                        .child(hour_gutter(today_col.is_some(), now_y, &now_label))
                        // Day columns canvas
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .h(px(TIMELINE_HEIGHT))
                                .relative()
                                // Horizontal hour & half-hour gridlines
                                .child(hour_lines())
                                // Day columns with vertical separators, unsynced shading, click-to-create & event cards
                                .child(
                                    view()
                                        .absolute()
                                        .inset_0()
                                        .flex_row()
                                        .child(days.iter().enumerate().map(|(col_idx, &day)| {
                                            let is_today = day == today;
                                            let is_unsynced = synced
                                                .is_some_and(|(from, until)| day < from || day >= until);
                                            day_column_view(
                                                mode,
                                                day,
                                                col_idx,
                                                is_today,
                                                is_unsynced,
                                                now,
                                                &events,
                                                &accounts,
                                                &timed[col_idx],
                                                &conflicts[col_idx],
                                            )
                                        })),
                                )
                                // Current time red line across Today's column
                                .when_some(today_col, |v, col| {
                                    let left_frac = col as f32 / day_count as f32;
                                    let width_frac = 1.0 / day_count as f32;
                                    v.child(
                                        view()
                                            .absolute()
                                            .top(px(now_y - 4.0))
                                            .left(relative(left_frac))
                                            .w(relative(width_frac))
                                            .h(px(8.0))
                                            .flex_row()
                                            .items_center()
                                            .pointer_events(PointerEvents::None)
                                            .test_id("calendar-now-line")
                                            .child(
                                                view()
                                                    .w(px(8.0))
                                                    .h(px(8.0))
                                                    .ml(px(-4.0))
                                                    .rounded_full()
                                                    .bg(Colors::danger()),
                                            )
                                            .child(
                                                view()
                                                    .flex_1()
                                                    .h(px(2.0))
                                                    .bg(Colors::danger()),
                                            ),
                                    )
                                }),
                        ),
                ),
        )
}

fn short_tz(tz: &str) -> String {
    let abbr = Local::now().format("%Z").to_string();
    if !abbr.is_empty() && abbr.len() <= 6 {
        abbr
    } else {
        tz.rsplit('/').next().unwrap_or(tz).replace('_', " ")
    }
}

fn all_day_band(
    mode: CalendarViewMode,
    day_count: usize,
    events: &[Event],
    accounts: &[CalendarAccount],
    placed: &[AllDayPlacement],
    total_rows: usize,
) -> View {
    let shown_rows = total_rows.min(MAX_ALL_DAY_ROWS);
    let band_height = shown_rows as f32 * (ALL_DAY_ROW_HEIGHT + ALL_DAY_ROW_GAP) + 8.0;
    let hidden = total_rows.saturating_sub(MAX_ALL_DAY_ROWS);

    view()
        .flex_shrink_0()
        .bg(Colors::background())
        .border_b_1()
        .border_color(Colors::line())
        .flex_row()
        .test_id("calendar-all-day-band")
        .child(
            view()
                .w(px(GUTTER_WIDTH))
                .flex_shrink_0()
                .pt(px(8.0))
                .items_center()
                .child(
                    text("All day")
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(Colors::muted()),
                )
                .when(hidden > 0, |v| {
                    v.child(
                        text(format!("+{hidden}"))
                            .text_size(px(10.0))
                            .text_color(Colors::faint()),
                    )
                }),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .h(px(band_height))
                .relative()
                .child(
                    placed
                        .iter()
                        .filter(|p| p.row < MAX_ALL_DAY_ROWS)
                        .map(|p| {
                            let ev = &events[p.event];
                            let id = ev.item.id.clone();
                            let title = ev.item.title.clone();
                            let stripe = model::event_color(&ev.item, accounts);
                            let bg = model::tinted_calendar_bg(ev.item.color.as_deref(), 0x26, 0x38);
                            let left_frac = p.first as f32 / day_count as f32;
                            let width_frac = (p.last - p.first + 1) as f32 / day_count as f32;
                            let top = 4.0 + p.row as f32 * (ALL_DAY_ROW_HEIGHT + ALL_DAY_ROW_GAP);
                            let declined = ev.declined();

                            let mut lbl = text(title)
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(Colors::text())
                                .number_of_lines(1);
                            if declined {
                                lbl = lbl.line_through();
                            }

                            view()
                                .absolute()
                                .top(px(top))
                                .left(relative(left_frac))
                                .w(relative(width_frac))
                                .h(px(ALL_DAY_ROW_HEIGHT))
                                .px(px(2.0))
                                .child(
                                    view()
                                        .flex_1()
                                        .h(px(ALL_DAY_ROW_HEIGHT))
                                        .px(px(7.0))
                                        .rounded(px(6.0))
                                        .bg(bg)
                                        .border_l_1()
                                        .border_color(stripe)
                                        .flex_row()
                                        .items_center()
                                        .cursor(Cursor::Pointer)
                                        .test_id(&format!("calendar-allday-{}", ev.item.id))
                                        .when(declined, |v| v.opacity(0.55))
                                        .hover(|h| h.opacity(0.88))
                                        .on_press(move || {
                                            if mode == CalendarViewMode::Week {
                                                super::open_week_event(id.clone(), None);
                                            } else {
                                                super::open_event(id.clone());
                                            }
                                        })
                                        .child(lbl),
                                )
                        })
                        .collect::<Vec<_>>(),
                ),
        )
}

fn hour_gutter(show_now: bool, now_y: f32, now_label: &str) -> View {
    view()
        .w(px(GUTTER_WIDTH))
        .flex_shrink_0()
        .h(px(TIMELINE_HEIGHT))
        .relative()
        .child((0u32..24).map(|h| {
            let y = INSET + h as f32 * HOUR_HEIGHT - 7.0;
            let hide_near_now = show_now && (y + 7.0 - now_y).abs() < 15.0;
            view()
                .absolute()
                .top(px(y))
                .left(px(0.0))
                .right(px(8.0))
                .items_end()
                .when(hide_near_now, |v| v.opacity(0.0))
                .child(
                    text(if h == 0 {
                        String::new()
                    } else {
                        model::hour_label(h)
                    })
                    .text_size(px(10.5))
                    .text_color(Colors::muted()),
                )
        }))
        .when(show_now, |v| {
            v.child(
                view()
                    .absolute()
                    .top(px(now_y - 9.0))
                    .right(px(5.0))
                    .px(px(4.5))
                    .py(px(1.5))
                    .rounded(px(4.0))
                    .bg(Colors::danger())
                    .child(
                        text(now_label.to_owned())
                            .text_size(px(9.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(Colors::on_accent()),
                    ),
            )
        })
}

fn hour_lines() -> View {
    view()
        .absolute()
        .inset_0()
        .pointer_events(PointerEvents::None)
        .child((0u32..=24).map(|h| {
            let y = INSET + h as f32 * HOUR_HEIGHT;
            view()
                .absolute()
                .top(px(y))
                .left(px(0.0))
                .right(px(0.0))
                .h(px(1.0))
                .bg(Colors::line())
        }))
}

#[allow(clippy::too_many_arguments)]
fn day_column_view(
    mode: CalendarViewMode,
    day: NaiveDate,
    col_idx: usize,
    is_today: bool,
    is_unsynced: bool,
    now: DateTime<Local>,
    events: &[Event],
    accounts: &[CalendarAccount],
    placements: &[Placement],
    conflicts: &[bool],
) -> View {
    let mut col = view()
        .flex_1()
        .min_w(px(0.0))
        .h(px(TIMELINE_HEIGHT))
        .relative()
        .when(col_idx > 0, |v| v.border_l_1().border_color(Colors::line()))
        .when(is_today, |v| v.bg(Colors::accent_soft().opacity(0.28)))
        .when(is_unsynced, |v| v.bg(Colors::fill().opacity(0.65)));

    // Subtle clickable hour slots in background so clicking free time creates a new event at that hour
    let can_create = super::can_create_event();
    if can_create {
        col = col.child((0u32..24).map(|h| {
            let top = INSET + h as f32 * HOUR_HEIGHT;
            view()
                .absolute()
                .top(px(top))
                .left(px(0.0))
                .right(px(0.0))
                .h(px(HOUR_HEIGHT))
                .cursor(Cursor::Pointer)
                .hover(|st| st.bg(Colors::hover().opacity(0.35)))
                .on_press(move || {
                    let start = day.and_time(
                        NaiveTime::from_hms_opt(h, 0, 0).expect("valid hour"),
                    );
                    let end = start + chrono::Duration::hours(1);
                    super::open_new_event(Some((start, end)));
                })
        }));
    }

    // Placed overlapping event cards
    col = col.child(
        placements
            .iter()
            .enumerate()
            .map(|(idx, p)| {
                let ev = &events[p.event];
                let has_conflict = conflicts.get(idx).copied().unwrap_or(false);
                timed_event_card(mode, ev, *p, has_conflict, now, accounts)
            })
            .collect::<Vec<_>>(),
    );

    col
}

fn timed_event_card(
    mode: CalendarViewMode,
    ev: &Event,
    p: Placement,
    has_conflict: bool,
    now: DateTime<Local>,
    accounts: &[CalendarAccount],
) -> View {
    let s = store::store();
    let item = &ev.item;
    let id = item.id.clone();
    let id_sel = id.clone();
    let stripe = model::event_color(item, accounts);
    let tint_bg = model::tinted_calendar_bg(item.color.as_deref(), 0x1E, 0x30);
    let look = model::look(ev, now);
    let duration_mins = p.bottom - p.top;

    let top = INSET + p.top as f32 * PER_MINUTE;
    let height = ((duration_mins as f32 * PER_MINUTE) - 2.0).max(20.0);
    let left_frac = p.column as f32 / p.columns.max(1) as f32;
    let width_frac = p.span as f32 / p.columns.max(1) as f32;

    let time_str = model::time_range(ev.start, ev.end);
    let compact_fit = duration_mins < 45;
    let full_fit = duration_mins >= 75;
    let has_call = item.meeting_url.is_some();

    let mut title_el = text(item.title.clone())
        .text_size(px(12.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(Colors::text())
        .number_of_lines(if compact_fit { 1 } else { 2 });
    if look == Look::Declined {
        title_el = title_el.line_through();
    }

    view()
        .absolute()
        .top(px(top))
        .left(relative(left_frac))
        .w(relative(width_frac))
        .h(px(height))
        .px(px(2.0))
        .child(
            view()
                .flex_1()
                .h(px(height))
                .px(px(6.5))
                .py(px(if compact_fit { 2.0 } else { 4.0 }))
                .rounded(px(7.0))
                .border_1()
                .overflow_hidden()
                .cursor(Cursor::Pointer)
                .shadow(card_shadow())
                .test_id(&format!("calendar-grid-event-{}", item.id))
                .bg(move || {
                    if s.selected_event_id.get().as_deref() == Some(id_sel.as_str()) {
                        Colors::selected_card()
                    } else if look == Look::Invited {
                        tint_bg
                    } else {
                        Colors::card()
                    }
                })
                .border_color(if has_conflict {
                    Colors::danger()
                } else if look == Look::Invited {
                    Colors::waiting()
                } else {
                    stripe
                })
                .when(look == Look::Past, |v| v.opacity(0.66))
                .when(look == Look::Declined, |v| v.opacity(0.48))
                .hover(|h| h.bg(Colors::half_lifted()))
                .on_press(move || {
                    if mode == CalendarViewMode::Week {
                        super::open_week_event(id.clone(), None);
                    } else {
                        super::open_event(id.clone());
                    }
                })
                .child(if compact_fit {
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .min_w(px(0.0))
                        .child(title_el.flex_1().min_w(px(0.0)))
                        .child(
                            text(model::clock(ev.start))
                                .flex_shrink_0()
                                .text_size(px(10.5))
                                .text_color(Colors::muted()),
                        )
                        .into_element()
                } else {
                    view()
                        .gap(px(1.5))
                        .min_w(px(0.0))
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .child(title_el.flex_1().min_w(px(0.0)))
                                .when(has_conflict, |v| {
                                    v.child(
                                        view()
                                            .w(px(6.0))
                                            .h(px(6.0))
                                            .rounded_full()
                                            .bg(Colors::danger())
                                            .flex_shrink_0(),
                                    )
                                }),
                        )
                        .child(
                            text(time_str)
                                .text_size(px(10.5))
                                .text_color(Colors::muted())
                                .number_of_lines(1),
                        )
                        .when(full_fit, |v| {
                            v.child(
                                view()
                                    .pt(px(2.0))
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .when(has_call, |r| {
                                        r.child(icon(ICON_VIDEO_FILL, 12.0, Colors::accent()))
                                    })
                                    .when_some(item.location.clone(), |r, loc| {
                                        r.child(
                                            text(loc)
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .text_size(px(10.5))
                                                .text_color(Colors::muted())
                                                .number_of_lines(1),
                                        )
                                    }),
                            )
                        })
                        .into_element()
                }),
        )
}
