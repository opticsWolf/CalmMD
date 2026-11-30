use super::*;
use gpui_kit::{
    assets::IconName,
    base::ElementExt as _,
    component::{input::InputEvent, menu::PopupMenu, popover::Popover, Icon, ThemeStyled as _},
    Animation,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

type MenuBuilder = Box<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;
type OpenChange = Box<dyn Fn(&bool, &mut Window, &mut App)>;

pub(super) trait FloatingDropdown {
    fn floating_dropdown(
        self,
        build: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> FloatingMenu;

    fn floating_dropdown_aligned(
        self,
        anchor: Anchor,
        build: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> FloatingMenu;
}

impl FloatingDropdown for Button {
    fn floating_dropdown(
        self,
        build: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> FloatingMenu {
        self.floating_dropdown_aligned(Anchor::TopLeft, build)
    }

    fn floating_dropdown_aligned(
        mut self,
        anchor: Anchor,
        build: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> FloatingMenu {
        let id = self
            .interactivity()
            .element_id
            .clone()
            .expect("floating dropdown triggers have an element ID");
        FloatingMenu {
            id,
            anchor,
            trigger: self,
            fill_width: false,
            match_width: false,
            open: None,
            build: Box::new(build),
            on_open_change: None,
        }
    }
}

#[derive(IntoElement)]
pub(super) struct FloatingMenu {
    id: ElementId,
    anchor: Anchor,
    trigger: Button,
    fill_width: bool,
    match_width: bool,
    open: Option<bool>,
    build: MenuBuilder,
    on_open_change: Option<OpenChange>,
}

impl FloatingMenu {
    pub(super) fn fill_width(mut self) -> Self {
        self.fill_width = true;
        self
    }

    pub(super) fn match_trigger_width(mut self) -> Self {
        self.fill_width = true;
        self.match_width = true;
        self
    }

    pub(super) fn open(mut self, open: bool) -> Self {
        self.open = Some(open);
        self
    }

    pub(super) fn on_open_change(
        mut self,
        callback: impl Fn(&bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_open_change = Some(Box::new(callback));
        self
    }
}

impl RenderOnce for FloatingMenu {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state =
            window.use_keyed_state((self.id.clone(), "floating-menu-state"), cx, |_, cx| {
                (
                    cx.focus_handle(),
                    Rc::new(RefCell::new(None::<Entity<PopupMenu>>)),
                    Rc::new(RefCell::new(None::<FocusHandle>)),
                )
            });
        let (focus, menu, previous_focus) = state.read(cx).clone();
        let capture_focus = previous_focus.clone();
        let restore = focus.clone();
        let menu_id = self.id.clone();
        let menu_state = menu.clone();
        let build = self.build;
        let on_open_change = self.on_open_change;
        let (anchor, bounds) = anchor_for(&self.id, self.anchor, window, cx);
        let width = self
            .match_width
            .then(|| bounds.get().map(|bounds| bounds.size.width))
            .flatten();
        let popup = Popover::new((self.id.clone(), "floating-menu"))
            .appearance(false)
            .overlay_closable(false)
            .anchor(anchor)
            .when(self.fill_width, |popup| {
                popup.trigger_style(StyleRefinement::default().w_full())
            })
            .trigger(self.trigger)
            .when_some(self.open, |popup, open| popup.open(open))
            .on_open_change(move |open, window, cx| {
                if !*open {
                    menu_state.borrow_mut().take();
                }
                if let Some(callback) = &on_open_change {
                    callback(open, window, cx);
                }
            })
            .content(move |_, window, cx| {
                let cached = menu.borrow().clone();
                let menu = cached.unwrap_or_else(|| {
                    let menu_entity = PopupMenu::build(window, cx, |menu, window, cx| {
                        let focus = previous_focus
                            .borrow_mut()
                            .take()
                            .unwrap_or_else(|| restore.clone());
                        let menu = build(menu.action_context(focus), window, cx);
                        match width {
                            Some(width) => menu.min_w(width).max_w(width),
                            None => menu,
                        }
                    });
                    let popover = cx.entity().downgrade();
                    window
                        .subscribe(&menu_entity, cx, move |_, _: &DismissEvent, window, cx| {
                            let _ = popover.update(cx, |state, cx| state.dismiss(window, cx));
                        })
                        .detach();
                    menu_entity.focus_handle(cx).focus(window, cx);
                    *menu.borrow_mut() = Some(menu_entity.clone());
                    menu_entity
                });

                fly_in(div().child(menu), menu_id.clone(), anchor, cx)
            });

        div()
            .id((self.id, "floating-trigger"))
            .track_focus(&focus)
            .capture_any_mouse_down(move |_, window, cx| {
                *capture_focus.borrow_mut() = window.focused(cx);
            })
            .when(self.fill_width, |element| element.w_full().min_w_0())
            .on_prepaint(move |area, _, _| bounds.set(Some(area)))
            .child(popup)
    }
}

pub(super) fn anchor_for(
    id: &ElementId,
    preferred: Anchor,
    window: &mut Window,
    cx: &mut App,
) -> (Anchor, Rc<Cell<Option<Bounds<Pixels>>>>) {
    let state = window.use_keyed_state((id.clone(), "floating-bounds"), cx, |_, _| {
        Rc::new(Cell::new(None::<Bounds<Pixels>>))
    });
    let bounds = state.read(cx).clone();
    let prefer_above = matches!(preferred, Anchor::BottomLeft | Anchor::BottomRight);
    let right = matches!(preferred, Anchor::TopRight | Anchor::BottomRight);
    let above = bounds.get().map_or(prefer_above, |bounds| {
        bounds.center().y >= window.viewport_size().height / 2.
    });
    let anchor = match (above, right) {
        (false, false) => Anchor::TopLeft,
        (false, true) => Anchor::TopRight,
        (true, false) => Anchor::BottomLeft,
        (true, true) => Anchor::BottomRight,
    };
    (anchor, bounds)
}

pub(super) fn trigger_label(label: impl Into<SharedString>) -> Div {
    div()
        .h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .gap_1()
        .child(
            div()
                .flex_grow_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(label.into()),
        )
        .child(Icon::new(IconName::ChevronDown).xsmall().flex_shrink_0())
}

pub(super) fn surface(cx: &App) -> Div {
    div().v_flex().gap_2().p_2().popover_style(cx)
}

pub(super) fn fly_in(surface: Div, id: ElementId, anchor: Anchor, cx: &App) -> AnyElement {
    if cx.reduce_motion() {
        return surface.into_any_element();
    }
    let direction = if matches!(anchor, Anchor::BottomLeft | Anchor::BottomRight) {
        1.
    } else {
        -1.
    };
    surface
        .relative()
        .with_animation(
            (id, "floating-entrance"),
            Animation::new(Duration::from_millis(150)),
            move |surface, progress| {
                let remaining = (1. - progress).powi(3);
                surface
                    .top(px(10. * direction * remaining))
                    .opacity(1. - remaining)
            },
        )
        .into_any_element()
}

pub(super) struct Picker {
    pub id: &'static str,
    pub selected: String,
    pub disabled: bool,
    pub anchor: Anchor,
    pub label: &'static str,
    pub search: &'static str,
    pub new_item_label: Option<&'static str>,
    pub items: Vec<(String, String)>,
}

pub(super) fn searchable(
    picker: Picker,
    window: &mut Window,
    cx: &mut App,
    apply: impl Fn(String, &mut Window, &mut App) + 'static,
) -> AnyElement {
    searchable_grouped(picker, None, window, cx, apply)
}

pub(super) fn searchable_grouped(
    picker: Picker,
    groups: Option<std::collections::HashMap<String, &'static str>>,
    window: &mut Window,
    cx: &mut App,
    apply: impl Fn(String, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let Picker {
        id,
        selected,
        disabled,
        anchor,
        label,
        search,
        new_item_label,
        items,
    } = picker;
    let displayed = items
        .iter()
        .find(|(key, _)| key == &selected)
        .map_or(label, |(_, name)| name.as_str());
    let trigger = Button::new((id, 1_u32))
        .ghost()
        .compact()
        .w_full()
        .min_w_0()
        .disabled(disabled)
        .tooltip(displayed.to_owned())
        .accessibility_label(format!("{label} · {displayed}"))
        .child(trigger_label(displayed.to_owned()));
    if disabled {
        return trigger.into_any_element();
    }
    let (anchor, bounds) = anchor_for(&id.into(), anchor, window, cx);
    let filter_state = window.use_keyed_state((id, 0_u32), cx, |window, cx| {
        cx.new(|cx| InputState::new(window, cx).placeholder(search))
    });
    let filter = filter_state.read(cx).clone();
    let focus = filter.read(cx).focus_handle(cx);
    let reset = filter.clone();
    let apply = Rc::new(apply);
    let items = Rc::new(items);
    let popup = Popover::new(id)
        .appearance(false)
        .anchor(anchor)
        .trigger_style(StyleRefinement::default().w_full())
        .trigger(trigger)
        .track_focus(&focus)
        .on_open_change(move |open, window, cx| {
            if *open {
                reset.update(cx, |input, cx| input.set_value("", window, cx));
            }
        })
        .content(move |_, window, cx| {
            let popover = cx.entity().downgrade();
            let apply = apply.clone();
            let submit = Rc::new(move |value: String, window: &mut Window, cx: &mut App| {
                apply(value, window, cx);
                let _ = popover.update(cx, |popover, cx| popover.dismiss(window, cx));
                window.refresh();
            });
            let submit_on_enter = submit.clone();
            let enter_items = items.clone();
            window.use_keyed_state((id, filter.entity_id()), cx, |window, cx| {
                window.subscribe(&filter, cx, move |input, event, window, cx| match event {
                    InputEvent::Change => window.refresh(),
                    InputEvent::PressEnter { .. } => {
                        let query = input.read(cx).value();
                        if let Some(value) =
                            choice_for_query(&enter_items, query.trim(), new_item_label.is_some())
                        {
                            submit_on_enter(value, window, cx);
                        }
                    }
                    _ => {}
                })
            });

            let value = filter.read(cx).value();
            let query = value.trim();
            let mut rows = div()
                .id("floating-choices")
                .v_flex()
                .gap_1()
                .max_h(rems(12.))
                .overflow_y_scroll();
            let mut previous_group = None;
            for (key, name) in matching_choices(&items, query) {
                let group = groups.as_ref().and_then(|groups| groups.get(key)).copied();
                if let Some(group) = group.filter(|group| Some(*group) != previous_group) {
                    rows = rows.child(choice_heading(group, cx));
                }
                previous_group = group;
                let submit = submit.clone();
                let value = key.clone();
                rows = rows.child(
                    Button::new(SharedString::from(format!("choice-{key}")))
                        .label(name.clone())
                        .w_full()
                        .ghost()
                        .toggled(key == &selected)
                        .on_click(move |_, window, cx| submit(value.clone(), window, cx)),
                );
            }
            if let Some(label) = new_item_label {
                if !query.is_empty()
                    && !items
                        .iter()
                        .any(|(_, name)| name.eq_ignore_ascii_case(query))
                {
                    let value = query.to_owned();
                    rows = rows.child(
                        Button::new("floating-custom-choice")
                            .label(format!("{label} {value}"))
                            .ghost()
                            .on_click(move |_, window, cx| submit(value.clone(), window, cx)),
                    );
                }
            }
            let content = surface(cx)
                .w(rems(20.))
                .max_w((window.viewport_size().width - px(48.)).max(px(0.)))
                .child(Input::new(&filter).when(groups.is_some(), |input| {
                    input.prefix(tabler!("search").small().text_color(Theme::global(cx).muted_foreground))
                }))
                .child(rows);
            fly_in(content, id.into(), anchor, cx)
        });
    div()
        .w_full()
        .min_w_0()
        .on_prepaint(move |area, _, _| bounds.set(Some(area)))
        .child(popup)
        .into_any_element()
}

pub(super) fn choice_heading(label: &'static str, cx: &App) -> Div {
    let theme = Theme::global(cx);
    div().px_2().pt_2().pb_1().text_xs().text_color(theme.muted_foreground).child(label)
}

pub(super) fn choice_for_query(
    items: &[(String, String)],
    query: &str,
    custom: bool,
) -> Option<String> {
    if query.is_empty() {
        return None;
    }
    if let Some((key, _)) = items
        .iter()
        .find(|(_, name)| name.eq_ignore_ascii_case(query))
    {
        return Some(key.clone());
    }
    let mut matches = matching_choices(items, query);
    match (matches.next(), matches.next()) {
        (None, _) if custom => Some(query.to_owned()),
        (Some((key, _)), None) => Some(key.clone()),
        _ => None,
    }
}

fn matching_choices<'a>(
    items: &'a [(String, String)],
    query: &str,
) -> impl Iterator<Item = &'a (String, String)> {
    let query = query.to_lowercase();
    items
        .iter()
        .filter(move |(_, name)| name.to_lowercase().contains(&query))
}
