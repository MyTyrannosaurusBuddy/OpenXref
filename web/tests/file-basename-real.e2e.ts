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
  git(repo, ['config', 'user.name', 'Basename UI Tester'])
  git(repo, ['config', 'user.email', 'basename-ui@example.test'])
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
  portArg?: number,
): Promise<Server> {
  const port = portArg ?? (await freePort())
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
interface BasenameResponse {
  snapshot_id: string
  basename: string
  limit: number
  files: FileHit[]
  truncated: boolean
}

const LITERAL = '重复 文件%_名.c'
const MANY = 'dup_many.c'

async function basenameHttp(
  serverUrl: string,
  snapshot: string,
  basename: string,
): Promise<{ status: number; body: BasenameResponse }> {
  const response = await fetch(
    `${serverUrl}/api/v1/files/basename?snapshot_id=${encodeURIComponent(snapshot)}&basename=${encodeURIComponent(basename)}`,
  )
  return { status: response.status, body: (await response.json()) as BasenameResponse }
}

async function expectRowsMatchBaseline(page: Page, baseline: BasenameResponse) {
  await expect(page.locator('.basename-hit')).toHaveCount(baseline.files.length)
  const tx = page.locator('.basename-hit .tx')
  const ln = page.locator('.basename-hit .ln')
  await expect(tx).toHaveText(baseline.files.map((file) => file.path))
  await expect(ln).toHaveText(baseline.files.map((file) => file.lang ?? 'file'))
  await expect(page.locator('.meta')).toContainText(`Exact filename · ${baseline.files.length} files`)
  await expect(page.locator('.meta')).toContainText(baseline.snapshot_id)
  if (baseline.truncated) {
    await expect(page.locator('.basename-truncated')).toBeVisible()
    await expect(page.locator('.basename-truncated')).toContainText(
      `showing the first ${baseline.limit} exact matches`,
    )
    await expect(page.locator('.basename-truncated')).toContainText('no Load more')
  } else {
    await expect(page.locator('.basename-truncated')).toHaveCount(0)
  }
  await expect(page.locator('.search-more')).toHaveCount(0)
}

function basenameRequests(page: Page): URL[] {
  const urls: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/files/basename') {
      urls.push(url)
    }
  })
  return urls
}

test.describe.serial('real-server exact filename search', () => {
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
    tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-file-basename-real-'))
    repo = path.join(tempRoot, 'repo')
    index = path.join(tempRoot, 'index')
    initRepo(repo)

    // Generation A: duplicate literal unicode/space/%/_ basename, 25 same-name
    // files for default-K truncation, 105 path-substring files for File mode
    // offset pagination, plus case/unicode/dir fixtures.
    write(repo, `a/${LITERAL}`, 'int duplicate_a = 1;\n')
    write(repo, `b/${LITERAL}`, 'int duplicate_b = 2;\n')
    write(repo, `c/${LITERAL}`, 'int duplicate_c = 3;\n')
    for (let i = 0; i < 25; i += 1) {
      write(repo, `dir${String(i).padStart(2, '0')}/${MANY}`, `int dup_${i};\n`)
    }
    for (let i = 0; i < 105; i += 1) {
      write(
        repo,
        `many/dir/page_file_${String(i).padStart(3, '0')}.c`,
        `int page_file_${i};\n`,
      )
    }
    write(repo, 'case/Case.c', 'int upper_case;\n')
    write(repo, 'case2/case.c', 'int lower_case;\n')
    write(repo, 'unicode/nfc/café.c', 'int nfc;\n')
    write(repo, 'unicode/nfd/cafe\u0301.c', 'int nfd;\n')
    write(repo, 'src/needle.c', 'int needle(void) { return 7; }\n')
    write(repo, 'rename/rename_me.c', 'int rename_old;\n')
    commitAll(repo, 'generation A')
    runChecked(binary, ['index', repo, '-o', index])
    genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

    // Generation B: rename tracked file and add one duplicate basename. The
    // literal query has 4 rows in B vs 3 in A; rename_me/renamed differ.
    fs.mkdirSync(path.join(repo, 'renamed'), { recursive: true })
    fs.renameSync(
      path.join(repo, 'rename/rename_me.c'),
      path.join(repo, 'renamed/renamed.c'),
    )
    write(repo, `d/${LITERAL}`, 'int duplicate_d = 4;\n')
    commitAll(repo, 'generation B rename and add duplicate')
    runChecked(binary, ['index', repo, '-o', index])
    genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
    expect(genB).not.toBe(genA)

    // Dirty worktree after both fixed snapshots: never visible through A/B.
    write(repo, 'dirty/only_worktree.c', 'int dirty_only;\n')
    write(repo, `dirty/${LITERAL}`, 'int dirty_duplicate;\n')

    serverA = await startServer(binary, index, repo, genA, staticDir)
    serverB = await startServer(binary, index, repo, genB, staticDir)
  })

  test.afterAll(async () => {
    await stopServer(serverA?.child)
    await stopServer(serverB?.child)
    if (tempRoot) fs.rmSync(tempRoot, { recursive: true, force: true })
  })

  test('direct link, literal %_/unicode/space/duplicates, empty, truncation and click/keyboard/Back match #87 HTTP baseline', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    const http = await basenameHttp(serverA!.url, genA, LITERAL)
    expect(http.status).toBe(200)
    expect(http.body.files.map((file) => file.path)).toEqual([
      `a/${LITERAL}`,
      `b/${LITERAL}`,
      `c/${LITERAL}`,
    ])
    expect(http.body.truncated).toBe(false)
    const requests = basenameRequests(page)

    // Direct link (q + mode=basename) restores input/mode and issues exactly
    // snapshot_id + basename (default limit omitted, one encoding).
    await page.goto(
      `${serverA!.url}/?q=${encodeURIComponent(LITERAL)}&mode=basename`,
    )
    await expect(page.locator('#search')).toHaveValue(LITERAL)
    await expect(page.locator('#search-mode')).toHaveValue('basename')
    await expect(page.locator('#search-mode-basename')).toBeEnabled()
    await expectRowsMatchBaseline(page, http.body)
    expect(new URL(page.url()).searchParams.get('mode')).toBe('basename')
    expect(new URL(page.url()).searchParams.get('q')).toBe(LITERAL)
    expect(requests).toHaveLength(1)
    expect([...requests[0].searchParams.keys()].sort()).toEqual([
      'basename',
      'snapshot_id',
    ])
    expect(requests[0].searchParams.get('snapshot_id')).toBe(genA)
    expect(requests[0].searchParams.get('basename')).toBe(LITERAL)
    expect(requests[0].toString()).toContain(
      `basename=${encodeURIComponent(LITERAL)}`,
    )
    expect(requests[0].toString()).not.toContain('%2525')

    // Empty result.
    const missing = await basenameHttp(serverA!.url, genA, 'missing.c')
    expect(missing.body.files).toEqual([])
    await page.locator('#search').fill('missing.c')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.basename-hit')).toHaveCount(0)
    await expect(page.locator('.loading')).toContainText(
      'No files with this exact filename.',
    )
    await expect(page.locator('.meta')).toContainText('Exact filename · 0 files')

    // Default K=20 truncation: 25 files -> 20 rows, explicit notice, no Load more.
    const many = await basenameHttp(serverA!.url, genA, MANY)
    expect(many.body.files).toHaveLength(20)
    expect(many.body.truncated).toBe(true)
    await page.locator('#search').fill(MANY)
    await page.locator('#search').press('Enter')
    await expectRowsMatchBaseline(page, many.body)
    expect(requests.at(-1)!.searchParams.has('limit')).toBe(false)

    // Exact literal matching is case-sensitive and NFC/NFD distinct.
    for (const [basename, expectedPath] of [
      ['Case.c', 'case/Case.c'],
      ['case.c', 'case2/case.c'],
      ['café.c', 'unicode/nfc/café.c'],
      ['cafe\u0301.c', 'unicode/nfd/cafe\u0301.c'],
    ] as const) {
      const baseline = await basenameHttp(serverA!.url, genA, basename)
      expect(baseline.body.files.map((file) => file.path)).toEqual([expectedPath])
      await page.locator('#search').fill(basename)
      await page.locator('#search').press('Enter')
      await expectRowsMatchBaseline(page, baseline.body)
    }
    const onlyWorktree = await basenameHttp(serverA!.url, genA, 'only_worktree.c')
    expect(onlyWorktree.body.files).toEqual([])
    await page.locator('#search').fill('only_worktree.c')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.basename-hit')).toHaveCount(0)
    await expect(page.locator('.loading')).toContainText(
      'No files with this exact filename.',
    )

    // Return to literal duplicates. Keyboard: ArrowDown -> first row, Tab ->
    // second row, Enter opens exactly that row with the response pin.
    await page.locator('#search').fill(LITERAL)
    await page.locator('#search').press('Enter')
    await expectRowsMatchBaseline(page, http.body)
    const fileRequests: URL[] = []
    page.on('request', (request) => {
      const url = new URL(request.url())
      if (url.pathname === '/api/v1/file') fileRequests.push(url)
    })
    await page.locator('#search').focus()
    await page.keyboard.press('ArrowDown')
    await expect(page.locator('.basename-hit').nth(0)).toBeFocused()
    await page.keyboard.press('Tab')
    await expect(page.locator('.basename-hit').nth(1)).toBeFocused()
    await page.keyboard.press('Enter')
    await expect(page.locator('#filebar')).toContainText(`b/${LITERAL}`)
    await expect(page.locator('#editor')).toBeVisible()
    expect(
      fileRequests.some(
        (url) =>
          url.searchParams.get('path') === `b/${LITERAL}` &&
          url.searchParams.get('snapshot_id') === genA,
      ),
    ).toBe(true)

    // Back restores same-pin input + rows; a click opens the first row.
    await page.goBack()
    await expectRowsMatchBaseline(page, http.body)
    await expect(page.locator('#search')).toHaveValue(LITERAL)
    await expect(page.locator('#search-mode')).toHaveValue('basename')
    expect(new URL(page.url()).searchParams.get('mode')).toBe('basename')
    await page.locator('.basename-hit').first().click()
    await expect(page.locator('#filebar')).toContainText(`a/${LITERAL}`)
    expect(
      fileRequests.some(
        (url) =>
          url.searchParams.get('path') === `a/${LITERAL}` &&
          url.searchParams.get('snapshot_id') === genA,
      ),
    ).toBe(true)
  })

  test('two fixed Git pins stay isolated and default full-text and File path offset paging regress unchanged', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    expect(serverB).toBeDefined()
    const httpA = await basenameHttp(serverA!.url, genA, LITERAL)
    const httpB = await basenameHttp(serverB!.url, genB, LITERAL)
    expect(httpA.body.files.map((file) => file.path)).toEqual([
      `a/${LITERAL}`,
      `b/${LITERAL}`,
      `c/${LITERAL}`,
    ])
    expect(httpB.body.files.map((file) => file.path)).toEqual([
      `a/${LITERAL}`,
      `b/${LITERAL}`,
      `c/${LITERAL}`,
      `d/${LITERAL}`,
    ])

    await page.goto(
      `${serverA!.url}/?q=${encodeURIComponent(LITERAL)}&mode=basename`,
    )
    await expectRowsMatchBaseline(page, httpA.body)
    await page.goto(
      `${serverB!.url}/?q=${encodeURIComponent(LITERAL)}&mode=basename`,
    )
    await expectRowsMatchBaseline(page, httpB.body)
    expect(new URL(page.url()).searchParams.get('q')).toBe(LITERAL)

    // Dirty worktree files are absent from both fixed snapshots.
    const worktreeA = await basenameHttp(serverA!.url, genA, 'only_worktree.c')
    const worktreeB = await basenameHttp(serverB!.url, genB, 'only_worktree.c')
    expect(worktreeA.body.files).toEqual([])
    expect(worktreeB.body.files).toEqual([])

    // Default full-text search remains /api/v1/search q/limit/offset/pin.
    const searchRequests: URL[] = []
    const fileRequests: URL[] = []
    page.on('request', (request) => {
      const url = new URL(request.url())
      const pathname = url.pathname.replace(/^\/openxref/, '')
      if (pathname === '/api/v1/search') searchRequests.push(url)
      if (pathname === '/api/v1/files') fileRequests.push(url)
    })
    await page.goto(`${serverB!.url}/`)
    await expect(page.locator('#stats')).toContainText('files')
    await page.locator('#search').fill('needle')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.hit').first()).toContainText('needle')
    expect(searchRequests).toHaveLength(1)
    expect(searchRequests[0].searchParams.get('q')).toBe('needle')
    expect(searchRequests[0].searchParams.get('limit')).toBe('100')
    expect(searchRequests[0].searchParams.get('offset')).toBe('0')
    expect(searchRequests[0].searchParams.get('snapshot_id')).toBe(genB)
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBeNull()

    // Original File path substring mode keeps limit=100 + offset paging.
    await page.locator('#search').fill('')
    await page.selectOption('#search-mode', 'file')
    await page.locator('#search').fill('page_file_')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.file-hit')).toHaveCount(100)
    await expect(page.locator('.search-more')).toBeVisible()
    expect(fileRequests).toHaveLength(1)
    expect(fileRequests[0].searchParams.get('path')).toBe('page_file_')
    expect(fileRequests[0].searchParams.get('limit')).toBe('100')
    expect(fileRequests[0].searchParams.get('offset')).toBe('0')
    expect(fileRequests[0].searchParams.get('snapshot_id')).toBe(genB)
    await page.locator('.search-more').click()
    await expect(page.locator('.file-hit')).toHaveCount(105)
    await expect(page.locator('.search-more')).toHaveCount(0)
    expect(fileRequests).toHaveLength(2)
    expect(fileRequests[1].searchParams.get('offset')).toBe('100')
    expect(fileRequests[1].searchParams.get('limit')).toBe('100')
    const fileModeUrl = new URL(page.url())
    expect(fileModeUrl.searchParams.get('mode')).toBe('file')
    expect(fileModeUrl.searchParams.get('q')).toBe('page_file_')
    expect(fileModeUrl.searchParams.get('snapshot_id')).toBeNull()
  })

  test('capability-disabled exact mode direct link shows unavailable without requests or fallback', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    await page.route('**/api/v1/capabilities**', async (route) => {
      const response = await route.fetch()
      const body = (await response.json()) as {
        features?: Record<string, unknown>
      }
      if (body.features) delete body.features.file_basename_top_k
      await route.fulfill({ response, json: body })
    })
    const requests: string[] = []
    page.on('request', (request) => {
      const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
      if (
        pathname === '/api/v1/files/basename' ||
        pathname === '/api/v1/files' ||
        pathname === '/api/v1/search'
      ) {
        requests.push(pathname)
      }
    })
    await page.goto(
      `${serverA!.url}/?q=${encodeURIComponent(LITERAL)}&mode=basename`,
    )
    await expect(page.locator('.basename-unavailable')).toBeVisible()
    await expect(page.locator('.basename-unavailable')).toContainText(
      'Exact filename search is unavailable on this server.',
    )
    await expect(page.locator('.basename-unavailable')).toContainText(
      'no fallback to full-text or file-path substring search',
    )
    await expect(page.locator('.basename-hit')).toHaveCount(0)
    await expect(page.locator('#search')).toHaveValue(LITERAL)
    const option = page.locator('#search-mode-basename')
    expect(
      await option.evaluate((el: HTMLOptionElement) => ({
        disabled: el.disabled,
        hidden: el.hidden,
      })),
    ).toEqual({ disabled: true, hidden: true })
    expect(requests).toEqual([])
    expect(new URL(page.url()).searchParams.get('mode')).toBe('basename')
  })

  test('delayed old real HTTP response cannot overwrite newer query, mode or file view', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    let holdNext = false
    let releaseHold: () => void = () => {}
    let markHeld: () => void = () => {}
    let held: Promise<void> = Promise.resolve()
    const armHold = () => {
      holdNext = true
      held = new Promise<void>((resolve) => {
        releaseHold = resolve
      })
      return new Promise<void>((resolve) => {
        markHeld = resolve
      })
    }
    await page.route('**/api/v1/files/basename**', async (route) => {
      if (!holdNext) {
        await route.continue()
        return
      }
      holdNext = false
      const gate = held
      const response = await route.fetch()
      markHeld()
      await gate
      await route.fulfill({ response })
    })
    const http = await basenameHttp(serverA!.url, genA, LITERAL)
    const many = await basenameHttp(serverA!.url, genA, MANY)
    await page.goto(`${serverA!.url}/`)
    await expect(page.locator('#stats')).toContainText('files')
    await expect(page.locator('#search-mode-basename')).toBeEnabled()
    await page.selectOption('#search-mode', 'basename')

    // Query race: old literal response arrives after newer MANY response.
    let started = armHold()
    await page.locator('#search').fill(LITERAL)
    await page.locator('#search').press('Enter')
    await started
    await page.locator('#search').fill(MANY)
    await page.locator('#search').press('Enter')
    await expectRowsMatchBaseline(page, many.body)
    releaseHold()
    await page.waitForTimeout(150)
    await expectRowsMatchBaseline(page, many.body)
    expect(new URL(page.url()).searchParams.get('q')).toBe(MANY)

    // Mode race: old exact response arrives after switching to File path.
    started = armHold()
    await page.locator('#search').fill(LITERAL)
    await page.locator('#search').press('Enter')
    await started
    await page.selectOption('#search-mode', 'file')
    await page.locator('#search').fill('page_file_')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.file-hit')).toHaveCount(100)
    releaseHold()
    await page.waitForTimeout(150)
    await expect(page.locator('.file-hit')).toHaveCount(100)
    await expect(page.locator('.basename-hit')).toHaveCount(0)
    const modeUrl = new URL(page.url())
    expect(modeUrl.searchParams.get('mode')).toBe('file')
    expect(modeUrl.searchParams.get('q')).toBe('page_file_')

    // File race: old exact response arrives after opening a file from the tree.
    await page.goto(
      `${serverA!.url}/?q=${encodeURIComponent(LITERAL)}&mode=basename`,
    )
    await expectRowsMatchBaseline(page, http.body)
    started = armHold()
    await page.locator('#search').fill(MANY)
    await page.locator('#search').press('Enter')
    await started
    await page.locator('.tree-dir', { hasText: 'src' }).click()
    await page.locator('.tree-file', { hasText: 'needle.c' }).click()
    await expect(page.locator('#filebar')).toContainText('needle.c')
    await expect(page.locator('#editor')).toBeVisible()
    releaseHold()
    await page.waitForTimeout(150)
    await expect(page.locator('#filebar')).toContainText('needle.c')
    await expect(page.locator('#editor')).toBeVisible()
    await expect(page.locator('#results')).toBeHidden()
  })

  test('server pin change makes a still-open page request fail typed 409 without CURRENT fallback', async ({
    page,
  }) => {
    // Dedicated server pair on the SAME port: load page on A, stop A, start B
    // on the same origin, then reuse the still-open page whose loaded pin is A.
    const localPort = await freePort()
    const localA = await startServer(
      binary,
      index,
      repo,
      genA,
      staticDir,
      localPort,
    )
    try {
      await page.goto(
        `${localA.url}/?q=${encodeURIComponent(LITERAL)}&mode=basename`,
      )
      await expect(page.locator('.basename-hit')).toHaveCount(3)
    } finally {
      await stopServer(localA.child)
    }
    const localB = await startServer(
      binary,
      index,
      repo,
      genB,
      staticDir,
      localPort,
    )
    try {
      const fallbackRequests: string[] = []
      page.on('request', (request) => {
        const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
        if (pathname === '/api/v1/files' || pathname === '/api/v1/search') {
          fallbackRequests.push(pathname)
        }
      })
      await page.locator('#search').fill('renamed.c')
      await page.locator('#search').press('Enter')
      const error = page.locator('.basename-error')
      await expect(error).toBeVisible()
      await expect(error).toHaveAttribute('data-http-status', '409')
      await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
      await expect(error).toContainText('Snapshot mismatch (409 snapshot_mismatch)')
      await expect(error).toContainText('No fallback to the current snapshot')
      await expect(page.locator('.basename-hit')).toHaveCount(0)
      await expect(page.locator('#stats')).toContainText('snapshot changed')
      await expect(page.locator('#stats button')).toHaveText('Reload')
      expect(fallbackRequests).toEqual([])
      expect(new URL(page.url()).searchParams.get('mode')).toBe('basename')
      expect(new URL(page.url()).searchParams.get('q')).toBe('renamed.c')
    } finally {
      await stopServer(localB.child)
    }
  })

  test('pinned exact filename search keeps pin in URL/history and Back/reopen on B rejects without exact requests', async ({
    page,
  }) => {
    const localPort = await freePort()
    const localA = await startServer(
      binary,
      index,
      repo,
      genA,
      staticDir,
      localPort,
    )
    const basenameRequests: URL[] = []
    page.on('request', (request) => {
      const url = new URL(request.url())
      if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/files/basename') {
        basenameRequests.push(url)
      }
    })
    let pinnedSearchUrl = ''
    try {
      await page.goto(
        `${localA.url}/?q=rename_me.c&mode=basename&snapshot_id=${genA}`,
      )
      await expect(page.locator('.basename-hit .tx')).toHaveText([
        'rename/rename_me.c',
      ])

      // Submit a new literal while pinned to A: the new URL/history entry must
      // keep the captured requestPin, not drop snapshot_id.
      await page.locator('#search').fill(LITERAL)
      await page.locator('#search').press('Enter')
      await expect(page.locator('.basename-hit')).toHaveCount(3)
      let url = new URL(page.url())
      expect(url.searchParams.get('q')).toBe(LITERAL)
      expect(url.searchParams.get('mode')).toBe('basename')
      expect(url.searchParams.get('snapshot_id')).toBe(genA)
      pinnedSearchUrl = page.url()
      expect(
        basenameRequests.every(
          (request) => request.searchParams.get('snapshot_id') === genA,
        ),
      ).toBe(true)

      // History Back/Forward both remain pinned to A.
      await page.goBack()
      await expect(page.locator('.basename-hit .tx')).toHaveText([
        'rename/rename_me.c',
      ])
      await expect(page.locator('#search')).toHaveValue('rename_me.c')
      url = new URL(page.url())
      expect(url.searchParams.get('mode')).toBe('basename')
      expect(url.searchParams.get('snapshot_id')).toBe(genA)
      await page.goForward()
      await expect(page.locator('.basename-hit')).toHaveCount(3)
      url = new URL(page.url())
      expect(url.searchParams.get('q')).toBe(LITERAL)
      expect(url.searchParams.get('snapshot_id')).toBe(genA)

      // Still serving A: opening a result then Back restores exact input/list.
      await page.locator('.basename-hit').first().click()
      await expect(page.locator('#filebar')).toContainText(`a/${LITERAL}`)
      expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)
      await page.goBack()
      await expect(page.locator('.basename-hit .tx')).toHaveText([
        `a/${LITERAL}`,
        `b/${LITERAL}`,
        `c/${LITERAL}`,
      ])
      await expect(page.locator('#search')).toHaveValue(LITERAL)
      url = new URL(page.url())
      expect(url.searchParams.get('mode')).toBe('basename')
      expect(url.searchParams.get('snapshot_id')).toBe(genA)

      // Open a result again, then swap the server to B on the same origin.
      await page.locator('.basename-hit').first().click()
      await expect(page.locator('#filebar')).toContainText(`a/${LITERAL}`)
    } finally {
      await stopServer(localA.child)
    }

    const localB = await startServer(
      binary,
      index,
      repo,
      genB,
      staticDir,
      localPort,
    )
    try {
      const beforeSwap = basenameRequests.length
      await page.reload()
      await expect(page.locator('.snapshot-unavailable')).toBeVisible()
      await expect(page.locator('.snapshot-unavailable')).toContainText(
        `Pinned snapshot ${genA} is unavailable`,
      )
      await expect(page.locator('.snapshot-unavailable')).toContainText(genB)
      await expect(page.locator('.snapshot-unavailable')).toContainText(
        'No fallback to the current snapshot',
      )
      expect(basenameRequests).toHaveLength(beforeSwap)

      // Back to the pinned exact search entry on B: reject pin A with no
      // exact request and never render B's rows.
      await page.goBack()
      await expect(page.locator('.snapshot-unavailable')).toBeVisible()
      await expect(page.locator('.basename-hit')).toHaveCount(0)
      await page.waitForTimeout(150)
      expect(basenameRequests).toHaveLength(beforeSwap)
      const backUrl = new URL(page.url())
      expect(backUrl.searchParams.get('q')).toBe(LITERAL)
      expect(backUrl.searchParams.get('mode')).toBe('basename')
      expect(backUrl.searchParams.get('snapshot_id')).toBe(genA)

      // Reopen the exact copied pinned search URL on B: same zero-request
      // pinned-unavailable result, never B rows.
      await page.goto(pinnedSearchUrl)
      await expect(page.locator('.snapshot-unavailable')).toBeVisible()
      await expect(page.locator('.snapshot-unavailable')).toContainText(
        `Pinned snapshot ${genA} is unavailable`,
      )
      await expect(page.locator('.basename-hit')).toHaveCount(0)
      await page.waitForTimeout(150)
      expect(basenameRequests).toHaveLength(beforeSwap)
      expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)
    } finally {
      await stopServer(localB.child)
    }
  })
})
