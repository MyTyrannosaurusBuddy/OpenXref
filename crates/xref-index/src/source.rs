//! Capture-time source revision provenance for immutable generations.
//!
//! Only ordinary single-repository roots and non-Git directories are covered.
//! A Git HEAD is an observation, not proof: a generation may claim an exact
//! commit only when the captured indexed bytes match that commit's blob IDs
//! and the worktree stayed clean and at the same HEAD before/after capture.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StatusEntry {
    pub code: String,
    pub path: String,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct GitObservation {
    /// `.git` exists at the indexed root (directory or linked-worktree file).
    pub git_present: bool,
    /// `git rev-parse --show-toplevel` resolved to this exact root.
    pub is_git_root: bool,
    /// Full commit id observed at capture; never used as `commit` without proof.
    pub head: Option<String>,
    /// Sorted porcelain v1 status entries (untracked files included).
    pub status: Vec<StatusEntry>,
    /// HEAD tree blob SHA-1 by path (only fetched for the before capture).
    pub tree_blobs: Option<HashMap<String, String>>,
    /// Any git command/probe failure or unsupported repository layout.
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct CapturedSourceFile {
    pub path: String,
    pub blake3: String,
    pub git_blob_sha1: String,
}

fn git_command(root: &Path, args: &[&str]) -> Result<Output, String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(root);
    command.args(args);
    command.env("GIT_OPTIONAL_LOCKS", "0");
    command.env("LC_ALL", "C");
    command
        .output()
        .map_err(|e| format!("git {} failed to start: {e}", args.join(" ")))
}

fn git_output(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = git_command(root, args)?;
    if !output.status.success() {
        return Err(format!(
            "git {} exited {}: {}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

fn valid_commit_id(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn parse_status_porcelain_z(stdout: &[u8], ignore_prefix: Option<&str>) -> Vec<StatusEntry> {
    let mut entries = Vec::new();
    let mut parts = stdout.split(|b| *b == 0).peekable();
    while let Some(entry) = parts.next() {
        if entry.is_empty() || entry.len() < 4 {
            continue;
        }
        let code = String::from_utf8_lossy(&entry[..2]).into_owned();
        // Porcelain v1 -z: `XY path\0`; rename/copy entries are followed by
        // the original path as a separate NUL-terminated field.
        let path_bytes = if entry[2] == b' ' {
            &entry[3..]
        } else {
            continue;
        };
        let path = String::from_utf8_lossy(path_bytes).into_owned();
        let rename_or_copy = code.starts_with('R')
            || code.starts_with('C')
            || code
                .as_bytes()
                .get(1)
                .is_some_and(|c| *c == b'R' || *c == b'C');
        if rename_or_copy {
            let _ = parts.next();
        }
        if let Some(prefix) = ignore_prefix {
            let clean = path.trim_end_matches('/');
            if clean == prefix || clean.starts_with(&format!("{prefix}/")) {
                continue;
            }
        }
        entries.push(StatusEntry { code, path });
    }
    entries.sort_by(|a, b| a.code.cmp(&b.code).then_with(|| a.path.cmp(&b.path)));
    entries
}

fn parse_ls_tree_z(stdout: &[u8]) -> HashMap<String, String> {
    let mut blobs = HashMap::new();
    for entry in stdout.split(|b| *b == 0) {
        if entry.is_empty() {
            continue;
        }
        let Some(tab) = entry.iter().position(|b| *b == b'\t') else {
            continue;
        };
        let meta = String::from_utf8_lossy(&entry[..tab]);
        let mut fields = meta.split_whitespace();
        let (_mode, kind, sha) = (fields.next(), fields.next(), fields.next());
        if kind == Some("blob") {
            if let Some(sha) = sha {
                let path = String::from_utf8_lossy(&entry[tab + 1..]).into_owned();
                blobs.insert(path, sha.to_string());
            }
        }
    }
    blobs
}

/// Observe Git state at the indexed root. Never fails the build: errors are
/// recorded as an honest `unknown` provenance reason.
pub(crate) fn observe(
    root: &Path,
    include_tree: bool,
    ignore_prefix: Option<&str>,
) -> GitObservation {
    if !root.join(".git").exists() {
        return GitObservation::default();
    }
    let mut observation = GitObservation {
        git_present: true,
        ..Default::default()
    };
    let root_canon = root.canonicalize().ok();
    let toplevel = match git_output(root, &["rev-parse", "--show-toplevel"]) {
        Ok(out) => String::from_utf8_lossy(&out).trim().to_string(),
        Err(error) => {
            observation.error = Some(error);
            return observation;
        }
    };
    let toplevel_canon = PathBuf::from(&toplevel).canonicalize().ok();
    if root_canon.is_none() || toplevel_canon != root_canon {
        observation.error = Some(format!(
            "root is not the top-level of a single git work tree (toplevel: {toplevel})"
        ));
        return observation;
    }
    observation.is_git_root = true;

    match git_command(root, &["rev-parse", "--verify", "-q", "HEAD"]) {
        Ok(output) if output.status.success() => {
            let head = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !head.is_empty() {
                if !valid_commit_id(&head) {
                    observation.error = Some(format!("unexpected git HEAD value: {head}"));
                    return observation;
                }
                observation.head = Some(head);
            }
        }
        Ok(output) if output.status.code() == Some(1) && output.stderr.is_empty() => {
            // Unborn HEAD (no commit yet); classification degrades to unknown.
            observation.head = None;
        }
        Ok(output) => {
            observation.error = Some(format!(
                "git rev-parse --verify HEAD exited {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
            return observation;
        }
        Err(error) => {
            observation.error = Some(error);
            return observation;
        }
    }

    match git_output(
        root,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    ) {
        Ok(out) => observation.status = parse_status_porcelain_z(&out, ignore_prefix),
        Err(error) => {
            observation.error = Some(error);
            return observation;
        }
    }

    if include_tree {
        if let Some(head) = &observation.head {
            match git_output(root, &["ls-tree", "-r", "-z", head]) {
                Ok(out) => observation.tree_blobs = Some(parse_ls_tree_z(&out)),
                Err(error) => {
                    observation.error = Some(error);
                    return observation;
                }
            }
        }
    }
    observation
}

fn source_fingerprint(files: &[CapturedSourceFile]) -> String {
    let mut sorted: Vec<&CapturedSourceFile> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    let mut hasher = blake3::Hasher::new();
    for file in sorted {
        hasher.update(file.path.as_bytes());
        hasher.update(b"\0");
        hasher.update(file.blake3.as_bytes());
        hasher.update(b"\n");
    }
    hasher.finalize().to_hex().to_string()
}

fn sample(items: &[String], limit: usize) -> (Vec<String>, bool) {
    (
        items.iter().take(limit).cloned().collect(),
        items.len() > limit,
    )
}

fn provenance(
    kind: &str,
    status: &str,
    commit: Option<&str>,
    observed_head: Option<&str>,
    dirty: Option<bool>,
    reason: &str,
    capture: Value,
) -> Value {
    json!({
        "schema_version": 1,
        "kind": kind,
        "status": status,
        "commit": commit,
        "observed_head": observed_head,
        "dirty": dirty,
        "reason": reason,
        "capture": capture,
    })
}

/// Classify capture-time Git observations into the immutable manifest block.
/// `commit` is non-null only for verified clean captures.
pub(crate) fn build_source_revision(
    before: &GitObservation,
    after: &GitObservation,
    files: &[CapturedSourceFile],
) -> Value {
    let head_changed = before.head != after.head;
    let worktree_changed = before.status != after.status;
    let mut matched = 0usize;
    let mut modified = Vec::new();
    let mut untracked = Vec::new();
    if let Some(tree) = &before.tree_blobs {
        for file in files {
            match tree.get(&file.path) {
                Some(blob) if blob.eq_ignore_ascii_case(&file.git_blob_sha1) => matched += 1,
                Some(_) => modified.push(file.path.clone()),
                None => untracked.push(file.path.clone()),
            }
        }
    }
    modified.sort();
    untracked.sort();
    let (modified_sample, modified_truncated) = sample(&modified, 50);
    let (untracked_sample, untracked_truncated) = sample(&untracked, 50);
    let dirty_paths: Vec<String> = before
        .status
        .iter()
        .take(20)
        .map(|entry| format!("{} {}", entry.code, entry.path))
        .collect();
    let dirty_count = before.status.len().max(after.status.len());
    let capture = json!({
        "captured_files": files.len(),
        "matched_head_blobs": matched,
        "modified_in_index_count": modified.len(),
        "modified_in_index": modified_sample,
        "modified_in_index_truncated": modified_truncated,
        "untracked_in_index_count": untracked.len(),
        "untracked_in_index": untracked_sample,
        "untracked_in_index_truncated": untracked_truncated,
        "worktree_dirty_count": dirty_count,
        "worktree_dirty_sample": dirty_paths,
        "worktree_dirty_sample_truncated": dirty_count > dirty_paths.len(),
        "head_before": before.head,
        "head_after": after.head,
        "head_changed_during_capture": head_changed,
        "worktree_changed_during_capture": worktree_changed,
        "source_fingerprint": source_fingerprint(files),
    });

    if !before.git_present && !after.git_present {
        return provenance(
            "directory",
            "unknown",
            None,
            None,
            None,
            "not a git work tree; no source revision provenance was captured",
            capture,
        );
    }
    if before.git_present != after.git_present {
        return provenance(
            "git",
            "unknown",
            None,
            None,
            None,
            "git work tree presence changed during capture; source revision cannot be verified",
            capture,
        );
    }
    if let Some(error) = before.error.as_deref().or(after.error.as_deref()) {
        return provenance(
            "git",
            "unknown",
            None,
            if before.is_git_root {
                before.head.as_deref()
            } else {
                None
            },
            None,
            &format!("source revision could not be verified: {error}"),
            capture,
        );
    }
    if !before.is_git_root || !after.is_git_root {
        return provenance(
            "git",
            "unknown",
            None,
            None,
            None,
            "root is not the top-level of a single git work tree",
            capture,
        );
    }
    if head_changed || worktree_changed {
        return provenance(
            "git",
            "unknown",
            None,
            if before.head == after.head {
                before.head.as_deref()
            } else {
                None
            },
            None,
            "git HEAD or worktree status changed during capture; source revision cannot be verified",
            capture,
        );
    }
    let Some(head) = before.head.as_deref() else {
        return provenance(
            "git",
            "unknown",
            None,
            None,
            None,
            "git work tree has no HEAD commit",
            capture,
        );
    };
    if before.tree_blobs.is_none() {
        return provenance(
            "git",
            "unknown",
            None,
            Some(head),
            None,
            "captured files could not be verified against the HEAD tree",
            capture,
        );
    }

    let dirty_worktree = !before.status.is_empty() || !after.status.is_empty();
    let content_mismatch = !modified.is_empty() || !untracked.is_empty() || matched != files.len();
    if !dirty_worktree && !content_mismatch && !files.is_empty() {
        return provenance(
            "git",
            "clean",
            Some(head),
            Some(head),
            Some(false),
            "captured indexed files match HEAD tree blobs; worktree stayed clean before and after capture",
            capture,
        );
    }

    let mut reasons = Vec::new();
    if dirty_worktree {
        reasons.push(format!(
            "git worktree has {dirty_count} dirty status entries"
        ));
    }
    if !untracked.is_empty() {
        reasons.push(format!(
            "{} untracked file(s) entered the index",
            untracked.len()
        ));
    }
    if !modified.is_empty() {
        reasons.push(format!(
            "{} indexed file(s) differ from HEAD blobs",
            modified.len()
        ));
    }
    if !dirty_worktree && !content_mismatch {
        reasons.push("captured files did not match the HEAD tree".to_string());
    }
    provenance(
        "git",
        "dirty",
        None,
        Some(head),
        Some(true),
        &reasons.join("; "),
        capture,
    )
}

/// An explicit unknown provenance block for a mapped mount that cannot be
/// verified without leaking host paths or remote URLs.
pub(crate) fn unverified_repository_provenance(
    reason: &str,
    files: &[CapturedSourceFile],
) -> Value {
    let capture = json!({
        "captured_files": files.len(),
        "source_fingerprint": source_fingerprint(files),
    });
    provenance("unknown", "unknown", None, None, None, reason, capture)
}

/// Git blob object id (`sha1("blob <len>\\0" + bytes)`), lowercase hex.
pub(crate) fn git_blob_sha1(bytes: &[u8]) -> String {
    let mut data = Vec::with_capacity(bytes.len() + 32);
    data.extend_from_slice(format!("blob {}\0", bytes.len()).as_bytes());
    data.extend_from_slice(bytes);
    let digest = sha1(&data);
    let mut out = String::with_capacity(40);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut message = Vec::with_capacity(data.len() + 72);
    message.extend_from_slice(data);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in message.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let start = i * 4;
            *word = u32::from_be_bytes([
                chunk[start],
                chunk[start + 1],
                chunk[start + 2],
                chunk[start + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = if i < 20 {
                ((b & c) | ((!b) & d), 0x5A82_7999)
            } else if i < 40 {
                (b ^ c ^ d, 0x6ED9_EBA1)
            } else if i < 60 {
                ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC)
            } else {
                (b ^ c ^ d, 0xCA62_C1D6)
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(code: &str, path: &str) -> StatusEntry {
        StatusEntry {
            code: code.to_string(),
            path: path.to_string(),
        }
    }

    fn file(path: &str, blob: &str) -> CapturedSourceFile {
        CapturedSourceFile {
            path: path.to_string(),
            blake3: format!("blake3-{path}"),
            git_blob_sha1: blob.to_string(),
        }
    }

    fn clean_obs(head: &str, tree: HashMap<String, String>) -> GitObservation {
        GitObservation {
            git_present: true,
            is_git_root: true,
            head: Some(head.to_string()),
            status: Vec::new(),
            tree_blobs: Some(tree),
            error: None,
        }
    }

    #[test]
    fn git_blob_sha1_known_vectors() {
        assert_eq!(
            git_blob_sha1(b""),
            "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
        );
        assert_eq!(
            git_blob_sha1(b"hello\n"),
            "ce013625030ba8dba906f756967f9e9ca394464a"
        );
        assert_eq!(
            git_blob_sha1(b"abc"),
            "f2ba8f84ab5c1bce84a7b441cb1959cfc7093b7f"
        );
    }

    #[test]
    fn parses_porcelain_status_with_untracked_and_rename() {
        let raw = b"?? new.c\0 M tracked.c\0R  new-name.c\0old-name.c\0";
        let entries = parse_status_porcelain_z(raw, None);
        assert_eq!(
            entries,
            vec![
                status(" M", "tracked.c"),
                status("??", "new.c"),
                status("R ", "new-name.c"),
            ]
        );
        let filtered = parse_status_porcelain_z(b"?? .xref/a\0?? src/a.c\0", Some(".xref"));
        assert_eq!(filtered, vec![status("??", "src/a.c")]);
    }

    #[test]
    fn parses_ls_tree_blobs_only() {
        let raw = b"100644 blob abc123\tb.c\0\
                    100644 blob def456\ta.c\0\
                    160000 commit 999999\tsubmodule\0";
        let blobs = parse_ls_tree_z(raw);
        assert_eq!(blobs.get("a.c").map(String::as_str), Some("def456"));
        assert_eq!(blobs.get("b.c").map(String::as_str), Some("abc123"));
        assert!(!blobs.contains_key("submodule"));
    }

    #[test]
    fn clean_capture_is_exact_commit() {
        let head = "1111111111111111111111111111111111111111";
        let mut tree = HashMap::new();
        tree.insert("a.c".to_string(), "aaa".to_string());
        let obs = clean_obs(head, tree);
        let files = vec![file("a.c", "aaa")];
        let value = build_source_revision(&obs, &obs, &files);
        assert_eq!(value["status"], "clean");
        assert_eq!(value["kind"], "git");
        assert_eq!(value["commit"], head);
        assert_eq!(value["observed_head"], head);
        assert_eq!(value["dirty"], false);
        assert_eq!(value["capture"]["matched_head_blobs"], 1);
        assert_eq!(value["capture"]["untracked_in_index_count"], 0);
        assert_eq!(
            value["capture"]["source_fingerprint"]
                .as_str()
                .unwrap()
                .len(),
            64
        );
    }

    #[test]
    fn dirty_untracked_and_modified_never_claim_commit() {
        let head = "2222222222222222222222222222222222222222";
        let mut tree = HashMap::new();
        tree.insert("a.c".to_string(), "aaa".to_string());
        let mut before = clean_obs(head, tree);
        let files = vec![file("a.c", "changed"), file("untracked.c", "uuu")];
        before.status = vec![status(" M", "a.c"), status("??", "untracked.c")];
        let value = build_source_revision(&before, &before, &files);
        assert_eq!(value["status"], "dirty");
        assert!(value["commit"].is_null());
        assert_eq!(value["observed_head"], head);
        assert_eq!(value["dirty"], true);
        assert_eq!(value["capture"]["modified_in_index_count"], 1);
        assert_eq!(value["capture"]["modified_in_index"][0], "a.c");
        assert_eq!(value["capture"]["untracked_in_index_count"], 1);
        assert_eq!(value["capture"]["untracked_in_index"][0], "untracked.c");
        assert!(value["reason"]
            .as_str()
            .unwrap()
            .contains("untracked file(s) entered the index"));
    }

    #[test]
    fn capture_change_and_no_git_degrade_to_unknown() {
        let head = "3333333333333333333333333333333333333333";
        let mut tree = HashMap::new();
        tree.insert("a.c".to_string(), "aaa".to_string());
        let before = clean_obs(head, tree);
        let mut after = before.clone();
        after.status = vec![status("??", "late.c")];
        let files = vec![file("a.c", "aaa")];
        let changed = build_source_revision(&before, &after, &files);
        assert_eq!(changed["status"], "unknown");
        assert!(changed["commit"].is_null());
        assert_eq!(changed["capture"]["worktree_changed_during_capture"], true);

        let mut head_moved = before.clone();
        head_moved.head = Some("4444444444444444444444444444444444444444".to_string());
        let moved = build_source_revision(&before, &head_moved, &files);
        assert_eq!(moved["status"], "unknown");
        assert!(moved["commit"].is_null());
        assert!(moved["observed_head"].is_null());
        assert_eq!(moved["capture"]["head_changed_during_capture"], true);

        let no_git = build_source_revision(
            &GitObservation::default(),
            &GitObservation::default(),
            &files,
        );
        assert_eq!(no_git["status"], "unknown");
        assert_eq!(no_git["kind"], "directory");
        assert!(no_git["commit"].is_null());
        assert!(no_git["observed_head"].is_null());
        assert!(no_git["dirty"].is_null());
    }
}
