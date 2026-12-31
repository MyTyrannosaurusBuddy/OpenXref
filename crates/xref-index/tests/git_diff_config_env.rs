//! Single-process regression for effective diff configuration and external
//! diff/textconv environment isolation (#80).

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::Path;
use std::process::Command;

use xref_index::history::{
    pinned_file_diff, DiffError, FileDiff, FileDiffLineKind, FileDiffOptions, DIFF_CONTEXT_LINES,
};

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        // Keep fixture setup independent of the legacy GIT_CONFIG selector
        // that the test installs only around library calls.
        .env_remove("GIT_CONFIG")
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

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "diff-config@example.com"]);
    git(root, &["config", "user.name", "Diff Config"]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.safecrlf", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_all(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

struct EnvGuard {
    key: &'static str,
    original: Option<OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<OsStr>) -> Self {
        let original = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, original }
    }

    fn remove(key: &'static str) -> Self {
        let original = std::env::var_os(key);
        std::env::remove_var(key);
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

fn direct_git_diff(
    repo: &Path,
    old_commit: &str,
    new_commit: &str,
    path: &str,
    env_overrides: &[(&str, Option<&OsStr>)],
) -> std::process::Output {
    let mut command = Command::new("git");
    command
        .current_dir(repo)
        .env_remove("GIT_CONFIG")
        .env_remove("GIT_EXTERNAL_DIFF")
        .env_remove("GIT_DIFF_OPTS")
        .env("GIT_ATTR_SOURCE", new_commit)
        .env("GIT_ATTR_NOSYSTEM", "1");
    for (key, value) in env_overrides {
        match value {
            Some(value) => {
                command.env(key, value);
            }
            None => {
                command.env_remove(key);
            }
        }
    }
    command
        .args([
            "--no-optional-locks",
            "--literal-pathspecs",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-U3",
            "--diff-algorithm=myers",
            old_commit,
            new_commit,
            "--",
            path,
        ])
        .output()
        .unwrap()
}

fn assert_unsupported_configuration(result: Result<FileDiff, DiffError>, expected_key: &str) {
    match result {
        Err(DiffError::UnsupportedConfiguration { key, reason }) => {
            assert!(
                key.to_ascii_lowercase()
                    .contains(&expected_key.to_ascii_lowercase()),
                "expected key containing {expected_key:?}, got {key:?} ({reason})"
            );
            assert!(!reason.trim().is_empty(), "reason must be explicit");
        }
        other => panic!("expected UnsupportedConfiguration for {expected_key}, got {other:?}"),
    }
}

#[test]
fn effective_diff_config_is_rejected_while_textconv_and_external_env_are_overridden() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    let path = "a.c";
    write(&repo, ".gitattributes", "*.ct diff=custom\n");
    write(
        &repo,
        path,
        "line1\nline2 old\nline3\nline4\nline5\nline6\nline7\nline8\nline9\nline10\nline11 old\nline12\n",
    );
    write(&repo, "conv.ct", "one\n");
    let commit_a = commit_all(&repo, "A");
    write(
        &repo,
        path,
        "line1\nline2 new\nline3\nline4\nline5\nline6\nline7\nline8\nline9\nline10\nline11 new\nline12\n",
    );
    write(&repo, "conv.ct", "two\n");
    let commit_b = commit_all(&repo, "B");
    assert_ne!(commit_a, commit_b);

    // Deterministic global config (system config may still provide the default
    // Windows diff.astextplain.textconv entry, which must be tolerated because
    // --no-textconv disables all textconv drivers).
    let empty_global = tmp.path().join("empty-global.gitconfig");
    fs::write(&empty_global, "").unwrap();
    let empty_selector = tmp.path().join("empty-selector.gitconfig");
    fs::write(&empty_selector, "").unwrap();
    let _global_guard = EnvGuard::set("GIT_CONFIG_GLOBAL", &empty_global);
    let _external_diff_guard = EnvGuard::set(
        "GIT_EXTERNAL_DIFF",
        "definitely-not-a-real-external-diff-command",
    );
    let _diff_opts_guard = EnvGuard::set("GIT_DIFF_OPTS", "--unified=0");

    let baseline = pinned_file_diff(
        &repo,
        &commit_a,
        &commit_b,
        path,
        FileDiffOptions::default(),
    )
    .unwrap();
    assert!(baseline.complete);
    assert!(!baseline.truncated);
    assert_eq!(baseline.context_lines, DIFF_CONTEXT_LINES);
    assert!(baseline.hunks.len() >= 2);
    let context_count = baseline
        .hunks
        .iter()
        .flat_map(|hunk| hunk.lines.iter())
        .filter(|line| line.kind == FileDiffLineKind::Context)
        .count();
    assert!(
        context_count >= 6,
        "GIT_DIFF_OPTS=--unified=0 must not reduce the fixed -U3 context: {context_count}"
    );
    assert!(baseline
        .hunks
        .iter()
        .flat_map(|hunk| hunk.lines.iter())
        .any(|line| line.text == "line2 new"));
    assert!(baseline
        .hunks
        .iter()
        .flat_map(|hunk| hunk.lines.iter())
        .any(|line| line.text == "line2 old"));

    // External env vars must be removed, local diff.* config is rejected
    // fail-closed before any diff child is spawned.
    for (key, value) in [
        (
            "diff.external",
            "definitely-not-a-real-external-diff-command",
        ),
        ("diff.context", "0"),
        ("diff.mnemonicPrefix", "true"),
        ("diff.orderFile", "order.txt"),
        ("core.attributesFile", "external-attributes.txt"),
    ] {
        git(&repo, &["config", key, value]);
        let result = pinned_file_diff(
            &repo,
            &commit_a,
            &commit_b,
            path,
            FileDiffOptions::default(),
        );
        assert_unsupported_configuration(result, key);
        git(&repo, &["config", "--unset", key]);
    }
    let after_diff_config = pinned_file_diff(
        &repo,
        &commit_a,
        &commit_b,
        path,
        FileDiffOptions::default(),
    )
    .unwrap();
    assert_eq!(after_diff_config, baseline);

    // diff.<driver>.textconv is allowed only because the fixed --no-textconv
    // disables it. A missing textconv command would fail the direct git diff
    // below, proving the configured driver is effective and overridden.
    git(
        &repo,
        &[
            "config",
            "diff.custom.textconv",
            "definitely-not-a-real-textconv-command",
        ],
    );
    let direct_without_no_textconv = Command::new("git")
        .current_dir(&repo)
        .env_remove("GIT_CONFIG")
        .env_remove("GIT_EXTERNAL_DIFF")
        .env_remove("GIT_DIFF_OPTS")
        .args([
            "diff",
            "--no-ext-diff",
            commit_a.as_str(),
            commit_b.as_str(),
            "--",
            "conv.ct",
        ])
        .output()
        .unwrap();
    assert!(
        !direct_without_no_textconv.status.success(),
        "fixture textconv command should be effective without --no-textconv"
    );
    let textconv_overridden = pinned_file_diff(
        &repo,
        &commit_a,
        &commit_b,
        "conv.ct",
        FileDiffOptions::default(),
    )
    .unwrap();
    assert!(textconv_overridden.complete);
    assert!(!textconv_overridden.truncated);
    assert!(!textconv_overridden.same_blob);
    assert!(textconv_overridden
        .hunks
        .iter()
        .flat_map(|hunk| hunk.lines.iter())
        .any(|line| line.text == "one"));
    assert!(textconv_overridden
        .hunks
        .iter()
        .flat_map(|hunk| hunk.lines.iter())
        .any(|line| line.text == "two"));
    git(&repo, &["config", "--unset", "diff.custom.textconv"]);

    // core.autocrlf / core.eol values that can affect comparison are rejected
    // typed; restoring the safe value restores the baseline.
    for value in ["true", "input", "yes", "1"] {
        git(&repo, &["config", "core.autocrlf", value]);
        let result = pinned_file_diff(
            &repo,
            &commit_a,
            &commit_b,
            path,
            FileDiffOptions::default(),
        );
        assert_unsupported_configuration(result, "core.autocrlf");
    }
    git(&repo, &["config", "core.autocrlf", "false"]);
    // A valueless core.autocrlf key is implicit boolean true in Git; it must
    // not be mistaken for an empty safe value.
    let config_path = repo.join(".git").join("config");
    let original_config = fs::read(&config_path).unwrap();
    let mut raw_config = String::from_utf8(original_config.clone()).unwrap();
    raw_config.push_str("\n[core]\n\tautocrlf\n");
    fs::write(&config_path, raw_config).unwrap();
    let implicit_autocrlf = pinned_file_diff(
        &repo,
        &commit_a,
        &commit_b,
        path,
        FileDiffOptions::default(),
    );
    assert_unsupported_configuration(implicit_autocrlf, "core.autocrlf");
    fs::write(&config_path, original_config).unwrap();
    for value in ["", "lf", "crlf", "native"] {
        git(&repo, &["config", "core.eol", value]);
        let result = pinned_file_diff(
            &repo,
            &commit_a,
            &commit_b,
            path,
            FileDiffOptions::default(),
        );
        assert_unsupported_configuration(result, "core.eol");
    }
    git(&repo, &["config", "--unset", "core.eol"]);
    let after_core_config = pinned_file_diff(
        &repo,
        &commit_a,
        &commit_b,
        path,
        FileDiffOptions::default(),
    )
    .unwrap();
    assert_eq!(after_core_config, baseline);

    // A non-empty $GIT_DIR/info/attributes override can flip diff
    // classification even when the working tree is clean; reject it typed.
    let info_dir = repo.join(".git").join("info");
    fs::create_dir_all(&info_dir).unwrap();
    let info_attributes = info_dir.join("attributes");
    fs::write(&info_attributes, "*.c -diff\n").unwrap();
    let info_override = pinned_file_diff(
        &repo,
        &commit_a,
        &commit_b,
        path,
        FileDiffOptions::default(),
    );
    assert_unsupported_configuration(info_override, "info/attributes");
    fs::remove_file(&info_attributes).unwrap();
    let after_info_attributes = pinned_file_diff(
        &repo,
        &commit_a,
        &commit_b,
        path,
        FileDiffOptions::default(),
    )
    .unwrap();
    assert_eq!(after_info_attributes, baseline);

    // Default user attributes (XDG_CONFIG_HOME/git/attributes, or
    // HOME/.config/git/attributes) still override GIT_ATTR_SOURCE tree
    // attributes unless detected; reject them typed when non-empty.
    let xdg_config = tmp.path().join("xdg-config");
    fs::create_dir_all(xdg_config.join("git")).unwrap();
    let xdg_attributes = xdg_config.join("git").join("attributes");
    fs::write(&xdg_attributes, "*.c -diff\n").unwrap();
    let direct_xdg = Command::new("git")
        .current_dir(&repo)
        .env_remove("GIT_CONFIG")
        .env_remove("GIT_EXTERNAL_DIFF")
        .env_remove("GIT_DIFF_OPTS")
        .env("GIT_ATTR_SOURCE", &commit_b)
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("XDG_CONFIG_HOME", &xdg_config)
        .args([
            "--no-optional-locks",
            "--literal-pathspecs",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-U3",
            "--diff-algorithm=myers",
            commit_a.as_str(),
            commit_b.as_str(),
            "--",
            path,
        ])
        .output()
        .unwrap();
    assert!(
        direct_xdg.status.success()
            && String::from_utf8_lossy(&direct_xdg.stdout).contains("Binary files"),
        "default XDG user attributes should flip direct git diff to binary: {}",
        String::from_utf8_lossy(&direct_xdg.stdout)
    );
    {
        let _xdg_guard = EnvGuard::set("XDG_CONFIG_HOME", &xdg_config);
        let result = pinned_file_diff(
            &repo,
            &commit_a,
            &commit_b,
            path,
            FileDiffOptions::default(),
        );
        assert_unsupported_configuration(result, "GIT_ATTR_GLOBAL");
    }
    let after_xdg_restore = pinned_file_diff(
        &repo,
        &commit_a,
        &commit_b,
        path,
        FileDiffOptions::default(),
    )
    .unwrap();
    assert_eq!(after_xdg_restore, baseline);

    let home_dir = tmp.path().join("home-config");
    fs::create_dir_all(home_dir.join(".config").join("git")).unwrap();
    let home_attributes = home_dir.join(".config").join("git").join("attributes");
    fs::write(&home_attributes, "*.c -diff\n").unwrap();
    let direct_home = Command::new("git")
        .current_dir(&repo)
        .env_remove("GIT_CONFIG")
        .env_remove("GIT_EXTERNAL_DIFF")
        .env_remove("GIT_DIFF_OPTS")
        .env_remove("XDG_CONFIG_HOME")
        .env("GIT_ATTR_SOURCE", &commit_b)
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("HOME", &home_dir)
        .args([
            "--no-optional-locks",
            "--literal-pathspecs",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-U3",
            "--diff-algorithm=myers",
            commit_a.as_str(),
            commit_b.as_str(),
            "--",
            path,
        ])
        .output()
        .unwrap();
    assert!(
        direct_home.status.success()
            && String::from_utf8_lossy(&direct_home.stdout).contains("Binary files"),
        "default HOME user attributes should flip direct git diff to binary: {}",
        String::from_utf8_lossy(&direct_home.stdout)
    );
    {
        let _xdg_removed = EnvGuard::remove("XDG_CONFIG_HOME");
        let _home_guard = EnvGuard::set("HOME", &home_dir);
        let result = pinned_file_diff(
            &repo,
            &commit_a,
            &commit_b,
            path,
            FileDiffOptions::default(),
        );
        assert_unsupported_configuration(result, "GIT_ATTR_GLOBAL");
    }
    let after_home_restore = pinned_file_diff(
        &repo,
        &commit_a,
        &commit_b,
        path,
        FileDiffOptions::default(),
    )
    .unwrap();
    assert_eq!(after_home_restore, baseline);

    // Relative XDG_CONFIG_HOME / HOME must be resolved exactly as Git does
    // (relative to repo_root for the `-C repo_root` child), not relative to the
    // caller process CWD; both paths here are siblings of repo, addressed as
    // `../app-config-rel` and `../home-rel`.
    let rel_xdg_root = tmp.path().join("app-config-rel");
    fs::create_dir_all(rel_xdg_root.join("git")).unwrap();
    fs::write(rel_xdg_root.join("git").join("attributes"), "*.c -diff\n").unwrap();
    let direct_rel_xdg = direct_git_diff(
        &repo,
        &commit_a,
        &commit_b,
        path,
        &[("XDG_CONFIG_HOME", Some(OsStr::new("../app-config-rel")))],
    );
    assert!(
        direct_rel_xdg.status.success()
            && String::from_utf8_lossy(&direct_rel_xdg.stdout).contains("Binary files"),
        "relative XDG_CONFIG_HOME attributes should flip direct git diff to binary: {}",
        String::from_utf8_lossy(&direct_rel_xdg.stdout)
    );
    {
        let _rel_xdg_guard = EnvGuard::set("XDG_CONFIG_HOME", "../app-config-rel");
        let result = pinned_file_diff(
            &repo,
            &commit_a,
            &commit_b,
            path,
            FileDiffOptions::default(),
        );
        assert_unsupported_configuration(result, "GIT_ATTR_GLOBAL");
    }
    let after_rel_xdg_restore = pinned_file_diff(
        &repo,
        &commit_a,
        &commit_b,
        path,
        FileDiffOptions::default(),
    )
    .unwrap();
    assert_eq!(after_rel_xdg_restore, baseline);

    let rel_home_root = tmp.path().join("home-rel");
    fs::create_dir_all(rel_home_root.join(".config").join("git")).unwrap();
    fs::write(
        rel_home_root.join(".config").join("git").join("attributes"),
        "*.c -diff\n",
    )
    .unwrap();
    let direct_rel_home = direct_git_diff(
        &repo,
        &commit_a,
        &commit_b,
        path,
        &[
            ("XDG_CONFIG_HOME", None),
            ("HOME", Some(OsStr::new("../home-rel"))),
        ],
    );
    assert!(
        direct_rel_home.status.success()
            && String::from_utf8_lossy(&direct_rel_home.stdout).contains("Binary files"),
        "relative HOME attributes should flip direct git diff to binary: {}",
        String::from_utf8_lossy(&direct_rel_home.stdout)
    );
    {
        let _xdg_removed = EnvGuard::remove("XDG_CONFIG_HOME");
        let _rel_home_guard = EnvGuard::set("HOME", "../home-rel");
        let result = pinned_file_diff(
            &repo,
            &commit_a,
            &commit_b,
            path,
            FileDiffOptions::default(),
        );
        assert_unsupported_configuration(result, "GIT_ATTR_GLOBAL");
    }
    let after_rel_home_restore = pinned_file_diff(
        &repo,
        &commit_a,
        &commit_b,
        path,
        FileDiffOptions::default(),
    )
    .unwrap();
    assert_eq!(after_rel_home_restore, baseline);

    // Leading-space relative XDG paths are legal Git paths and must not be
    // trimmed into a different (non-existent) location.
    let space_xdg_dir = repo.join(" cfg").join("git");
    fs::create_dir_all(&space_xdg_dir).unwrap();
    fs::write(space_xdg_dir.join("attributes"), "*.c -diff\n").unwrap();
    for xdg in [" cfg", "./ cfg"] {
        let direct = direct_git_diff(
            &repo,
            &commit_a,
            &commit_b,
            path,
            &[("XDG_CONFIG_HOME", Some(OsStr::new(xdg)))],
        );
        assert!(
            direct.status.success()
                && String::from_utf8_lossy(&direct.stdout).contains("Binary files"),
            "XDG_CONFIG_HOME={xdg:?} attributes should flip direct git diff to binary: {}",
            String::from_utf8_lossy(&direct.stdout)
        );
        {
            let _space_xdg_guard = EnvGuard::set("XDG_CONFIG_HOME", xdg);
            let result = pinned_file_diff(
                &repo,
                &commit_a,
                &commit_b,
                path,
                FileDiffOptions::default(),
            );
            assert_unsupported_configuration(result, "GIT_ATTR_GLOBAL");
        }
        let after_space_xdg = pinned_file_diff(
            &repo,
            &commit_a,
            &commit_b,
            path,
            FileDiffOptions::default(),
        )
        .unwrap();
        assert_eq!(after_space_xdg, baseline);
    }

    // core.bigFileThreshold changes Git's binary classification by itself.
    git(&repo, &["config", "core.bigFileThreshold", "1"]);
    let direct_threshold = Command::new("git")
        .current_dir(&repo)
        .env_remove("GIT_CONFIG")
        .env_remove("GIT_EXTERNAL_DIFF")
        .env_remove("GIT_DIFF_OPTS")
        .env("GIT_ATTR_SOURCE", &commit_b)
        .env("GIT_ATTR_NOSYSTEM", "1")
        .args([
            "--no-optional-locks",
            "--literal-pathspecs",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-U3",
            "--diff-algorithm=myers",
            commit_a.as_str(),
            commit_b.as_str(),
            "--",
            path,
        ])
        .output()
        .unwrap();
    assert!(
        direct_threshold.status.success()
            && String::from_utf8_lossy(&direct_threshold.stdout).contains("Binary files"),
        "core.bigFileThreshold=1 should flip direct git diff to binary: {}",
        String::from_utf8_lossy(&direct_threshold.stdout)
    );
    let threshold_result = pinned_file_diff(
        &repo,
        &commit_a,
        &commit_b,
        path,
        FileDiffOptions::default(),
    );
    assert_unsupported_configuration(threshold_result, "core.bigFileThreshold");
    git(&repo, &["config", "--unset", "core.bigFileThreshold"]);
    let after_threshold_restore = pinned_file_diff(
        &repo,
        &commit_a,
        &commit_b,
        path,
        FileDiffOptions::default(),
    )
    .unwrap();
    assert_eq!(after_threshold_restore, baseline);

    // Effective global config injected through GIT_CONFIG_GLOBAL is seen and
    // rejected typed (diff.* and core.eol).
    let global_config = tmp.path().join("injected-global.gitconfig");
    fs::write(&global_config, "[diff]\n\tcontext = 0\n").unwrap();
    drop(_global_guard);
    let _global_guard = EnvGuard::set("GIT_CONFIG_GLOBAL", &global_config);
    let result = pinned_file_diff(
        &repo,
        &commit_a,
        &commit_b,
        path,
        FileDiffOptions::default(),
    );
    assert_unsupported_configuration(result, "diff.context");
    fs::write(&global_config, "[core]\n\teol = crlf\n").unwrap();
    let result = pinned_file_diff(
        &repo,
        &commit_a,
        &commit_b,
        path,
        FileDiffOptions::default(),
    );
    assert_unsupported_configuration(result, "core.eol");
    fs::write(&global_config, "").unwrap();

    // Legacy GIT_CONFIG only redirects `git config`; the shared command wrapper
    // removes it so config detection and git diff see the same local config.
    git(&repo, &["config", "diff.context", "0"]);
    {
        let _selector_guard = EnvGuard::set("GIT_CONFIG", &empty_selector);
        let result = pinned_file_diff(
            &repo,
            &commit_a,
            &commit_b,
            path,
            FileDiffOptions::default(),
        );
        assert_unsupported_configuration(result, "diff.context");
    }
    git(&repo, &["config", "--unset", "diff.context"]);
    let final_baseline = pinned_file_diff(
        &repo,
        &commit_a,
        &commit_b,
        path,
        FileDiffOptions::default(),
    )
    .unwrap();
    assert_eq!(final_baseline, baseline);
}
