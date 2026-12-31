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
  git(repo, ['config', 'user.name', 'Symbol Substring UI Tester'])
  git(repo, ['config', 'user.email', 'symbol-substring-ui@example.test'])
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
  enableSubstring: boolean,
  portArg?: number,
): Promise<Server> {
  const port = portArg ?? (await freePort())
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
  if (enableSubstring) args.push('--symbol-name-substring')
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

interface SymbolCandidateEntry {
  symbol_id: number
  name: string
  scheme: string
  kind: string
  lang: string
  container: string | null
}

type SubstringOutcome = 'complete' | 'truncated' | 'budget_exhausted'

interface SymbolSubstringResponse {
  snapshot_id: string
  substring: string
  limit: number
  entries: SymbolCandidateEntry[]
  outcome: SubstringOutcome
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
        symbol.key ?? `ui_sub_key_${symbol.id}`,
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

async function substringHttp(
  serverUrl: string,
  snapshot: string,
  substring: string,
): Promise<{ status: number; body: SymbolSubstringResponse }> {
  const response = await fetch(
    `${serverUrl}/api/v1/symbols/name-substring?snapshot_id=${encodeURIComponent(snapshot)}&substring=${encodeURIComponent(substring)}`,
  )
  return {
    status: response.status,
    body: (await response.json()) as SymbolSubstringResponse,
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
  const substring: URL[] = []
  const rawSubstring: string[] = []
  const location: URL[] = []
  const file: URL[] = []
  const prefix: URL[] = []
  const fallback: string[] = []
  page.on('request', (request) => {
    const raw = request.url()
    const url = new URL(raw)
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/symbols/name-substring') {
      substring.push(url)
      rawSubstring.push(raw)
    }
    if (pathname === '/api/v1/symbols/location') location.push(url)
    if (pathname === '/api/v1/file') file.push(url)
    if (pathname === '/api/v1/symbols/name-prefix') prefix.push(url)
    if (
      pathname === '/api/v1/symbols' ||
      pathname === '/api/v1/search' ||
      pathname === '/api/v1/files'
    ) {
      fallback.push(pathname)
    }
  })
  return { substring, rawSubstring, location, file, prefix, fallback }
}

function candidateTx(entry: SymbolCandidateEntry): string {
  return `${entry.name} · lang ${entry.lang || '—'} · ${entry.scheme} · container ${entry.container ?? '—'}`
}

async function expectRowsMatchBaseline(page: Page, baseline: SymbolSubstringResponse) {
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(baseline.entries.length)
  expect(
    await page
      .locator('.symbol-substring-hit')
      .evaluateAll((rows) => rows.map((row) => row.getAttribute('data-symbol-id'))),
  ).toEqual(baseline.entries.map((entry) => String(entry.symbol_id)))
  await expect(page.locator('.symbol-substring-hit .ln')).toHaveText(
    baseline.entries.map((entry) => entry.kind),
  )
  await expect(page.locator('.symbol-substring-hit .tx')).toHaveText(
    baseline.entries.map(candidateTx),
  )
  await expect(page.locator('.meta')).toContainText(
    `Symbol substring · ${baseline.entries.length} symbols`,
  )
  await expect(page.locator('.meta')).toContainText(baseline.snapshot_id)
  if (baseline.outcome === 'truncated') {
    await expect(page.locator('.symbol-substring-truncated')).toBeVisible()
    await expect(page.locator('.symbol-substring-truncated')).toContainText(
      `showing the first ${baseline.limit}`,
    )
    await expect(page.locator('.symbol-substring-truncated')).toContainText(
      'More symbols match this name substring',
    )
    await expect(page.locator('.symbol-substring-budget')).toHaveCount(0)
    await expect(page.locator('.symbol-substring-empty')).toHaveCount(0)
  } else if (baseline.outcome === 'budget_exhausted') {
    await expect(page.locator('.symbol-substring-budget')).toBeVisible()
    await expect(page.locator('.symbol-substring-budget')).toContainText(
      'Scan budget exhausted',
    )
    await expect(page.locator('.symbol-substring-budget')).toContainText(
      'more matches may still exist',
    )
    await expect(page.locator('.symbol-substring-budget')).toContainText(
      'partial result',
    )
    await expect(page.locator('.symbol-substring-budget')).toContainText(
      'no automatic rescan',
    )
    await expect(page.locator('.symbol-substring-budget')).toContainText(
      'no Load more',
    )
    await expect(page.locator('.symbol-substring-truncated')).toHaveCount(0)
    await expect(page.locator('.symbol-substring-empty')).toHaveCount(0)
  } else if (baseline.entries.length === 0) {
    await expect(page.locator('.symbol-substring-empty')).toBeVisible()
    await expect(page.locator('.symbol-substring-empty')).toContainText(
      'No symbols match this name substring.',
    )
    await expect(page.locator('.symbol-substring-budget')).toHaveCount(0)
    await expect(page.locator('.symbol-substring-truncated')).toHaveCount(0)
  } else {
    await expect(page.locator('.symbol-substring-empty')).toHaveCount(0)
    await expect(page.locator('.symbol-substring-budget')).toHaveCount(0)
    await expect(page.locator('.symbol-substring-truncated')).toHaveCount(0)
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

const COMMON_ENTRIES: InjectedSymbol[] = [
  { id: 9001, name: 'sub_common', scheme: 'l1', kind: 'function', lang: 'c', container: null },
  { id: 9002, name: 'sub_common', scheme: 'scip', kind: 'external', lang: '', container: null },
  { id: 9003, name: 'sub_common', scheme: 'l1', kind: 'variable', lang: 'c', container: 'Outer' },
  { id: 9004, name: 'sub_common', scheme: 'l1', kind: 'method', lang: 'cpp', container: 'ClassDup' },
]

const LITERAL_ENTRIES: InjectedSymbol[] = [
  { id: 9101, name: 'lit_%_*+_标记', scheme: 'l1', kind: 'function', lang: 'c' },
  { id: 9102, name: '  spaced_标记  ', scheme: 'l1', kind: 'variable', lang: 'c' },
  { id: 9103, name: 'café_标记', scheme: 'l1', kind: 'function', lang: 'c' },
  { id: 9104, name: 'cafe\u0301_标记', scheme: 'l1', kind: 'function', lang: 'c' },
]

test.describe.serial('real-server symbol substring search and selected location', () => {
  let tempRoot = ''
  let repo = ''
  let index = ''
  let genA = ''
  let genB = ''
  let genC = ''
  let staticDir = ''
  let binary = ''
  let serverA: Server | undefined
  let serverB: Server | undefined
  let serverC: Server | undefined
  let serverOff: Server | undefined

  test.beforeAll(async () => {
    binary = binaryPath()
    staticDir = path.join(repoRoot(), 'web', 'dist')
    if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
      throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
    }
    tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-symbol-substring-real-'))
    repo = path.join(tempRoot, 'repo')
    index = path.join(tempRoot, 'index')
    initRepo(repo)
    write(repo, 'src/dual_a.c', '// dual a\nint shared_name(void) { return 1; }\n')
    write(repo, 'src/dual_b.c', '// dual b 1\n// dual b 2\nint shared_name(void) { return 2; }\n')
    write(repo, 'include/api.h', '/* public api */\nint common_decl(int x);\n')
    write(repo, 'src/common_impl.c', '/* impl */\nint common_decl(int x) { return x + 1; }\n')
    write(repo, 'src/rename_me.c', 'int rename_me(void) { return 1; }\n')
    write(repo, 'src/remove_me.c', 'int remove_me(void) { return 2; }\n')
    write(repo, 'seed.c', 'int seed_symbol(void) { return 0; }\n')
    commitAll(repo, 'generation A')
    runChecked(binary, ['index', repo, '-o', index])
    genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
    injectSymbols(index, genA, [...COMMON_ENTRIES, ...LITERAL_ENTRIES])

    // Generation B: move dual_b/rename_me, remove remove_me, add added_only,
    // and inject 18 extra substring matches after the common four identities.
    fs.mkdirSync(path.join(repo, 'src', 'moved'), { recursive: true })
    fs.renameSync(path.join(repo, 'src', 'dual_b.c'), path.join(repo, 'src', 'moved', 'dual_b_b.c'))
    fs.renameSync(path.join(repo, 'src', 'rename_me.c'), path.join(repo, 'src', 'moved', 'rename_me.c'))
    fs.rmSync(path.join(repo, 'src', 'remove_me.c'))
    write(repo, 'src/added.c', 'int added_only(void) { return 5; }\n')
    commitAll(repo, 'generation B move/remove/add')
    runChecked(binary, ['index', repo, '-o', index])
    genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
    expect(genB).not.toBe(genA)
    const extraMatches: InjectedSymbol[] = Array.from({ length: 18 }, (_, i) => ({
      id: 9200 + i,
      name: `sub_common_extra_${String(i).padStart(2, '0')}`,
      scheme: 'l1',
      kind: 'function',
      lang: 'c',
    }))
    injectSymbols(index, genB, [...COMMON_ENTRIES, ...extraMatches])

    // Generation C: keep the same common four identities, add 4092 non-matching
    // noise rows after them and one late match strictly outside the 4096-row
    // scan budget.
    write(
      repo,
      'seed.c',
      'int seed_symbol(void) { return 0; }\nint gen_c_marker(void) { return 7; }\n',
    )
    commitAll(repo, 'generation C budget fixture')
    runChecked(binary, ['index', repo, '-o', index])
    genC = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
    expect(genC).not.toBe(genB)
    const noise: InjectedSymbol[] = Array.from({ length: 4092 }, (_, i) => ({
      id: 100000 + i,
      name: `zzz_noise_${String(i).padStart(4, '0')}`,
      scheme: 'l1',
      kind: 'function',
      lang: 'c',
    }))
    injectSymbols(index, genC, [
      ...COMMON_ENTRIES,
      ...noise,
      {
        id: 110000,
        name: 'zzz_zz_late_secret',
        scheme: 'l1',
        kind: 'function',
        lang: 'c',
      },
    ])

    // Dirty worktree after all pinned generations: never visible through A/B/C.
    write(repo, 'dirty/dirty_only.c', 'int dirty_only(void) { return 9; }\n')
    write(
      repo,
      'src/dual_a.c',
      '// dirty edit\nint shared_name(void) { return 99; }\nint dirty_extra(void) { return 100; }\n',
    )

    serverA = await startServer(binary, index, repo, genA, staticDir, true)
    serverB = await startServer(binary, index, repo, genB, staticDir, true)
    serverC = await startServer(binary, index, repo, genC, staticDir, true)
    serverOff = await startServer(binary, index, repo, genA, staticDir, false)
  })

  test.afterAll(async () => {
    await stopServer(serverA?.child)
    await stopServer(serverB?.child)
    await stopServer(serverC?.child)
    await stopServer(serverOff?.child)
    if (tempRoot) fs.rmSync(tempRoot, { recursive: true, force: true })
  })

  test('real three outcomes share the same four candidates, and budget_exhausted with empty entries is not no-match', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    expect(serverB).toBeDefined()
    expect(serverC).toBeDefined()

    const a = await substringHttp(serverA!.url, genA, 'sub_common')
    expect(a.status).toBe(200)
    expect(a.body.snapshot_id).toBe(genA)
    expect(a.body.substring).toBe('sub_common')
    expect(a.body.limit).toBe(20)
    expect(a.body.outcome).toBe('complete')
    expect(a.body.entries).toHaveLength(4)
    expect(a.body.entries.map((entry) => entry.symbol_id)).toEqual([
      9001, 9002, 9003, 9004,
    ])
    expect(a.body.entries.every((entry) => entry.name === 'sub_common')).toBe(true)

    const b = await substringHttp(serverB!.url, genB, 'sub_common')
    expect(b.status).toBe(200)
    expect(b.body.outcome).toBe('truncated')
    expect(b.body.limit).toBe(20)
    expect(b.body.entries).toHaveLength(20)
    expect(b.body.entries.slice(0, 4)).toEqual(a.body.entries)
    expect(b.body.entries.slice(4).every((entry) => entry.name.startsWith('sub_common_extra_'))).toBe(true)

    const c = await substringHttp(serverC!.url, genC, 'sub_common')
    expect(c.status).toBe(200)
    expect(c.body.outcome).toBe('budget_exhausted')
    expect(c.body.limit).toBe(20)
    expect(c.body.entries).toHaveLength(4)
    expect(c.body.entries).toEqual(a.body.entries)

    // Budget exhausted with ZERO entries while a real match exists outside the
    // budget: direct old symbol API proves zzz_zz_late_secret exists in genC.
    const late = await substringHttp(serverC!.url, genC, 'late_secret')
    expect(late.status).toBe(200)
    expect(late.body.outcome).toBe('budget_exhausted')
    expect(late.body.entries).toEqual([])
    // The #103 prefix route has no 4096-row scan budget and proves the same
    // orphan identity exists in this exact pinned snapshot.
    const latePrefix = await fetch(
      `${serverC!.url}/api/v1/symbols/name-prefix?snapshot_id=${encodeURIComponent(genC)}&prefix=${encodeURIComponent('zzz_zz_late_secret')}`,
    )
    expect(latePrefix.status).toBe(200)
    const latePrefixJson = (await latePrefix.json()) as {
      entries: Array<{ symbol_id: number; name: string }>
    }
    expect(latePrefixJson.entries.some((entry) => entry.name === 'zzz_zz_late_secret')).toBe(true)
    const aLate = await substringHttp(serverA!.url, genA, 'late_secret')
    expect(aLate.body.outcome).toBe('complete')
    expect(aLate.body.entries).toEqual([])

    // Browser generation A: complete with the four same-name identities.
    const requestsA = recordRequests(page)
    await page.goto(`${serverA!.url}/?q=sub_common&mode=symbol-substring`)
    await expectRowsMatchBaseline(page, a.body)
    expect(requestsA.substring).toHaveLength(1)
    expect([...requestsA.substring[0].searchParams.keys()].sort()).toEqual([
      'snapshot_id',
      'substring',
    ])
    expect(requestsA.substring[0].searchParams.get('snapshot_id')).toBe(genA)
    expect(requestsA.substring[0].searchParams.get('substring')).toBe('sub_common')
    expect(requestsA.substring[0].searchParams.has('limit')).toBe(false)
    expect(requestsA.rawSubstring[0]).toContain('substring=sub_common')
    expect(requestsA.rawSubstring[0]).not.toContain('limit=')
    expect(requestsA.location).toHaveLength(0)
    let url = new URL(page.url())
    expect(url.searchParams.get('q')).toBe('sub_common')
    expect(url.searchParams.get('mode')).toBe('symbol-substring')
    expect(url.searchParams.get('snapshot_id')).toBeNull()

    // Selecting an injected identity with no location preserves all four rows
    // and the pinned search URL; it never falls back to another snapshot.
    const searchUrl = page.url()
    await page.locator('.symbol-substring-hit[data-symbol-id="9001"]').click()
    await expect(page.locator('.symbol-location-no-readable')).toBeVisible()
    await expect(page.locator('.symbol-location-no-readable')).toHaveAttribute(
      'data-location-status',
      'no_readable_location',
    )
    await expect(page.locator('.symbol-substring-hit')).toHaveCount(4)
    await expect(page.locator('#editor')).toBeHidden()
    expect(page.url()).toBe(searchUrl)
    expect(requestsA.location).toHaveLength(1)
    expect(requestsA.location[0].searchParams.get('snapshot_id')).toBe(genA)
    expect(requestsA.location[0].searchParams.get('symbol_id')).toBe('9001')

    // Browser generation B: truncated with the first four identities identical.
    await page.goto(`${serverB!.url}/?q=sub_common&mode=symbol-substring`)
    await expectRowsMatchBaseline(page, b.body)
    expect(
      await page
        .locator('.symbol-substring-hit')
        .evaluateAll((rows) => rows.slice(0, 4).map((row) => Number(row.getAttribute('data-symbol-id')))),
    ).toEqual([9001, 9002, 9003, 9004])
    await page.locator('#search').fill('no_such_substring_zzz')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.symbol-substring-empty')).toBeVisible()
    await expect(page.locator('.symbol-substring-hit')).toHaveCount(0)
    await expect(page.locator('.symbol-substring-budget')).toHaveCount(0)

    // Browser generation C: budget_exhausted with the same four candidates.
    await page.goto(`${serverC!.url}/?q=sub_common&mode=symbol-substring`)
    await expectRowsMatchBaseline(page, c.body)
    await expect(page.locator('.symbol-substring-hit')).toHaveCount(4)
    await page.locator('#search').fill('late_secret')
    await page.locator('#search').press('Enter')
    await expectRowsMatchBaseline(page, late.body)
    await expect(page.locator('.symbol-substring-hit')).toHaveCount(0)
    await expect(page.locator('.symbol-substring-budget')).toBeVisible()
    await expect(page.locator('.symbol-substring-empty')).toHaveCount(0)
    await expect(page.locator('.symbol-substring-error')).toHaveCount(0)
    url = new URL(page.url())
    expect(url.searchParams.get('q')).toBe('late_secret')
    expect(url.searchParams.get('mode')).toBe('symbol-substring')
    expect(url.searchParams.get('snapshot_id')).toBe(genC)
  })

  test('real same-name jump, raw role, literal Unicode/space encoding and two-generation isolation', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    expect(serverB).toBeDefined()
    expect(serverC).toBeDefined()

    // Same-name two real source definitions, distinct IDs and paths.
    const shared = await substringHttp(serverA!.url, genA, 'shared_name')
    expect(shared.body.outcome).toBe('complete')
    expect(shared.body.entries).toHaveLength(2)
    expect(shared.body.entries[0].name).toBe('shared_name')
    expect(shared.body.entries[1].name).toBe('shared_name')
    expect(shared.body.entries[0].symbol_id).not.toBe(shared.body.entries[1].symbol_id)
    const locs = await Promise.all(
      shared.body.entries.map((entry) =>
        locationHttp(serverA!.url, genA, entry.symbol_id),
      ),
    )
    expect(locs.map((location) => location.status)).toEqual([200, 200])
    expect(locs.map((location) => location.body.status)).toEqual([
      'located',
      'located',
    ])
    expect(locs.map((location) => location.body.location!.path)).toEqual([
      'src/dual_a.c',
      'src/dual_b.c',
    ])
    expect(locs.map((location) => location.body.location!.line)).toEqual([2, 3])

    // Raw declaration role for a real header declaration.
    const decl = await substringHttp(serverA!.url, genA, 'common_decl')
    expect(decl.body.entries).toHaveLength(2)
    const declLocs = await Promise.all(
      decl.body.entries.map((entry) =>
        locationHttp(serverA!.url, genA, entry.symbol_id),
      ),
    )
    const declIndex = declLocs.findIndex(
      (location) => location.body.location?.path === 'include/api.h',
    )
    expect(declIndex).toBeGreaterThanOrEqual(0)
    expect(declLocs[declIndex].body.location!.role).toBe('declaration')

    const observed = recordRequests(page)
    await page.goto(`${serverA!.url}/?q=shared_name&mode=symbol-substring`)
    await expectRowsMatchBaseline(page, shared.body)
    expect(observed.location).toHaveLength(0)

    // Click first same-name identity: one #105 request with candidate pin/id
    // opens its own file/line with the candidate pin.
    const first = shared.body.entries[0]
    const firstLoc = locs[0].body.location!
    await page
      .locator(`.symbol-substring-hit[data-symbol-id="${first.symbol_id}"]`)
      .click()
    await expect(page.locator('#editor')).toBeVisible()
    await expect(page.locator('#filebar')).toContainText(firstLoc.path)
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
      observed.file.some(
        (request) =>
          request.searchParams.get('path') === firstLoc.path &&
          request.searchParams.get('snapshot_id') === genA,
      ),
    ).toBe(true)
    expect(await selectedEditorLine1(page)).toBe(firstLoc.line)
    let url = new URL(page.url())
    expect(url.searchParams.get('path')).toBe(firstLoc.path)
    expect(url.searchParams.get('line')).toBe(String(firstLoc.line))
    expect(url.searchParams.get('snapshot_id')).toBe(genA)

    // Back restores candidates; the second same-name identity opens its own
    // path and line.
    await page.goBack()
    await expectRowsMatchBaseline(page, shared.body)
    await expect(page.locator('#search')).toHaveValue('shared_name')
    const second = shared.body.entries[1]
    const secondLoc = locs[1].body.location!
    expect(secondLoc.path).not.toBe(firstLoc.path)
    await page
      .locator(`.symbol-substring-hit[data-symbol-id="${second.symbol_id}"]`)
      .click()
    await expect(page.locator('#filebar')).toContainText(secondLoc.path)
    await expect(
      page.locator('#symbol-location-context .symbol-location-role'),
    ).toHaveText('definition')
    await expect(page.locator('#symbol-location-context')).toHaveAttribute(
      'data-symbol-id',
      String(second.symbol_id),
    )
    expect(await selectedEditorLine1(page)).toBe(secondLoc.line)
    expect(observed.location).toHaveLength(2)
    expect(observed.location[1].searchParams.get('snapshot_id')).toBe(genA)
    expect(observed.location[1].searchParams.get('symbol_id')).toBe(
      String(second.symbol_id),
    )

    // Declaration raw role is preserved in the real browser file view.
    await page.locator('#search').fill('common_decl')
    await page.locator('#search').press('Enter')
    await expectRowsMatchBaseline(page, decl.body)
    const declEntry = decl.body.entries[declIndex]
    const declLoc = declLocs[declIndex].body.location!
    await page
      .locator(`.symbol-substring-hit[data-symbol-id="${declEntry.symbol_id}"]`)
      .click()
    await expect(page.locator('#filebar')).toContainText('include/api.h')
    await expect(
      page.locator('#symbol-location-context .symbol-location-role'),
    ).toHaveText('declaration')
    expect(await selectedEditorLine1(page)).toBe(declLoc.line)

    // Literal special characters, spaces and Unicode NFC/NFD are sent verbatim
    // once-encoded and returned in API order.
    for (const literal of ['%_*+', '  spaced_标记  ', 'café_标记', 'cafe\u0301_标记']) {
      const baseline = await substringHttp(serverA!.url, genA, literal)
      expect(baseline.status).toBe(200)
      expect(baseline.body.substring).toBe(literal)
      await page.locator('#search').fill(literal)
      await page.locator('#search').press('Enter')
      await expectRowsMatchBaseline(page, baseline.body)
      expect(observed.substring.at(-1)!.searchParams.get('substring')).toBe(literal)
      expect(observed.substring.at(-1)!.searchParams.has('limit')).toBe(false)
      expect(observed.rawSubstring.at(-1)).toContain(
        `substring=${encodeURIComponent(literal)}`,
      )
      await expect(page.locator('#search')).toHaveValue(literal)
    }
    const composed = await substringHttp(serverA!.url, genA, 'café_标记')
    const decomposed = await substringHttp(serverA!.url, genA, 'cafe\u0301_标记')
    expect(composed.body.entries.map((entry) => entry.symbol_id)).toEqual([9103])
    expect(decomposed.body.entries.map((entry) => entry.symbol_id)).toEqual([9104])
    expect(observed.fallback).toEqual([])

    // Two fixed generations: B rename/remove/add differs from A; dirty
    // worktree is invisible to both; CURRENT is already genC.
    for (const [server, snapshot, label] of [
      [serverA!, genA, 'A'],
      [serverB!, genB, 'B'],
    ] as const) {
      const dirty = await substringHttp(server.url, snapshot, 'dirty_only')
      expect(dirty.body.outcome, label).toBe('complete')
      expect(dirty.body.entries, label).toEqual([])
      const rename = await substringHttp(server.url, snapshot, 'rename_me')
      expect(
        rename.body.entries.some((entry) => entry.name === 'rename_me'),
        label,
      ).toBe(true)
    }
    // Generation C is the large budget fixture: it never claims complete for
    // a no-hit query, but still returns an early real match with an explicit
    // partial budget_exhausted state.
    const cDirty = await substringHttp(serverC!.url, genC, 'dirty_only')
    expect(cDirty.body.outcome).toBe('budget_exhausted')
    expect(cDirty.body.entries).toEqual([])
    const cRename = await substringHttp(serverC!.url, genC, 'rename_me')
    expect(cRename.body.outcome).toBe('budget_exhausted')
    expect(cRename.body.entries.some((entry) => entry.name === 'rename_me')).toBe(true)
    const aRemove = await substringHttp(serverA!.url, genA, 'remove_me')
    const bRemove = await substringHttp(serverB!.url, genB, 'remove_me')
    expect(aRemove.body.entries.some((entry) => entry.name === 'remove_me')).toBe(true)
    expect(bRemove.body.outcome).toBe('complete')
    expect(bRemove.body.entries).toEqual([])
    const aAdded = await substringHttp(serverA!.url, genA, 'added_only')
    const bAdded = await substringHttp(serverB!.url, genB, 'added_only')
    expect(aAdded.body.outcome).toBe('complete')
    expect(aAdded.body.entries).toEqual([])
    expect(bAdded.body.entries.some((entry) => entry.name === 'added_only')).toBe(true)
    const bRename = await substringHttp(serverB!.url, genB, 'rename_me')
    const bRenameLoc = await locationHttp(
      serverB!.url,
      genB,
      bRename.body.entries.find((entry) => entry.name === 'rename_me')!.symbol_id,
    )
    expect(bRenameLoc.body.location!.path).toBe('src/moved/rename_me.c')
    const aRename = await substringHttp(serverA!.url, genA, 'rename_me')
    const aRenameLoc = await locationHttp(
      serverA!.url,
      genA,
      aRename.body.entries.find((entry) => entry.name === 'rename_me')!.symbol_id,
    )
    expect(aRenameLoc.body.location!.path).toBe('src/rename_me.c')

    // Wrong/cross pin is typed 409; browser deep link with another generation's
    // pin is unavailable and issues zero substring/location/fallback requests.
    const wrong = await fetch(
      `${serverA!.url}/api/v1/symbols/name-substring?snapshot_id=${encodeURIComponent(genB)}&substring=shared_name`,
    )
    expect(wrong.status).toBe(409)
    expect(((await wrong.json()) as { code: string }).code).toBe('snapshot_mismatch')
    const substringCountBefore = observed.substring.length
    const locationCountBefore = observed.location.length
    const fallbackCountBefore = observed.fallback.length
    await page.goto(
      `${serverA!.url}/?q=shared_name&mode=symbol-substring&snapshot_id=${encodeURIComponent(genB)}`,
    )
    await expect(page.locator('.snapshot-unavailable')).toBeVisible()
    await expect(page.locator('.snapshot-unavailable')).toContainText(
      'No fallback to the current snapshot',
    )
    const pinnedOldUrl = page.url()
    await page.locator('#search').fill('panic')
    await page.locator('#search').press('Enter')
    await page.waitForTimeout(150)
    expect(observed.substring).toHaveLength(substringCountBefore)
    expect(observed.location).toHaveLength(locationCountBefore)
    expect(observed.fallback).toHaveLength(fallbackCountBefore)
    expect(page.url()).toBe(pinnedOldUrl)
  })

  test('real capability-off default, prefix/suggestions regression, delayed responses and failure retry', async ({
    page,
  }) => {
    expect(serverOff).toBeDefined()
    expect(serverA).toBeDefined()

    // Default server without --symbol-name-substring: capability false, option
    // hidden/disabled, deep link unavailable with zero substring/location/
    // fallback requests; existing symbol prefix mode still works.
    const offCaps = await fetch(`${serverOff!.url}/api/v1/capabilities`)
    const capsJson = (await offCaps.json()) as {
      features?: { symbol_name_substring_top_k?: boolean }
    }
    expect(capsJson.features?.symbol_name_substring_top_k).toBe(false)
    const offRequests = recordRequests(page)
    await page.goto(`${serverOff!.url}/?q=shared_name&mode=symbol-substring`)
    const unavailable = page.locator('.symbol-substring-unavailable')
    await expect(unavailable).toBeVisible()
    await expect(unavailable).toContainText(
      'Symbol substring search is unavailable on this server.',
    )
    await expect(unavailable).toContainText('features.symbol_name_substring_top_k')
    await expect(unavailable).toContainText('features.symbol_location_by_id')
    await expect(unavailable).toContainText('no fallback')
    await expect(page.locator('#search-mode-symbol-substring')).toBeDisabled()
    expect(
      await page.locator('#search-mode-symbol-substring').evaluate(
        (el: HTMLOptionElement) => ({ hidden: el.hidden, text: el.textContent }),
      ),
    ).toEqual({ hidden: true, text: 'Symbol substring' })
    await page.waitForTimeout(150)
    expect(offRequests.substring).toHaveLength(0)
    expect(offRequests.location).toHaveLength(0)
    expect(offRequests.fallback).toEqual([])
    expect(new URL(page.url()).searchParams.get('mode')).toBe('symbol-substring')

    // Existing #106 explicit prefix and #107 suggestions still work on the
    // server where substring is disabled.
    await page.locator('#search').fill('')
    await page.selectOption('#search-mode', 'symbol-prefix')
    await page.locator('#search').focus()
    await page.locator('#search').fill('shared')
    await expect(page.locator('.symbol-prefix-suggestion')).toHaveCount(2)
    expect(offRequests.prefix.some((request) => request.searchParams.get('limit') === '8')).toBe(true)
    await page.locator('#search').fill('shared')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.symbol-prefix-hit')).toHaveCount(2)
    const explicitPrefix = offRequests.prefix.at(-1)!
    expect([...explicitPrefix.searchParams.keys()].sort()).toEqual([
      'prefix',
      'snapshot_id',
    ])
    expect(offRequests.substring).toHaveLength(0)

    // Controlled real-TCP delays + file failure retry on enabled server A.
    await page.goto(`${serverA!.url}/?q=shared_name&mode=symbol-substring`)
    await expect(page.locator('.symbol-substring-hit')).toHaveCount(2)
    const requests = recordRequests(page)
    const baseline = await substringHttp(serverA!.url, genA, 'shared_name')
    const first = baseline.body.entries[0]
    const second = baseline.body.entries[1]
    const locations = await Promise.all([
      locationHttp(serverA!.url, genA, first.symbol_id),
      locationHttp(serverA!.url, genA, second.symbol_id),
    ])
    const firstPath = locations[0].body.location!.path
    const secondPath = locations[1].body.location!.path
    expect(firstPath).not.toBe(secondPath)

    interface Gate {
      promise: Promise<void>
      release: () => void
      started: Promise<void>
      markStarted: () => void
    }
    const makeGate = (): Gate => {
      let release!: () => void
      let markStarted!: () => void
      const promise = new Promise<void>((resolve) => {
        release = resolve
      })
      const started = new Promise<void>((resolve) => {
        markStarted = resolve
      })
      return { promise, release, started, markStarted }
    }

    // 1) Delayed first page cancelled by empty-draft mode switch; late response
    // cannot revive rows or trigger location.
    const firstPageGate = makeGate()
    let holdFirstPage = true
    await page.route('**/api/v1/symbols/name-substring**', async (route) => {
      const url = new URL(route.request().url())
      if (holdFirstPage && url.searchParams.get('substring') === 'slow_cancel') {
        holdFirstPage = false
        firstPageGate.markStarted()
        await firstPageGate.promise
      }
      await route.fallback()
    })
    await page.locator('#search').fill('slow_cancel')
    await page.locator('#search').press('Enter')
    await firstPageGate.started
    await expect(page.locator('.loading')).toContainText('Searching…')
    const submittedUrl = page.url()
    const historyBefore = await page.evaluate(() => history.length)
    await page.locator('#search').fill('')
    await page.selectOption('#search-mode', 'full')
    const inactive = page.locator('.symbol-substring-inactive')
    await expect(inactive).toBeVisible()
    await expect(inactive).toContainText('Submit a new Symbol substring search')
    firstPageGate.release()
    await page.waitForTimeout(150)
    await expect(inactive).toBeVisible()
    await expect(page.locator('.symbol-substring-hit')).toHaveCount(0)
    expect(requests.location).toHaveLength(0)
    expect(page.url()).toBe(submittedUrl)
    expect(await page.evaluate(() => history.length)).toBe(historyBefore)

    // Return to enabled server fresh page for delayed location/file tests.
    await page.goto(`${serverA!.url}/?q=shared_name&mode=symbol-substring`)
    await expect(page.locator('.symbol-substring-hit')).toHaveCount(2)
    const requests2 = recordRequests(page)

    // 2) Slower location response for the first candidate cannot overwrite
    // the successfully opened second candidate.
    const locationGate = makeGate()
    let holdFirstLocation = true
    await page.route('**/api/v1/symbols/location**', async (route) => {
      const url = new URL(route.request().url())
      if (
        holdFirstLocation &&
        url.searchParams.get('symbol_id') === String(first.symbol_id)
      ) {
        holdFirstLocation = false
        locationGate.markStarted()
        await locationGate.promise
      }
      await route.fallback()
    })
    await page
      .locator(`.symbol-substring-hit[data-symbol-id="${first.symbol_id}"]`)
      .click()
    await locationGate.started
    await page
      .locator(`.symbol-substring-hit[data-symbol-id="${second.symbol_id}"]`)
      .click()
    await expect(page.locator('#filebar')).toContainText(secondPath)
    await expect(
      page.locator('#symbol-location-context .symbol-location-role'),
    ).toHaveText('definition')
    const filesAfterSecond = requests2.file.length
    locationGate.release()
    await page.waitForTimeout(150)
    await expect(page.locator('#filebar')).toContainText(secondPath)
    await expect(page.locator('#editor')).toBeVisible()
    expect(requests2.file).toHaveLength(filesAfterSecond)
    expect(new URL(page.url()).searchParams.get('path')).toBe(secondPath)

    // 3) Delayed location response arriving after switching mode cannot replace
    // the newer full-text results or open a file.
    await page.goBack()
    await expect(page.locator('.symbol-substring-hit')).toHaveCount(2)
    const switchGate = makeGate()
    let holdSwitchLocation = true
    await page.route('**/api/v1/symbols/location**', async (route) => {
      const url = new URL(route.request().url())
      if (
        holdSwitchLocation &&
        url.searchParams.get('symbol_id') === String(first.symbol_id)
      ) {
        holdSwitchLocation = false
        switchGate.markStarted()
        await switchGate.promise
      }
      await route.fallback()
    })
    await page
      .locator(`.symbol-substring-hit[data-symbol-id="${first.symbol_id}"]`)
      .click()
    await switchGate.started
    const filesBeforeSwitch = requests2.file.length
    await page.selectOption('#search-mode', 'full')
    await expect(page.locator('.hit').first()).toBeVisible()
    switchGate.release()
    await page.waitForTimeout(150)
    await expect(page.locator('.hit').first()).toBeVisible()
    await expect(page.locator('#editor')).toBeHidden()
    await expect(page.locator('.symbol-location-message')).toHaveCount(0)
    expect(requests2.file).toHaveLength(filesBeforeSwitch)
    expect(new URL(page.url()).searchParams.get('mode')).toBeNull()

    // 4) Failure retry: first real file read returns 503, candidates and search
    // URL stay; re-selecting the same candidate retries and opens the file.
    await page.goto(`${serverA!.url}/?q=common_decl&mode=symbol-substring`)
    await expect(page.locator('.symbol-substring-hit')).toHaveCount(2)
    const requests4 = recordRequests(page)
    const decl = await substringHttp(serverA!.url, genA, 'common_decl')
    const declLocs = await Promise.all(
      decl.body.entries.map((entry) =>
        locationHttp(serverA!.url, genA, entry.symbol_id),
      ),
    )
    const declIndex = declLocs.findIndex(
      (location) => location.body.location?.path === 'include/api.h',
    )
    const declEntry = decl.body.entries[declIndex]
    const declPath = declLocs[declIndex].body.location!.path
    let declFileAttempts = 0
    await page.route('**/api/v1/file**', async (route) => {
      const url = new URL(route.request().url())
      if (
        url.pathname.replace(/^\/openxref/, '') === '/api/v1/file' &&
        url.searchParams.get('path') === declPath
      ) {
        declFileAttempts += 1
        if (declFileAttempts === 1) {
          await route.fulfill({
            status: 503,
            json: { error: 'temporary file read failure', code: 'unavailable' },
          })
          return
        }
      }
      await route.fallback()
    })
    const searchUrl = page.url()
    const historyBeforeFailure = await page.evaluate(() => history.length)
    await page
      .locator(`.symbol-substring-hit[data-symbol-id="${declEntry.symbol_id}"]`)
      .click()
    const fileError = page.locator(
      '.symbol-location-error.symbol-location-file-error',
    )
    await expect(fileError).toBeVisible()
    await expect(fileError).toHaveAttribute('data-failure-stage', 'file')
    await expect(fileError).toHaveAttribute('data-http-status', '503')
    await expect(page.locator('.symbol-substring-hit')).toHaveCount(2)
    await expect(page.locator('#editor')).toBeHidden()
    expect(page.url()).toBe(searchUrl)
    expect(await page.evaluate(() => history.length)).toBe(historyBeforeFailure)
    expect(declFileAttempts).toBe(1)
    await page
      .locator(`.symbol-substring-hit[data-symbol-id="${declEntry.symbol_id}"]`)
      .click()
    await expect(page.locator('#editor')).toBeVisible()
    await expect(page.locator('#filebar')).toContainText('include/api.h')
    await expect(
      page.locator('#symbol-location-context .symbol-location-role'),
    ).toHaveText('declaration')
    expect(declFileAttempts).toBe(2)
    expect(requests4.fallback).toEqual([])
  })
})
