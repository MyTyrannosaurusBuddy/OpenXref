import { expect, test, type Page } from '@playwright/test'
import { spawn, spawnSync, type ChildProcess } from 'node:child_process'
import fs from 'node:fs'
import http from 'node:http'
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

function retainedFixturePath(): string {
  const root = repoRoot()
  const exe = process.platform === 'win32' ? 'retained_web_fixture.exe' : 'retained_web_fixture'
  const candidates = [
    process.env.XREF_RETAINED_FIXTURE_BIN,
    path.join(root, 'target', 'release', 'examples', exe),
    path.join(root, 'target', 'debug', 'examples', exe),
  ].filter((value): value is string => Boolean(value))
  for (const candidate of candidates) {
    if (fs.existsSync(candidate)) return candidate
  }
  throw new Error(
    `retained_web_fixture example not found; run \`cargo build --release --locked -p xref-server --example retained_web_fixture\` or set XREF_RETAINED_FIXTURE_BIN (tried ${candidates.join(', ')})`,
  )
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

function gitBlob(repo: string, commit: string, relPath: string): string {
  const result = spawnSync('git', ['-C', repo, 'show', `${commit}:${relPath}`], {
    encoding: 'utf8',
    timeout: 30_000,
    maxBuffer: 16 * 1024 * 1024,
  })
  if (result.status !== 0) {
    throw new Error(
      `git show ${commit}:${relPath} failed (${result.status}): ${result.stderr}`,
    )
  }
  return result.stdout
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

interface RunningProcess {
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
  extraArgs: string[] = [],
): Promise<RunningProcess> {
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
      ...extraArgs,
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
      // Server not listening yet.
    }
    if (Date.now() > deadline) {
      child.kill()
      throw new Error(`xref serve did not become healthy:\n${output}`)
    }
    await new Promise((resolve) => setTimeout(resolve, 100))
  }
}

async function startRetainedFixture(
  fixtureBinary: string,
  index: string,
  repo: string,
  defaultGeneration: string,
  pinned: string[],
): Promise<RunningProcess> {
  const port = await freePort()
  let output = ''
  const args = [
    '--index',
    index,
    '--root',
    repo,
    '--default',
    defaultGeneration,
    '--bind',
    '127.0.0.1',
    '--port',
    String(port),
  ]
  for (const pin of pinned) args.push('--pin', pin)
  const child = spawn(fixtureBinary, args, {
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
      throw new Error(
        `retained_web_fixture exited before serving (${child.exitCode}):\n${output}`,
      )
    }
    try {
      const response = await fetch(
        `${url}/api/v1/workspace?snapshot_id=${encodeURIComponent(defaultGeneration)}`,
      )
      if (response.ok) return { child, url, port, logs: () => output }
    } catch {
      // Fixture not listening yet.
    }
    if (Date.now() > deadline) {
      child.kill()
      throw new Error(`retained_web_fixture did not become ready:\n${output}`)
    }
    await new Promise((resolve) => setTimeout(resolve, 100))
  }
}

async function stopProcess(child: ChildProcess | undefined) {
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

interface RunningProxy {
  server: http.Server
  url: string
  port: number
}

function isRetainedRoute(
  pathname: string,
  snapshotId: string | null,
  defaultGeneration: string,
): boolean {
  // The test-only retained fixture mounts the real #252/#250 fixed-generation
  // API adapters (stats/workspace/file/tree/history/pages/...). Static files
  // and server-level capabilities come from the default server; a pinned
  // non-default capabilities request goes to retained (honest 404 -> legacy
  // capability mode) instead of returning the default snapshot's identity.
  if (pathname === '/api/v1/health') return false
  if (pathname === '/api/v1/capabilities') {
    return snapshotId !== null && snapshotId !== defaultGeneration
  }
  return pathname.startsWith('/api/v1/')
}

async function startProxy(
  retainedUrl: string,
  defaultUrl: string,
  defaultGeneration: string,
): Promise<RunningProxy> {
  const retained = new URL(retainedUrl)
  const fallback = new URL(defaultUrl)
  const server = http.createServer((req, res) => {
    const incoming = new URL(req.url ?? '/', 'http://127.0.0.1')
    const target = isRetainedRoute(
      incoming.pathname,
      incoming.searchParams.get('snapshot_id'),
      defaultGeneration,
    )
      ? retained
      : fallback
    const headers = { ...req.headers, host: target.host }
    const upstream = http.request(
      {
        hostname: target.hostname,
        port: Number(target.port),
        method: req.method,
        path: req.url,
        headers,
      },
      (upstreamResponse) => {
        res.writeHead(upstreamResponse.statusCode ?? 502, upstreamResponse.headers)
        upstreamResponse.pipe(res)
      },
    )
    upstream.on('error', (error) => {
      if (!res.headersSent) res.writeHead(502, { 'content-type': 'text/plain' })
      res.end(String(error))
    })
    req.pipe(upstream)
  })
  const port = await new Promise<number>((resolve, reject) => {
    server.once('error', reject)
    server.listen(0, '127.0.0.1', () => {
      const address = server.address()
      resolve(typeof address === 'object' && address ? address.port : 0)
    })
  })
  return { server, url: `http://127.0.0.1:${port}`, port }
}

async function stopProxy(proxy: RunningProxy | undefined) {
  if (!proxy) return
  await new Promise<void>((resolve) => {
    const timer = setTimeout(resolve, 2000)
    proxy.server.close(() => {
      clearTimeout(timer)
      resolve()
    })
    proxy.server.closeAllConnections?.()
  })
}

const TARGET = 'src/相邻 空格+百分%字面.c'
const NEIGHBOR = 'src/相邻 空格+百分%字面-邻.c'
const OLD_NAME = 'src/旧 名字+%.c'
const NEW_NAME = 'src/新 名字+%.c'

const targetContent = (marker: string, number: number) =>
  `int version_${marker} = ${number}; /* ${marker} exact */\nint adjacent_${marker} = ${number};\nint tail_${marker} = ${number};\n`

const oldNameContent = (marker: string, number: number) =>
  `int old_name_${marker} = ${number}; /* ${marker} old literal path */\n`

const neighborContent = (marker: string, number: number) =>
  `int neighbor_${marker} = ${number}; /* ${marker} adjacent sibling */\n`

function write(repo: string, rel: string, content: string) {
  const full = path.join(repo, rel)
  fs.mkdirSync(path.dirname(full), { recursive: true })
  fs.writeFileSync(full, content, 'utf8')
}

function commitAll(repo: string, message: string): string {
  git(repo, ['add', '-A'])
  git(repo, ['commit', '-q', '-m', message])
  return git(repo, ['rev-parse', 'HEAD'])
}

interface HistoryEntry {
  commit: string
  parents: string[]
  author_name: string
  author_email: string
  author_time: number
  committer_time: number
  subject: string
}

test.describe.serial('real TCP file history pinned-version links (#255)', () => {
  let tempRoot = ''
  let repo = ''
  let index = ''
  let staticDir = ''
  let binary = ''
  let fixtureBinary = ''
  let genA = ''
  let genB = ''
  let genDirty = ''
  let commitC = ''
  let commitA = ''
  let commitB = ''
  let intermediateCommits: string[] = []
  let expectedALine = ''
  let expectedBLine = ''
  let expectedAFirstLine = ''
  let expectedBFirstLine = ''
  let retained: RunningProcess | undefined
  let defaultLegacyB: RunningProcess | undefined
  let defaultA: RunningProcess | undefined
  let defaultPagesB: RunningProcess | undefined
  let proxy: RunningProxy | undefined

  test.beforeAll(async () => {
    binary = binaryPath()
    fixtureBinary = retainedFixturePath()
    staticDir = path.join(repoRoot(), 'web', 'dist')
    if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
      throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
    }
    tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-history-version-real-'))
    repo = path.join(tempRoot, 'repo')
    index = path.join(tempRoot, 'index')
    fs.mkdirSync(repo, { recursive: true })
    git(repo, ['init', '-q'])
    git(repo, ['config', 'user.name', 'History Version Tester'])
    git(repo, ['config', 'user.email', 'history-version@example.test'])
    git(repo, ['config', 'core.autocrlf', 'false'])
    git(repo, ['config', 'core.quotepath', 'false'])
    git(repo, ['config', 'core.precomposeunicode', 'false'])
    git(repo, ['config', 'commit.gpgsign', 'false'])

    // Fixed commit C (prelude, not serviceable): adds the adjacent literal
    // paths and the old name that will be renamed/deleted at A.
    write(repo, TARGET, targetContent('C', 0))
    write(repo, NEIGHBOR, neighborContent('C', 0))
    write(repo, OLD_NAME, oldNameContent('C', 0))
    commitC = commitAll(repo, 'C prelude add adjacent paths')

    // Fixed commit A: old literal path is renamed/deleted (absent at A).
    write(repo, TARGET, targetContent('A', 1))
    write(repo, NEIGHBOR, neighborContent('A', 1))
    fs.rmSync(path.join(repo, OLD_NAME))
    write(repo, NEW_NAME, 'int new_name_A = 1; /* renamed at A */\n')
    commitA = commitAll(repo, 'A modify target and rename old literal path')
    runChecked(binary, ['index', repo, '-o', index])
    genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

    // Twenty intermediate history commits push A onto continuation page 2.
    intermediateCommits = []
    for (let i = 2; i <= 21; i += 1) {
      write(repo, TARGET, targetContent('I', i))
      intermediateCommits.push(
        commitAll(repo, `history hit ${String(i).padStart(2, '0')}`),
      )
    }

    // Fixed commit B (current HEAD and current/default snapshot): target
    // content B, adjacent neighbor B, old literal path re-added.
    write(repo, TARGET, targetContent('B', 22))
    write(repo, NEIGHBOR, neighborContent('B', 22))
    write(repo, OLD_NAME, oldNameContent('B', 22))
    commitB = commitAll(repo, 'B current target content and re-add old name')
    runChecked(binary, ['index', repo, '-o', index])
    genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
    expect(genA).not.toBe(genB)
    expect(commitA).not.toBe(commitB)
    expect(fs.existsSync(path.join(index, 'generations', genA))).toBe(true)
    expect(fs.existsSync(path.join(index, 'generations', genB))).toBe(true)

    // Live working tree is dirty AFTER capture; no snapshot or API response
    // may use this content instead of the immutable Git blobs. Also capture a
    // real dirty generation (servable as an extra negative-control pin) to
    // prove dirty provenance is never accepted as actual clean Git evidence.
    write(repo, TARGET, targetContent('DIRTY_LIVE', 999))
    write(repo, 'dirty-untracked.txt', 'must never appear in any pinned version\n')
    runChecked(binary, ['index', repo, '-o', index])
    genDirty = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
    expect(genDirty).not.toBe(genB)
    expect(genDirty).not.toBe(genA)

    expectedAFirstLine = gitBlob(repo, commitA, TARGET).split('\n')[0]
    expectedBFirstLine = gitBlob(repo, commitB, TARGET).split('\n')[0]
    expectedALine = gitBlob(repo, commitA, TARGET).split('\n')[1]
    expectedBLine = gitBlob(repo, commitB, TARGET).split('\n')[1]
    expect(expectedAFirstLine).toContain('version_A = 1')
    expect(expectedBFirstLine).toContain('version_B = 22')
    expect(expectedAFirstLine).not.toContain('DIRTY_LIVE')
    expect(expectedBLine).toContain('adjacent_B = 22')
  })

  test.afterAll(async () => {
    await stopProxy(proxy)
    await stopProcess(retained?.child)
    await stopProcess(defaultLegacyB?.child)
    await stopProcess(defaultA?.child)
    await stopProcess(defaultPagesB?.child)
    if (tempRoot) fs.rmSync(tempRoot, { recursive: true, force: true })
  })

  test('retained A/B real TCP fixture proves A and B history rows, literal paths, paging, copy and non-serviceable commits', async ({
    page,
  }) => {
    retained = await startRetainedFixture(fixtureBinary, index, repo, genB, [
      genA,
      genDirty,
    ])
    defaultPagesB = await startServer(binary, index, repo, genB, staticDir, [
      '--file-history-pages',
    ])
    proxy = await startProxy(retained.url, defaultPagesB.url, genB)
    await page.addInitScript(() => {
      ;(window as unknown as { __copiedVersionLinks: string[] }).__copiedVersionLinks = []
      Object.defineProperty(navigator, 'clipboard', {
        configurable: true,
        value: {
          writeText: async (text: string) => {
            ;(
              window as unknown as { __copiedVersionLinks: string[] }
            ).__copiedVersionLinks.push(text)
          },
        },
      })
    })

    // Independent real TCP workspace/file/capture oracle from the retained
    // router (default B, resident A; C is history-only and nonresident).
    const workspaceA = await fetch(
      `${retained.url}/api/v1/workspace?snapshot_id=${encodeURIComponent(genA)}`,
    )
    expect(workspaceA.status).toBe(200)
    const workspaceABody = (await workspaceA.json()) as {
      snapshot_id: string
      generation: string
      source_revision: {
        kind: string
        status: string
        commit: string
        dirty: boolean
        capture: { captured_files: number; matched_head_blobs: number }
      }
    }
    expect(workspaceABody.snapshot_id).toBe(genA)
    expect(workspaceABody.generation).toBe(genA)
    expect(workspaceABody.source_revision.kind).toBe('git')
    expect(workspaceABody.source_revision.status).toBe('clean')
    expect(workspaceABody.source_revision.commit).toBe(commitA)
    expect(workspaceABody.source_revision.dirty).toBe(false)
    expect(workspaceABody.source_revision.capture.captured_files).toBeGreaterThan(0)
    expect(workspaceABody.source_revision.capture.matched_head_blobs).toBe(
      workspaceABody.source_revision.capture.captured_files,
    )
    const workspaceB = await fetch(
      `${retained.url}/api/v1/workspace?snapshot_id=${encodeURIComponent(genB)}`,
    )
    expect(workspaceB.status).toBe(200)
    const workspaceBBody = (await workspaceB.json()) as {
      snapshot_id: string
      generation: string
      source_revision: { status: string; commit: string }
    }
    expect(workspaceBBody.snapshot_id).toBe(genB)
    expect(workspaceBBody.generation).toBe(genB)
    expect(workspaceBBody.source_revision.status).toBe('clean')
    expect(workspaceBBody.source_revision.commit).toBe(commitB)

    const fileA = await fetch(
      `${retained.url}/api/v1/file?path=${encodeURIComponent(TARGET)}&start_line=0&end_line=1&snapshot_id=${encodeURIComponent(genA)}`,
    )
    expect(fileA.status).toBe(200)
    const fileABody = (await fileA.json()) as {
      snapshot_id: string
      path: string
      lines: string[]
      end_line: number
    }
    expect(fileABody.snapshot_id).toBe(genA)
    expect(fileABody.path).toBe(TARGET)
    expect(fileABody.end_line).toBe(1)
    expect(fileABody.lines).toEqual([expectedAFirstLine])
    const fileB = await fetch(
      `${retained.url}/api/v1/file?path=${encodeURIComponent(TARGET)}&start_line=0&end_line=1&snapshot_id=${encodeURIComponent(genB)}`,
    )
    expect(fileB.status).toBe(200)
    const fileBBody = (await fileB.json()) as {
      snapshot_id: string
      path: string
      lines: string[]
    }
    expect(fileBBody.snapshot_id).toBe(genB)
    expect(fileBBody.path).toBe(TARGET)
    expect(fileBBody.lines).toEqual([expectedBFirstLine])
    // Old literal path is absent at A (rename/delete), present at B.
    const oldAtA = await fetch(
      `${retained.url}/api/v1/file?path=${encodeURIComponent(OLD_NAME)}&start_line=0&end_line=1&snapshot_id=${encodeURIComponent(genA)}`,
    )
    expect(oldAtA.status).toBe(404)
    const oldAtBBody = await fetch(
      `${retained.url}/api/v1/file?path=${encodeURIComponent(OLD_NAME)}&start_line=0&end_line=1&snapshot_id=${encodeURIComponent(genB)}`,
    )
    expect(oldAtBBody.status).toBe(200)
    // Nonresident/wrong pin is explicit 409 and never falls back to B.
    const nonresident = await fetch(
      `${retained.url}/api/v1/workspace?snapshot_id=${encodeURIComponent('not-a-resident-snapshot')}`,
    )
    expect(nonresident.status).toBe(409)
    expect(((await nonresident.json()) as { code: string }).code).toBe('snapshot_mismatch')
    // Real dirty generation workspace response is 200 with dirty provenance
    // (commit null); the browser must reject it as proof.
    const dirtyWorkspace = await fetch(
      `${retained.url}/api/v1/workspace?snapshot_id=${encodeURIComponent(genDirty)}`,
    )
    expect(dirtyWorkspace.status).toBe(200)
    const dirtyWorkspaceBody = (await dirtyWorkspace.json()) as {
      snapshot_id: string
      generation: string
      source_revision: { status: string; commit: unknown; dirty: boolean }
    }
    expect(dirtyWorkspaceBody.snapshot_id).toBe(genDirty)
    expect(dirtyWorkspaceBody.generation).toBe(genDirty)
    expect(dirtyWorkspaceBody.source_revision.status).toBe('dirty')
    expect(dirtyWorkspaceBody.source_revision.commit).toBeNull()
    expect(dirtyWorkspaceBody.source_revision.dirty).toBe(true)

    // Full raw Git log oracle for the literal target path at B.
    const gitLogOracle = git(repo, ['log', '--format=%H', commitB, '--', TARGET]).split(
      '\n',
    )
    expect(gitLogOracle).toHaveLength(23)
    expect(gitLogOracle[gitLogOracle.length - 2]).toBe(commitA)
    expect(gitLogOracle[gitLogOracle.length - 1]).toBe(commitC)

    const workspaceRequests: URL[] = []
    const boundedFileRequests: URL[] = []
    const pagesRequests: URL[] = []
    const allFileRequests: URL[] = []
    const statsRequests: URL[] = []
    const treeRequests: URL[] = []
    page.on('request', (request) => {
      const url = new URL(request.url())
      const p = url.pathname.replace(/^\/openxref/, '')
      if (p === '/api/v1/stats') statsRequests.push(url)
      if (p === '/api/v1/tree') treeRequests.push(url)
      if (p === '/api/v1/workspace') workspaceRequests.push(url)
      if (p === '/api/v1/file') {
        allFileRequests.push(url)
        if (
          url.searchParams.get('start_line') === '0' &&
          url.searchParams.get('end_line') === '1'
        ) {
          boundedFileRequests.push(url)
        }
      }
      if (p === '/api/v1/file/history/pages') pagesRequests.push(url)
    })

    const opened = new URL(`${proxy.url}/`)
    opened.searchParams.set('path', TARGET)
    opened.searchParams.set('line', '3')
    opened.searchParams.set('snapshot_id', genB)
    await page.goto(opened.toString())
    await expect(page.locator('#filebar')).toContainText('字面.c')
    await expect(page.locator('.cm-content')).toContainText('version_B = 22')
    await expect(page.locator('.cm-content')).not.toContainText('version_A = 1')
    await expect(page.locator('.cm-content')).not.toContainText('DIRTY_LIVE')
    const openedUrl = page.url()
    expect(workspaceRequests).toHaveLength(0)
    expect(boundedFileRequests).toHaveLength(0)
    expect(pagesRequests).toHaveLength(0)

    await page.locator('.file-history-open').click()
    const rows = page.locator('.file-history-entry')
    await expect(rows).toHaveCount(20, { timeout: 60_000 })
    expect(pagesRequests).toHaveLength(1)
    expect(pagesRequests[0].searchParams.get('snapshot_id')).toBe(genB)
    expect(pagesRequests[0].searchParams.get('path')).toBe(TARGET)
    expect(workspaceRequests).toHaveLength(0)
    expect(boundedFileRequests).toHaveLength(0)

    await page.locator('.file-history-more').click()
    await expect(rows).toHaveCount(23)
    expect(pagesRequests).toHaveLength(2)
    // Initial-page rows and continuation rows both carry the explicit action.
    await expect(page.locator('.file-history-version-verify')).toHaveCount(23)
    await expect(page.locator('.file-history-version-pin')).toHaveCount(23)
    const rowCommits = await page
      .locator('.file-history-entry')
      .evaluateAll((elements) =>
        elements.map((element) => (element as HTMLElement).dataset.commit ?? ''),
      )
    expect(rowCommits).toEqual(gitLogOracle)
    expect(workspaceRequests).toHaveLength(0)
    expect(boundedFileRequests).toHaveLength(0)

    // Continuation-page A row: explicit candidate pin + keyboard Enter.
    const rowA = page.locator(`.file-history-entry[data-commit="${commitA}"]`)
    await expect(rowA).toHaveCount(1)
    await rowA.locator('.file-history-version-pin').fill(genA)
    const workspaceAResponse = page.waitForResponse((response) => {
      const url = new URL(response.url())
      return (
        url.pathname === '/api/v1/workspace' &&
        url.searchParams.get('snapshot_id') === genA
      )
    })
    const fileAResponse = page.waitForResponse((response) => {
      const url = new URL(response.url())
      return (
        url.pathname === '/api/v1/file' &&
        url.searchParams.get('start_line') === '0' &&
        url.searchParams.get('end_line') === '1' &&
        url.searchParams.get('snapshot_id') === genA
      )
    })
    await rowA.locator('.file-history-version-pin').press('Enter')
    const wsAResponse = await workspaceAResponse
    const fileAResponseObj = await fileAResponse
    expect(wsAResponse.status()).toBe(200)
    const wsABody = (await wsAResponse.json()) as {
      snapshot_id: string
      generation: string
      source_revision: { status: string; commit: string }
    }
    expect(wsABody.snapshot_id).toBe(genA)
    expect(wsABody.generation).toBe(genA)
    expect(wsABody.source_revision.status).toBe('clean')
    expect(wsABody.source_revision.commit).toBe(commitA)
    expect(fileAResponseObj.status()).toBe(200)
    const fileAJson = (await fileAResponseObj.json()) as {
      snapshot_id: string
      path: string
      lines: string[]
    }
    expect(fileAJson.snapshot_id).toBe(genA)
    expect(fileAJson.path).toBe(TARGET)
    expect(fileAJson.lines).toEqual([expectedAFirstLine])
    const linkA = rowA.locator('.file-history-version-link')
    await expect(linkA).toBeVisible()
    await expect(rowA.locator('.file-history-version-status')).toHaveAttribute(
      'data-version-state',
      'ready',
    )
    expect(workspaceRequests).toHaveLength(1)
    expect(boundedFileRequests).toHaveLength(1)
    expect([...workspaceRequests[0].searchParams.keys()].sort()).toEqual([
      'snapshot_id',
    ])
    expect(workspaceRequests[0].searchParams.get('snapshot_id')).toBe(genA)
    expect([...boundedFileRequests[0].searchParams.keys()].sort()).toEqual([
      'end_line',
      'path',
      'snapshot_id',
      'start_line',
    ])
    expect(boundedFileRequests[0].searchParams.get('path')).toBe(TARGET)
    expect(boundedFileRequests[0].searchParams.get('start_line')).toBe('0')
    expect(boundedFileRequests[0].searchParams.get('end_line')).toBe('1')
    expect(boundedFileRequests[0].searchParams.get('snapshot_id')).toBe(genA)
    for (const forbidden of ['repo', 'root', 'commit', 'revision']) {
      expect(boundedFileRequests[0].searchParams.has(forbidden)).toBe(false)
    }
    const hrefA = await linkA.getAttribute('href')
    expect(hrefA).not.toBeNull()
    const linkAUrl = new URL(hrefA!)
    expect(linkAUrl.origin).toBe(proxy.url)
    expect(linkAUrl.pathname).toBe('/')
    expect([...linkAUrl.searchParams.keys()].sort()).toEqual(['path', 'snapshot_id'])
    expect(linkAUrl.searchParams.get('path')).toBe(TARGET)
    expect(linkAUrl.searchParams.get('snapshot_id')).toBe(genA)
    expect(linkAUrl.searchParams.has('line')).toBe(false)
    expect(linkAUrl.searchParams.has('char')).toBe(false)
    // Verification never auto-navigates or replaces the current B file.
    expect(page.url()).toBe(openedUrl)
    await expect(page.locator('.cm-content')).toContainText('version_B = 22')
    await expect(page.locator('.cm-content')).not.toContainText('version_A = 1')
    await rowA.locator('.file-history-version-copy').click()
    await expect(rowA.locator('.file-history-version-copy-status')).toHaveText('Copied')
    const copied = await page.evaluate(
      () =>
        (window as unknown as { __copiedVersionLinks: string[] }).__copiedVersionLinks,
    )
    expect(copied).toEqual([hrefA])
    expect(page.url()).toBe(openedUrl)

    // Explicitly selecting the real dirty generation (which is resident and
    // echoes snapshot_id/generation) must still be rejected: dirty provenance
    // with commit null is not actual clean Git evidence and issues no file read.
    const beforeDirtyWorkspace = workspaceRequests.length
    const beforeDirtyBounded = boundedFileRequests.length
    await rowA.locator('.file-history-version-pin').fill(genDirty)
    await rowA.locator('.file-history-version-verify').click()
    const dirtyError = rowA.locator('.file-history-version-unavailable')
    await expect(dirtyError).toBeVisible()
    await expect(dirtyError).toHaveAttribute(
      'data-error-code',
      'workspace_provenance_unavailable',
    )
    await expect(dirtyError).toHaveAttribute('data-stage', 'workspace')
    await expect(dirtyError).toHaveAttribute('data-http-status', '200')
    await expect(rowA.locator('.file-history-version-link')).toHaveCount(0)
    expect(workspaceRequests.length).toBe(beforeDirtyWorkspace + 1)
    expect(boundedFileRequests.length).toBe(beforeDirtyBounded)
    await expect(page.locator('.cm-content')).toContainText('version_B = 22')
    // Re-verify A after the dirty negative cleared the row output so the real
    // link exists for the same-origin B->A navigation below.
    await rowA.locator('.file-history-version-pin').fill(genA)
    await rowA.locator('.file-history-version-verify').click()
    await expect(linkA).toBeVisible()
    await expect(rowA.locator('.file-history-version-status')).toHaveAttribute(
      'data-version-state',
      'ready',
    )

    // Current B row succeeds without a candidate input and its link renders
    // the real B snapshot URL on this retained default-B fixture.
    const rowB = page.locator(`.file-history-entry[data-commit="${commitB}"]`)
    const workspaceBResponse = page.waitForResponse((response) => {
      const url = new URL(response.url())
      return (
        url.pathname === '/api/v1/workspace' &&
        url.searchParams.get('snapshot_id') === genB
      )
    })
    const fileBResponse = page.waitForResponse((response) => {
      const url = new URL(response.url())
      return (
        url.pathname === '/api/v1/file' &&
        url.searchParams.get('start_line') === '0' &&
        url.searchParams.get('end_line') === '1' &&
        url.searchParams.get('snapshot_id') === genB
      )
    })
    await rowB.locator('.file-history-version-verify').click()
    expect((await workspaceBResponse).status()).toBe(200)
    expect((await fileBResponse).status()).toBe(200)
    const linkB = rowB.locator('.file-history-version-link')
    await expect(linkB).toBeVisible()
    const hrefB = await linkB.getAttribute('href')
    const linkBUrl = new URL(hrefB!)
    expect(linkBUrl.pathname).toBe('/')
    expect(linkBUrl.searchParams.get('path')).toBe(TARGET)
    expect(linkBUrl.searchParams.get('snapshot_id')).toBe(genB)
    expect(linkBUrl.searchParams.has('line')).toBe(false)
    expect(workspaceRequests).toHaveLength(4)
    expect(boundedFileRequests).toHaveLength(3)

    // Click the actual copied/linked A URL on this same retained/proxy origin
    // (NOT another origin): bootstrap must request pinned stats/tree for genA
    // and read the real A Git blob from the retained adapters, never B/dirty.
    const beforeSameOriginAStats = statsRequests.length
    const beforeSameOriginATree = treeRequests.length
    const beforeSameOriginAFiles = allFileRequests.length
    await Promise.all([
      page.waitForURL((url) => {
        return (
          url.origin === proxy!.url &&
          url.searchParams.get('snapshot_id') === genA &&
          url.searchParams.get('path') === TARGET
        )
      }),
      linkA.click(),
    ])
    await expect(page.locator('#filebar')).toContainText('字面.c')
    await expect(page.locator('.cm-content')).toContainText('version_A = 1')
    await expect(page.locator('.cm-content')).toContainText(expectedALine.trim())
    await expect(page.locator('.cm-content')).not.toContainText('version_B = 22')
    await expect(page.locator('.cm-content')).not.toContainText('DIRTY_LIVE')
    const sameOriginAUrl = new URL(page.url())
    expect(sameOriginAUrl.origin).toBe(proxy.url)
    expect(sameOriginAUrl.searchParams.get('snapshot_id')).toBe(genA)
    expect(sameOriginAUrl.searchParams.get('path')).toBe(TARGET)
    expect(sameOriginAUrl.searchParams.get('line')).toBe('1')
    const sameOriginAStats = statsRequests.slice(beforeSameOriginAStats)
    expect(sameOriginAStats.length).toBeGreaterThanOrEqual(1)
    expect(sameOriginAStats[0].searchParams.get('snapshot_id')).toBe(genA)
    const sameOriginATree = treeRequests.slice(beforeSameOriginATree)
    expect(sameOriginATree.length).toBeGreaterThanOrEqual(1)
    expect(
      sameOriginATree.every(
        (url) => url.searchParams.get('snapshot_id') === genA,
      ),
    ).toBe(true)
    const sameOriginAFiles = allFileRequests.slice(beforeSameOriginAFiles)
    expect(sameOriginAFiles.length).toBeGreaterThanOrEqual(1)
    expect(
      sameOriginAFiles.every(
        (url) =>
          url.searchParams.get('snapshot_id') === genA &&
          url.searchParams.get('path') === TARGET,
      ),
    ).toBe(true)

    // Back on retained A/B proxy: an older history commit C has no serviceable
    // snapshot; genA's clean commit A mismatches C, and a nonresident pin gets
    // explicit 409 snapshot_mismatch. No bounded file request is made.
    const beforeNonServiceableWorkspace = workspaceRequests.length
    const beforeNonServiceableFile = boundedFileRequests.length
    await page.goto(opened.toString())
    await expect(page.locator('#filebar')).toContainText('字面.c')
    await page.locator('.file-history-open').click()
    await expect(rows).toHaveCount(20, { timeout: 60_000 })
    await page.locator('.file-history-more').click()
    await expect(rows).toHaveCount(23)
    const rowC = page.locator(`.file-history-entry[data-commit="${commitC}"]`)
    await expect(rowC).toHaveCount(1)
    await rowC.locator('.file-history-version-pin').fill(genA)
    await rowC.locator('.file-history-version-verify').click()
    const rowCError = rowC.locator('.file-history-version-unavailable')
    await expect(rowCError).toBeVisible()
    await expect(rowCError).toHaveAttribute('data-error-code', 'revision_mismatch')
    await expect(rowCError).toHaveAttribute('data-stage', 'workspace')
    await expect(rowC.locator('.file-history-version-link')).toHaveCount(0)
    expect(workspaceRequests.length).toBe(beforeNonServiceableWorkspace + 1)
    expect(boundedFileRequests.length).toBe(beforeNonServiceableFile)
    await expect(page.locator('.cm-content')).toContainText('version_B = 22')
    await rowC.locator('.file-history-version-pin').fill('not-a-resident-snapshot')
    await rowC.locator('.file-history-version-verify').click()
    await expect(rowCError).toHaveAttribute('data-error-code', 'snapshot_mismatch')
    await expect(rowCError).toHaveAttribute('data-stage', 'workspace')
    await expect(rowCError).toHaveAttribute('data-http-status', '409')
    await expect(rowCError).toHaveAttribute('data-server-code', 'snapshot_mismatch')
    expect(workspaceRequests.length).toBe(beforeNonServiceableWorkspace + 2)
    expect(boundedFileRequests.length).toBe(beforeNonServiceableFile)
    // Byte-literal padded pin is sent untrimmed and rejected by the server.
    const paddedPin = ` ${genA} `
    await rowC.locator('.file-history-version-pin').fill(paddedPin)
    const paddedRequest = page.waitForRequest((request) => {
      const url = new URL(request.url())
      return url.pathname === '/api/v1/workspace'
    })
    await rowC.locator('.file-history-version-verify').click()
    const paddedUrl = new URL((await paddedRequest).url())
    expect(paddedUrl.searchParams.get('snapshot_id')).toBe(paddedPin)
    await expect(rowCError).toHaveAttribute('data-error-code', 'snapshot_mismatch')
    await expect(page.locator('.cm-content')).toContainText('version_B = 22')

    // Rename/delete literal path: old path exists at B, but at A it was
    // renamed/deleted; even though genA's clean commit matches the deletion
    // history row, the bounded file check returns typed 404 unavailable and
    // never guesses the new path or falls back to B.
    const oldOpened = new URL(`${proxy.url}/`)
    oldOpened.searchParams.set('path', OLD_NAME)
    oldOpened.searchParams.set('line', '1')
    oldOpened.searchParams.set('snapshot_id', genB)
    await page.goto(oldOpened.toString())
    await expect(page.locator('#filebar')).toContainText('名字+%.c')
    await expect(page.locator('.cm-content')).toContainText('old_name_B = 22')
    const oldOpenedUrl = page.url()
    const beforeOldWorkspace = workspaceRequests.length
    const beforeOldBounded = boundedFileRequests.length
    const beforeOldAllFile = allFileRequests.length
    await page.locator('.file-history-open').click()
    const oldRows = page.locator('.file-history-entry')
    await expect(oldRows).toHaveCount(3, { timeout: 60_000 })
    await expect(page.locator('.file-history-rename-note')).toContainText(
      'renames are not followed',
    )
    await expect(page.locator('.file-history-body')).toHaveAttribute(
      'data-renames-followed',
      'false',
    )
    const oldRowA = page.locator(`.file-history-entry[data-commit="${commitA}"]`)
    await expect(oldRowA).toHaveCount(1)
    await oldRowA.locator('.file-history-version-pin').fill(genA)
    const oldWorkspaceResponse = page.waitForResponse((response) => {
      const url = new URL(response.url())
      return (
        url.pathname === '/api/v1/workspace' &&
        url.searchParams.get('snapshot_id') === genA
      )
    })
    const oldFileResponse = page.waitForResponse((response) => {
      const url = new URL(response.url())
      return (
        url.pathname === '/api/v1/file' &&
        url.searchParams.get('start_line') === '0' &&
        url.searchParams.get('end_line') === '1' &&
        url.searchParams.get('snapshot_id') === genA
      )
    })
    await oldRowA.locator('.file-history-version-verify').click()
    expect((await oldWorkspaceResponse).status()).toBe(200)
    const oldFileResp = await oldFileResponse
    expect(oldFileResp.status()).toBe(404)
    expect(((await oldFileResp.json()) as { code: string }).code).toBe('not_found')
    const oldError = oldRowA.locator('.file-history-version-unavailable')
    await expect(oldError).toBeVisible()
    await expect(oldError).toHaveAttribute('data-error-code', 'file_not_found')
    await expect(oldError).toHaveAttribute('data-stage', 'file')
    await expect(oldError).toHaveAttribute('data-http-status', '404')
    await expect(oldError).toHaveAttribute('data-server-code', 'not_found')
    await expect(oldRowA.locator('.file-history-version-link')).toHaveCount(0)
    expect(workspaceRequests.length).toBe(beforeOldWorkspace + 1)
    expect(boundedFileRequests.length).toBe(beforeOldBounded + 1)
    expect(boundedFileRequests[boundedFileRequests.length - 1].searchParams.get('path')).toBe(
      OLD_NAME,
    )
    const newRequests = allFileRequests
      .slice(beforeOldAllFile)
      .filter((url) => url.searchParams.get('path') === NEW_NAME)
    expect(newRequests).toHaveLength(0)
    expect(page.url()).toBe(oldOpenedUrl)
    await expect(page.locator('.cm-content')).toContainText('old_name_B = 22')
    await expect(page.locator('.cm-content')).not.toContainText('new_name_A')
  })

  test('default single-generation serve proves current row links, reads real A content and keeps other pins explicitly unavailable', async ({
    page,
  }) => {
    defaultLegacyB = await startServer(binary, index, repo, genB, staticDir)
    if (!defaultA) defaultA = await startServer(binary, index, repo, genA, staticDir)
    await page.addInitScript(() => {
      ;(window as unknown as { __copiedVersionLinks: string[] }).__copiedVersionLinks = []
      Object.defineProperty(navigator, 'clipboard', {
        configurable: true,
        value: {
          writeText: async (text: string) => {
            ;(
              window as unknown as { __copiedVersionLinks: string[] }
            ).__copiedVersionLinks.push(text)
          },
        },
      })
    })
    const workspaceRequests: URL[] = []
    const boundedFileRequests: URL[] = []
    const fileRequests: URL[] = []
    const statsRequests: URL[] = []
    page.on('request', (request) => {
      const url = new URL(request.url())
      const p = url.pathname.replace(/^\/openxref/, '')
      if (p === '/api/v1/stats') statsRequests.push(url)
      if (p === '/api/v1/workspace') workspaceRequests.push(url)
      if (p === '/api/v1/file') {
        fileRequests.push(url)
        if (
          url.searchParams.get('start_line') === '0' &&
          url.searchParams.get('end_line') === '1'
        ) {
          boundedFileRequests.push(url)
        }
      }
    })

    // Single-generation B (legacy one-shot history panel, no pages flag):
    // current row verifies with the loaded pin and opens B content.
    const openedB = new URL(`${defaultLegacyB.url}/`)
    openedB.searchParams.set('path', TARGET)
    openedB.searchParams.set('line', '3')
    openedB.searchParams.set('snapshot_id', genB)
    await page.goto(openedB.toString())
    await expect(page.locator('#filebar')).toContainText('字面.c')
    await expect(page.locator('.cm-content')).toContainText('version_B = 22')
    expect(workspaceRequests).toHaveLength(0)
    expect(boundedFileRequests).toHaveLength(0)
    await page.locator('.file-history-open').click()
    const rows = page.locator('.file-history-entry')
    await expect(rows).toHaveCount(20, { timeout: 60_000 })
    expect(workspaceRequests).toHaveLength(0)
    expect(boundedFileRequests).toHaveLength(0)
    const rowB = page.locator(`.file-history-entry[data-commit="${commitB}"]`)
    const wsBResponse = page.waitForResponse((response) => {
      const url = new URL(response.url())
      return (
        url.origin === defaultLegacyB!.url &&
        url.pathname === '/api/v1/workspace' &&
        url.searchParams.get('snapshot_id') === genB
      )
    })
    const fileBResponse = page.waitForResponse((response) => {
      const url = new URL(response.url())
      return (
        url.origin === defaultLegacyB!.url &&
        url.pathname === '/api/v1/file' &&
        url.searchParams.get('start_line') === '0' &&
        url.searchParams.get('end_line') === '1' &&
        url.searchParams.get('snapshot_id') === genB
      )
    })
    await rowB.locator('.file-history-version-verify').click()
    expect((await wsBResponse).status()).toBe(200)
    const fileBResp = await fileBResponse
    expect(fileBResp.status()).toBe(200)
    const fileBJson = (await fileBResp.json()) as { lines: string[]; path: string }
    expect(fileBJson.path).toBe(TARGET)
    expect(fileBJson.lines).toEqual([expectedBFirstLine])
    const linkB = rowB.locator('.file-history-version-link')
    await expect(linkB).toBeVisible()
    const hrefB = await linkB.getAttribute('href')
    const linkBUrl = new URL(hrefB!)
    expect(linkBUrl.origin).toBe(defaultLegacyB.url)
    expect(linkBUrl.searchParams.get('path')).toBe(TARGET)
    expect(linkBUrl.searchParams.get('snapshot_id')).toBe(genB)
    expect(linkBUrl.searchParams.has('line')).toBe(false)
    expect(workspaceRequests).toHaveLength(1)
    expect(boundedFileRequests).toHaveLength(1)

    // Same loaded panel on B: an older first-page history row with the
    // retained genA pin is explicitly unavailable on this single-generation
    // server (409 snapshot_mismatch), with zero bounded file verification.
    const olderCommit = intermediateCommits[intermediateCommits.length - 1]
    const olderRow = page.locator(`.file-history-entry[data-commit="${olderCommit}"]`)
    await expect(olderRow).toHaveCount(1)
    const beforeUnavailableWorkspace = workspaceRequests.length
    const beforeUnavailableBounded = boundedFileRequests.length
    const olderInput = olderRow.locator('.file-history-version-pin')
    await olderInput.fill(genA)
    await olderRow.locator('.file-history-version-verify').click()
    const unavailable = olderRow.locator('.file-history-version-unavailable')
    await expect(unavailable).toBeVisible()
    await expect(unavailable).toHaveAttribute('data-error-code', 'snapshot_mismatch')
    await expect(unavailable).toHaveAttribute('data-stage', 'workspace')
    await expect(unavailable).toHaveAttribute('data-http-status', '409')
    await expect(unavailable).toHaveAttribute('data-server-code', 'snapshot_mismatch')
    await expect(olderRow.locator('.file-history-version-link')).toHaveCount(0)
    expect(workspaceRequests.length).toBe(beforeUnavailableWorkspace + 1)
    expect(boundedFileRequests.length).toBe(beforeUnavailableBounded)
    await expect(page.locator('.cm-content')).toContainText('version_B = 22')
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genB)

    // Explicit link click navigates to the #64 pinned B URL and renders the
    // real B snapshot content.
    await Promise.all([
      page.waitForURL(
        (url) =>
          url.searchParams.get('path') === TARGET &&
          url.searchParams.get('snapshot_id') === genB &&
          url.searchParams.get('line') === '1',
      ),
      linkB.click(),
    ])
    await expect(page.locator('#filebar')).toContainText('字面.c')
    await expect(page.locator('.cm-content')).toContainText('version_B = 22')
    await expect(page.locator('.cm-content')).not.toContainText('version_A = 1')
    await expect(page.locator('.cm-content')).not.toContainText('DIRTY_LIVE')
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genB)

    // Wrong-pin generated/link URL on this single-generation server follows
    // #64 fixed URL policy: explicit unavailable with zero file requests and
    // no fallback to the current B snapshot.
    const beforeWrongPinFiles = fileRequests.length
    const beforeWrongPinStats = statsRequests.length
    const wrongPin = new URL(`${defaultLegacyB.url}/`)
    wrongPin.searchParams.set('path', TARGET)
    wrongPin.searchParams.set('line', '2')
    wrongPin.searchParams.set('snapshot_id', genA)
    await page.goto(wrongPin.toString())
    const pinnedUnavailable = page.locator('.snapshot-unavailable')
    await expect(pinnedUnavailable).toBeVisible()
    await expect(pinnedUnavailable).toContainText(`Pinned snapshot ${genA} is unavailable`)
    await expect(pinnedUnavailable).toContainText(genB)
    await expect(pinnedUnavailable).toContainText('No fallback to the current snapshot')
    await expect(page.locator('#editor')).toBeHidden()
    const wrongPinStats = statsRequests.slice(beforeWrongPinStats)
    expect(wrongPinStats).toHaveLength(1)
    expect(wrongPinStats[0].searchParams.get('snapshot_id')).toBe(genA)
    expect(fileRequests.length - beforeWrongPinFiles).toBe(0)
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)
    expect(new URL(page.url()).searchParams.get('path')).toBe(TARGET)

    // Default single-generation A: current A history row verifies clean A,
    // and its generated link opens the raw A Git blob content (not B/dirty).
    const openedA = new URL(`${defaultA.url}/`)
    openedA.searchParams.set('path', TARGET)
    openedA.searchParams.set('line', '3')
    openedA.searchParams.set('snapshot_id', genA)
    await page.goto(openedA.toString())
    await expect(page.locator('#filebar')).toContainText('字面.c')
    await expect(page.locator('.cm-content')).toContainText('version_A = 1')
    await page.locator('.file-history-open').click()
    const aRows = page.locator('.file-history-entry')
    await expect(aRows).toHaveCount(2, { timeout: 60_000 })
    const currentARow = page.locator(`.file-history-entry[data-commit="${commitA}"]`)
    const beforeCurrentAWorkspace = workspaceRequests.length
    const beforeCurrentABounded = boundedFileRequests.length
    const wsAResponse = page.waitForResponse((response) => {
      const url = new URL(response.url())
      return (
        url.origin === defaultA!.url &&
        url.pathname === '/api/v1/workspace' &&
        url.searchParams.get('snapshot_id') === genA
      )
    })
    const fileAResponse = page.waitForResponse((response) => {
      const url = new URL(response.url())
      return (
        url.origin === defaultA!.url &&
        url.pathname === '/api/v1/file' &&
        url.searchParams.get('start_line') === '0' &&
        url.searchParams.get('end_line') === '1' &&
        url.searchParams.get('snapshot_id') === genA
      )
    })
    await currentARow.locator('.file-history-version-verify').click()
    expect((await wsAResponse).status()).toBe(200)
    const currentAFile = await fileAResponse
    expect(currentAFile.status()).toBe(200)
    expect(((await currentAFile.json()) as { lines: string[] }).lines).toEqual([
      expectedAFirstLine,
    ])
    const currentALink = currentARow.locator('.file-history-version-link')
    await expect(currentALink).toBeVisible()
    const currentAHref = new URL((await currentALink.getAttribute('href'))!)
    expect(currentAHref.origin).toBe(defaultA.url)
    expect(currentAHref.searchParams.get('path')).toBe(TARGET)
    expect(currentAHref.searchParams.get('snapshot_id')).toBe(genA)
    expect(currentAHref.searchParams.has('line')).toBe(false)
    expect(workspaceRequests.length).toBe(beforeCurrentAWorkspace + 1)
    expect(boundedFileRequests.length).toBe(beforeCurrentABounded + 1)
    // Keyboard-activating the native link opens A's real content.
    await currentALink.focus()
    await Promise.all([
      page.waitForURL(
        (url) =>
          url.searchParams.get('path') === TARGET &&
          url.searchParams.get('snapshot_id') === genA &&
          url.searchParams.get('line') === '1',
      ),
      page.keyboard.press('Enter'),
    ])
    await expect(page.locator('#filebar')).toContainText('字面.c')
    await expect(page.locator('.cm-content')).toContainText('version_A = 1')
    await expect(page.locator('.cm-content')).toContainText(expectedALine.trim())
    await expect(page.locator('.cm-content')).not.toContainText('version_B = 22')
    await expect(page.locator('.cm-content')).not.toContainText('DIRTY_LIVE')
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)
    expect(new URL(page.url()).searchParams.get('path')).toBe(TARGET)
    expect(new URL(page.url()).searchParams.get('line')).toBe('1')
  })
})
