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
  git(repo, ['config', 'user.name', 'Symbol Prefix UI Tester'])
  git(repo, ['config', 'user.email', 'symbol-prefix-ui@example.test'])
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
): Promise<{ status: number; body: SymbolNamePrefixResponse }> {
  const response = await fetch(
    `${serverUrl}/api/v1/symbols/name-prefix?snapshot_id=${encodeURIComponent(snapshot)}&prefix=${encodeURIComponent(prefix)}`,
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

function recordSymbolPrefixRequests(page: Page): {
  prefix: URL[]
  location: URL[]
  rawPrefix: string[]
} {
  const prefix: URL[] = []
  const location: URL[] = []
  const rawPrefix: string[] = []
  page.on('request', (request) => {
    const raw = request.url()
    const url = new URL(raw)
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/symbols/name-prefix') {
      prefix.push(url)
      rawPrefix.push(raw)
    }
    if (pathname === '/api/v1/symbols/location') location.push(url)
  })
  return { prefix, location, rawPrefix }
}

function recordFileRequests(page: Page): URL[] {
  const fileRequests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.replace(/^\/openxref/, '') === '/api/v1/file') {
      fileRequests.push(url)
    }
  })
  return fileRequests
}

function candidateTx(entry: SymbolNamePrefixEntry): string {
  return `${entry.name} · lang ${entry.lang || '—'} · ${entry.scheme} · container ${entry.container ?? '—'}`
}

async function expectSymbolPrefixRowsMatchBaseline(
  page: Page,
  baseline: SymbolNamePrefixResponse,
) {
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(baseline.entries.length)
  expect(
    await page
      .locator('.symbol-prefix-hit')
      .evaluateAll((rows) => rows.map((row) => row.getAttribute('data-symbol-id'))),
  ).toEqual(baseline.entries.map((entry) => String(entry.symbol_id)))
  await expect(page.locator('.symbol-prefix-hit .ln')).toHaveText(
    baseline.entries.map((entry) => entry.kind),
  )
  await expect(page.locator('.symbol-prefix-hit .tx')).toHaveText(
    baseline.entries.map(candidateTx),
  )
  await expect(page.locator('.meta')).toContainText(
    `Symbol name prefix · ${baseline.entries.length} symbols`,
  )
  await expect(page.locator('.meta')).toContainText(baseline.snapshot_id)
  if (baseline.truncated) {
    await expect(page.locator('.symbol-prefix-truncated')).toBeVisible()
    await expect(page.locator('.symbol-prefix-truncated')).toContainText(
      `showing the first ${baseline.limit}`,
    )
    await expect(page.locator('.symbol-prefix-truncated')).toContainText('no Load more')
  } else {
    await expect(page.locator('.symbol-prefix-truncated')).toHaveCount(0)
  }
  await expect(page.locator('.search-more')).toHaveCount(0)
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

test.describe.serial('real-server symbol prefix search and selected location', () => {
  let tempRoot = ''
  let repo = ''
  let index = ''
  let genA = ''
  let genB = ''
  let staticDir = ''
  let binary = ''
  let serverA: Server | undefined
  let serverB: Server | undefined
  const CRLF_UTF8_CONTENT =
    '// é\r\n/* é */ int alpha(void) { return 1; }\r\nint beta(void) { return 2; }\r\n'

  test.beforeAll(async () => {
    binary = binaryPath()
    staticDir = path.join(repoRoot(), 'web', 'dist')
    if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
      throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
    }
    tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-symbol-prefix-real-'))
    repo = path.join(tempRoot, 'repo')
    index = path.join(tempRoot, 'index')
    initRepo(repo)
    write(
      repo,
      'src/dual_a.c',
      '// dual a\nint shared_name(void) { return 1; }\n',
    )
    write(
      repo,
      'src/dual_b.c',
      '// dual b 1\n// dual b 2\nint shared_name(void) { return 2; }\n',
    )
    write(
      repo,
      'include/api.h',
      '/* public api */\nint api_fn(int x);\nint proto_only(int x);\n',
    )
    write(
      repo,
      'src/api_impl.c',
      '/* impl */\nint api_fn(int x) { return x + 1; }\n',
    )
    write(repo, 'src/crlf_utf8.c', CRLF_UTF8_CONTENT)
    write(
      repo,
      'bulk/bulk.c',
      Array.from(
        { length: 21 },
        (_, i) => `int bulk_${String(i).padStart(2, '0')}(void) { return ${i}; }`,
      ).join('\n') + '\n',
    )
    write(repo, 'src/rename_me.c', 'int rename_me(void) { return 1; }\n')
    write(repo, 'src/remove_me.c', 'int remove_me(void) { return 2; }\n')
    commitAll(repo, 'generation A')
    runChecked(binary, ['index', repo, '-o', index])
    genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

    // Generation B: move dual_b/rename_me, remove remove_me, add added_only.
    fs.mkdirSync(path.join(repo, 'src', 'moved'), { recursive: true })
    fs.renameSync(
      path.join(repo, 'src', 'dual_b.c'),
      path.join(repo, 'src', 'moved', 'dual_b_b.c'),
    )
    fs.renameSync(
      path.join(repo, 'src', 'rename_me.c'),
      path.join(repo, 'src', 'moved', 'rename_me.c'),
    )
    fs.rmSync(path.join(repo, 'src', 'remove_me.c'))
    write(
      repo,
      'src/added.c',
      'int added_only(void) { return 5; }\n',
    )
    commitAll(repo, 'generation B move/remove/add')
    runChecked(binary, ['index', repo, '-o', index])
    genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
    expect(genB).not.toBe(genA)

    // Dirty worktree after both fixed snapshots: never visible through A/B.
    write(repo, 'dirty/dirty_only.c', 'int dirty_only(void) { return 9; }\n')
    write(
      repo,
      'src/dual_a.c',
      '// dirty edit\nint shared_name(void) { return 99; }\nint dirty_extra(void) { return 100; }\n',
    )

    serverA = await startServer(binary, index, repo, genA, staticDir)
    serverB = await startServer(binary, index, repo, genB, staticDir)
  })

  test.afterAll(async () => {
    await stopServer(serverA?.child)
    await stopServer(serverB?.child)
    if (tempRoot) fs.rmSync(tempRoot, { recursive: true, force: true })
  })

  test('real #103 candidates open same-name IDs at their own fixed-snapshot path and line with #105 HTTP parity', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    const base = await prefixHttp(serverA!.url, genA, 'shared')
    expect(base.status).toBe(200)
    expect(base.body.snapshot_id).toBe(genA)
    expect(base.body.prefix).toBe('shared')
    expect(base.body.entries).toHaveLength(2)
    expect(base.body.entries.map((entry) => entry.name)).toEqual([
      'shared_name',
      'shared_name',
    ])
    const ids = base.body.entries.map((entry) => entry.symbol_id)
    expect(new Set(ids).size).toBe(2)
    const locations = await Promise.all(
      base.body.entries.map((entry) =>
        locationHttp(serverA!.url, genA, entry.symbol_id),
      ),
    )
    expect(locations.map((entry) => entry.status)).toEqual([200, 200])
    expect(locations.map((entry) => entry.body.status)).toEqual([
      'located',
      'located',
    ])
    expect(locations.map((entry) => entry.body.location!.path)).toEqual([
      'src/dual_a.c',
      'src/dual_b.c',
    ])
    expect(locations.map((entry) => entry.body.location!.line)).toEqual([2, 3])
    expect(locations.map((entry) => entry.body.location!.role)).toEqual([
      'definition',
      'definition',
    ])

    const bulk = await prefixHttp(serverA!.url, genA, 'bulk_')
    expect(bulk.status).toBe(200)
    expect(bulk.body.entries).toHaveLength(20)
    expect(bulk.body.limit).toBe(20)
    expect(bulk.body.truncated).toBe(true)
    expect(
      bulk.body.entries.every((entry) => entry.name.startsWith('bulk_')),
    ).toBe(true)

    const observed = recordSymbolPrefixRequests(page)
    const fileRequests = recordFileRequests(page)
    await page.goto(`${serverA!.url}/?q=shared&mode=symbol-prefix`)
    await expect(page.locator('#search-mode-symbol-prefix')).toBeEnabled()
    await expectSymbolPrefixRowsMatchBaseline(page, base.body)
    expect(observed.location).toHaveLength(0)
    expect(observed.prefix).toHaveLength(1)
    expect([...observed.prefix[0].searchParams.keys()].sort()).toEqual([
      'prefix',
      'snapshot_id',
    ])
    expect(observed.prefix[0].searchParams.get('snapshot_id')).toBe(genA)
    expect(observed.prefix[0].searchParams.get('prefix')).toBe('shared')
    expect(observed.prefix[0].searchParams.has('limit')).toBe(false)
    expect(observed.rawPrefix[0]).toContain('prefix=shared')
    expect(observed.rawPrefix[0]).not.toContain('limit=')
    let url = new URL(page.url())
    expect(url.searchParams.get('q')).toBe('shared')
    expect(url.searchParams.get('mode')).toBe('symbol-prefix')
    // Direct deep links keep their original URL; the next explicit submit
    // records the captured pre-request snapshot pin.
    expect(url.searchParams.get('snapshot_id')).toBeNull()

    // Default K=20 truncation, literal prefix preservation (leading space,
    // Unicode/percent/underscore/star) and empty state; no location lookups.
    await page.locator('#search').fill('bulk_')
    await page.locator('#search').press('Enter')
    await expectSymbolPrefixRowsMatchBaseline(page, bulk.body)
    expect(observed.prefix.at(-1)!.searchParams.has('limit')).toBe(false)
    expect(observed.prefix.at(-1)!.searchParams.get('prefix')).toBe('bulk_')
    expect(observed.location).toHaveLength(0)
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)

    for (const literal of [' shared', 'café %_*']) {
      const baseline = await prefixHttp(serverA!.url, genA, literal)
      expect(baseline.status).toBe(200)
      await page.locator('#search').fill(literal)
      await page.locator('#search').press('Enter')
      await expectSymbolPrefixRowsMatchBaseline(page, baseline.body)
      expect(observed.prefix.at(-1)!.searchParams.get('prefix')).toBe(literal)
      expect(observed.rawPrefix.at(-1)).toContain(
        `prefix=${encodeURIComponent(literal)}`,
      )
      expect(observed.prefix.at(-1)!.searchParams.has('limit')).toBe(false)
      await expect(page.locator('#search')).toHaveValue(literal)
      expect(new URL(page.url()).searchParams.get('q')).toBe(literal)
    }
    await expect(page.locator('.symbol-prefix-empty')).toContainText(
      'No symbols with this name prefix.',
    )
    expect(observed.location).toHaveLength(0)

    // Select the first same-name identity: one #105 request with the
    // candidate's original pin/id, opening its own file/line and raw role.
    await page.locator('#search').fill('shared')
    await page.locator('#search').press('Enter')
    await expectSymbolPrefixRowsMatchBaseline(page, base.body)
    expect(observed.location).toHaveLength(0)
    const first = base.body.entries[0]
    const firstLoc = locations[0].body.location!
    await page
      .locator(`.symbol-prefix-hit[data-symbol-id="${first.symbol_id}"]`)
      .click()
    await expect(page.locator('#editor')).toBeVisible()
    await expect(page.locator('#filebar')).toContainText(firstLoc.path)
    await expect(page.locator('#symbol-location-context')).toBeVisible()
    await expect(
      page.locator('#symbol-location-context .symbol-location-role'),
    ).toHaveText('definition')
    await expect(page.locator('#symbol-location-context')).toHaveAttribute(
      'data-symbol-id',
      String(first.symbol_id),
    )
    await expect(page.locator('#symbol-location-context')).toHaveAttribute(
      'data-snapshot-id',
      genA,
    )
    expect(observed.location).toHaveLength(1)
    expect([...observed.location[0].searchParams.keys()].sort()).toEqual([
      'snapshot_id',
      'symbol_id',
    ])
    expect(observed.location[0].searchParams.get('snapshot_id')).toBe(genA)
    expect(observed.location[0].searchParams.get('symbol_id')).toBe(
      String(first.symbol_id),
    )
    expect(
      fileRequests.some(
        (request) =>
          request.searchParams.get('path') === firstLoc.path &&
          request.searchParams.get('snapshot_id') === genA,
      ),
    ).toBe(true)
    expect(await selectedEditorLine1(page)).toBe(firstLoc.line)
    url = new URL(page.url())
    expect(url.searchParams.get('path')).toBe(firstLoc.path)
    expect(url.searchParams.get('line')).toBe(String(firstLoc.line))
    expect(url.searchParams.get('snapshot_id')).toBe(genA)
    expect(url.searchParams.get('char')).toBeNull()

    // Back restores candidates on A; select the other same-name ID and open
    // its distinct target/history entry with exactly one more #105 request.
    await page.goBack()
    await expectSymbolPrefixRowsMatchBaseline(page, base.body)
    await expect(page.locator('#search')).toHaveValue('shared')
    expect(observed.location).toHaveLength(1)
    const second = base.body.entries[1]
    const secondLoc = locations[1].body.location!
    expect(secondLoc.path).not.toBe(firstLoc.path)
    expect(secondLoc.line).not.toBe(firstLoc.line)
    await page
      .locator(`.symbol-prefix-hit[data-symbol-id="${second.symbol_id}"]`)
      .click()
    await expect(page.locator('#filebar')).toContainText(secondLoc.path)
    await expect(
      page.locator('#symbol-location-context .symbol-location-role'),
    ).toHaveText('definition')
    await expect(page.locator('#symbol-location-context')).toHaveAttribute(
      'data-symbol-id',
      String(second.symbol_id),
    )
    expect(observed.location).toHaveLength(2)
    expect(observed.location[1].searchParams.get('snapshot_id')).toBe(genA)
    expect(observed.location[1].searchParams.get('symbol_id')).toBe(
      String(second.symbol_id),
    )
    expect(await selectedEditorLine1(page)).toBe(secondLoc.line)
    url = new URL(page.url())
    expect(url.searchParams.get('path')).toBe(secondLoc.path)
    expect(url.searchParams.get('line')).toBe(String(secondLoc.line))
    expect(url.searchParams.get('snapshot_id')).toBe(genA)
    expect(observed.location).toHaveLength(2)
  })

  test('real declaration roles, CRLF line location and a known no_readable_location candidate stay distinct', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    const apiPrefix = await prefixHttp(serverA!.url, genA, 'api_fn')
    expect(apiPrefix.status).toBe(200)
    expect(apiPrefix.body.entries).toHaveLength(2)
    const apiLocations = await Promise.all(
      apiPrefix.body.entries.map((entry) =>
        locationHttp(serverA!.url, genA, entry.symbol_id),
      ),
    )
    const declIndex = apiLocations.findIndex(
      (entry) => entry.body.location?.path === 'include/api.h',
    )
    const defIndex = apiLocations.findIndex(
      (entry) => entry.body.location?.path === 'src/api_impl.c',
    )
    expect(declIndex).toBeGreaterThanOrEqual(0)
    expect(defIndex).toBeGreaterThanOrEqual(0)
    expect(apiLocations[declIndex].body.location!.role).toBe('declaration')
    expect(apiLocations[defIndex].body.location!.role).toBe('definition')

    const observed = recordSymbolPrefixRequests(page)
    await page.goto(`${serverA!.url}/?q=api_fn&mode=symbol-prefix`)
    await expectSymbolPrefixRowsMatchBaseline(page, apiPrefix.body)
    const declEntry = apiPrefix.body.entries[declIndex]
    const declLoc = apiLocations[declIndex].body.location!
    await page
      .locator(`.symbol-prefix-hit[data-symbol-id="${declEntry.symbol_id}"]`)
      .click()
    await expect(page.locator('#filebar')).toContainText('include/api.h')
    await expect(
      page.locator('#symbol-location-context .symbol-location-role'),
    ).toHaveText('declaration')
    await expect(page.locator('#symbol-location-context')).not.toContainText(
      'definition',
    )
    await expect(page.locator('#symbol-location-context')).toHaveAttribute(
      'data-symbol-role',
      'declaration',
    )
    expect(await selectedEditorLine1(page)).toBe(declLoc.line)
    let url = new URL(page.url())
    expect(url.searchParams.get('path')).toBe('include/api.h')
    expect(url.searchParams.get('line')).toBe(String(declLoc.line))
    expect(url.searchParams.get('snapshot_id')).toBe(genA)

    await page.goBack()
    await expectSymbolPrefixRowsMatchBaseline(page, apiPrefix.body)
    const defEntry = apiPrefix.body.entries[defIndex]
    const defLoc = apiLocations[defIndex].body.location!
    await page
      .locator(`.symbol-prefix-hit[data-symbol-id="${defEntry.symbol_id}"]`)
      .click()
    await expect(page.locator('#filebar')).toContainText('src/api_impl.c')
    await expect(
      page.locator('#symbol-location-context .symbol-location-role'),
    ).toHaveText('definition')
    expect(await selectedEditorLine1(page)).toBe(defLoc.line)
    url = new URL(page.url())
    expect(url.searchParams.get('path')).toBe('src/api_impl.c')
    expect(url.searchParams.get('line')).toBe(String(defLoc.line))

    // Real CRLF + multi-byte source: HTTP coordinates are byte-authoritative,
    // while the browser opens the returned 1-based line without UTF-16/char
    // conversion or byte-column highlighting.
    const alphaPrefix = await prefixHttp(serverA!.url, genA, 'alpha')
    expect(alphaPrefix.status).toBe(200)
    expect(alphaPrefix.body.entries).toHaveLength(1)
    const alphaLoc = (
      await locationHttp(
        serverA!.url,
        genA,
        alphaPrefix.body.entries[0].symbol_id,
      )
    ).body.location!
    expect(alphaLoc.path).toBe('src/crlf_utf8.c')
    expect(alphaLoc.line).toBe(2)
    // 1-based byte column: `/* é */ int ` is 13 UTF-8 bytes before `alpha`
    // (a UTF-16 column would be 12 bytes + 1 = 13, proving no conversion).
    expect(alphaLoc.col).toBe(14)
    await page.goto(`${serverA!.url}/?q=alpha&mode=symbol-prefix`)
    await expectSymbolPrefixRowsMatchBaseline(page, alphaPrefix.body)
    await page.locator('.symbol-prefix-hit').click()
    await expect(page.locator('#filebar')).toContainText('src/crlf_utf8.c')
    await expect(
      page.locator('#symbol-location-context .symbol-location-role'),
    ).toHaveText('definition')
    expect(await selectedEditorLine1(page)).toBe(2)
    url = new URL(page.url())
    expect(url.searchParams.get('line')).toBe('2')
    expect(url.searchParams.get('char')).toBeNull()
    expect(url.searchParams.get('snapshot_id')).toBe(genA)

    // A known identity with no readable location stays on the candidate view
    // while preserving both candidates; another candidate still opens via the
    // real #105 endpoint.
    const shared = await prefixHttp(serverA!.url, genA, 'shared')
    const sharedLocs = await Promise.all(
      shared.body.entries.map((entry) =>
        locationHttp(serverA!.url, genA, entry.symbol_id),
      ),
    )
    const targetId = shared.body.entries[0].symbol_id
    let intercepted = false
    await page.route('**/api/v1/symbols/location**', async (route) => {
      const requestUrl = new URL(route.request().url())
      if (
        !intercepted &&
        requestUrl.searchParams.get('symbol_id') === String(targetId)
      ) {
        intercepted = true
        const response = await route.fetch()
        const body = (await response.json()) as SymbolLocationResponse
        delete body.location
        body.status = 'no_readable_location'
        await route.fulfill({ response, json: body })
        return
      }
      await route.continue()
    })
    const fileRequests = recordFileRequests(page)
    const locRequestsBefore = observed.location.length
    await page.goto(`${serverA!.url}/?q=shared&mode=symbol-prefix`)
    await expectSymbolPrefixRowsMatchBaseline(page, shared.body)
    const searchUrl = page.url()
    await page
      .locator(`.symbol-prefix-hit[data-symbol-id="${targetId}"]`)
      .click()
    const noReadable = page.locator('.symbol-location-no-readable')
    await expect(noReadable).toBeVisible()
    await expect(noReadable).toHaveAttribute(
      'data-location-status',
      'no_readable_location',
    )
    await expect(noReadable).toHaveAttribute('data-symbol-id', String(targetId))
    await expect(noReadable).toContainText('No readable location for shared_name')
    expect(intercepted).toBe(true)
    await expect(page.locator('.symbol-prefix-hit')).toHaveCount(2)
    expect(fileRequests).toHaveLength(0)
    expect(page.url()).toBe(searchUrl)
    expect(observed.location.length).toBe(locRequestsBefore + 1)

    const validId = shared.body.entries[1].symbol_id
    await page
      .locator(`.symbol-prefix-hit[data-symbol-id="${validId}"]`)
      .click()
    await expect(page.locator('#editor')).toBeVisible()
    await expect(page.locator('#filebar')).toContainText(
      sharedLocs[1].body.location!.path,
    )
    await expect(
      page.locator('#symbol-location-context .symbol-location-role'),
    ).toHaveText('definition')
    expect(fileRequests).toHaveLength(1)
    expect(fileRequests[0].searchParams.get('snapshot_id')).toBe(genA)
    await page.unroute('**/api/v1/symbols/location**')
  })

  test('two fixed Git generations, dirty worktree, unavailable old pins and real location 409 do not cross generations', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    expect(serverB).toBeDefined()
    const sharedA = await prefixHttp(serverA!.url, genA, 'shared')
    const sharedB = await prefixHttp(serverB!.url, genB, 'shared')
    expect(sharedA.status).toBe(200)
    expect(sharedB.status).toBe(200)
    const locsA = await Promise.all(
      sharedA.body.entries.map((entry) =>
        locationHttp(serverA!.url, genA, entry.symbol_id),
      ),
    )
    const locsB = await Promise.all(
      sharedB.body.entries.map((entry) =>
        locationHttp(serverB!.url, genB, entry.symbol_id),
      ),
    )
    expect(locsA.map((entry) => entry.body.location!.path).sort()).toEqual([
      'src/dual_a.c',
      'src/dual_b.c',
    ])
    expect(locsB.map((entry) => entry.body.location!.path).sort()).toEqual([
      'src/dual_a.c',
      'src/moved/dual_b_b.c',
    ])
    // Cross-generation pins are typed 409 snapshot_mismatch, never fallback.
    const crossAonB = await locationHttp(
      serverB!.url,
      genA,
      sharedA.body.entries[0].symbol_id,
    )
    expect(crossAonB.status).toBe(409)
    const crossBonA = await locationHttp(
      serverA!.url,
      genB,
      sharedB.body.entries[0].symbol_id,
    )
    expect(crossBonA.status).toBe(409)

    const renameA = await prefixHttp(serverA!.url, genA, 'rename_me')
    const renameB = await prefixHttp(serverB!.url, genB, 'rename_me')
    expect(renameA.body.entries).toHaveLength(1)
    expect(renameB.body.entries).toHaveLength(1)
    expect(
      (await locationHttp(serverA!.url, genA, renameA.body.entries[0].symbol_id))
        .body.location!.path,
    ).toBe('src/rename_me.c')
    expect(
      (await locationHttp(serverB!.url, genB, renameB.body.entries[0].symbol_id))
        .body.location!.path,
    ).toBe('src/moved/rename_me.c')
    const addedA = await prefixHttp(serverA!.url, genA, 'added_only')
    const addedB = await prefixHttp(serverB!.url, genB, 'added_only')
    expect(addedA.body.entries).toEqual([])
    expect(addedB.body.entries).toHaveLength(1)
    const removedA = await prefixHttp(serverA!.url, genA, 'remove_me')
    const removedB = await prefixHttp(serverB!.url, genB, 'remove_me')
    expect(removedA.body.entries).toHaveLength(1)
    expect(removedB.body.entries).toEqual([])
    const dirtyA = await prefixHttp(serverA!.url, genA, 'dirty_only')
    const dirtyB = await prefixHttp(serverB!.url, genB, 'dirty_only')
    expect(dirtyA.body.entries).toEqual([])
    expect(dirtyB.body.entries).toEqual([])

    const observed = recordSymbolPrefixRequests(page)
    const fileRequests = recordFileRequests(page)
    await page.goto(`${serverA!.url}/?q=shared&mode=symbol-prefix`)
    await expectSymbolPrefixRowsMatchBaseline(page, sharedA.body)
    await page
      .locator(
        `.symbol-prefix-hit[data-symbol-id="${sharedA.body.entries[0].symbol_id}"]`,
      )
      .click()
    await expect(page.locator('#filebar')).toContainText(
      locsA[0].body.location!.path,
    )
    await expect(page.locator('#symbol-location-context')).toHaveAttribute(
      'data-snapshot-id',
      genA,
    )
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)

    await page.goto(`${serverB!.url}/?q=shared&mode=symbol-prefix`)
    await expectSymbolPrefixRowsMatchBaseline(page, sharedB.body)
    await page
      .locator(
        `.symbol-prefix-hit[data-symbol-id="${sharedB.body.entries[1].symbol_id}"]`,
      )
      .click()
    await expect(page.locator('#filebar')).toContainText(
      locsB[1].body.location!.path,
    )
    await expect(page.locator('#symbol-location-context')).toHaveAttribute(
      'data-snapshot-id',
      genB,
    )
    expect(
      fileRequests
        .filter((request) => request.searchParams.get('snapshot_id') === genB)
        .some((request) => request.searchParams.get('path') === 'src/dual_a.c' || request.searchParams.get('path') === 'src/moved/dual_b_b.c'),
    ).toBe(true)

    // Dirty worktree is invisible in B; pinned A scan shows A results only.
    await page.goto(`${serverB!.url}/?q=dirty_only&mode=symbol-prefix`)
    await expect(page.locator('.symbol-prefix-hit')).toHaveCount(0)
    await expect(page.locator('.symbol-prefix-empty')).toBeVisible()
    await page.goto(`${serverA!.url}/?q=shared&mode=symbol-prefix`)
    await expectSymbolPrefixRowsMatchBaseline(page, sharedA.body)

    // Unavailable old pinned link on B: zero prefix/location/file requests.
    const prefixBefore = observed.prefix.length
    const locationBefore = observed.location.length
    const fileBefore = fileRequests.length
    await page.goto(
      `${serverB!.url}/?q=shared&mode=symbol-prefix&snapshot_id=${genA}`,
    )
    const unavailable = page.locator('.snapshot-unavailable')
    await expect(unavailable).toBeVisible()
    await expect(unavailable).toContainText(
      `Pinned snapshot ${genA} is unavailable`,
    )
    await expect(unavailable).toContainText(genB)
    await expect(unavailable).toContainText('No fallback to the current snapshot')
    await expect(page.locator('.symbol-prefix-hit')).toHaveCount(0)
    await page.waitForTimeout(150)
    expect(observed.prefix).toHaveLength(prefixBefore)
    expect(observed.location).toHaveLength(locationBefore)
    expect(fileRequests).toHaveLength(fileBefore)
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)

    // Retained A candidates on a server that has moved to serving B receive a
    // real HTTP 409 snapshot_mismatch from #105: candidates stay, no fallback.
    const localPort = await freePort()
    const localA = await startServer(
      binary,
      index,
      repo,
      genA,
      staticDir,
      localPort,
    )
    let searchUrl = ''
    try {
      await page.goto(`${localA.url}/?q=shared&mode=symbol-prefix`)
      await expectSymbolPrefixRowsMatchBaseline(page, sharedA.body)
      // Explicit submit records the captured genA pin in the history URL.
      await page.locator('#search').fill('shared')
      await page.locator('#search').press('Enter')
      await expectSymbolPrefixRowsMatchBaseline(page, sharedA.body)
      searchUrl = page.url()
      expect(new URL(searchUrl).searchParams.get('snapshot_id')).toBe(genA)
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
      const filesBeforeSwap = fileRequests.length
      const papersBeforeSwap = observed.prefix.length
      await page
        .locator(
          `.symbol-prefix-hit[data-symbol-id="${sharedA.body.entries[0].symbol_id}"]`,
        )
        .click()
      const snapshotError = page.locator(
        '.symbol-location-error.symbol-location-snapshot-mismatch',
      )
      await expect(snapshotError).toBeVisible()
      await expect(snapshotError).toHaveAttribute('data-http-status', '409')
      await expect(snapshotError).toHaveAttribute(
        'data-error-code',
        'snapshot_mismatch',
      )
      await expect(snapshotError).toContainText(
        'Snapshot mismatch (409 snapshot_mismatch)',
      )
      await expect(snapshotError).toContainText('No fallback to the current snapshot')
      await expect(page.locator('.symbol-prefix-hit')).toHaveCount(2)
      expect(fileRequests).toHaveLength(filesBeforeSwap)
      expect(observed.prefix).toHaveLength(papersBeforeSwap)
      expect(page.url()).toBe(searchUrl)
      expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)
      await expect(page.locator('#stats')).toContainText('snapshot changed')
      await expect(page.locator('#stats button')).toHaveText('Reload')
      const actualLoc = observed.location.at(-1)!
      expect(actualLoc.searchParams.get('snapshot_id')).toBe(genA)
      expect(actualLoc.searchParams.get('symbol_id')).toBe(
        String(sharedA.body.entries[0].symbol_id),
      )
    } finally {
      await stopServer(localB.child)
    }
  })

  test('browser controls cover capability gating, old search entrances, keyboard Tab/Enter and delayed responses', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    // Capability missing (either feature) hides/disables the mode and deep
    // links show an explicit unavailable state with zero search/location calls.
    let stripCapability = true
    await page.route('**/api/v1/capabilities**', async (route) => {
      if (!stripCapability) {
        await route.continue()
        return
      }
      const response = await route.fetch()
      const body = (await response.json()) as {
        features?: Record<string, unknown>
      }
      if (body.features) delete body.features.symbol_location_by_id
      await route.fulfill({ response, json: body })
    })
    const forbidden: string[] = []
    page.on('request', (request) => {
      const pathname = new URL(request.url()).pathname.replace(/^\/openxref/, '')
      if (
        pathname === '/api/v1/symbols/name-prefix' ||
        pathname === '/api/v1/symbols/location' ||
        pathname === '/api/v1/symbols' ||
        pathname === '/api/v1/search' ||
        pathname === '/api/v1/files' ||
        pathname === '/api/v1/files/basename' ||
        pathname === '/api/v1/files/basename-prefix' ||
        pathname === '/api/v1/files/prefix'
      ) {
        forbidden.push(pathname)
      }
    })
    await page.goto(`${serverA!.url}/?q=shared&mode=symbol-prefix`)
    const unavailable = page.locator('.symbol-prefix-unavailable')
    await expect(unavailable).toBeVisible()
    await expect(unavailable).toContainText(
      'Symbol name prefix search is unavailable on this server.',
    )
    await expect(unavailable).toContainText('features.symbol_name_prefix_top_k')
    await expect(unavailable).toContainText('features.symbol_location_by_id')
    await expect(unavailable).toContainText('no fallback')
    expect(
      await page.locator('#search-mode-symbol-prefix').evaluate((el: HTMLOptionElement) => ({
        disabled: el.disabled,
        hidden: el.hidden,
      })),
    ).toEqual({ disabled: true, hidden: true })
    await page.waitForTimeout(150)
    expect(forbidden).toEqual([])
    expect(new URL(page.url()).searchParams.get('mode')).toBe('symbol-prefix')
    expect(new URL(page.url()).searchParams.get('q')).toBe('shared')

    // Restore real capabilities; old Full / File path / Filename prefix / #103
    // routes keep working and symbol location is never called by them.
    stripCapability = false
    forbidden.length = 0
    await page.goto(`${serverA!.url}/`)
    await expect(page.locator('#stats')).toContainText('files')
    await expect(page.locator('#search-mode-symbol-prefix')).toBeEnabled()
    await page.selectOption('#search-mode', 'full')
    await page.locator('#search').fill('shared_name')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.hit').first()).toBeVisible()
    expect(new URL(page.url()).searchParams.get('mode')).toBeNull()

    await page.selectOption('#search-mode', 'file')
    await page.locator('#search').fill('dual_a')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.file-hit')).toContainText('src/dual_a.c')
    expect(new URL(page.url()).searchParams.get('mode')).toBe('file')

    await page.selectOption('#search-mode', 'basename-prefix')
    await page.locator('#search').fill('dual_')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.basename-prefix-hit .tx')).toHaveText([
      'src/dual_a.c',
      'src/dual_b.c',
    ])
    await expect(page.locator('#symbol-location-context')).toBeHidden()
    expect(
      forbidden.filter(
        (pathname) =>
          pathname === '/api/v1/symbols/name-prefix' ||
          pathname === '/api/v1/symbols/location',
      ),
    ).toEqual([])

    // Real keyboard selection: ArrowDown -> first row, Tab -> second row
    // (not intercepted), Enter opens the second row and focuses the editor.
    await page.locator('#search').fill('')
    await page.selectOption('#search-mode', 'symbol-prefix')
    await page.locator('#search').fill('shared')
    await page.locator('#search').press('Enter')
    const shared = await prefixHttp(serverA!.url, genA, 'shared')
    await expectSymbolPrefixRowsMatchBaseline(page, shared.body)
    const sharedLocs = await Promise.all(
      shared.body.entries.map((entry) =>
        locationHttp(serverA!.url, genA, entry.symbol_id),
      ),
    )
    await page.locator('#search').focus()
    await page.keyboard.press('ArrowDown')
    await expect(page.locator('.symbol-prefix-hit').nth(0)).toBeFocused()
    await page.keyboard.press('Tab')
    await expect(page.locator('.symbol-prefix-hit').nth(1)).toBeFocused()
    await page.keyboard.press('Enter')
    await expect(page.locator('#editor')).toBeVisible()
    await expect(page.locator('.cm-content')).toBeFocused()
    await expect(page.locator('#filebar')).toContainText(
      sharedLocs[1].body.location!.path,
    )
    await expect(
      page.locator('#symbol-location-context .symbol-location-role'),
    ).toHaveText('definition')
    expect(await selectedEditorLine1(page)).toBe(
      sharedLocs[1].body.location!.line,
    )
    let url = new URL(page.url())
    expect(url.searchParams.get('path')).toBe(sharedLocs[1].body.location!.path)
    expect(url.searchParams.get('line')).toBe(
      String(sharedLocs[1].body.location!.line),
    )
    expect(url.searchParams.get('snapshot_id')).toBe(genA)

    // Delayed real candidate response cannot overwrite a newer query.
    let releaseCandidate!: () => void
    let markCandidateHeld!: () => void
    const candidateHeld = new Promise<void>((resolve) => {
      releaseCandidate = resolve
    })
    const candidateHeldStarted = new Promise<void>((resolve) => {
      markCandidateHeld = resolve
    })
    let holdCandidate = true
    await page.route('**/api/v1/symbols/name-prefix**', async (route) => {
      const requestUrl = new URL(route.request().url())
      if (
        holdCandidate &&
        requestUrl.searchParams.get('prefix') === 'alpha'
      ) {
        holdCandidate = false
        const response = await route.fetch()
        markCandidateHeld()
        await candidateHeld
        await route.fulfill({ response })
        return
      }
      await route.continue()
    })
    await page.goto(`${serverA!.url}/?q=shared&mode=symbol-prefix`)
    await expectSymbolPrefixRowsMatchBaseline(page, shared.body)
    await page.locator('#search').fill('alpha')
    await page.locator('#search').press('Enter')
    await candidateHeldStarted
    await page.locator('#search').fill('shared')
    await page.locator('#search').press('Enter')
    await expectSymbolPrefixRowsMatchBaseline(page, shared.body)
    releaseCandidate()
    await page.waitForTimeout(150)
    await expectSymbolPrefixRowsMatchBaseline(page, shared.body)
    expect(new URL(page.url()).searchParams.get('q')).toBe('shared')
    await page.unroute('**/api/v1/symbols/name-prefix**')

    // Delayed real #105 response cannot overwrite switching away from the
    // candidate view; no file open/history change occurs from the stale reply.
    const holdId = shared.body.entries[0].symbol_id
    let releaseLocation!: () => void
    let markLocationHeld!: () => void
    const locationHeld = new Promise<void>((resolve) => {
      releaseLocation = resolve
    })
    const locationHeldStarted = new Promise<void>((resolve) => {
      markLocationHeld = resolve
    })
    let holdLocation = true
    await page.route('**/api/v1/symbols/location**', async (route) => {
      const requestUrl = new URL(route.request().url())
      if (
        holdLocation &&
        requestUrl.searchParams.get('symbol_id') === String(holdId)
      ) {
        holdLocation = false
        const response = await route.fetch()
        markLocationHeld()
        await locationHeld
        await route.fulfill({ response })
        return
      }
      await route.continue()
    })
    const filesAfterLocation = recordFileRequests(page)
    await page
      .locator(`.symbol-prefix-hit[data-symbol-id="${holdId}"]`)
      .click()
    await locationHeldStarted
    const pendingUrl = page.url()
    expect(new URL(pendingUrl).searchParams.get('mode')).toBe('symbol-prefix')
    await page.selectOption('#search-mode', 'full')
    await expect(page.locator('.hit').first()).toBeVisible()
    const fullUrl = page.url()
    releaseLocation()
    await page.waitForTimeout(150)
    await expect(page.locator('.hit').first()).toBeVisible()
    await expect(page.locator('#editor')).toBeHidden()
    await expect(page.locator('.symbol-location-message')).toHaveCount(0)
    expect(page.url()).toBe(fullUrl)
    expect(pendingUrl).not.toBe(fullUrl)
    expect(filesAfterLocation).toHaveLength(0)
    expect(new URL(page.url()).searchParams.get('mode')).toBeNull()
    await page.unroute('**/api/v1/symbols/location**')
  })
})
