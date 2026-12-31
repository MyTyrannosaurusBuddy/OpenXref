//! Real process-boundary test for the offline Git history version gate (#68).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use xref_index::history::{
    pinned_file_blame, recent_file_history, BlameError, FileBlameOptions, FileHistoryOptions,
    HistoryError,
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

#[test]
fn git_version_boundary_rejects_2_44_and_accepts_2_45_at_the_process_boundary() {
    let tmp = tempfile::tempdir().unwrap();
    let real_git_path = find_git_in_path();

    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    run_real_git(&real_git_path, &repo, &["init", "-q"]);
    run_real_git(
        &real_git_path,
        &repo,
        &["config", "user.email", "version-boundary@example.test"],
    );
    run_real_git(
        &real_git_path,
        &repo,
        &["config", "user.name", "Version Boundary"],
    );
    run_real_git(&real_git_path, &repo, &["config", "core.autocrlf", "false"]);
    run_real_git(
        &real_git_path,
        &repo,
        &["config", "commit.gpgsign", "false"],
    );
    fs::write(
        repo.join("a.c"),
        "int version_boundary(void) { return 1; }\n",
    )
    .unwrap();
    run_real_git(&real_git_path, &repo, &["add", "a.c"]);
    run_real_git(
        &real_git_path,
        &repo,
        &["commit", "-q", "-m", "boundary commit"],
    );
    let commit = run_real_git(&real_git_path, &repo, &["rev-parse", "HEAD"]);

    let fake_src = r#"
use std::fs::OpenOptions;
use std::io::Write;
use std::process::{exit, Command};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Ok(log) = std::env::var("FAKE_GIT_LOG") {
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log) {
            let _ = writeln!(file, "{}", args.join(" "));
        }
    }
    if args.as_slice() == ["--version"] {
        if let Ok(version) = std::env::var("FAKE_GIT_VERSION") {
            println!("git version {version}");
            return;
        }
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
    let fake_src_path = tmp.path().join("fake_git.rs");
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
    let mut path_entries = vec![fake_dir.clone()];
    path_entries.extend(std::env::split_paths(&original_path));
    let fake_path = std::env::join_paths(path_entries).unwrap();
    let trace_log = tmp.path().join("fake-git.log");
    let _ = fs::remove_file(&trace_log);

    std::env::set_var("PATH", &fake_path);
    std::env::set_var("FAKE_GIT_REAL", &real_git_path);
    std::env::set_var("FAKE_GIT_LOG", &trace_log);

    std::env::set_var("FAKE_GIT_VERSION", "2.44.0");
    let rejected = recent_file_history(&repo, &commit, "a.c", FileHistoryOptions::default());
    match rejected {
        Err(HistoryError::UnsupportedGitVersion { found, minimum }) => {
            assert!(
                found.contains("2.44.0"),
                "unexpected found version: {found:?}"
            );
            assert_eq!(minimum, "2.45");
        }
        other => panic!("expected UnsupportedGitVersion for 2.44.0, got {other:?}"),
    }
    let rejected_log = fs::read_to_string(&trace_log).unwrap_or_default();
    assert_eq!(
        rejected_log.lines().collect::<Vec<_>>(),
        vec!["--version"],
        "version rejection must happen before any repository command"
    );
    let _ = fs::remove_file(&trace_log);
    let blame_rejected =
        pinned_file_blame(&repo, &commit, "a.c", 1, 1, FileBlameOptions::default());
    assert!(
        matches!(
            blame_rejected,
            Err(BlameError::History(
                HistoryError::UnsupportedGitVersion { .. }
            ))
        ),
        "blame must inherit the 2.45 version gate: {blame_rejected:?}"
    );
    let blame_rejected_log = fs::read_to_string(&trace_log).unwrap_or_default();
    assert_eq!(
        blame_rejected_log.lines().collect::<Vec<_>>(),
        vec!["--version"],
        "blame version rejection must happen before any repository command"
    );

    let _ = fs::remove_file(&trace_log);
    std::env::set_var("FAKE_GIT_VERSION", "2.45.0");
    let history = recent_file_history(&repo, &commit, "a.c", FileHistoryOptions::default())
        .unwrap_or_else(|error| panic!("expected supported git 2.45.0 history, got {error:?}"));
    assert!(history.complete);
    assert_eq!(history.entries.len(), 1);
    assert_eq!(history.entries[0].commit, commit);
    let accepted_log = fs::read_to_string(&trace_log).unwrap_or_default();
    assert!(
        accepted_log.lines().next() == Some("--version"),
        "2.45.0 should pass --version then proceed to repo commands: {accepted_log}"
    );
    let _ = fs::remove_file(&trace_log);
    let blame = pinned_file_blame(&repo, &commit, "a.c", 1, 1, FileBlameOptions::default())
        .unwrap_or_else(|error| panic!("expected supported git 2.45.0 blame, got {error:?}"));
    assert!(blame.complete);
    assert_eq!(blame.lines.len(), 1);
    assert_eq!(blame.lines[0].commit, commit);
    let blame_accepted_log = fs::read_to_string(&trace_log).unwrap_or_default();
    assert_eq!(blame_accepted_log.lines().next(), Some("--version"));
    assert!(
        blame_accepted_log.contains("blame --line-porcelain -L 1,1"),
        "blame should pass --version then invoke read-only blame: {blame_accepted_log}"
    );

    std::env::remove_var("FAKE_GIT_VERSION");
    std::env::remove_var("FAKE_GIT_LOG");
    std::env::remove_var("FAKE_GIT_REAL");
    std::env::set_var("PATH", original_path);
}
