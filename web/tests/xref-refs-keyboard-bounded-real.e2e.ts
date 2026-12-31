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
    doc('src/twenty.c', targetLines('src/twenty.c'))
    const many = targetLines('src/many.c')
    for (let i = 0; i < 512; i += 1) {
      many.push(lineOccurrence(files['src/many.c'], 0, 'target_fn', `cxx . . . many_noise${i}#`, 0))
    }
    doc('src/many.c', many)
  } else {
    doc('src/ctx_b.c', [lineOccurrence(files['src/ctx_b.c'], 0, 'target_fn', target, 0)])
  }
  const metadata = pbString(3, repo)
  fs.writeFileSync(out, Buffer.concat([pbBytes(1, metadata), ...docs.map((d) => pbBytes(2, d))]))
}
function genFiles(label: 'A' | 'B'): Record<string, string> {
  const base = label === 'A' ? 4 : 14
  const dir: Record<string, string> = {}
  dir['src/defs.h'] = 'int target_fn(int x);\n'
  dir['src/defs.c'] = `#include "defs.h"\nint target_fn(int x) { return x + ${base}; }\n`
  const twenty: string[] = []
  for (let i = 0; i < 20; i += 1) twenty.push(`int t_${i}(void) { return target_fn(${base + 100 + i}); }\n`)
  dir['src/twenty.c'] = twenty.join('')
  const many: string[] = []
  for (let i = 0; i < 205; i += 1) many.push(`int m_${i}(void) { return target_fn(${base + 1000 + i}); }\n`)
  dir['src/many.c'] = many.join('')
  dir['src/ctx_b.c'] = `int b0(void) { return target_fn(${base + 900}); }\n`
  return dir
}
function makeFixture(binary: string) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-refs-bounded-real-'))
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
  write(repo, 'src/many.c', `int dirty_live(void) { return target_fn(999); }\n`)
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

async function tabFromBodyTo(page: Page, selector: string, max = 60) {
  for (let i = 0; i < max; i += 1) {
    if (
      await page.evaluate(
        (sel) => document.activeElement instanceof Element && document.activeElement.matches(sel),
        selector,
      )
    ) {
      return i
    }
    await page.keyboard.press('Tab')
  }
  throw new Error(`could not tab from initial body to ${selector}`)
}
async function expectNoNewRequests(page: Page, urls: URL[], count: number) {
  expect(urls.length).toBe(count)
  const activeTag = await page.evaluate(
    () => (document.activeElement as HTMLElement | null)?.tagName ?? null,
  )
  expect(activeTag).not.toBeNull()
  expect(activeTag).not.toBe('BODY')
  expect(activeTag).not.toBe('HTML')
}

test('shipped Web long refs list has bounded keyboard access to pagination, first row, header and resilient states', async ({ page }) => {
  const apiRequests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.includes('/api/v1/')) apiRequests.push(url)
  })
  const refsRequests = () => apiRequests.filter((url) => url.pathname.endsWith('/api/v1/refs'))
  const fileRequests = () => apiRequests.filter((url) => url.pathname.endsWith('/api/v1/file'))

  // Real shipped Web + real Git/SCIP A/B + two origins fixed on generation B.
  const fileA = await fetchFileWindow(serverA!, genA, 'src/defs.c', 0, 5000)
  const fileB = await fetchFileWindow(serverB!, genB, 'src/defs.c', 0, 5000)
  expect(fileA.lines.join('\n')).toContain('return x + 4')
  expect(fileB.lines.join('\n')).toContain('return x + 14')
  await page.goto(
    `${serverB!.url}/?path=src/defs.c&line=2&char=5&snapshot_id=${encodeURIComponent(genB)}`,
  )
  await expect(page.locator('#filebar')).toContainText('src/defs.c')
  await expect(page.locator('.xref-refs')).toHaveAttribute('data-symbol-id', String(symbolB))
  await expect(page.locator('.xref-ref-row').first()).toBeVisible()
  const editorTextBefore = (await page.locator('.cm-content').textContent()) ?? ''
  expect(editorTextBefore).toContain('return x + 14')
  expect(editorTextBefore).not.toContain('DIRTY LIVE')

  // Pure keyboard from initial body to the actual refs origin filter.
  await tabFromBodyTo(page, '.xref-refs-origin-select')
  const originSelect = page.getByRole('combobox', { name: 'Reference origin filter' })
  await expectFocusVisible(page, originSelect)
  await page.keyboard.press('ArrowDown')
  await expect(originSelect).toHaveValue('ctx-a')
  await page.keyboard.press('Tab')
  const applyOrigin = page.getByRole('button', { name: 'Apply reference origin filter' })
  await expect(applyOrigin).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(page.locator('.xref-refs')).toHaveAttribute('data-filter-mode', 'origin')
  await expect(page.locator('.xref-refs-body .loading')).toHaveCount(0)
  await page.keyboard.press('Tab')
  const pathInput = page.getByRole('textbox', { name: 'Exact reference file path' })
  await expect(pathInput).toBeFocused()
  await page.keyboard.type('src/many.c')
  await page.keyboard.press('Enter')
  await expect(page.locator('.xref-refs')).toHaveAttribute('data-filter-mode', 'origin_exact_path')
  await expect(page.locator('.xref-refs-body .loading')).toHaveCount(0)
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)

  const manyOracle = await fetchExactOracle(serverB!, genB, symbolB, 'src/many.c', 'ctx-a')
  expect(manyOracle.pages.length).toBe(2)
  expect(manyOracle.pages[0].references).toHaveLength(200)
  expect(manyOracle.references).toHaveLength(205)
  expect(await renderedRefPoints(page)).toEqual(expectedRefPoints(manyOracle.pages[0].references))
  const jumpPagination = page.getByRole('button', { name: 'Jump to references pagination control' })
  const jumpFirst = page.getByRole('button', { name: 'Jump to first reference row' })
  const jumpHeader = page.getByRole('button', { name: 'Back to references header' })
  const paginationStatus = page.locator('.xref-refs-pagination-status')
  await expect(paginationStatus).toHaveAttribute('role', 'status')
  await expect(paginationStatus).toHaveAttribute('data-pagination-state', 'more')
  await expect(paginationStatus).toContainText('more references available')
  await expect(page.locator('.xref-refs-partial-note')).toBeVisible()
  await expect(page.locator('.xref-refs-partial-note')).toHaveAttribute('role', 'status')
  const partialAria = await page.locator('.xref-refs').ariaSnapshot()
  expect(partialAria).toContain('Partial evidence for returned rows')
  expect(partialAria).toContain('Jump to references pagination control')
  expect(partialAria).toContain('Jump to first reference row')
  expect(partialAria).toContain('References pagination: more references available.')

  // 200-row initial page: from the actual filter area (origin select, worst
  // case with Clear exact path enabled), <=8 consecutive keyboard actions
  // reach the pagination control; the jump itself emits zero HTTP.
  await tabTo(page, '.xref-refs-origin-select', { shift: true, max: 6 })
  const refsBeforeJump = refsRequests().length
  const apiBeforeJump = apiRequests.length
  let actions: string[] = []
  const act = async (key: string) => {
    await page.keyboard.press(key)
    actions.push(key)
  }
  for (let i = 0; i < 8; i += 1) {
    if (await page.evaluate(() => document.activeElement?.matches('.xref-refs-jump-pagination') ?? false)) break
    await act('Tab')
  }
  await expect(jumpPagination).toBeFocused()
  await expectFocusVisible(page, jumpPagination)
  await act('Enter')
  const more = page.getByRole('button', { name: 'Load more references' })
  await expect(more).toBeFocused()
  await expectFocusVisible(page, more)
  expect(actions.length).toBeLessThanOrEqual(8)
  expect(refsRequests().length).toBe(refsBeforeJump)
  expect(apiRequests.length).toBe(apiBeforeJump)
  await expectNoNewRequests(page, apiRequests, apiBeforeJump)

  // Explicit Enter on Load more emits exactly one existing pin+cursor request,
  // preserves all rows/order/partial state and hands focus off on terminal.
  const refsBeforeMore = refsRequests().length
  await page.keyboard.press('Enter')
  await expect(page.locator('.xref-ref-row')).toHaveCount(205)
  await expect(page.locator('.xref-refs-more')).toHaveCount(0)
  expect(refsRequests().length).toBe(refsBeforeMore + 1)
  const moreReq = refsRequests().at(-1)!
  expect(moreReq.searchParams.get('snapshot_id')).toBe(genB)
  expect(moreReq.searchParams.get('exact_path')).toBe('src/many.c')
  expect(moreReq.searchParams.get('origin')).toBe('ctx-a')
  expect(moreReq.searchParams.get('limit')).toBe('200')
  expect(moreReq.searchParams.get('cursor')).toBe(manyOracle.pages[0].next_cursor)
  expect(moreReq.searchParams.get('offset')).toBeNull()
  expect(await renderedRefPoints(page)).toEqual(expectedRefPoints(manyOracle.references))
  await expect(paginationStatus).toHaveAttribute('data-pagination-state', 'terminal')
  await expect(paginationStatus).toContainText('terminal page loaded')
  await expect(page.locator('.xref-refs-partial-note')).toBeVisible()
  await expect(page.locator('.xref-refs-enumeration-status')).toHaveAttribute('data-enumeration-complete', 'true')
  await expect(page.locator('.xref-refs-enumeration-status')).toHaveAttribute('data-evidence-complete', 'false')
  const pathApply = page.getByRole('button', { name: 'Apply exact reference path filter' })
  await expect(pathApply).toBeFocused()
  await expectFocusVisible(page, pathApply)

  // 205-row terminal page: same <=8-action bounded reach from filter area now
  // focuses the explicit pagination status control (never body/disabled or
  // invisible), jump remains zero HTTP, and Back to header takes 2 actions.
  await tabTo(page, '.xref-refs-origin-select', { shift: true, max: 6 })
  const apiBeforeTerminalJump = apiRequests.length
  actions = []
  for (let i = 0; i < 8; i += 1) {
    if (await page.evaluate(() => document.activeElement?.matches('.xref-refs-jump-pagination') ?? false)) break
    await act('Tab')
  }
  await expect(jumpPagination).toBeFocused()
  await act('Enter')
  await expect(paginationStatus).toBeFocused()
  await expectFocusVisible(page, paginationStatus)
  await expect(await page.evaluate(() => document.activeElement?.getAttribute('role') ?? null)).toBe('status')
  await expect(paginationStatus).toHaveAttribute('data-pagination-state', 'terminal')
  await expect(await page.locator('.xref-refs-pagination-footer').ariaSnapshot()).toContain('terminal page loaded')
  expect(actions.length).toBeLessThanOrEqual(8)
  await expectNoNewRequests(page, apiRequests, apiBeforeTerminalJump)
  await page.keyboard.press('Tab')
  await expect(jumpHeader).toBeFocused()
  await expectFocusVisible(page, jumpHeader)
  await page.keyboard.press('Enter')
  await expect(jumpPagination).toBeFocused()
  await expectFocusVisible(page, jumpPagination)
  await expectNoNewRequests(page, apiRequests, apiBeforeTerminalJump)

  // Enter first reference row from filter area within <=8 actions and return
  // to header via one Shift+Tab; both are focus-only with zero HTTP.
  await tabTo(page, '.xref-refs-origin-select', { shift: true, max: 8 })
  const apiBeforeFirstJump = apiRequests.length
  actions = []
  for (let i = 0; i < 8; i += 1) {
    if (await page.evaluate(() => document.activeElement?.matches('.xref-refs-jump-first') ?? false)) break
    await act('Tab')
  }
  await expect(jumpFirst).toBeFocused()
  await expectFocusVisible(page, jumpFirst)
  await act('Enter')
  const firstRowButton = page.locator('.xref-ref-row .xref-ref').first()
  await expect(firstRowButton).toBeFocused()
  await expectFocusVisible(page, firstRowButton)
  expect(actions.length).toBeLessThanOrEqual(8)
  await expectNoNewRequests(page, apiRequests, apiBeforeFirstJump)
  await page.keyboard.press('Shift+Tab')
  await expect(jumpFirst).toBeFocused()
  await expectFocusVisible(page, jumpFirst)
  await expectNoNewRequests(page, apiRequests, apiBeforeFirstJump)

  // Reset to page 1 and verify Space activation of the focused Load more
  // control: exactly one existing pin+cursor request, loading state focus
  // guard (does not focus aria-disabled Loading… control), and Back to header
  // remains usable while the next page is in flight.
  await tabTo(page, '.xref-refs-path-input', { shift: true, max: 8 })
  await expect(pathInput).toBeFocused()
  await expect(pathInput).toHaveValue('src/many.c')
  const refsBeforeReset = refsRequests().length
  await page.keyboard.press('Enter')
  await expect(page.locator('.xref-refs-body .loading')).toHaveCount(0)
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  expect(refsRequests().length).toBe(refsBeforeReset + 1)
  await expect(paginationStatus).toHaveAttribute('data-pagination-state', 'more')
  await page.keyboard.press('Tab')
  await expect(page.getByRole('button', { name: 'Apply exact reference path filter' })).toBeFocused()
  await page.keyboard.press('Tab')
  await expect(page.getByRole('button', { name: 'Clear exact reference path filter' })).toBeFocused()
  await page.keyboard.press('Tab')
  await expect(jumpPagination).toBeFocused()
  const apiBeforeSpaceJump = apiRequests.length
  await page.keyboard.press('Enter')
  await expect(more).toBeFocused()
  await expectNoNewRequests(page, apiRequests, apiBeforeSpaceJump)

  const spaceGate = makeGate()
  let spaceHeld = false
  const spaceRoute = async (route: Route) => {
    const url = new URL(route.request().url())
    if (
      !spaceHeld &&
      url.pathname.endsWith('/api/v1/refs') &&
      url.searchParams.get('cursor') != null &&
      url.searchParams.get('exact_path') === 'src/many.c'
    ) {
      spaceHeld = true
      spaceGate.markStarted()
      await spaceGate.promise
      const response = await route.fetch()
      await route.fulfill({ response })
      return
    }
    await route.continue()
  }
  await page.route('**/api/v1/refs**', spaceRoute)
  const refsBeforeSpace = refsRequests().length
  await page.keyboard.press('Space')
  await spaceGate.started
  const busyMore = page.getByRole('button', { name: 'Loading…' })
  await expect(busyMore).toBeFocused()
  await expect(busyMore).toHaveAttribute('aria-busy', 'true')
  await expect(busyMore).toHaveAttribute('aria-disabled', 'true')
  await expect(paginationStatus).toHaveAttribute('data-pagination-state', 'loading')
  await expect(paginationStatus).toContainText('loading the next page')
  expect(refsRequests().length).toBe(refsBeforeSpace + 1)
  await page.keyboard.press('Tab')
  await expect(jumpHeader).toBeFocused()
  await expectFocusVisible(page, jumpHeader)
  await page.keyboard.press('Enter')
  await expect(jumpPagination).toBeFocused()
  await expect(apiRequests.length).toBe(apiBeforeSpaceJump + 1)
  await page.keyboard.press('Enter')
  await expect(jumpPagination).toBeFocused()
  await expectFocusVisible(page, jumpPagination)
  await expect(busyMore).not.toBeFocused()
  await expect(await page.evaluate(() => document.activeElement === document.body)).toBe(false)
  expect(refsRequests().length).toBe(refsBeforeSpace + 1)
  spaceGate.release()
  await expect(page.locator('.xref-ref-row')).toHaveCount(205)
  await expect(page.locator('.xref-refs-more')).toHaveCount(0)
  await page.unroute('**/api/v1/refs**', spaceRoute)
  await expect(jumpPagination).toBeFocused()
  await expect(paginationStatus).toHaveAttribute('data-pagination-state', 'terminal')
  expect(refsRequests().length).toBe(refsBeforeSpace + 1)
  const spaceReq = refsRequests().at(-1)!
  expect(spaceReq.searchParams.get('snapshot_id')).toBe(genB)
  expect(spaceReq.searchParams.get('exact_path')).toBe('src/many.c')
  expect(spaceReq.searchParams.get('origin')).toBe('ctx-a')
  expect(spaceReq.searchParams.get('limit')).toBe('200')
  expect(spaceReq.searchParams.get('cursor')).toBe(manyOracle.pages[0].next_cursor)
  expect(spaceReq.searchParams.get('offset')).toBeNull()
  expect(await renderedRefPoints(page)).toEqual(expectedRefPoints(manyOracle.references))
  await expect(page.locator('.xref-refs-partial-note')).toBeVisible()

  // Error/retry negative control: continuation 500 keeps 200 rows, status is
  // explicit and jump targets Retry; keyboard Retry sends the same pin+cursor
  // once, then restores 205 terminal rows and focus without fallback.
  await tabTo(page, '.xref-refs-path-input', { shift: true, max: 8 })
  await page.keyboard.press('Enter')
  await expect(page.locator('.xref-refs-body .loading')).toHaveCount(0)
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await expect(paginationStatus).toHaveAttribute('data-pagination-state', 'more')
  await page.keyboard.press('Tab')
  await page.keyboard.press('Tab')
  await page.keyboard.press('Tab')
  await expect(jumpPagination).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(more).toBeFocused()
  let errorAttempts = 0
  const errorRoute = async (route: Route) => {
    const url = new URL(route.request().url())
    if (
      url.pathname.endsWith('/api/v1/refs') &&
      url.searchParams.get('cursor') != null &&
      url.searchParams.get('exact_path') === 'src/many.c'
    ) {
      errorAttempts += 1
      if (errorAttempts === 1) {
        await route.fulfill({
          status: 500,
          contentType: 'application/json',
          body: JSON.stringify({
            error: 'temporary continuation failure',
            code: 'internal',
          }),
        })
        return
      }
    }
    await route.continue()
  }
  await page.route('**/api/v1/refs**', errorRoute)
  const refsBeforeError = refsRequests().length
  await page.keyboard.press('Enter')
  const refsError = page.locator('.xref-refs-error')
  await expect(refsError).toBeVisible()
  await expect(refsError).toHaveAttribute('role', 'alert')
  await expect(refsError).toHaveAttribute('data-http-status', '500')
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await expect(paginationStatus).toHaveAttribute('data-pagination-state', 'error')
  await expect(paginationStatus).toContainText('retry is available')
  await expect(page.locator('.xref-refs-retry')).toBeVisible()
  await tabTo(page, '.xref-refs-jump-header', { max: 5 })
  const apiBeforeErrorJump = apiRequests.length
  await page.keyboard.press('Enter')
  await expect(jumpPagination).toBeFocused()
  await page.keyboard.press('Enter')
  const retry = page.getByRole('button', { name: 'Retry' })
  await expect(retry).toBeFocused()
  await expectFocusVisible(page, retry)
  expect(apiRequests.length).toBe(apiBeforeErrorJump)
  await page.keyboard.press('Enter')
  await expect(page.locator('.xref-ref-row')).toHaveCount(205)
  await expect(refsError).toHaveCount(0)
  await expect(page.locator('.xref-refs-more')).toHaveCount(0)
  await page.unroute('**/api/v1/refs**', errorRoute)
  expect(errorAttempts).toBe(2)
  await expect(pathApply).toBeFocused()
  await expect(paginationStatus).toHaveAttribute('data-pagination-state', 'terminal')
  const errorRequests = refsRequests().slice(refsBeforeError)
  expect(errorRequests).toHaveLength(2)
  expect(errorRequests[1].toString()).toBe(errorRequests[0].toString())
  for (const req of errorRequests) {
    expect(req.searchParams.get('snapshot_id')).toBe(genB)
    expect(req.searchParams.get('exact_path')).toBe('src/many.c')
    expect(req.searchParams.get('origin')).toBe('ctx-a')
    expect(req.searchParams.get('limit')).toBe('200')
    expect(req.searchParams.get('cursor')).toBe(manyOracle.pages[0].next_cursor)
    expect(req.searchParams.get('offset')).toBeNull()
  }
  expect(await renderedRefPoints(page)).toEqual(expectedRefPoints(manyOracle.references))
  await expect(page.locator('.xref-refs-partial-note')).toBeVisible()

  // Empty terminal result: jump focuses explicit empty status, jump-first
  // stays on the visible enabled header control, never body/disabled.
  await tabTo(page, '.xref-refs-path-input', { shift: true, max: 5 })
  await page.keyboard.press('Control+A')
  await page.keyboard.type('src/missing.c')
  await page.keyboard.press('Enter')
  await expect(page.locator('.xref-refs-empty')).toContainText('complete empty')
  await expect(page.locator('.xref-ref-row')).toHaveCount(0)
  await expect(page.locator('.xref-refs-body .loading')).toHaveCount(0)
  await expect(paginationStatus).toHaveAttribute('data-pagination-state', 'empty')
  await expect(paginationStatus).toContainText('no references returned')
  await page.keyboard.press('Tab')
  await page.keyboard.press('Tab')
  await page.keyboard.press('Tab')
  await expect(jumpPagination).toBeFocused()
  const apiBeforeEmptyJump = apiRequests.length
  await page.keyboard.press('Enter')
  await expect(paginationStatus).toBeFocused()
  await expectFocusVisible(page, paginationStatus)
  await expect(paginationStatus).toHaveAttribute('data-pagination-state', 'empty')
  await expectNoNewRequests(page, apiRequests, apiBeforeEmptyJump)
  await page.keyboard.press('Tab')
  await expect(jumpHeader).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(jumpPagination).toBeFocused()
  await page.keyboard.press('Tab')
  await expect(jumpFirst).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(jumpFirst).toBeFocused()
  await expectFocusVisible(page, jumpFirst)
  await expect(page.locator('.xref-ref-row')).toHaveCount(0)
  await expectNoNewRequests(page, apiRequests, apiBeforeEmptyJump)

  // 20-row initial page: exact oracle has 20 complete terminal rows; bounded
  // <=8-action pagination/first-row access, 1-action return from first row.
  await tabTo(page, '.xref-refs-path-input', { shift: true, max: 5 })
  await page.keyboard.press('Control+A')
  await page.keyboard.type('src/twenty.c')
  await page.keyboard.press('Enter')
  await expect(page.locator('.xref-refs-body .loading')).toHaveCount(0)
  await expect(page.locator('.xref-ref-row')).toHaveCount(20)
  const twentyOracle = await fetchExactOracle(serverB!, genB, symbolB, 'src/twenty.c', 'ctx-a')
  expect(twentyOracle.pages).toHaveLength(1)
  expect(twentyOracle.references).toHaveLength(20)
  expect(await renderedRefPoints(page)).toEqual(expectedRefPoints(twentyOracle.references))
  await expect(page.locator('.xref-refs-more')).toHaveCount(0)
  await expect(paginationStatus).toHaveAttribute('data-pagination-state', 'terminal')
  await expect(page.locator('.xref-refs-partial-note')).toHaveCount(0)
  await tabTo(page, '.xref-refs-origin-select', { shift: true, max: 5 })
  const apiBeforeTwentyJump = apiRequests.length
  actions = []
  for (let i = 0; i < 8; i += 1) {
    if (await page.evaluate(() => document.activeElement?.matches('.xref-refs-jump-pagination') ?? false)) break
    await act('Tab')
  }
  await expect(jumpPagination).toBeFocused()
  await act('Enter')
  await expect(paginationStatus).toBeFocused()
  await expectFocusVisible(page, paginationStatus)
  expect(actions.length).toBeLessThanOrEqual(8)
  await expectNoNewRequests(page, apiRequests, apiBeforeTwentyJump)
  await page.keyboard.press('Tab')
  await expect(jumpHeader).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(jumpPagination).toBeFocused()
  await tabTo(page, '.xref-refs-origin-select', { shift: true, max: 8 })
  actions = []
  for (let i = 0; i < 8; i += 1) {
    if (await page.evaluate(() => document.activeElement?.matches('.xref-refs-jump-first') ?? false)) break
    await act('Tab')
  }
  await expect(jumpFirst).toBeFocused()
  await act('Enter')
  await expect(page.locator('.xref-ref-row .xref-ref').first()).toBeFocused()
  await expectFocusVisible(page, page.locator('.xref-ref-row .xref-ref').first())
  expect(actions.length).toBeLessThanOrEqual(8)
  await expectNoNewRequests(page, apiRequests, apiBeforeTwentyJump)
  await page.keyboard.press('Shift+Tab')
  await expect(jumpFirst).toBeFocused()
  await expectFocusVisible(page, jumpFirst)

  // Preview open/close negative control while using jump controls: preview
  // stays open across focus-only jumps (zero extra HTTP), Close is reachable
  // by bounded keyboard path and returns focus to the connected Preview entry.
  await page.keyboard.press('Enter')
  const firstRow = page.locator('.xref-ref-row .xref-ref').first()
  await expect(firstRow).toBeFocused()
  await page.keyboard.press('Tab')
  const previewEntry = page.getByRole('button', {
    name: 'Preview source at src/twenty.c line 1 in pinned snapshot',
  })
  await expect(previewEntry).toBeFocused()
  await expectFocusVisible(page, previewEntry)
  const fileRequestsBeforePreview = fileRequests().length
  await page.keyboard.press('Enter')
  const previewRegion = page.getByRole('region', { name: 'Reference source preview' })
  await expect(previewRegion).toBeVisible()
  await expect.poll(() => fileRequests().length).toBe(fileRequestsBeforePreview + 1)
  const closePreview = page.getByRole('button', { name: 'Close reference preview' })
  await expect(closePreview).toBeFocused()
  const apiBeforePreviewJumps = apiRequests.length
  await page.keyboard.press('Shift+Tab')
  await expect(jumpHeader).toBeFocused()
  await expectFocusVisible(page, jumpHeader)
  await page.keyboard.press('Enter')
  await expect(jumpPagination).toBeFocused()
  await page.keyboard.press('Tab')
  await expect(jumpFirst).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(firstRow).toBeFocused()
  await expect(previewRegion).toBeVisible()
  await expectNoNewRequests(page, apiRequests, apiBeforePreviewJumps)
  await page.keyboard.press('Shift+Tab')
  await expect(jumpFirst).toBeFocused()
  await page.keyboard.press('Shift+Tab')
  await expect(jumpPagination).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(paginationStatus).toBeFocused()
  await page.keyboard.press('Tab')
  await expect(jumpHeader).toBeFocused()
  await page.keyboard.press('Tab')
  await expect(closePreview).toBeFocused()
  await expectFocusVisible(page, closePreview)
  await expectNoNewRequests(page, apiRequests, apiBeforePreviewJumps)
  await page.keyboard.press('Enter')
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await expect(previewEntry).toBeFocused()
  await expectFocusVisible(page, previewEntry)
  await expect(page.locator('.xref-ref-row')).toHaveCount(20)
  await expectNoNewRequests(page, apiRequests, apiBeforePreviewJumps)

  // Switch origin while a real cursor response is in flight; the delayed old
  // response must not revive old rows/status or steal focus from the new view.
  await tabTo(page, '.xref-refs-path-input', { shift: true, max: 10 })
  await expect(pathInput).toHaveValue('src/twenty.c')
  await page.keyboard.press('Control+A')
  await page.keyboard.type('src/many.c')
  await page.keyboard.press('Enter')
  await expect(page.locator('.xref-refs-body .loading')).toHaveCount(0)
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await expect(paginationStatus).toHaveAttribute('data-pagination-state', 'more')
  await page.keyboard.press('Tab')
  await expect(page.locator('.xref-refs-path-apply')).toBeFocused()
  await page.keyboard.press('Tab')
  await page.keyboard.press('Tab')
  await expect(jumpPagination).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(more).toBeFocused()
  const lateGate = makeGate()
  let lateHeld = false
  let resolveLateDone!: () => void
  const lateDone = new Promise<void>((resolve) => {
    resolveLateDone = resolve
  })
  const lateRoute = async (route: Route) => {
    const url = new URL(route.request().url())
    if (
      !lateHeld &&
      url.pathname.endsWith('/api/v1/refs') &&
      url.searchParams.get('cursor') != null &&
      url.searchParams.get('exact_path') === 'src/many.c' &&
      url.searchParams.get('origin') === 'ctx-a'
    ) {
      lateHeld = true
      lateGate.markStarted()
      await lateGate.promise
      const response = await route.fetch()
      await route.fulfill({ response })
      resolveLateDone()
      return
    }
    await route.continue()
  }
  await page.route('**/api/v1/refs**', lateRoute)
  const refsBeforeLateStart = refsRequests().length
  await page.keyboard.press('Enter')
  await lateGate.started
  await expect(page.getByRole('button', { name: 'Loading…' })).toBeFocused()
  await expect(paginationStatus).toHaveAttribute('data-pagination-state', 'loading')
  await page.keyboard.press('Tab')
  await expect(jumpHeader).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(jumpPagination).toBeFocused()
  await tabTo(page, '.xref-refs-origin-select', { shift: true, max: 8 })
  await expect(originSelect).toBeFocused()
  await page.keyboard.press('ArrowDown')
  await expect(originSelect).toHaveValue('ctx-b')
  await page.keyboard.press('Tab')
  await expect(applyOrigin).toBeFocused()
  const refsBeforeOriginB = refsRequests().length
  await page.keyboard.press('Enter')
  await expect(page.locator('.xref-refs')).toHaveAttribute('data-filter-mode', 'origin_exact_path')
  await expect(originSelect).toHaveValue('ctx-b')
  await expect(page.locator('.xref-refs-body .loading')).toHaveCount(0)
  expect(refsRequests().length).toBe(refsBeforeOriginB + 1)
  const originBReq = refsRequests().at(-1)!
  expect(originBReq.searchParams.get('snapshot_id')).toBe(genB)
  expect(originBReq.searchParams.get('exact_path')).toBe('src/many.c')
  expect(originBReq.searchParams.get('origin')).toBe('ctx-b')
  expect(originBReq.searchParams.get('cursor')).toBeNull()
  const originBOracle = await fetchExactOracle(serverB!, genB, symbolB, 'src/many.c', 'ctx-b')
  expect(originBOracle.references).toHaveLength(205)
  expect(originBOracle.pages[0].references).toHaveLength(200)
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await expect(page.locator('.xref-refs-more')).toBeVisible()
  await expect(paginationStatus).toHaveAttribute('data-pagination-state', 'more')
  await expect(paginationStatus).toContainText('more references available')
  expect(await renderedRefPoints(page)).toEqual(
    expectedRefPoints(originBOracle.pages[0].references),
  )
  await expect(applyOrigin).toBeFocused()
  await expectFocusVisible(page, applyOrigin)
  lateGate.release()
  await lateDone
  await page.waitForTimeout(150)
  await page.unroute('**/api/v1/refs**', lateRoute)
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await expect(page.locator('.xref-refs-more')).toBeVisible()
  await expect(page.locator('.xref-refs')).toHaveAttribute('data-filter-mode', 'origin_exact_path')
  await expect(originSelect).toHaveValue('ctx-b')
  await expect(paginationStatus).toHaveAttribute('data-pagination-state', 'more')
  await expect(paginationStatus).toContainText('more references available')
  expect(await renderedRefPoints(page)).toEqual(
    expectedRefPoints(originBOracle.pages[0].references),
  )
  await expect(applyOrigin).toBeFocused()
  await expectFocusVisible(page, applyOrigin)
  await expect(await page.evaluate(() => document.activeElement === document.body)).toBe(false)
  const lateRequests = refsRequests().slice(refsBeforeLateStart)
  expect(lateRequests).toHaveLength(2)
  const delayedOldReq = lateRequests[0]
  expect(delayedOldReq.searchParams.get('snapshot_id')).toBe(genB)
  expect(delayedOldReq.searchParams.get('origin')).toBe('ctx-a')
  expect(delayedOldReq.searchParams.get('exact_path')).toBe('src/many.c')
  expect(delayedOldReq.searchParams.get('cursor')).toBe(manyOracle.pages[0].next_cursor)
  expect(delayedOldReq.searchParams.get('offset')).toBeNull()
  expect(lateRequests[1].searchParams.get('origin')).toBe('ctx-b')
  expect(lateRequests[1].searchParams.get('cursor')).toBeNull()
  expect(await page.locator('.cm-content').textContent()).toBe(editorTextBefore)
})

test('protocol pagination errors hand off keyboard focus and incomplete legacy zero rows are never mislabeled empty', async ({ page }) => {
  const apiRequests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.includes('/api/v1/')) apiRequests.push(url)
  })
  const refsRequests = () => apiRequests.filter((url) => url.pathname.endsWith('/api/v1/refs'))
  const more = page.getByRole('button', { name: 'Load more references' })
  const paginationStatus = page.locator('.xref-refs-pagination-status')
  const jumpPagination = page.getByRole('button', { name: 'Jump to references pagination control' })
  const jumpHeader = page.getByRole('button', { name: 'Back to references header' })
  const entryUrl = `${serverB!.url}/?path=src/defs.c&line=2&char=5&snapshot_id=${encodeURIComponent(genB)}`
  const manyOracle = await fetchExactOracle(serverB!, genB, symbolB, 'src/many.c', 'ctx-a')
  expect(manyOracle.pages).toHaveLength(2)
  expect(manyOracle.pages[0].references).toHaveLength(200)

  async function openManyRefs() {
    await page.goto(entryUrl)
    await expect(page.locator('#filebar')).toContainText('src/defs.c')
    await expect(page.locator('.xref-ref-row').first()).toBeVisible()
    await tabFromBodyTo(page, '.xref-refs-origin-select')
    await page.keyboard.press('ArrowDown')
    await page.keyboard.press('Tab')
    await page.keyboard.press('Enter')
    await expect(page.locator('.xref-refs')).toHaveAttribute('data-filter-mode', 'origin')
    await expect(page.locator('.xref-refs-body .loading')).toHaveCount(0)
    await page.keyboard.press('Tab')
    const pathInput = page.getByRole('textbox', { name: 'Exact reference file path' })
    await expect(pathInput).toBeFocused()
    await page.keyboard.type('src/many.c')
    await page.keyboard.press('Enter')
    await expect(page.locator('.xref-refs')).toHaveAttribute('data-filter-mode', 'origin_exact_path')
    await expect(page.locator('.xref-refs-body .loading')).toHaveCount(0)
    await expect(page.locator('.xref-ref-row')).toHaveCount(200)
    await expect(more).toHaveCount(1)
  }
  async function focusAndActivateLoadMore() {
    await page.keyboard.press('Tab')
    await expect(page.getByRole('button', { name: 'Apply exact reference path filter' })).toBeFocused()
    await page.keyboard.press('Tab')
    await expect(page.getByRole('button', { name: 'Clear exact reference path filter' })).toBeFocused()
    await page.keyboard.press('Tab')
    await expect(jumpPagination).toBeFocused()
    await page.keyboard.press('Enter')
    await expect(more).toBeFocused()
    await expectFocusVisible(page, more)
  }

  let protocolCase = 'duplicate_occurrence'
  let holdReached!: () => void
  let releaseHold!: () => void
  let holdStarted = new Promise<void>((resolve) => {
    holdReached = resolve
  })
  let holdGate = new Promise<void>((resolve) => {
    releaseHold = resolve
  })
  const protocolRoute = async (route: Route) => {
    const url = new URL(route.request().url())
    if (
      !url.pathname.endsWith('/api/v1/refs') ||
      url.searchParams.get('cursor') == null ||
      url.searchParams.get('exact_path') !== 'src/many.c'
    ) {
      await route.continue()
      return
    }
    const response = await route.fetch()
    const original = (await response.json()) as {
      references: RefLocation[]
      next_cursor?: string | null
      next_offset?: number | null
      terminal?: boolean
      complete: boolean
      exact_path?: string
      [key: string]: unknown
    }
    const modified = { ...original }
    if (protocolCase === 'duplicate_occurrence' || protocolCase === 'duplicate_moved') {
      modified.references = [manyOracle.pages[0].references[0], ...original.references]
    } else if (protocolCase === 'exact_path_mismatch') {
      modified.exact_path = 'src/many.c.mismatch'
    } else if (protocolCase === 'exact_terminal_invalid') {
      modified.terminal = false
    } else if (protocolCase === 'cursor_loop') {
      modified.complete = false
      modified.terminal = false
      modified.next_cursor = url.searchParams.get('cursor')
    } else if (protocolCase === 'cursor_missing') {
      modified.complete = false
      modified.terminal = false
      modified.next_cursor = null
      modified.next_offset = null
    }
    if (protocolCase === 'duplicate_moved') {
      holdReached()
      await holdGate
    }
    await route.fulfill({ response, json: modified })
  }
  await page.route('**/api/v1/refs**', protocolRoute)

  const cases: Array<[string, string]> = [
    ['duplicate_occurrence', 'duplicate_occurrence'],
    ['exact_path_mismatch', 'exact_path_mismatch'],
    ['exact_terminal_invalid', 'exact_terminal_invalid'],
    ['cursor_loop', 'pagination_inconsistent'],
    ['cursor_missing', 'pagination_inconsistent'],
  ]
  for (const [mode, expectedCode] of cases) {
    protocolCase = mode
    await openManyRefs()
    await focusAndActivateLoadMore()
    const refsBefore = refsRequests().length
    await page.keyboard.press('Enter')
    const alert = page.locator('.xref-refs-error')
    await expect(alert).toBeVisible()
    await expect(alert).toHaveAttribute('role', 'alert')
    await expect(alert).toHaveAttribute('data-error-code', expectedCode)
    await expect(page.locator('.xref-ref-row')).toHaveCount(200)
    await expect(page.locator('.xref-refs-more')).toHaveCount(0)
    await expect(page.locator('.xref-refs-retry')).toHaveCount(0)
    await expect(paginationStatus).toHaveAttribute('data-pagination-state', 'error')
    await expect(paginationStatus).toContainText('no pagination retry available')
    await expect(paginationStatus).toBeFocused()
    await expectFocusVisible(page, paginationStatus)
    expect(await page.evaluate(() => document.activeElement === document.body)).toBe(false)
    expect(await page.locator('.xref-refs-pagination-status').ariaSnapshot()).toContain(
      'no pagination retry available',
    )
    const cursorRequests = refsRequests().slice(refsBefore)
    expect(cursorRequests).toHaveLength(1)
    const req = cursorRequests[0]
    expect(req.searchParams.get('snapshot_id')).toBe(genB)
    expect(req.searchParams.get('exact_path')).toBe('src/many.c')
    expect(req.searchParams.get('origin')).toBe('ctx-a')
    expect(req.searchParams.get('cursor')).toBe(manyOracle.pages[0].next_cursor)
    expect(req.searchParams.get('offset')).toBeNull()
  }

  // User-moved focus during an in-flight continuation is never stolen when a
  // protocol error removes the old pagination button.
  protocolCase = 'duplicate_moved'
  holdStarted = new Promise<void>((resolve) => {
    holdReached = resolve
  })
  holdGate = new Promise<void>((resolve) => {
    releaseHold = resolve
  })
  await openManyRefs()
  await focusAndActivateLoadMore()
  await page.keyboard.press('Enter')
  await holdStarted
  await expect(page.getByRole('button', { name: 'Loading…' })).toBeFocused()
  await page.keyboard.press('Tab')
  await expect(jumpHeader).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(jumpPagination).toBeFocused()
  releaseHold()
  await expect(page.locator('.xref-refs-error')).toBeVisible()
  await expect(page.locator('.xref-refs-error')).toHaveAttribute('data-error-code', 'duplicate_occurrence')
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await expect(jumpPagination).toBeFocused()
  await expectFocusVisible(page, jumpPagination)
  await expect(paginationStatus).toHaveAttribute('data-pagination-state', 'error')
  await expect(await page.evaluate(() => document.activeElement === document.body)).toBe(false)
  await page.unroute('**/api/v1/refs**', protocolRoute)

  // Legacy origin first page with 0 rows, complete=false and no continuation
  // (existing accepted partial legacy boundary) must be explicit "limit" /
  // no-continuation, never "empty"/"no references returned"; exact mode missing
  // cursor above remains a protocol error.
  let legacyHeld = false
  const legacyRoute = async (route: Route) => {
    const url = new URL(route.request().url())
    if (
      !legacyHeld &&
      url.pathname.endsWith('/api/v1/refs') &&
      url.searchParams.get('origin') === 'ctx-b' &&
      url.searchParams.get('exact_path') === null &&
      url.searchParams.get('offset') === '0'
    ) {
      legacyHeld = true
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          snapshot_id: genB,
          requested_symbol_id: symbolB,
          origin: 'ctx-b',
          limit: 200,
          references: [],
          next_offset: null,
          next_cursor: null,
          complete: false,
          evidence_budget_reached: true,
          evidence_complete: false,
          partial_reason: 'evidence budget reached',
        }),
      })
      return
    }
    await route.continue()
  }
  await page.route('**/api/v1/refs**', legacyRoute)
  await page.goto(entryUrl)
  await expect(page.locator('.xref-ref-row').first()).toBeVisible()
  await tabFromBodyTo(page, '.xref-refs-origin-select')
  const originSelect = page.getByRole('combobox', { name: 'Reference origin filter' })
  await page.keyboard.press('ArrowDown')
  await page.keyboard.press('ArrowDown')
  await expect(originSelect).toHaveValue('ctx-b')
  await page.keyboard.press('Tab')
  const applyOrigin = page.getByRole('button', { name: 'Apply reference origin filter' })
  await expect(applyOrigin).toBeFocused()
  const apiBeforeLegacy = apiRequests.length
  await page.keyboard.press('Enter')
  const legacyEmpty = page.locator('.xref-refs-partial-empty')
  await expect(legacyEmpty).toBeVisible()
  await expect(legacyEmpty).toContainText('incomplete, not a complete empty result')
  await expect(page.locator('.xref-ref-row')).toHaveCount(0)
  await expect(paginationStatus).toHaveAttribute('data-pagination-state', 'limit')
  await expect(paginationStatus).toContainText('reference limit reached')
  await expect(paginationStatus).not.toContainText('no references returned')
  expect(refsRequests().filter((url) => url.searchParams.get('origin') === 'ctx-b')).toHaveLength(1)
  await expect(applyOrigin).toBeFocused()
  // Jump from actual filter area (apply origin -> path input -> apply path ->
  // jump pagination) focuses the visible limit/no-continuation status target.
  await page.keyboard.press('Tab')
  await page.keyboard.press('Tab')
  await page.keyboard.press('Tab')
  await expect(jumpPagination).toBeFocused()
  const apiBeforeJump = apiRequests.length
  await page.keyboard.press('Enter')
  await expect(paginationStatus).toBeFocused()
  await expectFocusVisible(page, paginationStatus)
  await expect(paginationStatus).toHaveAttribute('data-pagination-state', 'limit')
  await expect(paginationStatus).toContainText('reference limit reached')
  expect(apiRequests.length).toBe(apiBeforeJump)
  await page.keyboard.press('Tab')
  await expect(jumpHeader).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(jumpPagination).toBeFocused()
  expect(apiRequests.length).toBe(apiBeforeJump)
  expect(apiRequests.length).toBeGreaterThan(apiBeforeLegacy)
  await page.unroute('**/api/v1/refs**', legacyRoute)
})
