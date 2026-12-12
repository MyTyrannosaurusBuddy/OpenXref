# Roadmap triage（issues #32–#46）

This is a working record, not a claim that the roadmap is complete. Roadmap
priority is strategic; each issue is delivered in independently reviewable
slices.

| Issue | Theme | State | Next concrete slice |
|---|---|---|---|
| #32 | Reproducible scale/quality/latency benchmarks | Not started | Synthetic 10k/100k fixture generator + XNU baseline JSON with build/index identity |
| #33 | Workspace/repository/revision identity | Not started | Versioned workspace manifest + `/api/v1/workspace`; actual commit or explicit unknown |
| #34 | Retained immutable snapshots | Blocked on #33 | Snapshot list/retention dry-run; one retained generation per process first |
| #35 | Resumable bounded search/refs | Partial | Refs keyset cursor with snapshot/symbol binding; then search continuation sessions |
| #36 | Admission, budgets, latency isolation | First slice shipped | Per-query work budget, cancellation accounting, richer metrics; current health/503 deadline are in place |
| #37 | Composable query semantics | Not started | Reject or implement unsupported `sym:`/filter-only clauses; versioned query AST |
| #38 | Metadata navigation and suggestions | Not started | Shared path index for children; bounded prefix suggest API |
| #39 | Real SCIP C/C++/Java validation | Not started | Fixed public buildable fixture + real scip-clang/scip-java artifact |
| #40 | Explicit language/corpus capabilities | Not started | Per-language capability matrix; stop advertising Kotlin as parsed without a grammar |
| #41 | Evidence-aware relationships | Not started | Typed SCIP enclosing/call edges with origin/provenance; one-hop API |
| #42 | Agent-native typed API/CLI/MCP | Not started | JSON CLI for search/xref and a capability/error contract shared with HTTP |
| #43 | Human reading workbench | First slice shipped | Refs paging done; next file outline and keyboard navigation |
| #44 | Cross-project federation | Blocked on #33/#35/#36 | Authorized project catalog + bounded fan-out with snapshot vector |
| #45 | History/blame/diff | Blocked on #33/#34 | Read-only Git adapter over pinned commits; no live-tree substitution |
| #46 | CI/releases/compatibility gates | Not started | SHA-bound Linux/Windows/macOS CI, release artifacts and compatibility matrix |

## Delivered first slices

### #36 (commit `ed0aa30`)

- `GET /api/v1/health`: snapshot identity, worker count, active jobs,
  available workers, queue timeout and build identity.
- Admission queue is bounded by `OPENXREF_QUEUE_TIMEOUT_MS` (default 10s).
  Exhaustion returns typed `503 {"code":"busy","retryable":true}` with
  `Retry-After: 1` instead of waiting indefinitely.
- Error payloads now have stable `code`/`retryable` fields.

Not yet delivered: per-query candidate/byte/occurrence budgets, cooperative
cancellation of blocking work, structured metrics endpoint and mixed-load
benchmark evidence.

### #43 (commit `ed0aa30`)

- Reference panel continues past the first 200 entries with stable offset
  paging, pending/retry state and visible `(N+)` count.
- Hermetic Playwright covers a 200+1 reference fixture.

Not yet delivered: kind/path/origin/confidence filters, snippets, file outline,
definition preview and keyboard navigation.

### Earlier prerequisite work

- `384df9f`: extractor 8, attribute argument/builtin evidence fixes, search
  mode intent isolation, project config startup validation.
- `c107a6a`: recorded user directory navigation after deep links.
- Deployment `ed0aa30`: binary/web; index `gen-1797087495117` built by
  `384df9f`, extractor 8, format 18 (builder mismatch expected, compatible).
