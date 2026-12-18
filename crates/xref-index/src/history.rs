//! Independent read-only Git file-history adapter over a recorded single-repo
//! snapshot revision.
//!
//! Scope is deliberately narrow:
//! - only file history (no blame, diff viewer, cross-repo history, HTTP/UI, or
//!   automatic history index);
//! - history starts at the recorded clean snapshot commit, never at live HEAD;
//! - only read-only Git plumbing (`rev-parse`, `rev-list`, `diff-tree`,
//!   `cat-file`, `ls-tree`, plus strictly shaped read-only `config --get`)
//!   with optional locks disabled, literal pathspecs, lazy fetch disabled
//!   (`GIT_NO_LAZY_FETCH=1`), no fetch/checkout, and no writes to the
//!   worktree, index, refs or objects;
//! - partial/promisor clones are rejected explicitly (`UnsupportedRepository`)
//!   rather than allowed to lazily fetch missing objects and report complete;
//! - bounded commit scan count, returned entry count and returned metadata
//!   bytes, with explicit `truncated`/`complete`/`incomplete_reasons`;
//! - renames are not followed; the result carries an explicit boundary note.
//!
//! Unknown or failed states (no Git, missing commit/object, invalid path,
//! dirty/unknown snapshot, shallow repository) are explicit typed errors or
//! incomplete results, never empty "complete" history.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;

use serde::Serialize;
use serde_json::Value;
use thiserror::Error;

pub const DEFAULT_HISTORY_LIMIT: usize = 20;
pub const MAX_HISTORY_LIMIT: usize = 100;
pub const DEFAULT_MAX_COMMITS_SCANNED: usize = 256;
pub const MAX_COMMITS_SCANNED: usize = 4096;
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 256 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
pub const MAX_PATH_BYTES: usize = 4096;
pub const RENAME_BOUNDARY_NOTE: &str = "file history is for this literal repo-relative path only; renames are not followed, so earlier commits may exist under a different path";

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
    "config",
];
const READ_ONLY_CONFIG_KEYS: &[&str] = &["extensions.partialClone"];
const PROMISOR_CONFIG_PATTERN: &str = r"^remote\..*\.promisor$";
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

fn validate_read_only_git_args(args: &[String]) -> Result<(), String> {
    let subcommand = args.first().map(String::as_str).unwrap_or("");
    if !ALLOWED_READ_ONLY_GIT_SUBCOMMANDS.contains(&subcommand) {
        return Err(format!(
            "git subcommand {subcommand:?} is not in the read-only plumbing allowlist"
        ));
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
                valid_key(key) && key == PROMISOR_CONFIG_PATTERN
            }
            [_, query_type, flag, key] if query_type == "--type=bool" && flag == "--get-regexp" => {
                valid_key(key) && key == PROMISOR_CONFIG_PATTERN
            }
            _ => false,
        };
        if !allowed {
            return Err(
                "git config is allowed only as read-only --get/--get-all <key>, --get-regexp <fixed promisor pattern>, or --type=bool --get-regexp <fixed promisor pattern>"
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

fn verify_repo_root(repo_root: &Path) -> Result<(), HistoryError> {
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
    Ok(())
}

fn config_query_absent(output: &GitOutput) -> bool {
    !output.success
        && output.exit_code == Some(1)
        && output.stdout.is_empty()
        && output.stderr.is_empty()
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

/// Query history only from a clean single-repository snapshot manifest's
/// `source_revision` block. Dirty/unknown/legacy/non-Git snapshots are rejected
/// explicitly instead of being treated as empty history.
pub fn recent_file_history_for_snapshot(
    repo_root: &Path,
    manifest: &Value,
    path: &str,
    options: FileHistoryOptions,
) -> Result<FileHistory, HistoryError> {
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
    recent_file_history(repo_root, commit, path, options)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        for allowed in [
            vec!["config", "--get", "extensions.partialClone"],
            vec!["config", "--get-all", "remote.origin.promisor"],
            vec!["config", "--get-regexp", PROMISOR_CONFIG_PATTERN],
            vec![
                "config",
                "--type=bool",
                "--get-regexp",
                PROMISOR_CONFIG_PATTERN,
            ],
            vec!["rev-parse", "--show-toplevel"],
            vec!["ls-tree", "-z", "HEAD", "--", "a.c"],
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
            vec!["config", "--type=bool", "--get", PROMISOR_CONFIG_PATTERN],
            vec!["config", "--type=bool", "--get-regexp", "^.*$"],
            vec![
                "config",
                "--type=int",
                "--get-regexp",
                PROMISOR_CONFIG_PATTERN,
            ],
            vec!["fetch"],
            vec!["status"],
            vec!["checkout"],
        ] {
            assert!(
                validate_read_only_git_args(&git_args(&rejected)).is_err(),
                "expected rejected: {rejected:?}"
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
}
