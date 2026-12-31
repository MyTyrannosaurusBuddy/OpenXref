//! Independent read-only Git file-history, first-parent directory-history,
//! pinned line-blame and pinned single-file text-diff adapter over recorded
//! single-repo snapshot revisions.
//!
//! Scope is deliberately narrow:
//! - file history (`recent_file_history*` and the in-process paged
//!   `open_file_history_session*`), fixed-snapshot first-parent directory
//!   history (`directory_first_parent_history*`), default-semantics pinned
//!   line blame (`pinned_file_blame*`), bounded same-repository pinned
//!   single-file text diff (`pinned_file_diff*`), and multi-repository
//!   single-authorized-mount same-path text diff
//!   (`pinned_mount_file_diff_for_snapshots`, #290); no diff viewer, cross-mount
//!   history, HTTP/UI pagination cursor, HTTP diff route, or automatic history
//!   index;
//! - both start at the recorded clean snapshot commit, never at live HEAD,
//!   the worktree, or a request-supplied arbitrary revision/root;
//! - only read-only Git plumbing (`rev-parse`, `rev-list`, `diff-tree`,
//!   `cat-file`, `ls-tree`, strictly shaped `diff --no-ext-diff --no-textconv
//!   --no-color --no-renames --src-prefix=a/ --dst-prefix=b/ -U3
//!   --diff-algorithm=myers <old> <new> -- <path>`, strictly shaped
//!   `blame --line-porcelain -L ... <commit> -- <path>`, strictly shaped
//!   `var GIT_ATTR_GLOBAL`, plus strictly shaped read-only
//!   `config --get`/`--get-regexp` patterns) with optional locks
//!   disabled, literal pathspecs, lazy fetch disabled (`GIT_NO_LAZY_FETCH=1`),
//!   no fetch/checkout, and no writes to the worktree, index, refs or
//!   objects; effective `blame.*` configuration is detected read-only and
//!   rejected explicitly before blame runs (so `blame.ignoreRevsFile` can
//!   never read the worktree or drift a pin); pinned diff clears
//!   `GIT_EXTERNAL_DIFF`/`GIT_DIFF_OPTS`, uses only the fixed flags above
//!   (fixed `--src-prefix=a/ --dst-prefix=b/` instead of the nonexistent
//!   `--no-mnemonic-prefix` option), and rejects effective `diff.*` keys
//!   other than `diff.<driver>.textconv` (fully disabled by `--no-textconv`)
//!   plus non-safe `core.autocrlf`/`core.eol`, any configured
//!   `core.attributesFile`/`core.bigFileThreshold`, non-empty
//!   `$GIT_DIR/info/attributes` and non-empty default user attributes files
//!   before spawning; diff attributes are read from the pinned new commit
//!   tree via `GIT_ATTR_SOURCE` (system attributes disabled);
//! - partial/promisor clones are rejected explicitly (`UnsupportedRepository`)
//!   rather than allowed to lazily fetch missing objects and report complete;
//! - directory history (`directory_first_parent_history*`) is a single
//!   bounded read-only query over one literal non-root directory path at a
//!   fixed clean snapshot commit: it follows first-parent commits only and
//!   compares the same-path tree object id against the first parent's tree
//!   object id (never per-file diffs/blobs), records a merge once only when
//!   its first-parent tree changed, treats a real root commit as comparison
//!   against "no directory" while shallow boundaries are explicit partial
//!   (never fabricated root creation), and does not follow directory renames;
//! - one-shot history has bounded commit scan count, returned entry count and
//!   metadata bytes; its paged session variant binds repo/commit/path once,
//!   captures only a bounded commit sequence with one `rev-list`, keeps
//!   scan/output budgets cumulative across pages, never re-queries already
//!   inspected commits, and distinguishes page `has_next` from whole-range
//!   exhaustion/partial reasons; blame has bounded requested line count,
//!   subprocess time and stdout byte cap, with explicit
//!   `truncated`/`complete`/`incomplete_reasons`
//!   and a typed incomplete result (never `complete=true`) when output/time
//!   limits or shallow history truncate attribution; pinned diff has bounded
//!   child wall time, stdout byte cap and returned diff-line cap, returns only
//!   complete hunks, and reports explicit `complete=false`/`truncated`/
//!   `incomplete_reasons` when bytes/lines/time truncate or the repo is
//!   shallow;
//! - file history does not follow renames; blame uses default Git blame
//!   semantics without extra `-M`/`-C` move/copy detection and maps porcelain
//!   fields verbatim (including a source path different from the requested
//!   path); pinned diff only compares the same normalized literal path when
//!   it is a regular blob with the same mode and valid UTF-8 non-NUL content
//!   at both clean pinned commits.
//!
//! Unknown or failed states (no Git, missing commit/object, invalid path,
//! dirty/unknown snapshot, shallow repository, partial clone, invalid line
//! range or range past EOF) are explicit typed errors or incomplete results,
//! never empty "complete" data.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;
use thiserror::Error;

use crate::search::Searcher;
use crate::store::FileMeta;

pub const DEFAULT_HISTORY_LIMIT: usize = 20;
pub const MAX_HISTORY_LIMIT: usize = 100;
pub const DEFAULT_MAX_COMMITS_SCANNED: usize = 256;
pub const MAX_COMMITS_SCANNED: usize = 4096;
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 256 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
pub const MAX_PATH_BYTES: usize = 4096;
pub const RENAME_BOUNDARY_NOTE: &str = "file history is for this literal repo-relative path only; renames are not followed, so earlier commits may exist under a different path";
pub const DIRECTORY_RENAME_BOUNDARY_NOTE: &str = "directory history is for this literal repo-relative directory path only; directory renames are not followed and appear as a same-path deletion plus an addition at the new path";
pub const DEFAULT_HISTORY_PAGE_SIZE: usize = DEFAULT_HISTORY_LIMIT;
pub const MAX_HISTORY_PAGE_SIZE: usize = MAX_HISTORY_LIMIT;
pub const DEFAULT_DIRECTORY_HISTORY_PAGE_SIZE: usize = DEFAULT_HISTORY_PAGE_SIZE;
pub const MAX_DIRECTORY_HISTORY_PAGE_SIZE: usize = MAX_HISTORY_PAGE_SIZE;

pub const DEFAULT_BLAME_MAX_LINES: usize = 200;
pub const MAX_BLAME_MAX_LINES: usize = 5000;
pub const DEFAULT_BLAME_MAX_OUTPUT_BYTES: usize = 256 * 1024;
pub const MAX_BLAME_MAX_OUTPUT_BYTES: usize = 1024 * 1024;
pub const DEFAULT_BLAME_TIMEOUT_MS: u64 = 5_000;
pub const MAX_BLAME_TIMEOUT_MS: u64 = 30_000;
pub const BLAME_SEMANTICS_NOTE: &str = "default git blame semantics for the pinned commit and literal path; no -M/-C move/copy detection; porcelain commit, filename and original line are returned verbatim, so source_path is not normalized to the requested path";

pub const DIFF_CONTEXT_LINES: usize = 3;
pub const DEFAULT_DIFF_MAX_OUTPUT_BYTES: usize = 256 * 1024;
pub const MAX_DIFF_MAX_OUTPUT_BYTES: usize = 1024 * 1024;
pub const DEFAULT_DIFF_MAX_LINES: usize = 2_000;
pub const MAX_DIFF_MAX_LINES: usize = 10_000;
pub const DEFAULT_DIFF_TIMEOUT_MS: u64 = 5_000;
pub const MAX_DIFF_TIMEOUT_MS: u64 = 30_000;
pub const DIFF_SEMANTICS_NOTE: &str = "bounded same-repository same-path text diff for two clean pinned commits; fixed 3-line context, myers algorithm, external diff and textconv disabled; only same-mode regular UTF-8 non-NUL blobs; no renames/moves/copies/additions/deletions/mode changes; same blob yields no hunks; shallow is explicit incomplete";

/// The adapter only invokes these read-only plumbing subcommands. Anything
/// else (including `status`, `log`, `fetch`, `checkout`, `gc`, `commit`,
/// `add`, `reset`, `clean`, `branch` or `tag`) is rejected before spawning.
/// `config` is accepted only in the strictly validated read-only shapes in
/// `validate_read_only_git_args`.
const ALLOWED_READ_ONLY_GIT_SUBCOMMANDS: &[&str] = &[
    "rev-parse",
    "cat-file",
    "ls-tree",
    "rev-list",
    "diff-tree",
    "diff",
    "blame",
    "var",
    "config",
];
const MAX_BLAME_STDERR_BYTES: usize = 64 * 1024;
const MAX_DIFF_BLOB_INPUT_BYTES: usize = 4 * 1024 * 1024;
const READ_ONLY_CONFIG_KEYS: &[&str] = &[
    "extensions.partialClone",
    "core.autocrlf",
    "core.eol",
    "core.attributesFile",
    "core.bigFileThreshold",
];
const PROMISOR_CONFIG_PATTERN: &str = r"^remote\..*\.promisor$";
const BLAME_CONFIG_PATTERN: &str = r"^blame\.";
const DIFF_CONFIG_PATTERN: &str = r"^diff\.";
const GIT_NO_LAZY_FETCH_MIN_VERSION: (u32, u32) = (2, 45);
const GIT_NO_LAZY_FETCH_MIN_VERSION_LABEL: &str = "2.45";
const MAX_REV_LIST_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const MAX_RAW_COMMIT_OBJECT_BYTES: usize = 1024 * 1024;
const MAX_TREE_LOOKUP_BYTES: usize = 64 * 1024;
const MAX_DIFF_TREE_OUTPUT_BYTES: usize = 128 * 1024;
const MAX_REV_PARSE_OUTPUT_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileHistoryOptions {
    pub limit: usize,
    pub max_commits_scanned: usize,
    pub max_output_bytes: usize,
}

impl Default for FileHistoryOptions {
    fn default() -> Self {
        Self {
            limit: DEFAULT_HISTORY_LIMIT,
            max_commits_scanned: DEFAULT_MAX_COMMITS_SCANNED,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }
}

impl FileHistoryOptions {
    fn validate(self) -> Result<(), HistoryError> {
        if !(1..=MAX_HISTORY_LIMIT).contains(&self.limit) {
            return Err(HistoryError::InvalidLimit {
                limit: self.limit,
                max: MAX_HISTORY_LIMIT,
            });
        }
        if !(1..=MAX_COMMITS_SCANNED).contains(&self.max_commits_scanned) {
            return Err(HistoryError::InvalidCommitScanCap {
                capacity: self.max_commits_scanned,
                max: MAX_COMMITS_SCANNED,
            });
        }
        if !(1..=MAX_OUTPUT_BYTES).contains(&self.max_output_bytes) {
            return Err(HistoryError::InvalidOutputByteCap {
                bytes: self.max_output_bytes,
                max: MAX_OUTPUT_BYTES,
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileHistorySessionOptions {
    /// Session-cumulative maximum number of ancestor commits inspected.
    pub max_commits_scanned: usize,
    /// Session-cumulative maximum serialized JSON bytes of returned entries.
    pub max_output_bytes: usize,
}

impl Default for FileHistorySessionOptions {
    fn default() -> Self {
        Self {
            max_commits_scanned: DEFAULT_MAX_COMMITS_SCANNED,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }
}

impl FileHistorySessionOptions {
    fn validate(self) -> Result<(), HistoryError> {
        if !(1..=MAX_COMMITS_SCANNED).contains(&self.max_commits_scanned) {
            return Err(HistoryError::InvalidCommitScanCap {
                capacity: self.max_commits_scanned,
                max: MAX_COMMITS_SCANNED,
            });
        }
        if !(1..=MAX_OUTPUT_BYTES).contains(&self.max_output_bytes) {
            return Err(HistoryError::InvalidOutputByteCap {
                bytes: self.max_output_bytes,
                max: MAX_OUTPUT_BYTES,
            });
        }
        Ok(())
    }
}

/// Bounded budgets for one fixed-snapshot first-parent directory-history
/// query. There is no result limit and no pagination; these budgets are
/// independent instances per call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectoryHistoryOptions {
    /// Maximum first-parent commits inspected (non-changing commits consume
    /// budget too).
    pub max_commits_scanned: usize,
    /// Maximum cumulative serialized JSON bytes of returned entries.
    pub max_output_bytes: usize,
}

impl Default for DirectoryHistoryOptions {
    fn default() -> Self {
        Self {
            max_commits_scanned: DEFAULT_MAX_COMMITS_SCANNED,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }
}

impl DirectoryHistoryOptions {
    fn validate(self) -> Result<(), HistoryError> {
        if !(1..=MAX_COMMITS_SCANNED).contains(&self.max_commits_scanned) {
            return Err(HistoryError::InvalidCommitScanCap {
                capacity: self.max_commits_scanned,
                max: MAX_COMMITS_SCANNED,
            });
        }
        if !(1..=MAX_OUTPUT_BYTES).contains(&self.max_output_bytes) {
            return Err(HistoryError::InvalidOutputByteCap {
                bytes: self.max_output_bytes,
                max: MAX_OUTPUT_BYTES,
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryIncompleteReason {
    LimitReached,
    CommitScanLimitReached,
    OutputByteLimitReached,
    ShallowRepository,
}

impl HistoryIncompleteReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::LimitReached => "limit_reached",
            Self::CommitScanLimitReached => "commit_scan_limit_reached",
            Self::OutputByteLimitReached => "output_byte_limit_reached",
            Self::ShallowRepository => "shallow_repository",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum HistoryError {
    #[error("history limit {limit} must be between 1 and {max}")]
    InvalidLimit { limit: usize, max: usize },
    #[error("history commit scan cap {capacity} must be between 1 and {max}")]
    InvalidCommitScanCap { capacity: usize, max: usize },
    #[error("history output byte cap {bytes} must be between 1 and {max}")]
    InvalidOutputByteCap { bytes: usize, max: usize },
    #[error("invalid recorded commit id {value:?}: expected a full 40- or 64-hex commit id")]
    InvalidCommitId { value: String },
    #[error("invalid repo-relative path {path:?}: {reason}")]
    InvalidPath { path: String, reason: &'static str },
    #[error("not a single git worktree root: {reason}")]
    NotGitRepository { reason: String },
    #[error("recorded commit {commit} is not available as a commit object: {reason}")]
    CommitUnavailable { commit: String, reason: String },
    #[error("path {path:?} is not a tracked blob at recorded commit {commit}: {reason}")]
    PathUnavailable {
        commit: String,
        path: String,
        reason: &'static str,
    },
    #[error("git object {object} is missing or unreadable: {reason}")]
    MissingObject { object: String, reason: String },
    #[error(
        "git version {found} is not supported: upgrade git to >= {minimum} (GIT_NO_LAZY_FETCH is available from git 2.45)"
    )]
    UnsupportedGitVersion { found: String, minimum: String },
    #[error("git repository is not supported for read-only history: {reason}")]
    UnsupportedRepository { reason: String },
    #[error("malformed commit object {commit}: {reason}")]
    MalformedCommit { commit: String, reason: String },
    #[error("git history operation {operation} failed: {message}")]
    GitCommand {
        operation: &'static str,
        message: String,
    },
    #[error(
        "snapshot source revision is not a clean single-repo git commit (kind={kind}, status={status}): {reason}"
    )]
    SnapshotRevisionUnavailable {
        kind: String,
        status: String,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileHistoryEntry {
    pub commit: String,
    pub parents: Vec<String>,
    pub author_name: String,
    pub author_email: String,
    /// Unix seconds from the commit `author` header.
    pub author_time: i64,
    /// Unix seconds from the commit `committer` header.
    pub committer_time: i64,
    pub subject: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHistory {
    pub recorded_commit: String,
    pub path: String,
    pub limit: usize,
    pub max_commits_scanned: usize,
    pub max_output_bytes: usize,
    pub entries: Vec<FileHistoryEntry>,
    pub commits_scanned: usize,
    pub output_bytes: usize,
    pub complete: bool,
    pub truncated: bool,
    pub shallow: bool,
    pub renames_followed: bool,
    pub rename_boundary_note: &'static str,
    pub incomplete_reasons: Vec<HistoryIncompleteReason>,
}

/// Caller-authorized mapping from one captured workspace-relative mount
/// identity to its local Git worktree root (#261). The mount key is exact and
/// must already be normalized; project names are never accepted as mount keys.
/// The root must be an absolute directory and is verified against the fixed
/// snapshot's captured workspace root plus mount before any Git command runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedMountRoot {
    pub mount: String,
    pub repo_root: PathBuf,
}

/// Complete immutable identity of the already-opened fixed snapshot used for
/// a mount-scoped file-history query (#261). All fields are copied from the
/// loaded snapshot handle; no live `CURRENT`, manifest file, HEAD or worktree
/// is read by the query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceHistorySnapshotIdentity {
    pub snapshot_id: String,
    pub source_root: PathBuf,
    pub source_revision: Option<Value>,
    pub workspace_repositories: Value,
}

/// Result of one fixed-snapshot, single-authorized-mount file-history query.
/// The wrapper binds the complete fixed snapshot identity, the unique captured
/// mount identity (workspace-relative mount path; project name is metadata
/// only and must not have an absolute-path shape, so no local host root can be
/// echoed as a project name), the actual recorded clean mount commit, the
/// original literal workspace path and the literal mount-relative path used by
/// the shared #70 Git history core. `history` is the untouched [`FileHistory`]
/// result from [`recent_file_history`], including all bounded-scan/output/
/// entry/partial/rename-boundary/shallow semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountFileHistory {
    pub snapshot: WorkspaceHistorySnapshotIdentity,
    pub mount: String,
    pub project_name: String,
    pub recorded_commit: String,
    pub workspace_path: String,
    pub repo_relative_path: String,
    pub history: FileHistory,
}

/// Typed errors for fixed-snapshot single-authorized-mount file history
/// (#261). Shared read-only Git adapter and single-root history failures keep
/// their exact [`HistoryError`] variants through the transparent wrapper;
/// snapshot/mount/authorization/provenance validation failures fail closed
/// before any Git child process is spawned.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MountFileHistoryError {
    #[error(transparent)]
    History(#[from] HistoryError),
    #[error("snapshot pin {requested:?} does not match loaded snapshot {loaded:?}")]
    SnapshotMismatch { requested: String, loaded: String },
    #[error("snapshot has no usable multi-repository workspace provenance: {reason}")]
    WorkspaceRepositoriesUnavailable { reason: String },
    #[error("invalid multi-repository workspace provenance: {reason}")]
    InvalidWorkspaceRepositories { reason: String },
    #[error("invalid caller-authorized mount mapping: {reason}")]
    InvalidMountAuthorization { reason: String },
    #[error("workspace path {path:?} does not belong to any captured mount")]
    MountNotFound { path: String },
    #[error("workspace path {path:?} is ambiguous across captured mounts {mounts:?}")]
    AmbiguousMount { path: String, mounts: Vec<String> },
    #[error("workspace path {path:?} was not captured in this fixed snapshot")]
    UncapturedFile { path: String },
    #[error(
        "captured mount {mount:?} is not a clean verified git revision: kind={kind}, status={status}: {reason}"
    )]
    MountProvenanceUnavailable {
        mount: String,
        kind: String,
        status: String,
        reason: String,
    },
    #[error("captured mount {mount:?} has no caller-authorized local Git root")]
    MountNotAuthorized { mount: String },
    #[error(
        "authorized root for mount {mount:?} does not match the captured mount root: {reason}"
    )]
    MountRootMismatch { mount: String, reason: String },
    #[error("failed to read fixed snapshot file metadata: {reason}")]
    SnapshotStore { reason: String },
}

/// One fixed-snapshot, single-authorized-mount line-blame result (#281).
/// `snapshot` binds the complete loaded fixed snapshot identity; `mount` and
/// `project_name` are metadata from the captured manifest (`project_name`
/// never has an absolute path shape); `recorded_commit` is the actual clean
/// captured mount commit; `workspace_path` and `repo_relative_path` are the
/// original literal paths; `blame` is the untouched bounded pinned
/// [`FileBlame`] result whose lines keep Git porcelain source commit/path/
/// original-line semantics inside that one mount repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountFileBlame {
    pub snapshot: WorkspaceHistorySnapshotIdentity,
    pub mount: String,
    pub project_name: String,
    pub recorded_commit: String,
    pub workspace_path: String,
    pub repo_relative_path: String,
    pub blame: FileBlame,
}

/// Typed errors for fixed-snapshot single-authorized-mount line blame (#281).
/// Shared read-only Git blame/history failures keep their exact [`BlameError`]
/// / [`HistoryError`] variants through transparent wrappers; snapshot, mount,
/// provenance, capture, authorization and root validation failures fail closed
/// before any Git child is spawned (and before blame core options/range
/// failures that reject before Git).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MountFileBlameError {
    #[error(transparent)]
    History(#[from] HistoryError),
    #[error(transparent)]
    Blame(#[from] BlameError),
    #[error("snapshot pin {requested:?} does not match loaded snapshot {loaded:?}")]
    SnapshotMismatch { requested: String, loaded: String },
    #[error("snapshot has no usable multi-repository workspace provenance: {reason}")]
    WorkspaceRepositoriesUnavailable { reason: String },
    #[error("invalid multi-repository workspace provenance: {reason}")]
    InvalidWorkspaceRepositories { reason: String },
    #[error("invalid caller-authorized mount mapping: {reason}")]
    InvalidMountAuthorization { reason: String },
    #[error("workspace path {path:?} does not belong to any captured mount")]
    MountNotFound { path: String },
    #[error("workspace path {path:?} is ambiguous across captured mounts {mounts:?}")]
    AmbiguousMount { path: String, mounts: Vec<String> },
    #[error("workspace path {path:?} was not captured in this fixed snapshot")]
    UncapturedFile { path: String },
    #[error(
        "captured mount {mount:?} is not a clean verified git revision: kind={kind}, status={status}: {reason}"
    )]
    MountProvenanceUnavailable {
        mount: String,
        kind: String,
        status: String,
        reason: String,
    },
    #[error("captured mount {mount:?} has no caller-authorized local Git root")]
    MountNotAuthorized { mount: String },
    #[error(
        "authorized root for mount {mount:?} does not match the captured mount root: {reason}"
    )]
    MountRootMismatch { mount: String, reason: String },
    #[error("failed to read fixed snapshot file metadata: {reason}")]
    SnapshotStore { reason: String },
}

/// One fixed-pair, single-authorized-mount same-path text diff result (#290).
/// Both snapshots must be already-opened immutable loaded generations with
/// explicit exact pins; both ends must resolve the same captured clean Git
/// mount/project/canonical authorized checkout and the same captured literal
/// workspace/repo-relative path. `old_recorded_commit`/`new_recorded_commit`
/// and `diff` (untouched #80 bounded evaluator result) preserve the fixed
/// old/new commit, path, blob and hunk/line semantics; no live HEAD/worktree,
/// CURRENT, alternate root, fetch/checkout or cross-mount comparison is used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountFileDiff {
    pub old_snapshot: WorkspaceHistorySnapshotIdentity,
    pub new_snapshot: WorkspaceHistorySnapshotIdentity,
    pub mount: String,
    pub project_name: String,
    pub old_recorded_commit: String,
    pub new_recorded_commit: String,
    pub workspace_path: String,
    pub repo_relative_path: String,
    pub diff: FileDiff,
}

/// Typed errors for fixed-pair single-authorized-mount same-path text diff
/// (#290). #80 [`DiffError`] variants (unsupported add/delete/rename/move,
/// binary/non-UTF-8, input limit, missing/shallow objects, budgets, malformed
/// output, sanitized history errors) remain transparently nested under
/// [`Self::Diff`]; identity/provenance/authorization/cross-end mismatch
/// failures occur before any Git child process is spawned.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MountFileDiffError {
    #[error(transparent)]
    History(#[from] HistoryError),
    #[error(transparent)]
    Diff(#[from] DiffError),
    #[error("{side} snapshot pin {requested:?} does not match loaded snapshot {loaded:?}")]
    SnapshotMismatch {
        side: &'static str,
        requested: String,
        loaded: String,
    },
    #[error("snapshot has no usable multi-repository workspace provenance: {reason}")]
    WorkspaceRepositoriesUnavailable { reason: String },
    #[error("invalid multi-repository workspace provenance: {reason}")]
    InvalidWorkspaceRepositories { reason: String },
    #[error("invalid caller-authorized mount mapping: {reason}")]
    InvalidMountAuthorization { reason: String },
    #[error("workspace path {path:?} does not belong to any captured mount")]
    MountNotFound { path: String },
    #[error("workspace path {path:?} is ambiguous across captured mounts {mounts:?}")]
    AmbiguousMount { path: String, mounts: Vec<String> },
    #[error("workspace path {path:?} was not captured in this fixed snapshot")]
    UncapturedFile { path: String },
    #[error(
        "captured mount {mount:?} is not a clean verified git revision: kind={kind}, status={status}: {reason}"
    )]
    MountProvenanceUnavailable {
        mount: String,
        kind: String,
        status: String,
        reason: String,
    },
    #[error("captured mount {mount:?} has no caller-authorized local Git root")]
    MountNotAuthorized { mount: String },
    #[error(
        "authorized root for mount {mount:?} does not match the captured mount root: {reason}"
    )]
    MountRootMismatch { mount: String, reason: String },
    #[error("failed to read fixed snapshot file metadata: {reason}")]
    SnapshotStore { reason: String },
    #[error("old/new snapshots resolve to different captured mounts: old={old_mount:?}, new={new_mount:?}")]
    MountMismatch {
        old_mount: String,
        new_mount: String,
    },
    #[error(
        "old/new snapshots resolve to different captured project identities: old={old_project:?}, new={new_project:?}"
    )]
    ProjectMismatch {
        old_project: String,
        new_project: String,
    },
    #[error("old/new authorized mount roots do not identify the same checkout: {reason}")]
    RepositoryRootMismatch { reason: String },
    #[error(
        "captured snapshot bytes at {side} commit {commit} path {path:?} do not match the pinned Git blob: {reason}"
    )]
    CapturedBlobMismatch {
        side: &'static str,
        commit: String,
        path: String,
        reason: String,
    },
}

/// One fixed-snapshot first-parent directory-history result. Entries reuse
/// [`FileHistoryEntry`] commit metadata (newest to oldest) and never include
/// file diff content. `has_next` mirrors #83's tri-state split for this
/// single bounded query: it is true when the fixed bounded commit window
/// still has uninspected commits after an output-byte cap stopped the scan
/// (there is no pagination call); `range_exhausted` is true only when every
/// commit in the configured window was inspected and no older first-parent
/// ancestry was cut by `max_commits_scanned`; `complete` is true only when
/// `range_exhausted` and no partial reason remains. A shallow repository is
/// always partial, and a real root commit is compared with "no directory"
/// only when the repository is not shallow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryHistory {
    pub recorded_commit: String,
    pub path: String,
    pub max_commits_scanned: usize,
    pub max_output_bytes: usize,
    pub entries: Vec<FileHistoryEntry>,
    pub commits_scanned: usize,
    pub output_bytes: usize,
    pub has_next: bool,
    pub range_exhausted: bool,
    pub complete: bool,
    pub truncated: bool,
    pub shallow: bool,
    pub renames_followed: bool,
    pub rename_boundary_note: &'static str,
    pub incomplete_reasons: Vec<HistoryIncompleteReason>,
}

/// Typed error for fixed-snapshot directory history: shared read-only Git
/// adapter/protection/input failures keep their [`HistoryError`] variants, and
/// anchored directory availability has its own explicit variant.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DirectoryHistoryError {
    #[error(transparent)]
    History(#[from] HistoryError),
    #[error("directory {path:?} is not available as a tree at recorded commit {commit}: {reason}")]
    DirectoryUnavailable {
        commit: String,
        path: String,
        reason: &'static str,
    },
}

/// Session-cumulative budgets for a process-local paged directory-history
/// session. The same validated bounds/defaults as [`DirectoryHistoryOptions`]
/// apply, but counters never reset between pages.
pub type DirectoryHistorySessionOptions = DirectoryHistoryOptions;

/// One page from an in-process [`DirectoryHistorySession`]. Entries reuse
/// [`FileHistoryEntry`] metadata in first-parent order and never include file
/// diffs. `commits_scanned` and `output_bytes` are session-cumulative consumed
/// values; `has_next` means this fixed bounded session still has uninspected
/// commits (the next page may be non-empty or empty for a sparse window);
/// `range_exhausted` means the bounded window was fully inspected and no older
/// first-parent ancestry was cut by the scan cap; `complete` is true only when
/// `range_exhausted` and no partial reason remains. `truncated` only reflects
/// scan/output caps, never page size or shallow alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryHistoryPage {
    pub recorded_commit: String,
    pub path: String,
    pub page_size: usize,
    pub max_commits_scanned: usize,
    pub max_output_bytes: usize,
    pub entries: Vec<FileHistoryEntry>,
    pub commits_scanned: usize,
    pub output_bytes: usize,
    pub has_next: bool,
    pub range_exhausted: bool,
    pub complete: bool,
    pub truncated: bool,
    pub shallow: bool,
    pub renames_followed: bool,
    pub rename_boundary_note: &'static str,
    pub incomplete_reasons: Vec<HistoryIncompleteReason>,
}

/// One page from an in-process [`FileHistorySession`]. `commits_scanned` and
/// `output_bytes` are cumulative consumed values over the whole session; on
/// successful pages they equal delivered cumulative values, while a failed
/// session returns no page and never reports `complete=true` (see
/// [`FileHistorySession`]). The page-level `page_size` is not a truncation.
/// `has_next` means this session still has
/// uninspected commits in its bounded fixed sequence (the next page may be
/// empty for a sparse path). `range_exhausted` means every commit in the
/// session's fixed bounded rev-list range has been inspected; it can be true
/// while `complete` is false because of `shallow_repository` or output cap.
/// `complete` is true only when the whole fixed range is exhausted and no
/// partial reason remains.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHistoryPage {
    pub recorded_commit: String,
    pub path: String,
    pub page_size: usize,
    pub max_commits_scanned: usize,
    pub max_output_bytes: usize,
    pub entries: Vec<FileHistoryEntry>,
    pub commits_scanned: usize,
    pub output_bytes: usize,
    pub has_next: bool,
    pub range_exhausted: bool,
    pub complete: bool,
    pub truncated: bool,
    pub shallow: bool,
    pub renames_followed: bool,
    pub rename_boundary_note: &'static str,
    pub incomplete_reasons: Vec<HistoryIncompleteReason>,
}

/// Opaque, process-local read-only file-history paging session. Opening binds
/// an already-canonicalized absolute authorized repository root, fixed
/// clean-snapshot commit, normalized literal path, and session budgets; it
/// captures the bounded commit sequence with one `rev-list` call. Subsequent
/// [`Self::next_page`] calls pass that absolute root via `git -C`, so they do
/// not depend on the caller's current working directory, only inspect commits
/// not previously inspected, and never re-run `rev-list` or re-query an
/// inspected commit. The session is intentionally neither serializable nor
/// persisted, and it does not re-anchor to HEAD/CURRENT/worktree changes.
///
/// A Git/object error poisons the session permanently: the failing page is
/// not returned, already-inspected work from that call is not rolled back into
/// `commits_scanned`/`output_bytes`, and every later [`Self::next_page`] call
/// returns the same stored typed error without spawning Git. The session must
/// not be reused after an error; open a fresh session to retry.
#[derive(Debug)]
pub struct FileHistorySession {
    repo_root: PathBuf,
    recorded_commit: String,
    path: String,
    max_commits_scanned: usize,
    max_output_bytes: usize,
    commits: Vec<String>,
    has_more_ancestry: bool,
    next_index: usize,
    commits_scanned: usize,
    output_bytes: usize,
    shallow: bool,
    output_limit_reached: bool,
    failed_error: Option<HistoryError>,
}

impl FileHistorySession {
    pub fn recorded_commit(&self) -> &str {
        &self.recorded_commit
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn max_commits_scanned(&self) -> usize {
        self.max_commits_scanned
    }

    pub fn max_output_bytes(&self) -> usize {
        self.max_output_bytes
    }

    /// Cumulative commits processed by this session (consumed scan budget).
    /// On a failed session this can include commits inspected in the aborted
    /// page whose entries were never delivered; it is not a delivered-entry
    /// count. On successful pages it matches the processed count.
    pub fn commits_scanned(&self) -> usize {
        self.commits_scanned
    }

    /// Cumulative serialized entry JSON bytes accounted toward this session's
    /// output budget (consumed bytes). On a failed session this can include
    /// accepted entries from the aborted page that were never delivered; it
    /// never includes an entry rejected for exceeding the cap. On successful
    /// pages it equals delivered cumulative bytes.
    pub fn output_bytes(&self) -> usize {
        self.output_bytes
    }

    /// Return the next page of at most `page_size` entries. If the session has
    /// already failed with a Git/object error, every call returns that same
    /// typed error without spawning Git (even if the object was restored or
    /// page_size is invalid). Page size is validated on every non-failed call
    /// (`1..=MAX_HISTORY_PAGE_SIZE`). Once the session is terminal (range
    /// exhausted, scan cap, or output cap), further calls are idempotent empty
    /// terminal pages with the same cumulative budgets and partial reasons.
    ///
    /// If a Git/object error occurs mid-page, the session stores that error
    /// and returns it; locally collected entries are discarded and already
    /// consumed work remains in `commits_scanned`/`output_bytes`. The session
    /// can never return a later success page or `complete=true`; open a fresh
    /// session to retry.
    pub fn next_page(&mut self, page_size: usize) -> Result<FileHistoryPage, HistoryError> {
        if let Some(error) = &self.failed_error {
            return Err(error.clone());
        }
        if !(1..=MAX_HISTORY_PAGE_SIZE).contains(&page_size) {
            return Err(HistoryError::InvalidLimit {
                limit: page_size,
                max: MAX_HISTORY_PAGE_SIZE,
            });
        }
        let mut entries = Vec::new();
        while entries.len() < page_size && !self.output_limit_reached {
            let Some(commit) = self.commits.get(self.next_index).cloned() else {
                break;
            };
            let touches = match commit_touches_path(&self.repo_root, &commit, &self.path) {
                Ok(touches) => touches,
                Err(error) => {
                    self.failed_error = Some(error.clone());
                    return Err(error);
                }
            };
            if !touches {
                self.next_index += 1;
                self.commits_scanned += 1;
                continue;
            }
            let entry = match fetch_commit_entry(&self.repo_root, &commit) {
                Ok(entry) => entry,
                Err(error) => {
                    self.failed_error = Some(error.clone());
                    return Err(error);
                }
            };
            let Some(entry) = entry else {
                self.next_index += 1;
                self.commits_scanned += 1;
                self.output_limit_reached = true;
                break;
            };
            let entry_size = serde_json::to_vec(&entry)
                .map(|bytes| bytes.len())
                .unwrap_or(usize::MAX);
            if self.output_bytes.saturating_add(entry_size) > self.max_output_bytes {
                self.next_index += 1;
                self.commits_scanned += 1;
                self.output_limit_reached = true;
                break;
            }
            self.next_index += 1;
            self.commits_scanned += 1;
            self.output_bytes = self.output_bytes.saturating_add(entry_size);
            entries.push(entry);
        }
        let bounded_sequence_end = self.next_index >= self.commits.len();
        let scan_limit_reached = self.has_more_ancestry && bounded_sequence_end;
        let range_exhausted = bounded_sequence_end && !self.has_more_ancestry;
        let has_next = !self.output_limit_reached && !bounded_sequence_end;
        let mut incomplete_reasons = Vec::new();
        if scan_limit_reached {
            incomplete_reasons.push(HistoryIncompleteReason::CommitScanLimitReached);
        }
        if self.output_limit_reached {
            incomplete_reasons.push(HistoryIncompleteReason::OutputByteLimitReached);
        }
        if self.shallow {
            incomplete_reasons.push(HistoryIncompleteReason::ShallowRepository);
        }
        let truncated = scan_limit_reached || self.output_limit_reached;
        let complete = range_exhausted && incomplete_reasons.is_empty();
        Ok(FileHistoryPage {
            recorded_commit: self.recorded_commit.clone(),
            path: self.path.clone(),
            page_size,
            max_commits_scanned: self.max_commits_scanned,
            max_output_bytes: self.max_output_bytes,
            entries,
            commits_scanned: self.commits_scanned,
            output_bytes: self.output_bytes,
            has_next,
            range_exhausted,
            complete,
            truncated,
            shallow: self.shallow,
            renames_followed: false,
            rename_boundary_note: RENAME_BOUNDARY_NOTE,
            incomplete_reasons,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileBlameOptions {
    /// Maximum requested closed line-interval size (1-based inclusive).
    pub max_lines: usize,
    /// Maximum bytes read from the `git blame` stdout pipe.
    pub max_output_bytes: usize,
    /// Maximum wall time for the `git blame` child process.
    pub timeout_ms: u64,
}

impl Default for FileBlameOptions {
    fn default() -> Self {
        Self {
            max_lines: DEFAULT_BLAME_MAX_LINES,
            max_output_bytes: DEFAULT_BLAME_MAX_OUTPUT_BYTES,
            timeout_ms: DEFAULT_BLAME_TIMEOUT_MS,
        }
    }
}

impl FileBlameOptions {
    fn validate(self) -> Result<(), BlameError> {
        if !(1..=MAX_BLAME_MAX_LINES).contains(&self.max_lines) {
            return Err(BlameError::InvalidMaxLines {
                value: self.max_lines,
                max: MAX_BLAME_MAX_LINES,
            });
        }
        if !(1..=MAX_BLAME_MAX_OUTPUT_BYTES).contains(&self.max_output_bytes) {
            return Err(BlameError::InvalidOutputByteCap {
                bytes: self.max_output_bytes,
                max: MAX_BLAME_MAX_OUTPUT_BYTES,
            });
        }
        if !(1..=MAX_BLAME_TIMEOUT_MS).contains(&self.timeout_ms) {
            return Err(BlameError::InvalidTimeoutMs {
                timeout_ms: self.timeout_ms,
                max: MAX_BLAME_TIMEOUT_MS,
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlameIncompleteReason {
    OutputByteLimitReached,
    TimeoutReached,
    ShallowRepository,
}

impl BlameIncompleteReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OutputByteLimitReached => "output_byte_limit_reached",
            Self::TimeoutReached => "timeout_reached",
            Self::ShallowRepository => "shallow_repository",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BlameError {
    #[error(transparent)]
    History(#[from] HistoryError),
    #[error("blame max_lines {value} must be between 1 and {max}")]
    InvalidMaxLines { value: usize, max: usize },
    #[error("blame output byte cap {bytes} must be between 1 and {max}")]
    InvalidOutputByteCap { bytes: usize, max: usize },
    #[error("blame timeout {timeout_ms} ms must be between 1 and {max}")]
    InvalidTimeoutMs { timeout_ms: u64, max: u64 },
    #[error("invalid 1-based closed blame line range {start_line}..={end_line}: {reason}")]
    InvalidLineRange {
        start_line: usize,
        end_line: usize,
        reason: &'static str,
    },
    #[error(
        "blame line range {start_line}..={end_line} has {requested_lines} lines, exceeding max_lines={max_lines}"
    )]
    LineRangeTooLarge {
        start_line: usize,
        end_line: usize,
        requested_lines: usize,
        max_lines: usize,
    },
    #[error(
        "blame line range {start_line}..={end_line} is past EOF for {path:?} at commit {commit} (total_lines={total_lines:?})"
    )]
    LineOutOfRange {
        commit: String,
        path: String,
        start_line: usize,
        end_line: usize,
        total_lines: Option<usize>,
    },
    #[error("unsupported effective git blame configuration {key}: {reason}")]
    UnsupportedConfiguration { key: String, reason: String },
    #[error("malformed git blame porcelain output: {reason}")]
    MalformedOutput { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileBlameLine {
    /// 1-based line number in the requested snapshot path/commit.
    pub line_number: usize,
    /// Full source commit OID returned in the porcelain header.
    pub commit: String,
    /// Porcelain `filename` verbatim (unescaped); never rewritten to the
    /// requested path.
    pub source_path: String,
    /// 1-based original line number in the source commit/path.
    pub original_line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileBlame {
    pub recorded_commit: String,
    pub path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub max_lines: usize,
    pub max_output_bytes: usize,
    pub timeout_ms: u64,
    pub lines: Vec<FileBlameLine>,
    /// Bytes read from the git blame stdout pipe (bounded by max_output_bytes).
    pub output_bytes: usize,
    pub complete: bool,
    pub truncated: bool,
    pub shallow: bool,
    pub moves_copies_followed: bool,
    pub attribution_note: &'static str,
    pub incomplete_reasons: Vec<BlameIncompleteReason>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileDiffOptions {
    pub max_output_bytes: usize,
    pub max_lines: usize,
    pub timeout_ms: u64,
}

impl Default for FileDiffOptions {
    fn default() -> Self {
        Self {
            max_output_bytes: DEFAULT_DIFF_MAX_OUTPUT_BYTES,
            max_lines: DEFAULT_DIFF_MAX_LINES,
            timeout_ms: DEFAULT_DIFF_TIMEOUT_MS,
        }
    }
}

impl FileDiffOptions {
    fn validate(self) -> Result<(), DiffError> {
        if !(1..=MAX_DIFF_MAX_OUTPUT_BYTES).contains(&self.max_output_bytes) {
            return Err(DiffError::InvalidMaxOutputBytes {
                bytes: self.max_output_bytes,
                max: MAX_DIFF_MAX_OUTPUT_BYTES,
            });
        }
        if !(1..=MAX_DIFF_MAX_LINES).contains(&self.max_lines) {
            return Err(DiffError::InvalidMaxLines {
                lines: self.max_lines,
                max: MAX_DIFF_MAX_LINES,
            });
        }
        if !(1..=MAX_DIFF_TIMEOUT_MS).contains(&self.timeout_ms) {
            return Err(DiffError::InvalidTimeoutMs {
                timeout_ms: self.timeout_ms,
                max: MAX_DIFF_TIMEOUT_MS,
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffIncompleteReason {
    OutputByteLimitReached,
    LineLimitReached,
    TimeoutReached,
    ShallowRepository,
}

impl DiffIncompleteReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OutputByteLimitReached => "output_byte_limit_reached",
            Self::LineLimitReached => "line_limit_reached",
            Self::TimeoutReached => "timeout_reached",
            Self::ShallowRepository => "shallow_repository",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DiffError {
    #[error(transparent)]
    History(#[from] HistoryError),
    #[error("diff max_output_bytes {bytes} must be between 1 and {max}")]
    InvalidMaxOutputBytes { bytes: usize, max: usize },
    #[error("diff max_lines {lines} must be between 1 and {max}")]
    InvalidMaxLines { lines: usize, max: usize },
    #[error("diff timeout {timeout_ms} ms must be between 1 and {max}")]
    InvalidTimeoutMs { timeout_ms: u64, max: u64 },
    #[error("pinned diff repository identity mismatch: {reason}")]
    RepositoryIdentityMismatch { reason: String },
    #[error("unsupported diff change for {path:?}: {reason}")]
    UnsupportedChange { path: String, reason: String },
    #[error("effective git diff configuration is not supported ({key}): {reason}")]
    UnsupportedConfiguration { key: String, reason: String },
    #[error("non-text or non-UTF-8 blob at {side} commit {commit} path {path:?}: {reason}")]
    NonTextBlob {
        commit: String,
        path: String,
        side: &'static str,
        reason: &'static str,
    },
    #[error("blob at {side} commit {commit} path {path:?} exceeds text-diff input limit of {max_bytes} bytes")]
    InputBlobTooLarge {
        commit: String,
        path: String,
        side: &'static str,
        max_bytes: usize,
    },
    #[error("malformed git diff output: {reason}")]
    MalformedOutput { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileDiffLineKind {
    Context,
    Deletion,
    Addition,
    NoNewline,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiffLine {
    pub kind: FileDiffLineKind,
    /// 1-based line number in the old commit for Context/Deletion.
    pub old_line: Option<usize>,
    /// 1-based line number in the new commit for Context/Addition.
    pub new_line: Option<usize>,
    /// Content without the unified-diff marker or trailing newline; for
    /// NoNewline this is `"No newline at end of file"`.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiffHunk {
    pub old_start: usize,
    pub old_lines: usize,
    pub new_start: usize,
    pub new_lines: usize,
    pub header: String,
    pub lines: Vec<FileDiffLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    pub old_commit: String,
    pub new_commit: String,
    pub path: String,
    pub old_blob: String,
    pub new_blob: String,
    pub same_blob: bool,
    pub context_lines: usize,
    pub max_output_bytes: usize,
    pub max_lines: usize,
    pub timeout_ms: u64,
    pub hunks: Vec<FileDiffHunk>,
    /// Bytes read from the git diff stdout pipe (bounded by max_output_bytes).
    pub output_bytes: usize,
    /// Number of diff lines (context/deletion/addition/no-newline markers)
    /// returned inside `hunks`.
    pub line_count: usize,
    pub complete: bool,
    pub truncated: bool,
    pub shallow: bool,
    pub diff_note: &'static str,
    pub incomplete_reasons: Vec<DiffIncompleteReason>,
}

#[derive(Debug)]
struct GitOutput {
    success: bool,
    exit_code: Option<i32>,
    stdout: Vec<u8>,
    stdout_truncated: bool,
    stderr: String,
}

fn git_output_failure(operation: &'static str, output: &GitOutput) -> HistoryError {
    HistoryError::GitCommand {
        operation,
        message: if output.stderr.is_empty() {
            "git command exited unsuccessfully".to_string()
        } else {
            output.stderr.clone()
        },
    }
}

fn missing_object_failure(
    object: &str,
    operation: &'static str,
    output: &GitOutput,
) -> HistoryError {
    HistoryError::MissingObject {
        object: object.to_string(),
        reason: if output.stderr.is_empty() {
            format!("git {operation} could not read a required object")
        } else {
            output.stderr.clone()
        },
    }
}

fn valid_rev_list_max_count(arg: &str) -> bool {
    let Some(value) = arg.strip_prefix("--max-count=") else {
        return false;
    };
    if value.is_empty()
        || !value.bytes().all(|byte| byte.is_ascii_digit())
        || (value.len() > 1 && value.starts_with('0'))
    {
        return false;
    }
    let Ok(count) = value.parse::<usize>() else {
        return false;
    };
    (1..=MAX_COMMITS_SCANNED.saturating_add(1)).contains(&count)
}

fn validate_read_only_git_args(args: &[String]) -> Result<(), String> {
    let subcommand = args.first().map(String::as_str).unwrap_or("");
    if !ALLOWED_READ_ONLY_GIT_SUBCOMMANDS.contains(&subcommand) {
        return Err(format!(
            "git subcommand {subcommand:?} is not in the read-only plumbing allowlist"
        ));
    }
    if subcommand == "rev-parse" {
        let allowed = matches!(
            args,
            [_, flag]
                if flag == "--show-toplevel" || flag == "--is-shallow-repository"
        ) || matches!(
            args,
            [_, flag, path] if flag == "--git-path" && path == "info/attributes"
        );
        if !allowed {
            return Err(
                "git rev-parse is allowed only as --show-toplevel, --is-shallow-repository, or --git-path info/attributes"
                    .to_string(),
            );
        }
    }
    if subcommand == "rev-list" {
        let allowed = match args {
            [_, max_count, commit] => {
                valid_rev_list_max_count(max_count) && normalize_commit_id(commit).is_some()
            }
            [_, first_parent, max_count, commit] => {
                first_parent == "--first-parent"
                    && valid_rev_list_max_count(max_count)
                    && normalize_commit_id(commit).is_some()
            }
            _ => false,
        };
        if !allowed {
            return Err(
                "git rev-list is allowed only as [--first-parent] --max-count=<1..=4097> <full-commit>"
                    .to_string(),
            );
        }
    }
    if subcommand == "cat-file" {
        let allowed = match args {
            [_, flag, oid] if flag == "-t" => normalize_commit_id(oid).is_some(),
            [_, kind, oid] if kind == "commit" || kind == "blob" => {
                normalize_commit_id(oid).is_some()
            }
            _ => false,
        };
        if !allowed {
            return Err(
                "git cat-file is allowed only as -t <full-oid> or commit|blob <full-oid>"
                    .to_string(),
            );
        }
    }
    if subcommand == "ls-tree" {
        let allowed = match args {
            [_, nul, commit, separator, path] => {
                nul == "-z"
                    && normalize_commit_id(commit).is_some()
                    && separator == "--"
                    && validate_path(path).is_ok()
            }
            _ => false,
        };
        if !allowed {
            return Err(
                "git ls-tree is allowed only as -z <full-commit> -- <normalized-path>".to_string(),
            );
        }
    }
    if subcommand == "blame" {
        let allowed = match args {
            [_, flag, range_flag, range, commit, separator, path] => {
                flag == "--line-porcelain"
                    && range_flag == "-L"
                    && valid_blame_range_arg(range)
                    && normalize_commit_id(commit).is_some()
                    && separator == "--"
                    && validate_path(path).is_ok()
            }
            _ => false,
        };
        if !allowed {
            return Err(
                "git blame is allowed only as --line-porcelain -L <start>,<end> <full-commit> -- <normalized-path>"
                    .to_string(),
            );
        }
    }
    if subcommand == "diff" {
        let allowed = match args {
            [_, no_ext, no_textconv, no_color, no_renames, src_prefix, dst_prefix, unified, algorithm, old_commit, new_commit, separator, path] => {
                no_ext == "--no-ext-diff"
                    && no_textconv == "--no-textconv"
                    && no_color == "--no-color"
                    && no_renames == "--no-renames"
                    && src_prefix == "--src-prefix=a/"
                    && dst_prefix == "--dst-prefix=b/"
                    && unified == "-U3"
                    && algorithm == "--diff-algorithm=myers"
                    && normalize_commit_id(old_commit).is_some()
                    && normalize_commit_id(new_commit).is_some()
                    && separator == "--"
                    && validate_path(path).is_ok()
            }
            _ => false,
        };
        if !allowed {
            return Err(
                "git diff is allowed only as --no-ext-diff --no-textconv --no-color --no-renames --src-prefix=a/ --dst-prefix=b/ -U3 --diff-algorithm=myers <full-old-commit> <full-new-commit> -- <normalized-path>"
                    .to_string(),
            );
        }
    }
    if subcommand == "var" {
        let allowed = matches!(args, [_, name] if name == "GIT_ATTR_GLOBAL");
        if !allowed {
            return Err("git var is allowed only as var GIT_ATTR_GLOBAL".to_string());
        }
    }
    if subcommand == "config" {
        let valid_key = |key: &str| {
            !key.is_empty()
                && key.len() <= 1024
                && !key.starts_with('-')
                && !key.contains('=')
                && !key.chars().any(char::is_control)
        };
        let allowed = match args {
            [_, flag, key] if flag == "--get" || flag == "--get-all" => {
                valid_key(key)
                    && (READ_ONLY_CONFIG_KEYS.contains(&key.as_str())
                        || (key.starts_with("remote.") && key.ends_with(".promisor")))
            }
            [_, flag, key] if flag == "--get-regexp" => {
                valid_key(key)
                    && (key == PROMISOR_CONFIG_PATTERN
                        || key == BLAME_CONFIG_PATTERN
                        || key == DIFF_CONFIG_PATTERN)
            }
            [_, query_type, flag, key] if query_type == "--type=bool" && flag == "--get-regexp" => {
                valid_key(key) && key == PROMISOR_CONFIG_PATTERN
            }
            [_, query_type, flag, key] if query_type == "--type=bool" && flag == "--get" => {
                valid_key(key) && key == "core.autocrlf"
            }
            _ => false,
        };
        if !allowed {
            return Err(
                "git config is allowed only as read-only --get/--get-all <allowlisted key>, --get-regexp <fixed promisor/blame/diff pattern>, or --type=bool --get-regexp <fixed promisor pattern>"
                    .to_string(),
            );
        }
    }
    Ok(())
}

fn new_git_command() -> Command {
    let mut command = Command::new("git");
    command
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .env("PAGER", "cat")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("LC_ALL", "C")
        // GIT_CONFIG only redirects `git config`, not other Git commands.
        // Remove it from every child so read-only config checks and blame/
        // history see the same repository/global/system configuration view.
        .env_remove("GIT_CONFIG")
        .env_remove("GIT_EXTERNAL_DIFF")
        .env_remove("GIT_DIFF_OPTS")
        // Pinned diff sets GIT_ATTR_SOURCE to the pinned new commit's tree
        // (via run_git_bounded_with_attr_source) and disables the system
        // attributes file. Higher-precedence local files ($GIT_DIR/info/
        // attributes, configured core.attributesFile, default user
        // attributes) are detected and rejected read-only before diff; other
        // git plumbing does not depend on attributes.
        .env_remove("GIT_ATTR_SOURCE")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .stdin(Stdio::null());
    command
}

fn parse_git_version(text: &str) -> Option<(u32, u32)> {
    let rest = text.trim().strip_prefix("git version ")?;
    let version = rest.split_whitespace().next()?;
    let mut parts = version.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    Some((major, minor))
}

fn check_supported_git_version(text: &str) -> Result<(), HistoryError> {
    match parse_git_version(text) {
        Some(version) if version >= GIT_NO_LAZY_FETCH_MIN_VERSION => Ok(()),
        _ => Err(HistoryError::UnsupportedGitVersion {
            found: text.trim().to_string(),
            minimum: GIT_NO_LAZY_FETCH_MIN_VERSION_LABEL.to_string(),
        }),
    }
}

fn ensure_supported_git_version() -> Result<(), HistoryError> {
    let mut command = new_git_command();
    command.arg("--version");
    let output = command.output().map_err(|error| HistoryError::GitCommand {
        operation: "git --version",
        message: format!("failed to start git: {error}"),
    })?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(HistoryError::GitCommand {
            operation: "git --version",
            message: if stderr.is_empty() {
                "git --version exited unsuccessfully".to_string()
            } else {
                stderr
            },
        });
    }
    check_supported_git_version(&stdout)
}

fn run_git(
    repo_root: &Path,
    operation: &'static str,
    args: &[String],
    max_stdout: usize,
) -> Result<GitOutput, HistoryError> {
    validate_read_only_git_args(args)
        .map_err(|message| HistoryError::GitCommand { operation, message })?;
    let mut command = new_git_command();
    command
        .arg("--no-optional-locks")
        .arg("--literal-pathspecs")
        .arg("-C")
        .arg(repo_root)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|error| HistoryError::GitCommand {
        operation,
        message: format!("failed to start git: {error}"),
    })?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| HistoryError::GitCommand {
            operation,
            message: "git stdout pipe unavailable".to_string(),
        })?;
    let stderr = child.stderr.take();
    let stderr_thread = stderr.map(|mut pipe| {
        thread::spawn(move || {
            let mut text = Vec::new();
            let _ = pipe.read_to_end(&mut text);
            text
        })
    });
    let mut stdout = stdout;
    let mut buffer = Vec::new();
    let mut limited = stdout.by_ref().take((max_stdout as u64).saturating_add(1));
    let read_result = limited.read_to_end(&mut buffer);
    let stdout_truncated = buffer.len() > max_stdout;
    if stdout_truncated {
        buffer.truncate(max_stdout);
        let _ = child.kill();
    }
    let status = match read_result {
        Ok(_) => child.wait().map_err(|error| HistoryError::GitCommand {
            operation,
            message: format!("failed to wait for git: {error}"),
        })?,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(HistoryError::GitCommand {
                operation,
                message: format!("failed to read git stdout: {error}"),
            });
        }
    };
    let stderr_bytes = stderr_thread
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    Ok(GitOutput {
        success: status.success(),
        exit_code: status.code(),
        stdout: buffer,
        stdout_truncated,
        stderr: String::from_utf8_lossy(&stderr_bytes).trim().to_string(),
    })
}

fn valid_blame_range_arg(value: &str) -> bool {
    let Some((start, end)) = value.split_once(',') else {
        return false;
    };
    if end.contains(',') {
        return false;
    }
    let (Ok(start), Ok(end)) = (start.parse::<usize>(), end.parse::<usize>()) else {
        return false;
    };
    start >= 1 && end >= start
}

struct BoundedGitOutput {
    success: bool,
    exit_code: Option<i32>,
    stdout: Vec<u8>,
    stdout_truncated: bool,
    stderr: String,
    timed_out: bool,
}

fn run_git_bounded(
    repo_root: &Path,
    operation: &'static str,
    args: &[String],
    max_stdout: usize,
    timeout_ms: u64,
) -> Result<BoundedGitOutput, HistoryError> {
    run_git_bounded_inner(repo_root, operation, args, max_stdout, timeout_ms, None)
}

fn run_git_bounded_with_attr_source(
    repo_root: &Path,
    operation: &'static str,
    args: &[String],
    max_stdout: usize,
    timeout_ms: u64,
    attr_source: &str,
) -> Result<BoundedGitOutput, HistoryError> {
    run_git_bounded_inner(
        repo_root,
        operation,
        args,
        max_stdout,
        timeout_ms,
        Some(attr_source),
    )
}

fn run_git_bounded_inner(
    repo_root: &Path,
    operation: &'static str,
    args: &[String],
    max_stdout: usize,
    timeout_ms: u64,
    attr_source: Option<&str>,
) -> Result<BoundedGitOutput, HistoryError> {
    validate_read_only_git_args(args)
        .map_err(|message| HistoryError::GitCommand { operation, message })?;
    let mut command = new_git_command();
    if let Some(attr_source) = attr_source {
        if normalize_commit_id(attr_source).is_none() {
            return Err(HistoryError::GitCommand {
                operation,
                message: "internal error: invalid attributes source commit".to_string(),
            });
        }
        command.env("GIT_ATTR_SOURCE", attr_source);
    }
    command
        .arg("--no-optional-locks")
        .arg("--literal-pathspecs")
        .arg("-C")
        .arg(repo_root)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|error| HistoryError::GitCommand {
        operation,
        message: format!("failed to start git: {error}"),
    })?;
    let Some(mut stdout_pipe) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(HistoryError::GitCommand {
            operation,
            message: "git stdout pipe unavailable".to_string(),
        });
    };
    let stderr_pipe = child.stderr.take();
    let stdout_limit_flag = Arc::new(AtomicBool::new(false));
    let stdout_flag_reader = Arc::clone(&stdout_limit_flag);
    let (stdout_tx, stdout_rx) = mpsc::channel();
    let stdout_thread = thread::spawn(move || {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut exceeded = false;
        loop {
            match stdout_pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => {
                    if buffer.len().saturating_add(read) > max_stdout {
                        let take = max_stdout.saturating_sub(buffer.len());
                        buffer.extend_from_slice(&chunk[..take]);
                        exceeded = true;
                        stdout_flag_reader.store(true, Ordering::Relaxed);
                        break;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = stdout_tx.send((buffer, exceeded));
    });
    let (stderr_tx, stderr_rx) = mpsc::channel();
    let stderr_thread = stderr_pipe.map(|mut pipe| {
        thread::spawn(move || {
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(read) => {
                        if buffer.len() < MAX_BLAME_STDERR_BYTES {
                            let take = (MAX_BLAME_STDERR_BYTES - buffer.len()).min(read);
                            buffer.extend_from_slice(&chunk[..take]);
                        }
                        // Keep draining so a noisy stderr cannot block git.
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            let _ = stderr_tx.send(buffer);
        })
    });

    let timeout = Duration::from_millis(timeout_ms);
    let start = Instant::now();
    let deadline = start.checked_add(timeout).unwrap_or(start);
    let mut killed_for_output = false;
    let mut timed_out = false;
    let status = loop {
        if !killed_for_output && stdout_limit_flag.load(Ordering::Relaxed) {
            killed_for_output = true;
            let _ = child.kill();
        }
        match child.try_wait() {
            Ok(Some(exit)) => break Some(exit),
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(HistoryError::GitCommand {
                    operation,
                    message: format!("failed to poll git: {error}"),
                });
            }
        }
        let now = Instant::now();
        if now >= deadline {
            timed_out = true;
            let _ = child.kill();
            break child.wait().ok();
        }
        let remaining = deadline.saturating_duration_since(now);
        thread::sleep(remaining.min(Duration::from_millis(5)));
    };
    let reader_grace = Duration::from_millis(500);
    let (stdout, stdout_reader_truncated, stdout_stalled) =
        match stdout_rx.recv_timeout(reader_grace) {
            Ok((buffer, exceeded)) => {
                let _ = stdout_thread.join();
                (buffer, exceeded, false)
            }
            Err(_) => {
                // A descendant may have inherited the pipe; never let pipe
                // draining turn a bounded timeout into an unbounded hang.
                drop(stdout_thread);
                (Vec::new(), false, true)
            }
        };
    let stderr_bytes = match stderr_thread {
        Some(handle) => match stderr_rx.recv_timeout(reader_grace) {
            Ok(buffer) => {
                let _ = handle.join();
                buffer
            }
            Err(_) => {
                drop(handle);
                Vec::new()
            }
        },
        None => Vec::new(),
    };
    let timed_out = timed_out || stdout_stalled;
    let stdout_truncated = stdout_reader_truncated || killed_for_output;
    let success =
        !timed_out && !stdout_truncated && status.map(|exit| exit.success()).unwrap_or(false);
    Ok(BoundedGitOutput {
        success,
        exit_code: status.and_then(|exit| exit.code()),
        stdout,
        stdout_truncated,
        stderr: String::from_utf8_lossy(&stderr_bytes).trim().to_string(),
        timed_out,
    })
}

fn parse_blame_filename(raw: &str) -> Result<String, BlameError> {
    if raw.len() < 2 || !raw.starts_with('"') || !raw.ends_with('"') {
        if raw.is_empty() {
            return Err(BlameError::MalformedOutput {
                reason: "empty blame filename".to_string(),
            });
        }
        return Ok(raw.to_string());
    }
    let inner = &raw[1..raw.len() - 1];
    let mut bytes = Vec::new();
    let mut chars = inner.bytes().peekable();
    while let Some(byte) = chars.next() {
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        let Some(escape) = chars.next() else {
            return Err(BlameError::MalformedOutput {
                reason: "trailing backslash in quoted blame filename".to_string(),
            });
        };
        match escape {
            b'0'..=b'7' => {
                let mut value = (escape - b'0') as u32;
                for _ in 0..2 {
                    let Some(&next) = chars.peek() else {
                        break;
                    };
                    if (b'0'..=b'7').contains(&next) {
                        value = value * 8 + (next - b'0') as u32;
                        chars.next();
                    } else {
                        break;
                    }
                }
                if value > 0xff {
                    return Err(BlameError::MalformedOutput {
                        reason: "octal escape in blame filename out of byte range".to_string(),
                    });
                }
                bytes.push(value as u8);
            }
            b'n' => bytes.push(b'\n'),
            b't' => bytes.push(b'\t'),
            b'r' => bytes.push(b'\r'),
            b'b' => bytes.push(0x08),
            b'f' => bytes.push(0x0c),
            b'v' => bytes.push(0x0b),
            b'a' => bytes.push(0x07),
            b'\\' => bytes.push(b'\\'),
            b'"' => bytes.push(b'"'),
            other => {
                return Err(BlameError::MalformedOutput {
                    reason: format!(
                        "unsupported quoted blame filename escape \\{}",
                        other as char
                    ),
                });
            }
        }
    }
    String::from_utf8(bytes).map_err(|_| BlameError::MalformedOutput {
        reason: "quoted blame filename is not valid UTF-8".to_string(),
    })
}

fn parse_positive_usize(value: &str, field: &str) -> Result<usize, BlameError> {
    value
        .parse::<usize>()
        .ok()
        .filter(|parsed| *parsed >= 1)
        .ok_or_else(|| BlameError::MalformedOutput {
            reason: format!("invalid blame {field}: {value:?}"),
        })
}

fn parse_git_blame_porcelain(
    stdout: &[u8],
    allow_partial: bool,
) -> Result<Vec<FileBlameLine>, BlameError> {
    struct Pending {
        commit: String,
        original_line: usize,
        line_number: usize,
        source_path: Option<String>,
    }
    let segments: Vec<&[u8]> = stdout.split(|byte| *byte == b'\n').collect();
    let ends_with_newline = stdout.last() == Some(&b'\n');
    let mut pending: Option<Pending> = None;
    let mut lines = Vec::new();
    for (index, raw_line) in segments.iter().enumerate() {
        if raw_line.is_empty() {
            continue;
        }
        let is_last_unterminated = index + 1 == segments.len() && !ends_with_newline;
        if is_last_unterminated {
            if allow_partial {
                // A porcelain record is complete only once its trailing
                // content line has its terminating LF. Never accept a
                // truncated last line, including a tab-prefixed content line.
                continue;
            }
            return Err(BlameError::MalformedOutput {
                reason: "unterminated blame output line at end of output".to_string(),
            });
        }
        if raw_line.starts_with(b"\t") {
            let Some(record) = pending.take() else {
                return Err(BlameError::MalformedOutput {
                    reason: "blame content line without a header".to_string(),
                });
            };
            let Some(source_path) = record.source_path else {
                return Err(BlameError::MalformedOutput {
                    reason: format!(
                        "blame line {} missing filename before content",
                        record.line_number
                    ),
                });
            };
            lines.push(FileBlameLine {
                line_number: record.line_number,
                commit: record.commit,
                source_path,
                original_line: record.original_line,
            });
            continue;
        }
        let Ok(text) = std::str::from_utf8(raw_line) else {
            if pending.is_some() {
                // Ignore non-UTF-8 metadata (e.g. legacy author text); only
                // the ASCII header/filename fields participate in the result.
                continue;
            }
            return Err(BlameError::MalformedOutput {
                reason: "non-UTF-8 blame line outside metadata".to_string(),
            });
        };
        let first_token = text.split(' ').next().unwrap_or("");
        if normalize_commit_id(first_token).is_some() {
            if pending.is_some() {
                return Err(BlameError::MalformedOutput {
                    reason: "new blame header before previous content line".to_string(),
                });
            }
            let fields = text.split_whitespace().collect::<Vec<_>>();
            if !(3..=4).contains(&fields.len()) {
                return Err(BlameError::MalformedOutput {
                    reason: format!("unexpected blame header shape: {text:?}"),
                });
            }
            let commit =
                normalize_commit_id(fields[0]).ok_or_else(|| BlameError::MalformedOutput {
                    reason: format!("invalid blame commit in header: {text:?}"),
                })?;
            let original_line = parse_positive_usize(fields[1], "original line")?;
            let line_number = parse_positive_usize(fields[2], "line number")?;
            if fields.len() == 4 {
                let _ = parse_positive_usize(fields[3], "group line count")?;
            }
            pending = Some(Pending {
                commit,
                original_line,
                line_number,
                source_path: None,
            });
        } else if let Some(record) = pending.as_mut() {
            if let Some(filename) = text.strip_prefix("filename ") {
                record.source_path = Some(parse_blame_filename(filename)?);
            }
        } else if !text.trim().is_empty() {
            return Err(BlameError::MalformedOutput {
                reason: format!("unexpected blame line before header: {text:?}"),
            });
        }
    }
    if pending.is_some() && !allow_partial {
        return Err(BlameError::MalformedOutput {
            reason: "incomplete blame record at end of output".to_string(),
        });
    }
    Ok(lines)
}

fn parse_git_blame_total_lines(stderr: &str) -> Option<usize> {
    let marker = "has only ";
    let start = stderr.find(marker)? + marker.len();
    let rest = &stderr[start..];
    let digits = rest
        .chars()
        .take_while(|character| character.is_ascii_digit())
        .collect::<String>();
    digits.parse::<usize>().ok()
}

fn blame_failure_is_missing_object(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    [
        "bad object",
        "unable to read",
        "could not read",
        "cannot read",
        "missing",
        "not a valid object",
        "invalid object",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn normalize_commit_id(value: &str) -> Option<String> {
    if (value.len() == 40 || value.len() == 64)
        && value.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        Some(value.to_ascii_lowercase())
    } else {
        None
    }
}

fn validate_path(path: &str) -> Result<(), HistoryError> {
    let invalid = |reason: &'static str| HistoryError::InvalidPath {
        path: path.to_string(),
        reason,
    };
    if path.is_empty() {
        return Err(invalid("path must not be empty"));
    }
    if path.len() > MAX_PATH_BYTES {
        return Err(invalid("path exceeds 4096 bytes"));
    }
    if path.contains('\0') || path.chars().any(char::is_control) {
        return Err(invalid("path must not contain NUL/control characters"));
    }
    if path.contains('\\') {
        return Err(invalid("path must use forward slashes"));
    }
    if path.starts_with('/') {
        return Err(invalid("path must be repo-relative, not absolute"));
    }
    if path
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(invalid(
            "path must be normalized without '.'/'..'/empty components",
        ));
    }
    Ok(())
}

fn verify_and_canonicalize_repo_root(repo_root: &Path) -> Result<PathBuf, HistoryError> {
    if !repo_root.is_dir() {
        return Err(HistoryError::NotGitRepository {
            reason: "repository root is not a directory".to_string(),
        });
    }
    let output = run_git(
        repo_root,
        "rev-parse --show-toplevel",
        &["rev-parse".to_string(), "--show-toplevel".to_string()],
        MAX_REV_PARSE_OUTPUT_BYTES,
    )?;
    if !output.success {
        return Err(HistoryError::NotGitRepository {
            reason: if output.stderr.is_empty() {
                "git rev-parse --show-toplevel failed".to_string()
            } else {
                output.stderr
            },
        });
    }
    if output.stdout_truncated {
        return Err(HistoryError::GitCommand {
            operation: "rev-parse --show-toplevel",
            message: "git output exceeded bound".to_string(),
        });
    }
    let toplevel = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let root_canon = repo_root
        .canonicalize()
        .map_err(|error| HistoryError::NotGitRepository {
            reason: format!("cannot canonicalize repository root: {error}"),
        })?;
    let toplevel_canon =
        Path::new(&toplevel)
            .canonicalize()
            .map_err(|error| HistoryError::NotGitRepository {
                reason: format!("cannot canonicalize git toplevel: {error}"),
            })?;
    if root_canon != toplevel_canon {
        return Err(HistoryError::NotGitRepository {
            reason: "repository root is not the top-level of its git worktree".to_string(),
        });
    }
    Ok(root_canon)
}

fn verify_repo_root(repo_root: &Path) -> Result<(), HistoryError> {
    verify_and_canonicalize_repo_root(repo_root).map(|_| ())
}

fn config_query_absent_fields(
    success: bool,
    exit_code: Option<i32>,
    stdout: &[u8],
    stderr: &str,
) -> bool {
    !success && exit_code == Some(1) && stdout.is_empty() && stderr.is_empty()
}

fn config_query_absent(output: &GitOutput) -> bool {
    config_query_absent_fields(
        output.success,
        output.exit_code,
        &output.stdout,
        &output.stderr,
    )
}

fn ensure_no_blame_configuration(repo_root: &Path, timeout_ms: u64) -> Result<(), BlameError> {
    // Effective config includes repo local/worktree, global, system, includes
    // and inherited GIT_CONFIG_* environment. Query all blame.* keys with a
    // fixed read-only pattern under the same wall-clock and output bounds as
    // blame itself; fail closed before invoking blame so blame.ignoreRevsFile
    // (which is resolved against the worktree) and other attribution/output-
    // changing keys can never read the worktree or drift same-pin results,
    // even when the referenced file is missing.
    let output = run_git_bounded(
        repo_root,
        "config --get-regexp ^blame\\.",
        &[
            "config".to_string(),
            "--get-regexp".to_string(),
            BLAME_CONFIG_PATTERN.to_string(),
        ],
        MAX_REV_PARSE_OUTPUT_BYTES,
        timeout_ms,
    )?;
    if output.timed_out || output.stdout_truncated {
        return Err(BlameError::History(HistoryError::GitCommand {
            operation: "config --get-regexp ^blame\\.",
            message: if output.timed_out {
                format!("git config query timed out after {timeout_ms} ms")
            } else {
                "git config output exceeded bound".to_string()
            },
        }));
    }
    if output.success {
        let text = String::from_utf8_lossy(&output.stdout);
        if let Some(line) = text.lines().find(|line| !line.trim().is_empty()) {
            let key = line
                .split_whitespace()
                .next()
                .unwrap_or("blame.*")
                .to_string();
            return Err(BlameError::UnsupportedConfiguration {
                key,
                reason: "effective blame configuration can change attribution or read a worktree file; remove blame.* configuration for pinned blame".to_string(),
            });
        }
        if !text.trim().is_empty() {
            return Err(BlameError::UnsupportedConfiguration {
                key: "blame.*".to_string(),
                reason: "effective blame configuration is not empty".to_string(),
            });
        }
        return Err(BlameError::History(HistoryError::GitCommand {
            operation: "config --get-regexp ^blame\\.",
            message: "git config exited successfully with empty output".to_string(),
        }));
    }
    if !config_query_absent_fields(
        output.success,
        output.exit_code,
        &output.stdout,
        &output.stderr,
    ) {
        return Err(BlameError::History(HistoryError::GitCommand {
            operation: "config --get-regexp ^blame\\.",
            message: if output.stderr.is_empty() {
                "git config --get-regexp ^blame\\. failed".to_string()
            } else {
                output.stderr.clone()
            },
        }));
    }
    Ok(())
}

fn ensure_not_partial_clone(repo_root: &Path) -> Result<(), HistoryError> {
    let partial = run_git(
        repo_root,
        "config --get extensions.partialClone",
        &[
            "config".to_string(),
            "--get".to_string(),
            "extensions.partialClone".to_string(),
        ],
        MAX_REV_PARSE_OUTPUT_BYTES,
    )?;
    if partial.stdout_truncated {
        return Err(HistoryError::GitCommand {
            operation: "config --get extensions.partialClone",
            message: "git config output exceeded bound".to_string(),
        });
    }
    if partial.success {
        let value = String::from_utf8_lossy(&partial.stdout).trim().to_string();
        if !value.is_empty() {
            return Err(HistoryError::UnsupportedRepository {
                reason: format!("partial clone configured (extensions.partialClone={value})"),
            });
        }
    } else if !config_query_absent(&partial) {
        return Err(git_output_failure(
            "config --get extensions.partialClone",
            &partial,
        ));
    }

    let promisor = run_git(
        repo_root,
        "config --type=bool --get-regexp remote.*.promisor",
        &[
            "config".to_string(),
            "--type=bool".to_string(),
            "--get-regexp".to_string(),
            PROMISOR_CONFIG_PATTERN.to_string(),
        ],
        MAX_REV_PARSE_OUTPUT_BYTES,
    )?;
    if promisor.stdout_truncated {
        return Err(HistoryError::GitCommand {
            operation: "config --type=bool --get-regexp remote.*.promisor",
            message: "git config output exceeded bound".to_string(),
        });
    }
    if promisor.success {
        let text = String::from_utf8_lossy(&promisor.stdout);
        for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
            let mut fields = line.split_whitespace();
            let key = fields.next().unwrap_or("");
            match fields.next() {
                Some("true") => {
                    return Err(HistoryError::UnsupportedRepository {
                        reason: format!("promisor remote configured ({key})"),
                    });
                }
                Some("false") => continue,
                _ => {
                    return Err(HistoryError::GitCommand {
                        operation: "config --type=bool --get-regexp remote.*.promisor",
                        message: format!("unexpected boolean git config output: {line:?}"),
                    });
                }
            }
        }
    } else if !config_query_absent(&promisor) {
        return Err(git_output_failure(
            "config --type=bool --get-regexp remote.*.promisor",
            &promisor,
        ));
    }
    Ok(())
}

fn repository_is_shallow(repo_root: &Path) -> Result<bool, HistoryError> {
    let output = run_git(
        repo_root,
        "rev-parse --is-shallow-repository",
        &[
            "rev-parse".to_string(),
            "--is-shallow-repository".to_string(),
        ],
        MAX_REV_PARSE_OUTPUT_BYTES,
    )?;
    if !output.success || output.stdout_truncated {
        return Err(git_output_failure(
            "rev-parse --is-shallow-repository",
            &output,
        ));
    }
    match String::from_utf8_lossy(&output.stdout).trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(HistoryError::GitCommand {
            operation: "rev-parse --is-shallow-repository",
            message: format!("unexpected output: {other:?}"),
        }),
    }
}

fn verify_commit(repo_root: &Path, commit: &str) -> Result<(), HistoryError> {
    let output = run_git(
        repo_root,
        "cat-file -t",
        &["cat-file".to_string(), "-t".to_string(), commit.to_string()],
        MAX_REV_PARSE_OUTPUT_BYTES,
    )?;
    if !output.success || output.stdout_truncated {
        return Err(HistoryError::CommitUnavailable {
            commit: commit.to_string(),
            reason: if output.stderr.is_empty() {
                "git cat-file could not read the recorded commit".to_string()
            } else {
                output.stderr
            },
        });
    }
    if String::from_utf8_lossy(&output.stdout).trim() != "commit" {
        return Err(HistoryError::CommitUnavailable {
            commit: commit.to_string(),
            reason: "recorded object is not a commit".to_string(),
        });
    }
    Ok(())
}

fn verify_path_at_commit(repo_root: &Path, commit: &str, path: &str) -> Result<(), HistoryError> {
    let output = run_git(
        repo_root,
        "ls-tree",
        &[
            "ls-tree".to_string(),
            "-z".to_string(),
            commit.to_string(),
            "--".to_string(),
            path.to_string(),
        ],
        MAX_TREE_LOOKUP_BYTES,
    )?;
    if output.stdout_truncated {
        return Err(HistoryError::GitCommand {
            operation: "ls-tree",
            message: "git output exceeded bound".to_string(),
        });
    }
    if !output.success {
        return Err(missing_object_failure(commit, "ls-tree", &output));
    }
    let mut saw_path = false;
    for record in output.stdout.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
            return Err(HistoryError::GitCommand {
                operation: "ls-tree",
                message: "malformed ls-tree record".to_string(),
            });
        };
        let meta = String::from_utf8_lossy(&record[..tab]);
        let mut fields = meta.split_whitespace();
        let _mode = fields.next();
        let kind = fields.next();
        let _oid = fields.next();
        let entry_path = String::from_utf8_lossy(&record[tab + 1..]);
        if entry_path == path {
            saw_path = true;
            if kind != Some("blob") {
                return Err(HistoryError::PathUnavailable {
                    commit: commit.to_string(),
                    path: path.to_string(),
                    reason: "path exists but is not a blob",
                });
            }
        }
    }
    if !saw_path {
        return Err(HistoryError::PathUnavailable {
            commit: commit.to_string(),
            path: path.to_string(),
            reason: "path does not exist in the recorded commit tree",
        });
    }
    Ok(())
}

fn list_ancestors(
    repo_root: &Path,
    commit: &str,
    max_commits: usize,
) -> Result<Vec<String>, HistoryError> {
    let rev_limit = max_commits.checked_add(1).ok_or(HistoryError::GitCommand {
        operation: "rev-list",
        message: "commit scan limit overflow".to_string(),
    })?;
    let output = run_git(
        repo_root,
        "rev-list",
        &[
            "rev-list".to_string(),
            format!("--max-count={rev_limit}"),
            commit.to_string(),
        ],
        MAX_REV_LIST_OUTPUT_BYTES,
    )?;
    if output.stdout_truncated {
        return Err(HistoryError::GitCommand {
            operation: "rev-list",
            message: "git output exceeded bound".to_string(),
        });
    }
    if !output.success {
        return Err(missing_object_failure(commit, "rev-list", &output));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut commits = Vec::new();
    for line in text.lines() {
        let oid = line.trim();
        if oid.is_empty() {
            continue;
        }
        let Some(oid) = normalize_commit_id(oid) else {
            return Err(HistoryError::GitCommand {
                operation: "rev-list",
                message: "malformed commit id in rev-list output".to_string(),
            });
        };
        commits.push(oid);
    }
    if commits.is_empty() {
        return Err(HistoryError::GitCommand {
            operation: "rev-list",
            message: "rev-list returned no commits for a verified commit".to_string(),
        });
    }
    Ok(commits)
}

fn list_first_parent_ancestors(
    repo_root: &Path,
    commit: &str,
    max_commits: usize,
) -> Result<Vec<String>, HistoryError> {
    let rev_limit = max_commits.checked_add(1).ok_or(HistoryError::GitCommand {
        operation: "rev-list",
        message: "commit scan limit overflow".to_string(),
    })?;
    let output = run_git(
        repo_root,
        "rev-list",
        &[
            "rev-list".to_string(),
            "--first-parent".to_string(),
            format!("--max-count={rev_limit}"),
            commit.to_string(),
        ],
        MAX_REV_LIST_OUTPUT_BYTES,
    )?;
    if output.stdout_truncated {
        return Err(HistoryError::GitCommand {
            operation: "rev-list",
            message: "git output exceeded bound".to_string(),
        });
    }
    if !output.success {
        return Err(missing_object_failure(commit, "rev-list", &output));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut commits = Vec::new();
    for line in text.lines() {
        let oid = line.trim();
        if oid.is_empty() {
            continue;
        }
        let Some(oid) = normalize_commit_id(oid) else {
            return Err(HistoryError::GitCommand {
                operation: "rev-list",
                message: "malformed commit id in rev-list output".to_string(),
            });
        };
        commits.push(oid);
    }
    if commits.is_empty() {
        return Err(HistoryError::GitCommand {
            operation: "rev-list",
            message: "rev-list returned no commits for a verified commit".to_string(),
        });
    }
    Ok(commits)
}

enum DirectoryLookup {
    Tree(String),
    NonTree,
    Missing,
}

fn lookup_directory_at_commit(
    repo_root: &Path,
    commit: &str,
    path: &str,
) -> Result<DirectoryLookup, HistoryError> {
    let output = run_git(
        repo_root,
        "ls-tree",
        &[
            "ls-tree".to_string(),
            "-z".to_string(),
            commit.to_string(),
            "--".to_string(),
            path.to_string(),
        ],
        MAX_TREE_LOOKUP_BYTES,
    )?;
    if output.stdout_truncated {
        return Err(HistoryError::GitCommand {
            operation: "ls-tree",
            message: "git output exceeded bound".to_string(),
        });
    }
    if !output.success {
        return Err(missing_object_failure(commit, "ls-tree", &output));
    }
    let mut found = DirectoryLookup::Missing;
    for record in output.stdout.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
            return Err(HistoryError::GitCommand {
                operation: "ls-tree",
                message: "malformed ls-tree record".to_string(),
            });
        };
        // The requested path is UTF-8; with -z Git emits the literal raw path
        // bytes without quoting, so compare exact bytes to avoid prefix hits.
        if &record[tab + 1..] != path.as_bytes() {
            continue;
        }
        let meta = String::from_utf8_lossy(&record[..tab]);
        let mut fields = meta.split_whitespace();
        let _mode = fields.next();
        let kind = fields.next();
        let oid = fields.next();
        if fields.next().is_some() {
            return Err(HistoryError::GitCommand {
                operation: "ls-tree",
                message: "malformed ls-tree record".to_string(),
            });
        }
        match (kind, oid) {
            (Some("tree"), Some(oid)) => {
                let Some(oid) = normalize_commit_id(oid) else {
                    return Err(HistoryError::GitCommand {
                        operation: "ls-tree",
                        message: "malformed tree object id in ls-tree output".to_string(),
                    });
                };
                found = DirectoryLookup::Tree(oid);
            }
            (Some(_), Some(_)) => {
                found = DirectoryLookup::NonTree;
            }
            _ => {
                return Err(HistoryError::GitCommand {
                    operation: "ls-tree",
                    message: "malformed ls-tree record".to_string(),
                });
            }
        }
    }
    Ok(found)
}

/// Verify that one directly compared tree OID exists locally as a tree
/// object. `ls-tree` can list an entry's OID without reading that object, so
/// this bounded `cat-file -t` check distinguishes a path that legitimately
/// has no directory tree from a tree entry whose object is missing locally.
fn verify_tree_object_exists(repo_root: &Path, tree_oid: &str) -> Result<(), HistoryError> {
    let output = run_git(
        repo_root,
        "cat-file -t",
        &[
            "cat-file".to_string(),
            "-t".to_string(),
            tree_oid.to_string(),
        ],
        MAX_REV_PARSE_OUTPUT_BYTES,
    )?;
    if !output.success || output.stdout_truncated {
        return Err(HistoryError::MissingObject {
            object: tree_oid.to_string(),
            reason: if output.stderr.is_empty() {
                "git cat-file could not read a required tree object".to_string()
            } else {
                output.stderr
            },
        });
    }
    let kind = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if kind != "tree" {
        return Err(HistoryError::GitCommand {
            operation: "cat-file -t",
            message: format!("object {tree_oid} referenced as a tree has type {kind:?}"),
        });
    }
    Ok(())
}

fn ensure_tree_object_verified(
    repo_root: &Path,
    tree_oid: &str,
    verified_trees: &mut HashSet<String>,
) -> Result<(), HistoryError> {
    if !verified_trees.insert(tree_oid.to_string()) {
        return Ok(());
    }
    verify_tree_object_exists(repo_root, tree_oid)
}

fn verify_directory_at_commit(
    repo_root: &Path,
    commit: &str,
    path: &str,
    verified_trees: &mut HashSet<String>,
) -> Result<String, DirectoryHistoryError> {
    match lookup_directory_at_commit(repo_root, commit, path)? {
        DirectoryLookup::Tree(oid) => {
            ensure_tree_object_verified(repo_root, &oid, verified_trees)?;
            Ok(oid)
        }
        DirectoryLookup::NonTree => Err(DirectoryHistoryError::DirectoryUnavailable {
            commit: commit.to_string(),
            path: path.to_string(),
            reason: "path exists but is not a tree",
        }),
        DirectoryLookup::Missing => Err(DirectoryHistoryError::DirectoryUnavailable {
            commit: commit.to_string(),
            path: path.to_string(),
            reason: "directory does not exist in the recorded commit tree",
        }),
    }
}

fn cached_directory_tree(
    repo_root: &Path,
    commit: &str,
    path: &str,
    cache: &mut HashMap<String, Option<String>>,
    verified_trees: &mut HashSet<String>,
) -> Result<Option<String>, HistoryError> {
    if let Some(value) = cache.get(commit) {
        return Ok(value.clone());
    }
    let value = match lookup_directory_at_commit(repo_root, commit, path)? {
        // A missing path or a non-tree entry (blob/symlink/gitlink) both mean
        // there is no directory tree at this literal path in that commit.
        DirectoryLookup::Tree(oid) => {
            ensure_tree_object_verified(repo_root, &oid, verified_trees)?;
            Some(oid)
        }
        DirectoryLookup::NonTree | DirectoryLookup::Missing => None,
    };
    cache.insert(commit.to_string(), value.clone());
    Ok(value)
}

fn commit_touches_path(repo_root: &Path, commit: &str, path: &str) -> Result<bool, HistoryError> {
    let output = run_git(
        repo_root,
        "diff-tree",
        &[
            "diff-tree".to_string(),
            "--no-commit-id".to_string(),
            "--name-only".to_string(),
            "-r".to_string(),
            "-m".to_string(),
            "--root".to_string(),
            "-z".to_string(),
            commit.to_string(),
            "--".to_string(),
            path.to_string(),
        ],
        MAX_DIFF_TREE_OUTPUT_BYTES,
    )?;
    if output.stdout_truncated {
        return Err(HistoryError::GitCommand {
            operation: "diff-tree",
            message: "git output exceeded bound".to_string(),
        });
    }
    if !output.success {
        return Err(missing_object_failure(commit, "diff-tree", &output));
    }
    Ok(!output.stdout.is_empty())
}

fn parse_git_ident(value: &str) -> Option<(String, String, i64)> {
    let mut parts = value.rsplitn(3, ' ');
    let _timezone = parts.next()?;
    let timestamp = parts.next()?.parse::<i64>().ok()?;
    let name_email = parts.next()?;
    let (name, email) = name_email.rsplit_once('<')?;
    let email = email.strip_suffix('>')?;
    Some((name.trim().to_string(), email.to_string(), timestamp))
}

fn parse_commit_object(commit: &str, raw: &[u8]) -> Result<FileHistoryEntry, HistoryError> {
    let header_end = raw.windows(2).position(|window| window == b"\n\n");
    let (header_bytes, message_bytes) = match header_end {
        Some(index) => (&raw[..index], &raw[index + 2..]),
        None => (raw, &b""[..]),
    };
    let header = String::from_utf8_lossy(header_bytes);
    let mut parents = Vec::new();
    let mut author: Option<(String, String, i64)> = None;
    let mut committer_time: Option<i64> = None;
    for line in header.lines() {
        if let Some(parent) = line.strip_prefix("parent ") {
            let Some(parent) = normalize_commit_id(parent.trim()) else {
                return Err(HistoryError::MalformedCommit {
                    commit: commit.to_string(),
                    reason: "invalid parent id in commit header".to_string(),
                });
            };
            parents.push(parent);
        } else if let Some(ident) = line.strip_prefix("author ") {
            author = Some(
                parse_git_ident(ident).ok_or_else(|| HistoryError::MalformedCommit {
                    commit: commit.to_string(),
                    reason: "malformed author header".to_string(),
                })?,
            );
        } else if let Some(ident) = line.strip_prefix("committer ") {
            committer_time = Some(
                parse_git_ident(ident)
                    .ok_or_else(|| HistoryError::MalformedCommit {
                        commit: commit.to_string(),
                        reason: "malformed committer header".to_string(),
                    })?
                    .2,
            );
        }
    }
    let (author_name, author_email, author_time) =
        author.ok_or_else(|| HistoryError::MalformedCommit {
            commit: commit.to_string(),
            reason: "missing author header".to_string(),
        })?;
    let committer_time = committer_time.ok_or_else(|| HistoryError::MalformedCommit {
        commit: commit.to_string(),
        reason: "missing committer header".to_string(),
    })?;
    let subject = String::from_utf8_lossy(message_bytes)
        .split('\n')
        .next()
        .unwrap_or("")
        .trim_end_matches('\r')
        .to_string();
    Ok(FileHistoryEntry {
        commit: commit.to_string(),
        parents,
        author_name,
        author_email,
        author_time,
        committer_time,
        subject,
    })
}

fn fetch_commit_entry(
    repo_root: &Path,
    commit: &str,
) -> Result<Option<FileHistoryEntry>, HistoryError> {
    let output = run_git(
        repo_root,
        "cat-file commit",
        &[
            "cat-file".to_string(),
            "commit".to_string(),
            commit.to_string(),
        ],
        MAX_RAW_COMMIT_OBJECT_BYTES,
    )?;
    if output.stdout_truncated {
        return Ok(None);
    }
    if !output.success {
        return Err(HistoryError::MissingObject {
            object: commit.to_string(),
            reason: if output.stderr.is_empty() {
                "git cat-file could not read commit object".to_string()
            } else {
                output.stderr
            },
        });
    }
    parse_commit_object(commit, &output.stdout).map(Some)
}

fn history_with_validated_root(
    repo_root: &Path,
    recorded_commit: &str,
    path: &str,
    options: FileHistoryOptions,
) -> Result<FileHistory, HistoryError> {
    let shallow = repository_is_shallow(repo_root)?;
    verify_commit(repo_root, recorded_commit)?;
    verify_path_at_commit(repo_root, recorded_commit, path)?;
    let commits = list_ancestors(repo_root, recorded_commit, options.max_commits_scanned)?;
    let has_more_ancestry = commits.len() > options.max_commits_scanned;
    let process_count = commits.len().min(options.max_commits_scanned);
    let mut commits_scanned = 0usize;
    let mut selected: Vec<String> = Vec::new();
    let mut limit_reached = false;
    for commit in commits.iter().take(process_count) {
        commits_scanned += 1;
        if commit_touches_path(repo_root, commit, path)? {
            if selected.len() >= options.limit {
                limit_reached = true;
                break;
            }
            selected.push(commit.clone());
        }
    }
    let scan_cap_reached = !limit_reached && has_more_ancestry;
    let mut entries = Vec::new();
    let mut output_bytes = 0usize;
    let mut output_limit_reached = false;
    for commit in &selected {
        let Some(entry) = fetch_commit_entry(repo_root, commit)? else {
            output_limit_reached = true;
            break;
        };
        let entry_size = serde_json::to_vec(&entry)
            .map(|bytes| bytes.len())
            .unwrap_or(usize::MAX);
        if output_bytes.saturating_add(entry_size) > options.max_output_bytes {
            output_limit_reached = true;
            break;
        }
        output_bytes = output_bytes.saturating_add(entry_size);
        entries.push(entry);
    }
    let truncated = limit_reached || scan_cap_reached || output_limit_reached;
    let mut incomplete_reasons = Vec::new();
    if limit_reached {
        incomplete_reasons.push(HistoryIncompleteReason::LimitReached);
    }
    if scan_cap_reached {
        incomplete_reasons.push(HistoryIncompleteReason::CommitScanLimitReached);
    }
    if output_limit_reached {
        incomplete_reasons.push(HistoryIncompleteReason::OutputByteLimitReached);
    }
    if shallow {
        incomplete_reasons.push(HistoryIncompleteReason::ShallowRepository);
    }
    Ok(FileHistory {
        recorded_commit: recorded_commit.to_string(),
        path: path.to_string(),
        limit: options.limit,
        max_commits_scanned: options.max_commits_scanned,
        max_output_bytes: options.max_output_bytes,
        entries,
        commits_scanned,
        output_bytes,
        complete: incomplete_reasons.is_empty(),
        truncated,
        shallow,
        renames_followed: false,
        rename_boundary_note: RENAME_BOUNDARY_NOTE,
        incomplete_reasons,
    })
}

/// Bounded read-only file history starting at a recorded full commit id and a
/// normalized repo-relative path. The repository root must be a single
/// worktree top-level; only object-database plumbing is invoked.
pub fn recent_file_history(
    repo_root: &Path,
    recorded_commit: &str,
    path: &str,
    options: FileHistoryOptions,
) -> Result<FileHistory, HistoryError> {
    options.validate()?;
    let recorded_commit =
        normalize_commit_id(recorded_commit).ok_or_else(|| HistoryError::InvalidCommitId {
            value: recorded_commit.to_string(),
        })?;
    validate_path(path)?;
    ensure_supported_git_version()?;
    verify_repo_root(repo_root)?;
    ensure_not_partial_clone(repo_root)?;
    history_with_validated_root(repo_root, &recorded_commit, path, options)
}

fn recorded_commit_from_snapshot(manifest: &Value) -> Result<String, HistoryError> {
    let source = manifest.get("source_revision").ok_or_else(|| {
        HistoryError::SnapshotRevisionUnavailable {
            kind: "unknown".to_string(),
            status: "unknown".to_string(),
            reason: "generation manifest has no source_revision provenance; rebuild to capture it"
                .to_string(),
        }
    })?;
    let kind = source
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let status = source
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let reason = source
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("source_revision is missing a reason");
    if kind != "git" || status != "clean" {
        return Err(HistoryError::SnapshotRevisionUnavailable {
            kind: kind.to_string(),
            status: status.to_string(),
            reason: reason.to_string(),
        });
    }
    let commit = source
        .get("commit")
        .and_then(Value::as_str)
        .ok_or_else(|| HistoryError::SnapshotRevisionUnavailable {
            kind: kind.to_string(),
            status: status.to_string(),
            reason: "clean source_revision has no commit id".to_string(),
        })?;
    Ok(commit.to_string())
}

/// Query history only from a clean single-repository snapshot manifest's
/// `source_revision` block. Dirty/unknown/legacy/non-Git snapshots are rejected
/// explicitly instead of being treated as empty history.
pub fn recent_file_history_for_snapshot(
    repo_root: &Path,
    manifest: &Value,
    path: &str,
    options: FileHistoryOptions,
) -> Result<FileHistory, HistoryError> {
    let commit = recorded_commit_from_snapshot(manifest)?;
    recent_file_history(repo_root, &commit, path, options)
}

const WORKSPACE_UNKNOWN_SOURCE_REVISION_KEYS: [&str; 7] = [
    "schema_version",
    "kind",
    "status",
    "commit",
    "observed_head",
    "dirty",
    "reason",
];
const WORKSPACE_CAPTURED_SOURCE_REVISION_KEYS: [&str; 8] = [
    "schema_version",
    "kind",
    "status",
    "commit",
    "observed_head",
    "dirty",
    "reason",
    "capture",
];
const WORKSPACE_FULL_CAPTURE_KEYS: [&str; 16] = [
    "captured_files",
    "matched_head_blobs",
    "modified_in_index_count",
    "modified_in_index",
    "modified_in_index_truncated",
    "untracked_in_index_count",
    "untracked_in_index",
    "untracked_in_index_truncated",
    "worktree_dirty_count",
    "worktree_dirty_sample",
    "worktree_dirty_sample_truncated",
    "head_before",
    "head_after",
    "head_changed_during_capture",
    "worktree_changed_during_capture",
    "source_fingerprint",
];
const WORKSPACE_MINIMAL_CAPTURE_KEYS: [&str; 2] = ["captured_files", "source_fingerprint"];
const WORKSPACE_REVISION_OVERRIDE_KEYS: [&str; 3] = ["source", "form", "declared_revision"];
pub(crate) const WORKSPACE_SELECTION_KEYS: [&str; 5] = [
    "schema_version",
    "kind",
    "mode",
    "selected_mounts",
    "captured_files",
];

pub(crate) fn ws_value_has_exact_keys(value: &Value, keys: &[&str]) -> bool {
    value.as_object().is_some_and(|object| {
        object.len() == keys.len() && keys.iter().all(|key| object.contains_key(*key))
    })
}

fn ws_valid_git_commit_id(value: &str) -> bool {
    (value.len() == 40 || value.len() == 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn ws_valid_source_fingerprint(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn ws_optional_commit_field(value: Option<&Value>) -> Option<Option<&str>> {
    match value {
        Some(Value::Null) => Some(None),
        Some(Value::String(text)) if ws_valid_git_commit_id(text) => Some(Some(text.as_str())),
        _ => None,
    }
}

fn ws_optional_bool_field(value: Option<&Value>) -> Option<Option<bool>> {
    match value {
        Some(Value::Null) => Some(None),
        Some(Value::Bool(flag)) => Some(Some(*flag)),
        _ => None,
    }
}

fn ws_capture_sample_tuple(
    capture: &serde_json::Map<String, Value>,
    sample_key: &str,
    count_key: &str,
    trunc_key: &str,
) -> Option<(usize, u64, bool)> {
    let sample = capture.get(sample_key)?.as_array()?;
    if !sample.iter().all(Value::is_string) {
        return None;
    }
    let count = capture.get(count_key)?.as_u64()?;
    let truncated = capture.get(trunc_key)?.as_bool()?;
    Some((sample.len(), count, truncated))
}

fn ws_valid_index_capture_sample(
    capture: &serde_json::Map<String, Value>,
    sample_key: &str,
    count_key: &str,
    trunc_key: &str,
    captured_files: u64,
) -> Option<u64> {
    let (sample_len, count, truncated) =
        ws_capture_sample_tuple(capture, sample_key, count_key, trunc_key)?;
    if sample_len > 50 || count > captured_files {
        return None;
    }
    if truncated {
        if sample_len != 50 || count <= 50 {
            return None;
        }
    } else if count != sample_len as u64 {
        return None;
    }
    Some(count)
}

fn ws_valid_worktree_capture_sample(
    capture: &serde_json::Map<String, Value>,
) -> Option<(usize, u64)> {
    let (sample_len, count, truncated) = ws_capture_sample_tuple(
        capture,
        "worktree_dirty_sample",
        "worktree_dirty_count",
        "worktree_dirty_sample_truncated",
    )?;
    if sample_len > 20 || count < sample_len as u64 || truncated != (count > sample_len as u64) {
        return None;
    }
    Some((sample_len, count))
}

fn ws_valid_full_capture(
    capture: &Value,
    expected_files: u64,
    kind: &str,
    status: &str,
    commit: Option<&str>,
    observed_head: Option<&str>,
    dirty: Option<bool>,
) -> bool {
    if !ws_value_has_exact_keys(capture, &WORKSPACE_FULL_CAPTURE_KEYS) {
        return false;
    }
    let Some(capture) = capture.as_object() else {
        return false;
    };
    let Some(captured_files) = capture.get("captured_files").and_then(Value::as_u64) else {
        return false;
    };
    if captured_files == 0 || captured_files != expected_files {
        return false;
    }
    let Some(matched) = capture.get("matched_head_blobs").and_then(Value::as_u64) else {
        return false;
    };
    if matched > captured_files {
        return false;
    }
    let Some(modified_count) = ws_valid_index_capture_sample(
        capture,
        "modified_in_index",
        "modified_in_index_count",
        "modified_in_index_truncated",
        captured_files,
    ) else {
        return false;
    };
    let Some(untracked_count) = ws_valid_index_capture_sample(
        capture,
        "untracked_in_index",
        "untracked_in_index_count",
        "untracked_in_index_truncated",
        captured_files,
    ) else {
        return false;
    };
    let Some((worktree_sample_len, worktree_count)) = ws_valid_worktree_capture_sample(capture)
    else {
        return false;
    };
    let Some(head_before) = ws_optional_commit_field(capture.get("head_before")) else {
        return false;
    };
    let Some(head_after) = ws_optional_commit_field(capture.get("head_after")) else {
        return false;
    };
    let Some(head_changed) = capture
        .get("head_changed_during_capture")
        .and_then(Value::as_bool)
    else {
        return false;
    };
    if head_changed != (head_before != head_after) {
        return false;
    }
    let Some(worktree_changed) = capture
        .get("worktree_changed_during_capture")
        .and_then(Value::as_bool)
    else {
        return false;
    };
    if !worktree_changed && worktree_sample_len as u64 != worktree_count.min(20) {
        return false;
    }
    let Some(fingerprint) = capture.get("source_fingerprint").and_then(Value::as_str) else {
        return false;
    };
    if !ws_valid_source_fingerprint(fingerprint) {
        return false;
    }
    let counts_match = matched
        .checked_add(modified_count)
        .and_then(|sum| sum.checked_add(untracked_count))
        == Some(captured_files);
    match (kind, status) {
        ("git", "clean") => {
            let Some(commit_id) = commit else {
                return false;
            };
            observed_head == Some(commit_id)
                && dirty == Some(false)
                && head_before == Some(commit_id)
                && head_after == Some(commit_id)
                && !head_changed
                && !worktree_changed
                && matched == captured_files
                && modified_count == 0
                && untracked_count == 0
                && worktree_count == 0
        }
        ("git", "dirty") => {
            commit.is_none()
                && observed_head.is_some_and(|observed| {
                    head_before == Some(observed) && head_after == Some(observed)
                })
                && dirty == Some(true)
                && !head_changed
                && !worktree_changed
                && counts_match
                && (worktree_count > 0
                    || modified_count > 0
                    || untracked_count > 0
                    || matched != captured_files)
        }
        ("git", "unknown") => {
            commit.is_none()
                && dirty.is_none()
                && observed_head.is_none_or(|observed| head_before == Some(observed))
                && (!worktree_changed || worktree_count >= 1)
                && (counts_match || (matched == 0 && modified_count == 0 && untracked_count == 0))
        }
        ("directory", "unknown") => {
            commit.is_none()
                && observed_head.is_none()
                && dirty.is_none()
                && head_before.is_none()
                && head_after.is_none()
                && !head_changed
                && !worktree_changed
                && matched == 0
                && modified_count == 0
                && untracked_count == 0
                && worktree_count == 0
        }
        _ => false,
    }
}

pub(crate) fn ws_valid_source_revision(value: &Value, expected_files: u64) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    if object.get("schema_version").and_then(Value::as_u64) != Some(1) {
        return false;
    }
    let Some(kind) = object.get("kind").and_then(Value::as_str) else {
        return false;
    };
    let Some(status) = object.get("status").and_then(Value::as_str) else {
        return false;
    };
    if ws_value_has_exact_keys(value, &WORKSPACE_UNKNOWN_SOURCE_REVISION_KEYS) {
        return kind == "unknown"
            && status == "unknown"
            && object.get("commit").is_some_and(Value::is_null)
            && object.get("observed_head").is_some_and(Value::is_null)
            && object.get("dirty").is_some_and(Value::is_null)
            && object
                .get("reason")
                .and_then(Value::as_str)
                .is_some_and(|reason| !reason.is_empty());
    }
    if !ws_value_has_exact_keys(value, &WORKSPACE_CAPTURED_SOURCE_REVISION_KEYS) {
        return false;
    }
    let Some(reason) = object.get("reason").and_then(Value::as_str) else {
        return false;
    };
    if reason.is_empty() {
        return false;
    }
    let Some(commit) = ws_optional_commit_field(object.get("commit")) else {
        return false;
    };
    let Some(observed_head) = ws_optional_commit_field(object.get("observed_head")) else {
        return false;
    };
    let Some(dirty) = ws_optional_bool_field(object.get("dirty")) else {
        return false;
    };
    let Some(capture_value) = object.get("capture") else {
        return false;
    };
    let Some(capture) = capture_value.as_object() else {
        return false;
    };
    let Some(captured_files) = capture.get("captured_files").and_then(Value::as_u64) else {
        return false;
    };
    if captured_files != expected_files {
        return false;
    }
    let Some(fingerprint) = capture.get("source_fingerprint").and_then(Value::as_str) else {
        return false;
    };
    if !ws_valid_source_fingerprint(fingerprint) {
        return false;
    }
    if ws_value_has_exact_keys(capture_value, &WORKSPACE_MINIMAL_CAPTURE_KEYS) {
        return kind == "unknown"
            && status == "unknown"
            && commit.is_none()
            && observed_head.is_none()
            && dirty.is_none();
    }
    ws_valid_full_capture(
        capture_value,
        expected_files,
        kind,
        status,
        commit,
        observed_head,
        dirty,
    )
}

pub(crate) fn ws_valid_revision_override(value: &Value) -> bool {
    if !ws_value_has_exact_keys(value, &WORKSPACE_REVISION_OVERRIDE_KEYS) {
        return false;
    }
    let Some(object) = value.as_object() else {
        return false;
    };
    if object.get("source").and_then(Value::as_str) != Some("local_manifest")
        || object.get("form").and_then(Value::as_str) != Some("extend_project")
    {
        return false;
    }
    let Some(declared_revision) = object.get("declared_revision").and_then(Value::as_str) else {
        return false;
    };
    !declared_revision.trim().is_empty()
        && declared_revision.len() <= 1024
        && !declared_revision.chars().any(char::is_control)
}

pub(crate) fn ws_workspace_mount_path_error(mount: &str) -> Option<&'static str> {
    if mount.is_empty() {
        return Some("mount must not be empty");
    }
    if mount.len() > MAX_PATH_BYTES {
        return Some("mount exceeds 4096 bytes");
    }
    if mount.contains('\0') || mount.chars().any(char::is_control) {
        return Some("mount must not contain NUL/control characters");
    }
    if mount.contains('\\') {
        return Some("mount must use forward slashes");
    }
    if mount.starts_with('/') {
        return Some("mount must be workspace-relative, not absolute");
    }
    if mount
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Some("mount must be normalized without '.'/'..'/empty components");
    }
    if mount.contains(':') {
        return Some("mount must not contain ':'");
    }
    None
}

fn ws_valid_workspace_mount(mount: &str) -> bool {
    ws_workspace_mount_path_error(mount).is_none()
}

/// Captured manifest project names are metadata and may repeat across mounts,
/// but they must never be an absolute host-path shape: returning one in the
/// mount-history response would leak a local root path. POSIX absolute paths
/// (leading `/`), Windows drive-prefixed paths (ASCII drive letter followed by
/// `:`) and UNC/root-relative paths (leading `\\`) are rejected; ordinary
/// relative names such as `shared/project` remain valid.
fn ws_project_name_is_absolute_path_shape(name: &str) -> bool {
    let bytes = name.as_bytes();
    name.starts_with('/')
        || name.starts_with('\\')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

fn ws_mounts_overlap(left: &str, right: &str) -> bool {
    left == right
        || left
            .strip_prefix(right)
            .is_some_and(|rest| rest.starts_with('/'))
        || right
            .strip_prefix(left)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn ws_repo_relative_path_for_mount(workspace_path: &str, mount: &str) -> Option<String> {
    let rest = workspace_path.strip_prefix(mount)?.strip_prefix('/')?;
    (!rest.is_empty()).then(|| rest.to_string())
}

struct ValidatedMountEntry {
    name: String,
    mount: String,
    files: u64,
    source_kind: String,
    source_status: String,
    source_reason: String,
    clean_commit: Option<String>,
}

struct ValidatedWorkspaceRepositories {
    entries: Vec<ValidatedMountEntry>,
    raw_block: Value,
}

fn validate_workspace_selection(
    selection: &Value,
    entries: &[ValidatedMountEntry],
    snapshot: &Searcher,
) -> Result<(), String> {
    if !ws_value_has_exact_keys(selection, &WORKSPACE_SELECTION_KEYS) {
        return Err("selection block has an unsupported field set".to_string());
    }
    let Some(object) = selection.as_object() else {
        return Err("selection block is not an object".to_string());
    };
    if object.get("schema_version").and_then(Value::as_u64) != Some(1)
        || object.get("kind").and_then(Value::as_str) != Some("openxref-manifest-mount-subset")
        || object.get("mode").and_then(Value::as_str) != Some("explicit_mounts")
    {
        return Err("selection block has unsupported schema/kind/mode".to_string());
    }
    let Some(raw_mounts) = object.get("selected_mounts").and_then(Value::as_array) else {
        return Err("selection block selected_mounts is not an array".to_string());
    };
    if raw_mounts.is_empty() {
        return Err("selection block selected_mounts must not be empty".to_string());
    }
    let mut selected_mounts = Vec::with_capacity(raw_mounts.len());
    for raw_mount in raw_mounts {
        let Some(mount) = raw_mount.as_str() else {
            return Err("selection block contains a non-string mount".to_string());
        };
        if !ws_valid_workspace_mount(mount) {
            return Err(format!("selection block contains invalid mount {mount:?}"));
        }
        selected_mounts.push(mount);
    }
    if !selected_mounts.windows(2).all(|pair| pair[0] < pair[1]) {
        return Err("selection block selected_mounts is not strictly sorted".to_string());
    }
    let Some(captured_files) = object.get("captured_files").and_then(Value::as_u64) else {
        return Err("selection block captured_files is not an unsigned integer".to_string());
    };
    let repo_mounts: Vec<&str> = entries.iter().map(|entry| entry.mount.as_str()).collect();
    if repo_mounts != selected_mounts {
        return Err(
            "selection block selected_mounts does not match repositories order".to_string(),
        );
    }
    let mut summed_files: u64 = 0;
    for entry in entries {
        let Some(next) = summed_files.checked_add(entry.files) else {
            return Err("selection block file count overflow".to_string());
        };
        summed_files = next;
    }
    if captured_files != summed_files || captured_files != snapshot.file_count() as u64 {
        return Err(
            "selection block captured_files does not match repository/snapshot file counts"
                .to_string(),
        );
    }
    Ok(())
}

fn validate_workspace_repositories(
    snapshot: &Searcher,
) -> Result<ValidatedWorkspaceRepositories, MountFileHistoryError> {
    let invalid = |reason: String| MountFileHistoryError::InvalidWorkspaceRepositories { reason };
    let block = snapshot.workspace_repositories_metadata().ok_or_else(|| {
        MountFileHistoryError::WorkspaceRepositoriesUnavailable {
            reason:
                "generation manifest has no workspace_repositories provenance (legacy/single-repo); rebuild to capture it"
                    .to_string(),
        }
    })?;
    let Some(object) = block.as_object() else {
        return Err(invalid(
            "workspace_repositories block is not an object".to_string(),
        ));
    };
    for required in ["schema_version", "kind", "mode", "repositories"] {
        if !object.contains_key(required) {
            return Err(invalid(format!(
                "workspace_repositories block is missing {required}"
            )));
        }
    }
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "schema_version" | "kind" | "mode" | "repositories" | "selection"
        ) {
            return Err(invalid(format!(
                "workspace_repositories block has unsupported field {key:?}"
            )));
        }
    }
    if object.get("schema_version").and_then(Value::as_u64) != Some(1)
        || object.get("kind").and_then(Value::as_str) != Some("openxref-workspace-repositories")
        || object.get("mode").and_then(Value::as_str) != Some("repo_manifest_mounts")
    {
        return Err(invalid(
            "workspace_repositories block has unsupported schema_version/kind/mode".to_string(),
        ));
    }
    let Some(raw_entries) = object.get("repositories").and_then(Value::as_array) else {
        return Err(invalid(
            "workspace_repositories.repositories is not an array".to_string(),
        ));
    };
    if raw_entries.is_empty() {
        return Err(invalid(
            "workspace_repositories.repositories must not be empty".to_string(),
        ));
    }
    let mut seen_mounts: Vec<&str> = Vec::with_capacity(raw_entries.len());
    let mut parsed: Vec<(&str, &str, u64, &Value)> = Vec::with_capacity(raw_entries.len());
    for entry in raw_entries {
        let Some(entry_object) = entry.as_object() else {
            return Err(invalid(
                "workspace_repositories entry is not an object".to_string(),
            ));
        };
        for required in ["name", "mount", "files", "source_revision"] {
            if !entry_object.contains_key(required) {
                return Err(invalid(format!(
                    "workspace_repositories entry is missing {required}"
                )));
            }
        }
        for key in entry_object.keys() {
            if !matches!(
                key.as_str(),
                "name" | "mount" | "files" | "revision_override" | "source_revision"
            ) {
                return Err(invalid(format!(
                    "workspace_repositories entry has unsupported field {key:?}"
                )));
            }
        }
        let Some(name) = entry_object.get("name").and_then(Value::as_str) else {
            return Err(invalid(
                "workspace_repositories entry name is not a string".to_string(),
            ));
        };
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err(invalid(
                "workspace_repositories entry name is empty or contains control characters"
                    .to_string(),
            ));
        }
        let Some(mount) = entry_object.get("mount").and_then(Value::as_str) else {
            return Err(invalid(
                "workspace_repositories entry mount is not a string".to_string(),
            ));
        };
        if !ws_valid_workspace_mount(mount) {
            return Err(invalid(format!(
                "workspace_repositories entry has invalid mount {mount:?}"
            )));
        }
        let Some(files) = entry_object.get("files").and_then(Value::as_u64) else {
            return Err(invalid(format!(
                "workspace_repositories entry {mount:?} files is not an unsigned integer"
            )));
        };
        if let Some(revision_override) = entry_object.get("revision_override") {
            if !revision_override.is_null() && !ws_valid_revision_override(revision_override) {
                return Err(invalid(format!(
                    "workspace_repositories entry {mount:?} revision_override is invalid"
                )));
            }
        }
        let Some(source_revision) = entry_object.get("source_revision") else {
            return Err(invalid(format!(
                "workspace_repositories entry {mount:?} has no source_revision provenance"
            )));
        };
        for seen in &seen_mounts {
            if ws_mounts_overlap(seen, mount) {
                return Err(invalid(format!(
                    "overlapping/ambiguous captured mounts {seen:?} and {mount:?} are not supported"
                )));
            }
        }
        seen_mounts.push(mount);
        parsed.push((name, mount, files, source_revision));
    }
    let actual_counts = snapshot.workspace_mount_file_counts();
    let mut entries = Vec::with_capacity(parsed.len());
    for (name, mount, files, source_revision) in parsed {
        let actual_files = actual_counts.get(mount).copied().unwrap_or(0);
        if files != actual_files {
            return Err(invalid(format!(
                "workspace_repositories entry {mount:?} files={files} does not match fixed snapshot mount file count {actual_files}"
            )));
        }
        if !ws_valid_source_revision(source_revision, files) {
            return Err(invalid(format!(
                "workspace_repositories entry {mount:?} source_revision is malformed or partial; refusing unverified capture provenance"
            )));
        }
        let source = source_revision.as_object().expect("validated object");
        let kind = source
            .get("kind")
            .and_then(Value::as_str)
            .expect("validated kind")
            .to_string();
        let status = source
            .get("status")
            .and_then(Value::as_str)
            .expect("validated status")
            .to_string();
        let reason = source
            .get("reason")
            .and_then(Value::as_str)
            .expect("validated reason")
            .to_string();
        let clean_commit = if kind == "git" && status == "clean" {
            let raw = source
                .get("commit")
                .and_then(Value::as_str)
                .expect("validated clean commit");
            let normalized = normalize_commit_id(raw).ok_or_else(|| {
                invalid(format!(
                    "workspace_repositories entry {mount:?} clean commit {raw:?} is not a full git OID"
                ))
            })?;
            Some(normalized)
        } else {
            None
        };
        entries.push(ValidatedMountEntry {
            name: name.to_string(),
            mount: mount.to_string(),
            files,
            source_kind: kind,
            source_status: status,
            source_reason: reason,
            clean_commit,
        });
    }
    if let Some(selection) = object.get("selection") {
        if !selection.is_null() {
            validate_workspace_selection(selection, &entries, snapshot).map_err(invalid)?;
        }
    }
    Ok(ValidatedWorkspaceRepositories {
        entries,
        raw_block: block.clone(),
    })
}

fn validate_authorized_mount_roots(
    authorized: &[AuthorizedMountRoot],
) -> Result<(), MountFileHistoryError> {
    let mut seen = HashSet::new();
    for entry in authorized {
        if !ws_valid_workspace_mount(&entry.mount) {
            return Err(MountFileHistoryError::InvalidMountAuthorization {
                reason: format!(
                    "mount key {:?} is not a normalized workspace-relative mount path",
                    entry.mount
                ),
            });
        }
        if !seen.insert(entry.mount.as_str()) {
            return Err(MountFileHistoryError::InvalidMountAuthorization {
                reason: format!(
                    "duplicate/ambiguous authorization for mount {:?}",
                    entry.mount
                ),
            });
        }
        if entry.repo_root.as_os_str().is_empty() || !entry.repo_root.is_absolute() {
            return Err(MountFileHistoryError::InvalidMountAuthorization {
                reason: format!(
                    "authorized root for mount {:?} must be an absolute path",
                    entry.mount
                ),
            });
        }
    }
    Ok(())
}

fn verify_authorized_mount_root(
    snapshot_source_root: &Path,
    mount: &str,
    authorized_root: &Path,
) -> Result<PathBuf, MountFileHistoryError> {
    let root_canon = authorized_root
        .canonicalize()
        .ok()
        .filter(|path| path.is_dir())
        .ok_or_else(|| MountFileHistoryError::MountRootMismatch {
            mount: mount.to_string(),
            reason: "authorized root is not an accessible directory".to_string(),
        })?;
    let expected_canon = snapshot_source_root
        .join(mount)
        .canonicalize()
        .ok()
        .filter(|path| path.is_dir())
        .ok_or_else(|| MountFileHistoryError::MountRootMismatch {
            mount: mount.to_string(),
            reason: "captured workspace root plus mount is not an accessible directory; the authorized root cannot be verified"
                .to_string(),
        })?;
    if root_canon != expected_canon {
        return Err(MountFileHistoryError::MountRootMismatch {
            mount: mount.to_string(),
            reason: "authorized root does not canonicalize to the captured workspace-relative mount root"
                .to_string(),
        });
    }
    Ok(root_canon)
}

struct PreparedMountFileQuery {
    snapshot_identity: WorkspaceHistorySnapshotIdentity,
    mount: String,
    project_name: String,
    recorded_commit: String,
    workspace_path: String,
    repo_relative_path: String,
    repo_root: PathBuf,
    captured_meta: FileMeta,
}

fn prepare_mount_file_for_snapshot(
    snapshot: &Searcher,
    snapshot_id: &str,
    workspace_path: &str,
    authorized_mount_roots: &[AuthorizedMountRoot],
) -> Result<PreparedMountFileQuery, MountFileHistoryError> {
    if snapshot_id != snapshot.snapshot_id() {
        return Err(MountFileHistoryError::SnapshotMismatch {
            requested: snapshot_id.to_string(),
            loaded: snapshot.snapshot_id().to_string(),
        });
    }
    validate_path(workspace_path)?;
    let validated = validate_workspace_repositories(snapshot)?;
    let mut owners: Vec<&ValidatedMountEntry> = validated
        .entries
        .iter()
        .filter(|entry| ws_repo_relative_path_for_mount(workspace_path, &entry.mount).is_some())
        .collect();
    if owners.is_empty() {
        return Err(MountFileHistoryError::MountNotFound {
            path: workspace_path.to_string(),
        });
    }
    if owners.len() > 1 {
        return Err(MountFileHistoryError::AmbiguousMount {
            path: workspace_path.to_string(),
            mounts: owners.iter().map(|entry| entry.mount.clone()).collect(),
        });
    }
    let owner = owners.pop().expect("one owner");
    if ws_project_name_is_absolute_path_shape(&owner.name) {
        return Err(MountFileHistoryError::MountProvenanceUnavailable {
            mount: owner.mount.clone(),
            kind: owner.source_kind.clone(),
            status: owner.source_status.clone(),
            reason: "captured manifest project name has an absolute-path shape and cannot be exposed by mount file history"
                .to_string(),
        });
    }
    let repo_relative_path =
        ws_repo_relative_path_for_mount(workspace_path, &owner.mount).expect("owner remainder");
    validate_path(&repo_relative_path)?;
    let Some(recorded_commit) = owner.clean_commit.clone() else {
        return Err(MountFileHistoryError::MountProvenanceUnavailable {
            mount: owner.mount.clone(),
            kind: owner.source_kind.clone(),
            status: owner.source_status.clone(),
            reason: owner.source_reason.clone(),
        });
    };
    let captured_meta = snapshot
        .store()
        .file_by_path(workspace_path)
        .map_err(|error| MountFileHistoryError::SnapshotStore {
            reason: error.to_string(),
        })?;
    let Some(captured_meta) = captured_meta else {
        return Err(MountFileHistoryError::UncapturedFile {
            path: workspace_path.to_string(),
        });
    };
    if captured_meta.path != workspace_path {
        return Err(MountFileHistoryError::UncapturedFile {
            path: workspace_path.to_string(),
        });
    }
    validate_authorized_mount_roots(authorized_mount_roots)?;
    let authorized_root = authorized_mount_roots
        .iter()
        .find(|entry| entry.mount == owner.mount)
        .ok_or_else(|| MountFileHistoryError::MountNotAuthorized {
            mount: owner.mount.clone(),
        })?;
    let source_root = snapshot
        .source_root()
        .map(Path::to_path_buf)
        .filter(|root| !root.as_os_str().is_empty() && root.is_absolute())
        .ok_or_else(|| MountFileHistoryError::InvalidWorkspaceRepositories {
            reason: "fixed snapshot manifest has no usable absolute captured root; authorized mount root cannot be verified"
                .to_string(),
        })?;
    let repo_root =
        verify_authorized_mount_root(&source_root, &owner.mount, &authorized_root.repo_root)?;
    let snapshot_identity = WorkspaceHistorySnapshotIdentity {
        snapshot_id: snapshot.snapshot_id().to_string(),
        source_root,
        source_revision: snapshot.source_revision_metadata().cloned(),
        workspace_repositories: validated.raw_block,
    };
    Ok(PreparedMountFileQuery {
        snapshot_identity,
        mount: owner.mount.clone(),
        project_name: owner.name.clone(),
        recorded_commit,
        workspace_path: workspace_path.to_string(),
        repo_relative_path,
        repo_root,
        captured_meta,
    })
}

fn map_mount_history_error_to_blame(error: MountFileHistoryError) -> MountFileBlameError {
    match error {
        MountFileHistoryError::History(error) => MountFileBlameError::History(error),
        MountFileHistoryError::SnapshotMismatch { requested, loaded } => {
            MountFileBlameError::SnapshotMismatch { requested, loaded }
        }
        MountFileHistoryError::WorkspaceRepositoriesUnavailable { reason } => {
            MountFileBlameError::WorkspaceRepositoriesUnavailable { reason }
        }
        MountFileHistoryError::InvalidWorkspaceRepositories { reason } => {
            MountFileBlameError::InvalidWorkspaceRepositories { reason }
        }
        MountFileHistoryError::InvalidMountAuthorization { reason } => {
            MountFileBlameError::InvalidMountAuthorization { reason }
        }
        MountFileHistoryError::MountNotFound { path } => {
            MountFileBlameError::MountNotFound { path }
        }
        MountFileHistoryError::AmbiguousMount { path, mounts } => {
            MountFileBlameError::AmbiguousMount { path, mounts }
        }
        MountFileHistoryError::UncapturedFile { path } => {
            MountFileBlameError::UncapturedFile { path }
        }
        MountFileHistoryError::MountProvenanceUnavailable {
            mount,
            kind,
            status,
            reason,
        } => MountFileBlameError::MountProvenanceUnavailable {
            mount,
            kind,
            status,
            reason,
        },
        MountFileHistoryError::MountNotAuthorized { mount } => {
            MountFileBlameError::MountNotAuthorized { mount }
        }
        MountFileHistoryError::MountRootMismatch { mount, reason } => {
            MountFileBlameError::MountRootMismatch { mount, reason }
        }
        MountFileHistoryError::SnapshotStore { reason } => {
            MountFileBlameError::SnapshotStore { reason }
        }
    }
}

/// Bounded read-only file history for one literal workspace-relative file that
/// belongs to exactly one captured `.repo` mount of an already-opened fixed
/// multi-repository snapshot (#261).
///
/// The input snapshot identity is the loaded immutable [`Searcher`] handle,
/// an explicit exact `snapshot_id` pin, the complete normalized literal
/// `workspace_path`, and caller-authorized `AuthorizedMountRoot` entries. The
/// API never reads `CURRENT`, a manifest file, live `HEAD`/`CURRENT`, the
/// worktree or a request-selected arbitrary repository root; it also never
/// auto-opens any non-authorized directory. It resolves exact segment-boundary
/// mount ownership from the fixed `workspace_repositories` provenance, rejects
/// overlapping/ambiguous mounts, legacy/unknown/dirty/malformed/partial mount
/// provenance, uncaptured files, wrong snapshot pins, absolute-path-shaped
/// captured project names and mapping/root mismatches before spawning Git,
/// then delegates the actual query to the
/// shared bounded single-root [`recent_file_history`] core at the mount's
/// captured clean commit OID and literal mount-relative path. The result
/// includes the full fixed snapshot identity, unique mount identity/name,
/// actual recorded commit, original workspace path, literal mount-relative
/// path and untouched [`FileHistory`] (same commit scan/output/entry/error/
/// partial/rename-boundary/shallow semantics as #70).
///
/// Metadata limitations are explicit: the manifest does not record a host
/// absolute mount path or remote URL, so an authorized root is verifiable only
/// when it canonicalizes to the fixed snapshot's recorded workspace root plus
/// mount; relocated clones or arbitrary alternate roots fail closed. The
/// manifest also does not list captured file paths, so this API requires the
/// opened snapshot's immutable store to prove `workspace_path` was actually
/// captured. Nested/overlapping mounts, cross-project moves/copies and full
/// tree/multi-repo history remain unsupported.
pub fn recent_mount_file_history_for_snapshot(
    snapshot: &Searcher,
    snapshot_id: &str,
    workspace_path: &str,
    authorized_mount_roots: &[AuthorizedMountRoot],
    options: FileHistoryOptions,
) -> Result<MountFileHistory, MountFileHistoryError> {
    options.validate()?;
    let prepared = prepare_mount_file_for_snapshot(
        snapshot,
        snapshot_id,
        workspace_path,
        authorized_mount_roots,
    )?;
    let history = recent_file_history(
        &prepared.repo_root,
        &prepared.recorded_commit,
        &prepared.repo_relative_path,
        options,
    )?;
    Ok(MountFileHistory {
        snapshot: prepared.snapshot_identity,
        mount: prepared.mount,
        project_name: prepared.project_name,
        recorded_commit: history.recorded_commit.clone(),
        workspace_path: prepared.workspace_path,
        repo_relative_path: prepared.repo_relative_path,
        history,
    })
}

/// Bounded read-only default-semantics line blame for one literal
/// workspace-relative file belonging to exactly one captured `.repo` mount of
/// an already-opened fixed multi-repository snapshot (#281).
///
/// `snapshot_id` must exactly equal the loaded fixed snapshot id; `workspace_path`
/// must be a normalized literal workspace-relative path owned by exactly one
/// captured mount. The mount must have validated clean captured Git provenance
/// with a recorded full commit, the path must be captured in the immutable
/// snapshot store, and caller-authorized [`AuthorizedMountRoot`] entries must
/// map that exact mount to a root canonicalizing to the fixed captured
/// workspace root plus mount. Overlapping/nested manifests, absolute-path
/// project names, dirty/unknown/legacy provenance, uncaptured files, wrong pin,
/// unauthenticated/mismatched/same-OID-alternate roots and invalid blame
/// options/range fail closed with typed errors before any Git child process.
///
/// The actual query delegates unchanged to [`pinned_file_blame`] at the
/// recorded clean commit and literal mount-relative path, preserving its
/// bounded line/time/byte budgets, default Git porcelain attribution (no
/// `-M`/`-C`; source paths remain repo-internal literal porcelain filenames),
/// shallow/partial/missing-object/EOF/configuration semantics, and read-only
/// Git allowlist. The result wraps the untouched [`FileBlame`] with the fixed
/// snapshot identity, mount/project metadata, recorded commit and literal
/// workspace/repo-relative paths. It never reads live HEAD/CURRENT/worktree,
/// never guesses from project names or bare OIDs, never falls back to
/// single-repo blame, and does not support cross-mount moves/copies, cached
/// whole-tree blame or uncaptured revisions.
pub fn pinned_mount_file_blame_for_snapshot(
    snapshot: &Searcher,
    snapshot_id: &str,
    workspace_path: &str,
    start_line: usize,
    end_line: usize,
    authorized_mount_roots: &[AuthorizedMountRoot],
    options: FileBlameOptions,
) -> Result<MountFileBlame, MountFileBlameError> {
    options.validate()?;
    validate_blame_range(start_line, end_line, options.max_lines)?;
    let prepared = prepare_mount_file_for_snapshot(
        snapshot,
        snapshot_id,
        workspace_path,
        authorized_mount_roots,
    )
    .map_err(map_mount_history_error_to_blame)?;
    let blame = pinned_file_blame(
        &prepared.repo_root,
        &prepared.recorded_commit,
        &prepared.repo_relative_path,
        start_line,
        end_line,
        options,
    )?;
    Ok(MountFileBlame {
        snapshot: prepared.snapshot_identity,
        mount: prepared.mount,
        project_name: prepared.project_name,
        recorded_commit: blame.recorded_commit.clone(),
        workspace_path: prepared.workspace_path,
        repo_relative_path: prepared.repo_relative_path,
        blame,
    })
}

/// Open a bounded in-process paged file-history session at a recorded full
/// commit id and normalized repo-relative literal path. Opening performs all
/// read-only repository/version/partial-clone/config validation once, pins
/// the commit and path, and captures the bounded ancestor commit sequence
/// (`max_commits_scanned + 1` lookahead) with one `rev-list` call. Later page
/// calls never re-read HEAD/CURRENT/worktree or re-run queries for already
/// inspected commits. Options and budgets are session-cumulative.
pub fn open_file_history_session(
    repo_root: &Path,
    recorded_commit: &str,
    path: &str,
    options: FileHistorySessionOptions,
) -> Result<FileHistorySession, HistoryError> {
    options.validate()?;
    let recorded_commit =
        normalize_commit_id(recorded_commit).ok_or_else(|| HistoryError::InvalidCommitId {
            value: recorded_commit.to_string(),
        })?;
    validate_path(path)?;
    ensure_supported_git_version()?;
    let repo_root = verify_and_canonicalize_repo_root(repo_root)?;
    ensure_not_partial_clone(&repo_root)?;
    let shallow = repository_is_shallow(&repo_root)?;
    verify_commit(&repo_root, &recorded_commit)?;
    verify_path_at_commit(&repo_root, &recorded_commit, path)?;
    let mut commits = list_ancestors(&repo_root, &recorded_commit, options.max_commits_scanned)?;
    let has_more_ancestry = commits.len() > options.max_commits_scanned;
    commits.truncate(options.max_commits_scanned);
    Ok(FileHistorySession {
        repo_root,
        recorded_commit,
        path: path.to_string(),
        max_commits_scanned: options.max_commits_scanned,
        max_output_bytes: options.max_output_bytes,
        commits,
        has_more_ancestry,
        next_index: 0,
        commits_scanned: 0,
        output_bytes: 0,
        shallow,
        output_limit_reached: false,
        failed_error: None,
    })
}

/// Open a paged history session only from a clean single-repository snapshot
/// manifest's `source_revision` block. Dirty/unknown/legacy/non-Git snapshots
/// are rejected explicitly rather than producing an empty session.
pub fn open_file_history_session_for_snapshot(
    repo_root: &Path,
    manifest: &Value,
    path: &str,
    options: FileHistorySessionOptions,
) -> Result<FileHistorySession, HistoryError> {
    let commit = recorded_commit_from_snapshot(manifest)?;
    open_file_history_session(repo_root, &commit, path, options)
}

fn directory_history_with_validated_root(
    repo_root: &Path,
    recorded_commit: &str,
    path: &str,
    options: DirectoryHistoryOptions,
) -> Result<DirectoryHistory, DirectoryHistoryError> {
    let shallow = repository_is_shallow(repo_root)?;
    verify_commit(repo_root, recorded_commit)?;
    let mut verified_trees = HashSet::new();
    let anchor_tree =
        verify_directory_at_commit(repo_root, recorded_commit, path, &mut verified_trees)?;
    let commits =
        list_first_parent_ancestors(repo_root, recorded_commit, options.max_commits_scanned)?;
    let has_more_ancestry = commits.len() > options.max_commits_scanned;
    let process_count = commits.len().min(options.max_commits_scanned);
    let mut tree_cache = HashMap::new();
    tree_cache.insert(recorded_commit.to_string(), Some(anchor_tree));
    let mut entries = Vec::new();
    let mut commits_scanned = 0usize;
    let mut output_bytes = 0usize;
    let mut output_limit_reached = false;
    let mut next_index = 0usize;
    while next_index < process_count && !output_limit_reached {
        let commit = commits[next_index].clone();
        let has_parent_in_sequence = next_index + 1 < commits.len();
        let (changed, cached_entry) = if has_parent_in_sequence {
            // With `rev-list --first-parent` the next commit in the captured
            // sequence is this commit's first parent. Compare the same literal
            // path's tree OID; never read blobs or per-file diffs.
            let parent = commits[next_index + 1].clone();
            let commit_tree = cached_directory_tree(
                repo_root,
                &commit,
                path,
                &mut tree_cache,
                &mut verified_trees,
            )?;
            let parent_tree = cached_directory_tree(
                repo_root,
                &parent,
                path,
                &mut tree_cache,
                &mut verified_trees,
            )?;
            (commit_tree != parent_tree, None)
        } else if has_more_ancestry {
            // The bounded sequence ended at the scan cap instead of a root or
            // shallow boundary; do not classify the cutoff commit as either.
            (false, None)
        } else {
            // The first-parent sequence reached its oldest available commit.
            // Classify by this commit's own parent headers, never by the
            // repository-wide shallow flag alone (a mixed shallow repository
            // can have a complete first-parent chain ending in a real root).
            let Some(entry) = fetch_commit_entry(repo_root, &commit)? else {
                return Err(HistoryError::GitCommand {
                    operation: "cat-file commit",
                    message: "commit object exceeds read bound while checking first parent"
                        .to_string(),
                }
                .into());
            };
            if entry.parents.is_empty() {
                // Real root commit, even if another branch made the repo
                // globally shallow: compare the directory tree with "no
                // directory" and record creation when present.
                let changed = cached_directory_tree(
                    repo_root,
                    &commit,
                    path,
                    &mut tree_cache,
                    &mut verified_trees,
                )?
                .is_some();
                (changed, Some(entry))
            } else {
                // True shallow boundary: its first parent is unavailable. It
                // must never be mistaken for a true root and recorded as an
                // addition; ShallowRepository keeps the whole result partial.
                (false, Some(entry))
            }
        };
        commits_scanned += 1;
        next_index += 1;
        if !changed {
            continue;
        }
        let entry = match cached_entry {
            Some(entry) => entry,
            None => match fetch_commit_entry(repo_root, &commit)? {
                Some(entry) => entry,
                None => {
                    output_limit_reached = true;
                    break;
                }
            },
        };
        let entry_size = serde_json::to_vec(&entry)
            .map(|bytes| bytes.len())
            .unwrap_or(usize::MAX);
        if output_bytes.saturating_add(entry_size) > options.max_output_bytes {
            output_limit_reached = true;
            break;
        }
        output_bytes = output_bytes.saturating_add(entry_size);
        entries.push(entry);
    }
    let bounded_sequence_end = next_index >= process_count;
    let scan_limit_reached = has_more_ancestry && bounded_sequence_end;
    let range_exhausted = bounded_sequence_end && !has_more_ancestry;
    let has_next = !bounded_sequence_end;
    let mut incomplete_reasons = Vec::new();
    if scan_limit_reached {
        incomplete_reasons.push(HistoryIncompleteReason::CommitScanLimitReached);
    }
    if output_limit_reached {
        incomplete_reasons.push(HistoryIncompleteReason::OutputByteLimitReached);
    }
    if shallow {
        incomplete_reasons.push(HistoryIncompleteReason::ShallowRepository);
    }
    let truncated = scan_limit_reached || output_limit_reached;
    Ok(DirectoryHistory {
        recorded_commit: recorded_commit.to_string(),
        path: path.to_string(),
        max_commits_scanned: options.max_commits_scanned,
        max_output_bytes: options.max_output_bytes,
        entries,
        commits_scanned,
        output_bytes,
        has_next,
        range_exhausted,
        complete: range_exhausted && incomplete_reasons.is_empty(),
        truncated,
        shallow,
        renames_followed: false,
        rename_boundary_note: DIRECTORY_RENAME_BOUNDARY_NOTE,
        incomplete_reasons,
    })
}

/// Bounded read-only first-parent history for one literal non-root directory
/// path at a recorded full commit id. The directory must exist as a Git tree
/// at the recorded commit; a missing directory, a non-tree path and an
/// unavailable commit are explicit typed errors. Each first-parent commit is
/// compared with its first parent's same-path tree OID (tree add/change/delete
/// records the commit once); side-branch commits are not listed, a merge is
/// recorded only when its first-parent tree changed, directory renames are
/// not followed, blobs are never read, and no live HEAD/worktree/CURRENT
/// state is consulted. A shallow repository never turns its boundary commit
/// into a fabricated root creation and is always `complete=false` with
/// `ShallowRepository`. Unknown/missing objects fail typed, never empty
/// complete history.
pub fn directory_first_parent_history(
    repo_root: &Path,
    recorded_commit: &str,
    path: &str,
    options: DirectoryHistoryOptions,
) -> Result<DirectoryHistory, DirectoryHistoryError> {
    options.validate()?;
    let recorded_commit =
        normalize_commit_id(recorded_commit).ok_or_else(|| HistoryError::InvalidCommitId {
            value: recorded_commit.to_string(),
        })?;
    validate_path(path)?;
    ensure_supported_git_version()?;
    verify_repo_root(repo_root)?;
    ensure_not_partial_clone(repo_root)?;
    directory_history_with_validated_root(repo_root, &recorded_commit, path, options)
}

/// Query fixed-snapshot first-parent directory history only from a clean
/// single-repository snapshot manifest's `source_revision` block.
/// Dirty/unknown/legacy/non-Git snapshots are rejected explicitly instead of
/// being treated as empty history.
pub fn directory_first_parent_history_for_snapshot(
    repo_root: &Path,
    manifest: &Value,
    path: &str,
    options: DirectoryHistoryOptions,
) -> Result<DirectoryHistory, DirectoryHistoryError> {
    let commit = recorded_commit_from_snapshot(manifest)?;
    directory_first_parent_history(repo_root, &commit, path, options)
}

/// Opaque, process-local paged directory-history session. Opening binds an
/// already-canonicalized absolute authorized repository root, the fixed clean
/// snapshot commit, the literal directory path, tree caches and cumulative
/// budgets, and captures a bounded first-parent sequence with exactly one
/// `rev-list --first-parent --max-count=max+1`. Subsequent pages inspect only
/// commits not previously inspected, never re-run `rev-list`, never reread
/// HEAD/CURRENT/worktree and continue to work when the caller's CWD changes.
/// It is intentionally neither serializable nor persisted (no cursor/URL/disk
/// format).
///
/// A Git/object/typed error poisons the session permanently: the failing page
/// is not returned, work already consumed by prior iterations of that call
/// stays consumed, and every later `next_page` returns the same stored typed
/// error without spawning Git (even if objects are restored or page_size is
/// invalid). Open a fresh session to retry.
#[derive(Debug)]
pub struct DirectoryHistorySession {
    repo_root: PathBuf,
    recorded_commit: String,
    path: String,
    max_commits_scanned: usize,
    max_output_bytes: usize,
    /// Bounded first-parent sequence including one lookahead parent commit
    /// when the scan cap cut older ancestry.
    commits: Vec<String>,
    process_count: usize,
    has_more_ancestry: bool,
    next_index: usize,
    commits_scanned: usize,
    output_bytes: usize,
    shallow: bool,
    output_limit_reached: bool,
    tree_cache: HashMap<String, Option<String>>,
    verified_trees: HashSet<String>,
    failed_error: Option<DirectoryHistoryError>,
}

impl DirectoryHistorySession {
    pub fn recorded_commit(&self) -> &str {
        &self.recorded_commit
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn max_commits_scanned(&self) -> usize {
        self.max_commits_scanned
    }

    pub fn max_output_bytes(&self) -> usize {
        self.max_output_bytes
    }

    /// Cumulative commits inspected across all pages of this session.
    pub fn commits_scanned(&self) -> usize {
        self.commits_scanned
    }

    /// Cumulative serialized entry JSON bytes accepted across all pages.
    pub fn output_bytes(&self) -> usize {
        self.output_bytes
    }

    /// Return the next page of at most `page_size` entries. Invalid page sizes
    /// (`1..=MAX_DIRECTORY_HISTORY_PAGE_SIZE`) return typed
    /// `HistoryError::InvalidLimit` before any Git call. Once terminal, calls
    /// are idempotent empty terminal pages with unchanged counters/reasons and
    /// no Git calls. After a Git/object error every call returns the same
    /// stored typed error without Git calls.
    pub fn next_page(
        &mut self,
        page_size: usize,
    ) -> Result<DirectoryHistoryPage, DirectoryHistoryError> {
        if let Some(error) = &self.failed_error {
            return Err(error.clone());
        }
        if !(1..=MAX_DIRECTORY_HISTORY_PAGE_SIZE).contains(&page_size) {
            return Err(HistoryError::InvalidLimit {
                limit: page_size,
                max: MAX_DIRECTORY_HISTORY_PAGE_SIZE,
            }
            .into());
        }
        let mut entries = Vec::new();
        while entries.len() < page_size && !self.output_limit_reached {
            if self.next_index >= self.process_count {
                break;
            }
            let commit = self.commits[self.next_index].clone();
            let inspected = inspect_directory_commit_for_session(
                &self.repo_root,
                &self.commits,
                self.next_index,
                &self.path,
                self.has_more_ancestry,
                &mut self.tree_cache,
                &mut self.verified_trees,
            );
            let (changed, cached_entry) = match inspected {
                Ok(value) => value,
                Err(error) => {
                    self.failed_error = Some(error.clone());
                    return Err(error);
                }
            };
            if !changed {
                self.next_index += 1;
                self.commits_scanned += 1;
                continue;
            }
            let entry = match cached_entry {
                Some(entry) => entry,
                None => match fetch_commit_entry(&self.repo_root, &commit) {
                    Ok(Some(entry)) => entry,
                    Ok(None) => {
                        self.next_index += 1;
                        self.commits_scanned += 1;
                        self.output_limit_reached = true;
                        break;
                    }
                    Err(error) => {
                        let error: DirectoryHistoryError = error.into();
                        self.failed_error = Some(error.clone());
                        return Err(error);
                    }
                },
            };
            let entry_size = serde_json::to_vec(&entry)
                .map(|bytes| bytes.len())
                .unwrap_or(usize::MAX);
            self.next_index += 1;
            self.commits_scanned += 1;
            if self.output_bytes.saturating_add(entry_size) > self.max_output_bytes {
                self.output_limit_reached = true;
                break;
            }
            self.output_bytes = self.output_bytes.saturating_add(entry_size);
            entries.push(entry);
        }
        let bounded_sequence_end = self.next_index >= self.process_count;
        let scan_limit_reached = self.has_more_ancestry && bounded_sequence_end;
        let range_exhausted = bounded_sequence_end && !self.has_more_ancestry;
        let has_next = !self.output_limit_reached && !bounded_sequence_end;
        let mut incomplete_reasons = Vec::new();
        if scan_limit_reached {
            incomplete_reasons.push(HistoryIncompleteReason::CommitScanLimitReached);
        }
        if self.output_limit_reached {
            incomplete_reasons.push(HistoryIncompleteReason::OutputByteLimitReached);
        }
        if self.shallow {
            incomplete_reasons.push(HistoryIncompleteReason::ShallowRepository);
        }
        let truncated = scan_limit_reached || self.output_limit_reached;
        Ok(DirectoryHistoryPage {
            recorded_commit: self.recorded_commit.clone(),
            path: self.path.clone(),
            page_size,
            max_commits_scanned: self.max_commits_scanned,
            max_output_bytes: self.max_output_bytes,
            entries,
            commits_scanned: self.commits_scanned,
            output_bytes: self.output_bytes,
            has_next,
            range_exhausted,
            complete: range_exhausted && incomplete_reasons.is_empty(),
            truncated,
            shallow: self.shallow,
            renames_followed: false,
            rename_boundary_note: DIRECTORY_RENAME_BOUNDARY_NOTE,
            incomplete_reasons,
        })
    }
}

fn inspect_directory_commit_for_session(
    repo_root: &Path,
    commits: &[String],
    index: usize,
    path: &str,
    has_more_ancestry: bool,
    tree_cache: &mut HashMap<String, Option<String>>,
    verified_trees: &mut HashSet<String>,
) -> Result<(bool, Option<FileHistoryEntry>), DirectoryHistoryError> {
    let commit = &commits[index];
    let has_parent_in_sequence = index + 1 < commits.len();
    if has_parent_in_sequence {
        let parent = &commits[index + 1];
        let commit_tree =
            cached_directory_tree(repo_root, commit, path, tree_cache, verified_trees)?;
        let parent_tree =
            cached_directory_tree(repo_root, parent, path, tree_cache, verified_trees)?;
        Ok((commit_tree != parent_tree, None))
    } else if has_more_ancestry {
        // The bounded sequence was cut by the scan cap; do not classify the
        // cutoff commit as a root or shallow boundary.
        Ok((false, None))
    } else {
        // Sequence complete: classify the oldest available commit by its own
        // parent header, never by the repository-wide shallow flag alone.
        let Some(entry) = fetch_commit_entry(repo_root, commit)? else {
            return Err(HistoryError::GitCommand {
                operation: "cat-file commit",
                message: "commit object exceeds read bound while checking first parent".to_string(),
            }
            .into());
        };
        if entry.parents.is_empty() {
            let changed =
                cached_directory_tree(repo_root, commit, path, tree_cache, verified_trees)?
                    .is_some();
            Ok((changed, Some(entry)))
        } else {
            // True shallow boundary: its first parent is unavailable; never
            // record the boundary as root creation/deletion.
            Ok((false, Some(entry)))
        }
    }
}

/// Open a bounded process-local paged directory-history session at a recorded
/// full commit id and literal normalized directory path. Opening canonicalizes
/// and stores the authorized repository root, validates Git >=2.45 / partial
/// clone / clean anchor tree, and captures the bounded first-parent sequence
/// (`max_commits_scanned + 1` lookahead) with one `rev-list --first-parent`.
pub fn open_directory_history_session(
    repo_root: &Path,
    recorded_commit: &str,
    path: &str,
    options: DirectoryHistorySessionOptions,
) -> Result<DirectoryHistorySession, DirectoryHistoryError> {
    options.validate()?;
    let recorded_commit =
        normalize_commit_id(recorded_commit).ok_or_else(|| HistoryError::InvalidCommitId {
            value: recorded_commit.to_string(),
        })?;
    validate_path(path)?;
    ensure_supported_git_version()?;
    let repo_root = verify_and_canonicalize_repo_root(repo_root)?;
    ensure_not_partial_clone(&repo_root)?;
    let shallow = repository_is_shallow(&repo_root)?;
    verify_commit(&repo_root, &recorded_commit)?;
    let mut verified_trees = HashSet::new();
    let anchor_tree =
        verify_directory_at_commit(&repo_root, &recorded_commit, path, &mut verified_trees)?;
    let mut tree_cache = HashMap::new();
    tree_cache.insert(recorded_commit.clone(), Some(anchor_tree));
    let commits =
        list_first_parent_ancestors(&repo_root, &recorded_commit, options.max_commits_scanned)?;
    let has_more_ancestry = commits.len() > options.max_commits_scanned;
    let process_count = commits.len().min(options.max_commits_scanned);
    Ok(DirectoryHistorySession {
        repo_root,
        recorded_commit,
        path: path.to_string(),
        max_commits_scanned: options.max_commits_scanned,
        max_output_bytes: options.max_output_bytes,
        commits,
        process_count,
        has_more_ancestry,
        next_index: 0,
        commits_scanned: 0,
        output_bytes: 0,
        shallow,
        output_limit_reached: false,
        tree_cache,
        verified_trees,
        failed_error: None,
    })
}

/// Open a paged directory-history session only from a clean single-repository
/// snapshot manifest's `source_revision` block. Dirty/unknown/legacy/non-Git
/// snapshots are rejected explicitly.
pub fn open_directory_history_session_for_snapshot(
    repo_root: &Path,
    manifest: &Value,
    path: &str,
    options: DirectoryHistorySessionOptions,
) -> Result<DirectoryHistorySession, DirectoryHistoryError> {
    let commit = recorded_commit_from_snapshot(manifest)?;
    open_directory_history_session(repo_root, &commit, path, options)
}

fn validate_blame_range(
    start_line: usize,
    end_line: usize,
    max_lines: usize,
) -> Result<usize, BlameError> {
    if start_line == 0 || end_line == 0 {
        return Err(BlameError::InvalidLineRange {
            start_line,
            end_line,
            reason: "lines are 1-based positive integers",
        });
    }
    let Some(difference) = end_line.checked_sub(start_line) else {
        return Err(BlameError::InvalidLineRange {
            start_line,
            end_line,
            reason: "start_line must be <= end_line",
        });
    };
    if difference >= max_lines {
        return Err(BlameError::LineRangeTooLarge {
            start_line,
            end_line,
            requested_lines: difference.saturating_add(1),
            max_lines,
        });
    }
    Ok(difference + 1)
}

/// Bounded read-only default-semantics Git blame for one 1-based inclusive
/// line range of a normalized repo-relative path at a recorded full commit id.
/// No `-M`/`-C` move/copy detection is enabled and no live HEAD/worktree bytes
/// are read. `max_lines` bounds the request interval; `max_output_bytes` and
/// `timeout_ms` bound the git child process/read. If the child hits the output
/// or time cap, the returned result has `complete=false`/`truncated=true` with
/// explicit `BlameIncompleteReason` values (never `complete=true`). A shallow
/// repository also yields `complete=false` with `ShallowRepository` while
/// partial/promisor repositories are rejected via typed `UnsupportedRepository`.
/// Invalid ranges, ranges past EOF, missing objects, invalid/dirty snapshot
/// provenance and other failures are explicit typed `BlameError`s.
pub fn pinned_file_blame(
    repo_root: &Path,
    recorded_commit: &str,
    path: &str,
    start_line: usize,
    end_line: usize,
    options: FileBlameOptions,
) -> Result<FileBlame, BlameError> {
    options.validate()?;
    let requested_lines = validate_blame_range(start_line, end_line, options.max_lines)?;
    let recorded_commit = normalize_commit_id(recorded_commit).ok_or_else(|| {
        BlameError::History(HistoryError::InvalidCommitId {
            value: recorded_commit.to_string(),
        })
    })?;
    validate_path(path)?;

    ensure_supported_git_version()?;
    verify_repo_root(repo_root)?;
    ensure_not_partial_clone(repo_root)?;
    ensure_no_blame_configuration(repo_root, options.timeout_ms)?;
    let shallow = repository_is_shallow(repo_root)?;
    verify_commit(repo_root, &recorded_commit)?;
    verify_path_at_commit(repo_root, &recorded_commit, path)?;

    let args = vec![
        "blame".to_string(),
        "--line-porcelain".to_string(),
        "-L".to_string(),
        format!("{start_line},{end_line}"),
        recorded_commit.clone(),
        "--".to_string(),
        path.to_string(),
    ];
    let output = run_git_bounded(
        repo_root,
        "blame",
        &args,
        options.max_output_bytes,
        options.timeout_ms,
    )?;
    let stdout_truncated = output.stdout_truncated;
    let timed_out = output.timed_out;
    let allow_partial = stdout_truncated || timed_out;
    if !allow_partial && !output.success {
        if let Some(total_lines) = parse_git_blame_total_lines(&output.stderr) {
            return Err(BlameError::LineOutOfRange {
                commit: recorded_commit,
                path: path.to_string(),
                start_line,
                end_line,
                total_lines: Some(total_lines),
            });
        }
        if blame_failure_is_missing_object(&output.stderr) {
            return Err(BlameError::History(HistoryError::MissingObject {
                object: recorded_commit,
                reason: if output.stderr.is_empty() {
                    format!(
                        "git blame exited unsuccessfully (exit_code={:?})",
                        output.exit_code
                    )
                } else {
                    output.stderr
                },
            }));
        }
        return Err(BlameError::History(HistoryError::GitCommand {
            operation: "blame",
            message: if output.stderr.is_empty() {
                format!(
                    "git blame exited unsuccessfully (exit_code={:?})",
                    output.exit_code
                )
            } else {
                output.stderr
            },
        }));
    }

    let lines = parse_git_blame_porcelain(&output.stdout, allow_partial)?;
    if lines.len() > requested_lines {
        return Err(BlameError::MalformedOutput {
            reason: format!(
                "git blame returned {} lines for a {}-line requested range",
                lines.len(),
                requested_lines
            ),
        });
    }
    for (index, line) in lines.iter().enumerate() {
        let expected_line = start_line + index;
        if line.line_number != expected_line || line.line_number > end_line {
            return Err(BlameError::MalformedOutput {
                reason: format!(
                    "blame line order mismatch: expected snapshot line {expected_line}, got {}",
                    line.line_number
                ),
            });
        }
    }
    if !allow_partial && lines.len() < requested_lines {
        let total_lines = if lines.is_empty() {
            None
        } else {
            Some(start_line + lines.len() - 1)
        };
        return Err(BlameError::LineOutOfRange {
            commit: recorded_commit,
            path: path.to_string(),
            start_line,
            end_line,
            total_lines,
        });
    }

    let mut incomplete_reasons = Vec::new();
    if stdout_truncated {
        incomplete_reasons.push(BlameIncompleteReason::OutputByteLimitReached);
    }
    if timed_out {
        incomplete_reasons.push(BlameIncompleteReason::TimeoutReached);
    }
    if shallow {
        incomplete_reasons.push(BlameIncompleteReason::ShallowRepository);
    }
    let truncated = stdout_truncated || timed_out;
    let complete = incomplete_reasons.is_empty();
    Ok(FileBlame {
        recorded_commit,
        path: path.to_string(),
        start_line,
        end_line,
        max_lines: options.max_lines,
        max_output_bytes: options.max_output_bytes,
        timeout_ms: options.timeout_ms,
        lines,
        output_bytes: output.stdout.len(),
        complete,
        truncated,
        shallow,
        moves_copies_followed: false,
        attribution_note: BLAME_SEMANTICS_NOTE,
        incomplete_reasons,
    })
}

/// Pinned blame using only the clean single-repository snapshot manifest's
/// `source_revision.commit`. Dirty/unknown/legacy/non-Git provenance is
/// rejected explicitly with `BlameError::History(SnapshotRevisionUnavailable)`.
pub fn pinned_file_blame_for_snapshot(
    repo_root: &Path,
    manifest: &Value,
    path: &str,
    start_line: usize,
    end_line: usize,
    options: FileBlameOptions,
) -> Result<FileBlame, BlameError> {
    let commit = recorded_commit_from_snapshot(manifest)?;
    pinned_file_blame(repo_root, &commit, path, start_line, end_line, options)
}

/// `diff.<driver>.textconv` keys only configure textconv (or cachetextconv,
/// which is not matched here). Pinned diff always spawns git diff with
/// `--no-textconv` and compares raw blobs read via `cat-file blob`, so these
/// keys can never run or alter output. Every other `diff.*` key is rejected
/// fail-closed; this keeps the default Git for Windows system
/// `diff.astextplain.textconv` setting from making every pinned diff fail
/// while still refusing anything that can change comparison or output.
fn diff_config_key_is_disabled_by_no_textconv(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.starts_with("diff.")
        && lower.ends_with(".textconv")
        && lower.len() > "diff..textconv".len()
}

fn ensure_no_diff_configuration(repo_root: &Path, timeout_ms: u64) -> Result<(), DiffError> {
    let operation = "config --get-regexp ^diff\\.";
    let output = run_git_bounded(
        repo_root,
        operation,
        &[
            "config".to_string(),
            "--get-regexp".to_string(),
            DIFF_CONFIG_PATTERN.to_string(),
        ],
        MAX_REV_PARSE_OUTPUT_BYTES,
        timeout_ms,
    )?;
    if output.timed_out || output.stdout_truncated {
        return Err(DiffError::History(HistoryError::GitCommand {
            operation,
            message: if output.timed_out {
                format!("git config query timed out after {timeout_ms} ms")
            } else {
                "git config output exceeded bound".to_string()
            },
        }));
    }
    if output.success {
        let text = String::from_utf8_lossy(&output.stdout);
        let mut saw_entry = false;
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            saw_entry = true;
            let key = line
                .split_whitespace()
                .next()
                .unwrap_or("diff.*")
                .to_string();
            if !diff_config_key_is_disabled_by_no_textconv(&key) {
                return Err(DiffError::UnsupportedConfiguration {
                    key,
                    reason: "effective diff.* configuration can change diff output or invoke external diff drivers; remove diff.* configuration for pinned diff (diff.<driver>.textconv is disabled by --no-textconv)".to_string(),
                });
            }
        }
        if !saw_entry {
            return Err(DiffError::History(HistoryError::GitCommand {
                operation,
                message: "git config exited successfully with empty output".to_string(),
            }));
        }
    } else if !config_query_absent_fields(
        output.success,
        output.exit_code,
        &output.stdout,
        &output.stderr,
    ) {
        return Err(DiffError::History(HistoryError::GitCommand {
            operation,
            message: if output.stderr.is_empty() {
                "git config --get-regexp ^diff\\. failed".to_string()
            } else {
                output.stderr
            },
        }));
    }

    // Use Git boolean semantics for core.autocrlf so a valueless key (which
    // Git treats as implicit true) can never look like an empty safe value.
    // Explicit `core.autocrlf = ` parses as false; true/on/1/yes/implicit
    // true and invalid values such as `input` are rejected typed.
    let autocrlf_operation = "config --type=bool --get core.autocrlf";
    let autocrlf = run_git_bounded(
        repo_root,
        autocrlf_operation,
        &[
            "config".to_string(),
            "--type=bool".to_string(),
            "--get".to_string(),
            "core.autocrlf".to_string(),
        ],
        MAX_REV_PARSE_OUTPUT_BYTES,
        timeout_ms,
    )?;
    if autocrlf.timed_out || autocrlf.stdout_truncated {
        return Err(DiffError::History(HistoryError::GitCommand {
            operation: autocrlf_operation,
            message: if autocrlf.timed_out {
                format!("git config query timed out after {timeout_ms} ms")
            } else {
                "git config output exceeded bound".to_string()
            },
        }));
    }
    if autocrlf.success {
        let value = String::from_utf8_lossy(&autocrlf.stdout).trim().to_string();
        match value.as_str() {
            "false" => {}
            "true" => {
                return Err(DiffError::UnsupportedConfiguration {
                    key: "core.autocrlf".to_string(),
                    reason: "effective core.autocrlf is true; pinned diff requires core.autocrlf=false (implicit valueless keys are boolean true)".to_string(),
                });
            }
            other => {
                return Err(DiffError::History(HistoryError::GitCommand {
                    operation: autocrlf_operation,
                    message: format!("unexpected boolean git config output: {other:?}"),
                }));
            }
        }
    } else if !config_query_absent_fields(
        autocrlf.success,
        autocrlf.exit_code,
        &autocrlf.stdout,
        &autocrlf.stderr,
    ) {
        if autocrlf
            .stderr
            .to_ascii_lowercase()
            .contains("bad boolean config value")
        {
            return Err(DiffError::UnsupportedConfiguration {
                key: "core.autocrlf".to_string(),
                reason: format!(
                    "effective core.autocrlf is not a safe boolean; pinned diff requires core.autocrlf=false: {}",
                    autocrlf.stderr
                ),
            });
        }
        return Err(DiffError::History(HistoryError::GitCommand {
            operation: autocrlf_operation,
            message: if autocrlf.stderr.is_empty() {
                format!("git {autocrlf_operation} failed")
            } else {
                autocrlf.stderr
            },
        }));
    }

    // core.eol: reject any configured key, including an explicit or implicit
    // empty value, because only an absent key is known to leave Git's default
    // comparison view untouched.
    let eol_operation = "config --get core.eol";
    let eol = run_git_bounded(
        repo_root,
        eol_operation,
        &[
            "config".to_string(),
            "--get".to_string(),
            "core.eol".to_string(),
        ],
        MAX_REV_PARSE_OUTPUT_BYTES,
        timeout_ms,
    )?;
    if eol.timed_out || eol.stdout_truncated {
        return Err(DiffError::History(HistoryError::GitCommand {
            operation: eol_operation,
            message: if eol.timed_out {
                format!("git config query timed out after {timeout_ms} ms")
            } else {
                "git config output exceeded bound".to_string()
            },
        }));
    }
    if eol.success {
        let value = String::from_utf8_lossy(&eol.stdout).trim().to_string();
        return Err(DiffError::UnsupportedConfiguration {
            key: "core.eol".to_string(),
            reason: format!(
                "effective core.eol={value:?} can affect diff comparison; pinned diff requires core.eol to be unconfigured"
            ),
        });
    }
    if !config_query_absent_fields(eol.success, eol.exit_code, &eol.stdout, &eol.stderr) {
        return Err(DiffError::History(HistoryError::GitCommand {
            operation: eol_operation,
            message: if eol.stderr.is_empty() {
                format!("git {eol_operation} failed")
            } else {
                eol.stderr
            },
        }));
    }

    // core.attributesFile points at an external attributes file that can flip
    // a path to binary/custom diff classification; reject any configured key.
    let attr_file_operation = "config --get core.attributesFile";
    let attr_file = run_git_bounded(
        repo_root,
        attr_file_operation,
        &[
            "config".to_string(),
            "--get".to_string(),
            "core.attributesFile".to_string(),
        ],
        MAX_REV_PARSE_OUTPUT_BYTES,
        timeout_ms,
    )?;
    if attr_file.timed_out || attr_file.stdout_truncated {
        return Err(DiffError::History(HistoryError::GitCommand {
            operation: attr_file_operation,
            message: if attr_file.timed_out {
                format!("git config query timed out after {timeout_ms} ms")
            } else {
                "git config output exceeded bound".to_string()
            },
        }));
    }
    if attr_file.success {
        let value = String::from_utf8_lossy(&attr_file.stdout)
            .trim()
            .to_string();
        return Err(DiffError::UnsupportedConfiguration {
            key: "core.attributesFile".to_string(),
            reason: format!(
                "effective core.attributesFile={value:?} can change diff classification/output; pinned diff requires core.attributesFile to be unconfigured"
            ),
        });
    }
    if !config_query_absent_fields(
        attr_file.success,
        attr_file.exit_code,
        &attr_file.stdout,
        &attr_file.stderr,
    ) {
        return Err(DiffError::History(HistoryError::GitCommand {
            operation: attr_file_operation,
            message: if attr_file.stderr.is_empty() {
                format!("git {attr_file_operation} failed")
            } else {
                attr_file.stderr
            },
        }));
    }

    // core.bigFileThreshold changes Git's built-in binary classification
    // independent of attributes; reject any configured value.
    let big_file_operation = "config --get core.bigFileThreshold";
    let big_file = run_git_bounded(
        repo_root,
        big_file_operation,
        &[
            "config".to_string(),
            "--get".to_string(),
            "core.bigFileThreshold".to_string(),
        ],
        MAX_REV_PARSE_OUTPUT_BYTES,
        timeout_ms,
    )?;
    if big_file.timed_out || big_file.stdout_truncated {
        return Err(DiffError::History(HistoryError::GitCommand {
            operation: big_file_operation,
            message: if big_file.timed_out {
                format!("git config query timed out after {timeout_ms} ms")
            } else {
                "git config output exceeded bound".to_string()
            },
        }));
    }
    if big_file.success {
        let value = String::from_utf8_lossy(&big_file.stdout).trim().to_string();
        return Err(DiffError::UnsupportedConfiguration {
            key: "core.bigFileThreshold".to_string(),
            reason: format!(
                "effective core.bigFileThreshold={value:?} can change diff binary classification; pinned diff requires core.bigFileThreshold to be unconfigured (default is far above the 4 MiB input cap)"
            ),
        });
    }
    if !config_query_absent_fields(
        big_file.success,
        big_file.exit_code,
        &big_file.stdout,
        &big_file.stderr,
    ) {
        return Err(DiffError::History(HistoryError::GitCommand {
            operation: big_file_operation,
            message: if big_file.stderr.is_empty() {
                format!("git {big_file_operation} failed")
            } else {
                big_file.stderr
            },
        }));
    }
    Ok(())
}

/// Accept exactly one Git output line terminated by LF (or CRLF), preserving
/// every other byte (including leading/trailing spaces) and rejecting missing
/// terminators, empty output, or extra CR/LF bytes.
fn parse_single_git_output_line(
    bytes: &[u8],
    operation: &'static str,
    label: &str,
) -> Result<String, DiffError> {
    let text = std::str::from_utf8(bytes).map_err(|_| {
        DiffError::History(HistoryError::GitCommand {
            operation,
            message: format!("{label} output is not valid UTF-8"),
        })
    })?;
    let line = if let Some(stripped) = text.strip_suffix("\r\n") {
        stripped
    } else if let Some(stripped) = text.strip_suffix('\n') {
        stripped
    } else {
        return Err(DiffError::History(HistoryError::GitCommand {
            operation,
            message: format!("{label} output is missing a line terminator"),
        }));
    };
    if line.is_empty() || line.contains('\n') || line.contains('\r') {
        return Err(DiffError::History(HistoryError::GitCommand {
            operation,
            message: format!("unexpected {label} output: {line:?}"),
        }));
    }
    Ok(line.to_string())
}

fn check_attributes_file_override(
    full_path: &Path,
    key: &'static str,
    operation: &'static str,
) -> Result<(), DiffError> {
    match std::fs::metadata(full_path) {
        Ok(metadata) => {
            if metadata.is_file() && metadata.len() == 0 {
                return Ok(());
            }
            Err(DiffError::UnsupportedConfiguration {
                key: key.to_string(),
                reason: format!(
                    "effective git attributes override {:?} is non-empty and can change diff classification/output; remove it for pinned diff",
                    full_path.display().to_string()
                ),
            })
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(DiffError::History(HistoryError::GitCommand {
            operation,
            message: format!(
                "failed to inspect git attributes path {:?}: {error}",
                full_path.display().to_string()
            ),
        })),
    }
}

fn ensure_no_diff_attributes_override(repo_root: &Path, timeout_ms: u64) -> Result<(), DiffError> {
    let operation = "rev-parse --git-path info/attributes";
    let output = run_git_bounded(
        repo_root,
        operation,
        &[
            "rev-parse".to_string(),
            "--git-path".to_string(),
            "info/attributes".to_string(),
        ],
        MAX_REV_PARSE_OUTPUT_BYTES,
        timeout_ms,
    )?;
    if output.timed_out || output.stdout_truncated {
        return Err(DiffError::History(HistoryError::GitCommand {
            operation,
            message: if output.timed_out {
                format!("git rev-parse timed out after {timeout_ms} ms")
            } else {
                "git output exceeded bound".to_string()
            },
        }));
    }
    if !output.success {
        return Err(DiffError::History(HistoryError::GitCommand {
            operation,
            message: if output.stderr.is_empty() {
                "git rev-parse --git-path info/attributes failed".to_string()
            } else {
                output.stderr
            },
        }));
    }
    let raw_path =
        parse_single_git_output_line(&output.stdout, operation, "git rev-parse --git-path")?;
    let path = PathBuf::from(&raw_path);
    let full_path = if path.is_absolute() {
        path
    } else {
        repo_root.join(path)
    };
    check_attributes_file_override(&full_path, "$GIT_DIR/info/attributes", operation)?;

    // Ask Git itself for the effective global (user) attributes path instead
    // of reimplementing XDG/HOME precedence. `git var` runs under the same
    // `-C repo_root` wrapper as other commands, so a relative answer is
    // relative to repo_root; relative XDG_CONFIG_HOME/HOME therefore resolve
    // to the same file Git's diff child reads. Failure/empty/malformed output
    // is fail-closed typed, never guessed.
    let attr_global_operation = "var GIT_ATTR_GLOBAL";
    let attr_global = run_git_bounded(
        repo_root,
        attr_global_operation,
        &["var".to_string(), "GIT_ATTR_GLOBAL".to_string()],
        MAX_REV_PARSE_OUTPUT_BYTES,
        timeout_ms,
    )?;
    if attr_global.timed_out || attr_global.stdout_truncated {
        return Err(DiffError::History(HistoryError::GitCommand {
            operation: attr_global_operation,
            message: if attr_global.timed_out {
                format!("git var GIT_ATTR_GLOBAL timed out after {timeout_ms} ms")
            } else {
                "git var GIT_ATTR_GLOBAL output exceeded bound".to_string()
            },
        }));
    }
    if !attr_global.success {
        return Err(DiffError::History(HistoryError::GitCommand {
            operation: attr_global_operation,
            message: if attr_global.stderr.is_empty() {
                "git var GIT_ATTR_GLOBAL failed; cannot determine global attributes path"
                    .to_string()
            } else {
                format!(
                    "cannot determine global attributes path: {}",
                    attr_global.stderr
                )
            },
        }));
    }
    let raw_global_path = parse_single_git_output_line(
        &attr_global.stdout,
        attr_global_operation,
        "git var GIT_ATTR_GLOBAL",
    )?;
    let global_path = PathBuf::from(&raw_global_path);
    let full_global_path = if global_path.is_absolute() {
        global_path
    } else {
        repo_root.join(global_path)
    };
    check_attributes_file_override(&full_global_path, "GIT_ATTR_GLOBAL", attr_global_operation)?;
    Ok(())
}

enum PathLookup {
    Missing,
    RegularBlob { mode: String, oid: String },
    NonRegular { mode: String, kind: String },
}

fn lookup_path_at_commit(
    repo_root: &Path,
    commit: &str,
    path: &str,
    timeout_ms: u64,
) -> Result<PathLookup, HistoryError> {
    let output = run_git_bounded(
        repo_root,
        "ls-tree",
        &[
            "ls-tree".to_string(),
            "-z".to_string(),
            commit.to_string(),
            "--".to_string(),
            path.to_string(),
        ],
        MAX_TREE_LOOKUP_BYTES,
        timeout_ms,
    )?;
    if output.timed_out {
        return Err(HistoryError::GitCommand {
            operation: "ls-tree",
            message: format!("git ls-tree timed out after {timeout_ms} ms"),
        });
    }
    if output.stdout_truncated {
        return Err(HistoryError::GitCommand {
            operation: "ls-tree",
            message: "git output exceeded bound".to_string(),
        });
    }
    if !output.success {
        return Err(HistoryError::MissingObject {
            object: commit.to_string(),
            reason: if output.stderr.is_empty() {
                "git ls-tree could not read a required object".to_string()
            } else {
                output.stderr
            },
        });
    }
    let mut found: Option<PathLookup> = None;
    for record in output.stdout.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
            return Err(HistoryError::GitCommand {
                operation: "ls-tree",
                message: "malformed ls-tree record".to_string(),
            });
        };
        let meta = String::from_utf8_lossy(&record[..tab]);
        let mut fields = meta.split_whitespace();
        let mode = fields.next().unwrap_or("");
        let kind = fields.next().unwrap_or("");
        let oid = fields.next().unwrap_or("");
        let entry_path = String::from_utf8_lossy(&record[tab + 1..]);
        if entry_path != path {
            continue;
        }
        if kind == "blob" && (mode == "100644" || mode == "100755") {
            if normalize_commit_id(oid).is_none() {
                return Err(HistoryError::GitCommand {
                    operation: "ls-tree",
                    message: "malformed blob object id in ls-tree output".to_string(),
                });
            }
            found = Some(PathLookup::RegularBlob {
                mode: mode.to_string(),
                oid: oid.to_string(),
            });
        } else {
            found = Some(PathLookup::NonRegular {
                mode: mode.to_string(),
                kind: kind.to_string(),
            });
        }
    }
    Ok(found.unwrap_or(PathLookup::Missing))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct TextBlobInfo {
    total_lines: usize,
    missing_trailing_newline: bool,
}

fn read_git_blob_bytes(
    repo_root: &Path,
    commit: &str,
    path: &str,
    side: &'static str,
    blob_oid: &str,
    timeout_ms: u64,
) -> Result<Vec<u8>, DiffError> {
    let output = run_git_bounded(
        repo_root,
        "cat-file blob",
        &[
            "cat-file".to_string(),
            "blob".to_string(),
            blob_oid.to_string(),
        ],
        MAX_DIFF_BLOB_INPUT_BYTES,
        timeout_ms,
    )?;
    if output.timed_out {
        return Err(DiffError::History(HistoryError::GitCommand {
            operation: "cat-file blob",
            message: format!("git cat-file blob timed out after {timeout_ms} ms"),
        }));
    }
    if output.stdout_truncated {
        return Err(DiffError::InputBlobTooLarge {
            commit: commit.to_string(),
            path: path.to_string(),
            side,
            max_bytes: MAX_DIFF_BLOB_INPUT_BYTES,
        });
    }
    if !output.success {
        return Err(DiffError::History(HistoryError::MissingObject {
            object: blob_oid.to_string(),
            reason: if output.stderr.is_empty() {
                "git cat-file blob could not read the blob".to_string()
            } else {
                output.stderr
            },
        }));
    }
    Ok(output.stdout)
}

fn validate_text_blob(
    repo_root: &Path,
    commit: &str,
    path: &str,
    side: &'static str,
    blob_oid: &str,
    timeout_ms: u64,
) -> Result<TextBlobInfo, DiffError> {
    let bytes = read_git_blob_bytes(repo_root, commit, path, side, blob_oid, timeout_ms)?;
    if bytes.contains(&0) {
        return Err(DiffError::NonTextBlob {
            commit: commit.to_string(),
            path: path.to_string(),
            side,
            reason: "blob contains NUL bytes (binary)",
        });
    }
    if std::str::from_utf8(&bytes).is_err() {
        return Err(DiffError::NonTextBlob {
            commit: commit.to_string(),
            path: path.to_string(),
            side,
            reason: "blob is not valid UTF-8",
        });
    }
    let missing_trailing_newline = !bytes.is_empty() && !bytes.ends_with(b"\n");
    let newline_count = bytes.iter().filter(|byte| **byte == b'\n').count();
    let total_lines = if bytes.is_empty() {
        0
    } else {
        newline_count + usize::from(missing_trailing_newline)
    };
    Ok(TextBlobInfo {
        total_lines,
        missing_trailing_newline,
    })
}

struct DiffHunkBuilder {
    old_start: usize,
    old_lines: usize,
    new_start: usize,
    new_lines: usize,
    old_cursor: usize,
    new_cursor: usize,
    old_seen: usize,
    new_seen: usize,
    pending_marker: bool,
    header: String,
    lines: Vec<FileDiffLine>,
}

fn parse_diff_range(text: &str) -> Option<(usize, usize)> {
    if let Some((start, count)) = text.split_once(',') {
        if count.contains(',') {
            return None;
        }
        let start = start.parse::<usize>().ok()?;
        let count = count.parse::<usize>().ok()?;
        Some((start, count))
    } else {
        let start = text.parse::<usize>().ok()?;
        Some((start, 1))
    }
}

fn parse_diff_hunk_header(header: &str) -> Result<(usize, usize, usize, usize), DiffError> {
    let malformed = || DiffError::MalformedOutput {
        reason: format!("invalid diff hunk header: {header:?}"),
    };
    let rest = header.strip_prefix("@@ -").ok_or_else(malformed)?;
    let (old_range, after_old) = rest.split_once(" +").ok_or_else(malformed)?;
    let (new_range, _) = after_old.split_once(" @@").ok_or_else(malformed)?;
    let (old_start, old_lines) = parse_diff_range(old_range).ok_or_else(malformed)?;
    let (new_start, new_lines) = parse_diff_range(new_range).ok_or_else(malformed)?;
    if (old_lines > 0 && old_start == 0) || (new_lines > 0 && new_start == 0) {
        return Err(malformed());
    }
    Ok((old_start, old_lines, new_start, new_lines))
}

fn finalize_diff_hunk(builder: DiffHunkBuilder) -> Result<FileDiffHunk, DiffError> {
    if builder.pending_marker {
        return Err(DiffError::MalformedOutput {
            reason: format!(
                "diff hunk {} is missing a required no-newline marker",
                builder.header
            ),
        });
    }
    if builder.old_seen != builder.old_lines || builder.new_seen != builder.new_lines {
        return Err(DiffError::MalformedOutput {
            reason: format!(
                "diff hunk line counts do not match header {}: old_seen={} new_seen={}",
                builder.header, builder.old_seen, builder.new_seen
            ),
        });
    }
    Ok(FileDiffHunk {
        old_start: builder.old_start,
        old_lines: builder.old_lines,
        new_start: builder.new_start,
        new_lines: builder.new_lines,
        header: builder.header,
        lines: builder.lines,
    })
}

fn parse_git_diff_output_with_meta(
    stdout: &[u8],
    allow_partial: bool,
    max_lines: usize,
    path: &str,
    old_info: TextBlobInfo,
    new_info: TextBlobInfo,
) -> Result<(Vec<FileDiffHunk>, usize, bool), DiffError> {
    if !allow_partial && !stdout.is_empty() && stdout.last() != Some(&b'\n') {
        return Err(DiffError::MalformedOutput {
            reason: "unterminated git diff output line at end of output".to_string(),
        });
    }
    let bytes = if allow_partial && stdout.last() != Some(&b'\n') {
        match stdout.iter().rposition(|byte| *byte == b'\n') {
            Some(position) => &stdout[..=position],
            None => &[][..],
        }
    } else {
        stdout
    };
    let text = std::str::from_utf8(bytes).map_err(|_| DiffError::MalformedOutput {
        reason: "git diff output is not valid UTF-8".to_string(),
    })?;
    let mut raw_lines: Vec<&str> = text.split('\n').collect();
    if raw_lines.last() == Some(&"") {
        raw_lines.pop();
    }
    let mut hunks: Vec<FileDiffHunk> = Vec::new();
    let mut current: Option<DiffHunkBuilder> = None;
    let mut line_count = 0usize;
    let mut line_limit_reached = false;
    let mut saw_hunk = false;
    for line in raw_lines {
        if line.starts_with("@@") {
            if let Some(builder) = current.take() {
                let hunk = finalize_diff_hunk(builder)?;
                if line_count + hunk.lines.len() > max_lines {
                    line_limit_reached = true;
                    break;
                }
                line_count += hunk.lines.len();
                hunks.push(hunk);
            }
            let (old_start, old_lines, new_start, new_lines) = parse_diff_hunk_header(line)?;
            current = Some(DiffHunkBuilder {
                old_start,
                old_lines,
                new_start,
                new_lines,
                old_cursor: if old_lines == 0 { 0 } else { old_start },
                new_cursor: if new_lines == 0 { 0 } else { new_start },
                old_seen: 0,
                new_seen: 0,
                pending_marker: false,
                header: line.to_string(),
                lines: Vec::new(),
            });
            saw_hunk = true;
            continue;
        }
        if let Some(builder) = current.as_mut() {
            if line.is_empty() {
                return Err(DiffError::MalformedOutput {
                    reason: "empty line inside diff hunk".to_string(),
                });
            }
            match line.as_bytes()[0] {
                b' ' => {
                    if builder.pending_marker {
                        return Err(DiffError::MalformedOutput {
                            reason: "missing no-newline marker after previous diff line"
                                .to_string(),
                        });
                    }
                    let text = &line[1..];
                    let old_at_eof = old_info.missing_trailing_newline
                        && builder.old_cursor == old_info.total_lines;
                    let new_at_eof = new_info.missing_trailing_newline
                        && builder.new_cursor == new_info.total_lines;
                    builder.lines.push(FileDiffLine {
                        kind: FileDiffLineKind::Context,
                        old_line: Some(builder.old_cursor),
                        new_line: Some(builder.new_cursor),
                        text: text.to_string(),
                    });
                    builder.old_cursor += 1;
                    builder.new_cursor += 1;
                    builder.old_seen += 1;
                    builder.new_seen += 1;
                    builder.pending_marker = old_at_eof || new_at_eof;
                }
                b'-' => {
                    if builder.pending_marker {
                        return Err(DiffError::MalformedOutput {
                            reason: "missing no-newline marker after previous diff line"
                                .to_string(),
                        });
                    }
                    let text = &line[1..];
                    let old_at_eof = old_info.missing_trailing_newline
                        && builder.old_cursor == old_info.total_lines;
                    builder.lines.push(FileDiffLine {
                        kind: FileDiffLineKind::Deletion,
                        old_line: Some(builder.old_cursor),
                        new_line: None,
                        text: text.to_string(),
                    });
                    builder.old_cursor += 1;
                    builder.old_seen += 1;
                    builder.pending_marker = old_at_eof;
                }
                b'+' => {
                    if builder.pending_marker {
                        return Err(DiffError::MalformedOutput {
                            reason: "missing no-newline marker after previous diff line"
                                .to_string(),
                        });
                    }
                    let text = &line[1..];
                    let new_at_eof = new_info.missing_trailing_newline
                        && builder.new_cursor == new_info.total_lines;
                    builder.lines.push(FileDiffLine {
                        kind: FileDiffLineKind::Addition,
                        old_line: None,
                        new_line: Some(builder.new_cursor),
                        text: text.to_string(),
                    });
                    builder.new_cursor += 1;
                    builder.new_seen += 1;
                    builder.pending_marker = new_at_eof;
                }
                b'\\' => {
                    if !line.starts_with("\\ ") {
                        return Err(DiffError::MalformedOutput {
                            reason: format!("unexpected diff marker line: {line:?}"),
                        });
                    }
                    if !builder.pending_marker {
                        return Err(DiffError::MalformedOutput {
                            reason: "unexpected no-newline marker with no EOF line pending"
                                .to_string(),
                        });
                    }
                    builder.pending_marker = false;
                    builder.lines.push(FileDiffLine {
                        kind: FileDiffLineKind::NoNewline,
                        old_line: None,
                        new_line: None,
                        text: line[2..].to_string(),
                    });
                }
                _ => {
                    return Err(DiffError::MalformedOutput {
                        reason: format!("unexpected diff hunk line: {line:?}"),
                    });
                }
            }
            if builder.old_seen > builder.old_lines || builder.new_seen > builder.new_lines {
                return Err(DiffError::MalformedOutput {
                    reason: format!("diff hunk exceeded header line counts: {}", builder.header),
                });
            }
            continue;
        }
        if line.starts_with("Binary files ") || line.starts_with("Binary file ") {
            return Err(DiffError::UnsupportedChange {
                path: path.to_string(),
                reason: "git treats the path as binary; only UTF-8 text blobs are supported"
                    .to_string(),
            });
        }
        if line.starts_with("old mode ")
            || line.starts_with("new mode ")
            || line.starts_with("new file mode ")
            || line.starts_with("deleted file mode ")
            || line.starts_with("rename from ")
            || line.starts_with("rename to ")
            || line.starts_with("similarity index ")
            || line.starts_with("dissimilarity index ")
        {
            return Err(DiffError::UnsupportedChange {
                path: path.to_string(),
                reason: "git diff reported a mode/rename/file-lifecycle change; only same-path text modifications are supported"
                    .to_string(),
            });
        }
        if line.starts_with("diff --git ")
            || line.starts_with("index ")
            || line.starts_with("--- ")
            || line.starts_with("+++ ")
        {
            continue;
        }
        if line.is_empty() {
            continue;
        }
        return Err(DiffError::MalformedOutput {
            reason: format!("unexpected git diff line: {line:?}"),
        });
    }
    if let Some(builder) = current.take() {
        let complete = !builder.pending_marker
            && builder.old_seen == builder.old_lines
            && builder.new_seen == builder.new_lines;
        if complete {
            let hunk = finalize_diff_hunk(builder)?;
            if line_count + hunk.lines.len() > max_lines {
                line_limit_reached = true;
            } else {
                line_count += hunk.lines.len();
                hunks.push(hunk);
            }
        } else if !allow_partial {
            return Err(DiffError::MalformedOutput {
                reason: "incomplete final diff hunk".to_string(),
            });
        }
    }
    if !saw_hunk && !allow_partial {
        return Err(DiffError::MalformedOutput {
            reason: "git diff produced no hunks for differing text blobs".to_string(),
        });
    }
    Ok((hunks, line_count, line_limit_reached))
}

#[cfg(test)]
fn parse_git_diff_output(
    stdout: &[u8],
    allow_partial: bool,
    max_lines: usize,
    path: &str,
) -> Result<(Vec<FileDiffHunk>, usize, bool), DiffError> {
    parse_git_diff_output_with_meta(
        stdout,
        allow_partial,
        max_lines,
        path,
        TextBlobInfo::default(),
        TextBlobInfo::default(),
    )
}

fn canonical_repo_dir(path: &Path) -> Option<PathBuf> {
    let canonical = path.canonicalize().ok()?;
    canonical.is_dir().then_some(canonical)
}

fn verify_snapshot_repository_identity(
    repo_root: &Path,
    old_manifest: &Value,
    new_manifest: &Value,
) -> Result<(), DiffError> {
    let root_canon = canonical_repo_dir(repo_root).ok_or_else(|| {
        DiffError::History(HistoryError::NotGitRepository {
            reason: "authorized repository root is not a directory".to_string(),
        })
    })?;
    for (label, manifest) in [("old", old_manifest), ("new", new_manifest)] {
        if manifest
            .get("workspace_repositories")
            .is_some_and(|repositories| !repositories.is_null())
        {
            return Err(DiffError::RepositoryIdentityMismatch {
                reason: format!(
                    "{label} snapshot is a multi-repository workspace manifest, not a single-repository snapshot"
                ),
            });
        }
        let recorded = manifest
            .get("root")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|root| !root.is_empty())
            .ok_or_else(|| DiffError::RepositoryIdentityMismatch {
                reason: format!(
                    "{label} manifest has no recorded root path; same-repository identity cannot be proven"
                ),
            })?;
        let recorded_canon = canonical_repo_dir(Path::new(recorded)).ok_or_else(|| {
            DiffError::RepositoryIdentityMismatch {
                reason: format!(
                    "{label} manifest root {recorded:?} is not an accessible directory"
                ),
            }
        })?;
        if recorded_canon != root_canon {
            return Err(DiffError::RepositoryIdentityMismatch {
                reason: format!(
                    "{label} manifest root {} does not match authorized repository root {}",
                    recorded_canon.display(),
                    root_canon.display()
                ),
            });
        }
    }
    Ok(())
}

fn diff_git_failure(
    old_commit: &str,
    new_commit: &str,
    stderr: &str,
    exit_code: Option<i32>,
) -> DiffError {
    if blame_failure_is_missing_object(stderr) {
        return DiffError::History(HistoryError::MissingObject {
            object: format!("{old_commit}..{new_commit}"),
            reason: if stderr.is_empty() {
                "git diff could not read a required object".to_string()
            } else {
                stderr.to_string()
            },
        });
    }
    DiffError::History(HistoryError::GitCommand {
        operation: "diff",
        message: if stderr.is_empty() {
            format!("git diff exited unsuccessfully (exit_code={exit_code:?})")
        } else {
            stderr.to_string()
        },
    })
}

/// Bounded read-only same-path text diff between two full commit ids in the
/// same authorized local repository. Both commits are verified in `repo_root`;
/// only same-path regular UTF-8 text blobs with the same file mode are
/// supported. Additions/deletions/renames/symlinks/mode changes/binary or
/// non-UTF-8 blobs return explicit typed errors; equal blobs return
/// `same_blob=true` with no hunks. The `git diff` child always uses fixed flags
/// (`--no-ext-diff --no-textconv --no-color --no-renames --src-prefix=a/
/// --dst-prefix=b/ -U3 --diff-algorithm=myers`), clears external-diff
/// environment variables in the shared wrapper, and rejects effective
/// `diff.*` keys (except `diff.<driver>.textconv`, fully disabled by
/// `--no-textconv`) plus unsafe `core.autocrlf`/`core.eol`, configured
/// `core.attributesFile`/`core.bigFileThreshold`, non-empty
/// `$GIT_DIR/info/attributes` and default user attributes files before
/// spawning. With higher-precedence local/default attribute overrides
/// rejected, diff attributes are read from the pinned new commit tree via
/// `GIT_ATTR_SOURCE` (system attributes disabled). Each bounded child (config
/// probes, `ls-tree`, blob reads, `git diff`) uses `run_git_bounded` with
/// `timeout_ms`; diff lines are additionally capped by `max_lines`; hunks are
/// retained only when content counts and all required EOF no-newline markers
/// are complete.
pub fn pinned_file_diff(
    repo_root: &Path,
    old_commit: &str,
    new_commit: &str,
    path: &str,
    options: FileDiffOptions,
) -> Result<FileDiff, DiffError> {
    options.validate()?;
    let old_commit = normalize_commit_id(old_commit).ok_or_else(|| {
        DiffError::History(HistoryError::InvalidCommitId {
            value: old_commit.to_string(),
        })
    })?;
    let new_commit = normalize_commit_id(new_commit).ok_or_else(|| {
        DiffError::History(HistoryError::InvalidCommitId {
            value: new_commit.to_string(),
        })
    })?;
    validate_path(path)?;

    ensure_supported_git_version()?;
    verify_repo_root(repo_root)?;
    ensure_not_partial_clone(repo_root)?;
    ensure_no_diff_configuration(repo_root, options.timeout_ms)?;
    ensure_no_diff_attributes_override(repo_root, options.timeout_ms)?;
    let shallow = repository_is_shallow(repo_root)?;
    verify_commit(repo_root, &old_commit)?;
    verify_commit(repo_root, &new_commit)?;

    let old_entry = lookup_path_at_commit(repo_root, &old_commit, path, options.timeout_ms)?;
    let new_entry = lookup_path_at_commit(repo_root, &new_commit, path, options.timeout_ms)?;
    let (old_mode, old_blob) = match old_entry {
        PathLookup::Missing => {
            return match new_entry {
                PathLookup::Missing => Err(DiffError::UnsupportedChange {
                    path: path.to_string(),
                    reason: "path is missing in both snapshots; only same-path text modifications are supported"
                        .to_string(),
                }),
                _ => Err(DiffError::UnsupportedChange {
                    path: path.to_string(),
                    reason: "file is added in the new snapshot (missing in old snapshot); additions are not supported"
                        .to_string(),
                }),
            };
        }
        PathLookup::NonRegular { mode, kind } => {
            return Err(DiffError::UnsupportedChange {
                path: path.to_string(),
                reason: format!(
                    "old snapshot path is not a regular file blob (kind={kind}, mode={mode})"
                ),
            });
        }
        PathLookup::RegularBlob { mode, oid } => (mode, oid),
    };
    let (new_mode, new_blob) = match new_entry {
        PathLookup::Missing => {
            return Err(DiffError::UnsupportedChange {
                path: path.to_string(),
                reason: "file is deleted in the new snapshot (missing in new snapshot); deletions are not supported"
                    .to_string(),
            });
        }
        PathLookup::NonRegular { mode, kind } => {
            return Err(DiffError::UnsupportedChange {
                path: path.to_string(),
                reason: format!(
                    "new snapshot path is not a regular file blob (kind={kind}, mode={mode})"
                ),
            });
        }
        PathLookup::RegularBlob { mode, oid } => (mode, oid),
    };
    if old_mode != new_mode {
        return Err(DiffError::UnsupportedChange {
            path: path.to_string(),
            reason: format!(
                "file mode changed ({old_mode} -> {new_mode}); permission-only or mode changes are not supported"
            ),
        });
    }

    let old_text = validate_text_blob(
        repo_root,
        &old_commit,
        path,
        "old",
        &old_blob,
        options.timeout_ms,
    )?;
    let new_text = validate_text_blob(
        repo_root,
        &new_commit,
        path,
        "new",
        &new_blob,
        options.timeout_ms,
    )?;

    let same_blob = old_blob.eq_ignore_ascii_case(&new_blob);
    if same_blob {
        let mut incomplete_reasons = Vec::new();
        if shallow {
            incomplete_reasons.push(DiffIncompleteReason::ShallowRepository);
        }
        let complete = incomplete_reasons.is_empty();
        return Ok(FileDiff {
            old_commit,
            new_commit,
            path: path.to_string(),
            old_blob,
            new_blob,
            same_blob: true,
            context_lines: DIFF_CONTEXT_LINES,
            max_output_bytes: options.max_output_bytes,
            max_lines: options.max_lines,
            timeout_ms: options.timeout_ms,
            hunks: Vec::new(),
            output_bytes: 0,
            line_count: 0,
            complete,
            truncated: false,
            shallow,
            diff_note: DIFF_SEMANTICS_NOTE,
            incomplete_reasons,
        });
    }

    let args = vec![
        "diff".to_string(),
        "--no-ext-diff".to_string(),
        "--no-textconv".to_string(),
        "--no-color".to_string(),
        "--no-renames".to_string(),
        "--src-prefix=a/".to_string(),
        "--dst-prefix=b/".to_string(),
        "-U3".to_string(),
        "--diff-algorithm=myers".to_string(),
        old_commit.clone(),
        new_commit.clone(),
        "--".to_string(),
        path.to_string(),
    ];
    let output = run_git_bounded_with_attr_source(
        repo_root,
        "diff",
        &args,
        options.max_output_bytes,
        options.timeout_ms,
        &new_commit,
    )
    .map_err(DiffError::History)?;
    let stdout_truncated = output.stdout_truncated;
    let timed_out = output.timed_out;
    let allow_partial = stdout_truncated || timed_out;
    if !allow_partial && !output.success {
        return Err(diff_git_failure(
            &old_commit,
            &new_commit,
            &output.stderr,
            output.exit_code,
        ));
    }
    let (hunks, line_count, line_limit_reached) = parse_git_diff_output_with_meta(
        &output.stdout,
        allow_partial,
        options.max_lines,
        path,
        old_text,
        new_text,
    )?;
    let mut incomplete_reasons = Vec::new();
    if stdout_truncated {
        incomplete_reasons.push(DiffIncompleteReason::OutputByteLimitReached);
    }
    if line_limit_reached {
        incomplete_reasons.push(DiffIncompleteReason::LineLimitReached);
    }
    if timed_out {
        incomplete_reasons.push(DiffIncompleteReason::TimeoutReached);
    }
    if shallow {
        incomplete_reasons.push(DiffIncompleteReason::ShallowRepository);
    }
    let truncated = stdout_truncated || line_limit_reached || timed_out;
    let complete = incomplete_reasons.is_empty();
    Ok(FileDiff {
        old_commit,
        new_commit,
        path: path.to_string(),
        old_blob,
        new_blob,
        same_blob: false,
        context_lines: DIFF_CONTEXT_LINES,
        max_output_bytes: options.max_output_bytes,
        max_lines: options.max_lines,
        timeout_ms: options.timeout_ms,
        hunks,
        output_bytes: output.stdout.len(),
        line_count,
        complete,
        truncated,
        shallow,
        diff_note: DIFF_SEMANTICS_NOTE,
        incomplete_reasons,
    })
}

/// Same-repository pinned text diff from two clean single-repository snapshot
/// manifests. Both manifests must carry clean git `source_revision.commit`
/// records and recorded `root` paths that canonicalize to the same authorized
/// `repo_root` (and must not carry a multi-repository `workspace_repositories`
/// block); any identity mismatch is rejected typed with
/// `RepositoryIdentityMismatch` before diffing, and both commits must resolve
/// to commit objects in that authorized repository.
pub fn pinned_file_diff_for_snapshots(
    repo_root: &Path,
    old_manifest: &Value,
    new_manifest: &Value,
    path: &str,
    options: FileDiffOptions,
) -> Result<FileDiff, DiffError> {
    options.validate()?;
    validate_path(path)?;
    let old_commit = recorded_commit_from_snapshot(old_manifest)?;
    let new_commit = recorded_commit_from_snapshot(new_manifest)?;
    let old_commit = normalize_commit_id(&old_commit).ok_or(DiffError::History(
        HistoryError::InvalidCommitId { value: old_commit },
    ))?;
    let new_commit = normalize_commit_id(&new_commit).ok_or(DiffError::History(
        HistoryError::InvalidCommitId { value: new_commit },
    ))?;
    verify_snapshot_repository_identity(repo_root, old_manifest, new_manifest)?;
    pinned_file_diff(repo_root, &old_commit, &new_commit, path, options)
}

fn map_mount_history_error_to_diff(
    error: MountFileHistoryError,
    side: &'static str,
) -> MountFileDiffError {
    match error {
        MountFileHistoryError::History(error) => MountFileDiffError::History(error),
        MountFileHistoryError::SnapshotMismatch { requested, loaded } => {
            MountFileDiffError::SnapshotMismatch {
                side,
                requested,
                loaded,
            }
        }
        MountFileHistoryError::WorkspaceRepositoriesUnavailable { reason } => {
            MountFileDiffError::WorkspaceRepositoriesUnavailable { reason }
        }
        MountFileHistoryError::InvalidWorkspaceRepositories { reason } => {
            MountFileDiffError::InvalidWorkspaceRepositories { reason }
        }
        MountFileHistoryError::InvalidMountAuthorization { reason } => {
            MountFileDiffError::InvalidMountAuthorization { reason }
        }
        MountFileHistoryError::MountNotFound { path } => MountFileDiffError::MountNotFound { path },
        MountFileHistoryError::AmbiguousMount { path, mounts } => {
            MountFileDiffError::AmbiguousMount { path, mounts }
        }
        MountFileHistoryError::UncapturedFile { path } => {
            MountFileDiffError::UncapturedFile { path }
        }
        MountFileHistoryError::MountProvenanceUnavailable {
            mount,
            kind,
            status,
            reason,
        } => MountFileDiffError::MountProvenanceUnavailable {
            mount,
            kind,
            status,
            reason,
        },
        MountFileHistoryError::MountNotAuthorized { mount } => {
            MountFileDiffError::MountNotAuthorized { mount }
        }
        MountFileHistoryError::MountRootMismatch { mount, reason } => {
            MountFileDiffError::MountRootMismatch { mount, reason }
        }
        MountFileHistoryError::SnapshotStore { reason } => {
            MountFileDiffError::SnapshotStore { reason }
        }
    }
}

fn captured_mount_file_bytes(
    snapshot: &Searcher,
    prepared: &PreparedMountFileQuery,
    side: &'static str,
) -> Result<Vec<u8>, MountFileDiffError> {
    let meta = &prepared.captured_meta;
    if meta.size as usize > MAX_DIFF_BLOB_INPUT_BYTES {
        return Err(MountFileDiffError::Diff(DiffError::InputBlobTooLarge {
            commit: prepared.recorded_commit.clone(),
            path: prepared.repo_relative_path.clone(),
            side,
            max_bytes: MAX_DIFF_BLOB_INPUT_BYTES,
        }));
    }
    let bytes =
        snapshot
            .read_file_meta(meta)
            .map_err(|error| MountFileDiffError::SnapshotStore {
                reason: error.to_string(),
            })?;
    if bytes.len() as u64 != meta.size || blake3::hash(&bytes).to_hex().as_str() != meta.hash {
        return Err(MountFileDiffError::CapturedBlobMismatch {
            side,
            commit: prepared.recorded_commit.clone(),
            path: prepared.repo_relative_path.clone(),
            reason: "captured snapshot file bytes do not match recorded hash/size".to_string(),
        });
    }
    Ok(bytes)
}

fn verify_captured_matches_git_blob(
    repo_root: &Path,
    commit: &str,
    path: &str,
    side: &'static str,
    blob_oid: &str,
    captured: &[u8],
    timeout_ms: u64,
) -> Result<(), MountFileDiffError> {
    let git_bytes = read_git_blob_bytes(repo_root, commit, path, side, blob_oid, timeout_ms)?;
    if git_bytes != captured {
        return Err(MountFileDiffError::CapturedBlobMismatch {
            side,
            commit: commit.to_string(),
            path: path.to_string(),
            reason: "captured snapshot bytes differ from the pinned Git blob".to_string(),
        });
    }
    Ok(())
}

/// Bounded read-only same-path text diff between two already-loaded immutable
/// multi-repository snapshots on the same explicitly authorized Git mount
/// (#290).
///
/// Both snapshots must match their explicit exact pins; the literal
/// normalized `workspace_path` must belong to exactly one captured mount in
/// each fixed `workspace_repositories` provenance, both ends must resolve the
/// same clean verified Git mount/project identity and the same canonical
/// caller-authorized checkout root, and both must have captured immutable file
/// metadata/bytes matching the recorded hash/size. Every identity/provenance/
/// authorization/cross-end check completes before any Git child process is
/// spawned; failures are typed and fail-closed. The actual diff delegates to
/// [`pinned_file_diff`] on the recorded clean old/new commit OIDs and literal
/// mount-relative path, preserving #80 read-only configuration checks,
/// unsupported add/delete/rename/move, binary/non-UTF-8, missing/shallow
/// object, fixed flags, hunk/line mapping and budget/partial semantics. The
/// captured bytes of both ends are additionally compared byte-for-byte with
/// the pinned Git blobs. The result never reads live HEAD/CURRENT/worktree,
/// never fetches/checkouts, never changes index/source/objects and never
/// compares cross-mount or single-repo snapshots.
pub fn pinned_mount_file_diff_for_snapshots(
    old_snapshot: &Searcher,
    old_snapshot_id: &str,
    new_snapshot: &Searcher,
    new_snapshot_id: &str,
    workspace_path: &str,
    authorized_mount_roots: &[AuthorizedMountRoot],
    options: FileDiffOptions,
) -> Result<MountFileDiff, MountFileDiffError> {
    options.validate()?;
    let old = prepare_mount_file_for_snapshot(
        old_snapshot,
        old_snapshot_id,
        workspace_path,
        authorized_mount_roots,
    )
    .map_err(|error| map_mount_history_error_to_diff(error, "old"))?;
    let new = prepare_mount_file_for_snapshot(
        new_snapshot,
        new_snapshot_id,
        workspace_path,
        authorized_mount_roots,
    )
    .map_err(|error| map_mount_history_error_to_diff(error, "new"))?;
    if old.mount != new.mount {
        return Err(MountFileDiffError::MountMismatch {
            old_mount: old.mount,
            new_mount: new.mount,
        });
    }
    if old.project_name != new.project_name {
        return Err(MountFileDiffError::ProjectMismatch {
            old_project: old.project_name,
            new_project: new.project_name,
        });
    }
    if old.repo_relative_path != new.repo_relative_path {
        return Err(MountFileDiffError::RepositoryRootMismatch {
            reason: "old/new snapshots resolved different mount-relative paths for the same workspace path"
                .to_string(),
        });
    }
    if old.repo_root != new.repo_root {
        return Err(MountFileDiffError::RepositoryRootMismatch {
            reason: format!(
                "old authorized mount root {} differs from new authorized mount root {}",
                old.repo_root.display(),
                new.repo_root.display()
            ),
        });
    }
    let old_captured = captured_mount_file_bytes(old_snapshot, &old, "old")?;
    let new_captured = captured_mount_file_bytes(new_snapshot, &new, "new")?;
    let diff = pinned_file_diff(
        &old.repo_root,
        &old.recorded_commit,
        &new.recorded_commit,
        &old.repo_relative_path,
        options,
    )?;
    verify_captured_matches_git_blob(
        &old.repo_root,
        &diff.old_commit,
        &old.repo_relative_path,
        "old",
        &diff.old_blob,
        &old_captured,
        options.timeout_ms,
    )?;
    verify_captured_matches_git_blob(
        &old.repo_root,
        &diff.new_commit,
        &old.repo_relative_path,
        "new",
        &diff.new_blob,
        &new_captured,
        options.timeout_ms,
    )?;
    Ok(MountFileDiff {
        old_snapshot: old.snapshot_identity,
        new_snapshot: new.snapshot_identity,
        mount: old.mount,
        project_name: old.project_name,
        old_recorded_commit: old.recorded_commit,
        new_recorded_commit: new.recorded_commit,
        workspace_path: old.workspace_path,
        repo_relative_path: old.repo_relative_path,
        diff,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_project_name_absolute_path_shapes_fail_closed() {
        for bad in [
            "/tmp/workspace/repo",
            "/repo",
            "C:\\workspace\\repo",
            "C:/workspace/repo",
            "c:relative-drive",
            "\\\\server\\share\\repo",
            "//server/share/repo",
            "\\root-relative",
        ] {
            assert!(
                ws_project_name_is_absolute_path_shape(bad),
                "{bad:?} must be treated as an absolute-path-shaped project name"
            );
        }
        for good in [
            "shared/project",
            "ordinary/project",
            "same/oid",
            "vendor/project",
            "project",
            "foo:bar",
            "C",
            "",
        ] {
            assert!(
                !ws_project_name_is_absolute_path_shape(good),
                "{good:?} must remain a relative/opaque project name"
            );
        }
    }

    #[test]
    fn options_and_path_validation_are_explicit() {
        assert!(FileHistoryOptions::default().validate().is_ok());
        assert!(matches!(
            FileHistoryOptions {
                limit: 0,
                ..Default::default()
            }
            .validate(),
            Err(HistoryError::InvalidLimit { .. })
        ));
        assert!(matches!(
            FileHistoryOptions {
                max_commits_scanned: 0,
                ..Default::default()
            }
            .validate(),
            Err(HistoryError::InvalidCommitScanCap { .. })
        ));
        assert!(matches!(
            FileHistoryOptions {
                max_output_bytes: 0,
                ..Default::default()
            }
            .validate(),
            Err(HistoryError::InvalidOutputByteCap { .. })
        ));
        assert!(DirectoryHistoryOptions::default().validate().is_ok());
        assert_eq!(
            DirectoryHistoryOptions::default(),
            DirectoryHistoryOptions {
                max_commits_scanned: DEFAULT_MAX_COMMITS_SCANNED,
                max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            }
        );
        assert!(matches!(
            DirectoryHistoryOptions {
                max_commits_scanned: 0,
                ..Default::default()
            }
            .validate(),
            Err(HistoryError::InvalidCommitScanCap { .. })
        ));
        assert!(matches!(
            DirectoryHistoryOptions {
                max_commits_scanned: MAX_COMMITS_SCANNED + 1,
                ..Default::default()
            }
            .validate(),
            Err(HistoryError::InvalidCommitScanCap { .. })
        ));
        assert!(matches!(
            DirectoryHistoryOptions {
                max_output_bytes: 0,
                ..Default::default()
            }
            .validate(),
            Err(HistoryError::InvalidOutputByteCap { .. })
        ));
        assert!(matches!(
            DirectoryHistoryOptions {
                max_output_bytes: MAX_OUTPUT_BYTES + 1,
                ..Default::default()
            }
            .validate(),
            Err(HistoryError::InvalidOutputByteCap { .. })
        ));
        assert!(validate_path("src/a.c").is_ok());
        assert!(validate_path("-leading.txt").is_ok());
        for bad in [
            "",
            "/abs",
            "../escape",
            "a/../b",
            "a//b",
            "a\\b",
            "a\0b",
            "a\nb",
        ] {
            assert!(matches!(
                validate_path(bad),
                Err(HistoryError::InvalidPath { .. })
            ));
        }
    }

    fn git_args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn read_only_config_shapes_and_git_version_are_enforced() {
        let diff_old = "a".repeat(40);
        let diff_new = "b".repeat(40);
        let allowed_diff = vec![
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-U3",
            "--diff-algorithm=myers",
            diff_old.as_str(),
            diff_new.as_str(),
            "--",
            "src/中文 空格 file.c",
        ];
        for allowed in [
            vec!["config", "--get", "extensions.partialClone"],
            vec!["config", "--get", "core.autocrlf"],
            vec!["config", "--get", "core.eol"],
            vec!["config", "--get", "core.attributesFile"],
            vec!["config", "--get", "core.bigFileThreshold"],
            vec!["config", "--get-all", "remote.origin.promisor"],
            vec!["config", "--get-regexp", PROMISOR_CONFIG_PATTERN],
            vec!["config", "--get-regexp", BLAME_CONFIG_PATTERN],
            vec!["config", "--get-regexp", DIFF_CONFIG_PATTERN],
            vec![
                "config",
                "--type=bool",
                "--get-regexp",
                PROMISOR_CONFIG_PATTERN,
            ],
            vec!["config", "--type=bool", "--get", "core.autocrlf"],
            vec!["var", "GIT_ATTR_GLOBAL"],
            vec!["rev-parse", "--show-toplevel"],
            vec!["rev-parse", "--is-shallow-repository"],
            vec!["rev-parse", "--git-path", "info/attributes"],
            vec!["cat-file", "-t", diff_old.as_str()],
            vec!["cat-file", "commit", diff_old.as_str()],
            vec!["cat-file", "blob", diff_old.as_str()],
            vec!["rev-list", "--max-count=4097", diff_old.as_str()],
            vec![
                "rev-list",
                "--first-parent",
                "--max-count=4097",
                diff_old.as_str(),
            ],
            vec!["ls-tree", "-z", diff_old.as_str(), "--", "a.c"],
            vec![
                "ls-tree",
                "-z",
                diff_old.as_str(),
                "--",
                "src/中文 空格%字面",
            ],
            allowed_diff.clone(),
        ] {
            assert!(
                validate_read_only_git_args(&git_args(&allowed)).is_ok(),
                "expected allowed: {allowed:?}"
            );
        }
        for rejected in [
            vec!["config", "user.email", "evil@example.test"],
            vec!["config", "--add", "user.email", "evil@example.test"],
            vec!["config", "--unset", "user.email"],
            vec![
                "config",
                "--file",
                "evil.cfg",
                "--get",
                "extensions.partialClone",
            ],
            vec!["config", "--global", "--get", "extensions.partialClone"],
            vec!["config", "--get", "extensions.partialClone=evil"],
            vec!["config", "--get", "--global", "extensions.partialClone"],
            vec!["config", "--get"],
            vec!["config", "--get", "extensions.partialClone", "extra"],
            vec!["config", "--get-regexp", "^.*$"],
            vec!["config", "--get-regexp", "^blame\\..*"],
            vec!["config", "--get-regexp", "^diff\\..*"],
            vec!["config", "--get-regexp", "^.*$"],
            vec!["config", "--get", "diff.external"],
            vec!["config", "--get", "blame.ignoreRevsFile=evil"],
            vec!["config", "--type=bool", "--get", PROMISOR_CONFIG_PATTERN],
            vec!["config", "--type=bool", "--get-regexp", "^.*$"],
            vec![
                "config",
                "--type=int",
                "--get-regexp",
                PROMISOR_CONFIG_PATTERN,
            ],
            vec!["var", "GIT_EDITOR"],
            vec!["var", "-l"],
            vec!["var", "GIT_ATTR_GLOBAL", "extra"],
            vec!["var"],
            vec!["fetch"],
            vec!["status"],
            vec!["checkout"],
            vec!["rev-parse", "HEAD"],
            vec!["rev-parse", "--verify", diff_old.as_str()],
            vec!["rev-parse"],
            vec!["cat-file", "-p", diff_old.as_str()],
            vec!["cat-file", "-t", "HEAD"],
            vec!["cat-file", "-t"],
            vec!["cat-file", "-t", diff_old.as_str(), "extra"],
            vec!["cat-file", "tree", diff_old.as_str()],
            vec!["cat-file", "commit", "short"],
            vec!["rev-list", diff_old.as_str()],
            vec!["rev-list", "--max-count=0", diff_old.as_str()],
            vec!["rev-list", "--max-count=4098", diff_old.as_str()],
            vec!["rev-list", "--max-count=05", diff_old.as_str()],
            vec!["rev-list", "--max-count=1", "HEAD"],
            vec!["rev-list", "--all", "--max-count=1", diff_old.as_str()],
            vec!["rev-list", "--first-parent", diff_old.as_str()],
            vec![
                "rev-list",
                "--max-count=1",
                "--first-parent",
                diff_old.as_str(),
            ],
            vec!["rev-list", "--first-parent", "--max-count=1", "short"],
            vec!["ls-tree", "-z", "HEAD", "--", "a.c"],
            vec!["ls-tree", "-r", "-z", diff_old.as_str(), "--", "a.c"],
            vec!["ls-tree", "-z", diff_old.as_str(), "a.c"],
            vec!["ls-tree", "-z", diff_old.as_str(), "--", "../a.c"],
            vec!["ls-tree", "-z", diff_old.as_str(), "--", "."],
            vec!["ls-tree", "-z", diff_old.as_str(), "--", "a.c", "extra"],
        ] {
            assert!(
                validate_read_only_git_args(&git_args(&rejected)).is_err(),
                "expected rejected: {rejected:?}"
            );
        }

        // Diff shape is exact: only the fixed flags, two full commit ids, `--`
        // and one normalized literal repo-relative path are accepted.
        assert!(validate_read_only_git_args(&git_args(&allowed_diff)).is_ok());
        let mut rejected_diff_shapes: Vec<Vec<String>> = Vec::new();
        let replace = |index: usize, value: &str| {
            let mut args = allowed_diff.clone();
            args[index] = value;
            git_args(&args)
        };
        rejected_diff_shapes.push(replace(1, "--ext-diff"));
        rejected_diff_shapes.push(replace(2, "--textconv"));
        rejected_diff_shapes.push(replace(3, "--color=always"));
        rejected_diff_shapes.push(replace(4, "-M"));
        rejected_diff_shapes.push(replace(4, "-C"));
        rejected_diff_shapes.push(replace(4, "--find-renames"));
        rejected_diff_shapes.push(replace(5, "--src-prefix=x/"));
        rejected_diff_shapes.push(replace(6, "--dst-prefix=y/"));
        rejected_diff_shapes.push(replace(7, "-U2"));
        rejected_diff_shapes.push(replace(7, "-U0"));
        rejected_diff_shapes.push(replace(8, "--diff-algorithm=histogram"));
        rejected_diff_shapes.push(replace(8, "--diff-algorithm=patience"));
        rejected_diff_shapes.push(replace(9, "HEAD"));
        rejected_diff_shapes.push(replace(9, "HEAD~1"));
        rejected_diff_shapes.push(replace(9, "deadbeef"));
        rejected_diff_shapes.push(replace(10, "HEAD"));
        rejected_diff_shapes.push(replace(10, "deadbeef"));
        rejected_diff_shapes.push(replace(11, "-----"));
        rejected_diff_shapes.push(replace(12, "/abs.c"));
        rejected_diff_shapes.push(replace(12, "../escape.c"));
        rejected_diff_shapes.push(replace(12, "a\\b.c"));
        // Extra/missing args, including forbidden output/no-index/no-mnemonic flags.
        for extra in [
            "--no-mnemonic-prefix",
            "--no-index",
            "--output=evil.patch",
            "--find-renames",
            "-M",
            "-C",
        ] {
            let mut args = allowed_diff.clone();
            args.insert(1, extra);
            rejected_diff_shapes.push(git_args(&args));
        }
        for index in [0usize, 1, 2, 4, 7, 8, 9, 10, 11, 12] {
            let mut args = allowed_diff.clone();
            args.remove(index);
            rejected_diff_shapes.push(git_args(&args));
        }
        let mut with_second_path = allowed_diff.clone();
        with_second_path.push("second-path.c");
        rejected_diff_shapes.push(git_args(&with_second_path));
        for rejected in rejected_diff_shapes {
            assert!(
                validate_read_only_git_args(&rejected).is_err(),
                "expected rejected diff args: {rejected:?}"
            );
        }

        // Rejections happen before spawning git, even for a nonexistent repo.
        let error = run_git(
            Path::new("definitely-not-a-directory"),
            "config write attempt",
            &git_args(&["config", "user.name", "Evil"]),
            1024,
        )
        .unwrap_err();
        assert!(matches!(
            error,
            HistoryError::GitCommand {
                operation: "config write attempt",
                ..
            }
        ));
        assert!(error.to_string().contains("read-only"));

        let command = new_git_command();
        let envs = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().to_string(),
                    value.map(|value| value.to_string_lossy().to_string()),
                )
            })
            .collect::<Vec<_>>();
        assert!(envs.contains(&("GIT_NO_LAZY_FETCH".to_string(), Some("1".to_string()))));
        assert!(envs.contains(&("GIT_OPTIONAL_LOCKS".to_string(), Some("0".to_string()))));
        for removed in [
            "GIT_CONFIG",
            "GIT_EXTERNAL_DIFF",
            "GIT_DIFF_OPTS",
            "GIT_ATTR_SOURCE",
        ] {
            assert!(
                envs.iter()
                    .any(|(key, value)| key.as_str() == removed && value.is_none()),
                "shared wrapper must env_remove {removed}"
            );
        }
        assert!(envs.contains(&("GIT_ATTR_NOSYSTEM".to_string(), Some("1".to_string()))));

        assert_eq!(parse_git_version("git version 2.45.0"), Some((2, 45)));
        assert_eq!(
            parse_git_version("git version 2.53.0.windows.2"),
            Some((2, 53))
        );
        assert_eq!(
            parse_git_version("git version 2.45.0 (Apple Git-155)"),
            Some((2, 45))
        );
        assert!(parse_git_version("not a git version").is_none());
        assert!(check_supported_git_version("git version 2.45.0").is_ok());
        for old in [
            "git version 2.44.0",
            "git version 2.36.0",
            "git version 2.35.1",
        ] {
            match check_supported_git_version(old) {
                Err(HistoryError::UnsupportedGitVersion { found, minimum }) => {
                    assert!(found.contains(old.trim_start_matches("git version ")));
                    assert_eq!(minimum, "2.45");
                }
                other => panic!("expected UnsupportedGitVersion for {old}, got {other:?}"),
            }
        }
        assert!(matches!(
            check_supported_git_version("malformed"),
            Err(HistoryError::UnsupportedGitVersion { .. })
        ));
    }

    #[test]
    fn ident_and_commit_object_parsing_is_lossless_for_metadata() {
        let (name, email, timestamp) =
            parse_git_ident("Alice Example <alice@example.test> 1700000000 +0800").unwrap();
        assert_eq!(name, "Alice Example");
        assert_eq!(email, "alice@example.test");
        assert_eq!(timestamp, 1_700_000_000);
        let raw = b"tree abc\nparent 1111111111111111111111111111111111111111\nparent 2222222222222222222222222222222222222222\nauthor Alice <a@example.test> 1700000001 +0000\ncommitter Bob <b@example.test> 1700000002 +0000\n\nsubject line\n\nbody";
        let entry = parse_commit_object("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", raw).unwrap();
        assert_eq!(entry.parents.len(), 2);
        assert_eq!(entry.author_name, "Alice");
        assert_eq!(entry.author_email, "a@example.test");
        assert_eq!(entry.author_time, 1_700_000_001);
        assert_eq!(entry.committer_time, 1_700_000_002);
        assert_eq!(entry.subject, "subject line");
        assert!(matches!(
            parse_commit_object("a".repeat(40).as_str(), b"no headers"),
            Err(HistoryError::MalformedCommit { .. })
        ));
    }

    #[test]
    fn blame_options_ranges_parser_and_read_only_args_are_strict() {
        assert!(FileBlameOptions::default().validate().is_ok());
        for (options, expected) in [
            (
                FileBlameOptions {
                    max_lines: 0,
                    ..Default::default()
                },
                "max_lines",
            ),
            (
                FileBlameOptions {
                    max_lines: MAX_BLAME_MAX_LINES + 1,
                    ..Default::default()
                },
                "max_lines",
            ),
            (
                FileBlameOptions {
                    max_output_bytes: 0,
                    ..Default::default()
                },
                "output",
            ),
            (
                FileBlameOptions {
                    max_output_bytes: MAX_BLAME_MAX_OUTPUT_BYTES + 1,
                    ..Default::default()
                },
                "output",
            ),
            (
                FileBlameOptions {
                    timeout_ms: 0,
                    ..Default::default()
                },
                "timeout",
            ),
            (
                FileBlameOptions {
                    timeout_ms: MAX_BLAME_TIMEOUT_MS + 1,
                    ..Default::default()
                },
                "timeout",
            ),
        ] {
            let error = options.validate().unwrap_err();
            assert!(
                error.to_string().contains(expected),
                "unexpected error {error:?}"
            );
        }

        assert_eq!(validate_blame_range(1, 1, 3).unwrap(), 1);
        assert_eq!(validate_blame_range(1, 3, 3).unwrap(), 3);
        assert!(matches!(
            validate_blame_range(0, 2, 3),
            Err(BlameError::InvalidLineRange { .. })
        ));
        assert!(matches!(
            validate_blame_range(3, 2, 3),
            Err(BlameError::InvalidLineRange { .. })
        ));
        assert!(matches!(
            validate_blame_range(1, 4, 3),
            Err(BlameError::LineRangeTooLarge {
                requested_lines: 4,
                max_lines: 3,
                ..
            })
        ));
        assert!(matches!(
            validate_blame_range(1, usize::MAX, 3),
            Err(BlameError::LineRangeTooLarge { .. })
        ));

        let commit = "a".repeat(40);
        let allowed = vec![
            "blame".to_string(),
            "--line-porcelain".to_string(),
            "-L".to_string(),
            "1,3".to_string(),
            commit.clone(),
            "--".to_string(),
            "src/中文 空格.c".to_string(),
        ];
        assert!(validate_read_only_git_args(&allowed).is_ok());
        for rejected in [
            vec!["blame", "--porcelain", "-L", "1,3", &commit, "--", "a.c"],
            vec![
                "blame",
                "--line-porcelain",
                "-L",
                "1,3",
                &commit,
                "--",
                "a.c",
                "extra",
            ],
            vec![
                "blame",
                "--line-porcelain",
                "-M",
                "-L",
                "1,3",
                &commit,
                "--",
                "a.c",
            ],
            vec![
                "blame",
                "--line-porcelain",
                "-C",
                "-L",
                "1,3",
                &commit,
                "--",
                "a.c",
            ],
            vec![
                "blame",
                "--contents",
                "x",
                "-L",
                "1,3",
                &commit,
                "--",
                "a.c",
            ],
            vec![
                "blame",
                "--line-porcelain",
                "-L",
                "0,3",
                &commit,
                "--",
                "a.c",
            ],
            vec![
                "blame",
                "--line-porcelain",
                "-L",
                "3,2",
                &commit,
                "--",
                "a.c",
            ],
            vec![
                "blame",
                "--line-porcelain",
                "-L",
                "1,3",
                "deadbeef",
                "--",
                "a.c",
            ],
            vec!["blame", "--line-porcelain", "-L", "1,3", &commit, "../a.c"],
            vec![
                "blame",
                "--line-porcelain",
                "-L",
                "1,3",
                &commit,
                "--",
                "/abs.c",
            ],
            vec![
                "blame",
                "--line-porcelain",
                "-L",
                "1,3",
                "--all",
                "--",
                "a.c",
            ],
        ] {
            let args = rejected
                .iter()
                .map(|item| item.to_string())
                .collect::<Vec<_>>();
            assert!(
                validate_read_only_git_args(&args).is_err(),
                "expected rejected blame args: {args:?}"
            );
        }
        let mut with_flag = allowed.clone();
        with_flag.insert(2, "-M".to_string());
        assert!(validate_read_only_git_args(&with_flag).is_err());
        let mut missing_separator = allowed.clone();
        missing_separator.remove(5);
        assert!(validate_read_only_git_args(&missing_separator).is_err());

        assert_eq!(
            parse_blame_filename("\"src/\\344\\270\\255\\346\\226\\207 file.c\"").unwrap(),
            "src/中文 file.c"
        );
        assert_eq!(parse_blame_filename("a b.c").unwrap(), "a b.c");
        let raw = format!(
            "{commit} 1 1 2\nfilename other/path.c\n\tfirst\n{commit} 2 2\nfilename \"src/caf\\303\\251.c\"\n\tsecond\n"
        );
        let parsed = parse_git_blame_porcelain(raw.as_bytes(), false).unwrap();
        assert_eq!(
            parsed,
            vec![
                FileBlameLine {
                    line_number: 1,
                    commit: commit.clone(),
                    source_path: "other/path.c".to_string(),
                    original_line: 1,
                },
                FileBlameLine {
                    line_number: 2,
                    commit: commit.clone(),
                    source_path: "src/café.c".to_string(),
                    original_line: 2,
                },
            ]
        );
        assert!(matches!(
            parse_git_blame_porcelain(
                format!("{commit} 1 1\n\tmissing filename\n").as_bytes(),
                false
            ),
            Err(BlameError::MalformedOutput { .. })
        ));
        let partial = format!("{commit} 1 1 1\nfilename a.c\n\tfirst\n{commit} 2 2");
        assert!(parse_git_blame_porcelain(partial.as_bytes(), false).is_err());
        assert_eq!(
            parse_git_blame_porcelain(partial.as_bytes(), true)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            parse_git_blame_total_lines("fatal: file a.c has only 3 lines\n"),
            Some(3)
        );
        assert_eq!(parse_git_blame_total_lines("fatal: unrelated"), None);
    }

    #[test]
    fn diff_options_parser_and_textconv_config_classification_are_strict() {
        assert!(FileDiffOptions::default().validate().is_ok());
        for (options, expected) in [
            (
                FileDiffOptions {
                    max_output_bytes: 0,
                    ..Default::default()
                },
                "max_output_bytes",
            ),
            (
                FileDiffOptions {
                    max_output_bytes: MAX_DIFF_MAX_OUTPUT_BYTES + 1,
                    ..Default::default()
                },
                "max_output_bytes",
            ),
            (
                FileDiffOptions {
                    max_lines: 0,
                    ..Default::default()
                },
                "max_lines",
            ),
            (
                FileDiffOptions {
                    max_lines: MAX_DIFF_MAX_LINES + 1,
                    ..Default::default()
                },
                "max_lines",
            ),
            (
                FileDiffOptions {
                    timeout_ms: 0,
                    ..Default::default()
                },
                "timeout",
            ),
            (
                FileDiffOptions {
                    timeout_ms: MAX_DIFF_TIMEOUT_MS + 1,
                    ..Default::default()
                },
                "timeout",
            ),
        ] {
            let error = options.validate().unwrap_err();
            assert!(
                error.to_string().contains(expected),
                "unexpected diff option error {error:?}"
            );
        }

        for key in [
            "diff.astextplain.textconv",
            "diff.custom.textconv",
            "Diff.Custom.TextConv",
        ] {
            assert!(
                diff_config_key_is_disabled_by_no_textconv(key),
                "expected textconv key allowed: {key}"
            );
        }
        for key in [
            "diff.context",
            "diff.external",
            "diff.custom.command",
            "diff.custom.cachetextconv",
            "diff.textconv",
            "diff..textconv",
            "diff.x.textconv.extra",
            "core.autocrlf",
        ] {
            assert!(
                !diff_config_key_is_disabled_by_no_textconv(key),
                "expected key rejected: {key}"
            );
        }

        let sample = "diff --git a/a.c b/a.c\nindex 1111111..2222222 100644\n--- a/a.c\n+++ b/a.c\n@@ -1,4 +1,4 @@\n one\n-two\n+two changed\n three\n four\n@@ -10,2 +10,3 @@ heading\n ten\n-ten old\n+ten new\n+extra\n";
        let (hunks, line_count, line_limit) =
            parse_git_diff_output(sample.as_bytes(), false, 100, "a.c").unwrap();
        assert_eq!(line_count, 9);
        assert!(!line_limit);
        assert_eq!(hunks.len(), 2);
        assert_eq!(
            (
                hunks[0].old_start,
                hunks[0].old_lines,
                hunks[0].new_start,
                hunks[0].new_lines
            ),
            (1, 4, 1, 4)
        );
        assert_eq!(hunks[0].header, "@@ -1,4 +1,4 @@");
        assert_eq!(
            hunks[0].lines,
            vec![
                FileDiffLine {
                    kind: FileDiffLineKind::Context,
                    old_line: Some(1),
                    new_line: Some(1),
                    text: "one".to_string(),
                },
                FileDiffLine {
                    kind: FileDiffLineKind::Deletion,
                    old_line: Some(2),
                    new_line: None,
                    text: "two".to_string(),
                },
                FileDiffLine {
                    kind: FileDiffLineKind::Addition,
                    old_line: None,
                    new_line: Some(2),
                    text: "two changed".to_string(),
                },
                FileDiffLine {
                    kind: FileDiffLineKind::Context,
                    old_line: Some(3),
                    new_line: Some(3),
                    text: "three".to_string(),
                },
                FileDiffLine {
                    kind: FileDiffLineKind::Context,
                    old_line: Some(4),
                    new_line: Some(4),
                    text: "four".to_string(),
                },
            ]
        );
        assert_eq!(
            (
                hunks[1].old_start,
                hunks[1].old_lines,
                hunks[1].new_start,
                hunks[1].new_lines
            ),
            (10, 2, 10, 3)
        );
        assert_eq!(hunks[1].header, "@@ -10,2 +10,3 @@ heading");
        assert_eq!(
            hunks[1].lines,
            vec![
                FileDiffLine {
                    kind: FileDiffLineKind::Context,
                    old_line: Some(10),
                    new_line: Some(10),
                    text: "ten".to_string(),
                },
                FileDiffLine {
                    kind: FileDiffLineKind::Deletion,
                    old_line: Some(11),
                    new_line: None,
                    text: "ten old".to_string(),
                },
                FileDiffLine {
                    kind: FileDiffLineKind::Addition,
                    old_line: None,
                    new_line: Some(11),
                    text: "ten new".to_string(),
                },
                FileDiffLine {
                    kind: FileDiffLineKind::Addition,
                    old_line: None,
                    new_line: Some(12),
                    text: "extra".to_string(),
                },
            ]
        );

        // Zero-line ranges for empty -> non-empty and non-empty -> empty.
        let add_empty =
            parse_git_diff_output(b"@@ -0,0 +1,2 @@\n+one\n+two\n", false, 100, "e.txt").unwrap();
        assert_eq!(add_empty.0.len(), 1);
        assert_eq!(
            (
                add_empty.0[0].old_start,
                add_empty.0[0].old_lines,
                add_empty.0[0].new_start,
                add_empty.0[0].new_lines
            ),
            (0, 0, 1, 2)
        );
        assert_eq!(add_empty.0[0].lines[0].old_line, None);
        assert_eq!(add_empty.0[0].lines[0].new_line, Some(1));
        let del_empty =
            parse_git_diff_output(b"@@ -1,2 +0,0 @@\n-one\n-two\n", false, 100, "e.txt").unwrap();
        assert_eq!(del_empty.0.len(), 1);
        assert_eq!(
            (
                del_empty.0[0].old_start,
                del_empty.0[0].old_lines,
                del_empty.0[0].new_start,
                del_empty.0[0].new_lines
            ),
            (1, 2, 0, 0)
        );
        assert_eq!(del_empty.0[0].lines[1].old_line, Some(2));
        assert_eq!(del_empty.0[0].lines[1].new_line, None);

        // No-newline markers are preserved in order without consuming lines.
        let no_newline = "diff --git a/n.txt b/n.txt\nindex 1..2 100644\n--- a/n.txt\n+++ b/n.txt\n@@ -1,2 +1,2 @@\n one\n-two\n\\ No newline at end of file\n+two changed\n\\ No newline at end of file\n";
        let no_lf_blob = TextBlobInfo {
            total_lines: 2,
            missing_trailing_newline: true,
        };
        let (hunks, line_count, _) = parse_git_diff_output_with_meta(
            no_newline.as_bytes(),
            false,
            100,
            "n.txt",
            no_lf_blob,
            no_lf_blob,
        )
        .unwrap();
        assert_eq!(hunks.len(), 1);
        assert_eq!(line_count, 5);
        assert_eq!(
            hunks[0]
                .lines
                .iter()
                .map(|line| line.kind)
                .collect::<Vec<_>>(),
            vec![
                FileDiffLineKind::Context,
                FileDiffLineKind::Deletion,
                FileDiffLineKind::NoNewline,
                FileDiffLineKind::Addition,
                FileDiffLineKind::NoNewline,
            ]
        );
        assert!(hunks[0]
            .lines
            .iter()
            .filter(|line| line.kind == FileDiffLineKind::NoNewline)
            .all(|line| {
                line.text == "No newline at end of file"
                    && line.old_line.is_none()
                    && line.new_line.is_none()
            }));

        // Content-line counts alone do not prove a hunk complete: the required
        // new-side no-newline marker must also be a fully terminated line.
        let missing_final_marker = "diff --git a/n.txt b/n.txt\nindex 1..2 100644\n--- a/n.txt\n+++ b/n.txt\n@@ -1,2 +1,2 @@\n one\n-two\n\\ No newline at end of file\n+two changed\n";
        assert!(matches!(
            parse_git_diff_output_with_meta(
                missing_final_marker.as_bytes(),
                false,
                100,
                "n.txt",
                no_lf_blob,
                no_lf_blob
            ),
            Err(DiffError::MalformedOutput { .. })
        ));
        let (hunks, count, reached) = parse_git_diff_output_with_meta(
            missing_final_marker.as_bytes(),
            true,
            100,
            "n.txt",
            no_lf_blob,
            no_lf_blob,
        )
        .unwrap();
        assert!(hunks.is_empty());
        assert_eq!(count, 0);
        assert!(!reached);
        let unterminated_marker = &no_newline[..no_newline.len() - 1];
        assert!(matches!(
            parse_git_diff_output_with_meta(
                unterminated_marker.as_bytes(),
                false,
                100,
                "n.txt",
                no_lf_blob,
                no_lf_blob
            ),
            Err(DiffError::MalformedOutput { .. })
        ));
        let (hunks, count, _) = parse_git_diff_output_with_meta(
            unterminated_marker.as_bytes(),
            true,
            100,
            "n.txt",
            no_lf_blob,
            no_lf_blob,
        )
        .unwrap();
        assert!(hunks.is_empty());
        assert_eq!(count, 0);

        // An unchanged EOF context line without LF needs exactly one marker
        // (covering both sides), not two.
        let context_eof = "@@ -1,2 +1,2 @@\n-old\n+new\n last\n\\ No newline at end of file\n";
        let (hunks, count, _) = parse_git_diff_output_with_meta(
            context_eof.as_bytes(),
            false,
            100,
            "f.txt",
            no_lf_blob,
            no_lf_blob,
        )
        .unwrap();
        assert_eq!(hunks.len(), 1);
        assert_eq!(count, 4);
        assert_eq!(hunks[0].lines[3].kind, FileDiffLineKind::NoNewline);
        let missing_context_marker = "@@ -1,2 +1,2 @@\n-old\n+new\n last\n";
        assert!(matches!(
            parse_git_diff_output_with_meta(
                missing_context_marker.as_bytes(),
                false,
                100,
                "f.txt",
                no_lf_blob,
                no_lf_blob
            ),
            Err(DiffError::MalformedOutput { .. })
        ));
        let (hunks, count, _) = parse_git_diff_output_with_meta(
            missing_context_marker.as_bytes(),
            true,
            100,
            "f.txt",
            no_lf_blob,
            no_lf_blob,
        )
        .unwrap();
        assert!(hunks.is_empty());
        assert_eq!(count, 0);
        // A marker when no EOF line is pending is malformed, never accepted.
        let stray_marker = "@@ -1,1 +1,1 @@\n-a\n+b\n\\ No newline at end of file\n";
        assert!(matches!(
            parse_git_diff_output(stray_marker.as_bytes(), false, 100, "a.c"),
            Err(DiffError::MalformedOutput { .. })
        ));

        // Line limits keep only complete hunks and never fabricate a partial tail.
        let (capped, count, reached) =
            parse_git_diff_output(sample.as_bytes(), false, 5, "a.c").unwrap();
        assert_eq!(capped.len(), 1);
        assert_eq!(count, 5);
        assert!(reached);
        let (exact, count, reached) =
            parse_git_diff_output(sample.as_bytes(), false, 9, "a.c").unwrap();
        assert_eq!(exact.len(), 2);
        assert_eq!(count, 9);
        assert!(!reached);
        let (too_small, count, reached) =
            parse_git_diff_output(sample.as_bytes(), false, 4, "a.c").unwrap();
        assert!(too_small.is_empty());
        assert_eq!(count, 0);
        assert!(reached);

        // Partial parse drops an unterminated tail line / incomplete final hunk.
        let unterminated = "@@ -1,2 +1,2 @@\n one\n-two\n+two changed";
        assert!(matches!(
            parse_git_diff_output(unterminated.as_bytes(), false, 100, "a.c"),
            Err(DiffError::MalformedOutput { .. })
        ));
        let (hunks, count, reached) =
            parse_git_diff_output(unterminated.as_bytes(), true, 100, "a.c").unwrap();
        assert!(hunks.is_empty());
        assert_eq!(count, 0);
        assert!(!reached);
        let incomplete_second_hunk = "@@ -1,1 +1,1 @@\n-a\n+b\n@@ -5,2 +5,2 @@\n x\n";
        assert!(matches!(
            parse_git_diff_output(incomplete_second_hunk.as_bytes(), false, 100, "a.c"),
            Err(DiffError::MalformedOutput { .. })
        ));
        let (hunks, count, _) =
            parse_git_diff_output(incomplete_second_hunk.as_bytes(), true, 100, "a.c").unwrap();
        assert_eq!(hunks.len(), 1);
        assert_eq!(count, 2);
        let only_headers = "diff --git a/a.c b/a.c\nindex 1..2 100644\n";
        assert!(matches!(
            parse_git_diff_output(only_headers.as_bytes(), false, 100, "a.c"),
            Err(DiffError::MalformedOutput { .. })
        ));
        let (hunks, count, reached) =
            parse_git_diff_output(only_headers.as_bytes(), true, 100, "a.c").unwrap();
        assert!(hunks.is_empty());
        assert_eq!(count, 0);
        assert!(!reached);

        // Binary/mode/rename markers are explicit UnsupportedChange errors.
        for (raw, needle) in [
            (
                "diff --git a/a.bin b/a.bin\nBinary files a/a.bin and b/a.bin differ\n",
                "binary",
            ),
            (
                "diff --git a/a.c b/a.c\nold mode 100644\nnew mode 100755\n",
                "mode/rename",
            ),
            (
                "diff --git a/old b/new\nsimilarity index 100%\nrename from old\nrename to new\n",
                "mode/rename",
            ),
        ] {
            match parse_git_diff_output(raw.as_bytes(), false, 100, "a.c").unwrap_err() {
                DiffError::UnsupportedChange { reason, .. } => {
                    assert!(
                        reason.contains(needle),
                        "expected {needle:?} in reason {reason:?}"
                    );
                }
                other => panic!("expected UnsupportedChange for {raw:?}, got {other:?}"),
            }
        }

        // Malformed headers, counts, blank hunk lines and unexpected lines fail closed.
        for raw in [
            "@@ -x,2 +1,2 @@\n",
            "@@ -0,2 +1,2 @@\n one\n",
            "@@ -1,2 +1,2 @@\n\n",
            "@@ -1,1 +1,1 @@\n?bad\n",
            "unexpected headerless line\n",
        ] {
            assert!(
                matches!(
                    parse_git_diff_output(raw.as_bytes(), false, 100, "a.c"),
                    Err(DiffError::MalformedOutput { .. })
                ),
                "expected MalformedOutput for {raw:?}"
            );
        }
        assert!(matches!(
            parse_git_diff_output(b"@@ -1,2 +1,2 @@\n one\n", false, 100, "a.c"),
            Err(DiffError::MalformedOutput { .. })
        ));
    }

    #[test]
    fn single_line_git_output_preserves_spaces_and_rejects_malformed() {
        assert_eq!(
            parse_single_git_output_line(b" cfg/git/attributes\n", "var", "var").unwrap(),
            " cfg/git/attributes"
        );
        assert_eq!(
            parse_single_git_output_line(b"path with trailing space \r\n", "var", "var").unwrap(),
            "path with trailing space "
        );
        for bad in [
            b"".as_slice(),
            b"path-without-terminator".as_slice(),
            b"\n".as_slice(),
            b"\r\n".as_slice(),
            b"a\nb\n".as_slice(),
            b"a\nb\r\n".as_slice(),
            b"interior\rcr\n".as_slice(),
        ] {
            assert!(
                matches!(
                    parse_single_git_output_line(bad, "var", "var"),
                    Err(DiffError::History(HistoryError::GitCommand { .. }))
                ),
                "expected typed rejection for {bad:?}"
            );
        }
        assert!(matches!(
            parse_single_git_output_line(&[b'a', 0xff, b'\n'], "var", "var"),
            Err(DiffError::History(HistoryError::GitCommand { .. }))
        ));
    }
}
