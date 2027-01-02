// Pure closed-contract validator and capability gate for #315
// GET /api/v1/search/literal consumed by the explicit Web Literal (paged)
// mode (#317). Mirrors the client-provable parts of
// tools/test_api_v1_schema.py check_search_literal_data_semantics without
// reimplementing the backend literal matcher or parsing the opaque input
// cursor.

export const LITERAL_PAGED_ENDPOINT = '/api/v1/search/literal'
export const LITERAL_PAGED_DEFAULT_LIMIT = 100
export const LITERAL_PAGED_MAX_LIMIT = 200
export const LITERAL_PAGED_LITERAL_MAX_BYTES = 4096
export const LITERAL_PAGED_CURSOR_MAX_BYTES = 4096
export const LITERAL_PAGED_CURSOR_VERSION = 1
export const LITERAL_PAGED_RESPONSE_BYTES_MAX = 2_097_152
export const LITERAL_PAGED_ALGORITHM =
  'fixed_snapshot_literal_fulltext_resumable_regex_v1'

export const LITERAL_PAGED_BUDGET_MAX = {
  max_candidate_metadata_files: 100_000,
  max_candidate_metadata_bytes: 67_108_864,
  max_content_read_bytes: 536_870_912,
  max_regex_evaluated_bytes: 536_870_912,
  max_matches_generated: 1_000_000,
  max_position_conversions: 200,
  max_line_table_bytes: 536_870_912,
} as const

export const LITERAL_PAGED_BUDGET_KINDS = [
  'candidate_metadata_files',
  'candidate_metadata_bytes',
  'content_read_bytes',
  'regex_evaluated_bytes',
  'matches_generated',
  'position_conversions',
  'line_table_bytes',
] as const

export type LiteralPagedOutcome = 'exhausted' | 'has_more' | 'budget_exhausted'
export type LiteralPagedPatternKind = 'substring' | 'phrase'
export type LiteralPagedBudgetKind = (typeof LITERAL_PAGED_BUDGET_KINDS)[number]

export interface LiteralPagedHit {
  path: string
  kind: 'match'
  text: string
  start_byte: number
  end_byte: number
  line: number
  col: number
  highlight_start: number | null
  highlight_end: number | null
}

export interface LiteralPagedCoordinates {
  byte_offset_unit: 'utf8_bytes'
  byte_offset_base: 0
  byte_range: 'half_open'
  line_base: 1
  column_unit: 'utf8_bytes'
  column_base: 1
  highlight_unit: 'utf16_code_units'
  highlight_base: 0
}

export interface LiteralPagedWork {
  algorithm: typeof LITERAL_PAGED_ALGORITHM
  cursor_version: typeof LITERAL_PAGED_CURSOR_VERSION
  limit: number
  full_scan: boolean
  non_ascii_superset_applied: boolean
  candidate_planner_runs: 1
  candidate_files: number
  candidate_order_rank_lookups: number
  candidate_order_sorted_files: number
  candidate_metadata_files: number
  candidate_metadata_bytes: number
  scanned_files: number
  content_read_files: number
  content_read_bytes: number
  content_decoded_bytes: number
  regex_evaluated_bytes: number
  matches_generated: number
  position_conversions: number
  line_table_builds: number
  line_table_bytes: number
  entries_returned: number
  recomputed_previous_page_hits: 0
  budget_exhausted_kind: LiteralPagedBudgetKind | null
}

export interface LiteralPagedResponse {
  snapshot_id: string
  literal: string
  pattern_kind: LiteralPagedPatternKind
  case_sensitive: boolean
  limit: number
  continuation: boolean
  global_no_match: boolean
  hits: LiteralPagedHit[]
  outcome: LiteralPagedOutcome
  next_cursor: string | null
  continuable: boolean
  budget_exhausted_reason: LiteralPagedBudgetKind | null
  coordinates: LiteralPagedCoordinates
  work: LiteralPagedWork
}

export interface LiteralPagedExpectation {
  snapshotId: string
  limit: number
  requestedCursor: string | null
  /** Input cursors already consumed successfully in this manual session.
   * A response may replay the same advanced next_cursor for the same input
   * request (legal same-request replay); it may not return a cursor that was
   * already consumed as a prior input or echo the current input cursor. */
  consumedCursors?: ReadonlySet<string>
}

export type LiteralPagedResponseErrorCode =
  | 'snapshot_mismatch'
  | 'response_mismatch'

export class LiteralPagedResponseError extends Error {
  readonly code: LiteralPagedResponseErrorCode

  constructor(code: LiteralPagedResponseErrorCode, message: string) {
    super(message)
    this.name = 'LiteralPagedResponseError'
    this.code = code
  }
}

export interface LiteralPagedCapabilityCheck {
  available: boolean
  issue: string | null
}

const TOP_FIELDS = [
  'snapshot_id',
  'literal',
  'pattern_kind',
  'case_sensitive',
  'limit',
  'continuation',
  'global_no_match',
  'hits',
  'outcome',
  'next_cursor',
  'continuable',
  'budget_exhausted_reason',
  'coordinates',
  'work',
] as const

const HIT_FIELDS = [
  'path',
  'kind',
  'text',
  'start_byte',
  'end_byte',
  'line',
  'col',
  'highlight_start',
  'highlight_end',
] as const

const COORDINATE_FIELDS = [
  'byte_offset_unit',
  'byte_offset_base',
  'byte_range',
  'line_base',
  'column_unit',
  'column_base',
  'highlight_unit',
  'highlight_base',
] as const

const WORK_FIELDS = [
  'algorithm',
  'cursor_version',
  'limit',
  'full_scan',
  'non_ascii_superset_applied',
  'candidate_planner_runs',
  'candidate_files',
  'candidate_order_rank_lookups',
  'candidate_order_sorted_files',
  'candidate_metadata_files',
  'candidate_metadata_bytes',
  'scanned_files',
  'content_read_files',
  'content_read_bytes',
  'content_decoded_bytes',
  'regex_evaluated_bytes',
  'matches_generated',
  'position_conversions',
  'line_table_builds',
  'line_table_bytes',
  'entries_returned',
  'recomputed_previous_page_hits',
  'budget_exhausted_kind',
] as const

const BUDGET_FIELDS = [
  'max_candidate_metadata_files',
  'max_candidate_metadata_bytes',
  'max_content_read_bytes',
  'max_regex_evaluated_bytes',
  'max_matches_generated',
  'max_position_conversions',
  'max_line_table_bytes',
] as const

const CAPABILITY_DETAIL_FIELDS = [
  'enabled',
  'endpoint',
  'http_only_opt_in',
  'retained_router_supported',
  'limit_default',
  'limit_max',
  'literal_max_bytes',
  'cursor_max_bytes',
  'cursor_version',
  'response_bytes_max',
  'budgets_caller_adjustable',
  'budget',
  'outcomes',
  'cursor_binding',
  'limitation',
] as const

const EXPECTED_OUTCOMES = ['exhausted', 'has_more', 'budget_exhausted'] as const
const EXPECTED_CURSOR_BINDING = [
  'snapshot_id',
  'literal',
  'pattern_kind',
  'case_sensitive',
  'cursor_version',
] as const

const FIXED_COORDINATES: LiteralPagedCoordinates = {
  byte_offset_unit: 'utf8_bytes',
  byte_offset_base: 0,
  byte_range: 'half_open',
  line_base: 1,
  column_unit: 'utf8_bytes',
  column_base: 1,
  highlight_unit: 'utf16_code_units',
  highlight_base: 0,
}

const U32_MAX = 0xffff_ffff
const U64_MAX = 18_446_744_073_709_551_615n
const encoder = new TextEncoder()

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function hasExactKeys(
  value: Record<string, unknown>,
  keys: readonly string[],
): boolean {
  const actual = Object.keys(value)
  return (
    actual.length === keys.length &&
    keys.every((key) => Object.prototype.hasOwnProperty.call(value, key))
  )
}

function isValidUtf8Text(value: string): boolean {
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index)
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = value.charCodeAt(index + 1)
      if (!(next >= 0xdc00 && next <= 0xdfff)) return false
      index += 1
    } else if (code >= 0xdc00 && code <= 0xdfff) {
      return false
    }
  }
  return true
}

function fail(
  message: string,
  code: LiteralPagedResponseErrorCode = 'response_mismatch',
): never {
  throw new LiteralPagedResponseError(code, message)
}

function requireUtf8String(value: unknown, label: string): string {
  if (typeof value !== 'string' || !isValidUtf8Text(value)) {
    fail(`literal search ${label} must be a UTF-8 string`)
  }
  return value
}

function requireString(value: unknown, label: string): string {
  if (typeof value !== 'string') {
    fail(`literal search ${label} must be a string`)
  }
  return value
}

function requireBoolean(value: unknown, label: string): boolean {
  if (typeof value !== 'boolean') {
    fail(`literal search ${label} must be boolean`)
  }
  return value
}

function requireInt(
  value: unknown,
  label: string,
  minimum: number,
  maximum: number,
): number {
  if (
    typeof value !== 'number' ||
    !Number.isSafeInteger(value) ||
    value < minimum ||
    value > maximum
  ) {
    fail(
      `literal search ${label} must be a safe integer in ${minimum}..=${maximum}`,
    )
  }
  return value
}

function requireU64Counter(value: unknown, label: string): number {
  return requireInt(value, label, 0, Number.MAX_SAFE_INTEGER)
}

function compareUtf8Bytes(left: Uint8Array, right: Uint8Array): number {
  const length = Math.min(left.length, right.length)
  for (let index = 0; index < length; index += 1) {
    if (left[index] !== right[index]) return left[index] - right[index]
  }
  return left.length - right.length
}

function hexBytes(input: Uint8Array): string {
  let out = ''
  for (const byte of input) out += byte.toString(16).padStart(2, '0')
  return out
}

function parseCanonicalU64(text: string, label: string): bigint {
  if (!/^(?:0|[1-9][0-9]*)$/.test(text)) {
    fail(`literal search next_cursor ${label} is not canonical decimal`)
  }
  const value = BigInt(text)
  if (value > U64_MAX) {
    fail(`literal search next_cursor ${label} exceeds u64`)
  }
  return value
}

function validateNextCursor(
  token: string,
  snapshotId: string,
  patternKind: LiteralPagedPatternKind,
  caseSensitive: boolean,
  requestedCursor: string | null,
  consumedCursors: ReadonlySet<string> | undefined,
): void {
  if (
    token.length === 0 ||
    token.length > LITERAL_PAGED_CURSOR_MAX_BYTES ||
    !/^[\x21-\x7e]+$/.test(token)
  ) {
    fail(
      'literal search next_cursor must be a non-empty ASCII token of at most 4096 bytes',
    )
  }
  const parts = token.split('.')
  if (parts.length !== 10 || parts[0] !== 'lsf1') {
    fail('literal search next_cursor does not match the lsf1 token format')
  }
  const expectedPinHex = hexBytes(encoder.encode(snapshotId))
  if (parts[1] !== expectedPinHex) {
    fail('literal search next_cursor pin binding does not match snapshot_id')
  }
  if (
    !/^[0-9a-f]{64}$/.test(parts[2]) ||
    !/^[0-9a-f]{64}$/.test(parts[9])
  ) {
    fail('literal search next_cursor hash/checksum shape is malformed')
  }
  const expectedKind = patternKind === 'phrase' ? 'p' : 's'
  const expectedCase = caseSensitive ? '1' : '0'
  if (parts[3] !== expectedKind || parts[4] !== expectedCase) {
    fail(
      'literal search next_cursor pattern_kind/case binding disagrees with response',
    )
  }
  const fromRank = parseCanonicalU64(parts[5], 'from_rank')
  const fromByte = parseCanonicalU64(parts[6], 'from_byte')
  const nextRank = parseCanonicalU64(parts[7], 'next_rank')
  const nextByte = parseCanonicalU64(parts[8], 'next_byte')
  if (nextRank < fromRank || (nextRank === fromRank && nextByte <= fromByte)) {
    fail('literal search next_cursor scan position does not advance strictly')
  }
  // Compare the raw opaque input token without parsing it (#316 shape).
  if (requestedCursor !== null && token === requestedCursor) {
    fail(
      'literal search next_cursor repeated the input cursor instead of advancing',
    )
  }
  if (consumedCursors?.has(token)) {
    fail(
      'literal search next_cursor repeated an earlier consumed cursor; refusing a continuation loop',
    )
  }
}

function validateHit(raw: unknown, index: number): LiteralPagedHit {
  if (!isRecord(raw)) fail(`literal search hits[${index}] is not an object`)
  if (!hasExactKeys(raw, HIT_FIELDS)) {
    fail(
      `literal search hits[${index}] does not have the closed nine-field hit shape`,
    )
  }
  const path = requireUtf8String(raw.path, `hits[${index}].path`)
  if (path.length === 0) {
    fail(`literal search hits[${index}].path must be non-empty`)
  }
  if (requireString(raw.kind, `hits[${index}].kind`) !== 'match') {
    fail(`literal search hits[${index}].kind must be match`)
  }
  const text = requireUtf8String(raw.text, `hits[${index}].text`)
  const startByte = requireInt(
    raw.start_byte,
    `hits[${index}].start_byte`,
    0,
    U32_MAX,
  )
  const endByte = requireInt(
    raw.end_byte,
    `hits[${index}].end_byte`,
    0,
    U32_MAX,
  )
  if (startByte >= endByte) {
    fail(
      `literal search hits[${index}] must satisfy start_byte < end_byte (non-empty half-open byte range)`,
    )
  }
  const line = requireInt(raw.line, `hits[${index}].line`, 1, U32_MAX)
  const col = requireInt(raw.col, `hits[${index}].col`, 1, U32_MAX)
  const highlightStartRaw = raw.highlight_start
  const highlightEndRaw = raw.highlight_end
  let highlightStart: number | null
  let highlightEnd: number | null
  if (highlightStartRaw === null && highlightEndRaw === null) {
    highlightStart = null
    highlightEnd = null
  } else {
    if (highlightStartRaw === null || highlightEndRaw === null) {
      fail(
        `literal search hits[${index}] highlight_start/highlight_end must be both null or both integers`,
      )
    }
    highlightStart = requireInt(
      highlightStartRaw,
      `hits[${index}].highlight_start`,
      0,
      U32_MAX,
    )
    highlightEnd = requireInt(
      highlightEndRaw,
      `hits[${index}].highlight_end`,
      0,
      U32_MAX,
    )
    if (highlightStart >= highlightEnd) {
      fail(
        `literal search hits[${index}] highlight_start must be < highlight_end`,
      )
    }
    if (highlightEnd > text.length) {
      fail(
        `literal search hits[${index}] highlight_end exceeds snippet UTF-16 units`,
      )
    }
  }
  return {
    path,
    kind: 'match',
    text,
    start_byte: startByte,
    end_byte: endByte,
    line,
    col,
    highlight_start: highlightStart,
    highlight_end: highlightEnd,
  }
}

function validateCoordinates(raw: unknown): LiteralPagedCoordinates {
  if (!isRecord(raw)) fail('literal search coordinates must be an object')
  if (!hasExactKeys(raw, COORDINATE_FIELDS)) {
    fail('literal search coordinates does not have the closed eight-field shape')
  }
  if (
    requireString(raw.byte_offset_unit, 'coordinates.byte_offset_unit') !==
      FIXED_COORDINATES.byte_offset_unit ||
    requireString(raw.byte_range, 'coordinates.byte_range') !==
      FIXED_COORDINATES.byte_range ||
    requireString(raw.column_unit, 'coordinates.column_unit') !==
      FIXED_COORDINATES.column_unit ||
    requireString(raw.highlight_unit, 'coordinates.highlight_unit') !==
      FIXED_COORDINATES.highlight_unit ||
    requireInt(
      raw.byte_offset_base,
      'coordinates.byte_offset_base',
      0,
      U32_MAX,
    ) !== FIXED_COORDINATES.byte_offset_base ||
    requireInt(raw.line_base, 'coordinates.line_base', 0, U32_MAX) !==
      FIXED_COORDINATES.line_base ||
    requireInt(raw.column_base, 'coordinates.column_base', 0, U32_MAX) !==
      FIXED_COORDINATES.column_base ||
    requireInt(raw.highlight_base, 'coordinates.highlight_base', 0, U32_MAX) !==
      FIXED_COORDINATES.highlight_base
  ) {
    fail(
      'literal search coordinates do not match the fixed UTF-8 byte / UTF-16 highlight contract',
    )
  }
  return { ...FIXED_COORDINATES }
}

function validateBudgetKind(
  value: unknown,
  label: string,
): LiteralPagedBudgetKind | null {
  if (value === null) return null
  if (
    typeof value === 'string' &&
    (LITERAL_PAGED_BUDGET_KINDS as readonly string[]).includes(value)
  ) {
    return value as LiteralPagedBudgetKind
  }
  fail(`literal search ${label} has an invalid budget kind`)
}

function validateWork(
  raw: unknown,
  limit: number,
  hitsLength: number,
  outcome: LiteralPagedOutcome,
  budgetReason: LiteralPagedBudgetKind | null,
): LiteralPagedWork {
  if (!isRecord(raw)) fail('literal search work must be an object')
  if (!hasExactKeys(raw, WORK_FIELDS)) {
    fail('literal search work does not have the closed 23-field shape')
  }
  if (requireString(raw.algorithm, 'work.algorithm') !== LITERAL_PAGED_ALGORITHM) {
    fail('literal search work.algorithm mismatch')
  }
  if (
    requireInt(raw.cursor_version, 'work.cursor_version', 0, U32_MAX) !==
    LITERAL_PAGED_CURSOR_VERSION
  ) {
    fail('literal search work.cursor_version must be 1')
  }
  if (requireInt(raw.limit, 'work.limit', 1, LITERAL_PAGED_MAX_LIMIT) !== limit) {
    fail('literal search work.limit must equal response limit')
  }
  const fullScan = requireBoolean(raw.full_scan, 'work.full_scan')
  const nonAsciiSupersetApplied = requireBoolean(
    raw.non_ascii_superset_applied,
    'work.non_ascii_superset_applied',
  )
  if (
    requireInt(
      raw.candidate_planner_runs,
      'work.candidate_planner_runs',
      0,
      U32_MAX,
    ) !== 1
  ) {
    fail('literal search work.candidate_planner_runs must be 1')
  }
  const candidateFiles = requireU64Counter(
    raw.candidate_files,
    'work.candidate_files',
  )
  const candidateOrderRankLookups = requireU64Counter(
    raw.candidate_order_rank_lookups,
    'work.candidate_order_rank_lookups',
  )
  const candidateOrderSortedFiles = requireU64Counter(
    raw.candidate_order_sorted_files,
    'work.candidate_order_sorted_files',
  )
  const candidateMetadataFiles = requireU64Counter(
    raw.candidate_metadata_files,
    'work.candidate_metadata_files',
  )
  const candidateMetadataBytes = requireU64Counter(
    raw.candidate_metadata_bytes,
    'work.candidate_metadata_bytes',
  )
  const scannedFiles = requireU64Counter(raw.scanned_files, 'work.scanned_files')
  const contentReadFiles = requireU64Counter(
    raw.content_read_files,
    'work.content_read_files',
  )
  const contentReadBytes = requireU64Counter(
    raw.content_read_bytes,
    'work.content_read_bytes',
  )
  const contentDecodedBytes = requireU64Counter(
    raw.content_decoded_bytes,
    'work.content_decoded_bytes',
  )
  const regexEvaluatedBytes = requireU64Counter(
    raw.regex_evaluated_bytes,
    'work.regex_evaluated_bytes',
  )
  const matchesGenerated = requireU64Counter(
    raw.matches_generated,
    'work.matches_generated',
  )
  const positionConversions = requireU64Counter(
    raw.position_conversions,
    'work.position_conversions',
  )
  const lineTableBuilds = requireU64Counter(
    raw.line_table_builds,
    'work.line_table_builds',
  )
  const lineTableBytes = requireU64Counter(
    raw.line_table_bytes,
    'work.line_table_bytes',
  )
  const entriesReturned = requireU64Counter(
    raw.entries_returned,
    'work.entries_returned',
  )
  const recomputedPreviousPageHits = requireU64Counter(
    raw.recomputed_previous_page_hits,
    'work.recomputed_previous_page_hits',
  )
  const workBudgetKind = validateBudgetKind(
    raw.budget_exhausted_kind,
    'work.budget_exhausted_kind',
  )
  if (entriesReturned !== hitsLength || positionConversions !== hitsLength) {
    fail(
      'literal search work.entries_returned and work.position_conversions must equal hits length',
    )
  }
  if (recomputedPreviousPageHits !== 0) {
    fail('literal search work.recomputed_previous_page_hits must be 0')
  }
  if (
    candidateMetadataFiles > candidateFiles ||
    scannedFiles > candidateMetadataFiles ||
    contentReadFiles > scannedFiles ||
    lineTableBuilds > contentReadFiles ||
    positionConversions > matchesGenerated ||
    regexEvaluatedBytes > contentDecodedBytes
  ) {
    fail('literal search work counters violate monotonic invariants')
  }
  if (
    candidateMetadataFiles > LITERAL_PAGED_BUDGET_MAX.max_candidate_metadata_files ||
    candidateMetadataBytes > LITERAL_PAGED_BUDGET_MAX.max_candidate_metadata_bytes ||
    contentReadBytes > LITERAL_PAGED_BUDGET_MAX.max_content_read_bytes ||
    contentDecodedBytes > LITERAL_PAGED_BUDGET_MAX.max_content_read_bytes ||
    regexEvaluatedBytes > LITERAL_PAGED_BUDGET_MAX.max_regex_evaluated_bytes ||
    matchesGenerated > LITERAL_PAGED_BUDGET_MAX.max_matches_generated ||
    positionConversions > LITERAL_PAGED_BUDGET_MAX.max_position_conversions ||
    lineTableBytes > LITERAL_PAGED_BUDGET_MAX.max_line_table_bytes
  ) {
    fail('literal search work counters exceed the fixed server per-page budgets')
  }
  if (outcome === 'budget_exhausted') {
    if (workBudgetKind !== budgetReason) {
      fail(
        'literal search work.budget_exhausted_kind must equal budget_exhausted_reason',
      )
    }
  } else if (workBudgetKind !== null) {
    fail(
      'literal search work.budget_exhausted_kind must be null unless outcome=budget_exhausted',
    )
  }
  return {
    algorithm: LITERAL_PAGED_ALGORITHM,
    cursor_version: LITERAL_PAGED_CURSOR_VERSION,
    limit,
    full_scan: fullScan,
    non_ascii_superset_applied: nonAsciiSupersetApplied,
    candidate_planner_runs: 1,
    candidate_files: candidateFiles,
    candidate_order_rank_lookups: candidateOrderRankLookups,
    candidate_order_sorted_files: candidateOrderSortedFiles,
    candidate_metadata_files: candidateMetadataFiles,
    candidate_metadata_bytes: candidateMetadataBytes,
    scanned_files: scannedFiles,
    content_read_files: contentReadFiles,
    content_read_bytes: contentReadBytes,
    content_decoded_bytes: contentDecodedBytes,
    regex_evaluated_bytes: regexEvaluatedBytes,
    matches_generated: matchesGenerated,
    position_conversions: positionConversions,
    line_table_builds: lineTableBuilds,
    line_table_bytes: lineTableBytes,
    entries_returned: entriesReturned,
    recomputed_previous_page_hits: 0,
    budget_exhausted_kind: workBudgetKind,
  }
}

export function validateLiteralPagedResponse(
  raw: unknown,
  expected: LiteralPagedExpectation,
): LiteralPagedResponse {
  if (!isRecord(raw)) fail('literal search response is not an object')
  if (!hasExactKeys(raw, TOP_FIELDS)) {
    fail(
      'literal search response fields do not match the closed 14-field #315 contract',
    )
  }
  const snapshotId = requireUtf8String(raw.snapshot_id, 'snapshot_id')
  if (
    !snapshotId ||
    snapshotId === '.' ||
    snapshotId === '..' ||
    /[/\\:\u0000]/.test(snapshotId)
  ) {
    fail('literal search snapshot_id is not a safe generation component')
  }
  if (snapshotId !== expected.snapshotId) {
    fail(
      `literal search response snapshot_id does not match pinned snapshot ${expected.snapshotId}`,
      'snapshot_mismatch',
    )
  }
  const literal = requireUtf8String(raw.literal, 'literal')
  if (
    literal.length === 0 ||
    encoder.encode(literal).length > LITERAL_PAGED_LITERAL_MAX_BYTES
  ) {
    fail('literal search literal must be non-empty and at most 4096 UTF-8 bytes')
  }
  const patternKindRaw = requireString(raw.pattern_kind, 'pattern_kind')
  if (patternKindRaw !== 'substring' && patternKindRaw !== 'phrase') {
    fail('literal search pattern_kind must be substring or phrase')
  }
  const patternKind: LiteralPagedPatternKind = patternKindRaw
  const caseSensitive = requireBoolean(raw.case_sensitive, 'case_sensitive')
  const limit = requireInt(raw.limit, 'limit', 1, LITERAL_PAGED_MAX_LIMIT)
  if (
    !Number.isSafeInteger(expected.limit) ||
    expected.limit < 1 ||
    expected.limit > LITERAL_PAGED_MAX_LIMIT ||
    limit !== expected.limit
  ) {
    fail('literal search response limit does not equal the requested page limit')
  }
  const continuation = requireBoolean(raw.continuation, 'continuation')
  if (continuation !== (expected.requestedCursor !== null)) {
    fail(
      'literal search response continuation must equal whether the request supplied a cursor',
    )
  }
  const outcomeRaw = requireString(raw.outcome, 'outcome')
  if (
    outcomeRaw !== 'exhausted' &&
    outcomeRaw !== 'has_more' &&
    outcomeRaw !== 'budget_exhausted'
  ) {
    fail('literal search outcome has an invalid enum value')
  }
  const outcome: LiteralPagedOutcome = outcomeRaw
  const budgetReason = validateBudgetKind(
    raw.budget_exhausted_reason,
    'budget_exhausted_reason',
  )
  let nextCursor: string | null
  if (raw.next_cursor === null) {
    nextCursor = null
  } else {
    nextCursor = requireString(raw.next_cursor, 'next_cursor')
    validateNextCursor(
      nextCursor,
      snapshotId,
      patternKind,
      caseSensitive,
      expected.requestedCursor,
      expected.consumedCursors,
    )
  }
  const continuable = requireBoolean(raw.continuable, 'continuable')
  if (continuable !== (nextCursor !== null)) {
    fail(
      'literal search continuable must equal whether next_cursor is non-null',
    )
  }
  if (!Array.isArray(raw.hits)) {
    fail('literal search hits must be an array')
  }
  if (raw.hits.length > limit) {
    fail('literal search hits length exceeds the response limit')
  }
  const hits: LiteralPagedHit[] = []
  let previousPathBytes: Uint8Array | null = null
  let previousPath: string | null = null
  let previousEndByte: number | null = null
  raw.hits.forEach((entry, index) => {
    const hit = validateHit(entry, index)
    const pathBytes = encoder.encode(hit.path)
    if (previousPathBytes !== null && previousPath !== null) {
      if (hit.path === previousPath) {
        if (previousEndByte !== null && hit.start_byte < previousEndByte) {
          fail(
            `literal search hits[${index}] overlaps a prior hit in ${JSON.stringify(hit.path)}`,
          )
        }
      } else if (compareUtf8Bytes(previousPathBytes, pathBytes) >= 0) {
        fail(
          `literal search hits[${index}].path breaks ascending UTF-8 byte order`,
        )
      }
    }
    previousPathBytes = pathBytes
    previousPath = hit.path
    previousEndByte = hit.end_byte
    hits.push(hit)
  })
  const globalNoMatch = requireBoolean(raw.global_no_match, 'global_no_match')
  const expectedGlobalNoMatch =
    !continuation && outcome === 'exhausted' && hits.length === 0
  if (globalNoMatch !== expectedGlobalNoMatch) {
    fail(
      'literal search global_no_match is true ONLY for first-page (no cursor) empty exhausted; empty continuation tails and budget_exhausted are not global no-match',
    )
  }
  if (outcome === 'exhausted') {
    if (nextCursor !== null || budgetReason !== null) {
      fail('literal search exhausted requires null next_cursor and budget reason')
    }
  } else if (outcome === 'has_more') {
    if (hits.length !== limit || nextCursor === null || budgetReason !== null) {
      fail(
        'literal search has_more requires exactly limit hits, non-null next_cursor and null budget reason',
      )
    }
  } else {
    if (budgetReason === null) {
      fail(
        'literal search budget_exhausted requires budget_exhausted_reason',
      )
    }
    if (hits.length === 0) {
      if (nextCursor !== null) {
        fail(
          'literal search zero-hit budget_exhausted is terminal and must not issue next_cursor',
        )
      }
    } else if (nextCursor === null) {
      fail('literal search budget_exhausted with hits requires next_cursor')
    }
  }
  const coordinates = validateCoordinates(raw.coordinates)
  const work = validateWork(
    raw.work,
    limit,
    hits.length,
    outcome,
    budgetReason,
  )
  return {
    snapshot_id: snapshotId,
    literal,
    pattern_kind: patternKind,
    case_sensitive: caseSensitive,
    limit,
    continuation,
    global_no_match: globalNoMatch,
    hits,
    outcome,
    next_cursor: nextCursor,
    continuable,
    budget_exhausted_reason: budgetReason,
    coordinates,
    work,
  }
}

export function parseLiteralFulltextCursorCapability(
  raw: unknown,
): LiteralPagedCapabilityCheck {
  if (!isRecord(raw)) {
    return {
      available: false,
      issue: 'literal_fulltext_cursor_detail_invalid',
    }
  }
  const features = raw.features
  if (!isRecord(features) || features.literal_fulltext_cursor !== true) {
    return {
      available: false,
      issue: 'features.literal_fulltext_cursor_not_advertised',
    }
  }
  const endpoints = raw.endpoints
  if (
    !Array.isArray(endpoints) ||
    !endpoints.includes(LITERAL_PAGED_ENDPOINT)
  ) {
    return {
      available: false,
      issue: 'endpoints_missing_search_literal',
    }
  }
  const detail = raw.literal_fulltext_cursor
  if (!isRecord(detail)) {
    return {
      available: false,
      issue: 'literal_fulltext_cursor_detail_missing',
    }
  }
  if (!hasExactKeys(detail, CAPABILITY_DETAIL_FIELDS)) {
    return {
      available: false,
      issue: 'literal_fulltext_cursor_detail_invalid',
    }
  }
  if (
    detail.enabled !== true ||
    detail.endpoint !== LITERAL_PAGED_ENDPOINT ||
    detail.http_only_opt_in !== true ||
    detail.retained_router_supported !== false ||
    detail.limit_default !== LITERAL_PAGED_DEFAULT_LIMIT ||
    detail.limit_max !== LITERAL_PAGED_MAX_LIMIT ||
    detail.literal_max_bytes !== LITERAL_PAGED_LITERAL_MAX_BYTES ||
    detail.cursor_max_bytes !== LITERAL_PAGED_CURSOR_MAX_BYTES ||
    detail.cursor_version !== LITERAL_PAGED_CURSOR_VERSION ||
    detail.response_bytes_max !== LITERAL_PAGED_RESPONSE_BYTES_MAX ||
    detail.budgets_caller_adjustable !== false
  ) {
    return {
      available: false,
      issue: 'literal_fulltext_cursor_detail_unsupported',
    }
  }
  const budget = detail.budget
  if (!isRecord(budget) || !hasExactKeys(budget, BUDGET_FIELDS)) {
    return {
      available: false,
      issue: 'literal_fulltext_cursor_detail_invalid',
    }
  }
  for (const field of BUDGET_FIELDS) {
    if (budget[field] !== LITERAL_PAGED_BUDGET_MAX[field]) {
      return {
        available: false,
        issue: 'literal_fulltext_cursor_detail_unsupported',
      }
    }
  }
  if (
    !Array.isArray(detail.outcomes) ||
    detail.outcomes.length !== EXPECTED_OUTCOMES.length ||
    detail.outcomes.some((value, index) => value !== EXPECTED_OUTCOMES[index]) ||
    !Array.isArray(detail.cursor_binding) ||
    detail.cursor_binding.length !== EXPECTED_CURSOR_BINDING.length ||
    detail.cursor_binding.some(
      (value, index) => value !== EXPECTED_CURSOR_BINDING[index],
    )
  ) {
    return {
      available: false,
      issue: 'literal_fulltext_cursor_detail_unsupported',
    }
  }
  if (
    typeof detail.limitation !== 'string' ||
    detail.limitation.length === 0 ||
    !isValidUtf8Text(detail.limitation)
  ) {
    return {
      available: false,
      issue: 'literal_fulltext_cursor_detail_invalid',
    }
  }
  return { available: true, issue: null }
}
