//! Rendered document modes. A single source block can be edited in place while the rest stays rendered.
use super::visual_edit::{changed_range, Projection};
use super::*;
use gpui_kit::base::text::{
    editor_host::{parse_markdown, BlockNode},
    MarkdownExtensions, RangeHighlight, TextView, TextViewState,
};
use gpui_kit::base::{
    input::{Editor as BareEditor, InputEditorStyle, WrappingIndent},
    ElementExt as _,
};
use gpui_kit::component::input::{
    EditorState, InputEdit, InputEditsEvent, TextDecoration, TextDecorationCollection,
};
use std::ops::Range;

struct BlockEdit {
    input: Entity<EditorState>,
    path: String,
    source: SharedString,
    range: Range<usize>,
    prefix: &'static str,
    visual: Option<Projection>,
    decorations: TextDecorationCollection,
    _changes: Subscription,
    _selection: Subscription,
}

pub(super) struct DocumentView {
    state: Entity<WorkspaceState>,
    source_editor: Entity<EditorPanel>,
    platform: Arc<dyn Platform>,
    mode: ViewMode,
    active: Option<BlockEdit>,
    parsed_source: SharedString,
    parsed_path: Option<String>,
    rendered: Vec<(Entity<TextViewState>, Arc<preview::RenderSource>)>,
    blocks: Vec<Range<usize>>,
    references: String,
    zoom: f32,
    page_width: Option<Pixels>,
    scroll: ScrollHandle,
    find_target: Option<(String, Range<usize>)>,
    find_highlight: Option<Entity<TextViewState>>,
}

impl DocumentView {
    pub fn new(
        state: Entity<WorkspaceState>,
        source_editor: Entity<EditorPanel>,
        platform: Arc<dyn Platform>,
    ) -> Self {
        Self {
            state,
            source_editor,
            platform,
            mode: ViewMode::Live,
            active: None,
            parsed_source: "".into(),
            parsed_path: None,
            rendered: Vec::new(),
            blocks: Vec::new(),
            references: String::new(),
            zoom: 1.0,
            page_width: None,
            scroll: ScrollHandle::new(),
            find_target: None,
            find_highlight: None,
        }
    }

    pub fn set_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        self.active = None;
        self.mode = mode;
        cx.notify();
    }

    pub fn set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        self.zoom = zoom;
        cx.notify();
    }

    pub fn input(&self, cx: &App) -> Option<Entity<EditorState>> {
        let edit = self.active.as_ref()?;
        let state = self.state.read(cx);
        (state.active() == Some(edit.path.as_str()) && state.text() == edit.source.as_ref())
            .then(|| edit.input.clone())
    }

    pub fn is_visual_edit(&self, cx: &App) -> bool {
        self.input(cx).is_some()
            && self
                .active
                .as_ref()
                .is_some_and(|edit| edit.visual.is_some())
    }

    fn begin_edit(
        &mut self,
        range: Range<usize>,
        append: bool,
        click: Option<(Point<Pixels>, Pixels)>,
        activate_structured: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.state.read(cx);
        let Some(path) = state.active().map(str::to_owned) else {
            return;
        };
        let source: SharedString = state.text().to_owned().into();
        let Some(value) = source.get(range.clone()) else {
            return;
        };
        let prefix = if !append || source.trim().is_empty() || source.ends_with("\n\n") {
            ""
        } else if source.ends_with('\n') {
            "\n"
        } else {
            "\n\n"
        };
        let projected = Projection::new(value, &self.references);
        let preview = self.mode == ViewMode::Preview;
        if preview {
            if !append && !projected.is_editable() {
                return;
            }
        } else if !append && !activate_structured && !projected.is_inline_prose() {
            // Let clicks on task boxes and other interactive blocks do their job.
            return;
        }

        let editable = if preview {
            projected.text.as_str()
        } else {
            value
        };
        let cursor = click.map_or(editable.len(), |(position, width)| {
            if preview || projected.is_inline_prose() {
                let layout = InlineLayout::new(
                    Some(&projected),
                    self.zoom,
                    &projected.text,
                    window,
                    cx,
                    width,
                );
                let offset = layout.closest_offset(position);
                if preview {
                    offset
                } else {
                    projected
                        .source_selection(value, offset..offset)
                        .map_or(value.len(), |range| range.start)
                }
            } else {
                InlineLayout::new(None, self.zoom, value, window, cx, width)
                    .closest_offset(position)
            }
        });
        let input = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .default_value(editable)
                .soft_wrap(true)
                .wrapping_indent(WrappingIndent::None)
                .scroll_beyond_last_line(Some(0));
            editor
                .set_scrollbar_renderer(Some(std::rc::Rc::new(|_, _, _| div().into_any_element())));
            editor
        });
        let selection = cx.observe(&input, |_, _, cx| cx.notify());
        let visual = preview.then_some(projected);
        let decorations = input.update(cx, |input, cx| {
            let theme = Theme::global(cx);
            input.set_editor_style(InputEditorStyle {
                foreground: theme.foreground,
                selection: theme.selection,
                caret: theme.caret,
                ..Default::default()
            });
            input.set_selected_range(cursor..cursor, cx);
            input.create_decorations_collection(Vec::new(), cx)
        });
        if let Some(visual) = &visual {
            set_decorations(&decorations, visual, cx);
        }
        let handle = window.window_handle();
        let owner = cx.entity().downgrade();
        let changes = cx.subscribe(&input, move |_, input, event: &InputEditsEvent, cx| {
            let owner = owner.clone();
            let change = match event.edits() {
                [(edit, _)] => Some(*edit),
                _ => None,
            };
            after_window_action(cx, handle, move |window, cx| {
                if let Some(owner) = owner.upgrade() {
                    owner.update(cx, |view, cx| {
                        view.apply_input_edit(&input, change, window, cx)
                    });
                }
            });
        });
        input.read(cx).focus_handle(cx).focus(window, cx);
        self.active = Some(BlockEdit {
            input,
            path,
            source,
            range,
            prefix,
            visual,
            decorations,
            _changes: changes,
            _selection: selection,
        });
        cx.notify();
    }

    pub fn apply_edit(
        &mut self,
        input: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_input_edit(input, None, window, cx);
    }

    fn apply_input_edit(
        &mut self,
        input: &Entity<EditorState>,
        change: Option<InputEdit>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = self.active.as_mut().filter(|edit| &edit.input == input) else {
            return;
        };
        let state = self.state.read(cx);
        if state.active() != Some(edit.path.as_str()) || state.text() != edit.source.as_ref() {
            return;
        }
        let value = input.read(cx).value();
        let original = &edit.source[edit.range.clone()];
        let markdown = if let Some(visual) = &edit.visual {
            if visual.text == value.as_ref() {
                return;
            }
            let Some(markdown) = visual.replace(original, &value, change) else {
                input.update(cx, |input, cx| {
                    input.set_value(visual.text.as_str(), window, cx)
                });
                return;
            };
            markdown
        } else if original != value.as_ref() {
            value.to_string()
        } else {
            return;
        };
        let replacement = format!("{}{markdown}", edit.prefix);
        let text = replace_source(
            &self.state,
            &self.source_editor,
            &edit.path,
            &edit.source,
            edit.range.clone(),
            &replacement,
            window,
            cx,
        );
        if let Some(text) = text {
            edit.range.start += edit.prefix.len();
            edit.range.end = edit.range.start + markdown.len();
            edit.prefix = "";
            edit.source = text;
            if edit.visual.is_some() {
                let selection = input.read(cx).selected_range();
                let visual = Projection::new(&markdown, &self.references);
                if visual.text != value.as_ref() {
                    set_visual_input(input, &visual.text, selection, window, cx);
                }
                set_decorations(&edit.decorations, &visual, cx);
                edit.visual = Some(visual);
            }
            cx.notify();
        }
    }

    pub fn visual_selection(&self, cx: &App) -> Option<Range<usize>> {
        let state = self.state.read(cx);
        if let Some(input) = self.input(cx) {
            let edit = self.active.as_ref()?;
            let visual = edit.visual.as_ref()?;
            let selection = visual.source_selection(
                &edit.source[edit.range.clone()],
                input.read(cx).selected_range(),
            )?;
            return Some(edit.range.start + selection.start..edit.range.start + selection.end);
        }
        if !matches!(self.mode, ViewMode::Preview | ViewMode::Live)
            || self.parsed_path.as_deref() != state.active()
            || self.parsed_source.as_ref() != state.text()
        {
            return None;
        }
        self.blocks
            .iter()
            .zip(&self.rendered)
            .filter_map(|(block, (rendered, mapping))| {
                let selection = mapping.original(rendered.read(cx).selected_source_range()?);
                let end = selection.end.min(block.len());
                (selection.start < end).then_some(block.start + selection.start..block.start + end)
            })
            .reduce(|left, right| left.start.min(right.start)..left.end.max(right.end))
    }

    /// The formatting tools operate on the source editor, then refresh this visual projection.
    pub fn source_command(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.active.as_mut().filter(|edit| edit.visual.is_some()) else {
            return;
        };
        if edit.source.as_ref() == text {
            return;
        }
        let (old, new) = changed_range(&edit.source, text);
        if old.start < edit.range.start || old.end > edit.range.end {
            self.active = None;
            cx.notify();
            return;
        }
        let selection = edit.input.read(cx).selected_range();
        edit.range.end = edit.range.end - old.len() + new.len();
        edit.source = text.to_owned().into();
        let visual = Projection::new(&text[edit.range.clone()], &self.references);
        if edit.input.read(cx).value().as_ref() != visual.text {
            set_visual_input(&edit.input, &visual.text, selection, window, cx);
        }
        set_decorations(&edit.decorations, &visual, cx);
        edit.visual = Some(visual);
        cx.notify();
    }

    pub fn edit_line(&mut self, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.state.read(cx);
        let offset = state
            .text()
            .split_inclusive('\n')
            .take(line)
            .map(str::len)
            .sum::<usize>();
        let range = self
            .blocks
            .iter()
            .find(|range| range.end >= offset)
            .cloned();
        if let Some(range) = range {
            self.begin_edit(range, false, None, true, window, cx);
        }
    }

    pub fn clear_find(&mut self, cx: &mut Context<Self>) {
        self.find_target = None;
        if let Some(text) = self.find_highlight.take() {
            text.update(cx, |text, cx| text.clear_range_highlights(cx));
        }
        cx.notify();
    }

    pub fn reveal_find(&mut self, path: String, range: Range<usize>, cx: &mut Context<Self>) {
        self.clear_find(cx);
        self.active = None;
        self.find_target = Some((path, range));
    }

    pub fn finish_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(edit) = &self.active {
            self.apply_edit(&edit.input.clone(), window, cx);
        }
        self.active = None;
        cx.notify();
    }

    fn render_editor(
        &self,
        edit: &BlockEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let input = edit.input.read(cx);
        let text = input.value();
        // GPUI 0.10 reserves a six-pixel code-editor gutter even with line
        // numbers and folding disabled. Use the measured gutter after layout.
        let gutter = input.text_origin_offset().unwrap_or(px(6.));
        let visual = edit.visual.as_ref();
        let paper = self.mode == ViewMode::Preview;
        let width = self.page_width.unwrap_or_else(|| {
            window
                .viewport_size()
                .width
                .min(px(if paper { 840. } else { 930. } * self.zoom))
        });
        let layout = InlineLayout::new(
            visual,
            self.zoom,
            &text,
            window,
            cx,
            (width - px(if paper { 128. } else { 60. })).max(px(24.)),
        );
        let height = layout.height() + px(2.);
        div()
            .id("active-document-block")
            .relative()
            .w_full()
            .h(height)
            .font_family("Georgia")
            .text_size(layout.size)
            .line_height(relative(1.5))
            .when(
                visual.is_some_and(|visual| visual.heading.is_some()),
                |editor| editor.font_weight(FontWeight::BOLD),
            )
            .key_context("DocumentBlock")
            .on_action(
                cx.listener(|this, _: &FinishBlock, window, cx| this.finish_edit(window, cx)),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(-gutter)
                    .right_0()
                    .child(BareEditor::new(&edit.input)),
            )
            .into_any_element()
    }

    fn render_block(
        &self,
        index: usize,
        range: Range<usize>,
        source: &SharedString,
        path: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = self.state.clone();
        let task_state = self.state.clone();
        let editor = self.source_editor.clone();
        let expected = source.clone();
        let task_path = path.to_owned();
        let offset = range.start;
        let (rendered, mapping) = &self.rendered[index];
        let mapping = mapping.clone();
        let scroll = self.scroll.clone();
        let markdown = TextView::new(rendered)
            .inline_code_style(preview::inline_code_style(cx))
            .markdown_extensions(preview::extensions(state.clone(), self.platform.clone()))
            .selectable(true)
            .on_reveal(move |bounds, window, _| {
                let viewport = scroll.bounds();
                if bounds.top() < viewport.top() || bounds.bottom() > viewport.bottom() {
                    let mut offset = scroll.offset();
                    offset.y += viewport.top() + viewport.size.height * 0.35 - bounds.top();
                    offset.y = offset.y.min(px(0.));
                    scroll.set_offset(offset);
                    window.refresh();
                }
            })
            .on_link_click(move |url, _, _, cx| {
                state.update(cx, |state, cx| state.open_link(url, cx));
            })
            .on_task_toggle(move |event, window, cx| {
                let marker = mapping.original(event.marker_range());
                let marker = offset + marker.start..offset + marker.end;
                if let Some(replacement) =
                    task_replacement(&expected, marker.clone(), event.checked())
                {
                    replace_source(
                        &task_state,
                        &editor,
                        &task_path,
                        &expected,
                        marker,
                        replacement,
                        window,
                        cx,
                    );
                }
            });
        let bounds = std::rc::Rc::new(std::cell::Cell::new(None::<Bounds<Pixels>>));
        let measured = bounds.clone();
        div()
            .id(("document-block", index))
            .w_full()
            .min_w(px(0.))
            .child(markdown)
            .on_prepaint(move |area, _, _| measured.set(Some(area)))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                let click = bounds
                    .get()
                    .map(|area| (event.position() - area.origin, area.size.width));
                this.begin_edit(
                    range.clone(),
                    false,
                    click,
                    event.click_count() == 2,
                    window,
                    cx,
                );
            }))
            .into_any_element()
    }
}

struct InlineLayout {
    lines: Vec<WrappedLine>,
    size: Pixels,
    line_height: Pixels,
    text_len: usize,
}

impl InlineLayout {
    fn new(
        projection: Option<&Projection>,
        zoom: f32,
        text: &str,
        window: &Window,
        cx: &App,
        width: Pixels,
    ) -> Self {
        let heading = projection.and_then(|projection| projection.heading);
        let size = window.rem_size() * zoom
            * match heading {
                Some(1) => 2.,
                Some(2) => 1.625,
                Some(3) => 1.375,
                _ => 1.125,
            };
        let runs = [TextRun {
            len: text.len(),
            font: Font {
                weight: if heading.is_some() {
                    FontWeight::BOLD
                } else {
                    FontWeight::NORMAL
                },
                ..font("Georgia")
            },
            color: Theme::global(cx).foreground,
            ..Default::default()
        }];
        let lines = window
            .text_system()
            .shape_text(text.to_owned().into(), size, &runs, Some(width), None)
            .map(|lines| lines.into_iter().collect())
            .unwrap_or_default();
        Self {
            lines,
            size,
            line_height: (size * 1.5).ceil(),
            text_len: text.len(),
        }
    }

    fn height(&self) -> Pixels {
        self.lines
            .iter()
            .map(|line| line.size(self.line_height).height)
            .fold(px(0.), |height, line| height + line)
            .max(self.line_height)
    }

    fn closest_offset(&self, mut position: Point<Pixels>) -> usize {
        position.y = position.y.max(px(0.));
        let mut offset = 0;
        for line in &self.lines {
            let height = line.size(self.line_height).height;
            if position.y < height {
                let index = line
                    .closest_index_for_position(position, self.line_height)
                    .unwrap_or_else(|index| index);
                return (offset + index).min(self.text_len);
            }
            offset += line.len() + 1;
            position.y -= height;
        }
        self.text_len
    }
}

#[derive(Clone, PartialEq, Action)]
#[action(namespace = calmmd, no_json)]
pub(super) struct FinishBlock;

impl Render for DocumentView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.read(cx);
        let source: SharedString = state.text().to_owned().into();
        let path = state.active().map(str::to_owned);
        if self
            .active
            .as_ref()
            .is_some_and(|edit| path.as_deref() != Some(&edit.path) || edit.source != source)
        {
            self.active = None;
        }
        if self.parsed_source != source || self.parsed_path != path {
            let (blocks, references) = document_blocks(&source);
            let reuse = self.parsed_path == path && self.references == references;
            self.rendered = blocks
                .iter()
                .enumerate()
                .map(|(index, range)| {
                    let text = &source[range.clone()];
                    if reuse
                        && self
                            .blocks
                            .get(index)
                            .is_some_and(|old| self.parsed_source.get(old.clone()) == Some(text))
                    {
                        return self.rendered[index].clone();
                    }
                    let mapping =
                        Arc::new(preview::RenderSource::new(&format!("{text}{references}")));
                    (
                        cx.new(|cx| TextViewState::markdown(&mapping.markdown, cx)),
                        mapping,
                    )
                })
                .collect();
            self.blocks = blocks;
            self.references = references;
            self.parsed_source = source.clone();
            self.parsed_path = path.clone();
        }

        if let Some((target, range)) = self.find_target.take() {
            if path.as_deref() == Some(target.as_str()) {
                if let Some(index) = self
                    .blocks
                    .iter()
                    .position(|block| block.contains(&range.start))
                {
                    let block = &self.blocks[index];
                    let (rendered, mapping) = &self.rendered[index];
                    let range = mapping.rendered(
                        range.start - block.start..range.end.min(block.end) - block.start,
                    );
                    let rendered = rendered.clone();
                    self.find_highlight = Some(rendered.clone());
                    let color = Theme::global(cx).accent.opacity(0.35);
                    window.defer(cx, move |_, cx| {
                        rendered.update(cx, |text, cx| {
                            if let Some(range) = text.rendered_text().range_for_source(range) {
                                let _ = text.set_range_highlights(
                                    [RangeHighlight::new(range.clone(), color)],
                                    cx,
                                );
                                let _ = text.reveal_range(range, cx);
                            }
                        });
                    });
                }
            }
        }

        let theme = Theme::global(cx);
        let (border, background, desk) = (theme.border, theme.background, theme.muted);
        let paper = self.mode == ViewMode::Preview;
        let observed_width = self.page_width;
        let owner = cx.entity().downgrade();
        let mut page = div()
            .id("document-paper")
            .v_flex()
            .gap_2()
            .w_full()
            .max_w(px(if paper { 840. } else { 930. } * self.zoom))
            .px(px(if paper { 64. } else { 30. }))
            .py(px(30.))
            .font_family("Georgia")
            .text_size(rems(1.125 * self.zoom))
            .when(paper, |page| {
                page.min_h(px(880.))
                    .border_1()
                    .border_color(border)
                    .bg(background)
            })
            .on_prepaint(move |bounds, window, cx| {
                let width = bounds.size.width;
                if observed_width != Some(width) {
                    let owner = owner.clone();
                    window.defer(cx, move |_, cx| {
                        if let Some(owner) = owner.upgrade() {
                            owner.update(cx, |view, cx| {
                                if view.page_width != Some(width) {
                                    view.page_width = Some(width);
                                    cx.notify();
                                }
                            });
                        }
                    });
                }
            });
        if let Some(path) = &path {
            // Keep the edited span as one block even when typing adds blank lines or headings.
            let mut inserted = false;
            for (index, range) in self.blocks.iter().enumerate() {
                if let Some(edit) = &self.active {
                    if !inserted && range.end > edit.range.start {
                        page = page.child(self.render_editor(edit, window, cx));
                        inserted = true;
                    }
                    if range.start < edit.range.end && range.end > edit.range.start {
                        continue;
                    }
                    // A newly typed block can have joined the previous block at a deleted boundary.
                    if inserted && edit.range.is_empty() && range.contains(&edit.range.start) {
                        continue;
                    }
                }
                page = page.child(self.render_block(index, range.clone(), &source, path, cx));
            }
            if let Some(edit) = &self.active {
                if !inserted {
                    page = page.child(self.render_editor(edit, window, cx));
                }
            }
            let end = source.len();
            if self
                .active
                .as_ref()
                .is_none_or(|edit| !edit.range.is_empty())
            {
                page = page.child(
                    div()
                        .id("blank-paragraph")
                        .flex_1()
                        .min_h(px(40.))
                        .cursor_text()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.begin_edit(end..end, true, None, true, window, cx)
                        })),
                );
            }
        } else {
            page = page.child(Label::new(tr(
                cx,
                "Select a document, or create a new one.",
            )));
        }
        div()
            .id("document-scroll")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .when(paper, |scroll| scroll.bg(desk))
            .child(
                div()
                    .h_flex()
                    .justify_center()
                    .px(px(14.))
                    .py(px(16.))
                    .child(page),
            )
    }
}

fn set_decorations(collection: &TextDecorationCollection, projection: &Projection, cx: &mut App) {
    let link_color = Theme::global(cx).link;
    collection.set(
        projection
            .decorations(link_color, preview::inline_code_tint(cx))
            .map(|(range, style)| TextDecoration::new(range, style))
            .collect(),
        cx,
    );
}

fn set_visual_input(
    input: &Entity<EditorState>,
    text: &str,
    range: Range<usize>,
    window: &mut Window,
    cx: &mut App,
) {
    let boundary = |offset| {
        let mut offset = text.len().min(offset);
        while !text.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    };
    input.update(cx, |input, cx| {
        input.set_value(text, window, cx);
        input.set_selected_range(boundary(range.start)..boundary(range.end), cx);
    });
}

fn replace_source(
    state: &Entity<WorkspaceState>,
    source_editor: &Entity<EditorPanel>,
    path: &str,
    expected: &str,
    range: Range<usize>,
    replacement: &str,
    window: &mut Window,
    cx: &mut App,
) -> Option<SharedString> {
    let current = state.read(cx);
    if current.active() != Some(path)
        || current.text() != expected
        || expected.get(range.clone()).is_none()
    {
        return None;
    }
    let input = source_editor.update(cx, |panel, cx| {
        panel.editor.sync_text(Some(path), expected, window, cx);
        panel.editor.input.clone()
    });
    let value = input.update(cx, |input, cx| {
        input.set_selected_range(range, cx);
        input.replace(replacement, window, cx);
        input.value()
    });
    state.update(cx, |state, cx| state.editor_changed(value.to_string(), cx));
    Some(value)
}

fn task_replacement(source: &str, marker: Range<usize>, checked: bool) -> Option<&'static str> {
    match (source.get(marker), checked) {
        (Some("[ ]"), true) => Some("[x]"),
        (Some("[x]" | "[X]"), false) => Some("[ ]"),
        _ => None,
    }
}

fn document_blocks(source: &str) -> (Vec<Range<usize>>, String) {
    let extensions = MarkdownExtensions::default().frontmatter();
    let Ok(blocks) = parse_markdown(source, Arc::new(extensions)) else {
        let fallback = (!source.trim().is_empty())
            .then_some(0..source.len())
            .into_iter()
            .collect();
        return (fallback, String::new());
    };

    let mut ranges = Vec::new();
    let mut references = String::new();
    for block in blocks {
        let Some(span) = block.span() else { continue };
        let range = span.start..span.end;
        let Some(text) = source.get(range.clone()) else {
            continue;
        };
        if matches!(block, BlockNode::Definition { .. }) {
            // Definitions render no content, but every rendered slice needs the document's links.
            references.push_str("\n\n");
            references.push_str(text);
        } else if !text.trim().is_empty() {
            let end = range.start + text.trim_end_matches(['\r', '\n']).len();
            ranges.push(range.start..end);
        }
    }
    (ranges, references)
}

#[cfg(test)]
mod tests {
    use super::{document_blocks, task_replacement};

    #[test]
    fn rendered_blocks_preserve_byte_ranges_and_fenced_content() {
        let source =
            "# Grüße\n\n- [ ] Ärger\n  - [X] Kind\n\n~~~\n# Not a heading\n~~~\n\nLast paragraph\n";
        let blocks: Vec<_> = document_blocks(source)
            .0
            .into_iter()
            .map(|range| &source[range])
            .collect();
        assert_eq!(
            blocks,
            [
                "# Grüße",
                "- [ ] Ärger\n  - [X] Kind",
                "~~~\n# Not a heading\n~~~",
                "Last paragraph"
            ]
        );
    }

    #[test]
    fn reference_links_keep_their_definitions_across_blocks() {
        let source = "See [one].\n\nSee [two].\n\n[one]: /one.md\n[two]: /two.md";
        let (ranges, definitions) = document_blocks(source);
        assert_eq!(ranges.len(), 2);
        assert!(definitions.contains("[one]: /one.md"));
        assert!(definitions.contains("[two]: /two.md"));
    }

    #[test]
    fn stale_or_non_task_markers_are_ignored() {
        let source = "- [ ] first\n- [X] second";
        assert_eq!(task_replacement(source, 2..5, true), Some("[x]"));
        assert_eq!(task_replacement(source, 14..17, false), Some("[ ]"));
        assert_eq!(task_replacement(source, 2..5, false), None);
        assert_eq!(task_replacement(source, 0..3, true), None);
    }
}
