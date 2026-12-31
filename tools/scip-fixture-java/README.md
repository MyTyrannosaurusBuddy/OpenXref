# Real scip-java Java fixture

Fixed eight-document Java fixture used to validate a real `scip-java` producer
(`scip-javac` compiler plugin + `scip-java aggregate`) against the generic SCIP
importer and raw relationship evidence. It covers:

- package/class declarations and cross-file calls;
- `MathUtil.add(int,int)` and `MathUtil.add(int,int,int)` overload separation;
- `Animal.sound()` declaration and `Dog.sound()` override definition;
- `Speaker` interface, `Cat implements Speaker` and `Cat.speak()` override;
- unrelated same-simple-name `other.Animal` with `sound()` (negative control);
- generic class `Box<T>` with constructor and `T get()`.

## Fetch producer artifacts (versions used)

```bash
curl -Lo scip-java-v0.14.2 \
  https://github.com/scip-code/scip-java/releases/download/v0.14.2/scip-java-v0.14.2
python3 - <<'PY'
from pathlib import Path
data = Path("scip-java-v0.14.2").read_bytes()
Path("scip-java-0.14.2-fat.jar").write_bytes(data[data.find(b"PK\x03\x04"):])
PY
curl -Lo scip-javac-0.14.2.jar \
  https://repo1.maven.org/maven2/org/scip-code/scip-javac/0.14.2/scip-javac-0.14.2.jar
curl -Lo scip-shared-0.14.2.jar \
  https://repo1.maven.org/maven2/org/scip-code/scip-shared/0.14.2/scip-shared-0.14.2.jar
```

Producer versions: `scip-java 0.14.2`, `scip-javac 0.14.2`,
`scip-shared 0.14.2`, `scip-java-bindings` bundled in the 0.14.2 release,
Temurin JDK 21.0.13.1 (Linux x64), Python 3 with `blake3`.

## Reproduce

```bash
export SCIP_JAVA_JAR="$PWD/scip-java-0.14.2-fat.jar"
export SCIP_JAVAC_JAR="$PWD/scip-javac-0.14.2.jar"
export SCIP_SHARED_JAR="$PWD/scip-shared-0.14.2.jar"
export SOURCE_REVISION=fixture-java-20261217
bash tools/scip-fixture-java/stage-and-run.sh /tmp/scip-java-stage
```

Then build an L1 snapshot and import strictly:

```bash
xref index /tmp/scip-java-stage -o /tmp/scip-java-index
xref import-scip /tmp/scip-java-stage/index.scip \
  -i /tmp/scip-java-index \
  --origin "scip-java@0.14.2+jdk21.0.13" --trusted-indexer --strict
```

Expected import output:

```text
documents:  8 (covered 8, skipped 0)
source:     fixture-java-20261217 (manifest default, matched 8, mismatched 0, unverified 0)
external:   0
```

## Raw relationship evidence

The committed `index.scip` is real `scip-java 0.14.2` output. Its
`SymbolInformation.relationships` entries are inspected by
`crates/xref-scip/tests/scip_fixture_java.rs` (asserting endpoints, flags,
typed evidence and exact source positions) and decoded by
`xref_scip::document_facts`:

| Source symbol (package-qualified) | Target symbol | Flags | Typed evidence |
|---|---|---|---|
| `demo/Cat#` | `demo/Speaker#` | `is_implementation=true` | `implementation` |
| `demo/Cat#speak().` | `demo/Speaker#speak().` | `is_implementation=true, is_reference=true` | `implementation`, `reference` |
| `demo/Speaker#speak().` | `demo/Cat#speak().` | `is_implementation=true, is_reference=true` | `implementation`, `reference` |
| `demo/Dog#` | `demo/Animal#` | `is_implementation=true` | `implementation` |
| `demo/Dog#sound().` | `demo/Animal#sound().` | `is_implementation=true, is_reference=true` | `implementation`, `reference` |
| `demo/Animal#sound().` | `demo/Dog#sound().` | `is_implementation=true, is_reference=true` | `implementation`, `reference` |

`src/other/Animal.java` (`other/Animal#`, `other/Animal#sound().`) has no
relationships at all, and no relationship endpoint mentions it; names alone
never create an edge. The Rust test also checks that a relationship with all
flags false keeps empty typed evidence (explicit producer-gap reporting).
No store schema or graph API is changed by this observation slice; actual
producer artifacts are committed as `index.scip` and `index.scip.source.json`.

## Golden truth

| Probe (1-based) | Expected |
|---|---|
| `src/demo/Main.java:5:28` (`MathUtil.add`) | `src/demo/MathUtil.java:4:23` (`add(int,int)`) |
| `src/demo/Main.java:6:30` (`MathUtil.add`) | `src/demo/MathUtil.java:8:23` (`add(int,int,int)`) |
| `src/demo/Main.java:8:28` (`dog.sound`) | `src/demo/Animal.java:4:28` (`sound`) |
| `src/demo/Main.java:10:28` (`box.get`) | `src/demo/Box.java:10:14` (`get`) |
| `src/demo/Dog.java:5:19` | `method sound` at `src/demo/Dog.java:5:19` |
| `src/demo/Speaker.java:4:12` | `method speak` at `src/demo/Speaker.java:4:12` |
| `src/demo/Cat.java:5:19` | `method speak` at `src/demo/Cat.java:5:19` |
| `src/other/Animal.java:4:19` | `method sound` at `src/other/Animal.java:4:19` |

The spawned `Dog` local at `src/demo/Main.java:7:16` resolves as a local symbol
with references on lines 8 and 11.

## Stale source negative

Modify `src/demo/Main.java` first, then build (or update) the L1 snapshot so it
contains the modified source, record `CURRENT`, and only then import the
original `index.scip` with `--strict`: it must fail with a source manifest
fingerprint mismatch and leave `CURRENT` unchanged.

## Verify committed bytes without producer jars

```bash
XREF_BIN=$PWD/target/release/xref bash tools/scip-fixture-java/verify-committed.sh
```

The script stages the committed source at `/tmp/scip-java-stage` (matching the
committed SCIP `project_root`), checks the committed `index.scip` SHA-256,
performs strict import, runs golden probes, and verifies the stale negative.
It registers EXIT cleanup for its work/stage, creates the fixed stage
exclusively, and never removes a pre-existing path. Fault injection (first
`xref index` exits 42) followed by a successful rerun is covered by:

```bash
XREF_BIN=$PWD/target/release/xref bash tools/scip-fixture-java/test-verify-cleanup.sh
```

CI package job runs this script against the built release binary.
