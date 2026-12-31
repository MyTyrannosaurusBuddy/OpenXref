import { expect, test, type Page, type Route } from '@playwright/test'

// Issue #295 hermetic browser tests for the fixed multi-mount pair file diff
// panel (GET /api/v1/file/mount-diff). Real Git/TCP/Chromium coverage lives
// in web-mount-diff-real.e2e.ts.

const SNAPSHOT = 'fixture-mount-diff-snap-b'
const OLD_SNAPSHOT = 'fixture-mount-diff-snap-a'
const DIFF_NOTE =
  'bounded same-repository same-path text diff for two clean pinned commits; fixed 3-line context, myers algorithm, external diff and textconv disabled; only same-mode regular UTF-8 non-NUL blobs; no renames/moves/copies/additions/deletions/mode changes; same blob yields no hunks; shallow is explicit incomplete'

const REV_A = 'b'.repeat(40)
const REV_A2 = 'c'.repeat(40)
const REV_SPECIAL = 'd'.repeat(40)
const OLD_COMMIT = '1'.repeat(40)
const OLD_BLOB = 'e'.repeat(40)
const NEW_BLOB = 'f'.repeat(40)
const SAME_BLOB = '9'.repeat(40)

interface RepoFixture {
  name: string
  mount: string
  revision: string
  revisionStatus?: 'clean' | 'dirty' | 'unknown'
}

const REPOS: RepoFixture[] = [
  { name: 'shared/project', mount: 'a', revision: REV_A },
  { name: 'shared/project', mount: 'a2', revision: REV_A2 },
  { name: 'shared/project/special', mount: 'special +%', revision: REV_SPECIAL },
]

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

function workspaceRepository(repo: RepoFixture): Record<string, unknown> {
  const status = repo.revisionStatus ?? 'clean'
  const clean = status === 'clean'
  const source = clean
    ? cleanWorkspaceSource(repo.revision, 2)
    : {
        schema_version: 1,
        kind: 'unknown',
        status: 'unknown',
        commit: null,
        observed_head: null,
        dirty: true,
        reason: 'dirty fixture',
        capture: { captured_files: 2, source_fingerprint: 'd'.repeat(64) },
      }
  return {
    name: repo.name,
    mount: repo.mount,
    files: 2,
    revision: clean ? repo.revision : 'unknown',
    revision_status: status,
    observed_head: clean ? repo.revision : null,
    dirty: clean ? false : true,
    reason: source.reason,
    revision_override: null,
    source_revision: source,
  }
}

function workspaceBody(
  snapshot: string = SNAPSHOT,
  repos: RepoFixture[] = REPOS,
): Record<string, unknown> {
  return {
    snapshot_id: snapshot,
    generation: snapshot,
    repositories: repos.map(workspaceRepository),
    selection: null,
    source_revision: cleanWorkspaceSource(REPOS[0].revision, repos.length * 2),
    runtime_build: {
      version: '0.1.0',
      commit: 'e'.repeat(40),
      dirty: 'false',
      index_format: 22,
    },
  }
}

interface MockOptions {
  mountDiffFeature?: boolean
  mountDiffEndpoint?: boolean
  mountDiffPair?: unknown
  capsSnapshotId?: string
  fileDiffFeature?: boolean
  fileDiffPair?: unknown
  workspace?:
    | MockResponse
    | ((url: URL) => MockResponse | Promise<MockResponse>)
  mountDiff?:
    | MockResponse
    | ((url: URL) => MockResponse | Promise<MockResponse>)
  mountDiffGate?: Promise<void> | ((url: URL) => Promise<void>)
  mountDiffDelayMs?: number | ((url: URL) => number)
  fileDiff?:
    | MockResponse
    | ((url: URL) => MockResponse | Promise<MockResponse>)
  singleHistory?:
    | MockResponse
    | ((url: URL) => MockResponse | Promise<MockResponse>)
}

function capabilitiesBody(options: MockOptions): Record<string, unknown> {
  const mountDiffFeature = options.mountDiffFeature ?? true
  const mountDiffEndpoint = options.mountDiffEndpoint ?? true
  const fileDiffFeature = options.fileDiffFeature ?? false
  const mountDiffPair =
    options.mountDiffPair !== undefined
      ? options.mountDiffPair
      : { old_snapshot_id: OLD_SNAPSHOT, new_snapshot_id: SNAPSHOT }
  const fileDiffPair =
    options.fileDiffPair !== undefined
      ? options.fileDiffPair
      : { old_snapshot_id: 'single-old-pin', new_snapshot_id: SNAPSHOT }
  return {
    snapshot_id: options.capsSnapshotId ?? SNAPSHOT,
    endpoints: [
      '/api/v1/capabilities',
      '/api/v1/stats',
      '/api/v1/workspace',
      '/api/v1/file',
      '/api/v1/tree',
      '/api/v1/file/symbols',
      '/api/v1/xref',
      '/api/v1/xref/spans',
      '/api/v1/file/history',
      '/api/v1/file/blame',
      '/api/v1/file/diff',
      ...(mountDiffEndpoint ? ['/api/v1/file/mount-diff'] : []),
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
      file_history: true,
      file_blame: true,
      file_diff: fileDiffFeature,
      ...(mountDiffFeature ? { mount_file_diff: true } : {}),
    },
    ...(fileDiffFeature ? { file_diff_pair: fileDiffPair } : {}),
    ...(mountDiffPair !== undefined && mountDiffPair !== null
      ? { mount_file_diff_pair: mountDiffPair }
      : {}),
  }
}

function ownerForPath(pathValue: string): RepoFixture | null {
  const mounts = [...REPOS].sort((a, b) => b.mount.length - a.mount.length)
  return mounts.find((repo) => pathValue.startsWith(`${repo.mount}/`)) ?? null
}

function defaultFileLines(path: string): string[] {
  if (path.endsWith('/partial.c')) {
    return ['line one', 'line two', 'line three', 'line four']
  }
  if (path.endsWith('/same_blob.c')) {
    return ['same content one', 'same content two']
  }
  if (path.endsWith('/shallow.c')) {
    return ['shallow same blob']
  }
  return [
    `content for ${path}`,
    'line two',
    'line three',
    'line four',
  ]
}

function diffHunk(
  header = '@@ -1,3 +1,3 @@',
  lines: Array<Record<string, unknown>> = [
    { kind: 'context', old_line: 1, new_line: 1, text: 'int shared(void) { return 1; }' },
    {
      kind: 'deletion',
      old_line: 2,
      new_line: null,
      text: 'int old_value(void) { return 10; }',
    },
    {
      kind: 'addition',
      old_line: null,
      new_line: 2,
      text: 'int new_value(void) { return 10; } // <img src=x onerror="window.__mountDiffXss=1">',
    },
    { kind: 'context', old_line: 3, new_line: 3, text: 'int tail(void) { return 0; }' },
  ],
): Record<string, unknown> {
  return {
    old_start: 1,
    old_lines: 3,
    new_start: 1,
    new_lines: 3,
    header,
    lines,
  }
}

function mountDiffResponse(
  url: URL,
  overrides: Record<string, unknown> = {},
): Record<string, unknown> {
  const oldPin = url.searchParams.get('old_snapshot_id') ?? OLD_SNAPSHOT
  const newPin = url.searchParams.get('new_snapshot_id') ?? SNAPSHOT
  const workspacePath = url.searchParams.get('path') ?? ''
  const owner = ownerForPath(workspacePath) ?? REPOS[0]
  const repoRelativePath = workspacePath.startsWith(`${owner.mount}/`)
    ? workspacePath.slice(owner.mount.length + 1)
    : 'src/missing.c'
  const sameBlobPath =
    workspacePath.endsWith('/same_blob.c') ||
    workspacePath.endsWith('/shallow.c') ||
    oldPin === newPin
  const shallowSame = workspacePath.endsWith('/shallow.c')
  const partialPath = workspacePath.endsWith('/partial.c')
  const oldRecordedCommit =
    oldPin === newPin ? owner.revision : OLD_COMMIT
  const oldBlob = sameBlobPath ? SAME_BLOB : OLD_BLOB
  const newBlob = sameBlobPath ? SAME_BLOB : NEW_BLOB
  const hunks = sameBlobPath ? [] : [diffHunk()]
  const reasons = shallowSame
    ? ['shallow_repository']
    : partialPath
      ? ['output_byte_limit_reached']
      : []
  const complete = reasons.length === 0
  const truncated = partialPath
  const shallow = shallowSame
  const outputBytes = sameBlobPath ? 0 : partialPath ? 262144 : 512
  const lineCount = sameBlobPath ? 0 : 4
  return {
    old_snapshot_id: oldPin,
    new_snapshot_id: newPin,
    mount: owner.mount,
    project_name: owner.name,
    old_recorded_commit: oldRecordedCommit,
    new_recorded_commit: owner.revision,
    workspace_path: workspacePath,
    repo_relative_path: repoRelativePath,
    path: repoRelativePath,
    old_commit: oldRecordedCommit,
    new_commit: owner.revision,
    old_blob: oldBlob,
    new_blob: newBlob,
    same_blob: sameBlobPath,
    context_lines: 3,
    max_output_bytes: 262144,
    max_lines: 2000,
    timeout_ms: 5000,
    hunks,
    output_bytes: outputBytes,
    line_count: lineCount,
    complete,
    truncated,
    shallow,
    diff_note: DIFF_NOTE,
    incomplete_reasons: reasons,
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
        files: 8,
        symbols: 0,
        refs: 0,
        indexed_files: 8,
      })
      return
    }
    if (p === '/api/v1/capabilities') {
      await success(capabilitiesBody(options))
      return
    }
    if (p === '/api/v1/workspace') {
      const custom =
        typeof options.workspace === 'function'
          ? await options.workspace(url)
          : options.workspace
      await fulfillMock(route, custom, workspaceBody())
      return
    }
    if (p === '/api/v1/tree') {
      const path = url.searchParams.get('path') ?? ''
      let entries: Array<Record<string, unknown>> = []
      if (path === '') {
        entries = REPOS.map((repo) => ({
          path: repo.mount,
          dir: true,
          lang: null,
        }))
      } else if (path === 'a') {
        entries = [{ path: 'a/src', dir: true, lang: null }]
      } else if (path === 'a/src') {
        entries = [
          { path: 'a/src/same.c', dir: false, lang: 'c' },
          { path: 'a/src/other.c', dir: false, lang: 'c' },
        ]
      }
      await success({
        snapshot_id: SNAPSHOT,
        entries,
        ...(url.searchParams.get('limit') !== null
          ? { complete: true, next_cursor: null }
          : {}),
      })
      return
    }
    if (p === '/api/v1/file') {
      const path = url.searchParams.get('path') ?? ''
      const pin = url.searchParams.get('snapshot_id') ?? SNAPSHOT
      const start = Number(url.searchParams.get('start_line') ?? '0')
      const requestedEnd = Number(url.searchParams.get('end_line') ?? '5000')
      const all = defaultFileLines(path)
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
    if (p === '/api/v1/file/history') {
      const path = url.searchParams.get('path') ?? ''
      const pin = url.searchParams.get('snapshot_id') ?? SNAPSHOT
      const fallback = {
        snapshot_id: pin,
        recorded_commit: '1'.repeat(40),
        path,
        limit: 20,
        max_commits_scanned: 256,
        max_output_bytes: 262144,
        entries: [],
        commits_scanned: 0,
        output_bytes: 0,
        complete: true,
        truncated: false,
        shallow: false,
        renames_followed: false,
        rename_boundary_note:
          'file history is for this literal repo-relative path only; renames are not followed, so earlier commits may exist under a different path',
        incomplete_reasons: [],
      }
      const custom =
        typeof options.singleHistory === 'function'
          ? await options.singleHistory(url)
          : options.singleHistory
      await fulfillMock(route, custom, fallback)
      return
    }
    if (p === '/api/v1/file/diff') {
      const custom =
        typeof options.fileDiff === 'function'
          ? await options.fileDiff(url)
          : options.fileDiff
      const path = url.searchParams.get('path') ?? ''
      const oldPin = url.searchParams.get('old_snapshot_id') ?? ''
      const newPin = url.searchParams.get('new_snapshot_id') ?? SNAPSHOT
      const fallback = {
        old_snapshot_id: oldPin,
        new_snapshot_id: newPin,
        path,
        old_commit: OLD_COMMIT,
        new_commit: REV_A,
        old_blob: OLD_BLOB,
        new_blob: NEW_BLOB,
        same_blob: false,
        context_lines: 3,
        max_output_bytes: 262144,
        max_lines: 2000,
        timeout_ms: 5000,
        hunks: [diffHunk()],
        output_bytes: 512,
        line_count: 4,
        complete: true,
        truncated: false,
        shallow: false,
        diff_note: DIFF_NOTE,
        incomplete_reasons: [],
      }
      await fulfillMock(route, custom, fallback)
      return
    }
    if (p === '/api/v1/file/mount-diff') {
      const delayMs =
        typeof options.mountDiffDelayMs === 'function'
          ? options.mountDiffDelayMs(url)
          : options.mountDiffDelayMs ?? 0
      await delay(delayMs)
      if (options.mountDiffGate) {
        await (typeof options.mountDiffGate === 'function'
          ? options.mountDiffGate(url)
          : options.mountDiffGate)
      }
      const custom =
        typeof options.mountDiff === 'function'
          ? await options.mountDiff(url)
          : options.mountDiff
      await fulfillMock(route, custom, mountDiffResponse(url))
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

function mountDiffRequests(records: ApiRequestRecord[]) {
  return requestsTo(records, '/api/v1/file/mount-diff')
}

function singleDeferredGate() {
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

async function openFileView(page: Page, path: string): Promise<string> {
  await page.goto(
    `./?path=${encodeURIComponent(path)}&line=1&snapshot_id=${encodeURIComponent(SNAPSHOT)}`,
  )
  await expect(page.locator('#filebar')).toContainText(path.split('/').pop() ?? path)
  await expect(page.locator('.cm-content')).toContainText(defaultFileLines(path)[0])
  return page.url()
}

test('capability triple gates entry and zero requests without borrowing file_diff_pair', async ({
  page,
}) => {
  const options: MockOptions = {
    fileDiffFeature: true,
    fileDiffPair: { old_snapshot_id: 'single-old-pin', new_snapshot_id: SNAPSHOT },
  }
  const requests = recordRequests(page)
  await installMocks(page, options)
  const variants: Array<[string, Partial<MockOptions>]> = [
    [
      'mount feature absent while single file_diff_pair is advertised',
      { mountDiffFeature: false },
    ],
    ['endpoint missing', { mountDiffEndpoint: false }],
    ['pair missing', { mountDiffPair: null }],
    [
      'pair extra field',
      {
        mountDiffPair: {
          old_snapshot_id: OLD_SNAPSHOT,
          new_snapshot_id: SNAPSHOT,
          root: '/tmp/secret',
        },
      },
    ],
    [
      'pair new mismatch',
      {
        mountDiffPair: {
          old_snapshot_id: OLD_SNAPSHOT,
          new_snapshot_id: 'other-generation',
        },
      },
    ],
    [
      'pair new padded',
      {
        mountDiffPair: {
          old_snapshot_id: OLD_SNAPSHOT,
          new_snapshot_id: ` ${SNAPSHOT}`,
        },
      },
    ],
    [
      'pair old empty',
      {
        mountDiffPair: {
          old_snapshot_id: '',
          new_snapshot_id: SNAPSHOT,
        },
      },
    ],
    ['capabilities snapshot mismatch', { capsSnapshotId: 'other-loaded-snapshot' }],
  ]
  for (const [label, patch] of variants) {
    Object.assign(options, {
      mountDiffFeature: true,
      mountDiffEndpoint: true,
      mountDiffPair: { old_snapshot_id: OLD_SNAPSHOT, new_snapshot_id: SNAPSHOT },
      capsSnapshotId: SNAPSHOT,
      ...patch,
    })
    requests.length = 0
    await openFileView(page, 'a/src/same.c')
    await expect(page.locator('.mount-diff-open'), label).toHaveCount(0)
    await expect(page.locator('.file-diff-open')).toHaveCount(1)
    await expect(page.locator('.cm-content')).toContainText('content for a/src/same.c')
    expect(mountDiffRequests(requests), label).toHaveLength(0)
    expect(
      requestsTo(requests, '/api/v1/workspace'),
      `${label}: invalid capability must not even fetch workspace`,
    ).toHaveLength(0)
  }
})

test('valid mount diff renders verified identity hunks text safely and exact request', async ({
  page,
}) => {
  const options: MockOptions = {
    fileDiffFeature: true,
    fileDiffPair: { old_snapshot_id: 'single-old-pin', new_snapshot_id: SNAPSHOT },
  }
  const requests = recordRequests(page)
  await installMocks(page, options)
  const initialUrl = await openFileView(page, 'a/src/same.c')
  await expect(page.locator('.mount-diff-open')).toHaveCount(1)
  await expect(page.locator('.file-diff-open')).toHaveCount(1)
  expect(mountDiffRequests(requests)).toHaveLength(0)
  expect(requestsTo(requests, '/api/v1/workspace')).toHaveLength(0)

  await page.locator('.mount-diff-open').click()
  await expect(page.locator('.mount-diff-panel .mount-diff-body')).toHaveCount(1)
  expect(page.url()).toBe(initialUrl)
  const diffRequests = mountDiffRequests(requests)
  expect(diffRequests).toHaveLength(1)
  expect(diffRequests[0].method).toBe('GET')
  expect(diffRequests[0].postData).toBeNull()
  const diffUrl = diffRequests[0].url
  expect([...diffUrl.searchParams.keys()].sort()).toEqual([
    'new_snapshot_id',
    'old_snapshot_id',
    'path',
  ])
  expect(diffUrl.searchParams.get('old_snapshot_id')).toBe(OLD_SNAPSHOT)
  expect(diffUrl.searchParams.get('new_snapshot_id')).toBe(SNAPSHOT)
  expect(diffUrl.searchParams.get('path')).toBe('a/src/same.c')
  expect(diffUrl.searchParams.has('max_output_bytes')).toBe(false)
  expect(diffUrl.searchParams.has('max_lines')).toBe(false)
  expect(diffUrl.searchParams.has('timeout_ms')).toBe(false)
  const workspaceRequests = requestsTo(requests, '/api/v1/workspace')
  expect(workspaceRequests).toHaveLength(1)
  expect(workspaceRequests[0].url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  const panel = page.locator('.mount-diff-panel')
  await expect(panel).toHaveAttribute('data-mount', 'a')
  await expect(panel).toHaveAttribute('data-project-name', 'shared/project')
  await expect(panel).toHaveAttribute('data-old-snapshot-id', OLD_SNAPSHOT)
  await expect(panel).toHaveAttribute('data-new-snapshot-id', SNAPSHOT)
  await expect(panel).toHaveAttribute('data-workspace-path', 'a/src/same.c')
  await expect(panel).toHaveAttribute('data-repo-relative-path', 'src/same.c')
  const body = page.locator('.mount-diff-body')
  await expect(body).toHaveAttribute('data-old-recorded-commit', OLD_COMMIT)
  await expect(body).toHaveAttribute('data-new-recorded-commit', REV_A)
  await expect(body).toHaveAttribute('data-same-blob', 'false')
  await expect(body).toHaveAttribute('data-output-bytes', '512')
  await expect(body).toHaveAttribute('data-line-count', '4')
  const text = await panel.innerText()
  expect(text).toContain('old snapshot')
  expect(text).toContain(OLD_SNAPSHOT)
  expect(text).toContain(SNAPSHOT)
  expect(text).toContain('Mount: a')
  expect(text).toContain('Project: shared/project')
  expect(text).toContain('Workspace path: a/src/same.c')
  expect(text).toContain('Repo-relative path: src/same.c')
  expect(text).toContain(OLD_COMMIT)
  expect(text).toContain(REV_A)
  expect(text).toContain('@@ -1,3 +1,3 @@')
  expect(text).toContain('int old_value(void) { return 10; }')
  expect(text).toContain('<img src=x onerror="window.__mountDiffXss=1">')
  expect(text).toContain('Complete mount diff')
  await expect(page.locator('.mount-diff-hunk')).toHaveCount(1)
  await expect(page.locator('.mount-diff-line')).toHaveCount(4)
  await expect(page.locator('.mount-diff-line-deletion .mount-diff-line-marker')).toHaveText('-')
  await expect(page.locator('.mount-diff-line-addition .mount-diff-line-marker')).toHaveText('+')
  await expect(page.locator('.mount-diff-panel img')).toHaveCount(0)
  expect(await page.evaluate(() => (window as unknown as { __mountDiffXss?: number }).__mountDiffXss)).toBeUndefined()
  await expect(page.locator('.cm-content')).toContainText('content for a/src/same.c')
  await expect(page.locator('.file-diff-open')).toHaveCount(1)

  await page.locator('.mount-diff-close').click()
  await expect(page.locator('.mount-diff-panel')).toHaveCount(0)
  await expect(page.locator('.xref-empty')).toHaveCount(1)
  await expect(page.locator('.cm-content')).toContainText('content for a/src/same.c')
})

test('A=A same blob, partial cap, shallow same blob and special path stay distinct', async ({
  page,
}) => {
  const options: MockOptions = {
    mountDiffPair: { old_snapshot_id: SNAPSHOT, new_snapshot_id: SNAPSHOT },
  }
  const requests = recordRequests(page)
  await installMocks(page, options)
  await openFileView(page, 'a/src/same.c')
  await page.locator('.mount-diff-open').click()
  await expect(page.locator('.mount-diff-same-blob')).toHaveCount(1)
  await expect(page.locator('.mount-diff-hunk')).toHaveCount(0)
  await expect(page.locator('.mount-diff-empty')).toHaveCount(0)
  await expect(page.locator('.mount-diff-body')).toHaveAttribute('data-same-blob', 'true')
  await expect(page.locator('.mount-diff-panel')).toHaveAttribute(
    'data-old-snapshot-id',
    SNAPSHOT,
  )
  await expect(page.locator('.mount-diff-panel')).toHaveAttribute(
    'data-new-snapshot-id',
    SNAPSHOT,
  )
  const aa = mountDiffRequests(requests).at(-1)!
  expect(aa.url.searchParams.get('old_snapshot_id')).toBe(SNAPSHOT)
  expect(aa.url.searchParams.get('new_snapshot_id')).toBe(SNAPSHOT)
  expect(aa.url.searchParams.get('path')).toBe('a/src/same.c')

  options.mountDiffPair = { old_snapshot_id: OLD_SNAPSHOT, new_snapshot_id: SNAPSHOT }
  await openFileView(page, 'a/src/partial.c')
  await page.locator('.mount-diff-open').click()
  await expect(page.locator('.mount-diff-partial')).toHaveCount(1)
  await expect(page.locator('.mount-diff-partial-output_byte_limit_reached')).toHaveCount(1)
  await expect(page.locator('.mount-diff-partial-cap')).toContainText(
    'output_byte_limit_reached',
  )
  await expect(page.locator('.mount-diff-body')).toHaveAttribute('data-complete', 'false')
  await expect(page.locator('.mount-diff-body')).toHaveAttribute('data-truncated', 'true')
  await expect(page.locator('.mount-diff-hunk')).toHaveCount(1)
  await expect(page.locator('.mount-diff-empty')).toHaveCount(0)
  await expect(page.locator('.mount-diff-empty-partial')).toHaveCount(0)

  await openFileView(page, 'a/src/shallow.c')
  await page.locator('.mount-diff-open').click()
  await expect(page.locator('.mount-diff-same-blob')).toHaveCount(1)
  await expect(page.locator('.mount-diff-partial-shallow')).toHaveCount(1)
  await expect(page.locator('.mount-diff-partial-shallow_repository')).toHaveCount(1)
  await expect(page.locator('.mount-diff-body')).toHaveAttribute('data-truncated', 'false')
  await expect(page.locator('.mount-diff-body')).toHaveAttribute('data-shallow', 'true')
  await expect(page.locator('.mount-diff-body')).toHaveAttribute('data-complete', 'false')

  const special = 'special +%/src/中文 空格+%2B.c'
  await openFileView(page, special)
  await page.locator('.mount-diff-open').click()
  await expect(page.locator('.mount-diff-panel')).toHaveAttribute(
    'data-workspace-path',
    special,
  )
  await expect(page.locator('.mount-diff-panel')).toHaveAttribute('data-mount', 'special +%')
  const specialReq = mountDiffRequests(requests).at(-1)!
  expect(specialReq.url.searchParams.get('path')).toBe(special)
  expect(
    specialReq.rawUrl.split('path=')[1].split('&')[0],
  ).toBe(encodeURIComponent(special))
  await expect(page.locator('.mount-diff-panel')).toContainText('shared/project/special')
  await expect(page.locator('.mount-diff-body')).toHaveAttribute('data-complete', 'true')
})

test('typed errors, busy, HTML fallback and malformed contract states are non-success and usable', async ({
  page,
}) => {
  const options: MockOptions = {}
  const requests = recordRequests(page)
  await installMocks(page, options)
  const cases: Array<{
    label: string
    mock: MockResponse
    className: string
    code?: string
    status?: string
    detail?: string
  }> = [
    {
      label: 'busy 503',
      mock: {
        status: 503,
        json: { error: 'busy queue timeout', code: 'busy', retryable: true },
      },
      className: '.mount-diff-typed-error.mount-diff-busy',
      code: 'busy',
      status: '503',
    },
    {
      label: 'snapshot 409',
      mock: {
        status: 409,
        json: { error: 'snapshot pin mismatch', code: 'snapshot_mismatch', retryable: false },
      },
      className: '.mount-diff-typed-error.mount-diff-snapshot-mismatch',
      code: 'snapshot_mismatch',
      status: '409',
    },
    {
      label: 'authorization 409',
      mock: {
        status: 409,
        json: {
          error: 'mount authorization unavailable',
          code: 'mount_file_authorization_unavailable',
          retryable: false,
        },
      },
      className: '.mount-diff-typed-error',
      code: 'mount_file_authorization_unavailable',
      status: '409',
    },
    {
      label: 'mode-only unsupported 409',
      mock: {
        status: 409,
        json: {
          error: 'file diff unsupported change',
          code: 'file_diff_unsupported_change',
          retryable: false,
        },
      },
      className: '.mount-diff-typed-error',
      code: 'file_diff_unsupported_change',
      status: '409',
    },
    {
      label: 'uncaptured 409',
      mock: {
        status: 409,
        json: {
          error: 'mount file provenance unavailable',
          code: 'mount_file_uncaptured',
          retryable: false,
        },
      },
      className: '.mount-diff-typed-error',
      code: 'mount_file_uncaptured',
      status: '409',
    },
    {
      label: 'html fallback 404',
      mock: {
        status: 404,
        contentType: 'text/html',
        body: '<!doctype html><html><body>SPA</body></html>',
      },
      className: '.mount-diff-html-fallback',
      code: 'mount_diff_html_fallback',
      status: '404',
    },
    {
      label: 'malformed non-JSON 200',
      mock: { status: 200, contentType: 'text/plain', body: 'not json' },
      className: '.mount-diff-provenance-unavailable',
      code: 'mount_diff_provenance_unconfirmed',
      detail: 'malformed_success',
    },
  ]
  for (const testCase of cases) {
    options.mountDiff = testCase.mock
    await openFileView(page, 'a/src/same.c')
    await page.locator('.mount-diff-open').click()
    const box = page.locator(testCase.className)
    await expect(box, testCase.label).toHaveCount(1)
    if (testCase.code) await expect(box).toHaveAttribute('data-error-code', testCase.code)
    if (testCase.status) await expect(box).toHaveAttribute('data-http-status', testCase.status)
    if (testCase.detail) await expect(box).toHaveAttribute('data-detail-code', testCase.detail)
    await expect(page.locator('.mount-diff-hunk')).toHaveCount(0)
    await expect(page.locator('.cm-content')).toContainText('content for a/src/same.c')
    expect(requestsTo(requests, '/api/v1/file/diff'), testCase.label).toHaveLength(0)
    expect(requestsTo(requests, '/api/v1/file/history'), testCase.label).toHaveLength(0)
  }
})

test('strict closed response validation rejects forged or inconsistent success payloads', async ({
  page,
}) => {
  const options: MockOptions = {}
  await installMocks(page, options)
  const cases: Array<{ label: string; mutate: (r: Record<string, unknown>) => void; detail: string }> = [
    {
      label: 'extra root field',
      mutate: (r) => {
        r.root = '/tmp/secret'
      },
      detail: 'malformed_success',
    },
    {
      label: 'missing project',
      mutate: (r) => {
        delete r.project_name
      },
      detail: 'malformed_success',
    },
    {
      label: 'wrong new snapshot',
      mutate: (r) => {
        r.new_snapshot_id = 'other'
      },
      detail: 'snapshot_id_mismatch',
    },
    {
      label: 'wrong mount',
      mutate: (r) => {
        r.mount = 'a2'
      },
      detail: 'mount_mismatch',
    },
    {
      label: 'wrong project',
      mutate: (r) => {
        r.project_name = 'other/project'
      },
      detail: 'project_name_mismatch',
    },
    {
      label: 'wrong new recorded commit',
      mutate: (r) => {
        r.new_recorded_commit = '2'.repeat(40)
        r.new_commit = '2'.repeat(40)
      },
      detail: 'recorded_commit_mismatch',
    },
    {
      label: 'wrong workspace path',
      mutate: (r) => {
        r.workspace_path = 'a/src/other.c'
      },
      detail: 'workspace_path_mismatch',
    },
    {
      label: 'wrong repo relative path',
      mutate: (r) => {
        r.repo_relative_path = 'src/other.c'
        r.path = 'src/other.c'
      },
      detail: 'repo_relative_path_mismatch',
    },
    {
      label: 'path not equal repo relative',
      mutate: (r) => {
        r.path = 'src/other.c'
      },
      detail: 'path_mismatch',
    },
    {
      label: 'commit not equal recorded',
      mutate: (r) => {
        r.old_commit = '2'.repeat(40)
      },
      detail: 'commit_mismatch',
    },
    {
      label: 'same_blob lie',
      mutate: (r) => {
        r.same_blob = true
      },
      detail: 'same_blob_invalid',
    },
    {
      label: 'budget mutated',
      mutate: (r) => {
        r.max_output_bytes = 262145
      },
      detail: 'budget_invalid',
    },
    {
      label: 'diff note mutated',
      mutate: (r) => {
        r.diff_note = 'forged'
      },
      detail: 'diff_note_invalid',
    },
    {
      label: 'hunk header mismatch',
      mutate: (r) => {
        const hunk = (r.hunks as Array<Record<string, unknown>>)[0]
        hunk.header = '@@ -1,2 +1,2 @@'
      },
      detail: 'hunks_invalid',
    },
    {
      label: 'bad line coordinate',
      mutate: (r) => {
        const hunk = (r.hunks as Array<Record<string, unknown>>)[0]
        const line = (hunk.lines as Array<Record<string, unknown>>)[1]
        line.old_line = 99
      },
      detail: 'lines_invalid',
    },
    {
      label: 'output bytes below raw lower bound',
      mutate: (r) => {
        r.output_bytes = 1
      },
      detail: 'output_bytes_invalid',
    },
    {
      label: 'complete flag inconsistent',
      mutate: (r) => {
        r.complete = false
      },
      detail: 'flags_invalid',
    },
    {
      label: 'reason order invalid',
      mutate: (r) => {
        r.complete = false
        r.truncated = true
        r.incomplete_reasons = ['line_limit_reached', 'output_byte_limit_reached']
        r.output_bytes = 262144
      },
      detail: 'reasons_invalid',
    },
  ]
  for (const testCase of cases) {
    options.mountDiff = (url) => {
      const response = mountDiffResponse(url)
      testCase.mutate(response)
      return { json: response }
    }
    await openFileView(page, 'a/src/same.c')
    await page.locator('.mount-diff-open').click()
    const box = page.locator('.mount-diff-provenance-unavailable')
    await expect(box, testCase.label).toHaveCount(1)
    await expect(box, testCase.label).toHaveAttribute('data-detail-code', testCase.detail)
    await expect(page.locator('.mount-diff-hunk'), testCase.label).toHaveCount(0)
    await expect(page.locator('.mount-diff-same-blob'), testCase.label).toHaveCount(0)
    await expect(page.locator('.cm-content'), testCase.label).toContainText(
      'content for a/src/same.c',
    )
  }
})

test('late response dropped on close/navigation, duplicate click deduped, independent panels coexist', async ({
  page,
}) => {
  const options: MockOptions = {
    fileDiffFeature: true,
    fileDiffPair: { old_snapshot_id: 'single-old-pin', new_snapshot_id: SNAPSHOT },
  }
  const requests = recordRequests(page)
  await installMocks(page, options)
  const gate = singleDeferredGate()
  options.mountDiffGate = async (url) => {
    gate.markStarted()
    await gate.promise
  }
  await openFileView(page, 'a/src/same.c')
  await page.locator('.mount-diff-open').click()
  await gate.started
  await page.locator('.mount-diff-open').click()
  expect(mountDiffRequests(requests)).toHaveLength(1)
  await page.locator('.mount-diff-close').click()
  gate.release()
  await page.waitForTimeout(100)
  await expect(page.locator('.mount-diff-panel')).toHaveCount(0)
  await expect(page.locator('.mount-diff-body')).toHaveCount(0)
  await expect(page.locator('.xref-empty')).toHaveCount(1)
  await expect(page.locator('.cm-content')).toContainText('content for a/src/same.c')

  const gate2 = singleDeferredGate()
  options.mountDiffGate = async () => {
    gate2.markStarted()
    await gate2.promise
  }
  await openFileView(page, 'a/src/same.c')
  await page.locator('.mount-diff-open').click()
  await gate2.started
  // Navigate away in-app to the directory (same page) then release the stale
  // response; it must not revive into the new context.
  await page.locator('#filebar .file-link').first().click()
  await expect(page.locator('.mount-diff-panel')).toHaveCount(0)
  gate2.release()
  await page.waitForTimeout(100)
  await expect(page.locator('.mount-diff-body')).toHaveCount(0)

  options.mountDiffGate = undefined
  await openFileView(page, 'a/src/same.c')
  await page.locator('.mount-diff-open').click()
  await expect(page.locator('.mount-diff-body')).toHaveCount(1)
  await page.locator('.file-diff-open').click()
  await expect(page.locator('.mount-diff-panel')).toHaveCount(0)
  await expect(page.locator('.file-diff-panel')).toHaveCount(1)
  await page.locator('.mount-diff-open').click()
  await expect(page.locator('.file-diff-panel')).toHaveCount(0)
  await expect(page.locator('.mount-diff-body')).toHaveCount(1)
})
