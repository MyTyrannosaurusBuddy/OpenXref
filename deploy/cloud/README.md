# OpenXref on the compute cloud

Paths used on `10.227.192.155`:

```
~/openxref/
  bin/xref                 static x86_64-linux-musl binary
  web/                     Vite build with base=/openxref/
  src/xnu -> ~/decompile/xnu   read-only source tree (symlink)
  index/xnu/               index snapshots; CURRENT is the published one
  logs/                    index and serve logs
  run/                     pid files
  deploy/                  uploaded source bundle / WAR
```

The public URL is `https://competitor-opengrok.x-ringtek1.com/openxref/`.
`openresty` forwards the path to Tomcat on 8080; `openxref.war` is a small
reverse proxy that strips `/openxref` and forwards to `127.0.0.1:7891`.

## First install

1. Upload the binary, web build and WAR (see the release bundle).
2. Create the source symlink, never copy or modify xnu:
   `ln -sfn ~/decompile/xnu ~/openxref/src/xnu`
3. Build the index: `deploy/cloud/index-xnu.sh`
4. Start the server: `deploy/cloud/start.sh`
5. Copy `openxref.war` to Tomcat `webapps/`; wait for auto-deploy.

## Updates

The server has no GitHub access and no Rust toolchain. Build locally (WSL
musl target), then upload the new `xref` binary, `web/`, and, if changed,
`openxref.war`; refresh the index and restart the server. Keep the previous
binary until the new index has published `CURRENT`.

## Threading

File parsing is parallel through Rayon. The SQLite writer and the reference
resolver are serial. `RAYON_NUM_THREADS` is the only thread knob; the index
script defaults to 128 on this 256-core host.

## Read-only source

`xref index` opens source files for reading only and writes its content
packs, facts cache, SQLite database and trigram segments under `-o`. The
source symlink is only an input path. Verify with `git -C ~/decompile/xnu
status --short` after indexing.
