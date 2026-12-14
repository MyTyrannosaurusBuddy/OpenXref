# Roadmap triage（issues #32–#46）

This is a working record, not a claim that the roadmap is complete. Roadmap
priority is strategic; each issue is delivered in independently reviewable
slices.

| Issue | Theme | State | Next concrete slice |
|---|---|---|---|
| #32 | Reproducible scale/quality/latency benchmarks | First slice shipped | Synthetic 10k report + identity; next fixed real corpora and 1M limit |
| #33 | Workspace/repository/revision identity | First slice shipped | `/api/v1/workspace` exposes repo names/file counts; next: actual commit/dirty or explicit unknown per repo |
| #34 | Retained immutable snapshots | First slice shipped | `/api/v1/snapshots` lists generations/current/loaded; next explicit retained selection + GC dry-run |
| #35 | Resumable bounded search/refs | Partial | Refs keyset cursor with snapshot/symbol binding; then search continuation sessions |
| #36 | Admission, budgets, latency isolation | First slice shipped | Per-query work budget, cancellation accounting, richer metrics; health/503 deadline are in place |
| #37 | Composable query semantics | First slice shipped | Unsupported `sym:`/filter-only now 400; next versioned query AST |
| #38 | Metadata navigation and suggestions | Not started | Shared path index for children; bounded prefix suggest API |
| #39 | Real SCIP C/C++/Java validation | Not started | Fixed public buildable fixture + real scip-clang/scip-java artifact |
| #40 | Explicit language/corpus capabilities | Partial | Kotlin no longer claimed parsed; next per-language capability matrix and skip reasons |
| #41 | Evidence-aware relationships | Not started | Typed SCIP enclosing/call edges with origin/provenance; one-hop API |
| #42 | Agent-native typed API/CLI/MCP | First slice shipped | `xref search --json` shares the HTTP hit shape; next `xref xref --json`, capabilities/schema and context bundle |
| #43 | Human reading workbench | Partial | Refs paging + file outline shipped; next keyboard/open-preview and definition filters |
| #44 | Cross-project federation | Blocked on #33/#35/#36 | Authorized project catalog + bounded fan-out with snapshot vector |
| #45 | History/blame/diff | Blocked on #33/#34 | Read-only Git adapter over pinned commits; no live-tree substitution |
| #46 | CI/releases/compatibility gates | First slice shipped | SHA-bound matrix CI + tagged release packaging; next stability/compat matrix |

## Delivered first slices

### #32 (commit `f63d6ec`)

- `tools/bench-synthetic.py` generates deterministic 1k/10k/100k/1M-scale
  corpora, runs full + no-op incremental indexing and JSON CLI queries, and
  records tool/build/index identity, bytes, timings and hit/candidate counts.
- `docs/bench-synthetic.md` records 1k and 10k baselines with explicit
  "synthetic, not AOSP" limits: 10k files full index 5.06s, no-op 0.20s,
  29.0MB index, CLI query 0.046-0.053s.

Not yet delivered: fixed real multi-repo checkouts, 100k/1M runs, mixed
concurrency latency/SLOs, OpenGrok task comparison and semantic golden truth.

### #46 (commit `f63d6ec`, CI green on `fc01b3d`)

- `.github/workflows/ci.yml`: SHA-bound Linux/Windows/macOS rustfmt + clippy
  (`-D warnings`) + tests; Linux web build-base + Playwright; Tomcat proxy
  smoke with a downloaded servlet API.
- `.github/workflows/release.yml`: tag-triggered Linux/Windows/macOS binary +
  root web bundle packages with SHA256SUMS.
- Local Playwright config uses bundled Chromium under CI.
- First CI run caught and fixed a Linux-only fixture bug (`files.doc_id`
  uniqueness) and two CI geometry/flake assumptions; run `49201729409` is
  green across ubuntu/windows/macos rust, web and proxy jobs.

Not yet delivered: first real CI run, compatibility/upgrade matrix, LICENSE
verification and published release notes.

### #34 (commit `4b740ea`)

- `GET /api/v1/snapshots` lists discoverable generations with
  `current`/`loaded`, format compatibility and builder identity.
- It never switches the served generation or deletes anything.

Not yet delivered: explicit retained-snapshot selection, leases, rollback and
GC dry-run/retention policy.

### #42 (commit `46a01e8`)

- `xref search ... --json` emits the same JSON hit shape as
  `GET /api/v1/search` (0-based UTF-16 lines/characters, snapshot id,
  highlight ranges, complete/truncated/candidate counters).
- HTTP and CLI share `xref_server::full_search_json`, so there is one
  serializer rather than a second ad-hoc contract.
- JSON CLI accepts explicit `--snapshot` (rejects a different CURRENT) and
  `--offset`; `full_search_json` validates limit/offset with checked arithmetic.
- `GET /api/v1/capabilities` publishes api version, snapshot, endpoints,
  numeric limits and feature flags for machine negotiation.

Not yet delivered: `xref xref --json`, OpenAPI schema, typed JSON errors,
context bundle, MCP adapter and explicit symbol handles.

### #33 (commit `f4b5bc3`)

- `GET /api/v1/workspace` lists `.repo` repository names and file counts.
- Returns `source_revision.status=unknown` and `revision=unknown` per repo;
  it never substitutes the tool builder commit for a corpus revision.

Not yet delivered: actual per-repository commit/branch/dirty, workspace ID,
nested/worktree/local-manifest support and repo/revision filters on search.

### #37 (commit `672b5a3`)

- `/api/v1/search` now returns typed 400 for `sym:` (use `/api/v1/symbols`)
  and for filter-only queries instead of silently ignoring them.
- CLI `xref search` applies the same validation.
- README corrected: invalid regex is a 400, not a silent literal fallback.

Not yet delivered: boolean/parenthesized query AST, occurrence-level
predicates, query capabilities and oracle differential tests.

### #40 (commit `672b5a3`)

- `Language::is_parsed` no longer claims Kotlin; detection remains for L0 text
  search. This matches `xref_parse::langs::config_for`.

Not yet delivered: per-language capability API, skip/parse-failure reasons,
bounded coverage counters and grammar registration.

### #36 (commit `ed0aa30`, follow-up `7249418`)

- `GET /api/v1/health`: snapshot identity, worker count, active jobs,
  available workers, queue timeout and build identity.
- Admission queue is bounded by `OPENXREF_QUEUE_TIMEOUT_MS` (default 10s).
  Exhaustion returns typed `503 {"code":"busy","retryable":true}` with
  `Retry-After: 1` instead of waiting indefinitely.
- Error payloads now have stable `code`/`retryable` fields.

Not yet delivered: per-query candidate/byte/occurrence budgets, cooperative
cancellation of blocking work, structured metrics endpoint and mixed-load
benchmark evidence.

### #43 (commit `51faec9`)

- Reference panel continues past the first 200 entries with stable offset
  paging, pending/retry state and visible `(N+)` count.
- Hermetic Playwright covers a 200+1 reference fixture.
- `GET /api/v1/file/symbols` + collapsible floating file outline (collapsed by
  default, summary stays visible while the list scrolls); clicking a row
  selects the symbol in the committed window or reopens at its exact range.

Not yet delivered: kind/path/origin/confidence filters, snippets, definition
preview and keyboard navigation.

### Earlier prerequisite work

- `384df9f`: extractor 8, attribute argument/builtin evidence fixes, search
  mode intent isolation, project config startup validation.
- `c107a6a`: recorded user directory navigation after deep links.
- Deployment `84b2a6a` (binary) + `86ccb29` (web); index
  `gen-1797087495117` built by `384df9f`, extractor 8, format 18 (builder
  mismatch expected, compatible).
