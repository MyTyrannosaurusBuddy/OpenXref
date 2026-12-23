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
  snapshot: string | null,
  staticDir: string,
  extraArgs: string[] = [],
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
    ...extraArgs,
    '-p',
    String(port),
    '--bind',
    '127.0.0.1',
  ]
  if (snapshot) args.push('--snapshot', snapshot)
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

function treeDescendantResponse(
  snapshot_id: string,
  directory: string,
  entries: string[],
  truncated = false,
  limit = 20,
) {
  return {
    snapshot_id,
    directory,
    limit,
    entries: entries.map((entry) => ({ path: entry })),
    truncated,
    work: {
      algorithm: 'sorted_directory_paths_prefix_binary_search',
      binary_search_probes: 1,
      sequential_paths_checked: entries.length,
      paths_accessed: entries.length + 1,
      entries_returned: entries.length,
    },
  }
}

function gitAncestorDirectories(repo: string, commit: string): string[] {
  const output = spawnSync(
    'git',
    ['-C', repo, 'ls-tree', '-r', '--name-only', '-z', commit],
    { encoding: 'utf8', timeout: 30_000, maxBuffer: 16 * 1024 * 1024 },
  )
  if (output.status !== 0) {
    throw new Error(`git ls-tree failed: ${output.stderr}`)
  }
  const dirs = new Set<string>()
  for (const rel of output.stdout.split('\0')) {
    if (!rel) continue
    const parts = rel.split('/')
    for (let end = 1; end < parts.length; end += 1) {
      dirs.add(parts.slice(0, end).join('/'))
    }
  }
  return [...dirs].sort((a, b) => Buffer.compare(Buffer.from(a, 'utf8'), Buffer.from(b, 'utf8')))
}

function oracleDescendants(
  allDirs: string[],
  directory: string,
  limit: number,
): { entries: string[]; truncated: boolean } {
  const prefix = directory === '' ? '' : `${directory}/`
  const matching = allDirs.filter((entry) => entry.startsWith(prefix))
  return { entries: matching.slice(0, limit), truncated: matching.length > limit }
}

interface TreeDescendantPayload {
  snapshot_id: string
  directory: string
  limit: number
  entries: Array<{ path: string }>
  truncated: boolean
}

async function treeDescendantHttp(
  serverUrl: string,
  snapshot: string,
  directory: string,
): Promise<TreeDescendantPayload> {
  const response = await fetch(
    `${serverUrl}/api/v1/tree/descendants?snapshot_id=${encodeURIComponent(snapshot)}&directory=${encodeURIComponent(directory)}`,
  )
  expect(response.status).toBe(200)
  return (await response.json()) as TreeDescendantPayload
}

function makeTreeDirFixture(): { root: string; repo: string; index: string } {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-tree-desc-'))
  const repo = path.join(root, 'repo')
  const index = path.join(root, 'index')
  fs.mkdirSync(repo, { recursive: true })
  git(repo, ['init', '-q'])
  git(repo, ['config', 'user.email', 'tree-descendant-real@example.test'])
  git(repo, ['config', 'user.name', 'Tree Descendant Real Test'])
  git(repo, ['config', 'core.autocrlf', 'false'])
  git(repo, ['config', 'commit.gpgsign', 'false'])
  write(repo, 'root.txt', 'root A\n')
  write(repo, 'other/keep/file.c', 'int keep(void) { return 1; }\n')
  write(repo, 'proj/files_only/only.c', 'int only(void) { return 0; }\n')
  write(repo, 'proj/中文 空格+%_/top.c', 'int top(void) { return 0; }\n')
  write(repo, 'proj/中文 空格+%_/sub/leaf.c', 'int leaf(void) { return 0; }\n')
  for (let i = 0; i < 21; i += 1) {
    write(repo, `proj/many/m${String(i).padStart(2, '0')}/file.c`, `int m${i}(void) { return ${i}; }\n`)
  }
  for (let i = 0; i < 20; i += 1) {
    write(repo, `proj/exact/e${String(i).padStart(2, '0')}/file.c`, `int e${i}(void) { return ${i}; }\n`)
  }
  write(repo, 'proj/deep/l0/l1/l2/l3/file.c', 'int deep(void) { return 0; }\n')
  write(repo, 'proj2/file.c', 'int proj2(void) { return 0; }\n')
  write(repo, 'proj-other/file.c', 'int projOther(void) { return 0; }\n')
  write(repo, 'renamed/old/file.c', 'int renamed(void) { return 1; }\n')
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
let dirsA: string[] = []
let dirsB: string[] = []
let serverA: Server | undefined
let serverB: Server | undefined
let serverDisabled: Server | undefined
let binary = ''

test.describe.configure({ mode: 'serial' })

test.beforeAll(async () => {
  binary = binaryPath()
  staticDir = path.join(repoRoot(), 'web', 'dist')
  if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
    throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
  }
  const fixture = makeTreeDirFixture()
  fixtureRoot = fixture.root
  repo = fixture.repo
  index = fixture.index
  commitA = git(repo, ['rev-parse', 'HEAD'])
  runChecked(binary, ['index', repo, '-o', index])
  genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
  dirsA = gitAncestorDirectories(repo, commitA)

  fs.rmSync(path.join(repo, 'other/keep/file.c'))
  fs.rmSync(path.join(repo, 'proj/exact/e05/file.c'))
  write(repo, 'moved/keep/file.c', 'int moved(void) { return 2; }\n')
  write(repo, 'proj/many/m21/file.c', 'int m21(void) { return 21; }\n')
  write(repo, 'proj/new 空格+%_/中文/file.c', 'int newDir(void) { return 3; }\n')
  git(repo, ['mv', 'renamed/old', 'renamed/new'])
  write(repo, 'root.txt', 'root B\n')
  commitAll(repo, 'generation B')
  commitB = git(repo, ['rev-parse', 'HEAD'])
  runChecked(binary, ['index', repo, '-o', index])
  genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
  dirsB = gitAncestorDirectories(repo, commitB)
  expect(genA).not.toBe(genB)
  expect(dirsB).toContain('moved/keep')
  expect(dirsB).toContain('proj/many/m21')
  expect(dirsB).not.toContain('other/keep')
  expect(dirsB).not.toContain('proj/exact/e05')
  expect(dirsA).toContain('renamed/old')
  expect(dirsA).not.toContain('renamed/new')
  expect(dirsB).toContain('renamed/new')
  expect(dirsB).not.toContain('renamed/old')
  // Untracked dirty directory must not enter the fixed B snapshot or oracle.
  write(repo, 'dirty_only/new.c', 'int dirty(void) { return 99; }\n')
  expect(dirsA).not.toContain('moved/keep')
  expect(dirsB).not.toContain('dirty_only')

  serverA = await startServer(binary, index, repo, genA, staticDir, ['--tree-descendants'])
  serverB = await startServer(binary, index, repo, genB, staticDir, ['--tree-descendants'])
  serverDisabled = await startServer(binary, index, repo, genA, staticDir)
})

test.afterAll(async () => {
  await stopServer(serverDisabled)
  await stopServer(serverB)
  await stopServer(serverA)
  if (fixtureRoot) fs.rmSync(fixtureRoot, { recursive: true, force: true })
})

async function assertHttpOracle(
  server: Server,
  snapshot: string,
  dirs: string[],
  directory: string,
) {
  const payload = await treeDescendantHttp(server.url, snapshot, directory)
  const expected = oracleDescendants(dirs, directory, 20)
  expect(payload.snapshot_id).toBe(snapshot)
  expect(payload.directory).toBe(directory)
  expect(payload.limit).toBe(20)
  expect(payload.entries.map((entry) => entry.path)).toEqual(expected.entries)
  expect(payload.truncated).toBe(expected.truncated)
  return payload
}

test('real-server recursive descendant browsing matches Git tree oracle on A/B and opens pinned directories', async ({
  page,
}) => {
  for (const [server, snapshot, dirs] of [
    [serverA!, genA, dirsA],
    [serverB!, genB, dirsB],
  ] as const) {
    for (const directory of [
      '',
      'proj',
      'proj/exact',
      'proj/many',
      'proj/files_only',
      'proj/deep/l0/l1',
      'proj/中文 空格+%_',
      'proj2',
      'proj-other',
      'moved/keep',
      'renamed',
    ]) {
      await assertHttpOracle(server, snapshot, dirs, directory)
    }
    const rootBody = await assertHttpOracle(server, snapshot, dirs, '')
    expect(rootBody.entries.map((entry) => entry.path)).not.toContain('dirty_only')
  }
  const renamedA = await assertHttpOracle(serverA!, genA, dirsA, 'renamed')
  expect(renamedA.entries).toEqual([{ path: 'renamed/old' }])
  const renamedB = await assertHttpOracle(serverB!, genB, dirsB, 'renamed')
  expect(renamedB.entries).toEqual([{ path: 'renamed/new' }])
  const exact = await assertHttpOracle(serverA!, genA, dirsA, 'proj/exact')
  expect(exact.entries).toHaveLength(20)
  expect(exact.truncated).toBe(false)
  const manyA = await assertHttpOracle(serverA!, genA, dirsA, 'proj/many')
  expect(manyA.entries).toHaveLength(20)
  expect(manyA.truncated).toBe(true)
  expect(manyA.entries.map((entry) => entry.path)).not.toContain('proj/many/m21')
  const manyB = await assertHttpOracle(serverB!, genB, dirsB, 'proj/many')
  expect(manyB.truncated).toBe(true)
  const newDirB = await assertHttpOracle(serverB!, genB, dirsB, 'proj/new 空格+%_')
  expect(newDirB.entries).toEqual([{ path: 'proj/new 空格+%_/中文' }])

  // Root directory UI on generation A.
  await page.goto(`${serverA!.url}/?dir=`)
  await expect(page.locator('.dir-row').first()).toBeVisible()
  await page.locator('.tree-descendant-open').click()
  await expect(page.locator('.tree-descendant-panel')).toBeVisible()
  const rootExpected = oracleDescendants(dirsA, '', 20)
  await expect(page.locator('.tree-descendant-entry')).toHaveText(rootExpected.entries)
  await expect(page.locator('.tree-descendant-truncated')).toBeVisible()
  await expect(page.locator('.tree-descendant-meta')).toContainText(genA)
  await expect(page.locator('.tree-descendant-meta')).toContainText('directory /')

  // Slash root alias keeps the raw URL spelling and requests canonical root.
  await page.goto(`${serverA!.url}/?dir=%2F`)
  await expect(page.locator('.dir-row').first()).toBeVisible()
  const rootAliasUrl = page.url()
  await page.locator('.tree-descendant-open').click()
  await expect(page.locator('.tree-descendant-entry')).toHaveText(rootExpected.entries)
  await expect(page.locator('.tree-descendant-meta')).toContainText('directory /')
  expect(page.url()).toBe(rootAliasUrl)
  expect(new URL(page.url()).searchParams.get('dir')).toBe('/')

  // Exact K=20 has no truncation notice; K+1 has 20 rows + truncated notice.
  await page.goto(`${serverA!.url}/?dir=proj/exact`)
  await expect(page.locator('.dir-row')).toHaveCount(20)
  const historyBefore = await page.evaluate(() => history.length)
  const urlBefore = page.url()
  await page.locator('.tree-descendant-open').click()
  await expect(page.locator('.tree-descendant-entry')).toHaveText(
    oracleDescendants(dirsA, 'proj/exact', 20).entries,
  )
  await expect(page.locator('.tree-descendant-truncated')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-empty')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-retry')).toHaveCount(0)
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)
  await page.locator('.tree-descendant-entry[data-path="proj/exact/e03"]').click()
  await expect(page.locator('.dirbar')).toContainText('e03')
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  expect(new URL(page.url()).searchParams.get('dir')).toBe('proj/exact/e03')
  await expect(page.locator('.dir-row')).toHaveCount(1)
  const directTree = await fetch(
    `${serverA!.url}/api/v1/tree?path=proj%2Fexact%2Fe03&depth=1&snapshot_id=${genA}`,
  )
  const directTreeBody = (await directTree.json()) as { entries: unknown[] }
  expect(directTreeBody.entries).toHaveLength(1)
  await expect(page.locator('.tree-descendant-open')).toBeVisible()

  await page.goto(`${serverA!.url}/?dir=proj/many`)
  await expect(page.locator('.dir-row')).toHaveCount(21)
  await expect(page.locator('.dir-more')).toHaveCount(0)
  await page.locator('.tree-descendant-open').click()
  await expect(page.locator('.tree-descendant-entry')).toHaveText(
    oracleDescendants(dirsA, 'proj/many', 20).entries,
  )
  await expect(page.locator('.tree-descendant-truncated')).toBeVisible()
  await expect(page.locator('.tree-descendant-truncated')).toContainText('first 20')
  await expect(page.locator('.tree-descendant-entry')).not.toContainText(['proj/many/m21'])

  await page.goto(`${serverA!.url}/?dir=proj/files_only`)
  await expect(page.locator('.dir-row')).toHaveCount(1)
  await page.locator('.tree-descendant-open').click()
  await expect(page.locator('.tree-descendant-empty')).toBeVisible()
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-truncated')).toHaveCount(0)

  // Unicode/space/literal +%_ directory on A.
  await page.goto(`${serverA!.url}/?dir=${encodeURIComponent('proj/中文 空格+%_')}`)
  await expect(page.locator('.dir-row')).toHaveCount(2)
  await page.locator('.tree-descendant-open').click()
  await expect(page.locator('.tree-descendant-entry')).toHaveText([
    'proj/中文 空格+%_/sub',
  ])
  await page.locator('.tree-descendant-entry').click()
  await expect(page.locator('.dirbar')).toContainText('sub')
  expect(new URL(page.url()).searchParams.get('dir')).toBe('proj/中文 空格+%_/sub')
  await expect(page.locator('.dir-row')).toHaveCount(1)

  // Generation B: moved/added/deleted/renamed directories and dirty exclusion.
  await page.goto(`${serverB!.url}/?dir=${encodeURIComponent('proj/new 空格+%_')}`)
  await expect(page.locator('.dir-row')).toHaveCount(1)
  await page.locator('.tree-descendant-open').click()
  await expect(page.locator('.tree-descendant-entry')).toHaveText([
    'proj/new 空格+%_/中文',
  ])
  await page.locator('.tree-descendant-entry').click()
  await expect(page.locator('.dirbar')).toContainText('中文')
  expect(new URL(page.url()).searchParams.get('dir')).toBe('proj/new 空格+%_/中文')
  await expect(page.locator('.dir-row')).toHaveCount(1)

  await page.goto(`${serverB!.url}/?dir=moved`)
  await expect(page.locator('.dir-row')).toHaveCount(1)
  await page.locator('.tree-descendant-open').click()
  await expect(page.locator('.tree-descendant-entry')).toHaveText(['moved/keep'])
  await expect(page.locator('.tree-descendant-meta')).toContainText(genB)

  await page.goto(`${serverB!.url}/?dir=renamed`)
  await expect(page.locator('.dir-row')).toHaveCount(1)
  await expect(page.locator('.dir-row')).toContainText('new')
  await page.locator('.tree-descendant-open').click()
  await expect(page.locator('.tree-descendant-entry')).toHaveText(['renamed/new'])
  await page.locator('.tree-descendant-entry').click()
  await expect(page.locator('.dirbar')).toContainText('new')
  expect(new URL(page.url()).searchParams.get('dir')).toBe('renamed/new')
  await expect(page.locator('.dir-row')).toHaveCount(1)

  await page.goto(`${serverB!.url}/?dir=proj/exact`)
  await page.locator('.tree-descendant-open').click()
  const exactB = oracleDescendants(dirsB, 'proj/exact', 20)
  await expect(page.locator('.tree-descendant-entry')).toHaveText(exactB.entries)
  expect(exactB.entries).not.toContain('proj/exact/e05')

  await page.goto(`${serverB!.url}/?dir=`)
  await page.locator('.tree-descendant-open').click()
  const rootB = await page.locator('.tree-descendant-entry').allTextContents()
  expect(rootB).not.toContain('dirty_only')
  expect(rootB).not.toContain('other/keep')
})

test('real-server descendant directory capability default-off hides action, shows unavailable and sends zero requests', async ({
  page,
}) => {
  const requests: string[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '').endsWith('/api/v1/tree/descendants')) {
      requests.push(request.url())
    }
  })
  await page.goto(`${serverDisabled!.url}/?dir=proj`)
  await expect(page.locator('.dir-row').first()).toBeVisible()
  await expect(page.locator('.tree-descendant-open')).toHaveCount(0)
  const unavailable = page.locator('.tree-descendant-unavailable')
  await expect(unavailable).toBeVisible()
  await expect(unavailable).toContainText('features.tree_descendant_top_k')
  await expect(unavailable).toContainText('no fallback')
  await expect(page.locator('.tree-descendant-empty')).toHaveCount(0)
  await page.waitForTimeout(150)
  expect(requests).toEqual([])
  const response = await fetch(
    `${serverDisabled!.url}/api/v1/tree/descendants?snapshot_id=${genA}&directory=proj`,
  )
  expect(response.status).toBe(409)
  const error = (await response.json()) as { code: string }
  expect(error.code).toBe('tree_descendant_unavailable')
  const caps = (await (await fetch(`${serverDisabled!.url}/api/v1/capabilities`)).json()) as {
    features: { tree_descendant_top_k: boolean }
  }
  expect(caps.features.tree_descendant_top_k).toBe(false)
})

test('real-server descendant errors, retry, wrong pin, old pin and pending races do not revive or fall back', async ({
  page,
}) => {
  // Real TCP typed 409 contract for a mismatched pin (no CURRENT fallback).
  const realMismatch = await fetch(
    `${serverB!.url}/api/v1/tree/descendants?snapshot_id=${genA}&directory=proj`,
  )
  expect(realMismatch.status).toBe(409)
  const realMismatchBody = (await realMismatch.json()) as { code: string }
  expect(realMismatchBody.code).toBe('snapshot_mismatch')

  let mode: 'server-error' | 'wrong-pin' | 'http-409' | 'pass' = 'server-error'
  const routeHandler = async (route: Route) => {
    const url = new URL(route.request().url())
    if (!url.pathname.endsWith('/api/v1/tree/descendants')) {
      await route.continue()
      return
    }
    if (mode === 'server-error') {
      await route.fulfill({
        status: 500,
        contentType: 'application/json',
        body: JSON.stringify({ error: 'boom', code: 'internal' }),
      })
      return
    }
    if (mode === 'http-409') {
      await route.fulfill({
        status: 409,
        contentType: 'application/json',
        body: JSON.stringify({
          error: 'snapshot mismatch: server serves a different snapshot',
          code: 'snapshot_mismatch',
        }),
      })
      return
    }
    if (mode === 'wrong-pin') {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(
          treeDescendantResponse(
            genB,
            url.searchParams.get('directory') ?? '',
            ['proj/wrong'],
            false,
          ),
        ),
      })
      return
    }
    await route.continue()
  }
  await page.route('**/api/v1/tree/descendants**', routeHandler)
  await page.goto(`${serverA!.url}/?dir=proj/exact`)
  await expect(page.locator('.dir-row')).toHaveCount(20)
  const urlBefore = page.url()
  await page.locator('.tree-descendant-open').click()
  const error = page.locator('.tree-descendant-error')
  await expect(error).toBeVisible()
  await expect(error).toContainText('HTTP 500')
  await expect(error).toHaveAttribute('data-error-code', 'internal')
  await expect(error).toHaveAttribute('data-http-status', '500')
  await expect(page.locator('.tree-descendant-retry')).toBeVisible()
  mode = 'pass'
  await page.locator('.tree-descendant-retry').click()
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(20)
  await expect(page.locator('.tree-descendant-error')).toHaveCount(0)
  await page.locator('.tree-descendant-close').click()
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)

  mode = 'http-409'
  await page.locator('.tree-descendant-open').click()
  await expect(error).toBeVisible()
  await expect(error).toHaveClass(/tree-descendant-snapshot-mismatch/)
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toContainText('No fallback to the current snapshot was performed')
  await expect(error).toContainText(genA)
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-empty')).toHaveCount(0)
  await page.locator('.tree-descendant-close').click()
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)

  mode = 'wrong-pin'
  await page.locator('.tree-descendant-open').click()
  await expect(error).toBeVisible()
  await expect(error).toHaveClass(/tree-descendant-snapshot-mismatch/)
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toContainText('No fallback to the current snapshot was performed')
  await expect(error).toContainText(genA)
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-empty')).toHaveCount(0)
  expect(page.url()).toBe(urlBefore)
  await expect(page.locator('.dir-row')).toHaveCount(20)
  mode = 'pass'
  await page.locator('.tree-descendant-retry').click()
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(20)
  await page.unroute('**/api/v1/tree/descendants**', routeHandler)
  await page.locator('.tree-descendant-close').click()

  // Old pinned URL on generation B must not silently fall back to CURRENT B.
  const oldPinRequests: string[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.endsWith('/api/v1/tree/descendants')) oldPinRequests.push(request.url())
  })
  await page.goto(`${serverB!.url}/?dir=proj&snapshot_id=${genA}`)
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('.tree-descendant-open')).toHaveCount(0)
  await expect(page.locator('.dir-row')).toHaveCount(0)
  await page.waitForTimeout(150)
  expect(oldPinRequests).toEqual([])
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)
  expect(new URL(page.url()).searchParams.get('dir')).toBe('proj')

  // Pending switch directory / close panel / Back-Forward on the real server.
  const gates = [makeGate(), makeGate(), makeGate()]
  let gateIndex = 0
  const delayHandler = async (route: Route) => {
    const url = new URL(route.request().url())
    if (!url.pathname.endsWith('/api/v1/tree/descendants')) {
      await route.continue()
      return
    }
    const gate = gates[gateIndex]
    gateIndex += 1
    if (gate) {
      gate.markStarted()
      await gate.promise
    }
    await route.continue()
  }
  await page.route('**/api/v1/tree/descendants**', delayHandler)
  await page.goto(`${serverA!.url}/?dir=proj`)
  await expect(page.locator('.dir-row')).toHaveCount(5)
  await page.locator('.dir-row', { hasText: 'exact' }).click()
  await expect(page.locator('.dir-row')).toHaveCount(20)
  await page.locator('.tree-descendant-open').click()
  await gates[0].started
  await expect(page.locator('.tree-descendant-loading')).toBeVisible()
  await page.locator('.dir-row').first().click()
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  await expect(page.locator('.dir-row')).toHaveCount(1)
  gates[0].release()
  await page.waitForTimeout(150)
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-open')).toBeEnabled()
  await expect(page.locator('.dir-row')).toHaveCount(1)

  await page.locator('.tree-descendant-open').click()
  await gates[1].started
  await expect(page.locator('.tree-descendant-loading')).toBeVisible()
  await page.locator('.tree-descendant-close').click()
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-open')).toBeFocused()
  gates[1].release()
  await page.waitForTimeout(150)
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-open')).toBeEnabled()

  await page.goto(`${serverA!.url}/?dir=proj`)
  await expect(page.locator('.dir-row')).toHaveCount(5)
  await page.locator('.dir-row', { hasText: 'exact' }).click()
  await expect(page.locator('.dir-row')).toHaveCount(20)
  await page.locator('.tree-descendant-open').click()
  await gates[2].started
  await expect(page.locator('.tree-descendant-loading')).toBeVisible()
  await page.goBack()
  await expect(page.locator('.dir-row')).toHaveCount(5)
  expect(new URL(page.url()).searchParams.get('dir')).toBe('proj')
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  gates[2].release()
  await page.waitForTimeout(150)
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-open')).toBeEnabled()
  await page.goForward()
  await expect(page.locator('.dir-row')).toHaveCount(20)
  expect(new URL(page.url()).searchParams.get('dir')).toBe('proj/exact')
  await expect(page.locator('.tree-descendant-panel')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(0)
  await expect(page.locator('.tree-descendant-open')).toBeEnabled()
  await page.locator('.tree-descendant-open').click()
  await expect(page.locator('.tree-descendant-entry')).toHaveCount(20)
  await page.unroute('**/api/v1/tree/descendants**', delayHandler)
})
