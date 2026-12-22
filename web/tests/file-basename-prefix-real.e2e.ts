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
  git(repo, ['config', 'user.name', 'Basename Prefix UI Tester'])
  git(repo, ['config', 'user.email', 'basename-prefix-ui@example.test'])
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
interface BasenamePrefixResponse {
  snapshot_id: string
  prefix: string
  limit: number
  files: FileHit[]
  truncated: boolean
}
interface BasenameResponse {
  snapshot_id: string
  basename: string
  limit: number
  files: FileHit[]
  truncated: boolean
}

async function prefixHttp(
  serverUrl: string,
  snapshot: string,
  prefix: string,
): Promise<{ status: number; body: BasenamePrefixResponse }> {
  const response = await fetch(
    `${serverUrl}/api/v1/files/basename-prefix?snapshot_id=${encodeURIComponent(snapshot)}&prefix=${encodeURIComponent(prefix)}`,
  )
  return {
    status: response.status,
    body: (await response.json()) as BasenamePrefixResponse,
  }
}

async function exactHttp(
  serverUrl: string,
  snapshot: string,
  basename: string,
): Promise<{ status: number; body: BasenameResponse }> {
  const response = await fetch(
    `${serverUrl}/api/v1/files/basename?snapshot_id=${encodeURIComponent(snapshot)}&basename=${encodeURIComponent(basename)}`,
  )
  return { status: response.status, body: (await response.json()) as BasenameResponse }
}

async function expectPrefixRowsMatchBaseline(
  page: Page,
  baseline: BasenamePrefixResponse,
) {
  await expect(page.locator('.basename-prefix-hit')).toHaveCount(baseline.files.length)
  await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
    baseline.files.map((file) => file.path),
  )
  await expect(page.locator('.basename-prefix-hit .ln')).toHaveText(
    baseline.files.map((file) => file.lang ?? 'file'),
  )
  await expect(page.locator('.meta')).toContainText(
    `Filename prefix · ${baseline.files.length} files`,
  )
  await expect(page.locator('.meta')).toContainText(baseline.snapshot_id)
  if (baseline.truncated) {
    await expect(page.locator('.basename-prefix-truncated')).toBeVisible()
    await expect(page.locator('.basename-prefix-truncated')).toContainText(
      `showing the first ${baseline.limit}`,
    )
    await expect(page.locator('.basename-prefix-truncated')).toContainText('no Load more')
  } else {
    await expect(page.locator('.basename-prefix-truncated')).toHaveCount(0)
  }
  await expect(page.locator('.search-more')).toHaveCount(0)
}

function prefixRequests(page: Page): URL[] {
  const urls: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.endsWith('/api/v1/files/basename-prefix')) {
      urls.push(url)
    }
  })
  return urls
}

function prefixPaths(body: BasenamePrefixResponse): string[] {
  return body.files.map((file) => file.path)
}

test.describe.serial('real-server filename prefix search', () => {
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
    tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-file-basename-prefix-real-'))
    repo = path.join(tempRoot, 'repo')
    index = path.join(tempRoot, 'index')
    initRepo(repo)
    for (const [path, content] of [
      ['a/dup.c', 'int dup_a;\n'],
      ['b/dup.c', 'int dup_b;\n'],
      ['z/deep/dup.c', 'int dup_z;\n'],
      ['a/dup_extra.c', 'int dup_extra;\n'],
      ['case/Case.c', 'int case_upper;\n'],
      ['case2/case.c', 'int case_lower;\n'],
      ['case3/caseExtra.c', 'int case_extra;\n'],
      ['a/File.c', 'int file_a;\n'],
      ['b/file.c', 'int file_b;\n'],
      ['u1/café.c', 'int nfc;\n'],
      ['u2/cafe\u0301.c', 'int nfd;\n'],
      ['sp/space name.c', 'int space_name;\n'],
      ['sp2/spaceX.c', 'int space_x;\n'],
      ['zh/中文 文件.c', 'int zh;\n'],
      ['lit/100%_literal.c', 'int pct;\n'],
      ['lit/double%25.c', 'int double_pct;\n'],
      ['lit/double%.c', 'int single_pct;\n'],
      ['lit/a_b.c', 'int under;\n'],
      ['lit/axb.c', 'int axb;\n'],
      ['lit/starX.c', 'int star_x;\n'],
      ['lit/a+b.c', 'int plus;\n'],
      ['lit/a b.c', 'int space_plus;\n'],
      ['srcdir/child.c', 'int child;\n'],
      ['other/srcdir_file.c', 'int srcdir_file;\n'],
      ['old/rename_me.c', 'int rename_old;\n'],
      ['old/remove_me.c', 'int remove_old;\n'],
      ['root.c', 'int root;\n'],
      ['src/needle.c', 'int needle(void) { return 7; }\n'],
    ]) {
      write(repo, path, content)
    }
    for (let i = 0; i < 20; i += 1) {
      write(repo, `k20/${String(i).padStart(2, '0')}/k20.c`, `int k20_${i};\n`)
    }
    for (let i = 0; i < 21; i += 1) {
      write(repo, `k21/${String(i).padStart(2, '0')}/k21.c`, `int k21_${i};\n`)
    }
    commitAll(repo, 'generation A')
    runChecked(binary, ['index', repo, '-o', index])
    genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

    // Generation B: rename/remove/add duplicates.
    fs.mkdirSync(path.join(repo, 'new'), { recursive: true })
    fs.mkdirSync(path.join(repo, 'aa'), { recursive: true })
    fs.renameSync(
      path.join(repo, 'old/rename_me.c'),
      path.join(repo, 'new/renamed.c'),
    )
    fs.renameSync(path.join(repo, 'a/dup.c'), path.join(repo, 'aa/dup.c'))
    fs.rmSync(path.join(repo, 'old/remove_me.c'))
    write(repo, 'new/dup.c', 'int dup_new;\n')
    commitAll(repo, 'generation B rename/add/remove')
    runChecked(binary, ['index', repo, '-o', index])
    genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
    expect(genB).not.toBe(genA)

    // Dirty worktree after both fixed snapshots: never visible through A/B.
    write(repo, 'a/rename_me.c', 'int dirty_old;\n')
    write(repo, 'dirty/dup_dirty.c', 'int dirty_dup;\n')

    serverA = await startServer(binary, index, repo, genA, staticDir)
    serverB = await startServer(binary, index, repo, genB, staticDir)
  })

  test.afterAll(async () => {
    await stopServer(serverA?.child)
    await stopServer(serverB?.child)
    if (tempRoot) fs.rmSync(tempRoot, { recursive: true, force: true })
  })

  test('direct link, literal prefix forms, K boundaries, truncation and keyboard/Back match #90 HTTP baseline', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    const dup = await prefixHttp(serverA!.url, genA, 'dup')
    expect(dup.status).toBe(200)
    expect(prefixPaths(dup.body)).toEqual([
      'a/dup.c',
      'b/dup.c',
      'z/deep/dup.c',
      'a/dup_extra.c',
    ])
    const requests = prefixRequests(page)
    await page.goto(`${serverA!.url}/?q=dup&mode=basename-prefix`)
    await expect(page.locator('#search')).toHaveValue('dup')
    await expect(page.locator('#search-mode')).toHaveValue('basename-prefix')
    await expect(page.locator('#search-mode-basename-prefix')).toBeEnabled()
    await expectPrefixRowsMatchBaseline(page, dup.body)
    expect(new URL(page.url()).searchParams.get('mode')).toBe('basename-prefix')
    expect(new URL(page.url()).searchParams.get('q')).toBe('dup')
    expect(requests).toHaveLength(1)
    expect([...requests[0].searchParams.keys()].sort()).toEqual([
      'prefix',
      'snapshot_id',
    ])
    expect(requests[0].searchParams.get('snapshot_id')).toBe(genA)
    expect(requests[0].searchParams.get('prefix')).toBe('dup')
    expect(requests[0].searchParams.get('limit')).toBeNull()
    expect(requests[0].searchParams.get('basename')).toBeNull()
    expect(requests[0].toString()).toContain('prefix=dup')

    for (const [prefix, expectedPaths] of [
      ['d', null],
      ['Case', ['case/Case.c']],
      ['case', ['case2/case.c', 'case3/caseExtra.c']],
      ['File', ['a/File.c']],
      ['file', ['b/file.c']],
      ['caf', ['u2/cafe\u0301.c', 'u1/café.c']],
      ['café', ['u1/café.c']],
      ['cafe\u0301', ['u2/cafe\u0301.c']],
      ['中文', ['zh/中文 文件.c']],
      ['中文 ', ['zh/中文 文件.c']],
      ['space ', ['sp/space name.c']],
      ['space', ['sp/space name.c', 'sp2/spaceX.c']],
      ['100%_', ['lit/100%_literal.c']],
      ['double%25', ['lit/double%25.c']],
      ['double%', ['lit/double%.c', 'lit/double%25.c']],
      ['a_b', ['lit/a_b.c']],
      ['a+b', ['lit/a+b.c']],
      ['a b', ['lit/a b.c']],
      ['star*', []],
      ['star', ['lit/starX.c']],
      ['srcdir', ['other/srcdir_file.c']],
      ['missing', []],
      ['k20', null],
      ['k21', null],
    ] as const) {
      const baseline = await prefixHttp(serverA!.url, genA, prefix)
      expect(baseline.status).toBe(200)
      await page.locator('#search').fill(prefix)
      await page.locator('#search').press('Enter')
      await expectPrefixRowsMatchBaseline(page, baseline.body)
      if (expectedPaths !== null) {
        expect(prefixPaths(baseline.body)).toEqual(expectedPaths)
      }
      expect(requests.at(-1)!.searchParams.get('prefix')).toBe(prefix)
      expect(requests.at(-1)!.searchParams.has('limit')).toBe(false)
      if (prefix === 'd') {
        expect(prefixPaths(baseline.body).every((p) => p.split('/').pop()!.startsWith('d'))).toBe(true)
        expect(prefixPaths(baseline.body)).toContain('lit/double%.c')
        expect(prefixPaths(baseline.body)).toContain('lit/double%25.c')
      }
      if (prefix === '100%_') {
        expect(requests.at(-1)!.toString()).toContain('prefix=100%25_')
      }
      if (prefix === 'double%25') {
        expect(requests.at(-1)!.toString()).toContain('prefix=double%2525')
      }
      if (prefix === 'a+b') {
        expect(requests.at(-1)!.toString()).toContain('prefix=a%2Bb')
      }
      if (prefix === 'a b') {
        expect(requests.at(-1)!.toString()).toContain('prefix=a%20b')
      }
      if (prefix === 'star*') {
        // encodeURIComponent leaves `*` literal; the server still treats it as
        // an ordinary character, not a wildcard.
        expect(requests.at(-1)!.toString()).toContain('prefix=star*')
      }
      if (prefix === 'k20') {
        expect(baseline.body.files).toHaveLength(20)
        expect(baseline.body.truncated).toBe(false)
      }
      if (prefix === 'k21') {
        expect(baseline.body.files).toHaveLength(20)
        expect(baseline.body.truncated).toBe(true)
      }
    }
    const k21 = await prefixHttp(serverA!.url, genA, 'k21')
    await page.locator('#search').fill('k21')
    await page.locator('#search').press('Enter')
    await expectPrefixRowsMatchBaseline(page, k21.body)

    const leading = await prefixHttp(serverA!.url, genA, ' space name.c')
    expect(leading.body.files).toEqual([])
    await page.locator('#search').fill(' space name.c')
    await page.locator('#search').press('Enter')
    await expectPrefixRowsMatchBaseline(page, leading.body)
    await expect(page.locator('.basename-prefix-empty')).toContainText(
      'No files with this filename prefix.',
    )
    await expect(page.locator('#search')).toHaveValue(' space name.c')
    expect(new URL(page.url()).searchParams.get('q')).toBe(' space name.c')

    // ArrowDown -> first row, Tab -> second row, Enter opens exactly that row.
    const fileRequests: URL[] = []
    page.on('request', (request) => {
      const url = new URL(request.url())
      if (url.pathname === '/api/v1/file') fileRequests.push(url)
    })
    await page.locator('#search').fill('dup')
    await page.locator('#search').press('Enter')
    await expectPrefixRowsMatchBaseline(page, dup.body)
    await page.locator('#search').focus()
    await page.keyboard.press('ArrowDown')
    await expect(page.locator('.basename-prefix-hit').nth(0)).toBeFocused()
    await page.keyboard.press('Tab')
    await expect(page.locator('.basename-prefix-hit').nth(1)).toBeFocused()
    await page.keyboard.press('Enter')
    await expect(page.locator('#filebar')).toContainText('b/dup.c')
    await expect(page.locator('#editor')).toBeVisible()
    expect(
      fileRequests.some(
        (url) =>
          url.searchParams.get('path') === 'b/dup.c' &&
          url.searchParams.get('snapshot_id') === genA,
      ),
    ).toBe(true)

    await page.goBack()
    await expectPrefixRowsMatchBaseline(page, dup.body)
    await expect(page.locator('#search')).toHaveValue('dup')
    await expect(page.locator('#search-mode')).toHaveValue('basename-prefix')
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)
    await page.locator('.basename-prefix-hit').first().click()
    await expect(page.locator('#filebar')).toContainText('a/dup.c')
    expect(
      fileRequests.some(
        (url) =>
          url.searchParams.get('path') === 'a/dup.c' &&
          url.searchParams.get('snapshot_id') === genA,
      ),
    ).toBe(true)
  })

  test('two fixed Git pins stay isolated and old pinned links plus existing modes remain correct', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    expect(serverB).toBeDefined()
    const httpA = await prefixHttp(serverA!.url, genA, 'dup')
    const httpB = await prefixHttp(serverB!.url, genB, 'dup')
    expect(prefixPaths(httpA.body)).toEqual([
      'a/dup.c',
      'b/dup.c',
      'z/deep/dup.c',
      'a/dup_extra.c',
    ])
    expect(prefixPaths(httpB.body)).toEqual([
      'aa/dup.c',
      'b/dup.c',
      'new/dup.c',
      'z/deep/dup.c',
      'a/dup_extra.c',
    ])
    await page.goto(`${serverA!.url}/?q=dup&mode=basename-prefix`)
    await expectPrefixRowsMatchBaseline(page, httpA.body)
    await page.goto(`${serverB!.url}/?q=dup&mode=basename-prefix`)
    await expectPrefixRowsMatchBaseline(page, httpB.body)

    const renameA = await prefixHttp(serverA!.url, genA, 'rename')
    const renameB = await prefixHttp(serverB!.url, genB, 'rename')
    expect(prefixPaths(renameA.body)).toEqual(['old/rename_me.c'])
    expect(prefixPaths(renameB.body)).toEqual(['new/renamed.c'])
    await page.goto(`${serverA!.url}/?q=rename&mode=basename-prefix`)
    await expectPrefixRowsMatchBaseline(page, renameA.body)
    await page.goto(`${serverB!.url}/?q=rename&mode=basename-prefix`)
    await expectPrefixRowsMatchBaseline(page, renameB.body)
    const dirty = await prefixHttp(serverB!.url, genB, 'dup_dirty')
    expect(dirty.body.files).toEqual([])

    // Reopening a pinned old-generation link on the newer server must show
    // pinned unavailable with zero prefix requests and no B rows.
    const requests = prefixRequests(page)
    const before = requests.length
    await page.goto(
      `${serverB!.url}/?q=dup&mode=basename-prefix&snapshot_id=${genA}`,
    )
    await expect(page.locator('.snapshot-unavailable')).toBeVisible()
    await expect(page.locator('.snapshot-unavailable')).toContainText(
      `Pinned snapshot ${genA} is unavailable`,
    )
    await expect(page.locator('.snapshot-unavailable')).toContainText(genB)
    await expect(page.locator('.snapshot-unavailable')).toContainText(
      'No fallback to the current snapshot',
    )
    await expect(page.locator('.basename-prefix-hit')).toHaveCount(0)
    await page.waitForTimeout(150)
    expect(requests).toHaveLength(before)
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)

    // Existing #88 exact-basename mode still works on the real server.
    const exactBaseline = await exactHttp(serverB!.url, genB, 'dup.c')
    expect(exactBaseline.status).toBe(200)
    expect(exactBaseline.body.files.length).toBeGreaterThan(0)
    await page.goto(`${serverB!.url}/`)
    await expect(page.locator('#stats')).toContainText('files')
    await expect(page.locator('#search-mode-basename')).toBeEnabled()
    await expect(page.locator('#search-mode-basename-prefix')).toBeEnabled()
    await page.selectOption('#search-mode', 'basename')
    await page.locator('#search').fill('dup.c')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.basename-hit')).toHaveCount(
      exactBaseline.body.files.length,
    )
    await expect(page.locator('.basename-hit .tx')).toHaveText(
      exactBaseline.body.files.map((file) => file.path),
    )
    await expect(page.locator('.basename-prefix-hit')).toHaveCount(0)
  })

  test('pinned prefix search keeps captured pin in URL/history and Back/reopen on B rejects without exact requests', async ({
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
    const requests = prefixRequests(page)
    let pinnedSearchUrl = ''
    try {
      await page.goto(
        `${localA.url}/?q=rename&mode=basename-prefix&snapshot_id=${genA}`,
      )
      const baseA = await prefixHttp(localA.url, genA, 'rename')
      await expectPrefixRowsMatchBaseline(page, baseA.body)
      await page.locator('#search').fill('dup')
      await page.locator('#search').press('Enter')
      const baseDup = await prefixHttp(localA.url, genA, 'dup')
      await expectPrefixRowsMatchBaseline(page, baseDup.body)
      let url = new URL(page.url())
      expect(url.searchParams.get('q')).toBe('dup')
      expect(url.searchParams.get('mode')).toBe('basename-prefix')
      expect(url.searchParams.get('snapshot_id')).toBe(genA)
      pinnedSearchUrl = page.url()
      expect(
        requests.every(
          (request) => request.searchParams.get('snapshot_id') === genA,
        ),
      ).toBe(true)

      await page.goBack()
      await expectPrefixRowsMatchBaseline(page, baseA.body)
      await expect(page.locator('#search')).toHaveValue('rename')
      url = new URL(page.url())
      expect(url.searchParams.get('mode')).toBe('basename-prefix')
      expect(url.searchParams.get('snapshot_id')).toBe(genA)
      await page.goForward()
      await expectPrefixRowsMatchBaseline(page, baseDup.body)
      url = new URL(page.url())
      expect(url.searchParams.get('q')).toBe('dup')
      expect(url.searchParams.get('snapshot_id')).toBe(genA)

      await page.locator('.basename-prefix-hit').first().click()
      await expect(page.locator('#filebar')).toContainText('a/dup.c')
      expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)
      await page.goBack()
      await expectPrefixRowsMatchBaseline(page, baseDup.body)
      await expect(page.locator('#search')).toHaveValue('dup')
      url = new URL(page.url())
      expect(url.searchParams.get('mode')).toBe('basename-prefix')
      expect(url.searchParams.get('snapshot_id')).toBe(genA)

      await page.locator('.basename-prefix-hit').first().click()
      await expect(page.locator('#filebar')).toContainText('a/dup.c')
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
      const beforeSwap = requests.length
      await page.reload()
      await expect(page.locator('.snapshot-unavailable')).toBeVisible()
      await expect(page.locator('.snapshot-unavailable')).toContainText(
        `Pinned snapshot ${genA} is unavailable`,
      )
      await expect(page.locator('.snapshot-unavailable')).toContainText(genB)
      expect(requests).toHaveLength(beforeSwap)
      await page.goBack()
      await expect(page.locator('.snapshot-unavailable')).toBeVisible()
      await expect(page.locator('.basename-prefix-hit')).toHaveCount(0)
      await page.waitForTimeout(150)
      expect(requests).toHaveLength(beforeSwap)
      const backUrl = new URL(page.url())
      expect(backUrl.searchParams.get('q')).toBe('dup')
      expect(backUrl.searchParams.get('mode')).toBe('basename-prefix')
      expect(backUrl.searchParams.get('snapshot_id')).toBe(genA)

      await page.goto(pinnedSearchUrl)
      await expect(page.locator('.snapshot-unavailable')).toBeVisible()
      await expect(page.locator('.snapshot-unavailable')).toContainText(
        `Pinned snapshot ${genA} is unavailable`,
      )
      await expect(page.locator('.basename-prefix-hit')).toHaveCount(0)
      await page.waitForTimeout(150)
      expect(requests).toHaveLength(beforeSwap)
      expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)
    } finally {
      await stopServer(localB.child)
    }
  })

  test('capability-disabled filename prefix deep link shows unavailable without requests or fallback', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    await page.route('**/api/v1/capabilities**', async (route) => {
      const response = await route.fetch()
      const body = (await response.json()) as {
        features?: Record<string, unknown>
      }
      if (body.features) delete body.features.file_basename_prefix_top_k
      await route.fulfill({ response, json: body })
    })
    const requests: string[] = []
    page.on('request', (request) => {
      const pathname = new URL(request.url()).pathname
      if (
        pathname.endsWith('/api/v1/files/basename-prefix') ||
        pathname.endsWith('/api/v1/files/basename') ||
        pathname.endsWith('/api/v1/files') ||
        pathname.endsWith('/api/v1/search')
      ) {
        requests.push(pathname)
      }
    })
    await page.goto(
      `${serverA!.url}/?q=dup&mode=basename-prefix`,
    )
    const unavailable = page.locator('.basename-prefix-unavailable')
    await expect(unavailable).toBeVisible()
    await expect(unavailable).toContainText(
      'Filename prefix search is unavailable on this server.',
    )
    await expect(unavailable).toContainText('features.file_basename_prefix_top_k')
    await expect(unavailable).toContainText('no fallback')
    await expect(page.locator('.basename-prefix-hit')).toHaveCount(0)
    await expect(page.locator('#search')).toHaveValue('dup')
    expect(
      await page.locator('#search-mode-basename-prefix').evaluate((el: HTMLOptionElement) => ({
        disabled: el.disabled,
        hidden: el.hidden,
      })),
    ).toEqual({ disabled: true, hidden: true })
    await expect(page.locator('#search-mode-basename')).toBeEnabled()
    expect(requests).toEqual([])
    expect(new URL(page.url()).searchParams.get('mode')).toBe('basename-prefix')
  })

  test('delayed old prefix responses cannot overwrite newer query, exact mode, file mode or opened file', async ({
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
    await page.route('**/api/v1/files/basename-prefix**', async (route) => {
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
    const dup = await prefixHttp(serverA!.url, genA, 'dup')
    const exact = await exactHttp(serverA!.url, genA, 'dup.c')
    await page.goto(`${serverA!.url}/`)
    await expect(page.locator('#stats')).toContainText('files')
    await expect(page.locator('#search-mode-basename-prefix')).toBeEnabled()
    await page.selectOption('#search-mode', 'basename-prefix')

    // 1) Old prefix query cannot overwrite newer prefix query.
    let started = armHold()
    await page.locator('#search').fill('slow-query')
    await page.locator('#search').press('Enter')
    await started
    await page.locator('#search').fill('dup')
    await page.locator('#search').press('Enter')
    await expectPrefixRowsMatchBaseline(page, dup.body)
    releaseHold()
    await page.waitForTimeout(150)
    await expectPrefixRowsMatchBaseline(page, dup.body)
    expect(new URL(page.url()).searchParams.get('q')).toBe('dup')

    // 2) Old prefix response cannot overwrite switching to Exact filename.
    started = armHold()
    await page.locator('#search').fill('slow-mode')
    await page.locator('#search').press('Enter')
    await started
    await page.selectOption('#search-mode', 'basename')
    await page.locator('#search').fill('dup.c')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.basename-hit')).toHaveCount(exact.body.files.length)
    await expect(page.locator('.basename-hit .tx')).toHaveText(
      exact.body.files.map((file) => file.path),
    )
    releaseHold()
    await page.waitForTimeout(150)
    await expect(page.locator('.basename-hit')).toHaveCount(exact.body.files.length)
    await expect(page.locator('.basename-prefix-hit')).toHaveCount(0)
    expect(new URL(page.url()).searchParams.get('mode')).toBe('basename')

    // 3) Old prefix response cannot overwrite switching to File path.
    await page.selectOption('#search-mode', 'basename-prefix')
    await page.locator('#search').fill('warm-prefix')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.basename-prefix-hit')).toHaveCount(0)
    started = armHold()
    await page.locator('#search').fill('slow-file-mode')
    await page.locator('#search').press('Enter')
    await started
    await page.selectOption('#search-mode', 'file')
    await page.locator('#search').fill('needle')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.file-hit')).toContainText('src/needle.c')
    releaseHold()
    await page.waitForTimeout(150)
    await expect(page.locator('.file-hit')).toContainText('src/needle.c')
    await expect(page.locator('.basename-prefix-hit')).toHaveCount(0)
    expect(new URL(page.url()).searchParams.get('mode')).toBe('file')

    // 4) Old prefix response cannot overwrite opening a file from the tree.
    await page.selectOption('#search-mode', 'basename-prefix')
    await page.locator('#search').fill('needle')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.basename-prefix-hit')).toHaveCount(1)
    started = armHold()
    await page.locator('#search').fill('slow-file-open')
    await page.locator('#search').press('Enter')
    await started
    await page.locator('.tree-dir').filter({ hasText: /^src$/ }).click()
    await page.locator('.tree-file', { hasText: 'needle.c' }).click()
    await expect(page.locator('#filebar')).toContainText('needle.c')
    await expect(page.locator('#editor')).toBeVisible()
    releaseHold()
    await page.waitForTimeout(150)
    await expect(page.locator('#filebar')).toContainText('needle.c')
    await expect(page.locator('#editor')).toBeVisible()
    await expect(page.locator('#results')).toBeHidden()
  })

  test('server pin change makes a still-open page request fail typed 409 without fallback', async ({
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
    try {
      await page.goto(
        `${localA.url}/?q=dup&mode=basename-prefix&snapshot_id=${genA}`,
      )
      await expect(page.locator('.basename-prefix-hit')).toHaveCount(4)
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
        const pathname = new URL(request.url()).pathname
        if (
          pathname.endsWith('/api/v1/files') ||
          pathname.endsWith('/api/v1/files/basename') ||
          pathname.endsWith('/api/v1/search')
        ) {
          fallbackRequests.push(pathname)
        }
      })
      await page.locator('#search').fill('rename')
      await page.locator('#search').press('Enter')
      const error = page.locator('.basename-prefix-error')
      await expect(error).toBeVisible()
      await expect(error).toHaveAttribute('data-http-status', '409')
      await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
      await expect(error).toContainText('Snapshot mismatch (409 snapshot_mismatch)')
      await expect(error).toContainText('No fallback to the current snapshot')
      await expect(page.locator('.basename-prefix-hit')).toHaveCount(0)
      await expect(page.locator('#stats')).toContainText('snapshot changed')
      await expect(page.locator('#stats button')).toHaveText('Reload')
      expect(fallbackRequests).toEqual([])
      const url = new URL(page.url())
      expect(url.searchParams.get('mode')).toBe('basename-prefix')
      expect(url.searchParams.get('q')).toBe('rename')
      expect(url.searchParams.get('snapshot_id')).toBe(genA)
    } finally {
      await stopServer(localB.child)
    }
  })
})
