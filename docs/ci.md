# CI workflow notes

## Workflows

- `.github/workflows/ci.yml` runs the main push/PR validation:
  - `rust (ubuntu-latest)` and `rust (windows-latest)`: pinned Rust toolchain
    1.99.1 with `cargo fmt --all -- --check`, clippy (`-D warnings`) and locked
    workspace tests;
  - `web`: Node 22 build-base checks and Playwright UI tests;
  - `proxy`: Tomcat proxy routing smoke test;
  - `package`: release CLI build, committed SCIP fixture verification, harness
    tests, API schema validation, release-gate tests and Linux package/install
    dry-run.
- `.github/workflows/ci-macos.yml` runs the same Rust fmt/clippy/test sequence
  on `macos-latest` as a separate workflow (`rust-macos` job).

## macOS runner cancellation is not a test failure

GitHub-hosted macOS runners have intermittently queued and then cancelled the
macOS job with **every step empty** (observed on #68, #64 and #55). That is a
runner-side cancellation, not a code/test failure. Because macOS is in its own
workflow, it no longer flips the main `ci` run conclusion to failure, and the
Linux/Windows/web/package results remain independently readable.

How to classify a macOS result:

- **Cancelled with no steps run** (or only setup before steps): runner-side
  cancellation; do not count it as a failing test or as verified macOS
  execution. Rerun the workflow when a macOS result is required.
- **A step ran and failed** (fmt, clippy, or cargo test with output): real
  macOS test failure and must be fixed/reviewed like any other platform.
- A green `ci` run only proves the Linux/Windows/web/package jobs; macOS is
  proven only when `ci-macos` itself completes successfully with its test step
  green. The release workflow's macOS package/install matrix remains a separate
  check.
