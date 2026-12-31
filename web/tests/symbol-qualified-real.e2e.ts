import { expect, test, type Page } from '@playwright/test'
import { spawn, spawnSync, type ChildProcess } from 'node:child_process'
import fs from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'
import { DatabaseSync } from 'node:sqlite'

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
  const result = spawnSync(command, args, { cwd, encoding: 'utf8', timeout: 120_000 })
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
  git(repo, ['config', 'user.name', 'Qualified UI Tester'])
  git(repo, ['config', 'user.email', 'qualified-ui@example.test'])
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
  enableQualified: boolean,
): Promise<Server> {
  const port = await freePort()
  let output = ''
  const args = [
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
  ]
  if (enableQualified) args.push('--symbol-name-qualified')
  const child = spawn(binary, args, { stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true })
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
      // Not listening yet.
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

interface SymbolCandidateEntry {
  symbol_id: number
  name: string
  scheme: string
  kind: string
  lang: string
  container: string
}

type QualifiedOutcome =
  | 'complete'
  | 'truncated'
  | 'budget_exhausted'
  | 'missing_qualification_metadata'

interface SymbolQualifiedResponse {
  snapshot_id: string
  container: string
  name: string
  limit: number
  entries: SymbolCandidateEntry[]
  outcome: QualifiedOutcome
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
  location?: { path: string; role: string; line: number }
}

interface InjectedSymbol {
  id: number
  name: string
  scheme?: string
  kind?: string
  lang?: string
  container?: string | null
  key?: string
}

function injectSymbols(indexDir: string, generation: string, symbols: InjectedSymbol[]) {
  const dbPath = path.join(indexDir, 'generations', generation, 'index.sqlite')
  const db = new DatabaseSync(dbPath)
  try {
    db.exec('BEGIN')
    const stmt = db.prepare(
      "INSERT INTO symbols(id, scheme, key, raw_symbol, lang, name, kind, container, origin, confidence) VALUES(?, ?, ?, NULL, ?, ?, ?, ?, 'l1', 'exact')",
    )
    for (const symbol of symbols) {
      stmt.run(
        symbol.id,
        symbol.scheme ?? 'l1',
        symbol.key ?? `ui_qualified_key_${symbol.id}`,
        symbol.lang ?? 'c',
        symbol.name,
        symbol.kind ?? 'function',
        symbol.container ?? null,
      )
    }
    db.exec('COMMIT')
  } finally {
    db.close()
  }
}

async function qualifiedHttp(
  serverUrl: string,
  snapshot: string,
  container: string,
  name: string,
): Promise<{ status: number; body: SymbolQualifiedResponse }> {
  const response = await fetch(
    `${serverUrl}/api/v1/symbols/name-qualified?snapshot_id=${encodeURIComponent(snapshot)}&container=${encodeURIComponent(container)}&name=${encodeURIComponent(name)}`,
  )
  return { status: response.status, body: (await response.json()) as SymbolQualifiedResponse }
}

async function locationHttp(
  serverUrl: string,
  snapshot: string,
  symbolId: number,
): Promise<{ status: number; body: SymbolLocationResponse }> {
  const response = await fetch(
    `${serverUrl}/api/v1/symbols/location?snapshot_id=${encodeURIComponent(snapshot)}&symbol_id=${symbolId}`,
  )
  return { status: response.status, body: (await response.json()) as SymbolLocationResponse }
}

function recordRequests(page: Page) {
  const qualified: URL[] = []
  const rawQualified: string[] = []
  const location: URL[] = []
  const file: URL[] = []
  const fallback: string[] = []
  page.on('request', (request) => {
    const raw = request.url()
    const url = new URL(raw)
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/symbols/name-qualified') {
      qualified.push(url)
      rawQualified.push(raw)
    }
    if (pathname === '/api/v1/symbols/location') location.push(url)
    if (pathname === '/api/v1/file') file.push(url)
    if (
      pathname === '/api/v1/symbols' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files' ||
      pathname === '/api/v1/symbols/name-prefix' ||
      pathname === '/api/v1/symbols/name-substring'
    ) {
      fallback.push(pathname)
    }
  })
  return { qualified, rawQualified, location, file, fallback }
}

function candidateTx(entry: SymbolCandidateEntry): string {
  return `${entry.name} · lang ${entry.lang || '—'} · ${entry.scheme} · container ${entry.container ?? '—'}`
}

async function expectRowsMatchBaseline(page: Page, baseline: SymbolQualifiedResponse) {
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(baseline.entries.length)
  expect(
    await page
      .locator('.symbol-qualified-hit')
      .evaluateAll((rows) => rows.map((row) => row.getAttribute('data-symbol-id'))),
  ).toEqual(baseline.entries.map((entry) => String(entry.symbol_id)))
  await expect(page.locator('.symbol-qualified-hit .ln')).toHaveText(
    baseline.entries.map((entry) => entry.kind),
  )
  await expect(page.locator('.symbol-qualified-hit .tx')).toHaveText(
    baseline.entries.map(candidateTx),
  )
  await expect(page.locator('.meta')).toContainText(
    `Qualified symbol · ${baseline.entries.length} symbols`,
  )
  await expect(page.locator('.meta')).toContainText(baseline.snapshot_id)
  if (baseline.outcome === 'truncated') {
    await expect(page.locator('.symbol-qualified-truncated')).toBeVisible()
    await expect(page.locator('.symbol-qualified-truncated')).toContainText(
      `showing the first ${baseline.limit}`,
    )
    await expect(page.locator('.symbol-qualified-truncated')).toContainText('no Load more')
  } else if (baseline.outcome === 'budget_exhausted') {
    await expect(page.locator('.symbol-qualified-budget')).toBeVisible()
    await expect(page.locator('.symbol-qualified-budget')).toContainText('4096')
    await expect(page.locator('.symbol-qualified-budget')).toContainText('unknown')
    await expect(page.locator('.symbol-qualified-budget')).toContainText('partial result')
    await expect(page.locator('.symbol-qualified-empty')).toHaveCount(0)
  } else if (baseline.outcome === 'missing_qualification_metadata') {
    await expect(page.locator('.symbol-qualified-missing')).toBeVisible()
    await expect(page.locator('.symbol-qualified-missing')).toContainText(
      'Qualification metadata missing',
    )
    await expect(page.locator('.symbol-qualified-missing')).toContainText(
      'not a complete no-match',
    )
    await expect(page.locator('.symbol-qualified-empty')).toHaveCount(0)
  } else if (baseline.entries.length === 0) {
    await expect(page.locator('.symbol-qualified-empty')).toBeVisible()
    await expect(page.locator('.symbol-qualified-empty')).toContainText(
      'No symbols match this container and name.',
    )
  }
  await expect(page.locator('.search-more')).toHaveCount(0)
}

test.describe.serial('real-server qualified symbol search and selected location', () => {
  let tempRoot = ''
  let repo = ''
  let index = ''
  let genA = ''
  let genB = ''
  let staticDir = ''
  let binary = ''
  let serverA: Server | undefined
  let serverB: Server | undefined
  let serverOff: Server | undefined

  test.beforeAll(async () => {
    binary = binaryPath()
    staticDir = path.join(repoRoot(), 'web', 'dist')
    if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
      throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
    }
    tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-symbol-qualified-real-'))
    repo = path.join(tempRoot, 'repo')
    index = path.join(tempRoot, 'index')
    initRepo(repo)
    write(repo, 'a_outer.py', 'class Outer:\n    def run(self):\n        return 1\n')
    write(repo, 'a_other.py', 'class Other:\n    def run(self):\n        return 2\n')
    write(
      repo,
      'a_unicode.py',
      'class Caf\u00e9:\n    def m\u00e9todo(self):\n        return 3\nclass Cafe:\n    def m\u00e9todo(self):\n        return 4\n',
    )
    write(repo, 'a_free.py', 'def free_symbol():\n    return 5\n')
    for (let position = 0; position < 21; position += 1) {
      write(
        repo,
        `over_${String(position).padStart(2, '0')}.py`,
        `class Over:\n    def tick(self):\n        return ${position}\n`,
      )
    }
    commitAll(repo, 'generation A')
    runChecked(binary, ['index', repo, '-o', index])
    genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
    injectSymbols(index, genA, [
      { id: 9501, name: 'x.y::z', container: 'Outer::Inner', lang: 'python', kind: 'method' },
      { id: 9502, name: 'shared_q', container: 'Outer', lang: 'python', kind: 'function' },
      { id: 9504, name: 'shared_q', container: 'Outer', lang: 'python', kind: 'variable' },
      { id: 9503, name: 'shared_q', container: 'Other', lang: 'python', kind: 'function' },
    ])

    // Generation B: move/add/remove real Git files and inject 4200 same-name
    // rows for the explicit 4096-row budget outcome (target after 4096).
    fs.rmSync(path.join(repo, 'a_other.py'))
    write(
      repo,
      'a_outer.py',
      'class Outer:\n    def run(self):\n        return 1\n    def added_b(self):\n        return 9\n',
    )
    write(repo, 'b_fresh.py', 'class Fresh:\n    def run(self):\n        return 7\n')
    commitAll(repo, 'generation B')
    runChecked(binary, ['index', repo, '-o', index])
    genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
    expect(genB).not.toBe(genA)
    const hotRows: InjectedSymbol[] = Array.from({ length: 4200 }, (_, i) => ({
      id: 100000 + i,
      name: 'hot',
      container: `Other${String(i).padStart(4, '0')}`,
    }))
    hotRows.push({ id: 110000, name: 'hot', container: 'Target' })
    injectSymbols(index, genB, hotRows)
    write(repo, 'dirty/dirty.py', 'class Dirty:\n    def run(self):\n        return 99\n')

    serverA = await startServer(binary, index, repo, genA, staticDir, true)
    serverB = await startServer(binary, index, repo, genB, staticDir, true)
    serverOff = await startServer(binary, index, repo, genA, staticDir, false)
  })

  test.afterAll(async () => {
    await stopServer(serverA?.child)
    await stopServer(serverB?.child)
    await stopServer(serverOff?.child)
    if (tempRoot) fs.rmSync(tempRoot, { recursive: true, force: true })
  })

  test('real Git two generations, four outcomes, Unicode/URL encoding, identities and location', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    expect(serverB).toBeDefined()
    expect(serverOff).toBeDefined()

    const baselineOuter = await qualifiedHttp(serverA!.url, genA, 'Outer', 'run')
    expect(baselineOuter.status).toBe(200)
    expect(baselineOuter.body.outcome).toBe('complete')
    expect(baselineOuter.body.entries).toHaveLength(1)
    expect(baselineOuter.body.entries[0].name).toBe('run')
    expect(baselineOuter.body.entries[0].container).toBe('Outer')
    expect(baselineOuter.body.entries[0].lang).toBe('python')

    // Wrong pin is typed 409 at HTTP and does not fall back to CURRENT/B.
    const wrongPin = await fetch(
      `${serverA!.url}/api/v1/symbols/name-qualified?snapshot_id=${encodeURIComponent(genB)}&container=Outer&name=run`,
    )
    expect(wrongPin.status).toBe(409)
    expect(((await wrongPin.json()) as { code?: string }).code).toBe('snapshot_mismatch')

    const requests = recordRequests(page)
    await page.goto(`${serverA!.url}/?q=run&mode=symbol-qualified&container=Outer`)
    await expectRowsMatchBaseline(page, baselineOuter.body)
    await expect(page.locator('#search-mode-symbol-qualified')).toBeEnabled()
    await expect(page.locator('#symbol-qualified-container')).toBeVisible()
    await expect(page.locator('#symbol-qualified-container')).toHaveValue('Outer')
    await expect(page.locator('#search')).toHaveValue('run')
    expect(requests.qualified).toHaveLength(1)
    expect([...requests.qualified[0].searchParams.keys()].sort()).toEqual([
      'container',
      'name',
      'snapshot_id',
    ])
    expect(requests.qualified[0].searchParams.get('snapshot_id')).toBe(genA)
    expect(requests.qualified[0].searchParams.get('container')).toBe('Outer')
    expect(requests.qualified[0].searchParams.get('name')).toBe('run')
    expect(requests.qualified[0].searchParams.has('limit')).toBe(false)
    expect(requests.rawQualified[0]).toContain('container=Outer')
    expect(requests.rawQualified[0]).toContain('name=run')
    expect(requests.rawQualified[0]).not.toContain('limit=')
    let url = new URL(page.url())
    expect(url.searchParams.get('q')).toBe('run')
    expect(url.searchParams.get('container')).toBe('Outer')
    expect(url.searchParams.get('mode')).toBe('symbol-qualified')
    expect(url.searchParams.get('snapshot_id')).toBeNull()
    // Explicit submit records the captured request pin in pinned history.
    await page.locator('#symbol-qualified-container').fill('Outer')
    await page.locator('#search').fill('run')
    await page.locator('#search').press('Enter')
    await expectRowsMatchBaseline(page, baselineOuter.body)
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)

    // Clicking the real parsed identity locates/opens its real file; Back
    // restores both inputs and the pinned result set without switching CURRENT.
    const outerId = baselineOuter.body.entries[0].symbol_id
    const loc = await locationHttp(serverA!.url, genA, outerId)
    expect(loc.body.status).toBe('located')
    expect(loc.body.location?.path).toBe('a_outer.py')
    await page.locator(`.symbol-qualified-hit[data-symbol-id="${outerId}"]`).click()
    await expect(page.locator('#editor')).toBeVisible()
    await expect(page.locator('#filebar')).toContainText('a_outer.py')
    await expect(page.locator('#symbol-location-context')).toHaveAttribute(
      'data-symbol-id',
      String(outerId),
    )
    expect(requests.location.at(-1)!.searchParams.get('snapshot_id')).toBe(genA)
    expect(requests.location.at(-1)!.searchParams.get('symbol_id')).toBe(String(outerId))
    expect(requests.file.at(-1)!.searchParams.get('path')).toBe('a_outer.py')
    await page.goBack()
    await expect(page.locator('.symbol-qualified-hit')).toHaveCount(1)
    await expect(page.locator('#symbol-qualified-container')).toHaveValue('Outer')
    await expect(page.locator('#search')).toHaveValue('run')
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)

    // Unicode/case literal + URL encoding once.
    const baselineCafe = await qualifiedHttp(serverA!.url, genA, 'Caf\u00e9', 'm\u00e9todo')
    expect(baselineCafe.body.outcome).toBe('complete')
    expect(baselineCafe.body.entries).toHaveLength(1)
    await page.goto(
      `${serverA!.url}/?q=${encodeURIComponent('m\u00e9todo')}&mode=symbol-qualified&container=${encodeURIComponent('Caf\u00e9')}`,
    )
    await expectRowsMatchBaseline(page, baselineCafe.body)
    expect(requests.qualified.at(-1)!.searchParams.get('container')).toBe('Caf\u00e9')
    expect(requests.qualified.at(-1)!.searchParams.get('name')).toBe('m\u00e9todo')
    expect(requests.rawQualified.at(-1)).toContain(
      `container=${encodeURIComponent('Caf\u00e9')}`,
    )
    expect(requests.rawQualified.at(-1)).toContain(
      `name=${encodeURIComponent('m\u00e9todo')}`,
    )
    const containerInput = page.locator('#symbol-qualified-container')
    const nameInput = page.locator('#search')
    await containerInput.fill('Cafe')
    await nameInput.fill('m\u00e9todo')
    await nameInput.press('Enter')
    const baselineCafeCase = await qualifiedHttp(serverA!.url, genA, 'Cafe', 'm\u00e9todo')
    await expectRowsMatchBaseline(page, baselineCafeCase.body)
    await containerInput.fill('Caf\u00e9')
    await nameInput.fill('metodo')
    await nameInput.press('Enter')
    await expect(page.locator('.symbol-qualified-empty')).toBeVisible()
    await expect(page.locator('.symbol-qualified-hit')).toHaveCount(0)

    // No `::`/`.` splitting or synthesis; exact stored container/name only.
    await containerInput.fill('Outer::Inner')
    await nameInput.fill('x.y::z')
    await nameInput.press('Enter')
    const literal = await qualifiedHttp(serverA!.url, genA, 'Outer::Inner', 'x.y::z')
    expect(literal.body.entries.map((entry) => entry.symbol_id)).toEqual([9501])
    await expectRowsMatchBaseline(page, literal.body)
    await containerInput.fill('Outer')
    await nameInput.fill('x.y::z')
    await nameInput.press('Enter')
    await expect(page.locator('.symbol-qualified-empty')).toBeVisible()

    // Same-name/same-container distinct identities: selecting preserves
    // candidates on no_readable and never merges IDs.
    await containerInput.fill('Outer')
    await nameInput.fill('shared_q')
    await nameInput.press('Enter')
    const shared = await qualifiedHttp(serverA!.url, genA, 'Outer', 'shared_q')
    expect(shared.body.entries.map((entry) => entry.symbol_id)).toEqual([9502, 9504])
    await expectRowsMatchBaseline(page, shared.body)
    const sharedUrl = page.url()
    await page.locator('.symbol-qualified-hit[data-symbol-id="9502"]').click()
    const noReadable = page.locator('.symbol-location-no-readable')
    await expect(noReadable).toBeVisible()
    await expect(noReadable).toContainText('The candidate list is preserved')
    await expect(page.locator('.symbol-qualified-hit')).toHaveCount(2)
    await expect(page.locator('#editor')).toBeHidden()
    expect(page.url()).toBe(sharedUrl)

    // Truncated and missing_qualification_metadata are distinct from empty.
    const truncated = await qualifiedHttp(serverA!.url, genA, 'Over', 'tick')
    expect(truncated.body.outcome).toBe('truncated')
    await page.goto(`${serverA!.url}/?q=tick&mode=symbol-qualified&container=Over`)
    await expectRowsMatchBaseline(page, truncated.body)
    await expect(page.locator('.symbol-qualified-truncated')).toContainText(
      'no Load more',
    )
    const missing = await qualifiedHttp(serverA!.url, genA, 'Outer', 'free_symbol')
    expect(missing.body.outcome).toBe('missing_qualification_metadata')
    expect(missing.body.entries).toEqual([])
    await page.goto(`${serverA!.url}/?q=free_symbol&mode=symbol-qualified&container=Outer`)
    await expectRowsMatchBaseline(page, missing.body)
    await expect(page.locator('.symbol-qualified-empty')).toHaveCount(0)

    // Budget exhausted (target strictly after 4200 same-name rows): browser
    // shows partial/unknown notice and never an empty/no-match state.
    const late = await qualifiedHttp(serverB!.url, genB, 'Target', 'hot')
    expect(late.status).toBe(200)
    expect(late.body.outcome).toBe('budget_exhausted')
    expect(late.body.entries).toEqual([])
    await page.goto(`${serverB!.url}/?q=hot&mode=symbol-qualified&container=Target`)
    await expectRowsMatchBaseline(page, late.body)
    await expect(page.locator('.symbol-qualified-budget')).toContainText('unknown')
    await expect(page.locator('.symbol-qualified-budget')).toContainText('partial result')
    const hitInside = await qualifiedHttp(serverB!.url, genB, 'Other0000', 'hot')
    expect(hitInside.body.outcome).toBe('budget_exhausted')
    expect(hitInside.body.entries).toHaveLength(1)
    await containerInput.fill('Other0000')
    await nameInput.fill('hot')
    await nameInput.press('Enter')
    await expectRowsMatchBaseline(page, hitInside.body)
    await expect(page.locator('.symbol-qualified-budget')).toBeVisible()

    // Generation B sees added/removed symbols; old A searcher/URL stays A.
    const bOuter = await qualifiedHttp(serverB!.url, genB, 'Outer', 'run')
    await page.goto(`${serverB!.url}/?q=run&mode=symbol-qualified&container=Outer`)
    await expectRowsMatchBaseline(page, bOuter.body)
    await containerInput.fill('Other')
    await nameInput.fill('run')
    await nameInput.press('Enter')
    await expect(page.locator('.symbol-qualified-empty')).toBeVisible()
    await containerInput.fill('Fresh')
    await nameInput.fill('run')
    await nameInput.press('Enter')
    const fresh = await qualifiedHttp(serverB!.url, genB, 'Fresh', 'run')
    await expectRowsMatchBaseline(page, fresh.body)
    await page.goto(`${serverA!.url}/?q=run&mode=symbol-qualified&container=Other`)
    const aOther = await qualifiedHttp(serverA!.url, genA, 'Other', 'run')
    expect(aOther.body.entries).toHaveLength(1)
    await expectRowsMatchBaseline(page, aOther.body)

    // Pinned old generation URL on server B never silently switches to B.
    const beforeOldPin = requests.qualified.length
    await page.goto(
      `${serverB!.url}/?q=run&mode=symbol-qualified&container=Outer&snapshot_id=${encodeURIComponent(genA)}`,
    )
    await expect(page.locator('.snapshot-unavailable')).toBeVisible()
    await expect(page.locator('.symbol-qualified-hit')).toHaveCount(0)
    await page.waitForTimeout(150)
    expect(requests.qualified.length).toBe(beforeOldPin)

    // Default server without --symbol-name-qualified: hidden/disabled option,
    // typed unavailable UI and zero qualified/location/fallback requests.
    const offRequests = recordRequests(page)
    await page.goto(`${serverOff!.url}/?q=run&mode=symbol-qualified&container=Outer`)
    const unavailable = page.locator('.symbol-qualified-unavailable')
    await expect(unavailable).toBeVisible()
    await expect(unavailable).toContainText('features.symbol_name_qualified_top_k')
    await expect(unavailable).toContainText('--symbol-name-qualified')
    await expect(unavailable).toContainText('features.symbol_location_by_id')
    await expect(unavailable).toContainText('no fallback')
    await expect(page.locator('#search-mode-symbol-qualified')).toBeDisabled()
    expect(
      await page.locator('#search-mode-symbol-qualified').evaluate(
        (el: HTMLOptionElement) => ({ hidden: el.hidden, text: el.textContent }),
      ),
    ).toEqual({ hidden: true, text: 'Qualified symbol' })
    await expect(page.locator('#symbol-qualified-container')).toBeHidden()
    await page.waitForTimeout(150)
    expect(offRequests.qualified).toHaveLength(0)
    expect(offRequests.location).toHaveLength(0)
    expect(offRequests.fallback).toEqual([])

    // Delayed old qualified response cannot overwrite a newer query.
    let releaseOld!: () => void
    let markOldStarted!: () => void
    const oldGate = new Promise<void>((resolve) => {
      releaseOld = resolve
    })
    const oldStarted = new Promise<void>((resolve) => {
      markOldStarted = resolve
    })
    let holdOld = true
    await page.route('**/api/v1/symbols/name-qualified**', async (route) => {
      const requestUrl = new URL(route.request().url())
      if (
        holdOld &&
        requestUrl.searchParams.get('container') === 'Outer' &&
        requestUrl.searchParams.get('name') === 'run'
      ) {
        holdOld = false
        markOldStarted()
        await oldGate
      }
      await route.fallback()
    })
    await page.goto(`${serverA!.url}/?q=run&mode=symbol-qualified&container=Outer`)
    await oldStarted
    await expect(page.locator('.loading')).toContainText('Searching…')
    await containerInput.fill('Over')
    await nameInput.fill('tick')
    await nameInput.press('Enter')
    await expect(page.locator('.symbol-qualified-hit')).toHaveCount(20)
    await expect(page.locator('.symbol-qualified-truncated')).toBeVisible()
    releaseOld()
    await page.waitForTimeout(200)
    await expect(page.locator('.symbol-qualified-hit')).toHaveCount(20)
    await expect(page.locator('.symbol-qualified-truncated')).toBeVisible()
    await expect(page.locator('.meta')).toContainText('truncated at 20')
    await expect(page.locator('.symbol-qualified-hit[data-symbol-id="9501"]')).toHaveCount(0)
    expect(requests.fallback).toEqual([])
  })
})
