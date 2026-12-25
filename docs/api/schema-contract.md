# API v1 contract slice: search + file/spans + fixed-snapshot file find + paged history

`docs/api/openapi-v1.yaml` and `docs/api/schemas/*.schema.json` are a
**validation slice of the existing HTTP v1 implementation**, not a new API or
a change to any response:

- `GET /api/v1/search` → `search-response.schema.json`
- `GET /api/v1/file` → `file-response.schema.json`
- `GET /api/v1/file/find` → `file-find-response.schema.json` (#156)
- `GET /api/v1/xref/spans` → `spans-response.schema.json`
- `GET /api/v1/file/history/pages` and
  `GET /api/v1/directory/history/pages` → shared
  `history-pages-response.schema.json` (#180), closed
  `history-pages-entry.schema.json`, and structured
  `history-pages-query.schema.json`
- shared typed error envelope → `error.schema.json` (unchanged by #180)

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

Covered: the six paths and schemas above (`search`, `file`, `file/find`,
`xref/spans`, `file/history/pages`, `directory/history/pages`), their query
constraints and clamp/strict semantics documented in OpenAPI and
`history-pages-query.schema.json`, the shared typed error envelope, snapshot
pin semantics, the spans/search completeness flags, the #156 literal find
three-outcome/typed-error contract (including `file_content_unavailable` and
fixed 8 MiB `scan_budget_bytes`), and the #180 shared closed paged-history
model/query oneOf/route error contract.

Uncovered in this slice: `/api/v1/xref`, `/refs`, `/symbols`, `/files`,
`/file/symbols`, `/include`, `/tree`, `/stats`, `/workspace`,
`/snapshots`, `/capabilities`, `/file/history`, `/directory/history` (one-shot
routes); response headers other than `Retry-After` documentation; CLI JSON,
the Agent Context response-envelope schema, MCP local token/argument rules and
full-schema generation. No compatible v1 response or handler was changed to
fit a schema; #180 only adds OpenAPI/JSON Schema contract files and validation
tests, leaving #156 and #179 behavior untouched.
