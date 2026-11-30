use super::*;
use calmmd_core::core::paths::{basename, dirname, path_key};
use gpui_kit::{assets::IconName, component::Icon};

#[derive(Clone, Copy, PartialEq)]
enum FileOperation {
    OpenExternal,
    Export(&'static str),
    SelectTab,
    #[cfg(feature = "okfgraph-library")]
    Library(database::Operation),
    Open,
    OpenInTab,
    Bookmark,
    Rename,
    Duplicate,
    Move,
    Reveal,
    CopyPath,
    Trash,
    NewDocument,
    NewFolder,
    CloseRoot,
    #[cfg(feature = "okfgraph-library")]
    Ingest,
    #[cfg(feature = "okfgraph-library")]
    OpenOriginal,
}

#[derive(Clone, PartialEq, Action)]
#[action(namespace = calmmd, no_json)]
struct FileAction {
    path: String,
    operation: FileOperation,
}

#[cfg(feature = "okfgraph-library")]
pub(super) fn library_action(path: String, operation: database::Operation) -> Box<dyn Action> {
    Box::new(FileAction {
        path,
        operation: FileOperation::Library(operation),
    })
}

#[cfg(feature = "okfgraph-library")]
pub(super) fn open_original_action(path: String) -> Box<dyn Action> {
    Box::new(FileAction {
        path,
        operation: FileOperation::OpenOriginal,
    })
}

pub(super) fn select_tab(path: String) -> Box<dyn Action> {
    Box::new(FileAction {
        path,
        operation: FileOperation::SelectTab,
    })
}

pub(super) fn export_submenu(
    menu: PopupMenu,
    path: &str,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let path = path.to_owned();
    menu.submenu_with_icon(
        Some(file_icons::menu_action(IconName::FileDown)),
        tr(cx, "Export"),
        window,
        cx,
        move |mut menu, _, cx| {
            for (label, ext) in [
                ("PDF...", "pdf"),
                ("HTML...", "html"),
                ("Word (.docx)…", "docx"),
                ("Excel (.xlsx)…", "xlsx"),
                ("PowerPoint (.pptx)…", "pptx"),
            ] {
                menu = menu.menu_with_icon(
                    tr(cx, label),
                    file_icons::menu_action(IconName::FileDown),
                    Box::new(FileAction {
                        path: path.clone(),
                        operation: FileOperation::Export(ext),
                    }),
                );
            }
            menu.scrollable(false)
        },
    )
}

pub(super) fn register(cx: &mut App, windows: &WindowList) {
    let windows = windows.clone();
    cx.on_action(move |action: &FileAction, cx| {
        let Some(entry) = active_entry(&windows, cx) else {
            return;
        };
        let action = action.clone();
        after_window_action(cx, entry.handle, move |window, cx| {
            execute(action, entry.view, window, cx)
        });
    });
}

fn execute(action: FileAction, view: Entity<AppView>, window: &mut Window, cx: &mut App) {
    let active_view = view.read(cx);
    let state = active_view.state.clone();
    let platform = active_view.platform.clone();
    let path = action.path;
    match action.operation {
        FileOperation::SelectTab => state.update(cx, |s, cx| s.open_document(&path, cx)),
        FileOperation::Export(ext) => match ext {
            "pdf" | "html" => parity::export_options(view, window, cx, ext == "pdf", Some(&path)),
            _ => office::export(&view, Some(&path), ext, cx),
        },
        #[cfg(feature = "okfgraph-library")]
        FileOperation::Library(op) => database::execute(op, path, state, window, cx),
        #[cfg(feature = "okfgraph-library")]
        FileOperation::Ingest => {
            let database = active_view.sidebar.read(cx).database.clone();
            database.update(cx, |database, cx| database.ingest(&path, window, cx));
        }
        #[cfg(feature = "okfgraph-library")]
        FileOperation::OpenOriginal => {
            use calmmd_core::core::document_ref::DocumentRef;
            let DocumentRef::Library {
                library_id,
                note_id,
            } = DocumentRef::from_key(&path)
            else {
                return;
            };
            let result = state.read(cx).services().library().and_then(|library| {
                if library.id() != library_id {
                    return Err("This library is unavailable.".into());
                }
                let original = library.note(&note_id)?.head.original_path()?;
                Ok(original)
            });
            let result = match result {
                Ok(original)
                    if original
                        .to_str()
                        .is_some_and(|path| viewer::Format::of(path).is_some()) =>
                {
                    state.update(cx, |state, cx| {
                        state.open_in_new_tab(&original.to_string_lossy(), cx)
                    });
                    Ok(())
                }
                Ok(original) => platform.open_original(&original),
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                let message = format!("{} {error}", tr(cx, "Could not open the original file."));
                state.update(cx, |state, cx| state.set_message(message, cx));
            }
        }
        FileOperation::Open | FileOperation::OpenInTab => state.update(cx, |state, cx| {
            let new_tab = action.operation == FileOperation::OpenInTab;
            if viewer::Format::of(&path).is_some() && !Path::new(&path).is_dir() {
                if new_tab {
                    state.open_in_new_tab(&path, cx);
                } else {
                    state.open_document(&path, cx);
                }
            } else {
                state.open_favourite(&path, new_tab, cx)
            }
        }),
        FileOperation::Bookmark => state.update(cx, |state, cx| state.toggle_favourite(&path, cx)),
        FileOperation::CloseRoot => state.update(cx, |state, cx| {
            if let Err(error) = state.close_root(&path, cx) {
                state.set_message(error, cx);
            }
        }),
        FileOperation::Reveal => {
            if let Err(error) = platform.reveal(Path::new(&path)) {
                state.update(cx, |state, cx| state.set_message(error, cx));
            }
        }
        FileOperation::OpenExternal => {
            if file_icons::supported(&path) {
                let source = state
                    .read(cx)
                    .services()
                    .workspace
                    .resolve(state.read(cx).window_label(), &path);
                if let Err(error) = source.and_then(|path| platform.open_original(Path::new(&path)))
                {
                    state.update(cx, |s, cx| s.set_message(error, cx));
                }
            }
        }
        FileOperation::CopyPath => platform.copy(&path, cx),
        FileOperation::Rename
        | FileOperation::Duplicate
        | FileOperation::Move
        | FileOperation::NewDocument
        | FileOperation::NewFolder => {
            let (title, hint, initial) = match action.operation {
                FileOperation::Rename => ("Rename", "Name", basename(&path)),
                FileOperation::Duplicate => (
                    "Duplicate",
                    "Name",
                    format!(
                        "{} copy{}",
                        Path::new(&path)
                            .file_stem()
                            .unwrap_or_default()
                            .to_string_lossy(),
                        Path::new(&path)
                            .extension()
                            .map(|ext| format!(".{}", ext.to_string_lossy()))
                            .unwrap_or_default()
                    ),
                ),
                FileOperation::Move => ("Move to Folder", "Destination folder", dirname(&path)),
                FileOperation::NewDocument => ("New Document", "Name", "Untitled.md".into()),
                FileOperation::NewFolder => ("New Folder", "Name", "".into()),
                _ => unreachable!(),
            };
            crate::menu_dialogs::text_prompt(
                window,
                cx,
                title,
                hint,
                &initial,
                move |value, _, cx| {
                    if !state.update(cx, |state, cx| state.flush_before_close(cx)) {
                        return Err("Could not save pending edits.".into());
                    }
                    let workspace = &state.read(cx).services().workspace;
                    let label = state.read(cx).window_label();
                    let created = match action.operation {
                        FileOperation::Rename => workspace.rename_document(label, &path, value)?,
                        FileOperation::Move => {
                            workspace.move_document(label, &path, value, None)?
                        }
                        FileOperation::Duplicate => {
                            workspace.duplicate_document(label, &path, value)?
                        }
                        FileOperation::NewDocument => {
                            workspace.create_document(label, Some(&path), value, None)?
                        }
                        FileOperation::NewFolder => {
                            workspace.create_folder(label, Some(&path), value)?
                        }
                        _ => unreachable!(),
                    };
                    if matches!(
                        action.operation,
                        FileOperation::NewDocument | FileOperation::Duplicate
                    ) {
                        if let Some(path) = created["path"].as_str() {
                            if calmmd_core::core::paths::is_markdown_path(path)
                                || viewer::Format::of(path).is_some()
                            {
                                state.update(cx, |state, cx| state.open_document(path, cx));
                            }
                        }
                    }
                    Ok(())
                },
            );
        }
        FileOperation::Trash => {
            let name = basename(&path);
            window.open_dialog(cx, move |dialog, _, cx| {
                let (state, path) = (state.clone(), path.clone());
                dialog
                    .title(tr(cx, "Move to Trash"))
                    .child(Label::new(name.clone()))
                    .footer(
                        div()
                            .h_flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("cancel-trash")
                                    .label(tr(cx, "Cancel"))
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .child(
                                Button::new("confirm-trash")
                                    .label(tr(cx, "Move to Trash"))
                                    .primary()
                                    .on_click(move |_, window, cx| {
                                        state.update(cx, |state, cx| {
                                            if !state.flush_before_close(cx) {
                                                return;
                                            }
                                            if let Err(error) = state
                                                .services()
                                                .workspace
                                                .trash_document(state.window_label(), &path, true)
                                            {
                                                state.set_message(error, cx);
                                            }
                                        });
                                        window.close_dialog(cx);
                                    }),
                            ),
                    )
            });
        }
    }
}

struct DraggedNote {
    path: String,
    window: String,
}

struct NoteDragPreview(String);
impl Render for NoteDragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_1()
            .rounded_md()
            .bg(Theme::global(cx).muted)
            .child(Label::new(self.0.clone()))
    }
}

struct Entry {
    path: String,
    depth: usize,
    kind: EntryKind,
}

enum EntryKind {
    Folder { open: bool, root: bool },
    Document,
    Favourite,
}

impl Entry {
    fn row(
        self,
        state: &Entity<WorkspaceState>,
        favourites: &HashSet<String>,
        selected_source: Option<&str>,
        badge: Option<(IconName, &'static str)>,
        cx: &mut Context<SidebarPanel>,
    ) -> AnyElement {
        let path = self.path;
        let name = basename(&path);
        let marked = favourites.contains(&path_key(&path));
        let root = state
            .read(cx)
            .folders()
            .iter()
            .any(|folder| path_key(folder) == path_key(&path));
        let directory = matches!(self.kind, EntryKind::Folder { .. }) || Path::new(&path).is_dir();
        let favourite = matches!(self.kind, EntryKind::Favourite);
        let can_open = calmmd_core::core::paths::is_markdown_path(&path)
            || viewer::Format::of(&path).is_some();
        let selected_path = selected_source.or_else(|| state.read(cx).active());
        let selected = selected_path.is_some_and(|active| path_key(active) == path_key(&path));
        let icon: AnyElement = match self.kind {
            EntryKind::Folder { open, .. } => file_icons::folder(open, cx).into_any_element(),
            EntryKind::Favourite if directory => file_icons::folder(false, cx).into_any_element(),
            EntryKind::Document | EntryKind::Favourite => {
                file_icons::file(&path, cx).into_any_element()
            }
        };
        let theme = Theme::global(cx);
        let accent = theme.accent;
        let entry_variant = ButtonCustomVariant::new(cx);
        let bookmark_variant = navigation_action_variant(cx).foreground(if marked {
            accent
        } else {
            theme.muted_foreground
        });
        let caption = div()
            .h_flex()
            .w_full()
            .min_w(px(0.))
            .gap_2()
            .items_center()
            .when_some(
                match self.kind {
                    EntryKind::Folder { open, .. } => Some(open),
                    _ => None,
                },
                |row, open| {
                    row.child(
                        Icon::new(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(px(13.)),
                    )
                },
            )
            .child(icon)
            .child(
                div()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(name.clone()),
            )
            .when_some(badge, |row, (icon, _)| {
                row.child(
                    Icon::new(icon)
                        .size(px(12.))
                        .text_color(theme.muted_foreground),
                )
            });
        let dragged = (!directory && Path::new(&path).is_file()).then(|| DraggedNote {
            path: path.clone(),
            window: state.read(cx).window_label().to_owned(),
        });
        let destination = directory.then(|| path.clone());
        let drop_state = state.clone();
        let open = path.clone();
        let middle = path.clone();
        let bookmark = path.clone();
        let close = path.clone();
        let menu_path = path.clone();
        let mark_title = tr(
            cx,
            if marked {
                "Remove from Favourites"
            } else {
                "Add to Favourites"
            },
        );
        let scope = if favourite {
            "favourite"
        } else if root {
            "root"
        } else {
            "tree"
        };
        let row = navigation_highlight(
            div().id(SharedString::from(format!("{scope}:{path}"))),
            selected,
            accent,
        )
        .h_flex()
        .items_center()
        .pl(px(2. + self.depth as f32 * 14.))
        .pr_1()
        .min_w(px(0.))
        .w_full()
        .when(can_open && !directory, |row| {
            row.on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |sidebar, _, _, cx| {
                    cx.stop_propagation();
                    sidebar.selected_source = Some(middle.clone());
                    sidebar
                        .state
                        .update(cx, |s, cx| s.open_in_new_tab(&middle, cx));
                    cx.notify();
                }),
            )
        })
        .when_some(dragged, |row, note| {
            row.on_drag(note, |note, _, _, cx| {
                cx.new(|_| NoteDragPreview(basename(&note.path)))
            })
        })
        .when_some(destination, |row, destination| {
            row.drag_over::<DraggedNote>(move |style, _, _, _| style.bg(accent.opacity(0.24)))
                .on_drop::<DraggedNote>(move |note, _, cx| {
                    cx.stop_propagation();
                    drop_state.update(cx, |state, cx| {
                        if state.window_label() != note.window
                            || path_key(&dirname(&note.path)) == path_key(&destination)
                        {
                            return;
                        }
                        if let Err(error) = state.services().workspace.move_document(
                            state.window_label(),
                            &note.path,
                            &destination,
                            None,
                        ) {
                            state.set_message(error, cx);
                        }
                    });
                })
        })
        .child(
            Button::new("entry")
                .child(caption)
                .accessibility_label(name)
                .tooltip(badge.map_or_else(
                    || path.clone(),
                    |(_, label)| format!("{} - {}", path, tr(cx, label)),
                ))
                .custom(entry_variant)
                .compact()
                .flex_grow(1.)
                .flex_shrink(1.)
                .min_w(px(0.))
                .on_click(cx.listener(move |sidebar, _, _, cx| {
                    sidebar.selected_source = Some(open.clone());
                    cx.notify();
                    match self.kind {
                        EntryKind::Folder { root, .. } => {
                            let expanded = if root {
                                &mut sidebar.collapsed_roots
                            } else {
                                &mut sidebar.expanded
                            };
                            if !expanded.remove(&open) {
                                expanded.insert(open.clone());
                            }
                            cx.notify();
                        }
                        EntryKind::Favourite => {
                            sidebar.collapsed_roots.remove(&open);
                            sidebar.expanded.insert(open.clone());
                            if directory || can_open {
                                sidebar
                                    .state
                                    .update(cx, |state, cx| state.open_favourite(&open, false, cx));
                            }
                        }
                        EntryKind::Document if can_open => sidebar
                            .state
                            .update(cx, |state, cx| state.open_document(&open, cx)),
                        EntryKind::Document => {}
                    }
                })),
        )
        .child(
            Button::new("bookmark")
                .icon(if marked {
                    IconName::BookmarkCheck
                } else {
                    IconName::Bookmark
                })
                .custom(bookmark_variant)
                .small()
                .flex_shrink_0()
                .toggled(marked)
                .tooltip(mark_title)
                .accessibility_label(mark_title)
                .on_click(move |_, window, cx| {
                    window.dispatch_action(
                        Box::new(FileAction {
                            path: bookmark.clone(),
                            operation: FileOperation::Bookmark,
                        }),
                        cx,
                    )
                }),
        )
        .when(root, |row| {
            row.child(
                Button::new("close-root")
                    .icon(IconName::X)
                    .custom(navigation_action_variant(cx))
                    .small()
                    .tooltip(tr(cx, "Close Folder"))
                    .accessibility_label(tr(cx, "Close Folder"))
                    .on_click(move |_, window, cx| {
                        window.dispatch_action(
                            Box::new(FileAction {
                                path: close.clone(),
                                operation: FileOperation::CloseRoot,
                            }),
                            cx,
                        )
                    }),
            )
        })
        .context_menu(move |menu, window, cx| {
            context_menu(
                menu, &menu_path, directory, root, favourite, marked, window, cx,
            )
        });
        div().px_1().child(row).into_any_element()
    }
}

fn context_menu(
    mut menu: PopupMenu,
    path: &str,
    directory: bool,
    root: bool,
    favourite: bool,
    marked: bool,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let add = |menu: PopupMenu, label, icon, operation| {
        let icon = if operation == FileOperation::Open {
            file_icons::menu_file(path)
        } else if operation == FileOperation::Bookmark && marked {
            tabler!("bookmark-off")
        } else {
            file_icons::menu_action(icon)
        };
        menu.menu_with_icon(
            tr(cx, label),
            icon,
            Box::new(FileAction {
                path: path.to_owned(),
                operation,
            }),
        )
    };
    if directory {
        menu = add(
            menu,
            "New Document",
            IconName::FilePlus,
            FileOperation::NewDocument,
        );
        menu = add(
            menu,
            "New Folder",
            IconName::FolderPlus,
            FileOperation::NewFolder,
        );
        if root {
            menu = add(menu, "Close Folder", IconName::X, FileOperation::CloseRoot);
        }
    } else if calmmd_core::core::paths::is_markdown_path(path) || viewer::Format::of(path).is_some()
    {
        menu = add(menu, "Open", IconName::FileText, FileOperation::Open);
        menu = add(
            menu,
            "Open in New Tab",
            IconName::SquareArrowOutUpRight,
            FileOperation::OpenInTab,
        );
    }
    if !directory {
        menu = add(
            menu,
            "Open in Default App",
            IconName::ExternalLink,
            FileOperation::OpenExternal,
        );
        menu = add(
            menu.separator(),
            "Duplicate",
            IconName::Copy,
            FileOperation::Duplicate,
        );
    }
    if !root {
        menu = add(
            menu,
            "Move to Folder",
            IconName::FolderInput,
            FileOperation::Move,
        );
        menu = add(menu, "Rename", IconName::Pencil, FileOperation::Rename);
    }
    #[cfg(feature = "okfgraph-library")]
    if directory || file_icons::supported(path) {
        menu = add(
            menu.separator(),
            if directory {
                "Ingest Folder"
            } else {
                "Ingest File"
            },
            IconName::Database,
            FileOperation::Ingest,
        );
    }
    menu = add(
        menu.separator(),
        "Reveal in File Manager",
        IconName::FolderOpen,
        FileOperation::Reveal,
    );
    menu = add(
        menu,
        "Copy Path",
        IconName::Clipboard,
        FileOperation::CopyPath,
    );
    menu = add(
        menu,
        if marked {
            "Remove from Favourites"
        } else {
            "Add to Favourites"
        },
        IconName::Bookmark,
        FileOperation::Bookmark,
    );
    if !root && !favourite {
        menu = add(
            menu.separator(),
            "Move to Trash",
            IconName::Trash,
            FileOperation::Trash,
        );
    }
    if !directory && calmmd_core::core::paths::is_markdown_path(path) {
        menu = export_submenu(menu.separator(), path, window, cx);
    }
    menu.scrollable(false)
}

impl SidebarPanel {
    fn source_badge(&self, path: &str, cx: &App) -> Option<(IconName, &'static str)> {
        #[cfg(feature = "okfgraph-library")]
        {
            self.database.read(cx).source_badge(path)
        }
        #[cfg(not(feature = "okfgraph-library"))]
        {
            let _ = (path, cx);
            None
        }
    }

    pub(super) fn files_header(&self, cx: &App) -> AnyElement {
        let roots = self.state.read(cx).folders();
        let target = self
            .selected_source
            .as_ref()
            .filter(|path| {
                roots
                    .iter()
                    .any(|root| calmmd_core::core::paths::is_within(path, root))
                    && Path::new(path).exists()
            })
            .cloned();
        let parent = target.as_ref().map(|path| {
            if Path::new(path).is_dir() {
                path.clone()
            } else {
                dirname(path)
            }
        });
        let header = div()
            .h_flex()
            .items_center()
            .gap_1()
            .px_2()
            .pb_2()
            .child(file_icons::folder(true, cx))
            .child(div().flex_1().child(Label::new(tr(cx, "Filesystem"))))
            .child(
                Button::new("new-source-note")
                    .icon(tabler!("file-plus"))
                    .ghost()
                    .compact()
                    .tooltip(tr(cx, "New Document"))
                    .accessibility_label(tr(cx, "New Document"))
                    .on_click(move |_, window, cx| {
                        if let Some(path) = &parent {
                            window.dispatch_action(
                                Box::new(FileAction {
                                    path: path.clone(),
                                    operation: FileOperation::NewDocument,
                                }),
                                cx,
                            )
                        } else {
                            window.dispatch_action(Box::new(NewDocument), cx)
                        }
                    }),
            )
            .child(
                Button::new("add-filesystem-root")
                    .icon(tabler!("folder-plus"))
                    .ghost()
                    .compact()
                    .tooltip(tr(cx, "Add Folder"))
                    .accessibility_label(tr(cx, "Add Folder"))
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenFolder), cx)),
            );
        #[cfg(feature = "okfgraph-library")]
        let header = {
            let database = self.database.clone();
            header.child(
                Button::new("ingest-source-selection")
                    .icon(tabler!("database"))
                    .ghost()
                    .compact()
                    .tooltip(tr(cx, "Ingest"))
                    .accessibility_label(tr(cx, "Ingest"))
                    .disabled(target.is_none() || database.read(cx).busy())
                    .on_click(move |_, window, cx| {
                        if let Some(path) = &target {
                            database.update(cx, |db, cx| db.ingest(path, window, cx));
                        }
                    }),
            )
        };
        header.flex_shrink_0().into_any_element()
    }

    pub(super) fn render_files(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = self.state.read(cx);
        let values = state.favourites();
        let roots = state.folders().to_vec();
        let favourites: HashSet<_> = values.iter().map(|path| path_key(path)).collect();
        let mut entries = Vec::new();
        for path in &roots {
            let open = !self.collapsed_roots.contains(path);
            entries.push(Entry {
                path: path.clone(),
                depth: 0,
                kind: EntryKind::Folder { open, root: true },
            });
            if open {
                walk(
                    state,
                    path,
                    1,
                    &self.expanded,
                    &mut HashSet::new(),
                    &mut entries,
                );
            }
        }

        let mut view = div().v_flex();
        let theme = Theme::global(cx);
        let accent = theme.accent;
        let border = theme.border;
        let collapsed = self.favourites_collapsed;
        view = view.child(
            div().px_1().child(
                navigation_highlight(div().id("favourites-row"), false, accent).child(
                    Button::new("favourites-section")
                        .custom(ButtonCustomVariant::new(cx))
                        .compact()
                        .w_full()
                        .toggled(!collapsed)
                        .accessibility_label(tr(cx, "Favourites"))
                        .tooltip(tr(
                            cx,
                            if collapsed {
                                "Expand Favourites"
                            } else {
                                "Collapse Favourites"
                            },
                        ))
                        .child(
                            div()
                                .h_flex()
                                .w_full()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(if collapsed {
                                        IconName::ChevronRight
                                    } else {
                                        IconName::ChevronDown
                                    })
                                    .size(px(13.)),
                                )
                                .child(Icon::new(IconName::Star).size(px(15.)).text_color(accent))
                                .child(Label::new(tr(cx, "Favourites"))),
                        )
                        .on_click(cx.listener(|sidebar, _, _, cx| {
                            sidebar.favourites_collapsed = !sidebar.favourites_collapsed;
                            cx.notify();
                        })),
                ),
            ),
        );
        if !collapsed {
            for path in values {
                if !Path::new(&path).is_dir() && !file_icons::supported(&path) {
                    continue;
                }
                let badge = self.source_badge(&path, cx);
                view = view.child(
                    Entry {
                        path,
                        depth: 1,
                        kind: EntryKind::Favourite,
                    }
                    .row(
                        &self.state,
                        &favourites,
                        self.selected_source.as_deref(),
                        badge,
                        cx,
                    ),
                );
            }
        }
        view = view.child(div().mx_2().my_1().border_t_1().border_color(border));
        if entries.is_empty() {
            view = view.child(
                div()
                    .px_3()
                    .py_2()
                    .child(Label::new(tr(cx, "No open folders"))),
            );
        }
        for entry in entries {
            let badge = self.source_badge(&entry.path, cx);
            view = view.child(entry.row(
                &self.state,
                &favourites,
                self.selected_source.as_deref(),
                badge,
                cx,
            ));
        }
        view.into_any_element()
    }
}

fn walk(
    state: &WorkspaceState,
    dir: &str,
    depth: usize,
    expanded: &HashSet<String>,
    seen: &mut HashSet<std::path::PathBuf>,
    entries: &mut Vec<Entry>,
) {
    if depth > 32 || entries.len() >= 5000 {
        return;
    }
    let Ok(canonical) = std::fs::canonicalize(dir) else {
        return;
    };
    if !seen.insert(canonical) {
        return;
    }
    let Ok(children) = calmmd_core::tree::list(Path::new(dir), false) else {
        return;
    };
    for child in children {
        if entries.len() >= 5000 {
            break;
        }
        if !child.is_dir && !file_icons::supported(&child.name) {
            continue;
        }
        if state
            .services()
            .workspace
            .resolve(state.window_label(), &child.path)
            .is_err()
        {
            continue;
        }
        let open = child.is_dir && expanded.contains(&child.path);
        let kind = if child.is_dir {
            EntryKind::Folder { open, root: false }
        } else {
            EntryKind::Document
        };
        entries.push(Entry {
            path: child.path.clone(),
            depth,
            kind,
        });
        if open {
            walk(state, &child.path, depth + 1, expanded, seen, entries);
        }
    }
}
