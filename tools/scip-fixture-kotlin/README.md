# Real scip-java Kotlin fixture

Minimal two-file Kotlin fixture for a real `scip-java` 0.14.2 producer using
its bundled `scip-kotlin-analysis` standalone indexer (`KotlinAnalysisIndexer`)
plus `scip-java aggregate`. It covers cross-file definitions/references,
top-level function overloads and a class method.

## Producer and fixed inputs

- `scip-java 0.14.2` release fat jar, sha256
  `4b587aef590add1c36d12c0df916c03475eec126b4023b7aac84bec8b4887891`
  (contains bundled `scip-kotlin-analysis` / `scip-kotlin-bindings 0.10.0` and
  `scip-kotlin-analysis` main class
  `org.scip_code.scip_java.kotlin_analysis.MainKt`; aggregate sets
  `metadata.project_root` from cwd).
- Temurin JDK `21.0.13.1+2` Linux x64 (`JAVA=/path/to/jdk/bin/java`,
  `JDK_HOME=/path/to/jdk`).
- Standalone invocation directly on `src/**/*.kt` (no Gradle/Maven):
  `--sourceroot <fixture-root> --targetroot <fixture-root>/targetroot
  --jdk-home <jdk> --classpath <scip-java-fat.jar> <fixture-root>/src`, then
  `scip-java aggregate --targetroot <fixture-root>/targetroot --output index.scip`
  from `<fixture-root>`.
- Source files:
  - `src/demo/MathUtil.kt`: `package demo`, `add(Int,Int)`,
    `add(Int,Int,Int)` overloads, `class Calculator { fun scale(...) }`.
  - `src/demo/Main.kt`: constructs `Calculator()` and calls both `add`
    overloads and `calculator.scale`.
- Source manifest revision label: `fixture-kotlin-20261216` (audit value only;
  document BLAKE3 hashes cover exact bytes; `build_inputs` records the fat jar
  SHA-256 and JDK version).

Committed artifacts (generated at stage `/tmp/scip-kotlin-stage` so the SCIP
`project_root` matches the verification stage):

| Artifact | Bytes | SHA-256 |
|---|---:|---|
| `index.scip` | 4347 | `f1e40decd618116ccd3c88396e352e877826d40938e790e79743d01a3b1820cb` |
| `index.scip.source.json` | 647 | `0d947cd4e19e7f994cec8dd222a832394cabdf5def431d16e02fe41f7bff811a` |

## Reproduce producer

```bash
export SCIP_JAVA_JAR="$PWD/scip-java-0.14.2-fat.jar"
export JAVA=/path/to/jdk/bin/java
export JDK_HOME=/path/to/jdk
export SOURCE_REVISION=fixture-kotlin-20261216
bash tools/scip-fixture-kotlin/stage-and-run.sh /tmp/scip-kotlin-stage
```

Then build an L1 snapshot and import strictly:

```bash
xref index /tmp/scip-kotlin-stage -o /tmp/scip-kotlin-index
xref import-scip /tmp/scip-kotlin-stage/index.scip \
  -i /tmp/scip-kotlin-index \
  --origin "scip-java@0.14.2+jdk21.0.13-kotlin" --trusted-indexer --strict
```

Expected import output:

```text
documents:  2 (covered 2, skipped 0)
source:     fixture-kotlin-20261216 (manifest default, matched 2, mismatched 0, unverified 0)
external:   0
```

## Golden truth (1-based CLI line/column)

| Probe | Expected |
|---|---|
| `src/demo/Main.kt:5:12` (`add(1, 2)`) | `method add` at `src/demo/MathUtil.kt:3:5` |
| `src/demo/Main.kt:5:24` (`add(3, 4, 5)`) | `method add` at `src/demo/MathUtil.kt:5:5` |
| `src/demo/Main.kt:5:50` (`calculator.scale`) | `method scale` at `src/demo/MathUtil.kt:8:9` |
| `src/demo/MathUtil.kt:8:9` | `method scale` definition at `src/demo/MathUtil.kt:8:9` |

## Stale source negative

Append to `src/demo/Main.kt` after staging, rebuild the L1 snapshot, record
`CURRENT`, then run strict import with the original `index.scip`. It must fail
with `source manifest fingerprint mismatch for src/demo/Main.kt` and leave
`CURRENT` unchanged.

## Verify committed bytes without producer jars

```bash
XREF_BIN=$PWD/target/release/xref bash tools/scip-fixture-kotlin/verify-committed.sh
XREF_BIN=$PWD/target/release/xref bash tools/scip-fixture-kotlin/test-verify-cleanup.sh
```

`verify-committed.sh` checks both committed artifact hashes, stages sources at
`/tmp/scip-kotlin-stage` exclusively, runs strict import, golden probes and the
stale negative, and cleans its stage/work on exit. `test-verify-cleanup.sh`
injects an exit 42 on the first `xref index`, verifies cleanup, then reruns.
