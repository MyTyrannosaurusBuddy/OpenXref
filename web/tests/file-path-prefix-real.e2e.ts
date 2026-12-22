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

function initRepo(repo: string) {
  fs.mkdirSync(repo, { recursive: true })
  git(repo, ['init', '-q'])
  git(repo, ['config', 'user.name', 'Path Prefix UI Tester'])
  git(repo, ['config', 'user.email', 'path-prefix-ui@example.test'])
  git(repo, ['config', 'core.autocrlf', 'false'])
  git(repo, ['config', 'commit.gpgsign', 'false'])
}

function commitAll(repo: string, message: string) {
  git(repo, ['add', '-A'])
  git(repo, ['commit', '-q', '-m', message])
}

function write(repo: string, rel: string, content: string) {
  const file = path.join(repo, rel)
  fs.mkdirSync(path.dirname(file), { recursive: true })
  fs.writeFileSync(file, content, 'utf8')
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
      // Server not listening yet.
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

interface FileHit {
  path: string
  lang: string | null
  size: number
  mtime: number
}
interface PathPrefixResponse {
  snapshot_id: string
  prefix: string
  files: FileHit[]
  next_cursor: string | null
  truncated: boolean
  complete: boolean
  work?: Record<string, unknown>
}

async function prefixHttp(
  serverUrl: string,
  snapshot: string,
  prefix: string,
): Promise<{ status: number; body: PathPrefixResponse }> {
  const response = await fetch(
    `${serverUrl}/api/v1/files/prefix?snapshot_id=${encodeURIComponent(snapshot)}&prefix=${encodeURIComponent(prefix)}`,
  )
  return {
    status: response.status,
    body: (await response.json()) as PathPrefixResponse,
  }
}

function recordPrefixRequests(page: Page) {
  const prefix: URL[] = []
  const legacyFiles: URL[] = []
  const files: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/files/prefix') prefix.push(url)
    if (pathname === '/api/v1/files') legacyFiles.push(url)
    if (pathname === '/api/v1/file') files.push(url)
  })
  return { prefix, legacyFiles, files }
}

async function expectPathPrefixRowsMatchBaseline(
  page: Page,
  baseline: PathPrefixResponse,
) {
  await expect(page.locator('.path-prefix-hit')).toHaveCount(
    baseline.files.length,
  )
  await expect(page.locator('.path-prefix-hit .tx')).toHaveText(
    baseline.files.map((file) => file.path),
  )
  if (baseline.files.length === 0) {
    await expect(page.locator('.path-prefix-empty')).toBeVisible()
  } else {
    await expect(page.locator('.path-prefix-error')).toHaveCount(0)
  }
  if (baseline.next_cursor !== null) {
    await expect(page.locator('.path-prefix-first-page')).toBeVisible()
    await expect(page.locator('.path-prefix-first-page')).toContainText(
      'First page only',
    )
    const text = await page.locator('#results').innerText()
    expect(text).not.toContain(baseline.next_cursor)
  } else {
    await expect(page.locator('.path-prefix-first-page')).toHaveCount(0)
  }
  await expect(page.locator('.search-more')).toHaveCount(0)
}

async function submitPathPrefix(page: Page, prefix: string) {
  const input = page.locator('#search')
  await input.fill(prefix)
  await input.press('Enter')
}

test.describe.serial('real-server full path prefix search', () => {
  let tempRoot = ''
  let repo = ''
  let index = ''
  let genA = ''
  let genB = ''
  let staticDir = ''
  let binary = ''
  let serverA: Server | undefined
  let serverB: Server | undefined

  test.beforeAll(async () => {
    binary = binaryPath()
    staticDir = path.join(repoRoot(), 'web', 'dist')
    if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
      throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
    }
    tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-path-prefix-real-'))
    repo = path.join(tempRoot, 'repo')
    index = path.join(tempRoot, 'index')
    initRepo(repo)
    for (const [path, content] of [
      ['src/alpha.c', 'int alpha;\n'],
      ['src/alphabet.c', 'int alphabet;\n'],
      ['vendor/src/alpha.c', 'int vendor_alpha;\n'],
      ['old/rename_me.c', 'int rename_old;\n'],
      ['zh/中文 空格+%_file.c', 'int zh;\n'],
      ['other/needle.c', 'int needle(void) { return 7; }\n'],
    ]) {
      write(repo, path, content)
    }
    for (let i = 0; i < 20; i += 1) {
      write(repo, `many/k20/${String(i).padStart(2, '0')}.c`, `int k20_${i};\n`)
    }
    for (let i = 0; i < 21; i += 1) {
      write(repo, `many/k21/${String(i).padStart(2, '0')}.c`, `int k21_${i};\n`)
    }
    commitAll(repo, 'generation A')
    runChecked(binary, ['index', repo, '-o', index])
    genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

    fs.mkdirSync(path.join(repo, 'new'), { recursive: true })
    fs.renameSync(
      path.join(repo, 'old/rename_me.c'),
      path.join(repo, 'new/renamed.c'),
    )
    write(repo, 'src/alpha_b.c', 'int alpha_b;\n')
    commitAll(repo, 'generation B rename/add')
    runChecked(binary, ['index', repo, '-o', index])
    genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
    expect(genB).not.toBe(genA)

    // Dirty worktree after both fixed snapshots must stay invisible.
    write(repo, 'dirty/src/alpha.c', 'int dirty;\n')
    serverA = await startServer(binary, index, repo, genA, staticDir)
    serverB = await startServer(binary, index, repo, genB, staticDir)
  })

  test.afterAll(async () => {
    await stopServer(serverA?.child)
    await stopServer(serverB?.child)
    if (tempRoot) fs.rmSync(tempRoot, { recursive: true, force: true })
  })

  test('path prefix first page matches #74 baseline for literal/boundary prefixes and keeps File path substring difference', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    const req = recordPrefixRequests(page)
    await page.goto(`${serverA!.url}/`)
    await expect(page.locator('#stats')).toContainText('files')
    await expect(page.locator('#search-mode-path-prefix')).toBeEnabled()
    await page.selectOption('#search-mode', 'path-prefix')
    const input = page.locator('#search')
    await input.focus()

    const verifyPrefix = async (prefix: string) => {
      const baseline = await prefixHttp(serverA!.url, genA, prefix)
      expect(baseline.status).toBe(200)
      const before = req.prefix.length
      await submitPathPrefix(page, prefix)
      await expect.poll(() => req.prefix.length).toBe(before + 1)
      await expectPathPrefixRowsMatchBaseline(page, baseline.body)
      const sent = req.prefix.at(-1)!
      expect([...sent.searchParams.keys()].sort()).toEqual([
        'prefix',
        'snapshot_id',
      ])
      expect(sent.searchParams.get('snapshot_id')).toBe(genA)
      expect(sent.searchParams.get('prefix')).toBe(prefix)
      expect(sent.searchParams.has('limit')).toBe(false)
      expect(sent.searchParams.has('cursor')).toBe(false)
      expect(sent.searchParams.has('after')).toBe(false)
      expect(sent.toString()).toContain(`prefix=${encodeURIComponent(prefix)}`)
      expect((sent.toString().match(/prefix=/g) ?? []).length).toBe(1)
      const url = new URL(page.url())
      expect(url.searchParams.get('q')).toBe(prefix)
      expect(url.searchParams.get('mode')).toBe('path-prefix')
      expect(url.searchParams.get('snapshot_id')).toBe(genA)
      expect(url.searchParams.has('cursor')).toBe(false)
      expect(url.searchParams.has('limit')).toBe(false)
      return baseline.body
    }

    const src = await verifyPrefix('src/al')
    expect(src.files.map((file) => file.path)).toEqual([
      'src/alpha.c',
      'src/alphabet.c',
    ])
    expect(await page.locator('#results').innerText()).not.toContain(
      'vendor/src/alpha.c',
    )
    await expect(page.locator('.meta')).toContainText('Path prefix · 2 files')

    const literal = 'zh/中文 空格+%_'
    const literalBaseline = await verifyPrefix(literal)
    expect(literalBaseline.files.map((file) => file.path)).toEqual([
      'zh/中文 空格+%_file.c',
    ])

    const k20 = await verifyPrefix('many/k20/')
    expect(k20.files).toHaveLength(20)
    expect(k20.next_cursor).toBeNull()
    await expect(page.locator('.path-prefix-hit')).toHaveCount(20)
    await expect(page.locator('.path-prefix-first-page')).toHaveCount(0)

    const k21 = await verifyPrefix('many/k21/')
    expect(k21.files).toHaveLength(20)
    expect(k21.next_cursor).not.toBeNull()
    await expect(page.locator('.path-prefix-hit')).toHaveCount(20)
    await expect(page.locator('.path-prefix-first-page')).toBeVisible()
    const k21Text = await page.locator('#results').innerText()
    expect(k21Text).not.toContain(k21.next_cursor!)
    expect(k21Text).not.toContain('metadata_rows_read')
    await page.waitForTimeout(250)
    expect(req.prefix).toHaveLength(4)
    expect(await page.locator('#results button').count()).toBe(20)
    await expect(page.locator('.search-more')).toHaveCount(0)

    const empty = await verifyPrefix('no/such/path')
    expect(empty.files).toEqual([])
    expect(empty.next_cursor).toBeNull()
    await expect(page.locator('.path-prefix-empty')).toBeVisible()
    await expect(page.locator('.path-prefix-hit')).toHaveCount(0)

    // Existing File path substring mode still finds vendor path for the same
    // query, demonstrating the intentional raw-prefix vs substring difference.
    await page.selectOption('#search-mode', 'file')
    await submitPathPrefix(page, 'src/al')
    await expect(page.locator('.file-hit').first()).toBeVisible()
    const legacyTexts = await page.locator('.file-hit .tx').allTextContents()
    expect(legacyTexts).toContain('vendor/src/alpha.c')
    expect(legacyTexts).toContain('src/alpha.c')
    expect(legacyTexts).toContain('src/alphabet.c')
    await expect(page.locator('.path-prefix-hit')).toHaveCount(0)
    expect(req.legacyFiles.length).toBeGreaterThan(0)
    expect(req.legacyFiles.at(-1)!.searchParams.get('path')).toBe('src/al')
    const legacyUrl = new URL(page.url())
    expect(legacyUrl.searchParams.get('mode')).toBe('file')
    expect(legacyUrl.searchParams.get('q')).toBe('src/al')
    expect(legacyUrl.searchParams.has('snapshot_id')).toBe(false)
  })

  test('two fixed generations keep path-prefix pins isolated and unavailable old pins stay zero-request', async ({
    page,
  }) => {
    expect(serverB).toBeDefined()
    const req = recordPrefixRequests(page)

    const checkServerPrefix = async (
      server: Server,
      snapshot: string,
      prefix: string,
      expectedPaths: string[],
    ) => {
      const baseline = await prefixHttp(server.url, snapshot, prefix)
      expect(baseline.status).toBe(200)
      expect(baseline.body.files.map((file) => file.path)).toEqual(expectedPaths)
      await page.goto(`${server.url}/`)
      await expect(page.locator('#stats')).toContainText('files')
      await page.selectOption('#search-mode', 'path-prefix')
      const before = req.prefix.length
      await submitPathPrefix(page, prefix)
      await expect.poll(() => req.prefix.length).toBe(before + 1)
      await expectPathPrefixRowsMatchBaseline(page, baseline.body)
      const sent = req.prefix.at(-1)!
      expect(sent.searchParams.get('snapshot_id')).toBe(snapshot)
      expect(sent.searchParams.get('prefix')).toBe(prefix)
      const url = new URL(page.url())
      expect(url.searchParams.get('mode')).toBe('path-prefix')
      expect(url.searchParams.get('q')).toBe(prefix)
      expect(url.searchParams.get('snapshot_id')).toBe(snapshot)
    }

    await checkServerPrefix(serverA!, genA, 'old/rename', ['old/rename_me.c'])
    await checkServerPrefix(serverB!, genB, 'new/rename', ['new/renamed.c'])
    await checkServerPrefix(serverB!, genB, 'src/al', [
      'src/alpha.c',
      'src/alpha_b.c',
      'src/alphabet.c',
    ])
    await checkServerPrefix(serverA!, genA, 'src/al', [
      'src/alpha.c',
      'src/alphabet.c',
    ])

    // Pinned direct link on server B serving genB with genA pin must show
    // unavailable and send zero current-generation data requests.
    const beforeUnavailable = {
      prefix: req.prefix.length,
      legacyFiles: req.legacyFiles.length,
      files: req.files.length,
    }
    await page.goto(
      `${serverB!.url}/?q=src/al&mode=path-prefix&snapshot_id=${genA}`,
    )
    await expect(page.locator('.snapshot-unavailable')).toBeVisible()
    await expect(page.locator('.snapshot-unavailable')).toContainText(
      `Pinned snapshot ${genA} is unavailable`,
    )
    await expect(page.locator('.snapshot-unavailable')).toContainText(genB)
    await expect(page.locator('.snapshot-unavailable')).toContainText(
      'No fallback to the current snapshot',
    )
    await expect(page.locator('.path-prefix-hit')).toHaveCount(0)
    await page.waitForTimeout(300)
    expect(req.prefix).toHaveLength(beforeUnavailable.prefix)
    expect(req.legacyFiles).toHaveLength(beforeUnavailable.legacyFiles)
    expect(req.files).toHaveLength(beforeUnavailable.files)
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)

    // Matching pinned direct link opens a result with the response pin (genB).
    await page.goto(
      `${serverB!.url}/?q=src/al&mode=path-prefix&snapshot_id=${genB}`,
    )
    await expect(page.locator('.path-prefix-hit .tx')).toHaveText([
      'src/alpha.c',
      'src/alpha_b.c',
      'src/alphabet.c',
    ])
    await page.locator('.path-prefix-hit').first().click()
    await expect(page.locator('#filebar')).toContainText('src/alpha.c')
    expect(req.files.at(-1)!.searchParams.get('path')).toBe('src/alpha.c')
    expect(req.files.at(-1)!.searchParams.get('snapshot_id')).toBe(genB)
    expect(new URL(page.url()).searchParams.get('path')).toBe('src/alpha.c')
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genB)
  })
})
