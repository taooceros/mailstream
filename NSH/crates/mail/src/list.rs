//! Virtualized conversation list island modeled 1:1 on `GPUI/src/ui/list.rs`, `toolbar.rs`,
//! `split.rs`, and `state/selection.rs`:
//! full-height warm tray island with floating `[Refresh | Compose]` capsule (or bulk selection
//! action bar when conversations are multi-selected), embedded search bar, account connection
//! notice, high-density two-line rows with real avatars, clickable topic chips, row right-click
//! menus, keyboard focus cursor, layered Smart Bundle overlay, and draggable split resize handle.

use std::collections::HashSet;
use std::sync::LazyLock;

use nsh_base::input;
use nsh_core::keymap::Modifiers;
use nsh_core::prelude::*;

use mailstream_nsh_core::design::{
    Colors, account_color, card_shadow, icon, icon_button, icons, island_shadow, tag_chip, tonal,
};
use mailstream_nsh_core::engine::{self, Conversation, SettingEntry, SettingValue};
use mailstream_nsh_core::store::{self, MailListRow, MailboxTarget};
use mailstream_nsh_core::swipe;
use mailstream_nsh_core::{avatars, glass, tags};
use crate::menu;

const LIST_WIDTH_KEY: &str = "gpui.listWidth";
pub const SPLIT_GAP: f32 = 10.0;
pub const MIN_LIST_WIDTH: f32 = 300.0;
pub const MIN_DETAIL_WIDTH: f32 = 380.0;
const GRIP_WIDTH: f32 = 4.0;
const GRIP_HEIGHT: f32 = 36.0;

#[derive(Clone, Copy)]
struct WidthShares {
    default: f32,
    least: f32,
    most: f32,
}

fn list_width_shares() -> WidthShares {
    static SHARES: LazyLock<WidthShares> = LazyLock::new(|| {
        let defaults: Vec<SettingEntry> = mailstream::setting_defaults();
        if let Some(entry) = defaults.iter().find(|e| e.key == LIST_WIDTH_KEY)
            && let SettingValue::Number { value } = entry.default_value
        {
            let default = value as f32 / 1000.0;
            let least = entry.minimum.unwrap_or(100) as f32 / 1000.0;
            let most = entry.maximum.unwrap_or(900) as f32 / 1000.0;
            return WidthShares {
                default,
                least,
                most,
            };
        }
        WidthShares {
            default: 0.40,
            least: 0.15,
            most: 0.85,
        }
    });
    *SHARES
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SelectionScope {
    mailbox: MailboxTarget,
    bundle: Option<store::SmartBundle>,
    search_active: bool,
}

fn current_scope() -> SelectionScope {
    let s = store::store();
    SelectionScope {
        mailbox: s.mailbox.get_untracked(),
        bundle: s.open_bundle.get_untracked(),
        search_active: s.search_active.get_untracked(),
    }
}

fn current_scope_tracked() -> SelectionScope {
    let s = store::store();
    SelectionScope {
        mailbox: s.mailbox.get(),
        bundle: s.open_bundle.get(),
        search_active: s.search_active.get(),
    }
}

/// Multi-selection state matching `GPUI/src/state/selection.rs`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    scope: Option<SelectionScope>,
    ids: HashSet<String>,
    anchor: Option<String>,
    base: HashSet<String>,
}

impl Selection {
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.ids.contains(id)
    }

    /// ⌘-click on `id`: toggles membership; the first ⌘-click also keeps `current`.
    pub fn toggle(&mut self, id: &str, current: Option<&str>) {
        if self.ids.is_empty()
            && let Some(curr) = current.filter(|curr| *curr != id && !is_bundle_key(curr))
        {
            self.ids.insert(curr.to_owned());
        }
        if !self.ids.remove(id) {
            self.ids.insert(id.to_owned());
        }
        self.anchor = Some(id.to_owned());
        self.base = self.ids.clone();
    }

    /// ⇧-click or ⇧↑/↓ to `to`: selects the contiguous run from anchor (else `current`, else `to`).
    pub fn extend(&mut self, to: &str, current: Option<&str>, lines: &[String]) {
        if self
            .anchor
            .as_ref()
            .is_none_or(|anchor| !lines.contains(anchor))
        {
            let seed = current
                .filter(|c| lines.iter().any(|l| l == c))
                .unwrap_or(to)
                .to_owned();
            self.anchor = Some(seed);
            self.base = HashSet::new();
        }
        let anchor = self.anchor.as_deref().unwrap_or(to);
        let (Some(from), Some(until)) = (
            lines.iter().position(|l| l == anchor),
            lines.iter().position(|l| l == to),
        ) else {
            return;
        };
        let run = &lines[from.min(until)..=from.max(until)];
        self.ids = self
            .base
            .iter()
            .cloned()
            .chain(run.iter().cloned())
            .collect();
    }

    pub fn select_all(&mut self, lines: &[String]) {
        self.ids = lines.iter().cloned().collect();
        self.base = self.ids.clone();
    }

    pub fn clear(&mut self) {
        self.ids.clear();
        self.base.clear();
        self.anchor = None;
    }

    pub fn retain(&mut self, lines: &[String]) {
        let listed: HashSet<&str> = lines.iter().map(String::as_str).collect();
        self.ids.retain(|id| listed.contains(id.as_str()));
        self.base.retain(|id| listed.contains(id.as_str()));
        if self
            .anchor
            .as_deref()
            .is_some_and(|anchor| !listed.contains(anchor))
        {
            self.anchor = None;
        }
    }
}

fn is_bundle_key(id: &str) -> bool {
    id.starts_with("bundle:")
}

fn bundle_key(bundle: store::SmartBundle) -> String {
    bundle.key()
}

fn parse_bundle_key(key: &str) -> Option<store::SmartBundle> {
    store::SmartBundle::parse_key(key)
}

#[derive(Clone)]
struct ListUiState {
    selection: Signal<Selection>,
    search_input_ref: Signal<Option<ElementRef>>,
    dismissed_notice: Signal<Option<String>>,
    split_share: Signal<f32>,
    split_loaded: Signal<bool>,
    split_dragging: Signal<bool>,
    split_drag_start: Signal<Option<(f32, f32)>>,
}

impl Default for ListUiState {
    fn default() -> Self {
        Self {
            selection: signal(Selection::default()),
            search_input_ref: signal(None),
            dismissed_notice: signal(None),
            split_share: signal(list_width_shares().default),
            split_loaded: signal(false),
            split_dragging: signal(false),
            split_drag_start: signal(None),
        }
    }
}

fn ui_state() -> ListUiState {
    global::<ListUiState>().get_untracked()
}

/// Visible selectable conversation IDs in order for the active list or open Smart Bundle.
fn visible_conversation_ids() -> Vec<String> {
    let s = store::store();
    if let Some(bundle) = s.open_bundle.get_untracked() {
        return s.conversations.with_untracked(|list| {
            list.iter()
                .filter(|c| bundle.matches(c))
                .map(|c| c.id.clone())
                .collect()
        });
    }
    store::build_mail_rows()
        .into_iter()
        .filter_map(|row| match row {
            MailListRow::Conversation(c) => Some(c.id),
            _ => None,
        })
        .collect()
}

/// All navigable row keys in order (bundles + conversations) for `j`/`k` keyboard navigation.
fn navigable_row_ids() -> Vec<String> {
    let s = store::store();
    if let Some(bundle) = s.open_bundle.get_untracked() {
        return s.conversations.with_untracked(|list| {
            list.iter()
                .filter(|c| bundle.matches(c))
                .map(|c| c.id.clone())
                .collect()
        });
    }
    store::build_mail_rows()
        .into_iter()
        .filter_map(|row| match row {
            MailListRow::Bundle { bundle, .. } => Some(bundle_key(bundle)),
            MailListRow::Conversation(c) => Some(c.id),
            MailListRow::SectionHeader { .. } => None,
        })
        .collect()
}

fn active_selection_count_tracked() -> usize {
    let scope = current_scope_tracked();
    ui_state().selection.with(|sel| {
        if sel.scope.as_ref() == Some(&scope) {
            sel.len()
        } else {
            0
        }
    })
}

/// Whether `id` is currently part of the active multi-selection.
pub fn is_multi_selected(id: &str) -> bool {
    let scope = current_scope();
    ui_state()
        .selection
        .with_untracked(|sel| sel.scope.as_ref() == Some(&scope) && sel.contains(id))
}

fn is_multi_selected_tracked(id: &str) -> bool {
    let scope = current_scope_tracked();
    ui_state()
        .selection
        .with(|sel| sel.scope.as_ref() == Some(&scope) && sel.contains(id))
}

/// Selected conversation IDs in display order (empty when no multi-selection is active).
pub fn selected_ids() -> Vec<String> {
    let scope = current_scope();
    let visible = visible_conversation_ids();
    ui_state().selection.with_untracked(|sel| {
        if sel.scope.as_ref() != Some(&scope) || sel.is_empty() {
            return Vec::new();
        }
        visible
            .into_iter()
            .filter(|id| sel.contains(id))
            .collect()
    })
}

fn selected_ids_tracked() -> Vec<String> {
    let scope = current_scope_tracked();
    let s = store::store();
    let visible: Vec<String> = if let Some(bundle) = s.open_bundle.get() {
        s.conversations
            .get()
            .into_iter()
            .filter(|c| bundle.matches(c))
            .map(|c| c.id)
            .collect()
    } else {
        store::build_mail_rows()
            .into_iter()
            .filter_map(|row| match row {
                MailListRow::Conversation(c) => Some(c.id),
                _ => None,
            })
            .collect()
    };
    ui_state().selection.with(|sel| {
        if sel.scope.as_ref() != Some(&scope) || sel.is_empty() {
            return Vec::new();
        }
        visible
            .into_iter()
            .filter(|id| sel.contains(id))
            .collect()
    })
}

/// Clears any active multi-selection; returns `true` if something was cleared.
pub fn clear_selection() -> bool {
    let st = ui_state();
    let had = st.selection.with_untracked(|sel| !sel.is_empty());
    if had {
        st.selection.update(Selection::clear);
    }
    had
}

/// Selects every conversation in the active list or open bundle (`⌘A`).
pub fn select_all_visible() {
    let lines = visible_conversation_ids();
    if lines.is_empty() {
        return;
    }
    let scope = current_scope();
    ui_state().selection.update(|sel| {
        sel.scope = Some(scope);
        sel.select_all(&lines);
    });
}

/// Toggles multi-selection on `id` directly (used by avatar tap / ⌘-click).
pub fn toggle_row_selection(id: &str) {
    if is_bundle_key(id) {
        return;
    }
    let scope = current_scope();
    let st = ui_state();
    let s = store::store();
    let current = s
        .focused_id
        .get_untracked()
        .or_else(|| s.selected_id.get_untracked());
    let lines = visible_conversation_ids();
    st.selection.update(|sel| {
        if sel.scope.as_ref() != Some(&scope) {
            *sel = Selection {
                scope: Some(scope),
                ..Selection::default()
            };
        }
        sel.retain(&lines);
        sel.toggle(id, current.as_deref());
    });
    s.focused_id.set(Some(id.to_owned()));
}

fn handle_row_press(id: &str, modifiers: Modifiers) {
    blur_search();
    let secondary = modifiers.cmd || modifiers.ctrl;
    let picking = secondary || modifiers.shift;
    let st = ui_state();
    let s = store::store();
    if !picking {
        if st.selection.with_untracked(|sel| !sel.is_empty()) {
            st.selection.update(Selection::clear);
        }
        if s.focused_id.with_untracked(|cur| cur.as_deref() != Some(id)) {
            s.focused_id.set(Some(id.to_owned()));
        }
        store::select_conversation(id.to_owned());
        return;
    }

    let scope = current_scope();
    let lines = visible_conversation_ids();
    let current = s
        .focused_id
        .get_untracked()
        .or_else(|| s.selected_id.get_untracked())
        .filter(|c| lines.contains(c));

    st.selection.update(|sel| {
        if sel.scope.as_ref() != Some(&scope) {
            *sel = Selection {
                scope: Some(scope),
                ..Selection::default()
            };
        }
        sel.retain(&lines);
        if modifiers.shift {
            sel.extend(id, current.as_deref(), &lines);
        } else {
            sel.toggle(id, current.as_deref());
        }
    });
    s.focused_id.set(Some(id.to_owned()));
}

/// Moves the keyboard cursor by `delta` (`+1` for `j`/`down`, `-1` for `k`/`up`).
/// When `extend_selection` is true (`⇧↓`/`⇧↑`), extends the multi-selection range.
pub fn move_focus(delta: isize, extend_selection: bool) {
    let st = ui_state();
    let s = store::store();
    let lines = if extend_selection {
        visible_conversation_ids()
    } else {
        navigable_row_ids()
    };
    if lines.is_empty() {
        return;
    }

    let current = s
        .focused_id
        .get_untracked()
        .or_else(|| s.selected_id.get_untracked());

    let next_idx = match current.as_deref().and_then(|c| lines.iter().position(|id| id == c)) {
        Some(pos) => (pos as isize + delta).clamp(0, (lines.len() - 1) as isize) as usize,
        None => {
            if delta >= 0 {
                0
            } else {
                lines.len() - 1
            }
        }
    };
    let next_id = lines[next_idx].clone();

    if extend_selection {
        let scope = current_scope();
        st.selection.update(|sel| {
            if sel.scope.as_ref() != Some(&scope) {
                *sel = Selection {
                    scope: Some(scope),
                    ..Selection::default()
                };
            }
            sel.extend(&next_id, current.as_deref(), &lines);
        });
    } else {
        st.selection.update(Selection::clear);
    }

    s.focused_id.set(Some(next_id));
}

/// Opens the currently focused conversation or Smart Bundle (`Enter` / `o`).
pub fn open_focused() {
    let st = ui_state();
    let s = store::store();
    let target = s
        .focused_id
        .get_untracked()
        .or_else(|| s.selected_id.get_untracked())
        .or_else(|| navigable_row_ids().into_iter().next());
    let Some(id) = target else {
        return;
    };
    s.focused_id.set(Some(id.clone()));
    if let Some(cat) = parse_bundle_key(&id) {
        store::open_bundle(cat);
    } else {
        st.selection.update(Selection::clear);
        store::select_conversation(id);
    }
}

/// Conversation IDs targeted by a keyboard shortcut: multi-selection if non-empty, else focused or
/// open conversation.
pub fn action_target_ids() -> Vec<String> {
    let picked = selected_ids();
    if !picked.is_empty() {
        return picked;
    }
    let s = store::store();
    let candidate = s
        .focused_id
        .get_untracked()
        .filter(|id| !is_bundle_key(id) && store::find_conversation(id).is_some())
        .or_else(|| s.selected_id.get_untracked());
    candidate.into_iter().collect()
}

/// Reactive version of [`action_target_ids`] for desktop menu item enablement and labels.
pub fn action_target_ids_tracked() -> Vec<String> {
    let picked = selected_ids_tracked();
    if !picked.is_empty() {
        return picked;
    }
    let s = store::store();
    let candidate = s
        .focused_id
        .get()
        .filter(|id| !is_bundle_key(id) && store::find_conversation(id).is_some())
        .or_else(|| s.selected_id.get());
    candidate.into_iter().collect()
}

/// Focuses the mail list search input (`/` or `mod+f` shortcut).
pub fn focus_search() {
    if let Some(r) = ui_state().search_input_ref.get_untracked() {
        r.focus();
    }
}

/// Removes keyboard focus from the search input so mail-list shortcuts resume immediately.
pub fn blur_search() {
    if let Some(r) = ui_state().search_input_ref.get_untracked() {
        r.blur();
    }
    store::store().search_focused.set(false);
}

/// Computes the clamped mail list width in split mode given available `mail_width` beside sidebar.
pub fn split_list_width(mail_width: f32) -> f32 {
    let st = ui_state();
    // Synchronize once from persisted `gpui.listWidth` setting when settings arrive.
    if !st.split_loaded.get_untracked()
        && let Some(SettingEntry {
            value: SettingValue::Number { value },
            ..
        }) = store::setting_entry(LIST_WIDTH_KEY)
    {
        let shares = list_width_shares();
        st.split_share
            .set((value as f32 / 1000.0).clamp(shares.least, shares.most));
        st.split_loaded.set(true);
    }

    let share = st.split_share.get();
    let max_list = MIN_LIST_WIDTH.max(mail_width - SPLIT_GAP - MIN_DETAIL_WIDTH);
    (share * mail_width).clamp(MIN_LIST_WIDTH, max_list)
}

/// Resets the split width back to engine default and persists the reset.
pub fn reset_split_width() {
    let shares = list_width_shares();
    ui_state().split_share.set(shares.default);
    store::reset_setting(LIST_WIDTH_KEY.to_owned());
}

/// Draggable split divider between the mail list and reading pane (`GPUI/src/split.rs`).
pub fn split_handle(mail_width_fn: impl Fn() -> f32 + Copy + 'static) -> View {
    let st = ui_state();
    let hovered = signal(false);

    view()
        .w(px(SPLIT_GAP))
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .cursor(Cursor::ColResize)
        .test_id("list-split")
        .on_mouse_enter(move |_: &MouseEvent| hovered.set(true))
        .on_mouse_leave(move |_: &MouseEvent| hovered.set(false))
        .on_press(move |e: &PressEvent| {
            if e.clicks >= 2 {
                reset_split_width();
            }
        })
        .claim_touches(TouchClaim::on_start())
        .on_responder_grant(move |e: &ResponderEvent| {
            let mail_w = mail_width_fn();
            let cur_w = split_list_width(mail_w);
            st.split_dragging.set(true);
            st.split_drag_start.set(Some((cur_w, e.page.x.0)));
        })
        .on_responder_move(move |e: &ResponderEvent| {
            let Some((start_w, start_x)) = st.split_drag_start.get_untracked() else {
                return;
            };
            let mail_w = mail_width_fn();
            if mail_w <= 1.0 {
                return;
            }
            let shares = list_width_shares();
            let max_list = MIN_LIST_WIDTH.max(mail_w - SPLIT_GAP - MIN_DETAIL_WIDTH);
            let next_w = (start_w + (e.page.x.0 - start_x)).clamp(MIN_LIST_WIDTH, max_list);
            let next_share = (next_w / mail_w).clamp(shares.least, shares.most);
            st.split_share.set(next_share);
        })
        .on_responder_release(move |_: &ResponderEvent| {
            if st.split_dragging.get_untracked() {
                st.split_dragging.set(false);
                st.split_drag_start.set(None);
                st.split_loaded.set(true);
                let thousandths = (st.split_share.get_untracked() * 1000.0).round() as i64;
                store::set_number_setting(LIST_WIDTH_KEY.to_owned(), thousandths);
            }
        })
        .on_responder_terminate(move |_: &ResponderEvent| {
            st.split_dragging.set(false);
            st.split_drag_start.set(None);
        })
        .child(dynamic(move || {
            let dragging = st.split_dragging.get();
            let hover = hovered.get();
            if !dragging && !hover {
                return None;
            }
            let opacity = if dragging { 0.85 } else { 0.42 };
            Some(
                view()
                    .w(px(GRIP_WIDTH))
                    .h(px(GRIP_HEIGHT))
                    .rounded_full()
                    .bg(Colors::muted().opacity(opacity)),
            )
        }))
}


fn bundle_icon(bundle: store::SmartBundle) -> &'static str {
    match bundle {
        store::SmartBundle::Category(category) => tags::category_icon(category),
        store::SmartBundle::Categorizing => icons::SCHEDULE,
    }
}

fn bundle_accent(bundle: store::SmartBundle) -> AdaptiveColor {
    match bundle {
        store::SmartBundle::Category(category) => tags::category_accent(category),
        store::SmartBundle::Categorizing => Colors::muted(),
    }
}

/// Main mail list island (full window height, with Smart Bundle overlay layer above it).
pub fn mail_list_island() -> View {
    let s = store::store();
    let rows = computed(store::build_mail_rows);
    let is_empty = computed(move || rows.with(|r| r.is_empty()));
    let list_ref = element_ref();
    let list_scroll_ref = list_ref.clone();
    let last_scroll_scope = signal((
        s.mailbox.get_untracked(),
        s.search_active.get_untracked(),
    ));
    effect(move || {
        let scope = (s.mailbox.get(), s.search_active.get());
        if last_scroll_scope.get_untracked() != scope {
            last_scroll_scope.set(scope);
            list_scroll_ref.scroll_to_offset(px(0.0), false);
        }
    });
    mailstream_nsh_core::bench::attach_list(
        &list_ref,
        move || {
            rows.with_untracked(|list| {
                list.iter()
                    .filter_map(|r| match r {
                        MailListRow::Conversation(c) => Some(c.id.clone()),
                        _ => None,
                    })
                    .collect()
            })
        },
        |id| handle_row_press(id, Modifiers::default()),
    );
    view()
        .flex_1()
        .min_w(move || {
            if mailstream_nsh_core::layout::is_compact() {
                px(0.0)
            } else {
                px(MIN_LIST_WIDTH)
            }
        })
        .rounded(mailstream_nsh_core::layout::island_radius)
        .bg(Colors::tray())
        .border(mailstream_nsh_core::layout::island_border)
        .border_color(Colors::card_border())
        .when(!mailstream_nsh_core::layout::is_mobile(), |v| v.shadow(island_shadow()))
        .overflow_hidden()
        .relative()
        .child(
            // Underlying list column (stays mounted while a Smart Bundle layer sits above it;
            // swipe right exits active Search back to the main list).
            swipe::swipe_back_page(
                "search-swipe",
                move || s.search_active.get() && s.open_bundle.get().is_none(),
                || 420.0,
                false,
                || {
                    blur_search();
                    store::clear_search();
                },
                view()
                    .flex_1()
                    .child(dynamic(move || {
                        if active_selection_count_tracked() > 0 && s.open_bundle.get().is_none() {
                            selection_bar().into_element()
                        } else {
                            list_header().into_element()
                        }
                    }))
                    .child(search_bar())
                    .child(account_notice_banner())
                    .child(
                    view().flex_1().child(
                        when(
                            move || is_empty.get(),
                            move || {
                                view().flex_1().child(dynamic(move || {
                                    let loading = s.loading_list.get();
                                    let err = s.list_error.get();
                                    if let Some(msg) = err {
                                        return empty_state("Could not load mail", msg);
                                    }
                                    if loading {
                                        return empty_state(
                                            "Loading…",
                                            "Reading from local Turso cache",
                                        );
                                    }
                                    let title = if s.search_active.get() {
                                        "No matches"
                                    } else {
                                        "No conversations"
                                    };
                                    let detail = if s.search_active.get() {
                                        "Try a different keyword or sender."
                                    } else {
                                        "All caught up in this mailbox."
                                    };
                                    empty_state(title, detail)
                                }))
                            },
                        )
                        .otherwise(move || {
                            list(
                                move || rows.with(|r| r.len()),
                                move |at| mail_row_cell(rows, at),
                            )
                            .element_ref(&list_ref)
                            .key_at(move |i| {
                                rows.with(|r| r.get(i).map(MailListRow::key).unwrap_or_default())
                            })
                            .estimated_item_size(|| {
                                if mailstream_nsh_core::layout::is_touch_compact() {
                                    px(92.0)
                                } else {
                                    px(62.0)
                                }
                            })
                            .content_padding_x(|| {
                                if mailstream_nsh_core::layout::is_touch_compact() {
                                    px(0.0)
                                } else {
                                    px(6.0)
                                }
                            })
                            .content_padding_y(px(4.0))
                            .load_more_threshold(1.5)
                            .on_load_more(|| store::load_more_mail(store::PagedView::List, false))
                            .footer(load_more_footer(store::PagedView::List))
                            .flex_1()
                            .test_id("mail-list")
                        }),
                    ),
                    ),
            ),
        )
        // Layered Smart Bundle sheet floating above the inbox list.
        .child(dynamic(move || s.open_bundle.get().map(bundle_layer)))
}

/// Bulk action bar shown in place of the title row when conversations are multi-selected.
fn selection_bar() -> View {
    let picked_ids = selected_ids_tracked();
    let picked: Vec<Conversation> = picked_ids
        .iter()
        .filter_map(|id| store::find_conversation(id))
        .collect();
    let count = picked.len();
    let any_unread = picked.iter().any(|c| c.unread);
    let all_starred = !picked.is_empty() && picked.iter().all(|c| c.starred);
    let any_waiting = picked.iter().any(|c| c.waiting);
    let waitable: Vec<String> = if any_waiting {
        picked
            .iter()
            .filter(|c| c.waiting)
            .map(|c| c.id.clone())
            .collect()
    } else {
        picked
            .iter()
            .filter(|c| c.can_mark_waiting())
            .map(|c| c.id.clone())
            .collect()
    };
    let archivable: Vec<String> = picked
        .iter()
        .filter(|c| c.can_archive())
        .map(|c| c.id.clone())
        .collect();
    let restorable: Vec<String> = picked
        .iter()
        .filter(|c| c.can_restore())
        .map(|c| c.id.clone())
        .collect();

    let ids_read = picked_ids.clone();
    let ids_star = picked_ids.clone();
    let ids_tag = picked_ids.clone();
    let ids_trash = picked_ids;

    view()
        .h(px(50.0))
        .px(px(12.0))
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .window_drag(true)
        .test_id("selection-bar")
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .window_drag(false)
                .child(
                    view()
                        .w(px(30.0))
                        .h(px(30.0))
                        .rounded(px(8.0))
                        .items_center()
                        .justify_center()
                        .cursor(Cursor::Pointer)
                        .test_id("selection-clear")
                        .label("Clear Selection")
                        .role(AccessibilityRole::Button)
                        .hover(|st| st.bg(Colors::hover()))
                        .on_press(|| {
                            clear_selection();
                        })
                        .child(icon(icons::CLOSE, 16.0, Colors::glyph())),
                )
                .child(
                    text(format!("{count} selected"))
                        .text_size(px(14.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(Colors::text())
                        .number_of_lines(1),
                ),
        )
        .child(
            glass::capsule(view())
                .h(px(34.0))
                .px(px(4.0))
                .rounded_full()
                .border_1()
                .border_color(Colors::card_border())
                .shadow(card_shadow())
                .flex_row()
                .items_center()
                .gap(px(2.0))
                .window_drag(false)
                .child(bar_icon(
                    "selection-read",
                    if any_unread {
                        icons::MARK_READ
                    } else {
                        icons::MARK_UNREAD
                    },
                    Colors::glyph(),
                    if any_unread {
                        "Mark as Read"
                    } else {
                        "Mark as Unread"
                    },
                    move || store::set_read_many(ids_read.clone(), any_unread),
                ))
                .child(bar_icon(
                    "selection-star",
                    if all_starred {
                        icons::STAR_FILL
                    } else {
                        icons::STAR
                    },
                    if all_starred {
                        Colors::star()
                    } else {
                        Colors::glyph()
                    },
                    if all_starred { "Unstar" } else { "Star" },
                    move || store::set_starred_many(ids_star.clone(), !all_starred),
                ))
                .when(!waitable.is_empty(), |v| {
                    let wait_ids = waitable.clone();
                    v.child(bar_icon(
                        "selection-waiting",
                        if any_waiting {
                            icons::CHECK_CIRCLE
                        } else {
                            icons::SCHEDULE
                        },
                        if any_waiting {
                            Colors::waiting()
                        } else {
                            Colors::glyph()
                        },
                        if any_waiting {
                            "Resolve Waiting on you"
                        } else {
                            "Mark as Waiting on You"
                        },
                        move || store::set_waiting_many(wait_ids.clone(), !any_waiting),
                    ))
                })
                .child(bar_icon(
                    "selection-tag",
                    icons::LABEL,
                    Colors::glyph(),
                    "Tag…",
                    move || tags::open_for(ids_tag.clone(), None),
                ))
                .when(!archivable.is_empty(), |v| {
                    let ids = archivable.clone();
                    v.child(bar_icon(
                        "selection-archive",
                        icons::ARCHIVE,
                        Colors::glyph(),
                        "Archive",
                        move || {
                            clear_selection();
                            store::archive_many(ids.clone());
                        },
                    ))
                })
                .when(archivable.is_empty() && !restorable.is_empty(), |v| {
                    let ids = restorable.clone();
                    v.child(bar_icon(
                        "selection-restore",
                        icons::MOVE_INBOX,
                        Colors::glyph(),
                        "Move to Inbox",
                        move || {
                            clear_selection();
                            store::restore_many(ids.clone());
                        },
                    ))
                })
                .child(bar_icon(
                    "selection-trash",
                    icons::DELETE,
                    Colors::glyph(),
                    "Move to Trash",
                    move || {
                        clear_selection();
                        store::trash_many(ids_trash.clone());
                    },
                )),
        )
}

fn bar_icon(
    tid: &'static str,
    svg_raw: &'static str,
    tint: AdaptiveColor,
    label: &'static str,
    on_press: impl Fn() + 'static,
) -> View {
    view()
        .w(px(28.0))
        .h(px(28.0))
        .rounded_full()
        .items_center()
        .justify_center()
        .cursor(Cursor::Pointer)
        .test_id(tid)
        .label(label)
        .role(AccessibilityRole::Button)
        .hover(|st| st.bg(Colors::hover()))
        .active(|st| st.bg(Colors::pressed()))
        .on_press(on_press)
        .child(icon(svg_raw, 15.5, tint))
}

/// Account connection problem banner (matching `GPUI/src/ui/list.rs::render_account_notice`).
fn account_notice_banner() -> impl IntoElement {
    let s = store::store();
    let st = ui_state();

    dynamic(move || {
        let status = s.status.get()?;
        let target = s.mailbox.get();
        let failing: Vec<(String, String, String, bool)> = status
            .accounts
            .iter()
            .filter(|acc| match &target {
                MailboxTarget::AccountFolder { account, .. } => *account == acc.id,
                MailboxTarget::Unified(_) => true,
            })
            .filter_map(|acc| {
                let prob = acc.problem.as_ref()?;
                let name = if acc.label.is_empty() {
                    acc.id.clone()
                } else {
                    acc.label.clone()
                };
                Some((acc.id.clone(), name, prob.clone(), acc.needs_reauth))
            })
            .collect();

        if failing.is_empty() {
            return None;
        }
        let reauth: Vec<&(String, String, String, bool)> =
            failing.iter().filter(|(_, _, _, needs)| *needs).collect();
        let reauthing = s.reauthing_account.get();

        let (msg, action_label, action_tid, action_busy, reauth_target): (
            String,
            &'static str,
            &'static str,
            bool,
            Option<Option<String>>,
        ) = if reauth.len() == 1 {
            let (id, name, _, _) = reauth[0];
            let busy = reauthing.as_deref() == Some(id.as_str());
            (
                format!("{name} needs to sign in again"),
                if busy { "Signing in…" } else { "Sign In Again" },
                "account-notice-reauth",
                busy,
                Some(Some(id.clone())),
            )
        } else if reauth.len() > 1 {
            (
                format!("{} accounts need to sign in again", reauth.len()),
                "Open Settings",
                "account-notice-reauth",
                false,
                Some(None),
            )
        } else {
            let (_, name, problem, _) = &failing[0];
            let msg = if failing.len() == 1 {
                format!("{name} can't connect: {problem}")
            } else {
                format!("{} accounts can't connect", failing.len())
            };
            (msg, "Try Again", "account-notice-retry", false, None)
        };

        if st.dismissed_notice.get().as_deref() == Some(msg.as_str()) {
            return None;
        }
        let dismiss_msg = msg.clone();

        let mut action_btn = view()
            .px(px(7.0))
            .py(px(2.0))
            .rounded(px(6.0))
            .test_id(action_tid)
            .child(
                text(action_label)
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if action_busy {
                        Colors::muted()
                    } else {
                        Colors::accent()
                    }),
            );
        if !action_busy {
            action_btn = action_btn
                .cursor(Cursor::Pointer)
                .hover(|st| st.bg(Colors::hover()))
                .on_press(move || match &reauth_target {
                    Some(Some(acc_id)) => store::reauth_account(acc_id.clone()),
                    Some(None) => store::select_section(mailstream_nsh_core::store::Section::Settings),
                    None => store::refresh_all(),
                });
        }

        Some(
            view()
                .px(px(12.0))
                .pb(px(8.0))
                .child(
                    view()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(9.0))
                        .bg(Colors::danger_fill())
                        .border_1()
                        .border_color(Colors::danger().opacity(0.35))
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .test_id("account-notice")
                        .child(icon(icons::REPORT, 14.0, Colors::danger()))
                        .child(
                            text(msg)
                                .flex_1()
                                .text_size(px(11.5))
                                .text_color(Colors::text())
                                .number_of_lines(1),
                        )
                        .child(action_btn)
                        .child(
                            view()
                                .w(px(20.0))
                                .h(px(20.0))
                                .rounded_full()
                                .items_center()
                                .justify_center()
                                .cursor(Cursor::Pointer)
                                .hover(|st| st.bg(Colors::hover()))
                                .on_press(move || {
                                    st.dismissed_notice.set(Some(dismiss_msg.clone()))
                                })
                                .child(icon(icons::CLOSE, 12.0, Colors::muted())),
                        ),
                ),
        )
    })
}


/// GPUI-style island title row: draggable top band, mailbox title + unread count, and a floating
/// capsule holding Refresh and Compose.
fn list_header() -> View {
    let s = store::store();
    let touch = mailstream_nsh_core::layout::is_touch_compact();

    view()
        .h(if touch { px(56.0) } else { px(50.0) })
        .px(if touch { px(16.0) } else { px(14.0) })
        .flex_row()
        .items_center()
        .justify_between()
        .window_drag(true)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(if touch { px(10.0) } else { px(8.0) })
                .flex_1()
                .min_w(px(0.0))
                .window_drag(false)
                .child(dynamic(move || {
                    let touch = mailstream_nsh_core::layout::is_touch_compact();
                    let btn_sz = if touch { 38.0 } else { 30.0 };
                    let icon_sz = if touch { 21.0 } else { 17.0 };
                    if s.search_active.get() {
                        Some(
                            icon_button(
                                icons::CHEVRON_LEFT,
                                if touch { 22.0 } else { 18.0 },
                                Colors::glyph(),
                                "Back",
                                || {
                                    blur_search();
                                    store::clear_search();
                                },
                            )
                            .w(px(btn_sz))
                            .h(px(btn_sz)),
                        )
                    } else if mailstream_nsh_core::layout::is_compact() {
                        Some(
                            icon_button(
                                icons::SIDEBAR,
                                icon_sz,
                                Colors::glyph(),
                                "Show Sidebar",
                                swipe::toggle_compact_drawer,
                            )
                            .w(px(btn_sz))
                            .h(px(btn_sz))
                            .test_id("mail-compact-menu"),
                        )
                    } else {
                        None
                    }
                }))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(if touch { px(2.0) } else { px(1.0) })
                        .child(
                            text(move || {
                                if s.search_active.get() {
                                    "Search".to_owned()
                                } else {
                                    s.mailbox.get().title()
                                }
                            })
                            .text_size(if touch { px(20.0) } else { px(15.0) })
                            .font_weight(FontWeight::BOLD)
                            .text_color(Colors::text())
                            .number_of_lines(1),
                        )
                        .child(
                            text(move || {
                                if s.search_active.get() {
                                    format!("“{}”", s.search_query.get())
                                } else {
                                    let unread = s.conversations.with(|c| {
                                        c.iter().filter(|conv| conv.unread).count()
                                    });
                                    let total = s.conversations.with(|c| c.len());
                                    let more = s.next_cursor.with(|n| n.is_some());
                                    let suffix = if more { "+" } else { "" };
                                    if unread > 0 {
                                        format!("{unread} unread · {total}{suffix} threads")
                                    } else {
                                        format!("{total}{suffix} threads")
                                    }
                                }
                            })
                            .text_size(if touch { px(12.5) } else { px(11.0) })
                            .text_color(Colors::muted())
                            .number_of_lines(1),
                        ),
                ),
        )
        // Floating toolbar capsule (`GPUI/src/ui/toolbar.rs`: Refresh + Compose), in glass on
        // macOS 26 (`glass::capsule`).
        .child(
            glass::capsule(view())
                .h(if touch { px(40.0) } else { px(34.0) })
                .px(if touch { px(5.0) } else { px(4.0) })
                .rounded_full()
                .border_1()
                .border_color(Colors::card_border())
                .shadow(card_shadow())
                .flex_row()
                .items_center()
                .gap(if touch { px(4.0) } else { px(2.0) })
                .window_drag(false)
                .child(
                    icon_button(
                        icons::REFRESH,
                        if touch { 19.0 } else { 16.0 },
                        Colors::glyph(),
                        "Get New Mail",
                        store::refresh_all,
                    )
                    .test_id("refresh-mail")
                    .w(if touch { px(34.0) } else { px(30.0) })
                    .h(if touch { px(34.0) } else { px(30.0) }),
                )
                .child(
                    view()
                        .w(if touch { px(34.0) } else { px(30.0) })
                        .h(if touch { px(34.0) } else { px(30.0) })
                        .rounded(px(8.0))
                        .items_center()
                        .justify_center()
                        .cursor(Cursor::Pointer)
                        .test_id("compose-button")
                        .label("New Message")
                        .role(AccessibilityRole::Button)
                        .hover(|st| st.bg(Colors::hover()))
                        .active(|st| st.bg(Colors::pressed()))
                        .on_press(store::open_compose_new)
                        .child(icon(
                            icons::COMPOSE,
                            if touch { 19.0 } else { 16.0 },
                            Colors::glyph(),
                        )),
                ),
        )
}

fn search_bar() -> View {
    let s = store::store();
    let touch = mailstream_nsh_core::layout::is_touch_compact();
    let input_handle = element_ref();
    ui_state().search_input_ref.set(Some(input_handle));

    view()
        .px(if touch { px(16.0) } else { px(12.0) })
        .pb(if touch { px(10.0) } else { px(8.0) })
        .child(
            view()
                .h(if touch { px(44.0) } else { px(32.0) })
                .px(if touch { px(14.0) } else { px(10.0) })
                .rounded(if touch { px(22.0) } else { px(9.0) })
                .bg(Colors::background())
                .border_1()
                .border_color(Colors::card_border())
                .flex_row()
                .items_center()
                .gap(if touch { px(10.0) } else { px(7.0) })
                .child(icon(
                    icons::SEARCH,
                    if touch { 18.0 } else { 15.0 },
                    Colors::muted(),
                ))
                .child(
                    input()
                        .element_ref(&input_handle)
                        .flex_1()
                        .h(if touch { px(36.0) } else { px(28.0) })
                        .text_size(if touch { px(15.0) } else { px(12.5) })
                        .text_color(Colors::text())
                        .placeholder_color(Colors::placeholder_hsla)
                        .placeholder("Search mail…")
                        .return_key_type(ReturnKeyType::Search)
                        .value(move || s.search_query.get())
                        .on_focus(move || s.search_focused.set(true))
                        .on_blur(move || s.search_focused.set(false))
                        .on_change(move |v: &str| store::run_search(v.to_owned()))
                        .on_submit(move |v: &str| store::run_search(v.to_owned()))
                        .test_id("search-input"),
                )
                .child(dynamic(move || {
                    (!s.search_query.get().is_empty()).then(|| {
                        icon_button(
                            icons::CLOSE,
                            if touch { 17.0 } else { 14.0 },
                            Colors::muted(),
                            "Clear search",
                            || {
                                blur_search();
                                store::clear_search();
                            },
                        )
                    })
                })),
        )
}

fn hidden_inline_style() -> nsh_core::element::Style {
    thread_local! {
        static HIDDEN: nsh_core::element::Style =
            nsh_core::element::Style::from(nsh_core::element::StyleRefinement::default().hidden());
    }
    HIDDEN.with(Clone::clone)
}

fn weight_inline_style(weight: FontWeight) -> nsh_core::element::Style {
    thread_local! {
        static BOLD: nsh_core::element::Style = nsh_core::element::Style::from(
            nsh_core::element::StyleRefinement::default().font_weight(FontWeight::BOLD),
        );
        static SEMIBOLD: nsh_core::element::Style = nsh_core::element::Style::from(
            nsh_core::element::StyleRefinement::default().font_weight(FontWeight::SEMIBOLD),
        );
        static MEDIUM: nsh_core::element::Style = nsh_core::element::Style::from(
            nsh_core::element::StyleRefinement::default().font_weight(FontWeight::MEDIUM),
        );
        static NORMAL: nsh_core::element::Style = nsh_core::element::Style::from(
            nsh_core::element::StyleRefinement::default().font_weight(FontWeight::NORMAL),
        );
    }
    match weight {
        FontWeight::BOLD => BOLD.with(Clone::clone),
        FontWeight::SEMIBOLD => SEMIBOLD.with(Clone::clone),
        FontWeight::MEDIUM => MEDIUM.with(Clone::clone),
        _ => NORMAL.with(Clone::clone),
    }
}

fn mail_row_cell(rows: Memo<Vec<MailListRow>>, at: Position) -> impl IntoElement {
    let s = store::store();
    let has_rule = computed(move || {
        let idx = at.index();
        rows.with(|list| {
            matches!(
                list.get(idx + 1),
                Some(MailListRow::Conversation(_) | MailListRow::Bundle { .. })
            )
        })
    });
    let touch_mode = computed(mailstream_nsh_core::layout::is_touch_compact);

    view().child(dynamic(move || {
        if touch_mode.get() {
            let row_data = computed(move || {
                let idx = at.index();
                rows.with(|list| list.get(idx).cloned())
            });
            return view()
                .child(dynamic(move || {
                    let rule = has_rule.get();
                    match row_data.get() {
                        Some(MailListRow::SectionHeader {
                            title,
                            count,
                            waiting,
                            ..
                        }) => section_header_row(title, count, waiting).into_element(),
                        Some(MailListRow::Bundle {
                            bundle,
                            count,
                            unread,
                            senders,
                            latest_when,
                        }) => bundle_row(bundle, count, unread, senders, latest_when, rule)
                            .into_element(),
                        Some(MailListRow::Conversation(c)) => {
                            if !s.search_active.get() && s.open_bundle.get().is_none() {
                                let id = c.id.clone();
                                let unread = c.unread;
                                let starred = c.starred;
                                let can_archive = c.can_archive();
                                swipe::swipeable_row(
                                    id,
                                    unread,
                                    starred,
                                    can_archive,
                                    move || !s.search_active.get() && s.open_bundle.get().is_none(),
                                    conversation_row(c, rule),
                                )
                                .into_element()
                            } else {
                                conversation_row(c, rule).into_element()
                            }
                        }
                        None => view().into_element(),
                    }
                }))
                .into_element();
        }

        // Desktop: keep the recycled conversation row + swipe wrapper AND section header mounted
        // in-place (hidden via `Display::None` when inactive) so scrolling across section headers
        // never tears down or rebuilds native NSViews.
        let is_conv = computed(move || {
            let idx = at.index();
            rows.with(|list| matches!(list.get(idx), Some(MailListRow::Conversation(_))))
        });
        let is_section = computed(move || {
            let idx = at.index();
            rows.with(|list| matches!(list.get(idx), Some(MailListRow::SectionHeader { .. })))
        });
        let is_bundle = computed(move || {
            let idx = at.index();
            rows.with(|list| matches!(list.get(idx), Some(MailListRow::Bundle { .. })))
        });
        let conv = computed(move || {
            let idx = at.index();
            rows.with(|list| match list.get(idx) {
                Some(MailListRow::Conversation(c)) => Some(c.clone()),
                _ => None,
            })
        });
        let meta = computed(move || {
            conv.with(|opt| {
                opt.as_ref().map(|c| swipe::SwipeRowMeta {
                    id: c.id.clone(),
                    unread: c.unread,
                    starred: c.starred,
                    can_archive: c.can_archive(),
                })
            })
        });

        let conv_view = swipe::swipeable_row_recycled(
            meta,
            move || is_conv.get() && !s.search_active.get() && s.open_bundle.get().is_none(),
            recycled_conversation_row(conv, has_rule),
        )
        .state_inline_style(move || {
            if is_conv.get() {
                nsh_core::element::Style::default()
            } else {
                hidden_inline_style()
            }
        });

        // Section header mounted lazily on first encounter in this slot, then updated in place.
        let section_mounted = signal(false);
        effect(move || {
            if is_section.get() && !section_mounted.get_untracked() {
                section_mounted.set(true);
            }
        });
        let section_view = dynamic(move || {
            if !section_mounted.get() {
                return None;
            }
            let sec_title = computed(move || {
                let idx = at.index();
                rows.with(|list| match list.get(idx) {
                    Some(MailListRow::SectionHeader { title, .. }) => title.clone(),
                    _ => String::new(),
                })
            });
            let sec_count = computed(move || {
                let idx = at.index();
                rows.with(|list| match list.get(idx) {
                    Some(MailListRow::SectionHeader { count, .. }) => count.to_string(),
                    _ => String::new(),
                })
            });
            let sec_waiting = computed(move || {
                let idx = at.index();
                rows.with(|list| {
                    matches!(
                        list.get(idx),
                        Some(MailListRow::SectionHeader { waiting: true, .. })
                    )
                })
            });
            Some(
                view()
                    .h(px(28.0))
                    .px(px(10.0))
                    .pt(px(6.0))
                    .flex_row()
                    .items_center()
                    .gap(px(5.0))
                    .state_inline_style(move || {
                        if is_section.get() {
                            nsh_core::element::Style::default()
                        } else {
                            hidden_inline_style()
                        }
                    })
                    .child(icon(icons::SCHEDULE, 13.5, Colors::waiting()).state_inline_style(
                        move || {
                            if sec_waiting.get() {
                                nsh_core::element::Style::default()
                            } else {
                                hidden_inline_style()
                            }
                        },
                    ))
                    .child(
                        text(move || sec_title.get())
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(move || {
                                if sec_waiting.get() {
                                    Colors::waiting()
                                } else {
                                    Colors::muted()
                                }
                            }),
                    )
                    .child(
                        text(move || sec_count.get())
                            .text_size(px(11.0))
                            .text_color(Colors::faint()),
                    ),
            )
        });

        let bundle_view = dynamic(move || {
            if !is_bundle.get() {
                return None;
            }
            let data = computed(move || {
                let idx = at.index();
                rows.with(|list| match list.get(idx) {
                    Some(MailListRow::Bundle {
                        bundle,
                        count,
                        unread,
                        senders,
                        latest_when,
                    }) => Some((
                        *bundle,
                        *count,
                        *unread,
                        senders.clone(),
                        latest_when.clone(),
                    )),
                    _ => None,
                })
            });
            Some(
                view()
                    .child(dynamic(move || {
                        data.get().map(
                            |(bundle, count, unread, senders, latest_when)| {
                                bundle_row(
                                    bundle,
                                    count,
                                    unread,
                                    senders,
                                    latest_when,
                                    has_rule.get(),
                                )
                            },
                        )
                    }))
                    .into_element(),
            )
        });

        view()
            .child(conv_view)
            .child(section_view)
            .child(bundle_view)
            .into_element()
    }))
}

/// In-place recycled desktop conversation row for virtualized lists: mounts its native NSView
/// subtree once per cell slot and updates text, colors, avatar, and optional badges in place
/// without destroying/recreating views during scroll or hover.
fn recycled_conversation_row(
    conv: Memo<Option<Conversation>>,
    has_rule: Memo<bool>,
) -> View {
    let s = store::store();

    let conv_id = computed(move || {
        conv.with(|c| c.as_ref().map(|c| c.id.clone()).unwrap_or_default())
    });
    let is_unread = computed(move || conv.with(|c| c.as_ref().is_some_and(|c| c.unread)));
    let is_starred = computed(move || conv.with(|c| c.as_ref().is_some_and(|c| c.starred)));
    let is_waiting = computed(move || conv.with(|c| c.as_ref().is_some_and(|c| c.waiting)));
    let msg_count = computed(move || conv.with(|c| c.as_ref().map_or(0, |c| c.message_count)));
    let has_attachment =
        computed(move || conv.with(|c| c.as_ref().is_some_and(|c| c.has_attachment)));
    let can_archive = computed(move || conv.with(|c| c.as_ref().is_some_and(Conversation::can_archive)));

    let sender = computed(move || {
        conv.with(|c| c.as_ref().map(engine::conversation_sender).unwrap_or_default())
    });
    let avatar_email = computed(move || {
        conv.with(|c| c.as_ref().map(avatars::conversation_avatar_email).unwrap_or_default())
    });
    let initials = computed(move || {
        conv.with(|c| {
            let Some(c) = c.as_ref() else {
                return String::new();
            };
            if !c.avatar.initial.is_empty() {
                c.avatar.initial.clone()
            } else {
                engine::conversation_sender(c)
                    .chars()
                    .next()
                    .unwrap_or('?')
                    .to_uppercase()
                    .to_string()
            }
        })
    });
    let avatar_slot = computed(move || conv.with(|c| c.as_ref().map_or(0, |c| c.avatar.slot)));
    let conv_tag = computed(move || {
        conv.with(|c| c.as_ref().map(|c| c.tag.clone()).unwrap_or_default())
    });
    let subject = computed(move || {
        conv.with(|c| {
            let Some(c) = c.as_ref() else {
                return String::new();
            };
            if !c.title.is_empty() {
                c.title.clone()
            } else if !c.subject.is_empty() {
                c.subject.clone()
            } else {
                "(no subject)".to_owned()
            }
        })
    });
    let snippet = computed(move || {
        conv.with(|c| {
            c.as_ref()
                .and_then(|c| c.snippet.as_deref())
                .filter(|s| !s.is_empty())
                .map(|s| format!("  —  {s}"))
                .unwrap_or_default()
        })
    });
    let when_str = computed(move || {
        conv.with(|c| c.as_ref().map(|c| c.when.clone()).unwrap_or_default())
    });
    let first_topic = computed(move || {
        conv.with(|c| c.as_ref().and_then(|c| c.labels.first().cloned()))
    });
    let account_idx = computed(move || {
        conv.with(|c| {
            let acc_id = &c.as_ref()?.account;
            s.accounts.with_untracked(|accs| {
                if accs.len() > 1 {
                    accs.iter().position(|a| &a.id == acc_id)
                } else {
                    None
                }
            })
        })
    });

    // Per-cell Memo<bool> boundaries stop global hover/selection updates from waking non-matching
    // rows' style or child closures.
    let is_multi_selected = computed(move || {
        conv_id.with(|id| !id.is_empty() && is_multi_selected_tracked(id))
    });
    let is_selected = computed(move || {
        is_multi_selected.get()
            || conv_id.with(|id| {
                !id.is_empty()
                    && (s.focused_id.get().as_deref() == Some(id.as_str())
                        || s.selected_id.get().as_deref() == Some(id.as_str()))
            })
    });
    let is_hovered = computed(move || {
        conv_id.with(|id| !id.is_empty() && s.hovered_id.get().as_deref() == Some(id.as_str()))
    });
    let is_lifted = computed(move || is_selected.get() || is_hovered.get());

    // Mount the floating hover action capsule lazily on first hover of this cell slot, then reuse
    // it via `Display::None` / `Display::Flex` on subsequent hovers (zero NSView/SVG churn).
    let hover_capsule_mounted = signal(false);
    effect(move || {
        if is_hovered.get() && !hover_capsule_mounted.get_untracked() {
            hover_capsule_mounted.set(true);
        }
    });

    view()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(10.0))
        .border_1()
        .relative()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .cursor(Cursor::Pointer)
        .bg(move || {
            if is_selected.get() {
                Colors::selected_card()
            } else if is_hovered.get() {
                Colors::half_lifted()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .border_color(move || {
            if is_selected.get() {
                Colors::selected_rim()
            } else if is_hovered.get() {
                Colors::card_border()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .on_mouse_enter(move |_: &MouseEvent| {
            let id = conv_id.get_untracked();
            if !id.is_empty() {
                s.hovered_id.set(Some(id));
            }
        })
        .on_mouse_leave(move |_: &MouseEvent| {
            let id = conv_id.get_untracked();
            if !id.is_empty() && s.hovered_id.get_untracked().as_deref() == Some(id.as_str()) {
                s.hovered_id.set(None);
            }
        })
        .on_press(move |e: &PressEvent| {
            let id = conv_id.get_untracked();
            if !id.is_empty() {
                handle_row_press(&id, e.modifiers);
            }
        })
        .on_context_menu(move |e: &ContextMenuEvent| {
            let id = conv_id.get_untracked();
            if !id.is_empty() {
                menu::open_for_row(id, e.page_position);
            }
        })
        .when(!os().is_desktop(), |v| {
            v.on_long_press(move |e: &PressEvent| {
                let id = conv_id.get_untracked();
                if !id.is_empty() {
                    menu::open_for_row(id, e.page_position);
                }
            })
        })
        // Unread dot + circular real avatar (or check mark overlay when multi-selected)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .child(
                    view()
                        .w(px(6.0))
                        .h(px(6.0))
                        .rounded_full()
                        .bg(move || {
                            if is_unread.get() {
                                Colors::accent()
                            } else {
                                AdaptiveColor::TRANSPARENT
                            }
                        }),
                )
                .child(
                    view()
                        .w(px(34.0))
                        .h(px(34.0))
                        .rounded_full()
                        .relative()
                        .cursor(Cursor::Pointer)
                        .on_press(move |e: &PressEvent| {
                            let id = conv_id.get_untracked();
                            if id.is_empty() {
                                return;
                            }
                            if e.modifiers.shift {
                                handle_row_press(&id, e.modifiers);
                            } else {
                                toggle_row_selection(&id);
                            }
                        })
                        .child(avatars::avatar_reactive(
                            avatar_email,
                            initials,
                            avatar_slot,
                            34.0,
                        ))
                        .child(dynamic(move || {
                            is_multi_selected.get().then(|| {
                                view()
                                    .absolute()
                                    .inset_0()
                                    .rounded_full()
                                    .bg(Colors::accent())
                                    .items_center()
                                    .justify_center()
                                    .child(icon(icons::CHECK, 18.0, Colors::on_accent()))
                            })
                        })),
                ),
        )
        // Two-line body
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.0))
                // Line 1: Senders, thread count, waiting indicator, attachment/account dot, date
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    text(move || sender.get())
                                        .text_size(px(13.0))
                                        .text_color(Colors::text())
                                        .number_of_lines(1)
                                        .state_inline_style(move || {
                                            weight_inline_style(if is_unread.get() {
                                                FontWeight::BOLD
                                            } else {
                                                FontWeight::SEMIBOLD
                                            })
                                        }),
                                )
                                .child(
                                    text(move || {
                                        let n = msg_count.get();
                                        if n > 1 { n.to_string() } else { String::new() }
                                    })
                                    .text_size(px(11.0))
                                    .text_color(Colors::muted())
                                    .state_inline_style(move || {
                                        if msg_count.get() > 1 {
                                            nsh_core::element::Style::default()
                                        } else {
                                            hidden_inline_style()
                                        }
                                    }),
                                )
                                .child(
                                    view()
                                        .h(px(19.0))
                                        .px(px(6.5))
                                        .rounded_full()
                                        .bg(Colors::waiting_fill())
                                        .flex_row()
                                        .items_center()
                                        .gap(px(3.0))
                                        .flex_shrink_0()
                                        .cursor(Cursor::Pointer)
                                        .label("Resolve Waiting on you")
                                        .role(AccessibilityRole::Button)
                                        .hover(|st| st.bg(Colors::hover()))
                                        .active(|st| st.bg(Colors::pressed()))
                                        .state_inline_style(move || {
                                            if is_waiting.get() {
                                                nsh_core::element::Style::default()
                                            } else {
                                                hidden_inline_style()
                                            }
                                        })
                                        .on_press(move || {
                                            let cid = conv_id.get_untracked();
                                            if !cid.is_empty() {
                                                store::resolve_waiting(cid);
                                            }
                                        })
                                        .child(icon(
                                            icons::CHECK_CIRCLE,
                                            11.5,
                                            Colors::on_waiting_fill(),
                                        ))
                                        .child(
                                            text("Resolve")
                                                .text_size(px(10.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(Colors::on_waiting_fill())
                                                .number_of_lines(1),
                                        ),
                                ),
                        )
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    icon(icons::ATTACH, 13.0, Colors::muted()).state_inline_style(
                                        move || {
                                            if has_attachment.get() {
                                                nsh_core::element::Style::default()
                                            } else {
                                                hidden_inline_style()
                                            }
                                        },
                                    ),
                                )
                                .child(
                                    view()
                                        .w(px(6.0))
                                        .h(px(6.0))
                                        .rounded_full()
                                        .bg(move || {
                                            account_idx
                                                .get()
                                                .map(account_color)
                                                .unwrap_or(AdaptiveColor::TRANSPARENT)
                                        })
                                        .state_inline_style(move || {
                                            if account_idx.get().is_some() {
                                                nsh_core::element::Style::default()
                                            } else {
                                                hidden_inline_style()
                                            }
                                        }),
                                )
                                .child(
                                    text(move || when_str.get())
                                        .text_size(px(11.0))
                                        .text_color(move || {
                                            if is_unread.get() {
                                                Colors::accent()
                                            } else {
                                                Colors::muted()
                                            }
                                        })
                                        .state_inline_style(move || {
                                            weight_inline_style(if is_unread.get() {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                        }),
                                ),
                        ),
                )
                // Line 2: Subject — Snippet + clickable topic tag + star
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex_row()
                                .items_center()
                                .overflow_hidden()
                                .child(
                                    text(move || conv_tag.get())
                                        .flex_shrink_0()
                                        .mr(px(4.0))
                                        .text_size(px(12.0))
                                        .text_color(Colors::muted())
                                        .number_of_lines(1)
                                        .state_inline_style(move || {
                                            if conv_tag.with(|t| !t.is_empty()) {
                                                nsh_core::element::Style::default()
                                            } else {
                                                hidden_inline_style()
                                            }
                                        }),
                                )
                                .child(
                                    text(move || subject.get())
                                        .flex_shrink_0()
                                        .max_w(relative(0.75))
                                        .text_size(px(12.0))
                                        .text_color(Colors::text())
                                        .number_of_lines(1)
                                        .state_inline_style(move || {
                                            weight_inline_style(if is_unread.get() {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                        }),
                                )
                                .child(
                                    text(move || snippet.get())
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .text_size(px(12.0))
                                        .text_color(Colors::muted())
                                        .number_of_lines(1)
                                        .state_inline_style(move || {
                                            if snippet.with(|s| !s.is_empty()) {
                                                nsh_core::element::Style::default()
                                            } else {
                                                hidden_inline_style()
                                            }
                                        }),
                                ),
                        )
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    view()
                                        .px(px(6.0))
                                        .py(px(1.5))
                                        .rounded(px(5.0))
                                        .bg(Colors::chip())
                                        .flex_row()
                                        .items_center()
                                        .gap(px(4.0))
                                        .cursor(Cursor::Pointer)
                                        .hover(|st| st.bg(Colors::hover()))
                                        .state_inline_style(move || {
                                            if first_topic.with(Option::is_some) {
                                                nsh_core::element::Style::default()
                                            } else {
                                                hidden_inline_style()
                                            }
                                        })
                                        .on_press(move |e: &PressEvent| {
                                            let cid = conv_id.get_untracked();
                                            if !cid.is_empty() {
                                                tags::open_for(
                                                    vec![cid],
                                                    Some((e.page_position.x.0, e.page_position.y.0)),
                                                );
                                            }
                                        })
                                        .child(
                                            view()
                                                .w(px(5.5))
                                                .h(px(5.5))
                                                .rounded_full()
                                                .bg(move || {
                                                    first_topic.with(|t| {
                                                        t.as_deref()
                                                            .map(tags::topic_color)
                                                            .unwrap_or(AdaptiveColor::TRANSPARENT)
                                                    })
                                                }),
                                        )
                                        .child(
                                            text(move || first_topic.get().unwrap_or_default())
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(Colors::muted())
                                                .number_of_lines(1),
                                        ),
                                )
                                .child(
                                    icon(icons::STAR_FILL, 13.0, Colors::star()).state_inline_style(
                                        move || {
                                            if is_starred.get() {
                                                nsh_core::element::Style::default()
                                            } else {
                                                hidden_inline_style()
                                            }
                                        },
                                    ),
                                ),
                        ),
                ),
        )
        // Floating hover action capsule (lazily mounted once per cell slot on first hover,
        // then shown/hidden in place via `Display::None`).
        .child(dynamic(move || {
            if !hover_capsule_mounted.get() {
                return None;
            }
            Some(
                view()
                    .absolute()
                    .right(px(8.0))
                    .top(px(13.0))
                    .h(px(30.0))
                    .px(px(4.0))
                    .rounded_full()
                    .bg(Colors::capsule())
                    .border_1()
                    .border_color(Colors::card_border())
                    .shadow(card_shadow())
                    .flex_row()
                    .items_center()
                    .gap(px(2.0))
                    .state_inline_style(move || {
                        if is_hovered.get() && !mailstream_nsh_core::layout::is_compact() {
                            nsh_core::element::Style::default()
                        } else {
                            hidden_inline_style()
                        }
                    })
                    .child(
                        mini_action(
                            icons::CHECK_CIRCLE,
                            Colors::waiting(),
                            "Resolve Waiting on you",
                            move || {
                                let id = conv_id.get_untracked();
                                if !id.is_empty() {
                                    store::resolve_waiting(id);
                                }
                            },
                        )
                        .state_inline_style(move || {
                            if is_waiting.get() {
                                nsh_core::element::Style::default()
                            } else {
                                hidden_inline_style()
                            }
                        }),
                    )
                    .child(
                        mini_action(icons::ARCHIVE, Colors::glyph(), "Archive", move || {
                            let id = conv_id.get_untracked();
                            if !id.is_empty() {
                                store::archive(id);
                            }
                        })
                        .state_inline_style(move || {
                            if can_archive.get() {
                                nsh_core::element::Style::default()
                            } else {
                                hidden_inline_style()
                            }
                        }),
                    )
                    .child(
                        view()
                            .w(px(24.0))
                            .h(px(24.0))
                            .rounded_full()
                            .items_center()
                            .justify_center()
                            .cursor(Cursor::Pointer)
                            .label("Toggle read")
                            .hover(|st| st.bg(Colors::hover()))
                            .on_press(move || {
                                let id = conv_id.get_untracked();
                                if !id.is_empty() {
                                    store::toggle_read(id);
                                }
                            })
                            .child(icon(icons::MARK_READ, 14.5, Colors::glyph()).state_inline_style(
                                move || {
                                    if is_unread.get() {
                                        nsh_core::element::Style::default()
                                    } else {
                                        hidden_inline_style()
                                    }
                                },
                            ))
                            .child(
                                icon(icons::MARK_UNREAD, 14.5, Colors::glyph()).state_inline_style(
                                    move || {
                                        if !is_unread.get() {
                                            nsh_core::element::Style::default()
                                        } else {
                                            hidden_inline_style()
                                        }
                                    },
                                ),
                            ),
                    )
                    .child(mini_action(
                        icons::DELETE,
                        Colors::glyph(),
                        "Trash",
                        move || {
                            let id = conv_id.get_untracked();
                            if !id.is_empty() {
                                store::trash(id);
                            }
                        },
                    ))
                    .child(
                        view()
                            .w(px(24.0))
                            .h(px(24.0))
                            .rounded_full()
                            .items_center()
                            .justify_center()
                            .cursor(Cursor::Pointer)
                            .label("Star")
                            .hover(|st| st.bg(Colors::hover()))
                            .on_press(move || {
                                let id = conv_id.get_untracked();
                                if !id.is_empty() {
                                    store::toggle_star(id);
                                }
                            })
                            .child(icon(icons::STAR_FILL, 14.5, Colors::star()).state_inline_style(
                                move || {
                                    if is_starred.get() {
                                        nsh_core::element::Style::default()
                                    } else {
                                        hidden_inline_style()
                                    }
                                },
                            ))
                            .child(icon(icons::STAR, 14.5, Colors::glyph()).state_inline_style(
                                move || {
                                    if !is_starred.get() {
                                        nsh_core::element::Style::default()
                                    } else {
                                        hidden_inline_style()
                                    }
                                },
                            )),
                    ),
            )
        }))
        // Indented hairline rule (hidden via opacity when row is selected, focused, or hovered)
        .child(
            view()
                .absolute()
                .left(px(60.0))
                .right(px(10.0))
                .bottom(px(0.0))
                .h(px(1.0))
                .bg(Colors::line())
                .pointer_events(PointerEvents::None)
                .opacity(move || {
                    if has_rule.get() && !is_lifted.get() {
                        1.0_f32
                    } else {
                        0.0_f32
                    }
                }),
        )
}

fn section_header_row(title: String, count: usize, waiting: bool) -> View {
    let touch = mailstream_nsh_core::layout::is_touch_compact();
    view()
        .h(if touch { px(36.0) } else { px(28.0) })
        .px(if touch { px(16.0) } else { px(10.0) })
        .pt(if touch { px(10.0) } else { px(6.0) })
        .flex_row()
        .items_center()
        .gap(if touch { px(6.0) } else { px(5.0) })
        .when(waiting, |v| {
            v.child(icon(
                icons::SCHEDULE,
                if touch { 15.5 } else { 13.5 },
                Colors::waiting(),
            ))
        })
        .child(
            text(title)
                .text_size(if touch { px(13.0) } else { px(11.5) })
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if waiting {
                    Colors::waiting()
                } else {
                    Colors::muted()
                }),
        )
        .child(
            text(format!("{count}"))
                .text_size(if touch { px(12.5) } else { px(11.0) })
                .text_color(Colors::faint()),
        )
}

fn bundle_row(
    bundle: store::SmartBundle,
    count: usize,
    unread: usize,
    senders: String,
    latest_when: String,
    rule: bool,
) -> View {
    let touch = mailstream_nsh_core::layout::is_touch_compact();
    let accent = bundle_accent(bundle);
    let label = bundle.label();
    let bkey = bundle_key(bundle);
    let bkey_bg = bkey.clone();
    let bkey_border = bkey.clone();
    let badge_sz = if touch { 42.0 } else { 34.0 };

    view()
        .px(if touch { px(16.0) } else { px(10.0) })
        .py(if touch { px(12.0) } else { px(8.0) })
        .rounded(if touch { px(0.0) } else { px(10.0) })
        .border(if touch { px(0.0) } else { px(1.0) })
        .relative()
        .flex_row()
        .items_center()
        .gap(if touch { px(14.0) } else { px(10.0) })
        .cursor(Cursor::Pointer)
        .test_id(&format!("bundle-{}", label.to_lowercase()))
        .bg(move || {
            if store::store().focused_id.get().as_deref() == Some(bkey_bg.as_str()) {
                Colors::selected_card()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .border_color(move || {
            if store::store().focused_id.get().as_deref() == Some(bkey_border.as_str()) {
                Colors::selected_rim()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .hover(|st| st.bg(Colors::half_lifted()))
        .active(|st| st.bg(Colors::pressed()))
        .on_press(move || {
            store::store().focused_id.set(Some(bkey.clone()));
            store::open_bundle(bundle);
        })
        .on_context_menu(move |e: &ContextMenuEvent| {
            menu::open_for_bundle(bundle, e.page_position);
        })
        .when(!os().is_desktop(), |v| {
            v.on_long_press(move |e: &PressEvent| {
                menu::open_for_bundle(bundle, e.page_position);
            })
        })
        .child(
            view()
                // Desktop rows lead with a 6pt unread-dot gutter (+5pt gap) before the avatar;
                // indent the bundle badge by the same 11pt so badges and avatars share a column.
                .ml(if touch { px(0.0) } else { px(11.0) })
                .w(px(badge_sz))
                .h(px(badge_sz))
                .rounded_full()
                .bg(tonal(accent))
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .child(icon(
                    bundle_icon(bundle),
                    if touch { 20.0 } else { 17.0 },
                    accent,
                )),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(if touch { px(3.0) } else { px(1.5) })
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    text(label)
                                        .text_size(if touch { px(15.5) } else { px(13.0) })
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(Colors::text()),
                                )
                                .when(unread > 0, |v| {
                                    v.child(tag_chip(
                                        format!("{unread} new"),
                                        Colors::accent_soft(),
                                        Colors::accent(),
                                    ))
                                })
                                .when(unread == 0, |v| {
                                    v.child(
                                        text(format!("{count}"))
                                            .text_size(if touch { px(12.5) } else { px(11.5) })
                                            .text_color(Colors::muted()),
                                    )
                                }),
                        )
                        .child(
                            text(latest_when)
                                .text_size(if touch { px(12.5) } else { px(11.0) })
                                .text_color(Colors::muted()),
                        ),
                )
                .child(
                    text(senders)
                        .text_size(if touch { px(13.5) } else { px(12.0) })
                        .text_color(Colors::muted())
                        .number_of_lines(1),
                ),
        )
        .child(icon(
            icons::CHEVRON_RIGHT,
            if touch { 18.0 } else { 16.0 },
            Colors::faint(),
        ))
        .when(rule, |v| {
            v.child(
                view()
                    .absolute()
                    .left(if touch { px(72.0) } else { px(60.0) })
                    .right(if touch { px(16.0) } else { px(10.0) })
                    .bottom(px(0.0))
                    .h(px(1.0))
                    .bg(Colors::line()),
            )
        })
}

/// Two-line high-density Mailstream row matching `GPUI/src/ui/list.rs::render_row`:
/// supports ⌘/⇧ multi-selection, right-click context menu, real cached avatars, clickable topic
/// tag chips, keyboard focus highlight, and floating hover action capsule.
pub fn conversation_row(conv: Conversation, rule: bool) -> View {
    let s = store::store();
    let id = conv.id.clone();
    let id_sel = id.clone();
    let id_sel_border = id.clone();
    let id_hover = id.clone();
    let id_hover_border = id.clone();
    let id_enter = id.clone();
    let id_leave = id.clone();
    let id_press = id.clone();
    let id_menu = id.clone();
    let id_avatar = id.clone();
    let id_avatar_tap = id.clone();
    let id_tag = id.clone();
    let id_resolve = id.clone();
    let id_resolve_hover = id.clone();
    let id_star = id.clone();
    let id_arch = id.clone();
    let id_trash = id.clone();
    let id_read = id.clone();
    let id_rule = id.clone();
    let id_rule_hover = id.clone();

    let sender = engine::conversation_sender(&conv);
    let avatar_email = avatars::conversation_avatar_email(&conv);
    let subject = if !conv.title.is_empty() {
        conv.title.clone()
    } else if !conv.subject.is_empty() {
        conv.subject.clone()
    } else {
        "(no subject)".to_owned()
    };
    let snippet = conv.snippet.clone().unwrap_or_default();
    let initials = if conv.avatar.initial.is_empty() {
        sender.chars().next().unwrap_or('?').to_uppercase().to_string()
    } else {
        conv.avatar.initial.clone()
    };
    let slot = conv.avatar.slot;
    let unread = conv.unread;
    let starred = conv.starred;
    let waiting = conv.waiting;
    let msg_count = conv.message_count;
    let has_attachment = conv.has_attachment;
    let can_archive = conv.can_archive();
    let when = conv.when.clone();
    let first_topic = conv.labels.first().cloned();
    let account_idx = s.accounts.with_untracked(|accs| {
        if accs.len() > 1 {
            accs.iter().position(|a| a.id == conv.account)
        } else {
            None
        }
    });
    let touch = mailstream_nsh_core::layout::is_touch_compact();

    if touch {
        let id_star_tap = id.clone();
        let id_long = id.clone();
        let id_avatar_long = id.clone();
        return view()
            .px(px(16.0))
            .py(px(13.0))
            .rounded(px(0.0))
            .relative()
            .flex_row()
            .items_start()
            .gap(px(14.0))
            .cursor(Cursor::Pointer)
            .test_id(&format!("conv-{}", conv.id))
            .bg(move || {
                let picked = is_multi_selected_tracked(&id_sel);
                let focused = s.focused_id.get().as_deref() == Some(id_sel.as_str());
                let open = s.selected_id.get().as_deref() == Some(id_sel.as_str());
                if picked || open || focused {
                    Colors::selected_card()
                } else {
                    AdaptiveColor::TRANSPARENT
                }
            })
            .active(|st| st.bg(Colors::pressed()))
            .on_press(move |e: &PressEvent| handle_row_press(&id_press, e.modifiers))
            .on_context_menu(move |e: &ContextMenuEvent| {
                menu::open_for_row(id_menu.clone(), e.page_position);
            })
            .on_long_press(move |e: &PressEvent| {
                menu::open_for_row(id_long.clone(), e.page_position);
            })
            // Leading 42pt avatar (aligned with top sender line, matching Gmail Android)
            .child(
                view()
                    .pt(px(2.0))
                    .flex_shrink_0()
                    .child(
                        view()
                            .w(px(42.0))
                            .h(px(42.0))
                            .rounded_full()
                            .cursor(Cursor::Pointer)
                            .test_id(&format!("avatar-{}", conv.id))
                            .on_press(move |e: &PressEvent| {
                                if e.modifiers.shift {
                                    handle_row_press(&id_avatar_tap, e.modifiers);
                                } else {
                                    toggle_row_selection(&id_avatar_tap);
                                }
                            })
                            .on_long_press(move |e: &PressEvent| {
                                menu::open_for_row(id_avatar_long.clone(), e.page_position);
                            })
                            .child(dynamic(move || {
                                if is_multi_selected_tracked(&id_avatar) {
                                    view()
                                        .w(px(42.0))
                                        .h(px(42.0))
                                        .rounded_full()
                                        .bg(Colors::accent())
                                        .items_center()
                                        .justify_center()
                                        .child(icon(icons::CHECK, 22.0, Colors::on_accent()))
                                        .into_element()
                                } else {
                                    avatars::avatar(&avatar_email, &initials, slot, 42.0)
                                        .into_element()
                                }
                            })),
                    ),
            )
            // Three-line Gmail-style phone layout: Sender+Time / Subject / Snippet+Star
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .gap(px(3.0))
                    // Line 1: Sender, thread count, waiting indicator, time & unread dot
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                view()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        text(sender)
                                            .text_size(px(16.0))
                                            .font_weight(if unread {
                                                FontWeight::BOLD
                                            } else {
                                                FontWeight::MEDIUM
                                            })
                                            .text_color(Colors::text())
                                            .number_of_lines(1),
                                    )
                                    .when(msg_count > 1, |v| {
                                        v.child(
                                            text(format!("{msg_count}"))
                                                .text_size(px(13.0))
                                                .text_color(Colors::muted()),
                                        )
                                    })
                                    .when(waiting, |v| {
                                        v.child(icon(icons::REPLY, 14.5, Colors::waiting()))
                                    }),
                            )
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .flex_shrink_0()
                                    .when(has_attachment, |v| {
                                        v.child(icon(icons::ATTACH, 14.5, Colors::muted()))
                                    })
                                    .when_some(account_idx, |v, idx| {
                                        v.child(
                                            view()
                                                .w(px(7.0))
                                                .h(px(7.0))
                                                .rounded_full()
                                                .bg(account_color(idx)),
                                        )
                                    })
                                    .child(
                                        text(when)
                                            .text_size(px(12.5))
                                            .font_weight(if unread {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if unread {
                                                Colors::accent()
                                            } else {
                                                Colors::muted()
                                            }),
                                    )
                                    .when(unread, |v| {
                                        v.child(
                                            view()
                                                .w(px(7.5))
                                                .h(px(7.5))
                                                .rounded_full()
                                                .bg(Colors::accent()),
                                        )
                                    }),
                            ),
                    )
                    // Line 2: Dedicated subject line
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .overflow_hidden()
                            .when(!conv.tag.is_empty(), |v| {
                                v.child(
                                    text(conv.tag.clone())
                                        .flex_shrink_0()
                                        .mr(px(5.0))
                                        .text_size(px(13.5))
                                        .text_color(Colors::muted())
                                        .number_of_lines(1),
                                )
                            })
                            .child(
                                text(subject)
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_size(px(14.5))
                                    .font_weight(if unread {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(Colors::text())
                                    .number_of_lines(1),
                            ),
                    )
                    // Line 3: Snippet + topic chip + tappable star button
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                text(if snippet.is_empty() {
                                    " ".to_owned()
                                } else {
                                    snippet
                                })
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(px(13.5))
                                .text_color(Colors::muted())
                                .number_of_lines(1),
                            )
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .flex_shrink_0()
                                    .when(waiting, |v| {
                                        let cid = id_resolve.clone();
                                        let tid = format!("row-resolve-{}", cid);
                                        v.child(
                                            view()
                                                .h(px(26.0))
                                                .px(px(9.0))
                                                .rounded_full()
                                                .bg(Colors::waiting_fill())
                                                .flex_row()
                                                .items_center()
                                                .gap(px(4.0))
                                                .cursor(Cursor::Pointer)
                                                .test_id(&tid)
                                                .label("Resolve Waiting on you")
                                                .role(AccessibilityRole::Button)
                                                .active(|st| st.bg(Colors::pressed()))
                                                .on_press(move || {
                                                    store::resolve_waiting(cid.clone())
                                                })
                                                .child(icon(
                                                    icons::CHECK_CIRCLE,
                                                    13.5,
                                                    Colors::on_waiting_fill(),
                                                ))
                                                .child(
                                                    text("Resolve")
                                                        .text_size(px(11.5))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(Colors::on_waiting_fill())
                                                        .number_of_lines(1),
                                                ),
                                        )
                                    })
                                    .when_some(first_topic, |v, topic| {
                                        let dot_color = tags::topic_color(&topic);
                                        let cid = id_tag.clone();
                                        v.child(
                                            view()
                                                .px(px(7.0))
                                                .py(px(2.0))
                                                .rounded(px(6.0))
                                                .bg(Colors::chip())
                                                .flex_row()
                                                .items_center()
                                                .gap(px(4.0))
                                                .cursor(Cursor::Pointer)
                                                .test_id(&format!("row-tag-{}", cid))
                                                .on_press(move |e: &PressEvent| {
                                                    tags::open_for(
                                                        vec![cid.clone()],
                                                        Some((
                                                            e.page_position.x.0,
                                                            e.page_position.y.0,
                                                        )),
                                                    );
                                                })
                                                .child(
                                                    view()
                                                        .w(px(6.0))
                                                        .h(px(6.0))
                                                        .rounded_full()
                                                        .bg(dot_color),
                                                )
                                                .child(
                                                    text(topic)
                                                        .text_size(px(11.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(Colors::muted())
                                                        .number_of_lines(1),
                                                ),
                                        )
                                    })
                                    .child(
                                        view()
                                            .w(px(28.0))
                                            .h(px(24.0))
                                            .items_center()
                                            .justify_center()
                                            .cursor(Cursor::Pointer)
                                            .label(if starred { "Unstar" } else { "Star" })
                                            .role(AccessibilityRole::Button)
                                            .on_press(move || {
                                                store::toggle_star(id_star_tap.clone())
                                            })
                                            .child(icon(
                                                if starred {
                                                    icons::STAR_FILL
                                                } else {
                                                    icons::STAR
                                                },
                                                17.5,
                                                if starred {
                                                    Colors::star()
                                                } else {
                                                    Colors::faint()
                                                },
                                            )),
                                    ),
                            ),
                    ),
            )
            // Indented hairline rule aligned with text column (16 + 42 + 14 = 72pt)
            .when(rule, |v| {
                v.child(dynamic(move || {
                    let lifted = is_multi_selected_tracked(&id_rule)
                        || s.focused_id.get().as_deref() == Some(id_rule.as_str())
                        || s.selected_id.get().as_deref() == Some(id_rule.as_str());
                    (!lifted).then(|| {
                        view()
                            .absolute()
                            .left(px(72.0))
                            .right(px(16.0))
                            .bottom(px(0.0))
                            .h(px(1.0))
                            .bg(Colors::line())
                    })
                }))
            });
    }

    view()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(10.0))
        .border_1()
        .relative()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .cursor(Cursor::Pointer)
        .test_id(&format!("conv-{}", conv.id))
        .bg(move || {
            let picked = is_multi_selected_tracked(&id_sel);
            let focused = s.focused_id.get().as_deref() == Some(id_sel.as_str());
            let open = s.selected_id.get().as_deref() == Some(id_sel.as_str());
            if picked || open || focused {
                Colors::selected_card()
            } else if s.hovered_id.get().as_deref() == Some(id_hover.as_str()) {
                Colors::half_lifted()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .border_color(move || {
            let picked = is_multi_selected_tracked(&id_sel_border);
            let focused = s.focused_id.get().as_deref() == Some(id_sel_border.as_str());
            let open = s.selected_id.get().as_deref() == Some(id_sel_border.as_str());
            if picked || open || focused {
                Colors::selected_rim()
            } else if s.hovered_id.get().as_deref() == Some(id_hover_border.as_str()) {
                Colors::card_border()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .on_mouse_enter(move |_: &MouseEvent| {
            s.hovered_id.set(Some(id_enter.clone()));
        })
        .on_mouse_leave(move |_: &MouseEvent| {
            if s.hovered_id.get_untracked().as_deref() == Some(id_leave.as_str()) {
                s.hovered_id.set(None);
            }
        })
        .on_press(move |e: &PressEvent| handle_row_press(&id_press, e.modifiers))
        .on_context_menu({
            let id_menu = id_menu.clone();
            move |e: &ContextMenuEvent| {
                menu::open_for_row(id_menu.clone(), e.page_position);
            }
        })
        .when(!os().is_desktop(), |v| {
            v.on_long_press(move |e: &PressEvent| {
                menu::open_for_row(id_menu.clone(), e.page_position);
            })
        })
        // Unread dot + circular real avatar (or check mark when multi-selected)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .child(
                    view()
                        .w(px(6.0))
                        .h(px(6.0))
                        .rounded_full()
                        .bg(if unread {
                            Colors::accent()
                        } else {
                            AdaptiveColor::TRANSPARENT
                        }),
                )
                .child(
                    view()
                        .w(px(34.0))
                        .h(px(34.0))
                        .rounded_full()
                        .cursor(Cursor::Pointer)
                        .test_id(&format!("avatar-{}", conv.id))
                        .on_press(move |e: &PressEvent| {
                            if e.modifiers.shift {
                                handle_row_press(&id_avatar_tap, e.modifiers);
                            } else {
                                toggle_row_selection(&id_avatar_tap);
                            }
                        })
                        .child(dynamic(move || {
                            if is_multi_selected_tracked(&id_avatar) {
                                view()
                                    .w(px(34.0))
                                    .h(px(34.0))
                                    .rounded_full()
                                    .bg(Colors::accent())
                                    .items_center()
                                    .justify_center()
                                    .child(icon(icons::CHECK, 18.0, Colors::on_accent()))
                                    .into_element()
                            } else {
                                avatars::avatar(&avatar_email, &initials, slot, 34.0).into_element()
                            }
                        })),
                ),
        )
        // Two-line body
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.0))
                // Line 1: Senders, thread count, waiting indicator, attachment/account dot, date
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    text(sender)
                                        .text_size(px(13.0))
                                        .font_weight(if unread {
                                            FontWeight::BOLD
                                        } else {
                                            FontWeight::SEMIBOLD
                                        })
                                        .text_color(Colors::text())
                                        .number_of_lines(1),
                                )
                                .when(msg_count > 1, |v| {
                                    v.child(
                                        text(format!("{msg_count}"))
                                            .text_size(px(11.0))
                                            .text_color(Colors::muted()),
                                    )
                                })
                                .when(waiting, |v| {
                                    let cid = id_resolve.clone();
                                    let tid = format!("row-resolve-{}", cid);
                                    v.child(
                                        view()
                                            .h(px(19.0))
                                            .px(px(6.5))
                                            .rounded_full()
                                            .bg(Colors::waiting_fill())
                                            .flex_row()
                                            .items_center()
                                            .gap(px(3.0))
                                            .flex_shrink_0()
                                            .cursor(Cursor::Pointer)
                                            .test_id(&tid)
                                            .label("Resolve Waiting on you")
                                            .role(AccessibilityRole::Button)
                                            .hover(|st| st.bg(Colors::hover()))
                                            .active(|st| st.bg(Colors::pressed()))
                                            .on_press(move || {
                                                store::resolve_waiting(cid.clone())
                                            })
                                            .child(icon(
                                                icons::CHECK_CIRCLE,
                                                11.5,
                                                Colors::on_waiting_fill(),
                                            ))
                                            .child(
                                                text("Resolve")
                                                    .text_size(px(10.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(Colors::on_waiting_fill())
                                                    .number_of_lines(1),
                                            ),
                                    )
                                }),
                        )
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .when(has_attachment, |v| {
                                    v.child(icon(icons::ATTACH, 13.0, Colors::muted()))
                                })
                                .when_some(account_idx, |v, idx| {
                                    v.child(
                                        view()
                                            .w(px(6.0))
                                            .h(px(6.0))
                                            .rounded_full()
                                            .bg(account_color(idx)),
                                    )
                                })
                                .child(
                                    text(when)
                                        .text_size(px(11.0))
                                        .font_weight(if unread {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if unread {
                                            Colors::accent()
                                        } else {
                                            Colors::muted()
                                        }),
                                ),
                        ),
                )
                // Line 2: Subject — Snippet + clickable topic tag + star
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex_row()
                                .items_center()
                                .overflow_hidden()
                                .when(!conv.tag.is_empty(), |v| {
                                    v.child(
                                        text(conv.tag.clone())
                                            .flex_shrink_0()
                                            .mr(px(4.0))
                                            .text_size(px(12.0))
                                            .text_color(Colors::muted())
                                            .number_of_lines(1),
                                    )
                                })
                                .child(
                                    text(subject)
                                        .flex_shrink_0()
                                        .max_w(relative(0.75))
                                        .text_size(px(12.0))
                                        .font_weight(if unread {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(Colors::text())
                                        .number_of_lines(1),
                                )
                                .when(!snippet.is_empty(), |v| {
                                    v.child(
                                        text(format!("  —  {snippet}"))
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .text_size(px(12.0))
                                            .text_color(Colors::muted())
                                            .number_of_lines(1),
                                    )
                                }),
                        )
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .when_some(first_topic, |v, topic| {
                                    let dot_color = tags::topic_color(&topic);
                                    let cid = id_tag.clone();
                                    v.child(
                                        view()
                                            .px(px(6.0))
                                            .py(px(1.5))
                                            .rounded(px(5.0))
                                            .bg(Colors::chip())
                                            .flex_row()
                                            .items_center()
                                            .gap(px(4.0))
                                            .cursor(Cursor::Pointer)
                                            .test_id(&format!("row-tag-{}", cid))
                                            .hover(|st| st.bg(Colors::hover()))
                                            .on_press(move |e: &PressEvent| {
                                                tags::open_for(
                                                    vec![cid.clone()],
                                                    Some((e.page_position.x.0, e.page_position.y.0)),
                                                );
                                            })
                                            .child(
                                                view()
                                                    .w(px(5.5))
                                                    .h(px(5.5))
                                                    .rounded_full()
                                                    .bg(dot_color),
                                            )
                                            .child(
                                                text(topic)
                                                    .text_size(px(11.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(Colors::muted())
                                                    .number_of_lines(1),
                                            ),
                                    )
                                })
                                .when(starred, |v| {
                                    v.child(icon(icons::STAR_FILL, 13.0, Colors::star()))
                                }),
                        ),
                ),
        )
        // Floating hover action capsule over the trailing edge (ONLY on the hovered row)
        .child(dynamic({
            let id_check = id.clone();
            move || {
                let is_hovered = !mailstream_nsh_core::layout::is_compact()
                    && s.hovered_id.get().as_deref() == Some(id_check.as_str());
                if !is_hovered {
                    return None;
                }
                let id_resolve = id_resolve_hover.clone();
                let id_arch = id_arch.clone();
                let id_trash = id_trash.clone();
                let id_read = id_read.clone();
                let id_star = id_star.clone();
                Some(
                    view()
                        .absolute()
                        .right(px(8.0))
                        .top(px(13.0))
                        .h(px(30.0))
                        .px(px(4.0))
                        .rounded_full()
                        .bg(Colors::capsule())
                        .border_1()
                        .border_color(Colors::card_border())
                        .shadow(card_shadow())
                        .flex_row()
                        .items_center()
                        .gap(px(2.0))
                        .when(waiting, |v| {
                            v.child(mini_action(
                                icons::CHECK_CIRCLE,
                                Colors::waiting(),
                                "Resolve Waiting on you",
                                move || store::resolve_waiting(id_resolve.clone()),
                            ))
                        })
                        .when(can_archive, |v| {
                            v.child(mini_action(
                                icons::ARCHIVE,
                                Colors::glyph(),
                                "Archive",
                                move || store::archive(id_arch.clone()),
                            ))
                        })
                        .child(mini_action(
                            if unread {
                                icons::MARK_READ
                            } else {
                                icons::MARK_UNREAD
                            },
                            Colors::glyph(),
                            "Toggle read",
                            move || store::toggle_read(id_read.clone()),
                        ))
                        .child(mini_action(
                            icons::DELETE,
                            Colors::glyph(),
                            "Trash",
                            move || store::trash(id_trash.clone()),
                        ))
                        .child(mini_action(
                            if starred {
                                icons::STAR_FILL
                            } else {
                                icons::STAR
                            },
                            if starred {
                                Colors::star()
                            } else {
                                Colors::glyph()
                            },
                            "Star",
                            move || store::toggle_star(id_star.clone()),
                        )),
                )
            }
        }))
        // Indented hairline rule (hidden when row is selected, focused, or hovered)
        .when(rule, |v| {
            v.child(dynamic(move || {
                let lifted = is_multi_selected_tracked(&id_rule)
                    || s.focused_id.get().as_deref() == Some(id_rule.as_str())
                    || s.selected_id.get().as_deref() == Some(id_rule.as_str())
                    || s.hovered_id.get().as_deref() == Some(id_rule_hover.as_str());
                (!lifted).then(|| {
                    view()
                        .absolute()
                        .left(px(60.0))
                        .right(px(10.0))
                        .bottom(px(0.0))
                        .h(px(1.0))
                        .bg(Colors::line())
                })
            }))
        })
}

fn mini_action(
    raw_svg: &str,
    tint: AdaptiveColor,
    label: &'static str,
    on_press: impl Fn() + 'static,
) -> View {
    view()
        .w(px(24.0))
        .h(px(24.0))
        .rounded_full()
        .items_center()
        .justify_center()
        .cursor(Cursor::Pointer)
        .label(label)
        .hover(|st| st.bg(Colors::hover()))
        .on_press(on_press)
        .child(icon(raw_svg, 14.5, tint))
}

/// Layered Smart Bundle view floating directly above the inbox list while preserving the list beneath.
fn bundle_layer(bundle: store::SmartBundle) -> View {
    let items = computed(move || store::bundle_conversations(bundle));
    let label = bundle.label();
    let accent = bundle_accent(bundle);

    swipe::swipe_back_page(
        "bundle-swipe",
        || true,
        || 420.0,
        true,
        store::close_bundle,
        view()
            .flex_1()
            .bg(Colors::tray())
            .child(dynamic(move || {
                if active_selection_count_tracked() > 0 {
                    selection_bar().into_element()
                } else {
                    let touch = mailstream_nsh_core::layout::is_touch_compact();
                    view()
                        .h(if touch { px(56.0) } else { px(50.0) })
                        .px(if touch { px(16.0) } else { px(12.0) })
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .bg(Colors::tray())
                        .window_drag(true)
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap(if touch { px(10.0) } else { px(8.0) })
                                .window_drag(false)
                                .child(
                                    view()
                                        .h(if touch { px(36.0) } else { px(28.0) })
                                        .px(if touch { px(10.0) } else { px(8.0) })
                                        .rounded(px(8.0))
                                        .flex_row()
                                        .items_center()
                                        .gap(px(3.0))
                                        .cursor(Cursor::Pointer)
                                        .test_id("bundle-back")
                                        .hover(|st| st.bg(Colors::hover()))
                                        .on_press(store::close_bundle)
                                        .child(icon(
                                            icons::CHEVRON_LEFT,
                                            if touch { 19.0 } else { 16.0 },
                                            Colors::glyph(),
                                        ))
                                        .child(
                                            text("Inbox")
                                                .text_size(if touch { px(14.5) } else { px(12.5) })
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(Colors::glyph()),
                                        ),
                                )
                                .child(icon(
                                    bundle_icon(bundle),
                                    if touch { 19.0 } else { 16.0 },
                                    accent,
                                ))
                                .child(
                                    text(label)
                                        .text_size(if touch { px(18.0) } else { px(15.0) })
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(Colors::text()),
                                ),
                        )
                        .child(
                            text(move || format!("{} conversations", items.with(|i| i.len())))
                                .text_size(if touch { px(12.5) } else { px(11.5) })
                                .text_color(Colors::muted()),
                        )
                        .into_element()
                }
            }))
            .child(
                list(
                    move || items.with(|list| list.len()),
                    move |at| {
                        let touch = mailstream_nsh_core::layout::is_touch_compact();
                        let conv = computed(move || {
                            let idx = at.index();
                            items.with(|list| list.get(idx).cloned())
                        });
                        let has_rule = computed(move || {
                            let idx = at.index();
                            items.with(|list| idx + 1 < list.len())
                        });
                        if touch {
                            view()
                                .child(dynamic(move || {
                                    conv.get().map(|c| conversation_row(c, has_rule.get()))
                                }))
                                .into_element()
                        } else {
                            recycled_conversation_row(conv, has_rule).into_element()
                        }
                    },
                )
                .key_at(move |i| {
                    items.with(|list| list.get(i).map(|c| c.id.clone()).unwrap_or_default())
                })
                .estimated_item_size(|| {
                    if mailstream_nsh_core::layout::is_touch_compact() {
                        px(92.0)
                    } else {
                        px(62.0)
                    }
                })
                .content_padding_x(|| {
                    if mailstream_nsh_core::layout::is_touch_compact() {
                        px(0.0)
                    } else {
                        px(6.0)
                    }
                })
                .content_padding_y(px(6.0))
                .load_more_threshold(1.5)
                .on_load_more(|| store::load_more_mail(store::PagedView::Bundle, false))
                .footer(load_more_footer(store::PagedView::Bundle))
                .flex_1()
                .test_id("bundle-list"),
            ),
    )
    .absolute()
    .inset_0()
}


/// Bottom pagination footer shown in both the main list and open Smart Bundle while older mail
/// can still be loaded (matches `GPUI/src/ui/list.rs::render_more_footer`).
fn load_more_footer(paged_view: store::PagedView) -> View {
    let s = store::store();
    let tid = match paged_view {
        store::PagedView::List => "list-load-more",
        store::PagedView::Bundle => "bundle-load-more",
    };

    view().child(dynamic(move || {
        if s.search_active.get() || s.next_cursor.with(|n| n.is_none()) {
            return None;
        }
        if s.loading_more.get() {
            return Some(
                view()
                    .py(px(12.0))
                    .items_center()
                    .justify_center()
                    .test_id(tid)
                    .child(
                        text("Loading older mail…")
                            .text_size(px(12.0))
                            .text_color(Colors::muted()),
                    )
                    .into_element(),
            );
        }
        let err = s.more_error.get();
        Some(
            view()
                .py(px(10.0))
                .gap(px(6.0))
                .items_center()
                .justify_center()
                .when_some(err, |v, msg| {
                    v.child(
                        text(msg)
                            .px(px(12.0))
                            .text_size(px(11.5))
                            .text_color(Colors::muted()),
                    )
                })
                .child(
                    view()
                        .px(px(12.0))
                        .py(px(5.0))
                        .rounded(px(8.0))
                        .cursor(Cursor::Pointer)
                        .test_id(tid)
                        .role(AccessibilityRole::Button)
                        .hover(|st| st.bg(Colors::hover()))
                        .active(|st| st.bg(Colors::pressed()))
                        .on_press(move || store::load_more_mail(paged_view, true))
                        .child(
                            text("Load older mail")
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(Colors::accent()),
                        ),
                )
                .into_element(),
        )
    }))
}
fn empty_state(title: &'static str, detail: impl Into<SharedString>) -> View {
    let detail: SharedString = detail.into();
    view()
        .flex_1()
        .items_center()
        .justify_center()
        .p(px(28.0))
        .gap(px(6.0))
        .child(icon(icons::MAIL, 32.0, Colors::faint()))
        .child(
            text(title)
                .text_size(px(14.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(Colors::text()),
        )
        .child(
            text(detail)
                .text_size(px(12.5))
                .text_color(Colors::muted()),
        )
}
