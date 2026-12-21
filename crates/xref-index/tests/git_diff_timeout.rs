//! Process-boundary timeout and argument/env test for pinned read-only diff (#80).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use xref_index::history::{
    pinned_file_diff, DiffError, DiffIncompleteReason, FileDiffOptions, HistoryError,
};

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

fn run_real_git(git: &Path, cwd: &Path, args: &[&str]) -> String {
    let output = Command::new(git)
        .current_dir(cwd)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("failed to run real git {args:?}: {error}"));
    assert!(
        output.status.success(),
        "real git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn tree_snapshot(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let file_type = entry.file_type().unwrap();
            assert!(!file_type.is_symlink(), "unexpected symlink: {path:?}");
            let rel = path.strip_prefix(root).unwrap().to_string_lossy();
            let rel = rel.replace('\\', "/");
            if file_type.is_dir() {
                out.insert(format!("{rel}/"), "dir".to_string());
                walk(root, &path, out);
            } else {
                let digest = blake3::hash(&fs::read(&path).unwrap()).to_hex().to_string();
                out.insert(rel, digest);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

struct EnvGuard {
    key: &'static str,
    original: Option<OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let original = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, original }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.original {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

#[test]
fn pinned_diff_timeout_kills_child_keeps_only_complete_hunks_and_fixes_args_env() {
    let tmp = tempfile::tempdir().unwrap();
    let real_git = find_git_in_path();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    run_real_git(&real_git, &repo, &["init", "-q"]);
    run_real_git(
        &real_git,
        &repo,
        &["config", "user.email", "diff-timeout@example.test"],
    );
    run_real_git(&real_git, &repo, &["config", "user.name", "Diff Timeout"]);
    run_real_git(&real_git, &repo, &["config", "core.autocrlf", "false"]);
    run_real_git(&real_git, &repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join("a.c"), "one\ntwo\n").unwrap();
    run_real_git(&real_git, &repo, &["add", "a.c"]);
    run_real_git(&real_git, &repo, &["commit", "-q", "-m", "A"]);
    let commit_a = run_real_git(&real_git, &repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join("a.c"), "one\ntwo changed\n").unwrap();
    run_real_git(&real_git, &repo, &["add", "a.c"]);
    run_real_git(&real_git, &repo, &["commit", "-q", "-m", "B"]);
    let commit_b = run_real_git(&real_git, &repo, &["rev-parse", "HEAD"]);
    assert_ne!(commit_a, commit_b);

    let fake_src = r#"
use std::fs::OpenOptions;
use std::io::Write;
use std::process::{exit, Command};
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Ok(log) = std::env::var("FAKE_GIT_LOG") {
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log) {
            let external = std::env::var("GIT_EXTERNAL_DIFF").unwrap_or_else(|_| "<unset>".to_string());
            let opts = std::env::var("GIT_DIFF_OPTS").unwrap_or_else(|_| "<unset>".to_string());
            let config = std::env::var("GIT_CONFIG").unwrap_or_else(|_| "<unset>".to_string());
            let _ = writeln!(
                file,
                "args={} | GIT_EXTERNAL_DIFF={} | GIT_DIFF_OPTS={} | GIT_CONFIG={}",
                args.join(" "),
                external,
                opts,
                config
            );
        }
    }
    if args.as_slice() == ["--version"] {
        println!("git version 2.53.0");
        return;
    }
    if args.iter().any(|arg| arg == "diff") {
        let mut stdout = std::io::stdout();
        stdout
            .write_all(
                b"diff --git a/a.c b/a.c\nindex 1111111..2222222 100644\n--- a/a.c\n+++ b/a.c\n@@ -1,2 +1,2 @@\n one\n-two\n+two changed\n@@ -10,2 +10,2 @@\n ten\n",
            )
            .unwrap();
        stdout.flush().unwrap();
        std::thread::sleep(Duration::from_secs(15));
        exit(0);
    }
    if args.iter().any(|arg| arg == r"^diff\.")
        && std::env::var("FAKE_GIT_SLOW_MODE").as_deref() == Ok("config")
    {
        std::thread::sleep(Duration::from_secs(15));
        exit(0);
    }
    let real = std::env::var("FAKE_GIT_REAL").expect("FAKE_GIT_REAL");
    let status = Command::new(real)
        .args(&args)
        .status()
        .expect("spawn real git");
    exit(status.code().unwrap_or(1));
}
"#;

    let fake_dir = tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_dir).unwrap();
    let fake_src_path = tmp.path().join("fake_diff_git.rs");
    fs::write(&fake_src_path, fake_src).unwrap();
    let fake_exe = fake_dir.join(if cfg!(windows) { "git.exe" } else { "git" });
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let compiled = Command::new(rustc)
        .arg("--edition=2021")
        .arg(&fake_src_path)
        .arg("-o")
        .arg(&fake_exe)
        .output()
        .expect("failed to run rustc for fake git");
    assert!(
        compiled.status.success(),
        "rustc failed compiling fake git:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&compiled.stdout),
        String::from_utf8_lossy(&compiled.stderr)
    );

    let original_path = std::env::var_os("PATH").unwrap_or_default();
    let mut path_entries = vec![fake_dir];
    path_entries.extend(std::env::split_paths(&original_path));
    let fake_path = std::env::join_paths(path_entries).unwrap();
    let trace_log = tmp.path().join("fake-git.log");
    let _path_guard = EnvGuard::set("PATH", &fake_path);
    let _real_guard = EnvGuard::set("FAKE_GIT_REAL", &real_git);
    let _log_guard = EnvGuard::set("FAKE_GIT_LOG", &trace_log);
    // These must be stripped by the shared wrapper even when inherited from
    // the caller's environment.
    let _external_guard = EnvGuard::set("GIT_EXTERNAL_DIFF", "must-be-cleared");
    let _opts_guard = EnvGuard::set("GIT_DIFF_OPTS", "--unified=0");
    let _config_guard = EnvGuard::set("GIT_CONFIG", "must-be-cleared");

    let before_git = tree_snapshot(&repo.join(".git"));
    let before_repo = tree_snapshot(&repo);
    let started = Instant::now();
    let result = pinned_file_diff(
        &repo,
        &commit_a,
        &commit_b,
        "a.c",
        FileDiffOptions {
            max_output_bytes: 4096,
            max_lines: 100,
            timeout_ms: 500,
        },
    );
    let elapsed = started.elapsed();

    let result =
        result.unwrap_or_else(|error| panic!("expected incomplete timeout result, got {error:?}"));
    assert!(!result.complete, "timeout must not be marked complete");
    assert!(result.truncated, "timeout must be marked truncated");
    assert_eq!(
        result.incomplete_reasons,
        vec![DiffIncompleteReason::TimeoutReached]
    );
    assert_eq!(result.incomplete_reasons[0].as_str(), "timeout_reached");
    // The fake diff child sleeps 15s; the timeout is 500ms. Leave ample room
    // for the other real-git metadata probes on a loaded Windows runner, but
    // stay well below the 15s sleep to prove the child was actually killed.
    assert!(
        elapsed.as_secs() < 10,
        "timeout should kill git promptly rather than sleeping 15s: {elapsed:?}"
    );
    assert_eq!(result.hunks.len(), 1, "only the complete hunk is retained");
    assert_eq!(result.hunks[0].header, "@@ -1,2 +1,2 @@");
    assert_eq!(result.hunks[0].old_start, 1);
    assert_eq!(result.hunks[0].old_lines, 2);
    assert_eq!(result.hunks[0].new_start, 1);
    assert_eq!(result.hunks[0].new_lines, 2);
    assert_eq!(result.hunks[0].lines.len(), 3);
    assert_eq!(result.line_count, 3);
    assert!(result.output_bytes > 0);
    assert_eq!(result.max_lines, 100);
    assert_eq!(result.max_output_bytes, 4096);
    assert_eq!(result.timeout_ms, 500);

    let log = fs::read_to_string(&trace_log).unwrap_or_default();
    for line in log.lines() {
        assert!(
            line.contains(
                "| GIT_EXTERNAL_DIFF=<unset> | GIT_DIFF_OPTS=<unset> | GIT_CONFIG=<unset>"
            ),
            "external diff environment leaked into child: {line}"
        );
    }
    let diff_args = log
        .lines()
        .find_map(|line| {
            let args = line.strip_prefix("args=")?;
            let (args, _) = args.split_once(" | ")?;
            args.split_once(" diff ")
                .map(|(_, tail)| format!("diff {tail}"))
        })
        .unwrap_or_else(|| panic!("fake git log missing diff call: {log}"));
    assert_eq!(
        diff_args,
        format!(
            "diff --no-ext-diff --no-textconv --no-color --no-renames --src-prefix=a/ --dst-prefix=b/ -U3 --diff-algorithm=myers {commit_a} {commit_b} -- a.c"
        )
    );
    for forbidden in [
        "-M",
        "-C",
        "--find-renames",
        "--no-index",
        "--output",
        "--no-mnemonic-prefix",
    ] {
        assert!(
            !diff_args.split_whitespace().any(|arg| arg == forbidden),
            "forbidden diff flag {forbidden} in {diff_args}"
        );
    }
    let lower_log = log.to_ascii_lowercase();
    assert!(
        !lower_log.contains(" fetch") && !lower_log.contains("git-remote-"),
        "pinned diff must not fetch or invoke a remote helper: {log}"
    );
    assert_eq!(tree_snapshot(&repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(&repo), before_repo);
    assert!(!repo.join(".git").join("index.lock").exists());

    // Effective diff.* config detection is bounded by the same timeout: a
    // hanging config query returns a typed timeout error instead of hanging.
    let _slow_guard = EnvGuard::set("FAKE_GIT_SLOW_MODE", "config");
    let config_started = Instant::now();
    let config_result = pinned_file_diff(
        &repo,
        &commit_a,
        &commit_b,
        "a.c",
        FileDiffOptions {
            max_output_bytes: 4096,
            max_lines: 100,
            timeout_ms: 500,
        },
    );
    let config_elapsed = config_started.elapsed();
    match config_result {
        Err(DiffError::History(HistoryError::GitCommand { operation, message })) => {
            assert_eq!(operation, "config --get-regexp ^diff\\.");
            assert!(
                message.contains("timed out"),
                "expected config query timeout message, got {message:?}"
            );
        }
        other => panic!("expected typed config timeout GitCommand error, got {other:?}"),
    }
    assert!(
        config_elapsed.as_secs() < 10,
        "config query timeout should return promptly rather than sleeping 15s: {config_elapsed:?}"
    );
    assert_eq!(tree_snapshot(&repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(&repo), before_repo);
}
