import { expect, test, type Page, type Route } from '@playwright/test'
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

function gitBlob(repo: string, commit: string, relPath: string): string {
  const result = spawnSync(
    'git',
    ['-C', repo, 'show', `${commit}:${relPath}`],
    {
      timeout: 120_000,
      maxBuffer: 64 * 1024 * 1024,
    },
  )
  if (result.status !== 0) {
    throw new Error(
      `git show ${commit}:${relPath} failed (${result.status}):\n${result.stderr?.toString('utf8')}`,
    )
  }
  return result.stdout.toString('utf8')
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

interface Server {
  child: ChildProcess
  url: string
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
  let output = ''
  const child = spawn(binary, args, {
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
  })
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
        if (body.ready === true) return { child, url, logs: () => output }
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
  references: RefLocation[]
  next_offset: number | null
  next_cursor?: string | null
  complete: boolean
}

interface FileWindowResponse {
  snapshot_id: string
  path: string
  lang: string | null
  encoding: string
  start_line: number
  end_line: number
  total_lines: number
  lines: string[]
}

interface PreviewRequest {
  raw: string
  url: URL
}

const weirdPath = 'src/中文 空格+%字面 file.c'
const longEmojiCount = 2200

function genFiles(label: 'A' | 'B'): Record<string, string> {
  const baseArg = label === 'A' ? 10 : 20
  const files: Record<string, string> = {}
  files['src/defs.h'] = 'int target_fn(int x);\n'
  files['src/defs.c'] =
    '#include "defs.h"\n' +
    `int target_fn(int x) { return x + ${label === 'A' ? 4 : 14}; } // GEN ${label} defs\n`
  files['src/first.c'] =
    `int first_use(void) { return target_fn(${baseArg + 1}); } // GEN ${label} first\n`
  files[weirdPath] =
    `/* 中文 😀 GEN ${label} */\r\n` +
    `\t  int before = ${label === 'A' ? 1 : 2};  \r\n` +
    `int crlf_use(void) { return target_fn(${baseArg + 2}); }\r\n` +
    `  spaces <img src=x> & tab\tGEN ${label}\r\n` +
    `// boundary line 5 ${label}\r\n` +
    `// boundary line 6 ${label}\r\n` +
    `// tail beyond 5-line window ${label}\r\n`
  files['src/last.c'] =
    `// last file ${label}\n` +
    `int second(void) { return ${label === 'A' ? 0 : 1}; }\n` +
    `int last_use(void) { return target_fn(${baseArg + 3}); }`
  const emojiCount = label === 'A' ? longEmojiCount : longEmojiCount - 100
  files['src/long.c'] =
    `int long_use(void) { return target_fn(${baseArg + 4}); }\n` +
    `// ${'😀'.repeat(emojiCount)} LONG_${label}_END\n` +
    `// after long ${label}\n` +
    `int after_long(void) { return 0; }\n`
  files['src/long_before.c'] =
    `// ${'😀'.repeat(emojiCount)} BEFORE_${label}_END\n` +
    `// before line 2 ${label}\n` +
    `int long_before_use(void) { return target_fn(${baseArg + 5}); }\n` +
    `// after ref line 4 ${label}\n` +
    `// after ref line 5 ${label}\n`
  files['src/long_ref.c'] =
    `// before ref line 1 ${label}\n` +
    `int long_ref_use(void) { return target_fn(${baseArg + 6}); } // ${'😀'.repeat(emojiCount)} REF_${label}_END\n` +
    `// after ref line 3 ${label}\n` +
    `// after ref line 4 ${label}\n`
  const many: string[] = []
  for (let i = 0; i < 205; i += 1) {
    many.push(
      `int many_${String(i + 1).padStart(3, '0')}(void) { return target_fn(${baseArg + 100 + i}); } // ${label}\n`,
    )
  }
  files['z_many.c'] = many.join('')
  return files
}

function makeFixture(binary: string): {
  root: string
  repo: string
  indexA: string
  indexB: string
  genA: string
  genB: string
  commitA: string
  commitB: string
} {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-ref-preview-real-'))
  const repo = path.join(root, 'repo')
  const indexA = path.join(root, 'index-a')
  const indexB = path.join(root, 'index-b')
  fs.mkdirSync(repo, { recursive: true })
  git(repo, ['init', '-q'])
  git(repo, ['config', 'user.email', 'xref-ref-preview-real@example.test'])
  git(repo, ['config', 'user.name', 'Xref Ref Preview Real Test'])
  git(repo, ['config', 'core.autocrlf', 'false'])
  git(repo, ['config', 'commit.gpgsign', 'false'])
  for (const [rel, content] of Object.entries(genFiles('A'))) {
    write(repo, rel, content)
  }
  commitAll(repo, 'generation A')
  const commitA = git(repo, ['rev-parse', 'HEAD'])
  runChecked(binary, ['index', repo, '-o', indexA])
  const genA = fs.readFileSync(path.join(indexA, 'CURRENT'), 'utf8').trim()

  for (const [rel, content] of Object.entries(genFiles('B'))) {
    write(repo, rel, content)
  }
  commitAll(repo, 'generation B')
  const commitB = git(repo, ['rev-parse', 'HEAD'])
  runChecked(binary, ['index', repo, '-o', indexB])
  const genB = fs.readFileSync(path.join(indexB, 'CURRENT'), 'utf8').trim()
  expect(genA).not.toBe(genB)

  // Dirty live working tree must never leak into the pinned snapshot.
  write(
    repo,
    'src/defs.c',
    '#include "defs.h"\nint target_fn(int x) { return 999; } // DIRTY LIVE ONLY\n',
  )
  write(
    repo,
    'src/first.c',
    'int first_use(void) { return target_fn(999); } // DIRTY LIVE ONLY\n',
  )
  write(
    repo,
    weirdPath,
    '/* DIRTY LIVE 中文 */\r\nint crlf_use(void) { return target_fn(999); }\r\n',
  )
  return { root, repo, indexA, indexB, genA, genB, commitA, commitB }
}

async function directSymbolId(
  server: Server,
  snapshot: string,
  pathName: string,
  line0: number,
  character: number,
): Promise<number> {
  const response = await fetch(
    `${server.url}/api/v1/xref?path=${encodeURIComponent(pathName)}&line=${line0}&character=${character}&snapshot_id=${encodeURIComponent(snapshot)}`,
  )
  expect(response.status).toBe(200)
  const body = (await response.json()) as { primary_symbol_id?: number }
  expect(typeof body.primary_symbol_id).toBe('number')
  return body.primary_symbol_id as number
}

async function directRefs(
  server: Server,
  snapshot: string,
  symbolId: number,
  limit: number,
  offset = 0,
): Promise<RefsPage> {
  const response = await fetch(
    `${server.url}/api/v1/refs?symbol_id=${symbolId}&limit=${limit}&offset=${offset}&snapshot_id=${encodeURIComponent(snapshot)}`,
  )
  expect(response.status).toBe(200)
  return (await response.json()) as RefsPage
}

function mustFindRef(
  refs: RefLocation[],
  refPath: string,
  line0: number,
): { ref: RefLocation; index: number } {
  const index = refs.findIndex(
    (ref) => ref.path === refPath && ref.start_line === line0,
  )
  expect(index, `missing ref ${refPath}:${line0}`).toBeGreaterThanOrEqual(0)
  return { ref: refs[index], index }
}

async function directWindowOracle(
  server: Server,
  snapshot: string,
  commit: string,
  repo: string,
  refPath: string,
  refLine0: number,
): Promise<FileWindowResponse> {
  const start = Math.max(0, refLine0 - 2)
  const end = refLine0 + 3
  const response = await fetch(
    `${server.url}/api/v1/file?path=${encodeURIComponent(refPath)}&start_line=${start}&end_line=${end}&snapshot_id=${encodeURIComponent(snapshot)}`,
  )
  expect(response.status).toBe(200)
  const oracle = (await response.json()) as FileWindowResponse
  expect(oracle.snapshot_id).toBe(snapshot)
  expect(oracle.path).toBe(refPath)
  expect(oracle.start_line).toBe(start)
  const blobLines = gitBlob(repo, commit, refPath).split('\n')
  const expectedEnd = Math.min(end, blobLines.length)
  expect(oracle.total_lines).toBe(blobLines.length)
  expect(oracle.end_line).toBe(expectedEnd)
  expect(oracle.lines).toEqual(blobLines.slice(start, expectedEnd))
  return oracle
}

function previewRequestLog(page: Page): PreviewRequest[] {
  const requests: PreviewRequest[] = []
  page.on('request', (request) => {
    const raw = request.url()
    const url = new URL(raw)
    if (url.pathname.endsWith('/api/v1/file')) {
      requests.push({ raw, url })
    }
  })
  return requests
}

function assertSinglePreviewRequest(
  request: PreviewRequest | undefined,
  snapshot: string,
  refPath: string,
  start: number,
  end: number,
) {
  expect(request, 'missing preview request').toBeTruthy()
  const url = request!.url
  expect([...url.searchParams.keys()].sort()).toEqual([
    'end_line',
    'path',
    'snapshot_id',
    'start_line',
  ])
  expect(url.searchParams.get('path')).toBe(refPath)
  expect(url.searchParams.get('snapshot_id')).toBe(snapshot)
  expect(url.searchParams.get('start_line')).toBe(String(start))
  expect(url.searchParams.get('end_line')).toBe(String(end))
  expect(request!.raw).toContain(`path=${encodeURIComponent(refPath)}`)
  const doubleEncoded = `path=${encodeURIComponent(encodeURIComponent(refPath))}`
  if (doubleEncoded !== `path=${encodeURIComponent(refPath)}`) {
    expect(request!.raw).not.toContain(doubleEncoded)
  }
  if (refPath === weirdPath) {
    expect(request!.raw).toContain(
      'path=src%2F%E4%B8%AD%E6%96%87%20%E7%A9%BA%E6%A0%BC%2B%25%E5%AD%97%E9%9D%A2%20file.c',
    )
  }
}

async function assertPreviewButton(page: Page, ref: RefLocation, index: number) {
  const button = page.locator('.xref-ref-preview-open').nth(index)
  await expect(button).toBeVisible()
  await expect(button).toHaveJSProperty('tagName', 'BUTTON')
  expect(await button.evaluate((el) => el.closest('button') === el)).toBe(true)
  await expect(button).toHaveAttribute('data-ref-path', ref.path)
  await expect(button).toHaveAttribute('data-ref-line', String(ref.start_line))
  await expect(button).toHaveAttribute(
    'data-ref-character',
    String(ref.start_character),
  )
  const occurrenceKey =
    typeof ref.start_byte === 'number' && typeof ref.end_byte === 'number'
      ? `${ref.path}\n${ref.start_byte}\n${ref.end_byte}`
      : `${ref.path}\n${ref.start_line}\n${ref.start_character}\n${ref.end_line}\n${ref.end_character}`
  await expect(button).toHaveAttribute('data-occurrence-key', occurrenceKey)
}

async function assertRenderedPreview(
  page: Page,
  oracle: FileWindowResponse,
  ref: RefLocation,
) {
  const panel = page.locator('.xref-ref-preview-panel')
  await expect(panel).toHaveCount(1)
  await expect(panel).toBeVisible()
  await expect(panel).toHaveAttribute('data-snapshot-id', oracle.snapshot_id)
  await expect(panel).toHaveAttribute('data-path', oracle.path)
  await expect(panel).toHaveAttribute('data-reference-line', String(ref.start_line))
  await expect(panel).toHaveAttribute(
    'data-reference-character',
    String(ref.start_character),
  )
  await expect(panel.locator('.xref-ref-preview-meta')).toContainText(
    oracle.snapshot_id,
  )
  await expect(panel.locator('.xref-ref-preview-meta')).toContainText(
    oracle.path,
  )
  const rows = panel.locator('.xref-ref-preview-line')
  await expect(rows).toHaveCount(oracle.lines.length)
  for (let i = 0; i < oracle.lines.length; i += 1) {
    const row = rows.nth(i)
    await expect(row.locator('.xref-ref-preview-line-no')).toHaveText(
      String(oracle.start_line + i + 1),
    )
    expect(
      await row.locator('.xref-ref-preview-line-text').evaluate(
        (el) => el.textContent ?? '',
      ),
    ).toBe(oracle.lines[i])
  }
  const startRow = panel.locator('.xref-ref-preview-start')
  if (
    ref.start_line >= oracle.start_line &&
    ref.start_line < oracle.start_line + oracle.lines.length
  ) {
    await expect(startRow).toHaveCount(1)
    await expect(startRow).toHaveAttribute(
      'data-line-number',
      String(ref.start_line + 1),
    )
    await expect(startRow).toContainText('reference start')
  }
  await expect(panel.locator('.xref-ref-preview-error')).toHaveCount(0)
  await expect(panel.locator('.xref-ref-preview-truncated')).toHaveCount(0)
  await expect(panel.locator('img')).toHaveCount(0)
}

async function openPointXref(
  page: Page,
  server: Server,
  snapshot: string,
) {
  await page.goto(
    `${server.url}/?path=src/defs.c&line=2&snapshot_id=${encodeURIComponent(snapshot)}`,
  )
  await expect(page.locator('#filebar')).toContainText('src/defs.c')
  await expect(page.locator('.xref-symbol').first()).toBeVisible()
  await page
    .locator('.xref-symbol')
    .filter({ hasText: 'target_fn' })
    .first()
    .click()
  await expect(page.locator('.xref-refs')).toBeVisible()
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await expect(page.locator('.xref-refs-more')).toBeVisible()
}

let binary = ''
let fixtureRoot = ''
let repo = ''
let indexA = ''
let indexB = ''
let genA = ''
let genB = ''
let commitA = ''
let commitB = ''
let symbolA = 0
let symbolB = 0
let serverA: Server | undefined
let serverB: Server | undefined
let refsA: RefLocation[] = []
let refsB: RefLocation[] = []

test.describe.configure({ mode: 'serial' })

test.beforeAll(async () => {
  binary = binaryPath()
  const staticDir = path.join(repoRoot(), 'web', 'dist')
  if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
    throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
  }
  const fixture = makeFixture(binary)
  fixtureRoot = fixture.root
  repo = fixture.repo
  indexA = fixture.indexA
  indexB = fixture.indexB
  genA = fixture.genA
  genB = fixture.genB
  commitA = fixture.commitA
  commitB = fixture.commitB
  serverA = await startServer(binary, indexA, repo, genA, staticDir)
  serverB = await startServer(binary, indexB, repo, genB, staticDir)
  symbolA = await directSymbolId(serverA, genA, 'src/defs.c', 1, 5)
  symbolB = await directSymbolId(serverB, genB, 'src/defs.c', 1, 5)
  const fullA = await directRefs(serverA, genA, symbolA, 1000, 0)
  expect(fullA.complete).toBe(true)
  expect(fullA.references).toHaveLength(211)
  refsA = fullA.references
  const fullB = await directRefs(serverB, genB, symbolB, 1000, 0)
  expect(fullB.complete).toBe(true)
  expect(fullB.references).toHaveLength(211)
  refsB = fullB.references
})

test.afterAll(async () => {
  await stopServer(serverA)
  await stopServer(serverB)
  if (fixtureRoot) {
    fs.rmSync(fixtureRoot, {
      recursive: true,
      force: true,
      maxRetries: 10,
      retryDelay: 100,
    })
  }
})

test('real-server fixed-pin reference preview matches HTTP oracle and Git blob across first/EOF/CRLF/long windows, preserves Load more order and never changes editor or URL', async ({
  page,
}) => {
  const previews = previewRequestLog(page)
  const page1 = await directRefs(serverA!, genA, symbolA, 200, 0)
  expect(page1.references).toEqual(refsA.slice(0, 200))
  expect(page1.complete).toBe(false)

  const first = mustFindRef(refsA, 'src/first.c', 0)
  const last = mustFindRef(refsA, 'src/last.c', 2)
  const crlf = mustFindRef(refsA, weirdPath, 2)
  const long = mustFindRef(refsA, 'src/long.c', 0)
  const longBefore = mustFindRef(refsA, 'src/long_before.c', 2)
  const longRef = mustFindRef(refsA, 'src/long_ref.c', 1)
  const manyLastIndex = refsA.length - 1
  const manyLast = refsA[manyLastIndex]
  expect(manyLast.path).toBe('z_many.c')
  expect(first.index).toBeLessThan(200)
  expect(last.index).toBeLessThan(200)
  expect(crlf.index).toBeLessThan(200)
  expect(long.index).toBeLessThan(200)
  expect(longBefore.index).toBeLessThan(200)
  expect(longRef.index).toBeLessThan(200)

  await openPointXref(page, serverA!, genA)
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await expect(page.locator('.xref-ref-preview-open')).toHaveCount(200)
  await assertPreviewButton(page, first.ref, first.index)
  await assertPreviewButton(page, crlf.ref, crlf.index)
  await page.waitForTimeout(150)
  previews.length = 0
  expect(previews).toHaveLength(0)

  const urlBefore = page.url()
  const historyBefore = await page.evaluate(() => history.length)
  const filebarBefore = (await page.locator('#filebar').textContent()) ?? ''
  const editorBefore = (await page.locator('.cm-content').textContent()) ?? ''
  expect(editorBefore).toContain('GEN A defs')

  const assertEditorUntouched = async () => {
    expect(page.url()).toBe(urlBefore)
    expect(await page.evaluate(() => history.length)).toBe(historyBefore)
    expect(await page.locator('#filebar').textContent()).toBe(filebarBefore)
    expect(await page.locator('.cm-content').textContent()).toBe(editorBefore)
  }

  // First line of file: requested window [0,3), real HTTP + Git blob parity
  // clamps at EOF (single content line + trailing empty split entry).
  await page.locator('.xref-ref-preview-open').nth(first.index).click()
  const oracleFirst = await directWindowOracle(
    serverA!,
    genA,
    commitA,
    repo,
    'src/first.c',
    0,
  )
  expect(oracleFirst.start_line).toBe(0)
  expect(oracleFirst.end_line).toBe(2)
  expect(oracleFirst.lines).toHaveLength(2)
  expect(oracleFirst.lines[0]).toContain('GEN A first')
  expect(oracleFirst.lines[1]).toBe('')
  expect(oracleFirst.lines.join('\n')).toContain('GEN A first')
  expect(oracleFirst.lines.join('\n')).not.toContain('GEN B')
  expect(oracleFirst.lines.join('\n')).not.toContain('DIRTY LIVE')
  await expect.poll(() => previews.length).toBe(1)
  assertSinglePreviewRequest(previews[0], genA, 'src/first.c', 0, 3)
  await assertRenderedPreview(page, oracleFirst, first.ref)
  await expect(page.locator('.xref-ref-preview-truncated')).toHaveCount(0)
  await assertEditorUntouched()

  // Last line of a no-trailing-newline file: requested end=5 is clamped by EOF
  // to the real response and still marks the reference start line.
  await page.locator('.xref-ref-preview-open').nth(last.index).click()
  const oracleLast = await directWindowOracle(
    serverA!,
    genA,
    commitA,
    repo,
    'src/last.c',
    2,
  )
  expect(oracleLast.start_line).toBe(0)
  expect(oracleLast.end_line).toBe(3)
  expect(oracleLast.lines).toHaveLength(3)
  await expect.poll(() => previews.length).toBe(2)
  assertSinglePreviewRequest(previews[1], genA, 'src/last.c', 0, 5)
  await assertRenderedPreview(page, oracleLast, last.ref)
  await expect(page.locator('.xref-ref-preview-line').last()).toHaveClass(
    /xref-ref-preview-start/,
  )
  await assertEditorUntouched()

  // Space + CJK + literal +%, CRLF raw text, tabs/spaces and HTML-like text:
  // encoding once, exact 5-line window [0,5), Git blob CR trailing bytes intact.
  await page.locator('.xref-ref-preview-open').nth(crlf.index).click()
  const oracleCrlf = await directWindowOracle(
    serverA!,
    genA,
    commitA,
    repo,
    weirdPath,
    2,
  )
  expect(oracleCrlf.lines).toHaveLength(5)
  expect(oracleCrlf.lines.every((line) => line.endsWith('\r'))).toBe(true)
  expect(oracleCrlf.lines.join('\n')).toContain('中文 😀 GEN A')
  expect(oracleCrlf.lines.join('\n')).not.toContain('GEN B')
  expect(oracleCrlf.lines.join('\n')).not.toContain('DIRTY LIVE')
  await expect.poll(() => previews.length).toBe(3)
  assertSinglePreviewRequest(previews[2], genA, weirdPath, 0, 5)
  await assertRenderedPreview(page, oracleCrlf, crlf.ref)
  await expect(page.locator('.xref-ref-preview-panel')).toContainText(
    '<img src=x> & tab',
  )
  await expect(page.locator('.xref-ref-preview-panel img')).toHaveCount(0)
  await assertEditorUntouched()

  // Long line: display stops at <=8192 UTF-8 bytes on a codepoint boundary,
  // marks partial display, and never claims full text or a network limit.
  await page.locator('.xref-ref-preview-open').nth(long.index).click()
  const oracleLong = await directWindowOracle(
    serverA!,
    genA,
    commitA,
    repo,
    'src/long.c',
    0,
  )
  expect(oracleLong.lines).toHaveLength(3)
  await expect.poll(() => previews.length).toBe(4)
  assertSinglePreviewRequest(previews[3], genA, 'src/long.c', 0, 3)
  const longPanel = page.locator('.xref-ref-preview-panel')
  await expect(longPanel.locator('.xref-ref-preview-truncated')).toBeVisible()
  await expect(longPanel.locator('.xref-ref-preview-truncated')).toContainText(
    '8192',
  )
  await expect(longPanel.locator('.xref-ref-preview-truncated')).toContainText(
    'not full text',
  )
  await expect(longPanel.locator('.xref-ref-preview-truncated')).toContainText(
    'not a network response byte limit',
  )
  const displayedLongRows = await longPanel
    .locator('.xref-ref-preview-line-text')
    .evaluateAll((els) => els.map((el) => el.textContent ?? ''))
  expect(displayedLongRows).toHaveLength(2)
  expect(displayedLongRows[0]).toBe(oracleLong.lines[0])
  expect(oracleLong.lines[1].startsWith(displayedLongRows[1])).toBe(true)
  expect(displayedLongRows[1].length).toBeLessThan(oracleLong.lines[1].length)
  expect(displayedLongRows[1]).toMatch(/^\/\/ (?:😀)+$/u)
  expect(displayedLongRows.join('\n')).not.toContain('\uFFFD')
  expect(Buffer.byteLength(displayedLongRows.join('\n'), 'utf8')).toBeLessThanOrEqual(
    8 * 1024,
  )
  await expect(longPanel.locator('.xref-ref-preview-line')).toHaveCount(2)
  await expect(longPanel.locator('.xref-ref-preview-line').first()).toHaveClass(
    /xref-ref-preview-start/,
  )
  await expect(longPanel).not.toContainText('after long A')
  await expect(longPanel.locator('.xref-ref-preview-line-partial')).toHaveCount(1)
  await expect(longPanel.locator('.xref-ref-preview-omitted')).toContainText('3')
  await assertEditorUntouched()

  // A >8 KiB line BEFORE the reference must not hide the reference line:
  // reserve the reference line, keep nearest context, show the long line as
  // an explicit partial display, and mark omitted context explicitly.
  await page.locator('.xref-ref-preview-open').nth(longBefore.index).click()
  const oracleLongBefore = await directWindowOracle(
    serverA!,
    genA,
    commitA,
    repo,
    'src/long_before.c',
    2,
  )
  expect(oracleLongBefore.lines).toHaveLength(5)
  expect(oracleLongBefore.lines[0]).toContain('BEFORE_A_END')
  await expect.poll(() => previews.length).toBe(5)
  assertSinglePreviewRequest(
    previews[4],
    genA,
    'src/long_before.c',
    0,
    5,
  )
  const longBeforePanel = page.locator('.xref-ref-preview-panel')
  const displayedLongBefore = await longBeforePanel
    .locator('.xref-ref-preview-line-text')
    .evaluateAll((els) => els.map((el) => el.textContent ?? ''))
  expect(displayedLongBefore).toHaveLength(4)
  expect(oracleLongBefore.lines[0].startsWith(displayedLongBefore[0])).toBe(
    true,
  )
  expect(displayedLongBefore[0].length).toBeLessThan(
    oracleLongBefore.lines[0].length,
  )
  expect(displayedLongBefore[0]).toMatch(/^\/\/ (?:😀)+$/u)
  expect(displayedLongBefore[1]).toBe(oracleLongBefore.lines[1])
  expect(displayedLongBefore[2]).toBe(oracleLongBefore.lines[2])
  expect(displayedLongBefore[3]).toBe(oracleLongBefore.lines[3])
  expect(displayedLongBefore.join('\n')).not.toContain('\uFFFD')
  expect(
    Buffer.byteLength(displayedLongBefore.join('\n'), 'utf8'),
  ).toBeLessThanOrEqual(8 * 1024)
  const longBeforeRows = longBeforePanel.locator('.xref-ref-preview-line')
  await expect(longBeforeRows).toHaveCount(4)
  expect(
    await longBeforePanel
      .locator('.xref-ref-preview-line-no')
      .allTextContents(),
  ).toEqual(['1', '2', '3', '4'])
  await expect(longBeforeRows.nth(0)).toHaveClass(
    /xref-ref-preview-line-partial/,
  )
  await expect(
    longBeforeRows.nth(0).locator('.xref-ref-preview-line-partial-marker'),
  ).toContainText('line truncated')
  const longBeforeRefRow = longBeforePanel.locator('.xref-ref-preview-start')
  await expect(longBeforeRefRow).toHaveCount(1)
  await expect(longBeforeRefRow).toHaveAttribute('data-line-number', '3')
  await expect(longBeforeRefRow).toContainText(oracleLongBefore.lines[2])
  await expect(longBeforeRefRow).toContainText('reference start')
  await expect(
    longBeforePanel.locator('.xref-ref-preview-truncated'),
  ).toBeVisible()
  await expect(
    longBeforePanel.locator('.xref-ref-preview-omitted'),
  ).toContainText('5')
  await expect(longBeforePanel).not.toContainText(oracleLongBefore.lines[4])
  await expect(
    longBeforePanel.locator('.xref-ref-preview-meta'),
  ).toContainText('displayed lines 1–4')
  await assertEditorUntouched()

  // An overlong reference line itself keeps its real line number and marker,
  // displays a codepoint-safe partial prefix, and explicitly marks all
  // omitted context lines.
  await page.locator('.xref-ref-preview-open').nth(longRef.index).click()
  const oracleLongRef = await directWindowOracle(
    serverA!,
    genA,
    commitA,
    repo,
    'src/long_ref.c',
    1,
  )
  expect(oracleLongRef.lines).toHaveLength(4)
  expect(oracleLongRef.lines[1]).toContain('REF_A_END')
  await expect.poll(() => previews.length).toBe(6)
  assertSinglePreviewRequest(previews[5], genA, 'src/long_ref.c', 0, 4)
  const longRefPanel = page.locator('.xref-ref-preview-panel')
  const displayedLongRef = await longRefPanel
    .locator('.xref-ref-preview-line-text')
    .evaluateAll((els) => els.map((el) => el.textContent ?? ''))
  expect(displayedLongRef).toHaveLength(1)
  expect(oracleLongRef.lines[1].startsWith(displayedLongRef[0])).toBe(true)
  expect(displayedLongRef[0].length).toBeLessThan(oracleLongRef.lines[1].length)
  expect(displayedLongRef[0]).not.toContain('\uFFFD')
  expect(Buffer.byteLength(displayedLongRef[0], 'utf8')).toBeLessThanOrEqual(
    8 * 1024,
  )
  const longRefRow = longRefPanel.locator('.xref-ref-preview-line')
  await expect(longRefRow).toHaveCount(1)
  await expect(longRefRow).toHaveAttribute('data-line-number', '2')
  await expect(longRefRow).toHaveClass(/xref-ref-preview-start/)
  await expect(longRefRow).toHaveClass(/xref-ref-preview-line-partial/)
  await expect(
    longRefRow.locator('.xref-ref-preview-line-partial-marker'),
  ).toContainText('line truncated')
  await expect(
    longRefPanel.locator('.xref-ref-preview-truncated'),
  ).toBeVisible()
  await expect(longRefPanel.locator('.xref-ref-preview-omitted')).toContainText(
    '1, 3, 4',
  )
  await expect(longRefPanel).not.toContainText(oracleLongRef.lines[0])
  await expect(longRefPanel).not.toContainText(oracleLongRef.lines[2])
  await expect(longRefPanel).not.toContainText(oracleLongRef.lines[3])
  await expect(
    longRefPanel.locator('.xref-ref-preview-meta'),
  ).toContainText('displayed lines 2')
  await assertEditorUntouched()

  // Explicit Load more keeps all original rows/order and invalidates the open
  // preview; a page-2 row previews from the same fixed pin afterwards.
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-ref-row')).toHaveCount(211)
  await expect(page.locator('.xref-refs-more')).toHaveCount(0)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  const renderedLocations = await page
    .locator('.xref-ref-row .xref-ref .xref-ref-loc')
    .allTextContents()
  expect(renderedLocations).toEqual(
    refsA.map(
      (ref) =>
        `${ref.path}:${ref.start_line + 1}:${ref.start_character + 1}`,
    ),
  )
  await assertEditorUntouched()

  await assertPreviewButton(page, manyLast, manyLastIndex)
  await page.locator('.xref-ref-preview-open').nth(manyLastIndex).click()
  const oracleMany = await directWindowOracle(
    serverA!,
    genA,
    commitA,
    repo,
    manyLast.path,
    manyLast.start_line,
  )
  await expect.poll(() => previews.length).toBe(7)
  assertSinglePreviewRequest(
    previews[6],
    genA,
    manyLast.path,
    Math.max(0, manyLast.start_line - 2),
    manyLast.start_line + 3,
  )
  await assertRenderedPreview(page, oracleMany, manyLast)
  await assertEditorUntouched()

  // Original ref button still navigates to the pinned reference location.
  await page.locator('.xref-ref-row .xref-ref').nth(crlf.index).click()
  await expect(page.locator('#filebar')).toContainText(weirdPath)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  const navigated = new URL(page.url())
  expect(navigated.pathname.startsWith('/')).toBe(true)
  expect(navigated.searchParams.get('path')).toBe(weirdPath)
  expect(navigated.searchParams.get('snapshot_id')).toBe(genA)
  expect(navigated.searchParams.get('line')).toBe('3')
})

test('real-server generation B pin, old pin, 200 wrong generation, real 409/404/500 and out-of-range states retry the same pinned row without fallback', async ({
  page,
}) => {
  const previews = previewRequestLog(page)
  const firstB = mustFindRef(refsB, 'src/first.c', 0)
  const crlfB = mustFindRef(refsB, weirdPath, 2)

  await openPointXref(page, serverB!, genB)
  await page.waitForTimeout(100)
  previews.length = 0
  const urlBefore = page.url()
  const historyBefore = await page.evaluate(() => history.length)
  const filebarBefore = (await page.locator('#filebar').textContent()) ?? ''
  const editorBefore = (await page.locator('.cm-content').textContent()) ?? ''
  expect(editorBefore).toContain('GEN B defs')
  expect(editorBefore).not.toContain('GEN A')
  expect(editorBefore).not.toContain('DIRTY LIVE')

  const oracleFirstB = await directWindowOracle(
    serverB!,
    genB,
    commitB,
    repo,
    'src/first.c',
    0,
  )
  const oracleCrlfB = await directWindowOracle(
    serverB!,
    genB,
    commitB,
    repo,
    weirdPath,
    2,
  )
  expect(oracleFirstB.lines.join('\n')).toContain('GEN B first')
  expect(oracleFirstB.lines.join('\n')).not.toContain('GEN A')
  expect(oracleFirstB.lines.join('\n')).not.toContain('DIRTY LIVE')
  expect(oracleCrlfB.lines.join('\n')).toContain('GEN B')
  expect(oracleCrlfB.lines.join('\n')).not.toContain('GEN A')
  expect(oracleCrlfB.lines.join('\n')).not.toContain('DIRTY LIVE')

  await page.locator('.xref-ref-preview-open').nth(firstB.index).click()
  await expect.poll(() => previews.length).toBe(1)
  assertSinglePreviewRequest(previews[0], genB, 'src/first.c', 0, 3)
  await assertRenderedPreview(page, oracleFirstB, firstB.ref)
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)
  expect(await page.locator('#filebar').textContent()).toBe(filebarBefore)
  expect(await page.locator('.cm-content').textContent()).toBe(editorBefore)

  type FaultKind =
    | 'wrong-pin-200'
    | 'wrong-pin-409'
    | 'internal-500'
    | 'not-found-404'
    | 'short-window'
  let fault: { kind: FaultKind; path: string; armed: boolean } | null = null
  let faultAttempts: string[] = []
  const handler = async (route: Route) => {
    const request = route.request()
    const url = new URL(request.url())
    if (!url.pathname.endsWith('/api/v1/file')) {
      await route.continue()
      return
    }
    if (fault && url.searchParams.get('path') === fault.path) {
      faultAttempts.push(url.toString())
      if (fault.armed) {
        fault.armed = false
        if (fault.kind === 'wrong-pin-200') {
          await route.fulfill({
            status: 200,
            contentType: 'application/json',
            body: JSON.stringify({
              ...oracleFirstB,
              snapshot_id: genA,
              lines: ['WRONG GENERATION SHOULD NOT SHOW'],
            }),
          })
          return
        }
        if (fault.kind === 'wrong-pin-409') {
          const modified = new URL(url.toString())
          modified.searchParams.set('snapshot_id', genA)
          await route.continue({ url: modified.toString() })
          return
        }
        if (fault.kind === 'internal-500') {
          await route.fulfill({
            status: 500,
            contentType: 'application/json',
            body: JSON.stringify({
              error: 'temporary reference preview store failure',
              code: 'internal',
            }),
          })
          return
        }
        if (fault.kind === 'not-found-404') {
          const modified = new URL(url.toString())
          modified.searchParams.set('path', 'src/does-not-exist-in-snapshot.c')
          await route.continue({ url: modified.toString() })
          return
        }
        if (fault.kind === 'short-window') {
          await route.fulfill({
            status: 200,
            contentType: 'application/json',
            body: JSON.stringify({
              ...oracleCrlfB,
              end_line: oracleCrlfB.start_line + 2,
              lines: oracleCrlfB.lines.slice(0, 2),
            }),
          })
          return
        }
      }
    }
    await route.continue()
  }
  await page.route('**/api/v1/file**', handler)

  const assertSameRowRetry = async (
    pathName: string,
    rowIndex: number,
    oracle: FileWindowResponse,
    ref: RefLocation,
    errorClass: RegExp,
    errorCode: string,
    httpStatus: string | null,
    expectedMessage: string | RegExp,
  ) => {
    await page.locator('.xref-ref-preview-open').nth(rowIndex).click()
    const error = page.locator('.xref-ref-preview-error')
    await expect(error).toBeVisible()
    await expect(error).toHaveClass(errorClass)
    await expect(error).toHaveAttribute('data-error-code', errorCode)
    if (httpStatus !== null) {
      await expect(error).toHaveAttribute('data-http-status', httpStatus)
    } else {
      expect(await error.getAttribute('data-http-status')).toBeNull()
    }
    await expect(error).toContainText(expectedMessage)
    await expect(page.locator('.xref-ref-preview-line')).toHaveCount(0)
    await expect(page.locator('.xref-ref-preview-empty')).toHaveCount(0)
    await expect(page.locator('.xref-ref-preview-panel')).not.toContainText(
      'WRONG GENERATION SHOULD NOT SHOW',
    )
    expect(faultAttempts).toHaveLength(1)
    const firstAttempt = faultAttempts[0]
    const start = Math.max(0, ref.start_line - 2)
    const end = ref.start_line + 3
    assertSinglePreviewRequest(
      { raw: firstAttempt, url: new URL(firstAttempt) },
      genB,
      pathName,
      start,
      end,
    )

    await page.locator('.xref-ref-preview-retry').click()
    await expect(page.locator('.xref-ref-preview-line')).toHaveCount(
      oracle.lines.length,
    )
    await expect(error).toHaveCount(0)
    await assertRenderedPreview(page, oracle, ref)
    await expect.poll(() => faultAttempts.length).toBe(2)
    expect(faultAttempts[1]).toBe(firstAttempt)
    expect(page.url()).toBe(urlBefore)
    expect(await page.evaluate(() => history.length)).toBe(historyBefore)
    expect(await page.locator('#filebar').textContent()).toBe(filebarBefore)
    expect(await page.locator('.cm-content').textContent()).toBe(editorBefore)
    const panel = page.locator('.xref-ref-preview-panel')
    await expect(panel).toHaveCount(1)
  }

  // 200 response with a different snapshot id: explicit mismatch, no content,
  // requested pin shown, retry sends exactly the same row request.
  fault = { kind: 'wrong-pin-200', path: 'src/first.c', armed: true }
  faultAttempts = []
  await assertSameRowRetry(
    'src/first.c',
    firstB.index,
    oracleFirstB,
    firstB.ref,
    /xref-ref-preview-snapshot-mismatch/,
    'snapshot_mismatch',
    '409',
    'No fallback to the current snapshot was performed',
  )

  // Real server 409 for a different pin, then same-row retry succeeds on B.
  fault = { kind: 'wrong-pin-409', path: 'src/first.c', armed: true }
  faultAttempts = []
  await page.locator('.xref-ref-preview-open').nth(firstB.index).click()
  const mismatch = page.locator('.xref-ref-preview-error')
  await expect(mismatch).toHaveClass(/xref-ref-preview-snapshot-mismatch/)
  await expect(mismatch).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(mismatch).toHaveAttribute('data-http-status', '409')
  await expect(mismatch).toContainText(
    'No fallback to the current snapshot was performed',
  )
  await expect(mismatch).toContainText(genB)
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(0)
  await expect(page.locator('.xref-ref-preview-empty')).toHaveCount(0)
  expect(faultAttempts).toHaveLength(1)
  const real409Attempt = faultAttempts[0]
  await page.locator('.xref-ref-preview-retry').click()
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(
    oracleFirstB.lines.length,
  )
  await assertRenderedPreview(page, oracleFirstB, firstB.ref)
  await expect.poll(() => faultAttempts.length).toBe(2)
  expect(faultAttempts[1]).toBe(real409Attempt)
  expect(faultAttempts[1]).toContain(`snapshot_id=${encodeURIComponent(genB)}`)

  // 500 transient error is explicit and the same pinned row retries to real B.
  fault = { kind: 'internal-500', path: 'src/first.c', armed: true }
  faultAttempts = []
  await assertSameRowRetry(
    'src/first.c',
    firstB.index,
    oracleFirstB,
    firstB.ref,
    /xref-ref-preview-error/,
    'internal',
    '500',
    'HTTP 500',
  )

  // 404 unavailable path comes from the real server (route rewrites only the
  // path) and retry restores the original pinned source request.
  fault = { kind: 'not-found-404', path: 'src/first.c', armed: true }
  faultAttempts = []
  await assertSameRowRetry(
    'src/first.c',
    firstB.index,
    oracleFirstB,
    firstB.ref,
    /xref-ref-preview-not-found/,
    'not_found',
    '404',
    'HTTP 404',
  )

  // 200 window that does not include the reference start line is explicit
  // out_of_range, never an empty success; retry restores the 5-line window.
  fault = { kind: 'short-window', path: weirdPath, armed: true }
  faultAttempts = []
  await page.locator('.xref-ref-preview-open').nth(crlfB.index).click()
  const shortError = page.locator('.xref-ref-preview-error')
  await expect(shortError).toHaveClass(/xref-ref-preview-out-of-range/)
  await expect(shortError).toHaveAttribute('data-error-code', 'out_of_range')
  await expect(shortError).toContainText('Reference start line 3')
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(0)
  await expect(page.locator('.xref-ref-preview-empty')).toHaveCount(0)
  expect(faultAttempts).toHaveLength(1)
  const shortAttempt = faultAttempts[0]
  await page.locator('.xref-ref-preview-retry').click()
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(
    oracleCrlfB.lines.length,
  )
  await assertRenderedPreview(page, oracleCrlfB, crlfB.ref)
  await expect.poll(() => faultAttempts.length).toBe(2)
  expect(faultAttempts[1]).toBe(shortAttempt)

  // Old pinned URL on the newer server remains unavailable with zero preview
  // requests and no CURRENT fallback.
  await page.unroute('**/api/v1/file**', handler)
  previews.length = 0
  await page.goto(
    `${serverB!.url}/?path=src/defs.c&line=2&snapshot_id=${encodeURIComponent(genA)}`,
  )
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('.xref-ref-preview-open')).toHaveCount(0)
  await page.waitForTimeout(150)
  expect(previews).toHaveLength(0)
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)
})

test('real-server reference preview pending ownership drops across rows, same-row repeat, close focus, relationships, history and Load more', async ({
  page,
}) => {
  const previews = previewRequestLog(page)
  const first = mustFindRef(refsA, 'src/first.c', 0)
  const crlf = mustFindRef(refsA, weirdPath, 2)
  await openPointXref(page, serverA!, genA)
  await page.waitForTimeout(100)
  previews.length = 0
  const urlBefore = page.url()
  const historyBefore = await page.evaluate(() => history.length)
  const editorBefore = (await page.locator('.cm-content').textContent()) ?? ''
  const oracleFirst = await directWindowOracle(
    serverA!,
    genA,
    commitA,
    repo,
    'src/first.c',
    0,
  )
  const oracleCrlf = await directWindowOracle(
    serverA!,
    genA,
    commitA,
    repo,
    weirdPath,
    2,
  )

  interface Gate {
    promise: Promise<void>
    started: Promise<void>
    release: () => void
    markStarted: () => void
  }
  const makeGate = (): Gate => {
    let release!: () => void
    let mark!: () => void
    const promise = new Promise<void>((resolve) => {
      release = resolve
    })
    const started = new Promise<void>((resolve) => {
      mark = resolve
    })
    return {
      promise,
      started,
      release,
      markStarted: mark,
    }
  }
  const gates = new Map<string, Gate>()
  const handler = async (route: Route) => {
    const url = new URL(route.request().url())
    if (url.pathname.endsWith('/api/v1/file')) {
      const gate = gates.get(`src/first.c`)
      if (gate) {
        gates.delete('src/first.c')
        gate.markStarted()
        await gate.promise
      }
    }
    try {
      await route.continue()
    } catch {
      // A deliberate Back/close may cancel a stale request; stale route
      // continuation failures are not product responses.
    }
  }
  await page.route('**/api/v1/file**', handler)
  const previewButton = (index: number) =>
    page.locator('.xref-ref-preview-open').nth(index)

  // Pending row A -> row B: B wins, late A response never replaces it.
  const gateAB = makeGate()
  gates.set('src/first.c', gateAB)
  await previewButton(first.index).click()
  await gateAB.started
  await expect(page.locator('.xref-ref-preview-loading')).toBeVisible()
  await previewButton(crlf.index).click()
  await expect(page.locator('.xref-ref-preview-panel')).toContainText(weirdPath)
  await assertRenderedPreview(page, oracleCrlf, crlf.ref)
  gateAB.release()
  await page.waitForTimeout(200)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(1)
  await expect(page.locator('.xref-ref-preview-panel')).toContainText(weirdPath)
  await expect(page.locator('.xref-ref-preview-panel')).not.toContainText(
    'src/first.c',
  )

  // Same-row repeated click drops the first pending request; only one panel
  // remains and the newer explicit request is usable.
  const gateRepeat = makeGate()
  gates.set('src/first.c', gateRepeat)
  await previewButton(first.index).click()
  await gateRepeat.started
  await expect(page.locator('.xref-ref-preview-loading')).toBeVisible()
  await previewButton(first.index).click()
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(1)
  await expect(page.locator('.xref-ref-preview-line')).toHaveCount(
    oracleFirst.lines.length,
  )
  await assertRenderedPreview(page, oracleFirst, first.ref)
  gateRepeat.release()
  await page.waitForTimeout(200)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(1)
  await expect(page.locator('.xref-ref-preview-panel')).toContainText(
    'GEN A first',
  )
  await assertRenderedPreview(page, oracleFirst, first.ref)

  // Pending -> Close drops request, removes panel and restores focus to the
  // still-connected Preview entry.
  const gateClose = makeGate()
  gates.set('src/first.c', gateClose)
  await previewButton(first.index).click()
  await gateClose.started
  await expect(page.locator('.xref-ref-preview-loading')).toBeVisible()
  await page.locator('.xref-ref-preview-close').click()
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await expect(previewButton(first.index)).toBeFocused()
  gateClose.release()
  await page.waitForTimeout(200)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('GEN A first')

  // Pending -> relationships panel replaces right-side ownership; late
  // preview response does not revive; closing relationships leaves Preview
  // and #129 behavior working.
  const gateRel = makeGate()
  gates.set('src/first.c', gateRel)
  await previewButton(first.index).click()
  await gateRel.started
  await page.locator('.xref-relationships-open').click()
  await expect(page.locator('.xref-relationships-panel')).toBeVisible()
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  gateRel.release()
  await page.waitForTimeout(200)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-panel')).toBeVisible()
  await page.locator('.xref-relationships-close').click()
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  await previewButton(first.index).click()
  await expect(page.locator('.xref-ref-preview-panel')).toContainText(
    'GEN A first',
  )
  await assertRenderedPreview(page, oracleFirst, first.ref)
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)

  // Pending -> File history panel replaces the right side; stale preview does
  // not revive; closing history still allows a fresh Preview.
  const gateHist = makeGate()
  gates.set('src/first.c', gateHist)
  await previewButton(first.index).click()
  await gateHist.started
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-panel')).toBeVisible()
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  gateHist.release()
  await page.waitForTimeout(200)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await expect(page.locator('.file-history-panel')).toBeVisible()
  await page.locator('.file-history-close').click()
  await expect(page.locator('.file-history-panel')).toHaveCount(0)
  // Closing file history intentionally clears the right-side xref detail;
  // reopen the point xref explicitly and verify Preview is usable again.
  await page
    .locator('.xref-symbol')
    .filter({ hasText: 'target_fn' })
    .first()
    .click()
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await previewButton(first.index).click()
  await expect(page.locator('.xref-ref-preview-panel')).toContainText(
    'GEN A first',
  )
  const urlAfterReopen = page.url()
  const historyAfterReopen = await page.evaluate(() => history.length)
  expect(await page.locator('.cm-content').textContent()).toBe(editorBefore)

  // Pending -> refs Load more invalidates stale preview; list grows without
  // reorder; the stale response never revives after pagination completes.
  const gateMore = makeGate()
  gates.set('src/first.c', gateMore)
  await previewButton(first.index).click()
  await gateMore.started
  await expect(page.locator('.xref-ref-preview-loading')).toBeVisible()
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-ref-row')).toHaveCount(211)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  gateMore.release()
  await page.waitForTimeout(200)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  const locations = await page
    .locator('.xref-ref-row .xref-ref .xref-ref-loc')
    .allTextContents()
  expect(locations).toEqual(
    refsA.map(
      (ref) =>
        `${ref.path}:${ref.start_line + 1}:${ref.start_character + 1}`,
    ),
  )
  await previewButton(first.index).click()
  await expect(page.locator('.xref-ref-preview-panel')).toContainText(
    'GEN A first',
  )

  expect(page.url()).toBe(urlAfterReopen)
  expect(await page.evaluate(() => history.length)).toBe(historyAfterReopen)
  expect(await page.locator('.cm-content').textContent()).toBe(editorBefore)
  expect(previews.length).toBeGreaterThan(0)
})
