//! HTML mail bodies drawn by Blitz, the engine's renderer (`FFI/src/html_page.rs`): the reader's
//! default everywhere (the Mac can switch to `webview.rs`'s native `WKWebView`s, same calls).
//!
//! A page lives on the engine's pages thread: parsing, layout and drawing never touch this one,
//! which only asks for its height and for tiles, strips [`TILE`] points tall of RGBA pixels, for
//! the part of the body in or near the reader's viewport, and paints them as GPUI images. The body
//! is as tall as its page, so the reader scrolls over it as over text. As in Flutter's Blitz reader
//! (`Flutter/lib/ui/blitz_body.dart`): a click opens the link under it in the browser when the
//! engine's `is_mail_link` allows (http, https and mailto), a drag selects text and ⌘C (Ctrl+C)
//! copies it (a press in a body takes keyboard focus from a text field, as in a browser), and late
//! content (a remote image, a web font) lays the page out again. A page reads nothing from the web
//! until the reader lets it (`remote`, the engine's `mail.remote` or the person's go-ahead), and
//! says whether it held something back ([`blocked`]); letting a page read it later loads what it
//! held, without opening it again (MS-364). The page
//! takes the mail as the engine gave it; the rules every reader shares (quotes, inline images,
//! style, the mail's colours on the reader's surface) are the engine's (`FFI/src/mail_html.rs`).
//! Tiles are transparent where the mail paints nothing, so the surface under the body shows; a
//! page on paper ([`paper`]) is opaque white.
//!
//! Each frame starts with [`begin_frame`] (painted first, at the window root), which closes the
//! pages no placeholder rendered this frame ([`keep`]) and frees their tiles; [`paint`] draws one.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    App, Bounds, ClipboardItem, Corners, CursorStyle, DevicePixels, DispatchPhase, DynamicTexture, FocusHandle, Hitbox,
    HitboxBehavior, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, RenderImage, SharedString,
    Window, actions, point, px, size,
};
pub use mailstream::{HtmlPart, HtmlTheme};
use mailstream::{HtmlPage, HtmlTile, is_mail_link};

/// Tiles are this many points tall (`256 pt` on Android to halve per-tile raster time and memory,
/// `512 pt` on desktop).
#[cfg(target_os = "android")]
const TILE: f32 = 256.;
#[cfg(not(target_os = "android"))]
const TILE: f32 = 512.;

/// Tiles this many beyond the viewport are drawn ahead; past twice this they are freed.
#[cfg(target_os = "android")]
const AHEAD: usize = 2;
#[cfg(not(target_os = "android"))]
const AHEAD: usize = 1;

/// Maximum number of reusable `DynamicTexture` slots kept warm while scrolling (MS-450).
const TEXTURE_POOL_CAP: usize = 12;
actions!(mail_body, [CopyBody]);

/// ⌘C (Ctrl+C) copies the selection of a body while no text field has focus; a focused field's
/// own Copy (gpui-kit's, in its `Input` context) takes the keys. Without a context this binding
/// would outrank the field's: GPUI ranks a context-free binding at the focus's own depth, and this
/// one is bound after gpui-kit's, so Ctrl+C in a field copied nothing (MS-231).
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([gpui::KeyBinding::new(secondary!("c"), CopyBody, Some("MailBrowse && !Input && !ReplyBox && !SearchField"))]);
    cx.on_action(|_: &CopyBody, cx| copy_selection(cx));
}

#[derive(Clone)]
enum TileImage {
    Dynamic { texture: DynamicTexture, width: u32, height: u32 },
    Atlas(Arc<RenderImage>),
}

struct PooledTexture {
    texture: DynamicTexture,
    width: u32,
    height: u32,
}

struct Tile {
    image: TileImage,
    /// Points, in the layout it was drawn for.
    top: f32,
    width: f32,
    height: f32,
    generation: u64,
}

/// A finished layout: the width and scale it was made for and the page's height there.
#[derive(Clone, Copy, PartialEq)]
struct Layout {
    width: f32,
    scale: f32,
    base_zoom: f32,
    height: f32,
}

#[derive(Default)]
struct Entry {
    /// None while the body's inline images are read.
    page: Option<Arc<HtmlPage>>,
    /// The surface the page was opened for; another (the appearance changed) opens it again.
    theme: Option<HtmlTheme>,
    /// Whether the page may read the web, and whether it held back something it asked of it, as
    /// its latest layout says.
    remote: bool,
    blocked: bool,
    /// Whether the page is on paper, once it says.
    paper: Option<bool>,
    layout: Option<Layout>,
    /// The width, scale and base zoom a layout was last asked for.
    asked: Option<(f32, f32, f32)>,
    version: i64,
    /// Grows whenever drawn tiles go stale (a layout, a selection); a stale tile stays on screen
    /// until its replacement arrives, so nothing flashes.
    generation: u64,
    tiles: HashMap<usize, Tile>,
    /// The generation each tile being drawn was asked for in.
    drawing: HashMap<usize, u64>,
    /// Marked by [`keep`] during render so [`begin_frame`] retains the page even when a composited
    /// `gpui-fast` scroll layer skips calling [`paint`].
    live: bool,
    /// The pointer, in page points, while over the body; and whether a link lies under it.
    hovered: Option<Point<f32>>,
    asking_link: bool,
    over_link: bool,
    /// Where the left button went down, in page points, and whether it has moved since.
    press: Option<Point<f32>>,
    dragged: bool,
    pending_selection: Option<(Point<f32>, Point<f32>)>,
    selecting: bool,
    selected: bool,
    /// Whether the mail has quoted history its part leaves out or shows, once the page says.
    quoted: Option<bool>,
}

impl Drop for Entry {
    fn drop(&mut self) {
        if let Some(page) = &self.page {
            page.close();
        }
    }
}

#[derive(Default)]
struct Pages {
    entries: HashMap<SharedString, Entry>,
    /// Reusable `DynamicTexture` pool so scrolling overwrites existing GPU textures via
    /// `queue.write_texture` without allocating new `VkImage`s or fragmenting `WgpuAtlas`.
    pool: Vec<PooledTexture>,
    /// Atlas tile images no longer shown, freed from the sprite atlas at the next frame's start.
    retired_atlas: Vec<Arc<RenderImage>>,
}

impl Pages {
    fn retire_tile(&mut self, image: TileImage) {
        match image {
            TileImage::Dynamic { texture, width, height } => {
                if self.pool.len() < TEXTURE_POOL_CAP {
                    self.pool.push(PooledTexture { texture, width, height });
                } else {
                    texture.remove();
                }
            }
            TileImage::Atlas(image) => self.retired_atlas.push(image),
        }
    }

    fn take_pooled(&mut self, width: u32, height: u32) -> Option<DynamicTexture> {
        let idx = self.pool.iter().position(|slot| slot.width == width && slot.height == height)?;
        Some(self.pool.swap_remove(idx).texture)
    }
}

thread_local! {
    static PAGES: RefCell<Pages> = RefCell::default();
}

/// The page height of the body shown under `key`, once laid out.
pub fn height(key: &SharedString) -> Option<f32> {
    PAGES.with_borrow(|pages| pages.entries.get(key).and_then(|entry| entry.layout).map(|layout| layout.height))
}

/// Whether the body shown under `key` has quoted history (see [`HtmlPart`]), once its page says.
pub fn quoted(key: &SharedString) -> Option<bool> {
    PAGES.with_borrow(|pages| pages.entries.get(key).and_then(|entry| entry.quoted))
}

/// Whether the body shown under `key` is drawn on paper, as the mail wrote it on white: mail that
/// can't move to the dark surface (`FFI/src/mail_html/colours.rs`), which the reader shows on a
/// sheet. False until its page says.
pub fn paper(key: &SharedString) -> bool {
    PAGES.with_borrow(|pages| pages.entries.get(key).and_then(|entry| entry.paper).unwrap_or(false))
}

/// Whether a page of the message `id` (its body or its quoted history) holds back remote content
/// it asked for, as its latest layout says.
pub fn blocked(id: &str) -> bool {
    PAGES.with_borrow(|pages| {
        pages.entries.iter().any(|(key, entry)| {
            entry.blocked && key.strip_prefix(id).is_some_and(|rest| rest.is_empty() || rest == QUOTED)
        })
    })
}

/// What a message's id takes for the key of its quoted history's page.
pub const QUOTED: &str = "#quoted";

/// Marks the page under `key` as still rendered this frame, so [`begin_frame`] keeps it and its
/// tiles alive even if a composited `gpui-fast` scroll layer skips [`paint`].
pub fn keep(key: &SharedString) {
    PAGES.with_borrow_mut(|pages| {
        if let Some(entry) = pages.entries.get_mut(key) {
            entry.live = true;
        }
    });
}

/// Starts a frame of the window: closes the pages not kept by this frame's render and frees the
/// tiles no longer shown.
pub fn begin_frame(window: &mut Window) {
    let retired = PAGES.with_borrow_mut(|pages| {
        let mut to_retire = Vec::new();
        pages.entries.retain(|_, entry| {
            let keep = std::mem::take(&mut entry.live);
            if !keep {
                to_retire.extend(entry.tiles.drain().map(|(_, tile)| tile.image));
            }
            keep
        });
        for image in to_retire {
            pages.retire_tile(image);
        }
        // When no HTML pages remain open (e.g. back to inbox), release all pooled GPU textures.
        if pages.entries.is_empty() {
            for slot in pages.pool.drain(..) {
                slot.texture.remove();
            }
        }
        std::mem::take(&mut pages.retired_atlas)
    });
    for image in retired {
        window.drop_image(image).ok();
    }
}

/// The body's hitbox, for its pointer and its cursor (in the placeholder's prepaint).
pub fn prepaint(bounds: Bounds<Pixels>, window: &mut Window) -> Hitbox {
    window.insert_hitbox(bounds, HitboxBehavior::Normal)
}

/// Draws `part` of `html` under `key` at `bounds` on the surface `theme` describes, clipped to the
/// current content mask; a press in it moves keyboard focus to `focus` (the window's, out of any
/// text field). The page reads the web only with `remote`: turned on, the open page loads what it
/// held back; turned off, it opens again without.
#[allow(clippy::too_many_arguments)]
pub fn paint(
    key: &SharedString,
    html: &SharedString,
    part: HtmlPart,
    theme: HtmlTheme,
    remote: bool,
    base_zoom: f32,
    bounds: Bounds<Pixels>,
    hitbox: Hitbox,
    focus: &FocusHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let width = f32::from(bounds.size.width);
    let scale = window.scale_factor();
    let visible = bounds.intersect(&window.content_mask().bounds);
    let viewport = (f32::from(visible.top() - bounds.top()), f32::from(visible.bottom() - bounds.top()));
    let mut images = Vec::new();
    let over_link = PAGES.with_borrow_mut(|pages| {
        if pages.entries.get(key).is_some_and(|entry| entry.theme != Some(theme) || (entry.remote && !remote)) {
            let mut stale = pages.entries.remove(key).expect("the entry is there");
            for (_, tile) in stale.tiles.drain() {
                pages.retire_tile(tile.image);
            }
        }
        let mut evicted = Vec::new();
        let over_link = {
            let entry = pages.entries.entry(key.clone()).or_insert_with(|| {
                open(key, html, part, theme, remote, window, cx);
                let mut entry = Entry::default();
                entry.theme = Some(theme);
                entry.remote = remote;
                entry
            });
            if remote && !entry.remote {
                entry.remote = true;
                // A page still opening loads it once it is there (`open`).
                if let Some(page) = &entry.page {
                    page.load_remote();
                }
            }
            let Some(page) = entry.page.clone() else { return false };
            if entry.asked != Some((width, scale, base_zoom)) {
                entry.asked = Some((width, scale, base_zoom));
                lay_out(key, &page, width, scale, base_zoom, window, cx);
            }
            if let Some(layout) = entry.layout {
                update_tiles(key, &page, entry, layout, viewport, &mut evicted, window, cx);
            }
            let mut tiles: Vec<_> = entry.tiles.values().collect();
            tiles.sort_by_key(|tile| tile.generation);
            images.extend(tiles.into_iter().map(|tile| {
                let origin = bounds.origin + point(px(0.), px(tile.top));
                (Bounds::new(origin, size(px(tile.width), px(tile.height))), tile.image.clone())
            }));
            entry.over_link
        };
        for image in evicted {
            pages.retire_tile(image);
        }
        over_link
    });
    for (bounds, image) in images {
        match image {
            TileImage::Dynamic { texture, .. } => {
                window.paint_dynamic_texture(bounds, texture).ok();
            }
            TileImage::Atlas(image) => {
                window.paint_image(bounds, bounds, Corners::default(), image, 0, false).ok();
            }
        }
    }
    window.set_cursor_style(
        if over_link { CursorStyle::PointingHand } else { CursorStyle::IBeam },
        &hitbox,
    );
    listen(key, bounds, hitbox, focus.clone(), window);
}

/// Opens the body's page, which parses on the engine's pages thread, reading the web if `remote`.
fn open(key: &SharedString, html: &SharedString, part: HtmlPart, theme: HtmlTheme, remote: bool, window: &Window, cx: &App) {
    let key = key.clone();
    let page = HtmlPage::themed(html.to_string(), part, theme, remote);
    window
        .spawn(cx, async move |cx| {
            let opened = PAGES.with_borrow_mut(|pages| match pages.entries.get_mut(&key) {
                Some(entry) => {
                    entry.page = Some(page.clone());
                    // Let read the web while it was opening.
                    if entry.remote && !remote {
                        page.load_remote();
                    }
                    true
                }
                None => false,
            });
            if !opened {
                page.close();
                return;
            }
            cx.update(|window, _| window.refresh()).ok();
            if !ask_paper(&key, &page).await {
                return;
            }
            if part != HtmlPart::Whole {
                let quoted = page.quoted().await;
                if with_page(&key, &page, |entry| entry.quoted = quoted).is_none() {
                    return;
                }
                cx.update(|window, _| window.refresh()).ok();
            }
            // Late content (a remote image, a web font) changes the page: lay it out again.
            let mut version = 0;
            while let Some(changed) = page.changed(version).await {
                version = changed;
                let current = with_page(&key, &page, |entry| {
                    entry.version = changed;
                    entry.asked = None;
                });
                // A stylesheet that arrived can put the page on paper or take it off.
                if current.is_none() || !ask_paper(&key, &page).await {
                    return;
                }
                cx.update(|window, _| window.refresh()).ok();
            }
        })
        .detach();
}

/// Takes in whether `page` is on paper; false once the entry under `key` no longer shows it.
async fn ask_paper(key: &SharedString, page: &Arc<HtmlPage>) -> bool {
    let paper = page.paper().await;
    with_page(key, page, |entry| entry.paper = paper).is_some()
}

/// Runs `f` on the entry under `key` if it still shows `page`.
fn with_page<R>(key: &SharedString, page: &Arc<HtmlPage>, f: impl FnOnce(&mut Entry) -> R) -> Option<R> {
    PAGES.with_borrow_mut(|pages| {
        let entry = pages.entries.get_mut(key)?;
        entry.page.as_ref().is_some_and(|shown| Arc::ptr_eq(shown, page)).then(|| f(entry))
    })
}

fn lay_out(key: &SharedString, page: &Arc<HtmlPage>, width: f32, scale: f32, base_zoom: f32, window: &Window, cx: &App) {
    let (key, page) = (key.clone(), page.clone());
    window
        .spawn(cx, async move |cx| {
            let Some(size) = page.layout_scaled(f64::from(width), f64::from(scale), base_zoom).await else { return };
            let laid_out = with_page(&key, &page, |entry| {
                if entry.asked != Some((width, scale, base_zoom)) {
                    return false;
                }
                entry.layout = Some(Layout { width, scale, base_zoom, height: size.height as f32 });
                entry.blocked = size.blocked;
                entry.generation += 1;
                true
            });
            if laid_out == Some(true) {
                cx.update(|window, _| window.refresh()).ok();
            }
        })
        .detach();
}

/// Draws the tiles near the viewport that are missing or stale and frees those far from it.
#[allow(clippy::too_many_arguments)]
fn update_tiles(
    key: &SharedString,
    page: &Arc<HtmlPage>,
    entry: &mut Entry,
    layout: Layout,
    (top, bottom): (f32, f32),
    retired: &mut Vec<TileImage>,
    window: &Window,
    cx: &App,
) {
    let count = (layout.height / TILE).ceil() as usize;
    let ahead = TILE * AHEAD as f32;
    if count == 0 || bottom < top || bottom < -ahead || top > layout.height + ahead {
        // Out of view (another message's turn): keep nothing.
        retired.extend(entry.tiles.drain().map(|(_, tile)| tile.image));
        return;
    }
    let index = |y: f32| ((y / TILE).floor().max(0.) as usize).min(count - 1);
    let (keep_first, keep_last) = (index(top - 2. * ahead), index(bottom + 2. * ahead));
    entry.tiles.retain(|&i, tile| {
        let keep = (keep_first..=keep_last).contains(&i);
        if !keep {
            retired.push(tile.image.clone());
        }
        keep
    });
    for i in index(top - ahead)..=index(bottom + ahead) {
        let generation = entry.generation;
        if entry.tiles.get(&i).is_some_and(|tile| tile.generation == generation)
            || entry.drawing.get(&i) == Some(&generation)
        {
            continue;
        }
        let tile_top = i as f32 * TILE;
        let height = TILE.min(layout.height - tile_top);
        if height <= 0. {
            continue;
        }
        let in_viewport = tile_top + height > top && tile_top < bottom;
        entry.drawing.insert(i, generation);
        draw_tile(key, page, i, generation, layout, tile_top, height, in_viewport, window, cx);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_tile(
    key: &SharedString,
    page: &Arc<HtmlPage>,
    i: usize,
    generation: u64,
    layout: Layout,
    top: f32,
    height: f32,
    in_viewport: bool,
    window: &Window,
    cx: &App,
) {
    let (key, page) = (key.clone(), page.clone());
    let executor = cx.background_executor().clone();
    let priority = if in_viewport { 1 } else { 0 };
    window
        .spawn(cx, async move |cx| {
            let drawn = page
                .tile_scaled_prioritized(
                    f64::from(layout.width),
                    f64::from(layout.scale),
                    layout.base_zoom,
                    f64::from(top),
                    f64::from(height),
                    priority,
                )
                .await;
            let Some(drawn) = drawn else {
                cx.update(|window, _| {
                    let retry = with_page(&key, &page, |entry| {
                        if entry.drawing.get(&i) == Some(&generation) {
                            entry.drawing.remove(&i);
                        }
                        entry.tiles.get(&i).is_none_or(|current| current.generation < generation)
                    });
                    if retry == Some(true) {
                        window.refresh();
                    }
                })
                .ok();
                return;
            };
            let (px_width, px_height, pixels) = executor.spawn(async move { bgra_straight_pixels(drawn) }).await;
            cx.update(|window, _| {
                let still_needed = with_page(&key, &page, |entry| {
                    if entry.drawing.get(&i) == Some(&generation) {
                        entry.drawing.remove(&i);
                    }
                    entry.tiles.get(&i).is_none_or(|current| current.generation < generation)
                });
                if still_needed != Some(true) {
                    return;
                }
                let image = upload_tile_image(px_width, px_height, pixels, window);
                let old = with_page(&key, &page, |entry| {
                    let tile = Tile { image: image.clone(), top, width: layout.width, height, generation };
                    match entry.tiles.get(&i) {
                        Some(current) if current.generation >= generation => Some(image.clone()),
                        _ => entry.tiles.insert(i, tile).map(|old| old.image),
                    }
                });
                let retire = match old {
                    Some(retire) => retire,
                    None => Some(image),
                };
                if let Some(retire) = retire {
                    PAGES.with_borrow_mut(|pages| pages.retire_tile(retire));
                }
                window.refresh();
            })
            .ok();
        })
        .detach();
}

/// Uploads BGRA8 straight-alpha tile pixels into a pooled `DynamicTexture` (or allocates a new one),
/// falling back to a `RenderImage` atlas sprite only when no `DynamicTexturePlatform` is registered.
fn upload_tile_image(width: u32, height: u32, pixels: Vec<u8>, window: &mut Window) -> TileImage {
    let bytes_per_row = width.saturating_mul(4);
    let dev_size = size(DevicePixels(width as i32), DevicePixels(height as i32));
    if let Some(texture) = PAGES.with_borrow_mut(|pages| pages.take_pooled(width, height)) {
        let bounds = Bounds::new(point(DevicePixels(0), DevicePixels(0)), dev_size);
        if window.update_dynamic_texture(texture, bounds, &pixels, bytes_per_row).is_ok() {
            return TileImage::Dynamic { texture, width, height };
        }
        texture.remove();
    }
    match window.create_dynamic_texture(dev_size, &pixels, bytes_per_row) {
        Ok(texture) => TileImage::Dynamic { texture, width, height },
        Err(_) => TileImage::Atlas(render_image_from_bgra(width, height, pixels)),
    }
}

/// Converts a Blitz tile (premultiplied RGBA8) into tightly packed BGRA8 with straight alpha
/// off the UI thread.
fn bgra_straight_pixels(tile: HtmlTile) -> (u32, u32, Vec<u8>) {
    let mut pixels = tile.pixels;
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
        let alpha = pixel[3];
        if alpha != 0 && alpha != 255 {
            for channel in &mut pixel[..3] {
                *channel = ((*channel as u16 * 255 + alpha as u16 / 2) / alpha as u16).min(255) as u8;
            }
        }
    }
    (tile.width, tile.height, pixels)
}

fn render_image_from_bgra(width: u32, height: u32, pixels: Vec<u8>) -> Arc<RenderImage> {
    let buffer = image::RgbaImage::from_raw(width, height, pixels).expect("a tile is width × height RGBA pixels");
    Arc::new(RenderImage::new([image::Frame::new(buffer)]))
}

/// The pointer: links under it, clicks on them, drags that select; a press takes focus.
fn listen(key: &SharedString, bounds: Bounds<Pixels>, hitbox: Hitbox, focus: FocusHandle, window: &mut Window) {
    let local = move |position: Point<Pixels>| {
        point(f32::from(position.x - bounds.origin.x), f32::from(position.y - bounds.origin.y))
    };
    let (moved_key, moved_hitbox) = (key.clone(), hitbox.clone());
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble {
            return;
        }
        let at = local(event.position);
        let pressed = event.pressed_button == Some(MouseButton::Left);
        let hovered = moved_hitbox.is_hovered(window);
        let Some((page, ask, select)) = PAGES.with_borrow_mut(|pages| {
            let entry = pages.entries.get_mut(&moved_key)?;
            let page = entry.page.clone()?;
            entry.hovered = hovered.then_some(at);
            if !hovered && entry.over_link {
                entry.over_link = false;
                window.refresh();
            }
            let ask = hovered && !entry.asking_link;
            entry.asking_link |= ask;
            let select = match entry.press {
                Some(from) if pressed => {
                    entry.dragged = true;
                    entry.pending_selection = Some((from, at));
                    !std::mem::replace(&mut entry.selecting, true)
                }
                _ => false,
            };
            Some((page, ask, select))
        }) else {
            return;
        };
        if ask {
            ask_link(&moved_key, &page, window, cx);
        }
        if select {
            run_selection(&moved_key, &page, window, cx);
        }
    });

    let (down_key, down_hitbox) = (key.clone(), hitbox.clone());
    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble || event.button != MouseButton::Left || !down_hitbox.is_hovered(window) {
            return;
        }
        // Off a text field, so ⌘C reaches the body's `CopyBody` (`bind_keys`).
        window.focus(&focus, cx);
        let at = local(event.position);
        let clicks = event.click_count;
        let (cleared, multi_click_page) = PAGES.with_borrow_mut(|pages| {
            // One selection in the window: a press in any body ends the others'.
            let mut cleared = Vec::new();
            let mut target_page = None;
            for (key, entry) in pages.entries.iter_mut() {
                if *key == down_key {
                    if clicks >= 2 {
                        entry.press = None;
                        entry.dragged = true;
                        target_page = entry.page.clone();
                    } else {
                        entry.press = Some(at);
                        entry.dragged = false;
                    }
                }
                if std::mem::take(&mut entry.selected)
                    && (*key != down_key || clicks < 2)
                    && let Some(page) = entry.page.clone()
                {
                    cleared.push((key.clone(), page));
                }
            }
            (cleared, target_page)
        });
        for (key, page) in cleared {
            window
                .spawn(cx, async move |cx| {
                    if page.clear_selection().await {
                        with_page(&key, &page, |entry| entry.generation += 1);
                        cx.update(|window, _| window.refresh()).ok();
                    }
                })
                .detach();
        }
        if clicks >= 2
            && let Some(page) = multi_click_page
        {
            let key = down_key.clone();
            window
                .spawn(cx, async move |cx| {
                    let selected = if clicks >= 3 {
                        page.select_block_at(f64::from(at.x), f64::from(at.y)).await
                    } else {
                        page.select_word_at(f64::from(at.x), f64::from(at.y)).await
                    };
                    with_page(&key, &page, |entry| {
                        entry.selected = selected;
                        entry.generation += 1;
                    });
                    cx.update(|window, _| window.refresh()).ok();
                })
                .detach();
        }
    });

    let up_key = key.clone();
    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
            return;
        }
        let at = local(event.position);
        let Some(page) = PAGES.with_borrow_mut(|pages| {
            let entry = pages.entries.get_mut(&up_key)?;
            entry.press.take()?;
            let clicked = !std::mem::take(&mut entry.dragged) && hitbox.is_hovered(window);
            entry.page.clone().filter(|_| clicked)
        }) else {
            return;
        };
        window
            .spawn(cx, async move |cx| {
                if let Some(link) = page.link_at(f64::from(at.x), f64::from(at.y)).await
                    && is_mail_link(&link)
                {
                    cx.update(|_, cx| cx.open_url(&link)).ok();
                }
            })
            .detach();
    });
}

/// Whether a link lies under the pointer; one question in flight, the latest position wins.
fn ask_link(key: &SharedString, page: &Arc<HtmlPage>, window: &Window, cx: &App) {
    let (key, page) = (key.clone(), page.clone());
    window
        .spawn(cx, async move |cx| {
            let mut asked = None;
            loop {
                let Some(Some(at)) = with_page(&key, &page, |entry| entry.hovered) else { break };
                if asked == Some(at) {
                    break;
                }
                asked = Some(at);
                let over = page.link_at(f64::from(at.x), f64::from(at.y)).await.is_some_and(|link| is_mail_link(&link));
                let changed = with_page(&key, &page, |entry| std::mem::replace(&mut entry.over_link, over) != over);
                if changed == Some(true) {
                    cx.update(|window, _| window.refresh()).ok();
                }
            }
            with_page(&key, &page, |entry| entry.asking_link = false);
        })
        .detach();
}

/// Selects from the press to the pointer; one selection in flight, the drag's latest point wins.
fn run_selection(key: &SharedString, page: &Arc<HtmlPage>, window: &Window, cx: &App) {
    let (key, page) = (key.clone(), page.clone());
    window
        .spawn(cx, async move |cx| {
            while let Some(Some((from, to))) = with_page(&key, &page, |entry| entry.pending_selection.take()) {
                let selected =
                    page.select(f64::from(from.x), f64::from(from.y), f64::from(to.x), f64::from(to.y)).await;
                // Draw the tiles again: the shown ones stay until replaced.
                with_page(&key, &page, |entry| {
                    entry.selected = selected;
                    entry.generation += 1;
                });
                cx.update(|window, _| window.refresh()).ok();
            }
            with_page(&key, &page, |entry| entry.selecting = false);
        })
        .detach();
}

/// Copies the selected content (both clean plain text and semantic HTML) of the body that has a
/// selection, if any.
fn copy_selection(cx: &mut App) {
    let page = PAGES.with_borrow(|pages| {
        pages.entries.values().find(|entry| entry.selected).and_then(|entry| entry.page.clone())
    });
    let Some(page) = page else { return };
    cx.spawn(async move |cx| {
        let selected = if cfg!(any(test, feature = "shots")) {
            futures::executor::block_on(page.selected_content())
        } else {
            page.selected_content().await
        };
        if let Some(selected) = selected {
            cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string_with_html(selected.text, selected.html)));
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use gpui::component::input::{Input, InputState};
    use gpui::{
        AppContext as _, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render, Styled, TestAppContext,
        Window, div,
    };

    /// A text field in the main window's key context, where the search box sits.
    struct Host(Entity<InputState>);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().key_context(crate::state::BROWSE_CONTEXT).size_full().child(Input::new(&self.0))
        }
    }

    /// ⌘C (Ctrl+C) in a focused text field copies the field's selection: `CopyBody` leaves it the
    /// keys (MS-231).
    #[gpui::test]
    fn copy_in_a_text_field_copies_the_field(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui::init(cx);
            crate::design::sync_kit_theme(gpui::WindowAppearance::Light, cx);
            super::bind_keys(cx);
        });
        let (host, cx) =
            cx.add_window_view(|window, cx| Host(cx.new(|cx| InputState::new(window, cx).default_value("in the field"))));
        let field = host.read_with(cx, |host, _| host.0.clone());
        field.update_in(cx, |field, window, cx| field.focus(window, cx));
        cx.run_until_parked();
        cx.simulate_keystrokes(secondary!("a"));
        cx.simulate_keystrokes(secondary!("c"));
        cx.run_until_parked();
        assert_eq!(cx.read_from_clipboard().and_then(|item| item.text()).as_deref(), Some("in the field"));
    }

    #[gpui::test]
    fn copy_body_writes_html_and_plain_text_to_clipboard(cx: &mut TestAppContext) {
        struct BodyHost(gpui::FocusHandle);
        impl Render for BodyHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().key_context(crate::state::BROWSE_CONTEXT).track_focus(&self.0).size_full()
            }
        }
        cx.update(|cx| {
            gpui::init(cx);
            crate::design::sync_kit_theme(gpui::WindowAppearance::Light, cx);
            super::bind_keys(cx);
        });
        let (host, cx) = cx.add_window_view(|_, cx| BodyHost(cx.focus_handle()));
        host.update_in(cx, |host, window, cx| window.focus(&host.0, cx));
        cx.run_until_parked();

        let page = mailstream::HtmlPage::new(
            r#"<h2 style="margin:0">Update</h2><p style="margin:0">Hello <strong>Alice</strong></p>"#.to_string(),
        );
        let size = futures::executor::block_on(page.layout(400.0, 1.0)).expect("layout");
        assert!(futures::executor::block_on(page.select(6.0, 10.0, 390.0, size.height - 6.0)));
        let key: gpui::SharedString = "test-copy-body".into();
        let mut entry = super::Entry::default();
        entry.page = Some(page);
        entry.selected = true;
        entry.live = true;
        super::PAGES.with_borrow_mut(|pages| {
            pages.entries.insert(key.clone(), entry);
        });

        cx.simulate_keystrokes(secondary!("c"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let copied = loop {
            cx.run_until_parked();
            if let Some(item) = cx.read_from_clipboard() {
                break item;
            }
            assert!(std::time::Instant::now() < deadline, "clipboard populated");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(copied.text().as_deref(), Some("Update\n\nHello Alice"));
        let html = copied.html().expect("html on clipboard");
        assert!(html.contains("<h2>Update</h2>"), "got: {html}");
        assert!(html.contains("<strong>Alice</strong>"), "got: {html}");

        super::PAGES.with_borrow_mut(|pages| {
            pages.entries.remove(&key);
        });
    }

    /// Continuous scrolling promotes the reader to a `gpui-fast` scroll layer whose composited
    /// frames skip painting children; `keep` during render must retain the Blitz page and its
    /// tiles across composited frames, while stopping render must still close the page (MS-410).
    #[gpui::test]
    fn continuous_scroll_keeps_blitz_page_alive_and_advances(cx: &mut TestAppContext) {
        use gpui::{
            ScrollDelta, ScrollEvent, ScrollHandle, SharedString, StatefulInteractiveElement as _, TouchPhase, canvas,
            point, px,
        };

        struct ScrollHost {
            key: SharedString,
            html: SharedString,
            scroll: ScrollHandle,
            focus: gpui::FocusHandle,
            show: bool,
        }

        impl Render for ScrollHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let root = div()
                    .relative()
                    .size_full()
                    .bg(gpui::white())
                    .child(canvas(|_, _, _| {}, |_, _, window, _| super::begin_frame(window)).absolute().size_0());
                if !self.show {
                    return root;
                }
                let key = self.key.clone();
                let html = self.html.clone();
                let focus = self.focus.clone();
                super::keep(&key);
                let height = super::height(&key).unwrap_or(40.);
                let theme = super::HtmlTheme { dark: false, surface: 0xffffff, text: 0x111111, link: 0x0066cc };
                root.child(
                    div()
                        .id("reader")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .child(
                            canvas(
                                |bounds, window, _| super::prepaint(bounds, window),
                                move |bounds, hitbox, window, cx| {
                                    super::paint(
                                        &key,
                                        &html,
                                        super::HtmlPart::Main,
                                        theme,
                                        false,
                                        1.0,
                                        bounds,
                                        hitbox,
                                        &focus,
                                        window,
                                        cx,
                                    )
                                },
                            )
                            .w_full()
                            .h(px(height)),
                        ),
                )
            }
        }

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui::init(cx);
            crate::design::sync_kit_theme(gpui::WindowAppearance::Light, cx);
        });
        let mut html = String::new();
        for i in 0..80 {
            html.push_str(&format!("<p style=\"margin:0 0 24px 0\">Line {i}: scrolling test content</p>"));
        }
        let key: SharedString = "test-continuous-scroll".into();
        let scroll = ScrollHandle::new();
        let (host, cx) = cx.add_window_view({
            let key = key.clone();
            let html = SharedString::from(html);
            let scroll = scroll.clone();
            move |_, cx| ScrollHost { key, html, scroll, focus: cx.focus_handle(), show: true }
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let laid_out_height = loop {
            cx.run_until_parked();
            if let Some(h) = super::height(&key)
                && h > 1500.
            {
                break h;
            }
            assert!(std::time::Instant::now() < deadline, "blitz layout completed");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        host.update_in(cx, |_, _, cx| cx.notify());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let ready = super::PAGES.with_borrow(|pages| {
                pages.entries.get(&key).is_some_and(|e| !e.tiles.is_empty() && e.drawing.is_empty())
            });
            if ready {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "initial blitz tiles drawn");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let initial_page = super::PAGES.with_borrow(|pages| pages.entries.get(&key).and_then(|e| e.page.clone())).unwrap();

        // Simulate 40 consecutive scroll frames (1600px, spanning composited frames and overscan repaints).
        for step in 1..=40 {
            cx.update(|window, cx| {
                window.dispatch_event(
                    gpui::PlatformInput::Scroll(ScrollEvent {
                        position: point(px(200.), px(200.)),
                        delta: ScrollDelta::Pixels(point(px(0.), px(-40.))),
                        touch_phase: TouchPhase::Moved,
                        ..Default::default()
                    }),
                    cx,
                );
            });
            cx.run_until_parked();
            let current_height = super::height(&key);
            let current_offset = f32::from(scroll.offset().y);
            assert_eq!(
                current_height,
                Some(laid_out_height),
                "step {step}: blitz page height lost during scroll, offset={current_offset}"
            );
            assert!(
                current_offset <= -40. * step as f32 + 1.,
                "step {step}: scroll offset did not advance: {current_offset}"
            );
        }
        let composited = cx.update(|window, _| window.layout_stats().layer_frames_composited);
        assert!(composited > 0, "reader should exercise gpui-fast scroll layer compositing");
        let final_page = super::PAGES.with_borrow(|pages| pages.entries.get(&key).and_then(|e| e.page.clone())).unwrap();
        assert!(std::sync::Arc::ptr_eq(&initial_page, &final_page), "blitz page was closed and reopened during scroll");

        // Closing the reader (no longer calling `keep`) frees the page on the next frame.
        host.update_in(cx, |host, _, cx| {
            host.show = false;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(super::height(&key), None, "closing the placeholder must free the blitz page");
    }
}
