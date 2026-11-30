use super::*;
use calmmd_core::core::paths::basename;
use gpui_kit::{
    assets::IconName,
    component::{Sizable, TitleBar},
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
        (None, None) => tr(cx, "Open Tabs").to_owned(),
    };
    let tab_state = view.state.clone();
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

    let search = search_toggle_button(
        Button::new("titlebar-search-button")
            .icon(IconName::Search)
            .small(),
        view.search_bar.read(cx).is_visible(cx),
        cx,
    )
    .tooltip(tr(cx, "Search"))
    .accessibility_label(tr(cx, "Search"))
    .on_click({
        let bar = view.search_bar.clone();
        move |_, window, cx| bar.update(cx, |bar, cx| bar.toggle(None, window, cx))
    });
    let tabs = Button::new("titlebar-open-tabs")
        .custom(ButtonCustomVariant::new(cx))
        .small()
        .compact()
        .w_full()
        .min_w(px(0.))
        .pl_8()
        .tooltip(tr(cx, "Open Tabs"))
        .accessibility_label(tr(cx, "Open Tabs"))
        .child(
            div()
                .h_flex()
                .group_hover("titlebar-document", move |style| {
                    style.text_color(on_accent(accent))
                })
                .min_w(px(0.))
                .items_center()
                .gap_2()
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
        .floating_dropdown(move |mut menu, _, cx| {
            let state = tab_state.read(cx);
            let active = state.active_tab_key();
            if state.tabs().is_empty() {
                return menu.label(tr(cx, "No open tabs"));
            }
            for key in state.tabs() {
                menu = menu.menu_with_check(
                    state.tab_label(key),
                    active.as_ref() == Some(key),
                    files::select_tab(key.clone()),
                );
            }
            menu
        })
        .match_trigger_width();
    let quick = div()
        .id("titlebar-document-group")
        .group("titlebar-document")
        .relative()
        .w_full()
        .min_w_0()
        .rounded_md()
        .bg(background)
        .hover(move |style| style.bg(accent))
        .border_1()
        .border_color(border)
        .child(tabs)
        .child(
            div()
                .id("titlebar-search-hitbox")
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(1.))
                .occlude()
                .h_flex()
                .items_center()
                .child(search),
        );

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
                .on_click(|_, window, cx| parity::open_command_palette(true, window, cx)),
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
    let right = right
        .when(!read_only && can_fit_modes(window), |row| {
            row.child(div().w(px(1.)).h_5().bg(border))
        })
        .child(
            Button::new("titlebar-research")
                .icon(IconName::MessageSquarePlus)
                .tooltip(tr(cx, "Research"))
                .accessibility_label(tr(cx, "Research"))
                .toggled(view.research_open)
                .ghost()
                .compact()
                .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleResearch), cx)),
        )
        .child(
            Button::new("titlebar-research-history")
                .icon(tabler!("layout-sidebar-right"))
                .tooltip(tr(cx, "Chat history"))
                .accessibility_label(tr(cx, "Chat history"))
                .toggled(view.research_history_open)
                .ghost()
                .compact()
                .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleResearchHistory), cx)),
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
