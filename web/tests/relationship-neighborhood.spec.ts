import { expect, test, type Page, type Route } from '@playwright/test'
import fs from 'node:fs'
import path from 'node:path'
import {
  RelationshipNeighborhoodResponseError,
  validateRelationshipNeighborhoodResponse,
} from '../src/relationshipNeighborhood'

// Issue #297 hermetic browser tests for the fixed-snapshot single-origin
// bounded raw relationship neighborhood panel
// (GET /api/v1/symbols/relationship-neighborhood). Real Git/TCP/Chromium
// coverage lives in relationship-neighborhood-real.e2e.ts.

const SNAPSHOT = 'fixture-neighborhood-snap'
const OLD_SNAPSHOT = 'fixture-neighborhood-old'
const SPECIAL_ORIGIN = 'A + %2B 中'
const OTHER_ORIGIN = 'B'
const UNKNOWN_ORIGIN = '未知 + %2B'
const ROOT_ID = 7
const BETA_ID = 8

function repoRoot(): string {
  let dir = process.cwd()
  while (!fs.existsSync(path.join(dir, 'Cargo.toml'))) {
    const parent = path.dirname(dir)
    if (parent === dir) throw new Error('could not locate repository root')
    dir = parent
  }
  return dir
}

interface EdgeFixture {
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

function makeEdge(
  origin: string,
  overrides: Partial<EdgeFixture> = {},
): EdgeFixture {
  return {
    relationship_id: 1,
    origin,
    source_symbol: 'raw source',
    target_symbol: 'raw target',
    source_symbol_id: ROOT_ID,
    target_symbol_id: BETA_ID,
    source_file_id: 11,
    source_file: 'src/demo.c',
    is_reference: true,
    is_implementation: false,
    is_type_definition: false,
    is_definition: false,
    ...overrides,
  }
}

function canonicalCoreBytes(
  rootSymbolId: number,
  nodes: Array<{ symbol_id: number; depth: number }>,
  edges: EdgeFixture[],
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

interface NeighborhoodParams {
  snapshot?: string
  root?: number
  origin: string
  direction?: 'incoming' | 'outgoing'
  depth?: 1 | 2
  nodes?: Array<{ symbol_id: number; depth: number }>
  edges?: EdgeFixture[]
  partial?: {
    reason: 'node_budget' | 'edge_budget' | 'output_byte_budget'
    expanded_nodes: number
    unexpanded_nodes: number
  } | null
  work?: Record<string, unknown>
  max_nodes?: number
  max_edges?: number
  max_output_bytes?: number
}

function makeNeighborhoodResponse(
  params: NeighborhoodParams,
): Record<string, unknown> {
  const snapshot = params.snapshot ?? SNAPSHOT
  const root = params.root ?? ROOT_ID
  const direction = params.direction ?? 'outgoing'
  const depth = params.depth ?? 1
  const nodes = params.nodes ?? [{ symbol_id: root, depth: 0 }]
  const edges = params.edges ?? []
  const partial = params.partial ?? null
  const maxNodes = params.max_nodes ?? 64
  const maxEdges = params.max_edges ?? 100
  const maxOutputBytes = params.max_output_bytes ?? 262144
  const inScope = nodes.filter((node) => node.depth < depth).length
  const work =
    params.work ??
    {
      algorithm: 'sqlite_symbol_relationships_origin_index_bfs',
      expanded_nodes: inScope,
      unexpanded_nodes: 0,
      adjacency_queries: inScope,
      candidate_rows_read: edges.length,
      candidate_rows_evaluated: edges.length,
      sqlite_vm_steps: inScope * 10 + 5,
    }
  const response: Record<string, unknown> = {
    snapshot_id: snapshot,
    root_symbol_id: root,
    origin: params.origin,
    direction,
    depth,
    max_nodes: maxNodes,
    max_edges: maxEdges,
    max_output_bytes: maxOutputBytes,
    nodes,
    edges,
    partial,
    work,
    output_bytes: 0,
  }
  response.output_bytes = canonicalCoreBytes(root, nodes, edges)
  return response
}

function rootOnlyCompleteResponse(
  origin: string,
  direction: 'incoming' | 'outgoing' = 'outgoing',
  depth: 1 | 2 = 1,
): Record<string, unknown> {
  return makeNeighborhoodResponse({
    origin,
    direction,
    depth,
    nodes: [{ symbol_id: ROOT_ID, depth: 0 }],
    edges: [],
    work: {
      algorithm: 'sqlite_symbol_relationships_origin_index_bfs',
      expanded_nodes: 1,
      unexpanded_nodes: 0,
      adjacency_queries: 1,
      candidate_rows_read: 0,
      candidate_rows_evaluated: 0,
      sqlite_vm_steps: 30,
    },
  })
}

function rootOnlyOutputBytePartialResponse(
  origin: string,
): Record<string, unknown> {
  return makeNeighborhoodResponse({
    origin,
    depth: 1,
    nodes: [{ symbol_id: ROOT_ID, depth: 0 }],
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
      sqlite_vm_steps: 30,
    },
  })
}

const span = (
  name: string,
  line: number,
  start: number,
  end: number,
  symbolId: number,
) => ({
  start_line: line,
  start_character: start,
  end_line: line,
  end_character: end,
  name,
  kind: 'function',
  role: 'definition',
  status: 'resolved',
  symbol_id: symbolId,
  candidate_count: null,
  origins: ['l1'],
  scheme: 'l1',
  confidence: 'heuristic',
})

function location(line: number, start: number, end: number) {
  return {
    path: 'src/demo.c',
    start_line: line,
    start_character: start,
    end_line: line,
    end_character: end,
  }
}

function target(
  symbolId: number,
  name: string,
  line: number,
  start: number,
  end: number,
) {
  const loc = location(line, start, end)
  return {
    symbol_id: symbolId,
    rank: 0,
    confidence: 'heuristic',
    name,
    kind: 'function',
    role: 'definition',
    scheme: 'l1',
    raw_symbol: name,
    location: loc,
    definition: loc,
    via: null,
    origins: ['l1'],
  }
}

interface MockResponse {
  status?: number
  json?: unknown
  body?: string
  contentType?: string
  abort?: boolean
  delayMs?: number
}

interface MockOptions {
  relationshipNeighborhoodFeature?: boolean
  relationshipNeighborhoodEndpoint?: boolean
  relationshipLimits?: Record<string, unknown> | null
  relationshipsCapability?: boolean
  statsCoverage?: Array<{ origin: string; state: string; count: number }>
  neighborhood?:
    | MockResponse
    | ((url: URL) => MockResponse | Promise<MockResponse>)
  xrefSymbolId?: number
}

function delay(ms: number) {
  return ms > 0
    ? new Promise((resolve) => setTimeout(resolve, ms))
    : Promise.resolve()
}

async function fulfillMock(
  route: Route,
  mock: MockResponse,
  fallbackStatus = 200,
) {
  if (mock.delayMs) await delay(mock.delayMs)
  if (mock.abort) {
    await route.abort('failed')
    return
  }
  const status = mock.status ?? fallbackStatus
  if (mock.body !== undefined || mock.contentType !== undefined) {
    await route.fulfill({
      status,
      contentType: mock.contentType ?? 'text/plain',
      body: mock.body ?? '',
    })
    return
  }
  await route.fulfill({ status, json: mock.json ?? {} })
}

function capabilitiesBody(options: MockOptions): Record<string, unknown> {
  const feature = options.relationshipNeighborhoodFeature !== false
  const endpoint = options.relationshipNeighborhoodEndpoint !== false
  const limits: Record<string, unknown> = {
    tree_page_size_max: 500,
  }
  if (options.relationshipLimits !== null) {
    Object.assign(limits, {
      relationship_neighborhood_depth_default: 1,
      relationship_neighborhood_depth_max: 2,
      relationship_neighborhood_nodes_max: 64,
      relationship_neighborhood_edges_max: 100,
      relationship_neighborhood_output_bytes_max: 262144,
      ...(options.relationshipLimits ?? {}),
    })
  }
  return {
    snapshot_id: SNAPSHOT,
    endpoints: [
      '/api/v1/capabilities',
      '/api/v1/stats',
      '/api/v1/tree',
      '/api/v1/file',
      '/api/v1/file/symbols',
      '/api/v1/xref',
      '/api/v1/xref/spans',
      '/api/v1/refs',
      '/api/v1/relationships',
      ...(endpoint ? ['/api/v1/symbols/relationship-neighborhood'] : []),
    ],
    limits,
    features: {
      tree_direct_children_pagination: true,
      relationships: options.relationshipsCapability === true,
      ...(feature ? { relationship_neighborhood: true } : {}),
    },
  }
}

function defaultXrefResponse(
  url: URL,
  symbolIdOverride?: number,
): Record<string, unknown> {
  const line = Number(url.searchParams.get('line') ?? '0')
  const symbolId = symbolIdOverride ?? (line === 1 ? BETA_ID : ROOT_ID)
  const name = symbolId === BETA_ID ? 'beta' : 'alpha'
  const start = 4
  const end = symbolId === BETA_ID ? 8 : 9
  return {
    snapshot_id: SNAPSHOT,
    status: 'resolved',
    primary_symbol_id: symbolId,
    targets: [
      {
        ...target(symbolId, name, line, start, end),
        role: 'definition',
      },
    ],
    refs_for: null,
    refs_endpoint: '/api/v1/refs',
    via_reference: false,
    candidate_count: 1,
    candidates_truncated: false,
  }
}

async function installMocks(page: Page, options: MockOptions = {}) {
  await page.route('**/api/v1/**', async (route) => {
    const url = new URL(route.request().url())
    const p = url.pathname.replace(/^\/openxref/, '')
    const success = (json: unknown) => route.fulfill({ status: 200, json })
    if (p === '/api/v1/stats') {
      await success({
        snapshot_id: SNAPSHOT,
        generation: SNAPSHOT,
        files: 1,
        symbols: 2,
        refs: 0,
        indexed_files: 1,
        coverage: {
          by_origin: options.statsCoverage ?? [],
          uncovered_snapshot_files: 0,
          skipped_scip_documents: 0,
        },
      })
      return
    }
    if (p === '/api/v1/capabilities') {
      await success(capabilitiesBody(options))
      return
    }
    if (p === '/api/v1/tree') {
      await success({
        snapshot_id: SNAPSHOT,
        entries: [],
        ...(url.searchParams.get('limit') !== null
          ? { complete: true, next_cursor: null }
          : {}),
      })
      return
    }
    if (p === '/api/v1/file') {
      const lines = [
        'int alpha(void) { return 1; }',
        'int beta(void) { return 2; }',
      ]
      const start = Number(url.searchParams.get('start_line') ?? '0')
      const requestedEndRaw = url.searchParams.get('end_line')
      const requestedEnd =
        requestedEndRaw === null ? lines.length : Number(requestedEndRaw)
      const end = Math.min(lines.length, Math.max(start, requestedEnd))
      await success({
        snapshot_id: SNAPSHOT,
        path: url.searchParams.get('path') ?? 'src/demo.c',
        lang: 'c',
        encoding: 'utf-8-lossy',
        start_line: start,
        end_line: end,
        total_lines: lines.length,
        lines: lines.slice(start, end),
      })
      return
    }
    if (p === '/api/v1/file/symbols') {
      await success({
        snapshot_id: SNAPSHOT,
        path: url.searchParams.get('path') ?? '',
        symbols: [],
        truncated: false,
      })
      return
    }
    if (p === '/api/v1/refs') {
      await success({
        snapshot_id: SNAPSHOT,
        references: [],
        next_offset: null,
        complete: true,
      })
      return
    }
    if (p === '/api/v1/xref/spans') {
      await success({
        snapshot_id: SNAPSHOT,
        path: url.searchParams.get('path') ?? 'src/demo.c',
        start_line: 0,
        end_line: 2,
        complete: true,
        truncated: false,
        spans_truncated: false,
        includes_truncated: false,
        includes_skipped_invalid: 0,
        partial_reason: null,
        spans: [
          span('alpha', 0, 4, 9, ROOT_ID),
          span('beta', 1, 4, 8, BETA_ID),
        ],
      })
      return
    }
    if (p === '/api/v1/xref') {
      await success(defaultXrefResponse(url, options.xrefSymbolId))
      return
    }
    if (p === '/api/v1/relationships') {
      await success({
        snapshot_id: SNAPSHOT,
        symbol_id: Number(url.searchParams.get('symbol_id') ?? ROOT_ID),
        direction: url.searchParams.get('direction') ?? 'outgoing',
        origin: null,
        limit: 20,
        edges: [],
        truncated: false,
      })
      return
    }
    if (p === '/api/v1/symbols/relationship-neighborhood') {
      const custom =
        typeof options.neighborhood === 'function'
          ? await options.neighborhood(url)
          : options.neighborhood
      if (custom) {
        await fulfillMock(route, custom)
        return
      }
      await fulfillMock(
        route,
        { status: 200, json: rootOnlyCompleteResponse(url.searchParams.get('origin') ?? '') },
      )
      return
    }
    await route.fulfill({
      status: 404,
      json: { error: `unmocked ${p}`, code: 'not_found', retryable: false },
    })
  })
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

function relationshipsRequests(records: RequestRecord[]) {
  return records.filter(
    (record) =>
      record.url.pathname.replace(/^\/openxref/, '') === '/api/v1/relationships',
  )
}

async function openAlphaFile(page: Page) {
  await page.goto(
    `./?path=src/demo.c&line=1&snapshot_id=${encodeURIComponent(SNAPSHOT)}`,
  )
  await expect(page.locator('.xref-symbol')).toHaveCount(2)
  await page.locator('.xref-symbol').filter({ hasText: 'alpha' }).click()
  await expect(page.locator('#xref')).toContainText('RESOLVED')
  await expect(page.locator('.xref-neighborhood-entry')).toBeVisible()
}

async function openAlpha(page: Page) {
  await openAlphaFile(page)
  await expect(page.locator('.xref-neighborhood-open')).toHaveAttribute(
    'data-symbol-id',
    String(ROOT_ID),
  )
}

async function clickBeta(page: Page) {
  await page.locator('.xref-symbol').filter({ hasText: 'beta' }).click()
  await expect(page.locator('#xref')).toContainText('RESOLVED')
  await expect(page.locator('.xref-neighborhood-open')).toHaveAttribute(
    'data-symbol-id',
    String(BETA_ID),
  )
}

test('Web validator mirrors the shared Python parity fixture and rejects forged mutations', () => {
  const fixturePath = path.join(
    repoRoot(),
    'tools',
    'fixtures',
    'relationship-neighborhood-validator-parity.json',
  )
  const fixture = JSON.parse(fs.readFileSync(fixturePath, 'utf8')) as {
    schema: string
    cases: Array<{
      name: string
      accept: boolean
      args: {
        snapshot_id: string
        symbol_id: number
        origin: string
        direction: 'incoming' | 'outgoing'
        depth: number
        max_nodes: number
        max_edges: number
        max_output_bytes: number
      }
      payload: Record<string, unknown>
    }>
  }
  expect(fixture.schema).toBe(
    'openxref-relationship-neighborhood-validator-parity-v1',
  )
  expect(fixture.cases).toHaveLength(26)
  let accepted = 0
  let rejected = 0
  for (const item of fixture.cases) {
    const expected = {
      snapshotId: item.args.snapshot_id,
      symbolId: item.args.symbol_id,
      origin: item.args.origin,
      direction: item.args.direction,
      depth: item.args.depth,
      maxNodes: item.args.max_nodes,
      maxEdges: item.args.max_edges,
      maxOutputBytes: item.args.max_output_bytes,
    }
    if (item.accept) {
      accepted += 1
      const validated = validateRelationshipNeighborhoodResponse(
        item.payload,
        expected,
      )
      expect(validated.snapshot_id).toBe(item.args.snapshot_id)
      expect(validated.output_bytes).toBeGreaterThan(0)
    } else {
      rejected += 1
      expect(
        () => validateRelationshipNeighborhoodResponse(item.payload, expected),
        item.name,
      ).toThrow(RelationshipNeighborhoodResponseError)
    }
  }
  expect([accepted, rejected]).toEqual([13, 13])

  // Root-only node_budget partial is valid only with an explicit max_nodes=1
  // expectation; the Web fixed default max_nodes=64 must reject it rather than
  // conflating it with a complete unknown-origin zero-edge result.
  const rootNodePartial = fixture.cases.find(
    (item) => item.name === 'partial_node_budget_root_only',
  )!
  expect(rootNodePartial.accept).toBe(true)
  expect(() =>
    validateRelationshipNeighborhoodResponse(rootNodePartial.payload, {
      snapshotId: 'gen-parity',
      symbolId: 10,
      origin: 'producer-a@1',
      direction: 'outgoing',
      depth: 1,
      maxNodes: 64,
      maxEdges: 100,
      maxOutputBytes: 262144,
    }),
  ).toThrow(RelationshipNeighborhoodResponseError)

  // Additional fail-closed contract controls beyond the shared fixture.
  const base = makeNeighborhoodResponse({
    root: 10,
    origin: SPECIAL_ORIGIN,
    depth: 2,
    nodes: [
      { symbol_id: 10, depth: 0 },
      { symbol_id: 11, depth: 1 },
      { symbol_id: 12, depth: 1 },
      { symbol_id: 13, depth: 2 },
    ],
    edges: [
      makeEdge(SPECIAL_ORIGIN, {
        relationship_id: 1,
        source_symbol_id: 10,
        target_symbol_id: 11,
      }),
      makeEdge(SPECIAL_ORIGIN, {
        relationship_id: 2,
        source_symbol_id: 10,
        target_symbol_id: 12,
        source_file: null,
        source_file_id: 999999,
      }),
      makeEdge(SPECIAL_ORIGIN, {
        relationship_id: 3,
        source_symbol_id: 11,
        target_symbol_id: 13,
        is_definition: true,
        is_reference: false,
      }),
    ],
    work: {
      algorithm: 'sqlite_symbol_relationships_origin_index_bfs',
      expanded_nodes: 3,
      unexpanded_nodes: 0,
      adjacency_queries: 3,
      candidate_rows_read: 3,
      candidate_rows_evaluated: 3,
      sqlite_vm_steps: 120,
    },
  })
  const expected = {
    snapshotId: SNAPSHOT,
    symbolId: 10,
    origin: SPECIAL_ORIGIN,
    direction: 'outgoing' as const,
    depth: 2,
    maxNodes: 64,
    maxEdges: 100,
    maxOutputBytes: 262144,
  }
  expect(
    validateRelationshipNeighborhoodResponse(base, expected).output_bytes,
  ).toBe(canonicalCoreBytes(10, base.nodes as never, base.edges as never))

  const mutations: Array<[string, (r: Record<string, unknown>) => void]> = [
    ['extra root field', (r) => void (r.root = '/tmp/secret')],
    ['missing work field', (r) => void delete (r.work as Record<string, unknown>).algorithm],
    ['wrong snapshot', (r) => void (r.snapshot_id = 'other-pin')],
    ['wrong origin', (r) => void (r.origin = 'other-origin')],
    ['wrong direction', (r) => void (r.direction = 'incoming')],
    ['wrong depth', (r) => void (r.depth = 1)],
    ['wrong max_nodes echo', (r) => void (r.max_nodes = 63)],
    ['wrong output_bytes', (r) => void (r.output_bytes = Number(r.output_bytes) + 1)],
    ['nodes reversed', (r) => {
      const nodes = r.nodes as Array<Record<string, unknown>>
      ;[nodes[1], nodes[2]] = [nodes[2], nodes[1]]
    }],
    ['duplicate node', (r) => {
      const nodes = r.nodes as Array<Record<string, unknown>>
      nodes[1] = { symbol_id: 10, depth: 1 }
    }],
    ['edge endpoint missing', (r) => {
      const edges = r.edges as Array<Record<string, unknown>>
      edges[0].target_symbol_id = 999
      const core = {
        root_symbol_id: r.root_symbol_id,
        nodes: r.nodes,
        edges: r.edges,
      }
      r.output_bytes = new TextEncoder().encode(JSON.stringify(core)).length
    }],
    ['edge origin mixed', (r) => {
      const edges = r.edges as Array<Record<string, unknown>>
      edges[0].origin = 'other-origin'
    }],
    ['edge flags non-boolean', (r) => {
      const edges = r.edges as Array<Record<string, unknown>>
      edges[0].is_reference = 1
    }],
    ['edge duplicate id', (r) => {
      const edges = r.edges as Array<Record<string, unknown>>
      edges[1].relationship_id = edges[0].relationship_id
    }],
    ['work expanded mismatch', (r) => {
      const work = r.work as Record<string, unknown>
      work.adjacency_queries = 99
    }],
    ['work expanded too large', (r) => {
      const work = r.work as Record<string, unknown>
      work.expanded_nodes = 99
    }],
    ['complete zero-edge with candidate rows', (r) => {
      r.nodes = [{ symbol_id: 10, depth: 0 }]
      r.edges = []
      r.work = {
        algorithm: 'sqlite_symbol_relationships_origin_index_bfs',
        expanded_nodes: 1,
        unexpanded_nodes: 0,
        adjacency_queries: 1,
        candidate_rows_read: 1,
        candidate_rows_evaluated: 1,
        sqlite_vm_steps: 30,
      }
      r.output_bytes = canonicalCoreBytes(10, [{ symbol_id: 10, depth: 0 }], [])
    }],
    ['partial counters mismatch work', (r) => {
      r.partial = {
        reason: 'edge_budget',
        expanded_nodes: 1,
        unexpanded_nodes: 0,
      }
    }],
  ]
  for (const [label, mutate] of mutations) {
    const mutated = JSON.parse(JSON.stringify(base)) as Record<string, unknown>
    mutate(mutated)
    expect(
      () => validateRelationshipNeighborhoodResponse(mutated, expected),
      label,
    ).toThrow(RelationshipNeighborhoodResponseError)
  }
})

test('capability gate requires feature, endpoint and exact bounded limits with zero requests', async ({
  page,
}) => {
  const requests = recordRequests(page)
  const variantBase: MockOptions = {
    relationshipNeighborhoodFeature: true,
    relationshipNeighborhoodEndpoint: true,
    relationshipLimits: null,
  }
  const limits = {
    relationship_neighborhood_depth_default: 1,
    relationship_neighborhood_depth_max: 2,
    relationship_neighborhood_nodes_max: 64,
    relationship_neighborhood_edges_max: 100,
    relationship_neighborhood_output_bytes_max: 262144,
  }
  const cases: Array<[string, Partial<MockOptions>, string]> = [
    [
      'feature absent',
      { relationshipNeighborhoodFeature: false },
      'features.relationship_neighborhood_not_advertised',
    ],
    [
      'endpoint missing',
      { relationshipNeighborhoodEndpoint: false },
      'endpoints_missing_relationship_neighborhood',
    ],
    [
      'limits missing',
      { relationshipLimits: null },
      'relationship_neighborhood_limits_invalid',
    ],
    [
      'depth default wrong',
      { relationshipLimits: { ...limits, relationship_neighborhood_depth_default: 2 } },
      'relationship_neighborhood_limits_unsupported',
    ],
    [
      'depth max wrong',
      { relationshipLimits: { ...limits, relationship_neighborhood_depth_max: 3 } },
      'relationship_neighborhood_limits_unsupported',
    ],
    [
      'nodes max wrong',
      { relationshipLimits: { ...limits, relationship_neighborhood_nodes_max: 1 } },
      'relationship_neighborhood_limits_unsupported',
    ],
    [
      'edges max wrong',
      { relationshipLimits: { ...limits, relationship_neighborhood_edges_max: 101 } },
      'relationship_neighborhood_limits_unsupported',
    ],
    [
      'output bytes max wrong',
      { relationshipLimits: { ...limits, relationship_neighborhood_output_bytes_max: 262145 } },
      'relationship_neighborhood_limits_unsupported',
    ],
    [
      'non-integer limit',
      { relationshipLimits: { ...limits, relationship_neighborhood_edges_max: '100' } },
      'relationship_neighborhood_limits_invalid',
    ],
  ]
  for (const [label, patch, issue] of cases) {
    await page.unroute('**/api/v1/**')
    requests.length = 0
    await installMocks(page, { ...variantBase, ...patch })
    await openAlphaFile(page)
    const unavailable = page.locator('.xref-neighborhood-unavailable')
    await expect(unavailable, label).toBeVisible()
    await expect(unavailable).toHaveAttribute('data-capability-issue', issue)
    await expect(page.locator('.xref-neighborhood-open'), label).toHaveCount(0)
    await expect(page.locator('.xref-neighborhood-panel'), label).toHaveCount(0)
    await page.waitForTimeout(60)
    expect(neighborhoodRequests(requests), label).toHaveLength(0)
  }

  // Feature absent must be independent from #129 relationships capability.
  await page.unroute('**/api/v1/**')
  requests.length = 0
  await installMocks(page, {
    relationshipNeighborhoodFeature: false,
    relationshipLimits: limits,
    relationshipsCapability: true,
  })
  await openAlphaFile(page)
  await expect(page.locator('.xref-neighborhood-unavailable')).toBeVisible()
  await expect(page.locator('.xref-relationships-open')).toBeVisible()
  expect(relationshipsRequests(requests)).toHaveLength(0)
  expect(neighborhoodRequests(requests)).toHaveLength(0)

  // A selected symbol that is not a positive JS safe integer is rejected
  // locally with a typed error and zero requests (no JS rounding/substitution).
  await page.unroute('**/api/v1/**')
  requests.length = 0
  await installMocks(page, {
    relationshipLimits: limits,
    xrefSymbolId: 9007199254740992,
  })
  await openAlphaFile(page)
  const invalid = page.locator('.xref-neighborhood-invalid-symbol')
  await expect(invalid).toBeVisible()
  await expect(invalid).toHaveAttribute('data-error-code', 'invalid_symbol_id')
  await expect(invalid).toContainText('exact')
  await expect(page.locator('.xref-neighborhood-open')).toHaveCount(0)
  await expect(page.locator('#xref')).toContainText('RESOLVED')
  await page.waitForTimeout(60)
  expect(neighborhoodRequests(requests)).toHaveLength(0)
})

test('exact once-encoded GET renders raw metadata, switches direction/depth/origin and keeps panels mutually exclusive', async ({
  page,
}) => {
  const requests = recordRequests(page)
  const edgeOne = makeEdge(SPECIAL_ORIGIN, {
    relationship_id: 41,
    origin: SPECIAL_ORIGIN,
    source_symbol: 'raw <img src=x onerror="window.__neighborhoodXss=1"> 中文',
    target_symbol: 'local 1 + %2B',
    source_symbol_id: ROOT_ID,
    target_symbol_id: BETA_ID,
    source_file_id: 999999,
    source_file: null,
    is_reference: true,
    is_implementation: false,
    is_type_definition: true,
    is_definition: false,
  })
  const depth1Response = makeNeighborhoodResponse({
    origin: SPECIAL_ORIGIN,
    direction: 'outgoing',
    depth: 1,
    nodes: [
      { symbol_id: ROOT_ID, depth: 0 },
      { symbol_id: BETA_ID, depth: 1 },
    ],
    edges: [edgeOne],
    work: {
      algorithm: 'sqlite_symbol_relationships_origin_index_bfs',
      expanded_nodes: 1,
      unexpanded_nodes: 0,
      adjacency_queries: 1,
      candidate_rows_read: 1,
      candidate_rows_evaluated: 1,
      sqlite_vm_steps: 77,
    },
  })
  const depth2Response = makeNeighborhoodResponse({
    origin: SPECIAL_ORIGIN,
    direction: 'outgoing',
    depth: 2,
    nodes: [
      { symbol_id: ROOT_ID, depth: 0 },
      { symbol_id: BETA_ID, depth: 1 },
      { symbol_id: 9, depth: 2 },
    ],
    edges: [
      edgeOne,
      makeEdge(SPECIAL_ORIGIN, {
        relationship_id: 42,
        source_symbol: 'local 1 + %2B',
        target_symbol: 'local 2',
        source_symbol_id: BETA_ID,
        target_symbol_id: 9,
        is_reference: false,
        is_definition: true,
      }),
    ],
    work: {
      algorithm: 'sqlite_symbol_relationships_origin_index_bfs',
      expanded_nodes: 2,
      unexpanded_nodes: 0,
      adjacency_queries: 2,
      candidate_rows_read: 2,
      candidate_rows_evaluated: 2,
      sqlite_vm_steps: 99,
    },
  })
  await installMocks(page, {
    relationshipsCapability: true,
    statsCoverage: [
      { origin: SPECIAL_ORIGIN, state: 'covered', count: 1 },
      { origin: OTHER_ORIGIN, state: 'covered', count: 1 },
    ],
    neighborhood: (url) => {
      const origin = url.searchParams.get('origin') ?? ''
      const direction = url.searchParams.get('direction') ?? ''
      const depth = Number(url.searchParams.get('depth'))
      if (origin === UNKNOWN_ORIGIN) {
        return {
          status: 200,
          json: rootOnlyCompleteResponse(
            UNKNOWN_ORIGIN,
            direction === 'incoming' ? 'incoming' : 'outgoing',
            depth === 2 ? 2 : 1,
          ),
        }
      }
      if (origin === SPECIAL_ORIGIN && direction === 'incoming' && depth === 2) {
        return {
          status: 200,
          json: makeNeighborhoodResponse({
            origin: SPECIAL_ORIGIN,
            direction: 'incoming',
            depth: 2,
          }),
        }
      }
      return {
        status: 200,
        json: depth === 2 ? depth2Response : depth1Response,
      }
    },
  })
  await openAlpha(page)
  expect(neighborhoodRequests(requests)).toHaveLength(0)
  const originInput = page.locator('.xref-neighborhood-origin-input')
  await expect(originInput).toHaveValue(SPECIAL_ORIGIN)
  await expect(
    page.locator('.xref-neighborhood-origin-list option'),
  ).toHaveCount(3)
  await expect(page.locator('.xref-neighborhood-direction')).toHaveValue(
    'outgoing',
  )
  await expect(page.locator('.xref-neighborhood-depth')).toHaveValue('1')
  await expect(page.locator('.xref-neighborhood-note')).toContainText(
    'not a complete call graph',
  )
  await expect(page.locator('.xref-neighborhood-note')).toContainText(
    'source→target',
  )
  const urlBefore = page.url()
  const historyBefore = await page.evaluate(() => history.length)

  await page.locator('.xref-neighborhood-open').click()
  await expect(page.locator('.xref-neighborhood-panel')).toBeVisible()
  await expect(page.locator('.xref-neighborhood-result')).toHaveAttribute(
    'data-state',
    'success',
  )
  expect(neighborhoodRequests(requests)).toHaveLength(1)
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
  expect(request1.url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  expect(request1.url.searchParams.get('symbol_id')).toBe(String(ROOT_ID))
  expect(request1.url.searchParams.get('origin')).toBe(SPECIAL_ORIGIN)
  expect(request1.url.searchParams.get('direction')).toBe('outgoing')
  expect(request1.url.searchParams.get('depth')).toBe('1')
  expect(request1.rawUrl).toContain(
    'origin=A%20%2B%20%252B%20%E4%B8%AD',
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
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)

  const result = page.locator('.xref-neighborhood-result')
  await expect(result).toHaveAttribute('data-origin', SPECIAL_ORIGIN)
  await expect(result).toHaveAttribute('data-direction', 'outgoing')
  await expect(result).toHaveAttribute('data-depth', '1')
  await expect(result).toHaveAttribute('data-partial', 'false')
  await expect(result).toHaveAttribute('data-complete', 'true')
  await expect(result).toHaveAttribute('data-node-count', '2')
  await expect(result).toHaveAttribute('data-edge-count', '1')
  await expect(page.locator('.xref-neighborhood-node')).toHaveCount(2)
  const rootNode = page.locator('.xref-neighborhood-node').first()
  await expect(rootNode).toHaveAttribute('data-root', 'true')
  await expect(rootNode).toHaveAttribute('data-symbol-id', String(ROOT_ID))
  await expect(rootNode).toHaveAttribute('data-depth', '0')
  await expect(rootNode).toContainText('root')
  await expect(rootNode).toContainText('depth 0')
  const edgeRow = page.locator('.xref-neighborhood-edge')
  await expect(edgeRow).toHaveCount(1)
  await expect(edgeRow).toHaveAttribute('data-relationship-id', '41')
  await expect(edgeRow).toHaveAttribute('data-origin', SPECIAL_ORIGIN)
  await expect(edgeRow).toHaveAttribute(
    'data-source-symbol-id',
    String(ROOT_ID),
  )
  await expect(edgeRow).toHaveAttribute(
    'data-target-symbol-id',
    String(BETA_ID),
  )
  await expect(edgeRow).toHaveAttribute('data-source-file-id', '999999')
  await expect(edgeRow).toHaveAttribute('data-source-file', '')
  await expect(edgeRow).toHaveAttribute('data-raw-direction', 'source->target')
  await expect(edgeRow).toContainText(
    'raw <img src=x onerror="window.__neighborhoodXss=1"> 中文',
  )
  await expect(edgeRow).toContainText('local 1 + %2B')
  await expect(edgeRow).toContainText('source_file: null')
  await expect(edgeRow).toContainText('source_file_id: 999999')
  await expect(edgeRow).toContainText('relationship_id: 41')
  await expect(edgeRow).toContainText('raw stored edge orientation: source → target')
  await expect(edgeRow.locator('[data-flag="is_reference"]')).toHaveAttribute(
    'data-value',
    'true',
  )
  await expect(
    edgeRow.locator('[data-flag="is_type_definition"]'),
  ).toHaveAttribute('data-value', 'true')
  await expect(page.locator('.xref-neighborhood-work-field')).toHaveCount(7)
  await expect(page.locator('.xref-neighborhood-work-sqlite_vm_steps')).toHaveAttribute(
    'data-value',
    '77',
  )
  await expect(page.locator('.xref-neighborhood-partial')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-complete')).toContainText(
    'not a complete call graph',
  )
  await expect(page.locator('.xref-neighborhood-panel img')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-edge a')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-edge button')).toHaveCount(0)
  expect(
    await page.evaluate(
      () => (window as unknown as { __neighborhoodXss?: number }).__neighborhoodXss,
    ),
  ).toBeUndefined()
  // Edge rows are display-only evidence and never navigate.
  await edgeRow.click()
  expect(page.url()).toBe(urlBefore)

  // Duplicate explicit click for the same still-connected panel is deduped.
  await page.locator('.xref-neighborhood-open').click()
  await page.waitForTimeout(80)
  expect(neighborhoodRequests(requests)).toHaveLength(1)

  // Changing depth invalidates the stale panel without issuing a request;
  // the next explicit open sends exactly one depth=2 GET.
  await page.locator('.xref-neighborhood-depth').selectOption('2')
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-open')).toBeVisible()
  await page.waitForTimeout(80)
  expect(neighborhoodRequests(requests)).toHaveLength(1)
  await page.locator('.xref-neighborhood-open').click()
  await expect.poll(() => neighborhoodRequests(requests).length).toBe(2)
  await expect(page.locator('.xref-neighborhood-result')).toHaveAttribute(
    'data-depth',
    '2',
  )
  await expect(page.locator('.xref-neighborhood-edge')).toHaveCount(2)
  await expect(page.locator('.xref-neighborhood-node')).toHaveCount(3)
  expect(neighborhoodRequests(requests)[1].url.searchParams.get('depth')).toBe(
    '2',
  )

  // Changing direction and literal unknown origin closes the old panel with
  // zero automatic request; explicit open sends the raw unknown origin once
  // and renders the complete root-only zero-edge result distinctly.
  await page.locator('.xref-neighborhood-direction').selectOption('incoming')
  await originInput.fill(UNKNOWN_ORIGIN)
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)
  await page.waitForTimeout(80)
  expect(neighborhoodRequests(requests)).toHaveLength(2)
  await page.locator('.xref-neighborhood-open').click()
  await expect.poll(() => neighborhoodRequests(requests).length).toBe(3)
  const request3 = neighborhoodRequests(requests)[2]
  expect(request3.url.searchParams.get('origin')).toBe(UNKNOWN_ORIGIN)
  expect(request3.url.searchParams.get('direction')).toBe('incoming')
  expect(request3.url.searchParams.get('depth')).toBe('2')
  expect(request3.rawUrl).toContain(
    'origin=%E6%9C%AA%E7%9F%A5%20%2B%20%252B',
  )
  await expect(page.locator('.xref-neighborhood-result')).toHaveAttribute(
    'data-partial',
    'false',
  )
  await expect(page.locator('.xref-neighborhood-result')).toHaveAttribute(
    'data-root-only',
    'true',
  )
  await expect(page.locator('.xref-neighborhood-empty')).toBeVisible()
  await expect(page.locator('.xref-neighborhood-empty')).toContainText(
    'Complete zero-edge result',
  )
  await expect(page.locator('.xref-neighborhood-empty')).toContainText(
    'unknown origin',
  )
  await expect(page.locator('.xref-neighborhood-partial')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-root-only-partial')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-node')).toHaveCount(1)
  await expect(page.locator('.xref-neighborhood-edge')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-work-candidate_rows_read')).toHaveAttribute(
    'data-value',
    '0',
  )
  await expect(page.locator('.xref-neighborhood-work-candidate_rows_evaluated')).toHaveAttribute(
    'data-value',
    '0',
  )
  await expect(page.locator('.xref-neighborhood-panel img')).toHaveCount(0)

  // Close restores focus and never alters file/symbol/refs or URL/history.
  await page.locator('.xref-neighborhood-close').click()
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-open')).toBeFocused()
  await expect(page.locator('#filebar')).toContainText('demo.c')
  await expect(page.locator('#xref')).toContainText('RESOLVED')
  await expect(page.locator('.xref-refs')).toBeVisible()
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)

  // #129 single-hop panel remains independent and mutually exclusive.
  await page.locator('.xref-relationships-open').click()
  await expect(page.locator('.xref-relationships-panel')).toBeVisible()
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)
  expect(relationshipsRequests(requests)).toHaveLength(1)
  await page.locator('.xref-neighborhood-open').click()
  await expect(page.locator('.xref-neighborhood-panel')).toBeVisible()
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  expect(neighborhoodRequests(requests)).toHaveLength(4)
  await expect(page.locator('.xref-neighborhood-edge')).toHaveCount(0)
  await page.locator('.xref-neighborhood-close').click()
  expect(neighborhoodRequests(requests)).toHaveLength(4)
})

test('empty or NUL origin is a local typed error with zero requests', async ({
  page,
}) => {
  const requests = recordRequests(page)
  await installMocks(page, {
    neighborhood: {
      status: 200,
      json: rootOnlyCompleteResponse(SPECIAL_ORIGIN),
    },
  })
  await openAlpha(page)
  const originInput = page.locator('.xref-neighborhood-origin-input')
  await originInput.fill('')
  await page.locator('.xref-neighborhood-open').click()
  const error = page.locator('.xref-neighborhood-input-error')
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-error-code', 'invalid_origin')
  await expect(error).toContainText('no all/default origin')
  await expect(error).toContainText('no request was sent')
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)
  await expect(page.locator('#filebar')).toContainText('demo.c')
  await expect(page.locator('#xref')).toContainText('RESOLVED')
  await page.waitForTimeout(80)
  expect(neighborhoodRequests(requests)).toHaveLength(0)

  // NUL is rejected locally too (no request, no origin substitution).
  await originInput.evaluate((element) => {
    const input = element as HTMLInputElement
    input.value = 'bad\u0000origin'
    input.dispatchEvent(new Event('input', { bubbles: true }))
  })
  await page.locator('.xref-neighborhood-open').click()
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-error-code', 'invalid_origin')
  await expect(error).toContainText('NUL-free')
  await page.waitForTimeout(80)
  expect(neighborhoodRequests(requests)).toHaveLength(0)

  // A valid raw replacement after the local error still opens explicitly once.
  await originInput.fill(SPECIAL_ORIGIN)
  await page.locator('.xref-neighborhood-open').click()
  await expect.poll(() => neighborhoodRequests(requests).length).toBe(1)
  await expect(page.locator('.xref-neighborhood-result')).toHaveAttribute(
    'data-state',
    'success',
  )
})

test('strict typed errors, non-JSON/HTML and forged success responses preserve the file/symbol and never auto-retry', async ({
  page,
}) => {
  const requests = recordRequests(page)
  let mode: MockResponse = {
    status: 400,
    json: { error: 'bad request', code: 'bad_request', retryable: false },
  }
  const validResponse = makeNeighborhoodResponse({
    origin: SPECIAL_ORIGIN,
    depth: 1,
    nodes: [
      { symbol_id: ROOT_ID, depth: 0 },
      { symbol_id: BETA_ID, depth: 1 },
    ],
    edges: [makeEdge(SPECIAL_ORIGIN, { relationship_id: 301 })],
    work: {
      algorithm: 'sqlite_symbol_relationships_origin_index_bfs',
      expanded_nodes: 1,
      unexpanded_nodes: 0,
      adjacency_queries: 1,
      candidate_rows_read: 1,
      candidate_rows_evaluated: 1,
      sqlite_vm_steps: 44,
    },
  })
  await installMocks(page, {
    statsCoverage: [{ origin: SPECIAL_ORIGIN, state: 'covered', count: 1 }],
    neighborhood: () => mode,
  })
  await openAlpha(page)
  const originInput = page.locator('.xref-neighborhood-origin-input')
  await originInput.fill(SPECIAL_ORIGIN)
  const urlBefore = page.url()

  const assertPreserved = async () => {
    await expect(page.locator('#filebar')).toContainText('demo.c')
    await expect(page.locator('#xref')).toContainText('RESOLVED')
    await expect(page.locator('#xref')).toContainText('alpha')
    await expect(page.locator('.xref-neighborhood-open')).toBeVisible()
    await expect(page.locator('.xref-neighborhood-edge')).toHaveCount(0)
    expect(page.url()).toBe(urlBefore)
  }

  await page.locator('.xref-neighborhood-open').click()
  const typedCases: Array<{
    label: string
    mock: MockResponse
    code: string
    status: string
    retryable: string
    className: string
    text: string
  }> = [
    {
      label: '400 bad_request',
      mock: {
        status: 400,
        json: { error: 'bad request', code: 'bad_request', retryable: false },
      },
      code: 'bad_request',
      status: '400',
      retryable: 'false',
      className: '.xref-neighborhood-bad-request',
      text: 'Request rejected',
    },
    {
      label: '404 not_found',
      mock: {
        status: 404,
        json: { error: 'symbol 7 not found', code: 'not_found', retryable: false },
      },
      code: 'not_found',
      status: '404',
      retryable: 'false',
      className: '.xref-neighborhood-not-found',
      text: 'Unknown symbol handle',
    },
    {
      label: '409 snapshot mismatch',
      mock: {
        status: 409,
        json: {
          error: `snapshot ${SNAPSHOT} is not the loaded snapshot`,
          code: 'snapshot_mismatch',
          retryable: false,
        },
      },
      code: 'snapshot_mismatch',
      status: '409',
      retryable: 'false',
      className: '.xref-neighborhood-snapshot-mismatch',
      text: 'No fallback to the current snapshot',
    },
    {
      label: '409 origin index missing',
      mock: {
        status: 409,
        json: {
          error: 'origin index missing',
          code: 'relationship_origin_index_missing',
          retryable: false,
        },
      },
      code: 'relationship_origin_index_missing',
      status: '409',
      retryable: 'false',
      className: '.xref-neighborhood-origin-index-missing',
      text: 'no slow scan',
    },
    {
      label: '503 busy',
      mock: {
        status: 503,
        json: { error: 'busy', code: 'busy', retryable: true },
      },
      code: 'busy',
      status: '503',
      retryable: 'true',
      className: '.xref-neighborhood-busy',
      text: 'retryable=true',
    },
    {
      label: '500 internal',
      mock: {
        status: 500,
        json: { error: 'storage failed', code: 'internal', retryable: false },
      },
      code: 'internal',
      status: '500',
      retryable: 'false',
      className: '.xref-neighborhood-typed-error',
      text: 'Relationship neighborhood request failed',
    },
    {
      label: 'non-JSON 200',
      mock: { status: 200, contentType: 'text/plain', body: 'not json' },
      code: 'relationship_neighborhood_non_json',
      status: '200',
      retryable: 'false',
      className: '.xref-neighborhood-non-json',
      text: 'Non-JSON response rejected',
    },
    {
      label: 'HTML fallback 404',
      mock: {
        status: 404,
        contentType: 'text/html',
        body: '<!doctype html><html><body>SPA</body></html>',
      },
      code: 'relationship_neighborhood_html_fallback',
      status: '404',
      retryable: 'false',
      className: '.xref-neighborhood-html-fallback',
      text: 'HTML fallback rejected',
    },
    {
      label: 'network abort',
      mock: { abort: true },
      code: 'network_error',
      status: '0',
      retryable: 'false',
      className: '.xref-neighborhood-network-error',
      text: 'network error',
    },
  ]

  // First typed error is already rendered by the initial open click above.
  let requestCount = 1
  for (let index = 0; index < typedCases.length; index += 1) {
    const item = typedCases[index]
    mode = item.mock
    if (index > 0) {
      await page.locator('.xref-neighborhood-retry').click()
      requestCount += 1
    }
    await expect.poll(() => neighborhoodRequests(requests).length).toBe(
      requestCount,
    )
    const box = page.locator('.xref-neighborhood-error')
    await expect(box, item.label).toHaveCount(1)
    await expect(box, item.label).toHaveClass(
      new RegExp(item.className.replace('.', '')),
    )
    await expect(box, item.label).toHaveAttribute('data-error-code', item.code)
    await expect(box, item.label).toHaveAttribute('data-http-status', item.status)
    await expect(box, item.label).toHaveAttribute(
      'data-retryable',
      item.retryable,
    )
    await expect(box, item.label).toContainText(item.text)
    await expect(page.locator('.xref-neighborhood-result')).toHaveAttribute(
      'data-state',
      'error',
    )
    await expect(page.locator('.xref-neighborhood-partial')).toHaveCount(0)
    await assertPreserved()
    await page.waitForTimeout(60)
    expect(neighborhoodRequests(requests), item.label).toHaveLength(requestCount)
  }

  // Forged 200 responses: every mutation must fail closed as typed rejection,
  // including identity/budget/node/edge/bytes/partial/work semantics.
  const mutations: Array<{
    label: string
    mutate: (response: Record<string, unknown>) => void
    code: string
    status: string
    className: string
  }> = [
    {
      label: 'extra root field',
      mutate: (r) => {
        r.root = '/tmp/private'
      },
      code: 'relationship_neighborhood_response_mismatch',
      status: '502',
      className: '.xref-neighborhood-response-mismatch',
    },
    {
      label: 'missing field',
      mutate: (r) => {
        delete r.work
      },
      code: 'relationship_neighborhood_response_mismatch',
      status: '502',
      className: '.xref-neighborhood-response-mismatch',
    },
    {
      label: 'wrong snapshot identity',
      mutate: (r) => {
        r.snapshot_id = OLD_SNAPSHOT
      },
      code: 'snapshot_mismatch',
      status: '409',
      className: '.xref-neighborhood-snapshot-mismatch',
    },
    {
      label: 'wrong root identity',
      mutate: (r) => {
        r.root_symbol_id = 99
      },
      code: 'relationship_neighborhood_response_mismatch',
      status: '502',
      className: '.xref-neighborhood-response-mismatch',
    },
    {
      label: 'wrong origin identity',
      mutate: (r) => {
        r.origin = 'other-origin'
      },
      code: 'relationship_neighborhood_response_mismatch',
      status: '502',
      className: '.xref-neighborhood-response-mismatch',
    },
    {
      label: 'wrong direction identity',
      mutate: (r) => {
        r.direction = 'incoming'
      },
      code: 'relationship_neighborhood_response_mismatch',
      status: '502',
      className: '.xref-neighborhood-response-mismatch',
    },
    {
      label: 'wrong depth identity',
      mutate: (r) => {
        r.depth = 2
      },
      code: 'relationship_neighborhood_response_mismatch',
      status: '502',
      className: '.xref-neighborhood-response-mismatch',
    },
    {
      label: 'forged max_nodes budget',
      mutate: (r) => {
        r.max_nodes = 1
      },
      code: 'relationship_neighborhood_response_mismatch',
      status: '502',
      className: '.xref-neighborhood-response-mismatch',
    },
    {
      label: 'forged output_bytes',
      mutate: (r) => {
        r.output_bytes = Number(r.output_bytes) + 1
      },
      code: 'relationship_neighborhood_response_mismatch',
      status: '502',
      className: '.xref-neighborhood-response-mismatch',
    },
    {
      label: 'node reversed/discovery order',
      mutate: (r) => {
        r.nodes = [
          { symbol_id: BETA_ID, depth: 1 },
          { symbol_id: ROOT_ID, depth: 0 },
        ]
      },
      code: 'relationship_neighborhood_response_mismatch',
      status: '502',
      className: '.xref-neighborhood-response-mismatch',
    },
    {
      label: 'edge origin mixed',
      mutate: (r) => {
        const edges = r.edges as Array<Record<string, unknown>>
        edges[0].origin = 'other-origin'
      },
      code: 'relationship_neighborhood_response_mismatch',
      status: '502',
      className: '.xref-neighborhood-response-mismatch',
    },
    {
      label: 'edge endpoint missing',
      mutate: (r) => {
        const edges = r.edges as Array<Record<string, unknown>>
        edges[0].target_symbol_id = 999
      },
      code: 'relationship_neighborhood_response_mismatch',
      status: '502',
      className: '.xref-neighborhood-response-mismatch',
    },
    {
      label: 'edge flag non-boolean',
      mutate: (r) => {
        const edges = r.edges as Array<Record<string, unknown>>
        edges[0].is_definition = 'yes'
      },
      code: 'relationship_neighborhood_response_mismatch',
      status: '502',
      className: '.xref-neighborhood-response-mismatch',
    },
    {
      label: 'partial/work mismatch',
      mutate: (r) => {
        r.partial = {
          reason: 'node_budget',
          expanded_nodes: 1,
          unexpanded_nodes: 0,
        }
      },
      code: 'relationship_neighborhood_response_mismatch',
      status: '502',
      className: '.xref-neighborhood-response-mismatch',
    },
    {
      label: 'work zero partial',
      mutate: (r) => {
        r.nodes = [{ symbol_id: ROOT_ID, depth: 0 }]
        r.edges = []
        r.partial = {
          reason: 'output_byte_budget',
          expanded_nodes: 1,
          unexpanded_nodes: 0,
        }
        r.work = {
          algorithm: 'sqlite_symbol_relationships_origin_index_bfs',
          expanded_nodes: 1,
          unexpanded_nodes: 0,
          adjacency_queries: 1,
          candidate_rows_read: 0,
          candidate_rows_evaluated: 0,
          sqlite_vm_steps: 30,
        }
        r.output_bytes = canonicalCoreBytes(ROOT_ID, [{ symbol_id: ROOT_ID, depth: 0 }], [])
      },
      code: 'relationship_neighborhood_response_mismatch',
      status: '502',
      className: '.xref-neighborhood-response-mismatch',
    },
    {
      label: 'adjacency queries mismatch',
      mutate: (r) => {
        const work = r.work as Record<string, unknown>
        work.adjacency_queries = 2
      },
      code: 'relationship_neighborhood_response_mismatch',
      status: '502',
      className: '.xref-neighborhood-response-mismatch',
    },
  ]
  for (const item of mutations) {
    const mutated = JSON.parse(JSON.stringify(validResponse)) as Record<
      string,
      unknown
    >
    item.mutate(mutated)
    mode = { status: 200, json: mutated }
    await page.locator('.xref-neighborhood-retry').click()
    requestCount += 1
    await expect.poll(() => neighborhoodRequests(requests).length).toBe(
      requestCount,
    )
    const box = page.locator('.xref-neighborhood-error')
    await expect(box, item.label).toHaveCount(1)
    await expect(box, item.label).toHaveClass(
      new RegExp(item.className.replace('.', '')),
    )
    await expect(box, item.label).toHaveAttribute('data-error-code', item.code)
    await expect(box, item.label).toHaveAttribute('data-http-status', item.status)
    await expect(page.locator('.xref-neighborhood-node'), item.label).toHaveCount(0)
    await expect(page.locator('.xref-neighborhood-edge'), item.label).toHaveCount(0)
    await assertPreserved()
    await page.waitForTimeout(40)
    expect(neighborhoodRequests(requests), item.label).toHaveLength(requestCount)
  }

  // Same captured pin/symbol/origin/direction/depth retry succeeds explicitly.
  mode = { status: 200, json: validResponse }
  await page.locator('.xref-neighborhood-retry').click()
  requestCount += 1
  await expect.poll(() => neighborhoodRequests(requests).length).toBe(
    requestCount,
  )
  await expect(page.locator('.xref-neighborhood-error')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-edge')).toHaveCount(1)
  await expect(page.locator('.xref-neighborhood-edge')).toContainText(
    'relationship_id: 301',
  )
  expect(
    neighborhoodRequests(requests).every(
      (request) =>
        request.url.searchParams.get('snapshot_id') === SNAPSHOT &&
        request.url.searchParams.get('symbol_id') === String(ROOT_ID) &&
        request.url.searchParams.get('origin') === SPECIAL_ORIGIN &&
        request.url.searchParams.get('direction') === 'outgoing' &&
        request.url.searchParams.get('depth') === '1' &&
        [...request.url.searchParams.keys()].sort().join(',') ===
          'depth,direction,origin,snapshot_id,symbol_id',
    ),
  ).toBe(true)
})

test('coherent output-byte partial root-only result is distinct from complete unknown-origin root-only', async ({
  page,
}) => {
  const requests = recordRequests(page)
  let mode: 'partial' | 'complete' = 'partial'
  const partial = rootOnlyOutputBytePartialResponse(SPECIAL_ORIGIN)
  const complete = rootOnlyCompleteResponse(UNKNOWN_ORIGIN)
  // Ensure the coherent mock passes the same strict Web validator.
  expect(
    validateRelationshipNeighborhoodResponse(partial, {
      snapshotId: SNAPSHOT,
      symbolId: ROOT_ID,
      origin: SPECIAL_ORIGIN,
      direction: 'outgoing',
      depth: 1,
      maxNodes: 64,
      maxEdges: 100,
      maxOutputBytes: 262144,
    }).partial?.reason,
  ).toBe('output_byte_budget')
  await installMocks(page, {
    statsCoverage: [{ origin: SPECIAL_ORIGIN, state: 'covered', count: 1 }],
    neighborhood: () => ({
      status: 200,
      json: mode === 'partial' ? partial : complete,
    }),
  })
  await openAlpha(page)
  await page.locator('.xref-neighborhood-open').click()
  await expect.poll(() => neighborhoodRequests(requests).length).toBe(1)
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
  const partialBox = page.locator('.xref-neighborhood-partial')
  await expect(partialBox).toBeVisible()
  await expect(partialBox).toHaveAttribute('data-reason', 'output_byte_budget')
  await expect(partialBox).toHaveAttribute('data-expanded-nodes', '1')
  await expect(partialBox).toHaveAttribute('data-unexpanded-nodes', '0')
  await expect(partialBox).toContainText('not a complete result')
  await expect(partialBox).toContainText('max_output_bytes=262144')
  await expect(partialBox).toContainText('partial.expanded_nodes: 1')
  await expect(page.locator('.xref-neighborhood-root-only-partial')).toBeVisible()
  await expect(page.locator('.xref-neighborhood-root-only-partial')).toContainText(
    'NOT a complete zero-edge result',
  )
  await expect(page.locator('.xref-neighborhood-empty')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-complete')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-edges-empty-partial')).toContainText(
    'does not claim relationships are absent',
  )
  await expect(page.locator('.xref-neighborhood-node')).toHaveCount(1)
  await expect(page.locator('.xref-neighborhood-edge')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-work-candidate_rows_read')).toHaveAttribute(
    'data-value',
    '1',
  )
  await expect(page.locator('.xref-neighborhood-work-candidate_rows_evaluated')).toHaveAttribute(
    'data-value',
    '1',
  )

  // Same root-only shape, but complete unknown-origin result: distinct UI.
  await page.locator('.xref-neighborhood-origin-input').fill(UNKNOWN_ORIGIN)
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)
  mode = 'complete'
  await page.locator('.xref-neighborhood-open').click()
  await expect.poll(() => neighborhoodRequests(requests).length).toBe(2)
  await expect(page.locator('.xref-neighborhood-result')).toHaveAttribute(
    'data-partial',
    'false',
  )
  await expect(page.locator('.xref-neighborhood-empty')).toBeVisible()
  await expect(page.locator('.xref-neighborhood-empty')).toContainText(
    'unknown origin',
  )
  await expect(page.locator('.xref-neighborhood-partial')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-root-only-partial')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-complete')).toBeVisible()
})

test('late responses are dropped across close, duplicate click, symbol/depth change, Back/Forward and reload; capability loss is explicit', async ({
  page,
}) => {
  const requests = recordRequests(page)
  let firstGateStarted!: () => void
  const started = new Promise<void>((resolve) => {
    firstGateStarted = resolve
  })
  let releaseFirst!: () => void
  const gate = new Promise<void>((resolve) => {
    releaseFirst = resolve
  })
  let gated = 0
  const responseFor = (url: URL) => {
    const origin = url.searchParams.get('origin') ?? ''
    const direction = url.searchParams.get('direction') ?? 'outgoing'
    const depth = Number(url.searchParams.get('depth') ?? '1')
    const symbolId = Number(url.searchParams.get('symbol_id') ?? ROOT_ID)
    return makeNeighborhoodResponse({
      origin,
      direction: direction === 'incoming' ? 'incoming' : 'outgoing',
      depth: depth === 2 ? 2 : 1,
      root: symbolId,
      nodes: [{ symbol_id: symbolId, depth: 0 }],
      edges: [],
      work: {
        algorithm: 'sqlite_symbol_relationships_origin_index_bfs',
        expanded_nodes: 1,
        unexpanded_nodes: 0,
        adjacency_queries: 1,
        candidate_rows_read: 0,
        candidate_rows_evaluated: 0,
        sqlite_vm_steps: 33,
      },
    })
  }
  await installMocks(page, {
    neighborhood: async (url) => {
      gated += 1
      if (gated === 1) {
        firstGateStarted()
        await gate
      }
      return { status: 200, json: responseFor(url) }
    },
  })
  await openAlpha(page)
  const originInput = page.locator('.xref-neighborhood-origin-input')
  await originInput.fill(SPECIAL_ORIGIN)

  // Duplicate click while the first GET is pending is deduped (exactly one
  // GET), then close drops the pending response and leaves no panel/loading.
  await page.locator('.xref-neighborhood-open').click()
  await started
  await expect(page.locator('.xref-neighborhood-loading')).toBeVisible()
  await page.locator('.xref-neighborhood-open').click()
  await page.waitForTimeout(80)
  expect(neighborhoodRequests(requests)).toHaveLength(1)
  await page.locator('.xref-neighborhood-close').click()
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)
  releaseFirst()
  await page.waitForTimeout(120)
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-edge')).toHaveCount(0)
  await expect(page.locator('#xref')).toContainText('RESOLVED')
  await expect(page.locator('.xref-neighborhood-open')).toBeEnabled()

  // Late response after changing depth is dropped; the fresh panel receives
  // only its own matching response.
  let depthGateStarted!: () => void
  const started2 = new Promise<void>((resolve) => {
    depthGateStarted = resolve
  })
  let releaseDepth!: () => void
  const depthGate = new Promise<void>((resolve) => {
    releaseDepth = resolve
  })
  let holdNext = true
  await page.unroute('**/api/v1/**')
  await installMocks(page, {
    neighborhood: async (url) => {
      if (holdNext) {
        holdNext = false
        depthGateStarted()
        await depthGate
      }
      return { status: 200, json: responseFor(url) }
    },
  })
  await openAlpha(page)
  await originInput.fill(SPECIAL_ORIGIN)
  const urlBefore = page.url()
  await page.locator('.xref-neighborhood-open').click()
  await started2
  await page.locator('.xref-neighborhood-depth').selectOption('2')
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)
  await page.locator('.xref-neighborhood-open').click()
  await expect(page.locator('.xref-neighborhood-result')).toHaveAttribute(
    'data-depth',
    '2',
  )
  await expect(page.locator('.xref-neighborhood-result')).toHaveAttribute(
    'data-state',
    'success',
  )
  releaseDepth()
  await page.waitForTimeout(120)
  await expect(page.locator('.xref-neighborhood-result')).toHaveAttribute(
    'data-depth',
    '2',
  )
  await expect(page.locator('.xref-neighborhood-loading')).toHaveCount(0)
  expect(page.url()).toBe(urlBefore)

  // Switching symbol removes the old panel and drops a pending response.
  let symbolGateStarted!: () => void
  const started3 = new Promise<void>((resolve) => {
    symbolGateStarted = resolve
  })
  let releaseSymbol!: () => void
  const symbolGate = new Promise<void>((resolve) => {
    releaseSymbol = resolve
  })
  await page.unroute('**/api/v1/**')
  await installMocks(page, {
    neighborhood: async (url) => {
      if (url.searchParams.get('symbol_id') === String(ROOT_ID)) {
        symbolGateStarted()
        await symbolGate
      }
      return { status: 200, json: responseFor(url) }
    },
  })
  await openAlpha(page)
  await originInput.fill(SPECIAL_ORIGIN)
  await page.locator('.xref-neighborhood-open').click()
  await started3
  await expect(page.locator('.xref-neighborhood-loading')).toBeVisible()
  await clickBeta(page)
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-open')).toHaveAttribute(
    'data-symbol-id',
    String(BETA_ID),
  )
  releaseSymbol()
  await page.waitForTimeout(120)
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-edge')).toHaveCount(0)

  // Back returns to the alpha file view without auto-reviving a panel.
  await page.goBack()
  await expect(page.locator('#xref')).toContainText('RESOLVED')
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)
  await expect(page.locator('.xref-neighborhood-open')).toBeVisible()
  await page.goForward()
  await expect(page.locator('.xref-neighborhood-open')).toHaveAttribute(
    'data-symbol-id',
    String(BETA_ID),
  )
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)

  // Reload starts with no open panel/request until explicit open; after
  // capability loss the entry is explicitly unavailable with zero requests.
  await page.locator('.xref-neighborhood-origin-input').fill(SPECIAL_ORIGIN)
  await page.locator('.xref-neighborhood-open').click()
  await expect(page.locator('.xref-neighborhood-result')).toHaveAttribute(
    'data-state',
    'success',
  )
  requests.length = 0
  await page.reload()
  await expect(page.locator('.xref-neighborhood-open')).toHaveAttribute(
    'data-symbol-id',
    String(BETA_ID),
  )
  await expect(page.locator('.xref-neighborhood-panel')).toHaveCount(0)
  expect(neighborhoodRequests(requests)).toHaveLength(0)
  await page.unroute('**/api/v1/**')
  await installMocks(page, {
    relationshipNeighborhoodFeature: false,
  })
  await page.reload()
  await expect(page.locator('.xref-neighborhood-unavailable')).toBeVisible()
  await expect(page.locator('.xref-neighborhood-unavailable')).toHaveAttribute(
    'data-capability-issue',
    'features.relationship_neighborhood_not_advertised',
  )
  await expect(page.locator('.xref-neighborhood-open')).toHaveCount(0)
  await page.waitForTimeout(80)
  expect(neighborhoodRequests(requests)).toHaveLength(0)
  await expect(page.locator('#filebar')).toContainText('demo.c')
  await expect(page.locator('#xref')).toContainText('RESOLVED')
})
