# Synthetic scale baseline

Harness: `tools/bench-synthetic.py`. It generates deterministic C files,
builds an index, repeats the build (no-op incremental), runs a small query set
through the JSON CLI, and writes one JSON report with tool/index identity.

This is a **synthetic baseline**, not an AOSP or OpenGrok equivalence claim.
Full XNU numbers remain in `docs/performance.md`.

## Reproduction

```bash
python3 tools/bench-synthetic.py \
  --files 10000 \
  --out /tmp/openxref-bench-10k \
  --binary target/x86_64-unknown-linux-musl/release/xref \
  --force
```

`report.json` contains environment, `xref build-info`, corpus size, index
bytes, full/no-op timings, and per-query hit/candidate/scanned counts.

## 2026-12-14 baseline

- binary `84b2a6a`, index format 18, extractor 8
- Linux x86_64 shared benchmark host (hardware/environment details redacted)
- corpus: 10,000 C files / 2,000 refs per 1,000 files (30,000 symbols at 10k)
- index: 29,029,398 bytes; no-op incremental: 29,062,166 bytes
- full index wall: **5.06 s**; no-op wall: **0.20 s**
- queries (CLI end-to-end, limit 100):
  - rare symbol `sym_9999`: 0.053 s, 2 hits, 11 candidates/scanned
  - common `needle`: 0.049 s, 100 hits, 1,000 candidates, 102 scanned
  - regex `/needle|sym_1/`: 0.046 s, 100 hits, 2,000 candidates, 53 scanned
  - path filter `needle file:d0000`: 0.046 s, 10 hits, 1,000 candidates, 10 scanned
  - no hit: 0.046 s, 0 hits

1,000-file run: full index 0.75 s, no-op 0.055 s, index 3.09 MB.

## Limits

- Data is generated, not real-world; use it for regression direction only.
- Query timing includes CLI process startup and snapshot open, not a warm
  long-running server SLO.
- No 1M-file run is recorded yet; machine memory/disk limits must be reported
  honestly if attempted.
