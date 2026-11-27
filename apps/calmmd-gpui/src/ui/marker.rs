use super::*;
use calmmd_core::core::markdown::marks::{marks, rgb_color, HIGHLIGHT_ALPHA};
use markdown::mdast::Node;
use std::ops::Range;

const COLORS: &[(&str, u32)] = &[
    ("Yellow", 0xfacc15),
    ("Green", 0x4ade80),
    ("Blue", 0x60a5fa),
    ("Pink", 0xf472b6),
    ("Purple", 0xa78bfa),
    ("Orange", 0xfb923c),
];

#[derive(Clone, Copy)]
enum Highlight {
    Default,
    Color(u32),
    Remove,
}

#[derive(Clone)]
struct Target {
    view: Entity<AppView>,
    input: Entity<gpui_kit::component::input::EditorState>,
    document: Option<String>,
    source: SharedString,
    selection: Range<usize>,
}

pub(super) fn palette(view: Entity<AppView>, window: &mut Window, cx: &mut App) {
    let Some(input) = input_for_edit(&view, window, cx) else {
        return;
    };
    let editor = input.read(cx);
    let target = Target {
        view: view.clone(),
        input: input.clone(),
        document: view.read(cx).state.read(cx).active_tab_key(),
        source: editor.value(),
        selection: editor.selected_range(),
    };
    let custom = cx.new(|cx| InputState::new(window, cx).default_value("#facc15"));
    let invalid = cx.new(|_| false);
    window.open_dialog(cx, move |dialog, _, cx| {
        let swatches = COLORS.iter().map(|&(name, rgb)| {
            let target = target.clone();
            Button::new(("marker-color", rgb as usize))
                .label(tr(cx, name))
                .bg(gpui_kit::rgba(rgb << 8 | u32::from(HIGHLIGHT_ALPHA)))
                .on_click(move |_, window, cx| target.finish(Highlight::Color(rgb), window, cx))
        });
        let default = target.clone();
        let remove = target.clone();
        let apply = target.clone();
        let value = custom.clone();
        let error = invalid.clone();
        dialog
            .title(tr(cx, "Highlight"))
            .child(
                div()
                    .v_flex()
                    .gap_3()
                    .child(
                        div()
                            .h_flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                Button::new("marker-default")
                                    .label(tr(cx, "Default"))
                                    .on_click(move |_, window, cx| {
                                        default.finish(Highlight::Default, window, cx)
                                    }),
                            )
                            .children(swatches),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&custom)))
                            .child(
                                Button::new("marker-custom")
                                    .label(tr(cx, "Apply Color"))
                                    .on_click(move |_, window, cx| {
                                        if let Some(rgb) = rgb_color(value.read(cx).value().trim())
                                        {
                                            apply.finish(Highlight::Color(rgb), window, cx);
                                        } else {
                                            error.update(cx, |error, cx| {
                                                *error = true;
                                                cx.notify();
                                            });
                                            window.refresh();
                                        }
                                    }),
                            ),
                    )
                    .when(*invalid.read(cx), |body| {
                        body.child(Label::new(tr(cx, "Enter a color like #facc15.")))
                    }),
            )
            .footer(
                Button::new("marker-remove")
                    .label(tr(cx, "Remove Highlight"))
                    .on_click(move |_, window, cx| remove.finish(Highlight::Remove, window, cx)),
            )
    });
}

impl Target {
    fn finish(&self, color: Highlight, window: &mut Window, cx: &mut App) {
        window.close_dialog(cx);
        let view = self.view.read(cx);
        if view.state.read(cx).active_tab_key() != self.document
            || self.input.read(cx).value() != self.source
        {
            return;
        }
        let Some((range, replacement, selected)) =
            format_highlights(&self.source, &self.selection, color)
        else {
            finish_format_action(&self.view, &self.input, window, cx);
            return;
        };
        self.input.update(cx, |editor, cx| {
            editor.set_selected_range(range, cx);
            editor.replace(replacement, window, cx);
            editor.set_selected_range(selected, cx);
        });
        sync_edit(&self.view, &self.input, window, cx);
        finish_format_action(&self.view, &self.input, window, cx);
    }
}

struct Change {
    whole: Range<usize>,
    body: Range<usize>,
}

fn format_highlights(
    source: &str,
    selection: &Range<usize>,
    color: Highlight,
) -> Option<(Range<usize>, String, Range<usize>)> {
    let node = crate::preview::marks::parse(source).ok()?;
    let mut changes = Vec::new();
    collect_changes(&node, source, selection, color, &mut changes);
    let affected = changes.first()?.whole.start..changes.last()?.whole.end;
    let mut result = String::new();
    let mut cursor = affected.start;
    let mut selection_start = None;
    let mut selection_end = affected.start;
    for change in changes {
        result.push_str(&source[cursor..change.whole.start]);
        if !matches!(color, Highlight::Remove) {
            result.push_str("==");
        }
        selection_start.get_or_insert(affected.start + result.len());
        result.push_str(&source[change.body]);
        selection_end = affected.start + result.len();
        match color {
            Highlight::Default => result.push_str("=="),
            Highlight::Color(rgb) => result.push_str(&format!("=={{#{rgb:06x}}}")),
            Highlight::Remove => {}
        }
        cursor = change.whole.end;
    }
    Some((affected, result, selection_start?..selection_end))
}

fn collect_changes(
    node: &Node,
    source: &str,
    selection: &Range<usize>,
    color: Highlight,
    out: &mut Vec<Change>,
) {
    let Some(pos) = node.position() else { return };
    let base = pos.start.offset;
    let end = pos.end.offset;
    if end < selection.start || base > selection.end {
        return;
    }
    if matches!(node, Node::Text(_)) {
        let raw = &source[base..end];
        let mut cursor = base;
        for mark in marks(raw) {
            let whole = base + mark.whole.start..base + mark.whole.end;
            let body = base + mark.body.start..base + mark.body.end;
            collect_plain(source, cursor..whole.start, selection, color, out);
            cursor = whole.end;
            if touches(selection, &whole, &body) {
                out.push(Change { whole, body });
            }
        }
        collect_plain(source, cursor..end, selection, color, out);
    } else if let Some(children) = node.children() {
        let mut children = children.iter().peekable();
        while let Some(child) = children.next() {
            // Convert a previous CalmMD HTML marker when recoloring a plain run.
            let legacy = if let Node::Html(open) = child {
                let mut following = children.clone();
                match (following.next(), following.next()) {
                    (Some(Node::Text(body)), Some(Node::Html(close)))
                        if crate::preview::marks::mark_tag(&open.value)
                            .is_some_and(|color| color.is_some())
                            && crate::preview::marks::mark_tag(&close.value) == Some(None) =>
                    {
                        match (&open.position, &body.position, &close.position) {
                            (Some(open), Some(body), Some(close))
                                if open.end.offset == body.start.offset
                                    && close.start.offset == body.end.offset =>
                            {
                                let whole = open.start.offset..close.end.offset;
                                let body = body.start.offset..body.end.offset;
                                (!source[body.clone()].contains(['\n', '\r'])
                                    && touches(selection, &whole, &body))
                                .then_some(Change { whole, body })
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                }
            } else {
                None
            };
            if let Some(change) = legacy {
                out.push(change);
                children.next();
                children.next();
            } else {
                collect_changes(child, source, selection, color, out);
            }
        }
    }
}

fn touches(selection: &Range<usize>, whole: &Range<usize>, body: &Range<usize>) -> bool {
    if selection.is_empty() {
        body.start <= selection.start && selection.end <= body.end
    } else {
        whole.start < selection.end && whole.end > selection.start
    }
}

fn collect_plain(
    source: &str,
    region: Range<usize>,
    selection: &Range<usize>,
    color: Highlight,
    out: &mut Vec<Change>,
) {
    if matches!(color, Highlight::Remove) {
        return;
    }
    let start = region.start.max(selection.start);
    let end = region.end.min(selection.end);
    if start >= end {
        return;
    }
    let mut offset = start;
    for line in source[start..end].split_inclusive('\n') {
        let text = line.trim();
        if !text.is_empty() && !text.contains("==") {
            let begin = offset + line.len() - line.trim_start().len();
            let range = begin..begin + text.len();
            out.push(Change {
                whole: range.clone(),
                body: range,
            });
        }
        offset += line.len();
    }
}
