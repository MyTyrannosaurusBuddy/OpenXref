import { expect, test, type Page } from '@playwright/test'

// Issue #302 hermetic browser tests for the Web exact-basename explicit mount
// selector. These run against a mocked /api/v1/* fixture in the hermetic
// `npm run test:ui` suite. Real Git/TCP/Chromium coverage lives in
// web-basename-mount-real.e2e.ts.

const SNAPSHOT = 'fixture-basename-mount-snap-1'
const LITERAL = '重复 文件%_名.c'
const SPECIAL_MOUNT = 'z target+100% 中文 %2B 空格'
const SPECIAL_MOUNT_ENCODED = encodeURIComponent(SPECIAL_MOUNT)

interface MountFixture {
  mount: string
  name: string
}

// Same project name across mounts, parent/nested/neighbor, legal spaces,
// Unicode NFC/NFD-independent literal spellings, '+' and literal '%2B'.
const MOUNTS: MountFixture[] = [
  { mount: 'a', name: 'shared/project' },
  { mount: 'a/tools', name: 'shared/project' },
  { mount: 'a2', name: 'shared/project' },
  { mount: 'b', name: 'shared/project' },
  { mount: 'vendor dir+50% 空格', name: 'shared/project' },
  { mount: SPECIAL_MOUNT, name: 'shared/project' },
]
const SUBSET_MOUNTS: MountFixture[] = [
  { mount: 'a/tools', name: 'shared/project' },
  { mount: SPECIAL_MOUNT, name: 'shared/project' },
]

function compareUtf8(a: string, b: string): number {
  return Buffer.compare(Buffer.from(a, 'utf8'), Buffer.from(b, 'utf8'))
}

function binarySearchProbes(sortedMounts: string[], target: string): number {
  let lo = 0
  let hi = sortedMounts.length
  let probes = 0
  while (lo < hi) {
    const mid = lo + Math.floor((hi - lo) / 2)
    probes += 1
    const current = sortedMounts[mid]
    if (current < target) lo = mid + 1
    else if (current > target) hi = mid
    else return probes
  }
  return probes
}

function workFor(
  mounts: string[],
  mount: string,
  truncated: boolean,
  returned: number,
  limit = 20,
  selected = false,
): Record<string, unknown> {
  const sorted = [...mounts].sort(compareUtf8)
  const probes =
    binarySearchProbes(sorted, mount) +
    (selected ? binarySearchProbes(sorted, mount) : 0)
  return {
    algorithm: 'sorted_basename_mount_bucket_lookup',
    selector_validation_probes: probes,
    mount_scope_lookups: 1,
    bucket_lookups: 1,
    ownership_checks: 0,
    candidate_entries_accessed: truncated ? limit + 1 : returned,
    path_comparisons: 0,
    entries_returned: returned,
  }
}

function fileRow(path: string, lang = 'c') {
  return { path, lang, size: path.length, mtime: 1700000000000 }
}

function scopedBasenameBody(options: {
  snapshot?: string
  mount: string
  basename: string
  paths?: string[]
  truncated?: boolean
  limit?: number
  mounts?: string[]
  selected?: boolean
  lang?: string
}): Record<string, unknown> {
  const snapshot = options.snapshot ?? SNAPSHOT
  const limit = options.limit ?? 20
  const paths =
    options.paths ??
    (options.basename === 'missing.c'
      ? []
      : options.basename === 'many.c'
        ? Array.from(
            { length: limit },
            (_, index) =>
              `${options.mount}/d${String(index).padStart(2, '0')}/${options.basename}`,
          )
        : [`${options.mount}/src/${options.basename}`])
  const truncated =
    options.truncated ??
    (options.basename === 'many.c' && paths.length === limit)
  const mounts = options.mounts ?? MOUNTS.map((m) => m.mount)
  return {
    snapshot_id: snapshot,
    mount: options.mount,
    basename: options.basename,
    limit,
    files: paths.map((path) => fileRow(path, options.lang ?? 'c')),
    truncated,
    work: workFor(
      mounts,
      options.mount,
      truncated,
      paths.length,
      limit,
      options.selected ?? false,
    ),
  }
}

function unscopedBasenameBody(
  snapshot: string,
  basename: string,
  paths?: string[],
  truncated = false,
  limit = 20,
): Record<string, unknown> {
  const files =
    paths ??
    (basename === 'missing.c' ? [] : [`a/src/${basename}`])
  return {
    snapshot_id: snapshot,
    basename,
    limit,
    files: files.map((path) => fileRow(path)),
    truncated,
  }
}

function workspaceBody(
  snapshot: string,
  mounts: MountFixture[] = MOUNTS,
  selection: Record<string, unknown> | null = null,
) {
  return {
    snapshot_id: snapshot,
    generation: snapshot,
    repositories: mounts.map((m) => ({
      name: m.name,
      mount: m.mount,
      files: 1,
    })),
    selection,
  }
}

function subsetSelection(mounts: MountFixture[] = SUBSET_MOUNTS) {
  return {
    schema_version: 1,
    kind: 'openxref-manifest-mount-subset',
    mode: 'explicit_mounts',
    selected_mounts: mounts.map((m) => m.mount).sort(compareUtf8),
    captured_files: mounts.length,
  }
}

interface MockResponse {
  status?: number
  json: Record<string, unknown>
}

interface MockOptions {
  snapshotId?: () => string
  mounts?: MountFixture[]
  workspace?: MockResponse | ((url: URL) => MockResponse)
  workspaceDelayMs?: number | ((url: URL) => number)
  workspaceGate?: Promise<void> | ((url: URL) => Promise<void>)
  fileBasenameCapability?: boolean
  fileBasename?:
    | MockResponse
    | ((url: URL) => MockResponse | undefined)
  fileBasenameDelayMs?: number | ((url: URL) => number)
  fileBasenameGate?: Promise<void> | ((url: URL) => Promise<void>)
  /** Whether default workspace advertises the SUBSET_MOUNTS selection. */
  subset?: boolean
}

async function delay(ms: number) {
  if (ms > 0) await new Promise((resolve) => setTimeout(resolve, ms))
}

async function installBasenameMountMocks(
  page: Page,
  options: MockOptions = {},
) {
  await page.route('**/api/v1/**', async (route) => {
    const url = new URL(route.request().url())
    const p = url.pathname.replace(/^\/openxref/, '')
    const snapshotNow = options.snapshotId?.() ?? SNAPSHOT
    if (p === '/api/v1/stats') {
      const pinned = url.searchParams.get('snapshot_id')
      if (pinned && pinned !== snapshotNow) {
        await route.fulfill({
          status: 409,
          json: {
            error: `snapshot ${pinned} is not the loaded snapshot ${snapshotNow}`,
            code: 'snapshot_mismatch',
            retryable: false,
          },
        })
        return
      }
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          generation: snapshotNow,
          files: 2,
          symbols: 0,
          refs: 0,
          indexed_files: 2,
        },
      })
      return
    }
    if (p === '/api/v1/capabilities') {
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          endpoints: [
            '/api/v1/capabilities',
            '/api/v1/stats',
            '/api/v1/files/basename',
            '/api/v1/files/prefix',
          ],
          limits: { tree_page_size_max: 500 },
          features: {
            tree_direct_children_pagination: true,
            file_history: false,
            directory_history: false,
            file_blame: false,
            file_diff: false,
            file_basename_top_k: options.fileBasenameCapability !== false,
            file_basename_prefix_top_k: true,
            symbol_name_prefix_top_k: true,
            symbol_name_substring_top_k: true,
            symbol_name_qualified_top_k: true,
            symbol_location_by_id: true,
          },
        },
      })
      return
    }
    if (p === '/api/v1/tree') {
      const path = url.searchParams.get('path') ?? ''
      const entries =
        path === ''
          ? [{ path: 'src', dir: true, lang: null }]
          : path === 'src'
            ? [{ path: 'src/file.c', dir: false, lang: 'c' }]
            : []
      if (url.searchParams.get('limit') !== null) {
        await route.fulfill({
          json: {
            snapshot_id: snapshotNow,
            entries,
            complete: true,
            next_cursor: null,
          },
        })
      } else {
        await route.fulfill({ json: { snapshot_id: snapshotNow, entries } })
      }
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
          ? options.workspace(url)
          : options.workspace
      if (custom) {
        await route.fulfill({
          status: custom.status ?? 200,
          json: custom.json,
        })
        return
      }
      const pin = url.searchParams.get('snapshot_id') ?? snapshotNow
      if (options.subset) {
        await route.fulfill({
          json: workspaceBody(pin, SUBSET_MOUNTS, subsetSelection()),
        })
        return
      }
      await route.fulfill({
        json: workspaceBody(pin, options.mounts ?? MOUNTS),
      })
      return
    }
    if (p === '/api/v1/files/basename') {
      const delayMs =
        typeof options.fileBasenameDelayMs === 'function'
          ? options.fileBasenameDelayMs(url)
          : options.fileBasenameDelayMs ?? 0
      await delay(delayMs)
      if (options.fileBasenameGate) {
        await (typeof options.fileBasenameGate === 'function'
          ? options.fileBasenameGate(url)
          : options.fileBasenameGate)
      }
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
      const pin = url.searchParams.get('snapshot_id') ?? snapshotNow
      const basename = url.searchParams.get('basename') ?? ''
      const mount = url.searchParams.get('mount')
      if (mount !== null) {
        const mounts = options.subset
          ? SUBSET_MOUNTS.map((m) => m.mount)
          : (options.mounts ?? MOUNTS).map((m) => m.mount)
        await route.fulfill({
          json: scopedBasenameBody({
            snapshot: pin,
            mount,
            basename,
            mounts,
            selected: options.subset === true,
          }),
        })
        return
      }
      await route.fulfill({
        json: unscopedBasenameBody(pin, basename),
      })
      return
    }
    if (p === '/api/v1/files/basename-prefix') {
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          prefix: url.searchParams.get('prefix') ?? '',
          limit: 20,
          files: [],
          truncated: false,
        },
      })
      return
    }
    if (p === '/api/v1/files/prefix') {
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          prefix: url.searchParams.get('prefix') ?? '',
          files: [],
          next_cursor: null,
          truncated: false,
          complete: true,
        },
      })
      return
    }
    if (p === '/api/v1/files') {
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          files: [fileRow('src/file.c')],
          next_offset: null,
          complete: true,
        },
      })
      return
    }
    if (p === '/api/v1/search') {
      const q = url.searchParams.get('q') ?? ''
      const mount = url.searchParams.get('mount')
      const body: Record<string, unknown> = {
        snapshot_id: snapshotNow,
        hits: [
          {
            path: `${mount ?? 'a'}/src/same.c`,
            kind: 'reference',
            text: `hit ${mount ?? 'all'} ${q}`,
            start_line: 0,
            start_character: 0,
            end_line: 0,
            end_character: 4,
            start_byte: 0,
            end_byte: 4,
            highlight_start: null,
            highlight_end: null,
          },
        ],
        next_offset: null,
        complete: true,
        truncated: false,
        candidate_files: 1,
        scanned_files: 1,
        full_scan: false,
      }
      if (mount !== null && url.searchParams.get('scope_evidence') === '1') {
        body.mount = mount
      }
      await route.fulfill({ json: body })
      return
    }
    if (p === '/api/v1/symbols') {
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          symbols: [],
          next_offset: null,
          complete: true,
        },
      })
      return
    }
    if (p === '/api/v1/symbols/name-prefix') {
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
    if (p === '/api/v1/file') {
      const path = url.searchParams.get('path') ?? ''
      const pin = url.searchParams.get('snapshot_id') ?? snapshotNow
      const start = Number(url.searchParams.get('start_line') ?? '0')
      const requestedEnd = Number(url.searchParams.get('end_line') ?? '5000')
      const lines = ['int fixture(void);', '/* second line */']
      const end = Math.min(start + lines.length, requestedEnd)
      const slice = lines.slice(0, Math.max(0, end - start))
      await route.fulfill({
        json: {
          snapshot_id: pin,
          path,
          lang: 'c',
          encoding: 'utf-8-lossy',
          start_line: start,
          end_line: start + slice.length,
          total_lines: lines.length,
          lines: slice,
        },
      })
      return
    }
    if (p === '/api/v1/file/symbols') {
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          path: url.searchParams.get('path') ?? '',
          symbols: [],
          truncated: false,
        },
      })
      return
    }
    if (p === '/api/v1/xref/spans' || p === '/api/v1/xref') {
      const path = url.searchParams.get('path') ?? ''
      const start = Number(url.searchParams.get('start_line') ?? '0')
      const end = Number(url.searchParams.get('end_line') ?? '2')
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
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
        },
      })
      return
    }
    if (p === '/api/v1/refs') {
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          references: [],
          next_offset: null,
          complete: true,
        },
      })
      return
    }
    await route.fulfill({ status: 404, json: { error: `unmocked ${p}` } })
  })
}

function apiRequests(page: Page): string[] {
  const urls: string[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    const p = url.pathname.replace(/^\/openxref/, '')
    if (p.startsWith('/api/v1/')) urls.push(request.url())
  })
  return urls
}

function pathOf(raw: string): string {
  return new URL(raw).pathname.replace(/^\/openxref/, '')
}

function urlsOf(requests: string[], path: string): URL[] {
  return requests
    .filter((raw) => pathOf(raw) === path)
    .map((raw) => new URL(raw))
}

function basenameRequests(requests: string[]): URL[] {
  return urlsOf(requests, '/api/v1/files/basename')
}

function deferredGate(): { promise: Promise<void>; release: () => void } {
  let release!: () => void
  const promise = new Promise<void>((resolve) => {
    release = resolve
  })
  return { promise, release }
}

async function openApp(page: Page) {
  await page.goto('./')
  await expect(page.locator('#stats')).toContainText('2 files')
}

test('basename mode discovers pinned workspace mounts, keeps All mounts unscoped and renders validated scoped rows with once-encoded mount plus history', async ({
  page,
}) => {
  const requests = apiRequests(page)
  await installBasenameMountMocks(page)
  await openApp(page)

  await page.selectOption('#search-mode', 'basename')
  const mountWrap = page.locator('#search-mount-wrap')
  const mountSelect = page.locator('#search-mount')
  await expect(mountWrap).toBeVisible()
  await expect(mountSelect).toBeVisible()
  await expect(mountSelect).toHaveAttribute(
    'aria-label',
    'Exact filename mount scope',
  )
  await expect(mountSelect).toHaveValue('')
  await expect(page.locator('#search-mount-clear')).toBeHidden()
  const options = await mountSelect.locator('option').evaluateAll((els) =>
    els.map((el) => ({
      value: (el as HTMLOptionElement).value,
      text: (el.textContent ?? '').trim(),
    })),
  )
  expect(options.map((option) => option.value)).toEqual([
    '',
    ...MOUNTS.map((mount) => mount.mount),
  ])
  expect(options[0].text).toBe('All mounts')
  for (const option of options.slice(1)) {
    expect(option.text).toContain(option.value)
    expect(option.text).toContain('shared/project')
  }
  const workspaceRequests = urlsOf(requests, '/api/v1/workspace')
  expect(workspaceRequests).toHaveLength(1)
  expect([...workspaceRequests[0].searchParams.keys()]).toEqual([
    'snapshot_id',
  ])
  expect(workspaceRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // Default All mounts: byte-for-byte legacy unscoped five-field request.
  await page.locator('#search').fill(LITERAL)
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `a/src/${LITERAL}`,
  ])
  await expect(page.locator('.basename-scope')).toHaveCount(0)
  let sent = basenameRequests(requests)
  expect(sent).toHaveLength(1)
  expect([...sent[0].searchParams.keys()].sort()).toEqual([
    'basename',
    'snapshot_id',
  ])
  expect(sent[0].searchParams.get('basename')).toBe(LITERAL)
  expect(sent[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page.url()).searchParams.has('mount')).toBe(false)

  // Explicit selection adds once-encoded raw mount + exact pin only.
  await mountSelect.selectOption(SPECIAL_MOUNT)
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `${SPECIAL_MOUNT}/src/${LITERAL}`,
  ])
  await expect(page.locator('.basename-scope')).toContainText(
    `Exact filename scope: ${SPECIAL_MOUNT}`,
  )
  await expect(page.locator('.basename-scope')).toHaveAttribute(
    'data-mount',
    SPECIAL_MOUNT,
  )
  await expect(page.locator('.meta')).toContainText(`mount ${SPECIAL_MOUNT}`)
  await expect(page.locator('#search-mount-clear')).toBeVisible()
  sent = basenameRequests(requests)
  expect(sent).toHaveLength(2)
  const rawScoped = requests.filter(
    (raw) => pathOf(raw) === '/api/v1/files/basename',
  )[1]
  expect([...sent[1].searchParams.keys()].sort()).toEqual([
    'basename',
    'mount',
    'snapshot_id',
  ])
  expect(sent[1].searchParams.get('basename')).toBe(LITERAL)
  expect(sent[1].searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(sent[1].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(sent[1].searchParams.has('limit')).toBe(false)
  expect(rawScoped).toContain(`mount=${SPECIAL_MOUNT_ENCODED}`)
  expect(rawScoped).not.toContain(
    encodeURIComponent(SPECIAL_MOUNT_ENCODED),
  )
  let url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe(LITERAL)
  expect(url.searchParams.get('mode')).toBe('basename')
  expect(url.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // Keyboard/click opens the verified response pin/path; Back restores the
  // same scoped URL and re-runs exactly one scoped basename request.
  await page.locator('#search').focus()
  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.basename-hit').first()).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(page.locator('#filebar')).toContainText(
    `${SPECIAL_MOUNT}/src/${LITERAL}`,
  )
  expect(
    urlsOf(requests, '/api/v1/file').some(
      (req) =>
        req.searchParams.get('path') === `${SPECIAL_MOUNT}/src/${LITERAL}` &&
        req.searchParams.get('snapshot_id') === SNAPSHOT,
    ),
  ).toBe(true)
  await page.goBack()
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `${SPECIAL_MOUNT}/src/${LITERAL}`,
  ])
  await expect(page.locator('.basename-scope')).toContainText(SPECIAL_MOUNT)
  expect(basenameRequests(requests)).toHaveLength(3)
  expect(basenameRequests(requests)[2].searchParams.get('mount')).toBe(
    SPECIAL_MOUNT,
  )
  expect(new URL(page.url()).searchParams.get('mount')).toBe(SPECIAL_MOUNT)

  // Explicit clear → All mounts sends exactly one unscoped five-field request;
  // Back/Forward restore scoped/unscoped history entries without leaking mount.
  await page.locator('#search-mount-clear').click()
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `a/src/${LITERAL}`,
  ])
  await expect(page.locator('.basename-scope')).toHaveCount(0)
  await expect(page.locator('#search-mount-clear')).toBeHidden()
  sent = basenameRequests(requests)
  expect(sent).toHaveLength(4)
  expect([...sent[3].searchParams.keys()].sort()).toEqual([
    'basename',
    'snapshot_id',
  ])
  expect(sent[3].searchParams.has('mount')).toBe(false)
  url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe(LITERAL)
  expect(url.searchParams.get('mode')).toBe('basename')
  expect(url.searchParams.has('mount')).toBe(false)
  expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  const beforeHistory = basenameRequests(requests).length
  await page.goBack()
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `${SPECIAL_MOUNT}/src/${LITERAL}`,
  ])
  await expect.poll(() => basenameRequests(requests).length).toBe(
    beforeHistory + 1,
  )
  expect(basenameRequests(requests).at(-1)!.searchParams.get('mount')).toBe(
    SPECIAL_MOUNT,
  )
  expect(new URL(page.url()).searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  await page.goForward()
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `a/src/${LITERAL}`,
  ])
  await expect.poll(() => basenameRequests(requests).length).toBe(
    beforeHistory + 2,
  )
  const forwardReq = basenameRequests(requests).at(-1)!
  expect(forwardReq.searchParams.has('mount')).toBe(false)
  expect(new URL(page.url()).searchParams.has('mount')).toBe(false)
})

test('pending scoped basename verification is synchronous before first await, blocks Enter/draft/mode, and resolves once scoped after release', async ({
  page,
}) => {
  const gate = deferredGate()
  const requests = apiRequests(page)
  await installBasenameMountMocks(page, {
    workspaceGate: () => gate.promise,
  })
  const workspaceRequest = page.waitForRequest((request) => {
    const url = new URL(request.url())
    return (
      pathOf(request.url()) === '/api/v1/workspace' &&
      url.searchParams.get('snapshot_id') === SNAPSHOT
    )
  })
  const scoped = new URL('http://127.0.0.1:4173/openxref/')
  scoped.searchParams.set('q', 'needle.c')
  scoped.searchParams.set('mode', 'basename')
  scoped.searchParams.set('mount', SPECIAL_MOUNT)
  scoped.searchParams.set('snapshot_id', SNAPSHOT)
  await page.goto(scoped.toString())
  await workspaceRequest
  await expect(page.locator('#search')).toHaveValue('needle.c')
  await expect(page.locator('#search-mode')).toHaveValue('basename')
  await expect(page.locator('.basename-mount-pending')).toBeVisible()
  await expect(page.locator('#search-mount-wrap')).toBeHidden()
  const urlBefore = page.url()
  await page.waitForTimeout(100)
  expect(basenameRequests(requests)).toHaveLength(0)

  // Enter with original query and with edited draft both send zero requests.
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(120)
  expect(basenameRequests(requests)).toHaveLength(0)
  expect(page.url()).toBe(urlBefore)
  await page.locator('#search').fill('changed draft')
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(120)
  expect(basenameRequests(requests)).toHaveLength(0)
  expect(page.url()).toBe(urlBefore)

  // Mode switch away to File while pending sends only its unscoped File
  // request; releasing the late catalog response never overwrites File.
  await page.selectOption('#search-mode', 'file')
  await expect(page.locator('.file-hit .tx')).toHaveText(['src/file.c'])
  expect(basenameRequests(requests)).toHaveLength(0)
  const fileReq = urlsOf(requests, '/api/v1/files').at(-1)!
  expect(fileReq.searchParams.has('mount')).toBe(false)
  expect(new URL(page.url()).searchParams.get('mode')).toBe('file')
  gate.release()
  await page.waitForTimeout(150)
  await expect(page.locator('.file-hit .tx')).toHaveText(['src/file.c'])
  expect(basenameRequests(requests)).toHaveLength(0)
  expect(new URL(page.url()).searchParams.get('mode')).toBe('file')

  // Explicit return to basename resumes the preserved pending intent and runs
  // exactly one scoped request for the original literal.
  await page.selectOption('#search-mode', 'basename')
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `${SPECIAL_MOUNT}/src/needle.c`,
  ])
  await expect(page.locator('.basename-scope')).toContainText(SPECIAL_MOUNT)
  const sent = basenameRequests(requests)
  expect(sent).toHaveLength(1)
  expect(sent[0].searchParams.get('basename')).toBe('needle.c')
  expect(sent[0].searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(sent[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  const after = new URL(page.url())
  expect(after.searchParams.get('q')).toBe('needle.c')
  expect(after.searchParams.get('mode')).toBe('basename')
  expect(after.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(after.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
})

test('pending unknown basename scope becomes unresolved on release; Enter/draft blocked and only explicit clear sends one unscoped request', async ({
  page,
}) => {
  const gate = deferredGate()
  const requests = apiRequests(page)
  await installBasenameMountMocks(page, {
    workspaceGate: () => gate.promise,
  })
  const workspaceRequest = page.waitForRequest((request) => {
    const url = new URL(request.url())
    return (
      pathOf(request.url()) === '/api/v1/workspace' &&
      url.searchParams.get('snapshot_id') === SNAPSHOT
    )
  })
  const scoped = new URL('http://127.0.0.1:4173/openxref/')
  scoped.searchParams.set('q', 'needle.c')
  scoped.searchParams.set('mode', 'basename')
  scoped.searchParams.set('mount', 'not-captured')
  scoped.searchParams.set('snapshot_id', SNAPSHOT)
  await page.goto(scoped.toString())
  await workspaceRequest
  await expect(page.locator('.basename-mount-pending')).toBeVisible()
  const urlBefore = page.url()
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(120)
  expect(basenameRequests(requests)).toHaveLength(0)
  expect(page.url()).toBe(urlBefore)

  gate.release()
  const prompt = page.locator('.basename-mount-unavailable')
  await expect(prompt).toBeVisible()
  await expect(prompt).toContainText('not-captured')
  await expect(prompt).toContainText('No unscoped fallback')
  await expect(prompt).toHaveAttribute('data-requested-mount', 'not-captured')
  expect(page.url()).toBe(urlBefore)
  await page.waitForTimeout(100)
  expect(basenameRequests(requests)).toHaveLength(0)
  expect(urlsOf(requests, '/api/v1/search')).toHaveLength(0)
  expect(urlsOf(requests, '/api/v1/files')).toHaveLength(0)

  // Enter on original/edited draft keeps prompt/URL and zero requests.
  await page.locator('#search').fill('changed draft')
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(120)
  await expect(prompt).toBeVisible()
  expect(page.url()).toBe(urlBefore)
  expect(basenameRequests(requests)).toHaveLength(0)

  // Explicit clear sends exactly one unscoped five-field request and clears mount.
  await prompt.locator('.basename-mount-unavailable-clear').click()
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `a/src/needle.c`,
  ])
  await expect(page.locator('.basename-scope')).toHaveCount(0)
  const sent = basenameRequests(requests)
  expect(sent).toHaveLength(1)
  expect([...sent[0].searchParams.keys()].sort()).toEqual([
    'basename',
    'snapshot_id',
  ])
  expect(sent[0].searchParams.get('basename')).toBe('needle.c')
  expect(sent[0].searchParams.has('mount')).toBe(false)
  const clearedUrl = new URL(page.url())
  expect(clearedUrl.searchParams.get('q')).toBe('needle.c')
  expect(clearedUrl.searchParams.get('mode')).toBe('basename')
  expect(clearedUrl.searchParams.has('mount')).toBe(false)
  expect(clearedUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  await page.waitForTimeout(100)
  expect(basenameRequests(requests)).toHaveLength(1)
})

test('invalid basename scoped URLs fail closed with exact literal prompt, zero requests, explicit clear or verified mount choice, and mode/history preservation', async ({
  page,
}) => {
  const requests = apiRequests(page)
  await installBasenameMountMocks(page)
  const failures: Array<{
    name: string
    build: (url: URL) => void
    contains: string
  }> = [
    {
      name: 'unknown mount',
      build: (url) => {
        url.searchParams.set('mode', 'basename')
        url.searchParams.set('snapshot_id', SNAPSHOT)
        url.searchParams.set('mount', 'not-captured')
      },
      contains: 'not-captured',
    },
    {
      name: 'empty mount',
      build: (url) => {
        url.searchParams.set('mode', 'basename')
        url.searchParams.set('snapshot_id', SNAPSHOT)
        url.searchParams.set('mount', '')
      },
      contains: 'empty',
    },
    {
      name: 'missing pin',
      build: (url) => {
        url.searchParams.set('mode', 'basename')
        url.searchParams.set('mount', SPECIAL_MOUNT)
      },
      contains: 'snapshot_id',
    },
  ]
  for (const failure of failures) {
    const before = basenameRequests(requests).length
    const url = new URL('http://127.0.0.1:4173/openxref/')
    url.searchParams.set('q', 'needle.c')
    failure.build(url)
    await page.goto(url.toString())
    const prompt = page.locator('.basename-mount-unavailable')
    await expect(prompt).toBeVisible()
    await expect(prompt).toContainText(failure.contains)
    const promptUrl = page.url()
    await page.waitForTimeout(100)
    expect(basenameRequests(requests)).toHaveLength(before)
    expect(urlsOf(requests, '/api/v1/search')).toHaveLength(0)
    expect(urlsOf(requests, '/api/v1/files')).toHaveLength(0)
    await page.locator('#search').fill('edited cart')
    await page.locator('#search').press('Enter')
    await page.waitForTimeout(100)
    expect(page.url()).toBe(promptUrl)
    expect(basenameRequests(requests)).toHaveLength(before)
    await expect(prompt).toBeVisible()
  }

  // Explicit clear on the last (missing-pin) prompt sends one unscoped request
  // with the exact original query (not the draft edit).
  await page.locator('.basename-mount-unavailable-clear').click()
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `a/src/needle.c`,
  ])
  const cleared = basenameRequests(requests).at(-1)!
  expect(cleared.searchParams.get('basename')).toBe('needle.c')
  expect(cleared.searchParams.has('mount')).toBe(false)
  expect(new URL(page.url()).searchParams.has('mount')).toBe(false)

  // Unresolved scope survives mode switch away/back with prompt+URL preserved
  // and zero basename requests; a verified mount choice explicitly replaces it.
  await page.goto(
    `./?q=needle.c&mode=basename&snapshot_id=${SNAPSHOT}&mount=not-captured`,
  )
  const prompt = page.locator('.basename-mount-unavailable')
  await expect(prompt).toBeVisible()
  const beforeMode = basenameRequests(requests).length
  await page.selectOption('#search-mode', 'basename-prefix')
  await expect(page.locator('.basename-prefix-error')).toHaveCount(0)
  await expect(page.locator('#search-mount-wrap')).toBeHidden()
  const prefixReq = urlsOf(requests, '/api/v1/files/basename-prefix').at(-1)!
  expect(prefixReq.searchParams.has('mount')).toBe(false)
  expect(new URL(page.url()).searchParams.has('mount')).toBe(false)
  await page.selectOption('#search-mode', 'basename')
  await expect(prompt).toBeVisible()
  await expect.poll(() => new URL(page.url()).searchParams.get('mount')).toBe(
    'not-captured',
  )
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page.url()).searchParams.get('mode')).toBe('basename')
  await page.waitForTimeout(100)
  expect(basenameRequests(requests)).toHaveLength(beforeMode)
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(100)
  expect(basenameRequests(requests)).toHaveLength(beforeMode)
  expect(page.url()).toContain('mount=not-captured')

  await page.locator('#search-mount').selectOption('a/tools')
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `a/tools/src/needle.c`,
  ])
  await expect(page.locator('.basename-mount-unavailable')).toHaveCount(0)
  await expect(page.locator('.basename-scope')).toContainText('a/tools')
  const picked = basenameRequests(requests)
  expect(picked).toHaveLength(beforeMode + 1)
  expect(picked.at(-1)!.searchParams.get('mount')).toBe('a/tools')
  expect(picked.at(-1)!.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page.url()).searchParams.get('mount')).toBe('a/tools')
})

test('catalog unavailable, uncaptured subset and subset probe oracle fail closed and only explicit action proceeds', async ({
  page,
}) => {
  // Plain single-repository workspace: no mount catalog.
  await installBasenameMountMocks(page, {
    workspace: { json: { snapshot_id: SNAPSHOT, generation: SNAPSHOT, repositories: [], selection: null } },
  })
  const requests = apiRequests(page)
  await page.goto(
    `./?q=needle.c&mode=basename&snapshot_id=${SNAPSHOT}&mount=a`,
  )
  const prompt = page.locator('.basename-mount-unavailable')
  await expect(prompt).toBeVisible()
  await expect(prompt).toContainText('no mount catalog')
  expect(basenameRequests(requests)).toHaveLength(0)
  await expect(page.locator('#search-mount-wrap')).toBeHidden()
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(100)
  expect(basenameRequests(requests)).toHaveLength(0)
  await prompt.locator('.basename-mount-unavailable-clear').click()
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `a/src/needle.c`,
  ])
  expect(basenameRequests(requests)).toHaveLength(1)
  expect(basenameRequests(requests)[0].searchParams.has('mount')).toBe(false)
  await page.close()

  // Subset workspace: only captured mounts are offered; uncaptured direct URL
  // fails closed; selecting a captured mount runs one scoped request, and its
  // valid response needs the doubled selected+catalog selector probe oracle.
  const page2 = await page.context().newPage()
  const requests2 = apiRequests(page2)
  await installBasenameMountMocks(page2, { subset: true })
  await page2.goto(
    `./?q=needle.c&mode=basename&snapshot_id=${SNAPSHOT}&mount=a`,
  )
  const subsetPrompt = page2.locator('.basename-mount-unavailable')
  await expect(subsetPrompt).toBeVisible()
  await expect(subsetPrompt).toContainText('not in the captured')
  expect(basenameRequests(requests2)).toHaveLength(0)
  const optionValues = await page2
    .locator('#search-mount option')
    .evaluateAll((els) =>
      (els as HTMLOptionElement[]).map((el) => el.value),
    )
  expect(optionValues).toEqual(['', 'a/tools', SPECIAL_MOUNT])
  await page2.locator('#search-mount').selectOption('a/tools')
  await expect(page2.locator('.basename-hit .tx')).toHaveText([
    `a/tools/src/needle.c`,
  ])
  await expect(page2.locator('.basename-scope')).toContainText('a/tools')
  const ok = basenameRequests(requests2)
  expect(ok).toHaveLength(1)
  expect(ok[0].searchParams.get('mount')).toBe('a/tools')
  const expectedProbes =
    binarySearchProbes(
      SUBSET_MOUNTS.map((m) => m.mount).sort(compareUtf8),
      'a/tools',
    ) * 2
  expect(expectedProbes).toBeGreaterThanOrEqual(2)
  await page2.goBack()
  await expect(subsetPrompt).toBeVisible()
  expect(basenameRequests(requests2)).toHaveLength(1)
  await page2.close()

  // Subset response with only single-search probes (missing selected search)
  // must be rejected before rendering.
  const page3 = await page.context().newPage()
  const requests3 = apiRequests(page3)
  await installBasenameMountMocks(page3, {
    subset: true,
    fileBasename: (url) => {
      const mount = url.searchParams.get('mount') ?? ''
      const basename = url.searchParams.get('basename') ?? ''
      const body = scopedBasenameBody({
        mount,
        basename,
        mounts: SUBSET_MOUNTS.map((m) => m.mount),
        selected: false,
      })
      return { json: body }
    },
  })
  await page3.goto(
    `./?q=needle.c&mode=basename&snapshot_id=${SNAPSHOT}&mount=a/tools`,
  )
  const error = page3.locator('.basename-mount-error')
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-error-code', 'basename_mount_response_mismatch')
  await expect(error).toHaveAttribute('data-http-status', '502')
  await expect(error).toContainText('selector_validation_probes')
  await expect(page3.locator('.basename-hit')).toHaveCount(0)
  expect(basenameRequests(requests3)).toHaveLength(1)
  await page3.close()
})

test('scoped basename response validation rejects old unscoped shape, legacy 400 and malformed echoes/files/work before rendering', async ({
  page,
}) => {
  const requests = apiRequests(page)
  const valid = (mount: string, basename: string, paths: string[]) =>
    scopedBasenameBody({ mount, basename, paths })
  await installBasenameMountMocks(page, {
    fileBasename: (url) => {
      const basename = url.searchParams.get('basename') ?? ''
      const mount = url.searchParams.get('mount') ?? 'a'
      if (mount === '') {
        return { json: unscopedBasenameBody(SNAPSHOT, basename) }
      }
      if (basename === 'legacy-old.c') {
        return { json: unscopedBasenameBody(SNAPSHOT, basename) }
      }
      if (basename === 'legacy-400.c') {
        return {
          status: 400,
          json: { error: 'unknown query parameter mount', code: 'bad_request' },
        }
      }
      if (basename === 'bad-echo.c') {
        const body = valid(mount, basename, [`${mount}/src/${basename}`])
        body.mount = 'b'
        return { json: body }
      }
      if (basename === 'bad-basename.c') {
        const body = valid(mount, basename, [`${mount}/src/${basename}`])
        body.basename = 'other.c'
        return { json: body }
      }
      if (basename === 'bad-pin.c') {
        const body = valid(mount, basename, [`${mount}/src/${basename}`])
        body.snapshot_id = 'other-pin'
        return { json: body }
      }
      if (basename === 'bad-limit.c') {
        const body = valid(mount, basename, [`${mount}/src/${basename}`])
        body.limit = 5
        return { json: body }
      }
      if (basename === 'bad-order.c') {
        const body = valid(mount, basename, [
          `${mount}/z/${basename}`,
          `${mount}/a/${basename}`,
        ])
        return { json: body }
      }
      if (basename === 'bad-segment.c') {
        const body = valid(mount, basename, [`${mount}/src/other.c`])
        return { json: body }
      }
      if (basename === 'bad-owner.c') {
        const body = valid(mount, basename, [`a2/src/${basename}`])
        return { json: body }
      }
      if (basename === 'bad-lang.c') {
        const body = valid(mount, basename, [`${mount}/src/${basename}`])
        ;(body.files as Array<Record<string, unknown>>)[0].lang = null
        return { json: body }
      }
      if (basename === 'bad-truncated.c') {
        const body = valid(mount, basename, [`${mount}/src/${basename}`])
        body.truncated = true
        return { json: body }
      }
      if (basename === 'bad-candidate.c') {
        const body = valid(mount, basename, [`${mount}/src/${basename}`])
        ;(body.work as Record<string, unknown>).candidate_entries_accessed = 2
        return { json: body }
      }
      if (basename === 'bad-entries.c') {
        const body = valid(mount, basename, [`${mount}/src/${basename}`])
        ;(body.work as Record<string, unknown>).entries_returned = 2
        return { json: body }
      }
      if (basename === 'bad-probes.c') {
        const body = valid(mount, basename, [`${mount}/src/${basename}`])
        const work = body.work as Record<string, unknown>
        work.selector_validation_probes =
          (work.selector_validation_probes as number) + 1
        return { json: body }
      }
      if (basename === 'bad-probes-zero.c') {
        const body = valid(mount, basename, [`${mount}/src/${basename}`])
        ;(body.work as Record<string, unknown>).selector_validation_probes = 0
        return { json: body }
      }
      if (basename === 'bad-probes-float.c') {
        const body = valid(mount, basename, [`${mount}/src/${basename}`])
        ;(body.work as Record<string, unknown>).selector_validation_probes = 1.5
        return { json: body }
      }
      if (basename === 'bad-bucket.c') {
        const body = valid(mount, basename, [`${mount}/src/${basename}`])
        ;(body.work as Record<string, unknown>).bucket_lookups = 2
        return { json: body }
      }
      if (basename === 'bad-extra.c') {
        const body = valid(mount, basename, [`${mount}/src/${basename}`])
        body.total = 1
        return { json: body }
      }
      if (basename === 'valid-empty.c') {
        return { json: valid(mount, basename, []) }
      }
      if (basename === 'many.c') {
        return {
          json: scopedBasenameBody({ mount, basename, mounts: MOUNTS.map((m) => m.mount) }),
        }
      }
      return { json: valid(mount, basename, [`${mount}/src/${basename}`]) }
    },
  })
  const errors: Array<[string, string, string]> = [
    ['legacy-old.c', '502', 'basename_mount_response_mismatch'],
    ['legacy-400.c', '400', 'bad_request'],
    ['bad-echo.c', '502', 'basename_mount_response_mismatch'],
    ['bad-basename.c', '502', 'basename_mount_response_mismatch'],
    ['bad-pin.c', '502', 'basename_mount_response_mismatch'],
    ['bad-limit.c', '502', 'basename_mount_response_mismatch'],
    ['bad-order.c', '502', 'basename_mount_response_mismatch'],
    ['bad-segment.c', '502', 'basename_mount_response_mismatch'],
    ['bad-owner.c', '502', 'basename_mount_response_mismatch'],
    ['bad-lang.c', '502', 'basename_mount_response_mismatch'],
    ['bad-truncated.c', '502', 'basename_mount_response_mismatch'],
    ['bad-candidate.c', '502', 'basename_mount_response_mismatch'],
    ['bad-entries.c', '502', 'basename_mount_response_mismatch'],
    ['bad-probes.c', '502', 'basename_mount_response_mismatch'],
    ['bad-probes-zero.c', '502', 'basename_mount_response_mismatch'],
    ['bad-probes-float.c', '502', 'basename_mount_response_mismatch'],
    ['bad-bucket.c', '502', 'basename_mount_response_mismatch'],
    ['bad-extra.c', '502', 'basename_mount_response_mismatch'],
  ]
  for (const [basename, status, code] of errors) {
    await page.goto(
      `./?q=${encodeURIComponent(basename)}&mode=basename&snapshot_id=${SNAPSHOT}&mount=a`,
    )
    const box = page.locator('.basename-mount-error')
    await expect(box).toBeVisible()
    await expect(box).toHaveAttribute('data-http-status', status)
    await expect(box).toHaveAttribute('data-error-code', code)
    if (code === 'basename_mount_response_mismatch') {
      await expect(box).toContainText('No unscoped fallback')
    }
    await expect(page.locator('.basename-hit')).toHaveCount(0)
    const url = new URL(page.url())
    expect(url.searchParams.get('mount')).toBe('a')
    expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  }
  expect(urlsOf(requests, '/api/v1/search')).toHaveLength(0)
  expect(urlsOf(requests, '/api/v1/files')).toHaveLength(0)

  // Legacy unscoped-shape failure never silently falls back: Enter retries the
  // same explicit scoped request, and only explicit clear runs unscoped once.
  await page.goto(
    `./?q=legacy-old.c&mode=basename&snapshot_id=${SNAPSHOT}&mount=a`,
  )
  await expect(page.locator('.basename-mount-error')).toBeVisible()
  const beforeRetry = basenameRequests(requests).length
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await expect.poll(() => basenameRequests(requests).length).toBe(
    beforeRetry + 1,
  )
  expect(basenameRequests(requests).at(-1)!.searchParams.get('mount')).toBe('a')
  expect(urlsOf(requests, '/api/v1/search')).toHaveLength(0)
  await page.locator('.basename-mount-error-clear').click()
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    'a/src/legacy-old.c',
  ])
  const cleared = basenameRequests(requests).at(-1)!
  expect(cleared.searchParams.has('mount')).toBe(false)
  expect(new URL(page.url()).searchParams.has('mount')).toBe(false)

  // Positive controls: valid truncated and valid empty scoped responses render
  // with explicit truncation/empty states and no pagination/fabrication.
  await page.goto(
    `./?q=many.c&mode=basename&snapshot_id=${SNAPSHOT}&mount=a`,
  )
  await expect(page.locator('.basename-hit')).toHaveCount(20)
  await expect(page.locator('.basename-truncated')).toContainText(
    'showing the first 20 exact matches in mount a',
  )
  await expect(page.locator('.basename-truncated')).toContainText('no Load more')
  await expect(page.locator('.search-more')).toHaveCount(0)
  await expect(page.locator('.basename-scope')).toHaveAttribute('data-mount', 'a')
  await expect(page.locator('.basename-scope')).toContainText('Exact filename scope: a')
  await expect(page.locator('.basename-hit .tx')).toHaveText(
    Array.from(
      { length: 20 },
      (_, index) => `a/d${String(index).padStart(2, '0')}/many.c`,
    ),
  )
  await page.goto(
    `./?q=valid-empty.c&mode=basename&snapshot_id=${SNAPSHOT}&mount=a`,
  )
  await expect(page.locator('.basename-hit')).toHaveCount(0)
  await expect(page.locator('.basename-mount-empty')).toContainText(
    'No files with this exact filename in mount a',
  )
  await expect(page.locator('.basename-mount-empty')).toContainText(
    'not a complete workspace no-match',
  )
  await expect(page.locator('.basename-scope')).toHaveAttribute('data-mount', 'a')
})

test('basename scope never leaks into Full/File/prefix/symbol modes; Full keeps a separate scope and explicit return restores basename scope', async ({
  page,
}) => {
  const requests = apiRequests(page)
  await installBasenameMountMocks(page)
  await openApp(page)
  await page.selectOption('#search-mode', 'basename')
  await page.locator('#search').fill('needle.c')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    'a/src/needle.c',
  ])
  await page.locator('#search-mount').selectOption(SPECIAL_MOUNT)
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `${SPECIAL_MOUNT}/src/needle.c`,
  ])
  const scopedBasename = basenameRequests(requests)
  expect(scopedBasename).toHaveLength(2)
  expect(scopedBasename[1].searchParams.get('mount')).toBe(SPECIAL_MOUNT)

  // Full has its own All mounts state initially; basename scope is not sent.
  await page.selectOption('#search-mode', 'full')
  await page.locator('#search').fill('needle')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit .tx')).toContainText('hit all needle')
  await expect(page.locator('#search-mount-wrap')).toBeVisible()
  await expect(page.locator('#search-mount')).toHaveValue('')
  let searches = urlsOf(requests, '/api/v1/search')
  expect(searches.at(-1)!.searchParams.has('mount')).toBe(false)
  await expect(page.locator('.basename-scope')).toHaveCount(0)
  await page.locator('#search-mount').selectOption('a')
  await expect(page.locator('.search-scope')).toContainText('Full-text scope: a')
  searches = urlsOf(requests, '/api/v1/search')
  expect(searches.at(-1)!.searchParams.get('mount')).toBe('a')
  expect(searches.at(-1)!.searchParams.get('scope_evidence')).toBe('1')

  // Other modes hide selector, never send mount and never claim basename scope.
  const otherModes: Array<{
    mode: string
    query: string
    requestPath: string
    prepare?: () => Promise<void>
  }> = [
    { mode: 'file', query: 'file', requestPath: '/api/v1/files' },
    {
      mode: 'basename-prefix',
      query: 'pre',
      requestPath: '/api/v1/files/basename-prefix',
    },
    { mode: 'path-prefix', query: 'src/', requestPath: '/api/v1/files/prefix' },
    {
      mode: 'symbol-prefix',
      query: 'foo',
      requestPath: '/api/v1/symbols/name-prefix',
    },
    {
      mode: 'symbol-substring',
      query: 'foo',
      requestPath: '/api/v1/symbols/name-substring',
    },
    {
      mode: 'symbol-qualified',
      query: 'foo',
      requestPath: '/api/v1/symbols/name-qualified',
      prepare: async () => {
        await page.locator('#symbol-qualified-container').fill('C')
      },
    },
  ]
  for (const entry of otherModes) {
    await page.selectOption('#search-mode', entry.mode)
    await expect(page.locator('#search-mount-wrap')).toBeHidden()
    await expect(page.locator('.basename-scope')).toHaveCount(0)
    if (entry.prepare) await entry.prepare()
    await page.locator('#search').fill(entry.query)
    await page.locator('#search').press('Enter')
    await expect
      .poll(() =>
        urlsOf(requests, entry.requestPath).some(
          (url) => url.searchParams.get('path') !== null ||
            url.searchParams.get('prefix') !== null ||
            url.searchParams.get('substring') !== null ||
            url.searchParams.get('name') !== null,
        ),
      )
      .toBe(true)
    const req = urlsOf(requests, entry.requestPath).at(-1)!
    expect(req.searchParams.has('mount')).toBe(false)
    const pageUrl = new URL(page.url())
    expect(pageUrl.searchParams.get('mode')).toBe(entry.mode)
    expect(pageUrl.searchParams.has('mount')).toBe(false)
  }
  // No scoped basename request occurred while other modes ran.
  expect(basenameRequests(requests)).toHaveLength(2)
  expect(
    urlsOf(requests, '/api/v1/search').every(
      (url) =>
        url.searchParams.get('mount') === 'a' ||
        url.searchParams.get('mount') === null,
    ),
  ).toBe(true)

  // Explicit return to basename restores only the basename scope (SPECIAL),
  // not Full's selected a, and keeps Full's a independently for return.
  await page.selectOption('#search-mode', 'basename')
  await page.locator('#search').fill('needle.c')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `${SPECIAL_MOUNT}/src/needle.c`,
  ])
  await expect(page.locator('.basename-scope')).toContainText(SPECIAL_MOUNT)
  const restoredBasename = basenameRequests(requests).at(-1)!
  expect(restoredBasename.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(restoredBasename.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page.url()).searchParams.get('mount')).toBe(SPECIAL_MOUNT)

  await page.selectOption('#search-mode', 'full')
  await expect(page.locator('#search-mount')).toHaveValue('a')
  await page.locator('#search').fill('needle')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.search-scope')).toContainText('a')
  expect(urlsOf(requests, '/api/v1/search').at(-1)!.searchParams.get('mount')).toBe(
    'a',
  )
  expect(
    urlsOf(requests, '/api/v1/search').at(-1)!.searchParams.get('scope_evidence'),
  ).toBe('1')

  // Crafted non-basename `mode=basename-prefix&mount=...` URL ignores mount.
  const crafted = new URL('http://127.0.0.1:4173/openxref/')
  crafted.searchParams.set('q', 'pre')
  crafted.searchParams.set('mode', 'basename-prefix')
  crafted.searchParams.set('snapshot_id', SNAPSHOT)
  crafted.searchParams.set('mount', 'a')
  await page.goto(crafted.toString())
  await expect(page.locator('.basename-prefix-unavailable')).toHaveCount(0)
  await expect(page.locator('.search-mount-mode-note')).toBeVisible()
  await expect(page.locator('#search-mount-wrap')).toBeHidden()
  const craftedReq = urlsOf(requests, '/api/v1/files/basename-prefix').at(-1)!
  expect(craftedReq.searchParams.has('mount')).toBe(false)
})

test('scoped basename URL/history keeps exact mount+pin through new submit/open/Back and wrong pin on reload fails closed with zero basename requests', async ({
  page,
}) => {
  let backendSnapshot = 'pin-A'
  const requests = apiRequests(page)
  await installBasenameMountMocks(page, {
    snapshotId: () => backendSnapshot,
  })
  await page.goto(
    `./?q=needle.c&mode=basename&mount=${encodeURIComponent(SPECIAL_MOUNT)}&snapshot_id=pin-A`,
  )
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `${SPECIAL_MOUNT}/src/needle.c`,
  ])
  await page.locator('#search').fill('new.c')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `${SPECIAL_MOUNT}/src/new.c`,
  ])
  let url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('new.c')
  expect(url.searchParams.get('mode')).toBe('basename')
  expect(url.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(url.searchParams.get('snapshot_id')).toBe('pin-A')
  expect(
    basenameRequests(requests).every(
      (req) =>
        req.searchParams.get('mount') === SPECIAL_MOUNT &&
        req.searchParams.get('snapshot_id') === 'pin-A',
    ),
  ).toBe(true)

  await page.goBack()
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `${SPECIAL_MOUNT}/src/needle.c`,
  ])
  url = new URL(page.url())
  expect(url.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(url.searchParams.get('snapshot_id')).toBe('pin-A')
  await page.goForward()
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `${SPECIAL_MOUNT}/src/new.c`,
  ])

  // Open the verified row with the response pin; Back restores scoped search.
  await page.locator('.basename-hit').first().click()
  await expect(page.locator('#filebar')).toContainText(
    `${SPECIAL_MOUNT}/src/new.c`,
  )
  expect(
    urlsOf(requests, '/api/v1/file').some(
      (req) =>
        req.searchParams.get('path') === `${SPECIAL_MOUNT}/src/new.c` &&
        req.searchParams.get('snapshot_id') === 'pin-A',
    ),
  ).toBe(true)
  await page.goBack()
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `${SPECIAL_MOUNT}/src/new.c`,
  ])
  await expect(page.locator('.basename-scope')).toContainText(SPECIAL_MOUNT)
  url = new URL(page.url())
  expect(url.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(url.searchParams.get('snapshot_id')).toBe('pin-A')

  // Reload while the server now serves B: pinned scoped URL shows explicit
  // unavailable prompt with URL/pin preserved and zero basename requests.
  backendSnapshot = 'pin-B'
  const beforeReload = basenameRequests(requests).length
  const pinnedUrl = page.url()
  await page.reload()
  const prompt = page.locator('.basename-mount-unavailable')
  await expect(prompt).toBeVisible()
  await expect(prompt).toContainText('pinned snapshot')
  await expect(prompt).toContainText('pin-A')
  await expect(prompt).toContainText('pin-B')
  await expect(page.locator('#stats')).toContainText('Pinned snapshot unavailable')
  await page.waitForTimeout(150)
  expect(basenameRequests(requests)).toHaveLength(beforeReload)
  expect(page.url()).toBe(pinnedUrl)
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(120)
  expect(basenameRequests(requests)).toHaveLength(beforeReload)
  await expect(page.locator('.basename-hit')).toHaveCount(0)
})

test('empty-query scoped basename URL verifies pending then runs first query scoped, while Back to pure welcome clears stale pending scope', async ({
  page,
}) => {
  const gate = deferredGate()
  let gateActive = false
  const requests = apiRequests(page)
  await installBasenameMountMocks(page, {
    workspaceGate: () => (gateActive ? gate.promise : Promise.resolve()),
  })
  await openApp(page)

  // Normal UI select mount while empty then search, building a scoped URL and
  // prior `/` welcome history entry.
  await page.selectOption('#search-mode', 'basename')
  await page.locator('#search-mount').selectOption(SPECIAL_MOUNT)
  await expect(page.locator('#search')).toHaveValue('')
  expect(urlsOf(requests, '/api/v1/files/basename')).toHaveLength(0)
  await page.locator('#search').fill('needle.c')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    `${SPECIAL_MOUNT}/src/needle.c`,
  ])
  expect(basenameRequests(requests)).toHaveLength(1)
  expect(basenameRequests(requests)[0].searchParams.get('mount')).toBe(
    SPECIAL_MOUNT,
  )

  // Reload scoped URL with gated workspace → pending placeholder, zero request.
  gateActive = true
  const workspaceRequest = page.waitForRequest((request) => {
    const url = new URL(request.url())
    return (
      pathOf(request.url()) === '/api/v1/workspace' &&
      url.searchParams.get('snapshot_id') === SNAPSHOT
    )
  })
  await page.reload()
  await workspaceRequest
  await expect(page.locator('.basename-mount-pending')).toBeVisible()
  await expect(page.locator('#search')).toHaveValue('needle.c')
  expect(basenameRequests(requests)).toHaveLength(1)

  // Browser Back to the previous `/` welcome entry must clear stale pending
  // basename intent; releasing the old gate later cannot revive it.
  await page.goBack()
  await expect(page.locator('#welcome')).toBeVisible()
  await expect(page.locator('.basename-mount-pending')).toHaveCount(0)
  await expect(page.locator('.basename-scope')).toHaveCount(0)
  expect(new URL(page.url()).searchParams.size).toBe(0)
  gate.release()
  await page.waitForTimeout(150)
  expect(basenameRequests(requests)).toHaveLength(1)
  await page.selectOption('#search-mode', 'basename')
  await page.locator('#search').fill('needle.c')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    'a/src/needle.c',
  ])
  await expect(page.locator('.basename-scope')).toHaveCount(0)
  const afterWelcome = basenameRequests(requests)
  expect(afterWelcome).toHaveLength(2)
  expect(afterWelcome[1].searchParams.has('mount')).toBe(false)
  expect(afterWelcome[1].searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // Empty-query legal scoped URL: pending verification keeps URL, no request
  // until first valid query, then exactly one scoped request.
  const page2 = await page.context().newPage()
  const gate2 = deferredGate()
  const requests2 = apiRequests(page2)
  await installBasenameMountMocks(page2, {
    workspaceGate: () => gate2.promise,
  })
  const emptyScoped = new URL('http://127.0.0.1:4173/openxref/')
  emptyScoped.searchParams.set('mode', 'basename')
  emptyScoped.searchParams.set('snapshot_id', SNAPSHOT)
  emptyScoped.searchParams.set('mount', SPECIAL_MOUNT)
  const emptyWorkspaceRequest = page2.waitForRequest((request) => {
    const url = new URL(request.url())
    return (
      pathOf(request.url()) === '/api/v1/workspace' &&
      url.searchParams.get('snapshot_id') === SNAPSHOT
    )
  })
  await page2.goto(emptyScoped.toString())
  await emptyWorkspaceRequest
  await expect(page2.locator('.basename-mount-pending')).toBeVisible()
  expect(basenameRequests(requests2)).toHaveLength(0)
  const emptyPendingUrl = page2.url()
  gate2.release()
  await expect(page2.locator('.basename-mount-pending')).toHaveCount(0)
  await expect(page2.locator('#search-mount-wrap')).toBeVisible()
  await expect(page2.locator('#search-mount')).toHaveValue(SPECIAL_MOUNT)
  expect(page2.url()).toBe(emptyPendingUrl)
  expect(basenameRequests(requests2)).toHaveLength(0)
  await page2.locator('#search').fill('needle.c')
  await page2.locator('#search').press('Enter')
  await expect(page2.locator('.basename-hit .tx')).toHaveText([
    `${SPECIAL_MOUNT}/src/needle.c`,
  ])
  const only = basenameRequests(requests2)
  expect(only).toHaveLength(1)
  expect(only[0].searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(only[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  const firstUrl = new URL(page2.url())
  expect(firstUrl.searchParams.get('q')).toBe('needle.c')
  expect(firstUrl.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(firstUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  await page2.close()
})

test('late scoped basename responses cannot overwrite newer query/mode/file/pin and invalid scope mode switches send zero accidental unscoped requests', async ({
  page,
}) => {
  let holdSlow = false
  let releaseSlow: () => void = () => {}
  let held = Promise.resolve()
  let markHeld: () => void = () => {}
  const armHold = () => {
    holdSlow = true
    held = new Promise<void>((resolve) => {
      releaseSlow = resolve
    })
    return new Promise<void>((resolve) => {
      markHeld = resolve
    })
  }
  const requests = apiRequests(page)
  await installBasenameMountMocks(page, {
    fileBasenameGate: async (url) => {
      if (
        holdSlow &&
        url.searchParams.get('mount') === 'a' &&
        url.searchParams.get('basename') === 'slow.c'
      ) {
        holdSlow = false
        markHeld()
        await held
      }
    },
  })
  await openApp(page)
  await page.selectOption('#search-mode', 'basename')
  await page.locator('#search').fill('warm.c')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-hit .tx')).toHaveText(['a/src/warm.c'])
  await page.locator('#search-mount').selectOption('a')
  await expect(page.locator('.basename-scope')).toContainText('a')

  // 1) late old scoped query response cannot overwrite newer scoped query.
  let started = armHold()
  await page.locator('#search').fill('slow.c')
  await page.locator('#search').press('Enter')
  await started
  await page.locator('#search').fill('fast.c')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-hit .tx')).toHaveText(['a/src/fast.c'])
  releaseSlow()
  await page.waitForTimeout(100)
  await expect(page.locator('.basename-hit .tx')).toHaveText(['a/src/fast.c'])
  expect(new URL(page.url()).searchParams.get('q')).toBe('fast.c')
  expect(new URL(page.url()).searchParams.get('mount')).toBe('a')

  // 2) switching mount invalidates the old scoped query response.
  started = armHold()
  await page.locator('#search').fill('slow.c')
  await page.locator('#search').press('Enter')
  await started
  await page.locator('#search').fill('other.c')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-hit .tx')).toHaveText(['a/src/other.c'])
  await page.locator('#search-mount').selectOption('b')
  await expect(page.locator('.basename-hit .tx')).toHaveText(['b/src/other.c'])
  releaseSlow()
  await page.waitForTimeout(100)
  await expect(page.locator('.basename-hit .tx')).toHaveText(['b/src/other.c'])
  expect(new URL(page.url()).searchParams.get('mount')).toBe('b')

  // 3) late scoped basename response cannot overwrite File mode results.
  started = armHold()
  await page.locator('#search-mount').selectOption('a')
  await page.locator('#search').fill('slow.c')
  await page.locator('#search').press('Enter')
  await started
  await page.selectOption('#search-mode', 'file')
  await page.locator('#search').fill('file')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.file-hit .tx')).toHaveText(['src/file.c'])
  releaseSlow()
  await page.waitForTimeout(100)
  await expect(page.locator('.file-hit .tx')).toHaveText(['src/file.c'])
  await expect(page.locator('.basename-hit')).toHaveCount(0)
  expect(new URL(page.url()).searchParams.get('mode')).toBe('file')
  expect(new URL(page.url()).searchParams.has('mount')).toBe(false)

  // 4) late scoped basename response cannot overwrite opened file view.
  await page.selectOption('#search-mode', 'basename')
  await page.locator('#search').fill('warm.c')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-hit .tx')).toHaveText(['a/src/warm.c'])
  started = armHold()
  await page.locator('#search').fill('slow.c')
  await page.locator('#search').press('Enter')
  await started
  await page.locator('.tree-dir', { hasText: 'src' }).click()
  await page.locator('.tree-file', { hasText: 'file.c' }).click()
  await expect(page.locator('#filebar')).toContainText('src/file.c')
  releaseSlow()
  await page.waitForTimeout(100)
  await expect(page.locator('#filebar')).toContainText('src/file.c')
  await expect(page.locator('#results')).toBeHidden()
  expect(new URL(page.url()).searchParams.get('path')).toBe('src/file.c')
})


test('empty-query scoped URL replacement atomically records new literal mount + exact pin and survives reload from verified and unresolved prompts (#302 P2)', async ({
  page,
}) => {
  const requests = apiRequests(page)
  await installBasenameMountMocks(page)
  await openApp(page)

  // 1) Verified empty-query scoped URL: selecting a different verified mount
  // updates the URL immediately (zero request) so reload restores the new
  // intent rather than the previous mount.
  await page.goto(
    `./?mode=basename&snapshot_id=${encodeURIComponent(SNAPSHOT)}&mount=a`,
  )
  await expect(page.locator('#search-mount')).toHaveValue('a')
  await expect(page.locator('#search')).toHaveValue('')
  expect(basenameRequests(requests)).toHaveLength(0)
  await page.locator('#search-mount').selectOption('b')
  await expect(page.locator('#search-mount')).toHaveValue('b')
  await page.waitForTimeout(100)
  expect(basenameRequests(requests)).toHaveLength(0)
  let replaced = new URL(page.url())
  expect(replaced.searchParams.get('mode')).toBe('basename')
  expect(replaced.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(replaced.searchParams.get('mount')).toBe('b')
  expect(replaced.searchParams.has('q')).toBe(false)

  await page.reload()
  await expect(page.locator('#search-mount')).toHaveValue('b')
  expect(new URL(page.url()).searchParams.get('mount')).toBe('b')
  await page.locator('#search').fill('needle.c')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    'b/src/needle.c',
  ])
  let sent = basenameRequests(requests)
  expect(sent).toHaveLength(1)
  expect(sent[0].searchParams.get('mount')).toBe('b')
  expect(sent[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(sent[0].searchParams.get('basename')).toBe('needle.c')

  // 2) Empty-query unresolved prompt (uncaptured mount): selecting a valid
  // mount replaces the prompt and records the new literal mount + exact pin,
  // never clearing to an unscoped welcome. Reload preserves the replacement.
  const beforeUnresolved = basenameRequests(requests).length
  await page.goto(
    `./?mode=basename&snapshot_id=${encodeURIComponent(SNAPSHOT)}&mount=not-captured`,
  )
  await expect(page.locator('.basename-mount-unavailable')).toBeVisible()
  await expect(page.locator('#search-mount')).toHaveValue('')
  await page.locator('#search-mount').selectOption('a/tools')
  await expect(page.locator('.basename-mount-unavailable')).toHaveCount(0)
  await expect(page.locator('#search-mount')).toHaveValue('a/tools')
  await page.waitForTimeout(100)
  expect(basenameRequests(requests)).toHaveLength(beforeUnresolved)
  replaced = new URL(page.url())
  expect(replaced.searchParams.get('mode')).toBe('basename')
  expect(replaced.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(replaced.searchParams.get('mount')).toBe('a/tools')
  expect(replaced.searchParams.has('q')).toBe(false)

  await page.reload()
  await expect(page.locator('#search-mount')).toHaveValue('a/tools')
  expect(new URL(page.url()).searchParams.get('mount')).toBe('a/tools')
  await page.locator('#search').fill('needle.c')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.basename-hit .tx')).toHaveText([
    'a/tools/src/needle.c',
  ])
  sent = basenameRequests(requests)
  expect(sent).toHaveLength(beforeUnresolved + 1)
  expect(sent.at(-1)!.searchParams.get('mount')).toBe('a/tools')
  expect(sent.at(-1)!.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(sent.at(-1)!.searchParams.get('basename')).toBe('needle.c')

  // 3) Missing exact pin must stay fail-closed: selecting a captured mount on
  // an empty-query URL without snapshot_id updates only the literal mount and
  // preserves the missing-pin unresolved prompt; never synthesize the loaded
  // snapshot id or send a scoped/unscoped basename request.
  const beforeMissingPin = basenameRequests(requests).length
  await page.goto('./?mode=basename&mount=a')
  const missingPinPrompt = page.locator('.basename-mount-unavailable')
  await expect(missingPinPrompt).toBeVisible()
  await expect(missingPinPrompt).toContainText('snapshot_id')
  await expect(page.locator('#search-mount')).toBeVisible()
  await page.locator('#search-mount').selectOption('b')
  await expect(missingPinPrompt).toBeVisible()
  await expect(missingPinPrompt).toContainText('snapshot_id')
  await page.waitForTimeout(100)
  expect(basenameRequests(requests)).toHaveLength(beforeMissingPin)
  replaced = new URL(page.url())
  expect(replaced.searchParams.get('mode')).toBe('basename')
  expect(replaced.searchParams.get('mount')).toBe('b')
  expect(replaced.searchParams.has('snapshot_id')).toBe(false)
  expect(replaced.searchParams.has('q')).toBe(false)
  await page.reload()
  await expect(page.locator('.basename-mount-unavailable')).toBeVisible()
  await expect(page.locator('.basename-mount-unavailable')).toContainText('snapshot_id')
  expect(new URL(page.url()).searchParams.get('mount')).toBe('b')
  expect(new URL(page.url()).searchParams.has('snapshot_id')).toBe(false)
  await page.locator('#search').fill('needle.c')
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(100)
  expect(basenameRequests(requests)).toHaveLength(beforeMissingPin)
  await expect(page.locator('.basename-hit')).toHaveCount(0)
})
