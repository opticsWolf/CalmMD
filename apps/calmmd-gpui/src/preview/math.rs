use gpui_kit::{
    component::text::{
        markdown_ast::Node, InlineElement, InlineRenderContext, MarkdownNode, MarkdownParseContext,
        MarkdownPlugin,
    },
    *,
};
use roxmltree::Node as XmlNode;

pub(super) struct InlineMath;
pub(super) struct BlockMath;

struct Formula {
    mathml: String,
}

impl Formula {
    fn parse(name: &str, tex: &str, source: &str, display: bool) -> MarkdownNode {
        let mathml = mordant::math::render_math(tex.trim(), display, "mathml")
            .map(|markup| markup.to_string())
            .unwrap_or_default();
        MarkdownNode::new(name, Self { mathml })
            .text(tex.to_owned())
            .markdown(source.to_owned())
    }

    fn element(node: &MarkdownNode, size: f32, color: Hsla) -> AnyElement {
        node.data::<Self>()
            .and_then(|formula| roxmltree::Document::parse(&formula.mathml).ok())
            .and_then(|doc| {
                let math = doc.descendants().find(|node| node.has_tag_name("math"))?;
                (!math.descendants().any(|node| node.has_tag_name("merror")))
                    .then(|| layout(math, size, color))
            })
            .unwrap_or_else(|| {
                div()
                    .text_size(px(size))
                    .text_color(color)
                    .child(node.as_text().to_string())
                    .into_any_element()
            })
    }
}

impl MarkdownPlugin for InlineMath {
    fn name(&self) -> &str {
        "calmmd-inline-math"
    }

    fn parse(&self, node: &Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let Node::InlineMath(math) = node else {
            return None;
        };
        Some(Formula::parse(
            self.name(),
            &math.value,
            cx.node_source(node)?,
            false,
        ))
    }

    fn render_inline(
        &self,
        node: &MarkdownNode,
        context: &InlineRenderContext,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<InlineElement> {
        Some(InlineElement::new(Formula::element(
            node,
            f32::from(context.font_size()),
            context.text_style().color,
        )))
    }
}

impl MarkdownPlugin for BlockMath {
    fn name(&self) -> &str {
        "calmmd-block-math"
    }

    fn is_block(&self) -> bool {
        true
    }

    fn parse(&self, node: &Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let source = cx.node_source(node)?;
        let tex = match node {
            Node::Math(math) => &math.value,
            Node::Code(code) if matches!(code.lang.as_deref(), Some("math" | "latex")) => {
                &code.value
            }
            Node::Paragraph(p) if source.trim_start().starts_with("$$") => {
                let [Node::InlineMath(math)] = p.children.as_slice() else {
                    return None;
                };
                &math.value
            }
            _ => return None,
        };
        Some(Formula::parse(self.name(), tex, source, true))
    }

    fn render(&self, node: &MarkdownNode, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let style = window.text_style();
        div()
            .w_full()
            .flex()
            .justify_center()
            .py(px(5.))
            .child(Formula::element(
                node,
                f32::from(style.font_size.to_pixels(window.rem_size())),
                style.color,
            ))
    }
}

/// A compact rendering for the text editor, whose lines accept text but
/// cannot host the richer inline MathML element used by the reader.
pub(crate) fn editable_text(tex: &str) -> String {
    let Ok(markup) = mordant::math::render_math(tex.trim(), false, "mathml") else {
        return "\u{25c7}".to_owned();
    };
    let Ok(doc) = roxmltree::Document::parse(&markup) else {
        return "\u{25c7}".to_owned();
    };
    let Some(math) = doc.descendants().find(|node| node.has_tag_name("math")) else {
        return "\u{25c7}".to_owned();
    };
    compact(math)
}

fn compact(node: XmlNode<'_, '_>) -> String {
    let name = node.tag_name().name();
    if matches!(name, "annotation" | "annotation-xml") {
        return String::new();
    }
    if name == "merror" {
        return "\u{25c7}".to_owned();
    }
    let values: Vec<_> = node
        .children()
        .filter(XmlNode::is_element)
        .map(compact)
        .collect();
    match (name, values.as_slice()) {
        ("mfrac", [a, b]) => format!("({a}\u{2044}{b})"),
        ("msqrt", _) => format!("\u{221a}({})", values.concat()),
        ("msup", [base, sup]) => format!("{base}{}", script(sup, true)),
        ("msub", [base, sub]) => format!("{base}{}", script(sub, false)),
        ("msubsup", [base, sub, sup]) => {
            format!("{base}{}{}", script(sub, false), script(sup, true))
        }
        ("mtr", _) => values.join(", "),
        ("mtable", _) => values.join("; "),
        (_, []) => node.text().unwrap_or_default().to_owned(),
        _ => values.concat(),
    }
}

fn script(text: &str, upper: bool) -> String {
    let glyphs = if upper {
        "⁰¹²³⁴⁵⁶⁷⁸⁹⁺⁻⁼⁽⁾"
    } else {
        "₀₁₂₃₄₅₆₇₈₉₊₋₌₍₎"
    };
    let rendered: Option<String> = text
        .chars()
        .map(|ch| {
            "0123456789+-=()"
                .find(ch)
                .and_then(|index| glyphs.chars().nth(index))
        })
        .collect();
    rendered.unwrap_or_else(|| format!("({text})"))
}

/// GPUI has no browser MathML layout engine. Use Mordant's parsed expression
/// to lay out common MathML structures as themed native elements.
fn layout(node: XmlNode<'_, '_>, size: f32, color: Hsla) -> AnyElement {
    let name = node.tag_name().name();
    let mut children = node
        .children()
        .filter(XmlNode::is_element)
        .filter(|child| !matches!(child.tag_name().name(), "annotation" | "annotation-xml"));
    let row = || {
        div()
            .flex()
            .items_center()
            .text_size(px(size))
            .text_color(color)
    };
    let column = || div().flex().flex_col().items_center();
    let small = size * 0.72;
    let item = |child, size| layout(child, size, color);
    let empty = || div().into_any_element();
    match name {
        "mi" | "mn" | "mo" | "mtext" | "ms" => {
            let text = node.text().unwrap_or_default().to_owned();
            let italic = name == "mi"
                && text.chars().count() == 1
                && node.attribute("mathvariant") != Some("normal");
            let mut token = row().font_family("Cambria Math").child(text);
            if italic {
                token = token.italic();
            }
            if name == "mo" {
                token = token.px(px(size * 0.07));
            }
            token.into_any_element()
        }
        "mfrac" => {
            let numerator = children
                .next()
                .map(|child| item(child, size * 0.84))
                .unwrap_or_else(empty);
            let denominator = children
                .next()
                .map(|child| item(child, size * 0.84))
                .unwrap_or_else(empty);
            let mut fraction = column()
                .gap(px(1.))
                .child(div().px(px(3.)).child(numerator));
            if node.attribute("linethickness") != Some("0px") {
                fraction = fraction.child(div().w_full().h(px(1.)).bg(color));
            }
            fraction
                .child(div().px(px(3.)).child(denominator))
                .into_any_element()
        }
        "msqrt" | "mroot" => {
            let mut radical = row();
            let radicand = if name == "mroot" {
                let base = children
                    .next()
                    .map(|child| item(child, size))
                    .unwrap_or_else(empty);
                if let Some(index) = children.next() {
                    radical = radical.child(column().justify_start().child(item(index, small)));
                }
                base
            } else {
                row()
                    .children(children.map(|child| item(child, size)))
                    .into_any_element()
            };
            radical
                .child(row().text_size(px(size * 1.2)).child("\u{221a}"))
                .child(
                    div()
                        .border_t_1()
                        .border_color(color)
                        .pr(px(2.))
                        .child(radicand),
                )
                .into_any_element()
        }
        "msub" | "msup" | "msubsup" => {
            let base = children
                .next()
                .map(|child| item(child, size))
                .unwrap_or_else(empty);
            let mut scripts = div().flex().flex_col().items_start();
            let first = children.next();
            let second = children.next();
            if let Some(sup) = if name == "msup" { first } else { second } {
                scripts = scripts.child(item(sup, small));
            }
            if let Some(sub) = first.filter(|_| name != "msup") {
                scripts = scripts.child(item(sub, small));
            }
            let expression = row().child(base);
            match name {
                "msub" => expression.child(scripts.self_end()),
                "msup" => expression.child(scripts.self_start()),
                _ => expression.child(scripts),
            }
            .min_h(px(size * 1.35))
            .into_any_element()
        }
        "munder" | "mover" | "munderover" => {
            let base = children
                .next()
                .map(|child| item(child, size))
                .unwrap_or_else(empty);
            let first = children.next();
            let upper = if name == "mover" {
                first
            } else {
                children.next()
            };
            let mut stack = column();
            if let Some(upper) = upper {
                stack = stack.child(item(upper, small));
            }
            stack = stack.child(base);
            if let Some(lower) = first.filter(|_| name != "mover") {
                stack = stack.child(item(lower, small));
            }
            stack.into_any_element()
        }
        "mtable" => {
            let rows: Vec<Vec<_>> = children
                .map(|row| row.children().filter(XmlNode::is_element).collect())
                .collect();
            let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
            row()
                .gap(px(size * 0.55))
                .children((0..columns).map(|index| {
                    column().gap(px(2.)).children(rows.iter().map(|row| {
                        div()
                            .min_h(px(size))
                            .children(row.get(index).map(|node| item(*node, size)))
                    }))
                }))
                .into_any_element()
        }
        "mspace" => {
            let width = node
                .attribute("width")
                .and_then(|width| width.strip_suffix("em"))
                .and_then(|width| width.parse::<f32>().ok())
                .unwrap_or(0.15);
            div().w(px(width.clamp(0., 4.) * size)).into_any_element()
        }
        _ => row()
            .children(children.map(|child| item(child, size)))
            .into_any_element(),
    }
}
