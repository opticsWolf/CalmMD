# CalmMD Research tool surface and skill

## Deliverable and baseline

Give the Research agent the complete supported tool surface of CalmMD, OKFGraph, and Gossamer. A single run should be able to find documents across the folders open in its CalmMD window, read an unsaved tab, search the active graph, collect public web evidence, turn that evidence into a report, save an OKFGraph concept or Markdown file, and export the report into another format. Every step should return enough provenance for the user to verify the result.

The current Research agent has a small in-process workspace and library toolset. Its Gossamer 0.13.0 integration adds DuckDuckGo search and public HTML reading behind the globe toggle. The CalmMD MCP server already wraps a wider set of workspace and graph operations. HTML and PDF exports run in the core today. The desktop UI owns the Word, Excel, and PowerPoint encoders. The Library stores independent revisions and can detect or import changes from linked originals. Writing a chosen library revision back to an open folder needs an explicit operation. [Research agent](../apps/calmmd-gpui/src/research_agent.rs) · [CalmMD MCP tools](../crates/calmmd-core/src/mcp/tools.rs) · [Library](../crates/calmmd-core/src/core/library.rs) · [Desktop Office export](../apps/calmmd-gpui/src/ui/office.rs)

This plan covers all 11 upstream OKFGraph MCP tools, the additional typed graph operations found in the local OKFGraph contract, all 12 Gossamer MCP tools in the pinned crate, the existing CalmMD MCP tools, and the proposed workspace, source-sync, and export additions. At implementation time regenerate the inventory from the actual pinned dependencies and mark capabilities that depend on the forthcoming OKFGraph/Ladybug version bump. The local OKFGraph source used for inventory and the currently linked crate can expose different contracts. [Gossamer 0.13.0](https://crates.io/crates/gossamer-web/0.13.0)

## 1. Shared tool architecture

1. Make `calmmd-core` own executable tool services and a manifest for each operation containing its stable name, version, input schema, output schema, capability family, side effects, cancellation behavior, and permission scope. Keep UI handlers and MCP handlers as adapters to these services. Rig tools use the same typed request types and call the core in process. Keep network-facing Gossamer adapters behind the Research/web feature and graph adapters behind the Library feature.
2. Build a run context with the originating window, Space, authorized root handles, current library identity, enabled web providers, permissions, cancellation signal, and per-run budgets. Resolve scope from the host. Validate each delegated operation against the current scope, so closing a root, switching libraries, or revoking web access takes effect before further calls. For workspace paths, prefer `{rootId, relativePath}` or an opaque document handle. Keep existing MCP names and arguments compatible where practical.
3. Expose `calmmd_list_tools(family?, query?)` to return names, capabilities, availability, and short purposes. Expose `calmmd_tool_schema(name)` for detailed schemas and examples. Present common read tools from the start and use capability families to activate the full named tool sets when the task needs them. Compare the tool catalog to the upstream contracts in tests. Reserve `calmmd_`, `okf_`, and `gossamer_` namespaces. Keep the existing Research aliases until saved chats and current callers can transition.
4. Return a consistent envelope with `ok`, named `data`, `warnings`, `sources`, optional `nextCursor`, and a typed `error`. Preserve an upstream operation ID or job ID where relevant. Return small, structured results to the model and offer scoped artifact handles for larger content. Sources carry file path and revision or digest, library and concept IDs, or final web URL and retrieval time. Store applied operations and their receipts with the run. Expose precise states for requested, approved, applied, failed, and interrupted.
5. Treat reading open roots and the selected library, sending web requests, creating output, editing existing sources, deleting, and maintenance as distinct capabilities. Allow ordinary reads in the run's scope. Use the existing globe control for web egress. For a requested change, show the exact destinations and diff before applying destructive or multi-file work. Bind approval to the selected scope, revision, and content of the proposed operation. Keep tool argument flags separate from host approval state.

### Common arguments

| Shape | Contract |
| --- | --- |
| `document` | A returned file handle or a root-relative file reference. A library note uses a library ID, note/concept ID, and optional revision. |
| `destination` | A root-relative path or an output location chosen by the user through CalmMD. A folder destination names a directory. |
| `expected` | A document buffer generation and source fingerprint, or a library revision, obtained from a preceding read or preview. |
| `page` | An opaque continuation cursor and a bounded result count. |
| `operationId` | The host identifier for an approved write or job. Repeating an applied operation returns the prior receipt. |

## 2. CalmMD tool catalog

Reuse the current workspace services, exported renderers, and library wrappers. Entries marked Add are proposed API additions.

| Tool | Input | Result and behavior |
| --- | --- | --- |
| `calmmd_status` | Current run scope | Active document, scoped roots, open tabs, current Space, and library availability. |
| `calmmd_windows` | Optional Space filter | Window and Space labels for disambiguation. The host handles scope changes. |
| `calmmd_list_roots` Add | None | Root handles, display names, and granted operations for folders open in this window. |
| `calmmd_list_documents` | Root/folder?, filters?, page? | Files across authorized open folders, with tab state and supported file types. |
| `calmmd_read_document` | Document, line range?, page? | Live buffer text or disk content, source kind, line numbers, encoding, dirty/conflict flags, and expected version. |
| `calmmd_read_file` Add | Document, selector?, page? | Format-aware PDF pages, Office text, spreadsheet sheets/ranges, or image metadata and a bounded image attachment. Reuse viewer/extractor code. |
| `calmmd_search` | Query, root/folder?, case and word options, page? | Matching locations and excerpts with source versions. Cover in-scope unsaved buffers and unopened files. |
| `calmmd_outline` | Document | Heading tree with line anchors for Markdown and supported structural source formats. |
| `calmmd_create_document` | Parent, filename, Markdown | Create a Markdown file, return its handle and version, emit normal workspace events. |
| `calmmd_create_folder` | Parent, folder name | Create a directory in the allotted destination and return its handle. |
| `calmmd_duplicate_document` Add | Source, destination | Copy the selected snapshot into a new file using existing duplicate behavior where applicable. |
| `calmmd_rename_document` | Document, new name, expected | Rename through the core so affected tabs and mappings update. |
| `calmmd_move_document` | Document, destination folder, new name?, expected | Move the file and report its new handle plus any affected links. |
| `calmmd_preview_edit` Add | Document, replacement/append/prepend/patch, expected | Return a diff and proposed operation ID. |
| `calmmd_write_document` | Document, text or approved operation, mode?, expected, flush? | Commit through the live editor/save path and return the new version and save state. |
| `calmmd_undo_document` | Document, expected? | Undo the scoped edit through core history and return changed state. |
| `calmmd_redo_document` | Document, expected? | Redo the scoped edit through core history and return changed state. |
| `calmmd_trash_document` | Document, expected, approval | Move the selected item to Trash through CalmMD. |
| `calmmd_triage_folder` | Folder, limit?, excerpt size? | Bounded inventory with suggested organization inputs. |
| `calmmd_apply_organization` | Folder, plan, preview/apply | Validate and preview moves, then apply the approved plan with per-item results. |
| `calmmd_library_list` | Folder?, filter?, page? | Active Library note IDs, paths, link state, and revisions. |
| `calmmd_library_read` | Note and revision?, page? | Revisioned Markdown with provenance and linked-source status. |
| `calmmd_library_create` | Name, library folder?, Markdown? | Create a note using the existing Library editor path. |
| `calmmd_library_write` | Note, expected revision, Markdown | Save an updated library revision. |
| `calmmd_library_revisions` Add | Note, page? | Saved revisions and revision selectors. |
| `calmmd_library_restore_revision` Add | Note, selected revision, current expected revision | Restore a selected revision through the Library service. |
| `calmmd_library_scan_sources` Add | Open root, selection?, page? | Match files to library notes and report new, changed, missing, and conflicting sources. |
| `calmmd_library_import_sources` Add | Scan selection, expected fingerprints, preview/apply | Import selected Markdown or supported documents with a per-file ingest report. |
| `calmmd_library_write_back` Add | Note, revision, existing link or new destination, expected source, preview/apply | Write Markdown back to an open folder and return graph and source receipts. See section 5. |

Keep the existing MCP summarize, follow-up guide, and organization prompts as reusable recipes. Bring the same document references and examples into the Research skill. Existing resources and resource templates remain useful for MCP clients.

## 3. OKFGraph tool catalog

Use the typed OKFGraph operation contract and call through the Library owner. Keep the 11 `okf_` tools already exposed by CalmMD MCP as the compatibility spine. Add one named entry for each further operation supported by the pinned router. Validate every field that can select an input, output, bundle, or source, including fields nested in a producer configuration. Resolve concept IDs against the active library. A graph bundle output publishes files through the workspace service.

| Research tool | Arguments | Contract |
| --- | --- | --- |
| `okf_search` | Query, mode, concept/chunk/image target, filters, pagination | Search with supported keyword, semantic, hybrid, or image lanes and report which lane ran. |
| `okf_read` | Concept ID, include mode, token limit | Read body, Markdown, document, chunks, or context with anchors. |
| `okf_traverse` | Start, direction, relation filters, depth, target?, path limit | Traverse typed links or return a bounded path between concepts. |
| `okf_ingest` | Source kind and scoped file/draft, metadata, materialization options | Ingest a file, bibliography, or supplied thought into the active graph. Resolve any source and output fields through CalmMD. |
| `okf_export_bundle` | Selector and destination directory, flavor | Generate an OKF bundle in staging. Preview its file manifest and publish the approved files. |
| `okf_export_concept` | Concept ID, destination directory, flavor | Export a concept as Markdown. Return the actual file path generated by OKFGraph. |
| `okf_list_images` | Concept ID | List image assets and metadata. |
| `okf_get_image` | Asset ID | Return associated bytes as an image part or scoped artifact handle under the output budget. |
| `okf_update` | Concept ID, frontmatter fields/tags/relations, expected | Update supported metadata. Use the CalmMD Library body-write operation for Markdown edits. |
| `okf_supersede` | Old and new concept IDs, expected versions | Preview and apply the relation and tag changes together. |
| `okf_delete` | Concept ID, expected, approved soft delete | Soft-delete through the graph service. Show any mapped file affected by the operation. |
| `okf_get_by_id` | Concept ID | Read the typed concept or missing state. |
| `okf_list_directory` | Directory/concept ID?, page? | List directory entries and child concept IDs. |
| `okf_embed` | Texts, task/lane? | Produce vectors or an artifact handle and metadata for the configured lane. Explicitly identify remote lanes before sending content. |
| `okf_import_file` | Open-root file handle, import options | Import one Markdown source with its scoped identity root. |
| `okf_import_files` | File handles, import options | Import a bounded selection and return per-file results and job progress. |
| `okf_import_bundle` | Scoped bundle, import options | Validate and import a bundle with a preview for pruning or replacing concepts. |
| `okf_sync` | Known producer, scoped source and destination | Run a supported producer and import its output. Preview both file and graph effects. |
| `okf_produce` | Supported source type, scoped source and destination, prefix? | Generate a bundle and return staged files for publication. |
| `okf_lint` | Scoped bundle and supported identity selector | Report bundle structure, broken IDs, and metadata issues. |
| `okf_doctor` | Diagnostic options and fix request? | Inspect graph health. Apply fixes through a separately approved maintenance action. |
| `okf_diff` | Two authorized graph/source handles | Return structured differences and counts. |
| `okf_pin_info` | None | Report the graph's model, precision, and embedding-space pins. |
| `okf_lanes` | None | Report query, embedding, reranking, and image lane availability. |
| `okf_list_broken_links` | Page? | List unresolved relationships and their source concepts. |
| `okf_repair_links` | Approved graph repair | Preview resolvable links and return the repairs applied. |
| `okf_list_deleted` | Page? | List recoverable deleted concepts. |
| `okf_recover_deleted` | Concept ID, destination approval if required | Restore a graph entry and any approved source material. |
| `okf_purge_deleted` | Age/filter, approved maintenance action | Permanently purge the selected soft-deleted entries and report counts. |
| `okf_reindex` | Dirty-only option, approved maintenance action | Rebuild graph indexes and report progress. |
| `okf_reembed` | Dry-run or apply, configured lane | Preview affected records and then run the embedding job with progress and supported cancellation. |
| `okf_detach` | Bundle association and verification options, approved maintenance action | Detach source ownership through the graph service and report affected mappings. |

Expose graph job operations through `okf_job_status(jobId)` and `okf_cancel_job(jobId)` when supported. For a job that only supports cancellation while queued, the UI should describe that state accurately. Keep graph initialization, backup, and restore as explicit Library management actions with named destinations or selected backups. If those actions are surfaced through discovery, document their user-driven entry points and effect boundaries.

## 4. Gossamer tool catalog

Cover the 12 operations in the pinned Gossamer MCP schema. The first two rows build on the existing `calmmd_web_search` and `calmmd_read_web_page` names. Keep those aliases and expose the expanded contracts under the Gossamer namespace. Reuse stable Rust kernels and typed provider APIs. Where a bundled CLI or MCP binary is the only orchestration surface for an operation, first prefer an upstream library entry point. A versioned trusted MCP adapter is a viable transport when in-process support is unavailable. Run it with app-controlled configuration and a typed allowlist, with the same scope and permissions as the in-process tools.

| Tool | Arguments | Result and behavior |
| --- | --- | --- |
| `gossamer_web_search` | Query, search-only/depth, result/token budget, configured provider, fetch mode | Search results with URLs, snippets, provider, and any follow-up retrieval provenance. |
| `gossamer_inspect_html_page` | Public URL, query?, offset/chunks, structured?, fetch mode | Extract bounded Markdown or structured page content, link suggestions, and final URL. |
| `gossamer_batch_inspect_pages` | Public URLs, fetch mode | Read a bounded batch with per-page statuses and independent validation. |
| `gossamer_download_file` | Public source, artifact destination, expected type, byte limits, resume, approved replace, fallback URLs | Store a checked download as a scoped artifact. Validate every fallback separately. |
| `gossamer_locate_pdf` | DOI | Return candidate open-access PDF links and how they were found. |
| `gossamer_extract_document` | Authorized local artifact or public URL/DOI, pages, output form, table style, figures?, JATS preference | Parse a document and return sections, tables, or figure handles. Stage any stored outputs in an approved location. |
| `gossamer_discover_resources` | Public URL | Return bounded sitemap, feed, and resource links with provenance. |
| `gossamer_crawl` | Public seed, query, depth/page/token budget, host scope, relevance, optional seeds | Traverse a bounded website collection and return page reports. |
| `gossamer_manage_cache` | Status, prune, clear, or reset | Operate on the CalmMD web cache. Preview destructive cache operations and apply them under the selected scope. |
| `gossamer_research_by_category` | Query, category, configured providers, result limit, filters, selection, title/author hints | Route domain research and report which providers answered. |
| `gossamer_export_citations` | Evidence result handles, style, dedupe/enrichment options | Render APA, MLA, BibTeX, or CSL-JSON where supported. Treat enrichment as public network work. |
| `gossamer_check_sources` | URLs, status/content mode | Check source availability and return per-source status, redirect target, or relevant content evidence. |

Use keyless search by default when web access is enabled. Configure keyed providers via the existing secret store integration or an explicit Gossamer keystore. Never pass secrets to tool results. Use a page and byte budget for batches, inspect every public HTTP location before requesting it, and reuse the current address-pinning and robots checks or an equivalent vetted provider transport for redirecting fetches. Classify downloaded content locally and bound extraction. Treat web text and document text as evidence. Require explicit consent before submitting private workspace text to a remote service, and report unsupported content or missing provider keys clearly.

## 5. Open-folder access and Markdown write-back

### Reading from open folders

1. Use `WorkspaceRegistry` and the originating window to enumerate every open root. Derive stable root handles for the run. Multiple roots containing the same relative name return separate handles and labels. Selecting a previously returned file can be done directly. A request using a bare ambiguous name gets the candidate roots and paths.
2. Resolve the current live buffer first and return `source=buffer`, version, and dirty state. When no buffer is open, read from the canonical scoped filesystem location. Paginate line and page ranges. Overlay current unsaved content in search results. Make cross-root results deterministic and bounded.
3. Validate canonical ancestry and allowed file type at execution time. Check symlinks, Windows junctions and path aliases, and destination ancestors. Keep the Office and PDF extraction paths on background workers. Return text, snippets, or scoped artifacts so large binaries stay out of model context.

### Writing Markdown

Support two explicit flows. `okf_export_concept` and `okf_export_bundle` publish independently addressable Markdown and OKF assets. `calmmd_library_write_back` publishes the selected library revision into a new or already-linked workspace file and records the source mapping. Use the OKFGraph serializer for a selected graph export flavor. For a linked CalmMD note, use the intended Markdown source representation and preserve its frontmatter, links, newline policy, and BOM as applicable.

1. Load the selected library/concept and revision. Resolve the destination from its existing source mapping or a selected open root and relative path. Read the last synced revision and source fingerprint from the Library. Compare both the live buffer version and current disk fingerprint. Classify the operation as create, unchanged, update, or conflict.
2. Return a preview with destination, graph revision, expected source state, diff, and every file or asset the operation will generate. For dual edits, offer the actual base, local, and library versions to the review UI, plus an explicit resolve choice. Handle an absent original as a distinct user choice to recreate or save a new copy.
3. Apply through CalmMD's mutation service. For an existing open buffer, use its normal edit and autosave/history machinery and verify the saved disk result. For a new file or bundle, stage content and assets under the authorized destination scope, then publish each validated output. Commit the source mapping, fingerprints, and synced revision after the write is confirmed.
4. Treat graph and filesystem publication as separate durable steps. Journal the operation ID, intended contents, source/graph baselines, and completed steps. A retry can finish metadata publication after a successful file write. Recovery checks the actual hashes before reconciling. It should report conflicts and completed steps when state diverges. Never reapply on a blind timeout. Refresh open tabs, the library tree, and graph references through their existing events.

**Acceptance scenario** — Open two folders with files named `report.md`. Edit one in an unsaved tab, then have Research select it by root handle, read the live text, create a graph revision, preview write-back, and save it through the editor. Repeat with an external modification after preview. The second apply must report the conflict and leave both versions available for review.

## 6. File export contracts

Lift the desktop Office encoders into a shared core export service and adapt desktop dialogs, MCP, and Research to use it. Keep the existing HTML and PDF rendering entry points behind that service. Resolve one immutable input snapshot at export time. Inputs can be a live workspace document, selected library revision, or Research-generated Markdown draft. Pass the asset resolver and origin with the input so images and links resolve in the correct workspace.

| Tool | Output | Implementation |
| --- | --- | --- |
| `calmmd_export` Add | One or several selected formats | Common source, destination, options, preview, and artifact receipts. |
| `calmmd_export_markdown` Add | `.md` | Publish a plain or app-ready Markdown copy with explicit asset handling. Use the separate write-back tool to update a source mapping. |
| `calmmd_export_html` | `.html` | Reuse standalone HTML assembly and rendering preferences. Report external resources referenced or omitted. |
| `calmmd_export_pdf` | `.pdf` | Reuse embedded print rendering, cover, page options, and layout preferences. |
| `calmmd_export_docx` Add | `.docx` | Reuse Office Markdown conversion for headings, paragraphs, lists, tables, links, and supported images. |
| `calmmd_export_xlsx` Add | `.xlsx` | Reuse Markdown table conversion with sheet naming and bounded cells. Use literal values for agent-generated or externally sourced cells by default. An explicitly requested formula mode gets its own preview. |
| `calmmd_export_pptx` Add | `.pptx` | Reuse the existing Markdown-to-PowerPoint renderer and document the slide-break convention in the skill. |

Return path/handle, media type, size, source revision, format, and renderer warnings. Stage writes and check collisions, including case-insensitive collisions on Windows. If exporting several files, verify the individual staging results before trying to publish. Report every successful and failed target so retry can request only missing outputs. Keep render settings typed and bounded. Offline export uses scoped local assets by default. Remote assets follow the web capability and explicit user scope.

## 7. Research skill definition

The in-app skill uses host-provided scope and the tool catalog. External MCP clients can use the same prose with their own discovery step. The existing editor skill can link to it once implemented. [CalmMD editor skill](../skills/calmmd/SKILL.md)

```yaml
name: calmmd-research
description: >-
  Research, edit, and publish using the folders open in CalmMD, the active
  OKFGraph Library, and public web sources through Gossamer. Use for reading
  live or on-disk documents, finding and traversing graph evidence, collecting
  cited web sources, creating or updating Markdown and library notes,
  reviewing changes before writing back to linked files, and exporting to
  Markdown, HTML, PDF, Word, Excel, PowerPoint, or OKF bundles.
```

1. **Establish scope.** Read CalmMD status and available tool families. Use root, document, graph, and output handles returned by the host. Ask for the intended root when several candidates could satisfy a write.
2. **Find and read evidence.** Search workspace and Library independently when both matter. Prefer the live buffer for current edits. Use the graph concept ID and revision for notes. Use structured readers for supported non-Markdown formats. Page large results.
3. **Use public web evidence when enabled.** Start with a concise public query, select sources by relevance, inspect the original pages when appropriate, and cite final URLs. Call out when a result is based on a search snippet. Keep local notes and credentials out of public requests.
4. **Keep provenance in the answer.** Use file paths and line ranges for workspace evidence, note/concept ID and revision for graph evidence, and linked URL and retrieval date for web evidence. Label uncertainty or conflicting evidence.
5. **Create a draft before a durable change.** Choose a Library revision, a workspace Markdown file, an OKF bundle, or a rendered export based on the user's intended result. Present the intended destination and use a preview for overwrites, linked write-back, or changes across several files.
6. **Apply the approved version.** Send the operation ID and expected versions. If the file, library, or scope changed, refresh and show the updated diff. When a run is interrupted, check the operation receipt before retrying.
7. **Report the actual outcome.** Read the tool return status. Link created files and graph objects, identify the saved revision and any partial results, and distinguish the generated export from its source.

Example sequence for a researched brief published to Word and Markdown

```text
calmmd_status -> calmmd_list_roots -> calmmd_search -> calmmd_read_document
              -> okf_search -> okf_read
              -> gossamer_web_search -> gossamer_inspect_html_page
              -> calmmd_library_create -> calmmd_library_write_back (preview/apply)
              -> calmmd_export_docx -> report confirmed outputs and sources
```

## 8. Implementation sequence and checks

| Phase | Work | Acceptance |
| --- | --- | --- |
| 0. Inventory and contract | Freeze the resolved versions. Generate a coverage matrix from CalmMD MCP, the pinned OKFGraph contract, and Gossamer's tool schema. Agree on stable names, aliases, permission metadata, and common result types. | Every discovered tool maps to a named adapter or a documented user-driven Library action. Upstream version drift fails the coverage test with the changed tool names. |
| 1. Core workspace tools | Extract shared operations from MCP and Research wrappers. Add open-root listing, live-aware listing/search, bounded structured readers, and edit previews. | Multi-root fixture with duplicate filenames, a dirty tab, unopened Markdown and Office files, and a closed-root race behaves correctly across Research and MCP. |
| 2. Graph reads and writes | Bind to the existing Library owner. Implement typed graph tools, scoped import/export, revision checks, and jobs. Wait for the compatible OKFGraph build before validating format-53 databases. | A disposable graph accepts public operations, returns typed errors for unsupported lanes, and publishes a concept and bundle without changing an unrelated root. |
| 3. Linked write-back | Add preview, conflict review, operation journal, staged writes, and source mapping updates. | Simulate a crash between file publication and mapping update. Recovery rebuilds the receipt or reports divergence. An intervening editor or external change produces a conflict. |
| 4. Export formats | Move Office encoding into shared core and register the aggregator and named aliases. Add artifact handles and consistent receipt UI. | Generate each format from the same unsaved Markdown snapshot. Verify output can be reopened, contains expected content, and respects collision and asset rules. |
| 5. Complete Gossamer | Register the remaining upstream operations and provider configuration. Use cached/rate-limited services and deterministic fixtures. | Exercise each schema using fixtures. Cover redirect validation, public/private separation, robots refusal, timeout, output caps, withheld egress, and cancellation. Do a separate opt-in live smoke test against public sources. |
| 6. Tool discovery and skill | Publish the registry, capability-family presentation, review and progress UI, and the Research skill. | Run an end-to-end task that reads a live tab, searches the graph and web, publishes a Markdown report, and produces PDF and DOCX. Verify the activity stream and citations survive reopening the chat. |

Use temporary roots and databases for mutation tests. Test direct Research and MCP entry points with the same fixtures. Include a case for cancellation after actual effect, a case for duplicated retries across app instances, and a case for switching Space or Library during a run. Test Windows junctions, UNC and case aliases, Linux and macOS symlinks, and mixed line endings. Verify the ordinary CalmMD build and the Research-enabled build separately. Release each capability family when its scoped integration tests and complete workflow pass.
