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
  git(repo, ['config', 'user.name', 'Path Prefix Suggest UI Tester'])
  git(repo, ['config', 'user.email', 'path-prefix-suggest-ui@example.test'])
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
  limit?: number,
): Promise<{ status: number; body: PathPrefixResponse }> {
  const query =
    `snapshot_id=${encodeURIComponent(snapshot)}&prefix=${encodeURIComponent(prefix)}` +
    (limit !== undefined ? `&limit=${limit}` : '')
  const response = await fetch(`${serverUrl}/api/v1/files/prefix?${query}`)
  return {
    status: response.status,
    body: (await response.json()) as PathPrefixResponse,
  }
}

function recordPathPrefixRequests(page: Page) {
  const all: URL[] = []
  const suggestions: URL[] = []
  const explicit: URL[] = []
  const continuations: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (!url.pathname.endsWith('/api/v1/files/prefix')) return
    all.push(url)
    if (url.searchParams.has('cursor')) continuations.push(url)
    else if (url.searchParams.get('limit') === '8') suggestions.push(url)
    else explicit.push(url)
  })
  return { all, suggestions, explicit, continuations }
}

test.describe.serial('real-server full path prefix input suggestions', () => {
  let tempRoot = ''
  let repo = ''
  let index = ''
  let genA = ''
  let genB = ''
  let staticDir = ''
  let binary = ''
  let serverA: Server | undefined
  let serverB: Server | undefined

  const mixPaths = [
    'mix/!+%_.c',
    'mix/a b%_+c.c',
    'mix/dup.c',
    'mix/sub/dup.c',
    'mix/z%_.c',
    'mix/~plus+%_.c',
    'mix/中文 空格+%_1.c',
    'mix/中文 空格+%_2.c',
  ]

  test.beforeAll(async () => {
    binary = binaryPath()
    staticDir = path.join(repoRoot(), 'web', 'dist')
    if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
      throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
    }
    tempRoot = fs.mkdtempSync(
      path.join(os.tmpdir(), 'openxref-path-prefix-suggestions-real-'),
    )
    repo = path.join(tempRoot, 'repo')
    index = path.join(tempRoot, 'index')
    initRepo(repo)
    for (const [path, content] of [
      ['mix/!+%_.c', 'int mix0;\n'],
      ['mix/a b%_+c.c', 'int mix1;\n'],
      ['mix/dup.c', 'int mix2;\n'],
      ['mix/sub/dup.c', 'int mix3;\n'],
      ['mix/z%_.c', 'int mix4;\n'],
      ['mix/~plus+%_.c', 'int mix5;\n'],
      ['mix/中文 空格+%_1.c', 'int mix6;\n'],
      ['mix/中文 空格+%_2.c', 'int mix7;\n'],
      ['gen/common.c', 'int common;\n'],
      ['gen/only_a.c', 'int only_a;\n'],
      ['src/needle.c', 'int needle(void) { return 7; }\n'],
    ]) {
      write(repo, path, content)
    }
    // 9 matching paths so limit=8 returns a next_cursor that suggestions must
    // ignore without ever fetching a second page.
    for (let i = 0; i < 9; i += 1) {
      write(repo, `many/p${String(i).padStart(2, '0')}.c`, `int many_${i};\n`)
    }
    commitAll(repo, 'generation A')
    runChecked(binary, ['index', repo, '-o', index])
    genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

    fs.mkdirSync(path.join(repo, 'gen'), { recursive: true })
    fs.renameSync(path.join(repo, 'gen/only_a.c'), path.join(repo, 'gen/only_b.c'))
    write(repo, 'gen/new.c', 'int new_gen;\n')
    commitAll(repo, 'generation B rename/add')
    runChecked(binary, ['index', repo, '-o', index])
    genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
    expect(genB).not.toBe(genA)

    // Dirty worktree after both fixed snapshots must stay invisible.
    write(repo, 'dirty/gen_dirty.c', 'int dirty;\n')
    serverA = await startServer(binary, index, repo, genA, staticDir)
    serverB = await startServer(binary, index, repo, genB, staticDir)
  })

  test.afterAll(async () => {
    await stopServer(serverA?.child)
    await stopServer(serverB?.child)
    if (tempRoot) fs.rmSync(tempRoot, { recursive: true, force: true })
  })

  test('path prefix suggestions match #74 limit=8 baseline for duplicate/literal paths and preserve keyboard/click/plain Enter semantics', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    const req = recordPathPrefixRequests(page)
    const fileRequests: URL[] = []
    page.on('request', (request) => {
      const url = new URL(request.url())
      if (url.pathname.endsWith('/api/v1/file')) fileRequests.push(url)
    })
    await page.goto(`${serverA!.url}/`)
    await expect(page.locator('#stats')).toContainText('files')
    await expect(page.locator('#search-mode-path-prefix')).toBeEnabled()
    await page.selectOption('#search-mode', 'path-prefix')
    const input = page.locator('#search')
    await input.focus()
    const rootUrl = page.url()

    const checkSuggestion = async (prefix: string) => {
      const baseline = await prefixHttp(serverA!.url, genA, prefix, 8)
      expect(baseline.status).toBe(200)
      const before = req.suggestions.length
      await input.fill(prefix)
      await expect.poll(() => req.suggestions.length).toBe(before + 1)
      await expect(page.locator('.path-prefix-suggestion')).toHaveCount(
        baseline.body.files.length,
      )
      await expect(
        page.locator('.path-prefix-suggestion .tx'),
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
      expect(sent.searchParams.has('cursor')).toBe(false)
      expect(sent.searchParams.has('after')).toBe(false)
      expect(sent.searchParams.has('path')).toBe(false)
      expect(sent.searchParams.has('offset')).toBe(false)
      expect(sent.toString()).toContain(`prefix=${encodeURIComponent(prefix)}`)
      expect((sent.toString().match(/prefix=/g) ?? []).length).toBe(1)
      expect(page.url()).toBe(rootUrl)
      return baseline.body
    }

    const mix = await checkSuggestion('mix/')
    expect(mix.files.map((file) => file.path)).toEqual(mixPaths)
    expect(mix.files).toHaveLength(8)
    expect(mix.next_cursor).toBeNull()
    expect(mixPaths.filter((path) => path.endsWith('/dup.c'))).toEqual([
      'mix/dup.c',
      'mix/sub/dup.c',
    ])
    expect(mixPaths.some((path) => path.includes('中文 空格+%_'))).toBe(true)
    expect(mixPaths.some((path) => path.includes('!+%_'))).toBe(true)
    await page.waitForTimeout(350)
    expect(req.suggestions).toHaveLength(1)

    const literal = await checkSuggestion('mix/中文 空格+%_')
    expect(literal.files.map((file) => file.path)).toEqual([
      'mix/中文 空格+%_1.c',
      'mix/中文 空格+%_2.c',
    ])
    const plusPct = await checkSuggestion('mix/a b%_+')
    expect(plusPct.files.map((file) => file.path)).toEqual([
      'mix/a b%_+c.c',
    ])

    // 9 matches with limit=8 has a next_cursor; suggestions show only the 8
    // items, never request a continuation and never display the cursor value.
    const many = await checkSuggestion('many/')
    expect(many.files).toHaveLength(8)
    expect(many.next_cursor).not.toBeNull()
    await expect(page.locator('.path-prefix-suggestion')).toHaveCount(8)
    const suggestionText = await page
      .locator('#path-prefix-suggestions')
      .innerText()
    expect(suggestionText).not.toContain(many.next_cursor!)
    const suggestionsAfterMany = req.suggestions.length
    await page.waitForTimeout(350)
    expect(req.suggestions).toHaveLength(suggestionsAfterMany)
    expect(req.continuations).toHaveLength(0)

    // Keyboard selection opens the chosen row with the suggestion response pin.
    const baselineMix = await prefixHttp(serverA!.url, genA, 'mix/', 8)
    await input.fill('mix/')
    await expect(page.locator('.path-prefix-suggestion .tx')).toHaveText(
      baselineMix.body.files.map((file) => file.path),
    )
    await input.press('ArrowDown')
    await input.press('ArrowDown')
    await input.press('Enter')
    const keyboardChosen = baselineMix.body.files[1].path
    await expect(page.locator('#filebar')).toContainText(keyboardChosen)
    await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
    expect(fileRequests.at(-1)!.searchParams.get('path')).toBe(keyboardChosen)
    expect(fileRequests.at(-1)!.searchParams.get('snapshot_id')).toBe(genA)
    expect(new URL(page.url()).searchParams.get('path')).toBe(keyboardChosen)
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)
    expect(req.explicit).toHaveLength(0)

    // Click selection opens with the fixed response pin.
    await page.goto(`${serverA!.url}/`)
    await expect(page.locator('#stats')).toContainText('files')
    await page.selectOption('#search-mode', 'path-prefix')
    await input.focus()
    await input.fill('mix/')
    await expect(page.locator('.path-prefix-suggestion .tx')).toHaveText(
      baselineMix.body.files.map((file) => file.path),
    )
    await page.locator('.path-prefix-suggestion').nth(0).click()
    await expect(page.locator('#filebar')).toContainText(
      baselineMix.body.files[0].path,
    )
    expect(fileRequests.at(-1)!.searchParams.get('path')).toBe(
      baselineMix.body.files[0].path,
    )
    expect(fileRequests.at(-1)!.searchParams.get('snapshot_id')).toBe(genA)
    expect(req.explicit).toHaveLength(0)

    // Plain Enter with no active suggestion still performs #98 explicit search
    // (snapshot_id + prefix only, no limit/cursor) with the 9 complete rows.
    await page.goto(`${serverA!.url}/`)
    await expect(page.locator('#stats')).toContainText('files')
    await page.selectOption('#search-mode', 'path-prefix')
    await input.focus()
    await input.fill('many/')
    await expect(page.locator('.path-prefix-suggestion')).toHaveCount(8)
    const explicitBefore = req.explicit.length
    await input.press('Enter')
    const defaultMany = await prefixHttp(serverA!.url, genA, 'many/')
    await expect(page.locator('.path-prefix-hit .tx')).toHaveText(
      defaultMany.body.files.map((file) => file.path),
    )
    await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
    expect(req.explicit).toHaveLength(explicitBefore + 1)
    const explicitReq = req.explicit.at(-1)!
    expect([...explicitReq.searchParams.keys()].sort()).toEqual([
      'prefix',
      'snapshot_id',
    ])
    expect(explicitReq.searchParams.get('prefix')).toBe('many/')
    expect(explicitReq.searchParams.get('snapshot_id')).toBe(genA)
    expect(explicitReq.searchParams.has('limit')).toBe(false)
    expect(explicitReq.searchParams.has('cursor')).toBe(false)
    const searchUrl = new URL(page.url())
    expect(searchUrl.searchParams.get('q')).toBe('many/')
    expect(searchUrl.searchParams.get('mode')).toBe('path-prefix')
    expect(searchUrl.searchParams.get('snapshot_id')).toBe(genA)

    // Deep link submits #98 without auto suggestions or auto continuation.
    const suggestionsBeforeDeep = req.suggestions.length
    await page.goto(
      `${serverA!.url}/?q=${encodeURIComponent('mix/')}&mode=path-prefix&snapshot_id=${genA}`,
    )
    await expect(page.locator('.path-prefix-hit .tx')).toHaveText(mixPaths)
    await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
    await page.waitForTimeout(400)
    expect(req.suggestions).toHaveLength(suggestionsBeforeDeep)
    expect(req.continuations).toHaveLength(0)
  })

  test('two fixed generations keep suggestion pins isolated and unavailable pins or missing capability send zero requests', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    expect(serverB).toBeDefined()
    const req = recordPathPrefixRequests(page)

    const checkOnServer = async (
      server: Server,
      snapshot: string,
      prefix: string,
      expectedPaths: string[],
    ) => {
      const baseline = await prefixHttp(server.url, snapshot, prefix, 8)
      expect(baseline.status).toBe(200)
      expect(baseline.body.files.map((file) => file.path)).toEqual(
        expectedPaths,
      )
      await page.goto(`${server.url}/`)
      await expect(page.locator('#stats')).toContainText('files')
      await page.selectOption('#search-mode', 'path-prefix')
      const input = page.locator('#search')
      await input.focus()
      await input.fill(prefix)
      await expect(page.locator('.path-prefix-suggestion .tx')).toHaveText(
        expectedPaths,
      )
      const sent = req.suggestions.at(-1)!
      expect([...sent.searchParams.keys()].sort()).toEqual([
        'limit',
        'prefix',
        'snapshot_id',
      ])
      expect(sent.searchParams.get('snapshot_id')).toBe(snapshot)
      expect(sent.searchParams.get('prefix')).toBe(prefix)
      expect(sent.searchParams.get('limit')).toBe('8')
      expect(sent.searchParams.has('cursor')).toBe(false)
      expect(page.url()).toBe(`${server.url}/`)
    }

    await checkOnServer(serverA!, genA, 'gen/', [
      'gen/common.c',
      'gen/only_a.c',
    ])
    await checkOnServer(serverB!, genB, 'gen/', [
      'gen/common.c',
      'gen/new.c',
      'gen/only_b.c',
    ])
    await checkOnServer(serverA!, genA, 'gen/', [
      'gen/common.c',
      'gen/only_a.c',
    ])
    await checkOnServer(serverB!, genB, 'gen/', [
      'gen/common.c',
      'gen/new.c',
      'gen/only_b.c',
    ])

    // An unavailable old pinned snapshot on server B makes zero suggestion
    // requests and never falls back to genB/CURRENT.
    const beforeUnavailableAll = req.all.length
    const beforeUnavailableSuggestions = req.suggestions.length
    await page.goto(
      `${serverB!.url}/?q=gen/&mode=path-prefix&snapshot_id=${genA}`,
    )
    await expect(page.locator('.snapshot-unavailable')).toBeVisible()
    await expect(page.locator('.path-prefix-suggestion')).toHaveCount(0)
    await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
    const input = page.locator('#search')
    await input.focus()
    await input.fill('gen/')
    await page.waitForTimeout(500)
    expect(req.all).toHaveLength(beforeUnavailableAll)
    expect(req.suggestions).toHaveLength(beforeUnavailableSuggestions)
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)
    await expect(page.locator('.snapshot-unavailable')).toBeVisible()

    // Capabilities without /api/v1/files/prefix hide/disable the mode and
    // deep links plus typing send zero prefix suggestion requests.
    const beforeCapability = req.all.length
    await page.route('**/api/v1/capabilities**', async (route) => {
      const response = await fetch(`${serverA!.url}/api/v1/capabilities`)
      const body = (await response.json()) as {
        endpoints?: string[]
      } & Record<string, unknown>
      body.endpoints = (body.endpoints ?? []).filter(
        (endpoint) => endpoint !== '/api/v1/files/prefix',
      )
      await route.fulfill({
        status: response.status,
        contentType: 'application/json',
        body: JSON.stringify(body),
      })
    })
    await page.goto(`${serverA!.url}/`)
    await expect(page.locator('#stats')).toContainText('files')
    expect(
      await page.locator('#search-mode-path-prefix').evaluate(
        (el: HTMLOptionElement) => ({
          disabled: el.disabled,
          hidden: el.hidden,
        }),
      ),
    ).toEqual({ disabled: true, hidden: true })
    await page.goto(
      `${serverA!.url}/?q=${encodeURIComponent('mix/')}&mode=path-prefix&snapshot_id=${genA}`,
    )
    await expect(page.locator('.path-prefix-unavailable')).toBeVisible()
    await input.focus()
    await input.fill('mix/')
    await page.waitForTimeout(500)
    expect(req.all).toHaveLength(beforeCapability)
    await expect(page.locator('#path-prefix-suggestions')).toBeHidden()
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)
    await page.unroute('**/api/v1/capabilities**')
  })
})
