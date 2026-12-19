//! Smart Category & Topic Label editor popover modeled on `GPUI/src/ui/tags.rs` and
//! `GPUI/src/state/tags.rs`.
//!
//! Lets the user reassign Smart Category (`People` / `Notifications` / `Newsletters` /
//! `Invitations`) and add or remove Topic Labels (with live filtering over existing labels and
//! creation of new ones) for one or several conversations in a single undoable engine call.

use std::collections::HashMap;

use nsh_base::input;
use nsh_core::prelude::*;

use crate::design::{Colors, avatar_color, icon, icon_button, icons, popover_shadow};
use crate::engine::{self, Category, Conversation};
use crate::store;

const PANEL_WIDTH: f32 = 308.0;
const TOP_DEFAULT: f32 = 72.0;
const MAX_OFFERED: usize = 8;

const ALL_CATEGORIES: [Category; 4] = [
    Category::People,
    Category::Notification,
    Category::Newsletter,
    Category::Invitation,
];

#[derive(Clone, Debug, PartialEq)]
pub struct TagEditorTarget {
    pub ids: Vec<String>,
    pub position: Option<(f32, f32)>,
}

#[derive(Clone)]
struct TagEditorStore {
    open: Signal<Option<TagEditorTarget>>,
    input: Signal<String>,
}

impl Default for TagEditorStore {
    fn default() -> Self {
        Self {
            open: signal(None),
            input: signal(String::new()),
        }
    }
}

fn tag_store() -> TagEditorStore {
    global::<TagEditorStore>().get_untracked()
}

pub fn is_open() -> bool {
    tag_store().open.get_untracked().is_some()
}

pub fn open_for(ids: Vec<String>, position: Option<(f32, f32)>) {
    if ids.is_empty() {
        return;
    }
    let ts = tag_store();
    batch(|| {
        ts.input.set(String::new());
        ts.open.set(Some(TagEditorTarget { ids, position }));
    });
}

pub fn close() {
    let ts = tag_store();
    batch(|| {
        ts.open.set(None);
        ts.input.set(String::new());
    });
}

/// Stable accent color for a topic label dot (matching GPUI's `topic_color`).
pub fn topic_color(label: &str) -> AdaptiveColor {
    let slot = mailstream::stable_slot(&label.to_ascii_lowercase(), mailstream::AVATAR_SLOTS);
    avatar_color(slot)
}

pub fn category_icon(category: Category) -> &'static str {
    match category {
        Category::People => icons::PERSON,
        Category::Notification => icons::NOTIFICATIONS,
        Category::Newsletter => icons::NEWSPAPER,
        Category::Invitation => icons::CALENDAR,
    }
}

pub fn category_accent(category: Category) -> AdaptiveColor {
    match category {
        Category::Notification => Colors::accent(),
        Category::Newsletter => Colors::star(),
        Category::Invitation => Colors::waiting(),
        Category::People => Colors::success(),
    }
}

fn category_key(category: Category) -> &'static str {
    match category {
        Category::People => "people",
        Category::Notification => "notification",
        Category::Newsletter => "newsletter",
        Category::Invitation => "invitation",
    }
}

fn tag_targets(ids: &[String]) -> Vec<Conversation> {
    let s = store::store();
    // Subscribe to conversation & thread updates so the editor reflects optimistic edits live.
    let list = s.conversations.get();
    let search = s.search_results.get();
    let held = s.waiting_held.get();
    let thread = s.active_thread.get();

    ids.iter()
        .filter_map(|id| {
            list.iter()
                .find(|c| c.id == *id)
                .or_else(|| search.iter().find(|c| c.id == *id))
                .or_else(|| held.values().flatten().find(|c| c.id == *id))
                .cloned()
                .or_else(|| {
                    thread
                        .as_ref()
                        .filter(|t| t.conversation.id == *id)
                        .map(|t| t.conversation.clone())
                })
        })
        .collect()
}

fn known_labels() -> Vec<String> {
    let s = store::store();
    let mut counts: HashMap<String, usize> = HashMap::new();
    s.conversations.with(|list| {
        for conv in list {
            for label in &conv.labels {
                *counts.entry(label.clone()).or_default() += 1;
            }
        }
    });
    s.search_results.with(|list| {
        for conv in list {
            for label in &conv.labels {
                *counts.entry(label.clone()).or_default() += 1;
            }
        }
    });
    let mut labels: Vec<(String, usize)> = counts.into_iter().collect();
    labels.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    labels.into_iter().map(|(label, _)| label).collect()
}

enum TagChange {
    Category(Category),
    AddLabel(String),
    RemoveLabel(String),
}

fn apply_category(ids: Vec<String>, category: Category) {
    let targets: Vec<Conversation> = ids
        .iter()
        .filter_map(|id| store::find_conversation(id))
        .filter(|c| c.category != Some(category))
        .collect();
    change_tags(targets, TagChange::Category(category));
}

fn apply_add_label(ids: Vec<String>, raw_label: String) {
    let label = raw_label.trim().to_owned();
    if label.is_empty() {
        return;
    }
    let targets: Vec<Conversation> = ids
        .iter()
        .filter_map(|id| store::find_conversation(id))
        .filter(|c| {
            c.category.is_some()
                && mailstream::edited_labels(&c.labels, std::slice::from_ref(&label), &[])
                    != c.labels
        })
        .collect();
    tag_store().input.set(String::new());
    change_tags(targets, TagChange::AddLabel(label));
}

fn apply_remove_label(ids: Vec<String>, label: String) {
    let targets: Vec<Conversation> = ids
        .iter()
        .filter_map(|id| store::find_conversation(id))
        .filter(|c| c.labels.contains(&label))
        .collect();
    change_tags(targets, TagChange::RemoveLabel(label));
}

fn change_tags(targets: Vec<Conversation>, change: TagChange) {
    if targets.is_empty() {
        return;
    }

    let before: HashMap<String, (Option<Category>, bool, Vec<String>)> = targets
        .iter()
        .map(|c| (c.id.clone(), (c.category, c.waiting, c.labels.clone())))
        .collect();

    for conv in &targets {
        let id = conv.id.as_str();
        match &change {
            TagChange::Category(cat) => {
                store::mutate_conversation_by_id(id, |c| {
                    c.category = Some(*cat);
                    if *cat == Category::Newsletter {
                        c.waiting = false;
                    }
                });
            }
            TagChange::AddLabel(label) => {
                store::mutate_conversation_by_id(id, |c| {
                    c.labels = mailstream::edited_labels(
                        &c.labels,
                        std::slice::from_ref(label),
                        &[],
                    );
                });
            }
            TagChange::RemoveLabel(label) => {
                store::mutate_conversation_by_id(id, |c| {
                    c.labels = mailstream::edited_labels(
                        &c.labels,
                        &[],
                        std::slice::from_ref(label),
                    );
                });
            }
        }
    }

    let ids: Vec<String> = targets.into_iter().map(|c| c.id).collect();
    let count = ids.len();
    let (toast_msg, failure_prefix) = match &change {
        TagChange::Category(cat) => {
            let label = engine::category_label(*cat);
            (
                if count == 1 {
                    format!("Moved to {label}")
                } else {
                    format!("Moved {count} conversations to {label}")
                },
                "Couldn't change category",
            )
        }
        TagChange::AddLabel(label) => (
            if count == 1 {
                format!("Labeled “{label}”")
            } else {
                format!("Labeled {count} conversations “{label}”")
            },
            "Couldn't add label",
        ),
        TagChange::RemoveLabel(label) => (
            if count == 1 {
                format!("Removed “{label}”")
            } else {
                format!("Removed “{label}” from {count} conversations")
            },
            "Couldn't remove label",
        ),
    };

    let (category_arg, add_arg, remove_arg) = match change {
        TagChange::Category(cat) => (Some(category_key(cat).to_owned()), None, None),
        TagChange::AddLabel(label) => (None, Some(vec![label]), None),
        TagChange::RemoveLabel(label) => (None, None, Some(vec![label])),
    };

    store::spawn_app(async move {
        match engine::engine()
            .tag(ids.clone(), category_arg, None, None, add_arg, remove_arg)
            .await
        {
            Ok(res) => {
                if !res.failed.is_empty() {
                    for f in &res.failed {
                        if let Some((cat, waiting, labels)) = before.get(&f.id) {
                            store::mutate_conversation_by_id(&f.id, |c| {
                                c.category = *cat;
                                c.waiting = *waiting;
                                c.labels = labels.clone();
                            });
                        }
                    }
                    let msg = res
                        .failed
                        .first()
                        .map(|f| f.message.as_str())
                        .unwrap_or("unknown error");
                    store::show_toast(format!("{failure_prefix}: {msg}"), None, true);
                } else {
                    store::show_toast(toast_msg, res.undo, false);
                }
            }
            Err(err) => {
                for (id, (cat, waiting, labels)) in before {
                    store::mutate_conversation_by_id(&id, |c| {
                        c.category = cat;
                        c.waiting = waiting;
                        c.labels = labels.clone();
                    });
                }
                store::show_toast(format!("{failure_prefix}: {err}"), None, true);
            }
        }
    });
}

/// Floating Tag & Category Editor overlay mounted at the root shell.
pub fn tag_editor_overlay() -> impl IntoElement {
    let ts = tag_store();

    dynamic(move || {
        let editor = ts.open.get()?;
        let ids = editor.ids.clone();
        if ids.is_empty() {
            return None;
        }

        let win = window();
        let safe = safe_area();
        let win_w = if win.width.0 > 0.0 { win.width.0 } else { 1240.0 };
        let win_h = if win.height.0 > 0.0 { win.height.0 } else { 800.0 };
        let min_left = safe.left.0 + 8.0;
        let min_top = safe.top.0 + 8.0;
        let panel_w = PANEL_WIDTH.min((win_w - safe.left.0 - safe.right.0 - 16.0).max(200.0));
        let max_left = (win_w - safe.right.0 - panel_w - 8.0).max(min_left);
        let max_top = (win_h - safe.bottom.0 - 320.0).max(min_top);
        let (left, top) = match editor.position {
            Some((x, y)) => (x.clamp(min_left, max_left), y.clamp(min_top, max_top)),
            None => (
                ((win_w - panel_w) / 2.0).clamp(min_left, max_left),
                TOP_DEFAULT.max(min_top),
            ),
        };

        let ids_title = ids.clone();
        let ids_wait = ids.clone();
        let ids_cats = ids.clone();
        let ids_held = ids.clone();
        let ids_submit = ids.clone();
        let ids_offers = ids;
        Some(
            view()
                .absolute()
                .inset_0()
                .bg(AdaptiveColor::TRANSPARENT)
                .test_id("tag-editor-overlay")
                // Click outside closes the popover.
                .on_press(close)
                .child(
                    view()
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(panel_w))
                        .p(px(14.0))
                        .rounded(px(14.0))
                        .bg(Colors::background())
                        .border_1()
                        .border_color(Colors::border())
                        .shadow(popover_shadow())
                        .gap(px(12.0))
                        .test_id("tag-editor")
                        // Stop presses inside the card from dismissing the backdrop.
                        .on_press(|| {})
                        // Title row
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    text(move || {
                                        let targets = tag_targets(&ids_title);
                                        match &targets[..] {
                                            [] => "Tags".to_owned(),
                                            [one] if one.title.is_empty() && one.subject.is_empty() => {
                                                "(no subject)".to_owned()
                                            }
                                            [one] if !one.title.is_empty() => one.title.clone(),
                                            [one] => one.subject.clone(),
                                            many => format!("{} conversations", many.len()),
                                        }
                                    })
                                    .flex_1()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(Colors::text())
                                    .number_of_lines(1),
                                )
                                .child(icon_button(
                                    icons::CLOSE,
                                    14.0,
                                    Colors::muted(),
                                    "Close tag editor",
                                    close,
                                )),
                        )
                        // Top-level Waiting on you resolve/mark toggle
                        .child(dynamic(move || {
                            let targets = tag_targets(&ids_wait);
                            let any_waiting = targets.iter().any(|c| c.waiting);
                            let wait_ids: Vec<String> = if any_waiting {
                                targets
                                    .iter()
                                    .filter(|c| c.waiting)
                                    .map(|c| c.id.clone())
                                    .collect()
                            } else {
                                targets
                                    .iter()
                                    .filter(|c| c.can_mark_waiting())
                                    .map(|c| c.id.clone())
                                    .collect()
                            };
                            if wait_ids.is_empty() {
                                return None;
                            }
                            Some(
                                view()
                                    .h(px(34.0))
                                    .px(px(10.0))
                                    .rounded(px(8.0))
                                    .border_1()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .cursor(Cursor::Pointer)
                                    .test_id("tag-waiting-toggle")
                                    .label(if any_waiting {
                                        "Resolve Waiting on you"
                                    } else {
                                        "Mark as Waiting on you"
                                    })
                                    .role(AccessibilityRole::Button)
                                    .bg(if any_waiting {
                                        Colors::waiting_fill()
                                    } else {
                                        Colors::background()
                                    })
                                    .border_color(if any_waiting {
                                        Colors::waiting()
                                    } else {
                                        Colors::border()
                                    })
                                    .hover(|st| st.bg(Colors::hover()))
                                    .active(|st| st.bg(Colors::pressed()))
                                    .on_press(move || {
                                        store::set_waiting_many(wait_ids.clone(), !any_waiting);
                                    })
                                    .child(icon(
                                        if any_waiting {
                                            icons::CHECK_CIRCLE
                                        } else {
                                            icons::SCHEDULE
                                        },
                                        16.0,
                                        if any_waiting {
                                            Colors::on_waiting_fill()
                                        } else {
                                            Colors::glyph()
                                        },
                                    ))
                                    .child(
                                        text(if any_waiting {
                                            "Resolve Waiting on you"
                                        } else {
                                            "Mark as Waiting on you"
                                        })
                                        .flex_1()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if any_waiting {
                                            Colors::on_waiting_fill()
                                        } else {
                                            Colors::text()
                                        }),
                                    ),
                            )
                        }))
                        // Category picker (reactive to target categories without unmounting input)
                        .child(
                            view()
                                .gap(px(6.0))
                                .child(
                                    text("Category")
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(Colors::muted()),
                                )
                                .child(dynamic(move || {
                                    let targets = tag_targets(&ids_cats);
                                    let chosen = targets.first().and_then(|first| {
                                        first.category.filter(|cat| {
                                            targets.iter().all(|c| c.category == Some(*cat))
                                        })
                                    });
                                    let make_cat_button = |cat: Category| {
                                        let on = chosen == Some(cat);
                                        let accent = category_accent(cat);
                                        let ids = ids_cats.clone();
                                        let key = category_key(cat);
                                        view()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .h(px(32.0))
                                            .px(px(10.0))
                                            .rounded(px(8.0))
                                            .border_1()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(7.0))
                                            .cursor(Cursor::Pointer)
                                            .test_id(&format!("tag-category-{key}"))
                                            .bg(if on {
                                                Colors::accent_soft()
                                            } else {
                                                Colors::background()
                                            })
                                            .border_color(if on { accent } else { Colors::border() })
                                            .hover(|st| st.bg(Colors::hover()))
                                            .on_press(move || apply_category(ids.clone(), cat))
                                            .child(icon(category_icon(cat), 15.0, accent))
                                            .child(
                                                text(engine::category_label(cat))
                                                    .flex_1()
                                                    .text_size(px(12.5))
                                                    .font_weight(if on {
                                                        FontWeight::SEMIBOLD
                                                    } else {
                                                        FontWeight::MEDIUM
                                                    })
                                                    .text_color(Colors::text())
                                                    .number_of_lines(1),
                                            )
                                            .when(on, |v| v.child(icon(icons::CHECK, 13.0, accent)))
                                    };
                                    view()
                                        .gap(px(6.0))
                                        .child(
                                            view()
                                                .flex_row()
                                                .gap(px(6.0))
                                                .child(make_cat_button(ALL_CATEGORIES[0]))
                                                .child(make_cat_button(ALL_CATEGORIES[1])),
                                        )
                                        .child(
                                            view()
                                                .flex_row()
                                                .gap(px(6.0))
                                                .child(make_cat_button(ALL_CATEGORIES[2]))
                                                .child(make_cat_button(ALL_CATEGORIES[3])),
                                        )
                                })),
                        )
                        // Topic labels editor (input stays mounted across keystrokes!)
                        .child(
                            view()
                                .gap(px(8.0))
                                .child(
                                    text("Labels")
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(Colors::muted()),
                                )
                                .child(dynamic(move || {
                                    let targets = tag_targets(&ids_held);
                                    let mut current: Vec<String> = Vec::new();
                                    for label in targets.iter().flat_map(|c| &c.labels) {
                                        if !current.contains(label) {
                                            current.push(label.clone());
                                        }
                                    }
                                    let ids_rm = ids_held.clone();
                                    (!current.is_empty()).then(|| {
                                        view().flex_row().flex_wrap().gap(px(6.0)).child(
                                            current.into_iter().map(move |label| {
                                                let dot_color = topic_color(&label);
                                                let ids = ids_rm.clone();
                                                let label_rm = label.clone();
                                                view()
                                                    .h(px(24.0))
                                                    .pl(px(8.0))
                                                    .pr(px(4.0))
                                                    .rounded_full()
                                                    .bg(Colors::chip())
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(5.0))
                                                    .child(
                                                        view()
                                                            .w(px(6.0))
                                                            .h(px(6.0))
                                                            .rounded_full()
                                                            .bg(dot_color),
                                                    )
                                                    .child(
                                                        text(label.clone())
                                                            .text_size(px(11.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(Colors::text()),
                                                    )
                                                    .child(
                                                        view()
                                                            .w(px(16.0))
                                                            .h(px(16.0))
                                                            .rounded_full()
                                                            .items_center()
                                                            .justify_center()
                                                            .cursor(Cursor::Pointer)
                                                            .test_id(&format!(
                                                                "tag-remove-{}",
                                                                label.to_lowercase()
                                                            ))
                                                            .hover(|st| st.bg(Colors::hover()))
                                                            .on_press(move || {
                                                                apply_remove_label(
                                                                    ids.clone(),
                                                                    label_rm.clone(),
                                                                )
                                                            })
                                                            .child(icon(
                                                                icons::CLOSE,
                                                                11.0,
                                                                Colors::muted(),
                                                            )),
                                                    )
                                            }),
                                        )
                                    })
                                }))
                                .child(
                                    input()
                                        .h(px(30.0))
                                        .px(px(9.0))
                                        .rounded(px(8.0))
                                        .bg(Colors::fill())
                                        .border_1()
                                        .border_color(Colors::border())
                                        .text_size(px(12.5))
                                        .text_color(Colors::text())
                                        .placeholder_color(Colors::placeholder_hsla)
                                        .placeholder("Add or filter label…")
                                        .value(move || ts.input.get())
                                        .on_change(move |v: &str| ts.input.set(v.to_owned()))
                                        .on_submit(move |v: &str| {
                                            apply_add_label(ids_submit.clone(), v.to_owned())
                                        })
                                        .test_id("tag-input"),
                                )
                                .child(dynamic(move || {
                                    let targets = tag_targets(&ids_offers);
                                    let tagged = targets.iter().any(|c| c.category.is_some());
                                    if !tagged {
                                        return text("Pick a category first: labels go with it.")
                                            .text_size(px(11.0))
                                            .text_color(Colors::muted())
                                            .into_element();
                                    }
                                    let mut current: Vec<String> = Vec::new();
                                    for label in targets.iter().flat_map(|c| &c.labels) {
                                        if !current.contains(label) {
                                            current.push(label.clone());
                                        }
                                    }
                                    let raw_typed = ts.input.get();
                                    let trimmed = raw_typed.trim().to_owned();
                                    let typed_lower = trimmed.to_lowercase();
                                    let offered: Vec<String> = known_labels()
                                        .into_iter()
                                        .filter(|label| {
                                            !current.contains(label)
                                                && label.to_lowercase().contains(&typed_lower)
                                        })
                                        .take(MAX_OFFERED)
                                        .collect();
                                    let can_create = !trimmed.is_empty()
                                        && !current.iter().any(|l| l.eq_ignore_ascii_case(&trimmed))
                                        && !offered.iter().any(|l| l.eq_ignore_ascii_case(&trimmed));
                                    let ids_create = ids_offers.clone();
                                    let ids_pick = ids_offers.clone();
                                    let create_label = trimmed;

                                    view()
                                        .gap(px(8.0))
                                        .when(!offered.is_empty() || can_create, |v| {
                                            v.child(
                                                view()
                                                    .flex_row()
                                                    .flex_wrap()
                                                    .gap(px(6.0))
                                                    .when(can_create, |v| {
                                                        let new_label = create_label.clone();
                                                        let ids = ids_create.clone();
                                                        v.child(
                                                            view()
                                                                .h(px(24.0))
                                                                .px(px(8.0))
                                                                .rounded_full()
                                                                .bg(Colors::accent_soft())
                                                                .border_1()
                                                                .border_color(Colors::accent())
                                                                .flex_row()
                                                                .items_center()
                                                                .gap(px(4.0))
                                                                .cursor(Cursor::Pointer)
                                                                .test_id("tag-create")
                                                                .on_press(move || {
                                                                    apply_add_label(
                                                                        ids.clone(),
                                                                        new_label.clone(),
                                                                    )
                                                                })
                                                                .child(icon(
                                                                    icons::ADD,
                                                                    12.0,
                                                                    Colors::accent(),
                                                                ))
                                                                .child(
                                                                    text(format!(
                                                                        "Add “{create_label}”"
                                                                    ))
                                                                    .text_size(px(11.5))
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(Colors::accent()),
                                                                ),
                                                        )
                                                    })
                                                    .child(offered.into_iter().map(move |label| {
                                                        let dot_color = topic_color(&label);
                                                        let ids = ids_pick.clone();
                                                        let label_add = label.clone();
                                                        view()
                                                            .h(px(24.0))
                                                            .px(px(8.0))
                                                            .rounded_full()
                                                            .bg(Colors::chip())
                                                            .flex_row()
                                                            .items_center()
                                                            .gap(px(5.0))
                                                            .cursor(Cursor::Pointer)
                                                            .test_id(&format!(
                                                                "tag-offer-{}",
                                                                label.to_lowercase()
                                                            ))
                                                            .hover(|st| st.bg(Colors::hover()))
                                                            .on_press(move || {
                                                                apply_add_label(
                                                                    ids.clone(),
                                                                    label_add.clone(),
                                                                )
                                                            })
                                                            .child(
                                                                view()
                                                                    .w(px(6.0))
                                                                    .h(px(6.0))
                                                                    .rounded_full()
                                                                    .bg(dot_color),
                                                            )
                                                            .child(
                                                                text(label)
                                                                    .text_size(px(11.5))
                                                                    .text_color(Colors::text()),
                                                            )
                                                    })),
                                            )
                                        })
                                        .child(
                                            text("Two at most: a new label comes first and replaces the second.")
                                                .text_size(px(11.0))
                                                .text_color(Colors::muted()),
                                        )
                                        .into_element()
                                })),
                        ),
                ),
        )
    })
}
