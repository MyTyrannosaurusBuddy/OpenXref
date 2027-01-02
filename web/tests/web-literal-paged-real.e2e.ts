import { expect, test, type Page } from '@playwright/test'
import { spawn, spawnSync, type ChildProcess } from 'node:child_process'
import fs from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'
import {
  validateLiteralPagedResponse,
  type LiteralPagedResponse,
} from '../src/literalPagedSearch'

// Issue #317 real Git A/B + actual TCP `xref serve` + real Chromium acceptance
// for Web Literal (paged) search. Every page in the main tests comes from the
// real Rust HTTP server; hit fields are compared with an independent raw Git
// blob oracle computed here.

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

function runChecked(command: string, args: string[], cwd?: string): string {
  const result = spawnSync(command, args, {
    cwd,
    encoding: 'utf8',
    timeout: 120_000,
    maxBuffer: 64 * 1024 * 1024,
  })
  if (result.status !== 0) {
    throw new Error(
      `${command} ${args.join(' ')} failed (${result.status}):\nstdout:\n${result.stdout}\nstderr:\n${result.stderr}`,
    )
  }
  return (result.stdout ?? '').trim()
}

function git(repo: string, args: string[], env: Record<string, string> = {}): string {
  const result = spawnSync('git', ['-C', repo, ...args], {
    encoding: 'utf8',
    timeout: 60_000,
    maxBuffer: 64 * 1024 * 1024,
    env: { ...process.env, ...env },
  })
  if (result.status !== 0) {
    throw new Error(
      `git -C ${repo} ${args.join(' ')} failed (${result.status}): ${result.stderr}`,
    )
  }
  return (result.stdout ?? '').trim()
}

function gitBlob(repo: string, commit: string, relPath: string): string {
  const result = spawnSync(
    'git',
    ['-C', repo, '-c', 'core.quotepath=false', 'show', `${commit}:${relPath}`],
    {
      encoding: 'utf8',
      timeout: 30_000,
      maxBuffer: 32 * 1024 * 1024,
    },
  )
  if (result.status !== 0) {
    throw new Error(
      `git show ${commit}:${relPath} failed (${result.status}): ${result.stderr}`,
    )
  }
  return result.stdout
}

function write(repo: string, rel: string, content: string) {
  const file = path.join(repo, rel)
  fs.mkdirSync(path.dirname(file), { recursive: true })
  fs.writeFileSync(file, content, 'utf8')
}

function commitAll(repo: string, message: string, timestamp: string): string {
  git(repo, ['add', '-A'])
  git(repo, ['commit', '-q', '-m', message], {
    GIT_AUTHOR_DATE: `${timestamp} +0000`,
    GIT_COMMITTER_DATE: `${timestamp} +0000`,
  })
  return git(repo, ['rev-parse', 'HEAD'])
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
  const child = spawn(
    binary,
    [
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
    ],
    { stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true },
  )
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
      // not listening yet
    }
    if (Date.now() > deadline) {
      child.kill()
      throw new Error(`xref serve did not become healthy:\n${output}`)
    }
    await new Promise((resolve) => setTimeout(resolve, 100))
  }
}

async function stopServer(child: ChildProcess | undefined) {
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

const DENSE_PATH = 'a_dense/dense.txt'
const UNICODE_PATH = 'c_unicode/unicode.txt'
const BULK_PATHS = Array.from(
  { length: 11 },
  (_, index) => `b_bulk/bulk_${String(index).padStart(2, '0')}.txt`,
)
const UNICODE_A = [
  '标题 😀 prefix \u212Aelvin_needle suffix',
  '中文 \u017Fhared_needle tail',
  'literal +100%_needle value',
  'café_needle composed',
  'cafe\u0301_needle decomposed',
  'phrase needle target',
  'CRLF_前缀_needle 😀',
  'second_needle',
].join('\r\n') + '\r\n'
const UNICODE_B =
  UNICODE_A + 'only_in_generation_b_needle\n'
const DIRTY_LIVE_NEEDLE = 'dirty_live_only_needle'
const UNICODE_A_LINES = UNICODE_A.split('\r\n')

function denseContent(): string {
  return (
    Array.from(
      { length: 1250 },
      (_, index) => `dense_needle row_${String(index).padStart(4, '0')}`,
    ).join('\n') + '\n'
  )
}

function bulkContent(fileIndex: number): string {
  return (
    Array.from(
      { length: 1000 },
      (_, lineIndex) =>
        `bulk_needle f${String(fileIndex).padStart(2, '0')}_${String(lineIndex).padStart(4, '0')}`,
    ).join('\n') + '\n'
  )
}

interface BlobEntry {
  path: string
  content: string
}

interface OracleHit {
  path: string
  kind: 'match'
  text: string
  start_byte: number
  end_byte: number
  line: number
  col: number
  highlight_start: number | null
  highlight_end: number | null
}

function compareUtf8(left: string, right: string): number {
  return Buffer.compare(Buffer.from(left, 'utf8'), Buffer.from(right, 'utf8'))
}

function escapeRegExp(text: string): string {
  return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
}

// Independent raw blob oracle: walks raw `git show` UTF-8 content line by line
// and computes byte offsets, 1-based UTF-8 byte col, snippet and 0-based
// half-open UTF-16 highlight units. Fixture lines are all <=200 bytes and no
// trailing whitespace, matching the legacy shared snippet contract.
function literalOracle(
  blobs: BlobEntry[],
  literal: string,
  caseSensitive = false,
): OracleHit[] {
  const hits: OracleHit[] = []
  const pattern = new RegExp(escapeRegExp(literal), caseSensitive ? 'gu' : 'giu')
  for (const blob of blobs) {
    const lines = blob.content.split('\n')
    let lineStartByte = 0
    for (let lineIndex = 0; lineIndex < lines.length; lineIndex += 1) {
      const rawLine = lines[lineIndex]
      const lineText = rawLine.replace(/\r+$/, '')
      const snippetLine = lineText.trimEnd()
      if (snippetLine !== lineText) {
        throw new Error('fixture oracle expects no trailing whitespace on lines')
      }
      pattern.lastIndex = 0
      for (const match of lineText.matchAll(pattern)) {
        if (match.index === undefined) continue
        const matchText = match[0]
        const startByteInLine = Buffer.byteLength(lineText.slice(0, match.index), 'utf8')
        const endByteInLine = startByteInLine + Buffer.byteLength(matchText, 'utf8')
        hits.push({
          path: blob.path,
          kind: 'match',
          text: snippetLine,
          start_byte: lineStartByte + startByteInLine,
          end_byte: lineStartByte + endByteInLine,
          line: lineIndex + 1,
          col: startByteInLine + 1,
          highlight_start: match.index,
          highlight_end: match.index + matchText.length,
        })
      }
      lineStartByte += Buffer.byteLength(rawLine, 'utf8') + (lineIndex < lines.length - 1 ? 1 : 0)
    }
  }
  hits.sort(
    (a, b) =>
      compareUtf8(a.path, b.path) ||
      a.start_byte - b.start_byte ||
      a.end_byte - b.end_byte,
  )
  return hits
}

function compareOracleFields(actual: unknown, expected: OracleHit[]) {
  const body = actual as LiteralPagedResponse
  expect(body.hits).toEqual(expected)
}

interface FixtureState {
  tempRoot: string
  repo: string
  index: string
  genA: string
  genB: string
  commitA: string
  blobsA: BlobEntry[]
  mountRepo: string
  mountIndex: string
  genMount: string
}

function buildFixture(binary: string): FixtureState {
  const tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-web-literal-paged-real-'))
  const repo = path.join(tempRoot, 'repo')
  const index = path.join(tempRoot, 'index')
  fs.mkdirSync(repo, { recursive: true })
  git(repo, ['init', '-q'])
  git(repo, ['config', 'user.email', 'web-literal@example.test'])
  git(repo, ['config', 'user.name', 'Web Literal Paged Test'])
  git(repo, ['config', 'core.autocrlf', 'false'])
  git(repo, ['config', 'commit.gpgsign', 'false'])
  write(repo, DENSE_PATH, denseContent())
  for (let i = 0; i < BULK_PATHS.length; i += 1) write(repo, BULK_PATHS[i], bulkContent(i))
  write(repo, UNICODE_PATH, UNICODE_A)
  const commitA = commitAll(repo, 'fixture A', '1700010000')
  runChecked(binary, ['index', repo, '-o', index])
  const genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
  write(repo, UNICODE_PATH, UNICODE_B)
  const commitB = commitAll(repo, 'fixture B', '1700010100')
  expect(commitB).not.toBe(commitA)
  runChecked(binary, ['index', repo, '-o', index])
  const genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
  expect(genB).not.toBe(genA)
  // Dirty live worktree after both fixed generations are captured.
  fs.appendFileSync(
    path.join(repo, UNICODE_PATH),
    `/* ${DIRTY_LIVE_NEEDLE} not captured in A or B */\n`,
    'utf8',
  )
  const blobsA: BlobEntry[] = []
  for (const rel of [DENSE_PATH, ...BULK_PATHS, UNICODE_PATH]) {
    blobsA.push({ path: rel, content: gitBlob(repo, commitA, rel) })
  }
  blobsA.sort((a, b) => compareUtf8(a.path, b.path))

  // Small real multi-mount workspace for the Literal URL mount-scope
  // restoration checks (explicit mount, verified catalog, Full restore).
  const mountRepo = path.join(tempRoot, 'mount-repo')
  const mountIndex = path.join(tempRoot, 'index-mount')
  write(
    mountRepo,
    '.repo/manifest.xml',
    [
      '<manifest>',
      '  <project name="shared/project" path="m1" revision="declared/m1"/>',
      '</manifest>',
      '',
    ].join('\n'),
  )
  const mountProject = path.join(mountRepo, 'm1')
  fs.mkdirSync(mountProject, { recursive: true })
  write(
    mountProject,
    'src/a.txt',
    'needle one in explicit mount\nneedle two in explicit mount\n',
  )
  git(mountProject, ['init', '-q'])
  git(mountProject, ['config', 'user.email', 'web-literal-mount@example.test'])
  git(mountProject, ['config', 'user.name', 'Web Literal Mount Test'])
  git(mountProject, ['config', 'core.autocrlf', 'false'])
  git(mountProject, ['config', 'commit.gpgsign', 'false'])
  commitAll(mountProject, 'mount initial', '1700010200')
  runChecked(binary, ['index', mountRepo, '-o', mountIndex])
  const genMount = fs.readFileSync(path.join(mountIndex, 'CURRENT'), 'utf8').trim()

  return {
    tempRoot,
    repo,
    index,
    genA,
    genB,
    commitA,
    blobsA,
    mountRepo,
    mountIndex,
    genMount,
  }
}

interface PageRecord {
  url: URL
  rawUrl: string
}

function recordLiteralRequests(page: Page): PageRecord[] {
  const out: PageRecord[] = []
  page.on('request', (request) => {
    const rawUrl = request.url()
    const url = new URL(rawUrl)
    if (url.pathname === '/api/v1/search/literal') {
      out.push({ url, rawUrl })
    }
  })
  return out
}

function isLiteralResponse(response: { url(): string; request(): { method(): string } }) {
  return (
    new URL(response.url()).pathname === '/api/v1/search/literal' &&
    response.request().method() === 'GET'
  )
}

async function openReadyPage(page: Page, baseUrl: string) {
  await page.goto(`${baseUrl}/`)
  await expect(page.locator('#stats')).toContainText('files')
  await expect
    .poll(() =>
      page.locator('#search-mode-literal-paged').evaluate((el: HTMLOptionElement) => ({
        disabled: el.disabled,
        hidden: el.hidden,
      })),
    )
    .toEqual({ disabled: false, hidden: false })
  await page.selectOption('#search-mode', 'literal-paged')
  await expect(page.locator('#literal-page-limit-wrap')).toBeVisible()
}

async function submitQuery(
  page: Page,
  query: string,
  opts: { expectResponse?: boolean } = {},
): Promise<{ response: Awaited<ReturnType<Page['waitForResponse']>>; body: LiteralPagedResponse }> {
  if (opts.expectResponse === false) {
    await page.locator('#search').fill(query)
    await page.locator('#search').press('Enter')
    return {
      response: null as unknown as Awaited<ReturnType<Page['waitForResponse']>>,
      body: null as unknown as LiteralPagedResponse,
    }
  }
  await page.locator('#search').fill(query)
  const responsePromise = page.waitForResponse(isLiteralResponse)
  await page.locator('#search').press('Enter')
  const response = await responsePromise
  expect(response.status()).toBe(200)
  const body = (await response.json()) as LiteralPagedResponse
  return { response, body }
}

async function waitNextPage(
  page: Page,
): Promise<{ response: Awaited<ReturnType<Page['waitForResponse']>>; body: LiteralPagedResponse }> {
  const responsePromise = page.waitForResponse(isLiteralResponse)
  const button = page.locator('.literal-paged-more')
  await button.focus()
  await page.keyboard.press('Enter')
  const response = await responsePromise
  expect(response.status()).toBe(200)
  return { response, body: (await response.json()) as LiteralPagedResponse }
}

async function domRows(page: Page) {
  return page.locator('.literal-paged-hit').evaluateAll((rows) =>
    rows.map((row) => {
      const el = row as HTMLElement
      return {
        path: el.dataset.path ?? '',
        line: Number(el.dataset.line ?? '0'),
        byteCol: Number(el.dataset.byteCol ?? '0'),
        startByte: Number(el.dataset.startByte ?? '0'),
        endByte: Number(el.dataset.endByte ?? '0'),
        text: row.querySelector('.tx')?.textContent ?? '',
        mark: row.querySelector('mark')?.textContent ?? null,
      }
    }),
  )
}

function expectDomMatchesHits(
  rows: Awaited<ReturnType<typeof domRows>>,
  hits: OracleHit[],
) {
  expect(rows.map((row) => row.path)).toEqual(hits.map((hit) => hit.path))
  expect(rows.map((row) => row.line)).toEqual(hits.map((hit) => hit.line))
  expect(rows.map((row) => row.byteCol)).toEqual(hits.map((hit) => hit.col))
  expect(rows.map((row) => row.text)).toEqual(hits.map((hit) => hit.text))
  expect(rows.map((row) => row.startByte)).toEqual(hits.map((hit) => hit.start_byte))
  expect(rows.map((row) => row.endByte)).toEqual(hits.map((hit) => hit.end_byte))
  expect(rows.map((row) => row.mark)).toEqual(
    hits.map((hit) =>
      hit.highlight_start === null || hit.highlight_end === null
        ? null
        : hit.text.slice(hit.highlight_start, hit.highlight_end),
    ),
  )
}

test.describe.serial('real Git/TCP/Chromium Web Literal (paged) search (#317)', () => {
  let fixture: FixtureState
  let binary = ''
  let staticDir = ''
  let serverA: Server | undefined
  let serverB: Server | undefined
  let serverMount: Server | undefined

  test.beforeAll(async () => {
    binary = binaryPath()
    staticDir = path.join(repoRoot(), 'web', 'dist')
    if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
      throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
    }
    fixture = buildFixture(binary)
    serverA = await startServer(binary, fixture.index, fixture.repo, fixture.genA, staticDir)
    serverB = await startServer(binary, fixture.index, fixture.repo, fixture.genB, staticDir)
    serverMount = await startServer(
      binary,
      fixture.mountIndex,
      fixture.mountRepo,
      fixture.genMount,
      staticDir,
    )
  })

  test.afterAll(async () => {
    await stopServer(serverA?.child)
    await stopServer(serverB?.child)
    await stopServer(serverMount?.child)
  })

  test('single file >1200 hits: continuous manual keyboard pages vs raw Git oracle, fixed-pin row open and Back', async ({
    page,
  }) => {
    test.setTimeout(180_000)
    const requests = recordLiteralRequests(page)
    await openReadyPage(page, serverA!.url)
    await page.locator('#literal-page-limit').fill('200')
    const oracle = literalOracle(fixture.blobsA, 'dense_needle')
    expect(oracle).toHaveLength(1250)

    const first = await submitQuery(page, 'dense_needle')
    expect(requests).toHaveLength(1)
    const firstReq = requests[0]
    expect(firstReq.url.pathname).toBe('/api/v1/search/literal')
    expect([...firstReq.url.searchParams.keys()].sort()).toEqual([
      'limit',
      'q',
      'snapshot_id',
    ])
    expect(firstReq.url.searchParams.get('snapshot_id')).toBe(fixture.genA)
    expect(firstReq.url.searchParams.get('q')).toBe('dense_needle')
    expect(firstReq.url.searchParams.get('limit')).toBe('200')
    expect(firstReq.rawUrl).toContain('q=dense_needle')
    expect(firstReq.rawUrl).not.toContain('cursor=')
    expect(firstReq.rawUrl).not.toContain('offset=')
    expect(firstReq.rawUrl).not.toContain('mount=')
    const validated: LiteralPagedResponse[] = []
    const consumed = new Set<string>()
    let requestedCursor: string | null = null
    let body = first.body
    let response = first.response
    let pageNumber = 1
    for (;;) {
      expect(response.status()).toBe(200)
      validated.push(
        validateLiteralPagedResponse(body, {
          snapshotId: fixture.genA,
          limit: 200,
          requestedCursor,
          consumedCursors: consumed,
        }),
      )
      const slice = oracle.slice((pageNumber - 1) * 200, pageNumber * 200)
      compareOracleFields(body, slice)
      await expect(page.locator('.literal-paged-meta')).toHaveAttribute(
        'data-page',
        String(pageNumber),
      )
      await expect(page.locator('.literal-paged-meta')).toHaveAttribute(
        'data-shown',
        String(slice.length),
      )
      await expect(page.locator('.literal-paged-meta')).toHaveAttribute(
        'data-returned',
        String(Math.min(pageNumber * 200, oracle.length)),
      )
      await expect(page.locator('.literal-paged-meta')).toContainText('not a total')
      expectDomMatchesHits(await domRows(page), slice)
      if (body.next_cursor === null) {
        await expect(page.locator('.literal-paged-more')).toHaveCount(0)
        await expect(page.locator('.literal-paged-end')).toBeVisible()
        await expect(page.locator('.literal-paged-end')).toBeFocused()
        break
      }
      const previousCursor = body.next_cursor
      expect(requests).toHaveLength(pageNumber)
      const next = await waitNextPage(page)
      requestedCursor = previousCursor
      body = next.body
      response = next.response
      pageNumber += 1
      const req = requests.at(-1)!
      expect(req.url.searchParams.get('snapshot_id')).toBe(fixture.genA)
      expect(req.url.searchParams.get('q')).toBe('dense_needle')
      expect(req.url.searchParams.get('limit')).toBe('200')
      expect(req.url.searchParams.get('cursor')).toBe(previousCursor)
      expect(req.rawUrl).toContain(`cursor=${encodeURIComponent(previousCursor)}`)
      expect(req.rawUrl).not.toContain('offset=')
      expect(req.rawUrl).not.toContain('mount=')
      consumed.add(previousCursor)
      await expect(page.locator('.literal-paged-meta')).toHaveAttribute(
        'data-page',
        String(pageNumber),
      )
      if ((body.next_cursor) !== null) {
        await expect(page.locator('.literal-paged-more')).toBeFocused()
      }
    }
    expect(pageNumber).toBe(7)
    expect(validated).toHaveLength(7)
    expect(validated.flatMap((entry) => entry.hits)).toEqual(oracle)
    expect(requests).toHaveLength(7)
    await expect(page.locator('.literal-paged-meta')).toHaveAttribute(
      'data-returned',
      '1250',
    )
    await expect(page.locator('.literal-paged-hit')).toHaveCount(50)
    expect(await page.locator('body').innerText()).not.toContain('lsf1.')
    expect(await page.content()).not.toContain('lsf1.')
    expect(page.url()).not.toContain('cursor')
    const searchUrl = page.url()

    // Click a real result row: opens the fixed snapshot line (byte col is not
    // passed as a UTF-16 char), shows captured content, and Back restarts the
    // same pinned query first page without a cursor.
    const lastPageHit = oracle[oracle.length - 1]
    const lastRow = page.locator('.literal-paged-hit').last()
    await lastRow.click()
    await expect(page.locator('#filebar')).toContainText(DENSE_PATH)
    const fileUrl = new URL(page.url())
    expect(fileUrl.searchParams.get('path')).toBe(DENSE_PATH)
    expect(fileUrl.searchParams.get('line')).toBe(String(lastPageHit.line))
    expect(fileUrl.searchParams.get('snapshot_id')).toBe(fixture.genA)
    expect(fileUrl.searchParams.has('char')).toBe(false)
    await expect(page.locator('.cm-content')).toContainText('dense_needle')

    const backResponse = page.waitForResponse(isLiteralResponse)
    await page.goBack()
    const restored = await backResponse
    expect(restored.status()).toBe(200)
    const restoredBody = (await restored.json()) as LiteralPagedResponse
    expect(restoredBody.continuation).toBe(false)
    expect(restoredBody.snapshot_id).toBe(fixture.genA)
    expect(restoredBody.hits).toEqual(oracle.slice(0, 200))
    await expect(page.locator('#search-mode')).toHaveValue('literal-paged')
    const restoredUrl = new URL(page.url())
    expect(restoredUrl.searchParams.get('mode')).toBe('literal-paged')
    expect(restoredUrl.searchParams.get('q')).toBe('dense_needle')
    expect(restoredUrl.searchParams.get('snapshot_id')).toBe(fixture.genA)
    expect(restoredUrl.searchParams.has('cursor')).toBe(false)
    expect(requests.at(-1)!.url.searchParams.has('cursor')).toBe(false)
    expect(requests.at(-1)!.url.searchParams.get('limit')).toBe('200')
    expect(searchUrl).not.toContain('cursor')
  })

  test('real Unicode Kelvin/long s/emoji/CJK/CRLF, +/%, NFC/NFD, phrase, fixed A/B pin, dirty exclusion, refresh and navigation', async ({
    page,
  }) => {
    test.setTimeout(180_000)
    const requests = recordLiteralRequests(page)
    await openReadyPage(page, serverA!.url)
    await page.locator('#literal-page-limit').fill('200')

    const cases: Array<{
      q: string
      literal: string
      line: number
      patternKind: 'substring' | 'phrase'
      rawEncoded?: string
      assert?: (hit: OracleHit) => void
    }> = [
      {
        q: 'kelvin_needle',
        literal: 'kelvin_needle',
        line: 1,
        patternKind: 'substring',
        assert: (hit) => {
          // Kelvin U+212A folds to k; raw byte col and UTF-16 highlight index
          // intentionally differ before the match (CJK + emoji + "prefix ").
          expect(hit.col).toBe(20)
          expect(hit.highlight_start).toBe(13)
          expect(hit.highlight_start).not.toBe(hit.col - 1)
        },
      },
      { q: 'shared_needle', literal: 'shared_needle', line: 2, patternKind: 'substring' },
      {
        q: '+100%_needle',
        literal: '+100%_needle',
        line: 3,
        patternKind: 'substring',
        rawEncoded: 'q=%2B100%25_needle',
      },
      { q: 'café_needle', literal: 'café_needle', line: 4, patternKind: 'substring' },
      {
        q: 'cafe\u0301_needle',
        literal: 'cafe\u0301_needle',
        line: 5,
        patternKind: 'substring',
      },
      {
        q: '"phrase needle"',
        literal: 'phrase needle',
        line: 6,
        patternKind: 'phrase',
        rawEncoded: 'q=%22phrase%20needle%22',
      },
      {
        q: 'CRLF_前缀_needle',
        literal: 'CRLF_前缀_needle',
        line: 7,
        patternKind: 'substring',
        assert: (hit) => expect(hit.text.endsWith('\r')).toBe(false),
      },
    ]

    for (const entry of cases) {
      const responsePromise = page.waitForResponse(isLiteralResponse)
      await page.locator('#search').fill(entry.q)
      await page.locator('#search').press('Enter')
      const response = await responsePromise
      expect(response.status()).toBe(200)
      const body = (await response.json()) as LiteralPagedResponse
      const req = requests.at(-1)!
      expect(req.url.pathname).toBe('/api/v1/search/literal')
      expect([...req.url.searchParams.keys()].sort()).toEqual([
        'limit',
        'q',
        'snapshot_id',
      ])
      expect(req.url.searchParams.get('snapshot_id')).toBe(fixture.genA)
      expect(req.url.searchParams.get('q')).toBe(entry.q)
      expect(req.url.searchParams.get('limit')).toBe('200')
      expect(req.rawUrl).toContain(`q=${encodeURIComponent(entry.q)}`)
      if (entry.rawEncoded) expect(req.rawUrl).toContain(entry.rawEncoded)
      expect(req.rawUrl).not.toContain('%2520')
      expect(req.rawUrl).not.toContain('offset=')
      expect(req.rawUrl).not.toContain('mount=')
      validateLiteralPagedResponse(body, {
        snapshotId: fixture.genA,
        limit: 200,
        requestedCursor: null,
      })
      expect(body.literal).toBe(entry.literal)
      expect(body.pattern_kind).toBe(entry.patternKind)
      expect(body.case_sensitive).toBe(false)
      expect(body.continuation).toBe(false)
      expect(body.outcome).toBe('exhausted')
      expect(body.next_cursor).toBeNull()
      const oracle = literalOracle(fixture.blobsA, entry.literal)
      expect(oracle).toHaveLength(1)
      expect(oracle[0].path).toBe(UNICODE_PATH)
      expect(oracle[0].line).toBe(entry.line)
      entry.assert?.(oracle[0])
      compareOracleFields(body, oracle)
      expectDomMatchesHits(await domRows(page), oracle)
      await expect(page.locator('.literal-paged-end')).toBeVisible()
      await expect(page.locator('.literal-paged-more')).toHaveCount(0)
      await expect(page.locator('.literal-paged-hit mark')).toHaveText(
        oracle[0].text.slice(
          oracle[0].highlight_start ?? 0,
          oracle[0].highlight_end ?? 0,
        ),
      )
      const renderedLine = oracle[0].line
      expect(renderedLine).toBeGreaterThan(0)
    }
    // Confirm NFC/NFD were distinct lines in the raw fixture.
    expect(UNICODE_A_LINES[3]).toBe('café_needle composed')
    expect(UNICODE_A_LINES[4]).toBe('cafe\u0301_needle decomposed')

    // Refresh preserves explicit mode/q/snapshot pin intent and starts from
    // the first page with no cursor; cursor never enters URL/history.
    const refreshPromise = page.waitForResponse(isLiteralResponse)
    await page.reload()
    const refreshed = await refreshPromise
    expect(refreshed.status()).toBe(200)
    const refreshedBody = (await refreshed.json()) as LiteralPagedResponse
    expect(refreshedBody.snapshot_id).toBe(fixture.genA)
    expect(refreshedBody.continuation).toBe(false)
    expect(refreshedBody.literal).toBe('CRLF_前缀_needle')
    const refreshReq = requests.at(-1)!
    expect(refreshReq.url.searchParams.has('cursor')).toBe(false)
    expect(refreshReq.url.searchParams.get('snapshot_id')).toBe(fixture.genA)
    expect(refreshReq.url.searchParams.get('q')).toBe('CRLF_前缀_needle')
    await expect(page.locator('#search-mode')).toHaveValue('literal-paged')
    const refreshUrl = new URL(page.url())
    expect(refreshUrl.searchParams.get('mode')).toBe('literal-paged')
    expect(refreshUrl.searchParams.get('q')).toBe('CRLF_前缀_needle')
    expect(refreshUrl.searchParams.get('snapshot_id')).toBe(fixture.genA)
    expect(refreshUrl.searchParams.has('cursor')).toBe(false)
    await expect(page.locator('.literal-paged-hit')).toHaveCount(1)

    // Row click on CRLF/Unicode content opens fixed genA line; Back/Forward
    // keep the explicit pin and never switch to CURRENT.
    await page.locator('.literal-paged-hit').click()
    await expect(page.locator('#filebar')).toContainText(UNICODE_PATH)
    const openUrl = new URL(page.url())
    expect(openUrl.searchParams.get('line')).toBe('7')
    expect(openUrl.searchParams.get('snapshot_id')).toBe(fixture.genA)
    expect(openUrl.searchParams.has('char')).toBe(false)
    await expect(page.locator('.cm-line').nth(6)).toContainText('CRLF_前缀_needle')
    const backPromise = page.waitForResponse(isLiteralResponse)
    await page.goBack()
    const backResp = await backPromise
    expect(backResp.status()).toBe(200)
    await expect(page.locator('.literal-paged-hit')).toHaveCount(1)
    await page.goForward()
    await expect(page.locator('#filebar')).toContainText(UNICODE_PATH)

    // Dirty post-index worktree edit never leaks into fixed generation A.
    await page.goto(`${serverA!.url}/`)
    await expect(page.locator('#stats')).toContainText('files')
    await expect
      .poll(() =>
        page.locator('#search-mode-literal-paged').evaluate((el: HTMLOptionElement) => el.disabled),
      )
      .toBe(false)
    await page.selectOption('#search-mode', 'literal-paged')
    const dirtyRespPromise = page.waitForResponse(isLiteralResponse)
    await page.locator('#search').fill(DIRTY_LIVE_NEEDLE)
    await page.locator('#search').press('Enter')
    const dirtyResp = await dirtyRespPromise
    const dirtyBody = (await dirtyResp.json()) as LiteralPagedResponse
    expect(dirtyBody.hits).toEqual([])
    expect(dirtyBody.outcome).toBe('exhausted')
    expect(dirtyBody.global_no_match).toBe(true)
    await expect(page.locator('.literal-paged-empty')).toBeVisible()
    await expect(page.locator('.literal-paged-empty')).toContainText('global no-match')
    await expect(page.locator('.literal-paged-hit')).toHaveCount(0)

    // Pinned A URL on the server loaded with generation B fails with explicit
    // pinned-unavailable and zero literal requests (no CURRENT fallback).
    const pinRequests = recordLiteralRequests(page)
    await page.goto(
      `${serverB!.url}/?q=dense_needle&mode=literal-paged&snapshot_id=${fixture.genA}`,
    )
    await expect(page.locator('.snapshot-unavailable')).toBeVisible()
    expect(pinRequests).toHaveLength(0)
    // Server B's own fixed pin serves its own content (B-only line).
    await openReadyPage(page, serverB!.url)
    const bRespPromise = page.waitForResponse(isLiteralResponse)
    await page.locator('#search').fill('only_in_generation_b_needle')
    await page.locator('#search').press('Enter')
    const bResp = await bRespPromise
    const bBody = (await bResp.json()) as LiteralPagedResponse
    expect(bBody.snapshot_id).toBe(fixture.genB)
    expect(bBody.hits).toHaveLength(1)
    expect(bBody.hits[0].path).toBe(UNICODE_PATH)
    expect(bBody.hits[0].text).toContain('only_in_generation_b_needle')
  })

  test('global >10000 hits: continuous manual 62-page traversal vs raw Git oracle with bounded DOM', async ({
    page,
  }) => {
    test.setTimeout(180_000)
    const requests = recordLiteralRequests(page)
    await openReadyPage(page, serverA!.url)
    await page.locator('#literal-page-limit').fill('200')
    const oracle = literalOracle(fixture.blobsA, 'needle')
    expect(oracle.length).toBeGreaterThan(10000)
    expect(oracle).toHaveLength(12258)

    const first = await submitQuery(page, 'needle')
    let body = first.body
    let response = first.response
    let requestedCursor: string | null = null
    const consumed = new Set<string>()
    const allHits: OracleHit[] = []
    let pageNumber = 1
    const firstUrl = page.url()
    for (;;) {
      expect(response.status()).toBe(200)
      const validated = validateLiteralPagedResponse(body, {
        snapshotId: fixture.genA,
        limit: 200,
        requestedCursor,
        consumedCursors: consumed,
      })
      const slice = oracle.slice((pageNumber - 1) * 200, pageNumber * 200)
      expect(validated.hits).toEqual(slice)
      allHits.push(...validated.hits)
      const req = requests.at(-1)!
      expect([...req.url.searchParams.keys()].sort()).toEqual(
        pageNumber === 1
          ? ['limit', 'q', 'snapshot_id']
          : ['cursor', 'limit', 'q', 'snapshot_id'],
      )
      expect(req.url.searchParams.get('snapshot_id')).toBe(fixture.genA)
      expect(req.url.searchParams.get('q')).toBe('needle')
      expect(req.url.searchParams.get('limit')).toBe('200')
      if (pageNumber === 1) {
        expect(req.url.searchParams.has('cursor')).toBe(false)
      } else {
        expect(req.url.searchParams.get('cursor')).toBe(requestedCursor)
        expect(req.rawUrl).toContain(`cursor=${encodeURIComponent(requestedCursor!)}`)
      }
      await expect(page.locator('.literal-paged-meta')).toHaveAttribute(
        'data-page',
        String(pageNumber),
      )
      await expect(page.locator('.literal-paged-meta')).toHaveAttribute(
        'data-shown',
        String(slice.length),
      )
      await expect(page.locator('.literal-paged-meta')).toHaveAttribute(
        'data-returned',
        String(allHits.length),
      )
      await expect(page.locator('.literal-paged-hit')).toHaveCount(slice.length)
      if (
        pageNumber === 1 ||
        pageNumber === 31 ||
        pageNumber === Math.ceil(oracle.length / 200)
      ) {
        expectDomMatchesHits(await domRows(page), slice)
      }
      if (body.next_cursor === null) {
        await expect(page.locator('.literal-paged-more')).toHaveCount(0)
        await expect(page.locator('.literal-paged-end')).toBeVisible()
        await expect(page.locator('.literal-paged-end')).toBeFocused()
        break
      }
      expect(body.outcome).toBe('has_more')
      const previousCursor = body.next_cursor
      const next = await waitNextPage(page)
      requestedCursor = previousCursor
      consumed.add(previousCursor)
      body = next.body
      response = next.response
      pageNumber += 1
      if (body.next_cursor !== null) {
        await expect(page.locator('.literal-paged-more')).toBeFocused()
      }
    }
    expect(pageNumber).toBe(Math.ceil(oracle.length / 200))
    expect(pageNumber).toBe(62)
    expect(allHits).toHaveLength(oracle.length)
    expect(allHits).toEqual(oracle)
    expect(requests).toHaveLength(pageNumber)
    expect(page.url()).toBe(firstUrl)
    expect(page.url()).not.toContain('cursor')
    expect(await page.locator('body').innerText()).not.toContain('lsf1.')
    expect(await page.content()).not.toContain('lsf1.')
    // Deep page result really is a deep oracle slice, not a reset first page.
    expect(allHits[30 * 200].path).toBe(oracle[30 * 200].path)
    expect(allHits[30 * 200].path).toBe('b_bulk/bulk_04.txt')
    expect(allHits.at(-1)!.path).toBe(UNICODE_PATH)
    await expect(page.locator('.literal-paged-meta')).toContainText('not a total')
  })

  test('real mount-unresolved block sends zero literal GET until explicit clear; capability-off unavailable has zero literal GET', async ({
    page,
  }) => {
    const requests = recordLiteralRequests(page)
    await page.goto(
      `${serverA!.url}/?q=needle&mode=full&mount=missing-${encodeURIComponent('a')}&snapshot_id=${fixture.genA}`,
    )
    await expect(page.locator('.search-mount-unavailable')).toBeVisible()
    await page.selectOption('#search-mode', 'literal-paged')
    const block = page.locator('.literal-paged-mount-block')
    await expect(block).toBeVisible()
    await expect(block).toHaveAttribute('data-mount-state', 'unresolved')
    expect(requests).toHaveLength(0)
    const clearResponse = page.waitForResponse(isLiteralResponse)
    await page.locator('.literal-paged-mount-clear').click()
    const cleared = await clearResponse
    expect(cleared.status()).toBe(200)
    const clearedBody = (await cleared.json()) as LiteralPagedResponse
    expect(clearedBody.snapshot_id).toBe(fixture.genA)
    expect(requests).toHaveLength(1)
    expect(requests[0].url.searchParams.has('mount')).toBe(false)
    expect(requests[0].url.searchParams.get('snapshot_id')).toBe(fixture.genA)
    expect(requests[0].url.searchParams.get('q')).toBe('needle')
    expect(new URL(page.url()).searchParams.has('mount')).toBe(false)
    await expect(page.locator('.literal-paged-hit').first()).toBeVisible()

    // Simulate an old server by removing only the capability advertisement
    // while the rest of the API remains the real TCP server. No fallback GET
    // to legacy /api/v1/search or /api/v1/search/literal is sent.
    const realCaps = (await (
      await fetch(`${serverA!.url}/api/v1/capabilities`)
    ).json()) as Record<string, unknown>
    const oldCaps = JSON.parse(JSON.stringify(realCaps)) as Record<string, unknown>
    const features = oldCaps.features as Record<string, unknown>
    delete features.literal_fulltext_cursor
    delete oldCaps.literal_fulltext_cursor
    oldCaps.endpoints = (oldCaps.endpoints as string[]).filter(
      (endpoint) => endpoint !== '/api/v1/search/literal',
    )
    await page.route('**/api/v1/capabilities**', async (route) => {
      await route.fulfill({ status: 200, json: oldCaps })
    })
    const beforeOld = requests.length
    const legacyRequests: string[] = []
    page.on('request', (request) => {
      const u = new URL(request.url())
      if (u.pathname === '/api/v1/search') legacyRequests.push(request.url())
    })
    await page.goto(
      `${serverA!.url}/?q=needle&mode=literal-paged&snapshot_id=${fixture.genA}`,
    )
    const unavailable = page.locator('.literal-paged-unavailable')
    await expect(unavailable).toBeVisible()
    await expect(unavailable).toHaveAttribute(
      'data-capability-issue',
      'features.literal_fulltext_cursor_not_advertised',
    )
    await expect(unavailable).toContainText('No fallback')
    await expect
      .poll(() =>
        page.locator('#search-mode-literal-paged').evaluate((el: HTMLOptionElement) => ({
          disabled: el.disabled,
          hidden: el.hidden,
        })),
      )
      .toEqual({ disabled: true, hidden: true })
    expect(requests.length).toBe(beforeOld)
    expect(legacyRequests).toHaveLength(0)
    // Old server remains usable for Full (legacy request shape), with no
    // literal endpoint request.
    await page.unroute('**/api/v1/capabilities**')
    const fullRespPromise = page.waitForResponse(
      (resp) => new URL(resp.url()).pathname === '/api/v1/search' && resp.request().method() === 'GET',
    )
    await page.locator('#search').fill('needle')
    await page.selectOption('#search-mode', 'full')
    const fullResp = await fullRespPromise
    expect(fullResp.status()).toBe(200)
    expect(legacyRequests.length).toBeGreaterThanOrEqual(1)
    expect(requests.length).toBe(beforeOld)
  })

  test('real literal URL restore requires explicit pin, preserves verified mount scope with zero literal GET, restores Full scope and only searches after explicit Clear', async ({
    page,
  }) => {
    test.setTimeout(180_000)
    const requests = recordLiteralRequests(page)
    const legacyRequests: URL[] = []
    page.on('request', (request) => {
      const url = new URL(request.url())
      if (url.pathname === '/api/v1/search') legacyRequests.push(url)
    })

    // Missing snapshot_id link: explicit prompt, Enter/reload zero literal GET,
    // explicit loaded action writes exact pin and sends one first page; Back
    // restores the prompt with zero GET and Forward restores the pinned page.
    await page.goto(`${serverA!.url}/?q=needle&mode=literal-paged`)
    const pinPrompt = page.locator('.literal-paged-pin-required')
    await expect(pinPrompt).toHaveAttribute('data-pin-reason', 'missing')
    expect(requests).toHaveLength(0)
    expect(legacyRequests).toHaveLength(0)
    await page.locator('#search').press('Enter')
    await page.waitForTimeout(100)
    await expect(pinPrompt).toBeVisible()
    expect(requests).toHaveLength(0)
    await page.reload()
    await expect(page.locator('.literal-paged-pin-required')).toHaveAttribute(
      'data-pin-reason',
      'missing',
    )
    expect(requests).toHaveLength(0)

    const explicitPromise = page.waitForResponse(isLiteralResponse)
    await page.locator('.literal-paged-use-loaded-pin').click()
    const explicit = await explicitPromise
    expect(explicit.status()).toBe(200)
    expect(requests).toHaveLength(1)
    expect(requests[0].url.searchParams.get('snapshot_id')).toBe(fixture.genA)
    expect(requests[0].url.searchParams.get('q')).toBe('needle')
    expect(requests[0].url.searchParams.has('cursor')).toBe(false)
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(fixture.genA)
    await expect(page.locator('.literal-paged-hit').first()).toBeVisible()

    await page.goBack()
    await expect(page.locator('.literal-paged-pin-required')).toHaveAttribute(
      'data-pin-reason',
      'missing',
    )
    expect(requests).toHaveLength(1)
    const forwardPromise = page.waitForResponse(isLiteralResponse)
    await page.goForward()
    expect((await forwardPromise).status()).toBe(200)
    expect(requests).toHaveLength(2)
    expect(requests[1].url.searchParams.get('snapshot_id')).toBe(fixture.genA)
    expect(requests[1].url.searchParams.has('cursor')).toBe(false)

    // Fresh real multi-mount Literal URL with explicit verified mount:
    // zero literal/legacy search GET on load/reload; switch Full restores the
    // scoped Full search; Back to literal stays blocked; explicit Clear sends
    // exactly one unscoped literal first page.
    const beforeMount = requests.length
    const literalMountUrl = `${serverMount!.url}/?q=needle&mode=literal-paged&snapshot_id=${fixture.genMount}&mount=m1`
    await page.goto(literalMountUrl)
    const block = page.locator('.literal-paged-mount-block')
    await expect(block).toHaveAttribute('data-mount-state', 'selected')
    await expect(block).toHaveAttribute('data-requested-mount', 'm1')
    await expect(page.locator('#search-mode')).toHaveValue('literal-paged')
    expect(requests).toHaveLength(beforeMount)
    expect(legacyRequests).toHaveLength(0)
    await page.locator('#search').press('Enter')
    await page.waitForTimeout(100)
    await expect(block).toBeVisible()
    expect(requests).toHaveLength(beforeMount)
    expect(legacyRequests).toHaveLength(0)

    await page.reload()
    await expect(page.locator('.literal-paged-mount-block')).toHaveAttribute(
      'data-mount-state',
      'selected',
    )
    expect(requests).toHaveLength(beforeMount)
    expect(legacyRequests).toHaveLength(0)

    const fullPromise = page.waitForResponse(
      (response) =>
        new URL(response.url()).pathname === '/api/v1/search' &&
        response.request().method() === 'GET',
    )
    await page.selectOption('#search-mode', 'full')
    const full = await fullPromise
    expect(full.status()).toBe(200)
    const fullReq = legacyRequests.at(-1)!
    expect(fullReq.searchParams.get('mount')).toBe('m1')
    expect(fullReq.searchParams.get('snapshot_id')).toBe(fixture.genMount)
    expect(fullReq.searchParams.get('scope_evidence')).toBe('1')
    await expect(page.locator('.search-scope')).toContainText('Full-text scope: m1')
    expect(requests).toHaveLength(beforeMount)
    const fullUrl = new URL(page.url())
    expect(fullUrl.searchParams.get('mount')).toBe('m1')
    expect(fullUrl.searchParams.get('snapshot_id')).toBe(fixture.genMount)

    const legacyBeforeBack = legacyRequests.length
    await page.goBack()
    await expect(page.locator('.literal-paged-mount-block')).toHaveAttribute(
      'data-mount-state',
      'selected',
    )
    expect(requests).toHaveLength(beforeMount)
    expect(legacyRequests.length).toBe(legacyBeforeBack)

    const clearPromise = page.waitForResponse(isLiteralResponse)
    await page.locator('.literal-paged-mount-clear').click()
    const cleared = await clearPromise
    expect(cleared.status()).toBe(200)
    expect(requests).toHaveLength(beforeMount + 1)
    const clearedReq = requests.at(-1)!
    expect(clearedReq.url.searchParams.has('mount')).toBe(false)
    expect(clearedReq.url.searchParams.get('q')).toBe('needle')
    expect(clearedReq.url.searchParams.get('snapshot_id')).toBe(fixture.genMount)
    await expect(page.locator('.literal-paged-hit').first()).toBeVisible()
    const clearedUrl = new URL(page.url())
    expect(clearedUrl.searchParams.get('mode')).toBe('literal-paged')
    expect(clearedUrl.searchParams.get('snapshot_id')).toBe(fixture.genMount)
    expect(clearedUrl.searchParams.has('mount')).toBe(false)
  })
})
