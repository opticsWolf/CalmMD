//! Document tabs: the open set, labels, activation and refresh.

use super::*;

impl WorkspaceState {
    pub fn active_tab_key(&self) -> Option<String> {
        self.active_viewer
            .clone()
            .or_else(|| self.active_ref.as_ref().map(DocumentRef::key))
    }

    pub fn tabs(&self) -> &[String] {
        &self.tabs
    }

    #[cfg(feature = "okfgraph-library")]
    pub fn update_library_paths(
        &mut self,
        library: &str,
        notes: &[calmmd_core::core::library::NoteHead],
        cx: &mut Context<Self>,
    ) {
        let active = self.active_tab_key();
        for head in notes {
            let key = DocumentRef::library(library, &head.id).key();
            if !self.tabs.contains(&key) {
                continue;
            }
            self.tab_titles.insert(
                key.clone(),
                calmmd_core::core::paths::basename(&head.virtual_path),
            );
            if Some(&key) == active.as_ref() {
                self.active = Some(head.virtual_path.clone());
                if !self.dirty
                    && !self.conflict
                    && self
                        .active_library_revision
                        .is_some_and(|revision| head.revision > revision)
                {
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

    pub fn open_document(&mut self, path: &str, cx: &mut Context<Self>) {
        self.navigate_document(path, false, cx);
    }

    pub fn open_in_new_tab(&mut self, path: &str, cx: &mut Context<Self>) {
        self.navigate_document(path, true, cx);
    }

    pub(super) fn navigate_document(&mut self, path: &str, new_tab: bool, cx: &mut Context<Self>) {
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

    pub(crate) fn refresh_documents(&mut self) {
        self.documents = self
            .services
            .workspace
            .list_documents(&self.window_label, true, None)
            .ok()
            .and_then(|value| documents_from_value(&value))
            .unwrap_or_default();
    }
}
