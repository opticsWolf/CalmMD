//! Interaction state of the viewer: loading, zoom, fit, search, highlights.
//!
//! Painting lives in `render`; the data types stay in the crate root.

use crate::*;
mod render;

impl PdfView {
    /// Create a viewer for `path`, kicking off the off-thread read + parse + measure.
    /// `style` supplies chrome colors and `quality` the DPI multiplier, both read at
    /// paint time (see [`PdfStyleFn`] / [`PdfQualityFn`]). Call inside
    /// `cx.new(|cx| PdfView::new(path, style, quality, cx))`.
    pub fn new(
        path: PathBuf,
        style: PdfStyleFn,
        quality: PdfQualityFn,
        cx: &mut Context<Self>,
    ) -> Self {
        let load_path = path.clone();
        cx.spawn(async move |this, cx| {
            // Read the file off-thread, keep the bytes (so an encrypted PDF can be
            // retried with a password without re-reading), then parse + measure.
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    let bytes = Arc::new(std::fs::read(&load_path).map_err(|e| e.to_string())?);
                    Ok::<_, String>((bytes.clone(), prepare(bytes, "")))
                })
                .await;
            let (bytes, prepared) = match loaded {
                Ok(x) => x,
                Err(e) => {
                    log::error!("read pdf: {e}");
                    let _ = this.update(cx, |this, cx| {
                        this.fail_load(format!("Couldn’t read the file: {e}"), cx);
                    });
                    return;
                }
            };
            let _ = this.update(cx, |this, cx| {
                this.bytes = Some(bytes);
                match prepared {
                    Ok(p) => this.install_document(p, cx),
                    // Encrypted: hold for the host to prompt + call `unlock`.
                    Err(LoadError::Locked) => {
                        this.locked = true;
                        cx.emit(PdfEvent::LockChanged);
                        cx.notify();
                    }
                    Err(LoadError::Other(e)) => {
                        log::error!("parse pdf: {e}");
                        this.fail_load(format!("Couldn’t open the PDF: {e}"), cx);
                    }
                }
            });
        })
        .detach();

        let last_quality = quality().clamp(MIN_QUALITY, MAX_QUALITY);
        Self {
            header_visible: true,
            path,
            style,
            quality,
            pdf: None,
            bytes: None,
            locked: false,
            unlock_failed: false,
            load_error: None,
            on_open_external: None,
            dims: Vec::new(),
            pages: Vec::new(),
            scroll: ScrollHandle::new(),
            scrollbar_drag: None,
            fit: None,
            fit_viewport: (0.0, 0.0),
            zoom: 1.0,
            last_quality,
            generation: 0,
            pending_drops: Vec::new(),
            page_input: None,
            focus: cx.focus_handle(),
            outline: Vec::new(),
            toc_open: false,
            links: Vec::new(),
            #[cfg(feature = "forms")]
            form_fields: Vec::new(),
            #[cfg(feature = "markup")]
            highlights: Vec::new(),
            #[cfg(feature = "markup")]
            page_text: std::collections::HashMap::new(),
            #[cfg(feature = "markup")]
            on_highlight: None,
            #[cfg(feature = "markup")]
            selecting: false,
            #[cfg(feature = "markup")]
            text_sel: None,
            #[cfg(feature = "markup")]
            area_mode: false,
            #[cfg(feature = "markup")]
            on_create_area: None,
            #[cfg(feature = "markup")]
            sel_drag: None,
            #[cfg(feature = "markup")]
            on_create: None,
            #[cfg(feature = "markup")]
            palette: Vec::new(),
            #[cfg(feature = "markup")]
            active_color: 0,
            #[cfg(feature = "markup")]
            palette_open: false,
            #[cfg(feature = "markup")]
            flash: None,
            #[cfg(feature = "markup")]
            flash_gen: 0,
            #[cfg(feature = "markup")]
            pending_reveal: None,
            #[cfg(feature = "search")]
            search_open: false,
            #[cfg(feature = "search")]
            search_query: String::new(),
            #[cfg(feature = "search")]
            matches: Vec::new(),
            #[cfg(feature = "search")]
            current_match: None,
        }
    }

    /// Store a freshly parsed document + its measurements and clear the lock — the
    /// shared tail of the initial load, a successful [`PdfView::unlock`], and
    /// [`PdfView::replace_bytes`].
    fn install_document(&mut self, prepared: Prepared, cx: &mut Context<Self>) {
        let n = prepared.dims.len();
        self.pdf = Some(prepared.doc);
        self.dims = prepared.dims;
        self.outline = prepared.toc;
        self.links = prepared.links;
        #[cfg(feature = "forms")]
        {
            self.form_fields = prepared.fields;
        }
        // Page slots: on the initial load, empty ones (the next render's
        // `ensure_window` rasterizes the visible window). On a replace_bytes
        // reload, KEEP the old bitmaps and bump the generation instead — the
        // stale page paints until its crisp replacement lands, the same
        // no-blanking swap zoom and quality changes use (blanking every slot
        // flashed the whole viewer black on each form-field write).
        if self.pages.len() == n {
            self.generation += 1;
            for slot in &mut self.pages {
                slot.loading = false;
            }
        } else {
            for slot in std::mem::replace(&mut self.pages, vec![Slot::default(); n]) {
                if let Some(arc) = slot.image {
                    self.pending_drops.push(arc);
                }
            }
        }
        // Stale text layers would locate highlights against the old bytes.
        #[cfg(feature = "markup")]
        self.page_text.clear();
        self.locked = false;
        self.unlock_failed = false;
        cx.emit(PdfEvent::LockChanged);
        cx.notify();
        // A note→PDF jump that arrived before the document loaded: apply it now.
        #[cfg(feature = "markup")]
        if let Some(p) = self.pending_reveal.take() {
            self.reveal_highlight(p, cx);
        }
    }

    /// A field's window-space bounds right now, from its page-normalized rect
    /// — the inverse of `point_to_page`'s mapping (`bounds_for_item` is in the
    /// scroll element's unscrolled frame; y shifts by the scroll offset).
    /// `None` before the page has laid out. (`forms` feature.)
    #[cfg(feature = "forms")]
    fn field_screen_bounds(
        &self,
        page: usize,
        nrect: (f32, f32, f32, f32),
    ) -> Option<Bounds<Pixels>> {
        let cb = self.scroll.bounds_for_item(page)?;
        let (nx, ny, nw, nh) = nrect;
        let w = f32::from(cb.size.width);
        let h = f32::from(cb.size.height);
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        Some(Bounds::new(
            point(
                cb.origin.x + px(nx * w),
                cb.origin.y + self.scroll.offset().y + px(ny * h),
            ),
            gpui::size(px(nw * w), px(nh * h)),
        ))
    }

    /// The document's form fields, as enumerated at load — for a host driving
    /// field-to-field navigation (Tab order is the enumeration order: page,
    /// then document order). (`forms` feature.)
    #[cfg(feature = "forms")]
    pub fn form_fields(&self) -> &[FormField] {
        &self.form_fields
    }

    /// Scroll so `field`'s widget is comfortably on-screen, then return its
    /// fresh window-space bounds — what a host needs to seat an input on a
    /// field reached by Tab rather than by click. `None` before layout.
    /// (`forms` feature.)
    #[cfg(feature = "forms")]
    pub fn reveal_field(
        &mut self,
        field: &FormField,
        cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (pw, ph) = *self.dims.get(field.page)?;
        if pw <= 0.0 || ph <= 0.0 {
            return None;
        }
        let (x0, y0, x1, y1) = field.rect;
        let nrect = (x0 / pw, 1.0 - y1 / ph, (x1 - x0) / pw, (y1 - y0) / ph);
        let cb = self.scroll.bounds_for_item(field.page)?;
        let vp = self.scroll.bounds();
        // Window-space y of the field at the current offset (bounds_for_item is
        // the unscrolled frame; window y = frame y + offset — see point_to_page).
        let field_top = f32::from(cb.origin.y) + nrect.1 * f32::from(cb.size.height);
        let field_h = nrect.3 * f32::from(cb.size.height);
        let off = f32::from(self.scroll.offset().y);
        let (vp_top, vp_bot) = (
            f32::from(vp.origin.y),
            f32::from(vp.origin.y) + f32::from(vp.size.height),
        );
        const MARGIN: f32 = 56.0;
        let win_y = field_top + off;
        let mut new_off = off;
        if win_y < vp_top + MARGIN {
            new_off = vp_top + MARGIN - field_top;
        } else if win_y + field_h > vp_bot - MARGIN {
            new_off = vp_bot - MARGIN - field_h - field_top;
        }
        let max = f32::from(self.scroll.max_offset().y);
        let new_off = new_off.clamp(-max.max(0.0), 0.0);
        if (new_off - off).abs() > 0.5 {
            self.scroll
                .set_offset(point(self.scroll.offset().x, px(new_off)));
            cx.notify();
        }
        self.field_screen_bounds(field.page, nrect)
    }

    /// Swap in a new version of the document — e.g. after a form-field write
    /// rewrote the file — keeping the scroll position, zoom, and view state.
    /// Re-parses off-thread; pages re-render as they come back on screen.
    pub fn replace_bytes(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        let bytes = Arc::new(bytes);
        self.bytes = Some(bytes.clone());
        cx.spawn(async move |this, cx| {
            let prepared = cx
                .background_executor()
                .spawn(async move { prepare(bytes, "") })
                .await;
            let _ = this.update(cx, |this, cx| match prepared {
                Ok(p) => this.install_document(p, cx),
                Err(e) => log::error!("replace pdf bytes: {e:?}"),
            });
        })
        .detach();
    }

    /// Whether the PDF is encrypted and awaiting a password — the host should show a
    /// prompt and call [`PdfView::unlock`] rather than rendering the viewer.
    pub fn is_locked(&self) -> bool {
        self.locked
    }

    /// Whether the most recent [`PdfView::unlock`] used a wrong password.
    pub fn unlock_failed(&self) -> bool {
        self.unlock_failed
    }

    /// Retry an encrypted PDF (see [`PdfView::is_locked`]) with `password`, reusing
    /// the bytes already read. Success renders the viewer; a wrong password sets
    /// [`PdfView::unlock_failed`] and leaves it locked. Emits [`PdfEvent::LockChanged`]
    /// either way so a host's password prompt can react.
    pub fn unlock(&mut self, password: String, cx: &mut Context<Self>) {
        let Some(bytes) = self.bytes.clone() else {
            return;
        };
        self.unlock_failed = false;
        cx.spawn(async move |this, cx| {
            let prepared = cx
                .background_executor()
                .spawn(async move { prepare(bytes, &password) })
                .await;
            let _ = this.update(cx, |this, cx| match prepared {
                Ok(p) => this.install_document(p, cx),
                Err(LoadError::Locked) => {
                    this.unlock_failed = true;
                    cx.emit(PdfEvent::LockChanged);
                    cx.notify();
                }
                Err(LoadError::Other(e)) => {
                    // Not a wrong password — e.g. an unsupported encryption
                    // handler discovered at unlock time. Terminal: swap the
                    // prompt for the error pane.
                    log::error!("unlock pdf: {e}");
                    this.locked = false;
                    this.fail_load(format!("Couldn’t open the PDF: {e}"), cx);
                    cx.emit(PdfEvent::LockChanged);
                }
            });
        })
        .detach();
    }

    /// Record a terminal load failure (the message renders in the viewer) and
    /// tell the host.
    fn fail_load(&mut self, msg: String, cx: &mut Context<Self>) {
        self.load_error = Some(msg.into());
        cx.emit(PdfEvent::LoadFailed);
        cx.notify();
    }

    /// The terminal read/parse failure shown in place of the viewer, if any.
    pub fn load_error(&self) -> Option<&SharedString> {
        self.load_error.as_ref()
    }

    /// Set the handler behind the failure pane's "Open in system viewer"
    /// button — a graceful hand-off for files hayro can't parse (unsupported
    /// encryption handlers, exotic features). Without one, the pane shows
    /// only the error text.
    pub fn set_on_open_external(&mut self, f: OpenExternalFn) {
        self.on_open_external = Some(f);
    }

    /// Set the highlights to draw — the host derives these from its own store (e.g.
    /// the markdown blocks that link this PDF). Pages with highlights extract their
    /// text layer lazily as they scroll into view, then each quote is located and
    /// boxed. (`markup` feature.)
    #[cfg(feature = "markup")]
    pub fn set_highlights(&mut self, highlights: Vec<Highlight>, cx: &mut Context<Self>) {
        self.highlights = highlights;
        cx.notify();
    }

    /// Set the handler invoked with a highlight's `id` when it's clicked (e.g. to jump
    /// to the source note). (`markup` feature.)
    #[cfg(feature = "markup")]
    pub fn set_on_highlight(&mut self, handler: HighlightClickFn) {
        self.on_highlight = Some(handler);
    }

    /// Set the handler invoked when a drag-selection finishes. (`markup` feature.)
    #[cfg(feature = "markup")]
    pub fn set_on_create_highlight(&mut self, handler: CreateHighlightFn) {
        self.on_create = Some(handler);
    }

    /// Toggle "highlight mode": when on, dragging over text selects it and fires the
    /// create handler instead of doing nothing. (`markup` feature.)
    #[cfg(feature = "markup")]
    pub fn toggle_select_mode(&mut self, cx: &mut Context<Self>) {
        self.selecting = !self.selecting;
        self.area_mode = false;
        self.sel_drag = None;
        // Turning highlight mode on pops the color picker down; off hides it.
        self.palette_open = self.selecting && !self.palette.is_empty();
        cx.notify();
    }

    /// Toggle "area mode": like highlight mode, but a drag marks a page *region*
    /// (an image/figure box) instead of selecting text, firing [`CreateAreaFn`]
    /// on release. Turning it on turns text-highlight mode's selection off (they
    /// share the pen state); turning either mode off clears the other.
    /// (`markup` feature.)
    #[cfg(feature = "markup")]
    pub fn toggle_area_mode(&mut self, cx: &mut Context<Self>) {
        if self.selecting && self.area_mode {
            self.selecting = false;
            self.area_mode = false;
        } else {
            self.selecting = true;
            self.area_mode = true;
        }
        self.sel_drag = None;
        self.palette_open = self.selecting && !self.palette.is_empty();
        cx.notify();
    }

    /// Set the handler invoked when an area (box) drag finishes. (`markup` feature.)
    #[cfg(feature = "markup")]
    pub fn set_on_create_area(&mut self, f: CreateAreaFn, _cx: &mut Context<Self>) {
        self.on_create_area = Some(f);
    }

    /// Set the highlight colors the picker offers, as `(label, fill)` pairs. The label
    /// is opaque to the viewer — it's echoed back via [`CreateHighlightFn`] so the host
    /// can store it (and map it back to a fill for [`set_highlights`]). (`markup`.)
    #[cfg(feature = "markup")]
    pub fn set_highlight_palette(
        &mut self,
        palette: Vec<(SharedString, Hsla)>,
        cx: &mut Context<Self>,
    ) {
        self.palette = palette;
        if self.active_color >= self.palette.len() {
            self.active_color = 0;
        }
        cx.notify();
    }

    /// The fill of the currently-selected palette color (default yellow if unset).
    #[cfg(feature = "markup")]
    fn active_color_hsla(&self) -> Hsla {
        self.palette
            .get(self.active_color)
            .map(|(_, c)| *c)
            .unwrap_or_else(|| hsla(0.14, 0.95, 0.55, 1.0))
    }

    /// The label of the currently-selected palette color (empty if unset).
    #[cfg(feature = "markup")]
    fn active_color_name(&self) -> SharedString {
        self.palette
            .get(self.active_color)
            .map(|(n, _)| n.clone())
            .unwrap_or_default()
    }

    /// Jump to a highlight from its note: scroll `page` into view (bringing its first
    /// highlight near the top when that page's text is already extracted) and briefly
    /// flash the page's highlights so the eye finds them. (`markup` feature.)
    #[cfg(feature = "markup")]
    pub fn reveal_highlight(&mut self, page: usize, cx: &mut Context<Self>) {
        if self.dims.is_empty() {
            // The document is still loading; apply the jump once it's measured.
            self.pending_reveal = Some(page);
            return;
        }
        let page = page.min(self.dims.len() - 1);
        let pw = self.page_width();
        // Default to the page top (like `go_to_page`); if the text is ready, scroll so
        // the first highlight on the page sits just below the viewport top.
        let mut y = if page == 0 {
            0.0
        } else {
            page_top_y(&self.dims, pw, page)
        };
        if let Some(TextSlot::Ready(pt)) = self.page_text.get(&page)
            && let Some(h) = self.highlights.iter().find(|h| h.page == page)
            && let Some(r) = pt.locate(&h.quote, h.occurrence).first()
        {
            let disp_h = display_height(self.dims[page], pw);
            y = (page_top_y(&self.dims, pw, page) + r.y * disp_h - 48.0).max(0.0);
        }
        self.scroll.set_offset(point(px(0.0), px(-y)));
        // Flash, then clear after a beat (unless a newer reveal supersedes this one).
        self.flash = Some(page);
        self.flash_gen = self.flash_gen.wrapping_add(1);
        let token = self.flash_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(1200))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.flash_gen == token {
                    this.flash = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    // ───────────────────────────── Find-in-PDF (search) ─────────────────────────────

    /// Toggle the find bar. On open, extract every page's text (off-thread, cached)
    /// and compute matches; on close, drop them. (`search` feature.)
    #[cfg(feature = "search")]
    pub fn toggle_search(&mut self, cx: &mut Context<Self>) {
        self.search_open = !self.search_open;
        if self.search_open {
            self.ensure_all_text(cx);
            self.recompute_matches(true, cx);
            if let Some(i) = self.current_match {
                self.goto_match(i, cx);
            }
        } else {
            self.matches.clear();
            self.current_match = None;
        }
        cx.notify();
    }

    /// Close the find bar and clear matches. (`search` feature.)
    #[cfg(feature = "search")]
    pub fn close_search(&mut self, cx: &mut Context<Self>) {
        self.search_open = false;
        self.matches.clear();
        self.current_match = None;
        cx.notify();
    }

    /// Re-run the search after the query changed: recompute matches and jump to the
    /// first one. (`search` feature.)
    #[cfg(feature = "search")]
    fn on_search_query_changed(&mut self, cx: &mut Context<Self>) {
        self.ensure_all_text(cx);
        self.recompute_matches(true, cx);
        if let Some(i) = self.current_match {
            self.goto_match(i, cx);
        }
    }

    /// Kick off text extraction for every page (idempotent, cached), so a search sees
    /// pages that were never scrolled into view. (`search` feature.)
    #[cfg(feature = "search")]
    fn ensure_all_text(&mut self, cx: &mut Context<Self>) {
        for p in 0..self.dims.len() {
            self.ensure_page_text(p, cx);
        }
    }

    /// Rebuild the match list from every page whose text is ready. With
    /// `reset_current`, focus the first match; otherwise keep the focused match (by
    /// page + position) across the rebuild, so a mid-sweep refresh doesn't jump. (`search`.)
    #[cfg(feature = "search")]
    fn recompute_matches(&mut self, reset_current: bool, cx: &mut Context<Self>) {
        let prev = if reset_current {
            None
        } else {
            self.current_match
                .and_then(|i| self.matches.get(i))
                .map(|m| (m.page, m.rects.first().map(|r| r.y).unwrap_or(0.0)))
        };
        self.matches.clear();
        let q = self.search_query.trim().to_string();
        if !q.is_empty() {
            for page in 0..self.dims.len() {
                if let Some(TextSlot::Ready(pt)) = self.page_text.get(&page) {
                    for rects in pt.find_matches(&q) {
                        if !rects.is_empty() {
                            self.matches.push(SearchMatch { page, rects });
                        }
                    }
                }
            }
        }
        self.current_match = if self.matches.is_empty() {
            None
        } else if let Some((pg, y)) = prev {
            self.matches
                .iter()
                .enumerate()
                .filter(|(_, m)| m.page == pg)
                .min_by(|(_, a), (_, b)| {
                    let da = (a.rects.first().map(|r| r.y).unwrap_or(0.0) - y).abs();
                    let db = (b.rects.first().map(|r| r.y).unwrap_or(0.0) - y).abs();
                    da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
                })
                .map(|(i, _)| i)
                .or(Some(0))
        } else {
            // Fresh query: start from the page the user is on, not the document top.
            self.match_from_viewport()
        };
        cx.notify();
    }

    /// The index of the first match at or below the current viewport top, so opening
    /// the find bar (or editing the query) starts from the page being read rather than
    /// the start of the document. Wraps to the first match if none are below. Matches
    /// are in reading order, so the first one past the fold is just `position`. (`search`.)
    #[cfg(feature = "search")]
    fn match_from_viewport(&self) -> Option<usize> {
        if self.matches.is_empty() {
            return None;
        }
        let pw = self.page_width();
        let scroll_y = f32::from(-self.scroll.offset().y).max(0.0);
        let idx = self.matches.iter().position(|m| {
            let ry = m.rects.first().map(|r| r.y).unwrap_or(0.0);
            page_top_y(&self.dims, pw, m.page) + ry * display_height(self.dims[m.page], pw)
                >= scroll_y
        });
        Some(idx.unwrap_or(0))
    }

    /// Focus the next match (wrapping) and scroll to it. (`search` feature.)
    #[cfg(feature = "search")]
    pub fn next_match(&mut self, cx: &mut Context<Self>) {
        if self.matches.is_empty() {
            return;
        }
        let n = self.matches.len();
        let i = self.current_match.map_or(0, |c| (c + 1) % n);
        self.current_match = Some(i);
        self.goto_match(i, cx);
    }

    /// Focus the previous match (wrapping) and scroll to it. (`search` feature.)
    #[cfg(feature = "search")]
    pub fn prev_match(&mut self, cx: &mut Context<Self>) {
        if self.matches.is_empty() {
            return;
        }
        let n = self.matches.len();
        let i = self.current_match.map_or(0, |c| (c + n - 1) % n);
        self.current_match = Some(i);
        self.goto_match(i, cx);
    }

    /// Bring match `idx` into view — but only scroll if it isn't already comfortably
    /// visible, so starting a search on the page you're reading doesn't yank it around.
    /// When it does scroll, the match lands a little below the viewport top. (`search`.)
    #[cfg(feature = "search")]
    fn goto_match(&mut self, idx: usize, cx: &mut Context<Self>) {
        if self.dims.is_empty() {
            return;
        }
        let Some(m) = self.matches.get(idx) else {
            return;
        };
        let page = m.page.min(self.dims.len() - 1);
        let ry = m.rects.first().map(|r| r.y).unwrap_or(0.0);
        let rh = m.rects.first().map(|r| r.h).unwrap_or(0.0);
        let pw = self.page_width();
        let disp_h = display_height(self.dims[page], pw);
        let top = page_top_y(&self.dims, pw, page) + ry * disp_h;
        let bottom = top + rh * disp_h;
        let scroll_y = f32::from(-self.scroll.offset().y).max(0.0);
        let viewport_h = f32::from(self.scroll.bounds().size.height).max(1.0);
        if top < scroll_y + 8.0 || bottom > scroll_y + viewport_h - 8.0 {
            let y = (top - 80.0).max(0.0);
            self.scroll.set_offset(point(px(0.0), px(-y)));
        }
        cx.notify();
    }

    /// Map a window-space point to the page it's over and normalized page coords.
    ///
    /// Uses gpui's *actual* per-page laid-out bounds (`bounds_for_item`) rather than
    /// re-summing `display_height`. That sum drifts from gpui's pixel-snapped layout
    /// (~0.18px per Letter page), which by ~page 150 of a long PDF lands the highlight a
    /// couple of text rows off the cursor. `bounds_for_item` is in the scroll element's
    /// unscrolled frame, so the cursor is shifted by the scroll offset to match.
    /// (`markup` feature.)
    #[cfg(feature = "markup")]
    fn point_to_page(&self, pos: gpui::Point<gpui::Pixels>) -> Option<(usize, NormPoint)> {
        let probe = f32::from(pos.y) - f32::from(self.scroll.offset().y);
        for i in 0..self.dims.len() {
            let Some(cb) = self.scroll.bounds_for_item(i) else {
                continue;
            };
            let top = f32::from(cb.origin.y);
            let h = f32::from(cb.size.height);
            if h > 0.0 && probe >= top && probe < top + h {
                let left = f32::from(cb.origin.x);
                let w = f32::from(cb.size.width).max(1.0);
                return Some((
                    i,
                    NormPoint {
                        x: ((f32::from(pos.x) - left) / w).clamp(0.0, 1.0),
                        y: ((probe - top) / h).clamp(0.0, 1.0),
                    },
                ));
            }
        }
        None
    }

    /// Extract `page`'s text layer off-thread (cached), so its highlights can be
    /// located on the next frame. (`markup` feature.)
    #[cfg(feature = "markup")]
    fn ensure_page_text(&mut self, page: usize, cx: &mut Context<Self>) {
        if self.page_text.contains_key(&page) {
            return;
        }
        let Some(pdf) = self.pdf.clone() else {
            return;
        };
        self.page_text.insert(page, TextSlot::Loading);
        cx.spawn(async move |this, cx| {
            let extracted = cx
                .background_executor()
                .spawn(async move { extract_page_text(&pdf, page) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.page_text.insert(
                    page,
                    match extracted {
                        Some(pt) => TextSlot::Ready(pt),
                        None => TextSlot::Failed,
                    },
                );
                cx.notify();
                // If a search is running and this was the last page to extract, fold in
                // its matches (keeping the focused one). Doing it once at the end keeps
                // the whole-document sweep from re-searching on every page.
                #[cfg(feature = "search")]
                if this.search_open
                    && !this.search_query.trim().is_empty()
                    && !this
                        .page_text
                        .values()
                        .any(|s| matches!(s, TextSlot::Loading))
                {
                    this.recompute_matches(false, cx);
                }
            });
        })
        .detach();
    }

    /// Free every rasterized page — CPU pixel buffer (by dropping the `Arc`s) *and*
    /// the GPU atlas texture. gpui caches one atlas texture per `RenderImage` on
    /// paint and only frees it via `drop_image`; a raw `ImageSource::Render` is never
    /// auto-evicted, so call this before dropping the view or the textures leak.
    pub fn release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for arc in std::mem::take(&mut self.pending_drops) {
            cx.drop_image(arc, Some(window));
        }
        for slot in std::mem::take(&mut self.pages) {
            if let Some(arc) = slot.image {
                cx.drop_image(arc, Some(window));
            }
        }
    }

    /// Free the viewer's GPU textures but **keep** its rendered page bitmaps —
    /// for a host moving this view to a different window (e.g. a tab drag). The
    /// old window's textures are released now; the kept bitmaps re-upload
    /// wherever the view next paints, so its pages appear there immediately,
    /// with scroll, zoom, and (for an encrypted file) the unlocked state intact.
    pub fn detach_textures(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for arc in std::mem::take(&mut self.pending_drops) {
            cx.drop_image(arc, Some(window));
        }
        for slot in &self.pages {
            if let Some(arc) = &slot.image {
                cx.drop_image(arc.clone(), Some(window));
            }
        }
    }

    /// Set the zoom factor (clamped), keeping the current page in view. Visible pages
    /// re-render crisp at the new scale; their current bitmaps stay on screen
    /// (rescaled) until the fresh ones land, so nothing blanks.
    pub fn set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        // A manual zoom takes over from any active fit mode.
        self.fit = None;
        self.apply_zoom(zoom, cx);
    }

    fn apply_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        let z = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        if (z - self.zoom).abs() < 0.001 {
            return;
        }
        let anchor = self.current_page_index();
        self.zoom = z;
        self.generation = self.generation.wrapping_add(1);
        self.go_to_page(anchor, cx);
        cx.notify();
    }

    /// Fit the page column to the viewport width. Sticky: re-fits as the
    /// viewer resizes, until a manual zoom (buttons, ⌘±/⌘0, [`set_zoom`])
    /// takes over. Toggles off if already active.
    ///
    /// [`set_zoom`]: Self::set_zoom
    pub fn fit_width(&mut self, cx: &mut Context<Self>) {
        self.toggle_fit(FitMode::Width, cx);
    }

    /// Fit the whole current page inside the viewport (both axes). Sticky
    /// like [`fit_width`](Self::fit_width); toggles off if already active.
    pub fn fit_page(&mut self, cx: &mut Context<Self>) {
        self.toggle_fit(FitMode::Page, cx);
    }

    fn toggle_fit(&mut self, mode: FitMode, cx: &mut Context<Self>) {
        self.fit = if self.fit == Some(mode) {
            None
        } else {
            Some(mode)
        };
        self.apply_fit(cx);
        cx.notify();
    }

    /// Compute + apply the zoom for the active fit mode against the current
    /// viewport. No-op before first layout (render re-applies once bounds are
    /// known) or with no fit active.
    fn apply_fit(&mut self, cx: &mut Context<Self>) {
        let Some(mode) = self.fit else {
            return;
        };
        let vp = self.scroll.bounds().size;
        let (vw, vh) = (f32::from(vp.width), f32::from(vp.height));
        if vw <= 1.0 || vh <= 1.0 {
            return;
        }
        self.fit_viewport = (vw, vh);
        // Chrome around the page column: the overlay scrollbar plus the page
        // slots' 1px borders and a hair of breathing room.
        let avail_w = (vw - SCROLLBAR_W - 6.0).max(50.0);
        let zoom = match mode {
            FitMode::Width => avail_w / PAGE_WIDTH,
            FitMode::Page => {
                let (pw, ph) = self
                    .dims
                    .get(self.current_page_index())
                    .copied()
                    .filter(|(w, h)| *w > 0.0 && *h > 0.0)
                    .unwrap_or((612.0, 792.0));
                let avail_h = (vh - 2.0 * PAGE_PAD_Y).max(50.0);
                (avail_h / (PAGE_WIDTH * (ph / pw))).min(avail_w / PAGE_WIDTH)
            }
        };
        self.apply_zoom(zoom, cx);
    }

    /// Zoom in one step.
    pub fn zoom_in(&mut self, cx: &mut Context<Self>) {
        self.set_zoom(self.zoom * ZOOM_STEP, cx);
    }

    /// Zoom out one step.
    pub fn zoom_out(&mut self, cx: &mut Context<Self>) {
        self.set_zoom(self.zoom / ZOOM_STEP, cx);
    }

    /// Reset zoom to 100%.
    pub fn reset_zoom(&mut self, cx: &mut Context<Self>) {
        self.set_zoom(1.0, cx);
    }

    /// Scroll so page `index` (0-based, clamped) is at the top of the viewport.
    pub fn go_to_page(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.dims.is_empty() {
            return;
        }
        let i = index.min(self.dims.len() - 1);
        // Align page `i`'s top with the viewport top so the page counter (which reads
        // the topmost visible page from the scroll offset) agrees with where we land.
        // Page 0 goes to the true document top (keeping its column padding).
        let y = if i == 0 {
            0.0
        } else {
            page_top_y(&self.dims, self.page_width(), i)
        };
        self.scroll.set_offset(point(px(0.0), px(-y)));
        cx.notify();
    }

    /// Toggle the table-of-contents (outline) panel.
    pub fn toggle_toc(&mut self, cx: &mut Context<Self>) {
        self.toc_open = !self.toc_open;
        cx.notify();
    }

    /// Whether the document has an outline (bookmarks) to show.
    pub fn has_outline(&self) -> bool {
        !self.outline.is_empty()
    }

    /// Go to the next page.
    /// Let a host application supply its own controls above the page view.
    pub fn hide_header(&mut self) {
        self.header_visible = false;
    }

    /// The one-based current page and total page count.
    pub fn page_position(&self) -> (usize, usize) {
        let total = self.pages.len();
        (if total == 0 { 0 } else { self.current_page_index() + 1 }, total)
    }

    /// The current zoom, rounded to a percentage.
    pub fn zoom_percent(&self) -> i32 {
        (self.zoom * 100.0).round() as i32
    }

    pub fn next_page(&mut self, cx: &mut Context<Self>) {
        self.go_to_page(self.current_page_index() + 1, cx);
    }

    /// Go to the previous page.
    pub fn prev_page(&mut self, cx: &mut Context<Self>) {
        self.go_to_page(self.current_page_index().saturating_sub(1), cx);
    }

    /// On-screen column width at the current zoom.
    fn page_width(&self) -> f32 {
        PAGE_WIDTH * self.zoom
    }

    /// Scrollbar geometry for the current frame, or `None` when the whole document
    /// fits the viewport (no scrollbar needed) or the viewport hasn't been laid out
    /// yet. Shared by `render` (to paint the thumb) and the drag handlers (to map the
    /// pointer back to a scroll offset), so they can't disagree.
    fn scrollbar_metrics(&self) -> Option<ScrollbarMetrics> {
        if self.dims.is_empty() {
            return None;
        }
        let bounds = self.scroll.bounds();
        let viewport_h = f32::from(bounds.size.height);
        if viewport_h < 1.0 {
            return None; // not laid out yet (first frame)
        }
        let page_width = self.page_width();
        // Mirror the page column's layout: `py(PAGE_PAD_Y)` top + bottom, each page's
        // display height, and `PAGE_GAP` between pages.
        let content_h = 2.0 * PAGE_PAD_Y
            + self
                .dims
                .iter()
                .map(|d| display_height(*d, page_width))
                .sum::<f32>()
            + (self.dims.len().saturating_sub(1)) as f32 * PAGE_GAP;
        if content_h <= viewport_h + 1.0 {
            return None; // everything fits — no scrollbar
        }
        let max_scroll = content_h - viewport_h;
        let scroll_y = f32::from(-self.scroll.offset().y).clamp(0.0, max_scroll);
        let track_h = viewport_h;
        // `.max().min()` rather than `.clamp()`: in a viewport shorter than the minimum
        // thumb, `MIN_THUMB_H > track_h` would make `clamp` panic.
        let thumb_h = (viewport_h / content_h * track_h)
            .max(MIN_THUMB_H)
            .min(track_h);
        let thumb_max_travel = (track_h - thumb_h).max(0.0);
        let thumb_top = if max_scroll > 0.0 {
            scroll_y / max_scroll * thumb_max_travel
        } else {
            0.0
        };
        Some(ScrollbarMetrics {
            track_top: f32::from(bounds.origin.y),
            track_h,
            thumb_h,
            thumb_top,
            max_scroll,
            thumb_max_travel,
        })
    }

    /// The page across the middle of the viewport.
    fn current_page_index(&self) -> usize {
        let mid = f32::from(-self.scroll.offset().y + self.scroll.bounds().size.height / 2.0);
        current_page(&self.dims, self.page_width(), mid)
    }

    /// Keep only the pages near the viewport rasterized: render missing / stale
    /// visible pages (at a DPI-, zoom-, and quality-aware scale) and evict the rest.
    /// Called every frame from `render` — cheap (a window calc + slot scan); it only
    /// spawns/evicts when something actually changed. This is what bounds an open
    /// PDF's memory to the on-screen pages instead of the whole document.
    fn ensure_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Free atlas textures retired by an earlier re-render (we have a Window here).
        for arc in std::mem::take(&mut self.pending_drops) {
            cx.drop_image(arc, Some(window));
        }
        if self.dims.is_empty() || self.pdf.is_none() {
            return; // not loaded yet (still reading/parsing)
        }

        // A host quality change invalidates every bitmap (new scale), like a zoom.
        let quality = (self.quality)().clamp(MIN_QUALITY, MAX_QUALITY);
        if (quality - self.last_quality).abs() > 0.01 {
            self.last_quality = quality;
            self.generation = self.generation.wrapping_add(1);
        }

        let page_width = self.page_width();
        let scale_factor = window.scale_factor();
        let scroll_y = f32::from(-self.scroll.offset().y);
        let viewport_h = f32::from(self.scroll.bounds().size.height);
        let (start, end) = keep_window(&self.dims, page_width, scroll_y, viewport_h);
        let generation = self.generation;

        // Extract the text layer (off-thread, cached) for visible pages that need it:
        // pages with highlights, so they can be located + drawn — and, while in
        // highlight mode, *every* visible page, so a drag can select text even on a
        // page that has no highlights yet. Before the early-out below, so an
        // already-rendered page still gets its text extracted.
        #[cfg(feature = "markup")]
        {
            let mut pages: Vec<usize> = self
                .highlights
                .iter()
                .filter(|h| h.region.is_none())
                .map(|h| h.page)
                .filter(|p| (start..=end).contains(p))
                .collect();
            if self.selecting && !self.area_mode {
                pages.extend(start..=end);
            }
            pages.sort_unstable();
            pages.dedup();
            for p in pages {
                self.ensure_page_text(p, cx);
            }
        }

        // Decide what to (re-)render and what to evict. A visible page renders if it
        // has no bitmap or a stale-generation one; it keeps showing the old bitmap
        // meanwhile. An off-window page drops its bitmap.
        let mut to_render: Vec<usize> = Vec::new();
        let mut to_evict: Vec<Arc<RenderImage>> = Vec::new();
        for (i, slot) in self.pages.iter_mut().enumerate() {
            let in_window = i >= start && i <= end;
            if in_window {
                if !slot.loading && (slot.image.is_none() || slot.image_gen != generation) {
                    slot.loading = true;
                    to_render.push(i);
                }
            } else if let Some(arc) = slot.image.take() {
                slot.image_gen = 0;
                to_evict.push(arc);
            }
        }
        for arc in to_evict {
            cx.drop_image(arc, Some(window));
        }
        if to_render.is_empty() {
            return;
        }

        // Render the pages closest to the middle of the window first, so the page
        // you're looking at fills in before its neighbors.
        let center = (start + end) / 2;
        to_render.sort_by_key(|&i| (i as i64 - center as i64).unsigned_abs());

        let pdf = self.pdf.clone().unwrap();
        for i in to_render {
            let pdf = pdf.clone();
            let scale = render_scale(page_width, scale_factor, quality, self.dims[i].0);
            cx.spawn(async move |this, cx| {
                let page = cx
                    .background_executor()
                    .spawn(async move { render_page(&pdf, i, scale).ok() })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    // Store only if still wanted: same generation (scale unchanged)
                    // and still inside the viewport window. Otherwise discard — the
                    // bitmap was never painted, so it holds no atlas texture.
                    let in_window = {
                        let pw = this.page_width();
                        let sy = f32::from(-this.scroll.offset().y);
                        let vh = f32::from(this.scroll.bounds().size.height);
                        let (s, e) = keep_window(&this.dims, pw, sy, vh);
                        i >= s && i <= e
                    };
                    let gen_now = this.generation;
                    let mut retired = None;
                    if let Some(slot) = this.pages.get_mut(i) {
                        slot.loading = false;
                        if gen_now == generation
                            && in_window
                            && let Some(img) = page
                        {
                            retired = slot.image.replace(img);
                            slot.image_gen = generation;
                        }
                    }
                    // The replaced bitmap was painted, so its atlas texture must be
                    // freed — defer to the next `ensure_window` (which has a Window).
                    if let Some(old) = retired {
                        this.pending_drops.push(old);
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// One header control button (clickable, hover-highlighted).
    fn control(
        &self,
        id: &'static str,
        label: impl Into<gpui::SharedString>,
    ) -> gpui::Stateful<gpui::Div> {
        let style = (self.style)();
        div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .min_w(px(20.0))
            .px(px(6.0))
            .py(px(1.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .text_color(style.header_fg)
            .hover(|s| s.bg(style.placeholder_bg))
            .child(label.into())
    }

    /// Build a `.tooltip(..)` closure for a header control. gpui core has the tooltip
    /// *hook* but no tooltip *view* (those live in higher-level UI crates we don't
    /// depend on), so we render a small themed one ([`Tip`]), reading colors through
    /// the same style closure at show time.
    ///
    /// Header tooltips stay hidden while a popover (color row, find bar) is open:
    /// they drop down right where the popovers sit.
    fn tip(
        &self,
        text: impl Into<SharedString>,
    ) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
        self.tip_if(!self.popover_open(), text)
    }

    /// Is a header popover (color row, find bar) open?
    fn popover_open(&self) -> bool {
        #[cfg(feature = "markup")]
        if self.palette_open {
            return true;
        }
        self.find_open()
    }

    /// Is the find bar open? (Always false without the `search` feature.)
    fn find_open(&self) -> bool {
        #[cfg(feature = "search")]
        return self.search_open;
        #[cfg(not(feature = "search"))]
        false
    }

    /// [`Self::tip`] that shows nothing unless `show` holds. gpui's tooltip
    /// hook always wants a view, so a hidden one is an empty [`Tip`].
    fn tip_if(
        &self,
        show: bool,
        text: impl Into<SharedString>,
    ) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
        let style_fn = self.style.clone();
        let text: SharedString = if show {
            platform_keys(&text.into()).into()
        } else {
            SharedString::default()
        };
        move |_window, cx| {
            let s = style_fn();
            let text = text.clone();
            cx.new(move |_| Tip {
                text,
                fg: s.header_fg,
                bg: solid(s.bg),
                border: s.border,
            })
            .into()
        }
    }
}
