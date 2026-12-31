import { expect, test, type Locator, type Page, type Route } from '@playwright/test'
import { spawn, spawnSync, type ChildProcess } from 'node:child_process'
import fs from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'

function repoRoot(): string {
  let dir = process.cwd()
  while (!fs.existsSync(path.join(dir, 'Cargo.toml'))) {
    const parent = path.dirname(dir)
    if (parent === dir) throw new Error('could not locate repository root')
    dir = parent
  }
  return dir
}
function binaryPath(): string {
  const root = repoRoot()
  const candidates = [
    process.env.XREF_BIN,
    path.join(root, 'target', 'release', process.platform === 'win32' ? 'xref.exe' : 'xref'),
    path.join(root, 'target', 'debug', process.platform === 'win32' ? 'xref.exe' : 'xref'),
  ].filter((value): value is string => Boolean(value))
  for (const candidate of candidates) if (fs.existsSync(candidate)) return candidate
  throw new Error(`xref binary not found; set XREF_BIN (tried ${candidates.join(', ')})`)
}
function runChecked(command: string, args: string[], cwd?: string) {
  const result = spawnSync(command, args, { cwd, encoding: 'utf8', timeout: 120_000 })
  if (result.status !== 0) {
    throw new Error(`${command} ${args.join(' ')} failed (${result.status}):\n${result.stdout}\n${result.stderr}`)
  }
  return result.stdout.trim()
}
function git(repo: string, args: string[]): string {
  return runChecked('git', ['-C', repo, ...args])
}
function write(repo: string, rel: string, content: string) {
  const full = path.join(repo, rel)
  fs.mkdirSync(path.dirname(full), { recursive: true })
  fs.writeFileSync(full, content)
}
function commitAll(repo: string, message: string) {
  git(repo, ['add', '-A'])
  git(repo, ['commit', '-q', '-m', message])
}
async function freePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const server = net.createServer()
    server.once('error', reject)
    server.listen(0, '127.0.0.1', () => {
      const address = server.address()
      const port = typeof address === 'object' && address ? address.port : 0
      server.close(() => resolve(port))
    })
  })
}
interface Server { child: ChildProcess; url: string; logs: () => string }
async function startServer(binary: string, index: string, repo: string, snapshot: string, staticDir: string): Promise<Server> {
  const port = await freePort()
  const args = ['serve', '-i', index, '--root', repo, '--snapshot', snapshot, '--static-dir', staticDir, '-p', String(port), '--bind', '127.0.0.1']
  let output = ''
  const child = spawn(binary, args, { stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true })
  child.stdout?.on('data', (chunk) => { output += String(chunk) })
  child.stderr?.on('data', (chunk) => { output += String(chunk) })
  const url = `http://127.0.0.1:${port}`
  const deadline = Date.now() + 20_000
  for (;;) {
    if (child.exitCode != null) throw new Error(`xref serve exited before healthy (${child.exitCode}):\n${output}`)
    try {
      const r = await fetch(`${url}/api/v1/health`)
      if (r.ok && ((await r.json()) as { ready?: boolean }).ready === true) return { child, url, logs: () => output }
    } catch {}
    if (Date.now() > deadline) { child.kill(); throw new Error(`xref serve did not become healthy:\n${output}`) }
    await new Promise((resolve) => setTimeout(resolve, 100))
  }
}
async function stopServer(server: Server | undefined) {
  const child = server?.child
  if (!child || child.exitCode != null) return
  child.kill()
  await new Promise<void>((resolve) => {
    const timer = setTimeout(() => { child.kill('SIGKILL'); resolve() }, 3000)
    child.once('exit', () => { clearTimeout(timer); resolve() })
  })
}
function pbVarint(value: number | bigint): Buffer {
  let v = typeof value === 'bigint' ? value : BigInt(value)
  const out: number[] = []
  do { let b = Number(v & 0x7fn); v >>= 7n; if (v > 0n) b |= 0x80; out.push(b) } while (v > 0n)
  return Buffer.from(out)
}
function pbTag(field: number, wire: number): Buffer { return pbVarint((field << 3) | wire) }
function pbBytes(field: number, value: Buffer): Buffer { return Buffer.concat([pbTag(field, 2), pbVarint(value.length), value]) }
function pbString(field: number, value: string): Buffer { return pbBytes(field, Buffer.from(value, 'utf8')) }
function pbInt(field: number, value: number): Buffer { return Buffer.concat([pbTag(field, 0), pbVarint(value)]) }
function pbPackedInts(field: number, values: number[]): Buffer { return pbBytes(field, Buffer.concat(values.map((v) => pbVarint(v)))) }
function occurrence(line0: number, startColumn: number, endColumn: number, symbol: string, roleBits = 0): Buffer {
  return Buffer.concat([pbPackedInts(1, [line0, startColumn, endColumn]), pbString(2, symbol), pbInt(3, roleBits)])
}
function lineOccurrence(content: string, line0: number, needle: string, symbol: string, roleBits = 0): Buffer {
  const lines = content.split('\n')
  const column = lines[line0].indexOf(needle)
  expect(column, `missing ${needle} on line ${line0}`).toBeGreaterThanOrEqual(0)
  return occurrence(line0, column, column + needle.length, symbol, roleBits)
}
function scipDocument(relPath: string, occurrences: Buffer[]): Buffer {
  return Buffer.concat([pbString(1, relPath), ...occurrences.map((o) => pbBytes(2, o)), pbString(4, 'cpp'), pbInt(6, 1)])
}
function writeScip(repo: string, files: Record<string, string>, which: 'A' | 'B', out: string) {
  const target = 'cxx . . . target_fn().'
  const docs: Buffer[] = []
  const doc = (rel: string, occurrences: Buffer[]) => docs.push(scipDocument(rel, occurrences))
  doc('src/defs.c', [lineOccurrence(files['src/defs.c'], 1, 'target_fn', target, 1)])
  const targetLines = (rel: string) => {
    const out: Buffer[] = []
    files[rel].split('\n').forEach((line, i) => {
      if (line.includes('target_fn')) out.push(lineOccurrence(files[rel], i, 'target_fn', target, 0))
    })
    return out
  }
  if (which === 'A') {
    const many = targetLines('src/a_many.c')
    for (let i = 0; i < 512; i += 1) {
      many.push(lineOccurrence(files['src/a_many.c'], 0, 'target_fn', `cxx . . . many_noise${i}#`, 0))
    }
    doc('src/a_many.c', many)
    const partial = [lineOccurrence(files['src/partial.c'], 0, 'target_fn', target, 0)]
    for (let i = 0; i < 512; i += 1) {
      partial.push(lineOccurrence(files['src/partial.c'], 0, 'target_fn', `cxx . . . noise${i}#`, 0))
    }
    doc('src/partial.c', partial)
  } else {
    doc('src/l1_fallback.c', [occurrence(0, 4, 9, 'cxx . . . outer_ctx#', 1)])
  }
  const metadata = pbString(3, repo)
  fs.writeFileSync(out, Buffer.concat([pbBytes(1, metadata), ...docs.map((d) => pbBytes(2, d))]))
}
function genFiles(label: 'A' | 'B'): Record<string, string> {
  const base = label === 'A' ? 4 : 14
  const dir: Record<string, string> = {}
  dir['src/defs.h'] = 'int target_fn(int x);\n'
  dir['src/defs.c'] = `#include "defs.h"\nint target_fn(int x) { return x + ${base}; }\n`
  const many: string[] = []
  for (let i = 0; i < 205; i += 1) many.push(`int m_${i}(void) { return target_fn(${base + i}); }\n`)
  dir['src/a_many.c'] = many.join('')
  dir['src/partial.c'] = `int p0(void) { return target_fn(${base + 700}); }\n`
  dir['src/l1_fallback.c'] = `int fallback(void) { return target_fn(${base + 604}); }\n`
  return dir
}
function makeFixture(binary: string) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-keyboard-real-'))
  const repo = path.join(root, 'repo')
  const indexA = path.join(root, 'index-a')
  const indexB = path.join(root, 'index-b')
  fs.mkdirSync(repo, { recursive: true })
  git(repo, ['init', '-q'])
  git(repo, ['config', 'user.email', 'xref-keyboard-real@example.test'])
  git(repo, ['config', 'user.name', 'Xref Keyboard Real Test'])
  git(repo, ['config', 'core.autocrlf', 'false'])
  git(repo, ['config', 'commit.gpgsign', 'false'])
  const filesA = genFiles('A')
  for (const [rel, content] of Object.entries(filesA)) write(repo, rel, content)
  commitAll(repo, 'generation A')
  runChecked(binary, ['index', repo, '-o', indexA])
  const scipA = path.join(root, 'scip-A')
  const scipB = path.join(root, 'scip-B')
  writeScip(repo, filesA, 'A', scipA)
  writeScip(repo, filesA, 'B', scipB)
  runChecked(binary, ['import-scip', scipA, '-i', indexA, '--origin', 'ctx-a'])
  runChecked(binary, ['import-scip', scipB, '-i', indexA, '--origin', 'ctx-b'])
  const genA = fs.readFileSync(path.join(indexA, 'CURRENT'), 'utf8').trim()

  const filesB = genFiles('B')
  for (const [rel, content] of Object.entries(filesB)) write(repo, rel, content)
  commitAll(repo, 'generation B')
  runChecked(binary, ['index', repo, '-o', indexB])
  writeScip(repo, filesB, 'A', scipA)
  writeScip(repo, filesB, 'B', scipB)
  runChecked(binary, ['import-scip', scipA, '-i', indexB, '--origin', 'ctx-a'])
  runChecked(binary, ['import-scip', scipB, '-i', indexB, '--origin', 'ctx-b'])
  const genB = fs.readFileSync(path.join(indexB, 'CURRENT'), 'utf8').trim()
  expect(genA).not.toBe(genB)
  // Dirty live worktree after indexing must never be shown for the pinned view.
  write(repo, 'src/defs.c', `#include "defs.h"\nint target_fn(int x) { return 999; } // DIRTY LIVE ONLY\n`)
  write(repo, 'src/a_many.c', `int dirty_live(void) { return target_fn(999); }\n`)
  return { root, repo, indexA, indexB, genA, genB }
}

interface RefLocation {
  path: string
  kind: string
  status: string
  confidence: string | null
  confidence_scope?: string | null
  start_line: number
  start_character: number
  end_line: number
  end_character: number
  start_byte?: number
  end_byte?: number
  evidence_partial?: boolean
  partial_reason?: string | null
  origins_truncated?: boolean
  untargeted_origins_truncated?: boolean
}
interface RefsPage {
  snapshot_id: string
  requested_symbol_id?: number
  exact_path?: string
  origin?: string | null
  references: RefLocation[]
  next_offset: number | null
  next_cursor?: string | null
  terminal?: boolean
  complete: boolean
  evidence_budget_reached?: boolean
  evidence_complete?: boolean
  partial_reason?: string | null
}
interface FileWindowResponse {
  snapshot_id: string
  path: string
  start_line: number
  end_line: number
  total_lines: number
  lines: string[]
}
async function getJson<T>(url: string): Promise<T> {
  const response = await fetch(url)
  expect(response.status, url).toBe(200)
  return (await response.json()) as T
}
async function directSymbolId(server: Server, snapshot: string): Promise<number> {
  const body = await getJson<{ primary_symbol_id?: number }>(
    `${server.url}/api/v1/xref?path=src%2Fdefs.c&line=1&character=5&snapshot_id=${encodeURIComponent(snapshot)}`,
  )
  expect(typeof body.primary_symbol_id).toBe('number')
  return body.primary_symbol_id as number
}
async function fetchExactOracle(
  server: Server,
  snapshot: string,
  symbolId: number,
  exactPath: string,
  origin: string | null,
): Promise<{ pages: RefsPage[]; references: RefLocation[] }> {
  const pages: RefsPage[] = []
  let cursor: string | null = null
  for (let attempt = 0; attempt < 20; attempt += 1) {
    let url = `${server.url}/api/v1/refs?symbol_id=${symbolId}&limit=200&snapshot_id=${encodeURIComponent(snapshot)}&exact_path=${encodeURIComponent(exactPath)}`
    if (origin != null) url += `&origin=${encodeURIComponent(origin)}`
    if (cursor != null) url += `&cursor=${encodeURIComponent(cursor)}`
    const page = await getJson<RefsPage>(url)
    expect(page.exact_path).toBe(exactPath)
    pages.push(page)
    if (page.next_cursor != null) cursor = page.next_cursor
    else break
  }
  return { pages, references: pages.flatMap((p) => p.references) }
}
async function fetchLegacyOracle(
  server: Server,
  snapshot: string,
  symbolId: number,
  origin: string | null,
): Promise<RefsPage> {
  const originParam = origin == null ? '' : `&origin=${encodeURIComponent(origin)}`
  return getJson<RefsPage>(
    `${server.url}/api/v1/refs?symbol_id=${symbolId}&limit=200&offset=0&snapshot_id=${encodeURIComponent(snapshot)}${originParam}`,
  )
}
async function fetchFileWindow(
  server: Server,
  snapshot: string,
  relPath: string,
  start: number,
  end: number,
): Promise<FileWindowResponse> {
  const body = await getJson<FileWindowResponse>(
    `${server.url}/api/v1/file?path=${encodeURIComponent(relPath)}&start_line=${start}&end_line=${end}&snapshot_id=${encodeURIComponent(snapshot)}`,
  )
  expect(body.snapshot_id).toBe(snapshot)
  expect(body.path).toBe(relPath)
  expect(body.start_line).toBe(start)
  return body
}
function expectedRefPoints(refs: RefLocation[]) {
  return refs.map((ref) => ({
    loc: `${ref.path}:${ref.start_line + 1}:${ref.start_character + 1}`,
    path: ref.path,
    line: String(ref.start_line),
    character: String(ref.start_character),
  }))
}
async function renderedRefPoints(page: Page) {
  return page.locator('.xref-ref-row').evaluateAll((rows) =>
    rows.map((row) => {
      const preview = row.querySelector('.xref-ref-preview-open') as HTMLElement | null
      return {
        loc: row.querySelector('.xref-ref-loc')?.textContent ?? '',
        path: preview?.dataset.refPath ?? null,
        line: preview?.dataset.refLine ?? null,
        character: preview?.dataset.refCharacter ?? null,
      }
    }),
  )
}
interface Gate {
  promise: Promise<void>
  started: Promise<void>
  release: () => void
  markStarted: () => void
}
function makeGate(): Gate {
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
async function tabTo(
  page: Page,
  selector: string,
  opts: { index?: number; max?: number; shift?: boolean } = {},
) {
  const max = opts.max ?? 30
  for (let i = 0; i < max; i += 1) {
    const state = await page.evaluate(
      ({ selector, index }) => {
        const active = document.activeElement
        if (
          active === null ||
          active === document.body ||
          active === document.documentElement
        ) {
          return { atTarget: false, atBody: true }
        }
        if (!(active instanceof Element)) {
          return { atTarget: false, atBody: false }
        }
        const nodes = Array.from(document.querySelectorAll(selector))
        const position = nodes.indexOf(active)
        return {
          atTarget: position >= 0 && (index == null || position === index),
          atBody: false,
        }
      },
      { selector, index: opts.index ?? null },
    )
    if (state.atTarget) return i
    if (state.atBody) {
      throw new Error(`focus dropped to <body> while navigating to ${selector}`)
    }
    await page.keyboard.press(opts.shift ? 'Shift+Tab' : 'Tab')
  }
  throw new Error(`could not reach ${selector} within ${max} keyboard presses`)
}
async function expectFocusVisible(page: Page, locator: Locator) {
  await expect(locator).toBeFocused()
  const activeTag = await page.evaluate(
    () => (document.activeElement as HTMLElement | null)?.tagName ?? null,
  )
  expect(activeTag).not.toBeNull()
  expect(activeTag).not.toBe('BODY')
  expect(activeTag).not.toBe('HTML')
  const style = await locator.evaluate((element) => {
    const computed = getComputedStyle(element)
    return {
      focusVisible: element.matches(':focus-visible'),
      outlineStyle: computed.outlineStyle,
      outlineWidth: computed.outlineWidth,
      boxShadow: computed.boxShadow,
    }
  })
  expect(style.focusVisible, JSON.stringify(style)).toBe(true)
  const outlineVisible =
    style.outlineStyle !== 'none' && parseFloat(style.outlineWidth) > 0
  const shadowVisible =
    style.boxShadow !== 'none' && style.boxShadow.trim() !== ''
  expect(
    outlineVisible || shadowVisible,
    `missing visible focus indicator: ${JSON.stringify(style)}`,
  ).toBe(true)
}

let binary = ''
let repo = ''
let genA = ''
let genB = ''
let symbolB = 0
let serverA: Server | undefined
let serverB: Server | undefined
const staticDir = path.join(repoRoot(), 'web', 'dist')

test.describe.configure({ mode: 'serial' })
test.beforeAll(async () => {
  binary = binaryPath()
  if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
    throw new Error(`missing built shipped Web UI at ${staticDir}; run npm run build in web/ first`)
  }
  const fixture = makeFixture(binary)
  repo = fixture.repo
  genA = fixture.genA
  genB = fixture.genB
  serverA = await startServer(binary, fixture.indexA, repo, genA, staticDir)
  serverB = await startServer(binary, fixture.indexB, repo, genB, staticDir)
  symbolB = await directSymbolId(serverB, genB)
})
test.afterAll(async () => {
  await stopServer(serverA)
  await stopServer(serverB)
})

test('shipped Web fixed-snapshot reading chain is pure keyboard with accessible names, focus, statuses and stale/failure controls', async ({ page }) => {
  const apiRequests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.includes('/api/v1/')) apiRequests.push(url)
  })
  const refsRequests = () =>
    apiRequests.filter((url) => url.pathname.endsWith('/api/v1/refs'))
  const fileRequests = () =>
    apiRequests.filter((url) => url.pathname.endsWith('/api/v1/file'))
  const requestsEndingWith = (suffix: string) =>
    apiRequests.filter((url) => url.pathname.endsWith(suffix))

  // The real Git/SCIP fixture has two distinct pinned generations A/B and a
  // dirty live worktree after indexing. Verify the pinned oracle difference
  // before using generation B through the shipped Web UI.
  const fileA = await fetchFileWindow(serverA!, genA, 'src/defs.c', 0, 5000)
  const fileB = await fetchFileWindow(serverB!, genB, 'src/defs.c', 0, 5000)
  expect(fileA.lines.join('\n')).toContain('return x + 4')
  expect(fileB.lines.join('\n')).toContain('return x + 14')
  expect(fileA.snapshot_id).toBe(genA)
  expect(fileB.snapshot_id).toBe(genB)

  await page.goto(`${serverB!.url}/`)
  await expect(page.locator('#stats')).toContainText('files')

  // Start from the real page body: Tab -> search mode -> Symbol -> Tab -> search.
  await page.keyboard.press('Tab')
  const modeSelect = page.getByRole('combobox', { name: 'Search mode' })
  await expect(modeSelect).toBeFocused()
  await expectFocusVisible(page, modeSelect)
  await page.keyboard.press('ArrowDown')
  await page.keyboard.press('ArrowDown')
  await expect(modeSelect).toHaveValue('symbol')
  await page.keyboard.press('Tab')
  const searchInput = page.getByRole('textbox', { name: 'Search code' })
  await expect(searchInput).toBeFocused()
  await expectFocusVisible(page, searchInput)
  await page.keyboard.type('target_fn')

  const searchGate = makeGate()
  let searchHeld = false
  const searchRoute = async (route: Route) => {
    const url = new URL(route.request().url())
    if (
      !searchHeld &&
      url.pathname.endsWith('/api/v1/symbols') &&
      url.searchParams.get('name') === 'target_fn'
    ) {
      searchHeld = true
      const response = await route.fetch()
      searchGate.markStarted()
      await searchGate.promise
      await route.fulfill({ response })
      return
    }
    await route.continue()
  }
  await page.route('**/api/v1/symbols**', searchRoute)
  await page.keyboard.press('Enter')
  await searchGate.started
  const resultsRegion = page.getByRole('region', { name: 'Search results' })
  await expect(resultsRegion).toBeVisible()
  const searchLoading = resultsRegion.getByRole('status')
  await expect(searchLoading).toContainText('Searching…')
  expect(await resultsRegion.ariaSnapshot()).toContain('Searching…')
  await expect(searchInput).toBeFocused()
  await expectFocusVisible(page, searchInput)
  searchGate.release()

  const targetResult = page
    .getByRole('button', {
      name: 'Open src/defs.c line 2 column 5: target_fn (function, definition)',
    })
    .first()
  await expect(targetResult).toBeVisible()
  await page.unroute('**/api/v1/symbols**', searchRoute)
  const searchResultsAria = await resultsRegion.ariaSnapshot()
  expect(searchResultsAria).toContain('Search results')
  expect(searchResultsAria).toContain(
    'Open src/defs.c line 2 column 5: target_fn (function, definition)',
  )
  expect(requestsEndingWith('/api/v1/symbols')).toHaveLength(1)
  const symbolSearchReq = requestsEndingWith('/api/v1/symbols')[0]
  expect(symbolSearchReq.searchParams.get('name')).toBe('target_fn')
  expect(symbolSearchReq.searchParams.get('limit')).toBe('100')
  expect(symbolSearchReq.searchParams.get('offset')).toBe('0')
  expect(symbolSearchReq.searchParams.get('snapshot_id')).toBe(genB)

  await page.keyboard.press('ArrowDown')
  await expect(targetResult).toBeFocused()
  await expectFocusVisible(page, targetResult)
  await page.keyboard.press('Enter')

  const editorLocator = page.locator('.cm-content')
  const editorByRole = page.getByRole('textbox', { name: 'Source code viewer' })
  await expect(page.locator('#filebar')).toContainText('src/defs.c')
  await expect(editorByRole).toBeFocused()
  await expectFocusVisible(page, editorLocator)
  expect(await editorByRole.ariaSnapshot()).toContain(
    'textbox "Source code viewer"',
  )
  const openedUrl = new URL(page.url())
  expect(openedUrl.searchParams.get('path')).toBe('src/defs.c')
  expect(openedUrl.searchParams.get('line')).toBe('2')
  expect(openedUrl.searchParams.get('char')).toBe('5')
  expect(openedUrl.searchParams.get('snapshot_id')).toBe(genB)
  const editorLines = (await page.locator('.cm-content .cm-line').allTextContents()).map(
    (line) => line.replace(/\r+$/, ''),
  )
  expect(editorLines).toEqual(fileB.lines)
  expect(editorLines.join('\n')).toContain('return x + 14')
  expect(editorLines.join('\n')).not.toContain('DIRTY LIVE')
  expect(editorLines.join('\n')).not.toContain('return x + 4')

  const refsBox = page.locator('.xref-refs')
  await expect(refsBox).toHaveCount(1)
  await expect(refsBox).toHaveAttribute('data-symbol-id', String(symbolB))
  await expect(refsBox).toHaveAttribute('data-snapshot-id', genB)
  await expect(page.locator('.xref-ref-row').first()).toBeVisible()
  await expect(
    page.getByRole('complementary', { name: 'Cross references' }),
  ).toBeVisible()
  const defaultOracle = await fetchLegacyOracle(serverB!, genB, symbolB, null)
  expect(defaultOracle.references).toHaveLength(200)
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  expect(await renderedRefPoints(page)).toEqual(
    expectedRefPoints(defaultOracle.references),
  )
  const initialRefsReq = refsRequests()[0]
  expect(initialRefsReq.searchParams.get('snapshot_id')).toBe(genB)
  expect(initialRefsReq.searchParams.get('symbol_id')).toBe(String(symbolB))
  expect(initialRefsReq.searchParams.get('limit')).toBe('200')
  expect(initialRefsReq.searchParams.get('offset')).toBe('0')
  expect(initialRefsReq.searchParams.get('origin')).toBeNull()
  expect(initialRefsReq.searchParams.get('exact_path')).toBeNull()
  expect(initialRefsReq.searchParams.get('cursor')).toBeNull()
  const historyAfterOpen = await page.evaluate(() => history.length)
  const editorTextAfterOpen = (await editorLocator.textContent()) ?? ''
  const urlAfterOpen = page.url()

  // Keyboard origin Apply, with a real HTTP gate for loading/focus assertions.
  await tabTo(page, '.xref-refs-origin-select', { max: 12 })
  const originSelect = page.getByRole('combobox', {
    name: 'Reference origin filter',
  })
  await expect(originSelect).toBeFocused()
  await expectFocusVisible(page, originSelect)
  await page.keyboard.press('ArrowDown')
  await expect(originSelect).toHaveValue('ctx-a')

  const originGate = makeGate()
  let originHeld = false
  const originRoute = async (route: Route) => {
    const url = new URL(route.request().url())
    if (
      !originHeld &&
      url.pathname.endsWith('/api/v1/refs') &&
      url.searchParams.get('origin') === 'ctx-a' &&
      url.searchParams.get('exact_path') === null &&
      url.searchParams.get('offset') === '0'
    ) {
      originHeld = true
      originGate.markStarted()
      await originGate.promise
      await route.continue()
      return
    }
    await route.continue()
  }
  await page.route('**/api/v1/refs**', originRoute)
  await page.keyboard.press('Tab')
  const originApply = page.getByRole('button', {
    name: 'Apply reference origin filter',
  })
  await expect(originApply).toBeFocused()
  await expectFocusVisible(page, originApply)
  await page.keyboard.press('Enter')
  await originGate.started
  const originLoading = page.locator('.xref-refs-body').getByRole('status')
  await expect(originLoading).toContainText(
    'Loading references for origin ctx-a…',
  )
  const originLoadingAria = await refsBox.ariaSnapshot()
  expect(originLoadingAria).toContain('Loading references for origin ctx-a…')
  expect(originLoadingAria).toContain('status')
  await expect(originApply).toBeFocused()
  await expectFocusVisible(page, originApply)
  originGate.release()
  await expect(refsBox).toHaveAttribute('data-filter-mode', 'origin')
  await expect(page.locator('.xref-refs-body .loading')).toHaveCount(0)
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await page.unroute('**/api/v1/refs**', originRoute)
  const originOracle = await fetchLegacyOracle(
    serverB!,
    genB,
    symbolB,
    'ctx-a',
  )
  expect(originOracle.references).toHaveLength(200)
  expect(await renderedRefPoints(page)).toEqual(
    expectedRefPoints(originOracle.references),
  )
  const originReq = refsRequests().at(-1)!
  expect(originReq.searchParams.get('snapshot_id')).toBe(genB)
  expect(originReq.searchParams.get('symbol_id')).toBe(String(symbolB))
  expect(originReq.searchParams.get('limit')).toBe('200')
  expect(originReq.searchParams.get('offset')).toBe('0')
  expect(originReq.searchParams.get('origin')).toBe('ctx-a')
  expect(originReq.searchParams.get('exact_path')).toBeNull()
  expect(originReq.searchParams.get('cursor')).toBeNull()
  const filterStatus = page.locator('.xref-refs-filter-current')
  await expect(filterStatus).toHaveAttribute('role', 'status')
  await expect(filterStatus).toContainText('Current filter: origin ctx-a')
  await expect(originApply).toBeFocused()
  await expectFocusVisible(page, originApply)

  // Keyboard Enter in the exact-path input applies the literal path; gate the
  // request to verify loading status and that focus stays on the input.
  await page.keyboard.press('Tab')
  const pathInput = page.getByRole('textbox', {
    name: 'Exact reference file path',
  })
  await expect(pathInput).toBeFocused()
  await expectFocusVisible(page, pathInput)
  await page.keyboard.type('src/a_many.c')
  await expect(pathInput).toHaveValue('src/a_many.c')
  const exactGate = makeGate()
  let exactHeld = false
  const exactRoute = async (route: Route) => {
    const url = new URL(route.request().url())
    if (
      !exactHeld &&
      url.pathname.endsWith('/api/v1/refs') &&
      url.searchParams.get('exact_path') === 'src/a_many.c' &&
      url.searchParams.get('origin') === 'ctx-a' &&
      url.searchParams.get('cursor') === null
    ) {
      exactHeld = true
      exactGate.markStarted()
      await exactGate.promise
      await route.continue()
      return
    }
    await route.continue()
  }
  await page.route('**/api/v1/refs**', exactRoute)
  await page.keyboard.press('Enter')
  await exactGate.started
  const exactLoading = page.locator('.xref-refs-body').getByRole('status')
  await expect(exactLoading).toContainText(
    'Loading references for exact path "src/a_many.c" and origin ctx-a…',
  )
  expect(await refsBox.ariaSnapshot()).toContain(
    'Loading references for exact path "src/a_many.c" and origin ctx-a…',
  )
  await expect(pathInput).toBeFocused()
  await expectFocusVisible(page, pathInput)
  exactGate.release()
  await expect(refsBox).toHaveAttribute('data-filter-mode', 'origin_exact_path')
  await expect(page.locator('.xref-refs-body .loading')).toHaveCount(0)
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await page.unroute('**/api/v1/refs**', exactRoute)
  const exactOracle = await fetchExactOracle(
    serverB!,
    genB,
    symbolB,
    'src/a_many.c',
    'ctx-a',
  )
  expect(exactOracle.pages.length).toBeGreaterThanOrEqual(2)
  expect(exactOracle.pages[0].references).toHaveLength(200)
  expect(exactOracle.references).toHaveLength(205)
  expect(await renderedRefPoints(page)).toEqual(
    expectedRefPoints(exactOracle.pages[0].references),
  )
  const exactReq = refsRequests().at(-1)!
  expect(exactReq.searchParams.get('snapshot_id')).toBe(genB)
  expect(exactReq.searchParams.get('symbol_id')).toBe(String(symbolB))
  expect(exactReq.searchParams.get('limit')).toBe('200')
  expect(exactReq.searchParams.get('exact_path')).toBe('src/a_many.c')
  expect(exactReq.searchParams.getAll('exact_path')).toHaveLength(1)
  expect(exactReq.searchParams.get('origin')).toBe('ctx-a')
  expect(exactReq.searchParams.get('offset')).toBeNull()
  expect(exactReq.searchParams.get('cursor')).toBeNull()
  const enumerationStatus = page.locator('.xref-refs-enumeration-status')
  const partialNote = page.locator('.xref-refs-partial-note')
  await expect(enumerationStatus).toHaveAttribute('role', 'status')
  await expect(enumerationStatus).toHaveAttribute(
    'data-enumeration-complete',
    'false',
  )
  await expect(enumerationStatus).toHaveAttribute('data-evidence-complete', 'false')
  await expect(enumerationStatus).toContainText(
    'Occurrence enumeration: not complete',
  )
  await expect(enumerationStatus).toContainText(
    'returned-row evidence: partial or unknown',
  )
  await expect(partialNote).toHaveAttribute('role', 'status')
  await expect(partialNote).toBeVisible()
  await expect(partialNote).toContainText('Partial evidence for returned rows')
  await expect(filterStatus).toContainText('origin ctx-a')
  await expect(filterStatus).toContainText('exact path "src/a_many.c"')
  const exactAria = await refsBox.ariaSnapshot()
  expect(exactAria).toContain('Occurrence enumeration: not complete')
  expect(exactAria).toContain('Partial evidence for returned rows')
  await expect(pathInput).toBeFocused()
  await expectFocusVisible(page, pathInput)

  // Keyboard reach the second-page control (603 real Tab presses through the
  // 200 rows), activate it, and hold the cursor request to verify busy state,
  // retained rows/focus, then terminal handoff to the Apply control.
  await tabTo(page, '.xref-refs-more', { max: 900 })
  const more = page.getByRole('button', { name: 'Load more references' })
  await expect(more).toBeFocused()
  await expectFocusVisible(page, more)
  const moreGate = makeGate()
  let moreHeld = false
  const moreRoute = async (route: Route) => {
    const url = new URL(route.request().url())
    if (
      !moreHeld &&
      url.pathname.endsWith('/api/v1/refs') &&
      url.searchParams.get('cursor') === exactOracle.pages[0].next_cursor
    ) {
      moreHeld = true
      moreGate.markStarted()
      await moreGate.promise
      await route.continue()
      return
    }
    await route.continue()
  }
  await page.route('**/api/v1/refs**', moreRoute)
  await page.keyboard.press('Enter')
  await moreGate.started
  const busyMore = page.getByRole('button', { name: 'Loading…' })
  await expect(busyMore).toBeFocused()
  await expect(busyMore).toHaveAttribute('aria-busy', 'true')
  await expect(busyMore).toHaveAttribute('aria-disabled', 'true')
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  moreGate.release()
  await expect(page.locator('.xref-ref-row')).toHaveCount(205)
  await expect(page.locator('.xref-refs-more')).toHaveCount(0)
  await page.unroute('**/api/v1/refs**', moreRoute)
  const pathApply = page.getByRole('button', {
    name: 'Apply exact reference path filter',
  })
  await expect(pathApply).toBeFocused()
  await expectFocusVisible(page, pathApply)
  expect(await renderedRefPoints(page)).toEqual(
    expectedRefPoints(exactOracle.references),
  )
  const moreReq = refsRequests().at(-1)!
  expect(moreReq.searchParams.get('snapshot_id')).toBe(genB)
  expect(moreReq.searchParams.get('exact_path')).toBe('src/a_many.c')
  expect(moreReq.searchParams.get('origin')).toBe('ctx-a')
  expect(moreReq.searchParams.get('limit')).toBe('200')
  expect(moreReq.searchParams.get('cursor')).toBe(
    exactOracle.pages[0].next_cursor,
  )
  expect(moreReq.searchParams.get('offset')).toBeNull()
  await expect(page.locator('.xref-refs .xref-title')).toContainText('(205)')
  await expect(enumerationStatus).toHaveAttribute('data-enumeration-complete', 'true')
  await expect(enumerationStatus).toHaveAttribute('data-evidence-complete', 'false')
  await expect(enumerationStatus).toContainText(
    'Occurrence enumeration: complete',
  )
  await expect(enumerationStatus).toContainText(
    'returned-row evidence: partial or unknown',
  )
  await expect(partialNote).toBeVisible()
  await expect(pathApply).toBeFocused()

  // Keyboard Clear exact path must hand focus off before the focused Clear
  // button becomes disabled, restore the old unfiltered protocol with origin
  // preserved, and never drop focus to <body>.
  await page.keyboard.press('Tab')
  const clearPath = page.getByRole('button', {
    name: 'Clear exact reference path filter',
  })
  await expect(clearPath).toBeFocused()
  await expectFocusVisible(page, clearPath)
  await page.keyboard.press('Enter')
  await expect(pathApply).toBeFocused()
  await expect(refsBox).toHaveAttribute('data-filter-mode', 'origin')
  await expect(page.locator('.xref-refs-body .loading')).toHaveCount(0)
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  expect(await renderedRefPoints(page)).toEqual(
    expectedRefPoints(originOracle.references),
  )
  await expect(pathApply).toBeFocused()
  await expectFocusVisible(page, pathApply)
  const clearReq = refsRequests().at(-1)!
  expect(clearReq.searchParams.get('snapshot_id')).toBe(genB)
  expect(clearReq.searchParams.get('origin')).toBe('ctx-a')
  expect(clearReq.searchParams.get('offset')).toBe('0')
  expect(clearReq.searchParams.get('exact_path')).toBeNull()
  expect(clearReq.searchParams.get('cursor')).toBeNull()
  await expect(pathInput).toHaveValue('')
  await expect(clearPath).toBeDisabled()
  await expect(filterStatus).toContainText('Current filter: origin ctx-a')
  await expect(filterStatus).not.toContainText('exact path')

  // Keyboard clear origin by selecting the default option and applying it.
  await tabTo(page, '.xref-refs-origin-select', { shift: true, max: 6 })
  await expect(originSelect).toBeFocused()
  await expectFocusVisible(page, originSelect)
  await page.keyboard.press('ArrowUp')
  await expect(originSelect).toHaveValue('')
  await page.keyboard.press('Tab')
  await expect(originApply).toBeFocused()
  await expectFocusVisible(page, originApply)
  await page.keyboard.press('Enter')
  await expect(refsBox).toHaveAttribute('data-filter-mode', 'default')
  await expect(page.locator('.xref-refs-body .loading')).toHaveCount(0)
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await expect(originApply).toBeFocused()
  await expectFocusVisible(page, originApply)
  expect(await renderedRefPoints(page)).toEqual(
    expectedRefPoints(defaultOracle.references),
  )
  const defaultReq = refsRequests().at(-1)!
  expect(defaultReq.searchParams.get('snapshot_id')).toBe(genB)
  expect(defaultReq.searchParams.get('offset')).toBe('0')
  expect(defaultReq.searchParams.get('origin')).toBeNull()
  expect(defaultReq.searchParams.get('exact_path')).toBeNull()
  expect(defaultReq.searchParams.get('cursor')).toBeNull()
  await expect(filterStatus).toContainText(
    'Current filter: Default merged view (all origins)',
  )
  await expect(originApply).toBeFocused()

  // Keyboard open the first reference source preview; first request fails
  // with real typed 500, Retry via keyboard must not drop focus to <body>,
  // and the same pinned/path/range request succeeds with exact oracle lines.
  const firstRef = defaultOracle.references[0]
  expect(firstRef.path).toBe('src/a_many.c')
  expect(firstRef.start_line).toBe(0)
  const firstWindow = {
    start: Math.max(0, firstRef.start_line - 2),
    end: firstRef.start_line + 3,
  }
  const firstPreviewOracle = await fetchFileWindow(
    serverB!,
    genB,
    firstRef.path,
    firstWindow.start,
    firstWindow.end,
  )
  await tabTo(page, '.xref-ref-preview-open', { index: 0, max: 10 })
  const firstPreviewEntry = page.locator('.xref-ref-preview-open').nth(0)
  const firstPreviewRole = page
    .getByRole('button', {
      name: `Preview source at ${firstRef.path} line ${firstRef.start_line + 1} in pinned snapshot`,
    })
    .first()
  await expect(firstPreviewRole).toBeFocused()
  await expectFocusVisible(page, firstPreviewEntry)
  const filesBeforePreview = fileRequests().length
  const firstPreviewGate = makeGate()
  const retryGate = makeGate()
  let firstPreviewAttempts = 0
  const firstPreviewRoute = async (route: Route) => {
    const url = new URL(route.request().url())
    const matches =
      url.pathname.endsWith('/api/v1/file') &&
      url.searchParams.get('snapshot_id') === genB &&
      url.searchParams.get('path') === firstRef.path &&
      url.searchParams.get('start_line') === String(firstWindow.start) &&
      url.searchParams.get('end_line') === String(firstWindow.end)
    if (matches) {
      firstPreviewAttempts += 1
      if (firstPreviewAttempts === 1) {
        firstPreviewGate.markStarted()
        await firstPreviewGate.promise
        await route.fulfill({
          status: 500,
          contentType: 'application/json',
          body: JSON.stringify({
            error: 'temporary preview store failure',
            code: 'internal',
          }),
        })
        return
      }
      if (firstPreviewAttempts === 2) {
        retryGate.markStarted()
        await retryGate.promise
        const response = await route.fetch()
        await route.fulfill({ response })
        return
      }
    }
    await route.continue()
  }
  await page.route('**/api/v1/file**', firstPreviewRoute)
  await page.keyboard.press('Enter')
  await firstPreviewGate.started
  const previewPanel = page.locator('.xref-ref-preview-panel')
  const previewRegion = page.getByRole('region', {
    name: 'Reference source preview',
  })
  const closePreview = page.getByRole('button', {
    name: 'Close reference preview',
  })
  await expect(previewPanel).toHaveCount(1)
  await expect(previewRegion).toBeVisible()
  await expect(closePreview).toBeFocused()
  await expectFocusVisible(page, closePreview)
  const previewLoading = page
    .locator('.xref-ref-preview-panel')
    .getByRole('status')
  await expect(previewLoading).toContainText('Loading reference preview…')
  const loadingPreviewAria = await previewPanel.ariaSnapshot()
  expect(loadingPreviewAria).toContain('Reference source preview')
  expect(loadingPreviewAria).toContain('Close reference preview')
  expect(loadingPreviewAria).toContain('Loading reference preview…')
  expect(page.url()).toBe(urlAfterOpen)
  expect(await page.evaluate(() => history.length)).toBe(historyAfterOpen)
  expect(await editorLocator.textContent()).toBe(editorTextAfterOpen)

  firstPreviewGate.release()
  const previewAlert = page.locator('.xref-ref-preview-panel').getByRole('alert')
  await expect(previewAlert).toBeVisible()
  await expect(previewAlert).toContainText('Reference preview failed')
  await expect(previewAlert).toContainText('HTTP 500')
  await expect(previewAlert).toHaveAttribute('data-error-code', 'internal')
  await expect(previewAlert).toHaveAttribute('data-http-status', '500')
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(0)
  const errorPreviewAria = await previewPanel.ariaSnapshot()
  expect(errorPreviewAria).toContain('alert')
  expect(errorPreviewAria).toContain('Reference preview failed')
  expect(errorPreviewAria).toContain(
    'Retry reference preview with the same pinned row',
  )
  await expect(closePreview).toBeFocused()
  await expectFocusVisible(page, closePreview)

  await page.keyboard.press('Tab')
  const retryPreview = page.getByRole('button', {
    name: 'Retry reference preview with the same pinned row',
  })
  await expect(retryPreview).toBeFocused()
  await expectFocusVisible(page, retryPreview)
  await page.keyboard.press('Enter')
  await retryGate.started
  await expect(closePreview).toBeFocused()
  await expectFocusVisible(page, closePreview)
  const retryLoading = page
    .locator('.xref-ref-preview-panel')
    .getByRole('status')
  await expect(retryLoading).toContainText('Loading reference preview…')
  retryGate.release()
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(
    firstPreviewOracle.lines.length,
  )
  await expect(page.locator('.xref-ref-preview-line')).not.toHaveCount(0)
  await expect(closePreview).toBeFocused()
  await expectFocusVisible(page, closePreview)
  expect(firstPreviewAttempts).toBe(2)
  const previewReqs = fileRequests().slice(filesBeforePreview)
  expect(previewReqs).toHaveLength(2)
  expect(previewReqs[1].toString()).toBe(previewReqs[0].toString())
  for (const req of previewReqs) {
    expect([...req.searchParams.keys()].sort()).toEqual([
      'end_line',
      'path',
      'snapshot_id',
      'start_line',
    ])
    expect(req.searchParams.get('snapshot_id')).toBe(genB)
    expect(req.searchParams.get('path')).toBe(firstRef.path)
    expect(req.searchParams.get('start_line')).toBe(String(firstWindow.start))
    expect(req.searchParams.get('end_line')).toBe(String(firstWindow.end))
  }
  const renderedPreviewLines = await page
    .locator('.xref-ref-preview-line')
    .evaluateAll((rows) =>
      rows.map((row) => ({
        line: row.getAttribute('data-line-number'),
        text:
          row.querySelector('.xref-ref-preview-line-text')?.textContent ?? '',
      })),
    )
  expect(renderedPreviewLines).toEqual(
    firstPreviewOracle.lines.map((text, index) => ({
      line: String(firstPreviewOracle.start_line + index + 1),
      text,
    })),
  )
  const marker = page.locator('.xref-ref-preview-start')
  await expect(marker).toHaveCount(1)
  await expect(marker).toHaveAttribute(
    'data-line-number',
    String(firstRef.start_line + 1),
  )
  await expect(marker).toContainText('reference start')
  const previewMeta = page.locator('.xref-ref-preview-meta')
  await expect(previewMeta).toContainText(`Pinned snapshot ${genB}`)
  await expect(previewMeta).toContainText(firstRef.path)
  await expect(previewMeta).toContainText(
    `reference start line ${firstRef.start_line + 1}`,
  )
  await expect(previewMeta).toContainText(
    `displayed lines ${firstPreviewOracle.start_line + 1}–${firstPreviewOracle.end_line}`,
  )
  const previewPanelText = (await previewPanel.textContent()) ?? ''
  expect(previewPanelText).toContain('return target_fn(14)')
  expect(previewPanelText).not.toContain('DIRTY LIVE')
  const successPreviewAria = await previewPanel.ariaSnapshot()
  expect(successPreviewAria).toContain('Reference source preview')
  expect(successPreviewAria).toContain('Close reference preview')
  expect(successPreviewAria).toContain('reference start')
  expect(successPreviewAria).toContain(firstPreviewOracle.lines[0])
  await expect(closePreview).toBeFocused()
  await page.unroute('**/api/v1/file**', firstPreviewRoute)

  // Keyboard close returns focus to the connected Preview entry and leaves
  // the original file, URL, history and editor text unchanged.
  await page.keyboard.press('Enter')
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await expect(previewRegion).toHaveCount(0)
  await expect(firstPreviewRole).toBeFocused()
  await expectFocusVisible(page, firstPreviewEntry)
  expect(page.url()).toBe(urlAfterOpen)
  expect(await page.evaluate(() => history.length)).toBe(historyAfterOpen)
  expect(await editorLocator.textContent()).toBe(editorTextAfterOpen)

  // Delayed old preview response negative control: open the second row's
  // preview, close it while its real HTTP response is still held, move focus
  // to the third Preview control with Tab, then release the stale response and
  // verify it neither revives the panel nor steals focus from the third entry.
  await tabTo(page, '.xref-ref-preview-open', { index: 1, max: 8 })
  const secondPreviewEntry = page.locator('.xref-ref-preview-open').nth(1)
  const secondRef = defaultOracle.references[1]
  const secondWindow = {
    start: Math.max(0, secondRef.start_line - 2),
    end: secondRef.start_line + 3,
  }
  await expect(secondPreviewEntry).toBeFocused()
  await expectFocusVisible(page, secondPreviewEntry)
  await expect(secondPreviewEntry).toHaveAttribute(
    'data-ref-path',
    secondRef.path,
  )
  await expect(secondPreviewEntry).toHaveAttribute(
    'data-ref-line',
    String(secondRef.start_line),
  )
  const secondGate = makeGate()
  let secondHeld = false
  let resolveSecondFulfilled!: () => void
  const secondFulfilled = new Promise<void>((resolve) => {
    resolveSecondFulfilled = resolve
  })
  const secondRoute = async (route: Route) => {
    const url = new URL(route.request().url())
    const matches =
      url.pathname.endsWith('/api/v1/file') &&
      url.searchParams.get('snapshot_id') === genB &&
      url.searchParams.get('path') === secondRef.path &&
      url.searchParams.get('start_line') === String(secondWindow.start) &&
      url.searchParams.get('end_line') === String(secondWindow.end)
    if (!secondHeld && matches) {
      secondHeld = true
      secondGate.markStarted()
      await secondGate.promise
      const response = await route.fetch()
      await route.fulfill({ response })
      resolveSecondFulfilled()
      return
    }
    await route.continue()
  }
  await page.route('**/api/v1/file**', secondRoute)
  await page.keyboard.press('Enter')
  await secondGate.started
  await expect(previewPanel).toHaveCount(1)
  await expect(closePreview).toBeFocused()
  await expect(
    page.locator('.xref-ref-preview-panel').getByRole('status'),
  ).toContainText('Loading reference preview…')
  await page.keyboard.press('Enter')
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await expect(secondPreviewEntry).toBeFocused()
  await expectFocusVisible(page, secondPreviewEntry)
  await tabTo(page, '.xref-ref-preview-open', { index: 2, max: 8 })
  const thirdPreviewEntry = page.locator('.xref-ref-preview-open').nth(2)
  await expect(thirdPreviewEntry).toBeFocused()
  await expectFocusVisible(page, thirdPreviewEntry)
  secondGate.release()
  await secondFulfilled
  await page.waitForTimeout(100)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await expect(previewRegion).toHaveCount(0)
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(0)
  await expect(thirdPreviewEntry).toBeFocused()
  await expectFocusVisible(page, thirdPreviewEntry)
  expect(page.url()).toBe(urlAfterOpen)
  expect(await page.evaluate(() => history.length)).toBe(historyAfterOpen)
  expect(await editorLocator.textContent()).toBe(editorTextAfterOpen)
  const allFileRequests = fileRequests().slice(filesBeforePreview)
  expect(allFileRequests).toHaveLength(3)
  const delayedReq = allFileRequests[2]
  expect(delayedReq.searchParams.get('snapshot_id')).toBe(genB)
  expect(delayedReq.searchParams.get('path')).toBe(secondRef.path)
  expect(delayedReq.searchParams.get('start_line')).toBe(
    String(secondWindow.start),
  )
  expect(delayedReq.searchParams.get('end_line')).toBe(
    String(secondWindow.end),
  )
  await page.unroute('**/api/v1/file**', secondRoute)

  // Return keyboard focus to the original file's Source code viewer without
  // navigating away from the pinned original file.
  await tabTo(page, '.cm-content', { shift: true, max: 40 })
  await expect(editorByRole).toBeFocused()
  await expectFocusVisible(page, editorLocator)
  expect(page.url()).toBe(urlAfterOpen)
  await expect(page.locator('#filebar')).toContainText('src/defs.c')
  expect(await page.locator('.cm-content .cm-line').allTextContents()).toEqual(
    editorLines,
  )
  expect(await page.evaluate(() => history.length)).toBe(historyAfterOpen)

  // Whole-chain pinned request oracle: every snapshot-scoped API request uses
  // fixed generation B, with exact expected counts and no fallback/legacy
  // endpoint escape or live HEAD read.
  const symbolRequests = requestsEndingWith('/api/v1/symbols')
  expect(symbolRequests).toHaveLength(1)
  expect(requestsEndingWith('/api/v1/file/symbols')).toHaveLength(1)
  expect(requestsEndingWith('/api/v1/xref')).toHaveLength(1)
  expect(requestsEndingWith('/api/v1/xref/spans')).toHaveLength(1)
  expect(refsRequests()).toHaveLength(6)
  expect(fileRequests()).toHaveLength(4)
  const allowed = [
    '/api/v1/capabilities',
    '/api/v1/stats',
    '/api/v1/tree',
    // #275 mount discovery reads the pinned workspace catalog; it carries the
    // same fixed snapshot_id checked below and does not change reading-chain
    // requests or scope behavior.
    '/api/v1/workspace',
    '/api/v1/symbols',
    '/api/v1/file/symbols',
    '/api/v1/file',
    '/api/v1/xref',
    '/api/v1/xref/spans',
    '/api/v1/refs',
  ]
  const unexpected = apiRequests.filter(
    (url) => !allowed.some((suffix) => url.pathname.endsWith(suffix)),
  )
  expect(unexpected.map((url) => url.pathname)).toEqual([])
  expect(
    apiRequests.filter((url) => url.pathname.endsWith('/api/v1/tree')),
  ).toHaveLength(1)
  for (const url of apiRequests) {
    if (
      url.pathname.endsWith('/api/v1/capabilities') ||
      url.pathname.endsWith('/api/v1/stats') ||
      url.pathname.endsWith('/api/v1/tree')
    ) {
      continue
    }
    expect(url.searchParams.get('snapshot_id'), url.toString()).toBe(genB)
  }
  expect(
    apiRequests.some(
      (url) => url.searchParams.get('snapshot_id') === genA,
    ),
  ).toBe(false)
})
