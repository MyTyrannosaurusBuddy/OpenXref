import { expect, test, type Page, type Route } from '@playwright/test'
import { spawn, spawnSync, type ChildProcess } from 'node:child_process'
import fs from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import {
  validateRelationshipNeighborhoodResponse,
  type RelationshipNeighborhoodResponse,
} from '../src/relationshipNeighborhood'

// Issue #297 real Git + SCIP two-origin fixed A/B index + actual CLI/TCP +
// Chromium acceptance for the bounded raw relationship neighborhood panel.
// Fixture: public temporary Git repository with four L1/SCIP symbols, two SCIP
// origins (one Unicode/space/+/%2B literal raw origin), diamond/cycle/
// self-loop/parallel/flagged edges, external Unicode/long raw evidence and a
// nullable source_file row. Raw SQLite/BFS oracle is independent of the HTTP
// route; real depth-1 one-hop parity comes from /api/v1/relationships.

const ORIGIN_A = 'producer-a + %2B 中'
const ORIGIN_B = 'producer-b@1'
const UNKNOWN_ORIGIN = '未知 + %2B origin'
const GRAPH_PATH = 'src/graph.c'
const RAW_ROOT = 'cxx . src/graph.c/ root_sym#'
const RAW_M1 = 'local 0'
const RAW_M2 = 'local 1'
const RAW_TARGET = 'local 2'
const RAW_UNICODE_EXTERNAL = 'cxx . external/ 中文 空格 + %2B#'
const GRAPH_CONTENT =
  'int root_sym(void) { return 0; }\r\n' +
  'int helper_one(void) { return 1; }\r\n' +
  'int helper_two(void) { return 2; }\r\n' +
  'int target_sym(void) { return 3; }\r\n'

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
    path.join(
      root,
      'target',
      'release',
      process.platform === 'win32' ? 'xref.exe' : 'xref',
    ),
    path.join(
      root,
      'target',
      'debug',
      process.platform === 'win32' ? 'xref.exe' : 'xref',
    ),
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
    timeout: 180_000,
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

function writeText(root: string, rel: string, content: string) {
  const full = path.join(root, rel)
  fs.mkdirSync(path.dirname(full), { recursive: true })
  fs.writeFileSync(full, content, 'utf8')
}

function initGitRepo(repo: string) {
  fs.mkdirSync(repo, { recursive: true })
  git(repo, ['init', '-q'])
  git(repo, ['config', 'user.name', 'Neighborhood Web Fixture'])
  git(repo, ['config', 'user.email', 'neighborhood-web@example.test'])
  git(repo, ['config', 'core.autocrlf', 'false'])
  git(repo, ['config', 'core.safecrlf', 'false'])
  git(repo, ['config', 'core.precomposeunicode', 'false'])
  git(repo, ['config', 'core.ignorecase', 'false'])
  git(repo, ['config', 'core.quotepath', 'false'])
  git(repo, ['config', 'commit.gpgsign', 'false'])
}

function commitAll(repo: string, message: string) {
  git(repo, ['add', '-A'])
  git(repo, ['commit', '-q', '-m', message])
}

function varint(value: number): number[] {
  const out: number[] = []
  let n = value
  while (true) {
    const byte = n & 0x7f
    n >>>= 7
    if (n > 0) out.push(byte | 0x80)
    else {
      out.push(byte)
      return out
    }
  }
}

function fieldKey(field: number, wireType: number): number[] {
  return varint((field << 3) | wireType)
}

function stringField(field: number, value: string): number[] {
  const bytes = Array.from(Buffer.from(value, 'utf8'))
  return [...fieldKey(field, 2), ...varint(bytes.length), ...bytes]
}

function messageField(field: number, inner: number[]): number[] {
  return [...fieldKey(field, 2), ...varint(inner.length), ...inner]
}

function varintField(field: number, value: number): number[] {
  return [...fieldKey(field, 0), ...varint(value)]
}

function bytesField(field: number, bytes: number[]): number[] {
  return [...fieldKey(field, 2), ...varint(bytes.length), ...bytes]
}

function occurrence(
  line: number,
  startChar: number,
  endChar: number,
  symbol: string,
): number[] {
  const packedRange = [
    ...varint(line),
    ...varint(startChar),
    ...varint(line),
    ...varint(endChar),
  ]
  return [
    ...bytesField(1, packedRange),
    ...stringField(2, symbol),
    ...varintField(3, 1),
  ]
}

function relationship(
  symbol: string,
  flags: Partial<{
    is_reference: boolean
    is_implementation: boolean
    is_type_definition: boolean
    is_definition: boolean
  }> = {},
): number[] {
  const out = stringField(1, symbol)
  const names = [
    'is_reference',
    'is_implementation',
    'is_type_definition',
    'is_definition',
  ] as const
  names.forEach((name, index) => {
    if (flags[name]) out.push(...varintField(index + 2, 1))
  })
  return out
}

function longExternal(): string {
  return `cxx . external/ 长证据-${'证'.repeat(300)}-#`
}

function makeScipBytes(repo: string, variant: 'A' | 'B'): Buffer {
  const unicode = RAW_UNICODE_EXTERNAL
  const long = longExternal()
  const graph: Record<
    string,
    Array<
      [
        string,
        Partial<{
          is_reference: boolean
          is_implementation: boolean
          is_type_definition: boolean
          is_definition: boolean
        }>,
      ]
    >
  > =
    variant === 'A'
      ? {
          [RAW_ROOT]: [
            [RAW_M1, { is_type_definition: true }],
            [RAW_M2, { is_reference: true }],
            [unicode, { is_reference: true, is_implementation: true }],
            [long, { is_reference: true }],
          ],
          [RAW_M1]: [
            [RAW_TARGET, { is_reference: true, is_implementation: true }],
            [RAW_TARGET, { is_reference: true, is_type_definition: true }],
          ],
          [RAW_M2]: [[RAW_TARGET, { is_implementation: true }]],
          [RAW_TARGET]: [
            [RAW_M1, { is_reference: true }],
            [RAW_TARGET, { is_definition: true }],
          ],
        }
      : {
          [RAW_ROOT]: [
            [RAW_M1, { is_implementation: true }],
            [unicode, { is_reference: true }],
          ],
          [RAW_M1]: [
            [RAW_TARGET, { is_reference: true, is_definition: true }],
          ],
          [RAW_M2]: [],
          [RAW_TARGET]: [],
        }
  const symbols = [RAW_ROOT, RAW_M1, RAW_M2, RAW_TARGET]
  const document: number[] = stringField(1, GRAPH_PATH)
  document.push(...messageField(2, occurrence(0, 4, 12, RAW_ROOT)))
  document.push(...messageField(2, occurrence(1, 4, 14, RAW_M1)))
  document.push(...messageField(2, occurrence(2, 4, 14, RAW_M2)))
  document.push(...messageField(2, occurrence(3, 4, 14, RAW_TARGET)))
  for (const symbol of symbols) {
    const symbolInfo: number[] = stringField(1, symbol)
    for (const [target, flags] of graph[symbol] ?? []) {
      symbolInfo.push(...messageField(4, relationship(target, flags)))
    }
    document.push(...messageField(3, symbolInfo))
  }
  document.push(...varintField(6, 1))
  const metadata = stringField(3, `file://${repo}`)
  return Buffer.from([
    ...messageField(1, metadata),
    ...messageField(2, document),
  ])
}

interface Server {
  child: ChildProcess
  url: string
  logs: () => string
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
): Promise<Server> {
  const port = await freePort()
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
  const deadline = Date.now() + 25_000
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

interface RawEdge {
  relationship_id: number
  origin: string
  source_symbol: string
  target_symbol: string
  source_symbol_id: number
  target_symbol_id: number
  source_file_id: number
  source_file: string | null
  is_reference: boolean
  is_implementation: boolean
  is_type_definition: boolean
  is_definition: boolean
}

function readRawEdges(index: string, snapshot: string): RawEdge[] {
  const db = new DatabaseSync(
    path.join(index, 'generations', snapshot, 'index.sqlite'),
    { readOnly: true },
  )
  try {
    const rows = db
      .prepare(
        `SELECT r.id, r.origin, r.source_raw_symbol, r.target_raw_symbol,
                r.source_symbol_id, r.target_symbol_id, r.source_file_id, f.path,
                r.is_reference, r.is_implementation, r.is_type_definition, r.is_definition
         FROM symbol_relationships r
         LEFT JOIN files f ON f.id = r.source_file_id
         ORDER BY r.id`,
      )
      .all() as Array<Record<string, unknown>>
    return rows.map((row) => ({
      relationship_id: Number(row.id),
      origin: String(row.origin),
      source_symbol: String(row.source_raw_symbol),
      target_symbol: String(row.target_raw_symbol),
      source_symbol_id: Number(row.source_symbol_id),
      target_symbol_id: Number(row.target_symbol_id),
      source_file_id: Number(row.source_file_id),
      source_file:
        row.path === null || row.path === undefined ? null : String(row.path),
      is_reference: Number(row.is_reference) !== 0,
      is_implementation: Number(row.is_implementation) !== 0,
      is_type_definition: Number(row.is_type_definition) !== 0,
      is_definition: Number(row.is_definition) !== 0,
    }))
  } finally {
    db.close()
  }
}

function nullMissingSourceFile(index: string, snapshot: string) {
  const db = new DatabaseSync(
    path.join(index, 'generations', snapshot, 'index.sqlite'),
  )
  try {
    db.exec('PRAGMA foreign_keys=OFF')
    db.prepare(
      'UPDATE symbol_relationships SET source_file_id=999999 WHERE origin=? AND target_raw_symbol=?',
    ).run(ORIGIN_A, RAW_UNICODE_EXTERNAL)
    db.exec('PRAGMA foreign_keys=ON')
    db.exec('PRAGMA wal_checkpoint(TRUNCATE)')
  } finally {
    db.close()
  }
}

interface Handles {
  root: number
  m1: number
  target: number
  unicodeExternal: number
  longExternal: number
}

function deriveHandles(rows: RawEdge[]): Handles {
  const rootRow = rows.find(
    (row) => row.origin === ORIGIN_A && row.source_symbol === RAW_ROOT,
  )
  if (!rootRow) throw new Error('fixture root row missing')
  const m1Row = rows.find(
    (row) =>
      row.origin === ORIGIN_A &&
      row.source_symbol === RAW_ROOT &&
      row.target_symbol === RAW_M1,
  )
  if (!m1Row) throw new Error('fixture m1 row missing')
  const targetRow = rows.find(
    (row) =>
      row.origin === ORIGIN_A &&
      row.source_symbol === RAW_M1 &&
      row.target_symbol === RAW_TARGET,
  )
  if (!targetRow) throw new Error('fixture target row missing')
  const unicodeRow = rows.find(
    (row) =>
      row.origin === ORIGIN_A &&
      row.source_symbol === RAW_ROOT &&
      row.target_symbol === RAW_UNICODE_EXTERNAL,
  )
  if (!unicodeRow) throw new Error('fixture unicode external row missing')
  const longRow = rows.find(
    (row) =>
      row.origin === ORIGIN_A &&
      row.source_symbol === RAW_ROOT &&
      row.target_symbol === longExternal(),
  )
  if (!longRow) throw new Error('fixture long external row missing')
  return {
    root: rootRow.source_symbol_id,
    m1: m1Row.target_symbol_id,
    target: targetRow.target_symbol_id,
    unicodeExternal: unicodeRow.target_symbol_id,
    longExternal: longRow.target_symbol_id,
  }
}

function oracleBfs(
  rows: RawEdge[],
  root: number,
  origin: string,
  direction: 'incoming' | 'outgoing',
  depth: number,
): {
  nodes: Array<{ symbol_id: number; depth: number }>
  edges: Array<Record<string, unknown>>
} {
  const filtered = rows.filter((row) => row.origin === origin)
  const nodes: Array<{ symbol_id: number; depth: number }> = [
    { symbol_id: root, depth: 0 },
  ]
  const depths = new Map<number, number>([[root, 0]])
  const edges: Array<Record<string, unknown>> = []
  const edgeIds = new Set<number>()
  let next = 0
  while (next < nodes.length) {
    const current = nodes[next]
    next += 1
    if (current.depth >= depth) continue
    for (const row of filtered) {
      const incident =
        direction === 'outgoing'
          ? row.source_symbol_id === current.symbol_id
          : row.target_symbol_id === current.symbol_id
      if (!incident) continue
      const otherId =
        direction === 'outgoing' ? row.target_symbol_id : row.source_symbol_id
      if (!depths.has(otherId)) {
        depths.set(otherId, current.depth + 1)
        nodes.push({ symbol_id: otherId, depth: current.depth + 1 })
      }
      if (!edgeIds.has(row.relationship_id)) {
        edgeIds.add(row.relationship_id)
        edges.push({
          relationship_id: row.relationship_id,
          origin: row.origin,
          source_symbol: row.source_symbol,
          target_symbol: row.target_symbol,
          source_symbol_id: row.source_symbol_id,
          target_symbol_id: row.target_symbol_id,
          source_file_id: row.source_file_id,
          source_file: row.source_file,
          is_reference: row.is_reference,
          is_implementation: row.is_implementation,
          is_type_definition: row.is_type_definition,
          is_definition: row.is_definition,
        })
      }
    }
  }
  return { nodes, edges }
}

function canonicalCoreBytes(
  rootSymbolId: number,
  nodes: Array<{ symbol_id: number; depth: number }>,
  edges: Array<Record<string, unknown>>,
): number {
  const core = {
    root_symbol_id: rootSymbolId,
    nodes: nodes.map((node) => ({
      symbol_id: node.symbol_id,
      depth: node.depth,
    })),
    edges: edges.map((edge) => ({
      relationship_id: edge.relationship_id,
      origin: edge.origin,
      source_symbol: edge.source_symbol,
      target_symbol: edge.target_symbol,
      source_symbol_id: edge.source_symbol_id,
      target_symbol_id: edge.target_symbol_id,
      source_file_id: edge.source_file_id,
      source_file: edge.source_file,
      is_reference: edge.is_reference,
      is_implementation: edge.is_implementation,
      is_type_definition: edge.is_type_definition,
      is_definition: edge.is_definition,
    })),
  }
  return new TextEncoder().encode(JSON.stringify(core)).length
}

function queryEncode(value: string): string {
  return encodeURIComponent(value)
}

interface NeighborhoodQueryResult {
  response: RelationshipNeighborhoodResponse
  body: Record<string, unknown>
}

async function directNeighborhood(
  server: Server,
  snapshot: string,
  symbolId: number,
  origin: string,
  direction: 'incoming' | 'outgoing',
  depth: 1 | 2,
  options: {
    expectedMaxNodes?: number
    expectedMaxEdges?: number
    expectedMaxOutputBytes?: number
    extraQuery?: string
    expectStatus?: number
  } = {},
): Promise<NeighborhoodQueryResult> {
  const url =
    `${server.url}/api/v1/symbols/relationship-neighborhood?snapshot_id=${queryEncode(snapshot)}` +
    `&symbol_id=${symbolId}&origin=${queryEncode(origin)}&direction=${direction}` +
    (depth === 2 ? '&depth=2' : '') +
    (options.extraQuery ?? '')
  const response = await fetch(url)
  expect(response.status, url).toBe(options.expectStatus ?? 200)
  const body = (await response.json()) as Record<string, unknown>
  const validated = validateRelationshipNeighborhoodResponse(body, {
    snapshotId: snapshot,
    symbolId,
    origin,
    direction,
    depth,
    maxNodes: options.expectedMaxNodes ?? 64,
    maxEdges: options.expectedMaxEdges ?? 100,
    maxOutputBytes: options.expectedMaxOutputBytes ?? 262144,
  })
  return { response: validated, body }
}

async function directOneHop(
  server: Server,
  snapshot: string,
  symbolId: number,
  origin: string,
  direction: 'incoming' | 'outgoing',
): Promise<{
  snapshot_id: string
  symbol_id: number
  direction: string
  origin: string | null
  limit: number
  edges: Array<Record<string, unknown>>
  truncated: boolean
}> {
  const response = await fetch(
    `${server.url}/api/v1/relationships?snapshot_id=${queryEncode(snapshot)}` +
      `&symbol_id=${symbolId}&direction=${direction}&origin=${queryEncode(origin)}&limit=100`,
  )
  expect(response.status).toBe(200)
  return (await response.json()) as never
}

function makeFixture(binary: string): {
  root: string
  repo: string
  indexA: string
  indexB: string
  genA: string
  genB: string
  rowsA: RawEdge[]
  rowsB: RawEdge[]
} {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-neighborhood-web-'))
  const repo = path.join(root, 'repo')
  const indexA = path.join(root, 'index-a')
  const indexB = path.join(root, 'index-b')
  initGitRepo(repo)
  writeText(repo, GRAPH_PATH, GRAPH_CONTENT)
  writeText(repo, 'src/中文 空格 +a+%2B.c', 'int unicode_marker(void) { return 4; }\n')
  writeText(repo, 'src/extra.txt', 'generation A unrelated content\n')
  commitAll(repo, 'generation A graph fixture')
  const scipA = path.join(root, 'scip-A')
  const scipB = path.join(root, 'scip-B')
  fs.writeFileSync(scipA, makeScipBytes(repo, 'A'))
  fs.writeFileSync(scipB, makeScipBytes(repo, 'B'))
  runChecked(binary, ['index', repo, '-o', indexA])
  runChecked(binary, ['import-scip', scipA, '-i', indexA, '--origin', ORIGIN_A])
  runChecked(binary, ['import-scip', scipB, '-i', indexA, '--origin', ORIGIN_B])
  const genA = fs.readFileSync(path.join(indexA, 'CURRENT'), 'utf8').trim()
  nullMissingSourceFile(indexA, genA)

  writeText(repo, 'src/extra.txt', 'generation B unrelated content\n')
  commitAll(repo, 'generation B graph fixture')
  runChecked(binary, ['index', repo, '-o', indexB])
  runChecked(binary, ['import-scip', scipA, '-i', indexB, '--origin', ORIGIN_A])
  runChecked(binary, ['import-scip', scipB, '-i', indexB, '--origin', ORIGIN_B])
  const genB = fs.readFileSync(path.join(indexB, 'CURRENT'), 'utf8').trim()
  nullMissingSourceFile(indexB, genB)
  expect(genA).not.toBe(genB)
  const rowsA = readRawEdges(indexA, genA)
  const rowsB = readRawEdges(indexB, genB)
  for (const origin of [ORIGIN_A, ORIGIN_B]) {
    expect(rowsA.some((row) => row.origin === origin)).toBe(true)
    expect(rowsB.some((row) => row.origin === origin)).toBe(true)
  }
  return { root, repo, indexA, indexB, genA, genB, rowsA, rowsB }
}

interface RequestRecord {
  url: URL
  rawUrl: string
  method: string
  postData: string | null
}

function recordRequests(page: Page): RequestRecord[] {
  const records: RequestRecord[] = []
  page.on('request', (request) => {
    const rawUrl = request.url()
    const url = new URL(rawUrl)
    const p = url.pathname.replace(/^\/openxref/, '')
    if (!p.startsWith('/api/v1/')) return
    records.push({
      url,
      rawUrl,
      method: request.method(),
      postData: request.postData(),
    })
  })
  return records
}

function neighborhoodRequests(records: RequestRecord[]) {
  return records.filter(
    (record) =>
      record.url.pathname.replace(/^\/openxref/, '') ===
      '/api/v1/symbols/relationship-neighborhood',
  )
}

async function chooseRealSymbol(
  page: Page,
  symbolName: string,
  expectedSymbolId?: number,
) {
  for (let attempt = 0; attempt < 2; attempt += 1) {
    await page
      .locator('.xref-symbol')
      .filter({ hasText: symbolName })
      .first()
      .click()
    await expect(page.locator('#xref')).toContainText(
      /RESOLVED|Choose a target/,
    )
    const candidates = page.locator('#xref .xref-target')
    if ((await candidates.count()) > 0) {
      await candidates.nth(attempt).click()
    }
    await expect(page.locator('#xref')).toContainText(/RESOLVED|No definition|declaration/)
    await expect(page.locator('.xref-neighborhood-entry')).toBeVisible()
    const open = page.locator('.xref-neighborhood-open')
    if (expectedSymbolId === undefined || (await open.count()) === 0) return
    if ((await open.getAttribute('data-symbol-id')) === String(expectedSymbolId)) {
      return
    }
  }
  throw new Error(
    `could not select symbol ${symbolName} with expected id ${expectedSymbolId}`,
  )
}

async function openRealSymbol(
  page: Page,
  server: Server,
  snapshot: string,
  symbolName: string,
  expectedSymbolId?: number,
) {
  await page.goto(
    `${server.url}/?path=${queryEncode(GRAPH_PATH)}&line=1&snapshot_id=${queryEncode(snapshot)}`,
  )
  await expect(page.locator('.xref-symbol')).toHaveCount(4)
  await chooseRealSymbol(page, symbolName, expectedSymbolId)
}

async function clickRealSymbol(
  page: Page,
  symbolName: string,
  expectedSymbolId?: number,
) {
  await chooseRealSymbol(page, symbolName, expectedSymbolId)
}

async function expectRenderedMatchesOracle(
  page: Page,
  response: RelationshipNeighborhoodResponse,
) {
  const result = page.locator('.xref-neighborhood-result')
  await expect(result).toHaveAttribute('data-state', 'success')
  await expect(result).toHaveAttribute('data-snapshot-id', response.snapshot_id)
  await expect(result).toHaveAttribute(
    'data-root-symbol-id',
    String(response.root_symbol_id),
  )
  await expect(result).toHaveAttribute('data-origin', response.origin)
  await expect(result).toHaveAttribute('data-direction', response.direction)
  await expect(result).toHaveAttribute('data-depth', String(response.depth))
  await expect(result).toHaveAttribute(
    'data-max-nodes',
    String(response.max_nodes),
  )
  await expect(result).toHaveAttribute(
    'data-max-edges',
    String(response.max_edges),
  )
  await expect(result).toHaveAttribute(
    'data-max-output-bytes',
    String(response.max_output_bytes),
  )
  await expect(result).toHaveAttribute(
    'data-output-bytes',
    String(response.output_bytes),
  )
  await expect(result).toHaveAttribute(
    'data-node-count',
    String(response.nodes.length),
  )
  await expect(result).toHaveAttribute(
    'data-edge-count',
    String(response.edges.length),
  )
  await expect(result).toHaveAttribute(
    'data-partial',
    String(response.partial !== null),
  )
  await expect(result).toHaveAttribute(
    'data-partial-reason',
    response.partial?.reason ?? 'none',
  )
  await expect(result).toHaveAttribute(
    'data-complete',
    String(response.partial === null),
  )
  const nodes = await page
    .locator('.xref-neighborhood-node')
    .evaluateAll((rows) =>
      rows.map((row) => ({
        symbol_id: Number((row as HTMLElement).dataset.symbolId),
        depth: Number((row as HTMLElement).dataset.depth),
      })),
    )
  expect(nodes).toEqual(response.nodes)
  const rootRow = page.locator('.xref-neighborhood-node').first()
  await expect(rootRow).toHaveAttribute('data-root', 'true')
  await expect(rootRow).toContainText('root')
  await expect(rootRow).toContainText(
    `symbol ${response.root_symbol_id}`,
  )

  const renderedEdges = await page
    .locator('.xref-neighborhood-edge')
    .evaluateAll((rows) =>
      rows.map((row) => {
        const element = row as HTMLElement
        const flagValue = (name: string) =>
          element.querySelector<HTMLElement>(
            `[data-flag="${name}"]`,
          )?.dataset.value === 'true'
        return {
          relationship_id: Number(element.dataset.relationshipId),
          origin: element.dataset.origin,
          source_symbol: element.dataset.sourceSymbol,
          target_symbol: element.dataset.targetSymbol,
          source_symbol_id: Number(element.dataset.sourceSymbolId),
          target_symbol_id: Number(element.dataset.targetSymbolId),
          source_file_id: Number(element.dataset.sourceFileId),
          source_file: element.dataset.sourceFile || null,
          is_reference: flagValue('is_reference'),
          is_implementation: flagValue('is_implementation'),
          is_type_definition: flagValue('is_type_definition'),
          is_definition: flagValue('is_definition'),
        }
      }),
    )
  expect(renderedEdges).toEqual(response.edges)
  expect(renderedEdges).toHaveLength(response.edges.length)
  const workFields = await page
    .locator('.xref-neighborhood-work-field')
    .evaluateAll((rows) =>
      Object.fromEntries(
        rows.map((row) => [
          (row as HTMLElement).dataset.field,
          (row as HTMLElement).dataset.value,
        ]),
      ),
    )
  expect(workFields).toEqual({
    algorithm: response.work.algorithm,
    expanded_nodes: String(response.work.expanded_nodes),
    unexpanded_nodes: String(response.work.unexpanded_nodes),
    adjacency_queries: String(response.work.adjacency_queries),
    candidate_rows_read: String(response.work.candidate_rows_read),
    candidate_rows_evaluated: String(response.work.candidate_rows_evaluated),
    sqlite_vm_steps: String(response.work.sqlite_vm_steps),
  })
  await expect(page.locator('.xref-neighborhood-budgets')).toHaveAttribute(
    'data-output-bytes',
    String(response.output_bytes),
  )
  if (response.partial === null) {
    await expect(page.locator('.xref-neighborhood-partial')).toHaveCount(0)
    await expect(page.locator('.xref-neighborhood-complete')).toBeVisible()
  } else {
    await expect(page.locator('.xref-neighborhood-partial')).toHaveAttribute(
      'data-reason',
      response.partial.reason,
    )
    await expect(page.locator('.xref-neighborhood-complete')).toHaveCount(0)
  }
  await expect(page.locator('.xref-neighborhood-panel img')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-edge a')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-edge button')).toHaveCount(0)
}

const FIXTURE = {
  binary: '',
  root: '',
  repo: '',
  indexA: '',
  indexB: '',
  genA: '',
  genB: '',
  rowsA: [] as RawEdge[],
  rowsB: [] as RawEdge[],
  handles: {
    root: 0,
    m1: 0,
    target: 0,
    unicodeExternal: 0,
    longExternal: 0,
  } as Handles,
}
let serverA: Server | undefined
let serverB: Server | undefined

test.describe.configure({ mode: 'serial' })

test.beforeAll(async () => {
  FIXTURE.binary = binaryPath()
  const staticDir = path.join(repoRoot(), 'web', 'dist')
  if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
    throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
  }
  const built = makeFixture(FIXTURE.binary)
  Object.assign(FIXTURE, built)
  FIXTURE.handles = deriveHandles(built.rowsA)
  serverA = await startServer(
    FIXTURE.binary,
    FIXTURE.indexA,
    FIXTURE.repo,
    FIXTURE.genA,
    staticDir,
  )
  serverB = await startServer(
    FIXTURE.binary,
    FIXTURE.indexB,
    FIXTURE.repo,
    FIXTURE.genB,
    staticDir,
  )
})

test.afterAll(async () => {
  await stopServer(serverA)
  await stopServer(serverB)
  if (FIXTURE.root) fs.rmSync(FIXTURE.root, { recursive: true, force: true })
})

test('real Git+SCIP A/B two-origin HTTP matches radial raw SQLite/BFS oracle, depth-1 one-hop harmony and coherent root-only contrasts', async () => {
  const handles = FIXTURE.handles
  const cases: Array<{ server: Server; pin: string; rows: RawEdge[] }> = [
    { server: serverA!, pin: FIXTURE.genA, rows: FIXTURE.rowsA },
    { server: serverB!, pin: FIXTURE.genB, rows: FIXTURE.rowsB },
  ]
  for (const scope of cases) {
    for (const symbolId of [handles.root, handles.m1, handles.target]) {
      for (const origin of [ORIGIN_A, ORIGIN_B]) {
        for (const direction of ['outgoing', 'incoming'] as const) {
          for (const depth of [1, 2] as const) {
            const { response } = await directNeighborhood(
              scope.server,
              scope.pin,
              symbolId,
              origin,
              direction,
              depth,
            )
            const oracle = oracleBfs(
              scope.rows,
              symbolId,
              origin,
              direction,
              depth,
            )
            expect(response.nodes, `${symbolId} ${origin} ${direction} d${depth}`).toEqual(
              oracle.nodes,
            )
            expect(response.edges, `${symbolId} ${origin} ${direction} d${depth}`).toEqual(
              oracle.edges,
            )
            expect(response.origin).toBe(origin)
            expect(
              response.edges.every((edge) => edge.origin === origin),
            ).toBe(true)
            if (depth === 1) {
              const oneHop = await directOneHop(
                scope.server,
                scope.pin,
                symbolId,
                origin,
                direction,
              )
              expect(oneHop.truncated).toBe(false)
              expect(response.edges).toEqual(oneHop.edges)
            }
          }
        }
      }
    }
  }

  // Graph shape facts in the real fixture: diamond, parallel, cycle, self-loop,
  // raw incoming orientation, Unicode/long origin and nullable source_file.
  const rootDepth1A = await directNeighborhood(
    serverA!,
    FIXTURE.genA,
    handles.root,
    ORIGIN_A,
    'outgoing',
    1,
  )
  expect(rootDepth1A.response.origin).toBe(ORIGIN_A)
  expect(rootDepth1A.response.edges).toHaveLength(4)
  const nullable = rootDepth1A.response.edges.find(
    (edge) => edge.target_symbol === RAW_UNICODE_EXTERNAL,
  )
  expect(nullable?.source_file).toBeNull()
  expect(nullable?.source_file_id).toBe(999999)
  expect(nullable?.origin).toBe(ORIGIN_A)
  expect(
    rootDepth1A.response.edges.some((edge) =>
      edge.target_symbol.startsWith('cxx . external/ 长证据-'),
    ),
  ).toBe(true)

  const rootDepth2A = await directNeighborhood(
    serverA!,
    FIXTURE.genA,
    handles.root,
    ORIGIN_A,
    'outgoing',
    2,
  )
  expect(rootDepth2A.response.nodes).toHaveLength(6)
  expect(rootDepth2A.response.edges).toHaveLength(7)
  const rootBatch = rootDepth2A.response.edges.filter(
    (edge) => edge.source_symbol_id === handles.root,
  )
  expect(rootBatch).toHaveLength(4)
  expect(
    rootDepth2A.response.edges.some(
      (edge) =>
        edge.source_symbol_id === handles.m1 &&
        edge.target_symbol_id === handles.target,
    ),
  ).toBe(true)
  const parallel = rootDepth2A.response.edges.filter(
    (edge) =>
      edge.source_symbol_id === handles.m1 &&
      edge.target_symbol_id === handles.target,
  )
  expect(parallel).toHaveLength(2)
  expect(new Set(parallel.map((edge) => edge.relationship_id)).size).toBe(2)

  const targetIncomingA = await directNeighborhood(
    serverA!,
    FIXTURE.genA,
    handles.target,
    ORIGIN_A,
    'incoming',
    1,
  )
  expect(targetIncomingA.response.edges.length).toBeGreaterThanOrEqual(4)
  expect(
    targetIncomingA.response.edges.every(
      (edge) => edge.target_symbol_id === handles.target,
    ),
  ).toBe(true)
  expect(
    targetIncomingA.response.edges.some(
      (edge) =>
        edge.source_symbol_id === handles.target &&
        edge.target_symbol_id === handles.target,
    ),
  ).toBe(true)
  const targetOutgoingA = await directNeighborhood(
    serverA!,
    FIXTURE.genA,
    handles.target,
    ORIGIN_A,
    'outgoing',
    1,
  )
  expect(
    targetOutgoingA.response.edges.some(
      (edge) =>
        edge.source_symbol_id === handles.target &&
        edge.target_symbol_id === handles.m1,
    ),
  ).toBe(true)
  expect(
    targetOutgoingA.response.edges.some(
      (edge) =>
        edge.source_symbol_id === handles.target &&
        edge.target_symbol_id === handles.target,
    ),
  ).toBe(true)

  // Origin B has distinct flags on root->m1 and never leaks A edges.
  const rootDepth1B = await directNeighborhood(
    serverA!,
    FIXTURE.genA,
    handles.root,
    ORIGIN_B,
    'outgoing',
    1,
  )
  expect(rootDepth1B.response.edges).toHaveLength(2)
  expect(
    rootDepth1B.response.edges.every((edge) => edge.origin === ORIGIN_B),
  ).toBe(true)
  const bM1 = rootDepth1B.response.edges.find(
    (edge) => edge.target_symbol === RAW_M1,
  )
  expect(bM1?.is_implementation).toBe(true)
  expect(bM1?.is_type_definition).toBe(false)
  const aM1 = rootDepth1A.response.edges.find(
    (edge) => edge.target_symbol === RAW_M1,
  )
  expect(aM1?.is_implementation).toBe(false)
  expect(aM1?.is_type_definition).toBe(true)

  // Unknown origin: complete root-only with zero row work (not partial/error).
  const unknown = await directNeighborhood(
    serverA!,
    FIXTURE.genA,
    handles.root,
    UNKNOWN_ORIGIN,
    'outgoing',
    2,
  )
  expect(unknown.response.origin).toBe(UNKNOWN_ORIGIN)
  expect(unknown.response.nodes).toEqual([
    { symbol_id: handles.root, depth: 0 },
  ])
  expect(unknown.response.edges).toEqual([])
  expect(unknown.response.partial).toBeNull()
  expect(unknown.response.work.candidate_rows_read).toBe(0)
  expect(unknown.response.work.candidate_rows_evaluated).toBe(0)
  expect(unknown.response.work.expanded_nodes).toBe(1)
  expect(unknown.response.work.adjacency_queries).toBe(1)
  const rootOnlyBytes = unknown.response.output_bytes

  // Three coherent root-only contrasts on the real HTTP route: complete
  // unknown-origin 0/0 vs explicit-cap node_budget 1/1 and output_byte_budget
  // 1/1 partial responses. The first is reachable under Web fixed defaults;
  // node_budget needs max_nodes=1 and is excluded from Web UI fixed defaults.
  const nodePartialRaw = await fetch(
    `${serverA!.url}/api/v1/symbols/relationship-neighborhood?snapshot_id=${queryEncode(FIXTURE.genA)}&symbol_id=${handles.root}&origin=${queryEncode(ORIGIN_A)}&direction=outgoing&max_nodes=1`,
  )
  expect(nodePartialRaw.status).toBe(200)
  const nodePartialBody = (await nodePartialRaw.json()) as Record<string, unknown>
  const nodePartial = validateRelationshipNeighborhoodResponse(nodePartialBody, {
    snapshotId: FIXTURE.genA,
    symbolId: handles.root,
    origin: ORIGIN_A,
    direction: 'outgoing',
    depth: 1,
    maxNodes: 1,
    maxEdges: 100,
    maxOutputBytes: 262144,
  })
  expect(nodePartial.partial).toEqual({
    reason: 'node_budget',
    expanded_nodes: 1,
    unexpanded_nodes: 0,
  })
  expect(nodePartial.nodes).toEqual([{ symbol_id: handles.root, depth: 0 }])
  expect(nodePartial.edges).toEqual([])
  expect(nodePartial.work.candidate_rows_evaluated).toBe(1)
  expect(nodePartial.work.candidate_rows_read).toBeGreaterThanOrEqual(1)
  expect(nodePartial.work.candidate_rows_read).toBeLessThanOrEqual(
    nodePartial.work.expanded_nodes * (nodePartial.max_edges + 1),
  )
  expect(nodePartial.output_bytes).toBe(rootOnlyBytes)

  const bytePartialRaw = await fetch(
    `${serverA!.url}/api/v1/symbols/relationship-neighborhood?snapshot_id=${queryEncode(FIXTURE.genA)}&symbol_id=${handles.root}&origin=${queryEncode(ORIGIN_A)}&direction=outgoing&max_output_bytes=${rootOnlyBytes}`,
  )
  expect(bytePartialRaw.status).toBe(200)
  const bytePartialBody = (await bytePartialRaw.json()) as Record<string, unknown>
  const bytePartial = validateRelationshipNeighborhoodResponse(bytePartialBody, {
    snapshotId: FIXTURE.genA,
    symbolId: handles.root,
    origin: ORIGIN_A,
    direction: 'outgoing',
    depth: 1,
    maxNodes: 64,
    maxEdges: 100,
    maxOutputBytes: rootOnlyBytes,
  })
  expect(bytePartial.partial).toEqual({
    reason: 'output_byte_budget',
    expanded_nodes: 1,
    unexpanded_nodes: 0,
  })
  expect(bytePartial.nodes).toEqual([{ symbol_id: handles.root, depth: 0 }])
  expect(bytePartial.edges).toEqual([])
  expect(bytePartial.work.candidate_rows_evaluated).toBe(1)
  expect(bytePartial.work.candidate_rows_read).toBeGreaterThanOrEqual(1)
  expect(bytePartial.work.candidate_rows_read).toBeLessThanOrEqual(
    bytePartial.work.expanded_nodes * (bytePartial.max_edges + 1),
  )
  expect(bytePartial.output_bytes).toBe(rootOnlyBytes)
  expect(unknown.response.partial).toBeNull()
  expect(nodePartial.partial?.reason).not.toBe(bytePartial.partial?.reason)

  // Backend typed 404 unknown handle (including >2^53 exact decimal) and 409
  // pin mismatch are preserved without fallback.
  for (const rawId of ['999999', '9007199254740993', '9223372036854775807']) {
    const response = await fetch(
      `${serverA!.url}/api/v1/symbols/relationship-neighborhood?snapshot_id=${queryEncode(FIXTURE.genA)}&symbol_id=${rawId}&origin=${queryEncode(ORIGIN_A)}&direction=outgoing`,
    )
    expect(response.status).toBe(404)
    const errorBody = (await response.json()) as Record<string, unknown>
    expect(errorBody.code).toBe('not_found')
    expect(errorBody.retryable).toBe(false)
  }
  const wrongPin = await fetch(
    `${serverA!.url}/api/v1/symbols/relationship-neighborhood?snapshot_id=${queryEncode(FIXTURE.genB)}&symbol_id=${handles.root}&origin=${queryEncode(ORIGIN_A)}&direction=outgoing`,
  )
  expect(wrongPin.status).toBe(409)
  expect(((await wrongPin.json()) as Record<string, unknown>).code).toBe(
    'snapshot_mismatch',
  )
  expect(FIXTURE.genA).not.toBe(FIXTURE.genB)
})

test('real CLI/TCP/Chromium UI matches depth1/depth2 HTTP oracle, switches direction/depth/symbol/origin once-encoded, and distinguishes root-only results', async ({
  page,
}) => {
  const handles = FIXTURE.handles
  const requests = recordRequests(page)
  await page.addInitScript(() => {
    ;(window as unknown as { __neighborhoodXss?: number }).__neighborhoodXss =
      undefined
  })
  await openRealSymbol(page, serverA!, FIXTURE.genA, 'root_sym', handles.root)
  await expect(page.locator('.xref-neighborhood-open')).toHaveAttribute(
    'data-symbol-id',
    String(handles.root),
  )
  const originInput = page.locator('.xref-neighborhood-origin-input')
  await expect(originInput).toHaveValue('l1')
  const knownValues = await page
    .locator('.xref-neighborhood-origin-list option')
    .evaluateAll((options) =>
      options.map((option) => (option as HTMLOptionElement).value),
    )
  expect(knownValues).toEqual(['l1', ORIGIN_A, ORIGIN_B])
  expect(knownValues).not.toContain('')
  await expect(page.locator('.xref-neighborhood-direction')).toHaveValue(
    'outgoing',
  )
  await expect(page.locator('.xref-neighborhood-depth')).toHaveValue('1')
  await originInput.fill(ORIGIN_A)
  await expect(page.locator('.xref-neighborhood-note')).toContainText(
    'not a complete call graph',
  )
  expect(neighborhoodRequests(requests)).toHaveLength(0)
  const fileUrlBefore = page.url()
  const historyBefore = await page.evaluate(() => history.length)

  // Depth 1 outgoing ORIGIN_A (special Unicode/space/+/literal %2B origin).
  const oracleDepth1 = await directNeighborhood(
    serverA!,
    FIXTURE.genA,
    handles.root,
    ORIGIN_A,
    'outgoing',
    1,
  )
  await page.locator('.xref-neighborhood-open').click()
  await expect.poll(() => neighborhoodRequests(requests).length).toBe(1)
  const request1 = neighborhoodRequests(requests)[0]
  expect(request1.method).toBe('GET')
  expect(request1.postData).toBeNull()
  expect([...request1.url.searchParams.keys()].sort()).toEqual([
    'depth',
    'direction',
    'origin',
    'snapshot_id',
    'symbol_id',
  ])
  expect(request1.url.searchParams.get('snapshot_id')).toBe(FIXTURE.genA)
  expect(request1.url.searchParams.get('symbol_id')).toBe(String(handles.root))
  expect(request1.url.searchParams.get('origin')).toBe(ORIGIN_A)
  expect(request1.url.searchParams.get('direction')).toBe('outgoing')
  expect(request1.url.searchParams.get('depth')).toBe('1')
  expect(request1.rawUrl).toContain(
    `origin=${encodeURIComponent(ORIGIN_A)}`,
  )
  for (const forbidden of [
    'max_nodes',
    'max_edges',
    'max_output_bytes',
    'cursor',
    'offset',
    'limit',
  ]) {
    expect(request1.url.searchParams.has(forbidden)).toBe(false)
  }
  await expectRenderedMatchesOracle(page, oracleDepth1.response)
  await expect(page.locator('.xref-neighborhood-edge')).toHaveCount(4)
  const renderedEdgeIds = await page
    .locator('.xref-neighborhood-edge')
    .evaluateAll((rows) =>
      rows.map((row) => Number((row as HTMLElement).dataset.relationshipId)),
    )
  expect(renderedEdgeIds).toEqual(
    oracleDepth1.response.edges.map((edge) => edge.relationship_id),
  )
  const nullableIndex = oracleDepth1.response.edges.findIndex(
    (edge) => edge.target_symbol === RAW_UNICODE_EXTERNAL,
  )
  expect(nullableIndex).toBeGreaterThanOrEqual(0)
  await expect(
    page.locator('.xref-neighborhood-edge').nth(nullableIndex),
  ).toContainText('source_file: null')
  await expect(page.locator('.xref-neighborhood-panel')).toContainText(
    'not a complete call graph',
  )
  await expect(page.locator('.xref-neighborhood-panel')).toContainText(
    'source → target',
  )
  await expect(page.locator('.xref-neighborhood-panel img')).toHaveCount(0)
  expect(
    await page.evaluate(
      () => (window as unknown as { __neighborhoodXss?: number }).__neighborhoodXss,
    ),
  ).toBeUndefined()
  expect(page.url()).toBe(fileUrlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)
  // Display-only raw rows never navigate.
  await page.locator('.xref-neighborhood-edge').first().click()
  expect(page.url()).toBe(fileUrlBefore)

  // Duplicate click is deduped to the same single request.
  await page.locator('.xref-neighborhood-open').click()
  await page.waitForTimeout(100)
  expect(neighborhoodRequests(requests)).toHaveLength(1)

  // Depth 2: changing depth closes the stale panel without auto-request;
  // explicit open sends one depth=2 GET matching the raw oracle.
  const oracleDepth2 = await directNeighborhood(
    serverA!,
    FIXTURE.genA,
    handles.root,
    ORIGIN_A,
    'outgoing',
    2,
  )
  await page.locator('.xref-neighborhood-depth').selectOption('2')
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)
  await page.waitForTimeout(80)
  expect(neighborhoodRequests(requests)).toHaveLength(1)
  await page.locator('.xref-neighborhood-open').click()
  await expect.poll(() => neighborhoodRequests(requests).length).toBe(2)
  expect(neighborhoodRequests(requests)[1].url.searchParams.get('depth')).toBe(
    '2',
  )
  await expectRenderedMatchesOracle(page, oracleDepth2.response)
  await expect(page.locator('.xref-neighborhood-node')).toHaveCount(6)
  await expect(page.locator('.xref-neighborhood-edge')).toHaveCount(7)

  // Origin B: no cross-origin edges; explicit origin switch is one raw query.
  const oracleB = await directNeighborhood(
    serverA!,
    FIXTURE.genA,
    handles.root,
    ORIGIN_B,
    'outgoing',
    2,
  )
  await originInput.fill(ORIGIN_B)
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)
  await page.locator('.xref-neighborhood-open').click()
  await expect.poll(() => neighborhoodRequests(requests).length).toBe(3)
  expect(neighborhoodRequests(requests)[2].url.searchParams.get('origin')).toBe(
    ORIGIN_B,
  )
  expect(neighborhoodRequests(requests)[2].url.searchParams.get('depth')).toBe(
    '2',
  )
  await expectRenderedMatchesOracle(page, oracleB.response)
  const bEdgeOrigins = await page
    .locator('.xref-neighborhood-edge')
    .evaluateAll((rows) =>
      rows.map((row) => (row as HTMLElement).dataset.origin),
    )
  expect(bEdgeOrigins.length).toBe(3)
  expect(bEdgeOrigins.every((origin) => origin === ORIGIN_B)).toBe(true)

  // Switch symbol to target_sym: old panel/state is removed; incoming depth 2
  // preserves raw source→target orientation and includes self-loop/parallel.
  await originInput.fill(ORIGIN_A)
  await page.locator('.xref-neighborhood-depth').selectOption('1')
  await clickRealSymbol(page, 'target_sym', handles.target)
  await expect(page.locator('.xref-neighborhood-open')).toHaveAttribute(
    'data-symbol-id',
    String(handles.target),
  )
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)
  const targetUrlBefore = page.url()
  const targetHistoryBefore = await page.evaluate(() => history.length)
  await originInput.fill(ORIGIN_A)
  await page.locator('.xref-neighborhood-direction').selectOption('incoming')
  await page.locator('.xref-neighborhood-depth').selectOption('2')
  const oracleTargetIncoming = await directNeighborhood(
    serverA!,
    FIXTURE.genA,
    handles.target,
    ORIGIN_A,
    'incoming',
    2,
  )
  await page.locator('.xref-neighborhood-open').click()
  await expect.poll(() => neighborhoodRequests(requests).length).toBe(4)
  const request4 = neighborhoodRequests(requests)[3]
  expect(request4.url.searchParams.get('symbol_id')).toBe(
    String(handles.target),
  )
  expect(request4.url.searchParams.get('direction')).toBe('incoming')
  expect(request4.url.searchParams.get('depth')).toBe('2')
  await expectRenderedMatchesOracle(page, oracleTargetIncoming.response)
  const incomingEdges = await page
    .locator('.xref-neighborhood-edge')
    .evaluateAll((rows) =>
      rows.map((row) => ({
        source: Number((row as HTMLElement).dataset.sourceSymbolId),
        target: Number((row as HTMLElement).dataset.targetSymbolId),
      })),
    )
  expect(incomingEdges).toEqual(
    oracleTargetIncoming.response.edges.map((edge) => ({
      source: edge.source_symbol_id,
      target: edge.target_symbol_id,
    })),
  )
  expect(
    incomingEdges.some(
      (edge) => edge.source === handles.target && edge.target === handles.target,
    ),
  ).toBe(true)
  expect(
    incomingEdges.some(
      (edge) => edge.source === handles.m1 && edge.target === handles.target,
    ),
  ).toBe(true)
  expect(page.url()).toBe(targetUrlBefore)
  expect(await page.evaluate(() => history.length)).toBe(targetHistoryBefore)

  // Target outgoing depth 1: cycle back-edge target->m1 plus self-loop, raw
  // source→target orientation preserved.
  await page.locator('.xref-neighborhood-direction').selectOption('outgoing')
  await page.locator('.xref-neighborhood-depth').selectOption('1')
  const oracleTargetOutgoing = await directNeighborhood(
    serverA!,
    FIXTURE.genA,
    handles.target,
    ORIGIN_A,
    'outgoing',
    1,
  )
  await page.locator('.xref-neighborhood-open').click()
  await expect.poll(() => neighborhoodRequests(requests).length).toBe(5)
  await expectRenderedMatchesOracle(page, oracleTargetOutgoing.response)
  expect(oracleTargetOutgoing.response.edges).toHaveLength(2)

  // Unknown raw origin: complete root-only 200, distinct from budget partial.
  await originInput.fill(UNKNOWN_ORIGIN)
  await page.locator('.xref-neighborhood-depth').selectOption('2')
  const oracleUnknown = await directNeighborhood(
    serverA!,
    FIXTURE.genA,
    handles.target,
    UNKNOWN_ORIGIN,
    'outgoing',
    2,
  )
  await page.locator('.xref-neighborhood-open').click()
  await expect.poll(() => neighborhoodRequests(requests).length).toBe(6)
  const request6 = neighborhoodRequests(requests)[5]
  expect(request6.url.searchParams.get('origin')).toBe(UNKNOWN_ORIGIN)
  expect(request6.rawUrl).toContain(
    `origin=${encodeURIComponent(UNKNOWN_ORIGIN)}`,
  )
  await expectRenderedMatchesOracle(page, oracleUnknown.response)
  await expect(page.locator('.xref-neighborhood-result')).toHaveAttribute(
    'data-root-only',
    'true',
  )
  await expect(page.locator('.xref-neighborhood-empty')).toBeVisible()
  await expect(page.locator('.xref-neighborhood-empty')).toContainText(
    'unknown origin',
  )
  await expect(page.locator('.xref-neighborhood-partial')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-root-only-partial')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-node')).toHaveCount(1)
  await expect(page.locator('.xref-neighborhood-edge')).toHaveCount(0)

  // All six neighborhood requests were explicit, once-encoded and same-pin.
  const allNeighborhood = neighborhoodRequests(requests)
  expect(allNeighborhood).toHaveLength(6)
  expect(
    allNeighborhood.every(
      (request) =>
        request.url.searchParams.get('snapshot_id') === FIXTURE.genA &&
        [...request.url.searchParams.keys()].sort().join(',') ===
          'depth,direction,origin,snapshot_id,symbol_id',
    ),
  ).toBe(true)
  // Real server B serves its own fixed genB pin and does not mix generations.
  const oracleBGen = await directNeighborhood(
    serverB!,
    FIXTURE.genB,
    handles.root,
    ORIGIN_B,
    'outgoing',
    1,
  )
  expect(oracleBGen.response.snapshot_id).toBe(FIXTURE.genB)
  await expect(page.locator('.xref-neighborhood-panel')).toContainText(
    UNKNOWN_ORIGIN,
  )
  await expect(page.locator('.xref-neighborhood-meta')).toContainText(
    UNKNOWN_ORIGIN,
  )
})

test('real pending/close/symbol-switch races, real rewritten 404/409 through TCP and controlled coherent partial/503/tamper rejects', async ({
  page,
}) => {
  const handles = FIXTURE.handles
  const requests = recordRequests(page)
  const neighborhoodPattern =
    '**/api/v1/symbols/relationship-neighborhood**'

  // First real request gated in the browser to test duplicate-click dedupe,
  // close drop and a fresh explicit request; route.continue forwards real TCP.
  let gateStarted!: () => void
  const started = new Promise<void>((resolve) => {
    gateStarted = resolve
  })
  let releaseGate!: () => void
  const gate = new Promise<void>((resolve) => {
    releaseGate = resolve
  })
  let gateCount = 0
  let handlerCalls = 0
  const gateHandler = async (route: Route) => {
    handlerCalls += 1
    gateCount += 1
    if (gateCount === 1) {
      gateStarted()
      await gate
    }
    await route.continue()
  }
  await page.route(neighborhoodPattern, gateHandler)
  await openRealSymbol(page, serverA!, FIXTURE.genA, 'root_sym', handles.root)
  await page.locator('.xref-neighborhood-origin-input').fill(ORIGIN_A)
  await page.locator('.xref-neighborhood-open').click()
  await started
  await expect(page.locator('.xref-neighborhood-loading')).toBeVisible()
  await page.locator('.xref-neighborhood-open').click()
  await page.waitForTimeout(80)
  expect(handlerCalls).toBe(1)
  await page.locator('.xref-neighborhood-close').click()
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)
  releaseGate()
  await page.waitForTimeout(150)
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-edge')).toHaveCount(0)
  await expect(page.locator('#xref')).toContainText('RESOLVED')
  await expect(page.locator('.xref-neighborhood-open')).toBeEnabled()
  const oracleRoot = await directNeighborhood(
    serverA!,
    FIXTURE.genA,
    handles.root,
    ORIGIN_A,
    'outgoing',
    1,
  )
  await page.locator('.xref-neighborhood-open').click()
  await expect.poll(() => handlerCalls).toBe(2)
  await expectRenderedMatchesOracle(page, oracleRoot.response)
  await expect(page.locator('.xref-neighborhood-edge')).toHaveCount(4)
  await page.locator('.xref-neighborhood-close').click()
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)

  // Gate a later root request, switch selected symbol while in-flight, then
  // release: the stale response must not revive into the target panel.
  await page.unroute(neighborhoodPattern, gateHandler)
  let switchGateStarted!: () => void
  const switchStarted = new Promise<void>((resolve) => {
    switchGateStarted = resolve
  })
  let releaseSwitch!: () => void
  const switchGate = new Promise<void>((resolve) => {
    releaseSwitch = resolve
  })
  let switchGateCalls = 0
  const switchHandler = async (route: Route) => {
    switchGateCalls += 1
    if (switchGateCalls === 1) {
      switchGateStarted()
      await switchGate
    }
    await route.continue()
  }
  await page.route(neighborhoodPattern, switchHandler)
  await page.locator('.xref-neighborhood-open').click()
  await switchStarted
  await expect(page.locator('.xref-neighborhood-loading')).toBeVisible()
  await clickRealSymbol(page, 'target_sym', handles.target)
  await expect(page.locator('.xref-neighborhood-open')).toHaveAttribute(
    'data-symbol-id',
    String(handles.target),
  )
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)
  releaseSwitch()
  await page.waitForTimeout(150)
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-edge')).toHaveCount(0)
  await page.unroute(neighborhoodPattern, switchHandler)
  const oracleTarget = await directNeighborhood(
    serverA!,
    FIXTURE.genA,
    handles.target,
    ORIGIN_A,
    'outgoing',
    1,
  )
  await page.locator('.xref-neighborhood-origin-input').fill(ORIGIN_A)
  await page.locator('.xref-neighborhood-open').click()
  await expectRenderedMatchesOracle(page, oracleTarget.response)
  await expect(page.locator('.xref-neighborhood-edge')).toHaveCount(2)
  await page.locator('.xref-neighborhood-close').click()

  // Real typed 404 unknown handle and 409 snapshot mismatch: browser requests
  // are rewritten to the real server and real TCP error envelopes are rendered.
  let rewriteMode: 'symbol-404' | 'pin-409' | 'pass' = 'symbol-404'
  let rewriteCalls = 0
  const rewriteHandler = async (route: Route) => {
    rewriteCalls += 1
    const incoming = new URL(route.request().url())
    if (rewriteMode === 'symbol-404') {
      incoming.searchParams.set('symbol_id', '999999')
      await route.continue({ url: incoming.toString() })
      return
    }
    if (rewriteMode === 'pin-409') {
      incoming.searchParams.set('snapshot_id', FIXTURE.genB)
      await route.continue({ url: incoming.toString() })
      return
    }
    await route.continue()
  }
  await page.route(neighborhoodPattern, rewriteHandler)
  await clickRealSymbol(page, 'root_sym', handles.root)
  await page.locator('.xref-neighborhood-origin-input').fill(ORIGIN_A)
  await page.locator('.xref-neighborhood-direction').selectOption('outgoing')
  await page.locator('.xref-neighborhood-depth').selectOption('1')
  await page.locator('.xref-neighborhood-open').click()
  await expect.poll(() => rewriteCalls).toBe(1)
  const notFound = page.locator('.xref-neighborhood-error')
  await expect(notFound).toHaveClass(/xref-neighborhood-not-found/)
  await expect(notFound).toHaveAttribute('data-error-code', 'not_found')
  await expect(notFound).toHaveAttribute('data-http-status', '404')
  await expect(notFound).toContainText('Unknown symbol handle')
  await expect(page.locator('.xref-neighborhood-edge')).toHaveCount(0)
  await expect(page.locator('#xref')).toContainText('RESOLVED')
  await expect(page.locator('.xref-neighborhood-open')).toBeVisible()
  await page.waitForTimeout(80)
  expect(rewriteCalls).toBe(1)

  rewriteMode = 'pin-409'
  await page.locator('.xref-neighborhood-retry').click()
  await expect.poll(() => rewriteCalls).toBe(2)
  const mismatch = page.locator('.xref-neighborhood-error')
  await expect(mismatch).toHaveClass(/xref-neighborhood-snapshot-mismatch/)
  await expect(mismatch).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(mismatch).toHaveAttribute('data-http-status', '409')
  await expect(mismatch).toContainText('No fallback to the current snapshot')
  await expect(mismatch).toContainText(FIXTURE.genA)
  await expect(page.locator('#filebar')).toContainText('graph.c')
  await page.waitForTimeout(80)
  expect(rewriteCalls).toBe(2)

  rewriteMode = 'pass'
  await page.locator('.xref-neighborhood-retry').click()
  await expect.poll(() => rewriteCalls).toBe(3)
  await expectRenderedMatchesOracle(page, oracleRoot.response)
  await expect(page.locator('.xref-neighborhood-edge')).toHaveCount(4)
  await page.unroute(neighborhoodPattern, rewriteHandler)
  await page.locator('.xref-neighborhood-close').click()

  // Controlled coherent mock: output_byte_budget root-only partial with the
  // Web fixed default max_output_bytes=262144 (labeled mock; real server needs
  // an explicit tiny max_output_bytes as verified above). This is clearly
  // distinct from the real unknown-origin complete root-only zero-edge result.
  const rootOnlyCoreBytes = canonicalCoreBytes(
    handles.root,
    [{ symbol_id: handles.root, depth: 0 }],
    [],
  )
  const partialMock = {
    snapshot_id: FIXTURE.genA,
    root_symbol_id: handles.root,
    origin: ORIGIN_A,
    direction: 'outgoing',
    depth: 1,
    max_nodes: 64,
    max_edges: 100,
    max_output_bytes: 262144,
    nodes: [{ symbol_id: handles.root, depth: 0 }],
    edges: [],
    partial: {
      reason: 'output_byte_budget',
      expanded_nodes: 1,
      unexpanded_nodes: 0,
    },
    work: {
      algorithm: 'sqlite_symbol_relationships_origin_index_bfs',
      expanded_nodes: 1,
      unexpanded_nodes: 0,
      adjacency_queries: 1,
      candidate_rows_read: 1,
      candidate_rows_evaluated: 1,
      sqlite_vm_steps: 55,
    },
    output_bytes: rootOnlyCoreBytes,
  }
  expect(
    validateRelationshipNeighborhoodResponse(partialMock, {
      snapshotId: FIXTURE.genA,
      symbolId: handles.root,
      origin: ORIGIN_A,
      direction: 'outgoing',
      depth: 1,
      maxNodes: 64,
      maxEdges: 100,
      maxOutputBytes: 262144,
    }).partial?.reason,
  ).toBe('output_byte_budget')
  let mockMode: 'partial' | 'busy' | 'tamper-nodes' | 'tamper-edge' | 'tamper-bytes' | 'tamper-work' | 'tamper-partial' = 'partial'
  let mockCalls = 0
  const controlledHandler = async (route: Route) => {
    mockCalls += 1
    if (mockMode === 'partial') {
      await route.fulfill({ status: 200, json: partialMock })
      return
    }
    if (mockMode === 'busy') {
      await route.fulfill({
        status: 503,
        json: { error: 'busy', code: 'busy', retryable: true },
      })
      return
    }
    const real = await route.fetch()
    const body = (await real.json()) as Record<string, unknown>
    if (mockMode === 'tamper-nodes') {
      const nodes = body.nodes as Array<Record<string, unknown>>
      ;[nodes[1], nodes[2]] = [nodes[2], nodes[1]]
    } else if (mockMode === 'tamper-edge') {
      const edges = body.edges as Array<Record<string, unknown>>
      edges[0].origin = 'other-origin'
    } else if (mockMode === 'tamper-bytes') {
      body.output_bytes = Number(body.output_bytes) + 1
    } else if (mockMode === 'tamper-work') {
      ;(body.work as Record<string, unknown>).adjacency_queries = 99
    } else if (mockMode === 'tamper-partial') {
      body.partial = {
        reason: 'node_budget',
        expanded_nodes: 1,
        unexpanded_nodes: 0,
      }
    }
    await route.fulfill({ status: 200, json: body })
  }
  await page.route(neighborhoodPattern, controlledHandler)
  await page.locator('.xref-neighborhood-open').click()
  await expect.poll(() => mockCalls).toBe(1)
  await expect(page.locator('.xref-neighborhood-result')).toHaveAttribute(
    'data-partial',
    'true',
  )
  await expect(page.locator('.xref-neighborhood-result')).toHaveAttribute(
    'data-partial-reason',
    'output_byte_budget',
  )
  await expect(page.locator('.xref-neighborhood-result')).toHaveAttribute(
    'data-root-only',
    'true',
  )
  await expect(page.locator('.xref-neighborhood-partial')).toBeVisible()
  await expect(page.locator('.xref-neighborhood-root-only-partial')).toContainText(
    'NOT a complete zero-edge result',
  )
  await expect(page.locator('.xref-neighborhood-empty')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-complete')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-edges-empty-partial')).toContainText(
    'does not claim relationships are absent',
  )
  await expect(page.locator('.xref-neighborhood-work-candidate_rows_read')).toHaveAttribute(
    'data-value',
    '1',
  )

  mockMode = 'busy'
  await page.locator('.xref-neighborhood-close').click()
  await page.locator('.xref-neighborhood-open').click()
  await expect.poll(() => mockCalls).toBe(2)
  const busy = page.locator('.xref-neighborhood-error')
  await expect(busy).toHaveClass(/xref-neighborhood-busy/)
  await expect(busy).toHaveAttribute('data-error-code', 'busy')
  await expect(busy).toHaveAttribute('data-http-status', '503')
  await expect(busy).toHaveAttribute('data-retryable', 'true')
  await expect(busy).toContainText('retryable=true')
  await expect(page.locator('.xref-neighborhood-edge')).toHaveCount(0)

  // Tampered real 200 responses: nodes/edge/bytes/work/partial fail closed.
  const tamperModes = [
    'tamper-nodes',
    'tamper-edge',
    'tamper-bytes',
    'tamper-work',
    'tamper-partial',
  ] as const
  for (const tamper of tamperModes) {
    mockMode = tamper
    await page.locator('.xref-neighborhood-retry').click()
    await expect.poll(() => mockCalls).toBe(2 + tamperModes.indexOf(tamper) + 1)
    const rejected = page.locator('.xref-neighborhood-response-mismatch')
    await expect(rejected, tamper).toHaveCount(1)
    await expect(rejected, tamper).toHaveAttribute(
      'data-error-code',
      'relationship_neighborhood_response_mismatch',
    )
    await expect(rejected, tamper).toHaveAttribute('data-http-status', '502')
    await expect(rejected, tamper).toContainText('Response rejected')
    await expect(page.locator('.xref-neighborhood-node'), tamper).toHaveCount(0)
    await expect(page.locator('.xref-neighborhood-edge'), tamper).toHaveCount(0)
    await expect(page.locator('#xref'), tamper).toContainText('RESOLVED')
    await expect(page.locator('.xref-neighborhood-open'), tamper).toBeVisible()
    await page.waitForTimeout(60)
    expect(mockCalls, tamper).toBe(2 + tamperModes.indexOf(tamper) + 1)
  }

  // Explicit retry after controlled errors returns to the real server.
  await page.unroute(neighborhoodPattern, controlledHandler)
  await page.locator('.xref-neighborhood-retry').click()
  await expectRenderedMatchesOracle(page, oracleRoot.response)
  await expect(page.locator('.xref-neighborhood-error')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-edge')).toHaveCount(4)
  expect(rewriteCalls).toBe(3)
  expect(neighborhoodRequests(requests).length).toBeGreaterThanOrEqual(12)
  expect(
    await page.evaluate(
      () => (window as unknown as { __neighborhoodXss?: number }).__neighborhoodXss,
    ),
  ).toBeUndefined()
})
