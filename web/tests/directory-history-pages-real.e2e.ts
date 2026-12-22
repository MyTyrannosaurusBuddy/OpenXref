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

interface DirectoryHistoryEntry {
  commit: string
  parents: string[]
  author_name: string
  author_email: string
  author_time: number
  committer_time: number
  subject: string
}
interface DirectoryHistoryPagePayload {
  snapshot_id: string
  recorded_commit: string
  path: string
  page_size: number
  max_commits_scanned: number
  max_output_bytes: number
  entries: DirectoryHistoryEntry[]
  commits_scanned: number
  output_bytes: number
  has_next: boolean
  range_exhausted: boolean
  complete: boolean
  truncated: boolean
  shallow: boolean
  renames_followed: boolean
  rename_boundary_note: string
  incomplete_reasons: string[]
  next_page_token: string | null
}
interface DirectoryHistoryLegacyPayload {
  snapshot_id: string
  recorded_commit: string
  path: string
  entries: DirectoryHistoryEntry[]
  has_next: boolean
  complete: boolean
}

const TARGET = 'src/中文 空格%目录'
const SIBLING = 'src/中文 空格%目录_extra'

async function directoryPageHttp(
  serverUrl: string,
  snapshot: string,
  directory: string,
  pageToken?: string,
): Promise<{ status: number; body: DirectoryHistoryPagePayload }> {
  const query =
    pageToken !== undefined
      ? `page_token=${encodeURIComponent(pageToken)}`
      : `snapshot_id=${encodeURIComponent(snapshot)}&path=${encodeURIComponent(directory)}`
  const response = await fetch(
    `${serverUrl}/api/v1/directory/history/pages?${query}`,
  )
  return {
    status: response.status,
    body: (await response.json()) as DirectoryHistoryPagePayload,
  }
}

function recordDirectoryHistoryRequests(page: Page) {
  const pages: URL[] = []
  const legacy: URL[] = []
  const responses: DirectoryHistoryPagePayload[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.endsWith('/api/v1/directory/history/pages')) {
      pages.push(url)
    } else if (url.pathname.endsWith('/api/v1/directory/history')) {
      legacy.push(url)
    }
  })
  page.on('response', async (response) => {
    const url = new URL(response.url())
    if (!url.pathname.endsWith('/api/v1/directory/history/pages')) return
    if (!response.ok()) return
    try {
      responses.push((await response.json()) as DirectoryHistoryPagePayload)
    } catch {
      // Response body unavailable or not JSON in a failure scenario.
    }
  })
  return { pages, legacy, responses }
}

async function expectDirectoryRows(page: Page, entries: DirectoryHistoryEntry[]) {
  await expect(page.locator('.directory-history-entry')).toHaveCount(
    entries.length,
  )
  const actual = await page
    .locator('.directory-history-entry')
    .evaluateAll((rows) =>
      rows.map((row) => ({
        commit: row.getAttribute('data-commit'),
        parents: row.getAttribute('data-parents'),
        authorName: row.getAttribute('data-author-name'),
        authorEmail: row.getAttribute('data-author-email'),
        authorTime: row.getAttribute('data-author-time'),
        committerTime: row.getAttribute('data-committer-time'),
        subject: row.getAttribute('data-subject'),
      })),
    )
  expect(actual).toEqual(
    entries.map((entry) => ({
      commit: entry.commit,
      parents: entry.parents.join(','),
      authorName: entry.author_name,
      authorEmail: entry.author_email,
      authorTime: String(entry.author_time),
      committerTime: String(entry.committer_time),
      subject: entry.subject,
    })),
  )
  await expect(
    page.locator('.directory-history-entry-subject'),
  ).toHaveText(entries.map((entry) => entry.subject))
}

test.describe.serial('real-server paged directory history', () => {
  let tempRoot = ''
  let repo = ''
  let index = ''
  let staticDir = ''
  let binary = ''
  let genA = ''
  let genB = ''
  let commitGenA = ''
  let commitGenB = ''
  let serverA: Server | undefined
  let serverB: Server | undefined
  let legacyServer: Server | undefined

  test.beforeAll(async () => {
    binary = binaryPath()
    staticDir = path.join(repoRoot(), 'web', 'dist')
    if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
      throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
    }
    tempRoot = fs.mkdtempSync(
      path.join(os.tmpdir(), 'openxref-directory-history-pages-real-'),
    )
    repo = path.join(tempRoot, 'repo')
    index = path.join(tempRoot, 'index')
    fs.mkdirSync(repo, { recursive: true })
    git(repo, ['init', '-q'])
    git(repo, ['config', 'user.name', 'Directory Pages Browser Tester'])
    git(repo, ['config', 'user.email', 'directory-pages-real@example.test'])
    git(repo, ['config', 'core.autocrlf', 'false'])
    git(repo, ['config', 'commit.gpgsign', 'false'])
    const write = (rel: string, content: string) => {
      const file = path.join(repo, rel)
      fs.mkdirSync(path.dirname(file), { recursive: true })
      fs.writeFileSync(file, content, 'utf8')
    }
    const commit = (message: string) => {
      git(repo, ['add', '-A'])
      git(repo, ['commit', '-q', '-m', message])
      return git(repo, ['rev-parse', 'HEAD'])
    }
    write(`${SIBLING}/noise.txt`, 'noise 0\n')
    write('legacy/file.txt', 'legacy 0\n')
    for (let i = 1; i <= 45; i += 1) {
      write(
        `${TARGET}/file.txt`,
        `line ${String(i).padStart(2, '0')}\n`,
      )
      const hash = commit(`target commit ${String(i).padStart(2, '0')}`)
      if (i === 45) commitGenA = hash
      if (i === 10 || i === 30) {
        write(`${SIBLING}/noise.txt`, `noise ${i}\n`)
        commit(`sibling noise ${i}`)
      }
      if (i === 5) {
        write('legacy/file.txt', 'legacy 1\n')
        commit('legacy second commit')
      }
    }
    expect(commitGenA).not.toBe('')
    runChecked(binary, ['index', repo, '-o', index])
    genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

    write(`${TARGET}/file.txt`, 'generation B target line\n')
    commitGenB = commit('generation B target commit')
    runChecked(binary, ['index', repo, '-o', index])
    genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
    expect(genB).not.toBe(genA)

    // Dirty worktree after both fixed snapshots must stay invisible.
    write(`${TARGET}/dirty.txt`, 'dirty\n')
    const pagesArgs = ['--directory-history-pages']
    serverA = await startServer(binary, index, repo, genA, staticDir, pagesArgs)
    serverB = await startServer(binary, index, repo, genB, staticDir, pagesArgs)
    legacyServer = await startServer(binary, index, repo, genA, staticDir)
  })

  test.afterAll(async () => {
    await stopServer(serverA)
    await stopServer(serverB)
    await stopServer(legacyServer)
    if (tempRoot) fs.rmSync(tempRoot, { recursive: true, force: true })
  })

  test('directory history pages match #96 baseline across three pages for literal alias paths and preserve duplicate/Enter/focus semantics', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    const req = recordDirectoryHistoryRequests(page)
    const p1 = await directoryPageHttp(serverA!.url, genA, TARGET)
    expect(p1.status).toBe(200)
    expect(p1.body.page_size).toBe(20)
    expect(p1.body.snapshot_id).toBe(genA)
    expect(p1.body.path).toBe(TARGET)
    expect(p1.body.entries).toHaveLength(20)
    expect(p1.body.has_next).toBe(true)
    expect(p1.body.complete).toBe(false)
    expect(p1.body.next_page_token).not.toBeNull()
    const p2 = await directoryPageHttp(
      serverA!.url,
      genA,
      TARGET,
      p1.body.next_page_token!,
    )
    expect(p2.status).toBe(200)
    expect(p2.body.entries).toHaveLength(20)
    expect(p2.body.has_next).toBe(true)
    expect(p2.body.next_page_token).not.toBeNull()
    const p3 = await directoryPageHttp(
      serverA!.url,
      genA,
      TARGET,
      p2.body.next_page_token!,
    )
    expect(p3.status).toBe(200)
    expect(p3.body.entries).toHaveLength(5)
    expect(p3.body.has_next).toBe(false)
    expect(p3.body.complete).toBe(true)
    expect(p3.body.next_page_token).toBeNull()
    const allEntries = [...p1.body.entries, ...p2.body.entries, ...p3.body.entries]
    expect(allEntries).toHaveLength(45)
    expect(new Set(allEntries.map((entry) => entry.commit)).size).toBe(45)
    expect(allEntries.map((entry) => entry.commit)).not.toContain(commitGenB)

    const rawAlias = `//${TARGET}//`
    await page.goto(`${serverA!.url}/?dir=${encodeURIComponent(rawAlias)}`)
    await expect(page.locator('.dir-row').first()).toBeVisible()
    await expect(page.locator('.directory-history-open')).toBeVisible()
    const beforeUrl = page.url()
    expect(new URL(beforeUrl).searchParams.get('dir')).toBe(rawAlias)
    expect(req.pages).toHaveLength(0)
    expect(req.legacy).toHaveLength(0)

    await page.locator('.directory-history-open').click()
    await expectDirectoryRows(page, p1.body.entries)
    expect(req.pages).toHaveLength(1)
    expect(req.legacy).toHaveLength(0)
    await expect.poll(() => req.responses.length).toBe(1)
    const uiFirstToken = req.responses[0].next_page_token
    expect(uiFirstToken).toMatch(/^dhp1:/)
    const first = req.pages[0]
    expect([...first.searchParams.keys()].sort()).toEqual([
      'path',
      'snapshot_id',
    ])
    expect(first.searchParams.get('snapshot_id')).toBe(genA)
    expect(first.searchParams.get('path')).toBe(TARGET)
    expect(first.searchParams.has('page_size')).toBe(false)
    expect(first.toString()).toContain(`path=${encodeURIComponent(TARGET)}`)
    await expect(page.locator('.directory-history-recorded')).toContainText(
      p1.body.recorded_commit,
    )
    await expect(page.locator('.directory-history-path')).toHaveText(TARGET)
    await expect(page.locator('.directory-history-range')).toContainText(
      'Entries 20 (1 page)',
    )
    await expect(page.locator('.directory-history-range')).toContainText(
      `page size ${p1.body.page_size}`,
    )
    await expect(page.locator('.directory-history-body')).toHaveAttribute(
      'data-pages-loaded',
      '1',
    )
    await expect(page.locator('.directory-history-body')).toHaveAttribute(
      'data-complete',
      'false',
    )
    await expect(page.locator('.directory-history-body')).toHaveAttribute(
      'data-has-next',
      'true',
    )
    await expect(page.locator('.directory-history-more')).toBeVisible()
    await expect(page.locator('.directory-history-more')).toHaveText('Load more')
    await expect(page.locator('.directory-history-complete')).toHaveCount(0)
    await expect(page.locator('.directory-history-partial')).toHaveCount(0)
    expect(page.url()).toBe(beforeUrl)
    expect(await page.locator('.directory-history-panel').innerText()).not.toContain(
      uiFirstToken!,
    )

    // Synchronous repeated clicks consume the same page position once.
    await page
      .locator('.directory-history-more')
      .evaluate((element: HTMLButtonElement) => {
        element.click()
        element.click()
        element.click()
      })
    await expectDirectoryRows(page, [...p1.body.entries, ...p2.body.entries])
    expect(req.pages).toHaveLength(2)
    await expect.poll(() => req.responses.length).toBe(2)
    const uiSecondToken = req.responses[1].next_page_token
    expect(uiSecondToken).toMatch(/^dhp1:/)
    expect(uiSecondToken).not.toBe(uiFirstToken)
    const second = req.pages[1]
    expect([...second.searchParams.keys()].sort()).toEqual(['page_token'])
    expect(second.searchParams.get('page_token')).toBe(uiFirstToken)
    expect(second.searchParams.get('snapshot_id')).toBeNull()
    expect(second.searchParams.get('path')).toBeNull()
    expect(second.searchParams.get('page_size')).toBeNull()
    await expect(page.locator('.directory-history-range')).toContainText(
      'Entries 40 (2 pages)',
    )
    await expect(page.locator('.directory-history-body')).toHaveAttribute(
      'data-pages-loaded',
      '2',
    )
    await expect(page.locator('.directory-history-more')).toBeVisible()
    expect(await page.locator('.directory-history-panel').innerText()).not.toContain(
      uiSecondToken!,
    )
    expect(page.url()).toBe(beforeUrl)

    await page.locator('.directory-history-more').focus()
    await page.keyboard.press('Enter')
    await expectDirectoryRows(page, allEntries)
    expect(req.pages).toHaveLength(3)
    await expect.poll(() => req.responses.length).toBe(3)
    const third = req.pages[2]
    expect([...third.searchParams.keys()].sort()).toEqual(['page_token'])
    expect(third.searchParams.get('page_token')).toBe(uiSecondToken)
    await expect(page.locator('.directory-history-more')).toHaveCount(0)
    await expect(page.locator('.directory-history-complete')).toBeVisible()
    await expect(page.locator('.directory-history-complete')).toContainText(
      'Complete',
    )
    await expect(page.locator('.directory-history-complete')).toContainText(
      '45 entries across 3 pages',
    )
    await expect(page.locator('.directory-history-partial')).toHaveCount(0)
    await expect(page.locator('.directory-history-terminal-partial')).toHaveCount(0)
    await expect(page.locator('.directory-history-body')).toHaveAttribute(
      'data-complete',
      'true',
    )
    await expect(page.locator('.directory-history-body')).toHaveAttribute(
      'data-has-next',
      'false',
    )
    await expect(page.locator('.directory-history-body')).toHaveAttribute(
      'data-range-exhausted',
      'true',
    )
    await expect(page.locator('.directory-history-body')).toHaveAttribute(
      'data-pages-loaded',
      '3',
    )
    const terminalFocus = await page.evaluate(() => {
      const active = document.activeElement as HTMLElement | null
      return {
        isBody: active === document.body,
        inPanel: active?.closest('.directory-history-panel') != null,
        className: active?.className ?? '',
      }
    })
    expect(terminalFocus.isBody).toBe(false)
    expect(terminalFocus.inPanel).toBe(true)
    expect(terminalFocus.className).toContain('directory-history-status')
    const finalText = await page.locator('.directory-history-panel').innerText()
    expect(finalText).not.toContain(uiFirstToken!)
    expect(finalText).not.toContain(uiSecondToken!)
    expect(page.url()).toBe(beforeUrl)
    expect(await page.evaluate(() => JSON.stringify(history.state))).not.toContain(
      uiFirstToken!,
    )
    expect(await page.evaluate(() => JSON.stringify(history.state))).not.toContain(
      uiSecondToken!,
    )
    await page.locator('.directory-history-close').click()
    await expect(page.locator('.directory-history-panel')).toHaveCount(0)
    await expect(page.locator('.directory-history-open')).toBeFocused()
    await expect(page.locator('.dir-row').first()).toBeVisible()
    expect(page.url()).toBe(beforeUrl)

    const pagesBeforeRoot = req.pages.length
    await page.goto(`${serverA!.url}/?dir=%2F`)
    await expect(page.locator('.dir-row').first()).toBeVisible()
    await expect(page.locator('.directory-history-open')).toHaveCount(0)
    await page.waitForTimeout(200)
    expect(req.pages).toHaveLength(pagesBeforeRoot)
    expect(req.legacy).toHaveLength(0)
  })

  test('two generations keep pages pins isolated, unavailable old pins stay zero-request and disabled pages keep #94 one-shot history', async ({
    page,
  }) => {
    expect(serverB).toBeDefined()
    expect(legacyServer).toBeDefined()
    const req = recordDirectoryHistoryRequests(page)

    const b1 = await directoryPageHttp(serverB!.url, genB, TARGET)
    expect(b1.status).toBe(200)
    expect(b1.body.snapshot_id).toBe(genB)
    expect(b1.body.entries).toHaveLength(20)
    expect(b1.body.entries[0].commit).toBe(commitGenB)
    expect(b1.body.entries[0].subject).toBe('generation B target commit')

    const rawAlias = `${TARGET}/`
    await page.goto(`${serverB!.url}/?dir=${encodeURIComponent(rawAlias)}`)
    await expect(page.locator('.dir-row').first()).toBeVisible()
    await expect(page.locator('.directory-history-open')).toBeVisible()
    const aliasUrl = page.url()
    expect(new URL(aliasUrl).searchParams.get('dir')).toBe(rawAlias)
    await page.locator('.directory-history-open').click()
    await expectDirectoryRows(page, b1.body.entries)
    await expect(page.locator('.directory-history-body')).toHaveAttribute(
      'data-pages-loaded',
      '1',
    )
    await expect(page.locator('.directory-history-more')).toBeVisible()
    expect(req.pages).toHaveLength(1)
    expect([...req.pages[0].searchParams.keys()].sort()).toEqual([
      'path',
      'snapshot_id',
    ])
    expect(req.pages[0].searchParams.get('snapshot_id')).toBe(genB)
    expect(req.pages[0].searchParams.get('path')).toBe(TARGET)
    expect(req.legacy).toHaveLength(0)
    expect(page.url()).toBe(aliasUrl)
    await page.locator('.directory-history-close').click()
    await expect(page.locator('.directory-history-open')).toBeFocused()

    // A pinned old-generation URL on server B shows explicit unavailable,
    // no new-generation directory history and zero history/pages requests.
    const beforeUnavailablePages = req.pages.length
    const beforeUnavailableLegacy = req.legacy.length
    await page.goto(
      `${serverB!.url}/?dir=${encodeURIComponent(TARGET)}&snapshot_id=${genA}`,
    )
    await expect(page.locator('.snapshot-unavailable')).toBeVisible()
    await expect(page.locator('.snapshot-unavailable')).toContainText(
      `Pinned snapshot ${genA} is unavailable`,
    )
    await expect(page.locator('.directory-history-open')).toHaveCount(0)
    await expect(page.locator('.directory-history-panel')).toHaveCount(0)
    await page.waitForTimeout(300)
    expect(req.pages).toHaveLength(beforeUnavailablePages)
    expect(req.legacy).toHaveLength(beforeUnavailableLegacy)
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)

    // Pages-disabled server advertises feature=false and keeps #94 one-shot.
    const capsResponse = await fetch(`${legacyServer!.url}/api/v1/capabilities`)
    const caps = (await capsResponse.json()) as {
      features?: { directory_history?: boolean; directory_history_pages?: boolean }
    }
    expect(caps.features?.directory_history).toBe(true)
    expect(caps.features?.directory_history_pages).toBe(false)
    const legacyResponse = await fetch(
      `${legacyServer!.url}/api/v1/directory/history?snapshot_id=${encodeURIComponent(genA)}&path=legacy`,
    )
    const legacyBody =
      (await legacyResponse.json()) as DirectoryHistoryLegacyPayload
    expect(legacyResponse.status).toBe(200)
    expect(legacyBody.entries).toHaveLength(2)
    const beforeLegacyPages = req.pages.length
    const beforeLegacyLegacy = req.legacy.length
    await page.goto(`${legacyServer!.url}/?dir=legacy`)
    await expect(page.locator('.dir-row').first()).toBeVisible()
    await expect(page.locator('.directory-history-open')).toBeVisible()
    await page.locator('.directory-history-open').click()
    await expectDirectoryRows(page, legacyBody.entries)
    expect(req.pages).toHaveLength(beforeLegacyPages)
    expect(req.legacy).toHaveLength(beforeLegacyLegacy + 1)
    const legacySent = req.legacy.at(-1)!
    expect([...legacySent.searchParams.keys()].sort()).toEqual([
      'path',
      'snapshot_id',
    ])
    expect(legacySent.searchParams.get('snapshot_id')).toBe(genA)
    expect(legacySent.searchParams.get('path')).toBe('legacy')
    await expect(page.locator('.directory-history-more')).toHaveCount(0)
    await expect(page.locator('.directory-history-reload')).toHaveCount(0)
    await expect(page.locator('.directory-history-panel .search-more')).toHaveCount(0)
    await page.locator('.directory-history-close').click()
    await expect(page.locator('.directory-history-open')).toBeFocused()
  })
})
