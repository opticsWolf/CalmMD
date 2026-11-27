use super::*;
use calmmd_core::core::{
    library::{
        library_status, Library, ModelFetchProgress, Note, NoteHead, SourceScan, SourceStatus,
    },
    workspace::{decode_from_disk, encode_for_disk},
};
use gpui_kit::{
    assets::IconName,
    component::{input::EditorState, Icon},
};
use std::{cell::RefCell, path::PathBuf, rc::Rc};

#[derive(Clone, PartialEq, Action)]
#[action(namespace = calmmd, no_json)]
pub(super) struct OpenLibrary;

pub(super) fn register(cx: &mut App, windows: &WindowList) {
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

struct Edit {
    note: Note,
    input: Entity<EditorState>,
}

struct Browser {
    library: Arc<Library>,
    notes: Vec<NoteHead>,
    scan: Option<SourceScan>,
    sources: bool,
    edit: Option<Edit>,
    busy: bool,
    message: Option<String>,
    model_progress: Option<ModelFetchProgress>,
}

type BrowserState = Rc<RefCell<Browser>>;

pub(super) fn open_default(view: &Entity<AppView>, window: &mut Window, cx: &mut App) {
    open(view.clone(), window, cx);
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
                let notes = library.notes()?;
                Ok::<_, String>((library, notes))
            })
            .await;
        let _ = handle.update(cx, |_, window, cx| match result {
            Ok((library, notes)) => {
                let state = Rc::new(RefCell::new(Browser {
                    library,
                    notes,
                    scan: None,
                    sources: false,
                    edit: None,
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

fn open_note(state: BrowserState, id: String, window: &mut Window, cx: &mut App) {
    background_with_model(
        state,
        window,
        cx,
        move |library| library.note(&id),
        |browser, note, window, cx| {
            let format = decode_from_disk(&note.markdown);
            let input = cx.new(|cx| {
                EditorState::new(window, cx)
                    .language("markdown")
                    .line_number(true)
                    .soft_wrap(true)
                    .default_value(format.text.as_str())
            });
            input.read(cx).focus_handle(cx).focus(window, cx);
            browser.edit = Some(Edit { input, note });
        },
    );
}

fn scan(state: BrowserState, root: PathBuf, window: &mut Window, cx: &mut App) {
    background(
        state,
        window,
        cx,
        move |library| library.scan(&root),
        |browser, scan, _, _| {
            browser.scan = Some(scan);
            browser.sources = true;
        },
    );
}

fn status(status: SourceStatus) -> (IconName, &'static str) {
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
    let new_name = cx.new(|cx| InputState::new(window, cx).placeholder(tr(cx, "New library note")));
    window.open_dialog(cx, move |dialog, _, cx| {
        let browser = state.borrow();
        let mut content = div().v_flex().gap_2().w_full();
        if let Some(message) = &browser.message {
            content = content.child(Label::new(crate::locale::message(cx, message)));
        }
        if let Some(progress) = &browser.model_progress {
            content = content.child(model_progress_view(progress, cx));
        }
        if browser.busy {
            content = content.child(Label::new(tr(cx, "Working…")));
        }
        if let Some(edit) = &browser.edit {
            let (save_state, back_state, editor, note, main_editor) = (
                state.clone(),
                state.clone(),
                edit.input.clone(),
                edit.note.clone(),
                workspace.clone(),
            );
            let library_id = browser.library.id().to_owned();
            let main_note = edit.note.clone();
            let open_editor = editor.clone();
            let modal_original = decode_from_disk(&note.markdown).text;
            let unsaved_state = state.clone();
            let title = edit.note.head.virtual_path.clone();
            content = content
                .child(Editor::new(&editor).h(px(330.)).disabled(browser.busy))
                .child(
                    div()
                        .h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("open-library-note-in-editor")
                                .label(tr(cx, "Open in Main Editor"))
                                .disabled(browser.busy)
                                .on_click(move |_, window, cx| {
                                    if open_editor.read(cx).value().as_ref() != modal_original.as_str() {
                                        unsaved_state.borrow_mut().message = Some(
                                            "Save this library edit before opening it in the main editor.".into(),
                                        );
                                        window.refresh();
                                        return;
                                    }
                                    let library_id = library_id.clone();
                                    let note = main_note.clone();
                                    let _ = main_editor.update(cx, |state, cx| {
                                        state.open_library_note(library_id, note, false, cx)
                                    });
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("discard-library-edit")
                                .label(tr(cx, "Back without saving"))
                                .disabled(browser.busy)
                                .on_click(move |_, window, _| {
                                    let mut browser = back_state.borrow_mut();
                                    browser.edit = None;
                                    browser.message = None;
                                    window.refresh();
                                }),
                        )
                        .child(
                            Button::new("save-library-edit")
                                .label(tr(cx, "Save to Library"))
                                .primary()
                                .disabled(browser.busy)
                                .on_click(move |_, window, cx| {
                                    let raw = editor.read(cx).value();
                                    let format = decode_from_disk(&note.markdown);
                                    let markdown = if format.text == raw.as_ref() {
                                        note.markdown.clone()
                                    } else {
                                        encode_for_disk(&raw, &format.eol, format.bom)
                                    };
                                    let (id, revision) = (note.head.id.clone(), note.head.revision);
                                    background_with_model(
                                        save_state.clone(),
                                        window,
                                        cx,
                                        move |library| library.save(&id, revision, &markdown),
                                        |browser, saved, _, _| {
                                            if let Some(scan) = &mut browser.scan {
                                                scan.update_note_status(&saved);
                                            }
                                            if let Some(head) = browser
                                                .notes
                                                .iter_mut()
                                                .find(|head| head.id == saved.id)
                                            {
                                                *head = saved;
                                            }
                                            browser.edit = None;
                                            browser.message = Some("Saved to library".into());
                                        },
                                    );
                                }),
                        ),
                );
            return dialog
                .title(title)
                .w(px(670.))
                .keyboard(false)
                .close_button(false)
                .overlay_closable(false)
                .child(content);
        }

        let tabs = div().h_flex().gap_2().children(
            [("Library", false), ("Sources", true)]
                .into_iter()
                .map(|(label, sources)| {
                    let state = state.clone();
                    Button::new(label)
                        .label(tr(cx, label))
                        .toggled(browser.sources == sources)
                        .on_click(move |_, window, _| {
                            state.borrow_mut().sources = sources;
                            window.refresh();
                        })
                }),
        );
        content = content.child(tabs);

        let (backup_state, backup_platform) = (state.clone(), platform.clone());
        let mut backup_actions = div().h_flex().gap_2().child(
            Button::new("export-library-backup")
                .label(tr(cx, "Export Backup"))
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
                .label(tr(cx, "Restore Backup"))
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
                                            move |library| { library.restore_backup(&path)?; library.notes() },
                                            move |browser, notes, _, cx| {
                                                browser.notes = notes;
                                                browser.scan = None;
                                                browser.edit = None;
                                                browser.message = Some("Library restored from backup".into());
                                                after_restore_workspace.update(cx, |state, cx| state.refresh_after_library_restore(cx));
                                            },
                                        );
                                        window.close_dialog(cx);
                                    })),
                            )
                    });
                }),
        );
        content = content.child(backup_actions);

        let mut rows = div()
            .id("okfgraph-library-rows")
            .v_flex()
            .gap_1()
            .max_h(px(430.))
            .overflow_y_scroll();
        if browser.sources {
            let choose_state = state.clone();
            let platform = platform.clone();
            let workspace = workspace.clone();
            let mut actions = div().h_flex().gap_2().child(
                Button::new("select-library-source")
                    .label(tr(cx, "Scan Source Folder…"))
                    .disabled(browser.busy)
                    .on_click(move |_, window, cx| {
                        let active = workspace.read(cx).active_root().map(Path::new);
                        let picked = platform.open_folder(window, active);
                        let handle = window.window_handle();
                        let state = choose_state.clone();
                        cx.spawn(async move |cx| {
                            if let Some(root) = picked.await {
                                let _ = handle
                                    .update(cx, |_, window, cx| scan(state, root, window, cx));
                            }
                        })
                        .detach();
                    }),
            );
            if let Some(scan_result) = &browser.scan {
                let scan_state = state.clone();
                let root = scan_result.root.clone();
                actions = actions.child(
                    Button::new("rescan-library-source")
                        .label(tr(cx, "Rescan"))
                        .disabled(browser.busy)
                        .on_click(move |_, window, cx| {
                            scan(scan_state.clone(), root.clone(), window, cx)
                        }),
                );
                content = content.child(div().text_sm().child(display_path(&scan_result.root)));
                for warning in &scan_result.warnings {
                    rows = rows.child(div().text_sm().child(warning.clone()));
                }
                let mut group = None;
                for entry in &scan_result.entries {
                    let (folder, name) = split_path(&entry.relative_path);
                    if group != Some(folder) {
                        rows = rows.child(folder_heading(folder, cx));
                        group = Some(folder);
                    }
                    let (icon, label) = status(entry.status);
                    let title = name.to_owned();
                    let open_state = state.clone();
                    let id = entry.note_id.clone();
                    let tooltip = entry
                        .error
                        .clone()
                        .unwrap_or_else(|| tr(cx, label).to_owned());
                    let mut row = div()
                        .id(SharedString::from(entry.relative_path.clone()))
                        .h_flex()
                        .gap_2()
                        .pl_3()
                        .child(
                            Button::new("open-source-mapping")
                                .icon(icon)
                                .label(title)
                                .tooltip(tooltip)
                                .accessibility_label(format!("{name} · {}", tr(cx, label)))
                                .ghost()
                                .disabled(browser.busy || id.is_none())
                                .on_click(move |_, window, cx| {
                                    if let Some(id) = &id {
                                        open_note(open_state.clone(), id.clone(), window, cx);
                                    }
                                }),
                        );
                    if matches!(
                        entry.status,
                        SourceStatus::DiskOnly | SourceStatus::DiskChanged
                    ) {
                        let (state, entry, root) =
                            (state.clone(), entry.clone(), scan_result.root.clone());
                        row = row.child(
                            Button::new("ingest-library-source")
                                .label(tr(cx, "Import"))
                                .disabled(browser.busy)
                                .on_click(move |_, window, cx| {
                                    let (root, entry) = (root.clone(), entry.clone());
                                    background_with_model(
                                        state.clone(),
                                        window,
                                        cx,
                                        move |library| {
                                            library.import(&root, &entry)?;
                                            Ok((library.notes()?, library.scan(&root)?))
                                        },
                                        |browser, (notes, scan), _, _| {
                                            browser.notes = notes;
                                            browser.scan = Some(scan);
                                        },
                                    );
                                }),
                        );
                    }
                    rows = rows.child(row);
                }
            }
            content = content.child(actions);
        } else {
            let (create_state, input) = (state.clone(), new_name.clone());
            content = content.child(
                div()
                    .h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&new_name)))
                    .child(
                        Button::new("new-okfgraph-note")
                            .label(tr(cx, "Create"))
                            .disabled(browser.busy)
                            .on_click(move |_, window, cx| {
                                let name = input.read(cx).value().to_string();
                                let input = input.clone();
                                background_with_model(
                                    create_state.clone(),
                                    window,
                                    cx,
                                    move |library| {
                                        library.create_note(&name)?;
                                        library.notes()
                                    },
                                    move |browser, notes, window, cx| {
                                        browser.notes = notes;
                                        input.update(cx, |input, cx| {
                                            input.set_value("", window, cx)
                                        });
                                    },
                                );
                            }),
                    ),
            );
            let mut group = None;
            for head in &browser.notes {
                let (folder, name) = split_path(&head.virtual_path);
                if group != Some(folder) {
                    rows = rows.child(folder_heading(folder, cx));
                    group = Some(folder);
                }
                let (state, id) = (state.clone(), head.id.clone());
                let (icon, label) = status(library_status(head, browser.scan.as_ref()));
                let favorite_state = state.clone();
                let favorite_id = head.id.clone();
                let favorite = !head.favorite;
                let favorite_label = if head.favorite {
                    "Remove from Favourites"
                } else {
                    "Add to Favourites"
                };
                rows = rows.child(
                    div()
                        .h_flex()
                        .pl_3()
                        .gap_1()
                        .child(
                            div().flex_1().child(
                                Button::new(SharedString::from(head.id.clone()))
                                    .icon(icon)
                                    .label(name.to_owned())
                                    .tooltip(tr(cx, label))
                                    .accessibility_label(format!("{name} · {}", tr(cx, label)))
                                    .ghost()
                                    .disabled(browser.busy)
                                    .on_click(move |_, window, cx| {
                                        open_note(state.clone(), id.clone(), window, cx)
                                    }),
                            ),
                        )
                        .child(
                            Button::new(SharedString::from(format!("favorite-{}", head.id)))
                                .icon(if head.favorite {
                                    IconName::BookmarkCheck
                                } else {
                                    IconName::Bookmark
                                })
                                .ghost()
                                .compact()
                                .toggled(head.favorite)
                                .tooltip(tr(cx, favorite_label))
                                .accessibility_label(format!("{}: {name}", tr(cx, favorite_label)))
                                .disabled(browser.busy)
                                .on_click(move |_, window, cx| {
                                    let id = favorite_id.clone();
                                    background(
                                        favorite_state.clone(),
                                        window,
                                        cx,
                                        move |library| library.set_favorite(&id, favorite),
                                        move |browser, saved, _, _| {
                                            if let Some(head) = browser.notes.iter_mut().find(|head| head.id == saved.id) {
                                                head.favorite = saved.favorite;
                                            }
                                        },
                                    );
                                }),
                        ),
                );
            }
        }

        dialog
            .title(tr(cx, "OKFGraph Library"))
            .w(px(670.))
            .child(content.child(rows))
    });
}

fn split_path(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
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

fn folder_heading(folder: &str, cx: &App) -> impl IntoElement {
    div()
        .h_flex()
        .gap_2()
        .items_center()
        .text_sm()
        .child(Icon::new(IconName::FolderOpen).size(px(14.)))
        .child(
            if folder.is_empty() {
                tr(cx, "Source")
            } else {
                folder
            }
            .to_owned(),
        )
}
