import { expect, test, type Page, type Route } from '@playwright/test'

// Issue #291 hermetic browser tests for the fixed-snapshot selected-symbol
// bounded details panel (GET /api/v1/symbols/details). Real Git/TCP/Chromium
// coverage lives in web-symbol-details-real.e2e.ts.

const SNAPSHOT = 'fixture-symbol-details-snap-1'
const OLD_SNAPSHOT = 'fixture-symbol-details-old'
const DEFAULT_OPTIONS = {
  location_limit: 20,
  max_output_bytes: 262144,
  max_source_read_bytes: 8388608,
}

interface CandidateEntry {
  symbol_id: number
  name: string
  scheme: string
  kind: string
  lang: string
  container: string | null
}

const ENTRIES = new Map<number, CandidateEntry>([
  [101, { symbol_id: 101, name: 'alpha', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [102, { symbol_id: 102, name: 'alpha_no_store', scheme: 'scip', kind: 'function', lang: 'c', container: 'Outer' }],
  [103, { symbol_id: 103, name: 'unreadable_rows', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [111, { symbol_id: 111, name: 'first_target', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [112, { symbol_id: 112, name: 'second_target', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [201, { symbol_id: 201, name: 'sub_target', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [301, { symbol_id: 301, name: 'qual_target', scheme: 'l1', kind: 'function', lang: 'c', container: 'Outer' }],
  [401, { symbol_id: 401, name: 'partial_limit', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [402, { symbol_id: 402, name: 'partial_output', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [403, { symbol_id: 403, name: 'partial_source', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [404, { symbol_id: 404, name: 'partial_invalid', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [501, { symbol_id: 501, name: 'unknown_handle', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [502, { symbol_id: 502, name: 'mismatch_handle', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [503, { symbol_id: 503, name: 'budget_failure_handle', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [504, { symbol_id: 504, name: 'busy_handle', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [505, { symbol_id: 505, name: 'mutated_id_handle', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [506, { symbol_id: 506, name: 'mutated_pin_handle', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [507, { symbol_id: 507, name: 'mutated_shape_handle', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [508, { symbol_id: 508, name: 'contradict_access_zero', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [509, { symbol_id: 509, name: 'contradict_unattributed_no_readable', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [510, { symbol_id: 510, name: 'contradict_over_attributed', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [511, { symbol_id: 511, name: 'valid_unicode_budget_partial', scheme: 'l1', kind: 'function', lang: 'c', container: 'Outer' }],
  [512, { symbol_id: 512, name: 'valid_limit_with_invalid_rows', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [513, { symbol_id: 513, name: 'invalid_rows_with_more_claim', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
  [9007199254740992, { symbol_id: 9007199254740992, name: 'unsafe_handle', scheme: 'l1', kind: 'function', lang: 'c', container: null }],
])

function entry(symbolId: number): CandidateEntry {
  const found = ENTRIES.get(symbolId)
  if (!found) throw new Error(`missing fixture entry ${symbolId}`)
  return found
}

function location(
  locationId: number,
  overrides: Record<string, unknown> = {},
): Record<string, unknown> {
  return {
    location_id: locationId,
    file_id: 7,
    path: 'src/alpha.c',
    role: 'definition',
    origin: 'l1',
    confidence: 'heuristic',
    start_byte: 10,
    end_byte: 15,
    line: 1,
    col: 11,
    end_line: 1,
    end_col: 16,
    ...overrides,
  }
}

function work(
  overrides: Record<string, unknown> = {},
): Record<string, unknown> {
  return {
    algorithm: 'sqlite_symbol_details_locations_index',
    symbol_rows_accessed: 1,
    location_rows_accessed: 1,
    candidate_rows_read: 1,
    invalid_location_rows_skipped: 0,
    locations_returned: 1,
    has_more_location_rows: false,
    line_indexes_built: 1,
    line_index_bytes_scanned: 40,
    sqlite_vm_steps: 20,
    output_bytes: 200,
    ...overrides,
  }
}

function compactCoreBytes(response: Record<string, unknown>): number {
  const locations = response.locations as Array<Record<string, unknown>>
  const core = {
    snapshot_id: response.snapshot_id,
    symbol_id: response.symbol_id,
    scheme: response.scheme,
    key: response.key,
    raw_symbol: response.raw_symbol,
    lang: response.lang,
    name: response.name,
    kind: response.kind,
    container: response.container,
    signature: response.signature,
    params: response.params,
    scope: response.scope,
    origin: response.origin,
    confidence: response.confidence,
    is_local: response.is_local,
    internal_linkage: response.internal_linkage,
    locations: locations.map((loc) => ({
      location_id: loc.location_id,
      file_id: loc.file_id,
      path: loc.path,
      role: loc.role,
      origin: loc.origin,
      confidence: loc.confidence,
      start_byte: loc.start_byte,
      end_byte: loc.end_byte,
      line: loc.line,
      col: loc.col,
      end_line: loc.end_line,
      end_col: loc.end_col,
    })),
  }
  return new TextEncoder().encode(JSON.stringify(core)).length
}

function detailsResponse(
  symbolId: number,
  overrides: Record<string, unknown> = {},
): Record<string, unknown> {
  const item = entry(symbolId)
  const response: Record<string, unknown> = {
    snapshot_id: SNAPSHOT,
    symbol_id: symbolId,
    scheme: item.scheme,
    key: `key-${symbolId}`,
    raw_symbol: null,
    lang: item.lang,
    name: item.name,
    kind: item.kind,
    container: item.container,
    signature: null,
    params: null,
    scope: null,
    origin: 'l1',
    confidence: 'heuristic',
    is_local: false,
    internal_linkage: false,
    locations: [location(7000 + (symbolId % 1000))],
    locations_status: 'located',
    partial: null,
    work: work(),
    ...DEFAULT_OPTIONS,
    ...overrides,
  }
  const exactBytes = compactCoreBytes(response)
  response.output_bytes = exactBytes
  if (
    typeof response.work === 'object' &&
    response.work !== null &&
    !Array.isArray(response.work)
  ) {
    ;(response.work as Record<string, unknown>).output_bytes = exactBytes
  }
  return response
}

function defaultDetails(symbolId: number): Record<string, unknown> {
  if (symbolId === 101) {
    const locations = [
      location(5001, {
        path: 'src/alpha.c',
        role: 'definition',
        origin: 'l1',
        confidence: 'heuristic',
        start_byte: 10,
        end_byte: 15,
        line: 1,
        col: 11,
        end_line: 1,
        end_col: 16,
      }),
      location(5002, {
        path: 'src/alpha.c',
        role: 'declaration',
        origin: 'scip',
        confidence: 'exact',
        start_byte: 10,
        end_byte: 15,
        line: 1,
        col: 11,
        end_line: 1,
        end_col: 16,
      }),
      location(5003, {
        file_id: 8,
        path: 'src/中文 é 😀.c',
        role: 'other_raw_role',
        origin: 'producer-a@1',
        confidence: 'exact',
        start_byte: 20,
        end_byte: 27,
        line: 2,
        col: 15,
        end_line: 2,
        end_col: 22,
      }),
    ]
    return detailsResponse(101, {
      raw_symbol: null,
      container: null,
      signature: null,
      params: null,
      scope: null,
      origin: 'l1-symbol-origin',
      confidence: 'symbol-confidence-raw',
      is_local: true,
      internal_linkage: false,
      locations,
      locations_status: 'located',
      partial: null,
      work: work({
        location_rows_accessed: 3,
        candidate_rows_read: 3,
        locations_returned: 3,
        line_indexes_built: 2,
        line_index_bytes_scanned: 100,
        sqlite_vm_steps: 42,
        output_bytes: 240,
      }),
      output_bytes: 240,
    })
  }
  if (symbolId === 102) {
    return detailsResponse(102, {
      locations: [],
      locations_status: 'no_stored_locations',
      partial: null,
      work: work({
        location_rows_accessed: 0,
        candidate_rows_read: 0,
        invalid_location_rows_skipped: 0,
        locations_returned: 0,
        has_more_location_rows: false,
        line_indexes_built: 0,
        line_index_bytes_scanned: 0,
        sqlite_vm_steps: 12,
        output_bytes: 180,
      }),
      output_bytes: 180,
    })
  }
  if (symbolId === 103) {
    return detailsResponse(103, {
      locations: [],
      locations_status: 'no_readable_location',
      partial: {
        reason: 'invalid_location_rows',
        location_rows_accessed: 1,
        invalid_location_rows_skipped: 1,
        locations_returned: 0,
        has_more_location_rows: false,
      },
      work: work({
        location_rows_accessed: 1,
        candidate_rows_read: 1,
        invalid_location_rows_skipped: 1,
        locations_returned: 0,
        has_more_location_rows: false,
        line_indexes_built: 0,
        line_index_bytes_scanned: 0,
        sqlite_vm_steps: 14,
        output_bytes: 190,
      }),
      output_bytes: 190,
    })
  }
  if (symbolId === 401) {
    return detailsResponse(401, {
      locations: [location(4101)],
      partial: {
        reason: 'location_limit',
        location_rows_accessed: 20,
        invalid_location_rows_skipped: 19,
        locations_returned: 1,
        has_more_location_rows: true,
      },
      work: work({
        location_rows_accessed: 20,
        candidate_rows_read: 21,
        invalid_location_rows_skipped: 19,
        locations_returned: 1,
        has_more_location_rows: true,
      }),
    })
  }
  if (symbolId === 402) {
    return detailsResponse(402, {
      locations: [location(4201)],
      partial: {
        reason: 'output_byte_budget',
        location_rows_accessed: 2,
        invalid_location_rows_skipped: 0,
        locations_returned: 1,
        has_more_location_rows: false,
      },
      work: work({
        location_rows_accessed: 2,
        candidate_rows_read: 2,
        locations_returned: 1,
        has_more_location_rows: false,
        output_bytes: 200,
      }),
      output_bytes: 200,
    })
  }
  if (symbolId === 403) {
    return detailsResponse(403, {
      locations: [location(4301)],
      partial: {
        reason: 'source_read_budget',
        location_rows_accessed: 2,
        invalid_location_rows_skipped: 0,
        locations_returned: 1,
        has_more_location_rows: false,
      },
      work: work({
        location_rows_accessed: 2,
        candidate_rows_read: 2,
        locations_returned: 1,
        has_more_location_rows: false,
        line_indexes_built: 1,
        line_index_bytes_scanned: 64,
        output_bytes: 200,
      }),
      output_bytes: 200,
    })
  }
  if (symbolId === 404) {
    return detailsResponse(404, {
      locations: [],
      locations_status: 'no_readable_location',
      partial: {
        reason: 'invalid_location_rows',
        location_rows_accessed: 2,
        invalid_location_rows_skipped: 2,
        locations_returned: 0,
        has_more_location_rows: false,
      },
      work: work({
        location_rows_accessed: 2,
        candidate_rows_read: 2,
        invalid_location_rows_skipped: 2,
        locations_returned: 0,
        has_more_location_rows: false,
        line_indexes_built: 0,
        line_index_bytes_scanned: 0,
        sqlite_vm_steps: 18,
        output_bytes: 200,
      }),
      output_bytes: 200,
    })
  }
  if (symbolId === 505) {
    return detailsResponse(505, { symbol_id: 506 })
  }
  if (symbolId === 506) {
    return detailsResponse(506, { snapshot_id: OLD_SNAPSHOT })
  }
  if (symbolId === 507) {
    return detailsResponse(507, {
      locations: [],
      locations_status: 'located',
    })
  }
  if (symbolId === 508) {
    return detailsResponse(508, {
      locations: [location(5101)],
      locations_status: 'located',
      partial: null,
      work: work({
        location_rows_accessed: 0,
        candidate_rows_read: 0,
        invalid_location_rows_skipped: 0,
        locations_returned: 1,
        has_more_location_rows: false,
        line_indexes_built: 0,
        line_index_bytes_scanned: 0,
        sqlite_vm_steps: 0,
      }),
    })
  }
  if (symbolId === 509) {
    return detailsResponse(509, {
      locations: [],
      locations_status: 'no_readable_location',
      partial: null,
      work: work({
        location_rows_accessed: 1,
        candidate_rows_read: 1,
        invalid_location_rows_skipped: 0,
        locations_returned: 0,
        has_more_location_rows: false,
        line_indexes_built: 0,
        line_index_bytes_scanned: 0,
        sqlite_vm_steps: 12,
      }),
    })
  }
  if (symbolId === 510) {
    return detailsResponse(510, {
      locations: [location(5102)],
      locations_status: 'located',
      partial: {
        reason: 'invalid_location_rows',
        location_rows_accessed: 1,
        invalid_location_rows_skipped: 1,
        locations_returned: 1,
        has_more_location_rows: false,
      },
      work: work({
        location_rows_accessed: 1,
        candidate_rows_read: 1,
        invalid_location_rows_skipped: 1,
        locations_returned: 1,
        has_more_location_rows: false,
        output_bytes: 0,
      }),
      output_bytes: 0,
    })
  }
  if (symbolId === 511) {
    return detailsResponse(511, {
      raw_symbol: 'int valid_unicode_budget_partial(void)',
      container: 'Outer',
      signature: null,
      params: null,
      scope: null,
      origin: 'l1-scip',
      confidence: 'exact',
      is_local: false,
      internal_linkage: true,
      locations: [
        location(5103, {
          file_id: 9,
          path: 'src/中文 é 😀.c',
          role: 'declaration',
          origin: 'producer-a@1',
          confidence: 'exact',
          start_byte: 20,
          end_byte: 27,
          line: 2,
          col: 15,
          end_line: 2,
          end_col: 22,
        }),
      ],
      locations_status: 'located',
      partial: {
        reason: 'output_byte_budget',
        location_rows_accessed: 2,
        invalid_location_rows_skipped: 0,
        locations_returned: 1,
        has_more_location_rows: false,
      },
      work: work({
        location_rows_accessed: 2,
        candidate_rows_read: 2,
        invalid_location_rows_skipped: 0,
        locations_returned: 1,
        has_more_location_rows: false,
        line_indexes_built: 1,
        line_index_bytes_scanned: 40,
        sqlite_vm_steps: 31,
      }),
    })
  }
  if (symbolId === 512) {
    // Adjacent valid control: same accessed/candidate/returned/invalid shape
    // as 513, but location_limit honestly reports has_more=true after K+1.
    return detailsResponse(512, {
      locations: [location(5121)],
      partial: {
        reason: 'location_limit',
        location_rows_accessed: 20,
        invalid_location_rows_skipped: 19,
        locations_returned: 1,
        has_more_location_rows: true,
      },
      work: work({
        location_rows_accessed: 20,
        candidate_rows_read: 21,
        invalid_location_rows_skipped: 19,
        locations_returned: 1,
        has_more_location_rows: true,
        line_indexes_built: 1,
        line_index_bytes_scanned: 40,
        sqlite_vm_steps: 20,
      }),
    })
  }
  if (symbolId === 513) {
    // Invalid negative control: observes K+1 (has_more=true) yet claims the
    // inspected window completed with invalid_location_rows; #286 rejects it.
    return detailsResponse(513, {
      locations: [location(5131)],
      partial: {
        reason: 'invalid_location_rows',
        location_rows_accessed: 20,
        invalid_location_rows_skipped: 19,
        locations_returned: 1,
        has_more_location_rows: true,
      },
      work: work({
        location_rows_accessed: 20,
        candidate_rows_read: 21,
        invalid_location_rows_skipped: 19,
        locations_returned: 1,
        has_more_location_rows: true,
        line_indexes_built: 1,
        line_index_bytes_scanned: 40,
        sqlite_vm_steps: 20,
      }),
    })
  }
  return detailsResponse(symbolId)
}

function prefixEntries(prefix: string): CandidateEntry[] {
  if (prefix === 'alpha') return [entry(101), entry(102)]
  if (prefix === 'states') return [entry(102), entry(103)]
  if (prefix === 'partials') return [entry(401), entry(402), entry(403), entry(404)]
  if (prefix === 'errors') return [entry(501), entry(502), entry(503), entry(504), entry(505), entry(506), entry(507)]
  if (prefix === 'validation') {
    return [entry(508), entry(509), entry(510), entry(511), entry(512), entry(513)]
  }
  if (prefix === 'unsafe') return [entry(9007199254740992)]
  if (prefix === 'first') return [entry(111)]
  if (prefix === 'second') return [entry(112)]
  if (prefix === 'race') return [entry(111), entry(112)]
  return [entry(101), entry(102)]
}

interface MockResponse {
  status?: number
  json?: Record<string, unknown>
  body?: string
  contentType?: string
}

interface MockOptions {
  detailsEndpoint?: boolean
  details?:
    | ((url: URL) => MockResponse | undefined | Promise<MockResponse | undefined>)
    | MockResponse
}

function delay(ms: number) {
  if (ms > 0) return new Promise((resolve) => setTimeout(resolve, ms))
  return Promise.resolve()
}

async function fulfillMock(
  route: Route,
  mock: MockResponse | undefined,
  fallback: Record<string, unknown>,
  fallbackStatus = 200,
) {
  if (!mock) {
    await route.fulfill({ status: fallbackStatus, json: fallback })
    return
  }
  const status = mock.status ?? 200
  if (mock.body !== undefined || mock.contentType !== undefined) {
    await route.fulfill({
      status,
      contentType: mock.contentType ?? 'text/plain',
      body: mock.body ?? '',
    })
    return
  }
  await route.fulfill({ status, json: mock.json ?? fallback })
}

function capabilities(options: MockOptions): Record<string, unknown> {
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
      '/api/v1/symbols/location',
      '/api/v1/symbols/name-prefix',
      '/api/v1/symbols/name-substring',
      '/api/v1/symbols/name-qualified',
      ...(options.detailsEndpoint === false ? [] : ['/api/v1/symbols/details']),
    ],
    limits: { tree_page_size_max: 500 },
    features: {
      symbol_name_prefix_top_k: true,
      symbol_name_substring_top_k: true,
      symbol_name_qualified_top_k: true,
      symbol_location_by_id: true,
    },
  }
}

async function installMocks(page: Page, options: MockOptions = {}) {
  await page.route('**/api/v1/**', async (route) => {
    const url = new URL(route.request().url())
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (pathname === '/api/v1/stats') {
      await route.fulfill({
        status: 200,
        json: {
          snapshot_id: SNAPSHOT,
          generation: SNAPSHOT,
          files: 3,
          symbols: 20,
          refs: 0,
          indexed_files: 3,
        },
      })
      return
    }
    if (pathname === '/api/v1/capabilities') {
      await route.fulfill({ status: 200, json: capabilities(options) })
      return
    }
    if (pathname === '/api/v1/tree') {
      await route.fulfill({
        status: 200,
        json: { snapshot_id: SNAPSHOT, entries: [] },
      })
      return
    }
    if (pathname === '/api/v1/symbols/name-prefix') {
      const prefix = url.searchParams.get('prefix') ?? ''
      await route.fulfill({
        status: 200,
        json: {
          snapshot_id: SNAPSHOT,
          prefix,
          limit: 20,
          entries: prefixEntries(prefix),
          truncated: false,
        },
      })
      return
    }
    if (pathname === '/api/v1/symbols/name-substring') {
      const substring = url.searchParams.get('substring') ?? ''
      const entries = substring === 'sub' ? [entry(201)] : []
      await route.fulfill({
        status: 200,
        json: {
          snapshot_id: SNAPSHOT,
          substring,
          limit: 20,
          entries,
          outcome: 'complete',
        },
      })
      return
    }
    if (pathname === '/api/v1/symbols/name-qualified') {
      const container = url.searchParams.get('container') ?? ''
      const name = url.searchParams.get('name') ?? ''
      const entries =
        container === 'Outer' && name === 'qual'
          ? [entry(301)]
          : []
      await route.fulfill({
        status: 200,
        json: {
          snapshot_id: SNAPSHOT,
          container,
          name,
          limit: 20,
          entries,
          outcome: 'complete',
        },
      })
      return
    }
    if (pathname === '/api/v1/symbols/location') {
      const symbolId = Number(url.searchParams.get('symbol_id'))
      const item = entry(symbolId)
      await route.fulfill({
        status: 200,
        json: {
          snapshot_id: SNAPSHOT,
          symbol_id: symbolId,
          name: item.name,
          scheme: item.scheme,
          kind: item.kind,
          lang: item.lang,
          container: item.container,
          status: 'located',
          location: location(6000 + (symbolId % 1000), {
            location_id: 6000 + (symbolId % 1000),
            path: 'src/alpha.c',
            role: 'definition',
            line: 1,
          }),
        },
      })
      return
    }
    if (pathname === '/api/v1/symbols/details') {
      const symbolId = Number(url.searchParams.get('symbol_id'))
      if (typeof options.details === 'function') {
        const custom = await options.details(url)
        if (custom) {
          await fulfillMock(route, custom, defaultDetails(symbolId))
          return
        }
      } else if (options.details) {
        await fulfillMock(route, options.details, defaultDetails(symbolId))
        return
      }
      if (symbolId === 501) {
        await route.fulfill({
          status: 404,
          json: {
            error: `symbol ${symbolId} does not exist in snapshot ${SNAPSHOT}`,
            code: 'not_found',
            retryable: false,
          },
        })
        return
      }
      if (symbolId === 502) {
        await route.fulfill({
          status: 409,
          json: {
            error: `snapshot ${SNAPSHOT} is not the loaded snapshot ${SNAPSHOT}`,
            code: 'snapshot_mismatch',
            retryable: false,
          },
        })
        return
      }
      if (symbolId === 503) {
        await route.fulfill({
          status: 500,
          json: {
            error:
              'symbol details output byte budget 1 is smaller than the required metadata projection 200 bytes',
            code: 'symbol_details_output_byte_budget_too_small',
            retryable: false,
          },
        })
        return
      }
      if (symbolId === 504) {
        await route.fulfill({
          status: 503,
          json: { error: 'busy', code: 'busy', retryable: true },
        })
        return
      }
      await route.fulfill({ status: 200, json: defaultDetails(symbolId) })
      return
    }
    if (pathname === '/api/v1/file') {
      const filePath = url.searchParams.get('path') ?? 'src/alpha.c'
      await route.fulfill({
        status: 200,
        json: {
          snapshot_id: SNAPSHOT,
          path: filePath,
          lang: 'c',
          encoding: 'utf-8-lossy',
          start_line: 0,
          end_line: 1,
          total_lines: 1,
          lines: ['int alpha(void) { return 1; }'],
        },
      })
      return
    }
    if (pathname === '/api/v1/file/symbols') {
      await route.fulfill({
        status: 200,
        json: {
          snapshot_id: SNAPSHOT,
          path: url.searchParams.get('path') ?? '',
          symbols: [],
          truncated: false,
        },
      })
      return
    }
    if (pathname === '/api/v1/xref/spans' || pathname === '/api/v1/xref') {
      await route.fulfill({
        status: 200,
        json: {
          snapshot_id: SNAPSHOT,
          path: url.searchParams.get('path') ?? '',
          start_line: 0,
          end_line: 1,
          complete: true,
          truncated: false,
          spans_truncated: false,
          includes_truncated: false,
          includes_skipped_invalid: 0,
          partial_reason: null,
          spans: [],
          status: 'unresolved',
          primary_symbol_id: null,
          targets: [],
          refs_for: null,
          refs_endpoint: '/api/v1/refs',
          via_reference: false,
          candidate_count: 0,
          candidates_truncated: false,
        },
      })
      return
    }
    await route.fulfill({
      status: 404,
      json: { error: `unmocked ${pathname}`, code: 'not_found', retryable: false },
    })
  })
}

interface ApiRequestRecord {
  url: URL
  rawUrl: string
  method: string
  postData: string | null
}

function recordRequests(page: Page): ApiRequestRecord[] {
  const records: ApiRequestRecord[] = []
  page.on('request', (request) => {
    const rawUrl = request.url()
    const url = new URL(rawUrl)
    const pathname = url.pathname.replace(/^\/openxref/, '')
    if (!pathname.startsWith('/api/v1/')) return
    records.push({
      url,
      rawUrl,
      method: request.method(),
      postData: request.postData(),
    })
  })
  return records
}

function detailsRequests(records: ApiRequestRecord[]) {
  return records.filter(
    (record) =>
      record.url.pathname.replace(/^\/openxref/, '') ===
      '/api/v1/symbols/details',
  )
}

function locationRequests(records: ApiRequestRecord[]) {
  return records.filter(
    (record) =>
      record.url.pathname.replace(/^\/openxref/, '') ===
      '/api/v1/symbols/location',
  )
}

function expectExactDetailsQuery(
  record: ApiRequestRecord,
  symbolId: number,
  snapshot = SNAPSHOT,
) {
  expect(record.method).toBe('GET')
  expect(record.postData).toBeNull()
  expect([...record.url.searchParams.keys()].sort()).toEqual([
    'snapshot_id',
    'symbol_id',
  ])
  expect(record.url.searchParams.get('snapshot_id')).toBe(snapshot)
  expect(record.url.searchParams.get('symbol_id')).toBe(String(symbolId))
  for (const forbidden of [
    'location_limit',
    'max_output_bytes',
    'max_source_read_bytes',
    'name',
    'path',
    'container',
    'origin',
    'cursor',
    'offset',
    'limit',
  ]) {
    expect(record.url.searchParams.has(forbidden)).toBe(false)
  }
  expect(record.rawUrl).toContain(`snapshot_id=${encodeURIComponent(snapshot)}`)
  expect(record.rawUrl).toContain(`symbol_id=${String(symbolId)}`)
}

async function openPrefixDetails(page: Page, query: string, symbolId: number) {
  await page.goto(`./?q=${encodeURIComponent(query)}&mode=symbol-prefix`)
  await expect(
    page.locator(`.symbol-prefix-hit[data-symbol-id="${symbolId}"]`),
  ).toBeVisible()
  await page
    .locator(`.symbol-details-open[data-symbol-id="${symbolId}"]`)
    .click()
  return page.locator('.symbol-details-panel')
}

test('details actions are explicit for prefix/substring/qualified rows, send one exact GET, and preserve original location flow and fast navigation', async ({
  page,
}) => {
  const requests = recordRequests(page)
  await installMocks(page)
  await page.goto('./?q=alpha&mode=symbol-prefix')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(2)
  await expect(page.locator('.symbol-details-open')).toHaveCount(2)
  await expect(page.locator('.symbol-details-open').first()).toBeVisible()
  await expect(page.locator('.symbol-details-open').first()).toHaveText('Details')
  await expect(page.locator('.symbol-details-open').first()).toHaveAttribute(
    'aria-label',
    /Show symbol details for alpha/,
  )
  expect(detailsRequests(requests)).toHaveLength(0)
  expect(locationRequests(requests)).toHaveLength(0)

  // Existing fast keyboard navigation still moves directly between .hit rows
  // (Details buttons are later in DOM order via the grid).
  await page.locator('#search').focus()
  await page.keyboard.press('ArrowDown')
  await expect(page.locator('.symbol-prefix-hit').nth(0)).toBeFocused()
  await page.keyboard.press('Tab')
  await expect(page.locator('.symbol-prefix-hit').nth(1)).toBeFocused()
  // Tab reaches the Details actions after the committed rows.
  await page.keyboard.press('Tab')
  await expect(page.locator('.symbol-details-open').nth(0)).toBeFocused()
  await page.keyboard.press('Enter')
  const panel = page.locator('.symbol-details-panel')
  await expect(panel).toBeVisible()
  await expect(page.locator('.symbol-details-close')).toBeFocused()
  await expect(panel).toHaveAttribute('role', 'region')
  await expect(page.getByRole('region', { name: 'Symbol details for alpha' })).toBeVisible()
  await expect(panel).toHaveAttribute('data-state', 'located')
  await expect(panel).toHaveAttribute('data-symbol-id', '101')
  await expect(panel).toHaveAttribute('data-snapshot-id', SNAPSHOT)
  await expect(page.locator('.symbol-details-open').nth(0)).toHaveAttribute(
    'aria-expanded',
    'true',
  )
  await expect(page.locator('.symbol-details-open').nth(0)).toHaveAttribute(
    'aria-controls',
    'symbol-details-panel',
  )
  expect(detailsRequests(requests)).toHaveLength(1)
  expectExactDetailsQuery(detailsRequests(requests)[0], 101)

  // Raw nullable metadata, symbol origin/confidence, duplicate coordinates with
  // different per-location role/origin/confidence, UTF-8 byte-column labels,
  // bounded/partial state, work counters and options are all rendered as text.
  const rendered = await panel.innerText()
  expect(rendered).toContain('Selected symbol alpha · symbol 101 · snapshot ' + SNAPSHOT)
  expect(rendered).toContain('locations_status: located')
  expect(rendered.toLowerCase()).toContain('not a complete definitions/declarations claim')
  expect(rendered).toContain('raw_symbol (nullable)')
  expect(rendered).toContain('null')
  expect(rendered).toContain('signature (nullable)')
  expect(rendered).toContain('params (nullable)')
  expect(rendered).toContain('scope (nullable)')
  expect(rendered).toContain('origin (symbol row)')
  expect(rendered).toContain('l1-symbol-origin')
  expect(rendered).toContain('confidence (symbol row)')
  expect(rendered).toContain('symbol-confidence-raw')
  await expect(panel.locator('.symbol-details-raw-symbol .symbol-details-null')).toHaveCount(1)
  await expect(panel.locator('.symbol-details-symbol-origin .symbol-details-value')).toHaveText('l1-symbol-origin')
  await expect(panel.locator('.symbol-details-symbol-confidence .symbol-details-value')).toHaveText('symbol-confidence-raw')

  const locations = panel.locator('.symbol-details-location')
  await expect(locations).toHaveCount(3)
  await expect(locations.nth(0)).toHaveAttribute('data-location-id', '5001')
  await expect(locations.nth(0)).toHaveAttribute('data-role', 'definition')
  await expect(locations.nth(0)).toHaveAttribute('data-origin', 'l1')
  await expect(locations.nth(0)).toHaveAttribute('data-confidence', 'heuristic')
  await expect(locations.nth(1)).toHaveAttribute('data-location-id', '5002')
  await expect(locations.nth(1)).toHaveAttribute('data-role', 'declaration')
  await expect(locations.nth(1)).toHaveAttribute('data-origin', 'scip')
  await expect(locations.nth(1)).toHaveAttribute('data-confidence', 'exact')
  await expect(locations.nth(0).locator('.symbol-details-location-role .symbol-details-value')).toHaveText('definition')
  await expect(locations.nth(1).locator('.symbol-details-location-role .symbol-details-value')).toHaveText('declaration')
  await expect(locations.nth(1).locator('.symbol-details-location-origin .symbol-details-value')).toHaveText('scip')
  await expect(locations.nth(2).locator('.symbol-details-location-path .symbol-details-value')).toHaveText('src/中文 é 😀.c')
  await expect(locations.nth(2).locator('.symbol-details-line .symbol-details-value')).toHaveText('2')
  await expect(locations.nth(2).locator('.symbol-details-col .symbol-details-value')).toHaveText('15')
  expect(rendered).toContain('UTF-8 byte column')
  expect(rendered).toContain('not UTF-16')
  expect(rendered).toContain('start_byte (0-based UTF-8 byte offset, half-open)')
  expect(rendered).toContain('end_byte (0-based UTF-8 byte offset, half-open)')
  expect(rendered).toContain('same-coordinate rows with different role/origin/confidence are not merged')
  expect(rendered).toContain('Bounded returned: 3 location(s); location_limit 20')
  expect(rendered).toContain('No exact total is supplied')
  expect(rendered).toContain('partial: null')
  expect(rendered).toContain('work.location_rows_accessed (accessed)')
  expect(rendered).toContain('output_bytes (compact core JSON UTF-8 bytes; not HTTP body bytes)')
  expect(rendered).toContain('location_limit')
  expect(rendered).toContain('max_output_bytes')
  expect(rendered).toContain('max_source_read_bytes')
  expect(requests.filter((record) => record.rawUrl.includes('/api/v1/symbols/details'))).toHaveLength(1)

  // Closing the panel restores focus to the trigger and does not re-request.
  await page.locator('.symbol-details-close').click()
  await expect(page.locator('.symbol-details-panel')).toHaveCount(0)
  await expect(page.locator('.symbol-details-open').nth(0)).toBeFocused()
  await expect(page.locator('.symbol-details-open').nth(0)).toHaveAttribute(
    'aria-expanded',
    'false',
  )
  expect(detailsRequests(requests)).toHaveLength(1)

  // Original row selection still opens the fixed file through #105 and never
  // turns into a details request.
  await page.locator('.symbol-prefix-hit[data-symbol-id="101"]').click()
  await expect(page.locator('#editor')).toBeVisible()
  await expect(page.locator('#filebar')).toContainText('src/alpha.c')
  expect(locationRequests(requests)).toHaveLength(1)
  expect(locationRequests(requests)[0].url.searchParams.get('symbol_id')).toBe('101')
  expect(detailsRequests(requests)).toHaveLength(1)

  // Substring and qualified result rows expose the same explicit action and
  // each make exactly one GET for their own candidate identity.
  await page.goto('./?q=sub&mode=symbol-substring')
  await expect(page.locator('.symbol-substring-hit')).toHaveCount(1)
  await expect(page.locator('.symbol-details-open')).toHaveCount(1)
  await page.locator('.symbol-details-open[data-symbol-id="201"]').click()
  await expect(page.locator('.symbol-details-panel')).toHaveAttribute(
    'data-symbol-id',
    '201',
  )
  expect(detailsRequests(requests)).toHaveLength(2)
  expectExactDetailsQuery(detailsRequests(requests)[1], 201)
  await expect(page.locator('.symbol-details-panel')).toHaveAttribute('data-state', 'located')

  await page.goto('./?q=qual&mode=symbol-qualified&container=Outer')
  await expect(page.locator('.symbol-qualified-hit')).toHaveCount(1)
  await expect(page.locator('.symbol-details-open')).toHaveCount(1)
  await page.locator('.symbol-details-open[data-symbol-id="301"]').click()
  await expect(page.locator('.symbol-details-panel')).toHaveAttribute(
    'data-symbol-id',
    '301',
  )
  expect(detailsRequests(requests)).toHaveLength(3)
  expectExactDetailsQuery(detailsRequests(requests)[2], 301)
  await expect(page.locator('.symbol-details-panel')).toHaveAttribute('data-state', 'located')
})

test('three locations_status states and all four partial reasons render distinctly and honestly', async ({
  page,
}) => {
  const requests = recordRequests(page)
  await installMocks(page)

  // no_stored_locations
  let panel = await openPrefixDetails(page, 'states', 102)
  await expect(panel).toHaveAttribute('data-state', 'no_stored_locations')
  await expect(panel).toHaveAttribute('data-locations-status', 'no_stored_locations')
  await expect(panel.locator('.symbol-details-status-heading')).toHaveText(
    'locations_status: no_stored_locations',
  )
  expect(await panel.innerText()).toContain('has no stored locations')
  expect(await panel.innerText()).toContain('distinct from an unknown-symbol 404')
  await expect(panel.locator('.symbol-details-locations-empty')).toHaveText(
    'Returned locations: 0 (no_stored_locations).',
  )
  await expect(panel.locator('.symbol-details-partial-none')).toContainText(
    'partial: null',
  )
  await expect(panel.locator('.symbol-details-work-location-rows-accessed .symbol-details-value')).toHaveText('0')
  expect(detailsRequests(requests)).toHaveLength(1)
  expectExactDetailsQuery(detailsRequests(requests)[0], 102)

  // no_readable_location
  panel = await openPrefixDetails(page, 'states', 103)
  await expect(panel).toHaveAttribute('data-state', 'no_readable_location')
  await expect(panel.locator('.symbol-details-status-heading')).toHaveText(
    'locations_status: no_readable_location',
  )
  expect(await panel.innerText()).toContain('Candidate location rows were accessed')
  expect(await panel.innerText()).toContain('distinct from no_stored_locations')
  await expect(panel.locator('.symbol-details-work-location-rows-accessed .symbol-details-value')).toHaveText('1')
  await expect(panel.locator('.symbol-details-work-invalid-location-rows-skipped .symbol-details-value')).toHaveText('1')
  await expect(panel.locator('.symbol-details-partial')).toHaveAttribute(
    'data-partial-reason',
    'invalid_location_rows',
  )
  expect(detailsRequests(requests)).toHaveLength(2)
  expectExactDetailsQuery(detailsRequests(requests)[1], 103)

  const partialExpectations = [
    {
      id: 401,
      reason: 'location_limit',
      explanation: 'tail total is unknown',
      accessed: '20',
      invalid: '19',
      returned: '1',
      hasMore: 'true',
    },
    {
      id: 402,
      reason: 'output_byte_budget',
      explanation: 'omitted whole, never truncated',
      accessed: '2',
      invalid: '0',
      returned: '1',
      hasMore: 'false',
    },
    {
      id: 403,
      reason: 'source_read_budget',
      explanation: 'partial and bounded',
      accessed: '2',
      invalid: '0',
      returned: '1',
      hasMore: 'false',
    },
    {
      id: 404,
      reason: 'invalid_location_rows',
      explanation: 'invalid/unreadable location rows skipped',
      accessed: '2',
      invalid: '2',
      returned: '0',
      hasMore: 'false',
    },
  ]
  for (const expected of partialExpectations) {
    panel = await openPrefixDetails(page, 'partials', expected.id)
    await expect(panel).toHaveAttribute('data-partial', 'true')
    await expect(panel).toHaveAttribute('data-partial-reason', expected.reason)
    await expect(panel.locator('.symbol-details-partial')).toHaveAttribute(
      'data-partial-reason',
      expected.reason,
    )
    await expect(panel.locator('.symbol-details-partial-heading')).toHaveText(
      `partial.reason: ${expected.reason}`,
    )
    await expect(panel.locator('.symbol-details-partial-explanation')).toContainText(
      expected.explanation,
    )
    await expect(panel.locator('.symbol-details-partial-location-rows-accessed .symbol-details-value')).toHaveText(expected.accessed)
    await expect(panel.locator('.symbol-details-partial-invalid-location-rows-skipped .symbol-details-value')).toHaveText(expected.invalid)
    await expect(panel.locator('.symbol-details-partial-locations-returned .symbol-details-value')).toHaveText(expected.returned)
    await expect(panel.locator('.symbol-details-partial-has-more-location-rows .symbol-details-value')).toHaveText(expected.hasMore)
    expect(await panel.innerText()).toContain('Bounded returned:')
    expect(await panel.innerText()).toContain('No exact total is supplied')
    expect(await panel.innerText()).toContain('not a complete definitions/declarations claim')
  }
  expect(detailsRequests(requests)).toHaveLength(6)
})

test('errors, 409 mismatch, malformed/wrong-pin responses and typed backend failures are distinct and never success', async ({
  page,
}) => {
  const requests = recordRequests(page)
  await installMocks(page)

  // 404 unknown symbol
  let panel = await openPrefixDetails(page, 'errors', 501)
  await expect(panel).toHaveAttribute('data-state', 'error')
  await expect(panel.locator('.symbol-details-not-found')).toBeVisible()
  await expect(panel.locator('.symbol-details-error')).toHaveAttribute('data-http-status', '404')
  await expect(panel.locator('.symbol-details-error')).toHaveAttribute('data-error-code', 'not_found')
  expect(await panel.innerText()).toContain('Symbol not found (404 not_found)')
  expect(await panel.innerText()).toContain('handle is unknown')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(7)
  expect(detailsRequests(requests)).toHaveLength(1)
  expectExactDetailsQuery(detailsRequests(requests)[0], 501)

  // 409 snapshot mismatch
  panel = await openPrefixDetails(page, 'errors', 502)
  await expect(panel.locator('.symbol-details-snapshot-mismatch')).toBeVisible()
  await expect(panel.locator('.symbol-details-error')).toHaveAttribute('data-http-status', '409')
  await expect(panel.locator('.symbol-details-error')).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  expect(await panel.innerText()).toContain('Snapshot mismatch (409 snapshot_mismatch)')
  expect(await panel.innerText()).toContain('No fallback to the current snapshot was performed')
  await expect(panel.locator('.symbol-details-status')).toHaveCount(0)
  expect(detailsRequests(requests)).toHaveLength(2)

  // Typed 500 backend failure
  panel = await openPrefixDetails(page, 'errors', 503)
  await expect(panel.locator('.symbol-details-typed-error')).toBeVisible()
  await expect(panel.locator('.symbol-details-error')).toHaveAttribute('data-http-status', '500')
  await expect(panel.locator('.symbol-details-error')).toHaveAttribute(
    'data-error-code',
    'symbol_details_output_byte_budget_too_small',
  )
  expect(await panel.innerText()).toContain('Symbol details failed (500 symbol_details_output_byte_budget_too_small)')
  expect(await panel.innerText()).toContain('Typed backend failure')
  await expect(panel.locator('.symbol-details-status')).toHaveCount(0)
  expect(detailsRequests(requests)).toHaveLength(3)

  // Typed 503 busy failure
  panel = await openPrefixDetails(page, 'errors', 504)
  await expect(panel.locator('.symbol-details-error')).toHaveAttribute('data-http-status', '503')
  await expect(panel.locator('.symbol-details-error')).toHaveAttribute('data-error-code', 'busy')
  expect(await panel.innerText()).toContain('temporarily busy')
  expect(await panel.innerText()).toContain('not an unknown-symbol or empty-location result')
  expect(detailsRequests(requests)).toHaveLength(4)

  // Wrong response symbol_id / closed shape mismatch is rejected, never success.
  panel = await openPrefixDetails(page, 'errors', 505)
  await expect(panel.locator('.symbol-details-response-mismatch')).toBeVisible()
  await expect(panel.locator('.symbol-details-error')).toHaveAttribute('data-http-status', '502')
  await expect(panel.locator('.symbol-details-error')).toHaveAttribute(
    'data-error-code',
    'symbol_details_response_mismatch',
  )
  expect(await panel.innerText()).toContain('Nothing was rendered as success')
  await expect(panel.locator('.symbol-details-status')).toHaveCount(0)
  await expect(panel.locator('.symbol-details-metadata')).toHaveCount(0)
  expect(detailsRequests(requests)).toHaveLength(5)

  // 200 wrong snapshot_id is caught as snapshot mismatch before any render.
  panel = await openPrefixDetails(page, 'errors', 506)
  await expect(panel.locator('.symbol-details-snapshot-mismatch')).toBeVisible()
  await expect(panel.locator('.symbol-details-error')).toHaveAttribute('data-http-status', '409')
  await expect(panel.locator('.symbol-details-status')).toHaveCount(0)
  await expect(panel.locator('.symbol-details-metadata')).toHaveCount(0)
  expect(detailsRequests(requests)).toHaveLength(6)

  // Closed-shape/status contradiction (located with empty locations) is also
  // rejected before any success DOM is rendered.
  panel = await openPrefixDetails(page, 'errors', 507)
  await expect(panel.locator('.symbol-details-response-mismatch')).toBeVisible()
  await expect(panel.locator('.symbol-details-error')).toHaveAttribute('data-http-status', '502')
  await expect(panel.locator('.symbol-details-error')).toHaveAttribute(
    'data-error-code',
    'symbol_details_response_mismatch',
  )
  expect(await panel.innerText()).toContain('Nothing was rendered as success')
  await expect(panel.locator('.symbol-details-status')).toHaveCount(0)
  await expect(panel.locator('.symbol-details-metadata')).toHaveCount(0)
  expect(detailsRequests(requests)).toHaveLength(7)
})

test('missing capabilities endpoint and unsafe symbol ids are explicit local unavailable states with zero requests', async ({
  page,
}) => {
  const requests = recordRequests(page)
  await installMocks(page, { detailsEndpoint: false })
  await page.goto('./?q=alpha&mode=symbol-prefix')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(2)
  await expect(page.locator('.symbol-details-open')).toHaveCount(2)
  await page.locator('.symbol-details-open[data-symbol-id="101"]').click()
  const panel = page.locator('.symbol-details-panel')
  await expect(panel).toHaveAttribute('data-state', 'unavailable')
  await expect(panel.locator('.symbol-details-unavailable')).toBeVisible()
  await expect(panel.locator('.symbol-details-error')).toHaveAttribute(
    'data-error-code',
    'symbol_details_unavailable',
  )
  expect(await panel.innerText()).toContain('capabilities.endpoints does not advertise GET /api/v1/symbols/details')
  expect(await panel.innerText()).toContain('No request was sent')
  await page.waitForTimeout(100)
  expect(detailsRequests(requests)).toHaveLength(0)
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(2)

  // Unsafe JS integer candidates never use a rounded ID for a request or show
  // it as a real handle in the details error/panel.
  await page.goto('./?q=unsafe&mode=symbol-prefix')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(1)
  const detailsButton = page.locator('.symbol-details-open')
  await expect(detailsButton).toHaveAttribute('data-unrepresentable', 'true')
  await expect(detailsButton).toHaveAttribute(
    'aria-label',
    /not an exactly representable positive safe integer/,
  )
  const rowLabel = await page.locator('.symbol-prefix-hit').getAttribute('aria-label')
  expect(rowLabel).not.toContain('symbol 9007199254740992')
  await detailsButton.click()
  const unsafePanel = page.locator('.symbol-details-panel')
  await expect(unsafePanel).toHaveAttribute('data-state', 'error')
  await expect(unsafePanel.locator('.symbol-details-invalid-symbol-id')).toBeVisible()
  await expect(unsafePanel.locator('.symbol-details-error')).toHaveAttribute(
    'data-error-code',
    'invalid_symbol_id',
  )
  expect(await unsafePanel.innerText()).toContain('cannot be requested without rounding')
  expect(await unsafePanel.innerText()).toContain('No request was sent')
  expect(await unsafePanel.innerText()).not.toContain('9007199254740992')
  expect(detailsRequests(requests)).toHaveLength(0)
})

test('delayed A/B, rapid duplicate, close, search switch, back and delayed error never let stale results/errors win', async ({
  page,
}) => {
  const requests = recordRequests(page)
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
  interface ScriptedDetails {
    gate?: Gate
    response?: MockResponse
  }
  const scripts = new Map<number, ScriptedDetails[]>()
  const script = (symbolId: number, entryScript: ScriptedDetails) => {
    const list = scripts.get(symbolId) ?? []
    list.push(entryScript)
    scripts.set(symbolId, list)
  }
  await installMocks(page, {
    details: async (url) => {
      const id = Number(url.searchParams.get('symbol_id'))
      const next = scripts.get(id)?.shift()
      if (!next) return undefined
      if (next.gate) {
        next.gate.markStarted()
        await next.gate.promise
      }
      return next.response
    },
  })
  await page.goto('./?q=race&mode=symbol-prefix')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(2)

  // Rapid repeated same pending action sends exactly one request.
  const gateA = makeGate()
  const gateB = makeGate()
  script(111, { gate: gateA })
  script(112, { gate: gateB })
  await page.locator('.symbol-details-open[data-symbol-id="111"]').click()
  await gateA.started
  await page.locator('.symbol-details-open[data-symbol-id="111"]').click()
  await expect(page.locator('.symbol-details-loading')).toBeVisible()
  expect(
    detailsRequests(requests).filter(
      (record) => record.url.searchParams.get('symbol_id') === '111',
    ),
  ).toHaveLength(1)

  // B starts while A is still pending; A's late success cannot overwrite B.
  await page.locator('.symbol-details-open[data-symbol-id="112"]').click()
  await gateB.started
  gateA.release()
  await page.waitForTimeout(100)
  const panel = page.locator('.symbol-details-panel')
  await expect(panel).toHaveAttribute('data-symbol-id', '112')
  await expect(panel).toHaveAttribute('data-state', 'loading')
  await expect(panel.locator('.symbol-details-status')).toHaveCount(0)
  gateB.release()
  await expect(panel).toHaveAttribute('data-state', 'located')
  await expect(panel).toHaveAttribute('data-symbol-id', '112')
  await expect(panel.locator('.symbol-details-summary')).toContainText('symbol 112')
  expect(await panel.innerText()).not.toContain('symbol 111')
  expect(
    detailsRequests(requests).filter(
      (record) => record.url.searchParams.get('symbol_id') === '111',
    ),
  ).toHaveLength(1)
  expect(
    detailsRequests(requests).filter(
      (record) => record.url.searchParams.get('symbol_id') === '112',
    ),
  ).toHaveLength(1)

  // Close while pending drops the late result and restores trigger focus.
  const gateClose = makeGate()
  script(111, { gate: gateClose })
  await page.locator('.symbol-details-open[data-symbol-id="111"]').click()
  await gateClose.started
  await expect(page.locator('.symbol-details-loading')).toBeVisible()
  await page.locator('.symbol-details-close').click()
  await expect(page.locator('.symbol-details-panel')).toHaveCount(0)
  await expect(page.locator('.symbol-details-open[data-symbol-id="111"]')).toBeFocused()
  gateClose.release()
  await page.waitForTimeout(100)
  await expect(page.locator('.symbol-details-panel')).toHaveCount(0)
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(2)

  // Search switch while a request is pending drops the old result; new search
  // interaction remains unaffected.
  const gateSearch = makeGate()
  script(111, { gate: gateSearch })
  await page.locator('.symbol-details-open[data-symbol-id="111"]').click()
  await gateSearch.started
  await expect(page.locator('.symbol-details-loading')).toBeVisible()
  await page.locator('#search').fill('second')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(1)
  await expect(page.locator('.symbol-prefix-hit')).toHaveAttribute('data-symbol-id', '112')
  gateSearch.release()
  await page.waitForTimeout(120)
  await expect(page.locator('.symbol-details-panel')).toHaveCount(0)
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(1)
  await expect(page.locator('.symbol-prefix-hit')).toHaveAttribute('data-symbol-id', '112')

  // Delayed error from A after B succeeded cannot replace B's loaded panel.
  await page.goto('./?q=race&mode=symbol-prefix')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(2)
  const gateLateError = makeGate()
  script(111, {
    gate: gateLateError,
    response: {
      status: 404,
      json: { error: 'late unknown', code: 'not_found', retryable: false },
    },
  })
  await page.locator('.symbol-details-open[data-symbol-id="111"]').click()
  await gateLateError.started
  await page.locator('.symbol-details-open[data-symbol-id="112"]').click()
  await expect(panel).toHaveAttribute('data-state', 'located')
  await expect(panel).toHaveAttribute('data-symbol-id', '112')
  gateLateError.release()
  await page.waitForTimeout(120)
  await expect(panel).toHaveAttribute('data-state', 'located')
  await expect(panel).toHaveAttribute('data-symbol-id', '112')
  await expect(panel.locator('.symbol-details-error')).toHaveCount(0)
  await expect(panel.locator('.symbol-details-summary')).toContainText('symbol 112')

  // Back navigation invalidates the current details panel and restores the
  // previous search with its own active state, never the old panel.
  await page.goto('./?q=first&mode=symbol-prefix')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(1)
  await page.locator('#search').fill('second')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(1)
  await expect(page.locator('.symbol-prefix-hit')).toHaveAttribute('data-symbol-id', '112')
  await page.locator('.symbol-details-open[data-symbol-id="112"]').click()
  await expect(page.locator('.symbol-details-panel')).toHaveAttribute('data-state', 'located')
  await page.goBack()
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(1)
  await expect(page.locator('.symbol-prefix-hit')).toHaveAttribute('data-symbol-id', '111')
  await expect(page.locator('.symbol-details-panel')).toHaveCount(0)
  await expect(page.locator('.symbol-details-open[data-symbol-id="111"]')).toHaveAttribute(
    'aria-expanded',
    'false',
  )
})

test('work/partial conservation negatives are rejected with one GET and no success DOM while valid Unicode budget partial still renders', async ({
  page,
}) => {
  const requests = recordRequests(page)
  await installMocks(page)
  await page.goto('./?q=validation&mode=symbol-prefix')
  await expect(page.locator('.symbol-prefix-hit')).toHaveCount(6)

  for (const [symbolId, label] of [
    [508, 'returned with zero accessed/invalid and zero work evidence'],
    [509, 'accessed row left unattributed with partial=null'],
    [510, 'returned+invalid exceeds accessed'],
  ] as const) {
    const before = detailsRequests(requests).length
    await page.locator(`.symbol-details-open[data-symbol-id="${symbolId}"]`).click()
    const panel = page.locator('.symbol-details-panel')
    await expect(panel, label).toHaveAttribute('data-state', 'error')
    await expect(panel.locator('.symbol-details-response-mismatch')).toBeVisible()
    await expect(panel.locator('.symbol-details-error')).toHaveAttribute(
      'data-http-status',
      '502',
    )
    await expect(panel.locator('.symbol-details-error')).toHaveAttribute(
      'data-error-code',
      'symbol_details_response_mismatch',
    )
    await expect(panel.locator('.symbol-details-status')).toHaveCount(0)
    await expect(panel.locator('.symbol-details-metadata')).toHaveCount(0)
    await expect(panel.locator('.symbol-details-location')).toHaveCount(0)
    expect(detailsRequests(requests), label).toHaveLength(before + 1)
    expectExactDetailsQuery(detailsRequests(requests)[before], symbolId)
  }

  // Adjacent invalid_location_rows -> has_more=false contract control: same
  // shape as valid 512 (accessed=20, candidate=21, returned=1, invalid=19,
  // has_more=true, exact recomputed core bytes) but claims invalid reason.
  const beforeInvalidHasMore = detailsRequests(requests).length
  await page.locator('.symbol-details-open[data-symbol-id="513"]').click()
  const invalidHasMorePanel = page.locator('.symbol-details-panel')
  await expect(
    invalidHasMorePanel,
    'invalid_location_rows with has_more=true and K+1 observed rows',
  ).toHaveAttribute('data-state', 'error')
  await expect(invalidHasMorePanel.locator('.symbol-details-response-mismatch')).toBeVisible()
  await expect(invalidHasMorePanel.locator('.symbol-details-error')).toHaveAttribute(
    'data-http-status',
    '502',
  )
  await expect(invalidHasMorePanel.locator('.symbol-details-error')).toHaveAttribute(
    'data-error-code',
    'symbol_details_response_mismatch',
  )
  await expect(invalidHasMorePanel.locator('.symbol-details-status')).toHaveCount(0)
  await expect(invalidHasMorePanel.locator('.symbol-details-metadata')).toHaveCount(0)
  await expect(invalidHasMorePanel.locator('.symbol-details-location')).toHaveCount(0)
  expect(detailsRequests(requests)).toHaveLength(beforeInvalidHasMore + 1)
  expectExactDetailsQuery(detailsRequests(requests)[beforeInvalidHasMore], 513)

  // Adjacent valid 512 control: same shape with honest location_limit reason
  // and has_more=true succeeds with exactly one GET.
  const beforeAdjacentPositive = detailsRequests(requests).length
  await page.locator('.symbol-details-open[data-symbol-id="512"]').click()
  const adjacentPositivePanel = page.locator('.symbol-details-panel')
  await expect(adjacentPositivePanel).toHaveAttribute('data-state', 'located')
  await expect(adjacentPositivePanel).toHaveAttribute('data-partial', 'true')
  await expect(adjacentPositivePanel).toHaveAttribute('data-partial-reason', 'location_limit')
  await expect(
    adjacentPositivePanel.locator('.symbol-details-partial-has-more-location-rows .symbol-details-value'),
  ).toHaveText('true')
  await expect(adjacentPositivePanel.locator('.symbol-details-location')).toHaveCount(1)
  expect(detailsRequests(requests)).toHaveLength(beforeAdjacentPositive + 1)
  expectExactDetailsQuery(detailsRequests(requests)[beforeAdjacentPositive], 512)

  // Adjacent valid control: exact compact-core output_bytes, nullable metadata,
  // Unicode byte-column location and one-row output_byte_budget partial pass.
  const beforeControl = detailsRequests(requests).length
  await page.locator('.symbol-details-open[data-symbol-id="511"]').click()
  const panel = page.locator('.symbol-details-panel')
  await expect(panel).toHaveAttribute('data-state', 'located')
  await expect(panel).toHaveAttribute('data-partial', 'true')
  await expect(panel).toHaveAttribute('data-partial-reason', 'output_byte_budget')
  await expect(panel.locator('.symbol-details-raw-symbol .symbol-details-value')).toHaveText(
    'int valid_unicode_budget_partial(void)',
  )
  await expect(panel.locator('.symbol-details-location .symbol-details-location-path .symbol-details-value')).toHaveText(
    'src/中文 é 😀.c',
  )
  await expect(panel.locator('.symbol-details-partial-explanation')).toContainText(
    'omitted whole, never truncated',
  )
  await expect(panel.locator('.symbol-details-output-bytes .symbol-details-value')).not.toHaveText('200')
  expect(detailsRequests(requests)).toHaveLength(beforeControl + 1)
  expectExactDetailsQuery(detailsRequests(requests)[beforeControl], 511)
})

test('narrow viewport keeps the details panel readable and keyboard-focusable without clipping', async ({
  page,
}) => {
  await page.setViewportSize({ width: 900, height: 600 })
  await installMocks(page)
  const panel = await openPrefixDetails(page, 'alpha', 101)
  await expect(panel).toBeVisible()
  const overflow = await panel.evaluate((element) => ({
    scrollWidth: element.scrollWidth,
    clientWidth: element.clientWidth,
  }))
  expect(overflow.scrollWidth).toBeLessThanOrEqual(overflow.clientWidth + 1)
  const box = await panel.boundingBox()
  expect(box).not.toBeNull()
  expect(box!.x).toBeGreaterThanOrEqual(0)
  expect(box!.x + box!.width).toBeLessThanOrEqual(901)
  await expect(panel.locator('.symbol-details-coordinate-note')).toContainText(
    'UTF-8 byte column',
  )
  await page.locator('.symbol-details-close').focus()
  await page.keyboard.press('Enter')
  await expect(page.locator('.symbol-details-panel')).toHaveCount(0)
  await expect(page.locator('.symbol-details-open').first()).toBeFocused()
})
