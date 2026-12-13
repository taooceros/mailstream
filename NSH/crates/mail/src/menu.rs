//! Conversation & Smart Bundle context / long-press secondary menu modeled on `GPUI/src/ui/menu.rs`.
//!
//! - On desktop (`macOS`, `Linux`, `Windows`), uses NSH's native desktop popup menu (`popup_menu_at`).
//! - On mobile (`Android`, `iOS`), where `popup_menu_at` is a no-op, presents an adaptive secondary
//!   menu overlay triggered by long press (with haptic feedback) or secondary click:
//!   - Compact phone widths: a Material 3 modal bottom action sheet above the system gesture bar,
//!     with context header, quick Reply / Reply All / Forward tiles, and grouped action rows.
//!   - Wide tablet widths: an anchored floating popover card clamped inside the viewport safe area.
//!
//! Both platforms share one action builder so single-row, multi-select, Waiting-on-you, and Smart
//! Bundle actions stay completely aligned.

use nsh_core::element::desktop::{MenuItem, popup_menu_at};
use nsh_core::prelude::*;

use mailstream_nsh_core::design::{Colors, icon, icon_uri, icons, popover_shadow};
use mailstream_nsh_core::engine::{self, Conversation};
use mailstream_nsh_core::layout::is_compact;
use mailstream_nsh_core::store::{self, ReplyMode, SmartBundle};
use mailstream_nsh_core::tags;

use crate::list;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActionTone {
    Normal,
    Waiting,
    Destructive,
}

#[derive(Clone, Debug, PartialEq)]
enum ActionKind {
    ResolveWaiting(Vec<String>),
    MarkWaiting(Vec<String>),
    Reply(String),
    ReplyAll(String),
    Forward(String),
    SetRead(Vec<String>, bool),
    SetStarred(Vec<String>, bool),
    Tag(Vec<String>, Option<(f32, f32)>),
    ToggleSelect(String),
    ClearSelection,
    Archive(Vec<String>),
    Restore(Vec<String>),
    Trash(Vec<String>),
    OpenBundle(SmartBundle),
}

#[derive(Clone, Debug, PartialEq)]
struct MenuAction {
    test_id: &'static str,
    label: String,
    icon_svg: &'static str,
    tone: ActionTone,
    kind: ActionKind,
}

#[derive(Clone, Debug, PartialEq)]
struct MenuSpec {
    title: String,
    subtitle: Option<String>,
    meta: Option<String>,
    position: Option<(f32, f32)>,
    quick_actions: Vec<MenuAction>,
    groups: Vec<Vec<MenuAction>>,
}

#[derive(Clone)]
struct MenuState {
    open: Signal<Option<MenuSpec>>,
}

impl Default for MenuState {
    fn default() -> Self {
        Self { open: signal(None) }
    }
}

fn menu_state() -> MenuState {
    global::<MenuState>().get_untracked()
}

/// Whether the mobile/Android secondary menu overlay is currently visible.
pub fn is_open() -> bool {
    menu_state().open.with_untracked(Option::is_some)
}

/// Dismisses the mobile/Android secondary menu overlay if open.
pub fn close() {
    if is_open() {
        menu_state().open.set(None);
    }
}

fn execute_action(kind: ActionKind) {
    close();
    match kind {
        ActionKind::ResolveWaiting(ids) => store::set_waiting_many(ids, false),
        ActionKind::MarkWaiting(ids) => store::set_waiting_many(ids, true),
        ActionKind::Reply(id) => store::open_compose_for_conversation(id, ReplyMode::Reply),
        ActionKind::ReplyAll(id) => store::open_compose_for_conversation(id, ReplyMode::ReplyAll),
        ActionKind::Forward(id) => store::open_compose_for_conversation(id, ReplyMode::Forward),
        ActionKind::SetRead(ids, read) => store::set_read_many(ids, read),
        ActionKind::SetStarred(ids, starred) => store::set_starred_many(ids, starred),
        ActionKind::Tag(ids, pos) => tags::open_for(ids, pos),
        ActionKind::ToggleSelect(id) => list::toggle_row_selection(&id),
        ActionKind::ClearSelection => {
            list::clear_selection();
        }
        ActionKind::Archive(ids) => {
            list::clear_selection();
            store::archive_many(ids);
        }
        ActionKind::Restore(ids) => {
            list::clear_selection();
            store::restore_many(ids);
        }
        ActionKind::Trash(ids) => {
            list::clear_selection();
            store::trash_many(ids);
        }
        ActionKind::OpenBundle(bundle) => store::open_bundle(bundle),
    }
}

fn build_row_menu(
    anchor_id: &str,
    targets: &[Conversation],
    at: Option<(f32, f32)>,
    anchor_selected: bool,
    include_select_action: bool,
) -> MenuSpec {
    let target_ids: Vec<String> = targets.iter().map(|c| c.id.clone()).collect();
    let any = |pred: fn(&Conversation) -> bool| targets.iter().any(pred);
    let all = |pred: fn(&Conversation) -> bool| targets.iter().all(pred);

    let (title, subtitle, meta) = if targets.len() == 1 {
        let c = &targets[0];
        let sender = engine::conversation_sender(c);
        let subject = if !c.title.is_empty() {
            c.title.clone()
        } else if !c.subject.is_empty() {
            c.subject.clone()
        } else {
            "(no subject)".to_owned()
        };
        (
            sender,
            Some(subject),
            (!c.when.is_empty()).then(|| c.when.clone()),
        )
    } else {
        (format!("{} conversations", targets.len()), None, None)
    };

    let mut quick_actions = Vec::new();
    let mut groups: Vec<Vec<MenuAction>> = Vec::new();

    // Group 0: Resolve Waiting on You directly at top level when any target is waiting
    if targets.iter().any(|c| c.waiting) {
        let wait_ids: Vec<String> = targets
            .iter()
            .filter(|c| c.waiting)
            .map(|c| c.id.clone())
            .collect();
        groups.push(vec![MenuAction {
            test_id: "mail-menu-resolve-waiting",
            label: "Resolve Waiting on You".to_owned(),
            icon_svg: icons::CHECK_CIRCLE,
            tone: ActionTone::Waiting,
            kind: ActionKind::ResolveWaiting(wait_ids),
        }]);
    }

    // Group 1 (quick tiles on mobile / top group on desktop): Reply / Reply All / Forward
    if targets.len() == 1 {
        let cid = target_ids[0].clone();
        quick_actions.push(MenuAction {
            test_id: "mail-menu-reply",
            label: "Reply".to_owned(),
            icon_svg: icons::REPLY,
            tone: ActionTone::Normal,
            kind: ActionKind::Reply(cid.clone()),
        });
        quick_actions.push(MenuAction {
            test_id: "mail-menu-reply-all",
            label: "Reply All".to_owned(),
            icon_svg: icons::REPLY_ALL,
            tone: ActionTone::Normal,
            kind: ActionKind::ReplyAll(cid.clone()),
        });
        quick_actions.push(MenuAction {
            test_id: "mail-menu-forward",
            label: "Forward".to_owned(),
            icon_svg: icons::FORWARD,
            tone: ActionTone::Normal,
            kind: ActionKind::Forward(cid),
        });
    }

    // Group 2: Read / Unread & Star / Unstar
    let mark_read = any(|c| c.unread);
    let unstar = all(|c| c.starred);
    groups.push(vec![
        MenuAction {
            test_id: "mail-menu-read",
            label: if mark_read {
                "Mark as Read".to_owned()
            } else {
                "Mark as Unread".to_owned()
            },
            icon_svg: if mark_read {
                icons::MARK_READ
            } else {
                icons::MARK_UNREAD
            },
            tone: ActionTone::Normal,
            kind: ActionKind::SetRead(target_ids.clone(), mark_read),
        },
        MenuAction {
            test_id: "mail-menu-star",
            label: if unstar {
                "Unstar".to_owned()
            } else {
                "Star".to_owned()
            },
            icon_svg: if unstar {
                icons::STAR_FILL
            } else {
                icons::STAR
            },
            tone: ActionTone::Normal,
            kind: ActionKind::SetStarred(target_ids.clone(), !unstar),
        },
    ]);

    // Group 3: Waiting on you, Tag…, and (on mobile) Select / Clear Selection
    let mut organize = Vec::new();
    let can_wait_or_resolve = targets.iter().any(|c| c.waiting || c.can_mark_waiting());
    let resolve_waiting = targets.iter().any(|c| c.waiting);
    if can_wait_or_resolve && !resolve_waiting {
        let wait_ids: Vec<String> = targets
            .iter()
            .filter(|c| c.can_mark_waiting())
            .map(|c| c.id.clone())
            .collect();
        organize.push(MenuAction {
            test_id: "mail-menu-mark-waiting",
            label: "Mark as Waiting on You".to_owned(),
            icon_svg: icons::SCHEDULE,
            tone: ActionTone::Normal,
            kind: ActionKind::MarkWaiting(wait_ids),
        });
    }

    organize.push(MenuAction {
        test_id: "mail-menu-tag",
        label: "Tag…".to_owned(),
        icon_svg: icons::LABEL,
        tone: ActionTone::Normal,
        kind: ActionKind::Tag(target_ids.clone(), at),
    });

    if include_select_action {
        if targets.len() > 1 {
            organize.push(MenuAction {
                test_id: "mail-menu-select",
                label: "Clear Selection".to_owned(),
                icon_svg: icons::CLOSE,
                tone: ActionTone::Normal,
                kind: ActionKind::ClearSelection,
            });
        } else {
            organize.push(MenuAction {
                test_id: "mail-menu-select",
                label: if anchor_selected {
                    "Deselect".to_owned()
                } else {
                    "Select".to_owned()
                },
                icon_svg: if anchor_selected {
                    icons::CLOSE
                } else {
                    icons::CHECK
                },
                tone: ActionTone::Normal,
                kind: ActionKind::ToggleSelect(anchor_id.to_owned()),
            });
        }
    }
    groups.push(organize);

    // Group 4: Archive / Move to Inbox / Move to Trash
    let mut disposal = Vec::new();
    if any(Conversation::can_archive) {
        let arch_ids: Vec<String> = targets
            .iter()
            .filter(|c| c.can_archive())
            .map(|c| c.id.clone())
            .collect();
        disposal.push(MenuAction {
            test_id: "mail-menu-archive",
            label: "Archive".to_owned(),
            icon_svg: icons::ARCHIVE,
            tone: ActionTone::Normal,
            kind: ActionKind::Archive(arch_ids),
        });
    }

    if any(Conversation::can_restore) {
        let rest_ids: Vec<String> = targets
            .iter()
            .filter(|c| c.can_restore())
            .map(|c| c.id.clone())
            .collect();
        disposal.push(MenuAction {
            test_id: "mail-menu-restore",
            label: "Move to Inbox".to_owned(),
            icon_svg: icons::MOVE_INBOX,
            tone: ActionTone::Normal,
            kind: ActionKind::Restore(rest_ids),
        });
    }

    disposal.push(MenuAction {
        test_id: "mail-menu-trash",
        label: "Move to Trash".to_owned(),
        icon_svg: icons::DELETE,
        tone: ActionTone::Destructive,
        kind: ActionKind::Trash(target_ids),
    });
    groups.push(disposal);

    MenuSpec {
        title,
        subtitle,
        meta,
        position: at,
        quick_actions,
        groups,
    }
}

fn build_bundle_menu(
    bundle: SmartBundle,
    convs: &[Conversation],
    at: Option<(f32, f32)>,
) -> MenuSpec {
    let label = bundle.label();
    let count = convs.len();
    let unread_ids: Vec<String> = convs
        .iter()
        .filter(|c| c.unread)
        .map(|c| c.id.clone())
        .collect();
    let arch_ids: Vec<String> = convs
        .iter()
        .filter(|c| c.can_archive())
        .map(|c| c.id.clone())
        .collect();
    let all_ids: Vec<String> = convs.iter().map(|c| c.id.clone()).collect();

    let noun = if count == 1 {
        "conversation"
    } else {
        "conversations"
    };
    let subtitle = if unread_ids.is_empty() {
        Some(format!("{count} {noun}"))
    } else {
        Some(format!("{count} {noun} · {} unread", unread_ids.len()))
    };

    let mut groups = vec![vec![MenuAction {
        test_id: "mail-menu-bundle-open",
        label: format!("Open {label}"),
        icon_svg: icons::OPEN_IN_NEW,
        tone: ActionTone::Normal,
        kind: ActionKind::OpenBundle(bundle),
    }]];

    let mut bulk = Vec::new();
    if !unread_ids.is_empty() {
        bulk.push(MenuAction {
            test_id: "mail-menu-bundle-read",
            label: "Mark All as Read".to_owned(),
            icon_svg: icons::MARK_READ,
            tone: ActionTone::Normal,
            kind: ActionKind::SetRead(unread_ids, true),
        });
    }
    if !arch_ids.is_empty() {
        bulk.push(MenuAction {
            test_id: "mail-menu-bundle-archive",
            label: "Archive All".to_owned(),
            icon_svg: icons::ARCHIVE,
            tone: ActionTone::Normal,
            kind: ActionKind::Archive(arch_ids),
        });
    }
    if !all_ids.is_empty() {
        bulk.push(MenuAction {
            test_id: "mail-menu-bundle-trash",
            label: "Move All to Trash".to_owned(),
            icon_svg: icons::DELETE,
            tone: ActionTone::Destructive,
            kind: ActionKind::Trash(all_ids),
        });
    }
    if !bulk.is_empty() {
        groups.push(bulk);
    }

    MenuSpec {
        title: label.to_owned(),
        subtitle,
        meta: None,
        position: at,
        quick_actions: Vec::new(),
        groups,
    }
}

fn to_desktop_items(spec: MenuSpec) -> Vec<MenuItem> {
    let mut items: Vec<MenuItem> = Vec::new();
    let mut all_groups: Vec<Vec<MenuAction>> = Vec::new();

    // Preserve desktop's exact ordering: Resolve Waiting on You (if present) first, then Reply/Forward,
    // then remaining groups.
    let mut groups = spec.groups.into_iter();
    if let Some(first) = groups.next() {
        let starts_with_resolve = first
            .first()
            .is_some_and(|a| matches!(a.kind, ActionKind::ResolveWaiting(_)));
        if starts_with_resolve {
            all_groups.push(first);
            if !spec.quick_actions.is_empty() {
                all_groups.push(spec.quick_actions);
            }
        } else {
            if !spec.quick_actions.is_empty() {
                all_groups.push(spec.quick_actions);
            }
            all_groups.push(first);
        }
    } else if !spec.quick_actions.is_empty() {
        all_groups.push(spec.quick_actions);
    }
    all_groups.extend(groups);

    for (idx, group) in all_groups.into_iter().enumerate() {
        if group.is_empty() {
            continue;
        }
        if idx > 0 && !items.is_empty() {
            items.push(MenuItem::separator());
        }
        for action in group {
            let kind = action.kind;
            let mut item = MenuItem::new(action.label)
                .icon(icon_uri(action.icon_svg))
                .on_select(move || execute_action(kind.clone()));
            if action.tone == ActionTone::Destructive {
                item = item.destructive(true);
            }
            items.push(item);
        }
    }
    items
}

fn use_mobile_menu() -> bool {
    static FORCE: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("MAILSTREAM_MOBILE_MENU").is_some());
    !os().is_desktop() || *FORCE
}

fn present_menu(spec: MenuSpec, at: Point<Points>) {
    if !use_mobile_menu() {
        let items = to_desktop_items(spec);
        let _ = popup_menu_at(items, at);
    } else {
        tags::close();
        haptic(Haptic::Impact(HapticImpact::Medium));
        menu_state().open.set(Some(spec));
    }
}

/// Opens the context / long-press secondary menu for conversation `id` at window coordinates `at`.
pub fn open_for_row(id: String, at: Point<Points>) {
    let Some(conversation) = store::find_conversation(&id) else {
        return;
    };

    let anchor_selected = list::is_multi_selected(&id);
    // On a multi-selected row, act on all selected conversations (matching GPUI MS-305).
    let targets: Vec<Conversation> = if anchor_selected {
        let picked: Vec<Conversation> = list::selected_ids()
            .into_iter()
            .filter_map(|cid| store::find_conversation(&cid))
            .collect();
        if picked.is_empty() {
            vec![conversation]
        } else {
            picked
        }
    } else {
        vec![conversation]
    };

    let mobile = use_mobile_menu();
    let tag_pos = if !mobile || !is_compact() {
        Some((at.x.0, at.y.0))
    } else {
        None
    };
    let spec = build_row_menu(&id, &targets, tag_pos, anchor_selected, mobile);
    present_menu(spec, at);
}

/// Opens the context / long-press secondary menu for a Smart Bundle row at window coordinates `at`.
pub fn open_for_bundle(bundle: SmartBundle, at: Point<Points>) {
    let convs = store::bundle_conversations(bundle);
    let pos = if !use_mobile_menu() || !is_compact() {
        Some((at.x.0, at.y.0))
    } else {
        None
    };
    let spec = build_bundle_menu(bundle, &convs, pos);
    present_menu(spec, at);
}

fn action_colors(tone: ActionTone) -> (AdaptiveColor, AdaptiveColor) {
    match tone {
        ActionTone::Normal => (Colors::glyph(), Colors::text()),
        ActionTone::Waiting => (Colors::waiting(), Colors::waiting()),
        ActionTone::Destructive => (Colors::danger(), Colors::danger()),
    }
}

fn render_quick_tile(action: MenuAction) -> View {
    let (icon_color, text_color) = action_colors(action.tone);
    let kind = action.kind;
    let label = action.label;
    view()
        .flex_1()
        .h(px(56.0))
        .px(px(6.0))
        .rounded(px(12.0))
        .bg(Colors::fill())
        .items_center()
        .justify_center()
        .gap(px(5.0))
        .cursor(Cursor::Pointer)
        .role(AccessibilityRole::Button)
        .label(label.clone())
        .test_id(action.test_id)
        .hover(|st| st.bg(Colors::hover()))
        .active(|st| st.bg(Colors::pressed()))
        .on_press(move || execute_action(kind.clone()))
        .child(icon(action.icon_svg, 18.0, icon_color))
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(text_color)
                .number_of_lines(1),
        )
}

fn render_action_row(action: MenuAction, compact: bool) -> View {
    let (icon_color, text_color) = action_colors(action.tone);
    let kind = action.kind;
    let label = action.label;
    let weight = if action.tone == ActionTone::Waiting {
        FontWeight::SEMIBOLD
    } else {
        FontWeight::MEDIUM
    };
    view()
        .h(if compact { px(46.0) } else { px(38.0) })
        .px(if compact { px(16.0) } else { px(12.0) })
        .flex_row()
        .items_center()
        .gap(if compact { px(14.0) } else { px(10.0) })
        .cursor(Cursor::Pointer)
        .role(AccessibilityRole::Button)
        .label(label.clone())
        .test_id(action.test_id)
        .hover(|st| st.bg(Colors::hover()))
        .active(|st| st.bg(Colors::pressed()))
        .on_press(move || execute_action(kind.clone()))
        .child(icon(action.icon_svg, if compact { 19.0 } else { 16.5 }, icon_color))
        .child(
            text(label)
                .flex_1()
                .min_w(px(0.0))
                .text_size(if compact { px(14.5) } else { px(13.0) })
                .font_weight(weight)
                .text_color(text_color)
                .number_of_lines(1),
        )
}

fn render_menu_body(spec: MenuSpec, compact: bool, max_list_h: f32) -> View {
    let mut header = view()
        .px(if compact { px(16.0) } else { px(12.0) })
        .pt(if compact { px(6.0) } else { px(10.0) })
        .pb(px(10.0))
        .border_b_1()
        .border_color(Colors::line())
        .gap(px(2.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    text(spec.title)
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(if compact { px(15.0) } else { px(13.0) })
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Colors::text())
                        .number_of_lines(1),
                )
                .when_some(spec.meta, |v, when| {
                    v.child(
                        text(when)
                            .flex_shrink_0()
                            .text_size(px(12.0))
                            .text_color(Colors::muted()),
                    )
                }),
        );

    if let Some(sub) = spec.subtitle {
        header = header.child(
            text(sub)
                .text_size(if compact { px(13.0) } else { px(11.5) })
                .text_color(Colors::muted())
                .number_of_lines(1),
        );
    }

    let mut groups_col = view().py(px(4.0));
    let mut rendered_groups = 0usize;
    for group in spec.groups {
        if group.is_empty() {
            continue;
        }
        if rendered_groups > 0 {
            groups_col = groups_col.child(
                view()
                    .my(px(4.0))
                    .mx(if compact { px(16.0) } else { px(10.0) })
                    .h(px(1.0))
                    .bg(Colors::line()),
            );
        }
        for action in group {
            groups_col = groups_col.child(render_action_row(action, compact));
        }
        rendered_groups += 1;
    }

    let has_quick = !spec.quick_actions.is_empty();
    let quick_row = has_quick.then(|| {
        let mut row = view()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(if compact { px(12.0) } else { px(10.0) })
            .py(px(10.0))
            .border_b_1()
            .border_color(Colors::line());
        for action in spec.quick_actions {
            row = row.child(render_quick_tile(action));
        }
        row
    });

    view()
        .when(compact, |v| {
            v.child(
                view()
                    .pt(px(8.0))
                    .pb(px(4.0))
                    .items_center()
                    .child(
                        view()
                            .w(px(36.0))
                            .h(px(4.0))
                            .rounded_full()
                            .bg(Colors::border()),
                    ),
            )
        })
        .child(header)
        .when_some(quick_row, |v, qr| v.child(qr))
        .child(
            scroll()
                .max_h(px(max_list_h))
                .child(groups_col),
        )
}

/// Mobile/Android secondary menu overlay mounted at the root shell.
pub fn context_menu_overlay() -> impl IntoElement {
    let ms = menu_state();
    let s = store::store();
    let last_nav = signal((s.section.get_untracked(), s.mailbox.get_untracked()));
    effect(move || {
        let cur = (s.section.get(), s.mailbox.get());
        if last_nav.get_untracked() != cur {
            last_nav.set(cur);
            close();
        }
    });

    dynamic(move || {
        let spec = ms.open.get()?;
        let win = window();
        let safe = safe_area();
        let win_w = if win.width.0 > 0.0 { win.width.0 } else { 390.0 };
        let win_h = if win.height.0 > 0.0 { win.height.0 } else { 844.0 };
        let compact = is_compact();

        if compact {
            let safe_h = safe.left.0 + safe.right.0;
            let sheet_w = (win_w - safe_h - 16.0).clamp(260.0, 420.0);
            let max_list_h = (win_h - safe.top.0 - safe.bottom.0 - 200.0).max(160.0);
            return Some(
                view()
                    .absolute()
                    .inset_0()
                    .bg(Colors::scrim())
                    .items_center()
                    .justify_end()
                    .pb(px(safe.bottom.0 + 10.0))
                    .pl(px(safe.left.0 + 8.0))
                    .pr(px(safe.right.0 + 8.0))
                    .test_id("mail-context-menu-overlay")
                    .on_press(close)
                    .child(
                        view()
                            .w(px(sheet_w))
                            .rounded(px(18.0))
                            .bg(Colors::background())
                            .border_1()
                            .border_color(Colors::card_border())
                            .shadow(popover_shadow())
                            .overflow_hidden()
                            .test_id("mail-context-menu")
                            // Absorb presses inside the sheet so tapping blank areas doesn't dismiss it.
                            .on_press(|| {})
                            .child(render_menu_body(spec, true, max_list_h)),
                    )
                    .into_element(),
            );
        }

        // Wide tablet viewport: anchored floating popover card clamped inside safe area.
        const POPOVER_W: f32 = 272.0;
        let min_left = safe.left.0 + 8.0;
        let min_top = safe.top.0 + 8.0;
        let panel_w = POPOVER_W.min((win_w - safe.left.0 - safe.right.0 - 16.0).max(220.0));
        let max_left = (win_w - safe.right.0 - panel_w - 8.0).max(min_left);
        let max_list_h = (win_h - safe.top.0 - safe.bottom.0 - 180.0).max(180.0);
        let est_h = (max_list_h + 130.0).min(420.0);
        let max_top = (win_h - safe.bottom.0 - est_h - 8.0).max(min_top);
        let (left, top) = match spec.position {
            Some((x, y)) => (x.clamp(min_left, max_left), y.clamp(min_top, max_top)),
            None => (
                ((win_w - panel_w) / 2.0).clamp(min_left, max_left),
                ((win_h - est_h) / 2.0).clamp(min_top, max_top),
            ),
        };

        Some(
            view()
                .absolute()
                .inset_0()
                .bg(AdaptiveColor::TRANSPARENT)
                .test_id("mail-context-menu-overlay")
                .on_press(close)
                .child(
                    view()
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(panel_w))
                        .rounded(px(14.0))
                        .bg(Colors::background())
                        .border_1()
                        .border_color(Colors::border())
                        .shadow(popover_shadow())
                        .overflow_hidden()
                        .test_id("mail-context-menu")
                        .on_press(|| {})
                        .child(render_menu_body(spec, false, max_list_h)),
                )
                .into_element(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mailstream_nsh_core::engine::{Address, Avatar, Category, MailboxRole};

    fn sample_conv(id: &str, unread: bool, starred: bool, waiting: bool) -> Conversation {
        Conversation {
            id: id.to_owned(),
            account: "acc-1".to_owned(),
            subject: format!("Subject {id}"),
            date: None,
            from: Some(Address {
                name: Some("Alice".to_owned()),
                email: "alice@example.com".to_owned(),
            }),
            from_me: false,
            peers: Vec::new(),
            participants: vec!["Alice".to_owned()],
            message_count: 1,
            unread,
            starred,
            has_attachment: false,
            mailboxes: vec![MailboxRole::Inbox],
            snippet: None,
            category: Some(Category::People),
            waiting,
            labels: Vec::new(),
            categorizing: false,
            started: false,
            tag: String::new(),
            title: String::new(),
            when: "10:15".to_owned(),
            section: String::new(),
            avatar: Avatar {
                initial: "A".to_owned(),
                slot: 0,
            },
        }
    }

    #[test]
    fn single_row_mobile_menu_includes_quick_replies_select_and_waiting() {
        let conv = sample_conv("c1", true, false, true);
        let spec = build_row_menu("c1", &[conv], None, false, true);

        let quick_labels: Vec<&str> = spec.quick_actions.iter().map(|a| a.label.as_str()).collect();
        assert_eq!(quick_labels, vec!["Reply", "Reply All", "Forward"]);

        let flat_labels: Vec<&str> = spec
            .groups
            .iter()
            .flatten()
            .map(|a| a.label.as_str())
            .collect();
        assert_eq!(flat_labels[0], "Resolve Waiting on You");
        assert!(flat_labels.contains(&"Mark as Read"));
        assert!(flat_labels.contains(&"Star"));
        assert!(flat_labels.contains(&"Tag…"));
        assert!(flat_labels.contains(&"Select"));
        assert!(flat_labels.contains(&"Archive"));
        assert!(flat_labels.contains(&"Move to Trash"));
        assert!(!flat_labels.contains(&"Mark as Waiting on You"));
    }

    #[test]
    fn multi_select_mobile_menu_omits_reply_and_offers_clear_selection() {
        let c1 = sample_conv("c1", false, true, false);
        let c2 = sample_conv("c2", false, true, false);
        let spec = build_row_menu("c1", &[c1, c2], None, true, true);

        assert_eq!(spec.title, "2 conversations");
        assert!(spec.quick_actions.is_empty());

        let flat_labels: Vec<&str> = spec
            .groups
            .iter()
            .flatten()
            .map(|a| a.label.as_str())
            .collect();
        assert!(flat_labels.contains(&"Mark as Unread"));
        assert!(flat_labels.contains(&"Unstar"));
        assert!(flat_labels.contains(&"Clear Selection"));
        assert!(flat_labels.contains(&"Archive"));
    }

    #[test]
    fn bundle_menu_surfaces_open_read_archive_and_trash() {
        let c1 = sample_conv("b1", true, false, false);
        let c2 = sample_conv("b2", false, false, false);
        let spec = build_bundle_menu(SmartBundle::Category(Category::Notification), &[c1, c2], None);

        assert_eq!(spec.title, "Notifications");
        assert_eq!(spec.subtitle.as_deref(), Some("2 conversations · 1 unread"));
        let flat_labels: Vec<&str> = spec
            .groups
            .iter()
            .flatten()
            .map(|a| a.label.as_str())
            .collect();
        assert_eq!(
            flat_labels,
            vec![
                "Open Notifications",
                "Mark All as Read",
                "Archive All",
                "Move All to Trash"
            ]
        );
    }
}
