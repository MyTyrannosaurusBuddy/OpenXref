import { expect, test, type Page } from '@playwright/test'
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
  for (const candidate of candidates) {
    if (fs.existsSync(candidate)) return candidate
  }
  throw new Error(`xref binary not found; set XREF_BIN (tried ${candidates.join(', ')})`)
}

function runChecked(command: string, args: string[], cwd?: string) {
  const result = spawnSync(command, args, {
    cwd,
    encoding: 'utf8',
    timeout: 120_000,
    maxBuffer: 32 * 1024 * 1024,
  })
  if (result.status !== 0) {
    throw new Error(
      `${command} ${args.join(' ')} failed (${result.status}):\nstdout:\n${result.stdout}\nstderr:\n${result.stderr}`,
    )
  }
  return result.stdout.trim()
}

function git(repo: string, args: string[]): string {
  return runChecked('git', ['-C', repo, ...args])
}

function writeBytes(repo: string, rel: string, content: string | Buffer) {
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

interface Server {
  child: ChildProcess
  url: string
  port: number
  logs: () => string
}

async function startServer(
  binary: string,
  index: string,
  repo: string,
  snapshot: string,
  staticDir: string,
): Promise<Server> {
  const port = await freePort()
  let output = ''
  const args = [
    'serve',
    '-i',
    index,
    '--root',
    repo,
    '--snapshot',
    snapshot,
    '--static-dir',
    staticDir,
    '-p',
    String(port),
    '--bind',
    '127.0.0.1',
  ]
  const child = spawn(binary, args, { stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true })
  child.stdout?.on('data', (chunk) => {
    output += String(chunk)
  })
  child.stderr?.on('data', (chunk) => {
    output += String(chunk)
  })
  const url = `http://127.0.0.1:${port}`
  const deadline = Date.now() + 20_000
  for (;;) {
    if (child.exitCode != null) {
      throw new Error(`xref serve exited before healthy (${child.exitCode}):\n${output}`)
    }
    try {
      const response = await fetch(`${url}/api/v1/health`)
      if (response.ok) {
        const body = (await response.json()) as { ready?: boolean }
        if (body.ready === true) return { child, url, port, logs: () => output }
      }
    } catch {
      // Server not listening yet.
    }
    if (Date.now() > deadline) {
      child.kill()
      throw new Error(`xref serve did not become healthy:\n${output}`)
    }
    await new Promise((resolve) => setTimeout(resolve, 100))
  }
}

async function stopServer(server: Server | undefined) {
  const child = server?.child
  if (!child || child.exitCode != null) return
  child.kill()
  await new Promise<void>((resolve) => {
    const timer = setTimeout(() => {
      child.kill('SIGKILL')
      resolve()
    }, 3000)
    child.once('exit', () => {
      clearTimeout(timer)
      resolve()
    })
  })
}

function makeGate() {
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

interface Entry {
  line: number
  character: number
  end_line: number
  end_character: number
  byte_start: number
  byte_end: number
}

interface FindBody {
  snapshot_id: string
  path: string
  needle: string
  limit: number
  entries: Entry[]
  outcome: 'complete' | 'truncated' | 'budget_exhausted'
  work: {
    algorithm: string
    scan_budget_bytes: number
    bytes_read: number
    bytes_scanned: number
    files_read: number
    files_scanned: number
    matches_seen: number
    entries_returned: number
  }
}

interface FileBody {
  snapshot_id: string
  path: string
  lang: string | null
  encoding: string
  start_line: number
  end_line: number
  total_lines: number
  lines: string[]
}

const LIMIT = 20
const BUDGET = 8388608

function gitBlob(repo: string, commit: string, rel: string): Buffer {
  const result = spawnSync('git', ['-C', repo, 'show', `${commit}:${rel}`], {
    timeout: 30_000,
    maxBuffer: 64 * 1024 * 1024,
  })
  if (result.status !== 0) {
    throw new Error(`git show ${commit}:${rel} failed: ${String(result.stderr)}`)
  }
  return result.stdout
}

/**
 * Independent oracle: splits the raw Git blob only on LF (CR and bare CR are
 * ordinary characters), finds every overlapping literal byte match, and maps
 * each raw byte offset to a 0-based UTF-16 code-unit offset on the same line.
 */
function oracleFind(
  blob: Buffer,
  needle: string,
): { entries: Entry[]; outcome: 'complete' | 'truncated'; matchesSeen: number } {
  const needleBuf = Buffer.from(needle, 'utf8')
  const entries: Entry[] = []
  let matchesSeen = 0
  let line = 0
  let lineStart = 0
  while (lineStart <= blob.length) {
    const lf = blob.indexOf(0x0a, lineStart)
    const lineEnd = lf === -1 ? blob.length : lf
    const lineBuf = blob.subarray(lineStart, lineEnd)
    const lineText = lineBuf.toString('utf8')
    const byteToUtf16 = new Map<number, number>()
    let byteOffset = 0
    let utf16Offset = 0
    for (const codePoint of lineText) {
      byteToUtf16.set(byteOffset, utf16Offset)
      byteOffset += Buffer.byteLength(codePoint, 'utf8')
      utf16Offset += codePoint.length
    }
    byteToUtf16.set(byteOffset, utf16Offset)
    for (let p = 0; p + needleBuf.length <= lineBuf.length; p += 1) {
      if (!lineBuf.subarray(p, p + needleBuf.length).equals(needleBuf)) continue
      matchesSeen += 1
      if (entries.length < LIMIT) {
        const character = byteToUtf16.get(p)
        if (character === undefined) throw new Error('oracle match is not on a UTF-8 boundary')
        entries.push({
          line,
          character,
          end_line: line,
          end_character: character + needle.length,
          byte_start: lineStart + p,
          byte_end: lineStart + p + needleBuf.length,
        })
      }
      if (matchesSeen === LIMIT + 1) {
        return { entries, outcome: 'truncated', matchesSeen }
      }
    }
    if (lf === -1) break
    lineStart = lf + 1
    line += 1
  }
  return { entries, outcome: 'complete', matchesSeen }
}

async function httpFind(
  server: Server,
  pin: string,
  rel: string,
  needle: string,
  suffix = '',
): Promise<{ status: number; body: any; rawUrl: string }> {
  const rawUrl =
    `${server.url}/api/v1/file/find?snapshot_id=${encodeURIComponent(pin)}` +
    `&path=${encodeURIComponent(rel)}&needle=${encodeURIComponent(needle)}${suffix}`
  const response = await fetch(rawUrl)
  let body: unknown = null
  try {
    body = await response.json()
  } catch {
    body = null
  }
  return { status: response.status, body, rawUrl }
}

async function assertHttpOracle(
  server: Server,
  pin: string,
  rel: string,
  needle: string,
  blob: Buffer,
): Promise<FindBody> {
  const { status, body, rawUrl } = await httpFind(server, pin, rel, needle)
  if (status !== 200) {
    throw new Error(`expected 200 from ${rawUrl}, got ${status}: ${JSON.stringify(body)}`)
  }
  const oracle = oracleFind(blob, needle)
  expect(Object.keys(body).sort()).toEqual([
    'entries',
    'limit',
    'needle',
    'outcome',
    'path',
    'snapshot_id',
    'work',
  ])
  expect(body.snapshot_id).toBe(pin)
  expect(body.path).toBe(rel)
  expect(body.needle).toBe(needle)
  expect(body.limit).toBe(LIMIT)
  expect(body.outcome).toBe(oracle.outcome)
  expect(body.entries).toEqual(oracle.entries)
  const work = body.work as FindBody['work']
  expect(Object.keys(work).sort()).toEqual([
    'algorithm',
    'bytes_read',
    'bytes_scanned',
    'entries_returned',
    'files_read',
    'files_scanned',
    'matches_seen',
    'scan_budget_bytes',
  ])
  expect(work.algorithm).toBe('content_pack_bytes_kmp_utf16_lines')
  expect(work.scan_budget_bytes).toBe(BUDGET)
  expect(work.files_read).toBe(1)
  expect(work.files_scanned).toBe(1)
  expect(work.entries_returned).toBe(oracle.entries.length)
  expect(work.matches_seen).toBe(oracle.matchesSeen)
  expect(work.bytes_scanned).toBeLessThanOrEqual(work.bytes_read)
  expect(work.bytes_read).toBeLessThanOrEqual(blob.length)
  if (oracle.outcome === 'complete') {
    expect(work.bytes_read).toBe(blob.length)
  }
  return body as FindBody
}

function trackRequests(page: Page) {
  const counts = {
    find: [] as string[],
    file: [] as string[],
    xref: [] as string[],
    search: [] as string[],
  }
  page.on('request', (request) => {
    if (request.method() !== 'GET') return
    const url = new URL(request.url())
    const p = url.pathname
    if (p.endsWith('/api/v1/file/find')) counts.find.push(request.url())
    else if (p.endsWith('/api/v1/file')) counts.file.push(request.url())
    else if (p.endsWith('/api/v1/xref')) counts.xref.push(request.url())
    else if (p.endsWith('/api/v1/search')) counts.search.push(request.url())
  })
  return counts
}

async function openFind(page: Page) {
  await expect(page.locator('.file-find-open')).toBeVisible()
  await page.locator('.file-find-open').click()
  await expect(page.locator('.file-find')).toBeVisible()
  await expect(page.locator('.file-find-input')).toBeFocused()
}

async function submitFind(page: Page, needle: string) {
  const input = page.locator('.file-find-input')
  await input.fill(needle)
  await input.press('Enter')
}

async function assertHitRows(
  page: Page,
  pin: string,
  rel: string,
  needle: string,
  expected: Entry[],
) {
  const rows = page.locator('.file-find-hit')
  await expect(rows).toHaveCount(expected.length)
  for (let i = 0; i < expected.length; i += 1) {
    const entry = expected[i]
    const row = rows.nth(i)
    await expect(row).toHaveAttribute('data-index', String(i))
    await expect(row).toHaveAttribute('data-snapshot-id', pin)
    await expect(row).toHaveAttribute('data-path', rel)
    await expect(row).toHaveAttribute('data-needle', needle)
    await expect(row).toHaveAttribute('data-line', String(entry.line))
    await expect(row).toHaveAttribute('data-character', String(entry.character))
    await expect(row).toHaveAttribute('data-end-line', String(entry.end_line))
    await expect(row).toHaveAttribute('data-end-character', String(entry.end_character))
    await expect(row).toHaveAttribute('data-byte-start', String(entry.byte_start))
    await expect(row).toHaveAttribute('data-byte-end', String(entry.byte_end))
  }
}

interface HighlightProbe {
  line0: number
  character: number
  endCharacter: number
  slice: string
  lineText: string
  docLines: number
  from: number
  to: number
  lineFrom: number
}

async function readHighlight(page: Page): Promise<HighlightProbe> {
  return page.evaluate(() => {
    const view = (
      window as unknown as {
        __xrefView: {
          state: {
            doc: {
              lineAt: (pos: number) => { number: number; text: string; from: number }
              line: (n: number) => { text: string }
              sliceString: (from: number, to: number) => string
              lines: number
            }
          }
          posAtDOM: (node: Node, offset?: number) => number
        }
      }
    ).__xrefView
    const match = document.querySelector('.file-find-match')
    if (!match) throw new Error('missing .file-find-match')
    const node = match.firstChild ?? match
    const pos = view.posAtDOM(node, 0)
    const lineInfo = view.state.doc.lineAt(pos)
    const text = match.textContent ?? ''
    const endPosition = pos + text.length
    return {
      line0: lineInfo.number - 1,
      character: pos - lineInfo.from,
      endCharacter: pos - lineInfo.from + text.length,
      slice: view.state.doc.sliceString(pos, endPosition),
      lineText: lineInfo.text,
      docLines: view.state.doc.lines,
      from: pos,
      to: endPosition,
      lineFrom: lineInfo.from,
    }
  })
}

async function verifySelectedHighlight(
  page: Page,
  index: number,
  entry: Entry,
  needle: string,
  windowStart: number,
) {
  const row = page.locator('.file-find-hit').nth(index)
  await expect(row).toHaveAttribute('aria-current', 'true')
  const match = page.locator('.file-find-match')
  await expect(match).toHaveCount(1)
  expect(await match.textContent()).toBe(needle)
  const probe = await readHighlight(page)
  expect(probe.line0 + windowStart).toBe(entry.line)
  expect(probe.character).toBe(entry.character)
  expect(probe.endCharacter).toBe(entry.end_character)
  expect(probe.slice).toBe(needle)
  expect(probe.from).toBe(probe.lineFrom + entry.character)
  expect(probe.to).toBe(probe.lineFrom + entry.end_character)
  return probe
}

async function clickHitAndVerify(
  page: Page,
  index: number,
  entry: Entry,
  needle: string,
  windowStart: number,
) {
  await page.locator('.file-find-hit').nth(index).click()
  return verifySelectedHighlight(page, index, entry, needle, windowStart)
}

const FILE_FIND_ROUTE = /\/api\/v1\/file\/find\?/
const FILE_WINDOW_ROUTE = /\/api\/v1\/file\?/

function raceCContent(): string {
  const lines: string[] = []
  for (let line = 0; line < 6000; line += 1) {
    if (line === 0) lines.push('int early_symbol(void) { return 1; }')
    else if (line === 5100) lines.push('int find_marker(void) { return 2; }')
    else if (line === 5700) lines.push('int later_symbol(void) { return 3; }')
    else lines.push(`/* pad line ${line} */`)
  }
  return lines.join('\n') + '\n'
}

function denseCContent(): string {
  const lines: string[] = []
  for (let line = 0; line < 100; line += 1) {
    lines.push(
      `int dense_symbol_${String(line).padStart(3, '0')}(void) { return ${line}; }`,
    )
  }
  return lines.join('\n') + '\n'
}

interface BoxRect {
  left: number
  top: number
  right: number
  bottom: number
  width: number
  height: number
}

interface FileFindLayout {
  viewer: BoxRect
  filebar: BoxRect
  find: BoxRect
  outline: BoxRect
  editor: BoxRect
  scroller: BoxRect
  outlinePosition: string
  overlap: boolean
  outlineList: { clientHeight: number; scrollHeight: number } | null
  findResults: { clientHeight: number; scrollHeight: number } | null
}

async function readFileFindLayout(page: Page): Promise<FileFindLayout> {
  return page.evaluate(() => {
    const rect = (selector: string): BoxRect => {
      const element = document.querySelector(selector)
      if (!element) throw new Error(`missing ${selector}`)
      const r = element.getBoundingClientRect()
      return {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
        width: r.width,
        height: r.height,
      }
    }
    const viewer = rect('#viewer')
    const filebar = rect('#filebar')
    const find = rect('#file-find')
    const outline = rect('#outline')
    const editor = rect('#editor')
    const scroller = rect('#editor .cm-scroller')
    const overlap = !(
      find.right <= outline.left ||
      outline.right <= find.left ||
      find.bottom <= outline.top ||
      outline.bottom <= find.top
    )
    const outlineEl = document.querySelector('#outline') as HTMLElement | null
    const resultsEl = document.querySelector('.file-find-results') as HTMLElement | null
    return {
      viewer,
      filebar,
      find,
      outline,
      editor,
      scroller,
      outlinePosition: getComputedStyle(document.querySelector('#outline') as HTMLElement).position,
      overlap,
      outlineList: outlineEl
        ? { clientHeight: outlineEl.clientHeight, scrollHeight: outlineEl.scrollHeight }
        : null,
      findResults: resultsEl
        ? { clientHeight: resultsEl.clientHeight, scrollHeight: resultsEl.scrollHeight }
        : null,
    }
  })
}

function expectUsableFindOutlineLayout(layout: FileFindLayout, label: string) {
  expect(layout.overlap, `${label}: Find/Outline overlap`).toBe(false)
  expect(layout.filebar.height, `${label}: filebar height`).toBeGreaterThanOrEqual(18)
  expect(layout.find.height, `${label}: Find height`).toBeGreaterThanOrEqual(140)
  expect(layout.outline.height, `${label}: Outline height`).toBeGreaterThanOrEqual(70)
  expect(layout.editor.height, `${label}: editor height`).toBeGreaterThanOrEqual(165)
  expect(layout.scroller.height, `${label}: scroller height`).toBeGreaterThanOrEqual(120)
  expect(layout.outline.bottom, `${label}: Outline bottom`).toBeLessThanOrEqual(
    layout.viewer.bottom + 1,
  )
  expect(layout.editor.bottom, `${label}: editor bottom`).toBeLessThanOrEqual(
    layout.viewer.bottom + 1,
  )
  expect(layout.find.top, `${label}: Find top`).toBeGreaterThanOrEqual(
    layout.filebar.bottom - 1,
  )
  expect(layout.outline.top, `${label}: Outline below Find`).toBeGreaterThanOrEqual(
    layout.find.bottom - 1,
  )
  expect(layout.outlineList?.scrollHeight ?? 0, `${label}: Outline list scrollable`).toBeGreaterThan(
    layout.outlineList?.clientHeight ?? 0,
  )
  expect(layout.findResults?.scrollHeight ?? 0, `${label}: Find results scrollable`).toBeGreaterThan(
    layout.findResults?.clientHeight ?? 0,
  )
}

async function assertHighlightVisibleInEditor(page: Page) {
  const probe = await page.evaluate(() => {
    const match = document.querySelector('.file-find-match')
    const scroller = document.querySelector('#editor .cm-scroller') as HTMLElement | null
    const editor = document.querySelector('#editor') as HTMLElement | null
    if (!match || !scroller || !editor) return null
    const mr = match.getBoundingClientRect()
    const sr = scroller.getBoundingClientRect()
    const er = editor.getBoundingClientRect()
    const clipTop = Math.max(sr.top, er.top, 0)
    const clipBottom = Math.min(sr.bottom, er.bottom, window.innerHeight)
    const clipLeft = Math.max(sr.left, er.left, 0)
    const clipRight = Math.min(sr.right, er.right, window.innerWidth)
    const visibleRect = {
      top: Math.max(mr.top, clipTop),
      bottom: Math.min(mr.bottom, clipBottom),
      left: Math.max(mr.left, clipLeft),
      right: Math.min(mr.right, clipRight),
    }
    const visible =
      mr.height > 0 &&
      mr.width > 0 &&
      mr.top >= clipTop - 1 &&
      mr.bottom <= clipBottom + 1 &&
      mr.left >= clipLeft - 1 &&
      mr.right <= clipRight + 1 &&
      visibleRect.bottom - visibleRect.top >= mr.height - 1 &&
      visibleRect.right - visibleRect.left >= mr.width - 1
    const visibleLines = Array.from(document.querySelectorAll('.cm-line')).filter((line) => {
      const r = line.getBoundingClientRect()
      return (
        r.height > 0 &&
        r.bottom > sr.top + 1 &&
        r.top < sr.bottom - 1 &&
        r.bottom > er.top &&
        r.top < er.bottom
      )
    }).length
    const hit = document.elementFromPoint(
      (visibleRect.left + visibleRect.right) / 2,
      (visibleRect.top + visibleRect.bottom) / 2,
    )
    return {
      text: match.textContent,
      visible,
      matchRect: {
        top: mr.top,
        bottom: mr.bottom,
        left: mr.left,
        right: mr.right,
        width: mr.width,
        height: mr.height,
      },
      scrollerRect: {
        top: sr.top,
        bottom: sr.bottom,
        left: sr.left,
        right: sr.right,
        height: sr.height,
      },
      editorHeight: er.height,
      scrollerHeight: sr.height,
      visibleLines,
      topElementClass:
        hit instanceof HTMLElement
          ? hit.className
          : hit
            ? hit.parentElement?.className ?? ''
            : '',
      topIsMatch:
        hit !== null &&
        (hit === match ||
          match.contains(hit) ||
          (hit instanceof HTMLElement && hit.closest('.file-find-match') !== null)),
    }
  })
  expect(probe, 'highlight probe').not.toBeNull()
  expect(probe!.text).toBe('dense_symbol_')
  expect(probe!.visible, JSON.stringify(probe)).toBe(true)
  expect(probe!.scrollerHeight).toBeGreaterThanOrEqual(120)
  expect(probe!.visibleLines).toBeGreaterThanOrEqual(5)
  expect(probe!.topIsMatch, JSON.stringify(probe)).toBe(true)
  return probe!
}

async function openOutlinePanel(page: Page) {
  const details = page.locator('#outline')
  await expect(details).toBeVisible()
  if (!(await details.evaluate((el) => (el as HTMLDetailsElement).open))) {
    await page.locator('#outline summary').click()
  }
  expect(
    await details.evaluate((el) => (el as HTMLDetailsElement).open),
  ).toBe(true)
  await expect(page.locator('.outline-row').first()).toBeVisible()
}

async function activateOutlineSymbol(
  page: Page,
  name: string,
  mode: 'click' | 'keyboard',
) {
  const row = page.locator('.outline-row').filter({ hasText: name }).first()
  await expect(row).toBeVisible()
  await row.scrollIntoViewIfNeeded()
  if (mode === 'keyboard') {
    await row.focus()
    await expect(row).toBeFocused()
    await page.keyboard.press('Enter')
  } else {
    await row.click()
  }
}

async function assertNoFindOutlineOverlap(page: Page, outlineSymbol: string) {
  const findBox = await page.locator('#file-find').boundingBox()
  const outlineBox = await page.locator('#outline').boundingBox()
  expect(findBox, 'Find panel box').not.toBeNull()
  expect(outlineBox, 'Outline box').not.toBeNull()
  const overlaps = !(
    findBox!.x + findBox!.width <= outlineBox!.x + 1 ||
    outlineBox!.x + outlineBox!.width <= findBox!.x + 1 ||
    findBox!.y + findBox!.height <= outlineBox!.y + 1 ||
    outlineBox!.y + outlineBox!.height <= findBox!.y + 1
  )
  expect(overlaps, 'Find panel and Outline must not overlap').toBe(false)
  const probe = await page.evaluate((symbol) => {
    const centerHit = (element: Element | null | undefined) => {
      if (!element) return null
      const rect = element.getBoundingClientRect()
      const hit = document.elementFromPoint(
        rect.left + rect.width / 2,
        rect.top + rect.height / 2,
      )
      return hit
        ? {
            inside: element.contains(hit),
            hitClass: (hit as HTMLElement).className,
            hitTag: hit.tagName,
            hitId: hit.id,
          }
        : null
    }
    const row = [...document.querySelectorAll<HTMLElement>('.outline-row')].find(
      (element) => (element.textContent ?? '').includes(symbol),
    )
    return {
      row: centerHit(row),
      close: centerHit(document.querySelector('.file-find-close')),
      submit: centerHit(document.querySelector('.file-find-submit')),
      input: centerHit(document.querySelector('.file-find-input')),
      hit: centerHit(document.querySelector('.file-find-hit')),
    }
  }, outlineSymbol)
  expect(probe.row?.inside, JSON.stringify(probe)).toBe(true)
  expect(probe.close?.inside, JSON.stringify(probe)).toBe(true)
  expect(probe.submit?.inside, JSON.stringify(probe)).toBe(true)
  expect(probe.input?.inside, JSON.stringify(probe)).toBe(true)
  expect(probe.hit?.inside, JSON.stringify(probe)).toBe(true)
}

function makeFixture(): { root: string; repo: string; index: string } {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-file-find-ui-'))
  const repo = path.join(root, 'repo')
  const index = path.join(root, 'index')
  fs.mkdirSync(repo, { recursive: true })
  git(repo, ['init', '-q'])
  git(repo, ['config', 'user.name', 'File Find Real UI'])
  git(repo, ['config', 'user.email', 'file-find-real@example.test'])
  git(repo, ['config', 'core.autocrlf', 'false'])
  git(repo, ['config', 'commit.gpgsign', 'false'])
  writeBytes(repo, 'src/eol.c', Buffer.from('A\r😀中hit\r\r\nhit\r\n', 'utf8'))
  writeBytes(repo, 'src/overlap.c', Buffer.from('aaaa\nababa\n', 'utf8'))
  writeBytes(
    repo,
    'src/unicode.c',
    Buffer.from(
      'caf\u00e9 literal %+ space  end\ncafe\u0301 literal %+ space  end\n中文 空格 + % 路径\n',
      'utf8',
    ),
  )
  writeBytes(repo, 'src/trim.c', Buffer.from(' needle \nneedle\nNeedle\n', 'utf8'))
  writeBytes(repo, 'src/many.txt', Buffer.from('m '.repeat(250) + '\n', 'utf8'))
  const longLines: string[] = []
  for (let line = 0; line < 5200; line += 1) {
    if (line === 0) longLines.push('begin long_marker start')
    else if (line === 100) longLines.push('early long_marker early')
    else if (line === 2500) longLines.push('mid long_marker mid')
    else if (line === 5100) longLines.push('late long_marker target')
    else if (line === 5199) longLines.push('last long_marker end')
    else longLines.push(`padding line without the pattern ${line}`)
  }
  writeBytes(repo, 'src/long.txt', Buffer.from(longLines.join('\n') + '\n', 'utf8'))
  writeBytes(repo, 'src/gen.txt', Buffer.from('alpha generation_a_token beta\n', 'utf8'))
  writeBytes(repo, 'src/shared.txt', Buffer.from('shared_token line\n', 'utf8'))
  writeBytes(repo, 'src/中文 空格+%_ path.c', Buffer.from('path_special needle\n', 'utf8'))
  writeBytes(repo, 'src/skip_binary.bin', Buffer.from('abc\0def\n', 'utf8'))
  writeBytes(repo, 'src/race.c', Buffer.from(raceCContent(), 'utf8'))
  writeBytes(repo, 'src/dense.c', Buffer.from(denseCContent(), 'utf8'))
  commitAll(repo, 'generation A')
  return { root, repo, index }
}

let fixtureRoot = ''
let repo = ''
let index = ''
let staticDir = ''
let commitA = ''
let commitB = ''
let genA = ''
let genB = ''
let serverA: Server | undefined
let serverB: Server | undefined
let binary = ''

test.describe.configure({ mode: 'serial' })

test.beforeAll(async () => {
  binary = binaryPath()
  staticDir = path.join(repoRoot(), 'web', 'dist')
  if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
    throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
  }
  const fixture = makeFixture()
  fixtureRoot = fixture.root
  repo = fixture.repo
  index = fixture.index
  commitA = git(repo, ['rev-parse', 'HEAD'])
  runChecked(binary, ['index', repo, '-o', index])
  genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

  writeBytes(repo, 'src/gen.txt', Buffer.from('alpha generation_b_token beta\n', 'utf8'))
  fs.rmSync(path.join(repo, 'src/overlap.c'))
  writeBytes(repo, 'src/only_b.txt', Buffer.from('fresh generation_b_only file\n', 'utf8'))
  commitAll(repo, 'generation B')
  commitB = git(repo, ['rev-parse', 'HEAD'])
  runChecked(binary, ['index', repo, '-o', index])
  genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
  expect(commitA).not.toBe(commitB)
  expect(genA).not.toBe(genB)

  // Dirty worktree after the fixed B capture must never enter any pinned view.
  writeBytes(repo, 'src/gen.txt', Buffer.from('dirty_live_only\n', 'utf8'))
  writeBytes(repo, 'src/dirty_untracked.txt', Buffer.from('dirty_live_only\n', 'utf8'))

  serverA = await startServer(binary, index, repo, genA, staticDir)
  serverB = await startServer(binary, index, repo, genB, staticDir)
})

test.afterAll(async () => {
  await stopServer(serverB)
  await stopServer(serverA)
  if (fixtureRoot) fs.rmSync(fixtureRoot, { recursive: true, force: true })
})

test('real eol/overlap/unicode/literal needles match git blob + real HTTP and highlight exact renderer coordinates', async ({
  page,
}) => {
  const eolBlob = gitBlob(repo, commitA, 'src/eol.c')
  const overlapBlob = gitBlob(repo, commitA, 'src/overlap.c')
  const unicodeBlob = gitBlob(repo, commitA, 'src/unicode.c')
  const trimBlob = gitBlob(repo, commitA, 'src/trim.c')
  const pathBlob = gitBlob(repo, commitA, 'src/中文 空格+%_ path.c')

  const eolHit = await assertHttpOracle(serverA!, genA, 'src/eol.c', 'hit', eolBlob)
  expect(eolHit.entries).toHaveLength(2)
  expect(eolHit.entries[0]).toEqual({
    line: 0,
    character: 5,
    end_line: 0,
    end_character: 8,
    byte_start: 9,
    byte_end: 12,
  })
  expect(eolHit.entries[1]).toEqual({
    line: 1,
    character: 0,
    end_line: 1,
    end_character: 3,
    byte_start: 15,
    byte_end: 18,
  })
  const eolCjk = await assertHttpOracle(serverA!, genA, 'src/eol.c', '中hit', eolBlob)
  expect(eolCjk.entries).toEqual([
    {
      line: 0,
      character: 4,
      end_line: 0,
      end_character: 8,
      byte_start: 6,
      byte_end: 12,
    },
  ])
  await assertHttpOracle(serverA!, genA, 'src/overlap.c', 'aa', overlapBlob)
  await assertHttpOracle(serverA!, genA, 'src/overlap.c', 'aba', overlapBlob)
  await assertHttpOracle(serverA!, genA, 'src/overlap.c', 'a', overlapBlob)
  await assertHttpOracle(serverA!, genA, 'src/unicode.c', 'caf\u00e9', unicodeBlob)
  await assertHttpOracle(serverA!, genA, 'src/unicode.c', 'cafe\u0301', unicodeBlob)
  await assertHttpOracle(serverA!, genA, 'src/unicode.c', '%+', unicodeBlob)
  await assertHttpOracle(serverA!, genA, 'src/unicode.c', '  end', unicodeBlob)
  await assertHttpOracle(serverA!, genA, 'src/unicode.c', '中文 空格', unicodeBlob)
  await assertHttpOracle(serverA!, genA, 'src/trim.c', 'needle', trimBlob)
  await assertHttpOracle(serverA!, genA, 'src/trim.c', ' needle ', trimBlob)
  await assertHttpOracle(serverA!, genA, 'src/trim.c', 'Needle', trimBlob)
  await assertHttpOracle(serverA!, genA, 'src/中文 空格+%_ path.c', 'path_special', pathBlob)

  const counts = trackRequests(page)
  await page.goto(`${serverA!.url}/?path=${encodeURIComponent('src/eol.c')}`)
  await expect(page.locator('#filebar')).toContainText('eol.c')
  await expect(page.locator('#filebar')).toContainText('lines 1–3 of 3')
  const docBefore = await page.evaluate(() => {
    const view = (
      window as unknown as {
        __xrefView: {
          state: { doc: { line: (n: number) => { text: string }; lines: number } }
        }
      }
    ).__xrefView
    return {
      lines: view.state.doc.lines,
      line1: view.state.doc.line(1).text,
      line2: view.state.doc.line(2).text,
      line3: view.state.doc.line(3).text,
    }
  })
  // CRLF trailing CRs are removed by the existing viewer contract; the bare
  // CR inside line 1 and emoji/CJK stay real characters, and lineSeparator LF
  // keeps the bare CR from splitting the CodeMirror line.
  expect(docBefore).toEqual({
    lines: 3,
    line1: 'A\r😀中hit',
    line2: 'hit',
    line3: '',
  })
  const baselineFile = counts.file.length
  const baselineXref = counts.xref.length
  const baselineFind = counts.find.length
  const urlBefore = page.url()
  const historyBefore = await page.evaluate(() => history.length)

  await openFind(page)
  expect(counts.find.length).toBe(baselineFind)
  expect(counts.file.length).toBe(baselineFile)
  expect(counts.xref.length).toBe(baselineXref)

  await submitFind(page, 'hit')
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'complete')
  await expect(page.locator('.file-find-outcome')).toContainText('complete · 2 matches returned')
  await assertHitRows(page, genA, 'src/eol.c', 'hit', eolHit.entries)
  expect(counts.find.length).toBe(baselineFind + 1)
  const findUrl = new URL(counts.find[counts.find.length - 1])
  expect(findUrl.pathname).toBe('/api/v1/file/find')
  expect([...findUrl.searchParams.keys()].sort()).toEqual(['needle', 'path', 'snapshot_id'])
  expect(findUrl.searchParams.get('snapshot_id')).toBe(genA)
  expect(findUrl.searchParams.get('path')).toBe('src/eol.c')
  expect(findUrl.searchParams.get('needle')).toBe('hit')
  expect(counts.find[counts.find.length - 1]).toContain('needle=hit')
  expect(counts.find[counts.find.length - 1]).not.toMatch(/limit=|budget=|cursor=/)
  expect(counts.file.length).toBe(baselineFile)
  expect(counts.xref.length).toBe(baselineXref)
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)

  const probe0 = await clickHitAndVerify(page, 0, eolHit.entries[0], 'hit', 0)
  expect(probe0.lineText).toBe('A\r😀中hit')
  expect(probe0.docLines).toBe(3)
  expect(await page.evaluate(() => document.activeElement?.className ?? '')).toContain(
    'file-find-hit',
  )
  const probe1 = await clickHitAndVerify(page, 1, eolHit.entries[1], 'hit', 0)
  expect(probe1.lineText).toBe('hit')
  expect(counts.file.length).toBe(baselineFile)
  expect(counts.xref.length).toBe(baselineXref)
  expect(counts.find.length).toBe(baselineFind + 1)
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)

  await submitFind(page, '中hit')
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'complete')
  await assertHitRows(page, genA, 'src/eol.c', '中hit', eolCjk.entries)
  expect(counts.find.length).toBe(baselineFind + 2)
  const cjkUrl = counts.find[counts.find.length - 1]
  expect(cjkUrl).toContain('needle=%E4%B8%ADhit')
  expect(cjkUrl).not.toContain('needle=%25E4')
  const cjkProbe = await clickHitAndVerify(page, 0, eolCjk.entries[0], '中hit', 0)
  expect(cjkProbe.lineText).toBe('A\r😀中hit')
  expect(cjkProbe.character).toBe(4)
  expect(cjkProbe.endCharacter).toBe(8)
  expect(counts.file.length).toBe(baselineFile)
  expect(counts.xref.length).toBe(baselineXref)

  // Escape closes the panel and returns focus to the Find entry.
  await page.keyboard.press('Escape')
  await expect(page.locator('#file-find')).toBeHidden()
  await expect(page.locator('.file-find-open')).toBeFocused()
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)

  // Overlapping matches: API/order/highlight all stay in raw byte_start order
  // without deduplicating overlapping `aa`/`aba` matches.
  await page.goto(`${serverA!.url}/?path=${encodeURIComponent('src/overlap.c')}`)
  await expect(page.locator('#filebar')).toContainText('overlap.c')
  const overlapCounts = trackRequests(page)
  const overlapBaselineFile = overlapCounts.file.length
  const overlapBaselineFind = overlapCounts.find.length
  await openFind(page)
  await submitFind(page, 'aa')
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'complete')
  const overlapAa = await assertHttpOracle(serverA!, genA, 'src/overlap.c', 'aa', overlapBlob)
  expect(overlapAa.entries.map((entry) => [entry.line, entry.character])).toEqual([
    [0, 0],
    [0, 1],
    [0, 2],
  ])
  await assertHitRows(page, genA, 'src/overlap.c', 'aa', overlapAa.entries)
  for (let i = 0; i < overlapAa.entries.length; i += 1) {
    await clickHitAndVerify(page, i, overlapAa.entries[i], 'aa', 0)
  }
  await expect(page.locator('.file-find-match')).toHaveCount(1)
  expect(overlapCounts.find.length).toBe(overlapBaselineFind + 1)
  expect(overlapCounts.file.length).toBe(overlapBaselineFile)
  expect(overlapCounts.xref.length).toBe(0)

  await submitFind(page, 'aba')
  const overlapAba = await assertHttpOracle(serverA!, genA, 'src/overlap.c', 'aba', overlapBlob)
  expect(overlapAba.entries.map((entry) => [entry.line, entry.character])).toEqual([
    [1, 0],
    [1, 2],
  ])
  await assertHitRows(page, genA, 'src/overlap.c', 'aba', overlapAba.entries)
  const abaProbe = await clickHitAndVerify(page, 1, overlapAba.entries[1], 'aba', 0)
  expect(abaProbe.lineText).toBe('ababa')
  expect(abaProbe.character).toBe(2)
  expect(overlapCounts.find.length).toBe(overlapBaselineFind + 2)
  expect(overlapCounts.file.length).toBe(overlapBaselineFile)
  expect(overlapCounts.xref.length).toBe(0)

  // Unicode literal / NFC vs NFD / literal %+/spaces/CJK: each literal is kept
  // byte-exact and encoded exactly once in the single Find request.
  await page.goto(`${serverA!.url}/?path=${encodeURIComponent('src/unicode.c')}`)
  await expect(page.locator('#filebar')).toContainText('unicode.c')
  const unicodeCounts = trackRequests(page)
  const unicodeFileBaseline = unicodeCounts.file.length
  await openFind(page)
  const unicodeCases: Array<{
    needle: string
    encoded: string
    line0: number
    lineText: string
    text: string
  }> = [
    {
      needle: 'caf\u00e9',
      encoded: 'caf%C3%A9',
      line0: 0,
      lineText: 'caf\u00e9 literal %+ space  end',
      text: 'caf\u00e9',
    },
    {
      needle: 'cafe\u0301',
      encoded: 'cafe%CC%81',
      line0: 1,
      lineText: 'cafe\u0301 literal %+ space  end',
      text: 'cafe\u0301',
    },
    {
      needle: '%+',
      encoded: '%25%2B',
      line0: 0,
      lineText: 'caf\u00e9 literal %+ space  end',
      text: '%+',
    },
    {
      needle: '中文 空格',
      encoded: '%E4%B8%AD%E6%96%87%20%E7%A9%BA%E6%A0%BC',
      line0: 2,
      lineText: '中文 空格 + % 路径',
      text: '中文 空格',
    },
  ]
  for (const item of unicodeCases) {
    const httpBody = await assertHttpOracle(serverA!, genA, 'src/unicode.c', item.needle, unicodeBlob)
    const findBefore = unicodeCounts.find.length
    await submitFind(page, item.needle)
    await expect(page.locator('.file-find-input')).toHaveValue(item.needle)
    await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'complete')
    await assertHitRows(page, genA, 'src/unicode.c', item.needle, httpBody.entries)
    expect(unicodeCounts.find.length).toBe(findBefore + 1)
    const raw = unicodeCounts.find[unicodeCounts.find.length - 1]
    expect(raw).toContain(`needle=${item.encoded}`)
    expect(raw).not.toContain('needle=%25' + item.encoded.slice(1))
    const firstLineEntry = httpBody.entries.find((entry) => entry.line === item.line0)
    expect(firstLineEntry).toBeDefined()
    const index = httpBody.entries.indexOf(firstLineEntry!)
    const probe = await clickHitAndVerify(page, index, firstLineEntry!, item.needle, 0)
    expect(probe.lineText).toBe(item.lineText)
    expect(probe.slice).toBe(item.text)
    expect(unicodeCounts.file.length).toBe(unicodeFileBaseline)
    expect(unicodeCounts.xref.length).toBe(0)
  }
  await submitFind(page, 'no_such_literal')
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'complete')
  await expect(page.locator('.file-find-outcome')).toContainText('complete · 0 matches returned')
  await expect(page.locator('.file-find-empty')).toBeVisible()
  await expect(page.locator('.file-find-hit')).toHaveCount(0)

  // Literal trim/case: `needle` does not match `Needle`; ` needle ` is kept
  // with its leading/trailing spaces.
  await page.goto(`${serverA!.url}/?path=${encodeURIComponent('src/trim.c')}`)
  await expect(page.locator('#filebar')).toContainText('trim.c')
  const trimCounts = trackRequests(page)
  const trimFileBaseline = trimCounts.file.length
  await openFind(page)
  const trimNeedle = await assertHttpOracle(serverA!, genA, 'src/trim.c', 'needle', trimBlob)
  await submitFind(page, 'needle')
  await assertHitRows(page, genA, 'src/trim.c', 'needle', trimNeedle.entries)
  await expect(page.locator('.file-find-hit')).toHaveCount(2)
  const trimSpaced = await assertHttpOracle(serverA!, genA, 'src/trim.c', ' needle ', trimBlob)
  await submitFind(page, ' needle ')
  await expect(page.locator('.file-find-input')).toHaveValue(' needle ')
  await expect(page.locator('.file-find-outcome')).toContainText('complete · 1 match returned')
  await assertHitRows(page, genA, 'src/trim.c', ' needle ', trimSpaced.entries)
  expect(trimCounts.find[trimCounts.find.length - 1]).toContain('needle=%20needle%20')
  const spacedProbe = await clickHitAndVerify(page, 0, trimSpaced.entries[0], ' needle ', 0)
  expect(spacedProbe.lineText).toBe(' needle ')
  expect(spacedProbe.character).toBe(0)
  expect(trimCounts.file.length).toBe(trimFileBaseline)
  const trimUpper = await assertHttpOracle(serverA!, genA, 'src/trim.c', 'Needle', trimBlob)
  await submitFind(page, 'Needle')
  await assertHitRows(page, genA, 'src/trim.c', 'Needle', trimUpper.entries)
  expect(trimCounts.file.length).toBe(trimFileBaseline)
  expect(trimCounts.xref.length).toBe(0)

  // Unicode/space/literal +% path is encoded once in both file and find URLs.
  const specialPath = 'src/中文 空格+%_ path.c'
  await page.goto(`${serverA!.url}/?path=${encodeURIComponent(specialPath)}`)
  await expect(page.locator('#filebar')).toContainText('path.c')
  const pathCounts = trackRequests(page)
  const pathFileBaseline = pathCounts.file.length
  await openFind(page)
  const specialBody = await assertHttpOracle(serverA!, genA, specialPath, 'path_special', pathBlob)
  await submitFind(page, 'path_special')
  await assertHitRows(page, genA, specialPath, 'path_special', specialBody.entries)
  expect(pathCounts.find.length).toBe(1)
  const specialUrl = new URL(pathCounts.find[0])
  expect(specialUrl.searchParams.get('path')).toBe(specialPath)
  expect(specialUrl.searchParams.get('needle')).toBe('path_special')
  expect(specialUrl.searchParams.get('snapshot_id')).toBe(genA)
  expect(pathCounts.find[0]).toContain(`path=${encodeURIComponent(specialPath)}`)
  expect(pathCounts.find[0]).not.toContain('%25E4')
  await clickHitAndVerify(page, 0, specialBody.entries[0], 'path_special', 0)
  expect(pathCounts.file.length).toBe(pathFileBaseline)
  expect(pathCounts.xref.length).toBe(0)
  expect(pathCounts.search.length).toBe(0)
})

test('real truncated + >5000-line target window navigation preserves find state and drops stale real responses', async ({
  page,
}) => {
  const manyBlob = gitBlob(repo, commitA, 'src/many.txt')
  const longBlob = gitBlob(repo, commitA, 'src/long.txt')
  const manyBody = await assertHttpOracle(serverA!, genA, 'src/many.txt', 'm', manyBlob)
  expect(manyBody.outcome).toBe('truncated')
  expect(manyBody.entries).toHaveLength(20)
  expect(manyBody.work.matches_seen).toBe(21)
  const longBody = await assertHttpOracle(serverA!, genA, 'src/long.txt', 'long_marker', longBlob)
  expect(longBody.outcome).toBe('complete')
  expect(longBody.entries.map((entry) => entry.line)).toEqual([0, 100, 2500, 5100, 5199])
  expect(longBody.entries[3]).toMatchObject({
    line: 5100,
    character: 5,
    end_line: 5100,
    end_character: 16,
  })

  const counts = trackRequests(page)
  await page.goto(`${serverA!.url}/?path=${encodeURIComponent('src/many.txt')}`)
  await expect(page.locator('#filebar')).toContainText('many.txt')
  await openFind(page)
  await submitFind(page, 'm')
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'truncated')
  await expect(page.locator('.file-find-outcome')).toContainText('truncated')
  await expect(page.locator('.file-find-outcome')).toContainText('first 20 matches returned')
  await expect(page.locator('.file-find-outcome')).toContainText('more matches exist')
  await expect(page.locator('.file-find-outcome')).toContainText('not all results')
  await expect(page.locator('.file-find-empty')).toHaveCount(0)
  await expect(page.locator('.file-find-hit')).toHaveCount(20)
  expect(await page.locator('.file-find').textContent()).not.toMatch(/load more/i)
  await assertHitRows(page, genA, 'src/many.txt', 'm', manyBody.entries)
  await clickHitAndVerify(page, 1, manyBody.entries[1], 'm', 0)
  expect(counts.find.length).toBe(1)
  expect(counts.file.length).toBe(1)

  // >5000 line file: initial bounded window is lines 1-5000; results cover
  // the whole pinned file (including line 5100/5199 outside the window).
  await page.goto(`${serverA!.url}/?path=${encodeURIComponent('src/long.txt')}`)
  await expect(page.locator('#filebar')).toContainText('lines 1–5000 of 5201')
  const longCounts = trackRequests(page)
  const longFileBaseline = longCounts.file.length
  const longFindBaseline = longCounts.find.length
  const longUrlBefore = page.url()
  const longHistoryBefore = await page.evaluate(() => history.length)
  await openFind(page)
  await submitFind(page, 'long_marker')
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'complete')
  await expect(page.locator('.file-find-outcome')).toContainText('complete · 5 matches returned')
  await assertHitRows(page, genA, 'src/long.txt', 'long_marker', longBody.entries)
  expect(longCounts.find.length).toBe(longFindBaseline + 1)
  expect(longCounts.file.length).toBe(longFileBaseline)

  // In-window results only decorate + scroll: no file/xref reads.
  const probe0 = await clickHitAndVerify(page, 0, longBody.entries[0], 'long_marker', 0)
  expect(probe0.lineText).toBe('begin long_marker start')
  expect(probe0.line0).toBe(0)
  const probe1 = await clickHitAndVerify(page, 1, longBody.entries[1], 'long_marker', 0)
  expect(probe1.lineText).toBe('early long_marker early')
  expect(probe1.line0).toBe(100)
  expect(longCounts.file.length).toBe(longFileBaseline)
  expect(longCounts.xref.length).toBe(0)
  expect(page.url()).toBe(longUrlBefore)
  expect(await page.evaluate(() => history.length)).toBe(longHistoryBefore)

  // Stale target window: hold the real TCP file-window request, change the
  // find input (invalidating the selection), then release. The stale window
  // must not commit and must not fabricate a highlight/note or touch the URL.
  const windowGate = makeGate()
  let armedWindowGate = false
  await page.route(FILE_WINDOW_ROUTE, async (route) => {
    const url = new URL(route.request().url())
    if (url.pathname.endsWith('/api/v1/file') && armedWindowGate) {
      const start = Number(url.searchParams.get('start_line') ?? '0')
      if (start >= 4000) {
        armedWindowGate = false
        windowGate.markStarted()
        await windowGate.promise
      }
    }
    await route.continue()
  })
  armedWindowGate = true
  const fileRequestsBeforeLate = longCounts.file.length
  await page.locator('.file-find-hit').nth(3).click()
  await windowGate.started
  await expect(page.locator('#filebar')).toContainText('lines 1–5000 of 5201')
  await expect(page.locator('.file-find-match')).toHaveCount(0)
  await page.locator('.file-find-input').fill('early_marker')
  await expect(page.locator('.file-find-hit')).toHaveCount(0)
  await expect(page.locator('.file-find-outcome')).toHaveCount(0)
  windowGate.release()
  await page.waitForTimeout(250)
  await expect(page.locator('#filebar')).toContainText('lines 1–5000 of 5201')
  await expect(page.locator('.file-find-match')).toHaveCount(0)
  expect(page.url()).toBe(longUrlBefore)
  expect(await page.evaluate(() => history.length)).toBe(longHistoryBefore)
  // openFile first loads the bounded 0..5000 page, then the target window
  // starting at 4900 (held by the gate): both real requests were issued, and
  // the stale target window was dropped without committing or highlighting.
  expect(longCounts.file.length).toBe(fileRequestsBeforeLate + 2)
  expect(longCounts.xref.length).toBe(0)

  // Resubmit and click line 5100 normally: the real target window loads, the
  // results stay visible, and the highlight is verified at the actual editor
  // position (window start 4900 -> doc line 201, UTF-16 character 5..16).
  await submitFind(page, 'long_marker')
  await expect(page.locator('.file-find-hit')).toHaveCount(5)
  expect(longCounts.find.length).toBe(longFindBaseline + 2)
  const lateProbe = await clickHitAndVerify(page, 3, longBody.entries[3], 'long_marker', 4900)
  await expect(page.locator('#filebar')).toContainText('lines 4901–5201 of 5201')
  await expect(page.locator('.file-find-hit')).toHaveCount(5)
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'complete')
  expect(lateProbe.lineText).toBe('late long_marker target')
  expect(lateProbe.line0).toBe(200)
  expect(lateProbe.docLines).toBe(301)
  const urlAfterWindow = new URL(page.url())
  expect(urlAfterWindow.searchParams.get('path')).toBe('src/long.txt')
  expect(urlAfterWindow.searchParams.get('snapshot_id')).toBe(genA)
  expect(urlAfterWindow.searchParams.get('line')).toBe('5101')
  expect(await page.evaluate(() => history.length)).toBe(longHistoryBefore)
  expect(longCounts.file.length).toBe(fileRequestsBeforeLate + 4)
  expect(longCounts.xref.length).toBe(0)

  // Same-file result in the current window: no additional file request.
  const fileBeforeLast = longCounts.file.length
  const lastProbe = await clickHitAndVerify(page, 4, longBody.entries[4], 'long_marker', 4900)
  expect(lastProbe.lineText).toBe('last long_marker end')
  expect(lastProbe.line0).toBe(299)
  expect(longCounts.file.length).toBe(fileBeforeLast)
  expect(longCounts.find.length).toBe(longFindBaseline + 2)

  // Same-file result outside the new window navigates back to the window
  // covering line 2500 while keeping the Find panel/results/state.
  const midProbe = await clickHitAndVerify(page, 2, longBody.entries[2], 'long_marker', 0)
  await expect(page.locator('#filebar')).toContainText('lines 1–5000 of 5201')
  expect(midProbe.lineText).toBe('mid long_marker mid')
  expect(midProbe.line0).toBe(2500)
  await expect(page.locator('.file-find-hit')).toHaveCount(5)
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'complete')
  expect(new URL(page.url()).searchParams.get('line')).toBe('2501')
  expect(await page.evaluate(() => history.length)).toBe(longHistoryBefore)
  expect(longCounts.find.length).toBe(longFindBaseline + 2)
  expect(longCounts.file.length).toBe(fileBeforeLast + 1)
  expect(longCounts.xref.length).toBe(0)

  // Window-jump then switch-file race: hold a fresh target window request,
  // open another file through a real search result, then release the stale
  // window. It must not overwrite/clear the new file view.
  const switchGate = makeGate()
  let armedSwitchGate = false
  await page.route(FILE_WINDOW_ROUTE, async (route) => {
    const url = new URL(route.request().url())
    if (url.pathname.endsWith('/api/v1/file') && armedSwitchGate) {
      const start = Number(url.searchParams.get('start_line') ?? '0')
      if (start >= 4000) {
        armedSwitchGate = false
        switchGate.markStarted()
        await switchGate.promise
      }
    }
    await route.continue()
  })
  armedSwitchGate = true
  await page.locator('.file-find-hit').nth(3).click()
  await switchGate.started
  await expect(page.locator('#filebar')).toContainText('lines 1–5000 of 5201')
  await page.locator('#search').fill('shared_token')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.hit').first()).toBeVisible()
  await page.locator('.hit').first().click()
  await expect(page.locator('#filebar')).toContainText('shared.txt')
  await expect(page.locator('.cm-content')).toContainText('shared_token line')
  const sharedUrl = page.url()
  const sharedHistory = await page.evaluate(() => history.length)
  await expect(page.locator('#file-find')).toBeHidden()
  await expect(page.locator('.file-find-hit')).toHaveCount(0)
  const sharedSource = await page.evaluate(
    () =>
      (
        window as unknown as {
          __xrefView: { state: { doc: { toString: () => string } } }
        }
      ).__xrefView.state.doc.toString(),
  )
  switchGate.release()
  await page.waitForTimeout(250)
  await expect(page.locator('#filebar')).toContainText('shared.txt')
  await expect(page.locator('.file-find-open')).toBeVisible()
  await expect(page.locator('#file-find')).toBeHidden()
  await expect(page.locator('.file-find-hit')).toHaveCount(0)
  await expect(page.locator('.file-find-match')).toHaveCount(0)
  expect(
    await page.evaluate(
      () =>
        (
          window as unknown as {
            __xrefView: { state: { doc: { toString: () => string } } }
          }
        ).__xrefView.state.doc.toString(),
    ),
  ).toBe(sharedSource)
  expect(page.url()).toBe(sharedUrl)
  expect(await page.evaluate(() => history.length)).toBe(sharedHistory)
})

test('real A/B pins, dirty exclusion, wrong-pin/old-pin/404/400 errors, unavailable pins, close/Back/capability states and focus rules', async ({
  page,
}) => {
  const genABlob = gitBlob(repo, commitA, 'src/gen.txt')
  const genBBlob = gitBlob(repo, commitB, 'src/gen.txt')
  await assertHttpOracle(serverA!, genA, 'src/gen.txt', 'generation_a_token', genABlob)
  const aBToken = await assertHttpOracle(serverA!, genA, 'src/gen.txt', 'generation_b_token', genABlob)
  expect(aBToken.entries).toEqual([])
  expect(aBToken.outcome).toBe('complete')
  const bBToken = await assertHttpOracle(serverB!, genB, 'src/gen.txt', 'generation_b_token', genBBlob)
  expect(bBToken.entries).toHaveLength(1)
  const bAToken = await assertHttpOracle(serverB!, genB, 'src/gen.txt', 'generation_a_token', genBBlob)
  expect(bAToken.entries).toEqual([])
  const bDirty = await assertHttpOracle(serverB!, genB, 'src/gen.txt', 'dirty_live_only', genBBlob)
  expect(bDirty.entries).toEqual([])
  expect(bDirty.outcome).toBe('complete')

  // A/B fixed snapshot isolation: new file only in B; removed file only in A.
  const onlyBBlob = gitBlob(repo, commitB, 'src/only_b.txt')
  const onlyB = await assertHttpOracle(serverB!, genB, 'src/only_b.txt', 'generation_b_only', onlyBBlob)
  expect(onlyB.entries).toHaveLength(1)
  const aOnlyB = await httpFind(serverA!, genA, 'src/only_b.txt', 'generation_b_only')
  expect(aOnlyB.status).toBe(404)
  expect(aOnlyB.body).toMatchObject({ code: 'not_found', retryable: false })
  expect(Object.keys(aOnlyB.body).sort()).toEqual(['code', 'error', 'retryable'])
  const bOverlap = await httpFind(serverB!, genB, 'src/overlap.c', 'aa')
  expect(bOverlap.status).toBe(404)
  expect(bOverlap.body).toMatchObject({ code: 'not_found', retryable: false })

  // Dirty untracked / capture-skipped binary paths are not searchable.
  for (const path of ['src/dirty_untracked.txt', 'src/skip_binary.bin']) {
    const missing = await httpFind(serverB!, genB, path, 'dirty_live_only')
    expect(missing.status, path).toBe(404)
    expect(missing.body).toMatchObject({ code: 'not_found', retryable: false })
    expect(Object.keys(missing.body).sort()).toEqual(['code', 'error', 'retryable'])
    expect(JSON.stringify(missing.body)).not.toContain(repo)
  }

  // Wrong / old pins (and malformed query) are real typed HTTP errors:
  // snapshot mismatch wins before path/needle/limit validation; unknown
  // budget parameter is rejected, never clamped.
  const wrongPin = await httpFind(serverA!, genB, 'src/gen.txt', 'generation_a_token')
  expect(wrongPin.status).toBe(409)
  expect(wrongPin.body).toMatchObject({ code: 'snapshot_mismatch', retryable: false })
  const oldPin = await httpFind(serverB!, genA, 'src/gen.txt', 'generation_b_token')
  expect(oldPin.status).toBe(409)
  expect(oldPin.body).toMatchObject({ code: 'snapshot_mismatch', retryable: false })
  const pinFirst = await fetch(
    `${serverA!.url}/api/v1/file/find?snapshot_id=${encodeURIComponent(genB)}&path=src%2Fgen.txt&needle=generation_a_token&limit=bad`,
  )
  expect(pinFirst.status).toBe(409)
  expect(await pinFirst.json()).toMatchObject({ code: 'snapshot_mismatch', retryable: false })
  const budgetParam = await httpFind(serverA!, genA, 'src/gen.txt', 'generation_a_token', '&budget=99999')
  expect(budgetParam.status).toBe(400)
  expect(budgetParam.body).toMatchObject({ code: 'bad_request', retryable: false })

  // Real B browser view shows captured B text (never the dirty live worktree),
  // dirty literal is a proven complete no-match, and B/A isolation holds.
  const countsB = trackRequests(page)
  await page.goto(`${serverB!.url}/?path=${encodeURIComponent('src/gen.txt')}`)
  await expect(page.locator('#filebar')).toContainText('gen.txt')
  await expect(page.locator('.cm-content')).toContainText('alpha generation_b_token beta')
  const bDoc = await page.evaluate(
    () =>
      (
        window as unknown as {
          __xrefView: { state: { doc: { toString: () => string } } }
        }
      ).__xrefView.state.doc.toString(),
  )
  expect(bDoc).toBe('alpha generation_b_token beta\n')
  await openFind(page)
  await submitFind(page, 'dirty_live_only')
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'complete')
  await expect(page.locator('.file-find-empty')).toBeVisible()
  await expect(page.locator('.file-find-hit')).toHaveCount(0)
  const bUrlBefore = page.url()
  const bHistoryBefore = await page.evaluate(() => history.length)
  expect(countsB.find.length).toBe(1)
  expect(countsB.xref.length).toBe(0)
  await submitFind(page, 'generation_a_token')
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'complete')
  await expect(page.locator('.file-find-empty')).toBeVisible()
  await submitFind(page, 'generation_b_token')
  await expect(page.locator('.file-find-hit')).toHaveCount(1)
  const bHitProbe = await clickHitAndVerify(page, 0, bBToken.entries[0], 'generation_b_token', 0)
  expect(bHitProbe.lineText).toBe('alpha generation_b_token beta')
  expect(countsB.find.length).toBe(3)
  expect(page.url()).toBe(bUrlBefore)
  expect(await page.evaluate(() => history.length)).toBe(bHistoryBefore)

  // Real wrong-pin 409 returned by serverA (route rewrites only the pin so the
  // response is a real TCP snapshot_mismatch), with focus moved to the editor:
  // no retry/re-pin/fallback, source/URL/history/focus stay intact.
  let rewriteMode: 'pin' | 'missing' | 'budget' | null = null
  let rewriteRequests = 0
  let rewriteGate: ReturnType<typeof makeGate> | null = null
  await page.route(FILE_FIND_ROUTE, async (route) => {
    rewriteRequests += 1
    const mode = rewriteMode
    const gate = mode === 'pin' ? rewriteGate : null
    if (gate) {
      gate.markStarted()
      await gate.promise
    }
    const original = new URL(route.request().url())
    if (mode === 'pin') {
      original.searchParams.set('snapshot_id', genB)
    } else if (mode === 'missing') {
      original.searchParams.set('path', 'src/not_captured.c')
    } else if (mode === 'budget') {
      original.searchParams.set('budget', '99999')
    }
    const response = await route.fetch({ url: original.toString() })
    await route.fulfill({ response })
  })
  await page.goto(`${serverA!.url}/?path=${encodeURIComponent('src/eol.c')}`)
  await expect(page.locator('#filebar')).toContainText('eol.c')
  await openFind(page)
  const sourceBefore = await page.evaluate(
    () =>
      (
        window as unknown as {
          __xrefView: { state: { doc: { toString: () => string } } }
        }
      ).__xrefView.state.doc.toString(),
  )
  const urlBeforeError = page.url()
  const historyBeforeError = await page.evaluate(() => history.length)
  await page.locator('.cm-content').click()
  expect(await page.evaluate(() => document.activeElement?.className ?? '')).toContain('cm-content')

  rewriteRequests = 0
  rewriteMode = 'pin'
  rewriteGate = makeGate()
  await submitFind(page, 'hit')
  await rewriteGate.started
  // Move focus into the editor while the real 409 response is still pending;
  // delivering the failure must not steal focus back to the Find panel.
  await page.locator('.cm-content').click()
  rewriteGate.release()
  const error = page.locator('.file-find-error')
  await expect(error).toHaveAttribute('data-error-kind', 'snapshot_mismatch')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toContainText('No fallback, retry or re-pin was attempted')
  await expect(page.locator('.file-find-hit')).toHaveCount(0)
  await expect(page.locator('.file-find-match')).toHaveCount(0)
  await page.waitForTimeout(150)
  expect(rewriteRequests).toBe(1)
  expect(await page.evaluate(() => document.activeElement?.className ?? '')).toContain('cm-content')
  expect(
    await page.evaluate(
      () =>
        (
          window as unknown as {
            __xrefView: { state: { doc: { toString: () => string } } }
          }
        ).__xrefView.state.doc.toString(),
    ),
  ).toBe(sourceBefore)
  expect(page.url()).toBe(urlBeforeError)
  expect(await page.evaluate(() => history.length)).toBe(historyBeforeError)

  rewriteGate = null
  rewriteRequests = 0
  rewriteMode = 'missing'
  await submitFind(page, 'hit')
  await expect(error).toHaveAttribute('data-error-kind', 'not_found')
  await expect(error).toHaveAttribute('data-error-code', 'not_found')
  await expect(error).toHaveAttribute('data-http-status', '404')
  await expect(error).toContainText('No fallback')
  await page.waitForTimeout(150)
  expect(rewriteRequests).toBe(1)

  rewriteRequests = 0
  rewriteMode = 'budget'
  await submitFind(page, 'hit')
  await expect(error).toHaveAttribute('data-error-kind', 'bad_request')
  await expect(error).toHaveAttribute('data-error-code', 'bad_request')
  await expect(error).toHaveAttribute('data-http-status', '400')
  await page.waitForTimeout(150)
  expect(rewriteRequests).toBe(1)
  expect(page.url()).toBe(urlBeforeError)
  expect(await page.evaluate(() => history.length)).toBe(historyBeforeError)
  await page.unroute(FILE_FIND_ROUTE)
  rewriteMode = null

  // Close race on real find response: closing while pending must keep the
  // panel closed, return focus to Find in file, and drop the late result.
  const closeGate = makeGate()
  let armedFindGate = false
  await page.route(FILE_FIND_ROUTE, async (route) => {
    if (armedFindGate) {
      armedFindGate = false
      closeGate.markStarted()
      await closeGate.promise
    }
    await route.continue()
  })
  armedFindGate = true
  await submitFind(page, 'hit')
  await closeGate.started
  await page.locator('.file-find-close').click()
  await expect(page.locator('#file-find')).toBeHidden()
  await expect(page.locator('.file-find-open')).toBeFocused()
  closeGate.release()
  await page.waitForTimeout(250)
  await expect(page.locator('#file-find')).toBeHidden()
  await expect(page.locator('.file-find-hit')).toHaveCount(0)
  await expect(page.locator('.file-find-error')).toHaveCount(0)
  await expect(page.locator('.file-find-match')).toHaveCount(0)
  expect(page.url()).toBe(urlBeforeError)
  expect(await page.evaluate(() => history.length)).toBe(historyBeforeError)
  await page.unroute(FILE_FIND_ROUTE)

  // Real search → file → Back/Forward: Back returns to search results and
  // invalidates Find; Forward restores the file with no stale panel/results or
  // extra Find request.
  await page.goto(`${serverA!.url}/?q=shared_token`)
  await expect(page.locator('.hit').first()).toBeVisible()
  const forwardCounts = trackRequests(page)
  await page.locator('.hit').first().click()
  await expect(page.locator('#filebar')).toContainText('shared.txt')
  await openFind(page)
  const sharedBody = await assertHttpOracle(
    serverA!,
    genA,
    'src/shared.txt',
    'shared_token',
    gitBlob(repo, commitA, 'src/shared.txt'),
  )
  await submitFind(page, 'shared_token')
  await assertHitRows(page, genA, 'src/shared.txt', 'shared_token', sharedBody.entries)
  await clickHitAndVerify(page, 0, sharedBody.entries[0], 'shared_token', 0)
  const findCountBeforeBack = forwardCounts.find.length
  await page.goBack()
  await expect(page.locator('.hit').first()).toBeVisible()
  await expect(page.locator('#file-find')).toBeHidden()
  await expect(page.locator('.file-find-hit')).toHaveCount(0)
  await expect(page.locator('.file-find-match')).toHaveCount(0)
  await page.goForward()
  await expect(page.locator('#filebar')).toContainText('shared.txt')
  await expect(page.locator('.file-find-open')).toBeVisible()
  await expect(page.locator('#file-find')).toBeHidden()
  await expect(page.locator('.file-find-hit')).toHaveCount(0)
  await expect(page.locator('.file-find-match')).toHaveCount(0)
  expect(forwardCounts.find.length).toBe(findCountBeforeBack)

  // Mode change with an empty draft invalidates old Find results/highlights
  // while leaving the Find in file entry available for the current file.
  await openFind(page)
  await submitFind(page, 'shared_token')
  await expect(page.locator('.file-find-hit')).toHaveCount(1)
  await page.locator('.file-find-hit').click()
  await expect(page.locator('.file-find-match')).toHaveCount(1)
  await page.locator('#search-mode').selectOption('file')
  await expect(page.locator('#file-find')).toBeHidden()
  await expect(page.locator('.file-find-hit')).toHaveCount(0)
  await expect(page.locator('.file-find-match')).toHaveCount(0)
  await expect(page.locator('.file-find-open')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('shared.txt')

  // Directory navigation invalidates Find and hides the file-only entry.
  await openFind(page)
  await submitFind(page, 'shared_token')
  await expect(page.locator('.file-find-hit')).toHaveCount(1)
  await page.locator('#filebar .file-link').first().click()
  await expect(page.locator('.dir-row').first()).toBeVisible()
  await expect(page.locator('#file-find')).toBeHidden()
  await expect(page.locator('.file-find-hit')).toHaveCount(0)
  await expect(page.locator('.file-find-open')).toHaveCount(0)

  // Old pinned URL on real serverB: unavailable prompt, no Find entry and
  // zero file/find requests (no CURRENT fallback).
  const oldCounts = trackRequests(page)
  const oldUrl = `${serverB!.url}/?path=${encodeURIComponent('src/gen.txt')}&snapshot_id=${encodeURIComponent(genA)}`
  await page.goto(oldUrl)
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('.snapshot-unavailable')).toContainText(genA)
  await expect(page.locator('.file-find-open')).toHaveCount(0)
  expect(oldCounts.file.length).toBe(0)
  expect(oldCounts.find.length).toBe(0)
  expect(page.url()).toBe(oldUrl)

  // Missing / capture-skipped files and dirty-untracked paths never open the
  // editor or expose Find; zero find requests.
  for (const rel of ['src/dirty_untracked.txt', 'src/skip_binary.bin']) {
    const missingCounts = trackRequests(page)
    await page.goto(`${serverB!.url}/?path=${encodeURIComponent(rel)}`)
    await expect(page.locator('#filebar')).toBeHidden()
    await expect(page.locator('.file-find-open')).toHaveCount(0)
    await expect(page.locator('#file-find')).toBeHidden()
    expect(missingCounts.find.length).toBe(0)
  }

  // Capability negative control: real capabilities response with
  // features.file_literal_find=false hides Find and sends zero find requests
  // while the file view remains readable.
  let capabilityHits = 0
  await page.route(/\/api\/v1\/capabilities(\?|$)/, async (route) => {
    capabilityHits += 1
    const response = await route.fetch()
    const body = (await response.json()) as {
      features?: Record<string, unknown>
      endpoints?: string[]
    }
    expect(body.features?.file_literal_find).toBe(true)
    const modified = {
      ...body,
      features: { ...(body.features ?? {}), file_literal_find: false },
      endpoints: [...(body.endpoints ?? [])].filter((p) => p !== '/api/v1/file/find'),
    }
    await route.fulfill({
      status: response.status(),
      contentType: 'application/json',
      body: JSON.stringify(modified),
    })
  })
  const capCounts = trackRequests(page)
  await page.goto(`${serverA!.url}/?path=${encodeURIComponent('src/gen.txt')}`)
  await expect(page.locator('#filebar')).toContainText('gen.txt')
  expect(capabilityHits).toBeGreaterThan(0)
  await expect(page.locator('.cm-content')).toContainText('alpha generation_a_token beta')
  await expect(page.locator('.file-find-open')).toHaveCount(0)
  await expect(page.locator('#file-find')).toBeHidden()
  expect(capCounts.find.length).toBe(0)
  expect(capCounts.file.length).toBe(1)
  await page.unroute(/\/api\/v1\/capabilities(\?|$)/)
})

test('real same-file Outline window replacement keeps valid Find responses in before/during/after reload orders', async ({
  page,
}) => {
  let activeFindGate: ReturnType<typeof makeGate> | null = null
  let activeWindowGate: ReturnType<typeof makeGate> | null = null
  const findRequests: string[] = []
  page.on('request', (request) => {
    if (request.method() !== 'GET') return
    const url = new URL(request.url())
    if (url.pathname.endsWith('/api/v1/file/find')) findRequests.push(request.url())
  })
  await page.route(FILE_FIND_ROUTE, async (route) => {
    const url = new URL(route.request().url())
    if (url.searchParams.get('needle') === 'find_marker' && activeFindGate) {
      const gate = activeFindGate
      activeFindGate = null
      const response = await route.fetch()
      expect(response.status()).toBe(200)
      gate.markStarted()
      await gate.promise
      await route.fulfill({ response })
      return
    }
    await route.continue()
  })
  await page.route(FILE_WINDOW_ROUTE, async (route) => {
    const url = new URL(route.request().url())
    if (url.pathname.endsWith('/api/v1/file') && activeWindowGate) {
      const start = Number(url.searchParams.get('start_line') ?? '0')
      if (start >= 4900) {
        const gate = activeWindowGate
        activeWindowGate = null
        gate.markStarted()
        await gate.promise
      }
    }
    await route.continue()
  })
  const raceUrl = `${serverA!.url}/?path=${encodeURIComponent('src/race.c')}`

  // Order 1: real 200 response arrives and renders before a same-file Outline
  // window replacement starts. The Outline reload must keep the results.
  await page.goto(raceUrl)
  await expect(page.locator('#filebar')).toContainText('lines 1–5000 of 6001')
  await openFind(page)
  await submitFind(page, 'find_marker')
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'complete')
  await expect(page.locator('.file-find-hit')).toHaveCount(1)
  expect(findRequests).toHaveLength(1)
  await openOutlinePanel(page)
  await activateOutlineSymbol(page, 'later_symbol', 'keyboard')
  await expect(page.locator('#filebar')).toContainText('lines 5501–6001 of 6001')
  await expect(page.locator('.cm-content')).toContainText('later_symbol')
  const urlBeforeOrder1 = new URL(page.url())
  expect(urlBeforeOrder1.searchParams.get('line')).toBe('5701')
  expect(urlBeforeOrder1.searchParams.get('char')).toBe('5')
  await expect(page.locator('#file-find')).toBeVisible()
  await expect(page.locator('#file-find')).not.toHaveAttribute('data-state', 'loading')
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'complete')
  await expect(page.locator('.file-find-hit')).toHaveCount(1)
  await expect(page.locator('.file-find-status')).not.toContainText('Searching')
  expect(findRequests).toHaveLength(1)

  // Order 2: real 200 response arrives during the non-deferred same-file
  // Outline reload (currentPath/currentFilePin are transiently cleared). It
  // must render (not stay loading forever), then the target window commits
  // with the Find results preserved and no implicit re-request.
  await page.goto(raceUrl)
  await expect(page.locator('#filebar')).toContainText('lines 1–5000 of 6001')
  await openFind(page)
  const duringFindGate = makeGate()
  activeFindGate = duringFindGate
  await submitFind(page, 'find_marker')
  await duringFindGate.started
  await expect(page.locator('#file-find')).toHaveAttribute('data-state', 'loading')
  await openOutlinePanel(page)
  const duringWindowGate = makeGate()
  activeWindowGate = duringWindowGate
  await activateOutlineSymbol(page, 'later_symbol', 'keyboard')
  await duringWindowGate.started
  duringFindGate.release()
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'complete')
  await expect(page.locator('.file-find-hit')).toHaveCount(1)
  await expect(page.locator('#file-find')).not.toHaveAttribute('data-state', 'loading')
  await expect(page.locator('.file-find-status')).not.toContainText('Searching')
  await expect(page.locator('#filebar')).toContainText('lines 1–5000 of 6001')
  duringWindowGate.release()
  await expect(page.locator('#filebar')).toContainText('lines 5501–6001 of 6001')
  await expect(page.locator('.cm-content')).toContainText('later_symbol')
  const urlOrder2 = new URL(page.url())
  expect(urlOrder2.searchParams.get('line')).toBe('5701')
  expect(urlOrder2.searchParams.get('char')).toBe('5')
  await expect(page.locator('#file-find')).toBeVisible()
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'complete')
  await expect(page.locator('.file-find-hit')).toHaveCount(1)
  await expect(page.locator('.file-find-status')).not.toContainText('Searching')
  expect(findRequests).toHaveLength(2)

  // Order 3: real 200 response arrives after the same-file Outline reload has
  // already committed; it must render in the new window's Find panel without
  // changing the committed window, URL or sending another request.
  await page.goto(raceUrl)
  await expect(page.locator('#filebar')).toContainText('lines 1–5000 of 6001')
  await openFind(page)
  const afterFindGate = makeGate()
  activeFindGate = afterFindGate
  await submitFind(page, 'find_marker')
  await afterFindGate.started
  await openOutlinePanel(page)
  const afterWindowGate = makeGate()
  activeWindowGate = afterWindowGate
  await activateOutlineSymbol(page, 'later_symbol', 'keyboard')
  await afterWindowGate.started
  afterWindowGate.release()
  await expect(page.locator('#filebar')).toContainText('lines 5501–6001 of 6001')
  await expect(page.locator('.cm-content')).toContainText('later_symbol')
  const urlBeforeAfterResponse = page.url()
  expect(new URL(urlBeforeAfterResponse).searchParams.get('line')).toBe('5701')
  expect(new URL(urlBeforeAfterResponse).searchParams.get('char')).toBe('5')
  await expect(page.locator('#file-find')).toHaveAttribute('data-state', 'loading')
  afterFindGate.release()
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'complete')
  await expect(page.locator('.file-find-hit')).toHaveCount(1)
  await expect(page.locator('#file-find')).not.toHaveAttribute('data-state', 'loading')
  await expect(page.locator('.file-find-status')).not.toContainText('Searching')
  await expect(page.locator('#filebar')).toContainText('lines 5501–6001 of 6001')
  expect(page.url()).toBe(urlBeforeAfterResponse)
  expect(findRequests).toHaveLength(3)
})

test('real late Find target-window response cannot overwrite a newer same-file Outline navigation or in-window selectCommitted, and re-selecting Find still works', async ({
  page,
}) => {
  let activeWindowGate: ReturnType<typeof makeGate> | null = null
  const findRequests: string[] = []
  page.on('request', (request) => {
    if (request.method() !== 'GET') return
    const url = new URL(request.url())
    if (url.pathname.endsWith('/api/v1/file/find')) findRequests.push(request.url())
  })
  await page.route(FILE_WINDOW_ROUTE, async (route) => {
    const url = new URL(route.request().url())
    if (url.pathname.endsWith('/api/v1/file') && activeWindowGate) {
      const start = Number(url.searchParams.get('start_line') ?? '0')
      if (start >= 4900) {
        const gate = activeWindowGate
        activeWindowGate = null
        gate.markStarted()
        await gate.promise
      }
    }
    await route.continue()
  })
  const raceUrl = `${serverA!.url}/?path=${encodeURIComponent('src/race.c')}`

  // Subcase A: user selects a Find result (pending target window), then uses
  // keyboard on a real Outline symbol outside the current window. Releasing
  // the older Find window response must not overwrite the Outline navigation.
  await page.goto(raceUrl)
  await expect(page.locator('#filebar')).toContainText('lines 1–5000 of 6001')
  await openFind(page)
  await submitFind(page, 'find_marker')
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'complete')
  await expect(page.locator('.file-find-hit')).toHaveCount(1)
  expect(findRequests).toHaveLength(1)
  await openOutlinePanel(page)
  const outlineJumpGate = makeGate()
  activeWindowGate = outlineJumpGate
  await page.locator('.file-find-hit').nth(0).click()
  await outlineJumpGate.started
  await expect(page.locator('#filebar')).toContainText('lines 1–5000 of 6001')
  await activateOutlineSymbol(page, 'later_symbol', 'keyboard')
  await expect(page.locator('#filebar')).toContainText('lines 5501–6001 of 6001')
  await expect(page.locator('.cm-content')).toContainText('later_symbol')
  await expect(page.locator('.outline-row')).toHaveCount(3)
  const urlAfterOutline = page.url()
  expect(new URL(urlAfterOutline).searchParams.get('line')).toBe('5701')
  expect(new URL(urlAfterOutline).searchParams.get('char')).toBe('5')
  const stateBeforeRelease = await page.evaluate(() => {
    const view = (
      window as unknown as {
        __xrefView: {
          state: {
            selection: { main: { from: number; anchor: number; head: number } }
            doc: { lineAt: (pos: number) => { text: string } }
          }
        }
      }
    ).__xrefView
    const selection = view.state.selection.main
    const active = document.activeElement as HTMLElement | null
    return {
      from: selection.from,
      anchor: selection.anchor,
      head: selection.head,
      lineText: view.state.doc.lineAt(selection.from).text,
      activeTag: active?.tagName ?? '',
      activeClass: active?.className ?? '',
      activeText: (active?.textContent ?? '').slice(0, 60),
    }
  })
  expect(stateBeforeRelease.lineText).toBe('int later_symbol(void) { return 3; }')
  await expect(page.locator('.file-find-match')).toHaveCount(0)
  outlineJumpGate.release()
  await page.waitForTimeout(300)
  await expect(page.locator('#filebar')).toContainText('lines 5501–6001 of 6001')
  expect(page.url()).toBe(urlAfterOutline)
  const stateAfterRelease = await page.evaluate(() => {
    const view = (
      window as unknown as {
        __xrefView: {
          state: {
            selection: { main: { from: number; anchor: number; head: number } }
            doc: { lineAt: (pos: number) => { text: string } }
          }
        }
      }
    ).__xrefView
    const selection = view.state.selection.main
    const active = document.activeElement as HTMLElement | null
    return {
      from: selection.from,
      anchor: selection.anchor,
      head: selection.head,
      lineText: view.state.doc.lineAt(selection.from).text,
      activeTag: active?.tagName ?? '',
      activeClass: active?.className ?? '',
      activeText: (active?.textContent ?? '').slice(0, 60),
    }
  })
  expect(stateAfterRelease).toEqual(stateBeforeRelease)
  await expect(page.locator('.file-find-hit')).toHaveCount(1)
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'complete')
  await expect(page.locator('.file-find-match')).toHaveCount(0)
  expect(findRequests).toHaveLength(1)

  // Reverse: explicit Find row selection after the Outline navigation still
  // loads the straddling target window and highlights the literal exactly.
  const historyBeforeReselect = await page.evaluate(() => history.length)
  await page.locator('.file-find-hit').nth(0).click()
  await expect(page.locator('#filebar')).toContainText('lines 4901–5900 of 6001')
  await expect(page.locator('.file-find-match')).toHaveText('find_marker')
  const reselectProbe = await readHighlight(page)
  expect(reselectProbe.line0 + 4900).toBe(5100)
  expect(reselectProbe.character).toBe(4)
  expect(reselectProbe.endCharacter).toBe(15)
  expect(reselectProbe.slice).toBe('find_marker')
  expect(reselectProbe.lineText).toBe('int find_marker(void) { return 2; }')
  expect(new URL(page.url()).searchParams.get('line')).toBe('5101')
  expect(await page.evaluate(() => history.length)).toBe(historyBeforeReselect)
  expect(findRequests).toHaveLength(1)

  // Subcase B: pending Find target-window jump followed by an in-window
  // Outline symbol (selectCommitted without openFile). The late Find window
  // response must not overwrite the in-window navigation/URL/selection.
  await page.goto(raceUrl)
  await expect(page.locator('#filebar')).toContainText('lines 1–5000 of 6001')
  await openFind(page)
  await submitFind(page, 'find_marker')
  await expect(page.locator('.file-find-hit')).toHaveCount(1)
  await openOutlinePanel(page)
  const committedGate = makeGate()
  activeWindowGate = committedGate
  await page.locator('.file-find-hit').nth(0).click()
  await committedGate.started
  const historyBeforeCommitted = await page.evaluate(() => history.length)
  await activateOutlineSymbol(page, 'early_symbol', 'keyboard')
  await expect(page.locator('#filebar')).toContainText('lines 1–5000 of 6001')
  const urlAfterCommitted = page.url()
  expect(new URL(urlAfterCommitted).searchParams.get('line')).toBe('1')
  expect(new URL(urlAfterCommitted).searchParams.get('char')).toBe('5')
  expect(await page.evaluate(() => history.length)).toBe(historyBeforeCommitted + 1)
  const committedSelectionBefore = await page.evaluate(() => {
    const view = (
      window as unknown as {
        __xrefView: {
          state: {
            selection: { main: { from: number } }
            doc: { lineAt: (pos: number) => { text: string } }
          }
        }
      }
    ).__xrefView
    const selection = view.state.selection.main
    return {
      from: selection.from,
      lineText: view.state.doc.lineAt(selection.from).text,
    }
  })
  expect(committedSelectionBefore.lineText).toBe('int early_symbol(void) { return 1; }')
  committedGate.release()
  await page.waitForTimeout(300)
  await expect(page.locator('#filebar')).toContainText('lines 1–5000 of 6001')
  expect(page.url()).toBe(urlAfterCommitted)
  const committedSelectionAfter = await page.evaluate(() => {
    const view = (
      window as unknown as {
        __xrefView: {
          state: {
            selection: { main: { from: number } }
            doc: { lineAt: (pos: number) => { text: string } }
          }
        }
      }
    ).__xrefView
    const selection = view.state.selection.main
    return {
      from: selection.from,
      lineText: view.state.doc.lineAt(selection.from).text,
    }
  })
  expect(committedSelectionAfter).toEqual(committedSelectionBefore)
  await expect(page.locator('.file-find-hit')).toHaveCount(1)
  await expect(page.locator('.file-find-match')).toHaveCount(0)
  expect(findRequests).toHaveLength(2)

  await page.locator('.file-find-hit').nth(0).click()
  await expect(page.locator('#filebar')).toContainText('lines 4901–5900 of 6001')
  await expect(page.locator('.file-find-match')).toHaveText('find_marker')
  expect(new URL(page.url()).searchParams.get('line')).toBe('5101')
  expect(findRequests).toHaveLength(2)
})

test('real Find panel and Outline coexist without overlap for mouse and keyboard at 1/20 results and small width', async ({
  page,
}) => {
  await page.setViewportSize({ width: 1280, height: 720 })
  await page.goto(`${serverA!.url}/?path=${encodeURIComponent('src/race.c')}`)
  await expect(page.locator('#filebar')).toContainText('lines 1–5000 of 6001')
  await openOutlinePanel(page)
  await expect(page.locator('.outline-row')).toHaveCount(3)
  await openFind(page)
  await submitFind(page, 'find_marker')
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'complete')
  await expect(page.locator('.file-find-hit')).toHaveCount(1)
  await assertNoFindOutlineOverlap(page, 'later_symbol')

  // Real mouse click on an Outline row while Find has 1 result.
  await activateOutlineSymbol(page, 'early_symbol', 'click')
  await expect(page.locator('.file-find')).toBeVisible()
  expect(new URL(page.url()).searchParams.get('line')).toBe('1')
  expect(new URL(page.url()).searchParams.get('char')).toBe('5')

  // Real mouse click on the Find result loads its target window while Outline
  // remains open/clickable and non-overlapping.
  await page.locator('.file-find-hit').nth(0).click()
  await expect(page.locator('#filebar')).toContainText('lines 4901–5900 of 6001')
  await expect(page.locator('.file-find-match')).toHaveText('find_marker')
  expect(new URL(page.url()).searchParams.get('line')).toBe('5101')
  await expect(page.locator('.outline-row')).toHaveCount(3)
  await assertNoFindOutlineOverlap(page, 'later_symbol')

  // 20 truncated results at 1280x720: both Outline mouse click and Find rows
  // remain clickable.
  await page.locator('.file-find-input').fill('pad')
  await page.locator('.file-find-input').press('Enter')
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'truncated')
  await expect(page.locator('.file-find-hit')).toHaveCount(20)
  await assertNoFindOutlineOverlap(page, 'later_symbol')
  await activateOutlineSymbol(page, 'later_symbol', 'click')
  expect(new URL(page.url()).searchParams.get('line')).toBe('5701')
  expect(new URL(page.url()).searchParams.get('char')).toBe('5')
  await page.locator('.file-find-hit').nth(0).click()
  await expect(page.locator('#filebar')).toContainText('lines 1–5000 of 6001')
  await expect(page.locator('.file-find-match')).toHaveText('pad')
  await expect(page.locator('.file-find-hit')).toHaveCount(20)
  await assertNoFindOutlineOverlap(page, 'early_symbol')

  // Small width with 20 results: spatial separation still holds and both
  // sides accept real mouse clicks and keyboard focus.
  await page.setViewportSize({ width: 900, height: 600 })
  await expect(page.locator('.file-find-hit')).toHaveCount(20)
  await assertNoFindOutlineOverlap(page, 'early_symbol')
  await activateOutlineSymbol(page, 'early_symbol', 'click')
  expect(new URL(page.url()).searchParams.get('line')).toBe('1')
  expect(new URL(page.url()).searchParams.get('char')).toBe('5')
  await expect(page.locator('.file-find')).toBeVisible()
  await page.locator('.file-find-input').click()
  await expect(page.locator('.file-find-input')).toBeFocused()
  await page.locator('.file-find-hit').nth(0).click()
  await expect(page.locator('.file-find-match')).toHaveText('pad')
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'truncated')
  await expect(page.locator('.file-find-hit')).toHaveCount(20)
  await assertNoFindOutlineOverlap(page, 'early_symbol')
  const row = page.locator('.outline-row').filter({ hasText: 'early_symbol' }).first()
  await row.focus()
  await expect(row).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(page.locator('.file-find')).toBeVisible()
  expect(new URL(page.url()).searchParams.get('line')).toBe('1')
})

test('real dense 100-item Outline and 20 Find results share height budget with visible highlight, internal scrolling and Close recovery', async ({
  page,
}) => {
  const denseUrl = `${serverA!.url}/?path=${encodeURIComponent('src/dense.c')}`
  await page.setViewportSize({ width: 1280, height: 720 })
  await page.goto(denseUrl)
  await expect(page.locator('#filebar')).toContainText('dense.c')
  await openOutlinePanel(page)
  await expect(page.locator('.outline-row')).toHaveCount(100)
  await openFind(page)
  await submitFind(page, 'dense_symbol_')
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'truncated')
  await expect(page.locator('.file-find-hit')).toHaveCount(20)
  const layout1280 = await readFileFindLayout(page)
  expectUsableFindOutlineLayout(layout1280, '1280x720 find+outline')

  // Scroll to a later Find result and click it via real mouse; the highlight
  // must be actually visible inside the editor scroller with multiple lines.
  const laterHit = page.locator('.file-find-hit').nth(19)
  await laterHit.scrollIntoViewIfNeeded()
  await laterHit.click()
  await expect(laterHit).toHaveAttribute('aria-current', 'true')
  await expect(page.locator('.file-find-match')).toHaveCount(1)
  const firstProbe = await assertHighlightVisibleInEditor(page)
  expect(firstProbe.matchRect.top).toBeGreaterThanOrEqual(firstProbe.scrollerRect.top - 1)
  expect(firstProbe.matchRect.bottom).toBeLessThanOrEqual(firstProbe.scrollerRect.bottom + 1)
  const resultsScrollTop = await page
    .locator('.file-find-results')
    .evaluate((el) => (el as HTMLElement).scrollTop)
  expect(resultsScrollTop).toBeGreaterThan(0)

  // Scroll to a later Outline row and click it via real mouse (in-window
  // selectCommitted); layout stays usable and Find results remain.
  const outlineLate = page.locator('.outline-row').filter({ hasText: 'dense_symbol_090' }).first()
  await outlineLate.scrollIntoViewIfNeeded()
  await outlineLate.click()
  expect(new URL(page.url()).searchParams.get('line')).toBe('91')
  await expect(page.locator('.file-find-hit')).toHaveCount(20)
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'truncated')
  const outlineScrollTop = await page
    .locator('#outline')
    .evaluate((el) => (el as HTMLElement).scrollTop)
  expect(outlineScrollTop).toBeGreaterThan(0)
  expectUsableFindOutlineLayout(await readFileFindLayout(page), '1280x720 after outline click')

  // Resize while Find + dense Outline are open: the shared height budget must
  // keep filebar readable, editor/scroller visible and both lists scrollable.
  await page.setViewportSize({ width: 900, height: 600 })
  const layout900 = await readFileFindLayout(page)
  expectUsableFindOutlineLayout(layout900, '900x600 resized find+outline')
  const midHit = page.locator('.file-find-hit').nth(10)
  await midHit.scrollIntoViewIfNeeded()
  await midHit.click()
  await expect(midHit).toHaveAttribute('aria-current', 'true')
  const resizedProbe = await assertHighlightVisibleInEditor(page)
  expect(resizedProbe.editorHeight).toBeGreaterThanOrEqual(165)
  expect(resizedProbe.scrollerHeight).toBeGreaterThanOrEqual(120)

  const outlineLast = page.locator('.outline-row').filter({ hasText: 'dense_symbol_099' }).first()
  await outlineLast.scrollIntoViewIfNeeded()
  await outlineLast.click()
  expect(new URL(page.url()).searchParams.get('line')).toBe('100')
  await expect(page.locator('.file-find-hit')).toHaveCount(20)
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'truncated')
  expectUsableFindOutlineLayout(await readFileFindLayout(page), '900x600 after outline click')

  // Close Find: layout recovers, editor grows and Outline returns to the
  // existing floating overlay.
  await page.locator('.file-find-close').click()
  await expect(page.locator('#file-find')).toBeHidden()
  const closedLayout = await readFileFindLayout(page)
  expect(closedLayout.editor.height).toBeGreaterThan(layout900.editor.height + 100)
  expect(closedLayout.outlinePosition).toBe('absolute')

  // Direct 900x600 open of dense.c: the filebar Find entry must be fully
  // visible and clickable (not clipped/intercepted), then Find + Outline +
  // 20 results still fit and can be interacted with before resizing up.
  await page.setViewportSize({ width: 900, height: 600 })
  await page.goto(denseUrl)
  await expect(page.locator('#filebar')).toContainText('dense.c')
  const entry = page.locator('.file-find-open')
  await expect(entry).toBeVisible()
  const entryProbe = await page.evaluate(() => {
    const el = document.querySelector('.file-find-open') as HTMLElement | null
    const bar = document.getElementById('filebar')
    if (!el || !bar) return null
    const r = el.getBoundingClientRect()
    const br = bar.getBoundingClientRect()
    const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2)
    return {
      inside: hit !== null && (hit === el || el.contains(hit)),
      elementRight: r.right,
      barRight: br.right,
      elementBottom: r.bottom,
      barBottom: br.bottom,
      barHeight: br.height,
    }
  })
  expect(entryProbe, 'direct 900 entry probe').not.toBeNull()
  expect(entryProbe!.inside, JSON.stringify(entryProbe)).toBe(true)
  expect(entryProbe!.elementRight).toBeLessThanOrEqual(entryProbe!.barRight + 1)
  expect(entryProbe!.elementBottom).toBeLessThanOrEqual(entryProbe!.barBottom + 1)
  await entry.click()
  await expect(page.locator('.file-find')).toBeVisible()
  await expect(page.locator('.file-find-input')).toBeFocused()
  await page.locator('#outline summary').click()
  await expect(page.locator('.outline-row')).toHaveCount(100)
  await submitFind(page, 'dense_symbol_')
  await expect(page.locator('.file-find-hit')).toHaveCount(20)
  await expect(page.locator('.file-find-outcome')).toHaveAttribute('data-outcome', 'truncated')
  expectUsableFindOutlineLayout(await readFileFindLayout(page), 'direct 900x600 find+outline')

  // Resize up with both panels open; interactions and visible highlight hold.
  await page.setViewportSize({ width: 1280, height: 720 })
  expectUsableFindOutlineLayout(await readFileFindLayout(page), '900->1280 resized find+outline')
  const upHit = page.locator('.file-find-hit').nth(15)
  await upHit.scrollIntoViewIfNeeded()
  await upHit.click()
  await expect(upHit).toHaveAttribute('aria-current', 'true')
  await assertHighlightVisibleInEditor(page)
})
