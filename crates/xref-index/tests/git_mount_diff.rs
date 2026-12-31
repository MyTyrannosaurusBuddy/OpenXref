//! Real multi-mount fixed-snapshot same-path text-diff library tests (#290).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use rusqlite::{params, Connection};
use serde_json::{json, Value};
use xref_index::history::{
    pinned_file_diff, pinned_mount_file_diff_for_snapshots, AuthorizedMountRoot, FileDiffLineKind,
    FileDiffOptions, HistoryError, MountFileDiff, MountFileDiffError,
};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::Searcher;

const MOUNT_ONE: &str = "mount-one";
const MOUNT_TWO: &str = "mount-two";
const SAME_PATH: &str = "src/same.c";
const SPECIAL_PATH: &str = "src/中文 空格+a+%2B.c";
const CRLF_PATH: &str = "src/crlf 行.c";
const NO_NEWLINE_PATH: &str = "src/no_newline.c";
const UNCHANGED_PATH: &str = "src/unchanged.txt";
const BINARY_PATH: &str = "src/bin.dat";
const DELETED_PATH: &str = "src/deleted.c";
const ADDED_PATH: &str = "src/added.c";
const RENAMED_OLD_PATH: &str = "src/old_name.c";
const RENAMED_NEW_PATH: &str = "src/new_name.c";

static GIT_TEST_LOCK: Mutex<()> = Mutex::new(());

fn write_bytes(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn write(root: &Path, rel: &str, content: &str) {
    write_bytes(root, rel, content.as_bytes());
}

fn git_output(root: &Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed to start: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn git(root: &Path, args: &[&str]) -> String {
    String::from_utf8_lossy(&git_output(root, args))
        .trim()
        .to_string()
}

fn git_with_env(root: &Path, args: &[&str], env: &[(&str, &str)]) -> String {
    let mut command = Command::new("git");
    command.current_dir(root).args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed to start: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_repo(root: &Path, name: &str, email: &str, branch: &str) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", email]);
    git(root, &["config", "user.name", name]);
    git(root, &["config", "core.autocrlf", "false"]);
    git(root, &["config", "core.safecrlf", "false"]);
    git(root, &["config", "core.precomposeunicode", "false"]);
    git(root, &["config", "core.ignorecase", "false"]);
    git(root, &["config", "core.quotepath", "false"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    git(
        root,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
    );
}

fn commit_all(root: &Path, message: &str, timestamp: u64) -> String {
    git(root, &["add", "-A"]);
    let date = format!("{timestamp} +0000");
    git_with_env(
        root,
        &["commit", "-q", "-m", message],
        &[("GIT_AUTHOR_DATE", &date), ("GIT_COMMITTER_DATE", &date)],
    );
    git(root, &["rev-parse", "HEAD"])
}

fn manifest_for_generation(index: &Path, generation: &str) -> Value {
    serde_json::from_slice(
        &fs::read(
            index
                .join("generations")
                .join(generation)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap()
}

fn manifest_for(index: &Path) -> (String, Value) {
    let generation = fs::read_to_string(index.join("CURRENT"))
        .unwrap()
        .trim()
        .to_string();
    let manifest = manifest_for_generation(index, &generation);
    (generation, manifest)
}

fn open_with_mutated_manifest(
    root: &Path,
    index: &Path,
    generation: &str,
    mutate: impl FnOnce(&mut Value),
) -> Searcher {
    let path = index
        .join("generations")
        .join(generation)
        .join("manifest.json");
    let original = fs::read(&path).unwrap();
    let mut manifest: Value = serde_json::from_slice(&original).unwrap();
    mutate(&mut manifest);
    fs::write(&path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
    let searcher = Searcher::open_generation(root, index, generation).unwrap();
    fs::write(&path, original).unwrap();
    searcher
}

fn oracle_diff(repo: &Path, old_commit: &str, new_commit: &str, path: &str) -> Vec<u8> {
    git_output(
        repo,
        &[
            "-c",
            "core.quotepath=false",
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
        ],
    )
}

fn git_blob(root: &Path, commit: &str, path: &str) -> Vec<u8> {
    git_output(root, &["show", &format!("{commit}:{path}")])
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

fn builtin_commands(trace: &str) -> Vec<String> {
    trace
        .lines()
        .filter_map(|line| line.split("trace: built-in: git ").nth(1))
        .filter_map(|rest| {
            let mut tokens = rest.split_whitespace();
            loop {
                match tokens.next()? {
                    "--no-optional-locks" | "--literal-pathspecs" => continue,
                    "-C" => {
                        tokens.next()?;
                    }
                    command => return Some(command.to_string()),
                }
            }
        })
        .collect()
}

fn command_count(trace_path: &Path, command: &str) -> usize {
    let trace = fs::read_to_string(trace_path).unwrap_or_default();
    builtin_commands(&trace)
        .iter()
        .filter(|token| token.as_str() == command)
        .count()
}

fn assert_read_only_trace(trace: &str) {
    let commands = builtin_commands(trace);
    for forbidden in [
        "status",
        "checkout",
        "switch",
        "fetch",
        "pull",
        "push",
        "reset",
        "clean",
        "repack",
        "pack-objects",
        "worktree",
        "stash",
        "gc",
        "commit",
        "add",
        "merge",
        "branch",
        "tag",
    ] {
        let count = commands
            .iter()
            .filter(|command| command.as_str() == forbidden)
            .count();
        assert_eq!(
            count, 0,
            "mount file diff must not run `git {forbidden}`:\n{trace}"
        );
    }
    assert!(!trace.to_ascii_lowercase().contains("git-remote-"));
    assert!(!trace.contains("rev-parse HEAD"));
    assert!(!trace.contains("rev-parse --verify HEAD"));
    assert!(
        commands.iter().any(|command| command == "diff"),
        "positive trace must include read-only diff: {trace}"
    );
    assert!(commands.iter().any(|command| command == "cat-file"));
    assert!(commands.iter().any(|command| command == "ls-tree"));
}

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    index: PathBuf,
    mount_one: PathBuf,
    mount_two: PathBuf,
    alternate_same_oid: PathBuf,
    commit_one_a: String,
    commit_one_b: String,
    commit_two_a: String,
    commit_two_b: String,
    gen_a: String,
    gen_b: String,
}

impl Fixture {
    fn authorized(&self) -> Vec<AuthorizedMountRoot> {
        vec![
            AuthorizedMountRoot {
                mount: MOUNT_ONE.to_string(),
                repo_root: self.mount_one.clone(),
            },
            AuthorizedMountRoot {
                mount: MOUNT_TWO.to_string(),
                repo_root: self.mount_two.clone(),
            },
        ]
    }

    fn searcher_a(&self) -> Searcher {
        Searcher::open_generation(&self.root, &self.index, &self.gen_a).unwrap()
    }

    fn searcher_b(&self) -> Searcher {
        Searcher::open_generation(&self.root, &self.index, &self.gen_b).unwrap()
    }

    fn advance_live_c_and_dirty(&mut self) {
        write(
            &self.mount_one,
            SAME_PATH,
            "int shared(void) { return 1; }\nint alpha(void) { return 1001; }\nint beta(void) { return 100; }\nint gamma(void) { return 1000; }\n",
        );
        commit_all(&self.mount_one, "mount-one C", 1_700_000_302);
        write(
            &self.mount_two,
            SAME_PATH,
            "int shared(void) { return 2; }\nint alpha(void) { return 2001; }\nint beta(void) { return 200; }\nint gamma(void) { return 2000; }\n",
        );
        commit_all(&self.mount_two, "mount-two C", 1_700_000_303);
        write(&self.mount_one, SAME_PATH, "dirty live mount-one C\n");
        write(&self.mount_two, SAME_PATH, "dirty live mount-two C\n");
        write(&self.mount_one, "untracked-live-one.c", "untracked\n");
        write(&self.mount_two, "untracked-live-two.c", "untracked\n");
    }

    fn advance_live_dirty_c_and_build(&mut self) -> String {
        self.advance_live_c_and_dirty();
        build_index(&IndexOptions::new(&self.root, &self.index)).unwrap();
        let (generation, _) = manifest_for(&self.index);
        assert_ne!(generation, self.gen_a);
        assert_ne!(generation, self.gen_b);
        generation
    }
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
    let index = tmp.path().join("index");
    fs::create_dir_all(&root).unwrap();
    write(
        &root,
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="mount-one" revision="declared/one"/>
             <project name="shared/project" path="mount-two" revision="declared/two"/>
             <project name="vendor/project" path="vendor/non-git"/>
           </manifest>"#,
    );

    let mount_one = root.join(MOUNT_ONE);
    init_repo(&mount_one, "Mount One", "one@example.test", "actual-one");
    write(
        &mount_one,
        SAME_PATH,
        "int shared(void) { return 1; }\nint alpha(void) { return 10; }\nint beta(void) { return 100; }\n",
    );
    write(
        &mount_one,
        SPECIAL_PATH,
        "int unicode(void) { return 1; }\nint 中文函数(void) { return 2; }\n",
    );
    write_bytes(
        &mount_one,
        CRLF_PATH,
        b"int crlf_one(void) { return 1; }\r\nint crlf_two(void) { return 2; }\r\nint crlf_three(void) { return 3; }\r\n",
    );
    write(&mount_one, NO_NEWLINE_PATH, "line one\nline two");
    write(&mount_one, UNCHANGED_PATH, "same\n");
    write_bytes(&mount_one, BINARY_PATH, b"abc\0def");
    write(
        &mount_one,
        DELETED_PATH,
        "int deleted(void) { return 0; }\n",
    );
    write(
        &mount_one,
        RENAMED_OLD_PATH,
        "int old_name(void) { return 0; }\n",
    );
    let commit_one_a = commit_all(&mount_one, "mount-one A", 1_700_000_300);

    let mount_two = root.join(MOUNT_TWO);
    init_repo(&mount_two, "Mount Two", "two@example.test", "actual-two");
    write(
        &mount_two,
        SAME_PATH,
        "int shared(void) { return 2; }\nint alpha(void) { return 20; }\nint beta(void) { return 200; }\n",
    );
    write(
        &mount_two,
        SPECIAL_PATH,
        "int unicode(void) { return 9; }\nint 中文函数(void) { return 8; }\n",
    );
    write_bytes(
        &mount_two,
        CRLF_PATH,
        b"int crlf_one(void) { return 9; }\r\nint crlf_two(void) { return 8; }\r\nint crlf_three(void) { return 7; }\r\n",
    );
    write(&mount_two, NO_NEWLINE_PATH, "line one\nline two");
    write(&mount_two, UNCHANGED_PATH, "same\n");
    write_bytes(&mount_two, BINARY_PATH, b"abc\0def");
    let commit_two_a = commit_all(&mount_two, "mount-two A", 1_700_000_330);
    write(
        &root,
        "vendor/non-git/src/vendor.c",
        "int vendor(void) { return 0; }\n",
    );
    write(&root, "loose.c", "int loose(void) { return 0; }\n");

    build_index(&IndexOptions::new(&root, &index)).unwrap();
    let (gen_a, manifest_a) = manifest_for(&index);
    assert_eq!(
        manifest_a["workspace_repositories"]["repositories"][0]["source_revision"]["commit"],
        commit_one_a.as_str()
    );
    assert_eq!(
        manifest_a["workspace_repositories"]["repositories"][1]["source_revision"]["commit"],
        commit_two_a.as_str()
    );

    write(
        &mount_one,
        SAME_PATH,
        "int shared(void) { return 1; }\nint alpha(void) { return 11; }\nint beta(void) { return 100; }\nint gamma(void) { return 1000; }\n",
    );
    write(
        &mount_one,
        SPECIAL_PATH,
        "int unicode(void) { return 1; }\nint 中文函数(void) { return 22; }\nint third(void) { return 3; }\n",
    );
    write_bytes(
        &mount_one,
        CRLF_PATH,
        b"int crlf_one(void) { return 1; }\r\nint crlf_two(void) { return 22; }\r\nint crlf_three(void) { return 3; }\r\n",
    );
    write(&mount_one, NO_NEWLINE_PATH, "line one\nline two changed");
    write_bytes(&mount_one, BINARY_PATH, b"abc\0def");
    fs::remove_file(mount_one.join(DELETED_PATH)).unwrap();
    fs::remove_file(mount_one.join(RENAMED_OLD_PATH)).unwrap();
    write(&mount_one, ADDED_PATH, "int added(void) { return 1; }\n");
    write(
        &mount_one,
        RENAMED_NEW_PATH,
        "int old_name(void) { return 0; }\n",
    );
    let commit_one_b = commit_all(&mount_one, "mount-one B", 1_700_000_301);

    write(
        &mount_two,
        SAME_PATH,
        "int shared(void) { return 2; }\nint alpha(void) { return 21; }\nint beta(void) { return 200; }\nint gamma(void) { return 2000; }\n",
    );
    write(
        &mount_two,
        SPECIAL_PATH,
        "int unicode(void) { return 9; }\nint 中文函数(void) { return 88; }\nint third(void) { return 7; }\n",
    );
    write_bytes(
        &mount_two,
        CRLF_PATH,
        b"int crlf_one(void) { return 9; }\r\nint crlf_two(void) { return 88; }\r\nint crlf_three(void) { return 7; }\r\n",
    );
    write(
        &mount_two,
        NO_NEWLINE_PATH,
        "line one\nline two changed two",
    );
    let commit_two_b = commit_all(&mount_two, "mount-two B", 1_700_000_331);

    build_index(&IndexOptions::new(&root, &index)).unwrap();
    let (gen_b, manifest_b) = manifest_for(&index);
    assert_ne!(gen_b, gen_a);
    assert_eq!(
        manifest_b["workspace_repositories"]["repositories"][0]["source_revision"]["commit"],
        commit_one_b.as_str()
    );
    assert_eq!(
        manifest_b["workspace_repositories"]["repositories"][1]["source_revision"]["commit"],
        commit_two_b.as_str()
    );

    let alternate_same_oid = tmp.path().join("alternate same oid 空格");
    let clone = |args: &[&str]| git(tmp.path(), args);
    let mount_one_arg = mount_one.to_string_lossy().into_owned();
    let alternate_arg = alternate_same_oid.to_string_lossy().into_owned();
    clone(&["clone", "-q", &mount_one_arg, &alternate_arg]);
    git(
        &alternate_same_oid,
        &["checkout", "-q", "--detach", &commit_one_a],
    );
    assert_eq!(
        git(&alternate_same_oid, &["rev-parse", "HEAD"]),
        commit_one_a
    );

    Fixture {
        _tmp: tmp,
        root,
        index,
        mount_one,
        mount_two,
        alternate_same_oid,
        commit_one_a,
        commit_one_b,
        commit_two_a,
        commit_two_b,
        gen_a,
        gen_b,
    }
}

fn run_diff(
    searcher_a: &Searcher,
    pin_a: &str,
    searcher_b: &Searcher,
    pin_b: &str,
    workspace_path: &str,
    authorized: &[AuthorizedMountRoot],
    options: FileDiffOptions,
) -> Result<MountFileDiff, MountFileDiffError> {
    pinned_mount_file_diff_for_snapshots(
        searcher_a,
        pin_a,
        searcher_b,
        pin_b,
        workspace_path,
        authorized,
        options,
    )
}

#[test]
fn mount_file_diff_matches_pinned_diff_and_raw_git_for_same_named_mounts() {
    let _guard = GIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut fx = fixture();
    let pin_a = fx.gen_a.clone();
    let pin_b = fx.gen_b.clone();
    let auth = fx.authorized();
    let options = FileDiffOptions::default();
    let searcher_a = fx.searcher_a();
    let searcher_b = fx.searcher_b();

    let workspace_one = format!("{MOUNT_ONE}/{SAME_PATH}");
    let workspace_two = format!("{MOUNT_TWO}/{SAME_PATH}");
    let one = run_diff(
        &searcher_a,
        &pin_a,
        &searcher_b,
        &pin_b,
        &workspace_one,
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(one.old_snapshot.snapshot_id, pin_a);
    assert_eq!(one.new_snapshot.snapshot_id, pin_b);
    assert_eq!(one.mount, MOUNT_ONE);
    assert_eq!(one.project_name, "shared/project");
    assert_eq!(one.old_recorded_commit, fx.commit_one_a);
    assert_eq!(one.new_recorded_commit, fx.commit_one_b);
    assert_eq!(one.workspace_path, workspace_one);
    assert_eq!(one.repo_relative_path, SAME_PATH);
    assert_eq!(one.diff.path, SAME_PATH);
    let expected_one = pinned_file_diff(
        &fx.mount_one,
        &fx.commit_one_a,
        &fx.commit_one_b,
        SAME_PATH,
        options,
    )
    .unwrap();
    assert_eq!(one.diff, expected_one);
    assert_eq!(
        one.diff.old_blob,
        git(
            &fx.mount_one,
            &["rev-parse", &format!("{}:{SAME_PATH}", fx.commit_one_a)]
        )
    );
    assert_eq!(
        one.diff.new_blob,
        git(
            &fx.mount_one,
            &["rev-parse", &format!("{}:{SAME_PATH}", fx.commit_one_b)]
        )
    );
    let raw_one = oracle_diff(&fx.mount_one, &fx.commit_one_a, &fx.commit_one_b, SAME_PATH);
    assert_eq!(one.diff.output_bytes, raw_one.len());
    assert!(one.diff.complete);
    assert!(!one.diff.truncated);
    assert!(!one.diff.shallow);
    assert!(!one.diff.hunks.is_empty());
    let raw_text = String::from_utf8(raw_one).unwrap();
    assert!(raw_text.contains("-int alpha(void) { return 10; }"));
    assert!(raw_text.contains("+int alpha(void) { return 11; }"));
    assert!(raw_text.contains("+int gamma(void) { return 1000; }"));

    let two = run_diff(
        &searcher_a,
        &pin_a,
        &searcher_b,
        &pin_b,
        &workspace_two,
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(two.mount, MOUNT_TWO);
    assert_eq!(two.project_name, "shared/project");
    assert_eq!(two.old_recorded_commit, fx.commit_two_a);
    assert_eq!(two.new_recorded_commit, fx.commit_two_b);
    assert_eq!(two.diff.old_commit, fx.commit_two_a);
    assert_eq!(two.diff.new_commit, fx.commit_two_b);
    let expected_two = pinned_file_diff(
        &fx.mount_two,
        &fx.commit_two_a,
        &fx.commit_two_b,
        SAME_PATH,
        options,
    )
    .unwrap();
    assert_eq!(two.diff, expected_two);
    assert_ne!(one.diff.hunks, two.diff.hunks);
    assert_ne!(one.diff.old_blob, two.diff.old_blob);
    assert_ne!(one.diff.new_blob, two.diff.new_blob);

    // Unicode/space/%2B path and CRLF preserve raw literal Git diff semantics.
    let special_one = run_diff(
        &searcher_a,
        &pin_a,
        &searcher_b,
        &pin_b,
        &format!("{MOUNT_ONE}/{SPECIAL_PATH}"),
        &auth,
        options,
    )
    .unwrap();
    let expected_special = pinned_file_diff(
        &fx.mount_one,
        &fx.commit_one_a,
        &fx.commit_one_b,
        SPECIAL_PATH,
        options,
    )
    .unwrap();
    assert_eq!(special_one.diff, expected_special);
    assert_eq!(
        special_one.diff.output_bytes,
        oracle_diff(
            &fx.mount_one,
            &fx.commit_one_a,
            &fx.commit_one_b,
            SPECIAL_PATH
        )
        .len()
    );
    assert!(!special_one.diff.hunks.is_empty());

    let crlf = run_diff(
        &searcher_a,
        &pin_a,
        &searcher_b,
        &pin_b,
        &format!("{MOUNT_ONE}/{CRLF_PATH}"),
        &auth,
        options,
    )
    .unwrap();
    let expected_crlf = pinned_file_diff(
        &fx.mount_one,
        &fx.commit_one_a,
        &fx.commit_one_b,
        CRLF_PATH,
        options,
    )
    .unwrap();
    assert_eq!(crlf.diff, expected_crlf);
    assert_eq!(
        crlf.diff.output_bytes,
        oracle_diff(&fx.mount_one, &fx.commit_one_a, &fx.commit_one_b, CRLF_PATH).len()
    );
    assert!(crlf.diff.hunks.iter().any(|hunk| {
        hunk.lines
            .iter()
            .any(|line| line.text.contains("int crlf_two(void) { return 22; }"))
    }));

    // No final LF keeps raw no-newline markers and line mapping.
    let no_newline = run_diff(
        &searcher_a,
        &pin_a,
        &searcher_b,
        &pin_b,
        &format!("{MOUNT_ONE}/{NO_NEWLINE_PATH}"),
        &auth,
        options,
    )
    .unwrap();
    let expected_no_newline = pinned_file_diff(
        &fx.mount_one,
        &fx.commit_one_a,
        &fx.commit_one_b,
        NO_NEWLINE_PATH,
        options,
    )
    .unwrap();
    assert_eq!(no_newline.diff, expected_no_newline);
    assert!(no_newline
        .diff
        .hunks
        .iter()
        .flat_map(|hunk| hunk.lines.iter())
        .any(|line| line.kind == FileDiffLineKind::NoNewline));
    let raw_no_newline = String::from_utf8(oracle_diff(
        &fx.mount_one,
        &fx.commit_one_a,
        &fx.commit_one_b,
        NO_NEWLINE_PATH,
    ))
    .unwrap();
    assert!(raw_no_newline.contains("No newline at end of file"));

    // Unchanged same blob is a complete zero diff, not an error or fake hunk.
    let unchanged = run_diff(
        &searcher_a,
        &pin_a,
        &searcher_b,
        &pin_b,
        &format!("{MOUNT_ONE}/{UNCHANGED_PATH}"),
        &auth,
        options,
    )
    .unwrap();
    assert!(unchanged.diff.same_blob);
    assert!(unchanged.diff.hunks.is_empty());
    assert!(unchanged.diff.complete);
    assert!(!unchanged.diff.truncated);
    assert_eq!(unchanged.diff.old_blob, unchanged.diff.new_blob);

    // Binary files are not captured regular UTF-8 snapshot files; the mount
    // provenance gate fails closed typed instead of fabricating text evidence.
    let binary = run_diff(
        &searcher_a,
        &pin_a,
        &searcher_b,
        &pin_b,
        &format!("{MOUNT_ONE}/{BINARY_PATH}"),
        &auth,
        options,
    )
    .unwrap_err();
    assert!(matches!(binary, MountFileDiffError::UncapturedFile { .. }));

    // Added/deleted/renamed paths are not followed or fabricated as empty; the
    // uncaptured side fails closed instead of guessing a rename.
    for (label, path) in [
        ("added", format!("{MOUNT_ONE}/{ADDED_PATH}")),
        ("deleted", format!("{MOUNT_ONE}/{DELETED_PATH}")),
        ("renamed old", format!("{MOUNT_ONE}/{RENAMED_OLD_PATH}")),
        ("renamed new", format!("{MOUNT_ONE}/{RENAMED_NEW_PATH}")),
    ] {
        let error = run_diff(
            &searcher_a,
            &pin_a,
            &searcher_b,
            &pin_b,
            &path,
            &auth,
            options,
        )
        .unwrap_err();
        assert!(
            matches!(error, MountFileDiffError::UncapturedFile { .. }),
            "{label}: {error:?}"
        );
    }

    // C commits and dirty live working-tree files are never visible through
    // the old A/B loaded immutable snapshots.
    fx.advance_live_c_and_dirty();
    let after_c = run_diff(
        &searcher_a,
        &pin_a,
        &searcher_b,
        &pin_b,
        &workspace_one,
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(after_c, one);
    assert_eq!(after_c.old_recorded_commit, fx.commit_one_a);
    assert_eq!(after_c.new_recorded_commit, fx.commit_one_b);
    assert!(!after_c.diff.hunks.is_empty());
    let old_blob = git_blob(&fx.mount_one, &fx.commit_one_a, SAME_PATH);
    let new_blob = git_blob(&fx.mount_one, &fx.commit_one_b, SAME_PATH);
    assert_eq!(String::from_utf8_lossy(&old_blob), "int shared(void) { return 1; }\nint alpha(void) { return 10; }\nint beta(void) { return 100; }\n");
    assert_eq!(String::from_utf8_lossy(&new_blob), "int shared(void) { return 1; }\nint alpha(void) { return 11; }\nint beta(void) { return 100; }\nint gamma(void) { return 1000; }\n");
    assert!(!String::from_utf8_lossy(&old_blob).contains("1001"));
    assert!(!String::from_utf8_lossy(&new_blob).contains("1001"));
    assert!(!String::from_utf8_lossy(&new_blob).contains("dirty live"));
}

#[test]
fn mount_file_diff_rejections_fail_closed_before_git() {
    let _guard = GIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut fx = fixture();
    let pin_a = fx.gen_a.clone();
    let pin_b = fx.gen_b.clone();
    let auth = fx.authorized();
    let options = FileDiffOptions::default();
    let searcher_a = fx.searcher_a();
    let searcher_b = fx.searcher_b();
    let gen_c = fx.advance_live_dirty_c_and_build();
    let searcher_c = Searcher::open_generation(&fx.root, &fx.index, &gen_c).unwrap();

    let legacy = open_with_mutated_manifest(&fx.root, &fx.index, &pin_a, |manifest| {
        manifest
            .as_object_mut()
            .unwrap()
            .remove("workspace_repositories");
    });
    let nested = open_with_mutated_manifest(&fx.root, &fx.index, &pin_a, |manifest| {
        let mut nested = manifest["workspace_repositories"]["repositories"][0].clone();
        nested["mount"] = json!("mount-one/nested");
        manifest["workspace_repositories"]["repositories"]
            .as_array_mut()
            .unwrap()
            .push(nested);
    });
    let malformed = open_with_mutated_manifest(&fx.root, &fx.index, &pin_a, |manifest| {
        manifest["workspace_repositories"]["repositories"][0]["source_revision"]["capture"]
            .as_object_mut()
            .unwrap()
            .remove("source_fingerprint");
    });
    let unknown_provenance = open_with_mutated_manifest(&fx.root, &fx.index, &pin_a, |manifest| {
        manifest["workspace_repositories"]["repositories"][0]["source_revision"] = json!({
            "schema_version": 1,
            "kind": "unknown",
            "status": "unknown",
            "commit": null,
            "observed_head": null,
            "dirty": null,
            "reason": "synthetic unknown provenance",
        });
    });
    let absolute_name = fx.mount_one.to_string_lossy().into_owned();
    let absolute_project = open_with_mutated_manifest(&fx.root, &fx.index, &pin_a, |manifest| {
        manifest["workspace_repositories"]["repositories"][0]["name"] = json!(absolute_name);
    });
    let project_mismatch = open_with_mutated_manifest(&fx.root, &fx.index, &pin_b, |manifest| {
        manifest["workspace_repositories"]["repositories"][0]["name"] = json!("other/project");
    });

    let wrong_root = vec![AuthorizedMountRoot {
        mount: MOUNT_ONE.to_string(),
        repo_root: fx.mount_two.clone(),
    }];
    let alternate_root = vec![AuthorizedMountRoot {
        mount: MOUNT_ONE.to_string(),
        repo_root: fx.alternate_same_oid.clone(),
    }];
    let missing_root = vec![AuthorizedMountRoot {
        mount: MOUNT_ONE.to_string(),
        repo_root: fx._tmp.path().join("does-not-exist"),
    }];
    let duplicate_auth = vec![
        AuthorizedMountRoot {
            mount: MOUNT_ONE.to_string(),
            repo_root: fx.mount_one.clone(),
        },
        AuthorizedMountRoot {
            mount: MOUNT_ONE.to_string(),
            repo_root: fx.mount_one.clone(),
        },
    ];
    let unnormalized_auth = vec![AuthorizedMountRoot {
        mount: "./mount-one".to_string(),
        repo_root: fx.mount_one.clone(),
    }];
    let relative_auth = vec![AuthorizedMountRoot {
        mount: MOUNT_ONE.to_string(),
        repo_root: PathBuf::from("relative-root"),
    }];
    let missing_mount_one = vec![AuthorizedMountRoot {
        mount: MOUNT_TWO.to_string(),
        repo_root: fx.mount_two.clone(),
    }];
    let workspace_one = format!("{MOUNT_ONE}/{SAME_PATH}");

    let before_workspace = tree_snapshot(&fx.root);
    let before_one_git = tree_snapshot(&fx.mount_one.join(".git"));
    let before_two_git = tree_snapshot(&fx.mount_two.join(".git"));
    let before_index = tree_snapshot(&fx.index);
    let trace_path = fx._tmp.path().join("git-trace-rejections.log");
    let _trace_guard = EnvGuard::set("GIT_TRACE", &trace_path);

    // Invalid options fail before any preflight or Git child.
    for (options, needle) in [
        (
            FileDiffOptions {
                max_output_bytes: 0,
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
                timeout_ms: 0,
                ..Default::default()
            },
            "timeout",
        ),
    ] {
        let error = run_diff(
            &searcher_a,
            &pin_a,
            &searcher_b,
            &pin_b,
            &workspace_one,
            &auth,
            options,
        )
        .unwrap_err();
        assert!(matches!(error, MountFileDiffError::Diff(_)));
        assert!(
            error.to_string().contains(needle),
            "expected {needle} in {error}"
        );
    }

    assert!(matches!(
        run_diff(
            &searcher_a,
            "wrong-old-pin",
            &searcher_b,
            &pin_b,
            &workspace_one,
            &auth,
            options,
        ),
        Err(MountFileDiffError::SnapshotMismatch {
            side: "old",
            requested,
            loaded,
        }) if requested == "wrong-old-pin" && loaded == pin_a
    ));
    assert!(matches!(
        run_diff(
            &searcher_a,
            &pin_a,
            &searcher_b,
            "wrong-new-pin",
            &workspace_one,
            &auth,
            options,
        ),
        Err(MountFileDiffError::SnapshotMismatch {
            side: "new",
            requested,
            loaded,
        }) if requested == "wrong-new-pin" && loaded == pin_b
    ));
    // Swapped loaded snapshots/pins keep exact per-side direction rejection.
    assert!(matches!(
        run_diff(
            &searcher_b,
            &pin_a,
            &searcher_a,
            &pin_b,
            &workspace_one,
            &auth,
            options,
        ),
        Err(MountFileDiffError::SnapshotMismatch { side: "old", .. })
    ));

    for bad_path in [
        "/abs/src/same.c",
        "mount-one/../escape.c",
        "mount-one//src/same.c",
        "mount-one\\src\\same.c",
        "",
    ] {
        assert!(
            matches!(
                run_diff(
                    &searcher_a,
                    &pin_a,
                    &searcher_b,
                    &pin_b,
                    bad_path,
                    &auth,
                    options
                ),
                Err(MountFileDiffError::History(
                    HistoryError::InvalidPath { .. }
                ))
            ),
            "bad path {bad_path:?}"
        );
    }
    assert!(matches!(
        run_diff(
            &searcher_a,
            &pin_a,
            &searcher_b,
            &pin_b,
            "loose.c",
            &auth,
            options,
        ),
        Err(MountFileDiffError::MountNotFound { .. })
    ));
    for uncaptured in [
        format!("{MOUNT_ONE}/src/missing.c"),
        format!("{MOUNT_ONE}/{BINARY_PATH}"),
    ] {
        assert!(
            matches!(
                run_diff(
                    &searcher_a,
                    &pin_a,
                    &searcher_b,
                    &pin_b,
                    &uncaptured,
                    &auth,
                    options
                ),
                Err(MountFileDiffError::UncapturedFile { .. })
            ),
            "uncaptured {uncaptured:?}"
        );
    }
    assert!(matches!(
        run_diff(
            &searcher_a,
            &pin_a,
            &searcher_b,
            &pin_b,
            "vendor/non-git/src/vendor.c",
            &auth,
            options,
        ),
        Err(MountFileDiffError::MountProvenanceUnavailable {
            ref mount,
            ref kind,
            ref status,
            ..
        }) if mount == "vendor/non-git" && kind == "directory" && status == "unknown"
    ));
    assert!(matches!(
        run_diff(
            &searcher_a,
            &pin_a,
            &searcher_c,
            &gen_c,
            &workspace_one,
            &auth,
            options,
        ),
        Err(MountFileDiffError::MountProvenanceUnavailable {
            ref mount,
            ref kind,
            ref status,
            ..
        }) if mount == MOUNT_ONE && kind == "git" && status == "dirty"
    ));
    assert!(matches!(
        run_diff(
            &legacy,
            &pin_a,
            &searcher_b,
            &pin_b,
            &workspace_one,
            &auth,
            options,
        ),
        Err(MountFileDiffError::WorkspaceRepositoriesUnavailable { .. })
    ));
    assert!(matches!(
        run_diff(
            &malformed,
            &pin_a,
            &searcher_b,
            &pin_b,
            &workspace_one,
            &auth,
            options,
        ),
        Err(MountFileDiffError::InvalidWorkspaceRepositories { .. })
    ));
    assert!(matches!(
        run_diff(
            &nested,
            &pin_a,
            &searcher_b,
            &pin_b,
            &workspace_one,
            &auth,
            options,
        ),
        Err(MountFileDiffError::InvalidWorkspaceRepositories { .. })
    ));
    assert!(matches!(
        run_diff(
            &unknown_provenance,
            &pin_a,
            &searcher_b,
            &pin_b,
            &workspace_one,
            &auth,
            options,
        ),
        Err(MountFileDiffError::MountProvenanceUnavailable {
            ref mount,
            ref kind,
            ref status,
            ..
        }) if mount == MOUNT_ONE && kind == "unknown" && status == "unknown"
    ));
    assert!(matches!(
        run_diff(
            &absolute_project,
            &pin_a,
            &searcher_b,
            &pin_b,
            &workspace_one,
            &auth,
            options,
        ),
        Err(MountFileDiffError::MountProvenanceUnavailable { .. })
    ));
    assert!(matches!(
        run_diff(
            &searcher_a,
            &pin_a,
            &project_mismatch,
            &pin_b,
            &workspace_one,
            &auth,
            options,
        ),
        Err(MountFileDiffError::ProjectMismatch {
            ref old_project,
            ref new_project,
        }) if old_project == "shared/project" && new_project == "other/project"
    ));
    assert!(matches!(
        run_diff(
            &searcher_a,
            &pin_a,
            &searcher_b,
            &pin_b,
            &workspace_one,
            &missing_mount_one,
            options,
        ),
        Err(MountFileDiffError::MountNotAuthorized { .. })
    ));
    assert!(matches!(
        run_diff(
            &searcher_a,
            &pin_a,
            &searcher_b,
            &pin_b,
            &workspace_one,
            &wrong_root,
            options,
        ),
        Err(MountFileDiffError::MountRootMismatch { .. })
    ));
    assert!(matches!(
        run_diff(
            &searcher_a,
            &pin_a,
            &searcher_b,
            &pin_b,
            &workspace_one,
            &alternate_root,
            options,
        ),
        Err(MountFileDiffError::MountRootMismatch { .. })
    ));
    assert!(matches!(
        run_diff(
            &searcher_a,
            &pin_a,
            &searcher_b,
            &pin_b,
            &workspace_one,
            &missing_root,
            options,
        ),
        Err(MountFileDiffError::MountRootMismatch { .. })
    ));
    for bad_auth in [&duplicate_auth, &unnormalized_auth, &relative_auth] {
        assert!(matches!(
            run_diff(
                &searcher_a,
                &pin_a,
                &searcher_b,
                &pin_b,
                &workspace_one,
                bad_auth,
                options,
            ),
            Err(MountFileDiffError::InvalidMountAuthorization { .. })
        ));
    }

    let trace = fs::read_to_string(&trace_path).unwrap_or_default();
    assert!(
        trace.is_empty(),
        "identity/provenance/authorization rejects must spawn zero Git commands:\n{trace}"
    );
    assert_eq!(command_count(&trace_path, "diff"), 0);
    assert_eq!(tree_snapshot(&fx.root), before_workspace);
    assert_eq!(tree_snapshot(&fx.mount_one.join(".git")), before_one_git);
    assert_eq!(tree_snapshot(&fx.mount_two.join(".git")), before_two_git);
    assert_eq!(tree_snapshot(&fx.index), before_index);
}

#[test]
fn mount_file_diff_budget_partial_read_only_trace_and_fixed_blob_evidence() {
    let _guard = GIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut fx = fixture();
    let pin_a = fx.gen_a.clone();
    let pin_b = fx.gen_b.clone();
    let auth = fx.authorized();
    let searcher_a = fx.searcher_a();
    let searcher_b = fx.searcher_b();
    fx.advance_live_c_and_dirty();
    let workspace_one = format!("{MOUNT_ONE}/{SAME_PATH}");
    let before_workspace = tree_snapshot(&fx.root);
    let before_one_git = tree_snapshot(&fx.mount_one.join(".git"));
    let before_two_git = tree_snapshot(&fx.mount_two.join(".git"));
    let before_index = tree_snapshot(&fx.index);

    let trace_path = fx._tmp.path().join("git-trace-positive.log");
    let _trace_guard = EnvGuard::set("GIT_TRACE", &trace_path);
    let baseline = run_diff(
        &searcher_a,
        &pin_a,
        &searcher_b,
        &pin_b,
        &workspace_one,
        &auth,
        FileDiffOptions::default(),
    )
    .unwrap();
    assert!(baseline.diff.complete);
    let trace = fs::read_to_string(&trace_path).unwrap_or_default();
    assert_read_only_trace(&trace);
    assert!(trace.contains("ls-tree"));
    assert!(trace.contains("cat-file"));
    assert!(trace.contains("diff"));
    assert_eq!(tree_snapshot(&fx.root), before_workspace);
    assert_eq!(tree_snapshot(&fx.mount_one.join(".git")), before_one_git);
    assert_eq!(tree_snapshot(&fx.mount_two.join(".git")), before_two_git);
    assert_eq!(tree_snapshot(&fx.index), before_index);

    // Budget truncation is delegated unchanged and never claimed complete.
    for partial_options in [
        FileDiffOptions {
            max_lines: 1,
            ..Default::default()
        },
        FileDiffOptions {
            max_output_bytes: 1,
            ..Default::default()
        },
    ] {
        let partial = run_diff(
            &searcher_a,
            &pin_a,
            &searcher_b,
            &pin_b,
            &workspace_one,
            &auth,
            partial_options,
        )
        .unwrap();
        let expected = pinned_file_diff(
            &fx.mount_one,
            &fx.commit_one_a,
            &fx.commit_one_b,
            SAME_PATH,
            partial_options,
        )
        .unwrap();
        assert_eq!(partial.diff, expected);
        assert!(!partial.diff.complete || partial.diff.hunks.is_empty());
        if partial.diff.truncated {
            assert!(!partial.diff.complete);
            assert!(!partial.diff.incomplete_reasons.is_empty());
        }
    }

    // Fixed blob evidence: corrupt captured metadata hash in snapshot B; the
    // wrapper fails closed before spawning Git and never fabricates a diff.
    let db_path = fx
        .index
        .join("generations")
        .join(&fx.gen_b)
        .join("index.sqlite");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute(
        "UPDATE files SET hash=?1 WHERE path=?2",
        params!["0".repeat(64), workspace_one],
    )
    .unwrap();
    drop(conn);
    let tampered_b = Searcher::open_generation(&fx.root, &fx.index, &fx.gen_b).unwrap();
    let tamper_trace = fx._tmp.path().join("git-trace-captured-mismatch.log");
    let _tamper_guard = EnvGuard::set("GIT_TRACE", &tamper_trace);
    let error = run_diff(
        &searcher_a,
        &pin_a,
        &tampered_b,
        &pin_b,
        &workspace_one,
        &auth,
        FileDiffOptions::default(),
    )
    .unwrap_err();
    assert!(matches!(
        error,
        MountFileDiffError::CapturedBlobMismatch {
            side: "new",
            ref path,
            ..
        } if path == SAME_PATH
    ));
    let tamper_trace_text = fs::read_to_string(&tamper_trace).unwrap_or_default();
    assert!(
        tamper_trace_text.is_empty(),
        "captured hash mismatch must fail before Git:\n{tamper_trace_text}"
    );
}
