//! Calendar Agenda & Event detail view backed by `engine().calendar_events(...)`.

use chrono::{DateTime, Local};
use nsh_core::prelude::*;

use crate::design::{
    Colors, card_shadow, hex_color, icon, icon_button, icons, island_shadow, pill_button, tag_chip,
};
use crate::engine::CalendarItem;
use crate::store;
use crate::swipe::{self, COMPACT_WIDTH};

fn close_selected_event() {
    store::store().selected_event_id.set(None);
}

pub fn calendar_view() -> impl IntoElement {
    let s = store::store();

    view()
        .flex_1()
        .flex_row()
        .gap(px(10.0))
        .relative()
        .child(dynamic(move || {
            let compact = window().width.0 > 0.0 && window().width.0 < COMPACT_WIDTH;
            (!compact).then(calendars_sidebar)
        }))
        .child(agenda_island())
        .child(dynamic(move || {
            if s.selected_event_id.get().is_none() {
                return None;
            }
            let compact = window().width.0 > 0.0 && window().width.0 < COMPACT_WIDTH;
            if compact {
                Some(
                    swipe::swipe_back_page(
                        "calendar-detail-swipe",
                        || true,
                        || window().width.0.max(360.0),
                        true,
                        close_selected_event,
                        event_detail_island(true),
                    )
                    .absolute()
                    .inset_0()
                    .into_element(),
                )
            } else {
                Some(
                    view()
                        .w(px(340.0))
                        .flex_shrink_0()
                        .child(swipe::swipe_back_page(
                            "calendar-detail-swipe",
                            || true,
                            || 340.0,
                            false,
                            close_selected_event,
                            event_detail_island(false),
                        ))
                        .into_element(),
                )
            }
        }))
}

fn calendars_sidebar() -> View {
    let s = store::store();

    view()
        .w(px(236.0))
        .flex_shrink_0()
        .rounded(px(14.0))
        .bg(Colors::tray())
        .border_1()
        .border_color(Colors::card_border())
        .shadow(island_shadow())
        .overflow_hidden()
        .child(
            view()
                .h(px(46.0))
                .px(px(14.0))
                .flex_row()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(Colors::line())
                .bg(Colors::background())
                .child(
                    text("Calendars")
                        .text_size(px(14.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Colors::text()),
                )
                .child(pill_button(None, "Refresh", false, store::load_calendar)),
        )
        .child(
            scroll().flex_1().child(
                view().p(px(10.0)).gap(px(10.0)).child(dynamic(move || {
                    let Some(agenda) = s.calendar.get() else {
                        return Vec::new();
                    };
                    agenda
                        .accounts
                        .into_iter()
                        .map(|acc| {
                            let acc_id = acc.id.clone();
                            let heading = if acc.label.is_empty() {
                                acc.id.clone()
                            } else {
                                acc.label.clone()
                            };
                            view()
                                .gap(px(4.0))
                                .child(
                                    text(heading)
                                        .px(px(6.0))
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(Colors::muted()),
                                )
                                .child(acc.calendars.into_iter().map(move |cal| {
                                    let acc_id = acc_id.clone();
                                    let cal_id = cal.id.clone();
                                    let shown = cal.shown;
                                    let dot = hex_color(cal.color.as_deref());
                                    view()
                                        .h(px(30.0))
                                        .px(px(8.0))
                                        .rounded(px(8.0))
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .cursor(Cursor::Pointer)
                                        .hover(|st| st.bg(Colors::hover()))
                                        .on_press(move || {
                                            store::toggle_calendar_visibility(
                                                acc_id.clone(),
                                                cal_id.clone(),
                                                !shown,
                                            );
                                        })
                                        .child(
                                            view()
                                                .w(px(11.0))
                                                .h(px(11.0))
                                                .rounded(px(3.5))
                                                .border_1()
                                                .border_color(dot)
                                                .when(shown, |v| v.bg(dot)),
                                        )
                                        .child(
                                            text(cal.name)
                                                .flex_1()
                                                .text_size(px(12.5))
                                                .text_color(if shown {
                                                    Colors::text()
                                                } else {
                                                    Colors::muted()
                                                })
                                                .number_of_lines(1),
                                        )
                                }))
                                .into_element()
                        })
                        .collect()
                })),
            ),
        )
}

fn agenda_island() -> View {
    let s = store::store();

    view()
        .flex_1()
        .rounded(px(14.0))
        .bg(Colors::tray())
        .border_1()
        .border_color(Colors::card_border())
        .shadow(island_shadow())
        .overflow_hidden()
        .child(
            view()
                .h(px(46.0))
                .px(px(14.0))
                .flex_row()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(Colors::line())
                .bg(Colors::background())
                .child(
                    text("Upcoming 14 Days")
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Colors::text()),
                )
                .child(
                    text(move || {
                        s.calendar
                            .with(|c| c.as_ref().map(|a| a.time_zone.clone()).unwrap_or_default())
                    })
                    .text_size(px(11.5))
                    .text_color(Colors::muted()),
                ),
        )
        .child(
            scroll().flex_1().child(
                view().p(px(12.0)).gap(px(8.0)).child(dynamic(move || {
                    let events = s
                        .calendar
                        .with(|c| c.as_ref().map(|a| a.events.clone()).unwrap_or_default());
                    if events.is_empty() {
                        return vec![
                            view()
                                .p(px(32.0))
                                .items_center()
                                .gap(px(6.0))
                                .child(icon(icons::CALENDAR, 28.0, Colors::faint()))
                                .child(
                                    text("No upcoming events")
                                        .text_size(px(13.5))
                                        .text_color(Colors::muted()),
                                )
                                .into_element(),
                        ];
                    }
                    events.into_iter().map(|ev| event_card(ev).into_element()).collect()
                })),
            ),
        )
}

fn event_card(ev: CalendarItem) -> View {
    let s = store::store();
    let id = ev.id.clone();
    let id_sel = id.clone();
    let id_border = id.clone();
    let stripe = hex_color(ev.color.as_deref());
    let time_label = format_event_time(&ev);

    view()
        .p(px(11.0))
        .rounded(px(11.0))
        .border_1()
        .shadow(card_shadow())
        .flex_row()
        .items_center()
        .gap(px(11.0))
        .cursor(Cursor::Pointer)
        .bg(move || {
            if s.selected_event_id.get().as_deref() == Some(id_sel.as_str()) {
                Colors::selected_card()
            } else {
                Colors::card()
            }
        })
        .border_color(move || {
            if s.selected_event_id.get().as_deref() == Some(id_border.as_str()) {
                Colors::selected_rim()
            } else {
                Colors::card_border()
            }
        })
        .hover(|st| st.bg(Colors::half_lifted()))
        .on_press(move || s.selected_event_id.set(Some(id.clone())))
        .child(view().w(px(4.0)).h(px(38.0)).rounded_full().bg(stripe))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.5))
                .child(
                    text(ev.title)
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Colors::text())
                        .number_of_lines(1),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .gap(px(6.0))
                        .child(
                            text(time_label)
                                .flex_shrink_0()
                                .text_size(px(12.0))
                                .text_color(Colors::muted()),
                        )
                        .when_some(ev.location, |v, loc| {
                            v.child(
                                text(format!("· {loc}"))
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_size(px(12.0))
                                    .text_color(Colors::muted())
                                    .number_of_lines(1),
                            )
                        }),
                ),
        )
        .when_some(ev.response, |v, rsvp| {
            let (bg, fg) = if rsvp == "accepted" {
                (Colors::chip(), Colors::success())
            } else if rsvp == "needsAction" {
                (Colors::waiting_fill(), Colors::on_waiting_fill())
            } else {
                (Colors::chip(), Colors::muted())
            };
            v.child(tag_chip(rsvp, bg, fg).flex_shrink_0())
        })
}

fn event_detail_island(compact: bool) -> View {
    view()
        .flex_1()
        .when(!compact, |v| v.w(px(340.0)))
        .rounded(px(14.0))
        .bg(Colors::background())
        .border_1()
        .border_color(Colors::card_border())
        .shadow(island_shadow())
        .overflow_hidden()
        .child(dynamic(|| match store::selected_calendar_item() {
            Some(ev) => {
                let stripe = hex_color(ev.color.as_deref());
                let time_label = format_event_time(&ev);
                scroll()
                    .flex_1()
                    .child(
                        view()
                            .p(px(18.0))
                            .gap(px(12.0))
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        view()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(view().w(px(10.0)).h(px(10.0)).rounded_full().bg(stripe))
                                            .child(
                                                text(ev.calendar_name.unwrap_or(ev.calendar))
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(Colors::muted()),
                                            ),
                                    )
                                    .child(icon_button(
                                        icons::CLOSE,
                                        15.0,
                                        Colors::muted(),
                                        "Close event details",
                                        close_selected_event,
                                    )),
                            )
                            .child(
                                text(ev.title)
                                    .text_size(px(17.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(Colors::text()),
                            )
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(7.0))
                                    .child(icon(icons::SCHEDULE, 15.0, Colors::muted()))
                                    .child(
                                        text(time_label)
                                            .text_size(px(13.0))
                                            .text_color(Colors::text()),
                                    ),
                            )
                            .when_some(ev.location, |v, loc| {
                                v.child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(7.0))
                                        .child(icon(icons::LOCATION, 15.0, Colors::muted()))
                                        .child(
                                            text(loc)
                                                .text_size(px(13.0))
                                                .text_color(Colors::text()),
                                        ),
                                )
                            })
                            .when_some(ev.notes, |v, notes| {
                                v.child(
                                    view()
                                        .p(px(12.0))
                                        .rounded(px(10.0))
                                        .bg(Colors::fill())
                                        .child(
                                            text(notes)
                                                .text_size(px(12.5))
                                                .text_color(Colors::text())
                                                .selectable(true),
                                        ),
                                )
                            })
                            .when(!ev.attendees.is_empty(), |v| {
                                v.child(
                                    view()
                                        .gap(px(6.0))
                                        .child(
                                            text(format!("Guests ({})", ev.attendees.len()))
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(Colors::muted()),
                                        )
                                        .child(ev.attendees.into_iter().map(|guest| {
                                            view()
                                                .flex_row()
                                                .items_center()
                                                .justify_between()
                                                .py(px(3.0))
                                                .child(
                                                    text(guest.name.or(guest.email).unwrap_or_default())
                                                        .text_size(px(12.5))
                                                        .text_color(Colors::text()),
                                                )
                                                .when_some(guest.response, |r, status| {
                                                    r.child(tag_chip(
                                                        status,
                                                        Colors::chip(),
                                                        Colors::muted(),
                                                    ))
                                                })
                                        })),
                                )
                            }),
                    )
                    .into_element()
            }
            None => view()
                .flex_1()
                .items_center()
                .justify_center()
                .p(px(24.0))
                .child(
                    text("Select an event to inspect details")
                        .text_size(px(13.0))
                        .text_color(Colors::muted()),
                )
                .into_element(),
        }))
}

fn format_event_time(ev: &CalendarItem) -> String {
    if ev.all_day {
        return match &ev.start_day {
            Some(day) => format!("{day} · All day"),
            None => "All day".to_owned(),
        };
    }
    let start = DateTime::parse_from_rfc3339(&ev.start)
        .ok()
        .map(|dt| dt.with_timezone(&Local));
    let end = DateTime::parse_from_rfc3339(&ev.end)
        .ok()
        .map(|dt| dt.with_timezone(&Local));
    match (start, end) {
        (Some(s), Some(e)) => format!("{} – {}", s.format("%a %b %-d, %-H:%M"), e.format("%-H:%M")),
        _ => ev.start.clone(),
    }
}
