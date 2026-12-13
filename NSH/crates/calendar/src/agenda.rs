//! Calendar header, Calendars management list (sidebar & popover), Week strip, Up Next card,
//! account notices, and 60-day grouped Agenda view — aligned with `GPUI/src/calendar/agenda.rs`.

use chrono::{DateTime, Local, NaiveDate};
use mailstream::{CalendarAccount, CalendarInfo, Provider};
use nsh_base::input;
use nsh_core::prelude::*;

use mailstream_nsh_core::design::{
    Colors, card_shadow, hex_color, icon, icon_button, icons, island_shadow, pill_button,
    popover_shadow, tag_chip,
};
use mailstream_nsh_core::store;
use mailstream_nsh_core::avatars;

use super::grid;
use super::model::{self, Event, ReplyState};
use super::{CalendarViewMode, ICON_TODAY, ICON_VIDEO_FILL};

const FULL_DAY_MINUTES: f32 = 360.0;

/// Main calendar island containing the header bar, view switcher & navigation, and active view.
pub fn calendar_main_island() -> View {
    let s = store::store();
    let st = super::ui();

    view()
        .flex_1()
        .min_w(px(0.0))
        .rounded(mailstream_nsh_core::layout::island_radius)
        .bg(Colors::tray())
        .border(mailstream_nsh_core::layout::island_border)
        .border_color(Colors::card_border())
        .when(!mailstream_nsh_core::layout::is_mobile(), |v| v.shadow(island_shadow()))
        .overflow_hidden()
        .child(header_bar())
        .child(dynamic(move || {
            // Subscribe to clock ticks so Up Next, day rollover, and grid time line stay live.
            let _tick = st.clock_tick.get();
            let now = Local::now();
            let today = now.date_naive();
            let compact = mailstream_nsh_core::layout::is_compact();
            let raw_view = st.view.get();
            let mode = if compact && raw_view == CalendarViewMode::Week {
                CalendarViewMode::Agenda
            } else {
                raw_view
            };
            let listed = s.calendar.with(|c| c.is_some());
            if !listed {
                return view()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .child(
                        text("Loading…")
                            .text_size(px(13.5))
                            .text_color(Colors::muted()),
                    )
                    .into_element();
            }

            match mode {
                CalendarViewMode::Agenda => agenda_body(today, now).into_element(),
                CalendarViewMode::Day => view()
                    .flex_1()
                    .min_h(px(0.0))
                    .child(notice_line_strip())
                    .child(up_next_card(now))
                    .child(grid::time_grid(CalendarViewMode::Day, today, now))
                    .into_element(),
                CalendarViewMode::Week => view()
                    .flex_1()
                    .min_h(px(0.0))
                    .child(notice_line_strip())
                    .child(grid::time_grid(CalendarViewMode::Week, today, now))
                    .into_element(),
            }
        }))
}

/// Top title row (Calendar, subtitle, Updating…, Calendars popover button, New event, Refresh)
/// over the views bar (Agenda / Day / Week segmented switch + Prev / Today / Next controls).
fn header_bar() -> View {
    let s = store::store();
    let st = super::ui();

    view()
        .flex_shrink_0()
        .bg(Colors::background())
        .border_b_1()
        .border_color(Colors::line())
        .px(px(14.0))
        .py(px(10.0))
        .gap(px(8.0))
        // Title row
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .flex_1()
                        .min_w(px(0.0))
                        .child(dynamic(move || {
                            mailstream_nsh_core::layout::is_compact().then(|| {
                                icon_button(
                                    icons::SIDEBAR,
                                    17.0,
                                    Colors::glyph(),
                                    "Show Sidebar",
                                    mailstream_nsh_core::swipe::toggle_compact_drawer,
                                )
                                .test_id("calendar-compact-menu")
                                .into_element()
                            })
                        }))
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .gap(px(1.5))
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            text("Calendar")
                                                .text_size(px(15.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(Colors::text()),
                                        )
                                .child(dynamic(move || {
                                    let loading = s
                                        .calendar
                                        .with(|c| c.as_ref().is_some_and(|a| a.loading));
                                    loading.then(|| {
                                        text("Updating…")
                                            .text_size(px(11.5))
                                            .text_color(Colors::muted())
                                            .into_element()
                                    })
                                })),
                        )
                        .child(
                            text(move || {
                                let _tick = st.clock_tick.get();
                                let mode = st.view.get();
                                let focus = st.focus_day.get();
                                match mode {
                                    CalendarViewMode::Agenda => {
                                        Local::now().format("%A, %B %-d").to_string()
                                    }
                                    CalendarViewMode::Day => model::day_title(focus),
                                    CalendarViewMode::Week => {
                                        model::week_title(model::week_of(focus))
                                    }
                                }
                            })
                            .text_size(px(12.0))
                            .text_color(Colors::muted())
                            .number_of_lines(1),
                                ),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .flex_shrink_0()
                        // Desktop shows the Calendars list as its own panel on the left; the
                        // header button (and its popover) stands in for it only on compact widths.
                        .child(dynamic(move || {
                            mailstream_nsh_core::layout::is_compact()
                                .then(|| calendars_header_button().into_element())
                        }))
                        .child(
                            pill_button(
                                Some(icons::ADD),
                                "New event",
                                false,
                                move || super::open_new_event(None),
                            )
                            .test_id("calendar-new"),
                        )
                        .child(
                            icon_button(
                                icons::REFRESH,
                                16.0,
                                Colors::glyph(),
                                mailstream_nsh_core::shortcuts::with_shortcut(
                                    "Refresh calendars",
                                    "mod+r",
                                ),
                                store::refresh_calendar,
                            )
                            .test_id("calendar-refresh"),
                        ),
                ),
        )
        // Views & Navigation row
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(view_mode_switcher())
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(dynamic(move || {
                            let paged = st.view.get() != CalendarViewMode::Agenda;
                            paged.then(|| {
                                icon_button(
                                    icons::CHEVRON_LEFT,
                                    16.0,
                                    Colors::glyph(),
                                    "Previous (←)",
                                    move || super::page_step(-1),
                                )
                                .test_id("calendar-prev")
                                .into_element()
                            })
                        }))
                        .child(
                            pill_button(Some(ICON_TODAY), "Today", false, super::go_today)
                                .test_id("calendar-today"),
                        )
                        .child(dynamic(move || {
                            let paged = st.view.get() != CalendarViewMode::Agenda;
                            paged.then(|| {
                                icon_button(
                                    icons::CHEVRON_RIGHT,
                                    16.0,
                                    Colors::glyph(),
                                    "Next (→)",
                                    move || super::page_step(1),
                                )
                                .test_id("calendar-next")
                                .into_element()
                            })
                        })),
                ),
        )
}

fn view_mode_switcher() -> View {
    let st = super::ui();

    view()
        .p(px(2.5))
        .rounded(px(9.0))
        .bg(Colors::fill())
        .border_1()
        .border_color(Colors::line())
        .flex_row()
        .items_center()
        .gap(px(2.0))
        .child(dynamic(move || {
            let compact = mailstream_nsh_core::layout::is_compact();
            let active = st.view.get();
            let modes: &[CalendarViewMode] = if compact {
                &[CalendarViewMode::Agenda, CalendarViewMode::Day]
            } else {
                &[
                    CalendarViewMode::Agenda,
                    CalendarViewMode::Day,
                    CalendarViewMode::Week,
                ]
            };
            modes
                .iter()
                .copied()
                .map(|mode| {
                    let selected = active == mode;
                    let tid = match mode {
                        CalendarViewMode::Agenda => "calendar-view-agenda",
                        CalendarViewMode::Day => "calendar-view-day",
                        CalendarViewMode::Week => "calendar-view-week",
                    };
                    view()
                        .h(px(25.0))
                        .px(px(11.0))
                        .rounded(px(6.5))
                        .items_center()
                        .justify_center()
                        .cursor(Cursor::Pointer)
                        .role(AccessibilityRole::Button)
                        .test_id(tid)
                        .when(selected, |v| {
                            v.bg(Colors::card())
                                .border_1()
                                .border_color(Colors::card_border())
                                .shadow(card_shadow())
                        })
                        .when(!selected, |v| v.hover(|h| h.bg(Colors::hover())))
                        .on_press(move || super::set_view(mode))
                        .child(
                            text(mode.label())
                                .text_size(px(12.0))
                                .font_weight(if selected {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(if selected {
                                    Colors::text()
                                } else {
                                    Colors::muted()
                                }),
                        )
                        .into_element()
                })
                .collect::<Vec<_>>()
        }))
}

fn calendars_header_button() -> View {
    let s = store::store();
    let st = super::ui();

    view()
        .element_ref(&st.calendars_btn_ref)
        .h(px(30.0))
        .px(px(10.0))
        .rounded(px(9.0))
        .bg(move || {
            if st.calendar_list_open.get() {
                Colors::selection()
            } else {
                Colors::capsule()
            }
        })
        .border_1()
        .border_color(Colors::card_border())
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .cursor(Cursor::Pointer)
        .role(AccessibilityRole::Button)
        .test_id("calendar-list-button")
        .hover(|h| h.bg(Colors::hover()))
        .on_press(move || st.calendar_list_open.update(|v| *v = !*v))
        .child(dynamic(move || {
            let (dots, shown, total) = s.calendar.with(|cal| {
                let mut dots = Vec::new();
                let mut total = 0usize;
                if let Some(agenda) = cal {
                    for (idx, acc) in agenda
                        .accounts
                        .iter()
                        .enumerate()
                        .filter(|(_, a)| a.granted)
                    {
                        for c in &acc.calendars {
                            total += 1;
                            if c.shown && dots.len() < 4 {
                                let col = if c.color.is_some() {
                                    hex_color(c.color.as_deref())
                                } else {
                                    model::account_color(idx)
                                };
                                dots.push(col);
                            }
                        }
                    }
                }
                let shown = cal.as_ref().map_or(0, |a| {
                    a.accounts
                        .iter()
                        .filter(|acc| acc.granted)
                        .flat_map(|acc| &acc.calendars)
                        .filter(|c| c.shown)
                        .count()
                });
                (dots, shown, total)
            });
            let count_text = if total == 0 {
                String::new()
            } else if shown < total {
                format!("{shown}/{total}")
            } else {
                total.to_string()
            };
            view()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .when(!dots.is_empty(), |v| {
                    v.child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap(px(2.0))
                            .child(dots.into_iter().map(|col| {
                                view().w(px(7.0)).h(px(7.0)).rounded_full().bg(col)
                            })),
                    )
                })
                .child(
                    text("Calendars")
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(Colors::text()),
                )
                .when(!count_text.is_empty(), |v| {
                    v.child(
                        text(count_text)
                            .text_size(px(11.0))
                            .text_color(Colors::muted()),
                    )
                })
                .into_element()
        }))
}

/// Floating Calendars popover anchored under the header's `Calendars` button.
pub fn calendars_popover_overlay() -> impl IntoElement {
    let st = super::ui();

    dynamic(move || {
        if !st.calendar_list_open.get() {
            return None;
        }
        Some(
            overlay()
                .anchor(&st.calendars_btn_ref)
                .placement(Placement::Bottom)
                .align(Align::End)
                .offset(px(6.0))
                .on_press_outside(move |_: &Point<Points>| st.calendar_list_open.set(false))
                .on_cancel(move || st.calendar_list_open.set(false))
                .child(
                    view()
                        .w(px(300.0))
                        .h(px(360.0))
                        .max_h(relative(0.75))
                        .rounded(px(13.0))
                        .bg(Colors::background())
                        .border_1()
                        .border_color(Colors::border())
                        .shadow(popover_shadow())
                        .overflow_hidden()
                        .test_id("calendar-list-popover")
                        .child(
                            scroll()
                                .flex_1()
                                .child(view().p(px(10.0)).gap(px(8.0)).child(calendars_list_content("pop"))),
                        ),
                ),
        )
    })
}

/// Left Calendars management sidebar shown on desktop widths.
pub fn calendars_sidebar() -> View {
    let s = store::store();

    view()
        .w(px(244.0))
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
                        .text_size(px(15.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(Colors::text()),
                )
                .child(dynamic(move || {
                    let any_hidden = s.calendar.with(|cal| {
                        cal.as_ref().is_some_and(|a| {
                            a.accounts
                                .iter()
                                .filter(|acc| acc.granted)
                                .flat_map(|acc| &acc.calendars)
                                .any(|c| !c.shown)
                        })
                    });
                    let has_any = s.calendar.with(|cal| {
                        cal.as_ref().is_some_and(|a| {
                            a.accounts
                                .iter()
                                .filter(|acc| acc.granted)
                                .any(|acc| !acc.calendars.is_empty())
                        })
                    });
                    has_any.then(|| {
                        let label = if any_hidden { "Show all" } else { "Hide all" };
                        view()
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .cursor(Cursor::Pointer)
                            .hover(|h| h.bg(Colors::hover()))
                            .on_press(move || super::set_all_calendars(any_hidden))
                            .child(
                                text(label)
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(Colors::accent()),
                            )
                            .into_element()
                    })
                })),
        )
        .child(
            scroll()
                .flex_1()
                .child(view().p(px(10.0)).gap(px(10.0)).child(calendars_list_content("side"))),
        )
}

/// Shared account/calendar list rendered inside both the left Calendars sidebar and the popover.
/// Groups each account's calendars into "My calendars" (owned) and "Other calendars" (shared /
/// subscribed), supports toggle, Show/Hide all, Only (solo), Google Add calendar, and Remove.
fn calendars_list_content(prefix: &'static str) -> impl IntoElement {
    let s = store::store();
    let st = super::ui();

    dynamic(move || {
        let accounts: Vec<CalendarAccount> = s
            .calendar
            .with(|cal| cal.as_ref().map(|a| a.accounts.clone()).unwrap_or_default());
        let adding_acc = st.adding_account.get();
        let removing = st.removing_calendar.get();

        let granted: Vec<(usize, CalendarAccount)> = accounts
            .into_iter()
            .enumerate()
            .filter(|(_, a)| a.granted && (!a.calendars.is_empty() || a.provider == Provider::Google))
            .collect();

        if granted.is_empty() {
            return vec![
                view()
                    .p(px(14.0))
                    .items_center()
                    .child(
                        text("No connected calendars")
                            .text_size(px(12.0))
                            .text_color(Colors::muted()),
                    )
                    .into_element(),
            ];
        }

        let multi_account = granted.len() > 1;
        let mut out: Vec<AnyElement> = Vec::new();

        for (acc_idx, acc) in granted {
            let acc_id = acc.id.clone();
            let heading = if acc.label.is_empty() {
                acc.id.clone()
            } else {
                acc.label.clone()
            };
            let any_hidden = acc.calendars.iter().any(|c| !c.shown);
            let acc_key = format!("acc:{acc_id}");
            let acc_collapsed = super::is_section_collapsed(&acc_key);

            let (mine, other): (Vec<CalendarInfo>, Vec<CalendarInfo>) = acc
                .calendars
                .iter()
                .cloned()
                .partition(|c| c.primary || c.access == "owner");

            let mut acc_col = view().gap(px(4.0));

            // Account header row
            let acc_key_toggle = acc_key.clone();
            let acc_id_toggle_all = acc_id.clone();
            acc_col = acc_col.child(
                view()
                    .px(px(6.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(4.0))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .cursor(Cursor::Pointer)
                            .on_press(move || super::toggle_section_collapsed(acc_key_toggle.clone()))
                            .child(
                                text(heading)
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(Colors::muted())
                                    .number_of_lines(1),
                            ),
                    )
                    .when(multi_account && !acc.calendars.is_empty(), |v| {
                        v.child(
                            view()
                                .px(px(5.0))
                                .py(px(1.5))
                                .rounded(px(4.0))
                                .cursor(Cursor::Pointer)
                                .hover(|h| h.bg(Colors::hover()))
                                .on_press(move || {
                                    super::set_account_calendars(&acc_id_toggle_all, any_hidden)
                                })
                                .child(
                                    text(if any_hidden { "Show" } else { "Hide" })
                                        .text_size(px(10.5))
                                        .text_color(Colors::accent()),
                                ),
                        )
                    }),
            );

            if !acc_collapsed {
                let show_group_titles = !mine.is_empty() && !other.is_empty();
                if !mine.is_empty() {
                    if show_group_titles {
                        acc_col = acc_col.child(group_subheading("My calendars"));
                    }
                    for cal in mine {
                        acc_col = acc_col.child(calendar_row(
                            prefix,
                            acc_idx,
                            &acc,
                            cal,
                            false,
                            removing.as_ref(),
                        ));
                    }
                }
                if !other.is_empty() {
                    if show_group_titles {
                        acc_col = acc_col.child(group_subheading("Other calendars"));
                    }
                    for cal in other {
                        let removable = acc.provider == Provider::Google && acc.list_editable;
                        acc_col = acc_col.child(calendar_row(
                            prefix,
                            acc_idx,
                            &acc,
                            cal,
                            removable,
                            removing.as_ref(),
                        ));
                    }
                }

                // Google accounts can add shared/subscribed calendars (`calendar_add`).
                if acc.provider == Provider::Google {
                    let is_adding = adding_acc.as_deref() == Some(acc.id.as_str());
                    acc_col = acc_col.child(add_calendar_section(prefix, &acc, is_adding));
                }
            }

            out.push(acc_col.into_element());
        }

        out
    })
}

fn group_subheading(label: &'static str) -> View {
    view().px(px(8.0)).pt(px(4.0)).pb(px(1.0)).child(
        text(label)
            .text_size(px(10.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(Colors::faint()),
    )
}

fn calendar_row(
    prefix: &'static str,
    acc_idx: usize,
    acc: &CalendarAccount,
    cal: CalendarInfo,
    removable: bool,
    removing: Option<&(String, String)>,
) -> View {
    let acc_id = acc.id.clone();
    let cal_id = cal.id.clone();
    let is_confirming = removing.is_some_and(|(a, c)| *a == acc_id && *c == cal_id);

    if is_confirming {
        let acc_rm = acc_id.clone();
        let cal_rm = cal_id.clone();
        let cal_name = cal.name.clone();
        return view()
            .p(px(8.0))
            .rounded(px(9.0))
            .bg(Colors::fill())
            .border_1()
            .border_color(Colors::border())
            .gap(px(6.0))
            .child(
                text(format!("Remove {}?", cal.name))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(Colors::text()),
            )
            .child(
                text("Leaves your list in Google Calendar too. Its owner keeps it.")
                    .text_size(px(11.0))
                    .text_color(Colors::muted()),
            )
            .child(
                view()
                    .flex_row()
                    .justify_end()
                    .gap(px(6.0))
                    .child(
                        pill_button(None, "Cancel", false, move || {
                            super::ui().removing_calendar.set(None)
                        })
                        .test_id(&format!("{prefix}-remove-cancel-{cal_id}")),
                    )
                    .child(
                        view()
                            .h(px(30.0))
                            .px(px(11.0))
                            .rounded(px(9.0))
                            .bg(Colors::danger())
                            .items_center()
                            .justify_center()
                            .cursor(Cursor::Pointer)
                            .test_id(&format!("{prefix}-remove-confirm-{cal_id}"))
                            .on_press(move || {
                                super::ui().removing_calendar.set(None);
                                store::remove_shared_calendar(
                                    acc_rm.clone(),
                                    cal_rm.clone(),
                                    cal_name.clone(),
                                );
                            })
                            .child(
                                text("Remove")
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(Colors::on_accent()),
                            ),
                    ),
            );
    }

    let shown = cal.shown;
    let dot = if cal.color.is_some() {
        hex_color(cal.color.as_deref())
    } else {
        model::account_color(acc_idx)
    };
    let hovered = signal(false);
    let acc_toggle = acc_id.clone();
    let cal_toggle = cal_id.clone();
    let acc_solo = acc_id.clone();
    let cal_solo = cal_id.clone();
    let acc_ask = acc_id.clone();
    let cal_ask = cal_id.clone();
    let read_only_badge = !cal.writable;

    view()
        .min_h(px(30.0))
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(8.0))
        .flex_row()
        .items_center()
        .gap(px(7.0))
        .cursor(Cursor::Pointer)
        .test_id(&format!("{prefix}-cal-{cal_id}"))
        .hover(|st| st.bg(Colors::hover()))
        .on_mouse_enter(move |_: &MouseEvent| hovered.set(true))
        .on_mouse_leave(move |_: &MouseEvent| hovered.set(false))
        .on_press(move || {
            store::toggle_calendar_visibility(acc_toggle.clone(), cal_toggle.clone(), !shown);
        })
        .child(
            view()
                .w(px(12.0))
                .h(px(12.0))
                .rounded(px(3.5))
                .border_1()
                .border_color(dot)
                .when(shown, |v| v.bg(dot))
                .flex_shrink_0(),
        )
        .child(
            text(cal.name)
                .flex_1()
                .min_w(px(0.0))
                .text_size(px(12.5))
                .text_color(if shown { Colors::text() } else { Colors::muted() })
                .number_of_lines(1),
        )
        .child(dynamic(move || {
            if hovered.get() {
                let acc_s = acc_solo.clone();
                let cal_s = cal_solo.clone();
                let acc_r = acc_ask.clone();
                let cal_r = cal_ask.clone();
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .flex_shrink_0()
                    .child(
                        view()
                            .px(px(5.0))
                            .py(px(1.5))
                            .rounded(px(4.0))
                            .bg(Colors::chip())
                            .cursor(Cursor::Pointer)
                            .on_press(move || super::solo_calendar(&acc_s, &cal_s))
                            .child(
                                text("Only")
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(Colors::accent()),
                            ),
                    )
                    .when(removable, |v| {
                        v.child(
                            view()
                                .px(px(4.0))
                                .py(px(1.5))
                                .rounded(px(4.0))
                                .cursor(Cursor::Pointer)
                                .test_id(&format!("{prefix}-remove-btn-{cal_r}"))
                                .hover(|h| h.bg(Colors::danger_fill()))
                                .on_press(move || {
                                    super::ui()
                                        .removing_calendar
                                        .set(Some((acc_r.clone(), cal_r.clone())))
                                })
                                .child(icon(icons::CLOSE, 12.0, Colors::danger())),
                        )
                    })
                    .into_element()
            } else if read_only_badge {
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .flex_shrink_0()
                    .child(
                        text("Read")
                            .text_size(px(10.0))
                            .text_color(Colors::faint()),
                    )
                    .when(removable, |v| {
                        let acc_r = acc_ask.clone();
                        let cal_r = cal_ask.clone();
                        v.child(
                            view()
                                .px(px(3.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .cursor(Cursor::Pointer)
                                .test_id(&format!("{prefix}-remove-btn-{cal_r}"))
                                .on_press(move || {
                                    super::ui()
                                        .removing_calendar
                                        .set(Some((acc_r.clone(), cal_r.clone())))
                                })
                                .child(icon(icons::CLOSE, 11.0, Colors::muted())),
                        )
                    })
                    .into_element()
            } else {
                view().into_element()
            }
        }))
}

fn add_calendar_section(prefix: &'static str, acc: &CalendarAccount, open: bool) -> View {
    let st = super::ui();
    let acc_id = acc.id.clone();

    if !open {
        let acc_open = acc_id.clone();
        return view().pt(px(2.0)).child(
            view()
                .h(px(28.0))
                .px(px(8.0))
                .rounded(px(7.0))
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .cursor(Cursor::Pointer)
                .test_id(&format!("{prefix}-add-calendar"))
                .hover(|h| h.bg(Colors::hover()))
                .on_press(move || super::start_add_calendar(acc_open.clone()))
                .child(icon(icons::ADD, 14.0, Colors::accent()))
                .child(
                    text("Add calendar")
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(Colors::accent()),
                ),
        );
    }

    if !acc.list_editable {
        let acc_connect = acc_id.clone();
        return view()
            .p(px(8.0))
            .rounded(px(9.0))
            .bg(Colors::fill())
            .gap(px(6.0))
            .child(
                text("Mailstream needs permission to add and remove Google calendars.")
                    .text_size(px(11.5))
                    .text_color(Colors::muted()),
            )
            .child(
                view()
                    .flex_row()
                    .justify_end()
                    .gap(px(6.0))
                    .child(pill_button(None, "Cancel", false, super::cancel_add_calendar))
                    .child(pill_button(
                        None,
                        if st.connecting_account.get().is_some() {
                            "Waiting…"
                        } else {
                            "Allow…"
                        },
                        true,
                        move || super::connect_calendar(acc_connect.clone()),
                    )),
            );
    }

    view()
        .p(px(8.0))
        .rounded(px(9.0))
        .bg(Colors::fill())
        .border_1()
        .border_color(Colors::line())
        .gap(px(6.0))
        .child(
            input()
                .h(px(28.0))
                .px(px(8.0))
                .rounded(px(6.0))
                .bg(Colors::background())
                .border_1()
                .border_color(Colors::border())
                .text_size(px(12.0))
                .text_color(Colors::text())
                .placeholder_color(Colors::placeholder_hsla)
                .placeholder("Email or calendar ID")
                .value(move || st.add_input.get())
                .on_change(move |v: &str| {
                    st.add_error.set(None);
                    st.add_input.set(v.to_owned());
                })
                .on_submit(move |_: &str| super::submit_add_calendar())
                .test_id(&format!("{prefix}-add-calendar-input")),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_end()
                .gap(px(6.0))
                .child(pill_button(None, "Cancel", false, super::cancel_add_calendar))
                .child(
                    view()
                        .h(px(30.0))
                        .px(px(11.0))
                        .rounded(px(9.0))
                        .bg(Colors::accent())
                        .items_center()
                        .justify_center()
                        .cursor(Cursor::Pointer)
                        .role(AccessibilityRole::Button)
                        .test_id(&format!("{prefix}-add-calendar-confirm"))
                        .hover(|h| h.opacity(0.92))
                        .on_press(super::submit_add_calendar)
                        .child(
                            text(move || if st.add_busy.get() { "Adding…" } else { "Add" })
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(Colors::on_accent()),
                        ),
                ),
        )
        .child(dynamic(move || {
            st.add_error.get().map(|err| {
                text(err)
                    .text_size(px(11.0))
                    .text_color(Colors::danger())
                    .into_element()
            })
        }))
}

/// Shared day header cell (weekday, date, booked-hours load bar; today raised in accent card).
pub fn day_header_cell(day: NaiveDate, is_today: bool, booked_minutes: i64) -> View {
    let load = if is_today || booked_minutes <= 0 {
        0.0_f32
    } else {
        (booked_minutes as f32 / FULL_DAY_MINUTES).clamp(0.15, 1.0)
    };

    let content = view()
        .items_center()
        .gap(px(1.5))
        .child(
            text(day.format("%a").to_string())
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if is_today {
                    Colors::accent()
                } else {
                    Colors::muted()
                }),
        )
        .child(
            text(day.format("%-d").to_string())
                .text_size(px(14.5))
                .font_weight(if is_today {
                    FontWeight::BOLD
                } else {
                    FontWeight::SEMIBOLD
                })
                .text_color(if is_today {
                    Colors::accent()
                } else {
                    Colors::text()
                }),
        )
        .child(
            view()
                .mt(px(2.0))
                .h(px(3.0))
                .w(px(26.0 * load))
                .rounded_full()
                .bg(Colors::accent()),
        );

    let cell = view()
        .h(px(52.0))
        .items_center()
        .justify_center()
        .rounded(px(9.0));

    if !is_today {
        return cell.child(content);
    }
    cell.child(
        view()
            .px(px(11.0))
            .py(px(3.0))
            .rounded(px(9.0))
            .bg(Colors::card())
            .border_1()
            .border_color(Colors::card_border())
            .shadow(card_shadow())
            .child(content),
    )
}

/// Week strip shown above the Agenda list (7 days of current week; clicking jumps to that day).
fn week_strip(today: NaiveDate, events: &[Event]) -> View {
    let days = model::week_days(model::week_of(today));

    view()
        .flex_shrink_0()
        .px(px(12.0))
        .pt(px(8.0))
        .pb(px(4.0))
        .flex_row()
        .gap(px(4.0))
        .child(days.into_iter().map(|day| {
            let placed = model::layout_day(events, 0..events.len(), day);
            let booked = model::booked_minutes(events, &placed);
            view()
                .flex_1()
                .rounded(px(9.0))
                .cursor(Cursor::Pointer)
                .hover(|h| h.bg(Colors::hover()))
                .on_press(move || super::show_day(day))
                .child(day_header_cell(day, day == today, booked))
        }))
}

/// Up Next card shown in Agenda & Day views when a meeting starts within 30 minutes or is ongoing.
pub fn up_next_card(now: DateTime<Local>) -> impl IntoElement {
    let events = super::parsed_events();
    let Some(idx) = model::up_next(&events, now) else {
        return view().into_element();
    };
    let ev = &events[idx];
    let id = ev.item.id.clone();
    let title = ev.item.title.clone();
    let countdown = model::up_next_label(ev, now);
    let url = ev.item.meeting_url.clone();

    view()
        .flex_shrink_0()
        .px(px(12.0))
        .pt(px(6.0))
        .pb(px(4.0))
        .child(
            view()
                .h(px(44.0))
                .px(px(12.0))
                .rounded(px(11.0))
                .bg(Colors::card())
                .border_1()
                .border_color(Colors::selected_rim())
                .shadow(card_shadow())
                .flex_row()
                .items_center()
                .gap(px(9.0))
                .cursor(Cursor::Pointer)
                .test_id("calendar-up-next")
                .hover(|h| h.bg(Colors::half_lifted()))
                .on_press(move || super::open_event(id.clone()))
                .child(view().w(px(8.0)).h(px(8.0)).rounded_full().bg(Colors::accent()))
                .child(
                    text(format!("Up Next · {countdown}"))
                        .flex_shrink_0()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Colors::accent()),
                )
                .child(
                    text(title)
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Colors::text())
                        .number_of_lines(1),
                )
                .when_some(url, |v, u| {
                    let label = format!("Join {}", model::meeting_label(&u));
                    v.child(
                        pill_button(Some(ICON_VIDEO_FILL), label, true, move || {
                            super::open_external_url(u.clone())
                        })
                        .test_id("calendar-up-next-join"),
                    )
                }),
        )
        .into_element()
}

/// Compact notice strip for Day / Week views when any account is unconnected or has a sync error.
pub fn notice_line_strip() -> impl IntoElement {
    let s = store::store();
    let st = super::ui();

    dynamic(move || {
        // Subscribe to dismissal signals
        let _u = st.dismissed_unconnected.get();
        let _e = st.dismissed_errors.get();
        let accounts = s
            .calendar
            .with(|c| c.as_ref().map(|a| a.accounts.clone()).unwrap_or_default());
        let visible: Vec<&CalendarAccount> = accounts
            .iter()
            .filter(|acc| super::account_notice_visible(acc))
            .collect();
        if visible.is_empty() {
            return None;
        }
        let has_error = visible.iter().any(|a| a.granted && a.problem.is_some());
        let first = visible[0];
        let label = if first.label.is_empty() {
            first.id.as_str()
        } else {
            first.label.as_str()
        };
        let msg = if let Some(problem) = first.problem.as_deref().filter(|_| first.granted) {
            format!("{label}: {problem}")
        } else if visible.len() == 1 {
            format!("{label}'s calendar is not connected.")
        } else {
            format!("{} accounts have calendar warnings.", visible.len())
        };
        let connect_id = (!first.granted).then(|| first.id.clone());

        Some(
            view()
                .flex_shrink_0()
                .mx(px(12.0))
                .mt(px(6.0))
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(9.0))
                .bg(if has_error {
                    Colors::danger_fill()
                } else {
                    Colors::accent_soft()
                })
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .test_id("calendar-notice-strip")
                .child(
                    text(msg)
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(12.0))
                        .text_color(if has_error {
                            Colors::danger()
                        } else {
                            Colors::text()
                        })
                        .number_of_lines(1),
                )
                .when_some(connect_id, |v, acc_id| {
                    v.child(pill_button(None, "Connect…", false, move || {
                        super::connect_calendar(acc_id.clone())
                    }))
                })
                .child(icon_button(
                    icons::CLOSE,
                    13.0,
                    Colors::muted(),
                    "Dismiss notice",
                    super::dismiss_all_notices,
                )),
        )
    })
}

/// Full Agenda body: Week strip + Up Next + scrollable 60-day grouped list with notices.
fn agenda_body(today: NaiveDate, now: DateTime<Local>) -> View {
    let s = store::store();
    let st = super::ui();

    let (accounts, loading, events, tz) = s.calendar.with(|cal| match cal {
        Some(agenda) => (
            agenda.accounts.clone(),
            agenda.loading,
            agenda
                .events
                .iter()
                .cloned()
                .filter_map(Event::new)
                .collect::<Vec<_>>(),
            agenda.time_zone.clone(),
        ),
        None => (Vec::new(), false, Vec::new(), String::new()),
    });

    let grouped = model::agenda_days(&events, today);
    let has_cals = accounts.iter().any(|a| a.granted);

    // Subscribe to dismissals and answering map so inline RSVP buttons react immediately.
    let _u = st.dismissed_unconnected.get();
    let _e = st.dismissed_errors.get();
    let answering = st.answering.get();
    let connecting = st.connecting_account.get();

    let mut list_items: Vec<AnyElement> = Vec::new();

    // Account notices (unconnected / fetch failure)
    for acc in &accounts {
        if super::account_notice_visible(acc) {
            list_items.push(agenda_notice_card(acc, connecting.as_deref()).into_element());
        }
    }

    // Grouped day headers + event rows
    for (day, indices) in &grouped {
        let title = model::agenda_title(*day, today);
        let summary = model::day_summary(&events, indices, *day);
        list_items.push(
            view()
                .pt(px(10.0))
                .pb(px(4.0))
                .px(px(4.0))
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    text(title)
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if *day == today {
                            Colors::accent()
                        } else {
                            Colors::muted()
                        }),
                )
                .child(
                    text(summary)
                        .text_size(px(11.5))
                        .text_color(Colors::muted()),
                )
                .into_element(),
        );
        for &idx in indices {
            let ev = &events[idx];
            let acc = accounts.iter().find(|a| a.id == ev.item.account);
            let sending = answering.get(&ev.key).copied();
            let reply = model::reply_state(&ev.item, acc, sending);
            list_items.push(agenda_event_row(ev, *day, now, &accounts, reply).into_element());
        }
    }

    if grouped.is_empty() && !(loading && has_cals) {
        let note = if has_cals {
            format!("Nothing on your calendars in the next {} days", model::DAYS)
        } else {
            "No calendar is connected yet. Connect an account's calendar to show it here.".to_owned()
        };
        list_items.push(
            view()
                .p(px(36.0))
                .items_center()
                .gap(px(8.0))
                .child(icon(icons::CALENDAR, 28.0, Colors::faint()))
                .child(
                    text(note)
                        .text_size(px(13.5))
                        .text_color(Colors::muted()),
                )
                .into_element(),
        );
    }

    view()
        .flex_1()
        .min_h(px(0.0))
        .child(week_strip(today, &events))
        .child(up_next_card(now))
        .child(
            scroll()
                .flex_1()
                .element_ref(&st.agenda_scroll_ref)
                .child(
                    view()
                        .px(px(12.0))
                        .pb(px(20.0))
                        .gap(px(6.0))
                        .child(list_items)
                        .when(!tz.is_empty() && !grouped.is_empty(), |v| {
                            v.child(
                                view().pt(px(8.0)).items_center().child(
                                    text(format!(
                                        "Showing next {} days · {tz}",
                                        model::DAYS
                                    ))
                                    .text_size(px(11.0))
                                    .text_color(Colors::faint()),
                                ),
                            )
                        }),
                ),
        )
}

fn agenda_notice_card(acc: &CalendarAccount, connecting: Option<&str>) -> View {
    let failed = acc.problem.clone().filter(|_| acc.granted);
    let title = if acc.label.is_empty() {
        acc.id.clone()
    } else {
        acc.label.clone()
    };
    let message = match &failed {
        Some(problem) => format!("Could not update: {problem}"),
        None => "Connect this account's calendar to show its events here.".to_owned(),
    };
    let is_err = failed.is_some();
    let acc_connect = acc.id.clone();
    let acc_dismiss = acc.clone();
    let waiting = connecting == Some(acc.id.as_str());

    view()
        .p(px(11.0))
        .rounded(px(11.0))
        .bg(if is_err {
            Colors::danger_fill()
        } else {
            Colors::accent_soft()
        })
        .border_1()
        .border_color(if is_err {
            Colors::danger()
        } else {
            Colors::selected_rim()
        })
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .test_id(&format!("calendar-notice-{}", acc.id))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.0))
                .child(
                    text(title)
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if is_err { Colors::danger() } else { Colors::text() }),
                )
                .child(
                    text(message)
                        .text_size(px(12.0))
                        .text_color(Colors::muted()),
                ),
        )
        .when(!is_err, |v| {
            v.child(pill_button(
                None,
                if waiting {
                    "Waiting for Browser…"
                } else {
                    "Connect Calendar…"
                },
                false,
                move || super::connect_calendar(acc_connect.clone()),
            ))
        })
        .child(icon_button(
            icons::CLOSE,
            14.0,
            Colors::muted(),
            "Dismiss notice",
            move || super::dismiss_account_notice(&acc_dismiss),
        ))
}

fn agenda_event_row(
    ev: &Event,
    day: NaiveDate,
    now: DateTime<Local>,
    accounts: &[CalendarAccount],
    reply: ReplyState,
) -> View {
    let s = store::store();
    let item = &ev.item;
    let id = item.id.clone();
    let id_sel = id.clone();
    let id_border = id.clone();
    let stripe = model::event_color(item, accounts);
    let past = ev.end <= now;
    let declined = ev.declined();

    let starts = !item.all_day && ev.start.date_naive() == day;
    let ends = !item.all_day
        && (ev.end.date_naive() == day || ev.end == model::midnight(model::next_day(day)));
    let (primary_time, secondary_time) = if item.all_day || (!starts && !ends) {
        ("All day".to_owned(), None)
    } else if starts {
        let mins = (ev.end - ev.start).num_minutes().max(0);
        (
            model::clock(ev.start),
            (mins > 0).then(|| model::short_duration(mins)),
        )
    } else {
        (format!("Ends {}", model::clock(ev.end)), None)
    };

    let others = model::others(item);
    let call_label = item.meeting_url.as_deref().map(model::meeting_label);
    let item_for_rsvp = item.clone();

    let mut title_el = text(item.title.clone())
        .text_size(px(13.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(Colors::text())
        .number_of_lines(1);
    if declined {
        title_el = title_el.line_through();
    }

    view()
        .px(px(11.0))
        .py(px(9.0))
        .rounded(px(11.0))
        .border_1()
        .shadow(card_shadow())
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .cursor(Cursor::Pointer)
        .test_id(&format!("calendar-event-row-{}", item.id))
        .when(declined, |v| v.opacity(0.58))
        .when(!declined && past, |v| v.opacity(0.74))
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
        .hover(|h| h.bg(Colors::half_lifted()))
        .on_press(move || super::open_event(id.clone()))
        // Time column
        .child(
            view()
                .w(px(74.0))
                .flex_shrink_0()
                .gap(px(1.5))
                .child(
                    text(primary_time)
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(Colors::text())
                        .number_of_lines(1),
                )
                .when_some(secondary_time, |v, dur| {
                    v.child(
                        text(dur)
                            .text_size(px(11.0))
                            .text_color(Colors::muted())
                            .number_of_lines(1),
                    )
                }),
        )
        // Color bar
        .child(view().w(px(3.5)).h(px(32.0)).rounded_full().bg(stripe))
        // Title + location / video badge
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.5))
                .child(title_el)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .when_some(call_label, |v, svc| {
                            v.child(tag_chip(svc, Colors::accent_soft(), Colors::accent()))
                        })
                        .when_some(item.location.clone(), |v, loc| {
                            v.child(
                                text(loc)
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_size(px(11.5))
                                    .text_color(Colors::muted())
                                    .number_of_lines(1),
                            )
                        }),
                ),
        )
        // Right side: inline RSVP buttons if invited (`needsAction`), else guest avatars / response chip
        .child(if reply.invited {
            view()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .flex_shrink_0()
                .child(model::REPLIES.into_iter().map(move |(val, label)| {
                    let ev_clone = item_for_rsvp.clone();
                    let active = reply.chosen == Some(val);
                    view()
                        .h(px(24.0))
                        .px(px(8.0))
                        .rounded(px(6.5))
                        .bg(if active {
                            Colors::accent()
                        } else {
                            Colors::fill()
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
                        .hover(|h| h.bg(Colors::hover()))
                        .on_press(move || super::respond_to_event(&ev_clone, val))
                        .child(
                            text(label)
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if active {
                                    Colors::on_accent()
                                } else {
                                    Colors::text()
                                }),
                        )
                }))
                .into_element()
        } else if !others.is_empty() {
            let extra = others.len().saturating_sub(3);
            view()
                .flex_row()
                .items_center()
                .gap(px(3.0))
                .flex_shrink_0()
                .child(others.into_iter().take(3).map(|person| {
                    let (email, initials, slot) = model::person_avatar_meta(person);
                    avatars::avatar(&email, &initials, slot, 22.0).into_element()
                }))
                .when(extra > 0, |v| {
                    v.child(
                        text(format!("+{extra}"))
                            .text_size(px(11.0))
                            .text_color(Colors::muted()),
                    )
                })
                .into_element()
        } else if let Some(resp) = item.response.as_deref() {
            let lbl = model::response_label(Some(resp));
            if lbl.is_empty() {
                view().into_element()
            } else {
                let (bg, fg) = match resp {
                    "accepted" | "organizer" => (Colors::chip(), Colors::success()),
                    "tentative" | "needsAction" => (Colors::waiting_fill(), Colors::on_waiting_fill()),
                    _ => (Colors::chip(), Colors::muted()),
                };
                tag_chip(lbl, bg, fg).flex_shrink_0().into_element()
            }
        } else {
            view().into_element()
        })
}
