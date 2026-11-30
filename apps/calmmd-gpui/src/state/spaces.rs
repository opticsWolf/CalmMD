//! Folders, roots, favourites and Space lifecycle.

use super::*;

impl WorkspaceState {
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

    pub(super) fn write_favourites(&self, values: &[String]) -> Result<(), String> {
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
                    if self.available_file_tab(&path) {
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

    pub(super) fn clear_workspace_for_space(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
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

    pub(super) fn remember_folder(&self, path: &str) {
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
}
