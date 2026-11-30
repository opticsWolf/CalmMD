//! **PDF viewing for [GPUI](https://www.gpui.rs/)** — a page-virtualized viewer
//! built on the pure-Rust [`hayro`](https://crates.io/crates/hayro) rasterizer (no
//! native libraries, no system-font dependency).
//!
//! Two layers, use whichever fits:
//!
//! - **Low-level primitives** (host-agnostic, pure): [`parse`] a PDF once, read page
//!   sizes with [`page_dims`], rasterize a page to a [`gpui::RenderImage`] with
//!   [`render_page`], and compute the on-screen page range with [`keep_window`].
//!   Build your own viewer on these.
//! - **A ready component**: [`PdfView`] — a self-contained gpui entity that owns its
//!   document, scroll position, off-thread rendering, and viewport eviction, so an
//!   800-page file stays as light as a one-pager. It also has built-in **zoom**,
//!   **page navigation** (including a jump-to-page input), and **DPI-aware**
//!   rendering with a host-settable **quality** multiplier. Construct it inside
//!   `cx.new` and render the `Entity<PdfView>` like any child view.
//!
//! ```no_run
//! # use std::rc::Rc;
//! # use std::path::PathBuf;
//! # use gpui::AppContext;
//! # use gpui_pdf::{PdfView, PdfStyle};
//! # fn demo(cx: &mut gpui::App, path: PathBuf) {
//! let view = cx.new(|cx| {
//!     PdfView::new(path, Rc::new(PdfStyle::default), Rc::new(|| 1.0), cx)
//! });
//! // then `view.clone()` into your element tree; call `view.update(cx, |v, cx|
//! // v.release(window, cx))` before dropping it (e.g. when its tab closes).
//! # let _ = view;
//! # }
//! ```

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyView, App, AppContext, Context, EventEmitter, FocusHandle, Hsla, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement, Render, RenderImage,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Window, div, hsla, img, point,
    px,
};
// Only the forms layer maps field rects to window space.
#[cfg(feature = "forms")]
use gpui::{Bounds, Pixels};
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::{DecryptionError, LoadPdfError, Pdf};
use image::{Frame, RgbaImage};

#[cfg(feature = "markup")]
use gpui::{MouseMoveEvent, deferred};

#[cfg(feature = "markup")]
mod text;
#[cfg(feature = "markup")]
pub use text::{NormPoint, NormRect, PageText, Selection, extract_page_text};

/// PDF outline / table-of-contents + link extraction (always available — no deps).
mod outline;
pub use outline::{LinkTarget, OutlineItem, PdfLink, outline, page_links};

#[cfg(feature = "forms")]
mod forms;
#[cfg(feature = "forms")]
pub use forms::{FieldKind, FormField, form_fields, normalize_form_appearances, set_form_value};

// ─────────────────────────────── Low-level primitives ───────────────────────────────

/// A parsed PDF. Parse once (not per page) — re-parsing a large file for every page
/// is slow and churns the allocator. [`hayro`]'s `Pdf` is `Send + Sync` (std
/// feature) and caches pages internally, so it's shared via `Arc` across the
/// background render tasks.
pub type Document = Pdf;

/// Why loading a PDF failed.
#[derive(Debug)]
pub enum LoadError {
    /// The PDF is encrypted and the supplied password was missing or wrong — the
    /// caller can prompt for a password and retry via [`parse_with_password`].
    Locked,
    /// Any other failure (malformed file, unsupported encryption, …).
    Other(String),
}

/// Parse a PDF's bytes into a reusable [`Document`]. The `Document` owns the bytes,
/// so the caller can drop its own copy. Returns [`LoadError::Locked`] for a
/// password-protected file (retry with [`parse_with_password`]).
pub fn parse(bytes: Arc<Vec<u8>>) -> Result<Arc<Document>, LoadError> {
    parse_with_password(bytes, "")
}

/// Like [`parse`], but supplies a decryption `password` for an encrypted PDF.
/// Returns [`LoadError::Locked`] if the file is password-protected and `password`
/// is missing or incorrect.
pub fn parse_with_password(
    bytes: Arc<Vec<u8>>,
    password: &str,
) -> Result<Arc<Document>, LoadError> {
    // Form display correctness: give every form widget a directly-renderable
    // appearance stream before hayro sees the bytes (see `forms`). A no-op
    // (or an encrypted/unparseable file) keeps the original bytes.
    #[cfg(feature = "forms")]
    let bytes = normalize_form_appearances(&bytes)
        .map(Arc::new)
        .unwrap_or(bytes);
    match Pdf::new_with_password(bytes, password) {
        Ok(pdf) => Ok(Arc::new(pdf)),
        Err(LoadPdfError::Decryption(DecryptionError::PasswordProtected)) => Err(LoadError::Locked),
        Err(e) => Err(LoadError::Other(format!("parse PDF: {e:?}"))),
    }
}

/// Everything [`PdfView`] needs to display a document: the parsed doc, per-page
/// sizes, the outline, per-page links — and, under `forms`, the form fields.
struct Prepared {
    doc: Arc<Document>,
    dims: Vec<(f32, f32)>,
    toc: Vec<OutlineItem>,
    links: Vec<Vec<PdfLink>>,
    /// Enumerated from the ORIGINAL bytes (not the display-normalized ones), so
    /// values/rects match what [`set_form_value`] will rewrite on disk.
    #[cfg(feature = "forms")]
    fields: Vec<FormField>,
}

/// Parse `bytes` with `password` and measure it — the off-thread half of a load,
/// shared by the initial open, a password [`PdfView::unlock`], and
/// [`PdfView::replace_bytes`].
fn prepare(bytes: Arc<Vec<u8>>, password: &str) -> Result<Prepared, LoadError> {
    #[cfg(feature = "forms")]
    let fields = form_fields(&bytes);
    let doc = parse_with_password(bytes, password)?;
    let dims = page_dims(&doc);
    let toc = crate::outline::outline(&doc);
    let links = crate::outline::page_links(&doc);
    Ok(Prepared {
        doc,
        dims,
        toc,
        links,
        #[cfg(feature = "forms")]
        fields,
    })
}

/// Each page's `(width, height)` in points — cheap to read (no rasterization), so a
/// viewer can lay out correctly-sized page slots before any page renders.
pub fn page_dims(doc: &Document) -> Vec<(f32, f32)> {
    doc.pages().iter().map(|p| p.render_dimensions()).collect()
}

/// Rasterize a single page (0-based) of an already-parsed [`Document`] at `scale`
/// (PDF point-size × this) to a BGRA `RenderImage` composited onto white. Higher
/// scale = sharper but more memory; [`PdfView`] picks `scale` from the display's
/// pixel ratio, zoom, and quality so pages are crisp without wasting memory.
pub fn render_page(doc: &Document, idx: usize, scale: f32) -> Result<Arc<RenderImage>, String> {
    let pixmaps = hayro::render_pdf(
        doc,
        scale,
        InterpreterSettings::default(),
        &hayro::RenderSettings::default(),
        Some(idx..=idx),
    )
    .ok_or_else(|| format!("render page {idx}"))?;
    let pixmap = pixmaps
        .into_iter()
        .next()
        .ok_or_else(|| format!("no page {idx}"))?;

    let (w, h) = (u32::from(pixmap.width()), u32::from(pixmap.height()));
    let src = pixmap.data_as_u8_slice(); // premultiplied RGBA8, row-major
    let mut bgra = vec![0u8; src.len()];
    for (out, p) in bgra
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(src.as_chunks::<4>().0)
    {
        // Composite premultiplied src over white (out = src + 255-a; src ≤ a so no
        // overflow), then RGBA→BGRA (gpui's RenderImage is BGRA).
        let add = 255 - p[3];
        out[0] = p[2].saturating_add(add); // B
        out[1] = p[1].saturating_add(add); // G
        out[2] = p[0].saturating_add(add); // R
        out[3] = 255;
    }
    let buf = RgbaImage::from_raw(w, h, bgra).ok_or_else(|| "bad pixel buffer".to_string())?;
    Ok(Arc::new(RenderImage::new(vec![Frame::new(buf)])))
}

/// True if a link/image `src` points at a PDF (by extension, case-insensitive).
pub fn is_pdf(src: &str) -> bool {
    let src = src.trim_end();
    // A URL query (`report.pdf?v=2`) doesn't change what the file is; `#`
    // stays — it's the page-jump anchor (`file.pdf#p3`), stripped by callers.
    let path = src.split('?').next().unwrap_or(src);
    path.to_lowercase().ends_with(".pdf")
}

// ─────────────────────────────── Viewport virtualization ───────────────────────────────

/// Base on-screen page width (points) at zoom 1.0; pages keep their aspect ratio.
pub const PAGE_WIDTH: f32 = 820.0;
/// Vertical gap between page slots (matches the column `gap`).
const PAGE_GAP: f32 = 10.0;
/// Top/bottom padding of the page column (matches the column `py`).
const PAGE_PAD_Y: f32 = 16.0;
/// Width of the custom vertical scrollbar gutter (px). The thumb floats over the
/// right edge of the viewport (overlay-style), so it doesn't shift the page column.
const SCROLLBAR_W: f32 = 12.0;
/// Minimum thumb height (px) so the scrollbar stays grabbable in very long PDFs.
const MIN_THUMB_H: f32 = 32.0;
/// Extra pages to keep rasterized above and below the visible range, so scrolling
/// finds them already rendered (and small wiggles don't thrash render/evict).
const MARGIN: usize = 3;

/// Geometry for painting + dragging the custom scrollbar, derived each frame from
/// the content height, the viewport height, and the current scroll offset. `None`
/// when there's nothing to scroll (everything fits, or the viewport isn't laid out
/// yet). All values are px in the scroll area's coordinate frame.
struct ScrollbarMetrics {
    /// Top of the scroll area (track) in window coordinates.
    track_top: f32,
    /// Track height (= viewport height).
    track_h: f32,
    /// Thumb height.
    thumb_h: f32,
    /// Thumb top, relative to the track top.
    thumb_top: f32,
    /// Maximum scrollable distance (content_h − viewport_h).
    max_scroll: f32,
    /// Maximum thumb travel within the track (track_h − thumb_h).
    thumb_max_travel: f32,
}

/// Drag payload for the scrollbar thumb. gpui's `on_drag`/`on_drag_move` is the only
/// move tracking that keeps firing once the cursor leaves the element — or the window —
/// mid-drag (a plain `on_mouse_move` is bounds-gated, which froze the scroll the moment
/// the pointer left the viewer). A scrollbar has no drag "ghost", so the payload renders
/// nothing; the grab offset lives on `PdfView::scrollbar_drag`.
#[derive(Clone)]
struct ScrollbarDrag;

impl Render for ScrollbarDrag {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

/// A page's on-screen height for a given column width, preserving aspect ratio.
fn display_height((w, h): (f32, f32), page_width: f32) -> f32 {
    if w > 0.0 {
        page_width * (h / w)
    } else {
        page_width
    }
}

/// The inclusive page-index range `(start, end)` to keep rasterized for the given
/// scroll position: the pages intersecting the viewport, padded by [`MARGIN`]. Pure
/// (mirrors [`PdfView`]'s slot layout) so it's unit-testable. `page_width` is the
/// on-screen column width (base × zoom); `scroll_y` is how far the content is
/// scrolled down (px ≥ 0); `viewport_h` is the visible height (px).
pub fn keep_window(
    dims: &[(f32, f32)],
    page_width: f32,
    scroll_y: f32,
    viewport_h: f32,
) -> (usize, usize) {
    if dims.is_empty() {
        return (0, 0);
    }
    // Before the first paint the viewport height is unknown (0); assume a page or so
    // high so the first pages still render.
    let vh = if viewport_h > 1.0 { viewport_h } else { 900.0 };
    let top = scroll_y.max(0.0);
    let bottom = top + vh;

    let mut y = PAGE_PAD_Y;
    let mut first: Option<usize> = None;
    let mut last = 0usize;
    for (i, dim) in dims.iter().enumerate() {
        let page_top = y;
        let page_bottom = y + display_height(*dim, page_width);
        if page_bottom > top && page_top < bottom {
            first.get_or_insert(i);
            last = i;
        }
        y = page_bottom + PAGE_GAP;
    }
    let first = first.unwrap_or(0);
    let start = first.saturating_sub(MARGIN);
    let end = (last + MARGIN).min(dims.len() - 1);
    (start, end)
}

/// The index of the page under the line `y` (px down the column; callers pass
/// the viewport's middle) — the "current" page for a page counter, so the last
/// page counts once it fills the view even though it can't scroll to the top.
/// Pure; mirrors the slot layout.
fn current_page(dims: &[(f32, f32)], page_width: f32, scroll_y: f32) -> usize {
    let top = scroll_y.max(0.0);
    let mut y = PAGE_PAD_Y;
    for (i, dim) in dims.iter().enumerate() {
        let page_bottom = y + display_height(*dim, page_width);
        if page_bottom > top {
            return i;
        }
        y = page_bottom + PAGE_GAP;
    }
    dims.len().saturating_sub(1)
}

/// The y offset (px) of page `index`'s top in the laid-out column. Pure.
fn page_top_y(dims: &[(f32, f32)], page_width: f32, index: usize) -> f32 {
    let mut y = PAGE_PAD_Y;
    for dim in dims.iter().take(index) {
        y += display_height(*dim, page_width) + PAGE_GAP;
    }
    y
}

/// The rasterization scale for one page: enough pixels to fill its on-screen size at
/// the display's pixel ratio × the host's quality multiplier, clamped so high
/// zoom/DPI can't mint runaway bitmaps. Pure. `page_width` is the on-screen column
/// width (base × zoom); `page_pt_width` is the page's width in PDF points.
fn render_scale(page_width: f32, scale_factor: f32, quality: f32, page_pt_width: f32) -> f32 {
    if page_pt_width > 0.0 {
        (page_width * scale_factor * quality / page_pt_width).clamp(0.5, MAX_RENDER_SCALE)
    } else {
        1.5
    }
}

// ─────────────────────────────── Component: PdfView ───────────────────────────────

/// Automatic zoom-to-fit modes — see [`PdfView::fit_width`] / [`PdfView::fit_page`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FitMode {
    /// The page column fills the viewport width.
    Width,
    /// The whole current page fits inside the viewport.
    Page,
}

/// Smallest / largest zoom the viewer allows.
const MIN_ZOOM: f32 = 0.5;
const MAX_ZOOM: f32 = 3.0;
/// Multiplicative step for one zoom-in / zoom-out.
const ZOOM_STEP: f32 = 1.25;
/// Smallest / largest render-quality multiplier the viewer honors.
const MIN_QUALITY: f32 = 0.25;
const MAX_QUALITY: f32 = 3.0;
/// Cap on the rasterization scale, so high zoom on a Retina display can't mint
/// enormous page bitmaps. Above this, pages soften slightly instead of ballooning.
const MAX_RENDER_SCALE: f32 = 4.0;

/// A page's render state. The bitmap is kept while a re-render (zoom / quality
/// change) is in flight, so the page never blanks — gpui rescales the old bitmap
/// until the crisp one lands.
#[derive(Default, Clone)]
struct Slot {
    /// Last rasterized bitmap (may be a stale scale during a re-render); shown scaled
    /// meanwhile. `None` when never rendered or evicted.
    image: Option<Arc<RenderImage>>,
    /// Generation `image` was rendered at; if it differs from the view's generation,
    /// the bitmap is stale and the page is re-rendered (while still shown).
    image_gen: u64,
    /// A background rasterization is in flight (don't spawn another).
    loading: bool,
}

/// Colors for the [`PdfView`] chrome. Map your theme onto this; [`PdfStyle::default`]
/// is a neutral dark palette.
#[derive(Clone, Copy)]
pub struct PdfStyle {
    /// Viewer background.
    pub bg: Hsla,
    /// Page-slot border and the header divider.
    pub border: Hsla,
    /// Background of an unrendered page slot (placeholder) and control hover.
    pub placeholder_bg: Hsla,
    /// "Page N" / "Loading…" placeholder text.
    pub placeholder_fg: Hsla,
    /// Header filename and control text.
    pub header_fg: Hsla,
    /// Header "· N pages" / page counter text.
    pub header_muted: Hsla,
}

impl Default for PdfStyle {
    fn default() -> Self {
        Self {
            bg: hsla(0.0, 0.0, 0.12, 1.0),
            border: hsla(0.0, 0.0, 1.0, 0.10),
            placeholder_bg: hsla(0.0, 0.0, 1.0, 0.04),
            placeholder_fg: hsla(0.0, 0.0, 1.0, 0.40),
            header_fg: hsla(0.0, 0.0, 1.0, 0.70),
            header_muted: hsla(0.0, 0.0, 1.0, 0.40),
        }
    }
}

/// Supplies the current [`PdfStyle`] at paint time. Because [`PdfView`] is a
/// persistent entity (not rebuilt by its parent each frame), it reads its colors
/// through this closure — returning fresh colors each call lets the viewer follow
/// live theme changes (and differ per window) without the host pushing updates.
pub type PdfStyleFn = Rc<dyn Fn() -> PdfStyle>;

/// Supplies the current render-quality multiplier at paint time (1.0 = native DPI;
/// < 1 is faster and softer, > 1 supersamples). Read like [`PdfStyleFn`], so a host
/// setting change (e.g. a Settings slider) re-renders all open viewers — in every
/// window — automatically. Clamped to a sane range internally.
pub type PdfQualityFn = Rc<dyn Fn() -> f32>;

/// A highlight to draw on the PDF, located by its quote. The host derives these from
/// its own store (e.g. the markdown blocks that link this PDF) and hands them to the
/// viewer via [`PdfView::set_highlights`]; the viewer finds the quote with the text
/// layer and draws a translucent box over each line it spans. (`markup` feature.)
#[cfg(feature = "markup")]
#[derive(Clone)]
pub struct Highlight {
    /// Host identifier, echoed back on click (e.g. to jump to the source note).
    pub id: u64,
    /// 0-based page the quote is on.
    pub page: usize,
    /// The quoted text to locate (matched case- and whitespace-insensitively).
    pub quote: String,
    /// Which occurrence on the page (0-based), for a quote that repeats.
    pub occurrence: usize,
    /// Fill color; drawn translucent.
    pub color: Hsla,
    /// An **area (image-region) highlight**: a normalized page rect drawn
    /// directly — no text layer involved, so it works on scans and figures.
    /// When set, `quote`/`occurrence` are not used for locating.
    pub region: Option<NormRect>,
}

/// Invoked with a [`Highlight`]'s `id` when the user clicks it. (`markup` feature.)
#[cfg(feature = "markup")]
pub type HighlightClickFn = Rc<dyn Fn(u64, &mut Window, &mut gpui::App)>;

/// Invoked when the user finishes a drag-selection in "highlight mode": the page
/// (0-based), the selected one-line quote, which occurrence of it on the page, and the
/// label of the picked color (the opaque tag from [`set_highlight_palette`], for the
/// host to store). The host turns this into a stored note. (`markup` feature.)
#[cfg(feature = "markup")]
pub type CreateHighlightFn =
    Rc<dyn Fn(usize, String, usize, SharedString, &mut Window, &mut gpui::App)>;

/// Invoked when the user finishes a box-drag in "area mode": the page (0-based), the
/// dragged rect in normalized page coordinates, and the label of the picked color.
/// The host stores it and hands it back as a [`Highlight`] with `region` set.
/// (`markup` feature.)
#[cfg(feature = "markup")]
pub type CreateAreaFn = Rc<dyn Fn(usize, NormRect, SharedString, &mut Window, &mut gpui::App)>;

/// The normalized rect spanned by two drag endpoints, in either direction.
/// (`markup` feature.)
#[cfg(feature = "markup")]
fn norm_rect_between(a: NormPoint, b: NormPoint) -> NormRect {
    NormRect {
        x: a.x.min(b.x),
        y: a.y.min(b.y),
        w: (a.x - b.x).abs(),
        h: (a.y - b.y).abs(),
    }
}

/// Invoked from the load-failure pane's "Open in system viewer" button, so the
/// host can hand the file to the OS default app — the viewer itself stays
/// host-agnostic (no process spawning). Set via [`PdfView::set_on_open_external`];
/// without it the pane shows no button.
pub type OpenExternalFn = Rc<dyn Fn(&mut Window, &mut gpui::App)>;

/// Cache state for a page's extracted text layer. (`markup` feature.)
#[cfg(feature = "markup")]
enum TextSlot {
    Loading,
    Ready(PageText),
    Failed,
}

/// One find-in-PDF match: the page it's on and one normalized rect per line it spans.
/// (`search` feature.)
#[cfg(feature = "search")]
struct SearchMatch {
    page: usize,
    rects: Vec<NormRect>,
}

/// A page-virtualized PDF viewer: a scrollable column of page slots, each sized from
/// the PDF's page dimensions up front (so the scrollbar is correct for the whole
/// document) but only rasterized while near the viewport. Pages scrolled away are
/// freed — CPU pixel buffer *and* GPU atlas texture — so memory is bounded by what's
/// on screen rather than the page count.
///
/// Built-in controls: a header with page navigation (‹ / ›, a click-to-edit page
/// counter you can type a number into) and zoom (−, a percentage that resets to
/// 100%, +); the keyboard shortcuts PageUp / PageDown / Home / End and ⌘=/⌘-/⌘0
/// (when the viewer is focused — click it first); DPI-aware rasterization scaled by
/// the host's [quality](PdfQualityFn) multiplier; and no blanking on zoom/quality
/// changes (the old bitmap is shown, rescaled, until the crisp one lands).
///
/// Emitted when the view's lock state changes — encrypted-and-locked, unlocked, or a
/// failed unlock — so a host rendering a password prompt around the viewer knows to
/// re-render. (Fired only on these transitions, not on every redraw.)
pub enum PdfEvent {
    LockChanged,
    /// The file couldn't be read or parsed (see [`PdfView::load_error`]) —
    /// terminal for this view; the viewer shows the message in place of the
    /// loading placeholder. Also fired when a retry-unlock fails with a
    /// non-password error (e.g. an unsupported encryption handler discovered
    /// at unlock time), so a password prompt knows to stand down.
    LoadFailed,
    /// A form-field widget was clicked (`forms` feature): the field's
    /// description and its current window-space bounds — everything a host
    /// needs to toggle a checkbox or seat a text input right over the widget,
    /// write through [`set_form_value`], persist, and call
    /// [`PdfView::replace_bytes`].
    #[cfg(feature = "forms")]
    FieldClicked {
        field: FormField,
        bounds: Bounds<Pixels>,
    },
}

/// Construct with [`PdfView::new`] inside `cx.new`; it loads and measures the file
/// off-thread. Render the resulting `Entity<PdfView>` like any child view. Call
/// [`release`](PdfView::release) before dropping it (e.g. when its tab closes) to
/// free the atlas textures gpui won't free on plain drop.
pub struct PdfView {
    header_visible: bool,
    path: PathBuf,
    style: PdfStyleFn,
    quality: PdfQualityFn,
    /// The parsed PDF (shared with the background render tasks); `None` until the
    /// off-thread load finishes.
    pdf: Option<Arc<Document>>,
    /// The raw file bytes, kept so an encrypted PDF can be retried with a password
    /// without re-reading the file. `None` until the load reads them.
    bytes: Option<Arc<Vec<u8>>>,
    /// The PDF is encrypted and not yet unlocked — the host shows a password prompt
    /// and calls [`PdfView::unlock`] instead of rendering the viewer.
    locked: bool,
    /// The most recent [`PdfView::unlock`] used a wrong password — drives the
    /// prompt's "incorrect password" message; cleared on the next attempt.
    unlock_failed: bool,
    /// A terminal read/parse failure — the viewer renders this message
    /// instead of sitting on "Loading PDF…" forever.
    load_error: Option<SharedString>,
    /// Handler behind the failure pane's "Open in system viewer" button.
    on_open_external: Option<OpenExternalFn>,
    /// `(width, height)` in points per page — drives page-slot sizing.
    dims: Vec<(f32, f32)>,
    /// Per-page render state; only pages near the viewport hold a bitmap.
    pages: Vec<Slot>,
    scroll: ScrollHandle,
    /// While the scrollbar thumb is being dragged: the pointer's vertical offset (px)
    /// from the thumb's top at grab time, so the thumb tracks the cursor. `None` when
    /// not dragging the scrollbar.
    scrollbar_drag: Option<f32>,
    /// Active zoom-to-fit mode: re-fits on every viewport resize until a
    /// manual zoom clears it.
    fit: Option<FitMode>,
    /// Viewport size the fit was last computed for (so a resize re-fits once).
    fit_viewport: (f32, f32),
    /// On-screen zoom factor (1.0 = base width). Affects layout and render scale.
    zoom: f32,
    /// The quality multiplier the pages were last rendered at; compared against the
    /// `quality` source each frame to detect a host setting change.
    last_quality: f32,
    /// Bumped whenever the render scale changes (zoom or quality). Visible pages with
    /// an older `image_gen` re-render; in-flight renders from an older generation are
    /// discarded so a stale-scale bitmap never lands.
    generation: u64,
    /// Painted bitmaps awaiting a `drop_image` (which needs a `Window`); drained at
    /// the top of `ensure_window`. Used when a fresh bitmap replaces an old one.
    pending_drops: Vec<Arc<RenderImage>>,
    /// `Some` while the page-number field is being edited (the typed digits).
    page_input: Option<String>,
    focus: FocusHandle,
    /// The document outline (bookmarks), extracted once on load; empty if the PDF
    /// has none. Drives the optional table-of-contents panel.
    outline: Vec<OutlineItem>,
    /// Whether the table-of-contents panel is open.
    toc_open: bool,
    /// Per-page clickable link annotations (internal page jumps + external URIs),
    /// extracted once on load. Overlaid as transparent click targets on each page.
    links: Vec<Vec<PdfLink>>,
    /// Form-field widgets (`forms` feature), enumerated on load from the
    /// original bytes. Overlaid like `links`; a click emits
    /// [`PdfEvent::FieldClicked`].
    #[cfg(feature = "forms")]
    form_fields: Vec<FormField>,
    /// Highlights to draw (markup), provided by the host.
    #[cfg(feature = "markup")]
    highlights: Vec<Highlight>,
    /// Per-page extracted text layer, built lazily for pages with highlights.
    #[cfg(feature = "markup")]
    page_text: std::collections::HashMap<usize, TextSlot>,
    /// Click handler for a highlight (markup).
    #[cfg(feature = "markup")]
    on_highlight: Option<HighlightClickFn>,
    /// "Area mode" (only meaningful while `selecting`): a drag marks a page
    /// region instead of selecting text (markup).
    #[cfg(feature = "markup")]
    area_mode: bool,
    /// Called when an area drag finishes, so the host stores it (markup).
    #[cfg(feature = "markup")]
    on_create_area: Option<CreateAreaFn>,
    /// "Highlight mode": dragging over text selects + creates a highlight (markup).
    #[cfg(feature = "markup")]
    selecting: bool,
    /// In-progress drag selection: (page, start, current) in normalized coords.
    #[cfg(feature = "markup")]
    sel_drag: Option<(usize, NormPoint, NormPoint)>,
    /// A finished drag outside highlight mode: text selected for ⌘C. Cleared by
    /// the next mouse-down.
    #[cfg(feature = "markup")]
    text_sel: Option<(usize, NormPoint, NormPoint)>,
    /// Called when a drag-selection finishes, so the host stores the note (markup).
    #[cfg(feature = "markup")]
    on_create: Option<CreateHighlightFn>,
    /// Host-supplied highlight colors `(label, fill)`; the picker shows these and the
    /// label is echoed back on create. Empty → a single default yellow.
    #[cfg(feature = "markup")]
    palette: Vec<(SharedString, Hsla)>,
    /// Index into `palette` for new highlights.
    #[cfg(feature = "markup")]
    active_color: usize,
    /// Whether the color picker dropdown is showing.
    #[cfg(feature = "markup")]
    palette_open: bool,
    /// Page whose highlights are briefly flashing (after a jump from a note), if any.
    #[cfg(feature = "markup")]
    flash: Option<usize>,
    /// Bumped on each reveal; the deferred clear no-ops if a newer flash superseded it.
    #[cfg(feature = "markup")]
    flash_gen: u64,
    /// A reveal requested before the document finished loading; applied once it does.
    #[cfg(feature = "markup")]
    pending_reveal: Option<usize>,
    /// Whether the find-in-PDF bar is open. (`search` feature.)
    #[cfg(feature = "search")]
    search_open: bool,
    /// The current search query (edited in the find bar).
    #[cfg(feature = "search")]
    search_query: String,
    /// Matches across the document, in reading order (page, then top-to-bottom).
    #[cfg(feature = "search")]
    matches: Vec<SearchMatch>,
    /// Index into `matches` of the focused match (the one ↑/↓/Enter cycle through).
    #[cfg(feature = "search")]
    current_match: Option<usize>,
}


impl EventEmitter<PdfEvent> for PdfView {}

mod view;


/// The terminal-failure pane: the file name stays in the tab; the pane says
/// why the viewer is empty (instead of an eternal "Loading PDF…").
fn load_failed(
    style: PdfStyle,
    err: SharedString,
    open_external: Option<OpenExternalFn>,
) -> impl IntoElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .gap(px(6.))
        .items_center()
        .justify_center()
        .bg(style.bg)
        .child(
            div()
                .text_color(style.placeholder_fg)
                .child("This PDF couldn’t be opened"),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(style.placeholder_fg)
                .max_w(px(520.))
                .child(err),
        )
        // Graceful hand-off: the file may still open fine in the OS viewer
        // (unsupported encryption handler, exotic features).
        .children(open_external.map(|handler| {
            div()
                .id("pdf-open-external")
                .mt(px(8.))
                .px(px(10.))
                .py(px(4.))
                .rounded(px(5.))
                .border_1()
                .border_color(style.border)
                .text_size(px(12.))
                .text_color(style.header_fg)
                .cursor_pointer()
                .hover(|s| s.bg(style.placeholder_bg))
                .child("Open in system viewer")
                .on_click(move |_, window, cx| handler(window, cx))
        }))
}

fn loading(style: PdfStyle) -> impl IntoElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(style.bg)
        .child(div().text_color(style.placeholder_fg).child("Loading PDF…"))
}

/// `c` at full opacity: floating surfaces (tooltips, the popover stack, the
/// scroll-to-top button) take the viewer background without its alpha, so a
/// host with a translucent viewer still gets readable popovers.
fn solid(c: Hsla) -> Hsla {
    Hsla { a: 1.0, ..c }
}

/// A minimal themed tooltip view — gpui's `.tooltip()` takes any view, and we don't
/// pull in a UI crate just for one label.
struct Tip {
    text: SharedString,
    fg: Hsla,
    bg: Hsla,
    border: Hsla,
}

impl Render for Tip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // gpui anchors the tooltip's top-left at the mouse position (+1px), i.e. *inside*
        // the hovered control. A transparent top padding on the root shifts the visible
        // box down to clear the control + its bar/header padding. (Padding is applied to
        // a `layout_as_root` element; a top *margin* on the root is ignored.)
        if self.text.is_empty() {
            return div();
        }
        div().pt(px(22.0)).child(
            div()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(self.border)
                .bg(self.bg)
                .text_color(self.fg)
                .text_size(px(11.0))
                .child(self.text.clone()),
        )
    }
}

/// Mac shortcut glyphs (`⇧⌘X`) as this platform writes them (`Ctrl+Shift+X`);
/// unchanged on macOS. Rewrites every shortcut inside `s`, so whole tooltips
/// like "Zoom in (⌘+)" pass through.
fn platform_keys(s: &str) -> String {
    if cfg!(target_os = "macos") {
        return s.to_string();
    }
    let mut out = String::new();
    let (mut ctrl, mut alt, mut shift) = (false, false, false);
    for c in s.chars() {
        match c {
            '⌘' | '⌃' => ctrl = true,
            '⌥' => alt = true,
            '⇧' => shift = true,
            _ => {
                for (on, name) in [(ctrl, "Ctrl+"), (alt, "Alt+"), (shift, "Shift+")] {
                    if on {
                        out.push_str(name);
                    }
                }
                (ctrl, alt, shift) = (false, false, false);
                out.push(c);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn is_pdf_sees_through_url_queries() {
        assert!(super::is_pdf("report.pdf"));
        assert!(super::is_pdf("Report.PDF "));
        assert!(super::is_pdf("https://x.test/report.pdf?v=2"));
        assert!(!super::is_pdf("report.pdf.png"));
        assert!(!super::is_pdf("a.png?name=report.pdf"));
    }

    use super::*;

    #[test]
    fn detects_pdf_extension() {
        assert!(is_pdf("a.pdf"));
        assert!(is_pdf("images/B.PDF"));
        assert!(!is_pdf("a.png"));
        assert!(!is_pdf("notapdf"));
    }

    // 10 US-Letter-ish pages (portrait): disp_h = 820 * 11/8.5 ≈ 1061.2 px each.
    fn letter_pages(n: usize) -> Vec<(f32, f32)> {
        vec![(8.5, 11.0); n]
    }

    #[test]
    fn window_at_top_covers_first_pages_plus_margin() {
        let dims = letter_pages(10);
        // Top of the document, ~900px viewport → page 0 visible, ±MARGIN(3).
        assert_eq!(keep_window(&dims, PAGE_WIDTH, 0.0, 900.0), (0, 3));
    }

    #[test]
    fn window_follows_scroll() {
        let dims = letter_pages(10);
        // Scrolled into page 2 (page tops ≈ 16, 1087, 2158, …).
        assert_eq!(keep_window(&dims, PAGE_WIDTH, 2200.0, 900.0), (0, 5));
    }

    #[test]
    fn window_clamps_at_the_end() {
        let dims = letter_pages(10);
        // Scrolled near the bottom: last pages, end clamped to the final index.
        let (start, end) = keep_window(&dims, PAGE_WIDTH, 9000.0, 900.0);
        assert_eq!(end, 9);
        assert!(start >= 5);
    }

    #[test]
    fn empty_doc_is_safe() {
        assert_eq!(keep_window(&[], PAGE_WIDTH, 0.0, 900.0), (0, 0));
    }

    #[test]
    fn current_page_tracks_scroll() {
        let dims = letter_pages(10);
        assert_eq!(current_page(&dims, PAGE_WIDTH, 0.0), 0);
        // Page tops ≈ 16, 1087, 2158; scrolled to 2200 sits in page 2.
        assert_eq!(current_page(&dims, PAGE_WIDTH, 2200.0), 2);
    }

    #[test]
    fn page_top_y_accumulates() {
        let dims = letter_pages(10);
        assert_eq!(page_top_y(&dims, PAGE_WIDTH, 0), PAGE_PAD_Y);
        // page 1 top = pad + one page height + gap.
        let expected = PAGE_PAD_Y + display_height((8.5, 11.0), PAGE_WIDTH) + PAGE_GAP;
        assert!((page_top_y(&dims, PAGE_WIDTH, 1) - expected).abs() < 0.01);
    }

    #[test]
    fn zoom_widens_layout() {
        let dims = letter_pages(3);
        // A wider column pushes later pages further down.
        let one = page_top_y(&dims, PAGE_WIDTH, 2);
        let two = page_top_y(&dims, PAGE_WIDTH * 2.0, 2);
        assert!(two > one);
    }

    #[test]
    fn render_scale_scales_with_dpi_quality_and_clamps() {
        // US-Letter (612pt) at base width, native (1×): ~1.34.
        let s = render_scale(PAGE_WIDTH, 1.0, 1.0, 612.0);
        assert!((s - 1.339).abs() < 0.01);
        // 2× display ratio doubles it.
        assert!((render_scale(PAGE_WIDTH, 2.0, 1.0, 612.0) - 2.0 * s).abs() < 0.01);
        // Quality multiplies too.
        assert!((render_scale(PAGE_WIDTH, 1.0, 2.0, 612.0) - 2.0 * s).abs() < 0.01);
        // Clamped at the top end.
        assert_eq!(render_scale(PAGE_WIDTH, 4.0, 3.0, 100.0), MAX_RENDER_SCALE);
        // Zero-width page falls back, never divides by zero.
        assert_eq!(render_scale(PAGE_WIDTH, 2.0, 1.0, 0.0), 1.5);
    }
}
