#!/usr/bin/env python3
"""Verify the committed generated-header fixture without external tools.

Checks the fixed SHA-256 table, reruns the deterministic header generator twice
per input and compares both outputs with the committed snapshots, and requires
the two variants to differ in content and definition line.
"""

from __future__ import annotations

import hashlib
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent
EXPECTED = {
    "gen_header.py": "4e897337ace8a05138e905c65c2e39ff146a3d9adf0d01e4ce92cd48e15658a3",
    "inputs/v1.json": "a6928f0151755d76d725f46c2876fcca36e0d8f728d4bfa0d5c5cc3201ab04ea",
    "inputs/v2.json": "097dcad50afed21cb04f7374766e2d9517acf3ec65a0e27d58f8811b5920c123",
    "src/main.cpp": "1fd787ffa96b5035c40c3e19d1d508168a6cd04b37172bfd1e080e07c4d51ffd",
    "generated/v1/include/generated_config.h": "5fa338f082c6422b3bd216fff9d2e05a96ad58d8530ca68b21bcfe6174c70562",
    "generated/v2/include/generated_config.h": "d12279b73984cd0121f9202480457e64015fb784728da57af9630cfec5242bb1",
    "compile_commands.v1.json": "4cfb4c85d0d204498f71d32023846002b118cfe6ccaa9686d836d2d3677e59f0",
    "compile_commands.v2.json": "e14f2d34cb3d487990763452aa5590b95c700d4a84cf963023e096606526b8ab",
    "index-v1.scip": "44ed6732fc26c46c3e0ab430ff1b5a075360de2173bbdd63dd6b229179985f29",
    "index-v1.scip.source.json": "17e4d4c329d88f5f22991068bd6c63846b0c2d2804850e374aec540e4da8c311",
    "index-v2.scip": "212c776e3524680eaced5cd460988f5d1e2459d85a3f606f1173431331b96987",
    "index-v2.scip.source.json": "f6646f0aea035a19e22b2de76af63a9482d64261a9efca22def3cae90f411801",
}


def normalized_bytes(path: Path) -> bytes:
    data = path.read_bytes()
    if path.suffix == ".scip":
        return data
    return data.replace(b"\r\n", b"\n")


def main() -> int:
    failures: list[str] = []
    for rel, expected in EXPECTED.items():
        path = ROOT / rel
        if not path.is_file():
            failures.append(f"missing {rel}")
            continue
        actual = hashlib.sha256(normalized_bytes(path)).hexdigest()
        if actual != expected:
            failures.append(f"sha256 mismatch for {rel}: {actual} != {expected}")
        chosen = normalized_bytes(path)
        print(f"{rel}: {len(chosen)} bytes sha256={actual}")

    with tempfile.TemporaryDirectory(prefix="openxref-generated-header-") as tmp:
        for variant in ("v1", "v2"):
            expected = normalized_bytes(
                ROOT / f"generated/{variant}/include/generated_config.h"
            )
            for run in range(2):
                output = Path(tmp) / f"{variant}-{run}.h"
                proc = subprocess.run(
                    [
                        sys.executable,
                        str(ROOT / "gen_header.py"),
                        "--input",
                        str(ROOT / f"inputs/{variant}.json"),
                        "--output",
                        str(output),
                    ],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                if proc.returncode != 0:
                    failures.append(
                        f"generator failed for {variant} run {run}: {proc.stderr.strip()}"
                    )
                    continue
                if output.read_bytes() != expected:
                    failures.append(
                        f"generator output for {variant} run {run} differs from committed snapshot"
                    )
            generated_lines = expected.decode("utf-8").splitlines()
            if not any("generated_value" in line for line in generated_lines):
                failures.append(f"{variant} snapshot has no generated_value")

        v1 = normalized_bytes(ROOT / "generated/v1/include/generated_config.h")
        v2 = normalized_bytes(ROOT / "generated/v2/include/generated_config.h")
        if v1 == v2:
            failures.append("v1 and v2 header snapshots must differ")
        v1_line = next(
            (i for i, line in enumerate(v1.decode("utf-8").splitlines(), 1) if "generated_value" in line),
            None,
        )
        v2_line = next(
            (i for i, line in enumerate(v2.decode("utf-8").splitlines(), 1) if "generated_value" in line),
            None,
        )
        if (v1_line, v2_line) != (5, 6):
            failures.append(f"definition lines changed: v1={v1_line} v2={v2_line}")

    if failures:
        for failure in failures:
            print(f"FAIL: {failure}", file=sys.stderr)
        return 1
    print("OK: deterministic generated headers and committed hashes verified")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
