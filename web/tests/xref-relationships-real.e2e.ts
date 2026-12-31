import { expect, test, type Page, type Route } from '@playwright/test'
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

function write(repo: string, rel: string, content: string) {
  const full = path.join(repo, rel)
  fs.mkdirSync(path.dirname(full), { recursive: true })
  fs.writeFileSync(full, content)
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

function makeScipBytes(repo: string): Buffer {
  const document: number[] = stringField(1, 'demo.c')
  document.push(
    ...messageField(
      2,
      occurrence(0, 4, 13, 'cxx . demo/ Source#'),
    ),
  )
  document.push(
    ...messageField(
      2,
      occurrence(1, 4, 13, 'cxx . demo/ Target#'),
    ),
  )
  const sourceSymbol: number[] = stringField(1, 'cxx . demo/ Source#')
  const relationships: Array<[string, Record<string, boolean>]> = [
    ['cxx . demo/ Target#', { is_reference: true }],
    ['cxx . demo/ Other#', { is_type_definition: true }],
    ['local 0', { is_type_definition: true }],
    ['cxx . external/ Missing#', { is_reference: true }],
    ['cxx . demo/ Impl#', { is_implementation: true }],
    ['cxx . demo/ Def#', { is_definition: true }],
  ]
  for (let index = 0; index < 5; index += 1) {
    relationships.push([`cxx . demo/ Extra${index}#`, { is_reference: true }])
  }
  for (const [symbol, flags] of relationships) {
    sourceSymbol.push(...messageField(4, relationship(symbol, flags)))
  }
  document.push(...messageField(3, sourceSymbol))
  document.push(...varintField(6, 1))
  const metadata = stringField(3, `file://${repo}`)
  const index = [...messageField(1, metadata), ...messageField(2, document)]
  return Buffer.from(index)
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

interface RelationshipEdge {
  relationship_id: number
  origin: string
  source_symbol: string
  target_symbol: string
  source_symbol_id: number
  target_symbol_id: number
  source_file_id: number | null
  source_file: string | null
  is_reference: boolean
  is_implementation: boolean
  is_type_definition: boolean
  is_definition: boolean
}

interface RelationshipsPage {
  snapshot_id: string
  symbol_id: number
  direction: string
  origin: string | null
  limit: number
  edges: RelationshipEdge[]
  truncated: boolean
}

async function directRelationships(
  server: Server,
  snapshot: string,
  symbolId: number,
  direction: string,
): Promise<RelationshipsPage> {
  const response = await fetch(
    `${server.url}/api/v1/relationships?snapshot_id=${encodeURIComponent(snapshot)}&symbol_id=${symbolId}&direction=${direction}`,
  )
  expect(response.status).toBe(200)
  return (await response.json()) as RelationshipsPage
}

async function directSymbolId(
  server: Server,
  snapshot: string,
  line0: number,
  character: number,
): Promise<number> {
  const response = await fetch(
    `${server.url}/api/v1/xref?path=demo.c&line=${line0}&character=${character}&snapshot_id=${encodeURIComponent(snapshot)}`,
  )
  expect(response.status).toBe(200)
  const body = (await response.json()) as { primary_symbol_id: number }
  return body.primary_symbol_id
}

function nullMissingSourceFile(index: string, snapshot: string) {
  const db = new DatabaseSync(
    path.join(index, 'generations', snapshot, 'index.sqlite'),
  )
  try {
    db.exec(
      "PRAGMA foreign_keys=OFF; UPDATE symbol_relationships SET source_file_id=999999 WHERE origin='A' AND target_raw_symbol='cxx . external/ Missing#'; PRAGMA foreign_keys=ON; PRAGMA wal_checkpoint(TRUNCATE);",
    )
  } finally {
    db.close()
  }
}

function makeFixture(binary: string): {
  root: string
  repo: string
  indexA: string
  indexB: string
  genA: string
  genB: string
} {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-xref-rel-'))
  const repo = path.join(root, 'repo')
  const indexA = path.join(root, 'index-a')
  const indexB = path.join(root, 'index-b')
  fs.mkdirSync(repo, { recursive: true })
  git(repo, ['init', '-q'])
  git(repo, ['config', 'user.email', 'xref-relationships-real@example.test'])
  git(repo, ['config', 'user.name', 'Xref Relationships Real Test'])
  git(repo, ['config', 'core.autocrlf', 'false'])
  git(repo, ['config', 'commit.gpgsign', 'false'])
  write(
    repo,
    'demo.c',
    'int source_fn(void) { return 0; }\nint target_fn(void) { return 1; }\n',
  )
  commitAll(repo, 'generation A')
  const scipA = path.join(root, 'scip-A')
  const scipB = path.join(root, 'scip-B')
  fs.writeFileSync(scipA, makeScipBytes(repo))
  fs.writeFileSync(scipB, makeScipBytes(repo))
  runChecked(binary, ['index', repo, '-o', indexA])
  runChecked(binary, ['import-scip', scipA, '-i', indexA, '--origin', 'A'])
  runChecked(binary, ['import-scip', scipB, '-i', indexA, '--origin', 'B'])
  const genA = fs.readFileSync(path.join(indexA, 'CURRENT'), 'utf8').trim()
  nullMissingSourceFile(indexA, genA)

  write(
    repo,
    'demo.c',
    'int source_fn(void) { return 2; }\nint target_fn(void) { return 3; }\n',
  )
  commitAll(repo, 'generation B')
  runChecked(binary, ['index', repo, '-o', indexB])
  runChecked(binary, ['import-scip', scipA, '-i', indexB, '--origin', 'A'])
  runChecked(binary, ['import-scip', scipB, '-i', indexB, '--origin', 'B'])
  const genB = fs.readFileSync(path.join(indexB, 'CURRENT'), 'utf8').trim()
  expect(genA).not.toBe(genB)
  return { root, repo, indexA, indexB, genA, genB }
}

async function assertRenderedEdges(
  page: Page,
  oracle: RelationshipsPage,
) {
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(
    oracle.edges.length,
  )
  const renderedIds: string[] = []
  for (let index = 0; index < oracle.edges.length; index += 1) {
    const edge = oracle.edges[index]
    const row = page.locator('.xref-relationships-edge').nth(index)
    renderedIds.push((await row.getAttribute('data-relationship-id')) ?? '')
    expect(await row.getAttribute('data-origin')).toBe(edge.origin)
    const text = (await row.textContent()) ?? ''
    expect(text).toContain(`origin ${edge.origin}`)
    expect(text).toContain(edge.source_symbol)
    expect(text).toContain(edge.target_symbol)
    expect(text).toContain(`relationship_id: ${edge.relationship_id}`)
    expect(text).toContain(
      `source_file: ${edge.source_file === null ? 'null' : edge.source_file}`,
    )
    for (const flag of [
      'is_reference',
      'is_implementation',
      'is_type_definition',
      'is_definition',
    ] as const) {
      expect(text).toContain(`${flag}: ${String(edge[flag])}`)
    }
  }
  expect(renderedIds).toEqual(
    oracle.edges.map((edge) => String(edge.relationship_id)),
  )
}

function relationshipRequestLog(page: Page): URL[] {
  const requests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.endsWith('/api/v1/relationships')) requests.push(url)
  })
  return requests
}

let binary = ''
let fixtureRoot = ''
let repo = ''
let indexA = ''
let indexB = ''
let genA = ''
let genB = ''
let sourceA = 0
let targetA = 0
let sourceB = 0
let targetB = 0
let serverA: Server | undefined
let serverB: Server | undefined

test.describe.configure({ mode: 'serial' })

test.beforeAll(async () => {
  binary = binaryPath()
  const staticDir = path.join(repoRoot(), 'web', 'dist')
  if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
    throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
  }
  const fixture = makeFixture(binary)
  fixtureRoot = fixture.root
  repo = fixture.repo
  indexA = fixture.indexA
  indexB = fixture.indexB
  genA = fixture.genA
  genB = fixture.genB
  serverA = await startServer(binary, indexA, repo, genA, staticDir)
  serverB = await startServer(binary, indexB, repo, genB, staticDir)
  sourceA = await directSymbolId(serverA, genA, 0, 5)
  targetA = await directSymbolId(serverA, genA, 1, 5)
  sourceB = await directSymbolId(serverB, genB, 0, 5)
  targetB = await directSymbolId(serverB, genB, 1, 5)
  expect(sourceA).not.toBe(targetA)
})

test.afterAll(async () => {
  await stopServer(serverA)
  await stopServer(serverB)
  if (fixtureRoot) fs.rmSync(fixtureRoot, { recursive: true, force: true })
})

test('real-server stored SCIP relationships match fixed-pin HTTP oracle with raw evidence, flags, nullable file, empty and truncation', async ({
  page,
}) => {
  const oracleOutgoing = await directRelationships(
    serverA!,
    genA,
    sourceA,
    'outgoing',
  )
  expect(oracleOutgoing.limit).toBe(20)
  expect(oracleOutgoing.truncated).toBe(true)
  expect(oracleOutgoing.edges).toHaveLength(20)
  expect(oracleOutgoing.edges.some((edge) => edge.origin === 'A')).toBe(true)
  expect(oracleOutgoing.edges.some((edge) => edge.origin === 'B')).toBe(true)
  const nullEdge = oracleOutgoing.edges.find(
    (edge) => edge.target_symbol === 'cxx . external/ Missing#',
  )
  expect(nullEdge?.origin).toBe('A')
  expect(nullEdge?.source_file).toBeNull()
  expect(nullEdge?.source_file_id).toBe(999999)
  for (const flag of [
    'is_reference',
    'is_implementation',
    'is_type_definition',
    'is_definition',
  ] as const) {
    expect(oracleOutgoing.edges.some((edge) => edge[flag] === true)).toBe(true)
    expect(oracleOutgoing.edges.some((edge) => edge[flag] === false)).toBe(true)
  }
  const oracleIncomingSource = await directRelationships(
    serverA!,
    genA,
    sourceA,
    'incoming',
  )
  expect(oracleIncomingSource.edges).toEqual([])
  expect(oracleIncomingSource.truncated).toBe(false)
  const oracleIncomingTarget = await directRelationships(
    serverA!,
    genA,
    targetA,
    'incoming',
  )
  expect(oracleIncomingTarget.truncated).toBe(false)
  expect(oracleIncomingTarget.edges.map((edge) => edge.origin)).toEqual([
    'A',
    'B',
  ])

  const requests = relationshipRequestLog(page)
  await page.goto(
    `${serverA!.url}/?path=demo.c&line=1&snapshot_id=${encodeURIComponent(genA)}`,
  )
  await expect(page.locator('.xref-symbol')).toHaveCount(2)
  await page.locator('.xref-symbol').nth(0).click()
  await expect(page.locator('#xref')).toContainText('RESOLVED')
  await expect(page.locator('.xref-relationships-open')).toHaveAttribute(
    'data-symbol-id',
    String(sourceA),
  )
  await expect(page.locator('.xref-relationships-note')).toContainText(
    'raw stored SCIP producer evidence',
  )
  await expect(page.locator('.xref-relationships-note')).toContainText(
    'not inferred callers/callees',
  )
  await expect(page.locator('.xref-relationships-direction')).toHaveValue(
    'outgoing',
  )
  await page.waitForTimeout(150)
  expect(requests).toEqual([])

  const urlBefore = page.url()
  const historyBefore = await page.evaluate(() => history.length)
  await page.locator('.xref-relationships-open').click()
  await expect(page.locator('.xref-relationships-panel')).toBeVisible()
  await expect(page.locator('.xref-relationships-meta')).toContainText(genA)
  await expect(page.locator('.xref-relationships-meta')).toContainText(
    `symbol ${sourceA}`,
  )
  await assertRenderedEdges(page, oracleOutgoing)
  const truncated = page.locator('.xref-relationships-truncated')
  await expect(truncated).toBeVisible()
  await expect(truncated).toContainText('first 20')
  await expect(truncated).toContainText('no Load more')
  await expect(truncated).toContainText('does not infer a total')
  await expect(
    page.locator('.xref-relationships-panel button', {
      hasText: /load more|next|page/i,
    }),
  ).toHaveCount(0)
  await expect(page.locator('.xref-relationships-empty')).toHaveCount(0)
  expect(requests).toHaveLength(1)
  expect([...requests[0].searchParams.keys()].sort()).toEqual([
    'direction',
    'snapshot_id',
    'symbol_id',
  ])
  expect(requests[0].searchParams.get('snapshot_id')).toBe(genA)
  expect(requests[0].searchParams.get('symbol_id')).toBe(String(sourceA))
  expect(requests[0].searchParams.get('direction')).toBe('outgoing')
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)

  // Edge rows are display-only evidence and never navigate.
  await page.locator('.xref-relationships-edge').first().click()
  expect(page.url()).toBe(urlBefore)
  await expect(page.locator('#filebar')).toContainText('demo.c')

  // Direction switch: incoming Source# is a confirmed empty success.
  await page.locator('.xref-relationships-direction').selectOption('incoming')
  expect(requests).toHaveLength(1)
  await page.locator('.xref-relationships-open').click()
  await expect(page.locator('.xref-relationships-empty')).toBeVisible()
  await expect(page.locator('.xref-relationships-empty')).toContainText(
    'No stored SCIP relationships',
  )
  await expect(page.locator('.xref-relationships-truncated')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(0)
  expect(requests).toHaveLength(2)
  expect(requests[1].searchParams.get('direction')).toBe('incoming')
  expect(requests[1].searchParams.get('snapshot_id')).toBe(genA)
  expect(requests[1].searchParams.get('symbol_id')).toBe(String(sourceA))

  // A second symbol replaces the first detail: old panel dies, explicit
  // selection exposes Target# and incoming shows both origins without truncation.
  await page.locator('.xref-symbol').nth(1).click()
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-open')).toHaveAttribute(
    'data-symbol-id',
    String(targetA),
  )
  const targetUrlBefore = page.url()
  const targetHistoryBefore = await page.evaluate(() => history.length)
  await page.locator('.xref-relationships-direction').selectOption('incoming')
  await page.locator('.xref-relationships-open').click()
  await expect.poll(() => requests.length).toBe(3)
  expect(requests[2].searchParams.get('snapshot_id')).toBe(genA)
  expect(requests[2].searchParams.get('symbol_id')).toBe(String(targetA))
  expect(requests[2].searchParams.get('direction')).toBe('incoming')
  await assertRenderedEdges(page, oracleIncomingTarget)
  await expect(page.locator('.xref-relationships-empty')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-truncated')).toHaveCount(0)
  expect(page.url()).toBe(targetUrlBefore)
  expect(await page.evaluate(() => history.length)).toBe(targetHistoryBefore)

  // Repeated explicit request works (no dead button) and keeps fixed pin.
  await page.locator('.xref-relationships-open').click()
  await expect.poll(() => requests.length).toBe(4)
  await assertRenderedEdges(page, oracleIncomingTarget)
  await page.locator('.xref-relationships-close').click()
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-open')).toBeFocused()
  await expect(page.locator('.xref-refs')).toBeVisible()
  await expect(page.locator('#xref')).toContainText('RESOLVED')
})

test('real-server generation B pin, unavailable old pin zero requests, typed errors and same-pin retry', async ({
  page,
}) => {
  const oracleB = await directRelationships(serverB!, genB, sourceB, 'outgoing')
  expect(oracleB.snapshot_id).toBe(genB)
  expect(oracleB.truncated).toBe(true)
  expect(oracleB.edges).toHaveLength(20)
  expect(
    oracleB.edges.find(
      (edge) => edge.target_symbol === 'cxx . external/ Missing#',
    )?.source_file,
  ).toBe('demo.c')

  const requests = relationshipRequestLog(page)
  await page.goto(
    `${serverB!.url}/?path=demo.c&line=1&snapshot_id=${encodeURIComponent(genB)}`,
  )
  await expect(page.locator('.xref-symbol')).toHaveCount(2)
  await page.locator('.xref-symbol').nth(0).click()
  await expect(page.locator('.xref-relationships-open')).toHaveAttribute(
    'data-symbol-id',
    String(sourceB),
  )
  await page.locator('.xref-relationships-open').click()
  await expect(page.locator('.xref-relationships-meta')).toContainText(genB)
  await assertRenderedEdges(page, oracleB)
  expect(requests).toHaveLength(1)
  expect(requests[0].searchParams.get('snapshot_id')).toBe(genB)
  expect(requests[0].searchParams.get('symbol_id')).toBe(String(sourceB))
  expect(requests[0].searchParams.get('direction')).toBe('outgoing')

  // Old pinned URL on a newer server is explicitly unavailable and sends no
  // relationship request; it never falls back to CURRENT.
  requests.length = 0
  await page.goto(
    `${serverB!.url}/?path=demo.c&line=1&snapshot_id=${encodeURIComponent(genA)}`,
  )
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('.xref-relationships-open')).toHaveCount(0)
  await page.waitForTimeout(150)
  expect(requests).toEqual([])
  expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(genA)

  // Drive the real client through item errors and same-pin/symbol/direction retry.
  let mode: 'not-found' | 'mismatch' | 'internal' | 'pass' = 'not-found'
  const handler = async (route: Route) => {
    const url = new URL(route.request().url())
    if (!url.pathname.endsWith('/api/v1/relationships')) {
      await route.continue()
      return
    }
    if (mode === 'not-found') {
      await route.fulfill({
        status: 404,
        contentType: 'application/json',
        body: JSON.stringify({
          error: 'symbol 3 does not exist in this snapshot',
          code: 'not_found',
        }),
      })
      return
    }
    if (mode === 'mismatch') {
      await route.fulfill({
        status: 409,
        contentType: 'application/json',
        body: JSON.stringify({
          error: 'snapshot mismatch: server serves a different snapshot',
          code: 'snapshot_mismatch',
        }),
      })
      return
    }
    if (mode === 'internal') {
      await route.fulfill({
        status: 500,
        contentType: 'application/json',
        body: JSON.stringify({ error: 'relationship store down', code: 'internal' }),
      })
      return
    }
    await route.continue()
  }
  await page.route('**/api/v1/relationships**', handler)
  // Fresh page at generation B.
  await page.goto(
    `${serverB!.url}/?path=demo.c&line=1&snapshot_id=${encodeURIComponent(genB)}`,
  )
  await expect(page.locator('.xref-symbol')).toHaveCount(2)
  await page.locator('.xref-symbol').nth(0).click()
  await expect(page.locator('.xref-relationships-open')).toHaveAttribute(
    'data-symbol-id',
    String(sourceB),
  )
  const urlBeforeErrors = page.url()
  const historyBeforeErrors = await page.evaluate(() => history.length)
  requests.length = 0
  await page.locator('.xref-relationships-open').click()
  const error = page.locator('.xref-relationships-error')
  await expect(error).toHaveClass(/xref-relationships-not-found/)
  await expect(error).toHaveAttribute('data-error-code', 'not_found')
  await expect(error).toHaveAttribute('data-http-status', '404')
  await expect(error).toContainText('Unknown symbol handle')
  await expect(page.locator('.xref-relationships-empty')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(0)

  mode = 'mismatch'
  await page.locator('.xref-relationships-retry').click()
  await expect(error).toHaveClass(/xref-relationships-snapshot-mismatch/)
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toContainText('No fallback to the current snapshot was performed')
  await expect(error).toContainText(genB)
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(0)

  mode = 'internal'
  await page.locator('.xref-relationships-retry').click()
  await expect(error).toHaveAttribute('data-error-code', 'internal')
  await expect(error).toHaveAttribute('data-http-status', '500')
  await expect(error).toContainText('HTTP 500')
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(0)

  mode = 'pass'
  await page.locator('.xref-relationships-retry').click()
  await expect(page.locator('.xref-relationships-error')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-empty')).toHaveCount(0)
  await assertRenderedEdges(page, oracleB)
  expect(requests).toHaveLength(4)
  expect(
    requests.every(
      (request) =>
        request.searchParams.get('snapshot_id') === genB &&
        request.searchParams.get('symbol_id') === String(sourceB) &&
        request.searchParams.get('direction') === 'outgoing' &&
        [...request.searchParams.keys()].sort().join(',') ===
          'direction,snapshot_id,symbol_id',
    ),
  ).toBe(true)
  expect(page.url()).toBe(urlBeforeErrors)
  expect(await page.evaluate(() => history.length)).toBe(historyBeforeErrors)
  await page.unroute('**/api/v1/relationships**', handler)

  // Real TCP wrong pin remains typed 409 (no CURRENT fallback) for diagnostics.
  const wrongPin = await fetch(
    `${serverB!.url}/api/v1/relationships?snapshot_id=${encodeURIComponent(genA)}&symbol_id=${sourceB}&direction=outgoing`,
  )
  expect(wrongPin.status).toBe(409)
  const wrongPinBody = (await wrongPin.json()) as { code: string }
  expect(wrongPinBody.code).toBe('snapshot_mismatch')
})

test('real-server pending relationship response is dropped after switching symbol or closing, then explicit new request works', async ({
  page,
}) => {
  let releaseFirst!: () => void
  const firstGate = new Promise<void>((resolve) => {
    releaseFirst = resolve
  })
  let firstHeld = false
  const handler = async (route: Route) => {
    const url = new URL(route.request().url())
    if (!url.pathname.endsWith('/api/v1/relationships')) {
      await route.continue()
      return
    }
    if (!firstHeld && url.searchParams.get('symbol_id') === String(sourceA)) {
      firstHeld = true
      await firstGate
    }
    await route.continue()
  }
  await page.route('**/api/v1/relationships**', handler)
  const requests = relationshipRequestLog(page)
  await page.goto(
    `${serverA!.url}/?path=demo.c&line=1&snapshot_id=${encodeURIComponent(genA)}`,
  )
  await expect(page.locator('.xref-symbol')).toHaveCount(2)
  await page.locator('.xref-symbol').nth(0).click()
  await expect(page.locator('.xref-relationships-open')).toHaveAttribute(
    'data-symbol-id',
    String(sourceA),
  )
  await page.locator('.xref-relationships-open').click()
  await expect(page.locator('.xref-relationships-loading')).toBeVisible()
  await page.locator('.xref-symbol').nth(1).click()
  await expect(page.locator('.xref-relationships-open')).toHaveAttribute(
    'data-symbol-id',
    String(targetA),
  )
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  releaseFirst()
  await page.waitForTimeout(200)
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-edge')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-open')).toBeEnabled()
  await page.unroute('**/api/v1/relationships**', handler)

  // New explicit request for the second symbol still works after the stale one.
  const oracleTarget = await directRelationships(
    serverA!,
    genA,
    targetA,
    'incoming',
  )
  requests.length = 0
  await page.locator('.xref-relationships-direction').selectOption('incoming')
  await page.locator('.xref-relationships-open').click()
  await expect.poll(() => requests.length).toBe(1)
  expect(requests[0].searchParams.get('symbol_id')).toBe(String(targetA))
  expect(requests[0].searchParams.get('direction')).toBe('incoming')
  await assertRenderedEdges(page, oracleTarget)
  await page.locator('.xref-relationships-close').click()
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  await expect(page.locator('.xref-relationships-open')).toBeFocused()
})
