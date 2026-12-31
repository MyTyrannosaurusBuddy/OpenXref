import { expect, test, type Page, type Route } from '@playwright/test'

// Issue #279 hermetic browser tests for the Web fixed-snapshot mount file
// history panel (GET /api/v1/file/mount-history). Real Git/TCP/Chromium
// coverage lives in web-mount-history-real.e2e.ts.

const SNAPSHOT = 'fixture-mount-history-snap-1'
const RENAME_NOTE =
  'file history is for this literal repo-relative path only; renames are not followed, so earlier commits may exist under a different path'

interface RepoFixture {
  name: string
  mount: string
  revision: string
  revisionStatus?: 'clean' | 'dirty' | 'unknown'
}

const REV_A = 'a'.repeat(40)
const REV_TOOLS = 'b'.repeat(40)
const REV_A2 = 'c'.repeat(40)
const REV_NFC = 'd'.repeat(40)
const REV_NFD = 'e'.repeat(40)
const REV_PLUS = 'f'.repeat(40)

const REPOS: RepoFixture[] = [
  { name: 'shared/project', mount: 'a', revision: REV_A },
  { name: 'shared/project', mount: 'a/tools', revision: REV_TOOLS },
  { name: 'shared/project', mount: 'a2', revision: REV_A2 },
  { name: 'shared/project/unicode-nfc', mount: 'z\u00e9', revision: REV_NFC },
  {
    name: 'shared/project/unicode-nfd',
    mount: 'ze\u0301',
    revision: REV_NFD,
  },
  {
    name: 'shared/project/literal-plus',
    mount: 'z target+100% 中文 %2B',
    revision: REV_PLUS,
  },
]

const directoryEntries: Record<string, Array<Record<string, unknown>>> = {
  '': [
    { path: 'a', dir: true, lang: null },
    { path: 'a2', dir: true, lang: null },
    { path: 'z\u00e9', dir: true, lang: null },
    { path: 'ze\u0301', dir: true, lang: null },
    { path: 'z target+100% 中文 %2B', dir: true, lang: null },
  ],
  a: [
    { path: 'a/tools', dir: true, lang: null },
    { path: 'a/src', dir: true, lang: null },
  ],
  'a/tools': [{ path: 'a/tools/src', dir: true, lang: null }],
  'a/tools/src': [
    { path: 'a/tools/src/same.c', dir: false, lang: 'c' },
    { path: 'a/tools/src/second.c', dir: false, lang: 'c' },
    { path: 'a/tools/src/mismatch-mount.c', dir: false, lang: 'c' },
    { path: 'a/tools/src/mismatch-project.c', dir: false, lang: 'c' },
    { path: 'a/tools/src/mismatch-commit.c', dir: false, lang: 'c' },
    { path: 'a/tools/src/mismatch-pin.c', dir: false, lang: 'c' },
    { path: 'a/tools/src/mismatch-workspace-path.c', dir: false, lang: 'c' },
    { path: 'a/tools/src/mismatch-repo-path.c', dir: false, lang: 'c' },
    { path: 'a/tools/src/malformed.c', dir: false, lang: 'c' },
    { path: 'a/tools/src/partial.c', dir: false, lang: 'c' },
    { path: 'a/tools/src/empty-partial.c', dir: false, lang: 'c' },
    { path: 'a/tools/src/empty-complete.c', dir: false, lang: 'c' },
    { path: 'a/tools/src/html404.c', dir: false, lang: 'c' },
    { path: 'a/tools/src/html200.c', dir: false, lang: 'c' },
    { path: 'a/tools/src/typed409.c', dir: false, lang: 'c' },
    { path: 'a/tools/src/auth409.c', dir: false, lang: 'c' },
    { path: 'a/tools/src/prov409.c', dir: false, lang: 'c' },
    { path: 'a/tools/src/uncaptured404.c', dir: false, lang: 'c' },
    { path: 'a/tools/src/busy503.c', dir: false, lang: 'c' },
  ],
  'a/src': [{ path: 'a/src/same.c', dir: false, lang: 'c' }],
  a2: [{ path: 'a2/src', dir: true, lang: null }],
  'a2/src': [{ path: 'a2/src/same.c', dir: false, lang: 'c' }],
  'z\u00e9': [{ path: 'z\u00e9/src/file.c', dir: false, lang: 'c' }],
  'ze\u0301': [{ path: 'ze\u0301/src/file.c', dir: false, lang: 'c' }],
  'z target+100% 中文 %2B': [
    { path: 'z target+100% 中文 %2B/src/file.c', dir: false, lang: 'c' },
  ],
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
    schema_version: 1,
    kind: 'git',
    status: 'dirty',
    commit: null,
    observed_head: observedHead,
    dirty: true,
    reason: 'dirty captured git revision',
    capture: {
      captured_files: 2,
      matched_head_blobs: 1,
      modified_in_index_count: 1,
      modified_in_index: ['src/same.c'],
      modified_in_index_truncated: false,
      untracked_in_index_count: 0,
      untracked_in_index: [],
      untracked_in_index_truncated: false,
      worktree_dirty_count: 1,
      worktree_dirty_sample: ['src/same.c'],
      worktree_dirty_sample_truncated: false,
      head_before: observedHead,
      head_after: observedHead,
      head_changed_during_capture: false,
      worktree_changed_during_capture: false,
      source_fingerprint: 'e'.repeat(64),
    },
  }
}

function unknownWorkspaceSource(): Record<string, unknown> {
  return {
    schema_version: 1,
    kind: 'unknown',
    status: 'unknown',
    commit: null,
    observed_head: null,
    dirty: null,
    reason: 'unknown fixture',
    capture: {
      captured_files: 2,
      source_fingerprint: 'd'.repeat(64),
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
      : unknownWorkspaceSource()
  return {
    name: repo.name,
    mount: repo.mount,
    files: 2,
    revision: clean ? repo.revision : 'unknown',
    revision_status: status,
    observed_head:
      clean || status === 'dirty' ? repo.revision : null,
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
        : unknownWorkspaceSource(),
    runtime_build: { version: '0.1.0', commit: 'c'.repeat(40), dirty: 'false', index_format: 22 },
    ...overrides,
  }
}

function capabilitiesBody(options: MockOptions): Record<string, unknown> {
  const mountFeature = options.mountFeature ?? true
  const mountEndpoint = options.mountEndpoint ?? true
  return {
    snapshot_id: SNAPSHOT,
    endpoints: [
      '/api/v1/capabilities',
      '/api/v1/stats',
      '/api/v1/workspace',
      '/api/v1/file/history',
      '/api/v1/file/history/pages',
      ...(mountEndpoint ? ['/api/v1/file/mount-history'] : []),
    ],
    limits: { tree_page_size_max: 500 },
    features: {
      tree_direct_children_pagination: true,
      workspace_catalog: true,
      file_history: true,
      file_history_pages: true,
      ...(mountFeature ? { mount_file_history: true } : {}),
    },
  }
}

function ownerForPath(pathValue: string): RepoFixture | null {
  const mounts = [...REPOS].sort((a, b) => b.mount.length - a.mount.length)
  return (
    mounts.find((repo) => pathValue.startsWith(`${repo.mount}/`)) ?? null
  )
}

function mountEntry(commit: string, subject: string): Record<string, unknown> {
  return {
    commit,
    parents: [],
    author_name: 'Mount History Author',
    author_email: 'mount-history@example.test',
    author_time: 1700000001,
    committer_time: 1700000002,
    subject,
  }
}

function serdeJsonStringLiteral(value: string): string {
  let out = '"'
  for (let index = 0; index < value.length; index += 1) {
    const ch = value[index]
    const code = value.charCodeAt(index)
    if (ch === '"') out += '\\"'
    else if (ch === '\\') out += '\\\\'
    else if (ch === '\b') out += '\\b'
    else if (ch === '\f') out += '\\f'
    else if (ch === '\n') out += '\\n'
    else if (ch === '\r') out += '\\r'
    else if (ch === '\t') out += '\\t'
    else if (code < 0x20) out += `\\u${code.toString(16).padStart(4, '0')}`
    else out += ch
  }
  return `${out}"`
}

function exactEntryBytes(
  entry: Record<string, unknown>,
  rawTimes?: { author_time: string; committer_time: string },
): number {
  const parents = entry.parents as string[]
  const authorTime = rawTimes?.author_time ?? String(entry.author_time)
  const committerTime =
    rawTimes?.committer_time ?? String(entry.committer_time)
  const literal =
    `{"commit":${serdeJsonStringLiteral(entry.commit as string)},` +
    `"parents":[${parents.map(serdeJsonStringLiteral).join(',')}],` +
    `"author_name":${serdeJsonStringLiteral(entry.author_name as string)},` +
    `"author_email":${serdeJsonStringLiteral(entry.author_email as string)},` +
    `"author_time":${authorTime},` +
    `"committer_time":${committerTime},` +
    `"subject":${serdeJsonStringLiteral(entry.subject as string)}}`
  return Buffer.byteLength(literal, 'utf8')
}

function exactOutputBytes(
  entries: Array<Record<string, unknown>>,
  rawTimes?: Array<{ author_time: string; committer_time: string }>,
): number {
  return entries.reduce(
    (total, entry, index) => total + exactEntryBytes(entry, rawTimes?.[index]),
    0,
  )
}

function mountHistoryResponse(
  url: URL,
  overrides: Record<string, unknown> = {},
): Record<string, unknown> {
  const snapshot = url.searchParams.get('snapshot_id') ?? SNAPSHOT
  const workspacePath = url.searchParams.get('path') ?? ''
  const owner = ownerForPath(workspacePath) ?? REPOS[1]
  const repoRelativePath = workspacePath.startsWith(`${owner.mount}/`)
    ? workspacePath.slice(owner.mount.length + 1)
    : 'src/missing.c'
  const entries = [
    mountEntry(owner.revision, `head ${owner.mount}`),
    mountEntry('1'.repeat(40), `older ${owner.mount}`),
  ]
  return {
    snapshot_id: snapshot,
    mount: owner.mount,
    project_name: owner.name,
    recorded_commit: owner.revision,
    workspace_path: workspacePath,
    repo_relative_path: repoRelativePath,
    limit: 20,
    max_commits_scanned: 256,
    max_output_bytes: 262144,
    entries,
    commits_scanned: 2,
    output_bytes: exactOutputBytes(entries),
    complete: true,
    truncated: false,
    shallow: false,
    renames_followed: false,
    rename_boundary_note: RENAME_NOTE,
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

interface MockOptions {
  mountFeature?: boolean
  mountEndpoint?: boolean
  workspace?:
    | MockResponse
    | ((url: URL) => MockResponse | Promise<MockResponse>)
  workspaceGate?:
    | Promise<void>
    | ((url: URL) => Promise<void>)
  workspaceDelayMs?: number | ((url: URL) => number)
  mountHistory?:
    | MockResponse
    | ((url: URL) => MockResponse | Promise<MockResponse>)
  singleHistory?:
    | MockResponse
    | ((url: URL) => MockResponse | Promise<MockResponse>)
  mountHistoryDelayMs?: number | ((url: URL) => number)
  mountHistoryGate?:
    | Promise<void>
    | ((url: URL) => Promise<void>)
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
        files: 3,
        symbols: 0,
        refs: 0,
        indexed_files: 3,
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
      const entries = directoryEntries[path] ?? []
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
      const lines = [`content for ${path}`, 'line two']
      const end = Math.min(start + lines.length, requestedEnd)
      const slice = lines.slice(0, Math.max(0, end - start))
      await success({
        snapshot_id: pin,
        path,
        lang: 'c',
        encoding: 'utf-8-lossy',
        start_line: start,
        end_line: start + slice.length,
        total_lines: lines.length,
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
    if (p === '/api/v1/refs') {
      await success({
        snapshot_id: SNAPSHOT,
        references: [],
        next_offset: null,
        complete: true,
      })
      return
    }
    if (p === '/api/v1/file/history' || p === '/api/v1/file/history/pages') {
      const path = url.searchParams.get('path') ?? ''
      const pin = url.searchParams.get('snapshot_id') ?? SNAPSHOT
      const entry = mountEntry(REV_A, 'ordinary single-repo fallback sentinel')
      const fallback = {
        snapshot_id: pin,
        recorded_commit: REV_A,
        path,
        limit: 20,
        max_commits_scanned: 256,
        max_output_bytes: 262144,
        entries: [entry],
        commits_scanned: 1,
        output_bytes: 100,
        complete: true,
        truncated: false,
        shallow: false,
        renames_followed: false,
        rename_boundary_note: RENAME_NOTE,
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
      if (custom) {
        await fulfillMock(route, custom, fallback)
      } else {
        await success(fallback)
      }
      return
    }
    if (p === '/api/v1/file/mount-history') {
      const delayMs =
        typeof options.mountHistoryDelayMs === 'function'
          ? options.mountHistoryDelayMs(url)
          : options.mountHistoryDelayMs ?? 0
      await delay(delayMs)
      if (options.mountHistoryGate) {
        await (typeof options.mountHistoryGate === 'function'
          ? options.mountHistoryGate(url)
          : options.mountHistoryGate)
      }
      const custom =
        typeof options.mountHistory === 'function'
          ? await options.mountHistory(url)
          : options.mountHistory
      await fulfillMock(route, custom, mountHistoryResponse(url))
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
  method: string
  postData: string | null
}

function recordRequests(page: Page): ApiRequestRecord[] {
  const records: ApiRequestRecord[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    const p = url.pathname.replace(/^\/openxref/, '')
    if (!p.startsWith('/api/v1/')) return
    records.push({
      url,
      method: request.method(),
      postData: request.postData(),
    })
  })
  return records
}

function apiPath(record: ApiRequestRecord): string {
  return record.url.pathname.replace(/^\/openxref/, '')
}

function requestsTo(records: ApiRequestRecord[], path: string) {
  return records.filter((record) => apiPath(record) === path)
}

function mountHistoryRequests(records: ApiRequestRecord[]) {
  return requestsTo(records, '/api/v1/file/mount-history')
}

function singleHistoryRequests(records: ApiRequestRecord[]) {
  return records.filter(
    (record) =>
      apiPath(record) === '/api/v1/file/history' ||
      apiPath(record) === '/api/v1/file/history/pages',
  )
}

async function openFileView(page: Page, path: string): Promise<string> {
  await page.goto(
    `./?path=${encodeURIComponent(path)}&line=1&snapshot_id=${encodeURIComponent(SNAPSHOT)}`,
  )
  await expect(page.locator('#filebar')).toContainText(path.split('/').pop() ?? path)
  await expect(page.locator('.cm-content')).toContainText(`content for ${path}`)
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

test('mount history renders verified longest-mount identity with exact pin/path request and no fallback', async ({
  page,
}) => {
  const requests = recordRequests(page)
  await installMocks(page)
  const path = 'a/tools/src/same.c'
  const openedUrl = await openFileView(page, path)
  await page.locator('.mount-history-open').click()

  const panel = page.locator('.mount-history-panel')
  await expect(panel).toBeVisible()
  await expect(panel.locator('.mount-history-title')).toHaveText('Mount file history')
  await expect(panel).toHaveAttribute('aria-label', 'Mount file history')
  await expect(panel.locator('.mount-history-subject')).toContainText('Mount a/tools')
  await expect(panel.locator('.mount-history-subject')).toContainText(
    'project shared/project',
  )
  await expect(panel.locator('.mount-history-workspace-path')).toContainText(path)
  await expect(panel.locator('.mount-history-mount')).toHaveText('Mount: a/tools')
  await expect(panel.locator('.mount-history-repo-relative-path')).toHaveText(
    'Repo-relative path: src/same.c',
  )
  await expect(panel.locator('.mount-history-project')).toHaveText(
    'Project: shared/project',
  )
  await expect(panel.locator('.mount-history-recorded-commit')).toHaveText(
    `Recorded commit: ${REV_TOOLS}`,
  )
  await expect(panel.locator('.mount-history-range')).toContainText('no pagination')
  await expect(panel.locator('.mount-history-rename-note')).toContainText(
    'renames are not followed',
  )
  const rows = panel.locator('.mount-history-entry')
  await expect(rows).toHaveCount(2)
  await expect(rows.nth(0)).toHaveAttribute('data-commit', REV_TOOLS)
  await expect(rows.nth(0)).toContainText(REV_TOOLS)
  await expect(rows.nth(0)).toContainText('head a/tools')
  await expect(rows.nth(1)).toHaveAttribute('data-commit', '1'.repeat(40))
  await expect(panel.locator('.file-history-entry-version')).toHaveCount(0)
  await expect(panel.locator('.file-history-version-verify')).toHaveCount(0)
  await expect(panel.locator('.file-history-version-pin')).toHaveCount(0)
  await expect(panel.locator('button', { hasText: /load more/i })).toHaveCount(0)

  // Exact request contract: only snapshot_id + path, once, GET, no body.
  expect(mountHistoryRequests(requests)).toHaveLength(1)
  const mhReq = mountHistoryRequests(requests)[0]
  expect(mhReq.method).toBe('GET')
  expect(mhReq.postData).toBeNull()
  expect([...mhReq.url.searchParams.keys()].sort()).toEqual([
    'path',
    'snapshot_id',
  ])
  expect(mhReq.url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(mhReq.url.searchParams.get('path')).toBe(path)
  for (const forbidden of [
    'root',
    'mount',
    'project',
    'commit',
    'revision',
    'repo',
    'limit',
    'max_commits_scanned',
    'max_output_bytes',
  ]) {
    expect(mhReq.url.searchParams.has(forbidden)).toBe(false)
  }
  expect(singleHistoryRequests(requests)).toHaveLength(0)
  expect(requestsTo(requests, '/api/v1/workspace')).toHaveLength(1)
  expect(
    requestsTo(requests, '/api/v1/workspace')[0].url.searchParams.get('snapshot_id'),
  ).toBe(SNAPSHOT)
  expect(page.url()).toBe(openedUrl)
  await expect(page.locator('.cm-content')).toContainText(`content for ${path}`)

  await page.locator('.mount-history-close').click()
  await expect(page.locator('.mount-history-panel')).toHaveCount(0)
  await expect(page.locator('.xref-empty')).toContainText('Cross references appear here')
  await expect(page.locator('.cm-content')).toContainText(`content for ${path}`)
  await expect(page.locator('#filebar')).toContainText('same.c')
  expect(page.url()).toBe(openedUrl)
})

test('mount history rejects longest-ownership/pin/path/commit mismatches and malformed success without fallback', async ({
  page,
}) => {
  const requests = recordRequests(page)
  await installMocks(page, {
    mountHistory: (url) => {
      const path = url.searchParams.get('path') ?? ''
      const base = mountHistoryResponse(url)
      if (path.endsWith('mismatch-mount.c')) {
        return {
          json: {
            ...base,
            mount: 'a',
            recorded_commit: REV_A,
          },
        }
      }
      if (path.endsWith('mismatch-project.c')) {
        return { json: { ...base, project_name: 'other/project' } }
      }
      if (path.endsWith('mismatch-commit.c')) {
        // Same OID as another mount must not be accepted for a/tools.
        return { json: { ...base, recorded_commit: REV_A } }
      }
      if (path.endsWith('mismatch-pin.c')) {
        return { json: { ...base, snapshot_id: 'other-snapshot' } }
      }
      if (path.endsWith('mismatch-workspace-path.c')) {
        return { json: { ...base, workspace_path: 'a/tools/src/other.c' } }
      }
      if (path.endsWith('mismatch-repo-path.c')) {
        return { json: { ...base, repo_relative_path: 'src/other.c' } }
      }
      if (path.endsWith('malformed.c')) {
        return {
          json: {
            ...base,
            entries: 'not-an-array',
            renames_followed: true,
          },
        }
      }
      return { json: base }
    },
  })
  const cases: Array<{ file: string; detail: string }> = [
    { file: 'mismatch-mount.c', detail: 'mount_mismatch' },
    { file: 'mismatch-project.c', detail: 'project_name_mismatch' },
    { file: 'mismatch-commit.c', detail: 'recorded_commit_mismatch' },
    { file: 'mismatch-pin.c', detail: 'snapshot_id_mismatch' },
    { file: 'mismatch-workspace-path.c', detail: 'workspace_path_mismatch' },
    { file: 'mismatch-repo-path.c', detail: 'repo_relative_path_mismatch' },
    { file: 'malformed.c', detail: 'flags_invalid' },
  ]
  for (const c of cases) {
    const path = `a/tools/src/${c.file}`
    await openFileView(page, path)
    const beforeMount = mountHistoryRequests(requests).length
    const beforeSingle = singleHistoryRequests(requests).length
    await page.locator('.mount-history-open').click()
    const error = page.locator('.mount-history-provenance-unavailable')
    await expect(error).toBeVisible()
    await expect(error).toHaveAttribute('data-error-kind', 'provenance_unconfirmed')
    await expect(error).toHaveAttribute('data-detail-code', c.detail)
    await expect(page.locator('.mount-history-entries')).toHaveCount(0)
    await expect(page.locator('.mount-history-entry')).toHaveCount(0)
    expect(mountHistoryRequests(requests)).toHaveLength(beforeMount + 1)
    expect(singleHistoryRequests(requests)).toHaveLength(beforeSingle)
    await expect(page.locator('.cm-content')).toContainText(`content for ${path}`)
  }
})

test('mount history keeps same-name mounts, sibling a2 and NFC/NFD mounts distinct', async ({
  page,
}) => {
  const requests = recordRequests(page)
  await installMocks(page, {
    mountHistory: (url) => {
      const path = url.searchParams.get('path') ?? ''
      if (path.startsWith('ze\u0301/')) {
        // NFD path must never accept the visually identical NFC mount response.
        return {
          json: {
            ...mountHistoryResponse(url),
            mount: 'z\u00e9',
            recorded_commit: REV_NFC,
          },
        }
      }
      if (path.startsWith('a2/')) {
        return { json: mountHistoryResponse(url) }
      }
      return { json: mountHistoryResponse(url) }
    },
  })
  await openFileView(page, 'a2/src/same.c')
  await page.locator('.mount-history-open').click()
  await expect(page.locator('.mount-history-mount')).toHaveText('Mount: a2')
  await expect(page.locator('.mount-history-recorded-commit')).toHaveText(
    `Recorded commit: ${REV_A2}`,
  )
  expect(mountHistoryRequests(requests)[0].url.searchParams.get('path')).toBe(
    'a2/src/same.c',
  )

  await openFileView(page, 'ze\u0301/src/file.c')
  await page.locator('.mount-history-open').click()
  const error = page.locator('.mount-history-provenance-unavailable')
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-detail-code', 'mount_mismatch')
  await expect(page.locator('.mount-history-entries')).toHaveCount(0)
  expect(singleHistoryRequests(requests)).toHaveLength(0)
})

test('mount history renders partial/shallow/truncated and empty states distinctly', async ({
  page,
}) => {
  const requests = recordRequests(page)
  await installMocks(page, {
    mountHistory: (url) => {
      const path = url.searchParams.get('path') ?? ''
      const base = mountHistoryResponse(url)
      if (path.endsWith('/partial.c')) {
        const entries = [mountEntry(REV_TOOLS, 'partial touching commit')]
        return {
          json: {
            ...base,
            entries,
            commits_scanned: 256,
            output_bytes: exactOutputBytes(entries),
            complete: false,
            truncated: true,
            shallow: true,
            incomplete_reasons: [
              'commit_scan_limit_reached',
              'shallow_repository',
            ],
          },
        }
      }
      if (path.endsWith('empty-partial.c')) {
        return {
          json: {
            ...base,
            entries: [],
            commits_scanned: 1,
            output_bytes: 0,
            complete: false,
            truncated: true,
            shallow: false,
            incomplete_reasons: ['output_byte_limit_reached'],
          },
        }
      }
      return {
        json: {
          ...base,
          entries: [],
          commits_scanned: 1,
          output_bytes: 0,
          complete: true,
          truncated: false,
          shallow: false,
          incomplete_reasons: [],
        },
      }
    },
  })

  await openFileView(page, 'a/tools/src/partial.c')
  await page.locator('.mount-history-open').click()
  const partial = page.locator('.mount-history-partial')
  await expect(partial).toBeVisible()
  await expect(partial).toHaveAttribute('data-complete', 'false')
  await expect(partial).toHaveAttribute(
    'data-incomplete-reasons',
    'commit_scan_limit_reached,shallow_repository',
  )
  await expect(partial.locator('.mount-history-partial-truncated')).toBeVisible()
  await expect(partial.locator('.mount-history-partial-shallow')).toBeVisible()
  await expect(partial).toContainText('commit_scan_limit_reached')
  await expect(partial).toContainText('shallow_repository')
  await expect(partial).toContainText('not complete')
  await expect(page.locator('.mount-history-complete')).toHaveCount(0)
  await expect(page.locator('.mount-history-entry')).toHaveCount(1)
  await expect(page.locator('.mount-history-entry')).toContainText(
    'partial touching commit',
  )
  await expect(page.locator('.mount-history-panel button', { hasText: /load more/i })).toHaveCount(0)
  await expect(page.locator('.file-history-version-verify')).toHaveCount(0)

  await openFileView(page, 'a/tools/src/empty-partial.c')
  await page.locator('.mount-history-open').click()
  await expect(page.locator('.mount-history-empty-partial')).toBeVisible()
  await expect(page.locator('.mount-history-empty-partial')).toContainText(
    'not a complete empty history',
  )
  await expect(page.locator('.mount-history-empty')).toHaveCount(0)
  await expect(page.locator('.mount-history-entry')).toHaveCount(0)
  await expect(page.locator('.mount-history-complete')).toHaveCount(0)

  await openFileView(page, 'a/tools/src/empty-complete.c')
  await page.locator('.mount-history-open').click()
  await expect(page.locator('.mount-history-empty')).toBeVisible()
  await expect(page.locator('.mount-history-empty')).toContainText(
    'No mount file history entries',
  )
  await expect(page.locator('.mount-history-empty-partial')).toHaveCount(0)
  await expect(page.locator('.mount-history-partial')).toHaveCount(0)
  await expect(page.locator('.mount-history-complete')).toBeVisible()
  await expect(page.locator('.mount-history-entry')).toHaveCount(0)
  expect(singleHistoryRequests(requests)).toHaveLength(0)
})

test('mount history distinguishes authorization not configured from provenance unconfirmed', async ({
  page,
}) => {
  const requests = recordRequests(page)
  await installMocks(page, {
    mountFeature: false,
    mountEndpoint: false,
  })
  await openFileView(page, 'a/tools/src/same.c')
  await page.locator('.mount-history-open').click()
  const notConfigured = page.locator('.mount-history-not-configured')
  await expect(notConfigured).toBeVisible()
  await expect(notConfigured).toHaveAttribute(
    'data-error-kind',
    'authorization_not_configured',
  )
  await expect(notConfigured).toHaveAttribute(
    'data-error-code',
    'mount_file_history_not_configured',
  )
  await expect(notConfigured).toContainText('authorization is not configured')
  await expect(notConfigured).toContainText('no fallback to single-repository')
  expect(mountHistoryRequests(requests)).toHaveLength(0)
  expect(singleHistoryRequests(requests)).toHaveLength(0)
  expect(requestsTo(requests, '/api/v1/workspace')).toHaveLength(1)
  await expect(page.locator('.cm-content')).toContainText(
    'content for a/tools/src/same.c',
  )

  // Feature advertised without the endpoint is also not configured (and issues
  // no mount-history request).
  await page.unroute('**/api/v1/**')
  await installMocks(page, { mountFeature: true, mountEndpoint: false })
  const requests2 = recordRequests(page)
  await openFileView(page, 'a/tools/src/same.c')
  await page.locator('.mount-history-open').click()
  const notConfigured2 = page.locator('.mount-history-not-configured')
  await expect(notConfigured2).toBeVisible()
  await expect(notConfigured2).toContainText('endpoints_missing_mount_history')
  expect(mountHistoryRequests(requests2)).toHaveLength(0)
  expect(singleHistoryRequests(requests2)).toHaveLength(0)
})

test('mount history reports workspace provenance unknown, malformed, stale-pin and dirty catalog without requests or fallback', async ({
  page,
}) => {
  let workspaceMode:
    | 'wrong-pin'
    | 'malformed'
    | 'dirty'
    | 'error'
    | 'ok' = 'wrong-pin'
  const requests = recordRequests(page)
  await installMocks(page, {
    workspace: () => {
      if (workspaceMode === 'wrong-pin') {
        return { json: workspaceBody('other-snapshot', REPOS, { generation: 'other-snapshot' }) }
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
              mount: 'a/tools',
              revision: REV_TOOLS,
              revisionStatus: 'dirty',
            },
          ]),
        }
      }
      if (workspaceMode === 'error') {
        return { status: 500, json: { error: 'workspace down', code: 'internal' } }
      }
      return { json: workspaceBody() }
    },
  })
  const cases: Array<{ mode: typeof workspaceMode; detail: string }> = [
    { mode: 'wrong-pin', detail: 'workspace_catalog_unverified' },
    { mode: 'malformed', detail: 'workspace_catalog_unverified' },
    { mode: 'dirty', detail: 'catalog_commit_unconfirmed' },
    { mode: 'error', detail: 'workspace_catalog_unverified' },
  ]
  for (const c of cases) {
    workspaceMode = c.mode
    await openFileView(page, 'a/tools/src/same.c')
    const beforeMount = mountHistoryRequests(requests).length
    const beforeSingle = singleHistoryRequests(requests).length
    await page.locator('.mount-history-open').click()
    const error = page.locator('.mount-history-provenance-unavailable')
    await expect(error).toBeVisible()
    await expect(error).toHaveAttribute('data-detail-code', c.detail)
    await expect(error).toContainText('no fallback to single-repository')
    expect(mountHistoryRequests(requests)).toHaveLength(beforeMount)
    expect(singleHistoryRequests(requests)).toHaveLength(beforeSingle)
    await expect(page.locator('.cm-content')).toContainText(
      'content for a/tools/src/same.c',
    )
  }

  // Verified catalog but path outside every captured mount.
  workspaceMode = 'ok'
  await openFileView(page, 'loose/src/not-owned.c')
  await page.locator('.mount-history-open').click()
  const noOwner = page.locator('.mount-history-provenance-unavailable')
  await expect(noOwner).toBeVisible()
  await expect(noOwner).toHaveAttribute('data-detail-code', 'no_mount_owner')
  expect(mountHistoryRequests(requests)).toHaveLength(0)
  expect(singleHistoryRequests(requests)).toHaveLength(0)
})

test('mount history distinguishes 404/HTML SPA fallback from typed server errors without fallback', async ({
  page,
}) => {
  const requests = recordRequests(page)
  await installMocks(page, {
    mountHistory: (url) => {
      const path = url.searchParams.get('path') ?? ''
      if (path.endsWith('html404.c')) {
        return {
          status: 404,
          contentType: 'text/html; charset=utf-8',
          body: '<!doctype html><html><title>SPA fallback 404</title></html>',
        }
      }
      if (path.endsWith('html200.c')) {
        return {
          status: 200,
          contentType: 'text/html; charset=utf-8',
          body: '<!doctype html><html><title>SPA fallback 200</title></html>',
        }
      }
      if (path.endsWith('typed409.c')) {
        return {
          status: 409,
          json: {
            error: 'snapshot pin does not match the loaded fixed snapshot',
            code: 'snapshot_mismatch',
            retryable: false,
          },
        }
      }
      if (path.endsWith('auth409.c')) {
        return {
          status: 409,
          json: {
            error: 'captured mount has no caller-authorized local Git root',
            code: 'mount_file_authorization_unavailable',
            retryable: false,
          },
        }
      }
      if (path.endsWith('prov409.c')) {
        return {
          status: 409,
          json: {
            error: 'captured mount is not a clean verified git revision',
            code: 'mount_file_provenance_unavailable',
            retryable: false,
          },
        }
      }
      if (path.endsWith('uncaptured404.c')) {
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
        status: 503,
        json: { error: 'search queue busy', code: 'busy', retryable: true },
      }
    },
  })
  const htmlCases: Array<{ file: string; status: string }> = [
    { file: 'html404.c', status: '404' },
    { file: 'html200.c', status: '200' },
  ]
  for (const c of htmlCases) {
    const path = `a/tools/src/${c.file}`
    await openFileView(page, path)
    const beforeSingle = singleHistoryRequests(requests).length
    await page.locator('.mount-history-open').click()
    const fallback = page.locator('.mount-history-html-fallback')
    await expect(fallback).toBeVisible()
    await expect(fallback).toHaveAttribute('data-error-kind', 'html_fallback')
    await expect(fallback).toHaveAttribute('data-http-status', c.status)
    await expect(fallback).toContainText('HTML/SPA fallback')
    await expect(page.locator('.mount-history-typed-error')).toHaveCount(0)
    expect(singleHistoryRequests(requests)).toHaveLength(beforeSingle)
    await expect(page.locator('.cm-content')).toContainText(`content for ${path}`)
  }

  const typedCases: Array<{
    file: string
    status: string
    code: string
    snapshotMismatch?: boolean
  }> = [
    { file: 'typed409.c', status: '409', code: 'snapshot_mismatch', snapshotMismatch: true },
    { file: 'auth409.c', status: '409', code: 'mount_file_authorization_unavailable' },
    { file: 'prov409.c', status: '409', code: 'mount_file_provenance_unavailable' },
    { file: 'uncaptured404.c', status: '404', code: 'mount_file_uncaptured' },
    { file: 'busy503.c', status: '503', code: 'busy' },
  ]
  for (const c of typedCases) {
    const path = `a/tools/src/${c.file}`
    await openFileView(page, path)
    const beforeSingle = singleHistoryRequests(requests).length
    await page.locator('.mount-history-open').click()
    const error = page.locator('.mount-history-typed-error')
    await expect(error).toBeVisible()
    await expect(error).toHaveAttribute('data-error-kind', 'typed_error')
    await expect(error).toHaveAttribute('data-error-code', c.code)
    await expect(error).toHaveAttribute('data-http-status', c.status)
    await expect(error).toContainText(c.code)
    await expect(error).toContainText('no fallback to')
    if (c.snapshotMismatch) {
      await expect(error).toHaveClass(/mount-history-snapshot-mismatch/)
    }
    await expect(page.locator('.mount-history-html-fallback')).toHaveCount(0)
    await expect(page.locator('.mount-history-not-configured')).toHaveCount(0)
    expect(singleHistoryRequests(requests)).toHaveLength(beforeSingle)
    await expect(page.locator('.cm-content')).toContainText(`content for ${path}`)
  }
})

test('mount history drops late responses across file switch, close, Back and stale workspace discovery', async ({
  page,
}) => {
  const requests = recordRequests(page)
  const gates = new Map<string, ReturnType<typeof deferredGate>>()
  let holdPath: string | null = null
  let holdWorkspace = false
  const workspaceGate = deferredGate()
  await installMocks(page, {
    workspaceGate: async () => {
      if (holdWorkspace) await workspaceGate.promise
    },
    mountHistory: async (url) => {
      const path = url.searchParams.get('path') ?? ''
      const gate = holdPath === path ? gates.get(path) : undefined
      if (gate) {
        gate.markStarted()
        await gate.promise
      }
      return { json: mountHistoryResponse(url) }
    },
  })

  // 1) Delay A, navigate to B through normal directory/file UI; late A must
  // not render or overwrite B.
  const pathA = 'a/tools/src/same.c'
  const pathB = 'a/tools/src/second.c'
  await openFileView(page, pathA)
  const gateA = deferredGate()
  gates.set(pathA, gateA)
  holdPath = pathA
  await page.locator('.mount-history-open').click()
  await expect(page.locator('.mount-history-loading')).toBeVisible()
  await gateA.started
  await page.locator('#filebar .file-link', { hasText: 'src' }).click()
  await expect(page.locator('.dir-row', { hasText: 'second.c' })).toBeVisible()
  await page.locator('.dir-row', { hasText: 'second.c' }).click()
  await expect(page.locator('#filebar')).toContainText('second.c')
  await expect(page.locator('.cm-content')).toContainText(`content for ${pathB}`)
  const urlB = page.url()
  gateA.release()
  await page.waitForTimeout(120)
  await expect(page.locator('.mount-history-panel')).toHaveCount(0)
  await expect(page.locator('.mount-history-entry')).toHaveCount(0)
  expect(page.url()).toBe(urlB)
  await expect(page.locator('.cm-content')).toContainText(`content for ${pathB}`)
  expect(mountHistoryRequests(requests)).toHaveLength(1)

  // 2) Back twice to A and open history again: a fresh request succeeds.
  holdPath = null
  await page.goBack()
  await expect(page.locator('.dir-row', { hasText: 'second.c' })).toBeVisible()
  await page.goBack()
  await expect(page.locator('#filebar')).toContainText('same.c')
  await expect(page.locator('.cm-content')).toContainText(`content for ${pathA}`)
  await page.locator('.mount-history-open').click()
  await expect(page.locator('.mount-history-entries')).toBeVisible()
  await expect(page.locator('.mount-history-entry')).toHaveCount(2)
  expect(mountHistoryRequests(requests)).toHaveLength(2)

  // 3) Close a pending panel; late response must not revive it.
  await page.locator('.mount-history-close').click()
  await expect(page.locator('.mount-history-panel')).toHaveCount(0)
  const gateClose = deferredGate()
  gates.set(pathA, gateClose)
  holdPath = pathA
  await page.locator('.mount-history-open').click()
  await expect(page.locator('.mount-history-loading')).toBeVisible()
  await gateClose.started
  await page.locator('.mount-history-close').click()
  await expect(page.locator('.mount-history-panel')).toHaveCount(0)
  gateClose.release()
  await page.waitForTimeout(120)
  await expect(page.locator('.mount-history-panel')).toHaveCount(0)
  await expect(page.locator('.mount-history-entry')).toHaveCount(0)
  await expect(page.locator('.xref-empty')).toContainText('Cross references appear here')
  await expect(page.locator('.cm-content')).toContainText(`content for ${pathA}`)
  expect(mountHistoryRequests(requests)).toHaveLength(3)

  // 4) Stale workspace discovery: leave the file before catalog resolves;
  // releasing it must not issue a mount-history request for the old path.
  holdPath = null
  holdWorkspace = true
  const beforeStaleWorkspace = mountHistoryRequests(requests).length
  await openFileView(page, pathA)
  await page.locator('.mount-history-open').click()
  await expect(page.locator('.mount-history-loading')).toBeVisible()
  await page.locator('#filebar .file-link', { hasText: 'src' }).click()
  await expect(page.locator('.dir-row', { hasText: 'second.c' })).toBeVisible()
  await page.locator('.dir-row', { hasText: 'second.c' }).click()
  await expect(page.locator('#filebar')).toContainText('second.c')
  workspaceGate.release()
  await page.waitForTimeout(120)
  await expect(page.locator('.mount-history-panel')).toHaveCount(0)
  expect(mountHistoryRequests(requests)).toHaveLength(beforeStaleWorkspace)
  await expect(page.locator('.cm-content')).toContainText(`content for ${pathB}`)
})

test('ordinary single-repo File history remains unchanged and is never used as mount-history fallback', async ({
  page,
}) => {
  const requests = recordRequests(page)
  await installMocks(page, {
    workspace: { json: workspaceBody(SNAPSHOT, []) },
  })
  const path = 'src/single.c'
  const openedUrl = await openFileView(page, path)

  // Explicit Mount history entry fails closed as not mounted (zero fallback).
  await page.locator('.mount-history-open').click()
  const provenance = page.locator('.mount-history-provenance-unavailable')
  await expect(provenance).toBeVisible()
  await expect(provenance).toHaveAttribute('data-detail-code', 'workspace_not_mounted')
  expect(mountHistoryRequests(requests)).toHaveLength(0)
  expect(singleHistoryRequests(requests)).toHaveLength(0)
  await expect(page.locator('.cm-content')).toContainText(`content for ${path}`)

  // Existing File history button still uses the ordinary single-repo route.
  await page.locator('.mount-history-close').click()
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-panel .file-history-entry')).toHaveCount(1)
  await expect(page.locator('.file-history-panel .file-history-entry')).toContainText(
    'ordinary single-repo fallback sentinel',
  )
  expect(singleHistoryRequests(requests)).toHaveLength(1)
  expect(mountHistoryRequests(requests)).toHaveLength(0)
  expect(page.url()).toBe(openedUrl)
  await expect(page.locator('.cm-content')).toContainText(`content for ${path}`)
})

function rawTimesResponse(
  base: Record<string, unknown>,
  entries: Array<Record<string, unknown>>,
  rawTimes: Array<{ author_time: string; committer_time: string }>,
  overrides: Record<string, unknown> = {},
): { contentType: string; body: string } {
  const placeholders = rawTimes.map((_, index) => ({
    author: `__AUTHOR_TIME_${index}__`,
    committer: `__COMMITTER_TIME_${index}__`,
  }))
  const entriesWithPlaceholders = entries.map((entry, index) => ({
    ...entry,
    author_time: placeholders[index].author,
    committer_time: placeholders[index].committer,
  }))
  const response = {
    ...base,
    entries: entriesWithPlaceholders,
    commits_scanned: entries.length,
    output_bytes: exactOutputBytes(entries, rawTimes),
    complete: true,
    truncated: false,
    shallow: false,
    incomplete_reasons: [],
    ...overrides,
  }
  let body = JSON.stringify(response)
  for (let index = 0; index < rawTimes.length; index += 1) {
    body = body.replace(
      `"${placeholders[index].author}"`,
      rawTimes[index].author_time,
    )
    body = body.replace(
      `"${placeholders[index].committer}"`,
      rawTimes[index].committer_time,
    )
  }
  return { contentType: 'application/json', body }
}

test('mount history requires consistent captured clean provenance from the mounted catalog before requesting', async ({
  page,
}) => {
  type Mode =
    | 'clean'
    | 'flat-dirty'
    | 'flat-revision-status'
    | 'flat-revision'
    | 'flat-observed-head'
    | 'flat-reason'
    | 'source-dirty'
    | 'source-null-status'
    | 'commit-observed-mismatch'
    | 'missing-source'
    | 'capture-missing'
    | 'capture-dirty'
    | 'capture-count-mismatch'
    | 'capture-truncated'
    | 'source-extra-key'
  let mode: Mode = 'clean'
  const requests = recordRequests(page)
  await installMocks(page, {
    workspace: () => {
      const body = workspaceBody()
      const repos = body.repositories as Array<Record<string, unknown>>
      const owner = repos.find((entry) => entry.mount === 'a/tools')
      expect(owner).toBeDefined()
      const source = owner!.source_revision as Record<string, unknown>
      const capture = source.capture as Record<string, unknown>
      if (mode === 'flat-dirty') owner!.dirty = true
      else if (mode === 'flat-revision-status') {
        owner!.revision_status = 'dirty'
      } else if (mode === 'flat-revision') owner!.revision = REV_A
      else if (mode === 'flat-observed-head') owner!.observed_head = REV_A
      else if (mode === 'flat-reason') owner!.reason = 'conflicting reason'
      else if (mode === 'source-dirty') {
        source.kind = 'git'
        source.status = 'dirty'
        source.commit = null
        source.observed_head = REV_TOOLS
        source.dirty = true
      } else if (mode === 'source-null-status') {
        source.status = 'unknown'
        source.commit = null
        source.dirty = null
      } else if (mode === 'commit-observed-mismatch') {
        source.observed_head = REV_A
      } else if (mode === 'missing-source') {
        delete owner!.source_revision
      } else if (mode === 'capture-missing') {
        delete source.capture
      } else if (mode === 'capture-dirty') {
        capture.worktree_dirty_count = 1
        capture.worktree_dirty_sample = ['src/same.c']
        capture.worktree_dirty_sample_truncated = false
      } else if (mode === 'capture-count-mismatch') {
        capture.captured_files = 3
        capture.matched_head_blobs = 3
      } else if (mode === 'capture-truncated') {
        capture.worktree_dirty_sample_truncated = true
      } else if (mode === 'source-extra-key') {
        source.unexpected = true
      }
      return { json: body }
    },
  })

  // Realistic captured clean workspace response is the positive control.
  await openFileView(page, 'a/tools/src/same.c')
  await page.locator('.mount-history-open').click()
  await expect(page.locator('.mount-history-complete')).toBeVisible()
  await expect(page.locator('.mount-history-entry')).toHaveCount(2)
  expect(mountHistoryRequests(requests)).toHaveLength(1)
  expect(singleHistoryRequests(requests)).toHaveLength(0)

  const modes: Mode[] = [
    'flat-dirty',
    'flat-revision-status',
    'flat-revision',
    'flat-observed-head',
    'flat-reason',
    'source-dirty',
    'source-null-status',
    'commit-observed-mismatch',
    'missing-source',
    'capture-missing',
    'capture-dirty',
    'capture-count-mismatch',
    'capture-truncated',
    'source-extra-key',
  ]
  for (const next of modes) {
    mode = next
    await openFileView(page, 'a/tools/src/same.c')
    const beforeMount = mountHistoryRequests(requests).length
    const beforeSingle = singleHistoryRequests(requests).length
    await page.locator('.mount-history-open').click()
    const error = page.locator('.mount-history-provenance-unavailable')
    await expect(error, next).toBeVisible()
    await expect(error, next).toHaveAttribute(
      'data-error-kind',
      'provenance_unconfirmed',
    )
    await expect(error, next).toHaveAttribute(
      'data-detail-code',
      'catalog_commit_unconfirmed',
    )
    await expect(page.locator('.mount-history-entry'), next).toHaveCount(0)
    await expect(page.locator('.mount-history-complete'), next).toHaveCount(0)
    expect(mountHistoryRequests(requests), next).toHaveLength(beforeMount)
    expect(singleHistoryRequests(requests), next).toHaveLength(beforeSingle)
    await expect(page.locator('.cm-content'), next).toContainText(
      'content for a/tools/src/same.c',
    )
  }
})

test('mount history rejects semantically impossible success even with correct identity and recomputed bytes', async ({
  page,
}) => {
  type Mode =
    | 'duplicate-commit'
    | 'limit-scan-impossible'
    | 'scan-cap-mismatch'
    | 'output-cap-full'
    | 'nonempty-zero-output'
    | 'empty-nonzero-output'
    | 'wrong-output-bytes'
    | 'limit-default'
    | 'max-scan-default'
    | 'max-output-default'
    | 'fractional-time'
    | 'fractional-raw-time'
    | 'i64-overflow-max'
    | 'i64-overflow-min'
    | 'rename-note'
    | 'reason-order'
  let mode: Mode = 'duplicate-commit'
  const requests = recordRequests(page)
  await installMocks(page, {
    mountHistory: (url) => {
      const base = mountHistoryResponse(url)
      const first = mountEntry(REV_TOOLS, 'head a/tools')
      const second = mountEntry('1'.repeat(40), 'older a/tools')
      if (mode === 'duplicate-commit') {
        const entries = [
          first,
          { ...second, commit: REV_TOOLS, subject: 'duplicate commit' },
        ]
        return {
          json: {
            ...base,
            entries,
            commits_scanned: 2,
            output_bytes: exactOutputBytes(entries),
          },
        }
      }
      if (mode === 'limit-scan-impossible') {
        return {
          json: {
            ...base,
            entries: [],
            commits_scanned: 1,
            output_bytes: 0,
            complete: false,
            truncated: true,
            shallow: false,
            incomplete_reasons: ['limit_reached'],
          },
        }
      }
      if (mode === 'scan-cap-mismatch') {
        const entries = [first]
        return {
          json: {
            ...base,
            entries,
            commits_scanned: 255,
            output_bytes: exactOutputBytes(entries),
            complete: false,
            truncated: true,
            shallow: false,
            incomplete_reasons: ['commit_scan_limit_reached'],
          },
        }
      }
      if (mode === 'output-cap-full') {
        const entries = [first]
        return {
          json: {
            ...base,
            entries,
            commits_scanned: 1,
            output_bytes: exactOutputBytes(entries),
            complete: false,
            truncated: true,
            shallow: false,
            incomplete_reasons: ['output_byte_limit_reached'],
          },
        }
      }
      if (mode === 'nonempty-zero-output') {
        const entries = [first]
        return {
          json: {
            ...base,
            entries,
            commits_scanned: 1,
            output_bytes: 0,
          },
        }
      }
      if (mode === 'empty-nonzero-output') {
        return {
          json: {
            ...base,
            entries: [],
            commits_scanned: 1,
            output_bytes: 5,
          },
        }
      }
      if (mode === 'wrong-output-bytes') {
        const entries = [first]
        return {
          json: {
            ...base,
            entries,
            commits_scanned: 1,
            output_bytes: exactOutputBytes(entries) - 1,
          },
        }
      }
      if (mode === 'limit-default') {
        return { json: { ...base, limit: 100 } }
      }
      if (mode === 'max-scan-default') {
        return { json: { ...base, max_commits_scanned: 4096 } }
      }
      if (mode === 'max-output-default') {
        return { json: { ...base, max_output_bytes: 1048576 } }
      }
      if (mode === 'fractional-time') {
        const entries = [{ ...first, author_time: 1.5 }]
        return {
          json: {
            ...base,
            entries,
            commits_scanned: 1,
            output_bytes: exactOutputBytes(entries),
          },
        }
      }
      if (mode === 'fractional-raw-time') {
        return rawTimesResponse(base, [first], [
          { author_time: '1700000001.0', committer_time: '1700000002' },
        ])
      }
      if (mode === 'i64-overflow-max') {
        return rawTimesResponse(base, [first], [
          { author_time: '9223372036854775808', committer_time: '1700000002' },
        ])
      }
      if (mode === 'i64-overflow-min') {
        return rawTimesResponse(base, [first], [
          { author_time: '-9223372036854775809', committer_time: '1700000002' },
        ])
      }
      if (mode === 'rename-note') {
        return {
          json: { ...base, rename_boundary_note: 'changed rename note' },
        }
      }
      if (mode === 'reason-order') {
        const entries = [first]
        return {
          json: {
            ...base,
            entries,
            commits_scanned: 256,
            output_bytes: exactOutputBytes(entries),
            complete: false,
            truncated: true,
            shallow: true,
            incomplete_reasons: [
              'shallow_repository',
              'commit_scan_limit_reached',
            ],
          },
        }
      }
      return { json: base }
    },
  })

  const cases: Array<{ mode: Mode; detail: string }> = [
    { mode: 'duplicate-commit', detail: 'entries_invalid' },
    { mode: 'limit-scan-impossible', detail: 'flags_invalid' },
    { mode: 'scan-cap-mismatch', detail: 'flags_invalid' },
    { mode: 'output-cap-full', detail: 'flags_invalid' },
    { mode: 'nonempty-zero-output', detail: 'output_bytes_mismatch' },
    { mode: 'empty-nonzero-output', detail: 'output_bytes_mismatch' },
    { mode: 'wrong-output-bytes', detail: 'output_bytes_mismatch' },
    { mode: 'limit-default', detail: 'numeric_fields_invalid' },
    { mode: 'max-scan-default', detail: 'numeric_fields_invalid' },
    { mode: 'max-output-default', detail: 'numeric_fields_invalid' },
    { mode: 'fractional-time', detail: 'entries_invalid' },
    { mode: 'fractional-raw-time', detail: 'entries_invalid' },
    { mode: 'i64-overflow-max', detail: 'entries_invalid' },
    { mode: 'i64-overflow-min', detail: 'entries_invalid' },
    { mode: 'rename-note', detail: 'flags_invalid' },
    { mode: 'reason-order', detail: 'flags_invalid' },
  ]
  for (const c of cases) {
    mode = c.mode
    await openFileView(page, 'a/tools/src/same.c')
    const beforeMount = mountHistoryRequests(requests).length
    const beforeSingle = singleHistoryRequests(requests).length
    await page.locator('.mount-history-open').click()
    const error = page.locator('.mount-history-provenance-unavailable')
    await expect(error, c.mode).toBeVisible()
    await expect(error, c.mode).toHaveAttribute(
      'data-error-kind',
      'provenance_unconfirmed',
    )
    await expect(error, c.mode).toHaveAttribute('data-detail-code', c.detail)
    await expect(page.locator('.mount-history-entry'), c.mode).toHaveCount(0)
    await expect(page.locator('.mount-history-complete'), c.mode).toHaveCount(0)
    await expect(page.locator('.mount-history-partial'), c.mode).toHaveCount(0)
    expect(mountHistoryRequests(requests), c.mode).toHaveLength(beforeMount + 1)
    expect(singleHistoryRequests(requests), c.mode).toHaveLength(beforeSingle)
    await expect(page.locator('.cm-content'), c.mode).toContainText(
      'content for a/tools/src/same.c',
    )
  }
})

test('mount history accepts legal negative, out-of-Date and signed i64 timestamps with honest Unix-seconds fallback', async ({
  page,
}) => {
  type Mode = 'negative' | 'out-of-range' | 'i64-extremes'
  let mode: Mode = 'negative'
  const requests = recordRequests(page)
  await installMocks(page, {
    mountHistory: (url) => {
      const base = mountHistoryResponse(url)
      if (mode === 'negative') {
        const entries = [
          {
            ...mountEntry(REV_TOOLS, 'negative timestamp'),
            author_time: -1,
            committer_time: 0,
          },
        ]
        return {
          json: {
            ...base,
            entries,
            commits_scanned: 1,
            output_bytes: exactOutputBytes(entries),
          },
        }
      }
      if (mode === 'out-of-range') {
        const entries = [
          {
            ...mountEntry(REV_TOOLS, 'out of Date range'),
            author_time: 8640000000001,
            committer_time: 1700000000,
          },
        ]
        return {
          json: {
            ...base,
            entries,
            commits_scanned: 1,
            output_bytes: exactOutputBytes(entries),
          },
        }
      }
      const entries = [
        mountEntry(REV_TOOLS, 'i64 min author'),
        mountEntry('1'.repeat(40), 'i64 max author'),
      ]
      return rawTimesResponse(base, entries, [
        { author_time: '-9223372036854775808', committer_time: '0' },
        { author_time: '9223372036854775807', committer_time: '-1' },
      ])
    },
  })

  await openFileView(page, 'a/tools/src/same.c')
  await page.locator('.mount-history-open').click()
  await expect(page.locator('.mount-history-complete')).toBeVisible()
  await expect(page.locator('.mount-history-provenance-unavailable')).toHaveCount(0)
  const negativeRow = page.locator('.mount-history-entry')
  await expect(negativeRow).toHaveCount(1)
  await expect(negativeRow).toHaveAttribute('data-author-time', '-1')
  await expect(negativeRow).toHaveAttribute('data-committer-time', '0')
  await expect(negativeRow.locator('.mount-history-entry-meta')).toContainText(
    '1969-12-31T23:59:59.000Z',
  )
  await expect(negativeRow.locator('.mount-history-entry-meta')).toContainText(
    '1970-01-01T00:00:00.000Z',
  )

  mode = 'out-of-range'
  await openFileView(page, 'a/tools/src/same.c')
  await page.locator('.mount-history-open').click()
  await expect(page.locator('.mount-history-complete')).toBeVisible()
  await expect(page.locator('.mount-history-provenance-unavailable')).toHaveCount(0)
  const outOfRangeRow = page.locator('.mount-history-entry')
  await expect(outOfRangeRow).toHaveCount(1)
  await expect(outOfRangeRow).toHaveAttribute(
    'data-author-time',
    '8640000000001',
  )
  await expect(outOfRangeRow.locator('.mount-history-entry-meta')).toContainText(
    '8640000000001 (Unix seconds)',
  )
  await expect(outOfRangeRow.locator('.mount-history-entry-meta')).toContainText(
    '2023-11-14T22:13:20.000Z',
  )

  mode = 'i64-extremes'
  await openFileView(page, 'a/tools/src/same.c')
  await page.locator('.mount-history-open').click()
  await expect(page.locator('.mount-history-complete')).toBeVisible()
  await expect(page.locator('.mount-history-provenance-unavailable')).toHaveCount(0)
  const rows = page.locator('.mount-history-entry')
  await expect(rows).toHaveCount(2)
  await expect(rows.nth(0)).toHaveAttribute(
    'data-author-time',
    '-9223372036854775808',
  )
  await expect(rows.nth(0).locator('.mount-history-entry-meta')).toContainText(
    '-9223372036854775808 (Unix seconds)',
  )
  await expect(rows.nth(0).locator('.mount-history-entry-meta')).toContainText(
    '1970-01-01T00:00:00.000Z',
  )
  await expect(rows.nth(1)).toHaveAttribute(
    'data-author-time',
    '9223372036854775807',
  )
  await expect(rows.nth(1).locator('.mount-history-entry-meta')).toContainText(
    '9223372036854775807 (Unix seconds)',
  )
  await expect(rows.nth(1).locator('.mount-history-entry-meta')).toContainText(
    '1969-12-31T23:59:59.000Z',
  )
  expect(mountHistoryRequests(requests)).toHaveLength(3)
  expect(singleHistoryRequests(requests)).toHaveLength(0)
})

test('ordinary single-repo File history time formatting handles negative, out-of-Date and i64 timestamps', async ({
  page,
}) => {
  const requests = recordRequests(page)
  const entries = [
    {
      ...mountEntry(REV_A, 'negative single timestamp'),
      author_time: -1,
      committer_time: 0,
    },
    {
      ...mountEntry('2'.repeat(40), 'out of Date range single timestamp'),
      author_time: 8640000000001,
      committer_time: 1700000000,
    },
    {
      ...mountEntry('3'.repeat(40), 'i64 precision limited single timestamp'),
      author_time: 9223372036854775807,
      committer_time: -1,
    },
  ]
  await installMocks(page, {
    workspace: { json: workspaceBody(SNAPSHOT, []) },
    singleHistory: {
      json: {
        snapshot_id: SNAPSHOT,
        recorded_commit: REV_A,
        path: 'src/single.c',
        limit: 20,
        max_commits_scanned: 256,
        max_output_bytes: 262144,
        entries,
        commits_scanned: 3,
        output_bytes: 100,
        complete: true,
        truncated: false,
        shallow: false,
        renames_followed: false,
        rename_boundary_note: RENAME_NOTE,
        incomplete_reasons: [],
        page_size: 20,
        has_next: false,
        range_exhausted: true,
        next_page_token: null,
      },
    },
  })
  await openFileView(page, 'src/single.c')
  await page.locator('.file-history-open').click()
  const rows = page.locator('.file-history-panel .file-history-entry')
  await expect(rows).toHaveCount(3)
  await expect(rows.nth(0).locator('.file-history-entry-meta')).toContainText(
    '1969-12-31T23:59:59.000Z',
  )
  await expect(rows.nth(1).locator('.file-history-entry-meta')).toContainText(
    '8640000000001 (Unix seconds)',
  )
  await expect(rows.nth(2).locator('.file-history-entry-meta')).toContainText(
    'outside JS safe integer precision',
  )
  await expect(rows.nth(2).locator('.file-history-entry-meta')).toContainText(
    '1969-12-31T23:59:59.000Z',
  )
  expect(singleHistoryRequests(requests)).toHaveLength(1)
  expect(mountHistoryRequests(requests)).toHaveLength(0)
  await expect(page.locator('.cm-content')).toContainText(
    'content for src/single.c',
  )
})
