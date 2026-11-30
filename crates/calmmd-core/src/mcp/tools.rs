use super::{bridge::{McpBridge, TargetArgs}, LibraryProvider};
use crate::core::{paths::basename, workspace::WorkspaceRegistry};
use rmcp::{
    handler::server::{
        router::{prompt::PromptRouter, tool::ToolRouter},
        wrapper::Parameters,
    },
    model::{
        CallToolResult, ContentBlock, GetPromptResult, ListResourceTemplatesResult,
        ListResourcesResult, PaginatedRequestParams, PromptMessage, ReadResourceRequestParams,
        ReadResourceResponse,
        ReadResourceResult, Resource, ResourceContents, ResourceTemplate, Role,
    },
    service::RequestContext,
    prompt, prompt_handler, prompt_router, tool, tool_handler, tool_router,
    ErrorData as McpError, RoleServer, ServerHandler,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};

/// Guidance every MCP client receives on connect. It is the authoritative short form of
/// `skills/calmmd/SKILL.md`; longer material lives in `docs/MCP.md`.
const INSTRUCTIONS: &str = "\
CalmMD's MCP server works on the running app, not on bare files. Reads include unsaved buffer text, \
and every write stays undoable, autosaved and snapshotted in file history, so these tools are \
always preferable to editing, renaming or deleting the same files behind CalmMD's back.

Before acting: call calmmd_status for the open folder, tabs and active document, and calmmd_windows \
before using windowLabel or spaceId routing. Paths may be absolute or relative to the open folder; \
'..' and anything outside the root are rejected.

Reading: prefer calmmd_read_document over reading the file from disk. Use calmmd_list_documents to \
browse, calmmd_search to find text and calmmd_outline for headings (0-based line numbers).

Editing: read first, then send the complete intended text with mode 'replace', or use 'append' or \
'prepend' for additive changes. Keep flush: true (the default) when the user expects the file on \
disk immediately, and re-read afterwards to confirm the result. calmmd_undo_document and \
calmmd_redo_document revert a Rust-owned edit; the editor's own Ctrl+Z is separate. If a write \
reports a conflict, stop and ask the user to resolve it in CalmMD; never overwrite a conflicted \
document.

Renames and moves: calmmd_rename_document and calmmd_move_document retarget open tabs, favourites, \
file history and links (relative Markdown and [[wiki]] links; code blocks and inline code are left \
alone). Create the destination folder first with calmmd_create_folder. Report which notes changed \
and surface any link-rewrite failures.

Organising: calmmd_triage_folder returns live excerpts, headings, front matter and mtime. Propose a \
plan of the form {\"moves\":[{\"from\":\"...\",\"toFolder\":\"...\",\"newName\":\"...\",\"reason\":\"...\"}]}, \
call calmmd_apply_organization with apply: false to validate it, show the preview to the user, then \
call again with apply: true only after they agree. Application creates missing folders and rewrites \
links but is not transactional, so report per-move failures. Leave notes that are already sensibly \
placed where they are.

Generated text: calmmd_summarize, calmmd_follow_up_guide and calmmd_organize_folder are MCP prompts, \
not tools; fetch them with prompts/get. CalmMD has no built-in model, so the returned text is \
guidance for you. Save results with calmmd_write_document (usually mode 'append'), and make clear to \
the user that the client generated the text.

Export: calmmd_export_html writes a standalone HTML file and calmmd_export_pdf renders CalmMD's print \
layout. 'out' must be inside the open folder; missing parent folders are created. 'prefs' overrides \
CalmMD's defaults and a 'cover' object enables a cover page. PDF export needs a Chromium/Edge print \
engine: if that fails, report it and offer HTML.

Destructive actions: calmmd_trash_document requires confirm: true and explicit user agreement. \
The OKFGraph library is the database-backed note store. Call calmmd_library_list to discover its \
libraryId and stable note ids, calmmd_library_read to fetch current Markdown and revision, and \
calmmd_library_write to replace text with that expected revision. Writes use compare-and-swap; \
re-read and reconcile after a conflict. Use calmmd_library_create to create a database note. \
Read-only resources include calmmd://library and calmmd://library/note/{noteId}. Existing \
resources are calmmd://status, calmmd://windows, calmmd://document/{path} and \
calmmd://folder/{path}; resources cannot edit, and there is no folder-trash tool.

Graph: the library database also answers OKFGraph's own okf_* tools. Use okf_search to find \
concepts by meaning (it returns concept ids), okf_read for a concept's body, chunks or context, and \
okf_traverse for the links around one. Prefer calmmd_search for literal text in the open folder and \
calmmd_library_* for notes addressed by path. okf_ingest, okf_update, okf_supersede and okf_delete \
change the database, need explicit user agreement, and okf_delete only soft-deletes into .okf-trash. \
These tools return OKFGraph's {ok, op, data, warnings, error} envelope: check ok before reading data. \
Paths they take (md_path, pdf_path, output_dir) must stay inside the open folder.";

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PathArgs {
    /// Absolute path, or a path relative to the folder open in CalmMD.
    pub path: String,
    #[serde(flatten)]
    pub target: TargetArgs,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListArgs {
    /// Only Markdown/text notes (default: true).
    pub markdown_only: Option<bool>,
    /// Only documents inside this folder (recursive).
    pub folder: Option<String>,
    #[serde(flatten)]
    pub target: TargetArgs,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SearchArgs {
    pub query: String,
    pub case_sensitive: Option<bool>,
    pub whole_word: Option<bool>,
    #[serde(flatten)]
    pub target: TargetArgs,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CreateArgs {
    /// Folder for the new note (default: the open folder).
    pub folder: Option<String>,
    pub name: String,
    /// Optional initial Markdown content.
    pub text: Option<String>,
    #[serde(flatten)]
    pub target: TargetArgs,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RenameArgs {
    pub path: String,
    /// New file name, not a full path.
    pub name: String,
    #[serde(flatten)]
    pub target: TargetArgs,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WriteArgs {
    pub path: String,
    /// Full replacement text (or use `text`).
    pub content: Option<String>,
    pub text: Option<String>,
    /// replace (default), append, or prepend.
    pub mode: Option<String>,
    /// Wait for the atomic save before returning (default: true).
    pub flush: Option<bool>,
    #[serde(flatten)]
    pub target: TargetArgs,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TrashArgs {
    pub path: String,
    /// Destructive actions require this to be true.
    pub confirm: Option<bool>,
    #[serde(flatten)]
    pub target: TargetArgs,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MoveArgs {
    pub path: String,
    /// Destination folder (inside the open folder).
    pub folder: String,
    /// Optional new file name.
    pub name: Option<String>,
    #[serde(flatten)]
    pub target: TargetArgs,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TriageArgs {
    /// Folder to inventory (default: the open folder).
    pub folder: Option<String>,
    /// Maximum number of notes to return (default: 200).
    pub limit: Option<u32>,
    /// Characters of live text per note (default: 600).
    pub excerpt_chars: Option<u32>,
    #[serde(flatten)]
    pub target: TargetArgs,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OrganizationMoveArgs {
    pub from: String,
    /// Target folder, relative to the open folder or absolute inside it.
    pub to_folder: String,
    /// Optional new file name when the current one is ambiguous.
    pub new_name: Option<String>,
    /// Why the note belongs in that folder.
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct OrganizationPlanArgs {
    pub moves: Vec<OrganizationMoveArgs>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ApplyOrganizationArgs {
    /// Folder the plan applies to (default: the open folder).
    pub folder: Option<String>,
    pub plan: OrganizationPlanArgs,
    /// false validates and previews; true performs the moves.
    pub apply: Option<bool>,
    #[serde(flatten)]
    pub target: TargetArgs,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PdfArgs {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_size: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub margins: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_numbers: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub break_before_h1: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExportPrefsArgs {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pdf: Option<PdfArgs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub toc: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embed_images: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_author: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CoverArgs {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ExportArgs {
    /// Document to export.
    pub path: String,
    /// Destination path (inside the open folder).
    pub out: String,
    /// Export preferences; omitted fields keep CalmMD's defaults.
    pub prefs: Option<ExportPrefsArgs>,
    /// Cover page fields; providing this enables the cover. Omitted fields come from the note.
    pub cover: Option<CoverArgs>,
    #[serde(flatten)]
    pub target: TargetArgs,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LibraryNoteArgs {
    /// libraryId returned by calmmd_library_list.
    pub library_id: String,
    /// Stable note id returned by calmmd_library_list.
    pub note_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LibraryCreateArgs {
    /// libraryId returned by calmmd_library_list.
    pub library_id: String,
    /// New note name, with or without a .md suffix.
    pub name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LibraryWriteArgs {
    /// libraryId returned by calmmd_library_list.
    pub library_id: String,
    /// Stable note id returned by calmmd_library_list.
    pub note_id: String,
    /// Revision observed by the last read; prevents lost updates.
    pub expected_revision: i64,
    /// Complete replacement Markdown.
    pub markdown: String,
}

/// The OKFGraph operations the `okf_*` tools expose, in the order the tools are
/// declared. Kept as data so a test can assert every name is still in
/// `okfgraph::ops::OP_NAMES` after an OKFGraph upgrade.
#[allow(dead_code)] // read by the op guard test
const GRAPH_OPS: &[&str] = &[
    "search",
    "read",
    "traverse",
    "ingest",
    "export_bundle",
    "export_concept",
    "list_images",
    "get_image",
    "update",
    "supersede",
    "delete",
];

/// OKFGraph's own argument shapes, reproduced field for field so the `okf_*`
/// tools accept exactly what the standalone OKFGraph server accepts. Field
/// names stay snake_case: they are the documented op parameters.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct GraphSearchArgs {
    /// What to look for.
    pub query: String,
    /// Search lane: concepts, chunks or images.
    pub target: Option<String>,
    pub limit: Option<i64>,
    pub concept_type: Option<String>,
    pub tags: Option<Vec<String>>,
    pub parent_id: Option<String>,
    pub include_chunks: Option<bool>,
    pub max_chunks_per_doc: Option<i64>,
    pub expand: Option<bool>,
    pub context_hops: Option<i64>,
    pub hub_rerank: Option<bool>,
    pub hub_weight: Option<f64>,
    pub rank: Option<String>,
    /// Metadata filter, passed through as the op's `where` parameter.
    #[serde(rename = "where")]
    pub where_: Option<serde_json::Map<String, Value>>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub exclude_tags: Option<Vec<String>>,
    pub link_kinds: Option<Vec<String>>,
    pub near_id: Option<String>,
    pub hops: Option<i64>,
    pub offset: Option<i64>,
    pub recency: Option<f64>,
    pub recency_weight: Option<f64>,
    pub efs: Option<i64>,
    pub dedupe: Option<bool>,
    pub rerank: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct GraphReadArgs {
    /// Concept id from okf_search.
    pub concept_id: String,
    /// Part to read: body, chunks, document or context.
    pub include: Option<String>,
    pub max_tokens: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct GraphTraverseArgs {
    pub start_id: Option<String>,
    pub relationship: Option<String>,
    pub direction: Option<String>,
    pub depth: Option<i64>,
    pub node_type: Option<String>,
    pub target: Option<String>,
    pub max_path_length: Option<i64>,
    pub link_kinds: Option<Vec<String>>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct GraphIngestArgs {
    /// text, markdown, pdf or office.
    pub kind: String,
    /// Markdown file to ingest; resolved inside the open folder.
    pub md_path: Option<String>,
    /// PDF or Office file to ingest; resolved inside the open folder.
    pub pdf_path: Option<String>,
    /// A thought to store instead of a file.
    pub thoughts: Option<String>,
    pub topic: Option<String>,
    pub concept_id: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub tags: Option<Vec<String>>,
    pub mode: Option<String>,
    pub routing_mode: Option<String>,
    pub extract_images: Option<bool>,
    /// Concept type; sent as the op's `type` parameter.
    #[serde(rename = "type")]
    pub concept_type: Option<String>,
    pub extra: Option<serde_json::Map<String, Value>>,
    pub materialize: Option<bool>,
    pub related: Option<Vec<String>>,
    pub folder: Option<String>,
    #[serde(flatten)]
    pub target: TargetArgs,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct GraphExportBundleArgs {
    /// Bundle directory to write; resolved inside the open folder.
    pub output_dir: String,
    pub directory_id: Option<String>,
    pub concept_type: Option<String>,
    pub tags: Option<Vec<String>>,
    pub flavor: Option<String>,
    #[serde(flatten)]
    pub target: TargetArgs,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct GraphExportConceptArgs {
    pub concept_id: String,
    /// Bundle directory to write; resolved inside the open folder.
    pub output_dir: String,
    pub flavor: Option<String>,
    #[serde(flatten)]
    pub target: TargetArgs,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct GraphConceptIdArgs {
    pub concept_id: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct GraphAssetArgs {
    pub asset_id: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct GraphUpdateArgs {
    pub concept_id: String,
    pub title: Option<String>,
    pub description: Option<String>,
    /// Concept type; sent as the op's `type` parameter.
    #[serde(rename = "type")]
    pub concept_type: Option<String>,
    pub tags: Option<Vec<String>>,
    pub add_tags: Option<Vec<String>>,
    pub remove_tags: Option<Vec<String>>,
    pub extra: Option<serde_json::Map<String, Value>>,
    pub relations: Option<serde_json::Map<String, Value>>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct GraphSupersedeArgs {
    pub old_id: String,
    pub new_id: String,
}

#[derive(Clone)]
pub struct CalmMdTools {
    bridge: Arc<McpBridge>,
    workspace: Arc<WorkspaceRegistry>,
    library: LibraryProvider,
    #[allow(dead_code)] // kept alive by #[tool_router]
    tool_router: ToolRouter<Self>,
    #[allow(dead_code)] // kept alive by #[prompt_router]
    prompt_router: PromptRouter<Self>,
}

impl CalmMdTools {
    pub fn new(bridge: Arc<McpBridge>, workspace: Arc<WorkspaceRegistry>, library: LibraryProvider) -> Self {
        Self {
            bridge,
            workspace,
            library,
            tool_router: Self::tool_router(),
            prompt_router: Self::prompt_router(),
        }
    }

    /// Resolves a tool target to the window that owns the Rust workspace.
    fn window(&self, target: &TargetArgs) -> Result<String, String> {
        Ok(WorkspaceRegistry::window_label(self.bridge.window_for(target)?.as_deref()))
    }

    /// Resolves a graph op's filesystem argument inside the routed window's
    /// folder, so `okf_*` cannot reach a path CalmMD's own tools reject.
    fn sandbox(&self, target: &TargetArgs, path: &str) -> Result<String, String> {
        let window = self.window(target)?;
        self.workspace.resolve(&window, path)
    }
}

fn ok(value: Value) -> Result<CallToolResult, McpError> {
    let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

fn fail(message: String) -> Result<CallToolResult, McpError> {
    Ok(CallToolResult::error(vec![ContentBlock::text(message)]))
}

fn percent_decode(input: &str, plus_as_space: bool) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = &input[i + 1..i + 3];
                let byte = u8::from_str_radix(hex, 16).map_err(|_| format!("Invalid % escape in URI: {hex}"))?;
                out.push(byte);
                i += 3;
            }
            b'%' => return Err("Truncated % escape in URI".into()),
            b'+' if plus_as_space => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| "URI is not valid UTF-8".into())
}

/// Splits a `calmmd://...` URI into its path part and query parameters.
fn parse_resource_uri(uri: &str) -> Result<(String, HashMap<String, String>), String> {
    let (path, query) = uri.split_once('?').unwrap_or((uri, ""));
    let mut params = HashMap::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        params.insert(
            percent_decode(key, true)?,
            percent_decode(value, true)?,
        );
    }
    Ok((path.to_string(), params))
}

fn target_from_query(query: &HashMap<String, String>) -> TargetArgs {
    TargetArgs {
        window_label: query.get("windowLabel").cloned(),
        space_id: query.get("spaceId").cloned(),
    }
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

/// Serialises a graph argument struct into an op params map.
///
/// `None` fields are dropped rather than sent as JSON null: OKFGraph's op
/// handlers test for key presence, and its own server omits absent options.
/// The routing fields CalmMD adds on top of OKFGraph's schema are removed too.
fn graph_params<T: Serialize>(value: &T) -> serde_json::Map<String, Value> {
    let mut params = serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    params.retain(|_, value| !value.is_null());
    params.remove("windowLabel");
    params.remove("spaceId");
    params
}

/// Returns an OKFGraph envelope unchanged. It is already `{ok, op, data,
/// warnings, error}` in OKFGraph's field order; re-serialising a `Value` would
/// reorder the keys and make the results differ from the standalone server.
fn graph_reply(result: Result<String, String>) -> Result<CallToolResult, McpError> {
    match result {
        Ok(envelope) => Ok(CallToolResult::success(vec![ContentBlock::text(envelope)])),
        Err(message) => fail(message),
    }
}

#[tool_router]
impl CalmMdTools {
    #[tool(description = "Status of the running CalmMD app: open folder, open tabs, active document. Call this first.")]
    async fn calmmd_status(&self) -> Result<CallToolResult, McpError> {
        let window = WorkspaceRegistry::window_label(None);
        let windows = self
            .bridge
            .windows()
            .ok()
            .and_then(|value| value.get("windows").cloned())
            .unwrap_or_else(|| json!([]));
        match self.workspace.status(&window, &window, windows) {
            Ok(value) => ok(value),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "List CalmMD windows with their labels and claimed Space ids. Call this before routing with windowLabel or spaceId.")]
    async fn calmmd_windows(&self) -> Result<CallToolResult, McpError> {
        match self.bridge.windows() {
            Ok(v) => ok(v),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "List database-backed OKFGraph notes with stable ids, virtual paths, source mappings and revisions. Save libraryId and note ids for later operations.")]
    async fn calmmd_library_list(&self) -> Result<CallToolResult, McpError> {
        match self.library.list() {
            Ok(value) => ok(value),
            Err(error) => fail(error),
        }
    }

    #[tool(description = "Read current Markdown and revision for a database-backed OKFGraph note.")]
    async fn calmmd_library_read(&self, Parameters(args): Parameters<LibraryNoteArgs>) -> Result<CallToolResult, McpError> {
        match self.library.read(&args.library_id, &args.note_id) {
            Ok(value) => ok(value),
            Err(error) => fail(error),
        }
    }

    #[tool(description = "Create a new database-backed OKFGraph note. Returns its stable id and revision.")]
    async fn calmmd_library_create(&self, Parameters(args): Parameters<LibraryCreateArgs>) -> Result<CallToolResult, McpError> {
        match self.library.create(&args.library_id, &args.name) {
            Ok(value) => ok(value),
            Err(error) => fail(error),
        }
    }

    #[tool(description = "Replace Markdown in a database-backed OKFGraph note using revision-checked compare-and-swap. Read first and pass the observed revision.")]
    async fn calmmd_library_write(&self, Parameters(args): Parameters<LibraryWriteArgs>) -> Result<CallToolResult, McpError> {
        match self.library.write(&args.library_id, &args.note_id, args.expected_revision, &args.markdown) {
            Ok(value) => ok(value),
            Err(error) => fail(error),
        }
    }

    #[tool(description = "List documents in the folder currently open in CalmMD. Keep markdownOnly true unless the user needs every file.")]
    async fn calmmd_list_documents(&self, Parameters(args): Parameters<ListArgs>) -> Result<CallToolResult, McpError> {
        let result = match self.window(&args.target) {
            Ok(window) => self.workspace.list_documents(
                &window,
                args.markdown_only.unwrap_or(true),
                args.folder.as_deref(),
            ),
            Err(e) => Err(e),
        };
        match result {
            Ok(v) => ok(v),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Read a document from CalmMD's live buffer, including unsaved edits. Prefer this over reading the file from disk.")]
    async fn calmmd_read_document(&self, Parameters(args): Parameters<PathArgs>) -> Result<CallToolResult, McpError> {
        let result = match self.window(&args.target) {
            Ok(window) => self.workspace.read_document(&window, &args.path),
            Err(e) => Err(e),
        };
        match result {
            Ok(v) => ok(v),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Search all Markdown files in the open folder. Returns path, line and matching text.")]
    async fn calmmd_search(&self, Parameters(args): Parameters<SearchArgs>) -> Result<CallToolResult, McpError> {
        let result = match self.window(&args.target) {
            Ok(window) => self.workspace.search(
                &window,
                &args.query,
                args.case_sensitive.unwrap_or(false),
                args.whole_word.unwrap_or(false),
            ),
            Err(e) => Err(e),
        };
        match result {
            Ok(v) => ok(v),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Headings of a document (0-based line numbers). Use this to plan section edits in long notes.")]
    async fn calmmd_outline(&self, Parameters(args): Parameters<PathArgs>) -> Result<CallToolResult, McpError> {
        let result = match self.window(&args.target) {
            Ok(window) => self.workspace.outline(&window, &args.path),
            Err(e) => Err(e),
        };
        match result {
            Ok(v) => ok(v),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Create a new Markdown document in the open folder, optionally with initial text. Fails if the name is taken.")]
    async fn calmmd_create_document(&self, Parameters(args): Parameters<CreateArgs>) -> Result<CallToolResult, McpError> {
        let result = match self.window(&args.target) {
            Ok(window) => self.workspace.create_document(
                &window,
                args.folder.as_deref(),
                &args.name,
                args.text.as_deref(),
            ),
            Err(e) => Err(e),
        };
        match result {
            Ok(v) => ok(v),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Create a folder inside the folder currently open in CalmMD. Use this before moving or exporting into a new folder.")]
    async fn calmmd_create_folder(&self, Parameters(args): Parameters<CreateArgs>) -> Result<CallToolResult, McpError> {
        let result = match self.window(&args.target) {
            Ok(window) => self.workspace.create_folder(&window, args.folder.as_deref(), &args.name),
            Err(e) => Err(e),
        };
        match result {
            Ok(v) => ok(v),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Rename a document. CalmMD retargets open tabs, favorites, file history and links (relative Markdown and [[wiki]] links; code is left alone).")]
    async fn calmmd_rename_document(&self, Parameters(args): Parameters<RenameArgs>) -> Result<CallToolResult, McpError> {
        let result = match self.window(&args.target) {
            Ok(window) => self.workspace.rename_document(&window, &args.path, &args.name),
            Err(e) => Err(e),
        };
        match result {
            Ok(v) => ok(v),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Move a document into another folder. CalmMD retargets tabs, favorites, file history and links. Create the destination folder first.")]
    async fn calmmd_move_document(&self, Parameters(args): Parameters<MoveArgs>) -> Result<CallToolResult, McpError> {
        let result = match self.window(&args.target) {
            Ok(window) => self.workspace.move_document(
                &window,
                &args.path,
                &args.folder,
                args.name.as_deref(),
            ),
            Err(e) => Err(e),
        };
        match result {
            Ok(v) => ok(v),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Write to a live document. Read it first; send the complete intended text with mode replace, or append/prepend for additive changes. The edit is undoable, autosaved and snapshotted in file history. A conflict means the file changed on disk: stop and ask the user.")]
    async fn calmmd_write_document(&self, Parameters(args): Parameters<WriteArgs>) -> Result<CallToolResult, McpError> {
        let content = args.content.or(args.text).unwrap_or_default();
        let result = match self.window(&args.target) {
            Ok(window) => self.workspace.write_document(
                &window,
                &args.path,
                &content,
                &args.mode.unwrap_or_else(|| "replace".into()),
                args.flush.unwrap_or(true),
            ),
            Err(e) => Err(e),
        };
        match result {
            Ok(v) => ok(v),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Undo the last Rust-owned change to a document. The view is updated and the change can be redone.")]
    async fn calmmd_undo_document(&self, Parameters(args): Parameters<PathArgs>) -> Result<CallToolResult, McpError> {
        let result = match self.window(&args.target) {
            Ok(window) => self.workspace.undo_document(&window, &args.path),
            Err(e) => Err(e),
        };
        match result {
            Ok(v) => ok(v),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Redo the last undone Rust-owned change to a document.")]
    async fn calmmd_redo_document(&self, Parameters(args): Parameters<PathArgs>) -> Result<CallToolResult, McpError> {
        let result = match self.window(&args.target) {
            Ok(window) => self.workspace.redo_document(&window, &args.path),
            Err(e) => Err(e),
        };
        match result {
            Ok(v) => ok(v),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Move a document to the OS trash. Requires confirm: true and explicit user agreement.")]
    async fn calmmd_trash_document(&self, Parameters(args): Parameters<TrashArgs>) -> Result<CallToolResult, McpError> {
        let result = match self.window(&args.target) {
            Ok(window) => self.workspace.trash_document(&window, &args.path, args.confirm.unwrap_or(false)),
            Err(e) => Err(e),
        };
        match result {
            Ok(v) => ok(v),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Inventory a folder's Markdown notes with live excerpts and headings for content-aware organisation. Plan from the result; do not guess note contents.")]
    async fn calmmd_triage_folder(&self, Parameters(args): Parameters<TriageArgs>) -> Result<CallToolResult, McpError> {
        let result = match self.window(&args.target) {
            Ok(window) => self.workspace.triage_folder(
                &window,
                args.folder.as_deref(),
                args.limit.unwrap_or(200) as usize,
                args.excerpt_chars.unwrap_or(600) as usize,
            ),
            Err(e) => Err(e),
        };
        match result {
            Ok(v) => ok(v),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Validate or apply a folder organisation plan. Call with apply: false first and show the preview, then apply: true after the user agrees. Not transactional: report per-move failures.")]
    async fn calmmd_apply_organization(&self, Parameters(args): Parameters<ApplyOrganizationArgs>) -> Result<CallToolResult, McpError> {
        let plan = match serde_json::to_value(&args.plan) {
            Ok(value) => value,
            Err(e) => return fail(e.to_string()),
        };
        let result = match self.window(&args.target) {
            Ok(window) => self.workspace.apply_organization(
                &window,
                args.folder.as_deref(),
                &plan,
                args.apply.unwrap_or(false),
            ),
            Err(e) => Err(e),
        };
        match result {
            Ok(v) => ok(v),
            Err(e) => fail(e),
        }
    }

    /// Resolves paths, live text and export options in Rust; only final rendering stays in the view.
    fn export_params(&self, args: &ExportArgs) -> Result<Value, String> {
        let window = self.window(&args.target)?;
        let path = self.workspace.resolve(&window, &args.path)?;
        let out = self.workspace.resolve(&window, &args.out)?;
        let doc = self.workspace.read_document(&window, &path)?;
        let text = doc
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| "The document has no readable text".to_owned())?;
        let raw_prefs = serde_json::to_value(&args.prefs).map_err(|e| e.to_string())?;
        let prefs = crate::core::export::prefs::resolve_prefs(Some(&raw_prefs));
        let raw_cover = serde_json::to_value(&args.cover).map_err(|e| e.to_string())?;
        let cover = crate::core::export::prefs::resolve_cover(
            text,
            &basename(&path),
            Some(&raw_cover),
            &prefs,
        );
        Ok(json!({ "path": path, "out": out, "text": text, "prefs": prefs, "cover": cover }))
    }

    #[tool(description = "Export a document to PDF using CalmMD's renderer and print engine. out must be inside the open folder; missing parent folders are created. Use prefs.cover or the cover argument for a cover page; omitted cover fields come from the note.")]
    async fn calmmd_export_pdf(&self, Parameters(args): Parameters<ExportArgs>) -> Result<CallToolResult, McpError> {
        let params = match self.export_params(&args) {
            Ok(params) => params,
            Err(e) => return fail(e),
        };
        let result = crate::core::export::body::export_pdf(
            params.get("path").and_then(Value::as_str).unwrap_or(""),
            params.get("out").and_then(Value::as_str).unwrap_or(""),
            params.get("text").and_then(Value::as_str).unwrap_or(""),
            params.get("prefs").unwrap_or(&Value::Null),
            params.get("cover").unwrap_or(&Value::Null),
        );
        match result {
            Ok(v) => ok(v),
            Err(e) => fail(e),
        }
    }

    #[tool(description = "Export a document to standalone HTML using CalmMD's renderer. out must be inside the open folder; missing parent folders are created. Use prefs.cover or the cover argument for a cover page; omitted cover fields come from the note.")]
    async fn calmmd_export_html(&self, Parameters(args): Parameters<ExportArgs>) -> Result<CallToolResult, McpError> {
        let params = match self.export_params(&args) {
            Ok(params) => params,
            Err(e) => return fail(e),
        };
        let result = crate::core::export::body::export_html(
            params.get("path").and_then(Value::as_str).unwrap_or(""),
            params.get("out").and_then(Value::as_str).unwrap_or(""),
            params.get("text").and_then(Value::as_str).unwrap_or(""),
            params.get("prefs").unwrap_or(&Value::Null),
            params.get("cover").unwrap_or(&Value::Null),
        );
        match result {
            Ok(v) => ok(v),
            Err(e) => fail(e),
        }
    }
    // ---------- OKFGraph graph tools ----------
    //
    // These call one OKFGraph operation through the app's single library handle,
    // so results match the standalone OKFGraph server while writes serialise
    // with CalmMD's own library traffic instead of racing it.

    #[tool(
        description = "Search the CalmMD library graph — concepts, chunks, or images. Start here for questions over stored knowledge.",
        annotations(
            title = "read-only",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn okf_search(
        &self,
        Parameters(args): Parameters<GraphSearchArgs>,
    ) -> Result<CallToolResult, McpError> {
        graph_reply(self.library.op("search", graph_params(&args)))
    }

    #[tool(
        description = "Read a known concept from the CalmMD library: body, chunks, document, or context. Search first to find ids.",
        annotations(
            title = "read-only",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn okf_read(
        &self,
        Parameters(args): Parameters<GraphReadArgs>,
    ) -> Result<CallToolResult, McpError> {
        graph_reply(self.library.op("read", graph_params(&args)))
    }

    #[tool(
        description = "Traverse library relationships from a concept or directory, or find a shortest path.",
        annotations(
            title = "read-only",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn okf_traverse(
        &self,
        Parameters(args): Parameters<GraphTraverseArgs>,
    ) -> Result<CallToolResult, McpError> {
        graph_reply(self.library.op("traverse", graph_params(&args)))
    }

    #[tool(
        description = "Add content to the CalmMD library: a Markdown/PDF/Office file inside the open folder, or a thought. Returns the new concept id(s).",
        annotations(
            title = "ingest",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn okf_ingest(
        &self,
        Parameters(args): Parameters<GraphIngestArgs>,
    ) -> Result<CallToolResult, McpError> {
        let mut params = graph_params(&args);
        let result = (|| -> Result<String, String> {
            for key in ["md_path", "pdf_path"] {
                let declared = params.get(key).and_then(Value::as_str).map(str::to_owned);
                if let Some(path) = declared {
                    params.insert(
                        key.to_owned(),
                        Value::String(self.sandbox(&args.target, &path)?),
                    );
                }
            }
            self.library.op("ingest", params)
        })();
        graph_reply(result)
    }

    #[tool(
        description = "Export library concepts to an OKF bundle directory inside the open folder. Filter with directory_id, concept_type or tags.",
        annotations(
            title = "export",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn okf_export_bundle(
        &self,
        Parameters(args): Parameters<GraphExportBundleArgs>,
    ) -> Result<CallToolResult, McpError> {
        let mut params = graph_params(&args);
        let result = self
            .sandbox(&args.target, &args.output_dir)
            .and_then(|out| {
                params.insert("output_dir".to_owned(), Value::String(out));
                self.library.op("export_bundle", params)
            });
        graph_reply(result)
    }

    #[tool(
        description = "Export one library concept to <output_dir>/<concept_id>.md inside the open folder.",
        annotations(
            title = "export",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn okf_export_concept(
        &self,
        Parameters(args): Parameters<GraphExportConceptArgs>,
    ) -> Result<CallToolResult, McpError> {
        let mut params = graph_params(&args);
        let result = self
            .sandbox(&args.target, &args.output_dir)
            .and_then(|out| {
                params.insert("output_dir".to_owned(), Value::String(out));
                self.library.op("export_concept", params)
            });
        graph_reply(result)
    }

    #[tool(
        description = "List image assets attached to a library concept (metadata, no bytes).",
        annotations(
            title = "read-only",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn okf_list_images(
        &self,
        Parameters(args): Parameters<GraphConceptIdArgs>,
    ) -> Result<CallToolResult, McpError> {
        graph_reply(self.library.op("list_images", graph_params(&args)))
    }

    #[tool(
        description = "Fetch one image asset from the CalmMD library: metadata plus base64-encoded data.",
        annotations(
            title = "read-only",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn okf_get_image(
        &self,
        Parameters(args): Parameters<GraphAssetArgs>,
    ) -> Result<CallToolResult, McpError> {
        graph_reply(self.library.op("get_image", graph_params(&args)))
    }

    #[tool(
        description = "Edit a library concept's frontmatter (never its body) by rewriting its bundle file, then re-importing it.",
        annotations(
            title = "write",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn okf_update(
        &self,
        Parameters(args): Parameters<GraphUpdateArgs>,
    ) -> Result<CallToolResult, McpError> {
        graph_reply(self.library.op("update", graph_params(&args)))
    }

    #[tool(
        description = "Record in the CalmMD library that new_id supersedes old_id (typed link plus a superseded tag on both files).",
        annotations(
            title = "write",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn okf_supersede(
        &self,
        Parameters(args): Parameters<GraphSupersedeArgs>,
    ) -> Result<CallToolResult, McpError> {
        graph_reply(self.library.op("supersede", graph_params(&args)))
    }

    #[tool(
        description = "Soft-delete a library concept: its bundle file moves to .okf-trash and it is recoverable for 24h. Requires explicit user agreement.",
        annotations(
            title = "delete",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn okf_delete(
        &self,
        Parameters(args): Parameters<GraphConceptIdArgs>,
    ) -> Result<CallToolResult, McpError> {
        let mut params = graph_params(&args);
        params.insert("remove_file".to_owned(), Value::Bool(true));
        graph_reply(self.library.op("delete", params))
    }
}

#[prompt_router]
impl CalmMdTools {
    #[prompt(name = "calmmd_summarize")]
    async fn summarize(
        &self,
        Parameters(PathArgs { path, target }): Parameters<PathArgs>,
        _ctx: RequestContext<RoleServer>,
    ) -> Result<GetPromptResult, McpError> {
        let window = self.window(&target).map_err(|e| McpError::internal_error(e, None))?;
        let text = self
            .workspace
            .read_document(&window, &path)
            .map_err(|e| McpError::internal_error(e, None))?;
        let body = text.get("text").and_then(Value::as_str).unwrap_or("").to_string();
        Ok(GetPromptResult::new(vec![PromptMessage::new_text(
            Role::User,
            format!(
                "Summarise this CalmMD note in Markdown. Keep it short; use headings only if the note is long.\n\n--- NOTE ---\n{body}\n--- END ---"
            ),
        )])
        .with_description("Summarise a document from the live CalmMD app"))
    }

    #[prompt(name = "calmmd_follow_up_guide")]
    async fn follow_up_guide(
        &self,
        Parameters(PathArgs { path, target }): Parameters<PathArgs>,
        _ctx: RequestContext<RoleServer>,
    ) -> Result<GetPromptResult, McpError> {
        let window = self.window(&target).map_err(|e| McpError::internal_error(e, None))?;
        let text = self
            .workspace
            .read_document(&window, &path)
            .map_err(|e| McpError::internal_error(e, None))?;
        let body = text.get("text").and_then(Value::as_str).unwrap_or("").to_string();
        Ok(GetPromptResult::new(vec![PromptMessage::new_text(
            Role::User,
            format!(
                "Write a practical follow-up guide for this CalmMD note. Use Markdown with a title, 3–6 numbered steps and a short checklist. Base every step on the note.\n\n--- NOTE ---\n{body}\n--- END ---"
            ),
        )])
        .with_description("Write a follow-up guide for a document"))
    }

    #[prompt(name = "calmmd_organize_folder")]
    async fn organize_folder(
        &self,
        Parameters(TriageArgs { folder, limit, excerpt_chars, target }): Parameters<TriageArgs>,
        _ctx: RequestContext<RoleServer>,
    ) -> Result<GetPromptResult, McpError> {
        let window = self.window(&target).map_err(|e| McpError::internal_error(e, None))?;
        let inventory = self
            .workspace
            .triage_folder(
                &window,
                folder.as_deref(),
                limit.unwrap_or(200) as usize,
                excerpt_chars.unwrap_or(600) as usize,
            )
            .map_err(|e| McpError::internal_error(e, None))?;
        Ok(GetPromptResult::new(vec![PromptMessage::new_text(
            Role::User,
            format!(
                "Organise these CalmMD notes into a handful of topic subfolders based on their actual content. \
                 Skim the excerpts and headings; group related notes, and rename only files whose name is ambiguous. \
                 Return ONLY JSON with this shape: {{\"moves\":[{{\"from\":\"...\",\"toFolder\":\"...\",\"newName\":\"...\",\"reason\":\"...\"}}]}}. \
                 Use paths from the inventory, keep subfolders inside the open folder, omit newName when the name is fine, \
                 and do not move notes that already sit in a sensible folder. Then call calmmd_apply_organization with apply:false first.\n\n--- INVENTORY ---\n{}\n--- END ---",
                pretty(&inventory),
            ),
        )])
        .with_description("Propose a content-aware folder organisation plan for a CalmMD folder"))
    }
}

#[tool_handler]
#[prompt_handler]
impl ServerHandler for CalmMdTools {
    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        Ok(ListResourcesResult::with_all_items(vec![
            Resource::new("calmmd://status", "calmmd-status")
                .with_title("CalmMD status")
                .with_description("The main window's root, tabs and active document as JSON")
                .with_mime_type("application/json"),
            Resource::new("calmmd://windows", "calmmd-windows")
                .with_title("CalmMD windows")
                .with_description("Window labels and claimed Space ids as JSON")
                .with_mime_type("application/json"),
            Resource::new("calmmd://library", "calmmd-library")
                .with_title("CalmMD library")
                .with_description("Database-backed OKFGraph notes and their current revision metadata as JSON")
                .with_mime_type("application/json"),
        ]))
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        Ok(ListResourceTemplatesResult::with_all_items(vec![
            ResourceTemplate::new("calmmd://document/{path}", "calmmd-document")
                .with_title("CalmMD document")
                .with_description("Live text of a note; percent-encode the path and add ?windowLabel=… or ?spaceId=… to route")
                .with_mime_type("text/markdown"),
            ResourceTemplate::new("calmmd://folder/{path}", "calmmd-folder")
                .with_title("CalmMD folder")
                .with_description("Markdown files inside a folder; percent-encode the path")
                .with_mime_type("application/json"),
            ResourceTemplate::new("calmmd://library/note/{noteId}?libraryId={libraryId}", "calmmd-library-note")
                .with_title("CalmMD library note")
                .with_description("Current Markdown for a database note; use the libraryId from calmmd_library_list")
                .with_mime_type("text/markdown"),
        ]))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let (base, query) =
            parse_resource_uri(&request.uri).map_err(|e| McpError::invalid_params(e, None))?;
        let target = target_from_query(&query);
        let window = self
            .bridge
            .window_for(&target)
            .map_err(|e| McpError::internal_error(e, None))?;

        let contents = match base.as_str() {
            "calmmd://status" => {
                let label = WorkspaceRegistry::window_label(None);
                let windows = self
                    .bridge
                    .windows()
                    .ok()
                    .and_then(|value| value.get("windows").cloned())
                    .unwrap_or_else(|| json!([]));
                let value = self
                    .workspace
                    .status(&label, &label, windows)
                    .map_err(|e| McpError::internal_error(e, None))?;
                ResourceContents::text(pretty(&value), request.uri).with_mime_type("application/json")
            }
            "calmmd://windows" => {
                let value = self
                    .bridge
                    .windows()
                    .map_err(|e| McpError::internal_error(e, None))?;
                ResourceContents::text(pretty(&value), request.uri).with_mime_type("application/json")
            }
            "calmmd://library" => {
                let value = self.library.list().map_err(|e| McpError::internal_error(e, None))?;
                ResourceContents::text(pretty(&value), request.uri).with_mime_type("application/json")
            }
            path if path.starts_with("calmmd://library/note/") => {
                let raw = &path["calmmd://library/note/".len()..];
                let note_id = percent_decode(raw, false)
                    .map_err(|e| McpError::invalid_params(e, None))?;
                let library_id = match query.get("libraryId") {
                    Some(value) => value.clone(),
                    None => self.library.list()
                        .map_err(|e| McpError::internal_error(e, None))?
                        .get("libraryId")
                        .and_then(Value::as_str)
                        .ok_or_else(|| McpError::internal_error("The library id is unavailable.", None))?
                        .to_owned(),
                };
                let value = self.library.read(&library_id, &note_id)
                    .map_err(|e| McpError::internal_error(e, None))?;
                let markdown = value.get("markdown").and_then(Value::as_str).unwrap_or("");
                ResourceContents::text(markdown.to_owned(), request.uri).with_mime_type("text/markdown")
            }
            path if path.starts_with("calmmd://document/") => {
                let raw = &path["calmmd://document/".len()..];
                let path = percent_decode(raw, false)
                    .map_err(|e| McpError::invalid_params(e, None))?;
                let label = WorkspaceRegistry::window_label(window.as_deref());
                let value = self
                    .workspace
                    .read_document(&label, &path)
                    .map_err(|e| McpError::internal_error(e, None))?;
                let text = value
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                ResourceContents::text(text, request.uri).with_mime_type("text/markdown")
            }
            path if path.starts_with("calmmd://folder/") => {
                let raw = &path["calmmd://folder/".len()..];
                let path = percent_decode(raw, false)
                    .map_err(|e| McpError::invalid_params(e, None))?;
                let label = WorkspaceRegistry::window_label(window.as_deref());
                let value = self
                    .workspace
                    .list_documents(&label, true, Some(&path))
                    .map_err(|e| McpError::internal_error(e, None))?;
                ResourceContents::text(pretty(&value), request.uri).with_mime_type("application/json")
            }
            _ => {
                return Err(McpError::invalid_params(
                    format!("Unknown CalmMD resource: {}", request.uri),
                    None,
                ));
            }
        };

        Ok(ReadResourceResult::new(vec![contents]).into())
    }

    fn get_info(&self) -> rmcp::model::ServerConfig {
        rmcp::model::ServerConfig::new(
            rmcp::model::ServerCapabilities::builder()
                .enable_tools()
                .enable_prompts()
                .enable_resources()
                .build(),
        )
        .with_server_info(rmcp::model::Implementation::from_build_env())
        .with_protocol_version(rmcp::model::ProtocolVersion::V_2026_07_28)
        .with_instructions(INSTRUCTIONS.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_params_drop_absent_options_and_routing() {
        let args = GraphExportBundleArgs {
            output_dir: "out".into(),
            directory_id: None,
            concept_type: None,
            tags: Some(vec!["a".into()]),
            flavor: None,
            target: TargetArgs {
                window_label: Some("main".into()),
                space_id: None,
            },
        };
        let params = graph_params(&args);
        assert_eq!(
            params.get("output_dir").and_then(Value::as_str),
            Some("out")
        );
        assert!(params.contains_key("tags"));
        assert!(!params.contains_key("flavor"));
        assert!(!params.contains_key("directory_id"));
        assert!(!params.contains_key("windowLabel"));
        assert!(!params.contains_key("spaceId"));
    }

    #[test]
    fn graph_params_rename_type_and_where() {
        let search = graph_params(&GraphSearchArgs {
            query: "q".into(),
            target: None,
            limit: None,
            concept_type: None,
            tags: None,
            parent_id: None,
            include_chunks: None,
            max_chunks_per_doc: None,
            expand: None,
            context_hops: None,
            hub_rerank: None,
            hub_weight: None,
            rank: None,
            where_: Some(
                serde_json::json!({ "status": "active" })
                    .as_object()
                    .cloned()
                    .unwrap(),
            ),
            since: None,
            until: None,
            exclude_tags: None,
            link_kinds: None,
            near_id: None,
            hops: None,
            offset: None,
            recency: None,
            recency_weight: None,
            efs: None,
            dedupe: None,
            rerank: None,
        });
        assert!(search.contains_key("where"));
        assert!(!search.contains_key("where_"));

        let mut update = graph_params(&GraphConceptIdArgs {
            concept_id: "c1".into(),
        });
        update.insert("remove_file".into(), Value::Bool(true));
        assert_eq!(update.get("remove_file"), Some(&Value::Bool(true)));
    }

    /// The `okf_*` tools are a wire contract with OKFGraph's op vocabulary; an
    /// OKFGraph upgrade that renames an op must fail here, not at call time.
    #[cfg(feature = "okfgraph-library")]
    #[test]
    fn graph_ops_exist_in_okfgraph() {
        for op in GRAPH_OPS {
            assert!(
                okfgraph::ops::OP_NAMES.contains(op),
                "okfgraph no longer has an op named {op}"
            );
        }
        assert_eq!(GRAPH_OPS.len(), 11);
    }

    #[test]
    fn graph_tools_are_not_prompts() {
        for op in GRAPH_OPS {
            let name = format!("okf_{op}");
            assert!(
                !INSTRUCTIONS.contains(&format!("prompts/get {name}")),
                "{name} is a tool"
            );
        }
    }

    #[test]
    fn every_tool_is_registered_with_its_schema() {
        let app = crate::app::AppContext::headless(
            std::env::temp_dir().join(format!("calmmd-mcp-tools-{}", std::process::id())),
        );
        let workspace = WorkspaceRegistry::new(app.clone());
        let tools = CalmMdTools::new(McpBridge::new(app), workspace, LibraryProvider::default());
        let router = &tools.tool_router;

        for op in GRAPH_OPS {
            let name = format!("okf_{op}");
            assert!(router.has_route(&name), "{name} is not registered");
        }
        for name in [
            "calmmd_status",
            "calmmd_read_document",
            "calmmd_write_document",
            "calmmd_library_list",
            "calmmd_export_html",
        ] {
            assert!(router.has_route(name), "{name} is not registered");
        }
        assert_eq!(router.list_all().len(), 33);

        // Graph tools keep OKFGraph's parameter names, plus CalmMD's routing
        // fields where the op takes a path.
        let ingest = router
            .list_all()
            .into_iter()
            .find(|tool| tool.name == "okf_ingest")
            .unwrap();
        let properties = &ingest.input_schema["properties"];
        assert!(properties.get("md_path").is_some());
        assert!(properties.get("pdf_path").is_some());
        assert!(properties.get("windowLabel").is_some());
        assert!(ingest.input_schema["required"].to_string().contains("kind"));

        let search = router
            .list_all()
            .into_iter()
            .find(|tool| tool.name == "okf_search")
            .unwrap();
        assert!(search.input_schema["properties"].get("where").is_some());
    }


    #[test]
    fn instructions_carry_the_agent_rules() {
        for needle in [
            "calmmd_read_document",
            "calmmd_undo_document",
            "calmmd_apply_organization",
            "confirm: true",
            "conflict",
            "calmmd_export_pdf",
            "calmmd://folder/{path}",
            "okf_search",
            "okf_delete",
        ] {
            assert!(INSTRUCTIONS.contains(needle), "instructions should mention {needle}");
        }
        assert!(INSTRUCTIONS.len() > 1000);
        // Paragraphs are separated by real newlines, not glued by an escaped one.
        assert!(INSTRUCTIONS.contains("folder-trash tool.\n\nGraph:"));
    }

    #[test]
    fn decodes_resource_paths_and_query_targets() {
        let (path, query) = parse_resource_uri(
            "calmmd://document/C%3A%2Fnotes%2Fa%20b.md?spaceId=writing+desk&windowLabel=main",
        )
        .unwrap();
        let raw = &path["calmmd://document/".len()..];
        assert_eq!(percent_decode(raw, false).unwrap(), "C:/notes/a b.md");
        assert_eq!(query.get("spaceId").map(String::as_str), Some("writing desk"));
        let target = target_from_query(&query);
        assert_eq!(target.space_id.as_deref(), Some("writing desk"));
        assert_eq!(target.window_label.as_deref(), Some("main"));
    }

    #[test]
    fn rejects_invalid_percent_escapes() {
        assert!(percent_decode("a%ZZ.md", false).is_err());
        assert!(parse_resource_uri("calmmd://document/a.md?x=%ZZ").is_err());
    }
}
