import { expect, test, type Page } from '@playwright/test'
import { spawn, spawnSync, type ChildProcess } from 'node:child_process'
import fs from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'
import { DatabaseSync } from 'node:sqlite'

// Issue #291 real Git/TCP/Chromium acceptance for the fixed-snapshot selected
// symbol bounded details panel. The fixture stages the committed real SCIP
// Java producer artifact against its fixed project_root, builds fixed Git A/B
// generations with real L1 + two SCIP origins, injects a bounded many-location
// symbol into SQLite, and compares the real browser panel with direct #286 HTTP
// JSON. No private source or host identifiers are used.

const STAGE_PATH = path.resolve('/tmp/scip-java-stage')
const PARTIAL_SYMBOL_ID = 990001
const PARTIAL_KEY = 'web_symbol_details_partial_many'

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

function runChecked(
  command: string,
  args: string[],
  cwd?: string,
  input?: Buffer,
): string {
  const result = spawnSync(command, args, {
    cwd,
    encoding: 'utf8',
    timeout: 120_000,
    maxBuffer: 64 * 1024 * 1024,
    input,
  })
  if (result.status !== 0) {
    throw new Error(
      `${command} ${args.join(' ')} failed (${result.status}):\nstdout:\n${result.stdout}\nstderr:\n${result.stderr}`,
    )
  }
  return (result.stdout ?? '').trim()
}

function git(repo: string, args: string[]): string {
  return runChecked('git', ['-C', repo, ...args])
}

function initRepo(repo: string) {
  fs.mkdirSync(repo, { recursive: true })
  git(repo, ['init', '-q'])
  git(repo, ['config', 'user.name', 'Web Symbol Details Fixture'])
  git(repo, ['config', 'user.email', 'web-symbol-details@example.test'])
  git(repo, ['config', 'core.autocrlf', 'false'])
  git(repo, ['config', 'core.precomposeunicode', 'false'])
  git(repo, ['config', 'core.ignorecase', 'false'])
  git(repo, ['config', 'core.quotepath', 'false'])
  git(repo, ['config', 'commit.gpgsign', 'false'])
}

function commitAll(repo: string, message: string): string {
  git(repo, ['add', '-A'])
  git(repo, ['commit', '-q', '-m', message])
  return git(repo, ['rev-parse', 'HEAD'])
}

function writeText(root: string, rel: string, content: string) {
  const file = path.join(root, rel)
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
  const deadline = Date.now() + 25_000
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

interface SymbolDetailsLocation {
  location_id: number
  file_id: number
  path: string
  role: string
  origin: string
  confidence: string
  start_byte: number
  end_byte: number
  line: number
  col: number
  end_line: number
  end_col: number
}

interface SymbolDetailsJson {
  snapshot_id: string
  symbol_id: number
  scheme: string
  key: string
  raw_symbol: string | null
  lang: string
  name: string
  kind: string
  container: string | null
  signature: string | null
  params: string | null
  scope: string | null
  origin: string
  confidence: string
  is_local: boolean
  internal_linkage: boolean
  locations: SymbolDetailsLocation[]
  locations_status: 'located' | 'no_stored_locations' | 'no_readable_location'
  partial: null | {
    reason: string
    location_rows_accessed: number
    invalid_location_rows_skipped: number
    locations_returned: number
    has_more_location_rows: boolean
  }
  work: {
    algorithm: string
    symbol_rows_accessed: number
    location_rows_accessed: number
    candidate_rows_read: number
    invalid_location_rows_skipped: number
    locations_returned: number
    has_more_location_rows: boolean
    line_indexes_built: number
    line_index_bytes_scanned: number
    sqlite_vm_steps: number
    output_bytes: number
  }
  output_bytes: number
  location_limit: number
  max_output_bytes: number
  max_source_read_bytes: number
}

async function detailsHttp(
  serverUrl: string,
  snapshot: string,
  symbolId: number,
): Promise<{ status: number; body: SymbolDetailsJson }> {
  const response = await fetch(
    `${serverUrl}/api/v1/symbols/details?snapshot_id=${encodeURIComponent(snapshot)}&symbol_id=${symbolId}`,
  )
  return {
    status: response.status,
    body: (await response.json()) as SymbolDetailsJson,
  }
}

interface SymbolPrefixEntry {
  symbol_id: number
  name: string
  scheme: string
  kind: string
  lang: string
  container: string | null
}

interface SymbolPrefixResponse {
  snapshot_id: string
  prefix: string
  entries: SymbolPrefixEntry[]
}

async function prefixHttp(
  serverUrl: string,
  snapshot: string,
  prefix: string,
): Promise<{ status: number; body: SymbolPrefixResponse }> {
  const response = await fetch(
    `${serverUrl}/api/v1/symbols/name-prefix?snapshot_id=${encodeURIComponent(snapshot)}&prefix=${encodeURIComponent(prefix)}`,
  )
  return {
    status: response.status,
    body: (await response.json()) as SymbolPrefixResponse,
  }
}

interface ApiRequestRecord {
  url: URL
  rawUrl: string
  method: string
}

function recordDetailsRequests(page: Page): ApiRequestRecord[] {
  const records: ApiRequestRecord[] = []
  page.on('request', (request) => {
    const rawUrl = request.url()
    const url = new URL(rawUrl)
    if (
      url.pathname.replace(/^\/openxref/, '') === '/api/v1/symbols/details'
    ) {
      records.push({ url, rawUrl, method: request.method() })
    }
  })
  return records
}

function expectExactDetailsQuery(
  record: ApiRequestRecord,
  snapshot: string,
  symbolId: number,
) {
  expect(record.method).toBe('GET')
  expect([...record.url.searchParams.keys()].sort()).toEqual([
    'snapshot_id',
    'symbol_id',
  ])
  expect(record.url.searchParams.get('snapshot_id')).toBe(snapshot)
  expect(record.url.searchParams.get('symbol_id')).toBe(String(symbolId))
  expect(record.rawUrl).toContain(`snapshot_id=${encodeURIComponent(snapshot)}`)
  expect(record.rawUrl).toContain(`symbol_id=${symbolId}`)
}

async function expectPanelMatchesDetails(
  page: Page,
  details: SymbolDetailsJson,
) {
  const panel = page.locator('.symbol-details-panel')
  await expect(panel).toBeVisible()
  await expect(panel).toHaveAttribute('data-state', details.locations_status)
  await expect(panel).toHaveAttribute('data-symbol-id', String(details.symbol_id))
  await expect(panel).toHaveAttribute('data-snapshot-id', details.snapshot_id)
  await expect(panel.locator('.symbol-details-snapshot-id .symbol-details-value')).toHaveText(
    details.snapshot_id,
  )
  await expect(panel.locator('.symbol-details-symbol-id .symbol-details-value')).toHaveText(
    String(details.symbol_id),
  )
  const textFields: Array<[string, string | number | boolean | null]> = [
    ['symbol-details-scheme', details.scheme],
    ['symbol-details-key', details.key],
    ['symbol-details-raw-symbol', details.raw_symbol],
    ['symbol-details-lang', details.lang],
    ['symbol-details-name', details.name],
    ['symbol-details-kind', details.kind],
    ['symbol-details-container', details.container],
    ['symbol-details-signature', details.signature],
    ['symbol-details-params', details.params],
    ['symbol-details-scope', details.scope],
    ['symbol-details-symbol-origin', details.origin],
    ['symbol-details-symbol-confidence', details.confidence],
    ['symbol-details-is-local', details.is_local],
    ['symbol-details-internal-linkage', details.internal_linkage],
  ]
  for (const [className, value] of textFields) {
    const field = panel.locator(`.symbol-details-field.${className} .symbol-details-value`)
    if (value === null) {
      await expect(field).toHaveText('null')
      await expect(field).toHaveAttribute('data-null', 'true')
    } else {
      await expect(field).toHaveText(String(value))
    }
  }
  await expect(panel.locator('.symbol-details-status-heading')).toHaveText(
    `locations_status: ${details.locations_status}`,
  )
  await expect(panel.locator('.symbol-details-location')).toHaveCount(
    details.locations.length,
  )
  for (let index = 0; index < details.locations.length; index += 1) {
    const location = details.locations[index]
    const item = panel.locator('.symbol-details-location').nth(index)
    await expect(item).toHaveAttribute('data-location-id', String(location.location_id))
    await expect(item).toHaveAttribute('data-role', location.role)
    await expect(item).toHaveAttribute('data-origin', location.origin)
    await expect(item).toHaveAttribute('data-confidence', location.confidence)
    const fields: Array<[string, string | number]> = [
      ['symbol-details-location-id', location.location_id],
      ['symbol-details-file-id', location.file_id],
      ['symbol-details-location-path', location.path],
      ['symbol-details-location-role', location.role],
      ['symbol-details-location-origin', location.origin],
      ['symbol-details-location-confidence', location.confidence],
      ['symbol-details-start-byte', location.start_byte],
      ['symbol-details-end-byte', location.end_byte],
      ['symbol-details-line', location.line],
      ['symbol-details-col', location.col],
      ['symbol-details-end-line', location.end_line],
      ['symbol-details-end-col', location.end_col],
    ]
    for (const [className, value] of fields) {
      await expect(item.locator(`.${className} .symbol-details-value`)).toHaveText(
        String(value),
      )
    }
  }
  const partial = panel.locator('.symbol-details-partial')
  await expect(partial).toHaveAttribute(
    'data-partial-reason',
    details.partial?.reason ?? 'none',
  )
  if (details.partial === null) {
    await expect(panel.locator('.symbol-details-partial-none')).toContainText(
      'partial: null',
    )
  } else {
    await expect(panel.locator('.symbol-details-partial-heading')).toHaveText(
      `partial.reason: ${details.partial.reason}`,
    )
    await expect(panel.locator('.symbol-details-partial-location-rows-accessed .symbol-details-value')).toHaveText(
      String(details.partial.location_rows_accessed),
    )
    await expect(panel.locator('.symbol-details-partial-invalid-location-rows-skipped .symbol-details-value')).toHaveText(
      String(details.partial.invalid_location_rows_skipped),
    )
    await expect(panel.locator('.symbol-details-partial-locations-returned .symbol-details-value')).toHaveText(
      String(details.partial.locations_returned),
    )
    await expect(panel.locator('.symbol-details-partial-has-more-location-rows .symbol-details-value')).toHaveText(
      String(details.partial.has_more_location_rows),
    )
  }
  await expect(panel.locator('.symbol-details-work-algorithm .symbol-details-value')).toHaveText(
    details.work.algorithm,
  )
  await expect(panel.locator('.symbol-details-work-symbol-rows-accessed .symbol-details-value')).toHaveText(
    String(details.work.symbol_rows_accessed),
  )
  await expect(panel.locator('.symbol-details-work-location-rows-accessed .symbol-details-value')).toHaveText(
    String(details.work.location_rows_accessed),
  )
  await expect(panel.locator('.symbol-details-work-candidate-rows-read .symbol-details-value')).toHaveText(
    String(details.work.candidate_rows_read),
  )
  await expect(panel.locator('.symbol-details-work-invalid-location-rows-skipped .symbol-details-value')).toHaveText(
    String(details.work.invalid_location_rows_skipped),
  )
  await expect(panel.locator('.symbol-details-work-locations-returned .symbol-details-value')).toHaveText(
    String(details.work.locations_returned),
  )
  await expect(panel.locator('.symbol-details-work-has-more-location-rows .symbol-details-value')).toHaveText(
    String(details.work.has_more_location_rows),
  )
  await expect(panel.locator('.symbol-details-work-line-indexes-built .symbol-details-value')).toHaveText(
    String(details.work.line_indexes_built),
  )
  await expect(panel.locator('.symbol-details-work-line-index-bytes-scanned .symbol-details-value')).toHaveText(
    String(details.work.line_index_bytes_scanned),
  )
  await expect(panel.locator('.symbol-details-work-sqlite-vm-steps .symbol-details-value')).toHaveText(
    String(details.work.sqlite_vm_steps),
  )
  await expect(panel.locator('.symbol-details-output-bytes .symbol-details-value')).toHaveText(
    String(details.output_bytes),
  )
  await expect(panel.locator('.symbol-details-location-limit .symbol-details-value')).toHaveText(
    String(details.location_limit),
  )
  await expect(panel.locator('.symbol-details-max-output-bytes .symbol-details-value')).toHaveText(
    String(details.max_output_bytes),
  )
  await expect(panel.locator('.symbol-details-max-source-read-bytes .symbol-details-value')).toHaveText(
    String(details.max_source_read_bytes),
  )
  expect(await panel.innerText()).toContain('No exact total is supplied')
  expect(await panel.innerText()).toContain('not a complete definitions/declarations claim')
  expect(await panel.innerText()).toContain('UTF-8 byte column')
  expect(await panel.innerText()).toContain('not UTF-16')
}

function stageFixtureSources(repo: string) {
  const root = repoRoot()
  const sourceRoot = path.join(root, 'tools', 'scip-fixture-java', 'src')
  const rels: string[] = []
  const walk = (dir: string, prefix: string) => {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const rel = prefix ? `${prefix}/${entry.name}` : entry.name
      if (entry.isDirectory()) walk(path.join(dir, entry.name), rel)
      else rels.push(rel)
    }
  }
  walk(sourceRoot, '')
  for (const rel of rels) {
    const bytes = spawnSync(
      'git',
      [
        '-C',
        root,
        'show',
        `HEAD:tools/scip-fixture-java/src/${rel}`,
      ],
      { timeout: 60_000, maxBuffer: 16 * 1024 * 1024 },
    )
    if (bytes.status !== 0) {
      throw new Error(`git show fixture ${rel} failed: ${String(bytes.stderr)}`)
    }
    const file = path.join(repo, 'src', rel)
    fs.mkdirSync(path.dirname(file), { recursive: true })
    fs.writeFileSync(file, bytes.stdout)
  }
}

function injectPartialSymbol(
  index: string,
  generation: string,
  count: number,
  span: {
    path: string
    startByte: number
    endByte: number
    line: number
    col: number
    endCol: number
  },
) {
  const dbPath = path.join(index, 'generations', generation, 'index.sqlite')
  const db = new DatabaseSync(dbPath)
  try {
    const fileRow = db
      .prepare('SELECT id FROM files WHERE path=?')
      .get(span.path) as { id: number } | undefined
    if (!fileRow) throw new Error(`fixture file not indexed: ${span.path}`)
    db.exec('BEGIN')
    db.prepare('DELETE FROM symbol_locations WHERE symbol_id=?').run(PARTIAL_SYMBOL_ID)
    db.prepare('DELETE FROM symbols WHERE id=?').run(PARTIAL_SYMBOL_ID)
    db.prepare(
      'INSERT INTO symbols(id,scheme,key,raw_symbol,lang,name,kind,container,signature,params,scope,origin,confidence,is_local,internal_linkage) VALUES(?,?,?,NULL,?,?,?,NULL,NULL,NULL,NULL,?,?,?,?)',
    ).run(
      PARTIAL_SYMBOL_ID,
      'l1',
      PARTIAL_KEY,
      'java',
      'partial_many_locations',
      'method',
      'l1',
      'heuristic',
      0,
      0,
    )
    const stmt = db.prepare(
      'INSERT INTO symbol_locations(id,symbol_id,file_id,start_byte,end_byte,line,col,end_line,end_col,role,origin,confidence) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)',
    )
    for (let index = 0; index < count; index += 1) {
      stmt.run(
        990100 + index,
        PARTIAL_SYMBOL_ID,
        fileRow.id,
        span.startByte,
        span.endByte,
        span.line,
        span.col,
        span.line,
        span.endCol,
        index % 2 === 0 ? 'definition' : 'declaration',
        index % 3 === 0 ? 'l1' : index % 3 === 1 ? 'producer-a@1' : 'producer-b@1',
        index % 2 === 0 ? 'heuristic' : 'exact',
      )
    }
    db.exec('COMMIT')
  } finally {
    db.close()
  }
}

test.describe.serial('real-server fixed snapshot selected symbol details', () => {
  let tempRoot = ''
  let index = ''
  let staticDir = ''
  let binary = ''
  let serverA: Server | undefined
  let serverB: Server | undefined
  let genA = ''
  let genB = ''
  let targetScipId = 0
  let targetScipName = ''
  let l1TargetId = 0
  let l1TargetName = ''
  let stageCreated = false
  const extraPath = 'src/demo/ExtraUnicode.java'
  const extraA = '// é 😀\r\npublic class ExtraUnicode {\r\n    /* 😀 */ public static int unicode_marker() { return 7; }\r\n}\r\n'
  const marker = 'unicode_marker'

  test.beforeAll(async () => {
    binary = binaryPath()
    staticDir = path.join(repoRoot(), 'web', 'dist')
    if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
      throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
    }
    if (fs.existsSync(STAGE_PATH)) {
      throw new Error(`fixed SCIP fixture stage already exists: ${STAGE_PATH}`)
    }
    fs.mkdirSync(STAGE_PATH, { recursive: true })
    stageCreated = true
    tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-web-symbol-details-real-'))
    index = path.join(tempRoot, 'index')
    initRepo(STAGE_PATH)
    stageFixtureSources(STAGE_PATH)
    writeText(STAGE_PATH, extraPath, extraA)
    commitAll(STAGE_PATH, 'fixed generation A')
    runChecked(binary, ['index', STAGE_PATH, '-o', index])
    const scipPath = path.join(
      repoRoot(),
      'tools',
      'scip-fixture-java',
      'index.scip',
    )
    for (const origin of ['producer-a@1', 'producer-b@1']) {
      runChecked(binary, [
        'import-scip',
        scipPath,
        '-i',
        index,
        '--origin',
        origin,
        '--trusted-indexer',
        '--strict',
      ])
    }
    genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

    writeText(
      STAGE_PATH,
      extraPath,
      extraA + '\r\n// generation B marker\r\n',
    )
    writeText(STAGE_PATH, 'src/demo/GenerationB.java', 'public class GenerationB { int b = 2; }\n')
    commitAll(STAGE_PATH, 'fixed generation B')
    runChecked(binary, ['index', STAGE_PATH, '-o', index])
    genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
    expect(genB).not.toBe(genA)

    const span = (() => {
      const bytes = Buffer.from(extraA, 'utf8')
      const startByte = bytes.indexOf(Buffer.from(marker, 'utf8'))
      if (startByte < 0) throw new Error('missing marker span')
      const before = bytes.subarray(0, startByte)
      const line = before.toString('utf8').split('\n').length
      const lineStart = before.lastIndexOf(0x0a) + 1
      const col = startByte - lineStart + 1
      const endByte = startByte + Buffer.byteLength(marker, 'utf8')
      return {
        path: extraPath,
        startByte,
        endByte,
        line,
        col,
        endCol: col + Buffer.byteLength(marker, 'utf8'),
      }
    })()

    // Generation A keeps 21 raw locations for real location_limit partial;
    // generation B keeps only 2 to prove fixed generations never bleed.
    injectPartialSymbol(index, genA, 21, span)
    injectPartialSymbol(index, genB, 2, span)

    const dbA = new DatabaseSync(path.join(index, 'generations', genA, 'index.sqlite'))
    try {
      const scip = dbA
        .prepare(
          `SELECT s.id,s.name,s.scheme
           FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id
           WHERE s.scheme='scip'
           GROUP BY s.id
           HAVING COUNT(DISTINCT l.origin)>=2 AND COUNT(*)>=2
           ORDER BY COUNT(*) DESC, s.id
           LIMIT 1`,
        )
        .get() as { id: number; name: string; scheme: string } | undefined
      if (!scip) throw new Error('no two-origin SCIP symbol in fixture')
      targetScipId = Number(scip.id)
      targetScipName = String(scip.name)
      const l1 = dbA
        .prepare(
          `SELECT s.id,s.name
           FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id
           WHERE s.scheme='l1' AND l.origin='l1' AND s.id<>?
           ORDER BY (s.name=? ) DESC, s.id
           LIMIT 1`,
        )
        .get(PARTIAL_SYMBOL_ID, 'unicode_marker') as { id: number; name: string } | undefined
      if (!l1) throw new Error('no real L1 located symbol in fixture')
      l1TargetId = Number(l1.id)
      l1TargetName = String(l1.name)
    } finally {
      dbA.close()
    }

    // Dirty live worktree C after both fixed generations; never visible in A/B.
    writeText(
      STAGE_PATH,
      extraPath,
      extraA + '\r\n// dirty_live_marker\r\n',
    )
    serverA = await startServer(binary, index, STAGE_PATH, genA, staticDir)
    serverB = await startServer(binary, index, STAGE_PATH, genB, staticDir)
  })

  test.afterAll(async () => {
    await stopServer(serverA?.child)
    await stopServer(serverB?.child)
    if (tempRoot) fs.rmSync(tempRoot, { recursive: true, force: true })
    if (stageCreated && fs.existsSync(STAGE_PATH)) {
      fs.rmSync(STAGE_PATH, { recursive: true, force: true })
    }
  })

  test('real two-origin SCIP selected handle panel matches direct #286 JSON, one fixed-pin GET, and original navigation still works', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    const direct = await detailsHttp(serverA!.url, genA, targetScipId)
    expect(direct.status).toBe(200)
    expect(direct.body.snapshot_id).toBe(genA)
    expect(direct.body.symbol_id).toBe(targetScipId)
    expect(direct.body.locations.length).toBeGreaterThanOrEqual(2)
    expect(
      new Set(direct.body.locations.map((location) => location.origin)).size,
    ).toBeGreaterThanOrEqual(2)
    expect(direct.body.locations.some((location) => location.origin === 'producer-a@1')).toBe(true)
    expect(direct.body.locations.some((location) => location.origin === 'producer-b@1')).toBe(true)
    // The real Java SCIP-origin fixture is distinct from L1 metadata.
    expect(direct.body.scheme).toBe('scip')
    expect(l1TargetId).not.toBe(targetScipId)
    expect(l1TargetName.length).toBeGreaterThan(0)

    const prefix = await prefixHttp(serverA!.url, genA, targetScipName)
    expect(prefix.status).toBe(200)
    expect(prefix.body.snapshot_id).toBe(genA)
    expect(prefix.body.entries.some((entry) => entry.symbol_id === targetScipId)).toBe(true)

    const requests = recordDetailsRequests(page)
    await page.goto(
      `${serverA!.url}/?q=${encodeURIComponent(targetScipName)}&mode=symbol-prefix`,
    )
    const row = page.locator(`.symbol-prefix-hit[data-symbol-id="${targetScipId}"]`)
    await expect(row).toBeVisible()
    await expect(page.locator('.symbol-details-open')).toHaveCount(
      prefix.body.entries.length,
    )
    expect(requests).toHaveLength(0)

    await page
      .locator(`.symbol-details-open[data-symbol-id="${targetScipId}"]`)
      .click()
    await expect(page.locator('.symbol-details-panel')).toHaveAttribute(
      'data-state',
      direct.body.locations_status,
    )
    await expectPanelMatchesDetails(page, direct.body)
    expect(requests).toHaveLength(1)
    expectExactDetailsQuery(requests[0], genA, targetScipId)
    const panelText = await page.locator('.symbol-details-panel').innerText()
    expect(panelText).not.toContain('dirty_live_marker')
    expect(panelText).not.toContain(STAGE_PATH)
    if (os.hostname()) expect(panelText).not.toContain(os.hostname())
    await expect(page.locator('.symbol-details-location').first()).toContainText(
      'producer-a@1',
    )

    // Original selected-symbol location/navigation still opens a fixed file;
    // it never becomes a details request or leaks the dirty live worktree.
    await page
      .locator(`.symbol-prefix-hit[data-symbol-id="${targetScipId}"]`)
      .click()
    await expect(page.locator('#editor')).toBeVisible()
    await expect(page.locator('#symbol-location-context')).toHaveAttribute(
      'data-symbol-id',
      String(targetScipId),
    )
    await expect(page.locator('#editor .cm-content')).not.toContainText(
      'dirty_live_marker',
    )
    expect(requests).toHaveLength(1)
    await page.goBack()
    await expect(row).toBeVisible()
    await expect(page.locator('.symbol-details-panel')).toHaveCount(0)
    await expect(
      page.locator(`.symbol-details-open[data-symbol-id="${targetScipId}"]`),
    ).toHaveAttribute('aria-expanded', 'false')
  })

  test('real L1 selected handle and real >20-location bounded partial show honest limits and snapshot isolation', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    expect(serverB).toBeDefined()

    const l1Direct = await detailsHttp(serverA!.url, genA, l1TargetId)
    expect(l1Direct.status).toBe(200)
    expect(l1Direct.body.symbol_id).toBe(l1TargetId)
    expect(l1Direct.body.scheme).toBe('l1')
    expect(l1Direct.body.locations.length).toBeGreaterThanOrEqual(1)
    expect(l1Direct.body.locations.some((location) => location.origin === 'l1')).toBe(true)

    const partialA = await detailsHttp(serverA!.url, genA, PARTIAL_SYMBOL_ID)
    expect(partialA.status).toBe(200)
    expect(partialA.body.snapshot_id).toBe(genA)
    expect(partialA.body.locations_status).toBe('located')
    expect(partialA.body.locations).toHaveLength(20)
    expect(partialA.body.partial).not.toBeNull()
    expect(partialA.body.partial!.reason).toBe('location_limit')
    expect(partialA.body.partial!.has_more_location_rows).toBe(true)
    expect(partialA.body.work.location_rows_accessed).toBe(20)
    expect(partialA.body.work.candidate_rows_read).toBe(21)
    expect(partialA.body.work.locations_returned).toBe(20)

    const partialB = await detailsHttp(serverB!.url, genB, PARTIAL_SYMBOL_ID)
    expect(partialB.status).toBe(200)
    expect(partialB.body.snapshot_id).toBe(genB)
    expect(partialB.body.locations).toHaveLength(2)
    expect(partialB.body.partial).toBeNull()
    expect(partialB.body.work.locations_returned).toBe(2)
    const directB = await detailsHttp(serverB!.url, genB, targetScipId)
    expect(directB.status).toBe(200)
    expect(directB.body.snapshot_id).toBe(genB)

    const requests = recordDetailsRequests(page)
    await page.goto(
      `${serverA!.url}/?q=${encodeURIComponent(l1TargetName)}&mode=symbol-prefix`,
    )
    const l1Row = page.locator(`.symbol-prefix-hit[data-symbol-id="${l1TargetId}"]`)
    await expect(l1Row).toBeVisible()
    await page
      .locator(`.symbol-details-open[data-symbol-id="${l1TargetId}"]`)
      .click()
    await expectPanelMatchesDetails(page, l1Direct.body)
    expect(requests).toHaveLength(1)
    expectExactDetailsQuery(requests[0], genA, l1TargetId)

    await page.goto(
      `${serverA!.url}/?q=partial_many_locations&mode=symbol-prefix`,
    )
    const partialRow = page.locator(
      `.symbol-prefix-hit[data-symbol-id="${PARTIAL_SYMBOL_ID}"]`,
    )
    await expect(partialRow).toBeVisible()
    const before = requests.length
    await page
      .locator(`.symbol-details-open[data-symbol-id="${PARTIAL_SYMBOL_ID}"]`)
      .click()
    await expectPanelMatchesDetails(page, partialA.body)
    await expect(page.locator('.symbol-details-panel')).toHaveAttribute(
      'data-partial',
      'true',
    )
    await expect(page.locator('.symbol-details-partial')).toHaveAttribute(
      'data-partial-reason',
      'location_limit',
    )
    await expect(page.locator('.symbol-details-partial-explanation')).toContainText(
      'tail total is unknown',
    )
    await expect(page.locator('.symbol-details-bounded')).toContainText(
      'Bounded returned: 20 location(s); location_limit 20',
    )
    await expect(page.locator('.symbol-details-location')).toHaveCount(20)
    expect(requests).toHaveLength(before + 1)
    expectExactDetailsQuery(requests[before], genA, PARTIAL_SYMBOL_ID)

    // Original row navigation opens the captured fixed file, not dirty C.
    await partialRow.click()
    await expect(page.locator('#editor')).toBeVisible()
    await expect(page.locator('#filebar')).toContainText(extraPath)
    await expect(page.locator('#symbol-location-context')).toHaveAttribute(
      'data-path',
      extraPath,
    )
    await expect(page.locator('#editor .cm-content')).toContainText('unicode_marker')
    await expect(page.locator('#editor .cm-content')).not.toContainText(
      'dirty_live_marker',
    )
    expect(requests).toHaveLength(before + 1)

    // Generation B has only 2 stored locations: complete within the inspected
    // window and never inherits generation A's 21 rows.
    await page.goto(
      `${serverB!.url}/?q=partial_many_locations&mode=symbol-prefix`,
    )
    await expect(
      page.locator(`.symbol-prefix-hit[data-symbol-id="${PARTIAL_SYMBOL_ID}"]`),
    ).toBeVisible()
    const beforeB = requests.length
    await page
      .locator(`.symbol-details-open[data-symbol-id="${PARTIAL_SYMBOL_ID}"]`)
      .click()
    await expectPanelMatchesDetails(page, partialB.body)
    await expect(page.locator('.symbol-details-panel')).toHaveAttribute(
      'data-partial',
      'false',
    )
    await expect(page.locator('.symbol-details-partial-none')).toContainText(
      'partial: null',
    )
    await expect(page.locator('.symbol-details-location')).toHaveCount(2)
    expect(requests).toHaveLength(beforeB + 1)
    expectExactDetailsQuery(requests[beforeB], genB, PARTIAL_SYMBOL_ID)

    // Old pin A on server B is explicitly unavailable with zero details
    // requests and no CURRENT/B fallback.
    const beforeOld = requests.length
    await page.goto(
      `${serverB!.url}/?q=partial_many_locations&mode=symbol-prefix&snapshot_id=${encodeURIComponent(genA)}`,
    )
    await expect(page.locator('.snapshot-unavailable')).toBeVisible()
    await expect(page.locator('.snapshot-unavailable')).toContainText(
      'No fallback to the current snapshot',
    )
    await page.waitForTimeout(150)
    expect(requests).toHaveLength(beforeOld)
    await expect(page.locator('.symbol-details-panel')).toHaveCount(0)
  })
})
