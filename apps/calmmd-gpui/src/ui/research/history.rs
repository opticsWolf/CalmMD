//! Conversation picker and archive for the active Space.

use super::*;
use chrono::{DateTime, Local};
use gpui_kit::component::menu::PopupMenuItem;

pub(super) fn date_group(ms: u64, now: DateTime<Local>) -> &'static str {
    let Some(date) = i64::try_from(ms)
        .ok()
        .and_then(DateTime::from_timestamp_millis)
    else {
        return "Older";
    };
    let date = date.with_timezone(&Local);
    if now.signed_duration_since(date).num_minutes() < 2 {
        return "Now";
    }
    match now
        .date_naive()
        .signed_duration_since(date.date_naive())
        .num_days()
    {
        0 => "Today",
        1..=6 => "This week",
        7..=29 => "This month",
        _ => "Older",
    }
}

pub(in crate::ui) fn render(
    research: &Entity<ResearchPanel>,
    window: &mut Window,
    cx: &mut App,
    open: impl Fn(&str, &mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    let filter = window
        .use_keyed_state("research-history-filter", cx, |window, cx| {
            cx.new(|cx| InputState::new(window, cx).placeholder(tr(cx, "Search chats")))
        })
        .read(cx)
        .clone();
    window.use_keyed_state(
        ("research-history-filter", filter.entity_id()),
        cx,
        |window, cx| {
            window.subscribe(&filter, cx, |_, event: &InputEvent, window, _| {
                if matches!(event, InputEvent::Change) {
                    window.refresh();
                }
            })
        },
    );
    let query = filter.read(cx).value().trim().to_lowercase();
    let panel = research.read(cx);
    let theme = Theme::global(cx);
    let mut rows = div()
        .id("research-history-rows")
        .v_flex()
        .gap_1()
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .p_2();
    let now = Local::now();
    let mut previous_group = None;
    let matches = |chat: &&ChatSummary| {
        query.is_empty()
            || chat.title.to_lowercase().contains(&query)
            || chat.preview.to_lowercase().contains(&query)
    };
    for chat in panel
        .chat_list
        .iter()
        .filter(|chat| !chat.archived)
        .filter(matches)
    {
        let group = date_group(chat.updated_at, now);
        if previous_group != Some(group) {
            rows = rows.child(floating::choice_heading(tr(cx, group), cx));
        }
        previous_group = Some(group);
        rows = rows.child(chat_row(chat, panel, research, open.clone(), cx));
    }
    if let Some(error) = &panel.chat_list_error {
        rows = rows.child(
            Label::new(error.clone())
                .text_sm()
                .text_color(theme.muted_foreground),
        );
    } else if previous_group.is_none() {
        rows = rows.child(floating::choice_heading(tr(cx, "No chats found"), cx));
    }

    let archive = research.downgrade();
    rows = rows.child(
        Button::new("research-history-archive")
            .icon(tabler!("archive"))
            .label(tr(cx, "Archive"))
            .custom(navigation_action_variant(cx))
            .toggled(panel.archive_open)
            .on_click(move |_, _, cx| {
                let _ = archive.update(cx, |panel, cx| {
                    panel.archive_open = !panel.archive_open;
                    cx.notify();
                });
            }),
    );
    if panel.archive_open {
        let mut archived = panel
            .chat_list
            .iter()
            .filter(|chat| chat.archived)
            .filter(matches)
            .peekable();
        if archived.peek().is_none() {
            rows = rows.child(floating::choice_heading(tr(cx, "No archived chats"), cx));
        }
        for chat in archived {
            rows = rows.child(chat_row(chat, panel, research, open.clone(), cx));
        }
    }
    div()
        .size_full()
        .min_h(px(0.))
        .v_flex()
        .bg(theme.background)
        .child(
            div().p_2().child(
                gpui_kit::component::input::Input::new(&filter)
                    .prefix(tabler!("search").small().text_color(theme.muted_foreground)),
            ),
        )
        .child(rows)
        .into_any_element()
}

fn chat_row(
    chat: &ChatSummary,
    panel: &ResearchPanel,
    research: &Entity<ResearchPanel>,
    open: impl Fn(&str, &mut Window, &mut App) + Clone + 'static,
    cx: &App,
) -> AnyElement {
    let theme = Theme::global(cx);
    let title = display_chat_title(cx, &chat.title);
    let selected = panel.active_chat.as_deref() == Some(chat.id.as_str());
    let id = chat.id.clone();
    let archived = chat.archived;
    let archive_label = tr(
        cx,
        if archived {
            "Restore chat"
        } else {
            "Archive chat"
        },
    );
    let archive_icon = if archived {
        tabler!("archive-off")
    } else {
        tabler!("archive")
    };
    let archive = research.downgrade();
    let archive_click = {
        let id = id.clone();
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            let _ = archive.update(cx, |panel, cx| {
                panel.set_chat_archived(id.clone(), !archived, cx)
            });
        }
    };
    let select = {
        let open = open.clone();
        let id = id.clone();
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| open(&id, window, cx)
    };
    let rename = research.downgrade();
    let delete = research.downgrade();
    let menu_title = title.clone();
    let active_run = panel.running_chat.as_deref() == Some(chat.id.as_str());
    let subtitle = if !chat.preview.is_empty() && chat.preview != chat.title {
        &chat.preview
    } else {
        &chat.model
    };
    navigation_highlight(
        div().id(SharedString::from(format!("research-history-row-{id}"))),
        selected,
        theme.accent,
    )
    .h_flex()
    .items_center()
    .gap_1()
    .px_1()
    .py_1()
    .child(
        Button::new(SharedString::from(format!("research-history-open-{id}")))
            .custom(ButtonCustomVariant::new(cx))
            .compact()
            .flex_1()
            .min_w_0()
            .h_auto()
            .accessibility_label(title.clone())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .v_flex()
                    .items_start()
                    .child(div().w_full().truncate().text_sm().child(title))
                    .when(!subtitle.is_empty(), |row| {
                        row.child(
                            div()
                                .w_full()
                                .truncate()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(subtitle.clone()),
                        )
                    }),
            )
            .on_click(select.clone()),
    )
    .when(chat.branched, |row| {
        row.child(
            tabler!("git-fork")
                .small()
                .text_color(theme.muted_foreground),
        )
    })
    .child(
        Button::new(SharedString::from(format!("research-history-archive-{id}")))
            .icon(archive_icon.clone())
            .custom(navigation_action_variant(cx).foreground(theme.muted_foreground))
            .small()
            .flex_shrink_0()
            .tooltip(archive_label)
            .accessibility_label(archive_label)
            .on_click(archive_click.clone()),
    )
    .context_menu(move |menu, _, cx| {
        let rename = rename.clone();
        let delete = delete.clone();
        let id = id.clone();
        let delete_id = id.clone();
        let title = menu_title.clone();
        let delete_title = title.clone();
        menu.item(
            PopupMenuItem::new(tr(cx, "Open chat"))
                .icon(tabler!("history"))
                .on_click(select.clone()),
        )
        .item(
            PopupMenuItem::new(tr(cx, "Rename chat"))
                .icon(tabler!("pencil"))
                .on_click(move |_, window, cx| {
                    let _ = rename.update(cx, |panel, cx| {
                        panel.rename_chat(id.clone(), &title, window, cx)
                    });
                }),
        )
        .separator()
        .item(
            PopupMenuItem::new(archive_label)
                .icon(archive_icon.clone())
                .on_click(archive_click.clone()),
        )
        .item(
            PopupMenuItem::new(tr(cx, "Delete chat"))
                .icon(tabler!("trash"))
                .disabled(active_run)
                .on_click(move |_, window, cx| {
                    let _ = delete.update(cx, |panel, cx| {
                        panel.confirm_delete_chat(
                            delete_id.clone(),
                            delete_title.clone(),
                            window,
                            cx,
                        );
                    });
                }),
        )
        .scrollable(false)
    })
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::date_group;
    use chrono::{DateTime, Local, TimeZone};

    #[test]
    fn date_groups_use_local_days_and_span_week_and_month_boundaries() {
        let date = |month, day, hour, minute| {
            Local
                .with_ymd_and_hms(2026, month, day, hour, minute, 0)
                .single()
                .unwrap()
        };
        let now = date(11, 30, 12, 0);
        let group = |date: DateTime<Local>| date_group(date.timestamp_millis() as u64, now);
        assert_eq!(group(date(11, 30, 11, 59)), "Now");
        assert_eq!(group(date(11, 30, 9, 0)), "Today");
        assert_eq!(group(date(11, 29, 9, 0)), "This week");
        assert_eq!(group(date(11, 24, 9, 0)), "This week");
        assert_eq!(group(date(11, 23, 9, 0)), "This month");
        assert_eq!(group(date(11, 1, 9, 0)), "This month");
        assert_eq!(group(date(10, 31, 9, 0)), "Older");
    }
}
