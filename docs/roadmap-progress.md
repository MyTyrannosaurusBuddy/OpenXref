# Roadmap triage（issues #32–#46）

This is a working record, not a claim that the roadmap is complete. Roadmap
priority is strategic; each issue is delivered in independently reviewable
slices.

| Issue | Theme | State | Next concrete slice |
|---|---|---|---|
| #32 | Reproducible scale/quality/latency benchmarks | Fixed XNU reading baseline + mixed add/delete/rename semantic benchmark shipped | `tools/bench-xnu-baseline.py` + pinned clean XNU `f6217f8` 5,698-file checkout: 4 exact search→file→point→refs workflows, 80 warm samples (workflow p50 23.2 ms / p95 49.3 ms), cold-first pass, corpus/index identity, hardware and cache boundary; mixed add/delete/rename semantic benchmark (`tools/bench-incremental-semantics.py` + `tools/test_bench_incremental_semantics.py`): fixed seed 20261218 small fixture, independent golden with format 22/extractor 43, expected files/old paths/search/point results, old pinned generation readable/unchanged via retained `--snapshot` serve, incremental vs clean manifest/logical-digest/query/point parity, 13-hit/2-miss fact reuse, wall/RSS/disk records, and extractor 42→43 per-kind/per-status delta + reason in golden (see `docs/incremental-mutations.md`); fixed XNU mixed workload (`tools/bench-xnu-baseline.py --mixed`, archive `docs/data/xnu-mixed-workload.*`): accepts pinned XNU checkout/golden, light reading chain 40×4 requests vs heavy `panic` search limit 50/16 workers; each HTTP request is registered by ID before dispatch and terminal records are reconciled by `request_id` (missing/extra/duplicate detection), real per-request `request_intervals` are archived, and overlap is strict interval intersection between actual light HTTP requests and heavy requests (coarse phase overlap retained separately with explicit client-observed-only caveat); rework run light_alone 160/160 (p50/p95 1.462/20.586ms), heavy_alone 64/64 partial 387.001 req/s, mixed 1542/1542 heavy partial 284.935 req/s vs 160/160 light (p50/p95 20.691/90.662ms), request overlap 1542/1542 heavy / 160/160 light / 4086 pairs, accounting exact (planned=accounted, zero missing/extra/duplicate), RSS peak 76,460KB, cancellation not tested (no cancellation API), 17 fixture tests include gap-only 0-overlap, true overlap, missing/duplicate/extra ID and dynamic lost-terminal negative cases; next OpenGrok task comparison and SLO |
| #33 | Workspace/repository/revision identity | Two real `.repo` mount provenance shipped + supported single local manifest revision override | `/api/v1/workspace` reports clean single-repo plus versioned per-mount `workspace_repositories` from two real Git mounts (same-name projects distinct by mount; clean/dirty/unknown; no live Git reads; same-bytes mount HEAD change publishes and reuses facts; legacy unknown); #58 adds single supported `.repo/local_manifests/*.xml` `<extend-project name=... revision=.../>` project revision override form: strict validation/fail-closed unsupported forms (remove-project/project/include/extra attrs/unknown/ambiguous/duplicate/malformed) before staging, per-repo additive `revision_override` metadata (`{source:"local_manifest",form:"extend_project",declared_revision}` or null), actual identity always real mount HEAD (`source_revision`/observed_head/revision) never declared revision; main manifest revision declarations remain ignored/unleaked; manifest changes publish new generation (facts reused) while old snapshots/retained generations remain unchanged; HTTP workspace matches manifest entries item-by-item; 2 real local Git mounts fixture, HTTP workspace test, old snapshot immutability + rollback + no-op; next AOSP broader manifest dialect/filter, nested worktrees and history |
| #34 | Retained immutable snapshots | Read-only GC dry-run with narrowed lock windows and hard read-only lock probe | `/api/v1/snapshots` + `xref serve --snapshot`; `xref gc-plan` opens builder lock `READ_ONLY|NO_MUTEX` (never immutable, no journal rollback), hot journal/READONLY_ROLLBACK fail closed, scans and computes dependency closure without holding locks, only short entry probe and final SHARED validation/output window using `diagnostic_plan_guarded`; final fingerprint compares CURRENT/generation set/manifest hashes/sqlite+dependency lengths; orphan cross-generation references visible (`orphan_dependencies`, per-candidate refs), `blocked_reasons` derived from report; verifiable no create/modify files (including read-only permissions test), no actionable delete list; #57 adds advisory local explicit-retained reader leases (`ReaderLease` under `.reader-leases/<generation>/*.lease` holding OS exclusive file lock; acquired by `SearcherPool::open_generation` / `xref serve --snapshot`; Drop unlocks/removes file+empty dirs; stale crash files unlocked ignored); diagnostic reads active leases (never creates/modifies lease files) and protects leased generation + cross-generation dependency closure with reason `active_reader_lease`; active_reader_information available means registry-only scan available (never complete reader coverage): registry exists -> blockers include distinct reader_registry_coverage_incomplete with coverage_complete=false/unregistered_readers_possible=true, registry absent -> active_reader_information_unavailable (lease creation failure in open_generation degrades to unleased read instead of blocking serve); orphan candidates fixed reclaimable=false and when coverage incomplete reason is observation-only `not_observed_in_reader_registry; coverage incomplete, unregistered readers may still hold this generation` (no unreachable assertion); test covers registry present with another degraded reader reading old gen; normal release restores orphan candidate; multi-reader/2-process Windows x86_64 test proves old A reader stays readable after B publish, CURRENT unchanged, abnormal kill leaves stale ignored; stale files not auto-deleted (ops/future managed GC cleanup responsibility documented) and .reader-leases/** non-payload ignored by upgrade tree_state; no deletion/auto GC/hot switch/distributed lock; next managed GC/rollback |
| #35 | Resumable bounded search/refs | Partial | Default-view + explicit-origin refs ordered postings keyset seek shipped (`ref_occurrence_keys`, `ref_origin_occurrence_keys`; alias both-id merge/dedupe, deep cursor/offset page work bounded, legacy/mutable/unknown-origin exact fallback, origin postings marker materialized once on old snapshots); #71 adds fixed-order resumable keyset cursor for opt-in AST text/path HTTP search only: total order path asc -> hit (start_byte,end_byte) asc with empty-hit matched files as one file item; `limit` default/max 500, opaque cursor binding snapshot pin, normalized parsed-AST blake3 digest (whitespace-normalized), plan mode (exact_candidates/full_scan/full_scan_degraded), last item and keyset resume (At/After; binary search + bounded metadata chunks, no offset); typed errors invalid_cursor/unsupported_cursor_version/snapshot_mismatch/cursor_query_mismatch/cursor_plan_mismatch; response next_cursor/partial/exhausted with scan-cap resumable but deadline typed 504 non-resumable, complete=!truncated&&next_cursor none, planner-budget exhausted distinct from resumable partial; full HTTP oracle tests cover single-file >500 hits and multi-file/path-only boundaries; deep-page test shows scanned_files constant per page (11/10 finite, 6/5 full-scan); mid-file continuation carries cursor file_context (full-file contributing positive text values + per-contributor probed Next{start,end}/Exhausted states + UTF-16 resume position), seeds merge heap from probed states without rescanning sparse tails per page, advances only consumed hits' leftmost-first non-overlapping chains on full text (never re-aligns at page boundary; fixed aba OR bab / aa OR a / compound gate oracle tests and deterministic random corpus+AST page-vs-oneshot oracle) with bounded k-way merged ranges and incremental UTF-16 positions, preserving full-file AND/OR/NOT truth and same-start/overlap/multiline boundaries; single-file 1200-hit/limit=10 120-page work evidence: page1 full eval + one-time chain probes, resumed pages evaluator_bytes bounded by page chain scans (<=12 line spans, < full text/2 last, non-growing), generated_hits<=11, utf16_prefix_bytes bounded/non-growing; sparse fixture hot OR rare 257/2570 lines rare head/tail limit=31 resumed evaluator_bytes<=40*hot line len (rare tail never rescanned; counts exclude planner, not timing); no explicit/default origin refs change, total count, relevance or symbol/file pagination; next legacy full-text/symbol/file continuation and completion/count contract |
| #36 | Admission, budgets, latency isolation | Unified overlap evidence + spans-priority budgets + real health/degraded readiness + admission telemetry shipped | Refs row/target/byte budgets, strict HTTP limits, include/span cuts, page-boundary defer; point/refs/spans share one pure overlap evaluator, span is conservative point lower bound with 64-segment/131072-page caps, spans-priority strict 2 MiB total body budget, separate `spans_budget`/`includes_budget` flags, unified `candidate_count` `Some(0/1)` for observed evidence (definition span `Some(1)`/`Some(1)`; point unresolved 0-candidate intentional breaking change), UI `spanState` reads only `spans_truncated`; `/api/v1/health` stays HTTP 200 with `ready=true`/`failed_checks=[]` or `status/readiness=degraded` after checking loaded sqlite, content packs, configured static files (1s disk TTL) and live pool availability, `overloaded` covers permit-taken/active-not-incremented window, and exposes `admission` (`available_permits`, `in_flight_now`, queue timeout/cancel/closed durations, never-started/succeeded/errored/panicked outcomes, monotonic `Instant` timing, lifetime max/histogram caveats, disconnect semantics); non-candidate span status priority `unsupported` over `unresolved` when no resolved/ambiguous segment; #56 HTTP full-text search cooperative execution deadline (`SEARCH_EXECUTION_DEADLINE_MS=5000` from worker execution start, distinct from admission queue timeout; typed `504 search_deadline_exceeded` retryable false, no partial hits; checks before each candidate file and between regex match iterations, single regex/posting eval not preemptible; reuses existing admission started/finished/errored and queue_timeout counters to prove started worker ends and queued unstarted request times out; controlled checkpoint fixture + 1-worker slot recovery/light file request/normal result parity; CLI search and other routes unchanged; capabilities limits.search_execution_deadline_ms); next broader cancellation/disconnect propagation and route budgets |
| #37 | Composable query semantics | Opt-in AST parser + reference evaluator + conservative candidate planner (panic-free + budgeted) shipped | `parse_query_ast` limits/typed errors/golden + `evaluate_query_ast` file-level semantics/oracle; shared AST safety validation extends `EvalError` with node/height/value-byte/invariant/unknown-file typed errors; `Searcher::plan_query_ast_candidates` reuses immutable trigram postings with Exact/Superset/All abstract domain: path branches exact, AND/OR/NOT conservative, short/NOT-text ⇒ normal all-files marker (`files=None`, `full_scan=true`, `budget_hit=false`), candidate superset vs actual evaluator oracle, incremental delete/rewrite hides stale postings via doc_states; planner budget (`plan_query_ast_candidates_with_budget`, default universe/file-regex/OR/duplicate/set budgets) degrades to `files=None + full_scan + budget_hit + degraded_reason` without truncating candidates, pub path has no expect/assert/unwrap; H3/H4 docs/tests corrected (real old-searcher re-plan, no hardcoded test counts, 9-arm abstract matrix, random AST/corpus + fan-out/deep/non-ASCII/multi-gen property tests); library-only, no HTTP/CLI/postings format/query fields changes (see `docs/query-eval.md`); #59 adds opt-in minimal HTTP `GET /api/v1/search/ast` (text/path AST only; no new pagination/semantic fields/UI; reuses parser, `CompiledQueryAst` streaming exact evaluator sharing `eval_expr_on_file`, conservative candidate planner; response `files[{path,hits[{start_byte,end_byte,start_line,start_character,end_line,end_character}]}]` + candidate_files/scanned_files/full_scan/complete/truncated/partial_reason; unsupported fields/patterns typed 400 with stable parser kind + invalid path regex 400; wrong pin typed 409; path-only/negated matches with empty hits; planner budget degradation full-scan fallback still matches independent HTTP oracle without false negatives but complete=false/truncated=true/partial_reason candidate_planner_budget_exhausted; evaluation MAX_AST_SCAN_FILES=10000 + shared 5s deadline starting before parse/compile/planning with checks before/after plan, per file and before every 200 return including after final evaluation / cap early exit (expired invalid query returns typed 504; small scan cap proves complete=false/truncated=true/ast_scan_file_limit_reached; injectable fake-clock no-sleep tests cover finite-candidate and full-scan cap last-evaluation expiry 504 with unexpired controls); bounded work: empty exact candidates return before any files-table query (canary renames files table after load), finite candidates fetch only candidate paths via path_key IN index chunks (EXPLAIN QUERY PLAN non-SCAN), full-scan streams already-loaded immutable snapshot metadata in deterministic (path,id) memory pages without Store::all_files SQL or per-request full sort; 300-file paging/cap test; legacy `/api/v1/search` unchanged; 3 HTTP tests + 2 server AST unit tests + 1 store index test) |
| #38 | Metadata navigation and suggestions | Tree directory index + bounded direct-children pagination + library path-prefix Top-K | Snapshot-shared immutable `PathDirectoryIndex` (depth=1 direct children visits only target dir, 100k build ~77 ms); opt-in `limit`/`cursor` depth=1 pagination via binary search on sorted vectors (page work O(limit+log N); 20k-child fixture max 64 scanned/page vs 20k), `tree1:` cursor bound to snapshot+normalized dir, dirs-first/path ordering, legacy response/depth>1 unchanged, paging concatenation equals full listing, 409 old snapshot pin; #60 library path-prefix Quick Open Top-K (`PathDirectoryIndex::query_path_prefix`/`Searcher::file_path_prefix_top_k`): reuses snapshot-shared immutable sorted path vector, default limit 20/hard cap 100, raw case-sensitive normalized full-path prefix ranked path ascending with `truncated` lookahead and `PathPrefixWork` O(log F+K) path-access counters; deterministic 10k/100k synthetic oracle with duplicate basenames/Unicode/case/16 prefixes × limits 1/7/20/100 and non-linear work check (10k vs 100k sequential equal, probes/access +<=4), real incremental rename old-pin/retained-generation/rollback isolation, explicit basename-only/substring/symbol/recursive-dir/HTTP/UI/new-DB not covered in #60; #74 adds opt-in HTTP raw-prefix keyset cursor `GET /api/v1/files/prefix` (limit default20/max100, cursor binds snapshot pin+prefix+last_path, upper_bound keyset raw case-sensitive starts_with path ascending, truncated=more pages via next_cursor / complete=last page, work binary_search_probes/sequential<=limit+1/paths_accessed/metadata_rows_read=0, typed invalid_cursor/unsupported_cursor_version/snapshot_mismatch/cursor_prefix_mismatch no silent restart, legacy /api/v1/files unchanged; real HTTP oracle+old-pin rename cursor continuation+deep page 300-file and 10k/100k library work comparisons); no recursive pagination/UI/autocomplete; #86 adds xref-index-only exact basename Top-K (`PathDirectoryIndex::query_basename_top_k`, `Searcher::file_basename_top_k`, `BasenameEntry`/`BasenameTopKPage`/`BasenameTopKWork`, `DEFAULT_BASENAME_LIMIT=20`/`MAX_BASENAME_LIMIT=100`/`MAX_BASENAME_BYTES=4096`): Option A adds snapshot-shared pre-sorted `basename_order: HashMap<String, Vec<i64>>` (each bucket sorted by full normalized path byte/UTF-8 lexical order, id tie-break; existing `IncludePathIndex::basename` id-order left untouched); query one exact bucket lookup + at most K+1 candidate reads (one lookahead) and zero query-time path comparisons, truncated iff >K, no total/cursor/pagination/HTTP/CLI/Web/MCP/fuzzy/symbol/substring/full-path changes; exact literal case-sensitive no Unicode normalization `%`/`_`/`*` ordinary chars; rejects empty/NUL/`/`/`\`/>4096-byte query and limit 0/>100; stats add basename_keys/basename_file_links/basename_estimated_heap_bytes (total estimated_heap_bytes includes basename index; build O(F)+Σ n_b log n_b sorting, one i64 link/file + key/Vec/HashMap overhead); immutable per-snapshot/rename old-new isolation; tests `tree_index` +3 (10k/100k deterministic oracle with reverse-id assignment, heavy 2048 vs rare 13 same-name counts, K/K+1 boundaries 7/8/100/101, missing, case/composed-decomposed Unicode/space/literal `%`/`_`/`*`, work counters/equal 10k/100k bounded access ≤K+1, stats/diag; Searcher real snapshot validation/default/limits/path separator/NUL/4096 bytes; real incremental rename old/new/rollback isolation); docs tree-index.md #86 section + benchmark example stats fields; #87 adds HTTP adapter `GET /api/v1/files/basename` over #86 `Searcher::file_basename_top_k` (required loaded `snapshot_id` + literal `basename`, optional strict decimal `limit` default20/max100 no clamp; strict query whitelist only those 3 keys plus one key/value percent-decode+UTF-8 validation without writeback/double decode; unknown/duplicate/malformed/bad limit typed400; library-layer empty/`/`/`\`/NUL/>4096 basename typed400; wrong pin 409 `snapshot_mismatch` never opens/switches index or falls back to CURRENT/worktree; response exactly `snapshot_id`/`basename`/`limit`/`files[{path,lang,size,mtime}]`/`truncated`, no total/cursor/work diagnostics; HEAD explicit 405+`Allow: GET` zero side effects; capabilities endpoint + `features.file_basename_top_k=true` + `limits.basename_limit_default=20`/`basename_limit_max=100`; existing `/api/v1/files` substring and `/api/v1/files/prefix` unchanged; `xref-server --test file_basename` 2 tests (real snapshot oracle parity + strict encoding/limits/pin/HEAD/legacy/caps; 512 same-name route response vs #86 library oracle work `bucket_lookups=1`/`path_comparisons=0`/`candidate_entries_accessed=limit+1` 21/101) and `xref-cli --test file_basename_serve` 2 real TCP `xref serve` tests (real Git fixed A/B generations with rename served under `--snapshot` while CURRENT moves to B/C and worktree dirties, per-generation oracle parity for Chinese/space/case/NFC/NFD/literal `%_*` one-encoding, default/min/max limits, K/K+1, typed errors, legacy routes; HEAD 405+Allow GET empty body + capabilities); docs api-v1 §1/§2.4/§8.2; #88 adds Web-only explicit exact filename search mode in existing search UI (no server changes): option `mode=basename` gated on `features.file_basename_top_k===true` (disabled+hidden otherwise), direct link with disabled capability shows `.basename-unavailable` zero requests/no fallback; sends exactly `snapshot_id`+`basename` once via `encodeURIComponent` (no limit/path/prefix/offset/cursor/budget), preserves literal query without trim/case/Unicode normalization or `%_*` wildcard interpretation; rows `.basename-hit` render full paths in API order, `.basename-truncated` notice with no Load more/pagination, distinct empty/400/409 `snapshot_mismatch`/capability-off states and no fallback; opening results uses response `snapshot_id` captured by `openFile` and explicit `expectedSnapshot`; independent `searchRequestSeq` + captured query/mode/pin/epoch drops stale responses across query/mode/pin/file; `mode=basename` URL startup/share/Back restores input/results; existing Full and File path substring/offset modes unchanged; tests `xref-nav.spec.ts` +6 hermetic and `file-basename-real.e2e.ts` +5 real Git/TCP `xref serve`/Chromium (fixed A/B pins, literal unicode/space/%_ duplicates, truncation 25-file default20, NFC/NFD/case, click/Arrow+Tab+Enter, direct/Back, capability-off, real pin-change 409, delayed responses, Full/File 105-file offset=100 pagination); docs api-v1 §8.2 + web/tests/README; #88 review pin fix: exact filename runSearch now records the captured pre-request requestPin in URL/history (`?q=...&mode=basename&snapshot_id=A`) so new submissions do not erase a pinned history entry, while Full/File/etc. modes keep unpinned existing semantics; pinned exact URL reopened or Back-ed while server serves B takes bootstrap/applyUrlState pinned-unavailable branch with zero exact requests/no B rows/no CURRENT fallback; tests +2 hermetic (139) and +1 real Git/TCP serve/Chromium (18) covering pinned submit Back/Forward, open-result Back same pin, server swap reload+Back and original URL reopen; #89 adds xref-index-only fixed-snapshot basename-prefix Top-K (`PathDirectoryIndex::query_basename_prefix_top_k`, `Searcher::file_basename_prefix_top_k(snapshot_id,prefix,Option<limit>)`, `BasenamePrefixTopKPage { snapshot_id,prefix,limit,entries,truncated,work }`, `BasenamePrefixTopKWork`, `BasenamePrefixQueryError{SnapshotMismatch{requested,loaded},InvalidLimit,InvalidPrefix}`): reuses #86 sorted buckets and adds snapshot-shared `basename_sorted_keys: Vec<String>` sorted UTF-8 bytes (keys cloned once, no path copies, no persistent format; build O(F)+Σ n_b log n_b + K log K), lower-bound binary search on ordered keys then sequential matching-key/bucket walk with K-row + 1-row lookahead (exact K not truncated), ordering basename byte asc then full path byte asc, literal case-sensitive no trim/no normalization `%_*` ordinary, parent-dir prefix negative, shared #86 validation (empty/`/`/`\`/NUL/>4096/limit 1..=100 default20 no clamp) typed errors, explicit pin SnapshotMismatch never falls back CURRENT; independent counters key_lower_bound_probes/matching_keys_visited/candidate_entries_accessed<=K+1/path_comparisons=0; stats add basename_sorted_keys_estimated_heap_bytes (included in total estimated_heap_bytes, estimate not RSS/SLO); tests `tree_index` +3 total 16 (10k/100k fixed deterministic corpus with heavy512/common512keys×2/boundaries/case/NFC-NFD/Chinese/leading-trailing spaces/literal wildcard/parent negative vs full starts_with+sort oracle, counters bounded/nonlinear, local debug diagnostic 10k build~94.8ms keys8964 sorted_keys_heap300923 total_heap2605518, 100k build~1234.8ms keys98964 sorted_keys_heap3270923 total_heap21344644 max_candidate101/max_matching_keys51/probes14→17; Searcher real snapshot validation typed errors/wrong pin; real Git incremental rename A/B/dirty/CURRENT rollback isolation and cross-pin SnapshotMismatch); docs tree-index.md #89 section + benchmark example stats field; #89 review hardening: low-level exact/prefix basename helpers (`PathDirectoryIndex::query_basename_top_k` and `query_basename_prefix_top_k`) narrowed to `pub(crate)` so external callers can only use pinned `Searcher::file_basename_top_k`/`file_basename_prefix_top_k` (two compile_fail doctests lock external impossibility of mixing snapshot metadata); both loops add independent unconditional `K+1` candidate-access cap and stop/return errors on missing metadata instead of skipping/backfilling (`anyhow` for exact helper, typed `BasenamePrefixQueryError::MissingMetadata` for prefix helper); low-level 10k/100k counting tests moved to `src/tree_index.rs` module unit tests, integration tests use Searcher only; added unit hardening test for missing/partial metadata + cap; integration `tree_index` 14 passed, module `tree_index::tests` 3 passed (10k/100k diagnostics), doc compile_fail 2 passed; #90 adds HTTP `GET /api/v1/files/basename-prefix` over pinned #89 `Searcher::file_basename_prefix_top_k` (reuses #87 strict query whitelist `snapshot_id`/`prefix`/`limit` + key/value percent-decode/UTF-8 once/no writeback, strict decimal limit 1..=100 default20 no clamp, prefix once-decoded literal no trim/case/Unicode normalization `%_*` ordinary, parent-dir negative; typed error split by `BasenamePrefixQueryError` variant: InvalidLimit/InvalidPrefix 400 bad_request, SnapshotMismatch 409 snapshot_mismatch via check_snapshot/no fallback/CURRENT, MissingMetadata/internal invariant 500 internal retryable=false not 400/empty; HEAD explicit 405+Allow GET zero side effect; response exactly snapshot_id/prefix/limit/files[{path,lang,size,mtime}]/truncated no work/file_id/total/cursor; capability endpoint + features.file_basename_prefix_top_k=true + limits basename_prefix_limit_default=20/basename_prefix_limit_max=100 keeping old basename fields; adapter only calls pinned Searcher method, no sort/filter/scan; tests `xref-server --test file_basename_prefix` 1 real-router oracle/strict/regression test, `xref-server --lib basename_prefix_error_mapping` 1 helper test incl 500 JSON, `xref-cli --test file_basename_prefix_serve` 2 real Git/TCP `xref serve` tests (A/B rename/dirty/fixed old gen, oracle parity, literal cases, invalid params, HEAD/caps, three old routes regression); docs api-v1 §1/§2.4/§8.3; #91 adds Web-only independent `Filename prefix` mode (`mode=basename-prefix`) in existing search UI (no server changes): own option/capability `features.file_basename_prefix_top_k` (disabled+hidden otherwise; direct deep link shows `.basename-prefix-unavailable` zero requests/no fallback; distinct from #88 exact); submit sends exactly `snapshot_id`+`prefix` once via `encodeURIComponent` (no limit/basename/path/budget, server default K=20), preserves literal prefix (no trim/case/Unicode normalization/wildcard, `+`/space/`%_*` raw), rows `.basename-prefix-hit` full paths API order, `.basename-prefix-truncated` no Load more, `.basename-prefix-empty`, `.basename-prefix-error` 400/409/500 distinct with no fallback; pin history records captured pre-request requestPin (`?q=...&mode=basename-prefix&snapshot_id=A`), other modes unchanged; opening results uses response pin; shared `searchRequestSeq`/captured query/mode/pin/epoch drops stale responses cross basename↔basename-prefix↔full/file/file-open; direct links/Back/Forward/refresh/keyboard follow #88 rules; docs api-v1 §8.3 Web paragraph; tests xref-nav +8 hermetic (147 total: 7 original #91 + reverse cross-mode invalidate) and file-basename-prefix-real.e2e.ts +6 real Git/TCP serve/Chromium (24 total) with A/B fixed gens, #90 HTTP baseline parity, literal cases, K/K+1, capability-off, wrong pin, 409 swap, delayed races, nested base; three deployment bases via test:build-base; #97 adds Web-only Filename prefix input suggestions over #90 (no backend/API change; #91 explicit submit unchanged): gated on capability `features.file_basename_prefix_top_k===true` + search input focused + usable fixed snapshot + valid prefix (non-empty/no `/`/`\`/NUL/UTF-8 <=4096 bytes), 250ms debounce max one request per pause, strict `snapshot_id`+`prefix`+`limit=8` (literal once-encoded prefix, no basename/path/offset/cursor/budget), server-order full paths `.basename-prefix-suggestion` with no local reorder/work/file_id; IME compositionstart cancels pending/invalidates in-flight via independent suggestion sequence, zero requests during composition, compositionend+input coalesce into one request, composing/keyCode229 Enter/arrows ignored; input/mode/snapshot/file/navigation/blur retract suggestions and slow responses dropped; suggestions never call recordState/pushState or bump viewEpoch/detailEpoch/searchRequestSeq and never replace committed results/URL/history; plain Enter still #91 explicit submit (no limit), only active suggestion Enter/click opens via that response's fixed pin, Esc closes without submit, Tab not intercepted, arrows only move active; empty hides list, 409/wrong response pin/500 show passive `.basename-prefix-suggestion-error` without fallback/retry; docs api-v1 §8.3 + web/tests/README; tests xref-nav +9 hermetic (`page.clock` pause + network gates: debounce/limit8/literal/order/no side effects/Esc, capability/unavailable pin zero request, invalid prefix criteria + 4096 boundary, IME pending/in-flight/keys/confirm once, keyboard/click/plain Enter/Tab/Esc, empty/409/wrong pin/500 no fallback/retry, slow response + input/mode/file retraction, in-flight explicit search not invalidated, deep link/non-suggestion Enter/Back) => 163 passed; new `file-basename-prefix-suggestions-real.e2e.ts` 2 real Git/TCP serve/Chromium (A/B fixed generations vs #90 limit=8 full paths/order with duplicates, Chinese/space/literal %, keyboard/click response pin, plain Enter #91, deep link, B isolation + unavailable pin zero requests) and existing `file-basename-prefix-real.e2e.ts` 6 passed; `npm run test:build-base` passed; #97 review P2 fixes: added explicit `viewPinnedSnapshotId`/`viewPinnedSnapshotUnavailable` tracking synchronized by bootstrap/applyUrlState/recordState/showPinnedSnapshotUnavailable and suggestion gate requires effective view pin === loaded pin and no unavailable pinned view (history Back to unavailable old pin sends zero suggestions and never substitutes loaded snapshot_id; Forward restores), and searchInput/results keydown short-circuits include maintained `searchImeComposing` so compositionstart -> composing input -> Enter(isComposing=false/keyCode13) or ArrowDown without compositionend neither submits/writes URL nor moves result focus while compositionend restores suggestions and #91 submit; tests +2 hermetic (history-restored unavailable pin zero request + Forward recovery; searchImeComposing keydown guard + compositionend recovery) => 165 passed, new real e2e 2 + #91 real e2e 6 still passed |
| #39 | Real SCIP C/C++/Java validation | Real scip-clang dual-config + generated-header evidence shipped | Committed C/C++/Java/Kotlin real-producer fixtures; dual compile-config scip-clang fixture (`USE_ALPHA`/`USE_BETA` real compile_commands) same call site resolves to distinct `choose(int)`/`choose(long)` definitions under explicit origins; strict import 3/3 each, golden point/refs, A replace isolation and retained-generation hash covered; generated-header fixture (`tools/scip-fixture-generated/`): deterministic v1/v2 generated headers + fixed `scip-clang 0.4.3`/`clang 18.1.3` artifacts, fixed hashes/command/tool evidence, real generated_value/macro point/refs at shifted header lines, stale v1 artifact strict rejection/non-strict explicit degradation/regenerated v2 recovery, old pinned v1 generation readback; next broader build contexts/relationships |
| #40 | Explicit language/corpus capabilities | Partial | Capability matrix + per-snapshot language counts + TSX + bounded index skip diagnostics + parse-outcome summary (`xref index --json`): `captured_l1_files = captured - captured_l0_only`; mutually exclusive counts priority `parse_failed > parse_degraded > zero_symbols > with_symbols` with `parse_outcome.counts_consistent`, recoverable tree-sitter ERROR counted degraded not failed, legal zero-symbol clean file distinct from failure, counts-only (no paths), non-noop scope classifies L1 facts including facts-cache hits (not a parser-invocation claim; L0-only edit fixture hits=3/misses=0 keeps classification), no-op `parsed_files=0` and all outcome counts 0 while captured denominators stable; next byte diagnostics and new grammars |
| #41 | Evidence-aware relationships | Persisted SCIP relationships with format-22 constraints, merge preservation and fail-closed endpoints | `INDEX_FORMAT=22` embeds `symbol_relationships` UNIQUE `(origin, source_raw, target_raw, four flags)` + `source_file_id NOT NULL ON DELETE CASCADE` in `SCHEMA` (no open_rw patching); loader/GC/import reject format 21 with rebuild guidance, fresh build leaves old generation untouched; duplicate cross-document edges keep one row with deterministic minimum source_file_id; `merge_symbols_batch` remaps relationship endpoints before symbol deletion without losing edges; descriptor/relationship/canonicalization share cross-origin metadata conflict checks and placeholder materialization updates symbol origin; `symbol_file_roles` filters `scheme='l1'` so SCIP ForwardDefinition stays distinct from L1 definitions; import/build canonicalization fail closed with affected edge count + bounded origin/id reasons, import cleanup removes staging on any failure and records repaired count; real Java fixture 6 edges, scoped locals, legacy rebuild/direct-import, strict failure regressions preserved (scip_relationships 15/15); bounded library one-hop relationship query (`Searcher::relationships_one_hop`, explicit snapshot pin + existing symbol handle, Incoming/Outgoing, optional origin, default limit 20/hard cap 100, typed `SnapshotMismatch`/`UnknownSymbol`/`InvalidLimit`, SQL `LIMIT limit+1` on existing source/target indexes with no scan/temp sort, explicit-origin seek via format-22-preserving composite `(source_symbol_id,origin,id)`/`(target_symbol_id,origin,id)` indexes, deterministic id order, truncation flag, stored origin/flags/source file evidence only and no fabricated spans; fanout amplification test 100→100,000 origin-A edges keeps origin-B LIMIT-6 queries at 36 SQLite VM steps and missing-origin at 15 for both directions; old format-22 snapshots missing composite indexes fail closed with typed `MissingOriginIndex` (fresh out-of-place build + original-origin SCIP re-import guidance; no silent slow-path; non-origin queries still work); two-origin duplicate-local replace + old pinned generation covered; see `docs/relationship-query.md`); HTTP bridge (`GET /api/v1/relationships`, explicit required snapshot pin + direction/origin/limit, HTTP-vs-library JSON parity tests, missing pin 400/wrong pin 409/unknown handle 404/bad limit 400/empty 200/truncated 200/two origins, old format-22 missing origin index -> 409 `relationship_origin_index_missing` no silent fallback; raw evidence vs inference documented); no UI/MCP/graph traversal/inferred call edges |
| #42 | Agent-native typed API/CLI/MCP | Point xref JSON CLI + bounded context batch + minimal read-only MCP stdio adapter shipped | `xref search --json` and `xref xref --json` share HTTP shapes; `POST /api/v1/context` batches file window + point xref on one explicit snapshot: missing/wrong Content-Type -> 415 `unsupported_media_type`, bounded 256 KiB/5 s independent body read timeout, fixed 5 s cooperative per-batch deadline -> 200 typed partial `batch_deadline_exceeded` retryable true, independent closed `context-item-error.schema.json`, successful+failed+skipped partition and actual response `response_bytes`, 8 MiB actual source-read budget with per-item cache and explicit `SYMBOL_LOCATIONS_ROW_LIMIT=4096` fail-closed location cap; minimal local read-only MCP stdio adapter `xref mcp --backend http://127.0.0.1:7890` (fixed loopback-only backend, newline JSON-RPC, stdout protocol-only, discovery exposes three tools `openxref_file`/`openxref_xref`/`openxref_refs`, explicit snapshot_id required plus response snapshot check, `structuredContent` carries snapshot_id/requested/provenance/limits/response with exact v1 JSON parity and conservative file/xref truncation flags plus one-page refs pass-through `limit`/`offset`/`cursor`/`origin` preserving complete/truncated/next_cursor/next_offset/evidence_complete/evidence_budget_reached/partial_reason and 200 budget-partial semantics, no auto re-pin or all-page aggregation, cursor ownership errors preserved 400, typed error envelopes + `_meta.http_status`/re-pin hint, real stdio integration test covers UTF-16/no-hit/missing pin/404/old pin after generation switch/refs two-page HTTP parity/cursor ownership/budget partial, no search/graph/remote transport/source execution); #66 context batch adds bounded pinned `refs` first-page item (fields symbol_id + optional limit/origin only; no offset/cursor/batch continuation; data field-equal to GET /api/v1/refs first page incl. evidence/partial/next_cursor/work flags; reuses refs default/max limit clamp 1..1000, per-page row/target/evidence budgets and 256KiB/2MiB byte caps; source-file reads for UTF-16 coordinates charged to shared 8MiB context work budget through per-item cache, full refs item data charged to shared 2MiB response_bytes budget, so multiple refs items cannot bypass work/output budgets; typed batch_limit_exceeded request_work_bytes/response_bytes, item-level not_found/response_too_large isolated, refs page partial preserved in data; existing schema_version=1/top-level fields and item error schema unchanged with additive work.refs_items_ok; 4 HTTP fixture tests cover mixed file/xref/refs route parity, cross-origin filters, dense row-budget partial, multi-refs work/output budget rejection); #76 adds reproducible local MCP workflow benchmark (`tools/bench-mcp-workflow.py` + `tools/test_bench_mcp_workflow.py`, doc `docs/mcp-workflow-benchmark.md`, archived run `docs/data/mcp-workflow-8e12a9d.results.json`): fixed deterministic LF C fixture (8 files, `bench_target` known definition, 11 exact refs across 5 caller paths, page limit 3 -> 4 pages [3,3,3,2], explicit `src/no_hit.c` `unrelated_control` non-hit control); real `xref index` + real `xref serve` + real `xref mcp` stdio JSON-RPC client executes `openxref_file -> openxref_xref -> openxref_refs` following server-issued `next_cursor` verbatim to complete on one pin; independent generator expectations (path/range/UTF-16 order/no duplicates/non-hit) + direct pinned HTTP exact parity on all refs pages checking complete/truncated/next_cursor/next_offset/evidence_complete/evidence_budget_reached/partial_reason + per-ref evidence flags; fixed wrong-pin and second-generation old-pin negative controls all 3 tools typed 409 snapshot_mismatch no response/no fallback/no retry (direct HTTP 409 parity; new-pin positive control); JSON machine-readable fixture/binary/commit/pin/counts/raw bytes definitions (`protocol_reply_bytes` raw stdout JSON-RPC lines incl newline/envelope; `effective_data_bytes` canonical compact `structuredContent.response` JSON)/stage timings separating one-time fixture+index+server+mcp startup and 5 warm repeat raw samples+min/median/max, explicit no cold-cache/SLO claims; timeout/page-limit errors/unfinished results fail non-zero `ok=false`; failure-path hardening after GPT review: Server readiness wait uses one monotonic clock for deadline/loop/remaining probe timeout/sleep and checks deadline again after ready (late ready typed timeout), constructor stops child and closes log handles on every exception path with typed `health_invalid` for non-object health JSON, numeric args (timeout/repeats/page-limit/max-pages) reject nan/inf/nonpositive with strict JSON `invalid_argument` (`allow_nan=False`), `mcp_startup_ms` measured from before spawn through initialize (archived run refreshed); tests include validator negative controls (missing expected ref/duplicate/wrong range/extra), real-binary smoke plus `--max-pages 2` honest failure, and failure regressions (never-ready remaining-budget timeout, ready-after-deadline timeout, HTTP 200 `[]` typed error, strict numeric args) all asserting real sleeping child PID exited and log handles closed; timeout/report serialization hardening: `_as_text` normalizes TimeoutExpired/subprocess stdout/stderr bytes-or-str into JSON-safe text for error details (index/build-info timeouts), final `write_output` strict `allow_nan=False` serialization has minimal valid strict-JSON fallback `report_serialization_failed` if report can never serialize; regression tests cover subprocess partial stdout/stderr then timeout via `main` producing strict JSON `ok=false`/timeout details and fallback serialization for bytes/NaN/object reports; `write_output` returns serialization/write success, `main` exits non-zero on fallback serialization or `--output`/stdout write failures (`report_output_failed` typed report, no Traceback) with subprocess/main regression tests (14 tests total); CI package job runs harness test; no MCP/HTTP feature change, no LLM/public repo/remote transport/batch continuation; next context continuation, broader OpenAPI coverage and broader MCP workflow measurements |
| #43 | Human reading workbench | Workbench focus handoff + directory pagination focus/guards shipped | Refs paging + outline + resizable detail panel + keyboard result focus/move/open/Escape + focus handoff into read-only CodeMirror and Back/explicit return restoration with race/user-focus/IME guards; directory results page detects #38 capability, fetches a bounded first page, exposes keyboard-focusable Load more cursor continuation, guards stale directory/epoch and 409 via epoch + snapshot pin, and retries failures; G4: Load more parks focus on a directory row while a page is in flight (no `<body>` drop on disabled), returns focus to Load more after non-final page, focuses `Retry load more` after failure, hands focus to the first newly loaded row/results container before removing the final-page button so next Tab stays in the directory (including zero-new-row/empty final pages), never steals user-moved focus, and leaves stale-page focus untouched; G1/G2/G3/G5 follow-up: shared cursor guard (repeat/loop/non-advancing/missing cursor explicit + retryable), stable `path+kind` row dedupe, capabilities 404/missing-field legacy path with persistent incomplete notice vs transient 5xx/network explicit Retry without unbounded fallback, deleted two dead snapshot/currentPath guards while keeping epoch+pin+409, `loadingMore` try/finally reset, documented `DIRECTORY_ROW_LIMIT=1000` DOM cap with explicit limit notice and no further requests; `.dir-row` remains native Tab/button navigation and is intentionally not merged into search-result `currentResultRows()`; sidebar tree/search focus unchanged |
| #44 | Cross-project federation | Blocked on #33/#35/#36 | Authorized project catalog + bounded fan-out with snapshot vector |
| #45 | History/blame/diff | Read-only library Git file-history adapter reworked for offline contract | `xref-index::history` `recent_file_history`/`recent_file_history_for_snapshot`: starts from recorded clean snapshot commit + normalized repo-relative path, read-only plumbing only (`--no-optional-locks --literal-pathspecs`, `--`, `GIT_OPTIONAL_LOCKS=0`/no replace objects/no fetch/checkout), all Git commands set `GIT_NO_LAZY_FETCH=1` and require git >=2.45 (upstream v2.45.0 introduced `GIT_NO_LAZY_FETCH`; typed `UnsupportedGitVersion`; fake-git process-boundary test rejects 2.44.0 before any repo command and accepts 2.45.0), strict read-only `config` arg allowlist (`--get`/`--get-all`/fixed promisor pattern/`--type=bool --get-regexp` fixed pattern; write shapes rejected before spawn), `extensions.partialClone` non-empty and `remote.<name>.promisor` Git-boolean-true (explicit false/no/off/0/empty allowed; true/yes/on/1/implicit true rejected) return typed `UnsupportedRepository`, missing tree/ancestor objects map to typed `MissingObject` instead of complete history, real `file://` `--filter=tree:0` partial clone test asserts no fetch (`GIT_TRACE`), pack/`.git` byte-identical, and ordinary missing-tree test; bounded `limit<=100`/`max_commits_scanned<=4096`/`max_output_bytes<=1MiB`, typed `HistoryError` and explicit `HistoryIncompleteReason` (limit/commit scan/output byte/shallow), `renames_followed=false` + boundary note, `.git`/worktree byte-identical test, real temp Git fixtures cover new HEAD/dirty, missing commit/object, shallow, no Git, same filename/literal pathspec, rename boundary, merge metadata; library-only no HTTP/UI/diff/blame/cross-repo/full index prior to #70; #70 adds minimal read-only HTTP `GET /api/v1/file/history` (required explicit snapshot_id + path, optional limit<=100/max_commits_scanned<=4096/max_output_bytes<=1MiB, fixed operator-authorized local repo root from serve/root or immutable manifest fallback, no request repo/commit override; pinned snapshot manifest clean commit drives literal single-file history, no live HEAD/rename follow/blame/diff/UI/cross-project), HTTP response mirrors FileHistory fields + snapshot_id with 200 partial for limit/scan/output cap/shallow, typed mappings 400 invalid/missing pin, 404 PathUnavailable, 409 snapshot_mismatch for stale/wrong pin, 409 snapshot_revision_unavailable dirty/legacy/non-git, 409 history_repository_unavailable/unsupported, 409 history_object_missing, 500 history_git_unsupported; 5 real temp-Git HTTP fixture tests compare pin B->A, pin C->C/A, pin D->D/C/A against independent `git log/show/cat-file` oracle and cover shallow/dirty/legacy/non-git/missing-object/partial-marker/scan-cap/fixed-root/capabilities; #75 adds explicit Web filebar "File history" read-only panel calling existing history API with rendered path+snapshot (no CURRENT/live HEAD fallback), independent panel request token with captured viewEpoch/detailEpoch/path/snapshot (opening/closing does not bump viewEpoch), recorded commit/entries commit+parents+subject+author+times/range/rename-boundary note, distinct loading/zero/complete/partial(complete=false no pagination)/409 unavailable/409 snapshot mismatch/generic failure states preserving readable file, stale response rejection across path/closed panel/Back pinned file; hermetic Playwright states+race tests (106 total suite) and real-server Playwright e2e (`file-history-real.e2e.ts`, unicode+space Git file 2 commits, A/B pinned generations, old pin matches same-pin HTTP item-by-item without commit2 leak, delayed real response race + Back + closed panel) run via `npm run test:ui:real` / CI package job; no blame/diff/history checkout/jump/cursor/new backend API/URL/permalink/keyboard/search change; #77 adds library-only pinned read-only Git blame (`xref-index::history::pinned_file_blame`/`pinned_file_blame_for_snapshot`, `FileBlameOptions` max_lines 200 default/5000 max, max_output_bytes 256KiB/1MiB, timeout_ms 5000/30000, `FileBlame`/`FileBlameLine`/`BlameIncompleteReason`/`BlameError`): clean snapshot manifest recorded git commit only (no live HEAD/worktree/request revision/root), normalized repo-relative path, 1-based closed range, default `git blame --line-porcelain -L start,end <full-commit> -- <path>` (no -M/-C, no source content/commit message/message result; porcelain line_number/commit/source_path verbatim C-unquoted not normalized/original_line), typed InvalidLineRange/LineRangeTooLarge/LineOutOfRange/Invalid options/MalformedOutput + wrapped HistoryError shared protections (`GIT_NO_LAZY_FETCH` git>=2.45 version gate, strict read-only blame args allowlist no --contents/-M/-C/missing--/../abs, partial/promisor bool config rejection via UnsupportedRepository, shallow -> complete=false/truncated=false/ShallowRepository, missing objects/commit/path typed, dirty/legacy/nonGit snapshot rejected); bounded child time + bounded stdout byte read (kill on cap/timeout, 64KiB drained stderr) returns incomplete result complete=false/truncated=true with OutputByteLimitReached/TimeoutReached and only parsed complete records (never complete on truncation); real temp Git fixture A->B modifies partial lines on path `src/中文 空格 file.c`, unpinned C + dirty worktree/untracked unchanged A/B results, single/multi-line A/B compared item-by-item with independent `git blame` oracle, .git/worktree byte-identical; tests cover bad ranges/EOF past start/end/max_lines/options/missing object/shallow/partial/promisor boolean/non-Git/output cap; process-boundary fake-git timeout test kills child preserves parsed line & exact no-M/-C args; version test confirms blame inherits 2.44 rejection/2.45 pass; GPT review hardening: effective `blame.*` config detected via fixed read-only bounded `git config --get-regexp ^blame\.` (same timeout_ms/MAX_REV_PARSE_OUTPUT_BYTES as blame; timeout/truncation typed GitCommand; repo local/worktree/global/system/include/GIT_CONFIG_* env) before blame and rejected typed `BlameError::UnsupportedConfiguration` (covers blame.ignoreRevsFile worktree-resolved empty/filled/missing file states without drift or missing-file GitCommand, plus showRoot/blankBoundary/markUnblamableLines/markIgnoredLines/date/coloring/showEmail and arbitrary future blame.*), partial porcelain parser only accepts records terminated by LF (tab-only/missing-LF cap boundaries return zero complete records; exact LF returns one) with four boundary tests + global/system config test; #77 second review hardening: shared `new_git_command` env_remove `GIT_CONFIG` so legacy single-config selector cannot make read-only config checks (blame.* and partial/promisor) see a different view than blame/history execution; process-level `GIT_CONFIG` empty-file regression covers normal success, configured blame.ignoreRevsFile worktree empty/filled/missing all typed UnsupportedConfiguration, and real `--filter=tree:0` partial clone + extensions.partialClone marker still UnsupportedRepository with no fetch/trace and byte-identical .git for both blame and history; config detection also uses bounded run_git_bounded same timeout/output cap; `run_git_bounded` reader wait grace 500ms detaches reader thread if a descendant holds pipe open (bounded call still returns fail-closed; documented tradeoff/适用场景 in docs); docs `docs/git-blame.md`, no HTTP/Web/MCP/diff/release/history pagination change; #78 adds minimal `GET /api/v1/file/blame` HTTP adapter over #77 library (required snapshot_id/path/start_line/end_line, 1-based closed range, fixed server budgets equal library defaults 200 lines/256KiB/5s not request-tunable; unknown/budget query params incl encoded/repo/root/commit rejected 400 bad_request; reuses loaded reader immutable manifest + authorized history root resolution, admission/spawn_blocking, typed error style; 200 response snapshot_id/recorded_commit/path/start/end/max_lines/max_output_bytes/timeout_ms/ordered lines[] only line_number/commit/source_path/original_line/output_bytes/complete/truncated/shallow/moves_copies_followed=false/attribution_note/incomplete_reasons, no source/author/commit message/cursor; mappings 400 bad_request missing/empty pin/malformed/duplicate/unknown/budget/InvalidPath/InvalidLineRange/LineRangeTooLarge/LineOutOfRange, 404 PathUnavailable, 409 snapshot_mismatch, 409 snapshot_revision_unavailable, 409 history_repository_unavailable, 409 history_repository_unsupported for partial/promisor and UnsupportedConfiguration, 409 history_object_missing, 500 history_git_unsupported/internal; capabilities adds endpoint/limits/features file_blame; 4 real temp Git HTTP tests cover A/B independent pins path `src/中文 空格 file.c` single/multi-line field-by-field library parity, C/live dirty unchanged + git tree untouched, wrong pin, missing/bad params, max_lines/EOF, budget/custom root/repo/commit/unknown params, dirty/legacy/nonGit/root/partial/blame-config/missing-tree errors, shallow 200 partial and 256KiB output-cap 200 partial complete=false/truncated=true; docs api-v1 §4.3/capabilities; GPT review hardening: blame query value strict validation (percent escapes + UTF-8 for all allowed values) before Git without double decode, paired literal-percent/U+FFFD/double-percent/plus positive and malformed-percent/invalid-UTF8 negative tests; no Web/MCP/diff/pagination/large-repo claim; #79 adds toggleable Web file-level File blame panel (no server change): explicit filebar `File blame` button sends one on-demand `GET /api/v1/file/blame` with exactly snapshot_id/path/start_line/end_line from rendered path+pinned snapshot+loaded line window (1-based closed max 200, excludes trailing synthetic empty split line for final newline, no automatic full-file scan/pagination/budget/root/commit), explains loaded vs fetched range, ordered DOM rows text-only line_number/commit/source_path/original_line (no source/author/commit message/links), independent fileBlameToken + captured epoch/detailEpoch/path/pin/loaded-range checks without bumping viewEpoch/detailEpoch on open/close; loading/complete/shallow partial/output-time cap partial separated and coexist while keeping returned lines, snapshot_mismatch distinct from unavailable 400/404/409/500, capability false/invalid loaded range send no request, stale old-path/old-range/old-pin/closed-panel/Back responses dropped, history/xref/symbol/link/keyboard/search preserved; 7 hermetic Playwright tests in xref-nav.spec.ts with request-shape/range/encoding/partial/error/race/no-request assertions and real-server Playwright e2e file-blame-real.e2e.ts (path `src/中文 归属 file.c`, A/B pins, C+dirty unaffected, DOM vs same-pin HTTP item-by-item for A/B) run via test:ui:real/CI package job; no Web pagination/MCP/diff/repository/large-repo claim; #80 adds library-only bounded read-only same-repository pinned single-file text diff (`xref-index::history::pinned_file_diff`/`pinned_file_diff_for_snapshots`, `FileDiffOptions` max_output_bytes default 256KiB/max 1MiB, max_lines default 2000/max 10000, timeout_ms default 5000/max 30000, `FileDiff`/`FileDiffHunk`/`FileDiffLine`/`FileDiffLineKind`/`DiffIncompleteReason`/`DiffError`): snapshot entry requires both manifests clean/kind=git/full `source_revision.commit` via `recorded_commit_from_snapshot`, both recorded `root` paths canonicalize to authorized `repo_root`, no multi-repo `workspace_repositories` block, and both commits verified in that same repo; identity mismatch typed `RepositoryIdentityMismatch`; dirty/legacy/non-Git/missing commit rejected typed; normalized literal repo-relative path only (`GIT_LITERAL_PATHSPECS=1`+`--literal-pathspecs`, brackets/space/unicode tested); fixed `git diff --no-ext-diff --no-textconv --no-color --no-renames --src-prefix=a/ --dst-prefix=b/ -U3 --diff-algorithm=myers <old> <new> -- <path>` exact allowlist (Git 2.53 has no `--no-mnemonic-prefix`; fixed prefixes + rejecting `diff.mnemonicPrefix`/`diff.noprefix` proves no drift; fake-git asserts forbidden flags absent); shared `new_git_command` clears `GIT_EXTERNAL_DIFF`/`GIT_DIFF_OPTS` + `GIT_CONFIG` (fake-git logs every child env); effective config read-only bounded `config --get-regexp ^diff\.` rejects every `diff.*` typed `UnsupportedConfiguration` except `diff.<driver>.textconv` (fully disabled by `--no-textconv`, real test proves missing textconv fails direct git diff while library succeeds; tolerates Git for Windows default `diff.astextplain.textconv`), bounded `config --type=bool --get core.autocrlf` rejects true/input/yes/1 and valueless implicit-true key typed, and bounded `config --get core.eol` rejects any configured key including explicit empty typed, `core.attributesFile` and non-empty `$GIT_DIR/info/attributes` (checked via `rev-parse --git-path info/attributes` metadata) typed rejected; diff child sets `GIT_ATTR_SOURCE=<new-commit>` + wrapper clears inherited `GIT_ATTR_SOURCE` and sets `GIT_ATTR_NOSYSTEM=1` so worktree/HEAD/C `.gitattributes` cannot flip A/B to binary (C commit adds `*.c -diff` and dirty worktree writes `* -diff`; oracle also pins attrs source); only same-path same-mode regular UTF-8 non-NUL text blobs supported (4MiB per-side input cap); additions/deletions/renames/symlinks/mode-only changes/missing-both typed `UnsupportedChange`, NUL/non-UTF-8 typed `NonTextBlob`, git `-diff` binary attribute typed `UnsupportedChange`; same commit/blob explicit `same_blob=true` empty hunks; empty↔non-empty and no-newline markers supported; output old/new hunk ranges + ordered context/deletion/addition/no-newline lines with old/new 1-based line numbers; `run_git_bounded` per bounded child (config probes, ls-tree, two blob reads, diff) with wall time + stdout byte cap + kill + drained 64KiB stderr + 500ms reader grace, plus `max_lines` hunk-granularity cap returning only complete hunks; `complete=false`/`truncated=true`/`OutputByteLimitReached`/`LineLimitReached`/`TimeoutReached` never fake complete or partial hunk; shallow explicit `complete=false`/`truncated=false`/`ShallowRepository`; missing tree/blob/commit typed; real temp Git A→B multi-hunk path `src/中文 空格 file.c` compared hunk-by-hunk with independent direct `git diff` oracle, C+dirty worktree/untracked unchanged, `.git`+worktree byte-identical; `GIT_TRACE` normal/shallow/real `file:// --filter=tree:0` partial clone assert no fetch/git-remote/checkout and repo byte-identical; config/env global/local/legacy `GIT_CONFIG` regression; fake-git 15s sleep timeout test kills child <10s keeps only complete hunk and config-query timeout typed; docs `docs/git-diff.md`, cross-links in `docs/git-history.md`/`docs/git-blame.md`; no HTTP/Web/MCP/history pagination/full-repo diff/rename/copy/UI/release/SLO claim; #80 review hardening: reject configured `core.bigFileThreshold` and non-empty default user attributes files (`$XDG_CONFIG_HOME/git/attributes` or `$HOME/.config/git/attributes`, Windows HOME fallback) plus existing `core.attributesFile`/`$GIT_DIR/info/attributes`, keep pinned new-snapshot `.gitattributes` via `GIT_ATTR_SOURCE`+`GIT_ATTR_NOSYSTEM=1`, tests prove direct git diff flips to binary under each override and library typed rejects/restores; diff parser now computes per-side blob line count/missing trailing LF and requires every expected `\ No newline at end of file` marker after EOF content line (single marker for unchanged no-LF EOF context), discards final hunk on partial truncation if required marker absent/unterminated, full output missing/extra marker is MalformedOutput; real byte-boundary test `no_newline_markers_are_required_for_hunk_completeness_at_byte_caps` covers after-last-content/mid-marker/before-marker-LF (0 hunks truncated) and complete marker termination (1 hunk, 2 markers); #80 second review hardening: replace hand-rolled XDG/HOME attributes path derivation with allowlisted read-only bounded `git var GIT_ATTR_GLOBAL` (exact shape only, reject other var/-l/extra), resolve relative answer against `repo_root` matching `-C repo_root`, non-empty -> typed `UnsupportedConfiguration` key `GIT_ATTR_GLOBAL`, var failure/empty/malformed output fail-closed typed; tests add relative `XDG_CONFIG_HOME=../app-config-rel` and relative `HOME=../home-rel` sibling-repo cases proving direct git diff flips binary while library typed rejects and recovers baseline, plus absolute XDG/HOME and core.bigFileThreshold=1; #80 third review hardening: single-line git output parser (`parse_single_git_output_line`) strips exactly one LF/CRLF terminator without trim/normalization, preserves leading/trailing-space paths (`XDG_CONFIG_HOME=' cfg'` / `'./ cfg'` real repo tests prove direct git diff binary while library typed `GIT_ATTR_GLOBAL` rejects and restores baseline), rejects missing terminator/empty/multiline/non-UTF8 typed, applied to both `git var GIT_ATTR_GLOBAL` and `rev-parse --git-path info/attributes`; unit test `single_line_git_output_preserves_spaces_and_rejects_malformed`; #81 adds minimal HTTP `GET /api/v1/file/diff` over #80 (`crates/xref-server`): operator startup opt-in `--file-diff-old-snapshot <retained-generation>` (`ServerOptions.file_diff_old_snapshot`) loads old retained generation read-only via existing `SearcherPool::open_generation` (holds reader lease; missing/incompatible fails startup without touching CURRENT), new = serving snapshot (CURRENT or `--snapshot`), pair pins + immutable manifests captured at startup and never re-read from CURRENT; request requires old_snapshot_id/new_snapshot_id/path with strict query key+value percent-decode/UTF-8 validation (whitelist only these 3, reject unknown/budget/root/commit incl percent-encoded names, duplicates/malformed/invalid UTF-8 400, no double decode), exact per-side pin match (swapped/unknown/mismatch typed 409 snapshot_mismatch), fixed `FileDiffOptions::default()` budgets (3 context/262144 bytes/2000 lines/5000ms, no request knobs), thin call only to `pinned_file_diff_for_snapshots` through `run()` admission+spawn_blocking, response echoes actual old/new pins + library hunk/line/complete/truncated/shallow/incomplete_reasons/diff_note fields, partial budgets return 200 partial never complete, typed mappings (`file_diff_unavailable` 409 unconfigured + capabilities `features.file_diff=false` while existing file/history/blame work; `file_diff_repository_identity_mismatch`/`file_diff_unsupported_change`/`file_diff_non_text_blob`/`file_diff_input_too_large` 409; existing snapshot_revision_unavailable/history_repository_unavailable/history_repository_unsupported/history_object_missing/history_git_unsupported; error.schema.json enum updated); capabilities add diff limits/feature; docs api-v1 §4.4 + git-diff/README; tests `xref-server --test file_diff` 6 real temp Git HTTP router cases (A→B unicode/space path field-by-field library parity, same blob/no-newline, unpinned C + dirty worktree + CURRENT move no drift, unconfigured unavailable + existing routes, strict query/pin errors, change/nontext/config/identity errors, dirty/legacy/non-git/missing blob, real line-cap/output-cap/shallow partial), `--test file_diff_query_encoding` 1 (literal percent/U+FFFD/double-percent/plus positive + encoded/malformed/duplicate/UTF8 negatives), `xref-cli --test file_diff_serve` 5 real `xref serve` process+TCP+gc-plan tests (default CURRENT new + old pair both hold leases visible in gc-plan and survive CURRENT advance to C, explicit `--snapshot B` positive control both leased, process exit releases active leases, diff-disabled serve creates no `.reader-leases`, missing old generation startup failure releases temporary new lease, blocked `.reader-leases` path makes diff-enabled startup fail-closed while diff-disabled serve still starts); no Web/MCP/history pagination/arbitrary revision/client pair selection/hot switch/cross-repo/full-repo diff/release; #81 review hardening: `SearcherPool::open_generation_with_required_lease` + `open_current_with_required_lease` (resolve CURRENT once then load that actual generation with required lease, no second CURRENT read) used for both old and new ends only when file diff pair enabled, fail-closed if either lease unavailable, diff-disabled existing startup/lease behavior unchanged; docs api-v1 §4.4 lease lifecycle updated; #82 adds Web file-reading minimal read-only text diff panel over #81 fixed pair: server capabilities only extension optional read-only `file_diff_pair: {old_snapshot_id, new_snapshot_id}` (IDs only, omitted when disabled; no route/startup/budget/lease change); `web/src/main.ts` filebar `File diff` button + panel gated on `features.file_diff=true` + non-empty pair + loaded `snapshotId == pair.new_snapshot_id` (otherwise typed `diff_capability_unavailable`/`diff_snapshot_not_pair_new`, zero request); explicit click sends exactly one GET `/api/v1/file/diff` with only `old_snapshot_id`/`new_snapshot_id`/`path` (`encodeURIComponent`, no auto snapshot_id/budget/root/commit, no retry/pin fabrication); shows old→new pins/commits/fixed budget and ordered hunks old/new ranges/header + per-line old/new line numbers/markers/plain-text content via textContent (no innerHTML; `<`/`&`/`img` rendered as text); distinguishes same blob, no complete hunks, complete, partial with `incomplete_reasons` separated cap (output/line/time) vs shallow (can coexist, returned hunks kept), typed 409 titles/data-error-code for snapshot_mismatch/file_diff_unavailable/file_diff_repository_identity_mismatch/file_diff_unsupported_change/file_diff_non_text_blob/file_diff_input_too_large + 400/500 never fake complete; own `fileDiffToken` + captured viewEpoch/detailEpoch/path/snapshot/both pins, stale responses dropped on file switch/close/Back/other panel; mutually exclusive with history/blame and included in xref/include guards without bumping viewEpoch/detailEpoch; CSS styles; tests `web/tests/xref-nav.spec.ts` 6 new hermetic cases (explicit pair/path/3-key request/DOM hunks/full safe text/mutual exclusion, same/no-hunk/partial reasons, typed 409/preconditions zero request, delayed switch+Back, close pending, history-open pending) full 120 passed; new `web/tests/file-diff-real.e2e.ts` 3 real serve+browser cases (enabled A/B unicode/space/literal-% path DOM vs same-pair HTTP field/item parity + source `<img>&` text safe + dirty worktree ignored + history/blame regression; same blob + real 409 unsupported_change + real shallow partial; unconfigured zero request + capabilities pair omitted) added to `playwright.real.config.ts`; docs api-v1 §2.4/§4.4, web/tests/README.md; no jump/edit/two-column/history pagination/MCP/full-repo diff/client revision/release; #83 adds xref-index-only fixed-snapshot paged single-literal-path file-history sessions (`open_file_history_session`/`open_file_history_session_for_snapshot`, `FileHistorySession`, `FileHistoryPage`, `FileHistorySessionOptions`, `DEFAULT_HISTORY_PAGE_SIZE=20`/`MAX_HISTORY_PAGE_SIZE=100`, invalid page size returns existing typed `HistoryError::InvalidLimit`): session open once validates reuse #68/#70 clean single-repo manifest commit/literal path/normalized options/Git>=2.45/single worktree top-level/non-partial/promisor with full read-only allowlist and captures bounded ancestor sequence (`rev-list --max-count=max_commits_scanned+1`, store <=max ids + hidden-ancestry flag, no result prefetch); `next_page(page_size 1..=100)` validates before Git and scans only unseen commits in fixed order via reused `diff-tree --root -m --name-only -z -- <path>` (merge parent semantics, literal pathspec, rename not followed), only hits fetch raw `cat-file commit`; independent in-process opaque session (no Serialize/disk/URL/HTTP/CLI/Web/MCP), no HEAD/CURRENT/worktree re-anchor; session-cumulative `max_commits_scanned` (non-hits consume budget; bounded sequence never re-run `rev-list`/never re-query inspected commits) and cumulative `max_output_bytes` (serialized entry JSON sum; first over-cap entry excluded and session terminates, 1-byte cap empty partial never complete; terminal repeat idempotent empty with no Git spawn); page fields recorded_commit/path/page_size/max_commits_scanned/max_output_bytes/entries/commits_scanned/output_bytes/has_next/range_exhausted/complete/truncated/shallow/renames_followed=false/rename_boundary_note/incomplete_reasons with separate `has_next` (unseen bounded commits remain) vs `range_exhausted` (fixed bounded range inspected), `complete=range_exhausted && reasons empty`, `truncated` only cap reasons (scan/output), ordered reasons commit_scan_limit_reached/output_byte_limit_reached/shallow_repository can coexist, shallow partial on every page and final never complete, sparse/no-hit/empty pages normal without budget reset, exact page-end full+exhausted distinction; typed rejection InvalidLimit(page_size)/InvalidCommitScanCap/InvalidOutputByteCap/InvalidCommitId/InvalidPath/NotGitRepository/SnapshotRevisionUnavailable dirty-legacy-nonGit/UnsupportedRepository/CommitUnavailable/PathUnavailable/MissingObject at open and mid-page; existing recent_file_history and HTTP unchanged; tests new `git_history_paged.rs` 8 real temp Git fixture cases (multi-page-size oracle parity with prelude empty terminal page and exact-end page, merge order/parents, cumulative scan cap before/at/after across small pages incl empty partial/head-hit page1-not-partial-page2-partial, cumulative output cap 1/2/3 sizes/exact/1-byte empty partial/terminal idempotent, shallow every-page partial never complete, HEAD advance+dirty+untracked+new CURRENT no re-anchor and .git/worktree byte-identical, rename boundary + a[1].txt/-dash.txt/unicode-space-% literal paths, invalid inputs/dirty/legacy/non-Git/partial marker/missing ancestor open/missing object mid-page) and single-process `git_history_paged_trace.rs` 1 GIT_TRACE case proving one rev-list only, each commit diff-tree exactly once across pages, only hit commits cat-file commit once, non-hits never metadata-read, page2+ no re-query of inspected commits, terminal repeat zero Git spawn, no fetch/remote/HEAD/status/checkout and repo/worktree byte-identical; docs git-history.md #83 contract/tests; no HTTP/MCP/Web/persistent cursor/cross-repo/rename-follow/unlimited-history; #83 review hardening (GPT two real-repo counterexamples): mid-page Git/object error now permanently poisons FileHistorySession with stored typed error (failing page entries discarded, consumed commits_scanned/output_bytes not rolled back and documented consumed-not-delivered, later calls return same error without Git spawn even if object restored or page_size invalid, never success/complete; fresh session required) tested by failed_session_is_permanently_poisoned_after_missing_object_mid_page; open now canonicalizes verified repo root once and stores/uses absolute root for all open/page git -C calls independent of caller CWD tested by independent-child-process relative_repo_root_is_bound_at_open_across_cwd_changes_in_child_process; pinned_file_blame*/pinned_file_diff* audited (no retained repo_root object, single-call only, unchanged; recorded in docs git-history); existing GIT_TRACE constraints preserved; docs git-history.md updated; #84 adds loopback-opt-in paged history HTTP adapter `GET /api/v1/file/history/pages` (separate route; existing one-shot `/api/v1/file/history` untouched): CLI explicit `--file-history-pages` + serve enforces loopback bind (non-loopback startup fails), programmatic `router_with_workers_and_file_history_pages(..., Some(FileHistoryPagesOptions))` equivalent opt-in; default disabled 409 `file_history_pages_unavailable` + capabilities `features.file_history_pages=false`, capabilities adds endpoint/limits `history_pages_page_size_default=20`/`max=100`/`max_active_sessions=32`/`idle_timeout_ms=300000`/`max_lifetime_ms=1800000`/`commit_scan_limit=256`/`output_bytes_limit=262144` (effective options reported); strict query whitelist + percent/UTF-8 validation: initial only `snapshot_id`/`path`/`page_size` (1..=100 default20, strict digits, no clamp), continuation only `page_token` (token combined with any other param 400), unknown/duplicate/budget/limit/max_*/root/repo/commit/revision/cursor 400, no double decode/writeback; #83 library reused via `open_file_history_session_for_snapshot` with fixed server budgets and original loaded snapshot/root/path pin (no HEAD/CURRENT/worktree/request root), response preserves all #83 fields (`has_next`/`range_exhausted`/`complete`/`truncated`/`shallow`/`incomplete_reasons` coexisting, consumed commits_scanned/output_bytes) plus `next_page_token` string-iff-has_next else null; opaque token = process-random 128-bit session id + position seq + 256-bit keyed blake3 MAC over sid/seq/snapshot_id/path, process-memory-only sessions (no persistence/disk/URL), continuation checks token syntax/known session/loaded snapshot/session snapshot+path MAC/next seq -> invalid syntax 400 invalid_page_token, tampered/mismatched binding 409 file_history_page_mismatch, unknown/expired/terminal/failed/restarted 410 file_history_page_unavailable, no reopen/fallback; per-session mutex held only for its next_page Git work (global store mutex only map lookup/insert/remove/purge), all requests through run() admission+spawn_blocking; single-use page-position token semantics documented: concurrent/duplicate same token at most one 200 consumes page, others 409 file_history_page_conflict (or 410 if terminal cleaned), no double consumption/lost page; terminal (`has_next=false` complete/shallow/scan/output cap), #83 mid-page failure mapped typed e.g. 409 history_object_missing and session removed/no empty success, lazy expiry from injectable clock; finite max_active 32 incl pending reservations -> deterministic 429 file_history_pages_capacity_reached retryable=false, idle 300s/max lifetime 1800s lazy purge; error schema enum adds new codes; docs api-v1 §2.4/§4.2/§4.5, docs/git-history.md, README serve example; tests `xref-server --test file_history_pages` 6 real temp Git router cases (disabled/opt-in/capabilities/strict encoding+token tamper/unknown/duplicate/terminal, page_size1/3/4 exact field parity with #83 fixed SHA library + oracle entries + CURRENT move/new generation/dirty worktree old pin + stale token conflict/terminal 410, scan cap/output cap/shallow partial + cleanup, mid-page missing object typed failure+cleanup+no empty success, fake-clock expiry/capacity/idle/lifetime/terminal slot cleanup, concurrent same-token 1x200+1x409 no lost/duplicate page), `xref-cli --test file_history_pages_serve` 2 real TCP serve tests (non-loopback startup failure + default disabled + one-shot 200 + loopback opt-in capabilities, real Chinese/space/literal-% path page_size1 4-page exact library parity + CURRENT move/new generation/dirty worktree + multi page_size3 parity + GIT_TRACE one rev-list/each commit diff-tree once/hit cat-file commit once/no fetch or HEAD + one-shot regression + wrong pin 409 + restart old active token 410 and fresh new-pin session), existing file_history 5 regression; no Web/MCP/directory history/client old generation load/full history/Git logic rewrite; #84 GPT review hardening: new route explicitly rejects HEAD with 405 + Allow: GET via dedicated zero-side-effect handler on MethodRouter (`get(...).head(...)`), preventing axum automatic HEAD-to-GET fallback from executing stateful handler/open session/reserve capacity/advance next_seq/consume page_token/run Git with stripped body; only new route changed (one-shot history/blame/diff unchanged); docs api-v1 §4.5 HTTP method semantics; server test `file_history_pages_head_is_405_allow_get_without_side_effects_over_real_tcp` 7th real TCP test (max_active_sessions=1, initial HEAD 405+Allow GET then GET 200 not 429, full-capacity HEAD still 405 not 429, live continuation HEAD 405 then same-token GET page2 + complete traversal matches fixed-SHA oracle) and CLI real TCP test `cli_serve_file_history_pages_head_is_405_allow_get_without_consuming_page` 3rd `xref serve` test (initial HEAD+GET, continuation HEAD then same token page2 exact library parity through terminal); #85 adds Web file-history panel Load more over #84 pages route (Web-only, no server/API/listener/budget/access changes): capability gate `features.file_history_pages===true` AND rendered file snapshot===current pin else existing #75 one-shot fallback; no history request until explicit File history click; first request exactly `snapshot_id`+`path` (page_size omitted server default20, no budget/root/commit), each Load more click exactly one `?page_token=` request (no auto-scan; independent `fileHistoryPageToken` + panelToken/viewEpoch/detailEpoch/path/snapshot/token validation; stale successes/errors dropped across file switch/snapshot/close+same-path reopen/Back/other panels; reopened same path new identity never reuses old token; no URL/title changes); in-flight guard + disabled button ignores duplicate/double clicks; entries preserved/appended in server order no reorder/dedupe; response snapshot/path mismatch treated snapshot_mismatch; states empty first page `.file-history-empty` / page empty `.file-history-page-empty` retaining entries / complete `.file-history-complete` / partial `.file-history-partial` with separate `.file-history-partial-scan`/`-bytes`/`-shallow` coexisting and Load more retained when has_next / typed 409 file_history_page_conflict|mismatch|pages_unavailable|snapshot_mismatch, 410 file_history_page_unavailable, 400 invalid_page_token, generic/network `.file-history-page-error` data-error-code distinct titles; failures preserve entries, never auto-retry same token or mix sessions, expose explicit `.file-history-restart` replacing from fresh first-page request; existing #75 fallback/blame/diff/search/permalink/keyboard/links preserved; CSS controls/partial styles; tests `web/tests/xref-nav.spec.ts` 7 new hermetic (strict #84 query shape + 3 synchronous clicks single continuation + order + empty terminal complete; pages capability false legacy fallback; scan/byte/shallow partial coexist with retained entries; 409 conflict/mismatch/unavailable/410/400/500 typed + no auto-retry + restart first-page replacement; delayed page2 dropped after switch file+Back; close/reopen same path drops delayed old success and uses fresh token; delayed old error cannot overwrite reopened panel) full 127 passed; new `web/tests/file-history-pages-real.e2e.ts` 4 real serve+Chromium tests added to `playwright.real.config.ts` (real Git 40 hits+prelude path `src/中文 空格%字面 file.c` page rows exact Git log/HTTP baseline via 20+20+empty terminal pages with triple-click single request and complete=true; real shallow repo explicit shallow partial + pages-disabled legacy one-shot 20 rows/no pagination/zero pages requests; delayed real continuation response dropped across switch to other file, Back, and same-path close/reopen then new session loads 40; real server restart 410 unavailable preserves 20 entries/no auto-retry and explicit Restart loads fresh session); docs api-v1 §4.5 Web section + web/tests/README.md; no Web history pagination jump/source navigation, directory/cross-repo history, blame/diff changes, server/API/listener/budget/access changes, or release; #85 GPT review hardening: same-file/same-pin in-panel Restart now starts fresh page-history identity while preserving old entries/readable list through restart loading and restart failure (status `.file-history-restart-loading`, updated error + Restart available again, old token cleared never continued), atomic whole-list replace only after successful fresh first page (no append/duplicate); navigation cross-file/cross-pin/close-reopen/Back still drops old list immediately; Load more in-flight uses `aria-disabled`/`aria-busy` instead of native disabled so focused pagination control stays focusable and in-flight Enter/click ignored; rebuild restores focus to new Load more only if focus was on old pagination entry, terminal/error focus moves inside panel (status or Restart) not body, moved focus before response never stolen; tests add `file history pages restart failure keeps old entries and only success replaces atomically`, `file history pages keyboard Enter keeps focus on pagination and terminal state`, `history page focus moved elsewhere is not stolen and errors keep focus in panel` (hermetic 130 passed) plus real e2e strengthened (Enter terminal focus inside panel; cross-file pre-release old-list-gone assert; first Restart intercepted 500 preserves 20 entries/error then second Restart fresh session); docs api-v1 §4.5/README updated; #85 GPT second review hardening: `openFileHistory` same path/snapshot/epoch/detail in-flight guard now also includes `activeFileHistoryPageSession?.restarting` (unified loading/loadMore inFlight/restarting) so repeated File history clicks during held in-panel Restart are ignored without rebuilding panel/clearing old 20 rows/sending second first-page request/bumping identity; Restart keeps nextToken=null and hides Load more; navigation close/reopen/cross-file/cross-pin/Back still rebuilds/discards normally; tests add `history restart in-flight ignores repeated File history clicks and replaces once` (hermetic 131 passed: held Restart + double filebar click -> initial request count stays, old 20 rows/loading remain, release success replaces once 20 new rows no duplicates; close/reopen and cross-file rebuild normal) and real e2e 410 test holds first intercepted Restart failure while double filebar click yields zero extra first-page request and keeps 20 rows/loading; docs updated; #92 adds xref-index-only fixed-snapshot single-directory first-parent history query (`directory_first_parent_history`/`directory_first_parent_history_for_snapshot`, `DirectoryHistoryOptions` max_commits_scanned default256/max4096 + max_output_bytes default256KiB/max1MiB, `DirectoryHistory`, `DIRECTORY_RENAME_BOUNDARY_NOTE`; no HTTP/Web/MCP/pagination/cross-project/full ancestry graph/directory rename tracking/history full-text index/persistent format/#70/#83 protocol change): entry explicit full recorded commit or clean single-repo manifest source_revision (`InvalidCommitId`/`CommitUnavailable`/`SnapshotRevisionUnavailable` dirty/legacy/non-Git/wrong pin; Git>=2.45/top-level/partial-promisor/read-only/`GIT_CONFIG`/no lazy fetch/`GIT_LITERAL_PATHSPECS`/no checkout/fetch/CURRENT/dirty reuse), non-root normalized literal repo-relative directory path must exist and be Git tree at anchor (`DirectoryUnavailable` reason missing vs non-tree; `InvalidPath`; Chinese/space/literal `%_[]`; no prefix hit `src/a` vs `src/ab`); one bounded `rev-list --first-parent --max-count=max+1 <full-commit>` fixed-shape allowlist (also tightened fixed shapes for rev-parse/ls-tree/rev-list, rejecting arbitrary flags/non-full commits/bad max), per-commit same-literal-path tree OID via fixed-shape `ls-tree -z <full-commit> -- <path>` with cached parent lookups (<= commits_scanned+1 tree lookups; no blob read/no per-file diff), compare against first parent tree OID: tree add/recursive change/delete records commit once, real root compares against no-directory, merge records once iff first-parent tree changed, side-branch commits not listed, rename treated as same-path delete/add not followed, non-tree entries treated as no directory tree; metadata only for matched commits via raw `cat-file commit` reused `FileHistoryEntry` (no diff); shallow repo always partial `shallow=true`/`shallow_repository`/`complete=false` and shallow boundary with unavailable first parent never root-compared or fabricated, missing objects typed `MissingObject` never empty history; independent budgets consumed per inspected commit (hits and non-hits) and serialized entry bytes (first over-cap entry excluded, no further scan; 1-byte empty partial not complete), no result limit; result `has_next`/`range_exhausted`/`complete` #83-style tri-state (`has_next` true only when output cap leaves uninspected commits in bounded window/no paging call; `range_exhausted` all bounded commits inspected and no older ancestry cut by scan cap; `complete = range_exhausted && reasons empty`; `truncated` cap reasons only; ordered coexist reasons commit_scan_limit_reached/output_byte_limit_reached/shallow_repository; `has_next && range_exhausted` impossible; scan cap/output-at-window-end/shallow never complete), result fields recorded_commit/path/max_commits_scanned/max_output_bytes/entries/commits_scanned/output_bytes/has_next/range_exhausted/complete/truncated/shallow/renames_followed=false/rename_boundary_note/incomplete_reasons; tests new `git_directory_history.rs` 6 real temp Git (independent `rev-list --first-parent` + per-commit target tree OID/`git show` metadata oracle parity incl recursive subdir, same-prefix sibling, delete/recreate, merge target change/no-change, literal Chinese/space/`%_[]`, root/type transitions, rename not followed, A/B fixed manifests + later C/dirty/untracked no leak + repo/worktree bytes unchanged, shallow boundary/anchor/coexist reasons never complete no root fabrication, scan/output/tiny/coexist/single-root budget partial, missing parent commit/root tree typed MissingObject, invalid options/commits/paths types/dirty/legacy/wrong pin/non-Git/partial marker typed) and `git_directory_history_trace.rs` 1 GIT_TRACE (one first-parent bounded rev-list, ls-tree <= commits_scanned+1 exact for truncated, metadata only hits, zero diff-tree/diff/blame/blob/fetch/checkout/status, repo/worktree byte-identical); regressions `git_history` 9/`git_history_paged` 10/`git_history_paged_trace` 1/history unit 6 plus blame/diff; docs git-history.md #92 section; #92 review hardening: last first-parent item now classified from its own commit-object parent header instead of repo-wide shallow (real root recorded even when repo globally shallow due to side-branch depth-1 shallow marker; scan-cap cutoff not classified; true shallow boundary with unavailable first parent still skipped); distinct directly compared tree OIDs (anchor, parents, scan lookahead) verified locally as tree objects via bounded fixed-shape `cat-file -t` (missing typed `MissingObject { object = tree_oid }`, never fake complete; absent/non-tree path stays normal None; `cat-file` whitelist tightened to `-t|commit|blob <full-oid>`); tests +2 in `git_directory_history.rs` (mixed shallow complete main chain returns [head,second,root], true main boundary skipped; deleted direct target tree object typed MissingObject vs absent-at-root normal complete) => directory suite 8 + trace 1; trace asserts bounded distinct tree type checks; all 20 single-file/paged regression + 6 unit; #93 adds minimal read-only `GET /api/v1/directory/history` thin HTTP adapter over #92 `directory_first_parent_history_for_snapshot` (no change to #70 one-shot/#84 pages/other APIs or Web/pagination/cross-project/rename-follow): strict query whitelist only `snapshot_id`/`path` + optional strict decimal `max_commits_scanned` (default256/max4096) and `max_output_bytes` (default262144/max1048576), keys/values validated once percent-decode+UTF-8 without writeback/second decode, unknown/duplicate(encoded)/malformed/missing/empty/invalid paths typed 400 (`bad_request`), budgets never clamped (0/over max/signed/fractional/non-digit/empty/overflow 400), validation before admission/run/Git; fixed pin from loaded immutable manifest `source_revision` (`check_snapshot` wrong/old pin 409 `snapshot_mismatch` no reader switch/CURRENT fallback), authorized root reuses #70 fixed `--root`/manifest fallback/no-root 409 `history_repository_unavailable`, partial/promisor 409 `history_repository_unsupported`, dirty/legacy/nonGit 409 `snapshot_revision_unavailable`, `DirectoryUnavailable` missing/non-tree 404 `not_found`, `CommitUnavailable`/`MissingObject` (incl missing direct tree OID) 409 `history_object_missing`, Git<2.45 500 `history_git_unsupported`, inner `MalformedCommit`/`GitCommand` 500 `internal` (never 200 empty); response echoes `snapshot_id`/`recorded_commit`/`path`/max budgets/entries (existing FileHistoryEntry metadata)/commits_scanned/output_bytes/`has_next`/`range_exhausted`/`complete`/`truncated`/`shallow`/`renames_followed=false`/`rename_boundary_note`/`incomplete_reasons` unchanged, no next_page_token/cursor/root; HEAD explicit 405+Allow GET zero side effects/no admission/Git; capabilities add endpoint/independent `features.directory_history=true` + limits `directory_history_commit_scan_default=256/max=4096`/`directory_history_output_bytes_default=262144/max=1048576` keeping #70/#84/other fields; tests new `xref-server --test directory_history` 3 real Git HTTP router tests (A/B/C pinned gen + later C/dirty/untracked, first-parent merge, delete/recreate, Chinese/space/% literal path, exact #92 oracle parity + independent Git rev-list/tree OID oracle, scan/output/combined partials, wrong pin, strict query/encoding/budget negatives, path/type/dirty/non-Git/partial/missing-tree 400/404/409 controls, HEAD 405+Allow GET zero work on non-Git root, capabilities + #70/#84 regression) + server unit `directory_history_error_mapping_splits_400_404_409_and_5xx` + `xref-cli --test directory_history_serve` 2 real TCP `xref serve` tests (retained `--snapshot B` and CURRENT C servers exact #92 oracle parity, budgets, wrong pin/params, HEAD 405+Allow GET zero work, dirty non-leak, #70/#84 regression; shallow partial incl budget+shallow reasons, missing target tree 409 vs sibling 200 positive control, HEAD zero work); docs api-v1 §2.4/§4.6 + git-history.md; #94 adds Web-only non-root explicit read-only directory history panel over #93 `GET /api/v1/directory/history` (no changes to directory browsing/pagination, file history #75/#85, backend API/URL/history stack; no pagination/jump old version/blame/diff/rename/cross-project): independent `features.directory_history===true` capability gates `.directory-history-open` entry in non-root directory view (root and missing capability render no entry, browse/open/refresh/focus adds zero requests); explicit click captures rendered path/pinned snapshot and sends exactly `snapshot_id`+`path` once via `encodeURIComponent` (no budgets/limit/cursor/next_page_token/repo/root/commit), validates response path/snapshot_id as `snapshot_mismatch` with no fallback/retry; panel in xref beside intact directory rows, ordered first-parent entries metadata + anchored recorded commit as plain `textContent` (innerHTML remains 0), separate coexisting shallow/scan/output partial reasons, empty partial never shown as empty history, no Load more for `has_next`, explicit 404 not_found/history_object_missing/snapshot_mismatch errors (`data-error-code`/`data-http-status`) without clearing directory rows; independent `directoryHistoryToken` + captured viewEpoch/detailEpoch/path/snapshot invalidates late responses after close/directory switch/file open/Back-Forward (no URL rewrite/focus steal; close returns focus to entry); tests web `xref-nav.spec.ts` +6 hermetic (153 total) and new `web/tests/directory-history-real.e2e.ts` 4 real Git/TCP `xref serve`/Chromium (retained A/B exact same-pin #93 JSON DOM item-by-item parity with Chinese/space/literal `%` path and later C/dirty excluded; simulated shallow/scan/output/combined/empty partial/errors plus capability/root/browse zero-request controls; delayed close/switch/file-open/Back-Forward races; file-history/directory pagination smoke), `web/playwright.real.config.ts`, `web/tests/README.md`; docs api-v1 §4.6 Web paragraph + git-history.md; #94 review fix: derive directory-history identity with `trim_matches('/')` equivalent (strip all leading/trailing slashes, never spaces/URL decode) used identically for entry visibility (empty/root hidden zero request), request `path`, and response path validation while preserving raw `dir` URL; tests add hermetic slash-alias/space/no-URL-rewrite case (`/`, `/src`, `src/`, `//src//`, `//src/中文 空格%目录//`, `" src"`, `"/ src /"`; root `/` zero entry/requests) and real e2e retained-B alias URL checks => 154 hermetic + 4 real e2e; #95 adds xref-index-only process-local paged directory first-parent history over #92 (`open_directory_history_session`/`open_directory_history_session_for_snapshot`, `DirectoryHistorySession`, `DirectoryHistorySessionOptions` alias of `DirectoryHistoryOptions` max_commits_scanned 256/4096 + max_output_bytes 256KiB/1MiB cumulative, `DirectoryHistoryPage`, `DEFAULT/MAX_DIRECTORY_HISTORY_PAGE_SIZE=20/100`; not Serialize/persisted/URL/HTTP/CLI/Web/MCP; no change to #92 single-shot or #70/#83 protocols): open validates options/commit/literal path/Git>=2.45/single top-level/partial-promisor, canonicalizes and stores absolute authorized root once working across later CWD changes, verifies anchor directory/tree objects, captures bounded first-parent sequence with exactly one `rev-list --first-parent --max-count=max+1` (stores max+1 lookahead for last-item parent comparison; scan cap still detected via extra ancestry); `next_page(page_size)` validates 1..=100 before Git (invalid wrapped InvalidLimit), stops unconditionally when entries.len()==page_size (no speculative next candidate; output-cap failure stops), inspects only uninspected commits with cached per-commit `ls-tree` tree OIDs (each commit ≤1 lookup, cached parent/lookahead reused across pages, never re-runs rev-list/rereads HEAD/CURRENT/worktree), distinct compared tree OIDs verified locally via fixed-shape `cat-file -t` (missing typed MissingObject, no recursive subtree/blob/fetch), metadata only for hits (last commit reads parent header once and reuses if hit), order/metadata identical to #92 minus diff; session-cumulative commits_scanned/output_bytes never reset by page size; #83 tri-state has_next (uninspected commits remain, output cap not triggered, empty sparse page possible)/range_exhausted (bounded window inspected and no older ancestry cut)/complete=range_exhausted&&reasons empty, truncated only scan/output caps, ordered reasons commit_scan_limit_reached/output_byte_limit_reached/shallow_repository coexist, shallow every page partial, real root vs boundary classified by commit parent header even in mixed shallow repo, scan cap cutoff not classified, terminal repeats idempotent empty with no Git calls, 1-byte cap empty partial never complete; Git/object errors permanently poison session (stored typed DirectoryHistoryError returned for every later next_page without Git even invalid page_size/restored objects, prior consumed counters not rolled back, failing page entries discarded, never success/complete); tests new `git_directory_history_paged.rs` 6 real temp Git (page-size oracle parity 1/2/3/6/20/100 incl exact page end and sparse prelude empty terminal page; merge/delete/recreate/Chinese-space-literal path/prefix/rename; cumulative scan cap4 + output cap2 across pages/1byte/tiny terminal idempotent; shallow boundary/mixed-shallow real root/missing target tree open/missing parent tree mid-page poison & fresh recovery; invalid options/commit/path/page-size/manifest validation + fixed A/B manifests ignore later C/dirty/untracked + byte-identical repo + child-process relative-root CWD independence) and `git_directory_history_paged_trace.rs` 1 GIT_TRACE (one rev-list at open, anchor-only open ls-tree, page_size1 no re-query/rev-list rerun, per-commit ls-tree ≤1, metadata only hits, no diff-tree/diff/blame/blob/fetch/checkout/status, terminal/invalid-page/output-cap repeat zero Git, repo/worktree byte-identical); regressions #92 8+trace1, #70 9, #83 10+trace1, history unit 6; docs git-history.md #95 section; #96 adds minimal loopback-opt-in paged directory-history HTTP adapter `GET /api/v1/directory/history/pages` over #95 (separate route; #93 single-shot and #84 file paging responses/protocol unchanged; valid fhp1 tokens unchanged, cross-type dhp1<->fhp1 explicitly 409 mismatch): CLI `--directory-history-pages` + `serve()` loopback check before pool/router (non-loopback startup fails), programmatic `router_with_workers_and_directory_history_pages`/`router_with_workers_and_paged_histories` opt-in; default disabled 409 `directory_history_pages_unavailable` + capabilities `features.directory_history_pages=false`, endpoints add new route, limits add independent `directory_history_pages_page_size_default=20`/`max=100`/`max_active_sessions=32`/`idle_timeout_ms=300000`/`max_lifetime_ms=1800000`/`commit_scan_limit=256`/`output_bytes_limit=262144`; strict query whitelist/percent+UTF8 validation initial only snapshot_id/path/page_size (1..=100 default20 no clamp), continuation only page_token, no max_commits_scanned/max_output_bytes/limit/root/repo/commit/revision/cursor, unknown/duplicate/malformed/combined 400; HEAD explicit 405+Allow GET via dedicated zero-side-effect handler; first request opens #95 session from loaded manifest fixed snapshot/root/literal path with fixed defaults cumulative 256/262144 (server options may tighten only), response preserves #95 fields verbatim + snapshot_id + next_page_token string iff has_next else null, entries no diff/work/file_id/root; opaque token dhp1=random128 sid+seq+keyed blake3 MAC domain-bound type+snapshot+path, process-memory only; cross-type token rejected both directions 409 respective mismatch without consuming, invalid syntax 400 invalid_page_token, tamper/binding mismatch 409, unknown/expired/terminal/failed/restart 410 unavailable, duplicate/concurrent same position at most one 200 rest 409 conflict (terminal 410); per-session mutex only around session Git, global map lock only lookup/insert/remove/purge, all requests via run() admission+spawn_blocking; bounded capacity default32 incl pending initial -> deterministic 429 capacity_reached retryable=false, idle 300s/max lifetime 1800s lazy purge injectable clock/options; terminal/failure cleanup, #95 Git/object errors mapped typed (missing tree/object 409 history_object_missing, DirectoryUnavailable 404 not_found, dirty/partial/nonGit etc) and session removed never empty success/complete, restored object replay old token still 410, fresh request recovers; wrong pin initial 409 snapshot_mismatch; error.schema enum add new codes; docs api-v1 §2.4/§4.2/§4.7, git-history #96, README serve example; tests `xref-server --test directory_history_pages` 10 real temp Git router/TCP (opt-in/caps/strict query+token, page_size1/2/3/20/100 field parity #95 + CURRENT/HEAD/dirty old-pin isolation + repo unchanged, scan/output/combined cumulative partial, shallow/missing target tree slot release/missing parent tree cleanup+recovery, fake-clock expiry/capacity/terminal cleanup, concurrent duplicate 1x200+1x409, real TCP HEAD 405+Allow GET zero side effects, cross-type tokens both ways without consume, dirty/partial/nonGit error mapping), `xref-cli --test directory_history_pages_serve` 4 real TCP serve (loopback failure/default off/#93+file-pages regression/loopback opt-in caps+Chinese-space-literal-% full page; HEAD 405+Allow GET no consume then page_size1 exact library parity; retained B page_size1/2 #95 parity + after-page1 generation D/CURRENT/HEAD/dirty no leak + GIT_TRACE one rev-list per session and no HEAD/param Git work on errors + shutdown/restart old token 410 fresh new pin; shallow partial + both-flags cross-type both ways + mid-session missing parent tree 409/410/fresh recovery); regressions #93/#84 suites and #95 library tests; #96 review P2 idle refresh fix: continuation acquires the per-session lock, then takes expiry time, and refreshes `last_used_ms` with the completion timestamp only for non-terminal success (not request start), while `created_ms`/max lifetime remain creation-based and terminal/failure cleanup stays immediate; the same defect in #84 `file_history_pages` was fixed synchronously with new test `file_history_pages_idle_deadline_uses_completion_time_not_request_start` (server file suite 8) and #96 test `directory_history_pages_idle_deadline_uses_completion_time_not_request_start` (suite 10), preserving existing expiry/capacity/terminal and #84/#96 regression suites |
| #46 | CI/releases/compatibility gates | External SHA-256 manifest + D provenance hardening + local upgrade/rollback gate reworked with content golden | Three-OS package/install dry-run plus external manifest create/verify (filename/platform/version/build SHA binding); D provenance hardening shipped: build.rs ignores OPENXREF_BUILD_* overrides, dirty includes untracked, GITHUB_SHA mismatch fails, package requires clean external git evidence + target release artifact binding + binary self-report match, RELEASE-INFO mandatory in verify-archive, standalone verify-manifest rejects symlinks and validates binary hash, write-manifest source_metadata requires full external git SHA+dirty; explicit threat model (what the gate proves vs does not prove) documented at top of `docs/release-external-checksums.md`; local release-bundle upgrade/rollback gate (`deploy/release/upgrade-rollback-smoke.{sh,py}`): verifies/extracts two fixed local bundles via verify-archive (same platform, distinct archive/build SHA), old bundle builds golden fixture index, same-format new read/serve and old rollback validate independent `upgrade-rollback.golden.json` (versions old_format_21/old_format_22/new_format_22 with format 21/22 & extractor 43; 2 expected search hits with exact path/kind/text/line/byte/UTF-16/highlight; file query window path/行窗/content/snapshot_id required) with CRLF→LF text normalization and specific field-level failure messages, retained generation payload byte-identical (CURRENT/manifest/index.sqlite/content/segments; SQLite sidecars validated only in old generation with WAL 0 or absent and recorded existence/size in report), unsupported format new CLI/serve explicitly reject with format+rebuild message and strict no-change tree check then old rollback validates golden content; `--dry-run` verifies bundles/identity/golden version keys without executing binaries; 15 hermetic tests include HTTP-200 wrong content (`return 0`→`return 999`) failing new read and old rollback with concrete expected/actual diff, wrong search text, missing snapshot_id, extractor mismatch, CRLF pass, nonzero WAL/stray sidecar rejection; fixed Linux bundles 89b9297(format 21)/c2fad54(format 22)/25a86c7(format 22) actual-run both modes on Linux x86_64 WSL2 with golden sha 89b8602f…; #69 builds fixed native Windows x86_64 local bundles from same commits (archive SHA 8d261645…/4e0e2041…/cdf96b9a…, build SHA 89b9297…/c2fad54…/25a86c7…, extractor 43) and actual-runs both pairs on Windows x86_64 (`host_platform windows/amd64`, `dry_run false`, exit 0): 21→22 unsupported-format-reject + rollback old read (old_generation gen-1797671942430; new CLI/serve reject format 21, old tree unchanged) and 22→22 same-format-read/rollback (old_generation gen-1797671951025; new CLI search/serve health/capabilities/stats/search/file/web golden passed; old rollback passed; CURRENT/tree SHA-256 unchanged); golden 89b8602f…; #73 adds native macOS arm64 actual-run on GitHub macos-latest runner (workflow run 50749379458, manual workflow only): fixed commits 89b9297(21)/c2fad54(22)/25a86c7(22) built in clean detached worktrees and packaged with each commit's package.sh ci-<short> macos (archives 4e6519ff…/cc2ac313…/c20e0cf3…, same new digest c20e0cf3… both runs), two native Gate runs dry_run=false host_platform=darwin/arm64 macOS 26.7.3 arm64 golden 89b8602f…: 21→22 unsupported-format-reject + old-index/rollback unchanged checks and 22→22 same-format-read + rollback checks, sidecars shm=32768/wal=0, logs/artifacts kept in CI artifact + local temp; no release flow/tag/signing/migration change, Linux/Windows not rerun; no Gate macOS gap; next tagged GitHub Release, provenance attestation and transitive notices |
| #52 | Decorated C/C++ member fields | Fix deployed | Extractor 36 keeps explicit declarators, function-like macro fields, macro-stub functions, comment-bearing methods and all prior slices; next Review acceptance and seven-attribute-field parser limit |

## Delivered first slices

### #35 (commit `d7eeb7c` + `6a1129d` + `2e88804`, deployed `ee56641`)

- `/api/v1/refs` accepts an opaque `refs1:` keyset cursor bound to the loaded
  snapshot, symbol_id and origin; offset and cursor are mutually exclusive.
- Occurrence order is path + byte range; cursor traversal avoids OFFSET
  discard and is not limited by the 10k offset cap. Malformed/wrong-owner
  cursors return 400, stale-snapshot cursors 409.
- Response adds `next_cursor`; the legacy `next_offset` token remains for
  offset clients. A 10,005-occurrence same-file HTTP fixture traverses all
  pages with no duplicates and stable order, and separately checks cursor
  ownership.
- The web refs panel now consumes `next_cursor` first and falls back to
  `next_offset` for older servers; Playwright covers a true 10,005
  occurrence traversal (51 cursor pages), cursor-loop/anomaly rejection,
  no offset fallback after cursor mode, and retry-before-consume.
- Default-view paging now seeks snapshot-local ordered
  `ref_occurrence_keys(symbol_id,path,start_byte,end_byte)`. Synthetic SQL
  benchmark (`tools/bench-refs-keyset.py`) first/middle/last page VM ticks:
  10k `1.6k/1.9k/1.9k` vs old `761k/781k/801k`; 100k `1.6k/1.9k/1.9k` vs
  `7.60M/7.80M/8.00M`; 200k `1.6k/1.9k/1.9k` vs `15.2M/15.6M/16.0M`.
  Rare/zero refs keep the `idx_reftargets_symbol` path; selection and
  evidence-expansion plans are both pinned by tests.
- Postings materialization is recorded in SQLite `meta`, not inferred from a
  per-symbol EXISTS. A covered document with many hidden L1 refs legitimately
  has zero default-view keys and now takes the bounded empty postings path
  instead of falling back to the old target scan.
- Only immutable published snapshots (`Store::open`, read-only) may serve the
  postings table. Mutable build/staging/test stores always use the explicit
  target-scan fallback, because public writes (refs, resolutions, coverage)
  do not rebuild postings in place. Regression: after `rebuild`, inserting and
  resolving a ref returns both occurrences through the mutable fallback;
  setting coverage afterward hides L1 immediately, while the read-only
  snapshot remains the published view.
- A same-format generation written before the marker existed is not treated as
  a no-op. `load_parent` records `postings_materialized`; one unchanged rebuild
  publishes a new generation that materializes the postings, and only the next
  unchanged build fast-paths. Fixture covers unmarked format21 -> one rebuild
  with marker -> true no-op, without changing `INDEX_FORMAT`.
- Page occurrence de-duplication checks both previous pages and duplicates
  within the same page, preferring API canonical byte-range keys with the
  UTF-16 display key as an old-server fallback.
- Hidden-covered synthetic SQL benchmark (`tools/bench-refs-keyset.py
  --hidden-covered`): 2k/20k/200k L1 refs hidden by coverage all produce
  `postings=0`; the default query is `SEARCH ref_occurrence_keys USING
  PRIMARY KEY` and takes `0.009/0.009/0.011 ms`, `0` VM ticks. The old target
  scan takes `0.377/3.506/33.692 ms` and `40k/400k/4.0M` ticks, so an empty
  result no longer grows with hidden postings.
- A full XNU rebuild with this binary took 134.5s wall (2:14.55), 553 MiB
  peak RSS; generation size is byte-identical to the previous generation
  (`877,929,897` bytes) because the postings already existed; the change adds
  only one `meta` marker row. Regression coverage: sparse alias postings equal
  the explicit fallback scan (identity/evidence, not just count); incremental
  vs full DB dumps now include `ref_occurrence_keys` and the marker; 100
  unchanged no-op builds keep the marker; SCIP import and a second
  multi-origin SCIP import keep postings exactly equal to default-visible
  targets.

Explicit-origin follow-up (2026-12-18): `ref_origin_occurrence_keys(
origin,symbol_id,path,start_byte,end_byte)` materializes per-origin visible
target occurrences (each known origin plus `'l1'`), with SQL
`origin + 2 symbol ids` (alias expansion) ordered PK seek. Deep cursor/offset
pages and the >10k mixed L1/alias fixture only expand the current page (work
counters = page size), both `after=None` and `after=Some(cursor)` EXPLAIN
gates require `ref_origin_occurrence_keys` PRIMARY KEY with no TEMP B-TREE or
full scan. Old format-22 snapshots without the marker/table, mutable stores,
and unknown origins use the exact bounded fallback; old unchanged builds
publish one generation to materialize both postings markers (no
`INDEX_FORMAT` change). Multi-origin A/B same-position, alias-only,
alias+both-identity and empty-origin results are compared field-by-field
against the fallback; HTTP cursor ownership remains symbol+origin bound.

Not yet delivered: full-text/symbol/file keyset continuations, work-budget
completion reasons, exact/at_least/unknown count units and cancellation
semantics.

### #24 (source binding, commit `db2965e`)

- `deploy/SOURCE_COMMIT` is now the expected backend source commit, not a
  latest-web marker. `source-match.sh` requires a known 7+ hex prefix of both
  observed binary and live commits and clean flags; unknown/mixed identities
  never match.
- The manifest exposes `source_metadata` with expected/binary/live commits,
  per-side match, clean flags and final match. `disk_live_consistent` keeps
  its separate artifact/web checks.
- `test-source-match.sh` covers equal, short-prefix, different, unknown and
  dirty cases; the real run-manifest after deployment reports all three
  commits equal and `disk_live_consistent=true`.

### #32 (commit `f63d6ec`)

- `tools/bench-synthetic.py` generates deterministic 1k/10k/100k/1M-scale
  corpora, runs full + no-op incremental indexing and JSON CLI queries, and
  records tool/build/index identity, bytes, timings and hit/candidate counts.
- `docs/bench-synthetic.md` records 1k and 10k baselines with explicit
  "synthetic, not AOSP" limits: 10k files full index 5.06s, no-op 0.20s,
  29.0MB index, CLI query 0.046-0.053s.

- Fixed XNU extractor 18→19 diff on identical corpus
  (`f6217f8`, 5,683 files, digest `a1cf8742…`): fresh builds, same 64-thread
  config, 405,273→404,624 symbols, 488,059→486,823 locations,
  2,202,696→2,203,737 refs. Full method, binary SHA-256, timing/RSS,
  reclassification counts and samples are in `docs/extractor-symbol-delta.md`
  and `docs/data/extractor-diff-18-19.json`.
- The net -649 is field/struct identity churn: -653 fields, -10/+14 structs.
  Confirmed only 178 fields at the same path/name/byte-range/role; the rest
  are candidates: 128 same path different range, 17 same range different role,
  132 same name other kind, 74 same name/kind elsewhere, 5 macro phantoms,
  and **119 candidates whose source name is present but no extracted identity
  remains**. Cross-file/same-name is not treated as proof of merge/no-loss.
  The locatable 119 list is in the JSON; #52 owns the parser fix.
- 14,209 common symbols changed only `local=false→true`; refs moved +935
  resolved / -917 ambiguous / +1,023 unresolved. Early 434,529 is **not**
  assumed comparable: same source/files but builder/extractor unknown (nearest
  commit extractor 2).

- Mixed add/delete/rename semantic equivalence (`tools/bench-incremental-semantics.py`,
  `docs/data/incremental-mutations.golden.json`,
  `docs/data/incremental-mutations-d00944c.{manifest,results}.json`): small
  fixed-seed fixture with 2 adds / 2 deletes / 2 renames, incremental vs clean
  rebuild on the same final tree produce equal normalized manifests and logical
  SQLite digests (`df70d5b4…`), 10 search + 9 point golden checks all pass, old
  pinned generation remains readable and its manifest/payload digest unchanged
  (ignoring only SQLite wal/shm sidecars), 13 fact hits / 2 misses. Golden also
  records extractor 42→43 per-kind/per-status deltas (-6,184 variables; refs
  +3,765 resolved/+2,883 ambiguous/+6,656 unresolved/+9 unsupported) and the
  unnamed-parameter reason (commit `46b1305`), validated by arithmetic checks.
  Tests: `XREF_BIN=... python3 tools/test_bench_incremental_semantics.py -v`
  (6 tests including real-binary smoke; wired into CI package job).

Not yet delivered: early 434,529 config reconstruction, 100k/1M runs, mixed
concurrency latency/SLOs and OpenGrok task comparison.

### CI flake follow-up: Windows `docids` SQLite lock (fixed, commit `f436534`)

- Failure observed on commit `084ed2f4cae187f3aaa8bb2810368faf18a0df39`, CI run
  [50244528914](https://github.com/MyTyrannosaurusBuddy/OpenXref/actions/runs/50244528914),
  job `rust (windows-latest)`: `docids::tests::ids_are_unique_under_concurrency`
  at `crates/xref-index/src/docids.rs:184` / `:193` panicked with
  `Err(database is locked)` (`145 passed; 1 failed` in `xref-index --lib`).
- Same test passed on Windows in subsequent runs: `a2f0cd1` run `50246202903`,
  `6f3059f` run `50252110144`, `d3fd954` run `50252981446`; Linux/macOS jobs
  were green throughout.
- Status (historical, before fix): recorded follow-up only; failure was later
  pinned to the concurrent `open` path (see below) and fixed in commit
  `f43653441453332cbcd0245d9b6477ae531fde2e`; do not dismiss as "just rerun".
- Read-only follow-up analysis (2026-12-18, hypothesis not yet reproduced):
  `ids_are_unique_under_concurrency` runs 3 rounds x 8 threads; each thread
  calls `DocIdAllocator::open(&dir)` then allocates 25 ids. `open` runs
  `PRAGMA journal_mode=WAL; synchronous=NORMAL; foreign_keys=ON;
  busy_timeout=5000;`, while allocation uses `BEGIN IMMEDIATE`. Allocation
  should wait up to 5s, so the more suspicious path is the
  `PRAGMA journal_mode=WAL` switch in concurrent `open`: switching journal
  mode needs an exclusive lock and SQLite can return `SQLITE_BUSY` immediately
  without invoking the busy handler (known behavior), with heavier locking on
  Windows. Candidate investigation steps (no core change until confirmed):
  check `PRAGMA journal_mode` first and skip the switch when already WAL, or
  bounded backoff retry on `SQLITE_BUSY` during the switch; determine whether
  production has concurrent `open` or only the test; reproduce on Windows by
  looping the single test with
  `cargo test -p xref-index --lib docids::tests::ids_are_unique_under_concurrency -- --exact --nocapture`.
- Local Windows reproduction attempt (2026-12-18, read-only test, no core
  change): ran the exact command above with `RUST_BACKTRACE=1` in a loop for
  **50 iterations** on the local Windows x86_64 host: **50 passed / 0 failed**
  (no failure stage observed). This negative result is consistent with a
  low-probability timing/lock race rather than a deterministic defect; the
  single CI failure remains unexplained and tracked until reproduced (or until
  the concurrency behavior of `PRAGMA journal_mode=WAL` in `open` is addressed
  by a separately reviewed change).
- Confirmed failure stage from the original CI log (`50244528914`): the panic
  message is at `crates\xref-index\src\docids.rs:184:64` with
  `called Result::unwrap() on an Err value: database is locked`; line 184 is
  `let mut a = DocIdAllocator::open(&dir).unwrap()` inside the
  `std::thread::spawn` closure of `ids_are_unique_under_concurrency`. The
  failure is therefore in concurrent **open** (`PRAGMA journal_mode=WAL`
  switching can return SQLITE_BUSY immediately without the busy handler),
  not in allocation `BEGIN IMMEDIATE`; do not "fix" this by only raising
  `busy_timeout`. Candidate fixes remain (check journal_mode before switching,
  bounded backoff retry on switch BUSY, or process-local serialization of open)
  pending production concurrency review.
- Production concurrency check (read-only code scan): `DocIdAllocator`
  is used only in `pipeline.rs`: `capture_tree` validates the parent through
  one `DocIdAllocator::open` at `:434`, then `capture_files` opens the allocator
  at `:1391` sequentially later; `build_index` acquires the per-index exclusive
  `BuildLock` at `:2781` before calling `capture_tree`. No concurrent production
  open path is currently exercised by `xref index`; the concurrent-open path is
  exercised by the unit test and remains possible for direct library callers
  because `pub mod docids` exposes `DocIdAllocator::open`. Keep core behavior
  unchanged until a separately reviewed fix covers concurrent `open` (and adds
  an open-failure regression test).
- Fixed (2026-12-18, commit `f43653441453332cbcd0245d9b6477ae531fde2e`,
  `fix(index): retry concurrent docids WAL journal mode switch`):
  - `DocIdAllocator::open` now reads `PRAGMA journal_mode` first and skips the
    switch when already WAL; both that read and a non-WAL switch retry
    `SQLITE_BUSY`/`SQLITE_LOCKED` up to **10 attempts** with bounded
    exponential backoff (5/10/20/40/80/160ms capped), then return typed
    `DocIdOpenError::JournalModeReadBusy` / `JournalModeSwitch { path,
    attempts, last_error }` instead of panicking. A non-busy read error is
    `JournalModeRead`; other open failures are typed
    `DocIdOpenError::{Io, Sqlite, JournalModeNotWal}`. The read-path retry
    was added in follow-up `6c0cfbda6b36f5285dff95531f53227d1b98669d` so the
    new concurrency test's "all succeed" expectation does not rely on the
    initial read never seeing BUSY.
  - Allocation path is unchanged: `BEGIN IMMEDIATE` + `busy_timeout=5000`
    remain as before; sequential production `capture_tree`/`capture_files`
    opens keep the same behavior.
  - Regression tests: `cargo test -p xref-index --lib docids::tests` **10/10**
    including new `concurrent_open_on_fresh_directory_is_panic_free_and_succeeds`
    (10 rounds x 8 threads opening fresh same directory: no panic, all open
    succeed); existing `ids_are_unique_under_concurrency` passed and was
    looped **20/20** times with 0 failures on Windows. Full `cargo test
    --workspace --quiet`, clippy `-D warnings`, fmt check passed.
  - Evidence chain retained: CI failure run `50244528914` at
    `docids.rs:184` concurrent `open`; pre-fix local Windows loop 50/50 passed
    negative result explains low probability; post-fix concurrency regression
    makes open deterministic.

### #39 (commit `1986176`, fixture `tools/scip-fixture-cpp`)

- Real C++20 fixture with shared header/3 TUs, two overloads,
  `Calculator::add`, function-like macro and `-DENABLE_EXTRA` conditional
  declaration/definition/reference. Staging keeps SCIP `project_root` equal to
  the fixture root.
- Real producer: `scip-clang 0.4.3` (LLVM `2078da43…`) + `clang++ 18.1.3`,
  real `compile_commands.json` for 3 TUs. SCIP index 3,597 bytes
  (sha256 `c655ff6b…`), 4-document source manifest, strict import matched 4/4,
  `mismatched=0`, `external=0`.
- Golden probes: both overloads, class method, conditional `extra_bonus`, and
  `DEMO_SCALE` macro resolve to the expected definitions and refs. Stale input
  test rebuilt the L1 snapshot after modifying the header; strict import failed
  with fingerprint mismatch and `CURRENT` did not change.
- Details and commands: `docs/scip-real-validation.md` and
  `tools/scip-fixture-cpp/README.md`.

Not yet delivered: scip-java/Java/Kotlin, generated sources, external symbols,
multiple architectures/compile contexts and large-corpus coverage.

### #61 (fixture `tools/scip-fixture-generated`, parent #39)

- Single C++20 fixture with deterministic `gen_header.py` inputs v1/v2
  producing different header bytes/definition lines; real `scip-clang 0.4.3`
  (LLVM `2078da43…`) + `clang++ 18.1.3` runs commit real v1/v2 SCIP artifacts
  and BLAKE3 source manifests. Fixed tool versions, generator commands,
  artifact/input/compile-db SHA-256 and stage path are recorded in
  `tools/scip-fixture-generated/README.md`; `verify-committed.py` reruns the
  generator twice and checks snapshot equality plus all committed hashes.
- `crates/xref-index/tests/scip_generated_header.rs` (2/2 passing) verifies
  manifest build_inputs/doc hashes, strict import 2/2 exact, real SCIP
  generated_value call at `src/main.cpp:4:10` → header `5:12` (v1) / `6:12`
  (v2), macro at `4:30` → `4:9` / `5:9`, refs at both call sites.
- Change contract: after switching header to v2 and rebuilding L1, strict
  import of stale v1 artifact fails with `fingerprint mismatch for
  include/generated_config.h` without publishing; non-strict import explicitly
  degrades to matched 1/mismatched 1/covered 1/exact_documents 1 with no
  header coverage; regenerated v2 artifact strict import restores 2/2 exact.
  Old v1 imported generation SQLite hash is unchanged and
  `Searcher::open_generation` still reads v1 header bytes and v1 lines
  `5:12`/`4:9`.
- Limits: single TU, fixed producer/compiler on Linux/WSL2, exact stage path
  needed for byte-identical artifact hashes; no Soong/arbitrary generators,
  multi-arch/context, external symbols or relationships; cross-platform cargo
  test only rewrites metadata `project_root`.

### #46 (commit `f63d6ec`, CI green on `fc01b3d`; packaging slice `fd5395c` + `6b834e1`)

- `.github/workflows/ci.yml`: SHA-bound Linux/Windows rustfmt + clippy
  (`-D warnings`) + tests; Linux web build-base + Playwright; Tomcat proxy
  smoke with a downloaded servlet API. The servlet jar download tries the
  canonical Maven host, the CDN host and the Google mirror, and validates the
  zip/class contents, because shared runners intermittently get HTTP 429.
  `.github/workflows/ci-macos.yml` runs the Rust matrix on macOS separately so
  runner-side cancellation (empty steps, seen on #68/#64/#55) does not turn the
  main run into a false failure; `docs/ci.md` documents the classification.
- `.github/workflows/release.yml` and `deploy/release/package.sh`: one
  cross-platform package layout (`xref`/`xref.exe`, `web/`, README, LICENSE,
  THIRD-PARTY, API and compatibility docs, SHA256SUMS) for tag-triggered
  Linux/Windows/macOS builds.
- The tag matrix runs `verify-archive.sh` on the actual archive: extract into a
  clean directory, require every packaged file, verify all SHA256SUMS entries
  portably, then run `install-smoke.sh` on that extracted root (`--version`,
  index/search, serve bundled web, health readiness, file content, root asset,
  binary build-commit provenance).
- `release.yml` also supports `workflow_dispatch` with a dry-run version
  label; publish requires both `event_name=push` and a `v*` tag, and uses
  explicit `--repo "$GITHUB_REPOSITORY"`.
- Release version labels are validated by `validate-version.sh` with Python
  `fullmatch` (single line, no CR/newline/space/slash, 2-65 chars) and
  `test-version.sh` covers newline/CR/blank/leading/trailing/invalid/length.
- `verify-manifest.py` requires SHA256SUMS to cover the extracted tree
  exactly: every regular file except the **root** `SHA256SUMS`, no
  missing/extra/duplicate entries, valid digests and no absolute/traversal
  paths. A nested `web/SHA256SUMS` is treated as an ordinary file.
  `test-verify-archive.sh` builds tiny archives and covers positive, empty
  manifest, truncated manifest, duplicate, nested-name unlisted/listed,
  traversal, symlink/hardlink and extra-top-level cases.
- Added `rust-toolchain.toml` pinned to `1.99.1`; CI and release both use
  `dtolnay/rust-toolchain@1.99.1`, and clippy/test/release builds use
  `--locked` so Cargo.lock is not silently rewritten.
- `verify-archive-members.py` rejects absolute/traversal/duplicate members,
  extra top-level entries, links and special files before extraction.
- `package.sh` validates version, OS label and output path when called
  directly, not only through the workflow; `test-package-args.sh` covers
  invalid labels and dangerous output paths.
- Release/package labels are validated with Python `fullmatch`, not line-based
  grep: multiline version/CI/OS strings and CR are rejected before any path
  construction.
- Archive member precheck rejects non-canonical `.`/repeated-separator paths,
  canonical duplicates, case-colliding paths and file/directory conflicts in
  addition to extra roots, links and special files. Conflict detection is now
  order-independent over a complete member type map with implicit parent
  directories; tests call the member verifier directly and assert the failure
  reason instead of relying on a later tar/extraction failure.
- The new `package` CI job builds the release CLI and root web bundle, checks
  every required file, verifies every `SHA256SUMS` entry, and runs the same
  Ubuntu clean-directory install smoke.
- Added the standard Apache-2.0 [LICENSE](../LICENSE) matching the existing
  `Cargo.toml`/README declaration, a direct-dependency
  [THIRD-PARTY.md](../THIRD-PARTY.md) notice, and
  [docs/compatibility.md](../docs/compatibility.md) for API/index/extractor
  versions, upgrade, rollback and source/index data protection.
- Local dry-run on 2026-12-15 produced Linux and Windows tarballs; the
  extracted Linux `xref` and Windows `xref.exe` both printed `xref 0.1.0`.
- A real `workflow_dispatch` dry-run (`49484305793`, version
  `v0.1.0-dryrun6`) extracted each platform tarball, verified required files,
  exact manifest coverage and SHA256SUMS, ran the extracted install smoke, and
  matched binary build-commit provenance on Ubuntu, macOS and Windows. All
  three jobs succeeded and the conditional publish job was correctly skipped.

Not yet delivered: a pushed `v*` tag that publishes a GitHub Release, a
generated transitive dependency inventory with bundled notices, and a full
binary/API/index compatibility history beyond the current format/extractor
pair.

### #34 (commit `4b740ea`)

- `GET /api/v1/snapshots` lists discoverable generations with
  `current`/`loaded`, format compatibility and builder identity.
- It never switches the served generation or deletes anything.

Not yet delivered: explicit retained-snapshot selection, leases, rollback and
GC dry-run/retention policy.

### #42 (commit `46a01e8` + `f2e6149` + `b20827b`, deployed `b91c7d7`)

- `xref search ... --json` emits the same JSON hit shape as
  `GET /api/v1/search` (0-based UTF-16 lines/characters, snapshot id,
  highlight ranges, complete/truncated/candidate counters).
- HTTP and CLI share `xref_server::full_search_json`, so there is one
  serializer rather than a second ad-hoc contract.
- JSON CLI accepts explicit `--snapshot` (rejects a different CURRENT) and
  `--offset`; `full_search_json` validates limit/offset with checked arithmetic.
- `GET /api/v1/capabilities` publishes api version, snapshot, endpoints,
  numeric limits and feature flags for machine negotiation.
- Malformed known query parameters (`limit=abc`, bad symbol ids, etc.) now go
  through a typed `ApiQuery` extractor and return the same
  `{error,code,retryable}` JSON envelope as domain errors, not axum plain text.
  Unknown non-semantic extras stay ignored for forward compatibility; docs
  distinguish pinned snapshot data endpoints from loaded-process discovery
  endpoints.
- `/api/v1/file` and `/api/v1/xref/spans` validate `start_line` before any
  arithmetic and use saturating default/max end calculation, so `usize::MAX`,
  start>end and explicit-end shapes return typed 400 rather than panicking.
- `/api/v1/file/symbols` now declares `origin` and rejects it explicitly
  (unsupported outline origin filter) instead of silently returning
  unfiltered results; HTTP regression added. `/api/v1/include` does the same.
- Negative/overflow/duplicate/missing typed query parameters, JSON
  `Content-Type` on success and error, unknown file/symbol `404`, and the
  legal empty last page (`start_line == total_lines`) are now HTTP
  regressions. Compatibility docs classify every endpoint's `origin`
  handling instead of claiming all unsupported filters are rejected.

Not yet delivered: `xref xref --json`, full OpenAPI document, permanent
per-parameter schema registry, context bundle, MCP adapter and explicit symbol
handles.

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

### #40 (commit `db2965e`)

- `Language::is_parsed` no longer claims Kotlin; detection remains for L0 text
  search. This matches `xref_parse::langs::config_for`.
- `GET /api/v1/capabilities` now publishes `languages[]` from the parser
  registry: extensions, exact filenames, L0 search, L1 parse, L1 xref, generic
  L2 import, `l2_verified_producer`, CodeMirror highlight and notes. Kotlin is
  explicitly text-only; Go/Make/Blueprint/Markdown/XML/JSON are text-only;
  C/C++/Java/Python/JS/TS/TSX/Rust are heuristic L1.
- `GET /api/v1/stats` now publishes per-snapshot `languages[]` file counts.
- TypeScript and TSX are distinct language ids and grammars: `.ts/.mts/.cts`
  use the TypeScript grammar (angle-bracket assertions work), `.tsx` uses the
  TSX grammar (JSX works). They have different facts-cache identities, and
  parser/index fixtures assert both shapes plus the wrong-grammar negative.
- Search keeps the old `lang:typescript` family filter (matches both plain TS
  and TSX); `lang:plain-ts` selects only `.ts/.mts/.cts`, `lang:tsx` is exact.
  HTTP/CLI field equality, same-bytes `.ts`→`.tsx` incremental/fresh rebuilds
  and language cache identity are covered by fixtures.
- Resolver same-directory evidence now uses a case-sensitive canonical
  directory key. `src/Foo` and `src/foo` are distinct module neighbourhoods;
  a real index fixture (skipped only on case-insensitive filesystems) plus a
  synthetic bucket unit test cover both sides. This does not reopen #50 file
  identity semantics.
- Extractor 18 reindexes the snapshot (XNU has no TS/TSX files, so counts are
  unchanged).

Not yet delivered: per-reason skip/parse-failure counters, bounded corpus
diagnostics, new Go/Kotlin/AIDL/Blueprint grammars and their fixtures.

### #36 (commit `ed0aa30`, follow-up `7249418`)

- `GET /api/v1/health`: snapshot identity, worker count, active jobs,
  available workers, queue timeout and build identity.
- Admission queue is bounded by `OPENXREF_QUEUE_TIMEOUT_MS` (default 10s).
  Exhaustion returns typed `503 {"code":"busy","retryable":true}` with
  `Retry-After: 1` instead of waiting indefinitely.
- Error payloads now have stable `code`/`retryable` fields.

- Store hard bounds: spans cap <=20000 and evidence rows <=16384 per
  definition/reference layer (plus one sentinel each; was `64*(cap+1)`, up to
  ~1.28M rows); refs limit <=1000, offset <=10000, aggregate evidence tuples
  <=4096, ref rows <=8192 and target-row lookups <=16384 per page. Row and
  lookup budgets are counted before materialization, so 1024 untargeted rows
  per occurrence cannot hide behind the tuple budget.
- Include pages are bounded at 4096 rows / 2 MiB target bytes in SQL.
  `includes_truncated` (include Store rows/bytes or include serialization)
  and `spans_truncated` (span cap/row budget or span serialization) are
  tracked independently; total `truncated` is their union. Invalid
  decorations stay in `includes_skipped_invalid` and do not fake either cut.
- HTTP response budgets are hard: refs occurrence JSON <=2 MiB, one item
  >256 KiB is trimmed by priority evidence -> origins -> untargeted_origins
  with explicit flags and a 4 KiB reserve for those flags. A still
  unrepresentable identity is a non-retryable `413 response_too_large`.
  Spans/includes share one 2 MiB budget with no first-item exemption.
  `evidence_complete` and `work` counters separate enumeration completion
  from evidence completeness and expose scanned rows as a reproducible
  resource proxy.
- Page-boundary occurrences are deferred when a fresh page can read them
  completely. Fixture: 7x512 + 500 tuples then a 20-tuple occurrence returns
  8 complete occurrences / 4,084 tuples, then the remaining 1 occurrence with
  all 20 tuples; no permanent 12-tuple partial.
- Measured with actual HTTP fixtures: 100 occurrences x 20 evidence tuples x
  2 KiB origins returns 44 refs / 2,071,106 item bytes / 2,071,640 raw bytes,
  continuation covers all 100; 5000 long-named spans return 2150 spans /
  2,096,180 item bytes / 2,098,597 raw bytes; 1813-byte origins on one
  occurrence trim to 257,157 item bytes with 140 origins kept and no 413;
  10 x 1024 untargeted rows stop at 8 occurrences / 8192 ref rows / 8 target
  rows and the cursor covers the remaining 2; 1024 long includes return 998
  before the shared 2 MiB cap; 4100 small includes scan 4097 and return 4096
  with `truncated=true`, `spans_truncated=false`. Not yet measured: peak RSS
  by request, latency p95 under mixed load, cooperative cancellation, and
  structured metrics.

Not yet delivered: cooperative cancellation of blocking work, structured
metrics endpoint, mixed-load benchmark evidence and true readiness.

### #43 (commit `db2965e`)

- Reference panel continues past the first 200 entries with stable offset
  paging, pending/retry state and visible `(N+)` count.
- Hermetic Playwright covers a 200+1 reference fixture.
- `GET /api/v1/file/symbols` + collapsible floating file outline (collapsed by
  default, summary stays visible while the list scrolls); clicking a row
  selects the symbol in the committed window or reopens at its exact range.
- Partial-primary spans now have a dotted warning affordance and expose
  `data-partial-reason`; clicking writes the concrete reason to the filebar
  instead of silently doing nothing. Complete ambiguous spans remain
  clickable; Playwright checks the style, feedback and no automatic xref.
- `/api/v1/xref` targets now include `locations[]` (all declarations and
  definitions for the identity). The detail panel lists the other location(s)
  with their role, so a C header prototype and its `.c` definition are both
  visible after a symbol click; Playwright covers switching between them.

- The cross-reference panel has a left-edge resize handle (280–760 px,
  persisted in localStorage, double-click/Home resets to 330 px). The grid uses
  the same CSS variable, so narrowing/widening the panel moves the editor and
  the floating outline together; Playwright checks both the panel width and
  outline x-position.
- Resize keeps the user's preferred width separately from the current display
  width, so shrinking the viewport and expanding it restores the dragged
  width. The separator is keyboard-focusable with ARIA min/max/now and
  ArrowLeft/Right ±20 px. Playwright covers 1400→900→1400, focus and keys.
- MIG `.defs` files are detected as `mig` and parsed for
  `routine`/`simpleroutine` identifiers. A C caller of
  `UNDAlertCompletedWithResult_rpc` now resolves to
  `osfmk/UserNotification/UNDReply.defs` instead of `unresolved`; parser,
  language-detection and end-to-end index fixtures cover the shape.

Not yet delivered: kind/path/origin/confidence filters, snippets, definition
preview and keyboard navigation.

### #49 (commit `4adc5f7`)

- `/api/v1/refs` now selects occurrences from `idx_reftargets_symbol`, then
  expands each selected byte span to all visible refs across origins/ref ids.
- The expansion uses the new composite `idx_refs_occurrence` index
  (`file_id,start_byte,end_byte,origin`); an EXPLAIN gate covers both stages.
  Dense untargeted ref rows are bounded independently of target tuples and
  produce explicit `evidence_partial`/`primary_is_final=false`.
- Each reference exposes lossless `origins`, `primary_conflict`,
  `primary_is_final`, `evidence_partial`/`partial_reason`, `untargeted_origins`
  and per-tuple `evidence[]` (`origin`, raw/canonical target, rank,
  confidence, status, relation, via_alias).
- Scalar relation/rank/confidence come from the selected identity's real
  tuples only; mixed ranks or confidences become `mixed`/null. Per-origin
  L1→SCIP alias navigation matches the point query, and alias pairs count as
  one conflict group.
- Fixtures cover two ref ids/two origins A-vs-B primaries, A rank0/rank1 mixed
  with an unrelated exact B, explicit origin, comma-containing origin, alias,
  stable paging, an EXPLAIN plan gate over 2k unrelated refs, a dense
  untargeted HTTP partial response, and index-format 20 rebuild.

### #47 (commit `7a9da1b`)

- Span selection chooses cap+1 distinct byte ranges, builds the boundary range
  too, runs the overlap sweep over all of them, then truncates to cap. A real
  boundary overlap becomes `ambiguous`, not partial/resolved.
- A page-boundary probe reads only the earliest omitted range start per layer.
  If it overlaps a returned span, that span gets an explicit overlap-coverage
  `partial_reason`; later omitted ranges cannot overlap because ranges are
  sorted by start.
- Budget and boundary coverage are independent per layer: a cut layer uses its
  last cut key start as a conservative coverage frontier and marks retained
  spans ending after it, even when the other layer also hits a budget. A
  non-cut layer still probes its own omitted boundary. Three-range overlap,
  combined budget+omitted overlap, and disjoint controls cover both sides.
- A separate evidence row budget marks only the cut range `incomplete`;
  unrelated complete definitions stay final.
- Real overlap ambiguity no longer gets `partial_reason` or a fabricated
  `candidate_count`; the observed canonical union count is kept (null when
  unknown), and the web keeps ambiguous spans clickable.
- Ref canonicalization is per evidence origin, including alias visibility; the
  cache key includes `(alias symbol, origin)`. Fixtures cover same-range
  multi-origin refs at cap=1, cap-boundary overlap, omitted-range coverage,
  alias only navigable in one origin, dense row-budget cut, and an independent
  complete definition.

### #51 (commit `db2965e`)

- C/C++ tag specifiers are classified in source order. Standalone forwards,
  typedef tags and prototype-local first mentions stay declarations; a
  bodyless tag that is already visible becomes a reference.
- Tag declarations and references share the same lexical scope marker:
  block-local tags use `<block@...>`, prototype-local tags use
  `<prototype@...>`, and same-block forward + full definition merge.
- References bind to the nearest visible tag declaration, so inner shadow wins
  over the file-scope tag; sibling blocks stay distinct; leaving a block falls
  back to the outer tag. Prototype tags are marked local.
- C tag namespace is separated from the typedef namespace: only explicit
  `struct/union/enum/class S` names get tag bindings; bare `S` stays a typedef
  candidate. The reviewer's typedef + inner struct example has parser and
  index/point fixtures, and the earlier shadow positives are retained.
- Reopened scope/role boundary: `nearest_scope_is_function` now checks any
  enclosing function in the outermost-first chain, so a namespace + function
  + nested class tag is local and cannot leak into a sibling function or an
  includer. Fixture covers same-file point/refs.
- C++ class-body `struct Inner;` is a standalone field tag declaration, not a
  field symbol or a use; it merges with the full definition and the later
  `struct Inner *p` binds the class scope. Parser/index fixtures added.
- Extractor 19 reindexes the deployed snapshot.

### #52 (commit `0142364` + `b4d0467`, deployed `0771352`)

- The extractor-19 field guard skipped every `field_declaration` without a
  tree-sitter `declarator`. Decorated real fields produce a nested
  declarator-less `field_declaration` (`itk_settable_self;`), so
  `XNU_PTRAUTH_SIGNED_PTR`, `__sized_by`, `__counted_by` and
  `STAILQ_ENTRY` members disappeared.
- The guard now skips only tag-only declarations/definitions (`struct Inner;`,
  `struct Inner { ... };`, `class Foo : ...`), including tab/comment-separated
  keywords, while keeping a tag body followed by a real declarator
  (`struct Inner { ... } value;`, `union { ... } member;`). Tests cover exact
  byte ranges, containers, role, no tag-name Field, and no decorated-macro
  Field.
- Extractor bumped 20→21 because extractor-20 facts had already been
  published and reused a stale cache when rules changed. Index fixtures now
  compare an incremental v2 build against a first build in an empty
  directory.
- Same-corpus production `20→21` diff (`gen-1797386391569` →
  `gen-1797388305216`, MIG unchanged): 405,375→405,479 symbols,
  488,212→488,316 locations, 2,202,798→2,202,698 refs. **No identities were
  removed; +104 fields were restored**, including `ifcq_disc_slots`,
  `ip6_un1`, `itk_settable_self`, `bpfp_header`. Data:
  `docs/data/extractor-diff-20-21.json`. No old total was targeted.

### #52 extractor 21→36 correction (binary `ec8aacd`)

Review found that the extractor-21 guard still dropped legal members:

```cpp
struct T { struct Foo f{}; struct ns::Foo other; struct Foo *p{}; };
virtual LIBKERN_RETURNS_NOT_RETAINED IOService * probe(...);
uint8_t * __counted_by(len) data;
```

- The guard is now declarator-first: a `field_declaration` with an explicit
  declarator is never dropped (`f{}`, `ns::Foo other`, `*p{}`). Only a
  declarator-less tag-specifier type is treated as a tag-only declaration.
- Truncated decorators (`... MACRO("x")`) are skipped only when the chain is
  not a real signature. Real methods hidden behind return-type/override
  macros are classified as functions again (`probe`, `matchLocation`,
  `getBytesNoCopy`, `tellChangeDown`, `initWithSpecification`).
- A trailing `ERROR` identifier after a macro declarator is recovered as the
  real field (`__counted_by(len) data` keeps `data`, not the macro name).
  The field does not inherit the macro argument list as `params`.
- Extractor bumped 21→36 while iterating. Intermediate extractor 23/25
  snapshots were superseded and are not claimed as correct.
- Extractor 28 also follows parenthesized declarators, so function-pointer
  members and aliases get their real name instead of the return type:
  `void (*ifc_create)(...)` was previously a field named `errno_t`;
  `typedef errno_t (*image4_cs_trap_handler_t)(...)` was an alias named
  `errno_t`. These are name corrections, not new code.
- Extractor 29 makes name, role and params come from one `MemberDecl`
  decision. `unsigned char *__counted_by(len) data;` is now Field/definition
  with no params; `void f(int) CONST;` and `void g(int) OVERRIDE;` are
  Function/declaration named `f`/`g` with params `(int)`. Unit and index
  fixtures assert the byte ranges and that `CONST`/`OVERRIDE` do not
  impersonate a Field/Function.
- `28→29` diff (`gen-1797395336484` → `gen-1797396520656`): symbols
  406,764→406,524, locations 489,728→489,732, refs unchanged at 2,201,280.
  Removed: 486 fields, 35 functions; added: 246 functions, 35 fields. The
  removed fields were real file-scope function declarations that the old
  guard listed as fields (e.g. `nd6_drain`, `tcp_trace`); the removed
  functions were decorated C++ fields now correctly Field/definition (e.g.
  `i4b_bytes`, `bd_filter`, `data`). Confirmed removals: 0.
- Extractor 30/31 tightened the fallback: a trailing identifier is only
  recovered when the declarator is plain or macro-shaped. This keeps
  `void (*cb)(int) CONST;` as `cb` instead of `CONST`, and also restores the
  real field after a leading type macro
  (`ACPI_TABLE_HEADER_DEF ACPI_GENERIC_ADDRESS EcControl;` → `EcControl`,
  not `ACPI_GENERIC_ADDRESS`). Unit fixture covers both shapes.
- `29→31` final diff (`gen-1797396520656` → `gen-1797397704358`): symbols
  406,524→406,517, locations 489,732 unchanged, refs 2,201,280 unchanged.
  Removed 62 fields, added 55; confirmed 0. Remaining churn is macro/name
  cleanup; 30 was superseded by 31.
- Extractor 32 drops standalone override decorators parsed as a separate
  bare `field_declaration` after a complete method: 117
  `APPLE_KEXT_OVERRIDE`/`APPLE_KEXT_DEPRECATED` phantom fields removed, no
  symbols added, locations 489,732→489,298, refs +434 now resolve to the
  real methods. Extractor 33 also skips intervening comments and removes one
  more such field. Seven attribute fields remain where the previous method
  has only unnamed class-type parameters and the AST cannot prove it is a
  signature; this is documented as a limit instead of guessing.
- Extractor 34/35 use visible function-like macro definitions as evidence:
  `int *DECORATE() a;`, `struct P *DECORATE() b;`, `DECORATOR(int) c` and
  `struct P *DECORATOR(int) d` are Field/definition named `a`/`b`/`c`/`d`.
  When there is no trailing field identifier, a real declaration that shares
  a conditional macro-stub name stays Function
  (`tcp_add_fsw_flow`, `tcp_del_fsw_flow`). Comments inside a parameter list
  no longer hide a method (`void f(int /* arg */) CONST;`,
  `task_find_region_details`).
- Extractor 36 makes function-like macro evidence position- and branch-aware:
  a macro definition is only a decorator when it is before the declaration,
  not invalidated by a visible `#undef`, and in the same `#if`/`#else`
  branch. `#define f(...)` + `#undef f` before `void f(int) CONST;`, or a
  `#ifdef STUBS` stub in the opposite branch, keep `f` as
  Function/declaration `(int)` and do not create a `CONST` Field. Totals
  unchanged versus 35 across XNU.
- Final same-corpus `21→36` diff (`gen-1797388305216` →
  `gen-1797402543319`, MIG unchanged): symbols 405,479→406,399, locations
  488,316→489,297, refs 2,202,698→2,201,715. Removed identities: 1,256
  fields, 36 functions, 217 aliases, 54 variables; added: 937 fields, 582
  functions, 607 aliases, 357 variables. Most churn is the wrong-name
  correction and function/field role correction above; for example old
  `errno_t#(...)` identities disappear in favour of `ifc_create`,
  `ni_dequeue`, `image4_cs_trap_handler_t`. Confirmed same
  path/name/range+role removals are still only 4, all tag duplicates
  (`in6_nbrinfo_64`, `in6_defrouter_64`, `in6_route_info`,
  `in6_route_info_64`): the old build emitted both `struct` and a phantom
  `field` at the tag range; the new build emits only the struct. Everything
  else is a candidate range/role/scope change, not claimed as lossless.
- Online verification after restarting the pinned server: `pf_state_expires`
  (declaration+definition function), `matchLocation`/`probe`/`getBytesNoCopy`
  as functions, `itk_settable_self`, `bpfp_header`, `ifcq_disc_slots`,
  `ip6_un1` as fields with byte ranges on the real identifiers;
  `ifc_create`/`ni_dequeue` fields and `image4_cs_trap_handler_t` alias have
  their real names and ranges.
- Known remaining limitation: standalone decorator tokens that tree-sitter
  parses as a separate bare `field_declaration` may still appear as a
  field. Extractor 32/33 removed 118 such method decorators; 7 remain where
  the previous method has only unnamed class-type parameters and the AST
  cannot prove it is a signature. `XNU_PTRAUTH_SIGNED_PTR` no longer does.
- Deployed: binary `ec8aacd`, web `0a1c51a`, index
  `gen-1797402543319`, extractor 36, format 21. The long-running server had
  to be restarted after every reindex; before that it served the pinned
  previous snapshot. `deploy/artifact-manifest.json` was regenerated with
  `SOURCE_COMMIT=ec8aacd` and reports binary/index/live
  generation, served web hashes and source metadata all consistent.

### Earlier prerequisite work

- `384df9f`: extractor 8, attribute argument/builtin evidence fixes, search
  mode intent isolation, project config startup validation.
- `c107a6a`: recorded user directory navigation after deep links.
- Deployment `0771352` (binary) + `0a1c51a` (web); index
  `gen-1797388305216`, extractor 21, format 21; compatible.
