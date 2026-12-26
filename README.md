# OpenXref

Open-source code search and cross-reference engine, in the spirit of
[cs.android.com](https://cs.android.com) and [OpenGrok](https://github.com/oracle/opengrok).
CLI command: `xref`.

`xref` indexes a source tree and serves:

- **Text search** over an in-memory-mapped trigram index: substrings, regexes,
  boolean terms, `file:` / `lang:` / `path:` filters.
- **Symbol search** and **cross-references**: go to definition, find references,
  with heuristic confidence for the syntax-level layer.
- **Code browsing**: file tree, syntax-highlighted viewer, xref side panel.
- **Multi-repository trees** (AOSP repo checkouts): paths are relative to the
  index root, so hundreds of git projects form one searchable corpus.

## Architecture

```
source tree ──► indexer (Rust)
                  discover → detect lang → tree-sitter parse
                  → name resolution → SQLite + trigram segment
                                        │
                          ┌─────────────┴─────────────┐
                     SQLite (symbols, refs)     trigram segment (mmap)
                          └─────────────┬─────────────┘
                                        │
                              HTTP API (axum) ──► web UI (TypeScript + CodeMirror 6)
```

Semantic layers:

| Layer | Source | Coverage | Precision |
|---|---|---|---|
| L0 | trigram text index | all files | substring / regex |
| L1 | tree-sitter | C, C++, Java, Python, JS/TS, Rust | heuristic name resolution |
| L2 | SCIP import | imported origins when a build context provides one | compiler-grade evidence; real scip-clang/scip-java validation pending |

See [docs/design.md](docs/design.md) (Chinese) for the full design and
[docs/research.md](docs/research.md) for the survey of prior art.

## Quick start

Requirements: Rust (MSVC toolchain on Windows plus a C compiler for
tree-sitter grammars), Node.js for the web UI.

```sh
# Build the CLI
cargo build --release -p xref-cli

# Index a tree (default output: .xref)
xref index /path/to/source -o /path/to/source/.xref
# Bounded machine-readable summary: generation/counts + skip diagnostics
xref index /path/to/source -o /path/to/source/.xref --json
# Optional fixed-snapshot `.repo` manifest mount subset (repeatable; normalized
# workspace-relative mount path, never project name; omit for full workspace)
xref index /path/to/workspace -o /path/to/index --mount mount-a --mount mount-b

# Controlled retained-generation activation/rollback (atomic CURRENT CAS;
# requires explicit --apply; does not hot-reload already-running servers)
xref activate -i .xref --expected-current gen-... --generation gen-... --apply

# Search
xref search "pthread_mutex" -i /path/to/source/.xref
xref search "/\bfopen\s*\(/" -i .xref
xref search "helper file:src/*.h" -i .xref
xref search needle -i .xref --json   # same JSON shape as /api/v1/search
xref search needle -i .xref --json --snapshot gen-... --offset 100

# Cross-references at file:line:col (1-based) — legacy human text output
xref xref src/util.c 42 7 -i .xref

# Machine point xref: explicit snapshot + explicit 0-based UTF-16 units.
# Stdout is clean JSON field-equal to GET /api/v1/xref; diagnostics go to stderr.
xref xref src/util.c --json --snapshot gen-... \
  --line-0 41 --character-utf16 6 -i .xref
# Optional evidence filter: --origin <origin>

# Serve the API + web UI
xref serve -i .xref --static-dir web/dist --port 7890
# Read-only explicit retained generation (never modifies CURRENT)
xref serve -i .xref --snapshot gen-... --port 7891
# Enable GET /api/v1/file/diff with a fixed old retained generation (new = serving snapshot)
xref serve -i .xref -r /path/to/local/git/repo \
  --file-diff-old-snapshot gen-... --port 7890
# Opt-in loopback-only paged history routes
# (GET /api/v1/file/history/pages and GET /api/v1/directory/history/pages)
xref serve -i .xref -r /path/to/local/git/repo \
  --file-history-pages --directory-history-pages --bind 127.0.0.1 --port 7890
# Opt-in loopback-only h2c HTTP/2 prior-knowledge mode with per-stream
# RST_STREAM(CANCEL) search cancellation (default HTTP/1 unchanged)
xref serve -i .xref -r /path/to/local/git/repo \
  --h2c-search-cancel --bind 127.0.0.1 --port 7890

# Local read-only MCP stdio adapter over the loopback backend
# (workspace/file/xref/refs/relationships/context/search). stdout carries
# JSON-RPC only; every read requires an explicit snapshot_id except
# openxref_workspace mode=discover, which reports the currently loaded snapshot.
xref mcp --backend http://127.0.0.1:7890
```

`--snapshot` rejects a different CURRENT. `--offset` is JSON-only and requires
`--json`; JSON search rejects `limit` outside 1..200, while HTTP clamps it.
Both use the same validated query evaluator. For point `xref`, legacy text
keeps 1-based `LINE COL`; `--json` requires `--snapshot`, `--line-0` and
`--character-utf16` (0-based line / UTF-16 offset, identical to HTTP `line` /
`character`), emits the shared HTTP point-xref JSON (targets, ranges,
candidates, origins), and exits non-zero on errors without writing JSON to
stdout. It never silently reads another snapshot.

`xref index --json` emits one JSON object (`kind: openxref-index-summary`)
without changing the legacy text output. Its `diagnostics` block uses
`discovered_files` (regular files yielded by the walker after pre-exclusions,
including over-size files; with `--mount`, scoped to files owned by selected
mounts) as the denominator and counts each skipped file once with priority
`size > nul > encoding > other`; `counts_consistent` checks
`captured_files + skipped_files_total == discovered_files`.

`xref index --mount <MOUNT>` restricts capture to explicit `.repo` manifest
project mounts by normalized workspace-relative mount path (not project name).
Ownership is the longest segment-boundary manifest mount over the complete
manifest before filtering, so choosing `a` excludes nested `a/tools` and
same-prefix sibling `a2`; unselected/unowned files are not counted as skipped
or errors and never appear in workspace repositories, tree/file APIs, search,
symbols or refs. Empty, duplicate/ambiguous, unknown, project-name-only and
invalid-path selectors fail closed before publishing; selection changes publish
a new generation, same selection/source remains no-op, and old pinned
generations stay readable. The JSON summary and `GET /api/v1/workspace` include
the `selection` metadata (`selected_mounts`, `captured_files`); see
[docs/source-provenance.md](docs/source-provenance.md). Captured files with
no L1 parser remain L0-searchable and count in `captured_l0_only_files`, not in
any skip bucket; `captured_l1_files = captured_files - captured_l0_only_files`.
L1 parse outcomes are mutually exclusive counts with priority
`parse_failed > parse_degraded > zero_symbols > with_symbols`:
`parse_failed_files` means no parser/extraction signal (`lang` absent),
`parse_degraded_files` means tree-sitter reported a recoverable `ERROR`
(`errors > 0`) and extraction still ran (never equated with whole-file
failure), `parse_zero_symbols_files` is a clean parse with zero symbols
(e.g. empty/comment-only), and `parse_with_symbols_files` is a clean parse
with symbols. In a non-noop build these counts classify the L1 **facts** for
all captured L1 files, **including facts-cache hits** (`parse_outcome.scope =
"non_noop_build_l1_facts_including_cache_reuse"`); they are not a claim that
the parser was invoked for every file. Outcome counts reconcile against
`parsed_files` (`parse_outcome.counts_consistent`), while `counts_consistent`
also checks `captured_l0_only_files + captured_l1_files == captured_files`;
no parse paths are exposed. Walker pre-exclusions (hidden/ignored paths and
`.git`/`.repo`/`out`/`node_modules`/`target`/`.gradle`/`.idea`/`.vscode`) are
outside the denominator. `skip_examples` is capped at 3 paths per reason (never
a full path list). The legacy `skipped_files` field keeps its pre-change
meaning (`nul + encoding + other`, excluding over-size discoveries) and is
repeated in diagnostics as `legacy_skipped_files`; use `skipped_files_total`
for the full reason breakdown. A no-op build still returns the same summary
shape with `noop: true` and `parsed_files: 0`; since no analysis runs, all
four parse-outcome counts are 0 while `captured_l0_only_files` /
`captured_l1_files` keep their captured-file denominators.

On Windows, set `CC=gcc` (or any working C compiler) if the MSVC C toolchain
is not installed.

## Web UI

```sh
cd web
npm install
npm run build     # or: npm run dev (proxies /api to :7890)
```

Keyboard search-result workflow: submit from the search box with `Enter`;
`ArrowDown` from the search box focuses the current/first displayed result;
in results `ArrowUp`/`ArrowDown` (plus `Home`/`End`) move focus between the
currently displayed hits with a visible focus ring and `aria-label`; `Enter`
opens the focused result's exact file point and, when that winning keyboard
intent commits successfully, moves focus into the read-only CodeMirror viewer
so arrow/Home/End navigation works immediately with a visible outline.
`Escape` in results returns focus to the search box without clearing the
original query; browser Back to a search entry or the xref panel's explicit
`Search all occurrences` entry restores the query and usable search focus
(without stealing focus if the user moved elsewhere while a search was in
flight). Mouse opens, failures, superseded responses and active IME
composition never steal focus. Result keys are scoped to the results region
(never hijacked in the editor) and are ignored during composition; slow
responses from a previous query cannot activate or replace the current batch.

Directory results keep pagination keyboard-safe: activating `Load more` parks
focus on an operable directory row while the page is in flight (disabling a
focused button must not drop focus to `<body>`), returns focus to `Load more`
after a non-final page, focuses `Retry load more` after a failed page, and on
the final page hands focus to the first newly loaded directory row before
removing the button so the next `Tab` stays inside the directory rather than
jumping to the xref resizer. Focus is never stolen if the user moved it while
a page was in flight or if a late page resolves after switching directories.
Directory rows remain native button/Tab targets and are intentionally not part
of the search-result `currentResultRows()` Arrow/Home/End/Escape workflow.

Directory pagination also guards protocol/state edge cases: repeated, looping
or non-advancing cursors and `complete:false` pages without `next_cursor` are
rejected before append with an explicit retryable error (the cursor stays
usable for `Retry load more`); repeated rows are deduplicated by stable
`path + kind` identity (same path with a different kind is kept). Transient
`/api/v1/capabilities` failures (5xx/network) show an explicit retryable error
instead of silently falling back to the unbounded legacy tree; an old backend
(404 or missing feature field) keeps the legacy path with a persistent
"compatibility mode with an unpaginated response; results may be incomplete"
notice. Rendered directory rows are capped at `DIRECTORY_ROW_LIMIT=1000`;
reaching the cap stops pagination, removes `Load more`, and shows an explicit
"limit reached; narrow the directory or use search" notice instead of silently
truncating.

Test-only hook: `window.__OPENXREF_DIRECTORY_ROW_LIMIT__` exists solely so the
automated Playwright tests can exercise the bounded DOM cap without rendering
1000 rows. It is for automation tests only, is not a supported production
configuration/API surface, and production defaults to
`DIRECTORY_ROW_LIMIT=1000`.

File views expose a snapshot-pinned permalink: file URLs include `snapshot_id`
alongside `path`, `line` (and optional `char`), and the **Copy permalink**
control copies that URL while preserving any nested deployment base and
non-ASCII paths. Opening a pinned URL against a server whose loaded snapshot
differs shows an explicit `Pinned snapshot ... is unavailable` state and does
not fall back to the current snapshot or try to load an absent retained
snapshot. Legacy unpinned file URLs remain readable and open on the currently
loaded snapshot, canonicalized with its `snapshot_id`.

## Query syntax

```
foo bar               implicit AND, substring
"foo bar"             exact phrase
/foo.*bar/            regex (Rust regex dialect; invalid/unsupported patterns return 400, never silently rewritten)
file:\.h$             path filter (regex or substring)
-path:test/           exclude paths
lang:c++              language filter
lang:typescript       family filter: .ts/.mts/.cts plus .tsx
lang:plain-ts         exact plain TypeScript (.ts/.mts/.cts)
lang:tsx              exact TSX
sym:main              symbol filter; full-text search rejects it and points at the symbol endpoint
case:yes              case-sensitive
```

## Status

| Area | State |
|---|---|
| Trigram search + query language | working, tested |
| tree-sitter parsing (C/C++/Java/Python/JS/TS/Rust) | working, tested |
| SQLite symbol/reference model | working, tested |
| Heuristic xref resolution | working, tested |
| Web UI (search / browse / xref) | working |
| Incremental indexing | working (bounded diff + inherited segments) |
| SCIP import (L2) | working (synthetic/real fixture; scip-clang/scip-java validation pending) |
| Distributed sharding / multi-version | planned (M6) |

## Development

```sh
cargo test        # Rust workspace
cargo clippy      # lints
cd web && npm run build
```

Release artifacts are packaged from an already-built CLI and `web/dist`:

```sh
cargo build --release -p xref-cli
cd web && npm run build
bash deploy/release/package.sh v0.1.0 linux dist
```

The CI `package` job runs this path and verifies `SHA256SUMS`, the bundled web
build, and `xref --version` from the extracted archive. The tagged release
workflow builds the same layout for Linux, Windows and macOS. To create and
verify an external SHA-256 manifest for release archives:

```sh
python3 deploy/release/external-manifest.py create \
  --version ci-abc1234 --build-sha <full-git-sha> \
  --out dist/external-sha256.json dist/openxref-ci-abc1234-linux.tar.gz
python3 deploy/release/external-manifest.py verify \
  --manifest dist/external-sha256.json --artifacts-dir dist \
  --expect-version ci-abc1234 --expect-build-sha <full-git-sha>
```

See [docs/release-external-checksums.md](docs/release-external-checksums.md).

## Documentation

- [API v1](docs/api-v1.md)
- [Compatibility, upgrade and rollback](docs/compatibility.md)
- [CI workflows and macOS runner caveat](docs/ci.md)
- [Cloud deployment](docs/deployment-cloud.md)
- [Design](docs/design.md)
- [XNU/OpenGrok gap](docs/opengrok-gap.md)

## Contributing and security

Use GitHub issues for reproducible bugs and review items. Include the commit
SHA, index format/extractor version, the exact command or HTTP request, and the
expected/actual result. Do not include credentials, private source, or customer
data in an issue. Security-sensitive reports should be sent to the repository
owner privately instead of being filed with exploit details.

Licensed under Apache-2.0; see [LICENSE](LICENSE). Third-party dependencies
keep their own licenses; see [THIRD-PARTY.md](THIRD-PARTY.md).
