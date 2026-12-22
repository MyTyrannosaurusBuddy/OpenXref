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
  git(repo, ['config', 'user.name', 'Prefix Suggest UI Tester'])
  git(repo, ['config', 'user.email', 'prefix-suggest-ui@example.test'])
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
interface BasenamePrefixResponse {
  snapshot_id: string
  prefix: string
  limit: number
  files: FileHit[]
  truncated: boolean
}

async function prefixHttp(
  serverUrl: string,
  snapshot: string,
  prefix: string,
  limit?: number,
): Promise<{ status: number; body: BasenamePrefixResponse }> {
  const params = new URLSearchParams({
    snapshot_id: snapshot,
    prefix,
  })
  if (limit !== undefined) params.set('limit', String(limit))
  const response = await fetch(
    `${serverUrl}/api/v1/files/basename-prefix?${params.toString()}`,
  )
  return {
    status: response.status,
    body: (await response.json()) as BasenamePrefixResponse,
  }
}

function recordPrefixRequests(page: Page) {
  const all: URL[] = []
  const suggestions: URL[] = []
  const explicit: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (!url.pathname.endsWith('/api/v1/files/basename-prefix')) return
    all.push(url)
    if (url.searchParams.get('limit') === '8') suggestions.push(url)
    else explicit.push(url)
  })
  return { all, suggestions, explicit }
}

test.describe.serial('real-server filename prefix input suggestions', () => {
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
    tempRoot = fs.mkdtempSync(
      path.join(os.tmpdir(), 'openxref-prefix-suggestions-real-'),
    )
    repo = path.join(tempRoot, 'repo')
    index = path.join(tempRoot, 'index')
    initRepo(repo)
    for (const [path, content] of [
      ['a/dup.c', 'int dup_a;\n'],
      ['b/dup.c', 'int dup_b;\n'],
      ['z/deep/dup.c', 'int dup_z;\n'],
      ['a/dup_extra.c', 'int dup_extra;\n'],
      ['old/rename_me.c', 'int rename_old;\n'],
      ['zh/中文 空格%字面.c', 'int zh;\n'],
      ['lit/100%_literal.c', 'int pct;\n'],
      ['lit/double%.c', 'int single_pct;\n'],
      ['lit/double%25.c', 'int double_pct;\n'],
      ['src/needle.c', 'int needle(void) { return 7; }\n'],
    ]) {
      write(repo, path, content)
    }
    commitAll(repo, 'generation A')
    runChecked(binary, ['index', repo, '-o', index])
    genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

    fs.mkdirSync(path.join(repo, 'aa'), { recursive: true })
    fs.mkdirSync(path.join(repo, 'new'), { recursive: true })
    fs.renameSync(path.join(repo, 'a/dup.c'), path.join(repo, 'aa/dup.c'))
    fs.renameSync(path.join(repo, 'old/rename_me.c'), path.join(repo, 'new/renamed.c'))
    write(repo, 'new/dup.c', 'int dup_new;\n')
    commitAll(repo, 'generation B rename/add')
    runChecked(binary, ['index', repo, '-o', index])
    genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
    expect(genB).not.toBe(genA)

    // Dirty worktree after both fixed snapshots must stay invisible.
    write(repo, 'dirty/dup_dirty.c', 'int dirty;\n')
    serverA = await startServer(binary, index, repo, genA, staticDir)
    serverB = await startServer(binary, index, repo, genB, staticDir)
  })

  test.afterAll(async () => {
    await stopServer(serverA?.child)
    await stopServer(serverB?.child)
    if (tempRoot) fs.rmSync(tempRoot, { recursive: true, force: true })
  })

  test('suggestions match #90 limit=8 baseline for duplicate/literal paths and preserve keyboard/click/Enter semantics', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    const req = recordPrefixRequests(page)
    const fileRequests: URL[] = []
    page.on('request', (request) => {
      const url = new URL(request.url())
      if (url.pathname === '/api/v1/file') fileRequests.push(url)
    })
    await page.goto(`${serverA!.url}/`)
    await expect(page.locator('#stats')).toContainText('files')
    await expect(page.locator('#search-mode-basename-prefix')).toBeEnabled()
    await page.selectOption('#search-mode', 'basename-prefix')
    const input = page.locator('#search')
    await input.focus()
    const rootUrl = page.url()

    const checkSuggestion = async (prefix: string) => {
      const baseline = await prefixHttp(serverA!.url, genA, prefix, 8)
      expect(baseline.status).toBe(200)
      expect(baseline.body.limit).toBe(8)
      const before = req.suggestions.length
      await input.fill(prefix)
      await expect.poll(() => req.suggestions.length).toBe(before + 1)
      await expect(page.locator('.basename-prefix-suggestion')).toHaveCount(
        baseline.body.files.length,
      )
      await expect(
        page.locator('.basename-prefix-suggestion .tx'),
      ).toHaveText(baseline.body.files.map((file) => file.path))
      const sent = req.suggestions.at(-1)!
      expect([...sent.searchParams.keys()].sort()).toEqual([
        'limit',
        'prefix',
        'snapshot_id',
      ])
      expect(sent.searchParams.get('limit')).toBe('8')
      expect(sent.searchParams.get('snapshot_id')).toBe(genA)
      expect(sent.searchParams.get('prefix')).toBe(prefix)
      expect(sent.searchParams.has('path')).toBe(false)
      expect(sent.searchParams.has('offset')).toBe(false)
      expect(sent.toString()).toContain(`prefix=${encodeURIComponent(prefix)}`)
      expect((sent.toString().match(/prefix=/g) ?? []).length).toBe(1)
      expect(page.url()).toBe(rootUrl)
      return baseline.body
    }

    const dup = await checkSuggestion('dup')
    expect(dup.files.map((file) => file.path)).toEqual([
      'a/dup.c',
      'b/dup.c',
      'z/deep/dup.c',
      'a/dup_extra.c',
    ])
    const zh = await checkSuggestion('中文 空格%')
    expect(zh.files.map((file) => file.path)).toEqual(['zh/中文 空格%字面.c'])
    const pct = await checkSuggestion('100%_')
    expect(pct.files.map((file) => file.path)).toEqual(['lit/100%_literal.c'])
    const doublePct = await checkSuggestion('double%')
    expect(doublePct.files.map((file) => file.path)).toEqual([
      'lit/double%.c',
      'lit/double%25.c',
    ])

    // Keyboard selection uses the suggestion response pin (genA) when opening.
    const baselineDup = await prefixHttp(serverA!.url, genA, 'dup', 8)
    await input.fill('dup')
    await expect(page.locator('.basename-prefix-suggestion .tx')).toHaveText(
      baselineDup.body.files.map((file) => file.path),
    )
    await input.press('ArrowDown')
    await input.press('ArrowDown')
    await input.press('Enter')
    const chosen = baselineDup.body.files[1].path
    await expect(page.locator('#filebar')).toContainText(chosen)
    await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
    expect(fileRequests.at(-1)!.searchParams.get('path')).toBe(chosen)
    expect(fileRequests.at(-1)!.searchParams.get('snapshot_id')).toBe(genA)
    expect(new URL(page.url()).searchParams.get('path')).toBe(chosen)
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)
    expect(req.explicit).toHaveLength(0)

    // Click selection also opens with the fixed response pin.
    await page.goto(`${serverA!.url}/`)
    await expect(page.locator('#stats')).toContainText('files')
    await page.selectOption('#search-mode', 'basename-prefix')
    await input.focus()
    await input.fill('dup')
    await expect(page.locator('.basename-prefix-suggestion .tx')).toHaveText(
      baselineDup.body.files.map((file) => file.path),
    )
    await page.locator('.basename-prefix-suggestion').nth(0).click()
    await expect(page.locator('#filebar')).toContainText(
      baselineDup.body.files[0].path,
    )
    expect(fileRequests.at(-1)!.searchParams.get('path')).toBe(
      baselineDup.body.files[0].path,
    )
    expect(fileRequests.at(-1)!.searchParams.get('snapshot_id')).toBe(genA)

    // Plain Enter with no active suggestion still performs #91 explicit search
    // (no limit parameter) with default K=20 and the complete #90 response.
    await page.goto(`${serverA!.url}/`)
    await expect(page.locator('#stats')).toContainText('files')
    await page.selectOption('#search-mode', 'basename-prefix')
    await input.focus()
    await input.fill('dup')
    await expect(page.locator('.basename-prefix-suggestion .tx')).toHaveText(
      baselineDup.body.files.map((file) => file.path),
    )
    const explicitBefore = req.explicit.length
    await input.press('Enter')
    const defaultDup = await prefixHttp(serverA!.url, genA, 'dup')
    await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
      defaultDup.body.files.map((file) => file.path),
    )
    await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
    expect(req.explicit).toHaveLength(explicitBefore + 1)
    const explicitReq = req.explicit.at(-1)!
    expect([...explicitReq.searchParams.keys()].sort()).toEqual([
      'prefix',
      'snapshot_id',
    ])
    expect(explicitReq.searchParams.has('limit')).toBe(false)
    const searchUrl = new URL(page.url())
    expect(searchUrl.searchParams.get('q')).toBe('dup')
    expect(searchUrl.searchParams.get('mode')).toBe('basename-prefix')
    expect(searchUrl.searchParams.get('snapshot_id')).toBe(genA)

    // Deep link submits #91 without auto suggestions; Back restores committed
    // results without opening or requesting suggestions.
    const suggestionCountBeforeDeepLink = req.suggestions.length
    await page.goto(
      `${serverA!.url}/?q=${encodeURIComponent('中文 空格%')}&mode=basename-prefix&snapshot_id=${genA}`,
    )
    await expect(page.locator('.basename-prefix-hit .tx')).toHaveText(
      'zh/中文 空格%字面.c',
    )
    await expect(page.locator('#basename-prefix-suggestions')).toBeHidden()
    expect(req.suggestions).toHaveLength(suggestionCountBeforeDeepLink)
    await page.waitForTimeout(350)
    expect(req.suggestions).toHaveLength(suggestionCountBeforeDeepLink)
  })

  test('two fixed generations keep suggestion pins isolated and unavailable pins stay zero-request', async ({
    page,
  }) => {
    expect(serverB).toBeDefined()
    const req = recordPrefixRequests(page)

    const checkOnServer = async (
      server: Server,
      snapshot: string,
      prefix: string,
      expectedPaths: string[],
    ) => {
      const baseline = await prefixHttp(server.url, snapshot, prefix, 8)
      expect(baseline.status).toBe(200)
      expect(baseline.body.files.map((file) => file.path)).toEqual(expectedPaths)
      await page.goto(`${server.url}/`)
      await expect(page.locator('#stats')).toContainText('files')
      await page.selectOption('#search-mode', 'basename-prefix')
      await page.locator('#search').focus()
      await page.locator('#search').fill(prefix)
      await expect(page.locator('.basename-prefix-suggestion .tx')).toHaveText(
        expectedPaths,
      )
      const sent = req.suggestions.at(-1)!
      expect(sent.searchParams.get('snapshot_id')).toBe(snapshot)
      expect(sent.searchParams.get('prefix')).toBe(prefix)
      expect(sent.searchParams.get('limit')).toBe('8')
    }

    await checkOnServer(serverA!, genA, 'rename', ['old/rename_me.c'])
    await checkOnServer(serverB!, genB, 'rename', ['new/renamed.c'])
    await checkOnServer(serverB!, genB, 'dup', [
      'aa/dup.c',
      'b/dup.c',
      'new/dup.c',
      'z/deep/dup.c',
      'a/dup_extra.c',
    ])
    await checkOnServer(serverA!, genA, 'dup', [
      'a/dup.c',
      'b/dup.c',
      'z/deep/dup.c',
      'a/dup_extra.c',
    ])

    // An unavailable pinned snapshot on server B must not fall back to genB
    // or send suggestion requests while the user types.
    const before = req.all.length
    await page.goto(
      `${serverB!.url}/?q=dup&mode=basename-prefix&snapshot_id=${genA}`,
    )
    await expect(page.locator('.snapshot-unavailable')).toBeVisible()
    await expect(page.locator('.basename-prefix-suggestion')).toHaveCount(0)
    await page.locator('#search').focus()
    await page.locator('#search').fill('fresh')
    await page.waitForTimeout(400)
    expect(req.all).toHaveLength(before)
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)
  })
})
