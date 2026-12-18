# Generated-header scip-clang fixture (#61, parent #39)

Fixed, buildable C++20 fixture with a deterministic generated header and two
real `scip-clang` producer runs. The committed `.scip` artifacts are real
producer output, not hand-built protobuf; only their metadata `project_root`
is rewritten in memory by the cross-platform Rust test.

## Fixture shape

- `inputs/v1.json` (`version=1`, `magic=101`) and `inputs/v2.json`
  (`version=2`, `magic=202`) are the only generator inputs.
- `gen_header.py` renders a stable header from JSON using a fixed template,
  UTF-8 and LF newlines. It has no timestamps, randomness or environment
  inputs. Two separate runs on the same input produce byte-identical output.
- `generated/v1/include/generated_config.h` and
  `generated/v2/include/generated_config.h` are the committed generator
  snapshots. `run.sh` regenerates `include/generated_config.h` in the stage,
  requires it to equal the committed snapshot, compiles it, and runs the real
  producer.
- `src/main.cpp` is the single translation unit:

  ```cpp
  #include "generated_config.h"

  int use_generated() {
    return generated_value() + GENERATED_VERSION;
  }
  ```

- The generated headers differ in content and in definition line:

  | variant | bytes | generated_value definition | `GENERATED_VERSION` macro | value |
  |---|---:|---|---|---:|
  | v1 | 187 | `include/generated_config.h:5:12` | `include/generated_config.h:4:9` | 101 |
  | v2 | 215 | `include/generated_config.h:6:12` | `include/generated_config.h:5:9` | 202 |

## Fixed tools and commands

Committed artifacts were produced on WSL2 Ubuntu (`Linux 6.18.58.1-microsoft-standard-WSL2`)
with:

- `scip-clang 0.4.3` (LLVM/Clang commit
  `2078da43e25a4623cab2d0d60decddf709aaea28`), binary SHA-256
  `53921e32f4ac7f9aa2f333769fb8b3f694a1a4f7228a4ff0f92c4ce9019b55a2`
- `Ubuntu clang version 18.1.3 (1ubuntu1)`
- Python 3.12 with the `blake3` package for the BLAKE3 source manifests

Exact staging path used for the committed artifacts:

```bash
export SCIP_CLANG=/home/wxj/scip-clang
export SCIP_CLANG_VERSION=0.4.3
export SOURCE_REVISION=fixture-cpp-generated-20261218
bash tools/scip-fixture-generated/stage-and-run.sh /home/wxj/scip-generated-stage2
```

The stage path is recorded in `compile_commands.{v1,v2}.json` and in SCIP
`metadata.project_root`. Re-running with that exact path reproduces the
hashes below; another stage path produces equivalent semantics but different
path-dependent compile-database/SCIP bytes and therefore different artifact
hashes.

Deterministic generator check (does not need `scip-clang` or `blake3`):

```bash
python3 tools/scip-fixture-generated/verify-committed.py
```

The script runs `gen_header.py` twice for each input, requires both outputs to
match the committed header snapshot byte-for-byte, verifies v1/v2 differ, and
checks every committed SHA-256 below. The source manifest `build_inputs`
records `scip-clang`/`clang` versions, the generator/input/header/compile-db
SHA-256 values, the exact generator command and flags:

```text
python3 gen_header.py --input inputs/v1.json --output include/generated_config.h
python3 gen_header.py --input inputs/v2.json --output include/generated_config.h
flags -std=c++20 -Iinclude
```

## Committed hashes

| file | bytes | sha256 |
|---|---:|---|
| `gen_header.py` | 1668 | `4e897337ace8a05138e905c65c2e39ff146a3d9adf0d01e4ce92cd48e15658a3` |
| `inputs/v1.json` | 35 | `a6928f0151755d76d725f46c2876fcca36e0d8f728d4bfa0d5c5cc3201ab04ea` |
| `inputs/v2.json` | 35 | `097dcad50afed21cb04f7374766e2d9517acf3ec65a0e27d58f8811b5920c123` |
| `src/main.cpp` | 103 | `1fd787ffa96b5035c40c3e19d1d508168a6cd04b37172bfd1e080e07c4d51ffd` |
| `generated/v1/include/generated_config.h` | 187 | `5fa338f082c6422b3bd216fff9d2e05a96ad58d8530ca68b21bcfe6174c70562` |
| `generated/v2/include/generated_config.h` | 215 | `d12279b73984cd0121f9202480457e64015fb784728da57af9630cfec5242bb1` |
| `compile_commands.v1.json` | 368 | `ee2acb04c91afbaed4482370f57cd4eba4b429e65a3bb98dcb1f236959436bcf` |
| `compile_commands.v2.json` | 368 | `7da05535a80a8c22dce187a210ebeab060df17d6c7f67b67d1517ddc3d8ad9ac` |
| `index-v1.scip` | 1104 | `1ef559d00e9fd10906962053ae472c2f11961f890a9cf6ced6ebf9a4cdcbdaa3` |
| `index-v1.scip.source.json` | 817 | `b4b522ef3c6fa1ed52acb4e14cf1fb997f344ab2f6e75972978835d83d21822b` |
| `index-v2.scip` | 1104 | `4ee1ac4db743c64e91f93adbe1ebb8733654578299ebba1d27df9e2af79e4e5c` |
| `index-v2.scip.source.json` | 817 | `8e988705a32a52e2cf3761b69689379dd568183ed32fb898bb887f70ef3f1235` |

Manifest BLAKE3 document hashes:

- `include/generated_config.h`: v1 `73940fbe490fd3b40d39b4324bff39aadc67f6071357492a45d246b9f41c2600`,
  v2 `e30434f4fd08e7c8a4623406440e8b7a947dbc1040673aa6f607eff389a4462d`
- `src/main.cpp` (same in both): `4f4dc9b9368a953f53c9f7a588e8932544901d7db28b268e1df8da066a96b2cf`

## Golden truth (1-based source locations)

The single call site `src/main.cpp:4:10` (`generated_value`) and macro use
`src/main.cpp:4:30` (`GENERATED_VERSION`) resolve through the real
`scip-clang` artifact:

| variant | probe | target | definition | refs |
|---|---|---|---|---|
| v1 | `src/main.cpp:4:10` | `generated_value`, method, SCIP, exact | `include/generated_config.h:5:12` | `src/main.cpp:4:10` |
| v1 | `src/main.cpp:4:30` | macro, SCIP, exact | `include/generated_config.h:4:9` | `src/main.cpp:4:30` |
| v2 | `src/main.cpp:4:10` | `generated_value`, method, SCIP, exact | `include/generated_config.h:6:12` | `src/main.cpp:4:10` |
| v2 | `src/main.cpp:4:30` | macro, SCIP, exact | `include/generated_config.h:5:9` | `src/main.cpp:4:30` |

scip-clang encodes the macro's source location in its raw symbol
(``cxx . . $ `include/generated_config.h:5:9`!`` for v2), so the macro target
also proves which generated header line the artifact was produced from.
Strict import into a matching snapshot reports `documents: 2 (covered 2,
skipped 0)`, `matched 2, mismatched 0, unverified 0`, `external: 0`,
`exact_documents: 2`.

## Stale import / degradation / recovery / pinned generation

`crates/xref-index/tests/scip_generated_header.rs` stages only
`include/generated_config.h` and `src/main.cpp` (normalizing CRLF to LF),
rewrites only SCIP metadata `project_root` for the temp stage, and verifies:

1. strict import of the v1 artifact over the v1 snapshot succeeds (2/2 exact)
   and the origin-filtered point/refs match the v1 golden table;
2. switching the generated header to v2 + rebuilding L1 invalidates the old
   origin coverage; strict import of the still-v1 artifact fails with
   `source manifest fingerprint mismatch for include/generated_config.h...`,
   `CURRENT` and the generation set stay unchanged, and the old v1 imported
   generation's SQLite bytes stay unchanged;
3. non-strict import of the stale v1 artifact is explicitly degraded:
   `matched 1` (unchanged `src/main.cpp`), `mismatched 1` (changed generated
   header), `covered 1`, `exact_documents 1`, and no `document_coverage` or
   SCIP `symbol_locations` for the changed header;
4. strict import of the real v2 artifact over the v2 snapshot restores
   `covered 2 / matched 2 / exact_documents 2` and the v2 golden point/refs
   (definition at line 6, macro at line 5);
5. the retained v1 imported generation (selected by its pinned generation
   id, not `CURRENT`) is still readable through `Searcher::open_generation`:
   its SQLite hash is unchanged, `read_file("include/generated_config.h")`
   returns the v1 bytes even though the live stage now holds v2, and its
   SCIP point/refs still hit line 5 / line 4.

The test does not fabricate SCIP facts or symbols; only the path metadata is
rewritten for portability. The committed hashes above are for the unpatched
producer artifacts.

## Limits

- One fixed C++20 translation unit, one generated header and one compiler
  path (`scip-clang 0.4.3` + `clang++ 18.1.3` on Linux/WSL2). The real
  producer was not run on Windows or macOS; those platforms only replay the
  committed artifacts in the Rust test.
- Reproduction of the exact artifact hashes requires the recorded stage path;
  other paths keep the semantics/golden line evidence but not byte equality.
- The generator is a small deterministic fixture script, not a claim about
  arbitrary generators/codegen systems or AOSP/Soong.
- Not covered: multi-TU/header include graphs, templates/generics, external
  symbols, relationships/graph API, multiple architectures/compile contexts,
  or runtime dynamic dispatch.
