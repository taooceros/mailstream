//! Mail HTML laid out and drawn by Blitz (MS-147), the reader's default renderer (MS-166) beside
//! WebKit. Every page lives on one thread of its own: parsing,
//! styling, layout and drawing never touch the front end's UI thread, which only asks for a
//! page's height and for tiles, strips of RGBA pixels it shows as they scroll into view.
//!
//! Mail safety: Blitz runs no scripts, follows no `<meta refresh>` and opens nothing on a click
//! (the front end asks [`HtmlPage::link_at`] and opens the link itself when
//! [`crate::is_mail_link`] allows). Frames and plug-ins are removed before anything is fetched. A
//! page reads what WebKit's view does, anonymously: `data:` and `https:` raster images, the
//! inline parts in the engine's cache that its bodies name by `file:` URL
//! ([`mail_html::inline_part`]), `https:` stylesheets (linked, and what those and the mail's own
//! styles `@import`, one level deep) and the `https:` and `data:` web fonts they name; no other
//! file. SVG is off, as its renderer would read files an SVG's `<image>` names. A page of mail whose
//! senders aren't known (`mail.remote`) reads nothing from the web until the reader lets it
//! ([`HtmlPage::load_remote`], MS-364). The reader's style sheet and where quoted history starts
//! are the rules every reader shares (`mail_html.rs`).
//!
//! Web fonts (MS-164) never hold a page back: it lays out and draws in system fonts at once, and a
//! font arriving later lays it out again, unless it comes [`LATE`] after the page was first shown,
//! when it only goes to the cache for the next open. A page reads only the font files whose
//! `unicode-range` covers some of its text (Blitz would read every one a stylesheet names: 54 for
//! two weights of Google Sans), at most [`MAX_FONTS`]. Stylesheets and fonts are kept in a cache on
//! disk for as long as their answers allow ([`ResourceCache`]), and each page registers its fonts
//! in a copy of its own of the system font collection, so one mail's font never changes another's.
use std::cell::RefCell;
use std::cmp::Ordering as CmpOrdering;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyrender::{PaintScene as _, render_to_buffer};
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::{BaseDocument, DocumentConfig, FontContext, NodeId, QualName, local_name, ns};
use blitz_html::DocumentHtmlParser;
use blitz_paint::paint_scene;
use blitz_traits::net::{Bytes, NetHandler, NetProvider, Request, Url};
use blitz_traits::shell::{ColorScheme, ShellProvider, Viewport};
use futures_channel::oneshot;
use mailstream_engine::avatars::web::{Browser, Web};
use peniko::kurbo::Rect;
use peniko::{Color, Fill};
use sha2::{Digest, Sha256};
use style::values::specified::box_::{DisplayInside, DisplayOutside};

use crate::mail_html::{self, HtmlTheme};
use crate::mail_html::colours::{self, Rgba};

/// The reader's look over the mail's own styles (`mail_html.rs`, as WebKit's and WebView2's views
/// apply it): the document is as tall as its content, so nothing sizes from the viewport.
static MAIL_CSS: LazyLock<String> = LazyLock::new(mail_html::blitz_css);

/// Elements whose content would come from elsewhere: removed right after parsing, their requests
/// dropped unanswered.
const REMOVED: &str = "iframe, frame, frameset, object, embed";

/// Linked stylesheets: kept (Blitz attaches what they load to them); `https:` ones are read.
const LINKS: &str = "link[href]";

/// Elements whose `background` attribute is an image, which HTML maps to `background-image`; Blitz
/// maps no `background` attribute (only `bgcolor`), and mail built for Outlook draws its hero and
/// listing photos this way: Zillow's photos stayed their gray placeholder (MS-162).
const BACKGROUNDS: &str = "body[background], table[background], thead[background], tbody[background], \
    tfoot[background], tr[background], td[background], th[background]";

/// Marks each [`BACKGROUNDS`] element for the rule that gives it its image.
const BACKGROUND_MARK: &str = "data-mailstream-background";

/// The elements [`wrap_loose_table_parts`] stands in for CSS's anonymous table cells and rows
/// with.
const LOOSE_CELL: &str = "mailstream-cell";
const LOOSE_ROW: &str = "mailstream-row";

/// What a mail's relative URLs resolve against. Blitz panics on a URL it can't resolve, and its
/// default base (`data:`) resolves none: a Google security alert's protocol-relative font link
/// (`//fonts.googleapis.com/…`) brought the page down (MS-161). Nothing is fetched from this
/// scheme, so `//host/…` and `logo.png` load nothing, as in WebKit's view, which has no base.
const BASE_URL: &str = "mailstream-body:///";

/// The viewport's height in points; only `vh` units read it, since pages are as tall as their content.
const VIEWPORT_HEIGHT: f64 = 800.0;

/// The width a page's colours are first worked out at, before the reader lays it out.
const RECOLOUR_WIDTH: u32 = 600;

/// Content wider than the page zooms out to fit, down to this.
const MIN_ZOOM: f32 = 0.3;

/// The most of a remote image read; a larger one is not shown.
const IMAGE_CAP: usize = 16 << 20;

/// The most of a stylesheet read, and of a font file; a larger one is not applied.
const SHEET_CAP: usize = 512 << 10;
const FONT_CAP: usize = 2 << 20;

/// The most stylesheets (linked and imported) and remote font files one page reads.
const MAX_SHEETS: usize = 8;
const MAX_FONTS: usize = 8;

/// A font arriving this long after its page was first laid out only goes to the cache: swapping
/// it in would move text the reader has started on.
const LATE: Duration = Duration::from_secs(3);

/// How long a stylesheet or font is kept when its answer doesn't say.
const DEFAULT_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);

/// The most the stylesheet and font cache keeps on disk, and in memory.
const CACHE_CAP: u64 = 50 << 20;
const MEMORY_CAP: usize = 16 << 20;

/// A page's size at the width it was laid out for, in points, and its version, which grows each
/// time late content (an image) changes it; `blocked`: whether it holds back remote content it
/// asked for (a page opened without `remote`) until [`HtmlPage::load_remote`].
#[derive(Clone, Debug, uniffi::Record)]
pub struct HtmlSize {
    pub height: f64,
    pub version: i64,
    pub blocked: bool,
}

/// `width` × `height` pixels, RGBA, 8 bits each, row by row, alpha premultiplied: opaque on white
/// for a page without a [`HtmlTheme`] or on paper, transparent where a themed page paints nothing.
#[derive(Clone, Debug, uniffi::Record)]
pub struct HtmlTile {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// The active selection of a page as clean plain text and semantic HTML.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct HtmlSelection {
    pub text: String,
    pub html: String,
}

/// Which part of a mail a page shows. Quoted history (where [`mail_html::QUOTES`] says it starts)
/// folds behind a toggle in the readers: a `Main` page leaves the quotes out, and a `Quoted` page
/// of the same HTML shows only them when the toggle opens. Mail that is nothing but quotes stays
/// whole in its `Main` page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum HtmlPart {
    Whole,
    Main,
    Quoted,
}

/// One mail body. Calls queue on the pages' thread and answer in order; [`HtmlPage::close`] (or
/// dropping the page) frees it.
#[derive(uniffi::Object)]
pub struct HtmlPage {
    id: u64,
}

#[uniffi::export]
impl HtmlPage {
    /// Starts parsing `html` on the pages' thread; returns at once.
    #[uniffi::constructor]
    pub fn new(html: String) -> Arc<Self> {
        Self::open(html, HtmlPart::Whole, None, true, RESOURCES.clone())
    }

    /// A page of one [`HtmlPart`] of `html`, parsed on the pages' thread; returns at once.
    #[uniffi::constructor]
    pub fn part(html: String, part: HtmlPart) -> Arc<Self> {
        Self::open(html, part, None, true, RESOURCES.clone())
    }

    /// A page of one [`HtmlPart`] of `html` on the surface `theme` describes, parsed on the
    /// pages' thread; returns at once. Without `remote` (the conversation's senders aren't known,
    /// `mail.remote`) it reads nothing from the web until [`HtmlPage::load_remote`] (MS-364).
    #[uniffi::constructor]
    pub fn themed(html: String, part: HtmlPart, theme: HtmlTheme, remote: bool) -> Arc<Self> {
        Self::open(html, part, Some(theme), remote, RESOURCES.clone())
    }

    /// Reads the remote images, stylesheets and fonts a page opened without `remote` held back,
    /// and what it asks for from now on; the page lays out again as they arrive.
    pub fn load_remote(&self) {
        send(Job::LoadRemote { id: self.id });
    }

    /// Whether a themed page is drawn as the mail wrote it, on white (dark mode, for mail that
    /// can't move to the surface: `mail_html::colours`), which the reader shows as a sheet. It
    /// can change when a stylesheet arrives, with the page's version. `None` once closed.
    pub async fn paper(&self) -> Option<bool> {
        let (reply, answer) = oneshot::channel();
        send(Job::Paper { id: self.id, reply });
        answer.await.ok().flatten()
    }

    /// Whether the mail has quoted history this page's part left out (`Main`) or shows
    /// (`Quoted`); false for mail that is nothing but quotes. `None` once closed.
    pub async fn quoted(&self) -> Option<bool> {
        let (reply, answer) = oneshot::channel();
        send(Job::Quoted { id: self.id, reply });
        answer.await.ok().flatten()
    }

    /// Lays the page out `width` points wide for `scale` pixels per point (unless it already
    /// is) and gives its height. `None` once closed.
    pub async fn layout(&self, width: f64, scale: f64) -> Option<HtmlSize> {
        self.layout_scaled(width, scale, 1.0).await
    }

    /// Like [`HtmlPage::layout`], starting from `base_zoom` (for mobile typography and Android
    /// `fontScale`) before fitting wider fixed-width content down to the viewport.
    pub async fn layout_scaled(&self, width: f64, scale: f64, base_zoom: f32) -> Option<HtmlSize> {
        let (reply, answer) = oneshot::channel();
        send(Job::Layout { id: self.id, width, scale, base_zoom, reply });
        answer.await.ok().flatten()
    }

    /// The part of the page from `top` down `height` points, laid out `width` points wide, in
    /// pixels at `scale` per point. `None` once closed.
    pub async fn tile(&self, width: f64, scale: f64, top: f64, height: f64) -> Option<HtmlTile> {
        self.tile_scaled(width, scale, 1.0, top, height).await
    }

    /// Like [`HtmlPage::tile`], with `base_zoom` matching [`HtmlPage::layout_scaled`].
    pub async fn tile_scaled(&self, width: f64, scale: f64, base_zoom: f32, top: f64, height: f64) -> Option<HtmlTile> {
        self.tile_scaled_prioritized(width, scale, base_zoom, top, height, 1).await
    }

    /// Like [`HtmlPage::tile_scaled`], with `priority` (`1` = visible in viewport, `0` = prefetch).
    pub async fn tile_scaled_prioritized(
        &self,
        width: f64,
        scale: f64,
        base_zoom: f32,
        top: f64,
        height: f64,
        priority: u8,
    ) -> Option<HtmlTile> {
        let (reply, answer) = oneshot::channel();
        send(Job::Tile { id: self.id, width, scale, base_zoom, top, height, priority, reply });
        answer.await.ok().flatten()
    }

    /// The `href` of the link at (`x`, `y`) points from the page's top left, as the mail wrote it.
    /// The caller decides whether to open it.
    pub async fn link_at(&self, x: f64, y: f64) -> Option<String> {
        let (reply, answer) = oneshot::channel();
        send(Job::LinkAt { id: self.id, x, y, reply });
        answer.await.ok().flatten()
    }

    /// Selects the text from the point a drag started at to where it is now (points from the
    /// page's top left). Snaps drag endpoints on padding, margins or inline spans to the nearest
    /// text position. Whether any text is selected.
    pub async fn select(&self, from_x: f64, from_y: f64, to_x: f64, to_y: f64) -> bool {
        let (reply, answer) = oneshot::channel();
        send(Job::Select { id: self.id, from: (from_x, from_y), to: (to_x, to_y), reply });
        answer.await.unwrap_or(false)
    }

    /// Selects the word at (`x`, `y`) points from the page's top left (double-click). Whether any
    /// text is selected.
    pub async fn select_word_at(&self, x: f64, y: f64) -> bool {
        let (reply, answer) = oneshot::channel();
        send(Job::SelectWordAt { id: self.id, at: (x, y), reply });
        answer.await.unwrap_or(false)
    }

    /// Selects the inline text block/paragraph at (`x`, `y`) points from the page's top left
    /// (triple-click). Whether any text is selected.
    pub async fn select_block_at(&self, x: f64, y: f64) -> bool {
        let (reply, answer) = oneshot::channel();
        send(Job::SelectBlockAt { id: self.id, at: (x, y), reply });
        answer.await.unwrap_or(false)
    }

    /// Selects all visible text in the page. Whether any text is selected.
    pub async fn select_all(&self) -> bool {
        let (reply, answer) = oneshot::channel();
        send(Job::SelectAll { id: self.id, reply });
        answer.await.unwrap_or(false)
    }

    /// Clears the selection; whether there was one.
    pub async fn clear_selection(&self) -> bool {
        let (reply, answer) = oneshot::channel();
        send(Job::ClearSelection { id: self.id, reply });
        answer.await.unwrap_or(false)
    }

    /// The selected text, if any.
    pub async fn selected_text(&self) -> Option<String> {
        let (reply, answer) = oneshot::channel();
        send(Job::SelectedText { id: self.id, reply });
        answer.await.ok().flatten()
    }

    /// The active selection as clean plain text and semantic HTML, if any.
    pub async fn selected_content(&self) -> Option<HtmlSelection> {
        let (reply, answer) = oneshot::channel();
        send(Job::SelectedContent { id: self.id, reply });
        answer.await.ok().flatten()
    }

    /// The page's text, for screen readers.
    pub async fn text(&self) -> Option<String> {
        let (reply, answer) = oneshot::channel();
        send(Job::Text { id: self.id, reply });
        answer.await.ok().flatten()
    }

    /// Waits until the page's version passes `version` (late content changed it) and gives the
    /// new one; `None` once closed.
    pub async fn changed(&self, version: i64) -> Option<i64> {
        let (reply, answer) = oneshot::channel();
        send(Job::Changed { id: self.id, version, reply });
        answer.await.ok()
    }

    /// Frees the page; later calls answer `None`. A pending [`HtmlPage::changed`] answers `None`.
    pub fn close(&self) {
        send(Job::Close { id: self.id });
    }
}

impl Drop for HtmlPage {
    fn drop(&mut self) {
        send(Job::Close { id: self.id });
    }
}

impl HtmlPage {
    /// A page of `part` of `html` reading its remote resources from `resources`, if `remote`.
    fn open(html: String, part: HtmlPart, theme: Option<HtmlTheme>, remote: bool, resources: Arc<Resources>) -> Arc<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        send(Job::Open { id, html, part, theme, remote, resources });
        Arc::new(Self { id })
    }
}

enum Job {
    Open { id: u64, html: String, part: HtmlPart, theme: Option<HtmlTheme>, remote: bool, resources: Arc<Resources> },
    LoadRemote { id: u64 },
    Close { id: u64 },
    Layout { id: u64, width: f64, scale: f64, base_zoom: f32, reply: oneshot::Sender<Option<HtmlSize>> },
    Tile {
        id: u64,
        width: f64,
        scale: f64,
        base_zoom: f32,
        top: f64,
        height: f64,
        priority: u8,
        reply: oneshot::Sender<Option<HtmlTile>>,
    },
    LinkAt { id: u64, x: f64, y: f64, reply: oneshot::Sender<Option<String>> },
    Select { id: u64, from: (f64, f64), to: (f64, f64), reply: oneshot::Sender<bool> },
    SelectWordAt { id: u64, at: (f64, f64), reply: oneshot::Sender<bool> },
    SelectBlockAt { id: u64, at: (f64, f64), reply: oneshot::Sender<bool> },
    SelectAll { id: u64, reply: oneshot::Sender<bool> },
    ClearSelection { id: u64, reply: oneshot::Sender<bool> },
    SelectedText { id: u64, reply: oneshot::Sender<Option<String>> },
    SelectedContent { id: u64, reply: oneshot::Sender<Option<HtmlSelection>> },
    Text { id: u64, reply: oneshot::Sender<Option<String>> },
    Quoted { id: u64, reply: oneshot::Sender<Option<bool>> },
    Paper { id: u64, reply: oneshot::Sender<Option<bool>> },
    Changed { id: u64, version: i64, reply: oneshot::Sender<i64> },
    /// A resource arrived for the page: it lays out again once the queue is empty.
    Arrived { id: u64 },
}

impl Job {
    /// The page the job is for.
    fn page(&self) -> u64 {
        match *self {
            Job::Open { id, .. }
            | Job::Close { id }
            | Job::LoadRemote { id }
            | Job::Layout { id, .. }
            | Job::Tile { id, .. }
            | Job::LinkAt { id, .. }
            | Job::Select { id, .. }
            | Job::SelectWordAt { id, .. }
            | Job::SelectBlockAt { id, .. }
            | Job::SelectAll { id, .. }
            | Job::ClearSelection { id, .. }
            | Job::SelectedText { id, .. }
            | Job::SelectedContent { id, .. }
            | Job::Text { id, .. }
            | Job::Quoted { id, .. }
            | Job::Paper { id, .. }
            | Job::Changed { id, .. }
            | Job::Arrived { id } => id,
        }
    }
}

static PAGES: LazyLock<Sender<Job>> = LazyLock::new(|| {
    let (jobs, queue) = mpsc::channel();
    std::thread::Builder::new()
        .name("mail-html".into())
        .spawn(move || Pages::new().run(queue))
        .expect("the mail HTML thread starts");
    jobs
});

fn send(job: Job) {
    // The thread lives as long as the process; a send fails only while it exits.
    let _ = PAGES.send(job);
}

/// Recorded tile scene ready for CPU rasterization on a `mail-html-raster-*` worker thread (MS-450).
struct RasterTask {
    priority: u8,
    seq: u64,
    generation: u64,
    page_gen: Arc<AtomicU64>,
    scene: anyrender::recording::Scene,
    white: bool,
    pixel_width: u32,
    pixel_height: u32,
    reply: oneshot::Sender<Option<HtmlTile>>,
}

impl PartialEq for RasterTask {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority && self.seq == other.seq
    }
}

impl Eq for RasterTask {}

impl PartialOrd for RasterTask {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

impl Ord for RasterTask {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        // Higher priority first; within same priority, smaller seq (FIFO) first.
        self.priority.cmp(&other.priority).then_with(|| other.seq.cmp(&self.seq))
    }
}

struct RasterPool {
    queue: Arc<(Mutex<BinaryHeap<RasterTask>>, Condvar)>,
    next_seq: AtomicU64,
}

impl RasterPool {
    fn new() -> Self {
        let queue = Arc::new((Mutex::new(BinaryHeap::<RasterTask>::new()), Condvar::new()));
        let workers = std::thread::available_parallelism().map(|n| n.get().clamp(2, 3)).unwrap_or(2);
        for idx in 0..workers {
            let queue = Arc::clone(&queue);
            std::thread::Builder::new()
                .name(format!("mail-html-raster-{idx}"))
                .spawn(move || Self::worker(queue))
                .expect("the mail HTML raster worker starts");
        }
        Self { queue, next_seq: AtomicU64::new(0) }
    }

    fn submit(&self, mut task: RasterTask) {
        task.seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let (lock, cvar) = &*self.queue;
        let mut heap = lock.lock().unwrap_or_else(|e| e.into_inner());
        heap.push(task);
        cvar.notify_one();
    }

    fn worker(queue: Arc<(Mutex<BinaryHeap<RasterTask>>, Condvar)>) {
        let (lock, cvar) = &*queue;
        loop {
            let task = {
                let mut heap = lock.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(task) = heap.pop() {
                        break task;
                    }
                    heap = cvar.wait(heap).unwrap_or_else(|e| e.into_inner());
                }
            };
            if task.reply.is_canceled() || task.page_gen.load(Ordering::Relaxed) != task.generation {
                continue;
            }
            let RasterTask { scene, white, pixel_width, pixel_height, reply, .. } = task;
            let rendered = panic::catch_unwind(AssertUnwindSafe(move || {
                let pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
                    |painter| {
                        if white {
                            let all = Rect::new(0.0, 0.0, pixel_width as f64, pixel_height as f64);
                            painter.fill(Fill::NonZero, Default::default(), Color::WHITE, None, &all);
                        }
                        painter.append_scene(scene, peniko::kurbo::Affine::IDENTITY);
                    },
                    pixel_width,
                    pixel_height,
                );
                HtmlTile { width: pixel_width, height: pixel_height, pixels }
            }))
            .ok();
            let _ = reply.send(rendered);
        }
    }
}

static RASTER_POOL: LazyLock<RasterPool> = LazyLock::new(RasterPool::new);

/// Remote images, stylesheets and fonts: fetched on a runtime of their own, so a slow server never
/// holds the pages' thread.
static NET: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("mail-html-net")
        .enable_all()
        .build()
        .expect("the mail HTML network runtime starts")
});

/// Where pages read their remote resources: the web as a browser asks it, and the stylesheets and
/// fonts already read, under the engine's cache folder.
static RESOURCES: LazyLock<Arc<Resources>> = LazyLock::new(|| {
    Arc::new(Resources {
        web: Arc::new(Browser),
        cache: ResourceCache::new(crate::configured_cache_directory().join("reader-resources"), CACHE_CAP),
        late: LATE,
    })
});

/// Every page on the pages' thread.
struct Pages {
    pages: HashMap<u64, Page>,
    /// System fonts, scanned once (a scan per page costs 30–40 ms); each page lays out with a copy
    /// of its own, which the web fonts it reads join.
    fonts: FontContext,
    /// Pages a resource arrived for, laid out again once no job waits.
    arrived: HashSet<u64>,
}

struct Page {
    doc: BaseDocument,
    shell: Arc<PageShell>,
    gate: Arc<Gate>,
    /// What the page was last laid out for: width and scale (0 before the first layout), the zoom
    /// that fit its content and the height that gave.
    width: f64,
    scale: f64,
    base_zoom: f32,
    zoom: f32,
    height: f64,
    version: i64,
    waiting: Vec<oneshot::Sender<i64>>,
    /// Whether the mail has quoted history (see [`HtmlPage::quoted`]).
    quoted: bool,
    /// The surface the page sits on, if themed, and the schemes its mail declares.
    theme: Option<colours::Theme>,
    schemes: colours::Schemes,
    /// What the page lays out in: dark for mail with a dark look of its own in dark mode.
    scheme: ColorScheme,
    /// Whether it is drawn on white as written (see [`HtmlPage::paper`]).
    paper: bool,
    /// The elements [`Page::recolour`] gave colours, with the `style` attribute each had.
    recoloured: Vec<(NodeId, Option<String>)>,
    /// Incremented whenever layout, selection, or page liveness changes so queued raster tasks
    /// for older states cancel before running `VelloCpuImageRenderer` (MS-450).
    raster_gen: Arc<AtomicU64>,
}

impl Pages {
    fn new() -> Self {
        use parley::fontique::{Collection, CollectionOptions, FallbackKey, Script, SourceCache};
        let mut fonts = FontContext {
            source_cache: SourceCache::new_shared(),
            collection: Collection::new(CollectionOptions { shared: false, system_fonts: true }),
        };
        // List bullets draw with Blitz's own font.
        fonts.collection.register_fonts(peniko::Blob::new(Arc::new(blitz_dom::BULLET_FONT) as _), None);
        #[cfg(target_os = "android")]
        configure_android_fonts(&mut fonts.collection);
        // The fonts the system falls back to for the scripts mail is mostly written in, looked up
        // once: every page's copy would ask the system again (Han for every page, as parley adds
        // it to each fallback list).
        for script in [b"Latn", b"Hani", b"Cyrl", b"Grek", b"Arab", b"Hebr", b"Thai", b"Hira", b"Kana", b"Hang", b"Deva"] {
            fonts.collection.fallback_families(FallbackKey::new(Script::from_bytes(*script), None)).for_each(drop);
        }
        Self { pages: HashMap::new(), fonts, arrived: HashSet::new() }
    }

    fn run(mut self, queue: Receiver<Job>) {
        let mut high = VecDeque::<Job>::new();
        let mut tiles = VecDeque::<Job>::new();
        loop {
            // Drain all ready jobs, keeping DOM/layout/interaction ahead of tile recording.
            loop {
                match queue.try_recv() {
                    Ok(job @ Job::Tile { .. }) => tiles.push_back(job),
                    Ok(job) => high.push_back(job),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        if high.is_empty() && tiles.is_empty() {
                            return;
                        }
                        break;
                    }
                }
            }

            if let Some(job) = high.pop_front() {
                self.guard(job.page(), |pages| pages.handle(job));
                continue;
            }

            // Incorporate any arrived resources before recording tiles so a queued relayout does
            // not bump `raster_gen` right after submitting a tile and cancel it (MS-514).
            if !self.arrived.is_empty() {
                self.relayout_arrived();
                continue;
            }

            if !tiles.is_empty() {
                // Prefer visible-viewport tiles (`priority > 0`) over prefetch tiles.
                let pos = tiles
                    .iter()
                    .position(|j| matches!(j, Job::Tile { priority, .. } if *priority > 0))
                    .unwrap_or(0);
                if let Some(job) = tiles.remove(pos) {
                    self.guard(job.page(), |pages| pages.handle(job));
                }
                continue;
            }

            self.relayout_arrived();
            match queue.recv() {
                Ok(job @ Job::Tile { .. }) => tiles.push_back(job),
                Ok(job) => high.push_back(job),
                Err(_) => return,
            }
        }
    }

    /// Runs `work` for page `id`. Blitz panics on some mail; the page it panicked on is dropped,
    /// so its calls answer `None`, and the thread carries on with every other page instead of
    /// dying and leaving every later one blank (MS-161).
    fn guard(&mut self, id: u64, work: impl FnOnce(&mut Self)) {
        if let Err(payload) = panic::catch_unwind(AssertUnwindSafe(|| work(self))) {
            let reason = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("unknown panic");
            eprintln!("mail-html: Blitz panicked on page {id}: {reason}");
            self.pages.remove(&id);
            self.arrived.remove(&id);
        }
    }

    fn handle(&mut self, job: Job) {
        match job {
            Job::Open { id, html, part, theme, remote, resources } => {
                let page = Page::open(id, &html, part, theme, remote, &self.fonts, resources);
                self.pages.insert(id, page);
            }
            Job::LoadRemote { id } => {
                if let Some(page) = self.pages.get(&id) {
                    page.gate.load_remote();
                    // Lays out again even when nothing arrives, so the page answers it holds nothing back.
                    self.arrived.insert(id);
                }
            }
            Job::Close { id } => {
                // Dropping the senders answers pending `changed` calls; bumping `raster_gen`
                // cancels any queued raster tasks for this page.
                if let Some(page) = self.pages.remove(&id) {
                    page.bump_raster_gen();
                }
                self.arrived.remove(&id);
            }
            Job::Layout { id, width, scale, base_zoom, reply } => {
                let size = self.pages.get_mut(&id).map(|page| {
                    let changed = (page.width - width).abs() > f64::EPSILON
                        || (page.scale - scale).abs() > f64::EPSILON
                        || (page.base_zoom - base_zoom).abs() > f32::EPSILON;
                    page.lay_out_scaled(width, scale, base_zoom);
                    if changed {
                        page.bump_raster_gen();
                    }
                    HtmlSize { height: page.height, version: page.version, blocked: page.gate.blocked() }
                });
                let _ = reply.send(size);
            }
            Job::Tile { id, width, scale, base_zoom, top, height, priority, reply } => {
                if reply.is_canceled() {
                    return;
                }
                match self.pages.get_mut(&id) {
                    Some(page) => {
                        let task = page.record_tile_scaled(width, scale, base_zoom, top, height, priority, reply);
                        RASTER_POOL.submit(task);
                    }
                    None => {
                        let _ = reply.send(None);
                    }
                }
            }
            Job::LinkAt { id, x, y, reply } => {
                let _ = reply.send(self.pages.get(&id).and_then(|page| page.link_at(x, y)));
            }
            Job::Select { id, from, to, reply } => {
                let selected = self.pages.get_mut(&id).is_some_and(|page| {
                    page.bump_raster_gen();
                    page.select(from, to)
                });
                let _ = reply.send(selected);
            }
            Job::SelectWordAt { id, at, reply } => {
                let selected = self.pages.get_mut(&id).is_some_and(|page| {
                    page.bump_raster_gen();
                    page.select_word_at(at)
                });
                let _ = reply.send(selected);
            }
            Job::SelectBlockAt { id, at, reply } => {
                let selected = self.pages.get_mut(&id).is_some_and(|page| {
                    page.bump_raster_gen();
                    page.select_block_at(at)
                });
                let _ = reply.send(selected);
            }
            Job::SelectAll { id, reply } => {
                let selected = self.pages.get_mut(&id).is_some_and(|page| {
                    page.bump_raster_gen();
                    page.select_all()
                });
                let _ = reply.send(selected);
            }
            Job::ClearSelection { id, reply } => {
                let had = self.pages.get_mut(&id).is_some_and(|page| {
                    let _quiet = page.shell.quiet();
                    let had = page.doc.has_text_selection();
                    page.doc.clear_text_selection();
                    if had {
                        page.bump_raster_gen();
                    }
                    had
                });
                let _ = reply.send(had);
            }
            Job::SelectedText { id, reply } => {
                let text = self.pages.get(&id).and_then(|page| {
                    crate::html_selection::extract_selection(&page.doc)
                        .map(|s| s.text)
                        .or_else(|| page.doc.get_selected_text())
                });
                let _ = reply.send(text.filter(|text| !text.is_empty()));
            }
            Job::SelectedContent { id, reply } => {
                let selected = self
                    .pages
                    .get(&id)
                    .and_then(|page| crate::html_selection::extract_selection(&page.doc));
                let _ = reply.send(selected);
            }
            Job::Text { id, reply } => {
                let _ = reply.send(self.pages.get(&id).map(|page| page.text()));
            }
            Job::Quoted { id, reply } => {
                let _ = reply.send(self.pages.get(&id).map(|page| page.quoted));
            }
            Job::Paper { id, reply } => {
                let _ = reply.send(self.pages.get(&id).map(|page| page.paper));
            }
            Job::Changed { id, version, reply } => {
                if let Some(page) = self.pages.get_mut(&id) {
                    if page.version > version {
                        let _ = reply.send(page.version);
                    } else {
                        page.waiting.push(reply);
                    }
                }
            }
            Job::Arrived { id } => {
                self.arrived.insert(id);
            }
        }
    }

    /// Takes in the resources that arrived and lays those pages out again at their last width;
    /// one whose height changed tells its waiters.
    fn relayout_arrived(&mut self) {
        for id in std::mem::take(&mut self.arrived) {
            self.guard(id, |pages| pages.relayout(id));
        }
    }

    fn relayout(&mut self, id: u64) {
        let Some(page) = self.pages.get_mut(&id) else { return };
        page.doc.as_mut().resolve(0.0);
        // A stylesheet's colours move as the mail's own do.
        if page.gate.shared.sheet_arrived.swap(false, Ordering::Relaxed) {
            page.recolour();
        }
        if page.scale > 0.0 {
            page.zoom = page.base_zoom;
            page.fit();
        }
        page.version += 1;
        page.bump_raster_gen();
        let version = page.version;
        for reply in page.waiting.drain(..) {
            let _ = reply.send(version);
        }
    }
}

/// Configures Android `fontique` fallbacks for emoji, CJK, all scripts, and generic families
/// using `mailstream_android_fonts::AndroidFontConfig` (MS-420, MS-434).
///
/// `fontique`'s built-in Android backend only scans `/system/fonts` and reads `/system/etc/fonts.xml`:
/// 1. SELinux (e.g. HyperOS symlinking `fonts.xml` into `theme_data_file`) or Android 15+
///    `font_fallback.xml` makes `fonts.xml` unreadable, leaving script fallbacks empty.
/// 2. When `fonts.xml` is readable, `fontique` maps `Script::Han` (`Hani`) only from `zh-Hant`
///    and ignores TTC `index`, breaking Simplified Chinese.
/// 3. Updatable fonts in `/data/fonts/files`, OEM fonts in `/product/fonts` & `/system_ext/fonts`,
///    and flag emoji (`NotoColorEmojiFlags.ttf`) are missed by `fontique`'s default scanner.
#[cfg(any(target_os = "android", test))]
fn configure_android_fonts(collection: &mut parley::fontique::Collection) {
    #[cfg(target_os = "android")]
    let config = mailstream_android_fonts::AndroidFontConfig::discover();
    #[cfg(not(target_os = "android"))]
    let config = mailstream_android_fonts::AndroidFontConfig::default();
    #[cfg(target_os = "android")]
    configure_android_fonts_with_config(collection, config);
    #[cfg(not(target_os = "android"))]
    configure_android_fonts_with_config(collection, &config);
}

#[cfg(any(target_os = "android", test))]
fn configure_android_fonts_with_config(
    collection: &mut parley::fontique::Collection,
    config: &mailstream_android_fonts::AndroidFontConfig,
) {
    use mailstream_android_fonts::{
        FontFileRef, GenericRole, SAFETY_NET_EMOJI, SAFETY_NET_HK, SAFETY_NET_JP, SAFETY_NET_KR,
        SAFETY_NET_MATH, SAFETY_NET_MONO, SAFETY_NET_SANS, SAFETY_NET_SC, SAFETY_NET_SERIF,
        SAFETY_NET_TC, safety_net_script_families,
    };
    use parley::fontique::{FallbackKey, FamilyId, GenericFamily, Language, Script, SourceKind};
    use std::path::PathBuf;

    // Lazily register extra font directories discovered beyond `/system/fonts`
    // (e.g. `/data/fonts/files` Play Services updates, `/product/fonts`, `/system_ext/fonts`).
    if !config.extra_font_dirs.is_empty() {
        collection.load_fonts_from_paths(&config.extra_font_dirs);
    }

    // Index loaded families by `(file_path, collection_index)` so NDK / XML matches resolve
    // exact TTC sub-faces without PostScript-name collisions.
    let family_ids: Vec<FamilyId> = collection.family_ids().collect();
    let mut by_file: HashMap<(PathBuf, u32), FamilyId> = HashMap::new();
    for id in family_ids {
        if let Some(family) = collection.family(id) {
            for font in family.fonts() {
                if let SourceKind::Path(path) = font.source().kind() {
                    by_file.entry((path.to_path_buf(), font.index())).or_insert(id);
                }
            }
        }
    }

    let resolve_chain = |collection: &mut parley::fontique::Collection,
                         faces: Option<&Vec<FontFileRef>>,
                         safety_net: &[&str]|
     -> Vec<FamilyId> {
        let mut ids = Vec::new();
        if let Some(faces) = faces {
            for face in faces {
                if let Some(&id) = by_file.get(&(face.path.clone(), face.index))
                    && collection.family(id).is_some_and(|family| !family.fonts().is_empty())
                    && !ids.contains(&id)
                {
                    ids.push(id);
                }
            }
        }
        for &name in safety_net {
            if let Some(id) = collection.family_id(name)
                && collection.family(id).is_some_and(|family| !family.fonts().is_empty())
                && !ids.contains(&id)
            {
                ids.push(id);
            }
        }
        ids
    };

    let has_generic_faces = |collection: &mut parley::fontique::Collection, generic: GenericFamily| -> bool {
        let ids: Vec<_> = collection.generic_families(generic).collect();
        ids.into_iter().any(|id| collection.family(id).is_some_and(|family| !family.fonts().is_empty()))
    };

    // Configure generic families: prefer system-discovered matches; otherwise fill missing ones.
    for (generic, role, safety) in [
        (GenericFamily::SansSerif, GenericRole::SansSerif, SAFETY_NET_SANS),
        (GenericFamily::SystemUi, GenericRole::SystemUi, SAFETY_NET_SANS),
        (GenericFamily::Serif, GenericRole::Serif, SAFETY_NET_SERIF),
        (GenericFamily::Monospace, GenericRole::Monospace, SAFETY_NET_MONO),
        (GenericFamily::Math, GenericRole::Math, SAFETY_NET_MATH),
        (GenericFamily::Cursive, GenericRole::Cursive, &[][..]),
        (GenericFamily::Fantasy, GenericRole::Fantasy, &[][..]),
    ] {
        let discovered = config.generic_faces.get(&role);
        if discovered.is_some_and(|v| !v.is_empty()) || !has_generic_faces(collection, generic) {
            let ids = resolve_chain(collection, discovered, safety);
            if !ids.is_empty() {
                collection.set_generic_families(generic, ids.into_iter());
            }
        }
    }

    // Always configure `GenericFamily::Emoji` with full discovered + safety-net chain
    // (including Play Services updated emoji and separate `NotoColorEmojiFlags.ttf`).
    {
        let mut emoji_ids = resolve_chain(
            collection,
            config.generic_faces.get(&GenericRole::Emoji),
            SAFETY_NET_EMOJI,
        );
        let existing: Vec<FamilyId> = collection.generic_families(GenericFamily::Emoji).collect();
        for id in existing {
            if collection.family(id).is_some_and(|family| !family.fonts().is_empty())
                && !emoji_ids.contains(&id)
            {
                emoji_ids.push(id);
            }
        }
        if !emoji_ids.is_empty() {
            collection.set_generic_families(GenericFamily::Emoji, emoji_ids.into_iter());
        }
    }

    let hani = Script::from_bytes(*b"Hani");
    let set_chain = |collection: &mut parley::fontique::Collection,
                     key: FallbackKey,
                     faces: Option<&Vec<FontFileRef>>,
                     safety: &[&str]| {
        let ids = resolve_chain(collection, faces, safety);
        if !ids.is_empty() {
            collection.set_fallbacks(key, ids.into_iter());
        }
    };

    // Default `Hani` handles untagged text as well as `zh`, `zh-CN`, and `zh-Hans` via
    // `fontique::FallbackKey`'s canonical locale mapping.
    let sc_faces = config
        .locale_script_faces
        .get(&(*b"Hani", "zh-Hans".to_string()))
        .or_else(|| config.script_faces.get(b"Hani"));
    set_chain(collection, FallbackKey::new(hani, None), sc_faces, SAFETY_NET_SC);
    for (tag, locale_key, safety) in [
        ("zh-SG", "zh-Hans", SAFETY_NET_SC),
        ("zh-TW", "zh-Hant", SAFETY_NET_TC),
        ("zh-HK", "zh-HK", SAFETY_NET_HK),
        ("zh-MO", "zh-HK", SAFETY_NET_HK),
        ("ja", "ja", SAFETY_NET_JP),
        ("ko", "ko", SAFETY_NET_KR),
    ] {
        if let Ok(lang) = Language::parse(tag) {
            let faces = config.locale_script_faces.get(&(*b"Hani", locale_key.to_string()));
            set_chain(collection, FallbackKey::new(hani, Some(&lang)), faces, safety);
        }
    }

    // Configure all discovered non-Han scripts (from NDK `AFontMatcher` + Android XML)
    // plus Tier-3 safety nets for common scripts so SELinux-blocked `fonts.xml` never yields tofu.
    let mut configured_scripts: HashSet<[u8; 4]> = HashSet::new();
    configured_scripts.insert(*b"Hani");
    for (&tag, faces) in &config.script_faces {
        if configured_scripts.insert(tag) {
            set_chain(
                collection,
                FallbackKey::new(Script::from_bytes(tag), None),
                Some(faces),
                safety_net_script_families(tag),
            );
        }
    }
    for &tag in &[
        *b"Hira", *b"Kana", *b"Hang", *b"Bopo", *b"Arab", *b"Hebr", *b"Thai", *b"Deva",
        *b"Beng", *b"Taml", *b"Telu", *b"Knda", *b"Mlym", *b"Gujr", *b"Guru", *b"Orya",
        *b"Sinh", *b"Mymr", *b"Khmr", *b"Laoo", *b"Tibt", *b"Geor", *b"Armn", *b"Ethi",
    ] {
        if configured_scripts.insert(tag) {
            set_chain(
                collection,
                FallbackKey::new(Script::from_bytes(tag), None),
                None,
                safety_net_script_families(tag),
            );
        }
    }
}

/// `html` parsed, its requests going to `net`, its fonts a copy of `fonts`.
///
/// Always as HTML, as WebKit's view reads it: Blitz's own entry point (`HtmlDocument::from_html`)
/// parses mail that starts with an XHTML doctype, an `<?xml` line or an `<html
/// xmlns="http://www.w3.org/1999/xhtml">` root as XML, where HTML that isn't well-formed XML (a
/// `<link>` without its `/>`) swallows the rest of the page: Linear's notifications, re-serialized
/// by the reader's preparation with their XHTML doctype first, came out blank (MS-173).
/// Wraps Blitz's `DocumentHtmlParser` so malformed URLs in `<img src>`, `<link href>`, and
/// `<style>` `@import` rules (and removed plugin tags or zero table spans) never trigger
/// `blitz-dom`'s panicking `resolve_url` / `import.url.url().unwrap()` during parsing (MS-514).
struct SanitizingSink<'a, 'b> {
    inner: DocumentHtmlParser<'a, 'b>,
    base: Url,
}

impl<'a, 'b> SanitizingSink<'a, 'b> {
    fn new(mutator: &'a mut blitz_dom::DocumentMutator<'b>) -> Self {
        Self {
            inner: DocumentHtmlParser::new(mutator),
            base: Url::parse(BASE_URL).expect("valid BASE_URL"),
        }
    }

    fn sanitize_attrs(&self, tag: &str, attrs: Vec<html5ever::Attribute>) -> Vec<html5ever::Attribute> {
        let mut out = Vec::with_capacity(attrs.len());
        for mut attr in attrs {
            let local = attr.name.local.as_ref();
            match (tag, local) {
                ("img", "src") | ("link", "href") => {
                    let raw = attr.value.trim();
                    if !raw.is_empty() && self.base.join(raw).is_err() {
                        continue;
                    }
                }
                ("iframe" | "frame" | "frameset" | "object" | "embed", "src" | "srcdoc" | "data") => {
                    continue;
                }
                ("td" | "th", "colspan") => {
                    if let Ok(n) = attr.value.trim().parse::<u32>() {
                        if n == 0 {
                            attr.value = "1".into();
                        } else if n > 1000 {
                            attr.value = "1000".into();
                        }
                    }
                }
                ("td" | "th", "rowspan") => {
                    if let Ok(n) = attr.value.trim().parse::<u32>() {
                        if n == 0 {
                            attr.value = "1".into();
                        } else if n > 65534 {
                            attr.value = "65534".into();
                        }
                    }
                }
                _ => {}
            }
            out.push(attr);
        }
        out
    }

    fn sanitize_child(&self, parent: &NodeId, child: html5ever::tree_builder::NodeOrText<NodeId>) -> html5ever::tree_builder::NodeOrText<NodeId> {
        use html5ever::tree_builder::{NodeOrText, TreeSink as _};
        if let NodeOrText::AppendText(text) = &child
            && *self.inner.elem_name(parent).local == local_name!("style")
            && let Cow::Owned(cleaned) = sanitize_css_imports(text, &self.base)
        {
            return NodeOrText::AppendText(cleaned.into());
        }
        child
    }
}

impl html5ever::tree_builder::TreeSink for SanitizingSink<'_, '_> {
    type Handle = <DocumentHtmlParser<'static, 'static> as html5ever::tree_builder::TreeSink>::Handle;
    type Output = ();
    type ElemName<'a>
        = <DocumentHtmlParser<'a, 'a> as html5ever::tree_builder::TreeSink>::ElemName<'a>
    where
        Self: 'a;

    fn finish(self) -> Self::Output {
        self.inner.finish()
    }

    fn parse_error(&self, msg: Cow<'static, str>) {
        self.inner.parse_error(msg);
    }

    fn get_document(&self) -> Self::Handle {
        self.inner.get_document()
    }

    fn elem_name<'a>(&'a self, target: &'a Self::Handle) -> Self::ElemName<'a> {
        self.inner.elem_name(target)
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<html5ever::Attribute>,
        flags: html5ever::tree_builder::ElementFlags,
    ) -> Self::Handle {
        let attrs = self.sanitize_attrs(name.local.as_ref(), attrs);
        self.inner.create_element(name, attrs, flags)
    }

    fn create_comment(&self, text: html5ever::tendril::StrTendril) -> Self::Handle {
        self.inner.create_comment(text)
    }

    fn create_pi(&self, target: html5ever::tendril::StrTendril, data: html5ever::tendril::StrTendril) -> Self::Handle {
        self.inner.create_pi(target, data)
    }

    fn append(&self, parent: &Self::Handle, child: html5ever::tree_builder::NodeOrText<Self::Handle>) {
        let child = self.sanitize_child(parent, child);
        self.inner.append(parent, child);
    }

    fn append_before_sibling(&self, sibling: &Self::Handle, new_node: html5ever::tree_builder::NodeOrText<Self::Handle>) {
        self.inner.append_before_sibling(sibling, new_node);
    }

    fn append_based_on_parent_node(
        &self,
        element: &Self::Handle,
        prev_element: &Self::Handle,
        child: html5ever::tree_builder::NodeOrText<Self::Handle>,
    ) {
        let child = self.sanitize_child(prev_element, child);
        self.inner.append_based_on_parent_node(element, prev_element, child);
    }

    fn append_doctype_to_document(
        &self,
        name: html5ever::tendril::StrTendril,
        public_id: html5ever::tendril::StrTendril,
        system_id: html5ever::tendril::StrTendril,
    ) {
        self.inner.append_doctype_to_document(name, public_id, system_id);
    }

    fn get_template_contents(&self, target: &Self::Handle) -> Self::Handle {
        self.inner.get_template_contents(target)
    }

    fn same_node(&self, x: &Self::Handle, y: &Self::Handle) -> bool {
        self.inner.same_node(x, y)
    }

    fn set_quirks_mode(&self, mode: html5ever::tree_builder::QuirksMode) {
        self.inner.set_quirks_mode(mode);
    }

    fn add_attrs_if_missing(&self, target: &Self::Handle, attrs: Vec<html5ever::Attribute>) {
        let tag = self.inner.elem_name(target).local.to_string();
        let attrs = self.sanitize_attrs(&tag, attrs);
        self.inner.add_attrs_if_missing(target, attrs);
    }

    fn remove_from_parent(&self, target: &Self::Handle) {
        self.inner.remove_from_parent(target);
    }

    fn reparent_children(&self, node: &Self::Handle, new_parent: &Self::Handle) {
        self.inner.reparent_children(node, new_parent);
    }
}

/// Drops `@import` rules whose URL fails to resolve against `base`, so `blitz-dom`'s
/// `StylesheetLoader` (`import.url.url().unwrap()`) never panics on malformed CSS imports.
fn sanitize_css_imports<'a>(css: &'a str, base: &Url) -> Cow<'a, str> {
    if !css.as_bytes().windows(7).any(|w| w.eq_ignore_ascii_case(b"@import")) {
        return Cow::Borrowed(css);
    }
    let bytes = css.as_bytes();
    let mut out = String::new();
    let mut copied = 0usize;
    let mut i = 0usize;
    let mut changed = false;

    while i < bytes.len() {
        // Skip CSS comments.
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        // Skip top-level quoted strings.
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if i + 7 <= bytes.len() && bytes[i..i + 7].eq_ignore_ascii_case(b"@import") {
            let rule_start = i;
            let mut j = i + 7;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let target = extract_css_import_url(css, j);
            let mut end = j;
            let mut quote: Option<u8> = None;
            while end < bytes.len() {
                let b = bytes[end];
                if let Some(q) = quote {
                    if b == b'\\' {
                        end = (end + 2).min(bytes.len());
                        continue;
                    }
                    if b == q {
                        quote = None;
                    }
                    end += 1;
                    continue;
                }
                if b == b'"' || b == b'\'' {
                    quote = Some(b);
                    end += 1;
                    continue;
                }
                if b == b';' {
                    end += 1;
                    break;
                }
                if b == b'\n' || b == b'}' {
                    break;
                }
                end += 1;
            }
            let invalid = target.is_some_and(|raw| base.join(raw.trim()).is_err());
            if invalid {
                out.push_str(&css[copied..rule_start]);
                copied = end;
                changed = true;
            }
            i = end;
            continue;
        }
        i += 1;
    }

    if !changed {
        Cow::Borrowed(css)
    } else {
        out.push_str(&css[copied..]);
        Cow::Owned(out)
    }
}

/// Extracts the raw URL string from the start of an `@import` target (`url(...)` or `"..."`).
fn extract_css_import_url(css: &str, mut at: usize) -> Option<&str> {
    let bytes = css.as_bytes();
    let rest = css.get(at..)?;
    let in_url = rest.len() >= 4 && rest.as_bytes()[..4].eq_ignore_ascii_case(b"url(");
    if in_url {
        at += 4;
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
    }
    let b = *bytes.get(at)?;
    if b == b'"' || b == b'\'' {
        let quote = b;
        let start = at + 1;
        let mut p = start;
        while p < bytes.len() {
            if bytes[p] == b'\\' {
                p = (p + 2).min(bytes.len());
                continue;
            }
            if bytes[p] == quote {
                return css.get(start..p);
            }
            p += 1;
        }
        return None;
    }
    if in_url {
        let start = at;
        let mut p = start;
        while p < bytes.len() && bytes[p] != b')' && !bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        return css.get(start..p);
    }
    None
}

fn document(html: &str, net: Arc<dyn NetProvider>, shell: Arc<PageShell>, fonts: &FontContext) -> BaseDocument {
    use html5ever::tendril::TendrilSink as _;
    use html5ever::tree_builder::TreeBuilderOpts;
    let mut doc = BaseDocument::new(DocumentConfig {
        net_provider: Some(net),
        shell_provider: Some(shell),
        font_ctx: Some(fonts.clone()),
        base_url: Some(BASE_URL.into()),
        viewport: Some(Viewport::new(1, 1, 1.0, ColorScheme::Light)),
        ..Default::default()
    });
    let mut mutator = doc.mutate();
    // The options Blitz parses HTML with.
    let options = html5ever::ParseOpts {
        tree_builder: TreeBuilderOpts {
            scripting_enabled: false,
            drop_doctype: true,
            ..Default::default()
        },
        ..Default::default()
    };
    html5ever::parse_document(SanitizingSink::new(&mut mutator), options).one(html);
    drop(mutator);
    doc
}

impl Page {
    fn open(
        id: u64,
        html: &str,
        part: HtmlPart,
        theme: Option<HtmlTheme>,
        remote: bool,
        fonts: &FontContext,
        resources: Arc<Resources>,
    ) -> Self {
        let shell = Arc::new(PageShell { id, quiet: AtomicUsize::new(0) });
        let gate = Arc::new(Gate::new(resources, remote));
        let (doc, quoted, allowed) = {
            // Suppress `DocumentMutator::drop` redraw pings during initial setup so `Page::open`
            // never queues a spurious `Job::Arrived` that cancels the first tile render (MS-514).
            let _quiet = shell.quiet();
            let mut doc = document(html, gate.clone(), shell.clone(), fonts);
            let quoted = cut_quotes(doc.as_mut(), part);
            let allowed = sanitize(doc.as_mut());
            (doc, quoted, allowed)
        };
        gate.open(allowed);
        let theme = theme.map(colours::Theme::from);
        let schemes = if theme.is_some() { declared_schemes(doc.as_ref()) } else { colours::Schemes::default() };
        let scheme = if theme.is_some_and(|theme| theme.dark) && schemes.dark { ColorScheme::Dark } else { ColorScheme::Light };
        let mut page = Self {
            doc,
            shell,
            gate,
            width: 0.0,
            scale: 0.0,
            base_zoom: 1.0,
            zoom: 1.0,
            height: 0.0,
            version: 0,
            waiting: Vec::new(),
            quoted,
            theme,
            schemes,
            scheme,
            paper: false,
            recoloured: Vec::new(),
            raster_gen: Arc::new(AtomicU64::new(0)),
        };
        page.recolour();
        page
    }

    /// Moves the mail's colours to the page's theme (`mail_html::colours`), from the colours it
    /// computes to: the elements that change get them in their `style` attribute, ahead of every
    /// rule of the mail's. Again from scratch each time (a stylesheet arrived). Mail that can't
    /// move goes on paper instead.
    fn recolour(&mut self) {
        let Some(theme) = self.theme else { return };
        let _quiet = self.shell.quiet();
        let style = || QualName::new(None, ns!(), local_name!("style"));
        let restored = std::mem::take(&mut self.recoloured);
        if !restored.is_empty() {
            let mut mutator = self.doc.mutate();
            for (id, style_was) in restored {
                match style_was {
                    Some(value) => mutator.set_attribute(id, style(), &value),
                    None => mutator.clear_attribute(id, style()),
                }
            }
        }
        if self.width == 0.0 {
            // Before the first layout: colours don't depend on the width the reader picks.
            let viewport = Viewport::new(RECOLOUR_WIDTH, VIEWPORT_HEIGHT as u32, 1.0, self.scheme);
            self.doc.as_mut().set_viewport(viewport);
        }
        self.doc.as_mut().resolve(0.0);
        let doc = Styles(self.doc.as_ref());
        let Some(root) = doc.0.try_root_element() else { return };
        let colours::Recoloured { changes, paper } = colours::recolour(&doc, root.id, &theme, self.schemes);
        self.paper = paper;
        let changes: Vec<_> = changes
            .into_iter()
            .filter_map(|(id, change)| {
                let style_was = self.doc.as_ref().get_node(id)?.attr(local_name!("style")).map(str::to_string);
                Some((id, change, style_was))
            })
            .collect();
        let mut mutator = self.doc.mutate();
        for (id, change, style_was) in changes {
            let value = match &style_was {
                Some(value) => format!("{value};{change}"),
                None => change,
            };
            mutator.set_attribute(id, style(), &value);
            self.recoloured.push((id, style_was));
        }
    }

    #[cfg(test)]
    fn lay_out(&mut self, width: f64, scale: f64) {
        self.lay_out_scaled(width, scale, 1.0);
    }

    fn lay_out_scaled(&mut self, width: f64, scale: f64, base_zoom: f32) {
        // From now on, a font arriving late only goes to the cache.
        self.gate.shared.shown.get_or_init(Instant::now);
        let base_zoom = if base_zoom.is_finite() && base_zoom > 0.0 { base_zoom.clamp(MIN_ZOOM, 3.0) } else { 1.0 };
        if width == self.width && scale == self.scale && (base_zoom - self.base_zoom).abs() <= 1e-4 {
            return;
        }
        self.width = width;
        self.scale = scale;
        self.base_zoom = base_zoom;
        self.zoom = base_zoom;
        self.fit();
    }

    /// Lays out at the page's width; content wider than that zooms out until it fits, as WebKit's
    /// view does.
    fn fit(&mut self) {
        let _quiet = self.shell.quiet();
        for _ in 0..4 {
            self.apply_viewport();
            self.doc.as_mut().resolve(0.0);
            if wrap_loose_table_parts(self.doc.as_mut()) {
                // Blitz skipped building the dropped children's boxes (their text included) and
                // marks no moved subtree for building again, so this pass builds every box anew.
                let doc = self.doc.as_mut();
                doc.set_incremental_layout(false);
                doc.resolve(0.0);
                doc.set_incremental_layout(true);
            }
            let doc = self.doc.as_ref();
            let Some(root) = doc.try_root_element() else { break };
            let content = content_width(doc).max(root.scroll_width()) as f64;
            let room = self.width / self.zoom as f64;
            if content <= room + 2.0 || self.zoom <= MIN_ZOOM {
                break;
            }
            self.zoom = (self.zoom * (room / content) as f32).max(MIN_ZOOM);
        }
        let doc = self.doc.as_ref();
        let height = doc.try_root_element().map_or(0.0, |root| {
            let box_h = root.final_layout().size.height;
            let overflow_h = root.scroll_height();
            if overflow_h.is_finite() { box_h.max(overflow_h) } else { box_h }
        });
        self.height = (height as f64 * self.zoom as f64).ceil();
    }

    fn apply_viewport(&mut self) {
        let pixels = |points: f64| (points * self.scale).round().max(1.0) as u32;
        let mut viewport = Viewport::new(pixels(self.width), pixels(VIEWPORT_HEIGHT), self.scale as f32, self.scheme);
        viewport.set_zoom(self.zoom);
        self.doc.as_mut().set_viewport(viewport);
    }

    #[cfg(test)]
    fn tile(&mut self, width: f64, scale: f64, top: f64, height: f64) -> HtmlTile {
        self.tile_scaled(width, scale, 1.0, top, height)
    }

    fn bump_raster_gen(&self) {
        self.raster_gen.fetch_add(1, Ordering::Relaxed);
    }

    /// Records a tile's drawing commands into a lightweight `anyrender::recording::Scene` (~0.3 ms)
    /// on the coordinator thread so CPU rasterization runs off-thread in [`RASTER_POOL`] (MS-450).
    #[allow(clippy::too_many_arguments)]
    fn record_tile_scaled(
        &mut self,
        width: f64,
        scale: f64,
        base_zoom: f32,
        top: f64,
        height: f64,
        priority: u8,
        reply: oneshot::Sender<Option<HtmlTile>>,
    ) -> RasterTask {
        self.lay_out_scaled(width, scale, base_zoom);
        let (pixel_width, pixel_height) = ((width * scale).round().max(1.0) as u32, (height * scale).round().max(1.0) as u32);
        let zoom = self.zoom as f64;
        let doc = self.doc.as_mut();
        doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: top / zoom });
        let pixel_scale = scale * zoom;
        let mut scene = anyrender::recording::Scene::new();
        paint_scene(&mut scene, doc, pixel_scale, pixel_width, pixel_height, 0, 0);
        doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: 0.0 });
        RasterTask {
            priority,
            seq: 0,
            generation: self.raster_gen.load(Ordering::Relaxed),
            page_gen: Arc::clone(&self.raster_gen),
            scene,
            white: self.theme.is_none() || self.paper,
            pixel_width,
            pixel_height,
            reply,
        }
    }

    #[cfg(test)]
    fn tile_scaled(&mut self, width: f64, scale: f64, base_zoom: f32, top: f64, height: f64) -> HtmlTile {
        self.lay_out_scaled(width, scale, base_zoom);
        let (pixel_width, pixel_height) = ((width * scale).round().max(1.0) as u32, (height * scale).round().max(1.0) as u32);
        let zoom = self.zoom as f64;
        let doc = self.doc.as_mut();
        doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: top / zoom });
        let pixel_scale = scale * zoom;
        let white = self.theme.is_none() || self.paper;
        let mut recorded = anyrender::recording::Scene::new();
        paint_scene(&mut recorded, doc, pixel_scale, pixel_width, pixel_height, 0, 0);
        doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: 0.0 });
        let pixels = render_to_buffer::<VelloCpuImageRenderer, _>(
            |painter| {
                if white {
                    let all = Rect::new(0.0, 0.0, pixel_width as f64, pixel_height as f64);
                    painter.fill(Fill::NonZero, Default::default(), Color::WHITE, None, &all);
                }
                painter.append_scene(recorded, peniko::kurbo::Affine::IDENTITY);
            },
            pixel_width,
            pixel_height,
        );
        HtmlTile { width: pixel_width, height: pixel_height, pixels }
    }

    /// A point in points from the page's top left, in the document's CSS pixels.
    fn css(&self, x: f64, y: f64) -> (f32, f32) {
        let zoom = self.zoom as f64;
        ((x / zoom) as f32, (y / zoom) as f32)
    }

    fn link_at(&self, x: f64, y: f64) -> Option<String> {
        let (x, y) = self.css(x, y);
        let doc = self.doc.as_ref();
        let mut node = doc.get_node(doc.hit(x, y)?.node_id);
        while let Some(current) = node {
            if current.data.is_element_with_tag_name(&local_name!("a"))
                && let Some(href) = current.attr(local_name!("href"))
            {
                return Some(href.trim().to_string());
            }
            node = current.parent.and_then(|parent| doc.get_node(parent));
        }
        None
    }

    /// The body's text, its white space collapsed.
    fn text(&self) -> String {
        let doc = self.doc.as_ref();
        let body = doc.query_selector("body").ok().flatten().and_then(|id| doc.get_node(id));
        let text = body.or_else(|| doc.try_root_element()).map_or_else(String::new, |node| node.text_content());
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn select(&mut self, from: (f64, f64), to: (f64, f64)) -> bool {
        let (from, to) = (self.css(from.0, from.1), self.css(to.0, to.1));
        // Blitz asks for a redraw as the selection changes; the caller draws again itself.
        let _quiet = self.shell.quiet();
        let doc = self.doc.as_mut();
        let selected = match find_text_position(doc, from.0, from.1, true) {
            None => {
                doc.clear_text_selection();
                false
            }
            Some((anchor, offset)) => {
                match find_text_position(doc, to.0, to.1, true) {
                    Some((focus, focus_offset)) => doc.set_text_selection(anchor, offset, focus, focus_offset),
                    None if !doc.has_text_selection() => doc.set_text_selection(anchor, offset, anchor, offset),
                    None => {}
                }
                doc.has_text_selection()
            }
        };
        selected
    }

    fn select_word_at(&mut self, at: (f64, f64)) -> bool {
        let at = self.css(at.0, at.1);
        let _quiet = self.shell.quiet();
        let doc = self.doc.as_mut();
        let Some((root_id, offset)) = find_text_position(doc, at.0, at.1, false) else {
            doc.clear_text_selection();
            return false;
        };
        let Some((start, end)) = doc
            .get_node(root_id)
            .and_then(|node| node.element_data())
            .and_then(|el| el.inline_layout_data.as_ref())
            .and_then(|ild| word_bounds(&ild.text, offset))
        else {
            doc.clear_text_selection();
            return false;
        };
        doc.set_text_selection(root_id, start, root_id, end);
        doc.has_text_selection()
    }

    fn select_block_at(&mut self, at: (f64, f64)) -> bool {
        let at = self.css(at.0, at.1);
        let _quiet = self.shell.quiet();
        let doc = self.doc.as_mut();
        let Some((root_id, _)) = find_text_position(doc, at.0, at.1, false) else {
            doc.clear_text_selection();
            return false;
        };
        let len = doc
            .get_node(root_id)
            .and_then(|node| node.element_data())
            .and_then(|el| el.inline_layout_data.as_ref())
            .map_or(0, |ild| ild.text.len());
        if len == 0 {
            doc.clear_text_selection();
            return false;
        }
        doc.set_text_selection(root_id, 0, root_id, len);
        doc.has_text_selection()
    }

    fn select_all(&mut self) -> bool {
        let _quiet = self.shell.quiet();
        let doc = self.doc.as_mut();
        let roots = collect_inline_roots(doc);
        let (Some(first), Some(last)) = (roots.first(), roots.last()) else {
            doc.clear_text_selection();
            return false;
        };
        doc.set_text_selection(first.id, 0, last.id, last.text_len);
        doc.has_text_selection()
    }
}

struct InlineRootBox {
    id: NodeId,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    text_len: usize,
}

fn node_is_hidden(node: &blitz_dom::Node) -> bool {
    use style::computed_values::visibility::T as Visibility;
    node.primary_styles().is_some_and(|s| {
        s.clone_display().outside() == DisplayOutside::None
            || matches!(s.clone_visibility(), Visibility::Hidden | Visibility::Collapse)
    })
}

fn inline_root_box(node: &blitz_dom::Node) -> Option<InlineRootBox> {
    if !node.flags.is_inline_root() || !node.flags.is_in_document() || node_is_hidden(node) {
        return None;
    }
    let ild = node.element_data()?.inline_layout_data.as_ref()?;
    if ild.text.is_empty() {
        return None;
    }
    let layout = node.final_layout();
    if layout.size.width <= 0.0 || layout.size.height <= 0.0 {
        return None;
    }
    let pos = node.absolute_position(0.0, 0.0);
    let left = pos.x + layout.padding.left + layout.border.left;
    let top = pos.y + layout.padding.top + layout.border.top;
    let right = (pos.x + layout.size.width - layout.padding.right - layout.border.right).max(left);
    let bottom = (pos.y + layout.size.height - layout.padding.bottom - layout.border.bottom).max(top);
    Some(InlineRootBox {
        id: node.id,
        left,
        top,
        right,
        bottom,
        text_len: ild.text.len(),
    })
}

/// Walks the document in document order and returns all visible inline roots with selectable text.
fn collect_inline_roots(doc: &BaseDocument) -> Vec<InlineRootBox> {
    let mut roots = Vec::new();
    let Some(root) = doc.try_root_element() else { return roots };
    fn walk(doc: &BaseDocument, id: NodeId, out: &mut Vec<InlineRootBox>) {
        let Some(node) = doc.get_node(id) else { return };
        if !node.flags.is_in_document() {
            return;
        }
        if let Some(style) = node.primary_styles()
            && style.clone_display().outside() == DisplayOutside::None
        {
            return;
        }
        if let Some(info) = inline_root_box(node) {
            out.push(info);
        }
        for &child in &node.children {
            walk(doc, child, out);
        }
        if let Some(layout_children) = node.layout_children.borrow().as_ref() {
            for &child in layout_children {
                if doc.get_node(child).is_some_and(|c| c.is_anonymous()) {
                    walk(doc, child, out);
                }
            }
        }
    }
    walk(doc, root.id, &mut roots);
    roots
}

/// Finds the inline root ancestor of `node_id`, walking both `layout_parent` and DOM `parent`.
///
/// `blitz-dom`'s `Node::inline_root_ancestor` only walks `layout_parent`, which is `None` for
/// non-atomic inline elements (`<span>`, `<font>`, `<a>`, `<strong>`) returned by `doc.hit()`,
/// making text inside styled spans/links unselectable (MS-514).
fn inline_root_for(doc: &BaseDocument, node_id: NodeId) -> Option<&blitz_dom::Node> {
    let mut curr = doc.get_node(node_id);
    while let Some(node) = curr {
        if node.flags.is_inline_root() {
            return Some(node);
        }
        let next_id = node.layout_parent.get().or(node.parent)?;
        curr = doc.get_node(next_id);
    }
    None
}

/// Resolves a CSS-pixel point `(x, y)` to `(inline_root_id, byte_offset)`.
///
/// Computes coordinates relative to the inline root's content box directly (avoiding `blitz-dom`'s
/// double subtraction of `block_offset`), and when `allow_nearest` is set snaps drags starting or
/// ending in padding, margins, gaps between paragraphs, or past a line's right edge to the nearest
/// selectable text position.
fn find_text_position(doc: &BaseDocument, x: f32, y: f32, allow_nearest: bool) -> Option<(NodeId, usize)> {
    if let Some(hit) = doc.hit(x, y)
        && let Some(inline_root) = inline_root_for(doc, hit.node_id)
        && let Some(info) = inline_root_box(inline_root)
    {
        let local_x = (x - info.left).clamp(0.0, (info.right - info.left).max(0.0));
        let local_y = (y - info.top).clamp(0.0, (info.bottom - info.top).max(0.0));
        if let Some(offset) = inline_root.text_offset_at_point(local_x, local_y) {
            return Some((inline_root.id, offset));
        }
    }
    if !allow_nearest {
        return None;
    }
    let roots = collect_inline_roots(doc);
    if roots.is_empty() {
        return None;
    }
    let best = roots.iter().min_by(|a, b| {
        let dist = |r: &InlineRootBox| -> (f32, f32) {
            let dy = if y < r.top {
                r.top - y
            } else if y > r.bottom {
                y - r.bottom
            } else {
                0.0
            };
            let dx = if x < r.left {
                r.left - x
            } else if x > r.right {
                x - r.right
            } else {
                0.0
            };
            (dy, dx)
        };
        let (ady, adx) = dist(a);
        let (bdy, bdx) = dist(b);
        ady.total_cmp(&bdy).then_with(|| adx.total_cmp(&bdx))
    })?;
    if y < best.top {
        return Some((best.id, 0));
    }
    if y > best.bottom {
        return Some((best.id, best.text_len));
    }
    let node = doc.get_node(best.id)?;
    let local_x = (x.clamp(best.left, best.right) - best.left).max(0.0);
    let local_y = (y.clamp(best.top, best.bottom) - best.top).max(0.0);
    let offset = node
        .text_offset_at_point(local_x, local_y)
        .unwrap_or_else(|| if x <= best.left { 0 } else { best.text_len });
    Some((best.id, offset))
}

fn word_bounds(text: &str, offset: usize) -> Option<(usize, usize)> {
    if text.is_empty() {
        return None;
    }
    let mut at = offset.min(text.len());
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    let classify = |c: char| -> u8 {
        if c.is_whitespace() {
            0
        } else if c.is_alphanumeric() || c == '_' {
            1
        } else {
            2
        }
    };
    let anchor_char = text[at..]
        .chars()
        .next()
        .or_else(|| text[..at].chars().next_back())?;
    let kind = classify(anchor_char);
    let mut start = at;
    for (idx, ch) in text[..at].char_indices().rev() {
        if classify(ch) == kind {
            start = idx;
        } else {
            break;
        }
    }
    let mut end = at;
    for (rel, ch) in text[at..].char_indices() {
        if classify(ch) == kind {
            end = at + rel + ch.len_utf8();
        } else {
            break;
        }
    }
    (start < end).then_some((start, end))
}

/// Whether `text` contains any human-visible character (ignoring whitespace and zero-width
/// preheader padding characters like `\u{200B}`, `\u{200C}`, `\u{FEFF}`, `&nbsp;`).
fn has_visible_text(text: &str) -> bool {
    text.chars().any(|c| {
        !c.is_whitespace()
            && !matches!(
                c,
                '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}'
            )
    })
}

/// Whether an element is explicitly hidden via `hidden` attribute or inline style (common for
/// invisible preheader text before a forwarded body, which must not cause `cut_quotes` to fold the
/// entire visible email away).
fn is_hidden_for_quotes(node: &blitz_dom::Node) -> bool {
    if node.attr(local_name!("hidden")).is_some() {
        return true;
    }
    let Some(style) = node.attr(local_name!("style")) else { return false };
    let mut max_height_zero = false;
    let mut overflow_hidden = false;
    for decl in style.split(';') {
        let Some((name, value)) = decl.split_once(':') else { continue };
        let name = name.trim();
        let value = value.trim().trim_end_matches("!important").trim();
        if name.eq_ignore_ascii_case("display") && value.eq_ignore_ascii_case("none") {
            return true;
        }
        if name.eq_ignore_ascii_case("visibility") && value.eq_ignore_ascii_case("hidden") {
            return true;
        }
        if name.eq_ignore_ascii_case("opacity")
            && value.parse::<f32>().is_ok_and(|o| o <= 0.001)
        {
            return true;
        }
        if name.eq_ignore_ascii_case("font-size") && is_css_zero(value) {
            return true;
        }
        if name.eq_ignore_ascii_case("max-height") && is_css_zero(value) {
            max_height_zero = true;
        }
        if name.eq_ignore_ascii_case("overflow") && value.eq_ignore_ascii_case("hidden") {
            overflow_hidden = true;
        }
    }
    max_height_zero && overflow_hidden
}

fn is_css_zero(value: &str) -> bool {
    let v = value.trim().to_ascii_lowercase();
    matches!(v.as_str(), "0" | "0px" | "0pt" | "0em" | "0rem" | "0%")
}

/// Whether an `<img>` is a 1×1 (or 0×0) tracking pixel that carries no visible email body.
fn is_tracking_pixel(node: &blitz_dom::Node) -> bool {
    let parse_dim = |raw: &str| -> Option<f32> {
        let trimmed = raw.trim().trim_end_matches("px").trim();
        trimmed.parse::<f32>().ok()
    };
    let w = node.attr(local_name!("width")).and_then(parse_dim);
    let h = node.attr(local_name!("height")).and_then(parse_dim);
    matches!((w, h), (Some(w), Some(h)) if w <= 1.0 && h <= 1.0)
}

/// The elements that start quoted history ([`mail_html::QUOTES`]); the outermost of them count.
fn quote_starts(doc: &BaseDocument) -> HashSet<NodeId> {
    doc.query_selector_all(mail_html::QUOTES).map(|ids| ids.into_iter().collect()).unwrap_or_default()
}

/// The colour schemes the mail declares (`colours::schemes`) in its `color-scheme` meta tags and
/// its own style sheets.
fn declared_schemes(doc: &BaseDocument) -> colours::Schemes {
    let nodes = |selector: &str| doc.query_selector_all(selector).unwrap_or_default().into_iter().filter_map(|id| doc.get_node(id));
    let metas: Vec<String> = nodes("meta[name][content]")
        .filter(|meta| {
            meta.attr(local_name!("name"))
                .is_some_and(|name| name.eq_ignore_ascii_case("color-scheme") || name.eq_ignore_ascii_case("supported-color-schemes"))
        })
        .filter_map(|meta| meta.attr(local_name!("content")).map(str::to_string))
        .collect();
    let styles: Vec<String> = nodes("style").map(|style| style.text_content()).collect();
    colours::schemes(metas.iter().map(String::as_str), styles.iter().map(String::as_str))
}

/// A Blitz page's computed styles, for [`colours::recolour`].
struct Styles<'a>(&'a BaseDocument);

impl colours::Page for Styles<'_> {
    type Id = NodeId;

    fn styled(&self, id: NodeId) -> colours::Styled {
        use style::values::computed::BorderStyle;
        use style::values::generics::color::GenericColor;
        use style::values::generics::image::GenericImage;
        let Some(node) = self.0.get_node(id) else { return colours::Styled::Other };
        if let Some(text) = node.text_data() {
            return colours::Styled::Text(text.content.trim().chars().count());
        }
        if !node.is_element() {
            return colours::Styled::Other;
        }
        let Some(styles) = node.primary_styles() else { return colours::Styled::Other };
        let tag = |name| node.data.is_element_with_tag_name(&name);
        let current = styles.clone_color();
        let border = styles.get_border();
        let side = |colour: &GenericColor<_>, style| {
            let none = matches!(style, BorderStyle::None | BorderStyle::Hidden) || matches!(colour, GenericColor::CurrentColor);
            (!none).then(|| rgba(&colour.resolve_to_absolute(&current)))
        };
        colours::Styled::Element(colours::Element {
            color: rgba(&current),
            background: rgba(&styles.clone_background_color().resolve_to_absolute(&current)),
            background_image: styles.get_background().background_image.0.iter().any(|image| !matches!(image, GenericImage::None)),
            page: tag(local_name!("html")) || tag(local_name!("body")),
            img: tag(local_name!("img")),
            link: tag(local_name!("a")) && node.attr(local_name!("href")).is_some(),
            borders: [
                side(&border.border_top_color, border.border_top_style),
                side(&border.border_right_color, border.border_right_style),
                side(&border.border_bottom_color, border.border_bottom_style),
                side(&border.border_left_color, border.border_left_style),
            ],
        })
    }

    fn children(&self, id: NodeId) -> impl Iterator<Item = NodeId> {
        self.0.get_node(id).into_iter().flat_map(|node| node.children.iter().copied())
    }
}

/// A computed colour in sRGB.
fn rgba(colour: &style::color::AbsoluteColor) -> Rgba {
    let [r, g, b, a] = *colour.to_color_space(style::color::ColorSpace::Srgb).raw_components();
    Rgba { r, g, b, a }
}

/// Plain text of `id` with `<br>`, `<p>` and `<div>` boundaries as line breaks, capped at `limit`
/// bytes, for checking desktop Outlook's reply header block.
fn block_text(doc: &BaseDocument, id: NodeId, limit: usize) -> String {
    fn walk(doc: &BaseDocument, id: NodeId, out: &mut String, limit: usize) {
        if out.len() >= limit {
            return;
        }
        let Some(node) = doc.get_node(id) else { return };
        if let Some(text) = node.text_data() {
            out.push_str(&text.content);
            return;
        }
        if !node.is_element() {
            return;
        }
        if node.data.is_element_with_tag_name(&local_name!("br")) {
            out.push('\n');
            return;
        }
        let block = node.data.is_element_with_tag_name(&local_name!("p")) || node.data.is_element_with_tag_name(&local_name!("div"));
        if block {
            out.push('\n');
        }
        for &child in &node.children {
            walk(doc, child, out, limit);
            if out.len() >= limit {
                return;
            }
        }
        if block {
            out.push('\n');
        }
    }
    let mut out = String::new();
    walk(doc, id, &mut out, limit);
    out
}

fn contains_table_or_blockquote(doc: &BaseDocument, id: NodeId) -> bool {
    let mut stack = vec![id];
    while let Some(cur) = stack.pop() {
        let Some(node) = doc.get_node(cur) else { continue };
        if cur != id
            && (node.data.is_element_with_tag_name(&local_name!("table"))
                || node.data.is_element_with_tag_name(&local_name!("blockquote")))
        {
            return true;
        }
        stack.extend(node.children.iter().copied());
    }
    false
}

fn is_outlook_header_div(doc: &BaseDocument, id: NodeId) -> bool {
    let Some(node) = doc.get_node(id) else { return false };
    if !node.data.is_element_with_tag_name(&local_name!("div")) {
        return false;
    }
    let Some(style) = node.attr(local_name!("style")) else { return false };
    if !mail_html::has_visible_border_top(style) || contains_table_or_blockquote(doc, id) {
        return false;
    }
    mail_html::is_outlook_header_text(&block_text(doc, id, 3000))
}

fn is_quote_container_id(doc: &BaseDocument, id: NodeId) -> bool {
    doc.get_node(id)
        .and_then(|node| node.attr(local_name!("id")))
        .is_some_and(|raw| mail_html::QUOTE_CONTAINER_IDS.contains(&mail_html::strip_gmail_id_prefix(raw)))
}

fn is_tail_marker(doc: &BaseDocument, id: NodeId) -> bool {
    let Some(node) = doc.get_node(id) else { return false };
    if node.attr(local_name!("id")).is_some_and(|raw| mail_html::TAIL_QUOTE_IDS.contains(&mail_html::strip_gmail_id_prefix(raw))) {
        return true;
    }
    is_outlook_header_div(doc, id)
}

/// Whether `id` (directly or through a chain of single-element wrapper `<div>`s) is a tail-cutoff
/// boundary whose node and all following siblings in its parent are quoted history.
fn is_tail_cutoff(doc: &BaseDocument, mut id: NodeId) -> bool {
    loop {
        if is_tail_marker(doc, id) {
            return true;
        }
        let Some(node) = doc.get_node(id) else { return false };
        if !node.data.is_element_with_tag_name(&local_name!("div")) {
            return false;
        }
        let mut sole = None;
        for &child_id in &node.children {
            let Some(child) = doc.get_node(child_id) else { continue };
            if child.text_data().is_some_and(|data| !data.content.trim().is_empty()) {
                return false;
            }
            if child.is_element() {
                if sole.is_some() {
                    return false;
                }
                sole = Some(child_id);
            }
        }
        let Some(next) = sole else { return false };
        id = next;
    }
}

/// Leaves `part` of the body: `Main` without its quoted history, `Quoted` only that (moved to the
/// body, in order, under the mail's own head), `Whole` all of it. Mail whose body is nothing but
/// quotes (no text or image outside them) has none to fold and stays whole. Whether it has some.
fn cut_quotes(doc: &mut BaseDocument, part: HtmlPart) -> bool {
    let Some(body) = doc.query_selector("body").ok().flatten() else { return false };
    let starts = quote_starts(doc);
    let mut quotes = Vec::new();
    // Outside the quotes: whether there is text, or an image.
    let (mut text, mut image) = (false, false);
    fn collect(
        doc: &BaseDocument,
        parent: NodeId,
        starts: &HashSet<NodeId>,
        quotes: &mut Vec<NodeId>,
        text: &mut bool,
        image: &mut bool,
    ) {
        let Some(node) = doc.get_node(parent) else { return };
        let children = &node.children;
        let mut prev_element = None;
        for (index, &child_id) in children.iter().enumerate() {
            let Some(child) = doc.get_node(child_id) else { continue };
            if child.is_element() && is_tail_cutoff(doc, child_id) {
                if let Some(prev_id) = prev_element
                    && doc.get_node(prev_id).is_some_and(|prev| prev.data.is_element_with_tag_name(&local_name!("hr")))
                    && !quotes.contains(&prev_id)
                {
                    quotes.push(prev_id);
                }
                for &sib_id in &children[index..] {
                    if let Some(sib) = doc.get_node(sib_id)
                        && (sib.is_element() || sib.text_data().is_some_and(|data| !data.content.trim().is_empty()))
                    {
                        quotes.push(sib_id);
                    }
                }
                return;
            }
            if starts.contains(&child_id) || (child.is_element() && is_quote_container_id(doc, child_id)) {
                quotes.push(child_id);
                if child.is_element() {
                    prev_element = Some(child_id);
                }
                continue;
            }
            if child.is_element() && is_hidden_for_quotes(child) {
                prev_element = Some(child_id);
                continue;
            }
            *text |= child.text_data().is_some_and(|data| has_visible_text(&data.content));
            *image |= child.data.is_element_with_tag_name(&local_name!("img")) && !is_tracking_pixel(child);
            if child.is_element() {
                prev_element = Some(child_id);
                collect(doc, child_id, starts, quotes, text, image);
            }
        }
    }
    collect(doc, body, &starts, &mut quotes, &mut text, &mut image);
    if quotes.is_empty() || !(text || image) {
        return false;
    }
    let mut mutator = doc.mutate();
    match part {
        HtmlPart::Whole => {}
        HtmlPart::Main => {
            for id in quotes {
                mutator.remove_and_drop_node(id);
            }
        }
        HtmlPart::Quoted => {
            let rest = mutator.child_ids(body);
            mutator.append_children(body, &quotes);
            for id in rest {
                if !quotes.contains(&id) {
                    mutator.remove_and_drop_node(id);
                }
            }
        }
    }
    true
}

/// Wraps each run of a table's, row group's or row's children that are no table part (cells a
/// phone `@media` rule made blocks, as in Zillow's cards) in a cell, inside a row unless the
/// parent is one, as CSS does with anonymous boxes and WebKit shows them: Blitz makes no
/// anonymous table boxes and drops such children (MS-165). Which children are loose changes with
/// the width, so the wrappers of the last pass are undone when they differ, their children keeping
/// the styles they had. Returns whether the tree changed; it is then laid out again from scratch.
fn wrap_loose_table_parts(doc: &mut BaseDocument) -> bool {
    let Some(root) = doc.try_root_element().map(|root| root.id) else { return false };
    let mut runs = Vec::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let Some(node) = doc.get_node(id) else { continue };
        if node.primary_styles().is_some_and(|style| style.clone_display().inside() == DisplayInside::Table) {
            loose_runs(doc, id, false, &mut runs);
        }
        stack.extend(node.children.iter().copied());
    }
    let wrappers = doc.query_selector_all(&format!("{LOOSE_ROW}, {LOOSE_CELL}")).map(|ids| ids.to_vec()).unwrap_or_default();
    let mut wrapped: Vec<(Vec<NodeId>, bool)> = wrappers
        .iter()
        .filter_map(|&id| doc.get_node(id))
        .filter(|node| is_wrapper(node, LOOSE_CELL))
        .map(|cell| {
            let in_row = cell.parent.and_then(|parent| doc.get_node(parent)).is_some_and(|parent| is_wrapper(parent, LOOSE_ROW));
            (cell.children.to_vec(), in_row)
        })
        .collect();
    runs.sort_unstable();
    wrapped.sort_unstable();
    if runs == wrapped {
        return false;
    }
    let mut mutator = doc.mutate();
    for id in wrappers {
        let children = mutator.child_ids(id);
        mutator.insert_nodes_before(id, &children);
        mutator.remove_and_drop_node(id);
    }
    let element = |mutator: &mut blitz_dom::DocumentMutator, name: &str, display: &str| {
        let id = mutator.create_element(QualName::new(None, ns!(html), name.into()), Vec::new());
        mutator.set_style_property(id, "display", display);
        id
    };
    for (run, in_row) in runs {
        let cell = element(&mut mutator, LOOSE_CELL, "table-cell");
        let outer = if in_row {
            let row = element(&mut mutator, LOOSE_ROW, "table-row");
            mutator.append_children(row, &[cell]);
            row
        } else {
            cell
        };
        mutator.insert_nodes_before(run[0], &[outer]);
        mutator.append_children(cell, &run);
    }
    true
}

/// Whether `node` is one of [`wrap_loose_table_parts`]'s `name` wrappers.
fn is_wrapper(node: &blitz_dom::Node, name: &str) -> bool {
    node.data.is_element_with_tag_name(&blitz_dom::LocalName::from(name))
}

/// The runs of `parent`'s loose children, as [`wrap_loose_table_parts`] wraps them, and of its
/// row groups' and rows' unless `parent` is a row; each with whether it needs a row of its own.
/// The wrappers already there count as their children.
fn loose_runs(doc: &BaseDocument, parent: NodeId, row: bool, runs: &mut Vec<(Vec<NodeId>, bool)>) {
    let mut run = Vec::new();
    for child in table_parts(doc, parent) {
        let Some(style) = doc.get_node(child).filter(|node| node.is_element()).and_then(|node| node.primary_styles()) else {
            continue;
        };
        let display = style.clone_display();
        match display.outside() {
            // No box: it splits no run.
            DisplayOutside::None => continue,
            DisplayOutside::Block | DisplayOutside::Inline if !style.clone_position().is_absolutely_positioned() => {
                run.push(child);
                continue;
            }
            _ => {}
        }
        if !run.is_empty() {
            runs.push((std::mem::take(&mut run), !row));
        }
        if !row {
            match display.inside() {
                DisplayInside::TableRowGroup | DisplayInside::TableHeaderGroup | DisplayInside::TableFooterGroup => {
                    loose_runs(doc, child, false, runs)
                }
                DisplayInside::TableRow => loose_runs(doc, child, true, runs),
                _ => {}
            }
        }
    }
    if !run.is_empty() {
        runs.push((run, !row));
    }
}

/// `parent`'s children, with the children of [`wrap_loose_table_parts`]'s wrappers in their place.
fn table_parts(doc: &BaseDocument, parent: NodeId) -> Vec<NodeId> {
    let Some(node) = doc.get_node(parent) else { return Vec::new() };
    let mut found = Vec::with_capacity(node.children.len());
    for &child in &node.children {
        match doc.get_node(child) {
            Some(wrapper) if is_wrapper(wrapper, LOOSE_ROW) || is_wrapper(wrapper, LOOSE_CELL) => found.extend(table_parts(doc, child)),
            _ => found.push(child),
        }
    }
    found
}

/// How far right the document's tables and images reach, in CSS pixels: a fixed-width table
/// nested in a narrower one overflows its cell, which the root's scroll width does not count.
fn content_width(doc: &BaseDocument) -> f32 {
    let wide = doc.query_selector_all("table, img").unwrap_or_default();
    wide.iter()
        .filter_map(|&id| doc.get_node(id))
        .map(|node| node.absolute_position(0.0, 0.0).x + node.final_layout().size.width)
        .fold(0.0, f32::max)
}

/// What a page's requests may get, as [`sanitize`] finds it: the removed elements' URLs no
/// answer, the rest as [`Gate`] decides.
#[derive(Default)]
struct Allowed {
    dropped: HashSet<String>,
    /// The linked stylesheets.
    links: HashSet<String>,
    /// What the mail's own `<style>`s ask for.
    asks: Asks,
    /// The characters of the body's text, sorted, which a font file's `unicode-range` must cover.
    text: Vec<u32>,
}

/// Removes [`REMOVED`] elements, maps [`BACKGROUNDS`] attributes and adds [`MAIL_CSS`].
fn sanitize(doc: &mut BaseDocument) -> Allowed {
    let urls = |doc: &BaseDocument, selector: &str, names: &[&str]| -> (Vec<NodeId>, HashSet<String>) {
        let ids = doc.query_selector_all(selector).map(|ids| ids.to_vec()).unwrap_or_default();
        let urls = ids
            .iter()
            .filter_map(|&id| doc.get_node(id))
            .flat_map(|node| names.iter().filter_map(|&name| node.attr(blitz_dom::LocalName::from(name))))
            // As Blitz resolves them for its requests.
            .filter_map(|raw| doc.base_url().join(raw).ok())
            .map(|url| url.to_string())
            .collect();
        (ids, urls)
    };
    let (removed, dropped) = urls(doc, REMOVED, &["src", "data"]);
    let (_, links) = urls(doc, LINKS, &["href"]);
    let body = doc.query_selector("body").ok().flatten().and_then(|id| doc.get_node(id));
    let mut text: Vec<u32> = body.map(|body| body.text_content()).unwrap_or_default().chars().map(u32::from).collect();
    text.sort_unstable();
    text.dedup();
    let mut asks = Asks::default();
    for id in doc.query_selector_all("style").unwrap_or_default().iter() {
        let Some(css) = doc.get_node(*id).map(|node| node.text_content()) else { continue };
        let lower = css.to_ascii_lowercase();
        if lower.contains("@font-face") || lower.contains("@import") {
            asks.extend(scan(&css, doc.base_url(), &text));
        }
    }
    let backgrounds: Vec<(NodeId, String)> = doc
        .query_selector_all(BACKGROUNDS)
        .unwrap_or_default()
        .iter()
        .filter_map(|&id| Some((id, doc.get_node(id)?.attr(local_name!("background"))?.trim().to_string())))
        .filter(|(_, url)| !url.is_empty())
        .collect();
    let head = doc.query_selector("head").ok().flatten();
    let mut mutator = doc.mutate();
    for id in removed {
        if mutator.node_has_parent(id) {
            mutator.remove_and_drop_node(id);
        }
    }
    if let Some(head) = head {
        let style = |mutator: &mut blitz_dom::DocumentMutator, css: &str| {
            let style = mutator.create_element(QualName::new(None, ns!(html), local_name!("style")), Vec::new());
            let text = mutator.create_text_node(css);
            mutator.append_children(style, &[text]);
            style
        };
        if !backgrounds.is_empty() {
            // A presentational hint yields to every author rule: zero specificity, ahead of the
            // mail's own styles.
            let mut css = String::new();
            for (mark, (id, url)) in backgrounds.iter().enumerate() {
                mutator.set_attribute(*id, QualName::new(None, ns!(), BACKGROUND_MARK.into()), &mark.to_string());
                css.push_str(&format!(":where([{BACKGROUND_MARK}=\"{mark}\"]) {{ background-image: url(\"{}\") }}\n", css_string(url)));
            }
            let hints = style(&mut mutator, &css);
            mutator.prepend_nodes(head, &[hints]);
        }
        let reader = style(&mut mutator, &MAIL_CSS);
        mutator.append_children(head, &[reader]);
    }
    drop(mutator);
    Allowed { dropped, links, asks, text }
}

/// `value` as the inside of a CSS double-quoted string.
fn css_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => out.push_str(&format!("\\{:x} ", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// A page's link to its thread: Blitz calls it when a resource arrives.
struct PageShell {
    id: u64,
    /// Nesting depth of internal mutations on the pages' thread that must not emit `Job::Arrived`.
    quiet: AtomicUsize,
}

struct QuietGuard(Arc<PageShell>);

impl Drop for QuietGuard {
    fn drop(&mut self) {
        self.0.quiet.fetch_sub(1, Ordering::Relaxed);
    }
}

impl PageShell {
    fn quiet(self: &Arc<Self>) -> QuietGuard {
        self.quiet.fetch_add(1, Ordering::Relaxed);
        QuietGuard(Arc::clone(self))
    }
}

impl ShellProvider for PageShell {
    fn request_redraw(&self) {
        if self.quiet.load(Ordering::Relaxed) == 0 {
            send(Job::Arrived { id: self.id });
        }
    }
}

/// A page's resources: held until parsing ends and what the page may read is known, then
/// answered; what it asks of the web held back, while the page may not read it, until
/// [`Gate::load_remote`].
struct Gate {
    shared: Arc<GateShared>,
}

/// What a page's requests share with the fetches answering them.
struct GateShared {
    state: Mutex<GateState>,
    resources: Arc<Resources>,
    /// When the page was first laid out, and when it was let read the web after that.
    shown: OnceLock<Instant>,
    loaded: OnceLock<Instant>,
    /// Set when a stylesheet is handed to the page: its colours move at the next layout.
    sheet_arrived: AtomicBool,
}

#[derive(Default)]
struct GateState {
    open: bool,
    held: Vec<(Request, Box<dyn NetHandler>)>,
    /// Whether the page may read the web, and what it asked of it while it may not.
    remote: bool,
    blocked: Vec<(Request, Box<dyn NetHandler>)>,
    /// The removed elements' URLs: never answered.
    dropped: HashSet<String>,
    /// The stylesheets the page may read, each with whether its own `@import`s may be read: a
    /// linked one's may, an imported one's may not.
    sheets: HashMap<String, bool>,
    /// The font files of `@font-face` rules covering some of the page's text.
    fonts: HashSet<String>,
    /// What the page's stylesheets name that it never reads: fonts covering none of its text,
    /// imports more than one level deep.
    skipped: HashSet<String>,
    text: Arc<Vec<u32>>,
    sheets_read: usize,
    fonts_read: usize,
}

impl GateState {
    /// Takes in what a stylesheet asks for; its imports may be read when `imports` says so.
    fn learn(&mut self, asks: Asks, imports: bool) {
        for url in asks.fonts {
            self.skipped.remove(&url);
            self.fonts.insert(url);
        }
        for url in asks.skipped {
            if !self.fonts.contains(&url) {
                self.skipped.insert(url);
            }
        }
        for url in asks.imports {
            if imports {
                self.skipped.remove(&url);
                self.sheets.entry(url).or_insert(false);
            } else if !self.sheets.contains_key(&url) {
                self.skipped.insert(url);
            }
        }
    }
}

impl GateShared {
    /// Whether what arrives now comes [`Resources::late`] after the page was first shown, or
    /// after it was let read the web.
    fn late(&self) -> bool {
        let since = self.loaded.get().or(self.shown.get());
        since.is_some_and(|since| since.elapsed() >= self.resources.late)
    }

    /// A stylesheet: what it asks for is learned before Blitz reads it and asks.
    async fn read_sheet(self: Arc<Self>, url: Url, imports: bool, handler: Box<dyn NetHandler>) {
        let Some(css) = self.resources.read(&url, SHEET_CAP, |body| std::str::from_utf8(body).is_ok()).await else {
            return refuse(url, handler);
        };
        let css_str = std::str::from_utf8(&css).unwrap_or_default();
        let css = match sanitize_css_imports(css_str, &url) {
            Cow::Borrowed(_) => css,
            Cow::Owned(cleaned) => Bytes::from(cleaned.into_bytes()),
        };
        let text = self.state.lock().unwrap().text.clone();
        let asks = scan(std::str::from_utf8(&css).unwrap_or_default(), &url, &text);
        self.state.lock().unwrap().learn(asks, imports);
        self.sheet_arrived.store(true, Ordering::Relaxed);
        handler.bytes(url.to_string(), css);
    }

    /// A font file; one arriving late is only cached.
    async fn read_font(self: Arc<Self>, url: Url, handler: Box<dyn NetHandler>) {
        if let Some(font) = self.resources.read(&url, FONT_CAP, is_font).await
            && !self.late()
        {
            handler.bytes(url.to_string(), font);
        }
    }
}

impl Gate {
    fn new(resources: Arc<Resources>, remote: bool) -> Self {
        let state = Mutex::new(GateState { remote, ..GateState::default() });
        let shared = GateShared {
            state,
            resources,
            shown: OnceLock::new(),
            loaded: OnceLock::new(),
            sheet_arrived: AtomicBool::new(false),
        };
        Self { shared: Arc::new(shared) }
    }

    fn open(&self, allowed: Allowed) {
        let held = {
            let mut state = self.shared.state.lock().unwrap();
            state.open = true;
            state.dropped = allowed.dropped;
            state.text = Arc::new(allowed.text);
            state.sheets = allowed.links.into_iter().map(|url| (url, true)).collect();
            state.learn(allowed.asks, true);
            std::mem::take(&mut state.held)
        };
        for (request, handler) in held {
            self.fetch(0, request, handler);
        }
    }

    /// Lets the page read the web: what it held back is asked for now.
    fn load_remote(&self) {
        let blocked = {
            let mut state = self.shared.state.lock().unwrap();
            if state.remote {
                return;
            }
            state.remote = true;
            std::mem::take(&mut state.blocked)
        };
        // Fonts it held back are no surprise now: they swap in as they come.
        self.shared.loaded.get_or_init(Instant::now);
        for (request, handler) in blocked {
            self.fetch(0, request, handler);
        }
    }

    /// Whether the page holds back something it asked of the web.
    fn blocked(&self) -> bool {
        !self.shared.state.lock().unwrap().blocked.is_empty()
    }
}

impl NetProvider for Gate {
    fn fetch(&self, _doc_id: usize, request: Request, handler: Box<dyn NetHandler>) {
        let mut state = self.shared.state.lock().unwrap();
        if !state.open {
            state.held.push((request, handler));
            return;
        }
        // Only `https:` leaves the machine; what the page never reads anyway isn't held back.
        if !state.remote
            && request.url.scheme() == "https"
            && !state.dropped.contains(request.url.as_str())
            && !state.skipped.contains(request.url.as_str())
        {
            state.blocked.push((request, handler));
            return;
        }
        enum Read {
            Nothing,
            Empty,
            Sheet { imports: bool },
            Font,
            InlineFont,
            Image,
        }
        let url = request.url;
        let (key, https) = (url.as_str(), url.scheme() == "https");
        let read = if state.dropped.contains(key) || state.skipped.contains(key) {
            Read::Nothing
        } else if let Some(&imports) = state.sheets.get(key) {
            if https && state.sheets_read < MAX_SHEETS {
                state.sheets_read += 1;
                Read::Sheet { imports }
            } else {
                Read::Empty
            }
        } else if state.fonts.contains(key) {
            if https && state.fonts_read < MAX_FONTS {
                state.fonts_read += 1;
                Read::Font
            } else if url.scheme() == "data" {
                Read::InlineFont
            } else {
                Read::Nothing
            }
        } else {
            Read::Image
        };
        drop(state);
        match read {
            Read::Nothing => {}
            Read::Empty => refuse(url, handler),
            Read::Sheet { imports } => {
                NET.spawn(self.shared.clone().read_sheet(url, imports, handler));
            }
            Read::Font => {
                NET.spawn(self.shared.clone().read_font(url, handler));
            }
            Read::InlineFont => {
                let font = data_url::DataUrl::process(url.as_str()).ok().and_then(|data| data.decode_to_vec().ok());
                if let Some((font, _)) = font.filter(|(font, _)| font.len() <= FONT_CAP && is_font(font)) {
                    handler.bytes(url.to_string(), Bytes::from(font));
                }
            }
            Read::Image => fetch_image(url, handler, self.shared.resources.web.clone()),
        }
    }

    /// A linked stylesheet never holds the page back from laying out: Blitz waits for those in
    /// the `<head>` unless its provider says it never answers (MS-164).
    fn is_noop(&self) -> bool {
        true
    }
}

/// A raster image from `data:` (at once), the inline cache (`file:`, read off the pages' thread)
/// or `https:`; anything else gets an empty answer.
fn fetch_image(url: Url, handler: Box<dyn NetHandler>, web: Arc<dyn Web>) {
    match url.scheme() {
        "data" => match data_url::DataUrl::process(url.as_str()).ok().and_then(|data| data.decode_to_vec().ok()) {
            Some((bytes, _)) if is_raster_image(&bytes) => handler.bytes(url.to_string(), Bytes::from(bytes)),
            _ => refuse(url, handler),
        },
        "file" => {
            NET.spawn_blocking(move || match mail_html::inline_part(url.as_str()) {
                Some((bytes, _)) => handler.bytes(url.to_string(), Bytes::from(bytes)),
                None => refuse(url, handler),
            });
        }
        "https" => {
            NET.spawn(async move {
                let page = web.get(url.to_string(), IMAGE_CAP).await;
                match page.filter(|page| page.body.len() <= IMAGE_CAP && is_raster_image(&page.body)) {
                    Some(page) => handler.bytes(page.url, Bytes::from(page.body)),
                    None => refuse(url, handler),
                }
            });
        }
        _ => refuse(url, handler),
    }
}

/// An empty answer: an image stays empty, a stylesheet adds nothing.
fn refuse(url: Url, handler: Box<dyn NetHandler>) {
    handler.bytes(url.to_string(), Bytes::new());
}

/// What a stylesheet asks for: the files of its `@font-face` rules, split by whether their
/// `unicode-range` covers any of the page's text, and its `@import`s.
#[derive(Default)]
struct Asks {
    fonts: Vec<String>,
    skipped: Vec<String>,
    imports: Vec<String>,
}

impl Asks {
    fn extend(&mut self, other: Asks) {
        self.fonts.extend(other.fonts);
        self.skipped.extend(other.skipped);
        self.imports.extend(other.imports);
    }
}

/// What `css`, read from `base`, asks for, with `text` the page's characters (sorted). Read with
/// Blitz's own parser, so the URLs are the ones it asks for.
fn scan(css: &str, base: &Url, text: &[u32]) -> Asks {
    use style::context::QuirksMode;
    use style::font_face::Source;
    use style::media_queries::MediaList;
    use style::servo_arc::Arc as ServoArc;
    use style::shared_lock::SharedRwLock;
    use style::stylesheets::{AllowImportRules, CssRule, Origin, Stylesheet, StylesheetInDocument, UrlExtraData};

    let lock = SharedRwLock::new();
    let imports = Imports::default();
    let sheet = Stylesheet::from_str(
        css,
        UrlExtraData::from(base.clone()),
        Origin::Author,
        ServoArc::new(lock.wrap(MediaList::empty())),
        lock.clone(),
        Some(&imports),
        None,
        QuirksMode::NoQuirks,
        AllowImportRules::Yes,
    );
    let guard = lock.read();
    let mut asks = Asks { imports: imports.0.into_inner(), ..Asks::default() };
    // Blitz reads only top-level `@font-face` rules.
    for rule in sheet.contents(&guard).rules(&guard).iter() {
        let CssRule::FontFace(face) = rule else { continue };
        let face = &face.read_with(&guard).descriptors;
        let Some(sources) = &face.src else { continue };
        let urls = sources.0.iter().filter_map(|source| match source {
            Source::Url(source) => source.url.url().map(|url| url.as_str().to_string()),
            Source::Local(_) => None,
        });
        let covered = face.unicode_range.as_ref().is_none_or(|ranges| {
            ranges.iter().any(|range| {
                let first = text.partition_point(|&c| c < range.start);
                text.get(first).is_some_and(|&c| c <= range.end)
            })
        });
        if covered { asks.fonts.extend(urls) } else { asks.skipped.extend(urls) }
    }
    asks
}

/// Records a stylesheet's `@import`s and loads none of them.
#[derive(Default)]
struct Imports(RefCell<Vec<String>>);

impl style::stylesheets::StylesheetLoader for Imports {
    fn request_stylesheet(
        &self,
        url: style::values::CssUrl,
        location: style::values::SourceLocation,
        lock: &style::shared_lock::SharedRwLock,
        _media: style::servo_arc::Arc<style::shared_lock::Locked<style::media_queries::MediaList>>,
        supports: Option<style::stylesheets::import_rule::ImportSupportsCondition>,
        layer: style::stylesheets::import_rule::ImportLayer,
    ) -> style::servo_arc::Arc<style::shared_lock::Locked<style::stylesheets::ImportRule>> {
        if let Some(resolved) = url.url() {
            self.0.borrow_mut().push(resolved.as_str().to_string());
        }
        let stylesheet = style::stylesheets::import_rule::ImportSheet::new_refused();
        style::servo_arc::Arc::new(lock.wrap(style::stylesheets::ImportRule { url, stylesheet, supports, layer, source_location: location }))
    }
}

/// Where a page's remote resources come from.
struct Resources {
    web: Arc<dyn Web>,
    cache: ResourceCache,
    /// See [`LATE`].
    late: Duration,
}

impl Resources {
    /// `url`'s body when `valid` takes it: from the cache while it is fresh, else from the web,
    /// then kept for as long as the answer allows.
    async fn read(&self, url: &Url, cap: usize, valid: fn(&[u8]) -> bool) -> Option<Bytes> {
        if let Some(body) = self.cache.get(url.as_str()) {
            return Some(body);
        }
        let page = self.web.get(url.to_string(), cap).await?;
        if page.body.len() > cap || !valid(&page.body) {
            return None;
        }
        let body = Bytes::from(page.body);
        let lifetime = page.max_age.unwrap_or(DEFAULT_LIFETIME);
        if !lifetime.is_zero() {
            self.cache.put(url.as_str(), &body, lifetime);
        }
        Some(body)
    }
}

/// Stylesheets and fonts kept between opens: a file each in `folder`, named by its URL's hash and
/// holding when it expires, the URL and the body, at most `cap` bytes in all (the least recently
/// used go first); those read this run are also kept in memory.
struct ResourceCache {
    folder: PathBuf,
    cap: u64,
    memory: Mutex<Memory>,
}

#[derive(Default)]
struct Memory {
    entries: HashMap<String, (Bytes, SystemTime)>,
    /// The entries' URLs, oldest first.
    order: VecDeque<String>,
    size: usize,
}

impl ResourceCache {
    fn new(folder: PathBuf, cap: u64) -> Self {
        Self { folder, cap, memory: Mutex::default() }
    }

    /// `url`'s body while it has not expired.
    fn get(&self, url: &str) -> Option<Bytes> {
        let now = SystemTime::now();
        if let Some((body, expires)) = self.memory.lock().unwrap().entries.get(url)
            && *expires > now
        {
            return Some(body.clone());
        }
        let path = self.file(url);
        let data = Bytes::from(fs::read(&path).ok()?);
        let expires = UNIX_EPOCH + Duration::from_secs(u64::from_le_bytes(data.get(..8)?.try_into().ok()?));
        let length = u32::from_le_bytes(data.get(8..12)?.try_into().ok()?) as usize;
        if data.get(12..12 + length)? != url.as_bytes() {
            return None;
        }
        if expires <= now {
            let _ = fs::remove_file(&path);
            return None;
        }
        // Used now: the size cap removes it last.
        let _ = File::options().write(true).open(&path).and_then(|file| file.set_modified(now));
        let body = data.slice(12 + length..);
        self.remember(url, &body, expires);
        Some(body)
    }

    /// Keeps `body` as `url`'s for `lifetime`.
    fn put(&self, url: &str, body: &Bytes, lifetime: Duration) {
        let expires = SystemTime::now().checked_add(lifetime).unwrap_or(SystemTime::now());
        self.remember(url, body, expires);
        if self.write(url, body, expires).is_ok() {
            self.trim();
        }
    }

    fn file(&self, url: &str) -> PathBuf {
        let hash = Sha256::digest(url.as_bytes());
        self.folder.join(hash.iter().map(|byte| format!("{byte:02x}")).collect::<String>())
    }

    fn remember(&self, url: &str, body: &Bytes, expires: SystemTime) {
        if body.len() > MEMORY_CAP {
            return;
        }
        let mut memory = self.memory.lock().unwrap();
        match memory.entries.insert(url.to_string(), (body.clone(), expires)) {
            Some((old, _)) => memory.size -= old.len(),
            None => memory.order.push_back(url.to_string()),
        }
        memory.size += body.len();
        while memory.size > MEMORY_CAP {
            let Some(oldest) = memory.order.pop_front() else { break };
            if let Some((old, _)) = memory.entries.remove(&oldest) {
                memory.size -= old.len();
            }
        }
    }

    /// Written whole under another name, then moved in place, so a reader never sees half of it.
    fn write(&self, url: &str, body: &[u8], expires: SystemTime) -> std::io::Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        fs::create_dir_all(&self.folder)?;
        let seconds = expires.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
        let mut data = Vec::with_capacity(12 + url.len() + body.len());
        data.extend_from_slice(&seconds.to_le_bytes());
        data.extend_from_slice(&(url.len() as u32).to_le_bytes());
        data.extend_from_slice(url.as_bytes());
        data.extend_from_slice(body);
        let path = self.file(url);
        let partial = path.with_extension(format!("{}-{}.part", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::write(&partial, &data)?;
        fs::rename(&partial, &path)
    }

    /// Removes the least recently used files until the folder holds at most `cap` bytes.
    fn trim(&self) {
        let Ok(entries) = fs::read_dir(&self.folder) else { return };
        let mut files: Vec<(SystemTime, u64, PathBuf)> = entries
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let metadata = entry.metadata().ok()?;
                metadata.is_file().then(|| (metadata.modified().unwrap_or(UNIX_EPOCH), metadata.len(), entry.path()))
            })
            .collect();
        let mut total: u64 = files.iter().map(|(_, length, _)| length).sum();
        if total <= self.cap {
            return;
        }
        files.sort_by_key(|(used, _, _)| *used);
        for (_, length, path) in files {
            if total <= self.cap {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                total -= length;
            }
        }
    }
}

/// PNG, JPEG, GIF, WebP, BMP or ICO, by their first bytes.
fn is_raster_image(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG")
        || bytes.starts_with(b"\xFF\xD8\xFF")
        || bytes.starts_with(b"GIF8")
        || (bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"))
        || bytes.starts_with(b"BM")
        || bytes.starts_with(b"\0\0\x01\0")
}

/// WOFF, WOFF2, OpenType or TrueType, by their first bytes, as Blitz tells them apart.
fn is_font(bytes: &[u8]) -> bool {
    [b"wOFF", b"wOF2", b"OTTO", b"true", b"\0\x01\0\0"].iter().any(|magic| bytes.starts_with(*magic))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(html: &str) -> Page {
        part(html, HtmlPart::Whole)
    }

    fn part(html: &str, part: HtmlPart) -> Page {
        Page::open(0, html, part, None, true, &Pages::new().fonts, offline())
    }

    /// A web of the files a test gives, recording what is asked; a file can be held back until
    /// the test lets it go.
    #[derive(Default)]
    struct FakeWeb {
        files: Mutex<HashMap<String, Vec<u8>>>,
        held: Mutex<HashMap<String, oneshot::Receiver<()>>>,
        asked: Mutex<Vec<String>>,
    }

    impl FakeWeb {
        fn file(&self, url: &str, body: impl Into<Vec<u8>>) {
            self.files.lock().unwrap().insert(url.into(), body.into());
        }

        /// Holds `url` back until the sender returned sends or drops.
        fn hold(&self, url: &str) -> oneshot::Sender<()> {
            let (release, held) = oneshot::channel();
            self.held.lock().unwrap().insert(url.into(), held);
            release
        }

        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }
    }

    impl Web for FakeWeb {
        fn get(&self, url: String, cap: usize) -> futures::future::BoxFuture<'static, Option<mailstream_engine::avatars::web::Page>> {
            self.asked.lock().unwrap().push(url.clone());
            let body = self.files.lock().unwrap().get(&url).cloned();
            let held = self.held.lock().unwrap().remove(&url);
            Box::pin(async move {
                if let Some(held) = held {
                    let _ = held.await;
                }
                let body = body?;
                Some(mailstream_engine::avatars::web::Page { body: body[..body.len().min(cap + 1)].to_vec(), url, max_age: None })
            })
        }

        fn txt(&self, _name: String) -> futures::future::BoxFuture<'static, Vec<String>> {
            Box::pin(async { Vec::new() })
        }
    }

    /// A cache folder of its own, empty.
    fn cache_folder() -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let folder = std::env::temp_dir().join(format!("ms164-cache-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&folder);
        folder
    }

    /// Resources from `web`, with a cache of their own.
    fn resources(web: Arc<FakeWeb>, late: Duration) -> Arc<Resources> {
        Arc::new(Resources { web, cache: ResourceCache::new(cache_folder(), CACHE_CAP), late })
    }

    /// Resources from a web that answers nothing.
    fn offline() -> Arc<Resources> {
        resources(Arc::default(), LATE)
    }

    /// Runs `work` on a thread of its own; the test fails when it takes over 10 s.
    fn in_time<T: Send + 'static>(work: impl Future<Output = T> + Send + 'static) -> T {
        let (done, result) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(futures_executor::block_on(work));
        });
        result.recv_timeout(Duration::from_secs(10)).expect("in time")
    }

    /// The page's height, laid out 400 points wide, once `settled` takes it.
    async fn height_when(page: &HtmlPage, settled: impl Fn(f64) -> bool) -> f64 {
        loop {
            let size = page.layout(400.0, 1.0).await.expect("open");
            if settled(size.height) {
                return size.height;
            }
            page.changed(size.version).await.expect("open");
        }
    }

    fn pixel(tile: &HtmlTile, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * tile.width + x) * 4) as usize;
        tile.pixels[at..at + 4].try_into().unwrap()
    }

    #[test]
    fn a_page_is_as_tall_as_its_content() {
        let mut short = page("<p>One line</p>");
        short.lay_out(400.0, 2.0);
        assert!(short.height > 10.0 && short.height < 60.0, "{}", short.height);
        // A layout table's `height: 100%` takes nothing from the viewport.
        let mut table = page(r#"<table height="100%" style="height:100%"><tr><td>Cell</td></tr></table>"#);
        table.lay_out(400.0, 2.0);
        assert!(table.height < 60.0, "{}", table.height);
    }

    #[test]
    fn quoted_history_folds_into_a_page_of_its_own() {
        // Blocks apart by a line each, as mail writes them: the page's text joins text nodes as
        // they come.
        let mail = concat!(
            "<div dir=\"ltr\"><p>New reply</p></div>\n",
            "<div class=\"gmail_quote gmail_quote_container\"><div class=\"gmail_attr\">On Mon, Dan wrote:</div>\n",
            "<blockquote class=\"gmail_quote\">Earlier text</blockquote></div>\n",
            "<div><blockquote type=\"cite\">Apple quote</blockquote>\n<p>Sign-off</p></div>",
        );
        let main = part(mail, HtmlPart::Main);
        assert!(main.quoted);
        assert_eq!(main.text(), "New reply Sign-off");
        let quoted = part(mail, HtmlPart::Quoted);
        assert!(quoted.quoted);
        // The quotes in order, nothing else (moved side by side, their text runs together).
        let text = quoted.text();
        assert!(text.starts_with("On Mon, Dan wrote: Earlier text") && text.ends_with("Apple quote"), "{text}");
        assert!(!text.contains("New reply") && !text.contains("Sign-off"), "{text}");
        assert_eq!(part(mail, HtmlPart::Whole).text(), "New reply On Mon, Dan wrote: Earlier text Apple quote Sign-off");
        // Mail that is nothing but quotes (a bare forward) stays whole; plain mail has none.
        let forward = part("<div id=\"divRplyFwdMsg\">From: Dan</div>\n<blockquote type=\"cite\">All of it</blockquote>", HtmlPart::Main);
        assert!(!forward.quoted);
        assert_eq!(forward.text(), "From: Dan All of it");
        assert!(!part("<p>Plain</p>\n<blockquote>Not a cite</blockquote>", HtmlPart::Main).quoted);
        // A plain-text reply as the engine writes it (`text::plain_to_html`), Yahoo's quote and a
        // cite spelled in capitals fold too.
        let plain = mailstream_engine::text::plain_to_html("Sounds good.\n\nOn Mon, Dan wrote:\n> Lunch?\n> > Earlier\n");
        let main = part(&plain, HtmlPart::Main);
        assert!(main.quoted);
        assert_eq!(main.text(), "Sounds good. On Mon, Dan wrote:");
        assert_eq!(part(&plain, HtmlPart::Quoted).text(), "Lunch? Earlier");
        for quote in ["<div class=\"yahoo_quoted\">Old</div>", "<blockquote type=\"CITE\">Old</blockquote>"] {
            let main = part(&format!("<p>New</p>{quote}"), HtmlPart::Main);
            assert!(main.quoted && main.text() == "New", "{quote}");
        }
    }

    #[test]
    fn outlook_spark_and_spike_quoted_history_folds_cleanly() {
        // Desktop Outlook (Word HTML): reply body followed by a border-top From/Sent/To/Subject
        // header div and the quoted thread as following siblings.
        let outlook_desktop = concat!(
            r#"<div class="WordSection1">"#,
            r#"<p class="MsoNormal">Thanks, let's meet Thursday.</p>"#,
            r#"<div style="border:none;border-top:solid #E1E1E1 1.0pt;padding:3.0pt 0in 0in 0in">"#,
            r#"<p class="MsoNormal"><b><span>From:</span></b> Alex &lt;alex@example.org&gt;<br>"#,
            r#"<b>Sent:</b> Monday, November 16, 2026 9:00 AM<br>"#,
            r#"<b>To:</b> Sam &lt;sam@example.org&gt;<br>"#,
            r#"<b>Subject:</b> Re: Roadmap</p></div>"#,
            r#"<p class="MsoNormal">&nbsp;</p>"#,
            r#"<div><p class="MsoNormal">Earlier thread message one.</p></div>"#,
            r#"<div><p class="MsoNormal">Earlier thread message two.</p></div>"#,
            r#"</div>"#,
        );
        let main = part(outlook_desktop, HtmlPart::Main);
        assert!(main.quoted);
        assert_eq!(main.text(), "Thanks, let's meet Thursday.");
        let quoted = part(outlook_desktop, HtmlPart::Quoted);
        assert!(quoted.quoted);
        let qtext = quoted.text();
        assert!(qtext.contains("From:") && qtext.contains("Earlier thread message one.") && qtext.contains("Earlier thread message two."), "{qtext}");
        assert!(!qtext.contains("Thanks, let's meet Thursday."), "{qtext}");

        // Desktop Outlook when the border-top header div is wrapped in a single-child <div>.
        let outlook_wrapped = concat!(
            r#"<div class="WordSection1">"#,
            r#"<p class="MsoNormal">Looks good to me.</p>"#,
            r#"<div><div style="border:none;border-top:solid #E1E1E1 1.0pt;padding:3.0pt 0in 0in 0in">"#,
            r#"<p class="MsoNormal"><b>From:</b> Alex<br><b>Sent:</b> Mon<br><b>Subject:</b> Sync</p>"#,
            r#"</div></div>"#,
            r#"<div name="messageBodySection"><p>Old reply body</p></div>"#,
            r#"<div name="messageReplySection"><blockquote>Older nested quote</blockquote></div>"#,
            r#"</div>"#,
        );
        let main = part(outlook_wrapped, HtmlPart::Main);
        assert!(main.quoted);
        assert_eq!(main.text(), "Looks good to me.");
        let qtext = part(outlook_wrapped, HtmlPart::Quoted).text();
        assert!(qtext.contains("Old reply body") && qtext.contains("Older nested quote"), "{qtext}");
        assert!(!qtext.contains("Looks good to me."), "{qtext}");

        // Outlook Web: <hr> + #divRplyFwdMsg + trailing siblings, and #appendonsend + trailing siblings.
        let owa = concat!(
            r#"<div><p>Sounds great.</p></div>"#,
            r#"<hr>"#,
            r#"<div id="divRplyFwdMsg"><b>From:</b> Dan<br><b>Sent:</b> Tue</div>"#,
            r#"<div><p>Original body after divRplyFwdMsg</p></div>"#,
        );
        let main = part(owa, HtmlPart::Main);
        assert!(main.quoted && main.text() == "Sounds great.", "{}", main.text());
        let qtext = part(owa, HtmlPart::Quoted).text();
        assert!(qtext.contains("From: Dan") && qtext.contains("Original body after divRplyFwdMsg"), "{qtext}");

        let append_on_send = concat!(
            r#"<div><p>On it.</p></div>"#,
            r#"<div id="appendonsend"></div><hr>"#,
            r#"<div id="divRplyFwdMsg">From: Dan</div>"#,
            r#"<div><p>Trailing history</p></div>"#,
        );
        let main = part(append_on_send, HtmlPart::Main);
        assert!(main.quoted && main.text() == "On it.", "{}", main.text());
        assert!(part(append_on_send, HtmlPart::Quoted).text().contains("Trailing history"));

        // Outlook Mac / Mobile / new Outlook (`#mail-editor-reference-message-container`), both
        // bare and with Gmail's `m_<digits>` id prefix, and when the container id is absent so
        // only the CSS longhand top-border header (`border-width: 1pt medium medium; border-style:
        // solid none none`) marks the boundary.
        let outlook_mac_mobile = concat!(
            r#"<div dir="ltr">Cheers</div><div dir="ltr">Sam</div>"#,
            r#"<div id="mail-editor-reference-message-container">"#,
            r#"<div style="padding: 3pt 0in 0in; border-width: 1pt medium medium; border-style: solid none none; border-color: rgb(181, 196, 223) currentcolor currentcolor;">"#,
            r#"<div style="text-align: left; font-size: 12pt; color: black;">"#,
            r#"<b>From: </b>alex@example.org &lt;alex@example.org&gt;<br>"#,
            r#"<b>Date: </b>Monday, November 23, 2026 at 3:12 AM<br>"#,
            r#"<b>To: </b>Sam &lt;sam@example.org&gt;<br>"#,
            r#"<b>Subject: </b>Re: Release notes<br><br></div></div>"#,
            r#"<div id="mail-editor-reference-message-body"><p>Earlier message body.</p></div>"#,
            r#"</div>"#,
        );
        let main = part(outlook_mac_mobile, HtmlPart::Main);
        assert!(main.quoted && main.text() == "CheersSam", "{}", main.text());
        let qtext = part(outlook_mac_mobile, HtmlPart::Quoted).text();
        assert!(qtext.contains("From:") && qtext.contains("Earlier message body."), "{qtext}");

        let outlook_mac_gmail_prefixed = outlook_mac_mobile
            .replace(r#"id="mail-editor-reference-message-container""#, r#"id="m_6900309819208902883mail-editor-reference-message-container""#);
        let main = part(&outlook_mac_gmail_prefixed, HtmlPart::Main);
        assert!(main.quoted && main.text() == "CheersSam", "{}", main.text());
        assert!(part(&outlook_mac_gmail_prefixed, HtmlPart::Quoted).text().contains("Earlier message body."));

        // Without the container id, the CSS longhand top-border header still cuts the tail.
        let outlook_mac_no_id = outlook_mac_mobile.replace(r#" id="mail-editor-reference-message-container""#, "");
        let main = part(&outlook_mac_no_id, HtmlPart::Main);
        assert!(main.quoted && main.text() == "CheersSam", "{}", main.text());
        assert!(part(&outlook_mac_no_id, HtmlPart::Quoted).text().contains("Earlier message body."));

        // Gmail-prefixed OWA `#divRplyFwdMsg` with preceding `<hr>` and trailing siblings.
        let owa_gmail_prefixed = concat!(
            r#"<div><p>Sounds great.</p></div>"#,
            r#"<hr style="display:inline-block;width:98%">"#,
            r#"<div id="m_-7080766174707785600divRplyFwdMsg" dir="ltr"><b>From:</b> Dan<br><b>Sent:</b> Tue</div>"#,
            r#"<div><p>Prefixed OWA history</p></div>"#,
        );
        let main = part(owa_gmail_prefixed, HtmlPart::Main);
        assert!(main.quoted && main.text() == "Sounds great.", "{}", main.text());
        assert!(part(owa_gmail_prefixed, HtmlPart::Quoted).text().contains("Prefixed OWA history"));

        // Spark (div[name="messageReplySection"]), Spike/Hop (.hop_extra), ProtonMail and Outlook for Mac.
        for quote in [
            r#"<div name="messageReplySection"><div>On Mon, Alex wrote:</div><blockquote>Old Spark</blockquote></div>"#,
            r#"<div class="hop_extra">On Mon, Alex wrote:<blockquote class="hop_quote">Old Spike</blockquote></div>"#,
            r#"<div class="protonmail_quote">Old Proton</div>"#,
            r#"<div id="OLK_SRC_BODY_SECTION">Old Outlook Mac</div>"#,
            r#"<div id="m_-123456OLK_SRC_BODY_SECTION">Old Outlook Mac via Gmail</div>"#,
        ] {
            let main = part(&format!("<div>Reply</div>{quote}"), HtmlPart::Main);
            assert!(main.quoted && main.text() == "Reply", "{quote}: {}", main.text());
        }

        // False-positive guards: normal bordered prose, border-top:none, table-containing card,
        // and bare forward (nothing above header) must not fold.
        for keep_whole in [
            r#"<p>Intro</p><div style="border-top:1px solid #ddd"><p>From: the product team<br>Here is this week's digest.</p></div>"#,
            r#"<p>Intro</p><div style="border-top:none"><p>From: Alex<br>Sent: Mon</p></div><p>After</p>"#,
            r#"<p>Intro</p><div style="border-top:1px solid #ddd"><p>From: Alex<br>Sent: Mon</p><table><tr><td>Card</td></tr></table></div>"#,
            r#"<div style="border-top:solid #E1E1E1 1.0pt"><p><b>From:</b> Alex<br><b>Sent:</b> Mon</p></div><div><p>Bare forward body</p></div>"#,
        ] {
            let main = part(keep_whole, HtmlPart::Main);
            assert!(!main.quoted, "should not fold: {keep_whole}");
        }
    }

    #[test]
    fn mail_that_looks_like_xhtml_is_read_as_html() {
        // A Linear notification, as the reader's preparation writes it back: its XHTML doctype
        // first, then HTML that isn't well-formed XML (a `<link>` without its `/>`). Blitz's own
        // entry point read that as XML, where the `<link>` swallowed the page: a few points tall,
        // blank (MS-173). The same goes for an `<html xmlns=…>` root or an `<?xml` line.
        let body = concat!(
            r##"<body bgcolor="#F9F8F9" style="margin:0;padding:0">"##,
            r##"<table width="100%" bgcolor="#F9F8F9"><tbody><tr><td align="center">"##,
            r#"<link rel="preload" as="image" href="https://example.com/logo.png">"#,
            r#"<table id="main" width="502" style="width:502px;margin:24px;max-width:90vw" border="0" cellspacing="0" cellpadding="0">"#,
            r#"<tbody><tr><td><h1 style="font-size:24px;margin:0 0 24px">You have an unread notification</h1>"#,
            r#"<p>Someone&nbsp;commented on an issue:<br>First line</p><hr style="margin:12px 0">"#,
            r#"<div style="height:200px">Comment</div></td></tr></tbody></table>"#,
            "</td></tr></tbody></table></body></html>",
        );
        let head = r#"<head><meta http-equiv="Content-Type" content="text/html; charset=utf-8"><title>Notification</title></head>"#;
        let root = r#"<html dir="ltr" xmlns="http://www.w3.org/1999/xhtml" xmlns:v="urn:schemas-microsoft-com:vml">"#;
        let doctype = r#"<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" "http://www.w3.org/TR/xhtml1/DTD/xhtml1-strict.dtd">"#;
        for html in [
            format!("{doctype}{root}{head}{body}"),
            format!("{root}{head}{body}"),
            format!(r#"<?xml version="1.0" encoding="utf-8"?>{doctype}{root}{head}{body}"#),
        ] {
            let mut page = page(&html);
            page.lay_out(600.0, 1.0);
            assert!(page.height > 300.0, "{} for {}", page.height, &html[..40]);
            // Every element after the `<link>` is there, `&nbsp;` and `<br>` read as HTML.
            let text = page.text();
            assert_eq!(text, "You have an unread notificationSomeone commented on an issue:First lineComment");
        }
    }

    #[test]
    fn content_wider_than_the_page_zooms_out_to_fit() {
        let mut page = page(concat!(
            r#"<table width="100%"><tr><td align="center">"#,
            r#"<table width="600" style="max-width:600px"><tr><td>Newsletter</td></tr></table>"#,
            "</td></tr></table>",
        ));
        page.lay_out(300.0, 1.0);
        assert!((page.zoom - 0.5).abs() < 0.05, "zoom {}", page.zoom);
        page.lay_out(800.0, 1.0);
        assert_eq!(page.zoom, 1.0);
    }

    #[test]
    fn base_zoom_scales_reflowing_html_while_still_fitting_wide_tables() {
        let mut reflow = page("<p>Short mobile paragraph that wraps cleanly.</p>");
        reflow.lay_out_scaled(337.0, 3.25, 1.0);
        let normal_height = reflow.height;
        reflow.lay_out_scaled(337.0, 3.25, 16.0 / 14.0);
        assert!((reflow.zoom - (16.0 / 14.0)).abs() < 1e-3, "zoom {}", reflow.zoom);
        assert!(reflow.height >= normal_height, "scaled {} vs {}", reflow.height, normal_height);

        let mut wide = page(r#"<table width="600" style="width:600px"><tr><td>Fixed newsletter</td></tr></table>"#);
        wide.lay_out_scaled(300.0, 3.25, 16.0 / 14.0);
        assert!((wide.zoom - 0.5).abs() < 0.05, "wide table should still shrink to fit: zoom {}", wide.zoom);
    }

    #[test]
    fn links_are_found_not_followed() {
        let mut page = page(r#"<a href=" https://example.com/a " style="display:block;height:40px">Link</a><p style="height:40px">Text</p>"#);
        page.lay_out(400.0, 1.0);
        assert_eq!(page.link_at(10.0, 10.0).as_deref(), Some("https://example.com/a"));
        assert_eq!(page.link_at(10.0, 60.0), None);
    }

    #[test]
    fn frames_and_plugins_are_removed_and_a_stylesheet_never_holds_the_page() {
        let web = Arc::new(FakeWeb::default());
        web.file("https://example.com/a.css", "p { margin: 40px }");
        let _held = web.hold("https://example.com/a.css");
        let mut page = Page::open(
            0,
            concat!(
                r#"<html><head><link rel="stylesheet" href="https://example.com/a.css"></head><body>"#,
                r#"<iframe src="https://example.com/frame"></iframe><iframe srcdoc="<p>inner</p>"></iframe>"#,
                r#"<object data="https://example.com/o"></object><p>Kept</p></body></html>"#,
            ),
            HtmlPart::Whole,
            None,
            true,
            &Pages::new().fonts,
            resources(web.clone(), LATE),
        );
        // The stylesheet is still on its way, and the page lays out without it (MS-164).
        page.lay_out(400.0, 1.0);
        assert!(!page.doc.as_ref().has_pending_critical_resources());
        assert!(page.height > 10.0, "{}", page.height);
        let doc = page.doc.as_ref();
        assert_eq!(doc.query_selector_all("iframe, object").unwrap().len(), 0);
        assert_eq!(doc.query_selector_all("p").unwrap().len(), 1);
    }

    #[test]
    fn a_page_without_remote_reads_nothing_from_the_web_until_let() {
        let web = Arc::new(FakeWeb::default());
        let png = data_url::DataUrl::process(PNG).unwrap().decode_to_vec().unwrap().0;
        web.file("https://img.test/a.png", png);
        web.file("https://img.test/a.css", "p { margin: 40px 0 }");
        let mail = concat!(
            r#"<link rel="stylesheet" href="https://img.test/a.css">"#,
            r#"<img src="https://img.test/a.png" style="display:block;width:100px"><p>Text</p>"#,
        );
        let page = HtmlPage::open(mail.into(), HtmlPart::Whole, None, false, resources(web.clone(), LATE));
        let before = {
            let page = page.clone();
            in_time(async move { page.layout(400.0, 1.0).await.unwrap() })
        };
        assert!(before.blocked);
        std::thread::sleep(Duration::from_millis(200));
        assert!(web.asked().is_empty(), "{:?}", web.asked());
        // Let: the image and the stylesheet are read, and the page grows by both.
        page.load_remote();
        let after = in_time(async move {
            loop {
                let size = page.layout(400.0, 1.0).await.unwrap();
                if size.height > before.height + 90.0 {
                    return size;
                }
                page.changed(size.version).await.unwrap();
            }
        });
        assert!(!after.blocked);
        let expected = HashSet::from(["https://img.test/a.png".to_string(), "https://img.test/a.css".to_string()]);
        assert!((0..200).any(|_| web.asked().into_iter().collect::<HashSet<_>>() == expected || {
            std::thread::sleep(Duration::from_millis(25));
            false
        }), "{:?}", web.asked());
    }

    #[test]
    fn only_raster_images_are_read() {
        let file = std::env::temp_dir().join("ms147-file-probe.png");
        std::fs::write(&file, b"\x89PNG").unwrap();
        struct Probe(Arc<Mutex<Vec<usize>>>);
        impl NetHandler for Probe {
            fn bytes(self: Box<Self>, _url: String, bytes: Bytes) {
                self.0.lock().unwrap().push(bytes.len());
            }
        }
        let got = Arc::new(Mutex::new(Vec::new()));
        for url in [
            "data:image/png;base64,iVBORw0K".to_string(),
            "data:font/woff2;base64,d09GMgABAAA".into(),
            "data:text/css,p{color:red}".into(),
            // A file outside the inline cache (answered off this thread).
            format!("file://{}", file.display()),
            "http://example.com/a.png".into(),
            "javascript:alert(1)".into(),
            // A protocol-relative image, as the page resolves it.
            Url::parse(BASE_URL).unwrap().join("//example.com/a.png").unwrap().to_string(),
        ] {
            fetch_image(Url::parse(&url).unwrap(), Box::new(Probe(got.clone())), Arc::new(FakeWeb::default()));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while got.lock().unwrap().len() < 7 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut sizes = got.lock().unwrap().clone();
        sizes.sort_unstable();
        assert_eq!(sizes, [0, 0, 0, 0, 0, 0, 6]);
        assert!(is_raster_image(b"\x89PNG\r\n") && !is_raster_image(b"body { color: red }"));
        assert!(is_font(b"wOF2\0\x01\0\0") && is_font(b"\0\x01\0\0\0\x10") && !is_font(b"body { color: red }"));
    }

    #[test]
    fn tiles_draw_the_part_asked_for() {
        let mut page = page(r#"<div style="height:100px;background:#ff0000"></div><div style="height:100px;background:#0000ff"></div>"#);
        let top = page.tile(100.0, 2.0, 0.0, 50.0);
        assert_eq!((top.width, top.height), (200, 100));
        let below = page.tile(100.0, 2.0, 120.0, 50.0);
        assert_eq!(pixel(&top, 100, 50)[..3], [255, 0, 0]);
        assert_eq!(pixel(&below, 100, 50)[..3], [0, 0, 255]);
    }

    #[test]
    fn a_drag_selects_text() {
        let mut page = page("<p style='margin:0'>Alpha beta gamma delta</p>");
        page.lay_out(400.0, 1.0);
        assert!(page.select((2.0, 8.0), (60.0, 8.0)));
        // Past the line's end the selection keeps where it reached.
        assert!(page.select((2.0, 8.0), (390.0, 8.0)));
        assert!(page.doc.get_selected_text().unwrap().starts_with("Alpha"));
        assert!(!page.select((10.0, 300.0), (20.0, 300.0)));
    }

    #[test]
    fn relative_urls_resolve_and_load_nothing() {
        // A Google security alert links its font protocol-relative; the default base made Blitz
        // panic on that (MS-161).
        let mut page = page(concat!(
            r#"<html><head><link href="//fonts.example.com/css?family=Sans" rel="stylesheet" type="text/css"></head>"#,
            r#"<body><img src="//images.example.com/logo.png" width="74" height="24"><img src="logo.png"><p>Kept</p></body></html>"#,
        ));
        page.lay_out(400.0, 1.0);
        page.doc.as_mut().resolve(0.0);
        assert!(!page.doc.as_ref().has_pending_critical_resources());
        assert_eq!(page.text(), "Kept");
    }

    #[test]
    fn absolute_https_urls_are_still_asked_for_and_relative_ones_go_nowhere() {
        // The base only gives relative URLs somewhere to resolve: `https:` ones are asked for as
        // before, while `//host/…` and `logo.png` resolve to a scheme nothing reads, as WebKit's
        // view, whose base is `about:blank`, resolves them to nothing (MS-161).
        struct Record(Mutex<HashSet<String>>);
        impl NetProvider for Record {
            fn fetch(&self, _doc_id: usize, request: Request, handler: Box<dyn NetHandler>) {
                self.0.lock().unwrap().insert(request.url.to_string());
                refuse(request.url, handler);
            }
        }
        let net = Arc::new(Record(Mutex::new(HashSet::new())));
        let shell = Arc::new(PageShell { id: 0, quiet: AtomicUsize::new(0) });
        let mut doc = document(
            concat!(
                r#"<html><head><link href="//fonts.example.com/css?family=Sans" rel="stylesheet">"#,
                r#"<link href="https://fonts.example.com/css?family=Serif" rel="stylesheet"></head>"#,
                r#"<body><img src="//images.example.com/a.png"><img src="https://images.example.com/b.png"><img src="c.png">"#,
                r#"<div style="height:10px;background:url(//images.example.com/d.png)"></div>"#,
                r#"<div style="height:10px;background:url(https://images.example.com/e.png)"></div></body></html>"#,
            ),
            net.clone(),
            shell,
            &Pages::new().fonts,
        );
        doc.as_mut().set_viewport(Viewport::new(400, 800, 1.0, ColorScheme::Light));
        doc.as_mut().resolve(0.0);
        let asked = net.0.lock().unwrap();
        let https: HashSet<_> = asked.iter().filter(|url| url.starts_with("https://")).map(String::as_str).collect();
        assert_eq!(
            https,
            HashSet::from([
                "https://fonts.example.com/css?family=Serif",
                "https://images.example.com/b.png",
                "https://images.example.com/e.png"
            ])
        );
        let based: Vec<_> = asked.iter().filter(|url| !url.starts_with("https://")).collect();
        assert_eq!(based.len(), 4, "{based:?}");
        assert!(based.iter().all(|url| url.starts_with(BASE_URL.trim_end_matches('/'))), "{based:?}");
    }

    #[test]
    fn a_cells_background_attribute_draws_its_image() {
        // Zillow's listing photo is a card cell's `background` attribute over a gray
        // `background-color`, as mail built for Outlook draws hero images; Blitz maps no
        // `background` attribute, so the photo stayed gray (MS-162). A 2×2 red PNG stands in for it.
        const RED: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR4nGP4z8AARAwQCgAf7gP9i18U1AAAAABJRU5ErkJggg==";
        let mut page = page(&format!(
            concat!(
                r#"<table width="200" cellpadding="0" cellspacing="0" border="0" style="width:200px"><tr>"#,
                r#"<td class="dmBgGray800" align="center" valign="top" background="{red}" "#,
                r#"style="background-repeat:no-repeat; background-position:center; background-size:cover; background-color:#dddde1">"#,
                r#"<a href="https://example.com/home"><div style="height:100px"></div></a></td></tr>"#,
                r#"<tr><td><div style="height:20px"></div></td></tr></table>"#,
                // An author rule over the attribute wins, as over any presentational hint.
                r#"<style>.plain {{ background-image: none }}</style>"#,
                r#"<table width="200" cellpadding="0" cellspacing="0" border="0"><tr>"#,
                r##"<td class="plain" background="{red}" bgcolor="#0000ff" height="50"></td></tr></table>"##,
            ),
            red = RED
        ));
        page.lay_out(200.0, 1.0);
        page.doc.as_mut().resolve(0.0);
        let tile = page.tile(200.0, 1.0, 0.0, 180.0);
        assert_eq!(pixel(&tile, 100, 50)[..3], [255, 0, 0]);
        assert_eq!(pixel(&tile, 100, 150)[..3], [0, 0, 255]);
    }

    #[test]
    fn cells_a_media_query_makes_blocks_stack_in_their_row() {
        // Zillow's "Other rentals" cards put the photo and the text in two `<th>`s of one row,
        // which its phone styles turn into blocks; WebKit stacks them in one anonymous cell, Blitz
        // dropped them, leaving the cards empty below 600px (MS-165). Wrapped, the text cell must
        // draw its text too, not only its box, after every change of width.
        let mut page = page(concat!(
            "<style>@media only screen and (max-width: 600px) {",
            " .displayBlock { display: block !important; width: 100% !important }",
            " .wrap { width: 100% !important } }</style>",
            r#"<table class="wrap" width="501" cellpadding="0" cellspacing="0" border="0" style="width:501px"><tr>"#,
            r#"<th class="displayBlock" width="243" style="width:243px;height:100px;background-color:#ff0000"></th>"#,
            r#"<th class="displayBlock" style="font:400 40px Helvetica,Arial,sans-serif;color:#000000;"#,
            r#"background-color:#0000ff;text-align:left">WWW</th>"#,
            "</tr></table>",
        ));
        // Whether any pixel of the tile's rows `rows` is the text's black.
        let text_in = |tile: &HtmlTile, rows: std::ops::Range<u32>| {
            rows.flat_map(|y| (0..tile.width).map(move |x| (x, y))).any(|(x, y)| pixel(tile, x, y)[..3].iter().all(|&c| c < 60))
        };
        let stacked = |page: &mut Page| {
            page.lay_out(400.0, 1.0);
            assert_eq!(page.zoom, 1.0);
            // The text cell is as tall as its line, under the photo.
            assert!(page.height >= 150.0, "{}", page.height);
            let tile = page.tile(400.0, 1.0, 0.0, page.height);
            assert_eq!(pixel(&tile, 200, 50)[..3], [255, 0, 0]);
            assert_eq!(pixel(&tile, 390, 115)[..3], [0, 0, 255]);
            assert!(!text_in(&tile, 0..100));
            assert!(text_in(&tile, 100..tile.height));
        };
        stacked(&mut page);
        // Wider than 600, the cells sit side by side again.
        page.lay_out(800.0, 1.0);
        assert!(page.height < 150.0, "{}", page.height);
        let tile = page.tile(800.0, 1.0, 0.0, 100.0);
        assert_eq!(pixel(&tile, 100, 50)[..3], [255, 0, 0]);
        assert_eq!(pixel(&tile, 490, 90)[..3], [0, 0, 255]);
        assert!(text_in(&tile, 0..100));
        stacked(&mut page);
    }

    #[test]
    fn a_page_blitz_panics_on_leaves_the_others_drawing() {
        use futures_executor::block_on;
        // Guarded panics on one page drop only that page and leave every other page drawing (MS-161).
        let mut pages = Pages::new();
        pages.pages.insert(1, page("<p>One</p>"));
        pages.pages.insert(2, page("<p>Two</p>"));
        pages.guard(1, |_| panic!("synthetic blitz panic"));
        assert!(!pages.pages.contains_key(&1));
        assert!(pages.pages.contains_key(&2));
        // Malformed URLs in <img>, <link>, and @import are sanitized instead of crashing Blitz (MS-514).
        for html in [
            r#"<img src="http://"><p>Kept after empty host</p>"#,
            r#"<img src="https://[partner_domain]/logo.png"><p>Kept after brackets</p>"#,
            r#"<img src="https://partner domain.example/logo.png"><p>Kept after space host</p>"#,
            r#"<img src="https://example.com:99999/logo.png"><p>Kept after bad port</p>"#,
            r#"<link rel="stylesheet" href="http://"><p>Kept after bad link</p>"#,
            r#"<style>@import url("http://"); p { color: #111; }</style><p>Kept after bad import</p>"#,
        ] {
            let p = HtmlPage::new(html.into());
            let sz = block_on(p.layout(400.0, 1.0)).unwrap_or_else(|| panic!("layout failed for {html}"));
            assert!(sz.height > 10.0, "height {} for {html}", sz.height);
            let tile = block_on(p.tile(400.0, 1.0, 0.0, sz.height)).unwrap_or_else(|| panic!("tile failed for {html}"));
            assert!(tile.width > 0 && tile.height > 0);
        }
    }

    #[test]
    fn selection_works_across_inline_spans_fonts_padding_margins_and_select_all() {
        // Inline <font>/<span> inside <td> and multiple <p><span> blocks used to return None from
        // `blitz-dom`'s `find_text_position` because non-atomic inline elements lack `layout_parent`
        // and padding/margin drags missed inline roots (MS-514).
        let mut font_td = page("<table><tr><td><font face='Arial'>Partner Domain Notice</font></td></tr></table>");
        font_td.lay_out(400.0, 2.0);
        assert!(font_td.select((5.0, 8.0), (180.0, 8.0)));
        let sel = crate::html_selection::extract_selection(&font_td.doc).expect("font selection");
        assert!(sel.text.contains("Partner Domain"), "got: {:?}", sel.text);

        let mut padded = page("<table><tr><td style='padding:24px'><p style='margin:0'><span>Hello partner</span></p></td></tr></table>");
        padded.lay_out(400.0, 2.0);
        // Drag starting inside left <td> padding and ending in right padding selects the text.
        assert!(padded.select((4.0, 30.0), (350.0, 30.0)));
        let sel = crate::html_selection::extract_selection(&padded.doc).expect("padded selection");
        assert_eq!(sel.text, "Hello partner");

        let mut multi = page("<p><span>First line</span></p><p><span>Second line</span></p>");
        multi.lay_out(400.0, 2.0);
        assert!(multi.select((5.0, 5.0), (120.0, multi.height - 4.0)));
        let sel = crate::html_selection::extract_selection(&multi.doc).expect("multi-p selection");
        assert!(sel.text.contains("First line") && sel.text.contains("Second line"), "got: {:?}", sel.text);

        // Double-click word selection, triple-click block selection, and select_all.
        let mut words = page("<p style='margin:0'>Google <strong>Partner</strong> Domain</p><p style='margin:0'>Second paragraph</p>");
        words.lay_out(400.0, 2.0);
        assert!(words.select_word_at((8.0, 8.0)));
        assert_eq!(crate::html_selection::extract_selection(&words.doc).unwrap().text, "Google");
        assert!(words.select_block_at((8.0, 8.0)));
        assert_eq!(crate::html_selection::extract_selection(&words.doc).unwrap().text, "Google Partner Domain");
        assert!(words.select_all());
        let all = crate::html_selection::extract_selection(&words.doc).unwrap();
        assert!(all.text.contains("Google Partner Domain") && all.text.contains("Second paragraph"), "got: {:?}", all.text);
    }

    #[test]
    fn hidden_preheader_and_tracking_pixel_do_not_fold_entire_body_into_quotes() {
        for html in [
            r#"<div style="display:none;max-height:0;overflow:hidden">Preview text</div><div class="gmail_quote"><p>Visible forwarded email</p></div>"#,
            r#"<div>&#8203;&nbsp;&zwnj;</div><div class="gmail_quote"><p>Visible forwarded email</p></div>"#,
            r#"<img src="https://example.com/pixel.gif" width="1" height="1"><div class="gmail_quote"><p>Visible forwarded email</p></div>"#,
        ] {
            let mut p = part(html, HtmlPart::Main);
            p.lay_out(560.0, 2.0);
            assert!(!p.quoted, "must not fold whole visible body for {html}");
            assert!(p.text().contains("Visible forwarded email"), "got: {}", p.text());
            assert!(p.height > 15.0, "height {} for {html}", p.height);
        }
    }

    #[test]
    fn responsive_table_and_centered_table_tiles_never_cancel_on_initial_render() {
        use futures_executor::block_on;
        // Repeatedly open, lay out, and immediately rasterize tiles for HTML that mutates DOM
        // during open (`recolour`) and layout (`wrap_loose_table_parts`), verifying `QuietGuard`
        // and relayout ordering prevent `raster_gen` cancellation returning `None` (MS-514).
        let cases = [
            r#"<center><table width="600"><tr><td>Centered Google partner domain table</td></tr></table></center>"#,
            r#"<table width="600"><tr><td style="display:inline-block;width:280px">Left col</td><td style="display:inline-block;width:280px">Right col</td></tr></table>"#,
            r#"<body style="max-height:0;position:absolute"><p>Recovered body</p></body>"#,
        ];
        for _ in 0..8 {
            for html in cases {
                let p = HtmlPage::themed(html.into(), HtmlPart::Main, LIGHT, false);
                let sz = block_on(p.layout_scaled(560.0, 2.0, 1.0)).expect("layout");
                assert!(sz.height > 10.0, "height {} for {html}", sz.height);
                let tile = block_on(p.tile_scaled(560.0, 2.0, 1.0, 0.0, sz.height.min(512.0)))
                    .unwrap_or_else(|| panic!("tile cancelled/None for {html}"));
                assert!(tile.width > 0 && tile.height > 0);
                p.close();
            }
        }
    }

    const SHEET: &str = "https://fonts.test/css";
    const MONO: &str = "https://fonts.test/mono.ttf";

    /// A stylesheet giving 'Mail Mono' its Latin file, [`MONO`], and a Cyrillic one.
    fn mono_sheet() -> String {
        format!(concat!(
            "@font-face {{ font-family: 'Mail Mono'; src: url({mono}) format('truetype'); unicode-range: U+0000-00FF; }}\n",
            "@font-face {{ font-family: 'Mail Mono'; src: url(https://fonts.test/cyrillic.woff2) format('woff2'); unicode-range: U+0400-045F; }}\n",
        ), mono = MONO)
    }

    /// A paragraph in 'Mail Mono', which wraps onto many more lines in a monospaced font than in
    /// the system one, with `head`.
    fn mono_mail(head: &str) -> String {
        format!(
            r#"<html><head>{head}</head><body><p style="font-family:'Mail Mono',sans-serif;font-size:20px;width:200px;margin:0">{}</p></body></html>"#,
            "iiiii ".repeat(40)
        )
    }

    #[cfg(target_os = "macos")]
    fn monaco() -> Vec<u8> {
        fs::read("/System/Library/Fonts/Monaco.ttf").expect("macOS has Monaco")
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn web_fonts_arrive_after_the_first_layout_and_only_the_text_needs_are_read() {
        let web = Arc::new(FakeWeb::default());
        web.file(SHEET, format!("@import url(https://fonts.test/more.css);\n{}", mono_sheet()));
        web.file("https://fonts.test/more.css", "@import url(https://fonts.test/nested.css); p { color: #333 }");
        web.file(MONO, monaco());
        let release = web.hold(MONO);
        let resources = resources(web.clone(), LATE);
        let head = format!(
            r#"<link rel="stylesheet" href="{SHEET}"><link rel="stylesheet" href="http://fonts.test/plain.css"><link rel="stylesheet" href="//fonts.test/relative.css">"#
        );
        let page = HtmlPage::open(mono_mail(&head), HtmlPart::Whole, None, true, resources.clone());
        let (system, mono) = in_time(async move {
            // The font is held back: the page lays out in the system font meanwhile.
            let system = page.layout(400.0, 1.0).await.unwrap().height;
            release.send(()).unwrap();
            let mono = height_when(&page, |height| height > system * 1.5).await;
            (system, mono)
        });
        assert!(system > 20.0, "{system}");
        let asked = web.asked();
        assert_eq!(
            HashSet::<&str>::from_iter(asked.iter().map(String::as_str)),
            HashSet::from([SHEET, "https://fonts.test/more.css", MONO]),
            "no Cyrillic file for Latin text, no second-level import, no `http:` or `//` sheet"
        );
        // Open again: everything from the cache, nothing asked.
        let page = HtmlPage::open(mono_mail(&head), HtmlPart::Whole, None, true, resources);
        let again = in_time(async move { height_when(&page, |height| height > system * 1.5).await });
        assert_eq!(again, mono);
        assert_eq!(web.asked().len(), asked.len());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn a_font_arriving_late_is_only_cached_for_the_next_open() {
        let web = Arc::new(FakeWeb::default());
        web.file(SHEET, mono_sheet());
        web.file(MONO, monaco());
        let release = web.hold(MONO);
        // Every font is late once the page has been laid out.
        let first = resources(web.clone(), Duration::ZERO);
        let head = format!(r#"<link rel="stylesheet" href="{SHEET}">"#);
        let page = HtmlPage::open(mono_mail(&head), HtmlPart::Whole, None, true, first.clone());
        let (page, system) = in_time(async move {
            let system = page.layout(400.0, 1.0).await.unwrap().height;
            release.send(()).unwrap();
            (page, system)
        });
        assert!((0..200).any(|_| {
            std::thread::sleep(Duration::from_millis(25));
            first.cache.get(MONO).is_some()
        }));
        std::thread::sleep(Duration::from_millis(300));
        let shown = in_time(async move { page.layout(400.0, 1.0).await.unwrap().height });
        assert_eq!(shown, system, "the late font is not swapped in");
        // The next run of the app reads the sheet and the font from the disk cache in time.
        let offline = Arc::new(FakeWeb::default());
        let next = Arc::new(Resources { web: offline.clone(), cache: ResourceCache::new(first.cache.folder.clone(), CACHE_CAP), late: LATE });
        let page = HtmlPage::open(mono_mail(&head), HtmlPart::Whole, None, true, next);
        in_time(async move { height_when(&page, |height| height > system * 1.5).await });
        assert!(offline.asked().is_empty(), "{:?}", offline.asked());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn a_web_font_changes_only_the_page_that_read_it() {
        let web = Arc::new(FakeWeb::default());
        web.file(SHEET, mono_sheet());
        web.file(MONO, monaco());
        let release = web.hold(MONO);
        let reader =
            HtmlPage::open(mono_mail(&format!(r#"<link rel="stylesheet" href="{SHEET}">"#)), HtmlPart::Whole, None, true, resources(web, LATE));
        let (system, mono, other) = in_time(async move {
            let system = reader.layout(400.0, 1.0).await.unwrap().height;
            release.send(()).unwrap();
            let mono = height_when(&reader, |height| height > system * 1.5).await;
            // A mail naming the same family, opened after the font arrived for the first one:
            // all pages used to share one collection, so it got the font too.
            let other = HtmlPage::open(mono_mail(""), HtmlPart::Whole, None, true, offline());
            let other = other.layout(400.0, 1.0).await.unwrap().height;
            (system, mono, other)
        });
        assert!(system * 1.5 < mono, "{system} {mono}");
        assert_eq!(other, system);
    }

    #[test]
    fn font_files_covering_none_of_the_text_are_skipped() {
        let css = concat!(
            "@import 'more.css';\n",
            "@font-face { font-family: A; src: local(A), url(a-latin.woff2) format('woff2'), url(a.ttf); unicode-range: U+0000-00FF, U+2000-206F; }\n",
            "@font-face { font-family: A; src: url(https://cdn.test/a-cyrillic.woff2); unicode-range: U+0400-045F; }\n",
            "@font-face { font-family: B; src: url(data:font/woff2;base64,d09GMg); }\n",
            "@media screen { @font-face { font-family: C; src: url(c.woff2); } }\n",
        );
        let base = Url::parse("https://fonts.test/css/sheet.css").unwrap();
        let text = |text: &str| {
            let mut chars: Vec<u32> = text.chars().map(u32::from).collect();
            chars.sort_unstable();
            chars
        };
        let latin = scan(css, &base, &text("Hello"));
        assert_eq!(
            latin.fonts,
            ["https://fonts.test/css/a-latin.woff2", "https://fonts.test/css/a.ttf", "data:font/woff2;base64,d09GMg"]
        );
        assert_eq!(latin.skipped, ["https://cdn.test/a-cyrillic.woff2"]);
        assert_eq!(latin.imports, ["https://fonts.test/css/more.css"]);
        let cyrillic = scan(css, &base, &text("Привет"));
        assert_eq!(cyrillic.fonts, ["https://cdn.test/a-cyrillic.woff2", "data:font/woff2;base64,d09GMg"]);
    }

    #[test]
    fn the_cache_keeps_files_for_their_lifetime_within_its_size() {
        let folder = cache_folder();
        let url = |name: &str| format!("https://fonts.test/{name}.woff2");
        let body = |byte: u8| Bytes::from(vec![byte; 100]);
        // Each file is 100 bytes, its URL (26) and 12 bytes of header: 138.
        let cache = ResourceCache::new(folder.clone(), 300);
        cache.put(&url("a"), &body(1), Duration::from_secs(60));
        cache.put(&url("b"), &body(2), Duration::ZERO);
        // The next run reads them from disk: `a` while it lives, `b` no more.
        let next = ResourceCache::new(folder.clone(), 300);
        assert_eq!(next.get(&url("a")), Some(body(1)));
        assert_eq!(next.get(&url("b")), None);
        assert!(!next.file(&url("b")).exists());
        let pause = || std::thread::sleep(Duration::from_millis(20));
        pause();
        next.put(&url("c"), &body(3), Duration::from_secs(60));
        pause();
        assert!(ResourceCache::new(folder.clone(), 300).get(&url("a")).is_some());
        pause();
        // Three files are over the cap: the least recently used, `c`, goes.
        next.put(&url("d"), &body(4), Duration::from_secs(60));
        let last = ResourceCache::new(folder.clone(), 300);
        assert_eq!((last.get(&url("a")), last.get(&url("c")), last.get(&url("d"))), (Some(body(1)), None, Some(body(4))));
        let _ = fs::remove_dir_all(folder);
    }

    /// What a Google Fonts stylesheet costs a mail on the real network (MS-164): `cargo test
    /// --release -p mailstream --lib google_fonts_timing -- --ignored --nocapture`.
    #[test]
    #[ignore = "reads fonts.googleapis.com"]
    fn google_fonts_timing() {
        /// The browser's web, logging each URL read and its size.
        struct Counted(Arc<Mutex<Vec<(String, usize)>>>);
        impl Web for Counted {
            fn get(&self, url: String, cap: usize) -> futures::future::BoxFuture<'static, Option<mailstream_engine::avatars::web::Page>> {
                let (read, log) = (Browser.get(url.clone(), cap), self.0.clone());
                Box::pin(async move {
                    let page = read.await;
                    log.lock().unwrap().push((url, page.as_ref().map_or(0, |page| page.body.len())));
                    page
                })
            }
            fn txt(&self, _name: String) -> futures::future::BoxFuture<'static, Vec<String>> {
                Box::pin(async { Vec::new() })
            }
        }
        let mail = format!(
            concat!(
                r#"<html><head><link href="https://fonts.googleapis.com/css2?family=Roboto:wght@400;700&family=Google+Sans:wght@400;500&display=swap" rel="stylesheet"></head>"#,
                r#"<body><div style="font-family:'Google Sans',Roboto,Arial,sans-serif;font-size:24px">MS164 synthetic newsletter</div>{}</body></html>"#
            ),
            "<p style=\"font-family:Roboto,Arial,sans-serif\">We noticed a new sign-in to your account on a Mac device. <b>Check activity</b> if this wasn't you.</p>".repeat(20)
        );
        let log = Arc::new(Mutex::new(Vec::new()));
        let web: Arc<dyn Web> = Arc::new(Counted(log.clone()));
        let open = |resources: Arc<Resources>| {
            let start = Instant::now();
            let page = HtmlPage::open(mail.clone(), HtmlPart::Whole, None, true, resources);
            let (page, painted) = in_time(async move {
                let size = page.layout(600.0, 2.0).await.unwrap();
                page.tile(600.0, 2.0, 0.0, 512.0).await.unwrap();
                (page, (start.elapsed(), size.version))
            });
            // Then until nothing more arrives for 1.5 s.
            let page = Arc::new(page);
            let (mut version, mut settled) = (painted.1, painted.0);
            loop {
                let (done, changed) = mpsc::channel();
                let watched = page.clone();
                std::thread::spawn(move || {
                    let _ = done.send(futures_executor::block_on(watched.changed(version)));
                });
                match changed.recv_timeout(Duration::from_millis(1500)) {
                    Ok(Some(next)) => (version, settled) = (next, start.elapsed()),
                    _ => break,
                }
            }
            (painted.0, settled)
        };
        let measure = |name: &str, resources: Arc<Resources>| {
            let from = log.lock().unwrap().len();
            let (painted, settled) = open(resources);
            let asked = log.lock().unwrap();
            let bytes: usize = asked[from..].iter().map(|(_, length)| length).sum();
            println!("{name}: first paint {painted:.1?}, last arrival laid out {settled:.1?}, {} requests, {bytes} bytes", asked.len() - from);
        };
        let resources = |folder: &PathBuf, web: Arc<dyn Web>| Arc::new(Resources { web, cache: ResourceCache::new(folder.clone(), CACHE_CAP), late: LATE });
        let offline = || resources(&cache_folder(), Arc::new(FakeWeb::default()));
        // The pages' thread starts and scans the system fonts once per process.
        open(offline());
        for run in 1..=3 {
            measure(&format!("{run}. without web fonts (as before MS-164)"), offline());
            let folder = cache_folder();
            let warm = resources(&folder, web.clone());
            measure(&format!("{run}. first open, empty cache"), warm.clone());
            measure(&format!("{run}. open again, same run"), warm);
            measure(&format!("{run}. after a restart, disk cache"), resources(&folder, web.clone()));
            let _ = fs::remove_dir_all(folder);
        }
        let mut paints: Vec<Duration> = (0..20)
            .map(|_| {
                let start = Instant::now();
                let page = HtmlPage::open(mail.clone(), HtmlPart::Whole, None, true, offline());
                in_time(async move {
                    page.layout(600.0, 2.0).await.unwrap();
                    page.tile(600.0, 2.0, 0.0, 512.0).await.unwrap();
                });
                start.elapsed()
            })
            .collect();
        paints.sort();
        println!("first paint without web fonts, 20 opens: median {:.1?}, slowest {:.1?}", paints[10], paints[19]);
        let start = Instant::now();
        let fonts = Pages::new().fonts;
        println!("the pages' system fonts, scanned and their fallbacks looked up: {:.1?}", start.elapsed());
        let start = Instant::now();
        for _ in 0..100 {
            std::hint::black_box(fonts.clone());
        }
        println!("a page's copy of the font collection: {:.1?}", start.elapsed() / 100);
    }

    const DARK: HtmlTheme = HtmlTheme { dark: true, surface: 0x231E1B, text: 0xF6EFE7, link: 0x0A84FF };
    const LIGHT: HtmlTheme = HtmlTheme { dark: false, surface: 0xFFFDF9, text: 0x2B2420, link: 0x007AFF };

    /// A themed page, laid out 400 points wide.
    fn themed(html: &str, theme: HtmlTheme) -> Page {
        let mut page = Page::open(0, html, HtmlPart::Whole, Some(theme), true, &Pages::new().fonts, offline());
        page.lay_out(400.0, 1.0);
        page
    }

    /// The text colour and background `selector`'s element computes to.
    fn computed(page: &Page, selector: &str) -> (Rgba, Rgba) {
        let doc = page.doc.as_ref();
        let node = doc.get_node(doc.query_selector(selector).unwrap().expect(selector)).unwrap();
        let styles = node.primary_styles().unwrap();
        let current = styles.clone_color();
        (rgba(&current), rgba(&styles.clone_background_color().resolve_to_absolute(&current)))
    }

    fn near(colour: Rgba, hex: u32) -> bool {
        colour.same(Rgba::hex(hex))
    }

    #[test]
    fn light_mode_clears_the_page_white_and_keeps_the_rest() {
        let mut page = themed(
            r##"<body bgcolor="#ffffff"><table width="100%" style="background:#fff"><tr><td>
            <p id="t" style="color:#333">Hello</p><div id="box" style="background:#f4f4f4">x</div></td></tr></table></body>"##,
            LIGHT,
        );
        assert!(!page.paper);
        assert_eq!(computed(&page, "table").1.a, 0.0);
        assert_eq!(computed(&page, "body").1.a, 0.0);
        assert!(near(computed(&page, "#t").0, 0x333333));
        assert!(near(computed(&page, "#box").1, 0xF4F4F4));
        // Where the mail paints nothing the tile is transparent.
        let tile = page.tile(400.0, 1.0, 0.0, 40.0);
        assert_eq!(pixel(&tile, 399, 0)[3], 0);
    }

    #[test]
    fn dark_mode_moves_text_and_light_backgrounds_to_the_surface() {
        let page = themed(
            r##"<body style="background:#f4f4f4"><table id="card" style="background:#ffffff"><tr><td>
            <p id="t" style="color:#222">Plain</p><p id="grey" style="color:#6e7781">Muted</p>
            <a id="a" href="https://example.com">default link</a><a id="brand" href="https://x.com" style="color:#0366d6">brand</a>
            <div id="note" style="background:#fff3cd;border:1px solid #dddddd">note</div>
            <div id="hl" style="background:#ffd33d"><span id="on">on yellow</span></div>
            </td></tr></table></body>"##,
            DARK,
        );
        assert!(!page.paper);
        let surface = Rgba::hex(DARK.surface);
        // The mail's grey page steps down a little from the surface; the white card is the surface.
        let body = computed(&page, "body").1;
        assert!(body.luminance() > surface.luminance() && colours::contrast(body, surface) < 1.3, "{body:?}");
        assert!(colours::contrast(computed(&page, "#card").1, surface) < 1.05);
        assert!(near(computed(&page, "#t").0, DARK.text));
        let grey = computed(&page, "#grey").0;
        assert!(colours::contrast(grey, surface) >= 4.0 && grey.luminance() < Rgba::hex(DARK.text).luminance());
        assert!(near(computed(&page, "#a").0, DARK.link));
        let brand = computed(&page, "#brand").0;
        assert!(colours::contrast(brand, surface) >= 4.5 && brand.b > brand.r, "{brand:?}");
        let note = computed(&page, "#note");
        assert!(note.1.luminance() < 0.1 && note.1.r > note.1.b, "{note:?}");
        // The highlight and the dark text on it stay.
        assert!(near(computed(&page, "#hl").1, 0xFFD33D));
        assert!(computed(&page, "#on").0.luminance() < 0.05);
    }

    #[test]
    fn dark_mode_keeps_images_and_what_lies_on_background_images() {
        let png = PNG;
        let page = themed(
            &format!(
                r#"<body><p>Text</p><img id="logo" src="{png}" width="20" height="20">
                <div id="hero" style="background-image:url({png});color:#111"><span id="over">Sale</span></div></body>"#
            ),
            DARK,
        );
        assert!(!page.paper);
        // A transparent logo keeps the white it was drawn on.
        assert!(near(computed(&page, "#logo").1, 0xFFFFFF));
        assert!(near(computed(&page, "#over").0, 0x111111));
    }

    #[test]
    fn mail_that_cannot_move_goes_on_paper() {
        let png = PNG;
        let mut page = themed(&format!(r#"<body background="{png}"><p style="color:#333">Paper</p></body>"#), DARK);
        assert!(page.paper);
        assert!(near(computed(&page, "p").0, 0x333333));
        let tile = page.tile(400.0, 1.0, 0.0, 40.0);
        assert_eq!(pixel(&tile, 399, 39)[3], 255);
        let mut page = themed(r#"<meta name="color-scheme" content="only light"><p style="color:#333">Light</p>"#, DARK);
        assert!(page.paper);
        // On white, as written.
        let tile = page.tile(400.0, 1.0, 0.0, 40.0);
        assert_eq!(pixel(&tile, 399, 39), [255, 255, 255, 255]);
        // Light mode never needs paper.
        assert!(!themed(r#"<meta name="color-scheme" content="only light"><p>Light</p>"#, LIGHT).paper);
    }

    #[test]
    fn mail_with_a_dark_look_of_its_own_keeps_it() {
        let mail = r#"<meta name="color-scheme" content="light dark"><style>
            body { background: #ffffff; color: #111111 }
            @media (prefers-color-scheme: dark) { body { background: #101820; color: #e0e8f0 } #lost { color: #222 } }
            </style><body><p>Own</p><p id="lost">Forgotten</p></body>"#;
        let page = themed(mail, DARK);
        assert!(!page.paper && page.scheme == ColorScheme::Dark);
        let body = computed(&page, "body");
        assert!(near(body.1, 0x101820) && near(body.0, 0xE0E8F0), "{body:?}");
        // Text its dark look forgot still reads.
        assert!(colours::contrast(computed(&page, "#lost").0, Rgba::hex(0x101820)) >= 3.0);
        let light = themed(mail, LIGHT);
        assert!(light.scheme == ColorScheme::Light && near(computed(&light, "p").0, 0x111111));
    }

    #[test]
    fn a_stylesheet_arriving_late_moves_too() {
        let web = Arc::new(FakeWeb::default());
        web.file("https://example.com/mail.css", "p { color: #222222 }");
        let pages = Pages::new();
        let mut page = Page::open(
            0,
            r#"<link rel="stylesheet" href="https://example.com/mail.css"><p>Late</p>"#,
            HtmlPart::Whole,
            Some(DARK),
            true,
            &pages.fonts,
            resources(web, LATE),
        );
        page.lay_out(400.0, 1.0);
        let start = Instant::now();
        while !page.gate.shared.sheet_arrived.load(Ordering::Relaxed) {
            assert!(start.elapsed() < Duration::from_secs(10), "the stylesheet arrives");
            std::thread::sleep(Duration::from_millis(10));
        }
        page.doc.as_mut().resolve(0.0);
        page.gate.shared.sheet_arrived.store(false, Ordering::Relaxed);
        page.recolour();
        page.fit();
        assert!(near(computed(&page, "p").0, DARK.text));
    }

    #[test]
    fn selected_content_preserves_formatting_blocks_and_clean_plain_text() {
        let html = concat!(
            r#"<div style="padding:4px">"#,
            r#"<h2 style="margin:0">Project Update</h2>"#,
            r#"<p style="margin:0">Hello <strong>Alice</strong>, see <a href="https://example.com">the <em>spec</em></a> and <span style="font-weight:700">now</span>.</p>"#,
            r#"<ul style="margin:0"><li>First item</li><li>Second <code>foo()</code></li></ul>"#,
            r#"<blockquote style="margin:0"><p style="margin:0">Quoted line</p></blockquote>"#,
            r#"</div>"#,
        );
        let mut page = page(html);
        page.lay_out(400.0, 1.0);
        let h = page.height;
        assert!(page.select((10.0, 14.0), (390.0, h - 8.0)));
        let selected = crate::html_selection::extract_selection(&page.doc).expect("selection extracted");
        assert!(selected.html.contains("<h2>Project Update</h2>"), "got: {}", selected.html);
        assert!(selected.html.contains("<strong>Alice</strong>"), "got: {}", selected.html);
        assert!(selected.html.contains(r#"<a href="https://example.com">"#), "got: {}", selected.html);
        assert!(selected.html.contains("<em>spec</em>"), "got: {}", selected.html);
        assert!(selected.html.contains("<strong>now</strong>"), "got: {}", selected.html);
        assert!(selected.html.contains("<ul><li>First item</li><li>Second <code>foo()</code></li></ul>"), "got: {}", selected.html);
        assert!(selected.html.contains("<blockquote><p>Quoted line</p></blockquote>"), "got: {}", selected.html);

        assert!(selected.text.contains("Project Update\n\nHello Alice"), "got: {:?}", selected.text);
        assert!(selected.text.contains("• First item\n• Second foo()"), "got: {:?}", selected.text);
        assert!(selected.text.contains("> Quoted line"), "got: {:?}", selected.text);

        let md = crate::html_to_markdown(&selected.html);
        assert!(md.contains("## Project Update"), "got: {md}");
        assert!(md.contains("Hello **Alice**, see [the *spec*](https://example.com) and **now**."), "got: {md}");
        assert!(md.contains("- First item\n- Second `foo()`"), "got: {md}");
        assert!(md.contains("> Quoted line"), "got: {md}");
    }

    #[test]
    fn partial_inline_selection_omits_paragraph_wrapper() {
        let mut page = page("<p style='margin:0'>Hello <strong>bold</strong> world</p>");
        page.lay_out(400.0, 1.0);
        assert!(page.select((42.0, 8.0), (88.0, 8.0)));
        let selected = crate::html_selection::extract_selection(&page.doc).expect("selection");
        assert!(!selected.html.contains("<p>"), "partial inline selection should stay inline: {}", selected.html);
        assert!(selected.html.contains("<strong>"), "got: {}", selected.html);
    }

    #[test]
    fn plain_mail_pre_wrap_preserves_line_breaks_in_html_and_text() {
        let mut page = page(r#"<div class="ms-plain" style="white-space:pre-wrap">Line one&#10;Line two</div>"#);
        page.lay_out(400.0, 1.0);
        let h = page.height;
        assert!(page.select((2.0, 4.0), (390.0, h - 2.0)));
        let selected = crate::html_selection::extract_selection(&page.doc).expect("selection");
        assert_eq!(selected.text, "Line one\nLine two");
        assert!(selected.html.contains("Line one<br>Line two"), "got: {}", selected.html);
        assert_eq!(crate::html_to_markdown(&selected.html), "Line one\nLine two");
    }

    #[test]
    fn android_cjk_fallbacks_prefer_sc_and_cover_locales() {
        use parley::fontique::{
            Collection, CollectionOptions, FallbackKey, FontInfoOverride, GenericFamily, Language, Script,
        };

        let mut collection = Collection::new(CollectionOptions { shared: false, system_fonts: false });
        let blob = peniko::Blob::new(Arc::new(blitz_dom::BULLET_FONT) as _);
        for family in [
            "Roboto",
            "Droid Sans Mono",
            "Misans TC VF",
            "MiSans VF",
            "MiSans L3",
            "Noto Sans CJK JP",
            "Noto Sans CJK KR",
            "Noto Sans CJK SC",
            "Noto Sans CJK TC",
            "Noto Sans CJK HK",
        ] {
            collection.register_fonts(
                blob.clone(),
                Some(FontInfoOverride { family_name: Some(family), ..Default::default() }),
            );
        }
        // Simulate fontique's buggy HyperOS state: `Hani` bound solely to `Misans TC VF`.
        let tc_only = collection.family_id("Misans TC VF").expect("registered");
        let hani = Script::from_bytes(*b"Hani");
        collection.set_fallbacks(FallbackKey::new(hani, None), std::iter::once(tc_only));

        configure_android_fonts(&mut collection);

        let names_for = |collection: &mut Collection, key: FallbackKey| -> Vec<String> {
            let ids: Vec<_> = collection.fallback_families(key).collect();
            ids.into_iter().filter_map(|id| collection.family_name(id).map(str::to_owned)).collect()
        };

        // Untagged / zh-CN / zh-Hans prefer Noto Sans CJK SC, with MiSans VF and MiSans L3 in chain.
        let default_hani = names_for(&mut collection, FallbackKey::new(hani, None));
        assert_eq!(default_hani.first().map(String::as_str), Some("Noto Sans CJK SC"), "{default_hani:?}");
        assert!(default_hani.iter().any(|n| n == "MiSans VF"), "{default_hani:?}");
        assert!(default_hani.iter().any(|n| n == "MiSans L3"), "{default_hani:?}");

        let zh_cn = Language::parse("zh-CN").unwrap();
        assert_eq!(names_for(&mut collection, FallbackKey::new(hani, Some(&zh_cn))), default_hani);
        let zh_hans = Language::parse("zh-Hans").unwrap();
        assert_eq!(names_for(&mut collection, FallbackKey::new(hani, Some(&zh_hans))), default_hani);

        // zh-TW / zh-Hant prefer Traditional Chinese, zh-HK prefers HK, ja/ko prefer JP/KR.
        let zh_tw = Language::parse("zh-TW").unwrap();
        assert_eq!(
            names_for(&mut collection, FallbackKey::new(hani, Some(&zh_tw))).first().map(String::as_str),
            Some("Noto Sans CJK TC"),
        );
        let zh_hant = Language::parse("zh-Hant").unwrap();
        assert_eq!(
            names_for(&mut collection, FallbackKey::new(hani, Some(&zh_hant))).first().map(String::as_str),
            Some("Noto Sans CJK TC"),
        );
        let zh_hk = Language::parse("zh-HK").unwrap();
        assert_eq!(
            names_for(&mut collection, FallbackKey::new(hani, Some(&zh_hk))).first().map(String::as_str),
            Some("Noto Sans CJK HK"),
        );
        let ja = Language::parse("ja").unwrap();
        assert_eq!(
            names_for(&mut collection, FallbackKey::new(hani, Some(&ja))).first().map(String::as_str),
            Some("Noto Sans CJK JP"),
        );
        let ko = Language::parse("ko").unwrap();
        assert_eq!(
            names_for(&mut collection, FallbackKey::new(hani, Some(&ko))).first().map(String::as_str),
            Some("Noto Sans CJK KR"),
        );

        // Generic SansSerif and Monospace resolve to real Android families.
        let mono_ids: Vec<_> = collection.generic_families(GenericFamily::Monospace).collect();
        let mono_names: Vec<_> = mono_ids.into_iter().filter_map(|id| collection.family_name(id).map(str::to_owned)).collect();
        assert_eq!(mono_names, vec!["Droid Sans Mono"]);
        let sans_ids: Vec<_> = collection.generic_families(GenericFamily::SansSerif).collect();
        let sans_names: Vec<_> = sans_ids.into_iter().filter_map(|id| collection.family_name(id).map(str::to_owned)).collect();
        assert_eq!(sans_names.first().map(String::as_str), Some("Roboto"));
    }

    #[test]
    fn android_cjk_fallbacks_work_without_noto_cjk_and_preserve_existing_generics() {
        use parley::fontique::{
            Collection, CollectionOptions, FallbackKey, FontInfoOverride, GenericFamily, Script,
        };

        let mut collection = Collection::new(CollectionOptions { shared: false, system_fonts: false });
        let blob = peniko::Blob::new(Arc::new(blitz_dom::BULLET_FONT) as _);
        for family in ["Custom Sans", "MiSans VF", "Droid Sans Fallback"] {
            collection.register_fonts(
                blob.clone(),
                Some(FontInfoOverride { family_name: Some(family), ..Default::default() }),
            );
        }
        let custom_sans = collection.family_id("Custom Sans").unwrap();
        collection.set_generic_families(GenericFamily::SansSerif, std::iter::once(custom_sans));

        configure_android_fonts(&mut collection);

        // Existing populated generic family is kept intact.
        let sans: Vec<_> = collection.generic_families(GenericFamily::SansSerif).collect();
        assert_eq!(sans, vec![custom_sans]);

        // Without Noto Sans CJK SC, Hani falls back to MiSans VF then Droid Sans Fallback.
        let hani = Script::from_bytes(*b"Hani");
        let ids: Vec<_> = collection.fallback_families(FallbackKey::new(hani, None)).collect();
        let names: Vec<_> = ids.into_iter().filter_map(|id| collection.family_name(id).map(str::to_owned)).collect();
        assert_eq!(names, vec!["MiSans VF", "Droid Sans Fallback"]);
    }

    #[test]
    fn android_general_font_config_wires_emoji_flags_and_scripts() {
        use mailstream_android_fonts::{AndroidFontConfig, FontFileRef, GenericRole};
        use parley::fontique::{
            Collection, CollectionOptions, FallbackKey, FontInfoOverride, GenericFamily, Script,
        };
        use std::path::PathBuf;

        let mut collection = Collection::new(CollectionOptions { shared: false, system_fonts: false });
        let blob = peniko::Blob::new(Arc::new(blitz_dom::BULLET_FONT) as _);
        for family in [
            "Roboto",
            "Noto Color Emoji",
            "Noto Color Emoji Flags",
            "Noto Naskh Arabic",
            "Noto Sans Devanagari",
            "Noto Sans Thai",
            "Noto Sans Math",
        ] {
            collection.register_fonts(
                blob.clone(),
                Some(FontInfoOverride { family_name: Some(family), ..Default::default() }),
            );
        }

        let mut cfg = AndroidFontConfig::default();
        cfg.generic_faces
            .entry(GenericRole::Emoji)
            .or_default()
            .push(FontFileRef::new(PathBuf::from("/nonexistent/ignored.ttf"), 0));
        configure_android_fonts_with_config(&mut collection, &cfg);

        let emoji_ids: Vec<_> = collection.generic_families(GenericFamily::Emoji).collect();
        let emoji_names: Vec<_> = emoji_ids
            .into_iter()
            .filter_map(|id| collection.family_name(id).map(str::to_owned))
            .collect();
        assert_eq!(emoji_names, vec!["Noto Color Emoji", "Noto Color Emoji Flags"]);

        let math_ids: Vec<_> = collection.generic_families(GenericFamily::Math).collect();
        let math_names: Vec<_> = math_ids
            .into_iter()
            .filter_map(|id| collection.family_name(id).map(str::to_owned))
            .collect();
        assert_eq!(math_names.first().map(String::as_str), Some("Noto Sans Math"));

        for (script, expected) in [
            (*b"Arab", "Noto Naskh Arabic"),
            (*b"Deva", "Noto Sans Devanagari"),
            (*b"Thai", "Noto Sans Thai"),
        ] {
            let ids: Vec<_> = collection
                .fallback_families(FallbackKey::new(Script::from_bytes(script), None))
                .collect();
            let names: Vec<_> = ids
                .into_iter()
                .filter_map(|id| collection.family_name(id).map(str::to_owned))
                .collect();
            assert_eq!(names.first().map(String::as_str), Some(expected), "script {:?}", script);
        }
    }

    #[test]
    fn blitz_renders_color_emoji_pixels() {
        let mut page = page(
            "<html><body style='background:#fff;font-family:emoji;font-size:32px;margin:0;padding:8px'>😀 🦀 ❤️</body></html>",
        );
        page.lay_out_scaled(240.0, 1.0, 1.0);
        assert!(page.height > 0.0);
        let tile = page.tile_scaled(240.0, 1.0, 1.0, 0.0, 80.0);
        // With `vello_cpu/png` enabled, CBDT PNG / COLR color emoji must produce non-grayscale
        // colored pixels on the white background rather than blank/skipped glyphs.
        let colored_pixels = tile
            .pixels
            .chunks_exact(4)
            .filter(|px| {
                let (r, g, b, a) = (px[0], px[1], px[2], px[3]);
                a > 128 && (r.abs_diff(g) > 20 || g.abs_diff(b) > 20 || r.abs_diff(b) > 20)
            })
            .count();
        assert!(
            colored_pixels > 40,
            "expected colored emoji pixels in Blitz tile, got {colored_pixels}"
        );
    }

    /// A 2×2 red PNG.
    const PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR4nGP4z8AARAwQCgAf7gP9i18U1AAAAABJRU5ErkJggg==";
}
