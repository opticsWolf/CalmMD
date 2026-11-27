//! CalmMD supports plain Obsidian highlights and an optional RGB color suffix.
//! In ==text=={#rrggbb}, the suffix stays outside the highlighted text.

use std::ops::Range;

pub const HIGHLIGHT_ALPHA: u8 = 0x59;

#[derive(Clone, Debug)]
pub struct Mark {
    pub whole: Range<usize>,
    pub body: Range<usize>,
    pub color: Option<u32>,
}

pub fn rgb_color(value: &str) -> Option<u32> {
    let hex = value.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

pub fn mark_color_suffix(tail: &str) -> Option<(u32, usize)> {
    let tag = tail.get(..9)?;
    let color = tag.strip_prefix('{')?.strip_suffix('}')?;
    Some((rgb_color(color)?, tag.len()))
}

fn escaped(text: &str, at: usize) -> bool {
    text[..at]
        .bytes()
        .rev()
        .take_while(|&byte| byte == b'\\')
        .count()
        % 2
        != 0
}

/// Parse a span starting at its opening delimiter. Ranges use UTF-8 bytes.
pub fn mark_at_start(text: &str) -> Option<Mark> {
    let tail = text.strip_prefix("==")?;
    let line_end = tail.find(['\r', '\n']).unwrap_or(tail.len());
    let close = tail[..line_end]
        .match_indices("==")
        .map(|(index, _)| index + 2)
        .find(|&index| !escaped(text, index))?;
    if close == 2 {
        return None;
    }
    let end = close + 2;
    let (color, width) =
        mark_color_suffix(&text[end..]).map_or((None, 0), |(color, width)| (Some(color), width));
    Some(Mark {
        whole: 0..end + width,
        body: 2..close,
        color,
    })
}

/// Find non-overlapping highlights in a Markdown text run. Callers skip
/// literal syntax nodes such as code.
pub fn marks(text: &str) -> impl Iterator<Item = Mark> + '_ {
    let mut offset = 0;
    std::iter::from_fn(move || loop {
        let start = offset + text[offset..].find("==")?;
        offset = start + 2;
        if escaped(text, start) {
            continue;
        }
        if let Some(mut mark) = mark_at_start(&text[start..]) {
            mark.whole = start..start + mark.whole.end;
            mark.body = start + mark.body.start..start + mark.body.end;
            offset = mark.whole.end;
            return Some(mark);
        }
    })
}
