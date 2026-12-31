import { expect, test, type Page, type Route } from '@playwright/test'

// Issue #287 hermetic browser tests for the fixed-snapshot single-authorized-
// mount file blame panel (GET /api/v1/file/mount-blame). Real Git/TCP/Chromium
// coverage lives in web-mount-blame-real.e2e.ts.

const SNAPSHOT = 'fixture-mount-blame-snap-1'
const ATTRIBUTION_NOTE =
  'default git blame semantics for the pinned commit and literal path; no -M/-C move/copy detection; porcelain commit, filename and original line are returned verbatim, so source_path is not normalized to the requested path'

interface RepoFixture {
  name: string
  mount: string
  revision: string
  revisionStatus?: 'clean' | 'dirty' | 'unknown'
}

const REV_A = 'a'.repeat(40)
const REV_TOOLS = 'b'.repeat(40)
const REV_A2 = 'c'.repeat(40)
const REV_SPECIAL = 'd'.repeat(40)

const REPOS: RepoFixture[] = [
  { name: 'shared/project', mount: 'a', revision: REV_A },
  { name: 'shared/project', mount: 'atools', revision: REV_TOOLS },
  { name: 'shared/project', mount: 'a2', revision: REV_A2 },
  { name: 'shared/project/special', mount: 'special +%', revision: REV_SPECIAL },
]

const defaultTreeEntries: Record<string, Array<Record<string, unknown>>> = {
  '': [
    { path: 'a', dir: true, lang: null },
    { path: 'a2', dir: true, lang: null },
    { path: 'atools', dir: true, lang: null },
    { path: 'special +%', dir: true, lang: null },
  ],
  a: [
    { path: 'a/src', dir: true, lang: null },
  ],
  'a/src': [
    { path: 'a/src/same.c', dir: false, lang: 'c' },
    { path: 'a/src/other.c', dir: false, lang: 'c' },
    { path: 'a/src/rename.c', dir: false, lang: 'c' },
  ],
  'atools': [{ path: 'atools/src', dir: true, lang: null }],
  'atools/src': [
    { path: 'atools/src/same.c', dir: false, lang: 'c' },
    { path: 'atools/src/other.c', dir: false, lang: 'c' },
    { path: 'atools/src/中文 空格+%2B.c', dir: false, lang: 'c' },
    { path: 'atools/src/big.c', dir: false, lang: 'c' },
    { path: 'atools/src/empty.c', dir: false, lang: 'c' },
    { path: 'atools/src/eof.c', dir: false, lang: 'c' },
    { path: 'atools/src/nolf.c', dir: false, lang: 'c' },
    { path: 'atools/src/cut.c', dir: false, lang: 'c' },
    { path: 'atools/src/partial.c', dir: false, lang: 'c' },
    { path: 'atools/src/html.c', dir: false, lang: 'c' },
    { path: 'atools/src/typed.c', dir: false, lang: 'c' },
  ],
  a2: [{ path: 'a2/src', dir: true, lang: null }],
  'a2/src': [{ path: 'a2/src/same.c', dir: false, lang: 'c' }],
  'special +%': [{ path: 'special +%/src/file.c', dir: false, lang: 'c' }],
}

function cleanWorkspaceSource(
  commit: string,
  capturedFiles: number,
  overrides: Record<string, unknown> = {},
): Record<string, unknown> {
  return {
    schema_version: 1,
    kind: 'git',
    status: 'clean',
    commit,
    observed_head: commit,
    dirty: false,
    reason: 'clean captured git revision',
    capture: {
      captured_files: capturedFiles,
      matched_head_blobs: capturedFiles,
      modified_in_index_count: 0,
      modified_in_index: [],
      modified_in_index_truncated: false,
      untracked_in_index_count: 0,
      untracked_in_index: [],
      untracked_in_index_truncated: false,
      worktree_dirty_count: 0,
      worktree_dirty_sample: [],
      worktree_dirty_sample_truncated: false,
      head_before: commit,
      head_after: commit,
      head_changed_during_capture: false,
      worktree_changed_during_capture: false,
      source_fingerprint: 'f'.repeat(64),
    },
    ...overrides,
  }
}

function dirtyWorkspaceSource(observedHead: string): Record<string, unknown> {
  return {
    ...cleanWorkspaceSource(observedHead, 2),
    status: 'dirty',
    commit: null,
    dirty: true,
    reason: 'dirty captured git revision',
    capture: {
      ...(cleanWorkspaceSource(observedHead, 2).capture as Record<string, unknown>),
      matched_head_blobs: 1,
      modified_in_index_count: 1,
      modified_in_index: ['src/same.c'],
      worktree_dirty_count: 1,
      worktree_dirty_sample: ['src/same.c'],
    },
  }
}

function workspaceRepository(repo: RepoFixture): Record<string, unknown> {
  const status = repo.revisionStatus ?? 'clean'
  const clean = status === 'clean'
  const source = clean
    ? cleanWorkspaceSource(repo.revision, 2)
    : status === 'dirty'
      ? dirtyWorkspaceSource(repo.revision)
      : {
          schema_version: 1,
          kind: 'unknown',
          status: 'unknown',
          commit: null,
          observed_head: null,
          dirty: null,
          reason: 'unknown fixture',
          capture: { captured_files: 2, source_fingerprint: 'd'.repeat(64) },
        }
  return {
    name: repo.name,
    mount: repo.mount,
    files: 2,
    revision: clean ? repo.revision : 'unknown',
    revision_status: status,
    observed_head: clean || status === 'dirty' ? repo.revision : null,
    dirty: clean ? false : status === 'dirty' ? true : null,
    reason: source.reason,
    revision_override: null,
    source_revision: source,
  }
}

function workspaceBody(
  snapshot: string = SNAPSHOT,
  repos: RepoFixture[] = REPOS,
  overrides: Record<string, unknown> = {},
): Record<string, unknown> {
  return {
    snapshot_id: snapshot,
    generation: snapshot,
    repositories: repos.map(workspaceRepository),
    selection: null,
    source_revision:
      repos.length > 0
        ? cleanWorkspaceSource(repos[0].revision, repos.length * 2)
        : cleanWorkspaceSource(REV_A, 2, { status: 'unknown', kind: 'unknown', dirty: null }),
    runtime_build: {
      version: '0.1.0',
      commit: 'e'.repeat(40),
      dirty: 'false',
      index_format: 22,
    },
    ...overrides,
  }
}

interface MockOptions {
  mountBlameFeature?: boolean
  mountBlameEndpoint?: boolean
  mountHistoryFeature?: boolean
  mountHistoryEndpoint?: boolean
  fileBlameCapability?: boolean
  fileHistoryCapability?: boolean
  workspace?:
    | MockResponse
    | ((url: URL) => MockResponse | Promise<MockResponse>)
  workspaceGate?: Promise<void> | ((url: URL) => Promise<void>)
  workspaceDelayMs?: number | ((url: URL) => number)
  mountBlame?:
    | MockResponse
    | ((url: URL) => MockResponse | Promise<MockResponse>)
  mountBlameGate?: Promise<void> | ((url: URL) => Promise<void>)
  mountBlameDelayMs?: number | ((url: URL) => number)
  singleBlame?:
    | MockResponse
    | ((url: URL) => MockResponse | Promise<MockResponse>)
  singleHistory?:
    | MockResponse
    | ((url: URL) => MockResponse | Promise<MockResponse>)
}

function capabilitiesBody(options: MockOptions): Record<string, unknown> {
  const mountBlameFeature = options.mountBlameFeature ?? true
  const mountBlameEndpoint = options.mountBlameEndpoint ?? true
  const mountHistoryFeature = options.mountHistoryFeature ?? false
  const mountHistoryEndpoint = options.mountHistoryEndpoint ?? false
  const fileBlame = options.fileBlameCapability ?? true
  const fileHistory = options.fileHistoryCapability ?? true
  return {
    snapshot_id: SNAPSHOT,
    endpoints: [
      '/api/v1/capabilities',
      '/api/v1/stats',
      '/api/v1/workspace',
      '/api/v1/file',
      '/api/v1/tree',
      '/api/v1/file/symbols',
      '/api/v1/xref',
      '/api/v1/xref/spans',
      ...(fileBlame ? ['/api/v1/file/blame'] : []),
      ...(fileHistory ? ['/api/v1/file/history', '/api/v1/file/history/pages'] : []),
      ...(mountBlameEndpoint ? ['/api/v1/file/mount-blame'] : []),
      ...(mountHistoryEndpoint ? ['/api/v1/file/mount-history'] : []),
    ],
    limits: {
      tree_page_size_max: 500,
      blame_max_lines: 200,
      blame_max_output_bytes: 262144,
      blame_timeout_ms: 5000,
    },
    features: {
      tree_direct_children_pagination: true,
      workspace_catalog: true,
      file_history: fileHistory,
      file_history_pages: fileHistory,
      file_blame: fileBlame,
      ...(mountBlameFeature ? { mount_file_blame: true } : {}),
      ...(mountHistoryFeature ? { mount_file_history: true } : {}),
    },
  }
}

function ownerForPath(pathValue: string): RepoFixture | null {
  const mounts = [...REPOS].sort((a, b) => b.mount.length - a.mount.length)
  return mounts.find((repo) => pathValue.startsWith(`${repo.mount}/`)) ?? null
}

function defaultFileLines(path: string): string[] {
  // Mirror the server's content.split('\n'): a trailing LF leaves one final
  // empty split entry, while a no-final-LF file ends with a real text entry.
  if (path.endsWith('/empty.c')) return ['']
  if (path.endsWith('/eof.c')) {
    return [`content for ${path}`, 'line two', '']
  }
  if (path.endsWith('/nolf.c')) {
    return [`content for ${path}`, 'last line without LF']
  }
  if (path.endsWith('/cut.c')) {
    return [`content for ${path}`, 'line two', 'line three', 'line four']
  }
  if (path.endsWith('/big.c')) {
    return Array.from(
      { length: 250 },
      (_, index) => `line ${index + 1} content for ${path}`,
    )
  }
  return [
    `content for ${path}`,
    'line two',
    'line three',
    'line four',
    'line five',
  ]
}

function cleanSourceLine(
  lineNumber: number,
  repoRelativePath: string,
  options: { sourcePath?: string; commit?: string; originalLine?: number } = {},
): Record<string, unknown> {
  return {
    line_number: lineNumber,
    commit: options.commit ?? (lineNumber % 2 === 0 ? '2'.repeat(40) : '1'.repeat(40)),
    source_path: options.sourcePath ?? repoRelativePath,
    original_line: options.originalLine ?? lineNumber + 10,
  }
}

function mountBlameResponse(
  url: URL,
  overrides: Record<string, unknown> = {},
): Record<string, unknown> {
  const snapshot = url.searchParams.get('snapshot_id') ?? SNAPSHOT
  const workspacePath = url.searchParams.get('path') ?? ''
  const owner = ownerForPath(workspacePath) ?? REPOS[0]
  const repoRelativePath = workspacePath.startsWith(`${owner.mount}/`)
    ? workspacePath.slice(owner.mount.length + 1)
    : 'src/missing.c'
  const startLine = Number(url.searchParams.get('start_line') ?? '1')
  const endLine = Number(url.searchParams.get('end_line') ?? '1')
  const count = Math.max(0, endLine - startLine + 1)
  const lines = Array.from({ length: count }, (_, index) =>
    cleanSourceLine(startLine + index, repoRelativePath, {
      commit: (startLine + index) % 2 === 0 ? '2'.repeat(40) : '1'.repeat(40),
    }),
  )
  const outputBytes = lines.reduce(
    (total, line) =>
      total +
      String(line.commit).length +
      String(line.original_line).length +
      String(line.line_number).length +
      15,
    0,
  ) + 16
  return {
    snapshot_id: snapshot,
    mount: owner.mount,
    project_name: owner.name,
    recorded_commit: owner.revision,
    workspace_path: workspacePath,
    repo_relative_path: repoRelativePath,
    start_line: startLine,
    end_line: endLine,
    max_lines: 200,
    max_output_bytes: 262144,
    timeout_ms: 5000,
    lines,
    output_bytes: outputBytes,
    complete: true,
    truncated: false,
    shallow: false,
    moves_copies_followed: false,
    attribution_note: ATTRIBUTION_NOTE,
    incomplete_reasons: [],
    ...overrides,
  }
}

interface MockResponse {
  status?: number
  json?: Record<string, unknown>
  body?: string
  contentType?: string
}

function delay(ms: number) {
  if (ms > 0) return new Promise((resolve) => setTimeout(resolve, ms))
  return Promise.resolve()
}

async function fulfillMock(
  route: Route,
  mock: MockResponse | undefined,
  fallbackJson: Record<string, unknown>,
) {
  if (!mock) {
    await route.fulfill({ status: 200, json: fallbackJson })
    return
  }
  const status = mock.status ?? 200
  if (mock.body !== undefined || mock.contentType !== undefined) {
    await route.fulfill({
      status,
      contentType: mock.contentType ?? 'text/plain',
      body: mock.body ?? '',
    })
    return
  }
  await route.fulfill({ status, json: mock.json ?? fallbackJson })
}

async function installMocks(page: Page, options: MockOptions = {}) {
  await page.route('**/api/v1/**', async (route) => {
    const url = new URL(route.request().url())
    const p = url.pathname.replace(/^\/openxref/, '')
    const success = (json: Record<string, unknown>) =>
      route.fulfill({ status: 200, json })
    if (p === '/api/v1/stats') {
      await success({
        snapshot_id: SNAPSHOT,
        generation: SNAPSHOT,
        files: 5,
        symbols: 0,
        refs: 0,
        indexed_files: 5,
      })
      return
    }
    if (p === '/api/v1/capabilities') {
      await success(capabilitiesBody(options))
      return
    }
    if (p === '/api/v1/workspace') {
      const delayMs =
        typeof options.workspaceDelayMs === 'function'
          ? options.workspaceDelayMs(url)
          : options.workspaceDelayMs ?? 0
      await delay(delayMs)
      if (options.workspaceGate) {
        await (typeof options.workspaceGate === 'function'
          ? options.workspaceGate(url)
          : options.workspaceGate)
      }
      const custom =
        typeof options.workspace === 'function'
          ? await options.workspace(url)
          : options.workspace
      await fulfillMock(route, custom, workspaceBody())
      return
    }
    if (p === '/api/v1/tree') {
      const path = url.searchParams.get('path') ?? ''
      const entries = defaultTreeEntries[path] ?? []
      if (url.searchParams.get('limit') !== null) {
        await success({
          snapshot_id: SNAPSHOT,
          entries,
          complete: true,
          next_cursor: null,
        })
      } else {
        await success({ snapshot_id: SNAPSHOT, entries })
      }
      return
    }
    if (p === '/api/v1/file') {
      const path = url.searchParams.get('path') ?? ''
      const pin = url.searchParams.get('snapshot_id') ?? SNAPSHOT
      const start = Number(url.searchParams.get('start_line') ?? '0')
      const requestedEnd = Number(url.searchParams.get('end_line') ?? '5000')
      const all = defaultFileLines(path)
      if (path.endsWith('/cut.c')) {
        // Bounded partial window: loaded lines 1..2 only, total split 4, so
        // the terminal split line 4 is unverified (could be synthetic or real).
        await success({
          snapshot_id: pin,
          path,
          lang: 'c',
          encoding: 'utf-8-lossy',
          start_line: 0,
          end_line: 2,
          total_lines: 4,
          lines: all.slice(0, 2),
        })
        return
      }
      const end = Math.min(start + (requestedEnd - start), all.length)
      const slice = start < all.length ? all.slice(start, end) : []
      await success({
        snapshot_id: pin,
        path,
        lang: 'c',
        encoding: 'utf-8-lossy',
        start_line: start,
        end_line: start + slice.length,
        total_lines: all.length,
        lines: slice,
      })
      return
    }
    if (p === '/api/v1/file/symbols') {
      await success({
        snapshot_id: SNAPSHOT,
        path: url.searchParams.get('path') ?? '',
        symbols: [],
        truncated: false,
      })
      return
    }
    if (p === '/api/v1/xref/spans' || p === '/api/v1/xref') {
      const path = url.searchParams.get('path') ?? ''
      const start = Number(url.searchParams.get('start_line') ?? '0')
      const end = Number(url.searchParams.get('end_line') ?? '2')
      await success({
        snapshot_id: SNAPSHOT,
        path,
        start_line: start,
        end_line: end,
        complete: true,
        truncated: false,
        spans_truncated: false,
        includes_truncated: false,
        includes_skipped_invalid: 0,
        partial_reason: null,
        spans: [],
        status: 'unresolved',
        primary_symbol_id: null,
        targets: [],
        refs_for: null,
        refs_endpoint: '/api/v1/refs',
        via_reference: false,
        candidate_count: 0,
        candidates_truncated: false,
      })
      return
    }
    if (p === '/api/v1/file/blame') {
      const path = url.searchParams.get('path') ?? ''
      const start = Number(url.searchParams.get('start_line') ?? '1')
      const end = Number(url.searchParams.get('end_line') ?? '1')
      const lines = Array.from({ length: end - start + 1 }, (_, index) => ({
        line_number: start + index,
        commit: '1'.repeat(40),
        source_path: path,
        original_line: start + index,
      }))
      const fallback = {
        snapshot_id: SNAPSHOT,
        recorded_commit: '1'.repeat(40),
        path,
        start_line: start,
        end_line: end,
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
          'default git blame semantics for the pinned commit and literal path; no -M/-C move/copy detection; porcelain commit, filename and original line are returned verbatim, so source_path is not normalized to the requested path',
        incomplete_reasons: [],
      }
      const custom =
        typeof options.singleBlame === 'function'
          ? await options.singleBlame(url)
          : options.singleBlame
      await fulfillMock(route, custom, fallback)
      return
    }
    if (
      p === '/api/v1/file/history' ||
      p === '/api/v1/file/history/pages' ||
      p === '/api/v1/file/mount-history'
    ) {
      const path = url.searchParams.get('path') ?? ''
      const pin = url.searchParams.get('snapshot_id') ?? SNAPSHOT
      const fallback = {
        snapshot_id: pin,
        recorded_commit: '1'.repeat(40),
        path,
        limit: 20,
        max_commits_scanned: 256,
        max_output_bytes: 262144,
        entries: [
          {
            commit: '1'.repeat(40),
            parents: [],
            author_name: 'History Author',
            author_email: 'history@example.test',
            author_time: 1700000000,
            committer_time: 1700000000,
            subject: 'single-repo history sentinel',
          },
        ],
        commits_scanned: 1,
        output_bytes: 100,
        complete: true,
        truncated: false,
        shallow: false,
        renames_followed: false,
        rename_boundary_note:
          'file history is for this literal repo-relative path only; renames are not followed, so earlier commits may exist under a different path',
        incomplete_reasons: [],
        ...(p.endsWith('/pages')
          ? {
              page_size: 20,
              has_next: false,
              range_exhausted: true,
              next_page_token: null,
            }
          : {}),
      }
      const custom =
        typeof options.singleHistory === 'function'
          ? await options.singleHistory(url)
          : options.singleHistory
      await fulfillMock(route, custom, fallback)
      return
    }
    if (p === '/api/v1/file/mount-blame') {
      const delayMs =
        typeof options.mountBlameDelayMs === 'function'
          ? options.mountBlameDelayMs(url)
          : options.mountBlameDelayMs ?? 0
      await delay(delayMs)
      if (options.mountBlameGate) {
        await (typeof options.mountBlameGate === 'function'
          ? options.mountBlameGate(url)
          : options.mountBlameGate)
      }
      const custom =
        typeof options.mountBlame === 'function'
          ? await options.mountBlame(url)
          : options.mountBlame
      await fulfillMock(route, custom, mountBlameResponse(url))
      return
    }
    await route.fulfill({
      status: 404,
      json: { error: `unmocked ${p}`, code: 'not_found', retryable: false },
    })
  })
}

interface ApiRequestRecord {
  url: URL
  rawUrl: string
  method: string
  postData: string | null
}

function recordRequests(page: Page): ApiRequestRecord[] {
  const records: ApiRequestRecord[] = []
  page.on('request', (request) => {
    const rawUrl = request.url()
    const url = new URL(rawUrl)
    const p = url.pathname.replace(/^\/openxref/, '')
    if (!p.startsWith('/api/v1/')) return
    records.push({ url, rawUrl, method: request.method(), postData: request.postData() })
  })
  return records
}

function apiPath(record: ApiRequestRecord): string {
  return record.url.pathname.replace(/^\/openxref/, '')
}

function requestsTo(records: ApiRequestRecord[], path: string) {
  return records.filter((record) => apiPath(record) === path)
}

function mountBlameRequests(records: ApiRequestRecord[]) {
  return requestsTo(records, '/api/v1/file/mount-blame')
}

function singleBlameRequests(records: ApiRequestRecord[]) {
  return requestsTo(records, '/api/v1/file/blame')
}

async function openFileView(page: Page, path: string): Promise<string> {
  await page.goto(
    `./?path=${encodeURIComponent(path)}&line=1&snapshot_id=${encodeURIComponent(SNAPSHOT)}`,
  )
  await expect(page.locator('#filebar')).toContainText(path.split('/').pop() ?? path)
  if (!path.endsWith('/empty.c')) {
    await expect(page.locator('.cm-content')).toContainText(`content for ${path}`)
  }
  return page.url()
}

function deferredGate() {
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

test('mount blame renders verified longest-mount identity, bounded default range and exact request contract', async ({
  page,
}) => {
  const requests = recordRequests(page)
  const loadingGate = deferredGate()
  await installMocks(page, {
    mountBlameGate: async () => {
      loadingGate.markStarted()
      await loadingGate.promise
    },
  })
  const path = 'atools/src/same.c'
  const openedUrl = await openFileView(page, path)
  expect(mountBlameRequests(requests)).toHaveLength(0)
  await page.locator('.mount-blame-open').click()

  const panel = page.locator('.mount-blame-panel')
  await expect(panel).toBeVisible()
  await expect(panel).toHaveAttribute('role', 'region')
  await expect(page.getByRole('region', { name: 'Mount file blame' })).toBeVisible()
  await expect(panel.locator('.mount-blame-loading')).toBeVisible()
  await loadingGate.started
  loadingGate.release()
  await expect(panel.locator('.mount-blame-title')).toHaveText('Mount file blame')
  await expect(panel).toHaveAttribute('aria-label', 'Mount file blame')
  await expect(panel.locator('.mount-blame-subject')).toContainText('Mount atools')
  await expect(panel.locator('.mount-blame-subject')).toContainText(
    'project shared/project',
  )
  await expect(panel.locator('.mount-blame-subject')).toContainText(
    `recorded commit ${REV_TOOLS}`,
  )
  await expect(panel.locator('.mount-blame-workspace-path')).toContainText(path)
  await expect(panel.locator('.mount-blame-mount')).toHaveText('Mount: atools')
  await expect(panel.locator('.mount-blame-repo-relative-path')).toHaveText(
    'Repo-relative path: src/same.c',
  )
  await expect(panel.locator('.mount-blame-project')).toHaveText(
    'Project: shared/project',
  )
  await expect(panel.locator('.mount-blame-recorded-commit')).toHaveText(
    `Recorded commit: ${REV_TOOLS}`,
  )
  await expect(panel.locator('.mount-blame-range')).toContainText('blame request lines 1–5')
  await expect(panel.locator('.mount-blame-range')).toContainText('returned 5 lines')
  await expect(panel.locator('.mount-blame-range')).toContainText('max 200')
  await expect(panel.locator('.mount-blame-range')).toContainText(
    'no full-file scan or pagination',
  )
  await expect(panel.locator('.mount-blame-complete')).toContainText(
    'Complete within the returned bounds (5 lines)',
  )
  await expect(panel.locator('.mount-blame-partial')).toHaveCount(0)
  await expect(panel.locator('.mount-blame-note')).toContainText('no -M/-C')
  await expect(panel.locator('.mount-blame-note')).toContainText('source_path')

  const rows = panel.locator('.mount-blame-line')
  await expect(rows).toHaveCount(5)
  for (let index = 0; index < 5; index += 1) {
    const row = rows.nth(index)
    const lineNumber = index + 1
    const expectedCommit = lineNumber % 2 === 0 ? '2'.repeat(40) : '1'.repeat(40)
    await expect(row).toHaveAttribute('data-line-number', String(lineNumber))
    await expect(row).toHaveAttribute('data-commit', expectedCommit)
    await expect(row).toHaveAttribute('data-source-path', 'src/same.c')
    await expect(row).toHaveAttribute(
      'data-original-line',
      String(lineNumber + 10),
    )
    await expect(row.locator('.mount-blame-line-number')).toHaveText(
      String(lineNumber),
    )
    await expect(row.locator('.mount-blame-line-commit')).toHaveText(expectedCommit)
    await expect(row.locator('.mount-blame-line-source')).toHaveText('src/same.c')
    await expect(row.locator('.mount-blame-line-original')).toContainText(
      `original line ${lineNumber + 10}`,
    )
    await expect(row.locator('a, button')).toHaveCount(0)
  }
  await expect(panel.locator('button', { hasText: /load more|next/i })).toHaveCount(0)

  expect(mountBlameRequests(requests)).toHaveLength(1)
  const req = mountBlameRequests(requests)[0]
  expect(req.method).toBe('GET')
  expect(req.postData).toBeNull()
  expect([...req.url.searchParams.keys()].sort()).toEqual([
    'end_line',
    'path',
    'snapshot_id',
    'start_line',
  ])
  expect(req.url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(req.url.searchParams.get('path')).toBe(path)
  expect(req.url.searchParams.get('start_line')).toBe('1')
  expect(req.url.searchParams.get('end_line')).toBe('5')
  for (const forbidden of [
    'mount',
    'repo_relative_path',
    'root',
    'project',
    'commit',
    'revision',
    'origin',
    'limit',
    'max_lines',
    'max_output_bytes',
    'timeout_ms',
    'cursor',
    'offset',
  ]) {
    expect(req.url.searchParams.has(forbidden)).toBe(false)
  }
  expect(singleBlameRequests(requests)).toHaveLength(0)
  expect(requestsTo(requests, '/api/v1/workspace')).toHaveLength(1)
  expect(
    requestsTo(requests, '/api/v1/workspace')[0].url.searchParams.get('snapshot_id'),
  ).toBe(SNAPSHOT)
  expect(page.url()).toBe(openedUrl)
  await expect(page.locator('.cm-content')).toContainText(`content for ${path}`)
  await expect(page.locator('#filebar')).toContainText('same.c')
  await expect(page.locator('.file-permalink')).toBeVisible()

  await page.locator('.mount-blame-close').click()
  await expect(page.locator('.mount-blame-panel')).toHaveCount(0)
  await expect(page.locator('.xref-empty')).toContainText(
    'Cross references appear here',
  )
  await expect(page.locator('.cm-content')).toContainText(`content for ${path}`)
  expect(page.url()).toBe(openedUrl)
})

test('mount blame explicit range selection encodes literal path once and enforces server bounded caps', async ({
  page,
}) => {
  const requests = recordRequests(page)
  await installMocks(page, { mountBlameDelayMs: 20 })
  const specialPath = 'atools/src/中文 空格+%2B.c'
  await openFileView(page, specialPath)
  await page.locator('.mount-blame-open').click()
  await expect(page.locator('.mount-blame-line')).toHaveCount(5)
  expect(mountBlameRequests(requests)).toHaveLength(1)

  const startInput = page.locator('.mount-blame-start')
  const endInput = page.locator('.mount-blame-end')
  await expect(startInput).toHaveValue('1')
  await expect(endInput).toHaveValue('5')
  await startInput.fill('2')
  await endInput.fill('4')
  await page.locator('.mount-blame-submit').click()
  await expect(page.locator('.mount-blame-line')).toHaveCount(3)
  await expect(page.locator('.mount-blame-line').first()).toHaveAttribute(
    'data-line-number',
    '2',
  )
  await expect(page.locator('.mount-blame-range')).toContainText(
    'blame request lines 2–4',
  )
  expect(mountBlameRequests(requests)).toHaveLength(2)
  const req = mountBlameRequests(requests)[1]
  expect([...req.url.searchParams.keys()].sort()).toEqual([
    'end_line',
    'path',
    'snapshot_id',
    'start_line',
  ])
  expect(req.url.searchParams.get('path')).toBe(specialPath)
  expect(req.url.searchParams.get('start_line')).toBe('2')
  expect(req.url.searchParams.get('end_line')).toBe('4')
  // Once encodeURIComponent: literal '+' -> %2B, literal "%2B" -> %252B,
  // Unicode/space encoded once (no double-decode / plus-as-space).
  expect(req.rawUrl).toContain('%E4%B8%AD%E6%96%87%20%E7%A9%BA%E6%A0%BC%2B%252B.c')
  expect(req.rawUrl).not.toContain('%25E4')

  // Invalid local range inputs send no request and show a typed range error.
  for (const [start, end, detail] of [
    ['0', '2', 'out_of_range'],
    ['', '2', 'invalid'],
    ['-1', '2', 'invalid'],
    ['1.5', '2', 'invalid'],
    ['1e1', '2', 'invalid'],
    ['3', '2', 'order'],
    ['1', '6', 'out_of_bounds'],
    ['1', '201', 'too_large'],
  ] as const) {
    await startInput.fill(start)
    await endInput.fill(end)
    await page.locator('.mount-blame-submit').click()
    const error = page.locator('.mount-blame-range-error')
    await expect(error).toBeVisible()
    await expect(error).toHaveAttribute('data-error-code', 'mount_blame_invalid_range')
    await expect(error).toHaveAttribute('data-detail-code', detail)
    expect(mountBlameRequests(requests)).toHaveLength(2)
    await expect(page.locator('.mount-blame-line')).toHaveCount(0)
  }

  // Big file default range is bounded to the loaded window cap (200), not the
  // entire 250-line file; an explicit 200-line range works and >200 is local.
  const bigPath = 'atools/src/big.c'
  await openFileView(page, bigPath)
  await page.locator('.mount-blame-open').click()
  await expect(page.locator('.mount-blame-line')).toHaveCount(200)
  expect(mountBlameRequests(requests)).toHaveLength(3)
  const bigReq = mountBlameRequests(requests)[2]
  expect(bigReq.url.searchParams.get('start_line')).toBe('1')
  expect(bigReq.url.searchParams.get('end_line')).toBe('200')
  await expect(page.locator('.mount-blame-start')).toHaveValue('1')
  await expect(page.locator('.mount-blame-end')).toHaveValue('200')
  await page.locator('.mount-blame-end').fill('201')
  await page.locator('.mount-blame-submit').click()
  await expect(page.locator('.mount-blame-range-error')).toHaveAttribute(
    'data-detail-code',
    'too_large',
  )
  expect(mountBlameRequests(requests)).toHaveLength(3)
  await page.locator('.mount-blame-start').fill('51')
  await page.locator('.mount-blame-end').fill('250')
  // Native form Enter submission works from the keyboard.
  await page.getByLabel('Mount blame start line').waitFor()
  await page.locator('.mount-blame-end').press('Enter')
  await expect(page.locator('.mount-blame-line')).toHaveCount(200)
  await expect(page.locator('.mount-blame-line').first()).toHaveAttribute(
    'data-line-number',
    '51',
  )
  expect(mountBlameRequests(requests)).toHaveLength(4)
  expect(mountBlameRequests(requests)[3].url.searchParams.get('start_line')).toBe('51')
  expect(mountBlameRequests(requests)[3].url.searchParams.get('end_line')).toBe('250')
  await expect(page.locator('.mount-blame-range')).toContainText(
    'blame request lines 51–250',
  )
})

test('mount blame excludes trailing synthetic EOF and unverified terminal split lines with zero requests', async ({
  page,
}) => {
  const requests = recordRequests(page)
  await installMocks(page, { mountBlameDelayMs: 10 })

  // File API split has a trailing empty entry for the final LF: total=3 but
  // only physical Git lines 1..2 exist. Default range stays 1..2.
  await openFileView(page, 'atools/src/eof.c')
  await page.locator('.mount-blame-open').click()
  await expect(page.locator('.mount-blame-line')).toHaveCount(2)
  expect(mountBlameRequests(requests)).toHaveLength(1)
  await expect(page.locator('.mount-blame-range-hint')).toContainText(
    '3 file API split total; verified Git blame physical lines 1–2',
  )
  const startInput = page.locator('.mount-blame-start')
  const endInput = page.locator('.mount-blame-end')
  const error = page.locator('.mount-blame-range-error')
  for (const [start, end] of [
    ['3', '3'],
    ['2', '3'],
  ] as const) {
    await startInput.fill(start)
    await endInput.fill(end)
    await page.locator('.mount-blame-submit').click()
    await expect(error).toBeVisible()
    await expect(error).toHaveAttribute('data-error-code', 'mount_blame_invalid_range')
    await expect(error).toHaveAttribute('data-detail-code', 'out_of_bounds')
    await expect(error).toContainText('verified Git blame physical lines 1–2')
    expect(mountBlameRequests(requests)).toHaveLength(1)
    await expect(page.locator('.mount-blame-line')).toHaveCount(0)
  }
  // Physical final line 2..2 remains a valid explicit range.
  await startInput.fill('2')
  await endInput.fill('2')
  await page.locator('.mount-blame-submit').click()
  await expect(page.locator('.mount-blame-line')).toHaveCount(1)
  await expect(page.locator('.mount-blame-line').first()).toHaveAttribute(
    'data-line-number',
    '2',
  )
  expect(mountBlameRequests(requests)).toHaveLength(2)
  expect(mountBlameRequests(requests)[1].url.searchParams.get('start_line')).toBe('2')
  expect(mountBlameRequests(requests)[1].url.searchParams.get('end_line')).toBe('2')

  // No-final-LF file: the final line is a real physical Git line and allowed.
  await openFileView(page, 'atools/src/nolf.c')
  await page.locator('.mount-blame-open').click()
  await expect(page.locator('.mount-blame-line')).toHaveCount(2)
  expect(mountBlameRequests(requests)).toHaveLength(3)
  await page.locator('.mount-blame-start').fill('2')
  await page.locator('.mount-blame-end').fill('2')
  await page.locator('.mount-blame-submit').click()
  await expect(page.locator('.mount-blame-line')).toHaveCount(1)
  await expect(page.locator('.mount-blame-line').first()).toHaveAttribute(
    'data-line-number',
    '2',
  )
  expect(mountBlameRequests(requests)).toHaveLength(4)
  expect(mountBlameRequests(requests)[3].url.searchParams.get('start_line')).toBe('2')
  expect(mountBlameRequests(requests)[3].url.searchParams.get('end_line')).toBe('2')

  // Unloaded terminal window: split total=4, loaded 1..2. Only proven physical
  // lines 1..3 are selectable; line 4 is not guessed either way and sends zero
  // requests when selected.
  await openFileView(page, 'atools/src/cut.c')
  await page.locator('.mount-blame-open').click()
  await expect(page.locator('.mount-blame-line')).toHaveCount(2)
  expect(mountBlameRequests(requests)).toHaveLength(5)
  await expect(page.locator('.mount-blame-range-hint')).toContainText(
    '4 file API split total; verified Git blame physical lines 1–3; file API line 4 is unverified',
  )
  for (const [start, end] of [
    ['4', '4'],
    ['2', '4'],
  ] as const) {
    await page.locator('.mount-blame-start').fill(start)
    await page.locator('.mount-blame-end').fill(end)
    await page.locator('.mount-blame-submit').click()
    await expect(page.locator('.mount-blame-range-error')).toHaveAttribute(
      'data-detail-code',
      'out_of_bounds',
    )
    expect(mountBlameRequests(requests)).toHaveLength(5)
    await expect(page.locator('.mount-blame-line')).toHaveCount(0)
  }
  // Proven non-terminal line 3 (even beyond the loaded 1..2 editor window)
  // remains selectable; no terminal guess is made.
  await page.locator('.mount-blame-start').fill('3')
  await page.locator('.mount-blame-end').fill('3')
  await page.locator('.mount-blame-submit').click()
  await expect(page.locator('.mount-blame-line')).toHaveCount(1)
  await expect(page.locator('.mount-blame-line').first()).toHaveAttribute(
    'data-line-number',
    '3',
  )
  expect(mountBlameRequests(requests)).toHaveLength(6)
  expect(mountBlameRequests(requests)[5].url.searchParams.get('start_line')).toBe('3')
  expect(mountBlameRequests(requests)[5].url.searchParams.get('end_line')).toBe('3')
})

test('mount blame capability and provenance gates fail closed with specific states and zero requests', async ({
  page,
}) => {
  const requests = recordRequests(page)
  await installMocks(page, {
    mountBlameFeature: false,
    mountBlameEndpoint: false,
    mountHistoryFeature: true,
    mountHistoryEndpoint: true,
  })
  await openFileView(page, 'atools/src/same.c')
  await page.locator('.mount-blame-open').click()
  const notConfigured = page.locator('.mount-blame-not-configured')
  await expect(notConfigured).toBeVisible()
  await expect(notConfigured).toHaveAttribute(
    'data-error-kind',
    'authorization_not_configured',
  )
  await expect(notConfigured).toHaveAttribute(
    'data-error-code',
    'mount_file_blame_not_configured',
  )
  await expect(notConfigured).toContainText('authorization is not configured')
  await expect(notConfigured).toContainText('no fallback to single-repository')
  expect(mountBlameRequests(requests)).toHaveLength(0)
  expect(singleBlameRequests(requests)).toHaveLength(0)
  // Capability gating happens before workspace catalog discovery.
  expect(requestsTo(requests, '/api/v1/workspace')).toHaveLength(0)
  await expect(page.locator('.cm-content')).toContainText(
    'content for atools/src/same.c',
  )

  // Feature advertised without endpoint is also not configured.
  await page.unroute('**/api/v1/**')
  await installMocks(page, { mountBlameFeature: true, mountBlameEndpoint: false })
  const requests2 = recordRequests(page)
  await openFileView(page, 'atools/src/same.c')
  await page.locator('.mount-blame-open').click()
  const notConfigured2 = page.locator('.mount-blame-not-configured')
  await expect(notConfigured2).toBeVisible()
  await expect(notConfigured2).toContainText('endpoints_missing_mount_blame')
  expect(mountBlameRequests(requests2)).toHaveLength(0)
  expect(singleBlameRequests(requests2)).toHaveLength(0)

  // History-only catalog/capability never unlocks blame; blame-only works
  // without mount_file_history capability.
  await page.unroute('**/api/v1/**')
  await installMocks(page, {
    mountBlameFeature: true,
    mountBlameEndpoint: true,
    mountHistoryFeature: false,
    mountHistoryEndpoint: false,
  })
  const requests3 = recordRequests(page)
  await openFileView(page, 'atools/src/same.c')
  await page.locator('.mount-blame-open').click()
  await expect(page.locator('.mount-blame-line')).toHaveCount(5)
  expect(mountBlameRequests(requests3)).toHaveLength(1)

  // Workspace provenance / catalog / ownership / project / dirty gates all
  // fail before any mount-blame or single-blame request.
  let workspaceMode:
    | 'wrong-pin'
    | 'malformed'
    | 'dirty'
    | 'single-repo'
    | 'no-owner'
    | 'absolute-project'
    | 'missing-project'
    | 'unknown-commit'
    | 'overlap'
    | 'duplicate-mount'
    | 'unsupported' = 'wrong-pin'
  await page.unroute('**/api/v1/**')
  await installMocks(page, {
    workspace: () => {
      if (workspaceMode === 'wrong-pin') {
        return {
          json: workspaceBody('other-snapshot', REPOS, {
            generation: 'other-snapshot',
          }),
        }
      }
      if (workspaceMode === 'malformed') {
        return {
          json: workspaceBody(SNAPSHOT, REPOS, {
            repositories: [{ name: 'shared/project', mount: 'a//tools', files: 1 }],
          }),
        }
      }
      if (workspaceMode === 'dirty') {
        return {
          json: workspaceBody(SNAPSHOT, [
            {
              name: 'shared/project',
              mount: 'atools',
              revision: REV_TOOLS,
              revisionStatus: 'dirty',
            },
          ]),
        }
      }
      if (workspaceMode === 'single-repo') {
        return { json: workspaceBody(SNAPSHOT, []) }
      }
      if (workspaceMode === 'unknown-commit') {
        return {
          json: workspaceBody(SNAPSHOT, [
            {
              name: 'shared/project',
              mount: 'atools',
              revision: REV_TOOLS,
              revisionStatus: 'unknown',
            },
          ]),
        }
      }
      if (workspaceMode === 'absolute-project' || workspaceMode === 'missing-project') {
        return {
          json: workspaceBody(SNAPSHOT, [
            {
              name: workspaceMode === 'absolute-project' ? '/abs/root' : '',
              mount: 'atools',
              revision: REV_TOOLS,
            },
          ]),
        }
      }
      if (workspaceMode === 'overlap') {
        return {
          json: workspaceBody(SNAPSHOT, [
            {
              name: 'shared/project',
              mount: 'a/tools',
              revision: REV_A,
            },
            {
              name: 'shared/project',
              mount: 'a/tools/nested',
              revision: REV_TOOLS,
            },
          ]),
        }
      }
      if (workspaceMode === 'duplicate-mount') {
        return {
          json: workspaceBody(SNAPSHOT, [
            {
              name: 'shared/project',
              mount: 'a/tools',
              revision: REV_A,
            },
            {
              name: 'shared/project',
              mount: 'a/tools',
              revision: REV_TOOLS,
            },
          ]),
        }
      }
      if (workspaceMode === 'unsupported') {
        return {
          status: 404,
          json: {
            error: 'workspace endpoint is not supported',
            code: 'not_found',
            retryable: false,
          },
        }
      }
      return { json: workspaceBody() }
    },
  })
  const cases: Array<{
    mode: typeof workspaceMode
    detail: string
    path: string
  }> = [
    { mode: 'wrong-pin', detail: 'workspace_catalog_unverified', path: 'atools/src/same.c' },
    { mode: 'malformed', detail: 'workspace_catalog_unverified', path: 'atools/src/same.c' },
    { mode: 'dirty', detail: 'catalog_commit_unconfirmed', path: 'atools/src/same.c' },
    { mode: 'unknown-commit', detail: 'catalog_commit_unconfirmed', path: 'atools/src/same.c' },
    { mode: 'single-repo', detail: 'workspace_not_mounted', path: 'src/single.c' },
    { mode: 'no-owner', detail: 'no_mount_owner', path: 'loose/src/not-owned.c' },
    { mode: 'absolute-project', detail: 'mount_project_unconfirmed', path: 'atools/src/same.c' },
    { mode: 'missing-project', detail: 'mount_project_unconfirmed', path: 'atools/src/same.c' },
    {
      mode: 'overlap',
      detail: 'ambiguous_mount_ownership',
      path: 'a/tools/nested/src/same.c',
    },
    {
      mode: 'duplicate-mount',
      detail: 'workspace_catalog_unverified',
      path: 'atools/src/same.c',
    },
    {
      mode: 'unsupported',
      detail: 'workspace_catalog_unverified',
      path: 'atools/src/same.c',
    },
  ]
  for (const c of cases) {
    workspaceMode = c.mode
    await openFileView(page, c.path)
    const beforeBlame = mountBlameRequests(requests).length
    const beforeSingle = singleBlameRequests(requests).length
    await page.locator('.mount-blame-open').click()
    const error = page.locator('.mount-blame-provenance-unavailable')
    await expect(error, c.mode).toBeVisible()
    await expect(error, c.mode).toHaveAttribute(
      'data-error-kind',
      'provenance_unconfirmed',
    )
    await expect(error, c.mode).toHaveAttribute(
      'data-error-code',
      'mount_blame_provenance_unconfirmed',
    )
    await expect(error, c.mode).toHaveAttribute('data-detail-code', c.detail)
    await expect(error, c.mode).toContainText('no fallback to single-repository')
    expect(mountBlameRequests(requests)).toHaveLength(beforeBlame)
    expect(singleBlameRequests(requests)).toHaveLength(beforeSingle)
    await expect(page.locator('.mount-blame-line')).toHaveCount(0)
    await expect(page.locator('.cm-content')).toContainText(`content for ${c.path}`)
  }
})

test('mount blame renders partial/shallow/truncated and rename evidence without claiming complete', async ({
  page,
}) => {
  await installMocks(page, {
    mountBlame: (url) => {
      const path = url.searchParams.get('path') ?? ''
      const base = mountBlameResponse(url)
      if (path.endsWith('/partial.c')) {
        const lines = [
          cleanSourceLine(1, 'src/old name.c', {
            sourcePath: 'src/old name.c',
            commit: '3'.repeat(40),
          }),
          cleanSourceLine(2, 'src/old name.c', {
            sourcePath: 'src/old name.c',
            commit: '3'.repeat(40),
          }),
        ]
        return {
          json: {
            ...base,
            lines,
            output_bytes: 262144,
            complete: false,
            truncated: true,
            shallow: true,
            incomplete_reasons: [
              'output_byte_limit_reached',
              'shallow_repository',
            ],
          },
        }
      }
      if (path.endsWith('/rename.c')) {
        const lines = [
          cleanSourceLine(1, 'src/new name.c', {
            sourcePath: 'src/old name.c',
            originalLine: 7,
            commit: '4'.repeat(40),
          }),
          cleanSourceLine(2, 'src/new name.c', {
            sourcePath: 'src/new name.c',
            originalLine: 2,
            commit: '5'.repeat(40),
          }),
        ]
        return { json: { ...base, lines } }
      }
      return { json: base }
    },
  })
  const requests = recordRequests(page)
  await openFileView(page, 'atools/src/partial.c')
  await page.locator('.mount-blame-open').click()
  const partial = page.locator('.mount-blame-partial')
  await expect(partial).toBeVisible()
  await expect(partial).toHaveAttribute('data-complete', 'false')
  await expect(partial).toHaveAttribute('data-truncated', 'true')
  await expect(partial).toHaveAttribute('data-shallow', 'true')
  await expect(partial).toHaveAttribute(
    'data-incomplete-reasons',
    'output_byte_limit_reached,shallow_repository',
  )
  await expect(partial.locator('.mount-blame-partial-cap')).toContainText(
    'output/time cap',
  )
  await expect(partial.locator('.mount-blame-partial-cap')).toContainText(
    'not complete',
  )
  await expect(partial.locator('.mount-blame-partial-shallow')).toContainText(
    'shallow clone',
  )
  await expect(page.locator('.mount-blame-complete')).toHaveCount(0)
  await expect(page.locator('.mount-blame-line')).toHaveCount(2)
  await expect(page.locator('.mount-blame-rename-note')).toContainText(
    'src/old name.c',
  )
  await expect(page.locator('.mount-blame-line-source').first()).toHaveText(
    'src/old name.c',
  )
  await expect(page.locator('.mount-blame-line-source').first()).not.toContainText(
    'atools/',
  )
  expect(singleBlameRequests(requests)).toHaveLength(0)

  // Shallow-only is incomplete but not truncated/capped.
  await page.unroute('**/api/v1/**')
  await installMocks(page, {
    mountBlame: (url) => ({
      json: {
        ...mountBlameResponse(url),
        complete: false,
        truncated: false,
        shallow: true,
        incomplete_reasons: ['shallow_repository'],
      },
    }),
  })
  await openFileView(page, 'atools/src/other.c')
  await page.locator('.mount-blame-open').click()
  const shallow = page.locator('.mount-blame-partial')
  await expect(shallow).toBeVisible()
  await expect(shallow).toHaveAttribute('data-truncated', 'false')
  await expect(shallow).toHaveAttribute('data-shallow', 'true')
  await expect(shallow.locator('.mount-blame-partial-cap')).toHaveCount(0)
  await expect(shallow.locator('.mount-blame-partial-shallow')).toBeVisible()
  await expect(page.locator('.mount-blame-complete')).toHaveCount(0)

  // Empty truncated prefix is distinct from a complete empty result.
  await page.unroute('**/api/v1/**')
  await installMocks(page, {
    mountBlame: (url) => ({
      json: {
        ...mountBlameResponse(url),
        lines: [],
        output_bytes: 0,
        complete: false,
        truncated: true,
        shallow: false,
        incomplete_reasons: ['timeout_reached'],
      },
    }),
  })
  await openFileView(page, 'atools/src/partial.c')
  await page.locator('.mount-blame-open').click()
  await expect(page.locator('.mount-blame-empty-partial')).toContainText(
    'not a complete',
  )
  await expect(page.locator('.mount-blame-empty')).toHaveCount(0)
  await expect(page.locator('.mount-blame-complete')).toHaveCount(0)

  // Rename: raw porcelain source_path preserved verbatim; no fabricated
  // workspace path, permalink or link/button in rows.
  await page.unroute('**/api/v1/**')
  await installMocks(page, {
    mountBlame: (url) => ({
      json: {
        ...mountBlameResponse(url),
        lines: [
          cleanSourceLine(1, 'src/new name.c', {
            sourcePath: 'src/old name.c',
            originalLine: 7,
            commit: '4'.repeat(40),
          }),
          cleanSourceLine(2, 'src/new name.c', {
            sourcePath: 'src/new name.c',
            originalLine: 2,
            commit: '5'.repeat(40),
          }),
          ...Array.from({ length: 3 }, (_, index) =>
            cleanSourceLine(index + 3, 'src/new name.c', { originalLine: index + 3 }),
          ),
        ],
        output_bytes: 512,
      },
    }),
  })
  await openFileView(page, 'a/src/rename.c')
  await page.locator('.mount-blame-open').click()
  const rows = page.locator('.mount-blame-line')
  await expect(rows).toHaveCount(5)
  await expect(rows.nth(0)).toHaveAttribute('data-source-path', 'src/old name.c')
  await expect(rows.nth(0).locator('.mount-blame-line-source')).toHaveText(
    'src/old name.c',
  )
  await expect(rows.nth(0).locator('.mount-blame-line-commit')).toHaveText(
    '4'.repeat(40),
  )
  await expect(rows.nth(0).locator('.mount-blame-line-original')).toContainText(
    'original line 7',
  )
  await expect(rows.nth(0).locator('a, button')).toHaveCount(0)
  await expect(rows.nth(1).locator('.mount-blame-line-source')).toHaveText(
    'src/new name.c',
  )
  await expect(page.locator('.mount-blame-rename-note')).toBeVisible()
})

test('mount blame distinguishes HTML fallback and typed 409/404/500/503 errors without fallback', async ({
  page,
}) => {
  await installMocks(page, {
    mountBlame: (url) => {
      const path = url.searchParams.get('path') ?? ''
      if (path.endsWith('html.c')) {
        return {
          status: 200,
          contentType: 'text/html; charset=utf-8',
          body: '<!doctype html><html><title>SPA fallback</title></html>',
        }
      }
      if (path.endsWith('typed.c')) {
        return {
          status: 409,
          json: {
            error: 'snapshot pin does not match the loaded fixed snapshot',
            code: 'snapshot_mismatch',
            retryable: false,
          },
        }
      }
      if (path.endsWith('same.c')) {
        return {
          status: 409,
          json: {
            error: 'captured mount has no caller-authorized local Git root',
            code: 'mount_file_authorization_unavailable',
            retryable: false,
          },
        }
      }
      if (path.endsWith('partial.c')) {
        return {
          status: 404,
          json: {
            error: 'workspace path was not captured in this fixed snapshot',
            code: 'mount_file_uncaptured',
            retryable: false,
          },
        }
      }
      return {
        status: 500,
        json: { error: 'internal sanitized failure', code: 'internal', retryable: false },
      }
    },
  })
  const requests = recordRequests(page)
  const cases: Array<{
    path: string
    selector: string
    kind: string
    code: string
    status?: string
    extraClass?: RegExp
  }> = [
    {
      path: 'atools/src/html.c',
      selector: '.mount-blame-html-fallback',
      kind: 'html_fallback',
      code: 'mount_blame_html_fallback',
      status: '200',
    },
    {
      path: 'atools/src/typed.c',
      selector: '.mount-blame-typed-error',
      kind: 'typed_error',
      code: 'snapshot_mismatch',
      status: '409',
      extraClass: /mount-blame-snapshot-mismatch/,
    },
    {
      path: 'atools/src/same.c',
      selector: '.mount-blame-typed-error',
      kind: 'typed_error',
      code: 'mount_file_authorization_unavailable',
      status: '409',
    },
    {
      path: 'atools/src/partial.c',
      selector: '.mount-blame-typed-error',
      kind: 'typed_error',
      code: 'mount_file_uncaptured',
      status: '404',
    },
    {
      path: 'atools/src/other.c',
      selector: '.mount-blame-typed-error',
      kind: 'typed_error',
      code: 'internal',
      status: '500',
    },
  ]
  for (const c of cases) {
    await openFileView(page, c.path)
    const beforeBlame = mountBlameRequests(requests).length
    const beforeSingle = singleBlameRequests(requests).length
    await page.locator('.mount-blame-open').click()
    const error = page.locator(c.selector)
    await expect(error, c.code).toBeVisible()
    await expect(error, c.code).toHaveAttribute('data-error-kind', c.kind)
    await expect(error, c.code).toHaveAttribute('data-error-code', c.code)
    if (c.status) {
      await expect(error, c.code).toHaveAttribute('data-http-status', c.status)
    }
    if (c.extraClass) {
      await expect(error, c.code).toHaveClass(c.extraClass)
    }
    await expect(error, c.code).toContainText('no fallback to')
    await expect(page.locator('.mount-blame-line')).toHaveCount(0)
    await expect(page.locator('.mount-blame-complete')).toHaveCount(0)
    await expect(page.locator('.mount-blame-partial')).toHaveCount(0)
    expect(mountBlameRequests(requests)).toHaveLength(beforeBlame + 1)
    expect(singleBlameRequests(requests)).toHaveLength(beforeSingle)
    await expect(page.locator('.cm-content')).toContainText(`content for ${c.path}`)
  }
})

test('mount blame rejects malformed or mismatched 200 responses before display', async ({
  page,
}) => {
  await installMocks(page, {
    mountBlame: (url) => {
      const path = url.searchParams.get('path') ?? ''
      const base = mountBlameResponse(url)
      const mutate: Record<string, () => Record<string, unknown>> = {
        'src/mismatch-pin.c': () => ({ ...base, snapshot_id: 'other-snapshot' }),
        'src/mismatch-mount.c': () => ({
          ...base,
          mount: 'a',
          recorded_commit: REV_A,
        }),
        'src/mismatch-project.c': () => ({ ...base, project_name: 'other/project' }),
        'src/mismatch-commit.c': () => ({ ...base, recorded_commit: REV_A }),
        'src/mismatch-workspace.c': () => ({
          ...base,
          workspace_path: 'atools/src/other.c',
        }),
        'src/mismatch-repo.c': () => ({ ...base, repo_relative_path: 'src/other.c' }),
        'src/mismatch-range.c': () => ({ ...base, start_line: 2 }),
        'src/bad-budget.c': () => ({ ...base, max_lines: 100 }),
        'src/bad-lines.c': () => ({
          ...base,
          lines: [{ ...(base.lines as Array<Record<string, unknown>>)[0], line_number: 2 }],
        }),
        'src/bad-commit.c': () => ({
          ...base,
          lines: [
            {
              ...(base.lines as Array<Record<string, unknown>>)[0],
              commit: 'ABC',
            },
          ],
        }),
        'src/bad-output.c': () => ({ ...base, output_bytes: 1 }),
        'src/bad-flags.c': () => ({
          ...base,
          complete: true,
          truncated: true,
          incomplete_reasons: ['output_byte_limit_reached'],
        }),
        'src/bad-shallow.c': () => ({
          ...base,
          shallow: true,
          complete: true,
          incomplete_reasons: [],
        }),
        'src/bad-note.c': () => ({ ...base, attribution_note: 'invented note' }),
        'src/bad-extra.c': () => ({ ...base, extra: 1 }),
        'src/bad-missing.c': () => {
          const body = { ...base }
          delete body.recorded_commit
          return body
        },
      }
      if (path.endsWith('/src/mismatch-pin.c') || path.endsWith('/src/mismatch-mount.c') || path.endsWith('/src/mismatch-project.c') || path.endsWith('/src/mismatch-commit.c') || path.endsWith('/src/mismatch-workspace.c') || path.endsWith('/src/mismatch-repo.c') || path.endsWith('/src/mismatch-range.c') || path.endsWith('/src/bad-budget.c') || path.endsWith('/src/bad-lines.c') || path.endsWith('/src/bad-commit.c') || path.endsWith('/src/bad-output.c') || path.endsWith('/src/bad-flags.c') || path.endsWith('/src/bad-shallow.c') || path.endsWith('/src/bad-note.c') || path.endsWith('/src/bad-extra.c') || path.endsWith('/src/bad-missing.c')) {
        const key = Object.keys(mutate).find((name) => path.endsWith(`/${name}`))
        return { json: mutate[key!]() }
      }
      return { json: base }
    },
  })
  const files: Array<[string, string]> = [
    ['src/mismatch-pin.c', 'snapshot_id_mismatch'],
    ['src/mismatch-mount.c', 'mount_mismatch'],
    ['src/mismatch-project.c', 'project_name_mismatch'],
    ['src/mismatch-commit.c', 'recorded_commit_mismatch'],
    ['src/mismatch-workspace.c', 'workspace_path_mismatch'],
    ['src/mismatch-repo.c', 'repo_relative_path_mismatch'],
    ['src/mismatch-range.c', 'range_mismatch'],
    ['src/bad-budget.c', 'budget_invalid'],
    ['src/bad-lines.c', 'lines_invalid'],
    ['src/bad-commit.c', 'lines_invalid'],
    ['src/bad-output.c', 'output_bytes_invalid'],
    ['src/bad-flags.c', 'flags_invalid'],
    ['src/bad-shallow.c', 'flags_invalid'],
    ['src/bad-note.c', 'flags_invalid'],
    ['src/bad-extra.c', 'malformed_success'],
    ['src/bad-missing.c', 'malformed_success'],
  ]
  for (const [file, detail] of files) {
    const path = `atools/${file}`
    await openFileView(page, path)
    const before = singleBlameRequests(
      recordRequests(page),
    ).length
    await page.locator('.mount-blame-open').click()
    const error = page.locator('.mount-blame-provenance-unavailable')
    await expect(error, detail).toBeVisible()
    await expect(error, detail).toHaveAttribute('data-error-kind', 'provenance_unconfirmed')
    await expect(error, detail).toHaveAttribute(
      'data-error-code',
      'mount_blame_provenance_unconfirmed',
    )
    await expect(error, detail).toHaveAttribute('data-detail-code', detail)
    await expect(page.locator('.mount-blame-line')).toHaveCount(0)
    await expect(page.locator('.mount-blame-complete')).toHaveCount(0)
    expect(singleBlameRequests(recordRequests(page)).length).toBe(before)
    await expect(page.locator('.cm-content')).toContainText(`content for ${path}`)
  }
})

test('mount blame drops late responses across file switch, close, Back/Forward, range change and duplicate clicks', async ({
  page,
}) => {
  const requests = recordRequests(page)
  const gates = new Map<string, ReturnType<typeof deferredGate>>()
  let holdPath: string | null = null
  let holdRange: string | null = null
  const workspaceGate = deferredGate()
  let holdWorkspace = false
  await installMocks(page, {
    workspaceGate: async () => {
      if (holdWorkspace) await workspaceGate.promise
    },
    mountBlame: async (url) => {
      const path = url.searchParams.get('path') ?? ''
      const range = `${url.searchParams.get('start_line')}-${url.searchParams.get('end_line')}`
      const gate =
        holdPath === path && (holdRange === null || holdRange === range)
          ? gates.get(`${path}:${range}`) ?? gates.get(path)
          : undefined
      if (gate) {
        gate.markStarted()
        await gate.promise
      }
      return { json: mountBlameResponse(url) }
    },
  })

  // 1) Delay A, navigate to B via normal directory/file UI; late A must not
  // render or overwrite B. Duplicate open click sends only one request.
  const pathA = 'atools/src/same.c'
  const pathB = 'atools/src/other.c'
  await openFileView(page, pathA)
  const gateA = deferredGate()
  gates.set(pathA, gateA)
  holdPath = pathA
  await page.locator('.mount-blame-open').click()
  await expect(page.locator('.mount-blame-loading')).toBeVisible()
  await gateA.started
  await page.locator('.mount-blame-open').click()
  expect(mountBlameRequests(requests)).toHaveLength(1)
  await page.locator('#filebar .file-link', { hasText: 'src' }).click()
  await expect(page.locator('.dir-row', { hasText: 'other.c' })).toBeVisible()
  await page.locator('.dir-row', { hasText: 'other.c' }).click()
  await expect(page.locator('#filebar')).toContainText('other.c')
  await expect(page.locator('.cm-content')).toContainText(`content for ${pathB}`)
  const urlB = page.url()
  gateA.release()
  await page.waitForTimeout(120)
  await expect(page.locator('.mount-blame-panel')).toHaveCount(0)
  await expect(page.locator('.mount-blame-line')).toHaveCount(0)
  expect(page.url()).toBe(urlB)
  await expect(page.locator('.cm-content')).toContainText(`content for ${pathB}`)
  expect(mountBlameRequests(requests)).toHaveLength(1)

  // 2) Back twice to A and open again: fresh request succeeds.
  holdPath = null
  await page.goBack()
  await expect(page.locator('.dir-row', { hasText: 'other.c' })).toBeVisible()
  await page.goBack()
  await expect(page.locator('#filebar')).toContainText('same.c')
  await openFileView(page, pathA)
  await page.locator('.mount-blame-open').click()
  await expect(page.locator('.mount-blame-line')).toHaveCount(5)
  const freshUrl = page.url()
  expect(mountBlameRequests(requests)).toHaveLength(2)

  // 3) Close a pending panel; late response must not revive it.
  await page.locator('.mount-blame-close').click()
  await expect(page.locator('.mount-blame-panel')).toHaveCount(0)
  const gateClose = deferredGate()
  gates.set(pathA, gateClose)
  holdPath = pathA
  await page.locator('.mount-blame-open').click()
  await expect(page.locator('.mount-blame-loading')).toBeVisible()
  await gateClose.started
  await page.locator('.mount-blame-close').click()
  await expect(page.locator('.mount-blame-panel')).toHaveCount(0)
  gateClose.release()
  await page.waitForTimeout(120)
  await expect(page.locator('.mount-blame-panel')).toHaveCount(0)
  await expect(page.locator('.mount-blame-line')).toHaveCount(0)
  await expect(page.locator('.xref-empty')).toContainText('Cross references appear here')
  expect(mountBlameRequests(requests)).toHaveLength(3)

  // 4) Stale workspace discovery: navigate away before catalog resolves; no
  // mount-blame request for the old path is ever issued.
  holdPath = null
  holdWorkspace = true
  await openFileView(page, pathA)
  const beforeStaleWorkspace = mountBlameRequests(requests).length
  await page.locator('.mount-blame-open').click()
  await expect(page.locator('.mount-blame-loading')).toBeVisible()
  await page.locator('#filebar .file-link', { hasText: 'src' }).click()
  await expect(page.locator('.dir-row', { hasText: 'other.c' })).toBeVisible()
  await page.locator('.dir-row', { hasText: 'other.c' }).click()
  await expect(page.locator('#filebar')).toContainText('other.c')
  await expect(page.locator('.cm-content')).toContainText(`content for ${pathB}`)
  workspaceGate.release()
  await page.waitForTimeout(120)
  await expect(page.locator('.mount-blame-panel')).toHaveCount(0)
  expect(mountBlameRequests(requests)).toHaveLength(beforeStaleWorkspace)

  // 5) Same file range race: delay range 2..4, submit 1..3, then release old.
  await page.unroute('**/api/v1/**')
  holdWorkspace = false
  const rangeGates = new Map<string, ReturnType<typeof deferredGate>>()
  await installMocks(page, {
    mountBlame: async (url) => {
      const range = `${url.searchParams.get('start_line')}-${url.searchParams.get('end_line')}`
      const gate = rangeGates.get(range)
      if (gate) {
        gate.markStarted()
        await gate.promise
      }
      return { json: mountBlameResponse(url) }
    },
  })
  const rangeRequests = recordRequests(page)
  await openFileView(page, 'atools/src/same.c')
  const gate24 = deferredGate()
  rangeGates.set('2-4', gate24)
  await page.locator('.mount-blame-open').click()
  await expect(page.locator('.mount-blame-line')).toHaveCount(5)
  await page.locator('.mount-blame-start').fill('2')
  await page.locator('.mount-blame-end').fill('4')
  await page.locator('.mount-blame-submit').click()
  await expect(page.locator('.mount-blame-loading')).toBeVisible()
  await gate24.started
  await page.locator('.mount-blame-start').fill('1')
  await page.locator('.mount-blame-end').fill('3')
  await page.locator('.mount-blame-submit').click()
  await expect(page.locator('.mount-blame-line')).toHaveCount(3)
  await expect(page.locator('.mount-blame-line').first()).toHaveAttribute(
    'data-line-number',
    '1',
  )
  gate24.release()
  await page.waitForTimeout(120)
  await expect(page.locator('.mount-blame-line')).toHaveCount(3)
  await expect(page.locator('.mount-blame-line').first()).toHaveAttribute(
    'data-line-number',
    '1',
  )
  await expect(page.locator('.mount-blame-range')).toContainText(
    'blame request lines 1–3',
  )
  expect(mountBlameRequests(rangeRequests)).toHaveLength(3)
  expect(page.url()).toBe(freshUrl)
})

test('single-repo File blame and File history remain unchanged and mount blame panels are mutually exclusive', async ({
  page,
}) => {
  const requests = recordRequests(page)
  await installMocks(page)
  const path = 'atools/src/same.c'
  const openedUrl = await openFileView(page, path)

  // Existing single-repo File blame still calls /api/v1/file/blame only.
  await page.locator('.file-blame-open').click()
  await expect(page.locator('.file-blame-panel')).toBeVisible()
  await expect(page.locator('.file-blame-line')).toHaveCount(5)
  expect(singleBlameRequests(requests)).toHaveLength(1)
  expect(mountBlameRequests(requests)).toHaveLength(0)
  expect(page.url()).toBe(openedUrl)

  // Mount blame replaces and mutually excludes single blame; no request to
  // /api/v1/file/blame is made for mount blame.
  await page.locator('.mount-blame-open').click()
  await expect(page.locator('.mount-blame-panel')).toBeVisible()
  await expect(page.locator('.file-blame-panel')).toHaveCount(0)
  await expect(page.locator('.mount-blame-line')).toHaveCount(5)
  expect(singleBlameRequests(requests)).toHaveLength(1)
  expect(mountBlameRequests(requests)).toHaveLength(1)

  // Opening single blame again closes mount blame.
  await page.locator('.file-blame-open').click()
  await expect(page.locator('.file-blame-panel')).toBeVisible()
  await expect(page.locator('.mount-blame-panel')).toHaveCount(0)
  expect(singleBlameRequests(requests)).toHaveLength(2)
  expect(mountBlameRequests(requests)).toHaveLength(1)

  // Existing File history remains on single-repo route and is never used as
  // mount-blame fallback.
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-panel .file-history-entry')).toHaveCount(1)
  await expect(page.locator('.file-history-panel .file-history-entry')).toContainText(
    'single-repo history sentinel',
  )
  expect(
    requestsTo(requests, '/api/v1/file/history').length +
      requestsTo(requests, '/api/v1/file/history/pages').length,
  ).toBe(1)
  expect(requestsTo(requests, '/api/v1/file/mount-history')).toHaveLength(0)
  expect(page.url()).toBe(openedUrl)
  await expect(page.locator('.cm-content')).toContainText(`content for ${path}`)
  await expect(page.locator('#filebar')).toContainText('same.c')
})

test('mount blame capability-off and invalid initial loaded range send no requests and keep file readable', async ({
  page,
}) => {
  const requests = recordRequests(page)
  await installMocks(page, { mountBlameFeature: false, mountBlameEndpoint: false })
  await openFileView(page, 'a/src/empty.c')
  await page.locator('.mount-blame-open').click()
  await expect(page.locator('.mount-blame-not-configured')).toBeVisible()
  expect(mountBlameRequests(requests)).toHaveLength(0)
  expect(singleBlameRequests(requests)).toHaveLength(0)
  expect(requestsTo(requests, '/api/v1/workspace')).toHaveLength(0)
  await expect(page.locator('#filebar')).toContainText('empty.c')

  await page.unroute('**/api/v1/**')
  await installMocks(page)
  await openFileView(page, 'a/src/empty.c')
  await page.locator('.mount-blame-open').click()
  const error = page.locator('.mount-blame-range-error')
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-error-code', 'mount_blame_invalid_range')
  expect(mountBlameRequests(requests)).toHaveLength(0)
  expect(singleBlameRequests(requests)).toHaveLength(0)
  await expect(page.locator('.mount-blame-line')).toHaveCount(0)
  await expect(page.locator('#filebar')).toContainText('empty.c')
  // Real empty file API shape (total_lines=1, lines=[""]) has 0 Git blameable
  // physical lines; explicit 1..1 also fails closed locally with zero request.
  await page.locator('.mount-blame-start').fill('1')
  await page.locator('.mount-blame-end').fill('1')
  await page.locator('.mount-blame-submit').click()
  await expect(error).toHaveAttribute('data-error-code', 'mount_blame_invalid_range')
  await expect(error).toHaveAttribute('data-detail-code', 'out_of_bounds')
  expect(mountBlameRequests(requests)).toHaveLength(0)
  expect(singleBlameRequests(requests)).toHaveLength(0)
  await expect(page.locator('.mount-blame-line')).toHaveCount(0)
})
