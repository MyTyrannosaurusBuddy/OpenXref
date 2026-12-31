//! Real multi-mount fixed-snapshot line-blame library tests (#281).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use serde_json::{json, Value};
use xref_index::history::{
    pinned_file_blame, pinned_mount_file_blame_for_snapshot,
    recent_mount_file_history_for_snapshot, AuthorizedMountRoot, BlameError, BlameIncompleteReason,
    FileBlame, FileBlameLine, FileBlameOptions, FileHistoryOptions, HistoryError, MountFileBlame,
    MountFileBlameError, BLAME_SEMANTICS_NOTE,
};
use xref_index::pipeline::{build_index, IndexOptions};
use xref_index::search::Searcher;

const MOUNT_ONE: &str = "mount-one";
const MOUNT_TWO: &str = "mount-two";
const SAME_PATH: &str = "src/same.c";
const SPECIAL_PATH: &str = "src/中文 空格+a+%2B.c";
const CRLF_PATH: &str = "src/crlf 行.c";
const BINARY_PATH: &str = "src/bin.dat";
// GIT_TRACE is process-wide; serialize this integration binary's tests so the
// trace-isolation test cannot inherit concurrent queries from sibling tests.
static GIT_TEST_LOCK: Mutex<()> = Mutex::new(());

// Fixed deterministic fixture commits (fixed identity/date/branch/bytes,
// persisted core.autocrlf/core.precomposeunicode/core.ignorecase settings).
const ONE_A_SHA: &str = "76708214f84ad431ecd7163cd86d99aa8def2d50";
const ONE_B_SHA: &str = "8ffa169f5ae2aa4afd3bf03d93b729e1aec02f5f";
const ONE_C_SHA: &str = "23af5404f9833e4f4d73c34fa5343d63eafcaeba";
const TWO_A_SHA: &str = "6538f7e9cb4317adf5db0b200e6196b7418abe68";
const TWO_B_SHA: &str = "b216acf43e929e21e63b0bba66e503d43ef4bab7";
const TWO_C_SHA: &str = "c2d636cb3cba35e3a0140998500c72b756423784";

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

#[derive(Debug, Clone, PartialEq, Eq)]
struct OracleBlame {
    lines: Vec<FileBlameLine>,
}

fn oracle_blame(repo: &Path, commit: &str, path: &str, start: usize, end: usize) -> OracleBlame {
    let range = format!("{start},{end}");
    let output = Command::new("git")
        .current_dir(repo)
        .args([
            "-c",
            "core.quotePath=false",
            "blame",
            "--line-porcelain",
            "-L",
            &range,
            commit,
            "--",
            path,
        ])
        .output()
        .unwrap_or_else(|error| panic!("oracle git blame failed to start: {error}"));
    assert!(
        output.status.success(),
        "oracle git blame {commit} {start}..={end} -- {path:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut lines = Vec::new();
    let mut pending: Option<(String, usize, usize, Option<String>)> = None;
    for raw_line in output.stdout.split_inclusive(|byte| *byte == b'\n') {
        let without_newline = raw_line.strip_suffix(b"\n").unwrap_or(raw_line);
        let text = std::str::from_utf8(without_newline).unwrap();
        if text.starts_with('\t') {
            let (commit_id, original_line, line_number, filename) =
                pending.take().expect("content line must follow header");
            let source_path = filename.expect("filename metadata before content");
            lines.push(FileBlameLine {
                line_number,
                commit: commit_id,
                source_path,
                original_line,
            });
        } else if let Some(record) = pending.as_mut() {
            if let Some(filename) = text.strip_prefix("filename ") {
                record.3 = Some(filename.to_string());
            }
        } else if let Some(first) = text.split(' ').next() {
            if (first.len() == 40 || first.len() == 64)
                && first.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                let fields: Vec<&str> = text.split_whitespace().collect();
                assert!(fields.len() == 3 || fields.len() == 4, "{text:?}");
                pending = Some((
                    fields[0].to_ascii_lowercase(),
                    fields[1].parse().unwrap(),
                    fields[2].parse().unwrap(),
                    None,
                ));
            }
        }
    }
    assert!(pending.is_none());
    OracleBlame { lines }
}

#[allow(clippy::too_many_arguments)]
fn assert_blame_against_oracle(
    result: &FileBlame,
    oracle: &OracleBlame,
    commit: &str,
    repo_path: &str,
    start: usize,
    end: usize,
    options: FileBlameOptions,
    label: &str,
) {
    assert_eq!(result.recorded_commit, commit, "{label}");
    assert_eq!(result.path, repo_path, "{label}");
    assert_eq!(result.start_line, start, "{label}");
    assert_eq!(result.end_line, end, "{label}");
    assert_eq!(result.max_lines, options.max_lines, "{label}");
    assert_eq!(result.max_output_bytes, options.max_output_bytes, "{label}");
    assert_eq!(result.timeout_ms, options.timeout_ms, "{label}");
    assert_eq!(result.lines, oracle.lines, "{label}");
    assert!(result.complete, "{label}");
    assert!(!result.truncated, "{label}");
    assert!(!result.shallow, "{label}");
    assert!(result.incomplete_reasons.is_empty(), "{label}");
    assert!(!result.moves_copies_followed, "{label}");
    assert_eq!(result.attribution_note, BLAME_SEMANTICS_NOTE, "{label}");
    assert!(result.output_bytes > 0, "{label}");
    assert!(
        result
            .lines
            .iter()
            .all(|line| line.source_path == repo_path),
        "{label}: source path must stay repo-relative, not workspace-prefixed"
    );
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
            "mount blame must not run `git {forbidden}`:\n{trace}"
        );
    }
    assert!(!trace.to_ascii_lowercase().contains("git-remote-"));
    assert!(!trace.contains("rev-parse HEAD"));
    assert!(!trace.contains("rev-parse --verify HEAD"));
    assert!(
        commands.iter().any(|command| command == "blame"),
        "positive trace must include read-only blame: {trace}"
    );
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

    fn advance_live_dirty_c_and_build(&mut self) -> String {
        write(
            &self.mount_one,
            SAME_PATH,
            "int shared(void) { return 1; }\nint alpha(void) { return 1001; }\nint beta(void) { return 100; }\nint gamma(void) { return 1000; }\n",
        );
        let one_c = commit_all(&self.mount_one, "mount-one C", 1_700_000_102);
        write(
            &self.mount_two,
            SAME_PATH,
            "int shared(void) { return 2; }\nint alpha(void) { return 2001; }\nint beta(void) { return 200; }\nint gamma(void) { return 2000; }\n",
        );
        let two_c = commit_all(&self.mount_two, "mount-two C", 1_700_000_202);
        assert_eq!(one_c, ONE_C_SHA);
        assert_eq!(two_c, TWO_C_SHA);
        write(&self.mount_one, SAME_PATH, "dirty live mount-one\n");
        write(&self.mount_two, SAME_PATH, "dirty live mount-two\n");
        write(&self.mount_one, "untracked-live-one.c", "untracked\n");
        write(&self.mount_two, "untracked-live-two.c", "untracked\n");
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
    write_bytes(&mount_one, BINARY_PATH, b"abc\0def");
    let commit_one_a = commit_all(&mount_one, "mount-one A", 1_700_000_100);
    assert_eq!(commit_one_a, ONE_A_SHA);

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
    let commit_two_a = commit_all(&mount_two, "mount-two A", 1_700_000_200);
    assert_eq!(commit_two_a, TWO_A_SHA);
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
    let commit_one_b = commit_all(&mount_one, "mount-one B", 1_700_000_101);
    assert_eq!(commit_one_b, ONE_B_SHA);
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
    let commit_two_b = commit_all(&mount_two, "mount-two B", 1_700_000_201);
    assert_eq!(commit_two_b, TWO_B_SHA);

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

    // Same project/file/commit OID in a different authorized checkout root:
    // public temporary clone detached at mount-one A.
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
    assert_eq!(
        git(
            &alternate_same_oid,
            &["rev-parse", &format!("HEAD:{SAME_PATH}")],
        ),
        git(
            &mount_one,
            &["rev-parse", &format!("{commit_one_a}:{SAME_PATH}")],
        )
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

#[allow(clippy::too_many_arguments)]
fn check_mount_blame(
    searcher: &Searcher,
    pin: &str,
    mount: &str,
    workspace_path: &str,
    repo_relative_path: &str,
    recorded_commit: &str,
    start: usize,
    end: usize,
    options: FileBlameOptions,
    authorized: &[AuthorizedMountRoot],
    oracle_repo: &Path,
    label: &str,
) -> MountFileBlame {
    let result = pinned_mount_file_blame_for_snapshot(
        searcher,
        pin,
        workspace_path,
        start,
        end,
        authorized,
        options,
    )
    .unwrap_or_else(|error| panic!("{label}: {error:?}"));
    assert_eq!(result.snapshot.snapshot_id, pin, "{label}");
    assert_eq!(
        result.snapshot.source_root,
        searcher.source_root().unwrap(),
        "{label}"
    );
    assert_eq!(
        result.snapshot.source_revision,
        searcher.source_revision_metadata().cloned(),
        "{label}"
    );
    assert_eq!(
        result.snapshot.workspace_repositories,
        searcher.workspace_repositories_metadata().cloned().unwrap(),
        "{label}"
    );
    assert_eq!(result.mount, mount, "{label}");
    assert_eq!(result.project_name, "shared/project", "{label}");
    assert_eq!(result.recorded_commit, recorded_commit, "{label}");
    assert_eq!(result.workspace_path, workspace_path, "{label}");
    assert_eq!(result.repo_relative_path, repo_relative_path, "{label}");
    let oracle = oracle_blame(oracle_repo, recorded_commit, repo_relative_path, start, end);
    assert_blame_against_oracle(
        &result.blame,
        &oracle,
        recorded_commit,
        repo_relative_path,
        start,
        end,
        options,
        label,
    );
    result
}

fn mount_blame_error(
    searcher: &Searcher,
    pin: &str,
    workspace_path: &str,
    start: usize,
    end: usize,
    authorized: &[AuthorizedMountRoot],
    options: FileBlameOptions,
) -> MountFileBlameError {
    pinned_mount_file_blame_for_snapshot(
        searcher,
        pin,
        workspace_path,
        start,
        end,
        authorized,
        options,
    )
    .expect_err("expected typed mount blame error")
}

#[test]
fn mount_blame_matches_git_oracle_across_ab_pins_special_paths_and_live_mutation() {
    let _guard = GIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut fx = fixture();
    let pin_a = fx.gen_a.clone();
    let pin_b = fx.gen_b.clone();
    let auth = fx.authorized();
    let options = FileBlameOptions::default();
    let old_a = fx.searcher_a();
    let old_b = fx.searcher_b();
    let before_workspace = tree_snapshot(&fx.root);
    let before_one_git = tree_snapshot(&fx.mount_one.join(".git"));
    let before_two_git = tree_snapshot(&fx.mount_two.join(".git"));
    let before_index = tree_snapshot(&fx.index);

    let one_a = check_mount_blame(
        &old_a,
        &pin_a,
        MOUNT_ONE,
        &format!("{MOUNT_ONE}/{SAME_PATH}"),
        SAME_PATH,
        &fx.commit_one_a,
        1,
        3,
        options,
        &auth,
        &fx.mount_one,
        "mount-one A same",
    );
    assert_eq!(one_a.blame.lines.len(), 3);
    assert!(one_a
        .blame
        .lines
        .iter()
        .all(|line| line.commit == fx.commit_one_a));
    assert_eq!(
        one_a.blame.path, SAME_PATH,
        "blame.path is repo-relative, not workspace path"
    );

    let one_b = check_mount_blame(
        &old_b,
        &pin_b,
        MOUNT_ONE,
        &format!("{MOUNT_ONE}/{SAME_PATH}"),
        SAME_PATH,
        &fx.commit_one_b,
        1,
        4,
        options,
        &auth,
        &fx.mount_one,
        "mount-one B same",
    );
    assert_eq!(
        one_b
            .blame
            .lines
            .iter()
            .map(|line| line.commit.as_str())
            .collect::<Vec<_>>(),
        vec![
            fx.commit_one_a.as_str(),
            fx.commit_one_b.as_str(),
            fx.commit_one_a.as_str(),
            fx.commit_one_b.as_str(),
        ]
    );
    assert_ne!(one_a.blame.lines, one_b.blame.lines[..3]);

    let two_a = check_mount_blame(
        &old_a,
        &pin_a,
        MOUNT_TWO,
        &format!("{MOUNT_TWO}/{SAME_PATH}"),
        SAME_PATH,
        &fx.commit_two_a,
        1,
        3,
        options,
        &auth,
        &fx.mount_two,
        "mount-two A same",
    );
    assert_ne!(two_a.blame.lines, one_a.blame.lines);
    assert!(two_a
        .blame
        .lines
        .iter()
        .all(|line| line.commit == fx.commit_two_a));
    let two_b = check_mount_blame(
        &old_b,
        &pin_b,
        MOUNT_TWO,
        &format!("{MOUNT_TWO}/{SAME_PATH}"),
        SAME_PATH,
        &fx.commit_two_b,
        1,
        4,
        options,
        &auth,
        &fx.mount_two,
        "mount-two B same",
    );
    assert_eq!(two_b.blame.lines[1].commit, fx.commit_two_b);
    assert_eq!(two_b.blame.lines[2].commit, fx.commit_two_a);

    // Literal UTF-8 / spaces / + / %2B and CRLF bytes are pinned verbatim.
    for (mount, repo_path, searcher, pin, commit, oracle_repo, label) in [
        (
            MOUNT_ONE,
            SPECIAL_PATH,
            &old_a,
            &pin_a,
            &fx.commit_one_a,
            &fx.mount_one,
            "mount-one A special",
        ),
        (
            MOUNT_TWO,
            SPECIAL_PATH,
            &old_b,
            &pin_b,
            &fx.commit_two_b,
            &fx.mount_two,
            "mount-two B special",
        ),
        (
            MOUNT_ONE,
            CRLF_PATH,
            &old_b,
            &pin_b,
            &fx.commit_one_b,
            &fx.mount_one,
            "mount-one B crlf",
        ),
        (
            MOUNT_TWO,
            CRLF_PATH,
            &old_a,
            &pin_a,
            &fx.commit_two_a,
            &fx.mount_two,
            "mount-two A crlf",
        ),
    ] {
        let workspace_path = format!("{mount}/{repo_path}");
        let result = check_mount_blame(
            searcher,
            pin,
            mount,
            &workspace_path,
            repo_path,
            commit,
            1,
            2,
            options,
            &auth,
            oracle_repo,
            label,
        );
        assert_eq!(result.blame.lines.len(), 2, "{label}");
    }

    // Existing direct single-repo blame and mount-history positives remain
    // unchanged on the same fixed fixture.
    let direct =
        pinned_file_blame(&fx.mount_one, &fx.commit_one_b, SAME_PATH, 1, 4, options).unwrap();
    assert_eq!(direct, one_b.blame);
    let mot_one_b = check_mount_blame(
        &old_b,
        &pin_b,
        MOUNT_ONE,
        &format!("{MOUNT_ONE}/{SAME_PATH}"),
        SAME_PATH,
        &fx.commit_one_b,
        1,
        4,
        options,
        &auth,
        &fx.mount_one,
        "mount-one B repeat",
    );
    assert_eq!(direct, mot_one_b.blame);
    let history = recent_mount_file_history_for_snapshot(
        &old_a,
        &pin_a,
        &format!("{MOUNT_ONE}/{SAME_PATH}"),
        &auth,
        FileHistoryOptions::default(),
    )
    .unwrap();
    assert_eq!(history.snapshot.snapshot_id, pin_a);
    assert_eq!(history.mount, MOUNT_ONE);
    assert_eq!(history.project_name, "shared/project");
    assert_eq!(history.recorded_commit, fx.commit_one_a);
    assert_eq!(history.workspace_path, format!("{MOUNT_ONE}/{SAME_PATH}"));
    assert_eq!(history.repo_relative_path, SAME_PATH);

    // Read-only: source worktrees, Git metadata and immutable index are
    // byte-identical after all queries above.
    assert_eq!(tree_snapshot(&fx.root), before_workspace);
    assert_eq!(tree_snapshot(&fx.mount_one.join(".git")), before_one_git);
    assert_eq!(tree_snapshot(&fx.mount_two.join(".git")), before_two_git);
    assert_eq!(tree_snapshot(&fx.index), before_index);
    assert!(!fx.mount_one.join(".git").join("index.lock").exists());
    assert!(!fx.mount_two.join(".git").join("index.lock").exists());

    // Advance live HEAD to C, leave worktrees dirty and publish C; fixed A/B
    // snapshots and old handles must not drift.
    let gen_c = fx.advance_live_dirty_c_and_build();
    let pinned_a_after = fx.searcher_a();
    let pinned_b_after = fx.searcher_b();
    for (searcher, pin, commit, label) in [
        (&old_a, &pin_a, &fx.commit_one_a, "old A after live C"),
        (
            &pinned_a_after,
            &pin_a,
            &fx.commit_one_a,
            "reopened A after live C",
        ),
    ] {
        let again = check_mount_blame(
            searcher,
            pin,
            MOUNT_ONE,
            &format!("{MOUNT_ONE}/{SAME_PATH}"),
            SAME_PATH,
            commit,
            1,
            3,
            options,
            &auth,
            &fx.mount_one,
            label,
        );
        assert_eq!(again.blame, one_a.blame, "{label}");
    }
    for (searcher, pin, commit, label) in [
        (&old_b, &pin_b, &fx.commit_one_b, "old B after live C"),
        (
            &pinned_b_after,
            &pin_b,
            &fx.commit_one_b,
            "reopened B after live C",
        ),
    ] {
        let again = check_mount_blame(
            searcher,
            pin,
            MOUNT_ONE,
            &format!("{MOUNT_ONE}/{SAME_PATH}"),
            SAME_PATH,
            commit,
            1,
            4,
            options,
            &auth,
            &fx.mount_one,
            label,
        );
        assert_eq!(again.blame, one_b.blame, "{label}");
    }
    let current_c = Searcher::open(&fx.root, &fx.index).unwrap();
    assert_eq!(current_c.snapshot_id(), gen_c);
    assert!(matches!(
        mount_blame_error(
            &current_c,
            &gen_c,
            &format!("{MOUNT_ONE}/{SAME_PATH}"),
            1,
            1,
            &auth,
            options
        ),
        MountFileBlameError::MountProvenanceUnavailable {
            ref mount,
            ref kind,
            ref status,
            ..
        } if mount == MOUNT_ONE && kind == "git" && status == "dirty"
    ));
    // Roll back CURRENT to A: reopened CURRENT is A and rejects B pin, while
    // the old B handle remains pinned to B.
    fs::write(fx.index.join("CURRENT"), &pin_a).unwrap();
    let rolled_back = Searcher::open(&fx.root, &fx.index).unwrap();
    assert_eq!(rolled_back.snapshot_id(), pin_a);
    let rolled = check_mount_blame(
        &rolled_back,
        &pin_a,
        MOUNT_ONE,
        &format!("{MOUNT_ONE}/{SAME_PATH}"),
        SAME_PATH,
        &fx.commit_one_a,
        1,
        3,
        options,
        &auth,
        &fx.mount_one,
        "rollback CURRENT A",
    );
    assert_eq!(rolled.blame, one_a.blame);
    assert!(matches!(
        mount_blame_error(
            &rolled_back,
            &pin_b,
            &format!("{MOUNT_ONE}/{SAME_PATH}"),
            1,
            1,
            &auth,
            options
        ),
        MountFileBlameError::SnapshotMismatch { requested, loaded }
            if requested == pin_b && loaded == pin_a
    ));
    let old_b_still = pinned_mount_file_blame_for_snapshot(
        &old_b,
        &pin_b,
        &format!("{MOUNT_ONE}/{SAME_PATH}"),
        1,
        4,
        &auth,
        options,
    )
    .unwrap();
    assert_eq!(old_b_still.blame, one_b.blame);
}

#[test]
fn mount_blame_rejections_fail_before_git_and_positive_trace_is_read_only() {
    let _guard = GIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut fx = fixture();
    let pin_a = fx.gen_a.clone();
    let pin_b = fx.gen_b.clone();
    let auth = fx.authorized();
    let options = FileBlameOptions::default();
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
        manifest["workspace_repositories"]["repositories"][0]["name"] =
            json!(absolute_name.clone());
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
    let git_dir_root = vec![AuthorizedMountRoot {
        mount: MOUNT_ONE.to_string(),
        repo_root: fx.mount_one.join(".git"),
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
    let wrong_mount_only = vec![AuthorizedMountRoot {
        mount: MOUNT_TWO.to_string(),
        repo_root: fx.mount_two.clone(),
    }];
    let workspace_one_path = format!("{MOUNT_ONE}/{SAME_PATH}");
    let workspace_two_path = format!("{MOUNT_TWO}/{SAME_PATH}");

    let before_workspace = tree_snapshot(&fx.root);
    let before_one_git = tree_snapshot(&fx.mount_one.join(".git"));
    let before_two_git = tree_snapshot(&fx.mount_two.join(".git"));
    let before_index = tree_snapshot(&fx.index);

    let trace_path = fx._tmp.path().join("git-trace.log");
    let _trace_guard = EnvGuard::set("GIT_TRACE", &trace_path);

    // Options/range rejections happen before any preflight or Git child.
    for (options, start, end, expected) in [
        (
            FileBlameOptions {
                max_lines: 0,
                ..Default::default()
            },
            1,
            1,
            "max_lines",
        ),
        (
            FileBlameOptions {
                max_lines: xref_index::history::MAX_BLAME_MAX_LINES + 1,
                ..Default::default()
            },
            1,
            1,
            "max_lines",
        ),
        (
            FileBlameOptions {
                max_output_bytes: 0,
                ..Default::default()
            },
            1,
            1,
            "output",
        ),
        (
            FileBlameOptions {
                timeout_ms: 0,
                ..Default::default()
            },
            1,
            1,
            "timeout",
        ),
        (options, 0, 1, "positive"),
        (options, 3, 2, "start_line"),
        (
            FileBlameOptions {
                max_lines: 2,
                ..Default::default()
            },
            1,
            3,
            "exceeding max_lines",
        ),
    ] {
        let error = mount_blame_error(
            &searcher_a,
            &pin_a,
            &workspace_one_path,
            start,
            end,
            &auth,
            options,
        );
        match error {
            MountFileBlameError::Blame(blame) => {
                assert!(
                    blame.to_string().contains(expected),
                    "start={start} end={end}: expected {expected:?} in {blame}"
                );
            }
            other => panic!("expected Blame validation error for {expected}, got {other:?}"),
        }
    }

    // Pin/path/ownership/capture/provenance/authorization rejections.
    assert!(matches!(
        mount_blame_error(
            &searcher_a,
            "wrong-pin",
            &workspace_one_path,
            1,
            1,
            &auth,
            options
        ),
        MountFileBlameError::SnapshotMismatch { requested, loaded }
            if requested == "wrong-pin" && loaded == pin_a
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
                mount_blame_error(&searcher_a, &pin_a, bad_path, 1, 1, &auth, options),
                MountFileBlameError::History(HistoryError::InvalidPath { .. })
            ),
            "bad path {bad_path:?}"
        );
    }
    assert!(matches!(
        mount_blame_error(&searcher_a, &pin_a, "loose.c", 1, 1, &auth, options),
        MountFileBlameError::MountNotFound { .. }
    ));
    for uncaptured in [
        format!("{MOUNT_ONE}/src/missing.c"),
        format!("{MOUNT_ONE}/{BINARY_PATH}"),
    ] {
        assert!(
            matches!(
                mount_blame_error(&searcher_a, &pin_a, &uncaptured, 1, 1, &auth, options),
                MountFileBlameError::UncapturedFile { .. }
            ),
            "uncaptured {uncaptured:?}"
        );
    }
    assert!(matches!(
        mount_blame_error(
            &searcher_a,
            &pin_a,
            "vendor/non-git/src/vendor.c",
            1,
            1,
            &auth,
            options
        ),
        MountFileBlameError::MountProvenanceUnavailable {
            ref mount,
            ref kind,
            ref status,
            ..
        } if mount == "vendor/non-git" && kind == "directory" && status == "unknown"
    ));
    assert!(matches!(
        mount_blame_error(
            &searcher_c,
            &gen_c,
            &workspace_one_path,
            1,
            1,
            &auth,
            options
        ),
        MountFileBlameError::MountProvenanceUnavailable {
            ref mount,
            ref kind,
            ref status,
            ..
        } if mount == MOUNT_ONE && kind == "git" && status == "dirty"
    ));
    assert!(matches!(
        mount_blame_error(&legacy, &pin_a, &workspace_one_path, 1, 1, &auth, options),
        MountFileBlameError::WorkspaceRepositoriesUnavailable { .. }
    ));
    assert!(matches!(
        mount_blame_error(
            &malformed,
            &pin_a,
            &workspace_one_path,
            1,
            1,
            &auth,
            options
        ),
        MountFileBlameError::InvalidWorkspaceRepositories { .. }
    ));
    assert!(matches!(
        mount_blame_error(&nested, &pin_a, &workspace_one_path, 1, 1, &auth, options),
        MountFileBlameError::InvalidWorkspaceRepositories { .. }
    ));
    assert!(matches!(
        mount_blame_error(
            &unknown_provenance,
            &pin_a,
            &workspace_one_path,
            1,
            1,
            &auth,
            options
        ),
        MountFileBlameError::MountProvenanceUnavailable {
            ref mount,
            ref kind,
            ref status,
            ..
        } if mount == MOUNT_ONE && kind == "unknown" && status == "unknown"
    ));
    match mount_blame_error(
        &absolute_project,
        &pin_a,
        &workspace_one_path,
        1,
        1,
        &auth,
        options,
    ) {
        MountFileBlameError::MountProvenanceUnavailable {
            ref mount,
            ref reason,
            ..
        } => {
            assert_eq!(mount, MOUNT_ONE);
            assert!(reason.contains("absolute-path shape"), "{reason}");
            assert!(!reason.contains(&absolute_name), "{reason}");
        }
        other => panic!("expected absolute project rejection, got {other:?}"),
    }
    assert!(matches!(
        mount_blame_error(&searcher_a, &pin_a, &workspace_one_path, 1, 1, &[], options),
        MountFileBlameError::MountNotAuthorized { .. }
    ));
    assert!(matches!(
        mount_blame_error(
            &searcher_a,
            &pin_a,
            &workspace_one_path,
            1,
            1,
            &wrong_mount_only,
            options
        ),
        MountFileBlameError::MountNotAuthorized { .. }
    ));
    for bad_auth in [&duplicate_auth, &unnormalized_auth, &relative_auth] {
        assert!(matches!(
            mount_blame_error(
                &searcher_a,
                &pin_a,
                &workspace_one_path,
                1,
                1,
                bad_auth,
                options
            ),
            MountFileBlameError::InvalidMountAuthorization { .. }
        ));
    }
    for bad_root in [&wrong_root, &alternate_root, &missing_root, &git_dir_root] {
        assert!(matches!(
            mount_blame_error(
                &searcher_a,
                &pin_a,
                &workspace_one_path,
                1,
                1,
                bad_root,
                options
            ),
            MountFileBlameError::MountRootMismatch { .. }
        ));
    }
    if let MountFileBlameError::MountRootMismatch { mount, reason } = mount_blame_error(
        &searcher_a,
        &pin_a,
        &workspace_one_path,
        1,
        1,
        &alternate_root,
        options,
    ) {
        assert_eq!(mount, MOUNT_ONE);
        let alternate = fx.alternate_same_oid.to_string_lossy();
        assert!(!reason.contains(alternate.as_ref()), "{reason}");
        assert!(
            !reason.contains(fx.root.to_string_lossy().as_ref()),
            "{reason}"
        );
    } else {
        panic!("expected MountRootMismatch");
    }

    let trace_after_rejections = fs::read_to_string(&trace_path).unwrap_or_default();
    assert!(
        trace_after_rejections.trim().is_empty(),
        "rejected mount blame requests must spawn zero Git:\n{trace_after_rejections}"
    );

    // Positive controls under the same trace: read-only blame works and the
    // neighbor mount remains queryable on the absolute-project snapshot.
    let one_a = check_mount_blame(
        &searcher_a,
        &pin_a,
        MOUNT_ONE,
        &workspace_one_path,
        SAME_PATH,
        &fx.commit_one_a,
        1,
        3,
        options,
        &auth,
        &fx.mount_one,
        "positive trace mount-one A",
    );
    assert_eq!(one_a.blame.lines.len(), 3);
    let two_b = check_mount_blame(
        &searcher_b,
        &pin_b,
        MOUNT_TWO,
        &workspace_two_path,
        SAME_PATH,
        &fx.commit_two_b,
        1,
        4,
        options,
        &auth,
        &fx.mount_two,
        "positive trace mount-two B",
    );
    assert_eq!(two_b.blame.lines[1].commit, fx.commit_two_b);
    let neighbor = check_mount_blame(
        &absolute_project,
        &pin_a,
        MOUNT_TWO,
        &workspace_two_path,
        SAME_PATH,
        &fx.commit_two_a,
        1,
        3,
        options,
        &auth,
        &fx.mount_two,
        "absolute neighbor mount-two",
    );
    assert_eq!(neighbor.project_name, "shared/project");
    assert_eq!(neighbor.recorded_commit, fx.commit_two_a);

    let trace = fs::read_to_string(&trace_path).unwrap();
    assert!(
        trace.contains("trace: built-in: git "),
        "positive controls must be traced: {trace}"
    );
    assert_read_only_trace(&trace);
    assert!(command_count(&trace_path, "blame") >= 3, "{trace}");
    assert_eq!(tree_snapshot(&fx.root), before_workspace);
    assert_eq!(tree_snapshot(&fx.mount_one.join(".git")), before_one_git);
    assert_eq!(tree_snapshot(&fx.mount_two.join(".git")), before_two_git);
    assert_eq!(tree_snapshot(&fx.index), before_index);
    assert!(!fx.mount_one.join(".git").join("index.lock").exists());
    assert!(!fx.mount_two.join(".git").join("index.lock").exists());
}

#[test]
fn mount_blame_preserves_cap_shallow_partial_and_missing_object_semantics() {
    let _guard = GIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let fx = fixture();
    let pin_b = fx.gen_b.clone();
    let auth = fx.authorized();
    let searcher_b = fx.searcher_b();
    let workspace_one_path = format!("{MOUNT_ONE}/{SAME_PATH}");
    let workspace_two_path = format!("{MOUNT_TWO}/{SAME_PATH}");

    // Output byte cap returns the existing incomplete FileBlame semantics.
    let capped = pinned_mount_file_blame_for_snapshot(
        &searcher_b,
        &pin_b,
        &workspace_one_path,
        1,
        4,
        &auth,
        FileBlameOptions {
            max_output_bytes: 1,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!capped.blame.complete);
    assert!(capped.blame.truncated);
    assert!(capped.blame.lines.is_empty());
    assert_eq!(
        capped.blame.incomplete_reasons,
        vec![BlameIncompleteReason::OutputByteLimitReached]
    );

    // Partial/promisor repository is explicit typed unsupported, no writes.
    git(&fx.mount_two, &["config", "remote.origin.promisor", "true"]);
    let before_partial = tree_snapshot(&fx.mount_two.join(".git"));
    match mount_blame_error(
        &searcher_b,
        &pin_b,
        &workspace_two_path,
        1,
        1,
        &auth,
        FileBlameOptions::default(),
    ) {
        MountFileBlameError::Blame(BlameError::History(HistoryError::UnsupportedRepository {
            ref reason,
        })) => assert!(reason.contains("promisor"), "{reason}"),
        other => panic!("expected typed promisor rejection, got {other:?}"),
    }
    assert_eq!(tree_snapshot(&fx.mount_two.join(".git")), before_partial);
    git(
        &fx.mount_two,
        &["config", "--unset", "remote.origin.promisor"],
    );

    // Shallow repository returns explicit incomplete result (never complete).
    fs::write(
        fx.mount_one.join(".git").join("shallow"),
        format!("{}\n", fx.commit_one_b),
    )
    .unwrap();
    let before_shallow = tree_snapshot(&fx.mount_one.join(".git"));
    let shallow = pinned_mount_file_blame_for_snapshot(
        &searcher_b,
        &pin_b,
        &workspace_one_path,
        1,
        4,
        &auth,
        FileBlameOptions::default(),
    )
    .unwrap();
    assert!(shallow.blame.shallow);
    assert!(!shallow.blame.complete);
    assert!(!shallow.blame.truncated);
    assert_eq!(
        shallow.blame.incomplete_reasons,
        vec![BlameIncompleteReason::ShallowRepository],
        "shallow must never be reported complete"
    );
    assert_eq!(shallow.blame.lines.len(), 4);
    assert_eq!(tree_snapshot(&fx.mount_one.join(".git")), before_shallow);
    fs::remove_file(fx.mount_one.join(".git").join("shallow")).unwrap();

    // Missing tree object fails closed as typed MissingObject.
    let tree_oid = git(
        &fx.mount_two,
        &["rev-parse", &format!("{}^{{tree}}", fx.commit_two_b)],
    );
    let object_path = fx
        .mount_two
        .join(".git")
        .join("objects")
        .join(&tree_oid[..2])
        .join(&tree_oid[2..]);
    assert!(
        object_path.exists(),
        "expected loose tree object {object_path:?}"
    );
    fs::remove_file(&object_path).unwrap();
    assert!(matches!(
        mount_blame_error(
            &searcher_b,
            &pin_b,
            &workspace_two_path,
            1,
            1,
            &auth,
            FileBlameOptions::default()
        ),
        MountFileBlameError::Blame(BlameError::History(HistoryError::MissingObject { .. }))
    ));
}

#[test]
fn same_oid_near_prefix_distinct_authorized_checkouts_keep_mount_root_binding() {
    let _guard = GIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("source");
    init_repo(&source, "Same Oid", "same-oid@example.test", "main");
    write(
        &source,
        SAME_PATH,
        "int same_one(void) { return 1; }\nint same_two(void) { return 2; }\n",
    );
    let commit = commit_all(&source, "same oid base", 1_700_000_400);
    let workspace = tmp.path().join("workspace");
    let index = tmp.path().join("index");
    fs::create_dir_all(&workspace).unwrap();
    write(
        &workspace,
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="a" revision="declared/a"/>
             <project name="shared/project" path="a2" revision="declared/a2"/>
           </manifest>"#,
    );
    let mount_a = workspace.join("a");
    let mount_a2 = workspace.join("a2");
    let source_arg = source.to_string_lossy().into_owned();
    let mount_a_arg = mount_a.to_string_lossy().into_owned();
    let mount_a2_arg = mount_a2.to_string_lossy().into_owned();
    git(tmp.path(), &["clone", "-q", &source_arg, &mount_a_arg]);
    git(tmp.path(), &["clone", "-q", &source_arg, &mount_a2_arg]);
    for mount in [&mount_a, &mount_a2] {
        git(mount, &["config", "core.autocrlf", "false"]);
        git(mount, &["config", "core.precomposeunicode", "false"]);
        git(mount, &["config", "core.ignorecase", "false"]);
        git(mount, &["config", "core.quotepath", "false"]);
        git(mount, &["config", "commit.gpgsign", "false"]);
        // Re-checkout with the pinned byte-exact settings (the initial clone
        // checkout may have used host-global autocrlf before config update).
        git(mount, &["reset", "--hard", "HEAD"]);
    }
    assert_eq!(git(&mount_a, &["rev-parse", "HEAD"]), commit);
    assert_eq!(git(&mount_a2, &["rev-parse", "HEAD"]), commit);
    build_index(&IndexOptions::new(&workspace, &index)).unwrap();
    let (pin, manifest) = manifest_for(&index);
    assert_eq!(
        manifest["workspace_repositories"]["repositories"][0]["source_revision"]["commit"],
        commit.as_str()
    );
    assert_eq!(
        manifest["workspace_repositories"]["repositories"][1]["source_revision"]["commit"],
        commit.as_str()
    );
    let searcher = Searcher::open_generation(&workspace, &index, &pin).unwrap();
    let auth = vec![
        AuthorizedMountRoot {
            mount: "a".to_string(),
            repo_root: mount_a.clone(),
        },
        AuthorizedMountRoot {
            mount: "a2".to_string(),
            repo_root: mount_a2.clone(),
        },
    ];
    let before_workspace = tree_snapshot(&workspace);
    let before_source = tree_snapshot(&source);
    let from_a = check_mount_blame(
        &searcher,
        &pin,
        "a",
        &format!("a/{SAME_PATH}"),
        SAME_PATH,
        &commit,
        1,
        2,
        FileBlameOptions::default(),
        &auth,
        &mount_a,
        "same-oid near prefix a",
    );
    let from_a2 = check_mount_blame(
        &searcher,
        &pin,
        "a2",
        &format!("a2/{SAME_PATH}"),
        SAME_PATH,
        &commit,
        1,
        2,
        FileBlameOptions::default(),
        &auth,
        &mount_a2,
        "same-oid near prefix a2",
    );
    assert_eq!(from_a.recorded_commit, from_a2.recorded_commit);
    assert_eq!(from_a.blame.lines, from_a2.blame.lines);
    assert_eq!(from_a.workspace_path, format!("a/{SAME_PATH}"));
    assert_eq!(from_a2.workspace_path, format!("a2/{SAME_PATH}"));
    assert_eq!(from_a.repo_relative_path, SAME_PATH);
    assert_eq!(from_a2.repo_relative_path, SAME_PATH);
    assert_eq!(tree_snapshot(&workspace), before_workspace);
    assert_eq!(tree_snapshot(&source), before_source);
    // Same OID and near-prefix mount names must never substitute roots.
    assert!(matches!(
        mount_blame_error(
            &searcher,
            &pin,
            &format!("a/{SAME_PATH}"),
            1,
            1,
            &[AuthorizedMountRoot {
                mount: "a".to_string(),
                repo_root: mount_a2.clone(),
            }],
            FileBlameOptions::default()
        ),
        MountFileBlameError::MountRootMismatch { .. }
    ));
    assert!(matches!(
        mount_blame_error(
            &searcher,
            &pin,
            &format!("a2/{SAME_PATH}"),
            1,
            1,
            &[AuthorizedMountRoot {
                mount: "a2".to_string(),
                repo_root: mount_a.clone(),
            }],
            FileBlameOptions::default()
        ),
        MountFileBlameError::MountRootMismatch { .. }
    ));
}

#[test]
fn linked_worktree_mounts_blame_against_fixed_commits_without_writes() {
    let _guard = GIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("primary");
    let workspace = tmp.path().join("workspace");
    let index = tmp.path().join("index");
    fs::create_dir_all(&workspace).unwrap();
    init_repo(&primary, "Primary", "primary@example.test", "main");
    write(&primary, SAME_PATH, "int base(void) { return 0; }\n");
    let base = commit_all(&primary, "base", 1_700_000_300);

    let mount_a = workspace.join("mount one 空格");
    let mount_b = workspace.join("mount 二 中文");
    let mount_a_arg = mount_a.to_string_lossy().into_owned();
    let mount_b_arg = mount_b.to_string_lossy().into_owned();
    git(
        &primary,
        &["worktree", "add", "-q", "-b", "wt-a", &mount_a_arg, &base],
    );
    git(
        &primary,
        &["worktree", "add", "-q", "-b", "wt-b", &mount_b_arg, &base],
    );
    write(
        &mount_a,
        SAME_PATH,
        "int a_one(void) { return 1; }\nint a_two(void) { return 2; }\n",
    );
    let commit_a = commit_all(&mount_a, "linked A", 1_700_000_301);
    write(
        &mount_b,
        SAME_PATH,
        "int b_one(void) { return 10; }\nint b_two(void) { return 20; }\n",
    );
    let commit_b = commit_all(&mount_b, "linked B", 1_700_000_302);
    assert_ne!(commit_a, commit_b);
    write(
        &workspace,
        ".repo/manifest.xml",
        r#"<manifest>
             <project name="shared/project" path="mount one 空格" revision="declared/a"/>
             <project name="shared/project" path="mount 二 中文" revision="declared/b"/>
           </manifest>"#,
    );
    build_index(&IndexOptions::new(&workspace, &index)).unwrap();
    let (pin, manifest) = manifest_for(&index);
    assert_eq!(
        manifest["workspace_repositories"]["repositories"][0]["source_revision"]["commit"],
        commit_a.as_str()
    );
    assert_eq!(
        manifest["workspace_repositories"]["repositories"][1]["source_revision"]["commit"],
        commit_b.as_str()
    );
    let searcher = Searcher::open_generation(&workspace, &index, &pin).unwrap();
    let auth = vec![
        AuthorizedMountRoot {
            mount: "mount one 空格".to_string(),
            repo_root: mount_a.clone(),
        },
        AuthorizedMountRoot {
            mount: "mount 二 中文".to_string(),
            repo_root: mount_b.clone(),
        },
    ];
    let before_workspace = tree_snapshot(&workspace);
    let before_primary = tree_snapshot(&primary);
    let run_a = check_mount_blame(
        &searcher,
        &pin,
        "mount one 空格",
        &format!("mount one 空格/{SAME_PATH}"),
        SAME_PATH,
        &commit_a,
        1,
        2,
        FileBlameOptions::default(),
        &auth,
        &mount_a,
        "linked mount A",
    );
    assert_eq!(run_a.blame.lines.len(), 2);
    let run_b = check_mount_blame(
        &searcher,
        &pin,
        "mount 二 中文",
        &format!("mount 二 中文/{SAME_PATH}"),
        SAME_PATH,
        &commit_b,
        1,
        2,
        FileBlameOptions::default(),
        &auth,
        &mount_b,
        "linked mount B",
    );
    assert_eq!(run_b.blame.lines.len(), 2);
    assert_ne!(run_a.blame.lines, run_b.blame.lines);
    assert_eq!(tree_snapshot(&workspace), before_workspace);
    assert_eq!(tree_snapshot(&primary), before_primary);
    // Wrong same-OID alternate root (the primary checkout) is rejected.
    assert!(matches!(
        mount_blame_error(
            &searcher,
            &pin,
            &format!("mount one 空格/{SAME_PATH}"),
            1,
            1,
            &[AuthorizedMountRoot {
                mount: "mount one 空格".to_string(),
                repo_root: primary.clone(),
            }],
            FileBlameOptions::default()
        ),
        MountFileBlameError::MountRootMismatch { .. }
    ));
}
