//! Headless CalmMD MCP host. It starts the same core services as the shells, with no UI process.
//!
//! The host owns the OKFGraph database itself, so the `okf_*` and
//! `calmmd_library_*` tools work with no app running. Point it at a database
//! with `--library <path>` or `OKFGRAPH_DB_PATH`; the default is
//! `<data dir>/library.lbug`, matching the app's own library location.

use calmmd_core::{
    app::WindowRegistry,
    core::{dto::WorkspaceSnapshotDto, session::app_store, workspace::WorkspaceRegistry},
    mcp::McpManager,
    AppContext, WindowInfo,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Default)]
struct MainWindows;

impl WindowRegistry for MainWindows {
    fn windows(&self) -> Vec<WindowInfo> {
        vec![WindowInfo {
            label: "main".into(),
            title: "CalmMD headless".into(),
            space_id: None,
        }]
    }
}

fn value_arg(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|arg| arg == flag)
        .and_then(|index| args.get(index + 1))
        .cloned()
}

fn data_dir(args: &[String]) -> PathBuf {
    value_arg(args, "--data-dir")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("CALMMD_DATA_DIR").map(PathBuf::from))
        .unwrap_or_else(std::env::temp_dir)
        .join("calmmd-mcp")
}

/// The graph database this host owns: an explicit `--library` wins over
/// `OKFGRAPH_DB_PATH`, which wins over the app's default location.
fn library_path(args: &[String], data_dir: &Path) -> PathBuf {
    value_arg(args, "--library")
        .or_else(|| std::env::var("OKFGRAPH_DB_PATH").ok())
        .map(PathBuf::from)
        .unwrap_or_else(|| data_dir.join("library.lbug"))
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let data_dir = data_dir(&args);
    std::fs::create_dir_all(&data_dir).map_err(|error| error.to_string())?;
    let library = library_path(&args, &data_dir);
    let app = AppContext::new(
        data_dir,
        Arc::new(calmmd_core::app::NullEvents),
        Arc::new(MainWindows),
    );
    let workspace = WorkspaceRegistry::new(app.clone());
    let session = app_store(&app);
    let root = value_arg(&args, "--root")
        .or_else(|| session.session("main").ok().flatten().and_then(|s| s.root))
        .ok_or_else(|| "Pass --root <folder> or open a folder in CalmMD first".to_owned())?;
    if !PathBuf::from(&root).is_dir() {
        return Err(format!("Folder does not exist: {root}"));
    }
    workspace.sync(
        "main",
        WorkspaceSnapshotDto {
            root: Some(root),
            documents: Vec::new(),
            active_document: None,
        },
    )?;

    let runtime = tokio::runtime::Runtime::new().map_err(|error| error.to_string())?;
    runtime.block_on(async move {
        let manager = McpManager::new(app, workspace);
        // A missing graph is not fatal: every other tool still works, and the
        // `okf_*` tools report why they have no library.
        #[cfg(feature = "okfgraph-library")]
        match calmmd_core::core::library::Library::open(&library) {
            Ok(opened) => {
                manager.set_library(Arc::new(opened));
                println!("CALMMD_LIBRARY={}", library.display());
            }
            Err(error) => eprintln!(
                "OKFGraph library unavailable at {}: {error}",
                library.display()
            ),
        }
        #[cfg(not(feature = "okfgraph-library"))]
        let _ = &library;
        let status = manager.start().await?;
        println!("CALMMD_MCP_URL={}", status.url.as_deref().unwrap_or(""));
        println!("CALMMD_MCP_TOKEN={}", status.token.as_deref().unwrap_or(""));
        std::future::pending::<()>().await;
        #[allow(unreachable_code)]
        Ok::<(), String>(())
    })
}
