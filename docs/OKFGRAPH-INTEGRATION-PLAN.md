# OKFGraph integration plan

## Decision and current implementation

Use the database created by [OKFGraph 0.17.0](https://crates.io/crates/okfgraph/0.17.0) as the authority for library note bodies and searchable concepts. CalmMD must use OKFGraph's public Rust API and must not open Ladybug connections or create CalmMD-owned graph tables. Disk-backed CalmMD workspaces remain available, with source files kept separate from the database library.

The GPUI `okfgraph-library` feature wraps one `okfgraph::ops::Router`. Inventory and reads use the public `Store::export_concepts` / `Router::get_by_id` APIs. Creates, edits, and source imports go through the public `Router::call("ingest", ...)` operation. The released API accepts a Markdown file path rather than an in-memory document, so CalmMD writes a short-lived Markdown staging file for library-authored edits, passes it to OKFGraph, and removes it afterward. Source imports pass the selected source file directly to OKFGraph ingestion. CalmMD-specific fields are stored through OKFGraph's supported `extra` metadata: virtual path, revision number and history, source mapping and baseline hash, and `calmmd_favorite`. There are no custom Ladybug tables or direct `lbug` dependency in CalmMD.

The initial source browser scans one selected folder at a time, groups results by relative folders, shows import status, and imports new files or uncontested disk updates individually. Library-authored notes are created under `Inbox/`; imported notes appear under `Imports/<root alias>/`. Source root and relative path metadata let CalmMD compare the graph copy with the selected file. The editor still uses CalmMD's idle autosave and draft recovery. Revision checks prevent stale writes from the same app-owned library handle, but OKFGraph 0.16 does not expose an atomic body compare-and-swap or revision-history API; external writers can race between CalmMD's read and ingest calls. Graph metadata stores the recent CalmMD revisions as an `extra` field. OKFGraph 0.17 keeps the same operation vocabulary but splits the database layer into an explicit `store` feature, which CalmMD enables alongside `embed`. The feature remains opt-in pending runtime and platform validation.

The library browser's **Export Backup** action creates a checksummed JSON archive from concepts returned by OKFGraph's public API. **Restore Backup** validates it and re-ingests its notes through the public `ingest` operation. Matching note IDs are updated; notes absent from the archive are retained. This logical archive does not copy or inspect live database files. Full OKFGraph bundle export/import and a native in-memory document-ingest operation are follow-up improvements.

## Implementation progress — 2026-11-22

### Implemented in the current prototype

- **OKFGraph API boundary:** Pin `okfgraph = 0.17.0` behind the `okfgraph-library` feature and enable its `embed` and `store` capabilities for ingestion and the local database. CalmMD now owns one `okfgraph::ops::Router` per library handle. Inventory and note reads use `Store::export_concepts` and `Router::get_by_id`; document writes use `Router::call("ingest", ...)`, and favorite changes use `Router::call("update", ...)`. CalmMD no longer imports `lbug`, opens a Ladybug connection, or creates private graph tables. Ladybug remains an implementation dependency inside OKFGraph.
- **Supported custom metadata:** OKFGraph's public `extra` map accepts CalmMD fields without an OKFGraph schema migration. The prototype stores `calmmd_virtual_path`, `calmmd_revision`, `calmmd_revisions`, `calmmd_source_root`, `calmmd_source_path`, `calmmd_disk_hash`, `calmmd_synced_revision`, and `calmmd_favorite` there. Library rows have an interactive bookmark toggle backed by `calmmd_favorite`.
- **Document authoring:** Create, edit, and restore-revision flows ingest Markdown through OKFGraph. Since 0.17 accepts a Markdown path rather than an in-memory body, CalmMD creates and removes a temporary staging file for library-authored content. Source imports pass the selected Markdown path to OKFGraph and record its canonical root, relative path, and hash in `extra`.
- **Source reconciliation:** The browser can scan one selected folder, group Markdown files by their relative paths, show match/change/conflict status, and import new or uncontested changed files individually. Imports are manual; root registration, multiple-root management, watching, and write-back are not implemented yet.
- **Editor and app integration:** Typed file/library references, main-editor tabs, session restore, draft recovery, autosave, revision history, MCP library tools/resources, startup selection, and the separate Library/Sources browser are wired into the GPUI app. The library feature remains opt-in.
- **Logical backup:** Export uses OKFGraph's public concept inventory and writes a checksummed CalmMD JSON archive. Restore re-ingests archived notes by concept ID; matching IDs are updated and notes not in the archive are kept. It does not copy database files and is not yet OKFGraph's native bundle export/import.

### Validation performed

- `cargo check -p calmmd-gpui --features okfgraph-library --locked --offline` — passed.
- `cargo check -p calmmd-gpui --locked --offline` — passed.
- Formatting and `git diff --check` passed for the implementation changes. Runtime smoke tests and automated tests have not been run.

## Implementation progress - 2026-11-28

### One MCP surface for the app and the graph

- CalmMD's MCP server now serves OKFGraph's operation vocabulary itself. Eleven `okf_*` tools (`search`, `read`, `traverse`, `ingest`, `export_bundle`, `export_concept`, `list_images`, `get_image`, `update`, `supersede`, `delete`) call `Router::call` through the app's single library handle, so a client needs one endpoint and one token instead of two servers. No OKFGraph `mcp` feature, no `clap` dependency, no second database owner.
- Results are OKFGraph's own `{ok, op, data, warnings, error}` envelope, returned verbatim (`error::Envelope::to_json_pretty`), not re-serialised, so answers match the standalone server byte for byte. A failed operation is still a successful tool call carrying `ok: false`; only a closed library or a rejected path is a tool error.
- Every call takes `Library`'s `Mutex<Router>` — the same lock autosave, source imports and backup restores use — which removes the documented external-writer race for MCP clients.
- Path arguments (`md_path`, `pdf_path`, `output_dir`) go through `WorkspaceRegistry::resolve` like every `calmmd_*` path, so the graph tools cannot read or write outside the open folder.
- The four `calmmd_library_*` tools stay: they are the app's path-addressed, revision-checked (CAS) view. `okf_read` is by concept id and has no revision.
- The headless host now owns the database: `--library <path>` or `OKFGRAPH_DB_PATH`, default `<data dir>/library.lbug`. It opens the library before `start()` and prints `CALMMD_LIBRARY=<path>`; a failure is a warning, not a startup error, so the other tools keep working.
- `GRAPH_OPS` is asserted against `okfgraph::ops::OP_NAMES` in a test, so an OKFGraph upgrade that renames an operation fails the build instead of failing at call time.

## Implementation progress - 2026-11-23

### Embedding model setup

- CalmMD configures the library for EmbeddingGemma 2, `int8`, and 512-dimensional vectors. Embroider 0.16.0 declares an int8 artifact for both Gemma text and vision; its `q8` tier is distinct and unavailable for Gemma.
- CalmMD resolves the Hugging Face cache from `HF_HUB_CACHE` / `HUGGINGFACE_HUB_CACHE`, `HF_HOME`, XDG, and the platform home directory. On Windows it falls back to `%USERPROFILE%\.cache\huggingface\hub`, which avoids the missing-`HOME` default that caused a false cache miss. The resolved absolute path is passed to both OKFGraph settings and Embroider's `cache_info`.
- Before create, edit, source import, or backup restore, CalmMD checks the exact pinned artifact via `embroider::cache_info`. Missing files are fetched into the same cache with Hugging Face Hub progress events; the GPUI Library dialog displays the current file, byte count, and progress bar. The underlying Library write also performs the cache check, so non-UI callers retain automatic model setup.
- OKFGraph 0.17.0 and Embroider 0.16.0 both pin the `ort` Rust wrapper at `2.0.0-rc.13` (its generated binding target is ONNX Runtime 1.28). Embroider enables dynamic loading and exposes `diag::find_runtime_in` / `diag::configure_runtime`; CalmMD uses those APIs to select ONNX Runtime 1.31.x before opening an OKFGraph router. The local `D:\User\Documents\Python\OKFgraph\.venv` contains `onnxruntime-gpu` 1.31.1. No OKFGraph or Embroider source was changed, and the EmbeddingGemma 2 `int8` / 512 settings are unchanged.
- Feature-enabled Windows builds copy `onnxruntime.dll`, `onnxruntime_providers_shared.dll`, the 1.31.x version marker and upstream notices beside the executable. The packager and Windows installer carry those files into the deployed app. Set `CALMMD_OKFGRAPH_VENV` to the source environment when building a Research Agent package. The current package carries the CPU runtime; GPU provider binaries and their CUDA/TensorRT dependencies remain platform prerequisites for acceleration.
- Cache inspection and model fetching are implemented, but a full first-run download and embedding smoke check still need to be run with network access. A fetch failure is returned to the user and prevents the corresponding database write.
- OKFGraph 0.17 pulls `lbug` 0.23.1. Its generated C++ bridge calls `std::numeric_limits<uint64_t>::max()`, so Windows builds need `NOMINMAX` defined before the Ladybug headers. `.cargo/config.toml` sets `CXXFLAGS=-DNOMINMAX` without overriding a caller-supplied value; this is a no-op for non-MSVC toolchains.

### Known API limits and migration risks

- **No in-memory ingest:** every body write currently needs temporary Markdown staging. A typed in-memory ingestion operation in OKFGraph would remove this bridge.
- **No atomic body compare-and-swap or revision API:** CalmMD checks its revision immediately before ingestion and serializes calls through its shared handle, but a different process can write between that check and the ingest. `calmmd_revisions` is app-managed metadata, not OKFGraph's native history.
- **Path-based IDs:** the prototype uses virtual paths as concept IDs (`Inbox/...` and `Imports/...`). The target storage contract below calls for identity independent of paths; moving/renaming a document needs a supported move operation or an adapter before that contract is met.
- **Prototype database compatibility:** databases created by the earlier private-table prototype are not readable through OKFGraph's public concept API. Use a fresh OKFGraph database as requested; no migration from the private tables is planned.
- **Runtime dependencies:** Windows runtime selection and packaging now target ONNX Runtime 1.31.x. Embroider's loader accepts a runtime newer than its compiled API target with a compatibility warning; a future Embroider/OKFGraph release aligned to `ort` rc.15 would remove that version skew. Clean-machine model setup, offline model availability, GPU packaging, and macOS/Linux runtime behavior still need verification.

### Next implementation steps

1. Run end-to-end smoke checks for create, edit/autosave, restart/reopen, stale revision handling, source import/rescan, bookmark persistence, and backup restore. Verify local model setup and failure messages.
2. Replace path-derived IDs with stable document IDs and add persistent source-root registration, multiple roots, scan preview, cancellation, and three-way compare.
3. Add opt-in watched ingestion and safe publish-to-source only after conflict and recovery behavior is verified.
4. Add graph search/backlinks and adoption of existing OKFGraph databases as later rollout phases.

To run the prototype from the repository root:

~~~sh
cargo run --locked -p calmmd-gpui --features okfgraph-library
~~~

On Windows, OKFGraph's transitive Ladybug engine requires its matching prebuilt archive and
OpenSSL import libraries/runtime DLLs. CalmMD does not call Ladybug directly. With vcpkg's
`openssl:x64-windows`, set `OPENSSL_DIR` to the installed
`x64-windows` directory, include its `lib` in `LIB` and its `bin` in `PATH`. You can set
`LBUG_PREBUILT_CACHE_DIR` to the same compatible build cache used by OKFGraph.

Use **Sources → Scan Source Folder** and select `docs/samples/workspace` to try it. Import a file, open it from either view, and use **Save to Library**. A rescan shows whether its source still matches. Use a separate `CALMMD_DATA_DIR` for disposable testing.

## Storage contract

The table describes the target contract. The current prototype deviations are listed above; in particular, it derives the library ID from the database path and uses virtual paths as concept IDs.

| Entity | Fields and invariants |
| --- | --- |
| Library | OKFGraph database and schema, plus a stable library UUID persisted through a supported concept field. The prototype currently derives its ID from the database path. |
| Note | OKFGraph concept ID and body, with CalmMD virtual path, revision, source mapping, sync baseline, and favorite stored through supported `extra` fields. |
| Note revision | Recent Markdown snapshots and their sequence numbers in the concept's `calmmd_revisions` extra field. An OKFGraph-owned revision API would provide stronger atomicity and retention controls. |
| Virtual folder | OKFGraph's directory hierarchy, with CalmMD display paths in concept metadata. Stable moves and rename semantics need a supported graph operation. |
| Source root | Canonical root path and source alias recorded on mapped concepts. Root registry, policies, watchers, and availability persistence are future work. |
| Source mapping | Canonical root, relative source path, last matching disk hash, and synced library revision in concept `extra`. Scans never infer deletion from a partial root read. |
| Index job | Not yet implemented. Future indexing jobs must call supported OKFGraph operations and coalesce superseded revisions. |

During migration, give existing mappings new root IDs based on their recorded canonical paths and keep stable note UUIDs. Preserve UTF-8 bytes on import. The editor can use normalized text internally and retain encoding information for export. Resolve relative references against the registered source path for an imported note, or its virtual parent for a library-native note. Store copied assets in the library before advertising offline image support. Keep stable note identity independent of both relative paths and graph concept IDs.

## Phase 1 · Storage and packaging gate

1. Run the prototype tests with the released crate on Windows, macOS, and Linux. Verify the compatible lbug archive, target-specific linkage, and offline runtime on a clean machine. Keep the feature opt-in until supported release targets pass. Package matching FTS and vector extensions only when the projection requires them.
2. Add a tested backup and restore flow using OKFGraph's public export/import operations. Open the database using a single owner and coordinate backups with that owner. Cover failed schema upgrades, abrupt process termination, disk-full behavior, and a locked database.
3. Introduce typed document references in `calmmd-core`, such as `File(path)` and `Library(library_id, note_id)`. Give open/read/save/list/search/create/move operations a shared core interface. Retain old path-only session records as file references. Give library APIs typed conflict and availability errors.
4. Bring library notes into the normal editor. Route Source, Split, Live, and Preview through the same buffer. Reuse CalmMD’s save scheduling, durable draft recovery, undo/redo, close flushing, and explicit save. Check the expected revision before calling OKFGraph; replace this with an atomic graph-side compare-and-swap when that public operation is available. Update tab state only after the committed revision returns. Use stable IDs for tabs, bookmarks, history, file navigation, Spaces, and MCP resources.
5. Add a library startup choice alongside the filesystem Startup Folder. Recover an available saved workspace before applying the configured fallback. Keep explicit file launches functional and provide a route back to the saved library.

**Exit gate.** An imported sample note opens in the main editor, saves and restarts with its source disconnected, and a simultaneous edit from another window or MCP returns a recoverable conflict. The regular filesystem build and workspace tests still pass.

## Phase 2 · Folder views and manual reconciliation

1. Move Library and Sources into the sidebar. Build Library from virtual folder records and Sources from an asynchronous filesystem snapshot. Add **By Source** as a read-only grouping of mapped library notes. Preserve expansion independently for each view. Open the same library note from either tree, and provide **Reveal in Library**, **Reveal Source**, and **Compare**.
2. Register more than one source and persist each policy. Normalize platform paths, verify canonical root containment, reject traversals and links that escape, deduplicate overlap, keep aliases distinct, and report permissions and encoding errors per file. Skip app storage, generated output, trash, and configured exclusions.
3. Add scan preview, selection, progress, cancellation, and retry. Queue imports per file and return a receipt. Recheck hashes at commit time. A repeated scan or retried batch must be idempotent. Never infer a deletion from a partial scan or unmounted root. Confirm ambiguous rename matches. Use the core file-hash and directory traversal semantics where they match these rules.
4. Add a three-way compare of the last matching revision, current library text, and current disk text. **Keep Library**, **Use Disk**, and **Merge** must preserve revisions and refresh the baseline only according to the selected action. An unsaved buffer must be protected during import just as a committed library edit is.
5. Implement **Publish to Source** and **Export Copy**. Publish rechecks the expected disk hash, writes atomically, records the matching revision and hash, and is recoverable if the database update fails after a successful disk write. Export writes a chosen independent copy. Library trash and disk trash remain separate actions. Record ignored or deleted mappings to avoid immediately recreating them on the next scan.

| Status | Presentation and action |
| --- | --- |
| Library only | Database badge. Offer mapping or export. |
| Disk only | File with import arrow. Offer import. |
| Matched | Linked check. Either row opens the database note. |
| Disk changed | Arrow into database. Offer compare or safe import. |
| Library changed | Arrow toward disk. Offer compare or publish. |
| Both changed | Warning badge. Open compare and disable automatic overwrite. |
| Missing or offline | Broken link for a missing file and a drive badge for an offline root. Keep library access. |
| Unscanned or unreadable | Neutral or warning badge with a retryable reason. |

Use distinct icons, tooltips, and accessible labels rather than color alone. Show index progress separately.

**Exit gate.** The same note opens from two roots without duplicating tabs, virtual moves preserve source mappings, exact-byte export passes the round-trip fixtures, and scanning or changing a root cannot overwrite a conflicting edit or delete a library note.

## Phase 3 · Automatic ingestion

1. Default each source to **Manual**. An opt-in **Auto-ingest** policy performs a startup reconciliation followed by watched updates. Treat watcher events as hints. Debounce by root and path, wait for file stability, hash candidate files, and perform periodic rescans to recover missed events.
2. Import new notes and accept disk updates only when the stored library baseline and open buffer are unchanged. Verify both again when committing. Queue conflicts for review. Keep deletes, ambiguous renames, and write-back opt-in. Deduplicate repeated events and suppress self-generated publish events by matching actual hashes.
3. Run scanning and indexing off the UI thread. Bound pending jobs, provide progress and pause/resume controls, and test large roots, network drives, symlink cycles, partial scans, startup recovery, and rapid save or rename sequences.

**Exit gate.** Auto-ingest catches edits made while CalmMD was closed, converges after interrupted scans, and never treats a disconnected root as deleted.

## Phase 4 · OKFGraph projection and rollout

1. Add a typed in-memory document ingestion API to OKFGraph or a supported integration adapter pinned to the release. Supply the note UUID, exact authoring revision, virtual location, parsed front matter, and a resolver for links and assets. Avoid file-first update, bundle pruning, and temporary source staging for library documents.
2. Project Markdown, metadata, link edges, chunk rows, and optional embeddings into the graph through a serialized owner. Parse and embed outside authoring transactions. Make projection idempotent on note UUID and revision, discard stale work, and support rebuilding from authoritative library data. Keep the ordinary note search usable when graph search is disabled or unavailable.
3. Add backlinks, graph navigation, and semantic search behind explicit settings. Map graph results back to current note IDs and revisions. Expose matching read, search, and revision-checked writes via CalmMD’s MCP server. Support graph aliases for adopted existing concepts.
4. Offer read-only access to an existing OKFGraph database, followed by an explicit adoption workflow. Verify source paths where present. Preview any Markdown reconstructed from graph metadata or chunks so users can assess fidelity before adoption. Never migrate or mutate an existing file-first graph during ordinary CalmMD startup.
5. Verify a clean-machine install with feature-enabled native artifacts. Exercise light and dark themes, English and German, keyboard navigation, and both folder trees. Measure startup, large-folder scan, note save, and search with graph indexing off and on. Promote the library only after release and rollback gates pass.

**Exit gate.** Library notes stay editable during index outages, graph results resolve to current notes, backup and restore preserve revisions and mappings, and users can export their documents and keep using filesystem workspaces.
