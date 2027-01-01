import { expect, test, type Page } from '@playwright/test'

// Issue #275 hermetic browser tests for the Web full-text exact mount selector.
// These run against a mocked /api/v1/* fixture in the hermetic `npm run test:ui`
// suite. Real Git/TCP/Chromium coverage lives in web-mount-search-real.e2e.ts.

const SNAPSHOT = 'fixture-mount-snap-1'

interface MountFixture {
  mount: string
  name: string
}

// Same project name repeated across mounts, nested/sibling/parent mounts and
// legal spaces / Unicode / `+` / literal `%2B`.
const MOUNTS: MountFixture[] = [
  { mount: 'a', name: 'shared/project' },
  { mount: 'a/tools', name: 'shared/project' },
  { mount: 'a2', name: 'shared/project' },
  { mount: 'b', name: 'shared/project' },
  { mount: 'vendor dir+50% 空格', name: 'shared/project' },
  { mount: 'z target+100% 中文 %2B 空格', name: 'shared/project' },
]
const SPECIAL_MOUNT = 'z target+100% 中文 %2B 空格'
const SPECIAL_MOUNT_ENCODED = encodeURIComponent(SPECIAL_MOUNT)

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

function searchBody(
  snapshot: string,
  hits: ReturnType<typeof hit>[],
  overrides: Record<string, unknown> = {},
) {
  return {
    snapshot_id: snapshot,
    hits,
    next_offset: null,
    complete: true,
    truncated: false,
    candidate_files: Math.max(1, hits.length),
    scanned_files: Math.max(1, hits.length),
    full_scan: false,
    ...overrides,
  }
}

function workspaceBody(
  snapshot: string,
  mounts: MountFixture[] = MOUNTS,
  selection: Record<string, unknown> | null = null,
  overrides: Record<string, unknown> = {},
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
    ...overrides,
  }
}

interface MockWorkspace {
  status?: number
  json: Record<string, unknown>
}

type MockSearchResponse =
  | { status?: number; json: Record<string, unknown> }
  | { status?: number; rawBody: string; contentType?: string }

interface MockOptions {
  snapshotId?: () => string
  mounts?: MountFixture[]
  workspace?:
    | MockWorkspace
    | ((url: URL) => MockWorkspace)
  workspaceDelayMs?: number | ((url: URL) => number)
  workspaceGate?: Promise<void> | ((url: URL) => Promise<void>)
  search?:
    | MockSearchResponse
    | ((url: URL) => MockSearchResponse)
  searchDelayMs?: number | ((url: URL) => number)
  searchGate?: Promise<void> | ((url: URL) => Promise<void>)
  files?:
    | { status?: number; json: Record<string, unknown> }
    | ((url: URL) => { status?: number; json: Record<string, unknown> })
  symbols?:
    | { status?: number; json: Record<string, unknown> }
    | ((url: URL) => { status?: number; json: Record<string, unknown> })
  file?:
    | { status?: number; json: Record<string, unknown> }
    | ((url: URL) => { status?: number; json: Record<string, unknown> })
}

async function delay(ms: number) {
  if (ms > 0) await new Promise((resolve) => setTimeout(resolve, ms))
}

async function installMountMocks(page: Page, options: MockOptions = {}) {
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
          endpoints: ['/api/v1/capabilities', '/api/v1/stats'],
          limits: { tree_page_size_max: 500 },
          features: {
            tree_direct_children_pagination: true,
            file_history: true,
            directory_history: true,
            file_blame: true,
            file_diff: false,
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
          json: { snapshot_id: snapshotNow, entries, complete: true, next_cursor: null },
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
        await route.fulfill({ status: custom.status ?? 200, json: custom.json })
        return
      }
      const pin = url.searchParams.get('snapshot_id') ?? snapshotNow
      await route.fulfill({
        json: workspaceBody(pin, options.mounts ?? MOUNTS),
      })
      return
    }
    if (p === '/api/v1/search') {
      const delayMs =
        typeof options.searchDelayMs === 'function'
          ? options.searchDelayMs(url)
          : options.searchDelayMs ?? 0
      await delay(delayMs)
      if (options.searchGate) {
        await (typeof options.searchGate === 'function'
          ? options.searchGate(url)
          : options.searchGate)
      }
      // Allow a test to re-install a mock per-request; page.route stack means
      // this callback runs after an outer route only if that outer route calls
      // fallback, so tests install outer routes before this one.
      const query = url.searchParams.get('q') ?? ''
      const mount = url.searchParams.get('mount')
      const scopeEvidence = url.searchParams.get('scope_evidence') === '1'
      const custom =
        typeof options.search === 'function'
          ? options.search(url)
          : options.search
      if (custom) {
        const status = custom.status ?? 200
        if ('rawBody' in custom) {
          await route.fulfill({
            status,
            contentType: custom.contentType ?? 'text/plain; charset=utf-8',
            body: custom.rawBody,
          })
          return
        }
        const json = { ...custom.json }
        const raw = json.__rawScopeResponse === true
        delete json.__rawScopeResponse
        if (
          status === 200 &&
          mount !== null &&
          scopeEvidence &&
          !raw &&
          !Object.prototype.hasOwnProperty.call(json, 'mount')
        ) {
          json.mount = mount
        }
        await route.fulfill({ status, json })
        return
      }
      const hits = mount
        ? [hit(`${mount}/src/same.c`, 0, 4, `int ${query}_${mount};`, [4, 4 + query.length])]
        : [hit('a/src/same.c', 0, 4, `int ${query}_all;`, [4, 4 + query.length])]
      const body = searchBody(snapshotNow, hits)
      if (mount !== null && scopeEvidence) {
        ;(body as Record<string, unknown>).mount = mount
      }
      await route.fulfill({ json: body })
      return
    }
    if (p === '/api/v1/files') {
      const custom = typeof options.files === 'function' ? options.files(url) : options.files
      if (custom) {
        await route.fulfill({ status: custom.status ?? 200, json: custom.json })
        return
      }
      await route.fulfill({
        json: {
          snapshot_id: snapshotNow,
          files: [{ path: 'src/file.c', lang: 'c', size: 10, mtime: 1 }],
          next_offset: null,
          complete: true,
        },
      })
      return
    }
    if (p === '/api/v1/symbols') {
      const custom = typeof options.symbols === 'function' ? options.symbols(url) : options.symbols
      if (custom) {
        await route.fulfill({ status: custom.status ?? 200, json: custom.json })
        return
      }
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
    if (p === '/api/v1/file') {
      const custom = typeof options.file === 'function' ? options.file(url) : options.file
      if (custom) {
        await route.fulfill({ status: custom.status ?? 200, json: custom.json })
        return
      }
      const path = url.searchParams.get('path') ?? ''
      const pin = url.searchParams.get('snapshot_id') ?? snapshotNow
      const start = Number(url.searchParams.get('start_line') ?? '0')
      const requestedEnd = Number(url.searchParams.get('end_line') ?? '5000')
      const lines = ['int needle_here; /* shared_needle */', '/* TARGET_A_MARKER */']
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
        json: { snapshot_id: snapshotNow, path: url.searchParams.get('path') ?? '', symbols: [], truncated: false },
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
        json: { snapshot_id: snapshotNow, references: [], next_offset: null, complete: true },
      })
      return
    }
    await route.fulfill({ status: 404, json: { error: `unmocked ${p}` } })
  })
}

function apiRequests(page: Page): URL[] {
  const urls: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    const p = url.pathname.replace(/^\/openxref/, '')
    if (p.startsWith('/api/v1/')) urls.push(url)
  })
  return urls
}

function pathOf(url: URL): string {
  return url.pathname.replace(/^\/openxref/, '')
}

function searchRequests(urls: URL[]): URL[] {
  return urls.filter((url) => pathOf(url) === '/api/v1/search')
}

async function openApp(page: Page) {
  await page.goto('./')
  await expect(page.locator('#stats')).toContainText('2 files')
}

test('discovers canonical mounts from pinned workspace, keeps All mounts unscoped and opens results', async ({
  page,
}) => {
  const requests = apiRequests(page)
  await installMountMocks(page)
  await openApp(page)

  const mountSelect = page.locator('#search-mount')
  const mountWrap = page.locator('#search-mount-wrap')
  await expect(mountWrap).toBeVisible()
  await expect(mountSelect).toBeVisible()
  await expect(mountSelect).toHaveValue('')
  await expect(page.locator('#search-mount-clear')).toBeHidden()

  const options = await mountSelect
    .locator('option')
    .evaluateAll((els) =>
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
  // Same project name stays distinguishable by the literal mount path.
  const sharedLabels = options
    .slice(1)
    .filter((option) => option.value === 'a' || option.value === 'a/tools')
  expect(sharedLabels).toHaveLength(2)
  expect(new Set(sharedLabels.map((option) => option.text)).size).toBe(2)

  const workspaceRequests = requests.filter((url) => pathOf(url) === '/api/v1/workspace')
  expect(workspaceRequests).toHaveLength(1)
  expect([...workspaceRequests[0].searchParams.keys()].sort()).toEqual(['snapshot_id'])
  expect(workspaceRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // Default All mounts: byte-for-byte legacy unscoped request shape.
  await page.locator('#search').fill('needle')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit')).toHaveCount(1)
  const firstSearch = searchRequests(requests)
  expect(firstSearch).toHaveLength(1)
  expect([...firstSearch[0].searchParams.keys()].sort()).toEqual([
    'limit',
    'offset',
    'q',
    'snapshot_id',
  ])
  expect(firstSearch[0].searchParams.has('mount')).toBe(false)
  expect(firstSearch[0].searchParams.get('limit')).toBe('100')
  expect(firstSearch[0].searchParams.get('offset')).toBe('0')
  expect(firstSearch[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page.url()).searchParams.has('mount')).toBe(false)
  expect(new URL(page.url()).searchParams.has('snapshot_id')).toBe(false)
  await expect(page.locator('.search-scope')).toHaveCount(0)
  await expect(page.locator('.search-scope-partial')).toHaveCount(0)

  // Result click still navigates to the unscoped hit's exact pinned file point.
  await page.locator('.hit').first().click()
  await expect(page.locator('#filebar')).toContainText('a/src/same.c')
  const fileRequests = requests.filter((url) => pathOf(url) === '/api/v1/file')
  expect(fileRequests).toHaveLength(1)
  expect(fileRequests[0].searchParams.get('path')).toBe('a/src/same.c')
  expect(fileRequests[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  const fileUrl = new URL(page.url())
  expect(fileUrl.searchParams.get('path')).toBe('a/src/same.c')
  expect(fileUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  await expect(page.locator('#search-mount-wrap')).toBeHidden()
})

test('explicit mount scopes first page and Load more with once-encoded mount + exact pin, then clears and restores via history', async ({
  page,
}) => {
  const requests = apiRequests(page)
  await installMountMocks(page, {
    search: (url) => {
      const mount = url.searchParams.get('mount')
      const offset = Number(url.searchParams.get('offset') ?? '0')
      const query = url.searchParams.get('q') ?? ''
      if (!mount) {
        return {
          json: searchBody(SNAPSHOT, [hit('a/src/same.c', 0, 4, 'unscoped hit')]),
        }
      }
      if (query === 'empty') {
        return {
          json: searchBody(SNAPSHOT, [], {
            candidate_files: 2,
            scanned_files: 2,
          }),
        }
      }
      if (offset === 0) {
        return {
          json: searchBody(
            SNAPSHOT,
            [
              hit(`${mount}/src/one.c`, 1, 2, 'scoped one'),
              hit(`${mount}/src/two.c`, 3, 4, 'scoped two'),
            ],
            {
              next_offset: 2,
              complete: false,
              truncated: true,
              candidate_files: 4,
              scanned_files: 4,
            },
          ),
        }
      }
      return {
        json: searchBody(SNAPSHOT, [hit(`${mount}/src/three.c`, 5, 6, 'scoped three')], {
          candidate_files: 4,
          scanned_files: 4,
        }),
      }
    },
  })
  await openApp(page)
  await expect(page.locator('#search-mount')).toBeVisible()

  await page.locator('#search').fill('needle')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit')).toHaveCount(1)

  await page.locator('#search-mount').selectOption(SPECIAL_MOUNT)
  await expect(page.locator('.search-scope')).toBeVisible()
  await expect(page.locator('.search-scope')).toContainText(SPECIAL_MOUNT)
  await expect(page.locator('.search-scope')).toContainText('only captured files')
  await expect(page.locator('#search-mount-clear')).toBeVisible()
  await expect(page.locator('.hit')).toHaveCount(2)
  await expect(page.locator('.search-scope-partial.search-scope-truncated')).toBeVisible()
  await expect(page.locator('.search-scope-partial')).toContainText('truncated')
  await expect(page.locator('.search-scope-partial')).toContainText('partial')
  await expect(page.locator('.search-more')).toBeVisible()

  const scopedFirst = searchRequests(requests).at(-1)!
  expect(pathOf(scopedFirst)).toBe('/api/v1/search')
  expect([...scopedFirst.searchParams.keys()].sort()).toEqual([
    'limit',
    'mount',
    'offset',
    'q',
    'scope_evidence',
    'snapshot_id',
  ])
  expect(scopedFirst.searchParams.get('scope_evidence')).toBe('1')
  expect(scopedFirst.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(scopedFirst.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(scopedFirst.searchParams.get('q')).toBe('needle')
  expect(scopedFirst.searchParams.get('offset')).toBe('0')
  // One encode only: `+` -> %2B, literal `%2B` -> %252B, space -> %20,
  // Unicode percent-encoded.
  expect(scopedFirst.href).toContain(`mount=${SPECIAL_MOUNT_ENCODED}`)
  expect(scopedFirst.href).toContain('mount=z%20target%2B100%25%20%E4%B8%AD%E6%96%87%20%252B%20%E7%A9%BA%E6%A0%BC')
  expect(scopedFirst.href).not.toContain('%2520')
  const scopedUrl = new URL(page.url())
  expect(scopedUrl.searchParams.get('q')).toBe('needle')
  expect(scopedUrl.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(scopedUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(scopedUrl.searchParams.has('mode')).toBe(false)

  // Load more reuses the same pin, query, mode and exact mount.
  const firstPageUrl = page.url()
  await page.locator('.search-more').click()
  await expect(page.locator('.hit')).toHaveCount(3)
  await expect(page.locator('.search-more')).toHaveCount(0)
  await expect(page.locator('.search-scope-partial')).toHaveCount(0)
  await expect(page.locator('.search-scope')).toBeVisible()
  const continuation = searchRequests(requests).at(-1)!
  expect([...continuation.searchParams.keys()].sort()).toEqual([
    'limit',
    'mount',
    'offset',
    'q',
    'scope_evidence',
    'snapshot_id',
  ])
  expect(continuation.searchParams.get('scope_evidence')).toBe('1')
  expect(continuation.searchParams.get('offset')).toBe('2')
  expect(continuation.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(continuation.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(continuation.searchParams.get('q')).toBe('needle')
  expect(page.url()).toBe(firstPageUrl)

  // Scoped empty is explicitly scoped and never falls back to All mounts.
  await page.locator('#search').fill('empty')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit')).toHaveCount(0)
  await expect(page.locator('.search-scope-empty')).toBeVisible()
  await expect(page.locator('.search-scope-empty')).toContainText(`No matches in mount ${SPECIAL_MOUNT}`)
  await expect(page.locator('.search-scope-empty')).toContainText('not a complete workspace no-match')
  expect(searchRequests(requests).at(-1)!.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(searchRequests(requests).filter((url) => !url.searchParams.has('mount'))).toHaveLength(1)

  // Re-run needle scoped for clear/back/forward checks.
  await page.locator('#search').fill('needle')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit')).toHaveCount(2)
  await expect(page.locator('.search-scope')).toBeVisible()
  const searchCountBeforeClear = searchRequests(requests).length

  await page.locator('#search-mount-clear').click()
  await expect(page.locator('.search-scope')).toHaveCount(0)
  await expect(page.locator('#search-mount')).toHaveValue('')
  await expect(page.locator('#search-mount-clear')).toBeHidden()
  await expect(page.locator('.hit')).toHaveCount(1)
  const unscopedAfterClear = searchRequests(requests).at(-1)!
  expect(searchRequests(requests).length).toBe(searchCountBeforeClear + 1)
  expect(unscopedAfterClear.searchParams.has('mount')).toBe(false)
  expect(unscopedAfterClear.searchParams.get('offset')).toBe('0')
  const clearedUrl = new URL(page.url())
  expect(clearedUrl.searchParams.get('q')).toBe('needle')
  expect(clearedUrl.searchParams.has('mount')).toBe(false)
  expect(clearedUrl.searchParams.has('snapshot_id')).toBe(false)

  // Browser Back restores the exact scoped history entry and re-issues the
  // scoped request with the same mount/pin (catalog is already discovered).
  await page.goBack()
  await expect(page.locator('.search-scope')).toBeVisible()
  await expect(page.locator('.search-scope')).toContainText(SPECIAL_MOUNT)
  await expect(page.locator('#search-mount')).toHaveValue(SPECIAL_MOUNT)
  await expect(page.locator('.hit')).toHaveCount(2)
  const restored = searchRequests(requests).at(-1)!
  expect(restored.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(restored.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(searchRequests(requests).filter((url) => pathOf(url) === '/api/v1/search')).toHaveLength(
    searchCountBeforeClear + 2,
  )
  // Browser Forward returns to the unscoped entry with no mount parameter.
  await page.goForward()
  await expect(page.locator('.search-scope')).toHaveCount(0)
  await expect(page.locator('.hit')).toHaveCount(1)
  expect(searchRequests(requests).at(-1)!.searchParams.has('mount')).toBe(false)
  expect(new URL(page.url()).searchParams.has('mount')).toBe(false)
})

test('switching mount resets offset/results, invalidates pending first page and pending Load more', async ({
  page,
}) => {
  let gateMode: 'first' | 'continue' = 'first'
  let resolveAStarted!: () => void
  const aStarted = new Promise<void>((resolve) => {
    resolveAStarted = resolve
  })
  let firstRelease: (() => void) | null = null
  let releaseBMore: (() => void) | null = null
  await installMountMocks(page, {
    searchGate: (url) => {
      const mount = url.searchParams.get('mount')
      const offset = Number(url.searchParams.get('offset') ?? '0')
      if (gateMode === 'first' && mount === 'a' && offset === 0) {
        resolveAStarted()
        return new Promise<void>((resolve) => {
          firstRelease = resolve
        })
      }
      if (gateMode === 'continue' && mount === 'b' && offset === 1) {
        return new Promise<void>((resolve) => {
          releaseBMore = resolve
        })
      }
      return Promise.resolve()
    },
    search: (url) => {
      const mount = url.searchParams.get('mount')
      const offset = Number(url.searchParams.get('offset') ?? '0')
      if (mount === 'a') {
        return {
          json: searchBody(SNAPSHOT, [hit('a/src/old.c', 0, 0, 'old A response')]),
        }
      }
      if (mount === 'b') {
        if (offset === 0) {
          return {
            json: searchBody(SNAPSHOT, [hit('b/src/first.c', 0, 0, 'new B page')], {
              next_offset: 1,
              complete: false,
              truncated: false,
            }),
          }
        }
        return { json: searchBody(SNAPSHOT, [hit('b/src/second.c', 0, 0, 'B continuation')]) }
      }
      return { json: searchBody(SNAPSHOT, [hit('a/src/all.c', 0, 0, 'unscoped')]) }
    },
  })
  await openApp(page)
  await expect(page.locator('#search-mount')).toBeVisible()
  await page.locator('#search').fill('pressure')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit .tx')).toHaveText(['unscoped'])
  await page.locator('#search-mount').selectOption('a')
  // A request is now held (selecting mount reruns the committed query).
  await aStarted
  await page.locator('#search-mount').selectOption('b')
  await expect(page.locator('.hit .tx')).toHaveText(['new B page'])
  await expect(page.locator('.search-scope')).toContainText('Full-text scope: b')
  expect(new URL(page.url()).searchParams.get('mount')).toBe('b')
  // Release late A first page: it must not pollute B's scope/results.
  firstRelease?.()
  await page.waitForTimeout(150)
  await expect(page.locator('.hit .tx')).toHaveText(['new B page'])
  await expect(page.locator('.search-scope')).toContainText('Full-text scope: b')
  expect(new URL(page.url()).searchParams.get('mount')).toBe('b')
  await expect(page.locator('.search-more')).toBeVisible()

  // Continuation race: hold B offset=2; switch to A; release late continuation.
  gateMode = 'continue'
  await page.locator('.search-more').click()
  await expect(page.locator('.search-more')).toHaveText('Loading…')
  await page.locator('#search-mount').selectOption('a')
  await expect(page.locator('.hit .tx')).toHaveText(['old A response'])
  await expect(page.locator('.search-scope')).toContainText('Full-text scope: a')
  expect(new URL(page.url()).searchParams.get('mount')).toBe('a')
  // Release old B continuation; it must be dropped and cannot append to A.
  releaseBMore?.()
  await page.waitForTimeout(150)
  await expect(page.locator('.hit .tx')).toHaveText(['old A response'])
  await expect(page.locator('.search-scope')).toContainText('Full-text scope: a')
  await expect(page.locator('.search-more')).toHaveCount(0)
  expect(new URL(page.url()).searchParams.get('mount')).toBe('a')
})

test('workspace discovery late/failed/malformed never breaks unscoped search or offers false mount filtering', async ({
  page,
}) => {
  // Late workspace response: unscoped full search works before discovery
  // resolves; late discovery only populates the selector without rerunning search.
  let releaseWorkspace!: () => void
  const workspaceGate = new Promise<void>((resolve) => {
    releaseWorkspace = resolve
  })
  const requests = apiRequests(page)
  let workspaceMode:
    | 'valid'
    | 'empty'
    | 'null-mount'
    | 'bad-mount'
    | 'bad-selection'
    | 'wrong-echo'
    | 'wrong-generation'
    | 'error' = 'valid'
  await installMountMocks(page, {
    workspaceGate: () => workspaceGate,
    workspace: () => {
      if (workspaceMode === 'valid') {
        return { json: workspaceBody(SNAPSHOT, MOUNTS) }
      }
      if (workspaceMode === 'empty') {
        return { json: workspaceBody(SNAPSHOT, []) }
      }
      if (workspaceMode === 'null-mount') {
        return {
          json: {
            snapshot_id: SNAPSHOT,
            generation: SNAPSHOT,
            repositories: [{ name: 'legacy', mount: null, files: 1 }],
            selection: null,
          },
        }
      }
      if (workspaceMode === 'bad-mount') {
        return {
          json: workspaceBody(SNAPSHOT, [{ mount: 'a//tools', name: 'bad' }]),
        }
      }
      if (workspaceMode === 'bad-selection') {
        return {
          json: workspaceBody(SNAPSHOT, MOUNTS, {
            schema_version: 1,
            kind: 'openxref-manifest-mount-subset',
            mode: 'explicit_mounts',
            selected_mounts: ['a/tools', SPECIAL_MOUNT],
            captured_files: 2,
          }),
        }
      }
      if (workspaceMode === 'wrong-echo') {
        return {
          json: workspaceBody('other-snapshot', MOUNTS, null, {
            generation: 'other-snapshot',
          }),
        }
      }
      if (workspaceMode === 'wrong-generation') {
        return {
          json: workspaceBody(SNAPSHOT, MOUNTS, null, {
            generation: 'other-generation',
          }),
        }
      }
      return { status: 500, json: { error: 'workspace down', code: 'internal' } }
    },
  })
  await openApp(page)
  // Workspace is still pending: no selector is offered, unscoped search works.
  await expect(page.locator('#search-mount-wrap')).toBeHidden()
  await page.locator('#search').fill('needle')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit .tx')).toHaveText(['int needle_all;'])
  const firstSearch = searchRequests(requests)
  expect(firstSearch).toHaveLength(1)
  expect(firstSearch[0].searchParams.has('mount')).toBe(false)
  const resultsBefore = await page.locator('#results').innerText()
  const urlBefore = page.url()

  releaseWorkspace()
  await expect(page.locator('#search-mount-wrap')).toBeVisible()
  await expect(page.locator('#search-mount option')).toHaveCount(1 + MOUNTS.length)
  await expect(page.locator('#search-mount')).toHaveValue('')
  await page.waitForTimeout(100)
  // Late discovery must not rerun search, change results, URL or issue a mount request.
  expect(searchRequests(requests)).toHaveLength(1)
  expect(searchRequests(requests)[0].searchParams.has('mount')).toBe(false)
  expect(page.url()).toBe(urlBefore)
  expect(await page.locator('#results').innerText()).toBe(resultsBefore)
  await expect(page.locator('.search-scope')).toHaveCount(0)

  for (const mode of ['empty', 'null-mount', 'bad-mount', 'bad-selection', 'wrong-echo', 'wrong-generation', 'error'] as const) {
    workspaceMode = mode
    // Fresh page reload so discovery runs again for the new workspace response.
    await page.goto('./')
    await expect(page.locator('#stats')).toContainText('2 files')
    await expect(page.locator('#search-mount-wrap')).toBeHidden()
    await expect(page.locator('#search-mount option')).toHaveCount(0)
    const before = searchRequests(requests).length
    await page.locator('#search').fill('needle')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.hit')).toHaveCount(1)
    const after = searchRequests(requests).length
    expect(after).toBe(before + 1)
    expect(searchRequests(requests).at(-1)!.searchParams.has('mount')).toBe(false)
  }
})

test('workspace subset only offers captured selection mounts and valid subset scopes correctly', async ({
  page,
}) => {
  const captured: MountFixture[] = [
    { mount: 'a/tools', name: 'shared/project' },
    { mount: SPECIAL_MOUNT, name: 'shared/project' },
  ]
  const selection = {
    schema_version: 1,
    kind: 'openxref-manifest-mount-subset',
    mode: 'explicit_mounts',
    selected_mounts: captured.map((m) => m.mount),
    captured_files: 2,
  }
  await installMountMocks(page, {
    workspace: { json: workspaceBody(SNAPSHOT, captured, selection) },
  })
  await openApp(page)
  await expect(page.locator('#search-mount-wrap')).toBeVisible()
  const values = await page
    .locator('#search-mount option')
    .evaluateAll((els) => els.map((el) => (el as HTMLOptionElement).value))
  expect(values).toEqual(['', 'a/tools', SPECIAL_MOUNT])
  await expect(page.locator('#search-mount')).toBeVisible()
  await page.locator('#search').fill('needle')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit .tx')).toHaveText(['int needle_all;'])
  await page.locator('#search-mount').selectOption('a/tools')
  await expect(page.locator('.hit .tx')).toHaveText(['int needle_a/tools;'])
  await expect(page.locator('.search-scope')).toContainText('Full-text scope: a/tools')
})

test('other search modes never send mount or claim scope; Full mode restores the chosen scope explicitly', async ({
  page,
}) => {
  const requests = apiRequests(page)
  await installMountMocks(page, {
    search: (url) => {
      const mount = url.searchParams.get('mount')
      return {
        json: searchBody(SNAPSHOT, [
          hit(mount ? `${mount}/src/needle.c` : 'a/src/needle.c', 0, 0, `needle ${mount ?? 'all'}`),
        ]),
      }
    },
  })
  await openApp(page)
  await expect(page.locator('#search-mount')).toBeVisible()
  await page.locator('#search').fill('needle')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit .tx')).toHaveText(['needle all'])
  await page.locator('#search-mount').selectOption('b')
  await expect(page.locator('.search-scope')).toContainText('b')
  const scopedUrl = page.url()
  const scopedSearchCount = searchRequests(requests).length

  // File path mode: wrapper hidden, no mount param, no scope banner, URL has no mount.
  await page.locator('#search-mode').selectOption('file')
  await expect(page.locator('.file-hit .tx')).toHaveText(['src/file.c'])
  await expect(page.locator('#search-mount-wrap')).toBeHidden()
  await expect(page.locator('.search-scope')).toHaveCount(0)
  const fileRequest = requests.filter((url) => pathOf(url) === '/api/v1/files').at(-1)!
  expect(fileRequest.searchParams.has('mount')).toBe(false)
  expect(new URL(page.url()).searchParams.has('mount')).toBe(false)
  expect(new URL(page.url()).searchParams.get('mode')).toBe('file')
  expect(searchRequests(requests)).toHaveLength(scopedSearchCount)

  // Definition/symbol mode also sends no mount.
  await page.locator('#search-mode').selectOption('defs')
  await expect(page.locator('.symbol-hit')).toHaveCount(0)
  await expect(page.locator('#search-mount-wrap')).toBeHidden()
  const symbolRequest = requests.filter((url) => pathOf(url) === '/api/v1/symbols').at(-1)!
  expect(symbolRequest.searchParams.has('mount')).toBe(false)
  expect(new URL(page.url()).searchParams.has('mount')).toBe(false)
  expect(searchRequests(requests)).toHaveLength(scopedSearchCount)

  // Browser Back to the File entry (after Definition) and then to scoped Full;

  // Forward returns through the unscoped non-Full entries.
  await page.goBack()
  await expect(page.locator('#search-mount-wrap')).toBeHidden()
  await expect(page.locator('.search-scope')).toHaveCount(0)
  expect(new URL(page.url()).searchParams.get('mode')).toBe('file')
  expect(new URL(page.url()).searchParams.has('mount')).toBe(false)
  await page.goBack()
  await expect(page.locator('.search-scope')).toContainText('b')
  await expect(page.locator('#search-mount')).toHaveValue('b')
  await expect(page.locator('#search-mount-wrap')).toBeVisible()
  expect(searchRequests(requests).at(-1)!.searchParams.get('mount')).toBe('b')
  expect(new URL(page.url()).searchParams.get('mount')).toBe('b')
  await page.goForward()
  await expect(page.locator('#search-mount-wrap')).toBeHidden()
  await expect(page.locator('.search-scope')).toHaveCount(0)
  await page.goForward()
  await expect(page.locator('#search-mount-wrap')).toBeHidden()
  await expect(page.locator('.search-scope')).toHaveCount(0)

  // Switching explicitly back to Full mode restores the saved mount scope
  // (visible selector + mount request + URL), not a silent fallback.
  const beforeReturn = searchRequests(requests).length
  await page.locator('#search-mode').selectOption('full')
  await expect(page.locator('.search-scope')).toContainText('b')
  await expect(page.locator('#search-mount')).toHaveValue('b')
  expect(searchRequests(requests).length).toBe(beforeReturn + 1)
  const returned = searchRequests(requests).at(-1)!
  expect(returned.searchParams.get('mount')).toBe('b')
  expect(returned.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page.url()).searchParams.get('mount')).toBe('b')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  void scopedUrl
})

test('scoped URL restore validates exact snapshot pin and captured mount; unavailable scopes require explicit unscoped choice', async ({
  page,
}) => {
  const requests = apiRequests(page)
  await installMountMocks(page, {
    search: (url) => {
      const mount = url.searchParams.get('mount')
      return {
        json: searchBody(SNAPSHOT, [
          hit(mount ? `${mount}/src/restored.c` : 'a/src/unscoped.c', 0, 0, 'restored'),
        ]),
      }
    },
  })
  const scoped = new URL('http://127.0.0.1:4173/openxref/')
  scoped.searchParams.set('q', 'needle')
  scoped.searchParams.set('mount', SPECIAL_MOUNT)
  scoped.searchParams.set('snapshot_id', SNAPSHOT)
  await page.goto(scoped.toString())
  await expect(page.locator('.search-scope')).toContainText(SPECIAL_MOUNT)
  await expect(page.locator('.hit .tx')).toHaveText(['restored'])
  await expect(page.locator('.group[data-path] .file-link')).toHaveText([
    `${SPECIAL_MOUNT}/src/restored.c`,
  ])
  expect(searchRequests(requests)).toHaveLength(1)
  expect(searchRequests(requests)[0].searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(searchRequests(requests)[0].searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  const cases: Array<{
    url: URL
    reason: string
  }> = []

  const missingPin = new URL('http://127.0.0.1:4173/openxref/')
  missingPin.searchParams.set('q', 'needle')
  missingPin.searchParams.set('mount', SPECIAL_MOUNT)
  cases.push({ url: missingPin, reason: 'missing snapshot_id' })

  const unknownMount = new URL('http://127.0.0.1:4173/openxref/')
  unknownMount.searchParams.set('q', 'needle')
  unknownMount.searchParams.set('mount', 'not-in-catalog')
  unknownMount.searchParams.set('snapshot_id', SNAPSHOT)
  cases.push({ url: unknownMount, reason: 'not in' })

  // A legacy/single-repository workspace with no mount catalog.
  for (const c of cases) {
    await page.goto(c.url.toString())
    await expect(page.locator('.search-mount-unavailable')).toBeVisible()
    await expect(page.locator('.search-mount-unavailable')).toHaveAttribute('role', 'alert')
    await expect(page.locator('.search-mount-unavailable')).toContainText('No unscoped fallback')
    if (c.reason === 'missing snapshot_id') {
      await expect(page.locator('.search-mount-unavailable')).toContainText('snapshot_id')
    } else {
      await expect(page.locator('.search-mount-unavailable')).toContainText(c.reason)
    }
    const before = searchRequests(requests).length
    await page.waitForTimeout(100)
    expect(searchRequests(requests)).toHaveLength(before)
    await expect(page.locator('.hit')).toHaveCount(0)
    const clear = page.locator('.search-mount-unavailable-clear')
    await expect(clear).toBeVisible()
    await clear.click()
    await expect(page.locator('.hit .tx')).toHaveText(['restored'])
    expect(searchRequests(requests).length).toBe(before + 1)
    expect(searchRequests(requests).at(-1)!.searchParams.has('mount')).toBe(false)
    const afterClear = new URL(page.url())
    expect(afterClear.searchParams.get('q')).toBe('needle')
    expect(afterClear.searchParams.has('mount')).toBe(false)
    expect(afterClear.searchParams.has('snapshot_id')).toBe(false)
  }

  // No readable mount catalog: scoped URL must not issue a scoped request or
  // silently fall back; explicit button runs unscoped.
  await page.unroute('**/api/v1/**')
  await installMountMocks(page, {
    workspace: { json: workspaceBody(SNAPSHOT, []) },
    search: (url) => {
      const mount = url.searchParams.get('mount')
      return {
        json: searchBody(SNAPSHOT, [
          hit(mount ? `${mount}/src/restored.c` : 'a/src/unscoped.c', 0, 0, 'restored'),
        ]),
      }
    },
  })
  const noCatalog = new URL('http://127.0.0.1:4173/openxref/')
  noCatalog.searchParams.set('q', 'needle')
  noCatalog.searchParams.set('mount', 'a')
  noCatalog.searchParams.set('snapshot_id', SNAPSHOT)
  await page.goto(noCatalog.toString())
  await expect(page.locator('.search-mount-unavailable')).toBeVisible()
  await expect(page.locator('.search-mount-unavailable')).toContainText('no mount catalog')
  const beforeNoCatalog = searchRequests(requests).length
  await page.waitForTimeout(100)
  expect(searchRequests(requests)).toHaveLength(beforeNoCatalog)
  const noCatalogUrl = page.url()
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(150)
  expect(searchRequests(requests)).toHaveLength(beforeNoCatalog)
  expect(page.url()).toBe(noCatalogUrl)
  await expect(page.locator('.search-mount-unavailable')).toBeVisible()
  await page.locator('.search-mount-unavailable-clear').click()
  await expect(page.locator('.hit .tx')).toHaveText(['restored'])
  expect(searchRequests(requests).length).toBe(beforeNoCatalog + 1)
  expect(searchRequests(requests).at(-1)!.searchParams.has('mount')).toBe(false)
})

test('cross-pin scoped URL on a different loaded snapshot clearly prompts and only unscoped action continues', async ({
  page,
}) => {
  const requests = apiRequests(page)
  await installMountMocks(page, {
    search: (url) => ({
      json: searchBody(SNAPSHOT, [hit('a/src/unscoped.c', 0, 0, 'unscoped after pin')]),
    }),
  })
  const old = new URL('http://127.0.0.1:4173/openxref/')
  old.searchParams.set('q', 'needle')
  old.searchParams.set('mount', 'a')
  old.searchParams.set('snapshot_id', 'fixture-old-snapshot')
  await page.goto(old.toString())
  // Bootstrap pinned stats 409 must not initialize another snapshot or send search.
  await expect(page.locator('.search-mount-unavailable')).toBeVisible()
  await expect(page.locator('.search-mount-unavailable')).toContainText('fixture-old-snapshot')
  await expect(page.locator('.search-mount-unavailable')).toContainText('No unscoped fallback')
  expect(searchRequests(requests)).toHaveLength(0)
  await page.waitForTimeout(100)
  expect(searchRequests(requests)).toHaveLength(0)
  const oldPinPromptUrl = page.url()
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(150)
  expect(searchRequests(requests)).toHaveLength(0)
  expect(page.url()).toBe(oldPinPromptUrl)
  await expect(page.locator('.search-mount-unavailable')).toBeVisible()

  // User actively chooses unscoped: reload without pin/mount loads CURRENT and searches unscoped.
  await page.locator('.search-mount-unavailable-clear').click()
  await expect(page.locator('.hit .tx')).toHaveText(['unscoped after pin'])
  await expect(page.locator('.search-scope')).toHaveCount(0)
  expect(searchRequests(requests)).toHaveLength(1)
  expect(searchRequests(requests)[0].searchParams.has('mount')).toBe(false)
  const urlAfter = new URL(page.url())
  expect(urlAfter.searchParams.get('q')).toBe('needle')
  expect(urlAfter.searchParams.has('mount')).toBe(false)
  expect(urlAfter.searchParams.has('snapshot_id')).toBe(false)

  // History restore of an old pinned scoped entry while the loaded snapshot is
  // current also prompts and sends zero search requests until explicit action.
  await page.evaluate(() => {
    history.pushState(
      {},
      '',
      './?q=needle&mount=a&snapshot_id=fixture-old-snapshot',
    )
    window.dispatchEvent(new PopStateEvent('popstate'))
  })
  await expect(page.locator('.search-mount-unavailable')).toBeVisible()
  await expect(page.locator('.search-mount-unavailable')).toContainText('fixture-old-snapshot')
  const beforeAction = searchRequests(requests).length
  await page.waitForTimeout(100)
  expect(searchRequests(requests)).toHaveLength(beforeAction)
  const restoredOldPinUrl = page.url()
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(150)
  expect(searchRequests(requests)).toHaveLength(beforeAction)
  expect(page.url()).toBe(restoredOldPinUrl)
  await expect(page.locator('.search-mount-unavailable')).toBeVisible()
  await page.locator('.search-mount-unavailable-clear').click()
  await expect(page.locator('.hit .tx')).toHaveText(['unscoped after pin'])
  expect(searchRequests(requests).length).toBe(beforeAction + 1)
  expect(searchRequests(requests).at(-1)!.searchParams.has('mount')).toBe(false)
})

test('scoped partial/truncated/empty states are explicit while snapshot 409 and busy errors keep existing behavior', async ({
  page,
}) => {
  const requests = apiRequests(page)
  await installMountMocks(page, {
    mounts: [
      ...MOUNTS,
      { mount: 'unsupported', name: 'shared/project' },
      { mount: 'gone', name: 'shared/project' },
    ],
    search: (url) => {
      const mount = url.searchParams.get('mount')
      const query = url.searchParams.get('q') ?? ''
      if (!mount) {
        if (query === 'busy') {
          return {
            status: 503,
            json: { error: 'server busy', code: 'busy', retryable: true },
          }
        }
        if (query === 'stale') {
          return {
            status: 409,
            json: { error: 'snapshot mismatch', code: 'snapshot_mismatch' },
          }
        }
        return { json: searchBody(SNAPSHOT, [hit('a/src/all.c', 0, 0, 'all')]) }
      }
      if (mount === 'unsupported') {
        return {
          status: 409,
          json: { error: 'catalog unsupported', code: 'mount_search_catalog_unsupported' },
        }
      }
      if (mount === 'gone') {
        return { status: 404, json: { error: 'mount missing', code: 'not_found' } }
      }
      if (query === 'trunc') {
        return {
          json: searchBody(SNAPSHOT, [hit('b/src/trunc.c', 0, 0, 'trunc hit')], {
            complete: false,
            truncated: true,
            next_offset: null,
            candidate_files: 5,
            scanned_files: 5,
          }),
        }
      }
      if (query === 'more') {
        return {
          json: searchBody(SNAPSHOT, [hit('b/src/more.c', 0, 0, 'more hit')], {
            complete: false,
            truncated: false,
            next_offset: 1,
          }),
        }
      }
      if (query === 'empty') {
        return { json: searchBody(SNAPSHOT, []) }
      }
      return { json: searchBody(SNAPSHOT, [hit('b/src/ok.c', 0, 0, 'ok')]) }
    },
  })
  await openApp(page)
  await page.locator('#search').fill('needle')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit .tx')).toHaveText(['all'])
  await page.locator('#search-mount').selectOption('b')
  await expect(page.locator('.search-scope')).toBeVisible()

  await page.locator('#search').fill('trunc')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.search-scope-partial.search-scope-truncated')).toBeVisible()
  await expect(page.locator('.search-scope-partial')).toContainText('truncated')
  await expect(page.locator('.search-scope-partial')).toContainText(`mount b`)
  await expect(page.locator('.hit .tx')).toHaveText(['trunc hit'])
  await expect(page.locator('.search-more')).toHaveCount(0)

  await page.locator('#search').fill('more')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.search-scope-partial')).toBeVisible()
  await expect(page.locator('.search-scope-partial')).not.toHaveClass(/search-scope-truncated/)
  await expect(page.locator('.search-scope-partial')).toContainText('Load more')
  await expect(page.locator('.search-more')).toBeVisible()

  await page.locator('#search').fill('empty')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.search-scope-empty')).toBeVisible()
  await expect(page.locator('.search-scope-empty')).toContainText('No matches in mount b')
  await expect(page.locator('.hit')).toHaveCount(0)
  await expect(page.locator('.search-more')).toHaveCount(0)
  await expect(page.locator('.search-scope')).toContainText('Full-text scope: b')

  // Scoped catalog 409 is a typed scoped error with explicit clear, never an
  // implicit unscoped fallback or a misleading global snapshot-changed state.
  await page.locator('#search-mount').selectOption('unsupported')
  await expect(page.locator('.search-mount-error')).toBeVisible()
  await expect(page.locator('.search-mount-error')).toHaveAttribute('data-http-status', '409')
  await expect(page.locator('.search-mount-error')).toHaveAttribute(
    'data-error-code',
    'mount_search_catalog_unsupported',
  )
  await expect(page.locator('.search-mount-error')).toContainText('No unscoped fallback')
  await expect(page.locator('#stats')).not.toContainText('snapshot changed')
  const countBeforeClear = searchRequests(requests).length
  await page.waitForTimeout(100)
  expect(searchRequests(requests)).toHaveLength(countBeforeClear)
  await page.locator('.search-mount-error-clear').click()
  await expect(page.locator('.hit .tx')).toHaveText(['all'])
  expect(searchRequests(requests).length).toBe(countBeforeClear + 1)
  expect(searchRequests(requests).at(-1)!.searchParams.has('mount')).toBe(false)

  // 404 unknown mount is also explicit and fail-closed.
  await page.locator('#search').fill('needle')
  await page.locator('#search-mount').selectOption('gone')
  await expect(page.locator('.search-mount-error')).toHaveAttribute('data-http-status', '404')
  await expect(page.locator('.search-mount-error')).toHaveAttribute('data-error-code', 'not_found')
  await expect(page.locator('.search-mount-error-clear')).toBeVisible()

  // Unscoped stale snapshot 409 keeps existing global "snapshot changed" + Reload.
  await page.goto('./?q=stale')
  await expect(page.locator('#stats')).toContainText('snapshot changed')
  await expect(page.locator('#stats button')).toHaveText('Reload')
  expect(searchRequests(requests).at(-1)!.searchParams.has('mount')).toBe(false)

  // Unscoped busy 503 keeps existing inline API error without retry/fallback.
  await page.goto('./?q=busy')
  await expect(page.locator('#results .error')).toContainText('server busy')
  const busyCount = searchRequests(requests).length
  await page.waitForTimeout(100)
  expect(searchRequests(requests)).toHaveLength(busyCount)
  expect(searchRequests(requests).at(-1)!.searchParams.has('mount')).toBe(false)
})

test('unresolved scoped restore never degrades on Full Enter and keeps prompt/URL until explicit clear or verified mount choice', async ({
  page,
}) => {
  const requests = apiRequests(page)
  await installMountMocks(page, {
    search: (url) => {
      const mount = url.searchParams.get('mount')
      return {
        json: searchBody(SNAPSHOT, [
          hit(
            mount ? `${mount}/src/hit.c` : 'a/src/unscoped.c',
            0,
            0,
            mount ? `hit ${mount}` : 'unscoped hit',
          ),
        ]),
      }
    },
  })

  const failureUrls = [
    `./?q=needle&mode=full&snapshot_id=${SNAPSHOT}&mount=not-captured`,
    `./?q=needle&mode=full&mount=${SPECIAL_MOUNT}`,
    `./?q=needle&mode=full&snapshot_id=${SNAPSHOT}&mount=`,
    `./?q=needle&mode=full&snapshot_id=old-pin-for-scope&mount=a`,
  ]
  for (const url of failureUrls) {
    await page.goto(url)
    const prompt = page.locator('.search-mount-unavailable')
    await expect(prompt).toBeVisible()
    const before = searchRequests(requests).length
    const urlBefore = page.url()
    const promptText = await prompt.innerText()
    // Enter on the untouched scoped query must not become an unscoped search.
    await page.locator('#search').focus()
    await page.locator('#search').press('Enter')
    await page.waitForTimeout(150)
    expect(searchRequests(requests)).toHaveLength(before)
    expect(page.url()).toBe(urlBefore)
    await expect(prompt).toBeVisible()
    expect(await prompt.innerText()).toBe(promptText)
    await expect(page.locator('.hit')).toHaveCount(0)
    // Editing the draft query and submitting Full is likewise not consent to
    // drop the unresolved scope.
    await page.locator('#search').fill('changed draft')
    await page.locator('#search').press('Enter')
    await page.waitForTimeout(150)
    expect(searchRequests(requests)).toHaveLength(before)
    expect(page.url()).toBe(urlBefore)
    await expect(prompt).toBeVisible()
    expect(await prompt.innerText()).toBe(promptText)
    await expect(page.locator('.hit')).toHaveCount(0)
    // Explicit unscoped action sends exactly one unscoped request.
    await prompt.locator('.search-mount-unavailable-clear').click()
    await expect(page.locator('.hit .tx')).toHaveText(['unscoped hit'])
    expect(searchRequests(requests)).toHaveLength(before + 1)
    const cleared = searchRequests(requests).at(-1)!
    expect(cleared.searchParams.has('mount')).toBe(false)
    expect(cleared.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    const clearedUrl = new URL(page.url())
    expect(clearedUrl.searchParams.get('q')).toBe('needle')
    expect(clearedUrl.searchParams.has('mount')).toBe(false)
    expect(clearedUrl.searchParams.has('snapshot_id')).toBe(false)
    await page.waitForTimeout(100)
    expect(searchRequests(requests)).toHaveLength(before + 1)
  }

  // Picking a verified catalog mount from the unresolved prompt is the other
  // explicit scope choice; it clears unresolved and scopes subsequent Enter.
  await page.goto(
    `./?q=needle&mode=full&snapshot_id=${SNAPSHOT}&mount=not-captured`,
  )
  await expect(page.locator('.search-mount-unavailable')).toBeVisible()
  const beforePick = searchRequests(requests).length
  await page.locator('#search-mount').selectOption('a')
  await expect(page.locator('.search-mount-unavailable')).toHaveCount(0)
  await expect(page.locator('.search-scope')).toContainText('Full-text scope: a')
  await expect(page.locator('.hit .tx')).toHaveText(['hit a'])
  expect(searchRequests(requests)).toHaveLength(beforePick + 1)
  const picked = searchRequests(requests).at(-1)!
  expect(picked.searchParams.get('mount')).toBe('a')
  expect(picked.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit .tx')).toHaveText(['hit a'])
  expect(searchRequests(requests)).toHaveLength(beforePick + 2)
  const pickedResubmit = searchRequests(requests).at(-1)!
  expect(pickedResubmit.searchParams.get('mount')).toBe('a')
  expect(pickedResubmit.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page.url()).searchParams.get('mount')).toBe('a')

  // Positive control: a genuinely recovered valid scoped URL stays scoped on
  // subsequent explicit Enter (never unscoped).
  await page.goto(`./?q=needle&mount=a&snapshot_id=${SNAPSHOT}`)
  await expect(page.locator('.search-scope')).toContainText('Full-text scope: a')
  const recoveredCount = searchRequests(requests).length
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit .tx')).toHaveText(['hit a'])
  expect(searchRequests(requests)).toHaveLength(recoveredCount + 1)
  const recoveredSubmit = searchRequests(requests).at(-1)!
  expect(recoveredSubmit.searchParams.get('mount')).toBe('a')
  expect(recoveredSubmit.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page.url()).searchParams.get('mount')).toBe('a')

  // Mode switch away to File runs explicitly unscoped File search (never
  // /search); switching back to Full restores the unresolved prompt and scoped
  // URL with zero search request, and Back/Forward preserve that behavior.
  await page.goto(
    `./?q=needle&mode=full&snapshot_id=${SNAPSHOT}&mount=not-captured`,
  )
  await expect(page.locator('.search-mount-unavailable')).toBeVisible()
  const modeStartCount = searchRequests(requests).length
  await page.locator('#search-mode').selectOption('file')
  await expect(page.locator('.file-hit .tx')).toHaveText(['src/file.c'])
  expect(searchRequests(requests)).toHaveLength(modeStartCount)
  const fileModeUrl = new URL(page.url())
  expect(fileModeUrl.searchParams.get('mode')).toBe('file')
  expect(fileModeUrl.searchParams.has('mount')).toBe(false)

  await page.locator('#search-mode').selectOption('full')
  await expect(page.locator('.search-mount-unavailable')).toBeVisible()
  await expect.poll(() => searchRequests(requests).length).toBe(modeStartCount)
  const restoredScopeUrl = new URL(page.url())
  expect(restoredScopeUrl.searchParams.get('q')).toBe('needle')
  expect(restoredScopeUrl.searchParams.get('mount')).toBe('not-captured')
  expect(restoredScopeUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  const restoredPromptUrl = page.url()
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(150)
  expect(searchRequests(requests)).toHaveLength(modeStartCount)
  expect(page.url()).toBe(restoredPromptUrl)
  await expect(page.locator('.search-mount-unavailable')).toBeVisible()

  await page.goBack()
  await expect(page.locator('.file-hit .tx')).toHaveText(['src/file.c'])
  await expect(page.locator('.search-mount-unavailable')).toHaveCount(0)
  expect(new URL(page.url()).searchParams.get('mode')).toBe('file')
  expect(searchRequests(requests)).toHaveLength(modeStartCount)
  await page.goBack()
  await expect(page.locator('.search-mount-unavailable')).toBeVisible()
  expect(new URL(page.url()).searchParams.get('mount')).toBe('not-captured')
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(searchRequests(requests)).toHaveLength(modeStartCount)
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(150)
  expect(searchRequests(requests)).toHaveLength(modeStartCount)
  await page.goForward()
  await expect(page.locator('.file-hit .tx')).toHaveText(['src/file.c'])
  expect(searchRequests(requests)).toHaveLength(modeStartCount)
  await page.goForward()
  await expect(page.locator('.search-mount-unavailable')).toBeVisible()
  expect(new URL(page.url()).searchParams.get('mount')).toBe('not-captured')
  expect(searchRequests(requests)).toHaveLength(modeStartCount)
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(150)
  expect(searchRequests(requests)).toHaveLength(modeStartCount)
  // Only the explicit unscoped action changes the scope.
  await page.locator('.search-mount-unavailable-clear').click()
  await expect(page.locator('.hit .tx')).toHaveText(['unscoped hit'])
  expect(searchRequests(requests)).toHaveLength(modeStartCount + 1)
  expect(searchRequests(requests).at(-1)!.searchParams.has('mount')).toBe(false)
  expect(new URL(page.url()).searchParams.has('mount')).toBe(false)
  expect(new URL(page.url()).searchParams.get('q')).toBe('needle')
})

test('scoped server catalog errors remain unresolved across Enter until clear or a verified mount choice', async ({
  page,
}) => {
  const requests = apiRequests(page)
  await installMountMocks(page, {
    mounts: [
      ...MOUNTS,
      { mount: 'unsupported', name: 'shared/project' },
      { mount: 'gone', name: 'shared/project' },
    ],
    search: (url) => {
      const mount = url.searchParams.get('mount')
      if (mount === 'unsupported') {
        return {
          status: 409,
          json: { error: 'catalog unsupported', code: 'mount_search_catalog_unsupported' },
        }
      }
      if (mount === 'gone') {
        return { status: 404, json: { error: 'mount missing', code: 'not_found' } }
      }
      return {
        json: searchBody(SNAPSHOT, [
          hit(
            mount ? `${mount}/src/hit.c` : 'a/src/unscoped.c',
            0,
            0,
            mount ? `hit ${mount}` : 'unscoped hit',
          ),
        ]),
      }
    },
  })
  await openApp(page)
  await page.locator('#search').fill('needle')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit .tx')).toHaveText(['unscoped hit'])

  await page.locator('#search-mount').selectOption('unsupported')
  const errorBox = page.locator('.search-mount-error')
  await expect(errorBox).toBeVisible()
  const countAfterError = searchRequests(requests).length
  expect(countAfterError).toBe(2)
  const errorUrl = page.url()
  const errorText = await errorBox.innerText()
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(200)
  // Retry preserves the scoped error/URL and sends neither scoped nor unscoped.
  expect(searchRequests(requests)).toHaveLength(countAfterError)
  expect(page.url()).toBe(errorUrl)
  await expect(errorBox).toBeVisible()
  expect(await errorBox.innerText()).toBe(errorText)

  // Choosing a verified valid mount explicitly resolves the failed scope.
  await page.locator('#search-mount').selectOption('a')
  await expect(errorBox).toHaveCount(0)
  await expect(page.locator('.search-scope')).toContainText('Full-text scope: a')
  await expect(page.locator('.hit .tx')).toHaveText(['hit a'])
  expect(searchRequests(requests)).toHaveLength(countAfterError + 1)
  expect(searchRequests(requests).at(-1)!.searchParams.get('mount')).toBe('a')

  // Back to a 409 scoped catalog error; explicit clear sends exactly one
  // unscoped request and clears unresolved for normal unscoped submissions.
  await page.locator('#search-mount').selectOption('unsupported')
  await expect(errorBox).toBeVisible()
  const beforeClear = searchRequests(requests).length
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(150)
  expect(searchRequests(requests)).toHaveLength(beforeClear)
  await errorBox.locator('.search-mount-error-clear').click()
  await expect(page.locator('.hit .tx')).toHaveText(['unscoped hit'])
  expect(searchRequests(requests)).toHaveLength(beforeClear + 1)
  const cleared = searchRequests(requests).at(-1)!
  expect(cleared.searchParams.has('mount')).toBe(false)
  expect(cleared.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page.url()).searchParams.has('mount')).toBe(false)
  expect(new URL(page.url()).searchParams.has('snapshot_id')).toBe(false)

  // 404 mounted selector is also unresolved on Enter and only explicit clear
  // continues unscoped once.
  await page.locator('#search-mount').selectOption('gone')
  await expect(errorBox).toHaveAttribute('data-http-status', '404')
  const before404Clear = searchRequests(requests).length
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(150)
  expect(searchRequests(requests)).toHaveLength(before404Clear)
  await errorBox.locator('.search-mount-error-clear').click()
  await expect(page.locator('.hit .tx')).toHaveText(['unscoped hit'])
  expect(searchRequests(requests)).toHaveLength(before404Clear + 1)
  expect(searchRequests(requests).at(-1)!.searchParams.has('mount')).toBe(false)
})

test('workspace subset selection sorting and duplicate checks use UTF-8 byte order (BMP U+E000 before supplementary U+10000)', async ({
  page,
}) => {
  const bmpMount = 'z\uE000'
  const supplementaryMount = 'z\u{10000}'
  const mounts = [
    { mount: bmpMount, name: 'shared/project' },
    { mount: supplementaryMount, name: 'shared/project' },
  ]
  const selection = {
    schema_version: 1,
    kind: 'openxref-manifest-mount-subset',
    mode: 'explicit_mounts',
    selected_mounts: [bmpMount, supplementaryMount],
    captured_files: 2,
  }
  // JS UTF-16 order is the opposite of UTF-8 byte order here: supplementary
  // starts with surrogate 0xD800 < 0xE000, while UTF-8 F0 > EE.
  expect(bmpMount < supplementaryMount).toBe(false)
  expect(Buffer.compare(Buffer.from(bmpMount, 'utf8'), Buffer.from(supplementaryMount, 'utf8'))).toBeLessThan(0)

  let currentWorkspace: Record<string, unknown> = workspaceBody(
    SNAPSHOT,
    mounts,
    selection,
  )
  const requests = apiRequests(page)
  await installMountMocks(page, {
    workspace: () => ({ json: currentWorkspace }),
    search: (url) => {
      const mount = url.searchParams.get('mount')
      return {
        json: searchBody(SNAPSHOT, [
          hit(
            mount ? `${mount}/src/hit.c` : 'a/src/unscoped.c',
            0,
            0,
            mount ? `hit ${mount}` : 'unscoped hit',
          ),
        ]),
      }
    },
  })
  await openApp(page)
  await expect(page.locator('#search-mount-wrap')).toBeVisible()
  const optionValues = await page
    .locator('#search-mount option')
    .evaluateAll((els) => els.map((el) => (el as HTMLOptionElement).value))
  expect(optionValues).toEqual(['', bmpMount, supplementaryMount])

  // Both captured mounts restore from their exact scoped URLs and search only
  // their own result.
  for (const mount of [bmpMount, supplementaryMount]) {
    const scoped = new URL('http://127.0.0.1:4173/openxref/')
    scoped.searchParams.set('q', 'needle')
    scoped.searchParams.set('mount', mount)
    scoped.searchParams.set('snapshot_id', SNAPSHOT)
    await page.goto(scoped.toString())
    await expect(page.locator('.search-scope')).toContainText(`Full-text scope: ${mount}`)
    await expect(page.locator('.hit .tx')).toHaveText([`hit ${mount}`])
    const req = searchRequests(requests).at(-1)!
    expect(req.searchParams.get('mount')).toBe(mount)
    expect(req.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(req.searchParams.has('mount')).toBe(true)
    expect(req.href).toContain(`mount=${encodeURIComponent(mount)}`)
    expect(new URL(page.url()).searchParams.get('mount')).toBe(mount)
  }
  expect(encodeURIComponent(supplementaryMount)).toBe('z%F0%90%80%80')
  expect(encodeURIComponent(bmpMount)).toBe('z%EE%80%80')

  // Negative control: reversed selection/repositories order is rejected (not
  // sorted or rewritten) and no scoped request is sent until explicit clear.
  currentWorkspace = workspaceBody(
    SNAPSHOT,
    [mounts[1], mounts[0]],
    {
      ...selection,
      selected_mounts: [supplementaryMount, bmpMount],
    },
  )
  await page.goto('./')
  await expect(page.locator('#stats')).toContainText('2 files')
  await expect(page.locator('#search-mount-wrap')).toBeHidden()
  await expect(page.locator('#search-mount option')).toHaveCount(0)
  const beforeUnsorted = searchRequests(requests).length
  const unsorted = new URL('http://127.0.0.1:4173/openxref/')
  unsorted.searchParams.set('q', 'needle')
  unsorted.searchParams.set('mount', supplementaryMount)
  unsorted.searchParams.set('snapshot_id', SNAPSHOT)
  await page.goto(unsorted.toString())
  await expect(page.locator('.search-mount-unavailable')).toBeVisible()
  await expect(page.locator('.search-mount-unavailable')).toContainText('strictly sorted')
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(150)
  expect(searchRequests(requests)).toHaveLength(beforeUnsorted)
  await expect(page.locator('.search-mount-unavailable')).toBeVisible()
  await page.locator('.search-mount-unavailable-clear').click()
  await expect(page.locator('.hit .tx')).toHaveText(['unscoped hit'])
  expect(searchRequests(requests)).toHaveLength(beforeUnsorted + 1)
  expect(searchRequests(requests).at(-1)!.searchParams.has('mount')).toBe(false)

  // Negative control: duplicate selected_mounts is rejected without rewriting.
  currentWorkspace = workspaceBody(SNAPSHOT, [mounts[0]], {
    ...selection,
    selected_mounts: [bmpMount, bmpMount],
    captured_files: 1,
  })
  await page.goto('./')
  await expect(page.locator('#stats')).toContainText('2 files')
  await expect(page.locator('#search-mount-wrap')).toBeHidden()
  await expect(page.locator('#search-mount option')).toHaveCount(0)
  const beforeDuplicate = searchRequests(requests).length
  const duplicate = new URL('http://127.0.0.1:4173/openxref/')
  duplicate.searchParams.set('q', 'needle')
  duplicate.searchParams.set('mount', bmpMount)
  duplicate.searchParams.set('snapshot_id', SNAPSHOT)
  await page.goto(duplicate.toString())
  await expect(page.locator('.search-mount-unavailable')).toBeVisible()
  await expect(page.locator('.search-mount-unavailable')).toContainText('strictly sorted/unique')
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(150)
  expect(searchRequests(requests)).toHaveLength(beforeDuplicate)
  await expect(page.locator('.search-mount-unavailable')).toBeVisible()
})

function deferredGate(): { promise: Promise<void>; release: () => void } {
  let release!: () => void
  const promise = new Promise<void>((resolve) => {
    release = resolve
  })
  return { promise, release }
}

test('pending scoped catalog verification blocks Full Enter and draft submit, then resolves exactly once scoped after the real workspace gate releases', async ({
  page,
}) => {
  const gate = deferredGate()
  const requests = apiRequests(page)
  await installMountMocks(page, {
    workspaceGate: () => gate.promise,
    search: (url) => {
      const mount = url.searchParams.get('mount')
      return {
        json: searchBody(SNAPSHOT, [
          hit(
            mount ? `${mount}/src/hit.c` : 'a/src/unscoped.c',
            0,
            0,
            mount ? `hit ${mount}` : 'unscoped hit',
          ),
        ]),
      }
    },
  })
  const workspaceRequest = page.waitForRequest((request) => {
    const url = new URL(request.url())
    return (
      url.pathname.replace(/^\/openxref/, '') === '/api/v1/workspace' &&
      url.searchParams.get('snapshot_id') === SNAPSHOT
    )
  })
  const scoped = new URL('http://127.0.0.1:4173/openxref/')
  scoped.searchParams.set('q', 'needle')
  scoped.searchParams.set('mode', 'full')
  scoped.searchParams.set('mount', SPECIAL_MOUNT)
  scoped.searchParams.set('snapshot_id', SNAPSHOT)
  await page.goto(scoped.toString())
  await workspaceRequest
  await expect(page.locator('#search')).toHaveValue('needle')
  const urlBefore = page.url()
  await page.waitForTimeout(100)
  expect(searchRequests(requests)).toHaveLength(0)
  await expect(page.locator('.hit')).toHaveCount(0)

  // Full Enter on the original query while verification is pending.
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(150)
  expect(searchRequests(requests)).toHaveLength(0)
  expect(page.url()).toBe(urlBefore)
  await expect(page.locator('#search')).toHaveValue('needle')
  await expect(page.locator('.hit')).toHaveCount(0)

  // Edited draft + Enter is also not an unscoped Full request.
  await page.locator('#search').fill('changed draft')
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(150)
  expect(searchRequests(requests)).toHaveLength(0)
  expect(page.url()).toBe(urlBefore)
  await expect(page.locator('.hit')).toHaveCount(0)

  // Release the real gated workspace response: exactly one verified scoped
  // request for the original query runs and only its mount result renders.
  gate.release()
  await expect(page.locator('.search-scope')).toContainText(
    `Full-text scope: ${SPECIAL_MOUNT}`,
  )
  await expect(page.locator('.hit .tx')).toHaveText([`hit ${SPECIAL_MOUNT}`])
  await expect(page.locator('.group[data-path] .file-link')).toHaveText([
    `${SPECIAL_MOUNT}/src/hit.c`,
  ])
  expect(searchRequests(requests)).toHaveLength(1)
  const only = searchRequests(requests)[0]
  expect(only.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(only.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(only.searchParams.get('q')).toBe('needle')
  expect(only.searchParams.get('offset')).toBe('0')
  expect(only.searchParams.get('limit')).toBe('100')
  const after = new URL(page.url())
  expect(after.searchParams.get('q')).toBe('needle')
  expect(after.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(after.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  await expect(page.locator('#search')).toHaveValue('needle')
})

test('pending scoped catalog verification of an unknown mount blocks Enter, then becomes unresolved and only explicit clear runs one unscoped request', async ({
  page,
}) => {
  const gate = deferredGate()
  const requests = apiRequests(page)
  await installMountMocks(page, {
    workspaceGate: () => gate.promise,
    search: (url) => {
      const mount = url.searchParams.get('mount')
      return {
        json: searchBody(SNAPSHOT, [
          hit(
            mount ? `${mount}/src/hit.c` : 'a/src/unscoped.c',
            0,
            0,
            mount ? `hit ${mount}` : 'unscoped hit',
          ),
        ]),
      }
    },
  })
  const workspaceRequest = page.waitForRequest((request) => {
    const url = new URL(request.url())
    return (
      url.pathname.replace(/^\/openxref/, '') === '/api/v1/workspace' &&
      url.searchParams.get('snapshot_id') === SNAPSHOT
    )
  })
  const scoped = new URL('http://127.0.0.1:4173/openxref/')
  scoped.searchParams.set('q', 'needle')
  scoped.searchParams.set('mode', 'full')
  scoped.searchParams.set('mount', 'not-captured')
  scoped.searchParams.set('snapshot_id', SNAPSHOT)
  await page.goto(scoped.toString())
  await workspaceRequest
  await expect(page.locator('#search')).toHaveValue('needle')
  const urlBefore = page.url()
  await page.waitForTimeout(100)
  expect(searchRequests(requests)).toHaveLength(0)
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(150)
  expect(searchRequests(requests)).toHaveLength(0)
  expect(page.url()).toBe(urlBefore)
  await page.locator('#search').fill('changed draft')
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(150)
  expect(searchRequests(requests)).toHaveLength(0)
  expect(page.url()).toBe(urlBefore)

  gate.release()
  const prompt = page.locator('.search-mount-unavailable')
  await expect(prompt).toBeVisible()
  await expect(prompt).toContainText('not-captured')
  await page.waitForTimeout(150)
  expect(searchRequests(requests)).toHaveLength(0)
  expect(page.url()).toBe(urlBefore)
  await expect(page.locator('.hit')).toHaveCount(0)

  // Enter after the pending verification became unresolved stays blocked.
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(150)
  expect(searchRequests(requests)).toHaveLength(0)
  expect(page.url()).toBe(urlBefore)
  await expect(prompt).toBeVisible()

  // Explicit clear is the only path that sends exactly one unscoped request.
  await prompt.locator('.search-mount-unavailable-clear').click()
  await expect(page.locator('.hit .tx')).toHaveText(['unscoped hit'])
  expect(searchRequests(requests)).toHaveLength(1)
  const cleared = searchRequests(requests)[0]
  expect(cleared.searchParams.has('mount')).toBe(false)
  expect(cleared.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(cleared.searchParams.get('q')).toBe('needle')
  const clearedUrl = new URL(page.url())
  expect(clearedUrl.searchParams.get('q')).toBe('needle')
  expect(clearedUrl.searchParams.has('mount')).toBe(false)
  expect(clearedUrl.searchParams.has('snapshot_id')).toBe(false)
  await page.waitForTimeout(100)
  expect(searchRequests(requests)).toHaveLength(1)
})

test('pending scoped token/epoch races: mode switch, Back/Forward and late catalog release never overwrite the newer intent or send unscoped Full', async ({
  page,
}) => {
  // Mode switch away while workspace verification is pending; late catalog
  // release must not overwrite File; returning to Full resumes verified scoped.
  const gate = deferredGate()
  const requests = apiRequests(page)
  await installMountMocks(page, {
    workspaceGate: () => gate.promise,
    search: (url) => {
      const mount = url.searchParams.get('mount')
      return {
        json: searchBody(SNAPSHOT, [
          hit(
            mount ? `${mount}/src/hit.c` : 'a/src/unscoped.c',
            0,
            0,
            mount ? `hit ${mount}` : 'unscoped hit',
          ),
        ]),
      }
    },
  })
  const workspaceRequest = page.waitForRequest((request) => {
    const url = new URL(request.url())
    return (
      url.pathname.replace(/^\/openxref/, '') === '/api/v1/workspace' &&
      url.searchParams.get('snapshot_id') === SNAPSHOT
    )
  })
  const scoped = new URL('http://127.0.0.1:4173/openxref/')
  scoped.searchParams.set('q', 'needle')
  scoped.searchParams.set('mode', 'full')
  scoped.searchParams.set('mount', SPECIAL_MOUNT)
  scoped.searchParams.set('snapshot_id', SNAPSHOT)
  await page.goto(scoped.toString())
  await workspaceRequest
  await expect(page.locator('#search')).toHaveValue('needle')

  await page.locator('#search-mode').selectOption('file')
  await expect(page.locator('.file-hit .tx')).toHaveText(['src/file.c'])
  expect(searchRequests(requests)).toHaveLength(0)
  const fileUrl = new URL(page.url())
  expect(fileUrl.searchParams.get('mode')).toBe('file')
  expect(fileUrl.searchParams.has('mount')).toBe(false)

  // Returning to Full while still pending restores the pending scoped URL and
  // sends zero search requests until the same catalog gate resolves.
  await page.locator('#search-mode').selectOption('full')
  await expect.poll(() => new URL(page.url()).searchParams.get('mount')).toBe(
    SPECIAL_MOUNT,
  )
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  await page.waitForTimeout(150)
  expect(searchRequests(requests)).toHaveLength(0)
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await page.waitForTimeout(150)
  expect(searchRequests(requests)).toHaveLength(0)

  gate.release()
  await expect(page.locator('.search-scope')).toContainText(
    `Full-text scope: ${SPECIAL_MOUNT}`,
  )
  await expect(page.locator('.hit .tx')).toHaveText([`hit ${SPECIAL_MOUNT}`])
  expect(searchRequests(requests)).toHaveLength(1)
  expect(searchRequests(requests)[0].searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(searchRequests(requests)[0].searchParams.get('q')).toBe('needle')

  // Back/Forward race on an unscoped Full page whose late workspace discovery
  // is still pending: Back to the unscoped URL must remain a normal All mounts
  // search, stale scoped verification release cannot overwrite it, and
  // Forward verifies and runs the scoped search exactly once.
  const page2 = await page.context().newPage()
  const gate2 = deferredGate()
  const requests2 = apiRequests(page2)
  await installMountMocks(page2, {
    workspaceGate: () => gate2.promise,
    search: (url) => {
      const mount = url.searchParams.get('mount')
      return {
        json: searchBody(SNAPSHOT, [
          hit(
            mount ? `${mount}/src/hit.c` : 'a/src/unscoped.c',
            0,
            0,
            mount ? `hit ${mount}` : 'unscoped hit',
          ),
        ]),
      }
    },
  })
  await page2.goto('./?q=needle')
  // Unscoped Full page is not blocked by late workspace discovery.
  await expect(page2.locator('.hit .tx')).toHaveText(['unscoped hit'])
  expect(searchRequests(requests2)).toHaveLength(1)
  expect(searchRequests(requests2)[0].searchParams.has('mount')).toBe(false)
  const scopedForPage2 = new URL(scoped.toString())
  await page2.evaluate((nextUrl) => {
    history.pushState({}, '', nextUrl)
    window.dispatchEvent(new PopStateEvent('popstate'))
  }, `${scopedForPage2.pathname}${scopedForPage2.search}`)
  await expect(page2.locator('#search')).toHaveValue('needle')
  await page2.waitForTimeout(150)
  expect(searchRequests(requests2)).toHaveLength(1)
  await page2.locator('#search').focus()
  await page2.locator('#search').press('Enter')
  await page2.waitForTimeout(150)
  expect(searchRequests(requests2)).toHaveLength(1)

  await page2.goBack()
  await expect(page2.locator('.hit .tx')).toHaveText(['unscoped hit'])
  await expect(page2.locator('.search-scope')).toHaveCount(0)
  expect(new URL(page2.url()).searchParams.has('mount')).toBe(false)
  expect(new URL(page2.url()).searchParams.get('q')).toBe('needle')
  await expect.poll(() => searchRequests(requests2).length).toBe(2)
  expect(searchRequests(requests2)[1].searchParams.has('mount')).toBe(false)

  gate2.release()
  await page2.waitForTimeout(200)
  // Stale release of the scoped verification cannot overwrite Back's intent.
  expect(new URL(page2.url()).searchParams.has('mount')).toBe(false)
  await expect(page2.locator('.hit .tx')).toHaveText(['unscoped hit'])
  await expect(page2.locator('.search-scope')).toHaveCount(0)
  expect(searchRequests(requests2)).toHaveLength(2)

  await page2.goForward()
  await expect(page2.locator('.search-scope')).toContainText(
    `Full-text scope: ${SPECIAL_MOUNT}`,
  )
  await expect(page2.locator('.hit .tx')).toHaveText([`hit ${SPECIAL_MOUNT}`])
  await expect.poll(() => searchRequests(requests2).length).toBe(3)
  expect(searchRequests(requests2)[2].searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(searchRequests(requests2)[2].searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(new URL(page2.url()).searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  await page2.close()
})

test('Back to the pure empty Full welcome page clears stale pending scope so the next query is one unscoped search', async ({
  page,
}) => {
  const gate = deferredGate()
  let gateActive = false
  const requests = apiRequests(page)
  await installMountMocks(page, {
    workspaceGate: () => (gateActive ? gate.promise : Promise.resolve()),
    search: (url) => {
      const mount = url.searchParams.get('mount')
      return {
        json: searchBody(SNAPSHOT, [
          hit(
            mount ? `${mount}/src/hit.c` : 'a/src/unscoped.c',
            0,
            0,
            mount ? `hit ${mount}` : 'unscoped hit',
          ),
        ]),
      }
    },
  })
  await openApp(page)
  await expect(page.locator('#search-mount-wrap')).toBeVisible()
  // Normal UI flow: choose a mount while query is still empty, then search.
  await page.locator('#search-mount').selectOption(SPECIAL_MOUNT)
  await expect(page.locator('#search')).toHaveValue('')
  expect(new URL(page.url()).searchParams.has('mount')).toBe(false)
  expect(new URL(page.url()).searchParams.has('q')).toBe(false)
  expect(searchRequests(requests)).toHaveLength(0)
  await page.locator('#search').fill('needle')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.search-scope')).toContainText(SPECIAL_MOUNT)
  await expect(page.locator('.hit .tx')).toHaveText([`hit ${SPECIAL_MOUNT}`])
  await expect.poll(() => searchRequests(requests).length).toBe(1)
  expect(new URL(page.url()).searchParams.get('mount')).toBe(SPECIAL_MOUNT)

  // Reload the scoped URL with a gated workspace catalog response.
  gateActive = true
  const workspaceRequest = page.waitForRequest((request) => {
    const url = new URL(request.url())
    return (
      url.pathname.replace(/^\/openxref/, '') === '/api/v1/workspace' &&
      url.searchParams.get('snapshot_id') === SNAPSHOT
    )
  })
  await page.reload()
  await workspaceRequest
  await expect(page.locator('.search-mount-pending')).toBeVisible()
  await expect(page.locator('#search')).toHaveValue('needle')
  expect(searchRequests(requests)).toHaveLength(1)

  // Browser Back to the previous empty `/` welcome entry must clear the old
  // pending scope; typing a new query there is a fresh All mounts search.
  await page.goBack()
  await expect(page.locator('#search')).toHaveValue('')
  await expect(page.locator('#welcome')).toBeVisible()
  await expect(page.locator('.search-mount-pending')).toHaveCount(0)
  expect(new URL(page.url()).searchParams.has('q')).toBe(false)
  expect(new URL(page.url()).searchParams.has('mount')).toBe(false)
  expect(searchRequests(requests)).toHaveLength(1)

  await page.locator('#search').fill('needle')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit .tx')).toHaveText(['unscoped hit'])
  await expect(page.locator('.search-scope')).toHaveCount(0)
  await expect(page.locator('.search-mount-pending')).toHaveCount(0)
  await expect.poll(() => searchRequests(requests).length).toBe(2)
  const unscoped = searchRequests(requests)[1]
  expect(unscoped.searchParams.has('mount')).toBe(false)
  expect(unscoped.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(unscoped.searchParams.get('q')).toBe('needle')
  const welcomeSearchUrl = new URL(page.url())
  expect(welcomeSearchUrl.searchParams.get('q')).toBe('needle')
  expect(welcomeSearchUrl.searchParams.has('mount')).toBe(false)
  expect(welcomeSearchUrl.searchParams.has('snapshot_id')).toBe(false)

  // Releasing the stale old scoped verification must not revive the old scope.
  gate.release()
  await page.waitForTimeout(200)
  expect(searchRequests(requests)).toHaveLength(2)
  expect(new URL(page.url()).searchParams.get('q')).toBe('needle')
  expect(new URL(page.url()).searchParams.has('mount')).toBe(false)
  await expect(page.locator('.hit .tx')).toHaveText(['unscoped hit'])
  await expect(page.locator('.search-scope')).toHaveCount(0)
  await expect(page.locator('.search-mount-pending')).toHaveCount(0)
})

test('empty-query scoped Full URL keeps its URL through pending verification and first valid query runs scoped', async ({
  page,
}) => {
  const gate = deferredGate()
  const requests = apiRequests(page)
  await installMountMocks(page, {
    workspaceGate: () => gate.promise,
    search: (url) => {
      const mount = url.searchParams.get('mount')
      return {
        json: searchBody(SNAPSHOT, [
          hit(
            mount ? `${mount}/src/hit.c` : 'a/src/unscoped.c',
            0,
            0,
            mount ? `hit ${mount}` : 'unscoped hit',
          ),
        ]),
      }
    },
  })
  const workspaceRequest = page.waitForRequest((request) => {
    const url = new URL(request.url())
    return (
      url.pathname.replace(/^\/openxref/, '') === '/api/v1/workspace' &&
      url.searchParams.get('snapshot_id') === SNAPSHOT
    )
  })
  const scoped = new URL('http://127.0.0.1:4173/openxref/')
  scoped.searchParams.set('mode', 'full')
  scoped.searchParams.set('snapshot_id', SNAPSHOT)
  scoped.searchParams.set('mount', SPECIAL_MOUNT)
  await page.goto(scoped.toString())
  await workspaceRequest
  await expect(page.locator('.search-mount-pending')).toBeVisible()
  await expect(page.locator('#search')).toHaveValue('')
  const pendingUrl = new URL(page.url())
  expect(pendingUrl.searchParams.get('mode')).toBe('full')
  expect(pendingUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(pendingUrl.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(pendingUrl.searchParams.has('q')).toBe(false)
  await page.waitForTimeout(100)
  expect(searchRequests(requests)).toHaveLength(0)

  gate.release()
  await expect(page.locator('.search-mount-pending')).toHaveCount(0)
  await expect(page.locator('#search-mount-wrap')).toBeVisible()
  await expect(page.locator('#search-mount')).toHaveValue(SPECIAL_MOUNT)
  const verifiedUrl = new URL(page.url())
  expect(verifiedUrl.searchParams.get('mode')).toBe('full')
  expect(verifiedUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(verifiedUrl.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(verifiedUrl.searchParams.has('q')).toBe(false)
  expect(searchRequests(requests)).toHaveLength(0)

  // First valid user query after the empty scoped URL verifies runs scoped.
  await page.locator('#search').fill('needle')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.search-scope')).toContainText(SPECIAL_MOUNT)
  await expect(page.locator('.hit .tx')).toHaveText([`hit ${SPECIAL_MOUNT}`])
  expect(searchRequests(requests)).toHaveLength(1)
  const req = searchRequests(requests)[0]
  expect(req.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(req.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(req.searchParams.get('q')).toBe('needle')
  const finalUrl = new URL(page.url())
  expect(finalUrl.searchParams.get('q')).toBe('needle')
  expect(finalUrl.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(finalUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
})

test('empty-query unavailable scoped Full URLs show interactive unresolved prompt and explicit clear unlocks first unscoped search', async ({
  page,
}) => {
  const requests = apiRequests(page)
  await installMountMocks(page, {
    search: (url) => {
      const mount = url.searchParams.get('mount')
      return {
        json: searchBody(SNAPSHOT, [
          hit(
            mount ? `${mount}/src/hit.c` : 'a/src/unscoped.c',
            0,
            0,
            mount ? `hit ${mount}` : 'unscoped hit',
          ),
        ]),
      }
    },
  })
  const cases: Array<{
    name: string
    build: (url: URL) => void
    contains: string
  }> = [
    {
      name: 'unknown mount',
      build: (url) => {
        url.searchParams.set('mode', 'full')
        url.searchParams.set('snapshot_id', SNAPSHOT)
        url.searchParams.set('mount', 'not-captured')
      },
      contains: 'not-captured',
    },
    {
      name: 'empty mount',
      build: (url) => {
        url.searchParams.set('mode', 'full')
        url.searchParams.set('snapshot_id', SNAPSHOT)
        url.searchParams.set('mount', '')
      },
      contains: 'empty',
    },
    {
      name: 'missing pin',
      build: (url) => {
        url.searchParams.set('mode', 'full')
        url.searchParams.set('mount', SPECIAL_MOUNT)
      },
      contains: 'snapshot_id',
    },
    {
      name: 'wrong pin',
      build: (url) => {
        url.searchParams.set('mode', 'full')
        url.searchParams.set('snapshot_id', 'old-pin-empty-query')
        url.searchParams.set('mount', SPECIAL_MOUNT)
      },
      contains: 'old-pin-empty-query',
    },
  ]
  for (const c of cases) {
    const before = searchRequests(requests).length
    const url = new URL('http://127.0.0.1:4173/openxref/')
    c.build(url)
    await page.goto(url.toString())
    const prompt = page.locator('.search-mount-unavailable')
    await expect(prompt).toBeVisible()
    await expect(prompt).toContainText(c.contains)
    const promptUrl = page.url()
    if (c.name === 'empty mount') {
      expect(new URL(promptUrl).searchParams.get('mount')).toBe('')
    } else {
      expect(new URL(promptUrl).searchParams.get('mount')).not.toBeNull()
    }
    await page.waitForTimeout(100)
    expect(searchRequests(requests)).toHaveLength(before)
    // Even typing a query while unresolved stays blocked at the prompt.
    await page.locator('#search').fill('needle')
    await page.locator('#search').press('Enter')
    await page.waitForTimeout(150)
    expect(searchRequests(requests)).toHaveLength(before)
    expect(page.url()).toBe(promptUrl)
    await expect(prompt).toBeVisible()

    // Explicit clear leaves an ordinary `/` welcome; the first user search is
    // a normal unscoped All mounts request.
    await prompt.locator('.search-mount-unavailable-clear').click()
    await expect
      .poll(() => new URL(page.url()).searchParams.size)
      .toBe(0)
    await expect(page.locator('#stats')).toContainText('2 files')
    await expect(page.locator('.search-mount-unavailable')).toHaveCount(0)
    await page.locator('#search').fill('needle')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.hit .tx')).toHaveText(['unscoped hit'])
    await expect(page.locator('.search-scope')).toHaveCount(0)
    expect(searchRequests(requests)).toHaveLength(before + 1)
    const req = searchRequests(requests)[before]
    expect(req.searchParams.has('mount')).toBe(false)
    expect(req.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(req.searchParams.get('q')).toBe('needle')
    const after = new URL(page.url())
    expect(after.searchParams.get('q')).toBe('needle')
    expect(after.searchParams.has('mount')).toBe(false)
    expect(after.searchParams.has('snapshot_id')).toBe(false)
  }
})

// ---------------------------------------------------------------------------
// #313 Web Full search explicit-mount scope_evidence=1 contract
// ---------------------------------------------------------------------------

test('explicit mount scope evidence validation rejects legacy/malformed pages without committing UI and records per-page scope_evidence=1', async ({
  page,
}) => {
  const requests = apiRequests(page)
  const scoped = (
    mount: string,
    hits: ReturnType<typeof hit>[],
    overrides: Record<string, unknown> = {},
  ) => ({
    ...searchBody(SNAPSHOT, hits, overrides),
    mount,
  })
  const rawLegacy = (body: Record<string, unknown>) => ({
    json: { ...body, __rawScopeResponse: true },
  })
  const cases: Array<{ query: string; mount: string }> = [
    { query: 'old-normal', mount: SPECIAL_MOUNT },
    { query: 'old-empty', mount: SPECIAL_MOUNT },
    { query: 'old-partial', mount: SPECIAL_MOUNT },
    { query: 'non-json', mount: SPECIAL_MOUNT },
    { query: 'null-mount', mount: SPECIAL_MOUNT },
    { query: 'wrong-mount', mount: SPECIAL_MOUNT },
    { query: 'noncanonical-mount', mount: SPECIAL_MOUNT },
    { query: 'wrong-pin', mount: SPECIAL_MOUNT },
    { query: 'extra-field', mount: SPECIAL_MOUNT },
    { query: 'missing-field', mount: SPECIAL_MOUNT },
    { query: 'bad-hit-missing', mount: SPECIAL_MOUNT },
    { query: 'bad-hit-extra', mount: SPECIAL_MOUNT },
    { query: 'bad-hit-negative', mount: SPECIAL_MOUNT },
    { query: 'bad-hit-count', mount: SPECIAL_MOUNT },
    { query: 'bad-next-offset', mount: SPECIAL_MOUNT },
    { query: 'bad-next-empty', mount: SPECIAL_MOUNT },
    { query: 'bad-complete-truncated', mount: SPECIAL_MOUNT },
    { query: 'bad-complete-next', mount: SPECIAL_MOUNT },
    { query: 'bad-scanned-zero', mount: SPECIAL_MOUNT },
    { query: 'bad-scanned-gt', mount: SPECIAL_MOUNT },
    { query: 'bad-hit-segment', mount: 'a' },
    { query: 'bad-hit-longest-owner', mount: 'a' },
  ]
  await installMountMocks(page, {
    search: (url) => {
      const mount = url.searchParams.get('mount')
      const query = url.searchParams.get('q') ?? ''
      if (!mount) {
        return { json: searchBody(SNAPSHOT, [hit('a/src/unscoped.c', 0, 0, 'unscoped')]) }
      }
      const normalHit = `${mount}/src/filtered.c`
      const hit0 = hit(normalHit, 0, 0, 'filtered')
      switch (query) {
        case 'old-normal':
          // A legacy service that actually filtered correctly still returns old 8 fields.
          return rawLegacy(searchBody(SNAPSHOT, [hit0]))
        case 'old-empty':
          return rawLegacy(searchBody(SNAPSHOT, []))
        case 'old-partial':
          return rawLegacy(
            searchBody(SNAPSHOT, [hit0], {
              next_offset: 1,
              complete: false,
              truncated: false,
            }),
          )
        case 'non-json':
          return {
            status: 200,
            contentType: 'text/html; charset=utf-8',
            rawBody: '<!doctype html><html><body>spa fallback is not scope evidence</body></html>',
          }
        case 'null-mount':
          return { json: { ...scoped(mount, [hit0]), mount: null } }
        case 'wrong-mount':
          return {
            json: {
              ...searchBody(SNAPSHOT, [hit('b/src/other.c', 0, 0, 'other')]),
              mount: 'b',
            },
          }
        case 'noncanonical-mount':
          return {
            json: {
              ...searchBody(SNAPSHOT, [hit0]),
              mount: `${mount}/`,
            },
          }
        case 'wrong-pin':
          return {
            json: {
              ...searchBody(SNAPSHOT, [hit0], { snapshot_id: 'other-snapshot' }),
              mount,
            },
          }
        case 'extra-field':
          return { json: { ...scoped(mount, [hit0]), extra: true } }
        case 'missing-field': {
          const body = scoped(mount, [hit0]) as Record<string, unknown>
          delete body.full_scan
          return { json: body }
        }
        case 'bad-hit-missing': {
          const h = { ...hit0 } as Record<string, unknown>
          delete h.kind
          return { json: scoped(mount, [h as unknown as ReturnType<typeof hit>]) }
        }
        case 'bad-hit-extra': {
          const h = { ...hit0, extra_hit: 1 }
          return { json: scoped(mount, [h as unknown as ReturnType<typeof hit>]) }
        }
        case 'bad-hit-negative': {
          const h = { ...hit0, start_line: -1 }
          return { json: scoped(mount, [h as unknown as ReturnType<typeof hit>]) }
        }
        case 'bad-hit-count': {
          const many = Array.from({ length: 101 }, (_, index) =>
            hit(`${mount}/src/many.c`, 0, index, 'many'),
          )
          return { json: scoped(mount, many, { candidate_files: 101, scanned_files: 101 }) }
        }
        case 'bad-next-offset':
          return {
            json: scoped(mount, [hit0], {
              next_offset: 2,
              complete: false,
              truncated: false,
            }),
          }
        case 'bad-next-empty':
          return {
            json: scoped(mount, [], {
              next_offset: 1,
              complete: false,
              truncated: false,
            }),
          }
        case 'bad-complete-truncated':
          return {
            json: scoped(mount, [hit0], {
              complete: true,
              truncated: true,
              next_offset: null,
            }),
          }
        case 'bad-complete-next':
          return {
            json: scoped(mount, [hit0], {
              complete: true,
              truncated: false,
              next_offset: 1,
            }),
          }
        case 'bad-scanned-zero':
          return {
            json: scoped(mount, [hit0], {
              candidate_files: 1,
              scanned_files: 0,
            }),
          }
        case 'bad-scanned-gt':
          return {
            json: scoped(mount, [hit0], {
              candidate_files: 1,
              scanned_files: 2,
            }),
          }
        case 'bad-hit-segment':
          return {
            json: scoped(mount, [hit('a2/src/neighbor.c', 0, 0, 'neighbor')]),
          }
        case 'bad-hit-longest-owner':
          return {
            json: scoped(mount, [hit('a/tools/src/nested.c', 0, 0, 'nested')]),
          }
        default:
          return { json: scoped(mount, [hit0]) }
      }
    },
  })
  for (const c of cases) {
    const before = searchRequests(requests).length
    const params = new URLSearchParams()
    params.set('q', c.query)
    params.set('mode', 'full')
    params.set('snapshot_id', SNAPSHOT)
    params.set('mount', c.mount)
    await page.goto(`./?${params.toString()}`)
    const box = page.locator('.search-scope-evidence-error')
    await expect(box).toBeVisible()
    await expect(box).toHaveAttribute('role', 'alert')
    await expect(box).toHaveAttribute('data-error-code', 'search_scope_evidence_unavailable')
    await expect(box).toHaveAttribute('data-http-status', '502')
    await expect(box).toHaveAttribute('data-scope-evidence', 'unavailable')
    await expect(box).toHaveAttribute('data-failure-kind', 'first-page')
    await expect(box).toContainText('scope evidence')
    await expect(box).toContainText('No unscoped fallback')
    await expect(box).toContainText(JSON.stringify(c.mount))
    await expect(box).toContainText(c.query)
    await expect(page.locator('.hit')).toHaveCount(0)
    await expect(page.locator('.meta')).toHaveCount(0)
    await expect(page.locator('.search-scope')).toHaveCount(0)
    await expect(page.locator('.search-scope-empty')).toHaveCount(0)
    await expect(page.locator('.search-scope-partial')).toHaveCount(0)
    await expect(page.locator('.search-more')).toHaveCount(0)
    await expect(page.locator('.loading')).toHaveCount(0)
    const url = new URL(page.url())
    expect(url.searchParams.get('q')).toBe(c.query)
    expect(url.searchParams.get('mount')).toBe(c.mount)
    expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    await expect(page.locator('#search')).toHaveValue(c.query)
    await expect(page.locator('#search-mount')).toHaveValue(c.mount)
    await page.waitForTimeout(80)
    const added = searchRequests(requests).slice(before)
    expect(added).toHaveLength(1)
    const req = added[0]
    expect([...req.searchParams.keys()].sort()).toEqual([
      'limit',
      'mount',
      'offset',
      'q',
      'scope_evidence',
      'snapshot_id',
    ])
    expect(req.searchParams.get('scope_evidence')).toBe('1')
    expect(req.searchParams.get('mount')).toBe(c.mount)
    expect(req.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(req.searchParams.get('q')).toBe(c.query)
    expect(req.searchParams.get('offset')).toBe('0')
    expect(req.searchParams.get('limit')).toBe('100')
  }
})

test('first-page scope evidence failure preserves pin/mount/q and supports explicit retry or clear only', async ({
  page,
}) => {
  const requests = apiRequests(page)
  const retryCounts = new Map<string, number>()
  const scoped = (
    mount: string,
    hits: ReturnType<typeof hit>[],
    overrides: Record<string, unknown> = {},
  ) => ({ ...searchBody(SNAPSHOT, hits, overrides), mount })
  const legacyEmpty = () => ({
    json: { ...searchBody(SNAPSHOT, []), __rawScopeResponse: true },
  })
  await installMountMocks(page, {
    search: (url) => {
      const mount = url.searchParams.get('mount')
      const query = url.searchParams.get('q') ?? ''
      if (!mount) {
        return {
          json: searchBody(SNAPSHOT, [hit('a/src/all.c', 0, 0, `unscoped ${query}`)]),
        }
      }
      const attempt = (retryCounts.get(query) ?? 0) + 1
      retryCounts.set(query, attempt)
      if (query === 'retry' && attempt === 1) {
        return {
          json: {
            ...searchBody(SNAPSHOT, [hit(`${mount}/src/filtered.c`, 0, 0, 'unverified')]),
            __rawScopeResponse: true,
          },
        }
      }
      if (query === 'enter-retry' && attempt === 1) return legacyEmpty()
      if (query === 'clear') return legacyEmpty()
      return {
        json: scoped(mount, [hit(`${mount}/src/ok.c`, 0, 0, `${query} ok`)], {
          candidate_files: 2,
          scanned_files: 2,
        }),
      }
    },
  })
  const params = new URLSearchParams()
  params.set('q', 'retry')
  params.set('mode', 'full')
  params.set('snapshot_id', SNAPSHOT)
  params.set('mount', SPECIAL_MOUNT)
  await page.goto(`./?${params.toString()}`)
  const box = page.locator('.search-scope-evidence-error')
  await expect(box).toBeVisible()
  const errorUrl = page.url()
  const beforeRetry = searchRequests(requests)
  expect(beforeRetry).toHaveLength(1)
  expect(beforeRetry[0].searchParams.get('scope_evidence')).toBe('1')
  await page.waitForTimeout(100)
  expect(searchRequests(requests)).toHaveLength(1)
  await box.locator('.search-scope-evidence-retry').click()
  await expect(page.locator('.hit .tx')).toHaveText(['retry ok'])
  await expect(page.locator('.search-scope-evidence-error')).toHaveCount(0)
  await expect(page.locator('.search-scope')).toContainText(`Full-text scope: ${SPECIAL_MOUNT}`)
  await expect(page.locator('.search-scope')).toHaveAttribute('data-snapshot', SNAPSHOT)
  expect(page.url()).toBe(errorUrl)
  const afterRetry = searchRequests(requests)
  expect(afterRetry).toHaveLength(2)
  for (const req of afterRetry) {
    expect([...req.searchParams.keys()].sort()).toEqual([
      'limit',
      'mount',
      'offset',
      'q',
      'scope_evidence',
      'snapshot_id',
    ])
    expect(req.searchParams.get('scope_evidence')).toBe('1')
    expect(req.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
    expect(req.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(req.searchParams.get('q')).toBe('retry')
    expect(req.searchParams.get('offset')).toBe('0')
  }

  // Enter is an explicit scoped retry, never an unscoped fallback.
  params.set('q', 'enter-retry')
  await page.goto(`./?${params.toString()}`)
  await expect(box).toBeVisible()
  const beforeEnter = searchRequests(requests).length
  await page.locator('#search').focus()
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit .tx')).toHaveText(['enter-retry ok'])
  await expect(box).toHaveCount(0)
  expect(searchRequests(requests)).toHaveLength(beforeEnter + 1)
  const enterReq = searchRequests(requests).at(-1)!
  expect(enterReq.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(enterReq.searchParams.get('scope_evidence')).toBe('1')
  expect(enterReq.searchParams.get('q')).toBe('enter-retry')
  expect(new URL(page.url()).searchParams.get('mount')).toBe(SPECIAL_MOUNT)

  // Only explicit clear sends one unscoped request and removes scope from URL.
  params.set('q', 'clear')
  await page.goto(`./?${params.toString()}`)
  await expect(box).toBeVisible()
  const beforeClear = searchRequests(requests).length
  expect(beforeClear).toBe(searchRequests(requests).length)
  const clearUrlBefore = page.url()
  await page.waitForTimeout(100)
  expect(searchRequests(requests)).toHaveLength(beforeClear)
  await box.locator('.search-scope-evidence-clear').click()
  await expect(page.locator('.hit .tx')).toHaveText(['unscoped clear'])
  await expect(page.locator('.search-scope')).toHaveCount(0)
  await expect(box).toHaveCount(0)
  expect(searchRequests(requests)).toHaveLength(beforeClear + 1)
  const cleared = searchRequests(requests).at(-1)!
  expect(cleared.searchParams.has('mount')).toBe(false)
  expect(cleared.searchParams.has('scope_evidence')).toBe(false)
  expect(cleared.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(cleared.searchParams.get('q')).toBe('clear')
  const clearedUrl = new URL(page.url())
  expect(clearedUrl.searchParams.get('q')).toBe('clear')
  expect(clearedUrl.searchParams.has('mount')).toBe(false)
  expect(clearedUrl.searchParams.has('snapshot_id')).toBe(false)
  expect(page.url()).not.toBe(clearUrlBefore)
  await expect(page.locator('#search-mount')).toHaveValue('')
})

test('Load more scope evidence failure preserves verified rows/count/offset/partial state and allows explicit retry or clear', async ({
  page,
}) => {
  const requests = apiRequests(page)
  const scoped = (
    mount: string,
    hits: ReturnType<typeof hit>[],
    overrides: Record<string, unknown> = {},
  ) => ({ ...searchBody(SNAPSHOT, hits, overrides), mount })
  const attempts = new Map<string, number>()
  await installMountMocks(page, {
    search: (url) => {
      const mount = url.searchParams.get('mount')
      const query = url.searchParams.get('q') ?? ''
      const offset = Number(url.searchParams.get('offset') ?? '0')
      if (!mount) {
        return {
          json: searchBody(SNAPSHOT, [hit('a/src/all.c', 0, 0, `unscoped ${query}`)]),
        }
      }
      if (offset === 0) {
        return {
          json: scoped(
            mount,
            [
              hit(`${mount}/src/one.c`, 0, 0, `${query} one`),
              hit(`${mount}/src/two.c`, 1, 0, `${query} two`),
            ],
            {
              next_offset: 2,
              complete: false,
              truncated: false,
              candidate_files: 4,
              scanned_files: 4,
            },
          ),
        }
      }
      const attempt = (attempts.get(query) ?? 0) + 1
      attempts.set(query, attempt)
      if (attempt === 1) {
        // This failed page claims complete/empty in the legacy 8-field shape;
        // it must not clear/complete the verified first page.
        return {
          json: { ...searchBody(SNAPSHOT, []), __rawScopeResponse: true },
        }
      }
      return {
        json: scoped(mount, [hit(`${mount}/src/three.c`, 2, 0, `${query} three`)], {
          candidate_files: 4,
          scanned_files: 4,
        }),
      }
    },
  })
  await openApp(page)
  await page.locator('#search').fill('paged')
  await page.locator('#search').press('Enter')
  await page.locator('#search-mount').selectOption(SPECIAL_MOUNT)
  await expect(page.locator('.hit .tx')).toHaveText(['paged one', 'paged two'])
  await expect(page.locator('.search-scope')).toContainText(SPECIAL_MOUNT)
  await expect(page.locator('.search-scope-partial')).toBeVisible()
  await expect(page.locator('.search-scope-partial')).not.toHaveClass(/search-scope-truncated/)
  await expect(page.locator('.search-scope-partial')).toContainText('Load more')
  await expect(page.locator('.search-more')).toBeVisible()
  const metaBefore = await page.locator('.meta').innerText()
  const partialBefore = await page.locator('.search-scope-partial').innerText()
  const scopeUrl = page.url()
  expect(searchRequests(requests)).toHaveLength(2) // one unscoped + one scoped first page
  for (const req of searchRequests(requests)) {
    if (req.searchParams.has('mount')) {
      expect(req.searchParams.get('scope_evidence')).toBe('1')
    } else {
      expect(req.searchParams.has('scope_evidence')).toBe(false)
    }
  }

  // First continuation attempt fails; verified first page must remain intact.
  await page.locator('.search-more').click()
  const failure = page.locator('.search-scope-evidence-continuation')
  await expect(failure).toBeVisible()
  await expect(failure).toHaveAttribute('role', 'alert')
  await expect(failure).toHaveAttribute('data-failure-kind', 'continuation')
  await expect(failure).toHaveAttribute('data-error-code', 'search_scope_evidence_unavailable')
  await expect(failure).toHaveAttribute('data-requested-mount', SPECIAL_MOUNT)
  await expect(failure).toHaveAttribute('data-requested-pin', SNAPSHOT)
  await expect(failure).toHaveAttribute('data-requested-query', 'paged')
  await expect(failure).toContainText('scope evidence')
  await expect(failure).toContainText('preserved')
  await expect(failure).toContainText('No unscoped fallback')
  await expect(page.locator('.hit .tx')).toHaveText(['paged one', 'paged two'])
  expect(await page.locator('.meta').innerText()).toBe(metaBefore)
  await expect(page.locator('.search-scope-partial')).toBeVisible()
  expect(await page.locator('.search-scope-partial').innerText()).toBe(partialBefore)
  await expect(page.locator('.search-scope-empty')).toHaveCount(0)
  await expect(page.locator('#results')).not.toContainText('No matches')
  await expect(page.locator('.search-more')).toBeVisible()
  await expect(page.locator('.search-more')).toHaveText('Load more')
  expect(page.url()).toBe(scopeUrl)
  const afterFailure = searchRequests(requests)
  expect(afterFailure).toHaveLength(3)
  const failedReq = afterFailure.at(-1)!
  expect(failedReq.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(failedReq.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(failedReq.searchParams.get('q')).toBe('paged')
  expect(failedReq.searchParams.get('offset')).toBe('2')
  expect(failedReq.searchParams.get('limit')).toBe('100')
  expect(failedReq.searchParams.get('scope_evidence')).toBe('1')
  expect(afterFailure.filter((req) => !req.searchParams.has('mount'))).toHaveLength(1)

  // Explicit retry retries the same failed offset with scope evidence and appends.
  await failure.locator('.search-scope-evidence-retry').click()
  await expect(page.locator('.hit .tx')).toHaveText([
    'paged one',
    'paged two',
    'paged three',
  ])
  await expect(page.locator('.search-scope-evidence-continuation')).toHaveCount(0)
  await expect(page.locator('.search-scope-partial')).toHaveCount(0)
  await expect(page.locator('.search-more')).toHaveCount(0)
  await expect(page.locator('.meta')).toContainText('3 shown')
  expect(page.url()).toBe(scopeUrl)
  const afterRetry = searchRequests(requests)
  expect(afterRetry).toHaveLength(4)
  const retryReq = afterRetry.at(-1)!
  expect([...retryReq.searchParams.keys()].sort()).toEqual([
    'limit',
    'mount',
    'offset',
    'q',
    'scope_evidence',
    'snapshot_id',
  ])
  expect(retryReq.searchParams.get('offset')).toBe('2')
  expect(retryReq.searchParams.get('scope_evidence')).toBe('1')
  expect(retryReq.searchParams.get('mount')).toBe(SPECIAL_MOUNT)
  expect(retryReq.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

  // Continuation failure followed by explicit clear sends one unscoped request.
  await page.locator('#search').fill('paged-clear')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit .tx')).toHaveText([
    'paged-clear one',
    'paged-clear two',
  ])
  await expect(page.locator('.search-scope-partial')).toBeVisible()
  await page.locator('.search-more').click()
  const clearFailure = page.locator('.search-scope-evidence-continuation')
  await expect(clearFailure).toBeVisible()
  await expect(page.locator('.hit .tx')).toHaveText([
    'paged-clear one',
    'paged-clear two',
  ])
  const beforeClear = searchRequests(requests).length
  await clearFailure.locator('.search-scope-evidence-clear').click()
  await expect(page.locator('.hit .tx')).toHaveText(['unscoped paged-clear'])
  await expect(page.locator('.search-scope-evidence-continuation')).toHaveCount(0)
  await expect(page.locator('.search-scope')).toHaveCount(0)
  await expect(page.locator('.search-scope-partial')).toHaveCount(0)
  expect(searchRequests(requests)).toHaveLength(beforeClear + 1)
  const unscoped = searchRequests(requests).at(-1)!
  expect(unscoped.searchParams.has('mount')).toBe(false)
  expect(unscoped.searchParams.has('scope_evidence')).toBe(false)
  expect(unscoped.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(unscoped.searchParams.get('q')).toBe('paged-clear')
  const clearedUrl = new URL(page.url())
  expect(clearedUrl.searchParams.get('q')).toBe('paged-clear')
  expect(clearedUrl.searchParams.has('mount')).toBe(false)
  expect(clearedUrl.searchParams.has('snapshot_id')).toBe(false)
})

test('All mounts keeps the legacy unscoped request/8-field flow across Load more without mount or scope_evidence', async ({
  page,
}) => {
  const requests = apiRequests(page)
  await installMountMocks(page, {
    search: (url) => {
      const offset = Number(url.searchParams.get('offset') ?? '0')
      if (url.searchParams.has('mount') || url.searchParams.has('scope_evidence')) {
        return { json: searchBody(SNAPSHOT, [hit('a/src/unexpected.c', 0, 0, 'unexpected')]) }
      }
      if (offset === 0) {
        return {
          json: searchBody(SNAPSHOT, [hit('a/src/all.c', 0, 0, 'all first')], {
            next_offset: 1,
            complete: false,
            truncated: false,
          }),
        }
      }
      return {
        json: searchBody(SNAPSHOT, [hit('b/src/all-second.c', 0, 0, 'all second')], {
          complete: true,
          candidate_files: 2,
          scanned_files: 2,
        }),
      }
    },
  })
  await openApp(page)
  await expect(page.locator('#search-mount')).toBeVisible()
  await page.locator('#search').fill('needle')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit .tx')).toHaveText(['all first'])
  await expect(page.locator('.search-more')).toBeVisible()
  await expect(page.locator('.search-scope')).toHaveCount(0)
  await expect(page.locator('.search-scope-partial')).toHaveCount(0)
  await page.locator('.search-more').click()
  await expect(page.locator('.hit .tx')).toHaveText(['all first', 'all second'])
  await expect(page.locator('.search-more')).toHaveCount(0)
  const search = searchRequests(requests)
  expect(search).toHaveLength(2)
  for (const [index, req] of search.entries()) {
    expect([...req.searchParams.keys()].sort()).toEqual([
      'limit',
      'offset',
      'q',
      'snapshot_id',
    ])
    expect(req.searchParams.has('mount')).toBe(false)
    expect(req.searchParams.has('scope_evidence')).toBe(false)
    expect(req.searchParams.get('offset')).toBe(String(index))
    expect(req.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(req.searchParams.get('q')).toBe('needle')
  }
  const url = new URL(page.url())
  expect(url.searchParams.get('q')).toBe('needle')
  expect(url.searchParams.has('mount')).toBe(false)
  await expect(page.locator('.search-scope')).toHaveCount(0)
})

test('valid scoped evidence renders empty/truncated tail states from returned evidence', async ({
  page,
}) => {
  const requests = apiRequests(page)
  await installMountMocks(page, {
    search: (url) => {
      const mount = url.searchParams.get('mount')
      const query = url.searchParams.get('q') ?? ''
      if (!mount) {
        return { json: searchBody(SNAPSHOT, [hit('a/src/all.c', 0, 0, 'all')]) }
      }
      if (query === 'tail-truncated') {
        return {
          json: {
            ...searchBody(SNAPSHOT, [], {
              next_offset: null,
              complete: false,
              truncated: true,
              candidate_files: 3,
              scanned_files: 2,
            }),
            mount,
          },
        }
      }
      if (query === 'partial-incomplete') {
        return {
          json: {
            ...searchBody(SNAPSHOT, [], {
              next_offset: null,
              complete: false,
              truncated: false,
              candidate_files: 3,
              scanned_files: 2,
            }),
            mount,
          },
        }
      }
      return {
        json: {
          ...searchBody(SNAPSHOT, [], {
            next_offset: null,
            complete: true,
            truncated: false,
            candidate_files: 2,
            scanned_files: 2,
          }),
          mount,
        },
      }
    },
  })
  await openApp(page)
  await page.locator('#search').fill('empty-complete')
  await page.locator('#search').press('Enter')
  await page.locator('#search-mount').selectOption('b')
  await expect(page.locator('.search-scope')).toContainText('Full-text scope: b')
  await expect(page.locator('.search-scope')).toHaveAttribute('data-mount', 'b')
  await expect(page.locator('.search-scope')).toHaveAttribute('data-snapshot', SNAPSHOT)
  const completeEmptyText =
    'No matches in mount b. This is not a complete workspace no-match; only mount b was searched and no fallback to All mounts was performed.'
  const partialEmptyText =
    'No matches shown in this partial scoped result for mount b; match existence is unknown and this is not a complete search. No verified continuation offset is available (no Load more is offered for this page). Only mount b was searched and no fallback to All mounts was performed.'
  await expect(page.locator('.search-scope-empty')).toHaveText(completeEmptyText)
  await expect(page.locator('.search-scope-empty')).not.toContainText('partial scoped result')
  await expect(page.locator('.search-scope-partial')).toHaveCount(0)
  await expect(page.locator('.meta')).toContainText('0 shown')
  await expect(page.locator('.search-more')).toHaveCount(0)

  await page.locator('#search').fill('tail-truncated')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.search-scope-empty')).toHaveText(partialEmptyText)
  await expect(page.locator('.search-scope-empty')).not.toContainText('No matches in mount b')
  await expect(page.locator('.search-scope-partial.search-scope-truncated')).toHaveText(
    'Scoped result is truncated (partial): showing 0 hits in mount b; this is not a complete hit total. No Load more is available for this partial search.',
  )
  await expect(page.locator('.search-scope-partial')).toContainText('No Load more')
  await expect(page.locator('.meta')).toContainText('0 shown')
  await expect(page.locator('.meta')).toContainText('(truncated)')
  await expect(page.locator('.search-more')).toHaveCount(0)

  await page.locator('#search').fill('partial-incomplete')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.search-scope-empty')).toHaveText(partialEmptyText)
  await expect(page.locator('.search-scope-empty')).not.toContainText('No matches in mount b')
  await expect(page.locator('.search-scope-partial')).not.toHaveClass(
    /search-scope-truncated/,
  )
  await expect(page.locator('.search-scope-partial')).toHaveText(
    'Scoped result is partial: showing 0 hits in mount b; this is not a complete hit total and match existence is unknown. No Load more is available for this partial search.',
  )
  await expect(page.locator('.search-scope-partial')).toContainText('No Load more')
  await expect(page.locator('.meta')).toContainText('0 shown')
  await expect(page.locator('.search-more')).toHaveCount(0)

  const scopedReqs = searchRequests(requests).filter((req) => req.searchParams.has('mount'))
  expect(scopedReqs).toHaveLength(3)
  for (const req of scopedReqs) {
    expect(req.searchParams.get('scope_evidence')).toBe('1')
    expect(req.searchParams.get('mount')).toBe('b')
    expect(req.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  }
})

test('late invalid scope-evidence responses are gated by mount/mode/URL epoch and never pollute the new view', async ({
  page,
}) => {
  const requests = apiRequests(page)
  let releaseLate!: () => void
  const lateGate = new Promise<void>((resolve) => {
    releaseLate = resolve
  })
  let markLateStarted!: () => void
  const lateStarted = new Promise<void>((resolve) => {
    markLateStarted = resolve
  })
  let lateResponse = false
  await installMountMocks(page, {
    searchGate: (url) => {
      if (
        url.searchParams.get('q') === 'late' &&
        url.searchParams.get('mount') === 'a' &&
        url.searchParams.get('offset') === '0'
      ) {
        markLateStarted()
        return lateGate
      }
      return Promise.resolve()
    },
    search: (url) => {
      const mount = url.searchParams.get('mount')
      const query = url.searchParams.get('q') ?? ''
      if (!mount) {
        return { json: searchBody(SNAPSHOT, [hit('a/src/all.c', 0, 0, 'all')]) }
      }
      if (query === 'late' && lateResponse) {
        return {
          json: {
            ...searchBody(SNAPSHOT, [hit(`${mount}/src/late.c`, 0, 0, 'late invalid')]),
            __rawScopeResponse: true,
          },
        }
      }
      return {
        json: {
          ...searchBody(SNAPSHOT, [hit(`${mount}/src/ok.c`, 0, 0, `${mount} ${query}`)]),
          mount,
        },
      }
    },
  })
  await openApp(page)
  await page.locator('#search').fill('late')
  await page.locator('#search').press('Enter')
  await page.locator('#search-mount').selectOption('a')
  await lateStarted
  // Switch to mount b while mount a's response is still pending.
  await page.locator('#search-mount').selectOption('b')
  await expect(page.locator('.hit .tx')).toHaveText(['b late'])
  await expect(page.locator('.search-scope')).toContainText('Full-text scope: b')
  const bUrl = page.url()
  // Release late mount-a response as invalid old 8 fields: it must be dropped.
  lateResponse = true
  releaseLate()
  await page.waitForTimeout(200)
  await expect(page.locator('.hit .tx')).toHaveText(['b late'])
  await expect(page.locator('.search-scope')).toContainText('Full-text scope: b')
  await expect(page.locator('.search-scope-evidence-error')).toHaveCount(0)
  await expect(page.locator('.search-mount-error')).toHaveCount(0)
  expect(page.url()).toBe(bUrl)
  expect(new URL(page.url()).searchParams.get('mount')).toBe('b')
  expect(searchRequests(requests).filter((req) => !req.searchParams.has('mount'))).toHaveLength(1)
  const scopedReqs = searchRequests(requests).filter((req) => req.searchParams.has('mount'))
  expect(scopedReqs).toHaveLength(2)
  expect(scopedReqs.every((req) => req.searchParams.get('scope_evidence') === '1')).toBe(true)
  expect(scopedReqs.map((req) => req.searchParams.get('mount'))).toEqual(['a', 'b'])
})
