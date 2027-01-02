import { expect, test, type Page } from '@playwright/test'
import {
  LITERAL_PAGED_ALGORITHM,
  LITERAL_PAGED_BUDGET_MAX,
  LiteralPagedResponseError,
  parseLiteralFulltextCursorCapability,
  validateLiteralPagedResponse,
  type LiteralPagedResponse,
} from '../src/literalPagedSearch'

// Issue #317 hermetic behavioral coverage for Web Literal (paged) search.
// Real Git/TCP/Chromium coverage lives in web-literal-paged-real.e2e.ts.

const SNAPSHOT = 'fixture-literal-snap-1'
const ENDPOINT = '/api/v1/search/literal'
const BUDGET = { ...LITERAL_PAGED_BUDGET_MAX }

function forgeCursor(
  pin: string,
  fromRank: number,
  fromByte: number,
  nextRank: number,
  nextByte: number,
  opts: { kind?: 's' | 'p'; caseBit?: '0' | '1' } = {},
) {
  const pinHex = Buffer.from(pin, 'utf8').toString('hex')
  return [
    'lsf1',
    pinHex,
    'a'.repeat(64),
    opts.kind ?? 's',
    opts.caseBit ?? '0',
    String(fromRank),
    String(fromByte),
    String(nextRank),
    String(nextByte),
    'b'.repeat(64),
  ].join('.')
}

interface LiteralHitFixture {
  path: string
  kind: 'match'
  text: string
  line: number
  col: number
  start_byte: number
  end_byte: number
  highlight_start: number | null
  highlight_end: number | null
}

function literalHit(
  path: string,
  text: string,
  line = 1,
  col = 1,
  opts: Partial<LiteralHitFixture> = {},
): LiteralHitFixture {
  const defaultStart = opts.start_byte ?? Math.max(0, line - 1) * 100 + (opts.col ?? col)
  return {
    path,
    kind: 'match',
    text,
    line,
    col,
    start_byte: defaultStart,
    end_byte: opts.end_byte ?? defaultStart + Math.max(1, text.length),
    highlight_start: opts.highlight_start ?? 0,
    highlight_end: opts.highlight_end ?? text.length,
  }
}

function workFixture(
  limit: number,
  hitsLength: number,
  opts: {
    outcome?: LiteralPagedResponse['outcome']
    budgetReason?: LiteralPagedResponse['budget_exhausted_reason']
    overrides?: Record<string, unknown>
  } = {},
) {
  return {
    algorithm: LITERAL_PAGED_ALGORITHM,
    cursor_version: 1,
    limit,
    full_scan: false,
    non_ascii_superset_applied: false,
    candidate_planner_runs: 1,
    candidate_files: hitsLength > 0 ? 1 : 0,
    candidate_order_rank_lookups: 0,
    candidate_order_sorted_files: 0,
    candidate_metadata_files: hitsLength > 0 ? 1 : 0,
    candidate_metadata_bytes: hitsLength > 0 ? 10 : 0,
    scanned_files: hitsLength > 0 ? 1 : 0,
    content_read_files: hitsLength > 0 ? 1 : 0,
    content_read_bytes: hitsLength > 0 ? 100 : 0,
    content_decoded_bytes: hitsLength > 0 ? 100 : 0,
    regex_evaluated_bytes: hitsLength > 0 ? 100 : 0,
    matches_generated: hitsLength,
    position_conversions: hitsLength,
    line_table_builds: hitsLength > 0 ? 1 : 0,
    line_table_bytes: hitsLength > 0 ? 100 : 0,
    entries_returned: hitsLength,
    recomputed_previous_page_hits: 0,
    budget_exhausted_kind:
      opts.outcome === 'budget_exhausted' ? (opts.budgetReason ?? null) : null,
    ...(opts.overrides ?? {}),
  }
}

function literalBody(
  pin: string,
  opts: {
    literal?: string
    patternKind?: 'substring' | 'phrase'
    caseSensitive?: boolean
    limit?: number
    continuation?: boolean
    hits?: LiteralHitFixture[]
    outcome?: LiteralPagedResponse['outcome']
    nextCursor?: string | null
    globalNoMatch?: boolean
    budgetReason?: LiteralPagedResponse['budget_exhausted_reason']
    work?: Record<string, unknown>
    extra?: Record<string, unknown>
  } = {},
) {
  const limit = opts.limit ?? 100
  const hits = opts.hits ?? []
  const outcome = opts.outcome ?? (hits.length >= limit ? 'has_more' : 'exhausted')
  const nextCursor =
    opts.nextCursor !== undefined
      ? opts.nextCursor
      : outcome === 'exhausted'
        ? null
        : outcome === 'has_more' || hits.length > 0
          ? forgeCursor(pin, 0, 0, 0, 1)
          : null
  const continuation = opts.continuation ?? false
  const budgetReason =
    opts.budgetReason !== undefined
      ? opts.budgetReason
      : outcome === 'budget_exhausted'
        ? 'position_conversions'
        : null
  const body: Record<string, unknown> = {
    snapshot_id: pin,
    literal: opts.literal ?? 'needle',
    pattern_kind: opts.patternKind ?? 'substring',
    case_sensitive: opts.caseSensitive ?? false,
    limit,
    continuation,
    global_no_match:
      opts.globalNoMatch ??
      (!continuation && outcome === 'exhausted' && hits.length === 0),
    hits,
    outcome,
    next_cursor: nextCursor,
    continuable: nextCursor !== null,
    budget_exhausted_reason: budgetReason,
    coordinates: {
      byte_offset_unit: 'utf8_bytes',
      byte_offset_base: 0,
      byte_range: 'half_open',
      line_base: 1,
      column_unit: 'utf8_bytes',
      column_base: 1,
      highlight_unit: 'utf16_code_units',
      highlight_base: 0,
    },
    work: workFixture(limit, hits.length, {
      outcome,
      budgetReason,
      overrides: opts.work,
    }),
    ...(opts.extra ?? {}),
  }
  return body
}

function validCapability() {
  return {
    snapshot_id: SNAPSHOT,
    endpoints: [
      '/api/v1/capabilities',
      '/api/v1/stats',
      '/api/v1/search',
      '/api/v1/workspace',
      ENDPOINT,
    ],
    limits: { tree_page_size_max: 500 },
    features: {
      tree_direct_children_pagination: true,
      file_history: true,
      directory_history: true,
      file_blame: true,
      file_diff: false,
      literal_fulltext_cursor: true,
    },
    literal_fulltext_cursor: {
      enabled: true,
      endpoint: ENDPOINT,
      http_only_opt_in: true,
      retained_router_supported: false,
      limit_default: 100,
      limit_max: 200,
      literal_max_bytes: 4096,
      cursor_max_bytes: 4096,
      cursor_version: 1,
      response_bytes_max: 2097152,
      budgets_caller_adjustable: false,
      budget: { ...BUDGET },
      outcomes: ['exhausted', 'has_more', 'budget_exhausted'],
      cursor_binding: [
        'snapshot_id',
        'literal',
        'pattern_kind',
        'case_sensitive',
        'cursor_version',
      ],
      limitation: 'test capability contract',
    },
  }
}

test.describe('Literal (paged) pure validator and capability gate', () => {
  test('validates closed 14-field response semantics and rejects forged variants', () => {
    const expectValid = (body: unknown, opts: { pin?: string; limit?: number; requestedCursor?: string | null; consumed?: Set<string> } = {}) => {
      return validateLiteralPagedResponse(body, {
        snapshotId: opts.pin ?? SNAPSHOT,
        limit: opts.limit ?? (body as Record<string, unknown>).limit as number,
        requestedCursor: opts.requestedCursor ?? null,
        consumedCursors: opts.consumed,
      })
    }
    const expectInvalid = (body: unknown, label: string, opts: Parameters<typeof expectValid>[1] = {}) => {
      expect(() => expectValid(body, opts), label).toThrow(LiteralPagedResponseError)
    }

    const firstEmpty = literalBody(SNAPSHOT, { hits: [], outcome: 'exhausted' })
    const parsed = expectValid(firstEmpty)
    expect(parsed.global_no_match).toBe(true)
    expect(parsed.coordinates.highlight_unit).toBe('utf16_code_units')

    const c1 = forgeCursor(SNAPSHOT, 0, 0, 0, 1)
    const c2 = forgeCursor(SNAPSHOT, 0, 1, 0, 2)
    const hasMore = literalBody(SNAPSHOT, {
      limit: 1,
      hits: [literalHit('src/a.c', 'dense_needle', 1, 1)],
      outcome: 'has_more',
      nextCursor: c1,
    })
    expect(expectValid(hasMore, { limit: 1 })).toMatchObject({
      outcome: 'has_more',
      next_cursor: c1,
      continuable: true,
    })
    // Legal same-request replay: same input cursor and same advanced next
    // cursor is accepted; only a non-advancing echo or consumed loop is rejected.
    const replay = literalBody(SNAPSHOT, {
      limit: 1,
      continuation: true,
      hits: [literalHit('src/b.c', 'dense_needle', 1, 1)],
      outcome: 'has_more',
      nextCursor: c2,
    })
    expect(
      expectValid(replay, { limit: 1, requestedCursor: c1, consumed: new Set() })
        .next_cursor,
    ).toBe(c2)
    expect(
      expectValid(replay, { limit: 1, requestedCursor: c1 }).next_cursor,
    ).toBe(c2)
    expect(expectValid(firstEmpty, { consumed: new Set() }).global_no_match).toBe(true)

    const tail = literalBody(SNAPSHOT, {
      limit: 1,
      continuation: true,
      hits: [],
      outcome: 'exhausted',
      globalNoMatch: false,
    })
    expect(expectValid(tail, { limit: 1, requestedCursor: c1 }).global_no_match).toBe(false)

    const partial = literalBody(SNAPSHOT, {
      limit: 2,
      hits: [literalHit('src/a.c', 'dense_needle', 1, 1)],
      outcome: 'budget_exhausted',
      budgetReason: 'position_conversions',
      nextCursor: c1,
    })
    expect(expectValid(partial, { limit: 2 })).toMatchObject({
      outcome: 'budget_exhausted',
      budget_exhausted_reason: 'position_conversions',
      next_cursor: c1,
    })
    const zeroBudget = literalBody(SNAPSHOT, {
      hits: [],
      outcome: 'budget_exhausted',
      budgetReason: 'matches_generated',
      nextCursor: null,
    })
    expect(expectValid(zeroBudget)).toMatchObject({
      outcome: 'budget_exhausted',
      continuable: false,
      budget_exhausted_reason: 'matches_generated',
    })

    // Wrong pin maps to typed snapshot mismatch; all other contract deviations
    // are response-mismatch.
    const wrongPin = literalBody(SNAPSHOT, { hits: [], outcome: 'exhausted' })
    wrongPin.snapshot_id = 'other-snapshot'
    expect(() => expectValid(wrongPin)).toThrow(
      expect.objectContaining({ code: 'snapshot_mismatch' }),
    )

    const negatives: Array<[string, Record<string, unknown>]> = []
    const base = () =>
      literalBody(SNAPSHOT, {
        limit: 2,
        hits: [literalHit('src/a.c', 'dense_needle', 1, 1)],
        outcome: 'has_more',
        nextCursor: c1,
      })
    const mutate = (label: string, fn: (b: Record<string, unknown>) => void) => {
      const b = base()
      fn(b)
      negatives.push([label, b])
    }
    mutate('extra top field', (b) => { b.extra = 1 })
    mutate('missing top field', (b) => { delete b.work })
    mutate('unsafe snapshot', (b) => { (b.snapshot_id as string) = 'bad/path' })
    mutate('empty literal', (b) => { b.literal = '' })
    mutate('oversized literal', (b) => { b.literal = 'x'.repeat(4097) })
    mutate('invalid pattern kind', (b) => { b.pattern_kind = 'regex' })
    mutate('non-boolean case', (b) => { b.case_sensitive = '0' })
    mutate('limit mismatch', (b) => { b.limit = 3 })
    mutate('limit out of range', (b) => { b.limit = 201 })
    mutate('continuation mismatch', (b) => { b.continuation = true })
    mutate('invalid outcome', (b) => { b.outcome = 'complete' })
    mutate('invalid budget reason', (b) => { b.budget_exhausted_reason = 'free' })
    mutate('has_more wrong hit count', (b) => { (b.hits as unknown[]).pop() })
    mutate('has_more without cursor', (b) => { b.next_cursor = null; b.continuable = false })
    mutate('has_more with budget reason', (b) => { b.budget_exhausted_reason = 'matches_generated' })
    mutate('continuable mismatch', (b) => { b.continuable = false })
    mutate('global_no_match true for has_more', (b) => { b.global_no_match = true })
    mutate('bad coordinates', (b) => { ((b.coordinates as Record<string, unknown>).column_base) = 0 })
    mutate('missing coordinates field', (b) => { delete (b.coordinates as Record<string, unknown>).highlight_unit })
    mutate('cursor wrong pin', (b) => { b.next_cursor = forgeCursor('other', 0, 0, 0, 1) })
    mutate('cursor bad kind binding', (b) => { b.next_cursor = forgeCursor(SNAPSHOT, 0, 0, 0, 1, { kind: 'p' }) })
    mutate('cursor bad case binding', (b) => { b.next_cursor = forgeCursor(SNAPSHOT, 0, 0, 0, 1, { caseBit: '1' }) })
    mutate('cursor noncanonical decimal', (b) => {
      const parts = (b.next_cursor as string).split('.')
      parts[5] = '00'
      b.next_cursor = parts.join('.')
    })
    mutate('cursor non-advancing', (b) => { b.next_cursor = forgeCursor(SNAPSHOT, 0, 1, 0, 1) })
    mutate('cursor repeated input', (b) => { b.next_cursor = c1 })
    mutate('hit extra field', (b) => { ((b.hits as Record<string, unknown>[])[0]).extra = 1 })
    mutate('hit missing field', (b) => { delete ((b.hits as Record<string, unknown>[])[0]).col })
    mutate('hit non-match kind', (b) => { ((b.hits as Record<string, unknown>[])[0]).kind = 'reference' })
    mutate('hit empty path', (b) => { ((b.hits as Record<string, unknown>[])[0]).path = '' })
    mutate('hit start >= end', (b) => {
      const h = (b.hits as Record<string, unknown>[])[0]
      h.end_byte = h.start_byte
    })
    mutate('hit line zero', (b) => { ((b.hits as Record<string, unknown>[])[0]).line = 0 })
    mutate('hit col zero', (b) => { ((b.hits as Record<string, unknown>[])[0]).col = 0 })
    mutate('hit highlight half null', (b) => { ((b.hits as Record<string, unknown>[])[0]).highlight_end = null })
    mutate('hit highlight out of snippet', (b) => { ((b.hits as Record<string, unknown>[])[0]).highlight_end = 99 })
    mutate('hit highlight zero width', (b) => { ((b.hits as Record<string, unknown>[])[0]).highlight_end = 0 })
    mutate('hit negative/bool number', (b) => { ((b.hits as Record<string, unknown>[])[0]).start_byte = true })
    mutate('hit path order reversed', (b) => {
      b.hits = [
        literalHit('src/z.c', 'needle', 1, 1),
        literalHit('src/a.c', 'needle', 1, 1),
      ]
    })
    mutate('hit same path overlapping', (b) => {
      b.hits = [
        literalHit('src/a.c', 'needle', 1, 1, { start_byte: 0, end_byte: 6 }),
        literalHit('src/a.c', 'needle', 1, 4, { start_byte: 3, end_byte: 9 }),
      ]
    })
    mutate('exhausted with cursor', (b) => {
      b.outcome = 'exhausted'
      b.budget_exhausted_reason = null
      b.hits = []
      b.continuation = false
      b.global_no_match = true
      b.work = workFixture(2, 0, { outcome: 'exhausted', budgetReason: null })
    })
    mutate('zero-hit budget with cursor', (b) => {
      b.outcome = 'budget_exhausted'
      b.budget_exhausted_reason = 'matches_generated'
      b.hits = []
      b.next_cursor = c1
      b.continuable = true
      b.global_no_match = false
      b.work = workFixture(2, 0, { outcome: 'budget_exhausted', budgetReason: 'matches_generated' })
    })
    mutate('zero-hit budget without reason', (b) => {
      b.outcome = 'budget_exhausted'
      b.budget_exhausted_reason = null
      b.hits = []
      b.next_cursor = null
      b.continuable = false
      b.global_no_match = false
      b.work = workFixture(2, 0, { outcome: 'budget_exhausted', budgetReason: null })
    })
    mutate('work extra field', (b) => { ((b.work as Record<string, unknown>).extra) = 1 })
    mutate('work missing field', (b) => { delete (b.work as Record<string, unknown>).entries_returned })
    mutate('work wrong algorithm', (b) => { ((b.work as Record<string, unknown>).algorithm) = 'other' })
    mutate('work wrong limit', (b) => { ((b.work as Record<string, unknown>).limit) = 1 })
    mutate('work planner runs != 1', (b) => { ((b.work as Record<string, unknown>).candidate_planner_runs) = 2 })
    mutate('work entries returned mismatch', (b) => { ((b.work as Record<string, unknown>).entries_returned) = 0 })
    mutate('work position conversions mismatch', (b) => { ((b.work as Record<string, unknown>).position_conversions) = 0 })
    mutate('work recomputed prior hits', (b) => { ((b.work as Record<string, unknown>).recomputed_previous_page_hits) = 1 })
    mutate('work monotonic candidate metadata', (b) => { ((b.work as Record<string, unknown>).candidate_metadata_files) = 2 })
    mutate('work monotonic scanned files', (b) => { ((b.work as Record<string, unknown>).scanned_files) = 2 })
    mutate('work monotonic regex bytes', (b) => { ((b.work as Record<string, unknown>).regex_evaluated_bytes) = 200 })
    mutate('work budget max exceeded', (b) => { ((b.work as Record<string, unknown>).matches_generated) = 1000001 })
    mutate('work budget kind wrong', (b) => { ((b.work as Record<string, unknown>).budget_exhausted_kind) = 'matches_generated' })
    mutate('work counter bool', (b) => { ((b.work as Record<string, unknown>).content_read_bytes) = true })

    for (const [label, body] of negatives) {
      expectInvalid(body, label, label === 'cursor repeated input'
        ? { limit: 2, requestedCursor: c1 }
        : label === 'limit mismatch'
          ? { limit: 2 }
          : undefined)
    }
    // Consumed input cursor cycle rejection.
    const cycle = literalBody(SNAPSHOT, {
      limit: 2,
      continuation: true,
      hits: [literalHit('src/a.c', 'needle', 1, 1), literalHit('src/a.c', 'needle', 2, 1)],
      outcome: 'has_more',
      nextCursor: c1,
    })
    expectInvalid(cycle, 'consumed cursor cycle', {
      limit: 2,
      requestedCursor: c2,
      consumed: new Set([c1]),
    })
  })

  test('capability parser requires feature, endpoint and exact fixed detail contract', () => {
    expect(parseLiteralFulltextCursorCapability(validCapability())).toEqual({
      available: true,
      issue: null,
    })
    const check = (mutate: (caps: ReturnType<typeof validCapability>) => void) => {
      const caps = validCapability()
      mutate(caps)
      const result = parseLiteralFulltextCursorCapability(caps)
      expect(result.available).toBe(false)
      expect(result.issue).toBeTruthy()
      return result.issue
    }
    expect(check((c) => { delete c.features.literal_fulltext_cursor })).toBe(
      'features.literal_fulltext_cursor_not_advertised',
    )
    expect(check((c) => { c.features.literal_fulltext_cursor = false })).toBe(
      'features.literal_fulltext_cursor_not_advertised',
    )
    expect(check((c) => { c.endpoints = c.endpoints.filter((e) => e !== ENDPOINT) })).toBe(
      'endpoints_missing_search_literal',
    )
    expect(check((c) => { delete (c as Record<string, unknown>).literal_fulltext_cursor })).toBe(
      'literal_fulltext_cursor_detail_missing',
    )
    expect(check((c) => { (c as Record<string, unknown>).literal_fulltext_cursor = { enabled: true } })).toBe(
      'literal_fulltext_cursor_detail_invalid',
    )
    expect(check((c) => { c.literal_fulltext_cursor.enabled = false })).toBe(
      'literal_fulltext_cursor_detail_unsupported',
    )
    expect(check((c) => { c.literal_fulltext_cursor.retained_router_supported = true })).toBe(
      'literal_fulltext_cursor_detail_unsupported',
    )
    expect(check((c) => { c.literal_fulltext_cursor.limit_max = 201 })).toBe(
      'literal_fulltext_cursor_detail_unsupported',
    )
    expect(check((c) => { c.literal_fulltext_cursor.budget.max_matches_generated = 1 })).toBe(
      'literal_fulltext_cursor_detail_unsupported',
    )
    expect(check((c) => { c.literal_fulltext_cursor.outcomes = ['exhausted'] })).toBe(
      'literal_fulltext_cursor_detail_unsupported',
    )
    expect(check((c) => { c.literal_fulltext_cursor.cursor_binding = ['snapshot_id'] })).toBe(
      'literal_fulltext_cursor_detail_unsupported',
    )
  })
})

interface MockReply {
  status?: number
  json?: Record<string, unknown>
  body?: string
  contentType?: string
}

interface MockOptions {
  capabilitiesStatus?: number
  capability?: (caps: Record<string, unknown>) => void
  literal?: (url: URL, index: number) => MockReply | Promise<MockReply>
  legacySearch?: (url: URL, index: number) => MockReply
  workspaceGate?: () => Promise<void>
  workspace?: (url: URL) => MockReply
}

function legacyHit(path: string, line = 0, character = 4, text = 'needle') {
  return {
    path,
    kind: 'match',
    text,
    start_line: line,
    start_character: character,
    end_line: line,
    end_character: character + text.length,
    start_byte: 0,
    end_byte: text.length,
    highlight_start: 0,
    highlight_end: text.length,
  }
}

function legacySearchBody(
  pin: string,
  hits: ReturnType<typeof legacyHit>[],
  overrides: Record<string, unknown> = {},
) {
  return {
    snapshot_id: pin,
    hits,
    next_offset: null,
    complete: true,
    truncated: false,
    candidate_files: Math.max(1, hits.length),
    scanned_files: Math.max(1, hits.length),
    full_scan: false,
    ...overrides,
  }
}

async function installMocks(page: Page, options: MockOptions = {}) {
  let literalCalls = 0
  let legacyCalls = 0
  await page.route('**/api/v1/**', async (route) => {
    const url = new URL(route.request().url())
    const p = url.pathname.replace(/^\/openxref/, '')
    if (p === '/api/v1/stats') {
      const pinned = url.searchParams.get('snapshot_id')
      if (pinned && pinned !== SNAPSHOT) {
        await route.fulfill({
          status: 409,
          json: {
            error: `snapshot ${pinned} is not the loaded snapshot ${SNAPSHOT}`,
            code: 'snapshot_mismatch',
            retryable: false,
          },
        })
        return
      }
      await route.fulfill({
        json: {
          snapshot_id: SNAPSHOT,
          generation: SNAPSHOT,
          files: 2,
          symbols: 0,
          refs: 0,
          indexed_files: 2,
        },
      })
      return
    }
    if (p === '/api/v1/capabilities') {
      if (options.capabilitiesStatus && options.capabilitiesStatus !== 200) {
        await route.fulfill({
          status: options.capabilitiesStatus,
          json: { error: 'capabilities failed', code: 'internal', retryable: false },
        })
        return
      }
      const caps = validCapability() as unknown as Record<string, unknown>
      options.capability?.(caps)
      await route.fulfill({ json: caps })
      return
    }
    if (p === '/api/v1/workspace') {
      if (options.workspaceGate) await options.workspaceGate()
      if (options.workspace) {
        const reply = options.workspace(url)
        await route.fulfill({ status: reply.status ?? 200, json: reply.json })
        return
      }
      const pin = url.searchParams.get('snapshot_id') ?? SNAPSHOT
      await route.fulfill({
        json: {
          snapshot_id: pin,
          generation: pin,
          repositories: [
            { name: 'shared/project', mount: 'a', files: 1 },
            { name: 'shared/project', mount: 'b', files: 1 },
          ],
          selection: null,
        },
      })
      return
    }
    if (p === '/api/v1/tree') {
      const path = url.searchParams.get('path') ?? ''
      const entries =
        path === '' ? [{ path: 'src', dir: true, lang: null }] : []
      if (url.searchParams.get('limit') !== null) {
        await route.fulfill({ json: { snapshot_id: SNAPSHOT, entries, complete: true, next_cursor: null } })
      } else {
        await route.fulfill({ json: { snapshot_id: SNAPSHOT, entries } })
      }
      return
    }
    if (p === ENDPOINT) {
      literalCalls += 1
      const reply = options.literal
        ? await options.literal(url, literalCalls)
        : {
            json: literalBody(SNAPSHOT, {
              hits: [literalHit('a/needle.txt', 'needle', 1, 1)],
            }),
          }
      if (reply.body !== undefined) {
        await route.fulfill({
          status: reply.status ?? 200,
          contentType: reply.contentType ?? 'text/plain; charset=utf-8',
          body: reply.body,
        })
      } else {
        await route.fulfill({ status: reply.status ?? 200, json: reply.json ?? {} })
      }
      return
    }
    if (p === '/api/v1/search') {
      legacyCalls += 1
      const mount = url.searchParams.get('mount')
      const reply = options.legacySearch
        ? options.legacySearch(url, legacyCalls)
        : {
            json: legacySearchBody(SNAPSHOT, [
              legacyHit(mount ? `${mount}/src/a.c` : 'src/a.c', 0, 4, `legacy ${url.searchParams.get('q') ?? ''}`),
            ]),
          }
      const body = { ...(reply.json ?? {}) }
      if (mount !== null && reply.status === undefined && body.mount === undefined) {
        body.mount = mount
      }
      await route.fulfill({ status: reply.status ?? 200, json: body })
      return
    }
    if (p === '/api/v1/file') {
      const path = url.searchParams.get('path') ?? ''
      const pin = url.searchParams.get('snapshot_id') ?? SNAPSHOT
      const start = Number(url.searchParams.get('start_line') ?? '0')
      const requestedEnd = Number(url.searchParams.get('end_line') ?? '5000')
      const lines = ['dense_needle 标题 😀 line', 'second_needle']
      const end = Math.min(start + lines.length, requestedEnd)
      const slice = lines.slice(0, Math.max(0, end - start))
      await route.fulfill({
        json: {
          snapshot_id: pin,
          path,
          lang: 'c',
          encoding: 'utf-8-lossy',
          start_line: start,
          end_line: start + slice.length,
          total_lines: lines.length,
          lines: slice,
        },
      })
      return
    }
    if (p === '/api/v1/file/symbols') {
      await route.fulfill({
        json: { snapshot_id: SNAPSHOT, path: url.searchParams.get('path') ?? '', symbols: [], truncated: false },
      })
      return
    }
    if (p === '/api/v1/xref/spans' || p === '/api/v1/xref') {
      const path = url.searchParams.get('path') ?? ''
      const start = Number(url.searchParams.get('start_line') ?? '0')
      const end = Number(url.searchParams.get('end_line') ?? '2')
      await route.fulfill({
        json: {
          snapshot_id: SNAPSHOT,
          path,
          start_line: start,
          end_line: end,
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
    if (p === '/api/v1/refs') {
      await route.fulfill({
        json: { snapshot_id: SNAPSHOT, references: [], next_offset: null, complete: true },
      })
      return
    }
    await route.fulfill({ status: 404, json: { error: `unmocked ${p}` } })
  })
}

function apiRequests(page: Page): Array<{ url: URL; rawUrl: string }> {
  const out: Array<{ url: URL; rawUrl: string }> = []
  page.on('request', (request) => {
    const rawUrl = request.url()
    const url = new URL(rawUrl)
    const p = url.pathname.replace(/^\/openxref/, '')
    if (p.startsWith('/api/v1/')) out.push({ url, rawUrl })
  })
  return out
}

function pathOf(url: URL): string {
  return url.pathname.replace(/^\/openxref/, '')
}

function literalRequests(requests: Array<{ url: URL; rawUrl: string }>) {
  return requests.filter((r) => pathOf(r.url) === ENDPOINT)
}

function legacySearchRequests(requests: Array<{ url: URL; rawUrl: string }>) {
  return requests.filter((r) => pathOf(r.url) === '/api/v1/search')
}

async function openApp(page: Page) {
  await page.goto('./')
  await expect(page.locator('#stats')).toContainText('2 files')
}

async function expectUnavailable(page: Page, capability: (caps: Record<string, unknown>) => void, options: { status?: number } = {}) {
  const requests = apiRequests(page)
  await installMocks(page, {
    capabilitiesStatus: options.status,
    capability,
  })
  await page.goto(`./?q=needle&mode=literal-paged&snapshot_id=${SNAPSHOT}`)
  const box = page.locator('.literal-paged-unavailable')
  await expect(box).toBeVisible()
  await expect(box).toHaveAttribute('role', 'alert')
  await expect(box).toContainText('No fallback')
  await expect(box).toHaveAttribute('data-capability-issue', /.+/)
  const option = page.locator('#search-mode-literal-paged')
  expect(
    await option.evaluate((el: HTMLOptionElement) => ({
      disabled: el.disabled,
      hidden: el.hidden,
    })),
  ).toEqual({ disabled: true, hidden: true })
  expect(await page.locator('#search-mode').inputValue()).toBe('literal-paged')
  expect(literalRequests(requests)).toHaveLength(0)
  expect(legacySearchRequests(requests)).toHaveLength(0)
  // Other legacy modes remain usable on such a server.
  await page.goto('./')
  await expect(page.locator('#stats')).toContainText('2 files')
  await page.locator('#search').fill('needle')
  await page.locator('#search').press('Enter')
  await expect(page.locator('.literal-paged-unavailable')).toHaveCount(0)
  await expect(page.locator('.hit')).toHaveCount(1)
  expect(legacySearchRequests(requests).length).toBeGreaterThanOrEqual(1)
  expect(literalRequests(requests)).toHaveLength(0)
}

test.describe('Literal (paged) capability and unavailable gates', () => {
  test('missing feature shows unavailable with zero literal or fallback requests', async ({ page }) => {
    await expectUnavailable(page, (caps) => {
      const features = caps.features as Record<string, unknown>
      delete features.literal_fulltext_cursor
    })
  })

  test('missing endpoint shows unavailable with zero literal or fallback requests', async ({ page }) => {
    await expectUnavailable(page, (caps) => {
      caps.endpoints = (caps.endpoints as string[]).filter((e) => e !== ENDPOINT)
    })
  })

  test('missing/malformed/unsupported detail and capability errors show unavailable', async ({ page }) => {
    await expectUnavailable(page, (caps) => {
      delete caps.literal_fulltext_cursor
    })
    await expectUnavailable(page, (caps) => {
      caps.literal_fulltext_cursor = { enabled: true }
    })
    await expectUnavailable(page, (caps) => {
      ;(caps.literal_fulltext_cursor as Record<string, unknown>).retained_router_supported = true
    })
    await expectUnavailable(page, (caps) => {
      ;(caps.literal_fulltext_cursor as Record<string, unknown>).limit_max = 201
    })
    await expectUnavailable(page, () => {}, { status: 500 })
  })
})

test.describe('Literal (paged) behavior', () => {
  test('mode=literal URL is recognized as the explicit paged mode, never silently Full', async ({
    page,
  }) => {
    const requests = apiRequests(page)
    await installMocks(page, {})
    await page.goto(`./?q=needle&mode=literal&snapshot_id=${SNAPSHOT}`)
    await expect(page.locator('.literal-paged-hit')).toHaveCount(1)
    await expect(page.locator('#search-mode')).toHaveValue('literal-paged')
    expect(literalRequests(requests)).toHaveLength(1)
    expect(legacySearchRequests(requests)).toHaveLength(0)
    expect(literalRequests(requests)[0].url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  })

  test('explicit mode sends raw q/limit once, renders highlights and pinned rows, and old Full stays unchanged', async ({
    page,
  }) => {
    const requests = apiRequests(page)
    const rawQ = '  dense+100% 中文 😀 e\u0301  '
    const c1 = forgeCursor(SNAPSHOT, 0, 0, 0, 1)
    await installMocks(page, {
      literal: (url) => {
        const limit = Number(url.searchParams.get('limit'))
        const cursor = url.searchParams.get('cursor')
        if (!cursor) {
          return {
            json: literalBody(SNAPSHOT, {
              literal: rawQ,
              limit,
              hits: Array.from({ length: limit }, (_, index) =>
                literalHit(`a/dense/${String(index).padStart(3, '0')}.txt`, `😀 ${rawQ}`, index + 1, 3, {
                  start_byte: index * 20 + 2,
                  end_byte: index * 20 + 2 + rawQ.length,
                  highlight_start: 3,
                  highlight_end: 3 + rawQ.length,
                }),
              ),
              outcome: 'has_more',
              nextCursor: c1,
            }),
          }
        }
        return {
          json: literalBody(SNAPSHOT, {
            literal: rawQ,
            limit,
            continuation: true,
            hits: [literalHit('a/dense/tail.txt', `😀 ${rawQ}`, 2, 5)],
            outcome: 'exhausted',
          }),
        }
      },
    })
    await openApp(page)
    const option = page.locator('#search-mode-literal-paged')
    expect(
      await option.evaluate((el: HTMLOptionElement) => ({
        disabled: el.disabled,
        hidden: el.hidden,
        text: el.textContent,
        value: el.value,
      })),
    ).toEqual({
      disabled: false,
      hidden: false,
      text: 'Literal (paged)',
      value: 'literal-paged',
    })
    await expect(page.locator('#literal-page-limit-wrap')).toBeHidden()

    // Full remains explicit default and still uses the legacy offset route.
    await page.locator('#search').fill('legacyquery')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.hit')).toHaveCount(1)
    const legacy = legacySearchRequests(requests)
    expect(legacy).toHaveLength(1)
    expect([...legacy[0].url.searchParams.keys()].sort()).toEqual([
      'limit',
      'offset',
      'q',
      'snapshot_id',
    ])
    expect(legacy[0].url.searchParams.get('offset')).toBe('0')
    expect(new URL(page.url()).searchParams.has('mode')).toBe(false)

    await page.locator('#search').fill('')
    await page.selectOption('#search-mode', 'literal-paged')
    await expect(page.locator('#literal-page-limit-wrap')).toBeVisible()
    await page.locator('#literal-page-limit').fill('7')
    await page.locator('#search').fill(rawQ)
    await page.locator('#search').press('Enter')
    await expect(page.locator('.literal-paged-hit')).toHaveCount(7)
    const literal = literalRequests(requests)
    expect(literal).toHaveLength(1)
    expect(pathOf(literal[0].url)).toBe(ENDPOINT)
    expect(new URL(literal[0].rawUrl).pathname).toBe(`/openxref${ENDPOINT}`)
    expect([...literal[0].url.searchParams.keys()].sort()).toEqual([
      'limit',
      'q',
      'snapshot_id',
    ])
    expect(literal[0].url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(literal[0].url.searchParams.get('q')).toBe(rawQ)
    expect(literal[0].url.searchParams.get('limit')).toBe('7')
    expect(literal[0].url.searchParams.has('cursor')).toBe(false)
    expect(literal[0].url.searchParams.has('mount')).toBe(false)
    expect(literal[0].rawUrl).toContain(`q=${encodeURIComponent(rawQ)}`)
    expect(literal[0].rawUrl).not.toContain('%2520')
    const urlState = new URL(page.url())
    expect(urlState.searchParams.get('mode')).toBe('literal-paged')
    expect(urlState.searchParams.get('q')).toBe(rawQ)
    expect(urlState.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(urlState.searchParams.has('cursor')).toBe(false)

    const meta = page.locator('.literal-paged-meta')
    await expect(meta).toContainText('page 1')
    await expect(meta).toContainText('7 hits shown')
    await expect(meta).toContainText('7 returned across manual pages (not a total)')
    await expect(meta).toContainText('limit 7')
    await expect(meta).toContainText('outcome has_more')
    await expect(page.locator('.literal-paged-more')).toBeVisible()
    const first = page.locator('.literal-paged-hit').first()
    await expect(first.locator('mark')).toContainText(rawQ)
    expect(await first.getAttribute('data-byte-col')).toBe('3')
    const aria = await first.getAttribute('aria-label')
    expect(aria).toContain('UTF-8 byte column 3')
    expect(aria).toContain('line 1')
    // DOM never carries the opaque cursor token.
    expect(await page.locator('body').innerText()).not.toContain('lsf1.')
    expect(await page.content()).not.toContain('lsf1.')

    // Click opens the fixed snapshot line only; 1-based UTF-8 byte col is not
    // passed as a UTF-16 char parameter.
    await first.click()
    await expect(page.locator('#filebar')).toContainText('a/dense/000.txt')
    const fileRequests = requests.filter((r) => pathOf(r.url) === '/api/v1/file')
    expect(fileRequests.at(-1)!.url.searchParams.get('path')).toBe('a/dense/000.txt')
    expect(fileRequests.at(-1)!.url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    const fileUrl = new URL(page.url())
    expect(fileUrl.searchParams.get('path')).toBe('a/dense/000.txt')
    expect(fileUrl.searchParams.get('line')).toBe('1')
    expect(fileUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(fileUrl.searchParams.has('char')).toBe(false)

    // Back restores literal mode/pin/q and starts again from the first page
    // without persisting any cursor.
    const beforeBack = literalRequests(requests).length
    await page.goBack()
    await expect(page.locator('.literal-paged-hit')).toHaveCount(7)
    await expect(page.locator('#search-mode')).toHaveValue('literal-paged')
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(new URL(page.url()).searchParams.get('q')).toBe(rawQ)
    const restored = literalRequests(requests).at(-1)!
    expect(literalRequests(requests).length).toBe(beforeBack + 1)
    expect(restored.url.searchParams.has('cursor')).toBe(false)
    expect(restored.url.searchParams.get('q')).toBe(rawQ)
    expect(restored.url.searchParams.get('limit')).toBe('7')

    // Forward returns to the pinned file URL; Back again restores literal
    // first page; refresh keeps mode/q/explicit pin intent and starts from
    // the first page with no cursor (page limit control returns to default).
    await page.goForward()
    await expect(page.locator('#filebar')).toContainText('a/dense/000.txt')
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    const backAgainPromise = page.waitForResponse(
      (response) =>
        pathOf(new URL(response.url())) === ENDPOINT &&
        response.request().method() === 'GET',
    )
    await page.goBack()
    expect((await backAgainPromise).status()).toBe(200)
    await expect(page.locator('.literal-paged-hit')).toHaveCount(7)
    const reloadPromise = page.waitForResponse(
      (response) =>
        pathOf(new URL(response.url())) === ENDPOINT &&
        response.request().method() === 'GET',
    )
    await page.reload()
    const reloaded = await reloadPromise
    expect(reloaded.status()).toBe(200)
    const reloadedBody = (await reloaded.json()) as LiteralPagedResponse
    expect(reloadedBody.snapshot_id).toBe(SNAPSHOT)
    expect(reloadedBody.continuation).toBe(false)
    expect(reloadedBody.literal).toBe(rawQ)
    expect(reloadedBody.hits).toHaveLength(100)
    const reloadReq = literalRequests(requests).at(-1)!
    expect(reloadReq.url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(reloadReq.url.searchParams.get('q')).toBe(rawQ)
    expect(reloadReq.url.searchParams.get('limit')).toBe('100')
    expect(reloadReq.url.searchParams.has('cursor')).toBe(false)
    await expect(page.locator('#search-mode')).toHaveValue('literal-paged')
    const reloadedUrl = new URL(page.url())
    expect(reloadedUrl.searchParams.get('mode')).toBe('literal-paged')
    expect(reloadedUrl.searchParams.get('q')).toBe(rawQ)
    expect(reloadedUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(reloadedUrl.searchParams.has('cursor')).toBe(false)
    await expect(page.locator('.literal-paged-hit')).toHaveCount(100)
  })

  test('manual Next page replaces bounded DOM, retries same cursor, rejects repeated input cursor and hands off terminal focus', async ({
    page,
  }) => {
    const requests = apiRequests(page)
    const c1 = forgeCursor(SNAPSHOT, 0, 0, 0, 1)
    const c2 = forgeCursor(SNAPSHOT, 0, 1, 0, 2)
    const c3 = forgeCursor(SNAPSHOT, 0, 2, 0, 3)
    let mode: 'normal' | 'fail3' | 'repeat2' = 'normal'
    let call = 0
    await installMocks(page, {
      literal: (url) => {
        call += 1
        const cursor = url.searchParams.get('cursor')
        const limit = Number(url.searchParams.get('limit'))
        if (!cursor) {
          return {
            json: literalBody(SNAPSHOT, {
              limit,
              hits: [
                literalHit('a/page1.txt', 'page1_one', 1, 1, { start_byte: 0, end_byte: 9 }),
                literalHit('a/page1.txt', 'page1_two', 2, 1, { start_byte: 10, end_byte: 19 }),
              ],
              outcome: 'has_more',
              nextCursor: c1,
            }),
          }
        }
        if (cursor === c1) {
          return {
            json: literalBody(SNAPSHOT, {
              limit,
              continuation: true,
              hits: [
                literalHit('a/page2.txt', 'page2_one', 1, 1, { start_byte: 0, end_byte: 9 }),
                literalHit('a/page2.txt', 'page2_two', 2, 1, { start_byte: 10, end_byte: 19 }),
              ],
              outcome: 'has_more',
              nextCursor: c2,
            }),
          }
        }
        if (cursor === c2) {
          if (mode === 'fail3') {
            return { status: 500, json: { error: 'simulated next failure', code: 'internal', retryable: false } }
          }
          if (mode === 'repeat2') {
            return {
              json: literalBody(SNAPSHOT, {
                limit,
                continuation: true,
                hits: [
                  literalHit('a/page2-bad.txt', 'should_not_commit', 1, 1, { start_byte: 0, end_byte: 9 }),
                  literalHit('a/page2-bad.txt', 'should_not_commit2', 2, 1, { start_byte: 10, end_byte: 19 }),
                ],
                outcome: 'has_more',
                nextCursor: c2,
              }),
            }
          }
          return {
            json: literalBody(SNAPSHOT, {
              limit,
              continuation: true,
              hits: [literalHit('a/page3.txt', 'page3_final', 1, 1, { start_byte: 0, end_byte: 11 })],
              outcome: 'exhausted',
            }),
          }
        }
        return { status: 400, json: { error: 'unexpected cursor', code: 'invalid_cursor', retryable: false } }
      },
    })
    await openApp(page)
    await page.selectOption('#search-mode', 'literal-paged')
    await page.locator('#literal-page-limit').fill('2')
    await page.locator('#search').fill('needle')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.literal-paged-hit')).toHaveCount(2)
    await expect(page.locator('.literal-paged-hit .tx')).toHaveText(['page1_one', 'page1_two'])
    await expect(page.locator('.literal-paged-more')).toBeVisible()
    const firstUrl = page.url()

    // Keyboard activation of the native Next page button.
    await page.locator('.literal-paged-more').focus()
    await page.locator('.literal-paged-more').press('Enter')
    await expect(page.locator('.literal-paged-hit .tx')).toHaveText(['page2_one', 'page2_two'])
    await expect(page.locator('.literal-paged-hit')).toHaveCount(2)
    await expect(page.locator('.literal-paged-meta')).toContainText('page 2')
    await expect(page.locator('.literal-paged-meta')).toContainText('2 hits shown')
    await expect(page.locator('.literal-paged-meta')).toContainText('4 returned across manual pages (not a total)')
    const secondReq = literalRequests(requests).at(-1)!
    expect([...secondReq.url.searchParams.keys()].sort()).toEqual([
      'cursor',
      'limit',
      'q',
      'snapshot_id',
    ])
    expect(secondReq.url.searchParams.get('cursor')).toBe(c1)
    expect(secondReq.url.searchParams.get('limit')).toBe('2')
    expect(secondReq.url.searchParams.get('q')).toBe('needle')
    expect(secondReq.url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(secondReq.rawUrl).not.toContain('offset')
    expect(secondReq.rawUrl).not.toContain('mount')
    expect(page.url()).toBe(firstUrl)
    expect(await page.locator('body').innerText()).not.toContain('lsf1.')
    expect(await page.content()).not.toContain('lsf1.')
    // Only current page is in the bounded DOM.
    await expect(page.locator('[data-path="a/page1.txt"]')).toHaveCount(0)

    // Failed next page keeps the existing page and cursor; explicit retry
    // replays the same cursor and succeeds.
    mode = 'fail3'
    await page.locator('.literal-paged-more').focus()
    await page.locator('.literal-paged-more').press('Enter')
    await expect(page.locator('.literal-paged-next-error')).toBeVisible()
    await expect(page.locator('.literal-paged-next-error')).toHaveAttribute('data-http-status', '500')
    await expect(page.locator('.literal-paged-next-error')).toContainText('Keeping page 2 displayed')
    await expect(page.locator('.literal-paged-hit .tx')).toHaveText(['page2_one', 'page2_two'])
    await expect(page.locator('.literal-paged-meta')).toContainText('page 2')
    const retryButton = page.locator('.literal-paged-more')
    await expect(retryButton).toHaveText('Retry next page')
    await expect(retryButton).toBeFocused()
    const failedReq = literalRequests(requests).at(-1)!
    expect(failedReq.url.searchParams.get('cursor')).toBe(c2)
    const countAfterFailure = literalRequests(requests).length

    mode = 'repeat2'
    await retryButton.press('Enter')
    await expect(page.locator('.literal-paged-next-error')).toHaveAttribute(
      'data-error-code',
      'literal_paged_response_mismatch',
    )
    await expect(page.locator('.literal-paged-next-error')).toContainText(
      'repeated the input cursor',
    )
    await expect(page.locator('.literal-paged-next-error')).toContainText('Keeping page 2 displayed')
    await expect(page.locator('.literal-paged-hit .tx')).toHaveText(['page2_one', 'page2_two'])
    await expect(page.locator('.literal-paged-meta')).toContainText('page 2')
    expect(literalRequests(requests).length).toBe(countAfterFailure + 1)
    expect(literalRequests(requests).at(-1)!.url.searchParams.get('cursor')).toBe(c2)
    await expect(page.locator('.literal-paged-more')).toHaveText('Retry next page')

    mode = 'normal'
    await page.locator('.literal-paged-more').focus()
    await page.locator('.literal-paged-more').press('Enter')
    await expect(page.locator('.literal-paged-hit .tx')).toHaveText(['page3_final'])
    await expect(page.locator('.literal-paged-hit')).toHaveCount(1)
    await expect(page.locator('[data-path="a/page2.txt"]')).toHaveCount(0)
    await expect(page.locator('.literal-paged-meta')).toContainText('page 3')
    await expect(page.locator('.literal-paged-meta')).toContainText('1 hits shown')
    await expect(page.locator('.literal-paged-meta')).toContainText('5 returned across manual pages (not a total)')
    await expect(page.locator('.literal-paged-end')).toBeVisible()
    await expect(page.locator('.literal-paged-end')).toBeFocused()
    await expect(page.locator('.literal-paged-more')).toHaveCount(0)
    expect(page.url()).toBe(firstUrl)
    expect(literalRequests(requests).every((r) => pathOf(r.url) === ENDPOINT)).toBe(true)
  })

  test('first-page global no-match, empty exhausted continuation tail, budget partial and zero-hit budget terminal stay distinct', async ({
    page,
  }) => {
    let scenario: 'global-empty' | 'tail-empty' | 'budget-partial' | 'budget-zero' = 'global-empty'
    const c1 = forgeCursor(SNAPSHOT, 0, 0, 0, 1)
    let call = 0
    await installMocks(page, {
      literal: (url) => {
        call += 1
        const cursor = url.searchParams.get('cursor')
        const limit = Number(url.searchParams.get('limit'))
        if (scenario === 'global-empty') {
          return {
            json: literalBody(SNAPSHOT, {
              limit,
              hits: [],
              outcome: 'exhausted',
              nextCursor: null,
            }),
          }
        }
        if (scenario === 'tail-empty') {
          if (!cursor) {
            return {
              json: literalBody(SNAPSHOT, {
                limit,
                hits: [literalHit('a/one.txt', 'one', 1, 1)],
                outcome: 'has_more',
                nextCursor: c1,
              }),
            }
          }
          return {
            json: literalBody(SNAPSHOT, {
              limit,
              continuation: true,
              hits: [],
              outcome: 'exhausted',
              nextCursor: null,
              globalNoMatch: false,
            }),
          }
        }
        if (scenario === 'budget-partial') {
          if (!cursor) {
            return {
              json: literalBody(SNAPSHOT, {
                limit,
                hits: [literalHit('a/budget.txt', 'budget_hit', 1, 1)],
                outcome: 'budget_exhausted',
                budgetReason: 'position_conversions',
                nextCursor: c1,
              }),
            }
          }
          return {
            json: literalBody(SNAPSHOT, {
              limit,
              continuation: true,
              hits: [literalHit('a/budget.txt', 'budget_tail', 2, 1)],
              outcome: 'exhausted',
              nextCursor: null,
            }),
          }
        }
        return {
          json: literalBody(SNAPSHOT, {
            limit,
            hits: [],
            outcome: 'budget_exhausted',
            budgetReason: 'matches_generated',
            nextCursor: null,
          }),
        }
      },
    })

    const start = async (limit = '100') => {
      await page.selectOption('#search-mode', 'literal-paged')
      await page.locator('#literal-page-limit').fill(limit)
      await page.locator('#search').fill('needle')
      await page.locator('#search').press('Enter')
    }

    await openApp(page)
    await start('1')
    await expect(page.locator('.literal-paged-empty')).toBeVisible()
    await expect(page.locator('.literal-paged-empty')).toContainText('global no-match')
    await expect(page.locator('.literal-paged-empty')).toContainText('first-page exhausted')
    await expect(page.locator('.literal-paged-tail-empty')).toHaveCount(0)
    await expect(page.locator('.literal-paged-more')).toHaveCount(0)

    scenario = 'tail-empty'
    await page.locator('#search').press('Enter')
    await expect(page.locator('.literal-paged-hit')).toHaveCount(1)
    await page.locator('.literal-paged-more').click()
    await expect(page.locator('.literal-paged-tail-empty')).toBeVisible()
    await expect(page.locator('.literal-paged-tail-empty')).toContainText('does not prove a global no-match')
    await expect(page.locator('.literal-paged-empty')).toHaveCount(0)
    await expect(page.locator('.literal-paged-more')).toHaveCount(0)

    scenario = 'budget-partial'
    await page.locator('#search').press('Enter')
    await expect(page.locator('.literal-paged-partial')).toBeVisible()
    await expect(page.locator('.literal-paged-partial')).toContainText('position_conversions')
    await expect(page.locator('.literal-paged-partial')).toContainText('not a complete result or total')
    await expect(page.locator('.literal-paged-more')).toBeVisible()
    await page.locator('.literal-paged-more').click()
    await expect(page.locator('.literal-paged-end')).toBeVisible()
    await expect(page.locator('.literal-paged-budget-zero')).toHaveCount(0)

    scenario = 'budget-zero'
    await page.locator('#search').press('Enter')
    await expect(page.locator('.literal-paged-budget-zero')).toBeVisible()
    await expect(page.locator('.literal-paged-budget-zero')).toContainText('matches_generated')
    await expect(page.locator('.literal-paged-budget-zero')).toContainText('not a no-match')
    await expect(page.locator('.literal-paged-budget-zero')).toContainText('Do not loop-retry')
    await expect(page.locator('.literal-paged-more')).toHaveCount(0)
    // No automatic retry/loop after zero-hit budget terminal.
    const count = call
    await page.waitForTimeout(150)
    expect(call).toBe(count)
    expect(count).toBeGreaterThan(0)
  })

  test('mount selected/unresolved scope blocks with zero GET and requires explicit clear; pending scope is preserved', async ({
    page,
  }) => {
    const requests = apiRequests(page)
    await installMocks(page, {})
    await openApp(page)
    await expect(page.locator('#search-mount')).toBeVisible()
    await page.locator('#search').fill('needle')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.hit')).toHaveCount(1)
    await page.locator('#search-mount').selectOption('a')
    await expect(page.locator('.search-scope')).toContainText('Full-text scope: a')
    const scopedUrl = page.url()
    expect(new URL(scopedUrl).searchParams.get('mount')).toBe('a')
    const literalBefore = literalRequests(requests).length

    await page.selectOption('#search-mode', 'literal-paged')
    const block = page.locator('.literal-paged-mount-block')
    await expect(block).toBeVisible()
    await expect(block).toHaveAttribute('data-mount-state', 'selected')
    await expect(block).toContainText('No request was sent')
    await expect(block).toContainText('preserved')
    expect(literalRequests(requests).length).toBe(literalBefore)
    expect(page.url()).toBe(scopedUrl)

    // Returning to Full preserves the selected scope and reissues scoped Full.
    await page.selectOption('#search-mode', 'full')
    await expect(page.locator('.search-scope')).toContainText('Full-text scope: a')
    expect(legacySearchRequests(requests).at(-1)!.url.searchParams.get('mount')).toBe('a')
    expect(page.url()).toBe(scopedUrl)

    // Explicit clear sends exactly one unscoped literal GET.
    await page.selectOption('#search-mode', 'literal-paged')
    await expect(page.locator('.literal-paged-mount-block')).toBeVisible()
    const beforeClear = literalRequests(requests).length
    await page.locator('.literal-paged-mount-clear').click()
    await expect(page.locator('.literal-paged-hit')).toHaveCount(1)
    expect(literalRequests(requests).length).toBe(beforeClear + 1)
    const cleared = literalRequests(requests).at(-1)!
    expect(cleared.url.searchParams.has('mount')).toBe(false)
    expect(cleared.url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(cleared.url.searchParams.get('q')).toBe('needle')
    const clearedUrl = new URL(page.url())
    expect(clearedUrl.searchParams.get('mode')).toBe('literal-paged')
    expect(clearedUrl.searchParams.has('mount')).toBe(false)

    // Unresolved mount intent (unknown mount) blocks with zero literal GET
    // and is only cleared explicitly.
    await page.goto(
      `./?q=needle&mode=full&mount=missing&snapshot_id=${SNAPSHOT}`,
    )
    await expect(page.locator('.search-mount-unavailable')).toBeVisible()
    const beforeUnresolved = literalRequests(requests).length
    await page.selectOption('#search-mode', 'literal-paged')
    await expect(page.locator('.literal-paged-mount-block')).toBeVisible()
    await expect(page.locator('.literal-paged-mount-block')).toHaveAttribute('data-mount-state', 'unresolved')
    expect(literalRequests(requests).length).toBe(beforeUnresolved)
    expect(new URL(page.url()).searchParams.get('mount')).toBe('missing')
    await page.locator('.literal-paged-mount-clear').click()
    await expect(page.locator('.literal-paged-hit')).toHaveCount(1)
    expect(literalRequests(requests).length).toBe(beforeUnresolved + 1)
    expect(new URL(page.url()).searchParams.has('mount')).toBe(false)
  })

  test('pending mount scope blocks literal with zero GET and keeps pending intent for Full', async ({
    page,
  }) => {
    const requests = apiRequests(page)
    let releaseWorkspace!: () => void
    const gate = new Promise<void>((resolve) => {
      releaseWorkspace = resolve
    })
    let workspaceCalls = 0
    await installMocks(page, {
      workspaceGate: async () => {
        workspaceCalls += 1
        if (workspaceCalls === 1) await gate
      },
    })
    await page.goto(
      `./?q=needle&mode=full&mount=a&snapshot_id=${SNAPSHOT}`,
    )
    await expect(page.locator('.search-mount-pending')).toBeVisible()
    await page.selectOption('#search-mode', 'literal-paged')
    await expect(page.locator('.literal-paged-mount-block')).toBeVisible()
    await expect(page.locator('.literal-paged-mount-block')).toHaveAttribute('data-mount-state', 'pending')
    expect(literalRequests(requests)).toHaveLength(0)
    releaseWorkspace()
    await page.waitForTimeout(100)
    expect(literalRequests(requests)).toHaveLength(0)
    await page.selectOption('#search-mode', 'full')
    await expect(page.locator('#search-mount')).toHaveValue('a')
    await expect(page.locator('.search-scope')).toContainText('Full-text scope: a')
    expect(literalRequests(requests)).toHaveLength(0)
  })

  test('invalid limit and capability-disabled pinned URLs fail locally with zero GET', async ({
    page,
  }) => {
    const requests = apiRequests(page)
    await installMocks(page, {})
    await openApp(page)
    await page.selectOption('#search-mode', 'literal-paged')
    await page.locator('#search').fill('needle')
    for (const invalid of ['0', '201', '1.5', '', 'abc']) {
      if (invalid === 'abc') {
        await page.locator('#literal-page-limit').evaluate((el: HTMLInputElement) => {
          el.value = 'abc'
          el.dispatchEvent(new Event('input', { bubbles: true }))
        })
      } else {
        await page.locator('#literal-page-limit').fill(invalid)
      }
      await page.locator('#search').press('Enter')
      await expect(page.locator('.literal-paged-limit-error')).toBeVisible()
      await expect(page.locator('.literal-paged-limit-error')).toContainText('Page limit must be a whole number')
      expect(literalRequests(requests)).toHaveLength(0)
      expect(legacySearchRequests(requests)).toHaveLength(0)
    }
    await expect(page.locator('#literal-page-limit')).toHaveAttribute('aria-invalid', 'true')
    expect(new URL(page.url()).searchParams.has('mode')).toBe(false)

    // Pinned old-generation URL never migrates to CURRENT or sends a literal
    // request; the explicit pinned-unavailable state wins before any search.
    const before = requests.length
    await page.goto(`./?q=needle&mode=literal-paged&snapshot_id=old-pin-A`)
    await expect(page.locator('.snapshot-unavailable')).toBeVisible()
    expect(literalRequests(requests)).toHaveLength(0)
    expect(legacySearchRequests(requests)).toHaveLength(0)
    expect(requests.length).toBe(before + 1) // only the pinned stats probe
  })

  test('stale first/next page responses and edited q/limit/mode stop committing', async ({
    page,
  }) => {
    const requests = apiRequests(page)
    const c1 = forgeCursor(SNAPSHOT, 0, 0, 0, 1)
    let releaseFirst!: () => void
    const firstGate = new Promise<void>((resolve) => {
      releaseFirst = resolve
    })
    let firstStarted!: () => void
    const firstStartedPromise = new Promise<void>((resolve) => {
      firstStarted = resolve
    })
    let releaseNext!: () => void
    const nextGate = new Promise<void>((resolve) => {
      releaseNext = resolve
    })
    let nextStarted!: () => void
    const nextStartedPromise = new Promise<void>((resolve) => {
      nextStarted = resolve
    })
    let nextCalls = 0
    await installMocks(page, {
      literal: async (url) => {
        const cursor = url.searchParams.get('cursor')
        const q = url.searchParams.get('q')
        const limit = Number(url.searchParams.get('limit'))
        if (!cursor && q === 'slow') {
          firstStarted()
          await firstGate
          return {
            json: literalBody(SNAPSHOT, {
              literal: q,
              limit,
              hits: [literalHit('a/slow.txt', 'stale_slow', 1, 1)],
              outcome: 'exhausted',
            }),
          }
        }
        if (!cursor) {
          return {
            json: literalBody(SNAPSHOT, {
              literal: q,
              limit,
              hits: [literalHit('a/fast.txt', 'fast_page', 1, 1)],
              outcome: 'has_more',
              nextCursor: c1,
            }),
          }
        }
        nextCalls += 1
        if (nextCalls === 1) {
          nextStarted()
          await nextGate
          return {
            json: literalBody(SNAPSHOT, {
              literal: q,
              limit,
              continuation: true,
              hits: [literalHit('a/stale-next.txt', 'stale_next', 1, 1)],
              outcome: 'exhausted',
            }),
          }
        }
        return {
          json: literalBody(SNAPSHOT, {
            literal: q,
            limit,
            continuation: true,
            hits: [literalHit('a/fast-next.txt', 'fast_next', 1, 1)],
            outcome: 'exhausted',
          }),
        }
      },
    })
    await openApp(page)
    await page.selectOption('#search-mode', 'literal-paged')
    await page.locator('#literal-page-limit').fill('1')
    await page.locator('#search').fill('slow')
    await page.locator('#search').press('Enter')
    await firstStartedPromise
    await expect(page.locator('.literal-paged-inactive')).toHaveCount(0)
    await page.locator('#search').fill('fast')
    await page.locator('#search').press('Enter')
    releaseFirst()
    await expect(page.locator('.literal-paged-hit .tx')).toHaveText(['fast_page'])
    await page.waitForTimeout(100)
    await expect(page.locator('.literal-paged-hit .tx')).toHaveText(['fast_page'])
    await expect(page.locator('.literal-paged-meta')).toContainText('page 1')
    const fastReq = literalRequests(requests).at(-1)!
    expect(fastReq.url.searchParams.get('q')).toBe('fast')
    expect(fastReq.url.searchParams.get('cursor')).toBeNull()

    // Delayed next page becomes stale if raw q is edited; old page remains
    // visibly inactive and the late response never commits.
    const fastHit = page.locator('.literal-paged-hit')
    await fastHit.waitFor()
    // Re-submit fast to get a fresh session, then start delayed next page.
    await page.locator('#search').fill('fast')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.literal-paged-more')).toBeVisible()
    await page.locator('.literal-paged-more').click()
    await nextStartedPromise
    await expect(page.locator('.literal-paged-more')).toHaveAttribute('aria-busy', 'true')
    await page.locator('#search').fill('fast-edited')
    await expect(page.locator('.literal-paged-inactive')).toBeVisible()
    await expect(page.locator('.literal-paged-more')).toHaveCount(0)
    releaseNext()
    await page.waitForTimeout(100)
    await expect(page.locator('.literal-paged-hit .tx')).toHaveText(['fast_page'])
    await expect(page.locator('.literal-paged-meta')).toContainText('page 1')
    await expect(page.locator('[data-path="a/stale-next.txt"]')).toHaveCount(0)

    // Editing page limit also retires the old continuation with zero new GET.
    await page.locator('#search').fill('fast')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.literal-paged-more')).toBeVisible()
    const beforeLimitEdit = literalRequests(requests).length
    await page.locator('#literal-page-limit').fill('3')
    await expect(page.locator('.literal-paged-inactive')).toBeVisible()
    await expect(page.locator('.literal-paged-more')).toHaveCount(0)
    expect(literalRequests(requests).length).toBe(beforeLimitEdit)

    // Mode switch away retires the old literal continuation; old Full path
    // remains available and no literal fallback happens on empty draft.
    await page.locator('#literal-page-limit').fill('1')
    await page.locator('#search').fill('fast')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.literal-paged-more')).toBeVisible()
    const beforeModeSwitch = literalRequests(requests).length
    await page.selectOption('#search-mode', 'full')
    await expect(page.locator('.literal-paged-more')).toHaveCount(0)
    await expect(page.locator('.literal-paged-hit')).toHaveCount(0)
    expect(literalRequests(requests).length).toBe(beforeModeSwitch)
    await expect(page.locator('.hit')).toHaveCount(1)
    expect(legacySearchRequests(requests).at(-1)!.url.searchParams.get('q')).toBe('fast')
  })

  test('response validation failures and old/legacy shapes keep previous page or explicit error with no fallback', async ({
    page,
  }) => {
    const requests = apiRequests(page)
    const c1 = forgeCursor(SNAPSHOT, 0, 0, 0, 1)
    let step: 'first' | 'second-bad-shape' | 'legacy-shape' | 'html' | 'wrong-pin' = 'first'
    await installMocks(page, {
      literal: () => {
        if (step === 'first') {
          return {
            json: literalBody(SNAPSHOT, {
              limit: 1,
              hits: [literalHit('a/good.txt', 'good_page', 1, 1)],
              outcome: 'has_more',
              nextCursor: c1,
            }),
          }
        }
        if (step === 'second-bad-shape') {
          const bad = literalBody(SNAPSHOT, {
            limit: 1,
            continuation: true,
            hits: [literalHit('a/bad.txt', 'bad_page', 1, 1)],
            outcome: 'exhausted',
          })
          bad.extra = 'forged'
          return { json: bad }
        }
        if (step === 'legacy-shape') {
          return {
            json: legacySearchBody(SNAPSHOT, [legacyHit('a/legacy.txt')]),
          }
        }
        if (step === 'html') {
          return { status: 200, body: '<html>fallback</html>', contentType: 'text/html' }
        }
        const wrongPin = literalBody('other-pin', {
          limit: 1,
          continuation: true,
          hits: [literalHit('a/wrong.txt', 'wrong_pin', 1, 1)],
          outcome: 'exhausted',
        })
        return { json: wrongPin }
      },
    })
    await openApp(page)
    await page.selectOption('#search-mode', 'literal-paged')
    await page.locator('#literal-page-limit').fill('1')
    await page.locator('#search').fill('needle')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.literal-paged-hit .tx')).toHaveText(['good_page'])

    for (const nextStep of ['second-bad-shape', 'legacy-shape', 'html', 'wrong-pin'] as const) {
      step = nextStep
      await page.locator('.literal-paged-more').click()
      const error = page.locator('.literal-paged-next-error')
      await expect(error).toBeVisible()
      await expect(error).toHaveAttribute('role', 'alert')
      await expect(error).toContainText('Keeping page 1 displayed')
      await expect(page.locator('.literal-paged-hit .tx')).toHaveText(['good_page'])
      await expect(page.locator('.literal-paged-meta')).toContainText('page 1')
      await expect(page.locator('.literal-paged-more')).toBeVisible()
      if (nextStep === 'wrong-pin') {
        await expect(error).toHaveAttribute('data-http-status', '409')
        await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
        await expect(page.locator('.literal-paged-more')).toHaveText('Reload required')
        break
      } else {
        await expect(error).toHaveAttribute('data-http-status', '502')
        await expect(error).toHaveAttribute('data-error-code', /literal_paged_/)
      }
      // Reset to good first page for the next negative continuation.
      step = 'first'
      await page.locator('#search').press('Enter')
      await expect(page.locator('.literal-paged-hit .tx')).toHaveText(['good_page'])
    }

    // First-page invalid response is an explicit error state with zero rows
    // and no legacy fallback request.
    step = 'legacy-shape'
    await page.reload()
    await expect(page.locator('#stats')).toContainText('2 files')
    await page.selectOption('#search-mode', 'literal-paged')
    await page.locator('#search').fill('needle')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.literal-paged-error')).toBeVisible()
    await expect(page.locator('.literal-paged-error')).toHaveAttribute('data-http-status', '502')
    await expect(page.locator('.literal-paged-hit')).toHaveCount(0)
    expect(legacySearchRequests(requests).filter((r) => r.url.searchParams.get('q') === 'needle')).toHaveLength(0)
  })

  test('keyboard arrows/Enter opens fixed-snapshot line from literal rows; old Full offset paging unchanged', async ({
    page,
  }) => {
    const requests = apiRequests(page)
    await installMocks(page, {
      literal: () => ({
        json: literalBody(SNAPSHOT, {
          limit: 2,
          hits: [
            literalHit('a/kbd/one.txt', '😀 needle one', 2, 3, {
              start_byte: 20,
              end_byte: 27,
              highlight_start: 3,
              highlight_end: 9,
            }),
            literalHit('a/kbd/two.txt', 'needle two', 5, 4, {
              start_byte: 50,
              end_byte: 56,
              highlight_start: 0,
              highlight_end: 6,
            }),
          ],
          outcome: 'exhausted',
        }),
      }),
      legacySearch: (url, index) => {
        const offset = Number(url.searchParams.get('offset') ?? '0')
        if (index === 1) {
          return {
            json: legacySearchBody(SNAPSHOT, [legacyHit('src/full1.c')], {
              next_offset: 100,
              complete: false,
              truncated: false,
            }),
          }
        }
        return {
          json: legacySearchBody(SNAPSHOT, [legacyHit('src/full2.c')]),
        }
      },
    })
    await openApp(page)
    await page.selectOption('#search-mode', 'literal-paged')
    await page.locator('#literal-page-limit').fill('2')
    await page.locator('#search').fill('needle')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.literal-paged-hit')).toHaveCount(2)
    await page.locator('#search').focus()
    await page.locator('#search').press('ArrowDown')
    await expect(page.locator('.literal-paged-hit').first()).toBeFocused()
    await page.keyboard.press('Enter')
    await expect(page.locator('#filebar')).toContainText('a/kbd/one.txt')
    const fileReq = requests.filter((r) => pathOf(r.url) === '/api/v1/file').at(-1)!
    expect(fileReq.url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(fileReq.url.searchParams.get('path')).toBe('a/kbd/one.txt')
    const urlState = new URL(page.url())
    expect(urlState.searchParams.get('line')).toBe('2')
    expect(urlState.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(urlState.searchParams.has('char')).toBe(false)

    // Old Full search still uses offset Load more unchanged.
    await page.locator('#search').fill('legacy')
    await page.selectOption('#search-mode', 'full')
    await expect(page.locator('.search-more')).toBeVisible()
    await page.locator('.search-more').click()
    await expect(page.locator('.hit')).toHaveCount(2)
    const fullReqs = legacySearchRequests(requests)
    expect(fullReqs.at(-1)!.url.searchParams.get('offset')).toBe('100')
    expect(fullReqs.at(-1)!.url.searchParams.get('mount')).toBeNull()
    await expect(page.locator('.literal-paged-more')).toHaveCount(0)
  })

  test('literal URL restore with a verified mount blocks zero search GET across reload/Back, explicit clear runs one unscoped literal GET, and Full restores the uncleared scope', async ({
    page,
  }) => {
    const requests = apiRequests(page)
    await installMocks(page, {})
    const literalUrl = `./?q=needle&mode=literal-paged&snapshot_id=${SNAPSHOT}&mount=a`
    await page.goto(literalUrl)
    const block = page.locator('.literal-paged-mount-block')
    await expect(block).toBeVisible()
    await expect(block).toHaveAttribute('data-mount-state', 'selected')
    await expect(block).toHaveAttribute('data-requested-mount', 'a')
    await expect(page.locator('#search-mode')).toHaveValue('literal-paged')
    expect(literalRequests(requests)).toHaveLength(0)
    expect(legacySearchRequests(requests)).toHaveLength(0)
    expect(new URL(page.url()).searchParams.get('mount')).toBe('a')
    expect(new URL(page.url()).searchParams.get('mode')).toBe('literal-paged')

    await page.locator('#search').press('Enter')
    await page.waitForTimeout(60)
    await expect(block).toBeVisible()
    expect(literalRequests(requests)).toHaveLength(0)
    expect(legacySearchRequests(requests)).toHaveLength(0)

    await page.reload()
    await expect(page.locator('.literal-paged-mount-block')).toHaveAttribute(
      'data-mount-state',
      'selected',
    )
    expect(literalRequests(requests)).toHaveLength(0)
    expect(legacySearchRequests(requests)).toHaveLength(0)

    // Switching to Full restores the verified scoped intent and issues only
    // the scoped Full GET (no literal GET).
    await page.selectOption('#search-mode', 'full')
    await expect(page.locator('.search-scope')).toContainText('Full-text scope: a')
    const fullReq = legacySearchRequests(requests).at(-1)!
    expect(fullReq.url.searchParams.get('mount')).toBe('a')
    expect(fullReq.url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(fullReq.url.searchParams.get('scope_evidence')).toBe('1')
    expect(literalRequests(requests)).toHaveLength(0)
    const fullUrl = new URL(page.url())
    expect(fullUrl.searchParams.get('mount')).toBe('a')
    expect(fullUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

    // Back to the literal URL still blocks with zero new search GET.
    const legacyBeforeBack = legacySearchRequests(requests).length
    await page.goBack()
    await expect(page.locator('.literal-paged-mount-block')).toHaveAttribute(
      'data-mount-state',
      'selected',
    )
    expect(literalRequests(requests)).toHaveLength(0)
    expect(legacySearchRequests(requests).length).toBe(legacyBeforeBack)

    await page.locator('.literal-paged-mount-clear').click()
    await expect(page.locator('.literal-paged-hit')).toHaveCount(1)
    expect(literalRequests(requests)).toHaveLength(1)
    const clearedReq = literalRequests(requests)[0]
    expect(clearedReq.url.searchParams.has('mount')).toBe(false)
    expect(clearedReq.url.searchParams.get('q')).toBe('needle')
    expect(clearedReq.url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    const clearedUrl = new URL(page.url())
    expect(clearedUrl.searchParams.get('mode')).toBe('literal-paged')
    expect(clearedUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(clearedUrl.searchParams.has('mount')).toBe(false)
  })

  test('literal URL restore with unknown or empty mount blocks zero GET and switching Full preserves unresolved scope', async ({
    page,
  }) => {
    const requests = apiRequests(page)
    await installMocks(page, {})
    await page.goto(
      `./?q=needle&mode=literal-paged&snapshot_id=${SNAPSHOT}&mount=missing`,
    )
    const unresolved = page.locator('.literal-paged-mount-block')
    await expect(unresolved).toHaveAttribute('data-mount-state', 'unresolved')
    await expect(unresolved).toHaveAttribute('data-requested-mount', 'missing')
    expect(literalRequests(requests)).toHaveLength(0)
    expect(legacySearchRequests(requests)).toHaveLength(0)

    await page.selectOption('#search-mode', 'full')
    const fullPrompt = page.locator('.search-mount-unavailable')
    await expect(fullPrompt).toBeVisible()
    await expect(fullPrompt).toContainText('missing')
    expect(literalRequests(requests)).toHaveLength(0)
    expect(legacySearchRequests(requests)).toHaveLength(0)
    const fullPromptUrl = new URL(page.url())
    expect(fullPromptUrl.searchParams.has('mode')).toBe(false)
    expect(fullPromptUrl.searchParams.get('mount')).toBe('missing')
    expect(fullPromptUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)

    await page.goto(
      `./?q=needle&mode=literal-paged&snapshot_id=${SNAPSHOT}&mount=`,
    )
    const emptyBlock = page.locator('.literal-paged-mount-block')
    await expect(emptyBlock).toHaveAttribute('data-mount-state', 'unresolved')
    await expect(emptyBlock).toHaveAttribute('data-requested-mount', '')
    expect(literalRequests(requests)).toHaveLength(0)
    expect(legacySearchRequests(requests)).toHaveLength(0)
    await page.locator('#search').press('Enter')
    await page.waitForTimeout(60)
    expect(literalRequests(requests)).toHaveLength(0)

    await page.locator('.literal-paged-mount-clear').click()
    await expect(page.locator('.literal-paged-hit')).toHaveCount(1)
    expect(literalRequests(requests)).toHaveLength(1)
    expect(literalRequests(requests)[0].url.searchParams.has('mount')).toBe(false)
    expect(new URL(page.url()).searchParams.has('mount')).toBe(false)
  })

  test('literal URL mount pending verification switched to Full restores scoped Full exactly once with zero literal GET', async ({
    page,
  }) => {
    const requests = apiRequests(page)
    let gateEnabled = false
    let releaseGate: (() => void) | null = null
    let gatePromise = Promise.resolve()
    await installMocks(page, {
      workspaceGate: async () => {
        if (gateEnabled) await gatePromise
      },
    })
    gateEnabled = true
    gatePromise = new Promise<void>((resolve) => {
      releaseGate = resolve
    })
    await page.goto(
      `./?q=needle&mode=literal-paged&snapshot_id=${SNAPSHOT}&mount=a`,
    )
    const block = page.locator('.literal-paged-mount-block')
    await expect(block).toHaveAttribute('data-mount-state', 'pending')
    expect(literalRequests(requests)).toHaveLength(0)
    expect(legacySearchRequests(requests)).toHaveLength(0)

    await page.selectOption('#search-mode', 'full')
    expect(literalRequests(requests)).toHaveLength(0)
    expect(legacySearchRequests(requests)).toHaveLength(0)
    releaseGate?.()
    await expect(page.locator('.search-scope')).toContainText('Full-text scope: a')
    const fullReq = legacySearchRequests(requests).at(-1)!
    expect(fullReq.url.searchParams.get('mount')).toBe('a')
    expect(fullReq.url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(fullReq.url.searchParams.get('scope_evidence')).toBe('1')
    expect(literalRequests(requests)).toHaveLength(0)
    const url = new URL(page.url())
    expect(url.searchParams.get('mount')).toBe('a')
    expect(url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
  })

  test('missing or empty snapshot_id literal URL shows explicit pin prompt; Enter/refresh/Back/Forward cannot bypass until explicit loaded action one GET', async ({
    page,
  }) => {
    const requests = apiRequests(page)
    await installMocks(page, {})
    await page.goto('./?q=needle&mode=literal-paged')
    const prompt = page.locator('.literal-paged-pin-required')
    await expect(prompt).toBeVisible()
    await expect(prompt).toHaveAttribute('data-pin-reason', 'missing')
    await expect(page.locator('#search-mode')).toHaveValue('literal-paged')
    expect(literalRequests(requests)).toHaveLength(0)
    expect(legacySearchRequests(requests)).toHaveLength(0)

    // Enter must not implicitly bind the loaded/current snapshot.
    await page.locator('#search').press('Enter')
    await page.waitForTimeout(60)
    await expect(prompt).toBeVisible()
    expect(literalRequests(requests)).toHaveLength(0)

    // Refresh keeps the explicit pin prompt with zero literal GET.
    await page.reload()
    await expect(page.locator('.literal-paged-pin-required')).toHaveAttribute(
      'data-pin-reason',
      'missing',
    )
    expect(literalRequests(requests)).toHaveLength(0)
    expect(legacySearchRequests(requests)).toHaveLength(0)

    // Explicit user action writes the exact pin and issues exactly one first
    // page GET.
    const explicitResponse = page.waitForResponse(
      (response) =>
        pathOf(new URL(response.url())) === ENDPOINT &&
        response.request().method() === 'GET',
    )
    await page.locator('.literal-paged-use-loaded-pin').click()
    const explicit = await explicitResponse
    expect(explicit.status()).toBe(200)
    expect(literalRequests(requests)).toHaveLength(1)
    const explicitReq = literalRequests(requests)[0]
    expect(explicitReq.url.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(explicitReq.url.searchParams.get('q')).toBe('needle')
    expect(explicitReq.url.searchParams.get('limit')).toBe('100')
    expect(explicitReq.url.searchParams.has('cursor')).toBe(false)
    await expect(page.locator('.literal-paged-hit')).toHaveCount(1)
    const explicitUrl = new URL(page.url())
    expect(explicitUrl.searchParams.get('mode')).toBe('literal-paged')
    expect(explicitUrl.searchParams.get('q')).toBe('needle')
    expect(explicitUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(explicitUrl.searchParams.has('cursor')).toBe(false)

    // Back to the missing-pin URL restores the prompt with zero new GET.
    await page.goBack()
    await expect(page.locator('.literal-paged-pin-required')).toHaveAttribute(
      'data-pin-reason',
      'missing',
    )
    expect(literalRequests(requests)).toHaveLength(1)
    await page.locator('#search').press('Enter')
    await page.waitForTimeout(60)
    expect(literalRequests(requests)).toHaveLength(1)

    // Forward to the explicit-pin entry restores first page with one GET.
    const forwardResponse = page.waitForResponse(
      (response) =>
        pathOf(new URL(response.url())) === ENDPOINT &&
        response.request().method() === 'GET',
    )
    await page.goForward()
    const forward = await forwardResponse
    expect(forward.status()).toBe(200)
    expect(literalRequests(requests)).toHaveLength(2)
    expect(literalRequests(requests).at(-1)!.url.searchParams.get('snapshot_id')).toBe(
      SNAPSHOT,
    )
    expect(literalRequests(requests).at(-1)!.url.searchParams.has('cursor')).toBe(
      false,
    )
    await expect(page.locator('.literal-paged-hit')).toHaveCount(1)

    // Refresh of the explicit-pin URL starts first page, no cursor.
    const reloadResponse = page.waitForResponse(
      (response) =>
        pathOf(new URL(response.url())) === ENDPOINT &&
        response.request().method() === 'GET',
    )
    await page.reload()
    expect((await reloadResponse).status()).toBe(200)
    expect(literalRequests(requests)).toHaveLength(3)
    expect(literalRequests(requests).at(-1)!.url.searchParams.get('snapshot_id')).toBe(
      SNAPSHOT,
    )
    expect(literalRequests(requests).at(-1)!.url.searchParams.has('cursor')).toBe(
      false,
    )

    // Explicit empty snapshot_id has its own prompt reason and zero GET.
    await page.goto(`./?q=needle&mode=literal-paged&snapshot_id=`)
    await expect(page.locator('.literal-paged-pin-required')).toHaveAttribute(
      'data-pin-reason',
      'empty',
    )
    expect(literalRequests(requests)).toHaveLength(3)
    await page.locator('#search').press('Enter')
    await page.waitForTimeout(60)
    await page.reload()
    await expect(page.locator('.literal-paged-pin-required')).toHaveAttribute(
      'data-pin-reason',
      'empty',
    )
    expect(literalRequests(requests)).toHaveLength(3)
    const emptyExplicitResponse = page.waitForResponse(
      (response) =>
        pathOf(new URL(response.url())) === ENDPOINT &&
        response.request().method() === 'GET',
    )
    await page.locator('.literal-paged-use-loaded-pin').click()
    expect((await emptyExplicitResponse).status()).toBe(200)
    expect(literalRequests(requests)).toHaveLength(4)
    expect(literalRequests(requests).at(-1)!.url.searchParams.get('snapshot_id')).toBe(
      SNAPSHOT,
    )
    expect(new URL(page.url()).searchParams.get('snapshot_id')).toBe(SNAPSHOT)

    // Missing pin + mount keeps the mount intent: explicit pin action writes
    // the pin but still blocks mount with zero literal GET; only literal
    // Clear sends one unscoped first page.
    await page.goto(`./?q=needle&mode=literal-paged&mount=a`)
    await expect(page.locator('.literal-paged-pin-required')).toHaveAttribute(
      'data-pin-reason',
      'missing',
    )
    expect(literalRequests(requests)).toHaveLength(4)
    await page.locator('.literal-paged-use-loaded-pin').click()
    const pinnedMountBlock = page.locator('.literal-paged-mount-block')
    await expect(pinnedMountBlock).toHaveAttribute('data-mount-state', 'selected')
    expect(literalRequests(requests)).toHaveLength(4)
    const pinnedMountUrl = new URL(page.url())
    expect(pinnedMountUrl.searchParams.get('snapshot_id')).toBe(SNAPSHOT)
    expect(pinnedMountUrl.searchParams.get('mount')).toBe('a')
    await page.locator('.literal-paged-mount-clear').click()
    await expect(page.locator('.literal-paged-hit')).toHaveCount(1)
    expect(literalRequests(requests)).toHaveLength(5)
    expect(literalRequests(requests).at(-1)!.url.searchParams.has('mount')).toBe(
      false,
    )

    // Old pin URL still fails closed as pinned-unavailable with zero literal
    // GET (never rebinds to loaded).
    await page.goto(`./?q=needle&mode=literal-paged&snapshot_id=old-pin-A`)
    await expect(page.locator('.snapshot-unavailable')).toBeVisible()
    expect(literalRequests(requests)).toHaveLength(5)
  })
})
