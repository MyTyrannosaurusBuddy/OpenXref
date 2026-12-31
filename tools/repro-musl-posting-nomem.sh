#!/usr/bin/env bash
# Public, synthetic reproducibility driver for #142
# `rebuild_ref_occurrence_keys` musl SQLITE_NOMEM diagnosis.
#
# Safety properties:
# - builds/runs only the public `posting_rebuild_probe` example against fresh
#   scratch SQLite files under a unique run subdirectory of --scratch-dir
#   (or a new mktemp base directory); build target dirs are reused, outputs
#   are never overwritten;
# - never opens an existing real index/workspace/CURRENT and never edits
#   deploy/production configuration or the kernel sysctl;
# - never deletes files or scratch directories; the final base/run paths are
#   printed so the operator can inspect or clean up explicitly;
# - refuses to continue if preflight disk/memory estimates are not satisfied;
# - runs small readback/hash safety checks (existing regular file, existing
#   probe DB, symlink sentinel, targets/refs mismatch, tampered fixture row
#   deletion and same-count value mutation) before the experiment;
# - asserts actual target_env / SQLite version / full compile_options /
#   schema+SQL+spec+content digests / row counts / temp_store / process exit
#   codes for every variant; wrong target/pragma/compile options fail non-zero.
#
# Usage examples:
#   bash tools/repro-musl-posting-nomem.sh --refs 500000
#   # In an isolated Linux VM/container whose vm.max_map_count is 150:
#   bash tools/repro-musl-posting-nomem.sh --refs 500000 \
#       --require-max-map-count 150
#
# The script records:
#   * low-scale gnu/musl positive controls (1000 refs);
#   * one deterministic prepared fixture (spec digest + actual logical row
#     counts + actual content digest, all embedded in the fixture metadata);
#   * rebuild-only runs on independent exclusive copies for:
#       gnu + temp_store=MEMORY (default production pragma),
#       musl + temp_store=MEMORY,
#       musl + temp_store=FILE;
#   * fresh-process read-only verification (fixture integrity + durable
#     posting/meta state) after close.
#
# It exits 0 for a valid experiment whether or not musl NOMEM is reproduced at
# the selected scale/limit; an unexpected invariant violation exits non-zero.

set -euo pipefail

usage() {
  awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "${BASH_SOURCE[0]}"
  cat <<'EOF'

Options:
  --scratch-dir DIR            base scratch directory for build targets and a new unique run dir
  --refs N                     synthetic refs count (default: 500000)
  --targets N                  must equal --refs (default: refs)
  --files N                    synthetic files count (default: max(1, refs/50))
  --symbols N                  synthetic symbols count (default: 64)
  --coverage none|mixed        synthetic document_coverage mode (default: mixed)
  --seed N                     deterministic seed (default: 142)
  --skip-build                 reuse already built binaries under BASE/target-{gnu,musl}
  --musl-linker PATH           linker for musl target (default: musl-gcc)
  --require-max-map-count N    abort preflight unless vm.max_map_count == N
  -h, --help                   show this help text
EOF
}

BASE_SCRATCH=""
REFS=500000
TARGETS=""
FILES=""
SYMBOLS=64
COVERAGE=mixed
SEED=142
SKIP_BUILD=0
MUSL_LINKER="${MUSL_LINKER:-musl-gcc}"
REQUIRE_MAX_MAP_COUNT=""
EXPECTED_SQLITE_VERSION="3.54.1"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --scratch-dir) BASE_SCRATCH="${2:?missing value}"; shift 2 ;;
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
[[ "$SYMBOLS" -ge 1 && "$FILES" -ge 1 ]] || { echo "require --symbols>=1 and --files>=1" >&2; exit 2; }
if [[ "$TARGETS" -ne "$REFS" ]]; then
  echo "--targets ($TARGETS) must equal --refs ($REFS): supported fixture has one unique rank-0 target per ref" >&2
  exit 2
fi
case "$COVERAGE" in none|mixed) ;; *) echo "--coverage must be none or mixed" >&2; exit 2 ;; esac

[[ "$(uname -s)" == "Linux" ]] || { echo "Linux required (probe reads /proc resource counters)" >&2; exit 2; }
command -v cargo >/dev/null || { echo "cargo not found" >&2; exit 2; }
command -v rustc >/dev/null || { echo "rustc not found" >&2; exit 2; }
command -v python3 >/dev/null || { echo "python3 not found (needed for summary/assertions)" >&2; exit 2; }
command -v cp >/dev/null || { echo "cp not found" >&2; exit 2; }
command -v sha256sum >/dev/null || { echo "sha256sum not found" >&2; exit 2; }
command -v ln >/dev/null || { echo "ln not found" >&2; exit 2; }

if [[ -z "$BASE_SCRATCH" ]]; then
  BASE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/openxref-142-base.XXXXXX")"
else
  if [[ -L "$BASE_SCRATCH" || ( -e "$BASE_SCRATCH" && ! -d "$BASE_SCRATCH" ) ]]; then
    echo "preflight failed: --scratch-dir must be a real directory, not a symlink/file" >&2
    exit 2
  fi
  mkdir -p "$BASE_SCRATCH"
  BASE_DIR="$(cd "$BASE_SCRATCH" && pwd)"
fi
mkdir -p "$BASE_DIR"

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
avail_disk_kb="$(df -Pk "$BASE_DIR" | awk 'NR==2 {print $4}')"
mem_available_kb="$(awk '/^MemAvailable:/ {print $2}' /proc/meminfo)"
mem_total_kb="$(awk '/^MemTotal:/ {print $2}' /proc/meminfo)"
max_map_count="$(cat /proc/sys/vm/max_map_count 2>/dev/null || echo unknown)"
overcommit="$(cat /proc/sys/vm/overcommit_memory 2>/dev/null || echo unknown)"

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
echo "scratch_base=$BASE_DIR"
echo "host=$(uname -srm)"
echo "rusc=$(rustc --version) cargo=$(cargo --version)"
echo "gnu_target=$GNU_TRIPLE musl_target=$MUSL_TRIPLE"
echo "disk_available_kb=$avail_disk_kb estimated_required_kb=$est_disk_kb"
echo "mem_total_kb=$mem_total_kb mem_available_kb=$mem_available_kb estimated_peak_plus_build_kb=$est_mem_kb"
echo "vm.max_map_count=$max_map_count overcommit_memory=$overcommit"
echo "expected_sqlite_version=$EXPECTED_SQLITE_VERSION"
echo "estimated_wall_seconds≈$est_seconds (prepare + 3 rebuilds; excludes cargo build)"

if [[ "$avail_disk_kb" -lt "$est_disk_kb" ]]; then
  echo "preflight failed: insufficient disk space in $BASE_DIR" >&2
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
# Build public probe for gnu and musl targets in reusable base target dirs.
# ---------------------------------------------------------------------------
if [[ "$SKIP_BUILD" -eq 0 ]]; then
  echo "== build gnu probe =="
  CARGO_TARGET_DIR="$BASE_DIR/target-gnu" cargo build --release -p xref-index \
    --example posting_rebuild_probe --target "$GNU_TRIPLE"
  echo "== build musl probe =="
  env "$MUSL_ENV_KEY=$MUSL_LINKER" CARGO_TARGET_DIR="$BASE_DIR/target-musl" \
    cargo build --release -p xref-index --example posting_rebuild_probe \
    --target "$MUSL_TRIPLE"
fi

GNU_BIN="$BASE_DIR/target-gnu/$GNU_TRIPLE/release/examples/posting_rebuild_probe"
MUSL_BIN="$BASE_DIR/target-musl/$MUSL_TRIPLE/release/examples/posting_rebuild_probe"
[[ -f "$GNU_BIN" && -x "$GNU_BIN" ]] || { echo "missing gnu probe binary: $GNU_BIN" >&2; exit 2; }
[[ -f "$MUSL_BIN" && -x "$MUSL_BIN" ]] || { echo "missing musl probe binary: $MUSL_BIN" >&2; exit 2; }

# Each invocation gets an exclusive unique run directory; old run outputs are
# never overwritten or deleted.
RUN_DIR="$(mktemp -d "$BASE_DIR/run.XXXXXX")"
[[ -d "$RUN_DIR" && ! -L "$RUN_DIR" ]] || { echo "failed to create unique run dir under $BASE_DIR" >&2; exit 2; }
echo "run_dir=$RUN_DIR"

run_case() {
  local name="$1"; shift
  local json="$RUN_DIR/$name.json"
  local err="$RUN_DIR/$name.stderr"
  set +e
  "$@" >"$json" 2>"$err"
  local rc=$?
  set -e
  printf '%s\n' "$rc" >"$RUN_DIR/$name.rc"
  if [[ "$rc" -ne 0 ]]; then
    echo "warning: probe process '$name' exited rc=$rc (stderr: $err)" >&2
  fi
}

expect_probe_failure() {
  local label="$1"; shift
  set +e
  "$@" >"$SAFETY_DIR/$label.out" 2>"$SAFETY_DIR/$label.err"
  local rc=$?
  set -e
  if [[ "$rc" -eq 0 ]]; then
    echo "safety negative control failed: '$label' unexpectedly exited 0" >&2
    exit 1
  fi
}

file_sha256() {
  sha256sum "$1" | awk '{print $1}'
}

copy_exclusive() {
  local src="$1"
  local dst="$2"
  if [[ -e "$dst" || -L "$dst" ]]; then
    echo "refusing to overwrite existing path or symlink: $dst" >&2
    exit 1
  fi
  cp --reflink=auto "$src" "$dst"
  if [[ ! -f "$dst" || -L "$dst" ]]; then
    echo "copy destination is not a regular file: $dst" >&2
    exit 1
  fi
}

# ---------------------------------------------------------------------------
# Small safety/negative controls: existing paths/symlinks, targets mismatch,
# fixture row tamper (deleted row and same-count value mutation). All use
# tiny 10-ref fixtures and preserve sentinels readback/hash unchanged.
# ---------------------------------------------------------------------------
SAFETY_DIR="$RUN_DIR/safety"
mkdir "$SAFETY_DIR"
echo "== safety negative controls (tiny fixtures, no deletion) =="
TINY_SPEC=(--refs 10 --targets 10 --files 1 --symbols 2 --coverage mixed --seed 142)

printf 'sentinel-regular\n' >"$SAFETY_DIR/regular.sqlite"
regular_before="$(file_sha256 "$SAFETY_DIR/regular.sqlite")"
expect_probe_failure regular-file "$MUSL_BIN" --db "$SAFETY_DIR/regular.sqlite" \
  "${TINY_SPEC[@]}" --prepare-only
regular_after="$(file_sha256 "$SAFETY_DIR/regular.sqlite")"
[[ "$regular_before" == "$regular_after" && -f "$SAFETY_DIR/regular.sqlite" && ! -L "$SAFETY_DIR/regular.sqlite" ]] || {
  echo "safety check failed: regular sentinel was modified" >&2; exit 1;
}

"$MUSL_BIN" --db "$SAFETY_DIR/existing.sqlite" "${TINY_SPEC[@]}" --prepare-only \
  >"$SAFETY_DIR/existing-prepare.json"
existing_before="$(file_sha256 "$SAFETY_DIR/existing.sqlite")"
expect_probe_failure existing-db "$MUSL_BIN" --db "$SAFETY_DIR/existing.sqlite" \
  "${TINY_SPEC[@]}" --prepare-only
existing_after="$(file_sha256 "$SAFETY_DIR/existing.sqlite")"
[[ "$existing_before" == "$existing_after" && -f "$SAFETY_DIR/existing.sqlite" ]] || {
  echo "safety check failed: existing probe DB was modified" >&2; exit 1;
}

printf 'sentinel-target\n' >"$SAFETY_DIR/symlink-target.sqlite"
ln -s symlink-target.sqlite "$SAFETY_DIR/symlink.sqlite"
symlink_before="$(file_sha256 "$SAFETY_DIR/symlink-target.sqlite")"
expect_probe_failure symlink-write "$MUSL_BIN" --db "$SAFETY_DIR/symlink.sqlite" \
  "${TINY_SPEC[@]}" --prepare-only
expect_probe_failure symlink-verify "$MUSL_BIN" --verify-only --db "$SAFETY_DIR/symlink.sqlite"
symlink_after="$(file_sha256 "$SAFETY_DIR/symlink-target.sqlite")"
[[ "$symlink_before" == "$symlink_after" && -L "$SAFETY_DIR/symlink.sqlite" && -f "$SAFETY_DIR/symlink-target.sqlite" ]] || {
  echo "safety check failed: symlink sentinel/target was modified" >&2; exit 1;
}

expect_probe_failure targets-mismatch "$MUSL_BIN" --db "$SAFETY_DIR/targets-mismatch.sqlite" \
  --refs 10 --targets 31 --files 1 --symbols 2 --coverage mixed --seed 142 --prepare-only
[[ ! -e "$SAFETY_DIR/targets-mismatch.sqlite" && ! -L "$SAFETY_DIR/targets-mismatch.sqlite" ]] || {
  echo "safety check failed: mismatched targets unexpectedly created a DB" >&2; exit 1;
}

copy_exclusive "$SAFETY_DIR/existing.sqlite" "$SAFETY_DIR/tampered-delete.sqlite"
copy_exclusive "$SAFETY_DIR/existing.sqlite" "$SAFETY_DIR/tampered-modify.sqlite"
python3 - "$SAFETY_DIR/tampered-delete.sqlite" "$SAFETY_DIR/tampered-modify.sqlite" <<'PY'
import sqlite3
import sys

delete_path, modify_path = sys.argv[1], sys.argv[2]
con = sqlite3.connect(delete_path)
con.execute("DELETE FROM ref_targets WHERE ref_id=(SELECT MIN(ref_id) FROM ref_targets)")
con.execute("DELETE FROM refs WHERE id=(SELECT MAX(id) FROM refs)")
con.commit()
con.close()
con = sqlite3.connect(modify_path)
con.execute("UPDATE refs SET line=line+7 WHERE id=(SELECT MIN(id) FROM refs)")
con.commit()
con.close()
PY
delete_before="$(file_sha256 "$SAFETY_DIR/tampered-delete.sqlite")"
expect_probe_failure tampered-delete "$MUSL_BIN" --db "$SAFETY_DIR/tampered-delete.sqlite" \
  "${TINY_SPEC[@]}" --rebuild-only
delete_after="$(file_sha256 "$SAFETY_DIR/tampered-delete.sqlite")"
[[ "$delete_before" == "$delete_after" ]] || {
  echo "safety check failed: tampered-delete fixture was modified during refusal" >&2; exit 1;
}
modify_before="$(file_sha256 "$SAFETY_DIR/tampered-modify.sqlite")"
expect_probe_failure tampered-modify "$MUSL_BIN" --db "$SAFETY_DIR/tampered-modify.sqlite" \
  "${TINY_SPEC[@]}" --rebuild-only
modify_after="$(file_sha256 "$SAFETY_DIR/tampered-modify.sqlite")"
[[ "$modify_before" == "$modify_after" ]] || {
  echo "safety check failed: tampered-modify fixture was modified during refusal" >&2; exit 1;
}
echo "safety_negative_controls=ok (regular-file/existing-db/symlink/targets-mismatch/tampered-delete/tampered-modify refused; sentinel hashes unchanged)"

SPEC=(--refs "$REFS" --targets "$TARGETS" --files "$FILES" \
  --symbols "$SYMBOLS" --coverage "$COVERAGE" --seed "$SEED")

# ---------------------------------------------------------------------------
# Low-scale positive controls (both environments must commit).
# ---------------------------------------------------------------------------
echo "== low-scale positive controls (1000 refs) =="
run_case control-gnu "$GNU_BIN" --db "$RUN_DIR/control-gnu.sqlite" \
  --refs 1000 --targets 1000 --files 20 --symbols 8 --coverage none --seed "$SEED"
run_case control-musl "$MUSL_BIN" --db "$RUN_DIR/control-musl.sqlite" \
  --refs 1000 --targets 1000 --files 20 --symbols 8 --coverage none --seed "$SEED"

# ---------------------------------------------------------------------------
# Deterministic prepared fixture and three single-factor rebuild variants.
# ---------------------------------------------------------------------------
echo "== prepare deterministic fixture =="
run_case prepared "$MUSL_BIN" --db "$RUN_DIR/prepared.sqlite" "${SPEC[@]}" --prepare-only
if [[ "$(cat "$RUN_DIR/prepared.rc")" != "0" ]]; then
  echo "prepare failed rc=$(cat "$RUN_DIR/prepared.rc"); refusing to continue to copies" >&2
  exit 1
fi
python3 - "$RUN_DIR/prepared.json" <<'PY'
import json
import sys

data = json.load(open(sys.argv[1], encoding="utf-8"))
assert data.get("status") == "prepared", data
assert data.get("mode") == "prepare", data
assert data.get("fixture_version") == "3", data
assert data.get("spec_digest_blake3"), data
assert data.get("fixture_content_digest_blake3"), data
assert data.get("fixture_row_counts"), data
PY

copy_exclusive "$RUN_DIR/prepared.sqlite" "$RUN_DIR/gnu-memory.sqlite"
copy_exclusive "$RUN_DIR/prepared.sqlite" "$RUN_DIR/musl-memory.sqlite"
copy_exclusive "$RUN_DIR/prepared.sqlite" "$RUN_DIR/musl-file.sqlite"

echo "== rebuild-only: gnu temp_store=MEMORY =="
run_case gnu-memory "$GNU_BIN" --db "$RUN_DIR/gnu-memory.sqlite" "${SPEC[@]}" --rebuild-only
echo "== rebuild-only: musl temp_store=MEMORY =="
run_case musl-memory "$MUSL_BIN" --db "$RUN_DIR/musl-memory.sqlite" "${SPEC[@]}" --rebuild-only
echo "== rebuild-only: musl temp_store=FILE (single-factor mitigation probe) =="
run_case musl-file "$MUSL_BIN" --db "$RUN_DIR/musl-file.sqlite" "${SPEC[@]}" --rebuild-only --temp-store file

# Fresh-process read-only verification for every variant (also recovers any
# WAL left by an interrupted/failed transaction under VMA pressure).
echo "== fresh-process verify-only =="
for name in gnu-memory musl-memory musl-file; do
  run_case "$name.verify" "$GNU_BIN" --verify-only --db "$RUN_DIR/$name.sqlite"
done

# ---------------------------------------------------------------------------
# Summary + strict matrix assertions.
# ---------------------------------------------------------------------------
echo "== results =="
python3 - "$RUN_DIR" "$BASE_DIR" "$REFS" "$TARGETS" "$FILES" "$SYMBOLS" "$COVERAGE" "$EXPECTED_SQLITE_VERSION" <<'PY'
import json
import os
import sys

run_dir, base_dir = sys.argv[1], sys.argv[2]
refs, targets, files, symbols = (int(x) for x in sys.argv[3:7])
coverage = sys.argv[7]
expected_sqlite_version = sys.argv[8]

def load(name):
    path = os.path.join(run_dir, name + ".json")
    with open(path, "r", encoding="utf-8") as handle:
        return json.load(handle)

def rc(name):
    path = os.path.join(run_dir, name + ".rc")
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
        "mode": data.get("mode"),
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
        "spec_digest": (data.get("spec_digest_blake3") or "")[:16],
    }

names = ["control-gnu", "control-musl", "prepared", "gnu-memory", "musl-memory", "musl-file"]
docs = {name: load(name) for name in names}
verifies = {name + ".verify": load(name + ".verify") for name in ["gnu-memory", "musl-memory", "musl-file"]}

for name in names:
    print(json.dumps(row(name, docs[name]), ensure_ascii=False, sort_keys=True))
for name, data in verifies.items():
    print(json.dumps({
        "case": name,
        "rc": rc(name),
        "env": data.get("target_env"),
        "mode": data.get("mode"),
        "status": data.get("status"),
        "postings": data.get("post_close_posting_rows"),
        "meta_markers": data.get("post_close_meta_markers_present"),
        "fixture_digest": (data.get("spec_digest_blake3") or "")[:16],
        "content_digest": (data.get("fixture_content_digest_blake3") or "")[:16],
    }, ensure_ascii=False, sort_keys=True))

for name in names:
    assert rc(name) == "0", f"{name} probe process failed with exit code {rc(name)}"
for name in verifies:
    assert rc(name) == "0", f"{name} probe process failed with exit code {rc(name)}"

control_counts = {
    "files": 20,
    "symbols": 8,
    "refs": 1000,
    "ref_targets": 1000,
    "document_coverage": 0,
}
main_counts = {
    "files": files,
    "symbols": symbols,
    "refs": refs,
    "ref_targets": targets,
    "document_coverage": files if coverage == "mixed" else 0,
}
required_compile_options = {
    "SYSTEM_MALLOC",
    "TEMP_STORE=1",
    "MALLOC_SOFT_LIMIT=1024",
    "DEFAULT_CACHE_SIZE=-2000",
    "DEFAULT_PAGE_SIZE=4096",
    "THREADSAFE=1",
}

base_options = docs["prepared"].get("compile_options")
assert isinstance(base_options, list) and base_options, "prepared compile_options missing"
assert required_compile_options.issubset(set(base_options)), "required compile options missing"
schema_digest = docs["prepared"].get("schema_digest_blake3")
sql_digest = docs["prepared"].get("sql_digest_blake3")
assert schema_digest and sql_digest

expected_matrix = {
    "control-gnu": ("gnu", "full", 2, control_counts),
    "control-musl": ("musl", "full", 2, control_counts),
    "prepared": ("musl", "prepare", 2, main_counts),
    "gnu-memory": ("gnu", "rebuild-only", 2, main_counts),
    "musl-memory": ("musl", "rebuild-only", 2, main_counts),
    "musl-file": ("musl", "rebuild-only", 1, main_counts),
}
for name, (expected_env, expected_mode, expected_temp, expected_counts) in expected_matrix.items():
    data = docs[name]
    assert data.get("schema_version") == 3, (name, data.get("schema_version"))
    assert data.get("fixture_version") == "3", (name, data.get("fixture_version"))
    assert data.get("target_env") == expected_env, (name, "wrong target_env", data.get("target_env"))
    assert data.get("mode") == expected_mode, (name, "wrong mode", data.get("mode"))
    assert data.get("sqlite_version") == expected_sqlite_version, (
        name, "wrong sqlite_version", data.get("sqlite_version"),
    )
    assert data.get("compile_options") == base_options, (name, "compile_options mismatch")
    assert data.get("pragmas", {}).get("temp_store") == expected_temp, (
        name, "wrong actual temp_store", data.get("pragmas"),
    )
    assert data.get("schema_digest_blake3") == schema_digest, (name, "schema digest mismatch")
    assert data.get("sql_digest_blake3") == sql_digest, (name, "sql digest mismatch")
    assert data.get("fixture_row_counts") == expected_counts, (
        name, "fixture_row_counts mismatch", data.get("fixture_row_counts"),
    )
    assert data.get("spec_digest_blake3"), (name, "missing spec digest")
    assert data.get("fixture_content_digest_blake3"), (name, "missing content digest")

for name, data in verifies.items():
    assert data.get("schema_version") == 3, (name, "schema_version")
    assert data.get("fixture_version") == "3", (name, "fixture_version")
    assert data.get("mode") == "verify", (name, "mode")
    assert data.get("target_env") == "gnu", (name, "target_env")
    assert data.get("sqlite_version") == expected_sqlite_version, (name, "sqlite_version")
    assert data.get("compile_options") == base_options, (name, "compile_options")
    assert data.get("schema_digest_blake3") == schema_digest, (name, "schema digest")
    assert data.get("sql_digest_blake3") == sql_digest, (name, "sql digest")
    assert data.get("status") == "ok", (name, "status")
    assert data.get("post_close_open_ok") is True, (name, "post_close_open_ok")
    assert data.get("fixture_row_counts") == main_counts, (name, "row counts")
    assert data.get("spec_digest_blake3") == docs["prepared"]["spec_digest_blake3"], (name, "spec digest")
    assert data.get("fixture_content_digest_blake3") == docs["prepared"]["fixture_content_digest_blake3"], (
        name, "content digest",
    )

control_gnu, control_musl = docs["control-gnu"], docs["control-musl"]
for name, data in [("control-gnu", control_gnu), ("control-musl", control_musl)]:
    assert data["status"] == "ok", f"{name}: {data['status']}"
    assert data["posting_rows"] == {"ref_occurrence_keys": 1000, "ref_origin_occurrence_keys": 1000}
assert control_gnu["spec_digest_blake3"] == control_musl["spec_digest_blake3"]
assert control_gnu["fixture_content_digest_blake3"] == control_musl["fixture_content_digest_blake3"]

prepared = docs["prepared"]
assert prepared["status"] == "prepared"
assert prepared["mode"] == "prepare"
assert prepared["posting_rows"] == {"ref_occurrence_keys": 0, "ref_origin_occurrence_keys": 0}

gnu, musl, musl_file = docs["gnu-memory"], docs["musl-memory"], docs["musl-file"]
for name, data in [("gnu-memory", gnu), ("musl-memory", musl), ("musl-file", musl_file)]:
    assert data["spec_digest_blake3"] == prepared["spec_digest_blake3"], f"{name} spec digest mismatch"
    assert data["fixture_content_digest_blake3"] == prepared["fixture_content_digest_blake3"], (
        f"{name} content digest mismatch",
    )
assert gnu["status"] == "ok", f"gnu memory control failed: {gnu['status']}"
assert musl_file["status"] == "ok", f"musl temp_store=FILE failed: {musl_file['status']}"
assert gnu["posting_rows"] == musl_file["posting_rows"]
assert gnu["posting_rows"]["ref_occurrence_keys"] > 0
assert gnu["posting_rows"]["ref_origin_occurrence_keys"] > 0
for name, data in [("gnu-memory", gnu), ("musl-file", musl_file)]:
    verify = verifies[name + ".verify"]
    assert verify["post_close_posting_rows"] == data["posting_rows"], f"{name} durable posting mismatch"
    assert verify["post_close_meta_markers_present"] == {
        "ref_occurrence_keys": 1,
        "ref_origin_occurrence_keys": 1,
    }, f"{name} durable meta marker mismatch"

if musl["status"] == "ok":
    assert musl["posting_rows"] == gnu["posting_rows"], "musl postings differ from gnu oracle"
    verify_musl = verifies["musl-memory.verify"]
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
    verify = verifies["musl-memory.verify"]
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

print("scratch_base=" + base_dir)
print("run_dir=" + run_dir)
PY
