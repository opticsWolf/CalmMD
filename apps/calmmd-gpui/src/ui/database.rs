use super::*;
use calmmd_core::core::{
    document_ref::DocumentRef,
    library::{IngestReport, NoteHead, SourceStatus},
    paths::{basename, dirname, is_within},
};
use gpui_kit::assets::IconName;
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Operation {
    Open,
    OpenInTab,
    Create,
    Rename,
    Move,
    Duplicate,
    Bookmark,
    CopyPath,
    Delete,
}

fn menu_entry(
    menu: PopupMenu,
    label: &'static str,
    icon: IconName,
    key: &str,
    operation: Operation,
    cx: &App,
) -> PopupMenu {
    menu.menu_with_icon(
        tr(cx, label),
        file_icons::menu_action(icon),
        files::library_action(key.to_owned(), operation),
    )
}

pub(super) fn execute(
    operation: Operation,
    key: String,
    state: Entity<WorkspaceState>,
    window: &mut Window,
    cx: &mut App,
) {
    if matches!(operation, Operation::Open | Operation::OpenInTab) {
        state.update(cx, |s, cx| {
            if operation == Operation::Open {
                s.open_document(&key, cx)
            } else {
                s.open_in_new_tab(&key, cx)
            }
        });
        return;
    }
    let result = (|| -> Result<(), String> {
        let library = state.read(cx).services().library()?;
        let note = match DocumentRef::from_key(&key) {
            DocumentRef::Library {
                library_id,
                note_id,
            } if library_id == library.id() => Some(library.note(&note_id)?.head),
            _ if matches!(operation, Operation::Create | Operation::CopyPath) => None,
            _ => return Err("This library is unavailable.".into()),
        };
        let path = note.as_ref().map_or(key.as_str(), |n| &n.virtual_path);
        if operation == Operation::CopyPath {
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(path.to_owned()));
            return Ok(());
        }
        if let Some(head) = &note {
            if operation == Operation::Bookmark {
                library.set_favorite(&head.id, !head.favorite)?;
                return Ok(());
            }
            if operation == Operation::Delete {
                let key = key.clone();
                let id = head.id.clone();
                if !state.update(cx, |s, cx| s.flush_before_close(cx)) {
                    return Ok(());
                }
                let revision = library.note(&id)?.head.revision;
                let caption = path.to_owned();
                let state = state.clone();
                window.open_dialog(cx, move |dialog, _, cx| {
                    let (state, library, key, id) =
                        (state.clone(), library.clone(), key.clone(), id.clone());
                    dialog
                        .title(tr(cx, "Delete library note"))
                        .child(Label::new(caption.clone()))
                        .child(Label::new(tr(
                            cx,
                            "This removes the note and its revision history from the library.",
                        )))
                        .footer(
                            div()
                                .h_flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("cancel-library-delete")
                                        .label(tr(cx, "Cancel"))
                                        .on_click(|_, window, cx| window.close_dialog(cx)),
                                )
                                .child(
                                    Button::new("confirm-library-delete")
                                        .label(tr(cx, "Delete"))
                                        .primary()
                                        .on_click(move |_, window, cx| {
                                            state.update(cx, |s, cx| {
                                                if !s.flush_before_close(cx) {
                                                    return;
                                                }
                                                match library.delete_note(&id, revision) {
                                                    Ok(()) if s.tabs().contains(&key) => {
                                                        s.close_tab(&key, cx)
                                                    }
                                                    Ok(()) => {}
                                                    Err(err) => s.set_message(err, cx),
                                                }
                                            });
                                            window.close_dialog(cx);
                                        }),
                                ),
                        )
                });
                return Ok(());
            }
        }
        let folder = if note.is_some() {
            dirname(path)
        } else {
            path.to_owned()
        };
        let name = basename(path);
        let (title, hint, initial) = match operation {
            Operation::Create => ("New library note", "Name", "Untitled.md".to_owned()),
            Operation::Rename => ("Rename", "Name", name.clone()),
            Operation::Duplicate => (
                "Duplicate",
                "Name",
                format!(
                    "{} copy.md",
                    Path::new(&name)
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                ),
            ),
            Operation::Move => ("Move to Folder", "Virtual folder path", folder.clone()),
            _ => return Ok(()),
        };
        let state = state.clone();
        crate::menu_dialogs::text_prompt(window, cx, title, hint, &initial, move |value, _, cx| {
            if !state.update(cx, |s, cx| s.flush_before_close(cx)) {
                return Err("Could not save pending edits.".into());
            }
            let (folder, name, note, library, state, value) = (
                folder.clone(),
                name.clone(),
                note.clone(),
                library.clone(),
                state.clone(),
                value.to_owned(),
            );
            cx.spawn(async move |cx| {
                let db_id = library.id().to_owned();
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        match (operation, note) {
                            (Operation::Create, _) => library.create_note_in(&folder, &value, ""),
                            (Operation::Duplicate, Some(note)) => library.create_note_in(
                                &folder,
                                &value,
                                &library.note(&note.id)?.markdown,
                            ),
                            (Operation::Rename, Some(note)) => {
                                library.relocate_note(&note.id, &folder, &value)
                            }
                            (Operation::Move, Some(note)) => {
                                library.relocate_note(&note.id, &value, &name)
                            }
                            _ => Err("Library note not found.".into()),
                        }
                    })
                    .await;
                let _ = state.update(cx, |s, cx| match result {
                    Ok(note) if matches!(operation, Operation::Create | Operation::Duplicate) => {
                        s.open_document(&DocumentRef::library(db_id, note.id).key(), cx)
                    }
                    Ok(_) => {}
                    Err(err) => s.set_message(err, cx),
                });
            })
            .detach();
            Ok(())
        });
        Ok(())
    })();
    if let Err(err) = result {
        state.update(cx, |s, cx| s.set_message(err, cx));
    }
}

#[derive(Default)]
struct Folder {
    folders: BTreeMap<String, Folder>,
    notes: Vec<NoteHead>,
}

impl Folder {
    fn insert(&mut self, note: NoteHead) {
        let mut folder = self;
        let mut parts = note.virtual_path.split('/').peekable();
        while let Some(name) = parts.next() {
            if parts.peek().is_none() {
                break;
            }
            folder = folder.folders.entry(name.to_owned()).or_default();
        }
        folder.notes.push(note);
    }
}

type SourceStamp = (Option<std::time::SystemTime>, u64, i64);

#[derive(Default)]
struct SourceMonitor {
    stamps: BTreeMap<String, SourceStamp>,
    statuses: BTreeMap<String, SourceStatus>,
}

impl SourceMonitor {
    fn check(
        &mut self,
        library: &calmmd_core::core::library::Library,
        notes: &[NoteHead],
        folders: &[String],
    ) {
        let roots: Vec<_> = folders
            .iter()
            .filter_map(|folder| std::fs::canonicalize(folder).ok())
            .collect();
        let mut present = HashSet::new();
        for note in notes {
            let path = Path::new(&note.source_root).join(&note.source_path);
            if !roots.iter().any(|root| path.starts_with(root)) {
                continue;
            }
            present.insert(note.id.clone());
            let metadata = std::fs::metadata(&path).ok();
            let stamp = (
                metadata.as_ref().and_then(|m| m.modified().ok()),
                metadata.as_ref().map_or(0, |m| m.len()),
                note.revision,
            );
            if self.stamps.get(&note.id) == Some(&stamp) {
                continue;
            }
            match library.update_linked_source(note) {
                Ok(status) => {
                    self.stamps.insert(note.id.clone(), stamp);
                    self.statuses.insert(note.id.clone(), status);
                }
                Err(_) => {
                    self.statuses
                        .insert(note.id.clone(), SourceStatus::Unreadable);
                }
            }
        }
        self.stamps.retain(|id, _| present.contains(id));
        self.statuses.retain(|id, _| present.contains(id));
    }
}

pub(super) struct DatabaseTree {
    state: Entity<WorkspaceState>,
    root: Folder,
    library_id: String,
    favourites: Vec<NoteHead>,
    favourites_collapsed: bool,
    expanded: HashSet<String>,
    selected_folder: Option<String>,
    source_ids: BTreeMap<String, String>,
    loading: bool,
    pending: bool,
    linked: std::sync::Arc<Vec<NoteHead>>,
    statuses: BTreeMap<String, SourceStatus>,
    source_monitor: Option<Task<()>>,
    watcher: Option<gpui_kit::Task<()>>,
    error: Option<String>,
    ingesting: bool,
}

impl DatabaseTree {
    pub fn new(state: Entity<WorkspaceState>) -> Self {
        Self {
            state,
            root: Folder::default(),
            library_id: String::new(),
            favourites: Vec::new(),
            favourites_collapsed: false,
            expanded: HashSet::from(["Inbox".into(), "Imports".into(), "Notes".into()]),
            selected_folder: None,
            source_ids: Default::default(),
            loading: false,
            pending: false,
            watcher: None,
            source_monitor: None,
            linked: Default::default(),
            statuses: Default::default(),
            error: None,
            ingesting: false,
        }
    }

    pub(super) fn source_badge(&self, path: &str) -> Option<(IconName, &'static str)> {
        let key = calmmd_core::core::paths::path_key(
            &dunce::simplified(Path::new(path)).to_string_lossy(),
        );
        let id = self.source_ids.get(&key)?;
        Some(library::status(
            self.statuses
                .get(id)
                .copied()
                .unwrap_or(SourceStatus::Unscanned),
        ))
    }

    fn start_source_monitor(
        &mut self,
        library: Arc<calmmd_core::core::library::Library>,
        cx: &mut Context<Self>,
    ) {
        self.source_monitor = Some(cx.spawn(async move |view, cx| {
            let mut monitor = SourceMonitor::default();
            loop {
                let Ok((linked, folders)) = view.update(cx, |view, cx| {
                    (view.linked.clone(), view.state.read(cx).folders().to_vec())
                }) else {
                    break;
                };
                let library = library.clone();
                monitor = cx
                    .background_executor()
                    .spawn(async move {
                        monitor.check(&library, &linked, &folders);
                        monitor
                    })
                    .await;
                if view
                    .update(cx, |view, cx| {
                        if view.statuses != monitor.statuses {
                            view.statuses.clone_from(&monitor.statuses);
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(10))
                    .await;
            }
        }));
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.ingesting {
            self.pending = true;
            return;
        }
        self.pending = false;
        self.loading = true;
        self.error = None;
        let services = self.state.read(cx).services().clone();
        cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let library = services.library()?;
                    let changes = library.subscribe_changes();
                    Ok::<_, String>((library.clone(), library.notes()?, changes))
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.loading = false;
                match result {
                    Ok((library, notes, mut changes)) => {
                        if view.watcher.is_none() {
                            view.watcher = Some(cx.spawn(async move |view, cx| {
                                while changes.changed().await.is_ok() {
                                    if view.update(cx, |view, cx| view.refresh(cx)).is_err() {
                                        break;
                                    }
                                }
                            }));
                        }
                        view.library_id = library.id().to_owned();
                        view.favourites =
                            notes.iter().filter(|head| head.favorite).cloned().collect();
                        view.root = Folder::default();
                        view.state.update(cx, |s, cx| {
                            s.update_library_paths(&view.library_id, &notes, cx)
                        });
                        view.linked = std::sync::Arc::new(
                            notes
                                .iter()
                                .filter(|head| head.has_original())
                                .cloned()
                                .collect(),
                        );
                        view.source_ids = view
                            .linked
                            .iter()
                            .map(|head| {
                                let path = Path::new(&head.source_root).join(&head.source_path);
                                let key = calmmd_core::core::paths::path_key(
                                    &dunce::simplified(&path).to_string_lossy(),
                                );
                                (key, head.id.clone())
                            })
                            .collect();
                        if view.source_monitor.is_none() {
                            view.start_source_monitor(library, cx);
                        }
                        for note in notes {
                            view.root.insert(note);
                        }
                    }
                    Err(error) => view.error = Some(error),
                }
                if view.pending {
                    view.refresh(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn ingest(&mut self, selected: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let state = self.state.read(cx);
        let Some(root) = state
            .folders()
            .iter()
            .filter(|root| is_within(selected, root))
            .max_by_key(|root| root.len())
            .cloned()
        else {
            self.state.update(cx, |state, cx| {
                state.set_message("Select a file or folder in Filesystem.".into(), cx)
            });
            return;
        };
        let selected_path = match state
            .services()
            .workspace
            .resolve(state.window_label(), selected)
        {
            Ok(path) => PathBuf::from(path),
            Err(error) => {
                self.state
                    .update(cx, |state, cx| state.set_message(error, cx));
                return;
            }
        };
        let services = state.services().clone();
        let handle = window.window_handle();
        let name = basename(selected);
        self.ingesting = true;
        self.state.update(cx, |state, cx| {
            state.set_message(format!("Ingesting {name}…"), cx)
        });

        cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let library = services.library()?;
                    let report =
                        library.ingest_selection(Path::new(&root), &selected_path, |_| {})?;
                    Ok::<_, String>(report)
                })
                .await;
            let _ = handle.update(cx, |_, window, cx| {
                let Some(view) = view.upgrade() else { return };
                let report = view.update(cx, |view, cx| {
                    view.ingesting = false;
                    view.refresh(cx);
                    result
                });
                let workspace = view.read(cx).state.clone();
                match report {
                    Ok(report) => show_ingest_report(report, &workspace, window, cx),
                    Err(error) => workspace.update(cx, |state, cx| state.set_message(error, cx)),
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn ingesting(&self) -> bool {
        self.ingesting
    }

    pub fn busy(&self) -> bool {
        self.ingesting || self.loading
    }

    fn rows(
        &self,
        folder: &Folder,
        parent: &str,
        depth: usize,
        cx: &Context<Self>,
        rows: &mut Vec<AnyElement>,
    ) {
        let accent = Theme::global(cx).accent;
        let mut folders: Vec<_> = folder.folders.iter().collect();
        folders.sort_by(|(a, _), (b, _)| calmmd_core::tree::natural_cmp(a, b));
        let mut notes: Vec<_> = folder.notes.iter().collect();
        notes.sort_by(|a, b| calmmd_core::tree::natural_cmp(&a.virtual_path, &b.virtual_path));
        for (name, child) in folders {
            let path = if parent.is_empty() {
                name.clone()
            } else {
                format!("{parent}/{name}")
            };
            let open = self.expanded.contains(&path);
            let key = path.clone();
            let menu_path = path.clone();
            rows.push(
                div()
                    .px_1()
                    .child(
                        navigation_highlight(
                            div().id(SharedString::from(format!("database-folder-row:{path}"))),
                            self.selected_folder.as_ref() == Some(&path),
                            accent,
                        )
                        .pl(px(2. + depth as f32 * 14.))
                        .w_full()
                        .child(
                            Button::new(SharedString::from(format!("database-folder:{path}")))
                                .custom(ButtonCustomVariant::new(cx))
                                .compact()
                                .w_full()
                                .min_w(px(0.))
                                .tooltip(path.clone())
                                .accessibility_label(name.clone())
                                .child(
                                    div()
                                        .h_flex()
                                        .w_full()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            gpui_kit::component::Icon::new(if open {
                                                IconName::ChevronDown
                                            } else {
                                                IconName::ChevronRight
                                            })
                                            .size(px(13.)),
                                        )
                                        .child(caption(file_icons::folder(open, cx), name.clone())),
                                )
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.selected_folder = Some(key.clone());
                                    if !view.expanded.remove(&key) {
                                        view.expanded.insert(key.clone());
                                    }
                                    cx.notify();
                                })),
                        )
                        .context_menu(move |menu, _, cx| {
                            let menu = menu_entry(
                                menu,
                                "New library note",
                                IconName::FilePlus,
                                &menu_path,
                                Operation::Create,
                                cx,
                            );
                            menu_entry(
                                menu,
                                "Copy Path",
                                IconName::Clipboard,
                                &menu_path,
                                Operation::CopyPath,
                                cx,
                            )
                            .scrollable(false)
                        }),
                    )
                    .into_any_element(),
            );
            if open {
                self.rows(child, &path, depth + 1, cx, rows);
            }
        }
        for note in notes {
            rows.push(self.note_row(note, depth, "database-note", cx));
        }
    }

    fn note_row(
        &self,
        note: &NoteHead,
        depth: usize,
        scope: &str,
        cx: &Context<Self>,
    ) -> AnyElement {
        let accent = Theme::global(cx).accent;
        let key = DocumentRef::library(&self.library_id, &note.id).key();
        let selected = self.selected_folder.is_none()
            && self.state.read(cx).active_tab_key().as_deref() == Some(key.as_str());
        let name = basename(&note.virtual_path);
        let source_name = if note.source_path.is_empty() {
            &note.virtual_path
        } else {
            &note.source_path
        };
        let linked = note.has_original();
        let (status_icon, status) = library::status(if linked {
            self.statuses
                .get(&note.id)
                .copied()
                .unwrap_or(SourceStatus::Unscanned)
        } else {
            SourceStatus::LibraryOnly
        });
        let middle = key.clone();
        let menu_key = key.clone();
        let bookmark_key = key.clone();
        let favorite = note.favorite;
        let row = navigation_highlight(
            div().id(SharedString::from(format!("{scope}-row:{key}"))),
            selected,
            accent,
        )
        .h_flex()
        .items_center()
        .pl(px(2. + depth as f32 * 14.))
        .w_full()
        .pr_1()
        .on_mouse_down(
            MouseButton::Middle,
            cx.listener(move |view, _, _, cx| {
                cx.stop_propagation();
                view.selected_folder = None;
                view.state
                    .update(cx, |s, cx| s.open_in_new_tab(&middle, cx));
                cx.notify();
            }),
        )
        .child(
            Button::new(SharedString::from(format!("{scope}:{key}")))
                .custom(ButtonCustomVariant::new(cx))
                .compact()
                .flex_1()
                .min_w(px(0.))
                .tooltip(format!("{} · {}", note.virtual_path, tr(cx, status)))
                .accessibility_label(name.clone())
                .child(
                    div()
                        .h_flex()
                        .w_full()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(caption(file_icons::file(source_name, cx), name)),
                        )
                        .when(linked, |row| {
                            row.child(
                                gpui_kit::component::Icon::new(status_icon)
                                    .size(px(12.))
                                    .text_color(Theme::global(cx).muted_foreground),
                            )
                        }),
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.selected_folder = None;
                    view.state
                        .update(cx, |state, cx| state.open_document(&key, cx));
                })),
        );
        let mark = tr(
            cx,
            if favorite {
                "Remove from Favourites"
            } else {
                "Add to Favourites"
            },
        );
        let row = row.child(
            Button::new(SharedString::from(format!("{scope}-bookmark:{menu_key}")))
                .icon(if favorite {
                    IconName::BookmarkCheck
                } else {
                    IconName::Bookmark
                })
                .custom(navigation_action_variant(cx).foreground(if favorite {
                    accent
                } else {
                    Theme::global(cx).muted_foreground
                }))
                .small()
                .flex_shrink_0()
                .tooltip(mark)
                .accessibility_label(mark)
                .on_click(move |_, window, cx| {
                    window.dispatch_action(
                        files::library_action(bookmark_key.clone(), Operation::Bookmark),
                        cx,
                    )
                }),
        );
        let row = row.context_menu(move |menu, window, cx| {
            let add = |menu, label, icon, op| menu_entry(menu, label, icon, &menu_key, op, cx);
            let menu = add(menu, "Open", IconName::FileText, Operation::Open);
            let mut menu = add(
                menu,
                "Open in New Tab",
                IconName::SquareArrowOutUpRight,
                Operation::OpenInTab,
            );
            if linked {
                menu = menu.menu_with_icon(
                    tr(cx, "Open Original"),
                    file_icons::menu_action(IconName::ExternalLink),
                    files::open_original_action(menu_key.clone()),
                );
            }
            let menu = add(
                menu.separator(),
                "New library note",
                IconName::FilePlus,
                Operation::Create,
            );
            let menu = add(menu, "Rename", IconName::Pencil, Operation::Rename);
            let menu = add(
                menu,
                "Move to Folder",
                IconName::FolderInput,
                Operation::Move,
            );
            let menu = add(menu, "Duplicate", IconName::Copy, Operation::Duplicate);
            let menu = add(
                menu.separator(),
                if favorite {
                    "Remove from Favourites"
                } else {
                    "Add to Favourites"
                },
                IconName::Bookmark,
                Operation::Bookmark,
            );
            let menu = add(menu, "Copy Path", IconName::Clipboard, Operation::CopyPath);
            let menu = add(
                menu.separator(),
                "Delete library note",
                IconName::Trash,
                Operation::Delete,
            );
            files::export_submenu(menu.separator(), &menu_key, window, cx).scrollable(false)
        });
        div().px_1().child(row).into_any_element()
    }
}

fn caption(icon: Svg, title: String) -> impl IntoElement {
    div()
        .h_flex()
        .w_full()
        .min_w(px(0.))
        .items_center()
        .gap_2()
        .child(icon)
        .child(
            div()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(title),
        )
}

impl Render for DatabaseTree {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows = Vec::new();
        self.rows(&self.root, "", 0, cx, &mut rows);
        let workspace = self.state.read(cx);
        let target = self
            .selected_folder
            .clone()
            .or_else(|| {
                workspace.active_ref()?.library_ids()?;
                workspace.active().map(dirname)
            })
            .unwrap_or_else(|| "Inbox".into());
        let collapsed = self.favourites_collapsed;
        let favorites = if collapsed {
            Vec::new()
        } else {
            self.favourites
                .iter()
                .map(|note| self.note_row(note, 1, "database-favourite", cx))
                .collect()
        };
        let paths = workspace.services().library_paths();
        let empty = rows.is_empty() && !self.loading && self.error.is_none();
        div()
            .v_flex()
            .h_full()
            .min_h(px(0.))
            .child(
                div()
                    .h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .pb_2()
                    .child(library::selector(paths, cx))
                    .child(
                        Button::new("new-database-note")
                            .icon(file_icons::menu_action(IconName::FilePlus))
                            .ghost()
                            .compact()
                            .tooltip(tr(cx, "New library note"))
                            .accessibility_label(tr(cx, "New library note"))
                            .on_click(move |_, window, cx| {
                                window.dispatch_action(
                                    files::library_action(target.clone(), Operation::Create),
                                    cx,
                                )
                            }),
                    )
                    .child(
                        Button::new("database-refresh")
                            .icon(IconName::RefreshCw)
                            .ghost()
                            .compact()
                            .tooltip(tr(cx, "Refresh"))
                            .on_click(cx.listener(|view, _, _, cx| view.refresh(cx))),
                    )
                    .child(
                        Button::new("database-manage")
                            .icon(IconName::Settings)
                            .ghost()
                            .compact()
                            .tooltip(tr(cx, "Database settings"))
                            .accessibility_label(tr(cx, "Database settings"))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(library::OpenLibrary), cx)
                            }),
                    ),
            )
            .child(
                div()
                    .id("database-tree-scroll")
                    .v_flex()
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .when(self.loading, |panel| {
                        panel.child(Label::new(tr(cx, "Loading database…")).px_2())
                    })
                    .when_some(self.error.clone(), |panel, error| {
                        panel.child(Label::new(error).px_2())
                    })
                    .when(empty, |panel| {
                        panel.child(Label::new(tr(cx, "No notes in the database.")).px_2())
                    })
                    .child(
                        div().px_1().child(
                            navigation_highlight(
                                div().id("db-favourites-row"),
                                false,
                                Theme::global(cx).accent,
                            )
                            .child(
                                Button::new("db-favourites")
                                    .custom(ButtonCustomVariant::new(cx))
                                    .compact()
                                    .w_full()
                                    .accessibility_label(tr(cx, "Favourites"))
                                    .child(
                                        div()
                                            .h_flex()
                                            .w_full()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                gpui_kit::component::Icon::new(if collapsed {
                                                    IconName::ChevronRight
                                                } else {
                                                    IconName::ChevronDown
                                                })
                                                .size(px(13.)),
                                            )
                                            .child(
                                                gpui_kit::component::Icon::new(IconName::Star)
                                                    .size(px(15.))
                                                    .text_color(Theme::global(cx).accent),
                                            )
                                            .child(Label::new(tr(cx, "Favourites"))),
                                    )
                                    .on_click(cx.listener(|tree, _, _, cx| {
                                        tree.favourites_collapsed = !tree.favourites_collapsed;
                                        cx.notify();
                                    })),
                            ),
                        ),
                    )
                    .children(favorites)
                    .child(
                        div()
                            .mx_2()
                            .my_1()
                            .border_t_1()
                            .border_color(Theme::global(cx).border),
                    )
                    .children(rows),
            )
    }
}

fn show_ingest_report(
    report: IngestReport,
    state: &Entity<WorkspaceState>,
    window: &mut Window,
    cx: &mut App,
) {
    let summary = format!(
        "{}: {} · {}: {} · {}: {}",
        tr(cx, "Ingested"),
        report.ingested,
        tr(cx, "Unchanged"),
        report.unchanged,
        tr(cx, "Errors"),
        report.errors.len()
    );
    state.update(cx, |state, cx| state.set_message(summary.clone(), cx));
    if report.errors.is_empty() {
        return;
    }
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog
            .title(tr(cx, "Ingestion results"))
            .child(Label::new(summary.clone()))
            .child(
                div()
                    .id("ingest-errors")
                    .v_flex()
                    .max_h(px(280.))
                    .overflow_y_scroll()
                    .children(
                        report
                            .errors
                            .iter()
                            .cloned()
                            .map(|line| Label::new(line).py_1()),
                    ),
            )
    });
}
