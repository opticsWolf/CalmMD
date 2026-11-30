//! OKFGraph library viewers and note revisions.

use super::*;

impl WorkspaceState {
    #[cfg(feature = "okfgraph-library")]
    pub fn library_revisions(&self) -> &[calmmd_core::core::library::NoteRevision] {
        &self.library_revisions
    }

    #[cfg(feature = "okfgraph-library")]
    pub fn active_library_revision(&self) -> Option<i64> {
        self.active_library_revision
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
    pub(super) fn activate_library_note(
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

    pub(super) fn open_viewer(&mut self, path: &str, new_tab: bool, cx: &mut Context<Self>) {
        use calmmd_core::core::paths::path_key;
        let path = match dunce::canonicalize(path) {
            Ok(path)
                if path.is_file()
                    && path
                        .to_str()
                        .is_some_and(|path| crate::ui::viewer::Format::of(path).is_some()) =>
            {
                path.to_string_lossy().into_owned()
            }
            _ => {
                self.set_message(
                    crate::locale::tr(cx, "The original file is unavailable.").into(),
                    cx,
                );
                return;
            }
        };
        if !self.flush_before_close(cx) {
            return;
        }
        let previous = self.active_tab_key();
        let key = path_key(&path);
        let path = self
            .tabs
            .iter()
            .find(|tab| path_key(tab) == key)
            .cloned()
            .unwrap_or(path);
        if let Some(replaced) = place_tab(&mut self.tabs, previous.as_deref(), &path, new_tab) {
            if let DocumentRef::File { path } = DocumentRef::from_key(&replaced) {
                let _ = self
                    .services
                    .workspace
                    .remove_document(&self.window_label, &path);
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
        let file_tab =
            |key: &String| matches!(DocumentRef::from_key(key), DocumentRef::File { .. });
        self.tabs.retain(file_tab);
        self.closed_tabs.retain(file_tab);
        self.tab_titles.retain(|key, _| file_tab(key));
        if matches!(self.active_ref, Some(DocumentRef::Library { .. })) {
            self.active = None;
            self.active_ref = None;
            self.active_viewer = None;
            self.active_library_revision = None;
            self.library_revisions.clear();
            self.text = "Select a document, or create a new one.".into();
            if let Some(next) = self.tabs.last().cloned() {
                self.open_document(&next, cx);
            }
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

    #[cfg(feature = "okfgraph-library")]
    pub(super) fn schedule_active_library_autosave(&mut self) {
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
    pub(super) fn schedule_active_library_autosave(&mut self) {}

    #[cfg(feature = "okfgraph-library")]
    pub(super) fn persist_active_library(&mut self) -> Result<(), String> {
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
    pub(super) fn persist_active_library(&mut self) -> Result<(), String> {
        if matches!(self.active_ref.as_ref(), Some(DocumentRef::Library { .. })) {
            Err("This document requires the OKFGraph library feature.".into())
        } else {
            Ok(())
        }
    }
}
