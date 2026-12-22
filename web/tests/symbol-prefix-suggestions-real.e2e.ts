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
  git(repo, ['config', 'user.name', 'Symbol Prefix Suggestions Tester'])
  git(repo, ['config', 'user.email', 'symbol-prefix-suggestions-ui@example.test'])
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

interface SymbolNamePrefixEntry {
  symbol_id: number
  name: string
  scheme: string
  kind: string
  lang: string
  container: string | null
}
interface SymbolNamePrefixResponse {
  snapshot_id: string
  prefix: string
  limit: number
  entries: SymbolNamePrefixEntry[]
  truncated: boolean
}
interface SymbolLocationPosition {
  location_id: number
  path: string
  role: string
  start_byte: number
  end_byte: number
  line: number
  col: number
  end_line: number
  end_col: number
}
interface SymbolLocationResponse {
  snapshot_id: string
  symbol_id: number
  name: string
  scheme: string
  kind: string
  lang: string
  container: string | null
  status: 'located' | 'no_readable_location'
  location?: SymbolLocationPosition
}

async function prefixHttp(
  serverUrl: string,
  snapshot: string,
  prefix: string,
  limit?: number,
): Promise<{ status: number; body: SymbolNamePrefixResponse }> {
  const limitParam = limit === undefined ? '' : `&limit=${limit}`
  const response = await fetch(
    `${serverUrl}/api/v1/symbols/name-prefix?snapshot_id=${encodeURIComponent(snapshot)}&prefix=${encodeURIComponent(prefix)}${limitParam}`,
  )
  return {
    status: response.status,
    body: (await response.json()) as SymbolNamePrefixResponse,
  }
}

async function locationHttp(
  serverUrl: string,
  snapshot: string,
  symbolId: number,
): Promise<{ status: number; body: SymbolLocationResponse }> {
  const response = await fetch(
    `${serverUrl}/api/v1/symbols/location?snapshot_id=${encodeURIComponent(snapshot)}&symbol_id=${symbolId}`,
  )
  return {
    status: response.status,
    body: (await response.json()) as SymbolLocationResponse,
  }
}

function recordRequests(page: Page) {
  const prefixAll: URL[] = []
  const suggestions: URL[] = []
  const explicit: URL[] = []
  const locations: URL[] = []
  const files: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/symbols/name-prefix') {
      prefixAll.push(url)
      if (url.searchParams.get('limit') === '8') suggestions.push(url)
      else explicit.push(url)
    }
    if (pathname === '/api/v1/symbols/location') locations.push(url)
    if (pathname === '/api/v1/file') files.push(url)
  })
  return { prefixAll, suggestions, explicit, locations, files }
}

function candidateTx(entry: SymbolNamePrefixEntry): string {
  return `${entry.name} · lang ${entry.lang || '—'} · ${entry.scheme} · container ${entry.container ?? '—'}`
}

async function expectSuggestionRowsMatchBaseline(
  page: Page,
  baseline: SymbolNamePrefixResponse,
) {
  await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(
    baseline.entries.length,
  )
  expect(
    await page
      .locator('.symbol-prefix-suggestion')
      .evaluateAll((rows) =>
        rows.map((row) => row.getAttribute('data-symbol-id')),
      ),
  ).toEqual(baseline.entries.map((entry) => String(entry.symbol_id)))
  await expect(page.locator('.symbol-prefix-suggestion .tx')).toHaveText(
    baseline.entries.map(candidateTx),
  )
  await expect(page.locator('#symbol-prefix-suggestions')).toBeVisible()
}

async function selectedEditorLine1(page: Page): Promise<number> {
  return page.evaluate(() => {
    const view = (
      window as unknown as {
        __xrefView: {
          state: {
            selection: { main: { head: number } }
            doc: { lineAt: (pos: number) => { number: number } }
          }
        }
      }
    ).__xrefView
    const head = view.state.selection.main.head
    return view.state.doc.lineAt(head).number
  })
}

async function typeSharedProgressively(page: Page, prefix: string) {
  const input = page.locator('#search')
  await input.focus()
  // Emit one input event per character in one tick so the 250ms debounce sees
  // the full final prefix without timing flakiness on slow machines.
  await input.evaluate((el, value) => {
    const field = el as HTMLInputElement
    for (let index = 1; index <= value.length; index += 1) {
      const next = value.slice(0, index)
      field.value = next
      field.dispatchEvent(
        new InputEvent('input', {
          bubbles: true,
          isComposing: false,
          inputType: 'insertText',
          data: next,
        }),
      )
    }
  }, prefix)
}

test.describe.serial('real-server symbol prefix suggestions', () => {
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
    tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-symbol-prefix-suggestions-real-'))
    repo = path.join(tempRoot, 'repo')
    index = path.join(tempRoot, 'index')
    initRepo(repo)
    write(repo, 'src/dual_a.c', '// dual a\nint shared_name(void) { return 1; }\n')
    write(
      repo,
      'src/dual_b.c',
      '// dual b 1\n// dual b 2\nint shared_name(void) { return 2; }\n',
    )
    write(
      repo,
      'include/api.h',
      '/* public api */\nint api_fn(int x);\n',
    )
    write(
      repo,
      'src/api_impl.c',
      '/* impl */\nint api_fn(int x) { return x + 1; }\n',
    )
    write(
      repo,
      'src/rename_me.c',
      'int rename_me(void) { return 1; }\n',
    )
    commitAll(repo, 'generation A')
    runChecked(binary, ['index', repo, '-o', index])
    genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

    fs.mkdirSync(path.join(repo, 'src', 'moved'), { recursive: true })
    fs.renameSync(
      path.join(repo, 'src', 'dual_b.c'),
      path.join(repo, 'src', 'moved', 'dual_b_b.c'),
    )
    commitAll(repo, 'generation B move dual_b')
    runChecked(binary, ['index', repo, '-o', index])
    genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
    expect(genB).not.toBe(genA)

    write(repo, 'dirty/dirty_only.c', 'int dirty_only(void) { return 9; }\n')

    serverA = await startServer(binary, index, repo, genA, staticDir)
    serverB = await startServer(binary, index, repo, genB, staticDir)
  })

  test.afterAll(async () => {
    await stopServer(serverA?.child)
    await stopServer(serverB?.child)
    if (tempRoot) fs.rmSync(tempRoot, { recursive: true, force: true })
  })

  test('typing progressively opens bounded suggestions and both same-name IDs open their own fixed-snapshot locations', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    const baseline = await prefixHttp(serverA!.url, genA, 'shared', 8)
    expect(baseline.status).toBe(200)
    expect(baseline.body.limit).toBe(8)
    expect(baseline.body.entries).toHaveLength(2)
    expect(baseline.body.entries.map((entry) => entry.name)).toEqual([
      'shared_name',
      'shared_name',
    ])
    expect(
      new Set(baseline.body.entries.map((entry) => entry.symbol_id)).size,
    ).toBe(2)
    const baselineLocations = await Promise.all(
      baseline.body.entries.map((entry) =>
        locationHttp(serverA!.url, genA, entry.symbol_id),
      ),
    )
    expect(baselineLocations.map((item) => item.body.location?.path)).toEqual([
      'src/dual_a.c',
      'src/dual_b.c',
    ])
    expect(baselineLocations.map((item) => item.body.location?.line)).toEqual([
      2, 3,
    ])
    expect(baselineLocations.map((item) => item.body.location?.role)).toEqual([
      'definition',
      'definition',
    ])

    const observed = recordRequests(page)
    await page.goto(`${serverA!.url}/`)
    await expect(page.locator('#stats')).toContainText('files')
    await expect(page.locator('#search-mode-symbol-prefix')).toBeEnabled()
    await page.selectOption('#search-mode', 'symbol-prefix')
    const input = page.locator('#search')
    await input.focus()
    const rootUrl = page.url()
    const rootHistory = await page.evaluate(() => history.length)
    await typeSharedProgressively(page, 'shared')
    await expect.poll(() => observed.suggestions.length).toBe(1)
    await expectSuggestionRowsMatchBaseline(page, baseline.body)
    expect([...observed.suggestions[0].searchParams.keys()].sort()).toEqual([
      'limit',
      'prefix',
      'snapshot_id',
    ])
    expect(observed.suggestions[0].searchParams.get('limit')).toBe('8')
    expect(observed.suggestions[0].searchParams.get('prefix')).toBe('shared')
    expect(observed.suggestions[0].searchParams.get('snapshot_id')).toBe(genA)
    expect(observed.suggestions[0].searchParams.has('offset')).toBe(false)
    expect(observed.explicit).toHaveLength(0)
    expect(observed.locations).toHaveLength(0)
    expect(page.url()).toBe(rootUrl)
    expect(await page.evaluate(() => history.length)).toBe(rootHistory)

    // Keyboard selection of the first same-name candidate uses its original
    // snapshot_id + symbol_id for #105 and opens its own path/line/role.
    await input.press('ArrowDown')
    await expect(page.locator('.symbol-prefix-suggestion').nth(0)).toHaveClass(
      /active/,
    )
    expect(page.url()).toBe(rootUrl)
    await input.press('Enter')
    await expect(page.locator('#editor')).toBeVisible()
    await expect(page.locator('#filebar')).toContainText('src/dual_a.c')
    await expect(
      page.locator('#symbol-location-context .symbol-location-role'),
    ).toHaveText('definition')
    await expect(page.locator('#symbol-location-context')).toHaveAttribute(
      'data-symbol-id',
      String(baseline.body.entries[0].symbol_id),
    )
    await expect(page.locator('#symbol-prefix-suggestions')).toBeHidden()
    expect(observed.locations).toHaveLength(1)
    expect([...observed.locations[0].searchParams.keys()].sort()).toEqual([
      'snapshot_id',
      'symbol_id',
    ])
    expect(observed.locations[0].searchParams.get('snapshot_id')).toBe(genA)
    expect(observed.locations[0].searchParams.get('symbol_id')).toBe(
      String(baseline.body.entries[0].symbol_id),
    )
    expect(
      observed.files.some(
        (request) =>
          request.searchParams.get('path') === 'src/dual_a.c' &&
          request.searchParams.get('snapshot_id') === genA,
      ),
    ).toBe(true)
    expect(await selectedEditorLine1(page)).toBe(2)
    let url = new URL(page.url())
    expect(url.searchParams.get('path')).toBe('src/dual_a.c')
    expect(url.searchParams.get('line')).toBe('2')
    expect(url.searchParams.get('snapshot_id')).toBe(genA)

    // Back restores root; retype and click the second same-name candidate:
    // it opens its distinct path/line with one more #105 request.
    await page.goBack()
    await expect(page.locator('#welcome')).toBeVisible()
    await input.focus()
    await input.fill('shared')
    await expect.poll(() => observed.suggestions.length).toBe(2)
    await expectSuggestionRowsMatchBaseline(page, baseline.body)
    expect(observed.locations).toHaveLength(1)
    await page.locator('.symbol-prefix-suggestion').nth(1).click()
    await expect(page.locator('#editor')).toBeVisible()
    await expect(page.locator('#filebar')).toContainText('src/dual_b.c')
    await expect(
      page.locator('#symbol-location-context .symbol-location-role'),
    ).toHaveText('definition')
    await expect(page.locator('#symbol-location-context')).toHaveAttribute(
      'data-symbol-id',
      String(baseline.body.entries[1].symbol_id),
    )
    expect(observed.locations).toHaveLength(2)
    expect(observed.locations[1].searchParams.get('snapshot_id')).toBe(genA)
    expect(observed.locations[1].searchParams.get('symbol_id')).toBe(
      String(baseline.body.entries[1].symbol_id),
    )
    expect(await selectedEditorLine1(page)).toBe(3)
    url = new URL(page.url())
    expect(url.searchParams.get('path')).toBe('src/dual_b.c')
    expect(url.searchParams.get('line')).toBe('3')
    expect(url.searchParams.get('snapshot_id')).toBe(genA)
    expect(observed.explicit).toHaveLength(0)
  })

  test('real suggestions support declaration/definition roles, file-503 retry, keyboard/Tab/Esc, unavailable pins and explicit #106 fallback', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    expect(serverB).toBeDefined()
    const apiBaseline = await prefixHttp(serverA!.url, genA, 'api_fn', 8)
    expect(apiBaseline.status).toBe(200)
    expect(apiBaseline.body.entries).toHaveLength(2)
    const apiLocations = await Promise.all(
      apiBaseline.body.entries.map((entry) =>
        locationHttp(serverA!.url, genA, entry.symbol_id),
      ),
    )
    const declIndex = apiLocations.findIndex(
      (item) => item.body.location?.path === 'include/api.h',
    )
    const defIndex = apiLocations.findIndex(
      (item) => item.body.location?.path === 'src/api_impl.c',
    )
    expect(declIndex).toBeGreaterThanOrEqual(0)
    expect(defIndex).toBeGreaterThanOrEqual(0)
    expect(apiLocations[declIndex].body.location?.role).toBe('declaration')
    expect(apiLocations[defIndex].body.location?.role).toBe('definition')
    const declEntry = apiBaseline.body.entries[declIndex]
    const declLoc = apiLocations[declIndex].body.location!

    const observed = recordRequests(page)
    await page.goto(`${serverA!.url}/`)
    await expect(page.locator('#stats')).toContainText('files')
    await page.selectOption('#search-mode', 'symbol-prefix')
    const input = page.locator('#search')
    await input.focus()
    await input.fill('api_fn')
    await expect.poll(() => observed.suggestions.length).toBe(1)
    await expectSuggestionRowsMatchBaseline(page, apiBaseline.body)

    // Esc closes suggestions without clearing input/focus or requesting #105.
    await input.press('Escape')
    await expect(page.locator('#symbol-prefix-suggestions')).toBeHidden()
    await expect(input).toHaveValue('api_fn')
    await expect(input).toBeFocused()
    expect(observed.locations).toHaveLength(0)

    // Tab moves focus by browser default and closes suggestions without select.
    await input.fill('')
    await input.fill('api_fn')
    await expect.poll(() => observed.suggestions.length).toBe(2)
    await expectSuggestionRowsMatchBaseline(page, apiBaseline.body)
    await input.press('Tab')
    await expect(page.locator('#symbol-prefix-suggestions')).toBeHidden()
    expect(await page.evaluate(() => document.activeElement?.id)).not.toBe(
      'search',
    )
    expect(observed.locations).toHaveLength(0)

    // Real fixed-pin /file 503 on a declaration suggestion keeps the
    // suggestions and retries successfully on the second selection.
    let failDeclFile = true
    await page.route('**/api/v1/file**', async (route) => {
      const requestUrl = new URL(route.request().url())
      if (
        failDeclFile &&
        requestUrl.pathname.replace(/^\/openxref/, '') === '/api/v1/file' &&
        requestUrl.searchParams.get('path') === 'include/api.h'
      ) {
        failDeclFile = false
        await route.fulfill({
          status: 503,
          json: { error: 'temporary file read failure', code: 'unavailable' },
        })
        return
      }
      await route.continue()
    })
    await input.focus()
    await input.fill('')
    await input.fill('api_fn')
    await expect.poll(() => observed.suggestions.length).toBe(3)
    await expectSuggestionRowsMatchBaseline(page, apiBaseline.body)
    const declRow = page.locator(
      `.symbol-prefix-suggestion[data-symbol-id="${declEntry.symbol_id}"]`,
    )
    await declRow.click()
    const fileError = page.locator(
      '#symbol-prefix-suggestions .symbol-location-error.symbol-location-file-error',
    )
    await expect(fileError).toBeVisible()
    await expect(fileError).toHaveAttribute('data-http-status', '503')
    await expect(fileError).toContainText('candidate list is preserved')
    await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(2)
    await expect(page.locator('#editor')).toBeHidden()
    expect(observed.locations).toHaveLength(1)
    await declRow.click()
    await expect(page.locator('#editor')).toBeVisible()
    await expect(page.locator('#filebar')).toContainText('include/api.h')
    await expect(
      page.locator('#symbol-location-context .symbol-location-role'),
    ).toHaveText('declaration')
    await expect(page.locator('#symbol-location-context')).not.toContainText(
      'definition',
    )
    await expect(page.locator('#symbol-prefix-suggestions')).toBeHidden()
    expect(await selectedEditorLine1(page)).toBe(declLoc.line)
    let url = new URL(page.url())
    expect(url.searchParams.get('path')).toBe('include/api.h')
    expect(url.searchParams.get('line')).toBe(String(declLoc.line))
    expect(url.searchParams.get('snapshot_id')).toBe(genA)
    expect(observed.locations).toHaveLength(2)
    expect(observed.locations[1].searchParams.get('symbol_id')).toBe(
      String(declEntry.symbol_id),
    )
    await page.unroute('**/api/v1/file**')

    // Old pinned link on B sends zero suggestion/location requests; typing
    // cannot substitute B's loaded pin.
    const sharedA = await prefixHttp(serverA!.url, genA, 'shared', 8)
    const sharedB = await prefixHttp(serverB!.url, genB, 'shared', 8)
    expect(sharedB.status).toBe(200)
    expect(sharedB.body.entries).toHaveLength(2)
    expect(
      (await locationHttp(serverB!.url, genB, sharedB.body.entries[1].symbol_id))
        .body.location?.path,
    ).toBe('src/moved/dual_b_b.c')
    await page.goto(
      `${serverB!.url}/?q=shared&mode=symbol-prefix&snapshot_id=${genA}`,
    )
    await expect(page.locator('.snapshot-unavailable')).toBeVisible()
    const beforePinnedSuggestions = observed.suggestions.length
    const beforePinnedLocations = observed.locations.length
    await input.focus()
    await input.fill('shared')
    await page.waitForTimeout(400)
    expect(observed.suggestions).toHaveLength(beforePinnedSuggestions)
    expect(observed.locations).toHaveLength(beforePinnedLocations)
    await expect(page.locator('#symbol-prefix-suggestions')).toBeHidden()

    // Real explicit #106 manual entry remains limit-less and opens candidates
    // on B's fixed snapshot; suggestions stay passive until selected.
    const freshB = await prefixHttp(serverB!.url, genB, 'shared')
    expect(freshB.status).toBe(200)
    expect(freshB.body.entries).toHaveLength(2)
    await page.goto(`${serverB!.url}/`)
    await expect(page.locator('#stats')).toContainText('files')
    await page.selectOption('#search-mode', 'symbol-prefix')
    await input.focus()
    await input.fill('shared')
    await expect.poll(() => observed.suggestions.length).toBe(
      beforePinnedSuggestions + 1,
    )
    await expectSuggestionRowsMatchBaseline(page, sharedB.body)
    await expect(page.locator('.symbol-prefix-hit')).toHaveCount(0)
    const locationsBeforeSubmit = observed.locations.length
    await input.press('Enter')
    await expect(page.locator('.symbol-prefix-hit')).toHaveCount(2)
    await expect(page.locator('.symbol-prefix-hit .tx')).toHaveText(
      sharedB.body.entries.map(candidateTx),
    )
    await expect(page.locator('#symbol-prefix-suggestions')).toBeHidden()
    const lastExplicit = observed.explicit.at(-1)!
    expect([...lastExplicit.searchParams.keys()].sort()).toEqual([
      'prefix',
      'snapshot_id',
    ])
    expect(lastExplicit.searchParams.has('limit')).toBe(false)
    expect(lastExplicit.searchParams.get('snapshot_id')).toBe(genB)
    expect(observed.locations).toHaveLength(locationsBeforeSubmit)
    url = new URL(page.url())
    expect(url.searchParams.get('q')).toBe('shared')
    expect(url.searchParams.get('mode')).toBe('symbol-prefix')
    expect(url.searchParams.get('snapshot_id')).toBe(genB)
    await page.locator('.symbol-prefix-hit').nth(1).click()
    await expect(page.locator('#editor')).toBeVisible()
    await expect(page.locator('#filebar')).toContainText(
      'src/moved/dual_b_b.c',
    )
    await expect(
      page.locator('#symbol-location-context .symbol-location-role'),
    ).toHaveText('definition')
    expect(observed.locations).toHaveLength(locationsBeforeSubmit + 1)
    expect(observed.locations.at(-1)!.searchParams.get('snapshot_id')).toBe(genB)
    expect(observed.locations.at(-1)!.searchParams.get('symbol_id')).toBe(
      String(sharedB.body.entries[1].symbol_id),
    )
    expect(await selectedEditorLine1(page)).toBe(3)
    expect(sharedA.body.entries).toHaveLength(2)
  })
})
