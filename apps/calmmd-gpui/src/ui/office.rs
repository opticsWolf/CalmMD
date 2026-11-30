use super::*;
use docx_rs::{Docx, Paragraph, Run, RunFonts, Style, StyleType, Table, TableCell, TableRow};
use markdown::{mdast::Node, to_mdast, ParseOptions};
use rust_xlsxwriter::{Format, Formula, Workbook};
use std::{
    io::{Cursor, Write},
    path::PathBuf,
};

pub(super) fn register<A: Action>(windows: &WindowList, ext: &'static str, cx: &mut App) {
    let windows = windows.clone();
    cx.on_action(move |_: &A, cx| {
        let Some(entry) = active_entry(&windows, cx) else {
            return;
        };
        after_window_action(cx, entry.handle, move |_, cx| {
            export(&entry.view, None, ext, cx);
        });
    });
}

pub(super) struct ExportNote {
    pub path: String,
    pub text: String,
    source: Option<PathBuf>,
}

pub(super) fn note(state: &WorkspaceState, key: Option<&str>) -> Result<ExportNote, String> {
    use calmmd_core::core::document_ref::DocumentRef;
    let active = state.active_tab_key();
    let key = key
        .or(active.as_deref())
        .ok_or("Open a Markdown note before exporting.")?;
    let current = active.as_deref() == Some(key);
    match DocumentRef::from_key(key) {
        DocumentRef::File { path } => {
            if !calmmd_core::core::paths::is_markdown_path(&path) {
                return Err("Open a Markdown note before exporting.".into());
            }
            let text = if current {
                state.text().to_owned()
            } else {
                let doc = state
                    .services()
                    .workspace
                    .read_document(state.window_label(), &path)?;
                doc["text"]
                    .as_str()
                    .ok_or("Missing document text")?
                    .to_owned()
            };
            Ok(ExportNote {
                source: Some(PathBuf::from(&path)),
                path,
                text,
            })
        }
        #[cfg(feature = "okfgraph-library")]
        DocumentRef::Library {
            library_id,
            note_id,
        } => {
            let library = state.services().library()?;
            if library.id() != library_id {
                return Err("This library is unavailable.".into());
            }
            let note = library.note(&note_id)?;
            let source = note.head.original_path().ok();
            let text = if current {
                state.text().to_owned()
            } else {
                note.markdown
            };
            Ok(ExportNote {
                path: note.head.virtual_path,
                source,
                text,
            })
        }
        #[cfg(not(feature = "okfgraph-library"))]
        DocumentRef::Library { .. } => Err("This library is unavailable.".into()),
    }
}

pub(super) fn export(view: &Entity<AppView>, key: Option<&str>, ext: &'static str, cx: &mut App) {
    let state = view.read(cx).state.clone();
    let note = match note(state.read(cx), key) {
        Ok(note) => note,
        Err(error) => {
            state.update(cx, |s, cx| s.set_message(error, cx));
            return;
        }
    };
    let title = Path::new(&note.path)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let Some(mut dest) = view.read(cx).platform.save_file(&format!("{title}.{ext}")) else {
        return;
    };
    if dest.extension().is_none() {
        dest.set_extension(ext);
    }
    if !dest
        .extension()
        .is_some_and(|x| x.eq_ignore_ascii_case(ext))
    {
        state.update(cx, |s, cx| {
            s.set_message(format!("Choose a .{ext} filename."), cx)
        });
        return;
    }
    cx.spawn(async move |cx| {
        let display = dest.display().to_string();
        let result = cx
            .background_executor()
            .spawn(async move {
                let bytes = encode(
                    ext,
                    &note.text,
                    &title,
                    note.source.as_deref().and_then(Path::parent),
                )?;
                let mut tmp =
                    tempfile::NamedTempFile::new_in(dest.parent().unwrap_or(Path::new(".")))
                        .map_err(err)?;
                tmp.write_all(&bytes).map_err(err)?;
                tmp.persist(dest).map_err(err)?;
                Ok::<_, String>(())
            })
            .await;
        let _ = state.update(cx, |s, cx| {
            s.set_message(
                match result {
                    Ok(()) => format!("Exported {display}"),
                    Err(e) => format!("Export failed: {e}"),
                },
                cx,
            )
        });
    })
    .detach();
}
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
#[derive(Clone, Default)]
struct Span {
    text: String,
    bold: bool,
    italic: bool,
    code: bool,
    image: Option<String>,
}
fn inline(n: &Node, mut style: Span, out: &mut Vec<Span>) {
    match n {
        Node::Strong(_) => style.bold = true,
        Node::Emphasis(_) => style.italic = true,
        Node::InlineCode(_) | Node::Code(_) => style.code = true,
        Node::Image(i) => {
            style.image = Some(i.url.clone());
            style.text = i.alt.clone();
            out.push(style);
            return;
        }
        _ => {}
    }
    if let Some(children) = n.children() {
        for child in children {
            inline(child, style.clone(), out);
        }
    } else {
        style.text = if matches!(n, Node::Break(_)) {
            "\n".into()
        } else {
            n.to_string()
        };
        out.push(style);
    }
}
fn spans(n: &Node) -> Vec<Span> {
    let mut v = vec![];
    inline(n, Span::default(), &mut v);
    v
}
enum Block {
    Text(Vec<Span>, u8),
    BeginList {
        id: usize,
        ordered: bool,
        start: usize,
        depth: usize,
    },
    Item {
        line: Vec<Span>,
        id: usize,
        prefix: String,
    },
    Grid(Vec<Vec<Vec<Span>>>),
}
fn blocks(n: &Node, out: &mut Vec<Block>, depth: usize) {
    match n {
        Node::Table(t) => out.push(Block::Grid(
            t.children
                .iter()
                .map(|row| row.children().into_iter().flatten().map(spans).collect())
                .collect(),
        )),
        Node::List(list) => {
            let id = out.len() + 10;
            let first_number = list.start.unwrap_or(1) as usize;
            out.push(Block::BeginList {
                id,
                ordered: list.ordered,
                start: first_number,
                depth,
            });
            for (index, item) in list.children.iter().enumerate() {
                let pos = out.len();
                blocks(item, out, depth + 1);
                if let Some(Block::Text(line, _)) = out.get_mut(pos) {
                    let line = std::mem::take(line);
                    let prefix = if list.ordered {
                        format!("{}. ", first_number + index)
                    } else {
                        "• ".into()
                    };
                    out[pos] = Block::Item { line, id, prefix };
                }
            }
        }
        Node::Root(_) | Node::Blockquote(_) | Node::ListItem(_) => {
            for child in n.children().into_iter().flatten() {
                blocks(child, out, depth);
            }
        }
        Node::Definition(_) => {}
        _ => out.push(Block::Text(
            spans(n),
            if let Node::Heading(h) = n { h.depth } else { 0 },
        )),
    }
}
fn paragraph(line: &[Span], root: Option<&Path>) -> Result<Paragraph, String> {
    let mut p = Paragraph::new();
    for s in line {
        let mut run = Run::new();
        if s.bold {
            run = run.bold();
        }
        if s.italic {
            run = run.italic();
        }
        if s.code {
            run = run.fonts(RunFonts::new().ascii("Consolas"));
        }
        if let (Some(url), Some(root)) = (&s.image, root) {
            if !url.contains("://")
                && !url.starts_with("data:")
                && Path::new(url).components().all(|part| {
                    matches!(
                        part,
                        std::path::Component::Normal(_) | std::path::Component::CurDir
                    )
                })
            {
                let file = root.join(url).canonicalize().map_err(err)?;
                if !file.starts_with(root.canonicalize().map_err(err)?) {
                    return Err("Image is outside the note folder".into());
                }
                let image = image::open(&file).map_err(err)?;
                let mut png = Cursor::new(vec![]);
                image
                    .write_to(&mut png, image::ImageFormat::Png)
                    .map_err(err)?;
                let width = image.width().min(600);
                let height = (image.height() as u64 * width as u64 / image.width() as u64) as u32;
                p = p.add_run(run.add_image(docx_rs::Pic::new_with_dimensions(
                    png.into_inner(),
                    width,
                    height,
                )));
                continue;
            }
        }
        for (i, t) in s.text.split('\n').enumerate() {
            if i > 0 {
                run = run.add_break(docx_rs::BreakType::TextWrapping);
            }
            run = run.add_text(t);
        }
        p = p.add_run(run);
    }
    Ok(p)
}
fn encode(ext: &str, md: &str, title: &str, root: Option<&Path>) -> Result<Vec<u8>, String> {
    if ext == "pptx" {
        return ppt_rs::api::markdown_to_pptx_bytes(md, title).map_err(err);
    }
    let mut content = vec![];
    blocks(
        &to_mdast(md, &ParseOptions::gfm()).map_err(err)?,
        &mut content,
        0,
    );
    if ext == "docx" {
        let mut doc = Docx::new();
        for depth in 1..=6 {
            doc = doc.add_style(
                Style::new(&format!("Heading{depth}"), StyleType::Paragraph)
                    .name(&format!("Heading {depth}"))
                    .bold()
                    .size(40 - 3 * depth),
            );
        }
        for block in content {
            match block {
                Block::BeginList {
                    id,
                    ordered,
                    start,
                    depth,
                } => {
                    use docx_rs::{
                        AbstractNumbering, Level, LevelJc, LevelText, NumberFormat, Numbering,
                        SpecialIndentType, Start,
                    };
                    let level = Level::new(
                        0,
                        Start::new(start),
                        NumberFormat::new(if ordered { "decimal" } else { "bullet" }),
                        LevelText::new(if ordered { "%1." } else { "•" }),
                        LevelJc::new("left"),
                    )
                    .indent(
                        Some(720 * (1 + depth.min(8)) as i32),
                        Some(SpecialIndentType::Hanging(360)),
                        None,
                        None,
                    );
                    doc = doc
                        .add_abstract_numbering(AbstractNumbering::new(id).add_level(level))
                        .add_numbering(Numbering::new(id, id));
                }
                Block::Item { line, id, .. } => {
                    doc = doc.add_paragraph(
                        paragraph(&line, root)?
                            .numbering(docx_rs::NumberingId::new(id), docx_rs::IndentLevel::new(0)),
                    );
                }
                Block::Text(line, depth) => {
                    let mut p = paragraph(&line, root)?;
                    if depth > 0 {
                        p = p.style(&format!("Heading{depth}"));
                    }
                    doc = doc.add_paragraph(p);
                }
                Block::Grid(grid) => {
                    let mut rows = vec![];
                    for row in grid {
                        let mut cells = vec![];
                        for cell in row {
                            cells.push(TableCell::new().add_paragraph(paragraph(&cell, root)?));
                        }
                        rows.push(TableRow::new(cells));
                    }
                    doc = doc.add_table(Table::new(rows));
                }
            }
        }
        let mut buffer = Cursor::new(vec![]);
        doc.build().pack(&mut buffer).map_err(err)?;
        return Ok(buffer.into_inner());
    }
    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    let mut row = 0;
    for block in content {
        let (grid, table, heading) = match block {
            Block::BeginList { .. } => continue,
            Block::Item {
                mut line, prefix, ..
            } => {
                line.insert(
                    0,
                    Span {
                        text: prefix,
                        ..Default::default()
                    },
                );
                (vec![vec![line]], false, false)
            }
            Block::Text(line, depth) => (vec![vec![line]], false, depth > 0),
            Block::Grid(grid) => (grid, true, false),
        };
        let first_row = row;
        for (index, cells) in grid.iter().enumerate() {
            for (col, cell) in cells.iter().enumerate() {
                let col = u16::try_from(col).map_err(err)?;
                let text: String = cell.iter().map(|s| s.text.as_str()).collect();
                if table && index > 0 && cell.len() == 1 && cell[0].code && text.starts_with('=') {
                    sheet
                        .write_formula(row, col, Formula::new(&text))
                        .map_err(err)?;
                    continue;
                }
                let parts: Vec<_> = cell
                    .iter()
                    .filter(|s| !s.text.is_empty())
                    .map(|s| {
                        let mut fmt = Format::new();
                        if heading || s.bold || (table && index == 0) {
                            fmt = fmt.set_bold();
                        }
                        if s.italic {
                            fmt = fmt.set_italic();
                        }
                        if s.code {
                            fmt = fmt.set_font_name("Consolas");
                        }
                        (fmt, s.text.as_str())
                    })
                    .collect();
                if parts.len() > 1 {
                    let runs: Vec<_> = parts.iter().map(|(f, t)| (f, *t)).collect();
                    sheet.write_rich_string(row, col, &runs).map_err(err)?;
                } else if let Some((fmt, value)) = parts.first() {
                    if table
                        && index > 0
                        && !cell[0].code
                        && value
                            .parse::<f64>()
                            .is_ok_and(|n| n.is_finite() && n.to_string() == *value)
                    {
                        sheet
                            .write_number_with_format(
                                row,
                                col,
                                value.parse::<f64>().map_err(err)?,
                                fmt,
                            )
                            .map_err(err)?;
                    } else {
                        sheet
                            .write_string_with_format(row, col, *value, fmt)
                            .map_err(err)?;
                    }
                }
            }
            row += 1;
        }
        if table && grid.len() > 1 && !grid[0].is_empty() {
            let mut seen = std::collections::HashSet::new();
            let names: Vec<String> = grid[0]
                .iter()
                .map(|cell| cell.iter().map(|span| span.text.as_str()).collect())
                .collect();
            if names.iter().all(|name| {
                !name.trim().is_empty()
                    && name.chars().count() <= 255
                    && seen.insert(name.to_lowercase())
            }) && grid.iter().all(|cells| cells.len() <= names.len())
            {
                let last = u16::try_from(names.len() - 1).map_err(err)?;
                let columns: Vec<_> = names
                    .into_iter()
                    .map(|name| rust_xlsxwriter::TableColumn::new().set_header(name))
                    .collect();
                sheet
                    .add_table(
                        first_row,
                        0,
                        row - 1,
                        last,
                        &rust_xlsxwriter::Table::new().set_columns(&columns),
                    )
                    .map_err(err)?;
            }
        }
    }
    sheet.autofit();
    workbook.save_to_buffer().map_err(err)
}

#[cfg(test)]
mod tests {
    use super::encode;
    use std::io::{Cursor, Read};

    fn part(bytes: &[u8], path: &str) -> String {
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut text = String::new();
        archive
            .by_name(path)
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        text
    }

    #[test]
    fn exports_editable_office_content() {
        let dir = tempfile::tempdir().unwrap();
        image::RgbImage::new(2, 2)
            .save(dir.path().join("figure.png"))
            .unwrap();
        let md = "# Quarterly report\n\n## Results\n\n**Strong** and *italic* with `code`.\n\n- One\n- Two\n\n![Figure](figure.png)\n\n| Value | Total |\n|---|---|\n| 3 | `=A1+2` |\n";
        let doc = encode("docx", md, "Report", Some(dir.path())).unwrap();
        let xml = part(&doc, "word/document.xml");
        for tag in [
            "Heading1",
            "w:b",
            "w:i",
            "Consolas",
            "w:numPr",
            "w:tbl",
            "w:drawing",
        ] {
            assert!(xml.contains(tag), "{tag}");
        }
        let book = encode("xlsx", md, "Report", None).unwrap();
        assert!(part(&book, "xl/tables/table1.xml").contains("Total"));
        assert!(part(&book, "xl/worksheets/sheet1.xml").contains("<f>A1+2</f>"));
        assert!(part(&book, "xl/sharedStrings.xml").contains("<rPr>"));
        let slides = encode("pptx", "# Report\n\n- Findings\n", "Report", None).unwrap();
        assert!(part(&slides, "ppt/slides/slide1.xml").contains("Report"));
    }
}
