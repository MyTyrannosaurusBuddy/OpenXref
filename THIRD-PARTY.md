# Third-party dependencies

OpenXref itself is licensed under Apache-2.0 (see [LICENSE](LICENSE)).
This file lists direct third-party dependencies and their upstream license
expressions. Transitive dependencies keep their own licenses; the exact locked
versions are recorded in `Cargo.lock` and `web/package-lock.json`.

## Rust crates

| Crate | License expression |
|---|---|
| anyhow | MIT OR Apache-2.0 |
| axum | MIT |
| blake3 | CC0-1.0 OR Apache-2.0 |
| clap | MIT OR Apache-2.0 |
| ignore | Unlicense OR MIT |
| memmap2 | MIT OR Apache-2.0 |
| memory-stats | MIT |
| protobuf | MIT |
| quick-xml | MIT |
| rayon | MIT OR Apache-2.0 |
| regex / regex-syntax | MIT OR Apache-2.0 |
| rusqlite (bundled SQLite) | MIT; SQLite itself is public domain |
| scip | Apache-2.0 |
| serde / serde_json | MIT OR Apache-2.0 |
| streaming-iterator | MIT OR Apache-2.0 |
| tempfile | MIT OR Apache-2.0 |
| thiserror | MIT OR Apache-2.0 |
| tokio | MIT |
| tower / tower-http | MIT |
| tree-sitter | MIT |
| tree-sitter-c / cpp / java / python / javascript / typescript / rust | MIT |
| walkdir | Unlicense OR MIT |

## Web and tooling

| Package | License expression |
|---|---|
| CodeMirror 6 (`codemirror`, `@codemirror/*`) | MIT |
| Vite | MIT |
| TypeScript | Apache-2.0 |
| Playwright (`@playwright/test`) | Apache-2.0 |

## Updating this list

When a direct dependency changes, update this table and the two lockfiles. A
full transitive inventory can be produced from `cargo metadata` and
`npm ls --all --json`; do not copy license text from an unverified source.
