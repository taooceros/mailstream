//! Full Compose Column UI aligned with `GPUI/src/compose.rs`, `GPUI/src/compose/column.rs`,
//! and `GPUI/src/compose/attachments.rs`:
//! - Docked column (resizable & swappable), floating card, and minimized bottom-right capsule
//! - Multi-draft tabs with dynamic titles and discard protection
//! - From account / send-as selector
//! - To / Cc / Bcc recipient chips with `contacts.search` autocomplete (arrow keys, Enter, Backspace)
//! - Native file chooser (`nsh_core::file_dialog`), drag-and-drop (`on_file_drop`), paste, and pills
//! - Markdown formatting toolbar & shortcuts (`⌘Enter`, `⇧⌘A`, `⌘B`, `⌘I`, `⌘K`, `⌘⇧X`, `⌘E`, `⌘W`)

pub mod attachments;
pub mod column;
pub mod format;

use std::cell::Cell;
use std::rc::Rc;

use nsh_core::keymap::When;
use nsh_core::prelude::*;
use nsh_base::input;

use mailstream_nsh_core::design::{Colors, account_color, avatar_circle, icon, icon_button, icons, island_shadow, popover_shadow};
use mailstream_nsh_core::shortcuts;
use mailstream_nsh_core::store;

pub use column::{
    DraftTab, FocusField, RecipientField, compose_store, handle_escape, is_docked, is_floating,
    is_minimized, is_minimized_untracked, is_open, is_open_untracked, open_forward,
    open_moved_reply, open_new, open_new_tab, open_reply, pick_files_for_active,
    request_close_active, send_active,
};

fn always_key() -> KeyOptions {
    let mut opts = KeyOptions::default();
    opts.when = When::Always;
    opts
}


/// Registers compose action callbacks with `mailstream_nsh_core::store`.
pub fn register_hooks() {
    store::register_compose_hooks(store::ComposeHooks {
        open_new,
        open_reply,
        open_forward,
        open_moved_reply,
        send_active,
    });
}

/// Registers global shortcut `mod+shift+o` (`⇧⌘O` / `Ctrl+Shift+O`) to move the reader's inline
/// quick reply to the Compose Column.
pub fn bind_global_keys() {
    on_key_with("mod+shift+o", always_key(), |_| {
        if store::store().active_thread.get_untracked().is_some() {
            store::move_quick_reply_to_compose();
        }
    });
}

/// Docked compose column rendered on the leading side of the mail workspace when `swapped == true`.
pub fn compose_docked_leading() -> AnyElement {
    let cs = compose_store();
    dynamic(move || {
        let compact = mailstream_nsh_core::layout::is_compact();
        if compact || !is_docked() || !cs.swapped.get() {
            return None;
        }
        Some(
            view()
                .flex_row()
                .h(relative(1.0))
                .child(docked_column_shell())
                .child(column_resize_gap(true)),
        )
    })
    .into_element()
}

/// Docked compose column rendered on the trailing edge of the mail workspace when `swapped == false`.
pub fn compose_docked_trailing() -> AnyElement {
    let cs = compose_store();
    dynamic(move || {
        let compact = mailstream_nsh_core::layout::is_compact();
        if compact || !is_docked() || cs.swapped.get() {
            return None;
        }
        Some(
            view()
                .flex_row()
                .h(relative(1.0))
                .child(column_resize_gap(false))
                .child(docked_column_shell()),
        )
    })
    .into_element()
}

/// Floating compose card (desktop float or compact fullscreen) and minimized bottom-right capsule.
pub fn compose_overlay() -> AnyElement {
    let cs = compose_store();
    dynamic(move || {
        if !is_open() {
            return None;
        }
        if cs.stashed.get() {
            return Some(minimized_capsule().into_element());
        }
        let compact = mailstream_nsh_core::layout::is_compact();
        if compact {
            return Some(compact_fullscreen_compose().into_element());
        }
        if cs.floating.get() {
            return Some(floating_compose_card().into_element());
        }
        None
    })
    .into_element()
}

fn with_file_drop(v: View) -> View {
    let cs = compose_store();
    v.on_file_drag_enter(move |_: &FileDragEvent| cs.dragging_files.set(true))
        .on_file_drag_leave(move || cs.dragging_files.set(false))
        .on_file_drop(move |ev: &FileDropEvent| column::handle_file_drop(ev))
}

fn docked_column_max_width(reader_open: bool) -> f32 {
    let vw = window().width.0;
    if vw > 0.0 && reader_open && vw < 1360.0 {
        (vw - 814.0).clamp(column::MIN_COLUMN_WIDTH, column::MAX_COLUMN_WIDTH)
    } else {
        column::MAX_COLUMN_WIDTH
    }
}

fn current_float_rect_tracked(
    float_origin: Signal<Option<(f32, f32)>>,
    float_size: Signal<(f32, f32)>,
) -> (f32, f32, f32, f32) {
    let win = window();
    column::clamp_float_rect(float_origin.get(), float_size.get(), win.width.0, win.height.0)
}

fn current_float_rect_untracked(
    float_origin: Signal<Option<(f32, f32)>>,
    float_size: Signal<(f32, f32)>,
) -> (f32, f32, f32, f32) {
    let win = window();
    column::clamp_float_rect(
        float_origin.get_untracked(),
        float_size.get_untracked(),
        win.width.0,
        win.height.0,
    )
}

fn docked_column_shell() -> View {
    let cs = compose_store();
    with_file_drop(
        view()
            .w(move || {
                let w = cs.width.get();
                let max_fit = docked_column_max_width(store::store().selected_id.get().is_some());
                px(w.clamp(column::MIN_COLUMN_WIDTH, max_fit))
            })
            .h(relative(1.0))
            .rounded(px(14.0))
            .bg(Colors::background())
            .border_1()
            .border_color(Colors::card_border())
            .shadow(island_shadow())
            .overflow_hidden()
            .test_id("compose-column")
            .child(compose_panel(false, false)),
    )
}

/// 10pt draggable resize gap beside the docked compose column.
fn column_resize_gap(leading: bool) -> View {
    let cs = compose_store();
    let dragging = signal(false);
    let drag_start: Rc<Cell<Option<(f32, f32)>>> = Rc::new(Cell::new(None));
    let ds_grant = drag_start.clone();
    let ds_move = drag_start.clone();
    let ds_release = drag_start.clone();
    let ds_term = drag_start.clone();

    view()
        .w(px(10.0))
        .h(relative(1.0))
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .cursor(Cursor::ColResize)
        .test_id("compose-resize-handle")
        .on_press(move |ev: &PressEvent| {
            if ev.clicks >= 2 {
                column::set_column_width(column::DEFAULT_COLUMN_WIDTH);
            }
        })
        .claim_touches(TouchClaim::on_start())
        .on_responder_grant(move |ev: &ResponderEvent| {
            let max_fit =
                docked_column_max_width(store::store().selected_id.get_untracked().is_some());
            let cur_w = cs
                .width
                .get_untracked()
                .clamp(column::MIN_COLUMN_WIDTH, max_fit);
            dragging.set(true);
            ds_grant.set(Some((cur_w, ev.page.x.0)));
        })
        .on_responder_move(move |ev: &ResponderEvent| {
            let Some((start_w, start_x)) = ds_move.get() else {
                return;
            };
            let dx = ev.page.x.0 - start_x;
            let next = if leading {
                start_w + dx
            } else {
                start_w - dx
            };
            let max_fit =
                docked_column_max_width(store::store().selected_id.get_untracked().is_some());
            column::set_column_width(next.clamp(column::MIN_COLUMN_WIDTH, max_fit));
        })
        .on_responder_release(move |_: &ResponderEvent| {
            dragging.set(false);
            ds_release.set(None);
        })
        .on_responder_terminate(move |_: &ResponderEvent| {
            dragging.set(false);
            ds_term.set(None);
        })
        .hover(|s| s.bg(Colors::hover()))
        .child(
            view()
                .w(px(3.0))
                .h(px(36.0))
                .rounded_full()
                .bg(Colors::border())
                .opacity(move || if dragging.get() { 0.85_f32 } else { 0.32_f32 }),
        )
}

fn compact_fullscreen_compose() -> View {
    with_file_drop(
        view()
            .absolute()
            .inset_0()
            .pt(move || safe_area().top)
            .pb(move || px(safe_area().bottom.0.max(keyboard_height().0)))
            .pl(move || safe_area().left)
            .pr(move || safe_area().right)
            .bg(Colors::background())
            .test_id("compose-column")
            .child(compose_panel(false, true)),
    )
}

fn floating_compose_card() -> View {
    let cs = compose_store();
    let float_origin = cs.float_origin;
    let float_size = cs.float_size;
    // (grab_x, grab_y, anchor_right, anchor_bottom)
    let resize_state: Rc<Cell<Option<(f32, f32, f32, f32)>>> = Rc::new(Cell::new(None));
    let r_grant = resize_state.clone();
    let r_move = resize_state.clone();
    let r_release = resize_state.clone();
    let r_term = resize_state.clone();

    view()
        .absolute()
        .inset_0()
        .pointer_events(PointerEvents::BoxNone)
        .child(with_file_drop(
            view()
                .absolute()
                .left(move || px(current_float_rect_tracked(float_origin, float_size).0))
                .top(move || px(current_float_rect_tracked(float_origin, float_size).1))
                .w(move || px(current_float_rect_tracked(float_origin, float_size).2))
                .h(move || px(current_float_rect_tracked(float_origin, float_size).3))
                .rounded(px(14.0))
                .bg(Colors::background())
                .border_1()
                .border_color(Colors::border())
                .shadow(popover_shadow())
                .overflow_hidden()
                .test_id("compose-floating")
                .child(compose_panel(true, false))
                .child(
                    view()
                        .absolute()
                        .top(px(0.0))
                        .left(px(0.0))
                        .w(px(14.0))
                        .h(px(14.0))
                        .cursor(Cursor::NwseResize)
                        .test_id("compose-float-resize")
                        .claim_touches(TouchClaim::on_start())
                        .on_responder_grant(move |ev: &ResponderEvent| {
                            let (left, top, w, h) =
                                current_float_rect_untracked(float_origin, float_size);
                            r_grant.set(Some((
                                ev.page.x.0 - left,
                                ev.page.y.0 - top,
                                left + w,
                                top + h,
                            )));
                        })
                        .on_responder_move(move |ev: &ResponderEvent| {
                            let Some((gx, gy, ar, ab)) = r_move.get() else {
                                return;
                            };
                            let win = window();
                            let ((nl, nt), (nw, nh)) = column::resize_float_from_top_left(
                                ev.page.x.0,
                                ev.page.y.0,
                                gx,
                                gy,
                                ar,
                                ab,
                                win.width.0,
                                win.height.0,
                            );
                            float_size.set((nw, nh));
                            float_origin.set(Some((nl, nt)));
                        })
                        .on_responder_release(move |_: &ResponderEvent| {
                            r_release.set(None);
                        })
                        .on_responder_terminate(move |_: &ResponderEvent| {
                            r_term.set(None);
                        }),
                ),
        ))
}

fn minimized_capsule() -> View {
    let cs = compose_store();
    let tab = column::active_tab();
    let count = cs.tabs.with(|t| t.len());

    view()
        .absolute()
        .right(px(column::FLOAT_MARGIN))
        .bottom(px(column::FLOAT_MARGIN))
        .rounded_full()
        .bg(Colors::capsule())
        .border_1()
        .border_color(Colors::border())
        .shadow(popover_shadow())
        .px(px(6.0))
        .py(px(5.0))
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .test_id("compose-minimized")
        .child(
            view()
                .h(px(30.0))
                .px(px(10.0))
                .rounded_full()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .cursor(Cursor::Pointer)
                .role(AccessibilityRole::Button)
                .hover(|s| s.bg(Colors::hover()))
                .on_press(column::restore)
                .test_id("compose-restore")
                .child(icon(icons::COMPOSE, 15.0, Colors::accent()))
                .child(
                    text(move || {
                        tab.as_ref()
                            .map(DraftTab::tab_title)
                            .unwrap_or_else(|| "Draft".to_owned())
                    })
                    .max_w(px(180.0))
                    .text_size(px(13.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(Colors::text())
                    .number_of_lines(1),
                )
                .when(count > 1, |v| {
                    v.child(
                        view()
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded_full()
                            .bg(Colors::chip())
                            .child(
                                text(format!("{count} drafts"))
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(Colors::muted()),
                            ),
                    )
                })
                .child(icon(icons::DOCK, 14.0, Colors::muted())),
        )
        .child(
            icon_button(icons::ADD, 16.0, Colors::glyph(), "New Message", column::open_new_tab)
                .test_id("compose-capsule-new"),
        )
}

/// Core compose panel mounted inside docked column, floating card, or compact sheet.
/// Registers all compose-scoped keyboard shortcuts while mounted (automatically unregisters on unmount).
fn compose_panel(floating: bool, compact: bool) -> View {
    let cs = compose_store();

    // Compose shortcuts active while this panel is open (unregistered automatically when closed/minimized).
    on_key_with("mod+enter", always_key(), |_| column::send_active());
    on_key_with("mod+shift+a", always_key(), |_| column::pick_files_for_active());
    on_key_with("mod+w", always_key(), |_| column::request_close_active());
    on_key_with("tab", always_key(), |_| column::step_focus(false));
    on_key_with("shift+tab", always_key(), |_| column::step_focus(true));
    on_key_with("mod+b", always_key(), |_| column::apply_format_wrap("**"));
    on_key_with("mod+i", always_key(), |_| column::apply_format_wrap("*"));
    on_key_with("mod+k", always_key(), |_| column::apply_format_link());
    on_key_with("mod+shift+x", always_key(), |_| column::apply_format_wrap("~~"));
    on_key_with("mod+e", always_key(), |_| column::apply_format_wrap("`"));
    on_key_with(shortcuts::paste_plain_shortcut(), always_key(), |_| {
        column::paste_plain_text();
    });
    on_key_with("escape", always_key(), |_| {
        if shortcuts::is_help_open() {
            shortcuts::close_help();
            return;
        }
        let _ = column::handle_escape();
    });

    view()
        .flex_1()
        .h(relative(1.0))
        .relative()
        // Multi-draft tab strip (visible when 2+ drafts are open)
        .child(dynamic(move || {
            let tabs = cs.tabs.get();
            if tabs.len() <= 1 {
                return None;
            }
            let active_idx = cs.active.get();
            Some(render_tab_bar(tabs, active_idx))
        }))
        // Title bar (changes when switching active tab or placement flags)
        .child(dynamic(move || {
            let tab = column::active_tab()?;
            let tab_count = cs.tabs.with(|t| t.len());
            let swapped = cs.swapped.get();
            Some(render_title_bar(tab, tab_count, floating, compact, swapped))
        }))
        // Active draft editor (only rebuilds when switching to a different DraftTab.id!)
        .child(dynamic(move || {
            let tab = column::active_tab()?;
            Some(render_draft_body(tab))
        }))
        // File drag-and-drop overlay
        .child(dynamic(move || {
            if cs.dragging_files.get() {
                Some(attachments::drop_target_overlay())
            } else {
                None
            }
        }))
}

fn render_tab_bar(tabs: Vec<DraftTab>, active_idx: usize) -> View {
    let items = tabs.into_iter().enumerate().map(|(idx, tab)| {
        let selected = idx == active_idx;
        let glyph = tab.kind.glyph();
        let tab_for_title = tab.clone();
        let fg = if selected { Colors::text() } else { Colors::muted() };

        view()
            .h(px(28.0))
            .pl(px(8.0))
            .pr(px(4.0))
            .rounded(px(7.0))
            .flex_shrink_0()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .cursor(Cursor::Pointer)
            .when(selected, |v| v.bg(Colors::selection()))
            .when(!selected, |v| v.hover(|s| s.bg(Colors::hover())))
            .on_press(move || column::select_tab(idx))
            .test_id(&format!("compose-tab-{idx}"))
            .child(icon(glyph, 13.0, fg))
            .child(
                text(move || tab_for_title.tab_title())
                    .max_w(px(110.0))
                    .text_size(px(12.0))
                    .font_weight(if selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(fg)
                    .number_of_lines(1),
            )
            .child(
                view()
                    .w(px(18.0))
                    .h(px(18.0))
                    .flex_shrink_0()
                    .rounded_full()
                    .items_center()
                    .justify_center()
                    .cursor(Cursor::Pointer)
                    .hover(|s| s.bg(Colors::hover()))
                    .on_press(move || column::request_close_tab(idx))
                    .test_id(&format!("compose-tab-close-{idx}"))
                    .child(icon(icons::CLOSE, 11.0, Colors::muted())),
            )
    });

    view()
        .h(px(36.0))
        .px(px(8.0))
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .border_b_1()
        .border_color(Colors::line())
        .test_id("compose-tabs")
        .child(
            scroll()
                .horizontal()
                .flex_1()
                .min_w(px(0.0))
                .child(view().flex_row().items_center().gap(px(4.0)).child(items)),
        )
        .child(
            icon_button(
                icons::ADD,
                15.0,
                Colors::glyph(),
                "New Draft",
                column::open_new_tab,
            )
            .test_id("compose-tabs-new"),
        )
}

fn render_title_bar(
    tab: DraftTab,
    tab_count: usize,
    floating: bool,
    compact: bool,
    swapped: bool,
) -> View {
    let cs = compose_store();
    let title = tab.title.clone();
    let sending_sig = tab.sending;
    let tab_send = tab.clone();

    let mut bar = view()
        .h(px(46.0))
        .px(px(10.0))
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .border_b_1()
        .border_color(Colors::line())
        .test_id("compose-title-bar");

    if floating {
        let float_origin = cs.float_origin;
        let float_size = cs.float_size;
        let drag_offset: Rc<Cell<Option<(f32, f32)>>> = Rc::new(Cell::new(None));
        let do_grant = drag_offset.clone();
        let do_move = drag_offset.clone();
        let do_release = drag_offset.clone();
        let do_term = drag_offset.clone();
        bar = bar
            .cursor(Cursor::Grab)
            .claim_touches(TouchClaim::on_move().ask(|req: &ClaimRequest| {
                let d = req.event.gesture.delta;
                if d.x.0.abs() + d.y.0.abs() >= 3.0 {
                    req.claim();
                }
            }))
            .on_responder_grant(move |ev: &ResponderEvent| {
                let (left, top, _, _) = current_float_rect_untracked(float_origin, float_size);
                do_grant.set(Some((ev.page.x.0 - left, ev.page.y.0 - top)));
            })
            .on_responder_move(move |ev: &ResponderEvent| {
                let Some((gx, gy)) = do_move.get() else {
                    return;
                };
                let win = window();
                let (left, top) = column::drag_float_origin(
                    ev.page.x.0,
                    ev.page.y.0,
                    gx,
                    gy,
                    float_size.get_untracked(),
                    win.width.0,
                    win.height.0,
                );
                float_origin.set(Some((left, top)));
            })
            .on_responder_release(move |_: &ResponderEvent| {
                do_release.set(None);
            })
            .on_responder_terminate(move |_: &ResponderEvent| {
                do_term.set(None);
            });
    } else if !compact {
        bar = bar.window_drag(true);
    }

    // Left capsule: Close + Minimize
    let left_capsule = view()
        .window_drag(false)
        .flex_row()
        .items_center()
        .rounded(px(9.0))
        .bg(Colors::capsule())
        .border_1()
        .border_color(Colors::card_border())
        .p(px(2.0))
        .gap(px(2.0))
        .child(
            icon_button(
                icons::CLOSE,
                15.0,
                Colors::glyph(),
                shortcuts::with_shortcut("Close Draft", "mod+w"),
                column::request_close_active,
            )
            .test_id("compose-close"),
        )
        .when(!compact, |v| {
            v.child(
                icon_button(
                    icons::MINIMIZE,
                    15.0,
                    Colors::glyph(),
                    "Minimize",
                    column::minimize,
                )
                .test_id("compose-minimize"),
            )
        });

    // Right tools capsule: New draft (if single tab), Swap (if docked), Float/Dock, Attach
    let right_capsule = view()
        .window_drag(false)
        .flex_row()
        .items_center()
        .rounded(px(9.0))
        .bg(Colors::capsule())
        .border_1()
        .border_color(Colors::card_border())
        .p(px(2.0))
        .gap(px(2.0))
        .when(tab_count == 1 && !compact, |v| {
            v.child(
                icon_button(
                    icons::ADD,
                    15.0,
                    Colors::glyph(),
                    "New Draft",
                    column::open_new_tab,
                )
                .test_id("compose-new"),
            )
        })
        .when(!floating && !compact, |v| {
            v.child(
                icon_button(
                    icons::SWAP,
                    15.0,
                    Colors::glyph(),
                    if swapped {
                        "Move to the Right Edge"
                    } else {
                        "Move to the Other Side"
                    },
                    column::toggle_swapped,
                )
                .test_id("compose-swap"),
            )
        })
        .when(!compact, |v| {
            v.child(
                icon_button(
                    if floating { icons::DOCK } else { icons::FLOAT },
                    15.0,
                    Colors::glyph(),
                    if floating {
                        "Dock as a Column"
                    } else {
                        "Float over the Window"
                    },
                    column::toggle_floating,
                )
                .test_id("compose-float"),
            )
        })
        .child(
            icon_button(
                icons::ATTACH,
                15.0,
                Colors::glyph(),
                shortcuts::with_shortcut("Attach Files", "mod+shift+a"),
                column::pick_files_for_active,
            )
            .test_id("compose-attach"),
        );

    // Send accent button with platform-aware shortcut hint (`⌘↩` / `Ctrl+Enter`)
    let send_btn = view()
        .window_drag(false)
        .h(px(30.0))
        .px(px(11.0))
        .rounded(px(9.0))
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .bg(Colors::accent())
        .cursor(Cursor::Pointer)
        .role(AccessibilityRole::Button)
        .opacity(move || if sending_sig.get() { 0.65_f32 } else { 1.0_f32 })
        .hover(|s| s.opacity(0.92))
        .active(|s| s.opacity(0.84))
        .on_press(move || column::send_tab(tab_send.clone()))
        .test_id("compose-send")
        .child(icon(icons::SEND, 14.0, Colors::on_accent()))
        .child(
            text(move || {
                if sending_sig.get() {
                    "Sending…".to_owned()
                } else {
                    "Send".to_owned()
                }
            })
            .text_size(px(12.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(Colors::on_accent()),
        )
        .when(!compact, |v| {
            v.child(
                text(shortcuts::key_label("mod+enter"))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(Colors::on_accent())
                    .opacity(0.75),
            )
        });

    bar.child(left_capsule)
        .child(
            text(title)
                .flex_1()
                .min_w(px(0.0))
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(Colors::text())
                .number_of_lines(1),
        )
        .child(right_capsule)
        .child(send_btn)
}

fn render_draft_body(tab: DraftTab) -> View {
    let tab_from = tab.clone();
    let tab_to = tab.clone();
    let tab_cc = tab.clone();
    let tab_bcc = tab.clone();
    let tab_subj = tab.clone();
    let tab_att = tab.clone();
    let tab_body = tab.clone();
    let tab_err = tab.clone();
    let tab_confirm = tab.clone();

    let sending_sig = tab.sending;

    view()
        .flex_1()
        .min_h(px(0.0))
        .relative()
        // Header rows: From, To, Cc, (optional Bcc), Subject, Attachments.
        // Elevated z_index keeps From & contact suggestion popovers above toolbar and body.
        .child(
            view()
                .z_index(40)
                .opacity(move || if sending_sig.get() { 0.6_f32 } else { 1.0_f32 })
                .child(render_from_row(tab_from))
                .child(render_recipient_row(tab_to, RecipientField::To, false))
                .child(render_recipient_row(tab_cc, RecipientField::Cc, true))
                .child(dynamic(move || {
                    if tab_bcc.show_bcc.get() {
                        Some(render_recipient_row(tab_bcc.clone(), RecipientField::Bcc, false))
                    } else {
                        None
                    }
                }))
                .child(render_subject_row(tab_subj))
                .child(dynamic(move || {
                    let files = tab_att.attachments.with(|a| a.files().to_vec());
                    let removable = !tab_att.sending.get();
                    let tab_rem = tab_att.clone();
                    let pills = attachments::render_attachment_pills(&files, removable, move |idx| {
                        tab_rem.attachments.update(|a| a.remove(idx));
                    })?;
                    Some(
                        view()
                            .ml(px(16.0))
                            .pr(px(16.0))
                            .py(px(8.0))
                            .border_b_1()
                            .border_color(Colors::line())
                            .child(pills),
                    )
                })),
        )
        // Markdown formatting toolbar
        .child(render_format_toolbar().z_index(5))
        // Multiline Markdown body editor
        .child(render_body_editor(tab_body).z_index(1))
        // Status / Error line
        .child(dynamic(move || {
            let sending = tab_err.sending.get();
            let error = tab_err.error.get();
            let (msg, is_err) = if let Some(e) = error {
                (e, true)
            } else if sending {
                ("Sending…".to_owned(), false)
            } else {
                return None;
            };
            Some(
                view()
                    .px(px(16.0))
                    .py(px(8.0))
                    .border_t_1()
                    .border_color(Colors::line())
                    .bg(if is_err {
                        Colors::danger_fill()
                    } else {
                        Colors::fill()
                    })
                    .test_id("compose-error")
                    .child(
                        text(msg)
                            .text_size(px(12.5))
                            .text_color(if is_err {
                                Colors::danger()
                            } else {
                                Colors::muted()
                            }),
                    ),
            )
        }))
        // Discard confirmation bar
        .child(dynamic(move || {
            if !tab_confirm.confirming_discard.get() {
                return None;
            }
            let t_keep = tab_confirm.clone();
            let draft_id = tab_confirm.id;
            Some(
                view()
                    .px(px(16.0))
                    .py(px(9.0))
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .border_t_1()
                    .border_color(Colors::line())
                    .bg(Colors::fill())
                    .test_id("compose-discard-confirm")
                    .child(
                        text("Discard this message?")
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(Colors::text()),
                    )
                    .child(
                        view()
                            .h(px(28.0))
                            .px(px(10.0))
                            .rounded(px(8.0))
                            .bg(Colors::capsule())
                            .border_1()
                            .border_color(Colors::border())
                            .items_center()
                            .justify_center()
                            .cursor(Cursor::Pointer)
                            .hover(|s| s.bg(Colors::hover()))
                            .on_press(move || {
                                t_keep.confirming_discard.set(false);
                                t_keep.body_ref.focus();
                            })
                            .test_id("compose-keep")
                            .child(
                                text("Keep Editing")
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(Colors::text()),
                            ),
                    )
                    .child(
                        view()
                            .h(px(28.0))
                            .px(px(10.0))
                            .rounded(px(8.0))
                            .bg(Colors::danger())
                            .items_center()
                            .justify_center()
                            .cursor(Cursor::Pointer)
                            .hover(|s| s.opacity(0.9))
                            .on_press(move || column::force_remove_tab(draft_id))
                            .test_id("compose-confirm-discard")
                            .child(
                                text("Discard")
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(Colors::on_accent()),
                            ),
                    ),
            )
        }))
}

fn render_from_row(tab: DraftTab) -> View {
    let cs = compose_store();
    let from_locked = tab.from_locked;
    let tab_trigger = tab.clone();
    let tab_menu = tab.clone();

    view()
        .relative()
        .z_index(30)
        .child(
            view()
                .min_h(px(36.0))
                .ml(px(16.0))
                .pr(px(16.0))
                .py(px(4.0))
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .border_b_1()
                .border_color(Colors::line())
                .child(
                    text("From:")
                        .w(px(48.0))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(Colors::muted()),
                )
                .child(dynamic(move || {
                    let accounts = store::store().accounts.get();
                    let options = column::from_options(&accounts);
                    let current = tab_trigger.from.get();
                    let selected = column::selected_from_option(&options, current.as_deref());
                    let (title, subtitle) = match (selected, current.as_deref()) {
                        (Some(opt), _) => {
                            let label = opt.name.as_deref().unwrap_or(&opt.account_title);
                            if !label.is_empty() && !label.eq_ignore_ascii_case(&opt.email) {
                                (label.to_owned(), Some(opt.email.clone()))
                            } else {
                                (opt.email.clone(), None)
                            }
                        }
                        (None, Some(addr)) if !addr.is_empty() => (addr.to_owned(), None),
                        _ => ("No account".to_owned(), None),
                    };
                    let pickable = !from_locked && options.len() > 1;
                    let dot_idx = selected.map(|o| o.account_index);

                    let mut trigger = view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .py(px(3.0))
                        .pr(px(6.0))
                        .rounded(px(6.0))
                        .test_id("compose-from")
                        .when_some(dot_idx, |v, idx| {
                            v.child(
                                view()
                                    .w(px(7.0))
                                    .h(px(7.0))
                                    .rounded_full()
                                    .bg(account_color(idx))
                                    .flex_shrink_0(),
                            )
                        })
                        .child(
                            text(title)
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(Colors::text())
                                .number_of_lines(1),
                        )
                        .when_some(subtitle, |v, addr| {
                            v.child(
                                text(addr)
                                    .text_size(px(12.5))
                                    .text_color(Colors::muted())
                                    .number_of_lines(1),
                            )
                        });

                    if pickable {
                        trigger = trigger
                            .cursor(Cursor::Pointer)
                            .hover(|s| s.bg(Colors::hover()))
                            .on_press(move || {
                                cs.suggestions.set(None);
                                cs.picking_from.update(|v| *v = !*v);
                            })
                            .child(
                                text("▾")
                                    .text_size(px(12.0))
                                    .text_color(Colors::muted()),
                            );
                    }
                    trigger
                })),
        )
        // Floating From dropdown menu
        .child(dynamic(move || {
            if !cs.picking_from.get() {
                return None;
            }
            let accounts = store::store().accounts.get();
            let options = column::from_options(&accounts);
            let current = tab_menu.from.get();
            let rows = options.into_iter().enumerate().map(|(idx, opt)| {
                let is_sel = current
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case(&opt.email));
                let email = opt.email.clone();
                let title = match opt.name.as_deref() {
                    Some(n) if !n.eq_ignore_ascii_case(&email) => n.to_owned(),
                    _ if !opt.account_title.eq_ignore_ascii_case(&email) => opt.account_title.clone(),
                    _ => email.clone(),
                };
                let show_sub = !title.eq_ignore_ascii_case(&email);
                let tab_pick = tab_menu.clone();

                view()
                    .h(px(34.0))
                    .px(px(10.0))
                    .rounded(px(7.0))
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .cursor(Cursor::Pointer)
                    .when(is_sel, |v| v.bg(Colors::selection()))
                    .hover(|s| s.bg(Colors::hover()))
                    .test_id(&format!("compose-from-option-{idx}"))
                    .on_press(move || {
                        tab_pick.from.set(Some(email.clone()));
                        tab_pick.from_chosen.set(true);
                        cs.picking_from.set(false);
                        tab_pick.focus_first();
                    })
                    .child(
                        view()
                            .w(px(7.0))
                            .h(px(7.0))
                            .rounded_full()
                            .bg(account_color(opt.account_index))
                            .flex_shrink_0(),
                    )
                    .child(
                        text(title)
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(Colors::text())
                            .number_of_lines(1),
                    )
                    .when(show_sub, |v| {
                        v.child(
                            text(opt.email)
                                .text_size(px(11.5))
                                .text_color(Colors::muted())
                                .number_of_lines(1),
                        )
                    })
            });

            Some(
                view()
                    .absolute()
                    .top(px(38.0))
                    .left(px(64.0))
                    .w(px(300.0))
                    .p(px(4.0))
                    .rounded(px(10.0))
                    .bg(Colors::background())
                    .border_1()
                    .border_color(Colors::border())
                    .shadow(popover_shadow())
                    .z_index(50)
                    .test_id("compose-from-menu")
                    .child(rows),
            )
        }))
}

fn render_recipient_row(tab: DraftTab, field: RecipientField, offer_bcc_toggle: bool) -> View {
    let cs = compose_store();
    let chips_sig = tab.chips_signal(field);
    let input_sig = tab.input_signal(field);
    let invalid_sig = tab.invalid_fields;
    let field_ref = tab.field_ref(field);
    let show_bcc_sig = tab.show_bcc;

    let tab_chips = tab.clone();
    let tab_change = tab.clone();
    let tab_submit = tab.clone();
    let tab_key = tab.clone();
    let tab_sugg = tab.clone();
    let tab_bcc_btn = tab.clone();

    let focus_field = match field {
        RecipientField::To => FocusField::To,
        RecipientField::Cc => FocusField::Cc,
        RecipientField::Bcc => FocusField::Bcc,
    };

    let z = match field {
        RecipientField::To => 25,
        RecipientField::Cc => 20,
        RecipientField::Bcc => 15,
    };

    view()
        .relative()
        .z_index(z)
        .child(
            view()
                .min_h(px(36.0))
                .ml(px(16.0))
                .pr(px(16.0))
                .py(px(4.0))
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .border_b_1()
                .border_color(Colors::line())
                .on_press(move || {
                    cs.picking_from.set(false);
                    field_ref.focus();
                })
                .child(
                    text(format!("{}:", field.label()))
                        .w(px(48.0))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || {
                            if invalid_sig.with(|v| v.contains(&field)) {
                                Colors::danger()
                            } else {
                                Colors::muted()
                            }
                        }),
                )
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(5.0))
                        // Recipient chips
                        .child(dynamic(move || {
                            let chips = chips_sig.get();
                            if chips.is_empty() {
                                return None;
                            }
                            let key = field.key();
                            let pills = chips.into_iter().enumerate().map(|(idx, chip)| {
                                let t_rem = tab_chips.clone();
                                let label = chip.display().to_owned();
                                view()
                                    .h(px(24.0))
                                    .pl(px(8.0))
                                    .pr(px(4.0))
                                    .rounded_full()
                                    .bg(Colors::chip())
                                    .border_1()
                                    .border_color(Colors::line())
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .test_id(&format!("recipient-chip-{key}-{idx}"))
                                    .child(
                                        text(label)
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(Colors::text())
                                            .number_of_lines(1),
                                    )
                                    .child(
                                        view()
                                            .w(px(16.0))
                                            .h(px(16.0))
                                            .rounded_full()
                                            .items_center()
                                            .justify_center()
                                            .cursor(Cursor::Pointer)
                                            .hover(|s| s.bg(Colors::hover()))
                                            .on_press(move || {
                                                column::remove_recipient_chip(&t_rem, field, idx);
                                            })
                                            .test_id(&format!("recipient-chip-remove-{key}-{idx}"))
                                            .child(icon(icons::CLOSE, 10.0, Colors::muted())),
                                    )
                            });
                            Some(view().flex_row().flex_wrap().items_center().gap(px(5.0)).child(pills))
                        }))
                        // Inline recipient text input (never unmounted while typing!)
                        .child(
                            input()
                                .element_ref(&field_ref)
                                .flex_1()
                                .min_w(px(120.0))
                                .h(px(28.0))
                                .text_size(px(13.0))
                                .text_color(Colors::text())
                                .placeholder_color(Colors::placeholder_hsla)
                                .placeholder(match field {
                                    RecipientField::To => "recipient@example.com",
                                    RecipientField::Cc | RecipientField::Bcc => "",
                                })
                                .value(move || input_sig.get())
                                .on_focus(move || cs.focused_field.set(focus_field))
                                .on_change(move |v: &str| {
                                    cs.focused_field.set(focus_field);
                                    column::on_recipient_text_change(&tab_change, field, v);
                                })
                                .on_submit(move |_: &str| {
                                    if column::accept_highlighted_suggestion() {
                                        return;
                                    }
                                    if !column::commit_recipient_input(&tab_submit, field) {
                                        tab_submit.focus_next_after(focus_field);
                                    }
                                })
                                .on_key_press(move |key: &str| match key {
                                    "Backspace" => column::pop_last_recipient_chip(&tab_key, field),
                                    "ArrowDown" => {
                                        let _ = column::move_suggestion_highlight(1);
                                    }
                                    "ArrowUp" => {
                                        let _ = column::move_suggestion_highlight(-1);
                                    }
                                    "Escape" => {
                                        let _ = column::handle_escape();
                                    }
                                    _ => {}
                                })
                                .test_id(&format!("compose-{}", field.key())),
                        ),
                )
                .when(offer_bcc_toggle, |row| {
                    row.child(dynamic(move || {
                        if show_bcc_sig.get() {
                            return None;
                        }
                        let t_bcc = tab_bcc_btn.clone();
                        Some(
                            view()
                                .px(px(6.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .cursor(Cursor::Pointer)
                                .hover(|s| s.bg(Colors::hover()))
                                .on_press(move || {
                                    t_bcc.show_bcc.set(true);
                                    t_bcc.bcc_ref.focus();
                                })
                                .test_id("compose-show-bcc")
                                .child(
                                    text("Bcc")
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(Colors::accent()),
                                ),
                        )
                    }))
                }),
        )
        // Floating contact autocomplete dropdown
        .child(dynamic(move || {
            let sugg = cs.suggestions.get()?;
            if sugg.draft_id != tab_sugg.id || sugg.field != field {
                return None;
            }
            Some(render_suggestions_popover(tab_sugg.clone(), field, sugg))
        }))
}

fn render_suggestions_popover(
    tab: DraftTab,
    field: RecipientField,
    sugg: column::ContactSuggestions,
) -> View {
    // Active only while suggestions popover is mounted: Up/Down/Tab/Enter select a contact cleanly.
    on_key_with("down", always_key(), |_| {
        let _ = column::move_suggestion_highlight(1);
    });
    on_key_with("up", always_key(), |_| {
        let _ = column::move_suggestion_highlight(-1);
    });
    on_key_with("tab", always_key(), |_| {
        let _ = column::accept_highlighted_suggestion();
    });
    on_key_with("enter", always_key(), |_| {
        let _ = column::accept_highlighted_suggestion();
    });

    let rows = sugg.people.into_iter().enumerate().map(|(idx, person)| {
        let highlighted = idx == sugg.highlighted;
        let t_pick = tab.clone();
        let picked = person.clone();
        let display = person
            .name
            .clone()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| person.email.clone());
        let show_email = person
            .name
            .as_deref()
            .is_some_and(|n| !n.is_empty() && !n.eq_ignore_ascii_case(&person.email));
        let initial = if person.avatar.initial.is_empty() {
            display
                .chars()
                .next()
                .unwrap_or('?')
                .to_uppercase()
                .to_string()
        } else {
            person.avatar.initial.clone()
        };

        view()
            .h(px(40.0))
            .px(px(10.0))
            .rounded(px(7.0))
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .cursor(Cursor::Pointer)
            .when(highlighted, |v| v.bg(Colors::selection()))
            .hover(|s| s.bg(Colors::hover()))
            .on_press(move || column::pick_suggestion(&t_pick, field, &picked))
            .test_id(&format!("compose-suggestion-{idx}"))
            .child(avatar_circle(initial, person.avatar.slot, 26.0))
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(
                        text(display)
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(Colors::text())
                            .number_of_lines(1),
                    )
                    .when(show_email, |v| {
                        v.child(
                            text(person.email)
                                .text_size(px(11.5))
                                .text_color(Colors::muted())
                                .number_of_lines(1),
                        )
                    }),
            )
    });

    view()
        .absolute()
        .top(px(38.0))
        .left(px(64.0))
        .w(px(310.0))
        .p(px(4.0))
        .rounded(px(10.0))
        .bg(Colors::background())
        .border_1()
        .border_color(Colors::border())
        .shadow(popover_shadow())
        .z_index(60)
        .test_id("compose-suggestions")
        .child(rows)
}

fn render_subject_row(tab: DraftTab) -> View {
    let cs = compose_store();
    let subj_sig = tab.subject;
    let err_sig = tab.error;
    let subj_ref = tab.subject_ref;
    let tab_enter = tab.clone();

    view()
        .h(px(42.0))
        .ml(px(16.0))
        .pr(px(16.0))
        .flex_row()
        .items_center()
        .border_b_1()
        .border_color(Colors::line())
        .on_press(move || {
            cs.picking_from.set(false);
            cs.suggestions.set(None);
            subj_ref.focus();
        })
        .child(
            input()
                .element_ref(&subj_ref)
                .flex_1()
                .h(px(32.0))
                .text_size(px(14.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(Colors::text())
                .placeholder_color(Colors::placeholder_hsla)
                .placeholder("Subject")
                .value(move || subj_sig.get())
                .on_focus(move || cs.focused_field.set(FocusField::Subject))
                .on_change(move |v: &str| {
                    cs.focused_field.set(FocusField::Subject);
                    subj_sig.set(v.to_owned());
                    err_sig.set(None);
                })
                .on_submit(move |_: &str| {
                    tab_enter.focus_next_after(FocusField::Subject);
                })
                .test_id("compose-subject"),
        )
}

fn render_format_toolbar() -> View {
    let fmt_btn = |label: &'static str,
                   tip: String,
                   id: &'static str,
                   bold: bool,
                   italic: bool,
                   action: fn()| {
        view()
            .h(px(24.0))
            .min_w(px(26.0))
            .px(px(6.0))
            .rounded(px(6.0))
            .items_center()
            .justify_center()
            .cursor(Cursor::Pointer)
            .role(AccessibilityRole::Button)
            .label(tip)
            .hover(|s| s.bg(Colors::hover()))
            .active(|s| s.bg(Colors::pressed()))
            .on_press(action)
            .test_id(id)
            .child(
                text(label)
                    .text_size(px(12.0))
                    .font_weight(if bold {
                        FontWeight::BOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .when(italic, |t| t.italic())
                    .text_color(Colors::glyph()),
            )
    };

    view()
        .h(px(34.0))
        .px(px(12.0))
        .flex_row()
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(Colors::line())
        .bg(Colors::tray())
        .test_id("compose-format-bar")
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(3.0))
                .child(fmt_btn(
                    "B",
                    shortcuts::with_shortcut("Bold", "mod+b"),
                    "fmt-bold",
                    true,
                    false,
                    || column::apply_format_wrap("**"),
                ))
                .child(fmt_btn(
                    "I",
                    shortcuts::with_shortcut("Italic", "mod+i"),
                    "fmt-italic",
                    false,
                    true,
                    || column::apply_format_wrap("*"),
                ))
                .child(fmt_btn(
                    "S",
                    shortcuts::with_shortcut("Strikethrough", "mod+shift+x"),
                    "fmt-strike",
                    false,
                    false,
                    || column::apply_format_wrap("~~"),
                ))
                .child(fmt_btn(
                    "</>",
                    shortcuts::with_shortcut("Inline Code", "mod+e"),
                    "fmt-code",
                    false,
                    false,
                    || column::apply_format_wrap("`"),
                ))
                .child(fmt_btn(
                    "Link",
                    shortcuts::with_shortcut("Insert Link", "mod+k"),
                    "fmt-link",
                    false,
                    false,
                    || column::apply_format_link(),
                )),
        )
        .child(
            text("Markdown")
                .text_size(px(11.0))
                .text_color(Colors::faint()),
        )
}

fn render_body_editor(tab: DraftTab) -> View {
    let cs = compose_store();
    let body_sig = tab.body;
    let sel_sig = tab.body_selection;
    let err_sig = tab.error;
    let body_ref = tab.body_ref;
    let tab_paste = tab.clone();

    view()
        .flex_1()
        .min_h(px(140.0))
        .px(px(14.0))
        .py(px(10.0))
        .child(
            input()
                .element_ref(&body_ref)
                .multiline(true)
                .flex_1()
                .h(relative(1.0))
                .text_size(px(14.0))
                .text_color(Colors::text())
                .placeholder_color(Colors::placeholder_hsla)
                .placeholder("Write in Markdown…")
                .value(move || body_sig.get())
                .on_focus(move || cs.focused_field.set(FocusField::Body))
                .on_change(move |v: &str| {
                    cs.focused_field.set(FocusField::Body);
                    body_sig.set(v.to_owned());
                    err_sig.set(None);
                })
                .on_selection_change(move |sel: &Selection| {
                    sel_sig.set((sel.start, sel.end));
                })
                .on_paste(move |ev: &PasteEvent| {
                    column::handle_paste(&tab_paste, ev);
                })
                .test_id("compose-body"),
        )
}
