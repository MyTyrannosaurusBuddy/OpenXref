# API v1 contract slice: search + file/spans + fixed-snapshot file find

`docs/api/openapi-v1.yaml` and `docs/api/schemas/*.schema.json` are a
**validation slice of the existing HTTP v1 implementation**, not a new API or
a change to any response:

- `GET /api/v1/search` → `search-response.schema.json`
- `GET /api/v1/file` → `file-response.schema.json`
- `GET /api/v1/file/find` → `file-find-response.schema.json` (#156)
- `GET /api/v1/xref/spans` → `spans-response.schema.json`
- shared typed error envelope → `error.schema.json`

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

## Covered and intentionally uncovered

Covered: only the four paths and schemas above (`search`, `file`,
`file/find`, `xref/spans`), their query constraints and clamp semantics
documented in the OpenAPI parameters, the shared typed error envelope,
snapshot pin semantics, the spans/search completeness flags and the #156
literal find three-outcome/typed-error contract (including
`file_content_unavailable` and fixed 8 MiB `scan_budget_bytes`).

Uncovered in this slice: `/api/v1/xref`, `/refs`, `/symbols`, `/files`,
`/file/symbols`, `/include`, `/tree`, `/stats`, `/workspace`,
`/snapshots`, `/capabilities`; response headers other than `Retry-After`
documentation; CLI JSON, the Agent Context response-envelope schema, MCP and
full-schema generation. No compatible v1 response or handler was changed to
fit a schema; the only added route/schema is the #156 `/api/v1/file/find`
adapter over the already-accepted #154 library query.
