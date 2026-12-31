import { expect, test, type Page, type Response } from '@playwright/test'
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
    maxBuffer: 64 * 1024 * 1024,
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
    '--static-dir',
    staticDir,
    '-p',
    String(port),
    '--bind',
    '127.0.0.1',
    '--snapshot',
    snapshot,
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

interface OracleEntry {
  path: string
  dir: boolean
}

interface TreeEntry {
  path: string
  dir: boolean
  lang?: string | null
  size?: number | null
  mtime?: number | null
}

interface TreePage {
  snapshot_id: string
  entries: TreeEntry[]
  complete: boolean
  next_cursor: string | null
}

interface TreeEvidence {
  url: string
  path: string
  cursor: string | null
  status: number
  bodyBytes: number
  entries: TreeEntry[]
  complete: boolean
  nextCursor: string | null
}

function byteCompare(a: string, b: string): number {
  return Buffer.compare(Buffer.from(a, 'utf8'), Buffer.from(b, 'utf8'))
}

function gitTrackedPaths(repo: string, commit: string): string[] {
  const output = spawnSync(
    'git',
    ['-C', repo, 'ls-tree', '-r', '--name-only', '-z', commit],
    { encoding: 'utf8', timeout: 30_000, maxBuffer: 64 * 1024 * 1024 },
  )
  if (output.status !== 0) {
    throw new Error(`git ls-tree failed: ${output.stderr}`)
  }
  return output.stdout.split('\0').filter((entry) => entry.length > 0)
}

function oracleDirectChildren(paths: string[], directory: string): OracleEntry[] {
  const prefix = directory === '' ? '' : `${directory}/`
  const dirs = new Set<string>()
  const files = new Set<string>()
  for (const tracked of paths) {
    if (prefix !== '' && !tracked.startsWith(prefix)) continue
    const rest = prefix === '' ? tracked : tracked.slice(prefix.length)
    if (rest.length === 0) continue
    const slash = rest.indexOf('/')
    if (slash === -1) {
      files.add(tracked)
    } else {
      dirs.add(`${prefix}${rest.slice(0, slash)}`)
    }
  }
  const sortedDirs = [...dirs].sort(byteCompare).map((entry) => ({ path: entry, dir: true }))
  const sortedFiles = [...files]
    .sort(byteCompare)
    .map((entry) => ({ path: entry, dir: false }))
  return [...sortedDirs, ...sortedFiles]
}

function gitBlob(repo: string, commit: string, relPath: string): string {
  return spawnSync('git', ['-C', repo, 'show', `${commit}:${relPath}`], {
    encoding: 'utf8',
    timeout: 30_000,
    maxBuffer: 16 * 1024 * 1024,
  }).stdout
}

function isTreeResponse(response: Response): boolean {
  return new URL(response.url()).pathname.endsWith('/api/v1/tree')
}

async function captureTreeResponse(
  page: Page,
  action: () => Promise<void>,
  predicate: (url: URL) => boolean,
): Promise<TreeEvidence> {
  const responsePromise = page.waitForResponse((response) => {
    if (!isTreeResponse(response)) return false
    return predicate(new URL(response.url()))
  })
  await action()
  const response = await responsePromise
  const bytes = await response.body()
  const parsed = JSON.parse(bytes.toString('utf8')) as TreePage
  const url = new URL(response.url())
  return {
    url: response.url(),
    path: url.searchParams.get('path') ?? '',
    cursor: url.searchParams.get('cursor'),
    status: response.status(),
    bodyBytes: bytes.byteLength,
    entries: parsed.entries,
    complete: parsed.complete === true,
    nextCursor: parsed.next_cursor ?? null,
  }
}

function assertPageMatchesOracle(
  evidence: TreeEvidence,
  oracle: OracleEntry[],
  offset: number,
  expectedCursor: string | null,
  snapshot: string,
  directory: string,
  pageSize = 50,
) {
  expect(evidence.status).toBe(200)
  expect(evidence.path).toBe(directory)
  expect(evidence.cursor).toBe(expectedCursor)
  expect(evidence.bodyBytes).toBeGreaterThan(0)
  const url = new URL(evidence.url)
  expect(url.searchParams.get('path')).toBe(directory)
  expect(url.searchParams.get('depth')).toBe('1')
  expect(url.searchParams.get('limit')).toBe(String(pageSize))
  expect(url.searchParams.get('snapshot_id')).toBe(snapshot)
  const expected = oracle.slice(offset, offset + evidence.entries.length)
  expect(evidence.entries.map((entry) => ({ path: entry.path, dir: entry.dir }))).toEqual(
    expected.map((entry) => ({ path: entry.path, dir: entry.dir })),
  )
  expect(evidence.entries.length).toBeLessThanOrEqual(pageSize)
  if (evidence.complete) {
    expect(evidence.nextCursor).toBeNull()
    expect(offset + evidence.entries.length).toBe(oracle.length)
  } else {
    expect(evidence.entries.length).toBe(pageSize)
    expect(typeof evidence.nextCursor).toBe('string')
    expect(evidence.nextCursor!.length).toBeGreaterThan(0)
  }
}

function logEvidence(label: string, evidence: TreeEvidence) {
  const first = evidence.entries[0]?.path ?? '<empty>'
  const last = evidence.entries[evidence.entries.length - 1]?.path ?? '<empty>'
  console.log(
    `[sidebar-paging-real] ${label}: path=${JSON.stringify(evidence.path)} cursor=${evidence.cursor ?? 'null'} next=${evidence.nextCursor ?? 'null'} status=${evidence.status} bytes=${evidence.bodyBytes} entries=${evidence.entries.length} complete=${evidence.complete} first=${JSON.stringify(first)} last=${JSON.stringify(last)}`,
  )
}

async function expectEditorContent(page: Page, expected: string) {
  const lines = await page.locator('.cm-line').allTextContents()
  expect(lines.join('\n').replace(/\n$/, '')).toBe(expected.replace(/\n$/, ''))
}

let fixtureRoot = ''
let repo = ''
let index = ''
let staticDir = ''
let commitA = ''
let commitB = ''
let genA = ''
let genB = ''
let pathsA: string[] = []
let pathsB: string[] = []
let serverA: Server | undefined
let serverB: Server | undefined
let binary = ''

const SPECIAL_FILE = 'space name+percent%file.c'
const NFC_FILE = 'café.c'
const NFD_FILE = 'cafe\u0301.c'

test.describe.configure({ mode: 'serial' })

test.beforeAll(async () => {
  binary = binaryPath()
  staticDir = path.join(repoRoot(), 'web', 'dist')
  if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
    throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
  }
  fixtureRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-sidebar-paging-'))
  repo = path.join(fixtureRoot, 'repo')
  index = path.join(fixtureRoot, 'index')
  fs.mkdirSync(repo, { recursive: true })
  git(repo, ['init', '-q'])
  git(repo, ['config', 'user.email', 'sidebar-paging-real@example.test'])
  git(repo, ['config', 'user.name', 'Sidebar Directory Paging Real Test'])
  git(repo, ['config', 'core.autocrlf', 'false'])
  git(repo, ['config', 'core.quotepath', 'false'])
  git(repo, ['config', 'commit.gpgsign', 'false'])

  write(repo, 'root.txt', 'root A\n')
  write(repo, 'sibling/deep/info.c', 'int sibling_info(void) { return 7; }\n')
  write(repo, 'sibling2/x.c', 'int sibling2_x(void) { return 8; }\n')
  write(repo, '中文 空格+%_/leaf.c', 'int unicode_dir_leaf(void) { return 9; }\n')
  write(repo, 'nested/nested.txt', 'nested A\n')
  for (let i = 0; i < 49; i += 1) {
    write(repo, `nested/k49/f${String(i).padStart(2, '0')}.c`, `int k49_${i}(void) { return ${i}; }\n`)
  }
  for (let i = 0; i < 50; i += 1) {
    write(repo, `nested/k50/f${String(i).padStart(2, '0')}.c`, `int k50_${i}(void) { return ${i}; }\n`)
  }
  for (let i = 0; i < 51; i += 1) {
    write(repo, `nested/k51/f${String(i).padStart(2, '0')}.c`, `int k51_${i}(void) { return ${i}; }\n`)
  }
  for (let i = 0; i < 1999; i += 1) {
    const name = `f${String(i).padStart(4, '0')}.c`
    write(repo, name, `int root_${i}(void) { return ${i}; }\n`)
  }
  write(repo, NFD_FILE, 'int cafe_nfd(void) { return 1; }\n')
  write(repo, NFC_FILE, 'int cafe_nfc(void) { return 2; }\n')
  // No trailing newline makes the editor line comparison literal and exact.
  write(repo, SPECIAL_FILE, 'int special_space_percent(void) { return 37; }')
  commitAll(repo, 'generation A')
  commitA = git(repo, ['rev-parse', 'HEAD'])
  runChecked(binary, ['index', repo, '-o', index])
  genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
  pathsA = gitTrackedPaths(repo, commitA)
  expect(oracleDirectChildren(pathsA, '').length).toBe(2007)

  fs.rmSync(path.join(repo, 'f0000.c'))
  write(repo, 'a_new.c', 'int a_new(void) { return 100; }\n')
  write(repo, SPECIAL_FILE, 'int special_space_percent(void) { return 3700; }')
  write(repo, 'nested/k51/f50.c', 'int k51_50_b(void) { return 500; }\n')
  commitAll(repo, 'generation B')
  commitB = git(repo, ['rev-parse', 'HEAD'])
  runChecked(binary, ['index', repo, '-o', index])
  genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
  pathsB = gitTrackedPaths(repo, commitB)
  expect(genA).not.toBe(genB)
  expect(pathsA).toContain('f0000.c')
  expect(pathsB).not.toContain('f0000.c')
  expect(pathsB).toContain('a_new.c')
  // Untracked dirty data after the indexed fixed commit must never appear.
  write(repo, 'dirty_root.c', 'int dirty(void) { return 999; }\n')
  expect(pathsB).not.toContain('dirty_root.c')
  expect(oracleDirectChildren(pathsB, '').length).toBe(2007)

  serverA = await startServer(binary, index, repo, genA, staticDir)
  serverB = await startServer(binary, index, repo, genB, staticDir)
})

test.afterAll(async () => {
  await stopServer(serverB)
  await stopServer(serverA)
  if (fixtureRoot) fs.rmSync(fixtureRoot, { recursive: true, force: true })
})

test('real fixed Git/TCP/Chromium sidebar root high fanout pages match child oracle to EOF; nested K boundaries and real file content', async ({
  page,
}) => {
  test.setTimeout(240_000)
  const oracleRootA = oracleDirectChildren(pathsA, '')
  expect(oracleRootA.length).toBe(2007)
  expect(oracleRootA.filter((entry) => entry.dir).length).toBe(4)
  expect(oracleRootA.filter((entry) => !entry.dir).length).toBe(2003)

  const evidence: TreeEvidence[] = []
  const initial = await captureTreeResponse(
    page,
    async () => {
      await page.goto(`${serverA!.url}/`)
    },
    (url) => url.pathname.endsWith('/api/v1/tree') && (url.searchParams.get('path') ?? '') === '',
  )
  evidence.push(initial)
  logEvidence('root page 1', initial)
  assertPageMatchesOracle(initial, oracleRootA, 0, null, genA, '', 50)
  expect(initial.entries.length).toBe(50)
  expect(initial.complete).toBe(false)
  const initialCursor = initial.nextCursor!

  // Initial sidebar DOM is only the bounded first page, never a hidden full list.
  await expect(page.locator('.tree-more[data-tree-path=""]')).toBeVisible()
  const initialRows = await page.locator('#tree > .tree-dir, #tree > .tree-file').evaluateAll(
    (elements) => elements.map((element) => (element as HTMLElement).dataset.treePath),
  )
  expect(initialRows).toEqual(oracleRootA.slice(0, 50).map((entry) => entry.path))
  await expect(page.locator('#tree > .tree-file')).toHaveCount(46)
  await expect(page.locator('.tree-file[data-tree-path="f1900.c"]')).toHaveCount(0)
  await page.waitForTimeout(100)
  expect(evidence).toHaveLength(1)

  // Real legacy response vs real first paged response: clearly different bytes
  // and shapes, proving the first sidebar request is genuinely paged.
  const legacyResponse = await fetch(
    `${serverA!.url}/api/v1/tree?path=&depth=1&snapshot_id=${encodeURIComponent(genA)}`,
  )
  expect(legacyResponse.status).toBe(200)
  const legacyBytes = Buffer.from(await legacyResponse.arrayBuffer())
  const legacy = JSON.parse(legacyBytes.toString('utf8')) as {
    snapshot_id: string
    entries: TreeEntry[]
    complete?: unknown
    next_cursor?: unknown
  }
  expect(legacy.snapshot_id).toBe(genA)
  expect(legacy.entries.length).toBe(oracleRootA.length)
  expect('complete' in legacy).toBe(false)
  expect('next_cursor' in legacy).toBe(false)
  expect(legacy.entries.map((entry) => ({ path: entry.path, dir: entry.dir }))).toEqual(oracleRootA)
  expect(initial.bodyBytes).toBeLessThan(legacyBytes.byteLength)
  console.log(
    `[sidebar-paging-real] first-response vs legacy: pagedStatus=200 pagedBytes=${initial.bodyBytes} pagedEntries=${initial.entries.length} complete=${initial.complete} cursor=${JSON.stringify(initial.nextCursor)} legacyStatus=200 legacyBytes=${legacyBytes.byteLength} legacyEntries=${legacy.entries.length} legacyKeys=${JSON.stringify(Object.keys(legacy))}`,
  )

  // Manually load every continuation page to EOF and compare each real TCP
  // response body item-by-item with the raw Git direct-child oracle.
  let offset = initial.entries.length
  let cursor = initialCursor
  const consumed = new Set<string>([initialCursor])
  let pageNumber = 1
  while (offset < oracleRootA.length) {
    const expectedCursor = cursor
    const next = await captureTreeResponse(
      page,
      async () => {
        await page.locator('.tree-more[data-tree-path=""]').click()
      },
      (url) =>
        url.pathname.endsWith('/api/v1/tree') &&
        (url.searchParams.get('path') ?? '') === '' &&
        url.searchParams.get('cursor') === expectedCursor,
    )
    pageNumber += 1
    evidence.push(next)
    logEvidence(`root page ${pageNumber}`, next)
    assertPageMatchesOracle(next, oracleRootA, offset, expectedCursor, genA, '', 50)
    expect(consumed.has(next.nextCursor ?? '')).toBe(false)
    if (next.nextCursor) consumed.add(next.nextCursor)
    offset += next.entries.length
    cursor = next.nextCursor
  }
  expect(offset).toBe(oracleRootA.length)
  expect(cursor).toBeNull()
  expect(pageNumber).toBe(41)
  await expect(page.locator('.tree-more[data-tree-path=""]')).toHaveCount(0)
  await expect(page.locator('#tree > .tree-tail .tree-complete')).toHaveText(
    `All entries loaded (${oracleRootA.length}).`,
  )
  const finalRows = await page.locator('#tree > .tree-dir, #tree > .tree-file').evaluateAll(
    (elements) => elements.map((element) => (element as HTMLElement).dataset.treePath),
  )
  expect(finalRows).toEqual(oracleRootA.map((entry) => entry.path))
  expect(new Set(finalRows).size).toBe(oracleRootA.length)
  await expect(page.locator('#tree > .tree-file')).toHaveCount(2003)
  expect(evidence.reduce((sum, item) => sum + item.entries.length, 0)).toBe(oracleRootA.length)
  const requestedCursors = evidence.map((item) => item.cursor)
  expect(requestedCursors[0]).toBeNull()
  expect(new Set(requestedCursors.slice(1)).size).toBe(40)

  // Nested directories: complete page, exact K=49, K=50, K+1=51 continuation.
  const nested = await captureTreeResponse(
    page,
    async () => {
      await page.locator('.tree-dir[data-tree-path="nested"]').click()
    },
    (url) => url.pathname.endsWith('/api/v1/tree') && url.searchParams.get('path') === 'nested',
  )
  const oracleNested = oracleDirectChildren(pathsA, 'nested')
  assertPageMatchesOracle(nested, oracleNested, 0, null, genA, 'nested', 50)
  await expect(page.locator('.tree-children[data-tree-path="nested"] > .tree-file')).toHaveCount(1)
  await expect(page.locator('.tree-more[data-tree-path="nested"]')).toHaveCount(0)

  for (const dir of ['nested/k49', 'nested/k50']) {
    const response = await captureTreeResponse(
      page,
      async () => {
        await page.locator(`.tree-dir[data-tree-path="${dir}"]`).click()
      },
      (url) => url.pathname.endsWith('/api/v1/tree') && url.searchParams.get('path') === dir,
    )
    const oracle = oracleDirectChildren(pathsA, dir)
    assertPageMatchesOracle(response, oracle, 0, null, genA, dir, 50)
    await expect(page.locator(`.tree-children[data-tree-path="${dir}"] > .tree-file`)).toHaveCount(
      dir.endsWith('k49') ? 49 : 50,
    )
    await expect(page.locator(`.tree-more[data-tree-path="${dir}"]`)).toHaveCount(0)
  }

  const k51First = await captureTreeResponse(
    page,
    async () => {
      await page.locator('.tree-dir[data-tree-path="nested/k51"]').click()
    },
    (url) =>
      url.pathname.endsWith('/api/v1/tree') && url.searchParams.get('path') === 'nested/k51',
  )
  const oracleK51 = oracleDirectChildren(pathsA, 'nested/k51')
  expect(oracleK51.length).toBe(51)
  assertPageMatchesOracle(k51First, oracleK51, 0, null, genA, 'nested/k51', 50)
  await expect(page.locator('.tree-children[data-tree-path="nested/k51"] > .tree-file')).toHaveCount(
    50,
  )
  const k51More = page.locator('.tree-more[data-tree-path="nested/k51"]')
  await expect(k51More).toBeVisible()
  await k51More.focus()
  const k51Final = await captureTreeResponse(
    page,
    async () => {
      await page.keyboard.press('Enter')
    },
    (url) =>
      url.pathname.endsWith('/api/v1/tree') &&
      url.searchParams.get('path') === 'nested/k51' &&
      url.searchParams.get('cursor') === k51First.nextCursor,
  )
  assertPageMatchesOracle(k51Final, oracleK51, 50, k51First.nextCursor, genA, 'nested/k51', 50)
  await expect(page.locator('.tree-children[data-tree-path="nested/k51"] > .tree-file')).toHaveCount(
    51,
  )
  const k51Status = page.locator('.tree-children[data-tree-path="nested/k51"] .tree-complete')
  await expect(k51Status).toHaveText('All entries loaded (51).')
  await expect(k51Status).toBeFocused()

  // Literal non-ASCII/space/+/% directory path is encoded once and serves real
  // pinned child facts and real pinned file content.
  const specialDir = '中文 空格+%_'
  const specialDirResponse = await captureTreeResponse(
    page,
    async () => {
      await page.locator(`.tree-dir[data-tree-path="${specialDir}"]`).click()
    },
    (url) =>
      url.pathname.endsWith('/api/v1/tree') && url.searchParams.get('path') === specialDir,
  )
  assertPageMatchesOracle(
    specialDirResponse,
    oracleDirectChildren(pathsA, specialDir),
    0,
    null,
    genA,
    specialDir,
    50,
  )
  expect(specialDirResponse.url).toContain(`path=${encodeURIComponent(specialDir)}`)
  await page.locator(`.tree-file[data-tree-path="${specialDir}/leaf.c"]`).click()
  await expect(page.locator('#filebar')).toContainText('leaf.c')
  await expectEditorContent(page, 'int unicode_dir_leaf(void) { return 9; }\n')

  // NFC and NFD are distinct legal rows and distinct pinned blobs.
  await expect(page.locator(`.tree-file[data-tree-path="${NFD_FILE}"]`)).toHaveCount(1)
  await expect(page.locator(`.tree-file[data-tree-path="${NFC_FILE}"]`)).toHaveCount(1)
  const specialFileResponsePromise = page.waitForResponse(
    (response) =>
      new URL(response.url()).pathname.endsWith('/api/v1/file') &&
      new URL(response.url()).searchParams.get('path') === SPECIAL_FILE,
  )
  await page.locator(`.tree-file[data-tree-path="${SPECIAL_FILE}"]`).click()
  const specialFileResponse = await specialFileResponsePromise
  expect(specialFileResponse.status()).toBe(200)
  expect(new URL(specialFileResponse.url()).searchParams.get('snapshot_id')).toBe(genA)
  await expect(page.locator('#filebar')).toContainText(SPECIAL_FILE)
  await expectEditorContent(page, gitBlob(repo, commitA, SPECIAL_FILE))
  for (const [file, label] of [
    [NFC_FILE, 'café.c'],
    [NFD_FILE, 'cafe\u0301.c'],
  ] as const) {
    await page.locator(`.tree-file[data-tree-path="${file}"]`).click()
    await expect(page.locator('#filebar')).toContainText(label)
    await expectEditorContent(page, gitBlob(repo, commitA, file))
  }

  // Cross-snapshot B: real server B first page differs from A, excludes the
  // deleted/untracked entries, and rejects A's cursor/pin with typed real 409.
  const bFirstResp = await fetch(
    `${serverB!.url}/api/v1/tree?path=&depth=1&limit=50&snapshot_id=${encodeURIComponent(genB)}`,
  )
  expect(bFirstResp.status).toBe(200)
  const bFirst = (await bFirstResp.json()) as TreePage
  const oracleRootB = oracleDirectChildren(pathsB, '')
  expect(oracleRootB.length).toBe(2007)
  expect(bFirst.snapshot_id).toBe(genB)
  expect(bFirst.complete).toBe(false)
  expect(bFirst.entries.map((entry) => ({ path: entry.path, dir: entry.dir }))).toEqual(
    oracleRootB.slice(0, 50),
  )
  expect(bFirst.entries.map((entry) => entry.path)).toContain('a_new.c')
  expect(bFirst.entries.map((entry) => entry.path)).not.toContain('f0000.c')
  expect(bFirst.entries.map((entry) => entry.path)).not.toContain('dirty_root.c')
  const bLegacy = (await (
    await fetch(`${serverB!.url}/api/v1/tree?path=&depth=1&snapshot_id=${encodeURIComponent(genB)}`)
  ).json()) as { entries: TreeEntry[] }
  expect(bLegacy.entries.some((entry) => entry.path === 'dirty_root.c')).toBe(false)
  expect(bLegacy.entries.some((entry) => entry.path === 'a_new.c')).toBe(true)
  expect(bLegacy.entries.some((entry) => entry.path === 'f0000.c')).toBe(false)

  const crossCursorResp = await fetch(
    `${serverB!.url}/api/v1/tree?path=&depth=1&limit=50&snapshot_id=${encodeURIComponent(genB)}&cursor=${encodeURIComponent(initialCursor)}`,
  )
  expect(crossCursorResp.status).toBe(409)
  const crossCursorBody = (await crossCursorResp.json()) as { code: string; entries?: unknown }
  expect(crossCursorBody.code).toBe('snapshot_mismatch')
  expect(crossCursorBody.entries).toBeUndefined()
  const oldPinResp = await fetch(
    `${serverB!.url}/api/v1/tree?path=&depth=1&limit=50&snapshot_id=${encodeURIComponent(genA)}`,
  )
  expect(oldPinResp.status).toBe(409)
  expect(((await oldPinResp.json()) as { code: string }).code).toBe('snapshot_mismatch')

  // Real browser on generation B shows only B's bounded first page and no
  // stale/deleted/dirty A entries.
  const pageB = await page.context().newPage()
  try {
    const bEvidence = await captureTreeResponse(
      pageB,
      async () => {
        await pageB.goto(`${serverB!.url}/`)
      },
      (url) => url.pathname.endsWith('/api/v1/tree') && (url.searchParams.get('path') ?? '') === '',
    )
    assertPageMatchesOracle(bEvidence, oracleRootB, 0, null, genB, '', 50)
    const bRows = await pageB.locator('#tree > .tree-dir, #tree > .tree-file').evaluateAll(
      (elements) => elements.map((element) => (element as HTMLElement).dataset.treePath),
    )
    expect(bRows).toEqual(oracleRootB.slice(0, 50).map((entry) => entry.path))
    expect(bRows).toContain('a_new.c')
    expect(bRows).not.toContain('f0000.c')
    expect(bRows).not.toContain('dirty_root.c')
  } finally {
    await pageB.close()
  }
  console.log(
    `[sidebar-paging-real] root A pages=${evidence.length} totalEntries=${evidence.reduce((sum, item) => sum + item.entries.length, 0)} cursorsUnique=${new Set(requestedCursors.slice(1)).size} Bfirst=${JSON.stringify(bFirst.entries.slice(0, 6).map((entry) => entry.path))} crossCursor409=${crossCursorResp.status} oldPin409=${oldPinResp.status}`,
  )
})

test('real sidebar continuation typed failure and wrong-path echo keep rows, retry the same real cursor, then finish against real TCP', async ({
  page,
}) => {
  test.setTimeout(120_000)
  const oracleK51 = oracleDirectChildren(pathsA, 'nested/k51')
  const pageRequests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.endsWith('/api/v1/tree')) pageRequests.push(url)
  })
  const rootFirst = await captureTreeResponse(
    page,
    async () => {
      await page.goto(`${serverA!.url}/`)
    },
    (url) => url.pathname.endsWith('/api/v1/tree') && (url.searchParams.get('path') ?? '') === '',
  )
  expect(rootFirst.status).toBe(200)
  await captureTreeResponse(
    page,
    async () => {
      await page.locator('.tree-dir[data-tree-path="nested"]').click()
    },
    (url) => url.pathname.endsWith('/api/v1/tree') && url.searchParams.get('path') === 'nested',
  )
  const k51First = await captureTreeResponse(
    page,
    async () => {
      await page.locator('.tree-dir[data-tree-path="nested/k51"]').click()
    },
    (url) =>
      url.pathname.endsWith('/api/v1/tree') && url.searchParams.get('path') === 'nested/k51',
  )
  assertPageMatchesOracle(k51First, oracleK51, 0, null, genA, 'nested/k51', 50)
  const realCursor = k51First.nextCursor!
  const children = page.locator('.tree-children[data-tree-path="nested/k51"]')
  await expect(children.locator(':scope > .tree-file')).toHaveCount(50)
  const more = page.locator('.tree-more[data-tree-path="nested/k51"]')
  await expect(more).toBeVisible()

  let continuationAttempts = 0
  const continuationCursors: (string | null)[] = []
  await page.route('**/api/v1/tree**', async (route) => {
    const url = new URL(route.request().url())
    if (
      (url.searchParams.get('path') ?? '') !== 'nested/k51' ||
      url.searchParams.get('cursor') === null
    ) {
      await route.continue()
      return
    }
    continuationAttempts += 1
    continuationCursors.push(url.searchParams.get('cursor'))
    expect(url.searchParams.get('limit')).toBe('50')
    expect(url.searchParams.get('depth')).toBe('1')
    expect(url.searchParams.get('snapshot_id')).toBe(genA)
    if (continuationAttempts === 1) {
      await route.fulfill({
        status: 500,
        json: { error: 'injected real continuation failure', code: 'internal' },
      })
      return
    }
    if (continuationAttempts === 2) {
      await route.fulfill({
        status: 200,
        json: {
          snapshot_id: genA,
          entries: [{ path: 'nested/k51/evil/child.c', dir: false, lang: 'c' }],
          complete: true,
          next_cursor: null,
        },
      })
      return
    }
    await route.continue()
  })

  await more.focus()
  await page.keyboard.press('Enter')
  await expect(children.locator('.tree-more-error')).toContainText(
    'injected real continuation failure',
  )
  await expect(children.locator(':scope > .tree-file')).toHaveCount(50)
  await expect(more).toBeFocused()
  await expect(more).toHaveText('Retry load more')

  await page.keyboard.press('Enter')
  await expect(children.locator('.tree-more-error')).toContainText('not a direct child')
  await expect(children.locator(':scope > .tree-file')).toHaveCount(50)
  await expect(
    children.locator(':scope > .tree-file[data-tree-path*="evil"]'),
  ).toHaveCount(0)
  expect(await children.locator(':scope > .tree-file').allTextContents()).not.toContain(
    'child.c',
  )
  await expect(more).toBeFocused()
  await expect(more).toHaveText('Retry load more')

  const finalResponsePromise = page.waitForResponse((response) => {
    if (!isTreeResponse(response)) return false
    const url = new URL(response.url())
    return (
      url.searchParams.get('path') === 'nested/k51' &&
      url.searchParams.get('cursor') === realCursor
    )
  })
  await page.keyboard.press('Enter')
  const finalResponse = await finalResponsePromise
  const finalBytes = await finalResponse.body()
  const finalBody = JSON.parse(finalBytes.toString('utf8')) as TreePage
  expect(finalResponse.status()).toBe(200)
  expect(finalBody.snapshot_id).toBe(genA)
  expect(finalBody.complete).toBe(true)
  expect(finalBody.next_cursor).toBeNull()
  expect(finalBody.entries.map((entry) => ({ path: entry.path, dir: entry.dir }))).toEqual(
    oracleK51.slice(50).map((entry) => ({ path: entry.path, dir: entry.dir })),
  )
  await expect(children.locator(':scope > .tree-file')).toHaveCount(51)
  await expect(page.locator('.tree-more[data-tree-path="nested/k51"]')).toHaveCount(0)
  await expect(children.locator('.tree-complete')).toHaveText('All entries loaded (51).')
  expect(continuationAttempts).toBe(3)
  expect(continuationCursors).toEqual([realCursor, realCursor, realCursor])
  const k51Requests = pageRequests.filter(
    (url) => url.searchParams.get('path') === 'nested/k51',
  )
  expect(k51Requests).toHaveLength(4)
  expect(k51Requests.every((url) => url.searchParams.get('limit') === '50')).toBe(true)
  expect(k51Requests.every((url) => url.searchParams.get('snapshot_id') === genA)).toBe(true)
  expect(k51Requests.map((url) => url.searchParams.get('cursor'))).toEqual([
    null,
    realCursor,
    realCursor,
    realCursor,
  ])
  console.log(
    `[sidebar-paging-real] continuation attempts=${continuationAttempts} cursorsReused=${continuationCursors.every((cursor) => cursor === realCursor)} status1=500 wrongPathEchoRejected=true finalStatus=200 finalBytes=${finalBytes.byteLength} finalEntries=${finalBody.entries.length} requestCursors=${JSON.stringify(k51Requests.map((url) => url.searchParams.get('cursor')))}`,
  )
})

test('real sidebar snapshot 409 invalidates all sibling More controls, keeps rows/focus, blocks stale clicks and recovers after fresh reload', async ({
  page,
}) => {
  const oracleRootA = oracleDirectChildren(pathsA, '')
  const oracleNested = oracleDirectChildren(pathsA, 'nested')
  await page.route('**/api/v1/capabilities**', async (route) => {
    const response = await route.fetch()
    const body = (await response.json()) as {
      limits?: Record<string, unknown>
      [key: string]: unknown
    }
    await route.fulfill({
      status: response.status(),
      json: {
        ...body,
        limits: { ...(body.limits ?? {}), tree_page_size_max: 1 },
      },
    })
  })
  let nestedContinuationRequests = 0
  await page.route('**/api/v1/tree**', async (route) => {
    const url = new URL(route.request().url())
    if (
      (url.searchParams.get('path') ?? '') === 'nested' &&
      url.searchParams.get('cursor') !== null
    ) {
      nestedContinuationRequests += 1
      const wrongPin = new URL(url.toString())
      wrongPin.searchParams.set('snapshot_id', 'wrong-pin')
      const response = await route.fetch({ url: wrongPin.toString() })
      expect(response.status()).toBe(409)
      await route.fulfill({ response })
      return
    }
    await route.continue()
  })
  const treeRequests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.endsWith('/api/v1/tree')) treeRequests.push(url)
  })

  const rootFirst = await captureTreeResponse(
    page,
    async () => {
      await page.goto(`${serverA!.url}/`)
    },
    (url) => url.pathname.endsWith('/api/v1/tree') && (url.searchParams.get('path') ?? '') === '',
  )
  assertPageMatchesOracle(rootFirst, oracleRootA, 0, null, genA, '', 1)
  const rootMore = page.locator('.tree-more[data-tree-path=""]')
  await expect(rootMore).toHaveText('Load more')
  await expect(page.locator('.tree-dir[data-tree-path="nested"]')).toHaveCount(1)
  const nestedFirst = await captureTreeResponse(
    page,
    async () => {
      await page.locator('.tree-dir[data-tree-path="nested"]').click()
    },
    (url) => url.pathname.endsWith('/api/v1/tree') && url.searchParams.get('path') === 'nested',
  )
  assertPageMatchesOracle(nestedFirst, oracleNested, 0, null, genA, 'nested', 1)
  const nestedChildren = page.locator('.tree-children[data-tree-path="nested"]')
  await expect(nestedChildren.locator('.tree-dir[data-tree-path="nested/k49"]')).toHaveCount(1)
  const nestedMore = page.locator('.tree-more[data-tree-path="nested"]')
  await expect(nestedMore).toHaveText('Load more')
  await nestedMore.focus()
  await expect(nestedMore).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(nestedChildren.locator('.tree-more-error')).toContainText(
    'Snapshot changed; reload required.',
  )
  await expect(page.locator('#stats')).toContainText('The index snapshot changed')
  for (const control of [rootMore, nestedMore]) {
    await expect(control).toHaveText('Reload required')
    await expect(control).toHaveAttribute('aria-disabled', 'true')
  }
  await expect(nestedMore).toBeFocused()
  await expect(nestedChildren.locator('.tree-dir[data-tree-path="nested/k49"]')).toHaveCount(1)
  await expect(page.locator('.tree-dir[data-tree-path="nested"]')).toHaveCount(1)
  expect(nestedContinuationRequests).toBe(1)

  const requestsBeforeStaleClick = treeRequests.length
  await rootMore.focus()
  await page.keyboard.press('Enter')
  await expect(rootMore.locator('..').locator('.tree-more-error')).toContainText(
    'Snapshot changed; reload required.',
  )
  await page.waitForTimeout(150)
  expect(treeRequests).toHaveLength(requestsBeforeStaleClick)
  expect(nestedContinuationRequests).toBe(1)

  await page.reload()
  await expect(page.locator('.tree-dir[data-tree-path="nested"]')).toHaveCount(1)
  const freshRootMore = page.locator('.tree-more[data-tree-path=""]')
  await expect(freshRootMore).toHaveText('Load more')
  await expect(freshRootMore).not.toHaveAttribute('aria-disabled', 'true')
  const beforeFreshClick = treeRequests.length
  await freshRootMore.click()
  await expect(page.locator('.tree-dir[data-tree-path="sibling"]')).toHaveCount(1)
  expect(treeRequests).toHaveLength(beforeFreshClick + 1)
  expect(treeRequests.every((url) => url.searchParams.get('limit') === '1')).toBe(true)
  expect(treeRequests.every((url) => url.searchParams.get('snapshot_id') === genA)).toBe(true)
  console.log(
    `[sidebar-paging-real] stale-409 rootAndNestedControls=Reload required staleClickNewRequests=0 freshReloadRecovered=true treeRequests=${treeRequests.length}`,
  )
})

test('real sidebar capability retry does not steal focus moved to search during deferred capability response', async ({
  page,
}) => {
  let releaseCapability!: () => void
  let markCapabilityStarted!: () => void
  const capabilityGate = new Promise<void>((resolve) => {
    releaseCapability = resolve
  })
  const capabilityStarted = new Promise<void>((resolve) => {
    markCapabilityStarted = resolve
  })
  let capabilityCalls = 0
  await page.route('**/api/v1/capabilities**', async (route) => {
    capabilityCalls += 1
    if (capabilityCalls === 1) {
      await route.fulfill({ status: 500, json: { error: 'capabilities down' } })
      return
    }
    markCapabilityStarted()
    await capabilityGate
    const response = await route.fetch()
    const body = await response.json()
    await route.fulfill({ status: response.status(), json: body })
  })
  await page.goto(`${serverA!.url}/`)
  await expect(page.locator('.tree-capability-error')).toContainText('capabilities down')
  await page.locator('.tree-capability-retry').focus()
  await page.keyboard.press('Enter')
  await capabilityStarted
  await page.locator('#search').focus()
  await expect(page.locator('#search')).toBeFocused()
  releaseCapability()
  await expect(page.locator('.tree-capability-error')).toHaveCount(0)
  await expect(page.locator('.tree-more[data-tree-path=""]')).toBeVisible()
  await expect(page.locator('.tree-dir[data-tree-path="nested"]')).toHaveCount(1)
  await expect(page.locator('#search')).toBeFocused()
  expect(capabilityCalls).toBe(2)
  console.log(
    `[sidebar-paging-real] deferred-capability-focus capabilityCalls=${capabilityCalls} searchStillFocused=true rootMoreVisible=true`,
  )
})
