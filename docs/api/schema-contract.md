# API v1 contract slice: search + file/spans

`docs/api/openapi-v1.yaml` and `docs/api/schemas/*.schema.json` are a
**validation slice of the existing HTTP v1 implementation**, not a new API or
a change to any response:

- `GET /api/v1/search` → `search-response.schema.json`
- `GET /api/v1/file` → `file-response.schema.json`
- `GET /api/v1/xref/spans` → `spans-response.schema.json`
- typed errors (`bad_request`, `not_found`, `snapshot_mismatch`,
  `response_too_large`, `internal`, `busy`) → `error.schema.json`

Coordinates are 0-based UTF-16 line/character pairs and 0-based byte offsets;
response objects are closed (`additionalProperties: false`) to the current
implementation. The OpenAPI document uses external JSON Schema `$ref`s under
`docs/api/schemas/`.

## Executable validation

`tools/test_api_v1_schema.py` builds a temporary index and starts the actual
`xref serve` process, then validates real HTTP handler responses:

- success for search, file (including a legal empty EOF tail), and full spans;
- snapshot pin success and `409 snapshot_mismatch`;
- typed `400` invalid limit/range and `404 not_found`;
- partial spans (`cap=1`) with `truncated=true`, `spans_truncated=true`,
  `complete=false`, non-null `partial_reason`;
- deliberate mismatches (missing `hits`, wrong field type, invalid span
  `status`) must raise `ValidationError`.

Run with a built binary:

```bash
XREF_BIN=$PWD/target/release/xref python3 tools/test_api_v1_schema.py -v
```

Requires Python packages `jsonschema` and `pyyaml`; the CI package job installs
them and runs this command against the release binary.

## Covered and intentionally uncovered

Covered: only the three paths and schemas above, their query constraints
documented in the OpenAPI parameters, the shared typed error envelope, snapshot
pin semantics and the spans partial/truncation flags.

Uncovered in this slice: `/api/v1/xref`, `/refs`, `/symbols`, `/files`,
`/file/symbols`, `/include`, `/tree`, `/stats`, `/health`, `/workspace`,
`/snapshots`, `/capabilities`; response headers other than `Retry-After`
documentation; CLI JSON, Agent Context, MCP and full-schema generation. No
compatible v1 response was changed to fit a schema and no endpoint was added.
