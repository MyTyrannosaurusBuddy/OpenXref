# Browser regression tests

`npm run test:ui` is hermetic:

1. rebuilds `web/dist-openxref` with Vite;
2. starts `tests/serve-dist.mjs` on `127.0.0.1:4173`, serving only that build;
3. intercepts `/api/v1/*` with fixed fixture responses in `xref-nav.spec.ts`.

It does **not** contact the cloud deployment, does not use the network, and does not
disable TLS verification. The fixture snapshot is `fixture-snapshot-1`; all file,
tree, search, spans, xref and refs responses are pinned in the test file.

Coverage:

- clickable symbols → definition + references
- read-only CodeMirror
- blank/unresolved clicks make no xref requests
- truncated spans keep the point-query fallback
- includes-only truncation keeps the complete span click guard and shows a separate filebar note (never “symbols truncated”)
- slow spans A / fast file B
- slow xref/refs A / fast file B
- same-file slow/fast navigation
- xref panel remains floating while code is scrolled deep
- explicit primary identity + declaration→definition
- external target stays external
- keyboard-only search result focus/move/Enter/Escape workflow with visible focus and aria labels
- keyboard empty results, changed-query stale-result rejection, IME/editor key isolation
- keyboard Enter result focus handoff into the read-only CodeMirror viewer, visible editor outline and editor key navigation
- mouse/failed/pending-open focus ownership, slow keyboard A/B race winner focus, browser Back and explicit `Search all occurrences` query/focus restoration (including slow restore focus guard)
- directory page opt-in #38 pagination: first bounded page, keyboard/click cursor continuation, stale page ignored after directory switch, 409 snapshot conflict does not mix rows, duplicate-submit guard and failed-page retry, legacy backend fallback without capabilities
- directory Load more keyboard focus handoff (G4): slow page parks focus on a directory row instead of `<body>`, success returns focus to Load more, failed page focuses `Retry load more`, final page hands focus to the first newly loaded row before removing the button and the next `Tab` stays in the directory (not `#xref-resizer`), final pages with zero new rows or an empty directory keep focus/tab inside the directory, user-moved focus is never stolen, and a stale page after switching directories leaves the new view's focus untouched. Directory rows remain native button/Tab targets and are intentionally not merged into search-result `currentResultRows()` Arrow/Home/End/Escape navigation.
- directory pagination guards (G1/G2/G3/G5): shared cursor guard rejects repeated/looping/non-advancing cursors and missing mid-stream cursor with explicit retryable states; repeated rows are deduplicated by `path + kind` without dropping legal same-path different-kind rows; transient capabilities 500 shows explicit Retry without any unbounded legacy tree request while 404/missing feature keeps legacy path with persistent incomplete notice; rendered rows stop at the documented `DIRECTORY_ROW_LIMIT=1000` cap (overridden small in tests) with explicit limit notice and no further requests; epoch stale-page rejection, snapshot_id pinning and 409 handling remain covered by existing tests.
- snapshot-pinned file permalinks: file URLs include `snapshot_id` + path/line/char, Copy permalink updates on line navigation and preserves nested deployment base/non-ASCII paths, reload reopens the same pinned target, mismatched snapshot renders explicit unavailable state without file request/fallback, and legacy unpinned file URLs remain readable and canonicalize to the current pin.

The tests are written against commit `1f2e0be` and the test harness at the commit
that adds this file. Report the actual commit with:

```powershell
git rev-parse HEAD
npm run test:ui
```
