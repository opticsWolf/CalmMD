use super::*;
use calamine::{Data, Range, Reader, Sheets};
use gpui_kit::component::{
    menu::{DropdownMenu, PopupMenuItem},
    table::{Column, DataTable, TableDelegate, TableState},
    Icon,
};
use gpui_pdf::{PdfStyle, PdfView};
use std::{cell::Cell, fs::File, io::BufReader, path::PathBuf, rc::Rc};

#[derive(Clone, Copy)]
pub(crate) enum Format {
    Pdf,
    Word,
    Slides,
    Workbook,
}

impl Format {
    pub(crate) fn of(path: &str) -> Option<Self> {
        match Path::new(path)
            .extension()?
            .to_str()?
            .to_ascii_lowercase()
            .as_str()
        {
            "pdf" => Some(Self::Pdf),
            "docx" => Some(Self::Word),
            "pptx" => Some(Self::Slides),
            "xls" | "xlsx" | "xlsb" | "ods" => Some(Self::Workbook),
            _ => None,
        }
    }
}

type Spreadsheet = Sheets<BufReader<File>>;

enum Loaded {
    Pdf(PathBuf, tempfile::TempDir),
    Workbook(Spreadsheet),
}

enum Content {
    Loading,
    Failed(String),
    Pdf {
        view: Entity<PdfView>,
        style: Rc<Cell<PdfStyle>>,
        _temporary: Option<tempfile::TempDir>,
    },
    Workbook(Workbook),
}

pub(super) struct Viewer {
    content: Content,
    path: PathBuf,
    platform: Arc<dyn Platform>,
    open_error: Option<String>,
}

impl Viewer {
    pub fn new(
        path: PathBuf,
        format: Format,
        platform: Arc<dyn Platform>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut viewer = Self {
            content: Content::Loading,
            path: path.clone(),
            platform,
            open_error: None,
        };
        if matches!(format, Format::Pdf) {
            viewer.set_pdf(path, None, cx);
            return viewer;
        }

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match format {
                        Format::Workbook => calamine::open_workbook_auto(&path)
                            .map(Loaded::Workbook)
                            .map_err(|error| error.to_string()),
                        Format::Word | Format::Slides => {
                            let converted =
                                office2pdf::convert(&path).map_err(|error| error.to_string())?;
                            let folder = tempfile::tempdir().map_err(|error| error.to_string())?;
                            let name = path
                                .file_stem()
                                .unwrap_or_else(|| std::ffi::OsStr::new("Preview"));
                            let mut name = name.to_os_string();
                            name.push(".pdf");
                            let preview = folder.path().join(name);
                            std::fs::write(&preview, converted.pdf)
                                .map_err(|error| error.to_string())?;
                            Ok(Loaded::Pdf(preview, folder))
                        }
                        Format::Pdf => unreachable!("PDF uses the original file"),
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(Loaded::Pdf(file, folder)) => this.set_pdf(file, Some(folder), cx),
                    Ok(Loaded::Workbook(book)) => {
                        let mut workbook = Workbook::new(book);
                        if !workbook.names.is_empty() {
                            workbook.select(0, cx);
                        }
                        this.content = Content::Workbook(workbook);
                    }
                    Err(error) => this.content = Content::Failed(error),
                }
                cx.notify();
            });
        })
        .detach();
        viewer
    }

    fn set_pdf(
        &mut self,
        path: PathBuf,
        temporary: Option<tempfile::TempDir>,
        cx: &mut Context<Self>,
    ) {
        let style = Rc::new(Cell::new(pdf_style(cx)));
        let current_style = style.clone();
        let view = cx.new(|cx| {
            let mut view = PdfView::new(
                path,
                Rc::new(move || current_style.get()),
                Rc::new(|| 1.),
                cx,
            );
            view.hide_header();
            view
        });
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
        self.content = Content::Pdf {
            view,
            style,
            _temporary: temporary,
        };
    }

    fn select_sheet(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Content::Workbook(workbook) = &mut self.content {
            if index < workbook.names.len() && index != workbook.selected {
                workbook.select(index, cx);
            }
        }
    }

    pub fn find(&mut self, cx: &mut Context<Self>) {
        if let Content::Pdf { view, .. } = &self.content {
            view.update(cx, |view, cx| view.toggle_search(cx));
        }
    }

    pub fn release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Content::Pdf { view, .. } = &self.content {
            view.update(cx, |view, cx| view.release(window, cx));
        }
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let border = Theme::global(cx).border;
        let bar = toolbar::row("document-viewer-toolbar", border);
        let bar = match &self.content {
            Content::Pdf { view, .. } => pdf_toolbar(bar, view, border, cx),
            Content::Workbook(workbook) => workbook.toolbar(bar, cx),
            Content::Loading | Content::Failed(_) => bar,
        };
        bar.child(div().flex_1()).child(
            viewer_button(
                "viewer-open-external",
                "Open in Default App",
                tabler!("external-link"),
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.open_error = this.platform.open_original(&this.path).err();
                cx.notify();
            })),
        )
    }

    pub fn detach_textures(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Content::Pdf { view, .. } = &self.content {
            view.update(cx, |view, cx| view.detach_textures(window, cx));
        }
    }
}

fn pdf_style(cx: &App) -> PdfStyle {
    let theme = Theme::global(cx);
    PdfStyle {
        bg: theme.background,
        border: theme.border,
        placeholder_bg: theme.foreground.opacity(0.06),
        placeholder_fg: theme.muted_foreground,
        header_fg: theme.foreground,
        header_muted: theme.muted_foreground,
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bar = self.toolbar(cx);
        let content = match &mut self.content {
            Content::Loading => notice(tr(cx, "Loading preview…")),
            Content::Failed(error) => {
                notice(format!("{} {error}", tr(cx, "Could not load the preview.")))
            }
            Content::Pdf { view, style, .. } => {
                style.set(pdf_style(cx));
                let pdf = view.read(cx);
                if pdf.is_locked() {
                    notice(tr(cx, "This PDF is password-protected."))
                } else if let Some(error) = pdf.load_error() {
                    notice(error.clone())
                } else {
                    div().size_full().child(view.clone()).into_any_element()
                }
            }
            Content::Workbook(workbook) => workbook.render(window, cx),
        };
        div()
            .v_flex()
            .size_full()
            .child(bar)
            .when_some(self.open_error.clone(), |panel, error| {
                panel.child(div().px_2().py_1().child(error))
            })
            .child(div().flex_1().min_h(px(0.)).child(content))
    }
}

fn viewer_button(id: &'static str, label: &'static str, icon: Icon, cx: &App) -> Button {
    Button::new(id)
        .icon(icon)
        .tooltip(tr(cx, label))
        .accessibility_label(tr(cx, label))
        .ghost()
        .compact()
        .flex_shrink_0()
}

fn pdf_button(
    id: &'static str,
    label: &'static str,
    icon: Icon,
    view: &Entity<PdfView>,
    action: fn(&mut PdfView, &mut Context<PdfView>),
    cx: &App,
) -> Button {
    let view = view.clone();
    viewer_button(id, label, icon, cx).on_click(move |_, _, cx| {
        view.update(cx, action);
    })
}

fn pdf_toolbar(
    bar: Stateful<Div>,
    view: &Entity<PdfView>,
    border: Hsla,
    cx: &App,
) -> Stateful<Div> {
    let (page, total) = view.read(cx).page_position();
    let zoom = view.read(cx).zoom_percent();
    let page_view = view.clone();
    let zoom_view = view.clone();
    bar.when(view.read(cx).has_outline(), |bar| {
        bar.child(pdf_button(
            "viewer-outline",
            "Outline",
            tabler!("list-tree"),
            view,
            PdfView::toggle_toc,
            cx,
        ))
        .child(toolbar::separator(border))
    })
    .child(
        pdf_button(
            "viewer-prev",
            "Previous Page",
            tabler!("chevron-left"),
            view,
            PdfView::prev_page,
            cx,
        )
        .disabled(page <= 1),
    )
    .child(
        Button::new("viewer-page")
            .label(format!("{page} / {total}"))
            .tooltip(tr(cx, "Go to Page"))
            .accessibility_label(tr(cx, "Go to Page"))
            .ghost()
            .compact()
            .flex_shrink_0()
            .disabled(total == 0)
            .on_click(move |_, window, cx| {
                let view = page_view.clone();
                crate::menu_dialogs::text_prompt(
                    window,
                    cx,
                    "Go to Page",
                    "Page Number",
                    &page.to_string(),
                    move |value, _, cx| {
                        let total = view.read(cx).page_position().1;
                        let Some(number) = value
                            .parse::<usize>()
                            .ok()
                            .filter(|n| (1..=total).contains(n))
                        else {
                            return Err(tr(cx, "Enter a valid page number.").to_owned());
                        };
                        view.update(cx, |view, cx| view.go_to_page(number - 1, cx));
                        Ok(())
                    },
                );
            }),
    )
    .child(
        pdf_button(
            "viewer-next",
            "Next Page",
            tabler!("chevron-right"),
            view,
            PdfView::next_page,
            cx,
        )
        .disabled(page >= total),
    )
    .child(toolbar::separator(border))
    .child(pdf_button(
        "viewer-zoom-out",
        "Zoom Out",
        tabler!("zoom-out"),
        view,
        PdfView::zoom_out,
        cx,
    ))
    .child(
        Button::new("viewer-reset-zoom")
            .label(format!("{zoom}%"))
            .tooltip(tr(cx, "Reset Zoom"))
            .accessibility_label(tr(cx, "Reset Zoom"))
            .ghost()
            .compact()
            .flex_shrink_0()
            .on_click(move |_, _, cx| zoom_view.update(cx, PdfView::reset_zoom)),
    )
    .child(pdf_button(
        "viewer-zoom-in",
        "Zoom In",
        tabler!("zoom-in"),
        view,
        PdfView::zoom_in,
        cx,
    ))
    .child(toolbar::separator(border))
    .child(pdf_button(
        "viewer-fit-width",
        "Fit Width",
        tabler!("arrows-horizontal"),
        view,
        PdfView::fit_width,
        cx,
    ))
    .child(pdf_button(
        "viewer-fit-page",
        "Fit Page",
        tabler!("maximize"),
        view,
        PdfView::fit_page,
        cx,
    ))
    .child(toolbar::separator(border))
    .child(pdf_button(
        "viewer-find",
        "Find in Document",
        tabler!("search"),
        view,
        PdfView::toggle_search,
        cx,
    ))
}

fn notice(text: impl Into<SharedString>) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p_4()
        .child(text.into())
        .into_any_element()
}

struct Workbook {
    book: Arc<Mutex<Spreadsheet>>,
    names: Vec<String>,
    selected: usize,
    pending: Option<Task<()>>,
    loaded: Option<Result<Range<Data>, String>>,
    grid: Option<Entity<TableState<Worksheet>>>,
}

impl Workbook {
    fn new(book: Spreadsheet) -> Self {
        Self {
            names: book.sheet_names().to_vec(),
            book: Arc::new(Mutex::new(book)),
            selected: 0,
            pending: None,
            loaded: None,
            grid: None,
        }
    }

    fn select(&mut self, index: usize, cx: &mut Context<Viewer>) {
        self.selected = index;
        self.loaded = None;
        self.grid = None;
        let book = self.book.clone();
        let name = self.names[index].clone();
        self.pending = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    book.lock()
                        .map_err(|error| error.to_string())?
                        .worksheet_range(&name)
                        .map_err(|error| error.to_string())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Content::Workbook(workbook) = &mut this.content {
                    if workbook.selected == index {
                        workbook.loaded = Some(result);
                        cx.notify();
                    }
                }
            });
        }));
        cx.notify();
    }

    fn toolbar(&self, bar: Stateful<Div>, cx: &mut Context<Viewer>) -> Stateful<Div> {
        let Some(name) = self.names.get(self.selected) else {
            return bar;
        };
        let selected = self.selected;
        let names = self.names.clone();
        let viewer = cx.entity().downgrade();
        let border = Theme::global(cx).border;
        bar.child(
            viewer_button(
                "previous-worksheet",
                "Previous Worksheet",
                tabler!("chevron-left"),
                cx,
            )
            .disabled(selected == 0)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.select_sheet(selected.saturating_sub(1), cx);
            })),
        )
        .child(
            Button::new("choose-worksheet")
                .label(name.clone())
                .icon(tabler!("table"))
                .tooltip(tr(cx, "Choose Worksheet"))
                .accessibility_label(tr(cx, "Choose Worksheet"))
                .ghost()
                .compact()
                .flex_shrink_0()
                .dropdown_menu(move |mut menu, _, _| {
                    for (index, name) in names.iter().enumerate() {
                        let viewer = viewer.clone();
                        menu = menu.item(
                            PopupMenuItem::new(name.clone())
                                .checked(index == selected)
                                .on_click(move |_, _, cx| {
                                    if let Some(viewer) = viewer.upgrade() {
                                        viewer.update(cx, |this, cx| this.select_sheet(index, cx));
                                    }
                                }),
                        );
                    }
                    menu
                }),
        )
        .child(
            viewer_button(
                "next-worksheet",
                "Next Worksheet",
                tabler!("chevron-right"),
                cx,
            )
            .disabled(selected + 1 >= self.names.len())
            .on_click(cx.listener(move |this, _, _, cx| this.select_sheet(selected + 1, cx))),
        )
        .child(toolbar::separator(border))
        .child(
            div()
                .text_sm()
                .text_color(Theme::global(cx).muted_foreground)
                .child(format!("{} / {}", selected + 1, self.names.len())),
        )
    }

    fn render(&mut self, window: &mut Window, cx: &mut Context<Viewer>) -> AnyElement {
        if self.names.is_empty() {
            return notice(tr(cx, "No worksheets"));
        }
        if self.loaded.as_ref().is_some_and(Result::is_ok) {
            let Some(Ok(range)) = self.loaded.take() else {
                unreachable!()
            };
            self.grid = Some(cx.new(|cx| TableState::new(Worksheet { range }, window, cx)));
        }

        let accent = Theme::global(cx).accent;
        let selected = self.selected;
        let tabs = div()
            .id("worksheet-tabs")
            .h_flex()
            .px_2()
            .py_1()
            .gap_1()
            .flex_shrink_0()
            .overflow_x_scroll()
            .children(self.names.iter().enumerate().map(|(index, name)| {
                Button::new(("worksheet-tab", index))
                    .label(name.clone())
                    .custom(navigation_action_variant(cx))
                    .compact()
                    .toggled(index == selected)
                    .when(index == selected, |button| button.bg(accent.opacity(0.18)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_sheet(index, cx);
                    }))
            }));
        let content = if let Some(grid) = &self.grid {
            DataTable::new(grid).bordered(false).into_any_element()
        } else if let Some(Err(error)) = &self.loaded {
            notice(format!(
                "{} {error}",
                tr(cx, "Could not load the worksheet.")
            ))
        } else {
            notice(tr(cx, "Loading preview…"))
        };
        div()
            .v_flex()
            .size_full()
            .child(div().flex_1().min_h(px(0.)).child(content))
            .child(tabs)
            .into_any_element()
    }
}

struct Worksheet {
    range: Range<Data>,
}

impl TableDelegate for Worksheet {
    fn columns_count(&self, _: &App) -> usize {
        self.range.width() + 1
    }

    fn rows_count(&self, _: &App) -> usize {
        self.range.height()
    }

    fn column(&self, column: usize, _: &App) -> Column {
        if column == 0 {
            Column::new("row-number", "#").width(px(66.)).fixed_left()
        } else {
            let start = self.range.start().map_or(0, |(_, col)| col as usize);
            let label = excel_column(start + column - 1);
            Column::new(label.clone(), label).width(px(145.))
        }
    }

    fn cell_label(&self, row: usize, column: usize, _: &App) -> Option<SharedString> {
        if column == 0 {
            let start = self.range.start().map_or(0, |(row, _)| row as usize);
            Some((start + row + 1).to_string().into())
        } else {
            self.range
                .get((row, column - 1))
                .map(|value| value.to_string().into())
        }
    }

    fn render_td(
        &mut self,
        row: usize,
        column: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let theme = Theme::global(cx);
        div()
            .w_full()
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .when(column == 0, |cell| cell.text_color(theme.muted_foreground))
            .child(self.cell_label(row, column, cx).unwrap_or_default())
    }
}

fn excel_column(mut index: usize) -> String {
    let mut label = Vec::new();
    loop {
        label.push(char::from(b'A' + (index % 26) as u8));
        if index < 26 {
            break;
        }
        index = index / 26 - 1;
    }
    label.into_iter().rev().collect()
}
