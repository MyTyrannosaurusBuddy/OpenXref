# OpenXref on the benchmark host

Deployment target: an internal Linux host (IP/hardware/environment details redacted), serving the xnu
source tree at:

```
https://opengrok.example.invalid/openxref/
```

The target host has no GitHub access and no Rust toolchain. The binary is
built locally with the static musl target and uploaded.

## Request path

```
browser
  -> reverse proxy (public HTTPS; host details redacted)
  -> application server :8080 (Tomcat; host details redacted)
  -> /openxref context: deploy/tomcat-proxy (small reverse-proxy servlet)
  -> 127.0.0.1:7891 (xref serve for the xnu project)
```

The servlet routes `/openxref/<project>/...` by the first path segment and
strips that prefix before forwarding, so the Rust server does not need a
base-path option. `/openxref/` is the project picker; the xnu project is
`/openxref/xnu/`. The web UI is built per project with
`npm run build:project -- /openxref/xnu/`, which sets Vite's `base` so assets
and API URLs stay under the project prefix. A standalone root deployment uses
`npm run build` (base `/`) and `xref serve --static-dir` without Tomcat.

Tomcat already has `autoDeploy=true`; dropping `openxref.war` into
`webapps/` deploys the context without touching the OpenGrok root app.

## Server layout

```
~/openxref/
  bin/xref                      static x86_64-linux-musl binary
  web/                          Vite build with base=/openxref/
  src/xnu -> ~/decompile/xnu    read-only source symlink
  index/xnu/                    index snapshots; CURRENT is published atomically
  logs/index.log, index.err     index stdout/timing
  logs/serve.log                HTTP server log
  run/index.pid, serve.pid
  deploy/                       uploaded WAR, source bundle, scripts
```

## Build the binary locally

```bash
# One-time local cross-build setup
rustup target add x86_64-unknown-linux-musl
sudo apt-get install -y musl-tools

# In the repo, with current source
cargo build --release --target x86_64-unknown-linux-musl -j 8
```

`rusqlite` is bundled and tree-sitter's C parsers compile with `musl-gcc`,
so the resulting binary has no glibc dependency. This matters because the
target-host libc/runtime may be older than the build host; verify binary compatibility.

## Build the web UI and WAR

```powershell
cd web
npm run test:build-base   # root /, /openxref/, and /openxref/xnu/ asset bases
npm run build:project -- /openxref/xnu/

# output/deploy/openxref.war (Servlet API jar copied from the server's Tomcat)
.\deploy\tomcat-proxy\build.ps1
```

Configure Tomcat with one mapping per deployed project:

```text
-Dopenxref.projects="xnu=http://127.0.0.1:7891"
-Dopenxref.legacyProject=xnu
```

Old `/openxref/?path=...` links migrate only when `legacyProject` names a real
project; otherwise `/openxref/` shows the project picker. The old
`/openxref/api/v1/...` mount is not preserved: API clients must move to
`/openxref/<project>/api/v1/...`.

## First index

The source is never copied into the output tree and is never modified. The
indexer only reads through `~/openxref/src/xnu`; all writes go to
`~/openxref/index/xnu`.

```bash
ln -sfn ~/decompile/xnu ~/openxref/src/xnu
RAYON_NUM_THREADS=<threads> bash ~/openxref/deploy/cloud/index-xnu.sh
```

The index is published only when `index/xnu/CURRENT` exists. A failed build
leaves staging data behind but does not publish a half snapshot.

## Run

```bash
bash ~/openxref/deploy/cloud/start.sh
bash ~/openxref/deploy/cloud/status.sh
bash ~/openxref/deploy/cloud/stop.sh
```

`start.sh` binds `127.0.0.1:7891`; only the Tomcat proxy exposes it.
`/api/v1/health` always uses HTTP 200: healthy returns `ready=true` with
`failed_checks=[]`; missing/unreadable generation sqlite, content packs,
configured `static-dir` files (`index.html`, `build-info.json`) or no idle
pool connection returns `status/readiness="degraded"`, `ready=false` with
`failed_checks` listing the exact failure. Disk checks use a 1-second TTL;
pool exhaustion is live. `admission` exposes process-local queue/execution
counters (`queue_entries_total`, `available_permits`, `in_flight_now`,
outcome counters) without request text or paths. Deploy checks should require
HTTP 200 + `ready=true` + empty `failed_checks`, not merely HTTP 200.
`failed_checks` prefixes are a contract for automated probes:
`connection_pool` is transient overload (back off/rate-limit; `liveness` stays
`ok` and should not trigger restart), while `snapshot_sqlite`,
`content_pack:<id>`, `static:index.html` and `static:build-info.json` are
persistent file/resource failures requiring repair or traffic removal.
Future checks follow `<category>` or `<category>:<detail>` naming.

## Current xnu deployment

Verified 2026-12-16 after deploying `0771352`:

- binary `0771352`, web `0a1c51a`, dirty `false`
- index `gen-1797388305216`, format 21, extractor 21; builder matches binary
- refs 2,203,737; symbols 404,624
- `deploy/artifact-manifest.json`: `project=xnu`, `disk_live_consistent=true`,
  `artifact_bytes_verified=true`, `web_served_verified=true`
- `war_verified=false` means only the WAR disk hash is recorded; the proxy
  routing was validated separately with two loopback mock backends
- `deploy/SOURCE_COMMIT` is the **expected backend source commit**, not a
  latest-web marker. `source_metadata` reports expected vs observed binary/live
  commits and clean flags; it matches only when the expected value is a known
  hex prefix (at least 7 chars) of both observed commits and both artifacts
  are clean. Unknown or mixed expected identities are reported, never counted
  as a match. `disk_live_consistent` additionally requires artifact bytes and
  served web to match.
- Tomcat `setenv.sh` sets
  `-Dopenxref.projects=xnu=http://127.0.0.1:7891 -Dopenxref.legacyProject=xnu`

## Threading

File parsing and extraction are parallel through Rayon. The SQLite writer
and the reference resolver are serial. `RAYON_NUM_THREADS` is the only
thread knob; choose an explicit thread limit appropriate to the target host.
The measured index run and peak RSS are recorded in `docs/performance.md`.
The 2026-12-11 first full xnu index took 197s wall with 128 Rayon threads,
peaked at about 658 MiB RSS, and produced 434,529 symbols / 2,150,402 refs.

## Source provenance and deployment manifest

Release/deploy packaging does not trust caller-supplied `OPENXREF_BUILD_COMMIT`
or `OPENXREF_BUILD_DIRTY`: `crates/xref-index/build.rs` ignores them, derives
`commit`/`dirty` from the actual git checkout (dirty includes untracked files),
fails when CI `GITHUB_SHA` disagrees with checkout HEAD, and emits
`commit=unknown`/`dirty=unknown` for a source bundle without git. A no-git
binary is unverified and cannot enter a verified release package.

Before uploading a deployment, capture the external git identity and write
both full-commit and clean-status evidence next to `SOURCE_COMMIT`:

```bash
git -C /path/to/openxref rev-parse HEAD > ~/openxref/deploy/SOURCE_COMMIT
if [ -z "$(git -C /path/to/openxref status --porcelain)" ]; then
  echo false > ~/openxref/deploy/SOURCE_DIRTY
else
  echo true > ~/openxref/deploy/SOURCE_DIRTY
fi
```

`write-manifest.sh` treats external git evidence as authoritative: it can read
a checkout via `OPENXREF_SOURCE_GIT_DIR`, explicit
`OPENXREF_EXTERNAL_GIT_COMMIT`/`OPENXREF_EXTERNAL_GIT_DIRTY`, or the
`SOURCE_COMMIT`/`SOURCE_DIRTY` files. `source_metadata.match` is true only
when the external commit is a full 40-hex SHA matching the binary and live
`build.commit`, the external dirty is `false`, binary/live dirty are `false`,
and any `SOURCE_COMMIT` marker is a prefix of the external commit. Missing or
untracked-dirty evidence is recorded as mismatch/unverified, never true.

`POST /api/v1/context` is intentionally not exposed through the public Tomcat
proxy (it returns 405); context batch is loopback/trusted-caller only.

## Updates

1. Build a new `xref` binary and `web/` with the same commands.
2. Upload them over the existing files; keep the old binary until the new
   index has published `CURRENT`.
3. Run `index-xnu.sh` (incremental when `CURRENT` already exists).
4. Restart `xref serve`; it opens the `CURRENT` generation at startup.
5. If the proxy changed, upload `openxref.war` and let Tomcat redeploy.

The full source snapshot and a git bundle are uploaded to
`~/openxref/deploy/` so the server-side deployment can be audited without
GitHub access.

## Limits

- This deployment indexes xnu only. It is not an AOSP-scale claim.
- Static source is read-only by construction: the binary has no write path
  into the source tree, and output/caches live under `~/openxref/index/xnu`.
- The server process is started with `nohup`; it does not install a system
  service (deployment account permissions are site-specific).
- After the format-22 rebuild, older retained generations in
  `index/xnu/generations` (formats 18/21) are intentionally left untouched.
  `xref gc-plan` validates every generation and therefore fails closed with
  `unsupported index format` until an operator explicitly archives/removes
  old generations; this is a retention decision, not automatic cleanup.
  Cross-format rollback requires keeping the old binary and old generation
  together (a format-22 binary rejects format-21 generations).
