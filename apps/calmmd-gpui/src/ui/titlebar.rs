use super::*;
use calmmd_core::core::paths::basename;
use gpui_kit::{
    assets::IconName,
    component::{Icon, Sizable, TitleBar},
};

pub(super) fn window_options() -> WindowOptions {
    WindowOptions {
        #[cfg(target_os = "linux")]
        window_decorations: Some(WindowDecorations::Client),
        ..TitleBar::window_options()
    }
}

#[cfg(not(target_os = "macos"))]
pub(super) fn can_fit_menus(window: &Window) -> bool {
    window.viewport_size().width >= px(900.)
}

pub(super) fn can_fit_modes(window: &Window) -> bool {
    window.viewport_size().width >= px(560.)
}

pub(super) fn render(view: &AppView, window: &Window, cx: &mut Context<AppView>) -> TitleBar {
    let theme = Theme::global(cx);
    let (background, border, selection, accent) =
        (theme.muted, theme.border, theme.selection, theme.accent);
    let foreground = theme.foreground;
    let state = view.state.read(cx);
    let read_only = state.active_viewer().is_some();
    let title = state
        .active_viewer()
        .or_else(|| state.active())
        .map(basename);
    let workspace = state.active_root().map(basename);
    let context = match (title, workspace) {
        (Some(title), Some(workspace)) => format!("{title} · {workspace}"),
        (Some(title), None) => title,
        (None, Some(workspace)) => workspace,
        (None, None) => tr(cx, "Search").to_owned(),
    };
    let quick_action = "Search";
    let sidebar_label = tr(
        cx,
        if view.sidebar_open {
            "Hide Sidebar"
        } else {
            "Show Sidebar"
        },
    );

    // Interactive groups mask the caption hitbox so Windows routes their clicks to GPUI.
    let left = div()
        .id("titlebar-left")
        .occlude()
        .h_flex()
        .h_full()
        .items_center()
        .gap_2()
        .flex_shrink_0()
        .child(
            Button::new("titlebar-sidebar")
                .icon(IconName::PanelLeft)
                .tooltip(sidebar_label)
                .accessibility_label(sidebar_label)
                .toggled(view.sidebar_open)
                .ghost()
                .compact()
                .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleSidebar), cx)),
        );
    #[cfg(not(target_os = "macos"))]
    let left = left.when(can_fit_menus(window), |left| {
        let width = if tr(cx, "File") == "File" { 334. } else { 410. };
        left.child(
            div()
                .w(px(width))
                .h_full()
                .pt(px(3.))
                .child(view.menu.clone()),
        )
    });

    let quick = Button::new("titlebar-quick-open")
        .ghost()
        .small()
        .compact()
        .w_full()
        .min_w(px(0.))
        .bg(background)
        .border_1()
        .border_color(border)
        .accessibility_label(tr(cx, quick_action))
        .tooltip(tr(cx, quick_action))
        .child(
            div()
                .h_flex()
                .w_full()
                .min_w(px(0.))
                .gap_2()
                .justify_center()
                .items_center()
                .child(Icon::new(IconName::Search).size(px(15.)).flex_shrink_0())
                .child(
                    div()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(context),
                )
                .when(state.dirty(), |row| {
                    row.child(div().size(px(6.)).flex_shrink_0().rounded_full().bg(accent))
                }),
        )
        .on_click({
            let bar = view.search_bar.clone();
            move |_, window, cx| bar.update(cx, |bar, cx| bar.open(None, window, cx))
        });

    let right = div()
        .id("titlebar-right")
        .occlude()
        .h_flex()
        .items_center()
        .gap_2()
        .flex_shrink_0()
        .pr_2()
        .child(
            Button::new("titlebar-commands")
                .icon(IconName::Command)
                .tooltip(tr(cx, "Command Palette"))
                .accessibility_label(tr(cx, "Command Palette"))
                .ghost()
                .compact()
                .on_click(|_, window, cx| window.dispatch_action(Box::new(CommandPalette), cx)),
        )
        .when(!read_only && can_fit_modes(window), |right| {
            right.child(
                div()
                    .border_l_1()
                    .border_color(border)
                    .pl_2()
                    .child(view.mode_switch(selection, cx)),
            )
        });
    #[cfg(feature = "research-agent")]
    let right = right.child(
        Button::new("titlebar-research")
            .icon(IconName::MessageSquarePlus)
            .tooltip(tr(cx, "Research"))
            .accessibility_label(tr(cx, "Research"))
            .toggled(view.research_open)
            .ghost()
            .compact()
            .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleResearch), cx)),
    );

    TitleBar::new()
        .bg(background)
        .text_color(foreground)
        .border_color(border)
        .on_close_window(|_, window, cx| window.dispatch_action(Box::new(CloseWindow), cx))
        .child(
            div()
                .h_flex()
                .size_full()
                .min_w(px(0.))
                .text_sm()
                .items_center()
                .child(left)
                .child(div().flex_1().min_w(px(16.)))
                .child(
                    div()
                        .id("titlebar-search")
                        .occlude()
                        .flex_1()
                        .flex_basis(px(380.))
                        .min_w(px(48.))
                        .max_w(px(480.))
                        .child(quick),
                )
                .child(div().flex_1().min_w(px(16.)))
                .child(right),
        )
}
