//! `WorkspaceState` reaction to core events pushed from Rust.

use super::*;
use calmmd_core::core::paths::{is_within, rebase};

/// Rewrite `path` in place when it sits under `from`; reports whether it moved.
fn rebase_under(path: &mut String, from: &str, to: &str) -> bool {
    if !is_within(path, from) {
        return false;
    }
    *path = rebase(path, from, to);
    true
}

impl WorkspaceState {
    pub(super) fn apply_workspace_event(&mut self, event: &CoreEvent, cx: &mut Context<Self>) {
        let kind = event
            .payload
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("");
        match kind {
            "content" => self.on_content_changed(event),
            "renamed" | "moved" => self.on_path_rewritten(event, kind),
            "created" | "trashed" => self.on_folder_shape_changed(event, kind, cx),
            _ => {}
        }
    }

    fn on_content_changed(&mut self, event: &CoreEvent) {
        let path = event.payload.get("path").and_then(Value::as_str);
        let body = event.payload.get("text").and_then(Value::as_str);
        if path == self.active.as_deref() {
            if let Some(body) = body {
                if self.begin_content_conflict() {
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

    /// Flags a conflict when a live edit would be overwritten; true when handled.
    fn begin_content_conflict(&mut self) -> bool {
        if !self.dirty {
            return false;
        }
        self.conflict = true;
        self.message = "Document changed while editing — choose a version".into();
        if let Some(mut dto) = self.active_dto() {
            dto.conflict = true;
            let _ = self.services.workspace.upsert_document(
                &self.window_label,
                dto,
                self.active.clone(),
            );
        }
        true
    }

    fn on_path_rewritten(&mut self, event: &CoreEvent, kind: &str) {
        let from = event.payload.get("from").and_then(Value::as_str);
        let to = event.payload.get("to").and_then(Value::as_str);
        if let (Some(from), Some(to)) = (from, to) {
            self.rebase_active_ref(from, to);
            self.rebase_open_set(from, to);
        }
        self.refresh_documents();
        self.message = format!("Workspace changed: {kind}");
    }

    fn rebase_active_ref(&mut self, from: &str, to: &str) {
        if let Some(DocumentRef::File { path }) = self.active_ref.as_mut() {
            if rebase_under(path, from, to) {
                self.active = Some(path.clone());
            }
        }
    }

    /// Follows a rename through every path the shell holds: viewer, roots,
    /// favourites and tabs.
    fn rebase_open_set(&mut self, from: &str, to: &str) {
        if let Some(path) = self.active_viewer.as_mut() {
            rebase_under(path, from, to);
        }
        for root in &mut self.folders {
            rebase_under(root, from, to);
        }
        self.root = self.folders.first().cloned();
        let mut favourites = self.favourites();
        let mut moved = false;
        for favourite in &mut favourites {
            moved |= rebase_under(favourite, from, to);
        }
        if moved {
            let _ = self.write_favourites(&favourites);
        }
        for tab in &mut self.tabs {
            if let Some(path) = DocumentRef::from_key(tab).file_path() {
                if is_within(path, from) {
                    *tab = rebase(path, from, to);
                }
            }
        }
    }

    fn on_folder_shape_changed(&mut self, event: &CoreEvent, kind: &str, cx: &mut Context<Self>) {
        let path = event.payload.get("path").and_then(Value::as_str);
        if kind == "trashed" {
            if let Some(path) = path {
                self.forget_trashed_path(path, cx);
            }
        }
        self.refresh_documents();
        self.message = format!("Workspace changed: {kind}");
    }

    /// Drops every trace of a trashed subtree and re-activates what is left.
    fn forget_trashed_path(&mut self, removed_path: &str, cx: &mut Context<Self>) {
        let removed = |candidate: &str| is_within(candidate, removed_path);
        self.folders.retain(|folder| !removed(folder));
        self.root = self.folders.first().cloned();
        self.tabs
            .retain(|tab| !DocumentRef::from_key(tab).file_path().is_some_and(removed));
        self.closed_tabs
            .retain(|tab| !DocumentRef::from_key(tab).file_path().is_some_and(removed));
        let favourites = self.favourites();
        let kept: Vec<_> = favourites
            .iter()
            .filter(|item| !removed(item))
            .cloned()
            .collect();
        if favourites.len() != kept.len() {
            let _ = self.write_favourites(&kept);
        }
        if !self.active_file_path().is_some_and(removed) {
            return;
        }
        self.clear_active_document();
        if let Some(next) = self.tabs.last().cloned() {
            self.open_document(&next, cx);
        }
    }

    fn clear_active_document(&mut self) {
        self.active = None;
        self.active_ref = None;
        self.active_viewer = None;
        self.active_library_revision = None;
        self.text.clear();
        self.dirty = false;
        self.conflict = false;
        self.autosave_status = "clean".into();
    }
}
