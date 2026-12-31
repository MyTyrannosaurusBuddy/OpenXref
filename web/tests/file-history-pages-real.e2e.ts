import { expect, test } from '@playwright/test'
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

function runChecked(command: string, args: string[], cwd?: string, env?: NodeJS.ProcessEnv) {
  const result = spawnSync(command, args, {
    cwd,
    env: { ...process.env, ...env },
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

function git(repo: string, args: string[], env?: NodeJS.ProcessEnv): string {
  return runChecked('git', ['-C', repo, ...args], undefined, env)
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

async function startServer(
  binary: string,
  index: string,
  repo: string,
  snapshot: string,
  staticDir: string,
  extraArgs: string[] = [],
  portArg?: number,
): Promise<{ child: ChildProcess; url: string; port: number; logs: () => string }> {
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

interface HistoryEntry {
  commit: string
  parents: string[]
  author_name: string
  author_email: string
  author_time: number
  committer_time: number
  subject: string
}
interface HistoryResponse {
  snapshot_id: string
  recorded_commit: string
  path: string
  entries: HistoryEntry[]
  complete: boolean
  truncated: boolean
  shallow: boolean
  incomplete_reasons: string[]
}

const TARGET = 'src/中文 空格%字面 file.c'
const OTHER = 'src/other file.c'
const SHALLOW_TARGET = 'src/shallow 空格%文件.c'

function initRepo(repo: string) {
  fs.mkdirSync(repo, { recursive: true })
  git(repo, ['init', '-q'])
  git(repo, ['config', 'user.name', 'Pages Tester'])
  git(repo, ['config', 'user.email', 'pages-tester@example.test'])
  git(repo, ['config', 'core.autocrlf', 'false'])
  git(repo, ['config', 'commit.gpgsign', 'false'])
}

function commitAll(repo: string, message: string) {
  git(repo, ['add', '-A'])
  git(repo, ['commit', '-q', '-m', message])
  return git(repo, ['rev-parse', 'HEAD'])
}

function write(repo: string, rel: string, content: string) {
  const file = path.join(repo, rel)
  fs.mkdirSync(path.dirname(file), { recursive: true })
  fs.writeFileSync(file, content, 'utf8')
}

function rowDataToEntries(rows: Record<string, string>[]) {
  return rows.map((row) => ({
    commit: row.commit,
    parents: row.parents ? row.parents.split(',') : [],
    author_name: row.authorName,
    author_email: row.authorEmail,
    author_time: Number(row.authorTime),
    committer_time: Number(row.committerTime),
    subject: row.subject,
  }))
}

async function rowSnapshot(page: import('@playwright/test').Page) {
  return page.locator('.file-history-entry').evaluateAll((rows) =>
    rows.map((row) => ({ ...(row as HTMLElement).dataset })),
  ) as Promise<Record<string, string>[]>
}

test.describe.serial('real-server paged file history', () => {
  let tempRoot = ''
  let mainRepo = ''
  let mainIndex = ''
  let mainGen = ''
  let shallowRepo = ''
  let shallowIndex = ''
  let shallowGen = ''
  let staticDir = ''
  let binary = ''
  let mainServer:
    | { child: ChildProcess; url: string; port: number; logs: () => string }
    | undefined
  let shallowServer:
    | { child: ChildProcess; url: string; port: number; logs: () => string }
    | undefined
  let legacyServer:
    | { child: ChildProcess; url: string; port: number; logs: () => string }
    | undefined

  test.beforeAll(async () => {
    binary = binaryPath()
    staticDir = path.join(repoRoot(), 'web', 'dist')
    if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
      throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
    }
    tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-file-history-pages-real-'))
    mainRepo = path.join(tempRoot, 'repo')
    mainIndex = path.join(tempRoot, 'index')
    initRepo(mainRepo)
    write(mainRepo, OTHER, 'int other = 0;\n')
    commitAll(mainRepo, 'prelude non-hit')
    for (let i = 1; i <= 40; i += 1) {
      write(mainRepo, TARGET, `int version = ${i};\n`)
      commitAll(mainRepo, `history hit ${String(i).padStart(2, '0')}`)
    }
    runChecked(binary, ['index', mainRepo, '-o', mainIndex])
    mainGen = fs.readFileSync(path.join(mainIndex, 'CURRENT'), 'utf8').trim()

    shallowRepo = path.join(tempRoot, 'shallow-repo')
    shallowIndex = path.join(tempRoot, 'shallow-index')
    initRepo(shallowRepo)
    write(shallowRepo, SHALLOW_TARGET, 'shallow version 1\n')
    commitAll(shallowRepo, 'shallow add')
    write(shallowRepo, SHALLOW_TARGET, 'shallow version 2\n')
    const boundary = commitAll(shallowRepo, 'shallow edit boundary')
    write(shallowRepo, OTHER, 'shallow other\n')
    commitAll(shallowRepo, 'shallow head other')
    fs.writeFileSync(
      path.join(shallowRepo, '.git', 'shallow'),
      `${boundary}\n`,
      'utf8',
    )
    runChecked(binary, ['index', shallowRepo, '-o', shallowIndex])
    shallowGen = fs.readFileSync(path.join(shallowIndex, 'CURRENT'), 'utf8').trim()

    mainServer = await startServer(
      binary,
      mainIndex,
      mainRepo,
      mainGen,
      staticDir,
      ['--file-history-pages'],
    )
    shallowServer = await startServer(
      binary,
      shallowIndex,
      shallowRepo,
      shallowGen,
      staticDir,
      ['--file-history-pages'],
    )
    legacyServer = await startServer(binary, mainIndex, mainRepo, mainGen, staticDir)
  })

  test.afterAll(async () => {
    await stopServer(mainServer?.child)
    await stopServer(shallowServer?.child)
    await stopServer(legacyServer?.child)
    if (tempRoot) fs.rmSync(tempRoot, { recursive: true, force: true })
  })

  test('load more appends real multi-page history, ignores duplicate clicks, reaches an empty terminal page and matches Git/HTTP baseline', async ({
    page,
  }) => {
    expect(mainServer).toBeDefined()
    const historyUrl = `${mainServer!.url}/api/v1/file/history?snapshot_id=${mainGen}&path=${encodeURIComponent(TARGET)}&limit=100`
    const response = await fetch(historyUrl)
    expect(response.status).toBe(200)
    const httpBaseline = (await response.json()) as HistoryResponse
    expect(httpBaseline.entries).toHaveLength(40)
    const gitLog = git(mainRepo, ['log', '--format=%H', 'HEAD', '--', TARGET]).split('\n')
    expect(gitLog).toEqual(httpBaseline.entries.map((entry) => entry.commit))

    const pagesRequests: URL[] = []
    let legacyRequests = 0
    page.on('request', (request) => {
      const url = new URL(request.url())
      const p = url.pathname.replace(/^\/openxref/, '')
      if (p === '/api/v1/file/history/pages') pagesRequests.push(url)
      if (p === '/api/v1/file/history') legacyRequests += 1
    })
    await page.goto(
      `${mainServer!.url}/?path=${encodeURIComponent(TARGET)}&line=1&snapshot_id=${mainGen}`,
    )
    await expect(page.locator('#filebar')).toContainText('中文 空格%字面 file.c')
    await expect(page.locator('.cm-content')).toContainText('int version = 40;')
    const openedUrl = page.url()
    expect(pagesRequests).toHaveLength(0)
    expect(legacyRequests).toBe(0)

    await page.locator('.file-history-open').click()
    await expect(page.locator('.file-history-entry')).toHaveCount(20)
    expect(pagesRequests).toHaveLength(1)
    expect(legacyRequests).toBe(0)
    expect([...pagesRequests[0].searchParams.keys()].sort()).toEqual([
      'path',
      'snapshot_id',
    ])
    expect(pagesRequests[0].searchParams.get('snapshot_id')).toBe(mainGen)
    expect(pagesRequests[0].searchParams.get('path')).toBe(TARGET)
    await expect(page.locator('.file-history-more')).toBeVisible()
    let rows = await rowSnapshot(page)
    expect(rowDataToEntries(rows)).toEqual(httpBaseline.entries.slice(0, 20))

    // Three synchronous clicks: only one continuation request may be issued.
    await page.locator('.file-history-more').evaluate((element: HTMLButtonElement) => {
      element.click()
      element.click()
      element.click()
    })
    await expect(page.locator('.file-history-entry')).toHaveCount(40)
    const tokenRequests = () =>
      pagesRequests.filter((url) => url.searchParams.has('page_token'))
    expect(tokenRequests()).toHaveLength(1)
    expect([...tokenRequests()[0].searchParams.keys()].sort()).toEqual(['page_token'])
    expect(tokenRequests()[0].searchParams.get('snapshot_id')).toBeNull()
    expect(tokenRequests()[0].searchParams.get('path')).toBeNull()
    expect(tokenRequests()[0].searchParams.get('page_size')).toBeNull()
    await expect(page.locator('.file-history-body')).toHaveAttribute('data-pages-loaded', '2')
    await expect(page.locator('.file-history-body')).toHaveAttribute('data-has-next', 'true')
    rows = await rowSnapshot(page)
    expect(rowDataToEntries(rows)).toEqual(httpBaseline.entries)

    await page.locator('.file-history-more').focus()
    await page.keyboard.press('Enter')
    await expect(page.locator('.file-history-more')).toHaveCount(0)
    await expect(page.locator('.file-history-entry')).toHaveCount(40)
    const terminalFocus = await page.evaluate(() => {
      const active = document.activeElement as HTMLElement | null
      return {
        isBody: active === document.body,
        inPanel: active?.closest('.file-history-panel') != null,
        className: active?.className ?? '',
      }
    })
    expect(terminalFocus.isBody).toBe(false)
    expect(terminalFocus.inPanel).toBe(true)
    expect(terminalFocus.className).toContain('file-history-status')
    expect(pagesRequests).toHaveLength(3)
    expect(tokenRequests()).toHaveLength(2)
    expect([...tokenRequests()[1].searchParams.keys()].sort()).toEqual(['page_token'])
    await expect(page.locator('.file-history-page-empty')).toBeVisible()
    await expect(page.locator('.file-history-page-empty')).toContainText(
      'no additional entries',
    )
    await expect(page.locator('.file-history-complete')).toBeVisible()
    await expect(page.locator('.file-history-complete')).toContainText('Complete')
    await expect(page.locator('.file-history-partial')).toHaveCount(0)
    await expect(page.locator('.file-history-body')).toHaveAttribute('data-pages-loaded', '3')
    await expect(page.locator('.file-history-body')).toHaveAttribute('data-has-next', 'false')
    await expect(page.locator('.file-history-body')).toHaveAttribute('data-complete', 'true')
    await expect(page.locator('.file-history-body')).toHaveAttribute(
      'data-range-exhausted',
      'true',
    )
    rows = await rowSnapshot(page)
    expect(rowDataToEntries(rows)).toEqual(httpBaseline.entries)
    expect(page.url()).toBe(openedUrl)
    await expect(page.locator('.cm-content')).toContainText('int version = 40;')
    await expect(page.locator('#filebar')).toContainText('中文 空格%字面 file.c')
  })

  test('real shallow partial is explicit and disabled pages capability keeps legacy one-shot panel', async ({
    page,
  }) => {
    expect(shallowServer).toBeDefined()
    expect(legacyServer).toBeDefined()
    const shallowHistory = await fetch(
      `${shallowServer!.url}/api/v1/file/history?snapshot_id=${shallowGen}&path=${encodeURIComponent(SHALLOW_TARGET)}&limit=100`,
    )
    const shallowBaseline = (await shallowHistory.json()) as HistoryResponse
    expect(shallowBaseline.shallow).toBe(true)
    expect(shallowBaseline.complete).toBe(false)
    expect(shallowBaseline.truncated).toBe(false)
    expect(shallowBaseline.incomplete_reasons).toEqual(['shallow_repository'])
    expect(shallowBaseline.entries).toHaveLength(1)

    await page.goto(
      `${shallowServer!.url}/?path=${encodeURIComponent(SHALLOW_TARGET)}&line=1&snapshot_id=${shallowGen}`,
    )
    await expect(page.locator('#filebar')).toContainText('shallow 空格%文件.c')
    await page.locator('.file-history-open').click()
    await expect(page.locator('.file-history-entry')).toHaveCount(1)
    await expect(page.locator('.file-history-partial')).toBeVisible()
    await expect(page.locator('.file-history-partial')).toHaveAttribute(
      'data-complete',
      'false',
    )
    await expect(page.locator('.file-history-partial-shallow')).toBeVisible()
    await expect(page.locator('.file-history-partial-shallow')).toContainText(
      'shallow_repository',
    )
    await expect(page.locator('.file-history-partial-scan')).toHaveCount(0)
    await expect(page.locator('.file-history-partial-bytes')).toHaveCount(0)
    await expect(page.locator('.file-history-complete')).toHaveCount(0)
    await expect(page.locator('.file-history-more')).toHaveCount(0)
    await expect(page.locator('.file-history-body')).toHaveAttribute('data-complete', 'false')
    await expect(page.locator('.file-history-body')).toHaveAttribute('data-shallow', 'true')
    const shallowRows = await rowSnapshot(page)
    expect(rowDataToEntries(shallowRows)).toEqual(shallowBaseline.entries)

    // Pages capability disabled on the legacy server: route /pages is never
    // called and the original one-shot history panel remains in use.
    let legacyRequests = 0
    let pagesRequests = 0
    page.on('request', (request) => {
      const url = new URL(request.url())
      const p = url.pathname.replace(/^\/openxref/, '')
      if (p === '/api/v1/file/history/pages') pagesRequests += 1
      if (p === '/api/v1/file/history') legacyRequests += 1
    })
    await page.goto(
      `${legacyServer!.url}/?path=${encodeURIComponent(TARGET)}&line=1&snapshot_id=${mainGen}`,
    )
    await expect(page.locator('#filebar')).toContainText('中文 空格%字面 file.c')
    await page.locator('.file-history-open').click()
    await expect(page.locator('.file-history-entry')).toHaveCount(20)
    expect(legacyRequests).toBe(1)
    expect(pagesRequests).toBe(0)
    await expect(page.locator('.file-history-partial')).toContainText('limit_reached')
    await expect(page.locator('.file-history-partial')).toContainText('no pagination')
    await expect(page.locator('.file-history-more')).toHaveCount(0)
    await expect(page.locator('.file-history-restart')).toHaveCount(0)
  })

  test('delayed old continuation cannot overwrite switched file, Back, or a closed/reopened same-path panel', async ({
    page,
  }) => {
    expect(mainServer).toBeDefined()
    let holdNextContinuation = false
    let release: (() => void) | null = null
    let gate: Promise<void> = Promise.resolve()
    let markStarted: (() => void) | null = null
    await page.route('**/api/v1/file/history/pages**', async (route) => {
      const url = new URL(route.request().url())
      if (holdNextContinuation && url.searchParams.has('page_token')) {
        holdNextContinuation = false
        const response = await route.fetch()
        markStarted?.()
        await gate
        await route.fulfill({ response })
        return
      }
      await route.continue()
    })
    const armHold = () => {
      holdNextContinuation = true
      gate = new Promise<void>((resolve) => {
        release = resolve
      })
      const started = new Promise<void>((resolve) => {
        markStarted = resolve
      })
      return started
    }

    // 1) hold page 2 while switching to another file, then Back/Back.
    await page.goto(
      `${mainServer!.url}/?path=${encodeURIComponent(TARGET)}&line=1&snapshot_id=${mainGen}`,
    )
    await expect(page.locator('#filebar')).toContainText('中文 空格%字面 file.c')
    await page.locator('.file-history-open').click()
    await expect(page.locator('.file-history-entry')).toHaveCount(20)
    let started = armHold()
    await page.locator('.file-history-more').click()
    await started
    await page.locator('#filebar .file-link', { hasText: 'src' }).click()
    await expect(page.locator('.dir-row', { hasText: 'other file.c' })).toBeVisible()
    await page.locator('.dir-row', { hasText: 'other file.c' }).click()
    await expect(page.locator('#filebar')).toContainText('other file.c')
    await expect(page.locator('.cm-content')).toContainText('int other = 0;')
    const otherUrl = page.url()
    // Switching file discards the old list immediately; preservation only
    // applies to same-file same-pin in-panel restart failures.
    await expect(page.locator('.file-history-panel')).toHaveCount(0)
    await expect(page.locator('.file-history-entry')).toHaveCount(0)
    release?.()
    await page.waitForTimeout(150)
    await expect(page.locator('.file-history-panel')).toHaveCount(0)
    await expect(page.locator('.file-history-entry')).toHaveCount(0)
    await expect(page.locator('#filebar')).toContainText('other file.c')
    await expect(page.locator('.cm-content')).toContainText('int other = 0;')
    expect(page.url()).toBe(otherUrl)

    await page.goBack()
    await expect(page.locator('.dir-row', { hasText: '中文 空格%字面 file.c' })).toBeVisible()
    await page.goBack()
    await expect(page.locator('#filebar')).toContainText('中文 空格%字面 file.c')
    await expect(page.locator('.cm-content')).toContainText('int version = 40;')
    await expect(page.locator('.file-history-panel')).toHaveCount(0)
    await expect(page.locator('.file-history-entry')).toHaveCount(0)
    const backUrl = new URL(page.url())
    expect(backUrl.searchParams.get('path')).toBe(TARGET)
    expect(backUrl.searchParams.get('snapshot_id')).toBe(mainGen)

    // 2) hold page 2 while closing and reopening the SAME path: the reopened
    // panel must get a fresh session/token and never accept the old page.
    await page.goto(
      `${mainServer!.url}/?path=${encodeURIComponent(TARGET)}&line=1&snapshot_id=${mainGen}`,
    )
    await expect(page.locator('#filebar')).toContainText('中文 空格%字面 file.c')
    await page.locator('.file-history-open').click()
    await expect(page.locator('.file-history-entry')).toHaveCount(20)
    started = armHold()
    await page.locator('.file-history-more').click()
    await started
    await page.locator('.file-history-close').click()
    await expect(page.locator('.file-history-panel')).toHaveCount(0)
    await page.locator('.file-history-open').click()
    await expect(page.locator('.file-history-entry')).toHaveCount(20)
    release?.()
    await page.waitForTimeout(150)
    await expect(page.locator('.file-history-entry')).toHaveCount(20)
    await expect(page.locator('.file-history-body')).toHaveAttribute('data-pages-loaded', '1')
    await expect(page.locator('.file-history-page-error')).toHaveCount(0)
    await expect(page.locator('.file-history-more')).toBeEnabled()
    await page.locator('.file-history-more').click()
    await expect(page.locator('.file-history-entry')).toHaveCount(40)
    await expect(page.locator('.file-history-body')).toHaveAttribute('data-pages-loaded', '2')
  })

  test('410 after server restart preserves entries and explicit restart loads a fresh session', async ({
    page,
  }) => {
    expect(mainServer).toBeDefined()
    await page.goto(
      `${mainServer!.url}/?path=${encodeURIComponent(TARGET)}&line=1&snapshot_id=${mainGen}`,
    )
    await expect(page.locator('#filebar')).toContainText('中文 空格%字面 file.c')
    // Ensure this scenario owns a fresh continuation token with no held route.
    await page.unroute('**/api/v1/file/history/pages**')
    await page.locator('.file-history-open').click()
    await expect(page.locator('.file-history-entry')).toHaveCount(20)
    await expect(page.locator('.file-history-more')).toBeVisible()

    const port = mainServer!.port
    await stopServer(mainServer!.child)
    await new Promise((resolve) => setTimeout(resolve, 150))
    mainServer = await startServer(
      binary,
      mainIndex,
      mainRepo,
      mainGen,
      staticDir,
      ['--file-history-pages'],
      port,
    )
    let continuationRequests = 0
    let firstPageRequests = 0
    page.on('request', (request) => {
      const url = new URL(request.url())
      if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/file/history/pages') {
        if (url.searchParams.has('page_token')) continuationRequests += 1
        else firstPageRequests += 1
      }
    })
    await page.locator('.file-history-more').click()
    const errorBox = page.locator('.file-history-page-error')
    await expect(errorBox).toBeVisible()
    await expect(errorBox).toHaveAttribute('data-error-code', 'file_history_page_unavailable')
    await expect(errorBox).toContainText('History page unavailable')
    await expect(errorBox).toContainText('(file_history_page_unavailable)')
    await expect(page.locator('.file-history-entry')).toHaveCount(20)
    await expect(page.locator('.file-history-more')).toHaveCount(0)
    await expect(page.locator('.file-history-restart')).toBeVisible()
    expect(continuationRequests).toBe(1)
    await page.waitForTimeout(100)
    expect(continuationRequests).toBe(1)

    // First Restart fails at HTTP layer: the old 20 entries must remain
    // readable with the restart error and another Restart button, never a
    // blank list.
    let failRestart = true
    let releaseRestartHold!: () => void
    const restartHold = new Promise<void>((resolve) => {
      releaseRestartHold = resolve
    })
    let markRestartHeld!: () => void
    const restartHeld = new Promise<void>((resolve) => {
      markRestartHeld = resolve
    })
    await page.route('**/api/v1/file/history/pages**', async (route) => {
      const url = new URL(route.request().url())
      if (failRestart && !url.searchParams.has('page_token')) {
        failRestart = false
        markRestartHeld()
        await restartHold
        await route.fulfill({
          status: 500,
          json: { error: 'restart failed transiently', code: 'internal' },
        })
        return
      }
      await route.continue()
    })
    await page.locator('.file-history-restart').click()
    await restartHeld
    await expect(page.locator('.file-history-restart-loading')).toBeVisible()
    await expect(page.locator('.file-history-entry')).toHaveCount(20)
    expect(firstPageRequests).toBe(1)
    // Repeated clicks on the filebar File history entry while Restart is in
    // flight must be ignored: no second first-page request, old rows remain.
    await page.locator('.file-history-open').evaluate((element: HTMLButtonElement) => {
      element.click()
      element.click()
    })
    await page.waitForTimeout(100)
    await expect(page.locator('.file-history-panel')).toHaveCount(1)
    await expect(page.locator('.file-history-entry')).toHaveCount(20)
    await expect(page.locator('.file-history-restart-loading')).toBeVisible()
    expect(firstPageRequests).toBe(1)
    releaseRestartHold()
    await expect(page.locator('.file-history-page-error')).toHaveAttribute(
      'data-error-code',
      'internal',
    )
    await expect(page.locator('.file-history-page-error')).toContainText(
      'History request failed',
    )
    await expect(page.locator('.file-history-entry')).toHaveCount(20)
    await expect(page.locator('.file-history-restart')).toBeVisible()
    await page.unroute('**/api/v1/file/history/pages**')

    await page.locator('.file-history-restart').click()
    await expect(page.locator('.file-history-page-error')).toHaveCount(0)
    await expect(page.locator('.file-history-entry')).toHaveCount(20)
    await expect(page.locator('.file-history-body')).toHaveAttribute('data-pages-loaded', '1')
    await expect(page.locator('.file-history-more')).toBeVisible()
    expect(firstPageRequests).toBe(2)
    await page.locator('.file-history-more').click()
    await expect(page.locator('.file-history-entry')).toHaveCount(40)
    await expect(page.locator('.file-history-body')).toHaveAttribute('data-pages-loaded', '2')
  })
})
