use super::*;
use gpui_kit::{assets::IconName, component::Icon};

const FOLDER: &[u8] = include_bytes!("../../assets/tabler/folder.svg");
const FOLDER_OPEN: &[u8] = include_bytes!("../../assets/tabler/folder-open.svg");
#[cfg(feature = "okfgraph-library")]
const DATABASE: &[u8] = include_bytes!("../../assets/tabler/database.svg");
const MARKDOWN: &[u8] = include_bytes!("../../assets/tabler/markdown.svg");
const TEXT: &[u8] = include_bytes!("../../assets/tabler/file-type-txt.svg");
const PDF: &[u8] = include_bytes!("../../assets/tabler/file-type-pdf.svg");
const WORD: &[u8] = include_bytes!("../../assets/tabler/file-type-doc.svg");
const SHEET: &[u8] = include_bytes!("../../assets/tabler/file-type-xls.svg");
const SLIDES: &[u8] = include_bytes!("../../assets/tabler/file-type-ppt.svg");
const FILE: &[u8] = include_bytes!("../../assets/tabler/file-text.svg");

pub(super) fn supported(path: &str) -> bool {
    #[cfg(feature = "okfgraph-library")]
    {
        calmmd_core::core::library::SourceFormat::of(Path::new(path)).is_some()
    }
    #[cfg(not(feature = "okfgraph-library"))]
    {
        calmmd_core::core::paths::is_markdown_path(path) || viewer::Format::of(path).is_some()
    }
}

fn glyph(data: &[u8], color: Hsla) -> Svg {
    svg()
        .data(data)
        .size(px(16.))
        .flex_shrink_0()
        .text_color(color)
}

pub(super) fn folder(open: bool, cx: &App) -> Svg {
    glyph(
        if open { FOLDER_OPEN } else { FOLDER },
        Theme::global(cx).accent,
    )
}

#[cfg(feature = "okfgraph-library")]
pub(super) fn database(cx: &App) -> Svg {
    glyph(DATABASE, Theme::global(cx).accent)
}

pub(super) fn file(path: &str, cx: &App) -> Svg {
    let (data, hue) = file_type(path);
    let theme = Theme::global(cx);
    let base: Hsla = rgb(hue).into();
    let color = base
        .blend(theme.accent.opacity(0.22))
        .blend(theme.foreground.opacity(0.15));
    glyph(data, color)
}

pub(super) fn menu_file(path: &str) -> Icon {
    Icon::default().data(file_type(path).0)
}

pub(super) fn menu_action(name: IconName) -> Icon {
    match name {
        IconName::FolderOpen => Icon::default().data(FOLDER_OPEN),
        IconName::SquareArrowOutUpRight => tabler!("arrow-up-right"),
        IconName::ExternalLink => tabler!("external-link"),
        IconName::Copy => tabler!("copy"),
        IconName::Pencil => tabler!("pencil"),
        IconName::Trash => tabler!("trash"),
        IconName::Bookmark | IconName::BookmarkCheck => tabler!("bookmark"),
        IconName::FilePlus => tabler!("file-plus"),
        IconName::FolderPlus => tabler!("folder-plus"),
        IconName::FolderInput => tabler!("folder-symlink"),
        #[cfg(feature = "okfgraph-library")]
        IconName::Database => Icon::default().data(DATABASE),
        _ => Icon::new(name),
    }
}

fn file_type(path: &str) -> (&'static [u8], u32) {
    match Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "md" | "markdown" | "mdx" | "mkd" | "mdown" => (MARKDOWN, 0x7e57c2),
        "txt" | "text" | "rst" => (TEXT, 0x487390),
        "pdf" => (PDF, 0xd54c58),
        "doc" | "docx" => (WORD, 0x3579d2),
        "xls" | "xlsx" | "xlsb" | "ods" => (SHEET, 0x27845b),
        "ppt" | "pptx" => (SLIDES, 0xc8692f),
        _ => (FILE, 0x63758f),
    }
}
