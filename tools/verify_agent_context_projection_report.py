#!/usr/bin/env python3
"""Fail-closed verifier for the #277 offline context projection feasibility report.

Recomputes the frozen #276 v2 raw-body equivalence, byte decomposition and both
explicit opt-in projection representations from the unchanged #276 v2 report,
verifies the independent report against the contract/source hashes/pins/raw
body hashes/evidence preservation/byte accounting, rejects token-savings or
private-path claims, and keeps #276 v2 and historical #160 validation intact.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import re
import sys
from pathlib import Path
from typing import Any

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
TOOL_PATH = TOOLS / "agent_context_projection.py"
WORKFLOW_VERIFIER_PATH = TOOLS / "verify_agent_workflow_ab_report.py"
DEFAULT_SOURCE_REPORT = ROOT / "docs" / "data" / "agent-workflow-ab-linux-v6.12-06ac8ac.results.json"
DEFAULT_TASKS = TOOLS / "agent-workflow-ab.tasks.json"
DEFAULT_CORPUS_MANIFEST = ROOT / "docs" / "data" / "linux-v6.12-sched.manifest.json"
REPORT_SCHEMA = "openxref-agent-context-projection-feasibility-v1"
VERIFY_SCHEMA = "openxref-agent-context-projection-report-verification-v1"
EXPECTED_LIMITATION_PHRASES = ["not a token count", "proxy", "no tokenizer", "no llm", "latency", "cursor", "provenance", "work"]


class VerifyError(Exception):
    def __init__(self, code: str, message: str, details: Any = None):
        super().__init__(message)
        self.code = code
        self.message = message
        self.details = details


def require(cond: bool, code: str, message: str, details: Any = None) -> None:
    if not cond:
        raise VerifyError(code, message, details)


def _load_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    if spec is None or spec.loader is None:
        raise VerifyError("input_error", f"unable to load {path.name}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


T = _load_module("agent_context_projection_shared", TOOL_PATH)
HOST_PATH_PATTERNS = [
    re.compile(r"(?i)[a-z]:[\\/]+" + "Us" + "ers" + r"[\\/]"),
    re.compile("/ho" + "me/" + "run" + "ner(?:/|$)"),
    re.compile("/Us" + "ers/" + "run" + "ner(?:/|$)"),
    re.compile("/mnt/[a-z]/" + "Us" + "ers/", re.IGNORECASE),
    re.compile(r"(?i)" + "App" + "Data" + r"[\\/]+" + "Lo" + "cal" + r"[\\/]+" + "Te" + "mp"),
]


def _scan_host_paths(obj: Any, path: str = "report") -> None:
    if isinstance(obj, dict):
        for k, v in obj.items():
            _scan_host_paths(v, f"{path}.{k}")
    elif isinstance(obj, list):
        for i, v in enumerate(obj):
            _scan_host_paths(v, f"{path}[{i}]")
    elif isinstance(obj, str):
        for pattern in HOST_PATH_PATTERNS:
            if pattern.search(obj):
                raise VerifyError("host_path_rejected", "report contains a private/host absolute path",
                                  {"path": path, "pattern": pattern.pattern})


def _scan_token_claims(obj: Any, path: str = "report") -> None:
    allowed_keys = {"tokenization_measured", "no_token_savings_claim", "no_token_claims"}
    forbidden_keys = re.compile(r"(?i)(token[_ -]?(saving|savings|saved|reduction|usage|estimate|count|consumption)|llm[_ -]?token)")
    claim_sentence = re.compile(r"(?i)\b(token|tokens|llm)\b[^.\n]{0,60}\b(savings?|saved|reduction|reduced|usage|consumption|estimate|estimated|faster)\b|\b(savings?|saved|reduction|reduced|usage|consumption|estimate|estimated)\b[^.\n]{0,60}\b(token|tokens|llm)\b")
    negation = re.compile(r"(?i)\b(no|not|never|without|cannot|isn't|aren't|doesn't|don't)\b")
    if isinstance(obj, dict):
        for k, v in obj.items():
            if k not in allowed_keys and forbidden_keys.search(str(k)):
                raise VerifyError("token_claim_rejected", "report contains a forbidden token savings/usage claim field", {"path": f"{path}.{k}"})
            _scan_token_claims(v, f"{path}.{k}")
    elif isinstance(obj, list):
        for i, v in enumerate(obj):
            _scan_token_claims(v, f"{path}[{i}]")
    elif isinstance(obj, str):
        for sentence in re.split(r"(?<=[.!?])\s+|\n+", obj):
            if claim_sentence.search(sentence) and not negation.search(sentence):
                raise VerifyError("token_claim_rejected", "report contains a positive token savings/usage claim without negation",
                                  {"path": path, "sentence": sentence})


def verify_report(report: Any, source_report: Any, tasks_doc: Any, corpus_manifest: Any) -> dict[str, Any]:
    report = require_dict(report, "schema_error", "report")
    require(report.get("schema") == REPORT_SCHEMA, "schema_error", "unexpected report schema", report.get("schema"))
    require(report.get("ok") is True and report.get("status") == "success", "schema_error", "report is not successful", report.get("ok"))
    require(isinstance(source_report, dict), "source_report_invalid", "source report must be object")
    require(isinstance(tasks_doc, dict), "schema_error", "tasks manifest must be object")
    require(isinstance(corpus_manifest, dict), "schema_error", "corpus manifest must be object")
    _scan_host_paths(report)
    # Token/proxy overclaim boundary checks before value equality.
    conclusion = require_dict(report.get("conclusion"), "token_claim_rejected", "report.conclusion")
    if conclusion.get("tokenization_measured") is not False or conclusion.get("bytes_are_proxy_only") is not True or \
            conclusion.get("no_token_savings_claim") is not True or conclusion.get("latency_measured") is not False or \
            conclusion.get("no_latency_claim") is not True:
        raise VerifyError("token_claim_rejected", "tokenization/latency/proxy flags must deny token/latency claims")
    _scan_token_claims(report)
    limitations = require_list(report.get("limitations"), "schema_error", "limitations")
    joined_limits = " ".join(str(x) for x in limitations).lower()
    require(len(limitations) >= 5 and all(p in joined_limits for p in EXPECTED_LIMITATION_PHRASES),
            "schema_error", "limitations missing required byte-proxy/token/cursor/provenance/work/latency boundaries")
    require(report.get("contracts") == T.contracts(), "contract_mismatch",
            "report projection contracts differ from frozen explicit opt-in contract")

    # Validate source report canonical hash, raw body hashes and pin before recomputation.
    source = require_dict(report.get("source"), "source_hash_mismatch", "report.source")
    require(source.get("workflow_report_canonical_sha256") == T.sha256_json(source_report), "source_hash_mismatch",
            "source #276 report canonical SHA-256 mismatch")
    require(source.get("tasks_manifest_canonical_sha256") == T.sha256_json(tasks_doc), "source_hash_mismatch",
            "tasks manifest canonical SHA-256 mismatch")
    require(source.get("corpus_manifest_canonical_sha256") == T.sha256_json(corpus_manifest), "source_hash_mismatch",
            "corpus manifest canonical SHA-256 mismatch")
    try:
        raw_map = T._raw_body_map(source_report)
    except T.ProjectionError as exc:
        raise VerifyError(exc.code, exc.message, exc.details)
    require(source.get("workflow_report_schema") == "openxref-agent-workflow-ab-benchmark-v2", "schema_error",
            "source workflow report schema mismatch")
    require(source.get("raw_response_bodies_count") == len(raw_map), "raw_body_hash_mismatch",
            "source raw body count mismatch")
    expected_hashes = {sha: T.sha256_bytes(text.encode("utf-8")) for sha, text in sorted(raw_map.items())}
    expected_bytes = {sha: len(text.encode("utf-8")) for sha, text in sorted(raw_map.items())}
    require(source.get("raw_response_body_hashes") == expected_hashes, "raw_body_hash_mismatch",
            "source raw body hash map mismatch")
    require(source.get("raw_response_body_bytes") == expected_bytes, "raw_body_hash_mismatch",
            "source raw body byte map mismatch")
    idx = require_dict(source_report.get("index"), "pin_mismatch", "source.index")
    require(source.get("pin_a") == idx.get("pin_a") and source.get("pin_b") == idx.get("pin_b") and
            isinstance(source.get("pin_a"), str) and source.get("pin_a") != source.get("pin_b"), "pin_mismatch",
            "source report pin binding mismatch")
    require(source.get("tasks_oracle_sha256") == {t["id"]: T.sha256_json(t["oracle"]) for t in tasks_doc.get("tasks", [])},
            "source_hash_mismatch", "source tasks oracle hash binding mismatch")
    require(source.get("raw_source_report_unmodified_by_tool") is True, "schema_error",
            "source unmodified flag missing")

    # The frozen #276 v2 report must still pass its own verifier unchanged.
    v276 = _load_module("verify_agent_workflow_ab_report_for_projection", WORKFLOW_VERIFIER_PATH)
    try:
        v276.verify_report(source_report, tasks_doc, corpus_manifest)
    except v276.VerifyError as exc:
        raise VerifyError("source_report_invalid", "source #276 v2 report failed its own verifier",
                          {"source_code": exc.code, "source_message": exc.message})

    try:
        expected = T.build_report(source_report, tasks_doc, corpus_manifest)
    except T.ProjectionError as exc:
        raise VerifyError(exc.code, exc.message, exc.details)
    # Targeted diffs with typed codes (negative controls).
    for key in ("workflow_report", "tasks_manifest", "corpus_manifest", "raw_response_bodies_count",
                "raw_response_body_hashes", "raw_response_body_bytes", "pin_a", "pin_b", "workflow_report_schema"):
        require(source.get(key) == expected["source"].get(key), "source_hash_mismatch" if "hash" in key else "schema_error",
                f"report source.{key} differs from recomputed source")
    require(report.get("equivalence") == expected["equivalence"], "equivalence_mismatch",
            "context item.data vs GET equivalence section differs from recomputation",
            {"expected_pairs": expected["equivalence"]["checked_unique_pairs"]})
    require(report.get("byte_decomposition", {}).get("tokenization_measured") is False and
            report.get("byte_decomposition", {}).get("latency_measured") is False and
            report.get("byte_decomposition", {}).get("bytes_are_proxy_only") is True, "token_claim_rejected",
            "byte_decomposition proxy/token flags mismatch")
    rep_tasks = require_dict(report.get("byte_decomposition", {}).get("tasks"), "bytes_mismatch", "byte_decomposition.tasks")
    exp_tasks = expected["byte_decomposition"]["tasks"]
    require(set(rep_tasks) == set(exp_tasks), "bytes_mismatch", "byte decomposition task set mismatch")
    for tid, exp_t in exp_tasks.items():
        rep_t = require_dict(rep_tasks.get(tid), "bytes_mismatch", f"byte_decomposition.tasks.{tid}")
        rep_wf = require_dict(rep_t.get("workflow"), "bytes_mismatch", f"{tid}.workflow")
        exp_wf = exp_t["workflow"]
        for key in ("repeats_checked", "all_repeats_identical", "plain_get"):
            require(rep_wf.get(key) == exp_wf[key], "bytes_mismatch", f"{tid}.workflow.{key} mismatch")
        rep_ctx = require_dict(rep_wf.get("existing_context"), "bytes_mismatch", f"{tid}.existing_context")
        exp_ctx = exp_wf["existing_context"]
        # Work hiding/delta checks use dedicated code.
        for key in ("work_removal_delta_bytes_total", "work_removal_alone_offsets_response_delta",
                    "work_removal_alone_offsets_total_body_delta", "response_bytes_delta_after_work_removal_vs_get",
                    "total_body_bytes_delta_after_work_removal_vs_get"):
            require(rep_ctx.get(key) == exp_ctx[key], "work_hiding_rejected",
                    f"{tid}.existing_context.{key} differs from honest work accounting")
        for key in exp_ctx:
            if key in ("work_removal_delta_bytes_total", "work_removal_alone_offsets_response_delta",
                       "work_removal_alone_offsets_total_body_delta",
                       "response_bytes_delta_after_work_removal_vs_get",
                       "total_body_bytes_delta_after_work_removal_vs_get"):
                continue
            require(rep_ctx.get(key) == exp_ctx[key], "bytes_mismatch",
                    f"{tid}.existing_context.{key} differs from recomputed byte decomposition")
        rep_cands = require_dict(rep_t.get("candidates"), "bytes_mismatch", f"{tid}.candidates")
        exp_cands = exp_t["candidates"]
        require(set(rep_cands) == set(exp_cands), "schema_error", f"{tid} candidate modes mismatch")
        for mode, exp_c in exp_cands.items():
            rep_c = require_dict(rep_cands.get(mode), "bytes_mismatch", f"{tid}.{mode}")
            # Request projection parameter must be counted at both batch and aggregate levels.
            require(rep_c.get("request_body_bytes") == exp_c["request_body_bytes"], "request_param_not_counted",
                    f"{tid}.{mode}.request_body_bytes must include projection request field bytes")
            for key in ("response_body_bytes", "total_body_bytes", "phase1_get_response_bytes",
                        "response_bytes_delta_vs_get", "response_body_bytes_delta_vs_get",
                        "total_body_bytes_delta_vs_get",
                        "response_bytes_delta_vs_context", "response_body_bytes_delta_vs_context",
                        "total_body_bytes_delta_vs_context",
                        "response_body_bytes_saving_vs_context", "total_body_bytes_saving_vs_context"):
                require(rep_c.get(key) == exp_c[key], "bytes_mismatch",
                        f"{tid}.{mode}.{key} differs from recomputed byte accounting")
            rep_batches = require_list(rep_c.get("context_batches"), "bytes_mismatch", f"{tid}.{mode}.context_batches")
            exp_batches = exp_c["context_batches"]
            require(len(rep_batches) == len(exp_batches), "projection_mismatch", f"{tid}.{mode} batch count mismatch")
            for i, (rb, eb) in enumerate(zip(rep_batches, exp_batches)):
                rb = require_dict(rb, "projection_mismatch", f"{tid}.{mode}.batch[{i}]")
                require(rb.get("projected_request_sha256") == eb["projected_request_sha256"] and
                        rb.get("projected_request_bytes") == eb["projected_request_bytes"] and
                        rb.get("original_request_sha256") == eb["original_request_sha256"] and
                        rb.get("original_request_bytes") == eb["original_request_bytes"],
                        "oracle_injection_rejected",
                        f"{tid}.{mode}.batch[{i}] projected request differs from projection of actual phase-1-derived request")
                for key in ("step", "projection_field", "original_response_sha256", "original_response_bytes",
                            "projected_response_sha256", "projected_response_bytes",
                            "response_delta_vs_original_context", "request_delta_vs_original_context",
                            "safe_dedup_fields_removed", "explicit_omissions_applied", "projection_contract"):
                    require(rb.get(key) == eb[key], "projection_mismatch",
                            f"{tid}.{mode}.batch[{i}].{key} differs from frozen projection contract",
                            {"expected": eb[key], "actual": rb.get(key)})
            require(rep_c.get("evidence_equivalence") == exp_c["evidence_equivalence"], "evidence_mismatch",
                    f"{tid}.{mode}.evidence_equivalence differs from recomputed preservation checks")
            require(rep_c["evidence_equivalence"]["all_checks_passed"] is True, "evidence_mismatch",
                    f"{tid}.{mode} evidence checks did not all pass")
    # Conclusion is derived from actual bytes and never overclaims; any extra field is unauthorized.
    rep_concl = require_dict(report.get("conclusion"), "schema_error", "report.conclusion")
    exp_concl = expected["conclusion"]
    extra_conclusion_keys = sorted(set(rep_concl) - set(exp_concl))
    require(not extra_conclusion_keys, "unauthorized_claim_rejected",
            "conclusion contains unauthorized extra fields", extra_conclusion_keys)
    for key in ("recommendation", "any_candidate_beats_plain_get_total_body_bytes",
                "any_candidate_beats_existing_context_total_body_bytes",
                "best_candidate_vs_plain_get_total_body_bytes",
                "best_candidate_vs_existing_context_total_body_bytes", "tokenization_measured",
                "latency_measured", "bytes_are_proxy_only", "no_token_savings_claim", "no_latency_claim"):
        require(rep_concl.get(key) == exp_concl[key], "bytes_mismatch",
                f"conclusion.{key} differs from recomputed byte conclusion")
    require(isinstance(rep_concl.get("basis"), str) and rep_concl["basis"] == exp_concl["basis"],
            "schema_error", "conclusion basis differs from recomputed basis")
    require(report.get("limitations") == expected["limitations"], "schema_error", "limitations differ from frozen report")
    # Strict recursive structure/key/type/value equality rejects any unknown nested fields or unauthorized prose.
    _strict_compare(report, expected, "report")
    return {
        "schema": VERIFY_SCHEMA,
        "ok": True,
        "status": "success",
        "projection_mode_count": T.PROJECTION_MODE_COUNT,
        "raw_response_bodies_count": len(raw_map),
        "source_report_verified": True,
        "recommendation": rep_concl["recommendation"],
        "any_candidate_beats_plain_get_total_body_bytes": rep_concl["any_candidate_beats_plain_get_total_body_bytes"],
        "any_candidate_beats_existing_context_total_body_bytes": rep_concl["any_candidate_beats_existing_context_total_body_bytes"],
    }


def require_dict(value: Any, code: str, label: str) -> dict[str, Any]:
    require(isinstance(value, dict), code, f"{label} must be an object", value)
    return value


def require_list(value: Any, code: str, label: str) -> list[Any]:
    require(isinstance(value, list), code, f"{label} must be a list", value)
    return value


def _strict_compare(actual: Any, expected: Any, path: str) -> None:
    if type(actual) is not type(expected):
        raise VerifyError("report_structure_mismatch", f"{path}: JSON type differs from recomputed report",
                          {"actual_type": type(actual).__name__, "expected_type": type(expected).__name__})
    if isinstance(expected, dict):
        extra = sorted(set(actual) - set(expected))
        missing = sorted(set(expected) - set(actual))
        if extra or missing:
            raise VerifyError("report_structure_mismatch", f"{path}: object keys differ from recomputed report",
                              {"extra": extra, "missing": missing})
        for key in sorted(expected):
            _strict_compare(actual[key], expected[key], f"{path}.{key}")
        return
    if isinstance(expected, list):
        if len(actual) != len(expected):
            raise VerifyError("report_structure_mismatch", f"{path}: array length differs from recomputed report",
                              {"actual": len(actual), "expected": len(expected)})
        for i, (a, e) in enumerate(zip(actual, expected)):
            _strict_compare(a, e, f"{path}[{i}]")
        return
    if actual != expected:
        raise VerifyError("report_structure_mismatch", f"{path}: value differs from recomputed report",
                          {"actual": actual, "expected": expected})


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", required=True)
    parser.add_argument("--source-report", default=str(DEFAULT_SOURCE_REPORT))
    parser.add_argument("--tasks", default=str(DEFAULT_TASKS))
    parser.add_argument("--corpus-manifest", default=str(DEFAULT_CORPUS_MANIFEST))
    args = parser.parse_args(argv)
    try:
        report = json.loads(Path(args.report).read_text(encoding="utf-8"))
        source_report = json.loads(Path(args.source_report).read_text(encoding="utf-8"))
        tasks_doc = json.loads(Path(args.tasks).read_text(encoding="utf-8"))
        corpus_manifest = json.loads(Path(args.corpus_manifest).read_text(encoding="utf-8"))
        result = verify_report(report, source_report, tasks_doc, corpus_manifest)
        sys.stdout.write(json.dumps(result, ensure_ascii=False, indent=2) + "\n")
        return 0
    except FileNotFoundError as exc:
        payload = {"schema": VERIFY_SCHEMA, "ok": False, "status": "failed",
                   "error": {"code": "input_error", "message": str(exc), "details": None}}
        sys.stdout.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
        return 1
    except json.JSONDecodeError as exc:
        payload = {"schema": VERIFY_SCHEMA, "ok": False, "status": "failed",
                   "error": {"code": "input_error", "message": f"invalid JSON: {exc}", "details": None}}
        sys.stdout.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
        return 1
    except VerifyError as exc:
        payload = {"schema": VERIFY_SCHEMA, "ok": False, "status": "failed",
                   "error": {"code": exc.code, "message": exc.message, "details": exc.details}}
        sys.stdout.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
        return 1
    except Exception as exc:
        payload = {"schema": VERIFY_SCHEMA, "ok": False, "status": "failed",
                   "error": {"code": "internal_error", "message": str(exc), "details": None}}
        sys.stdout.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
        return 1


if __name__ == "__main__":
    sys.exit(main())
