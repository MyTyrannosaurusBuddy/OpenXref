# API v1 contract slice: search + file/spans + fixed find + context + paged history

`docs/api/openapi-v1.yaml` and `docs/api/schemas/*.schema.json` are a
**validation slice of the existing HTTP v1 implementation**, not a new API or
a change to any response:

- `GET /api/v1/search` → `search-response.schema.json` (unchanged closed
  eight-field response; #273 adds only the explicit optional `mount` query
  selector contract below without altering the response shape or adding a scope
  echo; #309 adds the explicit opt-in `scope_evidence=1` branch returning the
  separate closed nine-field `search-scope-response.schema.json` with
  evaluator-resolved canonical `mount` evidence while omitting the opt-in keeps
  the old eight-field shape byte-compatible)
- `GET /api/v1/search/literal` → `search-literal-response.schema.json` (#315;
  closed fourteen-field explicit opt-in normal loaded-snapshot thin adapter over
  #314 `Searcher::search_literal_fulltext_page_with_checkpoint`: strict
  once-decoded four-key `snapshot_id/q/limit/cursor` whitelist, fixed #314
  budgets not caller-adjustable, ordered non-overlapping `SearchHit` rows with
  raw UTF-8 byte offsets and 1-based line/UTF-8 byte column plus UTF-16 snippet
  highlights, `outcome=exhausted|has_more|budget_exhausted`, opaque bounded
  `next_cursor`, `continuable == next_cursor != null`, `global_no_match` true
  only for first-page empty exhausted, terminal zero-hit budget_exhausted, no
  fabricated total, complete per-page work evidence, 2 MiB response cap 413,
  shared admission/execution deadline gates including render/post-serialization,
  HEAD 405 Allow GET; HTTP-only, not retained/CLI/MCP/context/Web)
- `GET /api/v1/file` → `file-response.schema.json`
- `GET /api/v1/file/find` → `file-find-response.schema.json` (#156)
- `GET /api/v1/file/blame` → `file-blame-response.schema.json` (#217; closed
  sixteen-field bounded fixed-snapshot 1-based closed line-range blame
  response: validated normalized request path, strict lowercase full 40/64
  hex recorded_commit and line.commit OIDs, fixed max_lines=200/
  max_output_bytes=262144/timeout_ms=5000/moves_copies_followed=false/fixed
  attribution note, consecutive line_number prefix lines with opaque
  verbatim porcelain source_path/original_line, bounded output_bytes and
  unique ordered incomplete_reasons with complete/truncated/shallow
  coupling)
- `GET /api/v1/file/history` → `file-history-response.schema.json` (#220;
  closed fifteen-field recent single-file fixed-snapshot history response:
  validated normalized literal path echo, strict lowercase full 40/64-hex
  recorded_commit/entry commit/parents[] OIDs, limit/max_commits_scanned/
  max_output_bytes bounds, closed seven-field commit metadata entries with
  opaque lossy text and signed i64 Unix-second times, exact Rust
  serde_json::to_vec compact output_bytes sum, fixed renames_followed=false/
  RENAME_BOUNDARY_NOTE and unique ordered cap/shallow incomplete_reasons with
  complete/truncated/shallow coupling; local helper invariants include
  output_byte_limit_reached => entries<min(limit,commits_scanned) and unique
  entry commit identities plus independent raw Git oracle; distinct from
  paged history/pages)
- `GET /api/v1/symbols/details` → `symbol-details-response.schema.json`
  (#286; closed twenty-four-field default read-only fixed-snapshot selected
  symbol metadata plus bounded multi-location response, a thin adapter over
  #284 Searcher::symbol_details; strict required snapshot_id/symbol_id plus
  optional location_limit/max_output_bytes/max_source_read_bytes once-decoded
  query whitelist, pin byte-literal/409 and #105 symbol_id semantics, exact
  raw metadata/nullable fields, strictly ascending raw location_id evidence
  with 0-based UTF-8 byte offsets and raw 1-based byte line/col (never UTF-16),
  located/no_stored_locations/no_readable_location, nullable partial with
  location_limit/output_byte_budget/source_read_budget/invalid_location_rows
  and matching work counts, exact compact-core output_bytes not HTTP bytes,
  typed 404 not_found/500 symbol_details_output_byte_budget_too_small/
  sanitized 500 internal, explicit HEAD 405 Allow GET; #286 added only this
  endpoint with no new feature/limit (current default is 37/35/76 including
  #293's default relationship neighborhood endpoint/feature/limits and #315's
  literal endpoint/feature/detail))
- `GET /api/v1/symbols/relationship-neighborhood` →
  `relationship-neighborhood-response.schema.json` (#293; closed thirteen-field
  default read-only fixed-snapshot single-origin depth-1..=2 bounded raw SCIP
  relationship neighborhood response, a thin adapter over #282
  Searcher::relationship_neighborhood: snapshot/root/origin/direction/depth/
  max_nodes/max_edges/max_output_bytes echoes, unique discovery-order nodes,
  unmodified raw RelationshipEdge rows (both endpoints in nodes, origin purity),
  exact compact-core output_bytes, nullable partial and closed work counters;
  strict eight-parameter query whitelist with once form/percent decode, raw
  byte-literal pin/409 priority, strict positive i64 symbol_id, non-empty
  NUL-free origin, strict direction, no-clamp budgets 1..=2/1..=64/1..=100/
  1..=262144, unknown handle 404, legacy format-22 missing origin index 409,
  root-budget-too-small 400, sanitized 500 internal, explicit HEAD 405 Allow
  GET; default route adds endpoint, features.relationship_neighborhood=true and
  five relationship_neighborhood_* limits: default capabilities 37/35/76)
- `GET /api/v1/file/mount-history` → `mount-history-response.schema.json`
  (#262/#266; closed eighteen-field explicit opt-in fixed-snapshot
  single-authorized-mount recent file history response: fixed snapshot_id/
  mount/project_name/recorded_commit/workspace_path/repo_relative_path plus
  the complete #70 bounded history fields, entries, partial flags and reasons;
  route unregistered in the default router/default CLI serve without
  --mount-history-root or embedder constructor (404 without static_dir;
  existing SPA static fallback HTML when a static index is configured, never
  mount-history JSON); CLI opt-in is repeatable MOUNT=ABSOLUTE_LOCAL_ROOT
  local loopback-only (first '=' split, normalized mount key, platform-absolute
  root), explicit HEAD 405/Allow GET, strict five-parameter query whitelist with
  once form/percent decode, raw byte-literal pin/path, absolute-path-shaped
  project_name rejected typed 409, no local absolute root or workspace
  provenance leak, default/retained/no-opt-in capabilities (37/35/76) and #70
  route unchanged; when the explicit opt-in route is registered capabilities
  add only features.mount_file_history=true and the
  /api/v1/file/mount-history endpoint (38 endpoints/36 features, 76 limits
  unchanged, coupled by schema/validator, no roots/mappings/object storage);
  response entries reuse the closed seven-field FileHistoryEntry model)
- `GET /api/v1/file/mount-blame` → `mount-blame-response.schema.json`
  (#283/#285; closed nineteen-field explicit opt-in fixed-snapshot
  single-authorized-mount bounded line-range blame response: fixed
  snapshot_id/mount/project_name/recorded_commit/workspace_path/
  repo_relative_path plus the complete #217 FileBlame core projection;
  route registered only by explicit embedding constructors or #285 repeatable
  local loopback-only CLI `--mount-blame-root MOUNT=ABSOLUTE_LOCAL_ROOT` with
  an independent AuthorizedMountRoot list, default/retained/mount-history-only
  routers return 404 or static SPA HTML; explicit HEAD 405/Allow GET; strict
  required four-parameter query whitelist with once form/percent decode, raw
  byte-literal pin/path, fixed 200/262144/5000 budgets, repo-relative
  porcelain source_path, no host root/provenance/Git stderr leak;
  default/retained/no-opt-in capabilities stay 37/35/76 and only actual
  mount-blame registration adds coupled features.mount_file_blame=true +
  endpoint independently from #279)
- `GET /api/v1/file/mount-diff` → `mount-file-diff-response.schema.json`
  (#292; closed twenty-six-field explicit embedder fixed-pair opt-in
  fixed-snapshot single-authorized-mount same-path text diff response:
  old/new snapshot pins, public mount/project_name/old_recorded_commit/
  new_recorded_commit/workspace_path/repo_relative_path/path identity plus the
  complete #80 diff core projection with dynamic bounded FileDiffOptions
  (context_lines fixed 3, max_output_bytes 1..=1048576 default 262144,
  max_lines 1..=10000 default 2000, timeout_ms 1..=30000 default 5000) and
  fixed DIFF_SEMANTICS_NOTE; registered only by explicit
  router_with_workers_and_mount_file_diff with already-loaded fixed old/new
  pools and one shared AuthorizedMountRoot mapping; unregistered in
  default/retained/other opt-ins (404 or static SPA HTML); explicit HEAD
  405/Allow GET; strict required three-parameter query whitelist plus three
  bounded #80 options with once form/percent decode, duplicate/unknown/
  malformed/out-of-range 400, raw byte-literal pins (swapped/padded/unknown
  409 snapshot_mismatch before Git), A=A legal fixed pair, never exposes local
  roots/mappings/Git stderr/host paths; independent
  check_mount_file_diff_data_semantics projects shared diff fields into
  check_file_diff_data_semantics with effective budgets; default capabilities
  stay 37/35/76 and registration adds only endpoint/feature/closed
  mount_file_diff_pair, 38/36/76)
- `GET /api/v1/file/diff` → `file-diff-response.schema.json` (#223; closed
  twenty-field fixed-snapshot-pair single-file text diff response with closed
  six-field hunks and four-field lines, fixed context_lines=3/
  max_output_bytes=262144/max_lines=2000/timeout_ms=5000 and fixed
  DIFF_SEMANTICS_NOTE, strict lowercase 40/64-hex commit/blob OIDs, same_blob
  iff old_blob==new_blob including shallow same_blob complete=false with only
  shallow_repository, independent @@ header parsing/sequential coordinates/
  marker placement/hunk ordering/line_count sum/output cap local rules in
  check_file_diff_data_semantics, and independent raw Git diff/ls-tree/
  cat-file blob oracle; not #170 MCP behavior)
- `GET /api/v1/directory/history` → `directory-history-response.schema.json`
  (#226; closed sixteen-field fixed-snapshot first-parent single-directory
  history response: validated normalized literal directory path echo, exact
  raw byte-literal snapshot pin, strict four-query-parameter whitelist with
  once form/percent decode, fixed budgets max_commits_scanned 1..=4096
  default 256 / max_output_bytes 1..=1048576 default 262144, closed
  seven-field FileHistoryEntry metadata entries, strict lowercase full 40/64
  hex recorded_commit/entry commit/parents OIDs, exact Rust
  serde_json::to_vec compact output_bytes sum, fixed renames_followed=false/
  DIRECTORY_RENAME_BOUNDARY_NOTE, unique ordered
  [commit_scan_limit_reached, output_byte_limit_reached, shallow_repository]
  reasons with real has_next/range_exhausted/complete/truncated/shallow
  coupling, and independent raw Git first-parent/tree-OID/commit oracle;
  independent from /directory/history/pages)
- `GET /api/v1/symbols/name-prefix` → `symbol-name-prefix-response.schema.json`
  (#228; closed five-field fixed-snapshot literal UTF-8 prefix Top-K identity
  response: snapshot_id non-empty raw byte-literal loaded pin, literal prefix
  echo UTF-8 non-empty/NUL-free/<=4096 bytes, limit 1..=100 default 20, closed
  six-field stored identity entries symbol_id/name/scheme/kind/lang/container
  with container NULL=>null, name UTF-8 byte + symbol_id ascending order,
  unique symbol_id, every name byte-literal starts_with prefix, entries<=limit,
  truncated=>len==limit / len<limit=>truncated=false exact-K vs K+1 lookahead,
  no location/total/cursor/work; independent SQLite rows + raw Git blob oracle)
- `GET /api/v1/files/basename` → `file-basename-response.schema.json` (#229;
  closed five-field fixed-snapshot exact final-segment basename Top-K metadata
  response: safe-component snapshot_id pin, literal basename echo non-empty/
  NUL-slash-backslash-free/<=4096 bytes, limit 1..=100 default 20, closed
  four-field file rows path/lang/size/mtime with opaque path/lang, BasenameEntry
  u64 size 0..=2^64-1 and SQLite i64 mtime, nondecreasing full-path UTF-8 byte
  order with equal paths following internal id (duplicate/identical rows legal;
  no uniqueItems), path final segment byte-literal equals basename, files<=limit,
  truncated=>len==limit / len<limit=>truncated=false exact-K vs K+1 lookahead,
  no file_id/total/cursor/complete/work; independent SQLite files rows + raw Git
  ls-tree/blob oracle); explicit optional `mount` requests use
  `file-basename-mount-response.schema.json` (#300; closed seven-field opt-in
  response adding literal mount echo and direct #278 BasenameMountTopKWork work,
  unscoped five-field schema unchanged)
- `GET /api/v1/xref` → `xref-response.schema.json` (#186; also shared
  verbatim by `POST /api/v1/context` kind=xref success item data)
- `GET /api/v1/refs` → `refs-response.schema.json` (#187; shared closed
  legacy/exact_path contract also used by `POST /api/v1/context` kind=refs
  success item data)
- `GET /api/v1/relationships` → `relationships-response.schema.json` (#189;
  shared closed 7-field page / 12-field edge contract also used by
  `POST /api/v1/context` kind=relationships success item data)
- `GET /api/v1/workspace` → `workspace-response.schema.json` (#190; closed
  workspace identity, repositories/selection, captured source revision and
  runtime_build provenance response)
- `GET /api/v1/capabilities` → `capabilities-response.schema.json` (#193;
  closed discovery/effective-limit response: current fixed 36-endpoint
  inventory, 76 limit keys, 35 feature flags, detail objects including
  `literal_fulltext_cursor`, 18-language matrix and optional `file_diff_pair`
  coupled to `features.file_diff`)
- `GET /api/v1/stats` → `stats-response.schema.json` (#195; closed
  fixed-snapshot stats and semantic coverage response: loaded
  snapshot_id/generation, running-binary build, files/symbols/refs/indexed_files
  counts, ordered 18-language file grouping, (origin,state) coverage rows,
  distinct uncovered snapshot files, skipped SCIP documents and nullable
  active origin)
- `GET /api/v1/health` → `health-response.schema.json` (#197; closed loaded
  snapshot readiness/admission telemetry: status/liveness/readiness/ready,
  stable loader-preserving `failed_checks` (content_pack suffix/duplicates
  preserved; four fixed diagnostics singleton), overloaded,
  snapshot_id/loaded_generation, workers/active_jobs/available_workers/
  queue_timeout_ms, process-local AdmissionStats and running-binary build
  identity; always HTTP 200 for GET/HEAD including degraded, arbitrary query
  ignored)
- `GET /api/v1/symbols` → `symbols-response.schema.json` (#202; closed
  representative symbol navigation response: snapshot_id, symbols[] with
  SQLite i64 symbol_id / opaque stored strings / 0-based u32 byte+UTF-16
  coordinates, next_offset and complete; stateless offset pagination with
  exact-name-first `(name = ?) DESC, length(name), name, id` ordering,
  definition-first representative location and legal complete=false/
  next_offset=null at the 10000 offset cap)
- `GET /api/v1/files` → `files-response.schema.json` (#205; closed
  path-substring file metadata response: snapshot_id, files[] with stored
  repo-relative path / NOT NULL lang string / SQLite i64 size+mtime,
  next_offset and complete; escaped literal LIKE substring match, SQLite
  BINARY ORDER BY path and legal complete=false/next_offset=null at the
  10000 offset cap)
- `GET /api/v1/tree` → `tree-response.schema.json` (#207; closed `oneOf`
  legacy {snapshot_id, entries} with no 500-item cap / opt-in paginated
  {snapshot_id, entries, complete, next_cursor} with strict 1..=500 limit,
  depth clamp 1..=3 legacy-only pagination at effective depth 1, dir-first
  UTF-8 byte ordering, dir metadata nullable/absent values vs file
  lang/size(u64)/mtime(i64), stateless `tree1:` cursor binding and
  complete==next_cursor-null coupling)
- `GET /api/v1/tree/descendants` → `tree-descendants-response.schema.json`
  (#215; closed six-field bounded recursive descendant-directory Top-K
  response {snapshot_id, directory, limit, entries, truncated, work}, closed
  {path} entries ordered by UTF-8 bytes and excluding queried self/files/
  sibling prefixes, fixed algorithm identifier and query-time usize work
  counters; explicit loopback opt-in and explicit HEAD 405/Allow: GET; a
  loadable SQLite metadata boundary with noncanonical stored directory keys is
  accepted as opaque non-empty entry strings)
- `GET /api/v1/include` → `include-response.schema.json` (#209; closed
  `oneOf` normal {snapshot_id,path,line,target,truncated,status,targets} /
  invalid-occurrence {...,reason} response; opaque echoed path/target,
  nullable 0-based u32 line, target coordinates 0/0, UTF-8 sorted unique
  candidates with 64 cap, status/truncated/count coupling and fixed invalid
  occurrence reason)
- `GET /api/v1/xref/spans` → `spans-response.schema.json`
- `POST /api/v1/context` → `context-request.schema.json` (closed request) and
  `context-response.schema.json` (closed HTTP 200 envelope/item wrapper) (#183);
  failed item errors reuse the unchanged closed
  `context-item-error.schema.json`
- `GET /api/v1/file/history/pages` and
  `GET /api/v1/directory/history/pages` → shared
  `history-pages-response.schema.json` (#180), closed
  `history-pages-entry.schema.json`, and structured
  `history-pages-query.schema.json`
- shared typed error envelope → `error.schema.json` (unchanged by #183; it
  still does not include batch item-local codes)

The six pre-existing OpenAPI paths above are unchanged; #183 adds the seventh
existing endpoint path `POST /api/v1/context` with the models above. #186
adds only the eighth existing endpoint path `GET /api/v1/xref` (documenting
the already-implemented route) so its 200 response schema can be shared via
`$ref` with context xref data; #187 adds only the ninth existing endpoint path
`GET /api/v1/refs` (also documentation-only) so its 200 response schema can be
shared via `$ref` with context refs data; #189 adds only the tenth existing
endpoint path `GET /api/v1/relationships` (also documentation-only, GET-only
registration with axum's default HEAD handling rather than an explicit HEAD
405) so its 200 response schema can be shared via `$ref` with context
relationships data; #190 adds only the eleventh existing endpoint path
`GET /api/v1/workspace` (documentation-only, GET-only registration with the
same default HEAD handling) for its identity/captured-provenance response;
#193 adds only the twelfth existing endpoint path `GET /api/v1/capabilities`
(documentation-only, GET-only registration with the same default HEAD handling
and no query parameters or pin discovery) for its discovery/effective-limit
response; #195 adds only the thirteenth existing endpoint path
`GET /api/v1/stats` (documentation-only, GET-only registration with axum
default HEAD 200 empty body, optional validating snapshot_id query, no RawQuery
whitelist: unknown query ignored, duplicate snapshot_id typed 400) for its
fixed-snapshot counts and semantic coverage response; #197 adds only the
fourteenth existing endpoint path `GET /api/v1/health` (documentation-only,
GET-only registration with axum's default GET-fallback HEAD, no query
parameters/pin discovery, arbitrary query ignored, always HTTP 200 including
degraded) for its readiness/admission telemetry response; #202 adds only the
fifteenth existing endpoint path `GET /api/v1/symbols` (documentation-only,
GET-only registration with axum's default GET-fallback HEAD, required name +
optional snapshot_id/limit/offset/role query, origin rejected even empty,
stateless offset pagination) for its representative-location/navigation
response; #205 adds only the sixteenth existing endpoint path
`GET /api/v1/files` (documentation-only, GET-only registration with axum's
default GET-fallback HEAD, required path + optional snapshot_id/limit/offset
query, unknown parameters ignored, stateless offset pagination) for its
path-substring file-metadata response; #207 adds only the seventeenth existing
endpoint path `GET /api/v1/tree` (documentation-only, GET-only registration
with axum's default GET-fallback HEAD, optional snapshot_id/path/depth/limit/
cursor query, legacy vs explicit direct-children cursor pagination) for its
directory-listing response. No other previously undeclared route is
added. The OpenAPI path-set
expectation moves 8 -> 9 for #187, 9 -> 10 for #189, 10 -> 11 exactly for #190,
11 -> 12 exactly for #193, 12 -> 13 exactly for #195, 13 -> 14 exactly for #197,
14 -> 15 exactly for #202, 15 -> 16 exactly for #205, 16 -> 17 exactly for
#207, 17 -> 18 exactly for #209 (`GET /api/v1/include`, documentation-only,
GET-only registration with axum's default GET-fallback HEAD, required
path/target + optional line/quoted/snapshot_id, rejected origin), 18 -> 19
exactly for #213 (`GET /api/v1/file/symbols`, documentation-only, GET-only
registration with axum's default GET-fallback HEAD, required path + optional
snapshot_id/limit/include_variables/include_fields, rejected origin), and
19 -> 20 exactly for #215 (`GET /api/v1/tree/descendants`, documentation-only,
GET registration plus explicit HEAD 405/Allow: GET, loopback opt-in, strict
snapshot_id/directory/limit query whitelist), and 20 -> 21 exactly for #217
(`GET /api/v1/file/blame`, documentation-only, GET-only with axum default
GET-fallback HEAD, strict snapshot_id/path/start_line/end_line query
whitelist, Rust-trimmed snapshot pin and fixed blame budgets), and 21 -> 22
exactly for #220 (`GET /api/v1/file/history`, documentation-only, GET-only
with axum default GET-fallback HEAD, required path + snapshot_id plus optional
limit/max_commits_scanned/max_output_bytes query, unknown extension parameters
ignored rather than strict whitelist, raw byte-literal snapshot pin with
Rust-trim only for missing/whitespace 400, fixed history budgets, immutable
manifest recorded commit and fixed authorized root fallback), and 22 -> 23
exactly for #223 (`GET /api/v1/file/diff`, documentation-only, GET-only with
axum default GET-fallback HEAD, strict three-parameter
old_snapshot_id/new_snapshot_id/path whitelist with one form decode, pair
availability before missing-value checks but after query validation, raw
non-blank byte-literal pins without trimming, fixed diff budgets and
closed 20-field response), and 23 -> 24 exactly for #226
(`GET /api/v1/directory/history`, documentation-only, GET registration plus
explicit HEAD 405/Allow: GET/empty body with zero Git trace, strict
four-parameter snapshot_id/path/max_commits_scanned/max_output_bytes
whitelist with once form/percent decode, raw non-blank byte-literal pin
without trimming (blank/whitespace-only 400), fixed budgets 256/4096 and
262144/1048576, clean manifest source_revision recorded commit, authorized
root fallback, closed 16-field response and independent raw Git first-parent
tree-OID/commit oracle; distinct from paged directory history/pages), and
24 -> 25 exactly for #228 (`GET /api/v1/symbols/name-prefix`,
documentation-only, GET registration plus explicit HEAD 405/Allow: GET/empty
body, strict three-parameter snapshot_id/prefix/limit whitelist with once
form/percent decode, non-empty raw pin byte-literal without trim and
empty-only 400 with legal loaded LF/CR/whitespace generation ids, literal
UTF-8 prefix non-empty/NUL-free/<=4096 bytes, strict limit 1..=100 default 20
leading zeros never clamped, closed five-field response with six-field
identity entries ordered by name UTF-8 bytes then symbol_id, K+1 truncated
semantics and independent SQLite identity rows + raw Git blob oracle; no
locations/total/cursor/work), and 25 -> 26 exactly for #229
(`GET /api/v1/files/basename`, documentation-only, GET registration plus
explicit HEAD 405/Allow: GET/empty body, strict three-parameter
snapshot_id/basename/limit whitelist with once form/percent decode, non-empty
raw pin byte-literal without trim and empty-only 400 with legal loaded LF/CR/
whitespace generation ids, literal UTF-8 basename non-empty/NUL-slash-
backslash-free/<=4096 bytes, strict limit 1..=100 default 20 leading zeros
never clamped, closed five-field response with four-field file rows ordered
by full path UTF-8 bytes, u64 size / i64 mtime, K+1 truncated semantics and
independent SQLite files rows + raw Git ls-tree/blob oracle; no file_id/total/
cursor/complete/work). No
production request execution logic, response
shape, MCP local schema, default HTTP/1/H2 transport, or public Tomcat proxy
behavior (still 405) is changed.

`/api/v1/file/find` (#156) is a thin read-only adapter over #154
`Searcher::file_literal_find`: strict four-parameter query whitelist
(`snapshot_id`/`path`/`needle`/`limit`) with each value decoded once (no
writeback/second decode), literal path/needle never trimmed, case-folded,
Unicode-normalized, split or interpreted as glob/regex. `limit` is strict
decimal 1..=200 with default 20 and is never clamped. Errors stay typed:
`400 bad_request` for invalid path/needle/limit/query encoding, `404
not_found` for a missing or capture-skipped file, `409 snapshot_mismatch` with
pin priority for a wrong snapshot, and a fixed sanitized `409
file_content_unavailable` (or sanitized `500 internal`) for binary,
non-UTF-8, unavailable or storage failures — never flattened to a 200
no-match and never echoing source bytes, SQL or local paths. Responses map the
#154 page field-for-field (`snapshot_id`, `path`, `needle`, `limit`,
`entries[]` with 0-based half-open UTF-16 `line/character/end_line/end_character`
plus raw `byte_start/byte_end`, `outcome` in `complete`/`truncated`/
`budget_exhausted`, and `work` counters); empty `entries` with
`budget_exhausted` is partial/unknown, not no-match, and no total/cursor/
snippet/full-search fallback is returned. `work.scan_budget_bytes` is the
fixed 8 MiB logical source budget; `work.bytes_read` is the logical byte
length of the validated complete-UTF-8 content prefix (not OS physical I/O or
CPU repeated-access count). `HEAD` returns `405` with `Allow: GET` and zero
query/read side effects.

## `GET /api/v1/search` explicit mount selector (#273)

`GET /api/v1/search` retains its closed eight-field
`search-response.schema.json` shape (`snapshot_id`, `hits`, `next_offset`,
`complete`, `truncated`, `candidate_files`, `scanned_files`, `full_scan`), with
no added scope/echo field unless the separate #309 `scope_evidence=1` opt-in
is present. When `mount` is absent the request, defaults
(`limit=100`, `offset=0`), limit clamp `1..=200`, offset bound `0..=10000`,
decoding policy, response bytes, error priority and context/MCP/CLI behavior
are unchanged. When `mount` is present:

- The selector must be a literal, non-empty, normalized workspace-relative
  mount identity from the fixed snapshot's `workspace_repositories` catalog.
  It is decoded exactly once as form/percent (legal spaces, Unicode, `+` via
  `%2B`, literal `%` via `%25`, no second decode); no trim, Unicode
  normalization, case rewriting, project-name/glob/regex or subdirectory
  matching is performed. Empty/non-normalized selectors are fixed safe
  `400 bad_request`.
- An explicit top-level non-empty exact `snapshot_id` is required. Missing or
  empty pin is `400 bad_request`; any non-empty wrong/padded/`CURRENT`/
  old-generation pin is `409 snapshot_mismatch` before mount selector semantics,
  with no CURRENT read, cross-generation fallback or silent unscoped downgrade.
- For a scoped request, decoded duplicate `mount`/`snapshot_id` keys (including
  percent-encoded key variants) and malformed percent/UTF-8 in query pairs are
  rejected with fixed safe `400 bad_request` before admission. Requests without
  `mount` keep the existing decode/validation policy.
- The shared HTTP search core passes the selector to the #272
  `search_in_mount_with_checkpoint_and_budget` evaluator (not HTTP
  post-filtering of unscoped hits) and reuses existing ordering, pagination,
  `offset<=10000`, `limit` clamp `1..=200`, top-K, UTF-16 rendering, work and
  execution deadlines in the mount-owned candidate universe. Invalid/unknown/
  unavailable selectors fail before candidate content reads.
- Typed error envelope codes (fixed safe messages, no selector/host-path/
  manifest-metadata echo): `400 bad_request` for malformed/empty/non-normalized
  selector or scoped query decoding; `404 not_found` for unknown mount or mount
  outside the captured `selected_mounts`; `409
  mount_search_catalog_unavailable` for snapshots without an explicit workspace
  mount catalog (legacy/single-repo/unknown); `409
  mount_search_catalog_unsupported` for malformed/unsupported catalog/selection
  metadata; `409 snapshot_mismatch` for wrong explicit pin; `504
  search_deadline_exceeded` (`retryable=false`, no `Retry-After`) for cooperative
  worker deadline expiry, preserving cancellation metrics.
- Default and opt-in retained fixed-generation adapters share the same
  `V1Search`/`v1_search_in_with_deadline_and_cancel`/shared core path, pin
  selection, queue/lease/reader ownership, HEAD GET fallback and #182 h2c cancel
  behavior. Without #309 opt-in, scope remains HTTP selector only: no response
  schema field, context item field, MCP tool, CLI, Web UI, query-language
  `repo:`, federation, deployment/GC or permission extension.

## Opt-in `GET /api/v1/search` response scope evidence (#309)

`GET /api/v1/search` adds only an explicit opt-in query flag
`scope_evidence=1` (the raw query has a once-decoded key `scope_evidence`
whose strictly once form/percent/UTF-8 decoded value is exactly `1`). Without
that key every old request (unscoped, #273 mount-scoped, #275 Web, context/
MCP/CLI) keeps its request validation policy, closed eight-field
`search-response.schema.json` response byte-for-byte and limit/offset/sort/
budget behavior unchanged; no new endpoint, capability bit, feature, limit or
index format is added.

When opt-in is present the request requires both an explicit non-empty exact
`snapshot_id` and an explicit non-empty exact `mount` selector. The opt-in
branch uses a closed strict once-decoded query whitelist (`q`, `snapshot_id`,
`limit`, `offset`, `mount`, `scope_evidence`): malformed percent/UTF-8 in any
key/value, duplicate decoded keys (including encoded key variants), unknown
query parameters, and any opt-in value other than exactly `1` (empty, `0`,
`true`, `null`, `01`, etc.) are request-level 400 `bad_request` before
admission/candidate reads. Error priority is: HTTP raw query strict structure
and opt-in literal (`scope_evidence` must decode to exactly `1`) 400; missing/
empty explicit pin 400 and any non-empty wrong/padded/CURRENT/old pin 409
`snapshot_mismatch` (literal-400 precedes pin, while pin mismatch precedes
opt-in mount/pagination/selector; wrong pin + `scope_evidence=true` is 400,
wrong pin + valid `scope_evidence=1` + `offset>10000` or unknown mount is 409);
opt-in missing/empty mount 400 (this check does not run without opt-in, so an
empty/invalid non-opt-in mount reaches the later selector check after offset);
`limit` clamp `1..=200` (never a 400); `offset` hard bound `0..=10000`
(`offset>10000` is 400 before selector/catalog/selection on both opt-in and
#273 paths); #273 selector/catalog/selection errors (invalid selector 400,
unknown or unselected mount 404, legacy/unavailable or unsupported catalog
409); then query/deadline behavior. Failure/504 responses never include a
successful scope evidence field.

The successful 200 response uses the new closed nine-field
`search-scope-response.schema.json`: the original eight fields
(`snapshot_id`, `hits`, `next_offset`, `complete`, `truncated`,
`candidate_files`, `scanned_files`, `full_scan`) retain identical values and
the only added field is `mount`, the exact canonical mount literal returned by
the #272 evaluator-resolved `MountSearchScope` (`Searcher::
search_in_mount_with_checkpoint_and_budget_and_scope` selects the validated
catalog slot via the existing binary-search probes), never an HTTP outer-layer
echo of the request parameter. Scope evidence is present on every 200
including empty hits, `complete=false`/`truncated`/`next_offset` later pages,
short literal full scans and regex/no-finite-candidate results; it does not
depend on hit count or infer scope from hits. No post-filter, second scan,
extra source read or local budget recomputation is performed; default and
opt-in retained fixed-generation routers share the same `V1Search`/
`v1_search_in_with_deadline_and_cancel` core and preserve admission/queue/lease,
HEAD GET fallback, #182 h2c cancellation and 504 behavior.

Schema/validation boundaries are explicit: old strict `search-response.schema.json`
does not accept `mount` and continues validating all old responses; new strict
`search-scope-response.schema.json` requires `mount` and rejects actual old
eight-field responses (normal hit, empty hit and missing-field controls). The
semantic helper `check_search_scope_data_semantics` validates closed fields,
canonical mount constraints/catalog membership/requested-token equality, old
eight-field schema conformance, snapshot echo and hit path ownership under the
resolved mount. Real Git A/B multi-mount fixtures, raw Git blob/UTF-16 oracle,
default/retained TCP parity, scope K vs global K, dirty/live isolation,
error/deadline matrix and old-shape negative controls live in
`crates/xref-server/tests/search_mount_selector.rs` and
`tools/test_api_v1_schema.py`; the library resolved-scope method is tested in
`crates/xref-index/tests/mount_owned_search.rs`. The real previous binary can
be rebuilt from the safe direct parent commit in the current redacted history:
it ignores the unknown `scope_evidence=1` query parameter, still applies the
#273 mount selector, and returns the old eight-field response for both normal
and empty-tail results (equal to the new nine-field response minus `mount`),
which fails the new scoped schema and lacks scope evidence. Actual old eight-
field responses and literal old-shape fixtures remain negative controls; no
claim is made that the old binary supports the new evidence.

Coordinates are 0-based UTF-16 line/character pairs and 0-based byte offsets;
response objects are closed (`additionalProperties: false`) to the current
implementation. The OpenAPI document uses external JSON Schema `$ref`s under
`docs/api/schemas/`.

## Legal input vs effective clamp

The handlers clamp some integer parameters instead of rejecting out-of-range
values. The OpenAPI slice documents legal request syntax separately from the
effective server bound:

- `search.limit`: legal input is any non-negative integer; effective page size
  is `clamp(value, 1, 200)` (0 yields 1 hit, 201 yields at most 200 hits),
  default 100. The schema has no request `maximum`; `x-effective-minimum` /
  `x-effective-maximum` record 1/200. Negative, malformed and overflowing
  integers remain typed `400 bad_request`.
- `xref/spans.cap`: legal input is any non-negative integer; effective cap is
  `clamp(value, 1, 20000)`, default 20000. `cap=0` returns HTTP 200 with at
  most one span and `truncated=true`/`spans_truncated=true`/`complete=false`,
  never a validation error.
- `file.end_line`: legal input is non-negative; default is
  `start_line+2000` and the returned window is clamped to
  `start_line+5000`. Invalid ranges (`start_line > total`, `end_line <
  start_line`) remain `400 bad_request`.

These three paths return no HTTP `413` response. In particular, the spans
handler's response-byte budget truncates with a 200 JSON body and honesty flags
(`truncated`, `includes_truncated`/`spans_truncated`, `complete=false`,
`partial_reason`). `error.schema.json` still describes the shared typed
error envelope (including `response_too_large`), which is used by other v1
endpoints such as `/api/v1/refs`; it is not advertised on the three paths here.

## Response completeness invariants

The schemas encode the implementation's flags as cross-field invariants, not
only independent booleans:

- spans: `complete=true` iff `truncated=false` iff
  `includes_truncated=false && spans_truncated=false` iff
  `partial_reason=null`. `complete=false` requires `truncated=true`, a
  non-empty `partial_reason`, and at least one of `includes_truncated` or
  `spans_truncated` true.
- search: `complete=true` requires `truncated=false` and
  `next_offset=null`; `truncated=true` requires `complete=false`; a non-null
  integer `next_offset` requires `complete=false`.
- **Legal incomplete search without continuation is preserved**: a response
  with `complete=false`, `next_offset=null` and `truncated=true` (or even
  `truncated=false` at the server offset ceiling) is valid. The schema does
  not require `next_offset` to be non-null whenever `complete=false`.
- files (#205): the same four coupled invariants as symbols: `complete=true`
  requires `next_offset=null`; `complete=false` requires non-empty `files`;
  empty `files` requires `complete=true` and `next_offset=null`; numeric
  `next_offset` requires `complete=false` and a non-empty page (and the helper
  requires `next_offset >= returned`). `complete=false` with
  `next_offset=null` is legal when candidates remain past the 10000 offset
  cap.
- tree (#207): root `oneOf` distinguishes legacy `{snapshot_id,entries}` (no
  maxItems cap) from paginated `{snapshot_id,entries,complete,next_cursor}`
  (`maxItems: 500`). Paginated pages enforce `complete == (next_cursor == null)`:
  complete=true requires next_cursor=null; complete=false requires a non-null
  non-empty cursor string and non-empty entries; non-null cursor requires
  complete=false and non-empty entries. Entries are unique by `(dir, path)`
  (same-kind duplicate path rejected; schema `uniqueItems` enforces exact
  object uniqueness and the helper enforces `(dir, path)` uniqueness). A
  loadable SQLite metadata boundary may contain both `dir=true` and
  `dir=false` entries at the same path (loader does not reject
  file-prefix-as-dir) even though a normal Git tree cannot; both are accepted
  without changing production loader; dir=true requires lang/size/mtime null;
  dir=false requires lang string, size u64 (0..=2^64-1) and mtime SQLite i64;
  legacy has no page-size cap (503 direct children legal). Cursor binding is
  not schema shape: the independent helper strictly decodes generated
  `tree1:` hex JSON with the exact five-field shape
  `{v:1,snapshot_id,dir,after_kind,after_path}` (real JSON integer `v=1`,
  `object_pairs_hook` rejects duplicate keys and extra keys fail closed),
  checks snapshot_id equality, optional normalized-directory context, and
  after_kind/after_path equal to the last returned entry. Existing input
  decoder behavior is unchanged: extra input keys are ignored, float/duplicate
  input keys remain typed 400.
- tree descendants (#215): closed six-field
  `{snapshot_id,directory,limit,entries,truncated,work}`; directory is a
  string with maxLength 4096 (canonical clean_rel_path semantics are checked
  by the helper rather than a regex, no builder-only CR/LF restriction), limit
  is strict 1..=100, entries are unique closed `{path}` objects (non-empty
  opaque strings, maxItems 100) ordered strictly by UTF-8 bytes, and
  truncated=true requires non-empty entries in schema. The schema deliberately
  cannot express query-dependent entry membership/order, exact limit/entry
  coupling or work arithmetic: the independent checker statically enforces
  canonical directory, segment-boundary prefix descendants (excluding self and
  sibling prefixes), order/uniqueness, len(entries)<=limit, truncated=true =>
  len(entries)==limit, work fixed algorithm/usize bounds,
  paths_accessed==binary_search_probes+sequential_paths_checked,
  entries_returned==len(entries), sequential<=limit+1 and truncated=true =>
  sequential==limit+1. Oracle-free local count invariants additionally require
  len(entries) <= sequential <= len(entries)+1 (each returned path is checked
  sequentially plus at most one non-matching boundary), seq>0 => probes>0, and
  for complete (truncated=false) root-directory queries with empty prefix
  sequential==len(entries) and probes==len(entries).bit_length() (0 for empty;
  truncated root also requires probes>=bit_length(limit+1)). Impossible
  coordinated work mutations (seq=0/1 or >len+1, probes=0 with positive seq,
  extra boundary on complete root) are rejected without an oracle;
  query-aware context binds raw canonical directory, strict limit, pin and
  expected entry count. Only the optional full fixed-snapshot
  `directory_oracle` proves exact membership/order/truncation and exact
  lower-bound-binary-search/sequential count values that still satisfy local
  invariants (e.g. coordinated non-root probes/sequential shifts preserving
  the sum and local bounds). Empty/missing/end-of-list versus
  non-matching-boundary queries legitimately differ in sequential counts
  (leaf/nonmatching seq=1, beyond-tail missing seq=0, exact-K 0/1 boundary
  checks and truncated root K+1 remain legal), and work is not a directory
  total, preprocessing or full scan.
- file blame (#217): closed sixteen-field response; recorded_commit and each
  line.commit are lowercase full 40/64-hex OIDs with a strict full-string
  pattern (trailing LF rejected; real SHA-256 64-hex accepted); path is the
  validated normalized repo-relative request echo (non-empty <=4096 UTF-8
  bytes, forward slash, no control/NUL/backslash/absolute/empty/'.'/'..'
  components); max_lines=200, max_output_bytes=262144, timeout_ms=5000,
  moves_copies_followed=false, attribution_note fixed; lines closed
  {line_number,commit,source_path,original_line} maxItems 200 with opaque
  no-min/max/pattern/regex source_path (unescaped porcelain original word,
  may differ from requested path); output_bytes 0..=262144;
  incomplete_reasons unique enum subset in fixed production push order
  [output_byte_limit_reached, timeout_reached, shallow_repository].
  Schema/helper local invariants: line_number consecutive from start_line and
  <=end_line; requested span end-start+1 <=200; len(lines)<=requested_lines;
  every non-truncated response (truncated=false, including complete=true and
  shallow-only complete=false) requires the exact full requested range
  (non-empty); only truncated responses (output cap or timeout) may be a
  0..=requested consecutive complete-record prefix (empty prefix legal);
  complete iff incomplete_reasons empty; truncated iff reasons contains
  output_byte_limit_reached/timeout_reached; shallow iff reasons contains
  shallow_repository (shallow-only is complete=false, truncated=false,
  shallow=true, not truncated yet still full range); output_bytes >=
  conservative sum over returned complete LF-terminated porcelain records of
  len(commit)+len(str(original_line))+len(str(line_number))+15 (timeout
  empty prefix/0 bytes legal); output_byte_limit_reached without
  timeout_reached requires output_bytes==262144 (schema-encoded);
  timeout_reached plus output_byte_limit_reached requires output_bytes in
  {0,262144} (only cap-sized bytes or a cleared 0/empty stalled-pipe prefix;
  intermediate bytes impossible; schema if/else encoded); output_bytes==262144
  alone does not imply output_byte_limit_reached (exact EOF at cap legal); query
  context mirrors Rust str::trim Unicode White_Space on snapshot_id then
  non-empty equality.
  Oracle/environment-dependent facts not authenticated by schema/local
  checks: actual line tuples/OIDs/source_path/original_line, recorded commit
  provenance from manifest, exact output_bytes against raw porcelain stdout
  or 262144-byte prefix, actual shallow detection and output-cap/timeout
  partial trigger/prefix; locally legal payloads above the local bounds
  (complete non-cap output_bytes+1, cap-sized EOF bytes, other OIDs/
  source_path) pass without expected/oracle context, so not every byte
  replacement is locally provable. Real HTTP timeout partial is not
  deterministically reproducible with fixed 5000 ms budget; timeout_reached
  legal combinations are schema/local-schema coverage only, not a claimed
  real timeout control.
- file history (#220): closed fifteen-field top-level response; recorded_commit
  and each entry commit/parents[] are strict lowercase full 40/64-hex OIDs
  (trailing LF/uppercase/partial rejected; real SHA-256 64-hex accepted); path
  is the validated normalized repo-relative request echo; limit 1..=100,
  max_commits_scanned 1..=4096, max_output_bytes 1..=1048576; closed
  seven-field entries with OID commit/parents (any parent count/order accepted
  locally), opaque string author_name/author_email/subject with no
  minLength/maxLength/pattern/date/path restriction, signed i64
  author_time/committer_time (negative, zero and i64 boundaries legal, not
  assumed monotonic); fixed renames_followed=false and
  RENAME_BOUNDARY_NOTE; unique allowed incomplete_reasons in fixed production
  order [limit_reached, commit_scan_limit_reached,
  output_byte_limit_reached, shallow_repository].
  Schema/helper local invariants: entries length <=
  min(limit, commits_scanned); entry commit OID identities unique within the
  page (each commit identity visited at most once; parent-list duplicates/time
  ordering not forced; duplicate identity rejected locally even with
  recomputed exact output_bytes; replacing with another legal unused OID still
  oracle-only); 1 <= commits_scanned <= max_commits_scanned;
  output_bytes <= max_output_bytes and output_bytes exactly equals the sum
  over returned entries of Rust serde_json::to_vec(&FileHistoryEntry) compact
  UTF-8 declaration-order JSON bytes (custom serde-compatible escaping/control
  and integer semantics; empty entries => 0; not HTTP body/raw Git bytes);
  complete iff reasons empty; truncated iff limit/scan/output cap reasons
  present; shallow iff shallow_repository present; limit_reached and
  commit_scan_limit_reached mutually exclusive; limit_reached =>
  commits_scanned>=limit+1 and without output cap entries length==limit;
  commit_scan_limit_reached => commits_scanned==max_commits_scanned;
  output_byte_limit_reached => entries length STRICTLY less than
  min(limit, commits_scanned) (a cap reason exists only when a selected next
  complete entry cannot be obtained/fit; a full selected page cannot merely
  append it); output cap may stop with empty entries/output_bytes=0 because
  complete entries are not split or an oversized raw commit is skipped;
  shallow-only incomplete results need not fill limit. Oracle/environment-
  dependent facts not locally
  authenticated: real full-ancestry commit order (not first-parent), raw
  commit parents/attribution/OIDs, merge relative-to-any-parent path changes,
  literal create/delete/recreate/rename boundary evidence, exact
  recorded_commit/source/root provenance, and locally legal replacements of
  entry order/OID/parents/metadata/times/recorded_commit/path/snapshot_id,
  verified with an independent raw `git rev-list --max-count` + raw
  `cat-file commit` + per-parent/tree/path comparison oracle in real HTTP
  tests.

## Executable validation

`tools/test_api_v1_schema.py` builds a temporary index and starts the actual
`xref serve` process, then validates real HTTP handler responses:

- success for search, file (including a legal empty EOF tail), and full spans;
- snapshot pin success and `409 snapshot_mismatch`;
- typed `400` invalid limit/range and `404 not_found`;
- search clamp: `limit=0` returns 200 with 1 hit and `limit=201` returns 200
  with 200 hits;
- spans clamp: `cap=0` returns 200 partial with at most 1 span, `cap=20001`
  returns 200 and clamps to the hard cap; no 413 is documented or emitted by
  these three paths;
- partial spans (`cap=1`) with `truncated=true`, `spans_truncated=true`,
  `complete=false`, non-null `partial_reason`;
- spans budget-flag matrix (includes-only, spans-only, both truncation) and
  unified known counts (unique definition span reports `candidate_count=1`
  and `candidate_count_raw=1`) validate against the closed schema;
- #197 `GET /api/v1/health` real Git A/B fixed snapshot (`--snapshot gen_a`
  while CURRENT=gen_b) real TCP: closed `health-response.schema.json` +
  independent `check_health_data_semantics` (14-field closed top level,
  27-field closed admission counters, stable closed `failed_checks` names/
  prefixes, ready/status/readiness/liveness coupling, non-empty exact
  `snapshot_id == loaded_generation` (no extra CR/LF restriction), workers
  1..=64, active_jobs/available_workers 0..=workers, overloaded formula,
  queue_timeout_ms 1..=300000, available_permits == available_workers,
  executing_now == active_jobs, in_flight_now <= workers, build provenance
  shape/index_format=22 and same-process equality with
  capabilities/stats/workspace runtime build, optional expected snapshot/build);
  arbitrary/duplicate/malformed query strings ignored with identical bytes;
  GET-only default HEAD fallback same status/Content-Type/Content-Length and
  empty body, other methods 405; CURRENT bytes unchanged and no pin discovery;
  real payload schema/helper negatives (missing/extra/type/enum/negative/unknown
  failed_check/queue_timeout_ms >300000/build commit-dirty/index_format,
  snapshot mismatch, formula/identity/admission same-sample mismatches) while
  legal concurrent non-atomic counter combinations (without cross-field
  conservation/equality, max<=total, finished sum etc) are accepted and every
  legal failed_check kind classified transient/persistent; `content_pack:`
  opaque suffix including empty/newline/CR and duplicate diagnostics are
  accepted (loader-realistic), while each of the four fixed singleton
  diagnostics (`connection_pool`, `snapshot_sqlite`, `static:index.html`,
  `static:build-info.json`) is limited to at most one occurrence by schema
  minContains/maxContains and independent helper count (including duplication
  of a real degraded static response), and real loader-boundary fixtures are exercised:
  mutated manifest pack.id + matching SQLite files.content_pack for
  `pack\nlegal`, `pack\rlegal`, empty id with runtime pack removal and TTL
  degradation/recovery; duplicate pack manifest entry producing duplicated
  `content_pack:<id>` failed_checks; LF-containing generation id loaded with
  explicit `--snapshot` serving real file content and health identity;
  OPENXREF_QUEUE_TIMEOUT_MS real process boundaries 0/300001/u64::MAX/invalid
  -> health queue_timeout_ms 1/300000/300000/10000 plus helper/schema max
  negative control; real resource TTL
  degradation/recovery on the temp fixture (immediate cached disk result within
  ~1s TTL, static file missing & restore, sqlite length change & restore,
  content pack length change after server close/restore/fresh server on
  Windows mapped files) with health always HTTP 200, liveness ok, degraded
  status/readiness/failed_checks exact prefixes, index baseline restored;
  controllable admission/cancel/timeout/overload/connection-holder semantics
  reuse existing #36/#179 Rust AppState harness tests (no public test-only
  service config added). OpenAPI health path (`operationId=getHealth`, only
  200 response, schema `$ref`, info description #197) and full path set 14
  verified;
- #202 `GET /api/v1/symbols` real Git/SQLite A/B fixed snapshots (servers
  loaded with explicit `--snapshot` while CURRENT differs) + independent
  SQLite `symbols`/`symbol_locations`/`files` query and raw Git blob
  byte/UTF-16 oracle: closed `symbols-response.schema.json` +
  `check_symbols_data_semantics` (closed 4-field top level/11-field item,
  opaque strings, SQLite i64 symbol_id bounds, u32 byte/UTF-16 bounds, unique
  symbol_id, max 500 items, next_offset 1..=10000/null and
  complete=true=>next_offset=null, numeric next_offset=>complete=false &
  non-empty, complete=false=>non-empty, empty symbols=>complete=true &
  next_offset=null, helper numeric next_offset>=returned count,
  optional requested-role/snapshot/ordered-rows/next/complete context); exact
  SQL ordering `(name = ?) DESC, length(name), name, id` with real
  `foo/afoo/zfoo/aafoo` limit=2 pages `[foo,afoo]`/`[zfoo,aafoo]`; same-name
  different identities/files, definition+declaration representative locations,
  literal escaped `%/_/backslash` matching and SQLite ASCII case behavior,
  Unicode/emoji path + CRLF UTF-16/byte coordinates, empty name/no-hit, pin
  strictness and precedence, role/origin/limit/offset/unknown-param/GET/HEAD/405
  boundaries with error-envelope validation; real payload schema/helper
  negatives and schema-valid identity/location/coordinate/order/role/
  next_offset/complete context negatives, plus loader-opaque legal strings/i64
  positive controls; real 10002-identity Git/SQLite fixture validates default
  50, clamp 500, small real pages without duplicate/skip, offset=9998/
  limit=2->next_offset=10000, offset=10000/limit=1 -> complete=false,
  next_offset=null (legal hard-cap partial with candidate behind),
  offset=9998/limit=4 -> final 4 items complete=true/next_offset=null,
  offset=10001 -> 400; CURRENT/index/Git fingerprints unchanged; OpenAPI
  path-set 15;
- #205 `GET /api/v1/files` real Git/SQLite A/B fixed snapshots (servers loaded
  with explicit `--snapshot` while CURRENT differs) + independent SQLite
  `files` row oracle and raw Git blob byte-size evidence (raw NUL-delimited
  `git ls-tree -r -l -z` byte records split on first TAB and decoded UTF-8,
  never quoting-sensitive text splitlines; POSIX real backslash/quote/newline
  path fixtures and optional `%00`/embedded-NUL checker fixture with
  independent SQLite `? LIKE ? ESCAPE '\'` parameter-binding semantics): closed
  `files-response.schema.json` + `check_files_data_semantics` (closed 4-field
  top level/4-field item, non-empty opaque snapshot_id, opaque stored path and
  NOT NULL lang strings with null rejected, SQLite i64 size/mtime bounds,
  path uniqueness per page, max 500 items, next_offset 1..=10000/null and
  complete=true=>next_offset=null, numeric next_offset=>complete=false &
  non-empty, complete=false=>non-empty, empty files=>complete=true &
  next_offset=null, helper numeric next_offset>=returned count, optional
  requested-path / snapshot / ordered-rows / next / complete context);
  escaped literal SQLite LIKE `%path%` with real `%`/`_`/space/`+`/Unicode/
  emoji literal filenames, adjacent legal names (e.g. `pct%name` vs
  `pctXname`, `under_score` vs `underXscore`), literal backslash matching
  (real backslash file on POSIX; Windows filename restriction documented),
  ASCII case-insensitive but not Unicode case-folded matching, same basename
  different directories, empty path/no-hit, SQLite BINARY `ORDER BY path`
  verified against UTF-8 byte sorting, captured metadata (`size` = captured
  bytes.len() / raw Git blob length for clean tracked files, dirty working-tree
  capture, untracked file, explicit fixed mtime in Unix milliseconds distinct
  from Git commit time and seconds vs current stat), limit default 100/clamp
  `0->1` & `999->500`, offset hard cap, pin strictness/precedence, query
  type/duplicate/unknown-param/GET/HEAD/405 boundaries with error-envelope
  validation; real payload schema/helper negatives and schema-valid
  path/lang/size/mtime/order/next_offset/complete/requested-path context
  negatives, plus loader-opaque legal string/i64 positive controls; real
  10002 tracked-file Git/SQLite fixture validates raw Git blob sizes vs
  independent SQLite rows, default 100, clamp 500, small real pages without
  duplicate/skip, offset=9998/limit=2->next_offset=10000, offset=10000/limit=1
  -> complete=false, next_offset=null (legal hard-cap partial with candidate
  behind), offset=9998/limit=4 -> final 4 items complete=true/next_offset=null,
  real empty tail page, offset=10001 -> 400; CURRENT/index/Git fingerprints
  unchanged; OpenAPI path-set 16;
- #207 `GET /api/v1/tree` real Git A/B fixed snapshots (explicit `--snapshot`
  A while CURRENT=B plus default/current B) + independent SQLite `files` row
  tree oracle and raw `git ls-tree -r -l -z`/raw blob size evidence: closed
  `tree-response.schema.json` (`oneOf` legacy closed 2-field top level with no
  maxItems cap / paginated closed 4-field top level with maxItems 500 and
  complete==next_cursor-null coupling) + `check_tree_data_semantics` (unique
  entry paths, dir=true nullable metadata vs dir=false lang string / u64 size
  / SQLite i64 mtime, snapshot id, optional normalized-dir cursor binding,
  expected entries/order/complete/next_cursor/mode context); real A/B
  same-path content changes, add/delete, prefix `a` vs `ab`, adjacent
  directories `d+`/`d%2B`/`d ` via once-decoded raw URLs (`d%2B`/`d%252B`/
  `d+` or `%20`), Chinese/space directory, POSIX real backslash/TAB/LF/quote
  paths (Windows filename restriction asserted/skipped), dirty/untracked
  non-leak, fixed distinct captured mtimes and raw blob sizes, pinned
  tree-entry path→GET file read chain to each Git blob; legacy depth
  default/1/2/3/clamp 0/99 and path trim-only vs descendants canonical non-
  equivalence, unknown/file prefix empty 200, no complete/next_cursor keys;
  real 503 direct children (3 dirs + 500 files) legacy returns all 503 while
  paginated K=1/2/500 multi-page and last-page concatenation/parity with
  oracle/complete cursor coupling; real `tree1:` cursor decode/version/hex/
  payload/length/NUL/kind/boundary/wrong-dir 400, cross-snapshot 409,
  normalized `/a/`==`a` continuation, handcrafted arbitrary lexicographic
  boundary accepted via upper_bound (not required to exist), cursor
  snapshot/dir/kind/last-path mutation negatives (schema accepts string,
  helper rejects/context rejects), strict generated response cursor mutations
  (v:1.0, extra key, duplicate v key, missing field rejected by helper; real
  HTTP input keeps extra-key ignore 200 and float/duplicate typed 400); empty
  incomplete and complete+non-null cursor negatives, page >500 rejected,
  dir/file metadata coupling mutations, duplicate same-kind path mutations,
  order/membership context negatives, trailing-LF opaque string positive
  controls, schema/helper positive legacy >500 cap and u64/i64 bounds,
  real loader-accepted same-path dir+file metadata boundary (SQLite path/key
  synchronization, legacy and K=500 paginated accepted via `(dir,path)`
  uniqueness while same-kind duplicates rejected), correct fixed wide-page
  opaque positive control (not dependent on small-page POSIX entry shape); unknown query ignored identical bytes, pin precedence,
  GET/HEAD fallback/405, CURRENT tombstone never read, CURRENT/index/repo
  fingerprints unchanged; OpenAPI path-set 17;
- #209 `GET /api/v1/include` real Git A/B fixed snapshots (explicit
  `--snapshot` A while CURRENT=B plus default B) + independent SQLite
  `includes`/`files` rows + raw `git ls-tree -r -l -z`/raw blob source/line/
  target/quoted oracle and test-local resolver implementation: closed
  `include-response.schema.json` root `oneOf` normal / invalid-occurrence
  shapes (closed fields, opaque echoed path/target, nullable 0-based u32 line
  or required non-null invalid line, fixed reason, target coordinates 0/0,
  maxItems 64, uniqueItems, status/count/truncated coupling: empty =>
  unresolved/false, 1 => resolved/false, 2..64 => ambiguous, truncated=true
  => exactly 64 & ambiguous, normal unresolved has no reason);
  `check_include_data_semantics` checks shape, target coordinate int(not bool),
  strict UTF-8 byte-sorted target paths plus true deduplication (adjacent
  sorted duplicates rejected in schema and helper-only negatives), optional
  request/snapshot/line/target/status/truncated/targets/reason context; real
  A/B source `src/use.c` changes, include candidate add/remove/shared
  ambiguity, SQLite include rows
  vs raw Git source lines, backslash target `dir\win.h`, qualified
  `<mach/port.h>` no basename fallback, `../` relative, Case preservation, real
  65/64/70 candidate cap/truncation and 64 non-truncated, Java/Kotlin dotted
  package-qualified candidates with resource non-stealing and Kotlin heuristic
  vs line occurrence distinction, invalid occurrence wrong line/quoted/target
  and u32 MAX, heuristic omitted line, raw URL once-decoded adjacent source
  paths with `+`/literal `%2B`/space and target `%/_/+` request echo plus
  same-pin GET file raw Git blob chain, unknown query byte-identical, origin
  including empty 400, pin precedence/extraction 400/404 source errors/409,
  GET/HEAD fallback/405, CURRENT tombstone never read, CURRENT/index/repo
  fingerprints unchanged, real payload schema/helper normal/invalid negatives
  (status/count/truncated/reason/line/target coords/adjacent sorted duplicate
  and unsorted targets/maxItems/coupling) and opaque trailing-LF/u32 max
  positive controls, request/SQLite context mutation negatives, plus
  loadable-metadata boundary fixture (loader-accepted `quoted=2` exact
  SQLite integer oracle negative for line+quoted true/false with heuristic
  still ambiguous; `quoted=1, line=u32::MAX` row matched and echoed by both
  requested line 4294967294 and 4294967295 via existing saturating_add(1),
  nonmatching line/quoted invalid; production loader/SQL unchanged); OpenAPI
  path-set 18;
- #213 `GET /api/v1/file/symbols` real Git A/B fixed snapshots (explicit
  `--snapshot` A while CURRENT=B plus default B) + independent SQLite
  `symbols`/`symbol_locations`/`files` rows and raw Git blob byte->UTF16
  oracle (`String::from_utf8_lossy` text, Utf16LineIndex clamp text-length/
  retreat-to-char-boundary semantics, snapshot-scoped SQLite i64 ids, u32
  byte/UTF16 coords): closed `file-symbols-response.schema.json`
  `{snapshot_id,path,symbols,truncated}` + closed 9-field symbol
  (`symbol_id/name/kind/start_byte/end_byte/start_line/start_character/
  end_line/end_character`), no uniqueItems/distinct-id/order/end>=start or
  builder-only name/kind regex/enum/nullable constraints, maxItems 2000 and
  truncated=true non-empty; `check_file_symbols_data_semantics` static shape/
  types/opacity/u32+i64/bool-not-int/float rejection/duplicates-unsorted-
  anomalies acceptance + query-aware requested_limit effective 500/clamp1..2000
  (0->1; truncated=true exactly effective_limit, false <= effective_limit, no
  total-count claim; representable usize/u64 legal max 18446744073709551615
  positive control, 2^64/+2 overflow HTTP400 and helper-only Err on the same
  legal 200 payload) + optional exact snapshot/path/truncated/symbols oracle
  context; real C/C++/Java field/variable four independent filter combinations,
  same-line real declaration+definition same symbol_id two positions,
  same-line multiple symbols, A/B source/symbol/range changes, dirty/untracked/
  live ignored, Chinese/SMP/combining/CRLF/no-trailing-newline, empty/no-
  symbol files, real 2005-row file limit 0/1/2/500/2000/2004/2005/999999
  cap/truncation, special adjacent `+`/space/literal `%2B` raw URL once-decode
  paths, same-pin raw HTTP byte parity (explicit pin vs omitted pin on the
  same loaded snapshot and canonical independently serialized expected bytes),
  unknown query byte-identical, extraction 400 precedence / pin 409 before
  origin/path / origin including empty 400 / missing file 404 / typed error
  envelope / HEAD GET fallback / 405, CURRENT tombstone never read, CURRENT/
  index/repo fingerprints unchanged; real payload schema/helper negatives
  (closed fields toplevel/symbol, missing/extra, non-string, non-bool/array,
  >2000 items, truncated empty, i64/u32 bounds, helper-only float integers),
  context/effective-limit negatives, opaque/u32max/i64bounds/duplicate-
  identical/unsorted/end<start positive controls; loadable metadata fixture
  mutating real generation SQLite: duplicate same symbol_id/same exact
  location rows returned twice with identical fields accepted by schema
  (no uniqueItems) and helper + limit1 truncation proof, u32 MAX byte clamps
  to text end, end_byte=0 + start byte inside SMP emoji clamps/retreats to
  UTF8 char boundary while raw bytes preserved, negative fake truncated empty;
  OpenAPI path-set 19;
- #215 `GET /api/v1/tree/descendants` real Git A/B fixed snapshots (explicit
  `--snapshot` A while CURRENT=B plus default B; dirty/live/untracked
  ignored; CURRENT tombstone still fixed) + independent
  `git ls-tree -r --name-only -z` file-path parent-directory expansion
  (excluding files and queried self), UTF-8 byte sort and K/K+1 oracle; closed
  `tree-descendants-response.schema.json` six-field top level + closed
  `{path}` entry + closed five-field work
  (`algorithm` const `sorted_directory_paths_prefix_binary_search`,
  `binary_search_probes`/`sequential_paths_checked`/`paths_accessed`/
  `entries_returned` current 64-bit Rust usize bounds); directory maxLength
  4096 helper-canonical with no regex/CRLF builder restriction; entries
  maxItems 100, uniqueItems true, non-empty opaque strings (loadable SQLite
  metadata boundary noncanonical keys preserved, no builder-only metadata
  restriction); `check_tree_descendants_data_semantics` static shape/canonical
  directory/segment-boundary prefix/unique strict UTF8 order/len<=limit/
  truncated limit+seq coupling/work arithmetic + query-aware
  expected snapshot / strict requested_limit (default 20, 1..=100 never
  clamped, leading-zero string spelling accepted, zero/101/sign/fraction/
  overflow/reject) / requested_directory independent clean_rel_path mirror
  (raw UTF8 <=4096 bytes/NUL/root escape) / expected_entry_count /
  expected entries/truncation + optional full directory_oracle exact
  lower-bound binary-search & sequential counts (`tree_descendants_oracle`);
  real fixture root/leaf/missing/file paths, segment-boundary `a/b` vs
  `a/bc`/`a/b2`/`a/b!x`, deep, real 20/100/101-descendant branches
  (K=1/20/100 exact-K and over-K, wide20x/wide100x nonmatching boundary
  checks), end-of-list vs non-matching-boundary empty counts, Unicode
  NFC/NFD/Chinese/space/combining, literal `+`/`%2F` and adjacent
  `+`/space/`%2F` raw URL once-decoded paths plus double-encoding negatives,
  raw 4096/4097 UTF-8-byte boundary (4096-byte alias canonicalizing to a/b
  succeeds, +1 byte fails before canonicalization, ASCII/Unicode 4096 and 4097
  cases), aliases `/a/b/`, `a//b`, `a/./b`, `a/x/../b`, `a/b/../b`, `a/../a/b`,
  `a\\b`, root aliases and `a/..`, leading-zero limit raw spellings, raw
  required/no-trim pin + wrong-pin precedence over invalid limit/directory,
  extraction/whitelist 400 precedence (unknown/encoded/duplicate/percent/UTF8),
  enabled errors missing/empty pin 400, whitespace/CURRENT/traversal/other-gen
  pin 409, invalid limit/directory 400; default-disabled typed 409 after
  legal extraction/whitelist, capabilities flags/limits/endpoint, real
  non-loopback `--tree-descendants` startup refusal, explicit HEAD 405/Allow
  GET/empty body even malformed query, old `/api/v1/tree` depth=1 unchanged,
  other methods 405, CURRENT/index main DB/repo fingerprints unchanged; real
  payload schema/helper negatives (missing/extra/types/bounds/truncated empty,
  noncanonical directory helper-only, reversed/duplicate/self/cross-segment,
  neighbor/path replacement accepted without oracle but rejected by full
  oracle, coordinated non-root probe/sequential tamper preserving sum and
  local invariants accepted statically but rejected by oracle, impossible
  coordinated work tamper rejected locally without oracle (seq=0/1 or
  seq>len+1 on a two-entry page, probes=0 with positive seq, and complete root
  seq=len+1 or probes+1), forged limit/truncated/query context, helper-only
  float integers) and opaque/CRLF/usize-max/4096-directory positive controls;
  loadable metadata fixture mutating real SQLite `files.path`/
  `path_key` to repeated separators/backslash/dot/dotdot/literal `%2F`/CRLF
  keys validates schema/helper accept raw keys, query clean_rel_path outputs
  canonical directory without rewriting stored keys, and exact oracle work;
  OpenAPI path-set 20;
- #217 `GET /api/v1/file/blame` real Git A/B/C fixture (fixed source commits
  A/B built as generations, later live commit C + dirty/untracked worktree
  ignored, CURRENT B/tombstone, read-only repository/index fingerprints) +
  independent raw `git blame --line-porcelain -L start,end commit -- path`
  byte parser/oracle (not the Rust parser) comparing recorded_commit, line
  tuples (line_number/commit/source_path/original_line), output_bytes and
  partial prefix: closed `file-blame-response.schema.json` sixteen fields +
  closed 4-field line + strict lowercase 40/64-hex OID pattern rejecting
  trailing LF/uppercase/partial length and accepting real SHA-256 64-hex
  repository; `check_file_blame_data_semantics` static shape/path
  normalization/range/span<=200/consecutive line prefix/non-truncated exact
  full-range coverage (including shallow-only)/fixed budgets/note/moves
  false/output bounds + conservative complete-record output_bytes lower bound
  + output-limit-without-timeout cap rule/reasons order+dedup+
  complete-truncated-shallow membership coupling + Rust Unicode White_Space
  trim requested pin + query-aware expected snapshot/recorded_commit/path/
  start/end/lines/output_bytes/flags/reasons context; 6 real mutations
  (complete 3-record output_bytes=0/1, cap partial 262143/0, shallow-only
  drop-last/all-lines) rejected, plus output-cap+timeout two/three-reason
  intermediate bytes 1/262143 schema+helper rejected, while timeout empty
  prefix/0 bytes, timeout+output-cap stalled cleared 0/cap and cap-sized EOF
  remain legal; A/B single/multi lines
  and exact 200-line complete response, rename source_path original old path
  differing request path, Chinese/space/+/literal `%2B` path and adjacent
  once-decoded/neighbor/double-encoded raw URLs, 4096-byte path boundary,
  Rust-trim padded pins (ASCII/NBSP/em/en spaces accepted, FEFF/zero-width/
  double-encoded literal spaces 409, whitespace-only 400), extraction 400
  priority (unknown/budget/repo/root/commit/encoded/duplicate/malformed/UTF8/
  usize overflow), wrong pin 409 before bad path/range/root, invalid path
  (empty/dot/escape/absolute/backslash/control/NUL/4097) 400, missing tracked
  path 404, invalid range zero/end<start/>200/past EOF/huge usize 400,
  default GET-fallback HEAD same status/content-type/content-length empty
  body and other methods 405, CURRENT/index/repo fingerprints unchanged;
  real provenance fixtures dirty/legacy(no source_revision)/non-Git snapshot/
  explicit non-Git root/missing root without `--root`(manifest fallback)/
  partialClone/`blame.*` config/missing tree object typed 409
  snapshot_revision_unavailable/history_repository_unavailable/
  history_repository_unsupported/history_object_missing with no writes;
  real shallow 200 shallow-only incomplete (complete=false/truncated=false/
  shallow=true/reasons shallow_repository) and real fixed 256 KiB output-cap
  partial (complete=false/truncated=true/reasons output_byte_limit_reached/
  output_bytes=262144/consecutive nonempty prefix/no cursor); real payload
  schema/helper negatives (closed fields/type/range/OID uppercase/trailing LF/
  max lines/output/timeout/note/moves, lines/line fields, reasons unknown/
  duplicate/over max/non-string, all complete/truncated/shallow/reason
  contradictory pairs, complete missing/extra line, line gap, end<start,
  span>200, helper-only float integers and noncanonical path, order swap),
  local-legal evidence/output/recorded-commit replacement accepted locally
  but rejected with expected oracle context, opaque source_path empty/CRLF/
  trailing LF, synthetic 64-hex OID, path4096, timeout-only and combined
  output/timeout/shallow legal combinations, shallow-only local positive,
  query/trim/context negatives; OpenAPI path-set 21;
- #220 `GET /api/v1/file/history` real Git A/B/C/D fixed generations (pinned B
  and C via `--snapshot` plus default CURRENT D, later live HEAD E and
  dirty/untracked worktree ignored, CURRENT tombstone never read) + independent
  raw `git rev-list --max-count` full-ancestry + raw `cat-file commit` parser +
  per-parent/tree/path entry comparison oracle: closed
  `file-history-response.schema.json` fifteen-field top level / seven-field
  closed entry, strict lowercase 40/64-hex OID patterns accepting real SHA-256
  64-hex repository and rejecting trailing LF/uppercase/partial;
  `check_file_history_data_semantics` local invariants (exact serde_json
  compact output_bytes sum with custom serde-compatible UTF-8 escaping/control
  and i64 checks, entries<=min(limit,commits_scanned), commits_scanned bounds,
  normalized path echo, opaque text/no fabricated restrictions, fixed
  renames/note, reason order/uniqueness/coupling/mutual exclusion/limit+1/
  scan==max, raw untrimmed pin context) + oracle context (expected snapshot/
  recorded_commit/path/limit/max_commits_scanned/max_output_bytes/entries/
  commits_scanned/output_bytes/flags/reasons); real complete, limit K+1,
  limit=K exact, real scan caps crossing unrelated commits and scan cap with
  empty entries/output 0, output cap exact-fit/one-less/single-entry exact-fit/
  tiny-1-byte empty-0, combined limit+output and scan+output, shallow-only
  short (2 entries < limit 20), shallow output/scan/limit combos including
  three-reason limit+output+shallow in fixed order; merge commit changed
  relative to second parent counted and raw two-parent header preserved,
  same-path create/delete/recreate including deletion/recreate commits,
  rename boundary new path excludes old path and old path 404, non-monotonic
  author/committer times preserved exactly; real Chinese/space/+/literal
  `%2B` path and adjacent once-decoded/plus-space/double-encoded raw URLs; real
  raw commit non-ASCII/quotes/control/emoji/empty name+email/empty subject/
  lossy invalid UTF-8 metadata and real i64 min/max author+committer timestamps;
  real SHA-256 repository 64-hex recorded/entry/parents; extraction boundaries
  (leading-zero and percent-encoded plus accepted, raw '+' space 400,
  overflow/duplicate/missing required 400), missing/empty/whitespace pin 400,
  padded/wrong/old pins 409 before non-Git/missing root/Git/path/limit,
  invalid path 400 / missing tracked and live-only path 404, unknown extension
  params (repo/root/revision/commit/future/malformed `%ZZ`) ignored
  byte-identically and cannot switch repositories, default GET-fallback HEAD
  same status/content-type/content-length empty body for 200/400/404/409 and
  other methods 405; real negatives dirty/legacy/non-Git/unknown/invalid
  recorded commit 409 snapshot_revision_unavailable, explicit non-Git root or
  no root/no manifest root 409 history_repository_unavailable, manifest root
  fallback serves without CLI --root, partialClone 409
  history_repository_unsupported, missing ancestor/tree/recorded commit loose
  object 409 history_object_missing; real payload schema/helper negatives and
  schema-valid helper-only negatives (counts/reasons order/exact output
  sum/max/path UTF-8 bytes/noncanonical path/float integers plus real
  mutations: limit-only full page appended output cap reason, complete
  two-entry/scanned-two page reclassified output-only cap, duplicate entry
  commit identity exact copy and distinct-metadata duplicate with recomputed
  exact output_bytes), locally legal oracle-only replacements (entry order/
  OID/parents/metadata/times/recorded_commit/path/snapshot_id) accepted
  locally but rejected by expected oracle context, opaque/i64-boundary/64-hex/
  path-4096/empty-output-cap/shallow-short/combined/output-only-emitted-one
  positive controls; OpenAPI path-set 22;
- `/api/v1/context` Content-Type 415 `unsupported_media_type` validates against
  the top-level error schema; failed context item error objects validate
  against the independent closed `context-item-error.schema.json` (including
  `batch_limit_exceeded`/`batch_deadline_exceeded` limit objects and the #150
  `refs_exact_path_unavailable` code from the refs item's optional literal
  `exact_path`), and batch accounting partitions successful+failed+skipped
  items; real HTTP context batches compare valid exact-path refs item data
  field-for-field with single GET `/api/v1/refs` and validate item-local
  exact-path validation/409 error objects against the closed schema;
- #183 real TCP Git A/B + dirty/Unicode + two-origin SCIP context fixtures
  validate `context-request.schema.json` legal/structural negatives and
  `context-response.schema.json` on mixed four-kind batches, item-local raw
  exact_path/limit/offset sibling errors, legacy request-level 400s, old
  origin/posting item errors, 1/16/17 items, Content-Type/256 KiB boundary,
  real 8 MiB work / 2 MiB response caps, and real-response bidirectional
  mutations (plus synthetic controlled-deadline schema validation distinct
  from real TCP);
- #187 real TCP Git A/B + two-origin SCIP/L1/dirty fixtures validate the
  shared `refs-response.schema.json` legacy and exact_path branches, context
  kind=refs field parity, continuation/partial/format-22 controls, cross-field
  semantic oracle and bidirectional mutations (details below);
- deliberate mismatches (missing `hits`, wrong field type, invalid span
  `status`) must raise `ValidationError`;
- spans contradictory flags (e.g. `complete=true, partial_reason=null` while
  `truncated=true, spans_truncated=true`) and search contradictory flags are
  rejected; legal `next_offset=null` + incomplete search responses validate;
- `/api/v1/file/find`: real HTTP complete/truncated/no-hit and literal
  `%`/`+`/space/NFC/NFD responses validate against the closed
  `file-find-response.schema.json`; strict limit/duplicate/unknown/malformed
  query 400s, `404 not_found`, wrong-pin priority `409 snapshot_mismatch`, and
  injected binary/invalid-UTF-8 pack content `409 file_content_unavailable`
  (fixed sanitized message, no source/SQL/local path) validate against the
  shared error schema; `budget_exhausted` empty-partial is validated as a
  distinct outcome (and synthetic `budget_exhausted` payload validates while
  unknown outcome/extra `total` is rejected); `HEAD` returns 405 with
  `Allow: GET` and empty body.

Run with a built binary:

```bash
XREF_BIN=$PWD/target/release/xref python3 tools/test_api_v1_schema.py -v
```

Requires Python packages `jsonschema` and `pyyaml`; the CI package job installs
them and runs this command against the release binary.

## Files path-search response contract (#205)

`GET /api/v1/files` is the existing default File Path search route
(documentation-only formalization; independent of the opt-in retained files
adapter #203 and the MCP stdio harness #204). Its closed response is
`files-response.schema.json`: `snapshot_id`, `files[]` with `path`, `lang`,
`size`, `mtime`, `next_offset` and `complete`.

- **Request/matching**: `path` is required; after URL form decoding it is an
  escaped SQLite literal `%path%` LIKE substring match (`%`/`_`/backslash are
  literal, ASCII case-insensitive SQLite LIKE behavior, never full Unicode
  case folding); empty `path=` matches all indexed files. An embedded NUL in
  the decoded path (`%00`) follows the real existing SQLite LIKE edge behavior:
  the server-built `%escaped%` pattern terminates at the first NUL, so
  `path=%00` behaves like `%` (all indexed files),
  `alpha.txt%00suffix` truncates to `%alpha.txt`, and `alpha%00suffix`
  truncates to `%alpha`. The independent checker models requested-path
  matching with an independent SQLite parameter binding of
  `? LIKE ? ESCAPE '\'` (not a hand-rolled substring test), preserving these
  NUL/literal/ASCII-case semantics without changing production query/route/SQL. `limit` defaults to
  100 and clamps to `1..=500`; `offset` is `0..=10000` with `>10000` typed
  400 (no clamp); extractor-level query type/duplicate errors are 400 before
  the handler pin check, while a parseable wrong pin is 409
  `snapshot_mismatch` before the offset-range check. Unknown parameters are
  ignored (including `origin`); the route has GET-only registration with
  axum's default GET-fallback HEAD and 405 for other methods.
- **Provenable field bounds**: `files.path` is the stored repo-relative path
  string (not an arbitrary filesystem path); `lang` comes from SQLite
  `files.lang TEXT NOT NULL`, so although `FileSearchRow.lang` is
  `Option<String>` in Rust, SQL NULL cannot occur in a loadable index and the
  schema/checker require a string (opaque TEXT, no builder-only enum). The
  table has declared `lang TEXT NOT NULL` since introduction with no
  migration/ALTER path, only index format 22 is loadable (manifest/meta format
  checks), `FileMeta.lang` is non-optional `String`, and the real fixture
  proves a copied loader-generated SQLite rejects `UPDATE files SET
  lang=NULL` with `NOT NULL constraint failed: files.lang`;
  `size` and `mtime` are SQLite `INTEGER NOT NULL` values read directly as
  i64 with no DDL CHECK, so the schema/checker permit the full SQLite i64
  range rather than a normal-builder-only range. In a normal index `size` is
  the actual captured `bytes.len()` at index time (bounded by
  `max_file_size`), and `mtime` is the captured file `modified()` Unix
  timestamp in **milliseconds** (`as_millis() as i64`; 0 when
  unavailable/pre-epoch) kept verbatim from SQLite: it is not Git commit time,
  not seconds, and never re-stat'ed during a request.
- **Path uniqueness evidence**: `files.path_key TEXT NOT NULL UNIQUE` and
  `path_lookup_key(path)` returns the path verbatim (identity, no caseless or
  normalized folding); `insert_file` upserts by `path_key`. Therefore stored
  paths are unique in a loaded index even though the DDL does not declare
  `files.path` itself UNIQUE. The schema sets `uniqueItems: true` (object
  uniqueness) and the independent helper additionally rejects any duplicate
  `path` per page even if the surrounding item fields were mutated.
- **Ordering**: `Store::search_files` uses `ORDER BY path` under SQLite's
  default BINARY collation (UTF-8 byte order; case is distinct, no
  Unicode normalization).
- **Pagination**: identical coupled invariants to #202 symbols (see
  "Response completeness invariants"); `complete=false` with
  `next_offset=null` is legal at the 10000 offset cap when candidates remain.

## Fixed-snapshot paged history contract (#180)

`GET /api/v1/file/history/pages` (#84) and
`GET /api/v1/directory/history/pages` (#96) are stateful loopback-opt-in
routes sharing `history-pages-response.schema.json` (closed 18-field response)
and `history-pages-entry.schema.json` (closed 7-field entry:
`commit`, `parents`, `author_name`, `author_email`, `author_time`,
`committer_time`, `subject`). `recorded_commit`, entry `commit` and every
`parents` item are constrained to full lowercase 40- or 64-hex Git OIDs
(`^(?:[0-9a-f]{40}|[0-9a-f]{64})(?![\s\S])`, covering SHA-1/SHA-256 and
rejecting a trailing LF in Python `Draft202012Validator` where `$` alone can
match before a final newline); entry times are
signed Unix-second integers (not constrained non-negative); `commits_scanned`
and `output_bytes` are non-negative session-cumulative counters with static
server ceilings 256/262144; `page_size` is strictly 1..100 and budgets are
positive up to the server limits (`max_commits_scanned` <=256,
`max_output_bytes` <=262144; production defaults are exactly 256/262144 and
controlled router options may be lower). Both
routes keep their existing semantics rather than being flattened: file history
is for one literal repo-relative blob path (renames not followed);
directory history is first-parent for one literal non-root repo-relative
directory tree path (directory renames appear as same-path deletion plus
addition at the new path, not followed). Their route-specific OpenAPI response
schemas pin the exact `rename_boundary_note`; `renames_followed` is always
`false`.

**Legal completeness/token combinations.** The schema encodes only
implementation invariants expressible in Draft 2020-12 JSON Schema:
`complete=true` iff `range_exhausted=true` and `incomplete_reasons=[]`;
complete/truncated require `has_next=false`; `has_next=true` requires
`range_exhausted=false`; `commit_scan_limit_reached` in `incomplete_reasons`
requires `range_exhausted=false`; `truncated=true` iff
`incomplete_reasons` contains `commit_scan_limit_reached` or
`output_byte_limit_reached`; `shallow=true` iff `incomplete_reasons` contains
`shallow_repository`; `incomplete_reasons` is a unique subset of those three
exact strings (emitted in that fixed order); `has_next=true` requires a
non-empty string `next_page_token` and `has_next=false` requires `null` (server
adapter sets token iff `has_next`). This still preserves all legal partial
pages: a middle page with a next token is incomplete with empty reasons;
terminal empty partial scan-cap/output-cap/shallow pages have `has_next=false`,
`next_page_token=null`, `complete=false` and reasons; shallow pages may have
`range_exhausted=true`/`truncated=false`; output cap may have
`range_exhausted=true`/`truncated=true`; a terminal empty complete page is
legal. Cross-field numeric comparisons (`commits_scanned <=
max_commits_scanned`, `output_bytes <= max_output_bytes`,
`len(entries) <= page_size`) and reason array order cannot be expressed by
standard JSON Schema keywords and are documented here instead.

**Query shapes and OpenAPI limitation.** The authoritative request shape is
`history-pages-query.schema.json` (`oneOf` initial vs continuation, both closed)
referenced by each operation's `x-query-schema` extension and
`components.schemas.HistoryPagesQuery`. OpenAPI 3.1 individual `in: query`
parameters cannot express mutually exclusive shapes via independent `required`
flags, so all four parameters are truthfully `required: false`; the initial
shape requires `snapshot_id` + `path` and optional integer `page_size` 1..100
default 20, while continuation permits only non-empty opaque `page_token`.
Mixed shapes, duplicate keys (including percent-encoded key variants),
unknown/budget/root/commit/revision parameters and malformed percent/UTF-8
keys or values are 400 `bad_request`. Values are percent-decoded once with
strict UTF-8 validation; no second decode or writeback. Measured HTTP edge
behavior: `page_size` must decode to ASCII digits only (no sign/whitespace/
fraction; leading zeros are tolerated, e.g. `020` -> 20; `%32` -> 2);
`snapshot_id` is 400 only when `trim().is_empty()` and otherwise compared
byte-literally without trimming (padded/wrong -> 409 `snapshot_mismatch`,
before root/Git/capacity/session work); `path` is literal normalized
non-root repo-relative and never trimmed/case-folded/Unicode-normalized, with
the server enforcing <=4096 UTF-8 bytes (JSON Schema `maxLength:4096` counts
code points, so a multi-byte path can pass the schema yet receive 400; real
HTTP tests cover this). Empty/whitespace-only or malformed-syntax continuation
`page_token` returns 400 `invalid_page_token`, while mixing it with any other
key returns 400 `bad_request`; a valid token may be percent-encoded once
(including its key), double encoding fails `invalid_page_token`, and the HTTP
adapter applies no separate application-level 4096-byte token-length rule
(syntax-invalid long tokens are `invalid_page_token`, not a distinct 413/code).
These are HTTP measured behaviors; no stricter MCP local token-shape rule is
claimed as HTTP behavior.

**Route errors (exact status/code/retryable).** `error.schema.json` is
unchanged. Each route's OpenAPI responses constrain the actual typed codes:
- `200`: shared 18-field schema + exact route rename note.
- `400`: `bad_request` or `invalid_page_token`, `retryable=false`.
- `404`: `not_found` (missing path / file not blob / directory missing or not
  tree at recorded commit), `retryable=false`.
- `409`: `snapshot_mismatch` (initial raw pin mismatch/padded),
  `file_history_pages_unavailable` / `directory_history_pages_unavailable`
  (route disabled by default; explicit loopback `--file-history-pages` /
  `--directory-history-pages` opt-in only), route
  `*_history_page_mismatch` (altered/wrong-type/snapshot/path/position token
  binding; cross-type `dhp1`/`fhp1` rejected without consuming),
  route `*_history_page_conflict` (consumed/concurrent duplicate; later page
  not consumed), `snapshot_revision_unavailable` (dirty/unknown/legacy/non-Git
  recorded source revision), `history_repository_unavailable`,
  `history_repository_unsupported`, `history_object_missing` (missing
  commit/ancestor/tree/object; session cleaned so token replay is 410). All
  `retryable=false`.
- `410`: route `*_history_page_unavailable` (unknown/expired/terminal/failed/
  restart-cleared), `retryable=false`; explicit new first request required.
- `429`: route `*_history_pages_capacity_reached` (active session capacity,
  production default 32; deterministic, `retryable=false`); recovery only
  after an existing session finishes/fails/expires.
- `500`: `history_git_unsupported` or `internal`, `retryable=false`.
- `503`: `busy`, `retryable=true` with `Retry-After: 1` for admission queue
  timeout only; no implicit server retry.
- `HEAD`: always `405` + `Allow: GET` with an empty non-JSON body (not an
  error envelope) and zero store/session/token/capacity/Git side effects; it
  never creates or consumes a page session. No implicit re-pin, replay,
  retry or preflight exists.

Public examples use only the fictitious unusable token placeholder
`example-token-not-live`; real session tokens are process-local secrets and
must not be recorded in docs/schemas.

**Public sample response/error shapes (fictitious values; token placeholder
`example-token-not-live` is not a live session token).** Initial file request
`GET /api/v1/file/history/pages?snapshot_id=gen-example&path=src%2Fexample.c&page_size=1`
returns 200 (directory route uses the same 18-field model with its own
`rename_boundary_note` and first-parent directory semantics):

```json
{
  "snapshot_id": "gen-example",
  "recorded_commit": "1111111111111111111111111111111111111111",
  "path": "src/example.c",
  "page_size": 1,
  "max_commits_scanned": 256,
  "max_output_bytes": 262144,
  "entries": [
    {
      "commit": "1111111111111111111111111111111111111111",
      "parents": ["2222222222222222222222222222222222222222"],
      "author_name": "Example Author",
      "author_email": "example@example.invalid",
      "author_time": 1700000000,
      "committer_time": 1700000001,
      "subject": "Example commit"
    }
  ],
  "commits_scanned": 1,
  "output_bytes": 211,
  "has_next": true,
  "range_exhausted": false,
  "complete": false,
  "truncated": false,
  "shallow": false,
  "renames_followed": false,
  "rename_boundary_note": "file history is for this literal repo-relative path only; renames are not followed, so earlier commits may exist under a different path",
  "incomplete_reasons": [],
  "next_page_token": "example-token-not-live"
}
```

Continuation sample query shape: `GET /api/v1/file/history/pages?page_token=example-token-not-live`
(only `page_token`, never combined with initial fields). Representative typed
errors (`error.schema.json` envelope; HEAD is not this envelope):

```json
{"error":"GET /api/v1/file/history/pages is not enabled; start xref serve with --file-history-pages on a loopback bind address","code":"file_history_pages_unavailable","retryable":false}
{"error":"invalid page_token","code":"invalid_page_token","retryable":false}
{"error":"page_token has already been consumed or superseded","code":"file_history_page_conflict","retryable":false}
{"error":"page_token is unavailable or expired","code":"file_history_page_unavailable","retryable":false}
{"error":"active history page sessions reached server capacity 32","code":"file_history_pages_capacity_reached","retryable":false}
{"error":"query queue exceeded 10000 ms","code":"busy","retryable":true}
```

Directory errors use the directory-prefixed codes; `429`/`410`/`409` never
implicitly retry or re-pin. `HEAD` returns bare `405` + `Allow: GET` with empty
body (not JSON).

**Executable validation and controlled-vs-production distinction.** `tools/test_api_v1_schema.py` includes independent
262-commit real Git pagination (`100+100+56` ordered commits, terminal
`commit_scan_limit_reached` with `range_exhausted=false`/`has_next=false`/
`truncated=true` for both routes, plus single-field mutations for
`range_exhausted`, `commits_scanned=257`, `output_bytes=262145` and malformed
OIDs including 40/64-hex plus a trailing LF), real shallow-middle `page_size=1` responses (`has_next=true`,
`range_exhausted=false`, `complete=false`, `shallow_repository`) for both
routes with `range_exhausted` mutation rejection, and real production-default
32-session capacity 429 `*_history_pages_capacity_reached` on both routes with
continuation still usable. The same suite starts real `xref serve` processes
over independent real temporary Git fixtures (real A/B/merge commits and
dirty snapshot, Unicode/space/literal `%` path) with production defaults:
file/directory single-page (`page_size` 100 and omitted/default 20),
multi-page (`page_size` 1 and 2; existing controlled Rust directory tests also
cover page_size 20 multi-page), leading-zero/percent-encoded `page_size`,
18/7-field closed schema and `$ref` resolution, complete/middle/terminal/empty
partial legal combinations (schema acceptance for scan cap/shallow/output cap/
combined), real production-default empty output-cap partial (>262144-byte
entry) for both routes, real `.git/shallow` partial for both routes, missing
object mid-session typed `409 history_object_missing` + `410` replay + restore
recovery, dirty/non-Git/partial-marker typed `409`s for both routes, default
disabled `409` for both routes, wrong/padded pin and priority, mixed/duplicate/
illegal encoding/unknown/budget query `400`s, path byte-limit `400`
(including 2000 CJK code points passing schema `maxLength` yet exceeding 4096
UTF-8 bytes), cross-type token `409` without consumption, consumed token
conflict, unknown/altered/terminal-replay `410`, HEAD `405`/Allow GET/empty
non-JSON body/no side effects on initial, token and malformed positions, and
schema mutation negative controls in both directions. Programmatically tightened
low-cap/short-TTL/fake-clock/max-lifetime, completion-time idle refresh and
concurrent duplicate-token authority remain covered by the existing Rust real
router/TCP tests in `crates/xref-server/tests/file_history_pages.rs` and
`directory_history_pages.rs` (distinct from the production-default CLI
262-commit scan-cap/shallow-middle/32-session capacity controls above).

## Covered and intentionally uncovered

Covered: all twenty-five documented paths and schemas above (`search`, `file`,
`file/find`, `file/diff`, `file/blame`, `file/history`, `directory/history`, `symbols/name-prefix`, `xref`, `refs`, `relationships`,
`workspace`, `capabilities`, `stats`, `health`, `symbols`, `files`, `tree`,
`tree/descendants`, `include`, `file/symbols`, `xref/spans`, `context`,
`file/history/pages`, `directory/history/pages`), their
request/query constraints and clamp/strict
semantics documented in OpenAPI and `history-pages-query.schema.json`, the
shared typed error envelope, snapshot pin semantics, the spans/search
completeness flags, the #156 literal find three-outcome/typed-error contract
(including `file_content_unavailable` and fixed 8 MiB `scan_budget_bytes`),
the #183 context batch closed request/HTTP 200 envelope/item wrapper and
item-local vs request-level error boundary, the #186 shared file/xref success
data contracts (context kind=file/xref success data), the #187 shared refs
success data contract (GET refs legacy/exact_path and context kind=refs), the
#189 shared relationships success data contract (GET relationships and context
kind=relationships), the #263 shared search success data contract (GET search
and context kind=search), the #273 explicit `GET /api/v1/search` `mount`
selector request/typed-error contract (unchanged response schema, new
`mount_search_catalog_unavailable`/`mount_search_catalog_unsupported` 409
codes, no context/MCP/CLI/Web extension), the #300 explicit
`GET /api/v1/files/basename` `mount` selector contract (unchanged unscoped
five-field schema, opt-in closed seven-field response schema with direct #278
`work`, #273 fixed 404/409 codes and pin priority, no capability feature/limit
change, no context/MCP/CLI/Web extension), the #190 workspace identity/captured-provenance contract
(`GET /api/v1/workspace`), and the #180 shared closed paged-history model/
query oneOf/route error contract.

Uncovered in this slice: `/snapshots`; response headers
other than `Retry-After` documentation; CLI JSON, MCP local token/argument
rules and full-schema generation. No compatible v1 response or handler was
changed to fit a schema; #180/#183/#186/#187/#189/#190/#193/#195/#197/#202/#205/#207/#209/#213/#215/#217/#220/#223/#226/#228/#229
only add OpenAPI/JSON Schema contract files and validation tests, leaving
#156/#179 and all production file/symbol/tree/include/outline/descendant/blame/history/diff
query, SQL, route, CLI/MCP/Web or index-format behavior untouched.

## Context batch request/response contract (#183)

`POST /api/v1/context` is modeled at the **HTTP wire-parse boundary**, not the
stricter MCP local tool schema:

- **Closed request** (`context-request.schema.json`): top-level closed object
  with raw `snapshot_id` requiring at least one character outside the exact
  Rust/Unicode White_Space set (`U+0009..000D`, `U+0020`, `U+0085`, `U+00A0`,
  `U+1680`, `U+2000..200A`, `U+2028`, `U+2029`, `U+202F`, `U+205F`, `U+3000`)
  matching `str::trim().is_empty()`; other raw values such as U+001C..001F or
  U+FEFF alone are valid request syntax and compare byte-literally (409
  `snapshot_mismatch` if not the loaded id), and 1..=16 ordered `items`;
  request-level malformed JSON, missing/unknown fields, wrong structural
  types, unknown `kind`, 0/17+ items, whitespace-only/empty `snapshot_id`,
  legacy refs non-`usize` `limit`, legacy refs `offset`/`cursor`, non-u32 xref
  line/character, non-i64 `symbol_id`, non-`usize` relationships limit and
  non-null/string origin are typed HTTP 400 `bad_request` before item work.
  Wrong/padded raw pin is HTTP 409 `snapshot_mismatch` (never trimmed);
  missing/unsupported `Content-Type` is 415 `unsupported_media_type` before
  body read; Content-Length/actual body over 256 KiB is 413
  `request_too_large`; body read timeout constant is 5000 ms (400
  `bad_request`, independent of admission; the existing Rust unit test covers
  the timeout path with a controlled short timeout rather than a real 5 s TCP
  sleep); internal failure is 500 `internal`; admission queue timeout is 503
  `busy` with `Retry-After` (`retryable=true`).
  Every item branch is closed with `additionalProperties:false`: `file`
  (`path`, optional null/usize `start_line`/`end_line`), `xref` (`path`,
  required u32 `line`/`character`, optional null/string `origin`), `refs`
  (`symbol_id` i64, optional null/string `origin`), `relationships`
  (`symbol_id` i64, required string `direction`, optional null/string
  `origin`, optional null/usize `limit`), #263/#311 `search` (required string
  `q`, optional null/usize `limit`, and #311 optional omitted-only literal
  string `mount`: omitted keeps the legacy unscoped eight-field item/response
  unchanged; explicit JSON null/number/bool/array/object `mount`, item-level
  `snapshot_id`/`root`/`offset`/`cursor`/pin or any other field is request-level
  400 before any item work; a present string including empty/non-normalized/
  Unicode/space/`+`/`%` is byte-literal, never trimmed/percent-decoded/Unicode-
  normalized, and validated by the same #272/#309 backend mount selector/
  catalog/selection semantics as item-local typed 400/404/409 preserving
  siblings; scoped success data is the closed nine-field search-scope-response
  shape with evaluator-resolved canonical mount evidence field-equal to GET
  /api/v1/search?scope_evidence=1 for the same pin/mount/limit/offset=0; no
  batch continuation, no new kind/work counter) and #270
  `symbol_location` (required signed i64 JSON `symbol_id` only; item
  `snapshot_id`/`root`/`path`/`origin`/`offset`/`cursor`/extra fields and
  missing/non-integer/float/out-of-i64/wrong-type values are request-level
  400 before item work) and #304 `relationship_neighborhood` (required strict
  JSON i64 `symbol_id`, raw non-empty string `origin`, string `direction`;
  optional omitted-only strict JSON unsigned integers `depth` 1..=2 default 1,
  `max_nodes` 1..=64 default 64, `max_edges` 1..=100 default 100,
  `max_output_bytes` 1..=262144 default 262144; missing/null/wrong-type/
  negative/float/out-of-usize fields and item-level snapshot_id/pin/root/
  cursor/graph/extra fields are request-level 400 before item work; legal
  wire integers 0/>max options, i64 <=0, empty/NUL origin and invalid
  direction are item-local 400 bad_request preserving siblings; unknown
  positive symbol is item-local 404 not_found; legacy format-22 missing origin
  index is item-local 409 relationship_origin_index_missing; root-projection-
  too-small is item-local 400 bad_request; unknown non-empty origin is a
  complete root-only success; no CURRENT/cross-origin fallback; success data
  is field-equal to the closed 13-field #293 GET response and reads zero
  source work) and #307 `symbol_details` (HTTP eighth item; #308 thinly maps
  the same closed wire item as the eighth local branch of the existing 27-tool
  MCP openxref_context adapter, still 27 tools/original discovery order).
  #307 requires exact signed i64 JSON
  `symbol_id` (full signed wire range including >2^53 without floating point;
  missing/non-integer/float/1.0/exponent/out-of-i64/wrong-type values and
  item-level snapshot_id/pin/root/path/origin/cursor/extra fields are
  request-level 400 before item work; legal i64 <=0 is item-local 400
  bad_request) and optional omitted-only strict JSON unsigned integers
  `location_limit` 1..=100 default 20, `max_output_bytes` 1..=262144 default
  262144 and `max_source_read_bytes` 1..=67108864 default 8388608 (explicit
  null/negative/float/1.0/exponent/string/bool/array/object/out-of-usize is
  request-level 400; in-wire 0/>max is item-local bad_request without clamp,
  preserving siblings; omitted delegates to HTTP/library defaults). It
  inherits the batch exact pin (wrong pin is 409 before any item work, no
  CURRENT fallback), reuses the same Searcher::symbol_details_with_budget
  evaluator and #286 closed 24-field `symbol_details_json` projection, and
  success data is field-equal to the closed 24-field GET
  /api/v1/symbols/details response for the same pin/effective options
  (metadata/null, strictly ascending raw locations, 0-based half-open UTF-8
  byte offsets and 1-based raw byte line/columns, locations_status, partial,
  work, exact compact core output_bytes). Unknown positive id is item-local
  404 not_found; metadata larger than max_output_bytes is item-local 500
  `symbol_details_output_byte_budget_too_small` (never truncated); other #286
  mappings stay item-local typed errors preserving siblings. Inner
  max_source_read_bytes exhaustion is a successful item with
  `partial.reason=source_read_budget` (never swallows siblings or masquerades
  as a batch error); outer 8 MiB ContextWorkBudget is admitted via the same
  SearchReadBudget hook before any new pinned-content line-index scan and
  charged actual bytes afterwards into work.file_bytes_read (same-item
  same-file line-index cache reuse does not re-read/charge; cross-item calls
  do not share cache; invalid candidates that actually scanned still charge;
  unknown/no-stored/metadata-or-option early rejects charge zero). A 64 MiB
  item cap can never bypass the outer batch cap; batch request_work_bytes or
  deadline exhaustion is a typed batch_limit_exceeded/batch_deadline_exceeded
  item error with no data and skipped tail preserving prior siblings, while
  full item data still consumes the shared 2 MiB response budget). #267 adds
  raw `cursor` to the `refs` branch only when `exact_path` is present: the
  request schema conditional forbids any present `cursor` (and `offset`) when
  `exact_path` is absent while allowing raw values for item-local validation
  when it is present, matching the raw-presence/legal-value split below.
- **Raw item-local refs values**: the presence of `exact_path` (including
  JSON `null` or non-string values) enters exact mode. `exact_path`, `limit`,
  `offset` and #267 `cursor` are therefore allowed as arbitrary raw JSON
  values by the request schema when `exact_path` is present; the server parses
  them and returns isolated HTTP 200 item-local typed errors while keeping
  siblings (legal constraints: `exact_path` is a literal UTF-8 index-relative
  path of at most 4096 UTF-8 bytes, never trimmed/normalized/percent-decoded;
  exact `limit` is a strict integer 1..=1000 without clamp; `offset` is not
  allowed and present offset is rejected before limit/cursor; `cursor` absent
  keeps the unchanged first-page shape, while a present value must be a JSON
  string carrying one server-issued `refs1:` v2 exact_path token bound to the
  same snapshot/symbol/origin/exact_path; null/non-string is item-local
  `bad_request` with the fixed message `cursor must be a string when provided;
  null or non-string values are not accepted`, blank/malformed/oversize/v1/
  wrong-path-origin-symbol tokens reuse the shared GET v2 decoder messages as
  item-local `bad_request`, and a token from another loaded snapshot is
  item-local `snapshot_mismatch`; none is treated as first page, trimmed or
  re-pinned). The cursor is passed verbatim to `refs_exact_path_page_in` with
  the same keyset query and shared batch work/output/deadline budgets as the
  first page; continuation limit is any strict 1..=1000 page size, with no
  cursor session, background continuation, extra GET, automatic paging or
  cross-snapshot switch. A top-level wrong pin remains HTTP 409
  `snapshot_mismatch` before item work. Without `exact_path`, legacy `limit`
  is absent/null or non-negative JSON integer representable as `usize` (default
  100, clamped 1..=1000; negative/float/wrong-type/overflow is request-level
  400) and any present `offset` or `cursor` (including null/non-string) is
  request-level 400 before any item work. Relationships invalid/empty
  `direction`, limit
  0/>100, missing symbol and old missing-origin-index are also HTTP 200
  item-local typed errors; file/xref invalid ranges/out-of-range coordinates/
  missing files are item-local too. #263 search `q` is required/wire-string;
  empty/whitespace-only/filter-only/`sym:`/invalid-regex queries are HTTP 200
  item-local `bad_request` (old GET `/api/v1/search` keeps its top-level 400
  and its `clamp(1..=200)` limit behavior). Context search `limit` is strict
  1..=200 without clamp (default 100): explicit 0/>200 are item-local
  `bad_request`; negative/float/wrong-type/out-of-range are request-level 400.
  #311 explicit-mount search item actual item-local error priority is the
  existing batch deadline entry check first (already-expired deadline reports
  `batch_deadline_exceeded` with zero reads), then strict `limit` 0/>200
  `bad_request` before explicit mount selector/catalog/selection semantics (empty/non-normalized mount 400 `bad_request`; unknown/not in
  captured `selected_mounts` 404 `not_found`; legacy/unavailable catalog 409
  `mount_search_catalog_unavailable`; malformed/unsupported catalog 409
  `mount_search_catalog_unsupported`), all before query business validation and
  any candidate source read; wrong top-level batch pin remains 409
  `snapshot_mismatch` before any item, and outer request-structure 400 precedes
  pin. `context-item-error.schema.json` adds the two mount catalog codes with
  the same closed retryable=false no-data item-error shape. No-mount items keep
  their old error order/behavior unchanged.
  #270 `symbol_location` legal i64 `symbol_id <= 0` is item-local typed
  `bad_request`; positive unknown identity is item-local `not_found`; known
  `no_readable_location` is a successful independent status with no
  `location` field; 4097 candidate rows with no earlier valid definition is
  item-local typed `symbol_location_limit_exceeded` (never
  `no_readable_location`/empty success/internal fallback). The item inherits
  the batch top-level exact pin (wrong pin is 409 before any item work,
  including <=0/unknown items) and reuses the shared #105/#104 query/render
  path so its success data is field-equal to GET `/api/v1/symbols/location`
  for the same pin; it reads no worktree/live file and scans no other symbols,
  but #104 validates candidate coordinates by scanning each candidate file's
  pinned content to build a per-lookup line-start index. The context item
  passes the shared `SearchReadBudget` hook: every actual new line-index scan
  is admitted against deadline + 8 MiB source-work before reading and charged
  actual bytes afterwards into `work.file_bytes_read` (`request_work_bytes`),
  with deadline checks between candidates and on entry/exit; same-item
  line-index cache reuse, unknown ids, cheaply rejected candidates before
  content scans and known identities with no candidate rows do not charge.
  Charging follows actual scans rather than the final status: an invalid
  candidate that triggers a real line-index scan and later fails coordinate
  validation, yielding successful `no_readable_location`, is still charged
  its actual scanned bytes. Budget/deadline
  exhaustion becomes typed `batch_limit_exceeded`/`batch_deadline_exceeded`
  with no data and skipped tail, never `no_readable_location`/internal/cap;
  ordinary GET passes no hook, keeping its existing result/unlimited contract.
  Full data stays inside the shared 2 MiB response budget. #307 symbol_details
  `symbol_id <= 0`, invalid business options and unknown ids follow item-local
  error isolation while metadata-too-small uses item-local 500
  `symbol_details_output_byte_budget_too_small`; its internal per-item source
  cap yields successful `partial.reason=source_read_budget`, precisely distinct
  from outer batch work/deadline typed errors, and all actual new line-index
  scans (including invalid candidates that scanned) are charged to the shared
  batch source budget with same-item cache reuse and cross-item re-scan.
  #274 updates the
  existing MCP `openxref_context` tool to its sixth local item branch (#306
  adds the seventh `relationship_neighborhood` branch; current 27-tool
  inventory) by thinly mapping this same closed signed i64 item:
  required signed i64 JSON integer `symbol_id` only (no item snapshot/root/
  path/origin/offset/cursor/extra fields), local structural errors typed 400
  `bad_request` with zero backend requests, legal i64 values (including 0,
  negatives, `i64::MIN`/`i64::MAX`, >2^53 and unknown positive ids) forwarded
  once as exact JSON integers without clamp/stringify/rounding, including
  alongside the exact_path raw-forwarding refs branch; server item-local
  errors/siblings/budgets/partial results stay authoritative and pass
  through unchanged. Capabilities add no new limit/feature/endpoint field.
- **Closed HTTP 200 envelope** (`context-response.schema.json`): exactly
  `schema_version=1`, `snapshot_id`, ordered `items`, `complete`,
  `partial_reason`, `limit_status`, `response_bytes`, `work`. `complete=true`
  requires `partial_reason=null`, `limit_status.hit=false` with
  `kind/limit/used` all null, and `work.skipped_items=0`; `complete=false`
  requires a non-empty `partial_reason` and one of the three true
  `limit_status` structures: `kind=deadline/limit=5000` (no upper bound on
  `used`, representing elapsed ms), `kind=request_work_bytes/limit=8388608`
  (`used<=8388608`), or `kind=response_bytes/limit=2097152`
  (`used<=2097152`), each with non-negative `used`. `complete=false` does not
  require `skipped_items>0` (the last item may itself hit a limit).
  `items[]` is a closed oneOf of success
  `{index,kind,ok:true,data:<object>}` and error
  `{index,kind,ok:false,error:<context-item-error.schema.json>}` for
  `file/xref/refs/relationships/search/symbol_location/relationship_neighborhood/symbol_details`, with no `data` on
  error and no `error` on success. `data` is always a JSON object; #186
  requires kind=file success data to match the shared
  `file-response.schema.json` and kind=xref success data the shared
  `xref-response.schema.json`, #187 requires kind=refs success data to match
  the shared `refs-response.schema.json`, #189 requires kind=relationships
  success data to match the shared `relationships-response.schema.json`,
  #263/#311 require kind=search success data to match either the shared closed
  eight-field `search-response.schema.json` (legacy/unscoped or omitted-mount
  item; fixed-pin GET `/api/v1/search` first page at offset=0, including
  candidate/scanned/full_scan/next_offset/complete/truncated and UTF-16/byte
  ranges) or the mutually disjoint shared closed nine-field
  `search-scope-response.schema.json` (#311 explicit-mount item with
  evaluator-resolved canonical mount evidence matching GET
  `/api/v1/search?scope_evidence=1` with same pin/mount/limit/offset=0; missing/
  wrong/extra mount evidence cannot masquerade as scoped and the old strict
  schema still rejects the new nine-field shape; budget/deadline exhaustion is
  an item error with no data, not a partial success shape, and
  `work.search_items_ok` counts both unscoped and scoped successful search
  items with no new counter), and #270 requires kind=symbol_location
  success data to match the shared `symbol-location-response.schema.json`
  (same closed located/no_readable_location shapes as GET
  `/api/v1/symbols/location`, with no_readable_location having no location
  property; item-local errors use `context-item-error.schema.json`, whose
  closed code enum adds `symbol_location_limit_exceeded`), and #304 requires
  kind=relationship_neighborhood success data to match the shared
  `relationship-neighborhood-response.schema.json` (same closed 13-field
  GET /api/v1/symbols/relationship-neighborhood shape including exact compact
  output_bytes, partial and work; raw metadata reads charge zero source work,
  while full item data still consumes the shared 2 MiB response cap with
  over-budget full serialized items becoming typed `batch_limit_exceeded`, never
  truncated success), and #307 requires kind=symbol_details success data to
  match the shared `symbol-details-response.schema.json` (same closed 24-field
  GET /api/v1/symbols/details shape including raw metadata/locations/status/
  partial/work and exact compact output_bytes; item-local errors use
  `context-item-error.schema.json`, whose closed code enum adds
  `symbol_details_output_byte_budget_too_small`). `work` closes
  `items_requested/items_processed/successful_items/failed_items/
  skipped_items/file_items_ok/xref_items_ok/refs_items_ok/
  relationships_items_ok/search_items_ok/symbol_location_items_ok/
  relationship_neighborhood_items_ok/symbol_details_items_ok/
  file_bytes_read/budget`, with fixed
  constants `budget={items:16,request_bytes:262144,response_bytes:2097152,
  work_file_bytes:8388608,deadline_ms:5000}`, counts bounded 0..16 and
  `file_bytes_read` 0..8388608. `work` is closed (`additionalProperties:false`)
  and both #304's additive `relationship_neighborhood_items_ok` and #307's
  additive `symbol_details_items_ok` are present in **every** HTTP 200 context
  batch response, including batches containing only pre-#304 kinds (value 0).
  Compatibility is explicit: tolerant clients that ignore unknown fields may
  accept these additive fields; strict clients using a pre-#304 or pre-#307
  closed `context-response.schema.json` reject the new response on `work`
  (extra property) even when their request contains only old kinds, so they
  must update their local schema version with the server (old strict schemas
  are not wire-compatible with the new closed response). Old MCP/archive
  responses lacking one or both additive fields remain accepted only by the
  thin MCP passthrough path for old-kind requests, not by the current closed
  HTTP response schema; MCP openxref_context (#308) remains 27 tools with
  eight local branches and accepts symbol_details items via thin single-POST
  pass-through (structural validation is local typed 400 with zero backend
  requests; server item-local errors/siblings/budgets/partials remain
  authoritative). Old archive/mock responses lacking symbol_details_items_ok
  still pass through for old-kind requests, but fail closed as typed internal
  when the request or response contains a symbol_details item. Item-local failures,
  old posting/origin
  unavailability, refs inner page partial (`data.complete=false` /
  `next_cursor`) and search result page partial (`complete=false` /
  `next_offset`) are valid inside a `complete=true` batch; only cumulative
  batch limits make `complete=false`. The 200 response is never converted to
  an HTTP batch error for item-local errors, and no 408/405 is invented.
- **Standard JSON Schema limits handled in the real harness**: JSON wire
  integer lexemes (e.g. `1.0`/exponents are accepted as integral by Draft2020
  but rejected by Rust serde where an integer is required), platform `usize`
  range (64-bit CI tested; >`u64` is request-level 400), UTF-8 byte lengths
  (snapshot pin pattern, 4096-byte exact path, 256 KiB body, 2 MiB response)
  versus code-point `minLength`, cross-field numeric equations
  (`items_requested=len(items)=successful+failed+skipped`,
  `items_processed=successful+failed`, per-kind ok counts,
  `response_bytes` equals actual serialized JSON byte length, `index` is
  0..n-1 order, `limit_status.used` per-kind semantics, and `complete`/
  `limit_status` coupling) are verified by the real HTTP harness, not claimed
  expressible in standard JSON Schema.
- **#263/#311 search budget hook and coverage**: candidate verification reads
  in `Searcher::search_with_checkpoint_and_budget` (including
  `search_in_mount_with_checkpoint_and_budget_and_scope` for #311) and
  coordinate-render reads in the shared full-search core both pass through the
  same `ContextWorkBudget` `SearchReadBudget` hook (deadline check +
  `content_length` pre-admission before the real content read, then actual byte
  charge); the same 8 MiB work budget, 2 MiB output budget, 16-item limit and
  fixed 5 s batch deadline apply across search and all sibling kinds, with no
  reset or nested permit. Both read phases are charged by actual source blob
  length even for no-hit/Unicode-superset/short-literal full-scan/regex
  queries; only the selected mount's candidates/hits are read and charged,
  metadata/graph/response output bytes are never source work, and a zero-source
  legal sibling at the exact 8 MiB boundary still succeeds before the next
  positive read returns typed `batch_limit_exceeded` with no data and a skipped
  tail. `crates/xref-index` unit tests observe deterministic before/after read
  counts; `crates/xref-server/tests/context_search.rs` verifies exact scan +
  render byte accounting, pre-read stop, request-structure/mount errors and the
  real 2×2 MiB exact 8 MiB boundary; `search_mount_selector.rs` covers the real
  Git `.repo` A/B multi-mount scoped context item, raw Git blob oracle, dirty
  live isolation, global top-K negative, direct GET `scope_evidence=1` parity,
  mixed scoped/unscoped batch/work accounting, subset/unsupported/legacy
  errors and default/retained context router parity; real Git/TCP coverage is
  also in `crates/xref-cli/tests/context_search_serve.rs` and retained
  expired-deadline coverage in `retained_http_context_batch.rs`. Real TCP
  schema tests in `tools/test_api_v1_schema.py` cover search parity, strict
  limits, schema validation, scoped context parity/errors/mixed batches and a
  4.3 MB render-reread pre-admission rejection.
- **#307 symbol_details coverage**: `crates/xref-server/tests/symbol_details.rs`
  extends the existing real temporary Git/SCIP A/B + dirty C fixture with
  `symbol_details_context_batch_real_git_scip_shared_work_and_parity`,
  `symbol_details_context_batch_response_cap_typed_error_and_skipped` and
  `symbol_details_context_large_item_cap_cannot_bypass_batch_8m_boundary`.
  Real loopback HTTP POST /api/v1/context default/explicit-option items are
  field-equal to same-pin direct GET /api/v1/symbols/details (closed 24 fields);
  same-name distinct identities, >2^53 exact high IDs vs neighboring unknown,
  external/no-stored zero scans, K/K+1 location_limit, compact core output_bytes
  K/K+1 and metadata-too-small item-local 500 preserving siblings, <=0/business
  option out-of-range item-local 400 preserving siblings, 16-item boundary,
  invalid candidate that scanned charging actual bytes while returning
  no_readable_location, same-item multi-location single scan vs cross-item
  re-scan/charge, inner max_source_read_bytes=1 successful source_read_budget
  partial not swallowing a following valid item, and mixed
  file/search/symbol_location/refs/relationships/relationship_neighborhood +
  symbol_details batch source-byte conservation are asserted. Request-level
  400 matrix covers missing/null/string/bool/float/1.0/exponent/out-of-i64/
  out-of-usize/unknown item fields with no items; wrong pin is batch 409 before
  item work. A real 4 MiB file fixture proves outer 8 MiB exact accounting: a
  file item reads 4 MiB, a 64 MiB-item-cap symbol_details succeeds and charges
  another 4 MiB to reach 8 MiB, the next identical item is rejected at
  admission as typed batch_limit_exceeded/request_work_bytes with no data and
  skipped tail, while direct GET and an isolated single 64 MiB item batch still
  succeed (large item cap cannot bypass the outer batch cap). Another real TCP
  test repeats a metadata-only ~180 KB signature symbol 16 times to hit the
  shared 2 MiB response cap: successful prior items equal direct GET, the first
  over-budget item is typed batch_limit_exceeded/response_bytes with no data and
  skipped tail, raw response_bytes matches and stays <=2 MiB, and
  file_bytes_read stays 0. `crates/xref-server/src/lib.rs` unit test
  `context_symbol_details_deadline_budget_scans_and_zero_source_paths` covers
  expired deadline zero work, same-item single scan, cross-item re-scan,
  scanned-invalid charging, no-stored/unknown zero, <=0/business option/
  metadata errors, internal partial zero scans, and pre-admission rejection of
  a 64 MiB item when only 1 B of batch budget remains. Python schema tests
  update request/response/item-error legal/negative controls, work checker,
  OpenAPI assertions and add a real TCP context symbol_details parity/shared
  work/error test; workflow producer/report verifier accept pre-#304/#304/#307
  closed work shapes plus symbol_details kind (tests in
  `tools/test_bench_agent_workflow_ab.py`). #308 maps the identical closed
  symbol_details item in the existing MCP openxref_context tool as its eighth
  branch (still 27 tools/original discovery order): local structural 400 zero
  backend requests, raw signed i64/options omitted-only forwarding, same-pin
  HTTP batch/GET parity, internal source_read_budget partial vs outer typed
  batch limit distinction, 8x1MiB same-file per-item cache/cross-item rescan
  shared-cap evidence, real exact_path refs v2 cursor mixed forwarding, old
  archive/mock missing-count fail-closed on new request/response kind and
  pass-through for old kinds. MCP real A/B+dirty C parity and raw-wire tests
  live in `crates/xref-cli/tests/mcp_context_symbol_location_serve.rs` and
  `mcp_stdio.rs`; official SDK verifier expands to 121 checks (A=152, B=144).
  Old archive/mock responses lacking symbol_details_items_ok still pass
  through for old-kind requests, but fail closed typed internal for new-kind
  requests.
- **#270 symbol_location coverage**: `crates/xref-server/tests/context_symbol_location.rs`
  uses real temporary Git A/B + two SCIP origins + injected SQLite hard-cap
  candidates + real loopback HTTP to compare direct GET and context item data
  against an independent raw SQLite + raw `git show <commit>:<path>` oracle
  (same bare ID across generations, same-name distinct identities, CRLF+UTF-8
  and non-BMP byte columns not UTF-16, external `no_readable_location` with no
  location, unknown `not_found`, <=0 item-local `bad_request`, 4096/4097 row
  cap, mixed sibling isolation, request-level 400s with no items, wrong-pin
  409 priority, exact real line-index scan bytes in `file_bytes_read`, 2 MiB
  output budget with typed item error/skipped tail, dirty worktree isolation,
  read-only CURRENT/index/repo, unchanged capabilities). Additional real
  Git/TCP large-file (~1 MiB) test verifies 10 repeated symbol_location items
  charge 7x file bytes then reject the 8th before reading, search sibling
  (2x) leaves room for 5 symbol_location items, file sibling (1x) leaves room
  for 6, and early unknown/<=0 rejects charge zero bytes. A separate real TCP
  adjacent-pair test verifies a known symbol whose candidate scans the file
  then fails line-cache validation returns 200 `no_readable_location` with no
  location and charges exactly the file bytes, while a second known symbol
  with location rows deleted also returns `no_readable_location` and charges
  zero (batch `file_bytes_read` remains one file length). `symbol_location.rs`
  unit tests cover budget pre-read rejection, post-read charge, same-item
  cache single charge, between-candidate deadline and unknown/cheap-reject
  zero calls; `crates/xref-server/src/lib.rs` unit tests cover expired
  deadline, exhausted-budget pre-read WorkLimit, real scan charge and GET
  parity; `retained_http_context_batch.rs` covers retained/default byte parity,
  direct GET parity, 2x located item scan charge and expired-deadline zero
  source bytes; `crates/xref-cli/tests/context_search_serve.rs` remains the
  real Git/TCP regression for the existing five kinds; Python
  `tools/test_api_v1_schema.py` updates request/response/item-error schema
  legal/negative controls, `assert_context_response` work checker and
  `check_symbol_location_data_semantics`, OpenAPI assertions, and validates
  real HTTP context symbol_location against GET parity and actual scan bytes.
  #274 maps this sixth item into the existing `openxref_context` MCP tool
  (local closed schema, raw signed i64 forwarding, local structural 400 zero
  backend, server item-local errors/budgets/partial results pass-through)
  without adding a tool or capability.
- **#267 exact_path explicit cursor continuation coverage**: context exact_path
  refs items reuse the existing `refs_exact_path_page_in` parser/ownership/
  keyset/response path unchanged; the context layer only captures raw `cursor`
  presence, rejects non-string values item-locally and passes string tokens
  verbatim (no trim/fallback/re-pin). No cursor session, background work,
  extra GET or cross-snapshot switch exists; the same shared work/output/
  deadline budgets apply to every continuation item. Real TCP `tools/
  test_api_v1_schema.py` (`RefsDataContractHttpSchemaTest`) covers 60+75+70
  variable-limit context pages field-equal to GET v2, limit change/replay,
  partial page-budget 186+19 continuation on the edge snapshot, partial
  occurrence/no-hit, raw null/non-string/blank/malformed/oversize/v1/wrong
  path-origin-symbol/cross-pin/legacy request 400/offset/top-level 409 errors
  with sibling preservation, actual SQLite occurrence-key + Git blob oracle
  and source/index/CURRENT immutability. Rust fixture/real TCP CLI tests cover
  shared work/output budget rejection with cursor pages; injected expired
  deadline unit tests prove cursor items are skipped before any source read.
- **Coverage split**: real Git A/B + dirty/Unicode + two-origin SCIP fixed B
  pin (with stale A pin 409), all eight HTTP legal item kinds (#263 search,
  #270 symbol_location, #304 relationship_neighborhood and #307 symbol_details
  added) with direct-route field parity, dirty/future isolation, mixed item-local
  exact raw/null/offset/relationships/range/search errors with sibling
  preservation, legacy wrong-type request 400s, old missing origin-index/
  posting item errors, 1/16/17 item boundaries, 256 KiB body exact/over
  boundary, Content-Type 415 matrix, real TCP 8 MiB source-work cap with
  skipped items (including search scan+render pre-check) and real TCP 2 MiB
  response cap, plus real-response bidirectional mutations, are tested in
  `tools/test_api_v1_schema.py` (`ContextBatchHttpSchemaTest`). The controlled
  cooperative deadline transfer (`batch_deadline_exceeded`, retryable true,
  `limit.kind=deadline,limit=5000`) is exercised by the existing injected-
  deadline Rust unit tests and schema-level deadline response validation; it
  is not claimed to be a real 5-second TCP sleep. Existing HTTP schema tests,
  27 MCP tools (#274 adds no tool/capability; `openxref_context` now declares/
  maps eight local branches including `symbol_location`, #304/#306
  `relationship_neighborhood` and #307/#308 `symbol_details`), the six original
  OpenAPI paths and the #183 context path remain intact; #186 adds only the
  eighth existing GET /api/v1/xref path
  and #187 adds only the ninth existing GET /api/v1/refs path. MCP
  `openxref_context` (#264) thinly maps the same #263 search item in the
  existing tool (still 27 MCP tools; then five local item branches, now seven
  with #274/#306): its stricter
  local JSON schema/deserialization requires a string `q`, optional strict
  integer `limit` 1..=200 (default 100, never clamped) and rejects item-level
  `snapshot_id`/`root`/`offset`/`cursor`/extra fields plus missing/wrong-type
  `q` and negative/float/overflow/wrong-type `limit` locally as 400
  `bad_request` with zero backend requests. Integer `limit` 0/>200 and
  empty/filter-only/`sym:`/invalid-regex `q` are forwarded once in the same
  single `POST /api/v1/context` and remain HTTP 200 item-local `bad_request`
  preserving siblings; wrong pins, shared budgets/absolute batch deadline,
  item-local errors and partial/`next_offset`/result shapes come only from
  HTTP with no local recomputation/fabrication, retry, implicit follow-up GET
  or automatic paging. HTTP request/response schema and the #263 semantics
  above are unchanged. MCP `openxref_context` (#269) also thinly maps the #267
  explicit v2 cursor on `exact_path` refs items inside the same 27-tool
  inventory (then five item branches, now seven with #274/#306): its advertised JSON tool schema declares
  optional string `cursor` on the refs branch and uses an `allOf` condition to
  forbid any present `cursor` when `exact_path` is absent (legacy refs branch);
  the schema description explicitly notes that the raw MCP parser accepts
  arbitrary JSON `cursor` values only on exact_path items so HTTP remains the
  single source of truth for item-local typed errors (`null`/non-string/blank/
  malformed/wrong-owner `bad_request`, other-loaded-snapshot `snapshot_mismatch`)
  and sibling preservation, while the advertised SDK schema types only the
  legal optional cursor string. Legal tokens are forwarded verbatim in the
  same single `POST /api/v1/context` with no trim/predecode/guess/first-page
  fallback/preflight GET/retry/repin/auto-pagination, preserving
  `data`/`error`/`complete`/`terminal`/`evidence`/`work`/`next_cursor` and real
  `response_bytes` under the same 8 MiB source/2 MiB output/16-item/5 s batch
  budgets. Legacy refs items without `exact_path` reject any present `cursor`
  (including `null`/non-string) locally as typed 400 with zero backend request;
  other item cursors/unknown fields stay structural local 400s. HTTP
  request/response schema and #267 semantics are unchanged. #274 adds the
  sixth `symbol_location` item branch to the same tool and schema (27-tool
  inventory): closed object with required signed i64 JSON integer `symbol_id`
  (`minimum`/`maximum` exact i64 bounds), `additionalProperties=false`, no
  item `snapshot_id`/`root`/`path`/`origin`/`offset`/`cursor`/extra fields;
  missing/non-integer/float/1.0/exponent/out-of-i64/wrong-type values are
  local typed 400 `bad_request` with zero backend requests; legal i64 values
  including 0, negatives, `i64::MIN`/`i64::MAX`, >2^53 and unknown positive
  ids are forwarded once as exact JSON integers (never clamped/stringified/
  rounded) in both the normal and exact_path raw-forwarding branches. MCP
  passes through server item-local errors/siblings, `located` raw byte
  coordinates (field-equal to GET `/api/v1/symbols/location`),
  `no_readable_location` without `location`, unknown/<=0/4096/4097 cap,
  wrong/padded raw pin, work/limits/response_bytes/structuredContent and
  partial/source/response/deadline responses; it never computes locations or
  budgets locally or auto-fetches/preflights/retries/repins/extra-GETs/splits.
  #306 adds the seventh `relationship_neighborhood` item branch to the same
  existing 27-tool adapter and schema: closed object (`required=["kind",
  "symbol_id","origin","direction"]`, `additionalProperties=false`, exactly
  `kind/symbol_id/origin/direction/depth/max_nodes/max_edges/max_output_bytes`;
  no item snapshot/root/cursor/pin/extra fields), `symbol_id` exact signed i64
  JSON integer range (including >2^53 without float; legal <=0 forwarded for
  HTTP item-local bad_request), raw string `origin`/`direction` (empty/NUL
  origin and invalid direction forwarded for HTTP item-local bad_request),
  optional omitted-only strict unsigned integer options over the full usize
  wire range with business ranges/defaults 1..=2/1..=64/1..=100/1..=262144
  documented and delegated to HTTP defaults (0/>max stay HTTP item-local
  errors preserving siblings; null/negative/float/exponent/string/out-of-usize
  and malformed/unknown fields are local typed 400 with zero backend requests).
  Structurally valid batches forward the original item order/values/omitted
  options in exactly one POST; response/limits/work/partial/errors and the
  closed 13-field graph data equal the same-pin direct HTTP batch/GET
  (including unknown-origin complete root-only 200, raw parallel/diamond/cycle/
  self-loop edges, exact compact output_bytes, unknown/high-id and old origin
  index item-local errors, zero source work and shared 16-item/2 MiB/8 MiB/5 s
  budgets). Old archive/mock responses lacking `relationship_neighborhood_items_ok`
  still pass through for old-kind requests, but fail closed as typed internal
  rather than new-kind success when a `relationship_neighborhood` item is
  requested. The locked SDK verifier covers schema plus mixed/zero-source/
  wrong-pin context checks (116 checks total); mcp_stdio mock and real
  Git/SCIP A/B tests cover structural zero-request, raw i64/options,
  semantic item-local siblings, old response fail-closed, rich raw graph and
  dense large-field response-cap file-before/file-last source-work behavior.

## Context file/xref success data contract (#186)

`context-response.schema.json` constrains successful `data` for
`kind=file` and `kind=xref` (and only when `ok=true`) by `$ref` to the shared
GET response schemas (#186; `kind=refs` is likewise constrained by
`refs-response.schema.json` from #187 below and `kind=relationships` by
`relationships-response.schema.json` from #189 below), item error schema is
reused unchanged, and all #183 `complete`/`limit_status`/batch accounting
invariants are unchanged.

- **File data = `file-response.schema.json` (existing schema reused as-is)**:
  both `GET /api/v1/file` (`file_window_json`) and context
  (`file_window_json_budgeted`) share the same 8 closed fields
  `snapshot_id/path/lang/encoding/start_line/end_line/total_lines/lines`;
  `encoding` is const `utf-8-lossy`; all line numbers are non-negative;
  `lines` is an array of strings; window limits (default 2000, hard 5000),
  empty EOF tail (`start_line == total_lines` -> `lines=[]`) and invalid
  ranges (400 item error in context, never partial success data) are
  unchanged. `file_window_json_budgeted` has no partial-success return path:
  work/deadline exhaustion returns `SourceReadError` and context emits an item
  error while siblings survive.
- **Xref data = `xref-response.schema.json` (new shared closed schema)**:
  both `GET /api/v1/xref` (`point_xref_json_budgeted(..., None)`) and context
  (`Some(&mut budget)`) share the exact same success JSON; budget/deadline
  checks are `?` early exits into `SourceReadError` -> context item error,
  with no budget/partial fields in xref data. Top-level 10 closed fields:
  `snapshot_id`, `status` enum `resolved|ambiguous|unresolved|unsupported`,
  `primary_symbol_id` (integer >=1 or null), `targets[]`, `refs_for`
  (same presence/coupling as primary; equality checked by the harness),
  `refs_endpoint` const `/api/v1/refs`, `via_reference` boolean,
  `candidate_count`/`candidate_count_raw` (u32 or null, min 0),
  `candidates_truncated` boolean (true is legal production partial evidence,
  not a batch error).
  - Each `targets[]` is a 15-field closed object: `symbol_id` (i64, >=1),
    `rank` (i32 >=0), `confidence` const `heuristic` and `confidence_scope`
    enum `current|import` (derived `current_confidence`/`confidence_scope`:
    import-time `exact` is exposed as heuristic+import), `name`, `kind`,
    `role` (`definition`/`declaration`/empty when no location), `scheme`,
    `raw_symbol`, `location` (bare 7-field location or null), `definition`
    (definition-role evidence location or null), `definitions[]`,
    `locations[]` (evidence locations max 4096 items), `via` enum
    `null|l1+scip`, `origins[]` (unique strings).
  - `location` is the bare 7-field shape (`path`, non-negative u32
    `start_byte/end_byte/start_line/start_character/end_line/end_character`);
    `definitions[]`/`locations[]`/`definition` use the 11-field closed
    evidence shape (those 7 + `role` enum `definition|declaration` for
    locations, const `definition` for definitions; `origins[]` non-empty
    unique strings; derived `confidence` heuristic + `confidence_scope`
    current/import). They are intentionally distinct `$defs`.
  - Schema-expressible coupling: `status=resolved` iff non-null
    `primary_symbol_id`/`refs_for` (and non-empty targets); `unresolved` and
    `unsupported` have empty targets; definitions-path (`via_reference=false`)
    `resolved` is count 1/targets 1, `ambiguous` is count >=2/targets >=2,
    `unresolved` has null counts and empty targets, and `unsupported` is
    impossible; reference-path (`via_reference=true`) has non-null counts
    (resolved >=1, unresolved/unsupported count 0 and empty targets).
    `candidate_count` zero iff `targets` is empty (non-null count), positive
    iff targets is non-empty, and non-empty targets require positive
    `candidate_count` (null remains legal only for no-occurrence
    `via_reference=false` unresolved; real ambiguous zero-candidate with
    empty targets and count 0 remains valid).
    `definition` is non-null iff `definitions` has length exactly 1 (if/then
    in both directions), so real empty-definition (`location=null` external)
    and multiple-definition (`definitions` length >=2, `definition=null`)
    outputs remain valid; per-target `location=null` requires `role=""`.
    Presence coupling between `locations[role=definition]` and `definitions`
    is also schema-enforced via `contains`: locations containing a
    definition-role item iff `definitions` is non-empty (so a definition
    location with `definitions=[]`/`definition=null`, or non-empty
    `definitions` without any definition location, is rejected).
  - **Cross-field invariants not expressible in standard JSON Schema** are
    enforced by the real harness and documented here:
    `refs_for == primary_symbol_id`; non-null `primary_symbol_id` must be one
    of the returned target `symbol_id`s; target `symbol_id`s are unique;
    `definition == definitions[0]` when non-null; `definitions` is exactly the
    ordered filtered list `[l for l in locations if l["role"] ==
    "definition"]` (covers subset, missing/extra entries, ordering and the
    unique-definition copy; not just a one-way subset); location coordinate
    ordering (`start_byte <= end_byte`, `start_line <= end_line`, character
    ordering on same line); for file data
    `start_line <= end_line <= total_lines` and
    `len(lines) == end_line - start_line` with raw blob/split oracle;
    `candidate_count == len(targets)` whenever non-null; raw byte/UTF-16
    coordinates match independent raw Git blob oracles. Mutation tests assert
    schema rejection for all expressible required/unknown/type/null/enum/
    static-bound/coupling rules and semantic-helper rejection for these
    cross-field invariants, including real-HTTP-derived mutations that set
    `primary_symbol_id` and `refs_for` together to a non-target id 101, clear
    real `definitions`/`definition` while definition locations remain, reorder
    or add unmatched definitions, duplicate target ids, and change a real
    non-empty reference to `ambiguous` with `candidate_count=0` while keeping
    non-empty targets.
- **Real TCP parity / coverage**: `tools/test_api_v1_schema.py`
  (`ContextBatchHttpSchemaTest`) extends the real public temporary Git
  A/B/SCIP/dirty fixture (dirty worktree + future untracked content excluded,
  separate A/B fixed pins, wrong pin 409 for GET/context, same-name different
  identity across A/B, raw Git blob oracle) with: Unicode/space/literal `%`
  path + multibyte UTF-8 identifier and content; UTF-16 emoji surrogate shift
  and byte offsets; CRLF bytes kept in lines and CR-trimmed coordinate lookup;
  empty file default/empty windows; 5010-line file default 2000 window,
  hard 5000 clamp, tail/empty EOF window (`lines=[]`); xref definition,
  reference, declaration+definition multi-location, SCIP definition, multiple
  definitions for one identity, external target (location null/role empty),
  C++ overload ambiguous, unresolved zero-candidate ref, no-occurrence
  unresolved, origin present/absent/unknown l1 fallback, old missing
  origin-posting index (point xref still 200; refs/relationships origin
  errors item-local with siblings), plus copied-snapshot real HTTP controls
  for `candidates_truncated=true` and `unsupported`; GET and context data are
  compared full-field for every legal input, context item errors leave
  siblings intact, 16-item mixed batch includes refs validated by the shared
  refs schema and relationships validated by the shared relationships schema,
  and bidirectional wrapper/target/evidence mutations validate both schemas
  and the item error branch. The full existing schema suite (including #183's
  34+ tests and #156/#180 tests), 17 MCP tools, and all request/MCP/transport
  semantics remain untouched; the OpenAPI path-set expectations moved 7 -> 8
  for GET `/api/v1/xref`, move 8 -> 9 for GET `/api/v1/refs` (#187), and move
  9 -> 10 for GET `/api/v1/relationships` (#189); the #183 synthetic contract
  fixture's file success data `{}` is updated to a legal file-shaped object
  and its refs/relationships success data to legal closed objects for the new
  nested rules.

## Context refs success data and GET `/api/v1/refs` shared contract (#187)

`refs-response.schema.json` is the closed shared contract for `GET
/api/v1/refs` 200 responses and successful `POST /api/v1/context` `kind=refs`
item data. It does not change any Rust handler, query/pagination/order/budget
semantics, MCP schema, transport, web client, OpenAPI request behavior (only
documents the existing GET route) or response shape. Context budget/source
read/deadline exhaustion remains a typed item error, never a partial success
data shape; inner refs page partial flags are legal 200 data and do not make
the batch `complete=false`.

- **Two genuinely different production top-level shapes (never mixed)**:
  `GET /api/v1/refs` and context `refs` both call `build_refs_page_json` for
  the legacy no-path mode and `build_refs_exact_path_page_json` /
  `refs_exact_path_page_in` for the explicit literal `exact_path` mode. The
  root schema is a closed `oneOf` of two closed objects:
  - `legacyResponse` (11 fields): `snapshot_id`, `requested_symbol_id`,
    `references[]`, `next_cursor` (non-empty string or null), `next_offset`
    (1..10000 integer or null), `complete`, `evidence_budget_reached`,
    `evidence_complete`, `response_bytes` (0..2097152), `partial_reason`
    (non-empty string or null), `work` (`ref_rows`/`target_rows`/
    `evidence_rows`, all non-negative). It never allows `exact_path`,
    `origin`, `limit` or `terminal`.
  - `exactPathResponse` (14 fields): the same shared fields plus `exact_path`
    (1..4096 code points), nullable `origin`, strict `limit` 1..1000,
    `terminal` boolean, and 5-field `work` (`posting_rows`, `ref_rows`,
    `target_rows`, `evidence_rows`, `sqlite_vm_steps`, non-negative). It never
    allows `next_offset`.
  - Shared `reference` occurrence (22 required fields, closed):
    `path`, `kind`, `status` enum `resolved|ambiguous|unresolved|unsupported`,
    `relation` enum `primary|candidate|mixed|alias_primary|alias_candidate|
    alias_mixed|other`, nullable `target_symbol_id` (i64 positive) and
    `target_rank` (i64 non-negative), unique `origins[]` (max 1024), booleans
    `primary_conflict`/`primary_is_final`/`evidence_partial`/
    `candidates_truncated`, `partial_reason` (non-empty string or null),
    unique `untargeted_origins[]` (max 1024), nullable
    `confidence` (`heuristic` or null) and `confidence_scope`
    (`current|import` or null), six non-negative u32 byte/line/UTF-16
    coordinates, optional `origins_truncated`/`untargeted_origins_truncated`
    (present only as const `true`; absent means not truncated), and
    `evidence[]` (max 512). Each evidence item is a closed 9-field object:
    `origin`, `target_symbol_id`/`raw_target_symbol_id`/`rank` (i64 positive
    / positive / non-negative), `confidence` const `heuristic`,
    `confidence_scope` `current|import`, `status` same 4-value enum,
    `relation` `primary|candidate|alias_primary|alias_candidate|other`,
    `via_alias` boolean.
- **Schema-expressible coupling** (all rejected by mutation tests):
  `complete=true` requires `next_cursor=null`; `complete=false` requires a
  non-empty `next_cursor` string and non-empty `references`; legacy
  `complete=true` also requires `next_offset=null`; exact `terminal` and
  `complete` are equivalent. `evidence_budget_reached=false` requires
  `partial_reason=null` and `evidence_complete=true`; a non-null
  `partial_reason` or `evidence_complete=false` requires
  `evidence_budget_reached=true`; `evidence_budget_reached=true` requires
  either a non-empty `partial_reason` or `evidence_complete=false`.
  `evidence_complete=true` requires every row `evidence_partial=false` with no
  truncation flag; `evidence_complete=false` requires a row containing one of
  those flags (`contains`). Per row, `evidence_partial=true` iff
  `partial_reason` is non-null; `primary_is_final=true` requires
  `evidence_partial=false`, `partial_reason=null` and no optional truncation
  flags, while `primary_is_final=false` requires at least one such partial
  indicator. `relation=other` couples null target/rank/confidence/scope; other
  relations require an integer target id and `primary`/`alias_primary`
  require `target_rank=0`; nullable `confidence` and `confidence_scope` are
  present/absent together; `origins` may be empty only with
  `origins_truncated=true`; non-other complete rows require non-empty
  `evidence`. For complete rows (`evidence_partial=false`), evidence
  direction/selected-relation coupling is also schema-enforced without
  dynamic IDs: `relation=other` requires every evidence item to be
  `relation=other`; alias row relations require at least one
  `alias_primary`/`alias_candidate` evidence item and no direct
  `primary`/`candidate` evidence item; direct/mixed row relations require at
  least one direct `primary`/`candidate` evidence item (so direct+alias coexists
  must select direct and a complete row cannot relabel retained direct
  evidence as other). Partial rows (`evidence_partial=true`) are deliberately
  exempt from these direction constraints because a returned prefix may omit
  the chosen evidence. Empty `references` iff `response_bytes=0` is also
  schema-enforced. Each evidence item couples `primary`/`alias_primary` to
  `status=resolved,rank=0` and forbids `candidate`/`alias_candidate` from that
  pair.
- **Semantic oracle invariants not expressible in standard JSON Schema**
  (verified by `check_refs_data_semantics` / `check_refs_cumulative_pages` on
  real HTTP payloads plus negative controls):
  `snapshot_id`/`requested_symbol_id`/`exact_path`/`origin`/`limit` request
  echo; every exact-branch `row.path == data.exact_path` (literal range
  isolation for all terminal/partial pages); `len(references) <=` the
  effective requested limit in both legacy and exact modes;
  `response_bytes` equals the compact serialized byte length sum of the
  returned `references[]`; `refs1:` cursor hex decodes to a versioned payload
  (`v=1` legacy, `v=2` exact) bound to snapshot/symbol/origin/exact_path and
  the last occurrence `(path,start_byte,end_byte)` with no unknown/missing
  fields; legacy offset `next_offset` equals `offset+len(references)` when
  emitted and stays within 10000; occurrence keys are strictly sorted and
  duplicate-free across pages with no missing rows (cumulative chain ends in
  the only `complete=true` page); raw byte/line/UTF-16 coordinates match an
  independent raw Git blob oracle; evidence items are sorted by
  `(origin,relation,rank,target_symbol_id)`; `via_alias` exactly tracks
  `target_symbol_id != raw_target_symbol_id`; evidence relation identity
  matches the requested symbol id (`primary`/`candidate` target equals
  requested, alias/other target differs); complete-row selection is derived
  independently from evidence rather than trusting row target id
  (`store.rs` requested/direct evidence wins over a single alias identity;
  alias is chosen only without direct evidence; `other` only when both are
  absent; partial rows are not over-inferred from a finite prefix); scalar
  `relation`/`target_rank`/`confidence`/`confidence_scope` and `status` agree
  with those complete chosen evidence tuples; origins/targeted origins are
  sorted unique and (when not truncated) equal the union of evidence and
  untargeted origins.
- **Real TCP coverage** (`RefsDataContractHttpSchemaTest` in
  `tools/test_api_v1_schema.py`): temporary public Git repo fixed A/B snapshots
  with two actual SCIP origins (`ctx-a`/`ctx-b`), L1 fallback files, same-name
  different-symbol pins, future C and dirty worktree excluded, Unicode/space/
  `+`/`%`/CJK and NFC/NFD literal paths, UTF-16 emoji surrogate offsets,
  default/explicit/l1/unknown origins, legacy offset/v1 cursor and exact
  v2 cursor continuation, complete/empty/no-hit/terminal controls, cursor
  mode/cross-pin isolation, real copied-snapshot single-occurrence evidence
  truncation (600 targets -> 512 observed, `complete/terminal=true`,
  `evidence_budget_reached=true`, `evidence_complete=false`,
  `partial_reason=null`, row `evidence_partial=true`/`primary_is_final=false`)
  and aggregate page budget (`request evidence budget reached`) pages:
  exact `src/many.c` 186+19=205 occurrences, legacy 187+25=212 occurrences,
  no duplicates/gaps; old format-22 copy lacking
  `ref_origin_occurrence_keys` keeps legacy default/explicit-origin fallback
  and exact default supported while exact explicit-origin returns typed
  `409 refs_exact_path_unavailable` on GET and isolated context item error
  with siblings, without implicit rebuild/write.
  `partial_reason` stays null for a single-occurrence intrinsic cut (top-level
  `evidence_budget_reached=true`/`evidence_complete=false` carries it) while
  page-budget cuts carry `partial_reason` and `evidence_complete=true`.
- **Coverage split**: real-response bidirectional mutations cover top-level
  and nested required/extra fields, mode mixing, wrong types/nulls/enums,
  static bounds, continuation/terminal and evidence-budget/partial/truncation
  coupling, row scalar/target/confidence coupling, evidence/candidate
  coupling, plus legal zero/terminal/occurrence-partial/page-partial/
  truncated-origins/untargeted-truncated controls and context wrapper
  (`refs` nested validation; relationships nested validation from #189 and
  error branch without data). Semantic-helper negative controls tamper response
  bytes, echoes, exact-path sibling/NFC-NDF row leaks, row counts over the
  requested limit, cursor payload fields/version, reference order/duplicates,
  raw coordinates, evidence order/via_alias/identity/scalar summaries/
  origins, dropped direct evidence relabelled other, direct+alias selection of
  alias, and cumulative page chains while remaining schema-valid where
  applicable; legal controls retain empty/terminal, true other, direct+alias
  choosing direct, partial limited-prefix, real partial/page-budget and old
  format-22 responses. The existing 37+ Python schema suite, request/MCP/transport
  semantics and all response shapes remain unchanged; OpenAPI path set moves
  8 -> 9 only for the documented existing GET `/api/v1/refs` route.

## Context relationships success data and GET `/api/v1/relationships` shared contract (#189)

`relationships-response.schema.json` is the closed shared contract for `GET
/api/v1/relationships` HTTP 200 responses and successful `POST
/api/v1/context` `kind=relationships` item data. It adds no production
behavior, route, request field, filter, range, or graph inference; it only
documents the already-existing GET path in OpenAPI (path set 9 -> 10).

- **One shared shape, no branches**: both handlers call the same
  `relationship_page_json` builder over
  `Searcher::relationships_one_hop`. It returns exactly 7 closed top-level
  fields: `snapshot_id` (non-empty string), `symbol_id` (i64, full Rust i64
  range without assuming positive SQLite rowids), `direction`
  (`incoming|outgoing`; production does not support `both`), `origin`
  (string or null filter echo), `limit` (strict integer 1..100, default 20),
  `edges` (array, max 100) and `truncated` (boolean). There are no
  budget/partial fields, cursor/continuation/total fields, kind filters or
  target-side file fields; context deadline/budget exhaustion is an item
  error, never a partial success data shape.
- **Closed 12-field edge**: `relationship_id`, `origin`, `source_symbol`,
  `target_symbol`, `source_symbol_id`, `target_symbol_id`, `source_file_id`,
  `source_file`, `is_reference`, `is_implementation`, `is_type_definition`,
  `is_definition`. `relationship_id`, endpoint ids are required i64 (full Rust
  i64 range; SQLite rowids and FK-referenced symbol ids are not constrained
  positive by `verify_relationship_schema`); `origin` and both raw producer
  symbol spellings are required strings; `source_file_id` is a required
  non-null i64 (format-22 DDL declares `INTEGER NOT NULL` and `Searcher` load's
  `verify_relationship_schema` rejects nullable DDL; full Rust i64 range for
  the rowid alias), while `source_file` (string or null) is nullable when a
  loadable dangling `source_file_id` cannot be joined to `files.path`; the four
  stored SCIP flags are required booleans. There are intentionally no
  range/span/location fields, no evidence array and no fabricated target file
  fields.
- **Schema-expressible invariants** (mutation-tested): closed required/
  additionalProperties, types, direction enum, strict limit 1..100, edges max
  100, `truncated=true` requires at least one edge, and empty `edges` requires
  `truncated=false`.
- **Cross-field semantics not expressible in standard JSON Schema** are
  enforced by an independent semantic oracle (`check_relationships_data_semantics`
  in `tools/test_api_v1_schema.py`) against an independent raw SCIP fact/Git
  blob fixture: request echo `snapshot_id`/`symbol_id`/`direction`/`origin`/
  effective `limit` (default 20); `edges` strictly ascending by
  `relationship_id` with no duplicate ids; `len(edges) <= limit`;
  `truncated=true` implies `len(edges) == limit` (and SQL limit+1 lookahead
  proves at least one further row exists), while `truncated=false` permits
  `len(edges) <= limit` including exactly `limit` when no further row exists;
  **unconditionally for every edge** (independent of whether an expected-edges
  oracle list is supplied): incoming requires `edge.target_symbol_id ==
  requested symbol_id`, outgoing requires `edge.source_symbol_id == requested
  symbol_id`, and a non-null request `origin` requires every
  `edge.origin == origin` (self-loop is legal when its selector endpoint
  matches; no-origin/empty/truncated controls remain legal); each edge's
  origin/raw source/target/flags match expected deduped raw SCIP facts
  (duplicate same endpoints+flags collapse to one row using minimum source file
  id; same endpoints with different flags remain distinct edges); endpoint
  symbol ids match independent canonical symbol-key lookup (including
  per-origin local symbols and same-name different-identity L1/SCIP symbols);
  `source_file_id` is always non-null and `source_file_id`/`source_file` match
  the fixed Git tree path oracle or the copied dangling-provenance null-path
  control; external targets with no location remain raw evidence without
  fabricated ranges; GET and context success data are full-field identical for
  the same parameters.
- **Real TCP/Git/SCIP coverage** (`RelationshipsDataContractHttpSchemaTest`
  in `tools/test_api_v1_schema.py`): temporary public Git A/B fixed snapshots
  with two actual SCIP origins, same-name different-identity L1/SCIP/local
  endpoints, incoming/outgoing, origin filter and unknown-origin empty page,
  L1 empty page, default/explicit/truncated limit boundaries (including
  len==limit with truncated=false and truncated=true), duplicate/conflicting
  evidence, Unicode raw symbol and literal Unicode/space/`%` source path,
  external no-location target, dirty/future C exclusion, wrong/missing pin,
  unknown symbol (404/item error, never empty success), invalid direction
  (including `both`, non-echoing) and invalid limits, old format-22 copied
  snapshot missing explicit-origin composite indexes (unfiltered GET still
  200; origin-filtered GET 409 `relationship_origin_index_missing` with
  index/fresh-index guidance and context isolated item error no data), copied
  snapshot with dangling `source_file_id` yielding legal `source_file=null`,
  plus a copied snapshot with a nullable `source_file_id` DDL/null row whose
  real CLI load is rejected with `symbol_relationships.source_file_id must be
  NOT NULL; rebuild with xref index`, GET/context full-field parity, context
  siblings, and HEAD behavior of this GET-only registration (axum default HEAD
  handling: same status/headers as GET with empty body, no explicit 405/Allow:
  GET). The missing `symbol_relationships` table empty-success branch in
  `Store` is unreachable through current `Searcher` load because
  `verify_relationship_schema` rejects format-22 snapshots without that table;
  the schema still allows legal empty pages with `truncated=false`. The
  existing 41+ Python schema suite, request/MCP/transport semantics and all
  response shapes remain unchanged.

## Workspace identity and capture-time provenance contract (#190)

`workspace-response.schema.json` documents the already-existing `GET
/api/v1/workspace` 200 response (OpenAPI path set 10 -> 11; no new route,
handler, field or production behavior). The route is GET-only with no explicit
HEAD 405 handler: axum's default HEAD handling returns the same status/headers
as GET with an empty body.

- **Request**: `snapshot_id` is optional; omitted discovers the currently
  loaded in-memory snapshot; a present value (including empty or whitespace)
  is compared byte-literally without trimming and a mismatch returns typed 409
  `snapshot_mismatch`. It never reads disk `CURRENT`, live Git HEAD/worktree,
  another retained generation or a global catalog.
- **Closed top-level fields (6)**: `snapshot_id`, `generation`,
  `repositories`, `selection`, `source_revision`, `runtime_build`. The oracle
  asserts `snapshot_id == generation` and exact equality with the independent
  manifest/Git/runtime-build oracle; `runtime_build` (binary version/commit/
  dirty/index_format) is verified against the same process's
  `/api/v1/capabilities.build` and is never a corpus revision.
- **`source_revision` union** (top-level and per-repository):
  - `unknownSourceRevision` (7 closed fields, no `capture`) documents the exact
    shape constructed by `unknown_source_revision`: const `schema_version=1`,
    `kind="unknown"`, `status="unknown"`, null commit/observed_head/dirty and
    non-empty reason. Used by legacy manifests and unsupported/missing blocks.
  - `capturedRevision` (#192 production normalization): production
    `normalized_source_revision` accepts only exact 8-field + full 16-field
    capture (git clean/dirty/unknown or directory unknown) or exact 8-field +
    minimal 2-field capture (kind/status unknown unverified mount); the exact
    7-field unknown legacy shape is retained. Version-1 partial/extra, bad
    OID/fingerprint/count/coupling or unsupported kind/status/version is
    replaced by the constructed 7-field unknown instead of being cloned
    verbatim or preserving extra fields. Full/minimal `captured_files` must
    match repository `files` (or top-level actual file count), and clean/dirty/
    unknown null/identity/observed-head and capture sample/count/trunc/head
    equations plus 40/64-hex commit ids and 64-lowercase-hex blake3
    fingerprint are enforced by production. The semantic helper and exact
    manifest/raw-Git oracle additionally enforce dynamic equations and full
    expected payload equality. The committed strict schema mirrors the #192
    supported shapes: capturedRevision is a closed oneOf of exact clean/dirty/
    unknown Git, directory unknown and minimal unverified branches with
    kind/status enums, static null/identity/zero coupling, 40/64-hex OID and
    64-lowercase blake3 patterns and sample maxItems; header-only/partial/extra
    pseudo-clean shapes are rejected directly by the schema, while dynamic
    equality/count/sample equations remain helper/oracle checks.
- **`repositories[]`** (closed 10 fields): `name` non-empty (helper also
  rejects control characters), `mount` non-empty string or null (null only
  legacy fallback; helper requires normalized workspace-relative mount), `files`
  u64, `revision` `"unknown"` or 40/64-hex Git object id (strict Git identity
  checked against raw Git oracle), enum `revision_status=clean|dirty|unknown`,
  nullable `observed_head` (Git object id or null)/`dirty`, non-empty `reason`
  string, `revision_override` null or closed `{source:"local_manifest",
  form:"extend_project", declared_revision:non-empty <=1024 code points}`
  (parser/helper additionally enforce UTF-8 bytes<=1024, non-blank and no
  control characters; it never feeds actual revision), and the
  `source_revision` union. The production derivation of `revision_status`/
  `revision`/observed/dirty/reason from `source_revision` is enforced by the
  semantic helper for all payloads and exact expected oracle rejects wrong
  clean/dirty commits, override masquerading as actual revision and tampered
  mount identities. Strict schema also enforces mount=null => exact
  unknownSourceRevision, revision/revision_status="unknown",
  observed_head/dirty/revision_override=null; helper rejects a mixed list of
  legacy null-mount repositories and normal mounted ones (real whole-block
  legacy and normal same-name mounts remain positive). Helper unconditionally
  validates strict source shapes (including captured_files==repository files
  and stable-false exact worktree sample length) without requiring an expected
  copy.
- **`selection`**: null, or closed 5 fields const `schema_version=1`,
  `kind="openxref-manifest-mount-subset"`, `mode="explicit_mounts"`,
  non-empty unique `selected_mounts[]` strings and u64 `captured_files`.
- **Semantic oracle** (`check_workspace_data_semantics` in
  `tools/test_api_v1_schema.py`) independent of payload self-summary:
  full-field comparison against expected built from captured manifest + SQLite
  file counts + raw Git commits/content + `/api/v1/capabilities.build`; every
  repository scalar (`revision_status`, `revision`, `observed_head`, `dirty`,
  `reason`) derived from `source_revision`; clean commit==observed_head and
  clean capture head_before==head_after==commit, matched_head_blobs==
  captured_files, zero modified/untracked/dirty; dirty commit null and stable
  observed head; directory/unknown null triples; capture sample/count/
  truncation equations (modified/untracked sample is first min(count,50);
  worktree_dirty_sample is first <=20 of the **before** status while count is
  max(before.len,after.len), so capture-time growth can legally have
  truncated=true with an empty/short sample, e.g. before=[] after=[late.c] ->
  sample=[],count=1,truncated=true; reduction before=[early.c] after=[] ->
  sample len=1,count=1,truncated=false; both real wrapper fixtures tested;
  worktree_changed=false requires exact len==min(count,20), with stable dirty
  short-sample mutations rejected); terminal-LF and OID/fingerprint format
  mutations (including consistent identity pollution) are rejected by strict
  schema patterns/lengths and helper checks; repository mount uniqueness;
  selection mounts sorted unique and exactly equal repository mounts,
  sum(files)==captured_files and captured_files==actual total (explicit
  expected_captured_files when provided, otherwise top source
  capture.captured_files; response-only coordinated mutation rejected without
  a full expected payload); non-selection workspace allows unowned root files
  and only asserts sum(repo.files)<=actual total; minimal/full capture
  captured_files agree with fixed-snapshot
  per-mount ownership counts (precomputed once at snapshot load from immutable
  file metadata + manifest mount prefixes; no per-request tree scan) and
  top-level captured file count; workspace_repositories block requires
  mode=repo_manifest_mounts (unknown/missing mode falls back to legacy);
  non-selection workspace may legally have unowned root files
  (sum(repo.files) < total). Deep equality rejects cross-generation identity,
  same-name mount substitution, override masquerading as actual revision,
  runtime_build commit substituted as source commit, wrong clean/dirty commit,
  count/selection tampering and any expected-vs-actual provenance mismatch.
- **Real TCP/Git/.repo manifest coverage** (`WorkspaceContractHttpSchemaTest`
  in `tools/test_api_v1_schema.py`): temporary real Git workspace with
  standard `.repo/manifest.xml` include stub + `.repo/manifests/default.xml`,
  two mounts with same project name (`shared/project` at mount-one/mount-two
  with same relative file path and different commits/raw blobs), unique
  project with supported `.repo/local_manifests/*.xml` extend_project
  override, non-Git mount (kind directory/full capture), missing mount
  (files=0/kind unknown/minimal capture), root unowned file; real fixed A/B/C
  generations under one index (A all clean, B mount-one empty-commit HEAD move
  + mount-two dirty uncommitted + override v2, C mount-two committed clean
  commit + override v3), then live HEAD moved to D and dirty worktree;
  retained `--snapshot A/B` servers and CURRENT C server prove fixed snapshots
  never read live Git/HEAD/worktree and raw Git blob/commit oracle matches.
  Also explicit `--mount mount-one/` normalized subset selection (only selected
  mount, selected_mounts=["mount-one"], captured_files=1), plain clean Git
  root, dirty Git root, non-Git directory root, legacy manifest without
  source_revision/workspace_repositories (repo_counts fallback mount=null/
  unknown/legacy reason), unsupported source_revision version + malformed
  capture and unsupported workspace_repositories block degradation, malformed
  workspace_repositories entry degradation, unsupported revision_override
  degradation, missing per-repository source_revision degradation, bad
  selection -> null; #192 real loadable partial/extra top-level capture and
  header-only repository clean normalize to exact 7-field unknown (dropping
  forward fields), bad OID/fingerprint/count and empty/control name,
  duplicate/invalid mount, invalid override (control / UTF-8 >1024 bytes /
  blank), and selection extra/duplicate/unsorted/unknown/count mismatch become
  legacy fallback or null while normal same-name mounts/override/subset stay,
  real deterministic Git-wrapper
  capture-time before->after worktree status growth (before=[] after=[late.c]
  -> sample=[],count=1,truncated=true) and reduction (before=[early.c]
  after=[] -> sample len=1,count=1,truncated=false) with status unknown/
  observed head preserved, and real CLI serve loader rejection (`format=21` ->
  incompatible index format 21, expected 22). GET
  no-pin/correct-pin parity, empty/whitespace/wrong/padded pin typed 409 with
  no path leakage, GET-only HEAD default 200/409 empty-body behavior, and
  schema/helper mutations cover missing/extra/type/null/enum/static bounds
  (selection uniqueness/bounds, override fields, runtime_build fields,
  repository closed fields/types/enums/override) plus schema-or-helper rejected
  pass-through mutations (clean missing/commit/capture/hex/dirty coupling,
  capture counts/samples/fingerprint/head flags, legacy extra capture/kind/
  observed/dirty/reason, clean-dirty-unknown repository coupling) and
  schema-valid oracle negative controls (cross-generation, same-name mount swap,
  counts, wrong clean commit, runtime_build commit as source, capture count/
  truncation/head flags, selection count, override as revision, and terminal-LF
  pollution of commit/observed_head/head_before/head_after/source_fingerprint
  including consistently polluted identity equality). The existing
  45+ Python schema suite, request/MCP/transport semantics and all response
  shapes remain unchanged.

## Capabilities discovery and effective-limit contract (#193)

`capabilities-response.schema.json` documents the already-existing `GET
/api/v1/capabilities` 200 response (OpenAPI path set 11 -> 12; only this path
added; no new route, handler, field, protocol version, feature, CLI option or
production behavior besides fixing the reported effective search deadline).

- **No query/pin discovery**: handler `v1_capabilities(State(st))` has no query
  extractor. Arbitrary query strings (`?snapshot_id=wrong`, empty, unknown or
  malformed `%ZZ`) are ignored and return byte-identical 200 bodies for the
  loaded in-memory snapshot; there is no 409 snapshot_mismatch from this route,
  no disk CURRENT read/write and no other-generation selection. Retained
  `--snapshot A` reports the loaded A identity.
- **Closed top-level fields**: 14 required (`api_version`, `snapshot_id`,
  `index_format`, `build`, `endpoints`, `limits`, `features`,
  `symbol_name_substring`, `file_literal_find`, `refs_exact_path`,
  `symbol_name_qualified`, `tree_descendant`, `literal_fulltext_cursor`,
  `languages`) plus optional
  `file_diff_pair` present iff `features.file_diff=true`. `build` is closed
  3-field `version/commit/dirty` (running binary, never corpus revision):
  `commit` is full 40/64 lowercase hex or `unknown`, `dirty` is
  `true`/`false`/`unknown`, `commit=unknown` forces `dirty=unknown` (known
  commit with undecidable dirty may still be `unknown`), and CR/LF are
  rejected (including terminal LF). Top-level `index_format` is `const 22`
  (current `INDEX_FORMAT`) and matches `workspace.runtime_build.index_format`
  and `stats.build.index_format`; a future format change must update this
  contract rather than silently widening the current-format schema.
- **Fixed inventories**: `endpoints` is the default 37 unique `/api/v1/...`
  strings (schema enum 40 values + 37..=40 items + uniqueItems), optionally
  extended with `/api/v1/file/mount-history` iff the explicit opt-in
  mount-history route is registered, `/api/v1/file/mount-blame` iff the
  independent explicit embedding mount-blame route (#283) is registered and/or
  `/api/v1/file/mount-diff` iff the independent explicit embedder fixed-pair
  mount-diff route (#292) is registered (each optional endpoint present iff its
  own feature is present; each route is independent and never advertises
  another; all three routes can be registered together with independent
  authorization roots, plus default `/api/v1/symbols/relationship-neighborhood`
  and fixed feature/limits added by #293); `limits` has 76
  keys unchanged by mount-history/mount-blame/mount-diff opt-in: 61 compile-time fixed
  `const` integers and 15 dynamic runtime-effective limits with static
  production clamp bounds (`search_execution_deadline_ms` 0..=u64::MAX; for each of
  `history_pages_*` and `directory_history_pages_*`:
  `page_size_default`/`page_size_max` 1..=100, `commit_scan_limit` 1..=256,
  `output_bytes_limit` 1..=262144, `max_active_sessions`/`idle_timeout_ms`/
  `max_lifetime_ms` `>=1` up to u64::MAX without pinning defaults). The
  cross-field `page_size_default <= page_size_max` relation is not statically
  expressible in JSON Schema and is enforced by the independent semantic
  checker on any payload. `features` has 34 default keys: 27 fixed `true`
  consts (including `relationship_neighborhood=true` and
  `literal_fulltext_cursor=true`) and 7 dynamic booleans (`symbol_name_substring_top_k`,
  `symbol_name_qualified_top_k`, `tree_descendant_top_k`,
  `file_history_pages`, `directory_history_pages`, `file_diff`, `cors`), plus
  optional independent `mount_file_history=true`, `mount_file_blame=true`
  and/or `mount_file_diff=true` present iff their own explicit route is
  registered; schema `allOf` and the independent semantic checker enforce exact
  per-route coupling between each feature and its optional endpoint (default/
  retained/no-opt-in payloads stay 37/35/76 and contain none; one optional
  route gives 38/36; two give 39/37; all three give 40/38). Optional `mount_file_diff_pair`
  is present iff `features.mount_file_diff` is true and contains only the
  closed two-field `{old_snapshot_id,new_snapshot_id}` (new must equal
  top-level `snapshot_id`, A=A allowed; never roots/mappings). `languages` is exactly 18 closed rows (id/name/
  extensions/filenames/l0_search/l1_parse/l1_xref/l2_import/
  l2_verified_producer/render_highlight/notes) with exact per-row consts
  (oneOf + uniqueItems), the compiled capability matrix rather than corpus
  languages.
- **Detail objects and couplings**: `symbol_name_substring`,
  `file_literal_find`, `refs_exact_path`, `symbol_name_qualified`,
  `tree_descendant` and `literal_fulltext_cursor` are closed objects with fixed
  semantic consts (`loopback_only=true`, 4096 scan budgets, outcomes, cursor
  version/bound conditions, fixed #314 literal budget/cursor/response limits,
  `http_only_opt_in=true`, `retained_router_supported=false`, etc.) and
  non-empty notes/limitations. Schema `allOf`
  if/then/else enforces `features.symbol_name_substring_top_k ==
  symbol_name_substring.enabled`, the same for qualified/tree descendant, and
  `features.file_diff` iff `file_diff_pair` present. The independent semantic
  checker additionally enforces `file_diff_pair.new_snapshot_id == snapshot_id`
  directly on any payload (not via an old pair oracle), and feature/detail
  agreements independently of the full expected inventory.
- **Effective runtime limits**: `v1_capabilities` reports
  `st.search_deadline.as_millis()` saturated to u64 (default 5000; sub-millisecond
  durations floor to 0 and durations whose millisecond count exceeds u64,
  including `Duration::from_millis(u64::MAX) + 1ms`, saturate to u64::MAX;
  public `router_with_workers_and_limits(..., Some(Duration))` injection
  reports the actual value) instead of the prior hard-coded default.
  Paged-history limits report the effective store limits (defaults 20/100/32/
  300000/1800000/256/262144; programmatic `FileHistoryPagesOptions` /
  `DirectoryHistoryPagesOptions` injection reports clamped values—including
  zero→1 and `page_size_default > page_size_max` where default clamps to max—
  and the real routes enforce them; valid large active/idle/lifetime values
  remain legal and are not pinned to defaults). Other fixed limit values remain
  compile-time constants; no CLI option was added for limits.
- **GET-only default HEAD/method behavior**: the route is registered with
  `.get()` only and has no explicit HEAD 405 handler: axum default HEAD handling
  returns 200 with the same Content-Type/Content-Length as GET and an empty
  body; POST/PUT/DELETE/PATCH return 405. The route returns only 200 on success
  (no query/error path); no path/credential/CORS origin/`file_diff_pair` root
  leaks; reads never rewrite CURRENT or generation files.
- **Independent oracle and negative controls**:
  `CapabilitiesContractHttpSchemaTest` in `tools/test_api_v1_schema.py` embeds
  independent endpoint/feature/limit/language/detail inventories and compares
  the full response (including build parity with health/stats/workspace and
  snapshot parity) over real Git A/B/C generations and real CLI/TCP servers:
  default CURRENT C, retained `--snapshot A`, disabled routes typed 409
  `*_unavailable` and wrong-pin 409/malformed-query 400/legal combinations,
  `--file-diff-old-snapshot A --cors-origin ...` pair/route/leak checks,
  `--file-history-pages --directory-history-pages` effective defaults and real
  paginated routes, individual `--symbol-name-substring`,
  `--symbol-name-qualified` and `--tree-descendants` flags/routes, ignored
  query strings, HEAD/method behavior and index no-write. It also mutates valid
  payloads across closed/top-level/build/endpoints/limits/features/detail/
  language/coupling cases for schema rejection—including all paged limit static
  clamp bounds, build commit/dirty shape and terminal LF, `index_format=21`—
  and runs coordinated real-payload semantic negatives (`page_size_default >
  page_size_max`, `file_diff_pair.new_snapshot_id != snapshot_id`, wrong
  40-hex/unknown dirty runtime build against the clean-checkout expected build
  oracle) plus boundary positive controls. The independent semantic checker
  `check_capabilities_data_semantics` needs no full expected payload; the test
  also checks the OpenAPI 12-path set, GET-only operation, no parameters and
  the corrected `info.description` (workspace and capabilities no longer listed
  as outside). Rust `crates/xref-server/tests/capabilities_contract.rs` covers
  real TCP A/B/C fixed/default/retained parity and programmatic injected search
  deadline (321ms, sub-ms 0, zero, exact u64::MAX and true overflow saturation)
  and paged-history effective limits (including saturation at u64::MAX, clamp
  enforcement and no-write fingerprints).

## Fixed-snapshot stats and semantic coverage contract (#195)

`stats-response.schema.json` documents the already-existing `GET /api/v1/stats`
200 response (OpenAPI path set 12 -> 13; only this path added; no new route,
handler field, query policy, CLI/MCP/Web, health/snapshots, transport, index
format or production query strategy).

- **Loaded identity/pin behavior**: `snapshot_id` and `generation` are both the
  currently loaded in-memory generation and equal; no query/pin discovery, no
  disk CURRENT read/write. Handler uses existing `ApiQuery<V1Stats>` with only
  optional `snapshot_id` and no `RawQuery`: omitted returns loaded generation;
  a present value (including empty/whitespace-wrapped/malformed percent
  literal) is compared byte-literally -> mismatch typed 409
  `snapshot_mismatch`; unknown query parameters are ignored (not 400);
  duplicate `snapshot_id` is typed 400 `bad_request`. The route has only
  `.get()` with no explicit HEAD handler: axum default HEAD returns 200, same
  Content-Type/Content-Length and empty body; other methods 405.
- **Build**: closed 4 fields `version`/`commit`/`dirty`/`index_format` (same
  running-binary provenance as capabilities/workspace/health; never corpus
  revision or manifest builder). Commit is full 40/64 lowercase hex or
  `"unknown"`, dirty is `"true"/"false"/"unknown"` with commit unknown forcing
  dirty unknown, CR/LF rejected, current `index_format` const 22.
- **Counts**: non-negative integers; `files` = SQLite `files` row count,
  `symbols` = `symbols` row count, `refs` = `refs` occurrence row count,
  `indexed_files` = loaded snapshot file metadata map count. Independent
  semantic oracle verifies each against fixed SQLite data and asserts
  loaded-snapshot `files == indexed_files`, never deriving expected from the
  stats payload.
- **Languages**: array of unique closed `{id, files}` rows grouped from
  `files.lang` ordered ascending by `id`; id from the compiled 18-language
  matrix (unknown/duplicate id rejected); units are files, not occurrences;
  exact list/counts checked against SQLite `GROUP BY lang ORDER BY lang` (empty
  array valid for an empty snapshot); legacy format22/no-SCIP does not change
  grouping. The semantic checker's `sum(languages[].files) == files` invariant
  relies on the current `files.lang TEXT NOT NULL` DDL (store.rs): every files
  row contributes to exactly one `GROUP BY lang` bucket, so a future DDL
  change making `lang` nullable must revisit this assumption/helper explicitly.
- **Coverage**: closed object with `by_origin`, `uncovered_snapshot_files`,
  `skipped_scip_documents`, nullable `active_origin`. `by_origin` is unique
  closed `{origin,state,count}` rows; origin non-empty (arbitrary real SCIP
  origin name allowed, no fixed origin enum), state enum
  `covered/skipped/failed` (design-documented legacy states supported),
  count non-negative; oracle asserts exact SQLite `GROUP BY origin,state
  ORDER BY origin,state`, uniqueness of (origin,state) pairs and ascending order.
  Multiple origins may cover one file, so `sum(by_origin.count)` may exceed
  `files` and is deliberately **not** constrained equal; `uncovered_snapshot_files`
  is the distinct count of files with no `document_coverage` row of any
  origin/state; appeared language/coverage groups have counts >= 1 (top-level
  zero counts remain legal). Independent semantic checks enforce
  `indexed_files == files`, `covered = files - uncovered`, per-origin summed
  row counts <= `covered`, and `covered <= sum(all row counts)` (empty groups
  have sum/max 0), which allows cross-origin overlap without allowing empty or
  over-counted coverage. `skipped_scip_documents` and `active_origin` come from
  the **loaded generation** `manifest.import` `skipped`/`origin` fields
  (incremental builds may synthesize/inherit metadata; null/0 without an import
  block; not a global latest/unique producer claim). Valid real CLI import
  origins may contain interior CR/LF; they are preserved with JSON escaping
  (no extra origin CR/LF ban). Empty coverage with equal uncovered/files and no
  SCIP is legal; partial/multi-origin coverage and skipped SCIP documents are
  legal.
- **Independent real TCP/Git/SCIP oracle and negative controls**
  (`StatsContractHttpSchemaTest` in `tools/test_api_v1_schema.py`): temporary
  real Git A/B generations with fixed A served under old pin while CURRENT=B,
  no-SCIP and multi-origin/skipped SCIP fixtures (existing Python SCIP builders
  + import-scip CLI), no/malformed/whitespace/old pin behavior, query
  unknown/duplicate/malformed matrix, GET/HEAD/405 methods, build parity with
  same-process capabilities/workspace/health, exact full-field comparison to
  independently built expected from raw SQLite/manifest/Git/runtime build,
  CURRENT/index fingerprint no-write, schema/helper negative controls
  (missing/extra/type/negative counts, unknown/duplicate languages, unknown
  state/duplicate pair, unsorted by_origin, distinct uncovered/multi-origin
  overlap/active_origin nullability, wrong snapshot/generation/build/build
  commit/dirty/index_format, import skipped mismatch, duplicate language sum),
  and positive controls for legal legacy empty coverage, multi-origin overlap,
  skipped state and empty-looking partial coverage. The existing Python schema
  suite (57+ tests) and Rust `api_v1`/CLI regressions remain unchanged.

## Fixed-snapshot recent single-file history contract (#220)

`file-history-response.schema.json` documents the already-existing
`GET /api/v1/file/history` 200 response (#70/#167 single-file recent history,
not #180 paged history). This is a documentation-only formalization: OpenAPI
path set 21 -> 22 adds only this existing route, and no production Rust/CLI/
MCP/Web, other route, index format, authorized root or Git access strategy is
changed. Authoritative request/response behavior is in `docs/api-v1.md` §4.2.

- **Closed response model**: fifteen top-level fields (`snapshot_id`,
  `recorded_commit`, `path`, `limit`, `max_commits_scanned`,
  `max_output_bytes`, `entries`, `commits_scanned`, `output_bytes`, `complete`,
  `truncated`, `shallow`, `renames_followed`, `rename_boundary_note`,
  `incomplete_reasons`) and seven-field closed entries (`commit`, `parents`,
  `author_name`, `author_email`, `author_time`, `committer_time`, `subject`).
  `recorded_commit`, entry `commit` and each parent OID require strict
  lowercase full 40- or 64-hex Git OIDs (trailing LF/uppercase/partial rejected;
  real SHA-256 repositories accepted). `parents` preserves every raw commit
  parent in header order (root empty, merge multiple; no first-parent/single
  parent restriction). `author_time`/`committer_time` are signed i64 Unix
  seconds with full i64 bounds (negative/zero/limits legal, not assumed
  nonnegative/monotonic). `author_name`/`author_email`/`subject` are opaque
  production lossy-decoded strings with no invented non-empty/date/path/length
  restrictions. `path` echoes the validated normalized literal repo-relative
  request path; `renames_followed` is const false and `rename_boundary_note`
  is the fixed production `RENAME_BOUNDARY_NOTE`.
- **Request, pin, root and method**: handler is the existing
  `ApiQuery<V1FileHistory>` / `v1_file_history_in` / `history_with_validated_root`
  adapter. Required `path`/`snapshot_id`; optional strict `limit` 1..=100
  default 20, `max_commits_scanned` 1..=4096 default 256, `max_output_bytes`
  1..=1048576 default 262144, never clamped. Rust `usize::from_str` extraction
  boundaries keep leading zeros and percent-encoded plus accepted while raw
  '+' (form-decoded space), negative/fraction/empty/overflow values and
  duplicate known keys are typed 400. Missing/empty/whitespace-only raw pin
  (Rust `trim().is_empty()`) is 400; any non-blank raw pin is compared
  byte-literally WITHOUT trimming (padded correct pins 409), before fixed
  authorized root/manifest/Git/path/limit checks. Unknown extension parameters
  are ignored by the existing global convention (no #217 strict whitelist) and
  cannot set repository/root/revision/commit. Explicit `--root`/ServerOptions
  root wins; otherwise immutable manifest root fallback; absent/non-Git root
  409 `history_repository_unavailable`; dirty/unknown/legacy/non-Git/invalid
  recorded commit 409 `snapshot_revision_unavailable`; partial/promisor 409
  `history_repository_unsupported`; missing recorded/ancestor commit or tree/
  object 409 `history_object_missing`; missing tracked path 404 `not_found`;
  Git <2.45 500 `history_git_unsupported`. Route is GET-only with axum default
  GET-fallback HEAD (same status/Content-Type/Content-Length, empty body for
  200 and error responses) and other methods 405.
- **Local semantics vs oracle**: schema + `check_file_history_data_semantics`
  enforce local invariants without Git: `len(entries) <=
  min(limit, commits_scanned)`, `1 <= commits_scanned <= max_commits_scanned`,
  `0 <= output_bytes <= max_output_bytes`, `output_bytes` exactly equal to
  the sum of Rust `serde_json::to_vec(&FileHistoryEntry)` compact UTF-8 JSON
  lengths in declaration field order (custom serde-compatible escaping/control
  and integer matching; empty entries => 0; not HTTP body/raw Git bytes);
  complete iff reasons empty; truncated iff limit/scan/output cap reason
  present; shallow iff `shallow_repository` present; fixed production reason
  order/uniqueness; `limit_reached` and `commit_scan_limit_reached` mutually
  exclusive; `limit_reached` requires `commits_scanned >= limit+1` and without
  output cap `len(entries) == limit`; scan reason requires
  `commits_scanned == max_commits_scanned`; output cap may leave empty/0
  entries because complete entries are not split/oversized raw commit;
  shallow-only need not fill `limit`. Query-aware context mirrors the
  raw-untrimmed pin matching and optional snapshot/recorded_commit/path/budget/
  entries/counts/flags/reasons oracle fields. Local checks do NOT authenticate
  real ancestry/order/attribution/OIDs/merge/create-delete-recreate-rename
  evidence/provenance: those use an independent raw `git rev-list --max-count`
  full-ancestry + raw `cat-file commit` parser + per-parent/tree/path entry
  comparison oracle in `FileHistoryContractHttpSchemaTest` (real HTTP over
  temporary Git fixtures), including real payload schema/helper/oracle-only
  mutation controls and positive opaque/i64/64-hex/path-boundary controls.
  OpenAPI path-set expectation was 22 at #220 (now 26 after #223, #226, #228 and #229).

## Fixed-snapshot pair single-file text diff contract (#223)

`file-diff-response.schema.json` documents the already-existing
`GET /api/v1/file/diff` 200 response (#81/#170 fixed-pair single-file text
diff, backed by `pinned_file_diff_for_snapshots`). This is a
documentation-only formalization: OpenAPI path set 22 -> 23 adds only this
existing route, and no production Rust/CLI/MCP/Web, other route, index format,
authorized root, Git access/config strategy or response shape is changed.
Authoritative request/response behavior is in `docs/api-v1.md` §4.4.

- **Closed response model**: twenty top-level fields (`old_snapshot_id`,
  `new_snapshot_id`, `path`, `old_commit`, `new_commit`, `old_blob`,
  `new_blob`, `same_blob`, `context_lines`, `max_output_bytes`, `max_lines`,
  `timeout_ms`, `hunks`, `output_bytes`, `line_count`, `complete`,
  `truncated`, `shallow`, `diff_note`, `incomplete_reasons`); each hunk is a
  closed six-field object (`old_start`, `old_lines`, `new_start`, `new_lines`,
  `header`, `lines`); each line is a closed four-field object (`kind`,
  `old_line`, `new_line`, `text`). Fixed consts: `context_lines=3`,
  `max_output_bytes=262144`, `max_lines=2000`, `timeout_ms=5000`, and the
  production `DIFF_SEMANTICS_NOTE` string. Commit/blob OIDs are strict
  lowercase full 40/64-hex (trailing LF/uppercase/partial rejected) and
  independently checked against raw `ls-tree`/`cat-file blob`.
- **Request, pins, pair and methods**: existing `ApiQuery<V1FileDiff>` and
  `validate_file_diff_query_parameters` strict three-parameter whitelist
  (`old_snapshot_id`, `new_snapshot_id`, `path`) with one form decode;
  unknown/budget/root/commit/revision keys (including encoded names),
  duplicate known keys, malformed percent escapes and invalid UTF-8 are 400
  before pair availability; pair unconfigured is 409
  `file_diff_unavailable` before handler missing-value checks; missing/empty/
  whitespace-only (Rust `trim().is_empty()`) pins are 400; non-blank raw pins
  are byte-literal WITHOUT trimming and swapped/unknown/same-end-duplicate/
  padded pins are 409 `snapshot_mismatch`; a configured B/B pair accepts B/B
  as a normal 200 same-snapshot diff. `path` missing/empty is 400 before pin
  comparison; non-empty path normalization is 400 inside the library after
  handler pin compare/serving snapshot/authorized root and before manifest
  recorded-commit provenance/identity checks and Git access (actual order
  documented and tested). Route is GET-only with axum default GET-fallback
  HEAD (same status/Content-Type/Content-Length; real empty body) and other
  methods 405.
- **Local semantics vs oracle**: schema +
  `check_file_diff_data_semantics` enforce the independent `@@
  -start[,count] +start[,count] @@ [opaque suffix]` header parse (omitted
  count=1, zero-count/start-0 unified rules, exact numeric match), per-hunk
  sequential 1-based coordinates/header-count exhaustion, kind/coordinate
  nullability, no_newline fixed marker text/placement/exhaustion/no content
  consumption, non-empty ordered non-overlapping complete hunks each with at
  least one deletion/addition (context-only rejected by schema contains and
  helper), `line_count == sum(hunk.lines) <= 2000` (smaller legal due to
  whole-hunk truncation), `output_bytes` 0..262144 and zero-byte/non-empty-hunk
  exclusion, a necessary returned-hunk raw stdout lower bound
  `sum(UTF8(header)+1 + per regular line UTF8(text)+2 / per no_newline
  UTF8(text)+3)` and for `line_limit_reached` an additional
  `2*(2001-returned_line_count)` dropped complete-hunk records (zero returned
  => at least 4002 bytes), output cap rules (`output_byte_limit_reached`
  without timeout => `output_bytes == 262144`; output+timeout => 0 or
  262144, zero cannot contain hunks/line_limit_reached; timeout-only zero
  bytes => no hunks/line_count and no line_limit_reached;
  `line_limit_reached` requires positive bytes; natural EOF exactly at cap
  does not require output reason), same_commit => same_blob and
  same_snapshot_pin => same_commit (different commits with same blob remain
  legal), cross-hunk no_newline EOF-side tracking (no later hunk may consume a
  side already marked EOF; a later zero-count hunk on a marked side must
  anchor start exactly at the recorded actual EOF line, not a farther
  impossible anchor; other-side content/zero-range remains allowed), equal half-open
  offsets `start-(count>0?1:0)` for first hunk and equal old/new unchanged gap
  lengths between ordered non-overlapping hunks, no NUL in line text (schema
  pattern and helper), 4 MiB input line bound (starts/line numbers/zero-count
  boundaries/nonzero last lines <=4194304; schema maxima and helper),
  `same_blob iff old_blob == new_blob`, same_blob empty/zero/truncated-false and only
  shallow_repository reason (so shallow same_blob is complete=false,
  truncated=false, shallow=true, reasons=["shallow_repository"]), differing
  blobs empty hunks requiring a cap reason, complete/truncated/shallow
  coupling with fixed unique reason order `[output_byte_limit_reached,
  line_limit_reached, timeout_reached, shallow_repository]`, and fixed
  diff_note. Query-aware context checks raw non-blank pins byte-literally and
  binds optional old/new pin, path, commit/blob, same_blob, hunks,
  output_bytes, line_count, flags and reasons oracle expectations. Local
  checks do NOT authenticate real repository identity/manifests/root,
  recorded commits, tree modes/blob OIDs, blob UTF-8/NUL/4 MiB limits, raw
  `git diff --no-ext-diff --no-textconv --no-color --no-renames
  --src-prefix=a/ --dst-prefix=b/ -U3 --diff-algorithm=myers OLD NEW --
  literal-path` stdout exact bytes/text/coordinates/attribution or non-cap
  output_bytes: `FileDiffContractHttpSchemaTest` uses independent raw Git
  diff + `ls-tree`/`cat-file blob` parsing oracle on real HTTP fixtures
  (Git A/B/C, same blob across commits, B/B pair, CURRENT move/live dirty,
  real line/output caps, shallow same/differing blobs, special literal paths,
  typed errors and provenance/config/missing/4 MiB negatives, body
  schema/helper mutations and oracle-only replacement controls, 64-hex/4096
  path/omitted-count/zero-count positives and OpenAPI path 23 metadata).
  `timeout_reached` real HTTP triggering is not fabricated; only documented
  local rules are tested synthetically. SHA-256 64-hex shape is tested
  locally; real HTTP fixtures use SHA-1 (platform capability not claimed for
  a real SHA-256 HTTP repository). OpenAPI path-set expectation was 23 at #223 (now 26 after #226, #228 and #229).

## Fixed-snapshot first-parent single-directory history contract (#226)

`directory-history-response.schema.json` documents the already-existing
`GET /api/v1/directory/history` 200 response (#92/#93 single-directory
first-parent history, distinct from the loopback-opt-in
`GET /api/v1/directory/history/pages` paged contract). This is a
documentation-only formalization: OpenAPI path set 23 -> 24 adds only this
existing route, and no production Rust/CLI/MCP/Web, other route, index
format, authorized root, Git access strategy, pagination token or rename
following behavior is changed. Authoritative request/response behavior is in
`docs/api-v1.md` §4.6.

- **Closed response model**: exactly sixteen top-level fields
  (`snapshot_id`, `recorded_commit`, `path`, `max_commits_scanned`,
  `max_output_bytes`, `entries`, `commits_scanned`, `output_bytes`,
  `has_next`, `range_exhausted`, `complete`, `truncated`, `shallow`,
  `renames_followed`, `rename_boundary_note`, `incomplete_reasons`) and
  closed seven-field entries reusing `FileHistoryEntry` metadata (`commit`,
  `parents`, `author_name`, `author_email`, `author_time`, `committer_time`,
  `subject`), with no `limit`, `page_size`, `work`, `file_id`,
  `next_page_token`, cursor, diff or source content. `recorded_commit`,
  entry `commit` and each parent OID are strict lowercase full 40- or 64-hex
  Git OIDs (trailing LF/uppercase/partial rejected; real SHA-256 shape
  accepted) using one uniform digest length across `recorded_commit`, all
  entry commits and all parent OIDs (schema allOf + helper reject mixed
  40/64 lengths). `snapshot_id` schema pattern requires at least one character
  outside the Rust/Unicode White_Space set (same local emptiness rule as
  `str::trim().is_empty()`; non-blank raw pins are not trimmed and no extra
  CR/LF restriction is added). `parents` preserves every raw commit parent in header order
  (root empty, merge multiple). `author_time`/`committer_time` are signed i64
  Unix seconds with full i64 bounds (negative/zero/limits legal, not assumed
  monotonic). `author_name`/`author_email`/`subject` are opaque production
  lossy-decoded strings with no invented non-empty/date/path/length rules.
  `path` echoes the validated normalized literal non-root repo-relative
  directory path; `renames_followed` is const false and
  `rename_boundary_note` is the fixed production `DIRECTORY_RENAME_BOUNDARY_NOTE`.
- **Request, pin, root and method**: existing `ApiQuery<V1DirectoryHistory>`,
  `validate_directory_history_query_parameters` and
  `v1_directory_history_in` strict four-parameter whitelist
  (`snapshot_id`, `path`, `max_commits_scanned`, `max_output_bytes`), keys and
  values validated once as percent-encoded UTF-8 without writeback/second
  decode; unknown/encoded/duplicate keys, malformed percent escapes/invalid
  UTF-8 are 400 before admission/Git. Missing/empty/whitespace-only raw pin
  (Rust `str::trim().is_empty()`) is 400; any non-blank raw pin is compared
  byte-literally WITHOUT trimming, so wrong/old/padded pins (space/tab/NBSP)
  are 409 `snapshot_mismatch` before authorized root/path/budget/Git work.
  `path` missing is 400 before budget parsing; normalized path validation is
  400 after provenance/root resolution and before Git; missing/non-tree
  directory (regular file/symlink/gitlink) at recorded commit is 404
  `not_found`. Budgets are strict ASCII decimal, leading zeros parse
  numerically and echo as numbers, never clamped: `max_commits_scanned`
  1..=4096 default 256 and `max_output_bytes` 1..=1048576 default 262144.
  Loaded immutable manifest `source_revision` must be clean single-repo Git
  commit; explicit `--root`/ServerOptions.root wins, else manifest root
  fallback; absent/non-Git root is 409 `history_repository_unavailable`;
  dirty/unknown/legacy/non-Git/invalid recorded commit is 409
  `snapshot_revision_unavailable`; partial/promisor repository is 409
  `history_repository_unsupported`; missing recorded/ancestor commit or
  tree/direct tree object is 409 `history_object_missing`; Git <2.45 is 500
  `history_git_unsupported`; internal Git/parse failures are sanitized 500
  `internal` without SQL/local paths. Git subprocesses use fixed read-only
  plumbing with `GIT_NO_LAZY_FETCH=1`, literal pathspecs and no
  fetch/checkout/write-object/live-HEAD access. Route is GET-only with
  explicit HEAD 405 + `Allow: GET` + empty body and zero
  extraction/query/admission/Git side effects; other methods 405.
- **Local semantics vs oracle**: schema + independent
  `check_directory_history_data_semantics` enforce closed shapes, bounds,
  OID patterns, uniform OID digest length (pure 40-hex SHA-1 or pure 64-hex
  SHA-256 across `recorded_commit`, every entry commit and every parent OID;
  mixed lengths rejected locally), non-whitespace-only `snapshot_id`
  (schema pattern matches the Rust/Unicode White_Space set, helper reuses
  `file_history_rust_trim`; non-blank raw pins are never trimmed and no extra
  CR/LF restriction exists), normalized path echo (including 4096 UTF-8 byte
  limit and control/backslash/component rules), opaque text, i64 times, 1 <=
  commits_scanned <= max_commits_scanned, entries length <= commits_scanned,
  unique entry commit OID identities, 0 <= output_bytes <= max_output_bytes
  with output_bytes exactly equal to the sum of Rust
  `serde_json::to_vec(&FileHistoryEntry)` compact UTF-8 JSON lengths in
  declaration field order (empty entries => 0; rejected output-cap entry not
  counted), fixed note/flags, unique reasons in fixed production push order
  `[commit_scan_limit_reached, output_byte_limit_reached, shallow_repository]`,
  `complete == (range_exhausted && reasons empty) == reasons empty`,
  `truncated == (scan or output reason)`, `shallow == shallow_repository`,
  `range_exhausted == (not has_next and not scan reason)`, `has_next =>
  output reason, range_exhausted=false, commits_scanned <
  max_commits_scanned`, `scan reason => commits_scanned ==
  max_commits_scanned, has_next=false, range_exhausted=false`, `output
  reason => entries length < commits_scanned`, and complete => non-empty
  entries with truncated/shallow/has_next false and range_exhausted true.
  Further locally provable identity rules from the first scan commit:
  `recorded_commit` may appear in entries only as `entries[0]` (swapping it
  later is locally impossible, not merely oracle-only), and when
  `len(entries) == commits_scanned` every scanned commit was returned so
  `entries[0].commit == recorded_commit` (changing recorded to another
  uniform OID with entries == scanned is locally impossible). Conversely a
  recorded commit whose same-path tree is unchanged may legitimately be
  absent from complete entries (gap `entries < commits_scanned`, e.g. real D
  touching only an unrelated file: complete=true, commits_scanned=4,
  entries=[C,B,A]); complete results must NOT force recorded_commit presence,
  and local checks do NOT force full ancestor/parent graph closure because
  Git grafts can alter traversal. Legal edge shapes are positive controls:
  scan cap exactly S complete vs S-1 scan partial (including empty entries
  for a sparse window), output cap exact fit complete vs one less rejecting
  the last changed entry, output cap on the last window commit giving
  has_next=false (range_exhausted=true when ancestry is complete, or
  scan+output reasons with range_exhausted=false when ancestry was cut),
  1-byte cap empty partial, shallow-only (truncated=false/complete=false),
  combined scan/output/shallow reasons in fixed order, opaque/i64/uniform
  64-hex/path-4096, real D gap, nonblank whitespace-wrapped/nonblank-newline
  snapshot id and query-aware raw pin contexts. No unobservable raw Git
  stdout exact equality is imposed. Local checks do NOT authenticate real
  first-parent ancestry/order beyond the recorded-first rules, side-branch
  exclusion, merge handling relative to first parent, actual tree changes,
  create/delete/recreate/rename boundaries, recorded provenance/root, parent
  graph closure or exact entry metadata attribution/OIDs:
  `DirectoryHistoryContractHttpSchemaTest` uses independent raw Git
  `rev-list --first-parent --max-count` + `ls-tree -z` tree OID comparison +
  raw `cat-file commit` parser oracle on real HTTP fixtures. Those cover
  clean Git A/B/C/D generations, first-parent merge with non-first-parent
  side commit excluded, tree changes on merge only when relative to first
  parent, creation/deletion/recreation/rename boundary, unchanged ancestors
  counted without entries, raw literal Chinese/space/`%2B`/`+`/NFC/NFD/
  wildcard/adjacent path single-decode controls, pinned A/B response
  unchanged while CURRENT moves and live worktree is dirty, real
  scan/output/shallow/combined caps, real shallow boundary not fabricated as
  root creation, not-tree regular file/symlink/gitlink 404s,
  dirty/unknown/legacy/invalid commit/root fallback/wrong root/no manifest
  root/partial/promisor errors, missing recorded/ancestor commit and target
  tree objects with sibling positive control, raw opaque/i64 metadata and
  SHA-256 fixture (explicit test-only manifest normalization because raw
  SHA-256 capture can misreport dirty; SHA-256 capture end-to-end is NOT
  claimed here), payload schema+helper double-negative / coordinated
  mutation / oracle-only replacement controls (including unchanged-recorded
  gap replacements), newly added no-oracle negatives for recorded-not-first,
  all-scanned-recorded-mismatch, whitespace-only snapshot_id, mixed 40/64
  OID lengths, and OpenAPI path 24 metadata. Strict query and HEAD requests
  are traced with `GIT_TRACE` to prove zero Git commands and unchanged
  CURRENT/main SQLite/repository/branch-ref fingerprints; accepted requests
  spawn only allowlisted read-only plumbing commands. Unreproducible 500
  states are not fabricated.

## Fixed-snapshot literal symbol-name prefix Top-K contract (#228)

`symbol-name-prefix-response.schema.json` documents the already-existing
`GET /api/v1/symbols/name-prefix` 200 response (#102/#103; #157 MCP and #225
opt-in retained are separate and unchanged by this formalization). This is a
documentation-only change: OpenAPI path set 24 -> 25 adds only this existing
route, and no production Rust/CLI/MCP/Web, index format, retained constructor,
default HTTP semantics or endpoint field is changed. Authoritative behavior is
in `docs/api-v1.md` §8.4.

- **Closed response model**: exactly five top-level fields (`snapshot_id`,
  `prefix`, `limit`, `entries`, `truncated`) and closed six-field entries
  (`symbol_id`, `name`, `scheme`, `kind`, `lang`, `container`). `snapshot_id`
  is a non-empty loaded safe generation component mirroring
  `segments::is_safe_component` (not `.`/`..`, no slash/backslash/colon/NUL);
  the schema encodes this minimal safe-component pattern without OS-specific
  restrictions or trimming, so legal loaded LF/CR/whitespace generation ids
  remain allowed (the handler only rejects empty with Rust `is_empty`) and
  non-empty raw pins are compared byte-literally without trimming; request
  parsing/wrong-pin 409 are unchanged. `prefix` is a non-empty UTF-8 literal
  with no NUL and at most 4096 UTF-8 bytes (schema maxLength is only a
  code-point bound; the helper checks bytes); no trim/case folding/Unicode
  normalization/wildcards; `%`/`_`/`*`/`+`/`%2B`/spaces/NBSP/NFC/NFD/CJK are
  ordinary literal bytes. `limit` is integer 1..=100 default 20; strict ASCII
  decimal leading zeros parse numerically, no clamp. `symbol_id` is SQLite
  i64 scoped to the loaded snapshot (not forced positive and not a
  cross-snapshot identity); `name`/`scheme`/`kind`/`lang` are opaque strings
  (`lang` may be empty for external identities); `container` is string or
  null (SQL NULL => null, empty string legal). All opaque strings and
  `snapshot_id` must be UTF-8 encodable: the semantic helper rejects lone
  surrogate code points (U+D800..U+DFFF) that Rust `String`/SQLite UTF-8
  cannot represent while retaining legal Unicode/control/NUL/empty metadata
  (JSON Schema cannot express this transport constraint; helper-only). No
  location/path/total/cursor/next_cursor/work/filter field exists;
  orphan/external identities without `symbol_locations` rows remain
  eligible; same-name different identities are preserved and never merged.
- **Request, pin, limit and methods**: existing `ApiQuery<V1SymbolsNamePrefix>`,
  `validate_symbols_name_prefix_query_parameters`, `parse_symbol_name_prefix_limit`,
  `v1_symbols_name_prefix_in` strict three-parameter whitelist
  (`snapshot_id`, `prefix`, `limit`), keys/values percent-decoded and UTF-8
  validated once without writeback/second decode; unknown/encoded/duplicate
  decoded keys and malformed percent/UTF-8 are 400 at extraction before pin
  comparison. Missing/empty snapshot_id is 400; any non-empty raw pin
  (including whitespace-only/wrapped/old/wrong) is 409 `snapshot_mismatch`
  before prefix/limit validation, with no trim/CURRENT fallback; legitimate
  loaded LF/CR/whitespace generation ids work when once-encoded. Missing or
  empty prefix, NUL or >4096 UTF-8 bytes are 400; limit empty/0/101/over-max/
  signed/fractional/negative/non-digit/overflow values are 400, never clamped.
  Route is GET-only with explicit HEAD 405 + `Allow: GET` + empty body and
  zero query extraction/DB work; other methods 405; following GET unchanged.
- **Local semantics vs oracle**: schema + independent
  `check_symbol_name_prefix_data_semantics` enforce closed shapes/types,
  i64 bounds, safe-generation-component plus UTF-8 encodability for
  `snapshot_id` and UTF-8 encodability for opaque metadata strings, prefix
  non-empty/NUL-free/UTF-8 byte <=4096, limit 1..=100,
  entries maxItems 100, unique symbol_id identities within the page, strict
  `(name UTF-8 bytes, symbol_id)` ascending order, every name byte-literally
  starts with echoed prefix, `len(entries)<=limit`, `truncated=true =>
  len(entries)==limit` (non-empty), `len(entries)<limit => truncated=false`,
  while exact `len(entries)==limit` accepts either truncated=false (exact K
  with no K+1) or truncated=true (real K+1); request/echo context for
  non-empty byte-literal raw snapshot_id, requested prefix and effective
  limit, plus optional expected_entries/expected_truncated oracle context.
  Local checks do NOT authenticate SQLite row provenance/availability or
  K+1 truth when len==limit: `SymbolNamePrefixContractHttpSchemaTest` uses an
  independent SQLite `symbols` identity-row oracle (Python UTF-8 byte prefix
  filter, independent name-bytes then symbol_id sort, K+1 lookahead) and raw
  Git blob C function-name extraction on real clean A/B/C fixtures (A 100 real
  functions in two name buckets 60/40; B adds `rp_bucket_a_999` giving 101 and
  K=100 cross-bucket truncation omitting `rp_bucket_b_039`; C removes
  `rp_bucket_a_000` and adds `rp_bucket_c_000`; real IDs/fields match raw Git
  names). Synthetic injected SQLite metadata rows (25 same-name `dup`
  identities with varying scheme/kind/lang/container including NULL; 7/8
  K/K+1; literal `%`/`_`/`*`/`+`/`%2B`; NFC/NFD/CJK/case/spaces leading/
  trailing/only/NBSP; 4096-byte ASCII/CJK names; orphan ext_orphan; same bare
  id 1005000 mapping to different names across two generations) are
  explicitly distinguished from real Git source symbols. HTTP tests cover
  K1/20/99/100 exact and cross-bucket cuts, no-hit empty, pinned A/B, C
  default despite dirty worktree/CURRENT tombstone, two real pins, strict
  query/once-decode raw encoding, pin/value priority, long leading zeros,
  4096/4097 UTF-8 byte and NUL prefix boundaries, HEAD/POST and legacy
  `/api/v1/symbols`/capabilities regression, payload schema/helper double
  negatives, schema-valid helper negatives (byte limit, wrong prefix entry,
  order, duplicate id, len/truncated, float), locally legal oracle-only
  replacements (truncated flip, metadata/id/name/prefix/snapshot/limit
  replacement), real response/mutation negatives for six non-loadable
  snapshot shapes (`x/y`, `x\y`, `x:y`, NUL, `.`, `..`) and lone-surrogate
  helper-only negatives across snapshot_id and every opaque metadata field,
  legal positive controls (exact-K false, real K+1 true, i64 bounds including
  signed i64 MIN/-2/MAX same-name rows, U+10FFFF and `q+U+10FFFF` carry,
  U+D7FF->U+E000 surrogate-gap neighbors, legal NUL suffix name,
  opaque/empty/null/control metadata, whitespace/LF/CR non-empty snapshot
  ids). The real LF generation-id fixture (Linux/macOS non-NTFS; skipped on
  Windows filesystem) renames copied generation directory/manifest/SQLite
  meta identity consistently to `old+"\nretained"` without touching CURRENT
  and verifies once-encoded `%0A` pin 200, padded/pure-whitespace non-empty
  pin 409, empty pin 400, literal double-encoded `%0A` 409 and HEAD 405.
  Storage failures map to sanitized generic 500 internal; unreproducible 500
  states are not fabricated (existing Rust mapping tests cited). OpenAPI
  path-set expectation is 25.


## Fixed-snapshot exact file basename Top-K contract (#229)

`file-basename-response.schema.json` documents the already-existing
`GET /api/v1/files/basename` 200 response (#87; the opt-in retained #222
adapter and #205 `/api/v1/files` / #90 basename-prefix / #74 prefix routes are
separate and unchanged by this formalization). This is a documentation-only
change: OpenAPI path set 25 -> 26 adds only this existing route, and no
production Rust/CLI/MCP/Web, index format, retained constructor, default HTTP
semantics or endpoint field is changed. Authoritative behavior is in
`docs/api-v1.md` §8.2.

- **Closed response model**: exactly five top-level fields (`snapshot_id`,
  `basename`, `limit`, `files`, `truncated`) and closed four-field file rows
  (`path`, `lang`, `size`, `mtime`). `snapshot_id` is a non-empty loaded safe
  generation component mirroring `segments::is_safe_component` (not `.`/`..`,
  no slash/backslash/colon/NUL); legal loaded LF/CR/whitespace generation ids
  remain allowed without trim and request parsing/wrong-pin 409 are unchanged.
  `basename` is a non-empty literal UTF-8 final path segment with no NUL,
  slash or backslash and at most 4096 UTF-8 bytes (schema maxLength is only a
  code-point bound; the helper checks bytes); no trim/case folding/Unicode
  normalization/wildcard semantics; `%`/`_`/`*`/`+`/`%2B`/spaces/NFC/NFD/CJK
  are ordinary bytes (once form decode maps raw `+` to space and `%2525` to
  literal `%25`). `limit` is integer 1..=100 default 20; strict ASCII decimal
  leading zeros (including long zero-padded strings) parse numerically, no
  clamp. `path`/`lang` are opaque UTF-8-encodable strings (SQLite TEXT NOT
  NULL; no invented length/CR/LF/NUL restriction or builder-only enum; lone
  surrogate code points are rejected helper-only because Rust String/SQLite
  UTF-8 cannot represent them). `size` is `BasenameEntry.size: u64` from
  `FileMeta.size` after `Store::all_files` reads SQLite INTEGER i64 and casts
  it to u64, so the schema/helper permit the full u64 range `0..=2^64-1`
  (matching tree-response file size, distinct from the signed i64 FileSearchRow
  size of `/api/v1/files`); `mtime` is captured SQLite files.mtime read as
  signed i64 full range (Unix milliseconds, not Git commit time or current
  stat). No file_id/total/cursor/next_cursor/complete/work/filter field exists.
- **Request, pin, limit and methods**: existing `ApiQuery<V1FilesBasename>`,
  `validate_files_basename_query_parameters`, `parse_basename_limit` and
  `v1_files_basename_in` strict whitelist (`snapshot_id`, `basename`, `limit`;
  #300 adds optional `mount`, see next section), keys/values percent-decoded and UTF-8 validated once
  without writeback/second decode; unknown/encoded/duplicate decoded keys and
  malformed percent/UTF-8 are 400 at extraction before pin comparison.
  Missing/empty snapshot_id is 400; any non-empty raw pin (including
  whitespace-only/wrapped/old/wrong) is 409 `snapshot_mismatch` before
  limit/basename validation, with no trim/CURRENT fallback; legitimate loaded
  LF/CR/whitespace generation ids work when once-encoded. Missing/empty/
  separator/NUL/oversized basename is 400; limit empty/0/101/over-max/signed/
  fractional/negative/non-digit/overflow values are 400, never clamped. Route
  is GET-only with explicit HEAD 405 + `Allow: GET` + empty body and zero query
  extraction/DB work; other methods 405; following GET unchanged.
- **Local semantics vs oracle**: schema + independent
  `check_file_basename_data_semantics` enforce closed shapes/types,
  safe-generation-component plus UTF-8 encodability for `snapshot_id` and
  opaque metadata strings, basename non-empty/NUL-slash-backslash-free/UTF-8
  byte <=4096, limit 1..=100, files maxItems 100, no uniqueItems/duplicate-path
  rejection, nondecreasing full-path UTF-8 byte ascending order (equal-path
  rows in internal id order not exposed; duplicate path rows and identical
  four-field JSON rows are legal because SQLite files.path is not UNIQUE while
  path_key/doc_id are unique and Store::all_files does not deduplicate),
  every path final segment byte-literally equal to echoed basename, u64 size /
  signed i64 mtime bounds,
  `len(files)<=limit`, `truncated=true => len(files)==limit` (non-empty),
  `len(files)<limit => truncated=false`, while exact `len(files)==limit`
  accepts either truncated value locally because real K+1 truth is oracle-only;
  request/echo context for non-empty byte-literal raw snapshot_id/requested
  basename and effective limit, plus optional expected_files/expected_truncated
  oracle context. Local checks do NOT authenticate SQLite file-row
  provenance/availability, Git blob sizes, captured metadata or K+1 truth:
  `FileBasenameContractHttpSchemaTest` uses an independent raw SQLite files-row
  oracle (Python UTF-8 byte final-segment filter, independent
  (path-bytes, internal-id) sort and K+1 lookahead) and raw Git
  `ls-tree -r -l -z`/original blob checks on
  real clean A/B/C fixtures (100/101 `rp_dup.c` rows across distinct dirs,
  add/remove/rename/content-size changes and captured mtimes, case/NFC/NFD/
  space/plus/percent/underscore/CJK/emoji/root files, adjacent non-exact paths,
  dirty worktree/CURRENT isolation). Explicitly synthetic injected SQLite
  files metadata rows (not passed off as real Git source files) cover u64 max
  / i64 min-max (`-1 -> u64::MAX`, `i64::MIN -> 2^63`), opaque NUL/CRLF path
  and lang, 4096-byte ASCII/multibyte basenames, literal `*` and trailing-LF
  basenames. HTTP tests cover K1/20/99/100 exact and K+1 cuts, no-hit,
  captured metadata and Git blob sizes, raw once decode (`+` space, `%2B`
  literal plus, `%25`, `%2525`), strict query/pin priority, 5000 leading zeros,
  4096/4097 UTF-8 byte boundaries, HEAD/POST, legacy files/prefix/
  basename-prefix and capabilities regression, payload schema/helper double
  negatives, schema-valid helper negatives (byte limit, wrong path suffix,
  descending order, len/truncated, float, lone surrogates), locally legal
  oracle-only replacements (path/size/mtime/echo/snapshot/limit/truncated
  flip), legal positive controls (exact-K false, real K+1 true, u64/i64 bounds,
  opaque empty/control/NUL metadata, whitespace/LF/CR safe snapshot ids,
  same-path distinct metadata rows and three identical four-field JSON rows
  with dot/slash neighbors and K1/2/3/4/5/100 K+1 boundaries). The
  real LF generation-id fixture (Linux/macOS non-NTFS; skipped on Windows
  filesystem) renames copied generation directory/manifest/SQLite meta
  identity consistently to `old+"\nretained"` without touching CURRENT and
  verifies once-encoded `%0A` pin 200, padded/pure-whitespace non-empty pin
  409, empty pin 400, literal double-encoded `%0A` 409 and HEAD 405. Route
  library validation errors map to typed 400 bad_request; generic
  worker/internal failures map to the sanitized closed 500 internal envelope
  (unreproducible 500 states are not fabricated). OpenAPI path-set expectation
  is 26.

## Explicit-mount exact file basename Top-K HTTP contract (#300)

`file-basename-mount-response.schema.json` documents the opt-in success
response when the explicit optional `mount` query parameter is present on the
existing `GET /api/v1/files/basename` route. Absent `mount` keeps the original
closed five-field `file-basename-response.schema.json` response, request
defaults, ordering, errors and work byte-for-byte unchanged. The route remains
a thin read-only adapter: with explicit `mount` the shared
`v1_files_basename_in` core directly calls #278
`Searcher::file_basename_top_k_in_mount(snapshot_id, mount, basename,
Some(limit))` (no global Top-K post-filtering, HTTP recomputation, re-sorting,
full bucket scan, source/Git/worktree read, disk-format change or index rebuild).

- **Request/validation**: the strict once-decoded query whitelist now accepts
  `snapshot_id`, `basename`, `limit` and optional `mount`; unknown keys,
  duplicate decoded keys (including percent-encoded variants), malformed
  percent/UTF-8 and empty/overlong/invalid selectors are typed 400
  `bad_request`; raw query structure errors remain before pin checks. `mount`
  is decoded exactly once as form/percent (`+`→space, `%2B`→literal `+`,
  `%25`→literal `%`, Unicode escapes once; no second decode), must be a literal
  non-empty normalized workspace-relative mount identity from the fixed
  snapshot's `workspace_repositories` catalog, and is never trimmed,
  Unicode-normalized, case-folded or treated as project name/glob/regex/
  subdirectory; legal spaces, Unicode, NFC/NFD spellings, `+` and literal `%`
  are preserved. Existing required exact `snapshot_id` semantics are unchanged:
  missing/empty pin is 400; any non-empty wrong/padded/`CURRENT`/old-generation
  pin is 409 `snapshot_mismatch` before selector semantics and before
  limit/basename validation (including wrong pin with empty/invalid/unknown
  mount or bad limit/basename). On the explicit-mount path #278 validation
  order is preserved: pin → selector/catalog/selection → limit → basename, so
  unknown/invalid selector errors win over invalid limit/basename.
- **Typed errors**: fixed safe #273 codes/messages without selector, host path
  or manifest-metadata echo: 400 `bad_request` (`mount selector must be a
  non-empty normalized workspace-relative mount identity` for empty/invalid
  mount); 404 `not_found` for unknown mount or mount outside captured
  `selected_mounts`; 409 `mount_search_catalog_unavailable` for snapshots
  without an explicit workspace mount catalog (legacy/single-repo/unknown);
  409 `mount_search_catalog_unsupported` for malformed/unsupported catalog/
  selection metadata; 409 `snapshot_mismatch`; 500 sanitized `internal` for
  missing indexed metadata or generic worker failures; no silent unscoped
  fallback or automatic generation selection. Default and opt-in retained
  fixed-generation adapters share `V1FilesBasename`,
  `validate_files_basename_query_parameters`, `v1_files_basename_in` and the
  same reader/lease/admission/error/status behavior; no new capability feature
  or limit keys are added (`file_basename_top_k=true`, default 37 endpoints /
  35 features / 76 limits unchanged; old servers that do not accept `mount`
  remain honest via their existing strict whitelist/capability contract).
- **Closed response (explicit mount only)**: seven top-level fields
  `snapshot_id`, `mount`, `basename`, `limit`, `files`, `truncated`, `work`;
  `mount` is the canonical exact literal echo; `files` rows remain the closed
  four-field `{path, lang, size, mtime}` subset with identical path order and
  final-segment literal basename equality; `truncated` is the single scoped
  K+1 lookahead; `work` is the closed eight-field direct pass-through of #278
  `BasenameMountTopKWork`: `algorithm="sorted_basename_mount_bucket_lookup"`,
  positive real `selector_validation_probes` (binary-search identity
  comparisons over sorted catalog mounts plus selected_mounts when captured),
  `mount_scope_lookups=1`, `bucket_lookups=1`, `ownership_checks=0`,
  `candidate_entries_accessed` (scoped candidate rows including single K+1
  lookahead: `<= limit+1`, exactly `limit+1` iff `truncated=true`, otherwise
  `entries_returned`), `path_comparisons=0`, and `entries_returned=len(files)`.
  No `file_id`, totals, cursor/next_cursor or `complete` is exposed.
- **Schema/helper/tests**: OpenAPI 200 response is `oneOf` the unchanged
  five-field `file-basename-response.schema.json` and the new seven-field
  `file-basename-mount-response.schema.json`; the mount path parameter is
  optional (`type: string`, `minLength: 1`), and typed 404/409 responses
  document `not_found`, `snapshot_mismatch`,
  `mount_search_catalog_unavailable` and `mount_search_catalog_unsupported`.
  `check_file_basename_mount_data_semantics` independently validates closed
  shapes, mount path/UTF-8 byte rules, literal echo/context, base file-row
  invariants, work counters/relations, `candidate_entries_accessed` exact
  K+1/len relation, independent binary-search selector probe oracle and
  longest-segment-boundary file ownership when catalog/selection lists are
  supplied; SQLite row provenance and raw Git tree/blob path/size checks remain
  oracle-only (`FileBasenameMountHttpSchemaTest` explicitly separates real
  Git/.repo A/B multi-mount fixtures from synthetic injected metadata scale).
  `FileBasenameMountSchemaContractTest` covers schema/helper/OpenAPI positives
  and negatives without a binary. Rust `crates/xref-server/tests/
  file_basename_mount.rs` covers real Git A/B multi-mount default and retained
  actual TCP HTTP parity/errors and synthetic 10k/100k high-duplicate bounded
  evaluator work (`candidate_entries_accessed=2/21/101` for K=1/20/100,
  `mount_scope_lookups=1`, `bucket_lookups=1`, `ownership_checks=0`,
  `path_comparisons=0`, real selector probes, global K filled by other mount).
  No Android17 performance result is claimed; real Android17 #280 remains
  blocked. The #302 Web exact-filename mount selector is only a thin consumer
  that validates this same closed seven-field/work/ownership/probe contract
  before rendering; it adds no HTTP schema or capability key.
- **MCP thin adapter parity (#303)**: the existing read-only MCP tool
  `openxref_files_basename` (#253; still 27 tools total, no new capability key,
  production HTTP/library/index/CLI/Web/context change, or historical 22–27
  tool profile change) accepts an optional literal string `mount` argument.
  Its closed discovery schema adds only `mount: {"type": "string"}` (no
  minLength/maxLength): present null/boolean/number/array/object, unknown
  fields and other structural errors are local typed 400 `bad_request` with
  zero backend GET; any string including empty/NUL/Unicode/space/`+`/`%`/
  overlong is forwarded byte-literally once after `snapshot_id`, `basename`
  and optional `limit`, with no trim/casefold/NFC normalization, while #300
  backend pin/catalog/selector/selection/limit/basename semantics and typed
  errors remain authoritative. Absent `mount` keeps the original five-field
  response validator/behavior byte-for-byte unchanged. Explicit `mount`
  validates the closed seven-field response (`snapshot_id/mount/basename/
  limit/files/truncated/work`) fail-closed for safe snapshot echo, canonical
  literal mount echo, basename/limit echo, closed `path/lang/size/mtime` rows
  (duplicate equal rows preserved), nondecreasing full-path UTF-8 bytes,
  literal final-segment basename, segment-boundary `mount + "/"` prefix scope
  (or `path == mount`), truncated/K coupling, and closed eight-field work
  constants/count relations (`sorted_basename_mount_bucket_lookup`,
  positive exact `selector_validation_probes`, lookups 1/1, ownership/path
  checks 0/0, candidate access `truncated ? limit+1 : entries_returned` and
  `<= limit+1`, `entries_returned == len(files)`), with no `file_id/total/
  cursor/complete`. Because the thin adapter has no catalog it proves only
  these local invariants and never claims longest-prefix ownership or exact
  probe counts beyond real fixed Git/catalog fixture oracles; work counters
  are direct backend pass-through, never recomputed or fabricated. A 200
  wrong `snapshot_id` maps to typed 409 `snapshot_mismatch` + re-pin hint;
  malformed/inexact scoped payloads and an old-server unscoped five-field 200
  for an explicit mount request fail closed as typed `internal`; old-server
  typed 400 and other backend 400/404/409/500/503 errors pass through with
  `_meta.http_status`/retryability and no host path/root mapping/Git stderr/
  private env leak. The Rust MCP validator and Python
  `check_file_basename_data_semantics` /
  `check_file_basename_mount_data_semantics` share
  `tools/fixtures/files-basename-mount-validator-parity.json` (15 positive /
  61 negative scoped+unscoped cases) with parity assertions on both sides;
  real fixed A/B multi-mount Git/catalog TCP/stdio tests in
  `crates/xref-cli/tests/mcp_files_basename_mount_serve.rs` use an
  independent raw `git ls-tree -r --long --full-tree` path/size oracle and
  separate controlled mock-backend cases. The locked official MCP SDK 1.27.0
  verifier still exposes 27 tools and now reports 116 checks (including
  `files_basename_mount`,
  `files_basename_mount_local_validation_and_typed_errors`,
  `context_relationship_neighborhood_siblings_and_work`,
  `context_relationship_neighborhood_zero_source_work`,
  `context_relationship_neighborhood_local_structural_400` and
  `context_relationship_neighborhood_wrong_pin_409`); the real-project
  report verifier keeps all historical 22–27 tool profiles intact. No
  Android17 performance claim is made (#280 remains blocked).

## Default fixed-snapshot selected symbol details contract (#286)

`symbol-details-response.schema.json` documents the default read-only
`GET /api/v1/symbols/details` 200 response, a thin HTTP wrapper over #284
`Searcher::symbol_details` preserving all public `SymbolDetails` fields:
fixed metadata (`snapshot_id`, `symbol_id`, `scheme`, `key`, nullable
`raw_symbol`, `lang`, `name`, `kind`, nullable `container`/`signature`/
`params`/`scope`, `origin`, `confidence`, `is_local`, `internal_linkage`),
bounded raw `locations` in strictly ascending `location_id` order (each with
`location_id`, `file_id`, safe repo-relative `path`, raw non-empty `role`,
raw location `origin`/`confidence`, 0-based UTF-8 half-open `start_byte`/
`end_byte`, and raw stored 1-based line / 1-based UTF-8 byte-column
`line`/`col`/`end_line`/`end_col`, never UTF-16), `locations_status`
(`located`/`no_stored_locations`/`no_readable_location`), nullable `partial`
(reason `location_limit`/`output_byte_budget`/`source_read_budget`/
`invalid_location_rows` plus exact counts and `has_more_location_rows`),
`work` (`algorithm=sqlite_symbol_details_locations_index` plus honest
symbol/location/candidate/invalid/line-index/SQLite VM-step counts), exact
compact-core `output_bytes`, and effective option echoes `location_limit`
(default 20/max 100), `max_output_bytes` (262144), `max_source_read_bytes`
(default 8 MiB/max 64 MiB). `output_bytes`/`work.output_bytes` measure only
the 17-field compact UTF-8 JSON core projection in library declaration field
order and exclude status/partial/work/options/HTTP envelope bytes; the
independent `check_symbol_details_data_semantics` recomputes exact bytes,
enforces raw location order/coordinate arithmetic feasibility/status/
partial/work/limit/budget coupling, positive `sqlite_vm_steps`, the minimal
#284 line-index structural bounds (each returned location file_id needs a
built per-file scan: `line_indexes_built >= distinct returned file_ids` and
`line_index_bytes_scanned >= sum(max returned end_byte per returned file_id)`;
built is capped by returned/invalid attributable file_ids plus at most one
output-budget-stopped row), row conservation (`location_limit`/
`invalid_location_rows`/complete require `returned + invalid == accessed`;
budget stops leave exactly one unattributed row) and optional pin/request
context, and does not authenticate SQLite/Git provenance/content bytes (the
independent raw SQLite + content pack + fixed Git blob oracle in
`SymbolDetailsContractHttpSchemaTest` does that).

The route is available on the default router (no embedding opt-in), registers
only `GET` plus an explicit `HEAD` 405 `Allow: GET` empty-body handler with
zero query extraction/database work, accepts only `snapshot_id`, `symbol_id`,
`location_limit`, `max_output_bytes`, `max_source_read_bytes` with once
form/percent decoding and unknown/duplicate/malformed/missing/empty/out-of-
range values mapped to typed 400, compares non-empty raw pins byte-literally
without trimming (wrong/old/padded/whitespace/CURRENT pins 409
`snapshot_mismatch` before symbol_id/options), keeps #105 strict positive
decimal i64 `symbol_id` semantics, returns 404 `not_found` for unknown ids,
typed `500 symbol_details_output_byte_budget_too_small` when metadata cannot
fit `max_output_bytes` (never truncated), sanitized `500 internal` for
storage/internal failures without SQL/local paths/library text, and standard
`503 busy` admission semantics. Partial outputs are 200 with `partial`/`work`
and are never labeled complete definitions/declarations; no cursor/session/
auto-pagination, origin selection, name lookup, live worktree read, CURRENT/
other-generation fallback, retained/activation behavior, CLI/Web/MCP/context
or index format/schema migration is added (the later #307 HTTP context item
and #308 MCP context eighth branch are separate additive thin consumers
documented in the context section above; MCP openxref_context remains 27
tools and capabilities are not extended). Capabilities add only
`endpoints[]` `/api/v1/symbols/details` (current default 37 endpoints / 35
features / 76 limits; optional mount routes extend up to 40/38/76), with old feature/
limit/route semantics unchanged. Real Git+SCIP two-origin A/B/dirty-C/raw
oracle/TCP/HEAD/budget/invalid-row/metadata-error/schema-negative evidence
lives in `crates/xref-server/tests/symbol_details.rs`,
`crates/xref-server/src/lib.rs` mapping/admission tests,
`SymbolDetailsContractHttpSchemaTest`, `check_symbol_details_data_semantics`
and docs/api-v1.md §8.5.1.

## Opt-in fixed-snapshot single-authorized-mount file history contract (#262/#266)

`mount-history-response.schema.json` documents the independent explicit
opt-in `GET /api/v1/file/mount-history` 200 response (#262/#266). It is a
thin adapter over #261 `recent_mount_file_history_for_snapshot`, not a change
to #70 `GET /api/v1/file/history`: the OpenAPI path set now also includes this
opt-in path (40 total after #315, #283 mount-blame and #319 prefix pages), and the OpenAPI `get`/`head`
pair documents the explicit HEAD 405 + `Allow: GET` empty-body behavior. The route is registered only by
`router_with_workers_and_mount_file_history(pool, ..., authorized_mount_roots)`
or by the #266 local CLI/`serve()` explicit opt-in
`--mount-history-root MOUNT=ABSOLUTE_LOCAL_ROOT` (repeatable, first `=` split,
normalized workspace-relative mount key, platform-absolute local root,
non-empty explicit list only, loopback `--bind` required before pool/router
startup). It is absent from the default router, default CLI `serve()` without
that flag, retained HTTP, Web UI and default capabilities; #301 adds only the
explicit read-only MCP thin adapter `openxref_mount_file_history` over this same
opt-in route (default payload
remains 37/35/76 with no mount_file_history claim; `capabilities-response.schema.json`
documents optional coupled `features.mount_file_history=true` +
`/api/v1/file/mount-history` in `endpoints` only when the explicit route is
registered, 38 endpoints/36 features when only mount-history is enabled and
39/37 if #283 mount-blame is also explicitly registered; 76 limits unchanged,
never exposing configured absolute paths, authorization mappings or object
storage). CLI enablement
reuses the shared `router_with_workers_settings_with_mount_history` so existing
CLI options (single-root #70, paged histories, explicit snapshot, static/CORS,
etc.) are not lost, and reads never modify the index, repos or authorized
directories. Because the default router is unregistered without a static dir
it returns 404, while a configured static dir keeps the existing SPA
`index.html` fallback (200 HTML, never mount-history JSON); both default
configurations are tested. Query contract is the strict five-parameter
whitelist `snapshot_id/path/limit/max_commits_scanned/max_output_bytes` with
once-only form/percent decoding, unknown/duplicate/malformed 400, raw
byte-literal pin (trim only to reject all-whitespace 400), and literal
workspace-relative path (no trim/normalize/double-decode; Unicode/space/+/
literal %2B ordinary). Successful responses are closed 18 fields: fixed
snapshot_id/mount/project_name/recorded_commit/workspace_path/
repo_relative_path plus the unchanged #70 history fields/entries/partials/
reasons, with entries reusing the closed seven-field FileHistoryEntry model.
The selected mount's captured `project_name` must not have an absolute-path
shape (POSIX leading `/`, Windows drive prefix or UNC/leading `\`): #261's
shared validation rejects such a selected mount before any Git query with typed
409 mount_file_provenance_unavailable without echoing the name; ordinary
relative names, same-name mounts and neighboring normal mounts remain valid.
Responses/errors never leak local absolute roots or workspace provenance host
paths. Typed errors distinguish invalid request (400 bad_request), not found/
uncaptured (404 not_found or mount_file_uncaptured), pin/snapshot conflicts
(409 snapshot_mismatch), authorization unavailable (409
mount_file_authorization_unavailable for missing/invalid/wrong-root/duplicate/
project-key mappings), provenance unavailable (409
mount_file_provenance_unavailable for legacy/dirty/unknown/invalid workspace
provenance), object missing (409 history_object_missing), repository
unavailable/unsupported (409 history_repository_unavailable/
history_repository_unsupported), Git version/internal sanitized 500, and
defensive 409 mount_file_history_unavailable; errors never become empty 200
success. The #301 MCP sibling `openxref_mount_file_history` is a closed
pass-through 18-field/7-field-entry validator over the same route with local
typed 400 zero-GET validation, exactly one GET per valid call, shared parity
fixture `tools/fixtures/mount-file-history-validator-parity.json` (10 positive/
66 negative) consumed by Rust and Python, raw fixed Git history oracle tests and
official SDK 1.27.0 coverage; it does not alter HTTP/CLI/Web/context/index
behavior or the 26 previously existing MCP tools. `MountHistorySchemaContractTest` in `tools/test_api_v1_schema.py`
validates the closed schema/OpenAPI path/codes and default capabilities
schema, and its mount-specific `check_mount_history_data_semantics` checker
validates closed 18-field identity (`workspace_path == mount + "/" +
repo_relative_path` at exact segment boundaries), normalized literal paths,
non-empty non-control relative (non-absolute-shaped) project_name, expected
snapshot/mount/project/commit/workspace_path/repo_relative_path context, and
projects the reusable #70 fields into `check_file_history_data_semantics`
(exact entry byte sum, flags, partial reasons/order, bounds); a realistic valid
response is the positive control and identity/byte/project-name mutations are
negative controls. JSON Schema alone does not prove these cross-field
semantics. Real Git/TCP/oracle/zero-Git evidence is in
`crates/xref-server/tests/file_mount_history*.rs`,
`crates/xref-cli/tests/mount_history_serve.rs` and `docs/api-v1.md` §4.8.
Supported scope is fixed-snapshot single-authorized-mount history. Ordinary
standalone Git mounts plus the default official git-repo v2.75 split layout
(`.repo/projects` gitdirs + `.repo/project-objects` object stores + mount
`.git` symlinks) were verified by #268 in a small Linux/WSL fixture; the
portable `git init --separate-git-dir` control is covered across platforms.
Windows/macOS official Repo layouts, AOSP full trees, Soong, deployment,
`repo --worktree` mode, and Repo+shallow/promisor/missing-object combinations
are not verified or claimed; see `docs/repo-split-layout.md`.

## Explicit embedding or loopback-only CLI opt-in fixed-snapshot single-authorized-mount line-range blame contract (#283/#285)

`mount-blame-response.schema.json` documents the independent explicit opt-in
`GET /api/v1/file/mount-blame` 200 response (#283 embedding HTTP plus #285 CLI
wiring). It is a thin adapter over #281
`pinned_mount_file_blame_for_snapshot`, not a change to #78/#217
`GET /api/v1/file/blame`, #262/#266/#279 mount-history or #281 library
semantics. The route is registered only by the explicit embedder constructors
`router_with_workers_and_mount_file_blame` /
`router_with_workers_and_mount_file_history_and_blame` with their own
independent `AuthorizedMountRoot` lists or by the #285 repeated local
loopback-only CLI flag `--mount-blame-root MOUNT=ABSOLUTE_LOCAL_ROOT` (first
`=` split, verbatim platform-absolute root with legal spaces/Unicode/`=`,
normalized workspace-relative mount key, malformed/duplicate/relative
rejected before bind/index load; `ServerOptions.mount_blame_roots` is
independent from `mount_history_roots`). It is absent from the default
router, default CLI `serve()` without the flag, retained HTTP, Web UI, and
mount-history-only opt-in; #299 adds only the explicit read-only MCP thin
adapter `openxref_mount_file_blame` over this same opt-in route. Non-empty blame roots require a loopback `--bind`
(IPv4/IPv6; wildcard/non-loopback fail before bind/index load) in CLI and
programmatic `serve()`. Even when both mount routes are registered, each route
uses only its own root list and cannot borrow the other's authorization; a
shared mount must be explicitly authorized in both lists. Existing CLI
options/flags (root, diff pair, paged histories, symbol/tree opt-ins, H2C,
CORS, static) and default HTTP/1 remain preserved. Unregistered default routes
return 404 without `static_dir`, or the existing SPA `index.html` HTML
fallback with a configured `static_dir`. Capabilities
(37/35/76 default) add only `features.mount_file_blame=true` plus
`/api/v1/file/mount-blame` when this route is actually registered; the
optional feature/endpoint pair is bidirectionally coupled by schema/validator,
independent from `mount_file_history`, limits remain 76, and no roots,
mappings, project lists, object storage or host paths are exposed.

The HTTP route uses a strict four-parameter required whitelist
`snapshot_id/path/start_line/end_line` with once-only form/percent decoding,
malformed percent/UTF-8/unknown/duplicate/budget/repo/root/commit/mount/project/
revision key rejection (400 bad_request), raw byte-literal pin comparison
(blank 400, wrong/old/padded 409 snapshot_mismatch), normalized literal
workspace-relative path rules (400 invalid, 404 not_found/mount_file_uncaptured),
and fixed `FileBlameOptions::default()` budgets `max_lines=200` /
`max_output_bytes=262144` / `timeout_ms=5000` that request parameters cannot
alter. `start_line/end_line` are required 1-based inclusive positive lines with
end>=start, span<=200 and within file EOF (invalid/EOF ranges 400). Handler
admission/shared Searcher pin invokes #281 with the fixed snapshot identity and
its captured independent authorization list; #281 reuses #261 mount/provenance/
captured-file/authorized-root prechecks and #78/#217 read-only blame core.
Git-before-precheck rejections spawn zero Git subprocesses (real `GIT_TRACE`
test); no fetch/checkout/status/rev-list/writes or CURRENT/HEAD/other-generation
fallback occurs, and no fallback to single-repo blame/mount-history is done.
HEAD is an explicit 405 `Allow: GET` empty-body response with zero
admission/Git side effects; other non-GET methods are 405. Typed errors are
400 bad_request, 404 not_found/mount_file_uncaptured, 409 snapshot_mismatch/
snapshot_revision_unavailable/history_repository_unavailable/
history_repository_unsupported/history_object_missing/
mount_file_provenance_unavailable/mount_file_authorization_unavailable, 500
history_git_unsupported/internal (sanitized), and 503 busy; all messages are
desensitized and never leak host paths, authorization mappings or Git stderr.

Successful 200 responses are the closed nineteen-field shape: fixed
snapshot_id/mount/project_name/recorded_commit/workspace_path/
repo_relative_path plus the complete #217 FileBlame core projection
(start_line/end_line/max_lines/max_output_bytes/timeout_ms/lines closed
four-field `{line_number,commit,source_path,original_line}`/output_bytes/
complete/truncated/shallow/moves_copies_followed=false/fixed attribution_note/
incomplete_reasons). `source_path` is the repo-internal porcelain filename
verbatim (never workspace-prefixed or host-absolute, may differ on whole-file
rename); no top-level `path`, permalink, cross-mount source path, roots,
workspace provenance, source text, author/commit message/cursor or Git stderr
is exposed. `MountBlameSchemaContractTest` and
`check_mount_blame_data_semantics` in `tools/test_api_v1_schema.py` validate
the closed schema/OpenAPI path/codes and cross-field semantics, enforce
`workspace_path == mount + "/" + repo_relative_path`, normalized mount/paths,
non-absolute project_name and expected context, and project the reusable #217
fields into `check_file_blame_data_semantics` (fixed budgets, closed lines,
consecutive coverage, output-byte bounds/cap coupling, reason order/coupling).
Real Git/TCP/oracle/zero-Git evidence lives in
`crates/xref-server/tests/file_mount_blame.rs` and
`file_mount_blame_trace.rs`, `crates/xref-cli/tests/mount_blame_serve.rs` /
`mount_blame_serve_config.rs` (real `xref serve --mount-blame-root`
subprocess four-mode CLI/loopback wiring), plus `docs/api-v1.md` §4.9.
Supported scope is fixed-snapshot single-authorized-mount line-range blame
only; explicit CLI opt-in exists (#285) and #299 adds only the thin read-only
MCP adapter `openxref_mount_file_blame` (closed 19-field pass-through, local
typed 400 zero-GET validation, exactly one GET, no root/repo/commit/revision/
Git args or live tree/HEAD/CURRENT reads); default enablement, Web UI/context/
retained/hot-switch/cross-mount diff or blame/full-tree/automatic
authorization remain disabled; relocated clones, same-OID alternate roots and
Repo+shallow/promisor combinations remain unsupported.

## Explicit embedder fixed-pair opt-in fixed-snapshot single-authorized-mount file diff contract (#292)

`mount-file-diff-response.schema.json` documents the independent explicit
opt-in `GET /api/v1/file/mount-diff` 200 response (#292), a thin HTTP adapter
over #290 `pinned_mount_file_diff_for_snapshots` and not a change to #81/#223
`GET /api/v1/file/diff` or mount-history/mount-blame. OpenAPI path set grows
from 36 to 37 by adding only this opt-in path with an explicit `head` 405
`Allow: GET` operation. The route is registered only by
`router_with_workers_and_mount_file_diff(old_pool, new_pool, ..., authorized_mount_roots)`
with already-loaded immutable fixed old/new snapshot pools (each holding its
reader lease) and one shared caller-authorized mount mapping; default/retained
routers and other mount opt-ins never register or advertise it, and when a
static dir is configured an unregistered path keeps the SPA HTML fallback.
A=A is a legal fixed pair handled by the same dual-end preflight path; only
exact construction-time Arc pool identity (never equal display-pin strings)
reuses the already-acquired serving reader without a second checkout, while a
distinct old pool with no idle reader maps to typed retryable 503 busy.

Query is the strict three-required-parameter whitelist `old_snapshot_id`,
`new_snapshot_id`, literal workspace `path` plus the three bounded #80
options `max_output_bytes` 1..=1048576 default 262144, `max_lines` 1..=10000
default 2000 and `timeout_ms` 1..=30000 default 5000 (`context_lines` fixed 3),
decoded once with form/percent decoding; unknown/duplicate/malformed keys or
values, missing/empty/trim-blank pins and empty path are 400, out-of-range
options are 400 without clamping, non-blank raw pins are compared
byte-literally without trimming, and wrong/swapped/same-end/padded/unknown
pins are 409 `snapshot_mismatch` before admission/reader/Git. Paths are
literal normalized workspace-relative (`mount + "/" + repo_relative_path`)
and cannot select roots/mounts/projects/commits/revisions/HEAD/CURRENT.

The closed 26-field response preserves the complete #80 diff core with
dynamic bounded options and fixed `DIFF_SEMANTICS_NOTE`, plus public
mount/project/recorded-commit/workspace/repo-relative identity; it never
contains local roots, authorization mappings, workspace provenance blocks,
Git stderr, accounts or host paths. `check_mount_file_diff_data_semantics` in
`tools/test_api_v1_schema.py` validates the closed identity/path/commit/option
relations and projects the shared diff fields into
`check_file_diff_data_semantics` with the payload effective budgets; it does
not authenticate Git provenance (the real TCP/raw-Git/library oracle test in
`crates/xref-server/tests/file_mount_diff.rs` does). Typed errors:
400 `bad_request`; 404 `not_found`/`mount_file_uncaptured`; 409
`snapshot_mismatch`/`snapshot_revision_unavailable`/
`history_repository_unavailable`/`history_repository_unsupported`/
`history_object_missing`/`file_diff_repository_identity_mismatch`/
`file_diff_unsupported_change`/`file_diff_non_text_blob`/
`file_diff_input_too_large`/`mount_file_provenance_unavailable`/
`mount_file_authorization_unavailable`; 500 `history_git_unsupported`/
sanitized `internal`; 503 `busy`. Messages are fixed redacted strings;
identity/provenance/authorization/captured-hash preflight failures happen
before any Git subprocess. `MountFileDiffSchemaContractTest` validates the
schema/OpenAPI/codes and the independent coupled capabilities claim
(`features.mount_file_diff=true`, endpoint and closed two-pin
`mount_file_diff_pair`; default 37/35/76 unchanged). Scope is HTTP opt-in
fixed-pair fixed-snapshot single-authorized-mount same-path text diff only:
no CLI/Web/MCP entry, auto generation selection/hot switch, cross-mount or
full-tree diff, pagination/cursor or authorization expansion.


## Default fixed-snapshot single-origin bounded raw SCIP relationship neighborhood contract (#293)

`relationship-neighborhood-response.schema.json` documents the default
read-only `GET /api/v1/symbols/relationship-neighborhood` 200 response (#293),
a thin HTTP adapter over #282 `Searcher::relationship_neighborhood` and not a
change to #63 `GET /api/v1/relationships` or any retained/CLI/Web/MCP/context
surface. OpenAPI path set grows from 37 to 38 with GET plus explicit non-GET
405 `Allow: GET` empty body for HEAD and every other non-GET method (zero query
extraction, admission or DB work). It is a bounded raw SCIP relationship evidence
neighborhood for one explicit non-empty origin and fixed incoming|outgoing
direction, depth 1..=2 (default 1) and node/edge/compact-core byte budgets
default/hard caps 64/100/262144; it is NOT a complete call graph and never
infers transitive callers/callees, merges origins, fabricates spans/locations
or adds cursor/session/pagination/generation selection.

Strict query whitelist: required `snapshot_id`, `symbol_id`, `origin`,
`direction` plus optional `depth`, `max_nodes`, `max_edges`,
`max_output_bytes`, decoded once with form/percent decoding. Unknown/duplicate/
malformed percent-encoding or invalid UTF-8 query keys/values are typed 400
before shared admission. Remaining field/value validation runs inside the
shared admission worker after the exact pin check: missing/empty snapshot_id is
400; any non-empty wrong/padded/old pin is 409 `snapshot_mismatch` before other
field/selector/option validation and without trimming; invalid direction,
empty/NUL origin, malformed/non-positive symbol_id and out-of-range options are
400 without clamping and ordinary requests consume one admission queue entry.
Unknown handle is 404 `not_found`; a legacy format-22 snapshot
missing the outgoing/incoming composite origin index is 409
`relationship_origin_index_missing` with fresh-index/original-origin re-import
recovery; `max_output_bytes` below the required root-only projection is 400
`bad_request` (never truncated); storage failures are sanitized 500 `internal`;
503 `busy` uses the standard retryable envelope. All error messages omit SQL,
paths, accounts and machine configuration.

The closed 13-field response (`snapshot_id`, `root_symbol_id`, `origin`,
`direction`, four option echoes, `nodes`, `edges`, `output_bytes`, `partial`,
`work`) enforces unique discovery-order nodes with minimum depth/parent-edge
evidence, raw 12-field RelationshipEdge rows with unique relationship_id,
origin purity and both endpoints in nodes, exact compact UTF-8 core bytes of
`{root_symbol_id,nodes,edges}`, closed 3-field partial and 7-field work
(algorithm `sqlite_symbol_relationships_origin_index_bfs`). The independent
`check_relationship_neighborhood_data_semantics` helper checks closed shapes,
BFS order (nondecreasing node discovery depth, edges batched by expanded node in
node discovery order with strictly ascending per-batch relationship_id without
requiring global id order, first non-root endpoint appearance matching node
discovery order, preserving diamond/cycle/parallel edges and incoming raw
source->target orientation), lower and upper measured-work bounds
(`expanded_nodes>=1`, `expanded_nodes <= nodes.len()`,
`adjacency_queries==expanded_nodes`, `expanded+unexpanded == in-scope non-leaf
nodes`, `rows_evaluated<=rows_read<=expanded*(max_edges+1)`,
`rows_evaluated>=len(edges)`, complete `unexpanded=0` and
`rows_read==rows_evaluated`, `sqlite_vm_steps>=expanded_nodes`, partial/work
count equality), and cap-specific measured-work necessities (node_budget:
`nodes.len()==max_nodes`, `edges.len()<max_edges`, exactly one evaluated
non-appended candidate edge; output_byte_budget: `edges.len()<max_edges`,
exactly one evaluated non-appended candidate edge; edge_budget:
`edges.len()==max_edges`, all returned edges evaluated, exactly one unevaluated
lookahead row) plus optional expected/requested oracle context; real raw
SQLite/BFS parity lives in
`crates/xref-server/tests/relationship_neighborhood.rs`, and the shared
`tools/fixtures/relationship-neighborhood-validator-parity.json` fixture is
checked by both this Python helper and the #296 MCP validator.
`RelationshipNeighborhoodSchemaContractTest` validates schema/OpenAPI/codes,
capabilities defaults 37/35/76 and that removing the relationship neighborhood
feature/endpoint or changing its five limits is rejected. Scope is default
read-only HTTP only: no retained/CLI/Web/MCP/context changes, full call graph,
cross-origin merge, cursor or authorization expansion.


## Opt-in resumable single-literal full-text HTTP contract (#315)

`search-literal-response.schema.json` documents the explicit opt-in normal
loaded-snapshot `GET /api/v1/search/literal` 200 response (#315), a thin
read-only HTTP adapter over #314
`Searcher::search_literal_fulltext_page_with_checkpoint`. It is mounted only on
the normal main router, not retained routers, CLI, MCP, context or Web; it does
not change legacy `GET /api/v1/search`, `GET /api/v1/search/ast`, mounts, query
syntax or `INDEX_FORMAT`. The OpenAPI path set grows from 38 to 39 by adding
this path with GET plus explicit HEAD 405 `Allow: GET` empty body (zero query
extraction/admission/search/storage work).

Request query keys are the strict once-decoded whitelist `snapshot_id`, `q`,
optional `limit` (strict ASCII decimal 1..=200, default 100, never clamped) and
optional opaque `cursor`; unknown (including offset/mount/scope_evidence/kind/
literal/budget/page_size), decoded-duplicate, malformed percent and invalid
UTF-8 keys/values are typed 400 bad_request before admission. `snapshot_id` must
be explicit non-empty exact loaded pin (missing/empty 400, non-empty mismatch
incl. padded/CURRENT/old 409 snapshot_mismatch, no trim/CURRENT fallback). `q`
is parsed by legacy `parse_query` and accepts only one non-empty substring or
phrase literal (UTF-8 bytes <=4096) with default/explicit case semantics;
regex/multi-pattern/filter/empty/oversized shapes are 400 bad_request.
Validation order is raw syntax/once-decode -> explicit non-empty pin ->
pin equality 409 -> limit 400 -> query shape/literal 400 -> cursor
integrity/binding/position (400 invalid_cursor, unsupported_cursor_version,
non_advancing_cursor; 409 snapshot_mismatch, cursor_query_mismatch,
cursor_case_mismatch) -> shared execution deadline 504 search_deadline_exceeded.
Fixed #314 server budgets cannot be raised or overridden by request parameters;
fixed per-page limit is <=200 and serialized response hard cap is 2097152 bytes
(413 response_too_large, no partial 200). The deadline gates planner before/after,
scanning loops, final page commit, response rendering and post-serialization
with no partial 200; cancellation/errors never deliver a partial 200.

The closed 14-field response contains `snapshot_id`, `literal`, `pattern_kind`
(substring|phrase), `case_sensitive`, `limit`, `continuation`,
`global_no_match`, ordered non-overlapping `hits[]` (closed 9-field legacy
SearchHit projection: path, kind=match, text, start_byte, end_byte, line, col,
highlight_start, highlight_end), `outcome` (exhausted|has_more|budget_exhausted),
`next_cursor`, `continuable == next_cursor != null`, `budget_exhausted_reason`,
`coordinates` and closed 23-field `work`. Coordinates are explicit: byte offsets
are 0-based half-open raw UTF-8 bytes; line and col are 1-based (col is a raw
UTF-8 byte column, NOT UTF-16); highlights are 0-based half-open UTF-16 code
units in snippet text (or null); the HTTP adapter reuses library hits without
rereading source or recomputing positions. `global_no_match` is true ONLY for
first-page (continuation=false) empty exhausted; an empty continuation exhausted
tail is false (not global no-match); zero-hit budget_exhausted is never
exhausted/no-match and has next_cursor=null/continuable=false (terminal; clients
must not loop retry the same cursor with fixed server budgets). Partial
budget_exhausted with hits is resumable. No total is fabricated; `work` honestly
counts planner rebuild, metadata/content/decode/regex/matches/position/line-table
work with `recomputed_previous_page_hits=0`.

Capabilities default inventories moved through #293/#315 to 36/34/76 and now
37 endpoints / 35 features / 76 limits after #319 (3 optional mount routes all
registered: 40/38/76, limits unchanged): #315 adds `/api/v1/search/literal`,
fixed feature `literal_fulltext_cursor=true`, and always-present closed detail object
`literal_fulltext_cursor` with endpoint, `http_only_opt_in=true`,
`retained_router_supported=false`, limit/literal/cursor/response caps,
non-caller-adjustable fixed #314 budget fields, outcomes, cursor_binding and
limitation. `error.schema.json` adds `cursor_case_mismatch` and
`non_advancing_cursor`. Independent
`check_search_literal_data_semantics` in `tools/test_api_v1_schema.py` enforces
closed fields, strict finite integers, UTF-8 literal byte length, hit order/
non-overlap/byte range/highlight bounds, outcome/cursor/global_no_match/budget
terminal couplings, cursor token binding/advance and all #314 work/budget
invariants; `SearchLiteralSchemaContractTest` covers positive/negative schema/
OpenAPI/semantic controls and `SearchLiteralHttpSchemaTest` validates real
`xref serve` loopback TCP responses/capabilities. Real anonymous Git A/B raw
oracle/library parity and deep-page work evidence live in
`crates/xref-server/tests/search_literal.rs` and `docs/search-literal-http.md`.

The #319 normal loaded-snapshot HTTP sibling
`GET /api/v1/symbols/name-prefix/pages` is a thin read-only adapter over #318
`Searcher::symbol_name_prefix_page` (not added to retained routers/CLI/MCP/
context/Web; old `/api/v1/symbols/name-prefix` Top-K and #228 response/caps
unchanged). Its query is a strict once-decoded four-key whitelist
(`snapshot_id,prefix,limit,cursor`), with raw syntax errors 400, missing/empty
pin 400, non-empty wrong pin 409 `snapshot_mismatch` before limit/prefix/cursor
semantics, strict decimal `limit` 1..=100 default 20 (never clamped), literal
UTF-8 byte prefix bounds, and cursor errors mapped to 400 `invalid_cursor`/
`unsupported_cursor_version` or 409 `snapshot_mismatch` (cursor-specific
message distinct from loaded-generation pin mismatch)/`cursor_prefix_mismatch`;
HEAD is explicit 405 + `Allow: GET` empty body with zero work. The closed
nine-field response (`symbol-name-prefix-pages-response.schema.json`) is
`snapshot_id,prefix,limit,continuation,entries,outcome,next_cursor,
global_no_match,work`, with six-field identity rows, full signed i64 JSON
integer wire precision (`-2^63..=2^63-1`, not forced positive and not an
IEEE-754 safe-integer-only contract), strict `(name UTF-8 bytes, symbol_id)`
ordering, outcome exhausted|truncated, only Truncated + exactly limit entries +
limit+1 candidate rows carrying next_cursor, global_no_match true only for
first-page empty exhausted, an opaque `spp1` cursor forwarded without
parsing/recomputing (unkeyed checksum is integrity/binding validation only,
never authorization/service-issuance proof; adapter rejects a byte-identical
input/output cursor as internal), and a closed sixteen-field machine-verifiable
work counter contract. A fixed 2097152-byte response cap returns typed 413
`response_too_large` (error envelope only, no partial entries/work/next_cursor)
and storage/internal failures are sanitized 500 `internal`. Capabilities gain
endpoint `/api/v1/symbols/name-prefix/pages`, fixed feature
`symbol_name_prefix_pages=true`, and always-present closed detail object
`symbol_name_prefix_pages` (limits 20/100, prefix/cursor caps 4096, cursor
version 1, response cap 2097152, outcomes, cursor_binding, work_fields,
candidate_rows_max_formula, limitation, `retained_router_supported=false`);
top-level limits stay 76 keys. `check_symbol_name_prefix_pages_data_semantics`,
`SymbolNamePrefixPagesSchemaContractTest` (positive/negative schema/OpenAPI/
capabilities) and actual `xref serve` TCP `SymbolNamePrefixPagesHttpSchemaTest`
cover real Git A/B, dense 10k output-cursor traversal, high/low signed i64
bucket crossing, Unicode/NFC/NFD/max scalar, long-name/2 MiB cap, replay/page
size, old pin/prefix/errors/HEAD and no-write; Rust
`crates/xref-server/tests/symbol_name_prefix_pages.rs` adds real committed
anonymous SCIP A/B, rich oracle/parity, dense 10k/100k real TCP output-cursor
work evidence (first page 1123 VM steps, pure same-name continuation 1130,
bucket-end 1146, candidate rows <=101) and legacy route regressions. See
`docs/symbol-name-prefix-pages-http.md`.

The #320 MCP sibling `openxref_symbols_prefix_pages` is a separate closed
pass-through adapter over `GET /api/v1/symbols/name-prefix/pages`: required raw
non-empty `snapshot_id` and literal UTF-8 non-empty <=4096-byte NUL-free prefix,
optional omitted-only strict integer `limit` 1..=100 default 20 and optional
omitted-only non-empty ASCII opaque cursor <=4096 bytes. Closed
schema/unknown/duplicate/out-of-bounds structural errors are local typed 400
with zero backend GET; structurally valid calls send exactly one GET with
byte-literal values once encoded and cursor unchanged, with no capability
preflight/retry/auto-pagination/re-pin/fallback to old Top-K. `structuredContent`
directly equals the closed nine-field #319 response (no wrapper, text JSON
equal) with full signed i64 JSON integer wire precision (`-2^63..=2^63-1`),
six-field identity rows in strict `(name UTF-8 bytes, symbol_id)` order,
outcome/next_cursor/global_no_match coupling, closed sixteen-field keyset work
invariants, and no-progress input cursor echo rejected byte-for-byte without
parsing the opaque input; 200 wrong pin maps to 409 `snapshot_mismatch`,
malformed/legacy 200 fails closed as internal, and backend typed
400/409/413/500/503 errors pass through with `_meta.http_status`/retryability.
It is the 29th read-only MCP tool (`idempotentHint=true`) and leaves the old 28
tools' input/response/relative order unchanged.

The #316 MCP sibling `openxref_search_literal` is a separate closed pass-through
adapter over the same route: required raw non-empty `snapshot_id` and raw string
`q`, optional omitted-only strict integer `limit` 1..=200 default 100 (omitted
absent for HTTP default) and raw string `cursor`; structural/type/unknown-field
errors are local typed 400 with zero GET, while valid q/cursor strings are
forwarded once (including empty/semantic-invalid/regex/oversized/cursor token
strings) for backend typed errors; each structurally valid call sends exactly one
GET with no preflight/retry/auto-pagination/re-pin/fallback. Its
`structuredContent` directly equals the closed 14-field #315 response (no
wrapper) and is validated fail-closed only after 200 (pin mismatch -> typed 409
snapshot_mismatch, effective limit/continuation binding, continuation
next_cursor differing in bytes from the opaque input cursor (legal same-request
replay still accepted), shared legacy-parser
literal/kind/case binding, hit/coordinate/highlight/ordering/work/outcome/cursor
invariants, empty continuation not global no-match, zero-hit budget terminal,
old 404/legacy 200 never downgrade success, backend typed errors pass through).
It is the 28th read-only MCP tool with `idempotentHint=true` and leaves the old
27 tools unchanged. Real anonymous Git A/B + TCP + stdio coverage lives in
`crates/xref-cli/tests/mcp_search_literal_serve.rs`; official SDK 1.27.0
coverage is in `tools/verify_mcp_sdk_interop.py` (128 checks, 28 tools); the
real-project report verifier preserves the #301..#315 27-tool profile and accepts
the current 28-tool clean binary.
