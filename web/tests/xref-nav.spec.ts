import { expect, test, type Page, type Route } from '@playwright/test'

const SNAPSHOT = 'fixture-snapshot-1'
const OLD_SNAPSHOT = 'fixture-snapshot-old'

const SYSTEMCALLS = `void panic(const char *msg);

void caller(void) {
    panic("x");
}
`
const DEFS = `void panic(const char *msg) { }
`
const TWO = `void slow(void) { }
void fast(void) { }
`
const INCLUDE = `#include "defs.h"
int use(void) { return 0; }
`
const MIXED_EOL = 'a\r\nb\rc\n😀x\r\nend'
const LONG = Array.from({ length: 600 }, (_, i) =>
  i === 500 ? 'void deep(void) { }' : `int line_${i};`,
).join('\n')
const HUGE = Array.from({ length: 6000 }, (_, i) =>
  i === 5200
    ? 'void late_marker(void) { }'
    : i === 100
      ? 'void early_marker(void) { }'
      : `int huge_${i};`,
).join('\n')

const hit = (
  path: string,
  line: number,
  character: number,
  text: string,
  highlight?: [number, number] | null,
) => ({
  path,
  kind: 'reference',
  text,
  start_line: line,
  start_character: character,
  end_line: line,
  end_character: character + text.trim().length,
  start_byte: 0,
  end_byte: 0,
  highlight_start: highlight?.[0] ?? null,
  highlight_end: highlight?.[1] ?? null,
})

const span = (
  name: string,
  line: number,
  character: number,
  status: 'resolved' | 'ambiguous' | 'unresolved' | 'unsupported',
  symbolId: number | null,
  role: 'definition' | 'declaration' | 'reference',
) => ({
  start_line: line,
  start_character: character,
  end_line: line,
  end_character: character + name.length,
  name,
  kind: 'function',
  role,
  status,
  symbol_id: symbolId,
  candidate_count: null,
  origins: ['l1'],
  scheme: 'l1',
  confidence: 'heuristic',
})

const location = (path: string, line: number, character: number) => ({
  path,
  start_line: line,
  start_character: character,
  end_line: line,
  end_character: character + 5,
})

const target = (
  symbolId: number,
  name: string,
  loc: ReturnType<typeof location>,
  definition: ReturnType<typeof location> | null = loc,
) => ({
  symbol_id: symbolId,
  rank: 0,
  confidence: 'heuristic',
  name,
  kind: 'function',
  role: 'definition',
  scheme: 'l1',
  raw_symbol: name,
  location: loc,
  definition,
  via: null,
  origins: ['l1'],
})

const defaultSpans = {
  snapshot_id: SNAPSHOT,
  path: 'src/systemcalls.c',
  start_line: 0,
  end_line: 6,
  complete: true,
  truncated: false,
  spans_truncated: false,
  includes_truncated: false,
  includes_skipped_invalid: 0,
  partial_reason: null,
  spans: [
    span('panic', 0, 5, 'resolved', 1, 'declaration'),
    span('panic', 3, 4, 'resolved', 1, 'reference'),
  ],
}

const defaultXref = {
  snapshot_id: SNAPSHOT,
  status: 'resolved',
  primary_symbol_id: 1,
  targets: [target(1, 'panic', location('src/defs.c', 0, 5))],
  refs_for: 1,
  refs_endpoint: '/api/v1/refs',
  via_reference: true,
  candidate_count: 1,
  candidates_truncated: false,
}

const defaultRefs = {
  snapshot_id: SNAPSHOT,
  references: [
    {
      path: 'src/systemcalls.c',
      kind: 'call',
      status: 'resolved',
      confidence: 'heuristic',
      start_line: 3,
      start_character: 4,
      end_line: 3,
      end_character: 9,
    },
  ],
  next_offset: null,
  complete: true,
}

interface MockOptions {
  spans?: typeof defaultSpans | ((url: URL) => typeof defaultSpans)
  xref?: typeof defaultXref | ((url: URL) => typeof defaultXref)
  refs?: RefsFixture | ((url: URL) => RefsFixture)
  refsFailures?: number
  refsFailOnOffset?: number
  refsFailureControl?: { enabled: boolean; remaining: number }
  fileSymbols?:
    | { symbols: Array<Record<string, unknown>>; truncated: boolean }
    | ((url: URL) => { symbols: Array<Record<string, unknown>>; truncated: boolean })
  spansDelayMs?: number
  xrefDelayMs?: number | ((url: URL) => number)
  refsDelayMs?: number
  /** Optional #130 reference-preview file window response/error per request. */
  fileWindow?:
    | { status?: number; json: Record<string, unknown> }
    | ((url: URL) => { status?: number; json: Record<string, unknown> } | null)
  fileWindowDelayMs?: number | ((url: URL) => number)
  fileWindowGate?: Promise<void> | ((url: URL) => Promise<void>)
  /** Current backend snapshot id; read per request so a test can switch it. */
  snapshotId?: () => string
  /** Optional explicit history response/error per request. */
  fileHistory?:
    | { status?: number; json: Record<string, unknown> }
    | ((url: URL) => { status?: number; json: Record<string, unknown> })
  fileHistoryDelayMs?: number
  fileHistoryGate?: Promise<void>
  fileHistoryCapability?: boolean
  /** Independent #93 fixed-snapshot directory history capability/response. */
  directoryHistoryCapability?: boolean
  directoryHistory?:
    | { status?: number; json: Record<string, unknown> }
    | ((url: URL) => { status?: number; json: Record<string, unknown> })
  /** Independent #96 fixed-snapshot paged directory history capability/response. */
  directoryHistoryPagesCapability?: boolean
  directoryHistoryPages?:
    | { status?: number; json: Record<string, unknown> }
    | ((url: URL) => { status?: number; json: Record<string, unknown> })
  directoryHistoryPagesDelayMs?: number | ((url: URL) => number)
  directoryHistoryPagesGate?:
    | Promise<void>
    | ((url: URL) => Promise<void>)
  /** Independent #124 recursive descendant directory capability/response. */
  treeDescendantCapability?: boolean
  treeDescendant?:
    | { status?: number; json: Record<string, unknown> }
    | ((url: URL) => { status?: number; json: Record<string, unknown> })
  treeDescendantDelayMs?: number | ((url: URL) => number)
  treeDescendantGate?: Promise<void> | ((url: URL) => Promise<void>)
  /** Independent #129 stored SCIP relationships capability/response. */
  relationshipsCapability?: boolean
  relationships?:
    | { status?: number; json: Record<string, unknown> }
    | ((url: URL) => { status?: number; json: Record<string, unknown> })
  relationshipsDelayMs?: number | ((url: URL) => number)
  relationshipsGate?: Promise<void> | ((url: URL) => Promise<void>)
  /** Optional opt-in #84 paged history response/error per request. */
  fileHistoryPagesCapability?: boolean
  fileHistoryPages?:
    | { status?: number; json: Record<string, unknown> }
    | ((url: URL) => { status?: number; json: Record<string, unknown> })
  fileHistoryPagesDelayMs?: number | ((url: URL) => number)
  fileHistoryPagesGate?: Promise<void> | ((url: URL) => Promise<void>)
  /** Optional explicit blame response/error per request. */
  fileBlame?:
    | { status?: number; json: Record<string, unknown> }
    | ((url: URL) => { status?: number; json: Record<string, unknown> })
  fileBlameDelayMs?: number
  fileBlameGate?: Promise<void>
  fileBlameCapability?: boolean
  /** Optional explicit fixed-pair diff response/error per request. */
  fileDiff?:
    | { status?: number; json: Record<string, unknown> }
    | ((url: URL) => { status?: number; json: Record<string, unknown> })
  fileDiffDelayMs?: number
  fileDiffGate?: Promise<void> | (() => Promise<void>)
  fileDiffCapability?: boolean
  fileDiffPair?: { old_snapshot_id: string; new_snapshot_id: string } | null
  /** Exact filename mode capability (#88). */
  fileBasenameCapability?: boolean
  fileBasename?:
    | { status?: number; json: Record<string, unknown> }
    | ((url: URL) => { status?: number; json: Record<string, unknown> })
  /** Filename-prefix mode capability (#91, independent from #88). */
  fileBasenamePrefixCapability?: boolean
  fileBasenamePrefix?:
    | { status?: number; json: Record<string, unknown> }
    | ((url: URL) => { status?: number; json: Record<string, unknown> })
  fileBasenamePrefixDelayMs?: number | ((url: URL) => number)
  fileBasenamePrefixGate?: Promise<void> | ((url: URL) => Promise<void>)
  /** Raw full-path prefix capability (#98) gated by endpoints containing
   * /api/v1/files/prefix. */
  filePathPrefixCapability?: boolean
  filePathPrefix?:
    | { status?: number; json: Record<string, unknown> }
    | ((url: URL) => { status?: number; json: Record<string, unknown> })
  filePathPrefixDelayMs?: number | ((url: URL) => number)
  filePathPrefixGate?: Promise<void> | ((url: URL) => Promise<void>)
  /** Symbol-name prefix mode (#106) is gated on both #103 and #105 features. */
  symbolNamePrefixCapability?: boolean
  /** Symbol-name substring mode (#110) is gated on both #109 and #105 features. */
  symbolNameSubstringCapability?: boolean
  symbolNameQualifiedCapability?: boolean
  symbolLocationCapability?: boolean
  symbolNamePrefix?:
    | { status?: number; json: Record<string, unknown> }
    | ((url: URL) => { status?: number; json: Record<string, unknown> })
  symbolNamePrefixDelayMs?: number | ((url: URL) => number)
  symbolNamePrefixGate?: Promise<void> | ((url: URL) => Promise<void>)
  symbolNameSubstring?:
    | { status?: number; json: Record<string, unknown> }
    | ((url: URL) => { status?: number; json: Record<string, unknown> })
  symbolNameSubstringDelayMs?: number | ((url: URL) => number)
  symbolNameSubstringGate?: Promise<void> | ((url: URL) => Promise<void>)
  symbolNameQualified?:
    | { status?: number; json: Record<string, unknown> }
    | ((url: URL) => { status?: number; json: Record<string, unknown> })
  symbolNameQualifiedDelayMs?: number | ((url: URL) => number)
  symbolNameQualifiedGate?: Promise<void> | ((url: URL) => Promise<void>)
  symbolLocation?:
    | { status?: number; json: Record<string, unknown> }
    | ((url: URL) => { status?: number; json: Record<string, unknown> })
  symbolLocationDelayMs?: number | ((url: URL) => number)
  symbolLocationGate?: Promise<void> | ((url: URL) => Promise<void>)
}

type RefsFixture = {
  snapshot_id: string
  references: (typeof defaultRefs)['references']
  next_offset: number | null
  next_cursor?: string | null
  complete: boolean
}

async function installMocks(page: Page, options: MockOptions = {}) {
  let refsFailures = options.refsFailures ?? 0
  let refsFailedOffset = false
  await page.route('**/api/v1/**', async (route) => {
    const url = new URL(route.request().url())
    const p = url.pathname.replace(/^\/openxref/, '')
    const snapshotNow = options.snapshotId?.() ?? SNAPSHOT
    const delay = async (ms: number) => {
      if (ms > 0) await new Promise((resolve) => setTimeout(resolve, ms))
    }
    if (p === '/api/v1/stats') {
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          generation: snapshotNow,
          files: 2,
          symbols: 3,
          refs: 2,
          indexed_files: 2,
          coverage: { by_origin: [], uncovered_snapshot_files: 2, skipped_scip_documents: 0 },
        },
      })
      return
    }
    if (p === '/api/v1/search') {
      const query = url.searchParams.get('q') ?? ''
      const hits =
        query === 'deep'
          ? [hit('src/long.c', 500, 5, 'void deep(void) { }')]
          : query === 'include'
            ? [hit('src/include.c', 0, 10, '#include "defs.h"')]
            : query === 'late'
              ? [hit('src/huge.c', 5200, 5, 'void late_marker(void) { }')]
              : query === 'early'
                ? [hit('src/huge.c', 100, 5, 'void early_marker(void) { }')]
                : [hit('src/systemcalls.c', 3, 4, '    panic("x");')]
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          hits,
          next_offset: null,
          complete: true,
          truncated: false,
          candidate_files: 1,
          scanned_files: 1,
          full_scan: false,
        },
      })
      return
    }
    if (p === '/api/v1/file/symbols') {
      const path = url.searchParams.get('path') ?? ''
      const custom =
        typeof options.fileSymbols === 'function'
          ? options.fileSymbols(url)
          : options.fileSymbols
      if (custom) {
        await route.fulfill({ json: { snapshot_id: snapshotNow, path, ...custom } })
        return
      }
      const symbols =
        path === 'src/systemcalls.c'
          ? [
              {
                symbol_id: 1,
                name: 'panic',
                kind: 'function',
                start_line: 0,
                start_character: 5,
                end_line: 0,
                end_character: 10,
              },
              {
                symbol_id: 4,
                name: 'local_tmp',
                kind: 'variable',
                start_line: 1,
                start_character: 4,
                end_line: 1,
                end_character: 13,
              },
              {
                symbol_id: 5,
                name: 'member_tmp',
                kind: 'field',
                start_line: 1,
                start_character: 1,
                end_line: 1,
                end_character: 10,
              },
              {
                symbol_id: 2,
                name: 'caller',
                kind: 'function',
                start_line: 2,
                start_character: 5,
                end_line: 4,
                end_character: 1,
              },
            ]
          : []
      await route.fulfill({
        json: { snapshot_id: snapshotNow, path, symbols, truncated: false },
      })
      return
    }
    if (p === '/api/v1/file') {
      const delayMs =
        typeof options.fileWindowDelayMs === 'function'
          ? options.fileWindowDelayMs(url)
          : options.fileWindowDelayMs ?? 0
      await delay(delayMs)
      if (options.fileWindowGate) {
        const gate =
          typeof options.fileWindowGate === 'function'
            ? options.fileWindowGate(url)
            : options.fileWindowGate
        await gate
      }
      const custom =
        typeof options.fileWindow === 'function'
          ? options.fileWindow(url)
          : options.fileWindow
      if (custom) {
        await route.fulfill({
          status: custom.status ?? 200,
          json: custom.json,
        })
        return
      }
      const path = url.searchParams.get('path') ?? ''
      if (path === 'src/empty.c') {
        await route.fulfill({
          json: {
            snapshot_id: snapshotNow,
            path,
            lang: 'c',
            encoding: 'utf-8-lossy',
            start_line: 0,
            end_line: 0,
            total_lines: 0,
            lines: [],
          },
        })
        return
      }
      const content =
        path === 'src/defs.c'
          ? DEFS
          : path === 'src/two.c'
            ? TWO
            : path === 'src/long.c'
              ? LONG
              : path === 'src/huge.c'
                ? HUGE
                : path === 'src/include.c'
                  ? INCLUDE
                  : path === 'src/eol.c'
                    ? MIXED_EOL
                    : path === 'README.md'
                    ? '# fixture\n'
                    : SYSTEMCALLS
      const allLines = content.split('\n')
      const startLine = Number(url.searchParams.get('start_line') ?? '0')
      const requestedEnd = Number(url.searchParams.get('end_line') ?? String(allLines.length))
      const endLine = Math.min(requestedEnd, allLines.length)
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          path,
          lang: path.endsWith('.c') ? 'c' : null,
          encoding: 'utf-8-lossy',
          start_line: startLine,
          end_line: endLine,
          total_lines: allLines.length,
          lines: allLines.slice(startLine, endLine),
        },
      })
      return
    }
    if (p === '/api/v1/symbols') {
      const name = url.searchParams.get('name') ?? ''
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          symbols: [
            {
              symbol_id: 1,
              name,
              kind: 'function',
              path: 'src/defs.c',
              role: 'definition',
              start_line: 0,
              start_character: 5,
              end_line: 0,
              end_character: 10,
            },
          ],
          next_offset: null,
          complete: true,
        },
      })
      return
    }
    if (p === '/api/v1/symbols/name-prefix') {
      const delayMs =
        typeof options.symbolNamePrefixDelayMs === 'function'
          ? options.symbolNamePrefixDelayMs(url)
          : options.symbolNamePrefixDelayMs ?? 0
      await delay(delayMs)
      if (options.symbolNamePrefixGate) {
        const gate =
          typeof options.symbolNamePrefixGate === 'function'
            ? options.symbolNamePrefixGate(url)
            : options.symbolNamePrefixGate
        await gate
      }
      const custom =
        typeof options.symbolNamePrefix === 'function'
          ? options.symbolNamePrefix(url)
          : options.symbolNamePrefix
      if (custom) {
        await route.fulfill({
          status: custom.status ?? 200,
          json: custom.json,
        })
        return
      }
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          prefix: url.searchParams.get('prefix') ?? '',
          limit: 20,
          entries: [],
          truncated: false,
        },
      })
      return
    }
    if (p === '/api/v1/symbols/name-substring') {
      const delayMs =
        typeof options.symbolNameSubstringDelayMs === 'function'
          ? options.symbolNameSubstringDelayMs(url)
          : options.symbolNameSubstringDelayMs ?? 0
      await delay(delayMs)
      if (options.symbolNameSubstringGate) {
        const gate =
          typeof options.symbolNameSubstringGate === 'function'
            ? options.symbolNameSubstringGate(url)
            : options.symbolNameSubstringGate
        await gate
      }
      const custom =
        typeof options.symbolNameSubstring === 'function'
          ? options.symbolNameSubstring(url)
          : options.symbolNameSubstring
      if (custom) {
        await route.fulfill({
          status: custom.status ?? 200,
          json: custom.json,
        })
        return
      }
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          substring: url.searchParams.get('substring') ?? '',
          limit: 20,
          entries: [],
          outcome: 'complete',
        },
      })
      return
    }
    if (p === '/api/v1/symbols/name-qualified') {
      const delayMs =
        typeof options.symbolNameQualifiedDelayMs === 'function'
          ? options.symbolNameQualifiedDelayMs(url)
          : options.symbolNameQualifiedDelayMs ?? 0
      await delay(delayMs)
      if (options.symbolNameQualifiedGate) {
        const gate =
          typeof options.symbolNameQualifiedGate === 'function'
            ? options.symbolNameQualifiedGate(url)
            : options.symbolNameQualifiedGate
        await gate
      }
      const custom =
        typeof options.symbolNameQualified === 'function'
          ? options.symbolNameQualified(url)
          : options.symbolNameQualified
      if (custom) {
        await route.fulfill({
          status: custom.status ?? 200,
          json: custom.json,
        })
        return
      }
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          container: url.searchParams.get('container') ?? '',
          name: url.searchParams.get('name') ?? '',
          limit: 20,
          entries: [],
          outcome: 'complete',
        },
      })
      return
    }
    if (p === '/api/v1/symbols/location') {
      const delayMs =
        typeof options.symbolLocationDelayMs === 'function'
          ? options.symbolLocationDelayMs(url)
          : options.symbolLocationDelayMs ?? 0
      await delay(delayMs)
      if (options.symbolLocationGate) {
        const gate =
          typeof options.symbolLocationGate === 'function'
            ? options.symbolLocationGate(url)
            : options.symbolLocationGate
        await gate
      }
      const custom =
        typeof options.symbolLocation === 'function'
          ? options.symbolLocation(url)
          : options.symbolLocation
      if (custom) {
        await route.fulfill({
          status: custom.status ?? 200,
          json: custom.json,
        })
        return
      }
      await route.fulfill({
        status: 500,
        json: {
          error: 'symbol location fixture not configured',
          code: 'internal',
        },
      })
      return
    }
    if (p === '/api/v1/files/prefix') {
      const delayMs =
        typeof options.filePathPrefixDelayMs === 'function'
          ? options.filePathPrefixDelayMs(url)
          : options.filePathPrefixDelayMs ?? 0
      await delay(delayMs)
      if (options.filePathPrefixGate) {
        const gate =
          typeof options.filePathPrefixGate === 'function'
            ? options.filePathPrefixGate(url)
            : options.filePathPrefixGate
        await gate
      }
      const custom =
        typeof options.filePathPrefix === 'function'
          ? options.filePathPrefix(url)
          : options.filePathPrefix
      if (custom) {
        await route.fulfill({
          status: custom.status ?? 200,
          json: custom.json,
        })
        return
      }
      await route.fulfill({
        json: pathPrefixResponse(
          snapshotNow,
          url.searchParams.get('prefix') ?? '',
          [],
        ),
      })
      return
    }
    if (p === '/api/v1/files/basename') {
      const custom =
        typeof options.fileBasename === 'function'
          ? options.fileBasename(url)
          : options.fileBasename
      if (custom) {
        await route.fulfill({
          status: custom.status ?? 200,
          json: custom.json,
        })
        return
      }
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          basename: url.searchParams.get('basename') ?? '',
          limit: 20,
          files: [],
          truncated: false,
        },
      })
      return
    }
    if (p === '/api/v1/files/basename-prefix') {
      const delayMs =
        typeof options.fileBasenamePrefixDelayMs === 'function'
          ? options.fileBasenamePrefixDelayMs(url)
          : options.fileBasenamePrefixDelayMs ?? 0
      await delay(delayMs)
      if (options.fileBasenamePrefixGate) {
        const gate =
          typeof options.fileBasenamePrefixGate === 'function'
            ? options.fileBasenamePrefixGate(url)
            : options.fileBasenamePrefixGate
        await gate
      }
      const custom =
        typeof options.fileBasenamePrefix === 'function'
          ? options.fileBasenamePrefix(url)
          : options.fileBasenamePrefix
      if (custom) {
        await route.fulfill({
          status: custom.status ?? 200,
          json: custom.json,
        })
        return
      }
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          prefix: url.searchParams.get('prefix') ?? '',
          limit: Number(url.searchParams.get('limit') ?? '20'),
          files: [],
          truncated: false,
        },
      })
      return
    }
    if (p === '/api/v1/files') {
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          files: [
            { path: 'src/systemcalls.c', lang: 'c', size: 120, mtime: 1 },
          ],
          next_offset: null,
          complete: true,
        },
      })
      return
    }
    if (p === '/api/v1/file/history/pages') {
      const delayMs =
        typeof options.fileHistoryPagesDelayMs === 'function'
          ? options.fileHistoryPagesDelayMs(url)
          : options.fileHistoryPagesDelayMs ?? 0
      await delay(delayMs)
      if (options.fileHistoryPagesGate) {
        const gate =
          typeof options.fileHistoryPagesGate === 'function'
            ? options.fileHistoryPagesGate(url)
            : options.fileHistoryPagesGate
        await gate
      }
      const custom =
        typeof options.fileHistoryPages === 'function'
          ? options.fileHistoryPages(url)
          : options.fileHistoryPages
      if (custom) {
        await route.fulfill({ status: custom.status ?? 200, json: custom.json })
        return
      }
      await route.fulfill({
        status: 500,
        json: { error: 'history pages fixture not configured', code: 'internal' },
      })
      return
    }
    if (p === '/api/v1/file/history') {
      const delayMs = options.fileHistoryDelayMs ?? 0
      await delay(delayMs)
      if (options.fileHistoryGate) await options.fileHistoryGate
      const path = url.searchParams.get('path') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? snapshotNow
      const custom =
        typeof options.fileHistory === 'function'
          ? options.fileHistory(url)
          : options.fileHistory
      if (custom) {
        await route.fulfill({ status: custom.status ?? 200, json: custom.json })
        return
      }
      await route.fulfill({
        json: {
          snapshot_id: snapshot,
          recorded_commit: 'commit-recorded-1',
          path,
          limit: 20,
          max_commits_scanned: 256,
          max_output_bytes: 262144,
          entries: [
            {
              commit: 'commit-recorded-1',
              parents: [],
              author_name: 'Fixture Author',
              author_email: 'fixture@example.test',
              author_time: 1700000001,
              committer_time: 1700000002,
              subject: 'Initial fixture history',
            },
          ],
          commits_scanned: 1,
          output_bytes: 128,
          complete: true,
          truncated: false,
          shallow: false,
          renames_followed: false,
          rename_boundary_note:
            'file history is for this literal repo-relative path only; renames are not followed, so earlier commits may exist under a different path',
          incomplete_reasons: [],
        },
      })
      return
    }
    if (p === '/api/v1/file/blame') {
      const delayMs = options.fileBlameDelayMs ?? 0
      await delay(delayMs)
      if (options.fileBlameGate) await options.fileBlameGate
      const path = url.searchParams.get('path') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? snapshotNow
      const startLine = Number(url.searchParams.get('start_line') ?? '1')
      const endLine = Number(url.searchParams.get('end_line') ?? String(startLine))
      const custom =
        typeof options.fileBlame === 'function'
          ? options.fileBlame(url)
          : options.fileBlame
      if (custom) {
        await route.fulfill({ status: custom.status ?? 200, json: custom.json })
        return
      }
      const lines = []
      const last = Math.min(endLine, startLine + 7)
      for (let line = startLine; line <= last; line += 1) {
        lines.push({
          line_number: line,
          commit: line % 2 === 0 ? 'b'.repeat(40) : 'a'.repeat(40),
          source_path: path,
          original_line: line,
        })
      }
      await route.fulfill({
        json: {
          snapshot_id: snapshot,
          recorded_commit: 'a'.repeat(40),
          path,
          start_line: startLine,
          end_line: endLine,
          max_lines: 200,
          max_output_bytes: 262144,
          timeout_ms: 5000,
          lines,
          output_bytes: 512,
          complete: true,
          truncated: false,
          shallow: false,
          moves_copies_followed: false,
          attribution_note:
            'default git blame semantics for the pinned commit and literal path; no -M/-C move/copy detection; porcelain commit, filename and original line are returned verbatim',
          incomplete_reasons: [],
        },
      })
      return
    }
    if (p === '/api/v1/file/diff') {
      const delayMs = options.fileDiffDelayMs ?? 0
      await delay(delayMs)
      if (options.fileDiffGate) {
        const gate =
          typeof options.fileDiffGate === 'function'
            ? options.fileDiffGate()
            : options.fileDiffGate
        await gate
      }
      const oldPin = url.searchParams.get('old_snapshot_id') ?? ''
      const newPin = url.searchParams.get('new_snapshot_id') ?? ''
      const path = url.searchParams.get('path') ?? ''
      const custom =
        typeof options.fileDiff === 'function' ? options.fileDiff(url) : options.fileDiff
      if (custom) {
        await route.fulfill({ status: custom.status ?? 200, json: custom.json })
        return
      }
      await route.fulfill({
        json: {
          old_snapshot_id: oldPin,
          new_snapshot_id: newPin,
          path,
          old_commit: 'a'.repeat(40),
          new_commit: 'b'.repeat(40),
          old_blob: '1'.repeat(40),
          new_blob: '2'.repeat(40),
          same_blob: false,
          context_lines: 3,
          max_output_bytes: 262144,
          max_lines: 2000,
          timeout_ms: 5000,
          hunks: [
            {
              old_start: 1,
              old_lines: 2,
              new_start: 1,
              new_lines: 2,
              header: '@@ -1,2 +1,2 @@',
              lines: [
                { kind: 'context', old_line: 1, new_line: 1, text: 'line one' },
                { kind: 'deletion', old_line: 2, new_line: null, text: 'old two' },
                { kind: 'addition', old_line: null, new_line: 2, text: 'new two' },
              ],
            },
          ],
          output_bytes: 128,
          line_count: 3,
          complete: true,
          truncated: false,
          shallow: false,
          diff_note: 'fixed server-side single-file text diff',
          incomplete_reasons: [],
        },
      })
      return
    }
    if (p === '/api/v1/capabilities') {
      const diffPair = options.fileDiffPair ?? null
      const diffEnabled = options.fileDiffCapability ?? diffPair !== null
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          endpoints: [
            '/api/v1/capabilities',
            '/api/v1/stats',
            '/api/v1/files',
            ...(options.filePathPrefixCapability === true
              ? ['/api/v1/files/prefix']
              : []),
            ...(options.symbolNamePrefixCapability === true
              ? ['/api/v1/symbols/name-prefix']
              : []),
            ...(options.symbolNameSubstringCapability === true
              ? ['/api/v1/symbols/name-substring']
              : []),
            ...(options.symbolNameQualifiedCapability === true
              ? ['/api/v1/symbols/name-qualified']
              : []),
            ...(options.symbolLocationCapability === true
              ? ['/api/v1/symbols/location']
              : []),
            ...(options.treeDescendantCapability === true
              ? ['/api/v1/tree/descendants']
              : []),
            ...(options.relationshipsCapability === true
              ? ['/api/v1/relationships']
              : []),
          ],
          limits: { tree_page_size_max: 500 },
          features: {
            tree_direct_children_pagination: true,
            ...(options.relationshipsCapability === true
              ? { relationships: true }
              : {}),
            ...(options.fileHistoryCapability === false ? {} : { file_history: true }),
            ...(options.directoryHistoryCapability === false
              ? {}
              : { directory_history: true }),
            ...(options.directoryHistoryPagesCapability === true
              ? { directory_history_pages: true }
              : {}),
            ...(options.treeDescendantCapability === true
              ? { tree_descendant_top_k: true }
              : {}),
            ...(options.fileHistoryPagesCapability === true
              ? { file_history_pages: true }
              : {}),
            ...(options.fileBlameCapability === false ? {} : { file_blame: true }),
            file_diff: diffEnabled,
            file_basename_top_k: options.fileBasenameCapability === true,
            file_basename_prefix_top_k:
              options.fileBasenamePrefixCapability === true,
            symbol_name_prefix_top_k:
              options.symbolNamePrefixCapability === true,
            symbol_name_substring_top_k:
              options.symbolNameSubstringCapability === true,
            symbol_name_qualified_top_k:
              options.symbolNameQualifiedCapability === true,
            symbol_location_by_id: options.symbolLocationCapability === true,
          },
          ...(diffPair ? { file_diff_pair: diffPair } : {}),
        },
      })
      return
    }
    if (p === '/api/v1/directory/history/pages') {
      const delayMs =
        typeof options.directoryHistoryPagesDelayMs === 'function'
          ? options.directoryHistoryPagesDelayMs(url)
          : options.directoryHistoryPagesDelayMs ?? 0
      await delay(delayMs)
      if (options.directoryHistoryPagesGate) {
        const gate =
          typeof options.directoryHistoryPagesGate === 'function'
            ? options.directoryHistoryPagesGate(url)
            : options.directoryHistoryPagesGate
        await gate
      }
      const custom =
        typeof options.directoryHistoryPages === 'function'
          ? options.directoryHistoryPages(url)
          : options.directoryHistoryPages
      if (custom) {
        await route.fulfill({ status: custom.status ?? 200, json: custom.json })
        return
      }
      const path = url.searchParams.get('path') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? snapshotNow
      await route.fulfill({
        json: {
          snapshot_id: snapshot,
          recorded_commit: 'commit-recorded-1',
          path,
          page_size: 20,
          max_commits_scanned: 256,
          max_output_bytes: 262144,
          entries: [],
          commits_scanned: 0,
          output_bytes: 0,
          has_next: false,
          range_exhausted: true,
          complete: true,
          truncated: false,
          shallow: false,
          renames_followed: false,
          rename_boundary_note:
            'directory history is for this literal repo-relative directory path only; directory renames are not followed',
          incomplete_reasons: [],
          next_page_token: null,
        },
      })
      return
    }
    if (p === '/api/v1/directory/history') {
      const path = url.searchParams.get('path') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? snapshotNow
      const custom =
        typeof options.directoryHistory === 'function'
          ? options.directoryHistory(url)
          : options.directoryHistory
      if (custom) {
        await route.fulfill({ status: custom.status ?? 200, json: custom.json })
        return
      }
      await route.fulfill({
        json: {
          snapshot_id: snapshot,
          recorded_commit: 'commit-recorded-1',
          path,
          max_commits_scanned: 256,
          max_output_bytes: 262144,
          entries: [],
          commits_scanned: 0,
          output_bytes: 0,
          has_next: false,
          range_exhausted: true,
          complete: true,
          truncated: false,
          shallow: false,
          renames_followed: false,
          rename_boundary_note:
            'directory history is for this literal repo-relative directory path only; directory renames are not followed',
          incomplete_reasons: [],
        },
      })
      return
    }
    if (p === '/api/v1/tree/descendants') {
      const delayMs =
        typeof options.treeDescendantDelayMs === 'function'
          ? options.treeDescendantDelayMs(url)
          : options.treeDescendantDelayMs ?? 0
      await delay(delayMs)
      if (options.treeDescendantGate) {
        const gate =
          typeof options.treeDescendantGate === 'function'
            ? options.treeDescendantGate(url)
            : options.treeDescendantGate
        await gate
      }
      const custom =
        typeof options.treeDescendant === 'function'
          ? options.treeDescendant(url)
          : options.treeDescendant
      if (custom) {
        await route.fulfill({
          status: custom.status ?? 200,
          json: custom.json,
        })
        return
      }
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          directory: url.searchParams.get('directory') ?? '',
          limit: 20,
          entries: [],
          truncated: false,
        },
      })
      return
    }
    if (p === '/api/v1/tree') {
      const path = url.searchParams.get('path') ?? ''
      const entries =
        path === 'src'
          ? [
              { path: 'src/nested', dir: true, lang: null },
              { path: 'src/systemcalls.c', dir: false, lang: 'c', size: 120, mtime: 1764575351000 },
              { path: 'src/defs.c', dir: false, lang: 'c' },
              { path: 'src/two.c', dir: false, lang: 'c' },
              { path: 'src/long.c', dir: false, lang: 'c' },
              { path: 'src/include.c', dir: false, lang: 'c' },
            ]
          : path === 'src/nested'
            ? [{ path: 'src/nested/deep.c', dir: false, lang: 'c', size: 10, mtime: 1764575351000 }]
            : path === ''
            ? [
                { path: 'src', dir: true, lang: null },
                { path: 'README.md', dir: false, lang: 'markdown' },
              ]
            : []
      if (url.searchParams.get('limit') !== null) {
        await route.fulfill({
          json: { snapshot_id: snapshotNow, entries, complete: true, next_cursor: null },
        })
      } else {
        await route.fulfill({ json: { snapshot_id: snapshotNow, entries } })
      }
      return
    }
    if (p === '/api/v1/include') {
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          status: 'resolved',
          targets: [{ path: 'src/defs.c', line: 1, character: 1 }],
        },
      })
      return
    }
    if (p === '/api/v1/xref/spans') {
      await delay(options.spansDelayMs ?? 0)
      const requestedPath = url.searchParams.get('path') ?? ''
      const data =
        typeof options.spans === 'function'
          ? options.spans(url)
          : requestedPath === 'src/systemcalls.c'
            ? options.spans ?? defaultSpans
            : {
                snapshot_id: snapshotNow,
                path: requestedPath,
                start_line: 0,
                end_line: 0,
                complete: true,
                truncated: false,
                spans: [],
              }
      const requestStart = Number(url.searchParams.get('start_line') ?? '0')
      const requestEnd = Number(url.searchParams.get('end_line') ?? String(requestStart))
      await route.fulfill({
        json: {
          ...data,
          snapshot_id: snapshotNow,
          start_line: requestStart,
          end_line: requestEnd,
        },
      })
      return
    }
    if (p === '/api/v1/relationships') {
      const delayMs =
        typeof options.relationshipsDelayMs === 'function'
          ? options.relationshipsDelayMs(url)
          : options.relationshipsDelayMs ?? 0
      await delay(delayMs)
      if (options.relationshipsGate) {
        const gate =
          typeof options.relationshipsGate === 'function'
            ? options.relationshipsGate(url)
            : options.relationshipsGate
        await gate
      }
      const custom =
        typeof options.relationships === 'function'
          ? options.relationships(url)
          : options.relationships
      if (custom) {
        await route.fulfill({
          status: custom.status ?? 200,
          json: custom.json,
        })
        return
      }
      const symbolId = Number(url.searchParams.get('symbol_id') ?? '0')
      const direction = url.searchParams.get('direction') ?? 'outgoing'
      await route.fulfill({
        json: relationshipsResponse(symbolId, direction, []),
      })
      return
    }
    if (p === '/api/v1/xref') {
      const delayMs =
        typeof options.xrefDelayMs === 'function'
          ? options.xrefDelayMs(url)
          : options.xrefDelayMs ?? 0
      await delay(delayMs)
      const data = typeof options.xref === 'function' ? options.xref(url) : options.xref ?? defaultXref
      await route.fulfill({ json: { ...data, snapshot_id: snapshotNow } })
      return
    }
    if (p === '/api/v1/refs') {
      const offset = Number(url.searchParams.get('offset') ?? '0')
      const control = options.refsFailureControl
      if (control?.enabled && control.remaining > 0) {
        control.remaining -= 1
        await route.fulfill({ status: 500, json: { error: 'refs down' } })
        return
      }
      if (refsFailures > 0) {
        refsFailures -= 1
        await route.fulfill({ status: 500, json: { error: 'refs down' } })
        return
      }
      if (!refsFailedOffset && options.refsFailOnOffset === offset) {
        refsFailedOffset = true
        await route.fulfill({ status: 500, json: { error: 'refs page down' } })
        return
      }
      await delay(options.refsDelayMs ?? 0)
      const data = typeof options.refs === 'function' ? options.refs(url) : options.refs ?? defaultRefs
      await route.fulfill({ json: { ...data, snapshot_id: snapshotNow } })
      return
    }
    await route.fulfill({ status: 404, json: { error: `unmocked ${p}` } })
  })
}

async function openApp(page: Page) {
  await page.goto('./')
  await expect(page.locator('#stats')).toContainText('2 files')
}

async function openPanicFile(page: Page, expectSymbols = true) {
  await openApp(page)
  await page.locator('#search').fill('panic')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit').first()).toBeVisible()
  await page.locator('.hit').first().click()
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  if (expectSymbols) await expect(page.locator('.xref-symbol').first()).toBeVisible()
}

async function clickSymbol(page: Page, text: string) {
  const symbol = page.locator('.xref-symbol').filter({ hasText: text }).last()
  await symbol.scrollIntoViewIfNeeded()
  await symbol.click()
}

test('clickable symbols navigate to definition and references', async ({ page }) => {
  await installMocks(page)
  await openPanicFile(page)
  expect(await page.locator('.xref-symbol').count()).toBeGreaterThan(0)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#filebar')).toContainText('defs.c')
  await expect(page.locator('#xref')).toContainText('RESOLVED')
  await expect(page.locator('.xref-ref').first()).toBeVisible()
})

test('a partially truncated reference is visibly marked', async ({ page }) => {
  await installMocks(page, {
    refs: () => ({
      snapshot_id: SNAPSHOT,
      references: [
        {
          ...defaultRefs.references[0],
          evidence_partial: true,
          partial_reason: 'response item byte budget reached; evidence is a bounded prefix',
        },
      ],
      next_offset: null,
      next_cursor: null,
      complete: true,
    }),
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('.xref-ref-partial').first()).toContainText('byte budget')
})

test('references can page beyond the first 200 entries', async ({ page }) => {
  await installMocks(page, {
    refs: (url) => {
      const offset = Number(url.searchParams.get('offset') ?? '0')
      if (offset === 0) {
        const references = Array.from({ length: 200 }, (_, i) => ({
          ...defaultRefs.references[0],
          path: `src/ref_${i}.c`,
          start_line: i,
        }))
        return {
          snapshot_id: SNAPSHOT,
          references,
          next_offset: 200,
          complete: false,
        }
      }
      return {
        snapshot_id: SNAPSHOT,
        references: [{ ...defaultRefs.references[0], path: 'src/ref_last.c', start_line: 999 }],
        next_offset: null,
        complete: true,
      }
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('.xref-refs .xref-title')).toContainText('(200+)')
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-refs .xref-title')).toContainText('(201)')
  await expect(page.locator('.xref-refs-more')).toHaveCount(0)
  await expect(page.locator('.xref-ref-loc').last()).toContainText('src/ref_last.c')
})

test('references traverse 10,005 occurrences through keyset cursors', async ({ page }) => {
  const total = 10_005
  const pageSize = 200
  const requests: string[] = []
  await installMocks(page, {
    refs: (url) => {
      requests.push(url.search)
      const cursor = url.searchParams.get('cursor')
      const base = cursor == null ? 0 : Number(cursor.slice(1))
      const end = Math.min(base + pageSize, total)
      const references = Array.from({ length: end - base }, (_, i) => ({
        ...defaultRefs.references[0],
        path: `src/ref_${base + i}.c`,
        start_line: base + i,
      }))
      return {
        snapshot_id: SNAPSHOT,
        references,
        next_offset: null,
        next_cursor: end < total ? `c${end}` : null,
        complete: end >= total,
      }
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('.xref-refs .xref-title')).toContainText('(200+)')
  for (let i = 0; i < 60; i++) {
    const more = page.locator('.xref-refs-more')
    if ((await more.count()) === 0) break
    await more.click()
  }
  await expect(page.locator('.xref-refs .xref-title')).toContainText(`(${total})`)
  await expect(page.locator('.xref-refs-more')).toHaveCount(0)
  await expect(page.locator('.xref-ref-loc').last()).toContainText('src/ref_10004.c')
  const firstCursor = requests.findIndex((s) => s.includes('cursor='))
  expect(firstCursor).toBeGreaterThan(0)
  expect(requests.slice(firstCursor).every((s) => !s.includes('offset='))).toBe(true)
  expect(requests.some((s) => s.includes('cursor=c200'))).toBe(true)
  expect(requests.some((s) => s.includes('cursor=c10000'))).toBe(true)
})

test('a cursor loop is rejected before appending a repeated page', async ({ page }) => {
  const requests: string[] = []
  await installMocks(page, {
    refs: (url) => {
      requests.push(url.search)
      const cursor = url.searchParams.get('cursor')
      const next = cursor === 'c2' ? 'c1' : cursor === 'c1' ? 'c2' : 'c1'
      return {
        snapshot_id: SNAPSHOT,
        references: [
          {
            ...defaultRefs.references[0],
            path: `src/ref_${cursor ?? 'first'}.c`,
            start_line: cursor === 'c2' ? 600 : cursor === 'c1' ? 400 : 0,
          },
        ],
        next_offset: null,
        next_cursor: next,
        complete: false,
      }
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('.xref-refs .xref-title').last()).toContainText('(1+)')
  await expect(page.locator('.xref-refs-more').last()).toBeEnabled()
  await page.locator('.xref-refs-more').last().click()
  await expect(page.locator('.xref-refs .xref-title').last()).toContainText('(2+)')
  await expect(page.locator('.xref-refs-more').last()).toBeEnabled()
  await page.locator('.xref-refs-more').last().click()
  await expect(page.locator('.xref-refs .error').last()).toContainText('cursor protocol')
  await expect(page.locator('.xref-refs .xref-title').last()).toContainText('(2+)')
  await expect(page.locator('.xref-refs-more')).toHaveCount(0)
  expect(requests.filter((s) => s.includes('cursor=c1')).length).toBe(1)
})

test('a cursor page without a continuation does not fall back to offset zero', async ({ page }) => {
  const requests: string[] = []
  await installMocks(page, {
    refs: (url) => {
      requests.push(url.search)
      const cursor = url.searchParams.get('cursor')
      const base = cursor === 'c1' ? 200 : 0
      return {
        snapshot_id: SNAPSHOT,
        references: Array.from({ length: 200 }, (_, i) => ({
          ...defaultRefs.references[0],
          path: `src/ref_${base + i}.c`,
          start_line: base + i,
        })),
        next_offset: cursor === 'c1' ? 0 : null,
        next_cursor: cursor === 'c1' ? null : 'c1',
        complete: false,
      }
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('.xref-refs .xref-title')).toContainText('(200+)')
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-refs .error')).toContainText('cursor protocol')
  await expect(page.locator('.xref-refs .xref-title')).toContainText('(200+)')
  const cursorRequests = requests.filter((s) => s.includes('cursor='))
  expect(cursorRequests).toHaveLength(1)
  expect(cursorRequests[0]).toContain('cursor=c1')
  expect(requests.slice(requests.lastIndexOf(cursorRequests[0]) + 1)).toHaveLength(0)
})

test('a failed cursor page can retry the same token before it is consumed', async ({ page }) => {
  const control = { enabled: false, remaining: 1 }
  const requests: string[] = []
  await installMocks(page, {
    refsFailureControl: control,
    refs: (url) => {
      requests.push(url.search)
      const cursor = url.searchParams.get('cursor')
      const base = cursor === 'c2' ? 400 : cursor === 'c1' ? 200 : 0
      const next = cursor === 'c2' ? null : cursor === 'c1' ? 'c2' : 'c1'
      return {
        snapshot_id: SNAPSHOT,
        references: Array.from({ length: 200 }, (_, i) => ({
          ...defaultRefs.references[0],
          path: `src/ref_${base + i}.c`,
          start_line: base + i,
        })),
        next_offset: null,
        next_cursor: next,
        complete: next == null,
      }
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('.xref-refs .xref-title')).toContainText('(200+)')
  control.enabled = true
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-refs .error')).toContainText('Loading references failed')
  await page.locator('.xref-refs-retry').click()
  await expect(page.locator('.xref-refs .xref-title')).toContainText('(400+)')
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-refs .xref-title')).toContainText('(600)')
  expect(requests.filter((s) => s.includes('cursor=c1')).length).toBe(1)
})

test('a cursor page with duplicate occurrences is rejected before append', async ({ page }) => {
  const requests: string[] = []
  await installMocks(page, {
    refs: (url) => {
      requests.push(url.search)
      const cursor = url.searchParams.get('cursor')
      if (cursor === 'c1') {
        const duplicate = {
          ...defaultRefs.references[0],
          path: 'src/duplicate.c',
          start_line: 10,
        }
        return {
          snapshot_id: SNAPSHOT,
          references: [duplicate, duplicate],
          next_offset: null,
          next_cursor: 'c2',
          complete: false,
        }
      }
      return {
        snapshot_id: SNAPSHOT,
        references: [{ ...defaultRefs.references[0], path: 'src/first.c' }],
        next_offset: null,
        next_cursor: 'c1',
        complete: false,
      }
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('.xref-refs .xref-title')).toContainText('(1+)')
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-refs .error')).toContainText('repeated an occurrence')
  await expect(page.locator('.xref-refs .xref-title')).toContainText('(1+)')
  expect(requests.some((s) => s.includes('cursor=c2'))).toBe(false)
})

test('a failed initial refs page can retry without losing the panel', async ({ page }) => {
  const control = { enabled: false, remaining: 1 }
  await installMocks(page, { refsFailureControl: control })
  await openPanicFile(page)
  control.enabled = true
  await clickSymbol(page, 'panic')
  await expect(page.locator('.xref-refs .error')).toContainText('Loading references failed')
  await expect(page.locator('.xref-refs .loading')).toHaveCount(0)
  await page.locator('.xref-refs-retry').click()
  await expect(page.locator('.xref-refs .error')).toHaveCount(0)
  await expect(page.locator('.xref-ref')).toHaveCount(1)
})

test('a failed second refs page keeps results and retries', async ({ page }) => {
  await installMocks(page, {
    refsFailOnOffset: 200,
    refs: (url) => {
      const offset = Number(url.searchParams.get('offset') ?? '0')
      if (offset === 0) {
        return {
          snapshot_id: SNAPSHOT,
          references: Array.from({ length: 200 }, (_, i) => ({
            ...defaultRefs.references[0],
            path: `src/page_${i}.c`,
          })),
          next_offset: 200,
          complete: false,
        }
      }
      return {
        snapshot_id: SNAPSHOT,
        references: [{ ...defaultRefs.references[0], path: 'src/page_last.c' }],
        next_offset: null,
        complete: true,
      }
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('.xref-ref')).toHaveCount(200)
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-refs .error')).toContainText('Loading references failed')
  await expect(page.locator('.xref-ref')).toHaveCount(200)
  await page.locator('.xref-refs-retry').click()
  await expect(page.locator('.xref-refs .error')).toHaveCount(0)
  await expect(page.locator('.xref-ref')).toHaveCount(201)
  await expect(page.locator('.xref-ref-loc').last()).toContainText('src/page_last.c')
})

test('a non-advancing refs cursor is rejected without appending', async ({ page }) => {
  await installMocks(page, {
    refs: (url) => {
      const offset = Number(url.searchParams.get('offset') ?? '0')
      if (offset === 0) {
        return {
          snapshot_id: SNAPSHOT,
          references: Array.from({ length: 200 }, (_, i) => ({
            ...defaultRefs.references[0],
            path: `src/stuck_${i}.c`,
          })),
          next_offset: 200,
          complete: false,
        }
      }
      return {
        snapshot_id: SNAPSHOT,
        references: [{ ...defaultRefs.references[0], path: 'src/stuck_next.c' }],
        next_offset: 200,
        complete: false,
      }
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('.xref-ref')).toHaveCount(200)
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-refs .error')).toContainText('pagination is inconsistent')
  await expect(page.locator('.xref-ref')).toHaveCount(200)
  await expect(page.locator('.xref-refs-retry')).toHaveCount(0)
  await expect(page.locator('.xref-refs-more')).toHaveCount(0)
})

test('resolved xref without the declared primary refuses to guess', async ({ page }) => {
  await installMocks(page, {
    xref: () => ({ ...defaultXref, primary_symbol_id: 999999 }),
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#xref')).toContainText('Primary target unavailable')
  await expect(page.locator('#xref')).toContainText('refusing to guess')
})

test('line numbers are clickable and symbols stay visually quiet', async ({ page }) => {
  await installMocks(page)
  await openPanicFile(page)
  expect(
    await page.evaluate(() => {
      const element = document.querySelector('.xref-symbol') as HTMLElement
      return getComputedStyle(element).textDecorationLine
    }),
  ).toBe('none')

  const line = page
    .locator('.cm-lineNumbers .cm-gutterElement')
    .filter({ hasText: /^2$/ })
    .first()
  await page.evaluate(() => {
    const original = Element.prototype.scrollTo
    ;(window as unknown as { __smoothScrolls: unknown[] }).__smoothScrolls = []
    Element.prototype.scrollTo = function (this: Element, ...args: unknown[]) {
      ;(window as unknown as { __smoothScrolls: unknown[] }).__smoothScrolls.push(args[0])
      return (original as (...all: unknown[]) => void).apply(this, args)
    }
  })
  await line.click()
  const url = new URL(page.url())
  expect(url.searchParams.get('path')).toBe('src/systemcalls.c')
  expect(url.searchParams.get('line')).toBe('2')
  await expect
    .poll(async () =>
      page
        .locator('.cm-activeLineGutter')
        .first()
        .evaluate((element) => getComputedStyle(element).backgroundColor),
    )
    .toBe('rgb(182, 215, 255)')
  expect(
    await page
      .locator('.cm-activeLineGutter')
      .first()
      .evaluate((element) => getComputedStyle(element).fontWeight),
  ).toBe('700')
  expect(
    await page.evaluate(() => {
      const calls = (
        window as unknown as { __smoothScrolls: Array<{ behavior?: string }> }
      ).__smoothScrolls
      return calls.some((call) => call?.behavior === 'smooth')
    }),
  ).toBe(true)
})

test('light theme keeps selection and symbols visible', async ({ page }) => {
  await installMocks(page)
  await openPanicFile(page)
  expect(await page.evaluate(() => getComputedStyle(document.body).backgroundColor)).toBe(
    'rgb(246, 248, 250)',
  )
  expect(
    await page.evaluate(() => getComputedStyle(document.querySelector('.cm-editor')!).backgroundColor),
  ).toBe('rgb(255, 255, 255)')
  expect(
    await page.evaluate(() =>
      getComputedStyle(document.documentElement).getPropertyValue('--selection').trim(),
    ),
  ).toBe('#b6d7ff')
})

test('intra-line drag and double-click keep selection visible', async ({ page }) => {
  await installMocks(page)
  await openPanicFile(page)
  const line = page.locator('.cm-line').filter({ hasText: 'void caller(void) {' }).first()
  await line.scrollIntoViewIfNeeded()
  const box = (await line.boundingBox())!
  await page.mouse.move(box.x + 4, box.y + box.height / 2)
  await page.mouse.down()
  await page.mouse.move(box.x + 70, box.y + box.height / 2, { steps: 8 })
  await page.mouse.up()
  await expect
    .poll(async () => page.evaluate(() => window.getSelection()?.toString() ?? ''))
    .not.toBe('')
  // The selection layer sits behind line backgrounds. An opaque active-line
  // background hides intra-line selection even though the selection exists.
  expect(
    await page
      .locator('.cm-activeLine')
      .evaluate((element) => getComputedStyle(element).backgroundColor),
  ).toBe('rgba(0, 0, 0, 0)')
  expect(
    await page
      .locator('.cm-selectionBackground')
      .first()
      .evaluate((element) => getComputedStyle(element).backgroundColor),
  ).toBe('rgb(182, 215, 255)')

  await page.mouse.dblclick(box.x + 12, box.y + box.height / 2)
  expect(
    (await page.evaluate(() => window.getSelection()?.toString() ?? '')).length,
  ).toBeGreaterThan(0)
})

test('source viewer is read-only but remains selectable', async ({ page }) => {
  await installMocks(page)
  await openPanicFile(page)
  const content = page.locator('.cm-content')
  const before = await content.innerText()
  await content.click()
  await page.keyboard.type('THIS_MUST_NOT_EDIT')
  expect(await content.innerText()).toBe(before)
  await expect(content).toHaveAttribute('contenteditable', 'false')
})

test('blank and unresolved clicks do not issue xref requests', async ({ page }) => {
  const spans = structuredClone(defaultSpans)
  spans.spans.push(span('msg', 0, 18, 'unresolved', null, 'declaration'))
  await installMocks(page, { spans })
  let xrefRequests = 0
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/xref?')) xrefRequests++
  })
  await openPanicFile(page)
  const before = xrefRequests
  const unresolved = page.locator('.xref-unresolved').first()
  await expect(unresolved).toBeVisible()
  await unresolved.click()
  await page.waitForTimeout(250)
  expect(xrefRequests).toBe(before)

  const blank = await page.evaluate(() => {
    const line = [...document.querySelectorAll('.cm-line')].find(
      (element) =>
        element.textContent !== null &&
        element.textContent.trim().length > 0 &&
        element.querySelector('.xref-symbol') === null,
    )
    if (!line) return null
    line.scrollIntoView({ block: 'center' })
    const rect = line.getBoundingClientRect()
    return { x: rect.left + 3, y: rect.top + rect.height / 2 }
  })
  expect(blank).not.toBeNull()
  await page.mouse.click(blank!.x, blank!.y)
  await page.waitForTimeout(250)
  expect(xrefRequests).toBe(before)
})

test('truncated spans keep the point-query fallback', async ({ page }) => {
  const spans = structuredClone(defaultSpans)
  spans.complete = false
  spans.truncated = true
  spans.spans_truncated = true
  spans.partial_reason = 'spans_budget: response byte budget reached while serializing spans'
  spans.spans = []
  await installMocks(page, { spans })
  let xrefRequests = 0
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/xref?')) xrefRequests++
  })
  await openPanicFile(page, false)
  expect(await page.locator('.xref-symbol').count()).toBe(0)
  const before = xrefRequests
  await page.locator('.cm-line').filter({ hasText: 'panic(' }).first().click({
    position: { x: 12, y: 5 },
  })
  await page.waitForTimeout(300)
  expect(xrefRequests).toBeGreaterThan(before)
})

test('includes truncation alone keeps the complete span click guard', async ({ page }) => {
  const spans = structuredClone(defaultSpans)
  spans.complete = false
  spans.truncated = true
  spans.spans_truncated = false
  spans.includes_truncated = true
  spans.partial_reason = 'includes_budget: response byte budget reached while serializing includes'
  spans.includes = []
  await installMocks(page, { spans })
  let xrefRequests = 0
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/xref?')) xrefRequests++
  })
  await openPanicFile(page)
  await expect(page.locator('#filebar')).toContainText('includes truncated')
  await expect(page.locator('#filebar')).not.toContainText('symbols truncated')
  const before = xrefRequests
  const blank = await page.evaluate(() => {
    const line = [...document.querySelectorAll('.cm-line')].find(
      (element) =>
        element.textContent !== null &&
        element.textContent.trim().length > 0 &&
        element.querySelector('.xref-symbol') === null,
    )
    if (!line) return null
    line.scrollIntoView({ block: 'center' })
    const rect = line.getBoundingClientRect()
    return { x: rect.left + 3, y: rect.top + rect.height / 2 }
  })
  expect(blank).not.toBeNull()
  await page.mouse.click(blank!.x, blank!.y)
  await page.waitForTimeout(250)
  expect(xrefRequests).toBe(before)
  await clickSymbol(page, 'panic')
  await page.waitForTimeout(300)
  expect(xrefRequests).toBeGreaterThan(before)
})

test('a partial-primary span is visible but not clickable', async ({ page }) => {
  const spans = structuredClone(defaultSpans)
  spans.truncated = true
  spans.spans = [
    {
      ...span('panic', 0, 5, 'resolved', 1, 'declaration'),
      incomplete: true,
      partial_reason: 'span evidence row budget reached',
      primary_is_final: false,
    },
  ]
  await installMocks(page, { spans })
  let xrefRequests = 0
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/xref?')) xrefRequests++
  })
  await openPanicFile(page, false)
  expect(await page.locator('.xref-symbol').count()).toBe(0)
  const before = xrefRequests
  const partial = page.locator('.xref-partial').first()
  await expect(partial).toBeVisible()
  expect(
    await partial.evaluate(
      (element) => getComputedStyle(element).textDecorationStyle,
    ),
  ).toBe('dotted')
  await partial.click()
  await expect(page.locator('#filebar')).toContainText(
    'partial evidence: span evidence row budget reached',
  )
  await page.waitForTimeout(250)
  expect(xrefRequests).toBe(before)
})

test('a complete ambiguous span stays clickable for candidate navigation', async ({ page }) => {
  const spans = structuredClone(defaultSpans)
  spans.spans = [
    {
      ...span('panic', 0, 5, 'ambiguous', 1, 'declaration'),
      candidate_count: 2,
      primary_is_final: true,
    },
  ]
  await installMocks(page, { spans })
  let xrefRequests = 0
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/xref?')) xrefRequests++
  })
  await openPanicFile(page)
  const ambiguous = page.locator('.xref-symbol.xref-ambiguous').first()
  await expect(ambiguous).toBeVisible()
  const before = xrefRequests
  await ambiguous.click()
  await page.waitForTimeout(300)
  expect(xrefRequests).toBeGreaterThan(before)
})

test('slow spans for A cannot overwrite a faster B', async ({ page }) => {
  await installMocks(page, { spansDelayMs: 1200 })
  await openApp(page)
  await page.locator('#search').fill('panic')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit').first()).toBeVisible()
  await page.locator('.hit').first().click()
  await page.locator('.tree-file', { hasText: 'README.md' }).click()
  await expect(page.locator('#filebar')).toContainText('README.md')
  await page.waitForTimeout(1500)
  await expect(page.locator('#filebar')).toContainText('README.md')
  expect(await page.locator('.xref-symbol').count()).toBe(0)
})

test('slow xref/refs for A cannot overwrite a faster B', async ({ page }) => {
  await installMocks(page, { xrefDelayMs: 1200, refsDelayMs: 1200 })
  await openPanicFile(page)
  const symbol = page.locator('.xref-symbol').filter({ hasText: 'panic' }).last()
  await symbol.click()
  await page.locator('.tree-file', { hasText: 'README.md' }).click()
  await expect(page.locator('#filebar')).toContainText('README.md')
  await page.waitForTimeout(1500)
  await expect(page.locator('#filebar')).toContainText('README.md')
  await expect(page.locator('#xref')).toContainText('Cross references appear here')
  expect(await page.locator('.xref-ref').count()).toBe(0)
})

test('same-file slow navigation cannot overwrite a faster one', async ({ page }) => {
  const twoSpans = {
    ...defaultSpans,
    path: 'src/two.c',
    spans: [
      span('slow', 0, 5, 'resolved', 10, 'definition'),
      span('fast', 1, 5, 'resolved', 11, 'definition'),
    ],
  }
  const xrefFor = (url: URL) => {
    const line = Number(url.searchParams.get('line'))
    const name = line < 1 ? 'slow' : 'fast'
    const symbolId = line < 1 ? 10 : 11
    const response = structuredClone(defaultXref)
    response.primary_symbol_id = symbolId
    response.refs_for = symbolId
    response.targets = [target(symbolId, name, location('src/two.c', line, 5))]
    return response
  }
  await installMocks(page, {
    spans: (url) =>
      url.searchParams.get('path') === 'src/two.c'
        ? twoSpans
        : { ...defaultSpans, path: 'src/systemcalls.c', spans: [] },
    xref: xrefFor,
    xrefDelayMs: (url) => (Number(url.searchParams.get('line')) < 1 ? 1200 : 0),
  })
  await openApp(page)
  await page.locator('.tree-dir', { hasText: 'src' }).click()
  await page.locator('.tree-file', { hasText: 'two.c' }).click()
  await expect(page.locator('#filebar')).toContainText('two.c')
  await clickSymbol(page, 'slow')
  await clickSymbol(page, 'fast')
  await page.waitForTimeout(1500)
  await expect(page.locator('#xref')).toContainText('fast')
})

test('xref panel stays floating while code is scrolled deep', async ({ page }) => {
  const longSpans = {
    ...defaultSpans,
    path: 'src/long.c',
    end_line: 600,
    spans: [span('deep', 500, 5, 'resolved', 20, 'definition')],
  }
  const xref = (url: URL) => {
    const response = structuredClone(defaultXref)
    response.primary_symbol_id = 20
    response.refs_for = 20
    response.targets = [
      target(20, 'deep', location('src/long.c', 500, 5)),
    ]
    return response
  }
  await installMocks(page, {
    spans: (url) =>
      url.searchParams.get('path') === 'src/long.c'
        ? longSpans
        : { ...defaultSpans, spans: [] },
    xref,
  })
  await openApp(page)
  await page.locator('#search').fill('deep')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit').first()).toBeVisible()
  await page.locator('.hit').first().click()
  await expect(page.locator('#filebar')).toContainText('long.c')
  await expect(page.locator('.xref-symbol').filter({ hasText: 'deep' })).toBeVisible()
  const scroller = page.locator('.cm-scroller')
  const dimensions = await scroller.evaluate((element) => ({
    clientHeight: element.clientHeight,
    scrollHeight: element.scrollHeight,
  }))
  expect(dimensions.scrollHeight).toBeGreaterThan(dimensions.clientHeight)
  await scroller.hover()
  await page.mouse.wheel(0, 600)
  await expect
    .poll(() => scroller.evaluate((element) => element.scrollTop))
    .toBeGreaterThan(0)
  const box = await page.locator('#xref').boundingBox()
  expect(box).not.toBeNull()
  expect(box!.y).toBeCloseTo(48, 0)
  expect(box!.height).toBeGreaterThan(500)
  await clickSymbol(page, 'deep')
  await expect(page.locator('#xref')).toContainText('deep')
  const after = await page.locator('#xref').boundingBox()
  expect(after!.y).toBeCloseTo(48, 0)
  expect(await page.evaluate(() => window.scrollY)).toBe(0)
})

test('search, file and line survive URL refresh and history', async ({ page }) => {
  await installMocks(page)
  await page.goto('./?q=panic')
  await expect(page.locator('.hit').first()).toBeVisible()
  expect(new URL(page.url()).searchParams.get('q')).toBe('panic')
  await page.locator('.hit').first().click()
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  const fileUrl = new URL(page.url())
  expect(fileUrl.searchParams.get('path')).toBe('src/systemcalls.c')
  expect(fileUrl.searchParams.get('line')).toBe('4')

  await clickSymbol(page, 'panic')
  await expect(page.locator('#filebar')).toContainText('defs.c')
  const defUrl = new URL(page.url())
  expect(defUrl.searchParams.get('path')).toBe('src/defs.c')
  expect(defUrl.searchParams.get('line')).toBe('1')
  expect(defUrl.searchParams.get('char')).toBe('6')

  await page.reload()
  await expect(page.locator('#filebar')).toContainText('defs.c')
  await expect(page.locator('#xref')).toContainText('RESOLVED')

  await page.goBack()
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.goBack()
  await expect(page.locator('.hit').first()).toBeVisible()
  expect(new URL(page.url()).searchParams.get('q')).toBe('panic')

  await page.goForward()
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
})

test('legacy unpinned file URL remains readable and canonicalizes to current pin', async ({
  page,
}) => {
  await installMocks(page)
  await page.goto('./?path=src/systemcalls.c&line=4')
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  const url = new URL(page.url())
  expect(url.searchParams.get('path')).toBe('src/systemcalls.c')
  expect(url.searchParams.get('line')).toBe('4')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  const href = await page.locator('.file-permalink').getAttribute('href')
  expect(href).not.toBeNull()
  const permalink = new URL(href!)
  expect(permalink.searchParams.get('path')).toBe('src/systemcalls.c')
  expect(permalink.searchParams.get('line')).toBe('4')
  expect(permalink.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  const line3 = page
    .locator('.cm-lineNumbers .cm-gutterElement')
    .filter({ hasText: /^3$/ })
    .first()
  await line3.click()
  await expect
    .poll(() => new URL(page.url()).searchParams.get('line'))
    .toBe('3')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  const updatedHref = new URL(
    (await page.locator('.file-permalink').getAttribute('href'))!,
  )
  expect(updatedHref.searchParams.get('path')).toBe('src/systemcalls.c')
  expect(updatedHref.searchParams.get('line')).toBe('3')
  expect(updatedHref.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
})

test('pinned snapshot permalink preserves nested base, unicode path, copy and refresh', async ({
  page,
}) => {
  await installMocks(page)
  await page.addInitScript(() => {
    ;(window as unknown as { __copiedPermalinks: string[] }).__copiedPermalinks = []
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async (text: string) => {
          ;(window as unknown as { __copiedPermalinks: string[] }).__copiedPermalinks.push(text)
        },
      },
    })
  })
  const pinned = new URL('http://127.0.0.1:4173/openxref/nested/project/')
  pinned.searchParams.set('path', 'src/中文 名.c')
  pinned.searchParams.set('line', '2')
  pinned.searchParams.set('snapshot_id', SNAPSHOT)
  await page.goto(pinned.toString())
  await expect(page.locator('#filebar')).toContainText('中文 名.c')
  await expect(page.locator('.cm-activeLineGutter').first()).toContainText('2')
  await expect(page.locator('.file-permalink')).toHaveText('Copy permalink')
  const current = new URL(page.url())
  expect(current.pathname).toBe('/openxref/nested/project/')
  expect(current.searchParams.get('path')).toBe('src/中文 名.c')
  expect(current.searchParams.get('line')).toBe('2')
  expect(current.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  const href = await page.locator('.file-permalink').getAttribute('href')
  expect(href).not.toBeNull()
  const linkUrl = new URL(href!)
  expect(linkUrl.pathname).toBe('/openxref/nested/project/')
  expect(linkUrl.searchParams.get('path')).toBe('src/中文 名.c')
  expect(linkUrl.searchParams.get('line')).toBe('2')
  expect(linkUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  await page.locator('.file-permalink').click()
  await expect(page.locator('.file-permalink-status')).toHaveText('Copied')
  const copied = await page.evaluate(
    () => (window as unknown as { __copiedPermalinks: string[] }).__copiedPermalinks,
  )
  expect(copied).toHaveLength(1)
  const copiedUrl = new URL(copied[0])
  expect(copiedUrl.pathname).toBe('/openxref/nested/project/')
  expect(copiedUrl.searchParams.get('path')).toBe('src/中文 名.c')
  expect(copiedUrl.searchParams.get('line')).toBe('2')
  expect(copiedUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  await page.reload()
  await expect(page.locator('#filebar')).toContainText('中文 名.c')
  const refreshed = new URL(page.url())
  expect(refreshed.pathname).toBe('/openxref/nested/project/')
  expect(refreshed.searchParams.get('path')).toBe('src/中文 名.c')
  expect(refreshed.searchParams.get('line')).toBe('2')
  expect(refreshed.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
})

test('pinned permalink reports unavailable snapshot instead of opening current version', async ({
  page,
}) => {
  await installMocks(page)
  const fileRequests: string[] = []
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/file?')) fileRequests.push(request.url())
  })
  const stale = new URL('http://127.0.0.1:4173/openxref/')
  stale.searchParams.set('path', 'src/systemcalls.c')
  stale.searchParams.set('line', '4')
  stale.searchParams.set('snapshot_id', 'old-snapshot-0')
  await page.goto(stale.toString())
  const unavailable = page.locator('.snapshot-unavailable')
  await expect(unavailable).toBeVisible()
  await expect(unavailable).toContainText('Pinned snapshot old-snapshot-0 is unavailable')
  await expect(unavailable).toContainText(SNAPSHOT)
  await expect(unavailable).toContainText('No fallback to the current snapshot')
  await expect(page.locator('#filebar')).toBeHidden()
  await expect(page.locator('#editor')).toBeHidden()
  await expect(page.locator('#stats')).toContainText('Pinned snapshot unavailable')
  expect(fileRequests).toHaveLength(0)
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe('old-snapshot-0')
})

test('history Back to a pinned URL after refresh never falls back to the new snapshot', async ({
  page,
}) => {
  let backendSnapshot = 'review-A'
  await installMocks(page, { snapshotId: () => backendSnapshot })
  const fileRequests: string[] = []
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/file?')) fileRequests.push(request.url())
  })
  const pinnedA = new URL('http://127.0.0.1:4173/openxref/')
  pinnedA.searchParams.set('path', 'src/systemcalls.c')
  pinnedA.searchParams.set('line', '4')
  pinnedA.searchParams.set('snapshot_id', 'review-A')
  await page.goto(pinnedA.toString())
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('.cm-activeLineGutter').first()).toContainText('4')
  expect(fileRequests.length).toBeGreaterThan(0)
  expect(
    fileRequests.every(
      (request) => new URL(request).searchParams.get('snapshot_id') === 'review-A',
    ),
  ).toBe(true)

  // A new search history entry is intentionally unpinned.
  await page.locator('#search').fill('panic')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit').first()).toBeVisible()
  expect(new URL(page.url()).searchParams.get('q')).toBe('panic')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBeNull()

  // The backend moves to review-B while the browser is reloaded on the search
  // entry; history Back then restores the old review-A pinned URL.
  backendSnapshot = 'review-B'
  await page.reload()
  await expect(page.locator('.hit').first()).toBeVisible()
  await expect(page.locator('#stats')).toContainText('review-B')
  const fileRequestsBeforeBack = fileRequests.length
  await page.goBack()

  const unavailable = page.locator('.snapshot-unavailable')
  await expect(unavailable).toBeVisible()
  await expect(unavailable).toContainText('Pinned snapshot review-A is unavailable')
  await expect(unavailable).toContainText('review-B')
  await expect(unavailable).toContainText('No fallback to the current snapshot')
  await expect(page.locator('#editor')).toBeHidden()
  await expect(page.locator('#stats')).toContainText('Pinned snapshot unavailable')
  const backUrl = new URL(page.url())
  expect(backUrl.searchParams.get('path')).toBe('src/systemcalls.c')
  expect(backUrl.searchParams.get('line')).toBe('4')
  expect(backUrl.searchParams.get('snapshot_id')).toBe('review-A')
  await page.waitForTimeout(200)
  expect(fileRequests.slice(fileRequestsBeforeBack)).toHaveLength(0)
  expect(
    fileRequests.some(
      (request) => new URL(request).searchParams.get('snapshot_id') === 'review-B',
    ),
  ).toBe(false)

  // Returning forward to the unpinned search history entry still works on B.
  await page.goForward()
  await expect(page.locator('.hit').first()).toBeVisible()
  await expect(page.locator('#stats')).toContainText('2 files')
  await expect(page.locator('#stats')).not.toContainText('Pinned snapshot unavailable')
  expect(new URL(page.url()).searchParams.get('q')).toBe('panic')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBeNull()
})

test('include paths are clickable navigation targets', async ({ page }) => {
  const includeSpans = {
    ...defaultSpans,
    path: 'src/include.c',
    spans: [],
    includes: [
      {
        start_line: 0,
        start_character: 10,
        end_line: 0,
        end_character: 16,
        target: 'defs.h',
        quoted: true,
      },
    ],
  }
  await installMocks(page, {
    spans: (url) =>
      url.searchParams.get('path') === 'src/include.c'
        ? includeSpans
        : { ...defaultSpans, path: 'src/systemcalls.c', spans: [] },
  })
  await openApp(page)
  await page.locator('#search').fill('include')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit').first()).toBeVisible()
  await page.locator('.hit').first().click()
  await expect(page.locator('#filebar')).toContainText('include.c')
  const includeLink = page.locator('.xref-include')
  await expect(includeLink).toHaveText('defs.h')
  await includeLink.click()
  await expect(page.locator('#filebar')).toContainText('defs.c')
})

test('include candidate truncation is shown, not treated as resolved', async ({ page }) => {
  const includeSpans = {
    ...defaultSpans,
    path: 'src/include.c',
    spans: [],
    includes: [
      {
        start_line: 0,
        start_character: 10,
        end_line: 0,
        end_character: 16,
        target: 'defs.h',
        quoted: true,
      },
    ],
  }
  await installMocks(page, {
    spans: (url) =>
      url.searchParams.get('path') === 'src/include.c'
        ? includeSpans
        : { ...defaultSpans, path: 'src/systemcalls.c', spans: [] },
  })
  await page.route('**/api/v1/include**', async (route) => {
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        status: 'ambiguous',
        truncated: true,
        targets: [{ path: 'src/defs.c', line: 1, character: 1 }],
      },
    })
  })
  await openApp(page)
  await page.locator('#search').fill('include')
  await page.locator('#search').press('Enter')
  await page.locator('.hit').first().click()
  await expect(page.locator('#filebar')).toContainText('include.c')
  const link = page.locator('.xref-include')
  await expect(link).toHaveText('defs.h')
  let includeRequests = 0
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/include')) includeRequests++
  })
  // CodeMirror may redraw the decoration while scrolling; dispatch a bubbling
  // click on the element so the include handler is exercised deterministically.
  await link.evaluate((element) => {
    element.dispatchEvent(
      new MouseEvent('click', { bubbles: true, cancelable: true }),
    )
  })
  await page.waitForTimeout(300)
  await expect(page.locator('#xref')).toContainText('More candidates were truncated')
  await expect(page.locator('#xref')).toContainText('Choose a target')
  expect(includeRequests).toBe(1)
})

test('search loads additional pages instead of stopping at the first cap', async ({ page }) => {
  await installMocks(page)
  await page.route('**/api/v1/search**', async (route) => {
    const url = new URL(route.request().url())
    const offset = Number(url.searchParams.get('offset') ?? '0')
    const hits =
      offset === 0
        ? [hit('README.md', 0, 2, 'first page hit')]
        : [hit('src/systemcalls.c', 3, 4, 'second page hit')]
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        hits,
        next_offset: offset === 0 ? 1 : null,
        complete: offset !== 0,
        truncated: false,
        candidate_files: 2,
        scanned_files: 2,
        full_scan: false,
      },
    })
  })
  await openApp(page)
  await page.locator('#search').fill('paged')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit')).toHaveCount(1)
  await page.locator('.search-more').click()
  await expect(page.locator('.hit')).toHaveCount(2)
  await expect(page.locator('.search-more')).toHaveCount(0)
})

test('search highlights only the server-reported match range', async ({ page }) => {
  await installMocks(page)
  await page.route('**/api/v1/search**', async (route) => {
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        hits: [
          hit('src/phrase.c', 0, 0, 'say foo bar now', [4, 11]),
          hit('src/other.c', 1, 0, 'foo bar foo', null),
        ],
        next_offset: null,
        complete: true,
        truncated: false,
        candidate_files: 2,
        scanned_files: 2,
        full_scan: false,
      },
    })
  })
  await openApp(page)
  await page.locator('#search').fill('"foo bar"')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit')).toHaveCount(2)
  await expect(page.locator('.hit').first().locator('mark')).toHaveText('foo bar')
  await expect(page.locator('.hit').nth(1).locator('mark')).toHaveCount(0)
})

test('definition and file-path search modes', async ({ page }) => {
  await installMocks(page)
  await openApp(page)
  await page.selectOption('#search-mode', 'defs')
  await page.locator('#search').fill('panic')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.symbol-hit')).toContainText('panic')
  await expect(page.locator('.symbol-hit')).toContainText('defs.c')
  expect(new URL(page.url()).searchParams.get('mode')).toBe('defs')

  await page.selectOption('#search-mode', 'file')
  await page.locator('#search').fill('kern')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.file-hit')).toContainText('systemcalls.c')
  expect(new URL(page.url()).searchParams.get('mode')).toBe('file')
})

test('filebar breadcrumb opens a directory listing with metadata', async ({ page }) => {
  await installMocks(page)
  await openPanicFile(page)
  await page.locator('#filebar .file-link', { hasText: 'src' }).click()
  await expect(page.locator('.dir-table')).toContainText('systemcalls.c')
  await expect(page.locator('.dir-row', { hasText: 'systemcalls.c' })).toContainText('120 B')
  await expect(page.locator('.dir-row', { hasText: 'systemcalls.c' })).toContainText('2025-12-01')
  await expect
    .poll(() => new URL(page.url()).searchParams.get('dir'))
    .toBe('src')
  await page.locator('.dir-row', { hasText: 'systemcalls.c' }).click()
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect
    .poll(() => new URL(page.url()).searchParams.get('path'))
    .toBe('src/systemcalls.c')
})

test('file outline lists symbols and navigates without reopening', async ({ page }) => {
  await installMocks(page)
  let outlineRequests = 0
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/file/symbols')) outlineRequests += 1
  })
  await openPanicFile(page)
  await expect(page.locator('#outline')).toBeVisible()
  expect(await page.locator('#outline').evaluate((el: HTMLDetailsElement) => el.open)).toBe(false)
  await expect(page.locator('#outline-list')).toBeHidden()
  await page.locator('#outline summary').click()
  await expect(page.locator('.outline-name', { hasText: 'caller' })).toBeVisible()
  await expect(page.locator('.outline-name', { hasText: 'local_tmp' })).toHaveCount(0)
  await expect(page.locator('.outline-name', { hasText: 'member_tmp' })).toHaveCount(0)
  await page.locator('#outline summary').click()
  await expect(page.locator('#outline-list')).toBeHidden()
  await page.locator('#outline summary').click()
  await expect(page.locator('.outline-name', { hasText: 'caller' })).toBeVisible()
  await page.locator('.outline-row', { hasText: 'caller' }).click()
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  expect(new URL(page.url()).searchParams.get('line')).toBe('3')
  expect(outlineRequests).toBe(1)
})

test('outline summary stays visible while its list scrolls', async ({ page }) => {
  const symbols = Array.from({ length: 100 }, (_, i) => ({
    symbol_id: i + 1,
    name: `sym_${i}`,
    kind: 'function',
    start_line: i,
    start_character: 0,
    end_line: i,
    end_character: 3,
  }))
  await installMocks(page, { fileSymbols: { symbols, truncated: false } })
  await openPanicFile(page)
  await page.locator('#outline summary').click()
  await expect(page.locator('.outline-row')).toHaveCount(100)
  const before = await page.locator('#outline summary').boundingBox()
  const list = page.locator('#outline-list')
  await list.evaluate((el) => {
    el.scrollTop = el.scrollHeight
  })
  expect(await list.evaluate((el) => el.scrollTop)).toBeGreaterThan(0)
  const after = await page.locator('#outline summary').boundingBox()
  expect(after?.y).toBe(before?.y)
  await page.locator('#outline summary').click()
  await expect(list).toBeHidden()
})

test('deep link to a directory listing', async ({ page }) => {
  await installMocks(page)
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-table')).toContainText('systemcalls.c')
})

test('user directory navigation after a deep link is recorded', async ({ page }) => {
  await installMocks(page)
  await page.goto('./?dir=')
  await expect(page.locator('.dir-table')).toContainText('README.md')
  await page.locator('.dir-row', { hasText: 'src' }).click()
  await expect(page.locator('.dir-table')).toContainText('systemcalls.c')
  expect(new URL(page.url()).searchParams.get('dir')).toBe('src')

  await page.reload()
  await expect(page.locator('.dir-table')).toContainText('systemcalls.c')
  expect(new URL(page.url()).searchParams.get('dir')).toBe('src')

  await page.goBack()
  await expect(page.locator('.dir-table')).toContainText('README.md')
  expect(new URL(page.url()).searchParams.get('dir')).toBe('')
  await page.goForward()
  await expect(page.locator('.dir-table')).toContainText('systemcalls.c')
})

test('a child directory clicked after a history restore is recorded', async ({ page }) => {
  await installMocks(page)
  await page.goto('./?dir=')
  await page.locator('.dir-row', { hasText: 'src' }).click()
  await expect(page.locator('.dir-table')).toContainText('systemcalls.c')

  await page.goBack()
  await expect(page.locator('.dir-table')).toContainText('README.md')
  await page.locator('.dir-row', { hasText: 'src' }).click()
  await page.locator('.dir-row', { hasText: 'nested' }).click()
  await expect(page.locator('.dir-table')).toContainText('deep.c')
  expect(new URL(page.url()).searchParams.get('dir')).toBe('src/nested')

  await page.reload()
  await expect(page.locator('.dir-table')).toContainText('deep.c')
  expect(new URL(page.url()).searchParams.get('dir')).toBe('src/nested')
})

const BIG_DIRECTORY_ENTRIES = Array.from({ length: 120 }, (_, i) =>
  i < 60
    ? { path: `big/dir_${String(i).padStart(3, '0')}`, dir: true, lang: null }
    : {
        path: `big/file_${String(i - 60).padStart(3, '0')}.c`,
        dir: false,
        lang: 'c',
        size: 10,
        mtime: 1764575351000,
      },
)

function bigDirectoryPage(url: URL) {
  const limit = Number(url.searchParams.get('limit') ?? '50')
  const cursor = url.searchParams.get('cursor')
  const start = cursor ? Number(cursor.slice(1)) : 0
  const end = Math.min(start + limit, BIG_DIRECTORY_ENTRIES.length)
  return {
    snapshot_id: SNAPSHOT,
    entries: BIG_DIRECTORY_ENTRIES.slice(start, end),
    complete: end >= BIG_DIRECTORY_ENTRIES.length,
    next_cursor: end < BIG_DIRECTORY_ENTRIES.length ? `p${end}` : null,
  }
}

test('directory page fetches one bounded page and loads more by cursor', async ({ page }) => {
  await installMocks(page)
  const treeRequests: URL[] = []
  await page.route('**/api/v1/tree**', async (route) => {
    const url = new URL(route.request().url())
    treeRequests.push(url)
    const path = url.searchParams.get('path') ?? ''
    if (path === 'big') {
      await route.fulfill({ json: bigDirectoryPage(url) })
      return
    }
    await route.fulfill({
      json: { snapshot_id: SNAPSHOT, entries: [], complete: true, next_cursor: null },
    })
  })
  await page.goto('./?dir=big')
  await expect(page.locator('.dir-row')).toHaveCount(50)
  await expect(page.locator('.dir-more')).toBeVisible()
  const pageRequests = () =>
    treeRequests.filter((url) => url.searchParams.get('path') === 'big')
  expect(pageRequests()).toHaveLength(1)
  expect(pageRequests()[0].searchParams.get('path')).toBe('big')
  expect(pageRequests()[0].searchParams.get('depth')).toBe('1')
  expect(pageRequests()[0].searchParams.get('limit')).toBe('50')
  expect(pageRequests()[0].searchParams.get('cursor')).toBeNull()
  expect(pageRequests()[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page.url()).searchParams.get('dir')).toBe('big')

  // Explicit keyboard activation advances exactly one cursor page; no
  // automatic full-directory crawl happens.
  await page.locator('.dir-more').focus()
  await expect(page.locator('.dir-more')).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(page.locator('.dir-row')).toHaveCount(100)
  await expect(page.locator('.dir-more')).toHaveText('Load more')
  await expect(page.locator('.dir-more')).toBeEnabled()
  expect(pageRequests()).toHaveLength(2)
  expect(pageRequests()[1].searchParams.get('cursor')).toBe('p50')
  expect(pageRequests()[1].searchParams.get('limit')).toBe('50')
  expect(new URL(page.url()).searchParams.get('dir')).toBe('big')
  await page.waitForTimeout(100)
  expect(pageRequests()).toHaveLength(2)

  await page.locator('.dir-more').click()
  await expect(page.locator('.dir-row')).toHaveCount(120)
  await expect(page.locator('.dir-more')).toHaveCount(0)
  expect(pageRequests()).toHaveLength(3)
  expect(pageRequests()[2].searchParams.get('cursor')).toBe('p100')
  const names = await page.locator('.dir-name').allTextContents()
  expect(names).toEqual(
    BIG_DIRECTORY_ENTRIES.map((entry) => entry.path.split('/').pop() ?? entry.path),
  )
})

test('directory pagination prevents duplicate submit and retries a failed page', async ({ page }) => {
  await installMocks(page)
  let p50Calls = 0
  let releaseSecond!: () => void
  let secondStarted!: () => void
  const secondGate = new Promise<void>((resolve) => {
    releaseSecond = resolve
  })
  const started = new Promise<void>((resolve) => {
    secondStarted = resolve
  })
  await page.route('**/api/v1/tree**', async (route) => {
    const url = new URL(route.request().url())
    const cursor = url.searchParams.get('cursor')
    if (!cursor) {
      await route.fulfill({ json: bigDirectoryPage(url) })
      return
    }
    p50Calls += 1
    if (p50Calls === 1) {
      await route.fulfill({ status: 500, json: { error: 'tree page down' } })
      return
    }
    secondStarted()
    await secondGate
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        entries: BIG_DIRECTORY_ENTRIES.slice(50),
        complete: true,
        next_cursor: null,
      },
    })
  })
  await page.goto('./?dir=big')
  await expect(page.locator('.dir-row')).toHaveCount(50)
  await page.locator('.dir-more').click()
  await expect(page.locator('.dir-more')).toHaveText('Retry load more')
  await expect(page.locator('.dir-more-error')).toContainText('tree page down')
  await expect(page.locator('.dir-row')).toHaveCount(50)
  expect(p50Calls).toBe(1)

  // Programmatic double activation while the retry is in flight must issue
  // only one request; the button is disabled synchronously.
  await page.locator('.dir-more').evaluate((el: HTMLButtonElement) => {
    el.click()
    el.click()
  })
  await started
  await expect(page.locator('.dir-more')).toBeDisabled()
  await expect(page.locator('.dir-more')).toHaveText('Loading…')
  expect(p50Calls).toBe(2)
  releaseSecond()
  await expect(page.locator('.dir-row')).toHaveCount(120)
  await expect(page.locator('.dir-more')).toHaveCount(0)
  expect(p50Calls).toBe(2)
})

test('a late directory page after switching directories cannot contaminate the new view', async ({ page }) => {
  await installMocks(page)
  let releaseOld!: () => void
  let oldStarted!: () => void
  const oldGate = new Promise<void>((resolve) => {
    releaseOld = resolve
  })
  const started = new Promise<void>((resolve) => {
    oldStarted = resolve
  })
  await page.route('**/api/v1/tree**', async (route) => {
    const url = new URL(route.request().url())
    const path = url.searchParams.get('path') ?? ''
    if (path === 'first') {
      if (url.searchParams.get('cursor') === null) {
        await route.fulfill({
          json: {
            snapshot_id: SNAPSHOT,
            entries: BIG_DIRECTORY_ENTRIES.slice(0, 50).map((entry, i) => ({
              ...entry,
              path: `first/item_${i}`,
            })),
            complete: false,
            next_cursor: 'p50',
          },
        })
      } else {
        oldStarted()
        await oldGate
        await route.fulfill({
          json: {
            snapshot_id: SNAPSHOT,
            entries: [
              { path: 'first/STALE_LATE', dir: true, lang: null },
            ],
            complete: true,
            next_cursor: null,
          },
        })
      }
      return
    }
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        entries: [
          { path: 'second', dir: true, lang: null },
          { path: 'README.md', dir: false, lang: 'markdown' },
        ],
        complete: true,
        next_cursor: null,
      },
    })
  })
  await page.goto('./?dir=first')
  await expect(page.locator('.dir-row')).toHaveCount(50)
  await page.locator('.dir-more').click()
  await started
  await page.locator('.dirbar .file-link', { hasText: 'Home' }).click()
  await expect(page.locator('.dir-row')).toHaveCount(2)
  await expect(page.locator('.dir-name', { hasText: 'second' })).toBeVisible()
  releaseOld()
  await page.waitForTimeout(150)
  await expect(page.locator('.dir-row')).toHaveCount(2)
  await expect(page.locator('.dir-table')).not.toContainText('STALE_LATE')
  expect(new URL(page.url()).searchParams.get('dir')).toBe('')
})

test('a directory cursor 409 does not append entries across snapshots', async ({ page }) => {
  await installMocks(page)
  await page.route('**/api/v1/tree**', async (route) => {
    const url = new URL(route.request().url())
    if (url.searchParams.get('cursor') === null) {
      await route.fulfill({ json: bigDirectoryPage(url) })
      return
    }
    await route.fulfill({
      status: 409,
      json: {
        error: 'tree cursor represents snapshot fixture-snapshot-1 but loaded snapshot is new-snapshot',
        code: 'snapshot_mismatch',
      },
    })
  })
  await page.goto('./?dir=big')
  await expect(page.locator('.dir-row')).toHaveCount(50)
  await page.locator('.dir-more').click()
  await expect(page.locator('#stats')).toContainText('index snapshot changed')
  await expect(page.locator('.dir-row')).toHaveCount(50)
  await expect(page.locator('.dir-more')).toBeDisabled()
  await expect(page.locator('.dir-more')).toHaveText('Reload required')
  await expect(page.locator('.dir-table')).not.toContainText('file_')
})

test('old backend without pagination capability keeps the legacy directory path', async ({ page }) => {
  await installMocks(page)
  await page.route('**/api/v1/capabilities**', async (route) => {
    await route.fulfill({ status: 404, json: { error: 'capabilities unavailable' } })
  })
  const treeRequests: URL[] = []
  await page.route('**/api/v1/tree**', async (route) => {
    const url = new URL(route.request().url())
    treeRequests.push(url)
    const path = url.searchParams.get('path') ?? ''
    const entries =
      path === 'src'
        ? [
            { path: 'src/nested', dir: true, lang: null },
            { path: 'src/systemcalls.c', dir: false, lang: 'c', size: 120, mtime: 1764575351000 },
          ]
        : [{ path: 'src', dir: true, lang: null }]
    await route.fulfill({ json: { snapshot_id: SNAPSHOT, entries } })
  })
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(2)
  await expect(page.locator('.dir-more')).toHaveCount(0)
  await expect(page.locator('.dir-legacy-note')).toContainText(
    'running in compatibility mode with an unpaginated response; results may be incomplete',
  )
  const dirRequests = treeRequests.filter(
    (url) => url.searchParams.get('path') === 'src',
  )
  expect(dirRequests).toHaveLength(1)
  expect(dirRequests[0].searchParams.get('limit')).toBeNull()
  expect(dirRequests[0].searchParams.get('cursor')).toBeNull()
  expect(treeRequests.every((url) => url.searchParams.get('limit') === null)).toBe(true)
  await page.locator('.dir-row', { hasText: 'systemcalls.c' }).click()
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
})

test('missing pagination capability field keeps the legacy path with a notice', async ({
  page,
}) => {
  await installMocks(page)
  await page.route('**/api/v1/capabilities**', async (route) => {
    await route.fulfill({ json: { snapshot_id: SNAPSHOT, limits: {} } })
  })
  const treeRequests: URL[] = []
  await page.route('**/api/v1/tree**', async (route) => {
    const url = new URL(route.request().url())
    treeRequests.push(url)
    const entries =
      url.searchParams.get('path') === 'src'
        ? [{ path: 'src/only.c', dir: false, lang: 'c' }]
        : []
    await route.fulfill({ json: { snapshot_id: SNAPSHOT, entries } })
  })
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(1)
  await expect(page.locator('.dir-legacy-note')).toContainText(
    'results may be incomplete',
  )
  await expect(page.locator('.dir-more')).toHaveCount(0)
  const dirRequests = treeRequests.filter(
    (url) => url.searchParams.get('path') === 'src',
  )
  expect(dirRequests).toHaveLength(1)
  expect(dirRequests[0].searchParams.get('limit')).toBeNull()
  expect(dirRequests[0].searchParams.get('cursor')).toBeNull()
})

test('transient capabilities failure is explicit and retryable without unbounded tree fallback', async ({
  page,
}) => {
  await installMocks(page)
  let capabilityCalls = 0
  await page.route('**/api/v1/capabilities**', async (route) => {
    capabilityCalls += 1
    if (capabilityCalls === 1) {
      await route.fulfill({ status: 500, json: { error: 'capabilities down' } })
      return
    }
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        limits: { tree_page_size_max: 500 },
        features: { tree_direct_children_pagination: true },
      },
    })
  })
  const treeRequests: URL[] = []
  await page.route('**/api/v1/tree**', async (route) => {
    const url = new URL(route.request().url())
    treeRequests.push(url)
    const entries =
      url.searchParams.get('path') === 'src'
        ? [
            { path: 'src/nested', dir: true, lang: null },
            { path: 'src/only.c', dir: false, lang: 'c' },
          ]
        : []
    await route.fulfill({
      json: { snapshot_id: SNAPSHOT, entries, complete: true, next_cursor: null },
    })
  })
  const directoryRequests = () =>
    treeRequests.filter((url) => url.searchParams.get('path') === 'src')

  await page.goto('./?dir=src')
  await expect(page.locator('.dir-capability-error')).toContainText(
    'capabilities down',
  )
  await expect(page.locator('.dir-capability-retry')).toBeVisible()
  await expect(page.locator('.dir-row')).toHaveCount(0)
  await expect(page.locator('.dir-legacy-note')).toHaveCount(0)
  expect(directoryRequests()).toHaveLength(0)

  await page.locator('.dir-capability-retry').focus()
  await page.keyboard.press('Enter')
  await expect(page.locator('.dir-row')).toHaveCount(2)
  expect(capabilityCalls).toBe(2)
  expect(directoryRequests()).toHaveLength(1)
  expect(directoryRequests()[0].searchParams.get('limit')).toBe('50')
  expect(directoryRequests()[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  await expect(page.locator('.dir-capability-error')).toHaveCount(0)
  await expect(page.locator('.dir-legacy-note')).toHaveCount(0)
})

test('directory final page with zero new rows or an empty directory keeps tab focus in the directory', async ({
  page,
}) => {
  await installMocks(page)
  await page.route('**/api/v1/tree**', async (route) => {
    const url = new URL(route.request().url())
    const path = url.searchParams.get('path') ?? ''
    const cursor = url.searchParams.get('cursor')
    if (path === 'zero') {
      if (cursor === null) {
        await route.fulfill({
          json: {
            snapshot_id: SNAPSHOT,
            entries: Array.from({ length: 50 }, (_, i) => ({
              path: `zero/item_${i}`,
              dir: true,
              lang: null,
            })),
            complete: false,
            next_cursor: 'z50',
          },
        })
      } else {
        await route.fulfill({
          json: { snapshot_id: SNAPSHOT, entries: [], complete: true, next_cursor: null },
        })
      }
      return
    }
    if (path === 'empty') {
      if (cursor === null) {
        await route.fulfill({
          json: {
            snapshot_id: SNAPSHOT,
            entries: [],
            complete: false,
            next_cursor: 'e50',
          },
        })
      } else {
        await route.fulfill({
          json: { snapshot_id: SNAPSHOT, entries: [], complete: true, next_cursor: null },
        })
      }
      return
    }
    await route.fulfill({
      json: { snapshot_id: SNAPSHOT, entries: [], complete: true, next_cursor: null },
    })
  })

  await page.goto('./?dir=zero')
  await expect(page.locator('.dir-row')).toHaveCount(50)
  await page.locator('.dir-more').focus()
  await page.keyboard.press('Enter')
  await expect(page.locator('.dir-row')).toHaveCount(50)
  await expect(page.locator('.dir-more')).toHaveCount(0)
  await expect(page.locator('.dir-row').nth(0)).toBeFocused()
  await page.keyboard.press('Tab')
  await expect(page.locator('.dir-row').nth(1)).toBeFocused()
  await expect(page.locator('#xref-resizer')).not.toBeFocused()

  await page.goto('./?dir=empty')
  await expect(page.locator('.dir-more')).toBeVisible()
  await page.locator('.dir-more').focus()
  await page.keyboard.press('Enter')
  await expect(page.locator('.dir-more')).toHaveCount(0)
  expect(
    await page.evaluate(() => {
      const active = document.activeElement
      return active === null || active === document.body || active === document.documentElement
    }),
  ).toBe(false)
  await page.keyboard.press('Tab')
  await expect(page.locator('#xref-resizer')).not.toBeFocused()
})

test('directory cursor protocol errors are explicit, retryable, and never append bad pages', async ({
  page,
}) => {
  await installMocks(page)
  const requestedCursors: (string | null)[] = []
  let p1Calls = 0
  let p2Calls = 0
  const entry = (name: string) => ({
    path: `cursors/${name}.c`,
    dir: false,
    lang: 'c',
  })
  await page.route('**/api/v1/tree**', async (route) => {
    const url = new URL(route.request().url())
    if ((url.searchParams.get('path') ?? '') !== 'cursors') {
      await route.fulfill({
        json: { snapshot_id: SNAPSHOT, entries: [], complete: true, next_cursor: null },
      })
      return
    }
    const cursor = url.searchParams.get('cursor')
    requestedCursors.push(cursor)
    if (cursor === null) {
      await route.fulfill({
        json: {
          snapshot_id: SNAPSHOT,
          entries: [entry('a'), entry('b')],
          complete: false,
          next_cursor: 'p1',
        },
      })
      return
    }
    if (cursor === 'p1') {
      p1Calls += 1
      await route.fulfill({
        json: {
          snapshot_id: SNAPSHOT,
          entries: [entry('c')],
          complete: false,
          next_cursor: p1Calls === 1 ? 'p1' : 'p2',
        },
      })
      return
    }
    p2Calls += 1
    if (p2Calls === 1) {
      // Points back to an already consumed cursor (loop).
      await route.fulfill({
        json: {
          snapshot_id: SNAPSHOT,
          entries: [entry('d')],
          complete: false,
          next_cursor: 'p1',
        },
      })
      return
    }
    if (p2Calls === 2) {
      // complete:false with no cursor must not silently stop half-way.
      await route.fulfill({
        json: {
          snapshot_id: SNAPSHOT,
          entries: [entry('d')],
          complete: false,
          next_cursor: null,
        },
      })
      return
    }
    if (p2Calls === 3) {
      // Same cursor as requested (non-advancing).
      await route.fulfill({
        json: {
          snapshot_id: SNAPSHOT,
          entries: [entry('d')],
          complete: false,
          next_cursor: 'p2',
        },
      })
      return
    }
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        entries: [entry('d')],
        complete: true,
        next_cursor: null,
      },
    })
  })
  const activateMore = async () => {
    await page.locator('.dir-more').focus()
    await page.keyboard.press('Enter')
  }
  await page.goto('./?dir=cursors')
  await expect(page.locator('.dir-row')).toHaveCount(2)

  await activateMore()
  await expect(page.locator('.dir-more')).toHaveText('Retry load more')
  await expect(page.locator('.dir-more')).toBeEnabled()
  await expect(page.locator('.dir-more-error')).toContainText('did not advance or repeated')
  await expect(page.locator('.dir-row')).toHaveCount(2)

  await page.keyboard.press('Enter')
  await expect(page.locator('.dir-row')).toHaveCount(3)
  await expect(page.locator('.dir-more')).toHaveText('Load more')
  await expect(page.locator('.dir-more')).toBeFocused()

  await page.keyboard.press('Enter')
  await expect(page.locator('.dir-more')).toHaveText('Retry load more')
  await expect(page.locator('.dir-more-error')).toContainText('did not advance or repeated')
  await expect(page.locator('.dir-row')).toHaveCount(3)

  await page.keyboard.press('Enter')
  await expect(page.locator('.dir-more')).toHaveText('Retry load more')
  await expect(page.locator('.dir-more-error')).toContainText('incomplete')
  await expect(page.locator('.dir-more')).toBeEnabled()
  await expect(page.locator('.dir-row')).toHaveCount(3)

  await page.keyboard.press('Enter')
  await expect(page.locator('.dir-more')).toHaveText('Retry load more')
  await expect(page.locator('.dir-more-error')).toContainText('did not advance or repeated')
  await expect(page.locator('.dir-row')).toHaveCount(3)

  await page.keyboard.press('Enter')
  await expect(page.locator('.dir-row')).toHaveCount(4)
  await expect(page.locator('.dir-more')).toHaveCount(0)
  expect(requestedCursors).toEqual([null, 'p1', 'p1', 'p2', 'p2', 'p2', 'p2'])
  expect(await page.locator('.dir-name').allTextContents()).toEqual([
    'a.c',
    'b.c',
    'c.c',
    'd.c',
  ])
})

test('directory appends dedupe repeated rows by path and kind', async ({ page }) => {
  await installMocks(page)
  await page.route('**/api/v1/tree**', async (route) => {
    const url = new URL(route.request().url())
    if ((url.searchParams.get('path') ?? '') !== 'dup') {
      await route.fulfill({
        json: { snapshot_id: SNAPSHOT, entries: [], complete: true, next_cursor: null },
      })
      return
    }
    const cursor = url.searchParams.get('cursor')
    if (cursor === null) {
      await route.fulfill({
        json: {
          snapshot_id: SNAPSHOT,
          entries: [
            { path: 'dup/same', dir: true, lang: null },
            { path: 'dup/same', dir: false, lang: 'c' },
            { path: 'dup/a.c', dir: false, lang: 'c' },
            { path: 'dup/a.c', dir: false, lang: 'c' },
          ],
          complete: false,
          next_cursor: 'p1',
        },
      })
      return
    }
    if (cursor === 'p1') {
      await route.fulfill({
        json: {
          snapshot_id: SNAPSHOT,
          entries: [
            { path: 'dup/a.c', dir: false, lang: 'c' },
            { path: 'dup/b.c', dir: false, lang: 'c' },
            { path: 'dup/b.c', dir: false, lang: 'c' },
          ],
          complete: false,
          next_cursor: 'p2',
        },
      })
      return
    }
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        entries: [{ path: 'dup/c.c', dir: false, lang: 'c' }],
        complete: true,
        next_cursor: null,
      },
    })
  })
  await page.goto('./?dir=dup')
  await expect(page.locator('.dir-row')).toHaveCount(3)
  await page.locator('.dir-more').focus()
  await page.keyboard.press('Enter')
  await expect(page.locator('.dir-row')).toHaveCount(4)
  await expect(page.locator('.dir-more')).toHaveText('Load more')
  await page.keyboard.press('Enter')
  await expect(page.locator('.dir-row')).toHaveCount(5)
  await expect(page.locator('.dir-more')).toHaveCount(0)
  expect(await page.locator('.dir-row .dir-name').allTextContents()).toEqual([
    'same',
    'same',
    'a.c',
    'b.c',
    'c.c',
  ])
})

test('directory row limit stops appending and explains the cap', async ({ page }) => {
  await installMocks(page)
  await page.addInitScript(() => {
    ;(window as unknown as { __OPENXREF_DIRECTORY_ROW_LIMIT__: number }).__OPENXREF_DIRECTORY_ROW_LIMIT__ = 6
  })
  const treeRequests: URL[] = []
  await page.route('**/api/v1/tree**', async (route) => {
    const url = new URL(route.request().url())
    treeRequests.push(url)
    if ((url.searchParams.get('path') ?? '') !== 'cap') {
      await route.fulfill({
        json: { snapshot_id: SNAPSHOT, entries: [], complete: true, next_cursor: null },
      })
      return
    }
    const cursor = url.searchParams.get('cursor')
    if (cursor === null) {
      await route.fulfill({
        json: {
          snapshot_id: SNAPSHOT,
          entries: Array.from({ length: 4 }, (_, i) => ({
            path: `cap/f${i}.c`,
            dir: false,
            lang: 'c',
          })),
          complete: false,
          next_cursor: 'p1',
        },
      })
      return
    }
    if (cursor === 'p1') {
      await route.fulfill({
        json: {
          snapshot_id: SNAPSHOT,
          entries: Array.from({ length: 6 }, (_, i) => ({
            path: `cap/f${i + 4}.c`,
            dir: false,
            lang: 'c',
          })),
          complete: false,
          next_cursor: 'p2',
        },
      })
      return
    }
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        entries: [{ path: 'cap/should_not_load.c', dir: false, lang: 'c' }],
        complete: true,
        next_cursor: null,
      },
    })
  })
  await page.goto('./?dir=cap')
  await expect(page.locator('.dir-row')).toHaveCount(4)
  await page.locator('.dir-more').focus()
  await page.keyboard.press('Enter')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await expect(page.locator('.dir-more')).toHaveCount(0)
  await expect(page.locator('.dir-more-cap')).toBeVisible()
  await expect(page.locator('.dir-more-cap')).toContainText('Loaded 6 entries (limit 6 reached)')
  await expect(page.locator('.dir-more-cap')).toContainText('narrow the directory or use search')
  await expect(page.locator('.dir-row').nth(4)).toBeFocused()
  await page.keyboard.press('Tab')
  await expect(page.locator('.dir-row').nth(5)).toBeFocused()
  await expect(page.locator('#xref-resizer')).not.toBeFocused()
  const dirRequests = treeRequests.filter(
    (url) => url.searchParams.get('path') === 'cap',
  )
  expect(dirRequests).toHaveLength(2)
  await page.waitForTimeout(100)
  expect(
    treeRequests.filter((url) => url.searchParams.get('path') === 'cap'),
  ).toHaveLength(2)
  await expect(page.locator('.dir-table')).not.toContainText('should_not_load')
})

test('directory load more keeps keyboard focus through slow page, retry failure, and final page', async ({
  page,
}) => {
  await installMocks(page)
  let releaseP50!: () => void
  let p50Started!: () => void
  const p50Gate = new Promise<void>((resolve) => {
    releaseP50 = resolve
  })
  const p50StartedGate = new Promise<void>((resolve) => {
    p50Started = resolve
  })
  let p100Calls = 0
  await page.route('**/api/v1/tree**', async (route) => {
    const url = new URL(route.request().url())
    const path = url.searchParams.get('path') ?? ''
    if (path !== 'big') {
      await route.fulfill({
        json: { snapshot_id: SNAPSHOT, entries: [], complete: true, next_cursor: null },
      })
      return
    }
    const cursor = url.searchParams.get('cursor')
    if (cursor === 'p50') {
      p50Started()
      await p50Gate
      await route.fulfill({ json: bigDirectoryPage(url) })
      return
    }
    if (cursor === 'p100') {
      p100Calls += 1
      if (p100Calls === 1) {
        await route.fulfill({ status: 500, json: { error: 'final page failed' } })
        return
      }
      await route.fulfill({ json: bigDirectoryPage(url) })
      return
    }
    await route.fulfill({ json: bigDirectoryPage(url) })
  })
  await page.goto('./?dir=big')
  await expect(page.locator('.dir-row')).toHaveCount(50)
  await page.locator('.dir-more').focus()
  await page.keyboard.press('Enter')
  await p50StartedGate
  await expect(page.locator('.dir-more')).toBeDisabled()
  await expect(page.locator('.dir-more')).toHaveText('Loading…')
  // Disabling the focused button must not drop focus to <body>: focus is
  // parked on an operable directory row while the slow page is in flight.
  const during = await page.evaluate(() => {
    const active = document.activeElement as HTMLElement | null
    return {
      tag: active?.tagName ?? null,
      className: active?.className ?? '',
      inTable: !!active?.closest('.dir-table'),
      isNeutral: active === null || active === document.body || active === document.documentElement,
    }
  })
  expect(during.isNeutral).toBe(false)
  expect(during.inTable).toBe(true)
  expect(during.tag).toBe('BUTTON')
  expect(during.className).toContain('dir-row')

  releaseP50()
  await expect(page.locator('.dir-row')).toHaveCount(100)
  await expect(page.locator('.dir-more')).toBeEnabled()
  await expect(page.locator('.dir-more')).toHaveText('Load more')
  await expect(page.locator('.dir-more')).toBeFocused()

  // Failed final page: Retry load more gets focus back so keyboard users can
  // retry immediately.
  await page.keyboard.press('Enter')
  await expect(page.locator('.dir-row')).toHaveCount(100)
  await expect(page.locator('.dir-more')).toHaveText('Retry load more')
  await expect(page.locator('.dir-more-error')).toContainText('final page failed')
  await expect(page.locator('.dir-more')).toBeEnabled()
  await expect(page.locator('.dir-more')).toBeFocused()

  // Retry reaches the final page; focus hands off to the first newly loaded
  // row before the Load more button is removed.
  await page.keyboard.press('Enter')
  await expect(page.locator('.dir-row')).toHaveCount(120)
  await expect(page.locator('.dir-more')).toHaveCount(0)
  await expect(page.locator('.dir-row').nth(100)).toBeFocused()
  expect(
    await page.evaluate(() => {
      const active = document.activeElement
      return active === null || active === document.body || active === document.documentElement
    }),
  ).toBe(false)
  await page.keyboard.press('Tab')
  await expect(page.locator('.dir-row').nth(101)).toBeFocused()
  await expect(page.locator('#xref-resizer')).not.toBeFocused()
})

test('directory load more does not steal user focus or change focus on a stale page', async ({
  page,
}) => {
  await installMocks(page)
  let releaseP50!: () => void
  let p50Started!: () => void
  const p50Gate = new Promise<void>((resolve) => {
    releaseP50 = resolve
  })
  const p50StartedGate = new Promise<void>((resolve) => {
    p50Started = resolve
  })
  let releaseStale!: () => void
  let staleStarted!: () => void
  const staleGate = new Promise<void>((resolve) => {
    releaseStale = resolve
  })
  const staleStartedGate = new Promise<void>((resolve) => {
    staleStarted = resolve
  })
  await page.route('**/api/v1/tree**', async (route) => {
    const url = new URL(route.request().url())
    const path = url.searchParams.get('path') ?? ''
    if (path === 'big') {
      if (url.searchParams.get('cursor') === 'p50') {
        p50Started()
        await p50Gate
      }
      await route.fulfill({ json: bigDirectoryPage(url) })
      return
    }
    if (path === 'stale') {
      if (url.searchParams.get('cursor') === 'p50') {
        staleStarted()
        await staleGate
        await route.fulfill({
          json: {
            snapshot_id: SNAPSHOT,
            entries: [{ path: 'stale/STALE_LATE', dir: true, lang: null }],
            complete: true,
            next_cursor: null,
          },
        })
        return
      }
      await route.fulfill({
        json: {
          snapshot_id: SNAPSHOT,
          entries: BIG_DIRECTORY_ENTRIES.slice(0, 50).map((entry, i) => ({
            ...entry,
            path: `stale/item_${i}`,
          })),
          complete: false,
          next_cursor: 'p50',
        },
      })
      return
    }
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        entries: [
          { path: 'other', dir: true, lang: null },
          { path: 'README.md', dir: false, lang: 'markdown', size: 10, mtime: 1764575351000 },
        ],
        complete: true,
        next_cursor: null,
      },
    })
  })

  await page.goto('./?dir=big')
  await expect(page.locator('.dir-row')).toHaveCount(50)
  await page.locator('.dir-more').focus()
  await page.keyboard.press('Enter')
  await p50StartedGate
  await page.locator('#search').focus()
  releaseP50()
  await expect(page.locator('.dir-row')).toHaveCount(100)
  await expect(page.locator('.dir-more')).toHaveText('Load more')
  await expect(page.locator('#search')).toBeFocused()

  await page.goto('./?dir=stale')
  await expect(page.locator('.dir-row')).toHaveCount(50)
  await page.locator('.dir-more').focus()
  await page.keyboard.press('Enter')
  await staleStartedGate
  // Switch directories with a real keyboard activation, then move focus to a
  // row in the new view before the stale page arrives.
  await page.locator('.dirbar .file-link', { hasText: 'Home' }).focus()
  await page.keyboard.press('Enter')
  await expect(page.locator('.dir-row')).toHaveCount(2)
  const other = page.locator('.dir-row', { hasText: 'other' })
  await other.focus()
  await expect(other).toBeFocused()
  releaseStale()
  await page.waitForTimeout(150)
  await expect(page.locator('.dir-row')).toHaveCount(2)
  await expect(page.locator('.dir-table')).not.toContainText('STALE_LATE')
  await expect(other).toBeFocused()
})

test('a slow load-more from A cannot block or contaminate B', async ({ page }) => {
  await installMocks(page)
  let release!: () => void
  const gate = new Promise<void>((resolve) => {
    release = resolve
  })
  let held = false
  await page.route('**/api/v1/search**', async (route) => {
    const url = new URL(route.request().url())
    const query = url.searchParams.get('q') ?? ''
    const offset = Number(url.searchParams.get('offset') ?? '0')
    if (query === 'A' && offset === 100 && !held) {
      held = true
      await gate
    }
    const pageHits =
      query === 'A'
        ? [hit('src/long.c', 0, 0, 'A hit')]
        : offset === 0
          ? [hit('src/systemcalls.c', 0, 0, 'B first')]
          : [hit('src/systemcalls.c', 1, 0, 'B second')]
    const next = query === 'A' ? (offset === 0 ? 100 : null) : offset === 0 ? 1 : null
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        hits: pageHits,
        next_offset: next,
        complete: next == null,
        truncated: false,
        candidate_files: 2,
        scanned_files: 2,
        full_scan: false,
      },
    })
  })
  await openApp(page)
  await page.locator('#search').fill('A')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit')).toHaveCount(1)
  await page.locator('.search-more').click()
  await expect(page.locator('.search-more')).toBeDisabled()
  await expect(page.locator('.search-more')).toHaveText('Loading…')

  // A's second page is pending now; B starts a fresh intent.
  await page.locator('#search').fill('B')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit')).toHaveCount(1)
  await expect(page.locator('.hit')).toContainText('B first')
  await page.locator('.search-more').click()
  await expect(page.locator('.hit')).toHaveCount(2)
  await expect(page.locator('.hit').last()).toContainText('B second')

  release()
  await page.waitForTimeout(400)
  await expect(page.locator('.hit')).toHaveCount(2)
  await expect(page.locator('.hit').last()).toContainText('B second')
  expect(new URL(page.url()).searchParams.get('q')).toBe('B')
})

test('a failed load more restores the button and keeps shown results', async ({ page }) => {
  await installMocks(page)
  let failures = 0
  await page.route('**/api/v1/search**', async (route) => {
    const url = new URL(route.request().url())
    const offset = Number(url.searchParams.get('offset') ?? '0')
    if (offset === 100 && failures === 0) {
      failures += 1
      await route.fulfill({ status: 500, json: { error: 'boom' } })
      return
    }
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        hits:
          offset === 0
            ? [hit('src/a.c', 0, 0, 'first page')]
            : [hit('src/a.c', 1, 0, 'second page')],
        next_offset: offset === 0 ? 100 : null,
        complete: offset !== 0,
        truncated: false,
        candidate_files: 1,
        scanned_files: 1,
        full_scan: false,
      },
    })
  })
  await openApp(page)
  await page.locator('#search').fill('retry')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit')).toHaveCount(1)
  await page.locator('.search-more').click()
  await expect(page.locator('.error')).toContainText('Load more failed')
  await expect(page.locator('.hit')).toHaveCount(1)
  await expect(page.locator('.search-more')).toBeEnabled()
  await page.locator('.search-more').click()
  await expect(page.locator('.hit')).toHaveCount(2)
  await expect(page.locator('.search-more')).toHaveCount(0)
})

test('mode draft does not retarget an old load more after clearing the query', async ({ page }) => {
  await installMocks(page)
  let fileRequests = 0
  await page.route('**/api/v1/files**', async (route) => {
    fileRequests += 1
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        files: [],
        next_offset: null,
        complete: true,
      },
    })
  })
  await page.route('**/api/v1/search**', async (route) => {
    const url = new URL(route.request().url())
    const offset = Number(url.searchParams.get('offset') ?? '0')
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        hits:
          offset === 0
            ? [hit('src/full.c', 0, 0, 'full first')]
            : [hit('src/full.c', 1, 0, 'full second')],
        next_offset: offset === 0 ? 100 : null,
        complete: offset !== 0,
        truncated: false,
        candidate_files: 1,
        scanned_files: 1,
        full_scan: false,
      },
    })
  })
  await openApp(page)
  await page.locator('#search').fill('old')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit')).toHaveCount(1)

  // A draft mode change must not rewrite the committed full-search intent.
  await page.locator('#search').fill('')
  await page.locator('#search-mode').selectOption('file')
  await page.locator('.search-more').click()
  await expect(page.locator('.hit')).toHaveCount(2)
  await expect(page.locator('.hit').last()).toContainText('full second')
  expect(fileRequests).toBe(0)
  expect(new URL(page.url()).searchParams.get('mode')).toBeNull()
})

test('an invalid mode in the URL falls back to full search', async ({ page }) => {
  await installMocks(page)
  let fileRequests = 0
  await page.route('**/api/v1/files**', async (route) => {
    fileRequests += 1
    await route.fulfill({
      json: { snapshot_id: SNAPSHOT, files: [], next_offset: null, complete: true },
    })
  })
  await page.goto('./?q=panic&mode=bogus')
  await expect(page.locator('.hit')).toHaveCount(1)
  expect(fileRequests).toBe(0)
  await expect(page.locator('#search-mode')).toHaveValue('full')
})

test('a non-advancing search cursor is rejected without appending', async ({ page }) => {
  await installMocks(page)
  await page.route('**/api/v1/search**', async (route) => {
    const url = new URL(route.request().url())
    const offset = Number(url.searchParams.get('offset') ?? '0')
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        hits: [hit('src/stuck.c', offset === 0 ? 0 : 1, 0, `page ${offset}`)],
        next_offset: 100,
        complete: false,
        truncated: false,
        candidate_files: 1,
        scanned_files: 1,
        full_scan: false,
      },
    })
  })
  await openApp(page)
  await page.locator('#search').fill('stuck')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit')).toHaveCount(1)
  await page.locator('.search-more').click()
  await expect(page.locator('.error')).toContainText('pagination is inconsistent')
  await expect(page.locator('.hit')).toHaveCount(1)
  await expect(page.locator('.search-more')).toHaveCount(0)
})

test('terminal search caps are shown instead of a dead Load more', async ({ page }) => {
  await installMocks(page)
  await page.route('**/api/v1/search**', async (route) => {
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        hits: [hit('README.md', 0, 0, 'capped')],
        next_offset: null,
        complete: false,
        truncated: true,
        candidate_files: 2,
        scanned_files: 2,
        full_scan: false,
      },
    })
  })
  await openApp(page)
  await page.locator('#search').fill('capped')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.meta')).toContainText('result limit reached')
  await expect(page.locator('.search-more')).toHaveCount(0)
  await expect(page.locator('.hit')).toHaveCount(1)
})

test('deep link to a middle line still starts the file at line 1', async ({ page }) => {
  await installMocks(page)
  await page.goto('./?path=src/long.c&line=334')
  await expect(page.locator('#filebar')).toContainText('lines 1–600 of 600')
})

test('declaration location and primary identity choose the real definition', async ({ page }) => {
  const xref = structuredClone(defaultXref)
  xref.primary_symbol_id = 2
  xref.refs_for = 2
  xref.targets = [
    target(1, 'wrong', location('src/systemcalls.c', 0, 5), null),
    target(2, 'right', location('src/systemcalls.c', 0, 5), location('src/defs.c', 0, 5)),
  ]
  await installMocks(page, { xref })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#filebar')).toContainText('defs.c')
  await expect(page.locator('#xref')).toContainText('right')
})

test('multiple definitions are an explicit choice, not an arbitrary jump', async ({ page }) => {
  const xref = structuredClone(defaultXref)
  xref.targets = [
    {
      ...target(1, 'panic', location('src/systemcalls.c', 0, 5), null),
      definitions: [
        location('src/defs.c', 0, 5),
        location('src/two.c', 0, 5),
      ],
    },
  ] as never
  await installMocks(page, { xref })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#xref')).toContainText('choose a definition')
  await expect(page.locator('#xref')).toContainText('defs.c')
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
})

test('a definition click lists header declarations and source definitions', async ({ page }) => {
  const xref = structuredClone(defaultXref)
  xref.primary_symbol_id = 1
  xref.refs_for = 1
  xref.targets = [
    {
      ...target(
        1,
        'KUNCUserNotificationDisplayAlert',
        location('src/defs.h', 59, 0),
        location('src/defs.c', 255, 0),
      ),
      locations: [
        { ...location('src/defs.c', 255, 0), role: 'definition' },
        { ...location('src/defs.h', 59, 0), role: 'declaration' },
      ],
    },
  ] as never
  await installMocks(page, { xref })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#filebar')).toContainText('defs.c')
  await expect(page.locator('#xref')).toContainText('All locations (2)')
  await expect(page.locator('#xref')).toContainText('src/defs.h')
  await expect(page.locator('#xref')).toContainText('src/defs.c')
  await page.locator('#xref .xref-location', { hasText: 'src/defs.h' }).click()
  await expect(page.locator('#filebar')).toContainText('defs.h')
  await expect(page.locator('#xref')).toContainText('RESOLVED · declaration')
  await expect(page.locator('#xref')).toContainText('src/defs.c')
  await page.locator('#xref .xref-search-occurrences').click()
  await expect(page.locator('#search')).toHaveValue('KUNCUserNotificationDisplayAlert')
  await expect(page.locator('.hit').first()).toBeVisible()
})

test('the cross-reference panel can be widened and the outline follows', async ({ page }) => {
  await installMocks(page)
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#xref')).toContainText('RESOLVED')
  await expect(page.locator('#outline')).toBeVisible()
  const panelBefore = await page.locator('#xref').boundingBox()
  const outlineBefore = await page.locator('#outline').boundingBox()
  const handle = await page.locator('#xref-resizer').boundingBox()
  if (!panelBefore || !outlineBefore || !handle) throw new Error('missing layout boxes')
  await page.mouse.move(handle.x + 3, handle.y + 120)
  await page.mouse.down()
  await page.mouse.move(handle.x - 160, handle.y + 120, { steps: 6 })
  await page.mouse.up()
  await expect
    .poll(async () => (await page.locator('#xref').boundingBox())?.width ?? 0)
    .toBeGreaterThan(panelBefore.width + 120)
  const panelAfter = await page.locator('#xref').boundingBox()
  const outlineAfter = await page.locator('#outline').boundingBox()
  if (!panelAfter || !outlineAfter) throw new Error('missing resized layout boxes')
  expect(outlineAfter.x).toBeLessThan(outlineBefore.x - 100)
  expect(panelAfter.width).toBeLessThanOrEqual(761)
  const widenedWidth = Math.round(panelAfter.width)
  await page.setViewportSize({ width: 900, height: 800 })
  await expect
    .poll(async () => (await page.locator('#xref').boundingBox())?.width ?? 0)
    .toBeLessThanOrEqual(381)
  await page.setViewportSize({ width: 1400, height: 800 })
  await expect
    .poll(async () => (await page.locator('#xref').boundingBox())?.width ?? 0)
    .toBeGreaterThanOrEqual(widenedWidth - 2)
  await page.locator('#xref-resizer').focus()
  await expect(page.locator('#xref-resizer')).toHaveAttribute(
    'aria-valuenow',
    String(widenedWidth),
  )
  await page.keyboard.press('ArrowLeft')
  await expect
    .poll(async () => (await page.locator('#xref').boundingBox())?.width ?? 0)
    .toBeGreaterThanOrEqual(widenedWidth + 18)
  await expect(page.locator('#xref-resizer')).toHaveAttribute(
    'aria-valuenow',
    String(widenedWidth + 20),
  )
  await page.keyboard.press('Home')
  await expect
    .poll(async () => (await page.locator('#xref').boundingBox())?.width ?? 0)
    .toBeLessThan(360)
  await page.locator('#xref-resizer').dblclick()
  await expect
    .poll(async () => (await page.locator('#xref').boundingBox())?.width ?? 0)
    .toBeLessThan(360)
})

test('filebar shows candidate-list truncation without hover', async ({ page }) => {
  const spans = structuredClone(defaultSpans) as typeof defaultSpans & {
    spans: Array<(typeof defaultSpans.spans)[number] & { candidates_truncated?: boolean }>
  }
  spans.spans[0].candidates_truncated = true
  await installMocks(page, { spans })
  await openPanicFile(page)
  await expect(page.locator('#filebar')).toContainText('some candidate lists truncated')
})

test('declaration-only targets stay visible and navigable', async ({ page }) => {
  const xref = structuredClone(defaultXref)
  xref.targets = [
    {
      ...target(1, 'panic', location('src/systemcalls.c', 0, 5), null),
      definitions: [],
    },
  ] as never
  await installMocks(page, { xref })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#xref')).toContainText('declaration available')
  await expect(page.locator('#xref')).not.toContainText('external ·')
  await page.locator('#xref .xref-loc').click()
  await expect(page.locator('#xref')).toContainText('RESOLVED · declaration')
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('.xref-ref').first()).toBeVisible()
})

test('external symbols stay external and do not navigate', async ({ page }) => {
  const xref = structuredClone(defaultXref)
  xref.targets = [target(1, 'external_panic', location('src/systemcalls.c', 0, 5), null)]
  xref.targets[0].location = null as never
  await installMocks(page, { xref })
  await openPanicFile(page)
  let fileRequests = 0
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/file?')) fileRequests++
  })
  await clickSymbol(page, 'panic')
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('#xref')).toContainText('external')
  await expect(page.locator('.xref-ref').first()).toBeVisible()
  expect(fileRequests).toBe(0)
})

// A route registered after installMocks runs first (Playwright is LIFO);
// fallback() forwards to the fixture handler. Gates are promises, not sleeps.
async function gateFirstFile(page: Page, path: string) {
  let release!: () => void
  const gate = new Promise<void>((resolve) => {
    release = resolve
  })
  let held = false
  await page.route('**/api/v1/file**', async (route) => {
    const url = new URL(route.request().url())
    if (!held && url.searchParams.get('path') === path) {
      held = true
      await gate
    }
    await route.fallback()
  })
  return release
}

test('slow file response cannot overwrite a newer search', async ({ page }) => {
  await installMocks(page)
  const releaseFile = await gateFirstFile(page, 'src/defs.c')
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  // The defs.c /file request is now pending; start an unrelated search.
  await page.locator('#search').fill('deep')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit')).toContainText('void deep')
  releaseFile()
  await page.waitForTimeout(500)
  await expect(page.locator('.hit')).toContainText('void deep')
  expect(new URL(page.url()).searchParams.get('q')).toBe('deep')
  await expect(page.locator('#editor')).toBeHidden()
})

test('slow search response cannot overwrite a newer search', async ({ page }) => {
  await installMocks(page)
  let releaseSearch!: () => void
  const gate = new Promise<void>((resolve) => {
    releaseSearch = resolve
  })
  await page.route('**/api/v1/search**', async (route) => {
    const query = new URL(route.request().url()).searchParams.get('q')
    if (query === 'late') await gate
    await route.fallback()
  })
  await openApp(page)
  await page.locator('#search').fill('late')
  await page.locator('#search').press('Enter')
  await page.locator('#search').fill('deep')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit')).toContainText('void deep')
  releaseSearch()
  await page.waitForTimeout(500)
  await expect(page.locator('.hit')).toContainText('void deep')
  expect(new URL(page.url()).searchParams.get('q')).toBe('deep')
})

test('slow include response cannot overwrite a newer same-file symbol xref', async ({ page }) => {
  const includeSpans = {
    ...defaultSpans,
    path: 'src/include.c',
    spans: [span('use', 1, 4, 'resolved', 30, 'definition')],
    includes: [
      {
        start_line: 0,
        start_character: 10,
        end_line: 0,
        end_character: 16,
        target: 'defs.h',
        quoted: true,
      },
    ],
  }
  const xrefFor = () => {
    const response = structuredClone(defaultXref)
    response.primary_symbol_id = 30
    response.refs_for = 30
    response.targets = [target(30, 'use', location('src/include.c', 1, 4))]
    return response
  }
  await installMocks(page, {
    spans: (url) =>
      url.searchParams.get('path') === 'src/include.c'
        ? includeSpans
        : { ...defaultSpans, path: 'src/systemcalls.c', spans: [] },
    xref: xrefFor,
  })
  let releaseInclude!: () => void
  const gate = new Promise<void>((resolve) => {
    releaseInclude = resolve
  })
  await page.route('**/api/v1/include**', async (route) => {
    await gate
    await route.fallback()
  })
  await openApp(page)
  await page.locator('#search').fill('include')
  await page.locator('#search').press('Enter')
  await page.locator('.hit').first().click()
  await expect(page.locator('#filebar')).toContainText('include.c')
  await page.locator('.xref-include').click()
  await expect(page.locator('#xref')).toContainText('Resolving include')
  await clickSymbol(page, 'use')
  await expect(page.locator('#xref')).toContainText('use')
  releaseInclude()
  await page.waitForTimeout(500)
  await expect(page.locator('#filebar')).toContainText('include.c')
  await expect(page.locator('#xref')).toContainText('use')
  await expect(page.locator('#xref')).not.toContainText('INCLUDE')
})

test('clicks on the old view during a pending file open are ignored', async ({ page }) => {
  await installMocks(page)
  const releaseFile = await gateFirstFile(page, 'src/defs.c')
  await openPanicFile(page)
  let xrefRequests = 0
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/xref?')) xrefRequests++
  })
  await clickSymbol(page, 'panic')
  await page.waitForTimeout(100)
  const before = xrefRequests
  // The old file content is still visible, but currentPath is null while the
  // new file is pending; clicks must not borrow the new request's identity.
  await page
    .locator('.cm-line')
    .filter({ hasText: 'panic(' })
    .first()
    .click({ position: { x: 12, y: 5 } })
  await page.waitForTimeout(300)
  expect(xrefRequests).toBe(before)
  releaseFile()
  await expect(page.locator('#filebar')).toContainText('defs.c')
})

test('stale slow /file cannot overwrite a newer window or refs in the same file', async ({
  page,
}) => {
  const xrefFor = (url: URL) => {
    const line = Number(url.searchParams.get('line'))
    const early = line < 5000
    const symbol = early ? 30 : 20
    const response = structuredClone(defaultXref)
    response.primary_symbol_id = symbol
    response.refs_for = symbol
    response.targets = [
      target(
        symbol,
        early ? 'early_marker' : 'late_marker',
        location('src/huge.c', line, 5),
      ),
    ]
    return response
  }
  const refsFor = (url: URL) => {
    const symbol = Number(url.searchParams.get('symbol_id'))
    return {
      ...structuredClone(defaultRefs),
      references: [
        {
          ...defaultRefs.references[0],
          path: symbol === 30 ? 'src/early_ref.c' : 'src/late_ref.c',
        },
      ],
    }
  }
  await installMocks(page, { xref: xrefFor, refs: refsFor })
  const releaseFile = await gateFirstFile(page, 'src/huge.c')

  await openApp(page)
  // A: deep link at line 5201; its first /file (0..5000) is gated.
  await page.locator('#search').fill('late')
  await page.locator('#search').press('Enter')
  await page.locator('.hit').first().click()

  // B: another deep link in the same file, window 0..5000. It commits while
  // A is still pending, so the two final windows do not overlap.
  await page.locator('#search').fill('early')
  await page.locator('#search').press('Enter')
  await page.locator('.hit').first().click()
  await expect(page.locator('#filebar')).toContainText('lines 1–5000 of 6000')
  await expect(page.locator('.xref-ref')).toContainText('src/early_ref.c')

  releaseFile()
  await page.waitForTimeout(800)
  await expect(page.locator('#filebar')).toContainText('lines 1–5000 of 6000')
  await expect(page.locator('.xref-ref')).toContainText('src/early_ref.c')
  expect(new URL(page.url()).searchParams.get('line')).toBe('101')
})

test('a failed file request reports an error instead of keeping stale content', async ({
  page,
}) => {
  await installMocks(page)
  await page.route('**/api/v1/file**', async (route) => {
    const url = new URL(route.request().url())
    if (url.searchParams.get('path') === 'src/broken.c') {
      await route.fulfill({ status: 500, json: { error: 'boom' } })
      return
    }
    await route.fallback()
  })
  await page.goto('./?path=src/broken.c')
  await expect(page.locator('#results .error')).toContainText('boom')
  await expect(page.locator('#editor')).toBeHidden()
})

test('back/forward during a pending file open restores the history entry', async ({ page }) => {
  await installMocks(page)
  const releaseFile = await gateFirstFile(page, 'src/two.c')
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#filebar')).toContainText('defs.c')

  await page.locator('.tree-dir', { hasText: 'src' }).click()
  await page.locator('.tree-file', { hasText: 'two.c' }).click()
  // two.c is pending; going back must win over its late /file response.
  await page.goBack()
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  releaseFile()
  await page.waitForTimeout(500)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')

  await page.goForward()
  await expect(page.locator('#filebar')).toContainText('defs.c')
})

test('bootstrap failure blocks unpinned snapshot reads', async ({ page }) => {
  await page.route('**/api/v1/stats', (route) =>
    route.fulfill({ status: 500, json: { error: 'no index' } }),
  )
  const reads: string[] = []
  page.on('request', (request) => {
    if (
      request.url().includes('/api/v1/file?') ||
      request.url().includes('/api/v1/search?')
    ) {
      reads.push(request.url())
    }
  })
  await page.goto('./?path=src/systemcalls.c')
  await expect(page.locator('#stats')).toContainText('Index unavailable')
  await expect(page.locator('#stats button')).toHaveText('Retry')
  await page.waitForTimeout(300)
  expect(reads).toHaveLength(0)
  await expect(page.locator('#editor')).toBeHidden()
})

test('a 200 response with another snapshot is not committed', async ({ page }) => {
  await installMocks(page)
  await page.route('**/api/v1/file**', async (route) => {
    const url = new URL(route.request().url())
    if (url.searchParams.get('path') !== 'src/systemcalls.c') {
      await route.fallback()
      return
    }
    await route.fulfill({
      json: {
        snapshot_id: 'another-snapshot',
        path: 'src/systemcalls.c',
        lang: 'c',
        encoding: 'utf-8-lossy',
        start_line: 0,
        end_line: 6,
        total_lines: 6,
        lines: SYSTEMCALLS.split('\n'),
      },
    })
  })
  await page.goto('./?path=src/systemcalls.c')
  await expect(page.locator('#stats')).toContainText('snapshot changed')
  await expect(page.locator('#editor')).toBeHidden()
  expect(new URL(page.url()).searchParams.get('path')).toBe('src/systemcalls.c')
})

test('spans for another path are ignored and do not decorate', async ({ page }) => {
  await installMocks(page)
  await page.route('**/api/v1/xref/spans**', async (route) => {
    await route.fulfill({
      json: { ...defaultSpans, path: 'src/other.c', start_line: 0, end_line: 6 },
    })
  })
  await openPanicFile(page, false)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('.xref-symbol')).toHaveCount(0)
  await expect(page.locator('#stats')).toContainText('snapshot changed')
})

test('a 409 from a snapshot API asks for an explicit reload', async ({ page }) => {
  await installMocks(page)
  await page.route('**/api/v1/file**', async (route) => {
    if (route.request().url().includes('/api/v1/file?')) {
      await route.fulfill({
        status: 409,
        json: { error: 'snapshot mismatch' },
      })
      return
    }
    await route.fallback()
  })
  await page.goto('./?path=src/systemcalls.c')
  await expect(page.locator('#stats')).toContainText('snapshot changed')
  await expect(page.locator('#stats button')).toHaveText('Reload')
  await expect(page.locator('#editor')).toBeHidden()
})

test('same-window definition choices reuse the committed document', async ({ page }) => {
  const xref = structuredClone(defaultXref)
  xref.targets = [
    {
      ...target(1, 'panic', location('src/systemcalls.c', 0, 5), null),
      definitions: [
        location('src/systemcalls.c', 0, 5),
        location('src/systemcalls.c', 3, 4),
      ],
    },
  ] as never
  await installMocks(page, { xref })
  await openPanicFile(page)
  let fileRequests = 0
  let spanRequests = 0
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/file?')) fileRequests++
    if (request.url().includes('/api/v1/xref/spans')) spanRequests++
  })
  await clickSymbol(page, 'panic')
  await expect(page.locator('#xref')).toContainText('choose a definition')
  await page.locator('#xref .xref-target').first().click()
  await expect(page.locator('#xref')).toContainText('RESOLVED · definition')
  await page.waitForTimeout(300)
  expect(fileRequests).toBe(0)
  expect(spanRequests).toBe(0)
  expect(new URL(page.url()).searchParams.get('line')).toBe('1')
})

test('same-window reference clicks reuse the committed document', async ({ page }) => {
  const refs = structuredClone(defaultRefs)
  refs.references[0] = {
    ...refs.references[0],
    path: 'src/defs.c',
    start_line: 0,
    start_character: 5,
  }
  await installMocks(page, { refs })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#filebar')).toContainText('defs.c')
  await expect(page.locator('.xref-ref').first()).toBeVisible()
  let fileRequests = 0
  let spanRequests = 0
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/file?')) fileRequests++
    if (request.url().includes('/api/v1/xref/spans')) spanRequests++
  })
  await page.locator('.xref-ref').first().click()
  await page.waitForTimeout(300)
  expect(fileRequests).toBe(0)
  expect(spanRequests).toBe(0)
  expect(new URL(page.url()).searchParams.get('line')).toBe('1')
})

test('all non-bootstrap snapshot requests are pinned', async ({ page }) => {
  await installMocks(page)
  const missing: string[] = []
  page.on('request', (request) => {
    const url = request.url()
    if (
      url.includes('/api/v1/') &&
      !url.includes('/api/v1/stats') &&
      !url.includes('snapshot_id=')
    ) {
      missing.push(url)
    }
  })
  await openApp(page)
  await page.locator('.tree-dir', { hasText: 'src' }).click()
  await expect(page.locator('.tree-file').first()).toBeVisible()
  expect(missing).toEqual([])
})

test('tree 409 asks for an explicit reload', async ({ page }) => {
  await installMocks(page)
  await page.route('**/api/v1/tree**', async (route) => {
    const url = new URL(route.request().url())
    if (url.searchParams.get('path') === 'src') {
      await route.fulfill({ status: 409, json: { error: 'snapshot mismatch' } })
      return
    }
    await route.fallback()
  })
  await openApp(page)
  await page.locator('.tree-dir', { hasText: 'src' }).click()
  await expect(page.locator('#stats')).toContainText('snapshot changed')
  await expect(page.locator('#stats button')).toHaveText('Reload')
})

test('refs 409 asks for an explicit reload', async ({ page }) => {
  await installMocks(page)
  await openPanicFile(page)
  await page.route('**/api/v1/refs**', (route) =>
    route.fulfill({ status: 409, json: { error: 'snapshot mismatch' } }),
  )
  await clickSymbol(page, 'panic')
  await expect(page.locator('#stats')).toContainText('snapshot changed')
  await expect(page.locator('#stats button')).toHaveText('Reload')
})

test('a user search wins during a slow history restore', async ({ page }) => {
  await installMocks(page)
  await page.goto('./?path=src/long.c&line=500')
  await expect(page.locator('#filebar')).toContainText('lines 1–600 of 600')
  await page.locator('.tree-file', { hasText: 'README.md' }).click()
  await expect(page.locator('#filebar')).toContainText('README.md')

  const release = await gateFirstFile(page, 'src/long.c')
  const pending = page.waitForRequest(
    (request) =>
      request.url().includes('/api/v1/file?') &&
      request.url().includes('path=src%2Flong.c'),
  )
  void page.goBack()
  await pending

  // The slow restore is still pending; the user starts a search.
  await page.locator('#search').fill('deep')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit')).toContainText('void deep')
  expect(new URL(page.url()).searchParams.get('q')).toBe('deep')

  release()
  await page.waitForTimeout(600)
  await expect(page.locator('.hit')).toContainText('void deep')
  expect(new URL(page.url()).searchParams.get('q')).toBe('deep')
})

test('mixed EOL input keeps API line count and decoration positions', async ({ page }) => {
  const eolSpans = {
    ...defaultSpans,
    path: 'src/eol.c',
    start_line: 0,
    end_line: 4,
    spans: [span('b', 1, 0, 'resolved', 40, 'definition')],
  }
  await installMocks(page, {
    spans: (url) =>
      url.searchParams.get('path') === 'src/eol.c'
        ? eolSpans
        : { ...defaultSpans, path: 'src/systemcalls.c', spans: [] },
  })
  await page.goto('./?path=src/eol.c')
  await expect(page.locator('#filebar')).toContainText('lines 1–4 of 4')
  await expect(page.locator('.cm-line')).toHaveCount(4)
  const request = page.waitForRequest((r) => r.url().includes('/api/v1/xref?'))
  await page.locator('.xref-symbol').first().click()
  const url = new URL((await request).url())
  expect(url.searchParams.get('line')).toBe('1')
})

test('symbol clicks at the last glyph stay inside the half-open span', async ({ page }) => {
  await installMocks(page)
  await openPanicFile(page)
  const symbol = page
    .locator('.xref-symbol')
    .filter({ hasText: 'panic' })
    .first()
  await expect(symbol).toHaveAttribute('data-xref-from', /\d+/)
  await expect(symbol).toHaveAttribute('data-xref-to', /\d+/)
  const box = await symbol.boundingBox()
  expect(box).not.toBeNull()
  const request = page.waitForRequest((r) => r.url().includes('/api/v1/xref?'))
  // Dispatch at the last glyph's page coordinate. This keeps the half-open
  // span assertion independent of which element is topmost (e.g. a floating
  // panel or browser hit-testing differences in CI).
  await symbol.evaluate((el) => {
    const rect = el.getBoundingClientRect()
    const init = {
      bubbles: true,
      cancelable: true,
      clientX: rect.right - 1,
      clientY: rect.top + rect.height / 2,
    }
    el.dispatchEvent(new MouseEvent('mousedown', init))
    el.dispatchEvent(new MouseEvent('mouseup', init))
    el.dispatchEvent(new MouseEvent('click', init))
  })
  const url = new URL((await request).url())
  expect(Number(url.searchParams.get('line'))).toBe(0)
  const character = Number(url.searchParams.get('character'))
  expect(character).toBeGreaterThanOrEqual(5)
  expect(character).toBeLessThan(10)
})

test('oversized URL line clamps to EOF without looping', async ({ page }) => {
  await installMocks(page)
  let fileRequests = 0
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/file?')) fileRequests++
  })
  await page.goto('./?path=src/long.c&line=999999999')
  await expect(page.locator('#filebar')).toContainText('lines 1–600 of 600')
  await page.waitForTimeout(500)
  expect(fileRequests).toBe(1)
  expect(new URL(page.url()).searchParams.get('line')).toBe('600')
})

test('fractional or zero URL line is ignored and normalized', async ({ page }) => {
  await installMocks(page)
  let fileRequests = 0
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/file?')) fileRequests++
  })
  await page.goto('./?path=src/long.c&line=1.5&char=0')
  await expect(page.locator('#filebar')).toContainText('lines 1–600 of 600')
  await page.waitForTimeout(300)
  expect(fileRequests).toBe(1)
  const url = new URL(page.url())
  expect(url.searchParams.get('line')).toBe('1')
  expect(url.searchParams.get('char')).toBeNull()
})

test('a history link above the new EOF is clamped in place', async ({ page }) => {
  await installMocks(page)
  let lines = LONG.split('\n')
  await page.route('**/api/v1/file**', async (route) => {
    const url = new URL(route.request().url())
    if (url.searchParams.get('path') !== 'src/long.c') {
      await route.fallback()
      return
    }
    const startLine = Number(url.searchParams.get('start_line') ?? '0')
    const requestedEnd = Number(
      url.searchParams.get('end_line') ?? String(lines.length),
    )
    const endLine = Math.min(requestedEnd, lines.length)
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        path: 'src/long.c',
        lang: 'c',
        encoding: 'utf-8-lossy',
        start_line: startLine,
        end_line: endLine,
        total_lines: lines.length,
        lines: lines.slice(startLine, endLine),
      },
    })
  })
  let fileRequests = 0
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/file?')) fileRequests++
  })

  await page.goto('./?path=src/long.c&line=500')
  await expect(page.locator('#filebar')).toContainText('lines 1–600 of 600')
  await expect(page.locator('#stats')).toContainText('2 files')
  const before = fileRequests

  await page.locator('.tree-file', { hasText: 'README.md' }).click()
  await expect(page.locator('#filebar')).toContainText('README.md')
  lines = lines.slice(0, 10)
  await page.goBack()
  await expect(page.locator('#filebar')).toContainText('lines 1–10 of 10')
  await page.waitForTimeout(300)
  expect(fileRequests - before).toBeLessThanOrEqual(2)
  expect(new URL(page.url()).searchParams.get('line')).toBe('10')
})

test('slow A file open does not invalidate same-batch B (mouse and keyboard)', async ({
  page,
}) => {
  let releaseA!: () => void
  let releaseB!: () => void
  const gateA = new Promise<void>((resolve) => {
    releaseA = resolve
  })
  const gateB = new Promise<void>((resolve) => {
    releaseB = resolve
  })
  await installMocks(page)
  await page.route('**/api/v1/search**', async (route) => {
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        hits: [
          hit('src/systemcalls.c', 3, 4, '    panic("x");'),
          hit('src/two.c', 1, 5, 'void fast(void) { }'),
        ],
        next_offset: null,
        complete: true,
        truncated: false,
        candidate_files: 2,
        scanned_files: 2,
        full_scan: false,
      },
    })
  })
  let blockedA = false
  let blockedB = false
  await page.route('**/api/v1/file**', async (route) => {
    const path = new URL(route.request().url()).searchParams.get('path')
    if (path === 'src/systemcalls.c' && !blockedA) {
      blockedA = true
      await gateA
    } else if (path === 'src/two.c' && !blockedB) {
      blockedB = true
      await gateB
    }
    await route.fallback()
  })

  await openApp(page)
  await page.locator('#search').fill('race')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit')).toHaveCount(2)

  // Mouse: start slow A, then click B while A is still pending. B's request
  // must be issued; B completes first and late-arriving A must not overwrite.
  const requestA = page.waitForRequest(
    (request) =>
      request.url().includes('/api/v1/file?') &&
      request.url().includes('path=src%2Fsystemcalls.c'),
  )
  await page.locator('.hit').nth(0).click()
  await requestA
  const requestB = page.waitForRequest(
    (request) =>
      request.url().includes('/api/v1/file?') &&
      request.url().includes('path=src%2Ftwo.c'),
  )
  await page.locator('.hit').nth(1).click()
  await requestB
  releaseB()
  await expect(page.locator('#filebar')).toContainText('two.c')
  await expect
    .poll(() => new URL(page.url()).searchParams.get('path'))
    .toBe('src/two.c')
  releaseA()
  await page.waitForTimeout(350)
  await expect(page.locator('#filebar')).toContainText('two.c')
  expect(new URL(page.url()).searchParams.get('path')).toBe('src/two.c')

  // Keyboard: reload search, open A with Enter, move to still-visible B with
  // ArrowDown and open B. Let A finish first (stale) while B is still pending;
  // B's result must commit and A must not overwrite it.
  blockedA = false
  blockedB = false
  let releaseA2!: () => void
  let releaseB2!: () => void
  const gateA2 = new Promise<void>((resolve) => {
    releaseA2 = resolve
  })
  const gateB2 = new Promise<void>((resolve) => {
    releaseB2 = resolve
  })
  await page.unroute('**/api/v1/file**')
  await page.route('**/api/v1/file**', async (route) => {
    const path = new URL(route.request().url()).searchParams.get('path')
    if (path === 'src/systemcalls.c' && !blockedA) {
      blockedA = true
      await gateA2
    } else if (path === 'src/two.c' && !blockedB) {
      blockedB = true
      await gateB2
    }
    await route.fallback()
  })
  await page.locator('#search').fill('race')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit')).toHaveCount(2)
  await page.locator('#search').focus()
  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.hit').nth(0)).toBeFocused()
  const requestA2 = page.waitForRequest(
    (request) =>
      request.url().includes('/api/v1/file?') &&
      request.url().includes('path=src%2Fsystemcalls.c'),
  )
  await page.keyboard.press('Enter')
  await requestA2
  // A is still pending and its results are still visible; ArrowDown/Enter
  // must accept the same batch's B and issue its navigation.
  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.hit').nth(1)).toBeFocused()
  const requestB2 = page.waitForRequest(
    (request) =>
      request.url().includes('/api/v1/file?') &&
      request.url().includes('path=src%2Ftwo.c'),
  )
  await page.keyboard.press('Enter')
  await requestB2
  releaseA2()
  await page.waitForTimeout(200)
  releaseB2()
  await expect(page.locator('#filebar')).toContainText('two.c')
  await expect
    .poll(() => new URL(page.url()).searchParams.get('path'))
    .toBe('src/two.c')
})

test('keyboard moves through displayed results, returns to search, and opens a point', async ({
  page,
}) => {
  await installMocks(page)
  await page.route('**/api/v1/search**', async (route) => {
    const url = new URL(route.request().url())
    const hits =
      url.searchParams.get('q') === 'nav'
        ? [
            hit('src/systemcalls.c', 3, 4, '    panic("x");'),
            hit('src/two.c', 1, 5, 'void fast(void) { }'),
          ]
        : []
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        hits,
        next_offset: null,
        complete: true,
        truncated: false,
        candidate_files: hits.length,
        scanned_files: hits.length,
        full_scan: false,
      },
    })
  })
  await openApp(page)
  await expect(page.locator('#results')).toHaveAttribute('aria-label', 'Search results')
  await page.locator('#search').focus()
  await page.locator('#search').fill('nav')
  await page.keyboard.press('Enter')
  await expect(page.locator('.hit')).toHaveCount(2)
  await expect(page.locator('.hit').nth(0)).toHaveAttribute(
    'aria-label',
    /src\/systemcalls\.c.*line 4.*column 5/,
  )
  await expect(page.locator('.hit').nth(1)).toHaveAttribute(
    'aria-label',
    /src\/two\.c.*line 2.*column 6/,
  )

  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.hit').nth(0)).toBeFocused()
  const focusStyle = await page.locator('.hit').nth(0).evaluate((node) => {
    const style = getComputedStyle(node)
    return { style: style.outlineStyle, width: style.outlineWidth }
  })
  expect(focusStyle.style).not.toBe('none')
  expect(parseFloat(focusStyle.width)).toBeGreaterThan(0)

  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.hit').nth(1)).toBeFocused()
  await page.keyboard.press('ArrowUp')
  await expect(page.locator('.hit').nth(0)).toBeFocused()
  await page.keyboard.press('End')
  await expect(page.locator('.hit').nth(1)).toBeFocused()

  // Escape returns focus to the search input without clearing the query or
  // changing the displayed results. ArrowDown resumes at the saved row.
  await page.keyboard.press('Escape')
  await expect(page.locator('#search')).toBeFocused()
  await expect(page.locator('#search')).toHaveValue('nav')
  await expect(page.locator('.hit')).toHaveCount(2)
  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.hit').nth(1)).toBeFocused()
  await page.keyboard.press('Enter')
  await expect
    .poll(() => {
      const u = new URL(page.url())
      return [u.searchParams.get('path'), u.searchParams.get('line'), u.searchParams.get('char')]
    })
    .toEqual(['src/two.c', '2', '6'])
  await expect(page.locator('#filebar')).toContainText('two.c')
})

test('keyboard search with no results leaves input focused and shows empty state', async ({
  page,
}) => {
  await installMocks(page)
  await page.route('**/api/v1/search**', async (route) => {
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        hits: [],
        next_offset: null,
        complete: true,
        truncated: false,
        candidate_files: 0,
        scanned_files: 0,
        full_scan: false,
      },
    })
  })
  await openApp(page)
  await page.locator('#search').fill('no-such-symbol')
  await page.keyboard.press('Enter')
  await expect(page.locator('#results .loading')).toContainText('No matches.')
  await expect(page.locator('.hit')).toHaveCount(0)
  await page.keyboard.press('ArrowDown')
  await expect(page.locator('#search')).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(page.locator('#results .loading')).toContainText('No matches.')
})

test('changing query resets keyboard selection and slow old results cannot activate', async ({
  page,
}) => {
  await installMocks(page)
  let releaseSlow!: () => void
  const slowGate = new Promise<void>((resolve) => {
    releaseSlow = resolve
  })
  await page.route('**/api/v1/search**', async (route) => {
    const url = new URL(route.request().url())
    const q = url.searchParams.get('q') ?? ''
    if (q === 'slow') {
      await slowGate
      await route.fulfill({
        json: {
          snapshot_id: SNAPSHOT,
          hits: [hit('README.md', 0, 2, 'old slow result')],
          next_offset: null,
          complete: true,
          truncated: false,
          candidate_files: 1,
          scanned_files: 1,
          full_scan: false,
        },
      })
      return
    }
    const hits = [
      hit('src/two.c', 1, 5, 'void fast(void) { }'),
      hit('src/systemcalls.c', 3, 4, '    panic("x");'),
    ]
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        hits,
        next_offset: null,
        complete: true,
        truncated: false,
        candidate_files: 2,
        scanned_files: 2,
        full_scan: false,
      },
    })
  })
  await openApp(page)
  const slowRequest = page.waitForRequest(
    (request) =>
      request.url().includes('/api/v1/search?') && request.url().includes('q=slow'),
  )
  await page.locator('#search').fill('slow')
  await page.keyboard.press('Enter')
  await slowRequest
  await page.locator('#search').fill('fast')
  await page.keyboard.press('Enter')
  await expect(page.locator('.hit')).toHaveCount(2)
  await expect(page.locator('.hit').first()).toContainText('void fast')
  releaseSlow()
  await page.waitForTimeout(300)
  await expect(page.locator('.hit')).toHaveCount(2)
  await expect(page.locator('.hit').first()).toContainText('void fast')
  await expect(page.locator('#results')).not.toContainText('old slow result')

  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.hit').first()).toBeFocused()
  await page.keyboard.press('Enter')
  await expect
    .poll(() => new URL(page.url()).searchParams.get('path'))
    .toBe('src/two.c')
})

test('IME composition and editor keys are not hijacked by result navigation', async ({
  page,
}) => {
  let searchRequests = 0
  await installMocks(page)
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/search?')) searchRequests += 1
  })
  await openApp(page)
  await page.locator('#search').focus()
  await page.locator('#search').dispatchEvent('keydown', {
    key: 'Enter',
    code: 'Enter',
    keyCode: 229,
    isComposing: true,
    bubbles: true,
    cancelable: true,
  })
  await page.waitForTimeout(150)
  expect(searchRequests).toBe(0)

  await page.locator('#search').fill('fast-query')
  await page.keyboard.press('Enter')
  await expect(page.locator('.hit')).toHaveCount(1)
  await page.locator('#search').focus()
  await page.locator('#search').dispatchEvent('keydown', {
    key: 'ArrowDown',
    code: 'ArrowDown',
    keyCode: 229,
    isComposing: true,
    bubbles: true,
    cancelable: true,
  })
  await expect(page.locator('#search')).toBeFocused()
  await expect(page.locator('.hit').first()).not.toBeFocused()

  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.hit').first()).toBeFocused()
  const beforeUrl = page.url()
  await page.locator('.hit').first().dispatchEvent('keydown', {
    key: 'Enter',
    code: 'Enter',
    keyCode: 229,
    isComposing: true,
    bubbles: true,
    cancelable: true,
  })
  await page.waitForTimeout(150)
  expect(page.url()).toBe(beforeUrl)

  await page.keyboard.press('Enter')
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.locator('.cm-content').focus()
  const openedUrl = page.url()
  const openedPath = new URL(openedUrl).searchParams.get('path')
  await page.keyboard.press('ArrowDown')
  await page.keyboard.press('Enter')
  expect(new URL(page.url()).searchParams.get('path')).toBe(openedPath)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
})

test('keyboard Enter opens file with visible editor focus and keyboard navigation', async ({
  page,
}) => {
  await installMocks(page)
  await page.route('**/api/v1/search**', async (route) => {
    const url = new URL(route.request().url())
    const hits =
      url.searchParams.get('q') === 'nav'
        ? [
            hit('src/systemcalls.c', 3, 4, '    panic("x");'),
            hit('src/two.c', 1, 5, 'void fast(void) { }'),
          ]
        : []
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        hits,
        next_offset: null,
        complete: true,
        truncated: false,
        candidate_files: hits.length,
        scanned_files: hits.length,
        full_scan: false,
      },
    })
  })
  await openApp(page)
  await page.locator('#search').focus()
  await page.locator('#search').fill('nav')
  await page.keyboard.press('Enter')
  await expect(page.locator('.hit')).toHaveCount(2)
  await page.keyboard.press('ArrowDown')
  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.hit').nth(1)).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(page.locator('#filebar')).toContainText('two.c')
  await expect
    .poll(() => {
      const u = new URL(page.url())
      return [u.searchParams.get('path'), u.searchParams.get('line'), u.searchParams.get('char')]
    })
    .toEqual(['src/two.c', '2', '6'])

  // Only the winning keyboard intent transfers focus to the read-only editor.
  await expect(page.locator('.cm-content')).toBeFocused()
  await expect(page.locator('.cm-content')).toHaveAttribute('contenteditable', 'false')
  await expect(page.locator('.cm-editor')).toHaveClass(/cm-focused/)
  const focusStyle = await page.locator('.cm-content').evaluate((node) => {
    const own = getComputedStyle(node)
    const editor = getComputedStyle(node.closest('.cm-editor')!)
    return {
      ownOutline: own.outlineStyle,
      ownWidth: parseFloat(own.outlineWidth),
      editorOutline: editor.outlineStyle,
      editorWidth: parseFloat(editor.outlineWidth),
    }
  })
  expect(focusStyle.ownOutline).not.toBe('none')
  expect(focusStyle.ownWidth).toBeGreaterThan(0)
  expect(focusStyle.editorOutline).not.toBe('none')
  expect(focusStyle.editorWidth).toBeGreaterThan(0)

  // Keyboard navigation works directly in the read-only editor after commit.
  const beforeLine = await page.evaluate(() => {
    const view = (window as unknown as { __xrefView: { state: { selection: { main: { head: number } }; doc: { lineAt: (pos: number) => { number: number } } } } }).__xrefView
    return view.state.doc.lineAt(view.state.selection.main.head).number
  })
  await page.keyboard.press('ArrowUp')
  const afterLine = await page.evaluate(() => {
    const view = (window as unknown as { __xrefView: { state: { selection: { main: { head: number } }; doc: { lineAt: (pos: number) => { number: number } } } } }).__xrefView
    return view.state.doc.lineAt(view.state.selection.main.head).number
  })
  expect(afterLine).toBe(beforeLine - 1)
  await expect(page.locator('.cm-content')).toBeFocused()
  expect(new URL(page.url()).searchParams.get('path')).toBe('src/two.c')
})

test('mouse open and failed open do not steal focus', async ({ page }) => {
  await installMocks(page)
  await page.route('**/api/v1/search**', async (route) => {
    const url = new URL(route.request().url())
    const hits =
      url.searchParams.get('q') === 'nav'
        ? [
            hit('src/systemcalls.c', 3, 4, '    panic("x");'),
            hit('src/two.c', 1, 5, 'void fast(void) { }'),
          ]
        : []
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        hits,
        next_offset: null,
        complete: true,
        truncated: false,
        candidate_files: hits.length,
        scanned_files: hits.length,
        full_scan: false,
      },
    })
  })
  await openApp(page)
  await page.locator('#search').fill('nav')
  await page.keyboard.press('Enter')
  await expect(page.locator('.hit')).toHaveCount(2)
  await page.locator('.hit').nth(1).click()
  await expect(page.locator('#filebar')).toContainText('two.c')
  const afterMouse = await page.evaluate(() => document.activeElement?.className ?? '')
  expect(afterMouse).not.toContain('cm-content')

  // Failed keyboard open leaves the results/error visible and never focuses editor.
  await page.route('**/api/v1/file**', async (route) => {
    const path = new URL(route.request().url()).searchParams.get('path')
    if (path === 'src/systemcalls.c') {
      await route.fulfill({ status: 500, json: { error: 'boom' } })
      return
    }
    await route.fallback()
  })
  await page.locator('#search').fill('nav')
  await page.keyboard.press('Enter')
  await expect(page.locator('.hit')).toHaveCount(2)
  await page.locator('#search').focus()
  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.hit').first()).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(page.locator('#results .error')).toContainText('boom')
  await expect(page.locator('#editor')).toBeHidden()
  const afterFailure = await page.evaluate(() => document.activeElement?.className ?? '')
  expect(afterFailure).not.toContain('cm-content')
})

test('pending keyboard open never steals focus already moved by the user', async ({
  page,
}) => {
  await installMocks(page)
  await page.route('**/api/v1/search**', async (route) => {
    const url = new URL(route.request().url())
    const hits =
      url.searchParams.get('q') === 'nav'
        ? [
            hit('src/systemcalls.c', 3, 4, '    panic("x");'),
            hit('src/two.c', 1, 5, 'void fast(void) { }'),
          ]
        : []
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        hits,
        next_offset: null,
        complete: true,
        truncated: false,
        candidate_files: hits.length,
        scanned_files: hits.length,
        full_scan: false,
      },
    })
  })
  const release = await gateFirstFile(page, 'src/systemcalls.c')
  await openApp(page)
  await page.locator('#search').fill('nav')
  await page.keyboard.press('Enter')
  await expect(page.locator('.hit')).toHaveCount(2)
  await page.locator('#search').focus()
  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.hit').first()).toBeFocused()
  const request = page.waitForRequest(
    (r) => r.url().includes('/api/v1/file?') && r.url().includes('path=src%2Fsystemcalls.c'),
  )
  await page.keyboard.press('Enter')
  await request
  // User deliberately focuses the search field while the file is pending.
  await page.locator('#search').focus()
  release()
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#search')).toBeFocused()
  await expect(page.locator('.cm-content')).not.toBeFocused()
  expect(new URL(page.url()).searchParams.get('path')).toBe('src/systemcalls.c')
})

test('slow keyboard A then keyboard B lets only winning B focus the editor', async ({
  page,
}) => {
  await installMocks(page)
  let releaseA!: () => void
  let releaseB!: () => void
  const gateA = new Promise<void>((resolve) => {
    releaseA = resolve
  })
  const gateB = new Promise<void>((resolve) => {
    releaseB = resolve
  })
  let blockedA = false
  let blockedB = false
  await page.route('**/api/v1/search**', async (route) => {
    const url = new URL(route.request().url())
    const hits =
      url.searchParams.get('q') === 'nav'
        ? [
            hit('src/systemcalls.c', 3, 4, '    panic("x");'),
            hit('src/two.c', 1, 5, 'void fast(void) { }'),
          ]
        : []
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        hits,
        next_offset: null,
        complete: true,
        truncated: false,
        candidate_files: hits.length,
        scanned_files: hits.length,
        full_scan: false,
      },
    })
  })
  await page.route('**/api/v1/file**', async (route) => {
    const path = new URL(route.request().url()).searchParams.get('path')
    if (path === 'src/systemcalls.c' && !blockedA) {
      blockedA = true
      await gateA
    } else if (path === 'src/two.c' && !blockedB) {
      blockedB = true
      await gateB
    }
    await route.fallback()
  })
  await openApp(page)
  await page.locator('#search').fill('nav')
  await page.keyboard.press('Enter')
  await expect(page.locator('.hit')).toHaveCount(2)
  await page.locator('#search').focus()
  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.hit').first()).toBeFocused()
  const requestA = page.waitForRequest(
    (r) => r.url().includes('/api/v1/file?') && r.url().includes('path=src%2Fsystemcalls.c'),
  )
  await page.keyboard.press('Enter')
  await requestA
  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.hit').nth(1)).toBeFocused()
  const requestB = page.waitForRequest(
    (r) => r.url().includes('/api/v1/file?') && r.url().includes('path=src%2Ftwo.c'),
  )
  await page.keyboard.press('Enter')
  await requestB
  // Stale A returns first: it must not commit, focus editor, or change URL.
  releaseA()
  await page.waitForTimeout(200)
  await expect(page.locator('#editor')).toBeHidden()
  await expect(page.locator('.hit').nth(1)).toBeFocused()
  expect(new URL(page.url()).searchParams.get('q')).toBe('nav')
  releaseB()
  await expect(page.locator('#filebar')).toContainText('two.c')
  await expect
    .poll(() => new URL(page.url()).searchParams.get('path'))
    .toBe('src/two.c')
  await expect(page.locator('.cm-content')).toBeFocused()
})

test('browser Back and explicit return restore query and usable focus; slow restore does not steal focus', async ({
  page,
}) => {
  await installMocks(page)
  await page.route('**/api/v1/search**', async (route) => {
    const url = new URL(route.request().url())
    const q = url.searchParams.get('q') ?? ''
    if (q !== 'nav') {
      await route.fallback()
      return
    }
    const hits = [
      hit('src/systemcalls.c', 3, 4, '    panic("x");'),
      hit('src/two.c', 1, 5, 'void fast(void) { }'),
    ]
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        hits,
        next_offset: null,
        complete: true,
        truncated: false,
        candidate_files: hits.length,
        scanned_files: hits.length,
        full_scan: false,
      },
    })
  })

  await openApp(page)
  await page.locator('#search').fill('nav')
  await page.keyboard.press('Enter')
  await expect(page.locator('.hit')).toHaveCount(2)
  await page.locator('#search').focus()
  await page.keyboard.press('ArrowDown')
  await page.keyboard.press('ArrowDown')
  await page.keyboard.press('Enter')
  await expect(page.locator('#filebar')).toContainText('two.c')
  await expect(page.locator('.cm-content')).toBeFocused()

  // Browser Back restores query/results and a usable search focus.
  await page.goBack()
  await expect(page.locator('#results')).toBeVisible()
  await expect(page.locator('#search')).toHaveValue('nav')
  await expect(page.locator('.hit')).toHaveCount(2)
  await expect(page.locator('#search')).toBeFocused()
  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.hit').first()).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('.cm-content')).toBeFocused()

  // Slow Back-restore while user moves focus elsewhere must not steal focus.
  let releaseRestore!: () => void
  const gate = new Promise<void>((resolve) => {
    releaseRestore = resolve
  })
  let holdNextNav = true
  await page.route('**/api/v1/search**', async (route) => {
    const q = new URL(route.request().url()).searchParams.get('q')
    if (q === 'nav' && holdNextNav) {
      holdNextNav = false
      await gate
    }
    await route.fallback()
  })
  await page.goBack()
  await page.waitForTimeout(100)
  await page.locator('#xref-resizer').focus()
  releaseRestore()
  await expect(page.locator('#results')).toBeVisible()
  await expect(page.locator('.hit')).toHaveCount(2)
  await expect(page.locator('#xref-resizer')).toBeFocused()
  await expect(page.locator('#search')).not.toBeFocused()
})

test('file history is explicit, pinned, and renders exact API entries, range and rename boundary', async ({
  page,
}) => {
  const requests: string[] = []
  const history = {
    entries: [
      {
        commit: '1111111111111111111111111111111111111111',
        parents: ['0000000000000000000000000000000000000000'],
        author_name: 'History Author',
        author_email: 'history@example.test',
        author_time: 1700000001,
        committer_time: 1700000002,
        subject: 'First historical commit',
      },
      {
        commit: '2222222222222222222222222222222222222222',
        parents: ['1111111111111111111111111111111111111111'],
        author_name: 'Second Author',
        author_email: 'second@example.test',
        author_time: 1701000001,
        committer_time: 1701000002,
        subject: 'Second historical commit',
      },
    ],
  }
  await installMocks(page, {
    fileHistory: (url) => {
      requests.push(url.toString())
      return {
        json: {
          snapshot_id: SNAPSHOT,
          recorded_commit: '1111111111111111111111111111111111111111',
          path: 'src/systemcalls.c',
          limit: 20,
          max_commits_scanned: 256,
          max_output_bytes: 262144,
          entries: history.entries,
          commits_scanned: 2,
          output_bytes: 512,
          complete: true,
          truncated: false,
          shallow: false,
          renames_followed: false,
          rename_boundary_note:
            'file history is for this literal repo-relative path only; renames are not followed, so earlier commits may exist under a different path',
          incomplete_reasons: [],
        },
      }
    },
  })
  await page.goto(`./?path=src/systemcalls.c&line=4&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('.cm-content')).toContainText('panic')
  const initialUrl = page.url()
  expect(requests).toHaveLength(0)
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-panel')).toBeVisible()
  await expect(page.locator('.file-history-title')).toHaveText('File history')
  await expect(page.locator('.file-history-subject')).toContainText(
    'Recorded commit 1111111111111111111111111111111111111111',
  )
  await expect(page.locator('.file-history-subject')).toContainText(`snapshot ${SNAPSHOT}`)
  await expect(page.locator('.file-history-path')).toHaveText('src/systemcalls.c')
  await expect(page.locator('.file-history-range')).toContainText('commits scanned 2')
  await expect(page.locator('.file-history-range')).toContainText('limit 20')
  await expect(page.locator('.file-history-rename-note')).toContainText(
    'renames are not followed',
  )
  const rows = page.locator('.file-history-entry')
  await expect(rows).toHaveCount(2)
  for (let i = 0; i < history.entries.length; i += 1) {
    const entry = history.entries[i]
    await expect(rows.nth(i)).toHaveAttribute('data-commit', entry.commit)
    await expect(rows.nth(i)).toHaveAttribute('data-parents', entry.parents.join(','))
    await expect(rows.nth(i)).toHaveAttribute('data-author-name', entry.author_name)
    await expect(rows.nth(i)).toHaveAttribute('data-author-email', entry.author_email)
    await expect(rows.nth(i)).toHaveAttribute('data-author-time', String(entry.author_time))
    await expect(rows.nth(i)).toHaveAttribute('data-committer-time', String(entry.committer_time))
    await expect(rows.nth(i)).toHaveAttribute('data-subject', entry.subject)
    await expect(rows.nth(i)).toContainText(entry.commit)
    await expect(rows.nth(i)).toContainText(entry.subject)
    await expect(rows.nth(i)).toContainText(entry.author_name)
    await expect(rows.nth(i)).toContainText(new Date(entry.author_time * 1000).toISOString())
  }
  expect(requests).toHaveLength(1)
  const requestUrl = new URL(requests[0])
  expect(requestUrl.pathname).toContain('/api/v1/file/history')
  expect(requestUrl.searchParams.get('path')).toBe('src/systemcalls.c')
  expect(requestUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(page.url()).toBe(initialUrl)
  // File reading view is preserved and history panel has no pagination control.
  await expect(page.locator('.cm-content')).toContainText('caller')
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('.file-history-panel button', { hasText: /load more/i })).toHaveCount(0)
})

test('file history partial, zero, loading, 409 and failure states stay distinct and keep file readable', async ({
  page,
}) => {
  await installMocks(page, {
    fileHistoryDelayMs: 120,
    fileHistory: (url) => {
      const path = url.searchParams.get('path') ?? ''
      if (path === 'src/systemcalls.c') {
        return {
          json: {
            snapshot_id: SNAPSHOT,
            recorded_commit: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
            path,
            limit: 20,
            max_commits_scanned: 5,
            max_output_bytes: 262144,
            entries: [
              {
                commit: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
                parents: [],
                author_name: 'Partial Author',
                author_email: 'partial@example.test',
                author_time: 1700000001,
                committer_time: 1700000002,
                subject: 'Partial entry',
              },
            ],
            commits_scanned: 5,
            output_bytes: 100,
            complete: false,
            truncated: true,
            shallow: false,
            renames_followed: false,
            rename_boundary_note: 'literal path only; renames are not followed',
            incomplete_reasons: ['commit_scan_limit_reached'],
          },
        }
      }
      if (path === 'src/two.c') {
        return {
          status: 409,
          json: {
            error: 'no fixed authorized local repository root is configured for history',
            code: 'history_repository_unavailable',
          },
        }
      }
      if (path === 'src/defs.c') {
        return {
          json: {
            snapshot_id: SNAPSHOT,
            recorded_commit: 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
            path,
            limit: 20,
            max_commits_scanned: 256,
            max_output_bytes: 262144,
            entries: [],
            commits_scanned: 2,
            output_bytes: 50,
            complete: true,
            truncated: false,
            shallow: false,
            renames_followed: false,
            rename_boundary_note: 'literal path only; renames are not followed',
            incomplete_reasons: [],
          },
        }
      }
      if (path === 'src/include.c') {
        return {
          status: 409,
          json: {
            error: 'index snapshot changed',
            code: 'snapshot_mismatch',
          },
        }
      }
      return { status: 500, json: { error: 'history failed', code: 'internal' } }
    },
  })

  // Partial 200: loading first, then explicit partial state (not complete, no pagination).
  await page.goto(`./?path=src/systemcalls.c&line=4&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-loading')).toBeVisible()
  await expect(page.locator('.file-history-partial')).toBeVisible()
  await expect(page.locator('.file-history-partial')).toContainText('commit_scan_limit_reached')
  await expect(page.locator('.file-history-partial')).toContainText(
    'cut off by a scan/entry/output cap',
  )
  await expect(page.locator('.file-history-partial')).toContainText('not complete')
  await expect(page.locator('.file-history-partial')).toContainText('no pagination')
  await expect(page.locator('.file-history-complete')).toHaveCount(0)
  await expect(page.locator('.file-history-entry')).toHaveCount(1)
  await expect(page.locator('.file-history-panel button', { hasText: /load more/i })).toHaveCount(0)
  await expect(page.locator('.cm-content')).toContainText('panic')
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')

  // Zero entries.
  await page.goto(`./?path=src/defs.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('defs.c')
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-empty')).toBeVisible()
  await expect(page.locator('.file-history-empty')).toContainText('No file history entries')
  await expect(page.locator('.file-history-entry')).toHaveCount(0)
  await expect(page.locator('.cm-content')).toContainText('panic')

  // 409 unavailable: explicit typed state, not partial, file still readable.
  await page.goto(`./?path=src/two.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('two.c')
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-unavailable')).toBeVisible()
  await expect(page.locator('.file-history-unavailable')).toHaveAttribute(
    'data-error-code',
    'history_repository_unavailable',
  )
  await expect(page.locator('.file-history-unavailable')).toContainText('File history unavailable')
  await expect(page.locator('.file-history-partial')).toHaveCount(0)
  await expect(page.locator('.cm-content')).toContainText('fast')
  await expect(page.locator('#filebar')).toContainText('two.c')

  // 409 snapshot mismatch is distinct from history unavailable and partial.
  await page.goto(`./?path=src/include.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('include.c')
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-snapshot-mismatch')).toBeVisible()
  await expect(page.locator('.file-history-snapshot-mismatch')).toHaveAttribute(
    'data-error-code',
    'snapshot_mismatch',
  )
  await expect(page.locator('.file-history-snapshot-mismatch')).toContainText('Snapshot mismatch')
  await expect(page.locator('.file-history-partial')).toHaveCount(0)
  await expect(page.locator('.cm-content')).toContainText('#include')
  await expect(page.locator('#filebar')).toContainText('include.c')

  // Generic 500 failure state, still keeping the file readable.
  await page.goto(`./?path=src/eol.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('eol.c')
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-error')).toBeVisible()
  await expect(page.locator('.file-history-error')).toContainText('HTTP 500')
  await expect(page.locator('.cm-content')).toContainText('😀x')
})

test('file history partial wording differentiates shallow clone from scan cap', async ({
  page,
}) => {
  const historyResponse = (
    path: string,
    overrides: Partial<{
      complete: boolean
      truncated: boolean
      shallow: boolean
      incomplete_reasons: string[]
    }>,
  ) => ({
    status: 200,
    json: {
      snapshot_id: SNAPSHOT,
      recorded_commit: 'dddddddddddddddddddddddddddddddddddddddd',
      path,
      limit: 20,
      max_commits_scanned: 1,
      max_output_bytes: 262144,
      entries: [],
      commits_scanned: 1,
      output_bytes: 40,
      complete: true,
      truncated: false,
      shallow: false,
      renames_followed: false,
      rename_boundary_note: 'literal path only; renames are not followed',
      incomplete_reasons: [],
      ...overrides,
    },
  })
  await installMocks(page, {
    fileHistory: (url) => {
      const path = url.searchParams.get('path') ?? ''
      if (path === 'src/systemcalls.c') {
        return historyResponse(path, {
          complete: false,
          truncated: false,
          shallow: true,
          incomplete_reasons: ['shallow_repository'],
        })
      }
      if (path === 'src/defs.c') {
        return historyResponse(path, {
          complete: false,
          truncated: true,
          shallow: false,
          incomplete_reasons: ['commit_scan_limit_reached'],
        })
      }
      return historyResponse(path, {
        complete: false,
        truncated: false,
        shallow: false,
        incomplete_reasons: ['custom_reason'],
      })
    },
  })

  // Shallow clone: incomplete but NOT capped; must not claim scan/limit cap.
  await page.goto(`./?path=src/systemcalls.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.locator('.file-history-open').click()
  const shallow = page.locator('.file-history-partial')
  await expect(shallow).toBeVisible()
  await expect(shallow).toHaveAttribute('data-complete', 'false')
  await expect(shallow).toHaveAttribute(
    'data-incomplete-reasons',
    'shallow_repository',
  )
  await expect(shallow).toContainText('shallow_repository')
  await expect(shallow).toContainText('shallow clone')
  await expect(shallow).toContainText('history may be incomplete')
  await expect(shallow).not.toContainText(/cap/i)
  await expect(shallow).not.toContainText(/cut off/i)
  await expect(shallow).toContainText('not complete')
  await expect(shallow).toContainText('no pagination')

  // Positive control: full clone hitting max_commits_scanned -> truncated cap.
  await page.goto(`./?path=src/defs.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('defs.c')
  await page.locator('.file-history-open').click()
  const capped = page.locator('.file-history-partial')
  await expect(capped).toBeVisible()
  await expect(capped).toHaveAttribute('data-complete', 'false')
  await expect(capped).toHaveAttribute(
    'data-incomplete-reasons',
    'commit_scan_limit_reached',
  )
  await expect(capped).toContainText('commit_scan_limit_reached')
  await expect(capped).toContainText('cut off by a scan/entry/output cap')
  await expect(capped).not.toContainText('shallow')
  await expect(capped).toContainText('not complete')
  await expect(capped).toContainText('no pagination')

  // Unknown/other reason: only state incomplete, do not assert a cap.
  await page.goto(`./?path=src/two.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('two.c')
  await page.locator('.file-history-open').click()
  const other = page.locator('.file-history-partial')
  await expect(other).toBeVisible()
  await expect(other).toHaveAttribute('data-incomplete-reasons', 'custom_reason')
  await expect(other).toContainText('custom_reason')
  await expect(other).not.toContainText(/cap/i)
  await expect(other).not.toContainText(/cut off/i)
  await expect(other).toContainText('the result is incomplete')
  await expect(other).toContainText('not complete')
  await expect(other).toContainText('no pagination')
  await expect(page.locator('.cm-content')).toContainText('fast')
})

test('file history unavailable capability keeps the file readable without a request', async ({
  page,
}) => {
  let historyRequests = 0
  await installMocks(page, { fileHistoryCapability: false })
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/file/history')) historyRequests += 1
  })
  await page.goto(`./?path=src/systemcalls.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-unavailable')).toBeVisible()
  await expect(page.locator('.file-history-unavailable')).toHaveAttribute(
    'data-error-code',
    'history_capability_unavailable',
  )
  expect(historyRequests).toBe(0)
  await expect(page.locator('.cm-content')).toContainText('panic')
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
})

test('delayed history A cannot overwrite another path, closed panel, or Back pinned file', async ({
  page,
}) => {
  let releaseHistory!: () => void
  const historyGate = new Promise<void>((resolve) => {
    releaseHistory = resolve
  })
  await installMocks(page, {
    fileHistoryGate: historyGate,
    fileHistory: (url) => {
      return {
        json: {
          snapshot_id: SNAPSHOT,
          recorded_commit: 'cccccccccccccccccccccccccccccccccccccccc',
          path: url.searchParams.get('path') ?? 'src/systemcalls.c',
          limit: 20,
          max_commits_scanned: 256,
          max_output_bytes: 262144,
          entries: [
            {
              commit: 'cccccccccccccccccccccccccccccccccccccccc',
              parents: [],
              author_name: 'Stale Author',
              author_email: 'stale@example.test',
              author_time: 1700000001,
              committer_time: 1700000002,
              subject: 'STALE HISTORY MUST NOT WIN',
            },
          ],
          commits_scanned: 1,
          output_bytes: 90,
          complete: true,
          truncated: false,
          shallow: false,
          renames_followed: false,
          rename_boundary_note: 'literal path only; renames are not followed',
          incomplete_reasons: [],
        },
      }
    },
  })
  await page.goto(`./?path=src/systemcalls.c&line=4&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  const started = page.waitForRequest((request) =>
    request.url().includes('/api/v1/file/history'),
  )
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-loading')).toBeVisible()
  await started

  // Switch to another path on the same pinned snapshot while A is pending.
  await page.locator('#filebar .file-link', { hasText: 'src' }).click()
  await expect(page.locator('.dir-row', { hasText: 'two.c' })).toBeVisible()
  await page.locator('.dir-row', { hasText: 'two.c' }).click()
  await expect(page.locator('#filebar')).toContainText('two.c')
  await expect(page.locator('.cm-content')).toContainText('void fast')
  const twoUrl = page.url()
  expect(new URL(twoUrl).searchParams.get('path')).toBe('src/two.c')
  expect(new URL(twoUrl).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  releaseHistory()
  await page.waitForTimeout(100)
  await expect(page.locator('.file-history-panel')).toHaveCount(0)
  await expect(page.locator('.file-history-entry')).toHaveCount(0)
  await expect(page.locator('.xref-empty')).toContainText('Cross references appear here')
  await expect(page.locator('#filebar')).toContainText('two.c')
  await expect(page.locator('.cm-content')).toContainText('void fast')
  expect(page.url()).toBe(twoUrl)

  // Back restores the original pinned file URL and readable content.
  await page.goBack()
  await expect(page.locator('.dir-row', { hasText: 'systemcalls.c' })).toBeVisible()
  await page.goBack()
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('.cm-content')).toContainText('panic')
  const backUrl = new URL(page.url())
  expect(backUrl.searchParams.get('path')).toBe('src/systemcalls.c')
  expect(backUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  await expect(page).toHaveTitle(/OpenXref/)
})

test('closing a pending history panel keeps it closed after the response arrives', async ({
  page,
}) => {
  let releaseHistory!: () => void
  const historyGate = new Promise<void>((resolve) => {
    releaseHistory = resolve
  })
  await installMocks(page, { fileHistoryGate: historyGate })
  await page.goto(`./?path=src/systemcalls.c&line=4&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  const beforeUrl = page.url()
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-loading')).toBeVisible()
  await page.locator('.file-history-close').click()
  await expect(page.locator('.file-history-panel')).toHaveCount(0)
  await expect(page.locator('.xref-empty')).toContainText('Cross references appear here')
  releaseHistory()
  await page.waitForTimeout(100)
  await expect(page.locator('.file-history-panel')).toHaveCount(0)
  await expect(page.locator('.file-history-entry')).toHaveCount(0)
  await expect(page.locator('.xref-empty')).toContainText('Cross references appear here')
  await expect(page.locator('.cm-content')).toContainText('panic')
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  expect(page.url()).toBe(beforeUrl)
})

const historyPageEntry = (commit: string, subject: string) => ({
  commit,
  parents: [],
  author_name: 'Page Author',
  author_email: 'page@example.test',
  author_time: 1700000001,
  committer_time: 1700000002,
  subject,
})

const historyPageResponse = (
  overrides: Record<string, unknown> = {},
): Record<string, unknown> => ({
  snapshot_id: SNAPSHOT,
  recorded_commit: 'a'.repeat(40),
  path: 'src/systemcalls.c',
  page_size: 20,
  max_commits_scanned: 256,
  max_output_bytes: 262144,
  entries: [],
  commits_scanned: 1,
  output_bytes: 100,
  has_next: false,
  range_exhausted: true,
  complete: true,
  truncated: false,
  shallow: false,
  renames_followed: false,
  rename_boundary_note:
    'file history is for this literal repo-relative path only; renames are not followed, so earlier commits may exist under a different path',
  incomplete_reasons: [],
  next_page_token: null,
  ...overrides,
})

test('file history pages use strict #84 query shapes, append in order, and ignore duplicate clicks', async ({
  page,
}) => {
  const pageRequests: URL[] = []
  let legacyRequests = 0
  page.on('request', (request) => {
    const url = new URL(request.url())
    const p = url.pathname.replace(/^\/openxref/, '')
    if (p === '/api/v1/file/history/pages') pageRequests.push(url)
    if (p === '/api/v1/file/history') legacyRequests += 1
  })
  const entries = [
    historyPageEntry('1'.repeat(40), 'PAGE ONE A'),
    historyPageEntry('2'.repeat(40), 'PAGE ONE B'),
    historyPageEntry('3'.repeat(40), 'PAGE TWO A'),
  ]
  await installMocks(page, {
    fileHistoryPagesCapability: true,
    fileHistoryPages: (url) => {
      const token = url.searchParams.get('page_token')
      if (token === 'tok-1') {
        return {
          json: historyPageResponse({
            entries: [entries[2]],
            has_next: true,
            range_exhausted: false,
            complete: false,
            next_page_token: 'tok-2',
            commits_scanned: 3,
            output_bytes: 300,
          }),
        }
      }
      if (token === 'tok-2') {
        return {
          json: historyPageResponse({
            entries: [],
            has_next: false,
            range_exhausted: true,
            complete: true,
            next_page_token: null,
            commits_scanned: 4,
            output_bytes: 400,
          }),
        }
      }
      return {
        json: historyPageResponse({
          entries: [entries[0], entries[1]],
          has_next: true,
          range_exhausted: false,
          complete: false,
          next_page_token: 'tok-1',
          commits_scanned: 2,
          output_bytes: 200,
        }),
      }
    },
  })
  await page.goto(`./?path=src/systemcalls.c&line=4&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  const initialUrl = page.url()
  expect(pageRequests).toHaveLength(0)
  expect(legacyRequests).toBe(0)

  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-panel')).toBeVisible()
  await expect(page.locator('.file-history-entry')).toHaveCount(2)
  expect(pageRequests).toHaveLength(1)
  expect(legacyRequests).toBe(0)
  const firstUrl = pageRequests[0]
  expect([...firstUrl.searchParams.keys()].sort()).toEqual(['path', 'snapshot_id'])
  expect(firstUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(firstUrl.searchParams.get('path')).toBe('src/systemcalls.c')
  await expect(page.locator('.file-history-subject')).toContainText(
    `Recorded commit ${'a'.repeat(40)}`,
  )
  await expect(page.locator('.file-history-subject')).toContainText(
    `snapshot ${SNAPSHOT}`,
  )
  await expect(page.locator('.file-history-path')).toHaveText('src/systemcalls.c')
  await expect(page.locator('.file-history-range')).toContainText('Entries 2 (1 page)')
  await expect(page.locator('.file-history-range')).toContainText('page size 20')
  await expect(page.locator('.file-history-more')).toBeVisible()
  await expect(page.locator('.file-history-more')).toHaveText('Load more')
  await expect(page.locator('.file-history-complete')).toHaveCount(0)
  await expect(page.locator('.file-history-partial')).toHaveCount(0)
  await expect(page.locator('.file-history-body')).toHaveAttribute(
    'data-pages-loaded',
    '1',
  )
  await expect(page.locator('.file-history-body')).toHaveAttribute('data-has-next', 'true')
  await expect(page.locator('.file-history-body')).toHaveAttribute('data-complete', 'false')

  // Drain the click queue synchronously: only one in-flight continuation may
  // be sent for this page position.
  await page.locator('.file-history-more').evaluate((element: HTMLButtonElement) => {
    element.click()
    element.click()
    element.click()
  })
  await expect(page.locator('.file-history-entry')).toHaveCount(3)
  expect(pageRequests).toHaveLength(2)
  const secondUrl = pageRequests[1]
  expect([...secondUrl.searchParams.keys()].sort()).toEqual(['page_token'])
  expect(secondUrl.searchParams.get('page_token')).toBe('tok-1')
  expect(secondUrl.searchParams.get('snapshot_id')).toBeNull()
  expect(secondUrl.searchParams.get('path')).toBeNull()
  expect(secondUrl.searchParams.get('page_size')).toBeNull()
  const rows = page.locator('.file-history-entry')
  for (let i = 0; i < entries.length; i += 1) {
    await expect(rows.nth(i)).toHaveAttribute('data-commit', entries[i].commit)
    await expect(rows.nth(i)).toHaveAttribute('data-subject', entries[i].subject)
    await expect(rows.nth(i)).toContainText(entries[i].subject)
  }
  await expect(page.locator('.file-history-range')).toContainText('Entries 3 (2 pages)')
  await expect(page.locator('.file-history-more')).toBeVisible()

  await page.locator('.file-history-more').click()
  await expect(page.locator('.file-history-more')).toHaveCount(0)
  await expect(page.locator('.file-history-entry')).toHaveCount(3)
  expect(pageRequests).toHaveLength(3)
  const thirdUrl = pageRequests[2]
  expect([...thirdUrl.searchParams.keys()].sort()).toEqual(['page_token'])
  expect(thirdUrl.searchParams.get('page_token')).toBe('tok-2')
  await expect(page.locator('.file-history-page-empty')).toBeVisible()
  await expect(page.locator('.file-history-page-empty')).toContainText(
    'no additional entries',
  )
  await expect(page.locator('.file-history-empty')).toHaveCount(0)
  await expect(page.locator('.file-history-complete')).toBeVisible()
  await expect(page.locator('.file-history-complete')).toContainText('Complete')
  await expect(page.locator('.file-history-partial')).toHaveCount(0)
  await expect(page.locator('.file-history-restart')).toHaveCount(0)
  await expect(page.locator('.file-history-range')).toContainText('Entries 3 (3 pages)')
  await expect(page.locator('.file-history-body')).toHaveAttribute('data-pages-loaded', '3')
  await expect(page.locator('.file-history-body')).toHaveAttribute('data-has-next', 'false')
  await expect(page.locator('.file-history-body')).toHaveAttribute('data-complete', 'true')
  expect(page.url()).toBe(initialUrl)
  await expect(page.locator('.cm-content')).toContainText('panic')
})

test('file history falls back to legacy one-shot when pages capability is unavailable', async ({
  page,
}) => {
  let pageRequests = 0
  let legacyRequests = 0
  page.on('request', (request) => {
    const url = new URL(request.url())
    const p = url.pathname.replace(/^\/openxref/, '')
    if (p === '/api/v1/file/history/pages') pageRequests += 1
    if (p === '/api/v1/file/history') legacyRequests += 1
  })
  await installMocks(page, { fileHistoryPagesCapability: false })
  await page.goto(`./?path=src/systemcalls.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-entry')).toHaveCount(1)
  await expect(page.locator('.file-history-complete')).toBeVisible()
  expect(legacyRequests).toBe(1)
  expect(pageRequests).toBe(0)
  await expect(page.locator('.file-history-more')).toHaveCount(0)
})

test('file history pages separate scan/byte/shallow partial reasons and keep loaded entries', async ({
  page,
}) => {
  await installMocks(page, {
    fileHistoryPagesCapability: true,
    fileHistoryPages: (url) => {
      const token = url.searchParams.get('page_token')
      if (token === 'tok-partial') {
        return {
          json: historyPageResponse({
            entries: [historyPageEntry('2'.repeat(40), 'SECOND PARTIAL ENTRY')],
            has_next: false,
            range_exhausted: true,
            complete: false,
            truncated: true,
            shallow: true,
            incomplete_reasons: [
              'commit_scan_limit_reached',
              'output_byte_limit_reached',
              'shallow_repository',
            ],
            next_page_token: null,
            commits_scanned: 2,
            output_bytes: 150,
          }),
        }
      }
      return {
        json: historyPageResponse({
          entries: [historyPageEntry('1'.repeat(40), 'FIRST PARTIAL ENTRY')],
          has_next: true,
          range_exhausted: false,
          complete: false,
          truncated: false,
          shallow: true,
          incomplete_reasons: ['shallow_repository'],
          next_page_token: 'tok-partial',
        }),
      }
    },
  })
  await page.goto(`./?path=src/systemcalls.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-entry')).toHaveCount(1)
  const partial = page.locator('.file-history-partial')
  await expect(partial).toBeVisible()
  await expect(partial).toHaveAttribute('data-complete', 'false')
  await expect(partial.locator('.file-history-partial-shallow')).toBeVisible()
  await expect(partial.locator('.file-history-partial-scan')).toHaveCount(0)
  await expect(partial.locator('.file-history-partial-bytes')).toHaveCount(0)
  await expect(page.locator('.file-history-complete')).toHaveCount(0)
  await expect(page.locator('.file-history-more')).toBeVisible()

  await page.locator('.file-history-more').click()
  await expect(page.locator('.file-history-entry')).toHaveCount(2)
  await expect(page.locator('.file-history-entry').nth(0)).toContainText(
    'FIRST PARTIAL ENTRY',
  )
  await expect(page.locator('.file-history-entry').nth(1)).toContainText(
    'SECOND PARTIAL ENTRY',
  )
  await expect(partial).toHaveAttribute(
    'data-incomplete-reasons',
    'commit_scan_limit_reached,output_byte_limit_reached,shallow_repository',
  )
  await expect(partial.locator('.file-history-partial-scan')).toBeVisible()
  await expect(partial.locator('.file-history-partial-scan')).toContainText(
    'commit_scan_limit_reached',
  )
  await expect(partial.locator('.file-history-partial-bytes')).toBeVisible()
  await expect(partial.locator('.file-history-partial-bytes')).toContainText(
    'output_byte_limit_reached',
  )
  await expect(partial.locator('.file-history-partial-shallow')).toBeVisible()
  await expect(partial.locator('.file-history-partial-shallow')).toContainText(
    'shallow_repository',
  )
  await expect(page.locator('.file-history-complete')).toHaveCount(0)
  await expect(page.locator('.file-history-more')).toHaveCount(0)
  await expect(page.locator('.file-history-restart')).toHaveCount(0)
})

test('file history pages map typed errors, never auto-retry, and restart replaces from the first page', async ({
  page,
}) => {
  const errors = [
    {
      status: 409,
      code: 'file_history_page_conflict',
      title: 'History page position conflict',
    },
    {
      status: 409,
      code: 'file_history_page_mismatch',
      title: 'History page token mismatch',
    },
    {
      status: 409,
      code: 'file_history_pages_unavailable',
      title: 'Paged history unavailable',
    },
    {
      status: 410,
      code: 'file_history_page_unavailable',
      title: 'History page unavailable',
    },
    {
      status: 400,
      code: 'invalid_page_token',
      title: 'Invalid history page token',
    },
    {
      status: 500,
      code: 'internal',
      title: 'History request failed',
    },
  ]
  let currentError = errors[0]
  let initialCount = 0
  const initialRequests: URL[] = []
  const continuationRequests: URL[] = []
  await installMocks(page, {
    fileHistoryPagesCapability: true,
    fileHistoryPages: (url) => {
      const token = url.searchParams.get('page_token')
      if (token) {
        continuationRequests.push(url)
        return {
          status: currentError.status,
          json: { error: `fixture ${currentError.code}`, code: currentError.code },
        }
      }
      initialRequests.push(url)
      initialCount += 1
      return {
        json: historyPageResponse({
          entries: [
            historyPageEntry(
              `${'0'.repeat(39)}${initialCount}`,
              `Initial session ${initialCount}`,
            ),
          ],
          has_next: true,
          range_exhausted: false,
          complete: false,
          next_page_token: `tok-${initialCount}`,
        }),
      }
    },
  })
  await page.goto(`./?path=src/systemcalls.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-entry')).toHaveCount(1)
  await expect(page.locator('.file-history-entry')).toContainText('Initial session 1')
  for (let i = 0; i < errors.length; i += 1) {
    currentError = errors[i]
    const before = continuationRequests.length
    await page.locator('.file-history-more').click()
    const box = page.locator('.file-history-page-error')
    await expect(box).toBeVisible()
    await expect(box).toHaveAttribute('data-error-code', errors[i].code)
    await expect(box).toContainText(errors[i].title)
    await expect(box).toContainText(`(${errors[i].code})`)
    await expect(page.locator('.file-history-entry')).toHaveCount(1)
    await expect(page.locator('.file-history-entry')).toContainText(
      `Initial session ${initialCount}`,
    )
    await expect(page.locator('.file-history-more')).toHaveCount(0)
    await expect(page.locator('.file-history-restart')).toBeVisible()
    expect(continuationRequests).toHaveLength(before + 1)
    await page.waitForTimeout(80)
    expect(continuationRequests).toHaveLength(before + 1)

    const previousSession = initialCount
    const nextSession = initialCount + 1
    await page.locator('.file-history-restart').click()
    await expect(page.locator('.file-history-entry')).toContainText(
      `Initial session ${nextSession}`,
    )
    await expect(page.locator('.file-history-entry')).not.toContainText(
      `Initial session ${previousSession}`,
    )
    await expect(page.locator('.file-history-page-error')).toHaveCount(0)
    await expect(page.locator('.file-history-restart')).toHaveCount(0)
    await expect(page.locator('.file-history-more')).toBeVisible()
    expect(initialRequests).toHaveLength(initialCount)
    const restartRequest = initialRequests[initialRequests.length - 1]
    expect([...restartRequest.searchParams.keys()].sort()).toEqual([
      'path',
      'snapshot_id',
    ])
    expect(restartRequest.searchParams.get('page_token')).toBeNull()
    expect(restartRequest.searchParams.get('path')).toBe('src/systemcalls.c')
    expect(restartRequest.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  }
})

test('file history pages restart failure keeps old entries and only success replaces atomically', async ({
  page,
}) => {
  const oldEntries = Array.from({ length: 20 }, (_, index) =>
    historyPageEntry(
      `${(index + 1).toString(16).padStart(40, '0')}`,
      `OLD ENTRY ${index + 1}`,
    ),
  )
  const newEntries = Array.from({ length: 20 }, (_, index) =>
    historyPageEntry(
      `${(index + 101).toString(16).padStart(40, '0')}`,
      `NEW ENTRY ${index + 1}`,
    ),
  )
  let initialCount = 0
  let holdNextRestart = false
  let releaseRestart!: () => void
  let restartGate = Promise.resolve()
  let markRestartStarted: (() => void) | null = null
  let restartStarted = Promise.resolve()
  const initialRequests: URL[] = []
  const continuationRequests: URL[] = []
  await installMocks(page, {
    fileHistoryPagesCapability: true,
    fileHistoryPagesGate: (url) => {
      if (holdNextRestart && !url.searchParams.has('page_token')) {
        holdNextRestart = false
        markRestartStarted?.()
        return restartGate
      }
      return Promise.resolve()
    },
    fileHistoryPages: (url) => {
      if (url.searchParams.has('page_token')) {
        continuationRequests.push(url)
        return {
          status: 409,
          json: { error: 'position conflict', code: 'file_history_page_conflict' },
        }
      }
      initialRequests.push(url)
      initialCount += 1
      if (initialCount === 1) {
        return {
          json: historyPageResponse({
            entries: oldEntries,
            has_next: true,
            range_exhausted: false,
            complete: false,
            next_page_token: 'old-token',
          }),
        }
      }
      if (initialCount === 2) {
        return {
          status: 500,
          json: { error: 'restart failed transiently', code: 'internal' },
        }
      }
      return {
        json: historyPageResponse({
          entries: newEntries,
          has_next: true,
          range_exhausted: false,
          complete: false,
          next_page_token: 'new-token',
        }),
      }
    },
  })
  await page.goto(`./?path=src/systemcalls.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-entry')).toHaveCount(20)
  await expect(page.locator('.file-history-entry').first()).toContainText('OLD ENTRY 1')
  await expect(page.locator('.file-history-entry').last()).toContainText('OLD ENTRY 20')

  // Continuation fails: entries stay readable, error + Restart shown.
  await page.locator('.file-history-more').click()
  await expect(page.locator('.file-history-page-error')).toHaveAttribute(
    'data-error-code',
    'file_history_page_conflict',
  )
  await expect(page.locator('.file-history-entry')).toHaveCount(20)
  await expect(page.locator('.file-history-restart')).toBeVisible()
  expect(continuationRequests).toHaveLength(1)

  // First Restart stays in the same panel: while reloading, the old 20 rows
  // remain; when the fresh first page fails they are STILL preserved with the
  // new error and Restart remains available.
  holdNextRestart = true
  restartGate = new Promise<void>((resolve) => {
    releaseRestart = resolve
  })
  restartStarted = new Promise<void>((resolve) => {
    markRestartStarted = resolve
  })
  await page.locator('.file-history-restart').click()
  await restartStarted
  await expect(page.locator('.file-history-restart-loading')).toBeVisible()
  await expect(page.locator('.file-history-entry')).toHaveCount(20)
  await expect(page.locator('.file-history-entry').first()).toContainText('OLD ENTRY 1')
  releaseRestart()
  await expect(page.locator('.file-history-page-error')).toHaveAttribute(
    'data-error-code',
    'internal',
  )
  await expect(page.locator('.file-history-page-error')).toContainText('History request failed')
  await expect(page.locator('.file-history-entry')).toHaveCount(20)
  await expect(page.locator('.file-history-entry').first()).toContainText('OLD ENTRY 1')
  await expect(page.locator('.file-history-entry').last()).toContainText('OLD ENTRY 20')
  await expect(page.locator('.file-history-restart')).toBeVisible()
  expect(initialRequests).toHaveLength(2)

  // Second Restart succeeds: atomically replaces the list with the fresh
  // first page (20 new rows, never 40 / never appended to the old session).
  await page.locator('.file-history-restart').click()
  await expect(page.locator('.file-history-entry')).toHaveCount(20)
  await expect(page.locator('.file-history-entry').first()).toContainText('NEW ENTRY 1')
  await expect(page.locator('.file-history-entry').last()).toContainText('NEW ENTRY 20')
  await expect(page.locator('.file-history-panel')).not.toContainText('OLD ENTRY')
  await expect(page.locator('.file-history-page-error')).toHaveCount(0)
  await expect(page.locator('.file-history-restart-loading')).toHaveCount(0)
  await expect(page.locator('.file-history-body')).toHaveAttribute('data-pages-loaded', '1')
  await expect(page.locator('.file-history-more')).toBeVisible()
  expect(initialRequests).toHaveLength(3)
  for (const url of initialRequests) {
    expect([...url.searchParams.keys()].sort()).toEqual(['path', 'snapshot_id'])
    expect(url.searchParams.get('page_token')).toBeNull()
    expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(url.searchParams.get('path')).toBe('src/systemcalls.c')
  }
  expect(continuationRequests).toHaveLength(1)
})

test('history restart in-flight ignores repeated File history clicks and replaces once', async ({
  page,
}) => {
  const oldEntries = Array.from({ length: 20 }, (_, index) =>
    historyPageEntry(
      `${(index + 1).toString(16).padStart(40, '0')}`,
      `RESTART OLD ${index + 1}`,
    ),
  )
  const newEntries = Array.from({ length: 20 }, (_, index) =>
    historyPageEntry(
      `${(index + 101).toString(16).padStart(40, '0')}`,
      `RESTART NEW ${index + 1}`,
    ),
  )
  let initialCount = 0
  let holdRestart = false
  let releaseRestart!: () => void
  let restartGate = Promise.resolve()
  let markRestartStarted: (() => void) | null = null
  let restartStarted = Promise.resolve()
  const initialRequests: URL[] = []
  const continuationRequests: URL[] = []
  await installMocks(page, {
    fileHistoryPagesCapability: true,
    fileHistoryPagesGate: (url) => {
      if (!url.searchParams.has('page_token')) initialRequests.push(url)
      if (holdRestart && !url.searchParams.has('page_token')) {
        holdRestart = false
        markRestartStarted?.()
        return restartGate
      }
      return Promise.resolve()
    },
    fileHistoryPages: (url) => {
      const token = url.searchParams.get('page_token')
      if (token) {
        continuationRequests.push(url)
        return {
          status: 409,
          json: { error: 'position conflict', code: 'file_history_page_conflict' },
        }
      }
      initialCount += 1
      const path = url.searchParams.get('path') ?? 'src/systemcalls.c'
      if (initialCount === 1) {
        return {
          json: historyPageResponse({
            path,
            entries: oldEntries,
            has_next: true,
            range_exhausted: false,
            complete: false,
            next_page_token: 'old-token',
          }),
        }
      }
      if (initialCount === 2) {
        return {
          json: historyPageResponse({
            path,
            entries: newEntries,
            has_next: true,
            range_exhausted: false,
            complete: false,
            next_page_token: 'new-token',
          }),
        }
      }
      return {
        json: historyPageResponse({
          path,
          entries: [
            historyPageEntry(
              `${initialCount}`.padStart(40, '0'),
              `REBUILT ${initialCount} FOR ${path}`,
            ),
          ],
          has_next: false,
          range_exhausted: true,
          complete: true,
          next_page_token: null,
        }),
      }
    },
  })
  await page.goto(`./?path=src/systemcalls.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-entry')).toHaveCount(20)
  await page.locator('.file-history-more').click()
  await expect(page.locator('.file-history-page-error')).toHaveAttribute(
    'data-error-code',
    'file_history_page_conflict',
  )
  await expect(page.locator('.file-history-entry')).toHaveCount(20)

  holdRestart = true
  restartGate = new Promise<void>((resolve) => {
    releaseRestart = resolve
  })
  restartStarted = new Promise<void>((resolve) => {
    markRestartStarted = resolve
  })
  await page.locator('.file-history-restart').click()
  await restartStarted
  await expect(page.locator('.file-history-restart-loading')).toBeVisible()
  await expect(page.locator('.file-history-entry')).toHaveCount(20)
  await expect(page.locator('.file-history-entry').first()).toContainText('RESTART OLD 1')
  await expect(page.locator('.file-history-more')).toHaveCount(0)
  expect(initialRequests).toHaveLength(2)

  // Repeated clicks on the filebar File history entry while the in-panel
  // Restart is in flight must not rebuild the panel, clear old rows, bump
  // identity, or send another first-page request.
  await page.locator('.file-history-open').evaluate((element: HTMLButtonElement) => {
    element.click()
    element.click()
  })
  await page.waitForTimeout(80)
  await expect(page.locator('.file-history-panel')).toHaveCount(1)
  await expect(page.locator('.file-history-entry')).toHaveCount(20)
  await expect(page.locator('.file-history-entry').first()).toContainText('RESTART OLD 1')
  await expect(page.locator('.file-history-restart-loading')).toBeVisible()
  await expect(page.locator('.file-history-more')).toHaveCount(0)
  expect(initialRequests).toHaveLength(2)
  expect(continuationRequests).toHaveLength(1)

  releaseRestart()
  await expect(page.locator('.file-history-entry')).toHaveCount(20)
  await expect(page.locator('.file-history-entry').first()).toContainText('RESTART NEW 1')
  await expect(page.locator('.file-history-entry').last()).toContainText('RESTART NEW 20')
  await expect(page.locator('.file-history-panel')).not.toContainText('RESTART OLD')
  await expect(page.locator('.file-history-body')).toHaveCount(1)
  await expect(page.locator('.file-history-entries')).toHaveCount(1)
  await expect(page.locator('.file-history-page-error')).toHaveCount(0)
  await expect(page.locator('.file-history-restart-loading')).toHaveCount(0)
  await expect(page.locator('.file-history-body')).toHaveAttribute('data-pages-loaded', '1')
  await expect(page.locator('.file-history-more')).toBeVisible()
  expect(initialRequests).toHaveLength(2)

  // Closing and reopening still rebuilds a fresh panel/session, and switching
  // to another file still discards the old list and opens a new history.
  await page.locator('.file-history-close').click()
  await expect(page.locator('.file-history-panel')).toHaveCount(0)
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-entry')).toHaveCount(1)
  await expect(page.locator('.file-history-entry')).toContainText(
    'REBUILT 3 FOR src/systemcalls.c',
  )
  expect(initialRequests).toHaveLength(3)
  await page.locator('#filebar .file-link', { hasText: 'src' }).click()
  await expect(page.locator('.dir-row', { hasText: 'two.c' })).toBeVisible()
  await page.locator('.dir-row', { hasText: 'two.c' }).click()
  await expect(page.locator('#filebar')).toContainText('two.c')
  await expect(page.locator('.cm-content')).toContainText('void fast')
  await expect(page.locator('.file-history-panel')).toHaveCount(0)
  await expect(page.locator('.file-history-entry')).toHaveCount(0)
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-entry')).toHaveCount(1)
  await expect(page.locator('.file-history-entry')).toContainText(
    'REBUILT 4 FOR src/two.c',
  )
  expect(initialRequests).toHaveLength(4)
})

test('file history pages keyboard Enter keeps focus on pagination and terminal state', async ({
  page,
}) => {
  let release1!: () => void
  let release2!: () => void
  const gate1 = new Promise<void>((resolve) => {
    release1 = resolve
  })
  const gate2 = new Promise<void>((resolve) => {
    release2 = resolve
  })
  let started1!: () => void
  let started2!: () => void
  const start1 = new Promise<void>((resolve) => {
    started1 = resolve
  })
  const start2 = new Promise<void>((resolve) => {
    started2 = resolve
  })
  const tokenRequests: string[] = []
  await installMocks(page, {
    fileHistoryPagesCapability: true,
    fileHistoryPagesGate: (url) => {
      const token = url.searchParams.get('page_token')
      if (token) tokenRequests.push(token)
      if (token === 'tok-1') {
        started1()
        return gate1
      }
      if (token === 'tok-2') {
        started2()
        return gate2
      }
      return Promise.resolve()
    },
    fileHistoryPages: (url) => {
      const token = url.searchParams.get('page_token')
      if (token === 'tok-1') {
        return {
          json: historyPageResponse({
            entries: [historyPageEntry('3'.repeat(40), 'KEYBOARD PAGE TWO')],
            has_next: true,
            range_exhausted: false,
            complete: false,
            next_page_token: 'tok-2',
          }),
        }
      }
      if (token === 'tok-2') {
        return {
          json: historyPageResponse({
            entries: [historyPageEntry('4'.repeat(40), 'KEYBOARD PAGE THREE')],
            has_next: false,
            range_exhausted: true,
            complete: true,
            next_page_token: null,
          }),
        }
      }
      return {
        json: historyPageResponse({
          entries: [
            historyPageEntry('1'.repeat(40), 'KEYBOARD PAGE ONE A'),
            historyPageEntry('2'.repeat(40), 'KEYBOARD PAGE ONE B'),
          ],
          has_next: true,
          range_exhausted: false,
          complete: false,
          next_page_token: 'tok-1',
        }),
      }
    },
  })
  await page.goto(`./?path=src/systemcalls.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-entry')).toHaveCount(2)
  await page.locator('.file-history-more').focus()
  await page.keyboard.press('Enter')
  await start1
  expect(tokenRequests).toEqual(['tok-1'])
  await expect(page.locator('.file-history-more')).toHaveAttribute('aria-disabled', 'true')
  expect(
    await page.evaluate(() =>
      (document.activeElement as HTMLElement | null)?.classList.contains(
        'file-history-more',
      ),
    ),
  ).toBe(true)
  // A second Enter while in-flight is ignored (one request for this page).
  await page.keyboard.press('Enter')
  await page.waitForTimeout(60)
  expect(tokenRequests).toEqual(['tok-1'])
  release1()
  await expect(page.locator('.file-history-entry')).toHaveCount(3)
  await expect(page.locator('.file-history-entry').nth(2)).toContainText(
    'KEYBOARD PAGE TWO',
  )
  expect(
    await page.evaluate(() =>
      (document.activeElement as HTMLElement | null)?.classList.contains(
        'file-history-more',
      ),
    ),
  ).toBe(true)
  await expect(page.locator('.file-history-more')).toHaveAttribute('aria-disabled', 'false')

  await page.keyboard.press('Enter')
  await start2
  expect(tokenRequests).toEqual(['tok-1', 'tok-2'])
  release2()
  await expect(page.locator('.file-history-entry')).toHaveCount(4)
  await expect(page.locator('.file-history-complete')).toBeVisible()
  await expect(page.locator('.file-history-more')).toHaveCount(0)
  const terminalFocus = await page.evaluate(() => {
    const active = document.activeElement as HTMLElement | null
    return {
      isBody: active === document.body,
      inPanel: active?.closest('.file-history-panel') != null,
      className: active?.className ?? '',
    }
  })
  expect(terminalFocus.isBody).toBe(false)
  expect(terminalFocus.inPanel).toBe(true)
  expect(terminalFocus.className).toContain('file-history-status')
})

test('history page focus moved elsewhere is not stolen and errors keep focus in panel', async ({
  page,
}) => {
  let release!: () => void
  const gate = new Promise<void>((resolve) => {
    release = resolve
  })
  let started!: () => void
  const start = new Promise<void>((resolve) => {
    started = resolve
  })
  await installMocks(page, {
    fileHistoryPagesCapability: true,
    fileHistoryPagesGate: (url) => {
      if (url.searchParams.get('page_token') === 'tok-1') {
        started()
        return gate
      }
      return Promise.resolve()
    },
    fileHistoryPages: (url) => {
      const token = url.searchParams.get('page_token')
      if (token === 'tok-1') {
        return {
          json: historyPageResponse({
            entries: [historyPageEntry('3'.repeat(40), 'MOVED FOCUS PAGE TWO')],
            has_next: true,
            range_exhausted: false,
            complete: false,
            next_page_token: 'tok-2',
          }),
        }
      }
      if (token === 'tok-2') {
        return {
          status: 409,
          json: { error: 'position conflict', code: 'file_history_page_conflict' },
        }
      }
      return {
        json: historyPageResponse({
          entries: [
            historyPageEntry('1'.repeat(40), 'MOVED FOCUS PAGE ONE A'),
            historyPageEntry('2'.repeat(40), 'MOVED FOCUS PAGE ONE B'),
          ],
          has_next: true,
          range_exhausted: false,
          complete: false,
          next_page_token: 'tok-1',
        }),
      }
    },
  })
  await page.goto(`./?path=src/systemcalls.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-entry')).toHaveCount(2)
  await page.locator('.file-history-more').focus()
  await page.keyboard.press('Enter')
  await start
  await page.locator('.file-history-close').focus()
  release()
  await expect(page.locator('.file-history-entry')).toHaveCount(3)
  expect(
    await page.evaluate(() =>
      (document.activeElement as HTMLElement | null)?.classList.contains(
        'file-history-close',
      ),
    ),
  ).toBe(true)

  await page.locator('.file-history-more').focus()
  await page.keyboard.press('Enter')
  await expect(page.locator('.file-history-page-error')).toHaveAttribute(
    'data-error-code',
    'file_history_page_conflict',
  )
  await expect(page.locator('.file-history-entry')).toHaveCount(3)
  const errorFocus = await page.evaluate(() => {
    const active = document.activeElement as HTMLElement | null
    return {
      isBody: active === document.body,
      inPanel: active?.closest('.file-history-panel') != null,
      className: active?.className ?? '',
    }
  })
  expect(errorFocus.isBody).toBe(false)
  expect(errorFocus.inPanel).toBe(true)
  expect(errorFocus.className).toContain('file-history-restart')
})

test('delayed history page response is dropped after switching file and Back', async ({
  page,
}) => {
  let release!: () => void
  const gate = new Promise<void>((resolve) => {
    release = resolve
  })
  let started!: () => void
  const continuationStarted = new Promise<void>((resolve) => {
    started = resolve
  })
  await installMocks(page, {
    fileHistoryPagesCapability: true,
    fileHistoryPagesGate: (url) => {
      if (url.searchParams.get('page_token') === 'tok-A1') {
        started()
        return gate
      }
      return Promise.resolve()
    },
    fileHistoryPages: (url) => {
      const token = url.searchParams.get('page_token')
      if (token === 'tok-A1') {
        return {
          json: historyPageResponse({
            entries: [historyPageEntry('c'.repeat(40), 'STALE PAGE TWO MUST NOT WIN')],
            has_next: false,
            range_exhausted: true,
            complete: true,
            next_page_token: null,
          }),
        }
      }
      return {
        json: historyPageResponse({
          entries: [historyPageEntry('b'.repeat(40), 'INITIAL HISTORY PAGE')],
          has_next: true,
          range_exhausted: false,
          complete: false,
          next_page_token: 'tok-A1',
        }),
      }
    },
  })
  await page.goto(`./?path=src/systemcalls.c&line=4&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-entry')).toHaveCount(1)
  await page.locator('.file-history-more').click()
  await expect(page.locator('.file-history-more')).toHaveAttribute('aria-disabled', 'true')
  await continuationStarted

  // Switch to another file on the same pinned snapshot while the continuation
  // response is held.
  await page.locator('#filebar .file-link', { hasText: 'src' }).click()
  await expect(page.locator('.dir-row', { hasText: 'two.c' })).toBeVisible()
  await page.locator('.dir-row', { hasText: 'two.c' }).click()
  await expect(page.locator('#filebar')).toContainText('two.c')
  await expect(page.locator('.cm-content')).toContainText('void fast')
  const twoUrl = page.url()
  // Cross-file navigation discards the old list immediately; preserved-list
  // restart semantics apply only to same-file/same-pin in-panel failures.
  await expect(page.locator('.file-history-panel')).toHaveCount(0)
  await expect(page.locator('.file-history-entry')).toHaveCount(0)
  release()
  await page.waitForTimeout(120)
  await expect(page.locator('.file-history-panel')).toHaveCount(0)
  await expect(page.locator('.file-history-entry')).toHaveCount(0)
  await expect(page.locator('#filebar')).toContainText('two.c')
  await expect(page.locator('.cm-content')).toContainText('void fast')
  expect(page.url()).toBe(twoUrl)

  // Back restores the directory then the original pinned file; the stale
  // continuation must not resurrect the panel or append any entry.
  await page.goBack()
  await expect(page.locator('.dir-row', { hasText: 'systemcalls.c' })).toBeVisible()
  await page.goBack()
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('.cm-content')).toContainText('panic')
  await expect(page.locator('.file-history-panel')).toHaveCount(0)
  await expect(page.locator('.file-history-entry')).toHaveCount(0)
  const backUrl = new URL(page.url())
  expect(backUrl.searchParams.get('path')).toBe('src/systemcalls.c')
  expect(backUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
})

test('closing and reopening the same path uses a new session and drops old delayed success', async ({
  page,
}) => {
  let releaseOld!: () => void
  const oldGate = new Promise<void>((resolve) => {
    releaseOld = resolve
  })
  let startedOld!: () => void
  const oldStarted = new Promise<void>((resolve) => {
    startedOld = resolve
  })
  let initialCount = 0
  const tokenRequests: string[] = []
  await installMocks(page, {
    fileHistoryPagesCapability: true,
    fileHistoryPagesGate: (url) => {
      if (url.searchParams.get('page_token') === 'old-token') {
        startedOld()
        return oldGate
      }
      return Promise.resolve()
    },
    fileHistoryPages: (url) => {
      const token = url.searchParams.get('page_token')
      if (token) {
        tokenRequests.push(token)
        if (token === 'old-token') {
          return {
            json: historyPageResponse({
              entries: [historyPageEntry('d'.repeat(40), 'STALE OLD PAGE TWO')],
              has_next: false,
              range_exhausted: true,
              complete: true,
              next_page_token: null,
            }),
          }
        }
        return {
          json: historyPageResponse({
            entries: [historyPageEntry('f'.repeat(40), 'NEW PAGE TWO')],
            has_next: false,
            range_exhausted: true,
            complete: true,
            next_page_token: null,
          }),
        }
      }
      initialCount += 1
      if (initialCount === 1) {
        return {
          json: historyPageResponse({
            entries: [historyPageEntry('e'.repeat(40), 'OLD INITIAL PAGE ONE')],
            has_next: true,
            range_exhausted: false,
            complete: false,
            next_page_token: 'old-token',
          }),
        }
      }
      return {
        json: historyPageResponse({
          entries: [historyPageEntry('1'.repeat(40), 'NEW INITIAL PAGE ONE')],
          has_next: true,
          range_exhausted: false,
          complete: false,
          next_page_token: 'new-token',
        }),
      }
    },
  })
  await page.goto(`./?path=src/systemcalls.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-entry')).toContainText('OLD INITIAL PAGE ONE')
  const oldUrl = page.url()
  await page.locator('.file-history-more').click()
  await oldStarted
  await page.locator('.file-history-close').click()
  await expect(page.locator('.file-history-panel')).toHaveCount(0)
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-entry')).toHaveCount(1)
  await expect(page.locator('.file-history-entry')).toContainText('NEW INITIAL PAGE ONE')
  await expect(page.locator('.file-history-entry')).not.toContainText('OLD INITIAL PAGE ONE')
  releaseOld()
  await page.waitForTimeout(120)
  await expect(page.locator('.file-history-entry')).toHaveCount(1)
  await expect(page.locator('.file-history-entry')).toContainText('NEW INITIAL PAGE ONE')
  await expect(page.locator('.file-history-panel')).not.toContainText('STALE OLD PAGE TWO')
  await expect(page.locator('.file-history-body')).toHaveAttribute('data-pages-loaded', '1')
  await expect(page.locator('.file-history-page-error')).toHaveCount(0)
  await expect(page.locator('.file-history-more')).toBeEnabled()
  await page.locator('.file-history-more').click()
  await expect(page.locator('.file-history-entry')).toHaveCount(2)
  await expect(page.locator('.file-history-entry').nth(0)).toContainText('NEW INITIAL PAGE ONE')
  await expect(page.locator('.file-history-entry').nth(1)).toContainText('NEW PAGE TWO')
  await expect(page.locator('.file-history-complete')).toBeVisible()
  expect(tokenRequests).toEqual(['old-token', 'new-token'])
  expect(page.url()).toBe(oldUrl)
})

test('delayed old history page error cannot overwrite a reopened same-path panel', async ({
  page,
}) => {
  let releaseOld!: () => void
  const oldGate = new Promise<void>((resolve) => {
    releaseOld = resolve
  })
  let startedOld!: () => void
  const oldStarted = new Promise<void>((resolve) => {
    startedOld = resolve
  })
  let initialCount = 0
  await installMocks(page, {
    fileHistoryPagesCapability: true,
    fileHistoryPagesGate: (url) => {
      if (url.searchParams.get('page_token') === 'old-error-token') {
        startedOld()
        return oldGate
      }
      return Promise.resolve()
    },
    fileHistoryPages: (url) => {
      const token = url.searchParams.get('page_token')
      if (token === 'old-error-token') {
        return {
          status: 409,
          json: { error: 'old page conflict', code: 'file_history_page_conflict' },
        }
      }
      if (token === 'new-token') {
        return {
          json: historyPageResponse({
            entries: [historyPageEntry('3'.repeat(40), 'NEW SECOND PAGE')],
            has_next: false,
            range_exhausted: true,
            complete: true,
            next_page_token: null,
          }),
        }
      }
      initialCount += 1
      if (initialCount === 1) {
        return {
          json: historyPageResponse({
            entries: [historyPageEntry('1'.repeat(40), 'FIRST OPEN ENTRY')],
            has_next: true,
            range_exhausted: false,
            complete: false,
            next_page_token: 'old-error-token',
          }),
        }
      }
      return {
        json: historyPageResponse({
          entries: [historyPageEntry('2'.repeat(40), 'REOPENED ENTRY')],
          has_next: true,
          range_exhausted: false,
          complete: false,
          next_page_token: 'new-token',
        }),
      }
    },
  })
  await page.goto(`./?path=src/systemcalls.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-entry')).toContainText('FIRST OPEN ENTRY')
  await page.locator('.file-history-more').click()
  await oldStarted
  await page.locator('.file-history-close').click()
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-entry')).toContainText('REOPENED ENTRY')
  releaseOld()
  await page.waitForTimeout(120)
  await expect(page.locator('.file-history-entry')).toHaveCount(1)
  await expect(page.locator('.file-history-entry')).toContainText('REOPENED ENTRY')
  await expect(page.locator('.file-history-page-error')).toHaveCount(0)
  await expect(page.locator('.file-history-error')).toHaveCount(0)
  await expect(page.locator('.file-history-more')).toBeEnabled()
  await page.locator('.file-history-more').click()
  await expect(page.locator('.file-history-entry')).toHaveCount(2)
  await expect(page.locator('.file-history-entry').nth(1)).toContainText('NEW SECOND PAGE')
  await expect(page.locator('.file-history-complete')).toBeVisible()
})

test('file blame is explicit, uses the rendered pin/path/loaded range, and renders ordered attribution', async ({
  page,
}) => {
  const requests: string[] = []
  const lines = [1, 2, 3, 4, 5].map((line) => ({
    line_number: line,
    commit: line === 2 ? '2'.repeat(40) : '1'.repeat(40),
    source_path: line === 2 ? 'src/source from porcelain.c' : 'src/systemcalls.c',
    original_line: line + 10,
  }))
  await installMocks(page, {
    fileBlameDelayMs: 80,
    fileBlame: (url) => {
      requests.push(url.toString())
      return {
        json: {
          snapshot_id: SNAPSHOT,
          recorded_commit: '1'.repeat(40),
          path: url.searchParams.get('path') ?? '',
          start_line: Number(url.searchParams.get('start_line')),
          end_line: Number(url.searchParams.get('end_line')),
          max_lines: 200,
          max_output_bytes: 262144,
          timeout_ms: 5000,
          lines,
          output_bytes: 512,
          complete: true,
          truncated: false,
          shallow: false,
          moves_copies_followed: false,
          attribution_note:
            'default git blame semantics for the pinned commit and literal path; no -M/-C move/copy detection',
          incomplete_reasons: [],
        },
      }
    },
  })
  await page.goto(`./?path=src/systemcalls.c&line=4&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  const initialUrl = page.url()
  expect(requests).toHaveLength(0)
  await page.locator('.file-blame-open').click()
  await expect(page.locator('.file-blame-panel')).toBeVisible()
  await expect(page.locator('.file-blame-loading')).toBeVisible()
  await expect(page.locator('.file-blame-title')).toHaveText('File blame')
  await expect(page.locator('.file-blame-line')).toHaveCount(5)
  expect(requests).toHaveLength(1)
  const requestUrl = new URL(requests[0])
  expect(requestUrl.pathname).toContain('/api/v1/file/blame')
  // Exactly four query parameters: no budget/root/commit/extra parameter.
  expect([...requestUrl.searchParams.keys()].sort()).toEqual([
    'end_line',
    'path',
    'snapshot_id',
    'start_line',
  ])
  expect(requestUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(requestUrl.searchParams.get('path')).toBe('src/systemcalls.c')
  // Loaded window lines 1-5 (the trailing empty split for final newline is
  // not a Git line) -> 1-based closed range 1..5.
  expect(requestUrl.searchParams.get('start_line')).toBe('1')
  expect(requestUrl.searchParams.get('end_line')).toBe('5')
  await expect(page.locator('.file-blame-subject')).toContainText(
    `Recorded commit ${'1'.repeat(40)}`,
  )
  await expect(page.locator('.file-blame-subject')).toContainText(`snapshot ${SNAPSHOT}`)
  await expect(page.locator('.file-blame-path')).toHaveText('src/systemcalls.c')
  const range = page.locator('.file-blame-range')
  await expect(range).toContainText('Loaded window lines 1–5')
  await expect(range).toContainText('blame request lines 1–5')
  await expect(range).toContainText('returned 5 lines')
  await expect(range).toContainText('max 200')
  await expect(range).toContainText('no full-file scan or pagination')
  await expect(page.locator('.file-blame-note')).toContainText('no -M/-C')
  const rows = page.locator('.file-blame-line')
  for (let i = 0; i < lines.length; i += 1) {
    const row = rows.nth(i)
    const entry = lines[i]
    await expect(row).toHaveAttribute('data-line-number', String(entry.line_number))
    await expect(row).toHaveAttribute('data-commit', entry.commit)
    await expect(row).toHaveAttribute('data-source-path', entry.source_path)
    await expect(row).toHaveAttribute('data-original-line', String(entry.original_line))
    await expect(row.locator('.file-blame-line-number')).toHaveText(String(entry.line_number))
    await expect(row.locator('.file-blame-line-commit')).toHaveText(entry.commit)
    await expect(row.locator('.file-blame-line-source')).toHaveText(entry.source_path)
    await expect(row.locator('.file-blame-line-original')).toContainText(
      `original line ${entry.original_line}`,
    )
    await expect(row.locator('a, button')).toHaveCount(0)
  }
  await expect(page.locator('.file-blame-partial')).toHaveCount(0)
  await expect(page.locator('.file-blame-complete')).toContainText('Complete within the returned bounds')
  await expect(page.locator('.file-blame-panel button', { hasText: /load more|next/i })).toHaveCount(0)
  expect(page.url()).toBe(initialUrl)
  await expect(page.locator('.cm-content')).toContainText('caller')
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')

  // Closing restores the empty panel without touching the file/URL.
  await page.locator('.file-blame-close').click()
  await expect(page.locator('.file-blame-panel')).toHaveCount(0)
  await expect(page.locator('.xref-empty')).toContainText('Cross references appear here')
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('.cm-content')).toContainText('panic')
  expect(page.url()).toBe(initialUrl)

  // Existing history panel still works; opening one panel closes the other.
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-panel')).toBeVisible()
  await page.locator('.file-blame-open').click()
  await expect(page.locator('.file-blame-panel')).toBeVisible()
  await expect(page.locator('.file-history-panel')).toHaveCount(0)
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-panel')).toBeVisible()
  await expect(page.locator('.file-blame-panel')).toHaveCount(0)
})

test('file blame partial keeps returned lines and separates shallow from output/time caps', async ({
  page,
}) => {
  const response = (
    url: URL,
    path: string,
    overrides: Partial<{
      complete: boolean
      truncated: boolean
      shallow: boolean
      incomplete_reasons: string[]
      lines: Array<Record<string, unknown>>
    }>,
  ) => {
    const startLine = Number(url.searchParams.get('start_line'))
    const endLine = Number(url.searchParams.get('end_line'))
    const requestedLines = []
    for (let line = startLine; line <= Math.min(endLine, startLine + 1); line += 1) {
      requestedLines.push({
        line_number: line,
        commit: line % 2 === 0 ? 'b'.repeat(40) : 'a'.repeat(40),
        source_path: path,
        original_line: line,
      })
    }
    return {
      status: 200,
      json: {
        snapshot_id: SNAPSHOT,
        recorded_commit: 'a'.repeat(40),
        path,
        start_line: startLine,
        end_line: endLine,
        max_lines: 200,
        max_output_bytes: 262144,
        timeout_ms: 5000,
        lines: requestedLines,
        output_bytes: 128,
        complete: true,
        truncated: false,
        shallow: false,
        moves_copies_followed: false,
        attribution_note: 'default git blame semantics; no -M/-C move/copy detection',
        incomplete_reasons: [],
        ...overrides,
      },
    }
  }
  await installMocks(page, {
    fileBlame: (url) => {
      const path = url.searchParams.get('path') ?? ''
      if (path === 'src/systemcalls.c') {
        return response(url, path, {
          complete: false,
          truncated: false,
          shallow: true,
          incomplete_reasons: ['shallow_repository'],
        })
      }
      if (path === 'src/defs.c') {
        return response(url, path, {
          complete: false,
          truncated: true,
          shallow: false,
          incomplete_reasons: ['output_byte_limit_reached'],
          lines: [
            { line_number: 1, commit: 'c'.repeat(40), source_path: path, original_line: 1 },
          ],
        })
      }
      return response(url, path, {
        complete: false,
        truncated: true,
        shallow: true,
        incomplete_reasons: ['shallow_repository', 'timeout_reached'],
      })
    },
  })

  // Shallow-only partial: incomplete, returned lines kept, no cap wording.
  await page.goto(`./?path=src/systemcalls.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.locator('.file-blame-open').click()
  const shallow = page.locator('.file-blame-partial')
  await expect(shallow).toBeVisible()
  await expect(shallow).toHaveAttribute('data-complete', 'false')
  await expect(shallow).toHaveAttribute('data-incomplete-reasons', 'shallow_repository')
  await expect(shallow.locator('.file-blame-partial-reasons')).toContainText(
    'shallow_repository',
  )
  await expect(shallow.locator('.file-blame-partial-shallow')).toContainText('shallow clone')
  await expect(shallow.locator('.file-blame-partial-shallow')).toContainText(
    'line attribution may be incomplete',
  )
  await expect(shallow.locator('.file-blame-partial-cap')).toHaveCount(0)
  await expect(shallow).not.toContainText(/cap/i)
  await expect(shallow).not.toContainText(/cut off/i)
  await expect(shallow).toContainText('not complete')
  await expect(page.locator('.file-blame-complete')).toHaveCount(0)
  await expect(page.locator('.file-blame-line')).toHaveCount(2)
  await expect(page.locator('.cm-content')).toContainText('panic')

  // Output/time cap partial: explicit cap wording, not shallow.
  await page.goto(`./?path=src/defs.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('defs.c')
  await page.locator('.file-blame-open').click()
  const capped = page.locator('.file-blame-partial')
  await expect(capped).toBeVisible()
  await expect(capped).toHaveAttribute('data-incomplete-reasons', 'output_byte_limit_reached')
  await expect(capped.locator('.file-blame-partial-cap')).toContainText('output/time cap')
  await expect(capped.locator('.file-blame-partial-cap')).toContainText('not complete')
  await expect(capped.locator('.file-blame-partial-cap')).toContainText('no pagination')
  await expect(capped.locator('.file-blame-partial-shallow')).toHaveCount(0)
  await expect(capped).not.toContainText('shallow')
  await expect(capped).toContainText('output_byte_limit_reached')
  await expect(page.locator('.file-blame-line')).toHaveCount(1)

  // Both shallow and cap/timeout reasons can coexist and both lines remain.
  await page.goto(`./?path=src/two.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('two.c')
  await page.locator('.file-blame-open').click()
  const both = page.locator('.file-blame-partial')
  await expect(both).toBeVisible()
  await expect(both).toHaveAttribute(
    'data-incomplete-reasons',
    'shallow_repository,timeout_reached',
  )
  await expect(both.locator('.file-blame-partial-shallow')).toBeVisible()
  await expect(both.locator('.file-blame-partial-cap')).toBeVisible()
  await expect(both.locator('.file-blame-partial-reasons')).toContainText('timeout_reached')
  await expect(page.locator('.file-blame-line')).toHaveCount(2)
})

test('file blame failure states stay distinct and keep the file readable', async ({
  page,
}) => {
  let mode = 'snapshot_mismatch'
  const responses: Record<string, { status: number; json: Record<string, unknown> }> = {
    snapshot_mismatch: {
      status: 409,
      json: { error: 'index snapshot changed', code: 'snapshot_mismatch' },
    },
    unavailable: {
      status: 409,
      json: { error: 'no fixed authorized local repository root is configured for blame', code: 'history_repository_unavailable' },
    },
    unsupported: {
      status: 409,
      json: { error: 'effective blame.* config is unsupported', code: 'history_repository_unsupported' },
    },
    object_missing: {
      status: 409,
      json: { error: 'blob missing', code: 'history_object_missing' },
    },
    server_error: {
      status: 500,
      json: { error: 'blame failed', code: 'internal' },
    },
    not_found: {
      status: 404,
      json: { error: 'path not found in snapshot', code: 'not_found' },
    },
  }
  await installMocks(page, { fileBlame: () => responses[mode] })

  // 409 snapshot mismatch is distinct from other unavailable errors.
  await page.goto(`./?path=src/systemcalls.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.locator('.file-blame-open').click()
  await expect(page.locator('.file-blame-snapshot-mismatch')).toBeVisible()
  await expect(page.locator('.file-blame-snapshot-mismatch')).toHaveAttribute(
    'data-error-code',
    'snapshot_mismatch',
  )
  await expect(page.locator('.file-blame-snapshot-mismatch')).toContainText('Snapshot mismatch')
  await expect(page.locator('.file-blame-unavailable')).toHaveCount(0)
  await expect(page.locator('.file-blame-line')).toHaveCount(0)
  await expect(page.locator('.file-blame-empty')).toHaveCount(0)
  await expect(page.locator('.file-blame-partial')).toHaveCount(0)
  await expect(page.locator('.cm-content')).toContainText('panic')

  for (const [key, expectedCode, expectedText] of [
    ['unavailable', 'history_repository_unavailable', 'File blame unavailable'],
    ['unsupported', 'history_repository_unsupported', 'File blame unavailable'],
    ['object_missing', 'history_object_missing', 'File blame unavailable'],
    ['server_error', 'internal', 'HTTP 500'],
    ['not_found', 'not_found', 'HTTP 404'],
  ] as const) {
    mode = key
    await page.goto(`./?path=src/two.c&snapshot_id=${SNAPSHOT}`)
    await expect(page.locator('#filebar')).toContainText('two.c')
    await page.locator('.file-blame-open').click()
    const box = page.locator('.file-blame-unavailable')
    await expect(box).toBeVisible()
    await expect(box).toHaveAttribute('data-error-code', expectedCode)
    await expect(box).toContainText(expectedText)
    await expect(page.locator('.file-blame-snapshot-mismatch')).toHaveCount(0)
    await expect(page.locator('.file-blame-line')).toHaveCount(0)
    await expect(page.locator('.file-blame-empty')).toHaveCount(0)
    await expect(page.locator('#filebar')).toContainText('two.c')
    await expect(page.locator('.cm-content')).toContainText('void fast')
    await expect(page.locator('.file-blame-close')).toBeVisible()
  }

  // An old-pin response (200 with wrong snapshot_id) is rejected as mismatch,
  // not rendered over the pinned view.
  mode = 'snapshot_mismatch'
  await page.goto(`./?path=src/two.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('two.c')
  await installMocks(page, {
    fileBlame: () => ({
      json: {
        snapshot_id: 'old-pin-snapshot',
        recorded_commit: 'a'.repeat(40),
        path: 'src/two.c',
        start_line: 1,
        end_line: 2,
        max_lines: 200,
        max_output_bytes: 262144,
        timeout_ms: 5000,
        lines: [{ line_number: 1, commit: 'a'.repeat(40), source_path: 'src/two.c', original_line: 1 }],
        output_bytes: 64,
        complete: true,
        truncated: false,
        shallow: false,
        moves_copies_followed: false,
        attribution_note: 'default semantics',
        incomplete_reasons: [],
      },
    }),
  })
  await page.locator('.file-blame-open').click()
  await expect(page.locator('.file-blame-snapshot-mismatch')).toBeVisible()
  await expect(page.locator('.file-blame-line')).toHaveCount(0)
  await expect(page.locator('.cm-content')).toContainText('void fast')
})

test('file blame capability unavailable and invalid loaded range send no request', async ({
  page,
}) => {
  let requests = 0
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/file/blame')) requests += 1
  })
  await installMocks(page, { fileBlameCapability: false })
  await page.goto(`./?path=src/systemcalls.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.locator('.file-blame-open').click()
  await expect(page.locator('.file-blame-unavailable')).toBeVisible()
  await expect(page.locator('.file-blame-unavailable')).toHaveAttribute(
    'data-error-code',
    'blame_capability_unavailable',
  )
  expect(requests).toBe(0)
  await expect(page.locator('.cm-content')).toContainText('panic')

  await installMocks(page)
  await page.goto(`./?path=src/empty.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('empty.c')
  await page.locator('.file-blame-open').click()
  await expect(page.locator('.file-blame-unavailable')).toBeVisible()
  await expect(page.locator('.file-blame-unavailable')).toHaveAttribute(
    'data-error-code',
    'blame_invalid_range',
  )
  expect(requests).toBe(0)
})

test('delayed blame response cannot overwrite another path, closed panel, or Back file', async ({
  page,
}) => {
  let release!: () => void
  const gate = new Promise<void>((resolve) => {
    release = resolve
  })
  let requests = 0
  await installMocks(page, {
    fileBlameGate: gate,
    fileBlame: (url) => {
      requests += 1
      const path = url.searchParams.get('path') ?? ''
      return {
        json: {
          snapshot_id: SNAPSHOT,
          recorded_commit: 'a'.repeat(40),
          path,
          start_line: 1,
          end_line: Number(url.searchParams.get('end_line')),
          max_lines: 200,
          max_output_bytes: 262144,
          timeout_ms: 5000,
          lines: [
            { line_number: 1, commit: 'a'.repeat(40), source_path: path, original_line: 1 },
          ],
          output_bytes: 64,
          complete: true,
          truncated: false,
          shallow: false,
          moves_copies_followed: false,
          attribution_note: 'STALE BLAME TEXT MUST NOT WIN',
          incomplete_reasons: [],
        },
      }
    },
  })
  await page.goto(`./?path=src/systemcalls.c&line=4&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  const started = page.waitForRequest((request) =>
    request.url().includes('/api/v1/file/blame'),
  )
  await page.locator('.file-blame-open').click()
  await expect(page.locator('.file-blame-loading')).toBeVisible()
  await started

  // Switch to another path on the same pinned snapshot while A is pending.
  await page.locator('#filebar .file-link', { hasText: 'src' }).click()
  await expect(page.locator('.dir-row', { hasText: 'two.c' })).toBeVisible()
  await page.locator('.dir-row', { hasText: 'two.c' }).click()
  await expect(page.locator('#filebar')).toContainText('two.c')
  await expect(page.locator('.cm-content')).toContainText('void fast')
  const twoUrl = page.url()
  release()
  await page.waitForTimeout(100)
  expect(requests).toBe(1)
  await expect(page.locator('.file-blame-panel')).toHaveCount(0)
  await expect(page.locator('.file-blame-line')).toHaveCount(0)
  await expect(page.locator('.xref-empty')).toContainText('Cross references appear here')
  await expect(page.locator('#filebar')).toContainText('two.c')
  await expect(page.locator('.cm-content')).toContainText('void fast')
  expect(page.url()).toBe(twoUrl)

  // Back returns to the directory, then the original pinned file readable.
  await page.goBack()
  await expect(page.locator('.dir-row', { hasText: 'systemcalls.c' })).toBeVisible()
  await page.goBack()
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('.cm-content')).toContainText('panic')
  const backUrl = new URL(page.url())
  expect(backUrl.searchParams.get('path')).toBe('src/systemcalls.c')
  expect(backUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  await expect(page.locator('.file-blame-panel')).toHaveCount(0)
})

test('delayed old-range blame response cannot overwrite a new loaded range of the same file', async ({
  page,
}) => {
  let release!: () => void
  const gate = new Promise<void>((resolve) => {
    release = resolve
  })
  const requests: URL[] = []
  await installMocks(page, {
    fileBlameGate: gate,
    fileBlame: (url) => {
      requests.push(url)
      const path = url.searchParams.get('path') ?? ''
      const start = Number(url.searchParams.get('start_line'))
      const end = Number(url.searchParams.get('end_line'))
      const lines = []
      for (let line = start; line <= Math.min(end, start + 3); line += 1) {
        lines.push({
          line_number: line,
          commit: 'a'.repeat(40),
          source_path: path,
          original_line: line,
        })
      }
      return {
        json: {
          snapshot_id: SNAPSHOT,
          recorded_commit: 'a'.repeat(40),
          path,
          start_line: start,
          end_line: end,
          max_lines: 200,
          max_output_bytes: 262144,
          timeout_ms: 5000,
          lines,
          output_bytes: 64,
          complete: true,
          truncated: false,
          shallow: false,
          moves_copies_followed: false,
          attribution_note: 'range race fixture',
          incomplete_reasons: [],
        },
      }
    },
  })
  await openApp(page)
  await page.locator('#search').fill('early')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit').first()).toHaveAttribute('aria-label', /src\/huge\.c/)
  await page.locator('.hit').first().click()
  await expect(page.locator('#filebar')).toContainText('huge.c')
  await expect(page.locator('#filebar')).toContainText('lines 1–5000 of 6000')
  const oldStarted = page.waitForRequest((request) =>
    request.url().includes('/api/v1/file/blame'),
  )
  await page.locator('.file-blame-open').click()
  await expect(page.locator('.file-blame-loading')).toBeVisible()
  await oldStarted

  // Reopen the same path in a different bounded line window while old range
  // (1..200) blame request is still pending.
  await page.locator('#search').fill('late')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit').first()).toHaveAttribute('aria-label', /src\/huge\.c/)
  await page.locator('.hit').first().click()
  await expect(page.locator('#filebar')).toContainText('lines 5001–6000 of 6000')
  release()
  await page.waitForTimeout(100)
  expect(requests).toHaveLength(1)
  await expect(page.locator('.file-blame-panel')).toHaveCount(0)

  await page.locator('.file-blame-open').click()
  await expect(page.locator('.file-blame-line')).toHaveCount(4)
  expect(requests).toHaveLength(2)
  expect(requests[0].searchParams.get('start_line')).toBe('1')
  expect(requests[0].searchParams.get('end_line')).toBe('200')
  expect(requests[1].searchParams.get('start_line')).toBe('5001')
  expect(requests[1].searchParams.get('end_line')).toBe('5200')
  await expect(page.locator('.file-blame-range')).toContainText('Loaded window lines 5001–6000')
  await expect(page.locator('.file-blame-range')).toContainText('blame request lines 5001–5200')
  await expect(page.locator('.file-blame-line').first()).toHaveAttribute('data-line-number', '5001')
})

test('closing a pending blame panel keeps it closed after the response arrives', async ({
  page,
}) => {
  let release!: () => void
  const gate = new Promise<void>((resolve) => {
    release = resolve
  })
  await installMocks(page, { fileBlameGate: gate })
  await page.goto(`./?path=src/systemcalls.c&line=4&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  const beforeUrl = page.url()
  const started = page.waitForRequest((request) =>
    request.url().includes('/api/v1/file/blame'),
  )
  await page.locator('.file-blame-open').click()
  await expect(page.locator('.file-blame-loading')).toBeVisible()
  await started
  await page.locator('.file-blame-close').click()
  await expect(page.locator('.file-blame-panel')).toHaveCount(0)
  await expect(page.locator('.xref-empty')).toContainText('Cross references appear here')
  release()
  await page.waitForTimeout(100)
  await expect(page.locator('.file-blame-panel')).toHaveCount(0)
  await expect(page.locator('.file-blame-line')).toHaveCount(0)
  await expect(page.locator('.xref-empty')).toContainText('Cross references appear here')
  await expect(page.locator('.cm-content')).toContainText('panic')
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  expect(page.url()).toBe(beforeUrl)
})

test('explicit return entry restores search query and usable keyboard focus', async ({
  page,
}) => {
  const xref = structuredClone(defaultXref)
  xref.targets = [
    {
      ...target(1, 'panic', location('src/systemcalls.c', 0, 5), location('src/defs.c', 0, 5)),
      locations: [
        { ...location('src/defs.c', 0, 5), role: 'definition' },
        { ...location('src/systemcalls.c', 0, 5), role: 'declaration' },
      ],
    },
  ] as never
  await installMocks(page, { xref })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  const searchAll = page.locator('.xref-search-occurrences')
  await expect(searchAll).toBeVisible()
  await searchAll.click()
  await expect(page.locator('#search')).toHaveValue('panic')
  await expect(page.locator('.hit').first()).toBeVisible()
  await expect(page.locator('#search')).toBeFocused()
  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.hit').first()).toBeFocused()
})

test('file diff is explicit, uses capability pair and rendered path, and renders ordered hunks as plain text', async ({
  page,
}) => {
  const DIFF_PATH = 'src/中文 空格%字面.c'
  const requests: URL[] = []
  const hunks = [
    {
      old_start: 1,
      old_lines: 3,
      new_start: 1,
      new_lines: 3,
      header: '@@ -1,3 +1,3 @@',
      lines: [
        { kind: 'context', old_line: 1, new_line: 1, text: 'line one' },
        { kind: 'deletion', old_line: 2, new_line: null, text: 'old <tag> & "quoted"' },
        {
          kind: 'addition',
          old_line: null,
          new_line: 2,
          text: 'new <img src=x onerror=alert(1)> & safe',
        },
        { kind: 'context', old_line: 3, new_line: 3, text: 'line three' },
      ],
    },
    {
      old_start: 10,
      old_lines: 2,
      new_start: 10,
      new_lines: 2,
      header: '@@ -10,2 +10,2 @@ heading',
      lines: [
        { kind: 'context', old_line: 10, new_line: 10, text: 'ten' },
        { kind: 'deletion', old_line: 11, new_line: null, text: 'ten old' },
        { kind: 'addition', old_line: null, new_line: 11, text: 'ten new' },
        {
          kind: 'no_newline',
          old_line: null,
          new_line: null,
          text: 'No newline at end of file',
        },
      ],
    },
  ]
  await installMocks(page, {
    fileDiffPair: { old_snapshot_id: OLD_SNAPSHOT, new_snapshot_id: SNAPSHOT },
    fileDiffDelayMs: 60,
    fileDiff: (url) => {
      requests.push(url)
      return {
        json: {
          old_snapshot_id: OLD_SNAPSHOT,
          new_snapshot_id: SNAPSHOT,
          path: DIFF_PATH,
          old_commit: 'a'.repeat(40),
          new_commit: 'b'.repeat(40),
          old_blob: '1'.repeat(40),
          new_blob: '2'.repeat(40),
          same_blob: false,
          context_lines: 3,
          max_output_bytes: 262144,
          max_lines: 2000,
          timeout_ms: 5000,
          hunks,
          output_bytes: 256,
          line_count: 8,
          complete: true,
          truncated: false,
          shallow: false,
          diff_note: 'fixed server-side single-file text diff',
          incomplete_reasons: [],
        },
      }
    },
  })
  await page.goto(
    `./?path=${encodeURIComponent(DIFF_PATH)}&line=1&snapshot_id=${SNAPSHOT}`,
  )
  await expect(page.locator('#filebar')).toContainText('中文 空格%字面.c')
  const initialUrl = page.url()
  expect(requests).toHaveLength(0)
  await page.locator('.file-diff-open').click()
  await expect(page.locator('.file-diff-panel')).toBeVisible()
  await expect(page.locator('.file-diff-loading')).toBeVisible()
  await expect(page.locator('.file-diff-hunk')).toHaveCount(2)
  await expect(page.locator('.file-diff-loading')).toHaveCount(0)
  await expect(page.locator('.file-diff-title')).toHaveText('File diff')
  expect(requests).toHaveLength(1)
  const requestUrl = requests[0]
  expect(requestUrl.pathname).toContain('/api/v1/file/diff')
  expect([...requestUrl.searchParams.keys()].sort()).toEqual([
    'new_snapshot_id',
    'old_snapshot_id',
    'path',
  ])
  expect(requestUrl.searchParams.get('old_snapshot_id')).toBe(OLD_SNAPSHOT)
  expect(requestUrl.searchParams.get('new_snapshot_id')).toBe(SNAPSHOT)
  expect(requestUrl.searchParams.get('path')).toBe(DIFF_PATH)
  await expect(page.locator('.file-diff-direction')).toContainText(
    `old snapshot ${OLD_SNAPSHOT}`,
  )
  await expect(page.locator('.file-diff-direction')).toContainText(
    `new snapshot ${SNAPSHOT}`,
  )
  await expect(page.locator('.file-diff-path')).toHaveText(DIFF_PATH)
  await expect(page.locator('.file-diff-complete')).toContainText('Complete')
  await expect(page.locator('.file-diff-partial')).toHaveCount(0)
  await expect(page.locator('.file-diff-same-blob')).toHaveCount(0)
  await expect(page.locator('.file-diff-empty')).toHaveCount(0)
  const hunkRows = page.locator('.file-diff-hunk')
  for (let h = 0; h < hunks.length; h += 1) {
    const expectedHunk = hunks[h]
    const hunk = hunkRows.nth(h)
    await expect(hunk).toHaveAttribute('data-old-start', String(expectedHunk.old_start))
    await expect(hunk).toHaveAttribute('data-old-lines', String(expectedHunk.old_lines))
    await expect(hunk).toHaveAttribute('data-new-start', String(expectedHunk.new_start))
    await expect(hunk).toHaveAttribute('data-new-lines', String(expectedHunk.new_lines))
    await expect(hunk.locator('.file-diff-hunk-header')).toHaveText(expectedHunk.header)
    const lineRows = hunk.locator('.file-diff-line')
    await expect(lineRows).toHaveCount(expectedHunk.lines.length)
    for (let i = 0; i < expectedHunk.lines.length; i += 1) {
      const line = expectedHunk.lines[i]
      const row = lineRows.nth(i)
      await expect(row).toHaveAttribute('data-kind', line.kind)
      await expect(row).toHaveAttribute(
        'data-old-line',
        line.old_line == null ? '' : String(line.old_line),
      )
      await expect(row).toHaveAttribute(
        'data-new-line',
        line.new_line == null ? '' : String(line.new_line),
      )
      await expect(row.locator('.file-diff-line-old')).toHaveText(
        line.old_line == null ? '' : String(line.old_line),
      )
      await expect(row.locator('.file-diff-line-new')).toHaveText(
        line.new_line == null ? '' : String(line.new_line),
      )
      const marker =
        line.kind === 'addition'
          ? '+'
          : line.kind === 'deletion'
            ? '-'
            : line.kind === 'no_newline'
              ? '\\'
              : ' '
      await expect(row.locator('.file-diff-line-marker')).toHaveText(marker)
      await expect(row.locator('.file-diff-line-text')).toHaveText(line.text)
      await expect(row.locator('a, button')).toHaveCount(0)
    }
  }
  // Source text is rendered as text nodes, never parsed as HTML.
  await expect(page.locator('.file-diff-panel img')).toHaveCount(0)
  await expect(page.locator('.file-diff-panel script')).toHaveCount(0)
  await expect(page.locator('.file-diff-panel')).toContainText(
    '<img src=x onerror=alert(1)> & safe',
  )
  expect(page.url()).toBe(initialUrl)
  await expect(page.locator('.cm-content')).toContainText('panic')
  await expect(page.locator('#filebar')).toContainText('中文 空格%字面.c')

  // Existing history/blame panels remain available and mutually exclusive.
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-panel')).toBeVisible()
  await expect(page.locator('.file-diff-panel')).toHaveCount(0)
  await page.locator('.file-diff-open').click()
  await expect(page.locator('.file-diff-panel')).toBeVisible()
  await expect(page.locator('.file-history-panel')).toHaveCount(0)
  await page.locator('.file-blame-open').click()
  await expect(page.locator('.file-blame-panel')).toBeVisible()
  await expect(page.locator('.file-diff-panel')).toHaveCount(0)
  await page.locator('.file-diff-open').click()
  await expect(page.locator('.file-diff-panel')).toBeVisible()
  await expect(page.locator('.file-blame-panel')).toHaveCount(0)
  await page.locator('.file-diff-close').click()
  await expect(page.locator('.file-diff-panel')).toHaveCount(0)
  await expect(page.locator('.xref-empty')).toContainText('Cross references appear here')
  await expect(page.locator('.cm-content')).toContainText('panic')
  expect(page.url()).toBe(initialUrl)
})

test('file diff distinguishes same blob, no complete hunks, and partial incomplete reasons', async ({
  page,
}) => {
  const pair = { old_snapshot_id: OLD_SNAPSHOT, new_snapshot_id: SNAPSHOT }
  let mode: 'same' | 'no_hunks' | 'partial' = 'same'
  const hunk = {
    old_start: 1,
    old_lines: 1,
    new_start: 1,
    new_lines: 1,
    header: '@@ -1 +1 @@',
    lines: [
      { kind: 'deletion', old_line: 1, new_line: null, text: 'old' },
      { kind: 'addition', old_line: null, new_line: 1, text: 'new' },
    ],
  }
  await installMocks(page, {
    fileDiffPair: pair,
    fileDiff: () => {
      const base = {
        old_snapshot_id: OLD_SNAPSHOT,
        new_snapshot_id: SNAPSHOT,
        path: 'src/systemcalls.c',
        old_commit: 'a'.repeat(40),
        new_commit: 'b'.repeat(40),
        old_blob: '1'.repeat(40),
        new_blob: '2'.repeat(40),
        same_blob: false,
        context_lines: 3,
        max_output_bytes: 262144,
        max_lines: 2000,
        timeout_ms: 5000,
        hunks: [] as Array<Record<string, unknown>>,
        output_bytes: 0,
        line_count: 0,
        complete: true,
        truncated: false,
        shallow: false,
        diff_note: 'fixed server-side single-file text diff',
        incomplete_reasons: [] as string[],
      }
      if (mode === 'same') {
        return { json: { ...base, same_blob: true } }
      }
      if (mode === 'no_hunks') {
        return {
          json: {
            ...base,
            complete: false,
            truncated: true,
            incomplete_reasons: ['line_limit_reached'],
          },
        }
      }
      return {
        json: {
          ...base,
          hunks: [hunk],
          output_bytes: 128,
          line_count: 2,
          complete: false,
          truncated: true,
          shallow: true,
          incomplete_reasons: [
            'output_byte_limit_reached',
            'timeout_reached',
            'shallow_repository',
          ],
        },
      }
    },
  })
  await page.goto(`./?path=src/systemcalls.c&line=1&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')

  // Same blob is an explicit no-text-diff state, not an empty error.
  await page.locator('.file-diff-open').click()
  await expect(page.locator('.file-diff-same-blob')).toBeVisible()
  await expect(page.locator('.file-diff-same-blob')).toContainText('Same blob')
  await expect(page.locator('.file-diff-complete')).toBeVisible()
  await expect(page.locator('.file-diff-empty')).toHaveCount(0)
  await expect(page.locator('.file-diff-partial')).toHaveCount(0)
  await expect(page.locator('.file-diff-hunks')).toHaveCount(0)
  await page.locator('.file-diff-close').click()

  // Different blobs with no provably complete hunk after a line cap.
  mode = 'no_hunks'
  await page.locator('.file-diff-open').click()
  await expect(page.locator('.file-diff-empty')).toBeVisible()
  await expect(page.locator('.file-diff-empty')).toContainText('No complete hunks')
  const noHunksPartial = page.locator('.file-diff-partial')
  await expect(noHunksPartial).toBeVisible()
  await expect(noHunksPartial.locator('.file-diff-partial-reasons')).toContainText(
    'line_limit_reached',
  )
  await expect(noHunksPartial.locator('.file-diff-partial-cap')).toContainText(
    'line_limit_reached',
  )
  await expect(noHunksPartial.locator('.file-diff-partial-cap')).toContainText('not complete')
  await expect(noHunksPartial.locator('.file-diff-partial-shallow')).toHaveCount(0)
  await expect(page.locator('.file-diff-complete')).toHaveCount(0)
  await expect(page.locator('.file-diff-same-blob')).toHaveCount(0)
  await expect(page.locator('.file-diff-hunks')).toHaveCount(0)
  await page.locator('.file-diff-close').click()

  // Cap + shallow reasons can coexist and returned complete hunks stay shown.
  mode = 'partial'
  await page.locator('.file-diff-open').click()
  const partial = page.locator('.file-diff-partial')
  await expect(partial).toBeVisible()
  await expect(partial.locator('.file-diff-partial-reasons')).toContainText(
    'output_byte_limit_reached',
  )
  await expect(partial.locator('.file-diff-partial-reasons')).toContainText('timeout_reached')
  await expect(partial.locator('.file-diff-partial-reasons')).toContainText('shallow_repository')
  await expect(partial.locator('.file-diff-partial-cap')).toContainText(
    'output_byte_limit_reached',
  )
  await expect(partial.locator('.file-diff-partial-cap')).toContainText('timeout_reached')
  await expect(partial.locator('.file-diff-partial-cap')).toContainText('not complete')
  await expect(partial.locator('.file-diff-partial-shallow')).toBeVisible()
  await expect(partial.locator('.file-diff-partial-shallow')).toContainText('shallow clone')
  await expect(page.locator('.file-diff-complete')).toHaveCount(0)
  await expect(page.locator('.file-diff-hunk')).toHaveCount(1)
  await expect(page.locator('.file-diff-line')).toHaveCount(2)
  await expect(page.locator('.file-diff-body')).toHaveAttribute('data-complete', 'false')
  await expect(page.locator('.file-diff-body')).toHaveAttribute('data-truncated', 'true')
  await expect(page.locator('.file-diff-body')).toHaveAttribute('data-shallow', 'true')
  await expect(page.locator('.cm-content')).toContainText('panic')
})

test('file diff maps typed 409 errors distinctly and capability/pin preconditions send no request', async ({
  page,
}) => {
  let pageDiffRequests = 0
  page.on('request', (request) => {
    if (request.url().includes('/api/v1/file/diff')) pageDiffRequests += 1
  })

  // Capability false (with or without a pair) sends no request.
  await installMocks(page, { fileDiffCapability: false })
  await page.goto(`./?path=src/systemcalls.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.locator('.file-diff-open').click()
  const capabilityBox = page.locator('.file-diff-unavailable')
  await expect(capabilityBox).toBeVisible()
  await expect(capabilityBox).toHaveAttribute('data-error-code', 'diff_capability_unavailable')
  expect(pageDiffRequests).toBe(0)
  await expect(page.locator('.cm-content')).toContainText('panic')

  // Capability has a pair whose new pin is not the currently loaded snapshot:
  // no request, no fallback or pin fabrication.
  await installMocks(page, {
    fileDiffPair: { old_snapshot_id: OLD_SNAPSHOT, new_snapshot_id: 'other-snapshot' },
  })
  await page.goto(`./?path=src/systemcalls.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.locator('.file-diff-open').click()
  const mismatchBox = page.locator('.file-diff-unavailable')
  await expect(mismatchBox).toBeVisible()
  await expect(mismatchBox).toHaveAttribute('data-error-code', 'diff_snapshot_not_pair_new')
  expect(pageDiffRequests).toBe(0)
  await expect(page.locator('.cm-content')).toContainText('panic')

  // Typed server errors each render a distinct title/code with no fake diff.
  let currentCode = 'snapshot_mismatch'
  let currentStatus = 409
  let mockCalls = 0
  const cases = [
    { code: 'snapshot_mismatch', status: 409, title: 'Snapshot mismatch' },
    { code: 'file_diff_unavailable', status: 409, title: 'File diff unavailable' },
    {
      code: 'file_diff_repository_identity_mismatch',
      status: 409,
      title: 'Repository identity mismatch',
    },
    { code: 'file_diff_unsupported_change', status: 409, title: 'Unsupported change' },
    { code: 'file_diff_non_text_blob', status: 409, title: 'Non-text file' },
    { code: 'file_diff_input_too_large', status: 409, title: 'File too large' },
    { code: 'bad_request', status: 400, title: 'Invalid diff request' },
  ]
  await installMocks(page, {
    fileDiffPair: { old_snapshot_id: OLD_SNAPSHOT, new_snapshot_id: SNAPSHOT },
    fileDiff: () => {
      mockCalls += 1
      return {
        status: currentStatus,
        json: {
          error: `fixture error for ${currentCode}`,
          code: currentCode,
          retryable: false,
        },
      }
    },
  })
  await page.goto(`./?path=src/systemcalls.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  const beforeUrl = page.url()
  for (const entry of cases) {
    currentCode = entry.code
    currentStatus = entry.status
    await page.locator('.file-diff-open').click()
    const box = page.locator('.file-diff-error')
    await expect(box).toBeVisible()
    await expect(box).toHaveAttribute('data-error-code', entry.code)
    await expect(box).toContainText(entry.title)
    await expect(box).toContainText(`(${entry.code})`)
    await expect(page.locator('.file-diff-hunks')).toHaveCount(0)
    await expect(page.locator('.file-diff-complete')).toHaveCount(0)
    await expect(page.locator('.file-diff-partial')).toHaveCount(0)
    await expect(page.locator('.file-diff-same-blob')).toHaveCount(0)
    await expect(page.locator('.file-diff-empty')).toHaveCount(0)
    await expect(page.locator('.cm-content')).toContainText('panic')
    await expect(page.locator('#filebar')).toContainText('systemcalls.c')
    expect(page.url()).toBe(beforeUrl)
    await page.locator('.file-diff-close').click()
    await expect(page.locator('.file-diff-panel')).toHaveCount(0)
  }
  expect(mockCalls).toBe(cases.length)
  expect(pageDiffRequests).toBe(cases.length)
})

test('delayed file diff response cannot overwrite another path or Back file', async ({
  page,
}) => {
  let release!: () => void
  const gate = new Promise<void>((resolve) => {
    release = resolve
  })
  let requests = 0
  await installMocks(page, {
    fileDiffPair: { old_snapshot_id: OLD_SNAPSHOT, new_snapshot_id: SNAPSHOT },
    fileDiffGate: gate,
    fileDiff: (url) => {
      requests += 1
      const path = url.searchParams.get('path') ?? ''
      return {
        json: {
          old_snapshot_id: OLD_SNAPSHOT,
          new_snapshot_id: SNAPSHOT,
          path,
          old_commit: 'a'.repeat(40),
          new_commit: 'b'.repeat(40),
          old_blob: '1'.repeat(40),
          new_blob: '2'.repeat(40),
          same_blob: false,
          context_lines: 3,
          max_output_bytes: 262144,
          max_lines: 2000,
          timeout_ms: 5000,
          hunks: [
            {
              old_start: 1,
              old_lines: 1,
              new_start: 1,
              new_lines: 1,
              header: '@@ -1 +1 @@',
              lines: [
                {
                  kind: 'deletion',
                  old_line: 1,
                  new_line: null,
                  text: 'STALE DIFF MUST NOT WIN',
                },
              ],
            },
          ],
          output_bytes: 64,
          line_count: 1,
          complete: true,
          truncated: false,
          shallow: false,
          diff_note: 'STALE DIFF MUST NOT WIN',
          incomplete_reasons: [],
        },
      }
    },
  })
  await page.goto(`./?path=src/systemcalls.c&line=4&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  const started = page.waitForRequest((request) =>
    request.url().includes('/api/v1/file/diff'),
  )
  await page.locator('.file-diff-open').click()
  await expect(page.locator('.file-diff-loading')).toBeVisible()
  await started

  // Switch to another path on the same pinned snapshot while A is pending.
  await page.locator('#filebar .file-link', { hasText: 'src' }).click()
  await expect(page.locator('.dir-row', { hasText: 'two.c' })).toBeVisible()
  await page.locator('.dir-row', { hasText: 'two.c' }).click()
  await expect(page.locator('#filebar')).toContainText('two.c')
  await expect(page.locator('.cm-content')).toContainText('void fast')
  const twoUrl = page.url()
  release()
  await page.waitForTimeout(100)
  expect(requests).toBe(1)
  await expect(page.locator('.file-diff-panel')).toHaveCount(0)
  await expect(page.locator('.file-diff-line')).toHaveCount(0)
  await expect(page.locator('.xref-empty')).toContainText('Cross references appear here')
  await expect(page.locator('#filebar')).toContainText('two.c')
  await expect(page.locator('.cm-content')).toContainText('void fast')
  expect(page.url()).toBe(twoUrl)

  // Back returns to the directory, then the original pinned file readable.
  await page.goBack()
  await expect(page.locator('.dir-row', { hasText: 'systemcalls.c' })).toBeVisible()
  await page.goBack()
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('.cm-content')).toContainText('panic')
  const backUrl = new URL(page.url())
  expect(backUrl.searchParams.get('path')).toBe('src/systemcalls.c')
  expect(backUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  await expect(page.locator('.file-diff-panel')).toHaveCount(0)
})

test('closing a pending file diff panel keeps it closed after the response arrives', async ({
  page,
}) => {
  let release!: () => void
  const gate = new Promise<void>((resolve) => {
    release = resolve
  })
  await installMocks(page, {
    fileDiffPair: { old_snapshot_id: OLD_SNAPSHOT, new_snapshot_id: SNAPSHOT },
    fileDiffGate: gate,
  })
  await page.goto(`./?path=src/systemcalls.c&line=4&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  const beforeUrl = page.url()
  const started = page.waitForRequest((request) =>
    request.url().includes('/api/v1/file/diff'),
  )
  await page.locator('.file-diff-open').click()
  await expect(page.locator('.file-diff-loading')).toBeVisible()
  await started
  await page.locator('.file-diff-close').click()
  await expect(page.locator('.file-diff-panel')).toHaveCount(0)
  await expect(page.locator('.xref-empty')).toContainText('Cross references appear here')
  release()
  await page.waitForTimeout(100)
  await expect(page.locator('.file-diff-panel')).toHaveCount(0)
  await expect(page.locator('.file-diff-line')).toHaveCount(0)
  await expect(page.locator('.xref-empty')).toContainText('Cross references appear here')
  await expect(page.locator('.cm-content')).toContainText('panic')
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  expect(page.url()).toBe(beforeUrl)
})

test('opening history while file diff is pending drops the stale diff response', async ({
  page,
}) => {
  let release!: () => void
  const gate = new Promise<void>((resolve) => {
    release = resolve
  })
  await installMocks(page, {
    fileDiffPair: { old_snapshot_id: OLD_SNAPSHOT, new_snapshot_id: SNAPSHOT },
    fileDiffGate: gate,
  })
  await page.goto(`./?path=src/systemcalls.c&line=4&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  const started = page.waitForRequest((request) =>
    request.url().includes('/api/v1/file/diff'),
  )
  await page.locator('.file-diff-open').click()
  await expect(page.locator('.file-diff-loading')).toBeVisible()
  await started
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-panel')).toBeVisible()
  await expect(page.locator('.file-diff-panel')).toHaveCount(0)
  release()
  await page.waitForTimeout(100)
  await expect(page.locator('.file-diff-panel')).toHaveCount(0)
  await expect(page.locator('.file-diff-line')).toHaveCount(0)
  await expect(page.locator('.file-history-panel')).toBeVisible()
  await expect(page.locator('.file-history-entry')).not.toHaveCount(0)
  await expect(page.locator('.cm-content')).toContainText('panic')
})

function basenameResponse(
  snapshot_id: string,
  basename: string,
  paths: string[],
  truncated = false,
  limit = 20,
) {
  return {
    snapshot_id,
    basename,
    limit,
    files: paths.map((path, index) => ({
      path,
      lang: path.endsWith('.c') ? 'c' : null,
      size: 100 + index,
      mtime: 1,
    })),
    truncated,
  }
}

test('exact filename mode sends only snapshot_id and basename and renders literal rows', async ({
  page,
}) => {
  const literal = '重复 文件%_名.c'
  const basenameRequests: URL[] = []
  const rawRequests: string[] = []
  const fallbackRequests: string[] = []
  await installMocks(page, {
    fileBasenameCapability: true,
    fileBasename: (url) => {
      basenameRequests.push(url)
      const basename = url.searchParams.get('basename') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (basename === 'bad/path') {
        return {
          status: 400,
          json: {
            error: 'basename query must not contain path separators',
            code: 'bad_request',
          },
        }
      }
      if (basename === 'dup_many.c') {
        return {
          json: basenameResponse(
            snapshot,
            basename,
            Array.from(
              { length: 20 },
              (_, index) => `dir${String(index).padStart(2, '0')}/dup_many.c`,
            ),
            true,
          ),
        }
      }
      if (basename === 'missing.c' || basename === '  A b%_*  ') {
        return { json: basenameResponse(snapshot, basename, []) }
      }
      if (basename === literal) {
        return {
          json: basenameResponse(snapshot, basename, [
            `a/${literal}`,
            `b/${literal}`,
            `c/${literal}`,
          ]),
        }
      }
      return { json: basenameResponse(snapshot, basename, []) }
    },
  })
  page.on('request', (request) => {
    const url = new URL(request.url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/files/basename') rawRequests.push(request.url())
    if (pathname === '/api/v1/files' || pathname === '/api/v1/search') {
      fallbackRequests.push(request.url())
    }
  })
  await openApp(page)
  const option = page.locator('#search-mode-basename')
  expect(
    await option.evaluate((el: HTMLOptionElement) => ({
      disabled: el.disabled,
      hidden: el.hidden,
    })),
  ).toEqual({ disabled: false, hidden: false })
  await page.selectOption('#search-mode', 'basename')
  await page.locator('#search').fill(literal)
  await page.locator('#search').press('Enter')

  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `a/${literal}`,
    `b/${literal}`,
    `c/${literal}`,
  ])
  await expect(page.locator('.meta')).toContainText('Exact filename · 3 files')
  await expect(page.locator('.meta')).toContainText(SNAPSHOT)
  await expect(page.locator('.basename-hit').first()).toContainText('a/')
  await expect(page.locator('.search-more')).toHaveCount(0)
  await expect(page.locator('.basename-truncated')).toHaveCount(0)
  const sent = basenameRequests.at(-1)!
  expect([...sent.searchParams.keys()].sort()).toEqual(['basename', 'snapshot_id'])
  expect(sent.searchParams.get('basename')).toBe(literal)
  expect(sent.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(sent.searchParams.get('limit')).toBeNull()
  expect(sent.searchParams.get('path')).toBeNull()
  expect(sent.searchParams.get('offset')).toBeNull()
  expect(sent.searchParams.get('cursor')).toBeNull()
  expect(rawRequests.at(-1)).toContain(`basename=${encodeURIComponent(literal)}`)
  expect(rawRequests.at(-1)).not.toContain('%2525')
  const searchUrl = new URL(page.url())
  expect(searchUrl.searchParams.get('q')).toBe(literal)
  expect(searchUrl.searchParams.get('mode')).toBe('basename')

  // Default K=20 truncated response: 20 rows, explicit truncation notice and
  // never a Load more/pagination control.
  await page.locator('#search').fill('dup_many.c')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-hit')).toHaveCount(20)
  await expect(page.locator('.basename-truncated')).toBeVisible()
  await expect(page.locator('.basename-truncated')).toContainText('Truncated')
  await expect(page.locator('.basename-truncated')).toContainText('no Load more')
  await expect(page.locator('.search-more')).toHaveCount(0)
  await expect(page.locator('.meta')).toContainText('truncated at 20')

  // Empty result is a distinct 200 empty state.
  await page.locator('#search').fill('missing.c')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-hit')).toHaveCount(0)
  await expect(page.locator('.loading')).toContainText(
    'No files with this exact filename.',
  )
  await expect(page.locator('.basename-truncated')).toHaveCount(0)
  await expect(page.locator('.meta')).toContainText('Exact filename · 0 files')

  // No trimming, case folding, Unicode normalization or wildcard conversion:
  // the literal string including leading/trailing spaces and `%_*` is sent.
  const padded = '  A b%_*  '
  await page.locator('#search').fill(padded)
  await page.locator('#search').press('Enter')
  expect(basenameRequests.at(-1)!.searchParams.get('basename')).toBe(padded)
  await expect(page.locator('#search')).toHaveValue(padded)
  expect(new URL(page.url()).searchParams.get('q')).toBe(padded)

  // Invalid basename is displayed honestly as typed 400 with the server message
  // and no fallback to substring/full-text search.
  await page.locator('#search').fill('bad/path')
  await page.locator('#search').press('Enter')
  const error = page.locator('.basename-error')
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-http-status', '400')
  await expect(error).toHaveAttribute('data-error-code', 'bad_request')
  await expect(error).toContainText('Invalid exact filename (400 bad_request)')
  await expect(error).toContainText('basename query must not contain path separators')
  await expect(page.locator('.basename-hit')).toHaveCount(0)
  expect(fallbackRequests).toEqual([])
})

test('exact filename mode is capability gated and direct links show unavailable without requests', async ({
  page,
}) => {
  await installMocks(page, { fileBasenameCapability: false })
  const requests: string[] = []
  page.on('request', (request) => {
    const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
    if (
      pathname === '/api/v1/files/basename' ||
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/search'
    ) {
      requests.push(pathname)
    }
  })
  await openApp(page)
  const option = page.locator('#search-mode-basename')
  expect(
    await option.evaluate((el: HTMLOptionElement) => ({
      disabled: el.disabled,
      hidden: el.hidden,
    })),
  ).toEqual({ disabled: true, hidden: true })

  await page.goto('./?q=dup.c&mode=basename')
  await expect(page.locator('.basename-unavailable')).toBeVisible()
  await expect(page.locator('.basename-unavailable .error')).toContainText(
    'Exact filename search is unavailable on this server.',
  )
  await expect(page.locator('.basename-unavailable-note')).toContainText(
    'features.file_basename_top_k',
  )
  await expect(page.locator('.basename-unavailable-note')).toContainText(
    'no fallback to full-text or file-path substring search',
  )
  await expect(page.locator('.basename-hit')).toHaveCount(0)
  await expect(page.locator('#search')).toHaveValue('dup.c')
  await expect(page.locator('#search-mode')).toHaveValue('basename')
  const url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('dup.c')
  expect(url.searchParams.get('mode')).toBe('basename')
  expect(requests).toEqual([])
})

test('exact filename mode opens with the response pin and restores keyboard/Back/direct URL state', async ({
  page,
}) => {
  const literal = '重复 文件%_名.c'
  await installMocks(page, {
    fileBasenameCapability: true,
    fileBasename: (url) => {
      const basename = url.searchParams.get('basename') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      return {
        json: basenameResponse(
          snapshot,
          basename,
          [`a/${basename}`, `b/${basename}`],
        ),
      }
    },
  })
  const fileRequests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/file') fileRequests.push(url)
  })
  await page.goto(`./?q=${encodeURIComponent(literal)}&mode=basename`)
  await expect(page.locator('.basename-hit')).toHaveCount(2)
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `a/${literal}`,
    `b/${literal}`,
  ])
  await expect(page.locator('#search')).toHaveValue(literal)
  await expect(page.locator('#search-mode')).toHaveValue('basename')
  const directUrl = new URL(page.url())
  expect(directUrl.searchParams.get('q')).toBe(literal)
  expect(directUrl.searchParams.get('mode')).toBe('basename')

  // ArrowDown -> first row, Tab -> second row, Enter -> opens exactly the
  // focused row with the response pin.
  await page.locator('#search').focus()
  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.basename-hit').nth(0)).toBeFocused()
  await page.keyboard.press('Tab')
  await expect(page.locator('.basename-hit').nth(1)).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(page.locator('#filebar')).toContainText(`b/${literal}`)
  await expect(page.locator('#editor')).toBeVisible()
  expect(fileRequests.length).toBeGreaterThan(0)
  expect(
    fileRequests.every(
      (url) =>
        url.searchParams.get('snapshot_id') === SNAPSHOT &&
        (url.searchParams.has('path') || url.searchParams.has('start_line')),
    ),
  ).toBe(true)
  expect(
    fileRequests.some((url) => url.searchParams.get('path') === `b/${literal}`),
  ).toBe(true)
  const openUrl = new URL(page.url())
  expect(openUrl.searchParams.get('path')).toBe(`b/${literal}`)
  expect(openUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // Back restores the same-pin exact input and rows; a mouse click opens the
  // first row with the same response pin.
  await page.goBack()
  await expect(page.locator('.basename-hit')).toHaveCount(2)
  await expect(page.locator('#search')).toHaveValue(literal)
  await expect(page.locator('#search-mode')).toHaveValue('basename')
  const backUrl = new URL(page.url())
  expect(backUrl.searchParams.get('q')).toBe(literal)
  expect(backUrl.searchParams.get('mode')).toBe('basename')
  await page.locator('.basename-hit').first().click()
  await expect(page.locator('#filebar')).toContainText(`a/${literal}`)
  expect(
    fileRequests.some((url) => url.searchParams.get('path') === `a/${literal}`),
  ).toBe(true)
})

test('exact filename mode reports 409 and mismatched response pins without fallback', async ({
  page,
}) => {
  const basenameRequests: URL[] = []
  const fallbackRequests: string[] = []
  await installMocks(page, {
    fileBasenameCapability: true,
    fileBasename: (url) => {
      basenameRequests.push(url)
      const basename = url.searchParams.get('basename') ?? ''
      if (basename === 'wrong-pin.c') {
        return {
          status: 409,
          json: {
            error: 'snapshot fixture-snapshot-1 is not the loaded snapshot',
            code: 'snapshot_mismatch',
          },
        }
      }
      if (basename === 'late-pin.c') {
        return {
          json: {
            snapshot_id: 'other-snapshot',
            basename,
            limit: 20,
            files: [
              { path: 'a/late.c', lang: 'c', size: 10, mtime: 1 },
            ],
            truncated: false,
          },
        }
      }
      return { json: basenameResponse(SNAPSHOT, basename, []) }
    },
  })
  page.on('request', (request) => {
    const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/files' || pathname === '/api/v1/search') {
      fallbackRequests.push(request.url())
    }
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'basename')
  await page.locator('#search').fill('wrong-pin.c')
  await page.locator('#search').press('Enter')
  const error = page.locator('.basename-error')
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toContainText('Snapshot mismatch (409 snapshot_mismatch)')
  await expect(error).toContainText('No fallback to the current snapshot')
  await expect(page.locator('.basename-hit')).toHaveCount(0)
  await expect(page.locator('#stats')).toContainText('snapshot changed')
  await expect(page.locator('#stats button')).toHaveText('Reload')
  expect(basenameRequests).toHaveLength(1)
  expect(basenameRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // A 200 carrying another snapshot pin is a SnapshotError and never commits
  // rows; the request pin remains the loaded pin, never an auto-retry.
  await page.locator('#search').fill('late-pin.c')
  await page.locator('#search').press('Enter')
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(page.locator('.basename-hit')).toHaveCount(0)
  expect(basenameRequests).toHaveLength(2)
  expect(
    basenameRequests.every(
      (url) => url.searchParams.get('snapshot_id') === SNAPSHOT,
    ),
  ).toBe(true)
  expect(fallbackRequests).toEqual([])
})

test('exact filename mode drops delayed stale responses across query, mode and file', async ({
  page,
}) => {
  await installMocks(page, { fileBasenameCapability: true })
  let holdNext = false
  let releaseHold: () => void = () => {}
  let markHeld: () => void = () => {}
  let held: Promise<void> = Promise.resolve()
  const basenameRequests: string[] = []
  const armHold = () => {
    holdNext = true
    held = new Promise<void>((resolve) => {
      releaseHold = resolve
    })
    return new Promise<void>((resolve) => {
      markHeld = resolve
    })
  }
  await page.route('**/api/v1/files/basename**', async (route) => {
    const url = new URL(route.request().url())
    const basename = url.searchParams.get('basename') ?? ''
    const snapshot = url.searchParams.get('snapshot_id') ?? SNAPSHOT
    basenameRequests.push(basename)
    if (holdNext) {
      holdNext = false
      const gate = held
      markHeld()
      await gate
      await route.fulfill({
        json: basenameResponse(snapshot, basename, ['stale/old.c']),
      })
      return
    }
    await route.fulfill({
      json: basenameResponse(snapshot, basename, [`rendered/${basename}`]),
    })
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'basename')

  // 1) Late old query response cannot overwrite the newer exact query.
  let started = armHold()
  await page.locator('#search').fill('slow-query.c')
  await page.locator('#search').press('Enter')
  await started
  await page.locator('#search').fill('fast-query.c')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-hit .tx')).toHaveText(
    'rendered/fast-query.c',
  )
  releaseHold()
  await page.waitForTimeout(100)
  await expect(page.locator('.basename-hit .tx')).toHaveText(
    'rendered/fast-query.c',
  )
  expect(new URL(page.url()).searchParams.get('q')).toBe('fast-query.c')

  // 2) Late exact response cannot overwrite a mode switch to File path.
  started = armHold()
  await page.locator('#search').fill('slow-mode.c')
  await page.locator('#search').press('Enter')
  await started
  await page.selectOption('#search-mode', 'file')
  await page.locator('#search').fill('kern')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.file-hit')).toContainText('systemcalls.c')
  releaseHold()
  await page.waitForTimeout(100)
  await expect(page.locator('.file-hit')).toContainText('systemcalls.c')
  await expect(page.locator('.basename-hit')).toHaveCount(0)
  const modeUrl = new URL(page.url())
  expect(modeUrl.searchParams.get('mode')).toBe('file')
  expect(modeUrl.searchParams.get('q')).toBe('kern')

  // 3) Late exact response cannot overwrite opening a file from the tree.
  await page.selectOption('#search-mode', 'basename')
  await page.locator('#search').fill('warm.c')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-hit .tx')).toHaveText('rendered/warm.c')
  started = armHold()
  await page.locator('#search').fill('slow-file.c')
  await page.locator('#search').press('Enter')
  await started
  await page.locator('.tree-file', { hasText: 'README.md' }).click()
  await expect(page.locator('#filebar')).toContainText('README.md')
  await expect(page.locator('#editor')).toBeVisible()
  releaseHold()
  await page.waitForTimeout(100)
  await expect(page.locator('#filebar')).toContainText('README.md')
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#results')).toBeHidden()
  expect(new URL(page.url()).searchParams.get('path')).toBe('README.md')
  expect(basenameRequests).toEqual([
    'slow-query.c',
    'fast-query.c',
    'slow-mode.c',
    'kern',
    'warm.c',
    'slow-file.c',
  ])
})

test('exact filename mode leaves default full-text and File path substring pagination unchanged', async ({
  page,
}) => {
  await installMocks(page, { fileBasenameCapability: true })
  const searchRequests: URL[] = []
  const fileRequests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/search') searchRequests.push(url)
  })
  await page.route(/\/api\/v1\/files\?/, async (route) => {
    const url = new URL(route.request().url())
    fileRequests.push(url)
    const offset = Number(url.searchParams.get('offset') ?? '0')
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        files: [
          {
            path: `src/match_${offset}.c`,
            lang: 'c',
            size: 10,
            mtime: 1,
          },
        ],
        next_offset: offset === 0 ? 100 : null,
        complete: offset !== 0,
      },
    })
  })
  await openApp(page)
  await page.locator('#search').fill('panic')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit').first()).toContainText('panic')
  expect(searchRequests.at(-1)!.searchParams.get('q')).toBe('panic')
  expect(searchRequests.at(-1)!.searchParams.get('limit')).toBe('100')
  expect(searchRequests.at(-1)!.searchParams.get('offset')).toBe('0')
  expect(searchRequests.at(-1)!.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBeNull()

  await page.selectOption('#search-mode', 'file')
  await page.locator('#search').fill('match')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.file-hit .tx')).toHaveText('src/match_0.c')
  await expect(page.locator('.search-more')).toBeVisible()
  expect(fileRequests.at(-1)!.searchParams.get('path')).toBe('match')
  expect(fileRequests.at(-1)!.searchParams.get('limit')).toBe('100')
  expect(fileRequests.at(-1)!.searchParams.get('offset')).toBe('0')
  expect(fileRequests.at(-1)!.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  await page.locator('.search-more').click()
  await expect(page.locator('.file-hit .tx')).toHaveText([
    'src/match_0.c',
    'src/match_100.c',
  ])
  await expect(page.locator('.search-more')).toHaveCount(0)
  expect(fileRequests.at(-1)!.searchParams.get('offset')).toBe('100')
  const fileModeUrl = new URL(page.url())
  expect(fileModeUrl.searchParams.get('mode')).toBe('file')
  expect(fileModeUrl.searchParams.get('q')).toBe('match')
  expect(fileModeUrl.searchParams.get('snapshot_id')).toBeNull()
})

test('exact filename pinned search records captured requestPin across submit, history and reopen', async ({
  page,
}) => {
  let backendSnapshot = 'pin-A'
  const basenameRequests: URL[] = []
  await installMocks(page, {
    snapshotId: () => backendSnapshot,
    fileBasenameCapability: true,
    fileBasename: (url) => {
      basenameRequests.push(url)
      const basename = url.searchParams.get('basename') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (snapshot !== backendSnapshot) {
        return {
          status: 409,
          json: { error: 'snapshot mismatch', code: 'snapshot_mismatch' },
        }
      }
      return {
        json: basenameResponse(snapshot, basename, [
          `a/${basename}`,
          `b/${basename}`,
        ]),
      }
    },
  })
  await page.goto('./?q=old.c&mode=basename&snapshot_id=pin-A')
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    'a/old.c',
    'b/old.c',
  ])
  await page.locator('#search').fill('new.c')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    'a/new.c',
    'b/new.c',
  ])
  // Submitting a new literal in exact mode keeps the captured request pin in
  // the pushed URL/history entry instead of dropping it.
  let url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('new.c')
  expect(url.searchParams.get('mode')).toBe('basename')
  expect(url.searchParams.get('snapshot_id')).toBe('pin-A')
  expect(basenameRequests).toHaveLength(2)
  expect(
    basenameRequests.every(
      (request) => request.searchParams.get('snapshot_id') === 'pin-A',
    ),
  ).toBe(true)

  // Both pushed history entries retain pin-A.
  await page.goBack()
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    'a/old.c',
    'b/old.c',
  ])
  await expect(page.locator('#search')).toHaveValue('old.c')
  url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('old.c')
  expect(url.searchParams.get('mode')).toBe('basename')
  expect(url.searchParams.get('snapshot_id')).toBe('pin-A')
  await page.goForward()
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    'a/new.c',
    'b/new.c',
  ])
  url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('new.c')
  expect(url.searchParams.get('snapshot_id')).toBe('pin-A')
  const pinnedSearchUrl = page.url()

  // Opening the result then Back restores the pinned literal search.
  await page.locator('.basename-hit').first().click()
  await expect(page.locator('#filebar')).toContainText('a/new.c')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe('pin-A')
  await page.goBack()
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    'a/new.c',
    'b/new.c',
  ])
  await expect(page.locator('#search')).toHaveValue('new.c')
  url = new URL(page.url())
  expect(url.searchParams.get('mode')).toBe('basename')
  expect(url.searchParams.get('snapshot_id')).toBe('pin-A')

  // Reopening the copied pinned URL while the server serves pin-B must show
  // pinned snapshot unavailable, issue no exact request and never show B rows.
  backendSnapshot = 'pin-B'
  const beforeReopen = basenameRequests.length
  await page.goto(pinnedSearchUrl)
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('.snapshot-unavailable')).toContainText(
    'Pinned snapshot pin-A is unavailable',
  )
  await expect(page.locator('.snapshot-unavailable')).toContainText('pin-B')
  await expect(page.locator('.snapshot-unavailable')).toContainText(
    'No fallback to the current snapshot',
  )
  await expect(page.locator('.basename-hit')).toHaveCount(0)
  expect(basenameRequests).toHaveLength(beforeReopen)
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe('pin-A')
})

test('exact filename Back after result restores on A and rejects pinned history after swap to B without exact requests', async ({
  page,
}) => {
  let backendSnapshot = 'pin-A'
  const basenameRequests: URL[] = []
  await installMocks(page, {
    snapshotId: () => backendSnapshot,
    fileBasenameCapability: true,
    fileBasename: (url) => {
      basenameRequests.push(url)
      const basename = url.searchParams.get('basename') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (snapshot !== backendSnapshot) {
        return {
          status: 409,
          json: { error: 'snapshot mismatch', code: 'snapshot_mismatch' },
        }
      }
      return {
        json: basenameResponse(snapshot, basename, [
          `a/${basename}`,
          `b/${basename}`,
        ]),
      }
    },
  })
  await page.goto('./?q=title.c&mode=basename&snapshot_id=pin-A')
  await expect(page.locator('.basename-hit')).toHaveCount(2)

  // Same server A: open result then Back restores exact literal input/list.
  await page.locator('.basename-hit').first().click()
  await expect(page.locator('#filebar')).toContainText('a/title.c')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe('pin-A')
  await page.goBack()
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    'a/title.c',
    'b/title.c',
  ])
  await expect(page.locator('#search')).toHaveValue('title.c')
  const restored = new URL(page.url())
  expect(restored.searchParams.get('mode')).toBe('basename')
  expect(restored.searchParams.get('snapshot_id')).toBe('pin-A')

  // Open a result again, swap the backend to B and reload while on the pinned
  // file URL: bootstrap rejects pin-A. Going Back to the pinned exact search
  // entry must not send an exact request or render B's rows.
  await page.locator('.basename-hit').nth(1).click()
  await expect(page.locator('#filebar')).toContainText('b/title.c')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe('pin-A')
  backendSnapshot = 'pin-B'
  const beforeSwap = basenameRequests.length
  await page.reload()
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('.snapshot-unavailable')).toContainText(
    'Pinned snapshot pin-A is unavailable',
  )
  await expect(page.locator('.snapshot-unavailable')).toContainText('pin-B')
  expect(basenameRequests).toHaveLength(beforeSwap)
  await page.goBack()
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('.basename-hit')).toHaveCount(0)
  await page.waitForTimeout(150)
  expect(basenameRequests).toHaveLength(beforeSwap)
  const backUrl = new URL(page.url())
  expect(backUrl.searchParams.get('mode')).toBe('basename')
  expect(backUrl.searchParams.get('q')).toBe('title.c')
  expect(backUrl.searchParams.get('snapshot_id')).toBe('pin-A')
})

function basenamePrefixResponse(
  snapshot_id: string,
  prefix: string,
  paths: string[],
  truncated = false,
  limit = 20,
) {
  return {
    snapshot_id,
    prefix,
    limit,
    files: paths.map((path, index) => ({
      path,
      lang: path.endsWith('.c') ? 'c' : null,
      size: 100 + index,
      mtime: 1,
    })),
    truncated,
  }
}

async function pauseSuggestionClock(page: Page) {
  await page.clock.pauseAt(new Date('2026-01-01T00:00:00Z'))
}

function recordBasenamePrefixRequests(page: Page) {
  const all: URL[] = []
  const suggestions: URL[] = []
  const explicit: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (!url.pathname.endsWith('/api/v1/files/basename-prefix')) return
    all.push(url)
    if (url.searchParams.get('limit') === '8') suggestions.push(url)
    else explicit.push(url)
  })
  return { all, suggestions, explicit }
}

function symbolEntry(
  symbol_id: number,
  name: string,
  overrides: Partial<{
    scheme: string
    kind: string
    lang: string
    container: string | null
  }> = {},
) {
  return {
    symbol_id,
    name,
    scheme: overrides.scheme ?? 'l1',
    kind: overrides.kind ?? 'function',
    lang: overrides.lang ?? 'c',
    container: overrides.container === undefined ? null : overrides.container,
  }
}

function symbolNamePrefixResponse(
  snapshot_id: string,
  prefix: string,
  entries: ReturnType<typeof symbolEntry>[],
  truncated = false,
  limit = 20,
) {
  return { snapshot_id, prefix, limit, entries, truncated }
}

function symbolNameSubstringResponse(
  snapshot_id: string,
  substring: string,
  entries: ReturnType<typeof symbolEntry>[],
  outcome: 'complete' | 'truncated' | 'budget_exhausted' = 'complete',
  limit = 20,
) {
  return { snapshot_id, substring, limit, entries, outcome }
}

function symbolNameQualifiedResponse(
  snapshot_id: string,
  container: string,
  name: string,
  entries: ReturnType<typeof symbolEntry>[],
  outcome:
    | 'complete'
    | 'truncated'
    | 'budget_exhausted'
    | 'missing_qualification_metadata' = 'complete',
  limit = 20,
) {
  return { snapshot_id, container, name, limit, entries, outcome }
}

function symbolLocationLocated(
  snapshot_id: string,
  symbol_id: number,
  entry: ReturnType<typeof symbolEntry>,
  location: {
    location_id?: number
    path: string
    role: string
    line: number
    col?: number
    end_line?: number
    end_col?: number
    start_byte?: number
    end_byte?: number
  },
) {
  return {
    snapshot_id,
    symbol_id,
    name: entry.name,
    scheme: entry.scheme,
    kind: entry.kind,
    lang: entry.lang,
    container: entry.container,
    status: 'located',
    location: {
      location_id: location.location_id ?? 1,
      path: location.path,
      role: location.role,
      start_byte: location.start_byte ?? 0,
      end_byte: location.end_byte ?? 1,
      line: location.line,
      col: location.col ?? 1,
      end_line: location.end_line ?? location.line,
      end_col: location.end_col ?? 2,
    },
  }
}

function pathPrefixResponse(
  snapshot_id: string,
  prefix: string,
  paths: string[],
  nextCursor: string | null = null,
) {
  return {
    snapshot_id,
    prefix,
    files: paths.map((path, index) => ({
      path,
      lang: path.endsWith('.c') ? 'c' : null,
      size: 100 + index,
      mtime: 1,
    })),
    next_cursor: nextCursor,
    truncated: nextCursor !== null,
    complete: nextCursor === null,
    work: {
      algorithm: 'binary-search',
      binary_search_probes: 2,
      sequential_paths_checked: paths.length,
      paths_accessed: paths.length + 2,
      entries_returned: paths.length,
      metadata_rows_read: 0,
    },
  }
}

function recordPathPrefixRequests(page: Page) {
  const all: URL[] = []
  const suggestions: URL[] = []
  const explicit: URL[] = []
  const continuations: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (!url.pathname.endsWith('/api/v1/files/prefix')) return
    all.push(url)
    if (url.searchParams.has('cursor')) continuations.push(url)
    else if (url.searchParams.get('limit') === '8') suggestions.push(url)
    else explicit.push(url)
  })
  return { all, suggestions, explicit, continuations }
}

function recordSymbolPrefixSuggestions(page: Page) {
  const all: URL[] = []
  const suggestions: URL[] = []
  const explicit: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (!url.pathname.endsWith('/api/v1/symbols/name-prefix')) return
    all.push(url)
    if (url.searchParams.get('limit') === '8') suggestions.push(url)
    else explicit.push(url)
  })
  return { all, suggestions, explicit }
}

test('filename prefix mode sends only snapshot_id and prefix and renders literal rows', async ({
  page,
}) => {
  const prefixRequests: URL[] = []
  const rawRequests: string[] = []
  const fallbackRequests: string[] = []
  await installMocks(page, {
    fileBasenameCapability: false,
    fileBasenamePrefixCapability: true,
    fileBasenamePrefix: (url) => {
      prefixRequests.push(url)
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (prefix === 'bad/path') {
        return {
          status: 400,
          json: {
            error: 'invalid basename prefix: basename query must not contain path separators',
            code: 'bad_request',
          },
        }
      }
      if (prefix === 'many') {
        return {
          json: basenamePrefixResponse(
            snapshot,
            prefix,
            Array.from({ length: 20 }, (_, index) => `heavy/${String(index).padStart(4, '0')}/heavy.c`),
            true,
          ),
        }
      }
      if (prefix === 'dup') {
        return {
          json: basenamePrefixResponse(snapshot, prefix, [
            'a/dup.c',
            'b/dup.c',
            'z/deep/dup.c',
          ]),
        }
      }
      return { json: basenamePrefixResponse(snapshot, prefix, []) }
    },
  })
  page.on('request', (request) => {
    const url = new URL(request.url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/files/basename-prefix') rawRequests.push(request.url())
    if (
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files/basename'
    ) {
      fallbackRequests.push(request.url())
    }
  })
  await openApp(page)
  const exactOption = page.locator('#search-mode-basename')
  const prefixOption = page.locator('#search-mode-basename-prefix')
  expect(
    await exactOption.evaluate((el: HTMLOptionElement) => ({
      disabled: el.disabled,
      hidden: el.hidden,
    })),
  ).toEqual({ disabled: true, hidden: true })
  expect(
    await prefixOption.evaluate((el: HTMLOptionElement) => ({
      disabled: el.disabled,
      hidden: el.hidden,
    })),
  ).toEqual({ disabled: false, hidden: false })

  await page.selectOption('#search-mode', 'basename-prefix')
  await page.locator('#search').fill('dup')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText([
    'a/dup.c',
    'b/dup.c',
    'z/deep/dup.c',
  ])
  await expect(page.locator('.meta')).toContainText('Filename prefix · 3 files')
  await expect(page.locator('.meta')).toContainText(SNAPSHOT)
  await expect(page.locator('.basename-hit')).toHaveCount(0)
  await expect(page.locator('.search-more')).toHaveCount(0)
  await expect(page.locator('.basename-prefix-truncated')).toHaveCount(0)
  const sent = prefixRequests.at(-1)!
  expect([...sent.searchParams.keys()].sort()).toEqual(['prefix', 'snapshot_id'])
  expect(sent.searchParams.get('prefix')).toBe('dup')
  expect(sent.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(sent.searchParams.get('limit')).toBeNull()
  expect(sent.searchParams.get('basename')).toBeNull()
  expect(sent.searchParams.get('path')).toBeNull()
  expect(sent.searchParams.get('offset')).toBeNull()
  expect(rawRequests.at(-1)).toContain('prefix=dup')
  expect(rawRequests.at(-1)).not.toContain('limit=')
  let url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('dup')
  expect(url.searchParams.get('mode')).toBe('basename-prefix')

  // No trimming, case folding, normalization or wildcard conversion; the
  // literal prefix including leading/trailing spaces and `%_*` is sent once.
  const padded = '  A b%_*  '
  await page.locator('#search').fill(padded)
  await page.locator('#search').press('Enter')
  expect(prefixRequests.at(-1)!.searchParams.get('prefix')).toBe(padded)
  expect(rawRequests.at(-1)).toContain(`prefix=${encodeURIComponent(padded)}`)
  await expect(page.locator('#search')).toHaveValue(padded)
  expect(new URL(page.url()).searchParams.get('q')).toBe(padded)
  await expect(page.locator('.basename-prefix-hit')).toHaveCount(0)
  await expect(page.locator('.loading')).toContainText(
    'No files with this filename prefix.',
  )

  // Default K=20 truncation notice, never a Load more control.
  await page.locator('#search').fill('many')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-prefix-hit')).toHaveCount(20)
  await expect(page.locator('.basename-prefix-truncated')).toBeVisible()
  await expect(page.locator('.basename-prefix-truncated')).toContainText('Truncated')
  await expect(page.locator('.basename-prefix-truncated')).toContainText('no Load more')
  await expect(page.locator('.search-more')).toHaveCount(0)
  await expect(page.locator('.meta')).toContainText('truncated at 20')

  // Empty and typed 400 states make the prefix mode distinct.
  await page.locator('#search').fill('missing')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-prefix-hit')).toHaveCount(0)
  await expect(page.locator('.basename-prefix-empty')).toContainText(
    'No files with this filename prefix.',
  )
  await expect(page.locator('.meta')).toContainText('Filename prefix · 0 files')
  await page.locator('#search').fill('bad/path')
  await page.locator('#search').press('Enter')
  const error = page.locator('.basename-prefix-error')
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-http-status', '400')
  await expect(error).toHaveAttribute('data-error-code', 'bad_request')
  await expect(error).toContainText('Invalid filename prefix (400 bad_request)')
  await expect(error).toContainText('basename query must not contain path separators')
  await expect(page.locator('.basename-prefix-hit')).toHaveCount(0)
  expect(fallbackRequests).toEqual([])
})

test('filename prefix mode capability is independent and disabled deep links send zero requests', async ({
  page,
}) => {
  await installMocks(page, {
    fileBasenameCapability: true,
    fileBasenamePrefixCapability: false,
  })
  const requests: string[] = []
  page.on('request', (request) => {
    const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
    if (
      pathname === '/api/v1/files/basename-prefix' ||
      pathname === '/api/v1/files/basename' ||
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/search'
    ) {
      requests.push(pathname)
    }
  })
  await openApp(page)
  await expect(page.locator('#search-mode-basename')).toBeEnabled()
  expect(
    await page.locator('#search-mode-basename-prefix').evaluate((el: HTMLOptionElement) => ({
      disabled: el.disabled,
      hidden: el.hidden,
    })),
  ).toEqual({ disabled: true, hidden: true })

  await page.goto('./?q=dup&mode=basename-prefix')
  const unavailable = page.locator('.basename-prefix-unavailable')
  await expect(unavailable).toBeVisible()
  await expect(unavailable).toContainText(
    'Filename prefix search is unavailable on this server.',
  )
  await expect(unavailable).toContainText('features.file_basename_prefix_top_k')
  await expect(unavailable).toContainText(
    'no fallback to full-text or file-path substring search',
  )
  await expect(page.locator('.basename-prefix-hit')).toHaveCount(0)
  await expect(page.locator('#search')).toHaveValue('dup')
  await expect(page.locator('#search-mode')).toHaveValue('basename-prefix')
  const url = new URL(page.url())
  expect(url.searchParams.get('mode')).toBe('basename-prefix')
  expect(url.searchParams.get('q')).toBe('dup')
  expect(requests).toEqual([])
})

test('filename prefix pinned search records captured requestPin across submit, history and reopen', async ({
  page,
}) => {
  let backendSnapshot = 'pin-A'
  const prefixRequests: URL[] = []
  await installMocks(page, {
    snapshotId: () => backendSnapshot,
    fileBasenamePrefixCapability: true,
    fileBasenamePrefix: (url) => {
      prefixRequests.push(url)
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (snapshot !== backendSnapshot) {
        return {
          status: 409,
          json: { error: 'snapshot mismatch', code: 'snapshot_mismatch' },
        }
      }
      return {
        json: basenamePrefixResponse(snapshot, prefix, [
          `a/${prefix}.c`,
          `b/${prefix}.c`,
        ]),
      }
    },
  })
  await page.goto('./?q=old&mode=basename-prefix&snapshot_id=pin-A')
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText([
    'a/old.c',
    'b/old.c',
  ])
  await page.locator('#search').fill('new')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText([
    'a/new.c',
    'b/new.c',
  ])
  let url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('new')
  expect(url.searchParams.get('mode')).toBe('basename-prefix')
  expect(url.searchParams.get('snapshot_id')).toBe('pin-A')
  expect(prefixRequests).toHaveLength(2)
  expect(
    prefixRequests.every(
      (request) => request.searchParams.get('snapshot_id') === 'pin-A',
    ),
  ).toBe(true)

  await page.goBack()
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText([
    'a/old.c',
    'b/old.c',
  ])
  await expect(page.locator('#search')).toHaveValue('old')
  url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('old')
  expect(url.searchParams.get('snapshot_id')).toBe('pin-A')
  await page.goForward()
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText([
    'a/new.c',
    'b/new.c',
  ])
  url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('new')
  expect(url.searchParams.get('snapshot_id')).toBe('pin-A')
  const pinnedSearchUrl = page.url()

  await page.locator('.basename-prefix-hit').first().click()
  await expect(page.locator('#filebar')).toContainText('a/new.c')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe('pin-A')
  await page.goBack()
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText([
    'a/new.c',
    'b/new.c',
  ])
  await expect(page.locator('#search')).toHaveValue('new')
  url = new URL(page.url())
  expect(url.searchParams.get('mode')).toBe('basename-prefix')
  expect(url.searchParams.get('snapshot_id')).toBe('pin-A')

  backendSnapshot = 'pin-B'
  const beforeReopen = prefixRequests.length
  await page.goto(pinnedSearchUrl)
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('.snapshot-unavailable')).toContainText(
    'Pinned snapshot pin-A is unavailable',
  )
  await expect(page.locator('.snapshot-unavailable')).toContainText('pin-B')
  await expect(page.locator('.snapshot-unavailable')).toContainText(
    'No fallback to the current snapshot',
  )
  await expect(page.locator('.basename-prefix-hit')).toHaveCount(0)
  expect(prefixRequests).toHaveLength(beforeReopen)
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe('pin-A')
})

test('filename prefix mode opens with response pin and restores keyboard/direct URL state', async ({
  page,
}) => {
  await installMocks(page, {
    fileBasenamePrefixCapability: true,
    fileBasenamePrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      return {
        json: basenamePrefixResponse(snapshot, prefix, [
          `a/${prefix}.c`,
          `b/${prefix}.c`,
        ]),
      }
    },
  })
  const fileRequests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/file') {
      fileRequests.push(url)
    }
  })
  await page.goto('./?q=dup&mode=basename-prefix')
  await expect(page.locator('.basename-prefix-hit')).toHaveCount(2)
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText([
    'a/dup.c',
    'b/dup.c',
  ])
  await expect(page.locator('#search')).toHaveValue('dup')
  await expect(page.locator('#search-mode')).toHaveValue('basename-prefix')

  await page.locator('#search').focus()
  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.basename-prefix-hit').nth(0)).toBeFocused()
  await page.keyboard.press('Tab')
  await expect(page.locator('.basename-prefix-hit').nth(1)).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(page.locator('#filebar')).toContainText('b/dup.c')
  await expect(page.locator('#editor')).toBeVisible()
  expect(fileRequests.length).toBeGreaterThan(0)
  expect(
    fileRequests.every(
      (url) => url.searchParams.get('snapshot_id') === SNAPSHOT,
    ),
  ).toBe(true)
  expect(
    fileRequests.some((url) => url.searchParams.get('path') === 'b/dup.c'),
  ).toBe(true)
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  await page.goBack()
  await expect(page.locator('.basename-prefix-hit')).toHaveCount(2)
  await expect(page.locator('#search')).toHaveValue('dup')
  await expect(page.locator('#search-mode')).toHaveValue('basename-prefix')
  const backUrl = new URL(page.url())
  expect(backUrl.searchParams.get('q')).toBe('dup')
  expect(backUrl.searchParams.get('mode')).toBe('basename-prefix')
  await page.locator('.basename-prefix-hit').first().click()
  await expect(page.locator('#filebar')).toContainText('a/dup.c')
  expect(
    fileRequests.some((url) => url.searchParams.get('path') === 'a/dup.c'),
  ).toBe(true)
})

test('filename prefix mode reports 409, mismatched response pins and 500 without fallback', async ({
  page,
}) => {
  const prefixRequests: URL[] = []
  const fallbackRequests: string[] = []
  await installMocks(page, {
    fileBasenamePrefixCapability: true,
    fileBasenamePrefix: (url) => {
      prefixRequests.push(url)
      const prefix = url.searchParams.get('prefix') ?? ''
      if (prefix === 'wrong-pin') {
        return {
          status: 409,
          json: {
            error: 'snapshot fixture-snapshot-1 is not the loaded snapshot',
            code: 'snapshot_mismatch',
          },
        }
      }
      if (prefix === 'late-pin') {
        return {
          json: {
            snapshot_id: 'other-snapshot',
            prefix,
            limit: 20,
            files: [{ path: 'a/late.c', lang: 'c', size: 10, mtime: 1 }],
            truncated: false,
          },
        }
      }
      if (prefix === 'internal') {
        return {
          status: 500,
          json: {
            error: 'snapshot metadata is missing for indexed basename file id 9',
            code: 'internal',
          },
        }
      }
      return {
        json: basenamePrefixResponse(
          url.searchParams.get('snapshot_id') ?? '',
          prefix,
          [],
        ),
      }
    },
  })
  page.on('request', (request) => {
    const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
    if (
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files/basename'
    ) {
      fallbackRequests.push(request.url())
    }
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'basename-prefix')
  await page.locator('#search').fill('wrong-pin')
  await page.locator('#search').press('Enter')
  const error = page.locator('.basename-prefix-error')
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toContainText('Snapshot mismatch (409 snapshot_mismatch)')
  await expect(error).toContainText('No fallback to the current snapshot')
  await expect(page.locator('.basename-prefix-hit')).toHaveCount(0)
  await expect(page.locator('#stats')).toContainText('snapshot changed')
  await expect(page.locator('#stats button')).toHaveText('Reload')
  expect(prefixRequests).toHaveLength(1)
  expect(prefixRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  await page.locator('#search').fill('late-pin')
  await page.locator('#search').press('Enter')
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(page.locator('.basename-prefix-hit')).toHaveCount(0)
  expect(prefixRequests).toHaveLength(2)
  expect(
    prefixRequests.every(
      (url) => url.searchParams.get('snapshot_id') === SNAPSHOT,
    ),
  ).toBe(true)

  await page.locator('#search').fill('internal')
  await page.locator('#search').press('Enter')
  await expect(error).toHaveAttribute('data-http-status', '500')
  await expect(error).toHaveAttribute('data-error-code', 'internal')
  await expect(error).toContainText('Filename prefix search failed (500 internal)')
  await expect(page.locator('.basename-prefix-hit')).toHaveCount(0)
  expect(fallbackRequests).toEqual([])
})

test('filename prefix mode drops delayed stale responses across query, exact mode and file', async ({
  page,
}) => {
  await installMocks(page, {
    fileBasenameCapability: true,
    fileBasenamePrefixCapability: true,
    fileBasename: (url) => {
      const basename = url.searchParams.get('basename') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      return {
        json: basenameResponse(snapshot, basename, [`exact/${basename}.c`]),
      }
    },
  })
  let holdNext = false
  let releaseHold: () => void = () => {}
  let markHeld: () => void = () => {}
  let held: Promise<void> = Promise.resolve()
  const prefixRequests: string[] = []
  const armHold = () => {
    holdNext = true
    held = new Promise<void>((resolve) => {
      releaseHold = resolve
    })
    return new Promise<void>((resolve) => {
      markHeld = resolve
    })
  }
  await page.route('**/api/v1/files/basename-prefix**', async (route) => {
    const url = new URL(route.request().url())
    const prefix = url.searchParams.get('prefix') ?? ''
    const snapshot = url.searchParams.get('snapshot_id') ?? SNAPSHOT
    prefixRequests.push(prefix)
    if (holdNext) {
      holdNext = false
      const gate = held
      markHeld()
      await gate
      await route.fulfill({
        json: basenamePrefixResponse(snapshot, prefix, [`stale/${prefix}.c`]),
      })
      return
    }
    await route.fulfill({
      json: basenamePrefixResponse(snapshot, prefix, [`rendered/${prefix}.c`]),
    })
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'basename-prefix')

  // 1) Delayed old prefix query cannot overwrite a newer prefix query.
  let started = armHold()
  await page.locator('#search').fill('slow-query')
  await page.locator('#search').press('Enter')
  await started
  await page.locator('#search').fill('fast-query')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    'rendered/fast-query.c',
  )
  releaseHold()
  await page.waitForTimeout(100)
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    'rendered/fast-query.c',
  )
  expect(new URL(page.url()).searchParams.get('q')).toBe('fast-query')

  // 2) Delayed prefix response cannot overwrite switching to Exact filename.
  started = armHold()
  await page.locator('#search').fill('slow-mode')
  await page.locator('#search').press('Enter')
  await started
  await page.selectOption('#search-mode', 'basename')
  await page.locator('#search').fill('exact-term')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-hit .tx')).toHaveText(
    'exact/exact-term.c',
  )
  releaseHold()
  await page.waitForTimeout(100)
  await expect(page.locator('.basename-hit .tx')).toHaveText(
    'exact/exact-term.c',
  )
  await expect(page.locator('.basename-prefix-hit')).toHaveCount(0)
  const exactUrl = new URL(page.url())
  expect(exactUrl.searchParams.get('mode')).toBe('basename')
  expect(exactUrl.searchParams.get('q')).toBe('exact-term')
  expect(exactUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // 3) Delayed prefix response cannot overwrite switching to File path.
  await page.selectOption('#search-mode', 'basename-prefix')
  await page.locator('#search').fill('warm-prefix')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    'rendered/warm-prefix.c',
  )
  started = armHold()
  await page.locator('#search').fill('slow-file-mode')
  await page.locator('#search').press('Enter')
  await started
  await page.selectOption('#search-mode', 'file')
  await page.locator('#search').fill('kern')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.file-hit')).toContainText('systemcalls.c')
  releaseHold()
  await page.waitForTimeout(100)
  await expect(page.locator('.file-hit')).toContainText('systemcalls.c')
  await expect(page.locator('.basename-prefix-hit')).toHaveCount(0)
  const fileModeUrl = new URL(page.url())
  expect(fileModeUrl.searchParams.get('mode')).toBe('file')
  expect(fileModeUrl.searchParams.get('q')).toBe('kern')

  // 4) Delayed prefix response cannot overwrite opening a file from the tree.
  await page.selectOption('#search-mode', 'basename-prefix')
  await page.locator('#search').fill('warm-file')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    'rendered/warm-file.c',
  )
  started = armHold()
  await page.locator('#search').fill('slow-file-open')
  await page.locator('#search').press('Enter')
  await started
  await page.locator('.tree-file', { hasText: 'README.md' }).click()
  await expect(page.locator('#filebar')).toContainText('README.md')
  await expect(page.locator('#editor')).toBeVisible()
  releaseHold()
  await page.waitForTimeout(100)
  await expect(page.locator('#filebar')).toContainText('README.md')
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#results')).toBeHidden()
  expect(new URL(page.url()).searchParams.get('path')).toBe('README.md')
})

test('filename prefix mode preserves nested deployment base and API base', async ({
  page,
}) => {
  await installMocks(page, {
    fileBasenamePrefixCapability: true,
    fileBasenamePrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      return {
        json: basenamePrefixResponse(snapshot, prefix, [
          `a/${prefix}.c`,
          `b/${prefix}.c`,
        ]),
      }
    },
  })
  const requests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.endsWith('/api/v1/files/basename-prefix')) {
      requests.push(url)
    }
  })
  const nested = new URL('http://127.0.0.1:4173/openxref/nested/project/')
  nested.searchParams.set('q', 'dup')
  nested.searchParams.set('mode', 'basename-prefix')
  await page.goto(nested.toString())
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText([
    'a/dup.c',
    'b/dup.c',
  ])
  const current = new URL(page.url())
  expect(current.pathname).toBe('/openxref/nested/project/')
  expect(current.searchParams.get('q')).toBe('dup')
  expect(current.searchParams.get('mode')).toBe('basename-prefix')
  expect(requests).toHaveLength(1)
  expect(requests[0].pathname).toBe('/openxref/api/v1/files/basename-prefix')
  expect([...requests[0].searchParams.keys()].sort()).toEqual([
    'prefix',
    'snapshot_id',
  ])
  expect(requests[0].searchParams.get('prefix')).toBe('dup')
})

function treeDescendantResponse(
  snapshot_id: string,
  directory: string,
  entries: string[],
  truncated = false,
  limit = 20,
) {
  return {
    snapshot_id,
    directory,
    limit,
    entries: entries.map((path) => ({ path })),
    truncated,
    work: {
      algorithm: 'sorted_directory_paths_prefix_binary_search',
      binary_search_probes: 1,
      sequential_paths_checked: entries.length,
      paths_accessed: entries.length + 1,
      entries_returned: entries.length,
    },
  }
}

function directoryHistoryResponse(
  snapshot_id: string,
  path: string,
  entries: Array<Record<string, unknown>>,
  overrides: Record<string, unknown> = {},
) {
  return {
    snapshot_id,
    recorded_commit: 'anchor-commit-1',
    path,
    max_commits_scanned: 256,
    max_output_bytes: 262144,
    entries,
    commits_scanned: entries.length,
    output_bytes: entries.length > 0 ? 256 : 0,
    has_next: false,
    range_exhausted: true,
    complete: true,
    truncated: false,
    shallow: false,
    renames_followed: false,
    rename_boundary_note:
      'directory history is for this literal repo-relative directory path only; directory renames are not followed and appear as a same-path deletion plus an addition at the new path',
    incomplete_reasons: [],
    ...overrides,
  }
}

function directoryHistoryEntry(
  commit: string,
  subject: string,
  parents: string[] = [],
) {
  return {
    commit,
    parents,
    author_name: 'Directory Author',
    author_email: 'directory@example.test',
    author_time: 1700000001,
    committer_time: 1700000002,
    subject,
  }
}

function directoryHistoryRequests(page: Page): URL[] {
  const requests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/directory/history') {
      requests.push(url)
    }
  })
  return requests
}

function directoryHistoryPageResponse(
  snapshot_id: string,
  path: string,
  entries: Array<Record<string, unknown>>,
  overrides: Record<string, unknown> = {},
) {
  return directoryHistoryResponse(snapshot_id, path, entries, {
    page_size: 20,
    next_page_token: null,
    ...overrides,
  })
}

function directoryHistoryPageRequests(page: Page): URL[] {
  const requests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (
      url.pathname.replace(/^\/openxref/, '') ===
      '/api/v1/directory/history/pages'
    ) {
      requests.push(url)
    }
  })
  return requests
}

test('directory history pages use strict #96 query shapes, append in order, and ignore duplicate clicks', async ({
  page,
}) => {
  const pageRequests: URL[] = []
  let legacyRequests = 0
  page.on('request', (request) => {
    const url = new URL(request.url())
    const p = url.pathname.replace(/^\/openxref/, '')
    if (p === '/api/v1/directory/history/pages') pageRequests.push(url)
    if (p === '/api/v1/directory/history') legacyRequests += 1
  })
  const entries = [
    directoryHistoryEntry('1'.repeat(40), 'DIR PAGE ONE A'),
    directoryHistoryEntry('2'.repeat(40), 'DIR PAGE ONE B'),
    directoryHistoryEntry('3'.repeat(40), 'DIR PAGE TWO A'),
    directoryHistoryEntry('4'.repeat(40), 'DIR PAGE THREE A'),
  ]
  await installMocks(page, {
    directoryHistoryPagesCapability: true,
    directoryHistoryPages: (url) => {
      const token = url.searchParams.get('page_token')
      if (token === 'dir-tok-1') {
        return {
          json: directoryHistoryPageResponse(SNAPSHOT, 'src', [entries[2]], {
            has_next: true,
            range_exhausted: false,
            complete: false,
            next_page_token: 'dir-tok-2',
            commits_scanned: 3,
            output_bytes: 300,
            page_size: 2,
          }),
        }
      }
      if (token === 'dir-tok-2') {
        return {
          json: directoryHistoryPageResponse(SNAPSHOT, 'src', [entries[3]], {
            has_next: false,
            range_exhausted: true,
            complete: true,
            next_page_token: null,
            commits_scanned: 4,
            output_bytes: 400,
            page_size: 2,
          }),
        }
      }
      return {
        json: directoryHistoryPageResponse(
          SNAPSHOT,
          url.searchParams.get('path') ?? 'src',
          [entries[0], entries[1]],
          {
            has_next: true,
            range_exhausted: false,
            complete: false,
            next_page_token: 'dir-tok-1',
            commits_scanned: 2,
            output_bytes: 200,
            page_size: 2,
            recorded_commit: 'dir-anchor-page',
          },
        ),
      }
    },
  })
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  const initialUrl = page.url()
  expect(pageRequests).toHaveLength(0)
  expect(legacyRequests).toBe(0)
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(2)
  expect(pageRequests).toHaveLength(1)
  expect(legacyRequests).toBe(0)
  const first = pageRequests[0]
  expect([...first.searchParams.keys()].sort()).toEqual([
    'path',
    'snapshot_id',
  ])
  expect(first.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(first.searchParams.get('path')).toBe('src')
  expect(first.searchParams.has('page_size')).toBe(false)
  await expect(page.locator('.directory-history-recorded')).toContainText(
    'dir-anchor-page',
  )
  await expect(page.locator('.directory-history-path')).toHaveText('src')
  await expect(page.locator('.directory-history-range')).toContainText(
    'Entries 2 (1 page)',
  )
  await expect(page.locator('.directory-history-range')).toContainText(
    'page size 2',
  )
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-pages-loaded',
    '1',
  )
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-has-next',
    'true',
  )
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-complete',
    'false',
  )
  await expect(page.locator('.directory-history-more')).toBeVisible()
  await expect(page.locator('.directory-history-more')).toHaveText('Load more')
  await expect(page.locator('.directory-history-more-status')).toBeVisible()
  await expect(page.locator('.directory-history-complete')).toHaveCount(0)
  await expect(page.locator('.directory-history-partial')).toHaveCount(0)
  await expect(page.locator('.directory-history-entry-subject')).toHaveText([
    entries[0].subject as string,
    entries[1].subject as string,
  ])
  expect(await page.locator('.directory-history-panel').innerText()).not.toContain(
    'dir-tok-1',
  )

  // Drain the click queue synchronously: only one continuation request may
  // be issued for this page position.
  await page
    .locator('.directory-history-more')
    .evaluate((element: HTMLButtonElement) => {
      element.click()
      element.click()
      element.click()
    })
  await expect(page.locator('.directory-history-entry')).toHaveCount(3)
  expect(pageRequests).toHaveLength(2)
  const second = pageRequests[1]
  expect([...second.searchParams.keys()].sort()).toEqual(['page_token'])
  expect(second.searchParams.get('page_token')).toBe('dir-tok-1')
  expect(second.searchParams.get('snapshot_id')).toBeNull()
  expect(second.searchParams.get('path')).toBeNull()
  expect(second.searchParams.get('page_size')).toBeNull()
  await expect(page.locator('.directory-history-entry-subject')).toHaveText([
    entries[0].subject as string,
    entries[1].subject as string,
    entries[2].subject as string,
  ])
  await expect(page.locator('.directory-history-range')).toContainText(
    'Entries 3 (2 pages)',
  )
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-pages-loaded',
    '2',
  )
  expect(await page.locator('.directory-history-panel').innerText()).not.toContain(
    'dir-tok-2',
  )
  expect(page.url()).toBe(initialUrl)

  await page.locator('.directory-history-more').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(4)
  expect(pageRequests).toHaveLength(3)
  const third = pageRequests[2]
  expect([...third.searchParams.keys()].sort()).toEqual(['page_token'])
  expect(third.searchParams.get('page_token')).toBe('dir-tok-2')
  const finalText = await page.locator('.directory-history-panel').innerText()
  expect(finalText).not.toContain('dir-tok-1')
  expect(finalText).not.toContain('dir-tok-2')
  await expect(page.locator('.directory-history-more')).toHaveCount(0)
  await expect(page.locator('.directory-history-complete')).toBeVisible()
  await expect(page.locator('.directory-history-complete')).toContainText(
    'Complete',
  )
  await expect(page.locator('.directory-history-partial')).toHaveCount(0)
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-complete',
    'true',
  )
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-has-next',
    'false',
  )
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-pages-loaded',
    '3',
  )
  expect(page.url()).toBe(initialUrl)
  expect(await page.evaluate(() => JSON.stringify(history.state))).not.toContain(
    'dir-tok-1',
  )
  await page.locator('.directory-history-close').click()
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  await expect(page.locator('.directory-history-open')).toBeFocused()
  expect(legacyRequests).toBe(0)
})

test('directory history pages reuse an idle loaded panel without new requests and first-page failure retry starts a fresh session', async ({
  page,
}) => {
  let firstPageFails = true
  const entries = [
    directoryHistoryEntry('1'.repeat(40), 'REUSE PAGE ONE A'),
    directoryHistoryEntry('2'.repeat(40), 'REUSE PAGE ONE B'),
    directoryHistoryEntry('3'.repeat(40), 'REUSE PAGE TWO A'),
    directoryHistoryEntry('4'.repeat(40), 'REUSE PAGE THREE A'),
  ]
  await installMocks(page, {
    directoryHistoryPagesCapability: true,
    directoryHistoryPages: (url) => {
      const token = url.searchParams.get('page_token')
      const path = url.searchParams.get('path') ?? 'src'
      if (token === 'reuse-tok-1') {
        return {
          json: directoryHistoryPageResponse(SNAPSHOT, path, [entries[2]], {
            has_next: true,
            range_exhausted: false,
            complete: false,
            next_page_token: 'reuse-tok-2',
            commits_scanned: 3,
            output_bytes: 300,
            page_size: 2,
          }),
        }
      }
      if (token === 'reuse-tok-2') {
        return {
          json: directoryHistoryPageResponse(SNAPSHOT, path, [entries[3]], {
            has_next: false,
            range_exhausted: true,
            complete: true,
            next_page_token: null,
            commits_scanned: 4,
            output_bytes: 400,
            page_size: 2,
          }),
        }
      }
      if (firstPageFails) {
        return {
          status: 500,
          json: { error: 'first page failure', code: 'internal' },
        }
      }
      return {
        json: directoryHistoryPageResponse(SNAPSHOT, path, [entries[0], entries[1]], {
          has_next: true,
          range_exhausted: false,
          complete: false,
          next_page_token: 'reuse-tok-1',
          commits_scanned: 2,
          output_bytes: 200,
          page_size: 2,
          recorded_commit: 'reuse-anchor',
        }),
      }
    },
  })
  const pages = directoryHistoryPageRequests(page)
  const legacy = directoryHistoryRequests(page)
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)

  // First-page failure offers an explicit retry only: no auto retry, no
  // fallback to #94 one-shot, and no rows/controls pretending to be loaded.
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-error')).toBeVisible()
  await expect(page.locator('.directory-history-retry')).toBeVisible()
  await expect(page.locator('.directory-history-entry')).toHaveCount(0)
  await expect(page.locator('.directory-history-more')).toHaveCount(0)
  expect(pages).toHaveLength(1)
  expect(legacy).toHaveLength(0)
  await page.waitForTimeout(100)
  expect(pages).toHaveLength(1)

  firstPageFails = false
  await page.locator('.directory-history-retry').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(2)
  await expect(page.locator('.directory-history-entry-subject')).toHaveText([
    'REUSE PAGE ONE A',
    'REUSE PAGE ONE B',
  ])
  await expect(page.locator('.directory-history-retry')).toHaveCount(0)
  expect(pages).toHaveLength(2)
  expect([...pages[1].searchParams.keys()].sort()).toEqual([
    'path',
    'snapshot_id',
  ])
  expect(pages[1].searchParams.get('path')).toBe('src')
  expect(legacy).toHaveLength(0)

  // Load the second page and keep a continuation token available.
  await page.locator('.directory-history-more').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(3)
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-pages-loaded',
    '2',
  )
  await expect(page.locator('.directory-history-range')).toContainText(
    'Entries 3 (2 pages)',
  )
  await expect(page.locator('.directory-history-more')).toHaveText('Load more')
  const beforeReuse = pages.length
  const rowsBefore = await page.locator('.directory-history-entry').allInnerTexts()
  const entry = page.locator('.directory-history-open')

  // Repeated mouse activation of the same entry reuses the loaded idle panel:
  // same rows/progress/continuation, zero new requests, focus on the panel.
  await entry.click()
  await expect(page.locator('.directory-history-panel')).toBeFocused()
  await expect(page.locator('.directory-history-entry')).toHaveCount(3)
  expect(await page.locator('.directory-history-entry').allInnerTexts()).toEqual(
    rowsBefore,
  )
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-pages-loaded',
    '2',
  )
  await expect(page.locator('.directory-history-range')).toContainText(
    'Entries 3 (2 pages)',
  )
  expect(pages).toHaveLength(beforeReuse)

  // Repeated keyboard activation also reuses without a request.
  await entry.focus()
  await entry.press('Enter')
  await expect(page.locator('.directory-history-panel')).toBeFocused()
  await expect(page.locator('.directory-history-entry')).toHaveCount(3)
  expect(pages).toHaveLength(beforeReuse)

  // If focus has moved elsewhere, reuse must not steal it back.
  const close = page.locator('.directory-history-close')
  await close.focus()
  await entry.evaluate((element: HTMLButtonElement) => element.click())
  await expect(close).toBeFocused()
  await expect(page.locator('.directory-history-entry')).toHaveCount(3)
  expect(pages).toHaveLength(beforeReuse)

  // The original continuation token still advances to the third page.
  await page.locator('.directory-history-more').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(4)
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-pages-loaded',
    '3',
  )
  await expect(page.locator('.directory-history-complete')).toBeVisible()
  expect(pages).toHaveLength(beforeReuse + 1)
  expect(pages[beforeReuse].searchParams.get('page_token')).toBe('reuse-tok-2')

  // Closing and reopening still starts a brand-new session from page one.
  await page.locator('.directory-history-close').click()
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  const beforeReopen = pages.length
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(2)
  expect(pages).toHaveLength(beforeReopen + 1)
  expect(pages[beforeReopen].searchParams.has('page_token')).toBe(false)
  expect([...pages[beforeReopen].searchParams.keys()].sort()).toEqual([
    'path',
    'snapshot_id',
  ])
  expect(legacy).toHaveLength(0)
})

test('directory history pages capability-off keeps #94 one-shot behavior and root stays zero-request', async ({
  page,
}) => {
  const pages = directoryHistoryPageRequests(page)
  const legacy = directoryHistoryRequests(page)
  await installMocks(page, {
    directoryHistoryPagesCapability: false,
    directoryHistory: (url) => ({
      json: directoryHistoryResponse(
        SNAPSHOT,
        url.searchParams.get('path') ?? '',
        [directoryHistoryEntry('legacy-1', 'LEGACY ONE')],
        {
          has_next: true,
          complete: false,
          truncated: true,
          range_exhausted: true,
          incomplete_reasons: ['commit_scan_limit_reached'],
        },
      ),
    }),
  })
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(1)
  await expect(page.locator('.directory-history-has-next')).toContainText(
    'does not provide pagination',
  )
  await expect(page.locator('.directory-history-more')).toHaveCount(0)
  await expect(page.locator('.directory-history-reload')).toHaveCount(0)
  expect(legacy).toHaveLength(1)
  expect(pages).toHaveLength(0)
  expect([...legacy[0].searchParams.keys()].sort()).toEqual([
    'path',
    'snapshot_id',
  ])

  await page.goto('./?dir=')
  await expect(page.locator('.dir-row')).toHaveCount(2)
  await expect(page.locator('.directory-history-open')).toHaveCount(0)
  await page.waitForTimeout(120)
  expect(legacy).toHaveLength(1)
  expect(pages).toHaveLength(0)
})

test('directory history pages normalize literal directory aliases and keep root zero-request', async ({
  page,
}) => {
  const literal = 'src/中文 空格%目录'
  await installMocks(page, {
    directoryHistoryPagesCapability: true,
    directoryHistoryPages: (url) => {
      const path = url.searchParams.get('path') ?? ''
      return {
        json: directoryHistoryPageResponse(
          SNAPSHOT,
          path,
          [directoryHistoryEntry(`commit-${path}`, `History for ${path}`)],
          { has_next: false, complete: true },
        ),
      }
    },
  })
  const pages = directoryHistoryPageRequests(page)
  await page.route('**/api/v1/tree**', async (route) => {
    const url = new URL(route.request().url())
    const path = (url.searchParams.get('path') ?? '').replace(
      /^\/+|\/+$/g,
      '',
    )
    const entries =
      path === ''
        ? [
            { path: literal, dir: true, lang: null },
            { path: 'README.md', dir: false, lang: 'markdown' },
          ]
        : path === literal
          ? [{ path: `${literal}/file.txt`, dir: false, lang: null }]
          : []
    await route.fulfill({
      json:
        url.searchParams.get('limit') !== null
          ? {
              snapshot_id: SNAPSHOT,
              entries,
              complete: true,
              next_cursor: null,
            }
          : { snapshot_id: SNAPSHOT, entries },
    })
  })
  for (const rawDir of [`/${literal}`, `${literal}/`, `//${literal}//`]) {
    await page.goto(`./?dir=${encodeURIComponent(rawDir)}`)
    await expect(page.locator('.dir-row').first()).toBeVisible()
    await expect(page.locator('.directory-history-open')).toBeVisible()
    const before = page.url()
    expect(new URL(before).searchParams.get('dir')).toBe(rawDir)
    const countBefore = pages.length
    await page.locator('.directory-history-open').click()
    await expect(page.locator('.directory-history-entry-subject')).toHaveText(
      `History for ${literal}`,
    )
    expect(pages).toHaveLength(countBefore + 1)
    const sent = pages.at(-1)!
    expect([...sent.searchParams.keys()].sort()).toEqual([
      'path',
      'snapshot_id',
    ])
    expect(sent.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(sent.searchParams.get('path')).toBe(literal)
    expect(sent.searchParams.has('page_size')).toBe(false)
    expect(sent.toString()).toContain(`path=${encodeURIComponent(literal)}`)
    expect(page.url()).toBe(before)
    await page.locator('.directory-history-close').click()
    await expect(page.locator('.directory-history-open')).toBeFocused()
  }
  const countBeforeRoot = pages.length
  await page.goto('./?dir=%2F')
  await expect(page.locator('.dir-row')).toHaveCount(2)
  await expect(page.locator('.directory-history-open')).toHaveCount(0)
  await page.waitForTimeout(120)
  expect(pages).toHaveLength(countBeforeRoot)
})

test('directory history pages distinguish exhausted complete, partial caps/shallow and sparse empty pages', async ({
  page,
}) => {
  const e1 = directoryHistoryEntry('page-e1', 'PAGE ENTRY ONE')
  const e2 = directoryHistoryEntry('page-e2', 'PAGE ENTRY TWO')
  let scenario: 'pages' | 'complete-empty' | 'partial-empty' = 'pages'
  await installMocks(page, {
    directoryHistoryPagesCapability: true,
    directoryHistoryPages: (url) => {
      const token = url.searchParams.get('page_token')
      const path = url.searchParams.get('path') ?? 'src'
      if (scenario === 'complete-empty') {
        return {
          json: directoryHistoryPageResponse(SNAPSHOT, path, [], {
            has_next: false,
            complete: true,
            range_exhausted: true,
          }),
        }
      }
      if (scenario === 'partial-empty') {
        return {
          json: directoryHistoryPageResponse(SNAPSHOT, path, [], {
            has_next: false,
            complete: false,
            range_exhausted: true,
            shallow: true,
            incomplete_reasons: ['shallow_repository'],
          }),
        }
      }
      if (token === null) {
        return {
          json: directoryHistoryPageResponse(SNAPSHOT, path, [e1], {
            has_next: true,
            complete: false,
            range_exhausted: false,
            shallow: true,
            incomplete_reasons: ['shallow_repository'],
            next_page_token: 'p-1',
            page_size: 20,
            commits_scanned: 1,
            output_bytes: 100,
          }),
        }
      }
      if (token === 'p-1') {
        return {
          json: directoryHistoryPageResponse(SNAPSHOT, path, [], {
            has_next: true,
            complete: false,
            range_exhausted: false,
            shallow: true,
            incomplete_reasons: ['shallow_repository'],
            next_page_token: 'p-2',
            page_size: 20,
            commits_scanned: 2,
            output_bytes: 200,
          }),
        }
      }
      if (token === 'p-2') {
        return {
          json: directoryHistoryPageResponse(SNAPSHOT, path, [e2], {
            has_next: false,
            complete: false,
            range_exhausted: true,
            truncated: true,
            shallow: true,
            incomplete_reasons: [
              'commit_scan_limit_reached',
              'output_byte_limit_reached',
              'shallow_repository',
            ],
            next_page_token: null,
            page_size: 20,
            commits_scanned: 3,
            output_bytes: 300,
          }),
        }
      }
      return {
        status: 400,
        json: { error: 'unexpected token', code: 'invalid_page_token' },
      }
    },
  })
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)

  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(1)
  await expect(page.locator('.directory-history-partial')).toBeVisible()
  await expect(page.locator('.directory-history-partial-shallow')).toBeVisible()
  await expect(page.locator('.directory-history-more')).toBeVisible()
  await expect(page.locator('.directory-history-complete')).toHaveCount(0)
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-complete',
    'false',
  )
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-has-next',
    'true',
  )

  await page.locator('.directory-history-more').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(1)
  await expect(page.locator('.directory-history-page-empty')).toBeVisible()
  await expect(page.locator('.directory-history-page-empty')).toContainText(
    'no additional',
  )
  await expect(page.locator('.directory-history-more')).toBeVisible()
  await expect(page.locator('.directory-history-empty')).toHaveCount(0)
  await expect(page.locator('.directory-history-partial')).toBeVisible()

  await page.locator('.directory-history-more').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(2)
  await expect(page.locator('.directory-history-more')).toHaveCount(0)
  await expect(page.locator('.directory-history-complete')).toHaveCount(0)
  const partial = page.locator('.directory-history-partial')
  await expect(partial).toBeVisible()
  await expect(partial).toHaveAttribute('data-complete', 'false')
  await expect(partial).toHaveAttribute('data-truncated', 'true')
  await expect(partial).toHaveAttribute('data-shallow', 'true')
  await expect(partial).toHaveAttribute(
    'data-incomplete-reasons',
    'commit_scan_limit_reached,output_byte_limit_reached,shallow_repository',
  )
  await expect(page.locator('.directory-history-partial-scan')).toBeVisible()
  await expect(page.locator('.directory-history-partial-output')).toBeVisible()
  await expect(page.locator('.directory-history-partial-shallow')).toBeVisible()
  await expect(page.locator('.directory-history-terminal-partial')).toBeVisible()
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-truncated',
    'true',
  )
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-shallow',
    'true',
  )
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-has-next',
    'false',
  )
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-range-exhausted',
    'true',
  )
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-pages-loaded',
    '3',
  )
  await expect(page.locator('.directory-history-page-empty')).toHaveCount(0)
  await expect(page.locator('.directory-history-empty')).toHaveCount(0)
  await expect(page.locator('.directory-history-empty-partial')).toHaveCount(0)
  await page.locator('.directory-history-close').click()

  scenario = 'complete-empty'
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(0)
  await expect(page.locator('.directory-history-complete')).toBeVisible()
  await expect(page.locator('.directory-history-page-empty')).toBeVisible()
  await expect(page.locator('.directory-history-empty')).toContainText(
    'No directory history entries',
  )
  await expect(page.locator('.directory-history-empty-partial')).toHaveCount(0)
  await expect(page.locator('.directory-history-partial')).toHaveCount(0)
  await expect(page.locator('.directory-history-more')).toHaveCount(0)
  await page.locator('.directory-history-close').click()

  scenario = 'partial-empty'
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(0)
  await expect(page.locator('.directory-history-complete')).toHaveCount(0)
  await expect(page.locator('.directory-history-partial')).toBeVisible()
  await expect(page.locator('.directory-history-partial-shallow')).toBeVisible()
  await expect(page.locator('.directory-history-terminal-partial')).toBeVisible()
  await expect(page.locator('.directory-history-page-empty')).toBeVisible()
  await expect(page.locator('.directory-history-empty')).toHaveCount(0)
  await expect(page.locator('.directory-history-empty-partial')).toBeVisible()
  await expect(page.locator('.directory-history-more')).toHaveCount(0)
  await page.locator('.directory-history-close').click()
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
})

test('directory history pages keyboard Enter keeps focus on Load more, terminal status and does not steal moved focus', async ({
  page,
}) => {
  let release1!: () => void
  const gate1 = new Promise<void>((resolve) => {
    release1 = resolve
  })
  let release2!: () => void
  const gate2 = new Promise<void>((resolve) => {
    release2 = resolve
  })
  let releaseMoved!: () => void
  const gateMoved = new Promise<void>((resolve) => {
    releaseMoved = resolve
  })
  let start1!: () => void
  const started1 = new Promise<void>((resolve) => {
    start1 = resolve
  })
  let start2!: () => void
  const started2 = new Promise<void>((resolve) => {
    start2 = resolve
  })
  let startMoved!: () => void
  const startedMoved = new Promise<void>((resolve) => {
    startMoved = resolve
  })
  let initialCount = 0
  const pages = directoryHistoryPageRequests(page)
  await installMocks(page, {
    directoryHistoryPagesCapability: true,
    directoryHistoryPagesGate: (url) => {
      const token = url.searchParams.get('page_token')
      if (token === 'tok-1') {
        start1()
        return gate1
      }
      if (token === 'tok-2') {
        start2()
        return gate2
      }
      if (token === 'tok-moved') {
        startMoved()
        return gateMoved
      }
      return Promise.resolve()
    },
    directoryHistoryPages: (url) => {
      const token = url.searchParams.get('page_token')
      const path = url.searchParams.get('path') ?? 'src'
      if (token === 'tok-1') {
        return {
          json: directoryHistoryPageResponse(
            SNAPSHOT,
            path,
            [directoryHistoryEntry('k-3', 'KEYBOARD PAGE TWO')],
            {
              has_next: true,
              complete: false,
              range_exhausted: false,
              next_page_token: 'tok-2',
              commits_scanned: 3,
              output_bytes: 300,
            },
          ),
        }
      }
      if (token === 'tok-2') {
        return {
          json: directoryHistoryPageResponse(
            SNAPSHOT,
            path,
            [directoryHistoryEntry('k-4', 'KEYBOARD PAGE THREE')],
            {
              has_next: false,
              complete: true,
              range_exhausted: true,
              next_page_token: null,
              commits_scanned: 4,
              output_bytes: 400,
            },
          ),
        }
      }
      if (token === 'tok-moved') {
        return {
          json: directoryHistoryPageResponse(
            SNAPSHOT,
            path,
            [directoryHistoryEntry('m-3', 'MOVED FOCUS PAGE TWO')],
            {
              has_next: false,
              complete: true,
              range_exhausted: true,
              next_page_token: null,
            },
          ),
        }
      }
      initialCount += 1
      if (initialCount === 1) {
        return {
          json: directoryHistoryPageResponse(
            SNAPSHOT,
            path,
            [
              directoryHistoryEntry('k-1', 'KEYBOARD PAGE ONE A'),
              directoryHistoryEntry('k-2', 'KEYBOARD PAGE ONE B'),
            ],
            {
              has_next: true,
              complete: false,
              range_exhausted: false,
              next_page_token: 'tok-1',
              commits_scanned: 2,
              output_bytes: 200,
            },
          ),
        }
      }
      return {
        json: directoryHistoryPageResponse(
          SNAPSHOT,
          path,
          [
            directoryHistoryEntry('m-1', 'MOVED PAGE ONE A'),
            directoryHistoryEntry('m-2', 'MOVED PAGE ONE B'),
          ],
          {
            has_next: true,
            complete: false,
            range_exhausted: false,
            next_page_token: 'tok-moved',
            commits_scanned: 2,
            output_bytes: 200,
          },
        ),
      }
    },
  })
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(2)
  await page.locator('.directory-history-more').focus()
  await page.keyboard.press('Enter')
  await started1
  expect(pages).toHaveLength(2)
  expect([...pages[1].searchParams.keys()].sort()).toEqual(['page_token'])
  expect(pages[1].searchParams.get('page_token')).toBe('tok-1')
  await expect(page.locator('.directory-history-more')).toHaveText(
    'Loading more…',
  )
  await expect(page.locator('.directory-history-more')).toHaveAttribute(
    'aria-disabled',
    'true',
  )
  await expect(page.locator('.directory-history-more')).toHaveAttribute(
    'aria-busy',
    'true',
  )
  expect(
    await page.evaluate(() =>
      (document.activeElement as HTMLElement | null)?.classList.contains(
        'directory-history-more',
      ),
    ),
  ).toBe(true)
  await page.keyboard.press('Enter')
  await page.waitForTimeout(60)
  expect(pages).toHaveLength(2)
  release1()
  await expect(page.locator('.directory-history-entry')).toHaveCount(3)
  await expect(page.locator('.directory-history-entry').nth(2)).toContainText(
    'KEYBOARD PAGE TWO',
  )
  await expect(page.locator('.directory-history-more')).toHaveText('Load more')
  await expect(page.locator('.directory-history-more')).toHaveAttribute(
    'aria-disabled',
    'false',
  )
  await expect(page.locator('.directory-history-more')).toHaveAttribute(
    'aria-busy',
    'false',
  )
  expect(
    await page.evaluate(() =>
      (document.activeElement as HTMLElement | null)?.classList.contains(
        'directory-history-more',
      ),
    ),
  ).toBe(true)

  await page.keyboard.press('Enter')
  await started2
  expect(pages).toHaveLength(3)
  expect(pages[2].searchParams.get('page_token')).toBe('tok-2')
  release2()
  await expect(page.locator('.directory-history-entry')).toHaveCount(4)
  await expect(page.locator('.directory-history-more')).toHaveCount(0)
  await expect(page.locator('.directory-history-complete')).toBeVisible()
  const terminalFocus = await page.evaluate(() => {
    const active = document.activeElement as HTMLElement | null
    return {
      isBody: active === document.body,
      inPanel: active?.closest('.directory-history-panel') != null,
      className: active?.className ?? '',
    }
  })
  expect(terminalFocus.isBody).toBe(false)
  expect(terminalFocus.inPanel).toBe(true)
  expect(terminalFocus.className).toContain('directory-history-status')
  await page.locator('.directory-history-close').click()
  await expect(page.locator('.directory-history-open')).toBeFocused()

  // User moves focus elsewhere while continuation is pending: completion must
  // not steal it.
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(2)
  await page.locator('.directory-history-more').focus()
  await page.keyboard.press('Enter')
  await startedMoved
  await page.locator('.directory-history-close').focus()
  releaseMoved()
  await expect(page.locator('.directory-history-entry')).toHaveCount(3)
  await expect(page.locator('.directory-history-complete')).toBeVisible()
  expect(
    await page.evaluate(() =>
      (document.activeElement as HTMLElement | null)?.classList.contains(
        'directory-history-close',
      ),
    ),
  ).toBe(true)
  await page.locator('.directory-history-close').click()
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
})

test('directory history pages preserve rows on errors and reload explicitly without concurrent old-token restart', async ({
  page,
}) => {
  const e1 = directoryHistoryEntry('err-e1', 'ERROR ROWS ONE')
  const e2 = directoryHistoryEntry('err-e2', 'ERROR ROWS TWO')
  const f1 = directoryHistoryEntry('fresh-e1', 'FRESH ROWS ONE')
  const f2 = directoryHistoryEntry('fresh-e2', 'FRESH ROWS TWO')
  let noTokenCount = 0
  let holdSecondInitial = false
  let releaseSecond: () => void = () => {}
  let secondGate: Promise<void> = Promise.resolve()
  let markSecond: () => void = () => {}
  let secondStarted: Promise<void> = Promise.resolve()
  let conflictToken: string | null = null
  await installMocks(page, {
    directoryHistoryPagesCapability: true,
    directoryHistoryPagesGate: (url) => {
      if (!url.searchParams.has('page_token')) {
        noTokenCount += 1
        if (noTokenCount === 2 && holdSecondInitial) {
          holdSecondInitial = false
          const gate = secondGate
          markSecond()
          return gate
        }
      }
      return Promise.resolve()
    },
    directoryHistoryPages: (url) => {
      const token = url.searchParams.get('page_token')
      const path = url.searchParams.get('path') ?? 'src'
      if (token === null) {
        if (noTokenCount === 1) {
          return {
            json: directoryHistoryPageResponse(SNAPSHOT, path, [e1, e2], {
              has_next: true,
              complete: false,
              range_exhausted: false,
              next_page_token: 'tok-A',
              commits_scanned: 2,
              output_bytes: 200,
            }),
          }
        }
        return {
          json: directoryHistoryPageResponse(SNAPSHOT, path, [f1, f2], {
            has_next: true,
            complete: false,
            range_exhausted: false,
            next_page_token: 'tok-fresh',
            recorded_commit: 'fresh-anchor',
            commits_scanned: 10,
            output_bytes: 1000,
          }),
        }
      }
      if (token === 'tok-A') {
        return {
          status: 500,
          json: { error: 'temporary page failure', code: 'internal' },
        }
      }
      if (token === 'tok-fresh') {
        if (conflictToken === 'tok-fresh') {
          return {
            status: 409,
            json: {
              error: 'position conflict',
              code: 'directory_history_page_conflict',
            },
          }
        }
        return {
          json: directoryHistoryPageResponse(
            SNAPSHOT,
            'src',
            [directoryHistoryEntry('fresh-e3', 'FRESH ROWS THREE')],
            {
              has_next: false,
              complete: true,
              range_exhausted: true,
              next_page_token: null,
              commits_scanned: 11,
              output_bytes: 1100,
            },
          ),
        }
      }
      return {
        status: 400,
        json: { error: 'unexpected token', code: 'invalid_page_token' },
      }
    },
  })
  const pages = directoryHistoryPageRequests(page)
  const legacy = directoryHistoryRequests(page)
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  const initialUrl = page.url()
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(2)
  expect(pages).toHaveLength(1)
  expect(legacy).toHaveLength(0)

  await page.locator('.directory-history-more').click()
  const error = page.locator('.directory-history-page-error')
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-http-status', '500')
  await expect(error).toHaveAttribute('data-error-code', 'internal')
  await expect(error).toContainText('Directory history request failed')
  await expect(page.locator('.directory-history-entry')).toHaveCount(2)
  await expect(page.locator('.directory-history-more')).toHaveCount(0)
  await expect(page.locator('.directory-history-reload')).toBeVisible()
  expect(
    await page.evaluate(() =>
      (document.activeElement as HTMLElement | null)?.classList.contains(
        'directory-history-reload',
      ),
    ),
  ).toBe(true)
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-error',
    'true',
  )
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-error-code',
    'internal',
  )
  await page.waitForTimeout(100)
  expect(pages).toHaveLength(2)
  expect(legacy).toHaveLength(0)
  expect(await page.locator('.directory-history-panel').innerText()).not.toContain(
    'tok-A',
  )

  // Explicit reload keeps old rows until a fresh first page succeeds, and
  // repeated triggers while restarting cannot issue concurrent requests.
  holdSecondInitial = true
  secondGate = new Promise<void>((resolve) => {
    releaseSecond = resolve
  })
  secondStarted = new Promise<void>((resolve) => {
    markSecond = resolve
  })
  await page.locator('.directory-history-reload').click()
  await secondStarted
  expect(pages).toHaveLength(3)
  expect([...pages[2].searchParams.keys()].sort()).toEqual([
    'path',
    'snapshot_id',
  ])
  expect(pages[2].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(pages[2].searchParams.get('path')).toBe('src')
  await expect(page.locator('.directory-history-reloading')).toBeVisible()
  await expect(page.locator('.directory-history-entry')).toHaveCount(2)
  await expect(page.locator('.directory-history-entry').nth(0)).toContainText(
    'ERROR ROWS ONE',
  )
  await page
    .locator('.directory-history-open')
    .evaluate((element: HTMLButtonElement) => {
      element.click()
      element.click()
    })
  await page.waitForTimeout(60)
  expect(pages).toHaveLength(3)
  releaseSecond()
  await expect(page.locator('.directory-history-entry')).toHaveCount(2)
  await expect(page.locator('.directory-history-entry').nth(0)).toContainText(
    'FRESH ROWS ONE',
  )
  await expect(page.locator('.directory-history-panel')).not.toContainText(
    'ERROR ROWS ONE',
  )
  await expect(page.locator('.directory-history-recorded')).toContainText(
    'fresh-anchor',
  )
  await expect(page.locator('.directory-history-reloading')).toHaveCount(0)
  await expect(page.locator('.directory-history-error')).toHaveCount(0)
  await expect(page.locator('.directory-history-more')).toBeVisible()
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-pages-loaded',
    '1',
  )
  expect(pages).toHaveLength(3)
  expect(legacy).toHaveLength(0)

  conflictToken = 'tok-fresh'
  await page.locator('.directory-history-more').click()
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toHaveAttribute(
    'data-error-code',
    'directory_history_page_conflict',
  )
  await expect(error).toContainText('Directory history page position conflict')
  await expect(page.locator('.directory-history-entry')).toHaveCount(2)
  await expect(page.locator('.directory-history-entry').nth(0)).toContainText(
    'FRESH ROWS ONE',
  )
  await expect(page.locator('.directory-history-more')).toHaveCount(0)
  await expect(page.locator('.directory-history-reload')).toBeVisible()
  expect(
    await page.evaluate(() =>
      (document.activeElement as HTMLElement | null)?.classList.contains(
        'directory-history-reload',
      ),
    ),
  ).toBe(true)
  await page.waitForTimeout(100)
  expect(pages).toHaveLength(4)
  expect(legacy).toHaveLength(0)
  expect(await page.locator('.directory-history-panel').innerText()).not.toContain(
    'tok-fresh',
  )
  expect(page.url()).toBe(initialUrl)
})

test('directory history pages keep rows on expired token and wrong-pin responses and first-page errors never fall back to one-shot', async ({
  page,
}) => {
  let scenario:
    | 'expired'
    | 'wrong-cont'
    | 'first-500'
    | 'wrong-first' = 'expired'
  await installMocks(page, {
    directoryHistoryPagesCapability: true,
    directoryHistoryPages: (url) => {
      const token = url.searchParams.get('page_token')
      const path = url.searchParams.get('path') ?? 'src'
      if (token === 'tok-1') {
        if (scenario === 'expired') {
          return {
            status: 410,
            json: {
              error: 'page token expired',
              code: 'directory_history_page_unavailable',
            },
          }
        }
        if (scenario === 'wrong-cont') {
          return {
            json: directoryHistoryPageResponse(
              'other-snapshot',
              'src',
              [directoryHistoryEntry('bad-cont', 'BAD NEW GEN CONT')],
              { has_next: false, complete: true, range_exhausted: true },
            ),
          }
        }
      }
      if (scenario === 'first-500') {
        return {
          status: 500,
          json: { error: 'first page failure', code: 'internal' },
        }
      }
      if (scenario === 'wrong-first') {
        return {
          json: directoryHistoryPageResponse(
            'other-snapshot',
            path,
            [directoryHistoryEntry('bad-first', 'BAD NEW GEN FIRST')],
            { has_next: false, complete: true, range_exhausted: true },
          ),
        }
      }
      return {
        json: directoryHistoryPageResponse(
          SNAPSHOT,
          path,
          [directoryHistoryEntry('keep-1', 'KEEP ROW ONE')],
          {
            has_next: true,
            complete: false,
            range_exhausted: false,
            next_page_token: 'tok-1',
            commits_scanned: 1,
            output_bytes: 100,
          },
        ),
      }
    },
  })
  const pages = directoryHistoryPageRequests(page)
  const legacy = directoryHistoryRequests(page)
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  const initialUrl = page.url()

  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(1)
  await page.locator('.directory-history-more').click()
  let error = page.locator('.directory-history-page-error')
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-http-status', '410')
  await expect(error).toHaveAttribute(
    'data-error-code',
    'directory_history_page_unavailable',
  )
  await expect(error).toContainText('Directory history page unavailable')
  await expect(page.locator('.directory-history-entry')).toHaveCount(1)
  await expect(page.locator('.directory-history-entry')).toContainText(
    'KEEP ROW ONE',
  )
  await expect(page.locator('.directory-history-reload')).toBeVisible()
  expect(
    await page.evaluate(() =>
      (document.activeElement as HTMLElement | null)?.classList.contains(
        'directory-history-reload',
      ),
    ),
  ).toBe(true)
  await page.waitForTimeout(100)
  expect(pages).toHaveLength(2)
  expect(legacy).toHaveLength(0)
  await expect(page.locator('.directory-history-panel')).not.toContainText(
    'tok-1',
  )
  await page.locator('.directory-history-close').click()
  await expect(page.locator('.directory-history-open')).toBeFocused()

  scenario = 'wrong-cont'
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(1)
  await page.locator('.directory-history-more').click()
  error = page.locator('.directory-history-page-error')
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toContainText('Snapshot mismatch (snapshot_mismatch)')
  await expect(error).toContainText(
    `No fallback to the current snapshot was performed (requested pin ${SNAPSHOT})`,
  )
  await expect(page.locator('.directory-history-entry')).toHaveCount(1)
  await expect(page.locator('.directory-history-entry')).toContainText(
    'KEEP ROW ONE',
  )
  await expect(page.locator('.directory-history-panel')).not.toContainText(
    'BAD NEW GEN CONT',
  )
  await expect(page.locator('.directory-history-reload')).toBeVisible()
  await page.waitForTimeout(100)
  expect(pages).toHaveLength(4)
  expect(legacy).toHaveLength(0)
  await page.locator('.directory-history-close').click()

  scenario = 'first-500'
  const beforeFirst500 = pages.length
  await page.locator('.directory-history-open').click()
  const firstError = page.locator('.directory-history-error')
  await expect(firstError).toBeVisible()
  await expect(firstError).toHaveAttribute('data-error-code', 'internal')
  await expect(firstError).toContainText('Directory history failed')
  await expect(page.locator('.directory-history-entry')).toHaveCount(0)
  expect(pages).toHaveLength(beforeFirst500 + 1)
  expect(legacy).toHaveLength(0)
  expect(page.url()).toBe(initialUrl)
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await page.locator('.directory-history-close').click()
  await expect(page.locator('.directory-history-open')).toBeFocused()

  scenario = 'wrong-first'
  const beforeWrongFirst = pages.length
  await page.locator('.directory-history-open').click()
  const wrongFirstError = page.locator('.directory-history-error')
  await expect(wrongFirstError).toBeVisible()
  await expect(wrongFirstError).toHaveAttribute(
    'data-error-code',
    'snapshot_mismatch',
  )
  await expect(wrongFirstError).toContainText('Snapshot mismatch')
  await expect(wrongFirstError).toContainText(
    'No fallback to the current snapshot',
  )
  await expect(wrongFirstError).toContainText(SNAPSHOT)
  await expect(page.locator('.directory-history-panel')).not.toContainText(
    'BAD NEW GEN FIRST',
  )
  expect(pages).toHaveLength(beforeWrongFirst + 1)
  expect(legacy).toHaveLength(0)
  expect(page.url()).toBe(initialUrl)
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await page.locator('.directory-history-close').click()
})

test('directory history pages close and reopen uses a new session and drops old delayed continuation', async ({
  page,
}) => {
  let releaseOld!: () => void
  const oldGate = new Promise<void>((resolve) => {
    releaseOld = resolve
  })
  let startOld!: () => void
  const oldStarted = new Promise<void>((resolve) => {
    startOld = resolve
  })
  let initialCount = 0
  const tokenRequests: string[] = []
  await installMocks(page, {
    directoryHistoryPagesCapability: true,
    directoryHistoryPagesGate: (url) => {
      if (url.searchParams.get('page_token') === 'old-token') {
        startOld()
        return oldGate
      }
      return Promise.resolve()
    },
    directoryHistoryPages: (url) => {
      const token = url.searchParams.get('page_token')
      const path = url.searchParams.get('path') ?? 'src'
      if (token) {
        tokenRequests.push(token)
        if (token === 'old-token') {
          return {
            json: directoryHistoryPageResponse(
              SNAPSHOT,
              'src',
              [directoryHistoryEntry('old-late', 'STALE OLD PAGE TWO')],
              { has_next: false, complete: true, range_exhausted: true },
            ),
          }
        }
        return {
          json: directoryHistoryPageResponse(
            SNAPSHOT,
            'src',
            [directoryHistoryEntry('new-late', 'NEW PAGE TWO')],
            { has_next: false, complete: true, range_exhausted: true },
          ),
        }
      }
      initialCount += 1
      if (initialCount === 1) {
        return {
          json: directoryHistoryPageResponse(
            SNAPSHOT,
            path,
            [directoryHistoryEntry('old-init', 'OLD PAGE ONE')],
            {
              has_next: true,
              complete: false,
              range_exhausted: false,
              next_page_token: 'old-token',
            },
          ),
        }
      }
      return {
        json: directoryHistoryPageResponse(
          SNAPSHOT,
          path,
          [directoryHistoryEntry('new-init', 'NEW PAGE ONE')],
          {
            has_next: true,
            complete: false,
            range_exhausted: false,
            next_page_token: 'new-token',
          },
        ),
      }
    },
  })
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-entry')).toContainText(
    'OLD PAGE ONE',
  )
  const oldUrl = page.url()
  await page.locator('.directory-history-more').click()
  await oldStarted
  await page.locator('.directory-history-close').click()
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  await expect(page.locator('.directory-history-open')).toBeFocused()
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(1)
  await expect(page.locator('.directory-history-entry')).toContainText(
    'NEW PAGE ONE',
  )
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-pages-loaded',
    '1',
  )
  releaseOld()
  await page.waitForTimeout(120)
  await expect(page.locator('.directory-history-entry')).toHaveCount(1)
  await expect(page.locator('.directory-history-entry')).toContainText(
    'NEW PAGE ONE',
  )
  await expect(page.locator('.directory-history-panel')).not.toContainText(
    'STALE OLD PAGE TWO',
  )
  await expect(page.locator('.directory-history-page-error')).toHaveCount(0)
  await page.locator('.directory-history-more').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(2)
  await expect(page.locator('.directory-history-entry').nth(0)).toContainText(
    'NEW PAGE ONE',
  )
  await expect(page.locator('.directory-history-entry').nth(1)).toContainText(
    'NEW PAGE TWO',
  )
  await expect(page.locator('.directory-history-complete')).toBeVisible()
  expect(tokenRequests).toEqual(['old-token', 'new-token'])
  expect(page.url()).toBe(oldUrl)
})

test('directory history pages drop late responses after close, directory switch, file open and Back/Forward', async ({
  page,
}) => {
  await installMocks(page, { directoryHistoryPagesCapability: true })
  let holdNext: 'first' | 'continuation' | null = null
  let releaseHold: () => void = () => {}
  let gate: Promise<void> = Promise.resolve()
  let markHeld: (() => void) | null = null
  const armHold = (kind: 'first' | 'continuation') => {
    holdNext = kind
    gate = new Promise<void>((resolve) => {
      releaseHold = resolve
    })
    return new Promise<void>((resolve) => {
      markHeld = resolve
    })
  }
  await page.route('**/api/v1/directory/history/pages**', async (route) => {
    const url = new URL(route.request().url())
    const token = url.searchParams.get('page_token')
    const path = url.searchParams.get('path') ?? 'src'
    const kind = token ? 'continuation' : 'first'
    if (holdNext === kind) {
      holdNext = null
      const held = gate
      const mark = markHeld
      markHeld = null
      mark?.()
      await held
    }
    if (token) {
      await route.fulfill({
        json: directoryHistoryPageResponse(
          SNAPSHOT,
          path,
          [
            directoryHistoryEntry(
              `late-${token}`,
              `LATE ${token}`,
            ),
          ],
          { has_next: false, complete: true, range_exhausted: true },
        ),
      })
      return
    }
    await route.fulfill({
      json: directoryHistoryPageResponse(
        SNAPSHOT,
        path,
        [directoryHistoryEntry(`init-${path}`, `INIT ${path}`)],
        {
          has_next: true,
          complete: false,
          range_exhausted: false,
          next_page_token: `tok-${path}`,
        },
      ),
    })
  })
  const pages = directoryHistoryPageRequests(page)

  // 1) Close while the first page is pending.
  let wait = armHold('first')
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await page.locator('.directory-history-open').click()
  await wait
  await expect(page.locator('.directory-history-loading')).toBeVisible()
  await page.locator('.directory-history-close').click()
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  await expect(page.locator('.directory-history-open')).toBeFocused()
  releaseHold()
  await page.waitForTimeout(120)
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  await expect(page.locator('.directory-history-entry')).toHaveCount(0)
  expect(new URL(page.url()).searchParams.get('dir')).toBe('src')

  // 2) Switch directories while a continuation is pending.
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(1)
  wait = armHold('continuation')
  await page.locator('.directory-history-more').click()
  await wait
  await page.locator('.dir-row', { hasText: 'nested' }).click()
  await expect(page.locator('.dir-row')).toHaveCount(1)
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  expect(new URL(page.url()).searchParams.get('dir')).toBe('src/nested')
  releaseHold()
  await page.waitForTimeout(120)
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  await expect(page.locator('.directory-history-entry')).toHaveCount(0)
  await expect(page.locator('.dir-row')).toHaveText(/deep\.c/)

  // 3) Open a file while a continuation is pending.
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(1)
  wait = armHold('continuation')
  await page.locator('.directory-history-more').click()
  await wait
  await page.locator('.dir-row', { hasText: 'systemcalls.c' }).click()
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  releaseHold()
  await page.waitForTimeout(120)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  await expect(page.locator('.directory-history-entry')).toHaveCount(0)
  expect(new URL(page.url()).searchParams.get('path')).toBe(
    'src/systemcalls.c',
  )

  // 4) Back/Forward while a continuation is pending cannot resurrect the panel.
  await page.goto('./?dir=')
  await expect(page.locator('.dir-row')).toHaveCount(2)
  await page.locator('.dir-row', { hasText: 'src' }).click()
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-entry')).toHaveCount(1)
  wait = armHold('continuation')
  await page.locator('.directory-history-more').click()
  await wait
  await page.goBack()
  await expect(page.locator('.dir-row')).toHaveCount(2)
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  releaseHold()
  await page.waitForTimeout(120)
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  await expect(page.locator('.directory-history-entry')).toHaveCount(0)
  expect(new URL(page.url()).searchParams.get('dir')).toBe('')
  await page.goForward()
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  await expect(page.locator('.directory-history-entry')).toHaveCount(0)
  expect(new URL(page.url()).searchParams.get('dir')).toBe('src')
  expect(pages.length).toBeGreaterThan(0)
})

test('directory history pages require both pages capability and the directory history entry', async ({
  page,
}) => {
  const pages = directoryHistoryPageRequests(page)
  const legacy = directoryHistoryRequests(page)
  await installMocks(page, {
    directoryHistoryPagesCapability: true,
    directoryHistoryCapability: false,
  })
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await expect(page.locator('.directory-history-open')).toHaveCount(0)
  await page.locator('#search').focus()
  await page.waitForTimeout(120)
  expect(pages).toHaveLength(0)
  expect(legacy).toHaveLength(0)
  await page.goto('./?dir=src/nested')
  await expect(page.locator('.dir-row')).toHaveCount(1)
  await expect(page.locator('.directory-history-open')).toHaveCount(0)
  expect(pages).toHaveLength(0)
  expect(legacy).toHaveLength(0)
})

test('directory history is explicit, sends only snapshot_id and path, preserves order and plain text', async ({
  page,
}) => {
  const entries = [
    directoryHistoryEntry(
      'commit-2',
      'Second <img src=x onerror="window.__directoryXss=1"> subject',
      ['commit-1'],
    ),
    directoryHistoryEntry('commit-1', 'Initial & <tag> subject'),
  ]
  const responses: URL[] = []
  await installMocks(page, {
    directoryHistory: (url) => {
      responses.push(url)
      return {
        json: directoryHistoryResponse(SNAPSHOT, 'src', entries, {
          recorded_commit: 'anchor-commit-1',
        }),
      }
    },
  })
  const requests = directoryHistoryRequests(page)
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await expect(page.locator('.directory-history-open')).toHaveCount(1)
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  await page.locator('#search').focus()
  await page.waitForTimeout(120)
  expect(requests).toHaveLength(0)
  expect(responses).toHaveLength(0)

  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-panel')).toBeVisible()
  await expect(page.locator('.directory-history-entry')).toHaveCount(2)
  expect(requests).toHaveLength(1)
  expect(responses).toHaveLength(1)
  const sent = requests[0]
  expect([...sent.searchParams.keys()].sort()).toEqual(['path', 'snapshot_id'])
  expect(sent.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(sent.searchParams.get('path')).toBe('src')
  for (const forbidden of [
    'limit',
    'cursor',
    'next_page_token',
    'repo',
    'root',
    'commit',
    'max_commits_scanned',
    'max_output_bytes',
  ]) {
    expect(sent.searchParams.get(forbidden)).toBeNull()
  }
  expect(sent.toString()).toContain('path=src')

  await expect(page.locator('.directory-history-recorded')).toContainText(
    'anchor-commit-1',
  )
  await expect(page.locator('.directory-history-recorded')).toContainText(SNAPSHOT)
  await expect(page.locator('.directory-history-path')).toHaveText('src')
  await expect(page.locator('.directory-history-commit')).toHaveText([
    'commit-2',
    'commit-1',
  ])
  await expect(page.locator('.directory-history-entry-subject')).toHaveText([
    entries[0].subject as string,
    entries[1].subject as string,
  ])
  await expect(page.locator('.directory-history-entry img')).toHaveCount(0)
  expect(
    await page.evaluate(
      () => (window as unknown as { __directoryXss?: unknown }).__directoryXss,
    ),
  ).toBeUndefined()
  await expect(page.locator('.directory-history-partial')).toHaveCount(0)
  await expect(page.locator('.directory-history-complete')).toContainText(
    'Complete within the returned bounds (2 entries)',
  )
  await expect(page.locator('.directory-history-panel .search-more')).toHaveCount(0)
  await expect(page.locator('.directory-history-panel .dir-more')).toHaveCount(0)
  const urlBeforeClose = page.url()
  await page.locator('.directory-history-close').click()
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  await expect(page.locator('.directory-history-open')).toBeFocused()
  await expect(page.locator('.dir-row')).toHaveCount(6)
  expect(page.url()).toBe(urlBeforeClose)
  expect(new URL(page.url()).searchParams.get('dir')).toBe('src')
})

test('directory history capability missing hides the entry and sends zero requests', async ({
  page,
}) => {
  await installMocks(page, { directoryHistoryCapability: false })
  const requests = directoryHistoryRequests(page)
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await expect(page.locator('.directory-history-open')).toHaveCount(0)
  await page.waitForTimeout(120)
  expect(requests).toHaveLength(0)
  await page.goto('./?dir=src/nested')
  await expect(page.locator('.dir-row')).toHaveCount(1)
  await expect(page.locator('.directory-history-open')).toHaveCount(0)
  expect(requests).toHaveLength(0)
})

test('directory history root directory and browse-only interactions send zero requests', async ({
  page,
}) => {
  const responses: URL[] = []
  await installMocks(page, {
    directoryHistory: (url) => {
      responses.push(url)
      return { json: directoryHistoryResponse(SNAPSHOT, 'src', []) }
    },
  })
  const requests = directoryHistoryRequests(page)
  await page.goto('./?dir=')
  await expect(page.locator('.dir-row')).toHaveCount(2)
  await expect(page.locator('.directory-history-open')).toHaveCount(0)
  await page.waitForTimeout(100)
  expect(requests).toHaveLength(0)

  await page.locator('.dir-row', { hasText: 'src' }).click()
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await expect(page.locator('.directory-history-open')).toBeVisible()
  await page.locator('#search').focus()
  await page.locator('.dir-row', { hasText: 'nested' }).click()
  await expect(page.locator('.dir-row')).toHaveCount(1)
  await expect(page.locator('.directory-history-open')).toBeVisible()
  await page.waitForTimeout(120)
  expect(requests).toHaveLength(0)
  expect(responses).toHaveLength(0)
})

test('directory history slash aliases match directory-tree identity without trimming spaces or rewriting the URL', async ({
  page,
}) => {
  const responses: URL[] = []
  await installMocks(page, {
    directoryHistory: (url) => {
      responses.push(url)
      const requestedPath = url.searchParams.get('path') ?? ''
      return {
        json: directoryHistoryResponse(SNAPSHOT, requestedPath, [
          directoryHistoryEntry(`commit-${requestedPath}`, `History for ${requestedPath}`),
        ]),
      }
    },
  })
  const normalizeTreePath = (raw: string) => raw.replace(/^\/+|\/+$/g, '')
  await page.route('**/api/v1/tree**', async (route) => {
    const url = new URL(route.request().url())
    const path = normalizeTreePath(url.searchParams.get('path') ?? '')
    const entries =
      path === ''
        ? [
            { path: 'src', dir: true, lang: null },
            { path: 'README.md', dir: false, lang: 'markdown' },
          ]
        : path === 'src'
          ? [
              { path: 'src/中文 空格%目录', dir: true, lang: null },
              { path: 'src/file.c', dir: false, lang: 'c' },
            ]
          : path === 'src/中文 空格%目录'
            ? [
                {
                  path: 'src/中文 空格%目录/a.txt',
                  dir: false,
                  lang: 'c',
                },
              ]
            : path === ' src' || path === ' src '
              ? [{ path: `${path}/file.c`, dir: false, lang: 'c' }]
              : []
    await route.fulfill({
      json: { snapshot_id: SNAPSHOT, entries, complete: true, next_cursor: null },
    })
  })
  const requests = directoryHistoryRequests(page)

  const expectAlias = async (rawDir: string, expectedPath: string) => {
    const encoded = encodeURIComponent(rawDir)
    await page.goto(`./?dir=${encoded}`)
    await expect(page.locator('.dir-row').first()).toBeVisible()
    await expect(page.locator('.directory-history-open')).toBeVisible()
    const before = page.url()
    expect(new URL(before).searchParams.get('dir')).toBe(rawDir)
    const countBefore = requests.length
    await page.locator('.directory-history-open').click()
    await expect(page.locator('.directory-history-entry-subject')).toHaveText(
      `History for ${expectedPath}`,
    )
    expect(requests).toHaveLength(countBefore + 1)
    const sent = requests.at(-1)!
    expect([...sent.searchParams.keys()].sort()).toEqual([
      'path',
      'snapshot_id',
    ])
    expect(sent.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(sent.searchParams.get('path')).toBe(expectedPath)
    await expect(page.locator('.directory-history-path')).toHaveText(expectedPath)
    expect(page.url()).toBe(before)
    await page.locator('.directory-history-close').click()
    expect(page.url()).toBe(before)
  }

  // "/" is a root alias: no entry, no history request, and root listing works.
  await page.goto('./?dir=%2F')
  await expect(page.locator('.dir-row')).toHaveCount(2)
  await expect(page.locator('.directory-history-open')).toHaveCount(0)
  await page.waitForTimeout(100)
  expect(requests).toHaveLength(0)
  expect(responses).toHaveLength(0)

  // Canonical path and slash-prefix/slash-suffix/multiple-slash aliases all
  // derive the same canonical directory identity while leaving the raw URL
  // (`dir` spelling) untouched.
  await expectAlias('src', 'src')
  await expectAlias('/src', 'src')
  await expectAlias('src/', 'src')
  await expectAlias('//src//', 'src')
  await expectAlias('//src/中文 空格%目录//', 'src/中文 空格%目录')
  await expectAlias('/src/中文 空格%目录', 'src/中文 空格%目录')

  // Spaces are path bytes, not slash aliases: never trim them into another
  // directory.
  await expectAlias(' src', ' src')
  await expectAlias('/ src /', ' src ')
})

test('directory history displays shallow, scan and output partial reasons separately and never calls an empty partial empty history', async ({
  page,
}) => {
  const entry = directoryHistoryEntry('commit-partial', 'Partial commit')
  let response = directoryHistoryResponse(SNAPSHOT, 'src/nested', [], {
    recorded_commit: 'anchor-partial',
    commits_scanned: 1,
    output_bytes: 0,
    complete: false,
    truncated: true,
    shallow: true,
    has_next: true,
    range_exhausted: false,
    incomplete_reasons: [
      'commit_scan_limit_reached',
      'output_byte_limit_reached',
      'shallow_repository',
    ],
  })
  await installMocks(page, {
    directoryHistory: (url) => {
      if ((url.searchParams.get('path') ?? '') === 'src/nested') {
        return { json: response }
      }
      return {
        json: directoryHistoryResponse(SNAPSHOT, 'src', []),
      }
    },
  })
  await page.goto('./?dir=src/nested')
  await expect(page.locator('.directory-history-open')).toBeVisible()
  await page.locator('.directory-history-open').click()

  const partial = page.locator('.directory-history-partial')
  await expect(partial).toBeVisible()
  await expect(partial).toHaveAttribute('data-complete', 'false')
  await expect(partial).toHaveAttribute(
    'data-incomplete-reasons',
    'commit_scan_limit_reached,output_byte_limit_reached,shallow_repository',
  )
  await expect(partial).toHaveAttribute('data-truncated', 'true')
  await expect(partial).toHaveAttribute('data-shallow', 'true')
  await expect(page.locator('.directory-history-partial-scan')).toContainText(
    'commit_scan_limit_reached',
  )
  await expect(page.locator('.directory-history-partial-output')).toContainText(
    'output_byte_limit_reached',
  )
  await expect(page.locator('.directory-history-partial-shallow')).toContainText(
    'shallow_repository',
  )
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-complete',
    'false',
  )
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-truncated',
    'true',
  )
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-shallow',
    'true',
  )
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-has-next',
    'true',
  )
  await expect(page.locator('.directory-history-body')).toHaveAttribute(
    'data-range-exhausted',
    'false',
  )
  await expect(page.locator('.directory-history-empty')).toHaveCount(0)
  await expect(page.locator('.directory-history-empty-partial')).toContainText(
    'not a complete empty history',
  )
  await expect(page.locator('.directory-history-complete')).toHaveCount(0)
  await expect(page.locator('.directory-history-has-next')).toContainText(
    'has_next=true',
  )
  await expect(
    page.locator('.directory-history-panel button', { hasText: /load more/i }),
  ).toHaveCount(0)
  await expect(page.locator('.directory-history-panel .search-more')).toHaveCount(0)

  // Scan-only with an entry.
  await page.locator('.directory-history-close').click()
  response = directoryHistoryResponse(SNAPSHOT, 'src/nested', [entry], {
    complete: false,
    truncated: true,
    has_next: false,
    range_exhausted: false,
    incomplete_reasons: ['commit_scan_limit_reached'],
  })
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-partial-scan')).toBeVisible()
  await expect(page.locator('.directory-history-partial-output')).toHaveCount(0)
  await expect(page.locator('.directory-history-partial-shallow')).toHaveCount(0)
  await expect(page.locator('.directory-history-entry')).toHaveCount(1)
  await expect(page.locator('.directory-history-empty-partial')).toHaveCount(0)

  // Output-only with no entries remains an explicit partial, not empty history.
  await page.locator('.directory-history-close').click()
  response = directoryHistoryResponse(SNAPSHOT, 'src/nested', [], {
    complete: false,
    truncated: true,
    has_next: true,
    range_exhausted: false,
    output_bytes: 0,
    incomplete_reasons: ['output_byte_limit_reached'],
  })
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-partial-output')).toBeVisible()
  await expect(page.locator('.directory-history-partial-scan')).toHaveCount(0)
  await expect(page.locator('.directory-history-partial-shallow')).toHaveCount(0)
  await expect(page.locator('.directory-history-empty')).toHaveCount(0)
  await expect(page.locator('.directory-history-empty-partial')).toBeVisible()

  // Shallow-only partial (truncated=false, range_exhausted=true) with no entries.
  await page.locator('.directory-history-close').click()
  response = directoryHistoryResponse(SNAPSHOT, 'src/nested', [], {
    complete: false,
    truncated: false,
    shallow: true,
    has_next: false,
    range_exhausted: true,
    incomplete_reasons: ['shallow_repository'],
  })
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-partial-shallow')).toBeVisible()
  await expect(page.locator('.directory-history-partial-scan')).toHaveCount(0)
  await expect(page.locator('.directory-history-partial-output')).toHaveCount(0)
  await expect(page.locator('.directory-history-partial')).toHaveAttribute(
    'data-truncated',
    'false',
  )
  await expect(page.locator('.directory-history-empty')).toHaveCount(0)
  await expect(page.locator('.directory-history-empty-partial')).toBeVisible()

  // Complete empty control at a different directory is the only state that
  // shows the real empty-history copy.
  await page.goto('./?dir=src')
  await expect(page.locator('.directory-history-open')).toBeVisible()
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-empty')).toContainText(
    'No directory history entries for this directory',
  )
  await expect(page.locator('.directory-history-partial')).toHaveCount(0)
})

test('directory history errors are explicit and never clear directory rows', async ({
  page,
}) => {
  let mode:
    | 'not_found'
    | 'missing'
    | 'mismatch'
    | 'snapshot_response'
    | 'wrong_pin' = 'not_found'
  await installMocks(page, {
    directoryHistory: (url) => {
      const requestedPath = url.searchParams.get('path') ?? ''
      if (mode === 'snapshot_response') {
        return {
          json: directoryHistoryResponse(OLD_SNAPSHOT, requestedPath, []),
        }
      }
      if (mode === 'not_found') {
        return {
          status: 404,
          json: {
            error: `directory ${requestedPath} does not exist in the recorded commit tree`,
            code: 'not_found',
          },
        }
      }
      if (mode === 'missing') {
        return {
          status: 409,
          json: {
            error: 'git object deadbeef is missing or unreadable: missing tree',
            code: 'history_object_missing',
          },
        }
      }
      if (mode === 'mismatch') {
        return {
          json: directoryHistoryResponse(SNAPSHOT, 'src/wrong-path', []),
        }
      }
      return {
        status: 409,
        json: {
          error: 'snapshot wrong-pin is not the loaded snapshot fixture-snapshot-1',
          code: 'snapshot_mismatch',
        },
      }
    },
  })
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await expect(page.locator('.directory-history-open')).toBeVisible()

  await page.locator('.directory-history-open').click()
  let error = page.locator('.directory-history-error')
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-error-code', 'not_found')
  await expect(error).toHaveAttribute('data-http-status', '404')
  await expect(error).toContainText('Directory unavailable (not_found)')
  await expect(error).toContainText('does not exist')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  expect(new URL(page.url()).searchParams.get('dir')).toBe('src')
  await page.locator('.directory-history-close').click()
  await expect(page.locator('.directory-history-open')).toBeFocused()

  mode = 'missing'
  await page.locator('.directory-history-open').click()
  error = page.locator('.directory-history-error')
  await expect(error).toHaveAttribute('data-error-code', 'history_object_missing')
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toContainText('History object missing')
  await expect(error).toContainText('missing tree')
  await expect(page.locator('.directory-history-entry')).toHaveCount(0)
  await expect(page.locator('.dir-row')).toHaveCount(6)

  await page.locator('.directory-history-close').click()
  mode = 'mismatch'
  await page.locator('.directory-history-open').click()
  error = page.locator('.directory-history-error')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toContainText('Snapshot mismatch (snapshot_mismatch)')
  await expect(error).toContainText('No fallback to the current snapshot')
  await expect(error).toContainText(SNAPSHOT)
  await expect(page.locator('.directory-history-entry')).toHaveCount(0)
  await expect(page.locator('.dir-row')).toHaveCount(6)

  await page.locator('.directory-history-close').click()
  mode = 'snapshot_response'
  await page.locator('.directory-history-open').click()
  error = page.locator('.directory-history-error')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toContainText('Snapshot mismatch (snapshot_mismatch)')
  await expect(error).toContainText('No fallback to the current snapshot')
  await expect(error).toContainText(SNAPSHOT)
  await expect(page.locator('.directory-history-entry')).toHaveCount(0)
  await expect(page.locator('.dir-row')).toHaveCount(6)

  await page.locator('.directory-history-close').click()
  mode = 'wrong_pin'
  await page.locator('.directory-history-open').click()
  error = page.locator('.directory-history-error')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toContainText('snapshot wrong-pin is not the loaded snapshot')
  await expect(error).toContainText('No fallback to the current snapshot')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await expect(page.locator('.directory-history-open')).toBeVisible()
  expect(new URL(page.url()).searchParams.get('dir')).toBe('src')
})

test('directory history delayed responses do not overwrite close, directory switch, file open or Back/Forward or steal focus', async ({
  page,
}) => {
  await installMocks(page)
  let armHold = false
  let releaseHold: () => void = () => {}
  let markStarted: () => void = () => {}
  let gate: Promise<void> = Promise.resolve()
  let started: Promise<void> = Promise.resolve()
  const armResponseHold = () => {
    armHold = true
    gate = new Promise<void>((resolve) => {
      releaseHold = resolve
    })
    started = new Promise<void>((resolve) => {
      markStarted = resolve
    })
    return started
  }
  await page.route('**/api/v1/directory/history**', async (route) => {
    const url = new URL(route.request().url())
    const path = url.searchParams.get('path') ?? ''
    const snapshot = url.searchParams.get('snapshot_id') ?? SNAPSHOT
    if (armHold) {
      armHold = false
      const held = gate
      markStarted()
      await held
    }
    await route.fulfill({
      json: directoryHistoryResponse(snapshot, path, [
        directoryHistoryEntry('commit-late', `Late history for ${path}`),
      ]),
    })
  })

  // 1) Closing while the request is pending ignores the late response and
  // returns focus to the entry.
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  const closeStarted = armResponseHold()
  await page.locator('.directory-history-open').click()
  await closeStarted
  await expect(page.locator('.directory-history-loading')).toBeVisible()
  await page.locator('.directory-history-close').click()
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  await expect(page.locator('.directory-history-open')).toBeFocused()
  releaseHold()
  await page.waitForTimeout(120)
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  await expect(page.locator('.directory-history-entry')).toHaveCount(0)
  await expect(page.locator('.directory-history-open')).toBeFocused()
  expect(new URL(page.url()).searchParams.get('dir')).toBe('src')
  await expect(page.locator('.dir-row')).toHaveCount(6)

  // 2) Switching directories while pending drops the old response, keeps the
  // new directory/URL and does not steal focus.
  const switchStarted = armResponseHold()
  await page.locator('.directory-history-open').click()
  await switchStarted
  await page.locator('.dir-row', { hasText: 'nested' }).click()
  await expect(page.locator('.dir-row')).toHaveCount(1)
  await expect(page.locator('.directory-history-open')).toBeVisible()
  expect(new URL(page.url()).searchParams.get('dir')).toBe('src/nested')
  await page.locator('#search').focus()
  releaseHold()
  await page.waitForTimeout(120)
  expect(new URL(page.url()).searchParams.get('dir')).toBe('src/nested')
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  await expect(page.locator('.directory-history-entry')).toHaveCount(0)
  await expect(page.locator('.dir-row')).toHaveText(/deep\.c/)
  await expect(page.locator('#search')).toBeFocused()

  // 3) Opening a file while pending drops the old response; file view/URL
  // remain and focus is not stolen.
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  const fileStarted = armResponseHold()
  await page.locator('.directory-history-open').click()
  await fileStarted
  await page.locator('.dir-row', { hasText: 'systemcalls.c' }).click()
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('#editor')).toBeVisible()
  await page.locator('#search').focus()
  releaseHold()
  await page.waitForTimeout(120)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#results')).toBeHidden()
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  await expect(page.locator('#search')).toBeFocused()
  expect(new URL(page.url()).searchParams.get('path')).toBe('src/systemcalls.c')

  // 4) Back/Forward to the directory while pending cannot let the old panel
  // overwrite the current view, URL, or focus.
  await page.goto('./?dir=')
  await expect(page.locator('.dir-row')).toHaveCount(2)
  await page.locator('.dir-row', { hasText: 'src' }).click()
  await expect(page.locator('.dir-row')).toHaveCount(6)
  const backStarted = armResponseHold()
  await page.locator('.directory-history-open').click()
  await backStarted
  await page.goBack()
  await expect(page.locator('.dir-row')).toHaveCount(2)
  await expect(page.locator('.directory-history-open')).toHaveCount(0)
  await page.goForward()
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await expect(page.locator('.directory-history-open')).toBeVisible()
  await page.locator('#search').focus()
  releaseHold()
  await page.waitForTimeout(120)
  expect(new URL(page.url()).searchParams.get('dir')).toBe('src')
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  await expect(page.locator('.directory-history-entry')).toHaveCount(0)
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await expect(page.locator('#search')).toBeFocused()
})

test('filename prefix mode also invalidates older exact, file and full responses still in flight', async ({
  page,
}) => {
  await installMocks(page, {
    fileBasenameCapability: true,
    fileBasenamePrefixCapability: true,
    fileBasenamePrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      return {
        json: basenamePrefixResponse(snapshot, prefix, [
          `fresh/${prefix}.c`,
        ]),
      }
    },
  })
  type Hold = { gate: Promise<void>; mark: () => void }
  let nextHold: Hold | null = null
  const armHold = () => {
    let release!: () => void
    let mark!: () => void
    const gate = new Promise<void>((resolve) => {
      release = resolve
    })
    const started = new Promise<void>((resolve) => {
      mark = resolve
    })
    nextHold = { gate, mark }
    return { started, release: () => release() }
  }
  const runOld = async (
    route: Route,
    json: Record<string, unknown>,
  ) => {
    const hold = nextHold
    nextHold = null
    if (hold) {
      hold.mark()
      await hold.gate
    }
    await route.fulfill({ json })
  }
  await page.route(/\/api\/v1\/files\/basename\?/, async (route) => {
    const url = new URL(route.request().url())
    const basename = url.searchParams.get('basename') ?? ''
    const snapshot = url.searchParams.get('snapshot_id') ?? SNAPSHOT
    await runOld(
      route,
      basenameResponse(snapshot, basename, [`stale/${basename}.c`]),
    )
  })
  await page.route(/\/api\/v1\/files\?/, async (route) => {
    const url = new URL(route.request().url())
    const snapshot = url.searchParams.get('snapshot_id') ?? SNAPSHOT
    await runOld(route, {
      snapshot_id: snapshot,
      files: [{ path: 'stale/file.c', lang: 'c', size: 1, mtime: 1 }],
      next_offset: null,
      complete: true,
    })
  })
  await page.route(/\/api\/v1\/search\?/, async (route) => {
    const url = new URL(route.request().url())
    const snapshot = url.searchParams.get('snapshot_id') ?? SNAPSHOT
    await runOld(route, {
      snapshot_id: snapshot,
      hits: [],
      next_offset: null,
      complete: true,
      truncated: false,
      candidate_files: 0,
      scanned_files: 0,
      full_scan: false,
    })
  })
  await openApp(page)

  // 1) Delayed Exact filename response cannot overwrite switching to prefix.
  await page.locator('#search').fill('')
  await page.selectOption('#search-mode', 'basename')
  let hold = armHold()
  await page.locator('#search').fill('slow-exact')
  await page.locator('#search').press('Enter')
  await hold.started
  await page.selectOption('#search-mode', 'basename-prefix')
  await page.locator('#search').fill('fresh-exact')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    'fresh/fresh-exact.c',
  )
  hold.release()
  await page.waitForTimeout(100)
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    'fresh/fresh-exact.c',
  )
  await expect(page.locator('.basename-hit')).toHaveCount(0)
  await expect(page.locator('.meta')).toContainText('Filename prefix · 1 files')
  expect(new URL(page.url()).searchParams.get('mode')).toBe('basename-prefix')
  expect(new URL(page.url()).searchParams.get('q')).toBe('fresh-exact')

  // 2) Delayed File path response cannot overwrite prefix.
  await page.locator('#search').fill('')
  await page.selectOption('#search-mode', 'file')
  hold = armHold()
  await page.locator('#search').fill('slow-file')
  await page.locator('#search').press('Enter')
  await hold.started
  await page.selectOption('#search-mode', 'basename-prefix')
  await page.locator('#search').fill('fresh-file')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    'fresh/fresh-file.c',
  )
  hold.release()
  await page.waitForTimeout(100)
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    'fresh/fresh-file.c',
  )
  await expect(page.locator('.meta')).toContainText('Filename prefix · 1 files')
  expect(new URL(page.url()).searchParams.get('mode')).toBe('basename-prefix')
  expect(new URL(page.url()).searchParams.get('q')).toBe('fresh-file')

  // 3) Delayed Full-text response cannot overwrite prefix.
  await page.locator('#search').fill('')
  await page.selectOption('#search-mode', 'full')
  hold = armHold()
  await page.locator('#search').fill('slow-full')
  await page.locator('#search').press('Enter')
  await hold.started
  await page.selectOption('#search-mode', 'basename-prefix')
  await page.locator('#search').fill('fresh-full')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    'fresh/fresh-full.c',
  )
  hold.release()
  await page.waitForTimeout(100)
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    'fresh/fresh-full.c',
  )
  await expect(page.locator('.meta')).toContainText('Filename prefix · 1 files')
  expect(new URL(page.url()).searchParams.get('mode')).toBe('basename-prefix')
  expect(new URL(page.url()).searchParams.get('q')).toBe('fresh-full')
})

test('filename prefix suggestions debounce, encode literal prefix with limit=8, keep server order and have no side effects', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  await installMocks(page, {
    fileBasenamePrefixCapability: true,
    fileBasenamePrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const limit = Number(url.searchParams.get('limit') ?? '20')
      if (prefix === 'dup') {
        return {
          json: {
            snapshot_id: snapshot,
            prefix,
            limit,
            files: ['z/dup.c', 'a/dup.c', 'b/dup.c'].map((path, index) => ({
              path,
              lang: 'c',
              size: 100 + index,
              mtime: 1,
              file_id: 424242 + index,
              work: { token: 'HIDDEN_WORK' },
            })),
            truncated: false,
            work: { candidate_entries_accessed: 9, token: 'HIDDEN_WORK' },
          },
        }
      }
      if (prefix === '  A b%_* 中文  ') {
        return {
          json: basenamePrefixResponse(
            snapshot,
            prefix,
            ['zh/中文 空格%字面.c', 'lit/100%_literal.c'],
            false,
            limit,
          ),
        }
      }
      return { json: basenamePrefixResponse(snapshot, prefix, [], false, limit) }
    },
  })
  const req = recordBasenamePrefixRequests(page)
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'basename-prefix')
  const input = page.locator('#search')
  await input.focus()
  const beforeUrl = page.url()
  const historyLength = await page.evaluate(() => history.length)

  // Rapid typing within one debounce pause sends at most one request, and
  // each input pause sends exactly one request once the debounce elapses.
  await input.fill('d')
  await input.fill('du')
  await input.fill('dup')
  await page.clock.runFor(249)
  expect(req.suggestions).toHaveLength(0)
  await page.clock.runFor(1)
  await expect.poll(() => req.suggestions.length).toBe(1)
  await page.clock.runFor(900)
  expect(req.suggestions).toHaveLength(1)
  const first = req.suggestions[0]
  expect([...first.searchParams.keys()].sort()).toEqual([
    'limit',
    'prefix',
    'snapshot_id',
  ])
  expect(first.searchParams.get('limit')).toBe('8')
  expect(first.searchParams.get('prefix')).toBe('dup')
  expect(first.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(first.searchParams.has('basename')).toBe(false)
  expect(first.searchParams.has('path')).toBe(false)
  expect(first.searchParams.has('offset')).toBe(false)
  expect(first.searchParams.has('cursor')).toBe(false)
  await expect(page.locator('.basename-prefix-suggestion .tx')).toHaveText([
    'z/dup.c',
    'a/dup.c',
    'b/dup.c',
  ])
  await expect(page.locator('#basename-prefix-suggestions')).toBeVisible()
  await expect(page.locator('#search')).toHaveAttribute('aria-expanded', 'true')
  const suggestionText = await page
    .locator('#basename-prefix-suggestions')
    .innerText()
  expect(suggestionText).not.toContain('HIDDEN_WORK')
  expect(suggestionText).not.toContain('424242')

  // Literal prefix bytes (leading/trailing spaces, case, `%`, `_`, `*`, CJK)
  // are sent once via encodeURIComponent without trim/case/normalization.
  const padded = '  A b%_* 中文  '
  await input.fill(padded)
  await page.clock.runFor(249)
  expect(req.suggestions).toHaveLength(1)
  await page.clock.runFor(1)
  await expect.poll(() => req.suggestions.length).toBe(2)
  const second = req.suggestions[1]
  expect([...second.searchParams.keys()].sort()).toEqual([
    'limit',
    'prefix',
    'snapshot_id',
  ])
  expect(second.searchParams.get('limit')).toBe('8')
  expect(second.searchParams.get('prefix')).toBe(padded)
  expect(second.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(second.toString()).toContain(`prefix=${encodeURIComponent(padded)}`)
  expect((second.toString().match(/prefix=/g) ?? []).length).toBe(1)
  await expect(page.locator('.basename-prefix-suggestion .tx')).toHaveText([
    'zh/中文 空格%字面.c',
    'lit/100%_literal.c',
  ])

  // Suggestions are passive: no URL, history, committed results or stats side
  // effects, and Esc closes the list without submitting.
  expect(page.url()).toBe(beforeUrl)
  expect(await page.evaluate(() => history.length)).toBe(historyLength)
  await expect(page.locator('#welcome')).toBeVisible()
  await expect(page.locator('#results')).toBeHidden()
  await expect(page.locator('#filebar')).toBeHidden()
  expect(req.explicit).toHaveLength(0)
  await input.press('Escape')
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
  await expect(page.locator('#search')).toHaveValue(padded)
  await expect(page.locator('#search')).toBeFocused()
  expect(page.url()).toBe(beforeUrl)
  expect(req.explicit).toHaveLength(0)
})

test('filename prefix suggestions require capability and a valid pinned snapshot', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  await installMocks(page, {
    fileBasenamePrefixCapability: false,
  })
  const req = recordBasenamePrefixRequests(page)
  await page.goto(
    `./?q=dup&mode=basename-prefix&snapshot_id=${SNAPSHOT}`,
  )
  await expect(page.locator('.basename-prefix-unavailable')).toBeVisible()
  await expect(page.locator('#search')).toHaveValue('dup')
  await pauseSuggestionClock(page)
  await page.locator('#search').focus()
  await page.locator('#search').fill('more')
  await page.clock.runFor(1000)
  expect(req.all).toHaveLength(0)
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
})

test('filename prefix suggestions reject invalid prefixes and unavailable pins without requests', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  await installMocks(page, {
    fileBasenamePrefixCapability: true,
    fileBasenamePrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const limit = Number(url.searchParams.get('limit') ?? '20')
      return { json: basenamePrefixResponse(snapshot, prefix, [], false, limit) }
    },
  })
  const req = recordBasenamePrefixRequests(page)
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'basename-prefix')
  const input = page.locator('#search')
  await input.focus()
  for (const value of [
    '',
    'a/b',
    'a\\b',
    'a\0b',
    'x'.repeat(4097),
    '中'.repeat(1366),
  ]) {
    await input.evaluate((el, raw) => {
      const field = el as HTMLInputElement
      field.focus()
      field.value = raw
      field.dispatchEvent(
        new InputEvent('input', {
          bubbles: true,
          inputType: 'insertText',
          data: raw,
          isComposing: false,
        }),
      )
    }, value)
    await page.clock.runFor(1000)
    expect(req.suggestions, JSON.stringify(value.slice(0, 12))).toHaveLength(0)
    await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
  }

  // The exact 4096 UTF-8 byte boundary is valid and sends one suggestion
  // request with limit=8.
  const boundary = 'x'.repeat(4096)
  await input.evaluate((el, raw) => {
    const field = el as HTMLInputElement
    field.focus()
    field.value = raw
    field.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        inputType: 'insertText',
        data: raw,
        isComposing: false,
      }),
    )
  }, boundary)
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(1)
  expect(req.suggestions[0].searchParams.get('prefix')).toBe(boundary)
  expect(req.suggestions[0].searchParams.get('limit')).toBe('8')

  // With a pinned snapshot unavailable at bootstrap there is no valid pin;
  // typing a valid prefix must not fall back to CURRENT or request anything.
  const beforeUnavailable = req.suggestions.length
  await page.goto(`./?q=dup&mode=basename-prefix&snapshot_id=${OLD_SNAPSHOT}`)
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('#search')).toHaveValue('')
  await page.locator('#search').focus()
  await page.locator('#search').fill('fresh')
  await page.clock.runFor(1000)
  expect(req.suggestions).toHaveLength(beforeUnavailable)
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(OLD_SNAPSHOT)
})

test('filename prefix suggestions IME composition cancels pending and in-flight requests and ignores composition keys', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  let releaseSlow!: () => void
  const slowGate = new Promise<void>((resolve) => {
    releaseSlow = resolve
  })
  let markSlowStarted!: () => void
  const slowStarted = new Promise<void>((resolve) => {
    markSlowStarted = resolve
  })
  await installMocks(page, {
    fileBasenamePrefixCapability: true,
    fileBasenamePrefixGate: (url) => {
      if (
        url.searchParams.get('limit') === '8' &&
        url.searchParams.get('prefix') === 'slow'
      ) {
        markSlowStarted()
        return slowGate
      }
      return Promise.resolve()
    },
    fileBasenamePrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const limit = Number(url.searchParams.get('limit') ?? '20')
      return {
        json: basenamePrefixResponse(
          snapshot,
          prefix,
          [`p/${prefix}.c`],
          false,
          limit,
        ),
      }
    },
  })
  const req = recordBasenamePrefixRequests(page)
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'basename-prefix')
  const input = page.locator('#search')
  await input.focus()

  // A pending debounce is canceled by compositionstart and never fires.
  await input.fill('pend')
  await page.clock.runFor(100)
  await input.dispatchEvent('compositionstart')
  await page.clock.runFor(1000)
  expect(req.suggestions).toHaveLength(0)
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()

  // Input events during composition (isComposing or composition state) never
  // schedule suggestion requests.
  await input.evaluate((el) => {
    const field = el as HTMLInputElement
    field.value = '中'
    field.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        isComposing: true,
        inputType: 'insertCompositionText',
        data: '中',
      }),
    )
  })
  await page.clock.runFor(1000)
  expect(req.suggestions).toHaveLength(0)
  expect(req.explicit).toHaveLength(0)

  // IME candidate Enter/Arrow keys (isComposing or keyCode 229) never submit
  // or select anything.
  const urlBefore = page.url()
  for (const init of [
    { key: 'Enter', code: 'Enter', keyCode: 229, isComposing: true },
    { key: 'ArrowDown', code: 'ArrowDown', keyCode: 229, isComposing: true },
    { key: 'Enter', code: 'Enter', keyCode: 229, isComposing: false },
  ]) {
    await input.evaluate((el, eventInit) => {
      const event = new KeyboardEvent('keydown', {
        key: eventInit.key,
        code: eventInit.code,
        bubbles: true,
        cancelable: true,
        isComposing: eventInit.isComposing,
      })
      Object.defineProperty(event, 'keyCode', { value: eventInit.keyCode })
      Object.defineProperty(event, 'which', { value: eventInit.keyCode })
      el.dispatchEvent(event)
    }, init)
  }
  await page.clock.runFor(500)
  expect(page.url()).toBe(urlBefore)
  expect(req.all).toHaveLength(0)
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()

  // compositionend + the browser input event coalesce into exactly one
  // request with the literal confirmed text and current fixed pin.
  await input.evaluate((el) => {
    const field = el as HTMLInputElement
    field.value = '中'
    field.dispatchEvent(
      new CompositionEvent('compositionend', { bubbles: true, data: '中' }),
    )
    field.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        isComposing: false,
        inputType: 'insertCompositionText',
        data: '中',
      }),
    )
  })
  await page.clock.runFor(249)
  expect(req.suggestions).toHaveLength(0)
  await page.clock.runFor(1)
  await expect.poll(() => req.suggestions.length).toBe(1)
  expect(req.suggestions[0].searchParams.get('prefix')).toBe('中')
  expect(req.suggestions[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(req.suggestions[0].searchParams.get('limit')).toBe('8')
  await expect(page.locator('.basename-prefix-suggestion .tx')).toHaveText(
    'p/中.c',
  )
  await page.clock.runFor(500)
  expect(req.suggestions).toHaveLength(1)

  // Starting composition also invalidates an in-flight suggestion response.
  await input.fill('slow')
  await page.clock.runFor(250)
  await slowStarted
  await input.dispatchEvent('compositionstart')
  releaseSlow()
  await page.waitForTimeout(100)
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
  await expect(page.locator('.basename-prefix-suggestion')).toHaveCount(0)
  expect(req.suggestions).toHaveLength(2)

  await input.evaluate((el) => {
    const field = el as HTMLInputElement
    field.value = 'done'
    field.dispatchEvent(
      new CompositionEvent('compositionend', { bubbles: true, data: 'done' }),
    )
    field.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        isComposing: false,
        inputType: 'insertCompositionText',
        data: 'done',
      }),
    )
  })
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(3)
  expect(req.suggestions[2].searchParams.get('prefix')).toBe('done')
  await expect(page.locator('.basename-prefix-suggestion .tx')).toHaveText(
    'p/done.c',
  )
})

test('filename prefix suggestions keyboard selection, click, plain Enter and Tab semantics', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  await installMocks(page, {
    fileBasenamePrefixCapability: true,
    fileBasenamePrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const limit = Number(url.searchParams.get('limit') ?? '20')
      if (limit === 8) {
        return {
          json: basenamePrefixResponse(
            snapshot,
            prefix,
            ['z/dup.c', 'a/dup.c', 'b/dup.c'],
            false,
            8,
          ),
        }
      }
      return {
        json: basenamePrefixResponse(
          snapshot,
          prefix,
          ['explicit/dup.c'],
          false,
          20,
        ),
      }
    },
  })
  const req = recordBasenamePrefixRequests(page)
  const fileRequests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/file') {
      fileRequests.push(url)
    }
  })
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'basename-prefix')
  const input = page.locator('#search')
  await input.focus()
  await input.fill('dup')
  await page.clock.runFor(250)
  await expect(page.locator('.basename-prefix-suggestion')).toHaveCount(3)
  const beforeUrl = page.url()

  // Arrow keys move active selection without submitting or changing URL.
  await input.press('ArrowDown')
  await expect(page.locator('.basename-prefix-suggestion').nth(0)).toHaveClass(
    /active/,
  )
  await expect(
    page.locator('.basename-prefix-suggestion').nth(0),
  ).toHaveAttribute('aria-selected', 'true')
  await input.press('ArrowDown')
  await expect(page.locator('.basename-prefix-suggestion').nth(1)).toHaveClass(
    /active/,
  )
  await input.press('ArrowUp')
  await expect(page.locator('.basename-prefix-suggestion').nth(0)).toHaveClass(
    /active/,
  )
  expect(page.url()).toBe(beforeUrl)
  expect(req.explicit).toHaveLength(0)
  expect(fileRequests).toHaveLength(0)

  // Enter on the actively selected suggestion opens that file with the
  // suggestion response's fixed pin.
  await input.press('Enter')
  await expect(page.locator('#filebar')).toContainText('z/dup.c')
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
  expect(fileRequests).toHaveLength(1)
  expect(fileRequests[0].searchParams.get('path')).toBe('z/dup.c')
  expect(fileRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page.url()).searchParams.get('path')).toBe('z/dup.c')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(req.explicit).toHaveLength(0)

  // Plain Enter with no active suggestion still performs #91 explicit submit.
  await input.focus()
  await input.fill('')
  await input.fill('dup')
  await page.clock.runFor(250)
  await expect(page.locator('.basename-prefix-suggestion')).toHaveCount(3)
  await input.press('Enter')
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    'explicit/dup.c',
  )
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
  expect(req.explicit).toHaveLength(1)
  expect([...req.explicit[0].searchParams.keys()].sort()).toEqual([
    'prefix',
    'snapshot_id',
  ])
  expect(req.explicit[0].searchParams.has('limit')).toBe(false)
  expect(new URL(page.url()).searchParams.get('q')).toBe('dup')
  expect(new URL(page.url()).searchParams.get('mode')).toBe('basename-prefix')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // Tab is not intercepted: it does not select a suggestion, does not submit
  // and moves focus with the default browser behavior.
  await input.focus()
  await input.fill('')
  await input.fill('dup')
  await page.clock.runFor(250)
  await expect(page.locator('.basename-prefix-suggestion')).toHaveCount(3)
  const explicitBeforeTab = req.explicit.length
  const fileBeforeTab = fileRequests.length
  const urlBeforeTab = page.url()
  await input.press('Tab')
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
  expect(await page.evaluate(() => document.activeElement?.id)).not.toBe('search')
  expect(page.url()).toBe(urlBeforeTab)
  expect(req.explicit).toHaveLength(explicitBeforeTab)
  expect(fileRequests).toHaveLength(fileBeforeTab)

  // Clicking a suggestion opens that row with the response pin and does not
  // trigger explicit search.
  await input.focus()
  await input.fill('')
  await input.fill('dup')
  await page.clock.runFor(250)
  await expect(page.locator('.basename-prefix-suggestion')).toHaveCount(3)
  const urlBeforeClick = page.url()
  await page.locator('.basename-prefix-suggestion').nth(2).click()
  await expect(page.locator('#filebar')).toContainText('b/dup.c')
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
  expect(fileRequests.at(-1)!.searchParams.get('path')).toBe('b/dup.c')
  expect(fileRequests.at(-1)!.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page.url()).searchParams.get('path')).toBe('b/dup.c')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(req.explicit).toHaveLength(1)
  expect(urlBeforeClick).not.toBe(page.url())
})

test('filename prefix suggestions empty, 409, wrong response pin and 500 have no side effects or fallback', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  const fallbackRequests: string[] = []
  page.on('request', (request) => {
    const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
    if (
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files/basename'
    ) {
      fallbackRequests.push(pathname)
    }
  })
  await installMocks(page, {
    fileBasenamePrefixCapability: true,
    fileBasenamePrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const limit = Number(url.searchParams.get('limit') ?? '20')
      if (limit === 8) {
        if (prefix === 'empty') {
          return {
            json: basenamePrefixResponse(snapshot, prefix, [], false, 8),
          }
        }
        if (prefix === 'conflict') {
          return {
            status: 409,
            json: {
              error: 'snapshot changed',
              code: 'snapshot_mismatch',
            },
          }
        }
        if (prefix === 'wrongpin') {
          return {
            json: basenamePrefixResponse(
              'other-snapshot',
              prefix,
              ['bad/wrongpin.c'],
              false,
              8,
            ),
          }
        }
        if (prefix === 'fail') {
          return {
            status: 500,
            json: { error: 'internal failure', code: 'internal' },
          }
        }
        return {
          json: basenamePrefixResponse(
            snapshot,
            prefix,
            [`p/${prefix}.c`],
            false,
            8,
          ),
        }
      }
      return {
        json: basenamePrefixResponse(
          snapshot,
          prefix,
          [`result/${prefix}.c`],
          false,
          20,
        ),
      }
    },
  })
  const req = recordBasenamePrefixRequests(page)
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'basename-prefix')
  const input = page.locator('#search')
  await input.focus()
  await input.fill('seed')
  await page.clock.runFor(250)
  await expect(page.locator('.basename-prefix-suggestion .tx')).toHaveText(
    'p/seed.c',
  )
  await input.press('Enter')
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    'result/seed.c',
  )
  const committedUrl = page.url()
  const historyLength = await page.evaluate(() => history.length)
  const statsText = await page.locator('#stats').innerText()
  expect(req.explicit).toHaveLength(1)

  const assertCommittedUnchanged = async () => {
    await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
      'result/seed.c',
    )
    expect(page.url()).toBe(committedUrl)
    expect(await page.evaluate(() => history.length)).toBe(historyLength)
    expect(await page.locator('#stats').innerText()).toBe(statsText)
    expect(fallbackRequests).toEqual([])
  }

  await input.fill('empty')
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(2)
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
  await expect(page.locator('.basename-prefix-suggestion')).toHaveCount(0)
  await expect(page.locator('.basename-prefix-suggestion-error')).toHaveCount(0)
  await assertCommittedUnchanged()

  await input.fill('conflict')
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(3)
  const suggestionError = page.locator('.basename-prefix-suggestion-error')
  await expect(suggestionError).toBeVisible()
  await expect(suggestionError).toHaveAttribute('data-http-status', '409')
  await expect(suggestionError).toHaveAttribute(
    'data-error-code',
    'snapshot_mismatch',
  )
  await expect(suggestionError).toContainText('no snapshot fallback')
  await expect(page.locator('.basename-prefix-suggestion')).toHaveCount(0)
  await page.clock.runFor(1000)
  expect(req.suggestions).toHaveLength(3)
  await assertCommittedUnchanged()

  await input.fill('wrongpin')
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(4)
  await expect(suggestionError).toBeVisible()
  await expect(suggestionError).toHaveAttribute('data-http-status', '409')
  await expect(suggestionError).toHaveAttribute(
    'data-error-code',
    'snapshot_mismatch',
  )
  await page.clock.runFor(1000)
  expect(req.suggestions).toHaveLength(4)
  await assertCommittedUnchanged()

  await input.fill('fail')
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(5)
  await expect(suggestionError).toBeVisible()
  await expect(suggestionError).toHaveAttribute('data-http-status', '500')
  await expect(suggestionError).toHaveAttribute('data-error-code', 'internal')
  await page.clock.runFor(1000)
  expect(req.suggestions).toHaveLength(5)
  await assertCommittedUnchanged()

  await input.fill('ok')
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(6)
  await expect(page.locator('.basename-prefix-suggestion .tx')).toHaveText(
    'p/ok.c',
  )
  await expect(suggestionError).toHaveCount(0)
  await assertCommittedUnchanged()
})

test('filename prefix suggestions drop delayed responses and retract on input, mode and file changes', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  let releaseSlow!: () => void
  const slowGate = new Promise<void>((resolve) => {
    releaseSlow = resolve
  })
  let markSlowStarted!: () => void
  const slowStarted = new Promise<void>((resolve) => {
    markSlowStarted = resolve
  })
  await installMocks(page, {
    fileBasenamePrefixCapability: true,
    fileBasenamePrefixGate: (url) => {
      if (
        url.searchParams.get('limit') === '8' &&
        url.searchParams.get('prefix') === 'slow'
      ) {
        markSlowStarted()
        return slowGate
      }
      return Promise.resolve()
    },
    fileBasenamePrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const limit = Number(url.searchParams.get('limit') ?? '20')
      return {
        json: basenamePrefixResponse(
          snapshot,
          prefix,
          [`p/${prefix}.c`],
          false,
          limit,
        ),
      }
    },
  })
  const req = recordBasenamePrefixRequests(page)
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'basename-prefix')
  const input = page.locator('#search')
  await input.focus()
  await input.fill('slow')
  await page.clock.runFor(250)
  await slowStarted
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()

  // New input retracts old suggestions and invalidates the delayed response.
  await input.fill('fast')
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
  await page.clock.runFor(250)
  await expect(page.locator('.basename-prefix-suggestion .tx')).toHaveText(
    'p/fast.c',
  )
  releaseSlow()
  await page.waitForTimeout(100)
  await expect(page.locator('.basename-prefix-suggestions')).toBeVisible()
  await expect(page.locator('.basename-prefix-suggestion .tx')).toHaveText(
    'p/fast.c',
  )
  expect(req.suggestions).toHaveLength(2)

  // Changing input immediately hides visible suggestions before the next
  // debounced request is sent.
  await input.fill('next')
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
  await page.clock.runFor(250)
  await expect(page.locator('.basename-prefix-suggestion .tx')).toHaveText(
    'p/next.c',
  )

  // Switching mode retracts suggestions.
  await page.selectOption('#search-mode', 'full')
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
  await expect(page.locator('.basename-prefix-suggestion')).toHaveCount(0)

  // Navigation/file change retracts suggestions as well.
  await input.fill('')
  await page.selectOption('#search-mode', 'basename-prefix')
  await input.focus()
  await input.fill('tree')
  await page.clock.runFor(250)
  await expect(page.locator('.basename-prefix-suggestion .tx')).toHaveText(
    'p/tree.c',
  )
  await page.locator('.tree-file', { hasText: 'README.md' }).click()
  await expect(page.locator('#filebar')).toContainText('README.md')
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
  await expect(page.locator('.basename-prefix-suggestion')).toHaveCount(0)
})

test('filename prefix suggestions do not invalidate an in-flight explicit search or change committed view', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  let releaseExplicit!: () => void
  const explicitGate = new Promise<void>((resolve) => {
    releaseExplicit = resolve
  })
  let markExplicitStarted!: () => void
  const explicitStarted = new Promise<void>((resolve) => {
    markExplicitStarted = resolve
  })
  await installMocks(page, {
    fileBasenamePrefixCapability: true,
    fileBasenamePrefixGate: (url) => {
      if (
        url.searchParams.get('limit') === null &&
        url.searchParams.get('prefix') === 'slowsearch'
      ) {
        markExplicitStarted()
        return explicitGate
      }
      return Promise.resolve()
    },
    fileBasenamePrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const limit = Number(url.searchParams.get('limit') ?? '20')
      if (limit === 8) {
        return {
          json: basenamePrefixResponse(
            snapshot,
            prefix,
            [`sugg/${prefix}.c`],
            false,
            8,
          ),
        }
      }
      return {
        json: basenamePrefixResponse(
          snapshot,
          prefix,
          [`explicit/${prefix}.c`],
          false,
          20,
        ),
      }
    },
  })
  const req = recordBasenamePrefixRequests(page)
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'basename-prefix')
  const input = page.locator('#search')
  await input.focus()
  await input.fill('slowsearch')
  await input.press('Enter')
  await explicitStarted
  const committedUrl = page.url()
  const historyLength = await page.evaluate(() => history.length)
  expect(req.explicit).toHaveLength(1)

  // Suggestions run while the explicit search is still in flight; they must
  // not bump viewEpoch/detailEpoch or alter URL/history/committed state.
  await input.fill('quick')
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(1)
  await expect(page.locator('.basename-prefix-suggestion .tx')).toHaveText(
    'sugg/quick.c',
  )
  expect(page.url()).toBe(committedUrl)
  expect(await page.evaluate(() => history.length)).toBe(historyLength)

  // Releasing the explicit search still commits its results; the suggestion
  // request did not invalidate it.
  releaseExplicit()
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    'explicit/slowsearch.c',
  )
  expect(page.url()).toBe(committedUrl)
  expect(new URL(page.url()).searchParams.get('q')).toBe('slowsearch')
  expect(new URL(page.url()).searchParams.get('mode')).toBe('basename-prefix')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  await input.press('Escape')
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    'explicit/slowsearch.c',
  )
})

test('filename prefix suggestions preserve deep links, non-suggestion Enter and Back without auto suggestions', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  await installMocks(page, {
    fileBasenamePrefixCapability: true,
    fileBasenamePrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const limit = Number(url.searchParams.get('limit') ?? '20')
      return {
        json: basenamePrefixResponse(
          snapshot,
          prefix,
          [limit === 8 ? `sugg/${prefix}.c` : `committed/${prefix}.c`],
          false,
          limit,
        ),
      }
    },
  })
  const req = recordBasenamePrefixRequests(page)
  await page.goto(`./?q=old&mode=basename-prefix&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    'committed/old.c',
  )
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
  expect(req.suggestions).toHaveLength(0)
  expect(req.explicit).toHaveLength(1)
  expect([...req.explicit[0].searchParams.keys()].sort()).toEqual([
    'prefix',
    'snapshot_id',
  ])
  const oldUrl = page.url()
  await pauseSuggestionClock(page)
  const input = page.locator('#search')
  await input.focus()
  await input.fill('new')
  await page.clock.runFor(250)
  await expect(page.locator('.basename-prefix-suggestion .tx')).toHaveText(
    'sugg/new.c',
  )
  expect(req.suggestions).toHaveLength(1)
  expect(req.explicit).toHaveLength(1)
  expect(page.url()).toBe(oldUrl)
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    'committed/old.c',
  )

  // Plain Enter with no active suggestion records/submits #91 explicitly.
  await input.press('Enter')
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    'committed/new.c',
  )
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
  expect(req.explicit).toHaveLength(2)
  expect(req.explicit[1].searchParams.get('prefix')).toBe('new')
  expect(req.explicit[1].searchParams.has('limit')).toBe(false)
  const newUrl = new URL(page.url())
  expect(newUrl.searchParams.get('q')).toBe('new')
  expect(newUrl.searchParams.get('mode')).toBe('basename-prefix')
  expect(newUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // Back restores the prior committed search/input and does not auto-open or
  // request suggestions.
  await page.goBack()
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    'committed/old.c',
  )
  await expect(input).toHaveValue('old')
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
  expect(page.url()).toBe(oldUrl)
  await page.clock.runFor(1000)
  expect(req.suggestions).toHaveLength(1)
})

test('filename prefix suggestions stay disabled on a history-restored unavailable pinned snapshot and resume after forward', async ({
  page,
}) => {
  await installMocks(page, {
    fileBasenamePrefixCapability: true,
    fileBasenamePrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const limit = Number(url.searchParams.get('limit') ?? '20')
      return {
        json: basenamePrefixResponse(
          snapshot,
          prefix,
          [`p/${prefix}.c`],
          false,
          limit,
        ),
      }
    },
  })
  const req = recordBasenamePrefixRequests(page)

  // Same-document history entries: old unavailable A pinned URL followed by
  // valid loaded B root; Back restores A via popstate/applyUrlState while the
  // selected prefix mode persists for the suggestion-gate test.
  await openApp(page)
  await page.selectOption('#search-mode', 'basename-prefix')
  await page.evaluate((pinnedUrl) => {
    const currentPath = location.pathname
    history.pushState({}, '', pinnedUrl)
    history.pushState({}, '', currentPath)
  }, `./?q=old&mode=basename-prefix&snapshot_id=${OLD_SNAPSHOT}`)
  const input = page.locator('#search')
  await page.goBack()
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('.snapshot-unavailable')).toContainText(
    `Pinned snapshot ${OLD_SNAPSHOT} is unavailable`,
  )
  await expect(input).toHaveValue('old')
  await expect(page.locator('#search-mode')).toHaveValue('basename-prefix')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(
    OLD_SNAPSHOT,
  )
  const beforeBack = req.all.length
  // Back restored the unavailable old pinned view while the loaded snapshot
  // is still SNAPSHOT; typing a valid prefix must send zero suggestion
  // requests and must never substitute snapshot_id=SNAPSHOT.
  await input.focus()
  await input.fill('only')
  await page.waitForTimeout(500)
  expect(req.all).toHaveLength(beforeBack)
  expect(
    req.suggestions.filter(
      (url) => url.searchParams.get('snapshot_id') === SNAPSHOT,
    ),
  ).toHaveLength(0)
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()

  // Forward returns to valid loaded-root browsing; suggestions resume with
  // the loaded snapshot pin and do not mutate the URL.
  await page.goForward()
  await expect(page.locator('#stats')).toContainText('2 files')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBeNull()
  await page.selectOption('#search-mode', 'basename-prefix')
  await input.focus()
  await input.fill('only')
  await expect(page.locator('.basename-prefix-suggestion .tx')).toHaveText(
    'p/only.c',
  )
  expect(req.suggestions).toHaveLength(1)
  expect(req.suggestions[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBeNull()
})

test('filename prefix suggestions and #91 submit ignore Enter and arrows while searchImeComposing stays active', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  await installMocks(page, {
    fileBasenamePrefixCapability: true,
    fileBasenamePrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const limit = Number(url.searchParams.get('limit') ?? '20')
      return {
        json: basenamePrefixResponse(
          snapshot,
          prefix,
          [limit === 8 ? `p/${prefix}.c` : `committed/${prefix}.c`],
          false,
          limit,
        ),
      }
    },
  })
  const req = recordBasenamePrefixRequests(page)
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'basename-prefix')
  const input = page.locator('#search')
  await input.focus()
  const rootUrl = page.url()
  const press = async (key: string, code: string, keyCode: number) => {
    await input.evaluate(
      (el, init) => {
        const event = new KeyboardEvent('keydown', {
          key: init.key,
          code: init.code,
          bubbles: true,
          cancelable: true,
          isComposing: false,
        })
        Object.defineProperty(event, 'keyCode', { value: init.keyCode })
        Object.defineProperty(event, 'which', { value: init.keyCode })
        el.dispatchEvent(event)
      },
      { key, code, keyCode },
    )
  }

  // compositionstart -> composing input -> Enter(isComposing=false, keyCode=13)
  // and ArrowDown without compositionend: nothing submits or writes the URL.
  await input.dispatchEvent('compositionstart')
  await input.evaluate((el) => {
    const field = el as HTMLInputElement
    field.value = 'zhong'
    field.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        isComposing: true,
        inputType: 'insertCompositionText',
        data: 'zhong',
      }),
    )
  })
  await press('Enter', 'Enter', 13)
  await press('ArrowDown', 'ArrowDown', 40)
  await page.clock.runFor(1000)
  expect(page.url()).toBe(rootUrl)
  expect(req.all).toHaveLength(0)
  await expect(input).toBeFocused()
  await expect(page.locator('#welcome')).toBeVisible()
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()

  // compositionend: suggestions still recover with exactly one request.
  await input.evaluate((el) => {
    const field = el as HTMLInputElement
    field.dispatchEvent(
      new CompositionEvent('compositionend', { bubbles: true, data: 'zhong' }),
    )
    field.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        isComposing: false,
        inputType: 'insertCompositionText',
        data: 'zhong',
      }),
    )
  })
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(1)
  expect(req.suggestions[0].searchParams.get('prefix')).toBe('zhong')
  expect(req.suggestions[0].searchParams.get('limit')).toBe('8')
  await expect(page.locator('.basename-prefix-suggestion .tx')).toHaveText(
    'p/zhong.c',
  )

  // Normal Enter after compositionend still performs #91 explicit submit.
  await input.press('Enter')
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    'committed/zhong.c',
  )
  await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
  expect(req.explicit).toHaveLength(1)
  expect(req.explicit[0].searchParams.has('limit')).toBe(false)
  const submittedUrl = page.url()
  expect(new URL(submittedUrl).searchParams.get('q')).toBe('zhong')

  // While searchImeComposing is active (no compositionend yet), ArrowDown must
  // not move focus into committed result rows either.
  await input.focus()
  await input.dispatchEvent('compositionstart')
  await press('ArrowDown', 'ArrowDown', 40)
  await expect(input).toBeFocused()
  await expect(page.locator('.basename-prefix-hit').first()).not.toBeFocused()
  expect(page.url()).toBe(submittedUrl)
  await page.clock.runFor(500)
  expect(req.explicit).toHaveLength(1)
})

test('path prefix mode sends only snapshot_id and prefix, preserves literal order, and exposes manual Load more without auto-fetch or cursor leakage', async ({
  page,
}) => {
  await installMocks(page, {
    filePathPrefixCapability: true,
    filePathPrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (prefix === 'src/al') {
        return {
          json: pathPrefixResponse(snapshot, prefix, [
            'src/alpha.c',
            'src/alphabet.c',
          ]),
        }
      }
      if (prefix === 'many') {
        return {
          json: pathPrefixResponse(
            snapshot,
            prefix,
            Array.from(
              { length: 20 },
              (_, index) => `many/${String(index).padStart(2, '0')}.c`,
            ),
            'SECRET_CURSOR_VALUE',
          ),
        }
      }
      if (prefix === 'zh/中文 空格+%_') {
        return {
          json: pathPrefixResponse(snapshot, prefix, [
            'zh/中文 空格+%_x.c',
          ]),
        }
      }
      return { json: pathPrefixResponse(snapshot, prefix, []) }
    },
  })
  const prefixRequests: URL[] = []
  const fallbackRequests: string[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/files/prefix') prefixRequests.push(url)
    if (
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files/basename' ||
      pathname === '/api/v1/files/basename-prefix'
    ) {
      fallbackRequests.push(pathname)
    }
  })
  await openApp(page)
  const pathOption = page.locator('#search-mode-path-prefix')
  expect(
    await pathOption.evaluate((el: HTMLOptionElement) => ({
      disabled: el.disabled,
      hidden: el.hidden,
      label: el.textContent,
      value: el.value,
    })),
  ).toEqual({
    disabled: false,
    hidden: false,
    label: 'Path prefix',
    value: 'path-prefix',
  })
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  await input.focus()
  const initialUrl = page.url()
  await input.press('Enter')
  await page.waitForTimeout(100)
  expect(prefixRequests).toHaveLength(0)
  expect(page.url()).toBe(initialUrl)

  await input.fill('src/al')
  await input.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    'src/alpha.c',
    'src/alphabet.c',
  ])
  expect(prefixRequests).toHaveLength(1)
  const first = prefixRequests[0]
  expect([...first.searchParams.keys()].sort()).toEqual([
    'prefix',
    'snapshot_id',
  ])
  expect(first.searchParams.get('prefix')).toBe('src/al')
  expect(first.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(first.searchParams.has('limit')).toBe(false)
  expect(first.searchParams.has('cursor')).toBe(false)
  expect(first.searchParams.has('after')).toBe(false)
  expect(first.toString()).not.toContain('limit=')
  expect(first.toString()).not.toContain('cursor=')
  let url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('src/al')
  expect(url.searchParams.get('mode')).toBe('path-prefix')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  await expect(page.locator('.meta')).toContainText('Path prefix · 2 files')
  await expect(page.locator('.meta')).toContainText(SNAPSHOT)
  await expect(page.locator('.path-prefix-more')).toHaveCount(0)
  await expect(page.locator('.path-prefix-end')).toBeVisible()
  await expect(page.locator('.search-more')).toHaveCount(0)
  expect(await page.locator('#results').innerText()).not.toContain(
    'vendor/src/alpha.c',
  )

  // Literal prefix bytes (Unicode, spaces, +%_) are encoded exactly once.
  const literal = 'zh/中文 空格+%_'
  await input.fill(literal)
  await input.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    'zh/中文 空格+%_x.c',
  ])
  const literalReq = prefixRequests[1]
  expect(literalReq.searchParams.get('prefix')).toBe(literal)
  expect(literalReq.toString()).toContain(
    `prefix=${encodeURIComponent(literal)}`,
  )
  expect((literalReq.toString().match(/prefix=/g) ?? []).length).toBe(1)

  // Leading/trailing spaces are not trimmed and no directory '/' is added.
  const padded = '  src/al  '
  await input.fill(padded)
  await input.press('Enter')
  await expect(page.locator('.path-prefix-empty')).toBeVisible()
  const paddedReq = prefixRequests[2]
  expect(paddedReq.searchParams.get('prefix')).toBe(padded)
  expect(paddedReq.searchParams.get('prefix')?.endsWith('/')).toBe(false)
  expect(new URL(page.url()).searchParams.get('q')).toBe(padded)

  // next_cursor exposes only a manual Load more entry: no auto-fetch, no
  // cursor value in DOM/URL and no offset-mode pagination control.
  await input.fill('many')
  await input.press('Enter')
  const manyPaths = Array.from(
    { length: 20 },
    (_, index) => `many/${String(index).padStart(2, '0')}.c`,
  )
  await expect(page.locator('.path-prefix-hit')).toHaveCount(20)
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText(manyPaths)
  await expect(page.locator('.path-prefix-more')).toBeVisible()
  await expect(page.locator('.path-prefix-more')).toHaveText('Load more')
  await expect(page.locator('.path-prefix-end')).toHaveCount(0)
  await expect(page.locator('.meta')).toContainText('Path prefix · 20 files')
  await expect(page.locator('.meta')).toContainText('more available')
  await expect(page.locator('.meta')).not.toContainText('complete')
  const manyText = await page.locator('#results').innerText()
  expect(manyText).not.toContain('SECRET_CURSOR_VALUE')
  expect(manyText).not.toContain('metadata_rows_read')
  expect(manyText).not.toContain('binary_search_probes')
  expect(manyText).not.toContain('paths_accessed')
  await expect(page.locator('.path-prefix-hit')).toHaveCount(20)
  await expect(page.locator('.search-more')).toHaveCount(0)
  await page.waitForTimeout(250)
  expect(prefixRequests).toHaveLength(4)
  url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('many')
  expect(url.searchParams.has('cursor')).toBe(false)
  expect(url.searchParams.has('limit')).toBe(false)

  await input.fill('no/such/path')
  await input.press('Enter')
  await expect(page.locator('.path-prefix-empty')).toBeVisible()
  await expect(page.locator('.path-prefix-empty')).toContainText(
    'No files with this path prefix.',
  )
  await expect(page.locator('.path-prefix-more')).toHaveCount(0)
  await expect(page.locator('.path-prefix-end')).toBeVisible()
  await expect(page.locator('.path-prefix-hit')).toHaveCount(0)
  expect(prefixRequests).toHaveLength(5)
  expect([...prefixRequests[4].searchParams.keys()].sort()).toEqual([
    'prefix',
    'snapshot_id',
  ])
  expect(fallbackRequests).toEqual([])
})

test('path prefix mode is gated by capabilities.endpoints and missing route deep links do not request or fall back', async ({
  page,
}) => {
  await installMocks(page, {
    filePathPrefixCapability: false,
    fileBasenamePrefixCapability: true,
  })
  const requests: string[] = []
  page.on('request', (request) => {
    const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
    if (
      pathname === '/api/v1/files/prefix' ||
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/search'
    ) {
      requests.push(pathname)
    }
  })
  await openApp(page)
  expect(
    await page.locator('#search-mode-path-prefix').evaluate(
      (el: HTMLOptionElement) => ({
        disabled: el.disabled,
        hidden: el.hidden,
      }),
    ),
  ).toEqual({ disabled: true, hidden: true })
  await expect(page.locator('#search-mode-basename-prefix')).toBeEnabled()
  await page.goto('./?q=src/al&mode=path-prefix&snapshot_id=' + SNAPSHOT)
  const unavailable = page.locator('.path-prefix-unavailable')
  await expect(unavailable).toBeVisible()
  await expect(unavailable).toContainText(
    'Path prefix search is unavailable on this server.',
  )
  await expect(unavailable).toContainText('/api/v1/files/prefix')
  await expect(unavailable).toContainText('no fallback')
  await expect(page.locator('#search')).toHaveValue('src/al')
  await expect(page.locator('#search-mode')).toHaveValue('path-prefix')
  await expect(page.locator('.path-prefix-hit')).toHaveCount(0)
  expect(requests).toEqual([])
  const url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('src/al')
  expect(url.searchParams.get('mode')).toBe('path-prefix')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
})

test('path prefix mode pinned submit records requestPin, opens with response pin, and unavailable old pins send zero requests', async ({
  page,
}) => {
  let backendSnapshot = SNAPSHOT
  await installMocks(page, {
    snapshotId: () => backendSnapshot,
    filePathPrefixCapability: true,
    filePathPrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (snapshot !== backendSnapshot) {
        return {
          status: 409,
          json: { error: 'snapshot mismatch', code: 'snapshot_mismatch' },
        }
      }
      return {
        json: pathPrefixResponse(snapshot, prefix, [
          `p/${prefix.replaceAll('/', '_')}.c`,
        ]),
      }
    },
  })
  const prefixRequests: URL[] = []
  const fileRequests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/files/prefix') prefixRequests.push(url)
    if (pathname === '/api/v1/file') fileRequests.push(url)
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  await input.focus()
  await input.fill('src/al')
  await input.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText(
    'p/src_al.c',
  )
  const pinnedSearchUrl = page.url()
  let url = new URL(pinnedSearchUrl)
  expect(url.searchParams.get('q')).toBe('src/al')
  expect(url.searchParams.get('mode')).toBe('path-prefix')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(prefixRequests.at(-1)!.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  await page.locator('.path-prefix-hit').first().click()
  await expect(page.locator('#filebar')).toContainText('p/src_al.c')
  expect(fileRequests.at(-1)!.searchParams.get('path')).toBe('p/src_al.c')
  expect(fileRequests.at(-1)!.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  url = new URL(page.url())
  expect(url.searchParams.get('path')).toBe('p/src_al.c')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  await page.goBack()
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText(
    'p/src_al.c',
  )
  await expect(input).toHaveValue('src/al')
  url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('src/al')
  expect(url.searchParams.get('mode')).toBe('path-prefix')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // Reopening that pinned search URL after the server switches generation
  // shows pinned unavailable and sends no path-prefix request for pin-B.
  backendSnapshot = 'pin-B'
  const beforeReopen = prefixRequests.length
  const fileBeforeReopen = fileRequests.length
  await page.goto(pinnedSearchUrl)
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('.snapshot-unavailable')).toContainText(
    `Pinned snapshot ${SNAPSHOT} is unavailable`,
  )
  await expect(page.locator('.snapshot-unavailable')).toContainText('pin-B')
  await expect(page.locator('.snapshot-unavailable')).toContainText(
    'No fallback to the current snapshot',
  )
  await expect(page.locator('.path-prefix-hit')).toHaveCount(0)
  expect(prefixRequests).toHaveLength(beforeReopen)
  expect(fileRequests).toHaveLength(fileBeforeReopen)
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
})

test('path prefix mode empty, 400, 409, wrong response pin and 500 have explicit states without fallback', async ({
  page,
}) => {
  await installMocks(page, {
    filePathPrefixCapability: true,
    filePathPrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (prefix === 'bad') {
        return {
          status: 400,
          json: {
            error: 'path prefix contains invalid data',
            code: 'bad_request',
          },
        }
      }
      if (prefix === 'wrong-pin') {
        return {
          status: 409,
          json: { error: 'snapshot mismatch', code: 'snapshot_mismatch' },
        }
      }
      if (prefix === 'late-pin') {
        return {
          json: pathPrefixResponse(
            'other-snapshot',
            prefix,
            ['bad/late-pin.c'],
          ),
        }
      }
      if (prefix === 'fail') {
        return {
          status: 500,
          json: { error: 'internal path prefix failure', code: 'internal' },
        }
      }
      return { json: pathPrefixResponse(snapshot, prefix, []) }
    },
  })
  const fallbackRequests: string[] = []
  page.on('request', (request) => {
    const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
    if (
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files/basename' ||
      pathname === '/api/v1/files/basename-prefix'
    ) {
      fallbackRequests.push(pathname)
    }
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  await input.focus()
  const error = page.locator('.path-prefix-error')

  await input.fill('bad')
  await input.press('Enter')
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-http-status', '400')
  await expect(error).toHaveAttribute('data-error-code', 'bad_request')
  await expect(error).toContainText('Invalid path prefix (400 bad_request)')
  await expect(error).toContainText('path prefix contains invalid data')
  await expect(page.locator('.path-prefix-hit')).toHaveCount(0)

  await input.fill('fail')
  await input.press('Enter')
  await expect(error).toHaveAttribute('data-http-status', '500')
  await expect(error).toHaveAttribute('data-error-code', 'internal')
  await expect(error).toContainText('Path prefix search failed (500 internal)')
  await expect(page.locator('.path-prefix-hit')).toHaveCount(0)

  await input.fill('late-pin')
  await input.press('Enter')
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toContainText(
    'Snapshot mismatch (409 snapshot_mismatch)',
  )
  await expect(error).toContainText('No fallback to the current snapshot')
  await expect(page.locator('.path-prefix-hit')).toHaveCount(0)
  await expect(page.locator('#stats')).toContainText('snapshot changed')

  await input.fill('wrong-pin')
  await input.press('Enter')
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toContainText('No fallback to the current snapshot')
  await expect(page.locator('.path-prefix-hit')).toHaveCount(0)

  await input.fill('missing')
  await input.press('Enter')
  await expect(page.locator('.path-prefix-empty')).toBeVisible()
  await expect(page.locator('.path-prefix-empty')).toContainText(
    'No files with this path prefix.',
  )
  await expect(error).toHaveCount(0)
  await expect(page.locator('.path-prefix-hit')).toHaveCount(0)
  expect(fallbackRequests).toEqual([])
})

test('path prefix mode drops delayed stale responses across query, mode and file', async ({
  page,
}) => {
  let holdNext = false
  let releaseHold: () => void = () => {}
  let markHeld: () => void = () => {}
  let held: Promise<void> = Promise.resolve()
  const armHold = () => {
    holdNext = true
    held = new Promise<void>((resolve) => {
      releaseHold = resolve
    })
    return new Promise<void>((resolve) => {
      markHeld = resolve
    })
  }
  await installMocks(page, { filePathPrefixCapability: true })
  await page.route('**/api/v1/files/prefix**', async (route) => {
    const url = new URL(route.request().url())
    const prefix = url.searchParams.get('prefix') ?? ''
    const snapshot = url.searchParams.get('snapshot_id') ?? SNAPSHOT
    if (holdNext) {
      holdNext = false
      const gate = held
      markHeld()
      await gate
      await route.fulfill({
        json: pathPrefixResponse(snapshot, prefix, [`stale/${prefix}.c`]),
      })
      return
    }
    await route.fulfill({
      json: pathPrefixResponse(snapshot, prefix, [`rendered/${prefix}.c`]),
    })
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  await input.focus()

  // 1) Delayed old path-prefix query cannot overwrite a newer query.
  let started = armHold()
  await input.fill('slow-query')
  await input.press('Enter')
  await started
  await input.fill('fast-query')
  await input.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText(
    'rendered/fast-query.c',
  )
  releaseHold()
  await page.waitForTimeout(100)
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText(
    'rendered/fast-query.c',
  )
  expect(new URL(page.url()).searchParams.get('q')).toBe('fast-query')

  // 2) Delayed path-prefix response cannot overwrite switching to File path.
  started = armHold()
  await input.fill('slow-mode')
  await input.press('Enter')
  await started
  await page.selectOption('#search-mode', 'file')
  await input.fill('kern')
  await input.press('Enter')
  await expect(page.locator('.file-hit')).toContainText('systemcalls.c')
  releaseHold()
  await page.waitForTimeout(100)
  await expect(page.locator('.file-hit')).toContainText('systemcalls.c')
  await expect(page.locator('.path-prefix-hit')).toHaveCount(0)
  const fileUrl = new URL(page.url())
  expect(fileUrl.searchParams.get('mode')).toBe('file')
  expect(fileUrl.searchParams.get('q')).toBe('kern')

  // 3) Delayed path-prefix response cannot overwrite opening a file.
  await input.fill('')
  await page.selectOption('#search-mode', 'path-prefix')
  await input.focus()
  await input.fill('warm')
  await input.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText(
    'rendered/warm.c',
  )
  started = armHold()
  await input.fill('slow-file')
  await input.press('Enter')
  await started
  await page.locator('.tree-file', { hasText: 'README.md' }).click()
  await expect(page.locator('#filebar')).toContainText('README.md')
  await expect(page.locator('#editor')).toBeVisible()
  releaseHold()
  await page.waitForTimeout(100)
  await expect(page.locator('#filebar')).toContainText('README.md')
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#results')).toBeHidden()
  expect(new URL(page.url()).searchParams.get('path')).toBe('README.md')
})

test('path prefix mode preserves nested deployment base and API base', async ({
  page,
}) => {
  await installMocks(page, {
    filePathPrefixCapability: true,
    filePathPrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const cursor = url.searchParams.get('cursor')
      if (cursor === null) {
        return {
          json: pathPrefixResponse(
            snapshot,
            prefix,
            [`a/${prefix}.c`],
            'NESTED_CURSOR',
          ),
        }
      }
      if (cursor === 'NESTED_CURSOR') {
        return {
          json: pathPrefixResponse(
            snapshot,
            prefix,
            [`a/${prefix}.more.c`],
            null,
          ),
        }
      }
      return {
        status: 400,
        json: { error: 'unexpected cursor', code: 'invalid_cursor' },
      }
    },
  })
  const requests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.endsWith('/api/v1/files/prefix')) requests.push(url)
  })
  const nested = new URL('http://127.0.0.1:4173/openxref/nested/project/')
  nested.searchParams.set('q', 'src/al')
  nested.searchParams.set('mode', 'path-prefix')
  nested.searchParams.set('snapshot_id', SNAPSHOT)
  await page.goto(nested.toString())
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText(
    'a/src/al.c',
  )
  const current = new URL(page.url())
  expect(current.pathname).toBe('/openxref/nested/project/')
  expect(current.searchParams.get('q')).toBe('src/al')
  expect(current.searchParams.get('mode')).toBe('path-prefix')
  expect(current.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(requests).toHaveLength(1)
  expect(requests[0].pathname).toBe('/openxref/api/v1/files/prefix')
  expect([...requests[0].searchParams.keys()].sort()).toEqual([
    'prefix',
    'snapshot_id',
  ])
  expect(requests[0].searchParams.get('prefix')).toBe('src/al')

  await page.locator('.path-prefix-more').click()
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    'a/src/al.c',
    'a/src/al.more.c',
  ])
  expect(requests).toHaveLength(2)
  expect(requests[1].pathname).toBe('/openxref/api/v1/files/prefix')
  expect([...requests[1].searchParams.keys()].sort()).toEqual([
    'cursor',
    'prefix',
    'snapshot_id',
  ])
  expect(requests[1].searchParams.get('prefix')).toBe('src/al')
  expect(requests[1].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(requests[1].searchParams.get('cursor')).toBe('NESTED_CURSOR')
  expect(requests[1].searchParams.has('limit')).toBe(false)
  expect(new URL(page.url()).pathname).toBe('/openxref/nested/project/')
  expect(new URL(page.url()).searchParams.has('cursor')).toBe(false)
})
test('path prefix manual Load more sends cursor with the captured prefix and pin, appends in order, and hands focus to terminal status', async ({
  page,
}) => {
  const literalPrefix = 'paged/中文 空格+%_'
  const page1 = [
    'paged/01_same.c',
    'paged/中文 空格+%_02.c',
  ]
  const page2 = [
    'paged/03_same.c',
    'paged/04.c',
  ]
  const page3 = ['paged/05.c']
  await installMocks(page, {
    filePathPrefixCapability: true,
    filePathPrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const cursor = url.searchParams.get('cursor')
      if (prefix !== literalPrefix) {
        return { json: pathPrefixResponse(snapshot, prefix, []) }
      }
      if (cursor === null) {
        return {
          json: pathPrefixResponse(
            snapshot,
            prefix,
            page1,
            'CURSOR_SECRET_1',
          ),
        }
      }
      if (cursor === 'CURSOR_SECRET_1') {
        return {
          json: pathPrefixResponse(
            snapshot,
            prefix,
            page2,
            'CURSOR_SECRET_2',
          ),
        }
      }
      if (cursor === 'CURSOR_SECRET_2') {
        return { json: pathPrefixResponse(snapshot, prefix, page3, null) }
      }
      return {
        status: 400,
        json: { error: 'bad cursor', code: 'invalid_cursor' },
      }
    },
  })
  const requests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (
      url.pathname.replace(/^\/openxref/, '') === '/api/v1/files/prefix'
    ) {
      requests.push(url)
    }
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  await input.focus()
  await input.fill(literalPrefix)
  await input.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText(page1)
  const more = page.locator('.path-prefix-more')
  await expect(more).toBeVisible()
  await expect(more).toHaveText('Load more')
  await expect(page.locator('.path-prefix-end')).toHaveCount(0)
  await expect(page.locator('.meta')).toContainText('Path prefix · 2 files')
  await expect(page.locator('.meta')).toContainText('more available')
  await expect(page.locator('.meta')).not.toContainText('complete')
  await page.waitForTimeout(200)
  expect(requests).toHaveLength(1)
  expect([...requests[0].searchParams.keys()].sort()).toEqual([
    'prefix',
    'snapshot_id',
  ])
  expect(requests[0].searchParams.get('prefix')).toBe(literalPrefix)
  expect(requests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  let url = new URL(page.url())
  expect(url.searchParams.has('cursor')).toBe(false)
  expect(url.searchParams.has('limit')).toBe(false)
  expect(await page.evaluate(() => JSON.stringify(history.state))).not.toContain(
    'CURSOR_SECRET_1',
  )
  expect(await page.locator('#results').innerText()).not.toContain(
    'CURSOR_SECRET_1',
  )

  // Typing a new draft query without submitting must not replace the prefix
  // captured when the first page was requested.
  await input.fill('unrelated-draft')
  await more.focus()
  await page.keyboard.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    ...page1,
    ...page2,
  ])
  expect(requests).toHaveLength(2)
  expect([...requests[1].searchParams.keys()].sort()).toEqual([
    'cursor',
    'prefix',
    'snapshot_id',
  ])
  expect(requests[1].searchParams.get('cursor')).toBe('CURSOR_SECRET_1')
  expect(requests[1].searchParams.get('prefix')).toBe(literalPrefix)
  expect(requests[1].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(requests[1].searchParams.has('limit')).toBe(false)
  expect(new URL(page.url()).searchParams.get('q')).toBe(literalPrefix)
  expect(new URL(page.url()).searchParams.has('cursor')).toBe(false)
  await expect(more).toHaveText('Load more')
  await expect(more).toHaveAttribute('aria-disabled', 'false')
  expect(
    await page.evaluate(() =>
      (document.activeElement as HTMLElement | null)?.classList.contains(
        'path-prefix-more',
      ),
    ),
  ).toBe(true)
  await expect(page.locator('.meta')).toContainText('Path prefix · 4 files')
  const midText = await page.locator('#results').innerText()
  expect(midText).not.toContain('CURSOR_SECRET_1')
  expect(midText).not.toContain('CURSOR_SECRET_2')
  expect(midText).not.toContain('complete')

  await page.keyboard.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    ...page1,
    ...page2,
    ...page3,
  ])
  expect(requests).toHaveLength(3)
  expect(requests.map((request) => request.searchParams.get('cursor'))).toEqual(
    [null, 'CURSOR_SECRET_1', 'CURSOR_SECRET_2'],
  )
  expect(
    requests.every(
      (request) => request.searchParams.get('prefix') === literalPrefix,
    ),
  ).toBe(true)
  expect(
    requests.every(
      (request) => request.searchParams.get('snapshot_id') === SNAPSHOT,
    ),
  ).toBe(true)
  expect(requests.every((request) => !request.searchParams.has('limit'))).toBe(
    true,
  )
  await expect(more).toHaveCount(0)
  await expect(page.locator('.path-prefix-end')).toBeVisible()
  await expect(page.locator('.path-prefix-end')).toHaveText(
    'No more matches.',
  )
  await expect(page.locator('.meta')).toContainText('Path prefix · 5 files')
  await expect(page.locator('.meta')).toContainText('no more matches')
  await expect(page.locator('.meta')).not.toContainText('complete')
  expect(
    await page.evaluate(() => {
      const active = document.activeElement as HTMLElement | null
      return {
        isBody: active === document.body,
        className: active?.className ?? '',
      }
    }),
  ).toEqual({ isBody: false, className: 'path-prefix-end' })
  const finalText = await page.locator('#results').innerText()
  expect(finalText).not.toContain('CURSOR_SECRET_1')
  expect(finalText).not.toContain('CURSOR_SECRET_2')
  url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe(literalPrefix)
  expect(url.searchParams.has('cursor')).toBe(false)
  expect(url.searchParams.has('limit')).toBe(false)
  expect(
    await page.evaluate(() => JSON.stringify(history.state)),
  ).not.toContain('CURSOR_SECRET')
  expect(await input.inputValue()).toBe('unrelated-draft')
})

test('path prefix Load more ignores repeated clicks while a cursor is in flight and advances only once', async ({
  page,
}) => {
  let releaseGate!: () => void
  const gate = new Promise<void>((resolve) => {
    releaseGate = resolve
  })
  let markStarted!: () => void
  const started = new Promise<void>((resolve) => {
    markStarted = resolve
  })
  let gateArmed = true
  const requests: URL[] = []
  await installMocks(page, {
    filePathPrefixCapability: true,
    filePathPrefixGate: (url) => {
      if (url.searchParams.get('cursor') === 'CURSOR_REPEAT' && gateArmed) {
        gateArmed = false
        markStarted()
        return gate
      }
      return Promise.resolve()
    },
    filePathPrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const cursor = url.searchParams.get('cursor')
      if (cursor === null) {
        return {
          json: pathPrefixResponse(
            snapshot,
            prefix,
            ['dup/a/same.c', 'dup/a/other.c'],
            'CURSOR_REPEAT',
          ),
        }
      }
      if (cursor === 'CURSOR_REPEAT') {
        return {
          json: pathPrefixResponse(
            snapshot,
            prefix,
            ['dup/b/same.c', 'dup/b/next.c'],
            'CURSOR_FINAL',
          ),
        }
      }
      if (cursor === 'CURSOR_FINAL') {
        return {
          json: pathPrefixResponse(
            snapshot,
            prefix,
            ['dup/c/final.c'],
            null,
          ),
        }
      }
      return {
        status: 400,
        json: { error: 'bad cursor', code: 'invalid_cursor' },
      }
    },
  })
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (
      url.pathname.replace(/^\/openxref/, '') === '/api/v1/files/prefix'
    ) {
      requests.push(url)
    }
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  await input.focus()
  await input.fill('dup/')
  await input.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    'dup/a/same.c',
    'dup/a/other.c',
  ])
  const more = page.locator('.path-prefix-more')
  await more.focus()
  await page.keyboard.press('Enter')
  await started
  await expect(more).toHaveAttribute('aria-disabled', 'true')
  await expect(more).toHaveText('Loading…')
  expect(
    await page.evaluate(() =>
      (document.activeElement as HTMLElement | null)?.classList.contains(
        'path-prefix-more',
      ),
    ),
  ).toBe(true)

  // Repeated keyboard activation and a direct click while the request is in
  // flight must not send another request or consume the cursor twice.
  await page.keyboard.press('Enter')
  await page.evaluate(() =>
    (
      document.querySelector('.path-prefix-more') as HTMLButtonElement | null
    )?.click(),
  )
  await page.waitForTimeout(80)
  expect(
    requests.filter((request) => request.searchParams.has('cursor')),
  ).toHaveLength(1)
  releaseGate()
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    'dup/a/same.c',
    'dup/a/other.c',
    'dup/b/same.c',
    'dup/b/next.c',
  ])
  expect(
    requests.filter((request) => request.searchParams.has('cursor')),
  ).toHaveLength(1)
  await expect(more).toHaveText('Load more')
  await expect(more).toHaveAttribute('aria-disabled', 'false')
  expect(
    await page.evaluate(() =>
      (document.activeElement as HTMLElement | null)?.classList.contains(
        'path-prefix-more',
      ),
    ),
  ).toBe(true)

  await page.keyboard.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    'dup/a/same.c',
    'dup/a/other.c',
    'dup/b/same.c',
    'dup/b/next.c',
    'dup/c/final.c',
  ])
  expect(requests.map((request) => request.searchParams.get('cursor'))).toEqual(
    [null, 'CURSOR_REPEAT', 'CURSOR_FINAL'],
  )
  await expect(more).toHaveCount(0)
  await expect(page.locator('.path-prefix-end')).toBeVisible()
})

test('path prefix Load more keeps rows and focus on 500 and invalid cursor without fallback, restart or terminal state', async ({
  page,
}) => {
  let failure: '500' | '400' | 'success' = '500'
  const requests: URL[] = []
  const fallbackRequests: string[] = []
  await installMocks(page, {
    filePathPrefixCapability: true,
    filePathPrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const cursor = url.searchParams.get('cursor')
      if (cursor === null) {
        return {
          json: pathPrefixResponse(
            snapshot,
            prefix,
            ['keep/one.c', 'keep/two.c'],
            'CURSOR_FAIL',
          ),
        }
      }
      if (cursor !== 'CURSOR_FAIL') {
        return {
          status: 400,
          json: { error: 'unexpected cursor', code: 'invalid_cursor' },
        }
      }
      if (failure === '500') {
        return {
          status: 500,
          json: { error: 'temporary failure', code: 'internal' },
        }
      }
      if (failure === '400') {
        return {
          status: 400,
          json: { error: 'invalid cursor payload', code: 'invalid_cursor' },
        }
      }
      return {
        json: pathPrefixResponse(
          snapshot,
          prefix,
          ['keep/three.c', 'keep/four.c'],
          null,
        ),
      }
    },
  })
  page.on('request', (request) => {
    const url = new URL(request.url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/files/prefix') requests.push(url)
    if (
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files/basename' ||
      pathname === '/api/v1/files/basename-prefix'
    ) {
      fallbackRequests.push(pathname)
    }
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  await input.focus()
  await input.fill('keep/')
  await input.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    'keep/one.c',
    'keep/two.c',
  ])
  const more = page.locator('.path-prefix-more')
  const error = page.locator('.path-prefix-more-error')
  await more.focus()

  const attemptFailure = async (
    status: string,
    code: string,
    expectedText: string,
  ) => {
    const before = requests.length
    await page.keyboard.press('Enter')
    await expect(error).toBeVisible()
    await expect(error).toHaveAttribute('data-http-status', status)
    await expect(error).toHaveAttribute('data-error-code', code)
    await expect(error).toContainText(expectedText)
    await expect(error).toContainText('Keeping the results already shown')
    await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
      'keep/one.c',
      'keep/two.c',
    ])
    await expect(page.locator('.path-prefix-end')).toHaveCount(0)
    await expect(more).toHaveText('Retry load more')
    await expect(more).toHaveAttribute('aria-disabled', 'false')
    expect(
      await page.evaluate(() =>
        (document.activeElement as HTMLElement | null)?.classList.contains(
          'path-prefix-more',
        ),
      ),
    ).toBe(true)
    await page.waitForTimeout(100)
    expect(requests).toHaveLength(before + 1)
    expect([...requests.at(-1)!.searchParams.keys()].sort()).toEqual([
      'cursor',
      'prefix',
      'snapshot_id',
    ])
    expect(requests.at(-1)!.searchParams.get('cursor')).toBe('CURSOR_FAIL')
    expect(requests.at(-1)!.searchParams.get('prefix')).toBe('keep/')
    expect(requests.at(-1)!.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(new URL(page.url()).searchParams.has('cursor')).toBe(false)
  }

  failure = '500'
  await attemptFailure(
    '500',
    'internal',
    'Load more failed (500 internal)',
  )
  failure = '400'
  await attemptFailure(
    '400',
    'invalid_cursor',
    'Load more failed (400 invalid_cursor)',
  )
  failure = 'success'
  await page.keyboard.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    'keep/one.c',
    'keep/two.c',
    'keep/three.c',
    'keep/four.c',
  ])
  await expect(more).toHaveCount(0)
  await expect(page.locator('.path-prefix-end')).toBeVisible()
  await expect(page.locator('.path-prefix-end')).toHaveText(
    'No more matches.',
  )
  await expect(page.locator('.path-prefix-more-error')).toHaveCount(0)
  expect(
    await page.evaluate(() =>
      (document.activeElement as HTMLElement | null)?.classList.contains(
        'path-prefix-end',
      ),
    ),
  ).toBe(true)
  expect(requests.map((request) => request.searchParams.get('cursor'))).toEqual(
    [null, 'CURSOR_FAIL', 'CURSOR_FAIL', 'CURSOR_FAIL'],
  )
  expect(requests.every((request) => !request.searchParams.has('limit'))).toBe(
    true,
  )
  expect(fallbackRequests).toEqual([])
})

test('path prefix delayed Load more responses are dropped after query, mode, file, and history changes', async ({
  page,
}) => {
  let holdCursor: string | null = null
  let releaseHold: () => void = () => {}
  let heldPromise: Promise<void> = Promise.resolve()
  let markHeld: (() => void) | null = null
  const armHold = (cursor: string) => {
    holdCursor = cursor
    heldPromise = new Promise<void>((resolve) => {
      releaseHold = resolve
    })
    const wait = new Promise<void>((resolve) => {
      markHeld = resolve
    })
    return wait
  }
  await installMocks(page, { filePathPrefixCapability: true })
  await page.route('**/api/v1/files/prefix**', async (route) => {
    const url = new URL(route.request().url())
    const prefix = url.searchParams.get('prefix') ?? ''
    const snapshot = url.searchParams.get('snapshot_id') ?? SNAPSHOT
    const cursor = url.searchParams.get('cursor')
    if (cursor && cursor === holdCursor) {
      holdCursor = null
      const gate = heldPromise
      const mark = markHeld
      markHeld = null
      mark?.()
      await gate
      await route.fulfill({
        json: pathPrefixResponse(
          snapshot,
          prefix,
          [`stale/${prefix}/late.c`],
          null,
        ),
      })
      return
    }
    await route.fulfill({
      json: pathPrefixResponse(
        snapshot,
        prefix,
        [`${prefix}/first.c`, `${prefix}/second.c`],
        `CUR:${prefix}`,
      ),
    })
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  await input.focus()

  // 1) New query invalidates the in-flight Load more response.
  await input.fill('qA')
  await input.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    'qA/first.c',
    'qA/second.c',
  ])
  let wait = armHold('CUR:qA')
  await page.locator('.path-prefix-more').focus()
  await page.keyboard.press('Enter')
  await wait
  await input.fill('qB')
  await input.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    'qB/first.c',
    'qB/second.c',
  ])
  releaseHold()
  await page.waitForTimeout(120)
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    'qB/first.c',
    'qB/second.c',
  ])
  await expect(page.locator('.path-prefix-more')).toBeVisible()
  expect(new URL(page.url()).searchParams.get('q')).toBe('qB')

  // 2) Mode change invalidates the in-flight Load more response.
  wait = armHold('CUR:qB')
  await page.locator('.path-prefix-more').focus()
  await page.keyboard.press('Enter')
  await wait
  await page.selectOption('#search-mode', 'file')
  await input.fill('kern')
  await input.press('Enter')
  await expect(page.locator('.file-hit')).toContainText('systemcalls.c')
  releaseHold()
  await page.waitForTimeout(120)
  await expect(page.locator('.file-hit')).toContainText('systemcalls.c')
  await expect(page.locator('.path-prefix-hit')).toHaveCount(0)
  let url = new URL(page.url())
  expect(url.searchParams.get('mode')).toBe('file')
  expect(url.searchParams.get('q')).toBe('kern')

  // 3) Opening a file invalidates the in-flight Load more response.
  await input.fill('')
  await page.selectOption('#search-mode', 'path-prefix')
  await input.focus()
  await input.fill('warm')
  await input.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    'warm/first.c',
    'warm/second.c',
  ])
  wait = armHold('CUR:warm')
  await page.locator('.path-prefix-more').focus()
  await page.keyboard.press('Enter')
  await wait
  await page.locator('.tree-file', { hasText: 'README.md' }).click()
  await expect(page.locator('#filebar')).toContainText('README.md')
  await expect(page.locator('#editor')).toBeVisible()
  releaseHold()
  await page.waitForTimeout(120)
  await expect(page.locator('#filebar')).toContainText('README.md')
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#results')).toBeHidden()
  await expect(page.locator('.path-prefix-hit')).toHaveCount(2)
  expect(new URL(page.url()).searchParams.get('path')).toBe('README.md')

  // 4) History navigation drops the old response and Back/Forward restore
  // only the first page (the cursor is never persisted).
  await page.goto(`./?q=histA&mode=path-prefix&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    'histA/first.c',
    'histA/second.c',
  ])
  await input.fill('histB')
  await input.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    'histB/first.c',
    'histB/second.c',
  ])
  wait = armHold('CUR:histB')
  await page.locator('.path-prefix-more').focus()
  await page.keyboard.press('Enter')
  await wait
  await page.goBack()
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    'histA/first.c',
    'histA/second.c',
  ])
  expect(new URL(page.url()).searchParams.get('q')).toBe('histA')
  releaseHold()
  await page.waitForTimeout(120)
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    'histA/first.c',
    'histA/second.c',
  ])
  await expect(page.locator('.path-prefix-hit')).toHaveCount(2)
  await expect(page.locator('.path-prefix-more')).toBeVisible()
  await page.goForward()
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    'histB/first.c',
    'histB/second.c',
  ])
  await expect(page.locator('.path-prefix-more')).toBeVisible()
  url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('histB')
  expect(url.searchParams.has('cursor')).toBe(false)
})

test('path prefix Load more keeps the first-page response pin and unavailable old pins do not fall back or auto-retry', async ({
  page,
}) => {
  let backendSnapshot = SNAPSHOT
  const prefixRequests: URL[] = []
  const fallbackRequests: string[] = []
  await installMocks(page, {
    snapshotId: () => backendSnapshot,
    filePathPrefixCapability: true,
    filePathPrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const cursor = url.searchParams.get('cursor')
      if (snapshot !== backendSnapshot) {
        return {
          status: 409,
          json: { error: 'snapshot mismatch', code: 'snapshot_mismatch' },
        }
      }
      if (cursor === null) {
        return {
          json: pathPrefixResponse(
            snapshot,
            prefix,
            ['pin/one.c'],
            'CURSOR_PIN',
          ),
        }
      }
      if (cursor === 'CURSOR_PIN') {
        return { json: pathPrefixResponse(snapshot, prefix, ['pin/two.c'], null) }
      }
      return {
        status: 400,
        json: { error: 'unexpected cursor', code: 'invalid_cursor' },
      }
    },
  })
  page.on('request', (request) => {
    const url = new URL(request.url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/files/prefix') prefixRequests.push(url)
    if (
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files/basename' ||
      pathname === '/api/v1/files/basename-prefix'
    ) {
      fallbackRequests.push(pathname)
    }
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  await input.focus()
  await input.fill('pin/')
  await input.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    'pin/one.c',
  ])
  const more = page.locator('.path-prefix-more')
  await expect(more).toBeVisible()

  // The server moves to a new generation after the first page. The
  // continuation must still carry the first-page response pin (not pin-B).
  backendSnapshot = 'pin-B'
  await more.focus()
  await page.keyboard.press('Enter')
  const error = page.locator('.path-prefix-more-error')
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toContainText(
    `No fallback to the current snapshot was performed (requested pin ${SNAPSHOT})`,
  )
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    'pin/one.c',
  ])
  await expect(page.locator('.path-prefix-end')).toHaveCount(0)
  await expect(more).toBeVisible()
  await expect(more).toHaveText('Reload required')
  await expect(more).toHaveAttribute('aria-disabled', 'true')
  expect(
    await page.evaluate(() =>
      (document.activeElement as HTMLElement | null)?.classList.contains(
        'path-prefix-more',
      ),
    ),
  ).toBe(true)
  expect(prefixRequests).toHaveLength(2)
  expect(prefixRequests[1].searchParams.get('cursor')).toBe('CURSOR_PIN')
  expect(prefixRequests[1].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(prefixRequests[1].searchParams.get('prefix')).toBe('pin/')
  expect(
    prefixRequests.every(
      (request) => request.searchParams.get('snapshot_id') !== 'pin-B',
    ),
  ).toBe(true)
  expect(fallbackRequests).toEqual([])
  await page.waitForTimeout(150)
  // Once a 409 marks the pinned generation unavailable, further activation
  // makes zero requests and never falls back to pin-B/CURRENT.
  await page.keyboard.press('Enter')
  await page.waitForTimeout(150)
  expect(prefixRequests).toHaveLength(2)
  expect(fallbackRequests).toEqual([])

  // Opening an old pinned URL on the new generation shows unavailable,
  // renders no Load more control, and makes zero prefix requests.
  await page.goto(
    `./?q=pin/&mode=path-prefix&snapshot_id=${SNAPSHOT}`,
  )
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('.snapshot-unavailable')).toContainText(
    `Pinned snapshot ${SNAPSHOT} is unavailable`,
  )
  await expect(page.locator('.path-prefix-hit')).toHaveCount(0)
  await expect(page.locator('.path-prefix-more')).toHaveCount(0)
  await expect(page.locator('.path-prefix-end')).toHaveCount(0)
  await page.waitForTimeout(100)
  expect(prefixRequests).toHaveLength(2)
  expect(fallbackRequests).toEqual([])
})

test('path prefix invalidation removes stale Load more and more-available meta on empty-draft mode switches and recovers after resubmit', async ({
  page,
}) => {
  const requests: URL[] = []
  await installMocks(page, {
    filePathPrefixCapability: true,
    filePathPrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const cursor = url.searchParams.get('cursor')
      if (cursor === null) {
        return {
          json: pathPrefixResponse(
            snapshot,
            prefix,
            ['paged/first.c', 'paged/second.c'],
            'CURSOR_INVALIDATE',
          ),
        }
      }
      if (cursor === 'CURSOR_INVALIDATE') {
        return {
          json: pathPrefixResponse(
            snapshot,
            prefix,
            ['paged/third.c'],
            null,
          ),
        }
      }
      return {
        status: 400,
        json: { error: 'unexpected cursor', code: 'invalid_cursor' },
      }
    },
  })
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (
      url.pathname.replace(/^\/openxref/, '') === '/api/v1/files/prefix'
    ) {
      requests.push(url)
    }
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  await input.focus()
  await input.fill('paged/')
  await input.press('Enter')
  const rows = page.locator('.path-prefix-hit .tx')
  await expect(rows).toHaveText(['paged/first.c', 'paged/second.c'])
  await expect(page.locator('.path-prefix-more')).toBeVisible()
  await expect(page.locator('.meta')).toContainText('more available')
  expect(requests).toHaveLength(1)

  // Clearing the draft and switching mode does not replace the old results
  // DOM; invalidation itself must retire the Load more control and hint.
  await input.fill('')
  await page.selectOption('#search-mode', 'full')
  await expect(page.locator('.path-prefix-more')).toHaveCount(0)
  await expect(page.locator('.path-prefix-end')).toHaveCount(0)
  const inactive = page.locator('.path-prefix-inactive')
  await expect(inactive).toBeVisible()
  await expect(inactive).toContainText('no longer active for Load more')
  await expect(inactive).toContainText('Submit a new Path prefix search')
  await expect(rows).toHaveText(['paged/first.c', 'paged/second.c'])
  await expect(page.locator('#results button')).toHaveCount(2)
  await expect(page.locator('.meta')).toContainText('Path prefix · 2 files')
  await expect(page.locator('.meta')).toContainText('search inactive')
  await expect(page.locator('.meta')).not.toContainText('more available')
  expect(await page.locator('#results').innerText()).not.toContain('Loading…')
  expect(await page.locator('#results').innerText()).not.toContain(
    'more available',
  )
  expect(requests).toHaveLength(1)

  // Switching back with an empty draft keeps the control retired; there is
  // no clickable-but-silent button left behind.
  await page.selectOption('#search-mode', 'path-prefix')
  await expect(page.locator('.path-prefix-more')).toHaveCount(0)
  await expect(inactive).toBeVisible()
  await expect(page.locator('.meta')).not.toContainText('more available')
  await page.waitForTimeout(100)
  expect(requests).toHaveLength(1)

  // A fresh explicit submit restores a working continuation and clears the
  // inactive notice.
  await input.focus()
  await input.fill('paged/')
  await input.press('Enter')
  await expect(rows).toHaveText(['paged/first.c', 'paged/second.c'])
  await expect(page.locator('.path-prefix-more')).toBeVisible()
  await expect(page.locator('.path-prefix-more')).toHaveText('Load more')
  await expect(page.locator('.path-prefix-inactive')).toHaveCount(0)
  await expect(page.locator('.meta')).toContainText('more available')
  expect(requests).toHaveLength(2)
  await page.locator('.path-prefix-more').click()
  await expect(rows).toHaveText([
    'paged/first.c',
    'paged/second.c',
    'paged/third.c',
  ])
  await expect(page.locator('.path-prefix-end')).toBeVisible()
  expect(requests).toHaveLength(3)
})

test('path prefix invalidation during in-flight Load more clears Loading, hands focus to inactive status, and drops late pages across mode, file, directory and history changes', async ({
  page,
}) => {
  let holdCursor: string | null = null
  let releaseHold: () => void = () => {}
  let heldPromise: Promise<void> = Promise.resolve()
  let markHeld: (() => void) | null = null
  const armHold = (cursor: string) => {
    holdCursor = cursor
    heldPromise = new Promise<void>((resolve) => {
      releaseHold = resolve
    })
    return new Promise<void>((resolve) => {
      markHeld = resolve
    })
  }
  await installMocks(page, { filePathPrefixCapability: true })
  await page.route('**/api/v1/files/prefix**', async (route) => {
    const url = new URL(route.request().url())
    const prefix = url.searchParams.get('prefix') ?? ''
    const snapshot = url.searchParams.get('snapshot_id') ?? SNAPSHOT
    const cursor = url.searchParams.get('cursor')
    if (cursor && cursor === holdCursor) {
      holdCursor = null
      const gate = heldPromise
      const mark = markHeld
      markHeld = null
      mark?.()
      await gate
      await route.fulfill({
        json: pathPrefixResponse(
          snapshot,
          prefix,
          [`${prefix}late.c`],
          null,
        ),
      })
      return
    }
    if (cursor === null) {
      await route.fulfill({
        json: pathPrefixResponse(
          snapshot,
          prefix,
          [`${prefix}one.c`, `${prefix}two.c`],
          `CUR:${prefix}`,
        ),
      })
      return
    }
    if (cursor === `CUR:${prefix}`) {
      await route.fulfill({
        json: pathPrefixResponse(
          snapshot,
          prefix,
          [`${prefix}three.c`],
          null,
        ),
      })
      return
    }
    await route.fulfill({
      status: 400,
      json: { error: 'unexpected cursor', code: 'invalid_cursor' },
    })
  })
  const requests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (
      url.pathname.replace(/^\/openxref/, '') === '/api/v1/files/prefix'
    ) {
      requests.push(url)
    }
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  const rows = page.locator('.path-prefix-hit .tx')
  const more = page.locator('.path-prefix-more')
  await input.focus()
  await input.fill('paged/')
  await input.press('Enter')
  await expect(rows).toHaveText(['paged/one.c', 'paged/two.c'])
  await expect(more).toBeVisible()
  expect(requests).toHaveLength(1)

  // 1) In-flight Load more + empty-draft mode change: remove the Loading
  // button, keep focus in the results status (not <body>), update meta, and
  // drop the late page.
  let wait = armHold('CUR:paged/')
  await more.focus()
  await page.keyboard.press('Enter')
  await wait
  await expect(more).toHaveText('Loading…')
  await expect(more).toHaveAttribute('aria-busy', 'true')
  await expect(more).toHaveAttribute('aria-disabled', 'true')
  await page.evaluate(() => {
    const search = document.getElementById('search') as HTMLInputElement
    search.value = ''
    const select = document.getElementById('search-mode') as HTMLSelectElement
    select.value = 'full'
    select.dispatchEvent(new Event('change', { bubbles: true }))
  })
  await expect(page.locator('.path-prefix-more')).toHaveCount(0)
  await expect(page.locator('.path-prefix-inactive')).toBeVisible()
  await expect(page.locator('.path-prefix-inactive')).toContainText(
    'no longer active for Load more',
  )
  await expect(page.locator('.meta')).toContainText('search inactive')
  await expect(page.locator('.meta')).not.toContainText('more available')
  await expect(rows).toHaveText(['paged/one.c', 'paged/two.c'])
  expect(await page.locator('#results').innerText()).not.toContain('Loading…')
  expect(
    await page.evaluate(() => {
      const active = document.activeElement as HTMLElement | null
      return {
        isBody: active === document.body,
        isInactive: active?.classList.contains('path-prefix-inactive') ?? false,
      }
    }),
  ).toEqual({ isBody: false, isInactive: true })
  expect(requests).toHaveLength(2)
  releaseHold()
  await page.waitForTimeout(120)
  await expect(rows).toHaveText(['paged/one.c', 'paged/two.c'])
  await expect(page.locator('.path-prefix-inactive')).toBeVisible()
  expect(requests).toHaveLength(2)

  // Re-submit recovers and a fresh continuation works.
  await page.selectOption('#search-mode', 'path-prefix')
  await input.focus()
  await input.fill('paged/')
  await input.press('Enter')
  await expect(rows).toHaveText(['paged/one.c', 'paged/two.c'])
  await expect(more).toBeVisible()
  await expect(page.locator('.path-prefix-inactive')).toHaveCount(0)
  await expect(page.locator('.meta')).toContainText('more available')
  expect(requests).toHaveLength(3)
  await more.click()
  await expect(rows).toHaveText(['paged/one.c', 'paged/two.c', 'paged/three.c'])
  await expect(page.locator('.path-prefix-end')).toBeVisible()
  expect(requests).toHaveLength(4)

  // 2) In-flight Load more + opening a file: no permanent Loading button or
  // stale append after the file view owns the screen.
  await input.fill('paged/')
  await input.press('Enter')
  await expect(rows).toHaveText(['paged/one.c', 'paged/two.c'])
  wait = armHold('CUR:paged/')
  await more.focus()
  await page.keyboard.press('Enter')
  await wait
  await expect(more).toHaveText('Loading…')
  await page.locator('.tree-file', { hasText: 'README.md' }).click()
  await expect(page.locator('#filebar')).toContainText('README.md')
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#results')).toBeHidden()
  await expect(page.locator('.path-prefix-more')).toHaveCount(0)
  await expect(page.locator('.path-prefix-inactive')).toHaveCount(1)
  expect(await page.locator('#results').innerText()).not.toContain('Loading…')
  releaseHold()
  await page.waitForTimeout(120)
  await expect(page.locator('#filebar')).toContainText('README.md')
  await expect(page.locator('.path-prefix-hit')).toHaveCount(2)
  expect(new URL(page.url()).searchParams.get('path')).toBe('README.md')

  // 3) Directory view reached via history while continuation is in flight:
  // no stale path-prefix control or Loading state left in the directory view.
  await page
    .locator('#filebar .file-link', { hasText: 'README.md' })
    .click()
  await expect(page.locator('.dir-row').first()).toBeVisible()
  expect(new URL(page.url()).searchParams.has('dir')).toBe(true)
  await input.focus()
  await input.fill('paged/')
  await input.press('Enter')
  await expect(rows).toHaveText(['paged/one.c', 'paged/two.c'])
  wait = armHold('CUR:paged/')
  await more.focus()
  await page.keyboard.press('Enter')
  await wait
  await expect(more).toHaveText('Loading…')
  await page.goBack()
  await expect(page.locator('.dir-row').first()).toBeVisible()
  await expect(page.locator('.path-prefix-more')).toHaveCount(0)
  await expect(page.locator('.path-prefix-hit')).toHaveCount(0)
  expect(await page.locator('#results').innerText()).not.toContain('Loading…')
  releaseHold()
  await page.waitForTimeout(120)
  await expect(page.locator('.dir-row').first()).toBeVisible()
  expect(new URL(page.url()).searchParams.has('dir')).toBe(true)

  // 4) In-flight Load more + history Back/Forward: restored views render a
  // fresh first page with a normal Load more button, never Loading… or a late
  // appended page.
  await page.goto(
    `./?q=${encodeURIComponent('histA/')}&mode=path-prefix&snapshot_id=${SNAPSHOT}`,
  )
  await expect(rows).toHaveText(['histA/one.c', 'histA/two.c'])
  await input.fill('histB/')
  await input.press('Enter')
  await expect(rows).toHaveText(['histB/one.c', 'histB/two.c'])
  wait = armHold('CUR:histB/')
  await more.focus()
  await page.keyboard.press('Enter')
  await wait
  await expect(more).toHaveText('Loading…')
  await page.goBack()
  await expect(rows).toHaveText(['histA/one.c', 'histA/two.c'])
  await expect(more).toBeVisible()
  await expect(more).toHaveText('Load more')
  await expect(more).toHaveAttribute('aria-disabled', 'false')
  await expect(more).toHaveAttribute('aria-busy', 'false')
  await expect(page.locator('.path-prefix-inactive')).toHaveCount(0)
  expect(await page.locator('#results').innerText()).not.toContain('Loading…')
  releaseHold()
  await page.waitForTimeout(120)
  await expect(rows).toHaveText(['histA/one.c', 'histA/two.c'])
  await expect(more).toHaveText('Load more')
  await expect(more).toHaveAttribute('aria-disabled', 'false')
  expect(await page.locator('#results').innerText()).not.toContain('Loading…')
})

test('path prefix first-page response is dropped after switching away or back with an empty draft and only explicit resubmit revives results', async ({
  page,
}) => {
  let holdArmed = false
  let releaseGate: () => void = () => {}
  let gate: Promise<void> = Promise.resolve()
  let markHeld: (() => void) | null = null
  const armHold = () => {
    holdArmed = true
    gate = new Promise<void>((resolve) => {
      releaseGate = resolve
    })
    return new Promise<void>((resolve) => {
      markHeld = resolve
    })
  }
  const prefixRequests: URL[] = []
  const fallbackRequests: string[] = []
  await installMocks(page, { filePathPrefixCapability: true })
  await page.route('**/api/v1/files/prefix**', async (route) => {
    const url = new URL(route.request().url())
    const prefix = url.searchParams.get('prefix') ?? ''
    const snapshot = url.searchParams.get('snapshot_id') ?? SNAPSHOT
    const cursor = url.searchParams.get('cursor')
    if (cursor === null && holdArmed) {
      holdArmed = false
      const waitGate = gate
      const mark = markHeld
      markHeld = null
      mark?.()
      await waitGate
      await route.fulfill({
        json: pathPrefixResponse(
          snapshot,
          prefix,
          [`${prefix}one.c`, `${prefix}two.c`],
          'CURSOR_STALE_FIRST',
        ),
      })
      return
    }
    if (cursor === null) {
      await route.fulfill({
        json: pathPrefixResponse(
          snapshot,
          prefix,
          [`${prefix}one.c`, `${prefix}two.c`],
          'CURSOR_FRESH',
        ),
      })
      return
    }
    if (cursor === 'CURSOR_FRESH' || cursor === 'CURSOR_STALE_FIRST') {
      await route.fulfill({
        json: pathPrefixResponse(snapshot, prefix, [`${prefix}three.c`], null),
      })
      return
    }
    await route.fulfill({
      status: 400,
      json: { error: 'unexpected cursor', code: 'invalid_cursor' },
    })
  })
  page.on('request', (request) => {
    const url = new URL(request.url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/files/prefix') prefixRequests.push(url)
    if (
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files/basename' ||
      pathname === '/api/v1/files/basename-prefix'
    ) {
      fallbackRequests.push(pathname)
    }
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  const inactive = page.locator('.path-prefix-inactive')
  const rows = page.locator('.path-prefix-hit .tx')
  await input.focus()

  // 1) Release the first-page response after switching away (empty draft).
  let wait = armHold()
  await input.fill('slow/')
  await input.press('Enter')
  await wait
  await expect(page.locator('.loading')).toContainText('Searching…')
  await expect(page.locator('.path-prefix-hit')).toHaveCount(0)
  await expect(page.locator('.path-prefix-more')).toHaveCount(0)
  expect(prefixRequests).toHaveLength(1)
  await input.fill('')
  await page.selectOption('#search-mode', 'full')
  await expect(page.locator('.loading')).toHaveCount(0)
  expect(await page.locator('#results').innerText()).not.toContain('Searching…')
  await expect(inactive).toBeVisible()
  await expect(inactive).toContainText(
    'This Path prefix search is no longer active',
  )
  await expect(inactive).toContainText('Submit a new Path prefix search')
  await expect(page.locator('.path-prefix-hit')).toHaveCount(0)
  await expect(page.locator('.path-prefix-more')).toHaveCount(0)
  releaseGate()
  await page.waitForTimeout(150)
  await expect(page.locator('.path-prefix-hit')).toHaveCount(0)
  await expect(page.locator('.path-prefix-more')).toHaveCount(0)
  await expect(page.locator('.meta')).toHaveCount(0)
  await expect(inactive).toBeVisible()
  expect(prefixRequests).toHaveLength(1)
  expect(fallbackRequests).toEqual([])

  // 2) Switch out and back to Path prefix with an empty draft before releasing:
  // the old response must not revive the results or create a Load more session.
  await page.selectOption('#search-mode', 'path-prefix')
  await expect(inactive).toBeVisible()
  await expect(page.locator('.path-prefix-more')).toHaveCount(0)
  wait = armHold()
  await input.focus()
  await input.fill('second/')
  await input.press('Enter')
  await wait
  await expect(page.locator('.loading')).toContainText('Searching…')
  expect(prefixRequests).toHaveLength(2)
  await input.fill('')
  await page.selectOption('#search-mode', 'full')
  await page.selectOption('#search-mode', 'path-prefix')
  await expect(page.locator('.loading')).toHaveCount(0)
  await expect(inactive).toBeVisible()
  await expect(page.locator('.path-prefix-more')).toHaveCount(0)
  releaseGate()
  await page.waitForTimeout(150)
  await expect(page.locator('.path-prefix-hit')).toHaveCount(0)
  await expect(page.locator('.path-prefix-more')).toHaveCount(0)
  await expect(page.locator('.meta')).toHaveCount(0)
  await expect(inactive).toBeVisible()
  expect(prefixRequests).toHaveLength(2)
  expect(fallbackRequests).toEqual([])

  // 3) Only an explicit resubmit restores rows and a working Load more.
  await input.focus()
  await input.fill('fresh/')
  await input.press('Enter')
  await expect(rows).toHaveText(['fresh/one.c', 'fresh/two.c'])
  await expect(inactive).toHaveCount(0)
  await expect(page.locator('.path-prefix-more')).toBeVisible()
  expect(prefixRequests).toHaveLength(3)
  await page.locator('.path-prefix-more').click()
  await expect(rows).toHaveText([
    'fresh/one.c',
    'fresh/two.c',
    'fresh/three.c',
  ])
  await expect(page.locator('.path-prefix-end')).toBeVisible()
  expect(prefixRequests).toHaveLength(4)
  const url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('fresh/')
  expect(url.searchParams.get('mode')).toBe('path-prefix')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
})

test('path prefix first-page invalidation does not cancel an unrelated in-flight Full search', async ({
  page,
}) => {
  let releaseSearch!: () => void
  const searchGate = new Promise<void>((resolve) => {
    releaseSearch = resolve
  })
  let markStarted!: () => void
  const started = new Promise<void>((resolve) => {
    markStarted = resolve
  })
  const prefixRequests: string[] = []
  await installMocks(page, { filePathPrefixCapability: true })
  await page.route('**/api/v1/search**', async (route) => {
    markStarted()
    await searchGate
    await route.fulfill({
      json: {
        snapshot_id: SNAPSHOT,
        hits: [hit('src/slow.c', 0, 0, 'slow full hit')],
        next_offset: null,
        complete: true,
        truncated: false,
        candidate_files: 1,
        scanned_files: 1,
        full_scan: false,
      },
    })
  })
  page.on('request', (request) => {
    const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/files/prefix') prefixRequests.push(pathname)
  })
  await openApp(page)
  const input = page.locator('#search')
  await input.focus()
  await input.fill('panic')
  await input.press('Enter')
  await started
  await expect(page.locator('.loading')).toContainText('Searching…')
  await input.fill('')
  await page.selectOption('#search-mode', 'path-prefix')
  await expect(page.locator('.loading')).toContainText('Searching…')
  expect(prefixRequests).toEqual([])
  releaseSearch()
  await expect(page.locator('.hit .tx')).toContainText('slow full hit')
  await expect(page.locator('.path-prefix-hit')).toHaveCount(0)
  await expect(page.locator('.path-prefix-inactive')).toHaveCount(0)
  expect(prefixRequests).toEqual([])
})

test('path prefix suggestions debounce, encode literal prefix with limit=8, preserve #74 order and have no side effects', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  const mixPaths = [
    'mix/!+%_.c',
    'mix/a b%_+c.c',
    'mix/dup.c',
    'mix/sub/dup.c',
    'mix/z%_.c',
    'mix/~plus+%_.c',
    'mix/中文 空格+%_1.c',
    'mix/中文 空格+%_2.c',
  ]
  const padded = '  A b%_+中文  '
  const paddedPaths = ['zh/中文 空格+%_字面.c', 'lit/100%_+literal.c']
  await installMocks(page, {
    filePathPrefixCapability: true,
    filePathPrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (url.searchParams.get('limit') === '8') {
        if (prefix === 'mix/') {
          return {
            json: {
              ...pathPrefixResponse(
                snapshot,
                prefix,
                mixPaths,
                'SUGGESTION_SECRET_CURSOR',
              ),
              files: pathPrefixResponse(snapshot, prefix, mixPaths).files.map(
                (file, index) => ({
                  ...file,
                  file_id: 777 + index,
                }),
              ),
            },
          }
        }
        if (prefix === padded) {
          return {
            json: {
              ...pathPrefixResponse(snapshot, prefix, paddedPaths),
              work: { token: 'HIDDEN_SUGGESTION_WORK' },
            },
          }
        }
        return { json: pathPrefixResponse(snapshot, prefix, []) }
      }
      return { json: pathPrefixResponse(snapshot, prefix, []) }
    },
  })
  const req = recordPathPrefixRequests(page)
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  await input.focus()
  const beforeUrl = page.url()
  const beforeHistory = await page.evaluate(() => history.length)
  const beforeStats = await page.locator('#stats').innerText()

  // Continuous typing within one debounce pause sends at most one request.
  await input.fill('m')
  await input.fill('mi')
  await input.fill('mix/')
  await page.clock.runFor(249)
  expect(req.suggestions).toHaveLength(0)
  await page.clock.runFor(1)
  await expect.poll(() => req.suggestions.length).toBe(1)
  await page.clock.runFor(900)
  expect(req.suggestions).toHaveLength(1)
  const first = req.suggestions[0]
  expect([...first.searchParams.keys()].sort()).toEqual([
    'limit',
    'prefix',
    'snapshot_id',
  ])
  expect(first.searchParams.get('limit')).toBe('8')
  expect(first.searchParams.get('prefix')).toBe('mix/')
  expect(first.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(first.searchParams.has('cursor')).toBe(false)
  expect(first.searchParams.has('after')).toBe(false)
  expect(first.searchParams.has('path')).toBe(false)
  expect(first.searchParams.has('offset')).toBe(false)
  expect(first.toString()).toContain(`prefix=${encodeURIComponent('mix/')}`)
  expect((first.toString().match(/prefix=/g) ?? []).length).toBe(1)
  const list = page.locator('#path-prefix-suggestions')
  await expect(list).toBeVisible()
  await expect(page.locator('.path-prefix-suggestion .tx')).toHaveText(
    mixPaths,
  )
  await expect(page.locator('#search')).toHaveAttribute(
    'aria-expanded',
    'true',
  )
  const suggestionText = await list.innerText()
  expect(suggestionText).not.toContain('SUGGESTION_SECRET_CURSOR')
  expect(suggestionText).not.toContain('777')
  expect(suggestionText).not.toContain('HIDDEN_SUGGESTION_WORK')
  expect(suggestionText).not.toContain('metadata_rows_read')
  expect(suggestionText).not.toContain('binary_search_probes')
  // next_cursor on a limit=8 suggestion response is ignored: no auto Load more
  // or continuation request, and the cursor value is never displayed.
  expect(req.all).toHaveLength(1)

  // Literal prefix bytes (spaces, case, +%_, CJK) are sent once via
  // encodeURIComponent without trim, slash completion or Unicode normalization.
  await input.fill(padded)
  await page.clock.runFor(249)
  expect(req.suggestions).toHaveLength(1)
  await page.clock.runFor(1)
  await expect.poll(() => req.suggestions.length).toBe(2)
  const second = req.suggestions[1]
  expect([...second.searchParams.keys()].sort()).toEqual([
    'limit',
    'prefix',
    'snapshot_id',
  ])
  expect(second.searchParams.get('limit')).toBe('8')
  expect(second.searchParams.get('prefix')).toBe(padded)
  expect(second.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(second.searchParams.has('cursor')).toBe(false)
  expect(second.toString()).toContain(`prefix=${encodeURIComponent(padded)}`)
  expect((second.toString().match(/prefix=/g) ?? []).length).toBe(1)
  await expect(page.locator('.path-prefix-suggestion .tx')).toHaveText(
    paddedPaths,
  )

  // Suggestions are passive: no URL/history/results/stats side effects.
  expect(page.url()).toBe(beforeUrl)
  expect(await page.evaluate(() => history.length)).toBe(beforeHistory)
  expect(await page.locator('#stats').innerText()).toBe(beforeStats)
  await expect(page.locator('#welcome')).toBeVisible()
  await expect(page.locator('#results')).toBeHidden()
  await expect(page.locator('#filebar')).toBeHidden()
  expect(req.explicit).toHaveLength(0)
  expect(req.continuations).toHaveLength(0)

  await input.press('Escape')
  await expect(list).toBeHidden()
  await expect(input).toHaveValue(padded)
  await expect(input).toBeFocused()
  expect(page.url()).toBe(beforeUrl)
  expect(req.explicit).toHaveLength(0)
})

test('path prefix suggestions reject invalid and overlong prefixes and unavailable pins without requests', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  await installMocks(page, {
    filePathPrefixCapability: true,
    filePathPrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      return {
        json: pathPrefixResponse(snapshot, prefix, [`p/${prefix}file.c`]),
      }
    },
  })
  const req = recordPathPrefixRequests(page)
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  await input.focus()
  const dispatchInput = async (value: string) => {
    await input.evaluate(
      (el, raw) => {
        const field = el as HTMLInputElement
        field.focus()
        field.value = raw
        field.dispatchEvent(
          new InputEvent('input', {
            bubbles: true,
            inputType: 'insertText',
            data: raw,
            isComposing: false,
          }),
        )
      },
      value,
    )
  }
  for (const value of ['', 'x'.repeat(4097), '中'.repeat(1366)]) {
    await dispatchInput(value)
    await page.clock.runFor(1000)
    expect(req.suggestions, JSON.stringify(value.slice(0, 12))).toHaveLength(0)
    await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
  }

  // The exact 4096 UTF-8 byte boundary and slash/CJK/space/literal prefixes
  // are valid #74 prefixes and send limit=8 once encoded.
  const boundary = 'x'.repeat(4096)
  await dispatchInput(boundary)
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(1)
  expect(req.suggestions[0].searchParams.get('prefix')).toBe(boundary)
  expect(req.suggestions[0].searchParams.get('limit')).toBe('8')
  const literal = '路径/中文 空格+%_'
  await dispatchInput(literal)
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(2)
  expect(req.suggestions[1].searchParams.get('prefix')).toBe(literal)
  await expect(page.locator('.path-prefix-suggestion .tx')).toHaveText(
    `p/${literal}file.c`,
  )
  expect(req.suggestions[1].searchParams.has('cursor')).toBe(false)

  // With a pinned snapshot unavailable at bootstrap there is no valid pin;
  // typing a valid prefix must not fall back to CURRENT or request anything.
  const beforeUnavailable = req.all.length
  await page.goto(
    `./?q=dup&mode=path-prefix&snapshot_id=${OLD_SNAPSHOT}`,
  )
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(input).toHaveValue('')
  await input.focus()
  await input.fill('fresh/')
  await page.clock.runFor(1000)
  expect(req.all).toHaveLength(beforeUnavailable)
  await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(
    OLD_SNAPSHOT,
  )
})

test('path prefix suggestions are gated by endpoints capability and deep links stay passive', async ({
  page,
}) => {
  await installMocks(page, {
    filePathPrefixCapability: false,
    fileBasenamePrefixCapability: true,
  })
  const requests: string[] = []
  page.on('request', (request) => {
    const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/files/prefix') requests.push(pathname)
  })
  await openApp(page)
  expect(
    await page.locator('#search-mode-path-prefix').evaluate(
      (el: HTMLOptionElement) => ({
        disabled: el.disabled,
        hidden: el.hidden,
      }),
    ),
  ).toEqual({ disabled: true, hidden: true })
  await page.goto(`./?q=mix/&mode=path-prefix&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('.path-prefix-unavailable')).toBeVisible()
  await expect(page.locator('#search')).toHaveValue('mix/')
  await page.locator('#search').focus()
  await page.locator('#search').fill('more/')
  await page.waitForTimeout(500)
  expect(requests).toEqual([])
  await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
  await expect(page.locator('.path-prefix-suggestion')).toHaveCount(0)
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
})

test('path prefix suggestions stay disabled on a history-restored unavailable pinned snapshot and resume after forward, without deep-link auto suggestions', async ({
  page,
}) => {
  await installMocks(page, {
    filePathPrefixCapability: true,
    filePathPrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      return {
        json: pathPrefixResponse(snapshot, prefix, [`p/${prefix}file.c`]),
      }
    },
  })
  const req = recordPathPrefixRequests(page)
  await openApp(page)
  await page.selectOption('#search-mode', 'path-prefix')
  await page.evaluate((pinnedUrl) => {
    const currentPath = location.pathname
    history.pushState({}, '', pinnedUrl)
    history.pushState({}, '', currentPath)
  }, `./?q=old&mode=path-prefix&snapshot_id=${OLD_SNAPSHOT}`)
  const input = page.locator('#search')
  await page.goBack()
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('.snapshot-unavailable')).toContainText(
    `Pinned snapshot ${OLD_SNAPSHOT} is unavailable`,
  )
  await expect(input).toHaveValue('old')
  await expect(page.locator('#search-mode')).toHaveValue('path-prefix')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(
    OLD_SNAPSHOT,
  )
  const beforeBack = req.all.length
  await input.focus()
  await input.fill('only/')
  await page.waitForTimeout(500)
  expect(req.all).toHaveLength(beforeBack)
  expect(
    req.suggestions.filter(
      (url) => url.searchParams.get('snapshot_id') === SNAPSHOT,
    ),
  ).toHaveLength(0)
  await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()

  await page.goForward()
  await expect(page.locator('#stats')).toContainText('2 files')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBeNull()
  await page.selectOption('#search-mode', 'path-prefix')
  await input.focus()
  await input.fill('only/')
  await expect(page.locator('.path-prefix-suggestion .tx')).toHaveText(
    'p/only/file.c',
  )
  expect(req.suggestions).toHaveLength(1)
  expect(req.suggestions[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBeNull()

  // A deep link submits the explicit #98 search without opening suggestions;
  // Back/programmatic deep link restore never auto-requests suggestions.
  const beforeDeep = req.all.length
  await page.goto(
    `./?q=${encodeURIComponent('only/')}&mode=path-prefix&snapshot_id=${SNAPSHOT}`,
  )
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText(
    'p/only/file.c',
  )
  await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
  expect(req.all).toHaveLength(beforeDeep + 1)
  expect(req.explicit).toHaveLength(1)
  expect(req.explicit[0].searchParams.has('limit')).toBe(false)
  await page.waitForTimeout(400)
  expect(req.all).toHaveLength(beforeDeep + 1)
})

test('path prefix suggestions IME composition cancels pending and in-flight requests and ignores composition keys while searchImeComposing stays active', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  let releaseSlow!: () => void
  const slowGate = new Promise<void>((resolve) => {
    releaseSlow = resolve
  })
  let markSlowStarted!: () => void
  const slowStarted = new Promise<void>((resolve) => {
    markSlowStarted = resolve
  })
  await installMocks(page, {
    filePathPrefixCapability: true,
    filePathPrefixGate: (url) => {
      if (
        url.searchParams.get('limit') === '8' &&
        url.searchParams.get('prefix') === 'slow'
      ) {
        markSlowStarted()
        return slowGate
      }
      return Promise.resolve()
    },
    filePathPrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (url.searchParams.get('limit') === '8') {
        return {
          json: pathPrefixResponse(snapshot, prefix, [`p/${prefix}.c`]),
        }
      }
      return {
        json: pathPrefixResponse(snapshot, prefix, [
          `committed/${prefix}.c`,
        ]),
      }
    },
  })
  const req = recordPathPrefixRequests(page)
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  await input.focus()
  const rootUrl = page.url()

  // A pending debounce is canceled by compositionstart and never fires.
  await input.fill('pend')
  await page.clock.runFor(100)
  await input.dispatchEvent('compositionstart')
  await page.clock.runFor(1000)
  expect(req.all).toHaveLength(0)
  await expect(page.locator('#path-prefix-suggestions')).toBeHidden()

  // Input events during composition never schedule requests.
  await input.evaluate((el) => {
    const field = el as HTMLInputElement
    field.value = '中'
    field.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        isComposing: true,
        inputType: 'insertCompositionText',
        data: '中',
      }),
    )
  })
  await page.clock.runFor(1000)
  expect(req.all).toHaveLength(0)

  // IME candidate Enter/Arrow keys (isComposing or keyCode 229) never submit
  // or select anything.
  for (const init of [
    { key: 'Enter', code: 'Enter', keyCode: 229, isComposing: true },
    { key: 'ArrowDown', code: 'ArrowDown', keyCode: 229, isComposing: true },
    { key: 'Enter', code: 'Enter', keyCode: 229, isComposing: false },
  ]) {
    await input.evaluate((el, eventInit) => {
      const event = new KeyboardEvent('keydown', {
        key: eventInit.key,
        code: eventInit.code,
        bubbles: true,
        cancelable: true,
        isComposing: eventInit.isComposing,
      })
      Object.defineProperty(event, 'keyCode', { value: eventInit.keyCode })
      Object.defineProperty(event, 'which', { value: eventInit.keyCode })
      el.dispatchEvent(event)
    }, init)
  }
  await page.clock.runFor(500)
  expect(page.url()).toBe(rootUrl)
  expect(req.all).toHaveLength(0)
  await expect(page.locator('#path-prefix-suggestions')).toBeHidden()

  // compositionend + the browser input event coalesce into exactly one
  // request with the literal confirmed text and current fixed pin.
  await input.evaluate((el) => {
    const field = el as HTMLInputElement
    field.value = '中'
    field.dispatchEvent(
      new CompositionEvent('compositionend', { bubbles: true, data: '中' }),
    )
    field.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        isComposing: false,
        inputType: 'insertCompositionText',
        data: '中',
      }),
    )
  })
  await page.clock.runFor(249)
  expect(req.suggestions).toHaveLength(0)
  await page.clock.runFor(1)
  await expect.poll(() => req.suggestions.length).toBe(1)
  expect(req.suggestions[0].searchParams.get('prefix')).toBe('中')
  expect(req.suggestions[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(req.suggestions[0].searchParams.get('limit')).toBe('8')
  await expect(page.locator('.path-prefix-suggestion .tx')).toHaveText(
    'p/中.c',
  )
  await page.clock.runFor(500)
  expect(req.suggestions).toHaveLength(1)

  // Starting composition also invalidates an in-flight suggestion response.
  await input.fill('slow')
  await page.clock.runFor(250)
  await slowStarted
  await input.dispatchEvent('compositionstart')
  releaseSlow()
  await page.waitForTimeout(100)
  await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
  await expect(page.locator('.path-prefix-suggestion')).toHaveCount(0)
  expect(req.suggestions).toHaveLength(2)

  await input.evaluate((el) => {
    const field = el as HTMLInputElement
    field.value = 'done'
    field.dispatchEvent(
      new CompositionEvent('compositionend', { bubbles: true, data: 'done' }),
    )
    field.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        isComposing: false,
        inputType: 'insertCompositionText',
        data: 'done',
      }),
    )
  })
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(3)
  expect(req.suggestions[2].searchParams.get('prefix')).toBe('done')
  await expect(page.locator('.path-prefix-suggestion .tx')).toHaveText(
    'p/done.c',
  )

  // With maintained searchImeComposing=true (no compositionend yet), Enter
  // (isComposing=false/keyCode13) and ArrowDown (keyCode40) neither submit,
  // select suggestions, nor move focus into results.
  const press = async (key: string, code: string, keyCode: number) => {
    await input.evaluate(
      (el, init) => {
        const event = new KeyboardEvent('keydown', {
          key: init.key,
          code: init.code,
          bubbles: true,
          cancelable: true,
          isComposing: false,
        })
        Object.defineProperty(event, 'keyCode', { value: init.keyCode })
        Object.defineProperty(event, 'which', { value: init.keyCode })
        el.dispatchEvent(event)
      },
      { key, code, keyCode },
    )
  }
  await input.dispatchEvent('compositionstart')
  await input.evaluate((el) => {
    const field = el as HTMLInputElement
    field.value = 'zhong'
    field.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        isComposing: true,
        inputType: 'insertCompositionText',
        data: 'zhong',
      }),
    )
  })
  await press('Enter', 'Enter', 13)
  await press('ArrowDown', 'ArrowDown', 40)
  await page.clock.runFor(1000)
  expect(page.url()).toBe(rootUrl)
  expect(req.suggestions).toHaveLength(3)
  expect(req.explicit).toHaveLength(0)
  await expect(input).toBeFocused()
  await expect(page.locator('#welcome')).toBeVisible()
  await expect(page.locator('#path-prefix-suggestions')).toBeHidden()

  // compositionend restores suggestions (one request) and normal Enter still
  // performs the #98 two-parameter explicit submit.
  await input.evaluate((el) => {
    const field = el as HTMLInputElement
    field.dispatchEvent(
      new CompositionEvent('compositionend', {
        bubbles: true,
        data: 'zhong',
      }),
    )
    field.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        isComposing: false,
        inputType: 'insertCompositionText',
        data: 'zhong',
      }),
    )
  })
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(4)
  expect(req.suggestions[3].searchParams.get('prefix')).toBe('zhong')
  await expect(page.locator('.path-prefix-suggestion .tx')).toHaveText(
    'p/zhong.c',
  )
  await input.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText(
    'committed/zhong.c',
  )
  await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
  expect(req.explicit).toHaveLength(1)
  expect([...req.explicit[0].searchParams.keys()].sort()).toEqual([
    'prefix',
    'snapshot_id',
  ])
  expect(req.explicit[0].searchParams.has('limit')).toBe(false)
  const submittedUrl = new URL(page.url())
  expect(submittedUrl.searchParams.get('q')).toBe('zhong')
  expect(submittedUrl.searchParams.get('mode')).toBe('path-prefix')
  expect(submittedUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
})

test('path prefix suggestions keyboard selection, click, plain Enter, Tab and Esc semantics', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  await installMocks(page, {
    filePathPrefixCapability: true,
    filePathPrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (url.searchParams.get('limit') === '8') {
        return {
          json: pathPrefixResponse(snapshot, prefix, [
            'z/dup.c',
            'a/dup.c',
            'b/dup.c',
          ]),
        }
      }
      return {
        json: pathPrefixResponse(snapshot, prefix, [`explicit/${prefix}.c`]),
      }
    },
  })
  const req = recordPathPrefixRequests(page)
  const fileRequests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/file') {
      fileRequests.push(url)
    }
  })
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  await input.focus()
  await input.fill('dup')
  await page.clock.runFor(250)
  await expect(page.locator('.path-prefix-suggestion')).toHaveCount(3)
  const beforeUrl = page.url()

  // Arrow keys move active selection without submitting or changing URL.
  await input.press('ArrowDown')
  await expect(page.locator('.path-prefix-suggestion').nth(0)).toHaveClass(
    /active/,
  )
  await expect(
    page.locator('.path-prefix-suggestion').nth(0),
  ).toHaveAttribute('aria-selected', 'true')
  await input.press('ArrowDown')
  await expect(page.locator('.path-prefix-suggestion').nth(1)).toHaveClass(
    /active/,
  )
  await input.press('ArrowUp')
  await expect(page.locator('.path-prefix-suggestion').nth(0)).toHaveClass(
    /active/,
  )
  expect(page.url()).toBe(beforeUrl)
  expect(req.explicit).toHaveLength(0)
  expect(fileRequests).toHaveLength(0)

  // Enter on the actively selected suggestion opens that file with the
  // suggestion response's fixed pin.
  await input.press('Enter')
  await expect(page.locator('#filebar')).toContainText('z/dup.c')
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
  expect(fileRequests).toHaveLength(1)
  expect(fileRequests[0].searchParams.get('path')).toBe('z/dup.c')
  expect(fileRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page.url()).searchParams.get('path')).toBe('z/dup.c')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(req.explicit).toHaveLength(0)

  // Plain Enter with no active suggestion still performs #98 explicit submit
  // (snapshot_id + prefix only, no limit/cursor).
  await input.focus()
  await input.fill('')
  await input.fill('dup')
  await page.clock.runFor(250)
  await expect(page.locator('.path-prefix-suggestion')).toHaveCount(3)
  await input.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText(
    'explicit/dup.c',
  )
  await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
  expect(req.explicit).toHaveLength(1)
  expect([...req.explicit[0].searchParams.keys()].sort()).toEqual([
    'prefix',
    'snapshot_id',
  ])
  expect(req.explicit[0].searchParams.has('limit')).toBe(false)
  expect(req.explicit[0].searchParams.has('cursor')).toBe(false)
  const explicitUrl = new URL(page.url())
  expect(explicitUrl.searchParams.get('q')).toBe('dup')
  expect(explicitUrl.searchParams.get('mode')).toBe('path-prefix')
  expect(explicitUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // Tab is not intercepted: it does not select/submit and moves focus.
  await input.focus()
  await input.fill('')
  await input.fill('dup')
  await page.clock.runFor(250)
  await expect(page.locator('.path-prefix-suggestion')).toHaveCount(3)
  const explicitBeforeTab = req.explicit.length
  const fileBeforeTab = fileRequests.length
  const urlBeforeTab = page.url()
  await input.press('Tab')
  await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
  expect(await page.evaluate(() => document.activeElement?.id)).not.toBe(
    'search',
  )
  expect(page.url()).toBe(urlBeforeTab)
  expect(req.explicit).toHaveLength(explicitBeforeTab)
  expect(fileRequests).toHaveLength(fileBeforeTab)

  // Esc closes suggestions without submitting or clearing the draft.
  await input.focus()
  await input.fill('')
  await input.fill('dup')
  await page.clock.runFor(250)
  await expect(page.locator('.path-prefix-suggestion')).toHaveCount(3)
  const urlBeforeEsc = page.url()
  await input.press('Escape')
  await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
  await expect(input).toHaveValue('dup')
  await expect(input).toBeFocused()
  expect(page.url()).toBe(urlBeforeEsc)
  expect(req.explicit).toHaveLength(explicitBeforeTab)
  expect(fileRequests).toHaveLength(fileBeforeTab)

  // Clicking a suggestion opens that row with the response pin and does not
  // trigger an explicit search.
  await input.focus()
  await input.fill('')
  await input.fill('dup')
  await page.clock.runFor(250)
  await expect(page.locator('.path-prefix-suggestion')).toHaveCount(3)
  const urlBeforeClick = page.url()
  await page.locator('.path-prefix-suggestion').nth(2).click()
  await expect(page.locator('#filebar')).toContainText('b/dup.c')
  await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
  expect(fileRequests.at(-1)!.searchParams.get('path')).toBe('b/dup.c')
  expect(fileRequests.at(-1)!.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page.url()).searchParams.get('path')).toBe('b/dup.c')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(req.explicit).toHaveLength(explicitBeforeTab)
  expect(urlBeforeClick).not.toBe(page.url())
})

test('path prefix suggestions do not replace committed #99 prefix, cursor, appended rows or button state', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  await installMocks(page, {
    filePathPrefixCapability: true,
    filePathPrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const cursor = url.searchParams.get('cursor')
      if (url.searchParams.get('limit') === '8') {
        return {
          json: pathPrefixResponse(snapshot, prefix, [`sugg/${prefix}.c`]),
        }
      }
      if (prefix === 'paged/') {
        if (cursor === null) {
          return {
            json: pathPrefixResponse(
              snapshot,
              prefix,
              ['paged/one.c', 'paged/two.c'],
              'CURSOR_ONE',
            ),
          }
        }
        if (cursor === 'CURSOR_ONE') {
          return {
            json: pathPrefixResponse(
              snapshot,
              prefix,
              ['paged/three.c', 'paged/four.c'],
              'CURSOR_TWO',
            ),
          }
        }
        if (cursor === 'CURSOR_TWO') {
          return {
            json: pathPrefixResponse(
              snapshot,
              prefix,
              ['paged/five.c'],
              null,
            ),
          }
        }
      }
      return { json: pathPrefixResponse(snapshot, prefix, []) }
    },
  })
  const req = recordPathPrefixRequests(page)
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  const rows = page.locator('.path-prefix-hit .tx')
  const more = page.locator('.path-prefix-more')
  await input.focus()
  await input.fill('paged/')
  await input.press('Enter')
  await expect(rows).toHaveText(['paged/one.c', 'paged/two.c'])
  await expect(more).toBeVisible()
  await expect(page.locator('.meta')).toContainText('Path prefix · 2 files')
  const committedUrl = page.url()
  const committedHistory = await page.evaluate(() => history.length)
  expect(req.explicit).toHaveLength(1)
  expect(req.suggestions).toHaveLength(0)

  // Typing a draft while committed rows are visible shows suggestions but
  // does not change the committed list, URL/history or continuation state.
  await input.focus()
  await input.fill('paged/d')
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(1)
  await expect(page.locator('.path-prefix-suggestion .tx')).toHaveText(
    'sugg/paged/d.c',
  )
  await expect(rows).toHaveText(['paged/one.c', 'paged/two.c'])
  await expect(page.locator('.meta')).toContainText('Path prefix · 2 files')
  await expect(page.locator('.meta')).toContainText('more available')
  await expect(more).toBeVisible()
  expect(page.url()).toBe(committedUrl)
  expect(await page.evaluate(() => history.length)).toBe(committedHistory)

  // Esc closes suggestions and leaves committed state untouched.
  await input.press('Escape')
  await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
  await expect(rows).toHaveText(['paged/one.c', 'paged/two.c'])

  // Load more still uses the first-page captured prefix and cursor, not the
  // draft suggestion text.
  await more.click()
  await expect(rows).toHaveText([
    'paged/one.c',
    'paged/two.c',
    'paged/three.c',
    'paged/four.c',
  ])
  expect(req.continuations).toHaveLength(1)
  expect([...req.continuations[0].searchParams.keys()].sort()).toEqual([
    'cursor',
    'prefix',
    'snapshot_id',
  ])
  expect(req.continuations[0].searchParams.get('prefix')).toBe('paged/')
  expect(req.continuations[0].searchParams.get('cursor')).toBe('CURSOR_ONE')
  expect(req.continuations[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  await expect(page.locator('.meta')).toContainText('Path prefix · 4 files')
  await expect(more).toBeVisible()

  // Suggestions displayed while appended rows exist do not disturb rows, the
  // meta, cursor or button; a further Load more still appends in order.
  await input.focus()
  await input.fill('other/draft')
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(2)
  await expect(page.locator('.path-prefix-suggestion .tx')).toHaveText(
    'sugg/other/draft.c',
  )
  await expect(rows).toHaveText([
    'paged/one.c',
    'paged/two.c',
    'paged/three.c',
    'paged/four.c',
  ])
  await expect(page.locator('.meta')).toContainText('Path prefix · 4 files')
  expect(page.url()).toBe(committedUrl)
  await more.focus()
  await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
  await more.click()
  await expect(rows).toHaveText([
    'paged/one.c',
    'paged/two.c',
    'paged/three.c',
    'paged/four.c',
    'paged/five.c',
  ])
  expect(req.continuations).toHaveLength(2)
  expect(req.continuations[1].searchParams.get('prefix')).toBe('paged/')
  expect(req.continuations[1].searchParams.get('cursor')).toBe('CURSOR_TWO')
  expect(req.continuations[1].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  await expect(more).toHaveCount(0)
  await expect(page.locator('.path-prefix-end')).toBeVisible()
  expect(await input.inputValue()).toBe('other/draft')
  expect(page.url()).toBe(committedUrl)
  expect(req.explicit).toHaveLength(1)
  expect(req.suggestions).toHaveLength(2)
})

test('path prefix suggestions empty, 409, wrong response pin and 500 have no side effects, fallback or retry', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  const fallbackRequests: string[] = []
  page.on('request', (request) => {
    const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
    if (
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files/basename' ||
      pathname === '/api/v1/files/basename-prefix'
    ) {
      fallbackRequests.push(pathname)
    }
  })
  await installMocks(page, {
    filePathPrefixCapability: true,
    filePathPrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const cursor = url.searchParams.get('cursor')
      if (url.searchParams.get('limit') === '8') {
        if (prefix === 'empty') {
          return { json: pathPrefixResponse(snapshot, prefix, []) }
        }
        if (prefix === 'conflict') {
          return {
            status: 409,
            json: { error: 'snapshot changed', code: 'snapshot_mismatch' },
          }
        }
        if (prefix === 'wrongpin') {
          return {
            json: pathPrefixResponse('other-snapshot', prefix, [
              'bad/wrongpin.c',
            ]),
          }
        }
        if (prefix === 'fail') {
          return {
            status: 500,
            json: { error: 'temporary suggestion failure', code: 'internal' },
          }
        }
        return {
          json: pathPrefixResponse(snapshot, prefix, [`sugg/${prefix}.c`]),
        }
      }
      if (cursor === null) {
        return {
          json: pathPrefixResponse(snapshot, prefix, ['result/seed.c'], 'CURSOR_KEEP'),
        }
      }
      if (cursor === 'CURSOR_KEEP') {
        return {
          json: pathPrefixResponse(snapshot, prefix, ['result/seed2.c'], null),
        }
      }
      return { json: pathPrefixResponse(snapshot, prefix, []) }
    },
  })
  const req = recordPathPrefixRequests(page)
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  await input.focus()
  await input.fill('seed/')
  await input.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText(
    'result/seed.c',
  )
  const committedUrl = page.url()
  const historyLength = await page.evaluate(() => history.length)
  const statsText = await page.locator('#stats').innerText()
  const more = page.locator('.path-prefix-more')
  await expect(more).toBeVisible()
  expect(req.explicit).toHaveLength(1)

  const assertCommittedUnchanged = async () => {
    await expect(page.locator('.path-prefix-hit .tx')).toHaveText(
      'result/seed.c',
    )
    await expect(page.locator('.path-prefix-more')).toBeVisible()
    expect(page.url()).toBe(committedUrl)
    expect(await page.evaluate(() => history.length)).toBe(historyLength)
    expect(await page.locator('#stats').innerText()).toBe(statsText)
    expect(fallbackRequests).toEqual([])
    await expect(input).toBeFocused()
  }
  const error = page.locator('.path-prefix-suggestion-error')

  await input.fill('empty')
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(1)
  await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
  await expect(page.locator('.path-prefix-suggestion')).toHaveCount(0)
  await expect(error).toHaveCount(0)
  await assertCommittedUnchanged()

  await input.fill('conflict')
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(2)
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toContainText('no snapshot fallback')
  await expect(page.locator('.path-prefix-suggestion')).toHaveCount(0)
  await page.clock.runFor(1000)
  expect(req.suggestions).toHaveLength(2)
  await assertCommittedUnchanged()

  await input.fill('wrongpin')
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(3)
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await page.clock.runFor(1000)
  expect(req.suggestions).toHaveLength(3)
  await assertCommittedUnchanged()

  await input.fill('fail')
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(4)
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-http-status', '500')
  await expect(error).toHaveAttribute('data-error-code', 'internal')
  await page.clock.runFor(1000)
  expect(req.suggestions).toHaveLength(4)
  await assertCommittedUnchanged()

  await input.fill('ok')
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(5)
  await expect(page.locator('.path-prefix-suggestion .tx')).toHaveText(
    'sugg/ok.c',
  )
  await expect(error).toHaveCount(0)
  await assertCommittedUnchanged()

  // #99 continuation remains healthy after suggestion errors.
  await more.click()
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
    'result/seed.c',
    'result/seed2.c',
  ])
  await expect(page.locator('.path-prefix-end')).toBeVisible()
  expect(req.continuations).toHaveLength(1)
  expect(req.continuations[0].searchParams.get('prefix')).toBe('seed/')
  expect(req.continuations[0].searchParams.get('cursor')).toBe('CURSOR_KEEP')
  expect(req.continuations[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  for (const sent of req.suggestions) {
    expect([...sent.searchParams.keys()].sort()).toEqual([
      'limit',
      'prefix',
      'snapshot_id',
    ])
    expect(sent.searchParams.has('cursor')).toBe(false)
  }
})

test('path prefix suggestions drop delayed out-of-order responses and retract on input, blur, mode, file and history changes', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  let releaseSlow!: () => void
  const slowGate = new Promise<void>((resolve) => {
    releaseSlow = resolve
  })
  let markSlowStarted!: () => void
  const slowStarted = new Promise<void>((resolve) => {
    markSlowStarted = resolve
  })
  let releaseBlur!: () => void
  const blurGate = new Promise<void>((resolve) => {
    releaseBlur = resolve
  })
  let markBlurStarted!: () => void
  const blurStarted = new Promise<void>((resolve) => {
    markBlurStarted = resolve
  })
  await installMocks(page, {
    filePathPrefixCapability: true,
    filePathPrefixGate: (url) => {
      if (url.searchParams.get('limit') === '8') {
        const prefix = url.searchParams.get('prefix')
        if (prefix === 'slow') {
          markSlowStarted()
          return slowGate
        }
        if (prefix === 'blurslow') {
          markBlurStarted()
          return blurGate
        }
      }
      return Promise.resolve()
    },
    filePathPrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      return {
        json: pathPrefixResponse(snapshot, prefix, [`p/${prefix}.c`]),
      }
    },
  })
  const req = recordPathPrefixRequests(page)
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  const list = page.locator('#path-prefix-suggestions')
  await input.focus()
  await input.fill('slow')
  await page.clock.runFor(250)
  await slowStarted
  await expect(list).toBeHidden()

  // A newer input response wins; releasing the older slow response last must
  // not overwrite the fast suggestions.
  await input.fill('fast')
  await expect(list).toBeHidden()
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(2)
  await expect(page.locator('.path-prefix-suggestion .tx')).toHaveText(
    'p/fast.c',
  )
  releaseSlow()
  await page.waitForTimeout(100)
  await expect(page.locator('.path-prefix-suggestion .tx')).toHaveText(
    'p/fast.c',
  )
  expect(req.suggestions).toHaveLength(2)

  // Changing input immediately hides visible suggestions before the next
  // debounced request is sent.
  await input.fill('next')
  await expect(list).toBeHidden()
  await page.clock.runFor(250)
  await expect(page.locator('.path-prefix-suggestion .tx')).toHaveText(
    'p/next.c',
  )

  // Blur invalidates both pending/in-flight suggestions and never shows the
  // late response.
  await input.fill('blurslow')
  await page.clock.runFor(250)
  await blurStarted
  await input.evaluate((el) => (el as HTMLInputElement).blur())
  await expect(list).toBeHidden()
  releaseBlur()
  await page.waitForTimeout(120)
  await expect(list).toBeHidden()
  await expect(page.locator('.path-prefix-suggestion')).toHaveCount(0)
  expect(req.suggestions).toHaveLength(4)

  // Switching mode retracts suggestions.
  await input.focus()
  await input.fill('mode')
  await page.clock.runFor(250)
  await expect(page.locator('.path-prefix-suggestion .tx')).toHaveText(
    'p/mode.c',
  )
  await page.selectOption('#search-mode', 'full')
  await expect(list).toBeHidden()
  await expect(page.locator('.path-prefix-suggestion')).toHaveCount(0)

  // Opening a file retracts suggestions.
  await input.fill('')
  await page.selectOption('#search-mode', 'path-prefix')
  await input.focus()
  await input.fill('tree')
  await page.clock.runFor(250)
  await expect(page.locator('.path-prefix-suggestion .tx')).toHaveText(
    'p/tree.c',
  )
  await page.locator('.tree-file', { hasText: 'README.md' }).click()
  await expect(page.locator('#filebar')).toContainText('README.md')
  await expect(list).toBeHidden()
  await expect(page.locator('.path-prefix-suggestion')).toHaveCount(0)

  // History navigation retracts suggestions and restores the prior view.
  await input.focus()
  await input.fill('only/')
  await input.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText('p/only/.c')
  await input.focus()
  await input.fill('hist')
  await page.clock.runFor(250)
  await expect(page.locator('.path-prefix-suggestion .tx')).toHaveText(
    'p/hist.c',
  )
  await page.goBack()
  await expect(page.locator('#filebar')).toContainText('README.md')
  await expect(list).toBeHidden()
  await expect(page.locator('.path-prefix-suggestion')).toHaveCount(0)
})

test('path prefix suggestions do not invalidate an in-flight explicit search or change committed view', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  let releaseExplicit!: () => void
  const explicitGate = new Promise<void>((resolve) => {
    releaseExplicit = resolve
  })
  let markExplicitStarted!: () => void
  const explicitStarted = new Promise<void>((resolve) => {
    markExplicitStarted = resolve
  })
  await installMocks(page, {
    filePathPrefixCapability: true,
    filePathPrefixGate: (url) => {
      if (
        url.searchParams.get('limit') === null &&
        !url.searchParams.has('cursor') &&
        url.searchParams.get('prefix') === 'slowsearch'
      ) {
        markExplicitStarted()
        return explicitGate
      }
      return Promise.resolve()
    },
    filePathPrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (url.searchParams.get('limit') === '8') {
        return {
          json: pathPrefixResponse(snapshot, prefix, [`sugg/${prefix}.c`]),
        }
      }
      return {
        json: pathPrefixResponse(snapshot, prefix, [
          `explicit/${prefix}.c`,
        ]),
      }
    },
  })
  const req = recordPathPrefixRequests(page)
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  await input.focus()
  await input.fill('slowsearch')
  await input.press('Enter')
  await explicitStarted
  const committedUrl = page.url()
  const historyLength = await page.evaluate(() => history.length)
  expect(req.explicit).toHaveLength(1)
  await expect(page.locator('.loading')).toContainText('Searching…')

  // Suggestions run while the explicit search is still in flight; they must
  // not bump viewEpoch/detailEpoch or alter URL/history/committed state.
  await input.fill('quick')
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(1)
  await expect(page.locator('.path-prefix-suggestion .tx')).toHaveText(
    'sugg/quick.c',
  )
  await expect(page.locator('.loading')).toContainText('Searching…')
  expect(page.url()).toBe(committedUrl)
  expect(await page.evaluate(() => history.length)).toBe(historyLength)

  releaseExplicit()
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText(
    'explicit/slowsearch.c',
  )
  expect(page.url()).toBe(committedUrl)
  expect(new URL(page.url()).searchParams.get('q')).toBe('slowsearch')
  expect(new URL(page.url()).searchParams.get('mode')).toBe('path-prefix')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  await input.press('Escape')
  await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText(
    'explicit/slowsearch.c',
  )
})

test('path prefix suggestion selection Enter ignores repeated keydown until release and fresh Enter still submits', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  await installMocks(page, {
    filePathPrefixCapability: true,
    filePathPrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (url.searchParams.get('limit') === '8') {
        return {
          json: pathPrefixResponse(snapshot, prefix, ['z/dup.c', 'a/dup.c']),
        }
      }
      return {
        json: pathPrefixResponse(snapshot, prefix, ['explicit/dup.c']),
      }
    },
  })
  const req = recordPathPrefixRequests(page)
  const fileRequests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/file') {
      fileRequests.push(url)
    }
  })
  const releaseFile = await gateFirstFile(page, 'z/dup.c')
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'path-prefix')
  const input = page.locator('#search')
  await input.focus()
  await input.fill('dup')
  await page.clock.runFor(250)
  await expect(page.locator('.path-prefix-suggestion')).toHaveCount(2)
  await input.press('ArrowDown')
  const keydownEnter = async (repeat: boolean) => {
    await input.evaluate(
      (el, isRepeat) => {
        const event = new KeyboardEvent('keydown', {
          key: 'Enter',
          code: 'Enter',
          bubbles: true,
          cancelable: true,
          repeat: isRepeat,
        })
        Object.defineProperty(event, 'keyCode', { value: 13 })
        Object.defineProperty(event, 'which', { value: 13 })
        el.dispatchEvent(event)
      },
      repeat,
    )
  }

  // Initial Enter consumes the selected suggestion; repeated keydowns while
  // the file response is still pending must not fall through to doSearch.
  await keydownEnter(false)
  await expect.poll(() => fileRequests.length).toBe(1)
  expect(fileRequests[0].searchParams.get('path')).toBe('z/dup.c')
  expect(fileRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  await keydownEnter(true)
  await keydownEnter(true)
  await page.waitForTimeout(120)
  expect(req.explicit).toHaveLength(0)
  expect(fileRequests).toHaveLength(1)
  releaseFile()
  await expect(page.locator('#filebar')).toContainText('z/dup.c')
  await expect(page.locator('#editor')).toBeVisible()
  expect(req.explicit).toHaveLength(0)
  expect(fileRequests).toHaveLength(1)
  expect(new URL(page.url()).searchParams.get('path')).toBe('z/dup.c')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // Releasing the key and pressing a fresh Enter follows normal #98 submit.
  await page.evaluate(() => {
    window.dispatchEvent(new KeyboardEvent('keyup', { key: 'Enter', bubbles: true }))
  })
  await input.focus()
  await input.press('Enter')
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText(
    'explicit/dup.c',
  )
  expect(req.explicit).toHaveLength(1)
  expect([...req.explicit[0].searchParams.keys()].sort()).toEqual([
    'prefix',
    'snapshot_id',
  ])
  expect(req.explicit[0].searchParams.has('limit')).toBe(false)
  const url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('dup')
  expect(url.searchParams.get('mode')).toBe('path-prefix')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
})

test('filename prefix suggestion selection Enter ignores repeated keydown and next non-repeat keydown clears the guard', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  await installMocks(page, {
    fileBasenamePrefixCapability: true,
    fileBasenamePrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const limit = Number(url.searchParams.get('limit') ?? '20')
      if (limit === 8) {
        return {
          json: basenamePrefixResponse(
            snapshot,
            prefix,
            ['z/dup.c', 'a/dup.c'],
            false,
            8,
          ),
        }
      }
      return {
        json: basenamePrefixResponse(
          snapshot,
          prefix,
          ['explicit/dup.c'],
          false,
          20,
        ),
      }
    },
  })
  const req = recordBasenamePrefixRequests(page)
  const fileRequests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/file') {
      fileRequests.push(url)
    }
  })
  const releaseFile = await gateFirstFile(page, 'z/dup.c')
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'basename-prefix')
  const input = page.locator('#search')
  await input.focus()
  await input.fill('dup')
  await page.clock.runFor(250)
  await expect(page.locator('.basename-prefix-suggestion')).toHaveCount(2)
  await input.press('ArrowDown')
  const keydownEnter = async (repeat: boolean) => {
    await input.evaluate(
      (el, isRepeat) => {
        const event = new KeyboardEvent('keydown', {
          key: 'Enter',
          code: 'Enter',
          bubbles: true,
          cancelable: true,
          repeat: isRepeat,
        })
        Object.defineProperty(event, 'keyCode', { value: 13 })
        Object.defineProperty(event, 'which', { value: 13 })
        el.dispatchEvent(event)
      },
      repeat,
    )
  }

  await keydownEnter(false)
  await expect.poll(() => fileRequests.length).toBe(1)
  expect(fileRequests[0].searchParams.get('path')).toBe('z/dup.c')
  expect(fileRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  await keydownEnter(true)
  await page.waitForTimeout(120)
  expect(req.explicit).toHaveLength(0)
  expect(fileRequests).toHaveLength(1)
  releaseFile()
  await expect(page.locator('#filebar')).toContainText('z/dup.c')
  await expect(page.locator('#editor')).toBeVisible()
  expect(req.explicit).toHaveLength(0)
  expect(new URL(page.url()).searchParams.get('path')).toBe('z/dup.c')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // Without an explicit keyup, the next non-repeat keydown clears the guard
  // and a fresh plain Enter still performs #91 submit.
  await input.focus()
  await input.press('Enter')
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    'explicit/dup.c',
  )
  expect(req.explicit).toHaveLength(1)
  expect([...req.explicit[0].searchParams.keys()].sort()).toEqual([
    'prefix',
    'snapshot_id',
  ])
  expect(req.explicit[0].searchParams.has('limit')).toBe(false)
  const url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('dup')
  expect(url.searchParams.get('mode')).toBe('basename-prefix')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
})

for (const pinnedMode of [
  {
    mode: 'basename',
    endpoint: '/api/v1/files/basename',
    rowClass: '.basename-hit',
    options: {
      fileBasenameCapability: true,
      fileBasename: (url) => ({
        json: basenameResponse(
          url.searchParams.get('snapshot_id') ?? '',
          url.searchParams.get('basename') ?? '',
          [`p/${url.searchParams.get('basename') ?? ''}.c`],
        ),
      }),
    } as MockOptions,
  },
  {
    mode: 'basename-prefix',
    endpoint: '/api/v1/files/basename-prefix',
    rowClass: '.basename-prefix-hit',
    options: {
      fileBasenamePrefixCapability: true,
      fileBasenamePrefix: (url) => ({
        json: basenamePrefixResponse(
          url.searchParams.get('snapshot_id') ?? '',
          url.searchParams.get('prefix') ?? '',
          [`p/${url.searchParams.get('prefix') ?? ''}.c`],
        ),
      }),
    } as MockOptions,
  },
  {
    mode: 'path-prefix',
    endpoint: '/api/v1/files/prefix',
    rowClass: '.path-prefix-hit',
    options: {
      filePathPrefixCapability: true,
      filePathPrefix: (url) => ({
        json: pathPrefixResponse(
          url.searchParams.get('snapshot_id') ?? '',
          url.searchParams.get('prefix') ?? '',
          [`p/${url.searchParams.get('prefix') ?? ''}.c`],
        ),
      }),
    } as MockOptions,
  },
] as const) {
  test(`pinned search mode ${pinnedMode.mode} rejects Enter on unavailable history snapshot and resumes after forward`, async ({
    page,
  }) => {
    const query = 'old'
    const oldPinnedUrl = `./?q=${encodeURIComponent(query)}&mode=${pinnedMode.mode}&snapshot_id=${OLD_SNAPSHOT}`
    await installMocks(page, pinnedMode.options)
    const requests: URL[] = []
    page.on('request', (request) => {
      const url = new URL(request.url())
      if (url.pathname.replace(/^\/openxref/, '') === pinnedMode.endpoint) {
        requests.push(url)
      }
    })
    await openApp(page)
    await page.selectOption('#search-mode', pinnedMode.mode)
    // Same-document history entries: old unavailable A pin followed by valid
    // loaded B root. Back restores A via popstate/applyUrlState while keeping
    // the selected pinned search mode for the Enter rejection test.
    await page.evaluate((pinnedUrl) => {
      const currentPath = location.pathname
      history.pushState({}, '', pinnedUrl)
      history.pushState({}, '', currentPath)
    }, oldPinnedUrl)
    const input = page.locator('#search')
    await page.goBack()
    await expect(page.locator('.snapshot-unavailable')).toBeVisible()
    await expect(page.locator('.snapshot-unavailable')).toContainText(
      `Pinned snapshot ${OLD_SNAPSHOT} is unavailable`,
    )
    await expect(input).toHaveValue(query)
    await expect(page.locator('#search-mode')).toHaveValue(pinnedMode.mode)
    const urlBeforeEnter = page.url()
    const historyBeforeEnter = await page.evaluate(() => history.length)
    await input.focus()
    await input.press('Enter')
    await page.waitForTimeout(150)
    expect(requests).toHaveLength(0)
    expect(page.url()).toBe(urlBeforeEnter)
    expect(await page.evaluate(() => history.length)).toBe(historyBeforeEnter)
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(
      OLD_SNAPSHOT,
    )
    await expect(page.locator('.snapshot-unavailable')).toBeVisible()
    await expect(input).toHaveValue(query)

    await page.goForward()
    await expect(page.locator('#stats')).toContainText('2 files')
    await page.selectOption('#search-mode', pinnedMode.mode)
    await input.focus()
    await input.fill('fresh')
    await input.press('Enter')
    await expect(
      page.locator(`${pinnedMode.rowClass} .tx`),
    ).toHaveText('p/fresh.c')
    expect(requests).toHaveLength(1)
    expect(requests.at(-1)!.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    const url = new URL(page.url())
    expect(url.searchParams.get('q')).toBe('fresh')
    expect(url.searchParams.get('mode')).toBe(pinnedMode.mode)
    expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  })
}

test('symbol prefix mode sends only snapshot_id and prefix, preserves candidate identity order and requests location only on selection', async ({
  page,
}) => {
  const entries = [
    symbolEntry(101, 'dup', { kind: 'function', lang: 'c', container: null }),
    symbolEntry(102, 'dup', { kind: 'variable', lang: 'c', container: 'Outer' }),
    symbolEntry(103, 'dup', {
      scheme: 'scip',
      kind: 'external',
      lang: '',
      container: null,
    }),
  ]
  const symbolRequests: URL[] = []
  const symbolRawRequests: string[] = []
  const locationRequests: URL[] = []
  const fileRequests: URL[] = []
  const fallbackRequests: string[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => {
      symbolRequests.push(url)
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (prefix === 'dup') {
        return { json: symbolNamePrefixResponse(snapshot, prefix, entries) }
      }
      if (prefix === 'many') {
        return {
          json: symbolNamePrefixResponse(
            snapshot,
            prefix,
            entries.slice(0, 2),
            true,
            20,
          ),
        }
      }
      if (prefix === 'bad/path') {
        return {
          status: 400,
          json: {
            error: 'invalid symbol prefix: contains path separator',
            code: 'bad_request',
          },
        }
      }
      return { json: symbolNamePrefixResponse(snapshot, prefix, []) }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const symbolId = Number(url.searchParams.get('symbol_id'))
      if (symbolId === 101) {
        return {
          json: symbolLocationLocated(snapshot, 101, entries[0], {
            path: 'src/defs.c',
            role: 'declaration',
            line: 1,
            col: 5,
          }),
        }
      }
      if (symbolId === 102) {
        return {
          json: symbolLocationLocated(snapshot, 102, entries[1], {
            path: 'src/include.c',
            role: 'definition',
            line: 2,
            col: 4,
          }),
        }
      }
      return {
        status: 500,
        json: { error: 'unexpected symbol location selection', code: 'internal' },
      }
    },
  })
  page.on('request', (request) => {
    const raw = request.url()
    const url = new URL(raw)
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/symbols/name-prefix') symbolRawRequests.push(raw)
    if (pathname === '/api/v1/file') fileRequests.push(url)
    if (
      pathname === '/api/v1/symbols' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/files/basename' ||
      pathname === '/api/v1/files/basename-prefix'
    ) {
      fallbackRequests.push(pathname)
    }
  })
  await openApp(page)
  const option = page.locator('#search-mode-symbol-prefix')
  expect(
    await option.evaluate((el: HTMLOptionElement) => ({
      disabled: el.disabled,
      hidden: el.hidden,
      text: el.textContent,
    })),
  ).toEqual({
    disabled: false,
    hidden: false,
    text: 'Symbol name prefix',
  })
  await page.selectOption('#search-mode', 'symbol-prefix')
  await page.locator('#search').fill('dup')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(3)
  await expect(page.locator('.symbol-prefix-hit .ln')).toHaveText([
    'function',
    'variable',
    'external',
  ])
  await expect(page.locator('.symbol-prefix-hit .tx')).toHaveText([
    'dup · lang c · l1 · container —',
    'dup · lang c · l1 · container Outer',
    'dup · lang — · scip · container —',
  ])
  expect(
    await page
      .locator('.symbol-prefix-hit')
      .evaluateAll((rows) => rows.map((row) => row.getAttribute('data-symbol-id'))),
  ).toEqual(['101', '102', '103'])
  await expect(page.locator('.meta')).toContainText('Symbol name prefix · 3 symbols')
  await expect(page.locator('.meta')).toContainText(SNAPSHOT)
  await expect(page.locator('.symbol-prefix-truncated')).toHaveCount(0)
  await expect(page.locator('.search-more')).toHaveCount(0)
  expect(locationRequests).toHaveLength(0)
  let sent = symbolRequests.at(-1)!
  expect([...sent.searchParams.keys()].sort()).toEqual(['prefix', 'snapshot_id'])
  expect(sent.searchParams.get('prefix')).toBe('dup')
  expect(sent.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(sent.searchParams.has('limit')).toBe(false)
  expect(sent.searchParams.get('offset')).toBeNull()
  expect(sent.searchParams.get('cursor')).toBeNull()
  expect(symbolRawRequests.at(-1)).toContain('prefix=dup')
  expect(symbolRawRequests.at(-1)).not.toContain('limit=')
  let url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('dup')
  expect(url.searchParams.get('mode')).toBe('symbol-prefix')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // Literal prefix: no trim/case/Unicode normalization or wildcard handling;
  // one encodeURIComponent encoding.
  const padded = '  A b%_*  '
  await page.locator('#search').fill(padded)
  await page.locator('#search').press('Enter')
  expect(symbolRequests.at(-1)!.searchParams.get('prefix')).toBe(padded)
  expect(symbolRawRequests.at(-1)).toContain(
    `prefix=${encodeURIComponent(padded)}`,
  )
  await expect(page.locator('#search')).toHaveValue(padded)
  expect(new URL(page.url()).searchParams.get('q')).toBe(padded)
  await expect(page.locator('.symbol-prefix-empty')).toContainText(
    'No symbols with this name prefix.',
  )
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(0)

  // Default K truncation notice without Load more/pagination; no location
  // request is issued for unselected candidates.
  await page.locator('#search').fill('many')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(2)
  await expect(page.locator('.symbol-prefix-truncated')).toBeVisible()
  await expect(page.locator('.symbol-prefix-truncated')).toContainText(
    'Truncated: showing the first 20 symbol name matches',
  )
  await expect(page.locator('.symbol-prefix-truncated')).toContainText(
    'no Load more',
  )
  await expect(page.locator('.meta')).toContainText('truncated at 20')
  await expect(page.locator('.search-more')).toHaveCount(0)
  expect(locationRequests).toHaveLength(0)

  await page.locator('#search').fill('bad/path')
  await page.locator('#search').press('Enter')
  const error = page.locator('.symbol-prefix-error')
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-http-status', '400')
  await expect(error).toHaveAttribute('data-error-code', 'bad_request')
  await expect(error).toContainText('Invalid symbol name prefix (400 bad_request)')
  await expect(error).toContainText('invalid symbol prefix: contains path separator')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(0)
  expect(locationRequests).toHaveLength(0)
  expect(fallbackRequests).toEqual([])

  // Selection uses the candidate's own snapshot_id + symbol_id exactly once.
  await page.locator('#search').fill('dup')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(3)
  expect(locationRequests).toHaveLength(0)
  await page.locator('.symbol-prefix-hit[data-symbol-id="101"]').click()
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('src/defs.c')
  await expect(page.locator('#symbol-location-context')).toBeVisible()
  await expect(page.locator('#symbol-location-context .symbol-location-role')).toHaveText(
    'declaration',
  )
  await expect(page.locator('#symbol-location-context')).toContainText(
    'Selected symbol: dup',
  )
  await expect(page.locator('#symbol-location-context')).toContainText(
    'container —',
  )
  await expect(page.locator('#symbol-location-context')).not.toContainText(
    'definition',
  )
  await expect(page.locator('#symbol-location-context')).toHaveAttribute(
    'data-symbol-role',
    'declaration',
  )
  await expect(page.locator('#symbol-location-context')).toHaveAttribute(
    'data-symbol-id',
    '101',
  )
  await expect(page.locator('#symbol-location-context')).toHaveAttribute(
    'data-snapshot-id',
    SNAPSHOT,
  )
  expect(locationRequests).toHaveLength(1)
  expect([...locationRequests[0].searchParams.keys()].sort()).toEqual([
    'snapshot_id',
    'symbol_id',
  ])
  expect(locationRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(locationRequests[0].searchParams.get('symbol_id')).toBe('101')
  expect(locationRequests[0].searchParams.has('limit')).toBe(false)
  expect(fileRequests).toHaveLength(1)
  expect(fileRequests[0].searchParams.get('path')).toBe('src/defs.c')
  expect(fileRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  url = new URL(page.url())
  expect(url.searchParams.get('path')).toBe('src/defs.c')
  expect(url.searchParams.get('line')).toBe('1')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(url.searchParams.get('char')).toBeNull()

  // Back restores candidates on the pinned search entry; the second candidate
  // requests only its own id and opens its own path/line/raw role.
  await page.goBack()
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(3)
  await expect(page.locator('#search')).toHaveValue('dup')
  expect(locationRequests).toHaveLength(1)
  await page.locator('.symbol-prefix-hit[data-symbol-id="102"]').click()
  await expect(page.locator('#filebar')).toContainText('src/include.c')
  await expect(page.locator('#symbol-location-context .symbol-location-role')).toHaveText(
    'definition',
  )
  await expect(page.locator('#symbol-location-context')).toContainText(
    'container Outer',
  )
  expect(locationRequests).toHaveLength(2)
  expect(locationRequests[1].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(locationRequests[1].searchParams.get('symbol_id')).toBe('102')
  expect(fileRequests).toHaveLength(2)
  expect(fileRequests[1].searchParams.get('path')).toBe('src/include.c')
  url = new URL(page.url())
  expect(url.searchParams.get('path')).toBe('src/include.c')
  expect(url.searchParams.get('line')).toBe('2')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(fallbackRequests).toEqual([])
})

test('symbol prefix search reports 409, wrong response pin and 500 explicitly without fallback or location calls', async ({
  page,
}) => {
  const prefixRequests: URL[] = []
  const fallbackRequests: string[] = []
  let locationCalls = 0
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => {
      prefixRequests.push(url)
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (prefix === 'conflict') {
        return {
          status: 409,
          json: { error: 'snapshot mismatch', code: 'snapshot_mismatch' },
        }
      }
      if (prefix === 'fail') {
        return {
          status: 500,
          json: { error: 'internal symbol prefix failure', code: 'internal' },
        }
      }
      if (prefix === 'late-pin') {
        return {
          json: symbolNamePrefixResponse('other-snapshot', prefix, [
            symbolEntry(901, 'late_candidate'),
          ]),
        }
      }
      return { json: symbolNamePrefixResponse(snapshot, prefix, []) }
    },
    symbolLocation: () => {
      locationCalls += 1
      return {
        status: 500,
        json: { error: 'unexpected location call', code: 'internal' },
      }
    },
  })
  page.on('request', (request) => {
    const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
    if (
      pathname === '/api/v1/symbols' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/files/basename' ||
      pathname === '/api/v1/files/basename-prefix'
    ) {
      fallbackRequests.push(pathname)
    }
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'symbol-prefix')
  const input = page.locator('#search')
  const error = page.locator('.symbol-prefix-error')

  await input.fill('conflict')
  await input.press('Enter')
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toContainText('Snapshot mismatch (409 snapshot_mismatch)')
  await expect(error).toContainText('No fallback to the current snapshot')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(0)
  await expect(page.locator('#stats')).toContainText('snapshot changed')
  await expect(page.locator('#stats button')).toHaveText('Reload')
  let url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('conflict')
  expect(url.searchParams.get('mode')).toBe('symbol-prefix')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  await input.fill('fail')
  await input.press('Enter')
  await expect(error).toHaveAttribute('data-http-status', '500')
  await expect(error).toHaveAttribute('data-error-code', 'internal')
  await expect(error).toContainText('Symbol name prefix search failed (500 internal)')
  await expect(error).toContainText('internal symbol prefix failure')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(0)
  expect(new URL(page.url()).searchParams.get('q')).toBe('fail')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  await input.fill('late-pin')
  await input.press('Enter')
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toContainText('No fallback to the current snapshot')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(0)
  expect(locationCalls).toBe(0)
  expect(fallbackRequests).toEqual([])
  expect(
    prefixRequests.every((request) => request.searchParams.get('snapshot_id') === SNAPSHOT),
  ).toBe(true)
  for (const request of prefixRequests) {
    expect([...request.searchParams.keys()].sort()).toEqual([
      'prefix',
      'snapshot_id',
    ])
  }
})

test('symbol prefix selection shows the stored raw role, supports keyboard Tab/Enter and opens with the candidate pin', async ({
  page,
}) => {
  const entries = [
    symbolEntry(201, 'api_fn', { kind: 'function', lang: 'c' }),
    symbolEntry(202, 'api_fn', { kind: 'function', lang: 'c' }),
  ]
  const locationRequests: URL[] = []
  const fileRequests: URL[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => ({
      json: symbolNamePrefixResponse(
        url.searchParams.get('snapshot_id') ?? '',
        url.searchParams.get('prefix') ?? '',
        entries,
      ),
    }),
    symbolLocation: (url) => {
      locationRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const id = Number(url.searchParams.get('symbol_id'))
      if (id === 201) {
        return {
          json: symbolLocationLocated(snapshot, 201, entries[0], {
            path: 'include/api.h',
            role: 'declaration',
            line: 2,
          }),
        }
      }
      return {
        json: symbolLocationLocated(snapshot, 202, entries[1], {
          path: 'src/api_impl.c',
          role: 'definition',
          line: 3,
        }),
      }
    },
  })
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/file') {
      fileRequests.push(url)
    }
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'symbol-prefix')
  await page.locator('#search').fill('api')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(2)
  await page.locator('#search').focus()
  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.symbol-prefix-hit').nth(0)).toBeFocused()
  // Tab is not intercepted: native focus moves to the second candidate.
  await page.keyboard.press('Tab')
  await expect(page.locator('.symbol-prefix-hit').nth(1)).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('.cm-content')).toBeFocused()
  await expect(page.locator('#filebar')).toContainText('src/api_impl.c')
  await expect(page.locator('#symbol-location-context .symbol-location-role')).toHaveText(
    'definition',
  )
  expect(locationRequests).toHaveLength(1)
  expect(locationRequests[0].searchParams.get('symbol_id')).toBe('202')
  expect(fileRequests.every((url) => url.searchParams.get('snapshot_id') === SNAPSHOT)).toBe(
    true,
  )
  expect(new URL(page.url()).searchParams.get('line')).toBe('3')

  // Back restores candidates; selecting the declaration identity displays the
  // raw declaration role and never labels it definition.
  await page.goBack()
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(2)
  await page.locator('#search').focus()
  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.symbol-prefix-hit').nth(0)).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(page.locator('#filebar')).toContainText('include/api.h')
  await expect(page.locator('#symbol-location-context .symbol-location-role')).toHaveText(
    'declaration',
  )
  await expect(page.locator('#symbol-location-context')).not.toContainText(
    'definition',
  )
  await expect(page.locator('#symbol-location-context')).toHaveAttribute(
    'data-symbol-role',
    'declaration',
  )
  expect(locationRequests).toHaveLength(2)
  expect(locationRequests[1].searchParams.get('symbol_id')).toBe('201')
  expect(locationRequests[1].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page.url()).searchParams.get('line')).toBe('2')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
})

test('symbol prefix location errors and no_readable_location keep candidates and file context without fallback', async ({
  page,
}) => {
  const entries = [301, 302, 303, 304, 305, 306, 307].map((id) =>
    symbolEntry(id, `case_${id}`, { kind: 'function', lang: 'c' }),
  )
  const locationRequests: URL[] = []
  const fileRequests: URL[] = []
  const fallbackRequests: string[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => ({
      json: symbolNamePrefixResponse(
        url.searchParams.get('snapshot_id') ?? '',
        url.searchParams.get('prefix') ?? '',
        entries,
      ),
    }),
    symbolLocation: (url) => {
      locationRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const id = Number(url.searchParams.get('symbol_id'))
      const entry = entries.find((e) => e.symbol_id === id)!
      if (id === 301) {
        return {
          json: {
            snapshot_id: snapshot,
            symbol_id: id,
            name: entry.name,
            scheme: entry.scheme,
            kind: entry.kind,
            lang: entry.lang,
            container: entry.container,
            status: 'no_readable_location',
          },
        }
      }
      if (id === 302) {
        return {
          status: 404,
          json: { error: 'symbol 302 not found in snapshot', code: 'not_found' },
        }
      }
      if (id === 303) {
        return {
          status: 500,
          json: { error: 'symbol location query failed', code: 'internal' },
        }
      }
      if (id === 304) {
        return {
          status: 500,
          json: {
            error:
              'symbol location query exceeded the bounded location inspection limit',
            code: 'symbol_location_limit_exceeded',
          },
        }
      }
      if (id === 305) {
        return {
          status: 409,
          json: { error: 'snapshot mismatch', code: 'snapshot_mismatch' },
        }
      }
      if (id === 306) {
        return {
          json: symbolLocationLocated(snapshot, 999, entry, {
            path: 'src/wrong.c',
            role: 'definition',
            line: 1,
          }),
        }
      }
      return {
        json: symbolLocationLocated('other-snapshot', id, entry, {
          path: 'src/late-pin.c',
          role: 'definition',
          line: 1,
        }),
      }
    },
  })
  page.on('request', (request) => {
    const url = new URL(request.url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/file') fileRequests.push(url)
    if (
      pathname === '/api/v1/symbols' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/files/basename' ||
      pathname === '/api/v1/files/basename-prefix'
    ) {
      fallbackRequests.push(pathname)
    }
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'symbol-prefix')
  await page.locator('#search').fill('case')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(7)
  const initialUrl = page.url()
  const initialHistoryLength = await page.evaluate(() => history.length)

  // Known identity with no readable location: 200 status, no location, stays
  // on the candidate view, keeps keyboard focus on the selected row.
  const row301 = page.locator('.symbol-prefix-hit[data-symbol-id="301"]')
  await row301.focus()
  await page.keyboard.press('Enter')
  const noReadable = page.locator('.symbol-location-no-readable')
  await expect(noReadable).toBeVisible()
  await expect(noReadable).toHaveAttribute('role', 'status')
  await expect(noReadable).toHaveAttribute('data-location-status', 'no_readable_location')
  await expect(noReadable).toHaveAttribute('data-symbol-id', '301')
  await expect(noReadable).toHaveAttribute('data-snapshot-id', SNAPSHOT)
  await expect(noReadable).toContainText('No readable location for case_301')
  await expect(noReadable).toContainText('candidate list is preserved')
  await expect(row301).toBeFocused()
  await expect(page.locator('.symbol-location-error')).toHaveCount(0)
  await expect(page.locator('.symbol-location-loading')).toHaveCount(0)
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(7)
  expect(fileRequests).toHaveLength(0)
  expect(page.url()).toBe(initialUrl)
  expect(await page.evaluate(() => history.length)).toBe(initialHistoryLength)

  // 404 not_found: distinct recoverable error, no fallback stats takeover.
  await page.locator('.symbol-prefix-hit[data-symbol-id="302"]').click()
  const notFound = page.locator('.symbol-location-error.symbol-location-not-found')
  await expect(notFound).toBeVisible()
  await expect(notFound).toHaveAttribute('data-http-status', '404')
  await expect(notFound).toHaveAttribute('data-error-code', 'not_found')
  await expect(notFound).toContainText('Symbol location not found (404 not_found)')
  await expect(notFound).toContainText('candidate list is preserved')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(7)
  expect(fileRequests).toHaveLength(0)
  expect(page.url()).toBe(initialUrl)
  await expect(page.locator('#stats button')).toHaveCount(0)

  // 500 internal and the separate hard-limit error never become no-readable.
  await page.locator('.symbol-prefix-hit[data-symbol-id="303"]').click()
  const internal = page.locator('.symbol-location-error.symbol-location-failed')
  await expect(internal).toBeVisible()
  await expect(internal).toHaveAttribute('data-http-status', '500')
  await expect(internal).toHaveAttribute('data-error-code', 'internal')
  await expect(internal).toContainText('Symbol location failed (500 internal)')
  await expect(page.locator('.symbol-location-no-readable')).toHaveCount(0)
  await page.locator('.symbol-prefix-hit[data-symbol-id="304"]').click()
  const limit = page.locator('.symbol-location-error.symbol-location-failed')
  await expect(limit).toBeVisible()
  await expect(limit).toHaveAttribute('data-http-status', '500')
  await expect(limit).toHaveAttribute('data-error-code', 'symbol_location_limit_exceeded')
  await expect(limit).toContainText('symbol_location_limit_exceeded')
  await expect(page.locator('.symbol-location-no-readable')).toHaveCount(0)
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(7)

  // Identity/snapshot response mismatches never open the wrong target.
  await page.locator('.symbol-prefix-hit[data-symbol-id="306"]').click()
  const mismatch = page.locator('.symbol-location-error.symbol-location-failed')
  await expect(mismatch).toBeVisible()
  await expect(mismatch).toHaveAttribute('data-http-status', '502')
  await expect(mismatch).toHaveAttribute('data-error-code', 'symbol_location_mismatch')
  expect(fileRequests).toHaveLength(0)
  await page.locator('.symbol-prefix-hit[data-symbol-id="305"]').click()
  const snapshotError = page.locator(
    '.symbol-location-error.symbol-location-snapshot-mismatch',
  )
  await expect(snapshotError).toBeVisible()
  await expect(snapshotError).toHaveAttribute('data-http-status', '409')
  await expect(snapshotError).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(snapshotError).toContainText('Snapshot mismatch (409 snapshot_mismatch)')
  await expect(snapshotError).toContainText('No fallback to the current snapshot')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(7)
  expect(fileRequests).toHaveLength(0)
  expect(page.url()).toBe(initialUrl)
  await expect(page.locator('#stats')).toContainText('snapshot changed')
  await expect(page.locator('#stats button')).toHaveText('Reload')

  // A wrong response snapshot pin is dropped as 409 too.
  await page.locator('.symbol-prefix-hit[data-symbol-id="307"]').click()
  await expect(page.locator('.symbol-location-error.symbol-location-snapshot-mismatch')).toBeVisible()
  await expect(page.locator('.symbol-location-error.symbol-location-snapshot-mismatch')).toHaveAttribute(
    'data-http-status',
    '409',
  )
  expect(fileRequests).toHaveLength(0)
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(7)
  expect(page.url()).toBe(initialUrl)
  expect(fallbackRequests).toEqual([])
  expect(locationRequests.every((req) => req.searchParams.get('snapshot_id') === SNAPSHOT)).toBe(
    true,
  )
  for (const req of locationRequests) {
    expect([...req.searchParams.keys()].sort()).toEqual([
      'snapshot_id',
      'symbol_id',
    ])
  }
})

test('symbol prefix selection recovers to a valid located candidate after errors', async ({
  page,
}) => {
  const entries = [401, 402].map((id) =>
    symbolEntry(id, `rec_${id}`, { kind: 'function', lang: 'c' }),
  )
  const locationRequests: URL[] = []
  const fileRequests: URL[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => ({
      json: symbolNamePrefixResponse(
        url.searchParams.get('snapshot_id') ?? '',
        url.searchParams.get('prefix') ?? '',
        entries,
      ),
    }),
    symbolLocation: (url) => {
      locationRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const id = Number(url.searchParams.get('symbol_id'))
      if (id === 401) {
        return {
          status: 404,
          json: { error: 'symbol not found', code: 'not_found' },
        }
      }
      return {
        json: symbolLocationLocated(snapshot, 402, entries[1], {
          path: 'src/defs.c',
          role: 'definition',
          line: 1,
        }),
      }
    },
  })
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/file') {
      fileRequests.push(url)
    }
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'symbol-prefix')
  await page.locator('#search').fill('rec')
  await page.locator('#search').press('Enter')
  await page.locator('.symbol-prefix-hit[data-symbol-id="401"]').click()
  await expect(page.locator('.symbol-location-error.symbol-location-not-found')).toBeVisible()
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(2)
  // Retrying the same failed candidate issues a fresh request and still
  // preserves candidates when it fails again.
  await page.locator('.symbol-prefix-hit[data-symbol-id="401"]').click()
  await expect(page.locator('.symbol-location-error.symbol-location-not-found')).toBeVisible()
  expect(locationRequests).toHaveLength(2)
  await page.locator('.symbol-prefix-hit[data-symbol-id="402"]').click()
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('src/defs.c')
  await expect(page.locator('#symbol-location-context .symbol-location-role')).toHaveText(
    'definition',
  )
  await expect(page.locator('.symbol-location-message')).toHaveCount(0)
  expect(fileRequests).toHaveLength(1)
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
})

for (const missingFeature of [
  'symbol_name_prefix_top_k',
  'symbol_location_by_id',
] as const) {
  test(`symbol prefix mode is gated on both capabilities and deep links send zero requests when ${missingFeature} is missing`, async ({
    page,
  }) => {
    await installMocks(page, {
      symbolNamePrefixCapability: missingFeature !== 'symbol_name_prefix_top_k',
      symbolLocationCapability: missingFeature !== 'symbol_location_by_id',
      symbolNamePrefix: (url) => ({
        json: symbolNamePrefixResponse(
          url.searchParams.get('snapshot_id') ?? '',
          url.searchParams.get('prefix') ?? '',
          [symbolEntry(1, 'dup')],
        ),
      }),
      symbolLocation: (url) => ({
        json: symbolLocationLocated(
          url.searchParams.get('snapshot_id') ?? '',
          1,
          symbolEntry(1, 'dup'),
          { path: 'src/defs.c', role: 'definition', line: 1 },
        ),
      }),
    })
    const forbidden: string[] = []
    page.on('request', (request) => {
      const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
      if (
        pathname === '/api/v1/symbols/name-prefix' ||
        pathname === '/api/v1/symbols/location' ||
        pathname === '/api/v1/symbols' ||
        pathname === '/api/v1/search' ||
        pathname === '/api/v1/files' ||
        pathname === '/api/v1/files/basename' ||
        pathname === '/api/v1/files/basename-prefix' ||
        pathname === '/api/v1/files/prefix'
      ) {
        forbidden.push(pathname)
      }
    })
    await page.goto('./?q=dup&mode=symbol-prefix')
    const unavailable = page.locator('.symbol-prefix-unavailable')
    await expect(unavailable).toBeVisible()
    await expect(unavailable).toContainText(
      'Symbol name prefix search is unavailable on this server.',
    )
    await expect(unavailable).toContainText('features.symbol_name_prefix_top_k')
    await expect(unavailable).toContainText('features.symbol_location_by_id')
    await expect(unavailable).toContainText('no fallback')
    await expect(page.locator('.symbol-prefix-hit')).toHaveCount(0)
    await expect(page.locator('#search')).toHaveValue('dup')
    await expect(page.locator('#search-mode')).toHaveValue('symbol-prefix')
    expect(
      await page.locator('#search-mode-symbol-prefix').evaluate((el: HTMLOptionElement) => ({
        disabled: el.disabled,
        hidden: el.hidden,
      })),
    ).toEqual({ disabled: true, hidden: true })
    await page.waitForTimeout(150)
    expect(forbidden).toEqual([])
    expect(new URL(page.url()).searchParams.get('mode')).toBe('symbol-prefix')
    expect(new URL(page.url()).searchParams.get('q')).toBe('dup')

    // Existing modes are not downgraded or replaced; Full still works.
    await page.selectOption('#search-mode', 'full')
    await page.locator('#search').fill('panic')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.hit').first()).toBeVisible()
    expect(new URL(page.url()).searchParams.get('mode')).toBeNull()
    expect(
      forbidden.every(
        (pathname) =>
          pathname === '/api/v1/search' || pathname === '/api/v1/files',
      ),
    ).toBe(true)
  })
}

test('symbol prefix delayed candidate and location responses are dropped across query, mode, file and focus changes', async ({
  page,
}) => {
  interface Gate {
    promise: Promise<void>
    release: () => void
    started: Promise<void>
    markStarted: () => void
  }
  const makeGate = (): Gate => {
    let release!: () => void
    let markStarted!: () => void
    const promise = new Promise<void>((resolve) => {
      release = resolve
    })
    const started = new Promise<void>((resolve) => {
      markStarted = resolve
    })
    return { promise, release, started, markStarted }
  }
  const prefixGates = new Map<string, Gate>()
  const locationGates = new Map<string, Gate>()
  const entries = [
    symbolEntry(601, 'dup'),
    symbolEntry(611, 'race_a'),
    symbolEntry(612, 'race_b'),
  ]
  const symbolRequests: URL[] = []
  const locationRequests: URL[] = []
  const locationHttpRequests: URL[] = []
  const fileRequests: URL[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefixGate: async (url) => {
      const gate = prefixGates.get(url.searchParams.get('prefix') ?? '')
      if (gate) {
        gate.markStarted()
        await gate.promise
      }
    },
    symbolNamePrefix: (url) => {
      symbolRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const prefix = url.searchParams.get('prefix') ?? ''
      if (prefix === 'dup') {
        return {
          json: symbolNamePrefixResponse(snapshot, prefix, [entries[0]]),
        }
      }
      if (prefix === 'race') {
        return {
          json: symbolNamePrefixResponse(snapshot, prefix, entries.slice(1)),
        }
      }
      if (prefix === 'slow-q') {
        return {
          json: symbolNamePrefixResponse(snapshot, prefix, [
            symbolEntry(699, 'stale_slow'),
          ]),
        }
      }
      return { json: symbolNamePrefixResponse(snapshot, prefix, []) }
    },
    symbolLocationGate: async (url) => {
      const gate = locationGates.get(url.searchParams.get('symbol_id') ?? '')
      if (gate) {
        gate.markStarted()
        await gate.promise
      }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const id = Number(url.searchParams.get('symbol_id'))
      if (id === 611) {
        return {
          json: symbolLocationLocated(snapshot, 611, entries[1], {
            path: 'src/defs.c',
            role: 'definition',
            line: 1,
          }),
        }
      }
      if (id === 612) {
        return {
          json: symbolLocationLocated(snapshot, 612, entries[2], {
            path: 'src/include.c',
            role: 'declaration',
            line: 2,
          }),
        }
      }
      return {
        json: symbolLocationLocated(snapshot, 601, entries[0], {
          path: 'src/defs.c',
          role: 'definition',
          line: 2,
        }),
      }
    },
  })
  page.on('request', (request) => {
    const url = new URL(request.url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/file') {
      fileRequests.push(url)
    }
    if (pathname === '/api/v1/symbols/location') {
      locationHttpRequests.push(url)
    }
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'symbol-prefix')
  await page.locator('#search').fill('dup')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(1)

  // 1) Old candidate response cannot overwrite a newer query.
  let gate = makeGate()
  prefixGates.set('slow-q', gate)
  await page.locator('#search').fill('slow-q')
  await page.locator('#search').press('Enter')
  await gate.started
  prefixGates.delete('slow-q')
  await page.locator('#search').fill('dup')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.symbol-prefix-hit .tx')).toHaveText(
    'dup · lang c · l1 · container —',
  )
  gate.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(1)
  await expect(page.locator('.symbol-prefix-hit .tx')).toHaveText(
    'dup · lang c · l1 · container —',
  )
  expect(new URL(page.url()).searchParams.get('q')).toBe('dup')

  // 2) Old candidate response cannot overwrite switching to File path.
  gate = makeGate()
  prefixGates.set('slow-q', gate)
  await page.locator('#search').fill('slow-q')
  await page.locator('#search').press('Enter')
  await gate.started
  prefixGates.delete('slow-q')
  await page.selectOption('#search-mode', 'file')
  await page.locator('#search').fill('needle')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.file-hit')).toContainText('src/systemcalls.c')
  gate.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.file-hit')).toContainText('src/systemcalls.c')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(0)
  expect(new URL(page.url()).searchParams.get('mode')).toBe('file')

  // 3) A slower location response for A cannot overwrite the opened B; the
  // search URL/history is unchanged while the location request is in flight.
  await page.selectOption('#search-mode', 'symbol-prefix')
  await page.locator('#search').fill('race')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(2)
  const raceUrl = page.url()
  const raceHistoryLength = await page.evaluate(() => history.length)
  const gateA = makeGate()
  locationGates.set('611', gateA)
  const row611Pending = page.locator('.symbol-prefix-hit[data-symbol-id="611"]')
  await row611Pending.click()
  await gateA.started
  locationGates.delete('611')
  // Repeated activation of the same in-flight selection does not send a
  // duplicate #105 request.
  await row611Pending.click()
  await expect(page.locator('.symbol-location-loading')).toBeVisible()
  await expect(page.locator('.symbol-location-loading')).toContainText(
    'Locating race_a in snapshot',
  )
  expect(
    locationHttpRequests.filter(
      (request) => request.searchParams.get('symbol_id') === '611',
    ),
  ).toHaveLength(1)
  expect(page.url()).toBe(raceUrl)
  expect(await page.evaluate(() => history.length)).toBe(raceHistoryLength)
  await page.locator('.symbol-prefix-hit[data-symbol-id="612"]').click()
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('src/include.c')
  await expect(page.locator('#symbol-location-context .symbol-location-role')).toHaveText(
    'declaration',
  )
  const fileRequestsAfterB = fileRequests.length
  gateA.release()
  await page.waitForTimeout(150)
  await expect(page.locator('#filebar')).toContainText('src/include.c')
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#symbol-location-context .symbol-location-role')).toHaveText(
    'declaration',
  )
  expect(fileRequests).toHaveLength(fileRequestsAfterB)
  expect(new URL(page.url()).searchParams.get('path')).toBe('src/include.c')
  expect(new URL(page.url()).searchParams.get('line')).toBe('2')

  // 4) A location response whose keyboard row lost focus before completion
  // opens the fixed file but never steals focus back from the moved target.
  await page.goBack()
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(2)
  const gateFocus = makeGate()
  locationGates.set('611', gateFocus)
  const row611 = page.locator('.symbol-prefix-hit[data-symbol-id="611"]')
  await row611.focus()
  await page.keyboard.press('Enter')
  await gateFocus.started
  locationGates.delete('611')
  await page.locator('#search').focus()
  gateFocus.release()
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('src/defs.c')
  await expect(page.locator('#search')).toBeFocused()

  // 5) A location response arriving after switching mode cannot replace the
  // newer mode's results or open a file.
  await page.goBack()
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(2)
  const fileCountBeforeSwitch = fileRequests.length
  const gateStale = makeGate()
  locationGates.set('611', gateStale)
  await page.locator('.symbol-prefix-hit[data-symbol-id="611"]').click()
  await gateStale.started
  locationGates.delete('611')
  await page.selectOption('#search-mode', 'full')
  await expect(page.locator('.hit').first()).toBeVisible()
  const fullUrl = page.url()
  gateStale.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.hit').first()).toBeVisible()
  await expect(page.locator('#editor')).toBeHidden()
  await expect(page.locator('.symbol-location-message')).toHaveCount(0)
  expect(fileRequests).toHaveLength(fileCountBeforeSwitch)
  expect(page.url()).toBe(fullUrl)
  expect(new URL(page.url()).searchParams.get('mode')).toBeNull()
  expect(locationRequests.every((req) => req.searchParams.get('snapshot_id') === SNAPSHOT)).toBe(
    true,
  )
})

test('symbol prefix pinned search records requestPin, restores Back/Forward and rejects unavailable old pins without requests', async ({
  page,
}) => {
  const prefixRequests: URL[] = []
  const locationRequests: URL[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => {
      prefixRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const prefix = url.searchParams.get('prefix') ?? ''
      return {
        json: symbolNamePrefixResponse(snapshot, prefix, [
          symbolEntry(701, 'p/candidate'),
        ]),
      }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      return {
        json: symbolLocationLocated(
          snapshot,
          701,
          symbolEntry(701, 'p/candidate'),
          { path: 'src/defs.c', role: 'definition', line: 2 },
        ),
      }
    },
  })
  await page.goto(
    `./?q=old&mode=symbol-prefix&snapshot_id=${OLD_SNAPSHOT}`,
  )
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('.snapshot-unavailable')).toContainText(
    `Pinned snapshot ${OLD_SNAPSHOT} is unavailable`,
  )
  await expect(page.locator('.snapshot-unavailable')).toContainText(
    'No fallback to the current snapshot',
  )
  await page.waitForTimeout(150)
  expect(prefixRequests).toHaveLength(0)
  expect(locationRequests).toHaveLength(0)
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(OLD_SNAPSHOT)

  await page.goto('./')
  await expect(page.locator('#stats')).toContainText('2 files')
  await page.selectOption('#search-mode', 'symbol-prefix')
  await page.locator('#search').fill('dup')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(1)
  let url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('dup')
  expect(url.searchParams.get('mode')).toBe('symbol-prefix')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(prefixRequests).toHaveLength(1)
  expect(prefixRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  await page.locator('.symbol-prefix-hit').click()
  await expect(page.locator('#filebar')).toContainText('src/defs.c')
  await expect(page.locator('#symbol-location-context')).toHaveAttribute(
    'data-snapshot-id',
    SNAPSHOT,
  )
  expect(locationRequests).toHaveLength(1)
  expect(locationRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  await page.goBack()
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(1)
  await expect(page.locator('#search')).toHaveValue('dup')
  await expect(page.locator('#search-mode')).toHaveValue('symbol-prefix')
  url = new URL(page.url())
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // History-restored old pinned snapshot: unavailable, Enter rejected with
  // zero requests, then Forward recovers and submits on the loaded pin.
  await page.evaluate((oldPinnedUrl) => {
    const currentPath = location.pathname + location.search
    history.pushState({}, '', oldPinnedUrl)
    history.pushState({}, '', currentPath)
  }, `./?q=old&mode=symbol-prefix&snapshot_id=${OLD_SNAPSHOT}`)
  await page.goBack()
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('#search')).toHaveValue('old')
  await expect(page.locator('#search-mode')).toHaveValue('symbol-prefix')
  const requestsBeforeEnter = prefixRequests.length
  const locationBeforeEnter = locationRequests.length
  const urlBeforeEnter = page.url()
  const historyBeforeEnter = await page.evaluate(() => history.length)
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(150)
  expect(prefixRequests).toHaveLength(requestsBeforeEnter)
  expect(locationRequests).toHaveLength(locationBeforeEnter)
  expect(page.url()).toBe(urlBeforeEnter)
  expect(await page.evaluate(() => history.length)).toBe(historyBeforeEnter)
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()

  await page.goForward()
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(1)
  await page.selectOption('#search-mode', 'symbol-prefix')
  await page.locator('#search').fill('fresh')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.symbol-prefix-hit .tx')).toContainText('p/candidate')
  expect(prefixRequests.at(-1)!.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('fresh')
  expect(url.searchParams.get('mode')).toBe('symbol-prefix')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(locationRequests).toHaveLength(locationBeforeEnter)
})

test('symbol prefix capability leaves full, file path and existing filename-prefix search paths unchanged', async ({
  page,
}) => {
  const symbolRequests: URL[] = []
  const locationRequests: URL[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    fileBasenameCapability: true,
    fileBasenamePrefixCapability: true,
    filePathPrefixCapability: true,
    fileBasenamePrefix: (url) => ({
      json: basenamePrefixResponse(
        url.searchParams.get('snapshot_id') ?? '',
        url.searchParams.get('prefix') ?? '',
        ['a/dup.c'],
      ),
    }),
    symbolNamePrefix: (url) => {
      symbolRequests.push(url)
      return {
        json: symbolNamePrefixResponse(
          url.searchParams.get('snapshot_id') ?? '',
          url.searchParams.get('prefix') ?? '',
          [symbolEntry(801, 'dup_symbol')],
        ),
      }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      return {
        json: symbolLocationLocated(
          url.searchParams.get('snapshot_id') ?? '',
          801,
          symbolEntry(801, 'dup_symbol'),
          { path: 'src/defs.c', role: 'definition', line: 1 },
        ),
      }
    },
  })
  await openApp(page)
  for (const id of [
    '#search-mode-symbol-prefix',
    '#search-mode-basename',
    '#search-mode-basename-prefix',
    '#search-mode-path-prefix',
  ]) {
    await expect(page.locator(id)).toBeEnabled()
  }
  await page.locator('#search').fill('panic')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit').first()).toBeVisible()
  expect(new URL(page.url()).searchParams.get('mode')).toBeNull()

  await page.selectOption('#search-mode', 'file')
  await page.locator('#search').fill('needle')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.file-hit')).toContainText('src/systemcalls.c')
  expect(new URL(page.url()).searchParams.get('mode')).toBe('file')

  await page.selectOption('#search-mode', 'basename-prefix')
  await page.locator('#search').fill('dup')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText('a/dup.c')
  expect(symbolRequests).toHaveLength(0)
  expect(locationRequests).toHaveLength(0)

  await page.locator('#search').fill('')
  await page.selectOption('#search-mode', 'symbol-prefix')
  await page.locator('#search').fill('dup')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(1)
  expect(symbolRequests).toHaveLength(1)
  expect(locationRequests).toHaveLength(0)
  expect(new URL(page.url()).searchParams.get('mode')).toBe('symbol-prefix')
})

test('delayed symbol prefix first page is cancelled on empty-draft mode switch and cannot revive or trigger location', async ({
  page,
}) => {
  let releaseOld!: () => void
  let markOldStarted!: () => void
  const oldGate = new Promise<void>((resolve) => {
    releaseOld = resolve
  })
  const oldStarted = new Promise<void>((resolve) => {
    markOldStarted = resolve
  })
  let holdOld = true
  const prefixRequests: URL[] = []
  const locationRequests: URL[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefixGate: async (url) => {
      if (holdOld && url.searchParams.get('prefix') === 'slow-old') {
        holdOld = false
        markOldStarted()
        await oldGate
      }
    },
    symbolNamePrefix: (url) => {
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const prefix = url.searchParams.get('prefix') ?? ''
      if (prefix === 'slow-old') {
        return {
          json: symbolNamePrefixResponse(snapshot, prefix, [
            symbolEntry(1001, 'old_slow'),
          ]),
        }
      }
      if (prefix === 'slow-new') {
        return {
          json: symbolNamePrefixResponse(snapshot, prefix, [
            symbolEntry(1002, 'new_fresh'),
          ]),
        }
      }
      return { json: symbolNamePrefixResponse(snapshot, prefix, []) }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      return {
        json: symbolLocationLocated(
          snapshot,
          1002,
          symbolEntry(1002, 'new_fresh'),
          { path: 'src/defs.c', role: 'definition', line: 1 },
        ),
      }
    },
  })
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (
      url.pathname.replace(/^\/openxref/, '') === '/api/v1/symbols/name-prefix'
    ) {
      prefixRequests.push(url)
    }
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'symbol-prefix')
  await page.locator('#search').fill('slow-old')
  await page.locator('#search').press('Enter')
  await oldStarted
  await expect(page.locator('.loading')).toContainText('Searching…')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(0)
  let url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('slow-old')
  expect(url.searchParams.get('mode')).toBe('symbol-prefix')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  const submittedUrl = page.url()
  const historyBefore = await page.evaluate(() => history.length)

  // Clear the draft and leave the mode: the change handler returns before
  // runSearch, but the pending symbol-prefix first page is still cancelled
  // and its Searching… placeholder is removed.
  await page.locator('#search').fill('')
  await page.selectOption('#search-mode', 'full')
  const inactive = page.locator('.symbol-prefix-inactive')
  await expect(inactive).toBeVisible()
  await expect(inactive).toContainText(
    'Symbol name prefix search is no longer active',
  )
  await expect(inactive).toContainText('Submit a new Symbol name prefix search')
  await expect(page.locator('.loading')).toHaveCount(0)
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(0)

  // Switching back with an empty draft does not revive the cancelled request.
  await page.selectOption('#search-mode', 'symbol-prefix')
  await expect(inactive).toBeVisible()
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(0)
  expect(prefixRequests).toHaveLength(1)
  expect(locationRequests).toHaveLength(0)

  // The late old response is dropped with zero candidate rows, zero #105
  // calls and no history/URL change.
  releaseOld()
  await page.waitForTimeout(150)
  await expect(inactive).toBeVisible()
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(0)
  await expect(page.locator('.loading')).toHaveCount(0)
  expect(prefixRequests).toHaveLength(1)
  expect(locationRequests).toHaveLength(0)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)
  expect(page.url()).toBe(submittedUrl)

  // Only a fresh explicit submit starts a new request and renders candidates.
  await page.locator('#search').fill('slow-new')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(1)
  await expect(page.locator('.symbol-prefix-hit .tx')).toContainText('new_fresh')
  await expect(inactive).toHaveCount(0)
  expect(prefixRequests).toHaveLength(2)
  expect(prefixRequests[1].searchParams.get('prefix')).toBe('slow-new')
  expect(locationRequests).toHaveLength(0)
  await page.locator('.symbol-prefix-hit').click()
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('src/defs.c')
  expect(locationRequests).toHaveLength(1)
  expect(locationRequests[0].searchParams.get('symbol_id')).toBe('1002')
})

test('empty-draft symbol mode switch does not cancel an unrelated in-flight full search', async ({
  page,
}) => {
  let releaseFull!: () => void
  let markFullStarted!: () => void
  const fullGate = new Promise<void>((resolve) => {
    releaseFull = resolve
  })
  const fullStarted = new Promise<void>((resolve) => {
    markFullStarted = resolve
  })
  let holdFull = true
  const symbolPrefixRequests: URL[] = []
  const locationRequests: URL[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => {
      symbolPrefixRequests.push(url)
      return {
        json: symbolNamePrefixResponse(
          url.searchParams.get('snapshot_id') ?? '',
          url.searchParams.get('prefix') ?? '',
          [],
        ),
      }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      return {
        status: 500,
        json: { error: 'unexpected location request', code: 'internal' },
      }
    },
  })
  await page.route('**/api/v1/search**', async (route) => {
    const url = new URL(route.request().url())
    if (holdFull && url.searchParams.get('q') === 'panic') {
      holdFull = false
      markFullStarted()
      await fullGate
      await route.fallback()
      return
    }
    await route.fallback()
  })
  await openApp(page)
  await page.locator('#search').fill('panic')
  await page.locator('#search').press('Enter')
  await fullStarted
  await expect(page.locator('.loading')).toContainText('Searching…')

  await page.locator('#search').fill('')
  await page.selectOption('#search-mode', 'symbol-prefix')
  await expect(page.locator('.symbol-prefix-inactive')).toHaveCount(0)
  await expect(page.locator('.loading')).toContainText('Searching…')
  releaseFull()
  await expect(page.locator('.hit').first()).toBeVisible()
  await expect(page.locator('.hit')).toContainText('panic')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(0)
  await expect(page.locator('.symbol-prefix-inactive')).toHaveCount(0)
  expect(symbolPrefixRequests).toHaveLength(0)
  expect(locationRequests).toHaveLength(0)
  let url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('panic')
  expect(url.searchParams.get('mode')).toBeNull()

  // A normal full view is likewise left visible by an empty-draft switch to
  // symbol-prefix without issuing symbol requests.
  await page.locator('#search').fill('')
  await page.selectOption('#search-mode', 'symbol-prefix')
  await expect(page.locator('.hit').first()).toBeVisible()
  expect(symbolPrefixRequests).toHaveLength(0)
  expect(locationRequests).toHaveLength(0)
})

test('symbol location file open failure preserves candidates and retries while ordinary file failures keep existing behavior', async ({
  page,
}) => {
  const prefixRequests: URL[] = []
  const locationRequests: URL[] = []
  const entries = {
    filefail: symbolEntry(1101, 'file_fail_sym', {
      kind: 'function',
      lang: 'c',
    }),
    filelate: symbolEntry(1102, 'file_late_sym', {
      kind: 'function',
      lang: 'c',
    }),
  }
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => {
      prefixRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const prefix = url.searchParams.get('prefix') ?? ''
      if (prefix === 'filefail') {
        return {
          json: symbolNamePrefixResponse(snapshot, prefix, [entries.filefail]),
        }
      }
      if (prefix === 'filelate') {
        return {
          json: symbolNamePrefixResponse(snapshot, prefix, [entries.filelate]),
        }
      }
      return { json: symbolNamePrefixResponse(snapshot, prefix, []) }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const id = Number(url.searchParams.get('symbol_id'))
      if (id === 1101) {
        return {
          json: symbolLocationLocated(snapshot, 1101, entries.filefail, {
            path: 'src/defs.c',
            role: 'declaration',
            line: 1,
          }),
        }
      }
      return {
        json: symbolLocationLocated(snapshot, 1102, entries.filelate, {
          path: 'src/include.c',
          role: 'definition',
          line: 2,
        }),
      }
    },
  })
  let defsAttempts = 0
  let holdInclude = true
  let releaseInclude!: () => void
  let markIncludeStarted!: () => void
  const includeGate = new Promise<void>((resolve) => {
    releaseInclude = resolve
  })
  const includeStarted = new Promise<void>((resolve) => {
    markIncludeStarted = resolve
  })
  let failNormalSystemcalls = true
  await page.route('**/api/v1/file**', async (route) => {
    const url = new URL(route.request().url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (
      pathname === '/api/v1/file' &&
      url.searchParams.get('path') === 'src/defs.c'
    ) {
      defsAttempts += 1
      if (defsAttempts === 1) {
        await route.fulfill({
          status: 503,
          json: {
            error: 'temporary file read failure',
            code: 'unavailable',
          },
        })
        return
      }
    }
    if (
      pathname === '/api/v1/file' &&
      url.searchParams.get('path') === 'src/include.c' &&
      holdInclude
    ) {
      holdInclude = false
      markIncludeStarted()
      await includeGate
      await route.fallback()
      return
    }
    if (
      pathname === '/api/v1/file' &&
      url.searchParams.get('path') === 'src/systemcalls.c' &&
      failNormalSystemcalls
    ) {
      failNormalSystemcalls = false
      await route.fulfill({
        status: 500,
        json: { error: 'normal open failure', code: 'internal' },
      })
      return
    }
    await route.fallback()
  })

  await openApp(page)
  await page.selectOption('#search-mode', 'symbol-prefix')
  await page.locator('#search').fill('filefail')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(1)
  const searchUrl = page.url()
  const historyBefore = await page.evaluate(() => history.length)
  await page.locator('.symbol-prefix-hit').click()
  const fileError = page.locator(
    '.symbol-location-error.symbol-location-failed.symbol-location-file-error',
  )
  await expect(fileError).toBeVisible()
  await expect(fileError).toHaveAttribute('data-failure-stage', 'file')
  await expect(fileError).toHaveAttribute('data-http-status', '503')
  await expect(fileError).toHaveAttribute('data-error-code', 'unavailable')
  await expect(fileError).toHaveAttribute('data-symbol-id', '1101')
  await expect(fileError).toHaveAttribute('data-snapshot-id', SNAPSHOT)
  await expect(fileError).toContainText(
    'Symbol file open failed (503 unavailable)',
  )
  await expect(fileError).toContainText('temporary file read failure')
  await expect(fileError).toContainText('candidate list is preserved')
  await expect(fileError).toContainText('retry or choose another candidate')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(1)
  await expect(page.locator('.symbol-prefix-hit')).not.toHaveAttribute(
    'aria-busy',
    'true',
  )
  await expect(page.locator('.symbol-location-loading')).toHaveCount(0)
  await expect(page.locator('.symbol-location-no-readable')).toHaveCount(0)
  await expect(page.locator('#editor')).toBeHidden()
  expect(page.url()).toBe(searchUrl)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)
  expect(defsAttempts).toBe(1)
  expect(locationRequests).toHaveLength(1)

  // Re-selecting the preserved candidate retries and succeeds on the next
  // fixed-pin file response.
  await page.locator('.symbol-prefix-hit').click()
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('src/defs.c')
  await expect(
    page.locator('#symbol-location-context .symbol-location-role'),
  ).toHaveText('declaration')
  await expect(page.locator('.symbol-location-file-error')).toHaveCount(0)
  await expect(page.locator('.symbol-location-message')).toHaveCount(0)
  expect(defsAttempts).toBe(2)
  expect(locationRequests).toHaveLength(2)
  expect(locationRequests[1].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(locationRequests[1].searchParams.get('symbol_id')).toBe('1101')
  let url = new URL(page.url())
  expect(url.searchParams.get('path')).toBe('src/defs.c')
  expect(url.searchParams.get('line')).toBe('1')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // A deferred file fetch that is still in flight when the query changes must
  // not commit the old file view once its late response arrives.
  await page.locator('#search').fill('filelate')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(1)
  await page.locator('.symbol-prefix-hit').click()
  await includeStarted
  await expect(page.locator('.symbol-location-loading')).toContainText(
    'Locating file_late_sym',
  )
  await page.locator('#search').fill('panic')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.symbol-prefix-empty')).toBeVisible()
  await expect(page.locator('#editor')).toBeHidden()
  releaseInclude()
  await page.waitForTimeout(150)
  await expect(page.locator('.symbol-prefix-empty')).toBeVisible()
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(0)
  await expect(page.locator('#editor')).toBeHidden()
  await expect(page.locator('.symbol-location-message')).toHaveCount(0)
  await expect(page.locator('#symbol-location-context')).toBeHidden()
  expect(new URL(page.url()).searchParams.get('q')).toBe('panic')
  expect(new URL(page.url()).searchParams.get('mode')).toBe('symbol-prefix')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(locationRequests).toHaveLength(3)

  // Ordinary file-entry failure (not selected-symbol entry) keeps the
  // pre-existing behavior: results are replaced by the failure state.
  await openApp(page)
  await page.locator('#search').fill('panic')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit').first()).toBeVisible()
  await page.locator('.hit').first().click()
  const ordinaryError = page.locator('#results .error')
  await expect(ordinaryError).toBeVisible()
  await expect(ordinaryError).toContainText('normal open failure')
  await expect(page.locator('#editor')).toBeHidden()
  await expect(page.locator('.hit')).toHaveCount(0)
  await expect(page.locator('.symbol-location-file-error')).toHaveCount(0)
})

test('symbol prefix suggestions debounce, send limit=8, preserve literal/order/identity and have no side effects', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  const sameName = [
    symbolEntry(3001, 'shared_name', {
      scheme: 'l1',
      kind: 'function',
      lang: 'c',
      container: null,
    }),
    symbolEntry(3002, 'shared_name', {
      scheme: 'l1',
      kind: 'function',
      lang: 'c',
      container: 'Outer',
    }),
    symbolEntry(3003, 'shared_name', {
      scheme: 'scip',
      kind: 'variable',
      lang: '',
      container: null,
    }),
  ]
  const padded = '  A b%_* 中文  '
  const paddedEntries = [
    symbolEntry(3011, 'padded A'),
    symbolEntry(3012, 'padded B', {
      kind: 'variable',
      lang: 'c++',
      container: 'Outer',
    }),
  ]
  const many = Array.from({ length: 9 }, (_, index) =>
    symbolEntry(3020 + index, `bulk_${index}`, {
      kind: 'function',
      lang: 'c',
    }),
  )
  const locationRequests: URL[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (url.searchParams.get('limit') === '8') {
        if (prefix === 'shared') {
          return {
            json: symbolNamePrefixResponse(snapshot, prefix, sameName, false, 8),
          }
        }
        if (prefix === padded) {
          return {
            json: symbolNamePrefixResponse(
              snapshot,
              prefix,
              paddedEntries,
              false,
              8,
            ),
          }
        }
        if (prefix === 'many') {
          return {
            json: symbolNamePrefixResponse(snapshot, prefix, many, true, 8),
          }
        }
        return {
          json: symbolNamePrefixResponse(snapshot, prefix, [], false, 8),
        }
      }
      return {
        json: symbolNamePrefixResponse(
          snapshot,
          prefix,
          [symbolEntry(3100, 'explicit_only')],
          false,
          20,
        ),
      }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      return {
        status: 500,
        json: { error: 'unexpected location request', code: 'internal' },
      }
    },
  })
  const fallbackRequests: string[] = []
  const req = recordSymbolPrefixSuggestions(page)
  page.on('request', (request) => {
    const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
    if (
      pathname === '/api/v1/symbols' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/files/basename' ||
      pathname === '/api/v1/files/basename-prefix' ||
      pathname === '/api/v1/files/prefix'
    ) {
      fallbackRequests.push(pathname)
    }
  })
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'symbol-prefix')
  const input = page.locator('#search')
  await input.focus()
  const list = page.locator('#symbol-prefix-suggestions')
  const beforeUrl = page.url()
  const beforeHistory = await page.evaluate(() => history.length)
  const beforeStats = await page.locator('#stats').innerText()

  // Continuous typing within one debounce pause sends at most one request.
  await input.fill('s')
  await input.fill('sh')
  await input.fill('sha')
  await input.fill('shared')
  await page.clock.runFor(249)
  expect(req.all).toHaveLength(0)
  await page.clock.runFor(1)
  await expect.poll(() => req.suggestions.length).toBe(1)
  await page.clock.runFor(900)
  expect(req.suggestions).toHaveLength(1)
  const first = req.suggestions[0]
  expect([...first.searchParams.keys()].sort()).toEqual([
    'limit',
    'prefix',
    'snapshot_id',
  ])
  expect(first.searchParams.get('limit')).toBe('8')
  expect(first.searchParams.get('prefix')).toBe('shared')
  expect(first.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(first.searchParams.has('offset')).toBe(false)
  expect(first.searchParams.has('cursor')).toBe(false)
  expect(first.searchParams.has('name')).toBe(false)
  expect(first.toString()).toContain('prefix=shared')
  expect((first.toString().match(/prefix=/g) ?? []).length).toBe(1)
  await expect(list).toBeVisible()
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(3)
  await expect(page.locator('.symbol-prefix-suggestion .ln')).toHaveText([
    'function',
    'function',
    'variable',
  ])
  await expect(page.locator('.symbol-prefix-suggestion .tx')).toHaveText([
    'shared_name · lang c · l1 · container —',
    'shared_name · lang c · l1 · container Outer',
    'shared_name · lang — · scip · container —',
  ])
  expect(
    await page
      .locator('.symbol-prefix-suggestion')
      .evaluateAll((rows) =>
        rows.map((row) => ({
          id: row.getAttribute('data-symbol-id'),
          snapshot: row.getAttribute('data-snapshot-id'),
          name: row.getAttribute('data-name'),
          kind: row.getAttribute('data-kind'),
          lang: row.getAttribute('data-lang'),
          scheme: row.getAttribute('data-scheme'),
          container: row.getAttribute('data-container'),
        })),
      ),
  ).toEqual([
    {
      id: '3001',
      snapshot: SNAPSHOT,
      name: 'shared_name',
      kind: 'function',
      lang: 'c',
      scheme: 'l1',
      container: '',
    },
    {
      id: '3002',
      snapshot: SNAPSHOT,
      name: 'shared_name',
      kind: 'function',
      lang: 'c',
      scheme: 'l1',
      container: 'Outer',
    },
    {
      id: '3003',
      snapshot: SNAPSHOT,
      name: 'shared_name',
      kind: 'variable',
      lang: '',
      scheme: 'scip',
      container: '',
    },
  ])
  await expect(input).toHaveAttribute('aria-expanded', 'true')
  expect(locationRequests).toHaveLength(0)
  expect(req.explicit).toHaveLength(0)
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(0)
  expect(page.url()).toBe(beforeUrl)
  expect(await page.evaluate(() => history.length)).toBe(beforeHistory)
  expect(await page.locator('#stats').innerText()).toBe(beforeStats)
  await expect(page.locator('#welcome')).toBeVisible()
  await expect(page.locator('#results')).toBeHidden()
  await expect(page.locator('#filebar')).toBeHidden()

  // Literal prefix bytes (leading/trailing spaces, case, %_*, CJK) are sent
  // once via encodeURIComponent with no trim/normalization/wildcard changes.
  await input.fill(padded)
  await page.clock.runFor(249)
  expect(req.suggestions).toHaveLength(1)
  await page.clock.runFor(1)
  await expect.poll(() => req.suggestions.length).toBe(2)
  const second = req.suggestions[1]
  expect([...second.searchParams.keys()].sort()).toEqual([
    'limit',
    'prefix',
    'snapshot_id',
  ])
  expect(second.searchParams.get('limit')).toBe('8')
  expect(second.searchParams.get('prefix')).toBe(padded)
  expect(second.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(second.toString()).toContain(`prefix=${encodeURIComponent(padded)}`)
  expect((second.toString().match(/prefix=/g) ?? []).length).toBe(1)
  await expect(page.locator('.symbol-prefix-suggestion .ln')).toHaveText([
    'function',
    'variable',
  ])
  await expect(page.locator('.symbol-prefix-suggestion .tx')).toHaveText([
    'padded A · lang c · l1 · container —',
    'padded B · lang c++ · l1 · container Outer',
  ])

  // Bounded to 8 suggestions; truncation is only a notice, never Load more.
  await input.fill('many')
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(3)
  expect(req.suggestions[2].searchParams.get('limit')).toBe('8')
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(8)
  await expect(page.locator('.symbol-prefix-suggestion').last()).toHaveAttribute(
    'data-symbol-id',
    '3027',
  )
  const truncated = page.locator('.symbol-prefix-suggestion-truncated')
  await expect(truncated).toBeVisible()
  await expect(truncated).toContainText('showing the first 8')
  await expect(truncated).toContainText('Refine the input')
  await expect(truncated).toContainText('no Load more')
  await expect(page.locator('.symbol-prefix-suggestions .search-more')).toHaveCount(0)
  await expect(page.locator('.symbol-prefix-suggestion-more')).toHaveCount(0)
  expect(locationRequests).toHaveLength(0)

  // Empty result hides suggestions and clears aria-expanded.
  await input.fill('none')
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(4)
  await expect(list).toBeHidden()
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(0)
  await expect(input).toHaveAttribute('aria-expanded', 'false')

  // Esc closes suggestions without submitting/clearing input or writing URL.
  await input.fill('shared')
  await page.clock.runFor(250)
  await expect(list).toBeVisible()
  await input.press('Escape')
  await expect(list).toBeHidden()
  await expect(input).toHaveValue('shared')
  await expect(input).toBeFocused()
  expect(page.url()).toBe(beforeUrl)
  expect(await page.evaluate(() => history.length)).toBe(beforeHistory)
  expect(req.explicit).toHaveLength(0)
  expect(locationRequests).toHaveLength(0)
  expect(fallbackRequests).toEqual([])
})

test('symbol prefix suggestions keyboard/click selection open same-name IDs at their own fixed-snapshot locations', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  const entries = [
    symbolEntry(2001, 'shared_name', {
      kind: 'function',
      lang: 'c',
      container: null,
    }),
    symbolEntry(2002, 'shared_name', {
      kind: 'function',
      lang: 'c',
      container: 'Outer',
    }),
  ]
  const locationRequests: URL[] = []
  const fileRequests: URL[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => {
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const prefix = url.searchParams.get('prefix') ?? ''
      if (url.searchParams.get('limit') === '8') {
        return {
          json: symbolNamePrefixResponse(snapshot, prefix, entries, false, 8),
        }
      }
      return {
        json: symbolNamePrefixResponse(
          snapshot,
          prefix,
          [symbolEntry(2099, 'explicit_row')],
          false,
          20,
        ),
      }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const id = Number(url.searchParams.get('symbol_id'))
      if (id === 2001) {
        return {
          json: symbolLocationLocated(snapshot, 2001, entries[0], {
            path: 'src/defs.c',
            role: 'declaration',
            line: 1,
          }),
        }
      }
      return {
        json: symbolLocationLocated(snapshot, 2002, entries[1], {
          path: 'src/include.c',
          role: 'definition',
          line: 2,
        }),
      }
    },
  })
  const req = recordSymbolPrefixSuggestions(page)
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/file') {
      fileRequests.push(url)
    }
  })
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'symbol-prefix')
  const input = page.locator('#search')
  await input.focus()
  await input.fill('shared')
  await page.clock.runFor(250)
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(2)
  const beforeUrl = page.url()
  const beforeHistory = await page.evaluate(() => history.length)
  const rows = page.locator('.symbol-prefix-suggestion')

  // Arrow keys move active selection without submitting/location/URL change.
  await expect(rows.nth(0)).toHaveAttribute('aria-selected', 'false')
  await input.press('ArrowDown')
  await expect(rows.nth(0)).toHaveClass(/active/)
  await expect(rows.nth(0)).toHaveAttribute('aria-selected', 'true')
  await expect(input).toHaveAttribute(
    'aria-activedescendant',
    'symbol-prefix-suggestion-0',
  )
  await input.press('ArrowDown')
  await expect(rows.nth(1)).toHaveClass(/active/)
  await input.press('ArrowUp')
  await expect(rows.nth(0)).toHaveClass(/active/)
  expect(page.url()).toBe(beforeUrl)
  expect(await page.evaluate(() => history.length)).toBe(beforeHistory)
  expect(locationRequests).toHaveLength(0)
  expect(fileRequests).toHaveLength(0)
  expect(req.explicit).toHaveLength(0)

  // Enter on actively selected suggestion uses its original pin/id for #105,
  // opens the fixed-snapshot file with raw role and does not pre-write history
  // before the actual navigation.
  await input.press('Enter')
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('src/defs.c')
  await expect(
    page.locator('#symbol-location-context .symbol-location-role'),
  ).toHaveText('declaration')
  await expect(page.locator('#symbol-location-context')).toHaveAttribute(
    'data-symbol-id',
    '2001',
  )
  await expect(page.locator('#symbol-location-context')).toHaveAttribute(
    'data-snapshot-id',
    SNAPSHOT,
  )
  await expect(page.locator('#symbol-prefix-suggestions')).toBeHidden()
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(0)
  expect(locationRequests).toHaveLength(1)
  expect([...locationRequests[0].searchParams.keys()].sort()).toEqual([
    'snapshot_id',
    'symbol_id',
  ])
  expect(locationRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(locationRequests[0].searchParams.get('symbol_id')).toBe('2001')
  expect(fileRequests).toHaveLength(1)
  expect(fileRequests[0].searchParams.get('path')).toBe('src/defs.c')
  expect(fileRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page.url()).searchParams.get('path')).toBe('src/defs.c')
  expect(new URL(page.url()).searchParams.get('line')).toBe('1')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(req.explicit).toHaveLength(0)
  await expect(input).toBeFocused()

  // Back restores welcome; retype and click the second same-name suggestion:
  // it opens its own distinct path/line/raw role.
  await page.goBack()
  await expect(page.locator('#welcome')).toBeVisible()
  await input.focus()
  await input.fill('') // ensure input event/reopen
  await input.fill('shared')
  await page.clock.runFor(250)
  await expect(rows).toHaveCount(2)
  await rows.nth(1).click()
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('src/include.c')
  await expect(
    page.locator('#symbol-location-context .symbol-location-role'),
  ).toHaveText('definition')
  await expect(page.locator('#symbol-location-context')).toHaveAttribute(
    'data-symbol-id',
    '2002',
  )
  await expect(page.locator('#symbol-prefix-suggestions')).toBeHidden()
  expect(locationRequests).toHaveLength(2)
  expect(locationRequests[1].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(locationRequests[1].searchParams.get('symbol_id')).toBe('2002')
  expect(fileRequests).toHaveLength(2)
  expect(fileRequests[1].searchParams.get('path')).toBe('src/include.c')
  expect(fileRequests[1].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page.url()).searchParams.get('path')).toBe('src/include.c')
  expect(new URL(page.url()).searchParams.get('line')).toBe('2')
  expect(req.explicit).toHaveLength(0)

  // Plain Enter with no active highlight still performs #106 explicit submit
  // (no limit), not suggestion selection.
  await page.goBack()
  await expect(page.locator('#welcome')).toBeVisible()
  await input.focus()
  await input.fill('')
  await input.fill('shared')
  await page.clock.runFor(250)
  await expect(rows).toHaveCount(2)
  await expect(rows.nth(0)).toHaveAttribute('aria-selected', 'false')
  const locationBeforeExplicit = locationRequests.length
  const fileBeforeExplicit = fileRequests.length
  await input.press('Enter')
  await expect(page.locator('.symbol-prefix-hit .tx')).toContainText(
    'explicit_row',
  )
  await expect(page.locator('#symbol-prefix-suggestions')).toBeHidden()
  expect(req.explicit).toHaveLength(1)
  expect([...req.explicit[0].searchParams.keys()].sort()).toEqual([
    'prefix',
    'snapshot_id',
  ])
  expect(req.explicit[0].searchParams.has('limit')).toBe(false)
  expect(new URL(page.url()).searchParams.get('q')).toBe('shared')
  expect(new URL(page.url()).searchParams.get('mode')).toBe('symbol-prefix')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(locationRequests).toHaveLength(locationBeforeExplicit)
  expect(fileRequests).toHaveLength(fileBeforeExplicit)

  // Tab is not intercepted: suggestions close, focus moves via browser default,
  // no selection/submit/location occurs.
  await input.focus()
  await input.fill('')
  await input.fill('shared')
  await page.clock.runFor(250)
  await expect(rows).toHaveCount(2)
  const urlBeforeTab = page.url()
  await input.press('Tab')
  await expect(page.locator('#symbol-prefix-suggestions')).toBeHidden()
  expect(await page.evaluate(() => document.activeElement?.id)).not.toBe('search')
  expect(page.url()).toBe(urlBeforeTab)
  expect(locationRequests).toHaveLength(locationBeforeExplicit)
  expect(fileRequests).toHaveLength(fileBeforeExplicit)
  expect(req.explicit).toHaveLength(1)
})

test('symbol prefix suggestion selection Enter ignores repeated keydown until release and fresh Enter still submits', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  const entry = symbolEntry(2501, 'dup_symbol')
  const locationRequests: URL[] = []
  const fileRequests: URL[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => {
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const prefix = url.searchParams.get('prefix') ?? ''
      if (url.searchParams.get('limit') === '8') {
        return {
          json: symbolNamePrefixResponse(snapshot, prefix, [entry], false, 8),
        }
      }
      return {
        json: symbolNamePrefixResponse(
          snapshot,
          prefix,
          [symbolEntry(2502, 'explicit_dup')],
          false,
          20,
        ),
      }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      return {
        json: symbolLocationLocated(
          url.searchParams.get('snapshot_id') ?? '',
          2501,
          entry,
          { path: 'src/defs.c', role: 'definition', line: 1 },
        ),
      }
    },
  })
  const req = recordSymbolPrefixSuggestions(page)
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/file') {
      fileRequests.push(url)
    }
  })
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'symbol-prefix')
  const input = page.locator('#search')
  await input.focus()
  await input.fill('dup')
  await page.clock.runFor(250)
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(1)
  await input.press('ArrowDown')
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveClass(/active/)
  const keydownEnter = async (repeat: boolean) => {
    await input.evaluate(
      (el, isRepeat) => {
        const event = new KeyboardEvent('keydown', {
          key: 'Enter',
          code: 'Enter',
          bubbles: true,
          cancelable: true,
          repeat: isRepeat,
        })
        Object.defineProperty(event, 'keyCode', { value: 13 })
        Object.defineProperty(event, 'which', { value: 13 })
        el.dispatchEvent(event)
      },
      repeat,
    )
  }
  await keydownEnter(false)
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('src/defs.c')
  await expect(page.locator('#symbol-prefix-suggestions')).toBeHidden()
  expect(locationRequests).toHaveLength(1)
  expect(fileRequests).toHaveLength(1)
  expect(req.explicit).toHaveLength(0)
  const fileUrl = page.url()

  // The held Enter's repeat keydown is consumed and cannot fall through to an
  // explicit search while the suggestion open has just completed.
  await keydownEnter(true)
  await page.clock.runFor(200)
  await expect(page.locator('#editor')).toBeVisible()
  expect(page.url()).toBe(fileUrl)
  expect(req.explicit).toHaveLength(0)
  expect(locationRequests).toHaveLength(1)
  expect(fileRequests).toHaveLength(1)
  expect(fileRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // Without a keyup, the next non-repeat keydown clears the guard and a fresh
  // Enter performs the normal explicit search (no limit).
  await input.focus()
  await keydownEnter(false)
  await expect(page.locator('.symbol-prefix-hit .tx')).toContainText(
    'explicit_dup',
  )
  await expect(page.locator('#symbol-prefix-suggestions')).toBeHidden()
  expect(req.explicit).toHaveLength(1)
  expect(req.explicit[0].searchParams.has('limit')).toBe(false)
  const submittedUrl = new URL(page.url())
  expect(submittedUrl.searchParams.get('q')).toBe('dup')
  expect(submittedUrl.searchParams.get('mode')).toBe('symbol-prefix')
  expect(submittedUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
})

for (const missingFeature of [
  'symbol_name_prefix_top_k',
  'symbol_location_by_id',
] as const) {
  test(`symbol prefix suggestions are gated on both capabilities and send zero requests when ${missingFeature} is missing`, async ({
    page,
  }) => {
    await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
    const locationRequests: URL[] = []
    await installMocks(page, {
      symbolNamePrefixCapability:
        missingFeature !== 'symbol_name_prefix_top_k',
      symbolLocationCapability: missingFeature !== 'symbol_location_by_id',
      symbolNamePrefix: (url) => ({
        json: symbolNamePrefixResponse(
          url.searchParams.get('snapshot_id') ?? '',
          url.searchParams.get('prefix') ?? '',
          [symbolEntry(1, 'should_not_render')],
          false,
          8,
        ),
      }),
      symbolLocation: (url) => {
        locationRequests.push(url)
        return {
          status: 500,
          json: { error: 'unexpected location request', code: 'internal' },
        }
      },
    })
    const req = recordSymbolPrefixSuggestions(page)
    await page.goto(
      `./?q=dup&mode=symbol-prefix&snapshot_id=${SNAPSHOT}`,
    )
    await expect(page.locator('.symbol-prefix-unavailable')).toBeVisible()
    expect(
      await page.locator('#search-mode-symbol-prefix').evaluate(
        (el: HTMLOptionElement) => ({
          disabled: el.disabled,
          hidden: el.hidden,
        }),
      ),
    ).toEqual({ disabled: true, hidden: true })
    const input = page.locator('#search')
    await input.focus()
    await input.fill('shared')
    await page.clock.runFor(1000)
    expect(req.all).toHaveLength(0)
    expect(locationRequests).toHaveLength(0)
    await expect(page.locator('#symbol-prefix-suggestions')).toBeHidden()
    await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(0)
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(new URL(page.url()).searchParams.get('mode')).toBe('symbol-prefix')
  })
}

test('symbol prefix suggestions require symbol-prefix mode, focused input and clear pending/suggestions on mode, focus and empty input changes', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  const locationRequests: URL[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => {
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const prefix = url.searchParams.get('prefix') ?? ''
      if (url.searchParams.get('limit') === '8') {
        return {
          json: symbolNamePrefixResponse(
            snapshot,
            prefix,
            [symbolEntry(6001, `sym_${prefix}`)],
            false,
            8,
          ),
        }
      }
      return {
        json: symbolNamePrefixResponse(snapshot, prefix, [], false, 20),
      }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      return {
        status: 500,
        json: { error: 'unexpected location request', code: 'internal' },
      }
    },
  })
  const req = recordSymbolPrefixSuggestions(page)
  await openApp(page)
  await pauseSuggestionClock(page)
  const input = page.locator('#search')
  const list = page.locator('#symbol-prefix-suggestions')

  // Unfocused input never schedules a request.
  await page.evaluate(() => {
    const active = document.activeElement
    if (active instanceof HTMLElement) active.blur()
  })
  await input.evaluate((el) => {
    const field = el as HTMLInputElement
    field.value = 'unfocused'
    field.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        isComposing: false,
        inputType: 'insertText',
        data: 'unfocused',
      }),
    )
  })
  await page.clock.runFor(1000)
  expect(req.all).toHaveLength(0)
  await expect(list).toBeHidden()

  // Other modes never schedule symbol-prefix suggestions.
  await input.focus()
  await input.fill('shared')
  await page.clock.runFor(1000)
  expect(req.all).toHaveLength(0)
  await expect(list).toBeHidden()

  // Empty input in symbol-prefix mode makes no request.
  await input.fill('')
  await page.selectOption('#search-mode', 'symbol-prefix')
  await page.clock.runFor(1000)
  expect(req.all).toHaveLength(0)
  await expect(list).toBeHidden()

  // Losing focus cancels a pending debounce before it fires.
  await input.fill('shared')
  await page.clock.runFor(100)
  await input.evaluate((el) => (el as HTMLInputElement).blur())
  await page.clock.runFor(1000)
  expect(req.all).toHaveLength(0)
  await expect(list).toBeHidden()

  // Losing focus also closes and invalidates a visible list.
  await input.focus()
  await input.fill('shared')
  await page.clock.runFor(250)
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(1)
  await expect(list).toBeVisible()
  await input.evaluate((el) => (el as HTMLInputElement).blur())
  await expect(list).toBeHidden()
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(0)

  // Mode change closes an open list and stops further scheduling until back.
  await input.focus()
  await input.fill('')
  await input.fill('shared')
  await page.clock.runFor(250)
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(1)
  await page.selectOption('#search-mode', 'full')
  await expect(list).toBeHidden()
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(0)
  const afterMode = req.all.length
  await input.fill('shared')
  await page.clock.runFor(1000)
  expect(req.all).toHaveLength(afterMode)
  await expect(list).toBeHidden()
  expect(locationRequests).toHaveLength(0)
})

test('symbol prefix suggestions stay disabled on unavailable deep-link and history-restored pins and never auto-open on deep links', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  const locationRequests: URL[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => {
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const prefix = url.searchParams.get('prefix') ?? ''
      if (url.searchParams.get('limit') === '8') {
        return {
          json: symbolNamePrefixResponse(
            snapshot,
            prefix,
            [symbolEntry(6101, `sym_${prefix}`)],
            false,
            8,
          ),
        }
      }
      return {
        json: symbolNamePrefixResponse(
          snapshot,
          prefix,
          [symbolEntry(6102, `explicit_${prefix}`)],
          false,
          20,
        ),
      }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      return {
        status: 500,
        json: { error: 'unexpected location request', code: 'internal' },
      }
    },
  })
  const req = recordSymbolPrefixSuggestions(page)
  await openApp(page)
  await pauseSuggestionClock(page)
  const input = page.locator('#search')
  const list = page.locator('#symbol-prefix-suggestions')

  // Bootstrap pinned mismatch: no pin exists and no request/fallback occurs.
  await page.goto(
    `./?q=old&mode=symbol-prefix&snapshot_id=${OLD_SNAPSHOT}`,
  )
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('.snapshot-unavailable')).toContainText(
    `Pinned snapshot ${OLD_SNAPSHOT} is unavailable`,
  )
  expect(req.all).toHaveLength(0)
  await input.focus()
  await input.fill('shared')
  await page.clock.runFor(1000)
  expect(req.all).toHaveLength(0)
  await expect(list).toBeHidden()
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(OLD_SNAPSHOT)

  // History-restored unavailable old pin also sends zero requests and never
  // substitutes the loaded pin; Forward recovers suggestions.
  await page.goto('./')
  await expect(page.locator('#stats')).toContainText('2 files')
  await page.selectOption('#search-mode', 'symbol-prefix')
  await page.evaluate((pinnedUrl) => {
    const currentPath = location.pathname
    history.pushState({}, '', pinnedUrl)
    history.pushState({}, '', currentPath)
  }, `./?q=old&mode=symbol-prefix&snapshot_id=${OLD_SNAPSHOT}`)
  await page.goBack()
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(input).toHaveValue('old')
  await expect(page.locator('#search-mode')).toHaveValue('symbol-prefix')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(OLD_SNAPSHOT)
  const beforeBack = req.all.length
  await input.focus()
  await input.fill('only')
  await page.clock.runFor(1000)
  expect(req.all).toHaveLength(beforeBack)
  await expect(list).toBeHidden()
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(0)
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()

  await page.goForward()
  await expect(page.locator('#stats')).toContainText('2 files')
  await page.selectOption('#search-mode', 'symbol-prefix')
  await input.focus()
  await input.fill('only')
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(1)
  expect(req.suggestions[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(req.suggestions[0].searchParams.get('limit')).toBe('8')
  await expect(page.locator('.symbol-prefix-suggestion .tx')).toHaveText(
    'sym_only · lang c · l1 · container —',
  )
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBeNull()

  // Deep link with a valid pin performs explicit #106 search only (no limit)
  // and never auto-opens/auto-fetches suggestions.
  const beforeDeep = req.all.length
  await page.goto(
    `./?q=${encodeURIComponent('only')}&mode=symbol-prefix&snapshot_id=${SNAPSHOT}`,
  )
  await expect(page.locator('.symbol-prefix-hit .tx')).toContainText(
    'explicit_only',
  )
  await expect(list).toBeHidden()
  expect(req.all).toHaveLength(beforeDeep + 1)
  expect(req.explicit).toHaveLength(1)
  expect(req.explicit[0].searchParams.has('limit')).toBe(false)
  await page.clock.runFor(500)
  expect(req.all).toHaveLength(beforeDeep + 1)
  expect(locationRequests).toHaveLength(0)
})

test('symbol prefix suggestions IME composition cancels pending/in-flight requests and ignores composition keys while searchImeComposing stays active', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  let releaseSlow!: () => void
  let markSlowStarted!: () => void
  const slowGate = new Promise<void>((resolve) => {
    releaseSlow = resolve
  })
  const slowStarted = new Promise<void>((resolve) => {
    markSlowStarted = resolve
  })
  const locationRequests: URL[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefixGate: (url) => {
      if (
        url.searchParams.get('limit') === '8' &&
        url.searchParams.get('prefix') === 'slow'
      ) {
        markSlowStarted()
        return slowGate
      }
      return Promise.resolve()
    },
    symbolNamePrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (url.searchParams.get('limit') === '8') {
        return {
          json: symbolNamePrefixResponse(
            snapshot,
            prefix,
            [symbolEntry(6200, `sym_${prefix}`)],
            false,
            8,
          ),
        }
      }
      return {
        json: symbolNamePrefixResponse(
          snapshot,
          prefix,
          [symbolEntry(6201, 'explicit_zhong')],
          false,
          20,
        ),
      }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      return {
        status: 500,
        json: { error: 'unexpected location request', code: 'internal' },
      }
    },
  })
  const req = recordSymbolPrefixSuggestions(page)
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'symbol-prefix')
  const input = page.locator('#search')
  const list = page.locator('#symbol-prefix-suggestions')
  await input.focus()
  const rootUrl = page.url()

  // A pending debounce is canceled by compositionstart and never fires.
  await input.fill('pend')
  await page.clock.runFor(100)
  await input.dispatchEvent('compositionstart')
  await page.clock.runFor(1000)
  expect(req.all).toHaveLength(0)
  await expect(list).toBeHidden()

  // Input events during composition never schedule requests.
  await input.evaluate((el) => {
    const field = el as HTMLInputElement
    field.value = '中'
    field.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        isComposing: true,
        inputType: 'insertCompositionText',
        data: '中',
      }),
    )
  })
  await page.clock.runFor(1000)
  expect(req.all).toHaveLength(0)

  // IME candidate Enter/Arrow keys never submit/select/locate.
  for (const init of [
    { key: 'Enter', code: 'Enter', keyCode: 229, isComposing: true },
    { key: 'ArrowDown', code: 'ArrowDown', keyCode: 229, isComposing: true },
    { key: 'Enter', code: 'Enter', keyCode: 229, isComposing: false },
  ]) {
    await input.evaluate((el, eventInit) => {
      const event = new KeyboardEvent('keydown', {
        key: eventInit.key,
        code: eventInit.code,
        bubbles: true,
        cancelable: true,
        isComposing: eventInit.isComposing,
      })
      Object.defineProperty(event, 'keyCode', { value: eventInit.keyCode })
      Object.defineProperty(event, 'which', { value: eventInit.keyCode })
      el.dispatchEvent(event)
    }, init)
  }
  await page.clock.runFor(500)
  expect(page.url()).toBe(rootUrl)
  expect(req.all).toHaveLength(0)
  expect(locationRequests).toHaveLength(0)
  await expect(list).toBeHidden()

  // compositionend + input coalesce into exactly one request with literal
  // confirmed text and the current fixed pin.
  await input.evaluate((el) => {
    const field = el as HTMLInputElement
    field.value = '中'
    field.dispatchEvent(
      new CompositionEvent('compositionend', { bubbles: true, data: '中' }),
    )
    field.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        isComposing: false,
        inputType: 'insertCompositionText',
        data: '中',
      }),
    )
  })
  await page.clock.runFor(249)
  expect(req.suggestions).toHaveLength(0)
  await page.clock.runFor(1)
  await expect.poll(() => req.suggestions.length).toBe(1)
  expect(req.suggestions[0].searchParams.get('prefix')).toBe('中')
  expect(req.suggestions[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(req.suggestions[0].searchParams.get('limit')).toBe('8')
  await expect(page.locator('.symbol-prefix-suggestion .tx')).toHaveText(
    'sym_中 · lang c · l1 · container —',
  )
  await page.clock.runFor(500)
  expect(req.suggestions).toHaveLength(1)

  // Starting composition invalidates an in-flight suggestion response.
  await input.fill('slow')
  await page.clock.runFor(250)
  await slowStarted
  await input.dispatchEvent('compositionstart')
  releaseSlow()
  await page.waitForTimeout(100)
  await expect(list).toBeHidden()
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(0)
  expect(req.suggestions).toHaveLength(2)

  await input.evaluate((el) => {
    const field = el as HTMLInputElement
    field.value = 'done'
    field.dispatchEvent(
      new CompositionEvent('compositionend', { bubbles: true, data: 'done' }),
    )
    field.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        isComposing: false,
        inputType: 'insertCompositionText',
        data: 'done',
      }),
    )
  })
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(3)
  expect(req.suggestions[2].searchParams.get('prefix')).toBe('done')
  await expect(page.locator('.symbol-prefix-suggestion .tx')).toHaveText(
    'sym_done · lang c · l1 · container —',
  )

  // With maintained searchImeComposing=true (no compositionend yet), Enter
  // (isComposing=false/keyCode13) and ArrowDown (keyCode40) neither submit,
  // select suggestions nor move focus into results.
  const press = async (key: string, code: string, keyCode: number) => {
    await input.evaluate(
      (el, init) => {
        const event = new KeyboardEvent('keydown', {
          key: init.key,
          code: init.code,
          bubbles: true,
          cancelable: true,
          isComposing: false,
        })
        Object.defineProperty(event, 'keyCode', { value: init.keyCode })
        Object.defineProperty(event, 'which', { value: init.keyCode })
        el.dispatchEvent(event)
      },
      { key, code, keyCode },
    )
  }
  await input.dispatchEvent('compositionstart')
  await input.evaluate((el) => {
    const field = el as HTMLInputElement
    field.value = 'zhong'
    field.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        isComposing: true,
        inputType: 'insertCompositionText',
        data: 'zhong',
      }),
    )
  })
  await press('Enter', 'Enter', 13)
  await press('ArrowDown', 'ArrowDown', 40)
  await page.clock.runFor(1000)
  expect(page.url()).toBe(rootUrl)
  expect(req.suggestions).toHaveLength(3)
  expect(req.explicit).toHaveLength(0)
  expect(locationRequests).toHaveLength(0)
  await expect(input).toBeFocused()
  await expect(page.locator('#welcome')).toBeVisible()
  await expect(list).toBeHidden()

  // compositionend restores suggestions (one request); normal Enter with no
  // active highlight still performs #106 explicit search without limit.
  await input.evaluate((el) => {
    const field = el as HTMLInputElement
    field.dispatchEvent(
      new CompositionEvent('compositionend', {
        bubbles: true,
        data: 'zhong',
      }),
    )
    field.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        isComposing: false,
        inputType: 'insertCompositionText',
        data: 'zhong',
      }),
    )
  })
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(4)
  expect(req.suggestions[3].searchParams.get('prefix')).toBe('zhong')
  await expect(page.locator('.symbol-prefix-suggestion .tx')).toHaveText(
    'sym_zhong · lang c · l1 · container —',
  )
  await input.press('Enter')
  await expect(page.locator('.symbol-prefix-hit .tx')).toContainText(
    'explicit_zhong',
  )
  await expect(list).toBeHidden()
  expect(req.explicit).toHaveLength(1)
  expect([...req.explicit[0].searchParams.keys()].sort()).toEqual([
    'prefix',
    'snapshot_id',
  ])
  expect(req.explicit[0].searchParams.has('limit')).toBe(false)
  const submittedUrl = new URL(page.url())
  expect(submittedUrl.searchParams.get('q')).toBe('zhong')
  expect(submittedUrl.searchParams.get('mode')).toBe('symbol-prefix')
  expect(submittedUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
})

test('symbol prefix suggestions errors stay passive without fallback, retry or side effects', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  const locationRequests: URL[] = []
  const fallbackRequests: string[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (url.searchParams.get('limit') === '8') {
        if (prefix === 'conflict') {
          return {
            status: 409,
            json: { error: 'snapshot mismatch', code: 'snapshot_mismatch' },
          }
        }
        if (prefix === 'fail') {
          return {
            status: 500,
            json: { error: 'suggestion failure', code: 'internal' },
          }
        }
        if (prefix === 'late-pin') {
          return {
            json: symbolNamePrefixResponse(
              'other-snapshot',
              prefix,
              [symbolEntry(6301, 'late_sym')],
              false,
              8,
            ),
          }
        }
        return {
          json: symbolNamePrefixResponse(snapshot, prefix, [], false, 8),
        }
      }
      return {
        json: symbolNamePrefixResponse(snapshot, prefix, [], false, 20),
      }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      return {
        status: 500,
        json: { error: 'unexpected location request', code: 'internal' },
      }
    },
  })
  const req = recordSymbolPrefixSuggestions(page)
  page.on('request', (request) => {
    const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
    if (
      pathname === '/api/v1/symbols' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/files/basename' ||
      pathname === '/api/v1/files/basename-prefix' ||
      pathname === '/api/v1/files/prefix'
    ) {
      fallbackRequests.push(pathname)
    }
  })
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'symbol-prefix')
  const input = page.locator('#search')
  const list = page.locator('#symbol-prefix-suggestions')
  const error = page.locator('.symbol-prefix-suggestion-error')
  await input.focus()
  const beforeUrl = page.url()
  const beforeHistory = await page.evaluate(() => history.length)
  const beforeStats = await page.locator('#stats').innerText()

  await input.fill('conflict')
  await page.clock.runFor(250)
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toContainText(
    'Symbol name prefix suggestions failed (409 snapshot_mismatch); no snapshot fallback was attempted.',
  )
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(0)
  await expect(list).toBeVisible()
  await expect(input).toHaveAttribute('aria-expanded', 'true')
  expect(page.url()).toBe(beforeUrl)
  expect(await page.evaluate(() => history.length)).toBe(beforeHistory)
  expect(await page.locator('#stats').innerText()).toBe(beforeStats)
  await expect(page.locator('#stats button')).toHaveCount(0)
  await expect(page.locator('#welcome')).toBeVisible()
  expect(req.explicit).toHaveLength(0)
  expect(locationRequests).toHaveLength(0)

  await input.fill('fail')
  await page.clock.runFor(250)
  await expect(error).toHaveAttribute('data-http-status', '500')
  await expect(error).toHaveAttribute('data-error-code', 'internal')
  await expect(error).toContainText(
    'Symbol name prefix suggestions failed (500 internal).',
  )
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(0)
  await expect(list).toBeVisible()
  expect(page.url()).toBe(beforeUrl)
  expect(await page.evaluate(() => history.length)).toBe(beforeHistory)
  expect(await page.locator('#stats').innerText()).toBe(beforeStats)

  await input.fill('late-pin')
  await page.clock.runFor(250)
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toContainText('no snapshot fallback was attempted')
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(0)
  await expect(list).toBeVisible()
  expect(page.url()).toBe(beforeUrl)
  expect(await page.evaluate(() => history.length)).toBe(beforeHistory)
  expect(await page.locator('#stats').innerText()).toBe(beforeStats)

  await input.fill('missing')
  await page.clock.runFor(250)
  await expect(list).toBeHidden()
  await expect(error).toHaveCount(0)
  await page.clock.runFor(900)
  expect(req.suggestions).toHaveLength(4)
  for (const request of req.suggestions) {
    expect([...request.searchParams.keys()].sort()).toEqual([
      'limit',
      'prefix',
      'snapshot_id',
    ])
    expect(request.searchParams.get('limit')).toBe('8')
    expect(request.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  }
  expect(req.explicit).toHaveLength(0)
  expect(locationRequests).toHaveLength(0)
  expect(fallbackRequests).toEqual([])
})

test('symbol prefix suggestion selection failures preserve suggestions and allow retry after file 503', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  const entries = [
    symbolEntry(4101, 'noread_sym'),
    symbolEntry(4102, 'missing_sym'),
    symbolEntry(4103, 'filefail_sym'),
  ]
  const locationRequests: URL[] = []
  const fileRequests: URL[] = []
  let defsAttempts = 0
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => ({
      json: symbolNamePrefixResponse(
        url.searchParams.get('snapshot_id') ?? '',
        url.searchParams.get('prefix') ?? '',
        entries,
        false,
        8,
      ),
    }),
    symbolLocation: (url) => {
      locationRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const id = Number(url.searchParams.get('symbol_id'))
      const entry = entries.find((item) => item.symbol_id === id)!
      if (id === 4101) {
        return {
          json: {
            snapshot_id: snapshot,
            symbol_id: id,
            name: entry.name,
            scheme: entry.scheme,
            kind: entry.kind,
            lang: entry.lang,
            container: entry.container,
            status: 'no_readable_location',
          },
        }
      }
      if (id === 4102) {
        return {
          status: 404,
          json: { error: 'symbol not found', code: 'not_found' },
        }
      }
      return {
        json: symbolLocationLocated(snapshot, 4103, entry, {
          path: 'src/defs.c',
          role: 'declaration',
          line: 1,
        }),
      }
    },
  })
  await page.route('**/api/v1/file**', async (route) => {
    const url = new URL(route.request().url())
    if (
      url.pathname.replace(/^\/openxref/, '') === '/api/v1/file' &&
      url.searchParams.get('path') === 'src/defs.c'
    ) {
      defsAttempts += 1
      if (defsAttempts === 1) {
        await route.fulfill({
          status: 503,
          json: {
            error: 'temporary file read failure',
            code: 'unavailable',
          },
        })
        return
      }
    }
    await route.fallback()
  })
  const req = recordSymbolPrefixSuggestions(page)
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/file') {
      fileRequests.push(url)
    }
  })
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'symbol-prefix')
  const input = page.locator('#search')
  const list = page.locator('#symbol-prefix-suggestions')
  await input.focus()
  await input.fill('case')
  await page.clock.runFor(250)
  const rows = page.locator('.symbol-prefix-suggestion')
  await expect(rows).toHaveCount(3)
  const beforeUrl = page.url()
  const beforeHistory = await page.evaluate(() => history.length)

  // Known identity with no readable location keeps suggestions open/retryable.
  await rows.nth(0).click()
  const noReadable = list.locator('.symbol-location-no-readable')
  await expect(noReadable).toBeVisible()
  await expect(noReadable).toHaveAttribute(
    'data-location-status',
    'no_readable_location',
  )
  await expect(noReadable).toHaveAttribute('data-symbol-id', '4101')
  await expect(noReadable).toContainText('No readable location for noread_sym')
  await expect(noReadable).toContainText('candidate list is preserved')
  await expect(list).toBeVisible()
  await expect(rows).toHaveCount(3)
  await expect(input).toBeFocused()
  expect(page.url()).toBe(beforeUrl)
  expect(await page.evaluate(() => history.length)).toBe(beforeHistory)
  expect(fileRequests).toHaveLength(0)
  expect(locationRequests).toHaveLength(1)

  // 404 not_found keeps suggestions and replaces the prior status.
  await rows.nth(1).click()
  const notFound = list.locator(
    '.symbol-location-error.symbol-location-not-found',
  )
  await expect(notFound).toBeVisible()
  await expect(notFound).toHaveAttribute('data-http-status', '404')
  await expect(notFound).toHaveAttribute('data-error-code', 'not_found')
  await expect(notFound).toContainText('Symbol location not found (404 not_found)')
  await expect(list.locator('.symbol-location-no-readable')).toHaveCount(0)
  await expect(rows).toHaveCount(3)
  await expect(list).toBeVisible()
  await expect(input).toBeFocused()
  expect(page.url()).toBe(beforeUrl)
  expect(await page.evaluate(() => history.length)).toBe(beforeHistory)
  expect(fileRequests).toHaveLength(0)

  // File 503 keeps suggestions retryable with candidate pin/URL unchanged.
  await rows.nth(2).click()
  const fileError = list.locator(
    '.symbol-location-error.symbol-location-failed.symbol-location-file-error',
  )
  await expect(fileError).toBeVisible()
  await expect(fileError).toHaveAttribute('data-failure-stage', 'file')
  await expect(fileError).toHaveAttribute('data-http-status', '503')
  await expect(fileError).toHaveAttribute('data-error-code', 'unavailable')
  await expect(fileError).toContainText('Symbol file open failed (503 unavailable)')
  await expect(fileError).toContainText('candidate list is preserved')
  await expect(rows).toHaveCount(3)
  await expect(list).toBeVisible()
  await expect(input).toBeFocused()
  await expect(page.locator('#editor')).toBeHidden()
  expect(page.url()).toBe(beforeUrl)
  expect(await page.evaluate(() => history.length)).toBe(beforeHistory)
  const fileUrlBeforeRetry = page.url()
  expect(defsAttempts).toBe(1)

  // Re-selecting the preserved suggestion retries #105/file and succeeds.
  await rows.nth(2).click()
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('src/defs.c')
  await expect(
    page.locator('#symbol-location-context .symbol-location-role'),
  ).toHaveText('declaration')
  await expect(list).toBeHidden()
  expect(defsAttempts).toBe(2)
  expect(locationRequests).toHaveLength(4)
  expect(fileRequests).toHaveLength(2)
  expect(fileRequests[1].searchParams.get('path')).toBe('src/defs.c')
  expect(fileRequests[1].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  const url = new URL(page.url())
  expect(url.searchParams.get('path')).toBe('src/defs.c')
  expect(url.searchParams.get('line')).toBe('1')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(url.searchParams.get('q')).toBeNull()
  expect(fileUrlBeforeRetry).not.toBe(page.url())
  expect(req.explicit).toHaveLength(0)
  for (const request of locationRequests) {
    expect([...request.searchParams.keys()].sort()).toEqual([
      'snapshot_id',
      'symbol_id',
    ])
  }
})

test('symbol prefix suggestions stay passive over committed #106 candidate results', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  const committed = [
    symbolEntry(6501, 'committed_a'),
    symbolEntry(6502, 'committed_b'),
  ]
  const locationRequests: URL[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => {
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const prefix = url.searchParams.get('prefix') ?? ''
      if (url.searchParams.get('limit') === '8') {
        return {
          json: symbolNamePrefixResponse(
            snapshot,
            prefix,
            [symbolEntry(6503, `draft_${prefix}`)],
            false,
            8,
          ),
        }
      }
      return {
        json: symbolNamePrefixResponse(snapshot, prefix, committed, false, 20),
      }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      return {
        json: symbolLocationLocated(
          url.searchParams.get('snapshot_id') ?? '',
          6501,
          committed[0],
          { path: 'src/defs.c', role: 'definition', line: 1 },
        ),
      }
    },
  })
  const req = recordSymbolPrefixSuggestions(page)
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'symbol-prefix')
  const input = page.locator('#search')
  const list = page.locator('#symbol-prefix-suggestions')
  await input.focus()
  await input.fill('committed')
  await input.press('Enter')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(2)
  await expect(page.locator('.symbol-prefix-hit .tx')).toHaveText([
    'committed_a · lang c · l1 · container —',
    'committed_b · lang c · l1 · container —',
  ])
  const committedUrl = page.url()
  const committedMeta = await page.locator('.meta').innerText()
  const committedHistory = await page.evaluate(() => history.length)
  expect(req.explicit).toHaveLength(1)
  expect(req.explicit[0].searchParams.has('limit')).toBe(false)

  // Typing a draft opens suggestions without touching committed results,
  // metadata, URL, history or issuing #105.
  await input.fill('draft')
  await page.clock.runFor(250)
  await expect(list).toBeVisible()
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(1)
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(2)
  await expect(page.locator('.symbol-prefix-hit .tx')).toHaveText([
    'committed_a · lang c · l1 · container —',
    'committed_b · lang c · l1 · container —',
  ])
  await expect(page.locator('.meta')).toHaveText(committedMeta)
  expect(page.url()).toBe(committedUrl)
  expect(await page.evaluate(() => history.length)).toBe(committedHistory)
  expect(locationRequests).toHaveLength(0)

  // Esc only closes suggestions; the committed rows remain usable.
  await input.press('Escape')
  await expect(list).toBeHidden()
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(2)
  expect(page.url()).toBe(committedUrl)
  await page.locator('.symbol-prefix-hit').first().click()
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('src/defs.c')
  expect(locationRequests).toHaveLength(1)
  expect(locationRequests[0].searchParams.get('symbol_id')).toBe('6501')
})

test('symbol prefix suggestion slow candidate responses are dropped across input, mode, focus and history changes', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  interface Gate {
    promise: Promise<void>
    release: () => void
    started: Promise<void>
    markStarted: () => void
  }
  const makeGate = (): Gate => {
    let release!: () => void
    let markStarted!: () => void
    const promise = new Promise<void>((resolve) => {
      release = resolve
    })
    const started = new Promise<void>((resolve) => {
      markStarted = resolve
    })
    return { promise, release, started, markStarted }
  }
  let armed: Gate | null = null
  const arm = () => {
    const gate = makeGate()
    armed = gate
    return gate
  }
  const locationRequests: URL[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefixGate: async (url) => {
      if (
        url.searchParams.get('limit') === '8' &&
        armed !== null
      ) {
        const gate = armed
        armed = null
        gate.markStarted()
        await gate.promise
      }
    },
    symbolNamePrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (url.searchParams.get('limit') === '8') {
        return {
          json: symbolNamePrefixResponse(
            snapshot,
            prefix,
            [symbolEntry(5000, `sym_${prefix}`)],
            false,
            8,
          ),
        }
      }
      return {
        json: symbolNamePrefixResponse(
          snapshot,
          prefix,
          [symbolEntry(5001, 'explicit_row')],
          false,
          20,
        ),
      }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      return {
        status: 500,
        json: { error: 'unexpected location request', code: 'internal' },
      }
    },
  })
  const req = recordSymbolPrefixSuggestions(page)
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'symbol-prefix')
  const input = page.locator('#search')
  const list = page.locator('#symbol-prefix-suggestions')
  const rows = page.locator('.symbol-prefix-suggestion')
  await input.focus()
  const rootUrl = page.url()
  const rootHistory = await page.evaluate(() => history.length)

  // 1) Old delayed response cannot overwrite a newer prefix result.
  let gate = arm()
  await input.fill('slow-one')
  await page.clock.runFor(250)
  await gate.started
  await input.fill('fresh-one')
  await page.clock.runFor(250)
  await expect.poll(() => req.suggestions.length).toBe(2)
  await expect(rows).toHaveCount(1)
  await expect(rows.locator('.tx')).toHaveText(
    'sym_fresh-one · lang c · l1 · container —',
  )
  gate.release()
  await page.waitForTimeout(120)
  await expect(rows).toHaveCount(1)
  await expect(rows.locator('.tx')).toHaveText(
    'sym_fresh-one · lang c · l1 · container —',
  )
  expect(req.suggestions).toHaveLength(2)
  expect(locationRequests).toHaveLength(0)
  expect(page.url()).toBe(rootUrl)

  // 2) Clearing the input drops a pending slow response and hides the list.
  gate = arm()
  await input.fill('')
  await input.fill('slow-two')
  await page.clock.runFor(250)
  await gate.started
  await input.fill('')
  await page.clock.runFor(250)
  await expect(list).toBeHidden()
  gate.release()
  await page.waitForTimeout(120)
  await expect(list).toBeHidden()
  await expect(rows).toHaveCount(0)
  expect(req.suggestions).toHaveLength(3)
  expect(page.url()).toBe(rootUrl)
  expect(await page.evaluate(() => history.length)).toBe(rootHistory)

  // 3) Switching mode drops a pending slow response without reviving rows.
  gate = arm()
  await input.fill('slow-three')
  await page.clock.runFor(250)
  await gate.started
  await page.selectOption('#search-mode', 'full')
  await expect(list).toBeHidden()
  gate.release()
  await page.waitForTimeout(120)
  await expect(list).toBeHidden()
  await expect(rows).toHaveCount(0)
  await expect(page.locator('.hit').first()).toBeVisible()
  expect(req.suggestions).toHaveLength(4)
  let url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('slow-three')
  expect(url.searchParams.get('mode')).toBeNull()

  // 4) Losing focus drops a pending slow response.
  await input.fill('')
  await page.selectOption('#search-mode', 'symbol-prefix')
  await input.focus()
  gate = arm()
  await input.fill('slow-four')
  await page.clock.runFor(250)
  await gate.started
  await input.evaluate((el) => (el as HTMLInputElement).blur())
  await expect(list).toBeHidden()
  gate.release()
  await page.waitForTimeout(120)
  await expect(list).toBeHidden()
  await expect(rows).toHaveCount(0)
  expect(req.suggestions).toHaveLength(5)

  // 5) Back/history restoration invalidates visible suggestions.
  await input.focus()
  await input.fill('visible')
  await page.clock.runFor(250)
  await expect(rows).toHaveCount(1)
  const beforeBack = req.all.length
  await page.goBack()
  await expect(list).toBeHidden()
  await expect(rows).toHaveCount(0)
  expect(req.all).toHaveLength(beforeBack)
  expect(locationRequests).toHaveLength(0)
  expect(new URL(page.url()).searchParams.get('mode')).toBeNull()
})

test('symbol prefix suggestion slow location and file responses are dropped after another selection, input change or mode change', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  interface Gate {
    promise: Promise<void>
    release: () => void
    started: Promise<void>
    markStarted: () => void
  }
  const makeGate = (): Gate => {
    let release!: () => void
    let markStarted!: () => void
    const promise = new Promise<void>((resolve) => {
      release = resolve
    })
    const started = new Promise<void>((resolve) => {
      markStarted = resolve
    })
    return { promise, release, started, markStarted }
  }
  const locationGates = new Map<string, Gate>()
  const fileGates = new Map<string, Gate>()
  const entries = {
    raceA: symbolEntry(5101, 'race_a'),
    raceB: symbolEntry(5102, 'race_b'),
    fileSlow: symbolEntry(5103, 'file_slow'),
    fresh: symbolEntry(5104, 'fresh_sym'),
  }
  const locationRequests: URL[] = []
  const locationHttpRequests: URL[] = []
  const fileRequests: URL[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => {
      const prefix = url.searchParams.get('prefix') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (url.searchParams.get('limit') === '8') {
        if (prefix === 'race') {
          return {
            json: symbolNamePrefixResponse(
              snapshot,
              prefix,
              [entries.raceA, entries.raceB],
              false,
              8,
            ),
          }
        }
        if (prefix === 'fileslow') {
          return {
            json: symbolNamePrefixResponse(
              snapshot,
              prefix,
              [entries.fileSlow],
              false,
              8,
            ),
          }
        }
        if (prefix === 'fresh') {
          return {
            json: symbolNamePrefixResponse(
              snapshot,
              prefix,
              [entries.fresh],
              false,
              8,
            ),
          }
        }
        return {
          json: symbolNamePrefixResponse(snapshot, prefix, [], false, 8),
        }
      }
      return {
        json: symbolNamePrefixResponse(snapshot, prefix, [], false, 20),
      }
    },
    symbolLocationGate: async (url) => {
      const gate = locationGates.get(
        url.searchParams.get('symbol_id') ?? '',
      )
      if (gate) {
        gate.markStarted()
        await gate.promise
      }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const id = Number(url.searchParams.get('symbol_id'))
      if (id === 5101) {
        return {
          json: symbolLocationLocated(snapshot, 5101, entries.raceA, {
            path: 'src/defs.c',
            role: 'definition',
            line: 1,
          }),
        }
      }
      if (id === 5102) {
        return {
          json: symbolLocationLocated(snapshot, 5102, entries.raceB, {
            path: 'src/include.c',
            role: 'declaration',
            line: 2,
          }),
        }
      }
      if (id === 5103) {
        return {
          json: symbolLocationLocated(snapshot, 5103, entries.fileSlow, {
            path: 'src/two.c',
            role: 'definition',
            line: 2,
          }),
        }
      }
      return {
        json: symbolLocationLocated(snapshot, 5104, entries.fresh, {
          path: 'src/include.c',
          role: 'definition',
          line: 1,
        }),
      }
    },
  })
  await page.route('**/api/v1/file**', async (route) => {
    const url = new URL(route.request().url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/file') {
      const gate = fileGates.get(url.searchParams.get('path') ?? '')
      if (gate) {
        gate.markStarted()
        await gate.promise
      }
    }
    await route.fallback()
  })
  page.on('request', (request) => {
    const url = new URL(request.url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/symbols/location') {
      locationHttpRequests.push(url)
    }
    if (pathname === '/api/v1/file') {
      fileRequests.push(url)
    }
  })
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'symbol-prefix')
  const input = page.locator('#search')
  const list = page.locator('#symbol-prefix-suggestions')
  const rows = page.locator('.symbol-prefix-suggestion')
  await input.focus()
  const rootUrl = page.url()
  const rootHistory = await page.evaluate(() => history.length)

  // 1) A newer explicit suggestion selection wins; late location A is dropped.
  await input.fill('race')
  await page.clock.runFor(250)
  await expect(rows).toHaveCount(2)
  const gateA = makeGate()
  locationGates.set('5101', gateA)
  await rows.nth(0).click()
  await gateA.started
  locationGates.delete('5101')
  await expect(list.locator('.symbol-prefix-suggestion-loading')).toBeVisible()
  await expect(list.locator('.symbol-prefix-suggestion-loading')).toContainText(
    'Locating race_a in snapshot',
  )
  await expect(rows).toHaveCount(2)
  await expect(list).toBeVisible()
  expect(page.url()).toBe(rootUrl)
  expect(await page.evaluate(() => history.length)).toBe(rootHistory)
  expect(locationHttpRequests).toHaveLength(1)
  expect(fileRequests).toHaveLength(0)
  await rows.nth(1).click()
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('src/include.c')
  await expect(
    page.locator('#symbol-location-context .symbol-location-role'),
  ).toHaveText('declaration')
  await expect(page.locator('#symbol-location-context')).toHaveAttribute(
    'data-symbol-id',
    '5102',
  )
  await expect(list).toBeHidden()
  expect(locationHttpRequests).toHaveLength(2)
  expect(fileRequests).toHaveLength(1)
  expect(fileRequests[0].searchParams.get('path')).toBe('src/include.c')
  expect(fileRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  gateA.release()
  await page.waitForTimeout(150)
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('src/include.c')
  await expect(
    page.locator('#symbol-location-context .symbol-location-role'),
  ).toHaveText('declaration')
  await expect(page.locator('#symbol-location-context')).toHaveAttribute(
    'data-symbol-id',
    '5102',
  )
  expect(fileRequests).toHaveLength(1)
  expect(new URL(page.url()).searchParams.get('path')).toBe('src/include.c')
  expect(new URL(page.url()).searchParams.get('line')).toBe('2')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // 2) Typing a new prefix while location A is pending drops A and keeps the
  // new suggestions; no file/history/URL side effect occurs.
  await page.goBack()
  await expect(page.locator('#welcome')).toBeVisible()
  await input.focus()
  await input.fill('race')
  await page.clock.runFor(250)
  await expect(rows).toHaveCount(2)
  const raceUrl = page.url()
  const raceHistory = await page.evaluate(() => history.length)
  const gateB = makeGate()
  locationGates.set('5101', gateB)
  await rows.nth(0).click()
  await gateB.started
  locationGates.delete('5101')
  expect(locationHttpRequests).toHaveLength(3)
  await input.fill('fresh')
  await page.clock.runFor(250)
  await expect(rows).toHaveCount(1)
  await expect(rows.locator('.tx')).toHaveText(
    'fresh_sym · lang c · l1 · container —',
  )
  gateB.release()
  await page.waitForTimeout(150)
  await expect(list).toBeVisible()
  await expect(rows).toHaveCount(1)
  await expect(rows.locator('.tx')).toHaveText(
    'fresh_sym · lang c · l1 · container —',
  )
  await expect(page.locator('#editor')).toBeHidden()
  await expect(page.locator('#filebar')).toBeHidden()
  await expect(page.locator('#symbol-location-context')).toBeHidden()
  expect(page.url()).toBe(raceUrl)
  expect(await page.evaluate(() => history.length)).toBe(raceHistory)
  expect(fileRequests).toHaveLength(1)
  expect(locationHttpRequests).toHaveLength(3)

  // 3) A slow deferred /file response after suggestion selection is dropped
  // when the input changes; suggestions for the new prefix stay usable.
  await input.fill('fileslow')
  await page.clock.runFor(250)
  await expect(rows).toHaveCount(1)
  const gateFile = makeGate()
  fileGates.set('src/two.c', gateFile)
  await rows.nth(0).click()
  await gateFile.started
  fileGates.delete('src/two.c')
  await expect(list).toBeVisible()
  await expect(list.locator('.symbol-prefix-suggestion-loading')).toBeVisible()
  await expect(page.locator('#editor')).toBeHidden()
  expect(locationHttpRequests).toHaveLength(4)
  expect(fileRequests).toHaveLength(2)
  await input.fill('fresh')
  await page.clock.runFor(250)
  await expect(rows).toHaveCount(1)
  await expect(rows.locator('.tx')).toHaveText(
    'fresh_sym · lang c · l1 · container —',
  )
  gateFile.release()
  await page.waitForTimeout(150)
  await expect(list).toBeVisible()
  await expect(rows).toHaveCount(1)
  await expect(page.locator('#editor')).toBeHidden()
  await expect(page.locator('#filebar')).toBeHidden()
  await expect(page.locator('#symbol-location-context')).toBeHidden()
  await expect(page.locator('.symbol-location-message')).toHaveCount(0)
  expect(page.url()).toBe(raceUrl)
  expect(await page.evaluate(() => history.length)).toBe(raceHistory)
  expect(fileRequests).toHaveLength(2)
  expect(locationHttpRequests).toHaveLength(4)

  // 4) Switching mode while a deferred /file response is pending prevents the
  // late response from opening the old fixed-snapshot file view.
  await input.fill('fileslow')
  await page.clock.runFor(250)
  await expect(rows).toHaveCount(1)
  const gateFile2 = makeGate()
  fileGates.set('src/two.c', gateFile2)
  await rows.nth(0).click()
  await gateFile2.started
  fileGates.delete('src/two.c')
  expect(locationHttpRequests).toHaveLength(5)
  expect(fileRequests).toHaveLength(3)
  await page.selectOption('#search-mode', 'full')
  await expect(page.locator('.hit').first()).toBeVisible()
  const fullUrl = page.url()
  gateFile2.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.hit').first()).toBeVisible()
  await expect(page.locator('#editor')).toBeHidden()
  await expect(page.locator('#filebar')).toBeHidden()
  await expect(page.locator('#symbol-location-context')).toBeHidden()
  await expect(list).toBeHidden()
  await expect(page.locator('.symbol-location-message')).toHaveCount(0)
  expect(page.url()).toBe(fullUrl)
  expect(fileRequests).toHaveLength(3)
  expect(new URL(page.url()).searchParams.get('mode')).toBeNull()
  expect(new URL(page.url()).searchParams.get('q')).toBe('fileslow')
})

test('cross-entry symbol location loading state is released per request and late manual A leaves no stale prompt after suggestion B fails', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  interface Gate {
    promise: Promise<void>
    release: () => void
    started: Promise<void>
    markStarted: () => void
  }
  const makeGate = (): Gate => {
    let release!: () => void
    let markStarted!: () => void
    const promise = new Promise<void>((resolve) => {
      release = resolve
    })
    const started = new Promise<void>((resolve) => {
      markStarted = resolve
    })
    return { promise, release, started, markStarted }
  }
  const manualA = symbolEntry(7001, 'manual_a')
  const suggestionB = symbolEntry(7002, 'sugg_b')
  const gateA = makeGate()
  const locationRequests: URL[] = []
  const locationHttpRequests: URL[] = []
  const fileRequests: URL[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => {
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const prefix = url.searchParams.get('prefix') ?? ''
      if (url.searchParams.get('limit') === '8') {
        if (prefix === 'sugg') {
          return {
            json: symbolNamePrefixResponse(
              snapshot,
              prefix,
              [suggestionB],
              false,
              8,
            ),
          }
        }
        return { json: symbolNamePrefixResponse(snapshot, prefix, [], false, 8) }
      }
      if (prefix === 'manual') {
        return {
          json: symbolNamePrefixResponse(
            snapshot,
            prefix,
            [manualA],
            false,
            20,
          ),
        }
      }
      return { json: symbolNamePrefixResponse(snapshot, prefix, [], false, 20) }
    },
    symbolLocationGate: async (url) => {
      if (url.searchParams.get('symbol_id') === '7001') {
        gateA.markStarted()
        await gateA.promise
      }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const id = Number(url.searchParams.get('symbol_id'))
      if (id === 7001) {
        return {
          json: symbolLocationLocated(snapshot, 7001, manualA, {
            path: 'src/defs.c',
            role: 'definition',
            line: 1,
          }),
        }
      }
      return {
        json: {
          snapshot_id: snapshot,
          symbol_id: id,
          name: suggestionB.name,
          scheme: suggestionB.scheme,
          kind: suggestionB.kind,
          lang: suggestionB.lang,
          container: suggestionB.container,
          status: 'no_readable_location',
        },
      }
    },
  })
  page.on('request', (request) => {
    const url = new URL(request.url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/symbols/location') {
      locationHttpRequests.push(url)
    }
    if (pathname === '/api/v1/file') {
      fileRequests.push(url)
    }
  })
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'symbol-prefix')
  const input = page.locator('#search')
  await input.focus()
  await input.fill('manual')
  await input.press('Enter')
  const manualRow = page.locator('.symbol-prefix-hit[data-symbol-id="7001"]')
  await expect(manualRow).toHaveCount(1)
  await expect(manualRow.locator('.tx')).toContainText('manual_a')
  const searchUrl = page.url()
  const searchHistory = await page.evaluate(() => history.length)

  // Manual A is in flight with its own loading node and row busy state.
  await manualRow.click()
  await gateA.started
  const resultsLoading = page.locator('#results .symbol-location-loading')
  await expect(resultsLoading).toBeVisible()
  await expect(resultsLoading).toContainText('Locating manual_a in snapshot')
  await expect(manualRow).toHaveAttribute('aria-busy', 'true')
  expect(locationHttpRequests).toHaveLength(1)
  expect(fileRequests).toHaveLength(0)

  // Select suggestion B from the other entry point while A is still pending.
  await input.focus()
  await input.fill('sugg')
  await page.clock.runFor(250)
  const suggestionRows = page.locator('.symbol-prefix-suggestion')
  await expect(suggestionRows).toHaveCount(1)
  await expect(page.locator('#results .symbol-location-loading')).toHaveCount(1)
  await suggestionRows.click()
  const suggestionNoReadable = page.locator(
    '#symbol-prefix-suggestions .symbol-location-no-readable',
  )
  await expect(suggestionNoReadable).toBeVisible()
  await expect(suggestionNoReadable).toHaveAttribute('data-symbol-id', '7002')
  await expect(suggestionNoReadable).toContainText('No readable location for sugg_b')
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(1)
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(1)
  await expect(page.locator('.symbol-prefix-hit .tx')).toContainText('manual_a')
  await expect(manualRow).not.toHaveAttribute('aria-busy', 'true')
  await expect(page.locator('.symbol-location-loading')).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('Locating manual_a')
  await expect(page.locator('#editor')).toBeHidden()
  await expect(page.locator('#filebar')).toBeHidden()
  expect(page.url()).toBe(searchUrl)
  expect(await page.evaluate(() => history.length)).toBe(searchHistory)
  expect(locationHttpRequests).toHaveLength(2)
  expect(locationRequests).toHaveLength(1)
  expect(fileRequests).toHaveLength(0)

  // Release late manual A: it must not resurrect its loading prompt, open a
  // file, clear B's error/row, or change URL/history.
  gateA.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.symbol-location-loading')).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('Locating manual_a')
  await expect(suggestionNoReadable).toBeVisible()
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(1)
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(1)
  await expect(page.locator('.symbol-prefix-hit .tx')).toContainText('manual_a')
  await expect(manualRow).not.toHaveAttribute('aria-busy', 'true')
  await expect(page.locator('#editor')).toBeHidden()
  await expect(page.locator('#filebar')).toBeHidden()
  expect(page.url()).toBe(searchUrl)
  expect(await page.evaluate(() => history.length)).toBe(searchHistory)
  expect(locationHttpRequests).toHaveLength(2)
  expect(locationRequests).toHaveLength(2)
  expect(fileRequests).toHaveLength(0)
})

test('cross-entry suggestion success releases manual loading and late manual A cannot leave stale prompt or replace the file view', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  interface Gate {
    promise: Promise<void>
    release: () => void
    started: Promise<void>
    markStarted: () => void
  }
  const makeGate = (): Gate => {
    let release!: () => void
    let markStarted!: () => void
    const promise = new Promise<void>((resolve) => {
      release = resolve
    })
    const started = new Promise<void>((resolve) => {
      markStarted = resolve
    })
    return { promise, release, started, markStarted }
  }
  const manualC = symbolEntry(7003, 'manual_c')
  const suggestionD = symbolEntry(7004, 'sugg_d')
  const gateC = makeGate()
  const locationHttpRequests: URL[] = []
  const fileRequests: URL[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => {
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const prefix = url.searchParams.get('prefix') ?? ''
      if (url.searchParams.get('limit') === '8') {
        if (prefix === 'sugg2') {
          return {
            json: symbolNamePrefixResponse(
              snapshot,
              prefix,
              [suggestionD],
              false,
              8,
            ),
          }
        }
        return { json: symbolNamePrefixResponse(snapshot, prefix, [], false, 8) }
      }
      if (prefix === 'manual2') {
        return {
          json: symbolNamePrefixResponse(
            snapshot,
            prefix,
            [manualC],
            false,
            20,
          ),
        }
      }
      return { json: symbolNamePrefixResponse(snapshot, prefix, [], false, 20) }
    },
    symbolLocationGate: async (url) => {
      if (url.searchParams.get('symbol_id') === '7003') {
        gateC.markStarted()
        await gateC.promise
      }
    },
    symbolLocation: (url) => {
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const id = Number(url.searchParams.get('symbol_id'))
      if (id === 7003) {
        return {
          json: symbolLocationLocated(snapshot, 7003, manualC, {
            path: 'src/defs.c',
            role: 'definition',
            line: 1,
          }),
        }
      }
      return {
        json: symbolLocationLocated(snapshot, 7004, suggestionD, {
          path: 'src/include.c',
          role: 'declaration',
          line: 2,
        }),
      }
    },
  })
  page.on('request', (request) => {
    const url = new URL(request.url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/symbols/location') {
      locationHttpRequests.push(url)
    }
    if (pathname === '/api/v1/file') {
      fileRequests.push(url)
    }
  })
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'symbol-prefix')
  const input = page.locator('#search')
  await input.focus()
  await input.fill('manual2')
  await input.press('Enter')
  const manualRow = page.locator('.symbol-prefix-hit[data-symbol-id="7003"]')
  await expect(manualRow).toHaveCount(1)

  await manualRow.click()
  await gateC.started
  await expect(page.locator('#results .symbol-location-loading')).toContainText(
    'Locating manual_c in snapshot',
  )
  await expect(manualRow).toHaveAttribute('aria-busy', 'true')
  expect(locationHttpRequests).toHaveLength(1)

  await input.focus()
  await input.fill('sugg2')
  await page.clock.runFor(250)
  const suggestionRows = page.locator('.symbol-prefix-suggestion')
  await expect(suggestionRows).toHaveCount(1)
  await suggestionRows.click()
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('src/include.c')
  await expect(
    page.locator('#symbol-location-context .symbol-location-role'),
  ).toHaveText('declaration')
  await expect(page.locator('#symbol-location-context')).toHaveAttribute(
    'data-symbol-id',
    '7004',
  )
  await expect(page.locator('#symbol-prefix-suggestions')).toBeHidden()
  await expect(page.locator('.symbol-location-loading')).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('Locating manual_c')
  await expect(manualRow).not.toHaveAttribute('aria-busy', 'true')
  expect(locationHttpRequests).toHaveLength(2)
  expect(fileRequests).toHaveLength(1)
  expect(fileRequests[0].searchParams.get('path')).toBe('src/include.c')
  expect(fileRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  let url = new URL(page.url())
  expect(url.searchParams.get('path')).toBe('src/include.c')
  expect(url.searchParams.get('line')).toBe('2')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  const fileUrl = page.url()
  const fileHistory = await page.evaluate(() => history.length)

  gateC.release()
  await page.waitForTimeout(150)
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('src/include.c')
  await expect(page.locator('#filebar')).not.toContainText('src/defs.c')
  await expect(
    page.locator('#symbol-location-context .symbol-location-role'),
  ).toHaveText('declaration')
  await expect(page.locator('#symbol-location-context')).toHaveAttribute(
    'data-symbol-id',
    '7004',
  )
  await expect(page.locator('.symbol-location-loading')).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('Locating manual_c')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(1)
  expect(locationHttpRequests).toHaveLength(2)
  expect(fileRequests).toHaveLength(1)
  expect(page.url()).toBe(fileUrl)
  expect(await page.evaluate(() => history.length)).toBe(fileHistory)
})

test('late symbol location finally does not clear a newer request busy state on the same manual row', async ({
  page,
}) => {
  await page.clock.install({ time: new Date('2025-12-31T23:59:00Z') })
  interface Gate {
    promise: Promise<void>
    release: () => void
    started: Promise<void>
    markStarted: () => void
  }
  const makeGate = (): Gate => {
    let release!: () => void
    let markStarted!: () => void
    const promise = new Promise<void>((resolve) => {
      release = resolve
    })
    const started = new Promise<void>((resolve) => {
      markStarted = resolve
    })
    return { promise, release, started, markStarted }
  }
  const manualRetry = symbolEntry(7005, 'manual_retry')
  const suggestionB = symbolEntry(7006, 'sugg_close')
  const gate1 = makeGate()
  const gate2 = makeGate()
  let gateCount = 0
  const locationHttpRequests: URL[] = []
  const fileRequests: URL[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => {
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const prefix = url.searchParams.get('prefix') ?? ''
      if (url.searchParams.get('limit') === '8') {
        if (prefix === 'sugg') {
          return {
            json: symbolNamePrefixResponse(
              snapshot,
              prefix,
              [suggestionB],
              false,
              8,
            ),
          }
        }
        return { json: symbolNamePrefixResponse(snapshot, prefix, [], false, 8) }
      }
      if (prefix === 'manual') {
        return {
          json: symbolNamePrefixResponse(
            snapshot,
            prefix,
            [manualRetry],
            false,
            20,
          ),
        }
      }
      return { json: symbolNamePrefixResponse(snapshot, prefix, [], false, 20) }
    },
    symbolLocationGate: async (url) => {
      if (url.searchParams.get('symbol_id') === '7005') {
        gateCount += 1
        if (gateCount === 1) {
          gate1.markStarted()
          await gate1.promise
        } else if (gateCount === 2) {
          gate2.markStarted()
          await gate2.promise
        }
      }
    },
    symbolLocation: (url) => {
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const id = Number(url.searchParams.get('symbol_id'))
      if (id === 7005) {
        return {
          json: symbolLocationLocated(snapshot, 7005, manualRetry, {
            path: 'src/defs.c',
            role: 'definition',
            line: 1,
          }),
        }
      }
      return {
        json: {
          snapshot_id: snapshot,
          symbol_id: id,
          name: suggestionB.name,
          scheme: suggestionB.scheme,
          kind: suggestionB.kind,
          lang: suggestionB.lang,
          container: suggestionB.container,
          status: 'no_readable_location',
        },
      }
    },
  })
  page.on('request', (request) => {
    const url = new URL(request.url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/symbols/location') {
      locationHttpRequests.push(url)
    }
    if (pathname === '/api/v1/file') {
      fileRequests.push(url)
    }
  })
  await openApp(page)
  await pauseSuggestionClock(page)
  await page.selectOption('#search-mode', 'symbol-prefix')
  const input = page.locator('#search')
  await input.focus()
  await input.fill('manual')
  await input.press('Enter')
  const manualRow = page.locator('.symbol-prefix-hit[data-symbol-id="7005"]')
  await expect(manualRow).toHaveCount(1)
  const searchUrl = page.url()
  const searchHistory = await page.evaluate(() => history.length)

  // First manual request A is held with its loading node.
  await manualRow.click()
  await gate1.started
  await expect(page.locator('#results .symbol-location-loading')).toContainText(
    'Locating manual_retry in snapshot',
  )
  await expect(manualRow).toHaveAttribute('aria-busy', 'true')
  expect(locationHttpRequests).toHaveLength(1)

  // Suggestion B no_readable takes over, releases A's loading/busy, then
  // finishes (active request becomes null) while A is still pending.
  await input.focus()
  await input.fill('sugg')
  await page.clock.runFor(250)
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(1)
  await page.locator('.symbol-prefix-suggestion').click()
  await expect(
    page.locator('#symbol-prefix-suggestions .symbol-location-no-readable'),
  ).toBeVisible()
  await expect(page.locator('.symbol-location-loading')).toHaveCount(0)
  await expect(manualRow).not.toHaveAttribute('aria-busy', 'true')
  await input.press('Escape')
  await expect(page.locator('#symbol-prefix-suggestions')).toBeHidden()
  expect(locationHttpRequests).toHaveLength(2)

  // Selecting the same manual row again starts a newer request for that row
  // while the old A request is still unresolved.
  await manualRow.click()
  await gate2.started
  await expect(page.locator('#results .symbol-location-loading')).toHaveCount(1)
  await expect(page.locator('#results .symbol-location-loading')).toContainText(
    'Locating manual_retry in snapshot',
  )
  await expect(manualRow).toHaveAttribute('aria-busy', 'true')
  expect(locationHttpRequests).toHaveLength(3)

  // Releasing the old A request must not remove the newer loading node or
  // clear the newer request's busy state on the same row.
  gate1.release()
  await page.waitForTimeout(150)
  await expect(page.locator('#results .symbol-location-loading')).toHaveCount(1)
  await expect(page.locator('#results .symbol-location-loading')).toContainText(
    'Locating manual_retry in snapshot',
  )
  await expect(manualRow).toHaveAttribute('aria-busy', 'true')
  await expect(page.locator('#editor')).toBeHidden()
  await expect(page.locator('#filebar')).toBeHidden()
  expect(page.url()).toBe(searchUrl)
  expect(await page.evaluate(() => history.length)).toBe(searchHistory)
  expect(fileRequests).toHaveLength(0)

  // Releasing the newer request commits normally and clears its loading/busy.
  gate2.release()
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('src/defs.c')
  await expect(
    page.locator('#symbol-location-context .symbol-location-role'),
  ).toHaveText('definition')
  await expect(page.locator('#symbol-location-context')).toHaveAttribute(
    'data-symbol-id',
    '7005',
  )
  await expect(page.locator('.symbol-location-loading')).toHaveCount(0)
  await expect(manualRow).not.toHaveAttribute('aria-busy', 'true')
  expect(locationHttpRequests).toHaveLength(3)
  expect(fileRequests).toHaveLength(1)
  let url = new URL(page.url())
  expect(url.searchParams.get('path')).toBe('src/defs.c')
  expect(url.searchParams.get('line')).toBe('1')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
})

for (const missingFeature of [
  'symbol_name_substring_top_k',
  'symbol_location_by_id',
] as const) {
  test(`symbol substring mode is gated on both capabilities and deep links send zero requests when ${missingFeature} is missing`, async ({
    page,
  }) => {
    await installMocks(page, {
      symbolNameSubstringCapability:
        missingFeature !== 'symbol_name_substring_top_k',
      symbolLocationCapability: missingFeature !== 'symbol_location_by_id',
      symbolNameSubstring: (url) => ({
        json: symbolNameSubstringResponse(
          url.searchParams.get('snapshot_id') ?? '',
          url.searchParams.get('substring') ?? '',
          [symbolEntry(1, 'dup')],
        ),
      }),
      symbolLocation: (url) => ({
        json: symbolLocationLocated(
          url.searchParams.get('snapshot_id') ?? '',
          1,
          symbolEntry(1, 'dup'),
          { path: 'src/defs.c', role: 'definition', line: 1 },
        ),
      }),
    })
    const forbidden: string[] = []
    page.on('request', (request) => {
      const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
      if (
        pathname === '/api/v1/symbols/name-substring' ||
        pathname === '/api/v1/symbols/name-prefix' ||
        pathname === '/api/v1/symbols/location' ||
        pathname === '/api/v1/symbols' ||
        pathname === '/api/v1/search' ||
        pathname === '/api/v1/files' ||
        pathname === '/api/v1/files/basename' ||
        pathname === '/api/v1/files/basename-prefix' ||
        pathname === '/api/v1/files/prefix'
      ) {
        forbidden.push(pathname)
      }
    })
    await page.goto('./?q=dup&mode=symbol-substring')
    const unavailable = page.locator('.symbol-substring-unavailable')
    await expect(unavailable).toBeVisible()
    await expect(unavailable).toContainText(
      'Symbol substring search is unavailable on this server.',
    )
    await expect(unavailable).toContainText('features.symbol_name_substring_top_k')
    await expect(unavailable).toContainText('features.symbol_location_by_id')
    await expect(unavailable).toContainText('no fallback')
    await expect(page.locator('.symbol-substring-hit')).toHaveCount(0)
    await expect(page.locator('.symbol-substring-empty')).toHaveCount(0)
    await expect(page.locator('.symbol-substring-error')).toHaveCount(0)
    await expect(page.locator('#search')).toHaveValue('dup')
    await expect(page.locator('#search-mode')).toHaveValue('symbol-substring')
    expect(
      await page.locator('#search-mode-symbol-substring').evaluate(
        (el: HTMLOptionElement) => ({
          disabled: el.disabled,
          hidden: el.hidden,
          text: el.textContent,
        }),
      ),
    ).toEqual({ disabled: true, hidden: true, text: 'Symbol substring' })
    await page.waitForTimeout(150)
    expect(forbidden).toEqual([])
    expect(new URL(page.url()).searchParams.get('mode')).toBe('symbol-substring')
    expect(new URL(page.url()).searchParams.get('q')).toBe('dup')

    // Existing modes are not downgraded or replaced; Full still works.
    await page.selectOption('#search-mode', 'full')
    await page.locator('#search').fill('panic')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.hit').first()).toBeVisible()
    expect(new URL(page.url()).searchParams.get('mode')).toBeNull()
    expect(
      forbidden.every(
        (pathname) =>
          pathname === '/api/v1/search' || pathname === '/api/v1/files',
      ),
    ).toBe(true)
  })
}

test('symbol substring is explicit-only, encodes once literally, and renders complete/empty/truncated/budget states distinctly', async ({
  page,
}) => {
  const entries = [
    symbolEntry(101, 'dup', { kind: 'function', lang: 'c', scheme: 'l1' }),
    symbolEntry(102, 'dup', {
      kind: 'variable',
      lang: 'c',
      scheme: 'l1',
      container: 'Outer',
    }),
    symbolEntry(103, 'dup', {
      kind: 'external',
      lang: '',
      scheme: 'scip',
      container: null,
    }),
  ]
  const requests: URL[] = []
  const rawRequests: string[] = []
  const fallbackRequests: string[] = []
  let locationCalls = 0
  await installMocks(page, {
    symbolNameSubstringCapability: true,
    symbolLocationCapability: true,
    symbolNameSubstring: (url) => {
      requests.push(url)
      const substring = url.searchParams.get('substring') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (substring === 'dup') {
        return {
          json: symbolNameSubstringResponse(snapshot, substring, entries, 'complete'),
        }
      }
      if (substring === 'many') {
        return {
          json: symbolNameSubstringResponse(
            snapshot,
            substring,
            entries.slice(0, 2),
            'truncated',
          ),
        }
      }
      if (substring === 'budget-hits') {
        return {
          json: symbolNameSubstringResponse(
            snapshot,
            substring,
            entries,
            'budget_exhausted',
          ),
        }
      }
      if (substring === 'budget-empty') {
        return {
          json: symbolNameSubstringResponse(
            snapshot,
            substring,
            [],
            'budget_exhausted',
          ),
        }
      }
      return {
        json: symbolNameSubstringResponse(snapshot, substring, [], 'complete'),
      }
    },
    symbolLocation: () => {
      locationCalls += 1
      return {
        status: 500,
        json: { error: 'unexpected symbol location selection', code: 'internal' },
      }
    },
  })
  page.on('request', (request) => {
    const raw = request.url()
    const url = new URL(raw)
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/symbols/name-substring') rawRequests.push(raw)
    if (
      pathname === '/api/v1/symbols' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/symbols/name-prefix' ||
      pathname === '/api/v1/files/basename' ||
      pathname === '/api/v1/files/basename-prefix' ||
      pathname === '/api/v1/files/prefix'
    ) {
      fallbackRequests.push(pathname)
    }
  })
  await openApp(page)
  const option = page.locator('#search-mode-symbol-substring')
  expect(
    await option.evaluate((el: HTMLOptionElement) => ({
      disabled: el.disabled,
      hidden: el.hidden,
      text: el.textContent,
    })),
  ).toEqual({ disabled: false, hidden: false, text: 'Symbol substring' })
  await page.selectOption('#search-mode', 'symbol-substring')
  const input = page.locator('#search')

  // Explicit-only: empty input and ordinary typing issue zero requests; no
  // symbol-prefix suggestions are scheduled in this mode.
  await input.fill('')
  await input.press('Enter')
  await input.fill('dup')
  await page.waitForTimeout(350)
  expect(requests).toHaveLength(0)
  await expect(page.locator('#symbol-prefix-suggestions')).toBeHidden()
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(0)
  await input.press('Enter')
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(3)
  await expect(page.locator('.symbol-substring-hit .ln')).toHaveText([
    'function',
    'variable',
    'external',
  ])
  await expect(page.locator('.symbol-substring-hit .tx')).toHaveText([
    'dup · lang c · l1 · container —',
    'dup · lang c · l1 · container Outer',
    'dup · lang — · scip · container —',
  ])
  expect(
    await page
      .locator('.symbol-substring-hit')
      .evaluateAll((rows) => rows.map((row) => row.getAttribute('data-symbol-id'))),
  ).toEqual(['101', '102', '103'])
  await expect(page.locator('.meta')).toContainText('Symbol substring · 3 symbols')
  await expect(page.locator('.meta')).toContainText(SNAPSHOT)
  await expect(page.locator('.symbol-substring-empty')).toHaveCount(0)
  await expect(page.locator('.symbol-substring-truncated')).toHaveCount(0)
  await expect(page.locator('.symbol-substring-budget')).toHaveCount(0)
  await expect(page.locator('.search-more')).toHaveCount(0)
  expect(requests).toHaveLength(1)
  const sent = requests[0]
  expect([...sent.searchParams.keys()].sort()).toEqual([
    'snapshot_id',
    'substring',
  ])
  expect(sent.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(sent.searchParams.get('substring')).toBe('dup')
  expect(sent.searchParams.has('limit')).toBe(false)
  expect(sent.searchParams.get('offset')).toBeNull()
  expect(sent.searchParams.get('cursor')).toBeNull()
  expect(rawRequests[0]).toContain('substring=dup')
  expect(rawRequests[0]).not.toContain('limit=')
  let url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('dup')
  expect(url.searchParams.get('mode')).toBe('symbol-substring')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(locationCalls).toBe(0)

  // Literal substring: no trim, case folding or Unicode normalization; encoded
  // exactly once and echoed unchanged.
  for (const literal of ['  A b%_*+ café中文  ', 'cafe\u0301', 'café', 'a+b']) {
    await input.fill(literal)
    await input.press('Enter')
    await expect(page.locator('.symbol-substring-empty')).toBeVisible()
    expect(requests.at(-1)!.searchParams.get('substring')).toBe(literal)
    expect(requests.at(-1)!.searchParams.has('limit')).toBe(false)
    expect(rawRequests.at(-1)).toContain(
      `substring=${encodeURIComponent(literal)}`,
    )
    await expect(input).toHaveValue(literal)
    expect(new URL(page.url()).searchParams.get('q')).toBe(literal)
    await expect(page.locator('.symbol-substring-hit')).toHaveCount(0)
    await expect(page.locator('.symbol-substring-truncated')).toHaveCount(0)
    await expect(page.locator('.symbol-substring-budget')).toHaveCount(0)
  }

  // Only complete + empty renders the no-match state.
  await input.fill('no-match')
  await input.press('Enter')
  await expect(page.locator('.symbol-substring-empty')).toContainText(
    'No symbols match this name substring.',
  )
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(0)
  await expect(page.locator('.symbol-substring-budget')).toHaveCount(0)

  // truncated: known more matches, no pagination.
  await input.fill('many')
  await input.press('Enter')
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(2)
  await expect(page.locator('.symbol-substring-truncated')).toBeVisible()
  await expect(page.locator('.symbol-substring-truncated')).toContainText(
    'Truncated: showing the first 20 symbol name matches',
  )
  await expect(page.locator('.symbol-substring-truncated')).toContainText(
    'More symbols match this name substring',
  )
  await expect(page.locator('.symbol-substring-truncated')).toContainText(
    'no Load more',
  )
  await expect(page.locator('.meta')).toContainText('truncated at 20')
  await expect(page.locator('.symbol-substring-budget')).toHaveCount(0)
  await expect(page.locator('.symbol-substring-empty')).toHaveCount(0)
  await expect(page.locator('.search-more')).toHaveCount(0)

  // budget_exhausted with entries: keep partial results and warn, never
  // present as complete or offer a fake Load more.
  await input.fill('budget-hits')
  await input.press('Enter')
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(3)
  const budgetHits = page.locator('.symbol-substring-budget')
  await expect(budgetHits).toBeVisible()
  await expect(budgetHits).toContainText('Scan budget exhausted')
  await expect(budgetHits).toContainText('more matches may still exist')
  await expect(budgetHits).toContainText('partial result')
  await expect(budgetHits).toContainText('no automatic rescan')
  await expect(budgetHits).toContainText('no Load more')
  await expect(budgetHits).toContainText('does not claim full-index coverage')
  await expect(page.locator('.meta')).toContainText('scan budget exhausted')
  await expect(page.locator('.symbol-substring-truncated')).toHaveCount(0)
  await expect(page.locator('.symbol-substring-empty')).toHaveCount(0)
  await expect(page.locator('.search-more')).toHaveCount(0)

  // budget_exhausted with zero entries: must NOT be shown as "no match".
  await input.fill('budget-empty')
  await input.press('Enter')
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(0)
  await expect(page.locator('.symbol-substring-budget')).toBeVisible()
  await expect(page.locator('.symbol-substring-budget')).toContainText(
    'more matches may still exist',
  )
  await expect(page.locator('.symbol-substring-empty')).toHaveCount(0)
  await expect(page.locator('.symbol-substring-truncated')).toHaveCount(0)
  await expect(page.locator('.search-more')).toHaveCount(0)
  await expect(page.locator('.symbol-substring-error')).toHaveCount(0)
  expect(locationCalls).toBe(0)
  expect(fallbackRequests).toEqual([])
})

test('symbol substring reports 400, 409, 503, 500 and invalid outcome distinctly from no-match without fallback', async ({
  page,
}) => {
  const requests: URL[] = []
  const fallbackRequests: string[] = []
  let locationCalls = 0
  await installMocks(page, {
    symbolNameSubstringCapability: true,
    symbolLocationCapability: true,
    symbolNameSubstring: (url) => {
      requests.push(url)
      const substring = url.searchParams.get('substring') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (substring === 'conflict') {
        return {
          status: 409,
          json: { error: 'snapshot mismatch', code: 'snapshot_mismatch' },
        }
      }
      if (substring === 'bad') {
        return {
          status: 400,
          json: { error: 'empty symbol name substring', code: 'bad_request' },
        }
      }
      if (substring === 'busy') {
        return {
          status: 503,
          json: { error: 'admission queue busy', code: 'busy' },
        }
      }
      if (substring === 'fail') {
        return {
          status: 500,
          json: { error: 'internal substring failure', code: 'internal' },
        }
      }
      if (substring === 'late-pin') {
        return {
          json: symbolNameSubstringResponse(
            'other-snapshot',
            substring,
            [symbolEntry(901, 'late_candidate')],
          ),
        }
      }
      if (substring === 'bad-outcome') {
        return {
          json: {
            snapshot_id: snapshot,
            substring,
            limit: 20,
            entries: [],
            outcome: 'mystery',
          },
        }
      }
      return {
        json: symbolNameSubstringResponse(snapshot, substring, [], 'complete'),
      }
    },
    symbolLocation: () => {
      locationCalls += 1
      return {
        status: 500,
        json: { error: 'unexpected location call', code: 'internal' },
      }
    },
  })
  page.on('request', (request) => {
    const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
    if (
      pathname === '/api/v1/symbols' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/symbols/name-prefix'
    ) {
      fallbackRequests.push(pathname)
    }
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'symbol-substring')
  const input = page.locator('#search')
  const error = page.locator('.symbol-substring-error')

  await input.fill('conflict')
  await input.press('Enter')
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toContainText('Snapshot mismatch (409 snapshot_mismatch)')
  await expect(error).toContainText('No fallback to the current snapshot')
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(0)
  await expect(page.locator('.symbol-substring-empty')).toHaveCount(0)
  await expect(page.locator('.symbol-substring-budget')).toHaveCount(0)
  await expect(page.locator('#stats')).toContainText('snapshot changed')
  await expect(page.locator('#stats button')).toHaveText('Reload')
  let url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('conflict')
  expect(url.searchParams.get('mode')).toBe('symbol-substring')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  await input.fill('bad')
  await input.press('Enter')
  await expect(error).toHaveAttribute('data-http-status', '400')
  await expect(error).toHaveAttribute('data-error-code', 'bad_request')
  await expect(error).toContainText('Invalid symbol name substring (400 bad_request)')
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(0)
  await expect(page.locator('.symbol-substring-empty')).toHaveCount(0)

  await input.fill('busy')
  await input.press('Enter')
  await expect(error).toHaveAttribute('data-http-status', '503')
  await expect(error).toHaveAttribute('data-error-code', 'busy')
  await expect(error).toContainText('503 busy')
  await expect(error).toContainText('temporarily unavailable')
  await expect(error).toContainText('not a no-match result')
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(0)
  await expect(page.locator('.symbol-substring-empty')).toHaveCount(0)
  await expect(page.locator('.symbol-substring-budget')).toHaveCount(0)

  await input.fill('fail')
  await input.press('Enter')
  await expect(error).toHaveAttribute('data-http-status', '500')
  await expect(error).toHaveAttribute('data-error-code', 'internal')
  await expect(error).toContainText('Symbol substring search failed (500 internal)')
  await expect(error).toContainText('internal substring failure')
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(0)
  await expect(page.locator('.symbol-substring-empty')).toHaveCount(0)

  await input.fill('late-pin')
  await input.press('Enter')
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toContainText('No fallback to the current snapshot')
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(0)
  await expect(page.locator('.symbol-substring-empty')).toHaveCount(0)

  await input.fill('bad-outcome')
  await input.press('Enter')
  await expect(error).toHaveAttribute('data-http-status', '502')
  await expect(error).toHaveAttribute('data-error-code', 'symbol_substring_invalid')
  await expect(error).toContainText('Symbol substring search failed (502 symbol_substring_invalid)')
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(0)
  await expect(page.locator('.symbol-substring-empty')).toHaveCount(0)
  await expect(page.locator('.symbol-substring-budget')).toHaveCount(0)

  expect(locationCalls).toBe(0)
  expect(fallbackRequests).toEqual([])
  for (const request of requests) {
    expect([...request.searchParams.keys()].sort()).toEqual([
      'snapshot_id',
      'substring',
    ])
    expect(request.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  }
})

test('symbol substring selection uses candidate pin/id, raw role, and preserves candidates on no_readable and retryable failures', async ({
  page,
}) => {
  const entries = [
    symbolEntry(201, 'shared_name', { kind: 'function', lang: 'c' }),
    symbolEntry(202, 'shared_name', { kind: 'function', lang: 'c' }),
    symbolEntry(203, 'shared_name', { kind: 'function', lang: 'c' }),
    symbolEntry(204, 'shared_name', { kind: 'function', lang: 'c' }),
    symbolEntry(205, 'shared_name', { kind: 'function', lang: 'c' }),
  ]
  const locationRequests: URL[] = []
  const fileRequests: URL[] = []
  let location205Attempts = 0
  await installMocks(page, {
    symbolNameSubstringCapability: true,
    symbolLocationCapability: true,
    symbolNameSubstring: (url) => ({
      json: symbolNameSubstringResponse(
        url.searchParams.get('snapshot_id') ?? '',
        url.searchParams.get('substring') ?? '',
        entries,
      ),
    }),
    symbolLocation: (url) => {
      locationRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const id = Number(url.searchParams.get('symbol_id'))
      if (id === 201) {
        return {
          json: symbolLocationLocated(snapshot, 201, entries[0], {
            path: 'include/api.h',
            role: 'declaration',
            line: 2,
          }),
        }
      }
      if (id === 202) {
        return {
          json: symbolLocationLocated(snapshot, 202, entries[1], {
            path: 'src/defs.c',
            role: 'definition',
            line: 2,
          }),
        }
      }
      if (id === 203) {
        return {
          json: {
            snapshot_id: snapshot,
            symbol_id: 203,
            name: entries[2].name,
            scheme: entries[2].scheme,
            kind: entries[2].kind,
            lang: entries[2].lang,
            container: entries[2].container,
            status: 'no_readable_location',
          },
        }
      }
      if (id === 204) {
        return {
          json: symbolLocationLocated(snapshot, 204, entries[3], {
            path: 'src/include.c',
            role: 'definition',
            line: 2,
          }),
        }
      }
      location205Attempts += 1
      if (location205Attempts === 1) {
        return {
          status: 500,
          json: { error: 'temporary location failure', code: 'internal' },
        }
      }
      return {
        json: symbolLocationLocated(snapshot, 205, entries[4], {
          path: 'src/defs.c',
          role: 'definition',
          line: 2,
        }),
      }
    },
  })
  let includeAttempts = 0
  await page.route('**/api/v1/file**', async (route) => {
    const url = new URL(route.request().url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (
      pathname === '/api/v1/file' &&
      url.searchParams.get('path') === 'src/include.c'
    ) {
      includeAttempts += 1
      if (includeAttempts === 1) {
        await route.fulfill({
          status: 503,
          json: { error: 'temporary file read failure', code: 'unavailable' },
        })
        return
      }
    }
    await route.fallback()
  })
  page.on('request', (request) => {
    const url = new URL(request.url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/file') fileRequests.push(url)
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'symbol-substring')
  const input = page.locator('#search')
  await input.fill('shared')
  await input.press('Enter')
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(5)
  expect(locationRequests).toHaveLength(0)

  // First same-name identity opens its own declaration path/line/raw role with
  // exactly the candidate's original snapshot_id + symbol_id.
  await page.locator('.symbol-substring-hit[data-symbol-id="201"]').click()
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('include/api.h')
  await expect(
    page.locator('#symbol-location-context .symbol-location-role'),
  ).toHaveText('declaration')
  await expect(page.locator('#symbol-location-context')).toHaveAttribute(
    'data-snapshot-id',
    SNAPSHOT,
  )
  await expect(page.locator('#symbol-location-context')).toHaveAttribute(
    'data-symbol-id',
    '201',
  )
  expect(locationRequests).toHaveLength(1)
  expect([...locationRequests[0].searchParams.keys()].sort()).toEqual([
    'snapshot_id',
    'symbol_id',
  ])
  expect(locationRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(locationRequests[0].searchParams.get('symbol_id')).toBe('201')
  expect(fileRequests[0].searchParams.get('path')).toBe('include/api.h')
  expect(fileRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  let url = new URL(page.url())
  expect(url.searchParams.get('path')).toBe('include/api.h')
  expect(url.searchParams.get('line')).toBe('2')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // Back restores candidates; the second same-name ID opens its own path.
  await page.goBack()
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(5)
  await page.locator('.symbol-substring-hit[data-symbol-id="202"]').click()
  await expect(page.locator('#filebar')).toContainText('src/defs.c')
  await expect(
    page.locator('#symbol-location-context .symbol-location-role'),
  ).toHaveText('definition')
  expect(locationRequests.at(-1)!.searchParams.get('symbol_id')).toBe('202')
  await page.goBack()
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(5)

  // Known identity with no readable location keeps candidates and search URL.
  const searchUrl = page.url()
  const historyBefore = await page.evaluate(() => history.length)
  await page.locator('.symbol-substring-hit[data-symbol-id="203"]').click()
  const noReadable = page.locator('.symbol-location-no-readable')
  await expect(noReadable).toBeVisible()
  await expect(noReadable).toHaveAttribute('data-location-status', 'no_readable_location')
  await expect(noReadable).toHaveAttribute('data-symbol-id', '203')
  await expect(noReadable).toContainText('The candidate list is preserved')
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(5)
  await expect(page.locator('#editor')).toBeHidden()
  expect(page.url()).toBe(searchUrl)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)

  // Location 500 keeps candidates and retries successfully on re-selection.
  await page.locator('.symbol-substring-hit[data-symbol-id="205"]').click()
  const failed = page.locator('.symbol-location-error.symbol-location-failed')
  await expect(failed).toBeVisible()
  await expect(failed).toHaveAttribute('data-failure-stage', 'location')
  await expect(failed).toHaveAttribute('data-http-status', '500')
  await expect(failed).toContainText('temporary location failure')
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(5)
  await expect(page.locator('#editor')).toBeHidden()
  expect(location205Attempts).toBe(1)
  await page.locator('.symbol-substring-hit[data-symbol-id="205"]').click()
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('src/defs.c')
  await expect(page.locator('#symbol-location-context')).toHaveAttribute(
    'data-symbol-id',
    '205',
  )
  expect(location205Attempts).toBe(2)
  await page.goBack()
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(5)

  // File 503 keeps candidates/search URL and retry succeeds.
  const beforeFileFailure = page.url()
  await page.locator('.symbol-substring-hit[data-symbol-id="204"]').click()
  const fileError = page.locator(
    '.symbol-location-error.symbol-location-file-error',
  )
  await expect(fileError).toBeVisible()
  await expect(fileError).toHaveAttribute('data-failure-stage', 'file')
  await expect(fileError).toHaveAttribute('data-http-status', '503')
  await expect(fileError).toContainText('Symbol file open failed (503 unavailable)')
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(5)
  await expect(page.locator('#editor')).toBeHidden()
  expect(page.url()).toBe(beforeFileFailure)
  expect(includeAttempts).toBe(1)
  await page.locator('.symbol-substring-hit[data-symbol-id="204"]').click()
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('src/include.c')
  await expect(page.locator('#symbol-location-context')).toHaveAttribute(
    'data-snapshot-id',
    SNAPSHOT,
  )
  expect(includeAttempts).toBe(2)
  expect(
    locationRequests.every(
      (request) => request.searchParams.get('snapshot_id') === SNAPSHOT,
    ),
  ).toBe(true)
})

test('symbol substring pinned search records requestPin, restores Back/Forward and rejects unavailable old pins without requests', async ({
  page,
}) => {
  const substringRequests: URL[] = []
  const locationRequests: URL[] = []
  await installMocks(page, {
    symbolNameSubstringCapability: true,
    symbolLocationCapability: true,
    symbolNameSubstring: (url) => {
      substringRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const substring = url.searchParams.get('substring') ?? ''
      return {
        json: symbolNameSubstringResponse(snapshot, substring, [
          symbolEntry(701, 'p/candidate'),
        ]),
      }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      return {
        json: symbolLocationLocated(
          snapshot,
          701,
          symbolEntry(701, 'p/candidate'),
          { path: 'src/defs.c', role: 'definition', line: 2 },
        ),
      }
    },
  })
  await page.goto(`./?q=old&mode=symbol-substring&snapshot_id=${OLD_SNAPSHOT}`)
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('.snapshot-unavailable')).toContainText(
    `Pinned snapshot ${OLD_SNAPSHOT} is unavailable`,
  )
  await expect(page.locator('.snapshot-unavailable')).toContainText(
    'No fallback to the current snapshot',
  )
  await expect(page.locator('.symbol-substring-unavailable')).toHaveCount(0)
  await page.waitForTimeout(150)
  expect(substringRequests).toHaveLength(0)
  expect(locationRequests).toHaveLength(0)
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(OLD_SNAPSHOT)

  await page.goto('./')
  await expect(page.locator('#stats')).toContainText('2 files')
  await page.selectOption('#search-mode', 'symbol-substring')
  await page.locator('#search').fill('dup')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(1)
  let url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('dup')
  expect(url.searchParams.get('mode')).toBe('symbol-substring')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(substringRequests).toHaveLength(1)
  expect(substringRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  await page.locator('.symbol-substring-hit').click()
  await expect(page.locator('#filebar')).toContainText('src/defs.c')
  await expect(page.locator('#symbol-location-context')).toHaveAttribute(
    'data-snapshot-id',
    SNAPSHOT,
  )
  expect(locationRequests).toHaveLength(1)
  expect(locationRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  await page.goBack()
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(1)
  await expect(page.locator('#search')).toHaveValue('dup')
  await expect(page.locator('#search-mode')).toHaveValue('symbol-substring')
  url = new URL(page.url())
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // History-restored old pinned snapshot: unavailable, Enter rejected with
  // zero requests, Forward recovers and a fresh submit uses the loaded pin.
  await page.evaluate((oldPinnedUrl) => {
    const currentPath = location.pathname + location.search
    history.pushState({}, '', oldPinnedUrl)
    history.pushState({}, '', currentPath)
  }, `./?q=old&mode=symbol-substring&snapshot_id=${OLD_SNAPSHOT}`)
  await page.goBack()
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('#search')).toHaveValue('old')
  await expect(page.locator('#search-mode')).toHaveValue('symbol-substring')
  const requestsBeforeEnter = substringRequests.length
  const locationBeforeEnter = locationRequests.length
  const urlBeforeEnter = page.url()
  const historyBeforeEnter = await page.evaluate(() => history.length)
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(150)
  expect(substringRequests).toHaveLength(requestsBeforeEnter)
  expect(locationRequests).toHaveLength(locationBeforeEnter)
  expect(page.url()).toBe(urlBeforeEnter)
  expect(await page.evaluate(() => history.length)).toBe(historyBeforeEnter)
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()

  await page.goForward()
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(1)
  await page.selectOption('#search-mode', 'symbol-substring')
  await page.locator('#search').fill('fresh')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.symbol-substring-hit .tx')).toContainText(
    'p/candidate',
  )
  expect(substringRequests.at(-1)!.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('fresh')
  expect(url.searchParams.get('mode')).toBe('symbol-substring')
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(locationRequests).toHaveLength(locationBeforeEnter)
})

test('symbol substring first page, location and file races drop stale responses and empty-draft mode switches cancel pending work', async ({
  page,
}) => {
  interface Gate {
    promise: Promise<void>
    release: () => void
    started: Promise<void>
    markStarted: () => void
  }
  const makeGate = (): Gate => {
    let release!: () => void
    let markStarted!: () => void
    const promise = new Promise<void>((resolve) => {
      release = resolve
    })
    const started = new Promise<void>((resolve) => {
      markStarted = resolve
    })
    return { promise, release, started, markStarted }
  }
  const substringGates = new Map<string, Gate>()
  const locationGates = new Map<string, Gate>()
  const entries = [
    symbolEntry(801, 'race_a'),
    symbolEntry(802, 'race_b'),
  ]
  const substringRequests: URL[] = []
  const locationRequests: URL[] = []
  const fileRequests: URL[] = []
  let holdFileDefs = true
  let releaseFile!: () => void
  let markFileStarted!: () => void
  const fileGate = new Promise<void>((resolve) => {
    releaseFile = resolve
  })
  const fileStarted = new Promise<void>((resolve) => {
    markFileStarted = resolve
  })
  await installMocks(page, {
    symbolNameSubstringCapability: true,
    symbolLocationCapability: true,
    symbolNameSubstringGate: async (url) => {
      const gate = substringGates.get(url.searchParams.get('substring') ?? '')
      if (gate) {
        gate.markStarted()
        await gate.promise
      }
    },
    symbolNameSubstring: (url) => {
      substringRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const substring = url.searchParams.get('substring') ?? ''
      if (substring === 'race') {
        return {
          json: symbolNameSubstringResponse(snapshot, substring, entries),
        }
      }
      if (substring === 'other') {
        return {
          json: symbolNameSubstringResponse(snapshot, substring, [], 'complete'),
        }
      }
      return {
        json: symbolNameSubstringResponse(snapshot, substring, [], 'complete'),
      }
    },
    symbolLocationGate: async (url) => {
      const gate = locationGates.get(url.searchParams.get('symbol_id') ?? '')
      if (gate) {
        gate.markStarted()
        await gate.promise
      }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const id = Number(url.searchParams.get('symbol_id'))
      if (id === 801) {
        return {
          json: symbolLocationLocated(snapshot, 801, entries[0], {
            path: 'src/defs.c',
            role: 'declaration',
            line: 1,
          }),
        }
      }
      return {
        json: symbolLocationLocated(snapshot, 802, entries[1], {
          path: 'src/include.c',
          role: 'definition',
          line: 2,
        }),
      }
    },
  })
  await page.route('**/api/v1/file**', async (route) => {
    const url = new URL(route.request().url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (
      pathname === '/api/v1/file' &&
      url.searchParams.get('path') === 'src/defs.c' &&
      holdFileDefs
    ) {
      holdFileDefs = false
      markFileStarted()
      await fileGate
      await route.fallback()
      return
    }
    await route.fallback()
  })
  page.on('request', (request) => {
    const url = new URL(request.url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/file') fileRequests.push(url)
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'symbol-substring')
  const input = page.locator('#search')

  // 1) Old candidate response cannot overwrite a newer query.
  let gate = makeGate()
  substringGates.set('slow-q', gate)
  await input.fill('slow-q')
  await input.press('Enter')
  await gate.started
  substringGates.delete('slow-q')
  await input.fill('race')
  await input.press('Enter')
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(2)
  gate.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(2)
  await expect(page.locator('.symbol-substring-hit .tx')).toHaveText([
    'race_a · lang c · l1 · container —',
    'race_b · lang c · l1 · container —',
  ])
  expect(new URL(page.url()).searchParams.get('q')).toBe('race')

  // 2) Empty-draft mode switch cancels a pending first page, shows explicit
  // inactive prompt, and the late response cannot revive or trigger location.
  gate = makeGate()
  substringGates.set('slow-cancel', gate)
  await input.fill('slow-cancel')
  await input.press('Enter')
  await gate.started
  substringGates.delete('slow-cancel')
  await expect(page.locator('.loading')).toContainText('Searching…')
  const submittedUrl = page.url()
  const historyBefore = await page.evaluate(() => history.length)
  await input.fill('')
  await page.selectOption('#search-mode', 'full')
  const inactive = page.locator('.symbol-substring-inactive')
  await expect(inactive).toBeVisible()
  await expect(inactive).toContainText(
    'Symbol substring search is no longer active',
  )
  await expect(inactive).toContainText('Submit a new Symbol substring search')
  await page.selectOption('#search-mode', 'symbol-substring')
  await expect(inactive).toBeVisible()
  gate.release()
  await page.waitForTimeout(150)
  await expect(inactive).toBeVisible()
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(0)
  await expect(page.locator('.loading')).toHaveCount(0)
  expect(locationRequests).toHaveLength(0)
  expect(page.url()).toBe(submittedUrl)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)

  // Fresh explicit submit revives.
  await input.fill('race')
  await input.press('Enter')
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(2)

  // 2b) Back during a pending first page restores the previous pinned entry and
  // drops the late response without reviving rows or location requests.
  gate = makeGate()
  substringGates.set('slow-back', gate)
  await input.fill('slow-back')
  await input.press('Enter')
  await gate.started
  substringGates.delete('slow-back')
  await page.goBack()
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(2)
  expect(new URL(page.url()).searchParams.get('q')).toBe('race')
  gate.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(2)
  expect(new URL(page.url()).searchParams.get('q')).toBe('race')
  expect(locationRequests).toHaveLength(0)

  // 3) Slower location A cannot overwrite the opened B and does not rewrite
  // URL/history while pending.
  const gateA = makeGate()
  locationGates.set('801', gateA)
  const raceUrl = page.url()
  const raceHistory = await page.evaluate(() => history.length)
  await page.locator('.symbol-substring-hit[data-symbol-id="801"]').click()
  await gateA.started
  locationGates.delete('801')
  expect(page.url()).toBe(raceUrl)
  expect(await page.evaluate(() => history.length)).toBe(raceHistory)
  await page.locator('.symbol-substring-hit[data-symbol-id="802"]').click()
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('src/include.c')
  await expect(
    page.locator('#symbol-location-context .symbol-location-role'),
  ).toHaveText('definition')
  const filesAfterB = fileRequests.length
  gateA.release()
  await page.waitForTimeout(150)
  await expect(page.locator('#filebar')).toContainText('src/include.c')
  await expect(page.locator('#editor')).toBeVisible()
  await expect(
    page.locator('#symbol-location-context .symbol-location-role'),
  ).toHaveText('definition')
  expect(fileRequests).toHaveLength(filesAfterB)
  expect(new URL(page.url()).searchParams.get('path')).toBe('src/include.c')

  // 4) A deferred file request for the old query must not commit after a newer
  // search replaces the candidate view.
  await page.goBack()
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(2)
  await page.locator('.symbol-substring-hit[data-symbol-id="801"]').click()
  await fileStarted
  await expect(page.locator('.symbol-location-loading')).toContainText(
    'Locating race_a',
  )
  await input.fill('other')
  await input.press('Enter')
  await expect(page.locator('.symbol-substring-empty')).toBeVisible()
  await expect(page.locator('#editor')).toBeHidden()
  releaseFile()
  await page.waitForTimeout(150)
  await expect(page.locator('.symbol-substring-empty')).toBeVisible()
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(0)
  await expect(page.locator('#editor')).toBeHidden()
  await expect(page.locator('.symbol-location-message')).toHaveCount(0)
  expect(new URL(page.url()).searchParams.get('q')).toBe('other')
  expect(new URL(page.url()).searchParams.get('mode')).toBe('symbol-substring')

  // 5) A location response arriving after switching mode cannot replace the
  // newer mode's results, open a file, or leave a location message.
  await input.fill('race')
  await input.press('Enter')
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(2)
  const gateStale = makeGate()
  locationGates.set('801', gateStale)
  await page.locator('.symbol-substring-hit[data-symbol-id="801"]').click()
  await gateStale.started
  locationGates.delete('801')
  await page.selectOption('#search-mode', 'full')
  await expect(page.locator('.hit').first()).toBeVisible()
  const fullUrl = page.url()
  const fileCountBeforeSwitch = fileRequests.length
  gateStale.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.hit').first()).toBeVisible()
  await expect(page.locator('#editor')).toBeHidden()
  await expect(page.locator('.symbol-location-message')).toHaveCount(0)
  expect(fileRequests).toHaveLength(fileCountBeforeSwitch)
  expect(page.url()).toBe(fullUrl)
  expect(new URL(page.url()).searchParams.get('mode')).toBeNull()
})

test('symbol substring mode leaves symbol prefix explicit search and suggestions unchanged', async ({
  page,
}) => {
  const prefixRequests: URL[] = []
  const substringRequests: URL[] = []
  await installMocks(page, {
    symbolNamePrefixCapability: true,
    symbolNameSubstringCapability: true,
    symbolLocationCapability: true,
    symbolNamePrefix: (url) => {
      prefixRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const prefix = url.searchParams.get('prefix') ?? ''
      if (url.searchParams.get('limit') === '8') {
        return {
          json: symbolNamePrefixResponse(
            snapshot,
            prefix,
            [symbolEntry(3001, 'prefix_suggestion')],
            false,
            8,
          ),
        }
      }
      return {
        json: symbolNamePrefixResponse(
          snapshot,
          prefix,
          [symbolEntry(3002, 'prefix_explicit')],
        ),
      }
    },
    symbolNameSubstring: (url) => {
      substringRequests.push(url)
      return {
        json: symbolNameSubstringResponse(
          url.searchParams.get('snapshot_id') ?? '',
          url.searchParams.get('substring') ?? '',
          [symbolEntry(3003, 'substring_hit')],
        ),
      }
    },
    symbolLocation: (url) => ({
      json: symbolLocationLocated(
        url.searchParams.get('snapshot_id') ?? '',
        Number(url.searchParams.get('symbol_id')),
        symbolEntry(
          Number(url.searchParams.get('symbol_id')),
          'unused',
        ),
        { path: 'src/defs.c', role: 'definition', line: 1 },
      ),
    }),
  })
  await openApp(page)
  const input = page.locator('#search')

  // #106 explicit prefix search and #107 suggestions still work.
  await page.selectOption('#search-mode', 'symbol-prefix')
  await input.focus()
  await input.fill('prefix')
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(1)
  expect(
    prefixRequests.some((request) => request.searchParams.get('limit') === '8'),
  ).toBe(true)
  await input.press('Escape')
  await input.fill('prefix')
  await input.press('Enter')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(1)
  const explicit = prefixRequests.at(-1)!
  expect([...explicit.searchParams.keys()].sort()).toEqual([
    'prefix',
    'snapshot_id',
  ])
  expect(substringRequests).toHaveLength(0)

  // Typing in symbol-substring schedules neither suggestions nor requests.
  await input.fill('')
  await page.selectOption('#search-mode', 'symbol-substring')
  await input.fill('sub')
  await page.waitForTimeout(350)
  expect(substringRequests).toHaveLength(0)
  await expect(page.locator('#symbol-prefix-suggestions')).toBeHidden()
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(0)
  await input.press('Enter')
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(1)
  expect(substringRequests).toHaveLength(1)
  expect([...substringRequests[0].searchParams.keys()].sort()).toEqual([
    'snapshot_id',
    'substring',
  ])

  // Switching back to symbol-prefix still runs the explicit prefix path and
  // prefix suggestions still debounce on input.
  await input.fill('')
  await page.selectOption('#search-mode', 'symbol-prefix')
  await input.focus()
  await input.fill('again')
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(1)
  expect(substringRequests).toHaveLength(1)
})

for (const missingFeature of [
  'symbol_name_qualified_top_k',
  'symbol_location_by_id',
] as const) {
  test(`qualified symbol mode is gated on both capabilities and deep links send zero requests when ${missingFeature} is missing`, async ({
    page,
  }) => {
    await installMocks(page, {
      symbolNameQualifiedCapability:
        missingFeature !== 'symbol_name_qualified_top_k',
      symbolLocationCapability: missingFeature !== 'symbol_location_by_id',
      symbolNameQualified: (url) => ({
        json: symbolNameQualifiedResponse(
          url.searchParams.get('snapshot_id') ?? '',
          url.searchParams.get('container') ?? '',
          url.searchParams.get('name') ?? '',
          [symbolEntry(1, 'run', { container: 'Outer' })],
        ),
      }),
    })
    const forbidden: string[] = []
    page.on('request', (request) => {
      const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
      if (
        pathname === '/api/v1/symbols/name-qualified' ||
        pathname === '/api/v1/symbols/name-substring' ||
        pathname === '/api/v1/symbols/name-prefix' ||
        pathname === '/api/v1/symbols/location' ||
        pathname === '/api/v1/symbols' ||
        pathname === '/api/v1/search' ||
        pathname === '/api/v1/files'
      ) {
        forbidden.push(pathname)
      }
    })
    await page.goto('./?q=run&mode=symbol-qualified&container=Outer')
    const unavailable = page.locator('.symbol-qualified-unavailable')
    await expect(unavailable).toBeVisible()
    await expect(unavailable).toContainText(
      'Qualified symbol search is unavailable on this server.',
    )
    await expect(unavailable).toContainText('features.symbol_name_qualified_top_k')
    await expect(unavailable).toContainText('--symbol-name-qualified')
    await expect(unavailable).toContainText('features.symbol_location_by_id')
    await expect(unavailable).toContainText('no fallback')
    await expect(page.locator('.symbol-qualified-hit')).toHaveCount(0)
    await expect(page.locator('.symbol-qualified-empty')).toHaveCount(0)
    await expect(page.locator('.symbol-qualified-error')).toHaveCount(0)
    await expect(page.locator('#search')).toHaveValue('run')
    await expect(page.locator('#symbol-qualified-container')).toBeHidden()
    await expect(page.locator('#symbol-qualified-container')).toBeDisabled()
    await expect(page.locator('#search-mode')).toHaveValue('symbol-qualified')
    expect(
      await page.locator('#search-mode-symbol-qualified').evaluate(
        (el: HTMLOptionElement) => ({
          disabled: el.disabled,
          hidden: el.hidden,
          text: el.textContent,
        }),
      ),
    ).toEqual({ disabled: true, hidden: true, text: 'Qualified symbol' })
    await page.waitForTimeout(150)
    expect(forbidden).toEqual([])
    const url = new URL(page.url())
    expect(url.searchParams.get('mode')).toBe('symbol-qualified')
    expect(url.searchParams.get('q')).toBe('run')
    expect(url.searchParams.get('container')).toBe('Outer')

    await page.selectOption('#search-mode', 'full')
    await page.locator('#search').fill('panic')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.hit').first()).toBeVisible()
    expect(new URL(page.url()).searchParams.get('mode')).toBeNull()
    expect(
      forbidden.every(
        (pathname) =>
          pathname === '/api/v1/search' || pathname === '/api/v1/files',
      ),
    ).toBe(true)
  })
}

test('qualified symbol mode is explicit-only with independent literal container/name inputs, four outcomes and candidate location', async ({
  page,
}) => {
  const requests: URL[] = []
  const rawRequests: string[] = []
  const locationRequests: URL[] = []
  const fallbackRequests: string[] = []
  const entries = [
    symbolEntry(301, 'run', { kind: 'function', lang: 'c', container: 'Outer' }),
    symbolEntry(302, 'run', { kind: 'method', lang: 'c', container: 'Outer' }),
    symbolEntry(303, 'run', { kind: 'variable', lang: 'c', container: 'Outer' }),
  ]
  await installMocks(page, {
    symbolNameQualifiedCapability: true,
    symbolLocationCapability: true,
    symbolNameQualified: (url) => {
      requests.push(url)
      const container = url.searchParams.get('container') ?? ''
      const name = url.searchParams.get('name') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (name === 'run' && container === 'Outer') {
        return { json: symbolNameQualifiedResponse(snapshot, container, name, entries) }
      }
      if (name === 'many') {
        return {
          json: symbolNameQualifiedResponse(
            snapshot,
            container,
            name,
            entries.slice(0, 2),
            'truncated',
          ),
        }
      }
      if (name === 'budget-hits') {
        return {
          json: symbolNameQualifiedResponse(
            snapshot,
            container,
            name,
            entries,
            'budget_exhausted',
          ),
        }
      }
      if (name === 'budget-empty') {
        return {
          json: symbolNameQualifiedResponse(
            snapshot,
            container,
            name,
            [],
            'budget_exhausted',
          ),
        }
      }
      if (name === 'missing-meta') {
        return {
          json: symbolNameQualifiedResponse(
            snapshot,
            container,
            name,
            [],
            'missing_qualification_metadata',
          ),
        }
      }
      return { json: symbolNameQualifiedResponse(snapshot, container, name, []) }
    },
    symbolLocation: (url) => {
      locationRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const id = Number(url.searchParams.get('symbol_id'))
      if (id === 301) {
        return {
          json: symbolLocationLocated(snapshot, 301, entries[0], {
            path: 'include/api.h',
            role: 'declaration',
            line: 2,
          }),
        }
      }
      if (id === 302) {
        return {
          json: symbolLocationLocated(snapshot, 302, entries[1], {
            path: 'src/defs.c',
            role: 'definition',
            line: 2,
          }),
        }
      }
      return {
        json: {
          snapshot_id: snapshot,
          symbol_id: 303,
          name: entries[2].name,
          scheme: entries[2].scheme,
          kind: entries[2].kind,
          lang: entries[2].lang,
          container: entries[2].container,
          status: 'no_readable_location',
        },
      }
    },
  })
  page.on('request', (request) => {
    const raw = request.url()
    const url = new URL(raw)
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/symbols/name-qualified') rawRequests.push(raw)
    if (
      pathname === '/api/v1/symbols' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/symbols/name-prefix' ||
      pathname === '/api/v1/symbols/name-substring'
    ) {
      fallbackRequests.push(pathname)
    }
  })
  await openApp(page)
  expect(
    await page.locator('#search-mode-symbol-qualified').evaluate(
      (el: HTMLOptionElement) => ({
        disabled: el.disabled,
        hidden: el.hidden,
        text: el.textContent,
      }),
    ),
  ).toEqual({ disabled: false, hidden: false, text: 'Qualified symbol' })
  await expect(page.locator('#symbol-qualified-container')).toBeHidden()
  await page.selectOption('#search-mode', 'symbol-qualified')
  const containerInput = page.locator('#symbol-qualified-container')
  const nameInput = page.locator('#search')
  await expect(containerInput).toBeVisible()
  await expect(containerInput).toBeEnabled()

  // Explicit-only: empty container/name issues zero requests and no suggestions.
  await nameInput.fill('')
  await containerInput.fill('')
  await nameInput.press('Enter')
  await containerInput.fill('')
  await nameInput.fill('run')
  await nameInput.press('Enter')
  await page.waitForTimeout(150)
  expect(requests).toHaveLength(0)
  await expect(page.locator('#symbol-prefix-suggestions')).toBeHidden()
  await containerInput.fill('Outer')
  await containerInput.press('Enter')
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(3)
  await expect(page.locator('.symbol-qualified-hit .ln')).toHaveText([
    'function',
    'method',
    'variable',
  ])
  await expect(page.locator('.symbol-qualified-hit .tx')).toHaveText([
    'run · lang c · l1 · container Outer',
    'run · lang c · l1 · container Outer',
    'run · lang c · l1 · container Outer',
  ])
  expect(
    await page
      .locator('.symbol-qualified-hit')
      .evaluateAll((rows) => rows.map((row) => row.getAttribute('data-symbol-id'))),
  ).toEqual(['301', '302', '303'])
  await expect(page.locator('.meta')).toContainText('Qualified symbol · 3 symbols')
  await expect(page.locator('.meta')).toContainText(SNAPSHOT)
  await expect(page.locator('.symbol-qualified-empty')).toHaveCount(0)
  await expect(page.locator('.symbol-qualified-truncated')).toHaveCount(0)
  await expect(page.locator('.symbol-qualified-budget')).toHaveCount(0)
  await expect(page.locator('.symbol-qualified-missing')).toHaveCount(0)
  await expect(page.locator('.search-more')).toHaveCount(0)
  expect(requests).toHaveLength(1)
  expect([...requests[0].searchParams.keys()].sort()).toEqual([
    'container',
    'name',
    'snapshot_id',
  ])
  expect(requests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(requests[0].searchParams.get('container')).toBe('Outer')
  expect(requests[0].searchParams.get('name')).toBe('run')
  expect(requests[0].searchParams.has('limit')).toBe(false)
  expect(rawRequests[0]).toContain('container=Outer')
  expect(rawRequests[0]).toContain('name=run')
  expect(rawRequests[0]).not.toContain('limit=')
  const urlAfterRun = new URL(page.url())
  expect(urlAfterRun.searchParams.get('q')).toBe('run')
  expect(urlAfterRun.searchParams.get('container')).toBe('Outer')
  expect(urlAfterRun.searchParams.get('mode')).toBe('symbol-qualified')
  expect(urlAfterRun.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(locationRequests).toHaveLength(0)

  // Literal container/name: no split/trim/normalization; each encoded once.
  const literalContainer = '  A::b.c %_+中文  '
  const literalName = '  café\u0301::x%_+  '
  await containerInput.fill(literalContainer)
  await nameInput.fill(literalName)
  await nameInput.press('Enter')
  await expect(page.locator('.symbol-qualified-empty')).toBeVisible()
  expect(requests.at(-1)!.searchParams.get('container')).toBe(literalContainer)
  expect(requests.at(-1)!.searchParams.get('name')).toBe(literalName)
  expect(rawRequests.at(-1)).toContain(
    `container=${encodeURIComponent(literalContainer)}`,
  )
  expect(rawRequests.at(-1)).toContain(`name=${encodeURIComponent(literalName)}`)
  await expect(containerInput).toHaveValue(literalContainer)
  await expect(nameInput).toHaveValue(literalName)
  const literalUrl = new URL(page.url())
  expect(literalUrl.searchParams.get('q')).toBe(literalName)
  expect(literalUrl.searchParams.get('container')).toBe(literalContainer)

  // Four outcomes are rendered distinctly; budget/missing are never no-match.
  await containerInput.fill('Outer')
  await nameInput.fill('many')
  await nameInput.press('Enter')
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(2)
  await expect(page.locator('.symbol-qualified-truncated')).toBeVisible()
  await expect(page.locator('.symbol-qualified-truncated')).toContainText(
    'showing the first 20',
  )
  await expect(page.locator('.symbol-qualified-truncated')).toContainText('no Load more')
  await expect(page.locator('.meta')).toContainText('truncated at 20')

  await nameInput.fill('budget-hits')
  await nameInput.press('Enter')
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(3)
  const budget = page.locator('.symbol-qualified-budget')
  await expect(budget).toBeVisible()
  await expect(budget).toContainText('4096')
  await expect(budget).toContainText('unknown')
  await expect(budget).toContainText('partial result')
  await expect(budget).toContainText('not a no-match')
  await expect(page.locator('.symbol-qualified-empty')).toHaveCount(0)

  await nameInput.fill('budget-empty')
  await nameInput.press('Enter')
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(0)
  await expect(page.locator('.symbol-qualified-budget')).toBeVisible()
  await expect(page.locator('.symbol-qualified-empty')).toHaveCount(0)
  await expect(page.locator('.symbol-qualified-error')).toHaveCount(0)

  await nameInput.fill('missing-meta')
  await nameInput.press('Enter')
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(0)
  const missing = page.locator('.symbol-qualified-missing')
  await expect(missing).toBeVisible()
  await expect(missing).toContainText('Qualification metadata missing')
  await expect(missing).toContainText('not a complete no-match')
  await expect(missing).toContainText('no name-only fallback')
  await expect(page.locator('.symbol-qualified-empty')).toHaveCount(0)
  await expect(page.locator('.symbol-qualified-budget')).toHaveCount(0)

  await nameInput.fill('no-match')
  await nameInput.press('Enter')
  await expect(page.locator('.symbol-qualified-empty')).toContainText(
    'No symbols match this container and name.',
  )
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(0)
  await expect(page.locator('.symbol-qualified-missing')).toHaveCount(0)
  expect(locationRequests).toHaveLength(0)
  expect(fallbackRequests).toEqual([])

  // Clicking an identity uses only its candidate pin/id, preserves the raw
  // role; no_readable preserves candidates and the search URL.
  await containerInput.fill('Outer')
  await nameInput.fill('run')
  await nameInput.press('Enter')
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(3)
  await page.locator('.symbol-qualified-hit[data-symbol-id="301"]').click()
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('include/api.h')
  await expect(
    page.locator('#symbol-location-context .symbol-location-role'),
  ).toHaveText('declaration')
  expect(locationRequests).toHaveLength(1)
  expect([...locationRequests[0].searchParams.keys()].sort()).toEqual([
    'snapshot_id',
    'symbol_id',
  ])
  expect(locationRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(locationRequests[0].searchParams.get('symbol_id')).toBe('301')
  await page.goBack()
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(3)
  await expect(containerInput).toHaveValue('Outer')
  await expect(nameInput).toHaveValue('run')

  const searchUrl = page.url()
  const historyBefore = await page.evaluate(() => history.length)
  await page.locator('.symbol-qualified-hit[data-symbol-id="303"]').click()
  const noReadable = page.locator('.symbol-location-no-readable')
  await expect(noReadable).toBeVisible()
  await expect(noReadable).toContainText('The candidate list is preserved')
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(3)
  await expect(page.locator('#editor')).toBeHidden()
  expect(page.url()).toBe(searchUrl)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)

  await page.selectOption('#search-mode', 'full')
  await expect(page.locator('#symbol-qualified-container')).toBeHidden()
})

test('qualified symbol mode reports errors, pinned Back/Forward and drops stale responses without touching other modes', async ({
  page,
}) => {
  const requests: URL[] = []
  const fallback: string[] = []
  let slowRelease!: () => void
  let slowStarted!: () => void
  const slowGate = new Promise<void>((resolve) => {
    slowRelease = resolve
  })
  const slowStartedPromise = new Promise<void>((resolve) => {
    slowStarted = resolve
  })
  await installMocks(page, {
    symbolNameQualifiedCapability: true,
    symbolLocationCapability: true,
    symbolNameQualifiedGate: async (url) => {
      if (url.searchParams.get('name') === 'slow') {
        slowStarted()
        await slowGate
      }
    },
    symbolNameQualified: (url) => {
      requests.push(url)
      const container = url.searchParams.get('container') ?? ''
      const name = url.searchParams.get('name') ?? ''
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      if (name === 'slow') {
        return {
          json: symbolNameQualifiedResponse(snapshot, container, name, [
            symbolEntry(401, 'slow', { container }),
          ]),
        }
      }
      if (name === 'conflict') {
        return {
          status: 409,
          json: { error: 'snapshot mismatch', code: 'snapshot_mismatch' },
        }
      }
      if (name === 'bad') {
        return {
          status: 400,
          json: { error: 'invalid qualified query', code: 'bad_request' },
        }
      }
      if (name === 'busy') {
        return {
          status: 503,
          json: { error: 'admission queue busy', code: 'busy' },
        }
      }
      if (name === 'fail') {
        return {
          status: 500,
          json: { error: 'internal qualified failure', code: 'internal' },
        }
      }
      if (name === 'late-pin') {
        return {
          json: symbolNameQualifiedResponse(
            'other-snapshot',
            container,
            name,
            [symbolEntry(901, 'late_candidate', { container })],
          ),
        }
      }
      if (name === 'bad-outcome') {
        return {
          json: {
            snapshot_id: snapshot,
            container,
            name,
            limit: 20,
            entries: [],
            outcome: 'mystery',
          },
        }
      }
      return {
        json: symbolNameQualifiedResponse(
          snapshot,
          container,
          name,
          [symbolEntry(402, name, { container })],
        ),
      }
    },
    symbolLocation: (url) => {
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const id = Number(url.searchParams.get('symbol_id'))
      return {
        json: symbolLocationLocated(
          snapshot,
          id,
          symbolEntry(id, 'run', { container: 'Outer' }),
          { path: 'src/defs.c', role: 'definition', line: 1 },
        ),
      }
    },
  })
  page.on('request', (request) => {
    const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
    if (
      pathname === '/api/v1/symbols' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/symbols/name-prefix' ||
      pathname === '/api/v1/symbols/name-substring'
    ) {
      fallback.push(pathname)
    }
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'symbol-qualified')
  const container = page.locator('#symbol-qualified-container')
  const input = page.locator('#search')
  const error = page.locator('.symbol-qualified-error')
  for (const [name, status, code, text] of [
    ['conflict', '409', 'snapshot_mismatch', 'No fallback to the current snapshot'],
    ['bad', '400', 'bad_request', 'Invalid qualified symbol query (400 bad_request)'],
    ['busy', '503', 'busy', 'not a no-match result'],
    ['fail', '500', 'internal', 'Qualified symbol search failed (500 internal)'],
    ['late-pin', '409', 'snapshot_mismatch', 'No fallback to the current snapshot'],
    ['bad-outcome', '502', 'symbol_qualified_invalid', 'Qualified symbol search failed'],
  ] as const) {
    await container.fill('Outer')
    await input.fill(name)
    await input.press('Enter')
    await expect(error).toBeVisible()
    await expect(error).toHaveAttribute('data-http-status', status)
    await expect(error).toHaveAttribute('data-error-code', code)
    await expect(error).toContainText(text)
    await expect(page.locator('.symbol-qualified-hit')).toHaveCount(0)
    await expect(page.locator('.symbol-qualified-empty')).toHaveCount(0)
    await expect(page.locator('.symbol-qualified-budget')).toHaveCount(0)
    await expect(page.locator('.symbol-qualified-missing')).toHaveCount(0)
  }
  expect(fallback).toEqual([])

  // Delayed first page cancelled by empty-draft mode switch: no late revive.
  await page.goto('./')
  await page.selectOption('#search-mode', 'symbol-qualified')
  await container.fill('Outer')
  await input.fill('slow')
  await input.press('Enter')
  await slowStartedPromise
  await expect(page.locator('.loading')).toContainText('Searching…')
  await input.fill('')
  await page.selectOption('#search-mode', 'full')
  const inactive = page.locator('.symbol-qualified-inactive')
  await expect(inactive).toBeVisible()
  slowRelease()
  await page.waitForTimeout(150)
  await expect(inactive).toBeVisible()
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(0)
  await expect(page.locator('.symbol-qualified-error')).toHaveCount(0)

  // Back/Forward restores both independent inputs and pinned history without
  // silently switching CURRENT; an unavailable old-pin URL issues zero requests.
  await page.goto('./?q=run&mode=symbol-qualified&container=Outer')
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(1)
  const firstSearchUrl = page.url()
  await container.fill('Other')
  await input.fill('other')
  await input.press('Enter')
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(1)
  expect(new URL(page.url()).searchParams.get('container')).toBe('Other')
  await page.goBack()
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(1)
  await expect(page.locator('#symbol-qualified-container')).toHaveValue('Outer')
  await expect(page.locator('#search')).toHaveValue('run')
  expect(new URL(page.url()).searchParams.get('container')).toBe('Outer')
  expect(
    await page.locator('.symbol-qualified-hit').getAttribute('data-symbol-id'),
  ).toBe('402')
  await page.goForward()
  await expect(page.locator('#symbol-qualified-container')).toHaveValue('Other')
  await expect(page.locator('#search')).toHaveValue('other')
  expect(new URL(page.url()).searchParams.get('container')).toBe('Other')
  expect(firstSearchUrl).toContain('container=Outer')

  const beforeOldPin = requests.length
  await page.goto('./?q=run&mode=symbol-qualified&container=Outer&snapshot_id=fixture-snapshot-old')
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(0)
  await page.waitForTimeout(150)
  expect(requests.length).toBe(beforeOldPin)
})

test('qualified symbol container owns its IME composition lifecycle and submits the final value exactly once', async ({
  page,
}) => {
  const requests: URL[] = []
  await installMocks(page, {
    symbolNameQualifiedCapability: true,
    symbolLocationCapability: true,
    symbolNameQualified: (url) => {
      requests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const container = url.searchParams.get('container') ?? ''
      const name = url.searchParams.get('name') ?? ''
      return {
        json: symbolNameQualifiedResponse(snapshot, container, name, [
          symbolEntry(501, name, { kind: 'function', lang: 'c', container }),
        ]),
      }
    },
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'symbol-qualified')
  const container = page.locator('#symbol-qualified-container')
  const input = page.locator('#search')
  const pressSyntheticEnter = async (
    locator: typeof container,
    init: { isComposing: boolean; keyCode: number },
  ) => {
    await locator.evaluate(
      (el, opts) => {
        const event = new KeyboardEvent('keydown', {
          key: 'Enter',
          code: 'Enter',
          bubbles: true,
          cancelable: true,
          isComposing: opts.isComposing,
        })
        Object.defineProperty(event, 'keyCode', { value: opts.keyCode })
        Object.defineProperty(event, 'which', { value: opts.keyCode })
        el.dispatchEvent(event)
      },
      init,
    )
  }

  await container.fill('Outer')
  await input.fill('run')
  const urlBefore = page.url()
  const historyBefore = await page.evaluate(() => history.length)

  // Preserved event-level guards: IME candidate keys (isComposing or keyCode
  // 229) never submit even when the container is not composing.
  await pressSyntheticEnter(container, { isComposing: true, keyCode: 13 })
  await pressSyntheticEnter(container, { isComposing: false, keyCode: 229 })
  await page.waitForTimeout(100)
  expect(requests).toHaveLength(0)
  expect(page.url()).toBe(urlBefore)

  // Container's own composition state: compositionstart -> composing input ->
  // synthetic Enter(isComposing=false, keyCode=13) must be blocked without
  // relying on the name input's searchImeComposing flag.
  await container.evaluate((el) => {
    el.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }))
    const field = el as HTMLInputElement
    field.value = 'zhong'
    field.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        isComposing: true,
        inputType: 'insertCompositionText',
        data: 'zhong',
      }),
    )
  })
  await pressSyntheticEnter(container, { isComposing: false, keyCode: 13 })
  await page.waitForTimeout(150)
  expect(requests).toHaveLength(0)
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(0)

  // compositionend + final Chinese value, then a normal Enter submits exactly
  // once with the literal final value (no intermediate composing value, no
  // duplicate submit).
  await container.evaluate((el) => {
    const field = el as HTMLInputElement
    field.dispatchEvent(
      new CompositionEvent('compositionend', { bubbles: true, data: '构造' }),
    )
    field.value = '构造'
    field.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        isComposing: false,
        inputType: 'insertCompositionText',
        data: '构造',
      }),
    )
  })
  await container.press('Enter')
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(1)
  expect(requests).toHaveLength(1)
  expect(requests[0].searchParams.get('container')).toBe('构造')
  expect(requests[0].searchParams.get('name')).toBe('run')
  await page.waitForTimeout(150)
  expect(requests).toHaveLength(1)
  const finalUrl = new URL(page.url())
  expect(finalUrl.searchParams.get('container')).toBe('构造')
  expect(finalUrl.searchParams.get('q')).toBe('run')
  expect(finalUrl.searchParams.get('mode')).toBe('symbol-qualified')
})

test('empty-draft mode switch clears rendered qualified rows and resubmit recovers without late revive', async ({
  page,
}) => {
  const qualifiedRequests: URL[] = []
  const locationRequests: URL[] = []
  const fallbackRequests: string[] = []
  let releaseLocation!: () => void
  let markLocationStarted!: () => void
  const locationGate = new Promise<void>((resolve) => {
    releaseLocation = resolve
  })
  const locationStarted = new Promise<void>((resolve) => {
    markLocationStarted = resolve
  })
  await installMocks(page, {
    symbolNameQualifiedCapability: true,
    symbolLocationCapability: true,
    symbolNameQualified: (url) => {
      qualifiedRequests.push(url)
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const container = url.searchParams.get('container') ?? ''
      const name = url.searchParams.get('name') ?? ''
      return {
        json: symbolNameQualifiedResponse(snapshot, container, name, [
          symbolEntry(601, name, { kind: 'function', lang: 'c', container }),
        ]),
      }
    },
    symbolLocationGate: async (url) => {
      locationRequests.push(url)
      markLocationStarted()
      await locationGate
    },
    symbolLocation: (url) => {
      const snapshot = url.searchParams.get('snapshot_id') ?? ''
      const id = Number(url.searchParams.get('symbol_id'))
      return {
        json: symbolLocationLocated(
          snapshot,
          id,
          symbolEntry(id, 'run', { container: 'Outer' }),
          { path: 'src/defs.c', role: 'definition', line: 1 },
        ),
      }
    },
  })
  page.on('request', (request) => {
    const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
    if (
      pathname === '/api/v1/symbols' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/symbols/name-prefix' ||
      pathname === '/api/v1/symbols/name-substring'
    ) {
      fallbackRequests.push(pathname)
    }
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'symbol-qualified')
  const container = page.locator('#symbol-qualified-container')
  const input = page.locator('#search')
  await container.fill('Outer')
  await input.fill('run')
  await input.press('Enter')
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(1)

  // Start a candidate location request and leave it pending.
  await page.locator('.symbol-qualified-hit').click()
  await locationStarted
  const submittedUrl = page.url()
  const historyBefore = await page.evaluate(() => history.length)

  // Empty draft + mode switch must clear the stale rendered qualified row
  // instead of leaving a dead interactive button, without re-running a search
  // or rewriting the URL/history.
  await input.fill('')
  await page.selectOption('#search-mode', 'full')
  const inactive = page.locator('.symbol-qualified-inactive')
  await expect(inactive).toBeVisible()
  await expect(inactive).toContainText(
    'This Qualified symbol search is no longer active',
  )
  await expect(inactive).toContainText(
    'Submit a new Qualified symbol search to continue',
  )
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(0)
  await expect(page.locator('.symbol-qualified-empty')).toHaveCount(0)
  await expect(page.locator('.symbol-location-message')).toHaveCount(0)
  await expect(page.locator('#editor')).toBeHidden()
  await expect(container).toBeHidden()
  expect(qualifiedRequests).toHaveLength(1)
  expect(locationRequests).toHaveLength(1)
  expect(fallbackRequests).toEqual([])
  expect(page.url()).toBe(submittedUrl)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)

  // Late location response after the mode switch cannot open the editor,
  // revive rows/messages or rewrite the URL.
  releaseLocation()
  await page.waitForTimeout(150)
  await expect(inactive).toBeVisible()
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(0)
  await expect(page.locator('.symbol-location-message')).toHaveCount(0)
  await expect(page.locator('#editor')).toBeHidden()
  expect(page.url()).toBe(submittedUrl)

  // Returning to Qualified does not auto-run; explicit resubmit recovers.
  await page.selectOption('#search-mode', 'symbol-qualified')
  await expect(inactive).toBeVisible()
  await expect(container).toBeVisible()
  await expect(container).toHaveValue('Outer')
  await expect(input).toHaveValue('')
  expect(qualifiedRequests).toHaveLength(1)
  await input.fill('run')
  await input.press('Enter')
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(1)
  await expect(inactive).toHaveCount(0)
  expect(qualifiedRequests).toHaveLength(2)

  // An unrelated non-empty Full search is untouched by the empty-draft switch
  // back to Full: its normal rows remain visible.
  await input.fill('panic')
  await page.selectOption('#search-mode', 'full')
  await expect(page.locator('.hit').first()).toBeVisible()
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(0)
  await input.fill('')
  await page.selectOption('#search-mode', 'symbol-qualified')
  await expect(page.locator('.hit').first()).toBeVisible()
  await expect(page.locator('.symbol-qualified-inactive')).toHaveCount(0)
  expect(fallbackRequests.every((pathname) => pathname === '/api/v1/search')).toBe(
    true,
  )
})

function relationshipEdge(
  overrides: Record<string, unknown> = {},
) {
  return {
    relationship_id: 1,
    origin: 'A',
    source_symbol: 'cxx . demo/ Source#',
    target_symbol: 'cxx . demo/ Target#',
    source_symbol_id: 1,
    target_symbol_id: 2,
    source_file_id: 1,
    source_file: 'src/defs.c',
    is_reference: true,
    is_implementation: false,
    is_type_definition: false,
    is_definition: false,
    ...overrides,
  }
}

function relationshipsResponse(
  symbol_id: number,
  direction: string,
  edges: Array<Record<string, unknown>>,
  overrides: Record<string, unknown> = {},
) {
  return {
    snapshot_id: SNAPSHOT,
    symbol_id,
    direction,
    origin: null,
    limit: 20,
    edges,
    truncated: false,
    ...overrides,
  }
}

function makeTreeDescendantGate() {
  let release!: () => void
  let markStarted!: () => void
  const promise = new Promise<void>((resolve) => {
    release = resolve
  })
  const started = new Promise<void>((resolve) => {
    markStarted = resolve
  })
  return { promise, started, release, markStarted }
}

test('recursive descendant directory action is capability gated with zero requests and explicit unavailable state', async ({
  page,
}) => {
  const requests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (
      url.pathname.replace(/^\/openxref/, '') === '/api/v1/tree/descendants'
    ) {
      requests.push(url)
    }
  })
  await installMocks(page)
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await expect(page.locator('.tree-descendant-open')).toHaveCount(0)
  const unavailable = page.locator('.tree-descendant-unavailable')
  await expect(unavailable).toBeVisible()
  await expect(unavailable).toContainText('features.tree_descendant_top_k')
  await expect(unavailable).toContainText('no fallback')
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-empty')).toHaveCount(0)
  await page.locator('#search').focus()
  await page.waitForTimeout(120)
  expect(requests).toHaveLength(0)

  await page.goto('./?dir=')
  await expect(page.locator('.dir-row')).toHaveCount(2)
  await expect(page.locator('.tree-descendant-open')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-unavailable')).toBeVisible()
  await page.locator('.dir-row', { hasText: 'src' }).click()
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await expect(page.locator('.tree-descendant-open')).toHaveCount(0)
  expect(requests).toHaveLength(0)
})

test('recursive descendant directories are explicit with root/deep requests, truncation/empty states and pinned directory open', async ({
  page,
}) => {
  const requests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (
      url.pathname.replace(/^\/openxref/, '') === '/api/v1/tree/descendants'
    ) {
      requests.push(url)
    }
  })
  await installMocks(page, {
    treeDescendantCapability: true,
    treeDescendant: (url) => {
      const directory = url.searchParams.get('directory') ?? ''
      if (directory === '') {
        return {
          json: treeDescendantResponse(
            SNAPSHOT,
            '',
            ['src', 'src/nested', '中文 空格+%_'],
            true,
            3,
          ),
        }
      }
      if (directory === 'src') {
        return {
          json: treeDescendantResponse(
            SNAPSHOT,
            'src',
            ['src/nested', 'src/中文 空格+%_'],
            false,
            20,
          ),
        }
      }
      if (directory === 'src/nested') {
        return {
          json: treeDescendantResponse(SNAPSHOT, 'src/nested', [], false, 20),
        }
      }
      return {
        json: treeDescendantResponse(SNAPSHOT, directory, [], false, 20),
      }
    },
  })
  await page.goto('./?dir=')
  await expect(page.locator('.dir-row')).toHaveCount(2)
  const open = page.locator('.tree-descendant-open')
  await expect(open).toBeVisible()
  await expect(open).toBeEnabled()
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  expect(requests).toHaveLength(0)

  await page.locator('#search').focus()
  await page.waitForTimeout(100)
  expect(requests).toHaveLength(0)

  const urlBefore = page.url()
  const historyBefore = await page.evaluate(() => history.length)
  await open.click()
  await expect(page.locator('.tree-descendant-panel')).toBeVisible()
  await expect(page.locator('.tree-descendant-entry')).toHaveText([
    'src',
    'src/nested',
    '中文 空格+%_',
  ])
  const truncated = page.locator('.tree-descendant-truncated')
  await expect(truncated).toBeVisible()
  await expect(truncated).toContainText('first 3 descendant directories')
  await expect(truncated).toContainText('no Load more or pagination')
  await expect(truncated).toContainText('does not infer a total')
  await expect(page.locator('.tree-descendant-empty')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-meta')).toContainText(SNAPSHOT)
  await expect(page.locator('.tree-descendant-meta')).toContainText('directory /')
  expect(requests).toHaveLength(1)
  expect([...requests[0].searchParams.keys()].sort()).toEqual([
    'directory',
    'snapshot_id',
  ])
  expect(requests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(requests[0].searchParams.get('directory')).toBe('')
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)
  await expect(page.locator('.dir-row')).toHaveCount(2)

  // Repeated explicit request uses the same pinned directory and stays live.
  await open.click()
  await expect.poll(() => requests.length).toBe(2)
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(3)

  await page.locator('.tree-descendant-entry[data-path="src/nested"]').click()
  await expect(page.locator('.dir-row')).toHaveCount(1)
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  expect(new URL(page.url()).searchParams.get('dir')).toBe('src/nested')
  await expect(page.locator('.tree-descendant-open')).toBeVisible()
  await expect(page.locator('.tree-descendant-open')).toBeEnabled()

  requests.length = 0
  await page.locator('.tree-descendant-open').click()
  await expect(page.locator('.tree-descendant-empty')).toBeVisible()
  await expect(page.locator('.tree-descendant-empty')).toContainText(
    'No descendant directories.',
  )
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-truncated')).toHaveCount(0)
  expect(requests).toHaveLength(1)
  expect(requests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(requests[0].searchParams.get('directory')).toBe('src/nested')
  await expect(page.locator('.dir-row')).toHaveCount(1)
})

test('recursive descendant errors show explicit wrong pin and 500 feedback and retry with the same pin', async ({
  page,
}) => {
  const requests: URL[] = []
  let mode: 'wrong-pin' | 'server-error' | 'ok' = 'wrong-pin'
  await installMocks(page, {
    treeDescendantCapability: true,
    treeDescendant: (url) => {
      requests.push(url)
      const directory = url.searchParams.get('directory') ?? ''
      if (mode === 'wrong-pin') {
        return {
          json: treeDescendantResponse(
            OLD_SNAPSHOT,
            directory,
            ['src/stale'],
            false,
          ),
        }
      }
      if (mode === 'server-error') {
        return { status: 500, json: { error: 'boom', code: 'internal' } }
      }
      return {
        json: treeDescendantResponse(
          SNAPSHOT,
          directory,
          ['src/nested'],
          false,
        ),
      }
    },
  })
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  const urlBefore = page.url()
  await page.locator('.tree-descendant-open').click()
  const error = page.locator('.tree-descendant-error')
  await expect(error).toBeVisible()
  await expect(error).toHaveClass(/tree-descendant-snapshot-mismatch/)
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toContainText('Snapshot mismatch')
  await expect(error).toContainText('No fallback to the current snapshot was performed')
  await expect(error).toContainText(SNAPSHOT)
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-empty')).toHaveCount(0)
  expect(page.url()).toBe(urlBefore)
  await expect(page.locator('.dir-row')).toHaveCount(6)

  mode = 'server-error'
  await page.locator('.tree-descendant-retry').click()
  await expect(error).toContainText('HTTP 500')
  await expect(error).toHaveAttribute('data-error-code', 'internal')
  await expect(error).toHaveAttribute('data-http-status', '500')
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(0)

  mode = 'ok'
  await page.locator('.tree-descendant-retry').click()
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(1)
  await expect(page.locator('.tree-descendant-entry')).toHaveText(['src/nested'])
  await expect(page.locator('.tree-descendant-error')).toHaveCount(0)
  expect(requests).toHaveLength(3)
  expect(
    requests.every(
      (request) =>
        request.searchParams.get('snapshot_id') === SNAPSHOT &&
        request.searchParams.get('directory') === 'src',
    ),
  ).toBe(true)
})

test('recursive descendant pending responses are dropped on directory switch and panel close without dead buttons', async ({
  page,
}) => {
  const rootGate = makeTreeDescendantGate()
  const srcGate = makeTreeDescendantGate()
  let gateSrcOnce = true
  await installMocks(page, {
    treeDescendantCapability: true,
    treeDescendantGate: async (url) => {
      const directory = url.searchParams.get('directory') ?? ''
      if (directory === '') {
        rootGate.markStarted()
        await rootGate.promise
      }
      if (directory === 'src' && gateSrcOnce) {
        gateSrcOnce = false
        srcGate.markStarted()
        await srcGate.promise
      }
    },
    treeDescendant: (url) => {
      const directory = url.searchParams.get('directory') ?? ''
      return {
        json: treeDescendantResponse(
          SNAPSHOT,
          directory,
          directory === '' ? ['src/stale-root'] : ['src/stale'],
          false,
        ),
      }
    },
  })
  await page.goto('./?dir=')
  await expect(page.locator('.dir-row')).toHaveCount(2)
  await page.locator('.tree-descendant-open').click()
  await rootGate.started
  await expect(page.locator('.tree-descendant-loading')).toBeVisible()
  await page.locator('.dir-row', { hasText: 'src' }).click()
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  rootGate.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-open')).toBeVisible()
  await expect(page.locator('.tree-descendant-open')).toBeEnabled()
  await expect(page.locator('.dir-row')).toHaveCount(6)
  expect(new URL(page.url()).searchParams.get('dir')).toBe('src')

  const urlBeforeClose = page.url()
  const historyBeforeClose = await page.evaluate(() => history.length)
  await page.locator('.tree-descendant-open').click()
  await srcGate.started
  await expect(page.locator('.tree-descendant-loading')).toBeVisible()
  await page.locator('.tree-descendant-close').click()
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-open')).toBeFocused()
  await expect(page.locator('.tree-descendant-open')).toBeEnabled()
  expect(page.url()).toBe(urlBeforeClose)
  expect(await page.evaluate(() => history.length)).toBe(historyBeforeClose)
  srcGate.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(0)
  await expect(page.locator('#editor')).toBeHidden()
  await expect(page.locator('.tree-descendant-open')).toBeEnabled()

  // A fresh explicit request after close still works (no dead button/state).
  await page.locator('.tree-descendant-open').click()
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(1)
  await expect(page.locator('.tree-descendant-entry')).toHaveText(['src/stale'])
})

test('recursive descendant pending responses are dropped on Back/Forward and action remains usable', async ({
  page,
}) => {
  const gates = [makeTreeDescendantGate(), makeTreeDescendantGate()]
  let gateIndex = 0
  await installMocks(page, {
    treeDescendantCapability: true,
    treeDescendantGate: async () => {
      const gate = gates[gateIndex]
      gateIndex += 1
      if (gate) {
        gate.markStarted()
        await gate.promise
      }
    },
    treeDescendant: (url) => {
      const directory = url.searchParams.get('directory') ?? ''
      return {
        json: treeDescendantResponse(
          SNAPSHOT,
          directory,
          directory === '' ? ['src/stale-back'] : ['src/stale-forward'],
          false,
        ),
      }
    },
  })
  await page.goto('./?dir=')
  await expect(page.locator('.dir-row')).toHaveCount(2)
  await page.locator('.dir-row', { hasText: 'src' }).click()
  await expect(page.locator('.dir-row')).toHaveCount(6)
  expect(new URL(page.url()).searchParams.get('dir')).toBe('src')

  await page.locator('.tree-descendant-open').click()
  await gates[0].started
  await expect(page.locator('.tree-descendant-loading')).toBeVisible()
  await page.goBack()
  await expect(page.locator('.dir-row')).toHaveCount(2)
  expect(new URL(page.url()).searchParams.get('dir')).toBe('')
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  gates[0].release()
  await page.waitForTimeout(150)
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-open')).toBeVisible()
  await expect(page.locator('.tree-descendant-open')).toBeEnabled()

  await page.locator('.tree-descendant-open').click()
  await gates[1].started
  await expect(page.locator('.tree-descendant-loading')).toBeVisible()
  await page.goForward()
  await expect(page.locator('.dir-row')).toHaveCount(6)
  expect(new URL(page.url()).searchParams.get('dir')).toBe('src')
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  gates[1].release()
  await page.waitForTimeout(150)
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-open')).toBeVisible()
  await expect(page.locator('.tree-descendant-open')).toBeEnabled()
  await page.locator('.tree-descendant-open').click()
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(1)
  await expect(page.locator('.tree-descendant-entry')).toHaveText([
    'src/stale-forward',
  ])
})

test('recursive descendant and directory history swap pending first pages in both directions without stuck sessions or late revival', async ({
  page,
}) => {
  const historyGate = makeTreeDescendantGate()
  const descendantGate = makeTreeDescendantGate()
  let historyFirstPageRequests = 0
  let historyFirstPageResponses = 0
  let descendantRequests = 0
  const historyRequests: URL[] = []
  const descendantRequestsLog: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    const p = url.pathname.replace(/^\/openxref/, '')
    if (p === '/api/v1/directory/history/pages') historyRequests.push(url)
    if (p === '/api/v1/tree/descendants') descendantRequestsLog.push(url)
  })
  await installMocks(page, {
    directoryHistoryPagesCapability: true,
    treeDescendantCapability: true,
    directoryHistoryPagesGate: async (url) => {
      if (!url.searchParams.has('page_token')) {
        historyFirstPageRequests += 1
        if (historyFirstPageRequests === 1) {
          historyGate.markStarted()
          await historyGate.promise
        }
      }
    },
    directoryHistoryPages: (url) => {
      const path = url.searchParams.get('path') ?? 'src'
      if (!url.searchParams.has('page_token')) {
        historyFirstPageResponses += 1
        return {
          json: directoryHistoryPageResponse(
            SNAPSHOT,
            path,
            [
              directoryHistoryEntry(
                historyFirstPageResponses === 1
                  ? 'stale-first-page'
                  : `fresh-first-page-${historyFirstPageResponses}`,
                historyFirstPageResponses === 1
                  ? 'STALE PENDING FIRST PAGE'
                  : `FRESH FIRST PAGE ${historyFirstPageResponses}`,
              ),
            ],
            { complete: true, range_exhausted: true, next_page_token: null },
          ),
        }
      }
      return {
        json: directoryHistoryPageResponse(SNAPSHOT, path, [], {
          complete: true,
          range_exhausted: true,
          next_page_token: null,
        }),
      }
    },
    treeDescendantGate: async () => {
      descendantRequests += 1
      if (descendantRequests === 2) {
        descendantGate.markStarted()
        await descendantGate.promise
      }
    },
    treeDescendant: (url) => {
      const directory = url.searchParams.get('directory') ?? ''
      return {
        json: treeDescendantResponse(
          SNAPSHOT,
          directory,
          [`${directory || 'root'}/descendant-${descendantRequests}`],
          false,
          20,
        ),
      }
    },
  })
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)

  // Pending directory-history first page -> descendant replaces it; the old
  // response is dropped and a fresh explicit history click requests a new page.
  await page.locator('.directory-history-open').click()
  await historyGate.started
  await expect(page.locator('.directory-history-loading')).toBeVisible()
  expect(historyFirstPageRequests).toBe(1)
  await page.locator('.tree-descendant-open').click()
  await expect(page.locator('.tree-descendant-entry')).toHaveText([
    'src/descendant-1',
  ])
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  historyGate.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.tree-descendant-panel')).toBeVisible()
  await expect(page.locator('.tree-descendant-entry')).toHaveText([
    'src/descendant-1',
  ])
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  await expect(page.locator('.directory-history-entry')).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('STALE PENDING FIRST PAGE')
  expect(historyFirstPageRequests).toBe(1)

  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-panel')).toBeVisible()
  await expect(page.locator('.directory-history-entry')).toContainText(
    'FRESH FIRST PAGE 2',
  )
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  expect(historyFirstPageRequests).toBe(2)
  await page.locator('.directory-history-close').click()
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)

  // Pending descendant -> history replaces it; the stale descendant response
  // is dropped and a later explicit descendant click still works.
  await page.locator('.tree-descendant-open').click()
  await descendantGate.started
  await expect(page.locator('.tree-descendant-loading')).toBeVisible()
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-panel')).toBeVisible()
  await expect(page.locator('.directory-history-entry')).toContainText(
    'FRESH FIRST PAGE 3',
  )
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  descendantGate.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.directory-history-panel')).toBeVisible()
  await expect(page.locator('.directory-history-entry')).toContainText(
    'FRESH FIRST PAGE 3',
  )
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(0)
  expect(historyFirstPageRequests).toBe(3)

  await page.locator('.tree-descendant-open').click()
  await expect(page.locator('.tree-descendant-panel')).toBeVisible()
  await expect(page.locator('.tree-descendant-entry')).toHaveText([
    'src/descendant-3',
  ])
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  expect(historyFirstPageRequests).toBe(3)
  expect(descendantRequests).toBe(3)
  expect(historyRequests).toHaveLength(3)
  expect(
    historyRequests.every(
      (request) =>
        [...request.searchParams.keys()].sort().join(',') === 'path,snapshot_id' &&
        request.searchParams.get('path') === 'src' &&
        request.searchParams.get('snapshot_id') === SNAPSHOT,
    ),
  ).toBe(true)
  expect(descendantRequestsLog).toHaveLength(3)
  expect(
    descendantRequestsLog.every(
      (request) =>
        [...request.searchParams.keys()].sort().join(',') === 'directory,snapshot_id' &&
        request.searchParams.get('directory') === 'src' &&
        request.searchParams.get('snapshot_id') === SNAPSHOT,
    ),
  ).toBe(true)
})

test('recursive descendant swap with pending directory history load more does not leave inFlight stuck', async ({
  page,
}) => {
  const loadMoreGate = makeTreeDescendantGate()
  let firstPageRequests = 0
  let firstPageResponses = 0
  const historyPageRequests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/directory/history/pages') {
      historyPageRequests.push(url)
    }
  })
  await installMocks(page, {
    directoryHistoryPagesCapability: true,
    treeDescendantCapability: true,
    directoryHistoryPagesGate: async (url) => {
      if (url.searchParams.get('page_token') === 'tok-slow') {
        loadMoreGate.markStarted()
        await loadMoreGate.promise
      }
    },
    directoryHistoryPages: (url) => {
      const path = url.searchParams.get('path') ?? 'src'
      const token = url.searchParams.get('page_token')
      if (token === 'tok-slow') {
        return {
          json: directoryHistoryPageResponse(
            SNAPSHOT,
            path,
            [directoryHistoryEntry('stale-more', 'STALE LOAD MORE')],
            { complete: true, range_exhausted: true, next_page_token: null },
          ),
        }
      }
      if (token !== null) {
        return {
          status: 400,
          json: { error: 'unexpected page token', code: 'invalid_page_token' },
        }
      }
      firstPageRequests += 1
      firstPageResponses += 1
      if (firstPageResponses === 1) {
        return {
          json: directoryHistoryPageResponse(
            SNAPSHOT,
            path,
            [directoryHistoryEntry('first-page', 'FIRST PAGE ONE')],
            {
              has_next: true,
              complete: false,
              range_exhausted: false,
              next_page_token: 'tok-slow',
              commits_scanned: 1,
              output_bytes: 100,
            },
          ),
        }
      }
      return {
        json: directoryHistoryPageResponse(
          SNAPSHOT,
          path,
          [directoryHistoryEntry('fresh-page', 'FRESH PAGE AFTER SWAP')],
          { complete: true, range_exhausted: true, next_page_token: null },
        ),
      }
    },
    treeDescendant: (url) => {
      const directory = url.searchParams.get('directory') ?? ''
      return {
        json: treeDescendantResponse(
          SNAPSHOT,
          directory,
          ['src/descendant-load-more-swap'],
          false,
          20,
        ),
      }
    },
  })
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-entry')).toContainText(
    'FIRST PAGE ONE',
  )
  await page.locator('.directory-history-more').click()
  await loadMoreGate.started
  await expect(page.locator('.directory-history-more')).toHaveAttribute(
    'aria-busy',
    'true',
  )
  expect(historyPageRequests).toHaveLength(2)

  await page.locator('.tree-descendant-open').click()
  await expect(page.locator('.tree-descendant-panel')).toBeVisible()
  await expect(page.locator('.tree-descendant-entry')).toHaveText([
    'src/descendant-load-more-swap',
  ])
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  loadMoreGate.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.tree-descendant-panel')).toBeVisible()
  await expect(page.locator('.tree-descendant-entry')).toHaveText([
    'src/descendant-load-more-swap',
  ])
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  await expect(page.locator('.directory-history-entry')).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('STALE LOAD MORE')

  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-panel')).toBeVisible()
  await expect(page.locator('.directory-history-entry')).toContainText(
    'FRESH PAGE AFTER SWAP',
  )
  await expect(page.locator('.directory-history-more')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  expect(firstPageRequests).toBe(2)
  expect(historyPageRequests).toHaveLength(3)
  expect(historyPageRequests.map((url) => url.searchParams.get('page_token'))).toEqual([
    null,
    'tok-slow',
    null,
  ])
})

test('recursive descendant swap with pending directory history restart does not leave restarting stuck', async ({
  page,
}) => {
  const restartGate = makeTreeDescendantGate()
  let firstPageGates = 0
  let firstPageResponses = 0
  const historyPageRequests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/directory/history/pages') {
      historyPageRequests.push(url)
    }
  })
  await installMocks(page, {
    directoryHistoryPagesCapability: true,
    treeDescendantCapability: true,
    directoryHistoryPagesGate: async (url) => {
      if (!url.searchParams.has('page_token')) {
        firstPageGates += 1
        if (firstPageGates === 2) {
          restartGate.markStarted()
          await restartGate.promise
        }
      }
    },
    directoryHistoryPages: (url) => {
      const path = url.searchParams.get('path') ?? 'src'
      const token = url.searchParams.get('page_token')
      if (token === 'tok-fail') {
        return {
          status: 500,
          json: { error: 'page load failed', code: 'internal' },
        }
      }
      if (token !== null) {
        return {
          status: 400,
          json: { error: 'unexpected page token', code: 'invalid_page_token' },
        }
      }
      firstPageResponses += 1
      if (firstPageResponses === 1) {
        return {
          json: directoryHistoryPageResponse(
            SNAPSHOT,
            path,
            [directoryHistoryEntry('restart-base', 'RESTART BASELINE')],
            {
              has_next: true,
              complete: false,
              range_exhausted: false,
              next_page_token: 'tok-fail',
              commits_scanned: 1,
              output_bytes: 100,
            },
          ),
        }
      }
      if (firstPageResponses === 2) {
        return {
          json: directoryHistoryPageResponse(
            SNAPSHOT,
            path,
            [directoryHistoryEntry('stale-restart', 'STALE RESTART ROWS')],
            { complete: true, range_exhausted: true, next_page_token: null },
          ),
        }
      }
      return {
        json: directoryHistoryPageResponse(
          SNAPSHOT,
          path,
          [directoryHistoryEntry('fresh-restart', 'FRESH AFTER RESTART SWAP')],
          { complete: true, range_exhausted: true, next_page_token: null },
        ),
      }
    },
    treeDescendant: (url) => {
      const directory = url.searchParams.get('directory') ?? ''
      return {
        json: treeDescendantResponse(
          SNAPSHOT,
          directory,
          ['src/descendant-restart-swap'],
          false,
          20,
        ),
      }
    },
  })
  await page.goto('./?dir=src')
  await expect(page.locator('.dir-row')).toHaveCount(6)
  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-entry')).toContainText(
    'RESTART BASELINE',
  )
  await page.locator('.directory-history-more').click()
  await expect(page.locator('.directory-history-page-error')).toBeVisible()
  await expect(page.locator('.directory-history-reload')).toBeVisible()

  await page.locator('.directory-history-reload').click()
  await restartGate.started
  await expect(page.locator('.directory-history-reloading')).toBeVisible()
  await page.locator('.tree-descendant-open').click()
  await expect(page.locator('.tree-descendant-panel')).toBeVisible()
  await expect(page.locator('.tree-descendant-entry')).toHaveText([
    'src/descendant-restart-swap',
  ])
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  restartGate.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.tree-descendant-panel')).toBeVisible()
  await expect(page.locator('.directory-history-panel')).toHaveCount(0)
  await expect(page.locator('.directory-history-entry')).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('STALE RESTART ROWS')

  await page.locator('.directory-history-open').click()
  await expect(page.locator('.directory-history-panel')).toBeVisible()
  await expect(page.locator('.directory-history-entry')).toContainText(
    'FRESH AFTER RESTART SWAP',
  )
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  expect(firstPageGates).toBe(3)
  expect(historyPageRequests.map((url) => url.searchParams.get('page_token'))).toEqual([
    null,
    'tok-fail',
    null,
    null,
  ])
})

test('stored SCIP relationships capability gate shows explicit no-fallback unavailable with zero requests', async ({
  page,
}) => {
  const requests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/relationships') {
      requests.push(url)
    }
  })
  await installMocks(page)
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#xref')).toContainText('RESOLVED')
  const unavailable = page.locator('.xref-relationships-unavailable')
  await expect(unavailable).toBeVisible()
  await expect(unavailable).toContainText('features.relationships')
  await expect(unavailable).toContainText('no fallback')
  await expect(page.locator('.xref-relationships-open')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-direction')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-empty')).toHaveCount(0)
  await page.locator('#search').focus()
  await page.waitForTimeout(120)
  expect(requests).toHaveLength(0)
})

test('stored SCIP relationships old pinned URL stays unavailable with zero requests', async ({
  page,
}) => {
  const requests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/relationships') {
      requests.push(url)
    }
  })
  await installMocks(page, { relationshipsCapability: true })
  await page.goto(
    `./?path=src/systemcalls.c&line=1&snapshot_id=${OLD_SNAPSHOT}`,
  )
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('.xref-relationships-open')).toHaveCount(0)
  await page.waitForTimeout(150)
  expect(requests).toHaveLength(0)
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(
    OLD_SNAPSHOT,
  )
})

test('stored SCIP relationships are explicit raw producer evidence with exact request and direction submit', async ({
  page,
}) => {
  const edges = [
    relationshipEdge({
      relationship_id: 7,
      origin: 'B',
      source_symbol: 'raw/source B',
      target_symbol: 'raw target B',
      source_symbol_id: 11,
      target_symbol_id: 12,
      source_file_id: 999999,
      source_file: null,
      is_reference: false,
      is_implementation: true,
      is_type_definition: false,
      is_definition: false,
    }),
    relationshipEdge({
      relationship_id: 8,
      origin: 'A',
      source_symbol: 'raw/source A',
      target_symbol: 'raw target A',
      source_symbol_id: 11,
      target_symbol_id: 13,
      source_file_id: 1,
      source_file: 'src/defs.c',
      is_reference: false,
      is_implementation: false,
      is_type_definition: true,
      is_definition: false,
    }),
  ]
  const requests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/relationships') {
      requests.push(url)
    }
  })
  await installMocks(page, {
    relationshipsCapability: true,
    relationships: (url) => ({
      json: relationshipsResponse(
        Number(url.searchParams.get('symbol_id')),
        url.searchParams.get('direction') ?? '',
        edges,
      ),
    }),
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#filebar')).toContainText('defs.c')
  const urlBefore = page.url()
  const historyBefore = await page.evaluate(() => history.length)
  await expect(page.locator('.xref-relationships-open')).toBeVisible()
  await expect(page.locator('.xref-relationships-note')).toContainText(
    'raw stored SCIP producer evidence',
  )
  await expect(page.locator('.xref-relationships-note')).toContainText(
    'not inferred callers/callees',
  )
  await expect(page.locator('.xref-relationships-direction')).toHaveValue(
    'outgoing',
  )
  expect(requests).toHaveLength(0)
  await page.locator('#search').focus()
  await page.waitForTimeout(120)
  expect(requests).toHaveLength(0)
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)

  await page.locator('.xref-relationships-open').click()
  await expect(page.locator('.xref-relationships-panel')).toBeVisible()
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(2)
  const firstEdge = page.locator('.xref-relationships-edge').nth(0)
  await expect(firstEdge).toContainText('origin B')
  await expect(firstEdge).toContainText('raw/source B')
  await expect(firstEdge).toContainText('raw target B')
  await expect(firstEdge).toContainText('source_file: null')
  await expect(firstEdge).toContainText('is_reference: false')
  await expect(firstEdge).toContainText('is_implementation: true')
  await expect(firstEdge).toContainText('is_type_definition: false')
  await expect(firstEdge).toContainText('is_definition: false')
  const secondEdge = page.locator('.xref-relationships-edge').nth(1)
  await expect(secondEdge).toContainText('raw/source A')
  await expect(secondEdge).toContainText('raw target A')
  await expect(secondEdge).toContainText('source_file: src/defs.c')
  await expect(secondEdge).toContainText('is_type_definition: true')
  await expect(page.locator('.xref-relationships-panel')).toContainText(
    'not inferred callers/callees',
  )
  expect(requests).toHaveLength(1)
  expect([...requests[0].searchParams.keys()].sort()).toEqual([
    'direction',
    'snapshot_id',
    'symbol_id',
  ])
  expect(requests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(requests[0].searchParams.get('symbol_id')).toBe('1')
  expect(requests[0].searchParams.get('direction')).toBe('outgoing')
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)

  // Edge rows are display-only raw evidence: clicking does not navigate.
  await firstEdge.click()
  expect(page.url()).toBe(urlBefore)
  await expect(page.locator('#filebar')).toContainText('defs.c')

  // Changing direction does not request automatically; explicit submit does.
  await page.locator('.xref-relationships-direction').selectOption('incoming')
  await page.waitForTimeout(100)
  expect(requests).toHaveLength(1)
  await page.locator('.xref-relationships-open').click()
  await expect.poll(() => requests.length).toBe(2)
  expect(requests[1].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(requests[1].searchParams.get('symbol_id')).toBe('1')
  expect(requests[1].searchParams.get('direction')).toBe('incoming')
  await expect(page.locator('.xref-relationships-panel')).toContainText(
    'incoming',
  )
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(2)

  await page.locator('.xref-relationships-close').click()
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-open')).toBeFocused()
  await expect(page.locator('#xref')).toContainText('RESOLVED')
  await expect(page.locator('.xref-ref').first()).toBeVisible()
  await expect(page.locator('.xref-relationships-open')).toBeVisible()
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)
})

test('stored SCIP relationships repeated clicks switch direction and distinguish truncated from empty', async ({
  page,
}) => {
  const gate = makeTreeDescendantGate()
  let gateCalls = 0
  let responseCalls = 0
  const requests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/relationships') {
      requests.push(url)
    }
  })
  await installMocks(page, {
    relationshipsCapability: true,
    relationshipsGate: async () => {
      gateCalls += 1
      if (gateCalls === 1) {
        gate.markStarted()
        await gate.promise
      }
    },
    relationships: (url) => {
      responseCalls += 1
      const symbolId = Number(url.searchParams.get('symbol_id'))
      const direction = url.searchParams.get('direction') ?? ''
      if (direction === 'incoming') {
        return {
          json: relationshipsResponse(
            symbolId,
            direction,
            [
              relationshipEdge({ relationship_id: 21, target_symbol: 'in-1' }),
              relationshipEdge({ relationship_id: 22, target_symbol: 'in-2' }),
            ],
            { limit: 2, truncated: true },
          ),
        }
      }
      if (responseCalls === 1) {
        return {
          json: relationshipsResponse(symbolId, direction, [
            relationshipEdge({ relationship_id: 32, target_symbol: 'CURRENT SECOND' }),
          ]),
        }
      }
      if (responseCalls === 2) {
        return {
          json: relationshipsResponse(symbolId, direction, [
            relationshipEdge({ relationship_id: 31, target_symbol: 'STALE FIRST' }),
          ]),
        }
      }
      return {
        json: relationshipsResponse(symbolId, direction, []),
      }
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('.xref-relationships-open')).toBeVisible()

  // Explicit repeated click gets a fresh token; the older pending response is
  // dropped and the second response wins.
  await page.locator('.xref-relationships-open').click()
  await gate.started
  await expect(page.locator('.xref-relationships-loading')).toBeVisible()
  await page.locator('.xref-relationships-open').click()
  await expect(page.locator('.xref-relationships-entry')).toBeVisible()
  await expect(page.locator('.xref-relationships-edge')).toHaveText([
    /CURRENT SECOND/,
  ])
  gate.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.xref-relationships-edge')).toHaveText([
    /CURRENT SECOND/,
  ])
  await expect(page.locator('.xref-relationships-edge')).not.toContainText([
    'STALE FIRST',
  ])
  expect(requests).toHaveLength(2)
  expect(requests.every((url) => url.searchParams.get('direction') === 'outgoing')).toBe(true)

  // Explicit switch to incoming: truncated known-more notice, no pagination.
  await page.locator('.xref-relationships-direction').selectOption('incoming')
  await page.locator('.xref-relationships-open').click()
  await expect.poll(() => requests.length).toBe(3)
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(2)
  const truncated = page.locator('.xref-relationships-truncated')
  await expect(truncated).toBeVisible()
  await expect(truncated).toContainText('first 2')
  await expect(truncated).toContainText('no Load more')
  await expect(truncated).toContainText('does not infer a total')
  await expect(page.locator('.xref-relationships-panel button', { hasText: /load more|next|page/i })).toHaveCount(0)
  await expect(page.locator('.xref-relationships-empty')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-edge')).not.toContainText([
    'CURRENT SECOND',
  ])
  expect(requests[2].searchParams.get('direction')).toBe('incoming')
  expect(requests[2].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(requests[2].searchParams.get('symbol_id')).toBe('1')

  // Empty is a confirmed empty success, distinct from truncated/error.
  await page.locator('.xref-relationships-direction').selectOption('outgoing')
  await page.locator('.xref-relationships-open').click()
  await expect(page.locator('.xref-relationships-empty')).toBeVisible()
  await expect(page.locator('.xref-relationships-empty')).toContainText(
    'No stored SCIP relationships',
  )
  await expect(page.locator('.xref-relationships-truncated')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-error')).toHaveCount(0)
  expect(requests).toHaveLength(4)
})

test('stored SCIP relationships errors are distinct, retry same pin/symbol/direction and never fall back', async ({
  page,
}) => {
  let responseCalls = 0
  const requests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/relationships') {
      requests.push(url)
    }
  })
  await installMocks(page, {
    relationshipsCapability: true,
    relationships: (url) => {
      responseCalls += 1
      const symbolId = Number(url.searchParams.get('symbol_id'))
      const direction = url.searchParams.get('direction') ?? ''
      if (responseCalls === 1) {
        return {
          status: 404,
          json: { error: 'symbol does not exist in this snapshot', code: 'not_found' },
        }
      }
      if (responseCalls === 2) {
        return {
          status: 409,
          json: { error: 'snapshot mismatch: current snapshot is other', code: 'snapshot_mismatch' },
        }
      }
      if (responseCalls === 3) {
        return {
          status: 500,
          json: { error: 'relationship store down', code: 'internal' },
        }
      }
      if (responseCalls === 4) {
        return {
          json: relationshipsResponse(symbolId, direction, [
            relationshipEdge({ target_symbol: 'WRONG PIN RESPONSE' }),
          ], { snapshot_id: OLD_SNAPSHOT }),
        }
      }
      return {
        json: relationshipsResponse(symbolId, direction, [
          relationshipEdge({ relationship_id: 41, target_symbol: 'RECOVERED EDGE' }),
        ]),
      }
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#filebar')).toContainText('defs.c')
  const urlBefore = page.url()
  await page.locator('.xref-relationships-open').click()
  const error = page.locator('.xref-relationships-error')
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-error-code', 'not_found')
  await expect(error).toHaveAttribute('data-http-status', '404')
  await expect(error).toHaveClass(/xref-relationships-not-found/)
  await expect(error).toContainText('Unknown symbol handle')
  await expect(page.locator('.xref-relationships-empty')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(0)

  await page.locator('.xref-relationships-retry').click()
  await expect(error).toHaveClass(/xref-relationships-snapshot-mismatch/)
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toContainText('No fallback to the current snapshot was performed')
  await expect(error).toContainText(SNAPSHOT)
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(0)

  await page.locator('.xref-relationships-retry').click()
  await expect(error).toHaveAttribute('data-error-code', 'internal')
  await expect(error).toHaveAttribute('data-http-status', '500')
  await expect(error).toContainText('HTTP 500')
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(0)

  await page.locator('.xref-relationships-retry').click()
  await expect(error).toHaveClass(/xref-relationships-snapshot-mismatch/)
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toContainText('No fallback to the current snapshot was performed')
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(0)

  await page.locator('.xref-relationships-retry').click()
  await expect(page.locator('.xref-relationships-edge')).toHaveText([
    /RECOVERED EDGE/,
  ])
  await expect(page.locator('.xref-relationships-error')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-empty')).toHaveCount(0)
  expect(requests).toHaveLength(5)
  expect(
    requests.every((request) => {
      expect(request.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
      expect(request.searchParams.get('symbol_id')).toBe('1')
      expect(request.searchParams.get('direction')).toBe('outgoing')
      expect([...request.searchParams.keys()].sort()).toEqual([
        'direction',
        'snapshot_id',
        'symbol_id',
      ])
      return true
    }),
  ).toBe(true)
  expect(page.url()).toBe(urlBefore)
})

test('stored SCIP relationships waits for explicit candidate selection and never guesses on ambiguous or external targets', async ({
  page,
}) => {
  const externalTarget = (symbolId: number, name: string) => {
    const t = target(symbolId, name, location('src/systemcalls.c', 0, 5), null)
    return { ...t, location: null, definition: null, definitions: [] }
  }
  const ambiguous = {
    ...defaultXref,
    status: 'ambiguous',
    primary_symbol_id: null,
    refs_for: null,
    targets: [externalTarget(21, 'same_name'), externalTarget(22, 'same_name')],
  }
  const requests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/relationships') {
      requests.push(url)
    }
  })
  await installMocks(page, {
    relationshipsCapability: true,
    xref: ambiguous as never,
    relationships: (url) => ({
      json: relationshipsResponse(
        Number(url.searchParams.get('symbol_id')),
        url.searchParams.get('direction') ?? '',
        [relationshipEdge({ target_symbol: 'EXTERNAL EDGE', target_symbol_id: 22 })],
      ),
    }),
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#xref')).toContainText('Choose a target (2)')
  await expect(page.locator('.xref-relationships-open')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-direction')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-unavailable')).toHaveCount(0)
  await page.waitForTimeout(120)
  expect(requests).toHaveLength(0)
  const urlBefore = page.url()

  // Explicitly choosing the external second candidate exposes that exact handle.
  await page.locator('.xref-target', { hasText: 'same_name' }).nth(1).click()
  await expect(page.locator('.xref-relationships-open')).toBeVisible()
  await expect(page.locator('.xref-relationships-open')).toHaveAttribute(
    'data-symbol-id',
    '22',
  )
  expect(requests).toHaveLength(0)
  await page.locator('.xref-relationships-open').click()
  await expect(page.locator('.xref-relationships-edge')).toHaveText([
    /EXTERNAL EDGE/,
  ])
  expect(requests).toHaveLength(1)
  expect(requests[0].searchParams.get('symbol_id')).toBe('22')
  expect(requests[0].searchParams.get('direction')).toBe('outgoing')
  expect(page.url()).toBe(urlBefore)
})

test('stored SCIP relationships pending responses drop on same-file symbol switch, close, Back/Forward and ref navigation', async ({
  page,
}) => {
  const gates = [
    makeTreeDescendantGate(),
    makeTreeDescendantGate(),
    makeTreeDescendantGate(),
    makeTreeDescendantGate(),
  ]
  let gateCalls = 0
  const spans = {
    ...defaultSpans,
    spans: [
      span('panic', 0, 5, 'resolved', 11, 'declaration'),
      span('panic', 3, 4, 'resolved', 12, 'reference'),
    ],
  }
  const xref = (url: URL) => {
    const id = url.searchParams.get('line') === '0' ? 11 : 12
    const t = target(id, 'panic', location('src/systemcalls.c', 0, 5), null)
    return {
      ...defaultXref,
      primary_symbol_id: id,
      refs_for: null,
      targets: [{ ...t, location: null, definition: null, definitions: [] }],
    }
  }
  const requests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/relationships') {
      requests.push(url)
    }
  })
  await installMocks(page, {
    relationshipsCapability: true,
    spans,
    xref: xref as never,
    relationshipsGate: async () => {
      const gate = gates[gateCalls]
      gateCalls += 1
      if (gate) {
        gate.markStarted()
        await gate.promise
      }
    },
    relationships: (url) => {
      const symbolId = Number(url.searchParams.get('symbol_id'))
      return {
        json: relationshipsResponse(
          symbolId,
          url.searchParams.get('direction') ?? '',
          [relationshipEdge({ target_symbol: `EDGE ${symbolId}` })],
        ),
      }
    },
  })
  await openPanicFile(page)
  const symbols = page.locator('.xref-symbol').filter({ hasText: 'panic' })
  await symbols.nth(0).click()
  await expect(page.locator('.xref-relationships-open')).toHaveAttribute(
    'data-symbol-id',
    '11',
  )
  await page.locator('.xref-relationships-open').click()
  await gates[0].started
  await expect(page.locator('.xref-relationships-loading')).toBeVisible()
  await symbols.nth(1).click()
  await expect(page.locator('.xref-relationships-open')).toHaveAttribute(
    'data-symbol-id',
    '12',
  )
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  gates[0].release()
  await page.waitForTimeout(150)
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-open')).toBeEnabled()

  // Pending then Close: old response never revives; reopening uses fresh token.
  await page.locator('.xref-relationships-open').click()
  await gates[1].started
  await expect(page.locator('.xref-relationships-loading')).toBeVisible()
  await page.locator('.xref-relationships-close').click()
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-open')).toBeFocused()
  gates[1].release()
  await page.waitForTimeout(150)
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(0)
  await page.locator('.xref-relationships-open').click()
  await gates[2].started
  gates[2].release()
  await expect(page.locator('.xref-relationships-edge')).toHaveText([
    /EDGE 12/,
  ])
  await expect(page.locator('.xref-relationships-open')).toBeEnabled()

  // Pending then Back: old response dropped; Forward restores detail and a
  // later explicit click works.
  await page.locator('.xref-relationships-open').click()
  await gates[3].started
  await page.goBack()
  await expect(page.locator('.hit').first()).toBeVisible()
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  gates[3].release()
  await page.waitForTimeout(150)
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(0)
  await page.goForward()
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('.xref-symbol').first()).toBeVisible()
  await page.locator('.xref-symbol').filter({ hasText: 'panic' }).nth(0).click()
  await expect(page.locator('.xref-relationships-open')).toBeVisible()
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  expect(requests.length).toBe(4)
})

test('stored SCIP relationships pending responses drop when refs/xref detail is replaced', async ({
  page,
}) => {
  const gate = makeTreeDescendantGate()
  await installMocks(page, {
    relationshipsCapability: true,
    relationshipsGate: async () => {
      gate.markStarted()
      await gate.promise
    },
    relationships: (url) => ({
      json: relationshipsResponse(
        Number(url.searchParams.get('symbol_id')),
        url.searchParams.get('direction') ?? '',
        [relationshipEdge({ target_symbol: 'STALE AFTER REFS' })],
      ),
    }),
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#filebar')).toContainText('defs.c')
  await expect(page.locator('.xref-relationships-open')).toBeVisible()
  await page.locator('.xref-relationships-open').click()
  await gate.started
  await expect(page.locator('.xref-relationships-loading')).toBeVisible()
  // Replacing the xref/refs detail by clicking a reference navigates away and
  // must invalidate the relationship panel/token.
  await page.locator('.xref-ref').first().click()
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(0)
  gate.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('STALE AFTER REFS')
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
})

function refPreviewResponse(
  snapshot_id: string,
  path: string,
  start_line: number,
  lines: string[],
  overrides: Record<string, unknown> = {},
) {
  return {
    snapshot_id,
    path,
    lang: 'c',
    encoding: 'utf-8-lossy',
    start_line,
    end_line: start_line + lines.length,
    total_lines: start_line + lines.length,
    lines,
    ...overrides,
  }
}

function refPreviewRow(overrides: Record<string, unknown>) {
  return { ...defaultRefs.references[0], ...overrides }
}

function previewFileRequests(page: Page): URL[] {
  const requests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/file') {
      requests.push(url)
    }
  })
  return requests
}

test('reference preview is explicit, exact pinned 5-line window, raw text, line numbers and reference-start marker', async ({
  page,
}) => {
  const previewCalls: URL[] = []
  const weirdPath = 'src/中文 空格+%字面 file.c'
  const previewLines = [
    '  leading spaces',
    '\tTAB 空格 😀',
    '    panic("x");',
    '<img src=x> & raw text',
    'last line of window',
  ]
  await installMocks(page, {
    refs: {
      snapshot_id: SNAPSHOT,
      references: [
        refPreviewRow({
          path: weirdPath,
          start_line: 3,
          start_character: 4,
          end_line: 3,
          end_character: 8,
          start_byte: 20,
          end_byte: 24,
        }),
      ],
      next_offset: null,
      complete: true,
    },
    fileWindow: (url) => {
      if (
        url.searchParams.get('path') === weirdPath &&
        url.searchParams.get('start_line') === '1' &&
        url.searchParams.get('end_line') === '6'
      ) {
        previewCalls.push(url)
        return {
          json: refPreviewResponse(
            SNAPSHOT,
            weirdPath,
            1,
            previewLines,
            { total_lines: 12 },
          ),
        }
      }
      return null
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#filebar')).toContainText('defs.c')
  await expect(page.locator('.xref-ref-row')).toHaveCount(1)
  const preview = page.locator('.xref-ref-preview-open')
  await expect(preview).toBeVisible()
  await expect(preview).toHaveJSProperty('tagName', 'BUTTON')
  expect(
    await preview.evaluate((el) => el.closest('button') === el),
  ).toBe(true)
  await expect(
    page.locator('.xref-ref-row .xref-ref-preview-open'),
  ).toHaveAttribute('data-ref-path', weirdPath)
  await expect(preview).toHaveAttribute('data-ref-line', '3')
  await expect(preview).toHaveAttribute('data-ref-character', '4')
  const occurrenceKey = await preview.getAttribute('data-occurrence-key')
  expect(occurrenceKey).toBe(weirdPath + '\n20\n24')
  await page.waitForTimeout(120)
  expect(previewCalls).toHaveLength(0)
  const urlBefore = page.url()
  const historyBefore = await page.evaluate(() => history.length)

  await preview.focus()
  await page.keyboard.press('Enter')
  const panel = page.locator('.xref-ref-preview-panel')
  await expect(panel).toBeVisible()
  await expect(panel).toHaveAttribute('data-snapshot-id', SNAPSHOT)
  await expect(panel).toHaveAttribute('data-path', weirdPath)
  await expect(panel).toHaveAttribute('data-reference-line', '3')
  await expect(panel).toHaveAttribute('data-reference-character', '4')
  await expect(panel).toHaveAttribute(
    'data-occurrence-key',
    occurrenceKey ?? '',
  )
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(5)
  expect(previewCalls).toHaveLength(1)
  expect([...previewCalls[0].searchParams.keys()].sort()).toEqual([
    'end_line',
    'path',
    'snapshot_id',
    'start_line',
  ])
  expect(previewCalls[0].searchParams.get('path')).toBe(weirdPath)
  expect(previewCalls[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(previewCalls[0].searchParams.get('start_line')).toBe('1')
  expect(previewCalls[0].searchParams.get('end_line')).toBe('6')
  const rawPreviewUrl = previewCalls[0].toString()
  expect(rawPreviewUrl).toContain(
    `path=${encodeURIComponent(weirdPath)}`,
  )
  expect(rawPreviewUrl).toContain(`path=src%2F%E4%B8%AD%E6%96%87%20%E7%A9%BA%E6%A0%BC%2B%25%E5%AD%97%E9%9D%A2%20file.c`)
  expect(rawPreviewUrl).not.toContain(
    `path=${encodeURIComponent(encodeURIComponent(weirdPath))}`,
  )
  await expect(page.locator('.xref-ref-preview-meta')).toContainText(SNAPSHOT)
  await expect(page.locator('.xref-ref-preview-meta')).toContainText(weirdPath)
  await expect(page.locator('.xref-ref-preview-meta')).toContainText(
    'displayed lines 2–6',
  )
  await expect(page.locator('.xref-ref-preview-truncated')).toHaveCount(0)
  await expect(page.locator('.xref-ref-preview-omitted')).toHaveCount(0)
  await expect(page.locator('.xref-ref-preview-line-partial')).toHaveCount(0)
  for (let i = 0; i < previewLines.length; i += 1) {
    const line = page.locator('.xref-ref-preview-line').nth(i)
    await expect(line.locator('.xref-ref-preview-line-no')).toHaveText(
      String(i + 2),
    )
    await expect(line.locator('.xref-ref-preview-line-text')).toHaveText(
      previewLines[i],
    )
  }
  const refLine = page.locator('.xref-ref-preview-start')
  await expect(refLine).toHaveCount(1)
  await expect(refLine).toHaveAttribute('data-line-number', '4')
  await expect(refLine).toContainText('reference start')
  await expect(page.locator('.xref-ref-preview-panel img')).toHaveCount(0)
  await expect(page.locator('.xref-ref-preview-panel')).toContainText(
    '<img src=x> & raw text',
  )
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)
  await expect(page.locator('#filebar')).toContainText('defs.c')

  await page.locator('.xref-ref-preview-close').click()
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await expect(preview).toBeFocused()
  await expect(page.locator('.xref-ref-row')).toHaveCount(1)

  // Reopening and closing while focus has moved elsewhere must not steal the
  // moved focus back to the Preview entry.
  await preview.focus()
  await page.keyboard.press('Enter')
  await expect(panel).toBeVisible()
  await page.locator('#search').focus()
  await page
    .locator('.xref-ref-preview-close')
    .evaluate((el: HTMLButtonElement) => el.click())
  await expect(panel).toHaveCount(0)
  await expect(page.locator('#search')).toBeFocused()
  await expect(preview).not.toBeFocused()
})

test('reference preview handles first-line window, CRLF whitespace and safe 8KiB UTF-8 truncation', async ({
  page,
}) => {
  const calls: URL[] = []
  const refs = {
    snapshot_id: SNAPSHOT,
    references: [
      refPreviewRow({
        path: 'src/first.c',
        start_line: 0,
        start_character: 1,
        end_line: 0,
        end_character: 5,
      }),
      refPreviewRow({
        path: 'src/crlf.c',
        start_line: 2,
        start_character: 4,
        end_line: 2,
        end_character: 8,
      }),
      refPreviewRow({
        path: 'src/long.c',
        start_line: 3,
        start_character: 0,
        end_line: 3,
        end_character: 4,
      }),
    ],
    next_offset: null,
    complete: true,
  }
  await installMocks(page, {
    refs,
    fileWindow: (url) => {
      const path = url.searchParams.get('path') ?? ''
      const start = Number(url.searchParams.get('start_line'))
      const end = Number(url.searchParams.get('end_line'))
      if (!['src/first.c', 'src/crlf.c', 'src/long.c'].includes(path)) {
        return null
      }
      calls.push(url)
      if (path === 'src/first.c') {
        return {
          json: refPreviewResponse(SNAPSHOT, path, start, [
            'first row',
            'second row',
            'third row',
          ]),
        }
      }
      if (path === 'src/crlf.c') {
        return {
          json: refPreviewResponse(SNAPSHOT, path, start, [
            'line0\r',
            'line1\r',
            '  line2\r',
            'line3\r',
            'line4\r',
          ]),
        }
      }
      if (path === 'src/long.c') {
        const longLine = `  ${'😀'.repeat(2200)}`
        return {
          json: refPreviewResponse(SNAPSHOT, path, start, [
            'short line 1',
            'short line 2',
            longLine,
            'line after cutoff 4',
            'line after cutoff 5',
          ]),
        }
      }
      return null
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('.xref-ref-row')).toHaveCount(3)

  await page.locator('.xref-ref-preview-open').nth(0).click()
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(3)
  expect(calls).toHaveLength(1)
  expect(calls[0].searchParams.get('start_line')).toBe('0')
  expect(calls[0].searchParams.get('end_line')).toBe('3')
  const firstLines = page.locator('.xref-ref-preview-line')
  await expect(firstLines.nth(0)).toHaveClass(/xref-ref-preview-start/)
  await expect(firstLines.nth(0).locator('.xref-ref-preview-line-no')).toHaveText('1')
  await expect(firstLines.nth(2).locator('.xref-ref-preview-line-no')).toHaveText('3')
  await expect(page.locator('.xref-ref-preview-truncated')).toHaveCount(0)

  // CRLF window starts at 0 and preserves raw \r/space characters as text.
  await page.locator('.xref-ref-preview-open').nth(1).click()
  await expect.poll(() => calls.length).toBe(2)
  expect(calls[1].searchParams.get('path')).toBe('src/crlf.c')
  expect(calls[1].searchParams.get('start_line')).toBe('0')
  expect(calls[1].searchParams.get('end_line')).toBe('5')
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(1)
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(5)
  await expect(page.locator('.xref-ref-preview-line').nth(2)).toHaveClass(
    /xref-ref-preview-start/,
  )
  const crlfText = await page
    .locator('.xref-ref-preview-line-text')
    .nth(2)
    .textContent()
  expect(crlfText).toBe('  line2\r')

  // 8 KiB UTF-8 display cap reserves the reference start line first even when
  // the reference line itself is overlong; context is explicitly omitted and
  // the rendered source text truncates safely on codepoint boundaries.
  await page.locator('.xref-ref-preview-open').nth(2).click()
  await expect.poll(() => calls.length).toBe(3)
  expect(calls[2].searchParams.get('path')).toBe('src/long.c')
  expect(calls[2].searchParams.get('start_line')).toBe('1')
  expect(calls[2].searchParams.get('end_line')).toBe('6')
  await expect(page.locator('.xref-ref-preview-truncated')).toBeVisible()
  await expect(page.locator('.xref-ref-preview-truncated')).toContainText(
    '8192',
  )
  await expect(page.locator('.xref-ref-preview-truncated')).toContainText(
    'not full text',
  )
  await expect(page.locator('.xref-ref-preview-omitted')).toBeVisible()
  await expect(page.locator('.xref-ref-preview-omitted')).toContainText(
    '2, 3, 5, 6',
  )
  const longLine = `  ${'😀'.repeat(2200)}`
  const allText = await page
    .locator('.xref-ref-preview-line-text')
    .allTextContents()
  expect(allText).toHaveLength(1)
  expect(longLine.startsWith(allText[0])).toBe(true)
  expect(allText[0].length).toBeLessThan(longLine.length)
  const joined = allText.join('\n')
  expect(new TextEncoder().encode(joined).length).toBeLessThanOrEqual(
    8 * 1024,
  )
  expect(joined).not.toContain('\uFFFD')
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(1)
  const longRow = page.locator('.xref-ref-preview-line').nth(0)
  await expect(longRow).toHaveClass(/xref-ref-preview-start/)
  await expect(longRow).toHaveClass(/xref-ref-preview-line-partial/)
  await expect(longRow).toHaveAttribute('data-line-number', '4')
  await expect(longRow.locator('.xref-ref-preview-line-no')).toHaveText('4')
  await expect(longRow.locator('.xref-ref-preview-line-partial-marker')).toContainText(
    'line truncated',
  )
  await expect(page.locator('.xref-ref-preview-meta')).toContainText(
    'displayed lines 4',
  )
  await expect(page.locator('.xref-ref-preview-panel')).not.toContainText(
    'short line 1',
  )
  await expect(page.locator('.xref-ref-preview-panel')).not.toContainText(
    'line after cutoff 4',
  )
})

test('reference preview reserves the reference line before long context lines before or after it', async ({
  page,
}) => {
  const calls: URL[] = []
  const hugeBefore = '😀'.repeat(2200)
  const hugeAfter = 'B'.repeat(9000)
  const refs = {
    snapshot_id: SNAPSHOT,
    references: [
      refPreviewRow({
        path: 'src/before.c',
        start_line: 2,
        start_character: 0,
        end_line: 2,
        end_character: 4,
      }),
      refPreviewRow({
        path: 'src/after.c',
        start_line: 0,
        start_character: 0,
        end_line: 0,
        end_character: 3,
      }),
    ],
    next_offset: null,
    complete: true,
  }
  await installMocks(page, {
    refs,
    fileWindow: (url) => {
      const path = url.searchParams.get('path') ?? ''
      const start = Number(url.searchParams.get('start_line'))
      const end = Number(url.searchParams.get('end_line'))
      if (path === 'src/before.c' && start === 0 && end === 5) {
        calls.push(url)
        return {
          json: refPreviewResponse(SNAPSHOT, path, 0, [
            hugeBefore,
            'line 2 before',
            'line 3 reference',
            'line 4 after',
            'line 5 omitted',
          ]),
        }
      }
      if (path === 'src/after.c' && start === 0 && end === 3) {
        calls.push(url)
        return {
          json: refPreviewResponse(SNAPSHOT, path, 0, [
            'line 1 reference',
            hugeAfter,
            'line 3 omitted',
          ]),
        }
      }
      return null
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('.xref-ref-row')).toHaveCount(2)

  // A >8 KiB line before the reference must not consume the reference row's
  // display budget: the reference marker/real line number remain present,
  // nearest context is kept where it fits, the huge line is explicitly
  // partial, and omitted context is marked.
  await page.locator('.xref-ref-preview-open').nth(0).click()
  await expect.poll(() => calls.length).toBe(1)
  expect(calls[0].searchParams.get('path')).toBe('src/before.c')
  expect(calls[0].searchParams.get('start_line')).toBe('0')
  expect(calls[0].searchParams.get('end_line')).toBe('5')
  const beforePanel = page.locator('.xref-ref-preview-panel')
  await expect(beforePanel.locator('.xref-ref-preview-line')).toHaveCount(4)
  const beforeNumbers = await beforePanel
    .locator('.xref-ref-preview-line-no')
    .allTextContents()
  expect(beforeNumbers).toEqual(['1', '2', '3', '4'])
  const beforeTexts = await beforePanel
    .locator('.xref-ref-preview-line-text')
    .allTextContents()
  expect(beforeTexts).toHaveLength(4)
  expect(hugeBefore.startsWith(beforeTexts[0])).toBe(true)
  expect(beforeTexts[0].length).toBeLessThan(hugeBefore.length)
  expect(beforeTexts[0]).not.toContain('\uFFFD')
  expect(beforeTexts[1]).toBe('line 2 before')
  expect(beforeTexts[2]).toBe('line 3 reference')
  expect(beforeTexts[3]).toBe('line 4 after')
  expect(new TextEncoder().encode(beforeTexts.join('\n')).length).toBeLessThanOrEqual(
    8 * 1024,
  )
  const beforeRows = beforePanel.locator('.xref-ref-preview-line')
  await expect(beforeRows.nth(0)).toHaveClass(/xref-ref-preview-line-partial/)
  await expect(
    beforeRows.nth(0).locator('.xref-ref-preview-line-partial-marker'),
  ).toContainText('line truncated')
  const beforeRefRow = beforePanel.locator('.xref-ref-preview-start')
  await expect(beforeRefRow).toHaveCount(1)
  await expect(beforeRefRow).toHaveAttribute('data-line-number', '3')
  await expect(beforeRefRow).toContainText('line 3 reference')
  await expect(beforeRefRow).toContainText('reference start')
  await expect(beforePanel.locator('.xref-ref-preview-truncated')).toContainText(
    '8192',
  )
  await expect(beforePanel.locator('.xref-ref-preview-omitted')).toContainText(
    '5',
  )
  await expect(beforePanel).not.toContainText('line 5 omitted')
  await expect(beforePanel.locator('.xref-ref-preview-meta')).toContainText(
    'displayed lines 1–4',
  )

  // A >8 KiB line after the reference keeps the reference row and shows the
  // following line only as an explicit partial display; later lines are
  // explicitly omitted.
  await page.locator('.xref-ref-preview-open').nth(1).click()
  await expect.poll(() => calls.length).toBe(2)
  expect(calls[1].searchParams.get('path')).toBe('src/after.c')
  expect(calls[1].searchParams.get('start_line')).toBe('0')
  expect(calls[1].searchParams.get('end_line')).toBe('3')
  const afterPanel = page.locator('.xref-ref-preview-panel')
  await expect(afterPanel.locator('.xref-ref-preview-line')).toHaveCount(2)
  const afterNumbers = await afterPanel
    .locator('.xref-ref-preview-line-no')
    .allTextContents()
  expect(afterNumbers).toEqual(['1', '2'])
  const afterTexts = await afterPanel
    .locator('.xref-ref-preview-line-text')
    .allTextContents()
  expect(afterTexts[0]).toBe('line 1 reference')
  expect(hugeAfter.startsWith(afterTexts[1])).toBe(true)
  expect(afterTexts[1].length).toBeLessThan(hugeAfter.length)
  expect(new TextEncoder().encode(afterTexts.join('\n')).length).toBeLessThanOrEqual(
    8 * 1024,
  )
  const afterRows = afterPanel.locator('.xref-ref-preview-line')
  await expect(afterRows.nth(0)).toHaveClass(/xref-ref-preview-start/)
  await expect(afterRows.nth(1)).toHaveClass(/xref-ref-preview-line-partial/)
  await expect(
    afterRows.nth(1).locator('.xref-ref-preview-line-partial-marker'),
  ).toContainText('line truncated')
  await expect(afterPanel.locator('.xref-ref-preview-truncated')).toBeVisible()
  await expect(afterPanel.locator('.xref-ref-preview-omitted')).toContainText(
    '3',
  )
  await expect(afterPanel).not.toContainText('line 3 omitted')
  await expect(afterPanel.locator('.xref-ref-preview-meta')).toContainText(
    'displayed lines 1–2',
  )
})

test('reference preview errors are distinct and retry the same pinned row', async ({
  page,
}) => {
  const calls: URL[] = []
  const counts = new Map<string, number>()
  const refs = {
    snapshot_id: SNAPSHOT,
    references: [
      refPreviewRow({ path: 'src/wrongpin.c', start_line: 3, start_character: 1 }),
      refPreviewRow({ path: 'src/notfound.c', start_line: 3, start_character: 2 }),
      refPreviewRow({ path: 'src/server.c', start_line: 3, start_character: 3 }),
      refPreviewRow({ path: 'src/outofrange.c', start_line: 3, start_character: 4 }),
      refPreviewRow({ path: 'src/badrequest.c', start_line: 3, start_character: 5 }),
    ],
    next_offset: null,
    complete: true,
  }
  await installMocks(page, {
    refs,
    fileWindow: (url) => {
      const path = url.searchParams.get('path') ?? ''
      const start = Number(url.searchParams.get('start_line'))
      if (!path.startsWith('src/') || !path.endsWith('.c') || start === undefined) {
        return null
      }
      if (
        ![
          'src/wrongpin.c',
          'src/notfound.c',
          'src/server.c',
          'src/outofrange.c',
          'src/badrequest.c',
        ].includes(path)
      ) {
        return null
      }
      calls.push(url)
      const count = (counts.get(path) ?? 0) + 1
      counts.set(path, count)
      if (path === 'src/wrongpin.c') {
        if (count === 1) {
          return {
            json: {
              ...refPreviewResponse(SNAPSHOT, path, start, ['WRONG GEN CONTENT']),
              snapshot_id: OLD_SNAPSHOT,
            },
          }
        }
        return {
          json: refPreviewResponse(SNAPSHOT, path, start, [
            'wrong line 2',
            'wrong line 3',
            'wrongpin recovered line',
            'wrong line 5',
            'wrong line 6',
          ]),
        }
      }
      if (path === 'src/notfound.c') {
        return {
          status: 404,
          json: { error: 'file not found: src/notfound.c', code: 'not_found' },
        }
      }
      if (path === 'src/server.c') {
        if (count === 1) {
          return {
            status: 500,
            json: { error: 'preview backend down', code: 'internal' },
          }
        }
        return {
          json: refPreviewResponse(SNAPSHOT, path, start, [
            'server line 2',
            'server line 3',
            'server recovered line',
            'server line 5',
            'server line 6',
          ]),
        }
      }
      if (path === 'src/badrequest.c') {
        return {
          status: 400,
          json: { error: 'invalid line range: start=10, total=2', code: 'bad_request' },
        }
      }
      if (path === 'src/outofrange.c') {
        return {
          json: refPreviewResponse(
            SNAPSHOT,
            path,
            start,
            ['only line 2', 'only line 3'],
            { total_lines: 3 },
          ),
        }
      }
      return null
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('.xref-ref-row')).toHaveCount(5)
  const previews = page.locator('.xref-ref-preview-open')
  const urlBefore = page.url()
  const historyBefore = await page.evaluate(() => history.length)

  // 200 response with another generation pin is explicit snapshot mismatch.
  await previews.nth(0).click()
  const error = page.locator('.xref-ref-preview-error')
  await expect(error).toBeVisible()
  await expect(error).toHaveClass(/xref-ref-preview-snapshot-mismatch/)
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toContainText('No fallback to the current snapshot was performed')
  await expect(error).toContainText(SNAPSHOT)
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(0)
  await expect(page.locator('.xref-ref-preview-empty')).toHaveCount(0)
  await page.locator('.xref-ref-preview-retry').click()
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(5)
  await expect(page.locator('.xref-ref-preview-panel')).toContainText(
    'wrongpin recovered line',
  )
  await expect(error).toHaveCount(0)
  expect(calls).toHaveLength(2)
  expect(calls[0].toString()).toBe(calls[1].toString())

  // 404 is explicit unknown/unavailable file, not empty success.
  await previews.nth(1).click()
  await expect(error).toHaveClass(/xref-ref-preview-not-found/)
  await expect(error).toHaveAttribute('data-error-code', 'not_found')
  await expect(error).toHaveAttribute('data-http-status', '404')
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(0)
  await expect(page.locator('.xref-ref-preview-retry')).toBeVisible()

  // 500 transient error recoverable with same pin/row.
  await previews.nth(2).click()
  await expect(error).toHaveAttribute('data-error-code', 'internal')
  await expect(error).toHaveAttribute('data-http-status', '500')
  await expect(error).toContainText('HTTP 500')
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(0)
  await page.locator('.xref-ref-preview-retry').click()
  await expect(page.locator('.xref-ref-preview-panel')).toContainText(
    'server recovered line',
  )
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(5)
  expect(calls.filter((url) => url.searchParams.get('path') === 'src/server.c')).toHaveLength(2)

  // 400 unavailable/out-of-range response is explicit bad_request error.
  await previews.nth(4).click()
  await expect(error).toHaveClass(/xref-ref-preview-unavailable/)
  await expect(error).toHaveAttribute('data-error-code', 'bad_request')
  await expect(error).toHaveAttribute('data-http-status', '400')
  await expect(error).toContainText('invalid line range')
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(0)
  await expect(page.locator('.xref-ref-preview-retry')).toBeVisible()

  // 200 window whose lines do not include the reference start line is an
  // explicit out-of-range display error, never an empty preview.
  await previews.nth(3).click()
  await expect(error).toHaveClass(/xref-ref-preview-out-of-range/)
  await expect(error).toHaveAttribute('data-error-code', 'out_of_range')
  await expect(error).toContainText('Reference start line')
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(0)
  await expect(page.locator('.xref-ref-preview-empty')).toHaveCount(0)
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)
})

test('reference preview pending ownership drops across rows, close, refs load more, relationships and Back/Forward', async ({
  page,
}) => {
  const gates = new Map<string, ReturnType<typeof makeTreeDescendantGate>>()
  const previewCalls: URL[] = []
  const rowsPageOne = [
    refPreviewRow({ path: 'src/a.c', start_line: 3, start_character: 1 }),
    refPreviewRow({ path: 'src/b.c', start_line: 3, start_character: 2 }),
  ]
  const refs = (url: URL) => {
    const offset = Number(url.searchParams.get('offset') ?? '0')
    if (offset === 0) {
      return {
        snapshot_id: SNAPSHOT,
        references: rowsPageOne,
        next_offset: 2,
        complete: false,
      }
    }
    return {
      snapshot_id: SNAPSHOT,
      references: [
        refPreviewRow({ path: 'src/c.c', start_line: 0, start_character: 3 }),
      ],
      next_offset: null,
      complete: true,
    }
  }
  await installMocks(page, {
    refs,
    relationshipsCapability: true,
    fileWindowGate: async (url) => {
      const path = url.searchParams.get('path') ?? ''
      const gate = gates.get(path)
      if (gate) {
        gates.delete(path)
        gate.markStarted()
        await gate.promise
      }
    },
    fileWindow: (url) => {
      const path = url.searchParams.get('path') ?? ''
      if (!['src/a.c', 'src/b.c', 'src/c.c'].includes(path)) return null
      previewCalls.push(url)
      const start = Number(url.searchParams.get('start_line'))
      return {
        json: refPreviewResponse(SNAPSHOT, path, start, [
          `${path} preview line ${start + 1}`,
          `${path} preview line ${start + 2}`,
          `${path} preview line ${start + 3}`,
          `${path} preview line ${start + 4}`,
          `${path} preview line ${start + 5}`,
        ]),
      }
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#filebar')).toContainText('defs.c')
  await expect(page.locator('.xref-ref-row')).toHaveCount(2)
  const previews = page.locator('.xref-ref-preview-open')

  // Pending row A -> row B wins; late A response is dropped.
  const gateA = makeTreeDescendantGate()
  gates.set('src/a.c', gateA)
  await previews.nth(0).click()
  await gateA.started
  await expect(page.locator('.xref-ref-preview-loading')).toBeVisible()
  await previews.nth(1).click()
  await expect(page.locator('.xref-ref-preview-panel')).toContainText('src/b.c')
  gateA.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(1)
  await expect(page.locator('.xref-ref-preview-panel')).toContainText('src/b.c')
  await expect(page.locator('.xref-ref-preview-panel')).not.toContainText('src/a.c')

  // Pending row A -> Close drops old response and refocuses entry.
  const gateA2 = makeTreeDescendantGate()
  gates.set('src/a.c', gateA2)
  await previews.nth(0).click()
  await gateA2.started
  await page.locator('.xref-ref-preview-close').click()
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await expect(previews.nth(0)).toBeFocused()
  gateA2.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('src/a.c preview line')

  // Pending row A -> Load more refs invalidates preview and preserves list order.
  const gateA3 = makeTreeDescendantGate()
  gates.set('src/a.c', gateA3)
  await previews.nth(0).click()
  await gateA3.started
  await expect(page.locator('.xref-ref-preview-loading')).toBeVisible()
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-ref-row')).toHaveCount(3)
  await expect(page.locator('.xref-refs-more')).toHaveCount(0)
  const orderedLoc = await page
    .locator('.xref-ref-row .xref-ref .xref-ref-loc')
    .allTextContents()
  expect(orderedLoc.map((text) => text.split(':')[0])).toEqual([
    'src/a.c',
    'src/b.c',
    'src/c.c',
  ])
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  gateA3.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('src/a.c preview line')

  // Pending preview -> opening relationships panel invalidates preview; old
  // response does not revive; closing relationships leaves preview usable.
  const gateC = makeTreeDescendantGate()
  gates.set('src/c.c', gateC)
  await previews.nth(2).click()
  await gateC.started
  await page.locator('.xref-relationships-open').click()
  await expect(page.locator('.xref-relationships-panel')).toBeVisible()
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  gateC.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-panel')).toBeVisible()
  await page.locator('.xref-relationships-close').click()
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  await previews.nth(2).click()
  await expect(page.locator('.xref-ref-preview-panel')).toContainText('src/c.c')

  // Pending preview -> Back drops old response; Forward restores file view and
  // a fresh explicit preview still works.
  const gateA4 = makeTreeDescendantGate()
  gates.set('src/a.c', gateA4)
  await previews.nth(0).click()
  await gateA4.started
  await page.goBack()
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  gateA4.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await page.goForward()
  await expect(page.locator('#filebar')).toContainText('defs.c')
  await page.goto(
    `./?path=src/systemcalls.c&line=1&snapshot_id=${SNAPSHOT}`,
  )
  await expect(page.locator('.xref-symbol').first()).toBeVisible()
  await clickSymbol(page, 'panic')
  await expect(page.locator('.xref-ref-row').first()).toBeVisible()
  await page.locator('.xref-ref-preview-open').first().click()
  await expect(page.locator('.xref-ref-preview-panel')).toContainText('src/a.c')
  expect(previewCalls.length).toBeGreaterThan(0)
})

test('reference preview pending responses drop when file history and file blame panels replace the right side', async ({
  page,
}) => {
  const gates = new Map<string, ReturnType<typeof makeTreeDescendantGate>>()
  await installMocks(page, {
    fileHistoryCapability: true,
    fileBlameCapability: true,
    refs: {
      snapshot_id: SNAPSHOT,
      references: [
        refPreviewRow({ path: 'src/a.c', start_line: 3, start_character: 1 }),
        refPreviewRow({ path: 'src/b.c', start_line: 3, start_character: 2 }),
      ],
      next_offset: null,
      complete: true,
    },
    fileWindowGate: async (url) => {
      const path = url.searchParams.get('path') ?? ''
      const gate = gates.get(path)
      if (gate) {
        gates.delete(path)
        gate.markStarted()
        await gate.promise
      }
    },
    fileWindow: (url) => {
      const path = url.searchParams.get('path') ?? ''
      if (!['src/a.c', 'src/b.c'].includes(path)) return null
      const start = Number(url.searchParams.get('start_line'))
      return {
        json: refPreviewResponse(SNAPSHOT, path, start, [
          `${path} preview line ${start + 1}`,
          `${path} preview line ${start + 2}`,
          `${path} preview line ${start + 3}`,
        ]),
      }
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#filebar')).toContainText('defs.c')
  await expect(page.locator('.xref-ref-row')).toHaveCount(2)
  const previews = page.locator('.xref-ref-preview-open')

  // Pending preview -> File history replaces the right side, old response is
  // dropped, closing leaves the original Preview button usable.
  const gateA = makeTreeDescendantGate()
  gates.set('src/a.c', gateA)
  await previews.nth(0).click()
  await gateA.started
  await expect(page.locator('.xref-ref-preview-loading')).toBeVisible()
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-panel')).toBeVisible()
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  gateA.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('src/a.c preview line')
  await expect(page.locator('.file-history-panel')).toBeVisible()
  await page.locator('.file-history-close').click()
  await expect(page.locator('.file-history-panel')).toHaveCount(0)
  await page.goto(`./?path=src/systemcalls.c&line=4&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('.xref-symbol').first()).toBeVisible()
  await clickSymbol(page, 'panic')
  await expect(page.locator('.xref-ref-row')).toHaveCount(2)
  await page.locator('.xref-ref-preview-open').nth(0).click()
  await expect(page.locator('.xref-ref-preview-panel')).toContainText('src/a.c')
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(3)

  // Pending preview -> File blame likewise drops the stale response and does
  // not revive the old panel after the newer panel closes.
  const gateB = makeTreeDescendantGate()
  gates.set('src/b.c', gateB)
  await page.locator('.xref-ref-preview-open').nth(1).click()
  await gateB.started
  await expect(page.locator('.xref-ref-preview-loading')).toBeVisible()
  await page.locator('.file-blame-open').click()
  await expect(page.locator('.file-blame-panel')).toBeVisible()
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  gateB.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('src/b.c preview line')
  await page.locator('.file-blame-close').click()
  await expect(page.locator('.file-blame-panel')).toHaveCount(0)
  await page.goto(`./?path=src/systemcalls.c&line=4&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('.xref-symbol').first()).toBeVisible()
  await clickSymbol(page, 'panic')
  await expect(page.locator('.xref-ref-row')).toHaveCount(2)
  await page.locator('.xref-ref-preview-open').nth(1).click()
  await expect(page.locator('.xref-ref-preview-panel')).toContainText('src/b.c')
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(3)
})

test('reference preview pending responses drop on symbol switch and ref navigation without dead buttons', async ({
  page,
}) => {
  const gate = makeTreeDescendantGate()
  const gate2 = makeTreeDescendantGate()
  let activeGate = gate
  let holdFirstPreview = true
  let previewCallCount = 0
  const spans = {
    ...defaultSpans,
    spans: [
      span('panic', 0, 5, 'resolved', 11, 'declaration'),
      span('panic', 3, 4, 'resolved', 12, 'reference'),
    ],
  }
  const xref = (url: URL) => {
    const id = url.searchParams.get('line') === '0' ? 11 : 12
    const t = target(id, 'panic', location('src/systemcalls.c', 0, 5), null)
    return {
      ...defaultXref,
      primary_symbol_id: id,
      refs_for: id,
      targets: [{ ...t, location: null, definition: null, definitions: [] }],
    }
  }
  await installMocks(page, {
    spans,
    xref: xref as never,
    refs: {
      snapshot_id: SNAPSHOT,
      references: [
        refPreviewRow({
          path: 'src/defs.c',
          start_line: 0,
          start_character: 0,
          end_line: 0,
          end_character: 5,
        }),
      ],
      next_offset: null,
      complete: true,
    },
    fileWindowGate: async (url) => {
      if (
        holdFirstPreview &&
        url.searchParams.get('path') === 'src/defs.c' &&
        url.searchParams.get('start_line') === '0'
      ) {
        holdFirstPreview = false
        activeGate.markStarted()
        await activeGate.promise
      }
    },
    fileWindow: (url) => {
      if (
        url.searchParams.get('path') === 'src/defs.c' &&
        url.searchParams.get('start_line') === '0'
      ) {
        previewCallCount += 1
        const marker =
          previewCallCount === 1
            ? 'STALE SYMBOL PREVIEW'
            : 'FRESH SYMBOL PREVIEW'
        return {
          json: refPreviewResponse(SNAPSHOT, 'src/defs.c', 0, [
            marker,
            'line 2',
            'line 3',
          ]),
        }
      }
      return null
    },
  })
  await openPanicFile(page)
  const symbols = page.locator('.xref-symbol').filter({ hasText: 'panic' })
  await symbols.nth(0).click()
  await expect(page.locator('.xref-ref-row').first()).toBeVisible()
  await page.locator('.xref-ref-preview-open').first().click()
  await gate.started
  await expect(page.locator('.xref-ref-preview-loading')).toBeVisible()
  await symbols.nth(1).click()
  await expect(page.locator('.xref-ref-row').first()).toBeVisible()
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  gate.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('STALE SYMBOL PREVIEW')
  await page.locator('.xref-ref-preview-open').first().click()
  await expect(page.locator('.xref-ref-preview-panel')).toContainText(
    'FRESH SYMBOL PREVIEW',
  )
  await expect(page.locator('.xref-ref-preview-panel')).not.toContainText(
    'STALE SYMBOL PREVIEW',
  )

  // Pending preview -> click the original ref navigation button: navigation
  // still works and stale preview cannot revive on the new file view.
  holdFirstPreview = true
  activeGate = gate2
  await page.locator('.xref-ref-preview-open').first().click()
  await gate2.started
  await page.locator('.xref-ref').first().click()
  await expect(page.locator('#filebar')).toContainText('defs.c')
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  gate2.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('STALE SYMBOL PREVIEW')
})

test('stored SCIP relationships pending responses drop when the location head rerenders xref/refs', async ({
  page,
}) => {
  const gate = makeTreeDescendantGate()
  await installMocks(page, {
    relationshipsCapability: true,
    relationshipsGate: async () => {
      gate.markStarted()
      await gate.promise
    },
    relationships: (url) => ({
      json: relationshipsResponse(
        Number(url.searchParams.get('symbol_id')),
        url.searchParams.get('direction') ?? '',
        [relationshipEdge({ target_symbol: 'STALE AFTER LOCATION' })],
      ),
    }),
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#filebar')).toContainText('defs.c')
  await expect(page.locator('.xref-relationships-open')).toBeVisible()
  await page.locator('.xref-relationships-open').click()
  await gate.started
  await expect(page.locator('.xref-relationships-loading')).toBeVisible()
  await page.locator('#xref .xref-loc').first().click()
  await expect(page.locator('#xref')).toContainText('RESOLVED')
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(0)
  await expect(page.locator('.xref-ref').first()).toBeVisible()
  await expect(page.locator('.xref-relationships-open')).toBeVisible()
  gate.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('STALE AFTER LOCATION')
})

test('definition preview is explicit, exact pinned 5-line window, role/range identity, raw text and target-start marker', async ({
  page,
}) => {
  const previewCalls: URL[] = []
  const definition = {
    ...location('src/systemcalls.c', 3, 4),
    role: 'definition',
  }
  const declaration = {
    ...location('src/defs.h', 0, 0),
    role: 'declaration',
  }
  const refRow = refPreviewRow({
    path: 'src/ref.c',
    start_line: 3,
    start_character: 2,
    end_line: 3,
    end_character: 7,
  })
  const previewLines = [
    '  leading spaces',
    '\tTAB 空格 😀',
    '    panic("x"); // definition line',
    '<img src=x> & raw text',
    'last line of window',
  ]
  const xref = structuredClone(defaultXref)
  xref.primary_symbol_id = 7
  xref.refs_for = 7
  xref.targets = [
    {
      ...target(7, 'panic', location('src/systemcalls.c', 3, 4), definition),
      symbol_id: 7,
      locations: [definition, declaration],
      definitions: [definition],
    },
  ] as never
  await installMocks(page, {
    xref,
    refs: {
      snapshot_id: SNAPSHOT,
      references: [
        refRow,
        refPreviewRow({
          path: 'src/ref2.c',
          start_line: 0,
          start_character: 0,
        }),
      ],
      next_offset: null,
      complete: true,
    },
    fileWindow: (url) => {
      const previewPath = url.searchParams.get('path')
      const start = Number(url.searchParams.get('start_line'))
      const end = Number(url.searchParams.get('end_line'))
      if (previewPath === 'src/systemcalls.c' && start === 1 && end === 6) {
        previewCalls.push(url)
        return {
          json: refPreviewResponse(SNAPSHOT, 'src/systemcalls.c', 1, previewLines, {
            total_lines: 12,
          }),
        }
      }
      if (previewPath === 'src/ref.c' && start === 1 && end === 6) {
        return {
          json: refPreviewResponse(
            SNAPSHOT,
            'src/ref.c',
            1,
            ['r2', 'r3', 'r4', 'r5', 'r6'],
            { total_lines: 10 },
          ),
        }
      }
      return null
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#xref')).toContainText('RESOLVED · definition')
  await expect(page.locator('.xref-ref-row')).toHaveCount(2)
  const previewButtons = page.locator('.xref-location-preview-open')
  await expect(previewButtons).toHaveCount(2)
  const currentPreview = page.locator('.xref-loc-row .xref-location-preview-open')
  await expect(currentPreview).toHaveCount(1)
  await expect(currentPreview).toHaveJSProperty('tagName', 'BUTTON')
  await expect(currentPreview).toHaveAttribute('data-symbol-id', '7')
  await expect(currentPreview).toHaveAttribute(
    'data-location-path',
    'src/systemcalls.c',
  )
  await expect(currentPreview).toHaveAttribute('data-location-start-line', '3')
  await expect(currentPreview).toHaveAttribute(
    'data-location-start-character',
    '4',
  )
  await expect(currentPreview).toHaveAttribute('data-location-end-line', '3')
  await expect(currentPreview).toHaveAttribute(
    'data-location-end-character',
    '9',
  )
  await expect(currentPreview).toHaveAttribute('data-location-role', 'definition')
  await expect(currentPreview).toHaveAttribute(
    'aria-label',
    'Preview source at src/systemcalls.c line 4 in pinned snapshot',
  )
  const declarationPreview = page.locator(
    '.xref-location-preview-open[data-location-path="src/defs.h"]',
  )
  await expect(declarationPreview).toHaveCount(1)
  await expect(declarationPreview).toHaveAttribute(
    'data-location-role',
    'declaration',
  )
  await expect(declarationPreview).toHaveAttribute('data-location-start-line', '0')
  await page.waitForTimeout(120)
  expect(previewCalls).toHaveLength(0)
  const urlBefore = page.url()
  const historyBefore = await page.evaluate(() => history.length)
  const filebarBefore = await page.locator('#filebar').textContent()
  const editorBefore = await page.locator('.cm-content').textContent()
  const refTextsBefore = await page.locator('.xref-ref-loc').allTextContents()

  await currentPreview.focus()
  await page.keyboard.press('Enter')
  const panel = page.locator('.xref-location-preview-panel')
  await expect(panel).toBeVisible()
  await expect(panel).toHaveClass(/xref-source-preview-panel/)
  await expect(page.locator('.xref-source-preview-panel')).toHaveCount(1)
  await expect(panel).toHaveAttribute('data-preview-kind', 'definition')
  await expect(panel).toHaveAttribute('data-snapshot-id', SNAPSHOT)
  await expect(panel).toHaveAttribute('data-path', 'src/systemcalls.c')
  await expect(panel).toHaveAttribute('data-symbol-id', '7')
  await expect(panel).toHaveAttribute('data-location-role', 'definition')
  await expect(panel).toHaveAttribute('data-location-start-line', '3')
  await expect(panel).toHaveAttribute('data-location-start-character', '4')
  await expect(panel).toHaveAttribute('data-location-end-line', '3')
  await expect(panel).toHaveAttribute('data-location-end-character', '9')
  await expect(panel).toHaveAttribute(
    'data-location-key',
    '7\nsrc/systemcalls.c\n3\n4\n3\n9\ndefinition',
  )
  await expect.poll(() => previewCalls.length).toBe(1)
  const call = previewCalls[0]
  expect([...call.searchParams.keys()].sort()).toEqual([
    'end_line',
    'path',
    'snapshot_id',
    'start_line',
  ])
  expect(call.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(call.searchParams.get('path')).toBe('src/systemcalls.c')
  expect(call.searchParams.get('start_line')).toBe('1')
  expect(call.searchParams.get('end_line')).toBe('6')
  await expect(panel.locator('.xref-location-preview-meta')).toContainText(
    SNAPSHOT,
  )
  await expect(panel.locator('.xref-location-preview-meta')).toContainText(
    'definition start line 4 · symbol 7',
  )
  await expect(panel.locator('.xref-location-preview-meta')).toContainText(
    'displayed lines 2–6',
  )
  await expect(panel.locator('.xref-location-preview-line')).toHaveCount(5)
  for (let i = 0; i < previewLines.length; i += 1) {
    const row = panel.locator('.xref-location-preview-line').nth(i)
    await expect(row.locator('.xref-location-preview-line-no')).toHaveText(
      String(i + 2),
    )
    await expect(row.locator('.xref-location-preview-line-text')).toHaveText(
      previewLines[i],
    )
  }
  const marker = panel.locator('.xref-location-preview-start')
  await expect(marker).toHaveCount(1)
  await expect(marker).toHaveAttribute('data-line-number', '4')
  await expect(marker).toContainText('definition start')
  await expect(panel.locator('img')).toHaveCount(0)
  await expect(panel).toContainText('<img src=x> & raw text')
  await expect(panel.locator('.xref-location-preview-truncated')).toHaveCount(0)
  await expect(panel.locator('.xref-location-preview-omitted')).toHaveCount(0)
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)
  expect(await page.locator('#filebar').textContent()).toBe(filebarBefore)
  expect(await page.locator('.cm-content').textContent()).toBe(editorBefore)
  expect(await page.locator('.xref-ref-loc').allTextContents()).toEqual(
    refTextsBefore,
  )

  // Close returns focus to the still-connected Preview entry; moved focus is
  // not stolen back.
  await panel.locator('.xref-location-preview-close').click()
  await expect(page.locator('.xref-location-preview-panel')).toHaveCount(0)
  await expect(currentPreview).toBeFocused()
  await currentPreview.focus()
  await page.keyboard.press('Enter')
  await expect(panel).toBeVisible()
  await page.locator('#search').focus()
  await panel
    .locator('.xref-location-preview-close')
    .evaluate((el: HTMLButtonElement) => el.click())
  await expect(page.locator('.xref-location-preview-panel')).toHaveCount(0)
  await expect(page.locator('#search')).toBeFocused()

  // Definition -> reference replaces the single source preview; reference ->
  // definition likewise.
  await currentPreview.click()
  await expect(page.locator('.xref-location-preview-panel')).toHaveCount(1)
  await page.locator('.xref-ref-preview-open').first().click()
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(1)
  await expect(page.locator('.xref-location-preview-panel')).toHaveCount(0)
  await expect(page.locator('.xref-source-preview-panel')).toHaveCount(1)
  await expect(page.locator('.xref-ref-preview-panel')).toContainText('src/ref.c')
  await currentPreview.click()
  await expect(page.locator('.xref-location-preview-panel')).toHaveCount(1)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await expect(page.locator('.xref-source-preview-panel')).toHaveCount(1)
  await expect(page.locator('.xref-location-preview-panel')).toContainText(
    'definition line',
  )
  // The original location button remains available and keeps its behavior.
  await expect(page.locator('.xref-loc-row .xref-loc')).toBeEnabled()
  await page.locator('.xref-loc-row .xref-loc').click()
  await expect(page.locator('#xref')).toContainText('RESOLVED · definition')
  await expect(page.locator('.xref-ref-row').first()).toBeVisible()
})

test('definition preview clamps EOF, preserves CRLF/CJK/emoji raw text and keeps declaration roles distinct', async ({
  page,
}) => {
  const calls: URL[] = []
  const definition = {
    ...location('src/systemcalls.c', 0, 5),
    role: 'definition',
  }
  const declaration = {
    ...location('src/eol.c', 2, 4),
    role: 'declaration',
  }
  const xref = structuredClone(defaultXref)
  xref.targets = [
    {
      ...target(1, 'panic', location('src/systemcalls.c', 0, 5), definition),
      locations: [definition, declaration],
      definitions: [definition],
    },
  ] as never
  await installMocks(page, {
    xref,
    fileWindow: (url) => {
      const previewPath = url.searchParams.get('path')
      const start = Number(url.searchParams.get('start_line'))
      const end = Number(url.searchParams.get('end_line'))
      if (previewPath === 'src/systemcalls.c' && start === 0 && end === 3) {
        calls.push(url)
        return {
          json: refPreviewResponse(
            SNAPSHOT,
            'src/systemcalls.c',
            0,
            ['line 1', 'line 2!'],
            { total_lines: 2, end_line: 2 },
          ),
        }
      }
      if (previewPath === 'src/eol.c' && start === 0 && end === 5) {
        calls.push(url)
        const lines = [
          '/* 中文 😀 */\r',
          '\t  before\r',
          '\r',
          '  spaces <img src=x> & tab\t\r',
          'tail line 5\r',
        ]
        return {
          json: refPreviewResponse(SNAPSHOT, 'src/eol.c', 0, lines, {
            total_lines: 8,
          }),
        }
      }
      return null
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('#xref')).toContainText('RESOLVED · definition')
  const currentPreview = page.locator('.xref-loc-row .xref-location-preview-open')
  await currentPreview.click()
  await expect.poll(() => calls.length).toBe(1)
  expect(calls[0].searchParams.get('start_line')).toBe('0')
  expect(calls[0].searchParams.get('end_line')).toBe('3')
  const panel = page.locator('.xref-location-preview-panel')
  await expect(panel.locator('.xref-location-preview-line')).toHaveCount(2)
  await expect(panel.locator('.xref-location-preview-line').nth(0)).toHaveClass(
    /xref-location-preview-start/,
  )
  await expect(panel.locator('.xref-location-preview-line-no')).toHaveText([
    '1',
    '2',
  ])
  await expect(panel.locator('.xref-location-preview-line-text')).toHaveText([
    'line 1',
    'line 2!',
  ])
  await expect(panel.locator('.xref-location-preview-meta')).toContainText(
    'displayed lines 1–2',
  )
  await expect(panel.locator('.xref-location-preview-error')).toHaveCount(0)
  await panel.locator('.xref-location-preview-close').click()

  const declarationPreview = page.locator(
    '.xref-location-preview-open[data-location-path="src/eol.c"]',
  )
  await expect(declarationPreview).toHaveAttribute(
    'data-location-role',
    'declaration',
  )
  await declarationPreview.click()
  await expect.poll(() => calls.length).toBe(2)
  expect(calls[1].searchParams.get('start_line')).toBe('0')
  expect(calls[1].searchParams.get('end_line')).toBe('5')
  const declarationPanel = page.locator('.xref-location-preview-panel')
  await expect(declarationPanel).toHaveAttribute(
    'data-location-role',
    'declaration',
  )
  await expect(declarationPanel.locator('.xref-location-preview-line')).toHaveCount(
    5,
  )
  const texts = await declarationPanel
    .locator('.xref-location-preview-line-text')
    .allTextContents()
  expect(texts).toEqual([
    '/* 中文 😀 */\r',
    '\t  before\r',
    '\r',
    '  spaces <img src=x> & tab\t\r',
    'tail line 5\r',
  ])
  const startRow = declarationPanel.locator('.xref-location-preview-start')
  await expect(startRow).toHaveCount(1)
  await expect(startRow).toHaveAttribute('data-line-number', '3')
  await expect(startRow).toContainText('declaration start')
  await expect(startRow).not.toContainText('definition start')
  await expect(declarationPanel.locator('.xref-location-preview-meta')).toContainText(
    'declaration start line 3',
  )
  await expect(declarationPanel).toContainText('<img src=x> & tab')
  await expect(declarationPanel.locator('img')).toHaveCount(0)
})

test('definition preview reserves the target line before long context lines before, on and after it', async ({
  page,
}) => {
  const calls: URL[] = []
  const hugeBefore = '😀'.repeat(2200)
  const hugeSelf = `  ${'😀'.repeat(2200)}`
  const hugeAfter = 'B'.repeat(9000)
  const definition = {
    ...location('src/systemcalls.c', 3, 4),
    role: 'definition',
  }
  const beforeLoc = {
    ...location('src/long_before.c', 2, 0),
    role: 'definition',
  }
  const selfLoc = {
    ...location('src/long_self.c', 1, 0),
    role: 'definition',
  }
  const afterLoc = {
    ...location('src/long_after.c', 0, 0),
    role: 'definition',
  }
  const xref = structuredClone(defaultXref)
  xref.targets = [
    {
      ...target(1, 'panic', location('src/systemcalls.c', 3, 4), definition),
      locations: [definition, beforeLoc, selfLoc, afterLoc],
      definitions: [definition],
    },
  ] as never
  await installMocks(page, {
    xref,
    fileWindow: (url) => {
      const previewPath = url.searchParams.get('path')
      const start = Number(url.searchParams.get('start_line'))
      const end = Number(url.searchParams.get('end_line'))
      if (previewPath === 'src/long_before.c' && start === 0 && end === 5) {
        calls.push(url)
        return {
          json: refPreviewResponse(SNAPSHOT, previewPath, 0, [
            hugeBefore,
            'line 2 before',
            'line 3 location',
            'line 4 after',
            'line 5 omitted',
          ]),
        }
      }
      if (previewPath === 'src/long_self.c' && start === 0 && end === 4) {
        calls.push(url)
        return {
          json: refPreviewResponse(SNAPSHOT, previewPath, 0, [
            'short line 1',
            hugeSelf,
            'line after self',
            'line 4 omitted',
          ]),
        }
      }
      if (previewPath === 'src/long_after.c' && start === 0 && end === 3) {
        calls.push(url)
        return {
          json: refPreviewResponse(SNAPSHOT, previewPath, 0, [
            'line 1 location',
            hugeAfter,
            'line 3 omitted',
          ]),
        }
      }
      return null
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('.xref-location-preview-open')).toHaveCount(4)

  // >8 KiB line before the target: target remains marked, nearest context is
  // kept, huge context is partial, later line is explicitly omitted.
  await page
    .locator(
      '.xref-location-preview-open[data-location-path="src/long_before.c"]',
    )
    .click()
  await expect.poll(() => calls.length).toBe(1)
  expect(calls[0].searchParams.get('start_line')).toBe('0')
  expect(calls[0].searchParams.get('end_line')).toBe('5')
  const beforePanel = page.locator('.xref-location-preview-panel')
  await expect(beforePanel.locator('.xref-location-preview-line')).toHaveCount(4)
  expect(
    await beforePanel.locator('.xref-location-preview-line-no').allTextContents(),
  ).toEqual(['1', '2', '3', '4'])
  const beforeTexts = await beforePanel
    .locator('.xref-location-preview-line-text')
    .allTextContents()
  expect(beforeTexts).toHaveLength(4)
  expect(hugeBefore.startsWith(beforeTexts[0])).toBe(true)
  expect(beforeTexts[0].length).toBeLessThan(hugeBefore.length)
  expect(beforeTexts[0]).not.toContain('\uFFFD')
  expect(beforeTexts[1]).toBe('line 2 before')
  expect(beforeTexts[2]).toBe('line 3 location')
  expect(beforeTexts[3]).toBe('line 4 after')
  expect(new TextEncoder().encode(beforeTexts.join('\n')).length).toBeLessThanOrEqual(
    8 * 1024,
  )
  const beforeRows = beforePanel.locator('.xref-location-preview-line')
  await expect(beforeRows.nth(0)).toHaveClass(
    /xref-location-preview-line-partial/,
  )
  await expect(
    beforeRows
      .nth(0)
      .locator('.xref-location-preview-line-partial-marker'),
  ).toContainText('line truncated')
  const beforeStart = beforePanel.locator('.xref-location-preview-start')
  await expect(beforeStart).toHaveCount(1)
  await expect(beforeStart).toHaveAttribute('data-line-number', '3')
  await expect(beforeStart).toContainText('definition start')
  await expect(beforePanel.locator('.xref-location-preview-truncated')).toContainText(
    '8192',
  )
  await expect(beforePanel.locator('.xref-location-preview-omitted')).toContainText(
    '5',
  )
  await expect(beforePanel.locator('.xref-location-preview-meta')).toContainText(
    'displayed lines 1–4',
  )

  // >8 KiB on the target itself: only the target row is rendered, partial and
  // explicitly marked; all context lines are omitted.
  await page
    .locator('.xref-location-preview-open[data-location-path="src/long_self.c"]')
    .click()
  await expect.poll(() => calls.length).toBe(2)
  expect(calls[1].searchParams.get('start_line')).toBe('0')
  expect(calls[1].searchParams.get('end_line')).toBe('4')
  const selfPanel = page.locator('.xref-location-preview-panel')
  await expect(selfPanel.locator('.xref-location-preview-line')).toHaveCount(1)
  await expect(selfPanel.locator('.xref-location-preview-omitted')).toContainText(
    '1, 3, 4',
  )
  const selfTexts = await selfPanel
    .locator('.xref-location-preview-line-text')
    .allTextContents()
  expect(selfTexts).toHaveLength(1)
  expect(hugeSelf.startsWith(selfTexts[0])).toBe(true)
  expect(selfTexts[0].length).toBeLessThan(hugeSelf.length)
  expect(new TextEncoder().encode(selfTexts[0]).length).toBeLessThanOrEqual(
    8 * 1024,
  )
  const selfRow = selfPanel.locator('.xref-location-preview-line').nth(0)
  await expect(selfRow).toHaveClass(/xref-location-preview-start/)
  await expect(selfRow).toHaveClass(/xref-location-preview-line-partial/)
  await expect(selfRow).toHaveAttribute('data-line-number', '2')
  await expect(
    selfRow.locator('.xref-location-preview-line-partial-marker'),
  ).toContainText('line truncated')
  await expect(selfPanel.locator('.xref-location-preview-meta')).toContainText(
    'displayed lines 2',
  )

  // >8 KiB after the target: target stays intact, following line is partial,
  // later line omitted.
  await page
    .locator('.xref-location-preview-open[data-location-path="src/long_after.c"]')
    .click()
  await expect.poll(() => calls.length).toBe(3)
  expect(calls[2].searchParams.get('start_line')).toBe('0')
  expect(calls[2].searchParams.get('end_line')).toBe('3')
  const afterPanel = page.locator('.xref-location-preview-panel')
  await expect(afterPanel.locator('.xref-location-preview-line')).toHaveCount(2)
  expect(
    await afterPanel.locator('.xref-location-preview-line-no').allTextContents(),
  ).toEqual(['1', '2'])
  const afterTexts = await afterPanel
    .locator('.xref-location-preview-line-text')
    .allTextContents()
  expect(afterTexts[0]).toBe('line 1 location')
  expect(hugeAfter.startsWith(afterTexts[1])).toBe(true)
  expect(afterTexts[1].length).toBeLessThan(hugeAfter.length)
  expect(new TextEncoder().encode(afterTexts.join('\n')).length).toBeLessThanOrEqual(
    8 * 1024,
  )
  const afterRows = afterPanel.locator('.xref-location-preview-line')
  await expect(afterRows.nth(0)).toHaveClass(/xref-location-preview-start/)
  await expect(afterRows.nth(1)).toHaveClass(
    /xref-location-preview-line-partial/,
  )
  await expect(afterPanel.locator('.xref-location-preview-meta')).toContainText(
    'displayed lines 1–2',
  )
})

test('multiple definitions expose explicit Preview entries without implicit selection', async ({
  page,
}) => {
  const calls: URL[] = []
  const defA = { ...location('src/defs.c', 0, 5), role: 'definition' }
  const defB = location('src/two.c', 0, 5)
  const xref = structuredClone(defaultXref)
  xref.targets = [
    {
      ...target(1, 'panic', location('src/systemcalls.c', 0, 5), null),
      definitions: [defA, defB],
    },
  ] as never
  await installMocks(page, {
    xref,
    fileWindow: (url) => {
      const previewPath = url.searchParams.get('path')
      const start = Number(url.searchParams.get('start_line'))
      const end = Number(url.searchParams.get('end_line'))
      if (
        (previewPath === 'src/two.c' || previewPath === 'src/defs.c') &&
        start === 0 &&
        end === 3
      ) {
        calls.push(url)
        return {
          json: refPreviewResponse(
            SNAPSHOT,
            previewPath,
            0,
            [`${previewPath} line 1`, `${previewPath} line 2`, `${previewPath} line 3`],
            { total_lines: 4 },
          ),
        }
      }
      return null
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#xref')).toContainText('choose a definition')
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(page.locator('.xref-location-preview-open')).toHaveCount(2)
  const secondPreview = page.locator(
    '.xref-location-preview-open[data-location-path="src/two.c"]',
  )
  await expect(secondPreview).toHaveAttribute('data-location-role', 'definition')
  await expect(secondPreview).toHaveAttribute('data-location-start-line', '0')
  await expect(
    page.locator(
      '.xref-location-preview-open[data-location-path="src/defs.c"]',
    ),
  ).toHaveAttribute('data-location-role', 'definition')
  await page.waitForTimeout(120)
  expect(calls).toHaveLength(0)
  await secondPreview.click()
  await expect.poll(() => calls.length).toBe(1)
  expect(calls[0].searchParams.get('path')).toBe('src/two.c')
  expect(calls[0].searchParams.get('start_line')).toBe('0')
  expect(calls[0].searchParams.get('end_line')).toBe('3')
  const panel = page.locator('.xref-location-preview-panel')
  await expect(panel).toContainText('src/two.c line 1')
  await expect(panel.locator('.xref-location-preview-start')).toContainText(
    'definition start',
  )
  await expect(panel.locator('.xref-location-preview-meta')).toContainText(
    'definition start line 1 · symbol 1',
  )
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await panel.locator('.xref-location-preview-close').click()
  // Original explicit candidate selection still navigates; no implicit choice
  // happened before the click.
  await page.locator('#xref .xref-target').first().click()
  await expect(page.locator('#filebar')).toContainText('defs.c')
  await expect(page.locator('#xref')).toContainText('RESOLVED · definition')
  // The chosen definition is the current location; the other returned
  // definition and the declaration location remain explicit rows.
  await expect(page.locator('.xref-location-preview-open')).toHaveCount(3)
  const currentAfterChoice = page.locator(
    '.xref-loc-row .xref-location-preview-open',
  )
  await expect(currentAfterChoice).toHaveAttribute(
    'data-location-path',
    'src/defs.c',
  )
  await expect(currentAfterChoice).toHaveAttribute('data-location-role', 'definition')
  await expect(
    page.locator(
      '.xref-location-preview-open[data-location-path="src/two.c"]',
    ),
  ).toHaveCount(1)
})

test('ambiguous unselected targets and external targets emit no definition preview request', async ({
  page,
}) => {
  const previewCalls: URL[] = []
  const concrete = target(
    21,
    'same_name',
    location('src/systemcalls.c', 0, 5),
    location('src/defs.c', 0, 5),
  )
  const external = target(
    22,
    'same_name',
    location('src/systemcalls.c', 0, 5),
    null,
  )
  external.definition = null as never
  external.location = null as never
  const xref = structuredClone(defaultXref)
  xref.status = 'ambiguous'
  xref.primary_symbol_id = null as never
  xref.refs_for = null as never
  xref.targets = [concrete, external] as never
  await installMocks(page, {
    xref,
    fileWindow: (url) => {
      if (
        url.searchParams.get('path') === 'src/defs.c' &&
        url.searchParams.get('start_line') === '0' &&
        url.searchParams.get('end_line') === '3'
      ) {
        previewCalls.push(url)
        return {
          json: refPreviewResponse(SNAPSHOT, 'src/defs.c', 0, [
            'defs line 1',
            'defs line 2',
            'defs line 3',
          ]),
        }
      }
      return null
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#xref')).toContainText('Choose a target (2)')
  await expect(page.locator('#xref')).toContainText('external · l1:same_name')
  await expect(page.locator('.xref-location-preview-open')).toHaveCount(0)
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await page.waitForTimeout(120)
  expect(previewCalls).toHaveLength(0)
  // Selecting the concrete target explicitly is the only way to get a Preview
  // entry, and it still does not prefetch source.
  await page.locator('#xref .xref-target').first().click()
  await expect(page.locator('#filebar')).toContainText('defs.c')
  // The explicit definition and its returned declaration location are concrete
  // rows; neither is requested until its own Preview button is activated.
  await expect(page.locator('.xref-location-preview-open')).toHaveCount(2)
  const currentPreview = page.locator(
    '.xref-loc-row .xref-location-preview-open',
  )
  await expect(currentPreview).toHaveCount(1)
  await expect(currentPreview).toHaveAttribute('data-location-path', 'src/defs.c')
  await expect(currentPreview).toHaveAttribute('data-location-role', 'definition')
  await page.waitForTimeout(120)
  expect(previewCalls).toHaveLength(0)
  await currentPreview.click()
  await expect.poll(() => previewCalls.length).toBe(1)
  await expect(page.locator('.xref-location-preview-panel')).toContainText(
    'defs line 2',
  )
})

test('external targets without a readable location emit no definition preview request', async ({
  page,
}) => {
  const externalXref = structuredClone(defaultXref)
  const external = target(
    1,
    'external_panic',
    location('src/systemcalls.c', 0, 5),
    null,
  )
  external.definition = null as never
  external.location = null as never
  externalXref.targets = [external] as never
  await installMocks(page, { xref: externalXref })
  await openPanicFile(page)
  const previewCalls: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (
      url.pathname.replace(/^\/openxref/, '') === '/api/v1/file' &&
      url.searchParams.get('path') === 'src/defs.c'
    ) {
      previewCalls.push(url)
    }
  })
  await clickSymbol(page, 'panic')
  await expect(page.locator('#xref')).toContainText(
    'external · l1:external_panic',
  )
  await expect(page.locator('.xref-location-preview-open')).toHaveCount(0)
  await page.waitForTimeout(120)
  expect(previewCalls).toHaveLength(0)
})

test('declaration-only targets keep their declaration role and never masquerade as definitions', async ({
  page,
}) => {
  const declarationXref = structuredClone(defaultXref)
  declarationXref.targets = [
    {
      ...target(1, 'panic', location('src/systemcalls.c', 0, 5), null),
      definitions: [],
    },
  ] as never
  await installMocks(page, { xref: declarationXref })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#xref')).toContainText(
    'No definition in this snapshot; declaration available:',
  )
  await expect(page.locator('.xref-location-preview-open')).toHaveCount(1)
  const preview = page.locator('.xref-location-preview-open')
  await expect(preview).toHaveAttribute('data-location-role', 'declaration')
  await preview.click()
  const panel = page.locator('.xref-location-preview-panel')
  await expect(panel).toHaveAttribute('data-location-role', 'declaration')
  await expect(panel.locator('.xref-location-preview-start')).toContainText(
    'declaration start',
  )
  await expect(panel.locator('.xref-location-preview-meta')).toContainText(
    'declaration start line 1',
  )
  await expect(panel).not.toContainText('definition start')
  await panel.locator('.xref-location-preview-close').click()
  await page.locator('.xref-loc-row .xref-loc').click()
  await expect(page.locator('#xref')).toContainText('RESOLVED · declaration')
  await expect(page.locator('.xref-location-preview-open')).toHaveCount(1)
  await expect(page.locator('.xref-location-preview-open')).toHaveAttribute(
    'data-location-role',
    'declaration',
  )
})

test('definition preview errors are distinct and retry the same captured pin and location', async ({
  page,
}) => {
  const calls: URL[] = []
  const counts = new Map<string, number>()
  const definition = {
    ...location('src/systemcalls.c', 3, 4),
    role: 'definition',
  }
  const errorPaths = [
    'src/wrongpin.c',
    'src/wrongpath.c',
    'src/notfound.c',
    'src/server.c',
    'src/badrequest.c',
    'src/outofrange.c',
  ]
  const locations = [
    definition,
    ...errorPaths.map((path) => ({
      ...location(path, 3, 2),
      role: 'declaration',
    })),
  ]
  const xref = structuredClone(defaultXref)
  xref.targets = [
    {
      ...target(1, 'panic', location('src/systemcalls.c', 3, 4), definition),
      locations,
      definitions: [definition],
    },
  ] as never
  await installMocks(page, {
    xref,
    fileWindow: (url) => {
      const previewPath = url.searchParams.get('path') ?? ''
      const start = Number(url.searchParams.get('start_line'))
      const end = Number(url.searchParams.get('end_line'))
      if (!errorPaths.includes(previewPath)) return null
      if (start !== 1 || end !== 6) return null
      calls.push(url)
      const count = (counts.get(previewPath) ?? 0) + 1
      counts.set(previewPath, count)
      if (previewPath === 'src/wrongpin.c') {
        if (count === 1) {
          return {
            json: {
              ...refPreviewResponse(SNAPSHOT, previewPath, start, [
                'WRONG GEN CONTENT',
              ]),
              snapshot_id: OLD_SNAPSHOT,
            },
          }
        }
        return {
          json: refPreviewResponse(SNAPSHOT, previewPath, start, [
            'wrong line 2',
            'wrong line 3',
            'wrongpin recovered line',
            'wrong line 5',
            'wrong line 6',
          ]),
        }
      }
      if (previewPath === 'src/wrongpath.c') {
        if (count === 1) {
          return {
            json: refPreviewResponse(
              SNAPSHOT,
              'src/other-wrong-path.c',
              start,
              ['WRONG PATH CONTENT', 'line 2', 'line 3', 'line 4', 'line 5'],
            ),
          }
        }
        return {
          json: refPreviewResponse(SNAPSHOT, previewPath, start, [
            'line 2',
            'line 3',
            'wrongpath recovered line',
            'line 5',
            'line 6',
          ]),
        }
      }
      if (previewPath === 'src/notfound.c') {
        return {
          status: 404,
          json: { error: 'file not found: src/notfound.c', code: 'not_found' },
        }
      }
      if (previewPath === 'src/server.c') {
        if (count === 1) {
          return {
            status: 500,
            json: { error: 'preview backend down', code: 'internal' },
          }
        }
        return {
          json: refPreviewResponse(SNAPSHOT, previewPath, start, [
            'server line 2',
            'server line 3',
            'server recovered line',
            'server line 5',
            'server line 6',
          ]),
        }
      }
      if (previewPath === 'src/badrequest.c') {
        return {
          status: 400,
          json: {
            error: 'invalid line range: start=10, total=2',
            code: 'bad_request',
          },
        }
      }
      if (previewPath === 'src/outofrange.c') {
        return {
          json: refPreviewResponse(
            SNAPSHOT,
            previewPath,
            start,
            ['only line 2'],
            { total_lines: 3, end_line: 2 },
          ),
        }
      }
      return null
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('.xref-location-preview-open')).toHaveCount(7)
  const urlBefore = page.url()
  const historyBefore = await page.evaluate(() => history.length)
  const filebarBefore = await page.locator('#filebar').textContent()
  const editorBefore = await page.locator('.cm-content').textContent()
  const previewFor = (path: string) =>
    page.locator(
      `.xref-location-preview-open[data-location-path="${path}"]`,
    )
  const error = page.locator('.xref-location-preview-error')

  // 200 with another generation pin is explicit snapshot mismatch and never
  // falls back to the current snapshot; retry uses the same pinned location.
  await previewFor('src/wrongpin.c').click()
  await expect(error).toBeVisible()
  await expect(error).toHaveClass(/xref-location-preview-snapshot-mismatch/)
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toContainText(
    'No fallback to the current snapshot was performed',
  )
  await expect(error).toContainText(SNAPSHOT)
  await expect(page.locator('.xref-location-preview-line')).toHaveCount(0)
  await page.locator('.xref-location-preview-retry').click()
  await expect(page.locator('.xref-location-preview-line')).toHaveCount(5)
  await expect(page.locator('.xref-location-preview-panel')).toContainText(
    'wrongpin recovered line',
  )
  await expect(error).toHaveCount(0)
  const wrongPinCalls = calls.filter(
    (url) => url.searchParams.get('path') === 'src/wrongpin.c',
  )
  expect(wrongPinCalls).toHaveLength(2)
  expect(wrongPinCalls[0].toString()).toBe(wrongPinCalls[1].toString())

  // 200 with a different path is an explicit path mismatch error; retry uses
  // the same captured request and recovers.
  await previewFor('src/wrongpath.c').click()
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-error-code', 'request_failed')
  await expect(error).toContainText('path src/other-wrong-path.c')
  await expect(error).toContainText('does not match requested path')
  await expect(page.locator('.xref-location-preview-line')).toHaveCount(0)
  await page.locator('.xref-location-preview-retry').click()
  await expect(page.locator('.xref-location-preview-panel')).toContainText(
    'wrongpath recovered line',
  )
  const wrongPathCalls = calls.filter(
    (url) => url.searchParams.get('path') === 'src/wrongpath.c',
  )
  expect(wrongPathCalls).toHaveLength(2)
  expect(wrongPathCalls[0].toString()).toBe(wrongPathCalls[1].toString())

  // 404 is explicit unknown/unavailable file, not empty success.
  await previewFor('src/notfound.c').click()
  await expect(error).toHaveClass(/xref-location-preview-not-found/)
  await expect(error).toHaveAttribute('data-error-code', 'not_found')
  await expect(error).toHaveAttribute('data-http-status', '404')
  await expect(page.locator('.xref-location-preview-line')).toHaveCount(0)
  await expect(page.locator('.xref-location-preview-retry')).toBeVisible()

  // 500 transient error recovers only on explicit retry with same pin/location.
  await previewFor('src/server.c').click()
  await expect(error).toHaveAttribute('data-error-code', 'internal')
  await expect(error).toHaveAttribute('data-http-status', '500')
  await expect(error).toContainText('HTTP 500')
  await expect(page.locator('.xref-location-preview-line')).toHaveCount(0)
  await page.locator('.xref-location-preview-retry').click()
  await expect(page.locator('.xref-location-preview-panel')).toContainText(
    'server recovered line',
  )
  const serverCalls = calls.filter(
    (url) => url.searchParams.get('path') === 'src/server.c',
  )
  expect(serverCalls).toHaveLength(2)
  expect(serverCalls[0].toString()).toBe(serverCalls[1].toString())

  // 400 unavailable/out-of-range response is explicit bad_request error.
  await previewFor('src/badrequest.c').click()
  await expect(error).toHaveClass(/xref-location-preview-unavailable/)
  await expect(error).toHaveAttribute('data-error-code', 'bad_request')
  await expect(error).toHaveAttribute('data-http-status', '400')
  await expect(error).toContainText('invalid line range')
  await expect(page.locator('.xref-location-preview-line')).toHaveCount(0)
  await expect(page.locator('.xref-location-preview-retry')).toBeVisible()

  // 200 window missing the captured location start line is an explicit
  // out-of-range error, never an empty preview.
  await previewFor('src/outofrange.c').click()
  await expect(error).toHaveClass(/xref-location-preview-out-of-range/)
  await expect(error).toHaveAttribute('data-error-code', 'out_of_range')
  await expect(error).toContainText('Declaration start line 4')
  await expect(page.locator('.xref-location-preview-line')).toHaveCount(0)
  await expect(page.locator('.xref-location-preview-retry')).toBeVisible()
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)
  expect(await page.locator('#filebar').textContent()).toBe(filebarBefore)
  expect(await page.locator('.cm-content').textContent()).toBe(editorBefore)
})

test('definition preview pending ownership drops across locations, reciprocal reference switches, close and symbol switches', async ({
  page,
}) => {
  const gates = new Map<string, ReturnType<typeof makeTreeDescendantGate>>()
  const definition = {
    ...location('src/systemcalls.c', 3, 4),
    role: 'definition',
  }
  const locA = { ...location('src/a.c', 3, 1), role: 'declaration' }
  const locB = { ...location('src/b.c', 3, 2), role: 'declaration' }
  const refRow = refPreviewRow({
    path: 'src/ref.c',
    start_line: 3,
    start_character: 3,
    end_line: 3,
    end_character: 8,
  })
  const panicXref = structuredClone(defaultXref)
  panicXref.targets = [
    {
      ...target(1, 'panic', location('src/systemcalls.c', 3, 4), definition),
      locations: [definition, locA, locB],
      definitions: [definition],
    },
  ] as never
  const callerDefinition = {
    ...location('src/systemcalls.c', 2, 5),
    role: 'definition',
  }
  const callerXref = structuredClone(defaultXref)
  callerXref.primary_symbol_id = 2
  callerXref.refs_for = 2
  callerXref.targets = [
    {
      ...target(2, 'caller', location('src/systemcalls.c', 2, 5), callerDefinition),
      locations: [callerDefinition, locA, locB],
      definitions: [callerDefinition],
    },
  ] as never
  const spans = {
    ...defaultSpans,
    spans: [
      span('panic', 3, 4, 'resolved', 1, 'reference'),
      span('caller', 2, 5, 'resolved', 2, 'definition'),
    ],
  }
  const xref = (url: URL) =>
    url.searchParams.get('line') === '2' ? callerXref : panicXref
  await installMocks(page, {
    spans,
    xref: xref as never,
    refs: {
      snapshot_id: SNAPSHOT,
      references: [refRow],
      next_offset: null,
      complete: true,
    },
    fileWindowGate: async (url) => {
      const previewPath = url.searchParams.get('path') ?? ''
      const gate = gates.get(previewPath)
      if (gate) {
        gates.delete(previewPath)
        gate.markStarted()
        await gate.promise
      }
    },
    fileWindow: (url) => {
      const previewPath = url.searchParams.get('path') ?? ''
      if (
        ![
          'src/systemcalls.c',
          'src/a.c',
          'src/b.c',
          'src/ref.c',
        ].includes(previewPath)
      ) {
        return null
      }
      const start = Number(url.searchParams.get('start_line'))
      const end = Number(url.searchParams.get('end_line'))
      if (start !== 1 || end !== 6) return null
      return {
        json: refPreviewResponse(SNAPSHOT, previewPath, start, [
          `${previewPath} preview line ${start + 1}`,
          `${previewPath} preview line ${start + 2}`,
          `${previewPath} preview line ${start + 3}`,
          `${previewPath} preview line ${start + 4}`,
          `${previewPath} preview line ${start + 5}`,
        ]),
      }
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('.xref-ref-row')).toHaveCount(1)
  const previewFor = (path: string) =>
    page.locator(
      `.xref-location-preview-open[data-location-path="${path}"]`,
    )
  const currentPreview = page.locator('.xref-loc-row .xref-location-preview-open')
  const panel = page.locator('.xref-location-preview-panel')

  // Pending location A -> location B wins; late A is dropped.
  const gateA = makeTreeDescendantGate()
  gates.set('src/a.c', gateA)
  await previewFor('src/a.c').click()
  await gateA.started
  await expect(page.locator('.xref-location-preview-loading')).toBeVisible()
  await previewFor('src/b.c').click()
  await expect(panel).toContainText('src/b.c')
  gateA.release()
  await page.waitForTimeout(150)
  await expect(panel).toHaveCount(1)
  await expect(panel).toContainText('src/b.c')
  await expect(panel).not.toContainText('src/a.c preview line')

  // Pending location B -> current definition location wins; late B dropped.
  const gateB = makeTreeDescendantGate()
  gates.set('src/b.c', gateB)
  await previewFor('src/b.c').click()
  await gateB.started
  await currentPreview.click()
  await expect(panel).toContainText('src/systemcalls.c')
  gateB.release()
  await page.waitForTimeout(150)
  await expect(panel).toContainText('src/systemcalls.c')
  await expect(panel).not.toContainText('src/b.c preview line')

  // Pending definition -> reference wins; late definition cannot revive.
  const gateDef = makeTreeDescendantGate()
  gates.set('src/systemcalls.c', gateDef)
  await currentPreview.click()
  await gateDef.started
  await page.locator('.xref-ref-preview-open').click()
  await expect(page.locator('.xref-ref-preview-panel')).toContainText('src/ref.c')
  gateDef.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(1)
  await expect(panel).toHaveCount(0)
  await expect(page.locator('.xref-ref-preview-panel')).toContainText('src/ref.c')

  // Pending reference -> definition wins; late reference cannot revive.
  const gateRef = makeTreeDescendantGate()
  gates.set('src/ref.c', gateRef)
  await page.locator('.xref-ref-preview-open').click()
  await gateRef.started
  await currentPreview.click()
  await expect(panel).toContainText('src/systemcalls.c')
  gateRef.release()
  await page.waitForTimeout(150)
  await expect(panel).toHaveCount(1)
  await expect(panel).toContainText('src/systemcalls.c')
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)

  // Close while pending drops the response and returns focus to the entry.
  const gateA2 = makeTreeDescendantGate()
  gates.set('src/a.c', gateA2)
  await previewFor('src/a.c').click()
  await gateA2.started
  await page.locator('.xref-location-preview-close').click()
  await expect(panel).toHaveCount(0)
  await expect(previewFor('src/a.c')).toBeFocused()
  gateA2.release()
  await page.waitForTimeout(150)
  await expect(panel).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('src/a.c preview line')

  // Symbol switch drops the pending response; a fresh explicit preview works.
  const gateB2 = makeTreeDescendantGate()
  gates.set('src/b.c', gateB2)
  await previewFor('src/b.c').click()
  await gateB2.started
  await clickSymbol(page, 'caller')
  await expect(page.locator('.xref-loc-row .xref-loc')).toBeVisible()
  await expect(panel).toHaveCount(0)
  gateB2.release()
  await page.waitForTimeout(150)
  await expect(panel).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('src/b.c preview line')
  await previewFor('src/b.c').click()
  await expect(panel).toContainText('src/b.c')
})

test('definition preview pending responses drop across relationships, history, file changes and Back/Forward', async ({
  page,
}) => {
  const gates = new Map<string, ReturnType<typeof makeTreeDescendantGate>>()
  const definition = {
    ...location('src/defs.c', 0, 5),
    role: 'definition',
  }
  const locA = { ...location('src/a.c', 3, 1), role: 'declaration' }
  const xref = structuredClone(defaultXref)
  xref.targets = [
    {
      ...target(1, 'panic', location('src/defs.c', 0, 5), definition),
      locations: [definition, locA],
      definitions: [definition],
    },
  ] as never
  await installMocks(page, {
    xref,
    relationshipsCapability: true,
    fileHistoryCapability: true,
    refs: {
      snapshot_id: SNAPSHOT,
      references: [
        refPreviewRow({
          path: 'src/ref_nav.c',
          start_line: 0,
          start_character: 0,
          end_line: 0,
          end_character: 5,
        }),
      ],
      next_offset: null,
      complete: true,
    },
    fileWindowGate: async (url) => {
      const previewPath = url.searchParams.get('path') ?? ''
      const gate = gates.get(previewPath)
      if (gate) {
        gates.delete(previewPath)
        gate.markStarted()
        await gate.promise
      }
    },
    fileWindow: (url) => {
      const previewPath = url.searchParams.get('path') ?? ''
      if (previewPath !== 'src/a.c') return null
      const start = Number(url.searchParams.get('start_line'))
      const end = Number(url.searchParams.get('end_line'))
      if (start !== 1 || end !== 6) return null
      return {
        json: refPreviewResponse(SNAPSHOT, previewPath, start, [
          'src/a.c preview line 2',
          'src/a.c preview line 3',
          'src/a.c preview line 4',
          'src/a.c preview line 5',
          'src/a.c preview line 6',
        ]),
      }
    },
  })
  await openPanicFile(page)
  await clickSymbol(page, 'panic')
  await expect(page.locator('#filebar')).toContainText('defs.c')
  const previewA = page.locator(
    '.xref-location-preview-open[data-location-path="src/a.c"]',
  )
  const panel = page.locator('.xref-location-preview-panel')

  // Pending preview -> stored relationships panel invalidates it; closing the
  // relationships panel leaves the original Preview entry usable.
  const gateRel = makeTreeDescendantGate()
  gates.set('src/a.c', gateRel)
  await previewA.click()
  await gateRel.started
  await expect(page.locator('.xref-location-preview-loading')).toBeVisible()
  await page.locator('.xref-relationships-open').click()
  await expect(page.locator('.xref-relationships-panel')).toBeVisible()
  await expect(panel).toHaveCount(0)
  gateRel.release()
  await page.waitForTimeout(150)
  await expect(panel).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('src/a.c preview line')
  await expect(page.locator('.xref-relationships-panel')).toBeVisible()
  await page.locator('.xref-relationships-close').click()
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  await previewA.click()
  await expect(panel).toContainText('src/a.c preview line 2')

  // Pending preview -> file history panel replaces the right side and drops the
  // stale response; closing it leaves Preview usable.
  const gateHist = makeTreeDescendantGate()
  gates.set('src/a.c', gateHist)
  await previewA.click()
  await gateHist.started
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-panel')).toBeVisible()
  await expect(panel).toHaveCount(0)
  gateHist.release()
  await page.waitForTimeout(150)
  await expect(panel).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('src/a.c preview line')
  await expect(page.locator('.file-history-panel')).toBeVisible()
  await page.locator('.file-history-close').click()
  await expect(page.locator('.file-history-panel')).toHaveCount(0)
  // Closing file history clears the xref column, so reopen the symbol xref
  // explicitly before a fresh Preview.
  await page.goto(`./?path=src/systemcalls.c&line=4&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('.xref-symbol').first()).toBeVisible()
  await clickSymbol(page, 'panic')
  await expect(page.locator('#filebar')).toContainText('defs.c')
  await expect(previewA).toBeVisible()
  await previewA.click()
  await expect(panel).toContainText('src/a.c preview line 2')

  // Pending preview -> Back drops the stale response; Forward restores the file
  // view and a fresh explicit preview still works.
  const gateBack = makeTreeDescendantGate()
  gates.set('src/a.c', gateBack)
  await previewA.click()
  await gateBack.started
  await page.goBack()
  await expect(page.locator('#filebar')).toContainText('systemcalls.c')
  await expect(panel).toHaveCount(0)
  gateBack.release()
  await page.waitForTimeout(150)
  await expect(panel).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('src/a.c preview line')
  await page.goForward()
  await expect(page.locator('#filebar')).toContainText('defs.c')
  await expect(panel).toHaveCount(0)
  await page.goto(`./?path=src/systemcalls.c&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('.xref-symbol').first()).toBeVisible()
  await clickSymbol(page, 'panic')
  await expect(previewA).toBeVisible()
  await previewA.click()
  await expect(panel).toContainText('src/a.c preview line 2')

  // Pending preview -> original reference navigation opens the target file,
  // dropping the preview without dead buttons.
  const gateNav = makeTreeDescendantGate()
  gates.set('src/a.c', gateNav)
  await previewA.click()
  await gateNav.started
  await page.locator('.xref-ref').first().click()
  await expect(page.locator('#filebar')).toContainText('ref_nav.c')
  await expect(panel).toHaveCount(0)
  gateNav.release()
  await page.waitForTimeout(150)
  await expect(panel).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('src/a.c preview line')
})
