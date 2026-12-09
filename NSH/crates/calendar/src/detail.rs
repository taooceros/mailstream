//! Event Detail side panel, Week floating event popover card, and Full-Window event page —
//! aligned with `GPUI/src/calendar/detail.rs`:
//! - Calendar badge, Repeats / Read-only pills, title, formatted date/time (`meeting_when`)
//! - RSVP bar (Going / Maybe / Decline) with live sending state & video call Join button
//! - Location, video link, guest cards with real avatars & response statuses, and selectable notes
//! - Toolbar with Edit / Delete (for editable events), Open in Google Calendar / Outlook, Expand, Close

use chrono::Local;
use mailstream::{CalendarAccount, CalendarItem, CalendarPerson, Provider};
use nsh_core::prelude::*;

use mailstream_nsh_core::design::{
    Colors, icon, icon_button, icons, island_shadow, pill_button, popover_shadow, tag_chip,
};
use mailstream_nsh_core::store;
use mailstream_nsh_core::avatars;
use mailstream_nsh_core::invitation::meeting_when;

use super::model::{self, EventKey};
use super::{ICON_OPEN_IN_FULL, ICON_OPEN_IN_NEW, ICON_VIDEO, ICON_VIDEO_FILL};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Surface {
    Pane,
    Popover,
    Page,
}

fn find_event_and_accounts(event_id: &str) -> Option<(CalendarItem, Vec<CalendarAccount>)> {
    store::store().calendar.with(|cal| {
        let agenda = cal.as_ref()?;
        let item = agenda.events.iter().find(|e| e.id == event_id)?.clone();
        Some((item, agenda.accounts.clone()))
    })
}

fn provider_name(item: &CalendarItem, accounts: &[CalendarAccount]) -> &'static str {
    let microsoft = accounts
        .iter()
        .find(|a| a.id == item.account)
        .is_some_and(|a| a.provider == Provider::Microsoft);
    if microsoft {
        "Outlook"
    } else {
        "Google Calendar"
    }
}

fn is_read_only_calendar(item: &CalendarItem, accounts: &[CalendarAccount]) -> bool {
    !item.own
        && accounts
            .iter()
            .find(|a| a.id == item.account)
            .and_then(|a| a.calendars.iter().find(|c| c.id == item.calendar))
            .is_some_and(|c| !c.writable)
}

/// Right-side event detail island used in Agenda and Day views (and compact full-overlay).
pub fn event_detail_island(compact: bool) -> View {
    let s = store::store();
    let st = super::ui();

    view()
        .flex_1()
        .when(!compact, |v| v.w(px(360.0)))
        .rounded(mailstream_nsh_core::layout::island_radius)
        .bg(Colors::background())
        .border(mailstream_nsh_core::layout::island_border)
        .border_color(Colors::card_border())
        .when(!mailstream_nsh_core::layout::is_mobile(), |v| v.shadow(island_shadow()))
        .overflow_hidden()
        .test_id("calendar-detail-pane")
        .child(dynamic(move || {
            let _ans = st.answering.get();
            let Some(id) = s.selected_event_id.get() else {
                return empty_detail().into_element();
            };
            let Some((item, accounts)) = find_event_and_accounts(&id) else {
                return empty_detail().into_element();
            };
            view()
                .flex_1()
                .min_h(px(0.0))
                .child(detail_toolbar(&item, &accounts, Surface::Pane, compact))
                .child(
                    scroll().flex_1().child(
                        view()
                            .p(px(18.0))
                            .gap(px(14.0))
                            .child(event_body(&item, &accounts, Surface::Pane)),
                    ),
                )
                .into_element()
        }))
}

fn empty_detail() -> View {
    view()
        .flex_1()
        .items_center()
        .justify_center()
        .p(px(24.0))
        .child(
            text("Select an event to inspect details")
                .text_size(px(13.0))
                .text_color(Colors::muted()),
        )
}

/// Floating event popover card shown when clicking an event in Week view.
pub fn week_event_popover_overlay() -> impl IntoElement {
    let st = super::ui();

    dynamic(move || {
        let id = st.week_popover_event.get()?;
        if st.page_open.get() {
            return None;
        }
        let _ans = st.answering.get();
        let (item, accounts) = find_event_and_accounts(&id)?;

        Some(
            overlay()
                .inset_0()
                .on_cancel(super::close_week_popover)
                .child(
                    view()
                        .flex_1()
                        .bg(Colors::scrim().opacity(0.35))
                        .items_center()
                        .justify_center()
                        .p(px(24.0))
                        .on_press(super::close_week_popover)
                        .child(
                            view()
                                .w(px(400.0))
                                .max_w(relative(0.92))
                                .h(px(440.0))
                                .max_h(relative(0.84))
                                .rounded(px(15.0))
                                .bg(Colors::background())
                                .border_1()
                                .border_color(Colors::border())
                                .shadow(popover_shadow())
                                .overflow_hidden()
                                .test_id("calendar-week-popover")
                                // Absorb presses inside the popover card so backdrop doesn't dismiss it
                                .on_press(|| {})
                                .child(detail_toolbar(&item, &accounts, Surface::Popover, false))
                                .child(
                                    scroll().flex_1().child(
                                        view()
                                            .p(px(16.0))
                                            .gap(px(12.0))
                                            .child(event_body(&item, &accounts, Surface::Popover)),
                                    ),
                                ),
                        ),
                ),
        )
    })
}

/// Full-window event page overlay (`render_page` parity), covering the entire window until Back / Esc.
pub fn event_full_page_overlay() -> impl IntoElement {
    let s = store::store();
    let st = super::ui();

    dynamic(move || {
        if !st.page_open.get() {
            return None;
        }
        let _ans = st.answering.get();
        let id = s.selected_event_id.get()?;
        let (item, accounts) = find_event_and_accounts(&id)?;
        let back_label = st.view.get().label();
        let wide = window().width.0 >= 860.0;

        Some(
            overlay()
                .inset_0()
                .on_cancel(super::close_event_page)
                .child(
                    mailstream_nsh_core::swipe::swipe_back_page(
                        "calendar-page-swipe",
                        || true,
                        || window().width.0.max(480.0),
                        true,
                        super::close_event_page,
                        view()
                            .flex_1()
                            .bg(Colors::window())
                            .pt(move || {
                                let margin = if mailstream_nsh_core::layout::is_mobile() { 0.0 } else { 10.0 };
                                px(safe_area().top.0 + margin)
                            })
                            .pb(move || {
                                let margin = if mailstream_nsh_core::layout::is_mobile() { 0.0 } else { 10.0 };
                                px(safe_area().bottom.0.max(keyboard_height().0) + margin)
                            })
                            .pl(move || {
                                let margin = if mailstream_nsh_core::layout::is_mobile() { 0.0 } else { 10.0 };
                                px(safe_area().left.0 + margin)
                            })
                            .pr(move || {
                                let margin = if mailstream_nsh_core::layout::is_mobile() { 0.0 } else { 10.0 };
                                px(safe_area().right.0 + margin)
                            })
                            .test_id("calendar-event-page")
                            .child(
                                view()
                                .flex_1()
                                .rounded(mailstream_nsh_core::layout::island_radius)
                                .bg(Colors::background())
                                .border(mailstream_nsh_core::layout::island_border)
                                .border_color(Colors::card_border())
                                .when(!mailstream_nsh_core::layout::is_mobile(), |v| v.shadow(island_shadow()))
                                .overflow_hidden()
                                .child(page_toolbar(&item, &accounts, back_label))
                                .child(
                                    scroll().flex_1().child(
                                        view()
                                            .px(move || if mailstream_nsh_core::layout::is_compact() { px(14.0) } else { px(32.0) })
                                            .py(px(24.0))
                                            .items_center()
                                            .child(
                                                view()
                                                    .w_full()
                                                    .max_w(px(820.0))
                                                    .gap(px(18.0))
                                                    .child(event_head(&item, &accounts, Surface::Page))
                                                    .child(if wide {
                                                        page_body_wide(&item, &accounts)
                                                            .into_element()
                                                    } else {
                                                        page_body_stacked(&item, &accounts)
                                                            .into_element()
                                                    }),
                                            ),
                                    ),
                                ),
                        ),
                    ),
                ),
        )
    })
}

fn page_toolbar(
    item: &CalendarItem,
    accounts: &[CalendarAccount],
    back_label: &'static str,
) -> View {
    let provider = provider_name(item, accounts);
    let edit_item = item.clone();
    let del_item = item.clone();
    let link = item.link.clone();

    view()
        .h(px(50.0))
        .px(px(16.0))
        .border_b_1()
        .border_color(Colors::line())
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            pill_button(
                Some(icons::CHEVRON_LEFT),
                format!("Back to {back_label}"),
                false,
                super::close_event_page,
            )
            .test_id("calendar-page-back"),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .when(item.editable, |v| {
                    v.child(
                        pill_button(Some(icons::COMPOSE), "Edit", false, move || {
                            super::open_edit_event(edit_item.clone())
                        })
                        .test_id("calendar-page-edit"),
                    )
                    .child(
                        pill_button(Some(icons::DELETE), "Delete", false, move || {
                            super::ask_delete_event(del_item.clone())
                        })
                        .test_id("calendar-page-delete"),
                    )
                })
                .when_some(link, |v, url| {
                    v.child(pill_button(
                        Some(ICON_OPEN_IN_NEW),
                        format!("Open in {provider}"),
                        false,
                        move || super::open_external_url(url.clone()),
                    ))
                }),
        )
}

fn detail_toolbar(
    item: &CalendarItem,
    accounts: &[CalendarAccount],
    surface: Surface,
    compact: bool,
) -> View {
    let edit_item = item.clone();
    let del_item = item.clone();
    let link = item.link.clone();
    let expand_id = item.id.clone();
    let close_icon = if compact {
        icons::CHEVRON_LEFT
    } else {
        icons::CLOSE
    };
    let close_fn = move || {
        if surface == Surface::Popover {
            super::close_week_popover();
        } else {
            super::close_selected_event();
        }
    };

    view()
        .h(px(46.0))
        .px(px(12.0))
        .border_b_1()
        .border_color(Colors::line())
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .child(
            icon_button(
                close_icon,
                16.0,
                Colors::glyph(),
                "Close (Esc)",
                close_fn,
            )
            .test_id("calendar-detail-close"),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .when(item.editable, |v| {
                    v.child(
                        icon_button(
                            icons::COMPOSE,
                            15.5,
                            Colors::glyph(),
                            "Edit event",
                            move || super::open_edit_event(edit_item.clone()),
                        )
                        .test_id("calendar-detail-edit"),
                    )
                    .child(
                        icon_button(
                            icons::DELETE,
                            15.5,
                            Colors::danger(),
                            "Delete event",
                            move || super::ask_delete_event(del_item.clone()),
                        )
                        .test_id("calendar-detail-delete"),
                    )
                })
                .when_some(link, |v, url| {
                    let tip = if provider_name(item, accounts) == "Outlook" {
                        "Open in Outlook"
                    } else {
                        "Open in Google Calendar"
                    };
                    v.child(icon_button(
                        ICON_OPEN_IN_NEW,
                        15.5,
                        Colors::glyph(),
                        tip,
                        move || super::open_external_url(url.clone()),
                    ))
                })
                .child(
                    icon_button(
                        ICON_OPEN_IN_FULL,
                        15.5,
                        Colors::glyph(),
                        "Open in Full Window (Return)",
                        move || super::open_event_page(expand_id.clone()),
                    )
                    .test_id("calendar-expand"),
                ),
        )
}

fn event_body(item: &CalendarItem, accounts: &[CalendarAccount], surface: Surface) -> View {
    view()
        .gap(px(14.0))
        .child(event_head(item, accounts, surface))
        .when_some(item.location.clone(), |v, loc| {
            v.child(detail_line(
                icons::LOCATION,
                text(loc)
                    .text_size(px(13.0))
                    .text_color(Colors::text())
                    .selectable(true),
            ))
        })
        .when_some(item.meeting_url.clone(), |v, url| {
            let label = model::meeting_label(&url);
            let url_open = url.clone();
            v.child(detail_line(
                ICON_VIDEO,
                view()
                    .gap(px(2.0))
                    .child(
                        text(format!("{label} video call"))
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(Colors::text()),
                    )
                    .child(
                        view()
                            .cursor(Cursor::Pointer)
                            .on_press(move || super::open_external_url(url_open.clone()))
                            .child(
                                text(url)
                                    .text_size(px(11.5))
                                    .text_color(Colors::accent())
                                    .number_of_lines(1),
                            ),
                    ),
            ))
        })
        .when_some(guests_section(item, false), |v, g| v.child(g))
        .when_some(notes_section(item, accounts, surface), |v, n| v.child(n))
}

fn page_body_wide(item: &CalendarItem, accounts: &[CalendarAccount]) -> View {
    let guests = guests_section(item, true);
    let left = view()
        .flex_1()
        .min_w(px(0.0))
        .gap(px(14.0))
        .when_some(item.location.clone(), |v, loc| {
            v.child(detail_line(
                icons::LOCATION,
                text(loc)
                    .text_size(px(13.5))
                    .text_color(Colors::text())
                    .selectable(true),
            ))
        })
        .when_some(item.meeting_url.clone(), |v, url| {
            let label = model::meeting_label(&url);
            let url_open = url.clone();
            v.child(detail_line(
                ICON_VIDEO,
                view()
                    .gap(px(2.0))
                    .child(
                        text(format!("{label} call"))
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(Colors::text()),
                    )
                    .child(
                        view()
                            .cursor(Cursor::Pointer)
                            .on_press(move || super::open_external_url(url_open.clone()))
                            .child(
                                text(url)
                                    .text_size(px(12.0))
                                    .text_color(Colors::accent())
                                    .selectable(true),
                            ),
                    ),
            ))
        })
        .when_some(notes_section(item, accounts, Surface::Page), |v, n| v.child(n));

    view()
        .flex_row()
        .items_start()
        .gap(px(28.0))
        .child(left)
        .when_some(guests, |v, g| v.child(view().w(px(280.0)).flex_shrink_0().child(g)))
}

fn page_body_stacked(item: &CalendarItem, accounts: &[CalendarAccount]) -> View {
    event_body(item, accounts, Surface::Page)
}

fn event_head(item: &CalendarItem, accounts: &[CalendarAccount], surface: Surface) -> View {
    let stripe = model::event_color(item, accounts);
    let cal_name = item
        .calendar_name
        .clone()
        .unwrap_or_else(|| item.calendar.clone());
    let cal_label = if item.calendar_name.as_deref() == Some(item.account.as_str()) {
        cal_name
    } else {
        format!("{cal_name} · {}", item.account)
    };
    let when = meeting_when(
        item.all_day,
        (item.start_day.as_deref(), item.end_day.as_deref()),
        &item.start,
        &item.end,
        Local::now(),
    );
    let declined = item.response.as_deref() == Some("declined");
    let read_only = is_read_only_calendar(item, accounts);
    let title_size = if surface == Surface::Page { 22.0 } else { 17.5 };

    let mut title_el = text(item.title.clone())
        .text_size(px(title_size))
        .font_weight(FontWeight::BOLD)
        .text_color(Colors::text());
    if declined {
        title_el = title_el.line_through();
    }

    view()
        .gap(px(8.0))
        // Calendar pills row
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    view()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .bg(Colors::chip())
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(view().w(px(8.0)).h(px(8.0)).rounded_full().bg(stripe))
                        .child(
                            text(cal_label)
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(Colors::muted()),
                        ),
                )
                .when(item.series.is_some(), |v| {
                    v.child(tag_chip("Repeats", Colors::chip(), Colors::muted()))
                })
                .when(read_only, |v| {
                    v.child(tag_chip("Read only", Colors::chip(), Colors::muted()))
                }),
        )
        // Event Title
        .child(title_el)
        // Date & time
        .child(detail_line(
            icons::SCHEDULE,
            text(when).text_size(px(13.0)).text_color(Colors::muted()),
        ))
        // Action Bar: RSVP + Join Call
        .when_some(action_bar(item, accounts), |v, bar| v.child(bar))
}

fn action_bar(item: &CalendarItem, accounts: &[CalendarAccount]) -> Option<View> {
    let st = super::ui();
    let key = EventKey::from_item(item);
    let sending = st.answering.with(|m| m.get(&key).copied());
    let account = accounts.iter().find(|a| a.id == item.account);
    let reply = model::reply_state(item, account, sending);
    let url = item.meeting_url.clone();

    let owner = item
        .calendar_name
        .as_deref()
        .unwrap_or(&item.calendar);
    let part = match item.response.as_deref() {
        Some("organizer") if !item.own => format!("{owner} organizes this"),
        Some(resp) if !item.own => format!("{owner}: {}", model::response_label(Some(resp))),
        Some("organizer") => "You organize this".to_owned(),
        Some(resp) if !reply.answerable => model::response_label(Some(resp)).to_owned(),
        _ => String::new(),
    };

    if !reply.answerable && part.is_empty() && url.is_none() {
        return None;
    }

    let item_for_rsvp = item.clone();
    Some(
        view()
            .p(px(7.0))
            .rounded(px(11.0))
            .bg(Colors::fill())
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(if reply.answerable {
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(model::REPLIES.into_iter().map(move |(val, label)| {
                        let ev = item_for_rsvp.clone();
                        let active = reply.chosen == Some(val);
                        let is_sending = reply.sending == Some(val);
                        let btn_text = if is_sending { "…" } else { label };
                        view()
                            .h(px(28.0))
                            .px(px(10.0))
                            .rounded(px(7.5))
                            .bg(if active {
                                Colors::accent()
                            } else {
                                Colors::capsule()
                            })
                            .border_1()
                            .border_color(if active {
                                Colors::accent()
                            } else {
                                Colors::card_border()
                            })
                            .items_center()
                            .justify_center()
                            .cursor(Cursor::Pointer)
                            .role(AccessibilityRole::Button)
                            .test_id(&format!("calendar-rsvp-{val}"))
                            .when(!active, |v| v.hover(|h| h.bg(Colors::hover())))
                            .on_press(move || super::respond_to_event(&ev, val))
                            .child(
                                text(btn_text)
                                    .text_size(px(12.0))
                                    .font_weight(if active {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(if active {
                                        Colors::on_accent()
                                    } else {
                                        Colors::text()
                                    }),
                            )
                    }))
                    .into_element()
            } else if !part.is_empty() {
                text(part)
                    .px(px(6.0))
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(Colors::muted())
                    .into_element()
            } else {
                view().into_element()
            })
            .when_some(url, |v, u| {
                let lbl = format!("Join {}", model::meeting_label(&u));
                v.child(
                    pill_button(Some(ICON_VIDEO_FILL), lbl, true, move || {
                        super::open_external_url(u.clone())
                    })
                    .test_id("calendar-detail-join"),
                )
            }),
    )
}

fn guests_section(item: &CalendarItem, show_emails: bool) -> Option<View> {
    let guests = model::event_guests(item);
    if guests.is_empty() {
        return None;
    }
    let count = if guests.len() == 1 {
        "1 guest".to_owned()
    } else {
        format!("{} guests", guests.len())
    };
    let summary = model::guest_summary(&item.attendees);

    Some(
        view()
            .gap(px(8.0))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        text(count)
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(Colors::text()),
                    )
                    .when(!summary.is_empty(), |v| {
                        v.child(
                            text(summary)
                                .text_size(px(11.5))
                                .text_color(Colors::muted()),
                        )
                    }),
            )
            .child(
                view()
                    .gap(px(6.0))
                    .child(guests.into_iter().map(|(person, is_org)| {
                        guest_card(person, is_org, show_emails)
                    })),
            ),
    )
}

fn guest_card(person: &CalendarPerson, is_organizer: bool, show_email: bool) -> View {
    let (email, initials, slot) = model::person_avatar_meta(person);
    let name = person
        .name
        .clone()
        .or_else(|| person.email.clone())
        .unwrap_or_else(|| "Someone".to_owned());
    let answer = model::response_label(person.response.as_deref());
    let mut parts: Vec<&str> = Vec::new();
    if is_organizer {
        parts.push("Organizer");
    }
    if !answer.is_empty() && answer != "Organizer" {
        parts.push(answer);
    }
    let status = parts.join(" · ");
    let owed = matches!(
        person.response.as_deref(),
        Some("tentative" | "needsAction")
    );
    let secondary_email = person.email.clone().filter(|e| *e != name);

    view()
        .px(px(9.0))
        .py(px(7.0))
        .rounded(px(9.0))
        .bg(Colors::fill())
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(avatars::avatar(&email, &initials, slot, 26.0))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(1.5))
                .child(
                    text(name)
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Colors::text())
                        .number_of_lines(1),
                )
                .when(show_email, |v| {
                    v.when_some(secondary_email, |r, em| {
                        r.child(
                            text(em)
                                .text_size(px(11.0))
                                .text_color(Colors::muted())
                                .number_of_lines(1),
                        )
                    })
                })
                .when(!show_email && !status.is_empty(), |v| {
                    v.child(
                        text(status.clone())
                            .text_size(px(11.0))
                            .text_color(if owed {
                                Colors::waiting()
                            } else {
                                Colors::muted()
                            })
                            .number_of_lines(1),
                    )
                }),
        )
        .when(show_email && !status.is_empty(), |v| {
            v.child(
                text(status)
                    .flex_shrink_0()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if owed {
                        Colors::waiting()
                    } else {
                        Colors::muted()
                    }),
            )
        })
}

fn notes_section(
    item: &CalendarItem,
    accounts: &[CalendarAccount],
    surface: Surface,
) -> Option<View> {
    let notes = item.notes.as_deref()?.trim();
    if notes.is_empty() {
        return None;
    }
    let cut_note = (surface == Surface::Page && item.notes_cut).then(|| {
        format!(
            "Shortened here; the whole description is in {}.",
            provider_name(item, accounts)
        )
    });

    Some(
        view()
            .pt(px(8.0))
            .border_t_1()
            .border_color(Colors::line())
            .gap(px(6.0))
            .child(
                text("Notes")
                    .text_size(px(13.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(Colors::text()),
            )
            .child(
                view()
                    .p(px(12.0))
                    .rounded(px(10.0))
                    .bg(Colors::fill())
                    .child(
                        text(notes.to_owned())
                            .text_size(px(12.5))
                            .text_color(Colors::text())
                            .selectable(true),
                    ),
            )
            .when_some(cut_note, |v, msg| {
                v.child(
                    text(msg)
                        .text_size(px(11.5))
                        .text_color(Colors::muted()),
                )
            }),
    )
}

fn detail_line(glyph: &'static str, content: impl IntoElement) -> View {
    view()
        .flex_row()
        .items_start()
        .gap(px(8.0))
        .child(view().pt(px(2.0)).child(icon(glyph, 15.0, Colors::muted())))
        .child(view().flex_1().min_w(px(0.0)).child(content))
}
