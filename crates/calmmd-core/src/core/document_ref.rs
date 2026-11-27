//! Stable identities for documents backed by a file or a CalmMD library.

use serde::{Deserialize, Serialize};

const LIBRARY_PREFIX: &str = "calmmd-library://";

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum DocumentRef {
    File { path: String },
    Library { library_id: String, note_id: String },
}

impl DocumentRef {
    pub fn file(path: impl Into<String>) -> Self {
        Self::File { path: path.into() }
    }

    pub fn library(library_id: impl Into<String>, note_id: impl Into<String>) -> Self {
        Self::Library {
            library_id: library_id.into(),
            note_id: note_id.into(),
        }
    }

    /// A stable key suitable for a tab or cache key. File keys remain backward compatible.
    pub fn key(&self) -> String {
        match self {
            Self::File { path } => path.clone(),
            Self::Library {
                library_id,
                note_id,
            } => format!("{LIBRARY_PREFIX}{library_id}/{note_id}"),
        }
    }

    pub fn from_key(key: &str) -> Self {
        if let Some(parts) = key.strip_prefix(LIBRARY_PREFIX) {
            if let Some((library_id, note_id)) = parts.split_once('/') {
                if !library_id.is_empty() && !note_id.is_empty() {
                    return Self::library(library_id, note_id);
                }
            }
        }
        Self::file(key)
    }

    pub fn file_path(&self) -> Option<&str> {
        match self {
            Self::File { path } => Some(path),
            Self::Library { .. } => None,
        }
    }

    pub fn library_ids(&self) -> Option<(&str, &str)> {
        match self {
            Self::Library {
                library_id,
                note_id,
            } => Some((library_id, note_id)),
            Self::File { .. } => None,
        }
    }
}
