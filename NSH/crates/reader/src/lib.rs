//! Right-side Thread Reading Pane aligned with `GPUI/src/ui/reader.rs` and `GPUI/src/webview.rs`:
//! - Uncapped native `WKWebView` height measured via `getBoundingClientRect().height` with
//!   re-measurement on image loads, font readiness, resize, quote toggle, and dark recolouring.
//! - `InlineParts::Served` (`mscid://`) via NSH's `WebView::url_scheme`, `incognito(true)`,
//!   navigation lock, and link interception via `mailstream::is_mail_link`.
//! - Quoted history folding & `•••` toggle for both HTML (`window.mailstreamFold`) and plain text.
//! - Engine-backed remote content policy (`mail.remote`) with `Load Images` / `Trust Sender(s)`.
//! - Dark-mode `mail_web_recolour` with white paper-sheet fallback when an email cannot move.
//! - Multi-message folding (latest + unread expanded), auto-scroll to first unread/last message,
//!   and expandable full headers (`From` / `To` / `Cc` / `Date`).
//! - People conversation chat-log layout (`conversation.chat_log()`), meeting invitation cards,
//!   and interactive attachment tiles (image thumbnails, system open, native Save dialog).

use std::collections::HashSet;
use std::path::Path;
mod blitz;

pub use blitz::{copy_active_selection, select_all_active_blitz};

use nsh_base::input;
use nsh_core::keymap::When;
use nsh_core::platform::Os;
use nsh_core::prelude::*;
use nsh_core::web_resource::WebResource;
use mailstream_nsh_core::design::{
    Colors, adaptive, format_bytes, icon, icon_button, icons, island_shadow, pill_button, tag_chip,
};
use mailstream_nsh_core::engine::{self, Address, Attachment, InlineParts, MailWebView, Message, Thread};
use mailstream_nsh_core::shortcuts;
use mailstream_nsh_core::store::{self, ReaderRenderer};
use mailstream_nsh_core::{avatars, invitation, tags};

#[derive(Clone)]
struct QuickReplyUi {
    input_ref: Signal<Option<ElementRef>>,
    selection: Signal<(u32, u32)>,
}

impl Default for QuickReplyUi {
    fn default() -> Self {
        Self {
            input_ref: signal(None),
            selection: signal((0, 0)),
        }
    }
}

fn quick_reply_ui() -> QuickReplyUi {
    global::<QuickReplyUi>().get_untracked()
}

/// Removes keyboard focus from the inline Quick Reply field if focused.
/// Returns `true` when Quick Reply was focused so Escape can unfocus it before closing the reader.
pub fn blur_quick_reply() -> bool {
    let s = store::store();
    let was_focused = s.quick_reply_focused.get_untracked();
    if let Some(r) = quick_reply_ui().input_ref.get_untracked() {
        r.blur();
    }
    s.quick_reply_focused.set(false);
    was_focused
}

fn apply_quick_reply_wrap(marker: &str) {
    let s = store::store();
    let qr = quick_reply_ui();
    let current = s.quick_reply.get_untracked();
    let sel = qr.selection.get_untracked();
    let (updated, new_sel) = shortcuts::wrap_selection(&current, sel, marker);
    s.quick_reply.set(updated);
    qr.selection.set(new_sel);
    if let Some(r) = qr.input_ref.get_untracked() {
        r.focus();
        r.set_selection(new_sel.0, new_sel.1);
    }
}

fn apply_quick_reply_link() {
    let s = store::store();
    let qr = quick_reply_ui();
    let current = s.quick_reply.get_untracked();
    let sel = qr.selection.get_untracked();
    let (updated, new_sel) = shortcuts::insert_link(&current, sel);
    s.quick_reply.set(updated);
    qr.selection.set(new_sel);
    if let Some(r) = qr.input_ref.get_untracked() {
        r.focus();
        r.set_selection(new_sel.0, new_sel.1);
    }
}

const ICON_DOWNLOAD: &str = include_str!("../../../../GPUI/assets/icons/download.svg");
const ICON_HIDE_IMAGE: &str = include_str!("../../../../GPUI/assets/icons/hide_image.svg");

/// Whether the page names something on the web (`https:` images, stylesheets, backgrounds, `url()`).
/// Mirrors `GPUI/src/webview.rs::NAMES_REMOTE`.
const NAMES_REMOTE_JS: &str = r#"(() => {
  const named = (value) => /^\s*https:/i.test(value || "") || /url\(\s*['"]?https:/i.test(value || "");
  const attributes = ["src", "srcset", "href", "background", "style"];
  const elements = document.querySelectorAll("img, link, [background], [style]");
  return [...elements].some((e) => attributes.some((a) => named(e.getAttribute(a))))
    || [...document.querySelectorAll("style")].some((s) => named(s.textContent));
})()"#;

fn hidden_inline_style() -> nsh_core::element::Style {
    thread_local! {
        static HIDDEN: nsh_core::element::Style =
            nsh_core::element::Style::from(nsh_core::element::StyleRefinement::default().hidden());
    }
    HIDDEN.with(Clone::clone)
}

#[derive(Clone, PartialEq, Eq)]
struct ToolbarState {
    starred: bool,
    is_waiting: bool,
    can_mark_waiting: bool,
    can_restore: bool,
}

/// Reading pane island shown beside the conversation list when a thread is selected.
///
/// Keeps the action toolbar, scroll container, and Quick Reply input mounted across thread
/// switches so clicking another conversation only swaps the thread body inside the scroller
/// (zero native `NSTextField` teardown/rebuild and zero redundant rebuilds while `loading_thread`
/// flips).
pub fn reader_island() -> View {
    let s = store::store();
    let pinned_thread_id: Signal<Option<String>> = signal(None);
    let scroll_ref = element_ref();
    let has_thread = computed(move || s.active_thread.with(Option::is_some));
    let toolbar_state = computed(move || {
        s.active_thread.with(|slot| {
            let thread = slot.as_ref()?;
            let id = &thread.conversation.id;
            let starred = thread.messages.iter().any(|m| m.starred);
            let live = s
                .conversations
                .with(|list| {
                    list.iter()
                        .find(|c| &c.id == id)
                        .map(|c| (c.waiting, c.can_mark_waiting(), c.can_restore()))
                })
                .or_else(|| {
                    s.search_results.with(|list| {
                        list.iter()
                            .find(|c| &c.id == id)
                            .map(|c| (c.waiting, c.can_mark_waiting(), c.can_restore()))
                    })
                });
            let (is_waiting, can_mark_waiting, can_restore) = live.unwrap_or((
                thread.conversation.waiting,
                thread.conversation.can_mark_waiting(),
                thread.conversation.can_restore(),
            ));
            Some(ToolbarState {
                starred,
                is_waiting,
                can_mark_waiting,
                can_restore,
            })
        })
    });
    let starred = computed(move || toolbar_state.with(|st| st.as_ref().is_some_and(|t| t.starred)));
    let is_waiting =
        computed(move || toolbar_state.with(|st| st.as_ref().is_some_and(|t| t.is_waiting)));
    let can_mark_waiting =
        computed(move || toolbar_state.with(|st| st.as_ref().is_some_and(|t| t.can_mark_waiting)));
    let can_restore =
        computed(move || toolbar_state.with(|st| st.as_ref().is_some_and(|t| t.can_restore)));
    // Defer mounting the native `NSTextField` inside `quick_reply_bar()` by one frame on the
    // initial reader open so its AppKit setup does not share the same 8.3ms frame budget as the
    // split-pane resize and thread mount; keep it mounted across all subsequent thread switches.
    let reply_mounted = signal(false);
    effect(move || {
        if has_thread.get() && !reply_mounted.get_untracked() {
            spawn(async move {
                timer(std::time::Duration::from_millis(48)).await;
                if !reply_mounted.get_untracked() {
                    reply_mounted.set(true);
                }
            });
        }
    });

    let with_active_id = |f: fn(String)| {
        move || {
            if let Some(id) = store::store()
                .active_thread
                .with_untracked(|t| t.as_ref().map(|th| th.conversation.id.clone()))
            {
                f(id);
            }
        }
    };
    let scroll_ref_body = scroll_ref.clone();

    view()
        .flex_1()
        .min_w(move || {
            if mailstream_nsh_core::layout::is_compact() {
                px(0.0)
            } else {
                px(380.0)
            }
        })
        .rounded(mailstream_nsh_core::layout::island_radius)
        .bg(Colors::background())
        .border(mailstream_nsh_core::layout::island_border)
        .border_color(Colors::card_border())
        .when(!mailstream_nsh_core::layout::is_mobile(), |v| v.shadow(island_shadow()))
        .overflow_hidden()
        .test_id("reader-pane")
        // Persistent action toolbar (hidden via Display::None while no thread is loaded)
        .child(
            view()
                .h(px(46.0))
                .px(move || if mailstream_nsh_core::layout::is_compact() { px(8.0) } else { px(12.0) })
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(4.0))
                .border_b_1()
                .border_color(Colors::line())
                .state_inline_style(move || {
                    if has_thread.get() {
                        nsh_core::element::Style::default()
                    } else {
                        hidden_inline_style()
                    }
                })
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(2.0))
                        .child(dynamic(move || {
                            icon_button(
                                if mailstream_nsh_core::layout::is_compact() {
                                    icons::CHEVRON_LEFT
                                } else {
                                    icons::CLOSE
                                },
                                if mailstream_nsh_core::layout::is_compact() { 18.0 } else { 16.0 },
                                Colors::glyph(),
                                shortcuts::with_shortcut("Close reader", "mod+w"),
                                store::close_reader,
                            )
                            .test_id("reader-close")
                            .into_element()
                        }))
                        .child(dynamic(move || {
                            let is_starred = starred.get();
                            icon_button(
                                if is_starred { icons::STAR_FILL } else { icons::STAR },
                                16.0,
                                if is_starred { Colors::star() } else { Colors::glyph() },
                                shortcuts::with_shortcut(
                                    if is_starred { "Unstar" } else { "Star" },
                                    "s",
                                ),
                                with_active_id(store::toggle_star),
                            )
                            .into_element()
                        }))
                        .child(icon_button(
                            icons::MARK_UNREAD,
                            16.0,
                            Colors::glyph(),
                            shortcuts::with_shortcut("Mark unread", "u"),
                            move || {
                                if let Some(id) = store::store()
                                    .active_thread
                                    .with_untracked(|t| t.as_ref().map(|th| th.conversation.id.clone()))
                                {
                                    store::set_read(id, false);
                                }
                            },
                        ))
                        .child(dynamic(move || {
                            let waiting = is_waiting.get();
                            let can_wait = can_mark_waiting.get();
                            if !waiting && !can_wait {
                                return None;
                            }
                            if waiting {
                                let compact = mailstream_nsh_core::layout::is_compact();
                                let btn = if compact {
                                    view()
                                        .w(px(30.0))
                                        .h(px(30.0))
                                        .rounded(px(8.0))
                                        .bg(Colors::waiting_fill())
                                        .items_center()
                                        .justify_center()
                                        .cursor(Cursor::Pointer)
                                        .test_id("reader-resolve-button")
                                        .label("Resolve Waiting on you")
                                        .role(AccessibilityRole::Button)
                                        .hover(|st| st.bg(Colors::hover()))
                                        .active(|st| st.bg(Colors::pressed()))
                                        .on_press(with_active_id(store::resolve_waiting))
                                        .child(icon(
                                            icons::CHECK_CIRCLE,
                                            16.5,
                                            Colors::on_waiting_fill(),
                                        ))
                                } else {
                                    view()
                                        .h(px(28.0))
                                        .px(px(9.0))
                                        .rounded(px(8.0))
                                        .bg(Colors::waiting_fill())
                                        .flex_row()
                                        .items_center()
                                        .gap(px(5.0))
                                        .cursor(Cursor::Pointer)
                                        .test_id("reader-resolve-button")
                                        .label("Resolve Waiting on you")
                                        .role(AccessibilityRole::Button)
                                        .hover(|st| st.bg(Colors::hover()))
                                        .active(|st| st.bg(Colors::pressed()))
                                        .on_press(with_active_id(store::resolve_waiting))
                                        .child(icon(
                                            icons::CHECK_CIRCLE,
                                            15.0,
                                            Colors::on_waiting_fill(),
                                        ))
                                        .child(
                                            text("Resolve")
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(Colors::on_waiting_fill()),
                                        )
                                };
                                Some(btn.into_element())
                            } else {
                                Some(
                                    icon_button(
                                        icons::SCHEDULE,
                                        16.0,
                                        Colors::glyph(),
                                        "Mark as Waiting on you",
                                        move || {
                                            if let Some(id) = store::store()
                                                .active_thread
                                                .with_untracked(|t| {
                                                    t.as_ref().map(|th| th.conversation.id.clone())
                                                })
                                            {
                                                store::set_waiting_many(vec![id], true);
                                            }
                                        },
                                    )
                                    .test_id("reader-waiting-button")
                                    .into_element(),
                                )
                            }
                        }))
                        .child(dynamic(move || {
                            if can_restore.get() {
                                icon_button(
                                    icons::MOVE_INBOX,
                                    16.0,
                                    Colors::glyph(),
                                    shortcuts::with_shortcut("Move to Inbox", "mod+shift+i"),
                                    with_active_id(store::restore),
                                )
                                .into_element()
                            } else {
                                icon_button(
                                    icons::ARCHIVE,
                                    16.0,
                                    Colors::glyph(),
                                    shortcuts::with_shortcut("Archive", "e"),
                                    with_active_id(store::archive),
                                )
                                .into_element()
                            }
                        }))
                        .child(icon_button(
                            icons::DELETE,
                            16.0,
                            Colors::glyph(),
                            shortcuts::with_shortcut("Move to Trash", "mod+backspace"),
                            with_active_id(store::trash),
                        )),
                )
                .child(dynamic(move || {
                    let open_reply = |all: bool| {
                        move || {
                            store::store().active_thread.with_untracked(|t| {
                                if let Some(th) = t.as_ref() {
                                    store::open_compose_reply(th, all);
                                }
                            });
                        }
                    };
                    let open_fwd = || {
                        store::store().active_thread.with_untracked(|t| {
                            if let Some(th) = t.as_ref() {
                                store::open_compose_forward(th);
                            }
                        });
                    };
                    if mailstream_nsh_core::layout::is_compact() {
                        view()
                            .flex_row()
                            .items_center()
                            .gap(px(2.0))
                            .child(icon_button(
                                icons::REPLY,
                                16.0,
                                Colors::glyph(),
                                "Reply",
                                open_reply(false),
                            ))
                            .child(icon_button(
                                icons::REPLY_ALL,
                                16.0,
                                Colors::glyph(),
                                "Reply All",
                                open_reply(true),
                            ))
                            .child(icon_button(
                                icons::FORWARD,
                                16.0,
                                Colors::glyph(),
                                "Forward",
                                open_fwd,
                            ))
                            .into_element()
                    } else {
                        view()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(pill_button(
                                Some(icons::REPLY),
                                "Reply",
                                false,
                                open_reply(false),
                            ))
                            .child(pill_button(
                                Some(icons::REPLY_ALL),
                                "Reply All",
                                false,
                                open_reply(true),
                            ))
                            .child(pill_button(
                                Some(icons::FORWARD),
                                "Forward",
                                false,
                                open_fwd,
                            ))
                            .into_element()
                    }
                })),
        )
        // Persistent scroll container; only the inner thread content swaps on conversation switch.
        .child(
            scroll()
                .element_ref(&scroll_ref)
                .flex_1()
                .child(dynamic(move || {
                    // Only subscribe to `active_thread` while a thread is visible so flipping
                    // `loading_thread` on conversation switch never causes a redundant teardown.
                    if let Some(thread) = s.active_thread.get() {
                        return thread_body_view(
                            thread,
                            scroll_ref_body.clone(),
                            pinned_thread_id,
                        )
                        .into_element();
                    }
                    if let Some(message) = s.thread_error.get() {
                        return view()
                            .flex_1()
                            .p(px(24.0))
                            .items_center()
                            .justify_center()
                            .gap(px(12.0))
                            .child(
                                text(message)
                                    .text_size(px(13.5))
                                    .text_color(Colors::danger()),
                            )
                            .child(pill_button(
                                Some(icons::REFRESH),
                                "Retry",
                                false,
                                || store::reload_active_thread(200_000),
                            ))
                            .into_element();
                    }
                    if s.loading_thread.get() {
                        return view()
                            .flex_1()
                            .p(px(24.0))
                            .items_center()
                            .justify_center()
                            .child(
                                text("Loading conversation…")
                                    .text_size(px(13.5))
                                    .text_color(Colors::muted()),
                            )
                            .into_element();
                    }
                    if pinned_thread_id.with_untracked(|p| p.is_some()) {
                        pinned_thread_id.set(None);
                    }
                    view().flex_1().into_element()
                })),
        )
        // Persistent Quick Reply composer (lazily mounted once after first thread appears).
        .child(dynamic(move || {
            if !reply_mounted.get() {
                return None;
            }
            Some(
                quick_reply_bar()
                    .state_inline_style(move || {
                        if has_thread.get() {
                            nsh_core::element::Style::default()
                        } else {
                            hidden_inline_style()
                        }
                    })
                    .into_element(),
            )
        }))
}

fn thread_body_view(
    thread: Thread,
    scroll_ref: ElementRef,
    pinned_thread_id: Signal<Option<String>>,
) -> View {
    let s = store::store();
    let id = thread.conversation.id.clone();
    let id_wait_pill = id.clone();
    let id_tag = id.clone();
    let id_tag_btn = id.clone();
    let category = thread.conversation.category;
    let topic_labels = thread.conversation.labels.clone();
    let initial_waiting = thread.conversation.waiting;
    let id_wait_state = id.clone();
    let is_waiting = computed(move || {
        let live = s
            .conversations
            .with(|list| list.iter().find(|c| c.id == id_wait_state).map(|c| c.waiting))
            .or_else(|| {
                s.search_results
                    .with(|list| list.iter().find(|c| c.id == id_wait_state).map(|c| c.waiting))
            });
        live.unwrap_or(initial_waiting)
    });

    let subject = if !thread.conversation.title.is_empty() {
        thread.conversation.title.clone()
    } else if thread.conversation.subject.is_empty() {
        "(No Subject)".to_owned()
    } else {
        thread.conversation.subject.clone()
    };
    let count = thread.messages.len();
    let account_label = thread.conversation.account.clone();
    let is_chat_log = thread.conversation.chat_log();
    let own = store::own_addresses();
    let msg_ids: Vec<String> = thread.messages.iter().map(|m| m.id.clone()).collect();
    let has_html = thread.messages.iter().any(|m| m.html_body().is_some());

    // Target message to scroll into view for multi-message threads (first unread, else last),
    // skipping scroll when that target is the very first message (so the title stays visible).
    let already_pinned = pinned_thread_id.with_untracked(|p| p.as_deref() == Some(id.as_str()));
    let pinned_scroll_done = signal(already_pinned);
    let open_target_idx = if count > 1 {
        let target = thread
            .messages
            .iter()
            .position(|m| m.unread)
            .unwrap_or(count.saturating_sub(1));
        (target > 0).then_some(target)
    } else {
        None
    };
    if !already_pinned {
        pinned_thread_id.set(Some(id.clone()));
        if open_target_idx.is_none() {
            scroll_ref.scroll_to_offset(px(0.0), false);
        }
    }

    let conv_id_bar = id.clone();
    let body_content = if is_chat_log {
        chat_log_view(&thread, &own, scroll_ref.clone(), pinned_scroll_done, open_target_idx)
    } else {
        let last = thread.messages.len().saturating_sub(1);
        let mut col = view().gap(px(12.0));
        for (idx, msg) in thread.messages.iter().enumerate() {
            let is_target = open_target_idx == Some(idx);
            let card = message_card(
                msg.clone(),
                id.clone(),
                idx == last,
                &own,
            );
            let card = if is_target {
                let sref = scroll_ref.clone();
                card.on_layout(move |bounds: &Bounds<Points>| {
                    if !pinned_scroll_done.get_untracked() && bounds.origin.y.0 > 24.0 {
                        pinned_scroll_done.set(true);
                        sref.scroll_to_offset(px((bounds.origin.y.0 - 16.0).max(0.0)), false);
                    }
                })
            } else {
                card
            };
            col = col.child(card);
        }
        col
    };

    view()
        .px(move || if mailstream_nsh_core::layout::is_compact() { px(12.0) } else { px(20.0) })
        .py(px(16.0))
        .gap(px(14.0))
                        // Thread subject header
                        .child(
                            view()
                                .gap(px(6.0))
                                .child(
                                    text(subject)
                                        .text_size(px(19.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(Colors::text())
                                        .test_id("reader-subject"),
                                )
                                .child(
                                    view()
                                        .flex_row()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(dynamic(move || {
                                            if !is_waiting.get() {
                                                return None;
                                            }
                                            let cid = id_wait_pill.clone();
                                            Some(
                                                view()
                                                    .px(px(8.0))
                                                    .py(px(3.0))
                                                    .rounded(px(6.0))
                                                    .bg(Colors::waiting_fill())
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(5.0))
                                                    .cursor(Cursor::Pointer)
                                                    .test_id("reader-waiting-pill")
                                                    .label("Resolve Waiting on you")
                                                    .role(AccessibilityRole::Button)
                                                    .hover(|st| st.bg(Colors::hover()))
                                                    .active(|st| st.bg(Colors::pressed()))
                                                    .on_press(move || {
                                                        store::resolve_waiting(cid.clone())
                                                    })
                                                    .child(icon(
                                                        icons::CHECK_CIRCLE,
                                                        12.5,
                                                        Colors::on_waiting_fill(),
                                                    ))
                                                    .child(
                                                        text("Waiting on you · Resolve")
                                                            .text_size(px(11.0))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(Colors::on_waiting_fill()),
                                                    ),
                                            )
                                        }))
                                        .when(!thread.conversation.tag.is_empty(), |v| {
                                            v.child(tag_chip(
                                                thread.conversation.tag.clone(),
                                                Colors::chip(),
                                                Colors::muted(),
                                            ))
                                        })
                                        .child(tag_chip(
                                            format!(
                                                "{count} {}",
                                                if count == 1 { "message" } else { "messages" }
                                            ),
                                            Colors::chip(),
                                            Colors::muted(),
                                        ))
                                        .child(tag_chip(
                                            account_label,
                                            Colors::chip(),
                                            Colors::muted(),
                                        ))
                                        .when_some(category, |v, cat| {
                                            let cid = id_tag.clone();
                                            let accent = tags::category_accent(cat);
                                            v.child(
                                                view()
                                                    .px(px(7.0))
                                                    .py(px(2.0))
                                                    .rounded(px(5.0))
                                                    .bg(Colors::chip())
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .cursor(Cursor::Pointer)
                                                    .test_id("reader-category-chip")
                                                    .hover(|st| st.bg(Colors::hover()))
                                                    .on_press(move |e: &PressEvent| {
                                                        tags::open_for(
                                                            vec![cid.clone()],
                                                            Some((
                                                                e.page_position.x.0,
                                                                e.page_position.y.0,
                                                            )),
                                                        );
                                                    })
                                                    .child(icon(
                                                        tags::category_icon(cat),
                                                        11.5,
                                                        accent,
                                                    ))
                                                    .child(
                                                        text(engine::category_label(cat))
                                                            .text_size(px(11.0))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(Colors::text()),
                                                    ),
                                            )
                                        })
                                        .child(topic_labels.into_iter().map(move |topic| {
                                            let cid = id_tag.clone();
                                            let dot = tags::topic_color(&topic);
                                            view()
                                                .px(px(7.0))
                                                .py(px(2.0))
                                                .rounded(px(5.0))
                                                .bg(Colors::chip())
                                                .flex_row()
                                                .items_center()
                                                .gap(px(4.0))
                                                .cursor(Cursor::Pointer)
                                                .hover(|st| st.bg(Colors::hover()))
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
                                                        .w(px(5.5))
                                                        .h(px(5.5))
                                                        .rounded_full()
                                                        .bg(dot),
                                                )
                                                .child(
                                                    text(topic)
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(Colors::muted()),
                                                )
                                        }))
                                        .child(
                                            view()
                                                .px(px(7.0))
                                                .py(px(2.0))
                                                .rounded(px(5.0))
                                                .bg(Colors::chip())
                                                .flex_row()
                                                .items_center()
                                                .gap(px(4.0))
                                                .cursor(Cursor::Pointer)
                                                .test_id("reader-tag-button")
                                                .hover(|st| st.bg(Colors::hover()))
                                                .on_press(move |e: &PressEvent| {
                                                    tags::open_for(
                                                        vec![id_tag_btn.clone()],
                                                        Some((
                                                            e.page_position.x.0,
                                                            e.page_position.y.0,
                                                        )),
                                                    );
                                                })
                                                .child(icon(icons::LABEL, 11.5, Colors::muted()))
                                                .child(
                                                    text("Tag…")
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(Colors::muted()),
                                                ),
                                        )
                                        .when(has_html, |v| v.child(renderer_switch_pill())),
                                ),
                        )
                        // Remote images bar (shown only when remote content is blocked)
                        .child(remote_content_bar(conv_id_bar, msg_ids))
                        // Messages (chat log for people threads, collapsible cards otherwise)
                        .child(body_content)
}

/// Remote content notice bar (`Load Images` / `Trust Sender(s)`), aligned with
/// `GPUI/src/ui/reader.rs::render_remote_bar`.
fn remote_content_bar(conv_id: String, msg_ids: Vec<String>) -> View {
    let s = store::store();

    view().child(dynamic(move || {
        if store::remote_allowed(&conv_id) {
            return None;
        }
        let remote = s.remote_content.with(|map| map.get(&conv_id).cloned())?;
        let any_blocked = s
            .remote_blocked_msgs
            .with(|set| msg_ids.iter().any(|mid| set.contains(mid)));
        if !any_blocked {
            return None;
        }

        let untrusted = remote.untrusted;
        let message = if untrusted.is_empty() {
            "Remote images in junk mail are hidden to protect your privacy.".to_owned()
        } else {
            let names: Vec<String> = untrusted
                .iter()
                .map(|a| a.display_name().to_owned())
                .collect();
            format!(
                "Remote images from {} are hidden to protect your privacy.",
                names.join(", ")
            )
        };

        let id_load = conv_id.clone();
        let id_trust = conv_id.clone();
        let trust_label = if untrusted.len() == 1 {
            "Trust Sender"
        } else {
            "Trust Senders"
        };

        Some(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(10.0))
                .pl(px(12.0))
                .pr(px(8.0))
                .py(px(8.0))
                .rounded(px(10.0))
                .bg(Colors::fill())
                .border_1()
                .border_color(Colors::line())
                .test_id("remote-content-bar")
                .child(icon(ICON_HIDE_IMAGE, 16.0, Colors::muted()))
                .child(
                    text(message)
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(12.5))
                        .text_color(Colors::text()),
                )
                .child(
                    pill_button(None, "Load Images", false, move || {
                        store::load_remote_content(id_load.clone());
                    })
                    .test_id("remote-load"),
                )
                .when(!untrusted.is_empty(), |v| {
                    v.child(
                        pill_button(None, trust_label, false, move || {
                            store::trust_senders(id_trust.clone());
                        })
                        .test_id("remote-trust"),
                    )
                })
                .into_element(),
        )
    }))
}

/// Standard message card with collapse/expand for non-last messages and expandable full headers.
fn message_card(
    msg: Message,
    conv_id: String,
    is_last: bool,
    own: &HashSet<String>,
) -> View {
    let s = store::store();
    let msg_id = msg.id.clone();
    let sender = msg.sender();
    let sender_name = sender.display_name().to_owned();
    let sender_email = sender.email.clone();
    let has_sender_name = sender.name.is_some();
    let initials = sender_initials(&msg, &sender_name);
    let slot = msg.avatar.slot;
    let when = if !msg.when.is_empty() {
        msg.when.clone()
    } else {
        msg.date.clone().unwrap_or_default()
    };
    let preview = first_preview_line(&msg);
    let recipients_summary = format_recipients(&msg, own);
    let full_headers = format_full_headers(&msg);
    let unread = msg.unread;
    let starred = msg.starred;

    view()
        .rounded(px(12.0))
        .bg(Colors::background())
        .border_1()
        .border_color(Colors::line())
        .overflow_hidden()
        .test_id(&format!("message-card-{msg_id}"))
        .child(dynamic(move || {
            let open = if is_last {
                true
            } else {
                s.unfolded_messages
                    .with(|map| map.get(&msg_id).copied())
                    .unwrap_or(unread)
            };

            let id_fold = msg_id.clone();
            let id_hdr = msg_id.clone();
            let header_expanded = open && s.headers_open.with(|set| set.contains(&msg_id));

            let mut sender_row = view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    text(sender_name.clone())
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Colors::text())
                        .number_of_lines(1),
                );
            if unread {
                sender_row = sender_row.child(
                    view()
                        .w(px(7.0))
                        .h(px(7.0))
                        .rounded_full()
                        .bg(Colors::accent())
                        .flex_shrink_0(),
                );
            }
            if open && has_sender_name {
                sender_row = sender_row.child(
                    text(format!("<{sender_email}>"))
                        .text_size(px(11.5))
                        .text_color(Colors::muted())
                        .number_of_lines(1),
                );
            } else if !open && !preview.is_empty() {
                sender_row = sender_row.child(
                    text(preview.clone())
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(12.5))
                        .text_color(Colors::muted())
                        .number_of_lines(1),
                );
            }

            let mut header_meta = view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.0))
                .child(sender_row);
            if open && !recipients_summary.is_empty() {
                header_meta = header_meta.child(recipients_block(
                    id_hdr,
                    recipients_summary.clone(),
                    full_headers.clone(),
                ));
            }

            let mut header = view()
                .px(px(14.0))
                .py(px(12.0))
                .flex_row()
                .gap(px(10.0))
                .test_id(&format!("message-header-{msg_id}"))
                .child(avatars::avatar(&sender_email, &initials, slot, 32.0))
                .child(header_meta)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .when(starred, |v| {
                            v.child(icon(icons::STAR_FILL, 13.0, Colors::star()))
                        })
                        .child(
                            text(when.clone())
                                .text_size(px(11.5))
                                .text_color(Colors::muted()),
                        ),
                );
            header = if header_expanded {
                header.items_start()
            } else {
                header.items_center()
            };
            if !is_last {
                header = header
                    .cursor(Cursor::Pointer)
                    .hover(|st| st.bg(Colors::hover()))
                    .on_press(move || store::toggle_message_fold(id_fold.clone(), open));
            }

            if !open {
                return header.into_element();
            }

            view()
                .child(header)
                .child(
                    view()
                        .px(px(14.0))
                        .pb(px(14.0))
                        .gap(px(10.0))
                        .child(message_open_contents(&msg, &conv_id)),
                )
                .into_element()
        }))
}

/// People conversation chat-log view aligned with `GPUI/src/ui/reader.rs::render_chat_log` and
/// `GPUI/src/message_log.rs`.
fn chat_log_view(
    thread: &Thread,
    own: &HashSet<String>,
    scroll_ref: ElementRef,
    pinned_scroll_done: Signal<bool>,
    open_target_idx: Option<usize>,
) -> View {
    let mut container = view().gap(px(2.0)).test_id("reader-chat-log");
    let mut prev_recipients: Option<String> = None;

    for (idx, msg) in thread.messages.iter().enumerate() {
        if !msg.divider.is_empty() {
            container = container.child(day_divider(msg.divider.clone()));
        }
        let recipients_summary = format_recipients(msg, own);
        let show_recipients =
            !msg.continued || prev_recipients.as_deref() != Some(recipients_summary.as_str());
        prev_recipients = Some(recipients_summary.clone());

        let row = chat_log_message(
            thread,
            msg,
            own,
            recipients_summary,
            show_recipients,
        );
        let row = if open_target_idx == Some(idx) {
            let sref = scroll_ref.clone();
            row.on_layout(move |bounds: &Bounds<Points>| {
                if !pinned_scroll_done.get_untracked() && bounds.origin.y.0 > 24.0 {
                    pinned_scroll_done.set(true);
                    sref.scroll_to_offset(px((bounds.origin.y.0 - 16.0).max(0.0)), false);
                }
            })
        } else {
            row
        };
        container = container.child(row);
    }
    container
}

fn day_divider(label: String) -> View {
    view()
        .py(px(10.0))
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .child(view().flex_1().h(px(1.0)).bg(Colors::line()))
        .child(
            text(label)
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(Colors::muted()),
        )
        .child(view().flex_1().h(px(1.0)).bg(Colors::line()))
}

fn chat_log_message(
    thread: &Thread,
    msg: &Message,
    own: &HashSet<String>,
    recipients_summary: String,
    show_recipients: bool,
) -> View {
    let sender = msg.sender();
    let sender_name = sender.display_name().to_owned();
    let mine = own.contains(&sender.normalized_email());
    let continued = msg.continued;
    let hovered = signal(false);
    let initials = sender_initials(msg, &sender_name);
    let slot = msg.avatar.slot;
    let time_label = if !msg.time.is_empty() {
        msg.time.clone()
    } else {
        msg.when.clone()
    };
    let full_headers = format_full_headers(msg);
    let conv_id = thread.conversation.id.clone();

    let lead = if continued {
        let unread = msg.unread;
        let t = time_label.clone();
        view()
            .pt(px(2.0))
            .child(dynamic(move || {
                let show = unread || hovered.get();
                if !show {
                    return view().h(px(14.0)).into_element();
                }
                text(t.clone())
                    .text_size(px(10.5))
                    .font_weight(if unread {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if unread {
                        Colors::accent()
                    } else {
                        Colors::muted()
                    })
                    .into_element()
            }))
            .into_element()
    } else {
        avatars::avatar(&sender.email, &initials, slot, 32.0).into_element()
    };

    let mut gutter = view().w(px(40.0)).flex_shrink_0().flex_row();
    if mine {
        gutter = gutter.justify_end();
    }
    gutter = gutter.child(lead);

    let mut col = view().flex_1().min_w(px(0.0)).max_w(relative(0.80)).gap(px(4.0));
    if mine {
        col = col.items_end();
    }

    if !continued {
        let mut head = view()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .min_w(px(0.0))
            .child(
                text(sender_name)
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(Colors::text())
                    .number_of_lines(1),
            )
            .child(
                text(time_label)
                    .text_size(px(11.5))
                    .text_color(Colors::muted())
                    .flex_shrink_0(),
            );
        if mine {
            head = head.flex_row_reverse();
        }
        if msg.unread {
            head = head.child(
                view()
                    .w(px(7.0))
                    .h(px(7.0))
                    .rounded_full()
                    .bg(Colors::accent())
                    .flex_shrink_0(),
            );
        }
        if msg.starred {
            head = head.child(icon(icons::STAR_FILL, 13.0, Colors::star()));
        }
        col = col.child(head);
    }

    if show_recipients && !recipients_summary.is_empty() {
        col = col.child(recipients_block(
            msg.id.clone(),
            recipients_summary,
            full_headers,
        ));
    }

    let body_wrap = view()
        .max_w(relative(1.0))
        .min_w(px(0.0))
        .when(msg.html_body().is_some(), |v| v.w_full())
        .child(message_open_contents(msg, &conv_id));
    col = col.child(body_wrap);

    let mut row_body = view()
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(10.0))
        .flex_row()
        .items_start()
        .gap(px(8.0))
        .hover(|st| st.bg(Colors::hover()))
        .child(gutter)
        .child(col);
    if mine {
        row_body = row_body.flex_row_reverse();
    }

    let thread_r = thread.clone();
    let msg_r = msg.clone();
    let thread_ra = thread.clone();
    let msg_ra = msg.clone();
    let thread_f = thread.clone();
    let msg_f = msg.clone();

    view()
        .relative()
        .pt(px(if continued { 2.0 } else { 10.0 }))
        .test_id(&format!("log-message-{}", msg.id))
        .on_mouse_enter(move |_: &MouseEvent| hovered.set(true))
        .on_mouse_leave(move |_: &MouseEvent| hovered.set(false))
        .child(row_body)
        .child(dynamic(move || {
            if !hovered.get() {
                return None;
            }
            let (tr, mr) = (thread_r.clone(), msg_r.clone());
            let (tra, mra) = (thread_ra.clone(), msg_ra.clone());
            let (tf, mf) = (thread_f.clone(), msg_f.clone());
            let capsule = view()
                .flex_row()
                .items_center()
                .p(px(2.0))
                .rounded(px(9.0))
                .bg(Colors::capsule())
                .border_1()
                .border_color(Colors::card_border())
                .child(icon_button(icons::REPLY, 14.0, Colors::glyph(), "Reply", move || {
                    store::open_compose_reply_message(&tr, &mr, false);
                }))
                .child(icon_button(
                    icons::REPLY_ALL,
                    14.0,
                    Colors::glyph(),
                    "Reply All",
                    move || {
                        store::open_compose_reply_message(&tra, &mra, true);
                    },
                ))
                .child(icon_button(
                    icons::FORWARD,
                    14.0,
                    Colors::glyph(),
                    "Forward",
                    move || {
                        store::open_compose_forward_message(&tf, &mf);
                    },
                ));
            let pos = view().absolute().top(px(0.0));
            let pos = if mine { pos.left(px(10.0)) } else { pos.right(px(10.0)) };
            Some(pos.child(capsule).into_element())
        }))
}

/// Shared body content for an open message (invitation card, HTML/plain body, truncation notice,
/// error banner, and attachment tiles).
fn message_open_contents(msg: &Message, conv_id: &str) -> View {
    let html_body = msg.html_body().map(str::to_owned);
    let plain_text = msg.text.clone();
    let tiles = build_attachment_tiles(msg);

    let mut content = view().w_full().gap(px(10.0));

    if let Some(inv) = msg.invitation.clone() {
        content = content.child(invitation::invitation_card(msg.id.clone(), inv));
    }

    if let Some(html) = html_body {
        let fallback = plain_text.clone().unwrap_or_default();
        content = content.child(html_message_view(
            conv_id.to_owned(),
            msg.id.clone(),
            html,
            fallback,
        ));
    } else if let Some(plain) = plain_text {
        content = content.child(plain_message_view(msg.id.clone(), plain));
    } else if msg.error.is_none() {
        content = content.child(
            view()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(
                    text("Message body not downloaded yet.")
                        .text_size(px(12.5))
                        .text_color(Colors::muted()),
                )
                .child(pill_button(
                    Some(icons::REFRESH),
                    "Reload",
                    false,
                    || store::reload_active_thread(200_000),
                )),
        );
    }

    if msg.truncated && msg.html_body().is_none() {
        content = content.child(
            view()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .p(px(10.0))
                .rounded(px(8.0))
                .bg(Colors::fill())
                .border_1()
                .border_color(Colors::line())
                .test_id(&format!("truncated-notice-{}", msg.id))
                .child(
                    text("This message was truncated.")
                        .flex_1()
                        .text_size(px(12.5))
                        .text_color(Colors::muted()),
                )
                .child(pill_button(
                    Some(icons::REFRESH),
                    "Load full message",
                    false,
                    || store::reload_active_thread(2_000_000),
                )),
        );
    }

    if let Some(err) = &msg.error {
        content = content.child(
            view()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .p(px(10.0))
                .rounded(px(8.0))
                .bg(Colors::danger_fill())
                .child(
                    text(err.clone())
                        .flex_1()
                        .text_size(px(12.5))
                        .text_color(Colors::danger()),
                )
                .child(pill_button(
                    Some(icons::REFRESH),
                    "Retry",
                    false,
                    || store::reload_active_thread(200_000),
                )),
        );
    }

    if !tiles.is_empty() {
        content = content.child(render_attachments(&msg.id, tiles));
    }

    content
}

/// Recipients summary line (`to me, ... · cc ...`) that expands into full `From`/`To`/`Cc`/`Date`
/// rows on click, aligned with `GPUI/src/ui/reader.rs::render_recipients`.
fn recipients_block(
    msg_id: String,
    summary: String,
    headers: Vec<(&'static str, String)>,
) -> View {
    let s = store::store();

    view().child(dynamic(move || {
        let open = s.headers_open.with(|set| set.contains(&msg_id));
        let id_click = msg_id.clone();

        if !open {
            return view()
                .cursor(Cursor::Pointer)
                .role(AccessibilityRole::Button)
                .label("Show details")
                .test_id(&format!("recipients-{msg_id}"))
                .on_press(move || store::toggle_headers(id_click.clone()))
                .child(
                    text(summary.clone())
                        .text_size(px(11.5))
                        .text_color(Colors::muted())
                        .number_of_lines(1),
                )
                .into_element();
        }

        let mut rows = view()
            .py(px(3.0))
            .gap(px(3.0))
            .cursor(Cursor::Pointer)
            .role(AccessibilityRole::Button)
            .label("Hide details")
            .test_id(&format!("recipients-{msg_id}"))
            .on_press(move || store::toggle_headers(id_click.clone()));

        for (label, value) in &headers {
            rows = rows.child(
                view()
                    .flex_row()
                    .items_start()
                    .gap(px(8.0))
                    .child(
                        text(*label)
                            .w(px(38.0))
                            .flex_shrink_0()
                            .text_right()
                            .text_size(px(11.5))
                            .text_color(Colors::faint()),
                    )
                    .child(
                        text(value.clone())
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(11.5))
                            .text_color(Colors::muted())
                            .selectable(true),
                    ),
            );
        }
        rows.into_element()
    }))
}

/// Renders an HTML email using either Blitz (`ReaderRenderer::Blitz`) or the platform WebView
/// (`ReaderRenderer::WebView`: `WKWebView` on macOS, zero-patch native `MailWebView` on Android).
fn html_message_view(
    conv_id: String,
    msg_id: String,
    raw_html: String,
    plain_fallback: String,
) -> View {
    let s = store::store();
    view().w_full().child(dynamic(move || {
        match s.reader_renderer.get() {
            ReaderRenderer::Blitz => blitz::blitz_message_view(
                conv_id.clone(),
                msg_id.clone(),
                raw_html.clone(),
                plain_fallback.clone(),
            )
            .into_element(),
            ReaderRenderer::WebView => webview_message_view(
                conv_id.clone(),
                msg_id.clone(),
                raw_html.clone(),
                plain_fallback.clone(),
            )
            .into_element(),
        }
    }))
}

/// Compact segmented `Blitz | WebView` switcher shown beside the thread pills whenever a thread has
/// an HTML body, aligned with `GPUI/src/ui/reader.rs::render_renderer_switch`.
fn renderer_switch_pill() -> View {
    let s = store::store();
    view()
        .flex_row()
        .items_center()
        .gap(px(2.0))
        .p(px(2.0))
        .rounded(px(6.0))
        .bg(Colors::chip())
        .test_id("reader-renderer-switch")
        .child(ReaderRenderer::ALL.into_iter().map(move |choice| {
            let tid = format!("reader-switch-{}", choice.as_setting_value());
            view()
                .px(px(7.0))
                .py(px(1.5))
                .rounded(px(4.5))
                .cursor(Cursor::Pointer)
                .test_id(&tid)
                .bg(move || {
                    if s.reader_renderer.get() == choice {
                        Colors::background()
                    } else {
                        AdaptiveColor::TRANSPARENT
                    }
                })
                .on_press(move || store::save_reader_renderer(choice))
                .child(
                    text(choice.title())
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || {
                            if s.reader_renderer.get() == choice {
                                Colors::text()
                            } else {
                                Colors::muted()
                            }
                        }),
                )
        }))
}

fn eval_webview_js(web_ref: &ElementRef, is_android_native: bool, script: &str) {
    if is_android_native {
        web_ref.command("eval", serde_json::json!(script));
    } else {
        web_ref.inject_java_script(script);
    }
}

/// Renders an HTML email inside the platform WebView:
/// - Android: our zero-patch non-scrolling native component `native("mail-webview")` registered
///   via `nsh-platform-android::components!` so the outer `scroll()` owns scrolling cleanly.
/// - macOS / Linux / Windows: NSH's built-in `web_view_html` (`WKWebView` / WebKitGTK / WebView2).
fn webview_message_view(
    conv_id: String,
    msg_id: String,
    raw_html: String,
    plain_fallback: String,
) -> View {
    let is_android_native = os() == Os::Android;
    let height = signal(px(120.0));
    let has_quoted = signal(false);
    let paper = signal(false);
    let web_ok = signal(true);
    if !is_android_native {
        spawn(async move {
            web_ok.set(web_view_available().await);
        });
    }

    let s = store::store();
    let conv_for_dyn = conv_id.clone();
    let msg_for_dyn = msg_id.clone();

    view().w_full().child(dynamic(move || {
        if !web_ok.get() {
            return plain_message_view(msg_for_dyn.clone(), plain_fallback.clone()).into_element();
        }

        // Track both remote permission and dark mode so the WebView reloads cleanly when either
        // flips (CSP is immutable per load, and dark-mode recolouring must run on the original
        // page colours).
        let remote = store::remote_allowed(&conv_for_dyn);
        let is_dark = dark();
        let initial_open = s
            .quotes_open
            .with_untracked(|set| set.contains(&msg_for_dyn));

        let document = mailstream::mail_web_document(raw_html.clone(), InlineParts::Served, remote);
        let web_ref = element_ref();
        let web_ref_msg = web_ref.clone();
        let web_ref_fold = web_ref.clone();

        let measure_script = build_html_script(initial_open);
        let msg_id_msg = msg_for_dyn.clone();
        let msg_id_fold = msg_for_dyn.clone();

        // Reset paper flag when switching appearance / reloading.
        paper.set(false);

        let handle_message = move |msg: &str| {
            if msg == "unavailable" {
                web_ok.set(false);
            } else if let Some(json_str) = msg.strip_prefix("state:") {
                if let Ok(state) = serde_json::from_str::<WebPageState>(json_str) {
                    if state.h.is_finite() && state.h > 0.0 {
                        let next = state.h.max(24.0);
                        if (height.get_untracked().0 - next).abs() >= 1.0 {
                            height.set(px(next));
                        }
                    }
                    if has_quoted.get_untracked() != state.quoted {
                        has_quoted.set(state.quoted);
                    }
                    store::set_message_remote_blocked(
                        msg_id_msg.clone(),
                        !remote && state.remote,
                    );
                }
            } else if let Some(payload) = msg.strip_prefix("colours:") {
                let theme = blitz::reader_html_theme(is_dark);
                if let Some(moved) = mailstream::mail_web_recolour(payload.to_owned(), theme) {
                    paper.set(moved.paper);
                    let script = format!(
                        "{}\nif (window.__msPostState) window.__msPostState();",
                        moved.script
                    );
                    eval_webview_js(&web_ref_msg, is_android_native, &script);
                }
            } else if let Some(url) = msg.strip_prefix("link:")
                && mailstream::is_mail_link(url)
            {
                let target = url.to_owned();
                spawn(async move {
                    let _ = open_url(target).await;
                });
            }
        };

        let web_node: AnyElement = if is_android_native {
            native("mail-webview")
                .element_ref(&web_ref)
                .w_full()
                .h(move || height.get())
                .test_id(&format!("mail-webview-{}", msg_for_dyn))
                .prop(
                    "doc",
                    serde_json::json!({
                        "html": document,
                        "script": measure_script,
                    }),
                )
                .on_native_event(move |ev: &NativeEvent| {
                    if ev.name.as_ref() == "message"
                        && let Some(msg) = ev.data.as_str()
                    {
                        handle_message(msg);
                    }
                })
                .into_element()
        } else {
            web_view_html(document, None)
                .element_ref(&web_ref)
                .w_full()
                .h(move || height.get())
                .test_id(&format!("mail-webview-{}", msg_for_dyn))
                .scrollable(false)
                .incognito(true)
                .allow_navigation(Vec::<&str>::new())
                .url_scheme("mscid", |req| {
                    if let Some((bytes, mime)) = mailstream::served_inline_part(req.url()) {
                        req.respond(WebResource::new(mime, bytes));
                    } else {
                        req.fail();
                    }
                })
                .injected_java_script(measure_script)
                .on_message(handle_message)
                .into_element()
        };

        let sheet_wrap = view()
            .w_full()
            .rounded(move || if is_dark && paper.get() { px(10.0) } else { px(0.0) })
            .p(move || if is_dark && paper.get() { px(12.0) } else { px(0.0) })
            // Only dark-mode paper mail gets its own white sheet; otherwise the (transparent)
            // WebView shows whatever the message row sits on, so the hover wash and card fills
            // run unbroken behind the body instead of framing it in a lighter rectangle.
            .bg(move || {
                if is_dark && paper.get() {
                    adaptive(0xFFFFFFFF, 0xFFFFFFFF)
                } else {
                    AdaptiveColor::TRANSPARENT
                }
            })
            .child(web_node);

        view()
            .w_full()
            .child(sheet_wrap)
            .child(dynamic(move || {
                if !has_quoted.get() {
                    return None;
                }
                let open = s.quotes_open.with(|set| set.contains(&msg_id_fold));
                let id_toggle = msg_id_fold.clone();
                let wref = web_ref_fold.clone();
                Some(
                    fold_toggle_button(id_toggle.clone(), open, move || {
                        let now_open = store::toggle_quotes(id_toggle.clone());
                        eval_webview_js(
                            &wref,
                            is_android_native,
                            &format!("if (window.mailstreamFold) window.mailstreamFold({now_open});"),
                        );
                    })
                    .into_element(),
                )
            }))
            .into_element()
    }))
}

#[derive(serde::Deserialize)]
struct WebPageState {
    h: f32,
    quoted: bool,
    remote: bool,
}

fn build_html_script(initial_open: bool) -> String {
    format!(
        "{}\n(() => {{\n\
          if (window.mailstreamFold) window.mailstreamFold({initial_open});\n\
          const namesRemote = () => {names_remote};\n\
          const measureHeight = () => {{\n\
            const rootH = document.documentElement ? document.documentElement.getBoundingClientRect().height : 0;\n\
            const bodyH = document.body ? document.body.getBoundingClientRect().height : 0;\n\
            const h = Math.max(rootH, bodyH);\n\
            return h > 0 ? Math.ceil(h + 4) : 0;\n\
          }};\n\
          let lastSent = '';\n\
          const postState = () => {{\n\
            if (!window.nsh) return;\n\
            const payload = JSON.stringify({{\n\
              h: measureHeight(),\n\
              quoted: !!window.mailstreamQuoted,\n\
              remote: !!namesRemote(),\n\
            }});\n\
            if (payload !== lastSent) {{\n\
              lastSent = payload;\n\
              window.nsh.postMessage('state:' + payload);\n\
            }}\n\
          }};\n\
          window.__msPostState = () => {{ lastSent = ''; postState(); }};\n\
          window.mailstreamChanged = () => {{ lastSent = ''; postState(); requestAnimationFrame(postState); }};\n\
          document.addEventListener('click', (e) => {{\n\
            const a = e.target && e.target.closest ? e.target.closest('a[href]') : null;\n\
            if (!a) return;\n\
            const raw = a.getAttribute('href') || '';\n\
            if (!raw || raw.startsWith('#')) return;\n\
            e.preventDefault();\n\
            e.stopPropagation();\n\
            if (window.nsh) window.nsh.postMessage('link:' + (a.href || raw));\n\
          }}, true);\n\
          try {{\n\
            const read = {colours};\n\
            if (typeof read === 'string' && window.nsh) window.nsh.postMessage('colours:' + read);\n\
          }} catch (_) {{}}\n\
          postState();\n\
          requestAnimationFrame(postState);\n\
          setTimeout(postState, 120);\n\
          setTimeout(postState, 400);\n\
          window.addEventListener('load', () => {{ lastSent = ''; postState(); }});\n\
          document.addEventListener('load', (e) => {{\n\
            if (e.target && e.target.tagName === 'IMG') {{ lastSent = ''; postState(); }}\n\
          }}, true);\n\
          document.addEventListener('error', (e) => {{\n\
            if (e.target && e.target.tagName === 'IMG') {{ lastSent = ''; postState(); }}\n\
          }}, true);\n\
          for (const img of document.images) {{\n\
            if (!img.complete) {{\n\
              img.addEventListener('load', () => {{ lastSent = ''; postState(); }});\n\
              img.addEventListener('error', () => {{ lastSent = ''; postState(); }});\n\
            }}\n\
          }}\n\
          if (document.fonts && document.fonts.ready) {{\n\
            document.fonts.ready.then(() => {{ lastSent = ''; postState(); }});\n\
          }}\n\
          if (typeof ResizeObserver !== 'undefined') {{\n\
            const ro = new ResizeObserver(() => postState());\n\
            if (document.documentElement) ro.observe(document.documentElement);\n\
            if (document.body) ro.observe(document.body);\n\
          }}\n\
        }})();",
        mailstream::mail_web_script(MailWebView::WebKit),
        names_remote = NAMES_REMOTE_JS,
        colours = mailstream::MAIL_WEB_COLOURS,
    )
}

/// Renders a plain-text message body with nested `>` quotes behind left rules, clickable links,
/// and a `•••` toggle for folded quoted history / signatures.
fn plain_message_view(msg_id: String, raw_text: String) -> View {
    let s = store::store();
    let (written, quoted) = fold_plain(&raw_text);
    let runs = plain_runs(&written);

    let mut container = view().w_full().gap(px(6.0));
    if !runs.is_empty() {
        container = container.child(render_plain_runs(&runs, false));
    }
    if let Some(quoted_text) = quoted {
        let id_dyn = msg_id.clone();
        container = container.child(dynamic(move || {
            let open = s.quotes_open.with(|set| set.contains(&id_dyn));
            let id_toggle = id_dyn.clone();
            let toggle = fold_toggle_button(id_toggle.clone(), open, move || {
                store::toggle_quotes(id_toggle.clone());
            });
            let mut block = view().w_full().items_start().child(toggle);
            if open {
                block = block.child(
                    view()
                        .w_full()
                        .mt(px(4.0))
                        .border_l(px(2.0))
                        .border_l_color(Colors::line())
                        .pl(px(12.0))
                        .child(linked_text_paragraph(&quoted_text, true)),
                );
            }
            block.into_element()
        }));
    }
    container
}

fn render_plain_runs(runs: &[PlainRun], muted: bool) -> View {
    let mut col = view().w_full().gap(px(8.0));
    for run in runs {
        match run {
            PlainRun::Text(content) => {
                col = col.child(linked_text_paragraph(content, muted));
            }
            PlainRun::Quote(inner) => {
                col = col.child(
                    view()
                        .w_full()
                        .border_l(px(2.0))
                        .border_l_color(Colors::line())
                        .pl(px(12.0))
                        .child(render_plain_runs(inner, true)),
                );
            }
        }
    }
    col
}

/// Renders a selectable text paragraph with clickable inline spans for web and email links.
fn linked_text_paragraph(content: &str, muted: bool) -> Text {
    let color = if muted { Colors::muted() } else { Colors::text() };
    let segments = split_links(content);
    if segments.len() == 1 && matches!(&segments[0], TextSegment::Plain(_)) {
        return text(content.to_owned())
            .text_size(px(13.5))
            .text_color(color)
            .selectable(true);
    }

    let mut paragraph = text("")
        .text_size(px(13.5))
        .text_color(color)
        .selectable(true);
    for seg in segments {
        match seg {
            TextSegment::Plain(part) => {
                paragraph = paragraph.child(text(part));
            }
            TextSegment::Link { label, href } => {
                paragraph = paragraph.child(
                    text(label)
                        .text_color(Colors::accent())
                        .underline()
                        .cursor(Cursor::Pointer)
                        .on_press(move || {
                            if mailstream::is_mail_link(&href) {
                                let target = href.clone();
                                spawn(async move {
                                    let _ = open_url(target).await;
                                });
                            }
                        }),
                );
            }
        }
    }
    paragraph
}

/// The `•••` pill button that expands or hides quoted history (matching `GPUI/src/ui/reader.rs`).
fn fold_toggle_button(msg_id: String, open: bool, on_press: impl Fn() + 'static) -> View {
    let tip = if open {
        "Hide quoted text"
    } else {
        "Show quoted text"
    };
    view()
        .my(px(4.0))
        .w(px(34.0))
        .h(px(20.0))
        .rounded(px(6.0))
        .bg(Colors::fill())
        .border_1()
        .border_color(Colors::line())
        .items_center()
        .justify_center()
        .cursor(Cursor::Pointer)
        .role(AccessibilityRole::Button)
        .label(tip)
        .test_id(&format!("fold-{msg_id}"))
        .hover(|st| st.bg(Colors::pressed()))
        .on_press(on_press)
        .child(
            text("•••")
                .text_size(px(11.0))
                .font_weight(FontWeight::BOLD)
                .text_color(Colors::muted()),
        )
}

// MARK: - Attachments

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttachmentKind {
    Image,
    Video,
    Audio,
    Pdf,
    Document,
    File,
}

impl AttachmentKind {
    fn of(name: &str, mime: &str) -> (Self, String) {
        let ext = name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        if mime.starts_with("video/") {
            (Self::Video, "Video".to_owned())
        } else if mime.starts_with("image/") {
            (Self::Image, "Image".to_owned())
        } else if mime.starts_with("audio/") {
            (Self::Audio, "Audio".to_owned())
        } else if mime == "application/pdf" || ext == "pdf" {
            (Self::Pdf, "PDF".to_owned())
        } else if matches!(
            ext.as_str(),
            "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "pages" | "numbers" | "key"
        ) {
            (Self::Document, ext.to_ascii_uppercase())
        } else if ext.is_empty() {
            (Self::File, "File".to_owned())
        } else {
            (Self::File, ext.to_ascii_uppercase())
        }
    }

    fn colors(self) -> (u32, u32) {
        match self {
            Self::Image => (0xFFAF52DE, 0xFFBF5AF2),
            Self::Video => (0xFFFF2D55, 0xFFFF375F),
            Self::Audio => (0xFFFF9500, 0xFFFF9F0A),
            Self::Pdf => (0xFFFF3B30, 0xFFFF453A),
            Self::Document => (0xFF007AFF, 0xFF0A84FF),
            Self::File => (0xFF8E8E93, 0xFF98989D),
        }
    }

    fn tint_bg(self) -> AdaptiveColor {
        let (l, d) = self.colors();
        adaptive((l & 0x00FF_FFFF) | 0x2400_0000, (d & 0x00FF_FFFF) | 0x2E00_0000)
    }

    fn fg(self) -> AdaptiveColor {
        let (l, d) = self.colors();
        adaptive(l, d)
    }
}

struct AttachmentTile {
    attachment: Attachment,
    kind: AttachmentKind,
    mark: String,
    detail: String,
}

fn is_calendar_attachment(att: &Attachment) -> bool {
    let mime = att.mime.to_ascii_lowercase();
    mime.starts_with("text/calendar")
        || mime == "application/ics"
        || att.filename.to_ascii_lowercase().ends_with(".ics")
}

fn build_attachment_tiles(msg: &Message) -> Vec<AttachmentTile> {
    msg.attachments
        .iter()
        .filter(|att| !(msg.invitation.is_some() && is_calendar_attachment(att)))
        .map(|att| {
            let (kind, label) = AttachmentKind::of(&att.filename, &att.mime);
            let ext = att
                .filename
                .rsplit_once('.')
                .map(|(_, e)| e)
                .unwrap_or_default();
            let mark_src = if ext.is_empty() { label.as_str() } else { ext };
            let mark: String = mark_src.chars().take(4).collect::<String>().to_ascii_uppercase();
            let detail = format!("{} · {label}", format_bytes(att.size));
            AttachmentTile {
                attachment: att.clone(),
                kind,
                mark,
                detail,
            }
        })
        .collect()
}

fn render_attachments(msg_id: &str, tiles: Vec<AttachmentTile>) -> View {
    let mut wrap = view().flex_row().flex_wrap().gap(px(8.0));

    for (index, tile) in tiles.into_iter().enumerate() {
        let att = tile.attachment;
        let has_file = !att.path.is_empty() && Path::new(&att.path).exists();
        let is_image = has_file && tile.kind == AttachmentKind::Image;

        let mut mark = view()
            .w(px(36.0))
            .h(px(36.0))
            .flex_shrink_0()
            .rounded(px(7.0))
            .overflow_hidden()
            .bg(tile.kind.tint_bg())
            .items_center()
            .justify_center();

        if is_image {
            mark = mark.child(
                image(att.path.clone())
                    .w(px(36.0))
                    .h(px(36.0))
                    .object_fit(ResizeMode::Cover),
            );
        } else {
            mark = mark.child(
                text(tile.mark)
                    .text_size(px(10.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(tile.kind.fg())
                    .number_of_lines(1),
            );
        }

        let open_path_str = att.path.clone();
        let save_path_str = att.path.clone();
        let save_name = att.filename.clone();

        let mut open_area = view()
            .flex_1()
            .min_w(px(0.0))
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .child(mark)
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .gap(px(1.5))
                    .child(
                        text(att.filename)
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(Colors::text())
                            .number_of_lines(1),
                    )
                    .child(
                        text(tile.detail)
                            .text_size(px(11.0))
                            .text_color(Colors::muted())
                            .number_of_lines(1),
                    ),
            );
        if has_file {
            open_area = open_area
                .cursor(Cursor::Pointer)
                .on_press(move || store::open_attachment(open_path_str.clone()));
        }

        let mut save_btn = view()
            .w(px(28.0))
            .h(px(28.0))
            .rounded(px(7.0))
            .items_center()
            .justify_center()
            .role(AccessibilityRole::Button)
            .label("Save…")
            .test_id(&format!("attachment-save-{msg_id}-{index}"))
            .child(icon(
                ICON_DOWNLOAD,
                15.0,
                if has_file {
                    Colors::glyph()
                } else {
                    Colors::faint()
                },
            ));
        if has_file {
            save_btn = save_btn
                .cursor(Cursor::Pointer)
                .hover(|st| st.bg(Colors::hover()))
                .active(|st| st.bg(Colors::pressed()))
                .on_press(move || store::save_attachment(save_path_str.clone(), save_name.clone()));
        }

        let mut tile_view = view()
            .min_w(px(190.0))
            .max_w(px(260.0))
            .pl(px(8.0))
            .pr(px(6.0))
            .py(px(6.0))
            .rounded(px(10.0))
            .bg(Colors::background())
            .border_1()
            .border_color(Colors::line())
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .test_id(&format!("attachment-{msg_id}-{index}"))
            .child(open_area)
            .child(save_btn);
        if !has_file {
            tile_view = tile_view.opacity(0.65);
        } else {
            tile_view = tile_view.hover(|st| st.bg(Colors::hover()));
        }

        wrap = wrap.child(tile_view);
    }

    wrap
}

// MARK: - Quick Reply

fn quick_reply_bar() -> View {
    let s = store::store();
    let qr = quick_reply_ui();
    let input_handle = element_ref();
    qr.input_ref.set(Some(input_handle));
    let has_text = computed(move || s.quick_reply.with(|q| !q.trim().is_empty()));
    let composing = signal(false);

    view()
        .px(px(14.0))
        .py(px(10.0))
        .border_t_1()
        .border_color(Colors::line())
        .bg(Colors::background())
        .flex_row()
        .items_end()
        .gap(px(8.0))
        // Bind ReplyBox send & Markdown formatting shortcuts only while Quick Reply has focus.
        .child(dynamic(move || {
            if s.quick_reply_focused.get() {
                let always = KeyOptions {
                    when: When::Always,
                    ..Default::default()
                };
                on_key_with("mod+enter", always, |_| store::send_quick_reply());
                on_key_with("mod+b", always, |_| apply_quick_reply_wrap("**"));
                on_key_with("mod+i", always, |_| apply_quick_reply_wrap("*"));
                on_key_with("mod+k", always, |_| apply_quick_reply_link());
                on_key_with("mod+shift+x", always, |_| apply_quick_reply_wrap("~~"));
                on_key_with("mod+e", always, |_| apply_quick_reply_wrap("`"));
            }
            None::<View>
        }))
        .child(
            input()
                .element_ref(&input_handle)
                .flex_1()
                .min_h(px(34.0))
                .max_h(px(120.0))
                .px(px(11.0))
                .py(px(7.0))
                .rounded(px(9.0))
                .bg(Colors::fill())
                .border_1()
                .border_color(Colors::card_border())
                .text_size(px(13.0))
                .text_color(Colors::text())
                .placeholder_color(Colors::placeholder_hsla)
                .placeholder("Quick reply…")
                .multiline(true)
                .submit_behavior(SubmitBehavior::Submit)
                .return_key_type(ReturnKeyType::Send)
                .value(move || s.quick_reply.get())
                .on_focus(move || s.quick_reply_focused.set(true))
                .on_blur(move || s.quick_reply_focused.set(false))
                .on_change(move |v: &str| s.quick_reply.set(v.to_owned()))
                .on_selection_change(move |sel: &Selection| {
                    qr.selection.set((sel.start, sel.end));
                })
                .on_composition_change(move |comp: &Composition| {
                    composing.set(comp.composing);
                })
                .on_submit(move |_: &str| {
                    if !composing.get_untracked() {
                        store::send_quick_reply();
                    }
                })
                .test_id("quick-reply-input"),
        )
        .child(
            icon_button(
                icons::OPEN_IN_NEW,
                15.0,
                Colors::glyph(),
                shortcuts::with_shortcut("Move to Compose Column", "mod+shift+o"),
                store::move_quick_reply_to_compose,
            )
            .test_id("quick-reply-move"),
        )
        // Filled only once there is something to send, like the chat composer's send arrow.
        .child(dynamic(move || {
            pill_button(Some(icons::SEND), "Send", has_text.get(), store::send_quick_reply)
        }))
}

// MARK: - Formatting helpers (ported from GPUI/src/format.rs & GPUI/src/model.rs)

fn sender_initials(msg: &Message, sender_name: &str) -> String {
    if !msg.avatar.initial.is_empty() {
        return msg.avatar.initial.clone();
    }
    sender_name
        .chars()
        .next()
        .unwrap_or('?')
        .to_uppercase()
        .to_string()
}

fn first_preview_line(msg: &Message) -> String {
    msg.text
        .as_deref()
        .and_then(|t| t.lines().map(str::trim).find(|line| !line.is_empty()))
        .unwrap_or("")
        .to_owned()
}

fn format_recipients(msg: &Message, own: &HashSet<String>) -> String {
    let mut out = String::new();
    for (label, list) in [("to", &msg.to), ("cc", &msg.cc)] {
        if list.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str(" · ");
        }
        out.push_str(label);
        out.push(' ');
        let names: Vec<String> = list
            .iter()
            .map(|a| {
                if own.contains(&a.normalized_email()) {
                    "me".to_owned()
                } else {
                    a.display_name().to_owned()
                }
            })
            .collect();
        out.push_str(&names.join(", "));
    }
    out
}

fn format_full_headers(msg: &Message) -> Vec<(&'static str, String)> {
    let join_addrs = |addrs: &[Address]| {
        addrs
            .iter()
            .map(Address::text)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut headers: Vec<(&'static str, String)> =
        [("From", &msg.from), ("To", &msg.to), ("Cc", &msg.cc)]
            .into_iter()
            .filter(|(_, addrs)| !addrs.is_empty())
            .map(|(label, addrs)| (label, join_addrs(addrs)))
            .collect();
    if msg.date.is_some() {
        headers.push(("Date", mailstream::full_date(msg.date.clone())));
    }
    headers
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PlainRun {
    Text(String),
    Quote(Vec<PlainRun>),
}

/// Splits a plain-text body into written content and folded quoted history / signature,
/// matching `GPUI/src/format.rs::fold`.
fn fold_plain(text: &str) -> (String, Option<String>) {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim_end();
        if line.is_empty() && lines.last().is_none_or(|last| last.is_empty()) {
            continue;
        }
        if let Some(last) = lines.last_mut()
            && is_hard_wrapped(last, line)
        {
            last.push(' ');
            last.push_str(line);
            continue;
        }
        lines.push(line.to_owned());
    }
    let history = (1..lines.len())
        .find(|&i| folds_at(&lines, i))
        .unwrap_or(lines.len());
    let mut cut = history;
    while cut > 1 && (lines[cut - 1].starts_with('>') || lines[cut - 1].is_empty()) {
        cut -= 1;
    }
    while cut < history && lines[cut].is_empty() {
        cut += 1;
    }
    let join = |part: &[String]| part.join("\n").trim_end().to_owned();
    let folded = join(&lines[cut..]);
    (join(&lines[..cut]), (!folded.is_empty()).then_some(folded))
}

fn is_hard_wrapped(line: &str, next: &str) -> bool {
    line.chars().count() >= 50
        && !line.starts_with(['>', ' ', '\t'])
        && !line.ends_with(['.', '!', '?', ':', ';', ')', '>'])
        && next.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '(')
}

fn folds_at(lines: &[String], index: usize) -> bool {
    let line = lines[index].trim_start();
    if is_fold_marker(line) {
        return true;
    }
    let lower = line.to_ascii_lowercase();
    if ["from:", "发件人:", "发件人："]
        .iter()
        .any(|p| lower.starts_with(p))
    {
        let found = lines[index + 1..]
            .iter()
            .map(|s| s.trim_start())
            .filter(|s| !s.is_empty())
            .take(3)
            .any(|next| {
                let next_lower = next.to_ascii_lowercase();
                [
                    "sent:",
                    "date:",
                    "发送时间:",
                    "发送时间：",
                    "日期:",
                    "日期：",
                ]
                .iter()
                .any(|p| next_lower.starts_with(p))
            });
        if found {
            return true;
        }
    }
    false
}

fn is_fold_marker(line: &str) -> bool {
    let lower = line.to_lowercase();
    let length = line.chars().count();
    (line.starts_with("On ") && line.ends_with("wrote:") && (13..=250).contains(&length))
        || (line.starts_with('在')
            && (line.ends_with("写道:") || line.ends_with("写道："))
            && length >= 5)
        || (line.starts_with("--") && {
            let inner = lower.trim_start_matches('-').trim_start();
            ["original message", "forwarded message"]
                .iter()
                .any(|title| {
                    inner
                        .strip_prefix(title)
                        .is_some_and(|rest| rest.trim_start().starts_with("--"))
                })
        })
        || (length >= 10 && line.chars().all(|c| c == '_'))
        || line == "--"
        || lower.starts_with("sent from my ")
        || lower.starts_with("get outlook for ")
}

fn plain_runs(text: &str) -> Vec<PlainRun> {
    fn flush(lines: &mut Vec<&str>, quote: bool, out: &mut Vec<PlainRun>) {
        let joined = lines.join("\n");
        lines.clear();
        let joined = joined.trim_end().trim_start_matches('\n');
        if !joined.is_empty() {
            out.push(if quote {
                PlainRun::Quote(plain_runs(joined))
            } else {
                PlainRun::Text(joined.to_owned())
            });
        }
    }
    let mut out = Vec::new();
    let mut lines = Vec::new();
    let mut quoting = false;
    for line in text.lines() {
        let quoted = line.strip_prefix('>');
        if quoted.is_some() != quoting {
            flush(&mut lines, quoting, &mut out);
            quoting = quoted.is_some();
        }
        lines.push(quoted.map_or(line, |rest| rest.strip_prefix(' ').unwrap_or(rest)));
    }
    flush(&mut lines, quoting, &mut out);
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TextSegment {
    Plain(String),
    Link { label: String, href: String },
}

/// Finds `http://`, `https://`, and bare email addresses in plain text so they render as
/// clickable links.
fn split_links(input: &str) -> Vec<TextSegment> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    let bytes = input.as_bytes();

    while cursor < input.len() {
        let rest = &input[cursor..];
        let next_url = rest
            .find("https://")
            .into_iter()
            .chain(rest.find("http://"))
            .min();
        let next_mail = find_email_span(rest);

        let choice = match (next_url, next_mail) {
            (Some(u), Some((ms, me))) if ms < u => Some((ms, me, true)),
            (Some(u), _) => {
                let end = scan_url_end(&rest[u..]);
                Some((u, u + end, false))
            }
            (None, Some((ms, me))) => Some((ms, me, true)),
            (None, None) => None,
        };

        let Some((rel_start, rel_end, is_email)) = choice else {
            out.push(TextSegment::Plain(rest.to_owned()));
            break;
        };

        if rel_start > 0 {
            out.push(TextSegment::Plain(rest[..rel_start].to_owned()));
        }
        let token = &rest[rel_start..rel_end];
        if token.is_empty() || (cursor + rel_end > bytes.len()) {
            out.push(TextSegment::Plain(rest[rel_start..].to_owned()));
            break;
        }
        let href = if is_email {
            format!("mailto:{token}")
        } else {
            token.to_owned()
        };
        out.push(TextSegment::Link {
            label: token.to_owned(),
            href,
        });
        cursor += rel_end;
    }

    if out.is_empty() {
        out.push(TextSegment::Plain(String::new()));
    }
    out
}

fn scan_url_end(s: &str) -> usize {
    let mut end = s
        .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
        .unwrap_or(s.len());
    while end > 0 {
        let last = s[..end].chars().next_back().unwrap();
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']') {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    end
}

fn find_email_span(s: &str) -> Option<(usize, usize)> {
    let mut search_from = 0;
    while let Some(rel_at) = s[search_from..].find('@') {
        let at = search_from + rel_at;
        let local_start = s[..at]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-')))
            .map_or(0, |i| i + 1);
        let domain_end = at
            + 1
            + s[at + 1..]
                .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-')))
                .unwrap_or(s.len() - at - 1);
        let local = &s[local_start..at];
        let mut domain = &s[at + 1..domain_end];
        let mut trimmed_end = domain_end;
        while domain.ends_with('.') {
            domain = &domain[..domain.len() - 1];
            trimmed_end -= 1;
        }
        if !local.is_empty()
            && domain.contains('.')
            && domain.rsplit('.').next().is_some_and(|tld| tld.len() >= 2)
        {
            return Some((local_start, trimmed_end));
        }
        search_from = at + 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_plain_separates_quoted_history_and_keeps_inline_quotes() {
        let reply = "Sounds good.\n\nOn Mon, Nov 10, 2026 at 9:00 AM Dan <dan@example.org> wrote:\n> Lunch?\n> Dan";
        let (written, quoted) = fold_plain(reply);
        assert_eq!(written, "Sounds good.");
        assert_eq!(
            quoted.as_deref(),
            Some("On Mon, Nov 10, 2026 at 9:00 AM Dan <dan@example.org> wrote:\n> Lunch?\n> Dan")
        );

        let inline = "Answers:\n\n> Ship Friday?\nYes.\n\nOn Mon, Dan wrote:\n> Ship Friday?";
        let (written, quoted) = fold_plain(inline);
        assert_eq!(written, "Answers:\n\n> Ship Friday?\nYes.");
        assert_eq!(quoted.as_deref(), Some("On Mon, Dan wrote:\n> Ship Friday?"));
    }

    #[test]
    fn plain_runs_handles_nested_quotes() {
        assert_eq!(
            plain_runs("Hi\n> One\n>> Two\nDone"),
            vec![
                PlainRun::Text("Hi".into()),
                PlainRun::Quote(vec![
                    PlainRun::Text("One".into()),
                    PlainRun::Quote(vec![PlainRun::Text("Two".into())]),
                ]),
                PlainRun::Text("Done".into()),
            ]
        );
    }

    #[test]
    fn split_links_extracts_urls_and_emails() {
        assert_eq!(
            split_links("See https://example.com/spec, or email ana@example.org."),
            vec![
                TextSegment::Plain("See ".into()),
                TextSegment::Link {
                    label: "https://example.com/spec".into(),
                    href: "https://example.com/spec".into(),
                },
                TextSegment::Plain(", or email ".into()),
                TextSegment::Link {
                    label: "ana@example.org".into(),
                    href: "mailto:ana@example.org".into(),
                },
                TextSegment::Plain(".".into()),
            ]
        );
    }
}
