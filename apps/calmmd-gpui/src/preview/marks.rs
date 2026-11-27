use crate::theme;
use calmmd_core::core::markdown::marks::{marks, HIGHLIGHT_ALPHA};
use gpui_kit::{base::text::MarkdownExtensions, Hsla, Rgba};

pub(crate) const DEFAULT_COLOR: &str = "rgba(250, 204, 21, 0.4)";

use markdown::{mdast::Node, to_mdast, ParseOptions};
use std::ops::Range;

/// Prepare the text passed to GPUI's native Markdown renderer.
/// Only normalized highlight tags are passed through as HTML. Retain source
/// offsets for selections, search results, and task toggles.
#[derive(Default)]
pub(crate) struct RenderSource {
    pub markdown: String,
    substitutions: Vec<(Range<usize>, Range<usize>)>,
}

impl RenderSource {
    pub fn new(source: &str) -> Self {
        let mut result = Self::default();
        if !source.contains("==") && !source.contains('<') {
            result.markdown = source.to_owned();
            return result;
        }
        let mut cursor = 0;
        if let Ok(tree) = parse(source) {
            collect(&tree, source, false, &mut cursor, &mut result);
        } else {
            result.escape_html(source, &mut cursor, 0..source.len());
        }
        result.markdown.push_str(&source[cursor..]);
        result
    }

    fn push(&mut self, source: &str, cursor: &mut usize, range: Range<usize>, replacement: &str) {
        self.markdown.push_str(&source[*cursor..range.start]);
        let position = self.markdown.len();
        self.markdown.push_str(replacement);
        *cursor = range.end;
        self.substitutions
            .push((position..self.markdown.len(), range));
    }

    fn escape_html(&mut self, source: &str, cursor: &mut usize, range: Range<usize>) {
        for (offset, _) in source[range.clone()].match_indices('<') {
            let start = range.start + offset;
            self.push(source, cursor, start..start + 1, "&lt;");
        }
    }

    pub fn original(&self, range: Range<usize>) -> Range<usize> {
        self.convert(range, false)
    }

    pub fn rendered(&self, range: Range<usize>) -> Range<usize> {
        self.convert(range, true)
    }

    fn convert(&self, range: Range<usize>, to_rendered: bool) -> Range<usize> {
        let convert = |position, end| {
            let mut from_end = 0;
            let mut to_end = 0;
            for (rendered, source) in &self.substitutions {
                let (from, to) = if to_rendered {
                    (source, rendered)
                } else {
                    (rendered, source)
                };
                if position <= from.start {
                    break;
                }
                if position < from.end {
                    return if end { to.end } else { to.start };
                }
                from_end = from.end;
                to_end = to.end;
            }
            to_end + position - from_end
        };
        convert(range.start, false)..convert(range.end, true)
    }
}

/// Use these extensions only with the prepared RenderSource. GPUI needs its
/// inline HTML grammar to turn the safe mark tags into native text styles.
pub(super) fn render_extensions() -> MarkdownExtensions {
    MarkdownExtensions::default().frontmatter().raw_html(true)
}

fn collect(node: &Node, source: &str, inline: bool, cursor: &mut usize, out: &mut RenderSource) {
    if let Node::Html(html) = node {
        let Some(pos) = &html.position else { return };
        let range = pos.start.offset..pos.end.offset;
        match inline.then(|| mark_tag(&html.value)).flatten() {
            Some(Some(color)) => out.push(source, cursor, range, &render_tag(color)),
            Some(None) => out.push(source, cursor, range, "</mark>"),
            None => out.escape_html(source, cursor, range),
        }
    } else if let Node::Text(text) = node {
        let Some(pos) = &text.position else { return };
        let Some(raw) = source.get(pos.start.offset..pos.end.offset) else {
            return;
        };
        for mark in marks(raw) {
            let base = pos.start.offset;
            out.push(
                source,
                cursor,
                base + mark.whole.start..base + mark.body.start,
                &render_tag(highlight_color(mark.color)),
            );
            out.push(
                source,
                cursor,
                base + mark.body.end..base + mark.whole.end,
                "</mark>",
            );
        }
    } else if let Some(children) = node.children() {
        let inline = inline
            || matches!(
                node,
                Node::Paragraph(_) | Node::Heading(_) | Node::TableCell(_)
            );
        for child in children {
            collect(child, source, inline, cursor, out);
        }
    }
}

pub(crate) fn parse(source: &str) -> Result<Node, markdown::message::Message> {
    let mut options = ParseOptions::gfm();
    options.constructs.frontmatter = true;
    options.constructs.math_flow = true;
    options.constructs.math_text = true;
    to_mdast(source, &options)
}

pub(crate) fn highlight_color(rgb: Option<u32>) -> Hsla {
    rgb.map_or_else(default_color, |rgb| {
        gpui_kit::rgba(rgb << 8 | u32::from(HIGHLIGHT_ALPHA)).into()
    })
}

// GPUI accepts hexadecimal colors on marks. Keep Tauri's rgba syntax in the
// original document and convert only this rendering copy.
fn render_tag(color: Hsla) -> String {
    let Rgba { r, g, b, a } = color.into();
    let byte = |value: f32| (value * 255.).round() as u8;
    format!(
        "<mark color=\"#{:02x}{:02x}{:02x}{:02x}\">",
        byte(r),
        byte(g),
        byte(b),
        byte(a)
    )
}

pub(crate) fn mark_tag(tag: &str) -> Option<Option<Hsla>> {
    let tag = tag.trim();
    if tag.eq_ignore_ascii_case("</mark>") {
        return Some(None);
    }
    let tag = tag.strip_prefix("<mark")?.strip_suffix('>')?;
    if tag.contains('>') || tag.contains('<') || tag.ends_with('/') {
        return None;
    }
    if !tag.is_empty() && !tag.starts_with(char::is_whitespace) {
        return None;
    }
    let color = quoted_attribute(tag, "color")
        .and_then(|value| Rgba::try_from(value).ok().map(Into::into))
        .or_else(|| {
            quoted_attribute(tag, "style").and_then(|style| {
                style.split(';').find_map(|decl| {
                    let (key, value) = decl.split_once(':')?;
                    matches!(key.trim(), "background" | "background-color")
                        .then(|| {
                            theme::css_color(value)
                                .or_else(|| Rgba::try_from(value.trim()).ok().map(Into::into))
                        })
                        .flatten()
                })
            })
        });
    Some(Some(color.unwrap_or_else(default_color)))
}

fn quoted_attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut attrs = tag.trim_start();
    while let Some((key, tail)) = attrs.split_once('=') {
        let tail = tail.trim_start();
        let quote = tail.chars().next().filter(|ch| matches!(ch, '"' | '\''))?;
        let (value, rest) = tail[1..].split_once(quote)?;
        if key.trim().eq_ignore_ascii_case(name) {
            return Some(value);
        }
        attrs = rest.trim_start();
    }
    None
}

pub(crate) fn default_color() -> Hsla {
    theme::css_color(DEFAULT_COLOR).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::base::text::editor_host::{parse_markdown, BlockNode, TextMark};
    use std::sync::Arc;

    #[test]
    fn colored_highlights_become_native_text_marks() {
        let source = "This note ==demonstrates=={#facc15} inline math and ==search=={#60a5fa}.";
        let rendered = RenderSource::new(source);
        let blocks = parse_markdown(&rendered.markdown, Arc::new(render_extensions())).unwrap();
        let [BlockNode::Paragraph(paragraph)] = blocks.as_slice() else {
            panic!("expected one paragraph, got {blocks:?}");
        };
        let text: String = paragraph.children().iter().map(|run| run.text()).collect();
        assert_eq!(text, "This note demonstrates inline math and search.");
        for (word, rgb) in [("demonstrates", 0xfacc15), ("search", 0x60a5fa)] {
            let run = paragraph
                .children()
                .iter()
                .find(|run| run.text() == word)
                .unwrap();
            let expected = TextMark::default().highlight(highlight_color(Some(rgb)));
            assert_eq!(run, &run.clone().marks(vec![(0..word.len(), expected)]));

            let start = rendered.markdown.find(word).unwrap();
            assert_eq!(&source[rendered.original(start..start + word.len())], word);
        }
    }

    #[test]
    fn document_html_stays_literal_beside_a_highlight() {
        let source = "See ==text== and <img src=\"https://example.invalid/pixel.png\">.";
        let rendered = RenderSource::new(source);
        let blocks = parse_markdown(&rendered.markdown, Arc::new(render_extensions())).unwrap();
        let [BlockNode::Paragraph(paragraph)] = blocks.as_slice() else {
            panic!("expected one paragraph, got {blocks:?}");
        };
        assert!(paragraph
            .children()
            .iter()
            .all(|run| run.as_image().is_none()));
        let text: String = paragraph.children().iter().map(|run| run.text()).collect();
        assert_eq!(
            text,
            "See text and <img src=\"https://example.invalid/pixel.png\">."
        );
    }
}
