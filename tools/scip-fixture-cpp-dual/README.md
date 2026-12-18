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
| `index-alpha.scip` | 1214 | `bdd06245c745a5d4b39eb71f5644a91f3fddc08bce5f49a4d3317477e240f2d7` |
| `index-alpha.scip.source.json` | 595 | `bb11d584a8e5352ba8a33543a81f264c1d56301291f1bdf5a39da8a8068956fa` |
| `index-beta.scip` | 1212 | `ff7e9db76e8e8074d1d87a325a1672c40c6c234eed9286abc4df27b6cfa785a4` |
| `index-beta.scip.source.json` | 593 | `94de8a8ca03d97d559f09951f57b853dd4a8f7b862de0a8b0c464a18605184fb` |

Compile database SHA-256 (also recorded in each `build_inputs`):

- `compile_commands.alpha.json`: `667eb5cf1be716cfb6aa0c6ef00dcf1f5ea7313c19c55a7262175e86036ccdae`
- `compile_commands.beta.json`: `e23fd513d4d6912e0344a750dcc3fae6d097a90fe51825a77d535fae70fb7a67`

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
export SCIP_CLANG=/home/wxj/scip-clang
export SCIP_CLANG_VERSION=0.4.3
export SOURCE_REVISION=fixture-cpp-dual-20261218
bash tools/scip-fixture-cpp-dual/stage-and-run.sh /home/wxj/scip-cpp-dual-stage
```

`stage-and-run.sh` copies only fixture sources/scripts to the absent stage
directory, compiles all TUs in both configurations with `clang++`, writes two
real `compile_commands.{alpha,beta}.json`, runs `scip-clang` twice, and writes
the two BLAKE3 source manifests with `build_inputs` recording producer/compiler
versions, compile database hashes and flags.

Strict import into one shared base index:

```bash
xref index /home/wxj/scip-cpp-dual-stage -o /tmp/scip-cpp-dual-index
xref import-scip /home/wxj/scip-cpp-dual-stage/index-alpha.scip \
  -i /tmp/scip-cpp-dual-index \
  --origin "scip-clang@0.4.3+clang18.1.3+USE_ALPHA" --trusted-indexer --strict
xref import-scip /home/wxj/scip-cpp-dual-stage/index-beta.scip \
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
