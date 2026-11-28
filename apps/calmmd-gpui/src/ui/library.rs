use super::*;
use calmmd_core::core::library::{Library, ModelFetchProgress, SourceStatus};
use gpui_kit::{
    assets::IconName,
    component::menu::{DropdownMenu, PopupMenuItem},
};
use std::{cell::RefCell, path::PathBuf, rc::Rc};

#[derive(Clone, PartialEq, Action)]
#[action(namespace = calmmd, no_json)]
pub(super) struct OpenLibrary;

pub(super) fn register(cx: &mut App, windows: &WindowList) {
    let switch_windows = windows.clone();
    let serial = Rc::new(std::cell::Cell::new(0_u64));
    cx.on_action(move |action: &SwitchDatabase, cx| {
        let Some(entry) = active_entry(&switch_windows, cx) else {
            return;
        };
        let switch_windows = switch_windows.clone();
        let action = action.clone();
        let serial = serial.clone();
        after_window_action(cx, entry.handle, move |window, cx| {
            let current = entry.view.read(cx).services.library_paths()[0].clone();
            let dialog = || {
                rfd::FileDialog::new()
                    .set_parent(&*window)
                    .set_directory(current.parent().unwrap_or(Path::new(".")))
                    .add_filter("OKFGraph", &["lbug", "db"])
            };
            let path = match &action {
                SwitchDatabase::Open => dialog().set_title(tr(cx, "Open Database")).pick_file(),
                SwitchDatabase::Create => dialog()
                    .set_title(tr(cx, "New Database"))
                    .set_file_name("notes.lbug")
                    .save_file(),
                SwitchDatabase::Recent(path) => Some(path.clone()),
            };
            let Some(path) = path else { return };
            let request = serial.get().wrapping_add(1);
            serial.set(request);
            if path == current && path.is_file() && !matches!(action, SwitchDatabase::Create) {
                return;
            }
            let services = entry.view.read(cx).services.clone();
            let state = entry.view.read(cx).state.clone();
            let handle = window.window_handle();
            cx.spawn(async move |cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        if matches!(action, SwitchDatabase::Create) {
                            if path.exists() {
                                return Err("Choose a new filename for the database.".to_owned());
                            }
                        } else if !path.is_file() {
                            return Err(format!("Database unavailable: {}", path.display()));
                        }
                        let db = Arc::new(Library::open(&path)?);
                        db.notes()?;
                        Ok((path, db))
                    })
                    .await;
                let _ = handle.update(cx, |_, _, cx| {
                    if serial.get() != request {
                        return;
                    }
                    let result = result.and_then(|(path, db)| {
                        let views: Vec<_> = switch_windows
                            .0
                            .lock()
                            .unwrap()
                            .iter()
                            .map(|e| e.view.clone())
                            .collect();
                        for view in &views {
                            let app = view.read(cx);
                            #[cfg(feature = "research-agent")]
                            if app.research.read(cx).working() {
                                return Err(
                                    "Finish the current research run before switching databases."
                                        .into(),
                                );
                            }
                            if app.sidebar.read(cx).database.read(cx).ingesting() {
                                return Err(
                                    "Finish the current import before switching databases.".into(),
                                );
                            }
                            if !app
                                .state
                                .clone()
                                .update(cx, |s, cx| s.flush_before_close(cx))
                            {
                                return Err(
                                    "Save pending document changes before switching databases."
                                        .into(),
                                );
                            }
                        }
                        services.activate_library(path, db)?;
                        for view in views {
                            let app = view.read(cx);
                            let sidebar = app.sidebar.clone();
                            app.state.clone().update(cx, |s, cx| s.library_switched(cx));
                            sidebar.update(cx, |s, cx| {
                                s.database = SidebarPanel::database_tree(&s.state, cx);
                                cx.notify();
                            });
                        }
                        Ok(())
                    });
                    if let Err(error) = result {
                        state.update(cx, |s, cx| s.set_message(error, cx));
                    }
                });
            })
            .detach();
        });
    });
    let windows = windows.clone();
    cx.on_action(move |_: &OpenLibrary, cx| {
        let Some(entry) = active_entry(&windows, cx) else {
            return;
        };
        after_window_action(cx, entry.handle, move |window, cx| {
            open(entry.view, window, cx)
        });
    });
}

#[derive(Clone, PartialEq, Action)]
#[action(namespace = calmmd, no_json)]
pub(super) enum SwitchDatabase {
    Open,
    Create,
    Recent(PathBuf),
}

pub(super) fn selector(paths: Vec<PathBuf>, cx: &App) -> impl IntoElement {
    let current = &paths[0];
    let title = current
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let tooltip = format!("{} · {}", tr(cx, "Switch database"), current.display());
    div().flex_1().min_w(px(0.)).overflow_hidden().child(
        Button::new("select-database")
            .ghost()
            .compact()
            .w_full()
            .min_w(px(0.))
            .accessibility_label(tr(cx, "Switch database"))
            .tooltip(tooltip)
            .child(
                div()
                    .w_full()
                    .min_w(px(0.))
                    .h_flex()
                    .gap_1()
                    .items_center()
                    .child(file_icons::database(cx))
                    .child(
                        div()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(title),
                    )
                    .child(gpui_kit::component::Icon::new(IconName::ChevronDown).size(px(12.))),
            )
            .dropdown_menu(move |menu, _, cx| {
                let mut menu = menu
                    .menu_with_icon(
                        tr(cx, "Open Database"),
                        file_icons::menu_action(IconName::FolderOpen),
                        Box::new(SwitchDatabase::Open),
                    )
                    .menu_with_icon(
                        tr(cx, "New Database"),
                        file_icons::menu_action(IconName::FilePlus),
                        Box::new(SwitchDatabase::Create),
                    )
                    .separator();
                for (i, path) in paths.iter().enumerate() {
                    let path = path.clone();
                    menu = menu.item(
                        PopupMenuItem::new(display_path(&path))
                            .checked(i == 0)
                            .on_click(move |_, window, cx| {
                                window.dispatch_action(
                                    Box::new(SwitchDatabase::Recent(path.clone())),
                                    cx,
                                );
                            }),
                    );
                }
                menu.scrollable(false)
            }),
    )
}

struct Browser {
    library: Arc<Library>,
    path: PathBuf,
    busy: bool,
    message: Option<String>,
    model_progress: Option<ModelFetchProgress>,
}

type BrowserState = Rc<RefCell<Browser>>;

pub(super) fn open_default(view: &Entity<AppView>, window: &mut Window, cx: &mut App) {
    view.update(cx, |app, cx| {
        app.sidebar_open = true;
        app.sidebar.update(cx, |sidebar, cx| {
            sidebar.tab = SidebarTab::Database;
            cx.notify();
        });
        cx.notify();
    });
    window.refresh();
}

fn open(view: Entity<AppView>, window: &mut Window, cx: &mut App) {
    let app = view.read(cx);
    let platform = app.platform.clone();
    let workspace = app.state.clone();
    let services = app.services.clone();
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        let result = cx
            .background_executor()
            .spawn(async move {
                let library = services.library()?;
                Ok::<_, String>((library, services.library_paths()[0].clone()))
            })
            .await;
        let _ = handle.update(cx, |_, window, cx| match result {
            Ok((library, path)) => {
                let state = Rc::new(RefCell::new(Browser {
                    library,
                    path,
                    busy: false,
                    message: None,
                    model_progress: None,
                }));
                show(state, platform, workspace, window, cx);
            }
            Err(error) => workspace.update(cx, |state, cx| state.set_message(error, cx)),
        });
    })
    .detach();
}

fn background<T: Send + 'static>(
    state: BrowserState,
    window: &mut Window,
    cx: &mut App,
    run: impl FnOnce(Arc<Library>) -> Result<T, String> + Send + 'static,
    done: impl FnOnce(&mut Browser, T, &mut Window, &mut App) + 'static,
) {
    background_inner(state, window, cx, false, run, done);
}

fn background_with_model<T: Send + 'static>(
    state: BrowserState,
    window: &mut Window,
    cx: &mut App,
    run: impl FnOnce(Arc<Library>) -> Result<T, String> + Send + 'static,
    done: impl FnOnce(&mut Browser, T, &mut Window, &mut App) + 'static,
) {
    background_inner(state, window, cx, true, run, done);
}

fn background_inner<T: Send + 'static>(
    state: BrowserState,
    window: &mut Window,
    cx: &mut App,
    prepare_model: bool,
    run: impl FnOnce(Arc<Library>) -> Result<T, String> + Send + 'static,
    done: impl FnOnce(&mut Browser, T, &mut Window, &mut App) + 'static,
) {
    let mut browser = state.borrow_mut();
    if browser.busy {
        return;
    }
    browser.busy = true;
    browser.message = None;
    browser.model_progress = prepare_model.then_some(ModelFetchProgress {
        file: String::new(),
        file_index: 0,
        file_count: 0,
        bytes_completed: 0,
        total_bytes: 0,
    });
    let library = browser.library.clone();
    drop(browser);
    window.refresh();
    let handle = window.window_handle();
    let (progress_tx, mut progress_rx) = tokio::sync::mpsc::unbounded_channel();
    if prepare_model {
        let progress_state = state.clone();
        let progress_handle = window.window_handle();
        cx.spawn(async move |cx| {
            while let Some(progress) = progress_rx.recv().await {
                let _ = progress_handle.update(cx, |_, window, _| {
                    let mut browser = progress_state.borrow_mut();
                    if browser.busy {
                        browser.model_progress = Some(progress);
                        window.refresh();
                    }
                });
            }
        })
        .detach();
    }
    cx.spawn(async move |cx| {
        let result = cx
            .background_executor()
            .spawn(async move {
                if prepare_model {
                    library.prepare_embedding_model(move |progress| {
                        let _ = progress_tx.send(progress);
                    })?;
                }
                run(library)
            })
            .await;
        let _ = handle.update(cx, |_, window, cx| {
            let mut browser = state.borrow_mut();
            browser.busy = false;
            browser.model_progress = None;
            match result {
                Ok(value) => done(&mut browser, value, window, cx),
                Err(error) => browser.message = Some(error),
            }
            window.refresh();
        });
    })
    .detach();
}

pub(super) fn status(status: SourceStatus) -> (IconName, &'static str) {
    match status {
        SourceStatus::LibraryOnly => (IconName::Database, "Library only"),
        SourceStatus::DiskOnly => (IconName::FilePlus, "Ready to import"),
        SourceStatus::Matched => (IconName::CircleCheck, "Library and source match"),
        SourceStatus::DiskChanged => (IconName::ArrowDown, "Source changed"),
        SourceStatus::LibraryChanged => (IconName::ArrowUp, "Library changed"),
        SourceStatus::Conflict => (IconName::TriangleAlert, "Both copies changed"),
        SourceStatus::Missing => (IconName::Unlink, "Source missing"),
        SourceStatus::Unreadable => (IconName::TriangleAlert, "Source unreadable"),
        SourceStatus::Unscanned => (IconName::Link, "Source has not been scanned"),
    }
}

fn show(
    state: BrowserState,
    platform: Arc<dyn Platform>,
    workspace: Entity<WorkspaceState>,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let browser = state.borrow();
        let mut content = div().v_flex().gap_2().w_full()
            .child(Label::new(tr(cx,"Active database")))
            .child(display_path(&browser.path))
            .child(div().my_1().border_t_1().border_color(Theme::global(cx).border))
            .child(Label::new(tr(cx,"Backup")))
            .child(tr(cx,"Export one JSON archive with note text, saved revisions, favourites, virtual paths and original file links. Original files are stored separately."));
        if let Some(message) = &browser.message { content = content.child(Label::new(crate::locale::message(cx,message))); }
        if let Some(progress) = &browser.model_progress {content = content.child(model_progress_view(progress,cx));}
        if browser.busy {content = content.child(Label::new(tr(cx,"Working…")));}
        let (backup_state, backup_platform) = (state.clone(), platform.clone());
        let mut backup_actions = div().h_flex().gap_2().child(
            Button::new("export-library-backup")
                .icon(IconName::Download).label(tr(cx, "Export Backup"))
                .disabled(browser.busy)
                .on_click(move |_, window, cx| {
                    let Some(path) = backup_platform.save_file("calmmd-library.json") else { return };
                    let saved_message = tr(cx, "Library backup saved").to_owned();
                    background(
                        backup_state.clone(),
                        window,
                        cx,
                        move |library| { library.backup_to(&path)?; Ok(path) },
                        move |browser, path, _, _| browser.message = Some(format!("{}: {}", saved_message, path.display())),
                    );
                }),
        );
        let (restore_state, restore_platform, restore_workspace) =
            (state.clone(), platform.clone(), workspace.clone());
        backup_actions = backup_actions.child(
            Button::new("restore-library-backup")
                .icon(IconName::Upload).label(tr(cx, "Restore Backup"))
                .disabled(browser.busy)
                .on_click(move |_, window, cx| {
                    let Some(path) = restore_platform.open_library_backup() else { return };
                    let (state, workspace, path) =
                        (restore_state.clone(), restore_workspace.clone(), path.clone());
                    window.open_dialog(cx, move |dialog, _, cx| {
                        let restore_state = state.clone();
                        let restore_workspace = workspace.clone();
                        let restore_path = path.clone();
                        dialog
                            .title(tr(cx, "Restore library backup"))
                            .child(Label::new(tr(cx, "The backup writes its notes into this library. Matching note IDs are updated, and other notes are kept.")))
                            .footer(
                                div().h_flex().justify_end().gap_2()
                                    .child(Button::new("cancel-library-restore").label(tr(cx, "Cancel")).on_click(|_, window, cx| window.close_dialog(cx)))
                                    .child(Button::new("confirm-library-restore").label(tr(cx, "Restore")).primary().on_click(move |_, window, cx| {
                                        let (path, after_restore_workspace) =
                                            (restore_path.clone(), restore_workspace.clone());
                                        if !restore_workspace.update(cx, |state, cx| state.flush_before_close(cx)) {
                                            window.close_dialog(cx);
                                            return;
                                        }
                                        background_with_model(
                                            restore_state.clone(),
                                            window,
                                            cx,
                                            move |library| library.restore_backup(&path),
                                            move |browser, (), _, cx| {
                                                browser.message = Some("Library restored from backup".into());
                                                after_restore_workspace.update(cx, |state, cx| { if state.services().library().is_ok_and(|db|db.id()==browser.library.id()) {state.refresh_after_library_restore(cx);} });
                                            },
                                        );
                                        window.close_dialog(cx);
                                    })),
                            )
                    });
                }),
        );
        content = content.child(backup_actions);

        dialog.title(tr(cx,"Database settings")).w(px(520.)).child(content)
    });
}

pub(super) fn model_progress_view(progress: &ModelFetchProgress, cx: &App) -> impl IntoElement {
    let theme = Theme::global(cx);
    let fraction = if progress.total_bytes > 0 {
        (progress.bytes_completed as f32 / progress.total_bytes as f32).clamp(0.0, 1.0)
    } else {
        0.12
    };
    let title = if progress.file_count == 0 {
        tr(cx, "Checking the OKFGraph model cache…").to_owned()
    } else {
        format!(
            "{} {} ({}/{})",
            tr(cx, "Fetching OKFGraph model"),
            progress.file,
            progress.file_index,
            progress.file_count
        )
    };
    let detail = if progress.total_bytes > 0 {
        format!(
            "{} / {} · {:.0}%",
            format_bytes(progress.bytes_completed),
            format_bytes(progress.total_bytes),
            fraction * 100.0
        )
    } else {
        tr(cx, "Connecting to the model repository…").to_owned()
    };
    div()
        .w_full()
        .v_flex()
        .gap_1()
        .rounded_md()
        .border_1()
        .border_color(theme.border)
        .bg(theme.muted)
        .p_2()
        .child(Label::new(title))
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .h(px(8.))
                        .w(px(220.))
                        .rounded_full()
                        .bg(theme.border)
                        .child(
                            div()
                                .h_full()
                                .w(px(220. * fraction))
                                .rounded_full()
                                .bg(theme.accent),
                        ),
                )
                .child(Label::new(detail)),
        )
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

fn display_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{unc}");
        }
        return text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned();
    }
    text.into_owned()
}
