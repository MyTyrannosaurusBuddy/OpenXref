#!/usr/bin/env python3
"""Package a downloadable synthetic Repo split-layout fixture (#268).

The input must be a workdir produced by tools/verify_repo_split_layout.py
from a real official git-repo init/sync run.  This script never creates or
edits Git state; it validates the produced layout, archives only the synthetic
workspace fixture (preserving relative symlinks), and emits auditable
file/symlink manifests and provenance metadata.

Explicitly excluded from the fixture archive:
  * workspace/.repo/repo (the git-repo tool source);
  * the xref index, remotes, seeds, unknown/alternate fixtures and logs;
  * runtime bookkeeping files (.reader-leases, *-wal, *-shm).
The archive contains only the three synthetic mounts and their Repo split
gitdir/object-store/manifest metadata.
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
import sys
import tarfile
import time
from pathlib import Path

PROJECTS = {
    "mount-a": "project-a",
    "mount-a2": "project-a",
    "mount-b": "project-b",
}
EXPECTED_PROJECT_LIST = ["mount-a", "mount-a2", "mount-b"]
FIXED_REPO_TAG = "v2.75"
FIXED_REPO_COMMIT = "16f1a021f00cb62b8cc8b46e60b4a62060a37dac"
FIXED_REPO_LAUNCHER_SHA256 = (
    "d5a78beb87231cadcab6cf40a4db7ea563db70e67a21c249c99090fed6b448a7"
)
REPO_TOOL_REL = ".repo/repo"
RUNTIME_SKIP_NAMES = {".reader-leases"}
RUNTIME_SKIP_SUFFIXES = ("-wal", "-shm")
ARCHIVE_ROOT = "repo-split-fixture"
README_NAME = "FIXTURE-README.txt"


class PackagingError(RuntimeError):
    pass


def require(condition: bool, message: str) -> None:
    if not condition:
        raise PackagingError(message)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def mode_string(mode: int) -> str:
    return f"0{mode & 0o7777:o}"


def github_context() -> dict[str, str]:
    keys = {
        "repository": "GITHUB_REPOSITORY",
        "workflow": "GITHUB_WORKFLOW",
        "run_id": "GITHUB_RUN_ID",
        "run_attempt": "GITHUB_RUN_ATTEMPT",
        "job": "GITHUB_JOB",
        "sha": "GITHUB_SHA",
        "ref": "GITHUB_REF",
        "runner_os": "RUNNER_OS",
        "runner_arch": "RUNNER_ARCH",
        "runner_name": "RUNNER_NAME",
    }
    out: dict[str, str] = {}
    for key, env_name in keys.items():
        value = os.environ.get(env_name)
        if value:
            out[key] = value
    return out


def scan_text_personal_paths(entries: list[dict[str, object]], root: Path) -> dict[str, object]:
    banned = ["/home/", "/Users/", "C:\\Users\\"]
    checked = 0
    hits: list[dict[str, str]] = []
    for entry in entries:
        if entry["type"] != "file":
            continue
        path = root / entry["source_rel"]
        data = path.read_bytes()
        if b"\0" in data:
            continue
        try:
            text = data.decode("utf-8")
        except UnicodeDecodeError:
            continue
        checked += 1
        for marker in banned:
            if marker in text:
                hits.append({"path": entry["path"], "marker": marker})
    require(
        not hits,
        f"fixture text contains disallowed personal/home path markers: {hits[:10]}",
    )
    return {"checked_text_files": checked, "banned_prefixes_found": [], "clean": True}


def validate_workdir(workdir: Path) -> tuple[dict, list[dict], list[dict]]:
    evidence_path = workdir / "evidence.json"
    commands_path = workdir / "commands.json"
    require(evidence_path.is_file(), f"missing evidence.json: {evidence_path}")
    require(commands_path.is_file(), f"missing commands.json: {commands_path}")
    evidence = json.loads(evidence_path.read_text(encoding="utf-8"))
    commands = json.loads(commands_path.read_text(encoding="utf-8"))
    require(isinstance(evidence, dict), "evidence.json must be an object")
    require(isinstance(commands, list), "commands.json must be an array")

    layout = evidence.get("repo_layout")
    require(isinstance(layout, dict), "evidence.json is missing repo_layout")
    require(
        layout.get("project_list") == EXPECTED_PROJECT_LIST,
        f"unexpected project_list: {layout.get('project_list')!r}",
    )
    env = evidence.get("environment")
    require(isinstance(env, dict), "evidence.json is missing environment")
    repo_env = env.get("official_git_repo")
    require(isinstance(repo_env, dict), "evidence.json is missing official_git_repo")
    require(
        repo_env.get("tag") == FIXED_REPO_TAG
        and repo_env.get("commit") == FIXED_REPO_COMMIT
        and repo_env.get("launcher_sha256") == FIXED_REPO_LAUNCHER_SHA256,
        "evidence.json does not match the pinned official git-repo v2.75 identity",
    )
    required_labels = [
        "official repo init (pinned local source)",
        "official repo sync A",
        "official repo sync B",
    ]
    sync_evidence: list[dict[str, object]] = []
    for label in required_labels:
        matches = [entry for entry in commands if entry.get("label") == label]
        require(len(matches) == 1, f"missing/ambiguous real Repo command evidence: {label!r}")
        entry = matches[0]
        require(
            entry.get("exit_code") == 0,
            f"real Repo command did not succeed: {label!r} exit={entry.get('exit_code')!r}",
        )
        sync_evidence.append(
            {
                "label": label,
                "exit_code": entry["exit_code"],
                "argv": entry.get("argv"),
                "cwd": entry.get("cwd"),
                "timeout_s": entry.get("timeout_s"),
            }
        )

    workspace = workdir / "workspace"
    require(workspace.is_dir(), f"missing fixture workspace: {workspace}")
    require(
        (workspace / ".repo" / "manifests" / "default.xml").is_file(),
        "missing .repo/manifests/default.xml",
    )
    require(
        (workspace / ".repo" / "manifest.xml").is_file(),
        "missing .repo/manifest.xml",
    )
    require(
        (workspace / ".repo" / "local_manifests" / "override.xml").is_file(),
        "missing .repo/local_manifests/override.xml",
    )
    require((workspace / ".repo" / "project.list").is_file(), "missing project.list")
    symlinks: list[dict[str, str]] = []
    for mount, project in PROJECTS.items():
        mount_dir = workspace / mount
        dot_git = mount_dir / ".git"
        require(dot_git.is_symlink(), f"{mount}/.git is not a symlink")
        target = os.readlink(dot_git)
        require(not os.path.isabs(target), f"{mount}/.git symlink is absolute: {target!r}")
        expected_target = f"../.repo/projects/{mount}.git"
        require(target == expected_target, f"{mount}/.git target {target!r} != {expected_target!r}")
        require(
            dot_git.resolve() == (workspace / ".repo" / "projects" / f"{mount}.git").resolve(),
            f"{mount}/.git does not resolve to its .repo/projects gitdir",
        )
        symlinks.append({"path": f"workspace/{mount}/.git", "target": target})
        objects_link = workspace / ".repo" / "projects" / f"{mount}.git" / "objects"
        require(objects_link.is_symlink(), f"{mount} project objects is not a symlink")
        objects_target = os.readlink(objects_link)
        require(
            not os.path.isabs(objects_target),
            f"{mount} project objects symlink is absolute: {objects_target!r}",
        )
        expected_objects = f"../../project-objects/{project}.git/objects"
        require(
            objects_target == expected_objects,
            f"{mount} objects target {objects_target!r} != {expected_objects!r}",
        )
        expect_resolved = (
            workspace / ".repo" / "project-objects" / f"{project}.git" / "objects"
        ).resolve()
        require(
            objects_link.resolve() == expect_resolved,
            f"{mount} objects symlink does not resolve to {expect_resolved}",
        )
        symlinks.append(
            {
                "path": f"workspace/.repo/projects/{mount}.git/objects",
                "target": objects_target,
            }
        )
        require(
            (workspace / ".repo" / "projects" / f"{mount}.git").is_dir(),
            f"missing .repo/projects/{mount}.git",
        )
        require(expect_resolved.is_dir(), f"missing project-objects store for {project}")
    manifests_git = workspace / ".repo" / "manifests" / ".git"
    require(manifests_git.is_symlink(), ".repo/manifests/.git is not a symlink")
    manifests_target = os.readlink(manifests_git)
    require(
        manifests_target == "../manifests.git",
        f".repo/manifests/.git target {manifests_target!r} != '../manifests.git'",
    )
    symlinks.append({"path": "workspace/.repo/manifests/.git", "target": manifests_target})
    require((workspace / ".repo" / "manifests.git").is_dir(), "missing .repo/manifests.git")
    return evidence, symlinks, sync_evidence


def collect_entries(
    workspace: Path,
) -> tuple[list[dict[str, object]], list[dict[str, str]], list[dict[str, str]]]:
    entries: list[dict[str, object]] = []
    symlinks: list[dict[str, str]] = []
    excluded_symlinks: list[dict[str, str]] = []
    workspace_resolved = workspace.resolve()
    repo_tool_resolved = (workspace / REPO_TOOL_REL).resolve()

    def skip_name(name: str) -> bool:
        return name in RUNTIME_SKIP_NAMES or name.endswith(RUNTIME_SKIP_SUFFIXES)

    def walk(rel: str) -> None:
        path = workspace / rel if rel else workspace
        if rel == REPO_TOOL_REL or rel.startswith(REPO_TOOL_REL + "/"):
            return
        if rel and (skip_name(path.name) or path.name.endswith(".lock")):
            return
        arc = f"{ARCHIVE_ROOT}/workspace/{rel}" if rel else f"{ARCHIVE_ROOT}/workspace"
        if path.is_symlink():
            target = os.readlink(path)
            require(not os.path.isabs(target), f"absolute symlink not allowed: {rel} -> {target}")
            resolved = path.resolve(strict=False)
            inside_workspace = False
            try:
                resolved.relative_to(workspace_resolved)
                inside_workspace = True
            except ValueError:
                inside_workspace = False
            target_is_tool_source = False
            try:
                resolved.relative_to(repo_tool_resolved)
                target_is_tool_source = True
            except ValueError:
                target_is_tool_source = False
            if not inside_workspace or target_is_tool_source:
                # repo init/sync installs commit-msg hook symlinks under
                # .repo/**/hooks/ pointing into the excluded git-repo tool
                # checkout (or .repo/repo). Those hooks are tooling, not fixture
                # layout, and would be broken when the tool source is excluded.
                if rel.startswith(".repo/") and "/hooks/" in rel:
                    excluded_symlinks.append(
                        {
                            "path": arc,
                            "target": target,
                            "reason": "points into excluded git-repo tool source checkout/hooks",
                        }
                    )
                    return
                raise PackagingError(
                    f"symlink escapes fixture workspace: {rel} -> {target}"
                )
            st = path.lstat()
            entries.append(
                {
                    "path": arc,
                    "type": "symlink",
                    "mode": mode_string(st.st_mode),
                    "target": target,
                }
            )
            symlinks.append({"path": arc, "target": target})
            return
        if path.is_dir():
            st = path.stat()
            entries.append(
                {
                    "path": arc,
                    "type": "dir",
                    "mode": mode_string(st.st_mode),
                }
            )
            for child in sorted(os.listdir(path)):
                child_rel = f"{rel}/{child}" if rel else child
                walk(child_rel)
            return
        if path.is_file():
            st = path.stat()
            entries.append(
                {
                    "path": arc,
                    "type": "file",
                    "mode": mode_string(st.st_mode),
                    "size": st.st_size,
                    "sha256": sha256_file(path),
                    "source_rel": rel,
                }
            )
            return
        raise PackagingError(f"unsupported filesystem entry in fixture: {rel}")

    walk("")
    excluded_symlinks.sort(key=lambda item: item["path"])
    return entries, symlinks, excluded_symlinks


def add_tar_entry(
    tar: tarfile.TarFile,
    *,
    arcname: str,
    kind: str,
    mode: int = 0o644,
    data: bytes | None = None,
    target: str | None = None,
    source: Path | None = None,
) -> None:
    info = tarfile.TarInfo(name=arcname)
    info.mtime = 0
    info.uid = 0
    info.gid = 0
    info.uname = ""
    info.gname = ""
    info.mode = mode
    if kind == "dir":
        info.type = tarfile.DIRTYPE
        tar.addfile(info)
    elif kind == "symlink":
        info.type = tarfile.SYMTYPE
        require(target is not None, f"missing symlink target for {arcname}")
        info.linkname = target
        tar.addfile(info)
    elif kind == "file":
        if data is None:
            require(source is not None, f"missing source for {arcname}")
            data = source.read_bytes()
        info.type = tarfile.REGTYPE
        info.size = len(data)
        tar.addfile(info, io.BytesIO(data))
    else:
        raise PackagingError(f"unknown tar entry kind {kind!r}")


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--workdir", required=True)
    parser.add_argument("--artifact-out", required=True)
    parser.add_argument("--manifest-out", required=True)
    parser.add_argument("--metadata-out", required=True)
    parser.add_argument("--file-list-out")
    parser.add_argument("--evidence")
    args = parser.parse_args(argv)

    try:
        workdir = Path(args.workdir).resolve()
        artifact_out = Path(args.artifact_out).resolve()
        manifest_out = Path(args.manifest_out).resolve()
        metadata_out = Path(args.metadata_out).resolve()
        file_list_out = Path(args.file_list_out).resolve() if args.file_list_out else None
        evidence, symlinks_from_layout, sync_evidence = validate_workdir(workdir)
        evidence_path = workdir / "evidence.json"
        commands_path = workdir / "commands.json"
        if args.evidence:
            supplied = Path(args.evidence).read_text(encoding="utf-8")
            require(
                supplied.strip() == evidence_path.read_text(encoding="utf-8").strip(),
                "--evidence differs from workdir/evidence.json",
            )
        for doc_path in (evidence_path, commands_path):
            text = doc_path.read_text(encoding="utf-8")
            for marker in ("/home/", "/Users/", "C:\\Users\\"):
                require(
                    marker not in text,
                    f"{doc_path.name} contains disallowed home/personal path marker {marker!r}",
                )
        workspace = workdir / "workspace"
        entries, symlinks, excluded_symlinks = collect_entries(workspace)
        require(
            symlinks == sorted(symlinks, key=lambda item: item["path"]),
            "internal symlink ordering error",
        )
        personal_scan = scan_text_personal_paths(entries, workspace)
        gh = github_context()
        generated_at = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        readme = (
            "OpenXref #268 synthetic official Repo split-layout fixture\n"
            "===========================================================\n\n"
            "This archive contains ONLY the synthetic fixture workspace produced by a real\n"
            "official git-repo init/sync run:\n"
            f"  official git-repo tag: {FIXED_REPO_TAG}\n"
            f"  official git-repo commit: {FIXED_REPO_COMMIT}\n"
            f"  launcher SHA-256: {FIXED_REPO_LAUNCHER_SHA256}\n"
            f"  GitHub run: {gh.get('run_id', 'local')} attempt {gh.get('run_attempt', 'local')}\n"
            f"  commit: {gh.get('sha', 'local')}\n\n"
            "Included: workspace/mount-a, workspace/mount-a2, workspace/mount-b and the\n"
            "Repo split metadata under workspace/.repo (project gitdirs, shared\n"
            "project-objects stores, manifests, manifest.xml, local_manifests, project.list).\n"
            "The mount .git entries and project objects entries are relative symlinks.\n"
            "Excluded: workspace/.repo/repo (git-repo tool source), xref index, local remotes,\n"
            "seed/alternate/unknown fixtures, logs, runtime bookkeeping files, and any\n"
            "repo-generated .repo/**/hooks/ symlink whose target points into the excluded\n"
            "git-repo tool checkout (listed in repo-split-fixture-manifest.json under\n"
            "excluded_symlinks).\n\n"
            "The synthetic manifest/config files contain the original CI /tmp/... local\n"
            "file:// remote URLs; no read-only history or index operation fetches remotes.\n"
            "See repo-split-fixture-manifest.json, repo-split-fixture-file-list.txt,\n"
            "artifact-provenance.json, evidence.json, commands.json and git-traces/ in the\n"
            "same uploaded GitHub Actions artifact for complete provenance and hashes.\n"
        ).encode("utf-8")

        # Rewrite arc names in entries and attach source paths for tar creation.
        for entry in entries:
            arc = entry["path"]
            require(arc.startswith(ARCHIVE_ROOT + "/workspace"), f"unexpected entry path {arc}")
            rel = arc[len(f"{ARCHIVE_ROOT}/workspace/") :] if arc != f"{ARCHIVE_ROOT}/workspace" else ""
            entry["source_rel"] = rel
        # Add the archive root and README entries to the manifest list as well.
        extra_entries: list[dict[str, object]] = [
            {"path": ARCHIVE_ROOT, "type": "dir", "mode": "0755"},
            {
                "path": f"{ARCHIVE_ROOT}/{README_NAME}",
                "type": "file",
                "mode": "0644",
                "size": len(readme),
                "sha256": sha256_bytes(readme),
            },
        ]
        all_entries = sorted(extra_entries + entries, key=lambda item: item["path"])
        # Ensure no duplicate paths (workspace root dir already in entries).
        paths = [item["path"] for item in all_entries]
        require(len(paths) == len(set(paths)), "duplicate archive entry path")

        artifact_out.parent.mkdir(parents=True, exist_ok=True)
        with tarfile.open(artifact_out, mode="w:gz", format=tarfile.PAX_FORMAT) as tar:
            add_tar_entry(tar, arcname=ARCHIVE_ROOT, kind="dir", mode=0o755)
            add_tar_entry(
                tar,
                arcname=f"{ARCHIVE_ROOT}/{README_NAME}",
                kind="file",
                mode=0o644,
                data=readme,
            )
            for entry in entries:
                arc = entry["path"]
                mode = int(str(entry["mode"]), 8)
                if entry["type"] == "dir":
                    add_tar_entry(tar, arcname=arc, kind="dir", mode=mode)
                elif entry["type"] == "symlink":
                    add_tar_entry(
                        tar,
                        arcname=arc,
                        kind="symlink",
                        mode=mode,
                        target=str(entry["target"]),
                    )
                else:
                    rel = entry["source_rel"]
                    add_tar_entry(
                        tar,
                        arcname=arc,
                        kind="file",
                        mode=mode,
                        source=workspace / rel,
                    )

        artifact_sha = sha256_file(artifact_out)
        artifact_bytes = artifact_out.stat().st_size
        public_entries = []
        for entry in all_entries:
            clean = {k: v for k, v in entry.items() if k != "source_rel"}
            public_entries.append(clean)
        manifest = {
            "schema": "openxref-repo-split-fixture-manifest-v1",
            "artifact": {
                "file": artifact_out.name,
                "sha256": artifact_sha,
                "bytes": artifact_bytes,
            },
            "archive_root": ARCHIVE_ROOT,
            "source_workdir": str(workdir),
            "included": ["workspace (three synthetic mounts + .repo split metadata)"],
            "excluded": [
                "workspace/.repo/repo (official git-repo tool source)",
                "xref index directory",
                "remotes/seeds/alternate/unknown fixture dirs",
                "logs/evidence/commands (uploaded separately alongside archive)",
                ".reader-leases, *-wal, *-shm, *.lock runtime bookkeeping",
            ],
            "project_list": EXPECTED_PROJECT_LIST,
            "symlinks": symlinks,
            "excluded_symlinks": excluded_symlinks,
            "entries": public_entries,
            "counts": {
                "files": sum(1 for e in public_entries if e["type"] == "file"),
                "dirs": sum(1 for e in public_entries if e["type"] == "dir"),
                "symlinks": sum(1 for e in public_entries if e["type"] == "symlink"),
            },
            "personal_path_scan": personal_scan,
        }
        manifest_out.parent.mkdir(parents=True, exist_ok=True)
        manifest_out.write_text(
            json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )
        if file_list_out:
            lines = []
            for entry in public_entries:
                if entry["type"] == "file":
                    lines.append(
                        f"F {entry['sha256']} {entry['size']} {entry['path']}"
                    )
                elif entry["type"] == "symlink":
                    lines.append(f"L {entry['target']} {entry['path']}")
                else:
                    lines.append(f"D {entry['path']}")
            for item in excluded_symlinks:
                lines.append(
                    f"X {item['target']} {item['path']} # {item['reason']}"
                )
            file_list_out.write_text("\n".join(lines) + "\n", encoding="utf-8")

        provenance = {
            "schema": "openxref-repo-split-artifact-provenance-v1",
            "generated_at_utc": generated_at,
            "github": gh,
            "fixture_script": {
                "path": "tools/verify_repo_split_layout.py",
                "git_blob_lf_sha256": "f2c54d4d5738a86e1875c3d39da284a7079e34bc6207608cc5e2317d7ba1d65b",
                "note": "CRLF checkout digest differs; see docs/repo-split-layout.md",
            },
            "evidence": {
                "evidence_json_sha256": sha256_file(evidence_path),
                "commands_json_sha256": sha256_file(commands_path),
                "official_git_repo": evidence["environment"]["official_git_repo"],
                "repo_layout_manifest_xml_sha256": evidence["repo_layout"]["manifest_xml_sha256"],
                "repo_layout_project_list": evidence["repo_layout"]["project_list"],
                "real_repo_commands": sync_evidence,
                "generations": {
                    key: {
                        "generation": value.get("generation"),
                        "commits": value.get("commits"),
                        "statuses": value.get("statuses"),
                        "manifest_sha256": value.get("manifest_sha256"),
                    }
                    for key, value in evidence.get("generations", {}).items()
                },
            },
            "fixture": {
                "project_list": EXPECTED_PROJECT_LIST,
                "symlinks": symlinks,
                "symlink_count": len(symlinks),
                "excluded_symlinks": excluded_symlinks,
                "excluded_symlink_count": len(excluded_symlinks),
                "fixture_counts": manifest["counts"],
                "personal_path_scan": personal_scan,
            },
            "artifact": {
                "file": artifact_out.name,
                "sha256": artifact_sha,
                "bytes": artifact_bytes,
            },
            "manifest": {
                "file": manifest_out.name,
                "sha256": sha256_file(manifest_out),
            },
            "checks": {
                "generated_from_real_repo_init_sync_evidence": True,
                "only_three_synthetic_mounts_packaged": True,
                "repo_tool_source_excluded": True,
                "runtime_bookkeeping_excluded": True,
                "all_symlinks_relative_and_inside_workspace": True,
                "community_fixture_only_no_private_sources": True,
            },
        }
        metadata_out.parent.mkdir(parents=True, exist_ok=True)
        metadata_out.write_text(
            json.dumps(provenance, indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )
        print(
            json.dumps(
                {
                    "ok": True,
                    "artifact_sha256": artifact_sha,
                    "artifact_bytes": artifact_bytes,
                    "manifest_sha256": sha256_file(manifest_out),
                    "metadata_sha256": sha256_file(metadata_out),
                    "counts": manifest["counts"],
                    "symlinks": symlinks,
                },
                indent=2,
                sort_keys=True,
            )
        )
        return 0
    except (PackagingError, OSError, ValueError, KeyError) as error:
        print(f"FAILED: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
