//! Session persistence: what reopens when the window comes back.

use super::*;

impl WorkspaceState {
    pub(super) fn available_file_tab(&self, path: &str) -> bool {
        StdPath::new(path).is_file()
            && (crate::ui::viewer::Format::of(path).is_some()
                || self
                    .services
                    .workspace
                    .resolve(&self.window_label, path)
                    .is_ok())
    }

    pub(super) fn restore_saved_session(&mut self, cx: &mut Context<Self>) {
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
                    DocumentRef::File { path } => self.available_file_tab(&path),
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

    pub(super) fn persist_session(&self) -> Result<(), String> {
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

    pub(super) fn persist_session_status(&mut self) {
        if let Err(error) = self.persist_session() {
            self.message = format!("Could not save the workspace session: {error}");
        }
    }

    pub fn reopen_document(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.closed_tabs.pop() {
            self.open_in_new_tab(&path, cx);
        } else {
            self.set_message("No recently closed document".into(), cx);
        }
    }
}
