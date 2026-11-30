//! Recovery drafts and external-change conflicts.

use super::*;

impl WorkspaceState {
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

    pub(super) fn refresh_recovery_drafts(&mut self) {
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
}
