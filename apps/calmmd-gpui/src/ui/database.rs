use super::*;
use calmmd_core::core::{
    document_ref::DocumentRef,
    library::{IngestReport, NoteHead},
    paths::{basename, is_within},
};
use gpui_kit::assets::IconName;
use std::{collections::BTreeMap, path::PathBuf};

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

pub(super) struct DatabaseTree {
    state: Entity<WorkspaceState>,
    root: Folder,
    library_id: String,
    expanded: HashSet<String>,
    loading: bool,
    error: Option<String>,
    ingesting: bool,
}

impl DatabaseTree {
    pub fn new(state: Entity<WorkspaceState>) -> Self {
        Self {
            state,
            root: Folder::default(),
            library_id: String::new(),
            expanded: HashSet::from(["Imports".into(), "Notes".into()]),
            loading: false,
            error: None,
            ingesting: false,
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.ingesting {
            return;
        }
        self.loading = true;
        self.error = None;
        let services = self.state.read(cx).services().clone();
        cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let library = services.library()?;
                    Ok::<_, String>((library.id().to_owned(), library.notes()?))
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.loading = false;
                match result {
                    Ok((id, notes)) => {
                        view.library_id = id;
                        view.root = Folder::default();
                        for note in notes {
                            view.root.insert(note);
                        }
                    }
                    Err(error) => view.error = Some(error),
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
                    let id = library.id().to_owned();
                    let notes = library.notes()?;
                    Ok::<_, String>((id, notes, report))
                })
                .await;
            let _ = handle.update(cx, |_, window, cx| {
                let Some(view) = view.upgrade() else { return };
                let report = view.update(cx, |view, cx| {
                    view.ingesting = false;
                    let report = match result {
                        Ok((id, notes, report)) => {
                            view.library_id = id;
                            view.root = Folder::default();
                            for note in notes {
                                view.root.insert(note);
                            }
                            Ok(report)
                        }
                        Err(error) => Err(error),
                    };
                    cx.notify();
                    report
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
            rows.push(
                div()
                    .px_1()
                    .child(
                        navigation_highlight(
                            div().id(SharedString::from(format!("database-folder-row:{path}"))),
                            false,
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
                                .child(caption(file_icons::folder(open, cx), name.clone()))
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    if !view.expanded.remove(&key) {
                                        view.expanded.insert(key.clone());
                                    }
                                    cx.notify();
                                })),
                        ),
                    )
                    .into_any_element(),
            );
            if open {
                self.rows(child, &path, depth + 1, cx, rows);
            }
        }
        let active = self.state.read(cx).active_tab_key();
        for note in notes {
            let key = DocumentRef::library(&self.library_id, &note.id).key();
            let selected = active.as_deref() == Some(key.as_str());
            let name = basename(&note.virtual_path);
            let source_name = if note.source_path.is_empty() {
                &note.virtual_path
            } else {
                &note.source_path
            };
            let state = self.state.clone();
            let linked = note.has_original();
            let status = if linked {
                "Ingested source"
            } else {
                "Library only"
            };
            let original_key = key.clone();
            let row = navigation_highlight(
                div().id(SharedString::from(format!("database-note-row:{key}"))),
                selected,
                accent,
            )
            .pl(px(2. + depth as f32 * 14.))
            .w_full()
            .child(
                Button::new(SharedString::from(key.clone()))
                    .custom(ButtonCustomVariant::new(cx))
                    .compact()
                    .w_full()
                    .min_w(px(0.))
                    .tooltip(format!("{} · {}", note.virtual_path, tr(cx, status)))
                    .accessibility_label(name.clone())
                    .child(caption(file_icons::file(source_name, cx), name))
                    .on_click(move |_, _, cx| {
                        state.update(cx, |state, cx| state.open_document(&key, cx))
                    }),
            );
            let row = if linked {
                row.context_menu(move |menu, _, cx| {
                    menu.menu_with_icon(
                        tr(cx, "Open Original"),
                        file_icons::menu_action(IconName::ExternalLink),
                        files::open_original_action(original_key.clone()),
                    )
                })
                .into_any_element()
            } else {
                row.into_any_element()
            };
            rows.push(div().px_1().child(row).into_any_element());
        }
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
        let empty = rows.is_empty() && !self.loading && self.error.is_none();
        div()
            .v_flex()
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .pb_2()
                    .child(file_icons::database(cx))
                    .child(div().flex_1().child(Label::new(tr(cx, "Database"))))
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
                            .tooltip(tr(cx, "Manage Library"))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(library::OpenLibrary), cx)
                            }),
                    ),
            )
            .when(self.loading, |panel| {
                panel.child(Label::new(tr(cx, "Loading database…")).px_2())
            })
            .when_some(self.error.clone(), |panel, error| {
                panel.child(Label::new(error).px_2())
            })
            .when(empty, |panel| {
                panel.child(Label::new(tr(cx, "No notes in the database.")).px_2())
            })
            .children(rows)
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
