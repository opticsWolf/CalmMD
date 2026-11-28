//! GPUI adapters around `calmmd-core` services.

use calmmd_core::{
    core::{
        autosave::{create_app_autosave, AppAutosave},
        history::{app_history, AppHistory, AppHistoryStore},
        session::{app_store, SessionStore},
        workspace::WorkspaceRegistry,
    },
    mcp::{McpManager, McpStatus},
    windows::SpaceClaims,
    AppContext, EventSink, WindowInfo, WindowRegistry,
};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

/// One core-originated event, delivered to GPUI views.
#[derive(Clone, Debug)]
pub struct CoreEvent {
    pub target: Option<String>,
    pub name: String,
    pub payload: Value,
}

/// Event sink that forwards core events into a channel consumed by GPUI.
pub struct ChannelEvents {
    tx: mpsc::UnboundedSender<CoreEvent>,
}

impl EventSink for ChannelEvents {
    fn emit(&self, target: Option<&str>, name: &str, payload: Value) {
        let _ = self.tx.send(CoreEvent {
            target: target.map(str::to_owned),
            name: name.to_owned(),
            payload,
        });
    }
}

/// Window registry shared by the shell and MCP.
#[derive(Default)]
pub struct ShellWindows {
    inner: Mutex<Vec<WindowInfo>>,
}

impl ShellWindows {
    pub fn register(&self, label: &str) {
        let mut windows = self.inner.lock().unwrap();
        if !windows.iter().any(|window| window.label == label) {
            windows.push(WindowInfo {
                label: label.to_owned(),
                title: "CalmMD".into(),
                space_id: None,
            });
        }
    }

    #[allow(dead_code)]
    pub fn remove(&self, label: &str) {
        self.inner
            .lock()
            .unwrap()
            .retain(|window| window.label != label);
    }

    #[allow(dead_code)]
    pub fn set_space(&self, label: &str, space: Option<&str>) {
        if let Some(window) = self
            .inner
            .lock()
            .unwrap()
            .iter_mut()
            .find(|window| window.label == label)
        {
            window.space_id = space.map(str::to_owned);
        }
    }
}

impl WindowRegistry for ShellWindows {
    fn windows(&self) -> Vec<WindowInfo> {
        self.inner.lock().unwrap().clone()
    }

    fn space_holder(&self, space: &str) -> Option<String> {
        self.inner
            .lock()
            .unwrap()
            .iter()
            .find(|window| window.space_id.as_deref() == Some(space))
            .map(|window| window.label.clone())
    }
}

#[cfg(feature = "okfgraph-library")]
#[derive(Default)]
struct Libraries {
    // The first entry is the active library. Paths are persisted in this order.
    paths: Vec<std::path::PathBuf>,
    opened: Option<Arc<calmmd_core::core::library::Library>>,
}

/// All core services shared by windows in one GPUI process.
#[allow(dead_code)]
pub struct Services {
    pub context: AppContext,
    pub events: Option<mpsc::UnboundedReceiver<CoreEvent>>,
    pub event_sender: mpsc::UnboundedSender<CoreEvent>,
    pub windows: Arc<ShellWindows>,
    pub claims: Arc<SpaceClaims>,
    pub workspace: Arc<WorkspaceRegistry>,
    pub autosave: Arc<AppAutosave>,
    pub session: SessionStore<AppHistoryStore>,
    pub history: AppHistory,
    pub mcp: Arc<McpManager>,
    runtime: tokio::runtime::Runtime,
    runtime_handle: tokio::runtime::Handle,
    #[cfg(feature = "okfgraph-library")]
    library: Mutex<Libraries>,
}

impl Services {
    pub fn runtime_handle(&self) -> &tokio::runtime::Handle {
        &self.runtime_handle
    }

    pub fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    #[cfg(feature = "okfgraph-library")]
    pub fn library(&self) -> Result<Arc<calmmd_core::core::library::Library>, String> {
        use calmmd_core::core::library::Library;
        let mut library = self
            .library
            .lock()
            .map_err(|_| "The library is unavailable.")?;
        if let Some(existing) = library.opened.as_ref() {
            return Ok(existing.clone());
        }
        let default = self.context.data_dir().join("library.lbug");
        let path = library.paths.first().unwrap_or(&default);
        if path != &default && !path.is_file() {
            return Err(format!("Database unavailable: {}", path.display()));
        }
        let opened = Arc::new(Library::open(path)?);
        library.opened = Some(opened.clone());
        self.mcp.set_library(opened.clone());
        Ok(opened)
    }

    #[cfg(feature = "okfgraph-library")]
    pub fn library_paths(&self) -> Vec<std::path::PathBuf> {
        self.library.lock().unwrap().paths.clone()
    }

    #[cfg(feature = "okfgraph-library")]
    pub fn activate_library(
        &self,
        path: std::path::PathBuf,
        opened: Arc<calmmd_core::core::library::Library>,
    ) -> Result<(), String> {
        let mut libraries = self
            .library
            .lock()
            .map_err(|_| "The library is unavailable.")?;
        let mut paths = libraries.paths.clone();
        paths.retain(|p| p != &path);
        paths.insert(0, path);
        paths.truncate(10);
        calmmd_core::kv::write(
            &self.context,
            "gpui/library-paths",
            &serde_json::to_string(&paths).map_err(|e| e.to_string())?,
        )?;
        libraries.paths = paths;
        libraries.opened = Some(opened.clone());
        self.mcp.set_library(opened);
        Ok(())
    }

    pub async fn start_mcp(&self) -> Result<McpStatus, String> {
        #[cfg(feature = "okfgraph-library")]
        self.library()?;
        self.mcp.start().await
    }

    pub fn new(data_dir: std::path::PathBuf) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("Tokio runtime for CalmMD services");
        let runtime_handle = runtime.handle().clone();
        let (tx, events) = mpsc::unbounded_channel();
        let windows = Arc::new(ShellWindows::default());
        windows.register("main");
        let claims = Arc::new(SpaceClaims::default());
        let context = AppContext::new(
            data_dir,
            Arc::new(ChannelEvents { tx: tx.clone() }),
            windows.clone() as Arc<dyn WindowRegistry>,
        );

        let workspace = WorkspaceRegistry::new(context.clone());
        workspace.reject_dirty_tool_writes();
        let autosave = Arc::new(create_app_autosave(&context));
        let session_store = app_store(&context);
        let history = app_history(&context);

        let mcp = McpManager::new(context.clone(), workspace.clone());
        Self {
            #[cfg(feature = "okfgraph-library")]
            library: Mutex::new(Libraries {
                paths: calmmd_core::kv::read(&context, "gpui/library-paths")
                    .ok()
                    .flatten()
                    .and_then(|s| serde_json::from_str::<Vec<std::path::PathBuf>>(&s).ok())
                    .filter(|paths| !paths.is_empty())
                    .unwrap_or_else(|| vec![context.data_dir().join("library.lbug")]),
                opened: None,
            }),
            mcp: mcp.clone(),
            workspace,
            autosave,
            session: session_store,
            history,
            context,
            events: Some(events),
            event_sender: tx,
            windows,
            claims,
            runtime,
            runtime_handle,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir() -> std::path::PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("calmmd-gpui-editor-gate-{stamp}"))
    }

    #[test]
    fn editor_gate_services_write_undo_redo_and_spellcheck() {
        let dir = temp_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let services = Services::new(dir.clone());
        services
            .workspace
            .sync(
                "main",
                calmmd_core::core::dto::WorkspaceSnapshotDto {
                    root: Some(dir.to_string_lossy().into_owned()),
                    documents: Vec::new(),
                    active_document: None,
                },
            )
            .unwrap();

        let created = services
            .workspace
            .create_document("main", None, "gate.md", Some("one\n"))
            .unwrap();
        let path = created
            .get("path")
            .and_then(Value::as_str)
            .unwrap()
            .to_owned();

        services
            .workspace
            .write_document("main", &path, "two\n", "replace", true)
            .unwrap();
        let undone = services.workspace.undo_document("main", &path).unwrap();
        assert_eq!(undone.get("text").and_then(Value::as_str), Some("one\n"));
        let redone = services.workspace.redo_document("main", &path).unwrap();
        assert_eq!(redone.get("text").and_then(Value::as_str), Some("two\n"));

        services
            .history
            .save(&path, "two\n", Some("editor gate"))
            .unwrap();
        assert!(!services.history.list(&path).unwrap().is_empty());

        let misspelled = calmmd_core::core::spell::check_text(&services.context, "recieve", None)
            .unwrap()
            .unwrap_or_default();
        assert!(
            !misspelled.is_empty(),
            "bundled dictionary should flag recieve"
        );

        let _ = std::fs::remove_dir_all(created.get("path").and_then(Value::as_str).unwrap());
    }
}

#[cfg(all(test, feature = "okfgraph-library"))]
mod library_switch_tests {
    use super::*;
    #[test]
    #[ignore = "requires the OKFGraph native runtime"]
    fn recent_selection_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let second = dir.path().join("research.lbug");
        let id;
        {
            let services = Services::new(dir.path().into());
            let first = services.library().unwrap();
            let db = Arc::new(calmmd_core::core::library::Library::open(&second).unwrap());
            id = db.id().to_owned();
            assert_ne!(first.id(), id);
            services.activate_library(second.clone(), db).unwrap();
            assert_eq!(services.library().unwrap().id(), id);
        }
        let reopened = Services::new(dir.path().into());
        assert_eq!(
            reopened.library_paths(),
            vec![second, dir.path().join("library.lbug")]
        );
        assert_eq!(reopened.library().unwrap().id(), id);
    }
}
