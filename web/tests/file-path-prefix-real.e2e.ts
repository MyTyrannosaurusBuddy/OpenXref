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
  cursor?: string,
): Promise<{ status: number; body: PathPrefixResponse }> {
  const query =
    `snapshot_id=${encodeURIComponent(snapshot)}&prefix=${encodeURIComponent(prefix)}` +
    (cursor !== undefined ? `&cursor=${encodeURIComponent(cursor)}` : '')
  const response = await fetch(`${serverUrl}/api/v1/files/prefix?${query}`)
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
    await expect(page.locator('.path-prefix-more')).toBeVisible()
    await expect(page.locator('.path-prefix-more')).toContainText('Load more')
    await expect(page.locator('.path-prefix-end')).toHaveCount(0)
    const text = await page.locator('#results').innerText()
    expect(text).not.toContain(baseline.next_cursor)
  } else {
    await expect(page.locator('.path-prefix-more')).toHaveCount(0)
    await expect(page.locator('.path-prefix-end')).toBeVisible()
  }
  await expect(page.locator('.path-prefix-first-page')).toHaveCount(0)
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
    // 45 matching paths = 3 default-size pages (20 + 20 + 5), with duplicate
    // basenames across directories plus literal Chinese/space/%_ segments.
    for (const dir of ['a', 'b']) {
      for (let i = 0; i < 15; i += 1) {
        write(
          repo,
          `paged/${dir}/file${String(i).padStart(2, '0')}.c`,
          `int paged_${dir}_${i};\n`,
        )
      }
    }
    for (let i = 0; i < 10; i += 1) {
      write(
        repo,
        `paged/zh/中文 空格+%_${String(i).padStart(2, '0')}.c`,
        `int paged_zh_${i};\n`,
      )
    }
    for (let i = 0; i < 5; i += 1) {
      write(
        repo,
        `paged/zh/100%_raw_${String(i).padStart(2, '0')}.c`,
        `int paged_raw_${i};\n`,
      )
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
    await expect(page.locator('.path-prefix-more')).toBeVisible()
    await expect(page.locator('.path-prefix-end')).toHaveCount(0)
    const k21Text = await page.locator('#results').innerText()
    expect(k21Text).not.toContain(k21.next_cursor!)
    expect(k21Text).not.toContain('metadata_rows_read')
    await page.waitForTimeout(250)
    expect(req.prefix).toHaveLength(4)
    expect(await page.locator('.path-prefix-hit').count()).toBe(20)
    await expect(page.locator('.path-prefix-more')).toBeVisible()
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
    await expect(page.locator('.path-prefix-more')).toHaveCount(0)
    await expect(page.locator('.path-prefix-end')).toHaveCount(0)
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

  test('path prefix manual Load more matches #74 baseline across three pages with captured prefix, repeated clicks and terminal focus', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    const req = recordPrefixRequests(page)
    const baseline1 = await prefixHttp(serverA!.url, genA, 'paged/')
    expect(baseline1.status).toBe(200)
    expect(baseline1.body.files).toHaveLength(20)
    expect(baseline1.body.next_cursor).not.toBeNull()
    const baseline2 = await prefixHttp(
      serverA!.url,
      genA,
      'paged/',
      baseline1.body.next_cursor!,
    )
    expect(baseline2.status).toBe(200)
    expect(baseline2.body.files).toHaveLength(20)
    expect(baseline2.body.next_cursor).not.toBeNull()
    const baseline3 = await prefixHttp(
      serverA!.url,
      genA,
      'paged/',
      baseline2.body.next_cursor!,
    )
    expect(baseline3.status).toBe(200)
    expect(baseline3.body.files).toHaveLength(5)
    expect(baseline3.body.next_cursor).toBeNull()
    const allBaseline = [
      ...baseline1.body.files,
      ...baseline2.body.files,
      ...baseline3.body.files,
    ].map((file) => file.path)
    expect(allBaseline).toHaveLength(45)
    expect(new Set(allBaseline).size).toBe(45)
    // Duplicate basenames across directories and literal Unicode/space/%_
    // names are part of the real sorted #74 result stream.
    expect(
      allBaseline.filter((path) => path.endsWith('/file00.c')).sort(),
    ).toEqual(['paged/a/file00.c', 'paged/b/file00.c'])
    expect(allBaseline.some((path) => path.includes('中文 空格+%_'))).toBe(true)
    expect(allBaseline.some((path) => path.includes('100%_raw_'))).toBe(true)

    await page.goto(`${serverA!.url}/`)
    await expect(page.locator('#stats')).toContainText('files')
    await page.selectOption('#search-mode', 'path-prefix')
    const input = page.locator('#search')
    await input.focus()
    await submitPathPrefix(page, 'paged/')
    await expect.poll(() => req.prefix.length).toBe(1)
    await expectPathPrefixRowsMatchBaseline(page, baseline1.body)
    await expect(page.locator('.meta')).toContainText('Path prefix · 20 files')
    await expect(page.locator('.meta')).toContainText('more available')
    await page.waitForTimeout(250)
    expect(req.prefix).toHaveLength(1)
    expect([...req.prefix[0].searchParams.keys()].sort()).toEqual([
      'prefix',
      'snapshot_id',
    ])
    expect(req.prefix[0].searchParams.get('prefix')).toBe('paged/')
    expect(req.prefix[0].searchParams.get('snapshot_id')).toBe(genA)
    expect(await page.evaluate(() => JSON.stringify(history.state))).not.toContain(
      baseline1.body.next_cursor!,
    )

    // Draft input changes do not replace the prefix captured by the first page.
    await input.fill('src/')
    const more = page.locator('.path-prefix-more')
    await more.focus()
    await page.keyboard.press('Enter')
    await expect.poll(() => req.prefix.length).toBe(2)
    await expect(page.locator('.path-prefix-hit .tx')).toHaveText(
      allBaseline.slice(0, 40),
    )
    expect([...req.prefix[1].searchParams.keys()].sort()).toEqual([
      'cursor',
      'prefix',
      'snapshot_id',
    ])
    expect(req.prefix[1].searchParams.get('cursor')).toBe(
      baseline1.body.next_cursor,
    )
    expect(req.prefix[1].searchParams.get('prefix')).toBe('paged/')
    expect(req.prefix[1].searchParams.get('snapshot_id')).toBe(genA)
    expect(req.prefix[1].searchParams.has('limit')).toBe(false)
    await expect(page.locator('.meta')).toContainText('Path prefix · 40 files')
    await expect(page.locator('.meta')).toContainText('more available')
    expect(
      await page.evaluate(() =>
        (document.activeElement as HTMLElement | null)?.classList.contains(
          'path-prefix-more',
        ),
      ),
    ).toBe(true)
    expect(await input.inputValue()).toBe('src/')
    let searchUrl = new URL(page.url())
    expect(searchUrl.searchParams.get('q')).toBe('paged/')
    expect(searchUrl.searchParams.has('cursor')).toBe(false)
    expect(searchUrl.searchParams.has('limit')).toBe(false)

    // Hold the third continuation request at the browser boundary, then send
    // repeated activation for the same in-flight page.
    let held = false
    let release!: () => void
    const gate = new Promise<void>((resolve) => {
      release = resolve
    })
    let markHeld!: () => void
    const heldStarted = new Promise<void>((resolve) => {
      markHeld = resolve
    })
    await page.route('**/api/v1/files/prefix**', async (route) => {
      const requestUrl = new URL(route.request().url())
      if (!requestUrl.searchParams.has('cursor')) {
        await route.continue()
        return
      }
      if (!held) {
        held = true
        markHeld()
        await gate
      }
      await route.continue()
    })
    await page.keyboard.press('Enter')
    await heldStarted
    await expect(more).toHaveAttribute('aria-disabled', 'true')
    await expect(more).toHaveText('Loading…')
    expect(
      await page.evaluate(() =>
        (document.activeElement as HTMLElement | null)?.classList.contains(
          'path-prefix-more',
        ),
      ),
    ).toBe(true)
    await page.keyboard.press('Enter')
    await page.evaluate(() =>
      (
        document.querySelector('.path-prefix-more') as HTMLButtonElement | null
      )?.click(),
    )
    await page.waitForTimeout(150)
    expect(req.prefix).toHaveLength(3)
    release()
    await expect.poll(() => req.prefix.length).toBe(3)
    await expect(page.locator('.path-prefix-hit .tx')).toHaveText(allBaseline)
    await page.unroute('**/api/v1/files/prefix**')
    expect([...req.prefix[2].searchParams.keys()].sort()).toEqual([
      'cursor',
      'prefix',
      'snapshot_id',
    ])
    expect(req.prefix[2].searchParams.get('cursor')).toBe(
      baseline2.body.next_cursor,
    )
    expect(req.prefix[2].searchParams.get('prefix')).toBe('paged/')
    expect(req.prefix[2].searchParams.get('snapshot_id')).toBe(genA)
    expect(req.prefix[2].searchParams.has('limit')).toBe(false)
    await expect(more).toHaveCount(0)
    await expect(page.locator('.path-prefix-end')).toBeVisible()
    await expect(page.locator('.path-prefix-end')).toHaveText(
      'No more matches.',
    )
    await expect(page.locator('.meta')).toContainText('Path prefix · 45 files')
    await expect(page.locator('.meta')).toContainText('no more matches')
    expect(
      await page.evaluate(() => {
        const active = document.activeElement as HTMLElement | null
        return {
          isBody: active === document.body,
          className: active?.className ?? '',
        }
      }),
    ).toEqual({ isBody: false, className: 'path-prefix-end' })
    const finalText = await page.locator('#results').innerText()
    expect(finalText).not.toContain(baseline1.body.next_cursor!)
    expect(finalText).not.toContain(baseline2.body.next_cursor!)
    expect(await page.evaluate(() => JSON.stringify(history.state))).not.toContain(
      baseline1.body.next_cursor!,
    )
    searchUrl = new URL(page.url())
    expect(searchUrl.searchParams.get('q')).toBe('paged/')
    expect(searchUrl.searchParams.has('cursor')).toBe(false)
    for (const sent of req.prefix.slice(0, 3)) {
      expect(sent.searchParams.has('limit')).toBe(false)
      expect(sent.searchParams.has('after')).toBe(false)
    }
  })

  test('delayed path-prefix Load more responses are dropped after query, mode, file and history changes on real HTTP', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    const pagedPage1 = await prefixHttp(serverA!.url, genA, 'paged/')
    const pagedPaths1 = pagedPage1.body.files.map((file) => file.path)
    expect(pagedPaths1).toHaveLength(20)
    const k21Page1 = await prefixHttp(serverA!.url, genA, 'many/k21/')
    const k21Paths1 = k21Page1.body.files.map((file) => file.path)
    expect(k21Paths1).toHaveLength(20)

    let holdNext = false
    let holdGate: Promise<void> = Promise.resolve()
    let releaseHold: () => void = () => {}
    let heldWait: Promise<void> = Promise.resolve()
    let markHeld: (() => void) | null = null
    const armHold = () => {
      holdNext = true
      holdGate = new Promise<void>((resolve) => {
        releaseHold = resolve
      })
      heldWait = new Promise<void>((resolve) => {
        markHeld = resolve
      })
      return heldWait
    }
    await page.route('**/api/v1/files/prefix**', async (route) => {
      const requestUrl = new URL(route.request().url())
      if (!requestUrl.searchParams.has('cursor') || !holdNext) {
        await route.continue()
        return
      }
      holdNext = false
      const gate = holdGate
      const mark = markHeld
      markHeld = null
      mark?.()
      await gate
      await route.continue()
    })

    const rows = page.locator('.path-prefix-hit .tx')
    const more = page.locator('.path-prefix-more')
    await page.goto(`${serverA!.url}/`)
    await expect(page.locator('#stats')).toContainText('files')
    await page.selectOption('#search-mode', 'path-prefix')
    const input = page.locator('#search')
    await input.focus()

    // 1) New query drops the in-flight continuation.
    await submitPathPrefix(page, 'paged/')
    await expect(rows).toHaveText(pagedPaths1)
    let wait = armHold()
    await more.focus()
    await page.keyboard.press('Enter')
    await wait
    await submitPathPrefix(page, 'many/k21/')
    await expect(rows).toHaveText(k21Paths1)
    releaseHold()
    await page.waitForTimeout(300)
    await expect(rows).toHaveText(k21Paths1)
    await expect(more).toBeVisible()
    expect(new URL(page.url()).searchParams.get('q')).toBe('many/k21/')

    // 2) Mode change drops the in-flight continuation.
    wait = armHold()
    await more.focus()
    await page.keyboard.press('Enter')
    await wait
    await page.selectOption('#search-mode', 'file')
    await input.fill('src/al')
    await input.press('Enter')
    await expect
      .poll(async () => page.locator('.file-hit .tx').allTextContents())
      .toContain('vendor/src/alpha.c')
    releaseHold()
    await page.waitForTimeout(300)
    await expect(page.locator('.file-hit .tx').filter({
      hasText: 'vendor/src/alpha.c',
    })).toBeVisible()
    await expect(page.locator('.path-prefix-hit')).toHaveCount(0)
    let url = new URL(page.url())
    expect(url.searchParams.get('mode')).toBe('file')
    expect(url.searchParams.get('q')).toBe('src/al')

    // 3) Opening a file drops the in-flight continuation.
    await input.fill('')
    await page.selectOption('#search-mode', 'path-prefix')
    await submitPathPrefix(page, 'paged/')
    await expect(rows).toHaveText(pagedPaths1)
    wait = armHold()
    await more.focus()
    await page.keyboard.press('Enter')
    await wait
    await page.locator('.path-prefix-hit').first().click()
    await expect(page.locator('#filebar')).toContainText(pagedPaths1[0])
    releaseHold()
    await page.waitForTimeout(300)
    await expect(page.locator('#filebar')).toContainText(pagedPaths1[0])
    await expect(page.locator('#editor')).toBeVisible()
    await expect(page.locator('#results')).toBeHidden()
    await expect(page.locator('.path-prefix-hit')).toHaveCount(20)
    expect(new URL(page.url()).searchParams.get('path')).toBe(pagedPaths1[0])

    // 4) Back/Forward restore only the first page and drop the old response.
    await page.goto(
      `${serverA!.url}/?q=${encodeURIComponent('paged/')}&mode=path-prefix&snapshot_id=${genA}`,
    )
    await expect(rows).toHaveText(pagedPaths1)
    await submitPathPrefix(page, 'many/k21/')
    await expect(rows).toHaveText(k21Paths1)
    wait = armHold()
    await more.focus()
    await page.keyboard.press('Enter')
    await wait
    await page.goBack()
    await expect(rows).toHaveText(pagedPaths1)
    expect(new URL(page.url()).searchParams.get('q')).toBe('paged/')
    releaseHold()
    await page.waitForTimeout(300)
    await expect(rows).toHaveText(pagedPaths1)
    await expect(page.locator('.path-prefix-hit')).toHaveCount(20)
    await expect(more).toBeVisible()
    await page.goForward()
    await expect(rows).toHaveText(k21Paths1)
    await expect(more).toBeVisible()
    url = new URL(page.url())
    expect(url.searchParams.get('q')).toBe('many/k21/')
    expect(url.searchParams.has('cursor')).toBe(false)
  })

  test('old-generation Load more failure keeps loaded rows and focus without fallback or automatic restart', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    expect(serverB).toBeDefined()
    const req = recordPrefixRequests(page)
    const baseline1 = await prefixHttp(serverA!.url, genA, 'paged/')
    const baseline2 = await prefixHttp(
      serverA!.url,
      genA,
      'paged/',
      baseline1.body.next_cursor!,
    )
    const firstForty = [
      ...baseline1.body.files,
      ...baseline2.body.files,
    ].map((file) => file.path)
    expect(firstForty).toHaveLength(40)
    expect(baseline2.body.next_cursor).not.toBeNull()

    await page.goto(`${serverA!.url}/`)
    await expect(page.locator('#stats')).toContainText('files')
    await page.selectOption('#search-mode', 'path-prefix')
    await submitPathPrefix(page, 'paged/')
    await expect(page.locator('.path-prefix-hit .tx')).toHaveText(
      baseline1.body.files.map((file) => file.path),
    )
    const more = page.locator('.path-prefix-more')
    await more.focus()
    await page.keyboard.press('Enter')
    await expect(page.locator('.path-prefix-hit .tx')).toHaveText(firstForty)
    await expect(more).toHaveText('Load more')
    expect(req.prefix).toHaveLength(2)

    // Forward the next continuation to the real generation-B server so it
    // answers 409 snapshot_mismatch for the genA response pin/cursor.
    const forwarded: URL[] = []
    await page.route('**/api/v1/files/prefix**', async (route) => {
      const requestUrl = new URL(route.request().url())
      if (!requestUrl.searchParams.has('cursor')) {
        await route.continue()
        return
      }
      const target = `${serverB!.url}${requestUrl.pathname}${requestUrl.search}`
      forwarded.push(new URL(target))
      const response = await fetch(target)
      const body = await response.text()
      await route.fulfill({
        status: response.status,
        headers: {
          'content-type':
            response.headers.get('content-type') ?? 'application/json',
        },
        body,
      })
    })
    await page.keyboard.press('Enter')
    const error = page.locator('.path-prefix-more-error')
    await expect(error).toBeVisible()
    await expect(error).toHaveAttribute('data-http-status', '409')
    await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
    await expect(error).toContainText('Load more failed (409 snapshot_mismatch)')
    await expect(error).toContainText(
      `No fallback to the current snapshot was performed (requested pin ${genA})`,
    )
    await expect(error).toContainText('Keeping the results already shown')
    await expect(page.locator('.path-prefix-hit .tx')).toHaveText(firstForty)
    await expect(page.locator('.path-prefix-end')).toHaveCount(0)
    await expect(more).toBeVisible()
    await expect(more).toHaveText('Reload required')
    await expect(more).toHaveAttribute('aria-disabled', 'true')
    expect(
      await page.evaluate(() =>
        (document.activeElement as HTMLElement | null)?.classList.contains(
          'path-prefix-more',
        ),
      ),
    ).toBe(true)
    await expect(page.locator('#stats')).toContainText('snapshot changed')
    expect(req.prefix).toHaveLength(3)
    expect(req.prefix[2].searchParams.get('cursor')).toBe(
      baseline2.body.next_cursor,
    )
    expect(req.prefix[2].searchParams.get('prefix')).toBe('paged/')
    expect(req.prefix[2].searchParams.get('snapshot_id')).toBe(genA)
    expect(req.prefix[2].searchParams.has('limit')).toBe(false)
    expect(forwarded).toHaveLength(1)
    expect([...forwarded[0].searchParams.keys()].sort()).toEqual([
      'cursor',
      'prefix',
      'snapshot_id',
    ])
    expect(forwarded[0].searchParams.get('snapshot_id')).toBe(genA)
    expect(forwarded[0].searchParams.get('snapshot_id')).not.toBe(genB)
    expect(forwarded[0].searchParams.get('prefix')).toBe('paged/')
    expect(forwarded[0].searchParams.get('cursor')).toBe(
      baseline2.body.next_cursor,
    )
    await page.waitForTimeout(300)
    expect(req.prefix).toHaveLength(3)
    expect(forwarded).toHaveLength(1)
    // Subsequent keyboard activation after 409 makes zero old-pin requests.
    await page.keyboard.press('Enter')
    await page.waitForTimeout(150)
    expect(req.prefix).toHaveLength(3)
    expect(forwarded).toHaveLength(1)
    await expect(page.locator('.path-prefix-hit .tx')).toHaveText(firstForty)
    expect(req.legacyFiles).toEqual([])
    expect(req.files).toEqual([])
  })
})
