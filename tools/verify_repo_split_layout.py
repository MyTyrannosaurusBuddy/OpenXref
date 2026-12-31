#!/usr/bin/env python3
"""Reproducible Linux/WSL acceptance fixture for official git-repo split layout (#268).

This script builds a small, local, offline-after-fetch fixture:
  * two self-built local bare Git remotes (`project-a`, `project-b`);
  * a local pinned manifest repository (with a local-manifest override);
  * an official `git-repo` launcher pinned to tag `v2.75` / commit
    `16f1a021f00cb62b8cc8b46e60b4a62060a37dac` (launcher SHA-256 verified);
  * actual `repo init` + `repo sync` producing normal Repo split layouts
    (`.repo/projects/<path>.git` gitdirs, `.repo/project-objects/<name>.git`
    shared object stores, `.git` symlinks in project mounts);
  * fixed A/B/C `xref index` generations, `xref serve --mount-history-root`
    HTTP checks, independent Git oracle and read-only/GIT_TRACE evidence.

It never touches an existing Android/AOSP checkout, never fetches during
history queries and never deletes an existing `--workdir`. It does require
Linux/POSIX (the official split layout uses symlinks) and git >= 2.45 for the
read-only history core. Windows/macOS Repo layouts are intentionally not
claimed; the portable `git init --separate-git-dir` control lives in
`crates/xref-index/tests/git_mount_history_split_gitdir.rs`.
"""

from __future__ import annotations

import argparse
import hashlib
import http.client
import json
import os
import platform
import re
import shlex
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.parse
from pathlib import Path

REPO_URL = "https://gerrit.googlesource.com/git-repo"
REPO_TAG = "v2.75"
REPO_COMMIT = "16f1a021f00cb62b8cc8b46e60b4a62060a37dac"
REPO_LAUNCHER_SHA256 = (
    "d5a78beb87231cadcab6cf40a4db7ea563db70e67a21c249c99090fed6b448a7"
)
FIXED_BASE_TIME = 1767225600

MOUNT_RESPONSE_KEYS = {
    "snapshot_id",
    "mount",
    "project_name",
    "recorded_commit",
    "workspace_path",
    "repo_relative_path",
    "limit",
    "max_commits_scanned",
    "max_output_bytes",
    "entries",
    "commits_scanned",
    "output_bytes",
    "complete",
    "truncated",
    "shallow",
    "renames_followed",
    "rename_boundary_note",
    "incomplete_reasons",
}
TRACE_FORBIDDEN = {
    "status",
    "checkout",
    "switch",
    "fetch",
    "pull",
    "push",
    "reset",
    "restore",
    "commit",
    "add",
    "gc",
    "prune",
    "repack",
    "pack-objects",
    "worktree",
    "stash",
    "clean",
}


class Failure(RuntimeError):
    pass


def require(condition: bool, message: str) -> None:
    if not condition:
        raise Failure(message)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_text(text: str) -> str:
    return sha256_bytes(text.encode("utf-8"))


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def write_bytes(path: Path, data: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("wb") as handle:
        handle.write(data)


def write_text(path: Path, text: str) -> None:
    write_bytes(path, text.encode("utf-8"))


def parse_git_version(text: str) -> tuple[int, int]:
    match = re.search(r"git version (\d+)\.(\d+)", text)
    require(match is not None, f"cannot parse git version from {text!r}")
    return int(match.group(1)), int(match.group(2))


def tree_fingerprint(
    root: Path, *, ignore_runtime_index_bookkeeping: bool = False
) -> tuple[str, int, dict[str, str]]:
    items: dict[str, str] = {}

    def walk(directory: Path, prefix: str) -> None:
        for entry in sorted(os.scandir(directory), key=lambda item: item.name):
            if ignore_runtime_index_bookkeeping and (
                entry.name == ".reader-leases"
                or entry.name.endswith("-wal")
                or entry.name.endswith("-shm")
            ):
                # Existing #262 tests exclude SearcherPool reader leases and
                # SQLite WAL/SHM runtime bookkeeping; semantic index files,
                # generation manifests/content/segments and CURRENT stay
                # covered by this fingerprint.
                continue
            rel = f"{prefix}/{entry.name}" if prefix else entry.name
            path = Path(entry.path)
            if entry.is_symlink():
                items[rel] = f"symlink:{os.readlink(path)}"
            elif entry.is_dir(follow_symlinks=False):
                items[f"{rel}/"] = "dir"
                walk(path, rel)
            else:
                items[rel] = f"file:{sha256_file(path)}"

    walk(root, "")
    canonical = json.dumps(items, sort_keys=True, separators=(",", ":"))
    return sha256_text(canonical), len(items), items


def aggregate_fingerprint(
    root: Path, *, ignore_runtime_index_bookkeeping: bool = False
) -> dict[str, object]:
    digest, count, items = tree_fingerprint(
        root, ignore_runtime_index_bookkeeping=ignore_runtime_index_bookkeeping
    )
    # Keep the evidence small; the per-file map itself is not embedded.
    return {"tree_sha256": digest, "entries": count, "root": str(root)}


class CommandLog:
    def __init__(self) -> None:
        self.entries: list[dict[str, object]] = []
        self._seq = 0

    def run(
        self,
        argv: list[str],
        *,
        cwd: Path | None,
        env: dict[str, str],
        timeout: int = 120,
        check: bool = True,
        label: str = "",
    ) -> subprocess.CompletedProcess[str]:
        self._seq += 1
        entry: dict[str, object] = {
            "seq": self._seq,
            "label": label,
            "argv": argv,
            "cwd": str(cwd) if cwd is not None else None,
            "timeout_s": timeout,
        }
        self.entries.append(entry)
        try:
            result = subprocess.run(
                argv,
                cwd=str(cwd) if cwd is not None else None,
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=timeout,
            )
        except subprocess.TimeoutExpired as error:
            entry["timed_out"] = True
            raise Failure(
                f"command timed out after {timeout}s: {shlex.join(argv)}"
            ) from error
        entry["exit_code"] = result.returncode
        if result.stdout:
            entry["stdout_sha256"] = sha256_text(result.stdout)
            entry["stdout_bytes"] = len(result.stdout.encode("utf-8"))
        if result.stderr:
            entry["stderr_sha256"] = sha256_text(result.stderr)
            entry["stderr_bytes"] = len(result.stderr.encode("utf-8"))
        if check and result.returncode != 0:
            raise Failure(
                f"command failed ({result.returncode}): {shlex.join(argv)}\n"
                f"stdout:\n{result.stdout[-4000:]}\nstderr:\n{result.stderr[-4000:]}"
            )
        return result


class Fixture:
    def __init__(self, args: argparse.Namespace) -> None:
        self.args = args
        self.log = CommandLog()
        self.git = shutil.which("git")
        require(self.git is not None, "git executable not found on PATH")
        self.python = sys.executable or shutil.which("python3")
        require(self.python is not None, "python3 executable not found")
        if args.workdir:
            workdir = Path(args.workdir).resolve()
            require(
                not workdir.exists() or not any(workdir.iterdir()),
                f"--workdir must be new or empty to avoid touching existing files: {workdir}",
            )
            workdir.mkdir(parents=True, exist_ok=True)
        else:
            workdir = Path(tempfile.mkdtemp(prefix="openxref-repo-split-")).resolve()
        self.workdir = workdir
        self.logs = workdir / "logs"
        self.logs.mkdir(parents=True, exist_ok=True)
        self.gitconfig = workdir / "gitconfig"
        write_text(
            self.gitconfig,
            "[user]\n"
            "\tname = OpenXref Fixture\n"
            "\temail = fixture@example.test\n"
            "[init]\n"
            "\tdefaultBranch = main\n"
            "[commit]\n"
            "\tgpgsign = false\n"
            "[core]\n"
            "\tautocrlf = false\n",
        )
        self.seq = 0
        self.xref = Path(args.xref).resolve()
        require(self.xref.is_file(), f"--xref binary does not exist: {self.xref}")
        self.repo_source = Path(args.git_repo_source).resolve() if args.git_repo_source else None
        self.workspace = workdir / "workspace"
        self.index = workdir / "index"
        self.remotes = workdir / "remotes"
        self.evidence: dict[str, object] = {
            "issue": 268,
            "kind": "openxref-repo-split-layout-evidence",
        }

    def base_env(self, extra: dict[str, str] | None = None) -> dict[str, str]:
        env = dict(os.environ)
        for key in (
            "GIT_TRACE",
            "GIT_TRACE2",
            "GIT_TRACE2_EVENT",
            "GIT_TRACE_PACKET",
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_COMMON_DIR",
        ):
            env.pop(key, None)
        env["GIT_CONFIG_GLOBAL"] = str(self.gitconfig)
        env["GIT_CONFIG_NOSYSTEM"] = "1"
        env["GIT_TERMINAL_PROMPT"] = "0"
        env["GIT_OPTIONAL_LOCKS"] = "0"
        if extra:
            env.update(extra)
        return env

    def git_run(
        self,
        args: list[str],
        *,
        cwd: Path | None = None,
        extra_env: dict[str, str] | None = None,
        check: bool = True,
        label: str = "git",
        timeout: int = 120,
    ) -> subprocess.CompletedProcess[str]:
        env = self.base_env(extra_env)
        return self.log.run(
            [self.git, *args],
            cwd=cwd or self.workdir,
            env=env,
            timeout=timeout,
            check=check,
            label=label,
        )

    def git_text(
        self,
        args: list[str],
        *,
        cwd: Path | None = None,
        extra_env: dict[str, str] | None = None,
        label: str = "git",
    ) -> str:
        return self.git_run(
            args, cwd=cwd, extra_env=extra_env, label=label
        ).stdout.strip()

    def commit_env(self) -> dict[str, str]:
        date = f"{FIXED_BASE_TIME + self.seq} +0000"
        self.seq += 1
        return {
            "GIT_AUTHOR_NAME": "OpenXref Fixture",
            "GIT_AUTHOR_EMAIL": "fixture@example.test",
            "GIT_COMMITTER_NAME": "OpenXref Fixture",
            "GIT_COMMITTER_EMAIL": "fixture@example.test",
            "GIT_AUTHOR_DATE": date,
            "GIT_COMMITTER_DATE": date,
        }

    def commit_all(self, repo: Path, message: str, label: str) -> str:
        env = self.commit_env()
        self.git_run(["-C", str(repo), "add", "-A"], label=f"{label}:add", extra_env=env)
        self.git_run(
            ["-C", str(repo), "commit", "-q", "-m", message],
            label=f"{label}:commit",
            extra_env=env,
        )
        return self.git_text(["-C", str(repo), "rev-parse", "HEAD"], label=f"{label}:head")

    def prepare_git_repo_source(self) -> None:
        args = self.args
        require(
            args.repo_tag == REPO_TAG and args.repo_commit == REPO_COMMIT,
            "this fixture pins only the documented official git-repo version",
        )
        if self.repo_source is None:
            self.repo_source = self.workdir / "git-repo-source"
            self.log.run(
                [
                    self.git,
                    "clone",
                    "--branch",
                    REPO_TAG,
                    "--single-branch",
                    args.git_repo_url,
                    str(self.repo_source),
                ],
                cwd=self.workdir,
                env=self.base_env(),
                timeout=300,
                label="fetch official git-repo pinned tag",
            )
        require(self.repo_source.is_dir(), f"missing git-repo source: {self.repo_source}")
        head = self.git_text(
            ["-C", str(self.repo_source), "rev-parse", "HEAD"],
            label="git-repo source head",
        )
        require(head == REPO_COMMIT, f"git-repo source HEAD {head} != pinned {REPO_COMMIT}")
        tag_commit = self.git_text(
            ["-C", str(self.repo_source), "rev-parse", f"{REPO_TAG}^{{commit}}"],
            label="git-repo tag deref",
        )
        require(tag_commit == REPO_COMMIT, f"git-repo tag {REPO_TAG} != pinned commit")
        describe = self.git_text(
            ["-C", str(self.repo_source), "describe", "--tags", "--exact-match", "HEAD"],
            label="git-repo describe",
        )
        require(describe == REPO_TAG, f"git-repo describe {describe!r} != {REPO_TAG!r}")
        launcher = self.repo_source / "repo"
        require(launcher.is_file(), f"missing repo launcher: {launcher}")
        launcher_sha = sha256_file(launcher)
        require(
            launcher_sha == REPO_LAUNCHER_SHA256,
            f"repo launcher SHA-256 {launcher_sha} != pinned {REPO_LAUNCHER_SHA256}",
        )
        self.launcher = launcher
        self.launcher_sha = launcher_sha

    def record_environment(self, git_version_text: str) -> None:
        os_release: dict[str, str] = {}
        os_release_path = Path("/etc/os-release")
        if os_release_path.is_file():
            for line in os_release_path.read_text(encoding="utf-8").splitlines():
                if "=" in line:
                    key, value = line.split("=", 1)
                    os_release[key] = value.strip().strip('"')
        uname = os.uname()
        self.evidence["environment"] = {
            "platform": platform.platform(),
            "system": platform.system(),
            "release": platform.release(),
            "kernel": uname.release,
            "machine": uname.machine,
            "python": platform.python_version(),
            "python_executable": self.python,
            "git_path": self.git,
            "git_version": git_version_text,
            "os_release": os_release,
            "official_git_repo": {
                "url": self.args.git_repo_url,
                "tag": REPO_TAG,
                "commit": REPO_COMMIT,
                "launcher_sha256": self.launcher_sha,
                "source_checkout": str(self.repo_source),
                "version_line": "VERSION = (2, 75)",
            },
            "xref_binary": str(self.xref),
            "xref_binary_sha256": sha256_file(self.xref),
        }

    def seed_project(
        self, name: str, steps: list[tuple[str, str, bytes | str | None, str]]
    ) -> dict[str, str]:
        """steps: (relative_path, message or "", content bytes/str or None, label)."""
        seed = self.workdir / f"seed-{name}"
        seed.mkdir(parents=True, exist_ok=True)
        self.git_run(["-C", str(seed), "init", "-q"], label=f"{name}:init")
        commits: dict[str, str] = {}
        for rel, message, content, label in steps:
            if rel:
                data = content.encode("utf-8") if isinstance(content, str) else content
                write_bytes(seed / rel, data)
            if message:
                commits[label] = self.commit_all(seed, message, f"{name}:{label}")
        self.git_run(["-C", str(seed), "branch", "-M", "main"], label=f"{name}:branch")
        bare = self.remotes / name
        self.git_run(
            ["init", "-q", "--bare", "--initial-branch=main", str(bare)],
            label=f"{name}:bare",
        )
        self.git_run(
            ["-C", str(seed), "remote", "add", "origin", str(bare)],
            label=f"{name}:remote",
        )
        self.git_run(
            ["-C", str(seed), "push", "-q", "origin", "main"],
            label=f"{name}:push",
        )
        return commits

    def setup_remotes_and_manifest(self) -> None:
        self.remotes.mkdir(parents=True, exist_ok=True)
        seed_files: dict[str, dict[str, str]] = {}

        def record_seed_files(seed: Path) -> dict[str, str]:
            files: dict[str, str] = {}
            for path in sorted(
                candidate
                for candidate in seed.rglob("*")
                if candidate.is_file() and ".git" not in candidate.parts
            ):
                files[path.relative_to(seed).as_posix()] = sha256_file(path)
            return files

        a = self.seed_project(
            "project-a",
            [
                ("src/same.c", "", b"int shared_fn(void) { return 1; }\n", ""),
                (
                    "src/\u4e2d\u6587 \u7a7a\u683c+a%b.c",
                    "",
                    b"int unicode_one(void) { return 1; }\n",
                    "",
                ),
                ("a.txt", "", b"alpha a1\n", ""),
                ("", "project-a: add same and unicode", None, "a1"),
                ("src/same.c", "", b"int shared_fn(void) { return 11; }\n", ""),
                ("", "project-a: edit same to 11", None, "a2"),
                ("README.md", "", b"project a readme\n", ""),
                ("", "project-a: add readme", None, "a3"),
                ("src/same.c", "", b"int shared_fn(void) { return 111; }\n", ""),
                (
                    "src/\u4e2d\u6587 \u7a7a\u683c+a%b.c",
                    "",
                    b"int unicode_one(void) { return 2; }\n",
                    "",
                ),
                ("skipped.bin", "", b"abc\0def", ""),
                ("", "project-a: edit same to 111 and unicode", None, "a4"),
            ],
        )
        seed_files["project-a"] = record_seed_files(self.workdir / "seed-project-a")

        b = self.seed_project(
            "project-b",
            [
                ("src/same.c", "", b"int shared_fn(void) { return 2; }\n", ""),
                ("b.txt", "", b"bravo b1\n", ""),
                ("", "project-b: add same and b", None, "b1"),
                ("docs/guide.txt", "", b"project b guide\n", ""),
                ("", "project-b: add docs", None, "b2"),
                ("src/same.c", "", b"int shared_fn(void) { return 22; }\n", ""),
                ("", "project-b: edit same to 22", None, "b3"),
                ("src/same.c", "", b"int shared_fn(void) { return 222; }\n", ""),
                ("", "project-b: edit same to 222", None, "b4"),
            ],
        )
        seed_files["project-b"] = record_seed_files(self.workdir / "seed-project-b")

        manifest_src = self.workdir / "manifest-src"
        manifest_src.mkdir(parents=True, exist_ok=True)
        self.git_run(["-C", str(manifest_src), "init", "-q"], label="manifest:init")
        fetch_url = (self.remotes).resolve().as_uri()
        manifest_xml = (
            '<?xml version="1.0" encoding="UTF-8"?>\n'
            "<manifest>\n"
            f'  <remote name="origin" fetch="{fetch_url}" />\n'
            '  <default remote="origin" revision="main" />\n'
            '  <project name="project-a" path="mount-a" revision="main" />\n'
            '  <project name="project-a" path="mount-a2" revision="main" />\n'
            '  <project name="project-b" path="mount-b" revision="main" />\n'
            "</manifest>\n"
        )
        write_text(manifest_src / "default.xml", manifest_xml)
        manifest_commit = self.commit_all(
            manifest_src, "manifest: pinned local projects", "manifest:commit"
        )
        self.git_run(
            ["-C", str(manifest_src), "branch", "-M", "main"], label="manifest:branch"
        )
        manifest_bare = self.remotes / "manifest"
        self.git_run(
            ["init", "-q", "--bare", "--initial-branch=main", str(manifest_bare)],
            label="manifest:bare",
        )
        self.git_run(
            ["-C", str(manifest_src), "remote", "add", "origin", str(manifest_bare)],
            label="manifest:remote",
        )
        self.git_run(
            ["-C", str(manifest_src), "push", "-q", "origin", "main"],
            label="manifest:push",
        )

        manifest_sha = sha256_file(manifest_src / "default.xml")
        fixture_descriptor = {
            "manifest_xml_sha256": manifest_sha,
            "manifest_commit": manifest_commit,
            "seed_files": seed_files,
        }
        self.evidence["fixture"] = {
            "manifest_xml": str(manifest_src / "default.xml"),
            "manifest_xml_sha256": manifest_sha,
            "manifest_commit": manifest_commit,
            "seed_file_sha256": seed_files,
            "fixture_descriptor_sha256": sha256_text(
                json.dumps(fixture_descriptor, sort_keys=True)
            ),
            "project_a_final_commit": a["a4"],
            "project_b_final_commit": b["b4"],
            "project_a_commits": a,
            "project_b_commits": b,
        }
        self.project_a = a
        self.project_b = b
        self.manifest_commit = manifest_commit
        self.manifest_xml_sha = manifest_sha

    def repo_run(self, args: list[str], label: str, timeout: int = 180) -> None:
        self.log.run(
            [self.python, str(self.launcher), *args],
            cwd=self.workspace,
            env=self.base_env(),
            timeout=timeout,
            label=label,
        )

    def run_repo_init_and_sync(self) -> None:
        self.workspace.mkdir(parents=True, exist_ok=True)
        manifest_url = (self.remotes / "manifest").resolve().as_uri()
        repo_source_url = self.repo_source.resolve().as_uri()
        self.repo_run(
            [
                "init",
                "-u",
                manifest_url,
                "-b",
                "main",
                "-m",
                "default.xml",
                f"--repo-url={repo_source_url}",
                f"--repo-rev={REPO_TAG}",
                "--no-repo-verify",
                "--no-clone-bundle",
                "--no-use-superproject",
                "--no-git-lfs",
            ],
            "official repo init (pinned local source)",
        )
        repo_checkout = self.workspace / ".repo" / "repo"
        repo_head = self.git_text(
            ["-C", str(repo_checkout), "rev-parse", "HEAD"], label=".repo/repo head"
        )
        repo_tag = self.git_text(
            ["-C", str(repo_checkout), "describe", "--tags", "--exact-match", "HEAD"],
            label=".repo/repo tag",
        )
        require(repo_head == REPO_COMMIT, f".repo/repo HEAD {repo_head} != {REPO_COMMIT}")
        require(repo_tag == REPO_TAG, f".repo/repo tag {repo_tag} != {REPO_TAG}")
        repo_launcher_copy_sha = sha256_file(repo_checkout / "repo")
        require(
            repo_launcher_copy_sha == REPO_LAUNCHER_SHA256,
            ".repo/repo launcher copy does not match pinned SHA-256",
        )
        repo_launcher_text = (repo_checkout / "repo").read_text(encoding="utf-8")
        version_match = re.search(
            r"^VERSION = \((\d+), (\d+)\)", repo_launcher_text, re.MULTILINE
        )
        require(version_match is not None, "cannot locate git-repo VERSION in .repo/repo/repo")
        repo_version = f"{version_match.group(1)}.{version_match.group(2)}"
        require(repo_version == "2.75", f"unexpected .repo/repo version {repo_version}")

        local_manifests = self.workspace / ".repo" / "local_manifests"
        local_manifests.mkdir(parents=True, exist_ok=True)
        override_xml = (
            "<manifest>\n"
            '  <extend-project name="project-b" revision="refs/heads/main"/>\n'
            "</manifest>\n"
        )
        write_text(local_manifests / "override.xml", override_xml)
        self.evidence["local_manifest_override"] = {
            "path": ".repo/local_manifests/override.xml",
            "content": override_xml,
            "sha256": sha256_text(override_xml),
            "declared_revision": "refs/heads/main",
        }
        self.repo_run(
            ["sync", "-q", "-j1", "--no-clone-bundle", "--no-tags"],
            "official repo sync A",
        )
        self.evidence["environment"]["official_git_repo"].update(
            {
                "repo_checkout_head": repo_head,
                "repo_checkout_tag": repo_tag,
                "repo_checkout_launcher_sha256": repo_launcher_copy_sha,
                "repo_checkout_version": repo_version,
            }
        )

    def inspect_repo_layout(self) -> None:
        require(
            (self.workspace / ".repo" / "manifest.xml").is_file(),
            ".repo/manifest.xml missing after repo sync",
        )
        require(
            (self.workspace / ".repo" / "manifests").is_dir(),
            ".repo/manifests missing after repo sync",
        )
        manifest_checked_out = self.workspace / ".repo" / "manifests" / "default.xml"
        require(manifest_checked_out.is_file(), ".repo/manifests/default.xml missing")
        require(
            sha256_file(manifest_checked_out) == self.manifest_xml_sha,
            "repo manifest checkout hash mismatch",
        )
        manifests_git = self.workspace / ".repo" / "manifests" / ".git"
        require(manifests_git.is_symlink(), ".repo/manifests/.git is not a symlink")
        manifest_stub = (self.workspace / ".repo" / "manifest.xml").read_text(
            encoding="utf-8"
        )
        require('<include name="default.xml"' in manifest_stub, "unexpected repo manifest stub")
        project_list = [
            line.strip()
            for line in (self.workspace / ".repo" / "project.list")
            .read_text(encoding="utf-8")
            .splitlines()
            if line.strip()
        ]
        require(
            project_list == ["mount-a", "mount-a2", "mount-b"],
            f"unexpected project.list: {project_list}",
        )

        expected = {
            "mount-a": ("project-a", "a4", "main", None),
            "mount-a2": ("project-a", "a4", "main", None),
            "mount-b": ("project-b", "b4", "main", "refs/heads/main"),
        }
        layout: dict[str, object] = {
            "manifest_xml_sha256": sha256_file(self.workspace / ".repo" / "manifest.xml"),
            "manifest_checked_out_sha256": sha256_file(manifest_checked_out),
            "manifests_git_symlink": os.readlink(manifests_git),
            "project_list": project_list,
            "projects": {},
        }
        object_stores: dict[str, str] = {}
        for mount, (project, commit_key, declared, override_declared) in expected.items():
            mount_dir = self.workspace / mount
            dot_git = mount_dir / ".git"
            require(dot_git.is_symlink(), f"{mount}/.git must be a symlink in Repo layout")
            target = os.readlink(dot_git)
            project_git_dir = (self.workspace / ".repo" / "projects" / f"{mount}.git").resolve()
            require(project_git_dir.is_dir(), f"missing project gitdir {project_git_dir}")
            require(
                (mount_dir / ".git").resolve() == project_git_dir,
                f"{mount}/.git does not resolve to .repo/projects/{mount}.git",
            )
            require((self.workspace / ".repo" / "projects" / f"{mount}.git").is_dir(), "missing raw project dir")
            require(
                not (self.workspace / ".repo" / "projects" / f"{mount}.git" / "commondir").exists(),
                f"{mount} unexpectedly has a commondir file",
            )
            objects_link = self.workspace / ".repo" / "projects" / f"{mount}.git" / "objects"
            require(objects_link.is_symlink(), f"{mount} project objects must be a symlink")
            objects_link_raw = os.readlink(objects_link)
            expected_object_dir = (
                self.workspace / ".repo" / "project-objects" / f"{project}.git" / "objects"
            ).resolve()
            require(
                objects_link.resolve() == expected_object_dir,
                f"{mount} objects symlink resolves to {objects_link.resolve()} != {expected_object_dir}",
            )
            require(expected_object_dir.is_dir(), "missing project-objects store")
            require(
                (self.workspace / ".repo" / "project-objects" / f"{project}.git" / "config").is_file(),
                "missing project-objects config",
            )
            rev_parse = self.git_text(
                [
                    "-C",
                    str(mount_dir),
                    "rev-parse",
                    "--path-format=absolute",
                    "--show-toplevel",
                    "--git-dir",
                    "--git-common-dir",
                    "--absolute-git-dir",
                    "--is-shallow-repository",
                    "--git-path",
                    "objects",
                ],
                label=f"{mount}:rev-parse layout",
            ).splitlines()
            require(len(rev_parse) == 6, f"unexpected rev-parse layout output for {mount}: {rev_parse}")
            toplevel, git_dir, common_dir, absolute_git_dir, is_shallow, git_path_objects = rev_parse
            require(
                Path(toplevel).resolve() == mount_dir.resolve(),
                f"{mount} toplevel mismatch: {toplevel}",
            )
            require(Path(git_dir).resolve() == project_git_dir, f"{mount} git-dir mismatch")
            require(Path(common_dir).resolve() == project_git_dir, f"{mount} common-dir mismatch")
            require(Path(absolute_git_dir).resolve() == project_git_dir, f"{mount} abs git-dir mismatch")
            require(is_shallow == "false", f"{mount} unexpectedly shallow")
            require(
                Path(git_path_objects).resolve() == expected_object_dir,
                f"{mount} git-path objects mismatch: {git_path_objects}",
            )
            actual_commit = self.git_text(
                ["-C", str(mount_dir), "rev-parse", "HEAD"], label=f"{mount}:actual head"
            )
            expected_commit = (
                self.project_a[commit_key] if project == "project-a" else self.project_b[commit_key]
            )
            require(
                actual_commit == expected_commit,
                f"{mount} HEAD {actual_commit} != expected {expected_commit}",
            )
            object_stores[mount] = str(expected_object_dir)
            layout["projects"][mount] = {
                "project_name": project,
                "dot_git_kind": "symlink",
                "dot_git_target": target,
                "project_git_dir": str(project_git_dir),
                "git_dir": str(Path(git_dir).resolve()),
                "git_common_dir": str(Path(common_dir).resolve()),
                "absolute_git_dir": str(Path(absolute_git_dir).resolve()),
                "commondir_file": False,
                "objects_symlink_target": objects_link_raw,
                "objects_realpath": str(expected_object_dir),
                "git_path_objects": str(Path(git_path_objects).resolve()),
                "is_shallow_repository": is_shallow == "true",
                "actual_commit": actual_commit,
                "manifest_declared_revision": declared,
                "local_manifest_override_declared_revision": override_declared,
            }
        require(
            object_stores["mount-a"] == object_stores["mount-a2"],
            "same project project-a did not reuse the project-objects object store",
        )
        require(
            object_stores["mount-a"] != object_stores["mount-b"],
            "distinct projects unexpectedly shared an object store",
        )
        layout["object_store_reuse"] = {
            "shared_project": "project-a",
            "mounts": ["mount-a", "mount-a2"],
            "shared_objects_path": object_stores["mount-a"],
            "distinct_project_b_objects_path": object_stores["mount-b"],
        }
        self.layout = layout
        self.evidence["repo_layout"] = layout

    def build_index(self, label: str) -> tuple[str, dict[str, object], Path]:
        result = self.log.run(
            [str(self.xref), "index", str(self.workspace), "--out", str(self.index), "--json"],
            cwd=self.workdir,
            env=self.base_env(),
            timeout=120,
            label=label,
        )
        summary = json.loads(result.stdout)
        require(not summary.get("noop", False), f"{label}: unexpected noop")
        generation = summary["generation"]
        require(
            re.fullmatch(r"gen-[0-9]+", generation) is not None,
            f"unexpected generation id {generation!r}",
        )
        manifest_path = self.index / "generations" / generation / "manifest.json"
        require(manifest_path.is_file(), f"missing manifest {manifest_path}")
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        require(manifest["generation"] == generation, "manifest generation mismatch")
        return generation, manifest, manifest_path

    @staticmethod
    def repositories(manifest: dict[str, object]) -> dict[str, dict[str, object]]:
        block = manifest["workspace_repositories"]
        require(isinstance(block, dict), "workspace_repositories block missing")
        require(block.get("schema_version") == 1, "bad workspace_repositories schema_version")
        require(block.get("kind") == "openxref-workspace-repositories", "bad block kind")
        require(block.get("mode") == "repo_manifest_mounts", "bad block mode")
        require(
            set(block.keys()) == {"schema_version", "kind", "mode", "repositories"},
            f"unexpected workspace_repositories keys: {sorted(block.keys())}",
        )
        entries = block["repositories"]
        require(isinstance(entries, list) and entries, "empty repositories")
        result = {}
        for entry in entries:
            require(
                set(entry.keys())
                == {"name", "mount", "files", "revision_override", "source_revision"},
                f"unexpected repository entry keys: {sorted(entry.keys())}",
            )
            result[entry["mount"]] = entry
        return result

    def verify_capture(
        self,
        manifest: dict[str, object],
        manifest_path: Path,
        expected_commits: dict[str, str],
        expected_clean: dict[str, bool],
        label: str,
    ) -> dict[str, object]:
        repos = self.repositories(manifest)
        require(
            sorted(repos.keys()) == ["mount-a", "mount-a2", "mount-b"],
            f"{label}: unexpected mounts {sorted(repos.keys())}",
        )
        serialized = json.dumps(manifest["workspace_repositories"], sort_keys=True)
        for forbidden in (str(self.workdir), str(self.workspace), ".repo/project", "objects/info"):
            require(forbidden not in serialized, f"{label}: provenance leaked {forbidden!r}")
        for mount, entry in repos.items():
            commit = expected_commits[mount]
            clean = expected_clean[mount]
            require(entry["name"] in ("project-a", "project-b"), f"{label}: bad project name")
            sr = entry["source_revision"]
            require(
                sr["schema_version"] == 1,
                f"{label}: bad source_revision schema_version for {mount}",
            )
            if mount == "mount-b":
                override = entry["revision_override"]
                require(
                    override
                    == {
                        "source": "local_manifest",
                        "form": "extend_project",
                        "declared_revision": "refs/heads/main",
                    },
                    f"{label}: unexpected revision_override for mount-b: {override}",
                )
            else:
                require(
                    entry["revision_override"] is None,
                    f"{label}: main manifest declaration must not become revision_override for {mount}",
                )
            if clean:
                require(sr["kind"] == "git", f"{label}: {mount} kind != git")
                require(sr["status"] == "clean", f"{label}: {mount} status != clean")
                require(sr["dirty"] is False, f"{label}: {mount} dirty != false")
                require(sr["commit"] == commit, f"{label}: {mount} commit {sr['commit']} != {commit}")
                require(
                    sr["observed_head"] == commit,
                    f"{label}: {mount} observed_head {sr['observed_head']} != {commit}",
                )
                require(
                    sr["commit"] not in ("main", "refs/heads/main"),
                    f"{label}: {mount} commit must be actual OID, not manifest declaration",
                )
                require(re.fullmatch(r"[0-9a-f]{40}", commit) is not None, "fixture commit not 40-hex")
                capture = sr["capture"]
                require(capture["head_before"] == commit, f"{label}: {mount} head_before mismatch")
                require(capture["head_after"] == commit, f"{label}: {mount} head_after mismatch")
                require(capture["head_changed_during_capture"] is False, "head changed during capture")
                require(capture["worktree_changed_during_capture"] is False, "worktree changed during capture")
                require(capture["matched_head_blobs"] == entry["files"], "blob match mismatch")
                require(capture["captured_files"] == entry["files"], "captured files mismatch")
                require(capture["worktree_dirty_count"] == 0, "clean capture has dirty entries")
                require(
                    capture["modified_in_index_count"] == 0
                    and capture["untracked_in_index_count"] == 0,
                    "clean capture has modified/untracked entries",
                )
            else:
                require(sr["kind"] == "git", f"{label}: {mount} kind != git")
                require(sr["status"] == "dirty", f"{label}: {mount} expected dirty, got {sr['status']}")
                require(sr["commit"] is None, f"{label}: {mount} dirty commit must be null")
                require(sr["dirty"] is True, f"{label}: {mount} dirty flag")
                require(sr["observed_head"] == commit, f"{label}: {mount} observed_head mismatch")
                require(sr["capture"]["worktree_dirty_count"] > 0, "dirty capture has no entries")
        manifest_sha = sha256_file(manifest_path)
        return {
            "manifest_path": str(manifest_path),
            "manifest_sha256": manifest_sha,
            "commits": {
                mount: entry["source_revision"]["commit"] for mount, entry in repos.items()
            },
            "observed_heads": {
                mount: entry["source_revision"]["observed_head"] for mount, entry in repos.items()
            },
            "statuses": {
                mount: entry["source_revision"]["status"] for mount, entry in repos.items()
            },
            "files": {mount: entry["files"] for mount, entry in repos.items()},
            "source_root": manifest["root"],
            "source_revision_sha256": sha256_text(
                json.dumps(manifest.get("source_revision"), sort_keys=True)
            ),
        }

    def push_next_commit(self, project: str, label: str, path: str, content: str, message: str) -> str:
        seed = self.workdir / f"seed-{project}"
        write_bytes(seed / path, content.encode("utf-8"))
        commit = self.commit_all(seed, message, f"{project}:{label}")
        self.git_run(["-C", str(seed), "push", "-q", "origin", "main"], label=f"{project}:{label}:push")
        return commit

    def live_commit_in_mount(self, mount: str, path: str, content: str, message: str) -> str:
        mount_dir = self.workspace / mount
        write_bytes(mount_dir / path, content.encode("utf-8"))
        return self.commit_all(mount_dir, message, f"live:{mount}:{label_for(message)}")

    def oracle_entries(
        self, mount_dir: Path, commit: str, rel_path: str, label: str
    ) -> list[dict[str, object]]:
        revs = self.git_text(
            ["-C", str(mount_dir), "rev-list", commit], label=f"oracle rev-list {label}"
        ).splitlines()
        entries: list[dict[str, object]] = []
        for current in revs:
            if not current.strip():
                continue
            changed = self.git_run(
                [
                    "-C",
                    str(mount_dir),
                    "diff-tree",
                    "--no-commit-id",
                    "--name-only",
                    "-r",
                    "-m",
                    "--root",
                    "-z",
                    current,
                    "--",
                    rel_path,
                ],
                label=f"oracle diff-tree {label}",
            ).stdout
            if not changed:
                continue
            raw = self.git_text(
                [
                    "-C",
                    str(mount_dir),
                    "show",
                    "-s",
                    "--format=%H%x00%P%x00%an%x00%ae%x00%at%x00%ct%x00%s",
                    current,
                ],
                label=f"oracle show {label}",
            )
            fields = raw.rstrip("\r\n").split("\x00")
            require(len(fields) == 7, f"unexpected oracle fields: {fields!r}")
            entries.append(
                {
                    "commit": fields[0],
                    "parents": fields[1].split(),
                    "author_name": fields[2],
                    "author_email": fields[3],
                    "author_time": int(fields[4]),
                    "committer_time": int(fields[5]),
                    "subject": fields[6],
                }
            )
        return entries

    def assert_no_path_leak(self, text: str, forbidden: list[Path], label: str) -> None:
        for path in forbidden:
            require(str(path) not in text, f"{label}: response leaked path {path}")
        for marker in (".repo/projects", ".repo/project-objects", "project-objects"):
            require(marker not in text, f"{label}: response leaked Git metadata marker {marker!r}")

    def start_server(
        self,
        name: str,
        snapshot: str | None,
        mappings: list[tuple[str, Path]],
        trace_path: Path,
        index_path: Path | None = None,
    ) -> "Server":
        probe = socket.socket()
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
        probe.close()
        args = [
            str(self.xref),
            "serve",
            "--index",
            str(index_path or self.index),
            "--bind",
            "127.0.0.1",
            "--port",
            str(port),
        ]
        if snapshot is not None:
            args.extend(["--snapshot", snapshot])
        for mount, root in mappings:
            args.extend(["--mount-history-root", f"{mount}={root}"])
        env = self.base_env({"GIT_TRACE": str(trace_path)})
        stdout_path = self.logs / f"{name}.stdout.log"
        stderr_path = self.logs / f"{name}.stderr.log"
        stdout_handle = stdout_path.open("w", encoding="utf-8")
        stderr_handle = stderr_path.open("w", encoding="utf-8")
        self.log.run(
            [self.python, "-c", "pass"],
            cwd=self.workdir,
            env=env,
            timeout=10,
            label=f"server {name}: env trace path {trace_path}",
        )
        proc = subprocess.Popen(
            args,
            cwd=str(self.workdir),
            env=env,
            stdout=stdout_handle,
            stderr=stderr_handle,
            text=True,
        )
        deadline = time.monotonic() + 15.0
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                stdout_handle.close()
                stderr_handle.close()
                raise Failure(
                    f"server {name} exited early ({proc.returncode}):\n"
                    f"{stderr_path.read_text(encoding='utf-8', errors='replace')[-4000:]}"
                )
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=0.25):
                    break
            except OSError:
                time.sleep(0.05)
        else:
            proc.kill()
            stdout_handle.close()
            stderr_handle.close()
            raise Failure(f"server {name} did not listen on port {port}")
        return Server(name, proc, port, args, trace_path, stdout_handle, stderr_handle)

    def http_request(
        self, port: int, method: str, path: str
    ) -> tuple[int, dict[str, str], bytes]:
        connection = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
        try:
            connection.request(method, path, headers={"Accept": "application/json"})
            response = connection.getresponse()
            body = response.read()
            headers = {key.lower(): value for key, value in response.getheaders()}
            return response.status, headers, body
        finally:
            connection.close()

    def mount_history_uri(
        self, pin: str, workspace_path: str, extra: str | None = None
    ) -> str:
        query = (
            "snapshot_id="
            + urllib.parse.quote(pin, safe="")
            + "&path="
            + urllib.parse.quote(workspace_path, safe="")
        )
        if extra:
            query += "&" + extra
        return "/api/v1/file/mount-history?" + query

    def assert_error_response(
        self,
        status: int,
        body: bytes,
        expected_status: int,
        expected_code: str,
        forbidden: list[Path],
        label: str,
    ) -> None:
        require(status == expected_status, f"{label}: status {status} != {expected_status}: {body!r}")
        data = json.loads(body)
        require(
            set(data.keys()) == {"code", "error", "retryable"},
            f"{label}: unexpected error envelope keys {sorted(data.keys())}",
        )
        require(data["code"] == expected_code, f"{label}: code {data['code']} != {expected_code}")
        require(data["retryable"] is False, f"{label}: error must not be retryable")
        require(isinstance(data["error"], str) and data["error"], f"{label}: empty error message")
        require("entries" not in data, f"{label}: error must not contain entries")
        self.assert_no_path_leak(body.decode("utf-8"), forbidden, label)

    def assert_positive_response(
        self,
        status: int,
        body: bytes,
        *,
        expected_snapshot: str,
        expected_mount: str,
        expected_project: str,
        expected_commit: str,
        expected_workspace_path: str,
        expected_relative_path: str,
        forbidden: list[Path],
        label: str,
    ) -> dict[str, object]:
        require(status == 200, f"{label}: status {status}: {body!r}")
        data = json.loads(body)
        require(
            set(data.keys()) == MOUNT_RESPONSE_KEYS,
            f"{label}: response keys {sorted(data.keys())}",
        )
        require(data["snapshot_id"] == expected_snapshot, f"{label}: snapshot_id mismatch")
        require(data["mount"] == expected_mount, f"{label}: mount {data['mount']}")
        require(data["project_name"] == expected_project, f"{label}: project_name {data['project_name']}")
        require(data["recorded_commit"] == expected_commit, f"{label}: recorded_commit mismatch")
        require(data["workspace_path"] == expected_workspace_path, f"{label}: workspace_path mismatch")
        require(data["repo_relative_path"] == expected_relative_path, f"{label}: relative_path mismatch")
        require(data["complete"] is True, f"{label}: history not complete")
        require(data["truncated"] is False, f"{label}: history truncated")
        require(data["shallow"] is False, f"{label}: history shallow")
        require(data["renames_followed"] is False, f"{label}: renames followed")
        require(
            data["incomplete_reasons"] == [],
            f"{label}: unexpected incomplete reasons {data['incomplete_reasons']}",
        )
        self.assert_no_path_leak(body.decode("utf-8"), forbidden, label)
        return data

    def assert_oracle_matches(
        self,
        data: dict[str, object],
        mount_dir: Path,
        commit: str,
        rel_path: str,
        label: str,
    ) -> list[dict[str, object]]:
        oracle = self.oracle_entries(mount_dir, commit, rel_path, label)
        require(
            data["entries"] == oracle,
            f"{label}: HTTP entries do not match independent Git oracle",
        )
        return oracle

    def trace_summary(self, trace_path: Path) -> dict[str, object]:
        text = trace_path.read_text(encoding="utf-8") if trace_path.exists() else ""
        builtin: list[str] = []
        commands: dict[str, int] = {}
        for line in text.splitlines():
            match = re.search(r"trace: built-in: git (.+)$", line)
            if not match:
                continue
            builtin.append(match.group(1))
            tokens = shlex.split(match.group(1))
            if tokens:
                index = 0
                while index < len(tokens) and tokens[index] in (
                    "--no-optional-locks",
                    "--literal-pathspecs",
                    "-C",
                ):
                    if tokens[index] == "-C":
                        index += 2
                    else:
                        index += 1
                if index < len(tokens):
                    commands[tokens[index]] = commands.get(tokens[index], 0) + 1
        forbidden_hits = {
            command: count
            for command, count in commands.items()
            if command in TRACE_FORBIDDEN
        }
        lower = text.lower()
        return {
            "path": str(trace_path),
            "nonempty": bool(text.strip()),
            "builtin_count": len(builtin),
            "commands": commands,
            "forbidden_commands": forbidden_hits,
            "remote_helper_present": "git-remote-" in lower,
            "rev_parse_head_present": "rev-parse head" in lower
            or "rev-parse --verify head" in lower
            or '"rev-parse head"' in lower,
            "builtin_lines": builtin,
        }

    def require_clean_trace(self, trace_path: Path, label: str) -> dict[str, object]:
        summary = self.trace_summary(trace_path)
        require(not summary["nonempty"], f"{label}: rejected requests spawned Git: {summary}")
        return summary

    def require_positive_trace(
        self, trace_path: Path, expected_rev_lists: int, label: str
    ) -> dict[str, object]:
        summary = self.trace_summary(trace_path)
        require(summary["nonempty"], f"{label}: positive queries produced no GIT_TRACE")
        require(
            summary["commands"].get("rev-list") == expected_rev_lists,
            f"{label}: expected {expected_rev_lists} rev-list, got {summary['commands']}",
        )
        require(not summary["forbidden_commands"], f"{label}: forbidden Git commands: {summary}")
        require(not summary["remote_helper_present"], f"{label}: remote helper executed")
        require(not summary["rev_parse_head_present"], f"{label}: live HEAD queried")
        return summary


def label_for(message: str) -> str:
    return re.sub(r"[^A-Za-z0-9]+", "-", message).strip("-").lower()


class Server:
    def __init__(
        self,
        name: str,
        proc: subprocess.Popen[str],
        port: int,
        args: list[str],
        trace_path: Path,
        stdout_handle,
        stderr_handle,
    ) -> None:
        self.name = name
        self.proc = proc
        self.port = port
        self.args = args
        self.trace_path = trace_path
        self.stdout_handle = stdout_handle
        self.stderr_handle = stderr_handle

    def close(self) -> int:
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)
        self.stdout_handle.close()
        self.stderr_handle.close()
        return self.proc.returncode


def run_fixture(args: argparse.Namespace) -> dict[str, object]:
    if not sys.platform.startswith("linux"):
        raise Failure(
            "official Repo split-layout verification requires Linux/POSIX; "
            "Windows/macOS Repo layouts are not covered (see docs/repo-split-layout.md)"
        )
    fixture = Fixture(args)
    git_version_text = fixture.git_text(["--version"], label="git version")
    git_major_minor = parse_git_version(git_version_text)
    require(
        git_major_minor >= (2, 45),
        f"git >= 2.45 required for GIT_NO_LAZY_FETCH (found {git_version_text}); "
        "WSL Ubuntu system git may be older, provide a newer git on PATH",
    )
    fixture.prepare_git_repo_source()
    fixture.record_environment(git_version_text)
    fixture.setup_remotes_and_manifest()
    fixture.run_repo_init_and_sync()
    fixture.inspect_repo_layout()

    # Capture A (clean, pinned manifest declarations vs actual commits).
    gen_a, manifest_a, manifest_path_a = fixture.build_index("xref index A")
    commits_a = {
        "mount-a": fixture.project_a["a4"],
        "mount-a2": fixture.project_a["a4"],
        "mount-b": fixture.project_b["b4"],
    }
    info_a = fixture.verify_capture(
        manifest_a,
        manifest_path_a,
        commits_a,
        {"mount-a": True, "mount-a2": True, "mount-b": True},
        "A",
    )

    # Publish B through the local remotes and a second real repo sync.
    commit_a_b = fixture.push_next_commit(
        "project-a",
        "b5",
        "src/same.c",
        "int shared_fn(void) { return 1111; }\n",
        "project-a: B edit same to 1111",
    )
    commit_b_b = fixture.push_next_commit(
        "project-b",
        "b5",
        "src/same.c",
        "int shared_fn(void) { return 2222; }\n",
        "project-b: B edit same to 2222",
    )
    fixture.repo_run(
        ["sync", "-q", "-j1", "--no-clone-bundle", "--no-tags"],
        "official repo sync B",
    )
    # Both project-a mounts must be at B, while B was published after A.
    for mount in ("mount-a", "mount-a2"):
        require(
            fixture.git_text(["-C", str(fixture.workspace / mount), "rev-parse", "HEAD"])
            == commit_a_b,
            f"{mount} did not advance to B",
        )
    require(
        fixture.git_text(["-C", str(fixture.workspace / "mount-b"), "rev-parse", "HEAD"])
        == commit_b_b,
        "mount-b did not advance to B",
    )
    gen_b, manifest_b, manifest_path_b = fixture.build_index("xref index B")
    require(gen_b != gen_a, "B generation was not newly published")
    info_b = fixture.verify_capture(
        manifest_b,
        manifest_path_b,
        {"mount-a": commit_a_b, "mount-a2": commit_a_b, "mount-b": commit_b_b},
        {"mount-a": True, "mount-a2": True, "mount-b": True},
        "B",
    )

    # Live C advances mount-a/mount-b and makes them dirty; mount-a2 stays clean
    # at B (same shared project-a object store as mount-a, proving live HEAD is
    # not used to substitute fixed A/B pins).
    commit_a_c = fixture.live_commit_in_mount(
        "mount-a",
        "src/same.c",
        "int shared_fn(void) { return 11111; }\n",
        "project-a: live C edit same to 11111",
    )
    commit_b_c = fixture.live_commit_in_mount(
        "mount-b",
        "src/same.c",
        "int shared_fn(void) { return 22222; }\n",
        "project-b: live C edit same to 22222",
    )
    write_text(fixture.workspace / "mount-a" / "src/same.c", "dirty live one\n")
    write_text(fixture.workspace / "mount-b" / "src/same.c", "dirty live two\n")
    write_text(fixture.workspace / "mount-a" / "untracked-live.c", "untracked\n")
    write_text(fixture.workspace / "mount-b" / "untracked-live.c", "untracked\n")
    require(
        fixture.git_text(["-C", str(fixture.workspace / "mount-a2"), "rev-parse", "HEAD"])
        == commit_a_b,
        "mount-a2 live HEAD should remain clean at B",
    )
    gen_c, manifest_c, manifest_path_c = fixture.build_index("xref index C dirty")
    require(gen_c not in (gen_a, gen_b), "C generation was not newly published")
    repos_c = fixture.repositories(manifest_c)
    require(repos_c["mount-a"]["source_revision"]["status"] == "dirty", "C mount-a not dirty")
    require(repos_c["mount-a2"]["source_revision"]["status"] == "clean", "C mount-a2 not clean")
    require(repos_c["mount-a2"]["source_revision"]["commit"] == commit_a_b, "C mount-a2 commit mismatch")
    require(repos_c["mount-b"]["source_revision"]["status"] == "dirty", "C mount-b not dirty")
    info_c = {
        "generation": gen_c,
        "manifest_sha256": sha256_file(manifest_path_c),
        "commits": {
            mount: entry["source_revision"]["commit"] for mount, entry in repos_c.items()
        },
        "observed_heads": {
            mount: entry["source_revision"]["observed_head"] for mount, entry in repos_c.items()
        },
        "statuses": {
            mount: entry["source_revision"]["status"] for mount, entry in repos_c.items()
        },
    }

    # Separate same-OID alternate checkout outside the workspace (clone remote
    # project-a then detach at A's exact commit).
    alt = fixture.workdir / "alternate-mount-a"
    fixture.git_run(
        ["clone", "-q", str(fixture.remotes / "project-a"), str(alt)],
        label="alternate checkout clone",
    )
    fixture.git_run(
        ["-C", str(alt), "checkout", "-q", "--detach", fixture.project_a["a4"]],
        label="alternate checkout detach A OID",
    )
    require(
        fixture.git_text(["-C", str(alt), "rev-parse", "HEAD"]) == fixture.project_a["a4"],
        "alternate checkout does not have A OID",
    )

    # Tiny separate non-Git manifest fixture for the typed unknown-provenance
    # negative (an official Repo project checkout is always Git).
    unknown_ws = fixture.workdir / "unknown-workspace"
    write_text(
        unknown_ws / ".repo/manifest.xml",
        '<manifest><project name="vendor/project" path="vendor/non-git"/></manifest>\n',
    )
    write_text(
        unknown_ws / "vendor/non-git/src/vendor.c",
        "int vendor(void) { return 0; }\n",
    )
    unknown_index = fixture.workdir / "unknown-index"
    unknown_result = fixture.log.run(
        [
            str(fixture.xref),
            "index",
            str(unknown_ws),
            "--out",
            str(unknown_index),
            "--json",
        ],
        cwd=fixture.workdir,
        env=fixture.base_env(),
        timeout=120,
        label="xref index unknown fixture",
    )
    unknown_summary = json.loads(unknown_result.stdout)
    gen_unknown = unknown_summary["generation"]
    unknown_manifest = json.loads(
        (
            unknown_index
            / "generations"
            / gen_unknown
            / "manifest.json"
        ).read_text(encoding="utf-8")
    )
    unknown_repos = fixture.repositories(unknown_manifest)
    require(
        unknown_repos["vendor/non-git"]["source_revision"]["kind"] == "directory"
        and unknown_repos["vendor/non-git"]["source_revision"]["status"] == "unknown",
        "unknown fixture provenance is not directory/unknown",
    )

    forbidden = [
        fixture.workdir,
        fixture.workspace,
        fixture.index,
        fixture.remotes,
        alt,
        unknown_ws,
        unknown_index,
        fixture.repo_source,
    ]
    all_mappings = [
        ("mount-a", fixture.workspace / "mount-a"),
        ("mount-a2", fixture.workspace / "mount-a2"),
        ("mount-b", fixture.workspace / "mount-b"),
    ]

    # Read-only fingerprints before any server/oracle query phase.
    fingerprint_roots = {
        "workspace": fixture.workspace,
        "index": fixture.index,
        "remotes": fixture.remotes,
        "alternate": alt,
        "unknown_workspace": unknown_ws,
        "unknown_index": unknown_index,
    }
    runtime_index_names = {"index", "unknown_index"}
    fingerprints_before = {
        name: aggregate_fingerprint(
            path, ignore_runtime_index_bookkeeping=name in runtime_index_names
        )
        for name, path in fingerprint_roots.items()
    }
    manifest_a_sha_before = sha256_file(manifest_path_a)
    manifest_b_sha_before = sha256_file(manifest_path_b)
    manifest_c_sha_before = sha256_file(manifest_path_c)
    current_before = (fixture.index / "CURRENT").read_text(encoding="utf-8").strip()
    require(current_before == gen_c, "CURRENT is not C")

    evidence_queries: dict[str, object] = {}
    evidence_traces: dict[str, object] = {}

    # Phase A: fixed A pin after B publish and live dirty C.
    trace_a = fixture.logs / "trace-a.log"
    server_a = fixture.start_server("a", gen_a, all_mappings, trace_a)
    try:
        rejects: list[dict[str, object]] = []
        for pin, path, status, code in [
            (gen_b, "mount-a/src/same.c", 409, "snapshot_mismatch"),
            (gen_c, "mount-a/src/same.c", 409, "snapshot_mismatch"),
            ("wrong-pin", "mount-a/src/same.c", 409, "snapshot_mismatch"),
            (gen_a, "mount-a/../escape.c", 400, "bad_request"),
            (gen_a, "loose.c", 404, "not_found"),
            (gen_a, "mount-a/skipped.bin", 404, "mount_file_uncaptured"),
            (gen_a, "mount-a/src/missing.c", 404, "mount_file_uncaptured"),
        ]:
            uri = fixture.mount_history_uri(pin, path)
            status_code, _headers, body = fixture.http_request(server_a.port, "GET", uri)
            fixture.assert_error_response(
                status_code, body, status, code, forbidden, f"A reject {pin} {path}"
            )
            rejects.append({"pin": pin, "path": path, "status": status_code, "code": code})
        status_code, _headers, body = fixture.http_request(
            server_a.port,
            "GET",
            fixture.mount_history_uri(gen_a, "mount-a/src/same.c", "root=/tmp/other"),
        )
        fixture.assert_error_response(status_code, body, 400, "bad_request", forbidden, "A reject extra query")
        rejects.append({"query": "root=/tmp/other", "status": status_code, "code": "bad_request"})
        status_code, headers, body = fixture.http_request(
            server_a.port, "HEAD", fixture.mount_history_uri(gen_a, "mount-a/src/same.c")
        )
        require(status_code == 405 and headers.get("allow") == "GET" and body == b"", "A HEAD 405 failed")
        rejects.append({"method": "HEAD", "status": status_code, "code": "method_not_allowed"})
        evidence_traces["a_rejections"] = fixture.require_clean_trace(trace_a, "A rejections")

        positives_a: list[dict[str, object]] = []
        positive_specs_a = [
            ("mount-a", "mount-a/src/same.c", "src/same.c", "project-a", commits_a["mount-a"]),
            ("mount-a2", "mount-a2/src/same.c", "src/same.c", "project-a", commits_a["mount-a2"]),
            ("mount-b", "mount-b/src/same.c", "src/same.c", "project-b", commits_a["mount-b"]),
            (
                "mount-a",
                "mount-a/src/\u4e2d\u6587 \u7a7a\u683c+a%b.c",
                "src/\u4e2d\u6587 \u7a7a\u683c+a%b.c",
                "project-a",
                commits_a["mount-a"],
            ),
        ]
        for mount, ws_path, rel_path, project, expected_commit in positive_specs_a:
            status_code, _headers, body = fixture.http_request(
                server_a.port, "GET", fixture.mount_history_uri(gen_a, ws_path)
            )
            data = fixture.assert_positive_response(
                status_code,
                body,
                expected_snapshot=gen_a,
                expected_mount=mount,
                expected_project=project,
                expected_commit=expected_commit,
                expected_workspace_path=ws_path,
                expected_relative_path=rel_path,
                forbidden=forbidden,
                label=f"A {mount} {ws_path}",
            )
            oracle = fixture.assert_oracle_matches(
                data, fixture.workspace / mount, expected_commit, rel_path, f"A {mount}"
            )
            require(
                all(entry["commit"] not in (commit_a_b, commit_b_b, commit_a_c, commit_b_c) for entry in oracle),
                f"A {mount}: oracle unexpectedly contains B/C commit",
            )
            positives_a.append(
                {
                    "mount": mount,
                    "workspace_path": ws_path,
                    "snapshot_id": data["snapshot_id"],
                    "project_name": data["project_name"],
                    "recorded_commit": data["recorded_commit"],
                    "entry_commits": [entry["commit"] for entry in data["entries"]],
                    "matches_git_oracle": True,
                }
            )
        # Same project/project-object store reuse: both mounts return the same
        # commit/history but retain distinct mount identities and workspace paths.
        require(
            positives_a[0]["entry_commits"] == positives_a[1]["entry_commits"],
            "same project shared object store check failed",
        )
        require(
            positives_a[0]["recorded_commit"] == positives_a[1]["recorded_commit"],
            "same project mount identities must still map to actual A commit",
        )
        require(
            positives_a[0]["mount"] != positives_a[1]["mount"],
            "mount identities must not be confused",
        )
        require(
            positives_a[2]["recorded_commit"] != positives_a[0]["recorded_commit"],
            "same relative path across distinct projects must not be confused",
        )
        require(
            positives_a[2]["entry_commits"] != positives_a[0]["entry_commits"],
            "distinct project histories must not mix",
        )
        evidence_traces["a_positives"] = fixture.require_positive_trace(
            trace_a, len(positive_specs_a), "A positives"
        )
        evidence_queries["a"] = {
            "snapshot": gen_a,
            "rejections": rejects,
            "positives": positives_a,
        }
    finally:
        server_a.close()

    # Phase B: fixed B pin while live worktrees are dirty C.
    trace_b = fixture.logs / "trace-b.log"
    server_b = fixture.start_server("b", gen_b, all_mappings, trace_b)
    try:
        rejects_b: list[dict[str, object]] = []
        for pin, path, status, code in [
            (gen_a, "mount-a/src/same.c", 409, "snapshot_mismatch"),
            (gen_c, "mount-a/src/same.c", 409, "snapshot_mismatch"),
            (gen_b, "mount-a/../escape.c", 400, "bad_request"),
            (gen_b, "mount-a/skipped.bin", 404, "mount_file_uncaptured"),
        ]:
            uri = fixture.mount_history_uri(pin, path)
            status_code, _headers, body = fixture.http_request(server_b.port, "GET", uri)
            fixture.assert_error_response(
                status_code, body, status, code, forbidden, f"B reject {pin} {path}"
            )
            rejects_b.append({"pin": pin, "path": path, "status": status_code, "code": code})
        evidence_traces["b_rejections"] = fixture.require_clean_trace(trace_b, "B rejections")

        positives_b: list[dict[str, object]] = []
        for mount, ws_path, rel_path, project, expected_commit in [
            ("mount-a", "mount-a/src/same.c", "src/same.c", "project-a", commit_a_b),
            ("mount-a2", "mount-a2/src/same.c", "src/same.c", "project-a", commit_a_b),
            ("mount-b", "mount-b/src/same.c", "src/same.c", "project-b", commit_b_b),
        ]:
            status_code, _headers, body = fixture.http_request(
                server_b.port, "GET", fixture.mount_history_uri(gen_b, ws_path)
            )
            data = fixture.assert_positive_response(
                status_code,
                body,
                expected_snapshot=gen_b,
                expected_mount=mount,
                expected_project=project,
                expected_commit=expected_commit,
                expected_workspace_path=ws_path,
                expected_relative_path=rel_path,
                forbidden=forbidden,
                label=f"B {mount} {ws_path}",
            )
            oracle = fixture.assert_oracle_matches(
                data, fixture.workspace / mount, expected_commit, rel_path, f"B {mount}"
            )
            require(
                all(entry["commit"] not in (commit_a_c, commit_b_c) for entry in oracle),
                f"B {mount}: oracle unexpectedly contains live C commit",
            )
            require(
                any(entry["commit"] == expected_commit for entry in oracle),
                f"B {mount}: oracle does not contain B commit",
            )
            positives_b.append(
                {
                    "mount": mount,
                    "workspace_path": ws_path,
                    "snapshot_id": data["snapshot_id"],
                    "recorded_commit": data["recorded_commit"],
                    "entry_commits": [entry["commit"] for entry in data["entries"]],
                    "matches_git_oracle": True,
                }
            )
        evidence_traces["b_positives"] = fixture.require_positive_trace(
            trace_b, 3, "B positives"
        )
        evidence_queries["b"] = {
            "snapshot": gen_b,
            "rejections": rejects_b,
            "positives": positives_b,
        }
    finally:
        server_b.close()

    # Phase C: CURRENT=C; dirty mounts fail closed, clean mount-a2 at B works.
    trace_c = fixture.logs / "trace-c.log"
    server_c = fixture.start_server("c", None, all_mappings, trace_c)
    try:
        rejects_c: list[dict[str, object]] = []
        for pin, path in [
            (gen_c, "mount-a/src/same.c"),
            (gen_c, "mount-b/src/same.c"),
        ]:
            status_code, _headers, body = fixture.http_request(
                server_c.port, "GET", fixture.mount_history_uri(pin, path)
            )
            fixture.assert_error_response(
                status_code,
                body,
                409,
                "mount_file_provenance_unavailable",
                forbidden,
                f"C dirty reject {path}",
            )
            rejects_c.append(
                {
                    "pin": pin,
                    "path": path,
                    "status": status_code,
                    "code": "mount_file_provenance_unavailable",
                }
            )
        status_code, _headers, body = fixture.http_request(
            server_c.port, "GET", fixture.mount_history_uri(gen_a, "mount-a2/src/same.c")
        )
        fixture.assert_error_response(
            status_code, body, 409, "snapshot_mismatch", forbidden, "C old pin reject"
        )
        rejects_c.append({"pin": gen_a, "status": status_code, "code": "snapshot_mismatch"})
        evidence_traces["c_rejections"] = fixture.require_clean_trace(trace_c, "C rejections")
        status_code, _headers, body = fixture.http_request(
            server_c.port, "GET", fixture.mount_history_uri(gen_c, "mount-a2/src/same.c")
        )
        data = fixture.assert_positive_response(
            status_code,
            body,
            expected_snapshot=gen_c,
            expected_mount="mount-a2",
            expected_project="project-a",
            expected_commit=commit_a_b,
            expected_workspace_path="mount-a2/src/same.c",
            expected_relative_path="src/same.c",
            forbidden=forbidden,
            label="C mount-a2 clean",
        )
        fixture.assert_oracle_matches(
            data, fixture.workspace / "mount-a2", commit_a_b, "src/same.c", "C mount-a2"
        )
        evidence_traces["c_positives"] = fixture.require_positive_trace(trace_c, 1, "C positives")
        evidence_queries["c"] = {
            "snapshot": gen_c,
            "rejections": rejects_c,
            "positives": [
                {
                    "mount": "mount-a2",
                    "workspace_path": "mount-a2/src/same.c",
                    "snapshot_id": data["snapshot_id"],
                    "recorded_commit": data["recorded_commit"],
                    "entry_commits": [entry["commit"] for entry in data["entries"]],
                    "matches_git_oracle": True,
                }
            ],
        }
    finally:
        server_c.close()

    # Same-OID alternate checkout / wrong mount root / external metadata root:
    # every request must reject before Git.
    trace_wrong = fixture.logs / "trace-wrong-root.log"
    wrong_mappings = [
        ("mount-a", alt),  # same OID as A mount-a, different root
        ("mount-a2", fixture.workspace / "mount-a"),  # same project/OID sibling root
        ("mount-b", fixture.workspace / ".repo" / "project-objects" / "project-b.git"),
    ]
    server_wrong = fixture.start_server("wrong-root", gen_a, wrong_mappings, trace_wrong)
    try:
        rejects_wrong: list[dict[str, object]] = []
        for mount in ("mount-a", "mount-a2", "mount-b"):
            path = f"{mount}/src/same.c"
            status_code, _headers, body = fixture.http_request(
                server_wrong.port, "GET", fixture.mount_history_uri(gen_a, path)
            )
            fixture.assert_error_response(
                status_code,
                body,
                409,
                "mount_file_authorization_unavailable",
                forbidden,
                f"wrong root {mount}",
            )
            rejects_wrong.append(
                {
                    "mount": mount,
                    "status": status_code,
                    "code": "mount_file_authorization_unavailable",
                }
            )
        evidence_traces["wrong_root_rejections"] = fixture.require_clean_trace(
            trace_wrong, "wrong-root rejections"
        )
        evidence_queries["wrong_root"] = {
            "snapshot": gen_a,
            "same_oid_alternate": str(alt),
            "rejections": rejects_wrong,
        }
    finally:
        server_wrong.close()

    # Missing operator mapping for mount-a.
    trace_missing = fixture.logs / "trace-missing-mapping.log"
    server_missing = fixture.start_server(
        "missing-mapping",
        gen_a,
        [("mount-b", fixture.workspace / "mount-b")],
        trace_missing,
    )
    try:
        status_code, _headers, body = fixture.http_request(
            server_missing.port,
            "GET",
            fixture.mount_history_uri(gen_a, "mount-a/src/same.c"),
        )
        fixture.assert_error_response(
            status_code,
            body,
            409,
            "mount_file_authorization_unavailable",
            forbidden,
            "missing mapping mount-a",
        )
        evidence_traces["missing_mapping_rejections"] = fixture.require_clean_trace(
            trace_missing, "missing-mapping rejections"
        )
        evidence_queries["missing_mapping"] = {
            "snapshot": gen_a,
            "status": status_code,
            "code": "mount_file_authorization_unavailable",
        }
    finally:
        server_missing.close()

    # External Git metadata directory (actual split gitdir) as root must also
    # be rejected as not the fixed captured mount root, before Git runs.
    trace_metadata = fixture.logs / "trace-metadata-root.log"
    server_metadata = fixture.start_server(
        "metadata-root",
        gen_a,
        [("mount-a", fixture.workspace / ".repo" / "projects" / "mount-a.git")],
        trace_metadata,
    )
    try:
        status_code, _headers, body = fixture.http_request(
            server_metadata.port,
            "GET",
            fixture.mount_history_uri(gen_a, "mount-a/src/same.c"),
        )
        fixture.assert_error_response(
            status_code,
            body,
            409,
            "mount_file_authorization_unavailable",
            forbidden,
            "metadata root mount-a",
        )
        evidence_traces["metadata_root_rejections"] = fixture.require_clean_trace(
            trace_metadata, "metadata-root rejections"
        )
        evidence_queries["metadata_root"] = {
            "snapshot": gen_a,
            "status": status_code,
            "code": "mount_file_authorization_unavailable",
        }
    finally:
        server_metadata.close()

    # Tiny unknown-provenance (non-Git manifest mount) negative.
    trace_unknown = fixture.logs / "trace-unknown.log"
    server_unknown = fixture.start_server(
        "unknown",
        gen_unknown,
        [("vendor/non-git", unknown_ws / "vendor/non-git")],
        trace_unknown,
        index_path=unknown_index,
    )
    try:
        unknown_forbidden = forbidden + [unknown_ws, unknown_index]
        status_code, _headers, body = fixture.http_request(
            server_unknown.port,
            "GET",
            fixture.mount_history_uri(gen_unknown, "vendor/non-git/src/vendor.c"),
        )
        fixture.assert_error_response(
            status_code,
            body,
            409,
            "mount_file_provenance_unavailable",
            unknown_forbidden,
            "unknown provenance",
        )
        evidence_traces["unknown_rejections"] = fixture.require_clean_trace(
            trace_unknown, "unknown-provenance rejections"
        )
        evidence_queries["unknown"] = {
            "snapshot": gen_unknown,
            "status": status_code,
            "code": "mount_file_provenance_unavailable",
        }
    finally:
        server_unknown.close()

    # Prove A's original commit/blob survived B publish and live C/dirties.
    expected_blobs = {
        "a4_same": (fixture.workspace / "mount-a", "a4", fixture.project_a["a4"], "int shared_fn(void) { return 111; }"),
        "b4_same": (fixture.workspace / "mount-b", "b4", fixture.project_b["b4"], "int shared_fn(void) { return 222; }"),
        "b5_same": (fixture.workspace / "mount-b", "b5", commit_b_b, "int shared_fn(void) { return 2222; }"),
    }
    blob_evidence: dict[str, object] = {}
    for label, (repo, _commit_label, commit, expected) in expected_blobs.items():
        content = fixture.git_text(
            ["-C", str(repo), "show", f"{commit}:src/same.c"],
            label=f"blob oracle {label}",
        )
        require(content == expected, f"blob oracle {label} mismatch: {content!r}")
        blob_evidence[label] = {
            "commit": commit,
            "blob_oid": fixture.git_text(
                ["-C", str(repo), "rev-parse", f"{commit}:src/same.c"],
                label=f"blob oid {label}",
            ),
            "content_sha256": sha256_text(content + "\n"),
            "unchanged": True,
        }

    fingerprints_after = {
        name: aggregate_fingerprint(
            path, ignore_runtime_index_bookkeeping=name in runtime_index_names
        )
        for name, path in fingerprint_roots.items()
    }
    require(
        fingerprints_after == fingerprints_before,
        f"read-only fingerprints changed:\nbefore={fingerprints_before}\nafter={fingerprints_after}",
    )
    require(
        sha256_file(manifest_path_a) == manifest_a_sha_before,
        "A generation manifest changed",
    )
    require(
        sha256_file(manifest_path_b) == manifest_b_sha_before,
        "B generation manifest changed",
    )
    require(
        sha256_file(manifest_path_c) == manifest_c_sha_before,
        "C generation manifest changed",
    )
    require(
        (fixture.index / "CURRENT").read_text(encoding="utf-8").strip() == current_before,
        "CURRENT changed during queries",
    )
    for mount in ("mount-a", "mount-a2", "mount-b"):
        project_git = fixture.workspace / ".repo" / "projects" / f"{mount}.git"
        require(
            not (project_git / "index.lock").exists(),
            f"{mount} index.lock exists after queries",
        )

    fixture.evidence["generations"] = {
        "a": {"generation": gen_a, **info_a},
        "b": {"generation": gen_b, **info_b},
        "c": info_c,
        "unknown_fixture": {
            "generation": gen_unknown,
            "manifest_sha256": sha256_file(
                unknown_index / "generations" / gen_unknown / "manifest.json"
            ),
        },
    }
    fixture.evidence["live_state_after_b"] = {
        "mount-a_commit_c": commit_a_c,
        "mount-b_commit_c": commit_b_c,
        "mount-a2_live_head": commit_a_b,
        "mount-a_dirty": True,
        "mount-b_dirty": True,
        "mount-a2_clean": True,
    }
    fixture.evidence["queries"] = evidence_queries
    fixture.evidence["git_traces"] = evidence_traces
    fixture.evidence["blob_oracle"] = blob_evidence
    fixture.evidence["read_only_evidence"] = {
        "fingerprints_before": fingerprints_before,
        "fingerprints_after": fingerprints_after,
        "fingerprints_equal": fingerprints_after == fingerprints_before,
        "generation_manifest_sha256": {
            "a": manifest_a_sha_before,
            "b": manifest_b_sha_before,
            "c": manifest_c_sha_before,
        },
        "current_before": current_before,
        "current_after": (fixture.index / "CURRENT").read_text(encoding="utf-8").strip(),
        "index_lock_absent": True,
        "excluded_runtime_bookkeeping": [
            ".reader-leases",
            "*-wal",
            "*-shm (SearcherPool read-only open bookkeeping, same convention as #262 tests)"
        ],
        "semantic_index_and_current_unchanged": True,
    }
    fixture.evidence["scope"] = {
        "official_git_repo": "Linux real official git-repo v2.75 init/sync split layout",
        "separate_git_dir": "portable Rust integration test crates/xref-index/tests/git_mount_history_split_gitdir.rs",
        "not_covered_repo_combinations": [
            "Repo shallow/promisor/partial-clone (covered by existing standalone #261 tests only)",
            "Repo missing-object mutation (covered by existing standalone #261 tests only)",
            "Windows/macOS official Repo split layout",
            "AOSP full tree, Soong, deployment, all git worktree modes",
        ],
    }
    fixture.evidence["workdir"] = str(fixture.workdir)
    fixture.evidence["commands_count"] = len(fixture.log.entries)
    evidence_path = fixture.workdir / "evidence.json"
    evidence_path.write_text(json.dumps(fixture.evidence, indent=2, sort_keys=True), encoding="utf-8")
    (fixture.workdir / "commands.json").write_text(
        json.dumps(fixture.log.entries, indent=2, sort_keys=True), encoding="utf-8"
    )
    evidence = fixture.evidence
    if args.evidence_out:
        out = Path(args.evidence_out)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(evidence, indent=2, sort_keys=True), encoding="utf-8")
    result = {
        "ok": True,
        "workdir": str(fixture.workdir),
        "evidence_path": str(evidence_path),
        "commands_path": str(fixture.workdir / "commands.json"),
        "repo": evidence["environment"]["official_git_repo"],
        "layout": evidence["repo_layout"],
        "generations": {
            key: {
                "generation": value.get("generation"),
                "commits": value.get("commits"),
                "statuses": value.get("statuses"),
                "manifest_sha256": value.get("manifest_sha256"),
            }
            for key, value in evidence["generations"].items()
        },
        "live_state_after_b": evidence["live_state_after_b"],
        "queries": evidence["queries"],
        "git_traces": {
            key: {
                "nonempty": value["nonempty"],
                "commands": value["commands"],
                "forbidden_commands": value["forbidden_commands"],
            }
            for key, value in evidence["git_traces"].items()
        },
        "blob_oracle": evidence["blob_oracle"],
        "read_only_evidence": evidence["read_only_evidence"],
        "scope": evidence["scope"],
    }
    return result


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--xref", required=True, help="path to built xref CLI binary")
    parser.add_argument(
        "--workdir",
        help="new/empty working directory (default: fresh tempfile.mkdtemp under TMPDIR)",
    )
    parser.add_argument(
        "--git-repo-source",
        help="optional local checkout of official git-repo already at the pinned commit/tag",
    )
    parser.add_argument("--git-repo-url", default=REPO_URL)
    parser.add_argument("--repo-tag", default=REPO_TAG)
    parser.add_argument("--repo-commit", default=REPO_COMMIT)
    parser.add_argument("--evidence-out", help="also write the JSON evidence to this path")
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    try:
        result = run_fixture(args)
    except Failure as error:
        print(f"FAILED: {error}", file=sys.stderr)
        return 1
    print(json.dumps(result, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
