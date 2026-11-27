//! Startup selection and the bundled starter notes.

use crate::services::Services;
use calmmd_core::{
    core::{dto::WorkspaceSnapshotDto, paths::is_within, session::SESSION_KEY},
    fsops::describe,
    kv, AppContext,
};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

const KEY: &str = "gpui/startup-folder";
const LIBRARY_STARTUP: &str = "@okfgraph-library";

pub enum Prompt {
    FirstRun,
    #[cfg(feature = "okfgraph-library")]
    Library,
    Unavailable(PathBuf, String),
    Error(String),
}

pub fn preference(context: &AppContext) -> Result<Option<String>, String> {
    kv::read(context, KEY)
}

pub fn set_preference(context: &AppContext, folder: Option<&Path>) -> Result<(), String> {
    // An empty value records Skip or Clear. An absent key still offers first-run setup.
    let value = match folder {
        Some(folder) => folder
            .to_str()
            .ok_or("The folder path is not valid Unicode.")?,
        None => "",
    };
    kv::write(context, KEY, value)
}

#[cfg(feature = "okfgraph-library")]
pub fn set_library_preference(context: &AppContext) -> Result<(), String> {
    kv::write(context, KEY, LIBRARY_STARTUP)
}

pub fn library_preferred(context: &AppContext) -> bool {
    preference(context).ok().flatten().as_deref() == Some(LIBRARY_STARTUP)
}

pub fn suggested_folder() -> Option<PathBuf> {
    dirs::document_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join("Documents")))
        .map(|documents| documents.join("CalmMD"))
}

pub fn available_folder(path: &Path) -> Result<PathBuf, String> {
    let absolute = std::path::absolute(path).map_err(|error| describe(&error))?;
    fs::read_dir(&absolute).map_err(|error| describe(&error))?;
    Ok(absolute)
}

fn set_workspace(
    services: &Services,
    root: Option<String>,
    active: Option<String>,
) -> Result<(), String> {
    services.workspace.sync(
        "main",
        WorkspaceSnapshotDto {
            root,
            documents: Vec::new(),
            active_document: active,
        },
    )
}

pub fn prepare(
    services: &Services,
    explicit_root: Option<&Path>,
    has_launch_paths: bool,
) -> Result<Option<Prompt>, String> {
    if let Some(root) = explicit_root {
        let root =
            available_folder(root).map_err(|error| format!("{}\n{error}", root.display()))?;
        set_workspace(services, Some(root.to_string_lossy().into_owned()), None)?;
        return Ok(None);
    }
    if has_launch_paths {
        return Ok(None);
    }

    // An existing session takes precedence over the startup fallback.
    if let Some(session) = services.session.session(SESSION_KEY).ok().flatten() {
        let mut roots = session
            .root
            .iter()
            .chain(session.extra_roots.iter())
            .filter(|root| available_folder(Path::new(root)).is_ok())
            .cloned()
            .collect::<Vec<_>>();
        roots.dedup();
        let root = roots.first().cloned();
        let active = session
            .tabs
            .get(session.active)
            .and_then(|tab| tab.path.clone())
            .filter(|path| {
                Path::new(path).is_file()
                    && crate::ui::viewer::Format::of(path).is_none()
                    && roots.iter().any(|root| is_within(path, root))
            });
        let has_viewer_tab = session.tabs.iter().filter_map(|tab| tab.path.as_deref()).any(|path| {
            crate::ui::viewer::Format::of(path).is_some() && Path::new(path).is_file()
        });
        let has_library_note = {
            #[cfg(feature = "okfgraph-library")]
            {
                let references: Vec<_> = session
                    .tabs
                    .iter()
                    .filter_map(|tab| tab.document_ref.as_ref())
                    .filter_map(|reference| match reference {
                        calmmd_core::core::document_ref::DocumentRef::Library {
                            library_id,
                            note_id,
                        } => Some((library_id, note_id)),
                        calmmd_core::core::document_ref::DocumentRef::File { .. } => None,
                    })
                    .collect();
                if references.is_empty() {
                    false
                } else if let Ok(library) = services.library() {
                    references.into_iter().any(|(library_id, note_id)| {
                        library.id() == library_id && library.note(note_id).is_ok()
                    })
                } else {
                    false
                }
            }
            #[cfg(not(feature = "okfgraph-library"))]
            {
                false
            }
        };
        if let Some(root) = root.clone() {
            set_workspace(services, Some(root), active)?;
            services.workspace.set_roots("main", roots)?;
            return Ok(None);
        }
        if has_library_note || has_viewer_tab {
            set_workspace(services, None, None)?;
            return Ok(None);
        }
    }

    match preference(&services.context)? {
        None => Ok(Some(Prompt::FirstRun)),
        Some(value) if value == LIBRARY_STARTUP => {
            #[cfg(feature = "okfgraph-library")]
            {
                services.library()?;
                Ok(Some(Prompt::Library))
            }
            #[cfg(not(feature = "okfgraph-library"))]
            {
                Ok(Some(Prompt::Error(
                    "This startup setting requires the OKFGraph library feature.".into(),
                )))
            }
        }
        Some(value) if value.is_empty() => Ok(None),
        Some(value) => {
            let path = PathBuf::from(value);
            match available_folder(&path) {
                Ok(root) => {
                    set_workspace(services, Some(root.to_string_lossy().into_owned()), None)?;
                    Ok(None)
                }
                Err(error) => Ok(Some(Prompt::Unavailable(path, error))),
            }
        }
    }
}

macro_rules! samples {
    ($($path:literal),+ $(,)?) => {
        &[$(($path, include_bytes!(concat!("../../../docs/samples/workspace/", $path)))),+]
    };
}

const SAMPLES: &[(&str, &[u8])] = samples![
    "00-Start-Here.md",
    "01-Writing/Trail-Memo.md",
    "01-Writing/Packing-and-Prep.md",
    "01-Writing/Editorial-Notes.md",
    "02-Planning/Route-Options.md",
    "02-Planning/Weekend-Agenda.md",
    "02-Planning/Diagrams/Route-Decision.md",
    "02-Planning/Diagrams/Check-In-Sequence.md",
    "03-Technical/Distance-and-Pace.md",
    "03-Technical/Code/Pace-Calculator.md",
    "03-Technical/Code/Route-Data.md",
    "04-Field-Notes/Field-Report.md",
    "04-Field-Notes/Archive/Bridge-Follow-Up.md",
    "04-Field-Notes/Locales/Wanderprotokoll.md",
    "04-Field-Notes/Inbox/Quick-Capture.md",
];

pub fn copy_samples(root: &Path) -> io::Result<PathBuf> {
    let mut destination = root.join("Trail Workshop");
    let mut suffix = 2;
    while let Err(error) = fs::create_dir(&destination) {
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error);
        }
        destination = root.join(format!("Trail Workshop {suffix}"));
        suffix += 1;
    }

    let mut created_files = Vec::new();
    let result = (|| {
        for (relative, bytes) in SAMPLES {
            let file = destination.join(relative);
            if let Some(parent) = file.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut output = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&file)?;
            created_files.push(file);
            output.write_all(bytes)?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        // Clean up only the files we opened and empty directories in the new sample tree.
        for path in created_files {
            let _ = fs::remove_file(path);
        }
        for (relative, _) in SAMPLES {
            let path = Path::new(relative);
            for parent in path.ancestors().skip(1) {
                let _ = fs::remove_dir(destination.join(parent));
            }
        }
        return Err(error);
    }
    Ok(destination)
}

#[cfg(test)]
mod tests {
    use super::*;
    use calmmd_core::core::session::{SessionDto, SessionTabDto};
    use serde_json::{json, Value};

    fn status(services: &Services) -> Value {
        services
            .workspace
            .status("main", "main", json!([]))
            .unwrap()
    }

    #[test]
    fn startup_folder_is_used_only_without_an_explicit_launch_or_restored_session() {
        let data = tempfile::tempdir().unwrap();
        let fallback = tempfile::tempdir().unwrap();
        let restored = tempfile::tempdir().unwrap();
        let extra = tempfile::tempdir().unwrap();
        let explicit = tempfile::tempdir().unwrap();
        let services = Services::new(data.path().to_owned());
        set_preference(&services.context, Some(fallback.path())).unwrap();

        assert!(prepare(&services, None, false).unwrap().is_none());
        assert_eq!(status(&services)["root"], fallback.path().to_str().unwrap());
        assert!(status(&services)["activeDocument"].is_null());

        let note = extra.path().join("Open.md");
        fs::write(&note, "# Open").unwrap();
        services
            .session
            .set_session(
                SESSION_KEY,
                &SessionDto {
                    root: Some(restored.path().to_string_lossy().into_owned()),
                    extra_roots: vec![extra.path().to_string_lossy().into_owned()],
                    tabs: vec![SessionTabDto {
                        path: Some(note.to_string_lossy().into_owned()),
                        document_ref: None,
                        draft_id: None,
                        cursor: 0,
                        top_line: 0,
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(prepare(&services, None, false).unwrap().is_none());
        let restored_status = status(&services);
        assert_eq!(restored_status["root"], restored.path().to_str().unwrap());
        assert_eq!(restored_status["activeDocument"], note.to_str().unwrap());
        assert_eq!(restored_status["roots"][1], extra.path().to_str().unwrap());

        let services = Services::new(data.path().to_owned());
        assert!(prepare(&services, None, true).unwrap().is_none());
        assert!(status(&services)["root"].is_null());
        assert!(prepare(&services, Some(explicit.path()), true)
            .unwrap()
            .is_none());
        assert_eq!(status(&services)["root"], explicit.path().to_str().unwrap());
        assert_eq!(
            preference(&services.context).unwrap().as_deref(),
            fallback.path().to_str()
        );
    }

    #[test]
    fn missing_preference_prompts_and_skip_is_persistent() {
        let data = tempfile::tempdir().unwrap();
        let services = Services::new(data.path().to_owned());
        assert!(matches!(
            prepare(&services, None, false).unwrap(),
            Some(Prompt::FirstRun)
        ));
        set_preference(&services.context, None).unwrap();
        assert!(prepare(&services, None, false).unwrap().is_none());

        let missing = data.path().join("missing");
        set_preference(&services.context, Some(&missing)).unwrap();
        assert!(matches!(prepare(&services, None, false).unwrap(),
            Some(Prompt::Unavailable(path, _)) if path == missing));
        assert!(!missing.exists());
        fs::create_dir(&missing).unwrap();
        assert!(prepare(&services, None, false).unwrap().is_none());
        assert_eq!(status(&services)["root"], missing.to_str().unwrap());
    }

    #[test]
    fn copy_keeps_existing_notes_and_creates_a_complete_separate_sample_set() {
        let root = tempfile::tempdir().unwrap();
        let existing = root.path().join("Trail Workshop");
        fs::create_dir(&existing).unwrap();
        let user_note = existing.join("00-Start-Here.md");
        fs::write(&user_note, "My notes").unwrap();

        let copied = copy_samples(root.path()).unwrap();
        assert_eq!(copied, root.path().join("Trail Workshop 2"));
        assert_eq!(fs::read_to_string(user_note).unwrap(), "My notes");
        assert_eq!(SAMPLES.len(), 15);
        for (relative, expected) in SAMPLES {
            assert_eq!(fs::read(copied.join(relative)).unwrap(), *expected);
        }
    }
}
