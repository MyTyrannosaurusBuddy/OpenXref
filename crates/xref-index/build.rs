use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    // HEAD alone does not change when committing on the same branch. Watch
    // the resolved git dir (works for worktree `.git` files too), refs and
    // index so normal incremental builds do not keep a stale SHA.
    if let Some(git_dir) = git(&["rev-parse", "--git-dir"]) {
        for rel in ["HEAD", "index", "packed-refs", "refs"] {
            println!("cargo:rerun-if-changed={git_dir}/{rel}");
        }
    }

    // External OPENXREF_BUILD_COMMIT/OPENXREF_BUILD_DIRTY overrides are
    // intentionally ignored: release provenance must come from the checkout
    // itself, not caller-supplied strings. In CI, GITHUB_SHA must match the
    // checked-out HEAD or the build fails.
    let head = git(&["rev-parse", "HEAD"]).filter(|v| !v.is_empty());
    if let Some(expected) = std::env::var("GITHUB_SHA")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
    {
        let valid = (expected.len() == 40 || expected.len() == 64)
            && expected.chars().all(|c| c.is_ascii_hexdigit());
        assert!(
            valid,
            "GITHUB_SHA must be a 40/64 hex commit, got {expected:?}"
        );
        assert_eq!(
            head.as_deref(),
            Some(expected.as_str()),
            "GITHUB_SHA {expected} does not match checkout HEAD {:?}; refusing to stamp a mismatched build",
            head
        );
    }
    let commit = head.unwrap_or_else(|| "unknown".to_string());
    let dirty = if commit == "unknown" {
        "unknown".to_string()
    } else {
        // Include untracked files: an unadded source file compiled into the
        // binary is not a clean build. Only unrelated ignored build outputs
        // are excluded by git itself.
        match git(&["status", "--porcelain"]) {
            Some(status) if status.is_empty() => "false".to_string(),
            Some(_) => "true".to_string(),
            None => "unknown".to_string(),
        }
    };

    println!("cargo:rustc-env=OPENXREF_GIT_COMMIT={commit}");
    println!("cargo:rustc-env=OPENXREF_GIT_DIRTY={dirty}");

    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let short = if commit == "unknown" {
        "unknown".to_string()
    } else {
        commit.chars().take(12).collect()
    };
    let suffix = if dirty == "true" { ".dirty" } else { "" };
    println!("cargo:rustc-env=OPENXREF_BUILD_VERSION={version}+{short}{suffix}");
    println!("cargo:rustc-env=OPENXREF_BUILD_DETAIL={version} commit {commit} dirty {dirty}");
}
