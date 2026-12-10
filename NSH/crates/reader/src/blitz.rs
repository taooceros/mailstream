//! Blitz HTML email body renderer for `mailstream-nsh` (`FFI/src/html_page.rs`).
//!
//! Renders HTML mail on Blitz's dedicated worker thread into high-DPI RGBA tiles displayed as native
//! NSH `image(ImageSrc::rgba(...))` strips inside the reader's single `scroll()` container:
//! - Zero WebView process overhead and zero nested scroller conflicts on both macOS and Android.
//! - Inline cached images (`file://` inside `mail_html::inline_parts_folder()`).
//! - Dark-mode surface recolouring (`HtmlTheme`) with automatic white paper-sheet fallback when
//!   `page.paper()` reports an email cannot move to dark.
//! - Quoted history folding (`HtmlPart::Main` + lazy `HtmlPart::Quoted` behind the `•••` toggle).
//! - Engine-backed remote content policy (`mail.remote` + live `page.load_remote()` upgrade).
//! - Link clicks (`page.link_at` + `mailstream::is_mail_link`), hover pointer cursor, drag text
//!   selection + clipboard copy, and plain-text fallback on layout failure.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use mailstream::{HtmlPage, HtmlPart, HtmlTheme, HtmlTile};
use nsh_core::element::{ImageSrc, untracked};
use nsh_core::prelude::*;
use mailstream_nsh_core::design::{Colors, adaptive};
use mailstream_nsh_core::store;

/// Height of each rasterized Blitz tile in points (`256 pt` on mobile, `512 pt` on desktop),
/// matching `GPUI/src/blitz_body.rs`.
fn tile_height_pt() -> f32 {
    if os().is_desktop() { 512.0 } else { 256.0 }
}

/// Reader surface theme handed to both Blitz (`HtmlPage::themed`) and WebView (`mail_web_recolour`).
pub(crate) fn reader_html_theme(is_dark: bool) -> HtmlTheme {
    if is_dark {
        HtmlTheme {
            dark: true,
            surface: 0x231E1B,
            text: 0xF6EFE7,
            link: 0x0A84FF,
        }
    } else {
        HtmlTheme {
            dark: false,
            surface: 0xFFFDF9,
            text: 0x2B2420,
            link: 0x007AFF,
        }
    }
}

#[derive(Clone, PartialEq)]
struct RenderedTile {
    top: f32,
    width: f32,
    height: f32,
    src: ImageSrc,
}

thread_local! {
    static ACTIVE_SELECTION_PAGE: RefCell<Option<Arc<HtmlPage>>> = const { RefCell::new(None) };
}

fn set_active_selection(page: Arc<HtmlPage>) {
    ACTIVE_SELECTION_PAGE.with(|slot| {
        *slot.borrow_mut() = Some(page);
    });
}

fn clear_active_selection_if(page: &Arc<HtmlPage>) {
    ACTIVE_SELECTION_PAGE.with(|slot| {
        let mut guard = slot.borrow_mut();
        if guard.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, page)) {
            *guard = None;
        }
    });
}

/// Copies the active Blitz text selection (if any) to the system clipboard. Returns `true` if a
/// Blitz page held an active selection.
pub fn copy_active_selection() -> bool {
    let page = ACTIVE_SELECTION_PAGE.with(|slot| slot.borrow().clone());
    let Some(page) = page else {
        return false;
    };
    store::spawn_app(async move {
        if let Some(selected) = page.selected_text().await
            && !selected.is_empty()
        {
            let _ = set_clipboard_text(selected).await;
        }
    });
    true
}

/// Splits a page of height `total_height` points into vertical tile `(top, height)` strips.
fn tile_slices(total_height: f32, tile_pt: f32) -> Vec<(f32, f32)> {
    if !total_height.is_finite() || total_height <= 0.0 || tile_pt <= 0.0 {
        return Vec::new();
    }
    let count = (total_height / tile_pt).ceil() as usize;
    let mut slices = Vec::with_capacity(count);
    for idx in 0..count {
        let top = idx as f32 * tile_pt;
        let height = tile_pt.min(total_height - top);
        if height > 0.0 {
            slices.push((top, height));
        }
    }
    slices
}

/// Converts a Blitz tile (premultiplied 8-bit RGBA) into straight 8-bit RGBA for `ImageSrc::rgba`.
fn rgba_straight_pixels(tile: HtmlTile) -> (u32, u32, Vec<u8>) {
    let mut pixels = tile.pixels;
    for pixel in pixels.chunks_exact_mut(4) {
        let alpha = pixel[3];
        if alpha != 0 && alpha != 255 {
            let a16 = u16::from(alpha);
            let half = a16 / 2;
            for channel in &mut pixel[..3] {
                *channel = ((u16::from(*channel) * 255 + half) / a16).min(255) as u8;
            }
        }
    }
    (tile.width, tile.height, pixels)
}

/// Renders an HTML email message with Blitz (`HtmlPart::Main` + lazy `HtmlPart::Quoted` fold).
pub(crate) fn blitz_message_view(
    conv_id: String,
    msg_id: String,
    raw_html: String,
    plain_fallback: String,
) -> View {
    let s = store::store();
    let has_quoted = signal(false);
    let failed = signal(false);

    let msg_id_main = msg_id.clone();
    let msg_id_fold = msg_id.clone();
    let msg_id_fallback = msg_id.clone();
    let conv_main = conv_id.clone();
    let conv_quoted = conv_id.clone();
    let html_main = raw_html.clone();
    let html_quoted = raw_html;

    view()
        .w_full()
        .test_id(&format!("blitz-body-{msg_id}"))
        .child(dynamic(move || {
            if failed.get() {
                return crate::plain_message_view(msg_id_fallback.clone(), plain_fallback.clone())
                    .into_element();
            }

            let main_part = blitz_part_view(
                conv_main.clone(),
                msg_id_main.clone(),
                html_main.clone(),
                HtmlPart::Main,
                Some(has_quoted),
                Some(failed),
            );

            let conv_q = conv_quoted.clone();
            let msg_q = msg_id_fold.clone();
            let html_q = html_quoted.clone();

            view()
                .w_full()
                .child(main_part)
                .child(dynamic(move || {
                    if !has_quoted.get() {
                        return None;
                    }
                    let open = s.quotes_open.with(|set| set.contains(&msg_q));
                    let id_toggle = msg_q.clone();
                    let toggle = crate::fold_toggle_button(id_toggle.clone(), open, move || {
                        store::toggle_quotes(id_toggle.clone());
                    });

                    let mut block = view().w_full().items_start().child(toggle);
                    if open {
                        let quoted_part = blitz_part_view(
                            conv_q.clone(),
                            msg_q.clone(),
                            html_q.clone(),
                            HtmlPart::Quoted,
                            None,
                            None,
                        );
                        block = block.child(
                            view()
                                .w_full()
                                .mt(px(4.0))
                                .border_l(px(2.0))
                                .border_l_color(Colors::line())
                                .pl(px(12.0))
                                .child(quoted_part),
                        );
                    }
                    Some(block.into_element())
                }))
                .into_element()
        }))
}

fn blitz_part_view(
    conv_id: String,
    msg_id: String,
    raw_html: String,
    part: HtmlPart,
    has_quoted_out: Option<Signal<bool>>,
    failed_out: Option<Signal<bool>>,
) -> View {
    view().w_full().child(dynamic(move || {
        let is_dark = dark();
        let theme = reader_html_theme(is_dark);
        let initial_remote = untracked(|| store::remote_allowed(&conv_id));

        let page = HtmlPage::themed(raw_html.clone(), part, theme, initial_remote);
        let alive = Arc::new(AtomicBool::new(true));
        let generation = Arc::new(AtomicU64::new(0));
        let remote_enabled = Arc::new(AtomicBool::new(initial_remote));

        let page_cleanup = page.clone();
        let alive_cleanup = alive.clone();
        cleanup(move || {
            alive_cleanup.store(false, Ordering::SeqCst);
            clear_active_selection_if(&page_cleanup);
            page_cleanup.close();
        });

        let height = signal(px(if part == HtmlPart::Main { 80.0 } else { 40.0 }));
        let paper = signal(false);
        let tiles: Signal<Vec<RenderedTile>> = signal(Vec::new());
        let width_pt = signal(0.0_f32);
        let over_link = signal(false);
        let revision = signal(0_u64);

        // Initial metadata queries + late-content change watcher (images, stylesheets, web fonts).
        {
            let page_watch = page.clone();
            let alive_watch = alive.clone();
            spawn(async move {
                if let Some(on_paper) = page_watch.paper().await
                    && alive_watch.load(Ordering::SeqCst)
                {
                    paper.set(on_paper);
                }
                if let Some(quoted_sig) = has_quoted_out
                    && let Some(has_q) = page_watch.quoted().await
                    && alive_watch.load(Ordering::SeqCst)
                {
                    quoted_sig.set(has_q);
                }

                let mut version = 0_i64;
                while alive_watch.load(Ordering::SeqCst) {
                    let Some(next_version) = page_watch.changed(version).await else {
                        break;
                    };
                    if !alive_watch.load(Ordering::SeqCst) {
                        break;
                    }
                    version = next_version;
                    if let Some(on_paper) = page_watch.paper().await
                        && alive_watch.load(Ordering::SeqCst)
                    {
                        paper.set(on_paper);
                    }
                    revision.update(|r| *r = r.wrapping_add(1));
                }
            });
        }

        // React to remote-content permission flipping from false -> true without re-parsing HTML.
        {
            let conv_remote = conv_id.clone();
            let msg_remote = msg_id.clone();
            let page_remote = page.clone();
            let remote_flag = remote_enabled.clone();
            effect(move || {
                let allowed = store::remote_allowed(&conv_remote);
                if allowed && !remote_flag.swap(true, Ordering::SeqCst) {
                    if part == HtmlPart::Main {
                        store::set_message_remote_blocked(msg_remote.clone(), false);
                    }
                    page_remote.load_remote();
                }
            });
        }

        // Layout + tile rasterization effect triggered by width changes or page version updates.
        {
            let page_draw = page.clone();
            let alive_draw = alive.clone();
            let gen_draw = generation.clone();
            let msg_draw = msg_id.clone();
            let remote_flag = remote_enabled.clone();
            effect(move || {
                let w = width_pt.get();
                let _rev = revision.get();
                if w < 8.0 {
                    return;
                }
                let scale = pixel_ratio().clamp(1.0, 3.0);
                let my_gen = gen_draw.fetch_add(1, Ordering::SeqCst) + 1;
                let page_task = page_draw.clone();
                let alive_task = alive_draw.clone();
                let gen_task = gen_draw.clone();
                let msg_task = msg_draw.clone();
                let remote_task = remote_flag.clone();
                let tile_pt = tile_height_pt();

                spawn(async move {
                    let Some(size) = page_task
                        .layout_scaled(f64::from(w), f64::from(scale), 1.0)
                        .await
                    else {
                        if alive_task.load(Ordering::SeqCst)
                            && let Some(fail_sig) = failed_out
                        {
                            fail_sig.set(true);
                        }
                        return;
                    };
                    if !alive_task.load(Ordering::SeqCst)
                        || gen_task.load(Ordering::SeqCst) != my_gen
                    {
                        return;
                    }

                    let total_h = (size.height as f32).max(24.0);
                    if (height.get_untracked().0 - total_h).abs() >= 0.5 {
                        height.set(px(total_h));
                    }
                    if part == HtmlPart::Main {
                        let remote_now = remote_task.load(Ordering::SeqCst);
                        store::set_message_remote_blocked(msg_task, !remote_now && size.blocked);
                    }

                    let slices = tile_slices(size.height as f32, tile_pt);
                    if slices.is_empty() {
                        tiles.set(Vec::new());
                        return;
                    }

                    let mut rendered = Vec::with_capacity(slices.len());
                    for (idx, (top, h)) in slices.iter().copied().enumerate() {
                        let priority = if idx < 4 { 1 } else { 0 };
                        let Some(drawn) = page_task
                            .tile_scaled_prioritized(
                                f64::from(w),
                                f64::from(scale),
                                1.0,
                                f64::from(top),
                                f64::from(h),
                                priority,
                            )
                            .await
                        else {
                            return;
                        };
                        if !alive_task.load(Ordering::SeqCst)
                            || gen_task.load(Ordering::SeqCst) != my_gen
                        {
                            return;
                        }
                        if drawn.width == 0 || drawn.height == 0 {
                            continue;
                        }
                        let (px_w, px_h, pixels) = rgba_straight_pixels(drawn);
                        let src = ImageSrc::rgba(px_w, px_h, pixels)
                            .size(Size::new(px(w), px(h)));
                        rendered.push(RenderedTile {
                            top,
                            width: w,
                            height: h,
                            src,
                        });
                        // Publish incrementally for the first visible tiles, then commit the batch.
                        if idx == 0 || idx + 1 == slices.len() {
                            tiles.set(rendered.clone());
                        }
                    }
                });
            });
        }

        // Pointer interaction state: link clicks, hover cursor, and desktop drag-selection.
        let hover_inflight = Arc::new(AtomicBool::new(false));
        let drag_origin: Signal<Option<(f64, f64)>> = signal(None);
        let dragged = Arc::new(AtomicBool::new(false));
        let has_selection = Arc::new(AtomicBool::new(false));

        let page_press = page.clone();
        let dragged_press = dragged.clone();
        let page_move = page.clone();
        let hover_flag = hover_inflight.clone();
        let dragged_move = dragged.clone();
        let sel_move = has_selection.clone();
        let page_up = page.clone();
        let dragged_up = dragged.clone();
        let sel_up = has_selection.clone();

        let body_surface = view()
            .w_full()
            .h(move || height.get())
            .relative()
            .overflow_hidden()
            .cursor(move || {
                if over_link.get() {
                    Cursor::Pointer
                } else {
                    Cursor::Default
                }
            })
            .on_layout(move |bounds: &Bounds<Points>| {
                let next_w = bounds.size.width.0.floor();
                if next_w >= 8.0 && (width_pt.get_untracked() - next_w).abs() >= 1.0 {
                    width_pt.set(next_w);
                }
            })
            .on_press_down(move |ev: &PressEvent| {
                dragged.store(false, Ordering::SeqCst);
                drag_origin.set(Some((f64::from(ev.position.x.0), f64::from(ev.position.y.0))));
            })
            .on_mouse_move(move |ev: &MouseEvent| {
                let x = f64::from(ev.position.x.0);
                let y = f64::from(ev.position.y.0);
                if ev.pressed_button == Some(MouseButton::Left)
                    && let Some((ox, oy)) = drag_origin.get_untracked()
                    && ((x - ox).hypot(y - oy) > 4.0)
                {
                    dragged_move.store(true, Ordering::SeqCst);
                    let page_sel = page_move.clone();
                    let sel_flag = sel_move.clone();
                    spawn(async move {
                        let any = page_sel.select(ox, oy, x, y).await;
                        sel_flag.store(any, Ordering::SeqCst);
                        if any {
                            set_active_selection(page_sel);
                        }
                        revision.update(|r| *r = r.wrapping_add(1));
                    });
                    return;
                }
                if !os().is_desktop() || hover_flag.swap(true, Ordering::SeqCst) {
                    return;
                }
                let page_hover = page_move.clone();
                let flag = hover_flag.clone();
                spawn(async move {
                    let link = page_hover.link_at(x, y).await;
                    let valid = link.as_deref().is_some_and(mailstream::is_mail_link);
                    if over_link.get_untracked() != valid {
                        over_link.set(valid);
                    }
                    flag.store(false, Ordering::SeqCst);
                });
            })
            .on_mouse_leave(move |_: &MouseEvent| {
                if over_link.get_untracked() {
                    over_link.set(false);
                }
            })
            .on_mouse_up(move |_: &MouseEvent| {
                drag_origin.set(None);
                if !dragged_up.load(Ordering::SeqCst) && sel_up.swap(false, Ordering::SeqCst) {
                    let page_clr = page_up.clone();
                    clear_active_selection_if(&page_clr);
                    spawn(async move {
                        if page_clr.clear_selection().await {
                            revision.update(|r| *r = r.wrapping_add(1));
                        }
                    });
                }
            })
            .on_press(move |ev: &PressEvent| {
                if dragged_press.swap(false, Ordering::SeqCst) {
                    return;
                }
                let x = f64::from(ev.position.x.0);
                let y = f64::from(ev.position.y.0);
                let page_click = page_press.clone();
                spawn(async move {
                    if let Some(href) = page_click.link_at(x, y).await
                        && mailstream::is_mail_link(&href)
                    {
                        let _ = open_url(href).await;
                    }
                });
            })
            .child(dynamic(move || {
                let current = tiles.get();
                let mut stack = view().w_full().h(move || height.get()).relative();
                for tile in current {
                    stack = stack.child(
                        image(tile.src)
                            .absolute()
                            .left(px(0.0))
                            .top(px(tile.top))
                            .w(px(tile.width))
                            .h(px(tile.height)),
                    );
                }
                stack.into_element()
            }));

        view()
            .w_full()
            .rounded(move || if is_dark && paper.get() { px(10.0) } else { px(0.0) })
            .p(move || if is_dark && paper.get() { px(12.0) } else { px(0.0) })
            .bg(move || {
                if is_dark && paper.get() {
                    adaptive(0xFFFFFFFF, 0xFFFFFFFF)
                } else {
                    AdaptiveColor::TRANSPARENT
                }
            })
            .child(body_surface)
            .into_element()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba_straight_pixels_unpremultiplies_semitransparent_channels() {
        let tile = HtmlTile {
            width: 3,
            height: 1,
            pixels: vec![
                // Fully opaque: untouched
                120, 80, 40, 255, // Fully transparent: untouched
                0, 0, 0, 0, // 50% alpha (128): premultiplied 64 -> ~128 straight
                64, 32, 0, 128,
            ],
        };
        let (w, h, straight) = rgba_straight_pixels(tile);
        assert_eq!((w, h), (3, 1));
        assert_eq!(&straight[0..4], &[120, 80, 40, 255]);
        assert_eq!(&straight[4..8], &[0, 0, 0, 0]);
        assert_eq!(straight[8], 128);
        assert_eq!(straight[9], 64);
        assert_eq!(straight[10], 0);
        assert_eq!(straight[11], 128);
    }

    #[test]
    fn tile_slices_cover_exact_page_height() {
        assert!(tile_slices(0.0, 512.0).is_empty());
        assert!(tile_slices(-10.0, 512.0).is_empty());
        assert_eq!(tile_slices(120.0, 512.0), vec![(0.0, 120.0)]);
        assert_eq!(tile_slices(512.0, 512.0), vec![(0.0, 512.0)]);
        assert_eq!(
            tile_slices(1100.0, 512.0),
            vec![(0.0, 512.0), (512.0, 512.0), (1024.0, 76.0)]
        );
    }

    #[test]
    fn blitz_page_lays_out_detects_quotes_and_rasterizes_tile() {
        let html = r#"<!doctype html><html><body>
            <p>Hello from <strong>Blitz</strong> (<a href="https://example.org/docs">docs</a>).</p>
            <blockquote class="gmail_quote">Earlier message quote</blockquote>
        </body></html>"#;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(async {
            let page = HtmlPage::themed(
                html.to_owned(),
                HtmlPart::Main,
                reader_html_theme(false),
                false,
            );
            assert_eq!(page.quoted().await, Some(true));
            let size = page
                .layout_scaled(480.0, 2.0, 1.0)
                .await
                .expect("layout succeeds");
            assert!(size.height > 10.0, "expected positive height, got {}", size.height);
            assert!(!size.blocked);
            let tile = page
                .tile_scaled(480.0, 2.0, 1.0, 0.0, size.height)
                .await
                .expect("tile renders");
            assert!(tile.width > 0 && tile.height > 0);
            assert_eq!(
                tile.pixels.len(),
                (tile.width as usize) * (tile.height as usize) * 4
            );
            page.close();
        });
    }
}
