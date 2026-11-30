//! Shared in-memory [`HistoryStore`] for unit tests.
//!
//! The document stores (buffers, autosave, history, session, workspace) all keep
//! their bytes behind `HistoryStore`, so the fake is the same in every one of
//! their test modules. One copy keeps the fake's semantics — sorted `list`, no
//! errors — from drifting between suites.

use crate::core::history::HistoryStore;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub struct MemoryStore {
    values: Arc<Mutex<HashMap<String, String>>>,
}

impl HistoryStore for MemoryStore {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        Ok(self.values.lock().unwrap().get(key).cloned())
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        self.values
            .lock()
            .unwrap()
            .insert(key.to_owned(), value.to_owned());
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<(), String> {
        self.values.lock().unwrap().remove(key);
        Ok(())
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, String> {
        let mut keys: Vec<String> = self
            .values
            .lock()
            .unwrap()
            .keys()
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect();
        keys.sort();
        Ok(keys)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_is_prefix_filtered_and_sorted() {
        let store = MemoryStore::default();
        store.set("b/2", "x").unwrap();
        store.set("a/1", "x").unwrap();
        store.set("a/2", "x").unwrap();
        assert_eq!(store.list("a/").unwrap(), vec!["a/1", "a/2"]);
        store.delete("a/1").unwrap();
        assert_eq!(store.list("").unwrap(), vec!["a/2", "b/2"]);
    }
}
