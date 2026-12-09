//! Settings view wired to `engine().settings()`, `engine().accounts()`, NSH appearance control,
//! and the native NSH 120Hz performance monitor.

use nsh_core::prelude::*;

use crate::design::{Colors, icon, icons, island_shadow, tag_chip};
use crate::engine::{Provider, SettingEntry, SettingValue};
use crate::store::{self, AppearanceChoice};

pub fn settings_view() -> impl IntoElement {
    let s = store::store();

    view()
        .flex_1()
        .rounded(px(14.0))
        .bg(Colors::background())
        .border_1()
        .border_color(Colors::card_border())
        .shadow(island_shadow())
        .overflow_hidden()
        .child(
            view()
                .h(px(46.0))
                .px(px(18.0))
                .flex_row()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(Colors::line())
                .child(
                    text("Settings")
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Colors::text()),
                )
                .child(
                    text("Native Shell (longbridge/nsh) · Shared Mailstream Engine")
                        .text_size(px(11.5))
                        .text_color(Colors::muted()),
                ),
        )
        .child(
            scroll().flex_1().child(
                view()
                    .p(px(20.0))
                    .max_w(px(760.0))
                    .gap(px(18.0))
                    // Appearance & Diagnostics card
                    .child(
                        settings_card(
                            "Appearance & Runtime",
                            "Native macOS AppKit views with CoreText layout and 120Hz display link.",
                        )
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .py(px(6.0))
                                .child(
                                    text("Theme")
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(Colors::text()),
                                )
                                .child(
                                    view()
                                        .flex_row()
                                        .gap(px(4.0))
                                        .p(px(3.0))
                                        .rounded(px(9.0))
                                        .bg(Colors::chip())
                                        .child(appearance_pill("System", AppearanceChoice::System))
                                        .child(appearance_pill("Light", AppearanceChoice::Light))
                                        .child(appearance_pill("Dark", AppearanceChoice::Dark)),
                                ),
                        )
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .py(px(6.0))
                                .border_t_1()
                                .border_color(Colors::line())
                                .child(
                                    view()
                                        .gap(px(2.0))
                                        .child(
                                            text("Performance Monitor (FPS / Main / Core)")
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(Colors::text()),
                                        )
                                        .child(
                                            text("Shows live NSH frame time, drop rate, CPU and memory HUD.")
                                                .text_size(px(11.5))
                                                .text_color(Colors::muted()),
                                        ),
                                )
                                .child(toggle_pill(move || s.fps_on.get(), store::toggle_fps)),
                        ),
                    )
                    // Connected Accounts card
                    .child(
                        settings_card(
                            "Accounts",
                            "Signed-in accounts shared across Mailstream front ends.",
                        )
                        .child(dynamic(move || {
                            let accounts = s.accounts.get();
                            if accounts.is_empty() {
                                return vec![
                                    text("No accounts signed in.")
                                        .text_size(px(12.5))
                                        .text_color(Colors::muted())
                                        .into_element(),
                                ];
                            }
                            accounts
                                .into_iter()
                                .map(|acc| {
                                    let provider = match acc.provider {
                                        Provider::Google => "Google",
                                        Provider::Microsoft => "Microsoft",
                                    };
                                    view()
                                        .py(px(8.0))
                                        .border_t_1()
                                        .border_color(Colors::line())
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            view()
                                                .gap(px(2.0))
                                                .child(
                                                    text(if acc.label.is_empty() {
                                                        acc.id.clone()
                                                    } else {
                                                        format!("{} · {}", acc.label, acc.id)
                                                    })
                                                    .text_size(px(13.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(Colors::text()),
                                                )
                                                .child(
                                                    text(format!(
                                                        "{provider} · Services: {}",
                                                        acc.services.join(", ")
                                                    ))
                                                    .text_size(px(11.5))
                                                    .text_color(Colors::muted()),
                                                ),
                                        )
                                        .child(icon(icons::CHECK_CIRCLE, 16.0, Colors::success()))
                                        .into_element()
                                })
                                .collect()
                        })),
                    )
                    // Engine Settings card
                    .child(
                        settings_card(
                            "Engine Settings (settings.json)",
                            "Changes apply live across the Rust engine and persist to settings.json.",
                        )
                        .child(dynamic(move || {
                            let entries = s
                                .settings
                                .with(|st| st.as_ref().map(|x| x.settings.clone()).unwrap_or_default());
                            if entries.is_empty() {
                                return vec![
                                    text("Loading engine settings…")
                                        .text_size(px(12.5))
                                        .text_color(Colors::muted())
                                        .into_element(),
                                ];
                            }
                            entries
                                .into_iter()
                                .take(14)
                                .map(|entry| setting_row(entry).into_element())
                                .collect()
                        })),
                    ),
            ),
        )
}

fn settings_card(title: &'static str, subtitle: &'static str) -> View {
    view()
        .p(px(16.0))
        .rounded(px(12.0))
        .bg(Colors::fill())
        .border_1()
        .border_color(Colors::line())
        .gap(px(8.0))
        .child(
            view()
                .gap(px(2.0))
                .child(
                    text(title)
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Colors::text()),
                )
                .child(
                    text(subtitle)
                        .text_size(px(12.0))
                        .text_color(Colors::muted()),
                ),
        )
}

fn appearance_pill(label: &'static str, choice: AppearanceChoice) -> View {
    let s = store::store();
    view()
        .h(px(26.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .items_center()
        .justify_center()
        .cursor(Cursor::Pointer)
        .bg(move || {
            if s.appearance.get() == choice {
                Colors::background()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .on_press(move || store::set_appearance(choice))
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(Colors::text()),
        )
}

fn toggle_pill(is_on: impl Fn() -> bool + Copy + 'static, on_toggle: impl Fn() + 'static) -> View {
    view()
        .w(px(40.0))
        .h(px(22.0))
        .p(px(2.0))
        .rounded_full()
        .cursor(Cursor::Pointer)
        .flex_row()
        .items_center()
        .bg(move || if is_on() { Colors::accent() } else { Colors::border() })
        .on_press(on_toggle)
        .child(
            view()
                .w(px(18.0))
                .h(px(18.0))
                .rounded_full()
                .bg(Colors::on_accent())
                .ml(move || if is_on() { px(18.0) } else { px(0.0) }),
        )
}

fn setting_row(entry: SettingEntry) -> View {
    let key = entry.key.clone();
    let summary = entry.summary.clone();

    let control: AnyElement = match entry.value {
        SettingValue::Flag { enabled } => {
            let k = key.clone();
            toggle_pill(move || enabled, move || {
                store::set_bool_setting(k.clone(), !enabled);
            })
            .into_element()
        }
        SettingValue::Text { text: current } if !entry.choices.is_empty() => {
            let choices = entry.choices.clone();
            view()
                .flex_row()
                .gap(px(4.0))
                .child(choices.into_iter().map(move |choice| {
                    let selected = choice == current;
                    let k = key.clone();
                    let next = choice.clone();
                    view()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .cursor(Cursor::Pointer)
                        .bg(if selected { Colors::accent() } else { Colors::background() })
                        .on_press(move || store::set_choice_setting(k.clone(), next.clone()))
                        .child(
                            text(choice)
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if selected {
                                    Colors::on_accent()
                                } else {
                                    Colors::text()
                                }),
                        )
                }))
                .into_element()
        }
        other => tag_chip(other.typed(), Colors::background(), Colors::muted()).into_element(),
    };

    view()
        .py(px(8.0))
        .border_t_1()
        .border_color(Colors::line())
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(14.0))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(1.5))
                .child(
                    text(entry.key)
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(Colors::text()),
                )
                .child(
                    text(summary)
                        .text_size(px(11.5))
                        .text_color(Colors::muted())
                        .number_of_lines(2),
                ),
        )
        .child(control)
}
