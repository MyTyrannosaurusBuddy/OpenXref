# API v1 contract slice: search + file/spans + fixed find + context + paged history

`docs/api/openapi-v1.yaml` and `docs/api/schemas/*.schema.json` are a
**validation slice of the existing HTTP v1 implementation**, not a new API or
a change to any response:

- `GET /api/v1/search` → `search-response.schema.json`
- `GET /api/v1/file` → `file-response.schema.json`
- `GET /api/v1/file/find` → `file-find-response.schema.json` (#156)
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
same default HEAD handling) for its identity/captured-provenance response. No
other previously undeclared route is added. The OpenAPI path-set expectation
moves 8 -> 9 for #187, 9 -> 10 for #189 and 10 -> 11 exactly for #190. No
production request execution logic, response shape, MCP local schema, default
HTTP/1/H2 transport, or public Tomcat proxy behavior (still 405) is changed.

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
- health response readiness/admission telemetry validates against
  `health-response.schema.json`, and a degraded body claiming `ready=true` is
  rejected;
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

Covered: the eleven paths and schemas above (`search`, `file`, `file/find`,
`xref`, `refs`, `relationships`, `workspace`, `xref/spans`, `context`,
`file/history/pages`, `directory/history/pages`), their request/query
constraints and clamp/strict
semantics documented in OpenAPI and `history-pages-query.schema.json`, the
shared typed error envelope, snapshot pin semantics, the spans/search
completeness flags, the #156 literal find three-outcome/typed-error contract
(including `file_content_unavailable` and fixed 8 MiB `scan_budget_bytes`),
the #183 context batch closed request/HTTP 200 envelope/item wrapper and
item-local vs request-level error boundary, the #186 shared file/xref success
data contracts (context kind=file/xref success data), the #187 shared refs
success data contract (GET refs legacy/exact_path and context kind=refs), the
#189 shared relationships success data contract (GET relationships and context
kind=relationships), the #190 workspace identity/captured-provenance contract
(`GET /api/v1/workspace`), and the #180 shared closed paged-history model/
query oneOf/route error contract.

Uncovered in this slice: `/symbols`, `/files`, `/file/symbols`, `/include`,
`/tree`, `/stats`, `/snapshots`, `/capabilities`,
`/file/history`, `/directory/history` (one-shot routes); response headers
other than `Retry-After` documentation; CLI JSON, MCP local token/argument
rules and full-schema generation. No compatible v1 response or handler was
changed to fit a schema; #180/#183/#186/#187/#189/#190 only add OpenAPI/JSON
Schema contract files and validation tests, leaving #156/#179 behavior
untouched.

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
  (`symbol_id` i64, optional null/string `origin`) and `relationships`
  (`symbol_id` i64, required string `direction`, optional null/string
  `origin`, optional null/usize `limit`).
- **Raw item-local refs values**: the presence of `exact_path` (including
  JSON `null` or non-string values) enters exact mode. `exact_path`, `limit`
  and `offset` are therefore allowed as arbitrary raw JSON values by the
  request schema when `exact_path` is present; the server parses them and
  returns isolated HTTP 200 item-local typed `bad_request` errors while
  keeping siblings (legal constraints: `exact_path` is a literal UTF-8
  index-relative path of at most 4096 UTF-8 bytes, never trimmed/normalized/
  percent-decoded; exact `limit` is a strict integer 1..=1000 without clamp;
  `offset` is not allowed). Without `exact_path`, legacy `limit` is
  absent/null or non-negative JSON integer representable as `usize` (default
  100, clamped 1..=1000; negative/float/wrong-type/overflow is request-level
  400) and any present `offset` is request-level 400. No batch continuation
  or cursor is supported. Relationships invalid/empty `direction`, limit
  0/>100, missing symbol and old missing-origin-index are also HTTP 200
  item-local typed errors; file/xref invalid ranges/out-of-range coordinates/
  missing files are item-local too.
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
  `file/xref/refs/relationships`, with no `data` on error and no `error` on
  success. `data` is always a JSON object; #186 requires kind=file success
  data to match the shared `file-response.schema.json` and kind=xref success
  data the shared `xref-response.schema.json`, #187 requires kind=refs
  success data to match the shared `refs-response.schema.json`, and #189
  requires kind=relationships success data to match the shared
  `relationships-response.schema.json` (identical GET data on legal inputs;
  budget/deadline exhaustion is an item error, not a partial success shape).
  `work` closes
  `items_requested/items_processed/successful_items/failed_items/
  skipped_items/file_items_ok/xref_items_ok/refs_items_ok/
  relationships_items_ok/file_bytes_read/budget`, with fixed constants
  `budget={items:16,request_bytes:262144,response_bytes:2097152,
  work_file_bytes:8388608,deadline_ms:5000}`, counts bounded 0..16 and
  `file_bytes_read` 0..8388608. Item-local failures, old posting/origin
  unavailability, and refs inner page partial (`data.complete=false` /
  `next_cursor`) are valid inside a `complete=true` batch; only cumulative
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
- **Coverage split**: real Git A/B + dirty/Unicode + two-origin SCIP fixed B
  pin (with stale A pin 409), all four legal item kinds with direct-route
  field parity, dirty/future isolation, mixed item-local exact raw/null/offset/
  relationships/range errors with sibling preservation, legacy wrong-type
  request 400s, old missing origin-index/posting item errors, 1/16/17 item
  boundaries, 256 KiB body exact/over boundary, Content-Type 415 matrix,
  real TCP 8 MiB source-work cap with skipped items and real TCP 2 MiB
  response cap, plus real-response bidirectional mutations, are tested in
  `tools/test_api_v1_schema.py` (`ContextBatchHttpSchemaTest`). The controlled
  cooperative deadline transfer (`batch_deadline_exceeded`, retryable true,
  `limit.kind=deadline,limit=5000`) is exercised by the existing injected-
  deadline Rust unit tests and schema-level deadline response validation; it
  is not claimed to be a real 5-second TCP sleep. Existing 27 HTTP schema
  tests, 17 MCP tools, the six original OpenAPI paths and the #183 context
  path remain intact; #186 adds only the eighth existing GET /api/v1/xref path
  and #187 adds only the ninth existing GET /api/v1/refs path.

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
