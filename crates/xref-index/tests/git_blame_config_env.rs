//! Effective global/system `blame.*` config rejection test (#77 review).

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use xref_index::history::{pinned_file_blame, BlameError, FileBlameOptions};

fn find_git_in_path() -> PathBuf {
    let path_var = std::env::var_os("PATH").expect("PATH must be set");
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(if cfg!(windows) { "git.exe" } else { "git" });
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!("git executable not found in PATH");
}

fn run_git(git: &std::path::Path, cwd: &std::path::Path, args: &[&str]) -> String {
    let output = Command::new(git)
        .current_dir(cwd)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed to start: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[test]
fn effective_global_and_system_blame_config_are_rejected_without_worktree_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let real_git = find_git_in_path();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    run_git(&real_git, &repo, &["init", "-q"]);
    run_git(
        &real_git,
        &repo,
        &["config", "user.email", "config-env@example.test"],
    );
    run_git(&real_git, &repo, &["config", "user.name", "Config Env"]);
    run_git(&real_git, &repo, &["config", "core.autocrlf", "false"]);
    run_git(&real_git, &repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join("a.c"), "one\ntwo\n").unwrap();
    run_git(&real_git, &repo, &["add", "a.c"]);
    run_git(&real_git, &repo, &["commit", "-q", "-m", "A"]);
    let commit_a = run_git(&real_git, &repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join("a.c"), "one\ntwo B\n").unwrap();
    run_git(&real_git, &repo, &["add", "a.c"]);
    run_git(&real_git, &repo, &["commit", "-q", "-m", "B"]);
    let commit_b = run_git(&real_git, &repo, &["rev-parse", "HEAD"]);
    assert_ne!(commit_a, commit_b);

    let empty_global = tmp.path().join("empty-global.gitconfig");
    let empty_system = tmp.path().join("empty-system.gitconfig");
    fs::write(&empty_global, "").unwrap();
    fs::write(&empty_system, "").unwrap();
    let original_global = std::env::var_os("GIT_CONFIG_GLOBAL");
    let original_system = std::env::var_os("GIT_CONFIG_SYSTEM");
    std::env::set_var("GIT_CONFIG_GLOBAL", &empty_global);
    std::env::set_var("GIT_CONFIG_SYSTEM", &empty_system);

    let baseline =
        pinned_file_blame(&repo, &commit_b, "a.c", 1, 2, FileBlameOptions::default()).unwrap();
    assert!(baseline.complete);
    assert_eq!(baseline.lines[1].commit, commit_b);

    let blame_global = tmp.path().join("blame-global.gitconfig");
    fs::write(
        &blame_global,
        "[blame]\n\tignoreRevsFile = worktree-missing-ignore.txt\n",
    )
    .unwrap();
    std::env::set_var("GIT_CONFIG_GLOBAL", &blame_global);
    let global_result =
        pinned_file_blame(&repo, &commit_b, "a.c", 1, 2, FileBlameOptions::default());
    std::env::set_var("GIT_CONFIG_GLOBAL", &empty_global);
    match global_result {
        Err(BlameError::UnsupportedConfiguration { key, .. }) => {
            assert!(key.to_ascii_lowercase().contains("blame.ignorerevsfile"));
        }
        other => panic!("expected global config rejection, got {other:?}"),
    }

    let blame_system = tmp.path().join("blame-system.gitconfig");
    fs::write(&blame_system, "[blame]\n\tshowRoot = true\n").unwrap();
    std::env::set_var("GIT_CONFIG_SYSTEM", &blame_system);
    let system_result =
        pinned_file_blame(&repo, &commit_b, "a.c", 1, 2, FileBlameOptions::default());
    std::env::set_var("GIT_CONFIG_SYSTEM", &empty_system);
    match system_result {
        Err(BlameError::UnsupportedConfiguration { key, .. }) => {
            assert!(key.to_ascii_lowercase().contains("blame."));
        }
        other => panic!("expected system config rejection, got {other:?}"),
    }

    match original_global {
        Some(value) => std::env::set_var("GIT_CONFIG_GLOBAL", value),
        None => std::env::remove_var("GIT_CONFIG_GLOBAL"),
    }
    match original_system {
        Some(value) => std::env::set_var("GIT_CONFIG_SYSTEM", value),
        None => std::env::remove_var("GIT_CONFIG_SYSTEM"),
    }
}
