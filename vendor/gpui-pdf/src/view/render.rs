//! How the viewer paints: the page stack, the header bar and the overlays.

use super::*;

impl Render for PdfView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A sticky fit mode re-fits when the viewport size changes (window or
        // sidebar resize) — and computes the first real fit once layout exists.
        if self.fit.is_some() {
            let vp = self.scroll.bounds().size;
            let (vw, vh) = (f32::from(vp.width), f32::from(vp.height));
            if (vw - self.fit_viewport.0).abs() > 1.0 || (vh - self.fit_viewport.1).abs() > 1.0 {
                self.apply_fit(cx);
            }
        }
        // Keep only the on-screen pages rasterized for the current scroll position.
        self.ensure_window(window, cx);
        let style = (self.style)();

        if let Some(err) = &self.load_error {
            return load_failed(style, err.clone(), self.on_open_external.clone())
                .into_any_element();
        }
        if self.dims.is_empty() {
            return loading(style).into_any_element();
        }

        let name = self
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let total = self.dims.len();
        let page_width = self.page_width();
        let current = self.current_page_index();

        // Page slots are *direct* children of the scroll container (assembled below), so
        // `ScrollHandle::bounds_for_item(i)` yields page `i`'s real laid-out bounds —
        // which `point_to_page` maps the cursor against, instead of re-summing
        // `display_height`. That sum drifts from gpui's pixel-snapped layout (~0.18px per
        // Letter page → ~2 text rows off by page 150 of a long PDF).
        let slots = self.render_page_slots(cx, style, page_width);

        // Click-to-edit page counter: shows "N / total", or the typed digits while
        // editing (Enter jumps, Esc cancels — handled in `on_key_down`).
        let counter_label = match &self.page_input {
            Some(buf) if !buf.is_empty() => format!("{buf} / {total}"),
            Some(_) => format!("⌷ / {total}"),
            None => format!("{} / {total}", current + 1),
        };
        let editing = self.page_input.is_some();
        let counter = div()
            .id("pdf-page-counter")
            .min_w(px(78.0))
            .flex()
            .items_center()
            .justify_center()
            .px(px(8.0))
            .py(px(1.0))
            .rounded(px(4.0))
            .border_1()
            .border_color(if editing {
                style.header_fg
            } else {
                style.border
            })
            .text_color(style.header_muted)
            .cursor_pointer()
            .hover(|s| s.bg(style.placeholder_bg))
            .child(counter_label)
            .on_click(cx.listener(|this, _, window, cx| {
                this.page_input.get_or_insert_with(String::new);
                window.focus(&this.focus, cx);
                cx.notify();
            }))
            .tooltip(self.tip("Go to page (⌘⌥G)"));

        // The table-of-contents toggle sits at the left, next to the title, since the
        // panel opens on that side. Only shown when the PDF has an outline.
        let toc_toggle = self.has_outline().then(|| {
            let toc_bg = if self.toc_open {
                style.placeholder_bg
            } else {
                Hsla { a: 0.0, ..style.bg }
            };
            self.control("pdf-toc", "≡")
                .bg(toc_bg)
                .on_click(cx.listener(|this, _, _window, cx| this.toggle_toc(cx)))
                .tooltip(self.tip("Table of contents"))
        });

        // Header: [☰] filename · N pages … (spacer) … page nav · zoom.
        let header = div()
            .flex_shrink_0()
            .px(px(16.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(style.border)
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .text_size(gpui::rems(0.75))
            .text_color(style.header_fg)
            .children(toc_toggle)
            .child(format!("📄 {name}"))
            .child(
                div()
                    .text_color(style.header_muted)
                    .child(format!("· {total} pages")),
            )
            .child(div().flex_1())
            .child(
                self.control("pdf-prev", "‹")
                    .on_click(cx.listener(|this, _, _window, cx| this.prev_page(cx)))
                    .tooltip(self.tip("Previous page (PageUp)")),
            )
            .child(counter)
            .child(
                self.control("pdf-next", "›")
                    .on_click(cx.listener(|this, _, _window, cx| this.next_page(cx)))
                    .tooltip(self.tip("Next page (PageDown)")),
            )
            .child(div().w(px(1.0)).h(px(14.0)).mx(px(4.0)).bg(style.border))
            .child(
                self.control("pdf-zoom-out", "−")
                    .on_click(cx.listener(|this, _, _window, cx| this.zoom_out(cx)))
                    .tooltip(self.tip("Zoom out (⌘−)")),
            )
            .child(
                self.control(
                    "pdf-zoom-reset",
                    format!("{}%", (self.zoom * 100.0).round() as i32),
                )
                .on_click(cx.listener(|this, _, _window, cx| this.reset_zoom(cx)))
                .tooltip(self.tip("Reset zoom (⌘0)")),
            )
            .child(
                self.control("pdf-zoom-in", "+")
                    .on_click(cx.listener(|this, _, _window, cx| this.zoom_in(cx)))
                    .tooltip(self.tip(if cfg!(target_os = "macos") {
                        "Zoom in (⌘+)"
                    } else {
                        "Zoom in (Ctrl+=)"
                    })),
            )
            .child(div().w(px(1.0)).h(px(14.0)).mx(px(4.0)).bg(style.border))
            .child({
                let mut c = self
                    .control("pdf-fit-width", "↔")
                    .on_click(cx.listener(|this, _, _window, cx| this.fit_width(cx)))
                    .tooltip(self.tip("Fit width"));
                if self.fit == Some(FitMode::Width) {
                    c = c.bg(style.placeholder_bg);
                }
                c
            })
            .child({
                let mut c = self
                    .control("pdf-fit-page", "⤢")
                    .on_click(cx.listener(|this, _, _window, cx| this.fit_page(cx)))
                    .tooltip(self.tip("Fit page"));
                if self.fit == Some(FitMode::Page) {
                    c = c.bg(style.placeholder_bg);
                }
                c
            });

        // Open popovers (color row, find bar), stacked top to bottom under the
        // header's right end so they never overlap each other.
        #[cfg(feature = "markup")]
        let mut popovers: Vec<gpui::AnyElement> = Vec::new();

        // Highlight-mode toggle + color picker (markup): the pen turns drag-to-select
        // on and pops a palette down; the active color shows as a chip beneath it.
        #[cfg(feature = "markup")]
        let header = {
            let mark_bg = if self.selecting {
                style.placeholder_bg
            } else {
                Hsla { a: 0.0, ..style.bg }
            };
            let active = self.active_color_hsla();
            let pen = div()
                .id("pdf-mark")
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(1.0))
                .min_w(px(20.0))
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .cursor_pointer()
                .text_color(style.header_fg)
                .bg(mark_bg)
                .hover(|s| s.bg(style.placeholder_bg))
                .child("✎")
                .child(div().w(px(12.0)).h(px(2.0)).rounded(px(1.0)).bg(active))
                .on_click(cx.listener(|this, _, _window, cx| this.toggle_select_mode(cx)))
                .tooltip(self.tip("Highlight — pick a color (⌘⇧H)"));
            // The area (box) tool: same pen state + palette, but a drag marks a
            // page region instead of selecting text — for figures and scans.
            let area_bg = if self.selecting && self.area_mode {
                style.placeholder_bg
            } else {
                Hsla { a: 0.0, ..style.bg }
            };
            let area = div()
                .id("pdf-area")
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(1.0))
                .min_w(px(20.0))
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .cursor_pointer()
                .text_color(style.header_fg)
                .bg(area_bg)
                .hover(|s| s.bg(style.placeholder_bg))
                .child("⬚")
                .child(div().w(px(12.0)).h(px(2.0)).rounded(px(1.0)).bg(active))
                .on_click(cx.listener(|this, _, _window, cx| this.toggle_area_mode(cx)))
                .tooltip(self.tip("Area highlight — drag a box over a region"));

            // Color-picker row, joining the popover stack below the header.
            if self.palette_open && !self.palette.is_empty() {
                let mut row = div()
                    .flex()
                    .flex_row()
                    .gap_1()
                    .p(px(5.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(style.border)
                    .bg(solid(style.bg));
                for (i, (name, color)) in self.palette.iter().enumerate() {
                    let selected = i == self.active_color;
                    let color = *color;
                    row = row.child(
                        div()
                            .id(SharedString::from(format!("pdf-swatch-{i}")))
                            .w(px(16.0))
                            .h(px(16.0))
                            .rounded(px(8.0))
                            .bg(color)
                            .border_2()
                            .border_color(if selected {
                                style.header_fg
                            } else {
                                Hsla { a: 0.0, ..style.bg }
                            })
                            .cursor_pointer()
                            // Swatch names drop below the row, onto the find bar
                            // when that's open too.
                            .tooltip(self.tip_if(!self.find_open(), name.clone()))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.active_color = i;
                                this.selecting = true;
                                this.palette_open = false;
                                cx.notify();
                            })),
                    );
                }
                popovers.push(row.into_any_element());
            }

            header.child(div().flex().flex_row().gap(px(2.0)).child(pen).child(area))
        };

        // Find toggle (search): a magnifier that opens the find bar.
        #[cfg(feature = "search")]
        let header = {
            let bg = if self.search_open {
                style.placeholder_bg
            } else {
                Hsla { a: 0.0, ..style.bg }
            };
            header.child(
                self.control("pdf-find", "🔍")
                    .bg(bg)
                    .on_click(cx.listener(|this, _, _window, cx| this.toggle_search(cx)))
                    .tooltip(self.tip("Find (⌘F)")),
            )
        };

        let root = div()
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(style.bg)
            // Click the viewer to focus it (so keyboard shortcuts work); a mouse-down
            // on a page also starts a drag selection — a highlight in highlight
            // mode, else text to copy.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _ev: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    #[cfg(feature = "markup")]
                    {
                        this.text_sel = None;
                        if let Some((pg, n)) = this.point_to_page(_ev.position) {
                            this.ensure_page_text(pg, cx);
                            this.sel_drag = Some((pg, n, n));
                        }
                        cx.notify();
                    }
                }),
            )
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _window, cx| {
                let key = ev.keystroke.key.as_str();
                // Page-number entry mode swallows keys until Enter/Esc.
                if this.page_input.is_some() {
                    match key {
                        "escape" => {
                            this.page_input = None;
                            cx.notify();
                        }
                        "enter" => {
                            let n = this
                                .page_input
                                .as_deref()
                                .and_then(|s| s.trim().parse::<usize>().ok());
                            this.page_input = None;
                            if let Some(n) = n
                                && !this.dims.is_empty()
                            {
                                this.go_to_page(n.saturating_sub(1).min(this.dims.len() - 1), cx);
                            }
                            cx.notify();
                        }
                        "backspace" => {
                            if let Some(b) = this.page_input.as_mut() {
                                b.pop();
                            }
                            cx.notify();
                        }
                        k if k.len() == 1 && k.chars().all(|c| c.is_ascii_digit()) => {
                            if let Some(b) = this.page_input.as_mut()
                                && b.len() < 7
                            {
                                b.push_str(k);
                            }
                            cx.notify();
                        }
                        _ => {}
                    }
                    return;
                }
                let secondary = ev.keystroke.modifiers.secondary(cx);
                // ⌘⌥G: jump to a page (focus the page-number field to type into).
                if secondary && ev.keystroke.modifiers.alt && key == "g" {
                    this.page_input.get_or_insert_with(String::new);
                    cx.notify();
                    return;
                }
                #[cfg(feature = "search")]
                {
                    // ⌘F toggles the find bar; ⌘G / ⌘⇧G step matches (bar open or not).
                    if secondary && key == "f" {
                        this.toggle_search(cx);
                        return;
                    }
                    if secondary && key == "g" {
                        if ev.keystroke.modifiers.shift {
                            this.prev_match(cx);
                        } else {
                            this.next_match(cx);
                        }
                        return;
                    }
                    // While the bar is open, type to edit the query and Enter/⇧Enter to
                    // step matches. Keys we don't consume (arrows, PageUp/Down…) fall
                    // through, so the page still scrolls with the bar open.
                    if this.search_open {
                        match key {
                            "escape" => {
                                this.close_search(cx);
                                return;
                            }
                            "enter" => {
                                if ev.keystroke.modifiers.shift {
                                    this.prev_match(cx);
                                } else {
                                    this.next_match(cx);
                                }
                                return;
                            }
                            "backspace" => {
                                this.search_query.pop();
                                this.on_search_query_changed(cx);
                                return;
                            }
                            _ => {
                                if let Some(ch) =
                                    ev.keystroke.key_char.as_ref().filter(|s| {
                                        !s.is_empty() && !s.chars().any(char::is_control)
                                    })
                                {
                                    this.search_query.push_str(ch);
                                    this.on_search_query_changed(cx);
                                    return;
                                }
                            }
                        }
                    }
                }
                // ⌘⇧H: toggle highlight mode.
                #[cfg(feature = "markup")]
                if secondary && ev.keystroke.modifiers.shift && key == "h" {
                    this.toggle_select_mode(cx);
                    return;
                }
                // ⌘C: copy the selected text.
                #[cfg(feature = "markup")]
                if secondary
                    && key == "c"
                    && let Some((pg, a, b)) = this.text_sel
                    && let Some(TextSlot::Ready(pt)) = this.page_text.get(&pg)
                    && let Some(text) = pt.selected_text(a, b)
                {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                    return;
                }
                match key {
                    "pagedown" => this.next_page(cx),
                    "pageup" => this.prev_page(cx),
                    "home" => this.go_to_page(0, cx),
                    "end" => {
                        let last = this.dims.len().saturating_sub(1);
                        this.go_to_page(last, cx);
                    }
                    "=" | "+" if secondary => this.zoom_in(cx),
                    "-" if secondary => this.zoom_out(cx),
                    "0" if secondary => this.reset_zoom(cx),
                    _ => {}
                }
            }));

        // Highlight-mode drag handlers (markup): update the selection on move, and on
        // release resolve it to a quote and hand it to the host to store.
        #[cfg(feature = "markup")]
        let root = root
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _window, cx| {
                let Some((pg, start, _)) = this.sel_drag else {
                    return;
                };
                if let Some((p, n)) = this.point_to_page(ev.position)
                    && p == pg
                {
                    this.sel_drag = Some((pg, start, n));
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _ev, window, cx| {
                    let Some((pg, a, b)) = this.sel_drag.take() else {
                        return;
                    };
                    // Require a real drag: a bare click (or tiny jitter) must not create a
                    // highlight. Threshold is in normalized page coords (~a few pixels).
                    const MIN_DRAG: f32 = 0.005;
                    if (a.x - b.x).abs() < MIN_DRAG && (a.y - b.y).abs() < MIN_DRAG {
                        cx.notify();
                        return;
                    }
                    // Outside highlight mode the drag just selects text to copy.
                    if !this.selecting {
                        this.text_sel = Some((pg, a, b));
                        cx.notify();
                        return;
                    }
                    if this.area_mode {
                        if let Some(cb) = this.on_create_area.clone() {
                            let color = this.active_color_name();
                            cb(pg, norm_rect_between(a, b), color, window, cx);
                        }
                        cx.notify();
                        return;
                    }
                    let sel = match this.page_text.get(&pg) {
                        Some(TextSlot::Ready(pt)) => pt.select(a, b),
                        _ => None,
                    };
                    if let Some(sel) = sel
                        && let Some(cb) = this.on_create.clone()
                    {
                        let color = this.active_color_name();
                        cb(pg, sel.quote, sel.occurrence, color, window, cx);
                    }
                    cx.notify();
                }),
            );

        // Find bar (search): a floating bar with the query, match count, and
        // prev/next/close, last in the popover stack.
        #[cfg(feature = "search")]
        if self.search_open {
            let count = if self.search_query.trim().is_empty() {
                // Empty query: the field already shows the "Find…" placeholder, so the
                // count reads "0 / 0" rather than repeating it.
                "0 / 0".to_string()
            } else if self
                .page_text
                .values()
                .any(|s| matches!(s, TextSlot::Loading))
            {
                "searching…".to_string()
            } else if self.matches.is_empty() {
                "no results".to_string()
            } else {
                format!(
                    "{} / {}",
                    self.current_match.map_or(0, |i| i + 1),
                    self.matches.len()
                )
            };
            let has_query = !self.search_query.is_empty();
            // Query field with a caret. It's static: a blinking caret would need either a
            // focused text widget or a per-frame animation that re-renders the whole
            // viewer; the viewer captures keystrokes directly instead.
            let field = div()
                .min_w(px(120.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(1.0));
            let caret = || {
                div()
                    .w(px(1.5))
                    .h(px(13.0))
                    .rounded(px(1.0))
                    .bg(style.header_fg)
            };
            let field = if has_query {
                field
                    .text_color(style.header_fg)
                    .child(SharedString::from(self.search_query.clone()))
                    .child(caret())
            } else {
                field
                    .child(caret())
                    .child(div().text_color(style.header_muted).child("Find…"))
            };
            popovers.push(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(style.border)
                    .bg(solid(style.bg))
                    .text_size(gpui::rems(0.75))
                    .child(field)
                    .child(div().text_color(style.header_muted).child(count))
                    .child(
                        self.control("pdf-find-prev", "‹")
                            .on_click(cx.listener(|this, _, _w, cx| this.prev_match(cx)))
                            .tooltip(self.tip_if(true, "Previous match (⇧⏎ / ⌘⇧G)")),
                    )
                    .child(
                        self.control("pdf-find-next", "›")
                            .on_click(cx.listener(|this, _, _w, cx| this.next_match(cx)))
                            .tooltip(self.tip_if(true, "Next match (⏎ / ⌘G)")),
                    )
                    .child(
                        self.control("pdf-find-close", "✕")
                            .on_click(cx.listener(|this, _, _w, cx| this.close_search(cx)))
                            .tooltip(self.tip_if(true, "Close (Esc)")),
                    )
                    .into_any_element(),
            );
        }

        // The popover stack, deferred so it paints over the page area below the
        // header.
        #[cfg(feature = "markup")]
        let root = if popovers.is_empty() {
            root
        } else {
            root.child(deferred(
                div()
                    .absolute()
                    .top(px(44.0))
                    .right(px(12.0))
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(px(4.0))
                    .children(popovers),
            ))
        };

        // Custom overlay scrollbar: a draggable thumb floating over the viewport's
        // right edge. `None` when the whole document fits (or before first layout), so
        // it only appears when there's something to scroll. The track is transparent
        // and event-transparent (no id/handlers) — only the thumb is grabbable.
        let scrollbar = self.scrollbar_metrics().map(|m| {
            let thumb_bg = Hsla {
                a: 0.45,
                ..style.header_muted
            };
            let thumb_hover = Hsla {
                a: 0.75,
                ..style.header_muted
            };
            div()
                .absolute()
                .top_0()
                .right_0()
                .w(px(SCROLLBAR_W))
                .h(px(m.track_h))
                .child(
                    div()
                        .id("pdf-scrollbar-thumb")
                        .absolute()
                        .top(px(m.thumb_top))
                        .right(px(2.0))
                        .w(px(SCROLLBAR_W - 4.0))
                        .h(px(m.thumb_h))
                        .rounded(px((SCROLLBAR_W - 4.0) / 2.0))
                        .bg(thumb_bg)
                        .hover(|h| h.bg(thumb_hover))
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                                // Remember where on the thumb we grabbed so it tracks the
                                // cursor without jumping; stop propagation so the viewer's
                                // root mouse-down doesn't also start a highlight selection.
                                if let Some(m) = this.scrollbar_metrics() {
                                    window.focus(&this.focus, cx);
                                    this.scrollbar_drag =
                                        Some(f32::from(ev.position.y) - m.track_top - m.thumb_top);
                                }
                                cx.stop_propagation();
                            }),
                        )
                        // `on_drag` + `on_drag_move` (not a bounds-gated root
                        // `on_mouse_move`) so the thumb keeps following the cursor even
                        // when it leaves the element — or the window — mid-drag.
                        .on_drag(ScrollbarDrag, |_, _, _, cx| {
                            cx.stop_propagation();
                            cx.new(|_| ScrollbarDrag)
                        })
                        .on_drag_move(cx.listener(
                            |this, e: &gpui::DragMoveEvent<ScrollbarDrag>, _window, cx| {
                                let Some(grab) = this.scrollbar_drag else {
                                    return;
                                };
                                let Some(m) = this.scrollbar_metrics() else {
                                    return;
                                };
                                if m.thumb_max_travel <= 0.0 {
                                    return;
                                }
                                let pointer = f32::from(e.event.position.y);
                                let thumb_top =
                                    (pointer - m.track_top - grab).clamp(0.0, m.thumb_max_travel);
                                let scroll_y = thumb_top / m.thumb_max_travel * m.max_scroll;
                                this.scroll.set_offset(point(px(0.0), px(-scroll_y)));
                                cx.notify();
                            },
                        )),
                )
        });

        // "Scroll to top": a floating button over the page area, shown once scrolled
        // down past half a viewport. Jumps to the document top (also bound to Home).
        let scroll_top_btn = {
            let viewport_h = f32::from(self.scroll.bounds().size.height);
            let scroll_y = f32::from(-self.scroll.offset().y).max(0.0);
            (viewport_h > 1.0 && scroll_y > viewport_h * 0.5).then(|| {
                div()
                    .id("pdf-scroll-top")
                    .absolute()
                    .bottom(px(16.0))
                    .right(px(SCROLLBAR_W + 10.0))
                    .size(px(34.0))
                    .rounded(px(17.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(gpui::rems(1.))
                    .bg(solid(style.bg))
                    .text_color(style.header_fg)
                    .border_1()
                    .border_color(style.border)
                    .shadow_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(style.placeholder_bg))
                    .child("↑")
                    .tooltip(self.tip("Scroll to top (Home)"))
                    .on_click(cx.listener(|this, _, _window, cx| this.go_to_page(0, cx)))
            })
        };

        // Table-of-contents panel: a scrollable, indented outline; click an entry to
        // jump to its page. Built only when toggled open + the PDF has an outline.
        let toc_panel = (self.toc_open && self.has_outline()).then(|| {
            let mut col = div()
                .id("pdf-toc")
                .flex_shrink_0()
                .w(px(280.0))
                .h_full()
                .overflow_y_scroll()
                .border_r_1()
                .border_color(style.border)
                .bg(style.bg)
                .py(px(6.0));
            for (i, item) in self.outline.iter().enumerate() {
                let page = item.page;
                let muted = page.is_none();
                let mut row = div()
                    .id(SharedString::from(format!("pdf-toc-{i}")))
                    .pl(px(10.0 + item.level as f32 * 14.0))
                    .pr(px(10.0))
                    .py(px(3.0))
                    .text_size(gpui::rems(0.75))
                    .text_color(if muted {
                        style.header_muted
                    } else {
                        style.header_fg
                    })
                    .child(item.title.clone());
                // Resolvable entries are clickable (jump to the page); unresolved ones
                // (named destinations) are shown muted and inert.
                if !muted {
                    row = row
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .hover(|h| h.bg(style.placeholder_bg))
                        .on_click(cx.listener(move |this, _, _window, cx| {
                            if let Some(p) = page {
                                this.go_to_page(p, cx);
                            }
                        }));
                }
                col = col.child(row);
            }
            col
        });

        root.children(self.header_visible.then_some(header))
            .child(
                // Content row: the optional TOC panel beside the scrollable page column.
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .children(toc_panel)
                    .child(
                        // A relative wrapper so the scrollbar can float over the scroll
                        // area's right edge without taking layout space (overlay scrollbar).
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .id("pdf-scroll")
                                    .size_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.scroll)
                                    // The page column lives directly on the scroll element
                                    // (not nested) so each page is a tracked scroll item —
                                    // `point_to_page` reads real bounds via `bounds_for_item`.
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap(px(PAGE_GAP))
                                    .py(px(PAGE_PAD_Y))
                                    // Scrolling doesn't re-run render on its own; notify so
                                    // the next frame re-runs `ensure_window` + page counter.
                                    .on_scroll(cx.listener(|_this, _ev, _window, cx| {
                                        cx.notify();
                                    }))
                                    .children(slots),
                            )
                            .children(scrollbar)
                            .children(scroll_top_btn),
                    ),
            )
            .into_any_element()
    }
}

impl PdfView {
    /// One sized slot per page: the bitmap (or a placeholder), then the link,
    /// highlight and form-field overlays that make the page interactive.
    fn render_page_slots(
        &mut self,
        cx: &mut Context<Self>,
        style: PdfStyle,
        page_width: f32,
    ) -> Vec<gpui::AnyElement> {
        let mut slots: Vec<gpui::AnyElement> = Vec::with_capacity(self.dims.len());
        for (i, dim) in self.dims.iter().enumerate() {
            let disp_h = display_height(*dim, page_width);
            let slot = div()
                .relative()
                // The scroll container is now a flex column, so pages must NOT shrink to
                // fit the viewport — keep their full height and let the column overflow.
                .flex_shrink_0()
                .w(px(page_width))
                .h(px(disp_h))
                .rounded(px(2.0))
                .border_1()
                .border_color(style.border)
                .overflow_hidden();
            let slot = match self.pages.get(i).and_then(|s| s.image.as_ref()) {
                Some(image) => slot.child(img(image.clone()).w(px(page_width)).h(px(disp_h))),
                // No bitmap yet: a sized placeholder so layout is stable; it fills in
                // once rasterized.
                None => slot
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(style.placeholder_bg)
                    .child(
                        div()
                            .text_color(style.placeholder_fg)
                            .child(format!("Page {}", i + 1)),
                    ),
            };
            // Markup: overlay a translucent, clickable box on each line of every
            // located quote on this page.
            #[cfg(feature = "markup")]
            let slot = {
                let mut slot = slot;
                // Brighten + outline the page's highlights briefly after a jump from
                // a note, so the clicked one is easy to spot.
                let flashing = self.flash == Some(i);
                for h in self.highlights.iter().filter(|h| h.page == i) {
                    let fill = Hsla {
                        a: if flashing { 0.6 } else { 0.35 },
                        ..h.color
                    };
                    // An area highlight is its stored rect; a quote highlight is
                    // one rect per located line (needs the page's text layer).
                    let rects: Vec<NormRect> = match h.region {
                        Some(r) => vec![r],
                        None => match self.page_text.get(&i) {
                            Some(TextSlot::Ready(pt)) => pt.locate(&h.quote, h.occurrence),
                            _ => Vec::new(),
                        },
                    };
                    for (ri, r) in rects.into_iter().enumerate() {
                        let id = h.id;
                        let mut hl = div()
                            .id(gpui::SharedString::from(format!(
                                "pdf-hl-{i}-{}-{ri}",
                                h.id
                            )))
                            .absolute()
                            .left(px(r.x * page_width))
                            .top(px(r.y * disp_h))
                            .w(px(r.w * page_width))
                            .h(px(r.h * disp_h))
                            .rounded(px(1.0))
                            .bg(fill)
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(cb) = this.on_highlight.clone() {
                                    cb(id, window, cx);
                                }
                            }));
                        if flashing {
                            hl = hl.border_1().border_color(Hsla { a: 0.95, ..h.color });
                        }
                        slot = slot.child(hl);
                    }
                }
                // Live drag feedback: the raw box in area mode, the text
                // selection's line rects otherwise (also a finished copy selection).
                if let Some((pg, a, b)) = self.sel_drag.or(self.text_sel)
                    && pg == i
                {
                    let rects: Vec<NormRect> = if self.selecting && self.area_mode {
                        vec![norm_rect_between(a, b)]
                    } else if let Some(TextSlot::Ready(pt)) = self.page_text.get(&i)
                        && let Some(sel) = pt.select(a, b)
                    {
                        sel.rects
                    } else {
                        Vec::new()
                    };
                    for r in rects {
                        slot = slot.child(
                            div()
                                .absolute()
                                .left(px(r.x * page_width))
                                .top(px(r.y * disp_h))
                                .w(px(r.w * page_width))
                                .h(px(r.h * disp_h))
                                .rounded(px(1.0))
                                .bg(hsla(0.58, 0.9, 0.55, 0.3)),
                        );
                    }
                }
                // Find-in-PDF: box every match on this page; emphasize the focused one.
                #[cfg(feature = "search")]
                for (mi, m) in self.matches.iter().enumerate() {
                    if m.page != i {
                        continue;
                    }
                    let current = self.current_match == Some(mi);
                    let fill = hsla(0.09, 0.95, 0.5, if current { 0.55 } else { 0.3 });
                    for r in &m.rects {
                        let mut b = div()
                            .absolute()
                            .left(px(r.x * page_width))
                            .top(px(r.y * disp_h))
                            .w(px(r.w * page_width))
                            .h(px(r.h * disp_h))
                            .rounded(px(1.0))
                            .bg(fill);
                        if current {
                            b = b.border_1().border_color(hsla(0.09, 0.95, 0.4, 0.95));
                        }
                        slot = slot.child(b);
                    }
                }
                slot
            };
            // Clickable link annotations: transparent overlays that navigate on click
            // (internal page jump or external URL), with a faint hover so they read as
            // links. Coordinates are normalized to the page, like highlights.
            let mut slot = slot;
            if let Some(links) = self.links.get(i) {
                for (li, link) in links.iter().enumerate() {
                    let target = link.target.clone();
                    slot = slot.child(
                        div()
                            .id(SharedString::from(format!("pdf-link-{i}-{li}")))
                            .absolute()
                            .left(px(link.x * page_width))
                            .top(px(link.y * disp_h))
                            .w(px(link.w * page_width))
                            .h(px(link.h * disp_h))
                            .rounded(px(2.0))
                            .cursor_pointer()
                            .hover(|h| h.bg(hsla(0.58, 0.9, 0.55, 0.12)))
                            .on_click(cx.listener(move |this, _, _window, cx| match &target {
                                LinkTarget::Page(p) => this.go_to_page(*p, cx),
                                LinkTarget::Uri(u) => cx.open_url(u),
                            })),
                    );
                }
            }
            // Form-field widgets (forms): transparent click targets like links,
            // with a faint hover so a fillable field reads as interactive. A
            // click emits FieldClicked with the widget's live window bounds —
            // the host toggles/seats an input and writes via set_form_value.
            #[cfg(feature = "forms")]
            {
                let (pw_pt, ph_pt) = self.dims[i];
                for (fi, field) in self.form_fields.iter().enumerate() {
                    if field.page != i || pw_pt <= 0.0 || ph_pt <= 0.0 {
                        continue;
                    }
                    let (x0, y0, x1, y1) = field.rect;
                    let (nx, ny) = (x0 / pw_pt, 1.0 - y1 / ph_pt);
                    let (nw, nh) = ((x1 - x0) / pw_pt, (y1 - y0) / ph_pt);
                    let f = field.clone();
                    slot = slot.child(
                        div()
                            .id(SharedString::from(format!("pdf-field-{i}-{fi}")))
                            .absolute()
                            .left(px(nx * page_width))
                            .top(px(ny * disp_h))
                            .w(px(nw * page_width))
                            .h(px(nh * disp_h))
                            .rounded(px(2.0))
                            .cursor_pointer()
                            .hover(|h| h.bg(hsla(0.25, 0.8, 0.5, 0.12)))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                if let Some(bounds) =
                                    this.field_screen_bounds(f.page, (nx, ny, nw, nh))
                                {
                                    cx.emit(PdfEvent::FieldClicked {
                                        field: f.clone(),
                                        bounds,
                                    });
                                }
                            })),
                    );
                }
            }
            slots.push(slot.into_any_element());
        }
        slots
    }
}

