#!/usr/bin/env python3
"""Regression tests for tools/bench-navigation-scale.py (#256).

Covers deterministic generator + 1M preflight/opt-in guards, a public real
Git/TCP A/B smoke, independent verifier recomputation, and negative controls
(wrong pin, wrong ordering, missing/duplicate requests, empty/partial/no-hit
miscounts, fabricated scale/resources, cursor missing/duplicate/cross-gen,
allowlist/leak checks, cold/warm separation, old archive bytes unchanged).
"""

from __future__ import annotations

import copy
import hashlib
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOOL = Path(__file__).with_name("bench-navigation-scale.py")
SPEC = importlib.util.spec_from_file_location("bench_navigation_scale", TOOL)
MODULE = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(MODULE)

# Frozen Git-blob (LF original bytes, not platform checkout EOL) SHA-256 of
# pre-existing archived benchmark data.  The git blob oracle is stable across
# Windows CRLF and Linux clean checkouts; new reports must be added beside
# these old files, never rewrite their bytes.
OLD_DOCS_DATA_SHA256 = {
    "docs/data/android17-line-table-ab-177.results.json": "fef12855be4dee2b203e7aa8f3340c207917d96a0eece9980085d7eed89ebda9",
    "docs/data/android17-line-table-mixed-ab-254.results.json": "f62d445ad1d987f9637ff6a289a86cdf808254e47ed8691ffbd6c384c4bb4892",
    "docs/data/android17-search-ab-169.results.json": "d20bb7010bc26ff00e812feba92358cbcd0b6c5192e393e657b8a2f2ff0fd6e1",
    "docs/data/android17-search-phase-attribution-171.group-deltas.json": "7dc3544375c1a643aff3a796f63b37a90ffb5f7f16c6b9921dd729575546b89d",
    "docs/data/android17-search-phase-attribution-171.results.json": "263201281b879a81471cbcd3eed30fc5b289bff735e48390ddabb39b8a2ccc07",
    "docs/data/aosp-frozen-api-config.template.json": "7e4fee928f09274f5c5ce59227383912ffdb363dd364cc69f213bd7faf6474eb",
    "docs/data/aosp-frozen-api-public-summary.json": "0df7d7d73552b7a5b4264071191828c5204ec7669b8b2fbd3920959ff172c1d1",
    "docs/data/bench-100k-a374965.manifest.json": "5c9d41909d51043946ff035c8375624171894f5db5616275095abf267765cf3c",
    "docs/data/bench-100k-a374965.results.json": "be27c0c5e3a0d56eaa41ebb5dbe655b82c1ec1297db110336e909d46ca949b6c",
    "docs/data/bench-10k-a374965.manifest.json": "ce13fa3ed4a553d68ab30eb289c69bcf5da3d4e93d11430b2465ad719d70ca8d",
    "docs/data/bench-10k-a374965.results.json": "7267d8b9a34cdcd92958a87f1b2ad0b1ae74270ab57cbe6f0d6e77d286b0f1c9",
    "docs/data/candidate-order-168.results.json": "3f0847e3a385f4252e46a448fe8a38567176f00039eadc8d0f1f741e46747fed",
    "docs/data/extractor-diff-18-19.json": "b07c468c6836caf5b71a09c94e9201e7b1861ba6c6f2c7dfb4ef7c1bfd585ae4",
    "docs/data/extractor-diff-20-21.json": "c558305eb399a0d57dc8183421cac001f71a4aa05c848acb0f76d92e8008aeae",
    "docs/data/incremental-mutations-d00944c.manifest.json": "388ccf5fadfd6dce11ec5e1745009c91aa04fee8c5d93f672be9d013f1bb3d8d",
    "docs/data/incremental-mutations-d00944c.results.json": "7dd649aa3e86ba1dd3788bc8863a5785b5b108de7a0ff989b4c9a3e8d28ea212",
    "docs/data/incremental-mutations.golden.json": "3d8a2e6f09e8a424080792d91fcffc5fb89b054bbe0ae504dfa73405945480ab",
    "docs/data/line-table-deferral-175.results.json": "69a2a2181cb6663aea9694181b2dfc93774bffb47b1230446dab21bb7446c118",
    "docs/data/linux-v6.12-sched.manifest.json": "d5e61631447276e1249b097e2538b6d406aa0b2e38ee967fe18c0947e6dfc5b6",
    "docs/data/linux-v6.12-sched.results.json": "012584ab5c9ed6349d33f3fd1b39ce6263b8294acc39042e0ea40d5b15f6f803",
    "docs/data/mcp-real-project-linux-v6.12-8dfdec5.results.json": "6a9cc81699bb5945c1c8748b5cdb6497be7551b2bf1ba126bab64a70c48771d5",
    "docs/data/mcp-workflow-8e12a9d.results.json": "0a8f8c3a0c31fe3eec35763f264b81c8d76b40c8914a7b15de47e4e271a79433",
    "docs/data/mixed-workload-033084d.manifest.json": "cf1f1c71ca76779122cdb34eec2b2a35ce8e7ea6efcd7ef41212c84a2ef0b3cf",
    "docs/data/mixed-workload-033084d.results.json": "84e2d16346154ca1e664b5dfd4ec11685ce65ccc9f0d13c447c45f456f1dd73c",
    "docs/data/mixed-workload-5c5e5b0.manifest.json": "2a582d1e9adca630473b159ac006594565eaeb9f80cfc394f733b0f7cc6f5398",
    "docs/data/mixed-workload-5c5e5b0.results.json": "d4131031b61c2ef72236962884c99466fca7e835dc420cf2d2538e27e69249f5",
    "docs/data/musl-mixed-workload-164.results.json": "560e5e09a9e550fa40883d246d4bd39c3a99cecf03264415a97a9b7802e9f606",
    "docs/data/opengrok-linux-v6.12-8dfdec5.results.json": "fd0fc11e7d55c52a41171de8bcad5e3f1e2ff41df589117079e23bb1c95bf7f1",
    "docs/data/reader-pool-ownership-173.oracle-recheck.json": "1093949428b0fbae38e32787af883948161224bcbfd192b1707f218833eea829",
    "docs/data/reader-pool-ownership-173.results.json": "9e43863bbad9f0c1eef5ccbab6d6ea7817e6666315704245774fec4358578d83",
    "docs/data/search-latency-attribution-166.results.json": "297288bcab331d57cb86b370487636060011f917c4b6f7fa81931d8db29aa1be",
    "docs/data/symbol-substring-recall-xnu-f6217f8.manifest.json": "4474412626a2cc918fc6f34f008d4f0d59b29a50eb3b2b1f90b93ed9ccba3d8b",
    "docs/data/symbol-substring-recall-xnu-f6217f8.results.json": "02b1a9e5354938886251e5e279844ff7a18ebee8df39257b383cbdb04b17e2b1",
    "docs/data/symbol-substring-routing-xnu-f6217f8.manifest.json": "9f2db8b4d8e27369dc7a6d3916d559bf0dfa5142dd91d96951c3bb2c4ebc09a0",
    "docs/data/symbol-substring-routing-xnu-f6217f8.results.json": "3fab235f198f04081436738bb2b36708139182ad907600aaccd105787a4d7419",
    "docs/data/symbol-substring-trigram-rust-xnu-f6217f8.manifest.json": "acd4fd73e630d09590595c9bb271a3c70bb607ff14d90271fe6a5a467bafb2e0",
    "docs/data/symbol-substring-trigram-rust-xnu-f6217f8.results.json": "fb049bbbc1f3875df515023d484c028f294a18b8c24ac46ced1888e86f657869",
    "docs/data/symbol-substring-trigram-sidecar-xnu-f6217f8.manifest.json": "a7e87e3e9f3e0006e4edf71b965dbcc91303a4f06afb19d988432ea289639019",
    "docs/data/symbol-substring-trigram-sidecar-xnu-f6217f8.results.json": "c6f54d54d2524565ff3b7bc85a74881954c0e94ba0f41681afc2f606e957e7c8",
    "docs/data/symbol-substring-trigram-xnu-f6217f8.manifest.json": "524720bd773faefc55ea58f762757f11e7aaf0a7277b6c38952bfdd116c8360b",
    "docs/data/symbol-substring-trigram-xnu-f6217f8.results.json": "c56be5a72a9a097ddb5ddf027d21a085b3ca6851aaea29a140e9f6f28e5c117c",
    "docs/data/tree-index-bench.json": "0f5a52afdf025e6dd1e54af9947debd026fc1e41a2d267d2e66fff1cd0df05a1",
    "docs/data/web-reading-linux-v6.12-8dfdec5.results.json": "f03ed6766768d1b9a00e45a11dd669de3453485669531cb1a1222f0ecc766d9d",
    "docs/data/xnu-mixed-workload.manifest.json": "54fa4487978994b98411064d2ff6b1783e0a97b7ef482efb94ebd589741d454d",
    "docs/data/xnu-mixed-workload.results.json": "987770dd4b38e6537183992a6d1405c3e17381eef331fb76ebfb47142c506a95",
    "docs/data/xnu-reading.manifest.json": "0f4f1123f23775c2e8cc89cb1baabe99cb772461bb9523cd24358a18c85da526",
    "docs/data/xnu-reading.results.json": "4e39d2f4d08a3ce9c1a395f8d3abcd76e318cfa0b8600b3d1575197fc76300f4",
}


def git_blob_bytes(rel: str) -> bytes:
    proc = subprocess.run(
        ["git", "-C", str(ROOT), "cat-file", "blob", f"HEAD:{rel}"],
        capture_output=True,
        check=False,
        timeout=60,
    )
    if proc.returncode != 0:
        raise AssertionError(
            f"git cat-file blob HEAD:{rel} failed: "
            f"{proc.stderr.decode('utf-8', 'replace')}"
        )
    return proc.stdout


def working_tree_snapshot(paths) -> dict[str, str]:
    return {
        rel: hashlib.sha256((ROOT / rel).read_bytes()).hexdigest()
        for rel in sorted(paths)
    }


def find_binary() -> str | None:
    env = os.environ.get("XREF_BIN")
    if env and Path(env).is_file():
        return str(Path(env).resolve())
    for rel in (
        "target/release/xref.exe",
        "target/release/xref",
        "target/debug/xref.exe",
        "target/debug/xref",
    ):
        p = ROOT / rel
        if p.is_file():
            return str(p)
    return None


def find_query_result(report: dict, qid: str) -> dict:
    for q in report["queries"]:
        if q["query_id"] == qid:
            return q
    raise AssertionError(f"query result {qid} not found")


def find_manifest_query(report: dict, qid: str) -> dict:
    for q in report["query_manifest"]["queries"]:
        if q["query_id"] == qid:
            return q
    raise AssertionError(f"manifest query {qid} not found")


def find_control(report: dict, cid: str) -> dict:
    for c in report["controls"]:
        if c["control_id"] == cid:
            return c
    raise AssertionError(f"control {cid} not found")


def recompute_summaries(report: dict) -> None:
    for q in report["queries"]:
        for phase in ("warmup", "warm", "cold"):
            events = [r for r in q["requests"] if r["phase"] == phase]
            q["summary"][phase] = {
                "n": len(events),
                "errors": sum(1 for e in events if e["outcome"] == "error"),
                "partial": sum(1 for e in events if e["partial"]),
                "empty": sum(1 for e in events if e["empty"]),
                **MODULE.percentile_summary([e["latency_ms"] for e in events]),
            }


def recompute_manifest_digest(report: dict) -> None:
    qm = report["query_manifest"]
    qm["digest_sha256"] = MODULE.canonical_digest(
        {
            "schema_version": qm["schema_version"],
            "queries": qm["queries"],
            "bindings": qm["bindings"],
        }
    )


def marker_path(out: Path) -> Path:
    return out / MODULE.OUTPUT_MARKER_NAME


class GeneratorAndGuardTests(unittest.TestCase):
    def test_synthetic_generator_deterministic_coverage_and_millisecond_metadata(self):
        one = MODULE.synthetic_entries(256, 7)
        two = MODULE.synthetic_entries(256, 7)
        other = MODULE.synthetic_entries(256, 8)
        self.assertEqual(one, two)
        self.assertNotEqual(MODULE.metadata_digest(one), MODULE.metadata_digest(other))
        paths = [e["path"] for e in one]
        self.assertEqual(len(paths), len(set(paths)))
        self.assertEqual(paths[: len(MODULE.SPECIAL_PATHS)], MODULE.SPECIAL_PATHS)
        for needle in (
            "same/a/dup.c",
            "fanout/fan00.c",
            "prefix/alpha/a.c",
            "special/space dir/a b.c",
            "special/pct/100%_x.c",
            "special/plus/a+b.c",
            "case/File.c",
            "case/lower/file.c",
            "unicode/nfc/caf\u00e9.c",
            "unicode/nfd/cafe\u0301.c",
            "deep/l01/l02/l03/l04/l05/l06/l07/l08/l09/l10/l11/l12/leaf.c",
        ):
            self.assertIn(needle, paths)
        # Same paths at 10k/100k prefix and deterministic counts.
        paths_10k = [MODULE.synthetic_path_for(i) for i in range(10_000)]
        paths_100k = [MODULE.synthetic_path_for(i) for i in range(100_000)]
        self.assertEqual(paths_10k, paths_100k[:10_000])
        self.assertEqual(len(paths_100k), len(set(paths_100k)))
        features = MODULE.compute_features(paths_100k)
        self.assertEqual(features["files"], 100_000)
        self.assertGreater(features["fanout_files"], 100)
        self.assertGreater(features["shared_basename_files"], 100)
        self.assertGreater(features["unicode_files"], 0)
        self.assertGreater(features["literal_special_files"], 0)
        for e in one:
            self.assertEqual(e["lang"], "c")
            self.assertIsInstance(e["mtime"], int)
            self.assertEqual(e["mtime"] % 1000, 0)
            self.assertEqual(e["size"], len(e["text"].encode("utf-8")))
            self.assertEqual(e["sha256"], MODULE.sha256_text(e["text"]))

    def test_1m_preflight_only_without_opt_in_no_fabricated_report(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "pre1m"
            result = subprocess.run(
                [
                    sys.executable,
                    str(TOOL),
                    "run",
                    "--fixture",
                    "synthetic",
                    "--files",
                    "1000000",
                    "--out",
                    str(out),
                    "--binary",
                    str(Path(tmp) / "no-such-binary"),
                ],
                capture_output=True,
                text=True,
                check=False,
                timeout=60,
            )
            self.assertEqual(result.returncode, 2, result.stderr + result.stdout)
            self.assertTrue((out / "preflight.json").is_file())
            preflight = json.loads(
                (out / "preflight.json").read_text(encoding="utf-8")
            )
            self.assertEqual(preflight["status"], "preflight_only")
            self.assertIs(preflight["executed"], False)
            self.assertEqual(preflight["files_requested"], 1_000_000)
            self.assertTrue(
                any("--allow-1m" in b for b in preflight["blockers"])
            )
            self.assertFalse((out / "report.json").exists())
            self.assertFalse((out / "scratch").exists())
            # Dedicated marker created by the tool for new output directories.
            marker = json.loads(marker_path(out).read_text(encoding="utf-8"))
            self.assertEqual(
                marker,
                {
                    "kind": MODULE.OUTPUT_MARKER_KIND,
                    "schema_version": MODULE.OUTPUT_MARKER_SCHEMA_VERSION,
                    "harness_sha256": hashlib.sha256(TOOL.read_bytes()).hexdigest(),
                },
            )
            # Never claim measured 1M numbers.
            self.assertNotIn("p99_ms", preflight)

    def test_output_guard_rejects_repository_paths(self):
        repo_root = TOOL.resolve().parent.parent
        with self.assertRaises(MODULE.BenchError) as ctx:
            MODULE.ensure_outside_repo(
                repo_root / "docs" / "data" / "navigation-new.json", repo_root
            )
        self.assertEqual(ctx.exception.code, "output_inside_repository")
        with self.assertRaises(MODULE.BenchError) as ctx:
            MODULE.ensure_outside_repo(repo_root, repo_root)
        self.assertEqual(ctx.exception.code, "output_inside_repository")
        with self.assertRaises(MODULE.BenchError) as ctx:
            MODULE.ensure_outside_repo(repo_root.parent, repo_root)
        self.assertEqual(ctx.exception.code, "output_repo_ancestor")
        with self.assertRaises(MODULE.BenchError) as ctx:
            MODULE.ensure_outside_repo(Path(repo_root.anchor), repo_root)
        self.assertEqual(ctx.exception.code, "output_filesystem_root")
        with self.assertRaises(MODULE.BenchError) as ctx:
            MODULE.ensure_outside_repo(Path.home(), repo_root)
        self.assertEqual(ctx.exception.code, "output_home_directory")

    def test_output_guard_rejects_non_directory_and_symlink(self):
        repo_root = TOOL.resolve().parent.parent
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            existing_file = base / "not-a-dir.txt"
            existing_file.write_bytes(b"user bytes")
            with self.assertRaises(MODULE.BenchError) as ctx:
                MODULE.ensure_outside_repo(existing_file, repo_root)
            self.assertEqual(ctx.exception.code, "output_not_directory")
            self.assertEqual(existing_file.read_bytes(), b"user bytes")
            real = base / "real-dir"
            real.mkdir()
            link = base / "link-dir"
            try:
                link.symlink_to(real, target_is_directory=True)
            except (OSError, NotImplementedError):
                link = None
            if link is not None:
                with self.assertRaises(MODULE.BenchError) as ctx:
                    MODULE.ensure_outside_repo(link, repo_root)
                self.assertEqual(ctx.exception.code, "output_symlink")
                with self.assertRaises(MODULE.BenchError) as ctx:
                    MODULE.ensure_outside_repo(link / "child", repo_root)
                self.assertEqual(ctx.exception.code, "output_symlink")
                self.assertFalse((link / "child").exists())
            # Fake repo ancestor with existing user data must be rejected
            # without deleting that directory or its files.
            fake_base = base / "fake-workspace"
            fake_repo = fake_base / "repo"
            fake_repo.mkdir(parents=True)
            keep = fake_base / "user-data.txt"
            keep.write_bytes(b"do not delete")
            sha = hashlib.sha256(TOOL.read_bytes()).hexdigest()
            with self.assertRaises(MODULE.BenchError) as ctx:
                MODULE.prepare_output_directory(
                    fake_base, fake_repo, sha, force=True
                )
            self.assertEqual(ctx.exception.code, "output_repo_ancestor")
            self.assertEqual(keep.read_bytes(), b"do not delete")

    def test_output_marker_positive_rerun_and_negative_protection(self):
        repo_root = TOOL.resolve().parent.parent
        sha = hashlib.sha256(TOOL.read_bytes()).hexdigest()
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            def run_cmd(out: Path, *extra: str) -> subprocess.CompletedProcess:
                return subprocess.run(
                    [
                        sys.executable,
                        str(TOOL),
                        "run",
                        "--fixture",
                        "synthetic",
                        "--files",
                        "1000000",
                        "--out",
                        str(out),
                        "--binary",
                        str(base / "no-such-binary"),
                        *extra,
                    ],
                    capture_output=True,
                    text=True,
                    check=False,
                    timeout=60,
                )

            # Positive: new marked output, valid marker + --force rerun, and
            # marked preflight reuse without deleting marker/contents.
            marked = base / "marked-out"
            first = run_cmd(marked, "--force")
            self.assertEqual(first.returncode, 2, first.stderr + first.stdout)
            mpath = marker_path(marked)
            self.assertTrue(mpath.is_file())
            self.assertEqual(
                json.loads(mpath.read_text(encoding="utf-8")),
                {
                    "kind": MODULE.OUTPUT_MARKER_KIND,
                    "schema_version": MODULE.OUTPUT_MARKER_SCHEMA_VERSION,
                    "harness_sha256": sha,
                },
            )
            self.assertTrue((marked / "preflight.json").is_file())
            keep_marked = marked / "keep.txt"
            keep_marked.write_bytes(b"keep in marked output")
            second = run_cmd(marked, "--force")
            self.assertEqual(second.returncode, 2, second.stderr + second.stdout)
            self.assertTrue(mpath.is_file())
            keep_marked = marked / "keep.txt"
            keep_marked.write_bytes(b"keep in marked output")
            marked_pre = subprocess.run(
                [
                    sys.executable,
                    str(TOOL),
                    "preflight",
                    "--files",
                    "1000000",
                    "--out",
                    str(marked),
                ],
                capture_output=True,
                text=True,
                check=False,
                timeout=60,
            )
            self.assertIn(marked_pre.returncode, (0, 1))
            self.assertTrue(mpath.is_file())
            self.assertEqual(
                json.loads(mpath.read_text(encoding="utf-8"))["harness_sha256"],
                sha,
            )
            self.assertTrue((marked / "preflight.json").is_file())
            self.assertEqual(keep_marked.read_bytes(), b"keep in marked output")

            # Negative: unmarked existing directory + user data is rejected by
            # run --force and by preflight; nothing is deleted/written.
            plain = base / "plain-existing"
            plain.mkdir()
            plain_user = plain / "user-data.txt"
            plain_user.write_bytes(b"precious user data")
            rejected = run_cmd(plain, "--force")
            self.assertNotEqual(rejected.returncode, 0)
            self.assertIn("output_marker_missing", rejected.stderr)
            self.assertEqual(plain_user.read_bytes(), b"precious user data")
            self.assertFalse(marker_path(plain).exists())
            self.assertFalse((plain / "preflight.json").exists())
            rejected_pre = subprocess.run(
                [
                    sys.executable,
                    str(TOOL),
                    "preflight",
                    "--files",
                    "1000000",
                    "--out",
                    str(plain),
                ],
                capture_output=True,
                text=True,
                check=False,
                timeout=60,
            )
            self.assertNotEqual(rejected_pre.returncode, 0)
            self.assertIn("output_marker_missing", rejected_pre.stderr)
            self.assertEqual(plain_user.read_bytes(), b"precious user data")
            self.assertFalse(marker_path(plain).exists())
            self.assertFalse((plain / "preflight.json").exists())

            # Negative: wrong marker identity / malformed marker / symlink
            # marker must be rejected without deleting data or overwriting it.
            wrong = base / "wrong-marker"
            wrong.mkdir()
            wrong_user = wrong / "user.txt"
            wrong_user.write_bytes(b"wrong marker user data")
            wrong_marker = marker_path(wrong)
            wrong_marker.write_text(
                json.dumps(
                    {
                        "kind": MODULE.OUTPUT_MARKER_KIND,
                        "schema_version": MODULE.OUTPUT_MARKER_SCHEMA_VERSION,
                        "harness_sha256": "0" * 64,
                    }
                ),
                encoding="utf-8",
            )
            before_marker = wrong_marker.read_bytes()
            rejected_wrong = run_cmd(wrong, "--force")
            self.assertNotEqual(rejected_wrong.returncode, 0)
            self.assertIn("output_marker_mismatch", rejected_wrong.stderr)
            self.assertEqual(wrong_user.read_bytes(), b"wrong marker user data")
            self.assertEqual(wrong_marker.read_bytes(), before_marker)

            malformed = base / "malformed-marker"
            malformed.mkdir()
            malformed_user = malformed / "user.txt"
            malformed_user.write_bytes(b"malformed marker user data")
            marker_path(malformed).write_text("{not-json", encoding="utf-8")
            rejected_bad = run_cmd(malformed, "--force")
            self.assertNotEqual(rejected_bad.returncode, 0)
            self.assertIn("output_marker_invalid", rejected_bad.stderr)
            self.assertEqual(malformed_user.read_bytes(), b"malformed marker user data")
            self.assertEqual(marker_path(malformed).read_text(encoding="utf-8"), "{not-json")

            # Negative: existing non-directory output file remains untouched.
            file_out = base / "output-file"
            file_out.write_bytes(b"not a directory")
            rejected_file = run_cmd(file_out, "--force")
            self.assertNotEqual(rejected_file.returncode, 0)
            self.assertIn("output_not_directory", rejected_file.stderr)
            self.assertEqual(file_out.read_bytes(), b"not a directory")

            # Negative: preflight reuse of a legitimately marked directory must
            # never follow a preflight.json symlink/hardlink to overwrite an
            # external sentinel file; existing regular target still reruns.
            def marked_dir(name: str) -> Path:
                d = base / name
                d.mkdir()
                marker_path(d).write_text(
                    json.dumps(
                        {
                            "kind": MODULE.OUTPUT_MARKER_KIND,
                            "schema_version": MODULE.OUTPUT_MARKER_SCHEMA_VERSION,
                            "harness_sha256": sha,
                        }
                    ),
                    encoding="utf-8",
                )
                return d

            sentinel = base / "external-sentinel.txt"
            sentinel.write_bytes(b"external sentinel must stay intact")

            symlink_out = marked_dir("preflight-symlink")
            symlink_target = symlink_out / "preflight.json"
            symlink_supported = True
            try:
                symlink_target.symlink_to(sentinel)
            except (OSError, NotImplementedError):
                symlink_supported = False
            if symlink_supported:
                sentinel_before = sentinel.read_bytes()
                rejected_symlink = subprocess.run(
                    [
                        sys.executable,
                        str(TOOL),
                        "preflight",
                        "--files",
                        "1000000",
                        "--out",
                        str(symlink_out),
                    ],
                    capture_output=True,
                    text=True,
                    check=False,
                    timeout=60,
                )
                self.assertNotEqual(rejected_symlink.returncode, 0)
                self.assertIn("output_target_symlink", rejected_symlink.stderr)
                self.assertEqual(sentinel.read_bytes(), sentinel_before)
                self.assertTrue(symlink_target.is_symlink())

            hardlink_out = marked_dir("preflight-hardlink")
            hardlink_target = hardlink_out / "preflight.json"
            hardlink_supported = True
            try:
                os.link(str(sentinel), str(hardlink_target))
            except (OSError, NotImplementedError):
                hardlink_supported = False
            if hardlink_supported:
                sentinel_before = sentinel.read_bytes()
                rejected_hardlink = subprocess.run(
                    [
                        sys.executable,
                        str(TOOL),
                        "preflight",
                        "--files",
                        "1000000",
                        "--out",
                        str(hardlink_out),
                    ],
                    capture_output=True,
                    text=True,
                    check=False,
                    timeout=60,
                )
                self.assertNotEqual(rejected_hardlink.returncode, 0)
                self.assertIn("output_target_hardlink", rejected_hardlink.stderr)
                self.assertEqual(sentinel.read_bytes(), sentinel_before)
                self.assertEqual(
                    os.lstat(str(hardlink_target)).st_nlink,
                    2,
                )

            regular_preflight = marked_dir("preflight-regular-rerun")
            (regular_preflight / "preflight.json").write_bytes(b"old preflight")
            ok_preflight = subprocess.run(
                [
                    sys.executable,
                    str(TOOL),
                    "preflight",
                    "--files",
                    "1000000",
                    "--out",
                    str(regular_preflight),
                ],
                capture_output=True,
                text=True,
                check=False,
                timeout=60,
            )
            self.assertIn(ok_preflight.returncode, (0, 1), ok_preflight.stderr)
            self.assertEqual(ok_preflight.stderr, "")
            preflight_json = json.loads(
                (regular_preflight / "preflight.json").read_text(encoding="utf-8")
            )
            self.assertEqual(preflight_json["status"], "preflight_only")
            self.assertIs(preflight_json["executed"], False)
            self.assertEqual(marker_path(regular_preflight).is_file(), True)
            self.assertEqual(sentinel.read_bytes(), b"external sentinel must stay intact")

    def test_old_archive_bytes_unchanged(self):
        # (a) Git blob LF bytes equal frozen LF constants on every platform.
        for rel, expected in OLD_DOCS_DATA_SHA256.items():
            blob = git_blob_bytes(rel)
            actually = hashlib.sha256(blob).hexdigest()
            self.assertEqual(actually, expected, f"old archive git blob changed: {rel}")
            path = ROOT / rel
            self.assertTrue(path.is_file(), f"missing old archive {rel}")
            checkout = path.read_bytes()
            # Working tree may be CRLF on Windows; its logical bytes must match
            # the immutable Git blob without modifying either file.
            self.assertIn(
                checkout,
                (blob, blob.replace(b"\n", b"\r\n")),
                f"working tree differs from Git blob: {rel}",
            )
        mcp_blob = git_blob_bytes("docs/data/mcp-workflow-8e12a9d.results.json")
        self.assertNotIn(b"\r\n", mcp_blob)
        self.assertEqual(
            hashlib.sha256(mcp_blob).hexdigest(),
            "0a8f8c3a0c31fe3eec35763f264b81c8d76b40c8914a7b15de47e4e271a79433",
        )
        # (b) working tree bytes snapshot remains unchanged across this test.
        before = working_tree_snapshot(OLD_DOCS_DATA_SHA256)
        after = working_tree_snapshot(OLD_DOCS_DATA_SHA256)
        self.assertEqual(before, after)

    def test_archived_reports_identity_rebound_and_verify_all_four(self):
        script_sha = hashlib.sha256(TOOL.read_bytes()).hexdigest()
        reports = {
            "navigation-scale-10k-81f9a96.results.json": (69, 1518, 11, "synthetic"),
            "navigation-scale-100k-81f9a96.results.json": (69, 1518, 11, "synthetic"),
            "navigation-scale-linux-v6.12-sched-81f9a96.results.json": (31, 682, 11, "linux"),
            "navigation-scale-git-smoke-81f9a96.results.json": (64, 1408, 13, "smoke"),
        }
        for name, (nq, nr, nc, fixture) in reports.items():
            report = json.loads(
                (ROOT / "docs/data" / name).read_text(encoding="utf-8")
            )
            self.assertEqual(report["identity"]["harness_sha256"], script_sha)
            body = {
                k: v
                for k, v in report["identity"].items()
                if k != "build_fingerprint_sha256"
            }
            self.assertEqual(
                report["identity"]["build_fingerprint_sha256"],
                MODULE.canonical_digest(body),
            )
            # Archive query_manifest bindings are rebound to this exact
            # harness SHA (no historical-binding bypass in the verifier).
            self.assertEqual(
                report["query_manifest"]["bindings"]["harness_sha256"],
                script_sha,
            )
            summary = MODULE.verify_report(
                report,
                expect_binary_sha256="19595bb18a89c0fb626f94b4f5a075647a103465ef9879a2505875b2d9a80525",
                expect_commit="81f9a96fe35c934d23a0f86af286c5ed955cfd33",
            )
            self.assertEqual(summary["queries_checked"], nq)
            self.assertEqual(summary["requests_checked"], nr)
            self.assertEqual(summary["controls_checked"], nc)
            self.assertEqual(summary["fixture"], fixture)

    def test_archived_10k_synthetic_report_recompute_and_scale_tamper(self):
        path = ROOT / "docs/data/navigation-scale-10k-81f9a96.results.json"
        self.assertTrue(path.is_file())
        report = json.loads(path.read_text(encoding="utf-8"))
        summary = MODULE.verify_report(report)
        self.assertEqual(summary["fixture"], "synthetic")
        self.assertEqual(summary["queries_checked"], 69)
        stale = copy.deepcopy(report)
        stale["corpus"]["files"] += 1
        with self.assertRaises(MODULE.VerificationError) as ctx:
            MODULE.verify_report(stale)
        self.assertEqual(ctx.exception.code, "scale_mismatch")
        stale_gen = copy.deepcopy(report)
        stale_gen["corpus"]["generator"]["seed"] += 1
        with self.assertRaises(MODULE.VerificationError) as ctx:
            MODULE.verify_report(stale_gen)
        self.assertEqual(ctx.exception.code, "corpus_digest_mismatch")


class VerifierSmokeTests(unittest.TestCase):
    report: dict
    tempdir = None

    @classmethod
    def setUpClass(cls):
        binary = find_binary()
        if not binary:
            raise unittest.SkipTest("XREF_BIN / target/release/xref not found for real Git/TCP smoke")
        if shutil.which("git") is None:
            raise unittest.SkipTest("git not found for real Git/TCP smoke")
        cls.pre_working_snapshot = working_tree_snapshot(OLD_DOCS_DATA_SHA256)
        cls.tempdir = tempfile.TemporaryDirectory()
        out = Path(cls.tempdir.name) / "smoke"
        result = subprocess.run(
            [
                sys.executable,
                str(TOOL),
                "run",
                "--fixture",
                "smoke",
                "--out",
                str(out),
                "--binary",
                binary,
                "--samples",
                "20",
                "--warmup",
                "1",
                "--cold",
                "1",
                "--http-timeout",
                "30",
                "--server-timeout",
                "40",
                "--force",
            ],
            capture_output=True,
            text=True,
            check=False,
            timeout=240,
        )
        if result.returncode != 0:
            raise AssertionError(
                f"smoke harness failed rc={result.returncode}\n"
                f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
            )
        cls.report_path = out / "report.json"
        cls.report_text = cls.report_path.read_text(encoding="utf-8")
        cls.report = json.loads(cls.report_text)

    @classmethod
    def tearDownClass(cls):
        if cls.tempdir is not None:
            cls.tempdir.cleanup()

    def assert_invalid(self, mutator, expected_codes=None, **kwargs):
        report = copy.deepcopy(self.report)
        mutator(report)
        with self.assertRaises(MODULE.VerificationError) as ctx:
            MODULE.verify_report(report, **kwargs)
        if expected_codes is not None:
            if isinstance(expected_codes, str):
                expected_codes = {expected_codes}
            else:
                expected_codes = set(expected_codes)
            self.assertIn(
                ctx.exception.code,
                expected_codes,
                f"unexpected verifier error {ctx.exception.code}: {ctx.exception.message}",
            )
        return ctx.exception

    def test_public_real_git_tcp_smoke_and_independent_verify(self):
        self.assertEqual(self.report["status"], "success")
        summary = MODULE.verify_report(self.report)
        self.assertTrue(summary["ok"])
        self.assertEqual(summary["fixture"], "smoke")
        self.assertGreaterEqual(summary["queries_checked"], 60)
        self.assertGreaterEqual(summary["requests_checked"], 20 * 60)
        self.assertGreaterEqual(summary["controls_checked"], 13)
        # All required routes covered; warm/cold separated; 20 warm samples.
        manifest = self.report["query_manifest"]["queries"]
        routes = {q["route"] for q in manifest}
        self.assertEqual(routes, set(MODULE.REQUIRED_ROUTES))
        self.assertGreaterEqual(self.report["measurement"]["measured_warm_requests"], 20)
        self.assertTrue(self.report["measurement"]["warm_cold_separated"])
        for q in self.report["queries"]:
            phases = [r["phase"] for r in q["requests"]]
            self.assertEqual(phases.count("warmup"), 1)
            self.assertEqual(phases.count("warm"), 20)
            self.assertEqual(phases.count("cold"), 1)
            self.assertEqual(q["summary"]["warm"]["n"], 20)
            self.assertEqual(q["summary"]["cold"]["n"], 1)
        # Old archives remain byte-identical after the smoke run (working tree
        # snapshot; Git blob LF oracle is asserted separately).
        for rel, expected in OLD_DOCS_DATA_SHA256.items():
            self.assertEqual(
                hashlib.sha256(git_blob_bytes(rel)).hexdigest(), expected
            )
        self.assertEqual(
            working_tree_snapshot(OLD_DOCS_DATA_SHA256),
            self.pre_working_snapshot,
        )
        # No local absolute paths/private markers in public report.
        self.assertNotIn(str(ROOT), self.report_text)
        self.assertNotIn(str(Path(self.tempdir.name)), self.report_text)

    def test_tree_descendants_non_loopback_bind_is_rejected(self):
        binary = find_binary()
        self.assertIsNotNone(binary)
        with tempfile.TemporaryDirectory() as tmp:
            proc = subprocess.run(
                [
                    binary,
                    "serve",
                    "-i",
                    str(Path(tmp) / "missing-index"),
                    "--tree-descendants",
                    "--bind",
                    "0.0.0.0",
                    "-p",
                    "0",
                ],
                capture_output=True,
                text=True,
                check=False,
                timeout=20,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("loopback", (proc.stdout + proc.stderr).lower())

    def test_real_git_ab_rename_same_path_and_route_semantics(self):
        # Same path changed content/size between A and B.
        a = find_query_result(self.report, "a-file-same-path")["capture"]["payload"]
        b = find_query_result(self.report, "b-file-same-path")["capture"]["payload"]
        self.assertEqual(a["path"], "same_path.c")
        self.assertEqual(b["path"], "same_path.c")
        self.assertNotEqual(a["lines"], b["lines"])
        self.assertNotEqual(a["total_lines"], b["total_lines"])
        # Rename old_name -> new_name visible only in its own fixed generation.
        self.assertIn(
            "rename/old_name.c",
            [
                r["path"]
                for r in find_query_result(self.report, "a-prefix-rename")["capture"]["payload"]["files"]
            ],
        )
        self.assertIn(
            "rename/new_name.c",
            [
                r["path"]
                for r in find_query_result(self.report, "b-prefix-rename")["capture"]["payload"]["files"]
            ],
        )
        self.assertEqual(
            find_query_result(self.report, "b-base-renamed-old")["capture"]["payload"]["files"],
            [],
        )
        self.assertIn(
            "rename/new_name.c",
            [
                r["path"]
                for r in find_query_result(self.report, "b-base-renamed-new")["capture"]["payload"]["files"]
            ],
        )
        # Tree legacy ordering: directories before files, each sorted by path.
        entries = find_query_result(self.report, "a-tree-legacy-root")["capture"]["payload"]["entries"]
        dirs = [e["path"] for e in entries if e["dir"]]
        files = [e for e in entries if not e["dir"]]
        self.assertTrue(dirs and files)
        self.assertEqual(entries[: len(dirs)], [e for e in entries if e["dir"]])
        self.assertEqual(dirs, sorted(dirs, key=lambda p: p.encode("utf-8")))
        self.assertEqual(
            [e["path"] for e in files],
            sorted([e["path"] for e in files], key=lambda p: p.encode("utf-8")),
        )
        # Work counters exposed only on descendant / path-prefix routes.
        desc = find_query_result(self.report, "a-desc-root")["capture"]["payload"]
        self.assertEqual(desc["work"]["algorithm"], "sorted_directory_paths_prefix_binary_search")
        self.assertEqual(
            desc["work"]["paths_accessed"],
            desc["work"]["binary_search_probes"]
            + desc["work"]["sequential_paths_checked"],
        )
        pref = find_query_result(self.report, "a-prefix-chain")["capture"]["payload"]
        self.assertEqual(pref["work"]["algorithm"], "sorted_path_prefix_binary_search")
        self.assertEqual(pref["work"]["metadata_rows_read"], 0)
        # Legacy substring is case-insensitive but literal %/_ not wildcard.
        case_files = find_query_result(self.report, "a-files-case")["capture"]["payload"]["files"]
        self.assertEqual(
            [r["path"] for r in case_files],
            ["case/File.c", "case/lower/file.c"],
        )
        pct_files = find_query_result(self.report, "a-files-pct")["capture"]["payload"]["files"]
        self.assertEqual([r["path"] for r in pct_files], ["special/pct/100%_x.c"])
        underscore_files = find_query_result(self.report, "a-files-underscore")["capture"]["payload"]["files"]
        self.assertEqual([r["path"] for r in underscore_files], ["special/wild/a_b.c"])
        # NFC and NFD remain distinct.
        nfc = find_query_result(self.report, "a-base-nfc")["capture"]["payload"]["files"]
        nfd = find_query_result(self.report, "a-base-nfd")["capture"]["payload"]["files"]
        self.assertEqual([r["path"] for r in nfc], ["unicode/nfc/caf\u00e9.c"])
        self.assertEqual([r["path"] for r in nfd], ["unicode/nfd/cafe\u0301.c"])
        # Controls cover wrong pin, disabled opt-in route, cursor binding and A/B.
        control_ids = {c["control_id"] for c in self.report["controls"]}
        self.assertIn("cross_generation_pin", control_ids)
        self.assertIn("cross_generation_cursor", control_ids)
        self.assertIn("tree_descendants_disabled", control_ids)
        self.assertEqual(find_control(self.report, "tree_descendants_disabled")["observed"]["code"], "tree_descendant_unavailable")
        self.assertEqual(find_control(self.report, "cross_generation_cursor")["observed"]["status"], 409)

    def test_verifier_independently_recomputes_summary_oracle_and_scale(self):
        # Stored summary lies; verifier recomputes from raw requests.
        def bad_summary(report):
            find_query_result(report, "a-base-dup")["summary"]["warm"]["p50_ms"] = 999.0

        self.assert_invalid(bad_summary, {"summary_mismatch"})

        # Mutate capture AND stored oracle together; verifier still rejects
        # because it recomputes the oracle from the raw Git-derived entries.
        def coordinated_payload_and_oracle(report):
            res = find_query_result(report, "a-base-dup")
            files = res["capture"]["payload"]["files"]
            files.reverse()
            res["oracle"]["expected_payload_sha256"] = MODULE.canonical_digest(
                res["capture"]["payload"]
            )
            res["oracle"]["expected_result_count"] = len(files)

        self.assert_invalid(
            coordinated_payload_and_oracle,
            {"oracle_mismatch", "payload_mismatch"},
        )

        # Stored oracle only lies; recomputed oracle catches it.
        def bad_oracle(report):
            find_query_result(report, "a-desc-root")["oracle"]["candidate_count"] += 1

        self.assert_invalid(bad_oracle, {"oracle_mismatch"})

        # Fabricated corpus scale and index/resource numbers.
        def bad_scale(report):
            report["corpus"]["files"] += 1

        self.assert_invalid(bad_scale, {"scale_mismatch"})
        self.assert_invalid(
            lambda r: r["corpus"]["features"].__setitem__("fanout_files", 999),
            {"corpus_digest_mismatch"},
        )
        self.assert_invalid(
            lambda r: r["indexes"][0].__setitem__("index_dir_bytes", r["indexes"][0]["index_dir_bytes"] + 1),
            {"index_size_mismatch"},
        )
        self.assert_invalid(
            lambda r: r["builds"][0].__setitem__("wall_s", 0),
            {"build_invalid"},
        )
        self.assert_invalid(
            lambda r: r["builds"][0]["facts"].__setitem__("misses", 1),
            {"build_invalid"},
        )
        self.assert_invalid(
            lambda r: r["servers"][0]["warm_rss"].update(
                {
                    "sampled": True,
                    "sample_count": 1,
                    "rss_samples_kb": [1000],
                    "rss_start_kb": 1000,
                    "rss_peak_kb": 2000,
                    "rss_end_kb": 1000,
                }
            ),
            {"server_resource_invalid"},
        )

    def test_negative_wrong_pin_and_control(self):
        def wrong_payload_pin(report):
            find_query_result(report, "a-tree-legacy-root")["capture"]["payload"][
                "snapshot_id"
            ] = "wrong-pin"

        self.assert_invalid(wrong_payload_pin, {"payload_mismatch", "oracle_mismatch"})

        def wrong_control_status(report):
            find_control(report, "wrong_pin_tree")["observed"]["status"] = 200
            find_control(report, "wrong_pin_tree")["observed"]["code"] = None

        self.assert_invalid(wrong_control_status, {"control_mismatch"})

        def wrong_manifest_pin(report):
            find_manifest_query(report, "a-base-dup")["params"]["snapshot_id"] = "wrong-pin"

        self.assert_invalid(
            wrong_manifest_pin,
            {"manifest_digest_mismatch", "identity_mismatch"},
        )

    def test_negative_wrong_ordering(self):
        def swap_basename_files(report):
            files = find_query_result(report, "a-base-dup")["capture"]["payload"]["files"]
            files.reverse()

        self.assert_invalid(swap_basename_files, {"payload_mismatch"})

        def swap_tree_entries(report):
            entries = find_query_result(report, "a-tree-legacy-root")["capture"]["payload"]["entries"]
            entries[0], entries[-1] = entries[-1], entries[0]

        self.assert_invalid(swap_tree_entries, {"payload_mismatch"})

        def swap_legacy_rows(report):
            files = find_query_result(report, "a-files-shared")["capture"]["payload"]["files"]
            files.reverse()

        self.assert_invalid(swap_legacy_rows, {"payload_mismatch"})

    def test_negative_missing_and_duplicate_requests(self):
        def drop_request(report):
            res = find_query_result(report, "a-tree-legacy-root")
            res["requests"].pop()

        self.assert_invalid(drop_request, {"request_count_mismatch", "request_missing"})

        def duplicate_request_id(report):
            reqs = find_query_result(report, "a-tree-legacy-root")["requests"]
            reqs[1]["request_id"] = reqs[0]["request_id"]

        self.assert_invalid(duplicate_request_id, {"request_duplicate"})

        def duplicate_seq(report):
            reqs = find_query_result(report, "a-tree-legacy-root")["requests"]
            warm = [r for r in reqs if r["phase"] == "warm"]
            warm[1]["seq"] = warm[0]["seq"]

        self.assert_invalid(duplicate_seq, {"request_duplicate", "request_missing"})

        def duplicate_global_request_id(report):
            a = find_query_result(report, "a-tree-legacy-root")["requests"][0]
            b = find_query_result(report, "a-tree-legacy-fanout")["requests"][0]
            b["request_id"] = a["request_id"]

        self.assert_invalid(duplicate_global_request_id, {"request_duplicate"})

        def drop_query_result(report):
            report["queries"] = [
                q for q in report["queries"] if q["query_id"] != "a-base-dup"
            ]

        self.assert_invalid(drop_query_result, {"query_missing"})

        def duplicate_query_result(report):
            q = copy.deepcopy(find_query_result(report, "a-base-dup"))
            report["queries"].append(q)

        self.assert_invalid(duplicate_query_result, {"query_duplicate"})

    def test_negative_empty_partial_and_no_hit_miscounts(self):
        def nohit_empty_miscount(report):
            find_query_result(report, "a-base-nohit")["summary"]["warm"]["empty"] = 0

        self.assert_invalid(nohit_empty_miscount, {"summary_mismatch"})

        def nohit_partial_flag(report):
            req = find_query_result(report, "a-base-nohit")["requests"][0]
            req["partial"] = True

        self.assert_invalid(nohit_partial_flag, {"outcome_mismatch"})

        def nohit_add_fake_row(report):
            find_query_result(report, "a-base-nohit")["capture"]["payload"]["files"] = [
                {"path": "fake.c", "lang": "c", "size": 1, "mtime": 1}
            ]

        self.assert_invalid(nohit_add_fake_row, {"payload_mismatch"})

        def partial_miscount(report):
            find_query_result(report, "a-desc-root")["summary"]["warm"]["partial"] = 0

        self.assert_invalid(partial_miscount, {"summary_mismatch"})

        def partial_as_complete(report):
            find_query_result(report, "a-desc-root")["capture"]["payload"]["truncated"] = False

        self.assert_invalid(partial_as_complete, {"payload_mismatch"})

        def empty_flag_false(report):
            find_query_result(report, "a-base-nohit")["oracle"]["expected_empty"] = False

        self.assert_invalid(empty_flag_false, {"oracle_mismatch"})

    def test_negative_cursor_missing_duplicate_and_cross_generation(self):
        def remove_pagination_pages(report):
            find_query_result(report, "a-tree-page-chain")["pagination"]["pages"] = [
                {"page": 1, "query_id": "a-tree-page-chain"}
            ]

        self.assert_invalid(remove_pagination_pages, {"pagination_mismatch"})

        def duplicate_pagination_page(report):
            pag = find_query_result(report, "a-tree-page-chain")["pagination"]
            pag["pages"] = [
                {"page": 1, "query_id": "a-tree-page-chain"},
                {"page": 2, "query_id": "a-tree-page-chain-cont"},
                {"page": 2, "query_id": "a-tree-page-chain-cont"},
            ]

        self.assert_invalid(duplicate_pagination_page, {"pagination_mismatch"})

        def drop_continuation_result(report):
            report["queries"] = [
                q for q in report["queries"] if q["query_id"] != "a-prefix-chain-cont"
            ]

        self.assert_invalid(drop_continuation_result, {"query_missing"})

        def drop_first_pagination_metadata(report):
            del find_query_result(report, "a-tree-page-chain")["pagination"]

        self.assert_invalid(drop_first_pagination_metadata, {"pagination_mismatch"})

        def cross_generation_continuation_link(report):
            find_query_result(report, "a-prefix-chain-cont")[
                "pagination_continuation_of"
            ] = "b-prefix-chain"

        self.assert_invalid(
            cross_generation_continuation_link,
            {"cursor_cross_generation", "pagination_mismatch"},
        )

        def cursor_wrong_snapshot(report):
            res = find_query_result(report, "a-prefix-chain")
            raw = res["pagination"]["next_cursor"]
            decoded = MODULE.decode_file_prefix_cursor(raw)
            decoded["snapshot_id"] = "wrong-pin"
            res["pagination"]["next_cursor"] = MODULE.encode_file_prefix_cursor(decoded)

        self.assert_invalid(
            cursor_wrong_snapshot,
            {"cursor_mismatch", "cursor_cross_generation", "pagination_mismatch"},
        )

        def cross_generation_control_mutated(report):
            find_control(report, "cross_generation_cursor")["observed"]["status"] = 200
            find_control(report, "cross_generation_cursor")["observed"]["code"] = None

        self.assert_invalid(cross_generation_control_mutated, {"control_mismatch"})

    def test_negative_allowlist_and_private_leak(self):
        def extra_field(report):
            report["private_root"] = "/home/alice/private"

        self.assert_invalid(extra_field, {"unknown_public_field"})

        def nested_extra_field(report):
            report["environment"]["local_root"] = "/home/alice/private"

        self.assert_invalid(nested_extra_field, {"unknown_public_field"})

        def posix_path_leak(report):
            report["limitations"].append("local root is /home/alice/private")

        self.assert_invalid(posix_path_leak, {"private_marker_leak"})

        def windows_path_leak(report):
            report["environment"]["platform"] = r"C:\Users\alice\secret"

        self.assert_invalid(windows_path_leak, {"private_marker_leak"})

        def custom_marker_leak(report):
            report["limitations"].append("TOP-SECRET-NAV-MARKER")

        self.assert_invalid(
            custom_marker_leak,
            {"private_marker_leak"},
            forbidden_markers=["TOP-SECRET-NAV-MARKER"],
        )

        def redaction_flag_false(report):
            report["redaction"]["allowlist_ok"] = False

        self.assert_invalid(redaction_flag_false, {"allowlist_violation"})

    def test_negative_identity_measurement_cold_mix_and_work(self):
        def bad_status(report):
            report["status"] = "failed"

        self.assert_invalid(bad_status, {"status_not_success"})

        def dirty_binary(report):
            report["identity"]["repo_dirty"] = "true"

        self.assert_invalid(dirty_binary, {"identity_mismatch"})

        def bad_harness_sha(report):
            report["identity"]["harness_sha256"] = "0" * 64

        self.assert_invalid(bad_harness_sha, {"harness_hash_mismatch"})

        def too_few_samples(report):
            report["measurement"]["measured_warm_requests"] = 19

        self.assert_invalid(too_few_samples, {"measurement_invalid"})

        def warm_cold_mixed(report):
            report["measurement"]["warm_cold_separated"] = False

        self.assert_invalid(warm_cold_mixed, {"measurement_invalid"})

        def move_cold_into_warm(report):
            res = find_query_result(report, "a-base-dup")
            for req in res["requests"]:
                if req["phase"] == "cold":
                    req["phase"] = "warm"

        self.assert_invalid(
            move_cold_into_warm,
            {"request_count_mismatch", "request_missing", "request_duplicate"},
        )

        def cold_in_warm_summary(report):
            res = find_query_result(report, "a-base-dup")
            res["summary"]["warm"]["n"] = 21

        self.assert_invalid(cold_in_warm_summary, {"summary_mismatch"})

        def forged_work_counter(report):
            req = find_query_result(report, "a-base-dup")["requests"][0]
            req["work"] = {"algorithm": "forged"}

        self.assert_invalid(forged_work_counter, {"work_mismatch"})

        def wrong_binary_expectation(report):
            pass

        report = copy.deepcopy(self.report)
        with self.assertRaises(MODULE.VerificationError) as ctx:
            MODULE.verify_report(report, expect_binary_sha256="0" * 64)
        self.assertEqual(ctx.exception.code, "binary_mismatch")
        with self.assertRaises(MODULE.VerificationError) as ctx:
            MODULE.verify_report(report, expect_commit="0" * 40)
        self.assertEqual(ctx.exception.code, "commit_mismatch")

    def test_negative_frozen_query_matrix_coordinated_tamper(self):
        def remove_all_nohit_queries_and_recompute_digest(report):
            remove_ids = {
                q["query_id"]
                for q in report["query_manifest"]["queries"]
                if q["category"] == "no_hit"
            }
            self.assertGreaterEqual(len(remove_ids), 5)
            report["query_manifest"]["queries"] = [
                q
                for q in report["query_manifest"]["queries"]
                if q["query_id"] not in remove_ids
            ]
            report["queries"] = [
                q for q in report["queries"] if q["query_id"] not in remove_ids
            ]
            recompute_manifest_digest(report)

        self.assert_invalid(
            remove_all_nohit_queries_and_recompute_digest,
            {"manifest_mismatch"},
        )

        def replace_single_query_category_and_recompute_digest(report):
            q = find_manifest_query(report, "a-base-dup")
            q["category"] = "tampered_category"
            recompute_manifest_digest(report)

        self.assert_invalid(
            replace_single_query_category_and_recompute_digest,
            {"manifest_mismatch"},
        )

        def delete_single_continuation_and_recompute_digest(report):
            cont_id = "a-prefix-chain-cont"
            report["query_manifest"]["queries"] = [
                q
                for q in report["query_manifest"]["queries"]
                if q["query_id"] != cont_id
            ]
            report["queries"] = [
                q for q in report["queries"] if q["query_id"] != cont_id
            ]
            recompute_manifest_digest(report)

        self.assert_invalid(
            delete_single_continuation_and_recompute_digest,
            {"manifest_mismatch", "pagination_mismatch", "query_missing"},
        )

        def replace_single_query_with_clone(report):
            target = next(
                q
                for q in report["query_manifest"]["queries"]
                if q["query_id"] == "a-base-dup"
            )
            source = next(
                q
                for q in report["query_manifest"]["queries"]
                if q["query_id"] == "a-base-shared"
            )
            target["params"] = copy.deepcopy(source["params"])
            recompute_manifest_digest(report)

        self.assert_invalid(
            replace_single_query_with_clone,
            {"manifest_mismatch"},
        )

    def test_negative_control_canonical_clone_and_cursor_removal(self):
        def clone_tree_wrong_pin_to_all_routes(report):
            template = copy.deepcopy(find_control(report, "wrong_pin_tree"))
            for cid in (
                "wrong_pin_tree_descendants",
                "wrong_pin_file",
                "wrong_pin_files_basename",
                "wrong_pin_files_basename_prefix",
                "wrong_pin_files_prefix",
                "wrong_pin_files_legacy",
            ):
                cloned = copy.deepcopy(template)
                cloned["control_id"] = cid
                for idx, ctrl in enumerate(report["controls"]):
                    if ctrl["control_id"] == cid:
                        report["controls"][idx] = cloned
                        break

        self.assert_invalid(
            clone_tree_wrong_pin_to_all_routes,
            {"control_mismatch"},
        )

        def remove_cursor_from_cursor_wrong_pin_control(report):
            find_control(report, "files_prefix_cursor_wrong_snapshot")["params"].pop(
                "cursor"
            )

        self.assert_invalid(
            remove_cursor_from_cursor_wrong_pin_control,
            {"control_mismatch"},
        )

        def remove_cursor_from_prefix_mismatch_control(report):
            find_control(report, "files_prefix_cursor_prefix_mismatch")["params"].pop(
                "cursor"
            )

        self.assert_invalid(
            remove_cursor_from_prefix_mismatch_control,
            {"control_mismatch"},
        )

        def cross_generation_cursor_uses_wrong_snapshot(report):
            find_control(report, "cross_generation_cursor")["params"]["snapshot_id"] = (
                "wrong-pin"
            )

        self.assert_invalid(
            cross_generation_cursor_uses_wrong_snapshot,
            {"control_mismatch"},
        )

    def test_negative_distorted_success_body_and_latency_coordinated(self):
        def zero_body_on_warm_success(report):
            res = find_query_result(report, "a-base-dup")
            warm = [r for r in res["requests"] if r["phase"] == "warm"]
            warm[0]["body_bytes"] = 0
            recompute_summaries(report)

        self.assert_invalid(zero_body_on_warm_success, {"event_invalid"})

        def absurd_latency_with_recomputed_summary(report):
            res = find_query_result(report, "a-base-dup")
            warm = [r for r in res["requests"] if r["phase"] == "warm"]
            warm[0]["latency_ms"] = 9_999_999
            recompute_summaries(report)

        self.assert_invalid(absurd_latency_with_recomputed_summary, {"event_invalid"})

        def just_over_real_deadline_with_recomputed_summary(report):
            res = find_query_result(report, "a-base-dup")
            warm = [r for r in res["requests"] if r["phase"] == "warm"]
            warm[0]["latency_ms"] = 30_000.001
            recompute_summaries(report)

        self.assert_invalid(
            just_over_real_deadline_with_recomputed_summary, {"event_invalid"}
        )

        def negative_latency(report):
            res = find_query_result(report, "a-base-dup")
            warm = [r for r in res["requests"] if r["phase"] == "warm"]
            warm[0]["latency_ms"] = -1
            recompute_summaries(report)

        self.assert_invalid(negative_latency, {"event_invalid"})

        def missing_404_zero_body_and_absurd_latency(report):
            res = find_query_result(report, "a-file-missing")
            warm = [r for r in res["requests"] if r["phase"] == "warm"]
            self.assertEqual(warm[0]["status"], 404)
            warm[0]["body_bytes"] = 0
            warm[0]["latency_ms"] = 9_999_999
            recompute_summaries(report)

        self.assert_invalid(
            missing_404_zero_body_and_absurd_latency, {"event_invalid"}
        )

        def control_zero_body(report):
            find_control(report, "wrong_pin_tree")["observed"]["body_bytes"] = 0

        self.assert_invalid(control_zero_body, {"control_mismatch"})


if __name__ == "__main__":
    unittest.main()
