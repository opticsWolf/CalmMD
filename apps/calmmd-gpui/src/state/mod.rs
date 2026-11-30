//! Window-scoped shell state: the `WorkspaceState` entity and its accessors.
//!
//! The behaviour lives in sibling modules, one per concern: `tabs`, `spaces`,
//! `library`, `editing`, `recovery`, `session` and `events`.

mod editing;
mod events;
mod library;
mod recovery;
mod session;
mod spaces;
mod tabs;

use crate::services::{CoreEvent, Services};
use calmmd_core::{
    core::{
        autosave::{AutosaveRequest, ResolveChoice},
        buffers::{self, DraftEntry},
        document_ref::DocumentRef,
        dto::WorkspaceDocumentDto,
        links,
    },
    AppContext,
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, SharedString, Subscription, Window,
};
use serde_json::Value;
use std::{path::Path as StdPath, sync::Arc};

/// Queues core events for GPUI views. The channel is drained by a GPUI task.
pub struct CoreEvents;

impl EventEmitter<CoreEvent> for CoreEvents {}

impl CoreEvents {
    pub fn new(
        mut rx: tokio::sync::mpsc::UnboundedReceiver<CoreEvent>,
        cx: &mut App,
    ) -> Entity<Self> {
        let this = cx.new(|_| Self);
        let weak = this.downgrade();
        cx.spawn(async move |cx| {
            while let Some(event) = rx.recv().await {
                let _ = weak.update(cx, |this, cx| {
                    let _ = this;
                    cx.emit(event);
                });
            }
        })
        .detach();
        this
    }
}

/// A document listed in the sidebar.
#[derive(Clone, Debug)]
pub struct DocumentItem {
    pub path: String,
}

/// Window-local state. All durable state is delegated to core services.
pub struct WorkspaceState {
    services: Arc<Services>,
    events: Entity<CoreEvents>,
    window_label: String,
    root: Option<String>,
    folders: Vec<String>,
    documents: Vec<DocumentItem>,
    active: Option<String>,
    active_ref: Option<DocumentRef>,
    active_viewer: Option<String>,
    active_library_revision: Option<i64>,
    #[cfg(feature = "okfgraph-library")]
    library_revisions: Vec<calmmd_core::core::library::NoteRevision>,
    tabs: Vec<String>,
    tab_titles: std::collections::HashMap<String, String>,
    closed_tabs: Vec<String>,
    text: String,
    eol: String,
    bom: bool,
    mtime_ms: Option<f64>,
    message: String,
    spell_language: Option<String>,
    autosave_status: String,
    conflict: bool,
    dirty: bool,
    recovery_drafts: Vec<DraftEntry>,
    _event_subscription: Option<Subscription>,
}

#[allow(dead_code)]
impl WorkspaceState {
    pub fn new(
        services: Arc<Services>,
        events: Entity<CoreEvents>,
        window_label: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            services,
            events,
            window_label,
            root: None,
            folders: Vec::new(),
            documents: Vec::new(),
            active: None,
            active_ref: None,
            active_viewer: None,
            active_library_revision: None,
            #[cfg(feature = "okfgraph-library")]
            library_revisions: Vec::new(),
            tabs: Vec::new(),
            tab_titles: std::collections::HashMap::new(),
            closed_tabs: Vec::new(),
            text: "# Welcome to CalmMD\n\nOpen a folder to begin.".into(),
            eol: "\n".into(),
            bom: false,
            mtime_ms: None,
            message: "Ready".into(),
            spell_language: default_spell_language(),
            autosave_status: "clean".into(),
            conflict: false,
            dirty: false,
            recovery_drafts: Vec::new(),
            _event_subscription: None,
        };
        if let Ok(status) = this.services.workspace.status(
            &this.window_label,
            &this.window_label,
            Value::Array(Vec::new()),
        ) {
            this.root = status
                .get("root")
                .and_then(Value::as_str)
                .map(str::to_owned);
            this.folders = status["roots"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            this.active = status
                .get("activeDocument")
                .and_then(Value::as_str)
                .map(str::to_owned);
            this.active_ref = this.active.clone().map(DocumentRef::file);
            this.refresh_documents();
            if let Some(active) = this.active.clone() {
                this.open_document(&active, cx);
            }
        }
        if this.window_label == "main" {
            this.restore_saved_session(cx);
            this.refresh_recovery_drafts();
        }
        this._event_subscription = Some(cx.subscribe(
            &this.events,
            |this, _, event: &CoreEvent, cx| {
                if event
                    .target
                    .as_deref()
                    .map(|target| target == this.window_label)
                    .unwrap_or(true)
                {
                    match event.name.as_str() {
                        "calmmd://workspace" => this.apply_workspace_event(event, cx),
                        "calmmd://autosave" => this.apply_autosave_event(event),
                        "calmmd://open-paths" => this.open_dropped_paths(
                            event.payload.as_array().cloned().unwrap_or_default(),
                            cx,
                        ),
                        _ => return,
                    }
                    cx.notify();
                }
            },
        ));
        this
    }

    pub fn services(&self) -> &Arc<Services> {
        &self.services
    }

    pub fn events(&self) -> &Entity<CoreEvents> {
        &self.events
    }

    pub fn context(&self) -> &AppContext {
        &self.services.context
    }

    pub fn window_label(&self) -> &str {
        &self.window_label
    }

    pub fn root(&self) -> Option<&str> {
        self.root.as_deref()
    }

    pub fn documents(&self) -> &[DocumentItem] {
        &self.documents
    }

    pub fn active(&self) -> Option<&str> {
        self.active.as_deref()
    }

    pub fn active_ref(&self) -> Option<&DocumentRef> {
        self.active_ref.as_ref()
    }

    pub fn active_viewer(&self) -> Option<&str> {
        self.active_viewer.as_deref()
    }

    fn active_file_path(&self) -> Option<&str> {
        self.active_viewer()
            .or_else(|| self.active_ref.as_ref().and_then(DocumentRef::file_path))
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn set_message(&mut self, message: String, cx: &mut Context<Self>) {
        self.message = message;
        cx.notify();
    }

    fn navigate_file(&mut self, path: &str, new_tab: bool, cx: &mut Context<Self>) {
        match self
            .services
            .workspace
            .read_document(&self.window_label, path)
        {
            Ok(value) => {
                let Some(path) = value.get("path").and_then(Value::as_str) else {
                    self.set_message("The document has no path.".into(), cx);
                    return;
                };
                let previous_key = self.active_tab_key();
                if let Some(replaced) =
                    place_tab(&mut self.tabs, previous_key.as_deref(), path, new_tab)
                {
                    if !self.dirty && !self.conflict {
                        if let DocumentRef::File { path } = DocumentRef::from_key(&replaced) {
                            let _ = self
                                .services
                                .workspace
                                .remove_document(&self.window_label, &path);
                        }
                    }
                    self.tab_titles.remove(&replaced);
                }
                self.active = Some(path.to_owned());
                self.active_viewer = None;
                self.active_ref = Some(DocumentRef::file(path.to_owned()));
                self.active_library_revision = None;
                self.text = value
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                self.eol = value
                    .get("eol")
                    .and_then(Value::as_str)
                    .unwrap_or("\n")
                    .to_owned();
                self.bom = value.get("bom").and_then(Value::as_bool).unwrap_or(false);
                self.mtime_ms = value.get("mtimeMs").and_then(Value::as_f64);
                self.conflict = value
                    .get("conflict")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.dirty = value.get("dirty").and_then(Value::as_bool).unwrap_or(false);
                if !self.dirty && !self.conflict {
                    if let Some(path) = self.active.as_deref() {
                        self.services
                            .autosave
                            .dispose_if_clean(&autosave_id(&self.window_label, path));
                    }
                }
                self.autosave_status = if self.dirty { "dirty" } else { "clean" }.into();
                self.sync_active();
                self.message = format!("Opened {}", self.active.as_deref().unwrap_or(path));
                self.persist_session_status();
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    /// Opens paths dropped onto the window or forwarded by another launch.
    pub fn open_dropped_paths(&mut self, paths: Vec<Value>, cx: &mut Context<Self>) {
        let mut folders = Vec::new();
        let mut documents = Vec::new();
        for value in paths {
            let Some(raw) = value.as_str() else { continue };
            let path = StdPath::new(raw);
            if path.is_dir() {
                folders.push(path.to_owned());
            } else if path.is_file()
                && (calmmd_core::core::paths::is_markdown_path(raw)
                    || crate::ui::viewer::Format::of(raw).is_some())
            {
                documents.push(raw.to_owned());
            }
        }
        if let Some(folder) = folders.into_iter().next() {
            self.open_folder(folder, cx);
        }
        if documents.first().is_some_and(|path| {
            crate::ui::viewer::Format::of(path).is_none()
                && !self
                    .folders
                    .iter()
                    .any(|root| calmmd_core::core::paths::is_within(path, root))
        }) {
            if let Some(document) = documents.first() {
                if let Some(parent) = StdPath::new(document).parent() {
                    self.open_folder(parent.to_owned(), cx);
                }
            }
        }
        if let Some(document) = documents.first() {
            self.open_document(document, cx);
        }
    }

    /// Opens a link from the preview using the same resolver as the Rust core.
    pub fn open_link(&mut self, url: &str, cx: &mut Context<Self>) {
        if let Some(fragment) = url.strip_prefix('#') {
            self.message = format!("Anchor: #{fragment}");
            cx.notify();
            return;
        }
        let Some(dir) = self.active.as_deref().map(parent_dir) else {
            self.message = "Open a document before following a link".into();
            cx.notify();
            return;
        };
        let Some(path) = links::resolve_link(url, &dir) else {
            self.message = format!("External link: {url}");
            cx.notify();
            return;
        };
        self.open_document(&path, cx);
    }

    /// Opens a `[[wiki link]]` by path, relative path or note stem.
    pub fn open_wiki_link(&mut self, target: &str, window: &mut Window, cx: &mut Context<Self>) {
        let cleaned = target.split('|').next().unwrap_or(target).trim();
        let direct = if cleaned.to_ascii_lowercase().ends_with(".md") {
            cleaned.to_owned()
        } else {
            format!("{cleaned}.md")
        };
        if self.documents.iter().any(|doc| doc.path == direct) {
            self.open_document(&direct, cx);
            return;
        }
        let stem = cleaned.to_ascii_lowercase();
        if let Some(doc) = self.documents.iter().find(|doc| {
            let name = doc
                .path
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(&doc.path)
                .to_ascii_lowercase();
            name == stem || name.trim_end_matches(".md") == stem
        }) {
            let path = doc.path.clone();
            self.open_document(&path, cx);
            return;
        }
        let _ = window;
        self.message = format!("Linked note not found: {cleaned}");
        cx.notify();
    }

    fn new_document_folder(&self) -> Option<String> {
        self.active_ref
            .as_ref()
            .and_then(DocumentRef::file_path)
            .and_then(|path| StdPath::new(path).parent())
            .filter(|parent| parent.is_dir())
            .map(|parent| parent.to_string_lossy().into_owned())
            .filter(|parent| {
                self.services
                    .workspace
                    .resolve(&self.window_label, parent)
                    .is_ok()
            })
            .or_else(|| self.active_root().map(str::to_owned))
    }

    pub fn create_document(&mut self, name: &str, new_tab: bool, cx: &mut Context<Self>) {
        let result = self.services.workspace.create_document(
            &self.window_label,
            self.new_document_folder().as_deref(),
            name,
            Some("# New note\n"),
        );
        match result {
            Ok(value) => {
                let path = value
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or(name)
                    .to_owned();
                self.refresh_documents();
                self.navigate_document(&path, new_tab, cx);
                self.message = "Document created".into();
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    pub fn create_untitled(&mut self, cx: &mut Context<Self>) {
        self.create_untitled_in_tab(false, cx);
    }

    pub fn create_untitled_in_tab(&mut self, new_tab: bool, cx: &mut Context<Self>) {
        let Some(root) = self.new_document_folder() else {
            self.message = "Open a folder before creating a document".into();
            cx.notify();
            return;
        };
        let mut index = 1;
        loop {
            let name = if index == 1 {
                "Untitled.md".to_owned()
            } else {
                format!("Untitled {index}.md")
            };
            if !StdPath::new(&root).join(&name).exists() {
                self.create_document(&name, new_tab, cx);
                return;
            }
            index += 1;
        }
    }

    /// Bridges one live Rust document into the webview-compatible DTO used by MCP.
    pub fn active_dto(&self) -> Option<WorkspaceDocumentDto> {
        let path = self.active_ref.as_ref()?.file_path()?;
        Some(WorkspaceDocumentDto {
            path: path.to_owned(),
            text: self.text.clone(),
            eol: self.eol.clone(),
            bom: self.bom,
            mtime_ms: self.mtime_ms,
            dirty: self.dirty,
            conflict: self.conflict,
        })
    }

    fn sync_active(&self) {
        if let Some(doc) = self.active_dto() {
            let _ = self.services.workspace.upsert_document(
                &self.window_label,
                doc,
                self.active.clone(),
            );
        }
    }

    pub fn title(&self) -> SharedString {
        match self.active_viewer().or(self.active.as_deref()) {
            Some(path) => path.rsplit(['/', '\\']).next().unwrap_or(path).into(),
            None => "CalmMD".into(),
        }
    }
}

/// Ordinary navigation uses the active slot. A file already shown in another tab is selected.
fn place_tab(
    tabs: &mut Vec<String>,
    active: Option<&str>,
    path: &str,
    new_tab: bool,
) -> Option<String> {
    use calmmd_core::core::paths::path_key;
    let target = path_key(path);
    if tabs.iter().any(|tab| path_key(tab) == target) {
        return None;
    }
    if !new_tab {
        if let Some(slot) = active.and_then(|active| {
            tabs.iter_mut()
                .find(|tab| path_key(tab) == path_key(active))
        }) {
            return Some(std::mem::replace(slot, path.to_owned()));
        }
    }
    tabs.push(path.to_owned());
    None
}

fn parent_dir(path: &str) -> String {
    StdPath::new(path)
        .parent()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn autosave_id(owner: &str, path: &str) -> String {
    format!("{owner}|{path}")
}

fn session_tab_key(tab: &calmmd_core::core::session::SessionTabDto) -> Option<String> {
    tab.document_ref
        .clone()
        .or_else(|| tab.path.clone().map(DocumentRef::file))
        .map(|document| document.key())
}

fn default_spell_language() -> Option<String> {
    Some("en-US".to_owned())
}

fn documents_from_value(value: &Value) -> Option<Vec<DocumentItem>> {
    let entries = value.as_array()?;
    Some(
        entries
            .iter()
            .filter_map(|entry| {
                Some(DocumentItem {
                    path: entry.get("path")?.as_str()?.to_owned(),
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn tab_navigation_reuses_active_slot_unless_a_new_tab_is_requested() {
        let mut tabs = Vec::new();
        assert_eq!(super::place_tab(&mut tabs, None, "a.md", false), None);
        assert_eq!(
            super::place_tab(&mut tabs, Some("a.md"), "b.md", false),
            Some("a.md".into())
        );
        assert_eq!(tabs, ["b.md"]);
        assert_eq!(
            super::place_tab(&mut tabs, Some("b.md"), "c.md", true),
            None
        );
        assert_eq!(
            super::place_tab(&mut tabs, Some("c.md"), "b.md", false),
            None
        );
        assert_eq!(tabs, ["b.md", "c.md"]);
        assert_eq!(
            super::place_tab(&mut tabs, Some("b.md"), "d.md", false),
            Some("b.md".into())
        );
        assert_eq!(tabs, ["d.md", "c.md"]);
    }

    use super::documents_from_value;
    use serde_json::json;

    #[test]
    fn bundled_english_is_the_default_spell_language() {
        assert_eq!(super::default_spell_language().as_deref(), Some("en-US"));
    }

    #[test]
    fn document_list_is_read_from_the_array_shape_returned_by_core() {
        let value = json!([
            { "path": "a.md", "name": "a.md", "open": false },
            { "path": "b.md", "name": "b.md", "open": true }
        ]);
        let documents = documents_from_value(&value).unwrap();
        assert_eq!(documents.len(), 2);
        assert_eq!(documents[1].path, "b.md");
    }
}
