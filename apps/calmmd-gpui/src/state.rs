//! GPUI view state backed by `calmmd-core` services.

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

    fn available_file_tab(&self, path: &str) -> bool {
        StdPath::new(path).is_file()
            && (crate::ui::viewer::Format::of(path).is_some()
                || self.services.workspace.resolve(&self.window_label, path).is_ok())
    }

    fn restore_saved_session(&mut self, cx: &mut Context<Self>) {
        use calmmd_core::core::session::SESSION_KEY;
        if let Ok(Some(session)) = self.services.session.session(SESSION_KEY) {
            let mut keys = Vec::new();
            for (index, tab) in session.tabs.iter().enumerate() {
                let reference = tab
                    .document_ref
                    .clone()
                    .or_else(|| tab.path.clone().map(DocumentRef::file));
                let Some(reference) = reference else {
                    continue;
                };
                let key = reference.key();
                let available = match reference {
                    DocumentRef::File { path } => {
                        self.available_file_tab(&path)
                    }
                    DocumentRef::Library {
                        library_id,
                        note_id,
                    } => {
                        #[cfg(feature = "okfgraph-library")]
                        {
                            self.services.library().is_ok_and(|library| {
                                library.id() == library_id && library.note(&note_id).is_ok()
                            })
                        }
                        #[cfg(not(feature = "okfgraph-library"))]
                        {
                            let _ = (library_id, note_id);
                            false
                        }
                    }
                };
                if available {
                    keys.push((index, key));
                }
            }
            for (_, key) in &keys {
                self.open_in_new_tab(key, cx);
            }
            if let Some((_, key)) = keys
                .iter()
                .find(|(index, _)| *index == session.active)
                .or_else(|| keys.last())
            {
                self.open_document(key, cx);
            }
        }
    }

    fn persist_session(&self) -> Result<(), String> {
        use calmmd_core::core::session::{SessionDto, SessionTabDto, SESSION_KEY};
        if self.window_label != "main" {
            return Ok(());
        }
        let tabs: Vec<_> = self
            .tabs
            .iter()
            .map(|key| match DocumentRef::from_key(key) {
                DocumentRef::File { path } => SessionTabDto {
                    path: Some(path),
                    document_ref: None,
                    draft_id: None,
                    cursor: 0,
                    top_line: 0,
                },
                reference @ DocumentRef::Library { .. } => SessionTabDto {
                    path: None,
                    document_ref: Some(reference),
                    draft_id: None,
                    cursor: 0,
                    top_line: 0,
                },
            })
            .collect();
        let active = self
            .active_tab_key()
            .and_then(|key| self.tabs.iter().position(|tab| tab == &key))
            .unwrap_or(0);
        self.services.session.set_session(
            SESSION_KEY,
            &SessionDto {
                root: self.root.clone(),
                extra_roots: self.folders.iter().skip(1).cloned().collect(),
                tabs,
                active,
                ..Default::default()
            },
        )
    }

    fn persist_session_status(&mut self) {
        if let Err(error) = self.persist_session() {
            self.message = format!("Could not save the workspace session: {error}");
        }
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

    pub fn folders(&self) -> &[String] {
        &self.folders
    }

    pub fn active_root(&self) -> Option<&str> {
        self.active_ref
            .as_ref()
            .and_then(DocumentRef::file_path)
            .and_then(|path| {
                self.folders
                    .iter()
                    .filter(|root| calmmd_core::core::paths::is_within(path, root))
                    .max_by_key(|root| root.len())
            })
            .map(String::as_str)
            .or(self.root.as_deref())
    }

    pub fn favourites(&self) -> Vec<String> {
        calmmd_core::kv::read(self.context(), "gpui/favourites")
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    fn write_favourites(&self, values: &[String]) -> Result<(), String> {
        let raw = serde_json::to_string(values).map_err(|error| error.to_string())?;
        calmmd_core::kv::write(self.context(), "gpui/favourites", &raw)
    }

    pub fn toggle_favourite(&mut self, path: &str, cx: &mut Context<Self>) {
        use calmmd_core::core::paths::path_key;
        let mut values = self.favourites();
        let key = path_key(path);
        if let Some(index) = values.iter().position(|value| path_key(value) == key) {
            values.remove(index);
        } else {
            values.push(path.to_owned());
        }
        if let Err(error) = self.write_favourites(&values) {
            self.message = error;
        }
        cx.refresh_windows();
        cx.notify();
    }

    pub fn open_favourite(&mut self, path: &str, new_tab: bool, cx: &mut Context<Self>) {
        let file = StdPath::new(path);
        let folder = if file.is_file() {
            file.parent()
        } else if file.is_dir() {
            Some(file)
        } else {
            None
        };
        let Some(folder) = folder else {
            self.set_message("This favourite is unavailable.".into(), cx);
            return;
        };
        if self
            .services
            .workspace
            .resolve(&self.window_label, path)
            .is_err()
        {
            if let Err(error) = self.add_folder(folder.into(), cx) {
                self.set_message(error, cx);
                return;
            }
        }
        if file.is_file() {
            self.navigate_document(path, new_tab, cx);
        }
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

    pub fn active_tab_key(&self) -> Option<String> {
        self.active_viewer
            .clone()
            .or_else(|| self.active_ref.as_ref().map(DocumentRef::key))
    }

    pub fn active_viewer(&self) -> Option<&str> {
        self.active_viewer.as_deref()
    }

    fn active_file_path(&self) -> Option<&str> {
        self.active_viewer().or_else(|| self.active_ref.as_ref().and_then(DocumentRef::file_path))
    }

    pub fn tabs(&self) -> &[String] {
        &self.tabs
    }

    #[cfg(feature = "okfgraph-library")]
    pub fn update_library_paths(
        &mut self, library: &str, notes: &[calmmd_core::core::library::NoteHead], cx: &mut Context<Self>,
    ) {
        let active = self.active_tab_key();
        for head in notes {
            let key = DocumentRef::library(library, &head.id).key();
            if !self.tabs.contains(&key) {
                continue;
            }
            self.tab_titles.insert(key.clone(), calmmd_core::core::paths::basename(&head.virtual_path));
            if Some(&key) == active.as_ref() {
                self.active = Some(head.virtual_path.clone());
                if !self.dirty && !self.conflict && self.active_library_revision.is_some_and(|revision| head.revision > revision) {
                    if let Ok(note) = self.services.library().and_then(|db| db.note(&head.id)) {
                        self.activate_library_note(library.to_owned(), note, false, cx);
                    }
                }
            }
        }
        cx.notify();
    }

    pub fn tab_label(&self, key: &str) -> String {
        self.tab_titles
            .get(key)
            .cloned()
            .unwrap_or_else(|| key.rsplit(['/', '\\']).next().unwrap_or(key).to_owned())
    }

    #[cfg(feature = "okfgraph-library")]
    pub fn library_revisions(&self) -> &[calmmd_core::core::library::NoteRevision] {
        &self.library_revisions
    }

    #[cfg(feature = "okfgraph-library")]
    pub fn active_library_revision(&self) -> Option<i64> {
        self.active_library_revision
    }

    pub fn close_tab(&mut self, path: &str, cx: &mut Context<Self>) {
        if !self.flush_before_close(cx) {
            return;
        }
        self.tabs.retain(|tab| tab != path);
        self.closed_tabs.push(path.to_owned());
        self.tab_titles.remove(path);
        match DocumentRef::from_key(path) {
            DocumentRef::File { path } => {
                self.services
                    .autosave
                    .dispose_if_clean(&autosave_id(&self.window_label, &path));
                let _ = self
                    .services
                    .workspace
                    .remove_document(&self.window_label, &path);
            }
            DocumentRef::Library { .. } => {}
        }
        if self.active_tab_key().as_deref() == Some(path) {
            self.active_viewer = None;
            if let Some(next) = self.tabs.last().cloned() {
                self.open_document(&next, cx);
            } else {
                self.active = None;
                self.active_ref = None;
                self.active_viewer = None;
                self.active_library_revision = None;
                self.text = "Select a document, or create a new one.".into();
                self.conflict = false;
                self.dirty = false;
                self.autosave_status = "clean".into();
                self.dirty = false;
                self.conflict = false;
                self.autosave_status = "clean".into();
            }
        }
        self.persist_session_status();
        cx.notify();
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn set_message(&mut self, message: String, cx: &mut Context<Self>) {
        self.message = message;
        cx.notify();
    }


    pub fn spell_language(&self) -> Option<&str> {
        self.spell_language.as_deref()
    }

    pub fn autosave_status(&self) -> &str {
        &self.autosave_status
    }

    pub fn conflict(&self) -> bool {
        self.conflict
    }

    pub fn dirty(&self) -> bool {
        self.dirty
    }

    pub fn recovery_drafts(&self) -> &[DraftEntry] {
        &self.recovery_drafts
    }

    pub fn missing_conflict_file(&self) -> bool {
        self.conflict
            && self
                .active
                .as_deref()
                .is_some_and(|path| !StdPath::new(path).exists())
    }

    fn refresh_recovery_drafts(&mut self) {
        match buffers::app_store(&self.services.context).drafts() {
            Ok(drafts) => {
                self.recovery_drafts = drafts
                    .into_iter()
                    .filter(|draft| {
                        draft.record.path.is_some() || draft.record.document_ref.is_some()
                    })
                    .collect()
            }
            Err(error) => self.message = format!("Could not load recovery drafts: {error}"),
        }
    }

    pub fn recover_draft(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(draft) = self
            .recovery_drafts
            .iter()
            .find(|draft| draft.id == id)
            .cloned()
        else {
            return;
        };
        #[cfg(feature = "okfgraph-library")]
        if let Some(DocumentRef::Library {
            library_id,
            note_id,
        }) = draft.record.document_ref.clone()
        {
            let document = DocumentRef::library(&library_id, &note_id);
            if self.active_ref.as_ref() == Some(&document) {
                self.set_message(
                    "This library draft is already open in the editor.".into(),
                    cx,
                );
                return;
            }
            if !self.flush_before_close(cx) {
                return;
            }
            let result = self.services.library().and_then(|library| {
                if library.id() != library_id {
                    return Err("This library is unavailable.".into());
                }
                let note = library.note(&note_id)?;
                let store = buffers::app_store(&self.services.context);
                let buffer_id = autosave_id(&self.window_label, &document.key());
                store.claim_draft(&draft, &buffer_id, &self.window_label)?;
                Ok((note, buffer_id))
            });
            match result {
                Ok((note, _buffer_id)) => {
                    let base_revision = draft.record.expected_revision;
                    self.activate_library_note(library_id, note.clone(), false, cx);
                    self.text = draft.record.text;
                    self.eol = draft.record.eol;
                    self.bom = draft.record.bom;
                    self.dirty = true;
                    self.conflict = base_revision != Some(note.head.revision);
                    if self.conflict {
                        self.autosave_status = "conflict".into();
                        self.message = "The library note changed since this draft was saved. Choose Keep Mine or Load Theirs.".into();
                    } else {
                        self.message = "Library draft recovered".into();
                        self.schedule_active_library_autosave();
                    }
                    self.refresh_recovery_drafts();
                }
                Err(error) => self.message = error,
            }
            cx.notify();
            return;
        }
        #[cfg(not(feature = "okfgraph-library"))]
        if draft.record.document_ref.is_some() {
            self.message = "This draft requires the OKFGraph library feature.".into();
            cx.notify();
            return;
        }
        let Some(path) = draft.record.path.clone() else {
            return;
        };
        if !self.flush_before_close(cx) {
            return;
        }
        if !self
            .folders
            .iter()
            .any(|root| calmmd_core::core::paths::is_within(&path, root))
        {
            let Some(parent) = StdPath::new(&path).parent() else {
                self.message = "Draft has no parent folder".into();
                cx.notify();
                return;
            };
            self.open_folder(parent.to_path_buf(), cx);
        }
        if let Err(error) = self.services.workspace.resolve(&self.window_label, &path) {
            self.message = format!("Cannot open draft: {error}");
            cx.notify();
            return;
        }
        let buffer_id = autosave_id(&self.window_label, &path);
        let store = buffers::app_store(&self.services.context);
        if let Err(error) = store.claim_draft(&draft, &buffer_id, &self.window_label) {
            self.message = error;
            cx.notify();
            return;
        }
        let previous_key = self.active_tab_key();
        if let Some(replaced) = place_tab(&mut self.tabs, previous_key.as_deref(), &path, false) {
            if let DocumentRef::File { path } = DocumentRef::from_key(&replaced) {
                let _ = self
                    .services
                    .workspace
                    .remove_document(&self.window_label, &path);
            }
        }
        self.active = Some(path.clone());
        self.active_viewer = None;
        self.active_ref = Some(DocumentRef::file(path.clone()));
        self.active_library_revision = None;
        self.text = draft.record.text;
        self.eol = draft.record.eol;
        self.bom = draft.record.bom;
        self.mtime_ms = store.load(&path).ok().map(|file| file.mtime_ms);
        self.dirty = true;
        self.conflict = true;
        self.autosave_status = "dirty".into();
        self.services.autosave.touch(AutosaveRequest {
            buffer: buffers::PersistRequest {
                id: buffer_id,
                owner: Some(self.window_label.clone()),
                untitled_index: draft.record.untitled_index,
                path: Some(path),
                document_ref: None,
                expected_revision: None,
                text: self.text.clone(),
                eol: self.eol.clone(),
                bom: self.bom,
                mtime_ms: self.mtime_ms,
                conflict: true,
            },
            idle_ms: 3000,
            max_wait_ms: 30_000,
            retry_delays_ms: vec![3000, 10_000, 30_000],
        });
        self.sync_active();
        self.recovery_drafts.retain(|item| item.id != id);
        self.message = "Recovered draft — choose which version to keep".into();
        cx.notify();
    }

    pub fn reopen_document(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.closed_tabs.pop() {
            self.open_in_new_tab(&path, cx);
        } else {
            self.set_message("No recently closed document".into(), cx);
        }
    }

    pub fn close_folder(&mut self, cx: &mut Context<Self>) {
        let folder = self
            .active_ref
            .as_ref()
            .and_then(DocumentRef::file_path)
            .and_then(|path| {
                self.folders
                    .iter()
                    .filter(|root| calmmd_core::core::paths::is_within(path, root))
                    .max_by_key(|root| root.len())
            })
            .cloned()
            .or_else(|| self.root.clone());
        if let Some(folder) = folder {
            if let Err(error) = self.close_root(&folder, cx) {
                self.set_message(error, cx);
            }
        }
    }

    pub fn close_root(&mut self, folder: &str, cx: &mut Context<Self>) -> Result<(), String> {
        use calmmd_core::core::paths::{is_within, path_key};
        let mut roots = self.folders.clone();
        roots.retain(|root| path_key(root) != path_key(folder));
        if roots.len() == self.folders.len() {
            return Ok(());
        }
        let detached =
            |path: &str| is_within(path, folder) && !roots.iter().any(|root| is_within(path, root));
        self.services
            .autosave
            .detach_paths(&self.window_label, detached)?;
        self.services
            .workspace
            .set_roots(&self.window_label, roots.clone())?;
        self.tabs
            .retain(|key| !DocumentRef::from_key(key).file_path().is_some_and(detached));
        self.closed_tabs
            .retain(|key| !DocumentRef::from_key(key).file_path().is_some_and(detached));
        let remove_active = self.active_file_path().is_some_and(detached);
        if self.root.as_deref() == Some(folder) {
            self.claim_space(None, cx);
        }
        self.folders = roots;
        self.root = self.folders.first().cloned();
        self.refresh_documents();
        self.refresh_recovery_drafts();
        if remove_active {
            self.active = None;
            self.active_ref = None;
            self.active_viewer = None;
            self.active_library_revision = None;
            self.text.clear();
            self.dirty = false;
            self.conflict = false;
            self.autosave_status = "clean".into();
            if let Some(path) = self.tabs.last().cloned() {
                self.open_document(&path, cx);
            }
        }
        self.set_message("Folder closed".into(), cx);
        self.persist_session_status();
        Ok(())
    }

    pub fn recent_folders(&self) -> Vec<String> {
        calmmd_core::kv::read(self.context(), "gpui/recent-folders")
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn clear_recent_folders(&self) -> Result<(), String> {
        calmmd_core::kv::write(self.context(), "gpui/recent-folders", "[]")
    }

    pub fn space_name(&self) -> Option<String> {
        let id = self.services.claims.space_for_window(&self.window_label)?;
        self.services
            .session
            .space(&id)
            .ok()
            .flatten()
            .map(|space| space.name)
    }

    pub fn save_space(&mut self, name: &str, cx: &mut Context<Self>) -> Result<(), String> {
        use calmmd_core::core::session::{SessionDto, SessionTabDto, SpaceDto};
        if name.trim().is_empty() {
            return Err("Enter a Space name.".into());
        }
        let root = self.root.clone();
        let existing = self.services.claims.space_for_window(&self.window_label);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let id = existing.clone().unwrap_or_else(|| {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            format!("gpui-{}-{unique}", std::process::id())
        });
        let created_at = match existing {
            Some(id) => self
                .services
                .session
                .space(&id)?
                .map_or(now, |space| space.created_at),
            None => now,
        };
        let tabs: Vec<_> = self
            .tabs
            .iter()
            .map(|key| match DocumentRef::from_key(key) {
                DocumentRef::File { path } => SessionTabDto {
                    path: Some(path),
                    document_ref: None,
                    draft_id: None,
                    cursor: 0,
                    top_line: 0,
                },
                reference @ DocumentRef::Library { .. } => SessionTabDto {
                    path: None,
                    document_ref: Some(reference),
                    draft_id: None,
                    cursor: 0,
                    top_line: 0,
                },
            })
            .collect();
        if root.is_none() && !tabs.iter().any(|tab| tab.document_ref.is_some()) {
            return Err("Open a folder or library note before saving a Space.".into());
        }
        let active = self
            .active_tab_key()
            .as_deref()
            .and_then(|active| self.tabs.iter().position(|key| key == active))
            .unwrap_or(0);
        self.services.session.save_space(&SpaceDto {
            v: 1,
            id: id.clone(),
            name: name.to_owned(),
            created_at,
            last_opened: now,
            session: SessionDto {
                root: root.clone(),
                extra_roots: if root.is_some() {
                    self.folders.iter().skip(1).cloned().collect()
                } else {
                    Vec::new()
                },
                tabs,
                active,
                ..Default::default()
            },
        })?;
        self.claim_space(Some(&id), cx);
        self.set_message(format!("Space saved: {name}"), cx);
        Ok(())
    }

    pub fn switch_space(&mut self, id: &str, cx: &mut Context<Self>) -> Result<(), String> {
        let mut space = self
            .services
            .session
            .space(id)?
            .ok_or("This Space no longer exists.")?;
        if self
            .services
            .claims
            .holder(id)
            .is_some_and(|owner| owner != self.window_label)
        {
            return Err("This Space is already open in another window.".into());
        }
        if let Some(root) = space.session.root.as_deref() {
            if !StdPath::new(root).is_dir() {
                return Err("The Space folder is unavailable.".into());
            }
            self.try_open_folder(root.into(), cx)?;
            for extra in &space.session.extra_roots {
                if StdPath::new(extra).is_dir() {
                    self.add_folder(extra.into(), cx)?;
                }
            }
        } else {
            self.clear_workspace_for_space(cx)?;
        }
        self.claim_space(Some(id), cx);
        self.tabs.clear();
        self.tab_titles.clear();
        for tab in &space.session.tabs {
            let Some(reference) = tab
                .document_ref
                .clone()
                .or_else(|| tab.path.clone().map(DocumentRef::file))
            else {
                continue;
            };
            match reference {
                DocumentRef::File { path } => {
                    if self.available_file_tab(&path)
                    {
                        self.tabs.push(path);
                    }
                }
                DocumentRef::Library {
                    library_id,
                    note_id,
                } => {
                    #[cfg(feature = "okfgraph-library")]
                    if let Ok(library) = self.services.library() {
                        if library.id() == library_id {
                            if let Ok(note) = library.note(&note_id) {
                                let key = DocumentRef::library(&library_id, &note_id).key();
                                self.tab_titles.insert(
                                    key.clone(),
                                    note.head
                                        .virtual_path
                                        .rsplit('/')
                                        .next()
                                        .unwrap_or(&note.head.virtual_path)
                                        .to_owned(),
                                );
                                self.tabs.push(key);
                            }
                        }
                    }
                    #[cfg(not(feature = "okfgraph-library"))]
                    let _ = (library_id, note_id);
                }
            }
        }
        let selected = space
            .session
            .tabs
            .get(space.session.active)
            .and_then(session_tab_key)
            .filter(|key| self.tabs.contains(key))
            .or_else(|| self.tabs.first().cloned());
        if let Some(key) = selected {
            self.open_document(&key, cx);
        }
        space.last_opened = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        self.services.session.save_space(&space)?;
        self.set_message(format!("Opened Space: {}", space.name), cx);
        Ok(())
    }

    fn clear_workspace_for_space(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        self.persist_active_library()?;
        self.services
            .autosave
            .flush_for_folder_switch(&self.window_label)?;
        self.services.workspace.sync(
            &self.window_label,
            calmmd_core::core::dto::WorkspaceSnapshotDto {
                root: None,
                documents: Vec::new(),
                active_document: None,
            },
        )?;
        self.services
            .autosave
            .release_saved_owner(&self.window_label);
        self.claim_space(None, cx);
        self.root = None;
        self.folders.clear();
        self.documents.clear();
        self.tabs.clear();
        self.tab_titles.clear();
        self.closed_tabs.clear();
        self.active = None;
        self.active_ref = None;
        self.active_viewer = None;
        self.active_library_revision = None;
        self.text = "Select a document, or create a new one.".into();
        self.dirty = false;
        self.conflict = false;
        self.autosave_status = "clean".into();
        self.mtime_ms = None;
        self.eol = "\n".into();
        self.bom = false;
        self.message = "Ready".into();
        cx.notify();
        Ok(())
    }

    pub fn delete_space(&mut self, id: &str, cx: &mut Context<Self>) -> Result<(), String> {
        if self
            .services
            .claims
            .holder(id)
            .is_some_and(|owner| owner != self.window_label)
        {
            return Err("Close this Space in its other window before deleting it.".into());
        }
        self.services.session.remove_space(id)?;
        if self
            .services
            .claims
            .space_for_window(&self.window_label)
            .as_deref()
            == Some(id)
        {
            self.claim_space(None, cx);
        }
        self.set_message("Space removed".into(), cx);
        Ok(())
    }

    pub fn open_folder(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        if let Err(error) = self.add_folder(path, cx) {
            self.set_message(error, cx);
        }
    }

    pub fn add_folder(
        &mut self,
        path: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        use calmmd_core::core::paths::path_key;
        if !path.is_dir() {
            return Err("The selected folder is unavailable.".into());
        }
        let path = path.to_string_lossy().into_owned();
        if !self
            .folders
            .iter()
            .any(|root| path_key(root) == path_key(&path))
        {
            let mut roots = self.folders.clone();
            roots.push(path.clone());
            self.services
                .workspace
                .set_roots(&self.window_label, roots.clone())?;
            self.folders = roots;
            self.root = self.folders.first().cloned();
            self.remember_folder(&path);
            self.refresh_documents();
        }
        self.set_message(format!("Folder opened: {path}"), cx);
        self.persist_session_status();
        Ok(())
    }

    fn remember_folder(&self, path: &str) {
        use calmmd_core::core::paths::path_key;
        let mut recent = self.recent_folders();
        recent.retain(|folder| path_key(folder) != path_key(path));
        recent.insert(0, path.to_owned());
        recent.truncate(12);
        if let Ok(raw) = serde_json::to_string(&recent) {
            let _ = calmmd_core::kv::write(self.context(), "gpui/recent-folders", &raw);
        }
    }

    pub fn try_open_folder(
        &mut self,
        path: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if !path.is_dir() {
            return Err("The selected folder is unavailable.".into());
        }
        self.persist_active_library()?;
        self.services
            .autosave
            .flush_for_folder_switch(&self.window_label)?;
        let path = path.to_string_lossy().into_owned();
        self.services.workspace.sync(
            &self.window_label,
            calmmd_core::core::dto::WorkspaceSnapshotDto {
                root: Some(path.clone()),
                documents: Vec::new(),
                active_document: None,
            },
        )?;
        self.services
            .autosave
            .release_saved_owner(&self.window_label);
        self.refresh_recovery_drafts();
        self.claim_space(None, cx);
        self.remember_folder(&path);
        self.folders = vec![path.clone()];
        self.root = Some(path);
        self.refresh_documents();
        self.active = None;
        self.active_ref = None;
        self.active_viewer = None;
        self.active_library_revision = None;
        self.tabs.clear();
        self.tab_titles.clear();
        self.closed_tabs.clear();
        self.text = "Select a document, or create a new one.".into();
        self.conflict = false;
        self.dirty = false;
        self.mtime_ms = None;
        self.eol = "\n".into();
        self.bom = false;
        self.autosave_status = "clean".into();
        self.message = format!(
            "Folder opened: {}",
            self.root.as_deref().unwrap_or_default()
        );
        self.persist_session_status();
        cx.notify();
        Ok(())
    }

    pub fn open_document(&mut self, path: &str, cx: &mut Context<Self>) {
        self.navigate_document(path, false, cx);
    }

    pub fn open_in_new_tab(&mut self, path: &str, cx: &mut Context<Self>) {
        self.navigate_document(path, true, cx);
    }

    fn navigate_document(&mut self, path: &str, new_tab: bool, cx: &mut Context<Self>) {
        match DocumentRef::from_key(path) {
            DocumentRef::Library {
                library_id,
                note_id,
            } => {
                #[cfg(feature = "okfgraph-library")]
                {
                    match self.services.library().and_then(|library| {
                        if library.id() != library_id {
                            return Err("This library is unavailable.".into());
                        }
                        let note = library.note(&note_id)?;
                        Ok((library_id, note))
                    }) {
                        Ok((library_id, note)) => {
                            self.open_library_note(library_id, note, new_tab, cx);
                        }
                        Err(error) => self.set_message(error, cx),
                    }
                }
                #[cfg(not(feature = "okfgraph-library"))]
                {
                    let _ = (&library_id, &note_id);
                    self.set_message(
                        "This document requires the OKFGraph library feature.".into(),
                        cx,
                    );
                }
                return;
            }
            DocumentRef::File { path } => {
                if crate::ui::viewer::Format::of(&path).is_some() {
                    self.open_viewer(&path, new_tab, cx);
                    return;
                }
                if matches!(self.active_ref.as_ref(), Some(DocumentRef::Library { .. }))
                    && !self.flush_before_close(cx)
                {
                    return;
                }
                self.navigate_file(&path, new_tab, cx);
            }
        }
    }

    #[cfg(feature = "okfgraph-library")]
    pub fn open_library_note(
        &mut self,
        library_id: String,
        note: calmmd_core::core::library::Note,
        new_tab: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.flush_before_close(cx) {
            return;
        }
        self.activate_library_note(library_id, note, new_tab, cx);
    }

    #[cfg(feature = "okfgraph-library")]
    fn activate_library_note(
        &mut self,
        library_id: String,
        note: calmmd_core::core::library::Note,
        new_tab: bool,
        cx: &mut Context<Self>,
    ) {
        let document = DocumentRef::library(library_id, note.head.id.clone());
        let key = document.key();
        let previous_key = self.active_tab_key();
        let replaced = place_tab(&mut self.tabs, previous_key.as_deref(), &key, new_tab);
        if let Some(replaced) = replaced {
            if let DocumentRef::File { path } = DocumentRef::from_key(&replaced) {
                let _ = self
                    .services
                    .workspace
                    .remove_document(&self.window_label, &path);
            }
            self.tab_titles.remove(&replaced);
        }
        let format = calmmd_core::core::workspace::decode_from_disk(&note.markdown);
        self.active = Some(note.head.virtual_path.clone());
        self.active_viewer = None;
        self.active_ref = Some(document);
        self.active_library_revision = Some(note.head.revision);
        self.library_revisions = self
            .services
            .library()
            .and_then(|library| library.revisions(&note.head.id))
            .unwrap_or_default();
        self.tab_titles.insert(
            key,
            note.head
                .virtual_path
                .rsplit('/')
                .next()
                .unwrap_or(&note.head.virtual_path)
                .to_owned(),
        );
        self.text = format.text;
        self.eol = format.eol;
        self.bom = format.bom;
        self.mtime_ms = None;
        self.conflict = false;
        self.dirty = false;
        self.autosave_status = "clean".into();
        self.sync_active();
        self.message = format!("Opened library note: {}", note.head.virtual_path);
        self.persist_session_status();
        cx.notify();
    }

    fn open_viewer(&mut self, path: &str, new_tab: bool, cx: &mut Context<Self>) {
        use calmmd_core::core::paths::path_key;
        let path = match dunce::canonicalize(path) {
            Ok(path)
                if path.is_file()
                    && path.to_str().is_some_and(|path| crate::ui::viewer::Format::of(path).is_some()) =>
            {
                path.to_string_lossy().into_owned()
            }
            _ => {
                self.set_message(crate::locale::tr(cx, "The original file is unavailable.").into(), cx);
                return;
            }
        };
        if !self.flush_before_close(cx) {
            return;
        }
        let previous = self.active_tab_key();
        let key = path_key(&path);
        let path = self.tabs.iter().find(|tab| path_key(tab) == key).cloned()
            .unwrap_or(path);
        if let Some(replaced) = place_tab(&mut self.tabs, previous.as_deref(), &path, new_tab) {
            if let DocumentRef::File { path } = DocumentRef::from_key(&replaced) {
                let _ = self.services.workspace.remove_document(&self.window_label, &path);
            }
            self.tab_titles.remove(&replaced);
        }
        self.active = None;
        self.active_ref = None;
        self.active_viewer = Some(path);
        self.active_library_revision = None;
        self.text.clear();
        self.dirty = false;
        self.conflict = false;
        self.mtime_ms = None;
        self.autosave_status = "clean".into();
        self.sync_active();
        self.message = crate::locale::tr(cx, "Read-only document").into();
        self.persist_session_status();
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
            crate::ui::viewer::Format::of(path).is_none() && !self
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

    /// Called by the editor on every user edit. Rust owns the autosave timer.
    pub fn editor_changed(&mut self, text: String, cx: &mut Context<Self>) {
        if self.active_viewer.is_some() || self.text == text {
            return;
        }
        self.text = text.clone();
        self.dirty = true;
        if matches!(self.active_ref.as_ref(), Some(DocumentRef::Library { .. })) {
            self.schedule_active_library_autosave();
        } else if let Some(path) = self
            .active_ref
            .as_ref()
            .and_then(DocumentRef::file_path)
            .map(str::to_owned)
        {
            let request = AutosaveRequest {
                buffer: calmmd_core::core::buffers::PersistRequest {
                    id: autosave_id(&self.window_label, &path),
                    owner: Some(self.window_label.clone()),
                    untitled_index: 0,
                    path: Some(path),
                    document_ref: None,
                    expected_revision: None,
                    text,
                    eol: self.eol.clone(),
                    bom: self.bom,
                    mtime_ms: self.mtime_ms,
                    conflict: self.conflict,
                },
                idle_ms: 3000,
                max_wait_ms: 30_000,
                retry_delays_ms: vec![3000, 10_000, 30_000],
            };
            self.services.autosave.touch(request);
            self.autosave_status = "dirty".into();
            self.sync_active();
        }
        cx.notify();
    }

    pub fn save_active(&mut self, cx: &mut Context<Self>) {
        if self.active_viewer.is_some() {
            self.set_message(crate::locale::tr(cx, "Read-only document").into(), cx);
            return;
        }
        if matches!(self.active_ref, Some(DocumentRef::Library { .. })) {
            match self.persist_active_library() {
                Ok(()) => self.message = "Saved to library".into(),
                Err(error) => self.message = error,
            }
            cx.notify();
            return;
        }
        let Some(path) = self.active.clone() else {
            self.message = "No document is open".into();
            cx.notify();
            return;
        };
        let state = self
            .services
            .autosave
            .flush(&autosave_id(&self.window_label, &path));
        self.conflict = state.conflict;
        self.autosave_status = state.status.clone();
        if state.conflict {
            self.message = "Save conflict — choose a version".into();
        } else if let Some(error) = state.last_error {
            self.message = error;
        } else {
            self.mtime_ms = state.mtime_ms.or(self.mtime_ms);
            self.dirty = false;
            self.message = "Saved".into();
        }
        self.sync_active();
        cx.notify();
    }

    pub fn restore_version(
        &mut self,
        path: &str,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.active_ref.as_ref().and_then(DocumentRef::file_path) != Some(path) {
            return Err("The active document changed.".into());
        }
        let text = self
            .services
            .history
            .read(path, id)?
            .ok_or("The saved version is unavailable.")?;
        self.services.history.save(path, &self.text, None)?;
        self.editor_changed(text, cx);
        self.set_message("Version restored".into(), cx);
        Ok(())
    }

    #[cfg(feature = "okfgraph-library")]
    pub fn restore_library_revision(
        &mut self,
        target_revision: i64,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let Some(DocumentRef::Library {
            library_id,
            note_id,
        }) = self.active_ref.clone()
        else {
            return Err("No library note is open.".into());
        };
        if self.dirty {
            self.persist_active_library()?;
        }
        let expected_current = self
            .active_library_revision
            .ok_or("The library note revision is unavailable.")?;
        let library = self.services.library()?;
        if library.id() != library_id {
            return Err("This library is unavailable.".into());
        }
        library.restore_revision(&note_id, expected_current, target_revision)?;
        let note = library.note(&note_id)?;
        self.activate_library_note(library_id, note, false, cx);
        self.message = format!("Restored library revision {target_revision}");
        cx.notify();
        Ok(())
    }

    #[cfg(feature = "okfgraph-library")]
    pub fn library_switched(&mut self, cx: &mut Context<Self>) {
        let file_tab = |key: &String| matches!(DocumentRef::from_key(key),DocumentRef::File {..});
        self.tabs.retain(file_tab);
        self.closed_tabs.retain(file_tab);
        self.tab_titles.retain(|key,_| file_tab(key));
        if matches!(self.active_ref,Some(DocumentRef::Library{..})) {
            self.active = None;
            self.active_ref = None;
            self.active_viewer = None;
            self.active_library_revision = None;
            self.library_revisions.clear();
            self.text = "Select a document, or create a new one.".into();
            if let Some(next) = self.tabs.last().cloned() {self.open_document(&next,cx);}
        }
        self.persist_session_status();
        cx.notify();
    }

    #[cfg(feature = "okfgraph-library")]
    pub fn refresh_after_library_restore(&mut self, cx: &mut Context<Self>) {
        let result = self.services.library().and_then(|library| {
            let heads = library.notes()?;
            let available: std::collections::HashSet<_> =
                heads.iter().map(|head| head.id.clone()).collect();
            self.tabs.retain(|key| match DocumentRef::from_key(key) {
                DocumentRef::Library { note_id, .. } => available.contains(&note_id),
                DocumentRef::File { .. } => true,
            });
            self.tab_titles
                .retain(|key, _| match DocumentRef::from_key(key) {
                    DocumentRef::Library { note_id, .. } => available.contains(&note_id),
                    DocumentRef::File { .. } => true,
                });
            for head in heads {
                let key = DocumentRef::library(library.id(), &head.id).key();
                self.tab_titles.insert(
                    key,
                    head.virtual_path
                        .rsplit('/')
                        .next()
                        .unwrap_or(&head.virtual_path)
                        .to_owned(),
                );
            }
            if let Some(DocumentRef::Library {
                library_id,
                note_id,
            }) = self.active_ref.clone()
            {
                match library.note(&note_id) {
                    Ok(note) => self.activate_library_note(library_id, note, false, cx),
                    Err(_) => {
                        self.active = None;
                        self.active_ref = None;
                        self.active_viewer = None;
                        self.active_library_revision = None;
                        self.library_revisions.clear();
                        self.text = "Select a document, or create a new one.".into();
                        self.dirty = false;
                        self.conflict = false;
                        self.autosave_status = "clean".into();
                        if let Some(next) = self.tabs.last().cloned() {
                            self.open_document(&next, cx);
                        }
                    }
                }
            }
            Ok(())
        });
        match result {
            Ok(()) => self.message = "Library restored from backup".into(),
            Err(error) => self.message = error,
        }
        if let Err(error) = self.persist_session() {
            self.message = format!("Could not save the workspace session: {error}");
        }
        cx.notify();
    }

    pub fn save_as(&mut self, destination: std::path::PathBuf, cx: &mut Context<Self>) {
        let Some(current) = self.active.clone() else {
            self.message = "No document is open".into();
            cx.notify();
            return;
        };
        let target = destination.to_string_lossy().into_owned();
        if calmmd_core::core::paths::path_key(&target)
            == calmmd_core::core::paths::path_key(&current)
        {
            self.save_active(cx);
            return;
        }
        let encoded =
            calmmd_core::core::workspace::encode_for_disk(&self.text, &self.eol, self.bom);
        if let Err(error) = calmmd_core::fsops::write_text_file(target.clone(), encoded) {
            self.message = format!("Could not save: {error}");
            cx.notify();
            return;
        }
        self.refresh_documents();
        self.message = format!("Saved a copy to {}", destination.display());
        cx.notify();
    }

    pub fn undo_active(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self
            .active_ref
            .as_ref()
            .and_then(DocumentRef::file_path)
            .map(str::to_owned)
        else {
            return;
        };
        match self
            .services
            .workspace
            .undo_document(&self.window_label, &path)
        {
            Ok(value) => {
                if let Some(text) = value.get("text").and_then(Value::as_str) {
                    self.text = text.to_owned();
                    self.dirty = true;
                }
                self.message = "Undo".into();
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    pub fn redo_active(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self
            .active_ref
            .as_ref()
            .and_then(DocumentRef::file_path)
            .map(str::to_owned)
        else {
            return;
        };
        match self
            .services
            .workspace
            .redo_document(&self.window_label, &path)
        {
            Ok(value) => {
                if let Some(text) = value.get("text").and_then(Value::as_str) {
                    self.text = text.to_owned();
                    self.dirty = true;
                }
                self.message = "Redo".into();
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    pub fn resolve_conflict(&mut self, keep_mine: bool, cx: &mut Context<Self>) {
        #[cfg(feature = "okfgraph-library")]
        if let Some(DocumentRef::Library {
            library_id,
            note_id,
        }) = self.active_ref.clone()
        {
            let result = self.services.library().and_then(|library| {
                if library.id() != library_id {
                    return Err("This library is unavailable.".into());
                }
                let latest = library.note(&note_id)?;
                if keep_mine {
                    self.active_library_revision = Some(latest.head.revision);
                    self.conflict = false;
                    self.dirty = true;
                    self.schedule_active_library_autosave();
                    self.message =
                        "Keeping your library edits; autosaving against the latest revision".into();
                } else {
                    let id = autosave_id(
                        &self.window_label,
                        &DocumentRef::library(&library_id, &note_id).key(),
                    );
                    buffers::app_store(&self.services.context).delete_draft(&id)?;
                    self.services.autosave.dispose(&id);
                    self.activate_library_note(library_id, latest, false, cx);
                    self.message = "Loaded the latest library revision".into();
                    self.refresh_recovery_drafts();
                }
                Ok(())
            });
            if let Err(error) = result {
                self.message = error;
            }
            cx.notify();
            return;
        }
        let Some(path) = self
            .active_ref
            .as_ref()
            .and_then(DocumentRef::file_path)
            .map(str::to_owned)
        else {
            return;
        };
        let choice = if keep_mine {
            ResolveChoice::KeepMine
        } else {
            ResolveChoice::LoadTheirs
        };
        match self
            .services
            .autosave
            .resolve(&autosave_id(&self.window_label, &path), choice)
        {
            Ok(result) => {
                if let Some(file) = result.file {
                    self.text = file.text;
                    self.eol = file.eol;
                    self.bom = file.bom;
                    self.mtime_ms = Some(file.mtime_ms);
                    self.dirty = false;
                } else if keep_mine {
                    self.mtime_ms = result.state.mtime_ms;
                    self.dirty = result.state.dirty;
                } else {
                    let _ = self
                        .services
                        .workspace
                        .remove_document(&self.window_label, &path);
                    self.active = None;
                    self.active_ref = None;
                    self.active_viewer = None;
                    self.active_library_revision = None;
                    self.text = "Select a document, or create a new one.".into();
                    self.conflict = false;
                    self.dirty = false;
                    self.autosave_status = "clean".into();
                    self.dirty = false;
                }
                self.autosave_status = result.state.status;
                self.conflict = result.state.conflict;
                self.message = if keep_mine {
                    "Kept local changes"
                } else if self.active.is_none() {
                    "Discarded draft"
                } else {
                    "Loaded disk version"
                }
                .into();
                self.sync_active();
                self.refresh_recovery_drafts();
            }
            Err(error) => self.message = error,
        }
        cx.notify();
    }

    pub fn set_spell_language(&mut self, language: Option<String>, cx: &mut Context<Self>) {
        self.spell_language = language;
        cx.notify();
    }

    pub fn claim_space(&mut self, space: Option<&str>, cx: &mut Context<Self>) {
        if let Some(other) = self.services.claims.claim(&self.window_label, space) {
            self.message = format!("Space is open in {other}");
        } else {
            self.services.windows.set_space(&self.window_label, space);
            self.message = match space {
                Some(space) => format!("Space set to {space}"),
                None => "Space cleared".into(),
            };
        }
        cx.notify();
    }

    pub fn set_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.text = text;
        cx.notify();
    }

    pub(crate) fn refresh_documents(&mut self) {
        self.documents = self
            .services
            .workspace
            .list_documents(&self.window_label, true, None)
            .ok()
            .and_then(|value| documents_from_value(&value))
            .unwrap_or_default();
    }

    fn apply_workspace_event(&mut self, event: &CoreEvent, cx: &mut Context<Self>) {
        let kind = event
            .payload
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("");
        let path = event.payload.get("path").and_then(Value::as_str);
        match kind {
            "content" => {
                if let Some(body) = event.payload.get("text").and_then(Value::as_str) {
                    if path == self.active.as_deref() {
                        if self.dirty {
                            self.conflict = true;
                            self.message =
                                "Document changed while editing — choose a version".into();
                            if let Some(mut dto) = self.active_dto() {
                                dto.conflict = true;
                                let _ = self.services.workspace.upsert_document(
                                    &self.window_label,
                                    dto,
                                    self.active.clone(),
                                );
                            }
                            return;
                        }
                        self.text = body.to_owned();
                        self.dirty = false;
                        self.mtime_ms = event
                            .payload
                            .get("mtimeMs")
                            .and_then(Value::as_f64)
                            .or(self.mtime_ms);
                        self.sync_active();
                    }
                }
                self.message = "Document changed in Rust".into();
            }
            "renamed" | "moved" => {
                if let (Some(from), Some(to)) = (
                    event.payload.get("from").and_then(Value::as_str),
                    event.payload.get("to").and_then(Value::as_str),
                ) {
                    if let Some(DocumentRef::File { path }) = self.active_ref.as_mut() {
                        if calmmd_core::core::paths::is_within(path, from) {
                            *path = calmmd_core::core::paths::rebase(path, from, to);
                            self.active = Some(path.clone());
                        }
                    }
                }
                if let (Some(from), Some(to)) = (
                    event.payload.get("from").and_then(Value::as_str),
                    event.payload.get("to").and_then(Value::as_str),
                ) {
                    if let Some(path) = self.active_viewer.as_mut() {
                        if calmmd_core::core::paths::is_within(path, from) {
                            *path = calmmd_core::core::paths::rebase(path, from, to);
                        }
                    }
                    for root in &mut self.folders {
                        if calmmd_core::core::paths::is_within(root, from) {
                            *root = calmmd_core::core::paths::rebase(root, from, to);
                        }
                    }
                    self.root = self.folders.first().cloned();
                    let mut favourites = self.favourites();
                    let mut changed = false;
                    for favourite in &mut favourites {
                        if calmmd_core::core::paths::is_within(favourite, from) {
                            *favourite = calmmd_core::core::paths::rebase(favourite, from, to);
                            changed = true;
                        }
                    }
                    if changed {
                        let _ = self.write_favourites(&favourites);
                    }
                    for tab in &mut self.tabs {
                        if let Some(path) = DocumentRef::from_key(tab).file_path() {
                            if calmmd_core::core::paths::is_within(path, from) {
                                *tab = calmmd_core::core::paths::rebase(path, from, to);
                            }
                        }
                    }
                }
                self.refresh_documents();
                self.message = format!("Workspace changed: {kind}");
            }
            "created" | "trashed" => {
                if kind == "trashed" {
                    if let Some(path) = path {
                        let removed =
                            |candidate: &str| calmmd_core::core::paths::is_within(candidate, path);
                        self.folders.retain(|folder| !removed(folder));
                        self.root = self.folders.first().cloned();
                        self.tabs.retain(|tab| {
                            !DocumentRef::from_key(tab).file_path().is_some_and(removed)
                        });
                        self.closed_tabs.retain(|tab| {
                            !DocumentRef::from_key(tab).file_path().is_some_and(removed)
                        });
                        let favourites = self.favourites();
                        let kept: Vec<_> = favourites
                            .iter()
                            .filter(|item| !removed(item))
                            .cloned()
                            .collect();
                        if favourites.len() != kept.len() {
                            let _ = self.write_favourites(&kept);
                        }
                        if self.active_file_path().is_some_and(removed)
                        {
                            self.active = None;
                            self.active_ref = None;
                            self.active_viewer = None;
                            self.active_library_revision = None;
                            self.text.clear();
                            self.dirty = false;
                            self.conflict = false;
                            self.autosave_status = "clean".into();
                            if let Some(next) = self.tabs.last().cloned() {
                                self.open_document(&next, cx);
                            }
                        }
                    }
                }
                self.refresh_documents();
                self.message = format!("Workspace changed: {kind}");
            }
            _ => {}
        }
    }

    fn apply_autosave_event(&mut self, event: &CoreEvent) {
        let Some(state) = event.payload.get("state") else {
            return;
        };
        let Some(id) = state.get("id").and_then(Value::as_str) else {
            return;
        };
        let prefix = format!("{}|", self.window_label);
        let Some(key) = id.strip_prefix(&prefix) else {
            return;
        };
        let Some(current) = self.services.autosave.status(id) else {
            return;
        };
        match DocumentRef::from_key(key) {
            document @ DocumentRef::Library { .. } => {
                if self.active_ref.as_ref() != Some(&document) {
                    return;
                }
                self.autosave_status = current.status.clone();
                if current.status == "clean"
                    && !current.dirty
                    && !current.conflict
                    && !self.conflict
                {
                    match self.persist_active_library() {
                        Ok(()) => self.message = "Autosaved".into(),
                        Err(error) => self.message = error,
                    }
                }
            }
            DocumentRef::File { path } => {
                let _ = self.services.workspace.update_autosave(
                    &self.window_label,
                    &path,
                    current.dirty,
                    current.conflict,
                    current.mtime_ms,
                );
                if !current.dirty
                    && !current.conflict
                    && self.active_ref.as_ref().and_then(DocumentRef::file_path)
                        != Some(path.as_str())
                    && !self.tabs.iter().any(|tab| tab == &path)
                {
                    let _ = self
                        .services
                        .workspace
                        .remove_document(&self.window_label, &path);
                    self.services.autosave.dispose_if_clean(id);
                }
                if self.active_ref.as_ref().and_then(DocumentRef::file_path) != Some(path.as_str())
                {
                    return;
                }
                self.autosave_status = current.status;
                self.conflict = current.conflict;
                if let Some(mtime) = current.mtime_ms {
                    self.mtime_ms = Some(mtime);
                }
                self.dirty = current.dirty;
                if self.conflict {
                    self.message = "Save conflict — choose a version".into();
                } else if self.autosave_status == "clean" {
                    self.message = "Autosaved".into();
                }
            }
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

    #[cfg(feature = "okfgraph-library")]
    fn schedule_active_library_autosave(&mut self) {
        let (document, revision) = match (self.active_ref.clone(), self.active_library_revision) {
            (Some(document @ DocumentRef::Library { .. }), Some(revision)) => (document, revision),
            _ => return,
        };
        let id = autosave_id(&self.window_label, &document.key());
        let state = self.services.autosave.touch(AutosaveRequest {
            buffer: buffers::PersistRequest {
                id,
                owner: Some(self.window_label.clone()),
                untitled_index: 0,
                path: None,
                document_ref: Some(document),
                expected_revision: Some(revision),
                text: self.text.clone(),
                eol: self.eol.clone(),
                bom: self.bom,
                mtime_ms: None,
                conflict: false,
            },
            idle_ms: 3000,
            max_wait_ms: 30_000,
            retry_delays_ms: vec![3000, 10_000, 30_000],
        });
        self.autosave_status = state.status;
    }

    #[cfg(not(feature = "okfgraph-library"))]
    fn schedule_active_library_autosave(&mut self) {}

    #[cfg(feature = "okfgraph-library")]
    fn persist_active_library(&mut self) -> Result<(), String> {
        let Some(DocumentRef::Library {
            library_id,
            note_id,
        }) = self.active_ref.as_ref()
        else {
            return Ok(());
        };
        if !self.dirty {
            return Ok(());
        }
        if self.conflict {
            return Err("Resolve the library revision conflict before saving.".into());
        }
        let revision = self
            .active_library_revision
            .ok_or("The library note revision is unavailable.")?;
        let library = self.services.library()?;
        if library.id() != library_id {
            return Err("This library is unavailable.".into());
        }
        let id = autosave_id(
            &self.window_label,
            &DocumentRef::library(library_id, note_id).key(),
        );
        if self
            .services
            .autosave
            .status(&id)
            .is_some_and(|state| state.dirty)
        {
            let buffered = self.services.autosave.flush(&id);
            if buffered.status == "error" {
                self.autosave_status = "error".into();
            }
        }
        let markdown =
            calmmd_core::core::workspace::encode_for_disk(&self.text, &self.eol, self.bom);
        let saved = match library.save(note_id, revision, &markdown) {
            Ok(saved) => saved,
            Err(error) => {
                if error.contains("changed in the library") {
                    self.conflict = true;
                    self.autosave_status = "conflict".into();
                    self.refresh_recovery_drafts();
                } else {
                    self.autosave_status = "error".into();
                }
                return Err(error);
            }
        };
        self.active_library_revision = Some(saved.revision);
        self.dirty = false;
        self.conflict = false;
        self.autosave_status = "clean".into();
        self.library_revisions = library.revisions(note_id).unwrap_or_default();
        let draft_store = buffers::app_store(&self.services.context);
        draft_store.delete_draft(&id)?;
        self.services.autosave.dispose(&id);
        self.refresh_recovery_drafts();
        Ok(())
    }

    #[cfg(not(feature = "okfgraph-library"))]
    fn persist_active_library(&mut self) -> Result<(), String> {
        if matches!(self.active_ref.as_ref(), Some(DocumentRef::Library { .. })) {
            Err("This document requires the OKFGraph library feature.".into())
        } else {
            Ok(())
        }
    }

    pub fn flush_before_close(&mut self, cx: &mut Context<Self>) -> bool {
        if matches!(self.active_ref.as_ref(), Some(DocumentRef::Library { .. })) {
            if let Err(error) = self.persist_active_library() {
                self.message = error;
                cx.notify();
                return false;
            }
        }
        match self.services.autosave.flush_owner(&self.window_label) {
            Ok(()) => match self.persist_session() {
                Ok(()) => true,
                Err(error) => {
                    self.message = format!("Could not save the workspace session: {error}");
                    cx.notify();
                    false
                }
            },
            Err(error) => {
                self.message = error;
                cx.notify();
                false
            }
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
