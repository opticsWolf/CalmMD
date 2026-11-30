//! CalmMD's database-first library adapter, implemented only with OKFGraph's
//! supported Rust operations. CalmMD metadata is stored as concept `extra`
//! fields; document bodies and graph indexing remain owned by OKFGraph.

use super::paths::{is_markdown_path, path_key, validate_name, with_markdown_ext};
use okfgraph::{error::Envelope, ops::Router, settings::Settings};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};
use uuid::Uuid;

const MAX_NOTE_BYTES: usize = 4 * 1024 * 1024;
const MAX_BACKUP_BYTES: u64 = 512 * 1024 * 1024;
const HISTORY_LIMIT: usize = 50;
const HISTORY_BUDGET_BYTES: usize = 16 * 1024 * 1024;
const EMBEDDING_MODEL: &str = embroider::EMBEDGEMMA2_MODEL;
const EMBEDDING_PRECISION: &str = "int8";
const EMBEDDING_DIMENSION: i64 = 512;
const ONNX_RUNTIME_MINOR: &str = "1.31.";
const CALMMD_FIELDS: &[&str] = &[
    "calmmd_virtual_path",
    "calmmd_revision",
    "calmmd_source_root",
    "calmmd_source_path",
    "calmmd_disk_hash",
    "calmmd_synced_revision",
    "calmmd_revisions",
    "calmmd_favorite",
];

/// Document sources supported by the pinned OKFGraph/Bobine converter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceFormat {
    Markdown,
    Text,
    Pdf,
    Word,
    Spreadsheet,
    Slides,
}

impl SourceFormat {
    pub fn of(path: &Path) -> Option<Self> {
        // Bobine 0.9.1 pipeline::SUPPORTED_EXTENSIONS and TEXT_EXTS.
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "txt" | "text" | "rst" => Some(Self::Text),
            "pdf" => Some(Self::Pdf),
            "docx" | "doc" => Some(Self::Word),
            "xlsx" | "xls" => Some(Self::Spreadsheet),
            "pptx" | "ppt" => Some(Self::Slides),
            _ if is_markdown_path(path.to_str()?) => Some(Self::Markdown),
            _ => None,
        }
    }

    fn needs_conversion(self) -> bool {
        !matches!(self, Self::Markdown | Self::Text)
    }
}

#[derive(Default)]
pub struct IngestReport {
    pub ingested: usize,
    pub unchanged: usize,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteHead {
    pub id: String,
    pub virtual_path: String,
    pub revision: i64,
    pub favorite: bool,
    pub source_root: String,
    pub source_path: String,
    disk_hash: String,
    synced_revision: i64,
}

impl NoteHead {
    pub fn has_original(&self) -> bool {
        !self.source_root.is_empty() && !self.source_path.is_empty()
    }

    pub fn original_path(&self) -> Result<PathBuf, String> {
        if !self.has_original() || !Path::new(&self.source_root).is_absolute() {
            return Err("This note has no valid original file link.".into());
        }
        let root = canonical_root(Path::new(&self.source_root))?;
        source_path(&root, &self.source_path)
            .map(|(path, _)| path)
            .map_err(error)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Note {
    pub head: NoteHead,
    pub markdown: String,
    /// Public OKFGraph concept fields, including CalmMD's custom `extra` data.
    pub metadata: Map<String, Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NoteRevision {
    pub revision: i64,
    pub markdown: String,
}

#[derive(Serialize, Deserialize)]
struct BackupFile {
    format_version: u32,
    source_library_id: String,
    payload: BackupPayload,
    sha256: String,
}

#[derive(Serialize, Deserialize)]
struct BackupPayload {
    notes: Vec<Note>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceStatus {
    LibraryOnly,
    DiskOnly,
    Matched,
    DiskChanged,
    LibraryChanged,
    Conflict,
    Missing,
    Unreadable,
    Unscanned,
}

#[derive(Clone, Debug)]
pub struct SourceEntry {
    pub relative_path: String,
    pub note_id: Option<String>,
    pub status: SourceStatus,
    pub error: Option<String>,
    fingerprint: Option<String>,
}

#[derive(Debug)]
pub struct SourceScan {
    pub root: PathBuf,
    pub entries: Vec<SourceEntry>,
    pub warnings: Vec<String>,
}

/// Progress for one missing OKFGraph embedding artifact being fetched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelFetchProgress {
    pub file: String,
    pub file_index: usize,
    pub file_count: usize,
    pub bytes_completed: u64,
    pub total_bytes: u64,
}

impl SourceScan {
    pub fn update_note_status(&mut self, note: &NoteHead) {
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.note_id.as_ref() == Some(&note.id))
        {
            if let Some(hash) = &entry.fingerprint {
                entry.status = observed_status(note, hash);
            }
        }
    }
}

pub struct Library {
    changes: tokio::sync::watch::Sender<()>,
    router: Mutex<Router>,
    id: String,
    model_cache_dir: PathBuf,
}

impl Library {
    pub fn open(path: &Path) -> Result<Self, String> {
        configure_onnx_runtime()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(error)?;
        }
        let db_path = path
            .to_str()
            .ok_or("The library path is not valid Unicode.")?
            .to_owned();
        let model_cache_dir = resolve_model_cache_dir()?;
        fs::create_dir_all(&model_cache_dir).map_err(error)?;
        let mut settings = Settings::default();
        settings.db_path = db_path;
        settings.embedding_dim = EMBEDDING_DIMENSION;
        settings.model_id = EMBEDDING_MODEL.to_owned();
        settings.precision = EMBEDDING_PRECISION.to_owned();
        settings.cache_dir = Some(model_cache_dir.to_string_lossy().into_owned());
        let router = Router::open(&settings).map_err(error)?;
        let id = fingerprint(
            &std::path::absolute(path)
                .unwrap_or_else(|_| path.to_path_buf())
                .to_string_lossy(),
        );
        Ok(Self {
            changes: tokio::sync::watch::channel(()).0,
            router: Mutex::new(router),
            id,
            model_cache_dir,
        })
    }

    /// Check OKFGraph's resolved embedding artifact against the shared Hub
    /// cache and fetch missing model files with per-file progress.
    pub fn prepare_embedding_model(
        &self,
        on_progress: impl Fn(ModelFetchProgress) + Send + Sync + 'static,
    ) -> Result<(), String> {
        let precision = embroider::Precision::parse(EMBEDDING_PRECISION).map_err(error)?;
        let report = embroider::cache_info(
            EMBEDDING_MODEL,
            None,
            Some(self.model_cache_dir.clone()),
            precision,
        )
        .map_err(|err| format!("Could not inspect the OKFGraph model cache: {err}"))?;
        let missing: Vec<String> = report
            .files
            .iter()
            .filter_map(|(name, path)| path.is_none().then_some(name.clone()))
            .collect();
        if missing.is_empty() {
            return Ok(());
        }

        let artifact = embroider::artifact_for(EMBEDDING_MODEL, precision);
        let (owner, name) = embroider::parse_owner_name(&report.repo).map_err(error)?;
        let client = hf_hub::HFClientBuilder::new()
            .cache_dir(self.model_cache_dir.clone())
            .build_sync()
            .map_err(|err| format!("Could not start the Hugging Face model download: {err}"))?;
        let repo = client.model(owner, name);
        let on_progress: Arc<dyn Fn(ModelFetchProgress) + Send + Sync> = Arc::new(on_progress);
        let file_count = missing.len();

        for (offset, file) in missing.into_iter().enumerate() {
            on_progress(ModelFetchProgress {
                file: file.clone(),
                file_index: offset + 1,
                file_count,
                bytes_completed: 0,
                total_bytes: 0,
            });
            let progress = ModelDownloadReporter {
                callback: on_progress.clone(),
                file: file.clone(),
                file_index: offset + 1,
                file_count,
                total_bytes: Mutex::new(0),
            };
            repo.download_file()
                .filename(file.clone())
                .maybe_revision(artifact.revision.clone())
                .progress(hf_hub::progress::Progress::new(progress))
                .send()
                .map_err(|err| {
                    format!(
                        "Could not fetch OKFGraph model file '{file}' from '{}': {err}",
                        report.repo
                    )
                })?;
        }
        Ok(())
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// Runs one OKFGraph operation through this handle's router and returns the
    /// canonical `{ok, op, data, warnings, error}` envelope as pretty JSON.
    ///
    /// Every call takes the same lock as CalmMD's own writes, so an MCP client
    /// cannot interleave with autosave, a backup restore or a source import.
    /// A failed operation still returns an envelope, matching OKFGraph's own
    /// server: the shape is the same whether the op succeeded or not.
    pub fn call_op(&self, op: &str, params: Map<String, Value>) -> Result<String, String> {
        let call = self.with_router(|router| Ok(router.call(op, &params)))?;
        let envelope = match call {
            Ok(data) => Envelope::success(op, data),
            Err(failure) => Envelope::failure(op, &failure),
        };
        envelope.to_json_pretty().map_err(error)
    }

    fn with_router<T>(&self, run: impl FnOnce(&Router) -> Result<T, String>) -> Result<T, String> {
        let router = self
            .router
            .lock()
            .map_err(|_| "The library is unavailable.")?;
        run(&router)
    }

    pub fn subscribe_changes(&self) -> tokio::sync::watch::Receiver<()> {
        self.changes.subscribe()
    }

    fn with_write_router<T>(
        &self,
        run: impl FnOnce(&Router) -> Result<T, String>,
    ) -> Result<T, String> {
        let result = self.with_router(run);
        // A batch restore can commit earlier notes before a later note fails.
        self.changes.send_replace(());
        result
    }

    pub fn notes(&self) -> Result<Vec<NoteHead>, String> {
        self.with_router(|router| {
            let mut notes = router
                .store()
                .export_concepts()
                .map_err(error)?
                .iter()
                .map(note_head)
                .collect::<Result<Vec<_>, _>>()?;
            notes.sort_by(|left, right| {
                path_key(&left.virtual_path)
                    .cmp(&path_key(&right.virtual_path))
                    .then_with(|| left.id.cmp(&right.id))
            });
            Ok(notes)
        })
    }

    pub fn note(&self, id: &str) -> Result<Note, String> {
        self.with_router(|router| read_note(router, id))
    }

    pub fn revisions(&self, id: &str) -> Result<Vec<NoteRevision>, String> {
        let note = self.note(id)?;
        Ok(read_revisions(&note))
    }

    /// Export through OKFGraph's public concept inventory; no live database
    /// files or private schema are inspected.
    pub fn backup_bytes(&self) -> Result<Vec<u8>, String> {
        let notes = self.with_router(|router| {
            router
                .store()
                .export_concepts()
                .map_err(error)?
                .iter()
                .map(|value| read_note(router, &note_head(value)?.id))
                .collect::<Result<Vec<_>, _>>()
        })?;
        let payload = BackupPayload { notes };
        let payload_bytes = serde_json::to_vec(&payload).map_err(error)?;
        let archive = BackupFile {
            format_version: 1,
            source_library_id: self.id.clone(),
            sha256: format!("{:x}", Sha256::digest(&payload_bytes)),
            payload,
        };
        let bytes = serde_json::to_vec_pretty(&archive).map_err(error)?;
        if bytes.len() as u64 > MAX_BACKUP_BYTES {
            return Err("The library backup exceeds the 512 MiB limit.".into());
        }
        Ok(bytes)
    }

    pub fn backup_to(&self, destination: &Path) -> Result<(), String> {
        if destination.exists() {
            return Err("The backup destination already exists.".into());
        }
        let bytes = self.backup_bytes()?;
        let parent = destination
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let name = destination
            .file_name()
            .ok_or("Choose a filename for the backup.")?;
        let temp = parent.join(format!(
            ".{}.{}.tmp",
            name.to_string_lossy(),
            Uuid::new_v4()
        ));
        let result = (|| -> Result<(), String> {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)
                .map_err(error)?;
            file.write_all(&bytes).map_err(error)?;
            file.sync_all().map_err(error)?;
            if destination.exists() {
                return Err("The backup destination already exists.".into());
            }
            fs::rename(&temp, destination).map_err(error)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }

    /// Restores archived notes by calling OKFGraph's public `ingest` operation.
    /// Matching IDs are updated; notes absent from the archive are retained.
    pub fn restore_backup(&self, source: &Path) -> Result<(), String> {
        let file = fs::File::open(source).map_err(error)?;
        let mut bytes = Vec::new();
        file.take(MAX_BACKUP_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(error)?;
        self.restore_backup_bytes(&bytes)
    }

    pub fn restore_backup_bytes(&self, bytes: &[u8]) -> Result<(), String> {
        self.prepare_embedding_model(|_| {})?;
        if bytes.len() as u64 > MAX_BACKUP_BYTES {
            return Err("The selected backup exceeds the 512 MiB limit.".into());
        }
        let archive: BackupFile = serde_json::from_slice(bytes).map_err(error)?;
        if archive.format_version != 1 || archive.source_library_id.is_empty() {
            return Err("Unsupported CalmMD library backup format.".into());
        }
        let payload_bytes = serde_json::to_vec(&archive.payload).map_err(error)?;
        if format!("{:x}", Sha256::digest(&payload_bytes)) != archive.sha256 {
            return Err("The library backup checksum does not match.".into());
        }
        validate_backup(&archive.payload)?;
        self.with_write_router(|router| {
            for note in &archive.payload.notes {
                ingest_markdown(router, &note.head.id, &note.metadata, &note.markdown)?;
            }
            Ok(())
        })
    }

    pub fn restore_revision(
        &self,
        id: &str,
        expected_current: i64,
        target_revision: i64,
    ) -> Result<NoteHead, String> {
        let current = self.note(id)?;
        if current.head.revision != expected_current {
            return Err(
                "This note changed in the library. Reload it before restoring a revision.".into(),
            );
        }
        if current.head.revision == target_revision {
            return Ok(current.head);
        }
        let revision = read_revisions(&current)
            .into_iter()
            .find(|revision| revision.revision == target_revision)
            .ok_or("The selected library revision is unavailable.")?;
        self.save(id, expected_current, &revision.markdown)
    }

    pub fn create_note(&self, name: &str) -> Result<NoteHead, String> {
        self.create_note_in("Inbox", name, "")
    }

    pub fn create_note_in(
        &self,
        folder: &str,
        name: &str,
        markdown: &str,
    ) -> Result<NoteHead, String> {
        let virtual_path = virtual_note_path(folder, name)?;
        if markdown.len() > MAX_NOTE_BYTES {
            return Err("The note exceeds the 4 MiB library limit.".into());
        }
        self.prepare_embedding_model(|_| {})?;
        self.with_write_router(|router| {
            let heads = available_path(router, &virtual_path, None)?;
            let id = if heads.iter().any(|head| head.id == virtual_path) {
                uuid::Uuid::new_v4().to_string()
            } else {
                virtual_path.clone()
            };
            let mut metadata = Map::new();
            metadata.insert(
                "title".into(),
                Value::String(name.trim_end_matches(".md").to_owned()),
            );
            metadata.insert("type".into(), Value::String("note".into()));
            metadata.insert("tags".into(), Value::Array(Vec::new()));
            metadata.insert(
                "calmmd_virtual_path".into(),
                Value::String(virtual_path.clone()),
            );
            metadata.insert("calmmd_revision".into(), Value::from(1));
            metadata.insert("calmmd_source_root".into(), Value::String(String::new()));
            metadata.insert("calmmd_source_path".into(), Value::String(String::new()));
            metadata.insert("calmmd_disk_hash".into(), Value::String(String::new()));
            metadata.insert("calmmd_synced_revision".into(), Value::from(0));
            metadata.insert("calmmd_favorite".into(), Value::Bool(false));
            metadata.insert(
                "calmmd_revisions".into(),
                serde_json::to_value(vec![NoteRevision {
                    revision: 1,
                    markdown: markdown.into(),
                }])
                .map_err(error)?,
            );
            ingest_markdown(router, &id, &metadata, markdown)?;
            let value = router.get_by_id(&id).map_err(error)?;
            note_head(&value)
        })
    }

    pub fn relocate_note(&self, id: &str, folder: &str, name: &str) -> Result<NoteHead, String> {
        let path = virtual_note_path(folder, name)?;
        self.with_write_router(|router| {
            available_path(router, &path, Some(id))?;
            read_note(router, id)?;
            let mut params = Map::new();
            params.insert("concept_id".into(), Value::String(id.into()));
            params.insert("extra".into(), json!({"calmmd_virtual_path": path}));
            router.call("update", &params).map_err(error)?;
            note_head(&router.get_by_id(id).map_err(error)?)
        })
    }

    pub fn delete_note(&self, id: &str, expected_revision: i64) -> Result<(), String> {
        self.with_write_router(|router| {
            if read_note(router, id)?.head.revision != expected_revision {
                return Err("This note changed. Reopen the menu before deleting it.".into());
            }
            let mut params = Map::new();
            params.insert("concept_id".into(), Value::String(id.into()));
            params.insert("remove_file".into(), Value::Bool(false));
            router.call("delete", &params).map_err(error)?;
            Ok(())
        })
    }

    pub fn save(
        &self,
        id: &str,
        expected_revision: i64,
        markdown: &str,
    ) -> Result<NoteHead, String> {
        self.prepare_embedding_model(|_| {})?;
        if markdown.len() > MAX_NOTE_BYTES {
            return Err("The note exceeds the 4 MiB library limit.".into());
        }
        self.with_write_router(|router| {
            let current = read_note(router, id)?;
            if current.head.revision != expected_revision {
                return Err(
                    "This note changed in the library. Copy your edits before reopening it.".into(),
                );
            }
            if current.markdown == markdown {
                return Ok(current.head);
            }
            let next_revision = current.head.revision + 1;
            let mut revisions = read_revisions(&current);
            revisions.push(NoteRevision {
                revision: next_revision,
                markdown: markdown.into(),
            });
            trim_revisions(&mut revisions);
            let mut metadata = current.metadata;
            set_calmd_metadata(
                &mut metadata,
                &current.head,
                next_revision,
                current.head.synced_revision,
                &current.head.disk_hash,
                revisions,
            )?;
            ingest_markdown(router, id, &metadata, markdown)?;
            note_head(&router.get_by_id(id).map_err(error)?)
        })
    }

    pub fn set_favorite(&self, id: &str, favorite: bool) -> Result<NoteHead, String> {
        self.with_write_router(|router| {
            let _current = read_note(router, id)?;
            let mut params = Map::new();
            params.insert("concept_id".into(), Value::String(id.into()));
            params.insert("extra".into(), json!({"calmmd_favorite": favorite}));
            router.call("update", &params).map_err(error)?;
            note_head(&router.get_by_id(id).map_err(error)?)
        })
    }

    pub fn scan(&self, root: &Path) -> Result<SourceScan, String> {
        self.scan_selection(root, root)
    }

    pub fn scan_selection(&self, root: &Path, selected: &Path) -> Result<SourceScan, String> {
        let root = canonical_root(root)?;
        let info = fs::symlink_metadata(selected).map_err(error)?;
        let selected = fs::canonicalize(selected).map_err(error)?;
        if info.file_type().is_symlink() || !selected.starts_with(&root) {
            return Err(
                "The selected source is outside the registered folder or is a link.".into(),
            );
        }
        let relative = |path: &Path| -> Result<String, String> {
            let path = path.strip_prefix(&root).map_err(error)?;
            Ok(path
                .to_str()
                .ok_or("The source path is not valid Unicode.")?
                .replace('\\', "/"))
        };
        let scope = relative(&selected)?;
        let key = root
            .to_str()
            .ok_or("The source path is not valid Unicode.")?;
        let mut mapped: HashMap<String, NoteHead> = self
            .notes()?
            .into_iter()
            .filter(|head| {
                if head.source_root != key {
                    return false;
                }
                let path = Path::new(&head.source_path);
                scope.is_empty()
                    || path == Path::new(&scope)
                    || (info.is_dir() && path.starts_with(Path::new(&scope)))
            })
            .map(|head| (source_key(&head.source_path), head))
            .collect();
        let mut found = BTreeMap::new();
        let mut warnings = Vec::new();
        if info.is_file() {
            if SourceFormat::of(&selected).is_none() {
                return Err("This file type is not supported for ingestion.".into());
            }
            let result = source_fingerprint(&root, &scope);
            let note = mapped.remove(&source_key(&scope));
            found.insert(scope.clone(), source_entry(scope, note.as_ref(), result));
            return Ok(SourceScan {
                root,
                entries: found.into_values().collect(),
                warnings,
            });
        }
        let mut stack = vec![selected];
        while let Some(dir) = stack.pop() {
            let children = match fs::read_dir(&dir) {
                Ok(children) => children,
                Err(err) => {
                    warnings.push(format!("{}: {err}", dir.display()));
                    continue;
                }
            };
            for child in children {
                let item = (|| -> Result<(), String> {
                    let child = child.map_err(error)?;
                    let kind = child.file_type().map_err(error)?;
                    let path = child.path();
                    let Some(name) = child.file_name().to_str().map(str::to_owned) else {
                        return Ok(());
                    };
                    if name.starts_with('.')
                        || kind.is_symlink()
                        || crate::tree::is_ignored_directory(&name)
                    {
                        return Ok(());
                    }
                    if kind.is_dir() {
                        let resolved = fs::canonicalize(&path).map_err(error)?;
                        if resolved == path && resolved.starts_with(&root) {
                            stack.push(path);
                        }
                    } else if kind.is_file() && SourceFormat::of(&path).is_some() {
                        let relative_path = relative(&path)?;
                        let note = mapped.remove(&source_key(&relative_path));
                        let result = source_fingerprint(&root, &relative_path);
                        found.insert(
                            relative_path.clone(),
                            source_entry(relative_path, note.as_ref(), result),
                        );
                    }
                    Ok(())
                })();
                if let Err(err) = item {
                    warnings.push(err);
                }
            }
        }
        for (_, note) in mapped {
            let result = source_fingerprint(&root, &note.source_path);
            found.insert(
                note.source_path.clone(),
                source_entry(note.source_path.clone(), Some(&note), result),
            );
        }
        Ok(SourceScan {
            root,
            entries: found.into_values().collect(),
            warnings,
        })
    }

    pub fn ingest_selection(
        &self,
        root: &Path,
        selected: &Path,
        model_progress: impl Fn(ModelFetchProgress) + Send + Sync + 'static,
    ) -> Result<IngestReport, String> {
        let scan = self.scan_selection(root, selected)?;
        let mut report = IngestReport {
            errors: scan.warnings,
            ..Default::default()
        };
        if scan.entries.iter().any(|entry| {
            matches!(
                entry.status,
                SourceStatus::DiskOnly | SourceStatus::DiskChanged
            )
        }) {
            self.prepare_embedding_model(model_progress)?;
        }
        for entry in scan.entries {
            match entry.status {
                SourceStatus::DiskOnly | SourceStatus::DiskChanged => {
                    match self.import_prepared(&scan.root, &entry) {
                        Ok(_) => report.ingested += 1,
                        Err(error) => report
                            .errors
                            .push(format!("{}: {error}", entry.relative_path)),
                    }
                }
                SourceStatus::Matched | SourceStatus::LibraryChanged => report.unchanged += 1,
                SourceStatus::Conflict => report.errors.push(format!(
                    "{}: Both copies changed. The library note was kept.",
                    entry.relative_path
                )),
                _ => report.errors.push(format!(
                    "{}: {}",
                    entry.relative_path,
                    entry.error.as_deref().unwrap_or("Source unavailable.")
                )),
            }
        }
        Ok(report)
    }

    /// Recheck only an existing mapping. A missing source or a conflict is a
    /// status to display, never a request to delete or replace the note.
    pub fn update_linked_source(&self, note: &NoteHead) -> Result<SourceStatus, String> {
        let root = Path::new(&note.source_root);
        let entry = source_entry(
            note.source_path.clone(),
            Some(note),
            source_fingerprint(root, &note.source_path),
        );
        if entry.status == SourceStatus::DiskChanged {
            self.import(root, &entry)?;
            return Ok(SourceStatus::Matched);
        }
        Ok(entry.status)
    }

    pub fn import(&self, root: &Path, entry: &SourceEntry) -> Result<NoteHead, String> {
        self.prepare_embedding_model(|_| {})?;
        self.import_prepared(root, entry)
    }

    fn import_prepared(&self, root: &Path, entry: &SourceEntry) -> Result<NoteHead, String> {
        let root = canonical_root(root)?;
        let root_key = root
            .to_str()
            .ok_or("The source path is not valid Unicode.")?
            .to_owned();
        let (source, format) = source_path(&root, &entry.relative_path).map_err(error)?;
        let hash = source_fingerprint(&root, &entry.relative_path).map_err(error)?;
        if entry.fingerprint.as_ref() != Some(&hash) {
            return Err(
                "The source file changed after the scan. Scan again before importing.".into(),
            );
        }
        // Conversion can be slow. Only hold the graph lock while obtaining
        // settings and committing the new note, never while converting a file.
        let stage = tempfile::tempdir().map_err(error)?;
        let markdown_path = if format.needs_conversion() {
            let settings = self.with_router(|router| Ok(router.settings().clone()))?;
            let plugin = okfgraph::pdf::Plugin::load(&settings).map_err(|error| {
                format!("{error}. Configure the Bobine add-on (OKFGRAPH_PDF_PLUGIN).")
            })?;
            let output = plugin
                .convert(
                    &source,
                    stage.path(),
                    &okfgraph::pdf::config_with(&settings, "auto", false),
                )
                .map_err(error)?;
            let markdown_path = fs::canonicalize(output.md_path).map_err(error)?;
            if !markdown_path.starts_with(fs::canonicalize(stage.path()).map_err(error)?) {
                return Err("The converter returned a document outside its staging folder.".into());
            }
            markdown_path
        } else {
            let name = source.file_name().ok_or("The source file has no name.")?;
            let markdown_path = stage.path().join(name);
            let markdown = read_text(&source).map_err(error)?;
            if fingerprint(&markdown) != hash {
                return Err("The source changed during ingestion. Try again.".into());
            }
            fs::write(&markdown_path, markdown).map_err(error)?;
            markdown_path
        };
        let markdown = read_text(&markdown_path).map_err(error)?;
        if format.needs_conversion()
            && source_fingerprint(&root, &entry.relative_path).map_err(error)? != hash
        {
            return Err("The source changed during ingestion. Try again.".into());
        }

        self.with_write_router(|router| {
            let existing = router.store().export_concepts().map_err(error)?
                .iter().map(note_from_value).collect::<Result<Vec<_>, _>>()?;
            let current = existing.iter().find(|note| note.head.source_root == root_key && source_key(&note.head.source_path) == source_key(&entry.relative_path)).cloned();
            if entry.note_id.is_some() && current.as_ref().map(|note| &note.head.id) != entry.note_id.as_ref() {
                return Err("The source mapping changed after the scan.".into());
            }
            if let Some(current) = &current {
                if current.head.disk_hash == hash { return Ok(current.head.clone()); }
                if current.head.revision != current.head.synced_revision {
                    return Err("Both copies changed. The library note and source file have been preserved.".into());
                }
            }
            let path = if format == SourceFormat::Markdown {
                entry.relative_path.clone()
            } else {
                format!("{}.md", entry.relative_path)
            };
            let base = format!("Imports/{}/{path}", source_alias(&root));
            let (id, virtual_path) = if let Some(note) = &current {
                (note.head.id.clone(), note.head.virtual_path.clone())
            } else {
                let mut name = base.clone();
                let mut suffix = 2;
                while existing.iter().any(|note| note.head.id == name || source_key(&note.head.virtual_path) == source_key(&name)) {
                    let stem = base.strip_suffix(".md").unwrap_or(&base);
                    name = format!("{stem} ({suffix}).md");
                    suffix += 1;
                }
                (name.clone(), name)
            };
            let revision = current.as_ref().map_or(1, |note| note.head.revision + 1);
            let mut metadata = current.as_ref().map(|note| note.metadata.clone()).unwrap_or_default();
            let mut revisions = current.as_ref().map(read_revisions).unwrap_or_default();
            revisions.push(NoteRevision { revision, markdown: source_body(&markdown) });
            trim_revisions(&mut revisions);
            let mut custom = Map::new();
            custom.insert("calmmd_virtual_path".into(), Value::String(virtual_path));
            custom.insert("calmmd_revision".into(), Value::from(revision));
            custom.insert("calmmd_source_root".into(), Value::String(root_key.clone()));
            custom.insert("calmmd_source_path".into(), Value::String(entry.relative_path.clone()));
            custom.insert("calmmd_disk_hash".into(), Value::String(hash));
            custom.insert("calmmd_synced_revision".into(), Value::from(revision));
            custom.insert("calmmd_favorite".into(), metadata.get("calmmd_favorite").cloned().unwrap_or(Value::Bool(false)));
            custom.insert("calmmd_revisions".into(), serde_json::to_value(revisions).map_err(error)?);
            for (key, value) in custom { metadata.insert(key, value); }
            if format == SourceFormat::Text {
                let title = source.file_stem().and_then(|stem| stem.to_str()).unwrap_or("Imported text");
                metadata.entry("title").or_insert_with(|| Value::String(title.to_owned()));
                ingest_markdown(router, &id, &metadata, &markdown)?;
            } else {
                ingest_source(router, &markdown_path, &id, &metadata)?;
            }
            note_head(&router.get_by_id(&id).map_err(error)?)
        })
    }
}

/// Pin Embroider's dynamic ONNX loader to the 1.31 runtime shipped with CalmMD,
/// or to a matching runtime installed in the configured OKFGraph Python venv.
/// This must happen before OKFGraph opens a session or probes execution providers.
fn configure_onnx_runtime() -> Result<(), String> {
    static CONFIGURED: OnceLock<Result<(), String>> = OnceLock::new();
    CONFIGURED.get_or_init(configure_onnx_runtime_once).clone()
}

fn configure_onnx_runtime_once() -> Result<(), String> {
    let (dylib, version, site_packages) = resolve_onnx_runtime()?;
    let mut dll_dirs = vec![dylib
        .parent()
        .ok_or("The ONNX Runtime library has no parent directory.")?
        .to_string_lossy()
        .into_owned()];
    if let Some(site_packages) = &site_packages {
        dll_dirs.extend(nvidia_dll_dirs(site_packages));
    }
    dll_dirs.sort();
    dll_dirs.dedup();

    let report = embroider::diag::configure_runtime(Some(&dylib.to_string_lossy()), &dll_dirs)
        .map_err(|error| format!("Could not configure ONNX Runtime {version}: {error}"))?;
    if report["ort_dylib_exists"] != true {
        return Err(format!(
            "Embroider did not confirm the selected ONNX Runtime library exists: {}",
            dylib.display()
        ));
    }
    eprintln!(
        "CalmMD selected ONNX Runtime {version} from {}",
        dylib.display()
    );
    Ok(())
}

fn resolve_onnx_runtime() -> Result<(PathBuf, String, Option<PathBuf>), String> {
    for variable in ["CALMMD_ORT_DYLIB_PATH", "ORT_DYLIB_PATH"] {
        if let Some(path) = std::env::var_os(variable).filter(|path| !path.is_empty()) {
            let path = PathBuf::from(path);
            let version = runtime_version_for_path(&path).ok_or_else(|| {
                format!(
                    "Could not verify ONNX Runtime 1.31 from {variable}={}",
                    path.display()
                )
            })?;
            if !version.starts_with(ONNX_RUNTIME_MINOR) {
                return Err(format!(
                    "CalmMD requires ONNX Runtime 1.31.x; {variable} points to version {version} at {}",
                    path.display()
                ));
            }
            let site_packages = site_packages_for_runtime(&path);
            return Ok((path, version, site_packages));
        }
    }

    if let Some(executable_dir) = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
    {
        let bundled = executable_dir.join(onnx_runtime_library_name());
        if bundled.is_file() {
            let version = read_runtime_version_marker(&executable_dir).ok_or_else(|| {
                format!(
                    "The bundled ONNX Runtime at {} is missing its 1.31 version marker.",
                    bundled.display()
                )
            })?;
            if !version.starts_with(ONNX_RUNTIME_MINOR) {
                return Err(format!(
                    "CalmMD requires ONNX Runtime 1.31.x; the bundled runtime reports {version}."
                ));
            }
            return Ok((bundled, version, None));
        }
    }

    for variable in ["CALMMD_OKFGRAPH_VENV", "VIRTUAL_ENV", "CONDA_PREFIX"] {
        let Some(prefix) = std::env::var_os(variable).filter(|prefix| !prefix.is_empty()) else {
            continue;
        };
        for site_packages in site_packages_dirs(&PathBuf::from(prefix)) {
            let Some(runtime) = embroider::diag::find_runtime_in(
                std::slice::from_ref(&site_packages),
                std::env::consts::OS,
            ) else {
                continue;
            };
            let Some(version) = runtime.version else {
                continue;
            };
            if !version.starts_with(ONNX_RUNTIME_MINOR) {
                return Err(format!(
                    "CalmMD requires ONNX Runtime 1.31.x; {} contains version {version}.",
                    site_packages.display()
                ));
            }
            if let Some(dylib) = runtime.dylib {
                return Ok((dylib, version, Some(site_packages)));
            }
        }
    }

    Err(format!(
        "CalmMD requires ONNX Runtime 1.31.x. Bundle {} beside the executable, set CALMMD_ORT_DYLIB_PATH to its library, or set CALMMD_OKFGRAPH_VENV to a Python environment containing onnxruntime 1.31.x.",
        onnx_runtime_library_name()
    ))
}

fn site_packages_dirs(prefix: &Path) -> Vec<PathBuf> {
    if prefix
        .file_name()
        .is_some_and(|name| name == "site-packages")
    {
        return vec![prefix.to_path_buf()];
    }
    let mut candidates = vec![
        prefix.join("Lib").join("site-packages"),
        prefix.join("lib").join("site-packages"),
    ];
    if let Ok(entries) = fs::read_dir(prefix.join("lib")) {
        candidates.extend(
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter_map(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("python"))
                        .then(|| path.join("site-packages"))
                }),
        );
    }
    candidates.retain(|path| path.is_dir());
    candidates
}

fn site_packages_for_runtime(dylib: &Path) -> Option<PathBuf> {
    for ancestor in dylib.ancestors() {
        if ancestor
            .file_name()
            .is_some_and(|name| name == "site-packages")
        {
            let found = embroider::diag::find_runtime_in(
                std::slice::from_ref(&ancestor.to_path_buf()),
                std::env::consts::OS,
            )?;
            if found.dylib.as_deref() == Some(dylib) {
                return Some(ancestor.to_path_buf());
            }
        }
    }
    None
}

fn runtime_version_for_path(dylib: &Path) -> Option<String> {
    let parent = dylib.parent()?;
    if let Some(version) = read_runtime_version_marker(parent) {
        return Some(version);
    }
    site_packages_for_runtime(dylib).and_then(|site_packages| {
        embroider::diag::find_runtime_in(std::slice::from_ref(&site_packages), std::env::consts::OS)
            .and_then(|runtime| runtime.version)
    })
}

fn read_runtime_version_marker(directory: &Path) -> Option<String> {
    fs::read_to_string(directory.join("onnxruntime.version"))
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn nvidia_dll_dirs(site_packages: &Path) -> Vec<String> {
    let mut directories = Vec::new();
    let mut pending = vec![site_packages.join("nvidia")];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        let mut contains_dll = false;
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("dll"))
            {
                contains_dll = true;
            }
        }
        if contains_dll {
            directories.push(directory.to_string_lossy().into_owned());
        }
    }
    directories
}

#[cfg(target_os = "windows")]
fn onnx_runtime_library_name() -> &'static str {
    "onnxruntime.dll"
}

#[cfg(target_os = "macos")]
fn onnx_runtime_library_name() -> &'static str {
    "libonnxruntime.dylib"
}

#[cfg(all(unix, not(target_os = "macos")))]
fn onnx_runtime_library_name() -> &'static str {
    "libonnxruntime.so"
}

fn read_note(router: &Router, id: &str) -> Result<Note, String> {
    let value = router.get_by_id(id).map_err(error)?;
    if value.is_null() {
        return Err("Library note not found.".into());
    }
    note_from_value(&value)
}

fn note_from_value(value: &Value) -> Result<Note, String> {
    let metadata = value
        .as_object()
        .cloned()
        .ok_or("Invalid OKFGraph concept record.")?;
    let head = note_head(value)?;
    let markdown = metadata
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    Ok(Note {
        head,
        markdown,
        metadata,
    })
}

// OKFGraph stores custom properties as strings, even for JSON scalars and arrays.
// Backups and revisions constructed inside CalmMD can also carry native JSON.
fn extra_field<T: serde::de::DeserializeOwned>(
    record: &Map<String, Value>,
    key: &str,
) -> Option<T> {
    let value = record.get(key)?;
    match value {
        Value::String(text) => serde_json::from_str(text).ok(),
        other => serde_json::from_value(other.clone()).ok(),
    }
}

fn note_head(value: &Value) -> Result<NoteHead, String> {
    let object = value
        .as_object()
        .ok_or("Invalid OKFGraph concept record.")?;
    let id = object
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or("OKFGraph concept has no ID.")?
        .to_owned();
    Ok(NoteHead {
        virtual_path: object
            .get("calmmd_virtual_path")
            .and_then(Value::as_str)
            .unwrap_or(&id)
            .to_owned(),
        revision: extra_field::<i64>(object, "calmmd_revision")
            .unwrap_or(1)
            .max(1),
        source_root: object
            .get("calmmd_source_root")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        source_path: object
            .get("calmmd_source_path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        disk_hash: object
            .get("calmmd_disk_hash")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        synced_revision: extra_field(object, "calmmd_synced_revision").unwrap_or(0),
        favorite: extra_field(object, "calmmd_favorite").unwrap_or(false),
        id,
    })
}

fn read_revisions(note: &Note) -> Vec<NoteRevision> {
    let mut revisions: Vec<NoteRevision> =
        extra_field(&note.metadata, "calmmd_revisions").unwrap_or_default();
    if !revisions
        .iter()
        .any(|item| item.revision == note.head.revision)
    {
        revisions.push(NoteRevision {
            revision: note.head.revision,
            markdown: note.markdown.clone(),
        });
    }
    revisions.sort_by_key(|revision| revision.revision);
    revisions
}

fn set_calmd_metadata(
    metadata: &mut Map<String, Value>,
    head: &NoteHead,
    revision: i64,
    synced_revision: i64,
    disk_hash: &str,
    revisions: Vec<NoteRevision>,
) -> Result<(), String> {
    metadata.insert(
        "calmmd_virtual_path".into(),
        Value::String(head.virtual_path.clone()),
    );
    metadata.insert("calmmd_revision".into(), Value::from(revision));
    metadata.insert(
        "calmmd_source_root".into(),
        Value::String(head.source_root.clone()),
    );
    metadata.insert(
        "calmmd_source_path".into(),
        Value::String(head.source_path.clone()),
    );
    metadata.insert("calmmd_disk_hash".into(), Value::String(disk_hash.into()));
    metadata.insert(
        "calmmd_synced_revision".into(),
        Value::from(synced_revision),
    );
    metadata.insert(
        "calmmd_revisions".into(),
        serde_json::to_value(revisions).map_err(error)?,
    );
    Ok(())
}

fn trim_revisions(revisions: &mut Vec<NoteRevision>) {
    while revisions.len() > HISTORY_LIMIT
        || revisions.iter().map(|r| r.markdown.len()).sum::<usize>() > HISTORY_BUDGET_BYTES
    {
        if revisions.len() <= 1 {
            break;
        }
        revisions.remove(0);
    }
}

fn ingest_markdown(
    router: &Router,
    id: &str,
    metadata: &Map<String, Value>,
    markdown: &str,
) -> Result<(), String> {
    if markdown.len() > MAX_NOTE_BYTES {
        return Err("The note exceeds the 4 MiB library limit.".into());
    }
    let temp_path =
        std::env::temp_dir().join(format!("calmmd-{}-{}.md", Uuid::new_v4(), Uuid::new_v4()));
    let result = (|| {
        fs::write(&temp_path, render_markdown(metadata, markdown)?).map_err(error)?;
        let mut params = Map::new();
        params.insert("kind".into(), Value::String("md".into()));
        params.insert(
            "md_path".into(),
            Value::String(temp_path.to_string_lossy().into_owned()),
        );
        params.insert("concept_id".into(), Value::String(id.into()));
        params.insert("rebuild".into(), Value::String("defer".into()));
        router.call("ingest", &params).map_err(error)?;
        Ok(())
    })();
    let _ = fs::remove_file(&temp_path);
    result
}

fn ingest_source(
    router: &Router,
    path: &Path,
    id: &str,
    metadata: &Map<String, Value>,
) -> Result<(), String> {
    let mut params = Map::new();
    params.insert("kind".into(), Value::String("md".into()));
    params.insert(
        "md_path".into(),
        Value::String(path.to_string_lossy().into_owned()),
    );
    params.insert("concept_id".into(), Value::String(id.into()));
    params.insert("rebuild".into(), Value::String("defer".into()));
    let mut extra = Map::new();
    for (key, value) in metadata {
        if CALMMD_FIELDS.contains(&key.as_str()) {
            extra.insert(key.clone(), value.clone());
        }
    }
    params.insert("extra".into(), Value::Object(extra));
    router.call("ingest", &params).map_err(error)?;
    Ok(())
}

fn render_markdown(metadata: &Map<String, Value>, markdown: &str) -> Result<String, String> {
    let mut frontmatter = metadata.clone();
    frontmatter.remove("body");
    frontmatter.remove("embedding");
    frontmatter.remove("created_at");
    frontmatter.remove("updated_at");
    frontmatter.remove("effective_at");
    let mut lines = Vec::new();
    for (key, value) in frontmatter {
        if key.is_empty() || key.chars().any(char::is_control) {
            continue;
        }
        lines.push(format!(
            "{key}: {}",
            serde_json::to_string(&value).map_err(error)?
        ));
    }
    Ok(format!("---\n{}\n---\n\n{}", lines.join("\n"), markdown))
}

pub fn library_status(head: &NoteHead, scan: Option<&SourceScan>) -> SourceStatus {
    if head.source_root.is_empty() {
        return SourceStatus::LibraryOnly;
    }
    scan.and_then(|scan| {
        scan.entries
            .iter()
            .find(|entry| entry.note_id.as_deref() == Some(&head.id))
    })
    .map_or_else(
        || {
            if head.revision != head.synced_revision {
                SourceStatus::LibraryChanged
            } else {
                SourceStatus::Unscanned
            }
        },
        |entry| {
            entry
                .fingerprint
                .as_deref()
                .map_or(entry.status, |hash| observed_status(head, hash))
        },
    )
}

fn source_entry(
    relative_path: String,
    note: Option<&NoteHead>,
    result: std::io::Result<String>,
) -> SourceEntry {
    let note_id = note.map(|note| note.id.clone());
    match result {
        Ok(hash) => SourceEntry {
            relative_path,
            note_id,
            status: note.map_or(SourceStatus::DiskOnly, |note| observed_status(note, &hash)),
            error: None,
            fingerprint: Some(hash),
        },
        Err(err) => {
            let status = if err.kind() == std::io::ErrorKind::NotFound {
                SourceStatus::Missing
            } else {
                SourceStatus::Unreadable
            };
            SourceEntry {
                relative_path,
                note_id,
                status,
                error: Some(err.to_string()),
                fingerprint: None,
            }
        }
    }
}

fn observed_status(note: &NoteHead, hash: &str) -> SourceStatus {
    match (
        note.disk_hash != hash,
        note.revision != note.synced_revision,
    ) {
        (false, false) => SourceStatus::Matched,
        (true, false) => SourceStatus::DiskChanged,
        (false, true) => SourceStatus::LibraryChanged,
        (true, true) => SourceStatus::Conflict,
    }
}

fn validate_backup(payload: &BackupPayload) -> Result<(), String> {
    let mut ids = HashSet::new();
    let mut paths = HashSet::new();
    for note in &payload.notes {
        if note.head.id.is_empty()
            || !ids.insert(note.head.id.as_str())
            || note.head.revision < 1
            || note.markdown.len() > MAX_NOTE_BYTES
            || !valid_relative_markdown_path(&note.head.virtual_path)
        {
            return Err("The library backup contains an invalid or duplicate note.".into());
        }
        if !paths.insert(path_key(&note.head.virtual_path)) {
            return Err("The library backup contains duplicate virtual paths.".into());
        }
        if note.head.source_root.is_empty() != note.head.source_path.is_empty()
            || (!note.head.source_path.is_empty()
                && !valid_relative_source_path(&note.head.source_path))
        {
            return Err("The library backup contains an invalid source mapping.".into());
        }
    }
    Ok(())
}

fn valid_relative_source_path(path: &str) -> bool {
    SourceFormat::of(Path::new(path)).is_some()
        && !path.contains('\\')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn virtual_note_path(folder: &str, name: &str) -> Result<String, String> {
    let name = with_markdown_ext(&validate_name(name)?);
    let path = if folder.is_empty() {
        name
    } else {
        let parts = folder
            .split('/')
            .map(validate_name)
            .collect::<Result<Vec<_>, _>>()?;
        format!("{}/{name}", parts.join("/"))
    };
    if !valid_relative_markdown_path(&path) {
        return Err("Choose a Markdown filename.".into());
    }
    Ok(path)
}

fn available_path(
    router: &Router,
    path: &str,
    except: Option<&str>,
) -> Result<Vec<NoteHead>, String> {
    let heads = router
        .store()
        .export_concepts()
        .map_err(error)?
        .iter()
        .map(note_head)
        .collect::<Result<Vec<_>, _>>()?;
    let target = path.to_lowercase();
    if heads
        .iter()
        .filter(|h| Some(h.id.as_str()) != except)
        .any(|h| {
            let existing = h.virtual_path.to_lowercase();
            existing == target
                || existing.starts_with(&format!("{target}/"))
                || target.starts_with(&format!("{existing}/"))
        })
    {
        return Err("A library entry already uses this path.".into());
    }
    Ok(heads)
}

fn valid_relative_markdown_path(path: &str) -> bool {
    is_markdown_path(path) && valid_relative_source_path(path)
}

fn canonical_root(path: &Path) -> Result<PathBuf, String> {
    let root = fs::canonicalize(path).map_err(error)?;
    fs::read_dir(&root).map_err(error)?;
    Ok(root)
}

fn source_path(root: &Path, relative: &str) -> std::io::Result<(PathBuf, SourceFormat)> {
    use std::io::{Error, ErrorKind};
    let relative = Path::new(relative);
    let format = SourceFormat::of(relative)
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "Unsupported source type."))?;
    if relative
        .components()
        .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "Invalid relative source path.",
        ));
    }
    let candidate = relative
        .components()
        .fold(root.to_path_buf(), |path, part| path.join(part));
    let path = fs::canonicalize(&candidate)?;
    if path != candidate || !path.starts_with(root) || !path.is_file() {
        return Err(Error::new(
            ErrorKind::PermissionDenied,
            "Source must be a regular file within the registered folder.",
        ));
    }
    Ok((path, format))
}

fn source_fingerprint(root: &Path, relative: &str) -> std::io::Result<String> {
    let (path, format) = source_path(root, relative)?;
    if format.needs_conversion() {
        let mut hash = Sha256::new();
        std::io::copy(&mut fs::File::open(path)?, &mut hash)?;
        Ok(format!("{:x}", hash.finalize()))
    } else {
        read_text(&path).map(|text| fingerprint(&text))
    }
}

fn read_text(path: &Path) -> std::io::Result<String> {
    use std::io::{Error, ErrorKind};
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take((MAX_NOTE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_NOTE_BYTES {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "The note exceeds the 4 MiB library limit.",
        ));
    }
    String::from_utf8(bytes).map_err(|err| Error::new(ErrorKind::InvalidData, err))
}

fn source_body(markdown: &str) -> String {
    let normalized = markdown.strip_prefix('\u{feff}').unwrap_or(markdown);
    if let Some(rest) = normalized.strip_prefix("---\n") {
        if let Some(end) = rest.find("\n---") {
            return rest[end + 4..].trim_start_matches(['\r', '\n']).to_owned();
        }
    }
    if let Some(rest) = normalized.strip_prefix("---\r\n") {
        if let Some(end) = rest.find("\r\n---") {
            return rest[end + 5..].trim_start_matches(['\r', '\n']).to_owned();
        }
    }
    normalized.to_owned()
}

fn source_alias(root: &Path) -> String {
    let label = root
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Source");
    let safe: String = label
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '-'
            }
        })
        .collect();
    format!(
        "{}-{}",
        safe.trim_matches('-'),
        &fingerprint(&root.to_string_lossy())[..8]
    )
}

fn source_key(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.into()
    }
}

fn fingerprint(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn resolve_model_cache_dir() -> Result<PathBuf, String> {
    let mut path = ["HF_HUB_CACHE", "HUGGINGFACE_HUB_CACHE"]
        .into_iter()
        .find_map(env_path);
    if path.is_none() {
        path = env_path("HF_HOME").map(|home| home.join("hub"));
    }
    if path.is_none() {
        path = env_path("XDG_CACHE_HOME").map(|home| home.join("huggingface").join("hub"));
    }
    if path.is_none() {
        path = env_path("HOME").map(|home| home.join(".cache").join("huggingface").join("hub"));
    }
    if path.is_none() && cfg!(windows) {
        path =
            env_path("USERPROFILE").map(|home| home.join(".cache").join("huggingface").join("hub"));
    }
    let path = path.ok_or_else(|| {
        "Could not resolve the Hugging Face cache directory. Set HF_HUB_CACHE or HF_HOME."
            .to_owned()
    })?;
    if !path.is_absolute() {
        return Err(format!(
            "The Hugging Face cache path must be absolute: {}",
            path.display()
        ));
    }
    Ok(path)
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

struct ModelDownloadReporter {
    callback: Arc<dyn Fn(ModelFetchProgress) + Send + Sync>,
    file: String,
    file_index: usize,
    file_count: usize,
    total_bytes: Mutex<u64>,
}

impl ModelDownloadReporter {
    fn emit(&self, bytes_completed: u64, total_bytes: u64) {
        (self.callback)(ModelFetchProgress {
            file: self.file.clone(),
            file_index: self.file_index,
            file_count: self.file_count,
            bytes_completed,
            total_bytes,
        });
    }
}

impl hf_hub::progress::ProgressHandler for ModelDownloadReporter {
    fn on_progress(&self, event: &hf_hub::progress::ProgressEvent) {
        use hf_hub::progress::{DownloadEvent, ProgressEvent};
        match event {
            ProgressEvent::Download(DownloadEvent::Start { total_bytes, .. }) => {
                if let Ok(mut current) = self.total_bytes.lock() {
                    *current = *total_bytes;
                }
                self.emit(0, *total_bytes);
            }
            ProgressEvent::Download(DownloadEvent::Progress { files }) => {
                let file = files
                    .iter()
                    .find(|file| file.filename == self.file)
                    .or_else(|| files.first());
                if let Some(file) = file {
                    self.emit(file.bytes_completed, file.total_bytes);
                }
            }
            ProgressEvent::Download(DownloadEvent::AggregateProgress {
                bytes_completed,
                total_bytes,
                ..
            }) => self.emit(*bytes_completed, *total_bytes),
            ProgressEvent::Download(DownloadEvent::Complete) => {
                let total = self.total_bytes.lock().map(|value| *value).unwrap_or(0);
                self.emit(total, total);
            }
            _ => {}
        }
    }
}

fn error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

#[cfg(test)]
mod file_pane_tests {
    use super::*;

    #[test]
    fn virtual_paths_accept_nested_folders_and_reject_escapes() {
        assert_eq!(
            virtual_note_path("Research/Notes", "Draft").unwrap(),
            "Research/Notes/Draft.md"
        );
        for folder in [
            "/root",
            "../escape",
            "folder//name",
            "folder/..",
            "C:/folder",
        ] {
            assert!(virtual_note_path(folder, "note").is_err());
        }
        assert!(virtual_note_path("", "folder/name").is_err());
    }

    #[test]
    #[ignore = "requires the OKFGraph embedding model and native runtime"]
    fn backup_restores_matching_ids_and_leaves_other_notes() {
        let temp = tempfile::tempdir().unwrap();
        let source = Library::open(&temp.path().join("source.lbug")).unwrap();
        let note = source
            .create_note_in("Work", "Plan", "version one")
            .unwrap();
        source.save(&note.id, note.revision, "version two").unwrap();
        source.set_favorite(&note.id, true).unwrap();
        let file = temp.path().join("backup.json");
        source.backup_to(&file).unwrap();

        let destination = Library::open(&temp.path().join("destination.lbug")).unwrap();
        let other = destination.create_note("Keep").unwrap();
        destination
            .create_note_in("Work", "Plan", "old destination text")
            .unwrap();
        destination.restore_backup(&file).unwrap();

        let restored = destination.note(&note.id).unwrap();
        assert_eq!(restored.markdown.trim(), "version two");
        assert_eq!(restored.head.virtual_path, "Work/Plan.md");
        assert!(restored.head.favorite);
        assert!(destination
            .revisions(&note.id)
            .unwrap()
            .iter()
            .any(|r| r.markdown.trim() == "version one"));
        assert_eq!(destination.notes().unwrap().len(), 2);
        assert!(destination.note(&other.id).is_ok());
    }

    #[test]
    #[ignore = "requires the OKFGraph embedding model and native runtime"]
    fn library_tree_operations_preserve_identity_and_linked_source_edits() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Library::open(&tmp.path().join("notes.lbug")).unwrap();
        let changes = db.subscribe_changes();
        let original = db.create_note_in("Inbox", "Draft", "first").unwrap();
        assert!(changes.has_changed().unwrap());
        db.relocate_note(&original.id, "Projects/A", "Renamed")
            .unwrap();
        let reused = db.create_note("Draft").unwrap();
        assert_ne!(original.id, reused.id);
        assert!(db.relocate_note(&original.id, "Inbox", "Draft").is_err());
        assert_eq!(db.note(&original.id).unwrap().markdown.trim(), "first");
        db.set_favorite(&original.id, true).unwrap();
        assert!(db.note(&original.id).unwrap().head.favorite);
        db.delete_note(&reused.id, reused.revision).unwrap();
        assert!(!db.notes().unwrap().iter().any(|n| n.id == reused.id));
        let source = tmp.path().join("source.md");
        fs::write(&source, "original").unwrap();
        assert_eq!(
            db.ingest_selection(tmp.path(), &source, |_| {})
                .unwrap()
                .ingested,
            1
        );
        let linked = db
            .notes()
            .unwrap()
            .into_iter()
            .find(NoteHead::has_original)
            .unwrap();
        fs::write(&source, "changed on disk").unwrap();
        assert_eq!(
            db.update_linked_source(&linked).unwrap(),
            SourceStatus::Matched
        );
        let latest = db.note(&linked.id).unwrap();
        assert_eq!(latest.markdown.trim(), "changed on disk");
        let edited = db
            .save(&linked.id, latest.head.revision, "changed in library")
            .unwrap();
        fs::write(&source, "another disk edit").unwrap();
        assert_eq!(
            db.update_linked_source(&edited).unwrap(),
            SourceStatus::Conflict
        );
        assert!(db.delete_note(&linked.id, latest.head.revision).is_err());
        db.delete_note(&linked.id, edited.revision).unwrap();
        assert_eq!(fs::read_to_string(source).unwrap(), "another disk edit");
    }
}
