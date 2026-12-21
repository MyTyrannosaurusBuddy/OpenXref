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
- file history panel (#75): explicit `File history` button in the filebar fetches `/api/v1/file/history` on demand with the rendered path + pinned snapshot; loading/empty/complete/partial (`complete=false`, not paginated; partial wording derived from `truncated`/`incomplete_reasons`/`shallow` so shallow-clone and other reasons never claim a scan cap)/typed 409 unavailable/snapshot-mismatch/generic failure states are distinct and never replace the readable file view; recorded commit, entry commit/parents/subject/author/times, result range and literal-path rename boundary are shown; history panel uses an independent request token (opening/closing does not bump `viewEpoch` or invalidate in-flight file/xref/refs), delayed responses cannot overwrite another path/closed panel/Back restoration, and missing `file_history` capability keeps the file readable without a request.
- `file-history-real.e2e.ts` (run by `npm run test:ui:real` / CI package job, not by hermetic `npm run test:ui`): spawns the real `xref` binary against a temporary Git repo with a unicode+space filename, builds pinned generations A/B (two commits, working tree at commit 2), compares old-pin browser panel fields item-by-item with the real HTTP `/api/v1/file/history` response, verifies commit 2/gen B entries do not leak into old pin A, and exercises delayed real HTTP response races across another path, closed panel and Back to the original fixed URL.
- file blame panel (#79): explicit `File blame` button in the filebar sends one on-demand `GET /api/v1/file/blame` with exactly `snapshot_id`/`path`/`start_line`/`end_line` from the rendered path + pinned snapshot + loaded line window (1-based closed, at most 200 lines; the file API's trailing empty split entry for a final newline is not requested as a Git line; no full-file scan, budget params, cursor or fabricated pagination); panel explains loaded window vs fetched range, shows ordered snapshot line number/commit/source path/original line as text only (no links or source/author/commit-message payload), and distinguishes loading, complete, shallow partial, output/time-cap partial (can coexist, returned lines kept), snapshot mismatch, unavailable (409 repository/revision/object/config), 400/404/500 and capability-unavailable states without replacing the readable file; own `fileBlameToken` + captured epoch/path/pin/loaded range checks (opening/closing never bumps `viewEpoch`/`detailEpoch`), stale path/range/pin/closed-panel/Back responses are dropped, invalid loaded range or false `file_blame` capability sends no request, and existing file history/xref/symbol/link/keyboard/search behavior is preserved.
- `file-blame-real.e2e.ts` (run by `npm run test:ui:real` / CI package job): real `xref` server against temporary Git repo path `src/中文 归属 file.c`, pinned generations A/B plus unpinned C commit and dirty worktree/untracked file; compares browser rows item-by-item with same-pin real HTTP `/api/v1/file/blame` for old pin A and newer pin B, verifies commit attribution matches git blame pins and C/dirty never leaks into old A.
- file diff panel (#82): filebar `File diff` panel is gated on capabilities `features.file_diff=true` + valid `file_diff_pair` snapshot IDs + loaded file `snapshotId == pair.new_snapshot_id`; unavailable/mismatched preconditions send zero requests. Explicit click sends one `GET /api/v1/file/diff` with exactly `old_snapshot_id`/`new_snapshot_id`/`path` (encoded once, no budget/root/commit/snapshot_id), displays old→new pins/commits, ordered hunks with old/new starts/lines and per-line old/new line numbers, +/-/context/no-newline markers and plain text via `textContent` (HTML-like source stays text); distinguishes same blob, no complete hunks, complete, partial reasons (output/line/time cap vs shallow, coexisting, retained complete hunks), typed 409 titles/codes, and 400/500 without fake complete; own `fileDiffToken` + captured epochs/path/snapshot/both pins drop stale responses after file switch/close/Back/other panel, mutually exclusive with history/blame, preserves file/search/permalink behavior.
- `file-diff-real.e2e.ts` (run by `npm run test:ui:real` / CI package job): real `xref serve` enabled with `--file-diff-old-snapshot genA` (serving `genB`) against temporary Git repo path `src/中文 空格%字面 file.c`, dirty worktree/untracked; zero diff requests before click, one three-parameter request after click with fixed A/B pins, DOM hunks/line numbers/text compared item-by-item with same-pair real HTTP `/api/v1/file/diff`, `<img ...> &` source rendered as text, history/blame still work; same blob, real typed 409 unsupported change, real shallow partial (200, shallow_repository, retained hunks, not complete); unconfigured server capabilities omit pair, click sends zero diff requests and keeps file readable.

The tests are written against commit `1f2e0be` and the test harness at the commit
that adds this file. Report the actual commit with:

```powershell
git rev-parse HEAD
npm run test:ui
```
