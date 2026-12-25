//! Local desktop embedded terminals and bounded project-file browsing.
use crate::{
    HostGeneration, HostStatus, OperationId, Revision, TerminalId, TerminalSummary, ToolKind,
    ToolSessionId, WorkspaceRootId,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceTerminal {
    /// Explicit command-level connection for this replacement process; not its shared Home.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_model_config: Option<crate::ModelConfigSummary>,
    #[serde(default)]
    pub integration: crate::TerminalIntegration,
    pub terminal: TerminalSummary,
    pub tool: Option<ToolKind>,
    /// Explicit context for a new ordinary shell, not proof that this is the AI's terminal.
    pub context_session_id: Option<ToolSessionId>,
    /// Verified native session hosted by this terminal, when process ancestry proves it.
    ///
    /// Retained as a compatibility projection of the most recent verified association.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_session_id: Option<ToolSessionId>,
    /// Whether this terminal was created with a user shell as the PTY root.
    #[serde(default)]
    pub shell_first: bool,
    /// The one verified foreground AI session, when exactly one can be proven.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_session_id: Option<ToolSessionId>,
    /// Every verified AI session observed during this shell's lifetime.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub associated_session_ids: Vec<ToolSessionId>,
    /// ADR0358: the one discovered Codex session whose id matches this terminal's title prefix.
    /// Only a context source for opening a new window; never an action or current-session grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_session_id: Option<ToolSessionId>,
    /// ADR0566: the AI tool process currently in this terminal's foreground, which may differ
    /// from the launch `tool` and may have no session yet. Display only; never an action grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground_tool: Option<ToolKind>,
}

/// ADR0358: whether Codex writes its thread id into the terminal title.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CodexTitleState {
    Configured,
    Missing,
    Unavailable,
}

/// Local-only status of the one `[tui].terminal_title` item; never sent to remote clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodexTitleConfigStatus {
    pub state: CodexTitleState,
    /// Content digest used as compare-and-swap token.
    pub revision: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CodexTitleConfigEnable {
    pub expected_revision: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceList {
    pub terminals: Vec<WorkspaceTerminal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_terminals: Option<Vec<ExternalTerminal>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ExternalTerminal {
    pub id: String,
    pub tool: ToolKind,
    pub working_directory: Option<PathBuf>,
    pub linked_session_id: Option<ToolSessionId>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkspaceTarget {
    Session {
        session_id: ToolSessionId,
        expected_directory: PathBuf,
    },
    Terminal {
        terminal_id: TerminalId,
        host_generation: HostGeneration,
    },
    /// ADR0428: a user-added workspace root, re-resolved and re-checked on every request.
    Root { root_id: WorkspaceRootId },
    /// ADR0583: a folder named by a terminal link outside every root. Only one regular file directly
    /// inside it can be viewed or handed to the system; it can never be listed, searched or written.
    LocalFile { directory: PathBuf },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceShellRequest {
    pub operation_id: OperationId,
    pub target: WorkspaceTarget,
    /// ADR0428: directory below the target root; omitted means the root itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relative_path: Option<String>,
}

/// Maximum number of user-added workspace roots.
pub const WORKSPACE_ROOTS_MAX: usize = 32;

/// ADR0428: one user-added workspace root. Local main window only; never remote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceRoot {
    pub id: WorkspaceRootId,
    /// Canonical directory recorded when the root was added.
    pub path: PathBuf,
    pub added_at_ms: u64,
    /// Whether the directory still resolves to the recorded path; computed per list.
    #[serde(default)]
    pub available: bool,
    /// ADR0440: the built-in scratch folder, listed first and never removable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub scratch: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's `skip_serializing_if` passes a reference.
fn is_false(value: &bool) -> bool {
    !*value
}

/// ADR0440: fixed id of the built-in scratch folder root (`state_root/scratch`).
pub const SCRATCH_ROOT_ID: WorkspaceRootId = WorkspaceRootId::from_uuid(uuid::Uuid::from_u128(
    0x5c4a_7c40_0439_4440_8000_0000_0000_0440,
));

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceRoots {
    pub roots: Vec<WorkspaceRoot>,
    pub revision: Revision,
}

/// Where a new root comes from. A path is accepted only from the Desktop picker command.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkspaceRootSource {
    Directory {
        path: PathBuf,
    },
    /// The verified directory of an existing session or terminal target.
    Target {
        target: WorkspaceTarget,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceRootAddRequest {
    pub source: WorkspaceRootSource,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceRootAddResult {
    pub root: WorkspaceRoot,
    /// False when the directory was already a root.
    pub added: bool,
    pub roots: WorkspaceRoots,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceRootRemoveRequest {
    pub root_id: WorkspaceRootId,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceRootRemoveResult {
    pub removed: bool,
    pub roots: WorkspaceRoots,
}

/// Exact-generation query for the Host-authoritative foreground state.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceStatusRequest {
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
}

/// Service projection of the Host-authoritative state for one embedded terminal.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceStatusResult {
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
    /// Whether this terminal uses the shell-first lifecycle.
    pub shell_first: bool,
    /// Host state for shell-first terminals; legacy terminals do not query the Host.
    pub host: Option<HostStatus>,
}

/// Default page size for `workspace.files` when the request omits `limit`.
pub const WORKSPACE_FILES_DEFAULT_LIMIT: u32 = 200;
/// Maximum page size accepted by `workspace.files`.
pub const WORKSPACE_FILES_MAX_LIMIT: u32 = 500;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceFileRequest {
    pub target: WorkspaceTarget,
    pub relative_path: String,
    /// Zero-based entry offset. Omitted values mean `0` for older clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
    /// Page size. Omitted values mean the default 200 and are capped at 500.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hide_noise: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceFile {
    pub name: String,
    pub relative_path: String,
    pub directory: bool,
    pub openable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceFiles {
    pub entries: Vec<WorkspaceFile>,
    /// Legacy alias of `has_more`, retained so older clients keep working.
    pub truncated: bool,
    /// Whether entries exist after this page; request the next page with `offset`.
    #[serde(default)]
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
}

/// ADR0429: raw bytes per `workspace.read_file` chunk; a multiple of 3 so base64 chunks concatenate.
pub const WORKSPACE_READ_CHUNK_BYTES: usize = 384 * 1024;
/// Largest text file returned by `workspace.read_file`.
pub const WORKSPACE_READ_TEXT_MAX_BYTES: u64 = 5 * 1024 * 1024;
/// Largest image file returned by `workspace.read_file`.
pub const WORKSPACE_READ_IMAGE_MAX_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceReadFileRequest {
    /// Only `root` targets are accepted.
    pub target: WorkspaceTarget,
    pub relative_path: String,
    /// Byte offset of a later chunk; requires `snapshot_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceFileKind {
    Text,
    Image,
    Binary,
    TooLarge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceTextEncoding {
    Utf8,
    Utf8Bom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceLineEnding {
    Lf,
    Crlf,
    Mixed,
    None,
}

/// ADR0429: one chunk of a file read through a short-lived Service snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceFileChunk {
    pub kind: WorkspaceFileKind,
    /// File size in bytes (for text, including any BOM).
    pub size: u64,
    /// Content digest (`sha256:<hex>`) of the whole file.
    pub revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<WorkspaceTextEncoding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eol: Option<WorkspaceLineEnding>,
    /// Absent for `binary` and `too_large`, which carry no content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    /// Offset of `data_base64` within the content (text excludes the BOM).
    pub offset: u64,
    /// Length of the content (text excludes the BOM); chunks cover `0..content_length`.
    pub content_length: u64,
    pub data_base64: String,
    pub has_more: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceEntryKind {
    File,
    Directory,
}

/// ADR0430: create one empty file or folder; never replaces an existing entry.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceCreateEntryRequest {
    /// Only `root` targets are accepted.
    pub target: WorkspaceTarget,
    /// Folder that receives the entry; empty means the root itself.
    pub parent_relative_path: String,
    pub name: String,
    pub kind: WorkspaceEntryKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceCreateEntryResult {
    pub relative_path: String,
    pub kind: WorkspaceEntryKind,
}

/// ADR0431/ADR0460: largest text the built-in editor saves (raw UTF-8 bytes, BOM excluded);
/// sized so a base64 request stays inside the 4 MiB local frame.
pub const WORKSPACE_WRITE_MAX_BYTES: usize = 2 * 1024 * 1024;

/// ADR0431: replace one text file only if it still has `expected_revision`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceWriteFileRequest {
    /// Only `root` targets are accepted.
    pub target: WorkspaceTarget,
    pub relative_path: String,
    /// Revision the edit started from (`WorkspaceFileChunk::revision` or a later stat).
    pub expected_revision: String,
    /// UTF-8 text without BOM, base64 encoded.
    pub content_base64: String,
    /// `utf8_bom` writes a BOM before the content.
    pub encoding: WorkspaceTextEncoding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceWriteFileResult {
    pub revision: String,
    pub size: u64,
}

/// ADR0431: current revision of one workspace file, for change checks without reading it whole
/// into the Web.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceFileStatRequest {
    pub target: WorkspaceTarget,
    pub relative_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceFileStat {
    pub revision: String,
    pub size: u64,
}

/// ADR0462 (M12-T17): format UTF-8 text via a project/system formatter without shell evaluation.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceFormatFileRequest {
    pub target: WorkspaceTarget,
    pub relative_path: String,
    pub content_base64: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceFormatFileResult {
    pub content_base64: String,
    pub formatter: String,
    pub changed: bool,
}

/// ADR0462 (M12-T18): largest lines returned by one `workspace.read_file_window` call.
pub const WORKSPACE_WINDOW_MAX_LINES: u32 = 500;

/// ADR0462 (M12-T18): read a bounded line window of a large workspace text file without loading it whole.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceReadFileWindowRequest {
    pub target: WorkspaceTarget,
    pub relative_path: String,
    /// 1-based first line number.
    pub start_line: u64,
    /// Number of lines to read (1..=`WORKSPACE_WINDOW_MAX_LINES`).
    pub max_lines: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceFileWindow {
    pub size: u64,
    pub start_line: u64,
    pub end_line: u64,
    pub lines: Vec<String>,
    pub has_more: bool,
    pub binary: bool,
}

/// ADR0462 (M12-T18): stream-search lines of a large file on the Service side.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceSearchFileLinesRequest {
    pub target: WorkspaceTarget,
    pub relative_path: String,
    pub query: String,
    pub match_case: bool,
    pub regex: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_matches: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceFileLineMatch {
    pub line: u64,
    pub column: u32,
    pub preview: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceSearchFileLinesResult {
    pub matches: Vec<WorkspaceFileLineMatch>,
    pub truncated: bool,
}

/// ADR0449: most file paths one `workspace.find_files` answer lists.
pub const WORKSPACE_FIND_FILES_MAX: usize = 20_000;

/// ADR0449: every regular file below one workspace root, for quick open by name.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceFindFilesRequest {
    /// Only `root` targets are accepted.
    pub target: WorkspaceTarget,
}

/// Relative paths (`/`-separated, breadth-first, names sorted per folder). Folders named
/// `.git`, `node_modules`, `target`, `dist`, `build`, `.next` or `.turbo` and all symbolic
/// links are skipped; `truncated` is set when a file, entry or time budget ended the walk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceFoundFiles {
    pub files: Vec<String>,
    pub truncated: bool,
}

/// ADR0451: longest `workspace.search_text` query, in characters.
pub const WORKSPACE_SEARCH_QUERY_MAX_CHARS: usize = 256;
/// ADR0451: most matches one `workspace.search_text` answer lists.
pub const WORKSPACE_SEARCH_MAX_MATCHES: usize = 2_000;

/// ADR0451/ADR0461: search the text files below one workspace root, line by line.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceSearchTextRequest {
    /// Only `root` targets are accepted.
    pub target: WorkspaceTarget,
    /// 1–`WORKSPACE_SEARCH_QUERY_MAX_CHARS` characters without line breaks or other control
    /// characters (Tab allowed). Literal unless `regex`.
    pub query: String,
    pub match_case: bool,
    pub whole_word: bool,
    /// Rust `regex` syntax (linear-time matching, bounded compiled size).
    pub regex: bool,
    /// ADR0461: optional comma-separated include glob patterns (e.g. `*.ts, src/**`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_glob: Option<String>,
    /// ADR0461: optional comma-separated exclude glob patterns (e.g. `*.test.ts`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_glob: Option<String>,
    /// ADR0461: optional subdirectory relative to root to scope the search.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relative_dir: Option<String>,
}

/// One match: `line` is 1-based; `column` (1-based) and `length` count UTF-16 units like the
/// editor. `preview` is at most 200 characters of the line and `preview_start..preview_end` is the
/// match inside it (UTF-16 units).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceTextMatch {
    pub line: u32,
    pub column: u32,
    pub length: u32,
    pub preview: String,
    pub preview_start: u32,
    pub preview_end: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceTextFileMatches {
    pub relative_path: String,
    pub matches: Vec<WorkspaceTextMatch>,
}

/// Files in walk order (same skips as `workspace.find_files`); only UTF-8 files of at most 1 MiB
/// without NUL are read. `truncated` is set when the walk, `WORKSPACE_SEARCH_MAX_MATCHES` or
/// the time budget ended the search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceTextMatches {
    pub files: Vec<WorkspaceTextFileMatches>,
    pub truncated: bool,
}

/// ADR0461 (M12-T08): maximum files replaced in a single `workspace.replace_text` batch.
pub const WORKSPACE_REPLACE_MAX_FILES: usize = 500;
/// ADR0461 (M12-T08): maximum replacement string length in characters.
pub const WORKSPACE_REPLACE_MAX_CHARS: usize = 4_096;

/// ADR0461 (M12-T08): replace matching text across explicit files below one workspace root.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceReplaceTextRequest {
    /// Only `root` targets are accepted.
    pub target: WorkspaceTarget,
    pub query: String,
    pub replacement: String,
    pub match_case: bool,
    pub whole_word: bool,
    pub regex: bool,
    /// Explicit relative paths to replace (1..=`WORKSPACE_REPLACE_MAX_FILES`).
    pub relative_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceReplaceFileResult {
    pub relative_path: String,
    pub replacements: u32,
    pub before_revision: String,
    pub after_revision: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceReplaceTextResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo_token: Option<String>,
    pub files_changed: u32,
    pub total_replacements: u32,
    pub files: Vec<WorkspaceReplaceFileResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
}

/// ADR0461 (M12-T08): restore files from an in-memory single-step replace undo snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceUndoReplaceRequest {
    pub target: WorkspaceTarget,
    pub undo_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceUndoReplaceResult {
    pub restored_files: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
}

/// ADR0448: most paths one `workspace.path_stamps` request may check.
pub const WORKSPACE_STAMPS_MAX_PATHS: usize = 128;

/// ADR0448: cheap change markers for directories and files below one workspace root, so a
/// visible tree or editor can follow outside changes without re-reading them.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspacePathStampsRequest {
    /// Only `root` targets are accepted.
    pub target: WorkspaceTarget,
    /// Up to `WORKSPACE_STAMPS_MAX_PATHS` relative paths; `""` is the root itself.
    pub relative_paths: Vec<String>,
}

/// One opaque marker per requested path (same order); `None` when the path is missing,
/// outside the root or unreadable. Markers change when the modification time or size does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspacePathStamps {
    pub stamps: Vec<Option<String>>,
}

/// ADR0444: move one file or folder below a workspace root to the system Trash/Recycle Bin.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceDeleteEntryRequest {
    /// Only `root` targets are accepted.
    pub target: WorkspaceTarget,
    /// Non-empty; the root itself cannot be deleted.
    pub relative_path: String,
}

/// ADR0444: rename one file or folder within its folder, never replacing another entry.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceRenameEntryRequest {
    pub target: WorkspaceTarget,
    pub relative_path: String,
    pub new_name: String,
}

/// Relative path of the entry after the change (unchanged for a delete).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceEntryChangeResult {
    pub relative_path: String,
}

/// ADR0461 (M12-T12): move an entry to another folder below the same workspace root.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceMoveEntryRequest {
    pub target: WorkspaceTarget,
    pub relative_path: String,
    /// Destination directory relative to the root (`""` means root itself).
    pub destination_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_name: Option<String>,
}

/// ADR0461 (M12-T12): copy an entry to a folder below the same workspace root.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceCopyEntryRequest {
    pub target: WorkspaceTarget,
    pub relative_path: String,
    /// Destination directory relative to the root (`""` means root itself).
    pub destination_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_name: Option<String>,
}

/// ADR0439/ADR0440: most scratch texts kept at once; `index` is 1..=`SCRATCH_MAX_ITEMS`.
pub const SCRATCH_MAX_ITEMS: u32 = 1000;

/// ADR0439: one scratch text in the Service's application directory (`untitled-<index>.txt`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScratchItem {
    pub index: u32,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScratchList {
    /// Ascending by `index`.
    pub items: Vec<ScratchItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScratchRequest {
    pub index: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScratchContent {
    pub index: u32,
    /// UTF-8 text without NUL, base64 encoded.
    pub content_base64: String,
}

/// ADR0439: create or replace one scratch text; UTF-8 without NUL, at most
/// `WORKSPACE_WRITE_MAX_BYTES`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScratchWriteRequest {
    pub index: u32,
    pub content_base64: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScratchWriteResult {
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScratchDeleteResult {
    /// False when the scratch text did not exist.
    pub deleted: bool,
}

/// ADR0439: write text to a path the user chose in the Desktop's system save panel.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceSaveAsRequest {
    /// Absolute path; the parent folder must exist and an existing target must be a regular file.
    pub path: PathBuf,
    /// UTF-8 text without NUL, base64 encoded, at most `WORKSPACE_WRITE_MAX_BYTES`.
    pub content_base64: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceSaveAsResult {
    pub path: PathBuf,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceOperation {
    pub operation_id: OperationId,
    pub state: crate::ConversationLaunchState,
    pub terminal: Option<WorkspaceTerminal>,
    /// Stable failure code when `state` is `failed`; absent for other states.
    #[serde(default)]
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HostGeneration, TerminalRuntimeState};

    #[test]
    fn process_catalog_distinguishes_unavailable_from_verified_empty() {
        let legacy: WorkspaceList =
            serde_json::from_value(serde_json::json!({ "terminals": [] })).unwrap();
        assert!(legacy.external_terminals.is_none());
        let empty: WorkspaceList = serde_json::from_value(
            serde_json::json!({ "terminals": [], "external_terminals": [] }),
        )
        .unwrap();
        assert!(empty.external_terminals.unwrap().is_empty());
        let unknown: WorkspaceList = serde_json::from_value(
            serde_json::json!({ "terminals": [], "external_terminals": null }),
        )
        .unwrap();
        assert!(unknown.external_terminals.is_none());
        assert!(
            serde_json::to_value(legacy)
                .unwrap()
                .get("external_terminals")
                .is_none()
        );
    }

    #[test]
    fn file_navigation_options_are_additive_and_round_trip() {
        let payload = serde_json::json!({
            "target": { "kind": "terminal", "terminal_id": TerminalId::new(), "host_generation": HostGeneration::new() },
            "relative_path": "src"
        });
        let legacy: WorkspaceFileRequest = serde_json::from_value(payload).unwrap();
        assert_eq!(legacy.hide_noise, None);
        assert_eq!(legacy.refresh, None);
        assert_eq!(legacy.snapshot_id, None);
        let mut current = legacy;
        current.hide_noise = Some(true);
        current.snapshot_id = Some("page-snapshot".to_owned());
        let encoded = serde_json::to_value(&current).unwrap();
        let decoded: WorkspaceFileRequest = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.hide_noise, Some(true));
        assert_eq!(decoded.snapshot_id.as_deref(), Some("page-snapshot"));
        let files: WorkspaceFiles =
            serde_json::from_value(serde_json::json!({ "entries": [], "truncated": false }))
                .unwrap();
        assert!(!files.has_more);
        assert!(files.snapshot_id.is_none());
    }

    #[test]
    fn root_target_and_shell_directory_are_additive() {
        let id = WorkspaceRootId::new();
        let target: WorkspaceTarget =
            serde_json::from_value(serde_json::json!({ "kind": "root", "root_id": id })).unwrap();
        assert!(matches!(target, WorkspaceTarget::Root { root_id } if root_id == id));
        let legacy: WorkspaceShellRequest = serde_json::from_value(serde_json::json!({
            "operation_id": OperationId::new(),
            "target": { "kind": "root", "root_id": id }
        }))
        .unwrap();
        assert!(legacy.relative_path.is_none());
        assert!(
            serde_json::to_value(&legacy)
                .unwrap()
                .get("relative_path")
                .is_none()
        );
        assert!(
            serde_json::from_value::<WorkspaceRootAddRequest>(serde_json::json!({
                "source": { "kind": "directory", "path": "/tmp", "extra": 1 }
            }))
            .is_err()
        );
    }

    fn terminal_summary() -> TerminalSummary {
        TerminalSummary {
            terminal_id: TerminalId::new(),
            host_generation: HostGeneration::new(),
            state: TerminalRuntimeState::Running,
            display_name: "Shell".to_owned(),
            working_directory: PathBuf::from("/workspace"),
            command: "zsh".to_owned(),
            connected: true,
            process_id: Some(42),
            revision: crate::Revision::INITIAL,
        }
    }

    #[test]
    fn workspace_terminal_defaults_legacy_payload_to_non_shell_first() {
        let encoded = serde_json::json!({
            "terminal": terminal_summary(),
            "tool": "codex",
            "context_session_id": null,
            "linked_session_id": null
        });
        let decoded: WorkspaceTerminal =
            serde_json::from_value(encoded).expect("legacy workspace terminal");
        assert!(!decoded.shell_first);
        assert!(decoded.integration.is_legacy());
        assert!(decoded.active_session_id.is_none());
        assert!(decoded.associated_session_ids.is_empty());
    }

    #[test]
    fn workspace_terminal_serializes_shell_first_associations() {
        let active = ToolSessionId::parse(format!("codex:012345abcdef:{}", uuid::Uuid::new_v4()))
            .expect("session");
        let value = serde_json::to_value(WorkspaceTerminal {
            current_model_config: None,
            integration: crate::TerminalIntegration::Legacy,
            terminal: terminal_summary(),
            tool: Some(ToolKind::Codex),
            context_session_id: None,
            linked_session_id: Some(active.clone()),
            shell_first: true,
            active_session_id: Some(active.clone()),
            associated_session_ids: vec![active],
            title_session_id: None,
            foreground_tool: None,
        })
        .expect("serialize");
        assert!(value.get("title_session_id").is_none());
        assert!(value.get("foreground_tool").is_none());
        assert_eq!(value["shell_first"], true);
        assert!(value["active_session_id"].is_string());
        assert_eq!(value["associated_session_ids"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn workspace_status_round_trips_authoritative_host_state() {
        let terminal_id = TerminalId::new();
        let host_generation = HostGeneration::new();
        let request = WorkspaceStatusRequest {
            terminal_id,
            host_generation,
        };
        let encoded = serde_json::to_value(&request).expect("serialize request");
        assert_eq!(encoded["terminal_id"], terminal_id.to_string());
        assert_eq!(encoded["host_generation"], host_generation.to_string());

        let result = WorkspaceStatusResult {
            terminal_id,
            host_generation,
            shell_first: true,
            host: Some(HostStatus {
                foreground: crate::HostForeground::Shell,
                input_ready: true,
                tool_exit_count: 1,
                foreground_sequence: 3,
                tool_process: None,
            }),
        };
        let encoded = serde_json::to_value(&result).expect("serialize result");
        assert_eq!(encoded["host"]["foreground"], "shell");
        assert_eq!(encoded["host"]["tool_exit_count"], 1);
    }
}
