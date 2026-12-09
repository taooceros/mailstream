//! Root island shell modeled 1:1 on `GPUI/src/ui/mod.rs`:
//! - Sidebar (or collapsed icon rail) sits directly on the warm window backdrop under macOS
//!   traffic lights — no redundant top mode bar.
//! - Content areas (Mail list, right-side Reader, Chat, Calendar, Settings) float as full-height
//!   rounded islands with 10pt window padding and 10pt gaps.
//! - Responsive compact mode (`window().width < 680pt`) hides the desktop sidebar and overlays
//!   the reader over the list for mobile/narrow windows.

pub mod calendar;
pub mod chat;
pub mod compose;
pub mod invitation;
pub mod list;
pub mod reader;
pub mod settings;
pub mod sidebar;

use nsh_core::{
    desktop::{TitleBarOptions, TitleBarStyle, WindowAttributes},
    element::desktop::current_window,
    prelude::*,
};

use crate::design::{Colors, popover_shadow};
use crate::store::{self, Section};
use crate::swipe::{self, COMPACT_WIDTH};


pub fn shell() -> impl IntoElement {
    let s = store::store();

    // Native hidden title bar with macOS traffic lights integrated into the sidebar band.
    let mut bar = TitleBarOptions::default();
    bar.style = TitleBarStyle::Hidden;
    bar.height = Some(px(46.0));
    let mut attrs = WindowAttributes::default();
    attrs.title_bar = Some(bar);
    current_window().set(attrs);

    // Keyboard shortcuts matching GPUI/macOS mail conventions.
    on_key("cmd+n", |_| store::open_compose_new());
    on_key("cmd+r", |_| store::refresh_all());
    on_key("cmd+\\", |_| {
        let compact = window().width.0 > 0.0 && window().width.0 < COMPACT_WIDTH;
        if compact {
            swipe::toggle_compact_drawer();
        } else {
            store::store().sidebar_open.update(|v| *v = !*v);
        }
    });
    on_key("cmd+,", |_| store::select_section(Section::Settings));
    on_key("escape", |_| {
        let st = store::store();
        if swipe::is_compact_drawer_open() {
            swipe::close_compact_drawer();
        } else if st.compose.get_untracked().is_some() {
            st.compose.set(None);
        } else if st.open_bundle.get_untracked().is_some() {
            store::close_bundle();
        } else if st.selected_id.get_untracked().is_some() {
            store::close_reader();
        } else if st.search_active.get_untracked() {
            store::clear_search();
        }
    });

    view()
        .flex_1()
        .flex_row()
        .bg(Colors::window())
        .relative()
        // Left navigation: full sidebar or collapsed rail (hidden on compact mobile viewports)
        .child(dynamic(move || {
            let compact = window().width.0 > 0.0 && window().width.0 < COMPACT_WIDTH;
            if compact {
                return None;
            }
            if s.sidebar_open.get() {
                Some(sidebar::sidebar().into_element())
            } else {
                Some(sidebar::rail().into_element())
            }
        }))
        // Full-height rounded island area (`GPUI`: 10pt top/right/bottom margins, 10pt gap)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .py(px(10.0))
                .pr(px(10.0))
                .pl(move || {
                    let compact = window().width.0 > 0.0 && window().width.0 < COMPACT_WIDTH;
                    if compact { px(10.0) } else { px(0.0) }
                })
                .flex_row()
                .gap(px(10.0))
                .child(dynamic(move || match s.section.get() {
                    Section::Mail => mail_workspace().into_element(),
                    Section::Chat => chat::chat_view().into_element(),
                    Section::Calendar => calendar::calendar_view().into_element(),
                    Section::Settings => settings::settings_view().into_element(),
                })),
        )
        // Compact left-edge gesture strip & slide-over navigation drawer
        .child(swipe::compact_drawer_edge())
        .child(swipe::compact_drawer_overlay(sidebar::sidebar))
        // Floating Compose modal overlay
        .child(compose::compose_modal())
        // Floating Toast banner with Undo
        .child(toast_banner())
}

fn mail_workspace() -> View {
    let s = store::store();

    view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .gap(px(10.0))
        .relative()
        .child(list::mail_list_island())
        // Single-column default; opening a conversation shows the right-side reading island on wide
        // viewports, or slides over the list on compact viewports (`GPUI/src/ui/mod.rs`).
        .child(dynamic(move || {
            if s.selected_id.get().is_none() {
                return None;
            }
            let compact = window().width.0 > 0.0 && window().width.0 < COMPACT_WIDTH;
            if compact {
                Some(
                    swipe::swipe_back_page(
                        "reader-swipe",
                        || true,
                        || window().width.0.max(360.0),
                        true,
                        store::close_reader,
                        reader::reader_island(),
                    )
                    .absolute()
                    .inset_0()
                    .into_element(),
                )
            } else {
                Some(
                    swipe::swipe_back_page(
                        "reader-swipe",
                        || true,
                        || (window().width.0 * 0.52).max(420.0),
                        false,
                        store::close_reader,
                        reader::reader_island(),
                    )
                    .into_element(),
                )
            }
        }))
}

fn toast_banner() -> impl IntoElement {
    let s = store::store();

    dynamic(move || {
        let notice = s.toast.get()?;
        let undo_step = notice.undo;
        Some(
            view()
                .absolute()
                .bottom(px(20.0))
                .left(px(0.0))
                .right(px(0.0))
                .items_center()
                .pointer_events(PointerEvents::BoxNone)
                .child(
                    view()
                        .px(px(16.0))
                        .py(px(10.0))
                        .rounded(px(12.0))
                        .bg(if notice.is_error {
                            Colors::danger()
                        } else {
                            Colors::toast()
                        })
                        .shadow(popover_shadow())
                        .flex_row()
                        .items_center()
                        .gap(px(12.0))
                        .test_id("toast-banner")
                        .child(
                            text(notice.message)
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if notice.is_error {
                                    Colors::on_accent()
                                } else {
                                    Colors::on_toast()
                                }),
                        )
                        .when_some(undo_step, |v, step| {
                            v.child(
                                view()
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
                                    .cursor(Cursor::Pointer)
                                    .hover(|st| st.opacity(0.8))
                                    .on_press(move || store::undo_action(Some(step)))
                                    .child(
                                        text("Undo")
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(Colors::toast_action()),
                                    ),
                            )
                        }),
                ),
        )
    })
}
