//! Meeting invitation card shown inside a message in the reading pane, aligned 1:1 with
//! `GPUI/src/ui/invitation.rs`: displays the event's title, time, location, organizer, and
//! Accept / Tentative / Decline controls backed by `engine().calendar_invitation` and
//! `engine().calendar_respond`.

use chrono::{DateTime, Datelike, Local, NaiveDate};
use nsh_core::prelude::*;

use crate::design::{Colors, icon, icons, tag_chip};
use crate::engine::{CalendarPerson, InvitationStatus, MeetingInvitation};
use crate::store;

/// The answers an invitation takes, as the engine names them, with their labels.
const ANSWERS: [(&str, &str); 3] = [
    ("accepted", "Accept"),
    ("tentative", "Tentative"),
    ("declined", "Decline"),
];

/// Formats a meeting's day and time range, matching `GPUI/src/format.rs::meeting_when`.
pub fn meeting_when(
    all_day: bool,
    days: (Option<&str>, Option<&str>),
    start: &str,
    end: &str,
    now: DateTime<Local>,
) -> String {
    let day = |date: NaiveDate| {
        date.format(if date.year() == now.year() {
            "%A, %B %-d"
        } else {
            "%A, %B %-d, %Y"
        })
        .to_string()
    };
    if all_day
        && let (Some(first), Some(after)) = days
        && let (Ok(first), Ok(after)) = (first.parse::<NaiveDate>(), after.parse::<NaiveDate>())
    {
        let last = after.pred_opt().unwrap_or(after);
        return if last <= first {
            format!("{} · All day", day(first))
        } else {
            format!("{} – {}", day(first), day(last))
        };
    }
    let parse = |date: &str| {
        DateTime::parse_from_rfc3339(date)
            .ok()
            .map(|date| date.with_timezone(&Local))
    };
    let (Some(start), Some(end)) = (parse(start), parse(end)) else {
        return String::new();
    };
    let time = |date: DateTime<Local>| date.format("%-I:%M %p").to_string();
    if start.date_naive() == end.date_naive() {
        format!("{} · {} – {}", day(start.date_naive()), time(start), time(end))
    } else {
        format!(
            "{}, {} – {}, {}",
            day(start.date_naive()),
            time(start),
            day(end.date_naive()),
            time(end)
        )
    }
}

fn answered_label(response: Option<&str>) -> Option<&'static str> {
    match response? {
        "accepted" => Some("You accepted"),
        "tentative" => Some("You said maybe"),
        "declined" => Some("You declined"),
        _ => None,
    }
}

fn format_person(person: &CalendarPerson) -> String {
    match (person.name.as_deref(), person.email.as_deref()) {
        (Some(name), Some(email)) if name != email => format!("{name} <{email}>"),
        (Some(name), _) => name.to_owned(),
        (None, Some(email)) => email.to_owned(),
        (None, None) => "someone".to_owned(),
    }
}

fn why_not(status: Option<&InvitationStatus>, cancelled: bool) -> Option<String> {
    if cancelled {
        return Some("This meeting was cancelled.".into());
    }
    let status = status?;
    if !status.granted || !status.editable {
        return Some(format!(
            "Connect Calendar for {} (Settings › Accounts) to answer from here.",
            status.account
        ));
    }
    if let Some(problem) = &status.problem {
        return Some(format!("Could not read the calendar: {problem}"));
    }
    match &status.event {
        None => Some("Not in your calendar yet.".into()),
        Some(event) if event.response.as_deref() == Some("organizer") => {
            Some("You organized this meeting.".into())
        }
        Some(_) => None,
    }
}

/// Renders a reactive meeting invitation card for `msg_id`, updating live when calendar status
/// loads or an RSVP completes.
pub fn invitation_card(msg_id: String, invitation: MeetingInvitation) -> View {
    let s = store::store();

    view().child(dynamic(move || {
        let card = s.invitations.with(|map| map.get(&msg_id).cloned());
        let status = card.as_ref().and_then(|c| c.status.as_ref());
        let event = status.and_then(|st| st.event.as_ref());
        let cancelled = invitation.method == "cancel";
        let response = event.and_then(|ev| ev.response.as_deref());
        let organizer = event
            .and_then(|ev| ev.organizer.as_ref())
            .or(invitation.organizer.as_ref());
        let location = event
            .and_then(|ev| ev.location.clone())
            .or_else(|| invitation.location.clone());
        let title = event.map_or(&invitation.title, |ev| &ev.title).clone();

        let mut when = match event {
            Some(ev) => meeting_when(
                ev.all_day,
                (ev.start_day.as_deref(), ev.end_day.as_deref()),
                &ev.start,
                &ev.end,
                Local::now(),
            ),
            None => meeting_when(
                invitation.all_day,
                (invitation.start_day.as_deref(), invitation.end_day.as_deref()),
                &invitation.start,
                &invitation.end,
                Local::now(),
            ),
        };
        if invitation.recurring {
            when.push_str(" · Repeats");
        }

        let answerable = !cancelled
            && status.is_some_and(|st| st.target.is_some() && st.editable)
            && response != Some("organizer");
        let sending = card.as_ref().and_then(|c| c.sending);
        let chosen = sending.or(response);
        let note = why_not(status, cancelled);
        let error = card.as_ref().and_then(|c| c.error.clone());

        let detail_row = |glyph: &'static str, value: String| {
            view()
                .pt(px(6.0))
                .flex_row()
                .items_start()
                .gap(px(8.0))
                .child(view().pt(px(1.5)).child(icon(glyph, 15.0, Colors::muted())))
                .child(
                    text(value)
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(13.0))
                        .text_color(Colors::text()),
                )
        };

        let mut title_el = text(title)
            .flex_1()
            .min_w(px(0.0))
            .number_of_lines(2)
            .text_size(px(14.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(Colors::text());
        if cancelled || response == Some("declined") {
            title_el = title_el.line_through();
        }

        let header = view()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(icon(
                icons::CALENDAR,
                18.0,
                if cancelled {
                    Colors::danger()
                } else {
                    Colors::accent()
                },
            ))
            .child(title_el)
            .when(cancelled, |v| {
                v.child(tag_chip("Cancelled", Colors::danger_fill(), Colors::danger()))
            })
            .when_some(
                answered_label(response).filter(|_| !cancelled),
                |v, label| {
                    let (bg, fg) = if response == Some("declined") {
                        (Colors::chip(), Colors::muted())
                    } else {
                        (Colors::accent_soft(), Colors::accent())
                    };
                    v.child(tag_chip(label, bg, fg))
                },
            );

        let mut el = view()
            .px(px(14.0))
            .py(px(12.0))
            .rounded(px(12.0))
            .bg(Colors::background())
            .border_1()
            .border_color(Colors::line())
            .test_id(&format!("invitation-card-{}", msg_id))
            .child(header);

        if !when.is_empty() {
            el = el.child(detail_row(icons::SCHEDULE, when));
        }
        if let Some(loc) = location.filter(|l| !l.trim().is_empty()) {
            el = el.child(detail_row(icons::LOCATION, loc));
        }
        if let Some(org) = organizer.filter(|_| response != Some("organizer")) {
            el = el.child(detail_row(
                icons::PERSON,
                format!("Organized by {}", format_person(org)),
            ));
        }
        if let Some(note) = note {
            el = el.child(
                text(note)
                    .pt(px(8.0))
                    .text_size(px(12.5))
                    .text_color(Colors::muted()),
            );
        }
        if answerable {
            let mut segments = view()
                .flex_row()
                .items_center()
                .p(px(2.0))
                .rounded(px(9.0))
                .bg(Colors::fill())
                .border_1()
                .border_color(Colors::line())
                .gap(px(2.0));

            for (value, label) in ANSWERS {
                let is_selected = chosen == Some(value);
                let is_sending_this = sending == Some(value);
                let tint = if value == "declined" {
                    Colors::danger()
                } else {
                    Colors::accent()
                };
                let glyph = if is_sending_this {
                    Some(icons::SCHEDULE)
                } else if is_selected {
                    Some(icons::CHECK)
                } else {
                    None
                };
                let clickable = sending.is_none() && !is_selected;
                let id_click = msg_id.clone();

                let mut seg = view()
                    .h(px(26.0))
                    .px(px(10.0))
                    .rounded(px(7.0))
                    .flex_row()
                    .items_center()
                    .gap(px(5.0))
                    .role(AccessibilityRole::Button)
                    .test_id(&format!("invitation-{value}-{}", msg_id));

                if is_selected {
                    seg = seg.bg(Colors::background()).border_1().border_color(Colors::card_border());
                } else if clickable {
                    seg = seg
                        .cursor(Cursor::Pointer)
                        .hover(|st| st.bg(Colors::hover()))
                        .active(|st| st.bg(Colors::pressed()))
                        .on_press(move || store::respond_invitation(id_click.clone(), value));
                }

                if let Some(g) = glyph {
                    seg = seg.child(icon(g, 13.0, tint));
                }
                seg = seg.child(
                    text(label)
                        .text_size(px(12.5))
                        .font_weight(if is_selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if is_selected { tint } else { Colors::text() })
                        .number_of_lines(1),
                );
                segments = segments.child(seg);
            }

            el = el.child(
                view()
                    .pt(px(10.0))
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        text("Going?")
                            .text_size(px(12.5))
                            .text_color(Colors::muted()),
                    )
                    .child(segments),
            );
        }
        if let Some(err) = error {
            el = el.child(
                text(err)
                    .pt(px(8.0))
                    .text_size(px(12.5))
                    .text_color(Colors::danger()),
            );
        }
        el.into_element()
    }))
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn meetings_read_as_day_and_times() {
        let now = Local.with_ymd_and_hms(2026, 11, 11, 9, 0, 0).unwrap();
        assert_eq!(
            meeting_when(true, (Some("2026-11-20"), Some("2026-11-21")), "", "", now),
            "Friday, November 20 · All day"
        );
        assert_eq!(
            meeting_when(true, (Some("2026-11-20"), Some("2026-11-23")), "", "", now),
            "Friday, November 20 – Sunday, November 22"
        );
        let at = |day, hour| {
            Local
                .with_ymd_and_hms(2026, 11, day, hour, 0, 0)
                .unwrap()
                .to_rfc3339()
        };
        assert_eq!(
            meeting_when(false, (None, None), &at(13, 15), &at(13, 16), now),
            "Friday, November 13 · 3:00 PM – 4:00 PM"
        );
        assert_eq!(
            meeting_when(false, (None, None), &at(13, 22), &at(14, 1), now),
            "Friday, November 13, 10:00 PM – Saturday, November 14, 1:00 AM"
        );
    }
}
