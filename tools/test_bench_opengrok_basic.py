#!/usr/bin/env python3
"""Unit, CLI boundary and verifier negative-control tests for #162 OpenGrok comparison."""

from __future__ import annotations

import copy
import hashlib
import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
TASKS_PATH = TOOLS / "real-project-opengrok-comparison.tasks.json"
CORPUS_MANIFEST_PATH = ROOT / "docs" / "data" / "linux-v6.12-sched.manifest.json"
TOOLCHAIN_PATH = TOOLS / "opengrok-basic.toolchain.json"
ARTIFACT_PATH = ROOT / "docs" / "data" / "opengrok-linux-v6.12-8dfdec5.results.json"
VERIFIER_PATH = TOOLS / "verify_opengrok_comparison_report.py"
BENCH_PATH = TOOLS / "bench-opengrok-basic.py"

spec = importlib.util.spec_from_file_location("verify_opengrok_comparison_report", VERIFIER_PATH)
assert spec is not None and spec.loader is not None
V = importlib.util.module_from_spec(spec)
spec.loader.exec_module(V)

bench_spec = importlib.util.spec_from_file_location("bench_opengrok_basic", BENCH_PATH)
assert bench_spec is not None and bench_spec.loader is not None
B = importlib.util.module_from_spec(bench_spec)
bench_spec.loader.exec_module(B)


def git_output(*args: str) -> str:
    return subprocess.check_output(["git", "-C", str(ROOT), *args], text=True).strip()


def git_head_commit() -> str:
    return git_output("rev-parse", "HEAD")


def find_fresh_same_tree_commit() -> str | None:
    """Find a real non-baseline commit object with the pinned production tree."""
    head = git_head_commit()
    candidates = [head]
    revs = subprocess.run(
        ["git", "-C", str(ROOT), "rev-list", "--all", "--max-count=100"],
        capture_output=True,
        text=True,
        timeout=30,
    )
    if revs.returncode == 0:
        candidates.extend(x.strip() for x in revs.stdout.splitlines() if x.strip())
    seen = set()
    for commit in candidates:
        if commit in seen or commit == V.EXPECTED_BASELINE_COMMIT:
            continue
        seen.add(commit)
        exists = subprocess.run(
            ["git", "-C", str(ROOT), "cat-file", "-e", f"{commit}^{{commit}}"],
            capture_output=True,
            timeout=30,
        )
        if exists.returncode != 0:
            continue
        tree = subprocess.check_output(
            ["git", "-C", str(ROOT), "ls-tree", "-r", "--full-tree", commit, "--", *V.PRODUCTION_TREE_SCOPE]
        )
        if hashlib.sha256(tree).hexdigest() == V.EXPECTED_PRODUCTION_TREE_SHA256:
            return commit
    return None


def make_tree_mismatched_commit() -> str:
    empty_tree = "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
    return subprocess.check_output(
        ["git", "-C", str(ROOT), "-c", "user.name=OpenXref Test", "-c", "user.email=test@example.invalid", "commit-tree", empty_tree, "-m", "synthetic mismatched tree for negative control"],
        text=True,
    ).strip()


class ManifestTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tasks = json.loads(TASKS_PATH.read_text(encoding="utf-8"))
        cls.corpus = json.loads(CORPUS_MANIFEST_PATH.read_text(encoding="utf-8"))
        cls.toolchain = json.loads(TOOLCHAIN_PATH.read_text(encoding="utf-8"))

    def test_manifest_matches_pinned_corpus_and_toolchain(self):
        V.validate_manifest(self.tasks, self.corpus, self.toolchain)
        self.assertEqual(self.tasks["schema"], "openxref-opengrok-basic-comparison-tasks-v1")
        self.assertEqual(len(self.tasks["queries"]), 12)
        self.assertEqual([q["id"] for q in self.tasks["queries"]], V.EXPECTED_QUERY_IDS)
        self.assertEqual(self.tasks["corpus"]["commit"], "adc218676eef25575469234709c2d87185ca223a")
        self.assertEqual(self.tasks["corpus"]["file_count"], 7)
        self.assertEqual(self.tasks["corpus"]["total_bytes"], 801013)
        self.assertEqual(self.tasks["corpus"]["digest_sha256"], "fdcaa89fe26e298babbce094a596b5930b7d0e2f63c63848bfab6e87cc974d06")
        self.assertEqual(self.toolchain["opengrok"]["version"], "1.15.1")
        self.assertEqual(self.toolchain["tomcat"]["version"], "10.1.62")
        self.assertEqual(self.toolchain["ctags"]["version"], "6.2.1")
        self.assertEqual(self.toolchain["java"]["required_major"], 21)
        self.assertEqual(len(self.toolchain["ctags"]["packages"]), 11)
        self.assertEqual(self.tasks["corpus"]["capture_commit_expected"], "773392c76a50a523b939b51487c31bc5a40a4534")
        self.assertEqual(set(self.toolchain["ctags"]["profiles"].keys()), {"windows_msys2_reference", "posix_native_source"})
        self.assertEqual(self.toolchain["ctags"]["profiles"]["posix_native_source"]["source_archive"]["sha256"], "2c63efe9e0e083dc50e6fdd8c5414781cc8873d8c8940cf553c01870ed962f8c")
        self.assertEqual(self.toolchain["openxref"]["baseline_commit"], "8dfdec541ea0c9253ab2827664d664786cb89afd")
        self.assertEqual(self.toolchain["openxref"]["index_format"], 22)
        self.assertEqual(self.toolchain["openxref"]["baseline_production_tree_sha256"], V.EXPECTED_PRODUCTION_TREE_SHA256)
        native_spec = self.toolchain["ctags"]["profiles"]["posix_native_source"]
        self.assertEqual(native_spec["source_attribution"], "observed_native_binary_reference_source_unverified")
        self.assertEqual(native_spec["verified_source_attribution"], "local_source_build_evidence_matched")
        self.assertEqual(self.toolchain["ctags"]["profiles"]["windows_msys2_reference"]["source_attribution"], "msys2_packages")

    def test_frozen_truth_oracle_counts(self):
        by_id = {q["id"]: q for q in self.tasks["queries"]}
        expected = {
            "literal_detach_tasks": (("literal_ci", 7, 7),),
            "literal_sugov_update_single_freq": (("literal_ci", 3, 3),),
            "literal_config_smp_upper": (("literal_ci", 122, 122),),
            "case_variant_config_smp_lower": (("literal_ci", 122, 122),),
            "literal_no_hit": (("literal_ci", 0, 0),),
            "token_boundary_pick_next_task_fair": (("literal_ci", 8, 8), ("token_ci", 6, None)),
            "substring_vs_token_update_load_avg": (("literal_ci", 43, 43), ("token_ci", 20, None)),
            "space_multiterm_static_void_sugov": (("literal_ci", 1, 1), ("openxref_multiterm_ci", 49, 72), ("opengrok_token_multiterm_ci", 48, None)),
            "punctuation_include_return_cap": (("literal_ci", 184, 184), ("opengrok_token_multiterm_ci", 194, None), ("opengrok_token_multiterm_capped20", 61, None)),
            "query_syntax_error_include_linux_sched": (("literal_ci", 1, 1), ("openxref_multiterm_ci", 75, 76)),
        }
        for qid, specs in expected.items():
            oracles = by_id[qid]["truth"]["oracles"]
            for name, line_count, occ_count in specs:
                o = oracles[name]
                self.assertEqual(o["line_count"], line_count, (qid, name))
                self.assertEqual(o["lines_sha256"], V.sha256_json(o["lines"]))
                if occ_count is not None:
                    self.assertEqual(o["occurrence_count"], occ_count, (qid, name))
        self.assertEqual(by_id["exact_filename_fair_c"]["truth"]["oracles"]["file_set"]["paths"], ["kernel/sched/fair.c"])
        self.assertEqual(by_id["candidate_filename_pelt"]["truth"]["oracles"]["file_set"]["paths"], ["kernel/sched/pelt.c", "kernel/sched/pelt.h"])
        self.assertTrue(by_id["punctuation_include_return_cap"]["openxref"]["expected"]["truncated"])
        self.assertEqual(by_id["punctuation_include_return_cap"]["openxref"]["expected"]["next_offset"], 20)
        self.assertTrue(by_id["query_syntax_error_include_linux_sched"]["opengrok"]["expected"]["http_error"])
        self.assertEqual(by_id["query_syntax_error_include_linux_sched"]["opengrok"]["expected"]["status"], 400)

    def test_manifest_tampering_rejected(self):
        tampered = copy.deepcopy(self.tasks)
        tampered["queries"][0]["truth"]["oracles"]["literal_ci"]["lines"][0]["line_sha256"] = "0" * 64
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_manifest(tampered, self.corpus, self.toolchain)
        self.assertEqual(ctx.exception.code, "truth_mismatch")

        tampered = copy.deepcopy(self.tasks)
        tampered["queries"][0]["truth"]["oracles"]["literal_ci"]["lines_sha256"] = "0" * 64
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_manifest(tampered, self.corpus, self.toolchain)
        self.assertEqual(ctx.exception.code, "truth_mismatch")

        tampered = copy.deepcopy(self.tasks)
        tampered["queries"][0]["openxref"]["expected"]["hits_returned"] = 8
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_manifest(tampered, self.corpus, self.toolchain)
        self.assertEqual(ctx.exception.code, "truth_mismatch")

        tampered = copy.deepcopy(self.tasks)
        tampered["queries"].pop()
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_manifest(tampered, self.corpus, self.toolchain)
        self.assertEqual(ctx.exception.code, "task_set_mismatch")

        tampered = copy.deepcopy(self.tasks)
        tampered["corpus"]["digest_sha256"] = "0" * 64
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_manifest(tampered, self.corpus, self.toolchain)
        self.assertEqual(ctx.exception.code, "corpus_mismatch")

        tampered = copy.deepcopy(self.tasks)
        tampered["corpus"]["capture_commit_expected"] = "0" * 40
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_manifest(tampered, self.corpus, self.toolchain)
        self.assertEqual(ctx.exception.code, "corpus_mismatch")


class ReportVerifierNegativeControlTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not ARTIFACT_PATH.exists():
            raise unittest.SkipTest(f"artifact missing: {ARTIFACT_PATH}")
        cls.tasks = json.loads(TASKS_PATH.read_text(encoding="utf-8"))
        cls.corpus_manifest = json.loads(CORPUS_MANIFEST_PATH.read_text(encoding="utf-8"))
        cls.toolchain = json.loads(TOOLCHAIN_PATH.read_text(encoding="utf-8"))
        cls.toolchain_sha = hashlib.sha256(TOOLCHAIN_PATH.read_bytes()).hexdigest()
        cls.report = json.loads(ARTIFACT_PATH.read_text(encoding="utf-8"))

    def mutate_and_expect(self, mutate, expected_code):
        report = copy.deepcopy(self.report)
        mutate(report)
        with self.assertRaises(V.VerifyError) as ctx:
            V.verify_report(report, self.tasks, self.corpus_manifest, self.toolchain, self.toolchain_sha)
        self.assertEqual(ctx.exception.code, expected_code, ctx.exception.message)

    def test_real_artifact_passes_verification(self):
        result = V.verify_report(self.report, self.tasks, self.corpus_manifest, self.toolchain, self.toolchain_sha)
        self.assertTrue(result["ok"])
        self.assertEqual(result["query_count"], 12)
        self.assertEqual(result["comparable_queries"], 7)
        self.assertEqual(result["comparable_matched"], 7)
        self.assertEqual(result["non_equivalent_queries"], 5)
        self.assertEqual(result["expected_http_error_queries"], 1)
        self.assertEqual(result["truncated_queries"], 1)
        self.assertEqual(result["checked_query_repeats"], 36)
        self.assertEqual(result["checked_product_repeats"], 72)
        self.assertFalse(result["binary_dirty"])
        self.assertEqual(result["opengrok_version"], "1.15.1")
        self.assertEqual(result["ctags_version"], "6.2.1")
        self.assertEqual(result["java_version"], "21.0.10+7-LTS")
        self.assertEqual(result["corpus_commit"], "adc218676eef25575469234709c2d87185ca223a")

    # --- query/corpus/binary/toolchain identity -------------------------
    def test_missing_extra_or_reordered_query_rejected(self):
        def missing(r):
            r["queries"].pop()
        self.mutate_and_expect(missing, "task_set_mismatch")

        def duplicate(r):
            r["queries"].append(copy.deepcopy(r["queries"][0]))
        self.mutate_and_expect(duplicate, "task_set_mismatch")

        def reorder(r):
            r["queries"][0], r["queries"][1] = r["queries"][1], r["queries"][0]
        self.mutate_and_expect(reorder, "task_set_mismatch")

    def test_corpus_tamper_rejected(self):
        def commit(r):
            r["corpus"]["commit"] = "0" * 40
        self.mutate_and_expect(commit, "corpus_mismatch")

        def digest(r):
            r["corpus"]["digest_sha256"] = "0" * 64
        self.mutate_and_expect(digest, "corpus_mismatch")

        def files(r):
            r["corpus"]["files"][0]["sha256"] = "0" * 64
        self.mutate_and_expect(files, "corpus_mismatch")

        def capture_commit(r):
            r["corpus"]["capture"]["capture_commit"] = "zz"
        self.mutate_and_expect(capture_commit, "corpus_mismatch")

        def upstream(r):
            r["corpus"]["capture"]["upstream_blobs_unchanged"] = False
        self.mutate_and_expect(upstream, "corpus_mismatch")

        def git_show(r):
            r["corpus"]["capture"]["truth_read_via"] = "product API output"
        self.mutate_and_expect(git_show, "corpus_mismatch")

        def source_root(r):
            r["corpus"]["capture"]["opengrok_source_root"] = "copied with .git history"
        self.mutate_and_expect(source_root, "corpus_mismatch")

    def test_binary_tamper_rejected(self):
        def dirty(r):
            r["binary"]["build_info"]["dirty"] = True
            r["binary"]["build_info"]["dirty_label"] = "true"
        self.mutate_and_expect(dirty, "binary_invalid")

        def bad_commit(r):
            r["binary"]["build_info"]["commit"] = "not-a-sha"
        self.mutate_and_expect(bad_commit, "binary_invalid")

        def bad_head(r):
            r["binary"]["repo_head"] = "zz"
        self.mutate_and_expect(bad_head, "binary_invalid")

        def zero_size(r):
            r["binary"]["size"] = 0
        self.mutate_and_expect(zero_size, "binary_invalid")

    def test_toolchain_tamper_rejected(self):
        def manifest_hash(r):
            r["toolchain"]["manifest"]["sha256"] = "0" * 64
        self.mutate_and_expect(manifest_hash, "toolchain_mismatch")

        def og_version(r):
            r["toolchain"]["opengrok"]["version"] = "1.15.0"
        self.mutate_and_expect(og_version, "toolchain_mismatch")

        def og_rev(r):
            r["toolchain"]["opengrok"]["revision"] = "0" * 40
        self.mutate_and_expect(og_rev, "toolchain_mismatch")

        def og_jar(r):
            r["toolchain"]["opengrok"]["jar_sha256"] = "0" * 64
        self.mutate_and_expect(og_jar, "toolchain_mismatch")

        def og_source(r):
            r["toolchain"]["opengrok"]["source_archive"]["url"] = "https://example.invalid/opengrok.tar.gz"
        self.mutate_and_expect(og_source, "toolchain_mismatch")

        def tomcat_version(r):
            r["toolchain"]["tomcat"]["version"] = "10.1.63"
        self.mutate_and_expect(tomcat_version, "toolchain_mismatch")

        def tomcat_jar(r):
            r["toolchain"]["tomcat"]["catalina_jar_sha256"] = "0" * 64
        self.mutate_and_expect(tomcat_jar, "toolchain_mismatch")

        def ctags_version(r):
            r["toolchain"]["ctags"]["version"] = "5.9"
        self.mutate_and_expect(ctags_version, "toolchain_mismatch")

        def ctags_exe(r):
            r["toolchain"]["ctags"]["executable_sha256"] = "0" * 64
        self.mutate_and_expect(ctags_exe, "toolchain_mismatch")

        def ctags_packages(r):
            r["toolchain"]["ctags"]["packages"][0]["sha256"] = "0" * 64
        self.mutate_and_expect(ctags_packages, "toolchain_mismatch")

        def java_version(r):
            r["toolchain"]["java"]["version"] = "21.0.13+1-LTS"
        self.mutate_and_expect(java_version, "toolchain_mismatch")

        def java_major(r):
            r["toolchain"]["java"]["major"] = 17
        self.mutate_and_expect(java_major, "toolchain_mismatch")

        def java_output(r):
            r["toolchain"]["java"]["version_output"] = "openjdk version \"21.0.10\" other output"
        self.mutate_and_expect(java_output, "toolchain_mismatch")

        def java_vendor(r):
            r["toolchain"]["java"]["vendor"] = "Other Vendor"
        self.mutate_and_expect(java_vendor, "toolchain_mismatch")

        def sources(r):
            r["toolchain"]["sources"]["ctags_packages"] = []
        self.mutate_and_expect(sources, "toolchain_mismatch")

        def run_method(r):
            r["toolchain"]["run_method"]["source_control"] = "git history indexed"
        self.mutate_and_expect(run_method, "toolchain_mismatch")

    def test_warmup_zero_and_fixed_identity_mutations_rejected(self):
        def warmup_zero(r):
            r["benchmark"]["warmup"] = 0
            r["warm_repeats"]["warmup_passes"] = 0
        self.mutate_and_expect(warmup_zero, "aggregate_mismatch")

        def warmup_passes_zero(r):
            r["warm_repeats"]["warmup_passes"] = 0
        self.mutate_and_expect(warmup_passes_zero, "aggregate_mismatch")

        def capture_zero(r):
            r["corpus"]["capture"]["capture_commit"] = "0" * 40
        self.mutate_and_expect(capture_zero, "corpus_mismatch")

        def binary_commit_zero(r):
            r["binary"]["build_info"]["commit"] = "0" * 40
        self.mutate_and_expect(binary_commit_zero, "binary_invalid")

        def format_both_one(r):
            r["binary"]["build_info"]["index_format"] = 1
            r["index"]["index_format"] = 1
        self.mutate_and_expect(format_both_one, "binary_invalid")

        def binding_prod_false(r):
            r["binary"]["build_binding"]["production_tree_matches_baseline"] = False
        self.mutate_and_expect(binding_prod_false, "binary_invalid")

        def binding_reference_tamper(r):
            r["binary"]["build_binding"]["baseline_reference_binary"]["platform"] = "Other"
        self.mutate_and_expect(binding_reference_tamper, "binary_invalid")

        def binding_sha_tamper(r):
            r["binary"]["build_binding"]["binary_sha256"] = "0" * 64
        self.mutate_and_expect(binding_sha_tamper, "binary_invalid")

    def test_fresh_clean_build_binding_accepted_and_kind_checked(self):
        head = git_head_commit()

        def tree_matches(commit: str) -> bool:
            exists = subprocess.run(
                ["git", "-C", str(ROOT), "cat-file", "-e", f"{commit}^{{commit}}"],
                capture_output=True,
                timeout=30,
            )
            if exists.returncode != 0:
                return False
            tree = subprocess.check_output(
                ["git", "-C", str(ROOT), "ls-tree", "-r", "--full-tree", commit, "--", *V.PRODUCTION_TREE_SCOPE]
            )
            return hashlib.sha256(tree).hexdigest() == V.EXPECTED_PRODUCTION_TREE_SHA256

        # A legitimate fresh-clean-build positive needs an actual commit object
        # whose production tree matches the pinned baseline. In a shallow CI
        # checkout that older tools/docs-only commit may not be present; the
        # negative controls below run either way.
        candidates = [head] + [
            c.strip()
            for c in subprocess.run(
                ["git", "-C", str(ROOT), "rev-list", "--all", "--max-count=100"],
                capture_output=True,
                text=True,
                timeout=30,
            ).stdout.splitlines()
            if c.strip()
        ]
        fresh_commit = next((c for c in candidates if tree_matches(c)), None)
        report = copy.deepcopy(self.report)
        report["binary"]["sha256"] = "11" * 32
        report["binary"]["size"] = 12345678
        report["binary"]["build_info"]["commit"] = head
        report["binary"]["build_binding"].update({
            "kind": "fresh_clean_build_same_production_tree",
            "binary_build_commit": head,
            "binary_sha256": "11" * 32,
            "binary_size": 12345678,
        })
        report["binary"]["build_binding"]["production_tree_compare"]["binary_build_commit"] = head
        if fresh_commit is not None:
            report["binary"]["build_info"]["commit"] = fresh_commit
            report["binary"]["build_binding"]["binary_build_commit"] = fresh_commit
            report["binary"]["build_binding"]["production_tree_compare"]["binary_build_commit"] = fresh_commit
            result = V.verify_report(report, self.tasks, self.corpus_manifest, self.toolchain, self.toolchain_sha)
            self.assertTrue(result["ok"])

            bad = copy.deepcopy(report)
            bad["binary"]["build_binding"]["kind"] = "baseline_commit_build"
            with self.assertRaises(V.VerifyError) as ctx:
                V.verify_report(bad, self.tasks, self.corpus_manifest, self.toolchain, self.toolchain_sha)
            self.assertEqual(ctx.exception.code, "binary_invalid")

        # A commit with a genuinely different production tree must be rejected
        # by the verifier's own Git lookup even when the report self-reports the
        # expected tree sha256/bool and kind.
        mismatched = make_tree_mismatched_commit()
        bad_tree = copy.deepcopy(report)
        bad_tree["binary"]["build_info"]["commit"] = mismatched
        bad_tree["binary"]["build_binding"]["binary_build_commit"] = mismatched
        bad_tree["binary"]["build_binding"]["production_tree_compare"]["binary_build_commit"] = mismatched
        with self.assertRaises(V.VerifyError) as ctx:
            V.verify_report(bad_tree, self.tasks, self.corpus_manifest, self.toolchain, self.toolchain_sha)
        self.assertEqual(ctx.exception.code, "binary_invalid")
        self.assertIn("does not match pinned baseline tree", ctx.exception.message)

        # Missing Git object for a fresh build is a typed refusal, not trust in
        # self-reported production_tree_matches_baseline.
        missing_obj = copy.deepcopy(report)
        missing_commit = "f" * 40
        missing_obj["binary"]["build_info"]["commit"] = missing_commit
        missing_obj["binary"]["build_binding"]["binary_build_commit"] = missing_commit
        missing_obj["binary"]["build_binding"]["production_tree_compare"]["binary_build_commit"] = missing_commit
        with self.assertRaises(V.VerifyError) as ctx:
            V.verify_report(missing_obj, self.tasks, self.corpus_manifest, self.toolchain, self.toolchain_sha)
        self.assertEqual(ctx.exception.code, "binary_invalid")
        self.assertIn("missing or unreadable", ctx.exception.message)

        # The pinned Windows reference binary sha/size must bind the baseline
        # commit; re-labelling it as a fresh build from HEAD is rejected.
        reference_fresh = copy.deepcopy(report)
        reference_fresh["binary"]["sha256"] = V.EXPECTED_REFERENCE_BINARY["sha256"]
        reference_fresh["binary"]["size"] = V.EXPECTED_REFERENCE_BINARY["size"]
        reference_fresh["binary"]["build_binding"]["binary_sha256"] = V.EXPECTED_REFERENCE_BINARY["sha256"]
        reference_fresh["binary"]["build_binding"]["binary_size"] = V.EXPECTED_REFERENCE_BINARY["size"]
        with self.assertRaises(V.VerifyError) as ctx:
            V.verify_report(reference_fresh, self.tasks, self.corpus_manifest, self.toolchain, self.toolchain_sha)
        self.assertEqual(ctx.exception.code, "binary_invalid")
        self.assertIn("build commit is not the pinned baseline commit", ctx.exception.message)

    def _native_report(self):
        native = copy.deepcopy(self.report)
        tc = native["toolchain"]
        tc["profile"] = "posix_native_source"
        ct = tc["ctags"]
        ct["profile"] = "posix_native_source"
        ct["source_attribution"] = "observed_native_binary_reference_source_unverified"
        ct["source_archive"] = copy.deepcopy(V.NATIVE_CTAGS_SOURCE)
        ct["packages"] = []
        ct.pop("extract_note", None)
        ct["required_version_fields"] = ["Compiled:", "Optional compiled features:"]
        ct["executable_sha256"] = "aa4df56d" + "1" * 56
        ct["executable_bytes"] = 98
        ct["observed_launcher"] = {
            "sha256": ct["executable_sha256"],
            "bytes": 98,
            "is_script_wrapper": True,
            "hash_is_of_path_passed_as_ctags": True,
        }
        ct["source_archive_verification"] = {
            "status": "reference_only_not_independently_verified",
            "note": "Reference source archive only; source provenance is not independently verified from the observed launcher.",
        }
        tc["sources"]["ctags_profile"] = "posix_native_source"
        tc["sources"]["ctags_packages"] = []
        tc["sources"]["ctags_source_archive"] = copy.deepcopy(V.NATIVE_CTAGS_SOURCE)
        tc["sources"]["ctags_source_attribution"] = "observed_native_binary_reference_source_unverified"
        return native

    def _verified_native_report(self):
        verified = self._native_report()
        tc = verified["toolchain"]
        ct = tc["ctags"]
        ct["source_attribution"] = "local_source_build_evidence_matched"
        ct["observed_launcher"]["is_script_wrapper"] = False
        ct["source_archive_verification"] = {
            "status": "matched_local_source_build_evidence",
            "note": "Local source/build evidence matched the observed executable hash/bytes and the pinned source archive.",
            "source_archive_file_sha256": V.NATIVE_CTAGS_SOURCE["sha256"],
            "source_archive_file_bytes": V.NATIVE_CTAGS_SOURCE["bytes"],
        }
        ct["source_build_evidence"] = {
            "evidence_sha256": "a" * 64,
            "evidence_bytes": 320,
            "schema": "openxref-opengrok-ctags-source-evidence-v1",
            "source_archive": copy.deepcopy(V.NATIVE_CTAGS_SOURCE),
            "source_archive_file": "/tmp/universal-ctags-6.2.1.tar.gz",
            "source_archive_file_sha256": V.NATIVE_CTAGS_SOURCE["sha256"],
            "source_archive_file_bytes": V.NATIVE_CTAGS_SOURCE["bytes"],
            "executable_sha256": ct["executable_sha256"],
            "executable_bytes": ct["executable_bytes"],
            "build_method": "official source archive unpacked and compiled natively",
        }
        tc["sources"]["ctags_source_attribution"] = "local_source_build_evidence_matched"
        return verified

    def test_native_ctags_profile_accepted_and_misattribution_rejected(self):
        # Default native POSIX profile: honest observed-launcher attribution,
        # explicitly not claiming the pinned source archive was verified.
        native = self._native_report()
        result = V.verify_report(native, self.tasks, self.corpus_manifest, self.toolchain, self.toolchain_sha)
        self.assertTrue(result["ok"])
        self.assertEqual(native["toolchain"]["ctags"]["source_attribution"], "observed_native_binary_reference_source_unverified")

        # Explicit local source/build evidence matching archive file + observed
        # executable allows the stronger local attribution.
        verified = self._verified_native_report()
        self.assertTrue(V.verify_report(verified, self.tasks, self.corpus_manifest, self.toolchain, self.toolchain_sha)["ok"])

        def expect_toolchain_mismatch(report):
            with self.assertRaises(V.VerifyError) as ctx:
                V.verify_report(report, self.tasks, self.corpus_manifest, self.toolchain, self.toolchain_sha)
            self.assertEqual(ctx.exception.code, "toolchain_mismatch", ctx.exception.message)

        def claim_msys2(s):
            s["toolchain"]["ctags"]["packages"] = copy.deepcopy(self.toolchain["ctags"]["packages"])
        expect_toolchain_mismatch((lambda r: (claim_msys2(r), r)[1])(copy.deepcopy(native)))

        def old_unverified_claim(s):
            s["toolchain"]["ctags"]["source_attribution"] = "universal_ctags_source_release"
        expect_toolchain_mismatch((lambda r: (old_unverified_claim(r), r)[1])(copy.deepcopy(native)))

        def wrong_native_source(s):
            s["toolchain"]["ctags"]["source_archive"]["sha256"] = "0" * 64
        expect_toolchain_mismatch((lambda r: (wrong_native_source(r), r)[1])(copy.deepcopy(native)))

        def missing_build_fields(s):
            s["toolchain"]["ctags"]["version_output"] = "Universal Ctags 6.2.1"
        expect_toolchain_mismatch((lambda r: (missing_build_fields(r), r)[1])(copy.deepcopy(native)))

        def native_hash_zero(s):
            s["toolchain"]["ctags"]["executable_sha256"] = "0" * 64
        expect_toolchain_mismatch((lambda r: (native_hash_zero(r), r)[1])(copy.deepcopy(native)))

        def profile_label_windows(s):
            s["toolchain"]["profile"] = "windows_msys2_reference"
            s["toolchain"]["ctags"]["profile"] = "windows_msys2_reference"
        expect_toolchain_mismatch((lambda r: (profile_label_windows(r), r)[1])(copy.deepcopy(native)))

        def windows_claiming_native(s):
            s["toolchain"]["ctags"]["source_archive"] = copy.deepcopy(V.NATIVE_CTAGS_SOURCE)
        expect_toolchain_mismatch((lambda r: (windows_claiming_native(r), r)[1])(copy.deepcopy(self.report)))

        def missing_profile(s):
            del s["toolchain"]["profile"]
        expect_toolchain_mismatch((lambda r: (missing_profile(r), r)[1])(copy.deepcopy(self.report)))

        def unverified_with_evidence(s):
            s["toolchain"]["ctags"]["source_build_evidence"] = copy.deepcopy(verified["toolchain"]["ctags"]["source_build_evidence"])
        expect_toolchain_mismatch((lambda r: (unverified_with_evidence(r), r)[1])(copy.deepcopy(native)))

        def forwarder_claims_verified(s):
            s["toolchain"]["ctags"]["observed_launcher"]["is_script_wrapper"] = True
        expect_toolchain_mismatch((lambda r: (forwarder_claims_verified(r), r)[1])(copy.deepcopy(verified)))

        def missing_local_archive_binding(s):
            del s["toolchain"]["ctags"]["source_build_evidence"]["source_archive_file_sha256"]
        expect_toolchain_mismatch((lambda r: (missing_local_archive_binding(r), r)[1])(copy.deepcopy(verified)))

        def wrong_local_archive_hash(s):
            s["toolchain"]["ctags"]["source_build_evidence"]["source_archive_file_sha256"] = "0" * 64
        expect_toolchain_mismatch((lambda r: (wrong_local_archive_hash(r), r)[1])(copy.deepcopy(verified)))

        def wrong_evidence_executable(s):
            s["toolchain"]["ctags"]["source_build_evidence"]["executable_sha256"] = "0" * 64
        expect_toolchain_mismatch((lambda r: (wrong_evidence_executable(r), r)[1])(copy.deepcopy(verified)))

        def launcher_mismatch(s):
            s["toolchain"]["ctags"]["observed_launcher"]["bytes"] = 123
        expect_toolchain_mismatch((lambda r: (launcher_mismatch(r), r)[1])(copy.deepcopy(native)))

        def sources_attribution_mismatch(s):
            s["toolchain"]["sources"]["ctags_source_attribution"] = "local_source_build_evidence_matched"
        expect_toolchain_mismatch((lambda r: (sources_attribution_mismatch(r), r)[1])(copy.deepcopy(native)))

        def bad_verification_status(s):
            s["toolchain"]["ctags"]["source_archive_verification"]["status"] = "matched_local_source_build_evidence"
        expect_toolchain_mismatch((lambda r: (bad_verification_status(r), r)[1])(copy.deepcopy(native)))

    def test_toolchain_index_and_webapp_evidence_tamper_rejected(self):
        def index_ms(r):
            r["toolchain"]["index_ms"]["openxref"] = 0
        self.mutate_and_expect(index_ms, "timing_mismatch")

        def openGrok_idx(r):
            r["toolchain"]["opengrok_indexer"]["index_ms"] += 1
        self.mutate_and_expect(openGrok_idx, "timing_mismatch")

        def server_start(r):
            r["toolchain"]["server_start_ms"]["opengrok"] = 0
        self.mutate_and_expect(server_start, "timing_mismatch")

        def indexer_version(r):
            r["toolchain"]["opengrok_indexer"]["indexer_version_line"] = "wrong"
        self.mutate_and_expect(indexer_version, "toolchain_mismatch")

        def ctags_detected(r):
            r["toolchain"]["opengrok_indexer"]["ctags_detected_line"] = "Universal Ctags 5.9"
        self.mutate_and_expect(ctags_detected, "toolchain_mismatch")

        def log_hash(r):
            r["toolchain"]["opengrok_indexer"]["log_sha256"] = "0" * 64
        self.mutate_and_expect(log_hash, "toolchain_mismatch")

        def config_hash(r):
            r["toolchain"]["opengrok_indexer"]["configuration_xml_sha256"] = "0" * 64
        self.mutate_and_expect(config_hash, "toolchain_mismatch")

        def history(r):
            r["toolchain"]["opengrok_indexer"]["history_enabled"] = True
        self.mutate_and_expect(history, "toolchain_mismatch")

        def source_files(r):
            r["toolchain"]["opengrok_indexer"]["source_file_count"] = 8
        self.mutate_and_expect(source_files, "toolchain_mismatch")

        def command_template(r):
            r["toolchain"]["opengrok_indexer"]["command_template"].pop()
        self.mutate_and_expect(command_template, "toolchain_mismatch")

        def webapp_prod(r):
            r["toolchain"]["opengrok_webapp"]["production_modified"] = True
        self.mutate_and_expect(webapp_prod, "toolchain_mismatch")

        def temp_cleaned(r):
            r["toolchain"]["opengrok_webapp"]["temp_workdir_cleaned"] = False
        self.mutate_and_expect(temp_cleaned, "toolchain_mismatch")

    def test_index_and_query_identity_tamper_rejected(self):
        def pin_empty(r):
            r["index"]["pin"] = "bad pin"
        self.mutate_and_expect(pin_empty, "pin_mismatch")

        def index_format(r):
            r["index"]["index_format"] = 99
        self.mutate_and_expect(index_format, "schema_error")

        def query_count(r):
            r["index"]["query_count"] = 11
        self.mutate_and_expect(query_count, "schema_error")

        def files(r):
            r["index"]["opengrok_source_files"] = 8
        self.mutate_and_expect(files, "schema_error")

    def test_query_manifest_truth_tamper_rejected(self):
        def truth(r):
            r["queries"][0]["truth"]["oracles"]["literal_ci"]["line_count"] = 6
        self.mutate_and_expect(truth, "task_truth_mismatch")

        def title(r):
            r["queries"][0]["title"] += " tampered"
        self.mutate_and_expect(title, "task_truth_mismatch")

        def comparable(r):
            r["queries"][0]["comparable"] = False
        self.mutate_and_expect(comparable, "task_truth_mismatch")

        def request_spec(r):
            r["queries"][0]["openxref_request"]["params"]["q"] = "other"
        self.mutate_and_expect(request_spec, "task_truth_mismatch")

        def openGrok_request_spec(r):
            r["queries"][0]["opengrok_request"]["params"]["full"] = "other"
        self.mutate_and_expect(openGrok_request_spec, "task_truth_mismatch")

    # --- request/raw/normalized/repeat evidence --------------------------
    def test_request_target_params_and_bytes_tamper_rejected(self):
        def ox_target(r):
            r["queries"][0]["openxref"]["request"]["target"] = r["queries"][0]["openxref"]["request"]["target"].replace("snapshot_id=", "snapshot_id=wrong-")
        self.mutate_and_expect(ox_target, "request_mismatch")

        def ox_params(r):
            r["queries"][0]["openxref"]["request"]["params"]["q"] = "other"
        self.mutate_and_expect(ox_params, "request_mismatch")

        def ox_pin(r):
            r["queries"][0]["openxref"]["request"]["params"]["snapshot_id"] = "gen-other"
        self.mutate_and_expect(ox_pin, "request_mismatch")

        def og_target(r):
            r["queries"][0]["opengrok"]["request"]["target"] = "/source/api/v1/search?full=other"
        self.mutate_and_expect(og_target, "request_mismatch")

        def repeat_target(r):
            r["queries"][0]["openxref"]["repeats"][1]["request_target"] = "/api/v1/search?snapshot_id=wrong"
        self.mutate_and_expect(repeat_target, "request_mismatch")

        def repeat_params(r):
            r["queries"][0]["opengrok"]["repeats"][2]["request_params"]["full"] = "other"
        self.mutate_and_expect(repeat_params, "request_mismatch")

        def repeat_url_bytes(r):
            r["queries"][0]["openxref"]["repeats"][0]["request_url_bytes"] += 1
        self.mutate_and_expect(repeat_url_bytes, "request_mismatch")

        def repeat_body_bytes(r):
            r["queries"][0]["opengrok"]["repeats"][0]["request_body_bytes"] = 5
        self.mutate_and_expect(repeat_body_bytes, "request_mismatch")

    def test_raw_response_and_normalized_tamper_rejected(self):
        def raw_text(r):
            r["queries"][0]["openxref"]["raw_response"]["body_text"] += " "
        self.mutate_and_expect(raw_text, "raw_response_invalid")

        def raw_sha(r):
            r["queries"][0]["openxref"]["raw_response"]["body_sha256"] = "0" * 64
        self.mutate_and_expect(raw_sha, "raw_response_invalid")

        def normalized_ox(r):
            r["queries"][0]["openxref"]["normalized"]["hits"][0]["path"] = "fake.c"
        self.mutate_and_expect(normalized_ox, "evidence_mismatch")

        def normalized_og(r):
            r["queries"][0]["opengrok"]["normalized"]["lines"][0]["line1"] += 1
        self.mutate_and_expect(normalized_og, "evidence_mismatch")

        def recomputed_raw_but_stale_normalized(r):
            raw = r["queries"][0]["opengrok"]["raw_response"]
            assert '"resultCount":1' in raw["body_text"]
            raw["body_text"] = raw["body_text"].replace('"resultCount":1', '"resultCount":2', 1)
            b = raw["body_text"].encode("utf-8")
            raw["body_bytes"] = len(b)
            raw["body_sha256"] = hashlib.sha256(b).hexdigest()
        self.mutate_and_expect(recomputed_raw_but_stale_normalized, "evidence_mismatch")

        def normalized_hash_field(r):
            r["queries"][0]["openxref"]["normalized"]["hits_sha256"] = "0" * 64
        self.mutate_and_expect(normalized_hash_field, "evidence_mismatch")

        def error_error_body(r):
            raw = r["queries"][9]["opengrok"]["raw_response"]
            raw["body_text"] += "x"
        self.mutate_and_expect(error_error_body, "raw_response_invalid")

    def test_repeat_count_status_and_byte_tamper_rejected(self):
        def repeat_count(r):
            r["queries"][0]["openxref"]["repeats"].pop()
        self.mutate_and_expect(repeat_count, "task_set_mismatch")

        def repeat_index(r):
            r["queries"][0]["openxref"]["repeats"][1]["repeat"] = 5
        self.mutate_and_expect(repeat_index, "schema_error")

        def repeat_status(r):
            r["queries"][0]["openxref"]["repeats"][1]["status"] = 201
        self.mutate_and_expect(repeat_status, "task_status_mismatch")

        def repeat_latency(r):
            r["queries"][0]["openxref"]["repeats"][1]["latency_ms"] = 0
        self.mutate_and_expect(repeat_latency, "timing_mismatch")

        def repeat_body_bytes(r):
            r["queries"][0]["openxref"]["repeats"][1]["response_body_bytes"] += 1
        self.mutate_and_expect(repeat_body_bytes, "bytes_mismatch")

        def repeat_body_sha(r):
            r["queries"][0]["opengrok"]["repeats"][2]["response_body_sha256"] = "0" * 64
        self.mutate_and_expect(repeat_body_sha, "bytes_mismatch")

        def repeat_normalized_sha(r):
            r["queries"][0]["opengrok"]["repeats"][1]["normalized_sha256"] = "0" * 64
        self.mutate_and_expect(repeat_normalized_sha, "evidence_mismatch")

        def repeat_return_limits(r):
            r["queries"][0]["openxref"]["repeats"][1]["return_limits"]["truncated"] = True
        self.mutate_and_expect(repeat_return_limits, "http_count_mismatch")

        def repeat_counts(r):
            r["queries"][0]["openxref"]["repeats"][1]["normalized_counts"]["hit_count"] = 99
        self.mutate_and_expect(repeat_counts, "count_mismatch")

        def unexpected_ox_error(r):
            r["queries"][0]["openxref"]["repeats"][0]["error"] = {"code": "bad"}
        self.mutate_and_expect(unexpected_ox_error, "task_status_mismatch")

        def expected_error_turned_200(r):
            r["queries"][9]["opengrok"]["repeats"][0]["status"] = 200
        self.mutate_and_expect(expected_error_turned_200, "task_status_mismatch")

        def expected_error_kind(r):
            r["queries"][9]["opengrok"]["repeats"][0]["error"]["kind"] = "no_hit"
        self.mutate_and_expect(expected_error_kind, "task_status_mismatch")

        def expected_error_content_type(r):
            r["queries"][9]["opengrok"]["repeats"][0]["error"]["content_type"] = "application/json"
        self.mutate_and_expect(expected_error_content_type, "task_status_mismatch")

    def test_openxref_result_and_cap_tamper_rejected(self):
        def hit_remove(r):
            r["queries"][0]["openxref"]["normalized"]["hits"].pop()
        self.mutate_and_expect(hit_remove, "evidence_mismatch")

        def hit_count(r):
            r["queries"][0]["openxref"]["normalized"]["hit_count"] = 6
        self.mutate_and_expect(hit_count, "evidence_mismatch")

        def complete_flip(r):
            r["queries"][0]["openxref"]["normalized"]["return_limits"]["complete"] = False
        self.mutate_and_expect(complete_flip, "evidence_mismatch")

        def truncated_flip(r):
            r["queries"][8]["openxref"]["normalized"]["return_limits"]["truncated"] = False
        self.mutate_and_expect(truncated_flip, "evidence_mismatch")

        def next_offset(r):
            r["queries"][8]["openxref"]["normalized"]["return_limits"]["next_offset"] = None
        self.mutate_and_expect(next_offset, "evidence_mismatch")

        def cap_hits_tamper(r):
            r["queries"][8]["openxref"]["normalized"]["hits"][0]["start_byte"] += 1
        self.mutate_and_expect(cap_hits_tamper, "evidence_mismatch")

        def file_path(r):
            r["queries"][10]["openxref"]["normalized"]["paths"][0] = "kernel/sched/other.c"
        self.mutate_and_expect(file_path, "evidence_mismatch")

        def file_size(r):
            r["queries"][10]["openxref"]["normalized"]["files"][0]["size"] += 1
        self.mutate_and_expect(file_size, "evidence_mismatch")

        def file_lang(r):
            r["queries"][10]["openxref"]["normalized"]["files"][0]["lang"] = "python"
        self.mutate_and_expect(file_lang, "evidence_mismatch")

        def file_limit(r):
            r["queries"][10]["openxref"]["normalized"]["return_limits"]["limit"] = 20
        self.mutate_and_expect(file_limit, "evidence_mismatch")

    def test_opengrok_result_and_cap_tamper_rejected(self):
        def line_remove(r):
            r["queries"][0]["opengrok"]["normalized"]["lines"].pop()
        self.mutate_and_expect(line_remove, "evidence_mismatch")

        def line_change(r):
            r["queries"][0]["opengrok"]["normalized"]["lines"][0]["path"] = "kernel/sched/other.c"
        self.mutate_and_expect(line_change, "evidence_mismatch")

        def line_text_empty(r):
            r["queries"][0]["opengrok"]["normalized"]["lines"][0]["line_text"] = ""
        self.mutate_and_expect(line_text_empty, "evidence_mismatch")

        def line_count(r):
            r["queries"][0]["opengrok"]["normalized"]["line_count"] = 6
        self.mutate_and_expect(line_count, "evidence_mismatch")

        def doc_count(r):
            r["queries"][0]["opengrok"]["normalized"]["document_count"] = 2
        self.mutate_and_expect(doc_count, "evidence_mismatch")

        def lines_sha(r):
            r["queries"][0]["opengrok"]["normalized"]["lines_sha256"] = "0" * 64
        self.mutate_and_expect(lines_sha, "evidence_mismatch")

        def result_count(r):
            r["queries"][0]["opengrok"]["normalized"]["return_limits"]["resultCount"] = 2
        self.mutate_and_expect(result_count, "evidence_mismatch")

        def end_doc(r):
            r["queries"][0]["opengrok"]["normalized"]["return_limits"]["endDocument"] = 1
        self.mutate_and_expect(end_doc, "evidence_mismatch")

        def cap_lines(r):
            r["queries"][8]["opengrok"]["normalized"]["lines"].pop()
        self.mutate_and_expect(cap_lines, "evidence_mismatch")

        def cap_return_limit(r):
            r["queries"][8]["opengrok"]["normalized"]["return_limits"]["line_hits_returned"] = 60
        self.mutate_and_expect(cap_return_limit, "evidence_mismatch")

        def file_paths(r):
            r["queries"][11]["opengrok"]["normalized"]["paths"] = ["kernel/sched/pelt.c"]
        self.mutate_and_expect(file_paths, "evidence_mismatch")

        def file_placeholder(r):
            r["queries"][11]["opengrok"]["normalized"]["return_limits"]["raw_placeholder_line_entries"] = 3
        self.mutate_and_expect(file_placeholder, "evidence_mismatch")

        def error_status(r):
            r["queries"][9]["opengrok"]["normalized"]["status"] = 200
        self.mutate_and_expect(error_status, "evidence_mismatch")

    def test_comparison_and_difference_tamper_rejected(self):
        def comparable_equivalent(r):
            r["queries"][0]["comparison"]["equivalent"] = False
        self.mutate_and_expect(comparable_equivalent, "evidence_mismatch")

        def comparable_missing(r):
            r["queries"][0]["comparison"]["missing"] = [{"path": "fake.c", "line1": 1}]
        self.mutate_and_expect(comparable_missing, "evidence_mismatch")

        def comparable_class(r):
            r["queries"][0]["comparison"]["classification"] = "non_equivalent_tokenization"
        self.mutate_and_expect(comparable_class, "evidence_mismatch")

        def comparable_count(r):
            r["queries"][0]["comparison"]["truth_line_count"] = 8
        self.mutate_and_expect(comparable_count, "evidence_mismatch")

        def file_comp_paths(r):
            r["queries"][10]["comparison"]["opengrok_paths"] = []
        self.mutate_and_expect(file_comp_paths, "evidence_mismatch")

        def file_comp_class(r):
            r["queries"][10]["comparison"]["classification"] = "equivalent_correct"
        self.mutate_and_expect(file_comp_class, "evidence_mismatch")

        def non_equiv_equivalent(r):
            r["queries"][5]["comparison"]["equivalent"] = True
        self.mutate_and_expect(non_equiv_equivalent, "evidence_mismatch")

        def non_equiv_unsupported(r):
            r["queries"][5]["comparison"]["unsupported"] = False
        self.mutate_and_expect(non_equiv_unsupported, "evidence_mismatch")

        def non_equiv_class(r):
            r["queries"][5]["comparison"]["classification"] = "equivalent_correct"
        self.mutate_and_expect(non_equiv_class, "evidence_mismatch")

        def non_equiv_partial(r):
            r["queries"][8]["comparison"]["partial"] = False
        self.mutate_and_expect(non_equiv_partial, "evidence_mismatch")

        def diff_count(r):
            r["queries"][6]["comparison"]["differences"]["only_openxref_count"] = 0
        self.mutate_and_expect(diff_count, "evidence_mismatch")

        def diff_sample(r):
            r["queries"][6]["comparison"]["differences"]["only_openxref_sample"] = []
        self.mutate_and_expect(diff_sample, "evidence_mismatch")

        def diff_sha(r):
            r["queries"][8]["comparison"]["differences"]["only_opengrok_sha256"] = "0" * 64
        self.mutate_and_expect(diff_sha, "evidence_mismatch")

        def matches_flag(r):
            r["queries"][5]["comparison"]["openxref_matches_expected"] = False
        self.mutate_and_expect(matches_flag, "evidence_mismatch")

        def error_flag(r):
            r["queries"][9]["comparison"]["expected_http_error"] = False
        self.mutate_and_expect(error_flag, "evidence_mismatch")

        def error_opengrok_matches(r):
            r["queries"][9]["comparison"]["opengrok_matches_expected"] = True
        self.mutate_and_expect(error_opengrok_matches, "evidence_mismatch")

        def literal_lines(r):
            r["queries"][7]["comparison"]["literal_truth_lines"] = 2
        self.mutate_and_expect(literal_lines, "evidence_mismatch")

    # --- aggregate/timing/schema/limitations/CLI -------------------------
    def test_timing_aggregate_and_summary_tamper_rejected(self):
        def agg_min(r):
            r["queries"][0]["openxref"]["aggregate"]["latency_ms"]["min_ms"] += 1
        self.mutate_and_expect(agg_min, "aggregate_mismatch")

        def agg_samples(r):
            r["queries"][0]["openxref"]["aggregate"]["latency_ms"]["samples"][0] += 1
        self.mutate_and_expect(agg_samples, "aggregate_mismatch")

        def agg_bytes(r):
            r["queries"][0]["opengrok"]["aggregate"]["response_body_bytes_samples"][0] += 1
        self.mutate_and_expect(agg_bytes, "aggregate_mismatch")

        def agg_norm(r):
            r["queries"][0]["opengrok"]["aggregate"]["normalized_sha256_samples"][0] = "0" * 64
        self.mutate_and_expect(agg_norm, "aggregate_mismatch")

        def warm_per_query(r):
            r["warm_repeats"]["per_query_latency_ms"][r["queries"][0]["id"]]["openxref"]["median_ms"] += 1
        self.mutate_and_expect(warm_per_query, "aggregate_mismatch")

        def warm_total_sample(r):
            r["warm_repeats"]["per_repeat_query_total_ms"]["openxref"]["samples"][0] += 1
        self.mutate_and_expect(warm_total_sample, "aggregate_mismatch")

        def warm_total_min(r):
            r["warm_repeats"]["per_repeat_query_total_ms"]["opengrok"]["min_ms"] += 1
        self.mutate_and_expect(warm_total_min, "aggregate_mismatch")

        def warm_repeats(r):
            r["warm_repeats"]["warmup_passes"] = 5
        self.mutate_and_expect(warm_repeats, "aggregate_mismatch")

        def warm_conditions(r):
            r["warm_repeats"]["warm_conditions"] = "cold uncached"
        self.mutate_and_expect(warm_conditions, "aggregate_mismatch")

        def warm_timing_def(r):
            r["warm_repeats"]["timing_definition"] = "production SLO"
        self.mutate_and_expect(warm_timing_def, "aggregate_mismatch")

        def summary(r):
            r["summary"]["comparable_matched"] = 6
        self.mutate_and_expect(summary, "aggregate_mismatch")

        def forged_fail(r):
            r["ok"] = False
            r["status"] = "failed"
        self.mutate_and_expect(forged_fail, "report_not_success")

        def schema(r):
            r["schema"] = "wrong"
        self.mutate_and_expect(schema, "schema_error")

    def test_documentation_and_limitations_boundaries_rejected(self):
        def latency(r):
            r["benchmark"]["latency_definition"] = "fast query"
        self.mutate_and_expect(latency, "schema_error")

        def no_index_time(r):
            del r["benchmark"]["index_time_definition"]
        self.mutate_and_expect(no_index_time, "schema_error")

        def no_http_defs(r):
            del r["benchmark"]["http_byte_definitions"]["response_body_bytes"]
        self.mutate_and_expect(no_http_defs, "schema_error")

        def no_limit_defs(r):
            del r["benchmark"]["return_limit_definitions"]["opengrok"]
        self.mutate_and_expect(no_limit_defs, "schema_error")

        def warm_conditions(r):
            r["benchmark"]["warm_conditions"] = "cold"
        self.mutate_and_expect(warm_conditions, "schema_error")

        def semantic(r):
            r["benchmark"]["semantic_boundary"] = "full semantic refs accuracy claim"
        self.mutate_and_expect(semantic, "schema_error")

        def limitations_missing(r):
            r["limitations"] = [x for x in r["limitations"] if "not a full kernel tree" not in x]
        self.mutate_and_expect(limitations_missing, "schema_error")

    def test_cli_exit_codes_and_json(self):
        ok = subprocess.run([sys.executable, str(VERIFIER_PATH), "--report", str(ARTIFACT_PATH)], capture_output=True, text=True, timeout=60)
        self.assertEqual(ok.returncode, 0, ok.stderr)
        payload = json.loads(ok.stdout)
        self.assertTrue(payload["ok"])
        self.assertEqual(payload["query_count"], 12)
        with tempfile.TemporaryDirectory() as tmp:
            bad = copy.deepcopy(self.report)
            bad["queries"].pop()
            bad_path = Path(tmp) / "bad.json"
            bad_path.write_text(json.dumps(bad), encoding="utf-8")
            failed = subprocess.run([sys.executable, str(VERIFIER_PATH), "--report", str(bad_path)], capture_output=True, text=True, timeout=60)
            self.assertNotEqual(failed.returncode, 0)
            payload = json.loads(failed.stdout)
            self.assertFalse(payload["ok"])
            self.assertEqual(payload["error"]["code"], "task_set_mismatch")
            missing = subprocess.run([sys.executable, str(VERIFIER_PATH), "--report", str(Path(tmp) / "missing.json")], capture_output=True, text=True, timeout=60)
            self.assertNotEqual(missing.returncode, 0)
            self.assertEqual(json.loads(missing.stdout)["error"]["code"], "input_error")


class BuildBindingRealGitTest(unittest.TestCase):
    """Runner-side binary binding gate using real Git commit objects."""

    @classmethod
    def setUpClass(cls):
        cls.toolchain = json.loads(TOOLCHAIN_PATH.read_text(encoding="utf-8"))
        cls.xo = cls.toolchain["openxref"]
        probe = subprocess.run(
            ["git", "-C", str(ROOT), "cat-file", "-e", f"{cls.xo['baseline_commit']}^{{commit}}"],
            capture_output=True,
            timeout=30,
        )
        if probe.returncode != 0:
            raise unittest.SkipTest("pinned baseline commit object unavailable in shallow clone")

    def _build_info(self, commit: str, version: str = "0.1.0", index_format: int = 22):
        return {"version": version, "commit": commit, "dirty": False, "dirty_label": "false", "index_format": index_format}

    def test_baseline_reference_positive(self):
        ref = self.xo["reference_baseline_binary"]
        binding = B.compute_build_binding(
            ROOT,
            self._build_info(self.xo["baseline_commit"]),
            ref["sha256"],
            ref["size"],
            self.xo,
        )
        self.assertEqual(binding["kind"], "baseline_commit_build")
        self.assertEqual(binding["production_tree_sha256"], V.EXPECTED_PRODUCTION_TREE_SHA256)
        self.assertEqual(binding["production_tree_compare"]["git_diff_exit_code"], 0)
        self.assertEqual(binding["production_tree_compare"]["baseline_tree_sha256"], V.EXPECTED_PRODUCTION_TREE_SHA256)
        self.assertEqual(binding["production_tree_compare"]["build_tree_sha256"], V.EXPECTED_PRODUCTION_TREE_SHA256)

    def test_fresh_clean_build_same_tree_positive(self):
        head = find_fresh_same_tree_commit()
        if head is None:
            self.skipTest("no non-baseline commit with matching production tree in local clone")
        binding = B.compute_build_binding(
            ROOT,
            self._build_info(head),
            "22" * 32,
            12345678,
            self.xo,
        )
        self.assertEqual(binding["kind"], "fresh_clean_build_same_production_tree")
        self.assertEqual(binding["binary_build_commit"], head)
        self.assertEqual(binding["production_tree_compare"]["binary_build_commit"], head)
        self.assertEqual(binding["production_tree_compare"]["git_diff_exit_code"], 0)

    def test_old_binary_with_mismatched_production_tree_rejected(self):
        # A real commit object whose production Rust tree differs from the
        # pinned baseline, even with a valid build-info version/format and a
        # clean binary label, must be refused by the runner itself.
        old = make_tree_mismatched_commit()
        with self.assertRaises(B.BenchError) as ctx:
            B.compute_build_binding(ROOT, self._build_info(old), "33" * 32, 999, self.xo)
        self.assertEqual(ctx.exception.code, "binary_binding_invalid")
        self.assertIn("does not match pinned baseline commit", ctx.exception.message)

        missing = "e" * 40
        with self.assertRaises(B.BenchError) as ctx:
            B.compute_build_binding(ROOT, self._build_info(missing), "33" * 32, 999, self.xo)
        self.assertEqual(ctx.exception.code, "binary_binding_invalid")
        self.assertIn("missing from local Git object database", ctx.exception.message)

    def test_reference_hash_requires_baseline_commit(self):
        head = find_fresh_same_tree_commit()
        if head is None:
            self.skipTest("no non-baseline commit with matching production tree in local clone")
        ref = self.xo["reference_baseline_binary"]
        with self.assertRaises(B.BenchError) as ctx:
            B.compute_build_binding(ROOT, self._build_info(head), ref["sha256"], ref["size"], self.xo)
        self.assertEqual(ctx.exception.code, "binary_binding_invalid")
        self.assertIn("matches pinned reference sha256", ctx.exception.message)

    def test_version_and_index_format_checked(self):
        base = self.xo["baseline_commit"]
        ref = self.xo["reference_baseline_binary"]
        with self.assertRaises(B.BenchError) as ctx:
            B.compute_build_binding(ROOT, self._build_info(base, version="9.9.9"), ref["sha256"], ref["size"], self.xo)
        self.assertEqual(ctx.exception.code, "binary_binding_invalid")
        with self.assertRaises(B.BenchError) as ctx:
            B.compute_build_binding(ROOT, self._build_info(base, index_format=1), ref["sha256"], ref["size"], self.xo)
        self.assertEqual(ctx.exception.code, "binary_binding_invalid")


class BenchmarkCliBoundaryTest(unittest.TestCase):
    def _dummy_binary(self, tmp: str) -> Path:
        dummy = Path(tmp) / "dummy-xref.bin"
        dummy.write_bytes(b"not executed by CLI boundary checks\n")
        return dummy

    def test_refuses_existing_output_and_preserves_content(self):
        with tempfile.TemporaryDirectory() as tmp:
            existing = Path(tmp) / "existing.json"
            existing.write_text("keep-me\n", encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(BENCH_PATH), "--binary", str(self._dummy_binary(tmp)), "--corpus", tmp, "--out", str(existing)],
                capture_output=True, text=True, timeout=60,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(existing.read_text(encoding="utf-8"), "keep-me\n")
            self.assertEqual(json.loads(result.stdout)["error"]["code"], "output_exists")

    def test_refuses_dangling_and_existing_symlink_outputs(self):
        with tempfile.TemporaryDirectory() as tmp:
            dummy = self._dummy_binary(tmp)
            missing_target = Path(tmp) / "missing-target.json"
            dangling = Path(tmp) / "dangling.json"
            try:
                dangling.symlink_to(missing_target.name)
            except (OSError, NotImplementedError) as exc:
                self.skipTest(f"symlink unavailable: {exc}")
            result = subprocess.run(
                [sys.executable, str(BENCH_PATH), "--binary", str(dummy), "--corpus", tmp, "--out", str(dangling)],
                capture_output=True, text=True, timeout=60,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(json.loads(result.stdout)["error"]["code"], "output_symlink")
            self.assertFalse(missing_target.exists())
            self.assertTrue(dangling.is_symlink())

            target = Path(tmp) / "existing-target.json"
            target.write_text("keep-existing\n", encoding="utf-8")
            link = Path(tmp) / "existing-link.json"
            try:
                link.symlink_to(target.name)
            except (OSError, NotImplementedError) as exc:
                self.skipTest(f"symlink unavailable: {exc}")
            second = subprocess.run(
                [sys.executable, str(BENCH_PATH), "--binary", str(dummy), "--corpus", tmp, "--out", str(link)],
                capture_output=True, text=True, timeout=60,
            )
            self.assertNotEqual(second.returncode, 0)
            self.assertEqual(json.loads(second.stdout)["error"]["code"], "output_symlink")
            self.assertEqual(target.read_text(encoding="utf-8"), "keep-existing\n")

    def test_invalid_arguments_and_missing_parent(self):
        with tempfile.TemporaryDirectory() as tmp:
            dummy = self._dummy_binary(tmp)
            bad_repeats = subprocess.run(
                [sys.executable, str(BENCH_PATH), "--binary", str(dummy), "--fetch", "--repeats", "2"],
                capture_output=True, text=True, timeout=60,
            )
            self.assertNotEqual(bad_repeats.returncode, 0)
            self.assertEqual(json.loads(bad_repeats.stdout)["error"]["code"], "invalid_argument")

            zero_warmup = subprocess.run(
                [sys.executable, str(BENCH_PATH), "--binary", str(dummy), "--fetch", "--warmup", "0"],
                capture_output=True, text=True, timeout=60,
            )
            self.assertNotEqual(zero_warmup.returncode, 0)
            self.assertEqual(json.loads(zero_warmup.stdout)["error"]["code"], "invalid_argument")

            missing_corpus = subprocess.run(
                [sys.executable, str(BENCH_PATH), "--binary", str(dummy), "--out", "-"],
                capture_output=True, text=True, timeout=60,
            )
            self.assertNotEqual(missing_corpus.returncode, 0)
            self.assertEqual(json.loads(missing_corpus.stdout)["error"]["code"], "corpus_required")

            missing_parent = subprocess.run(
                [sys.executable, str(BENCH_PATH), "--binary", str(dummy), "--corpus", tmp, "--out", str(Path(tmp) / "absent" / "new.json")],
                capture_output=True, text=True, timeout=60,
            )
            self.assertNotEqual(missing_parent.returncode, 0)
            self.assertEqual(json.loads(missing_parent.stdout)["error"]["code"], "output_parent_missing")

            missing_binary = subprocess.run(
                [sys.executable, str(BENCH_PATH), "--binary", str(Path(tmp) / "no-such.exe"), "--corpus", tmp, "--out", str(Path(tmp) / "new.json")],
                capture_output=True, text=True, timeout=60,
            )
            self.assertNotEqual(missing_binary.returncode, 0)
            self.assertEqual(json.loads(missing_binary.stdout)["error"]["code"], "binary_not_found")

    def test_missing_toolchain_reports_typed_blocker_with_attempts(self):
        with tempfile.TemporaryDirectory() as tmp:
            dummy = self._dummy_binary(tmp)
            env = {"PATH": "", "SYSTEMROOT": __import__("os").environ.get("SYSTEMROOT", "")}
            result = subprocess.run(
                [sys.executable, str(BENCH_PATH), "--binary", str(dummy), "--corpus", tmp, "--out", "-"],
                capture_output=True, text=True, timeout=60, env=env,
            )
            self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
            payload = json.loads(result.stdout)
            self.assertFalse(payload["ok"])
            self.assertEqual(payload["status"], "blocked")
            self.assertEqual(payload["blocker"]["code"], "opengrok_toolchain_missing")
            self.assertGreaterEqual(len(payload["blocker"]["attempts"]), 3)

    def test_wrong_toolchain_hashes_report_typed_blocker(self):
        with tempfile.TemporaryDirectory() as tmp:
            dummy = self._dummy_binary(tmp)
            og = Path(tmp) / "og"
            (og / "lib").mkdir(parents=True)
            (og / "lib" / "opengrok.jar").write_bytes(b"dummy jar")
            (og / "lib" / "source.war").write_bytes(b"dummy war")
            tc = Path(tmp) / "tomcat"
            (tc / "bin").mkdir(parents=True)
            (tc / "lib").mkdir(parents=True)
            (tc / "bin" / "catalina.bat").write_text("@echo off\n", encoding="utf-8")
            (tc / "lib" / "catalina.jar").write_bytes(b"dummy catalina")
            ctags = Path(tmp) / "ctags.exe"
            ctags.write_bytes(b"dummy ctags")
            java = Path(tmp) / "java.exe"
            java.write_bytes(b"dummy java")
            result = subprocess.run(
                [sys.executable, str(BENCH_PATH), "--binary", str(dummy), "--corpus", tmp,
                 "--opengrok-home", str(og), "--tomcat-home", str(tc), "--ctags", str(ctags), "--java", str(java), "--out", "-"],
                capture_output=True, text=True, timeout=60,
            )
            self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
            payload = json.loads(result.stdout)
            self.assertEqual(payload["status"], "blocked")
            self.assertEqual(payload["blocker"]["code"], "opengrok_toolchain_mismatch")
            self.assertTrue(any(a.get("result") == "sha256_mismatch" for a in payload["blocker"]["attempts"]))


if __name__ == "__main__":
    unittest.main(verbosity=2)
