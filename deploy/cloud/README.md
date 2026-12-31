# OpenXref deployment layout

Paths used on the target host:

```
~/openxref/
  bin/xref                 static x86_64-linux-musl binary
  web/                     Vite build with base=/openxref/<project>/
  src/xnu -> ~/decompile/xnu   read-only source tree (symlink)
  index/xnu/               index snapshots; CURRENT is the published one
  logs/                    index and serve logs
  run/                     pid files
  deploy/                  uploaded source bundle / WAR
```

The public URL is behind an internal reverse proxy (hostname/URL redacted).
`openresty` forwards the path to Tomcat on 8080; `openxref.war` routes
`/openxref/<project>/...` to the matching Rust backend and serves a project
list at `/openxref/`.

## Projects

Each project is a separate Rust server + index + web bundle, mounted at
`/openxref/<project>/`. The proxy mapping is configured with:

```text
-Dopenxref.projects="xnu=http://127.0.0.1:7891;other=http://127.0.0.1:7892"
```

`/openxref/` lists all configured projects and fetches each project's stats.
`/openxref/xnu/api/v1/...` is the xnu project API; old
`/openxref/?path=...` or `?q=...` links migrate only through the explicit
`-Dopenxref.legacyProject=xnu` mapping; otherwise the picker is shown.

Build the web bundle for a project (the base must match its public path):

```bash
cd web
npm run build:project -- /openxref/xnu/
```

`npm run build` is the standalone root build (base `/`), served directly by
`xref serve --static-dir` without Tomcat; verify it with
`npm run test:build-base`. `npm run build:openxref` remains the single-context
`/openxref/` build used by the hermetic tests.

The Rust server remains prefix-agnostic: the proxy strips
`/openxref/<project>` before forwarding. Old deep links are migrated only when
`-Dopenxref.legacyProject=xnu` is set; otherwise `/openxref/?path=...` shows
the project picker instead of guessing by mapping order.

## First install

1. Upload the binary, web build and WAR (see the release bundle).
2. Create the source symlink, never copy or modify xnu:
   `ln -sfn ~/decompile/xnu ~/openxref/src/xnu`
3. Build the index: `deploy/cloud/index-xnu.sh`
4. Start the server: `deploy/cloud/start.sh`
5. Copy `openxref.war` to Tomcat `webapps/`; wait for auto-deploy.

## Updates

The server has no GitHub access and no Rust toolchain. Build locally with
the static musl target, then upload the new `xref` binary, `web/`, and, if changed,
`openxref.war`; refresh the index and restart the server. Keep the previous
binary until the new index has published `CURRENT`.

## Threading

File parsing is parallel through Rayon. The SQLite writer and the reference
resolver are serial. `RAYON_NUM_THREADS` is the only thread knob; the index
script defaults to 4 on the shared XNU host (override only with measurements).

## Build provenance and verification

Every artifact should be attributable to a source commit without trusting a
hand-written note:

```bash
# Rust binary: package version, full source commit, dirty/unknown, format
bin/xref build-info

# Reproducible release build on the build machine (captures git identity once)
deploy/build-release.sh

# HTTP backend identity and compatibility
curl -fsS http://127.0.0.1:7891/api/v1/stats | python3 -m json.tool | grep -A5 '"build"'

# Binary and web content hashes + index generation/format
OPENXREF_PROJECT=xnu OPENXREF_PORT=7891 deploy/cloud/write-manifest.sh
cat deploy/artifact-manifest.json
```

Run one manifest per deployed project: `OPENXREF_PROJECT` selects the identity
and default `index/<project>` directory; `OPENXREF_WEB`, `OPENXREF_BIN`,
`OPENXREF_INDEX_DIR`, `OPENXREF_PORT`, `OPENXREF_PIDFILE` and
`OPENXREF_MANIFEST` override the paths/ports when a project does not use the
`xnu` defaults. The JSON includes the `project` field; never use one manifest
as evidence for a different corpus.

`write-manifest.sh` fails on incompatible index format, `CURRENT` != live
`snapshot_id`, or binary/live commit/version mismatch. It records
`source_metadata_match`, `artifact_bytes_verified` (pidfile `/proc/<pid>/exe`
matches disk **and** that PID owns the listening port), `web_served_verified`
(served index/build-info/asset hashes and declared commit), plus
`running_binary`, `web_served`, `index.index_format_compatible`,
`index.builder_commit_matches_binary`, `war_sha256` and
`disk_live_consistent`. `unknown`/dirty builds are never marked verified;
`war_verified=false` means the WAR hash is disk-only. A compatible index
built by a different commit is recorded, not treated as a format failure.

`build-info` derives `commit`/`dirty` only from the actual git checkout
(ignoring `OPENXREF_BUILD_COMMIT`/`OPENXREF_BUILD_DIRTY`; dirty includes
untracked files). It prints `commit: unknown` / `dirty: unknown` when the
source bundle has no git metadata and never fabricates a SHA; such binaries
are unverified and rejected by release packaging. CI builds fail if
`GITHUB_SHA` disagrees with checkout HEAD.

`write-manifest.sh` treats external git evidence as authoritative for
`source_metadata`: pass `OPENXREF_SOURCE_GIT_DIR` or
`OPENXREF_EXTERNAL_GIT_COMMIT`/`OPENXREF_EXTERNAL_GIT_DIRTY`, or place a full
40-hex commit in `deploy/SOURCE_COMMIT` plus `false` in `deploy/SOURCE_DIRTY`.
`source_metadata.match` requires external/binary/live commits consistent and
all dirty flags `false`; the manifest records `external_git_commit`,
`external_git_dirty`, `source_file_matches_external` and `external_clean`.
The web bundle exposes
`<html data-openxref-build="...">`, a `meta[name=openxref-build]` tag, and the
`build <id>` suffix in the stats line. Index `manifest.json` records a
`builder` object (version/commit/dirty/index_format), separate from the
source tree revision.

The artifact manifest may legitimately contain different source commits for
the Rust binary and the web bundle; verify that the index format is
compatible and smoke-test each component rather than treating a mixed
version as a single-commit release.

## Read-only source

`xref index` opens source files for reading only and writes its content
packs, facts cache, SQLite database and trigram segments under `-o`. The
source symlink is only an input path. Verify with `git -C ~/decompile/xnu
status --short` after indexing.
