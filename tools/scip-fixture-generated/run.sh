#!/usr/bin/env bash
# Generate deterministic headers for v1/v2 and run real scip-clang twice.
set -euo pipefail

root="$(cd "$(dirname "$0")" && pwd)"
scip_clang="${SCIP_CLANG:-scip-clang}"
scip_version="${SCIP_CLANG_VERSION:-$("$scip_clang" --version | head -1 | awk '{print $2}')}"
cxx="${CXX:-clang++}"
clang_version="$("$cxx" --version | head -1)"
revision="${SOURCE_REVISION:-fixture-cpp-generated-20261218}"

for variant in v1 v2; do
  python3 "$root/gen_header.py" \
    --input "$root/inputs/$variant.json" \
    --output "$root/include/generated_config.h"
  cmp "$root/include/generated_config.h" \
    "$root/generated/$variant/include/generated_config.h"
  bash "$root/build.sh" "$variant"
  compdb="$root/compile_commands.$variant.json"
  out="$root/index-$variant.scip"
  "$scip_clang" \
    --compdb-path "$compdb" \
    --index-output-path "$out" \
    --no-progress-report
  compdb_hash="$(python3 - "$compdb" <<'PY'
import hashlib
import sys
from pathlib import Path
print(hashlib.sha256(Path(sys.argv[1]).read_bytes()).hexdigest())
PY
)"
  input_hash="$(python3 - "$root/inputs/$variant.json" <<'PY'
import hashlib
import sys
from pathlib import Path
print(hashlib.sha256(Path(sys.argv[1]).read_bytes()).hexdigest())
PY
)"
  generator_hash="$(python3 - "$root/gen_header.py" <<'PY'
import hashlib
import sys
from pathlib import Path
print(hashlib.sha256(Path(sys.argv[1]).read_bytes()).hexdigest())
PY
)"
  header_hash="$(python3 - "$root/include/generated_config.h" <<'PY'
import hashlib
import sys
from pathlib import Path
print(hashlib.sha256(Path(sys.argv[1]).read_bytes()).hexdigest())
PY
)"
  build_inputs="scip-clang ${scip_version}; clang ${clang_version#Ubuntu clang version }; gen_header.py sha256 ${generator_hash}; inputs/$variant.json sha256 ${input_hash}; header sha256 ${header_hash}; compdb.$variant sha256 ${compdb_hash}; cmd python3 gen_header.py --input inputs/$variant.json --output include/generated_config.h; flags -std=c++20 -Iinclude"
  python3 "$root/gen-source-manifest.py" "$root" \
    --output "$root/index-$variant.scip.source.json" \
    --revision "$revision" \
    --build-inputs "$build_inputs"
done

python3 - "$root" <<'PY'
import hashlib
import sys
from pathlib import Path
root = Path(sys.argv[1])
for name in (
    "compile_commands.v1.json",
    "compile_commands.v2.json",
    "index-v1.scip",
    "index-v1.scip.source.json",
    "index-v2.scip",
    "index-v2.scip.source.json",
):
    path = root / name
    print(f"{name}: {path.stat().st_size} bytes sha256={hashlib.sha256(path.read_bytes()).hexdigest()}")
PY
