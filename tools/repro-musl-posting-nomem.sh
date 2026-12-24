#!/usr/bin/env bash
# Public, synthetic reproducibility driver for #142
# `rebuild_ref_occurrence_keys` musl SQLITE_NOMEM diagnosis.
#
# Safety properties:
# - builds/runs only the public `posting_rebuild_probe` example against fresh
#   scratch SQLite files under --scratch-dir (or a new mktemp directory);
# - never opens an existing real index/workspace/CURRENT and never edits
#   deploy/production configuration or the kernel sysctl;
# - never deletes files or scratch directories; the final scratch path is
#   printed so the operator can inspect or clean it up explicitly;
# - refuses to continue if preflight disk/memory estimates are not satisfied.
#
# Usage examples:
#   bash tools/repro-musl-posting-nomem.sh --refs 500000
#   # In an isolated Linux VM/container whose vm.max_map_count is 150:
#   bash tools/repro-musl-posting-nomem.sh --refs 500000 \
#       --require-max-map-count 150
#
# The script records:
#   * low-scale gnu/musl positive controls (1000 refs);
#   * one deterministic prepared fixture (input/sql/schema BLAKE3 digests);
#   * rebuild-only runs on independent copies for:
#       gnu + temp_store=MEMORY (default production pragma),
#       musl + temp_store=MEMORY,
#       musl + temp_store=FILE;
#   * fresh-process verification of durable posting/meta state after close.
#
# It exits 0 for a valid experiment whether or not musl NOMEM is reproduced at
# the selected scale/limit; an unexpected invariant violation exits non-zero.

set -euo pipefail

usage() {
  awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "${BASH_SOURCE[0]}"
  cat <<'EOF'

Options:
  --scratch-dir DIR            use an explicit scratch directory (created if absent)
  --refs N                     synthetic refs count (default: 500000)
  --targets N                  synthetic ref_targets count (default: refs)
  --files N                    synthetic files count (default: max(1, refs/50))
  --symbols N                  synthetic symbols count (default: 64)
  --coverage none|mixed        synthetic document_coverage mode (default: mixed)
  --seed N                     deterministic seed (default: 142)
  --skip-build                 reuse binaries under SCRATCH/target-{gnu,musl}
  --musl-linker PATH           linker for musl target (default: musl-gcc)
  --require-max-map-count N    abort preflight unless vm.max_map_count == N
  -h, --help                   show this help text
EOF
}

SCRATCH=""
REFS=500000
TARGETS=""
FILES=""
SYMBOLS=64
COVERAGE=mixed
SEED=142
SKIP_BUILD=0
MUSL_LINKER="${MUSL_LINKER:-musl-gcc}"
REQUIRE_MAX_MAP_COUNT=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --scratch-dir) SCRATCH="${2:?missing value}"; shift 2 ;;
    --refs) REFS="${2:?missing value}"; shift 2 ;;
    --targets) TARGETS="${2:?missing value}"; shift 2 ;;
    --files) FILES="${2:?missing value}"; shift 2 ;;
    --symbols) SYMBOLS="${2:?missing value}"; shift 2 ;;
    --coverage) COVERAGE="${2:?missing value}"; shift 2 ;;
    --seed) SEED="${2:?missing value}"; shift 2 ;;
    --skip-build) SKIP_BUILD=1; shift ;;
    --musl-linker) MUSL_LINKER="${2:?missing value}"; shift 2 ;;
    --require-max-map-count) REQUIRE_MAX_MAP_COUNT="${2:?missing value}"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done

case "$REFS" in ''|*[!0-9]*) echo "--refs must be a positive integer" >&2; exit 2 ;; esac
[[ "$REFS" -ge 1 ]] || { echo "--refs must be >= 1" >&2; exit 2; }
[[ -n "$TARGETS" ]] || TARGETS="$REFS"
[[ -n "$FILES" ]] || { FILES=$(( REFS / 50 )); [[ "$FILES" -ge 1 ]] || FILES=1; }
case "$TARGETS$FILES$SYMBOLS$SEED" in *[!0-9]*) echo "numeric options must be non-negative integers" >&2; exit 2 ;; esac
[[ "$SYMBOLS" -ge 1 && "$FILES" -ge 1 && "$TARGETS" -ge "$REFS" ]] || {
  echo "require --symbols>=1, --files>=1, --targets>=refs" >&2; exit 2;
}
case "$COVERAGE" in none|mixed) ;; *) echo "--coverage must be none or mixed" >&2; exit 2 ;; esac

[[ "$(uname -s)" == "Linux" ]] || { echo "Linux required (probe reads /proc resource counters)" >&2; exit 2; }
command -v cargo >/dev/null || { echo "cargo not found" >&2; exit 2; }
command -v rustc >/dev/null || { echo "rustc not found" >&2; exit 2; }
command -v python3 >/dev/null || { echo "python3 not found (needed for summary/assertions)" >&2; exit 2; }
command -v cp >/dev/null || { echo "cp not found" >&2; exit 2; }

if [[ -z "$SCRATCH" ]]; then
  SCRATCH="$(mktemp -d "${TMPDIR:-/tmp}/openxref-142.XXXXXX")"
else
  mkdir -p "$SCRATCH"
  SCRATCH="$(cd "$SCRATCH" && pwd)"
fi
mkdir -p "$SCRATCH"

ARCH="$(uname -m)"
case "$ARCH" in
  x86_64) MUSL_TRIPLE="x86_64-unknown-linux-musl" ;;
  aarch64) MUSL_TRIPLE="aarch64-unknown-linux-musl" ;;
  *) echo "unsupported architecture for this script: $ARCH" >&2; exit 2 ;;
esac
GNU_TRIPLE="$(rustc -vV | awk '/^host:/ {print $2}')"
MUSL_ENV_KEY="CARGO_TARGET_$(printf '%s' "$MUSL_TRIPLE" | tr 'a-z-' 'A-Z_')_LINKER"

# ---------------------------------------------------------------------------
# Preflight: disk, memory, time, VMA limit, toolchain.
# ---------------------------------------------------------------------------
avail_disk_kb="$(df -Pk "$SCRATCH" | awk 'NR==2 {print $4}')"
mem_available_kb="$(awk '/^MemAvailable:/ {print $2}' /proc/meminfo)"
mem_total_kb="$(awk '/^MemTotal:/ {print $2}' /proc/meminfo)"
max_map_count="$(cat /proc/sys/vm/max_map_count 2>/dev/null || echo unknown)"
overcommit="$(cat /proc/sys/vm/overcommit_memory 2>/dev/null || echo unknown)"

# Conservative linear estimates from public synthetic runs:
#   fixture/committed DB: <= ~450 bytes/ref (seed + 3 copies <= ~1.6 KB/ref);
#   peak rebuild RSS: <= ~220 bytes/ref + margin;
#   wall: prepare + 3 rebuilds ~ 0.075 s/ref + fixed overhead.
if [[ -n "$REQUIRE_MAX_MAP_COUNT" ]]; then
  [[ "$REQUIRE_MAX_MAP_COUNT" =~ ^[0-9]+$ ]] || { echo "--require-max-map-count must be an integer" >&2; exit 2; }
  if [[ "$max_map_count" != "$REQUIRE_MAX_MAP_COUNT" ]]; then
    echo "preflight failed: vm.max_map_count=$max_map_count, required $REQUIRE_MAX_MAP_COUNT" >&2
    echo "set it only in an isolated test VM/container (this script never changes sysctl)" >&2
    exit 2
  fi
fi
est_disk_kb=$(( REFS * 2 + 512 * 1024 ))
est_mem_kb=$(( REFS * 220 / 1024 + 1024 * 1024 ))
est_mem_kb=$(( est_mem_kb + (SKIP_BUILD == 0 ? 2 * 1024 * 1024 : 512 * 1024) ))
est_seconds=$(( 60 + REFS * 80 / 1000000 ))

echo "== preflight =="
echo "scratch=$SCRATCH"
echo "host=$(uname -srm)"
echo "rusc=$(rustc --version) cargo=$(cargo --version)"
echo "gnu_target=$GNU_TRIPLE musl_target=$MUSL_TRIPLE"
echo "disk_available_kb=$avail_disk_kb estimated_required_kb=$est_disk_kb"
echo "mem_total_kb=$mem_total_kb mem_available_kb=$mem_available_kb estimated_peak_plus_build_kb=$est_mem_kb"
echo "vm.max_map_count=$max_map_count overcommit_memory=$overcommit"
echo "estimated_wall_seconds≈$est_seconds (prepare + 3 rebuilds; excludes cargo build)"

if [[ "$avail_disk_kb" -lt "$est_disk_kb" ]]; then
  echo "preflight failed: insufficient disk space in $SCRATCH" >&2
  exit 2
fi
if [[ "$mem_available_kb" -lt "$est_mem_kb" ]]; then
  echo "preflight failed: insufficient available memory (reduce --refs or free memory)" >&2
  exit 2
fi
if [[ "$SKIP_BUILD" -eq 0 ]]; then
  if command -v rustup >/dev/null; then
    if ! rustup target list --installed | grep -qx "$MUSL_TRIPLE"; then
      echo "preflight failed: rust target $MUSL_TRIPLE is not installed (rustup target add $MUSL_TRIPLE)" >&2
      exit 2
    fi
  fi
  if ! command -v "$MUSL_LINKER" >/dev/null; then
    echo "preflight failed: musl linker '$MUSL_LINKER' not found; install musl-tools or pass --musl-linker" >&2
    exit 2
  fi
fi

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

# ---------------------------------------------------------------------------
# Build public probe for gnu and musl targets in scratch target dirs.
# ---------------------------------------------------------------------------
if [[ "$SKIP_BUILD" -eq 0 ]]; then
  echo "== build gnu probe =="
  CARGO_TARGET_DIR="$SCRATCH/target-gnu" cargo build --release -p xref-index \
    --example posting_rebuild_probe --target "$GNU_TRIPLE"
  echo "== build musl probe =="
  env "$MUSL_ENV_KEY=$MUSL_LINKER" CARGO_TARGET_DIR="$SCRATCH/target-musl" \
    cargo build --release -p xref-index --example posting_rebuild_probe \
    --target "$MUSL_TRIPLE"
fi

GNU_BIN="$SCRATCH/target-gnu/$GNU_TRIPLE/release/examples/posting_rebuild_probe"
MUSL_BIN="$SCRATCH/target-musl/$MUSL_TRIPLE/release/examples/posting_rebuild_probe"
[[ -x "$GNU_BIN" ]] || { echo "missing gnu probe binary: $GNU_BIN" >&2; exit 2; }
[[ -x "$MUSL_BIN" ]] || { echo "missing musl probe binary: $MUSL_BIN" >&2; exit 2; }

run_case() {
  local name="$1"; shift
  local json="$SCRATCH/$name.json"
  local err="$SCRATCH/$name.stderr"
  set +e
  "$@" >"$json" 2>"$err"
  local rc=$?
  set -e
  printf '%s\n' "$rc" >"$SCRATCH/$name.rc"
  if [[ "$rc" -ne 0 ]]; then
    echo "warning: probe process '$name' exited rc=$rc (stderr: $err)" >&2
  fi
}

SPEC=(--refs "$REFS" --targets "$TARGETS" --files "$FILES" \
  --symbols "$SYMBOLS" --coverage "$COVERAGE" --seed "$SEED")

# ---------------------------------------------------------------------------
# Low-scale positive controls (both environments must commit).
# ---------------------------------------------------------------------------
echo "== low-scale positive controls (1000 refs) =="
run_case control-gnu "$GNU_BIN" --db "$SCRATCH/control-gnu.sqlite" \
  --refs 1000 --targets 1000 --files 20 --symbols 8 --coverage none --seed "$SEED"
run_case control-musl "$MUSL_BIN" --db "$SCRATCH/control-musl.sqlite" \
  --refs 1000 --targets 1000 --files 20 --symbols 8 --coverage none --seed "$SEED"

# ---------------------------------------------------------------------------
# Deterministic prepared fixture and three single-factor rebuild variants.
# ---------------------------------------------------------------------------
echo "== prepare deterministic fixture =="
run_case prepared "$MUSL_BIN" --db "$SCRATCH/prepared.sqlite" "${SPEC[@]}" --prepare-only

cp --reflink=auto "$SCRATCH/prepared.sqlite" "$SCRATCH/gnu-memory.sqlite"
cp --reflink=auto "$SCRATCH/prepared.sqlite" "$SCRATCH/musl-memory.sqlite"
cp --reflink=auto "$SCRATCH/prepared.sqlite" "$SCRATCH/musl-file.sqlite"

echo "== rebuild-only: gnu temp_store=MEMORY =="
run_case gnu-memory "$GNU_BIN" --db "$SCRATCH/gnu-memory.sqlite" "${SPEC[@]}" --rebuild-only
echo "== rebuild-only: musl temp_store=MEMORY =="
run_case musl-memory "$MUSL_BIN" --db "$SCRATCH/musl-memory.sqlite" "${SPEC[@]}" --rebuild-only
echo "== rebuild-only: musl temp_store=FILE (single-factor mitigation probe) =="
run_case musl-file "$MUSL_BIN" --db "$SCRATCH/musl-file.sqlite" "${SPEC[@]}" --rebuild-only --temp-store file

# Fresh-process durable-state verification for every variant (also recovers
# any WAL left by an interrupted/failed transaction under VMA pressure).
echo "== fresh-process verify-only =="
for name in gnu-memory musl-memory musl-file; do
  run_case "$name.verify" "$GNU_BIN" --verify-only --db "$SCRATCH/$name.sqlite"
done

# ---------------------------------------------------------------------------
# Summary + invariants.
# ---------------------------------------------------------------------------
echo "== results =="
python3 - "$SCRATCH" <<'PY'
import json
import os
import sys

scratch = sys.argv[1]

def load(name):
    path = os.path.join(scratch, name + ".json")
    with open(path, "r", encoding="utf-8") as handle:
        return json.load(handle)

def rc(name):
    path = os.path.join(scratch, name + ".rc")
    return open(path).read().strip() if os.path.exists(path) else "?"

def mb(value):
    return "null" if value is None else f"{value / (1024 * 1024):.1f}MiB"

def row(name, data):
    res = data.get("resources", {})
    postings = data.get("posting_rows", {})
    return {
        "case": name,
        "rc": rc(name),
        "env": data.get("target_env"),
        "temp_store": data.get("pragmas", {}).get("temp_store"),
        "status": data.get("status"),
        "error_stage": data.get("error_stage"),
        "sqlite_code": data.get("error_sqlite_code"),
        "tx": data.get("transaction_state"),
        "postings": f"{postings.get('ref_occurrence_keys')}/{postings.get('ref_origin_occurrence_keys')}",
        "sqlite_hw": mb(res.get("sqlite_memory_highwater_bytes")),
        "rss_hwm": f"{(res.get('proc_vm_hwm_kb') or 0) / 1024:.1f}MiB",
        "maps_peak": res.get("maps_peak_during_rebuild"),
        "max_map_count": data.get("limits", {}).get("max_map_count"),
        "rebuild_s": None if data.get("rebuild_ms") is None else round(data["rebuild_ms"] / 1000, 2),
        "digest": (data.get("input_digest_blake3") or "")[:16],
    }

names = ["control-gnu", "control-musl", "prepared", "gnu-memory", "musl-memory", "musl-file"]
docs = {name: load(name) for name in names}

for name in names:
    print(json.dumps(row(name, docs[name]), ensure_ascii=False, sort_keys=True))

prepared_digest = load("prepared").get("input_digest_blake3")
for name in ["gnu-memory", "musl-memory", "musl-file"]:
    verify = load(name + ".verify")
    assert verify.get("status") == "ok", f"{name} verify-only failed"
    assert verify.get("fixture_input_digest_blake3") == prepared_digest, f"{name} fixture digest mismatch"
    print(json.dumps({
        "case": name + ".verify",
        "rc": rc(name + ".verify"),
        "postings": verify.get("post_close_posting_rows"),
        "meta_markers": verify.get("post_close_meta_markers_present"),
        "fixture_digest": (verify.get("fixture_input_digest_blake3") or "")[:16],
    }, ensure_ascii=False, sort_keys=True))

for name in names:
    assert rc(name) == "0", f"{name} probe process failed with exit code {rc(name)}"

control_gnu, control_musl = docs["control-gnu"], docs["control-musl"]
for name, data in [("control-gnu", control_gnu), ("control-musl", control_musl)]:
    assert data["status"] == "ok", f"{name}: {data['status']}"
    assert data["posting_rows"] == {"ref_occurrence_keys": 1000, "ref_origin_occurrence_keys": 1000}
assert control_gnu["input_digest_blake3"] == control_musl["input_digest_blake3"]

prepared = docs["prepared"]
assert prepared["status"] == "prepared"
assert prepared["mode"] == "prepare"

gnu, musl, musl_file = docs["gnu-memory"], docs["musl-memory"], docs["musl-file"]
digests = {
    docs["prepared"]["input_digest_blake3"],
    gnu["input_digest_blake3"],
    musl["input_digest_blake3"],
    musl_file["input_digest_blake3"],
}
assert len(digests) == 1, f"input digest mismatch across variants: {digests}"
assert gnu["status"] == "ok", f"gnu memory control failed: {gnu['status']}"
assert musl_file["status"] == "ok", f"musl temp_store=FILE failed: {musl_file['status']}"
assert gnu["posting_rows"] == musl_file["posting_rows"]
assert gnu["posting_rows"]["ref_occurrence_keys"] > 0
assert gnu["posting_rows"]["ref_origin_occurrence_keys"] > 0
for name, data in [("gnu-memory", gnu), ("musl-file", musl_file)]:
    verify = load(name + ".verify")
    assert verify["post_close_posting_rows"] == data["posting_rows"], f"{name} durable posting mismatch"
    assert verify["post_close_meta_markers_present"] == {
        "ref_occurrence_keys": 1,
        "ref_origin_occurrence_keys": 1,
    }, f"{name} durable meta marker mismatch"

if musl["status"] == "ok":
    assert musl["posting_rows"] == gnu["posting_rows"], "musl postings differ from gnu oracle"
    verify_musl = load("musl-memory.verify")
    assert verify_musl["post_close_posting_rows"] == musl["posting_rows"], "musl durable posting mismatch"
    assert verify_musl["post_close_meta_markers_present"] == {
        "ref_occurrence_keys": 1,
        "ref_origin_occurrence_keys": 1,
    }, "musl durable meta marker mismatch"
    res = musl.get("resources", {})
    lim = musl.get("limits", {}).get("max_map_count")
    print(
        "RESULT: no musl NOMEM at refs=%s max_map_count=%s; "
        "maps_peak=%s sqlite_hw=%s; increase --refs or use an isolated VM with a lower vm.max_map_count."
        % (musl.get("rows", {}).get("refs"), lim, res.get("maps_peak_during_rebuild"),
           mb(res.get("sqlite_memory_highwater_bytes")))
    )
elif musl["status"] == "sqlite_nomem":
    assert musl.get("error_sqlite_code") == 7, f"unexpected primary code: {musl.get('error_sqlite_code')}"
    assert musl.get("error_stage") == "stmt2", f"unexpected error stage: {musl.get('error_stage')}"
    assert musl.get("transaction_committed") is False
    assert musl.get("transaction_state") in ("rolled_back_on_error", "rolled_back"), musl.get("transaction_state")
    verify = load("musl-memory.verify")
    assert verify["post_close_posting_rows"] == {
        "ref_occurrence_keys": 0,
        "ref_origin_occurrence_keys": 0,
    }, "failed transaction left partial postings"
    assert verify["post_close_meta_markers_present"] == {
        "ref_occurrence_keys": 0,
        "ref_origin_occurrence_keys": 0,
    }, "failed transaction left partial meta markers"
    print(
        "RESULT: reproduced musl SQLITE_NOMEM signature at stmt2 "
        "(sqlite code=7, transaction=%s, durable postings/meta=0, maps_peak=%s/%s); "
        "gnu MEMORY and musl FILE succeeded with identical durable postings."
        % (musl.get("transaction_state"),
           musl.get("resources", {}).get("maps_peak_during_rebuild"),
           musl.get("limits", {}).get("max_map_count"))
    )
else:
    raise AssertionError(f"unexpected musl result status: {musl['status']}")

print("scratch=" + scratch)
PY
