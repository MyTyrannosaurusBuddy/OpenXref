# Dual compile-configuration scip-clang fixture (#39)

Fixed, buildable C++20 fixture with two independent real compile
configurations over the same source bytes:

- `USE_ALPHA`: declares/defines `choose(int)`.
- `USE_BETA`: declares/defines `choose(long)`.
- The same source call site `src/entry.cpp:3:22` (`choose(1)`) resolves to
  `choose(int)` under alpha and `choose(long)` under beta via normal C++
  overload/preprocessor semantics.

Committed real producer artifacts (not synthetic protobuf):

| file | bytes | sha256 |
|---|---:|---|
| `index-alpha.scip` | 1214 | `93ab86a6e0f61922802d49b8827984630a93d7ff11ed1a0fe2a2c8ac015cee8a` |
| `index-alpha.scip.source.json` | 595 | `38e7823bbd7b9b959b375196679ec69319e79d61a9c3d9cd76b4b9042d1ffd5b` |
| `index-beta.scip` | 1212 | `444b0961e60363ad7f017df5cfb91aca759933eb7de3fe896dcb97035892c6a5` |
| `index-beta.scip.source.json` | 593 | `d81e0a054b1bada4d3bf15b0b18c535fcf5ff707bdcfad93114e9506a8900492` |

Compile database SHA-256 (also recorded in each `build_inputs`):

- `compile_commands.alpha.json`: `31a70790478a1faf75b68197ee384adbe00d0a8a440835fd2153088adbf1bda8`
- `compile_commands.beta.json`: `c035605c923a6d7d166bf221f58d8358b4f549275278b70c447af0ec441ae616`

Source BLAKE3 (identical in both source manifests):

- `include/dual.hpp`: `85c96b7295e53668b4fb32b250a75c6b00927d7709eac11bc684260b93f5c37b`
- `src/entry.cpp`: `4836a34c777a009a64d04f5e0d85047cff8ca472ebd3bbc0739ae7af35cca6f9`
- `src/impl.cpp`: `fc5d178dbd68e4b4e28a68e8c123942eee390f454eb7fa6cd2d7266adb6fb9aa`

## Reproduce

Requirements: `clang++` with C++20 (`Ubuntu clang version 18.1.3` used),
`scip-clang 0.4.3` (LLVM commit `2078da43e25a4623cab2d0d60decddf709aaea28`),
Python 3 with `blake3`.

The committed artifacts were generated with this exact stage path; another
stage path produces equivalent semantics but different path-dependent metadata
and therefore different artifact hashes:

```bash
export SCIP_CLANG=/redacted/scip-clang
export SCIP_CLANG_VERSION=0.4.3
export SOURCE_REVISION=fixture-cpp-dual-20261218
bash tools/scip-fixture-cpp-dual/stage-and-run.sh /redacted/scip-cpp-dual-stage
```

`stage-and-run.sh` copies only fixture sources/scripts to the absent stage
directory, compiles all TUs in both configurations with `clang++`, writes two
real `compile_commands.{alpha,beta}.json`, runs `scip-clang` twice, and writes
the two BLAKE3 source manifests with `build_inputs` recording producer/compiler
versions, compile database hashes and flags.

Strict import into one shared base index:

```bash
xref index /redacted/scip-cpp-dual-stage -o /tmp/scip-cpp-dual-index
xref import-scip /redacted/scip-cpp-dual-stage/index-alpha.scip \
  -i /tmp/scip-cpp-dual-index \
  --origin "scip-clang@0.4.3+clang18.1.3+USE_ALPHA" --trusted-indexer --strict
xref import-scip /redacted/scip-cpp-dual-stage/index-beta.scip \
  -i /tmp/scip-cpp-dual-index \
  --origin "scip-clang@0.4.3+clang18.1.3+USE_BETA" --trusted-indexer --strict
```

Expected imports: `documents: 3 (covered 3, skipped 0)`, `matched 3,
mismatched 0, unverified 0`, `external: 0` for each origin.

## Golden truth (1-based source lines)

Probe `src/entry.cpp:3:22` (`choose` in `int entry() { return choose(1); }`):

| origin | point target | symbol identity | definition location | refs |
|---|---|---|---|---|
| `...USE_ALPHA` | `choose`, method, exact | `cxx . . $ choose(7864480464b09eea).` | `src/impl.cpp:4:5` | `include/dual.hpp:4:5`, `src/entry.cpp:3:22` |
| `...USE_BETA` | `choose`, method, exact | `cxx . . $ choose(a9e4e82268fd7bfa).` | `src/impl.cpp:6:5` | `include/dual.hpp:6:5`, `src/entry.cpp:3:22` |

scip-clang records the header declaration occurrence with reference role (not
a definition location) and the out-of-line definition as the definition
symbol location; both origin-filtered refs point at the exact same call site
while the header declaration line and target identity differ.

## Replacement / retained snapshot contract

`crates/xref-index/tests/scip_dual_config.rs` stages the source files, rewrites
only the SCIP metadata `project_root` to a temp stage path for cross-platform
testing, strict-imports the committed alpha/beta artifacts under two origins,
and verifies the golden point/refs above. It then re-imports the real beta
artifact under the alpha origin: A resolves to `src/impl.cpp:6:5`, stale alpha
locations/refs are removed, B's identity/refs stay unchanged, and the retained
A+B generation is byte-identical and still resolves A→line 4/B→line 6.

Limits: fixed producer/compiler and two TUs only; preprocessor flags determine
overload resolution, so this is not a claim about AOSP/Soong, arbitrary build
systems, cross-TU ODR/One-Definition violations, relationships/graph API, or
runtime dynamic dispatch. The test rewrites only path metadata in memory; it
does not synthesize SCIP data.
