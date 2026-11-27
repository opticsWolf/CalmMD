//! Native Markdown preview extensions for CalmMD.
//!
//! GPUI's text view parses Markdown itself and never creates a browser DOM, so
//! DOMPurify is not part of this path. CalmMD-specific syntax is handled with
//! native plugins instead of injected HTML/JavaScript.

mod diagram_render;
pub(crate) mod math;
pub(crate) mod marks;
pub(crate) use marks::RenderSource;

use crate::locale::tr;
use crate::{platform::Platform, state::WorkspaceState};
use gpui_kit::{
    base::StyledExt,
    component::{
        button::Button,
        label::Label,
        text::{
            markdown_ast, MarkdownExtensions, MarkdownNode, MarkdownParseContext, MarkdownPlugin,
            TextView,
        },
        theme::Theme,
    },
    px, Entity, IntoElement, ParentElement, SharedString, Styled, Window,
};
use std::sync::Arc;

fn is_page_break(source: Option<&str>) -> bool {
    source
        .map(|line| {
            let line = line.trim();
            line.eq_ignore_ascii_case("---pagebreak---")
                || line.eq_ignore_ascii_case("\\pagebreak")
                || line.eq_ignore_ascii_case("\\newpage")
                || line.eq_ignore_ascii_case("<!-- pagebreak -->")
        })
        .unwrap_or(false)
}

fn embed_kind(url: &str) -> Option<&'static str> {
    let lower = url.to_ascii_lowercase();
    if lower.contains("youtu.be/")
        || lower.contains("youtube.com/")
        || lower.contains("youtube-nocookie.com/")
    {
        Some("youtube")
    } else if lower.contains("vimeo.com/") || lower.contains("player.vimeo.com/") {
        Some("vimeo")
    } else if [".mp4", ".webm", ".m4v", ".mov", ".ogv", ".ogg"]
        .iter()
        .any(|ext| {
            lower
                .split('?')
                .next()
                .is_some_and(|path| path.ends_with(ext))
        })
    {
        Some("video")
    } else {
        None
    }
}

fn embed_page_url(url: &str) -> String {
    if embed_kind(url) == Some("video") {
        url.to_owned()
    } else {
        // Native views never load a third-party player without an explicit click.
        url.to_owned()
    }
}

struct MermaidPlugin;

impl MarkdownPlugin for MermaidPlugin {
    fn is_block(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "calmmd-mermaid"
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let markdown_ast::Node::Code(code) = node else {
            return None;
        };
        if code.lang.as_deref()?.eq_ignore_ascii_case("mermaid") {
            Some(
                MarkdownNode::new(self.name(), code.value.clone())
                    .text(code.value.clone())
                    .markdown(cx.node_source(node).unwrap_or(&code.value).to_owned()),
            )
        } else {
            None
        }
    }

    fn render(
        &self,
        node: &MarkdownNode,
        _window: &mut Window,
        cx: &mut gpui_kit::App,
    ) -> impl IntoElement {
        let source = node.data::<String>().cloned().unwrap_or_default();
        let id = gpui_kit::SharedString::from(format!("mermaid-preview:{:?}", node.source_range()));
        if let Some(graph) = crate::diagrams::Graph::parse(&source) {
            if let Some(rendered) = diagram_render::render(&graph, id, cx) {
                return rendered;
            }
        }
        gpui_kit::div()
            .v_flex()
            .gap_1()
            .p_2()
            .child(Label::new(tr(cx, "Mermaid source for this diagram")))
            .child(Label::new(source))
            .into_any_element()
    }
}

struct EmbedPlugin {
    platform: Arc<dyn Platform>,
}

impl MarkdownPlugin for EmbedPlugin {
    fn name(&self) -> &str {
        "calmmd-embed"
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        _cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let markdown_ast::Node::Image(image) = node else {
            return None;
        };
        embed_kind(&image.url)?;
        let label = if image.alt.is_empty() {
            "Video".to_owned()
        } else {
            image.alt.clone()
        };
        Some(
            MarkdownNode::new(self.name(), (image.url.clone(), label.clone()))
                .text(label)
                .markdown(image.url.clone()),
        )
    }

    fn render(
        &self,
        node: &MarkdownNode,
        _window: &mut Window,
        cx: &mut gpui_kit::App,
    ) -> impl IntoElement {
        let (url, label) = node
            .data::<(String, String)>()
            .cloned()
            .unwrap_or_else(|| (String::new(), "Video".into()));
        let platform = self.platform.clone();
        Button::new(SharedString::from(format!("embed:{url}")))
            .label(format!("▶ {label} · {}", tr(cx, "opens externally")))
            .on_click(move |_, _, cx| platform.open_url(&embed_page_url(&url), cx))
    }
}

struct PageBreakPlugin;

impl MarkdownPlugin for PageBreakPlugin {
    fn is_block(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "calmmd-page-break"
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        if !matches!(node, markdown_ast::Node::ThematicBreak(_)) {
            return None;
        }
        if !is_page_break(cx.node_source(node)) {
            return None;
        }
        Some(MarkdownNode::new(self.name(), ()).text("Page break"))
    }

    fn render(
        &self,
        _node: &MarkdownNode,
        _window: &mut Window,
        cx: &mut gpui_kit::App,
    ) -> impl IntoElement {
        gpui_kit::div()
            .h_flex()
            .items_center()
            .gap(px(6.0))
            .child(
                gpui_kit::div()
                    .h(px(1.0))
                    .flex_1()
                    .bg(gpui_kit::rgb(0x8c909a)),
            )
            .child(Label::new(tr(cx, "page break")))
            .child(
                gpui_kit::div()
                    .h(px(1.0))
                    .flex_1()
                    .bg(gpui_kit::rgb(0x8c909a)),
            )
    }
}

struct WikiLinkPlugin {
    state: Entity<WorkspaceState>,
}

impl MarkdownPlugin for WikiLinkPlugin {
    fn name(&self) -> &str {
        "calmmd-wiki-link"
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        _cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let markdown_ast::Node::Text(text) = node else {
            return None;
        };
        let value = text.value.trim();
        let inner = value.strip_prefix("[[")?.strip_suffix("]]")?;
        if inner.is_empty() {
            return None;
        }
        Some(
            MarkdownNode::new(self.name(), inner.to_owned())
                .text(inner.to_owned())
                .markdown(value.to_owned()),
        )
    }

    fn render(
        &self,
        node: &MarkdownNode,
        _window: &mut Window,
        _cx: &mut gpui_kit::App,
    ) -> impl IntoElement {
        let target = node.data::<String>().cloned().unwrap_or_default();
        let state = self.state.clone();
        Button::new(SharedString::from(format!("wiki:{target}")))
            .label(target.clone())
            .on_click(move |_, window, cx| {
                state.update(cx, |state, cx| state.open_wiki_link(&target, window, cx));
            })
    }
}

/// CalmMD renders front matter as a quiet source block, matching the webview preview instead of
/// Kit's description-list presentation.
struct FrontmatterCard;

impl MarkdownPlugin for FrontmatterCard {
    fn name(&self) -> &str {
        "frontmatter"
    }

    fn is_block(&self) -> bool {
        true
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let markdown_ast::Node::Yaml(yaml) = node else {
            return None;
        };
        let source = cx.node_source(node).unwrap_or(&yaml.value).trim();
        Some(
            MarkdownNode::new(self.name(), source.to_owned())
                .text(source.to_owned())
                .markdown(source.to_owned()),
        )
    }

    fn render(
        &self,
        node: &MarkdownNode,
        _window: &mut Window,
        cx: &mut gpui_kit::App,
    ) -> impl IntoElement {
        let text = node.data::<String>().cloned().unwrap_or_default();
        let theme = Theme::global(cx);
        gpui_kit::div()
            .v_flex()
            .p(px(10.0))
            .rounded_md()
            .border_l_2()
            .border_color(theme.accent)
            .bg(theme.muted)
            .child(Label::new(text).text_color(theme.muted_foreground))
    }
}

/// Builds the Markdown extension registry used by the preview.
pub fn extensions(
    state: Entity<WorkspaceState>,
    platform: Arc<dyn Platform>,
) -> MarkdownExtensions {
    let mut extensions = marks::render_extensions()
        .plugin(FrontmatterCard)
        .plugin(math::BlockMath)
        .plugin(math::InlineMath)
        .plugin(MermaidPlugin)
        .plugin(EmbedPlugin { platform })
        .plugin(PageBreakPlugin)
        .plugin(WikiLinkPlugin { state });

    for name in ["note", "tip", "important", "warning", "caution"] {
        extensions = extensions.block_surface(name, move |_window, cx| {
            let color: gpui_kit::Hsla = match name {
                "tip" => gpui_kit::rgb(0x2f8a4a).into(),
                "important" => gpui_kit::rgb(0x7c4dcc).into(),
                "warning" => gpui_kit::rgb(0xb7791f).into(),
                "caution" => gpui_kit::rgb(0xc2412d).into(),
                _ => gpui_kit::rgb(0x2f6fd6).into(),
            };
            gpui_kit::div()
                .v_flex()
                .p(px(10.0))
                .rounded_md()
                .border_l_2()
                .border_color(color)
                .bg(Theme::global(cx).muted)
                .child(Label::new(tr(cx, &name.to_uppercase()).to_owned()))
        });
    }
    extensions
}

pub(crate) fn inline_code_tint(cx: &gpui_kit::App) -> gpui_kit::Hsla {
    Theme::global(cx).accent.opacity(0.12)
}

pub(crate) fn inline_code_style(cx: &gpui_kit::App) -> gpui_kit::StyleRefinement {
    gpui_kit::StyleRefinement::default()
        .bg(inline_code_tint(cx))
        .px(px(2.))
        .py(px(0.))
        .rounded_sm()
}

/// Renders a note with native GPUI elements and no browser HTML parsing.
pub fn view(
    text: &str,
    state: Entity<WorkspaceState>,
    platform: Arc<dyn Platform>,
    cx: &gpui_kit::App,
) -> TextView {
    view_with_id("calmmd-preview", text, state, platform, cx)
}

pub fn view_with_id(
    id: impl Into<gpui_kit::ElementId>,
    text: &str,
    state: Entity<WorkspaceState>,
    platform: Arc<dyn Platform>,
    cx: &gpui_kit::App,
) -> TextView {
    TextView::markdown(id, RenderSource::new(text).markdown)
        .inline_code_style(inline_code_style(cx))
        .markdown_extensions(extensions(state, platform))
        .selectable(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_calm_page_break_markers() {
        assert!(is_page_break(Some("---pagebreak---")));
        assert!(is_page_break(Some("\\newpage")));
        assert!(is_page_break(Some("<!-- pagebreak -->")));
        assert!(!is_page_break(Some("---")));
    }

    #[test]
    fn recognises_embed_urls_without_network_access() {
        assert_eq!(embed_kind("https://youtu.be/abc123"), Some("youtube"));
        assert_eq!(embed_kind("https://vimeo.com/123"), Some("vimeo"));
        assert_eq!(embed_kind("clip.mp4"), Some("video"));
        assert_eq!(embed_kind("https://example.com/note.md"), None);
    }

}
