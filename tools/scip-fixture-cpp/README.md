# Real scip-clang C++ fixture

This is a fixed, buildable C++20 project used to validate a real
`scip-clang` producer and the generic SCIP importer. It deliberately covers:

- one shared header and three translation units;
- two `demo::add` overloads;
- `demo::Calculator::add`, a class method declared in the header and defined
  out of line;
- `DEMO_SCALE`, a function-like macro used in two TUs;
- `ENABLE_EXTRA`, a conditional declaration/definition/reference: `math_ops.cpp`
  and `extra.cpp` compile with `-DENABLE_EXTRA`, `main.cpp` does not.

## Reproduce

Requirements: `clang++` with C++20, `scip-clang` 0.4.3, Python 3, and the
`blake3` Python package for the source manifest.

```bash
export SCIP_CLANG=/path/to/scip-clang
export SCIP_CLANG_VERSION=0.4.3
export SOURCE_REVISION=fixture-cpp-20261215
bash tools/scip-fixture-cpp/stage-and-run.sh /home/me/scip-cpp-stage
```

`stage-and-run.sh` refuses to reuse a directory, copies only fixture sources and
scripts outside the OpenXref checkout, compiles with `clang++`, writes a real
`compile_commands.json`, runs `scip-clang`, and writes
`index.scip.source.json`. Staging is intentional: the SCIP `project_root` must
be the fixture root, not the OpenXref repo.

Then build an L1 snapshot and import strictly:

```bash
xref index /home/me/scip-cpp-stage -o /home/me/scip-cpp-index
xref import-scip /home/me/scip-cpp-stage/index.scip \
  -i /home/me/scip-cpp-index \
  --origin "scip-clang@0.4.3+clang18.1.3" --trusted-indexer --strict
```

Expected import output:

```text
documents:  4 (covered 4, skipped 0)
source:     fixture-cpp-20261215 (manifest default, matched 4, mismatched 0, unverified 0)
external:   0
```

## Golden truth

Source positions are 1-based in the `xref` CLI output:

| Probe | Expected target |
|---|---|
| `src/main.cpp:4` `demo::add(1, 2)` | `src/math_ops.cpp:5` (`int add(int,int)`) |
| `src/main.cpp:5` `demo::add(1,2,3)` | `src/math_ops.cpp:7` (3-arg overload) |
| `src/main.cpp:7` `calculator.add` | `src/math_ops.cpp:9` (`Calculator::add`) |
| `include/math_ops.hpp:7` | definition `src/math_ops.cpp:5`, refs in header/main |
| `include/math_ops.hpp:8` | definition `src/math_ops.cpp:7`, refs in header/main |
| `src/extra.cpp:3` `extra_bonus` | `src/math_ops.cpp:12`, refs in header/extra under `ENABLE_EXTRA` |

The macro `DEMO_SCALE` is indexed as a macro symbol defined at
`include/math_ops.hpp:3`, with real references in `src/main.cpp` and
`src/math_ops.cpp`.

## Stale input check

Build an L1 snapshot after modifying `include/math_ops.hpp`, then import the
SCIP index and manifest produced from the original bytes with `--strict`.
The importer must fail with:

```text
source manifest fingerprint mismatch for include/math_ops.hpp:
the SCIP index was built from different bytes
```

and `CURRENT` must not change.
