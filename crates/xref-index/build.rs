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
    println!("cargo:rerun-if-env-changed=OPENXREF_BUILD_COMMIT");
    println!("cargo:rerun-if-env-changed=OPENXREF_BUILD_DIRTY");
    // HEAD alone does not change when committing on the same branch. Watch
    // the resolved git dir (works for worktree `.git` files too), refs and
    // index so normal incremental builds do not keep a stale SHA.
    if let Some(git_dir) = git(&["rev-parse", "--git-dir"]) {
        for rel in ["HEAD", "index", "packed-refs", "refs"] {
            println!("cargo:rerun-if-changed={git_dir}/{rel}");
        }
    }

    let commit_env = std::env::var("OPENXREF_BUILD_COMMIT")
        .ok()
        .filter(|v| !v.trim().is_empty());
    if let Some(value) = &commit_env {
        let valid = value == "unknown"
            || ((value.len() == 40 || value.len() == 64)
                && value.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(valid, "OPENXREF_BUILD_COMMIT must be hex or `unknown`");
    }
    let commit = commit_env
        .or_else(|| git(&["rev-parse", "HEAD"]))
        .unwrap_or_else(|| "unknown".to_string());
    let dirty = std::env::var("OPENXREF_BUILD_DIRTY")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .inspect(|v| {
            assert!(
                matches!(v.as_str(), "true" | "false" | "unknown"),
                "OPENXREF_BUILD_DIRTY must be true, false or unknown"
            );
        })
        .or_else(|| {
            if commit == "unknown" {
                Some("unknown".to_string())
            } else {
                git(&["status", "--porcelain", "--untracked-files=no"]).map(|s| {
                    if s.is_empty() {
                        "false".to_string()
                    } else {
                        "true".to_string()
                    }
                })
            }
        })
        .unwrap_or_else(|| "unknown".to_string());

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
