//! Process-boundary timeout test for pinned read-only blame (#77).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use xref_index::history::{
    pinned_file_blame, BlameError, BlameIncompleteReason, FileBlameOptions, HistoryError,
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

#[test]
fn pinned_blame_timeout_kills_child_and_returns_typed_incomplete_result() {
    let tmp = tempfile::tempdir().unwrap();
    let real_git = find_git_in_path();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    run_real_git(&real_git, &repo, &["init", "-q"]);
    run_real_git(
        &real_git,
        &repo,
        &["config", "user.email", "timeout@example.test"],
    );
    run_real_git(&real_git, &repo, &["config", "user.name", "Timeout"]);
    run_real_git(&real_git, &repo, &["config", "core.autocrlf", "false"]);
    run_real_git(&real_git, &repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join("a.c"), "one\ntwo\n").unwrap();
    run_real_git(&real_git, &repo, &["add", "a.c"]);
    run_real_git(&real_git, &repo, &["commit", "-q", "-m", "initial"]);
    let commit = run_real_git(&real_git, &repo, &["rev-parse", "HEAD"]);

    let fake_src = r#"
use std::fs::OpenOptions;
use std::io::Write;
use std::process::{exit, Command};
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Ok(log) = std::env::var("FAKE_GIT_LOG") {
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log) {
            let _ = writeln!(file, "{}", args.join(" "));
        }
    }
    if args.as_slice() == ["--version"] {
        println!("git version 2.53.0");
        return;
    }
    if args.iter().any(|arg| arg == "blame") {
        let commit = "a".repeat(40);
        let record = format!(
            "{commit} 1 1 1\nauthor A\nauthor-mail <a@b.c>\nfilename a.c\n\tone\n"
        );
        let mut stdout = std::io::stdout();
        stdout.write_all(record.as_bytes()).unwrap();
        stdout.flush().unwrap();
        std::thread::sleep(Duration::from_secs(5));
        exit(0);
    }
    if args.iter().any(|arg| arg.starts_with("^blame")) {
        if std::env::var("FAKE_GIT_SLOW_MODE").as_deref() == Ok("config") {
            std::thread::sleep(Duration::from_secs(5));
            exit(0);
        }
        // Simulate "no effective blame.* configuration" (git config exits 1)
        // without spawning a delegate child in the ordinary timeout phase.
        exit(1);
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
    let fake_src_path = tmp.path().join("fake_blame_git.rs");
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
    std::env::set_var("PATH", &fake_path);
    std::env::set_var("FAKE_GIT_REAL", &real_git);
    std::env::set_var("FAKE_GIT_LOG", &trace_log);

    let before_git = tree_snapshot(&repo.join(".git"));
    let before_repo = tree_snapshot(&repo);
    let started = Instant::now();
    let result = pinned_file_blame(
        &repo,
        &commit,
        "a.c",
        1,
        2,
        FileBlameOptions {
            max_lines: 10,
            max_output_bytes: 4096,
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
        vec![BlameIncompleteReason::TimeoutReached]
    );
    assert!(
        elapsed.as_secs() < 5,
        "timeout should kill git promptly rather than sleeping 5s: {elapsed:?}"
    );
    assert_eq!(
        result.lines.len(),
        1,
        "complete porcelain records before timeout remain parsed"
    );
    assert_eq!(result.lines[0].line_number, 1);
    assert_eq!(result.lines[0].commit, "a".repeat(40));
    assert_eq!(result.lines[0].source_path, "a.c");
    assert_eq!(result.lines[0].original_line, 1);
    assert!(result.output_bytes > 0);

    let log = fs::read_to_string(&trace_log).unwrap_or_default();
    let blame_args = log
        .lines()
        .find_map(|line| {
            line.split_once(" blame ")
                .map(|(_, tail)| format!("blame {tail}"))
        })
        .unwrap_or_else(|| panic!("fake git log missing blame call: {log}"));
    assert_eq!(
        blame_args,
        format!("blame --line-porcelain -L 1,2 {commit} -- a.c")
    );

    // Effective blame.* config detection itself is bounded by the same
    // timeout: a hanging config query must not hang or run unbounded.
    std::env::set_var("FAKE_GIT_SLOW_MODE", "config");
    let config_started = Instant::now();
    let config_result = pinned_file_blame(
        &repo,
        &commit,
        "a.c",
        1,
        2,
        FileBlameOptions {
            max_lines: 10,
            max_output_bytes: 4096,
            timeout_ms: 500,
        },
    );
    let config_elapsed = config_started.elapsed();
    std::env::remove_var("FAKE_GIT_SLOW_MODE");
    std::env::remove_var("FAKE_GIT_LOG");
    std::env::remove_var("FAKE_GIT_REAL");
    std::env::set_var("PATH", original_path);
    match config_result {
        Err(BlameError::History(HistoryError::GitCommand { operation, message })) => {
            assert!(
                operation.contains("config --get-regexp ^blame"),
                "unexpected config operation: {operation:?}"
            );
            assert!(
                message.contains("timed out"),
                "expected config timeout message, got {message:?}"
            );
        }
        other => panic!("expected bounded config timeout error, got {other:?}"),
    }
    assert!(
        config_elapsed.as_secs() < 5,
        "config query timeout should kill git promptly rather than sleeping 5s: {config_elapsed:?}"
    );

    assert_eq!(tree_snapshot(&repo.join(".git")), before_git);
    assert_eq!(tree_snapshot(&repo), before_repo);
}
