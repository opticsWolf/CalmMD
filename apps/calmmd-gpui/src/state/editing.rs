//! The active document buffer: text, dirty state, save, undo and autosave.

use super::*;

impl WorkspaceState {
    pub fn text(&self) -> &str {
        &self.text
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

    pub fn set_spell_language(&mut self, language: Option<String>, cx: &mut Context<Self>) {
        self.spell_language = language;
        cx.notify();
    }

    pub(super) fn apply_autosave_event(&mut self, event: &CoreEvent) {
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
}
