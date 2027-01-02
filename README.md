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

# Search (legacy human text; no pin reads CURRENT as before)
xref search "pthread_mutex" -i /path/to/source/.xref
xref search "/\bfopen\s*\(/" -i .xref
xref search "helper file:src/*.h" -i .xref
# Machine JSON search requires an explicit non-empty --snapshot equal to the
# loaded CURRENT generation. Obtain the real generation id from `xref index
# --json` (field `generation`) or GET /api/v1/snapshots (field
# `loaded_generation`) / GET /api/v1/health (`snapshot_id` /
# `loaded_generation`), never by guessing CURRENT. Old/blank/padded/wrong
# pins are rejected without fallback.
xref search needle -i .xref --json --snapshot gen-...   # same JSON shape as /api/v1/search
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
# Opt-in loopback-only single-authorized-mount history
# (GET /api/v1/file/mount-history; repeatable MOUNT=ABSOLUTE_LOCAL_ROOT,
# split at the first '=', normalized workspace-relative mount key not project name;
# capabilities advertise features.mount_file_history=true + endpoint only when
# this mapping registers the route; Web exposes it via the Mount history entry)
xref serve -i .xref --bind 127.0.0.1 --port 7890 \
  --mount-history-root mount-one=/path/to/workspace/mount-one \
  --mount-history-root mount-two=/path/to/workspace/mount-two
# Opt-in loopback-only independent single-authorized-mount file blame route
# (GET /api/v1/file/mount-blame; repeatable MOUNT=ABSOLUTE_LOCAL_ROOT split at
# the first '=', normalized workspace-relative mount key, platform-absolute
# local root, never trimmed/guessed; this root list is independent from
# --mount-history-root and the same mount needs explicit authorization in both
# to enable both routes; omitting the flag leaves mount-blame unregistered;
# requires a loopback --bind address)
xref serve -i .xref --bind 127.0.0.1 --port 7890 \
  --mount-blame-root mount-one=/path/to/workspace/mount-one \
  --mount-blame-root mount-two=/path/to/workspace/mount-two

# Local read-only MCP stdio adapter over the loopback backend
# (workspace/file/xref/refs/relationships/context/search). stdout carries
# JSON-RPC only; every read requires an explicit snapshot_id except
# openxref_workspace mode=discover, which reports the currently loaded snapshot.
xref mcp --backend http://127.0.0.1:7890
```

For machine `xref search --json`, `--snapshot <generation>` is required and
non-empty before the index is opened or `CURRENT` is read; it is compared
byte-for-byte with the loaded generation (never trimmed, auto-repinned, or
fell back to a newer `CURRENT`). Missing, blank, old, wrong, and padded pins
fail non-zero with empty stdout and a stderr diagnostic; paged calls with
`--offset` must reuse the same pin. Legacy text `xref search` without
`--snapshot` still reads `CURRENT` as before, and `--snapshot` checks a
matching CURRENT. `--offset` is JSON-only and requires `--json`; JSON search
rejects `limit` outside 1..200, while HTTP clamps it.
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

Full-text exact mount scope (#275): Full search discovers optional mounts from the
current fixed snapshot's existing `GET /api/v1/workspace?snapshot_id=<pin>`
(validating literal `snapshot_id`/`generation` echo, canonical non-empty
workspace-relative `mount` paths in `repositories[]`, and for explicit mount
subsets only the captured `selection.selected_mounts`, validated in true UTF-8
byte order like the Rust backend so BMP `U+E000` precedes supplementary
`U+10000`; unsorted/duplicate payloads are rejected, never reordered). The header selector
defaults to `All mounts` and keeps the original unscoped request/display/URL
unchanged. Choosing a mount sends the existing `GET /api/v1/search` `mount`
parameter with the exact once-encoded literal mount and exact `snapshot_id`
(`+` → `%2B`, literal `%2B` → `%252B`; spaces/Unicode preserved), and reuses the
same pin/query/mode/mount for Load more. Scoped Full history URLs add minimal
`mount=<literal mount>` alongside `snapshot_id` (for example
`?q=needle&snapshot_id=<pin>&mount=<mount>`); Back/Forward/refresh restore only
after exact pin + catalog/selection validation. A scoped URL being verified is
a distinct pending state established synchronously before the first await:
while the pinned workspace catalog response is still pending, Full
Enter/draft-submit/retry/Load more/auto triggers and returning to Full send zero
`/api/v1/search` requests and keep the scoped URL/pin/query; once verified, one
scoped search for the original query runs atomically (or the state becomes
unresolved on failure). Late catalog responses are discarded by token/epoch and
cannot overwrite a newer mode/history/clear/mount intent; ordinary unscoped
URLs with late discovery still search All mounts normally. Navigating back to a
pure empty Full welcome URL (no file/dir/query/mount) invalidates any stale
pending/unresolved scope so the next query is one unscoped All mounts search.
An empty-query scoped Full URL keeps its URL and enters pending verification (or
an interactive unresolved prompt for invalid/unknown/empty/missing/wrong pin),
so the first valid user query runs scoped after verification, or unscoped once
the user explicitly clears an unresolved scope; in-app File→Full switching
still preserves the verified in-memory scope. Missing/wrong pin,
no/unsupported catalog, or an uncaptured mount shows an explicit
`Mount scope ... cannot be restored` prompt with zero search requests and
requires the user to click `Search all mounts (unscoped)`; there is no silent
fallback. A failed scope is
tracked as an independent unresolved scoped intent (requested literal mount,
exact pin, query, URL state/navigation token) distinct from an explicit All
mounts choice: pressing Enter/retrying/submitting Full (or switching back to
Full) keeps the prompt and scoped URL and sends zero unscoped search requests;
only the explicit clear button or choosing a verified captured mount resolves or
replaces it. Scoped results show
`Full-text scope: <mount>` plus explicit partial/truncated/empty text and a
`Clear mount scope` control. Other search modes hide the selector, never send
`mount`, show no scope banner, and keep the in-memory Full selection only for an
explicit return to Full mode; reloading a non-Full URL returns to All mounts.
Ordinary single-repo/legacy/unknown/malformed/unsupported-workspace snapshots
keep normal unscoped search without offering fake mount options. See
[docs/api-v1.md](docs/api-v1.md) §3 (#275) and
[docs/mount-owned-search.md](docs/mount-owned-search.md). This is only a thin Web
UI over the existing #273 HTTP selector; MCP/CLI/context/other search modes/file
or symbol repo filters/full-tree/remote/deployment/permissions are unchanged.

Exact-filename explicit mount scope (#302): the existing `Exact filename`
mode reuses the same pinned `GET /api/v1/workspace?snapshot_id=<pin>` catalog
validation (canonical literal mounts, subset selection only from the captured
`selection.selected_mounts`, same-name projects distinguished by
`mount — name`, option value equal to the exact mount). Default `All mounts`
keeps the original unscoped five-field `GET /api/v1/files/basename` request,
rendering, URL/history and result-open behavior unchanged; only an explicit
mount selection adds once-encoded raw `mount=<literal>` plus exact
`snapshot_id` (no limit/offset/path/cursor/extra search, no frontend
post-filter, no auto paging/retry/reorder, no new capability key). The scoped
seven-field response is validated atomically before rendering: closed top
fields and closed file rows, exact mount/pin/basename echoes, `limit=20`,
strict full-path UTF-8 byte ordering, literal final basename segment, known
catalog/selection longest-segment ownership, empty/truncated coupling, and the
closed eight-field `work` contract including fixed
`sorted_basename_mount_bucket_lookup`/lookup/ownership/path counters,
`candidate_entries_accessed` K+1/len coupling, positive safe integer
`selector_validation_probes` matching the independent catalog(+selection)
binary-search probe oracle. Legacy servers returning 400 or the old unscoped
five-field shape show an explicit `.basename-mount-error` (typed status/code,
no rows, no fallback) until the user explicitly clears scope. Basename scope
has its own four-state model fully independent of Full (#275): explicit All /
synchronous pending established before first await / verified / unresolved
literal intent; pending blocks Enter/draft/empty submits with zero requests;
unresolved preserves the exact literal mount/pin/query/URL token and only an
explicit `Search all mounts (unscoped)` clear or verified mount choice changes
scope; late catalog/query/pin/mode/file responses never overwrite newer intent,
and empty/welcome/unscoped branches clear stale intent. Scoped basename URLs
add `mount=<literal>` with `snapshot_id=<pin>`, restore only after exact
pin+catalog validation, render `.basename-scope` plus explicit empty/truncated
states, and open rows only from the verified response pin; no scope leaks into
Full, File, basename-prefix, path-prefix or symbol modes (other modes hide the
selector and never send `mount`; basename verified scope persists in memory only
for explicit return to basename mode while Full keeps its own separate scope).
No whole-tree or Android17 performance claim is made. Covered by 10 hermetic
tests in `web/tests/web-mount-basename.spec.ts` and 5 real Git A/B multi-mount
actual TCP/Chromium tests in `web/tests/web-basename-mount-real.e2e.ts`; see
[docs/api-v1.md](docs/api-v1.md) §8.2.

Web fixed-snapshot mount file history (#279): the existing explicit opt-in
`GET /api/v1/file/mount-history` route (CLI `xref serve --mount-history-root
MOUNT=ABSOLUTE_LOCAL_ROOT` or embedder opt-in constructor) is discoverable in
`GET /api/v1/capabilities` only when actually registered:
`features.mount_file_history=true` plus the `/api/v1/file/mount-history`
endpoint (default/retained/no-opt-in capabilities remain 37 endpoints / 35
features / 76 limits with neither; no absolute roots, authorization mappings or
object storage metadata are exposed). The Web file view always shows a
distinct `Mount history` entry (`.mount-history-open`) as a discovery /
unavailable-explanation affordance on every file; clicking it opens the panel,
which verifies both the opt-in capability and the fixed snapshot's mounted
workspace catalog (literal pin, canonical mounts, and full captured clean Git
provenance consistent with the flat repository projection), selects exact
longest segment-boundary mount ownership, and only then sends literal
`snapshot_id` + workspace-relative `path` to the existing route (no
root/mount/project/commit/revision or body). Missing capability shows the
not-configured panel state; unverified/conflicting/missing provenance shows
provenance-unconfirmed, both with zero mount-history or single-repo requests.
The closed 18-field response is validated against expected pin, mount,
project, clean recorded commit, workspace/repo-relative path, fixed request
defaults, unique entry commits, exact serde_json compact output-byte sum,
partial reason order/count/budget coupling, fixed rename note and signed i64
integer timestamps; semantically impossible or malformed success is rejected
as provenance-unconfirmed. Valid date timestamps render ISO while legal
out-of-JS-Date / signed i64 timestamps render explicit raw Unix seconds
instead of throwing RangeError. It displays workspace path, mount,
repo-relative path, project/recorded commit, recent commits, rename boundary
and partial/shallow/truncated/reasons with explicit distinct states for
authorization not configured, provenance unconfirmed, 404/HTML SPA fallback
and typed server errors. Incomplete is never shown as complete empty; errors
and late responses never fall back to ordinary single-repo
`/api/v1/file/history`, and the existing `File history` button, pagination,
blame, diff and #255 version-verification behavior are unchanged. Read-only
recent history only: no multi-mount pagination, arbitrary revision jumps,
auto-load, cross-mount diff/blame or full-tree preindex; overlapping mounts
fail closed. See [docs/web-mount-file-history.md](docs/web-mount-file-history.md).

Fixed-snapshot single-authorized-mount line-range blame HTTP (#283/#285) is
a separate explicit opt-in `GET /api/v1/file/mount-blame`, enabled only by
explicit embedder constructors (`router_with_workers_and_mount_file_blame` or
`router_with_workers_and_mount_file_history_and_blame` with their own
independent `AuthorizedMountRoot` list) or the repeated local loopback-only
CLI flag `xref serve --mount-blame-root MOUNT=ABSOLUTE_LOCAL_ROOT` (#285; split
at the first `=`, verbatim platform-absolute roots preserving legal spaces/
Unicode/`=`, normalized workspace-relative mount key, duplicate/relative/
malformed rejected before bind/index load). `--mount-blame-root` and
`--mount-history-root` remain independent lists: history-only opt-in never
enables or advertises blame, blame-only never enables history, and enabling
both routes on the same mount requires explicit authorization in both lists.
Non-empty blame roots require a loopback `--bind` (IPv4/IPv6 `127.0.0.1`/`::1`;
wildcard/non-loopback fail before bind/index load); default no-opt-in CLI/
retained/default routers remain unchanged. Capabilities add only
`features.mount_file_blame=true` and `/api/v1/file/mount-blame` when the route
is actually registered (default 37/35/76; either route alone 38/36; both
39/37, limits stay 76; no roots, mappings or repository metadata exposed). The
route strictly requires `snapshot_id,path,start_line,end_line`, rejects all
unknown/duplicate/budget/selection parameters, fixes budgets to 200 lines /
262144 bytes / 5000 ms, delegates to #281
`pinned_mount_file_blame_for_snapshot` with read-only prechecks and #78/#217
blame semantics, returns the closed 19-field schema
(`docs/api/schemas/mount-blame-response.schema.json`) with repo-relative
porcelain `source_path` and no host root/provenance/Git stderr leakage, and
uses explicit HEAD 405 `Allow: GET` with zero side effects. Ordinary
single-repo `/api/v1/file/blame` and mount-history are unchanged. See
[docs/api-v1.md](docs/api-v1.md) §4.9 and
[docs/mount-file-blame.md](docs/mount-file-blame.md).

Web fixed-snapshot mount file blame (#287, thin read-only consumer of the
existing explicit opt-in `GET /api/v1/file/mount-blame`, independent of
ordinary single-repo `File blame`): the file view shows a distinct `Mount blame`
filebar entry (`.mount-blame-open`) and `.mount-blame-panel` (`Mount file
blame`). It is authorized only when capabilities advertise both
`features.mount_file_blame === true` and `/api/v1/file/mount-blame`;
history-only opt-in never authorizes blame, blame-only works without mount
history, and default/absent capability shows `.mount-blame-not-configured`
with zero mount-blame or single-repo blame requests. Before any request the
panel also verifies the exact fixed-snapshot mounted workspace catalog (literal
pin, canonical mounts/selection), rejects duplicate/nested/overlapping
ambiguous mounts locally (`ambiguous_mount_ownership`), selects exact longest
segment-boundary ownership (segment boundary prevents `a` matching `a2`/
`atools`), requires non-empty valid project identity and the full #190/#192/
#255/#279 clean captured Git provenance with consistent recorded commit, and
validates normalized literal workspace/repo-relative paths; unknown, dirty,
missing-record, malformed, ambiguous or unsupported/unavailable catalog states
fail closed as `.mount-blame-provenance-unavailable` with zero blame/single
blame requests and keep the file readable. The bounded line-range form defaults
to the loaded fixed-snapshot window capped at 200 lines and sends exactly one
`GET /api/v1/file/mount-blame?snapshot_id=...&path=...&start_line=...&end_line=...`
(no body, root/mount/project/commit/revision/budget/cursor params, retry or
auto-pagination); `path` is the full workspace-relative `mount + '/' +
repo_relative_path` encoded once (`+`→`%2B`, literal `%2B`→`%252B`, space→`%20`,
Unicode UTF-8 once), and invalid/over-cap ranges stay local with explicit
`.mount-blame-range-error` detail codes and zero requests. Range validation uses
the verified Git blame physical upper bound rather than the file API's
`split('\n')` count: when the loaded window reaches EOF, a trailing synthetic
empty entry for a final LF is excluded (250 LF-terminated lines with
`total_lines=251` allow only 1..250; an empty file allows 0; a no-final-LF/CRLF
last line remains valid), so phantom 251..251/250..251 requests fail closed
locally with zero requests; when the terminal window is not loaded only the
proven 1..`total_lines-1` physical range is selectable and `total_lines` is
rejected locally without guessing or extra requests. The closed 19-field
response is validated before display against expected pin, mount, project,
clean recorded commit, workspace/repo-relative path, requested range, fixed
budgets (200 lines / 262144 bytes / 5000 ms), closed four-field consecutive
lines with full lowercase 40/64-hex commit and verbatim porcelain
`source_path`/`original_line`, complete/truncated/shallow and
`incomplete_reasons` coupling, fixed attribution note and conservative
`output_bytes`/cap semantics; mismatches are rejected as provenance errors.
Success displays raw full OID, raw porcelain source path (preserving rename
old-name evidence without fabricating workspace paths, permalinks or new
links) and original line, with distinct complete vs partial/shallow/output-cap
states (incomplete is never painted complete or complete-empty). HTML SPA
fallback (`.mount-blame-html-fallback` data status 200/404) is distinct from
typed server errors (`.mount-blame-typed-error`, `snapshot_mismatch` class,
authorization/unsupported/provenance/uncaptured/5xx) and network failure; no
error or late response falls back to `/api/v1/file/blame` or history. An
independent token/request sequence plus epoch/path/snapshot/loaded-file/panel
checks drop stale responses across file switch, close, Back/Forward, generation
pin changes, same-basename different mount switches, duplicate clicks and
same-file range races; ordinary `File blame`, `File history` (including
pagination/#255), `Mount history`, `File diff`, Copy permalink and keyboard/
focus behavior remain unchanged. No new backend/CLI/index/auth/retained/
context/MCP/cross-mount-diff/full-tree/#286 behavior is added. See
[docs/web-mount-file-blame.md](docs/web-mount-file-blame.md).

Fixed-snapshot selected symbol details HTTP (#286): the default read-only
`GET /api/v1/symbols/details` sibling of #105 is a thin adapter over #284
`Searcher::symbol_details`. It requires explicit `snapshot_id` and strict
positive decimal `symbol_id` and accepts only optional `location_limit`
(default 20/max 100), `max_output_bytes` (default/max 262144) and
`max_source_read_bytes` (default 8 MiB/max 64 MiB) with once form/percent
decode and no clamping, returning the closed 24-field
`docs/api/schemas/symbol-details-response.schema.json`: raw symbol metadata,
strictly ascending raw `location_id` evidence with 0-based UTF-8 byte offsets
and raw 1-based byte line/col (never UTF-16), `locations_status`, nullable
`partial` with explicit `location_limit`/`output_byte_budget`/
`source_read_budget`/`invalid_location_rows` reasons and honest `work`, exact
compact-core `output_bytes` (never HTTP wrapper bytes), and option echoes.
Metadata that cannot fit `max_output_bytes` is typed `500
symbol_details_output_byte_budget_too_small`; unknown ids are 404; wrong/old
pins are 409 before symbol_id/options; malformed/storage failures are
sanitized 500; explicit HEAD is 405 `Allow: GET` empty-body with zero work.
No name lookup, CURRENT/other-generation fallback, live worktree read,
retained/activation expansion, CLI/Web/MCP/context or automatic pagination
is added. Capabilities add only the `/api/v1/symbols/details` endpoint
(current default 37 endpoints / 35 features / 76 limits; optional mount routes
extend up to 40/38/76). See [docs/api-v1.md](docs/api-v1.md) §8.5.1 and
[docs/symbol-details.md](docs/symbol-details.md).

Fixed-snapshot resumable symbol-name prefix pages HTTP (#319): the explicit
opt-in normal loaded-snapshot `GET /api/v1/symbols/name-prefix/pages` is a thin
adapter over #318 `Searcher::symbol_name_prefix_page`. It has a strict
once-decoded four-key query whitelist (`snapshot_id,prefix,limit,cursor`), pin
priority over limit/prefix/cursor, literal UTF-8 byte prefix bounds, opaque
spp1 continuation binding (no replay re-pin/auto-skip; checksum is unkeyed
integrity only, not authorization), closed nine-field response with six-field
identity entries, signed i64 JSON precision, outcome/next_cursor/global_no_match
semantics and sixteen-field machine-verifiable SQLite work counters, and a
fixed 2097152-byte response cap (`413 response_too_large`). Explicit HEAD is 405
`Allow: GET` empty-body with zero work; storage is sanitized 500. Legacy
`/api/v1/symbols/name-prefix`, `/api/v1/symbols` offset, substring/qualified,
retained routers, CLI/MCP/context/Web and index format are unchanged; no
Android17 performance claim. Capabilities add endpoint/feature/detail
`symbol_name_prefix_pages` (`retained_router_supported=false`; default
37 endpoints / 35 features / 76 limits). See
[docs/api-v1.md](docs/api-v1.md) §8.16,
[docs/symbol-name-prefix-pages-http.md](docs/symbol-name-prefix-pages-http.md)
and [docs/api/schemas/symbol-name-prefix-pages-response.schema.json](docs/api/schemas/symbol-name-prefix-pages-response.schema.json).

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

## Installing a release candidate bundle

Release candidates are **not yet a published or signed release**. Candidate
archives are produced by the `release` workflow dry-run / local `package.sh`
from a clean exact commit, and only these platforms are in the current
acceptance matrix: Linux x86_64, Windows x86_64 and macOS arm64 (actual runner
CPU/target triple is recorded per job). macOS x86_64 is not claimed. See
[docs/release-external-checksums.md](docs/release-external-checksums.md) for
the exact candidate evidence and verified three-platform workflow results
(run `52526555413`; candidate build commit `505d6a3`).

To verify an extracted candidate and actually run the packaged binary plus
web bundle from a clean temporary directory (with spaces/Unicode), without
using the source build tree or a global `xref`:

```sh
# 1. Verify archive members, SHA256SUMS, RELEASE-INFO identity and extract.
root="$(bash deploy/release/verify-archive.sh \
  openxref-<version>-<platform>.tar.gz /tmp/openxref-extract)"

# 2. Full-matrix maintainer verification: download every archive listed in
#    the manifest (the verifier checks the complete listed matrix and must not
#    be weakened) and run:
python3 deploy/release/external-manifest.py verify \
  --manifest openxref-<version>-external-sha256.json \
  --artifacts-dir . --expect-version <version> \
  --expect-build-sha <full-40-hex-commit>

# 3. Run the real install smoke: --version/build-info, git fixture index,
#    explicit --snapshot CLI search --json, served HTTP identity, pinned file/search/xref content,
#    wrong-pin rejection, bundled web root and static asset SHA-256.
bash deploy/release/install-smoke.sh "$root" 0 <full-40-hex-commit>
```

For a single-platform install, the external manifest is a full-matrix
maintainer check: independently obtain the manifest and compare the exact
archive filename, bytes and SHA-256 for your platform, then run the same
`verify-archive.sh` and `install-smoke.sh` steps; this is not a signature or
attestation and does not weaken the full-manifest verifier.

`install-smoke.sh <install-root> [port] [expected-commit]` keeps the previous
positional interface; port `0`/omitted picks a free loopback port and an
explicit port is refused if already occupied. Installation itself is
extraction of the archive (the same layout verified above): the binary is
`xref` (`xref.exe` on Windows) next to `web/`, `SHA256SUMS`,
`RELEASE-INFO.json` and the bundled docs:

```sh
tar -xzf openxref-<version>-<platform>.tar.gz -C /opt/openxref
/opt/openxref/openxref-<version>-<platform>/xref --version
/opt/openxref/openxref-<version>-<platform>/xref serve \
  -i /path/to/index --static-dir /opt/openxref/openxref-<version>-<platform>/web \
  --port 7890
```

Supported candidate matrix: Linux x86_64, Windows x86_64 and macOS arm64
(native runner CPU/target triple is recorded by the release dry-run);
macOS x86_64 is not claimed. No automatic index migration, signing service,
external package repository or production deployment is part of this
candidate flow.

## Development

```sh
cargo test        # Rust workspace
cargo clippy      # lints
cd web && npm run build

# #280 basename cost A/B harness tests (public synthetic controls; exact
# baseline/candidate meters built by --build-meters, no Android17 artifact needed).
# The harness records an actual physical launch transcript (AB/BA/AB paired
# unscoped common stage, then candidate-only scoped extra stage) and verifies
# identical unscoped request sequences and stage isolation.
XREF_BIN="$PWD/target/release/xref" \
XREF_BASENAME_COST_METER_BASELINE="<baseline-meter>" \
XREF_BASENAME_COST_METER_CANDIDATE="<candidate-meter>" \
python3 tools/test_bench_android17_basename_cost_ab.py -v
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
- [Adaptive agent workflow A/B evidence (#276)](docs/agent-workflow-ab.md)
- [Agent context projection feasibility (#277)](docs/agent-context-projection.md)
- [Android17 fixed-snapshot basename cost A/B harness (#280)](docs/android17-basename-cost-ab.md)
- [XNU/OpenGrok gap](docs/opengrok-gap.md)

## Contributing and security

Use GitHub issues for reproducible bugs and review items. Include the commit
SHA, index format/extractor version, the exact command or HTTP request, and the
expected/actual result. Do not include credentials, private source, or customer
data in an issue. Security-sensitive reports should be sent to the repository
owner privately instead of being filed with exploit details.

Licensed under Apache-2.0; see [LICENSE](LICENSE). Third-party dependencies
keep their own licenses; see [THIRD-PARTY.md](THIRD-PARTY.md).
