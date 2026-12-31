# Compatibility, upgrade and rollback

This document describes the current v1 contract. It is deliberately concrete
about what is supported today, not a promise that every future format will be
readable by every older binary.

## Current versions

| Component | Current value | Where exposed |
|---|---|---|
| API | `v1` | `/api/v1/capabilities` |
| On-disk index format | `22` | `build.index_format`, generation manifest |
| Extractor rules | `21` | generation manifest |
| Facts schema | `2` | internal facts cache key |
| Snapshot identity | `gen-*` | `/api/v1/health`, `/api/v1/snapshots`, manifests |

`/api/v1/capabilities` also reports the loaded snapshot and the binary
version/commit/dirty flag. A client that needs a specific generation should pin
it with `snapshot_id`; a mismatch returns `409 snapshot_mismatch`.

## API compatibility

- v1 response fields are additive. Existing fields keep their meaning unless a
  documented bug fix requires a truthful correction (for example a status that
  was previously over-claimed).
- Known semantic filters that are unsupported by an endpoint return a typed
  `400`; they are never silently ignored (for example `origin` on
  `/api/v1/file/symbols` until implemented). Unknown extension parameters
  such as `future=1` remain ignored for forward compatibility; the endpoint
  schema documents this distinction.
- `complete=false` with both `next_offset=null` and `next_cursor=null` means a
  hard server limit was reached, not that the result set was exhausted. A
  cursor page may legitimately have `next_offset=null` while `next_cursor`
  continues the traversal; offset and cursor are mutually exclusive.
- Success and error responses are `application/json`; typed `400` carries
  `code=bad_request` and typed `404` carries `code=not_found`. Duplicate known
  query fields, negative/overflow integers and missing required fields are
  `400`, not framework plain text or `500`.
- Unknown extension parameters are ignored for forward compatibility. Known
  semantic filters that an endpoint cannot honor are rejected with `400`:
  `origin` is honored by `/api/v1/xref`, `/api/v1/xref/spans` and
  `/api/v1/refs`; explicitly rejected by `/api/v1/file/symbols`,
  `/api/v1/symbols` and `/api/v1/include`; it is not a semantic input for
  `/api/v1/search`, `/api/v1/file`, `/api/v1/files`, `/api/v1/tree` and the
  loaded-process endpoints. Unknown symbol/file identity is `404`, not an
  empty `200`.
- `/api/v1/health`, `/api/v1/snapshots` and `/api/v1/capabilities` describe
  the loaded process state and do not accept/require a snapshot pin. Snapshot
  data endpoints validate `snapshot_id` when supplied; `stats` is the frontend
  bootstrap exception marked in the API contract.
- Counts are not interchangeable: file hits, symbol hits and reference
  occurrences are different units. APIs document the unit next to the count.

## Index format changes

The loader validates the format stored in the generation manifest (and the
SQLite `format` metadata). If it does not equal `INDEX_FORMAT`:

- `xref serve` refuses to load that generation with an explicit
  `index format N is not supported (expected M); rebuild with xref index`.
- `xref gc-plan` rejects the generation with `unsupported index format N
  (expected M); rebuild with xref index`.
- `xref import-scip` rejects format 21 and older (manifest or copied SQLite
  metadata) with an explicit rebuild message and cleans up its staging
  directory; it never patches an old schema.
- `xref index` does not migrate the parent in place. It builds a fresh
  generation and leaves the previous generation directory untouched.

Format 22 embeds the SCIP `symbol_relationships` constraints in `SCHEMA`
(`UNIQUE(origin, source_raw_symbol, target_raw_symbol, is_reference,
is_implementation, is_type_definition, is_definition)`,
`source_file_id NOT NULL ... ON DELETE CASCADE`); `Store::open_rw` no longer
adds tables or constraints to a copied parent DB. Format 21 generations must
be rebuilt (and SCIP imported again) before serving with a format-22 binary.

A format change therefore requires a rebuild. Rollback across a format change
also requires the older binary that understands the older generation.

## Extractor and facts changes

Extractor or facts-schema changes do not change the on-disk index format. They:

- invalidate content-addressed parse facts, so changed files are re-extracted;
- disable the no-op fast path for an unchanged tree;
- produce a new generation rather than mutating the loaded one.

The previous generation remains available until retention removes it.

## Postings metadata migration

A generation is considered no-op only when its SQLite metadata proves that
both occurrence postings keysets were materialized
(`meta.ref_occurrence_keys = "1"` and
`meta.ref_origin_occurrence_keys = "1"`). A same-format generation produced
before a marker (or before the optional `ref_origin_occurrence_keys` table)
existed stays readable via the exact fallback scan, but the next unchanged
`xref index` run publishes one new generation to materialize both postings
keysets instead of silently claiming a no-op. After that, unchanged runs
fast-path again. This does not change `INDEX_FORMAT` and does not rewrite the
old generation.

The format number alone therefore does not identify the postings capability
state: the two markers plus the optional `ref_origin_occurrence_keys` table
do. Explicit `origin=` reads use the ordered origin keyset (requested symbol
id and its alias id merged and deduplicated) when materialized, and the
bounded exact fallback otherwise; the default union view keeps its keyset and
the same fallback rule. A single-origin index (XNU only has `l1`) still
materializes an origin keyset with the same row count as the default keyset
(about 2.08M rows; the current XNU generation SQLite file is about 909.8 MB),
so capacity baselines must count that extra postings storage. Skipping
single-origin origin materialization while preserving fallback semantics is
a later independent optimization.

## Source revision provenance manifest block

New generations add an optional `source_revision` object to
`generations/<gen>/manifest.json` (see `docs/source-provenance.md`). This is an
additive manifest field: that change did not alter `INDEX_FORMAT` (it was 21
at the time; format 22 is required separately by the relationship constraints
above), old binaries can ignore the unknown JSON key, and new binaries still
load same-format generations whose manifest lacks the field. `/api/v1/workspace` reports a legacy/unknown block for those
old generations instead of failing or fabricating a commit. Existing
generations are never rewritten in place; switching git HEAD after indexing
does not change a loaded or retained generation's provenance. A later explicit
in-place `xref index` publishes a new generation when the effective provenance
changes even if captured bytes are identical (or when a legacy manifest lacks
the block); identical bytes and provenance still no-op. Facts/parent content
packs remain reusable across that provenance-only generation. Per-mount
`workspace_repositories.repositories[]` entries add an optional
`revision_override` field (`null` or the supported local manifest declaration);
old manifests without the field load and are reported as `null`, and HTTP
`revision`/commit identity never uses it. Same-format additive field only; no
`INDEX_FORMAT` change.

## Upgrade procedure

1. Build or download the binary and matching web bundle.
2. Stop the project server (or use a second port).
3. Run `xref index <source> -o <index-dir>` with the new binary. This publishes
   `CURRENT` only after the new generation is complete.
4. Start the new binary, then verify `/api/v1/health` returns HTTP 200 JSON
   with `ready=true`, `liveness="ok"`, `readiness="loaded_snapshot"`,
   `failed_checks=[]`, and the expected `snapshot_id`/`build.commit`
   (`admission` telemetry is included). Readiness verifies loaded
   `index.sqlite`, content packs, configured `static-dir`
   `index.html`/`build-info.json`, and an idle pool connection; failures stay
   HTTP 200 with `status/readiness="degraded"`, `ready=false` and failed
   check ids with stable prefixes (`snapshot_sqlite`, `content_pack:<id>`,
   `static:index.html`, `static:build-info.json` are persistent resource
   failures; `connection_pool` is transient and should be retried/backed off).
   Readiness intentionally fails while the pool is exhausted; probes should use
   `liveness` for restart decisions and not parse free-form text. Disk checks
   are cached for 1 second; pool availability is live. Then check
   `/api/v1/capabilities` and a known file/xref query. Do not treat a SPA
   fallback HTML 200 as a health check.
5. Keep the previous binary and generation until the new one has been checked.

## Rollback procedure

1. Stop the server.
2. Restore the previous binary and web bundle.
3. Point the service at a generation produced by that binary. If the format
   did not change (for example only the extractor changed), the previous
   generation is still directly loadable.
4. Restart and verify the same health/capabilities checks.

Do not rewrite an existing generation in place. Do not edit `CURRENT` while a
server is running: it reads the generation at startup.

## Local release-bundle upgrade/rollback gate

`deploy/release/upgrade-rollback-smoke.sh <old-tarball> <new-tarball>` is the
local compatibility gate between two fixed, already-built release bundles of
the same platform. It first verifies both archives with `verify-archive.sh`
(canonical members, exact `SHA256SUMS`, closed `RELEASE-INFO.json` identity
and packaged binary SHA-256), requires distinct archive and build SHAs, and
then executes the packaged binaries:

- If both bundles declare the same `index_format`, the old bundle builds a
  tiny index; the new package must read it through `xref search --json
  --snapshot <generation>` (the real generation from the built index; missing
  or wrong pins are rejected) and `xref serve` (health ready with
  `failed_checks=[]`, capabilities/stats
  build commit/format and snapshot id, HTTP search/file, and bundled web root
  assets), the retained index payload must be byte-identical afterwards, and
  the old bundle must still open and serve the original generation
  (rollback).
- If the formats differ, the new package must reject the old index through
  both CLI and serve with an explicit format/rebuild error naming both the
  old and expected format numbers, with a strict tree check proving `CURRENT`
  and all old files are unchanged; the old bundle must still open and serve
  the original generation.

`--dry-run` performs archive verification and bundle identity/format checks
without executing either packaged binary, reporting extractor and generation
as `not-executed (dry-run)`. A normal run reports archive SHA-256, build SHA,
platform, index format and extractor version for both bundles, the old
generation id, checks performed, `dry_run`, and the host platform.

Tree comparison hashes `CURRENT`, generation manifests, `index.sqlite`,
content packs, segments and all other files. The only ignored paths are
SQLite's transient `index.sqlite-wal` / `index.sqlite-shm` sidecars, which a
normal read-only WAL open can create or refresh; the main database and every
other legacy payload file are still compared byte-for-byte. After an
unsupported-format rejection even those sidecars are included in the strict
comparison.

This is a local read/rollback gate only. It does not run `xref index` with
the new binary against the old index, does not test automatic migration,
does not tag/sign/publish, and covers only the exact pair of bundles passed
on the command line. Actual execution requires a host that can run the
bundles' packaged binary; a cross-platform `--dry-run` verifies bundle
identity only. Fixed bundle SHAs, commands, and the Linux actual-run evidence
plus native Windows x86_64 fixed-package actual-run (#69: 21→22
reject/rollback-read and 22→22 read/rollback) and native macOS arm64
fixed-package actual-run (#73: same two modes on GitHub macos-latest,
`host_platform: darwin/arm64`) are recorded in
`docs/release-external-checksums.md`.

## Source and user data

- Indexing reads the source tree; it never writes source files.
- File content is copied into immutable content packs; file paths, hashes and
  mtimes are stored in the generation.
- A new generation may reuse content packs/ranges from a parent generation
  rather than copying every byte. Do not delete an old pack until no retained
  generation references it; that is a #34 retention decision.
- The SQLite index and content packs are generation-local. Publishing a new
  generation is an atomic `CURRENT` switch, not a partial overwrite.
- Deleting old generations is a retention decision; see #34.

## Known limits

- Request-level work is bounded independently of pagination: a refs page
  aggregates at most 4096 evidence tuples, 8192 ref rows and 16384 target
  rows; a spans page scans at most 16384 evidence rows per definition/
  reference layer (plus one sentinel each) and materializes at most 4096
  include rows / 2 MiB of include targets. These are hard limits, not
  client-raisable. A page-boundary occurrence is deferred rather than returned
  permanently partial when a fresh page can read it completely.
- Response JSON is hard-capped: refs occurrence items at 2 MiB per page and
  256 KiB per occurrence (arrays trimmed by priority with explicit flags and
  a 4 KiB reserve for those flags); a single occurrence whose identity cannot
  fit is a non-retryable `413 response_too_large`. Spans and includes share
  one strict 2 MiB budget including the envelope; spans are serialized first
  and includes may use only the remaining budget. `includes_truncated`,
  `spans_truncated` and their reasons (`spans_budget:` / `includes_budget:`)
  are tracked independently, so include rows/bytes never pretend to be a span
  cutoff and never zero out spans. Per-span overlap evaluation uses the same
  pure evidence rule as point xref, caps segments at 64 per span and 131072
  per page, and degrades conservatively to ambiguous+partial on overflow.
  Refs continuation resumes after the last included occurrence.
- The deployed XNU snapshot is L1 tree-sitter only; SCIP multi-origin behavior
  is covered by hermetic fixtures, not a real SCIP XNU corpus.
- Refs default union view and explicit `origin=` view support opaque keyset
  cursors and remain offset-compatible. Explicit `origin=` uses the ordered
  origin postings keyset (requested symbol plus alias id merged and
  deduplicated) when materialized; legacy format-22 snapshots missing the
  origin marker/table and mutable stores use the bounded exact fallback scan.
  Other paginated endpoints still use bounded offset paging.
- `exact` confidence is an import-audit value, not a claim that macros,
  generated inputs and compiler flags were reproduced.
