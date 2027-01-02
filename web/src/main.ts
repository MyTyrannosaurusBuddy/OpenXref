import { EditorView, lineNumbers, highlightActiveLine, highlightActiveLineGutter, drawSelection, keymap, Decoration, type DecorationSet } from '@codemirror/view'
import { Compartment, EditorState, RangeSetBuilder, StateEffect, StateField } from '@codemirror/state'
import { defaultKeymap } from '@codemirror/commands'
import { defaultHighlightStyle, syntaxHighlighting } from '@codemirror/language'
import { cpp } from '@codemirror/lang-cpp'
import { java } from '@codemirror/lang-java'
import { python } from '@codemirror/lang-python'
import { javascript } from '@codemirror/lang-javascript'
import { rust } from '@codemirror/lang-rust'
import type { Extension } from '@codemirror/state'
import {
  RELATIONSHIP_NEIGHBORHOOD_DEFAULT_DEPTH,
  RELATIONSHIP_NEIGHBORHOOD_ENDPOINT,
  RELATIONSHIP_NEIGHBORHOOD_MAX_DEPTH,
  RELATIONSHIP_NEIGHBORHOOD_MAX_EDGES,
  RELATIONSHIP_NEIGHBORHOOD_MAX_NODES,
  RELATIONSHIP_NEIGHBORHOOD_MAX_OUTPUT_BYTES,
  RelationshipNeighborhoodResponseError,
  validateRelationshipNeighborhoodResponse,
  type RelationshipNeighborhoodEdge,
  type RelationshipNeighborhoodResponse,
} from './relationshipNeighborhood'
import {
  LITERAL_PAGED_DEFAULT_LIMIT,
  LITERAL_PAGED_ENDPOINT,
  LITERAL_PAGED_MAX_LIMIT,
  LiteralPagedResponseError,
  parseLiteralFulltextCursorCapability,
  validateLiteralPagedResponse,
  type LiteralPagedHit,
  type LiteralPagedResponse,
} from './literalPagedSearch'
import './style.css'

// ---------------------------------------------------------------------------
// API types (v1: 0-based line, UTF-16 character, half-open ranges)
// ---------------------------------------------------------------------------

interface SearchHit {
  path: string
  kind: string
  text: string
  start_line: number
  start_character: number
  end_line: number
  end_character: number
  highlight_start?: number | null
  highlight_end?: number | null
}
interface SearchResponse {
  snapshot_id: string
  hits: SearchHit[]
  next_offset: number | null
  complete: boolean
  truncated: boolean
  candidate_files: number
  scanned_files: number
  full_scan: boolean
}
/** Validated #309 evaluator-resolved scope evidence returned by an explicit
 * mount Full search request (`scope_evidence=1`). */
interface ScopedFullSearchEvidence {
  mount: string
  snapshot_id: string
}
interface SymbolHit {
  symbol_id: number
  name: string
  kind: string
  path: string
  role: string
  start_line: number
  start_character: number
  end_line: number
  end_character: number
}
interface SymbolSearchResponse {
  snapshot_id: string
  symbols: SymbolHit[]
  next_offset: number | null
  complete: boolean
}
interface FileHit {
  path: string
  lang: string | null
  size: number
  mtime: number
}
interface FileSearchResponse {
  snapshot_id: string
  files: FileHit[]
  next_offset: number | null
  complete: boolean
}
/** One #87 exact-basename Top-K response; no total, cursor or work fields. */
interface FileBasenameResponse {
  snapshot_id: string
  basename: string
  limit: number
  files: FileHit[]
  truncated: boolean
}
/** One #300/#278 explicit-mount scoped exact-basename Top-K response. */
interface FileBasenameMountWork {
  algorithm: 'sorted_basename_mount_bucket_lookup'
  selector_validation_probes: number
  mount_scope_lookups: 1
  bucket_lookups: 1
  ownership_checks: 0
  candidate_entries_accessed: number
  path_comparisons: 0
  entries_returned: number
}
interface FileBasenameMountResponse {
  snapshot_id: string
  mount: string
  basename: string
  limit: number
  files: FileHit[]
  truncated: boolean
  work: FileBasenameMountWork
}
/** One #90 filename-prefix Top-K response; no total, cursor or work fields. */
interface FileBasenamePrefixResponse {
  snapshot_id: string
  prefix: string
  limit: number
  files: FileHit[]
  truncated: boolean
}
/** One #74 raw full-path-prefix response; #99 keeps cursors in memory for
 * explicit manual Load more without URL/history persistence. */
interface FilePathPrefixResponse {
  snapshot_id: string
  prefix: string
  files: FileHit[]
  next_cursor: string | null
  truncated: boolean
  complete: boolean
}
/** Candidate identity shared by #103 prefix and #109 substring responses. */
interface SymbolCandidateIdentity {
  symbol_id: number
  name: string
  scheme: string
  kind: string
  lang: string
  container: string | null
}
/** Minimal response shape needed by the shared #105 selection/location path. */
interface SymbolCandidateResponse {
  snapshot_id: string
}
/** One #103 fixed-snapshot symbol-name prefix Top-K candidate. */
type SymbolNamePrefixEntry = SymbolCandidateIdentity
/** One #103 response; entries keep API order and same-name identities are not
 * merged. No total, cursor or work fields are used. */
interface SymbolNamePrefixResponse extends SymbolCandidateResponse {
  snapshot_id: string
  prefix: string
  limit: number
  entries: SymbolNamePrefixEntry[]
  truncated: boolean
}
/** Explicit three-state outcome of the bounded #109 substring query. */
type SymbolSubstringOutcome = 'complete' | 'truncated' | 'budget_exhausted'
/** One #109 fixed-snapshot literal symbol-name substring candidate. */
type SymbolNameSubstringEntry = SymbolCandidateIdentity
/** One #109 response; entries keep API order and same-name identities are not
 * merged. No total, cursor or work fields are used. */
interface SymbolNameSubstringResponse extends SymbolCandidateResponse {
  snapshot_id: string
  substring: string
  limit: number
  entries: SymbolNameSubstringEntry[]
  outcome: SymbolSubstringOutcome
}
/** Explicit four-state outcome of the bounded #119 qualified query. */
type SymbolQualifiedOutcome =
  | 'complete'
  | 'truncated'
  | 'budget_exhausted'
  | 'missing_qualification_metadata'
/** One #119 fixed-snapshot qualified symbol candidate. */
type SymbolNameQualifiedEntry = SymbolCandidateIdentity
/** One #119 response; entries keep API order and same-name identities are not
 * merged. */
interface SymbolNameQualifiedResponse extends SymbolCandidateResponse {
  snapshot_id: string
  container: string
  name: string
  limit: number
  entries: SymbolNameQualifiedEntry[]
  outcome: SymbolQualifiedOutcome
}
/** One #105 location coordinate; byte offsets are 0-based UTF-8 half-open,
 * while line/col are stored 1-based line / 1-based byte-column values. */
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
/** One #105 single-identity response: located with location, or known
 * identity with status "no_readable_location" and no location field. */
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
/** The fixed-snapshot context for a located candidate, rendered in the file
 * view so the stored raw role (e.g. declaration) is never relabeled. */
interface SymbolLocationContext {
  snapshotId: string
  symbolId: number
  name: string
  scheme: string
  kind: string
  lang: string
  container: string | null
  role: string
  line: number
  path: string
}
/** One bounded #286 location row from GET /api/v1/symbols/details. All fields
 * are rendered as stored facts; CRLF/Unicode line/col remain 1-based UTF-8
 * byte columns (never UTF-16). */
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
type SymbolDetailsPartialReason =
  | 'location_limit'
  | 'output_byte_budget'
  | 'source_read_budget'
  | 'invalid_location_rows'
interface SymbolDetailsPartial {
  reason: SymbolDetailsPartialReason
  location_rows_accessed: number
  invalid_location_rows_skipped: number
  locations_returned: number
  has_more_location_rows: boolean
}
interface SymbolDetailsWork {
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
type SymbolDetailsLocationsStatus =
  | 'located'
  | 'no_stored_locations'
  | 'no_readable_location'
/** Closed 24-field #286 successful details payload. */
interface SymbolDetailsResponse {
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
  locations_status: SymbolDetailsLocationsStatus
  partial: SymbolDetailsPartial | null
  work: SymbolDetailsWork
  output_bytes: number
  location_limit: number
  max_output_bytes: number
  max_source_read_bytes: number
}
interface FileResponse {
  snapshot_id: string
  path: string
  lang: string | null
  encoding: string
  start_line: number
  end_line: number
  total_lines: number
  lines: string[]
}
/** One #156 fixed-snapshot whole-file literal find match. Line/character are
 * 0-based half-open UTF-16; byte offsets are 0-based half-open UTF-8 bytes. */
interface FileFindEntry {
  line: number
  character: number
  end_line: number
  end_character: number
  byte_start: number
  byte_end: number
}
type FileLiteralOutcome = 'complete' | 'truncated' | 'budget_exhausted'
interface FileFindWork {
  algorithm: string
  scan_budget_bytes: number
  bytes_read: number
  bytes_scanned: number
  files_read: number
  files_scanned: number
  matches_seen: number
  entries_returned: number
}
interface FileFindResponse {
  snapshot_id: string
  path: string
  needle: string
  limit: number
  entries: FileFindEntry[]
  outcome: FileLiteralOutcome
  work: FileFindWork
}
interface FileHistoryEntry {
  commit: string
  parents: string[]
  author_name: string
  author_email: string
  author_time: number
  committer_time: number
  subject: string
}
interface FileHistoryResponse {
  snapshot_id: string
  recorded_commit: string
  path: string
  limit: number
  max_commits_scanned: number
  max_output_bytes: number
  entries: FileHistoryEntry[]
  commits_scanned: number
  output_bytes: number
  complete: boolean
  truncated: boolean
  shallow: boolean
  renames_followed: boolean
  rename_boundary_note: string
  incomplete_reasons: string[]
}
/** #279 opt-in fixed-snapshot single-authorized-mount recent history response
 * (closed 18-field API shape). */
interface MountFileHistoryResponse {
  snapshot_id: string
  mount: string
  project_name: string
  recorded_commit: string
  workspace_path: string
  repo_relative_path: string
  limit: number
  max_commits_scanned: number
  max_output_bytes: number
  entries: FileHistoryEntry[]
  commits_scanned: number
  output_bytes: number
  complete: boolean
  truncated: boolean
  shallow: boolean
  renames_followed: boolean
  rename_boundary_note: string
  incomplete_reasons: string[]
}
/** #287 explicit opt-in fixed-snapshot single-authorized-mount bounded
 * line-range blame response (closed 19-field API shape). */
interface MountFileBlameLine {
  line_number: number
  commit: string
  source_path: string
  original_line: number
}
interface MountFileBlameResponse {
  snapshot_id: string
  mount: string
  project_name: string
  recorded_commit: string
  workspace_path: string
  repo_relative_path: string
  start_line: number
  end_line: number
  max_lines: number
  max_output_bytes: number
  timeout_ms: number
  lines: MountFileBlameLine[]
  output_bytes: number
  complete: boolean
  truncated: boolean
  shallow: boolean
  moves_copies_followed: boolean
  attribution_note: string
  incomplete_reasons: string[]
}
/** One bounded first-parent directory history response (#93). */
interface DirectoryHistoryResponse {
  snapshot_id: string
  recorded_commit: string
  path: string
  max_commits_scanned: number
  max_output_bytes: number
  entries: FileHistoryEntry[]
  commits_scanned: number
  output_bytes: number
  has_next: boolean
  range_exhausted: boolean
  complete: boolean
  truncated: boolean
  shallow: boolean
  renames_followed: boolean
  rename_boundary_note: string
  incomplete_reasons: string[]
}
/** One bounded recursive descendant-directory Top-K response (#123/#124). */
interface TreeDescendantEntry {
  path: string
}
interface TreeDescendantResponse {
  snapshot_id: string
  directory: string
  limit: number
  entries: TreeDescendantEntry[]
  truncated: boolean
  work?: Record<string, unknown>
}
/** One page from the opt-in #96 /api/v1/directory/history/pages adapter. */
interface DirectoryHistoryPageResponse extends DirectoryHistoryResponse {
  page_size: number
  next_page_token: string | null
}
/** One page from the opt-in #84 /api/v1/file/history/pages adapter. */
interface FileHistoryPageResponse {
  snapshot_id: string
  recorded_commit: string
  path: string
  page_size: number
  max_commits_scanned: number
  max_output_bytes: number
  entries: FileHistoryEntry[]
  commits_scanned: number
  output_bytes: number
  has_next: boolean
  range_exhausted: boolean
  complete: boolean
  truncated: boolean
  shallow: boolean
  renames_followed: boolean
  rename_boundary_note: string
  incomplete_reasons: string[]
  next_page_token: string | null
}
/** #255 thin fixed-snapshot workspace identity response used only by the
 * explicit file-history version proof. Fields stay unknown until strictly
 * validated; declared overrides, builder metadata and catalog status are never
 * treated as actual Git provenance. */
interface WorkspaceIdentityResponse {
  snapshot_id?: unknown
  generation?: unknown
  repositories?: unknown
  selection?: unknown
  source_revision?: unknown
  runtime_build?: unknown
}
/** Bounded pin+path file identity response for #255; lines are intentionally
 * unused (the check never loads the full historical file into the view). */
interface PinnedFileIdentityResponse {
  snapshot_id?: unknown
  path?: unknown
  start_line?: unknown
  end_line?: unknown
  lines?: unknown
  [key: string]: unknown
}
type FileHistoryVersionStage = 'local' | 'workspace' | 'file'
interface FileHistoryVersionIssue {
  code: string
  title: string
  message: string
  stage: FileHistoryVersionStage
  httpStatus?: number
  serverCode?: string
}
interface FileHistoryVersionContext {
  path: string
  snapshot: string
  recordedCommit: string
  baseOrigin: string
  basePath: string
  isCurrent: () => boolean
}
interface FileHistoryVersionRowUi {
  row: HTMLElement
  entry: FileHistoryEntry
  ctx: FileHistoryVersionContext
  isCurrentRow: boolean
  input: HTMLInputElement
  button: HTMLButtonElement
  status: HTMLElement
}
interface FileBlameLine {
  line_number: number
  commit: string
  source_path: string
  original_line: number
}
interface FileBlameResponse {
  snapshot_id: string
  recorded_commit: string
  path: string
  start_line: number
  end_line: number
  max_lines: number
  max_output_bytes: number
  timeout_ms: number
  lines: FileBlameLine[]
  output_bytes: number
  complete: boolean
  truncated: boolean
  shallow: boolean
  moves_copies_followed: boolean
  attribution_note: string
  incomplete_reasons: string[]
}
interface FileDiffLine {
  kind: string
  old_line: number | null
  new_line: number | null
  text: string
}
interface FileDiffHunk {
  old_start: number
  old_lines: number
  new_start: number
  new_lines: number
  header: string
  lines: FileDiffLine[]
}
interface FileDiffResponse {
  old_snapshot_id: string
  new_snapshot_id: string
  path: string
  old_commit: string
  new_commit: string
  old_blob: string
  new_blob: string
  same_blob: boolean
  context_lines: number
  max_output_bytes: number
  max_lines: number
  timeout_ms: number
  hunks: FileDiffHunk[]
  output_bytes: number
  line_count: number
  complete: boolean
  truncated: boolean
  shallow: boolean
  diff_note: string
  incomplete_reasons: string[]
}
interface TargetLocation {
  path: string
  start_line: number
  start_character: number
  end_line: number
  end_character: number
  /** definition / declaration / location when returned by /api/v1/xref. */
  role?: string
  origins?: string[]
  confidence?: string
  confidence_scope?: string
}
interface Target {
  symbol_id: number
  rank: number
  confidence: string
  name: string
  kind: string
  role: string
  scheme: string
  raw_symbol: string
  location: TargetLocation | null
  /** Real definition, separate from a clicked declaration location. */
  definition: TargetLocation | null
  /** All definitions compatible with the target's evidence origins. */
  definitions?: TargetLocation[]
  /** All declarations and definitions for this identity, from the API. */
  locations?: TargetLocation[]
  /** Set when an L1 target was promoted to its proven SCIP alias. */
  via?: string | null
  /** Contexts supporting this target (ref origins / definition origins). */
  origins?: string[]
}
interface XrefResponse {
  snapshot_id: string
  status: 'resolved' | 'ambiguous' | 'unresolved' | 'unsupported'
  /** Explicit semantic primary; never infer it from targets[0]. */
  primary_symbol_id: number | null
  targets: Target[]
  refs_for: number | null
  refs_endpoint: string
  via_reference: boolean
  candidate_count: number | null
  candidate_count_raw?: number | null
  candidates_truncated: boolean
}
interface RefLocation {
  path: string
  kind: string
  status: string
  confidence: string | null
  confidence_scope?: string | null
  start_line: number
  start_character: number
  end_line: number
  end_character: number
  start_byte?: number
  end_byte?: number
  origins?: unknown
  evidence?: unknown
  untargeted_origins?: unknown
  primary_conflict?: unknown
  primary_is_final?: unknown
  candidates_truncated?: unknown
  evidence_partial?: boolean
  partial_reason?: string | null
  origins_truncated?: boolean
  untargeted_origins_truncated?: boolean
}
interface RefsResponse {
  snapshot_id: string
  requested_symbol_id?: number
  exact_path?: string
  origin?: string | null
  limit?: number
  references: RefLocation[]
  next_offset: number | null
  next_cursor?: string | null
  terminal?: boolean
  complete: boolean
  evidence_budget_reached?: boolean
  evidence_complete?: boolean
  partial_reason?: string | null
  response_bytes?: number
  work?: {
    posting_rows?: number
    ref_rows?: number
    target_rows?: number
    evidence_rows?: number
    sqlite_vm_steps?: number
  }
}
/** One stored SCIP producer relationship edge (#129). */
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
interface RelationshipsResponse {
  snapshot_id: string
  symbol_id: number
  direction: 'incoming' | 'outgoing'
  origin: string | null
  limit: number
  edges: RelationshipEdge[]
  truncated: boolean
}
const MAX_REF_PREVIEW_BYTES = 8 * 1024
interface XrefSpan {
  start_line: number
  start_character: number
  end_line: number
  end_character: number
  name: string
  kind: string
  role: 'definition' | 'declaration' | 'reference'
  status: 'resolved' | 'ambiguous' | 'unresolved' | 'unsupported'
  symbol_id: number | null
  candidate_count: number | null
  candidate_count_raw?: number | null
  origins: string[]
  scheme: string | null
  confidence: string | null
  confidence_scope?: string | null
  /** Raw-row cap may have cut this span's evidence before merging. */
  incomplete?: boolean
  /** Why evidence is partial; primary_is_final is false when set. */
  partial_reason?: string | null
  /** False when status/symbol_id are only observed partial evidence. */
  primary_is_final?: boolean
  /** This reference's own candidate list hit the index-time limit. */
  candidates_truncated?: boolean
}
interface IncludeSpan {
  start_line: number
  start_character: number
  end_line: number
  end_character: number
  target: string
  quoted: boolean
}
interface XrefSpansResponse {
  snapshot_id: string
  path: string
  start_line: number
  end_line: number
  complete: boolean
  truncated: boolean
  spans_truncated: boolean
  includes_truncated: boolean
  includes_skipped_invalid: number
  partial_reason: string | null
  spans: XrefSpan[]
  includes?: IncludeSpan[]
}
interface IncludeTarget {
  path: string
  line: number
  character: number
}
interface IncludeResponse {
  snapshot_id: string
  status: 'resolved' | 'ambiguous' | 'unresolved'
  truncated?: boolean
  targets: IncludeTarget[]
}
interface TreeEntry {
  path: string
  dir: boolean
  lang: string | null
  size?: number | null
  mtime?: number | null
}
interface TreeResponse {
  snapshot_id?: string
  entries: TreeEntry[]
  complete?: boolean
  next_cursor?: string | null
}
interface CapabilitiesResponse {
  snapshot_id?: string
  endpoints?: string[]
  limits?: {
    tree_page_size_max?: number
    blame_max_lines?: number
    blame_max_output_bytes?: number
    blame_timeout_ms?: number
    relationship_neighborhood_depth_default?: number
    relationship_neighborhood_depth_max?: number
    relationship_neighborhood_nodes_max?: number
    relationship_neighborhood_edges_max?: number
    relationship_neighborhood_output_bytes_max?: number
  }
  features?: {
    tree_direct_children_pagination?: boolean
    tree_descendant_top_k?: boolean
    file_history?: boolean
    file_history_pages?: boolean
    /** #279 explicit opt-in fixed-snapshot mount file history route. */
    mount_file_history?: boolean
    /** #287 independent explicit opt-in fixed-snapshot mount file blame route. */
    mount_file_blame?: boolean
    /** #295 independent explicit opt-in fixed-snapshot multi-mount file diff route. */
    mount_file_diff?: boolean
    directory_history?: boolean
    directory_history_pages?: boolean
    /** #129 stored SCIP single-hop relationship browsing capability. */
    relationships?: boolean
    /** #297 bounded raw SCIP relationship neighborhood capability. */
    relationship_neighborhood?: boolean
    file_blame?: boolean
    file_diff?: boolean
    file_basename_top_k?: boolean
    file_basename_prefix_top_k?: boolean
    /** #103 symbol-name prefix candidates. */
    symbol_name_prefix_top_k?: boolean
    /** #109 bounded literal symbol-name substring candidates. */
    symbol_name_substring_top_k?: boolean
    /** #119 bounded qualified symbol exact candidates. */
    symbol_name_qualified_top_k?: boolean
    /** #105 single-identity location lookup. */
    symbol_location_by_id?: boolean
    /** #143 opt-in literal exact_path refs filtering. */
    refs_exact_path?: boolean
    /** #156 fixed-snapshot whole-file literal find. */
    file_literal_find?: boolean
    /** #315/#317 normal loaded-snapshot explicit cursor literal full-text. */
    literal_fulltext_cursor?: boolean
  }
  /** #315 fixed HTTP adapter detail contract, consumed by Literal (paged). */
  literal_fulltext_cursor?: unknown
  file_diff_pair?: {
    old_snapshot_id?: unknown
    new_snapshot_id?: unknown
  }
  mount_file_diff_pair?: {
    old_snapshot_id?: unknown
    new_snapshot_id?: unknown
  }
}
interface FileSymbol {
  symbol_id: number
  name: string
  kind: string
  start_line: number
  start_character: number
  end_line: number
  end_character: number
}
interface Stats {
  snapshot_id: string
  generation: string
  files: number
  symbols: number
  refs: number
  indexed_files: number
  coverage?: {
    by_origin: { origin: string; state: string; count: number }[]
    uncovered_snapshot_files: number
    skipped_scip_documents: number
  }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

// Vite sets BASE_URL from the build `base`. Keep API calls under the same
// prefix so the UI works both at `/` and behind a reverse proxy such as
// `/openxref/`.
const API_BASE = (import.meta.env.BASE_URL || '/').replace(/\/+$/, '')
const BUILD_COMMIT = __OPENXREF_BUILD_COMMIT__
const BUILD_SHORT = __OPENXREF_BUILD_SHORT__
const BUILD_DIRTY = __OPENXREF_BUILD_DIRTY__
const BUILD_LABEL = `${BUILD_SHORT}${BUILD_DIRTY === 'true' ? '-dirty' : ''}`
document.documentElement.dataset.openxrefBuild = BUILD_LABEL
document.documentElement.dataset.openxrefCommit = BUILD_COMMIT
{
  const meta = document.createElement('meta')
  meta.name = 'openxref-build'
  meta.content = BUILD_LABEL
  document.head.appendChild(meta)
}

class SnapshotError extends Error {
  readonly status: number
  readonly code: string
  constructor(message: string, status = 409, code = 'snapshot_mismatch') {
    super(message)
    this.name = 'SnapshotError'
    this.status = status
    this.code = code
  }
}

class ApiError extends Error {
  readonly status: number
  readonly code: string
  constructor(message: string, status: number, code = '') {
    super(message)
    this.name = 'ApiError'
    this.status = status
    this.code = code
  }
}

interface ApiOptions {
  /** Stats is the bootstrap call; every other snapshot API must be pinned. */
  requireSnapshot?: boolean
  /** Explicit pin captured by a caller (e.g. an exact-basename response pin
   * used when opening a result) instead of reading the current global pin. */
  expectedSnapshot?: string
  path?: string
  /** Expected clamped window for /file and /spans responses. */
  window?: { start: number; end: number }
}

async function api<T>(url: string, options: ApiOptions = {}): Promise<T> {
  const pinned = options.requireSnapshot !== false
  // Capture the identity BEFORE the request; never compare a late response to
  // a newer global snapshot that was selected after this request started.
  const expected = pinned ? (options.expectedSnapshot ?? snapshotId) : null
  if (pinned && !expected) {
    throw new SnapshotError('snapshot not initialized')
  }
  let requestUrl = url
  if (pinned && !/[?&]snapshot_id=/.test(url)) {
    requestUrl += `${url.includes('?') ? '&' : '?'}snapshot_id=${encodeURIComponent(expected!)}`
  }
  const r = await fetch(`${API_BASE}${requestUrl}`)
  if (!r.ok) {
    const body = (await r.json().catch(() => ({ error: r.statusText }))) as {
      error?: string
      code?: string
    }
    if (r.status === 409) {
      throw new SnapshotError(
        body.error || 'index snapshot changed',
        409,
        body.code || 'snapshot_mismatch',
      )
    }
    throw new ApiError(
      body.error || r.statusText,
      r.status,
      body.code || 'http_error',
    )
  }
  const body = (await r.json()) as T & {
    snapshot_id?: unknown
    path?: unknown
    start_line?: unknown
    end_line?: unknown
  }
  if (pinned && body.snapshot_id !== expected) {
    throw new SnapshotError('index snapshot changed; reload required')
  }
  if (options.path !== undefined && body.path !== options.path) {
    throw new SnapshotError('response file path does not match the request')
  }
  if (options.window) {
    if (
      body.start_line !== options.window.start ||
      typeof body.end_line !== 'number' ||
      body.end_line < options.window.start ||
      body.end_line > options.window.end
    ) {
      throw new SnapshotError('response file window does not match the request')
    }
  }
  return body
}

let snapshotErrorShown = false
let normalStatsText = ''
function showPinnedSnapshotUnavailable(pinned: string, current: string | null) {
  invalidateSidebarTreeRequests()
  invalidateBasenamePrefixSuggestions()
  invalidatePathPrefixSuggestions()
  invalidateSymbolPrefixSuggestions()
  invalidatePathPrefixSearch()
  invalidateLiteralPagedSearch()
  viewPinnedSnapshotId = pinned
  viewPinnedSnapshotUnavailable = true
  statsEl.textContent = current
    ? `Pinned snapshot unavailable · server currently serves ${current}`
    : 'Pinned snapshot unavailable · no fallback to the loaded snapshot'
  currentPath = null
  clearXref()
  clearSpanDecorations()
  show('results')
  resultsEl.replaceChildren()
  const box = el('div', 'snapshot-unavailable')
  box.setAttribute('role', 'alert')
  box.appendChild(
    el(
      'div',
      'error',
      current
        ? `Pinned snapshot ${pinned} is unavailable. This server only serves the currently loaded snapshot ${current}; this permalink cannot open the original snapshot.`
        : `Pinned snapshot ${pinned} is unavailable on this server; this permalink cannot open the original snapshot.`,
    ),
  )
  box.appendChild(
    el(
      'div',
      'snapshot-unavailable-note',
      'No fallback to the current snapshot was performed; open this permalink on a server serving its pinned snapshot.',
    ),
  )
  resultsEl.appendChild(box)
}

/** Extract the loaded snapshot named by the default single-generation
 * server's explicit-pin 409 error (`snapshot <pin> is not the loaded snapshot
 * <loaded>`), so the unavailable view can still identify the served snapshot
 * without issuing a second unpinned stats/CURRENT request. */
function pinnedSnapshotCurrentFromConflict(error: SnapshotError): string | null {
  const marker = 'is not the loaded snapshot '
  const index = error.message.lastIndexOf(marker)
  if (index < 0) return null
  const current = error.message.slice(index + marker.length).trim()
  return current ? current : null
}

function restoreNormalStats() {
  if (!snapshotErrorShown && normalStatsText) {
    statsEl.textContent = normalStatsText
  }
}

function showSnapshotError(
  error: unknown,
  preserveSymbolSuggestions = false,
  options: { invalidateSidebarTree?: boolean } = {},
) {
  // Scoped retryable 409s from other routes (refs/xref/file/search panels)
  // must not permanently invalidate the independent sidebar tree epoch for
  // the same fixed pin. The sidebar's own tree 409s and global bootstrap
  // snapshot failures opt into tree-wide invalidation explicitly.
  if (options.invalidateSidebarTree === true) {
    invalidateSidebarTreeRequests()
  }
  currentFilePin = null
  // Keep the filebar text stable for existing callers that surface a scoped
  // 409 while the file stays readable, but hide/disable the fixed-pin Find
  // entry and invalidate its state/highlight: no usable entry remains.
  invalidateFileFindForNavigation({ keepEntry: true })
  for (const button of Array.from(
    filebarEl.querySelectorAll<HTMLButtonElement>('.file-find-open'),
  )) {
    button.hidden = true
    button.disabled = true
    button.setAttribute('aria-disabled', 'true')
    // .file-link sets an author display value, which overrides the user-agent
    // [hidden] rule; clear it inline so the invalid-pin entry is not shown.
    button.style.display = 'none'
  }
  invalidateBasenamePrefixSuggestions()
  invalidatePathPrefixSuggestions()
  if (!preserveSymbolSuggestions) invalidateSymbolPrefixSuggestions()
  if (snapshotErrorShown) return
  snapshotErrorShown = true
  syncMountSelectorUi()
  statsEl.replaceChildren()
  statsEl.appendChild(
    el(
      'span',
      'error',
      error instanceof SnapshotError
        ? 'The index snapshot changed. Reload to continue.'
        : String(error),
    ),
  )
  const reload = el('button', 'file-link', 'Reload')
  reload.onclick = () => location.reload()
  statsEl.appendChild(reload)
}

function isSnapshotError(error: unknown): boolean {
  return error instanceof SnapshotError
}

function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  cls?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag)
  if (cls) e.className = cls
  if (text !== undefined) e.textContent = text
  return e
}

const qs = (v: string) => encodeURIComponent(v)

// ---------------------------------------------------------------------------
// URL state (shareable/refreshable/back-forward)
// ---------------------------------------------------------------------------

interface UrlState {
  q?: string
  /** Search mode: full | defs | symbol | file. */
  mode?: string
  /** Directory listing path. */
  dir?: string
  path?: string
  /** 1-based line in the URL; internal editor positions remain 0-based. */
  line?: number
  /** 1-based UTF-16 character in the URL. */
  char?: number
  /** Explicit pinned snapshot for a file permalink or exact-filename search
   * history entry (captured loaded snapshot id). */
  snapshot?: string
  /** True iff the URL carried a snapshot_id key (distinguishes omitted pin
   * from an explicit empty `snapshot_id=` for Literal (paged) URL restore). */
  snapshotPresent?: boolean
  /** Literal container input for qualified symbol history entries. */
  container?: string
  /** Explicit exact mount selector for Full-text search history entries. Only
   * meaningful together with mode full and an exact snapshot pin. */
  mount?: string
}

function normalizeSearchMode(value: string | null | undefined): SearchMode {
  if (value === 'literal-paged' || value === 'literal') return 'literal-paged'
  return value === 'defs' ||
    value === 'symbol' ||
    value === 'file' ||
    value === 'path-prefix' ||
    value === 'basename' ||
    value === 'basename-prefix' ||
    value === 'symbol-prefix' ||
    value === 'symbol-substring' ||
    value === 'symbol-qualified'
    ? value
    : 'full'
}

function readUrlState(): UrlState {
  const params = new URLSearchParams(location.search)
  // Only positive safe integers are navigation input. Fractions, zero,
  // negatives and huge values are ignored instead of creating reload loops.
  const positiveInt = (raw: string | null): number | undefined => {
    if (!raw || !/^[1-9]\d*$/.test(raw)) return undefined
    const n = Number(raw)
    return Number.isSafeInteger(n) ? n : undefined
  }
  return {
    q: params.get('q') || undefined,
    mode: params.get('mode') ? normalizeSearchMode(params.get('mode')) : undefined,
    dir: params.has('dir') ? params.get('dir') ?? '' : undefined,
    path: params.get('path') || undefined,
    line: positiveInt(params.get('line')),
    char: positiveInt(params.get('char')),
    snapshot: params.get('snapshot_id') || undefined,
    snapshotPresent: params.has('snapshot_id'),
    container: params.has('container') ? params.get('container') ?? '' : undefined,
    mount: params.has('mount') ? params.get('mount') ?? '' : undefined,
  }
}

let filePermalinkEl: HTMLAnchorElement | null = null
let filePermalinkStatusEl: HTMLSpanElement | null = null

function buildFilePermalink(path: string, line1: number, char1?: number): string {
  const url = new URL(location.href)
  const params = new URLSearchParams()
  params.set('path', path)
  params.set('line', String(line1 >= 1 ? line1 : 1))
  if (char1 !== undefined && char1 >= 1) params.set('char', String(char1))
  if (snapshotId) params.set('snapshot_id', snapshotId)
  url.search = params.toString()
  url.hash = ''
  return url.toString()
}

function currentFilePermalink(): string {
  const url = new URL(location.href)
  const path = currentPath ?? url.searchParams.get('path') ?? ''
  const lineRaw = url.searchParams.get('line')
  const line = lineRaw && /^[1-9]\d*$/.test(lineRaw) ? Number(lineRaw) : 1
  const charRaw = url.searchParams.get('char')
  const char = charRaw && /^[1-9]\d*$/.test(charRaw) ? Number(charRaw) : undefined
  return buildFilePermalink(path, line, char)
}

async function copyTextToClipboard(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
      await navigator.clipboard.writeText(text)
      return true
    }
  } catch {
    // Fall through to the legacy selection copy below.
  }
  try {
    const textarea = document.createElement('textarea')
    textarea.value = text
    textarea.setAttribute('readonly', '')
    textarea.style.position = 'fixed'
    textarea.style.opacity = '0'
    document.body.appendChild(textarea)
    textarea.select()
    const copied =
      typeof document.execCommand === 'function' && document.execCommand('copy')
    textarea.remove()
    return copied
  } catch {
    return false
  }
}

function fileUrlState(
  path: string,
  line1: number,
  char1?: number,
  pin: string = snapshotId,
): UrlState {
  const state: UrlState = { path, line: line1 }
  if (char1 !== undefined) state.char = char1
  if (pin) state.snapshot = pin
  return state
}

function syncFilePermalink(state: UrlState): void {
  if (!filePermalinkEl || !state.path) return
  filePermalinkEl.href = buildFilePermalink(
    state.path,
    state.line && state.line >= 1 ? state.line : 1,
    state.char,
  )
  if (filePermalinkStatusEl) {
    filePermalinkStatusEl.textContent = ''
    filePermalinkStatusEl.classList.remove('error')
  }
}

function recordState(state: UrlState, mode: 'push' | 'replace' = 'push') {
  viewPinnedSnapshotId = state.snapshot ?? null
  viewPinnedSnapshotUnavailable = false
  const params = new URLSearchParams()
  if (state.q) params.set('q', state.q)
  if (state.container !== undefined) params.set('container', state.container)
  if (state.mode && state.mode !== 'full') params.set('mode', state.mode)
  if (state.dir !== undefined) params.set('dir', state.dir)
  if (state.path) params.set('path', state.path)
  if (state.line) params.set('line', String(state.line))
  if (state.char) params.set('char', String(state.char))
  if (state.snapshot) params.set('snapshot_id', state.snapshot)
  if (state.mount !== undefined) params.set('mount', state.mount)
  const suffix = params.toString()
  const url = `${location.pathname}${suffix ? `?${suffix}` : ''}`
  if (mode === 'replace') history.replaceState(state, '', url)
  else history.pushState(state, '', url)
  syncFilePermalink(state)
  syncMountSelectorUi()
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

const searchFieldEl = document.getElementById('search-field') as HTMLDivElement
const searchInput = document.getElementById('search') as HTMLInputElement
const basenamePrefixSuggestionsEl = document.getElementById(
  'basename-prefix-suggestions',
) as HTMLDivElement
const pathPrefixSuggestionsEl = document.getElementById(
  'path-prefix-suggestions',
) as HTMLDivElement
const symbolPrefixSuggestionsEl = document.getElementById(
  'symbol-prefix-suggestions',
) as HTMLDivElement
const searchModeEl = document.getElementById('search-mode') as HTMLSelectElement
const searchModePathPrefixEl = document.getElementById(
  'search-mode-path-prefix',
) as HTMLOptionElement | null
const searchModeBasenameEl = document.getElementById(
  'search-mode-basename',
) as HTMLOptionElement | null
const searchModeBasenamePrefixEl = document.getElementById(
  'search-mode-basename-prefix',
) as HTMLOptionElement | null
const searchModeSymbolPrefixEl = document.getElementById(
  'search-mode-symbol-prefix',
) as HTMLOptionElement | null
const searchModeSymbolSubstringEl = document.getElementById(
  'search-mode-symbol-substring',
) as HTMLOptionElement | null
const searchModeSymbolQualifiedEl = document.getElementById(
  'search-mode-symbol-qualified',
) as HTMLOptionElement | null
const searchModeLiteralPagedEl = document.getElementById(
  'search-mode-literal-paged',
) as HTMLOptionElement | null
const literalPageLimitWrapEl = document.getElementById(
  'literal-page-limit-wrap',
) as HTMLSpanElement | null
const literalPageLimitInputEl = document.getElementById(
  'literal-page-limit',
) as HTMLInputElement | null
const literalPageLimitErrorEl = document.getElementById(
  'literal-page-limit-error',
) as HTMLSpanElement | null
const qualifiedContainerInput = document.getElementById(
  'symbol-qualified-container',
) as HTMLInputElement
const searchMountWrapEl = document.getElementById(
  'search-mount-wrap',
) as HTMLSpanElement | null
const searchMountEl = document.getElementById(
  'search-mount',
) as HTMLSelectElement | null
const searchMountClearEl = document.getElementById(
  'search-mount-clear',
) as HTMLButtonElement | null
let searchMode: SearchMode = 'full'
/** Set when an Enter keydown consumed a selected suggestion so repeated
 * keydown events from the same held key cannot fall through to explicit
 * search while the asynchronous file open is still pending. Cleared on keyup
 * or the next non-repeat keydown. */
let suggestionEnterConsumed = false
const statsEl = document.getElementById('stats') as HTMLDivElement
const treeEl = document.getElementById('tree') as HTMLElement
const resultsEl = document.getElementById('results') as HTMLDivElement
const editorEl = document.getElementById('editor') as HTMLDivElement
const filebarEl = document.getElementById('filebar') as HTMLDivElement
const viewerEl = document.getElementById('viewer') as HTMLElement
const fileFindEl = document.getElementById('file-find') as HTMLDivElement
const symbolLocationContextEl = document.getElementById(
  'symbol-location-context',
) as HTMLDivElement
const outlineEl = document.getElementById('outline') as HTMLDetailsElement
const outlineListEl = document.getElementById('outline-list') as HTMLDivElement
const welcomeEl = document.getElementById('welcome') as HTMLDivElement
const xrefEl = document.getElementById('xref') as HTMLElement
const xrefResizerEl = document.getElementById('xref-resizer') as HTMLElement | null

const XREF_WIDTH_DEFAULT = 330
const XREF_WIDTH_MIN = 280
const XREF_WIDTH_MAX = 760
const xrefWidthKey = 'openxref.xrefWidth'

function clampXrefWidth(width: number): number {
  return Math.round(Math.max(XREF_WIDTH_MIN, Math.min(XREF_WIDTH_MAX, width)))
}

/** Preferred width survives a narrow window; only the displayed width is
 * clamped by the current viewport. */
function displayXrefWidth(preferred: number): number {
  return clampXrefWidth(Math.min(preferred, window.innerWidth - 520))
}

function applyXrefWidth(preferred: number, persist: boolean) {
  const shown = displayXrefWidth(preferred)
  document.documentElement.style.setProperty('--xref-width', `${shown}px`)
  if (xrefResizerEl) {
    xrefResizerEl.setAttribute('aria-valuemin', String(XREF_WIDTH_MIN))
    xrefResizerEl.setAttribute('aria-valuemax', String(XREF_WIDTH_MAX))
    xrefResizerEl.setAttribute('aria-valuenow', String(preferred))
    xrefResizerEl.setAttribute('aria-valuetext', `${preferred} pixels`)
  }
  if (persist) {
    try {
      localStorage.setItem(xrefWidthKey, String(preferred))
    } catch {
      // Storage can be unavailable in hardened/private contexts.
    }
  }
}

const storedXrefWidth = Number.parseInt(
  (() => {
    try {
      return localStorage.getItem(xrefWidthKey) ?? ''
    } catch {
      return ''
    }
  })(),
  10,
)
let preferredXrefWidth =
  Number.isFinite(storedXrefWidth) && storedXrefWidth > 0
    ? clampXrefWidth(storedXrefWidth)
    : XREF_WIDTH_DEFAULT
applyXrefWidth(preferredXrefWidth, false)

function setPreferredXrefWidth(width: number) {
  preferredXrefWidth = clampXrefWidth(width)
  applyXrefWidth(preferredXrefWidth, true)
}

if (xrefResizerEl) {
  let dragging = false
  let startX = 0
  let startWidth = 0

  const finish = () => {
    if (!dragging) return
    dragging = false
    xrefResizerEl.classList.remove('dragging')
    document.body.classList.remove('xref-resizing')
    window.removeEventListener('pointermove', move)
    window.removeEventListener('pointerup', finish)
    window.removeEventListener('pointercancel', finish)
    setPreferredXrefWidth(xrefEl.getBoundingClientRect().width)
  }
  const move = (event: PointerEvent) => {
    if (!dragging) return
    // The handle is on the left edge: dragging left widens the panel.
    applyXrefWidth(startWidth + startX - event.clientX, false)
  }

  xrefResizerEl.addEventListener('pointerdown', (event) => {
    if (event.button !== 0) return
    event.preventDefault()
    dragging = true
    startX = event.clientX
    startWidth = xrefEl.getBoundingClientRect().width
    xrefResizerEl.setPointerCapture(event.pointerId)
    xrefResizerEl.classList.add('dragging')
    document.body.classList.add('xref-resizing')
    window.addEventListener('pointermove', move)
    window.addEventListener('pointerup', finish)
    window.addEventListener('pointercancel', finish)
  })
  xrefResizerEl.addEventListener('dblclick', () => {
    setPreferredXrefWidth(XREF_WIDTH_DEFAULT)
  })
  xrefResizerEl.addEventListener('keydown', (event) => {
    let next: number | null = null
    if (event.key === 'ArrowLeft') next = preferredXrefWidth + 20
    else if (event.key === 'ArrowRight') next = preferredXrefWidth - 20
    else if (event.key === 'Home') next = XREF_WIDTH_DEFAULT
    else if (event.key === 'End') next = XREF_WIDTH_MAX
    if (next == null) return
    event.preventDefault()
    setPreferredXrefWidth(next)
  })
  window.addEventListener('resize', () => {
    // Recompute only the displayed width; keep the persisted preference.
    applyXrefWidth(preferredXrefWidth, false)
  })
}

let snapshotId = ''
/** Known origins advertised by the loaded snapshot's stats coverage metadata.
 * Captured together with the stats snapshot_id; never guessed from requests or
 * inferred from an unrelated/current snapshot. The baseline `l1` origin is
 * always known from the server contract and added separately. */
let snapshotCoverageOrigins: { snapshot: string; origins: string[] } = {
  snapshot: '',
  origins: [],
}
function knownOriginsForSnapshot(snapshot: string): string[] {
  const origins = new Set<string>()
  if (
    snapshot &&
    snapshotCoverageOrigins.snapshot === snapshot &&
    Array.isArray(snapshotCoverageOrigins.origins)
  ) {
    for (const origin of snapshotCoverageOrigins.origins) {
      if (typeof origin === 'string' && origin.length > 0) origins.add(origin)
    }
  }
  origins.add('l1')
  return [...origins].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0))
}
/** Explicit pin captured by the current view/URL, or null when the view has
 * no pin and follows the loaded snapshot. */
let viewPinnedSnapshotId: string | null = null
/** True while the current view is a pinned URL whose snapshot is unavailable
 * on this loaded server; suggestions must never substitute snapshotId. */
let viewPinnedSnapshotUnavailable = false
let currentPath: string | null = null
/** Explicit file-history panel request ownership; independent of viewEpoch
 * so opening/closing the panel never invalidates in-flight file/xref/refs
 * requests for the rendered file. */
let fileHistoryToken = 0
let fileHistoryPanel: {
  token: number
  path: string
  snapshot: string
  epoch: number
  detail: number
} | null = null
let fileHistoryCapability: boolean | null = null
let fileHistoryPagesCapability: boolean | null = null
/** #279 opt-in mount file history requires BOTH the advertised feature and
 * endpoint from the real capabilities response; never inferred from ordinary
 * file_history or router guesses. */
let mountFileHistoryCapability = false
let mountFileHistoryCapabilityIssue: string | null = null
/** #287 independent mount file blame capability: both the advertised feature
 * and the route endpoint are required; mount-history-only or single-repo
 * capabilities never authorize it. */
let mountFileBlameCapability = false
let mountFileBlameCapabilityIssue: string | null = null
/** Independent #93 directory-history panel capability/request ownership. */
let directoryHistoryCapability = false
let directoryHistoryToken = 0
let directoryHistoryPanel: {
  token: number
  path: string
  snapshot: string
  epoch: number
  detail: number
} | null = null
let directoryHistoryPagesCapability = false
/** Independent #124 recursive descendant-directory panel capability/request
 * ownership. Does not reuse or change viewEpoch/searchRequestSeq/detailEpoch. */
let treeDescendantCapability = false
let treeDescendantToken = 0
let treeDescendantPanel: {
  token: number
  directory: string
  snapshot: string
  epoch: number
  detail: number
} | null = null
/** Independent #129 stored-SCIP-relationships panel capability/request
 * ownership. Does not reuse or change viewEpoch/searchRequestSeq/detailEpoch. */
let relationshipsCapability = false
let relationshipsToken = 0
interface RelationshipsPanelState {
  token: number
  symbolId: number
  snapshot: string
  direction: 'incoming' | 'outgoing'
  epoch: number
  detail: number
  path: string
  entry: HTMLButtonElement
  panel: HTMLElement
}
let relationshipsPanel: RelationshipsPanelState | null = null
/** Independent #297 bounded one-origin two-hop raw relationship neighborhood
 * capability/request ownership. It is deliberately separate from #129
 * relationshipsCapability/relationshipsToken: the single-hop panel keeps its
 * own behavior, while open panels remain mutually exclusive in #xref. */
let relationshipNeighborhoodCapability = false
let relationshipNeighborhoodCapabilityIssue: string | null =
  'capabilities_unavailable'
let relationshipNeighborhoodToken = 0
type RelationshipNeighborhoodDirection = 'incoming' | 'outgoing'
interface RelationshipNeighborhoodPanelState {
  token: number
  symbolId: number
  snapshot: string
  origin: string
  direction: RelationshipNeighborhoodDirection
  depth: 1 | 2
  epoch: number
  detail: number
  path: string
  entry: HTMLButtonElement
  panel: HTMLElement
}
let relationshipNeighborhoodPanel: RelationshipNeighborhoodPanelState | null =
  null
/** Independent #130/#134 source preview ownership for reference rows and
 * concrete xref locations. One shared state/token guarantees definition and
 * reference previews are mutually exclusive; it never reuses or changes
 * shared viewEpoch/searchRequestSeq/detailEpoch semantics. */
type SourcePreviewKind = 'reference' | 'definition'
let refPreviewToken = 0
interface RefPreviewState {
  token: number
  kind: SourcePreviewKind
  snapshot: string
  refPath: string
  line0: number
  character: number
  endLine: number
  endCharacter: number
  role: string
  occurrenceKey: string
  symbolId: number
  epoch: number
  detail: number
  contextPath: string
  entry: HTMLButtonElement
  anchorEl: HTMLElement
  panel: HTMLElement
}
let refPreviewPanel: RefPreviewState | null = null
/** Independent ownership for the stateful #96 paged directory-history
 * session. Closing/reopening/leaving the panel gets a fresh identity and can
 * never reuse/continue an old page_token or accept its late success/error. */
let directoryHistoryPageToken = 0
interface DirectoryHistoryPageSession {
  identity: number
  panelToken: number
  path: string
  snapshot: string
  epoch: number
  detail: number
  nextToken: string | null
  inFlight: boolean
  restarting: boolean
  failed: boolean
  entries: FileHistoryEntry[]
  pagesLoaded: number
  panel: HTMLElement
  bodyEl: HTMLElement | null
  rangeEl: HTMLElement | null
  statusEl: HTMLElement | null
  listEl: HTMLElement | null
  controlsEl: HTMLElement | null
}
let activeDirectoryHistoryPageSession: DirectoryHistoryPageSession | null = null
/** Exact filename search is opt-in via capabilities `features.file_basename_top_k`. */
let fileBasenameCapability = false
/** Filename-prefix search has its own capability bit (#90/#91). */
let fileBasenamePrefixCapability = false
/** Raw full-path prefix search is enabled only when capabilities.endpoints
 * advertises the #74 route. */
let filePathPrefixCapability = false
/** #315/#317 explicit Literal (paged) requires features.literal_fulltext_cursor,
 * endpoints /api/v1/search/literal and the closed fixed detail contract. */
let literalPagedCapability = false
let literalPagedCapabilityIssue: string | null = 'capabilities_unavailable'
/** Symbol-name prefix mode (#106) requires both #103 candidates and #105
 * single-identity location lookup; neither feature degrades to another mode. */
let symbolNamePrefixCapability = false
/** Symbol-substring mode (#110) requires both #109 substring candidates
 * (default disabled) and #105 single-identity location lookup for selecting a
 * candidate; missing capabilities never render as an empty result. */
let symbolNameSubstringCapability = false
let symbolNameQualifiedCapability = false
let symbolLocationCapability = false
/** #286 selected-symbol details is advertised only in capabilities.endpoints
 * (no feature key); absent/unknown capabilities never guess support. */
let symbolDetailsCapability = false
/** #143 exact_path refs filtering is opt-in and never emulated locally. */
let refsExactPathCapability = false
function symbolNamePrefixModeAvailable(): boolean {
  return symbolNamePrefixCapability && symbolLocationCapability
}
function symbolNameSubstringModeAvailable(): boolean {
  return symbolNameSubstringCapability && symbolLocationCapability
}
function symbolNameQualifiedModeAvailable(): boolean {
  return symbolNameQualifiedCapability && symbolLocationCapability
}
/** Independent ownership for selecting one candidate and fetching its #105
 * location. Candidate search responses use the existing search sequencing;
 * this token lets a newer explicit candidate selection or any view/pin change
 * drop an older location response without touching result/search state. */
let symbolLocationRequestSeq = 0
let activeSymbolLocationRequest: {
  seq: number
  kind: 'results' | 'suggestion'
  snapshotId: string
  symbolId: number
  row: HTMLButtonElement
  loading: HTMLElement | null
} | null = null
/** Independent #291 symbol-details request/panel ownership. Opening/closing the
 * details panel never changes the #105 location selection flow. */
let symbolDetailsRequestSeq = 0
let activeSymbolDetailsRequest: {
  seq: number
  snapshotId: string
  symbolId: number
  button: HTMLButtonElement
  row: HTMLButtonElement
  panel: HTMLElement
} | null = null
let currentSymbolDetailsPanel: {
  panel: HTMLElement
  button: HTMLButtonElement
  snapshotId: string
  symbolId: number
  state: 'loading' | 'loaded' | 'error' | 'unavailable'
} | null = null
interface SymbolPrefixCandidateView {
  response: SymbolNamePrefixResponse
  searchSeq: number
  epoch: number
  detail: number
  snapshotId: string
}
let activeSymbolPrefixCandidates: SymbolPrefixCandidateView | null = null
interface SymbolSubstringCandidateView {
  response: SymbolNameSubstringResponse
  searchSeq: number
  epoch: number
  detail: number
  snapshotId: string
}
let activeSymbolSubstringCandidates: SymbolSubstringCandidateView | null = null
interface SymbolQualifiedCandidateView {
  response: SymbolNameQualifiedResponse
  token: number
  snapshotId: string
  container: string
  name: string
}
let activeSymbolQualifiedCandidates: SymbolQualifiedCandidateView | null = null
let activeSymbolLocationContext: SymbolLocationContext | null = null
interface SymbolPrefixFirstPageRequest {
  requestId: number
  epoch: number
  query: string
  pin: string
  placeholder: HTMLDivElement
}
let activeSymbolPrefixFirstPage: SymbolPrefixFirstPageRequest | null = null
interface SymbolSubstringFirstPageRequest {
  requestId: number
  epoch: number
  query: string
  pin: string
  placeholder: HTMLDivElement
}
let activeSymbolSubstringFirstPage: SymbolSubstringFirstPageRequest | null = null
let symbolQualifiedRequestSeq = 0
interface SymbolQualifiedFirstPageRequest {
  token: number
  query: string
  container: string
  pin: string
  placeholder: HTMLDivElement
}
let activeSymbolQualifiedFirstPage: SymbolQualifiedFirstPageRequest | null = null
/** Independent ownership for the stateful #84 paged history session. It is
 * deliberately separate from fileHistoryToken: closing and reopening the
 * same path gets a fresh identity and can never reuse/continue an old
 * page_token or accept its late success/error. */
let fileHistoryPageToken = 0
interface FileHistoryPageSession {
  identity: number
  panelToken: number
  path: string
  snapshot: string
  epoch: number
  detail: number
  nextToken: string | null
  inFlight: boolean
  restarting: boolean
  failed: boolean
  entries: FileHistoryEntry[]
  pagesLoaded: number
  panel: HTMLElement
  body: HTMLElement | null
  rangeEl: HTMLElement | null
  statusEl: HTMLElement | null
  listEl: HTMLElement | null
  controlsEl: HTMLElement | null
}
let activeFileHistoryPageSession: FileHistoryPageSession | null = null
/** #255 explicit file-history version verification ownership. Independent of
 * row paging tokens; every close/file/pin/base/panel swap cancels or ignores
 * pending row-local workspace/file identity checks. */
let fileHistoryVersionSeq = 0
let activeFileHistoryVersionRequest: {
  seq: number
  abort: AbortController
  row: HTMLElement
  reset: () => void
} | null = null
let historyVersionFieldSeq = 0
/** Explicit blame-panel request ownership; independent of viewEpoch so
 * opening/closing the panel never invalidates in-flight file/xref/refs
 * requests. A token is reused for stale path/range/pin/closed-panel drops. */
let fileBlameToken = 0
let fileBlamePanel: {
  token: number
  path: string
  snapshot: string
  startLine: number
  endLine: number
  loadedStart: number
  loadedEnd: number
  epoch: number
  detail: number
} | null = null
let fileBlameCapability: boolean | null = null
/** Independent #287 mount-blame panel request ownership, separate from the
 * ordinary single-repo blame panel so opening/closing either never mutates
 * the other's contract. Every close/file/pin/range/panel check drops stale
 * responses. */
let mountBlameToken = 0
interface MountBlamePanelState {
  token: number
  path: string
  snapshot: string
  epoch: number
  detail: number
  loadedStart: number
  loadedEnd: number
  totalLines: number
  blameTailKnown: boolean
  blameMaxLine: number
  mount: string
  projectName: string
  recordedCommit: string
  workspacePath: string
  repoRelativePath: string
  startLine: number
  endLine: number
  panel: HTMLElement
  form: HTMLFormElement | null
  startInput: HTMLInputElement | null
  endInput: HTMLInputElement | null
  rangeError: HTMLElement | null
  results: HTMLElement | null
  requestSeq: number
  inFlightRange: { start: number; end: number } | null
}
let mountBlamePanel: MountBlamePanelState | null = null
/** Explicit read-only fixed-pair diff panel request ownership; independent of
 * viewEpoch so opening/closing never invalidates in-flight file/xref/refs. */
let fileDiffToken = 0
let fileDiffPanel: {
  token: number
  path: string
  snapshot: string
  oldPin: string
  newPin: string
  epoch: number
  detail: number
} | null = null
let fileDiffCapability: boolean | null = null
let fileDiffPair: { oldSnapshotId: string; newSnapshotId: string } | null = null
/** #295 independent explicit fixed-pair mount diff panel ownership and
 * capability. It never reuses single-repo file_diff_pair or mount history/blame
 * authorization and only exists when feature + endpoint + closed pair all
 * agree with the current loaded snapshot. */
let mountDiffToken = 0
let mountFileDiffCapability = false
let mountFileDiffCapabilityIssue: string | null = 'capabilities_unavailable'
let mountFileDiffPair: { oldSnapshotId: string; newSnapshotId: string } | null = null
interface MountDiffPanelState {
  token: number
  path: string
  snapshot: string
  oldPin: string
  newPin: string
  epoch: number
  detail: number
  panel: HTMLElement
  mount: string
  projectName: string
  recordedCommit: string
  workspacePath: string
  repoRelativePath: string
}
let mountDiffPanel: MountDiffPanelState | null = null
/** #156 whole-file literal find in the open file view. Independent of
 * viewEpoch/detailEpoch/xref panels: Find requests never navigate, modify URL
 * or history, clear source, or steal focus. */
let fileFindCapability = false
let fileFindPanelOpen = false
let fileFindToken = 0
let fileFindNavigationToken = 0
/** Monotonic reading-navigation intent sequence. Every openFile call and every
 * in-window selectCommitted navigation bumps it, so a stale deferred Find
 * jump cannot commit over a newer same-file Outline/navigation intent. */
let viewNavigationSeq = 0
let fileFindEscapeListenerBound = false
let fileFindInputEl: HTMLInputElement | null = null
let fileFindStatusEl: HTMLElement | null = null
let fileFindResultsEl: HTMLElement | null = null
let fileFindNoteEl: HTMLElement | null = null
/** Fixed snapshot pin of the currently rendered file view; null outside an
 * editor view or after snapshot invalidation. Find requires this AND the
 * capability AND pin === loaded snapshotId. */
let currentFilePin: string | null = null
interface FileFindState {
  token: number
  snapshotId: string
  path: string
  needle: string
  phase: 'loading' | 'success' | 'error'
  outcome?: FileLiteralOutcome
  entries: FileFindEntry[]
  activeIndex: number | null
  errorKind?: string
  errorCode?: string
  httpStatus?: number
}
let fileFindState: FileFindState | null = null
const FILE_BLAME_MAX_LINES = 200
const MOUNT_BLAME_MAX_LINES = 200
const MOUNT_BLAME_MAX_OUTPUT_BYTES = 262144
const MOUNT_BLAME_TIMEOUT_MS = 5000
/** Directory page size when the backend advertises #38 pagination. */
const DIRECTORY_PAGE_SIZE = 50
/** Hard client cap on rendered directory rows; reaching it stops pagination. */
const DIRECTORY_ROW_LIMIT = 1000
type DirectoryPaginationMode = 'unknown' | 'paged' | 'legacy' | 'error'
let directoryPaginationMode: DirectoryPaginationMode = 'unknown'
let directoryPageSizeMax = DIRECTORY_PAGE_SIZE
let directoryCapabilityError: string | null = null
/** Sidebar tree instance/epoch. Every response/render checks this together
 * with the captured API base, raw snapshot pin, literal parent path and
 * per-directory request token so stale or cross-directory work cannot revive. */
let sidebarTreeEpoch = 0

/** Test-only automation hook (same spirit as __xrefView) so Playwright tests
 * can exercise the bounded DOM cap without rendering 1000 rows. This is not a
 * supported production configuration/API surface; production uses
 * DIRECTORY_ROW_LIMIT. */
function directoryRowLimit(): number {
  const configured = (
    window as unknown as { __OPENXREF_DIRECTORY_ROW_LIMIT__?: unknown }
  ).__OPENXREF_DIRECTORY_ROW_LIMIT__
  return typeof configured === 'number' &&
    Number.isFinite(configured) &&
    configured >= 1
    ? Math.floor(configured)
    : DIRECTORY_ROW_LIMIT
}

function parseFileDiffPair(caps: CapabilitiesResponse): {
  oldSnapshotId: string
  newSnapshotId: string
} | null {
  if (caps.features?.file_diff !== true) return null
  const pair = caps.file_diff_pair
  if (
    !pair ||
    typeof pair.old_snapshot_id !== 'string' ||
    typeof pair.new_snapshot_id !== 'string' ||
    !pair.old_snapshot_id ||
    !pair.new_snapshot_id
  ) {
    return null
  }
  return {
    oldSnapshotId: pair.old_snapshot_id,
    newSnapshotId: pair.new_snapshot_id,
  }
}

function parseMountFileDiffCapability(caps: CapabilitiesResponse): {
  pair: { oldSnapshotId: string; newSnapshotId: string } | null
  issue: string | null
} {
  if (caps.features?.mount_file_diff !== true) {
    return {
      pair: null,
      issue: 'features.mount_file_diff_not_advertised',
    }
  }
  if (
    !Array.isArray(caps.endpoints) ||
    !caps.endpoints.includes('/api/v1/file/mount-diff')
  ) {
    return { pair: null, issue: 'endpoints_missing_mount_diff' }
  }
  const pair = caps.mount_file_diff_pair
  if (
    !pair ||
    typeof pair !== 'object' ||
    Array.isArray(pair) ||
    !hasExactKeys(pair as Record<string, unknown>, [
      'old_snapshot_id',
      'new_snapshot_id',
    ])
  ) {
    return { pair: null, issue: 'mount_file_diff_pair_invalid' }
  }
  const oldId = pair.old_snapshot_id
  const newId = pair.new_snapshot_id
  if (
    typeof oldId !== 'string' ||
    typeof newId !== 'string' ||
    !oldId ||
    !newId ||
    oldId.trim() !== oldId ||
    newId.trim() !== newId ||
    /[\r\n]/.test(oldId) ||
    /[\r\n]/.test(newId)
  ) {
    return { pair: null, issue: 'mount_file_diff_pair_invalid' }
  }
  if (typeof caps.snapshot_id !== 'string' || !caps.snapshot_id) {
    return { pair: null, issue: 'mount_file_diff_pair_snapshot_unverified' }
  }
  if (newId !== caps.snapshot_id) {
    return { pair: null, issue: 'mount_file_diff_pair_snapshot_mismatch' }
  }
  return {
    pair: { oldSnapshotId: oldId, newSnapshotId: newId },
    issue: null,
  }
}

/** #297 independent capability gate: feature, exact default route and all five
 * supported compile-time bounded limits must agree. Nothing falls back to
 * features.relationships or guesses limits/defaults. */
function parseRelationshipNeighborhoodCapability(caps: CapabilitiesResponse): {
  available: boolean
  issue: string | null
} {
  if (caps.features?.relationship_neighborhood !== true) {
    return {
      available: false,
      issue: 'features.relationship_neighborhood_not_advertised',
    }
  }
  if (
    !Array.isArray(caps.endpoints) ||
    !caps.endpoints.includes(RELATIONSHIP_NEIGHBORHOOD_ENDPOINT)
  ) {
    return {
      available: false,
      issue: 'endpoints_missing_relationship_neighborhood',
    }
  }
  const rawLimits: unknown = caps.limits
  if (
    !rawLimits ||
    typeof rawLimits !== 'object' ||
    Array.isArray(rawLimits)
  ) {
    return {
      available: false,
      issue: 'relationship_neighborhood_limits_invalid',
    }
  }
  const limits = rawLimits as Record<string, unknown>
  const expectedLimits: Array<[string, number]> = [
    [
      'relationship_neighborhood_depth_default',
      RELATIONSHIP_NEIGHBORHOOD_DEFAULT_DEPTH,
    ],
    ['relationship_neighborhood_depth_max', RELATIONSHIP_NEIGHBORHOOD_MAX_DEPTH],
    ['relationship_neighborhood_nodes_max', RELATIONSHIP_NEIGHBORHOOD_MAX_NODES],
    ['relationship_neighborhood_edges_max', RELATIONSHIP_NEIGHBORHOOD_MAX_EDGES],
    [
      'relationship_neighborhood_output_bytes_max',
      RELATIONSHIP_NEIGHBORHOOD_MAX_OUTPUT_BYTES,
    ],
  ]
  for (const [key] of expectedLimits) {
    const value = limits[key]
    if (
      typeof value !== 'number' ||
      !Number.isSafeInteger(value) ||
      value < 1
    ) {
      return {
        available: false,
        issue: 'relationship_neighborhood_limits_invalid',
      }
    }
  }
  for (const [key, expected] of expectedLimits) {
    if (limits[key] !== expected) {
      return {
        available: false,
        issue: 'relationship_neighborhood_limits_unsupported',
      }
    }
  }
  return { available: true, issue: null }
}

async function loadDirectoryPaginationCapability() {
  // Capability rediscovery invalidates any open/in-flight #297 panel and
  // #317 continuation so a changed capability set can never leave stale
  // loading/result DOM behind.
  invalidateRelationshipNeighborhoodPanel()
  invalidateLiteralPagedSearch()
  literalPagedCapability = false
  literalPagedCapabilityIssue = 'capabilities_unavailable'
  directoryPaginationMode = 'unknown'
  directoryPageSizeMax = DIRECTORY_PAGE_SIZE
  directoryCapabilityError = null
  fileHistoryCapability = null
  fileHistoryPagesCapability = null
  mountFileHistoryCapability = false
  mountFileHistoryCapabilityIssue = 'capabilities_unavailable'
  mountFileBlameCapability = false
  mountFileBlameCapabilityIssue = 'capabilities_unavailable'
  mountFileDiffCapability = false
  mountFileDiffCapabilityIssue = 'capabilities_unavailable'
  mountFileDiffPair = null
  directoryHistoryCapability = false
  directoryHistoryPagesCapability = false
  treeDescendantCapability = false
  relationshipsCapability = false
  relationshipNeighborhoodCapability = false
  relationshipNeighborhoodCapabilityIssue = 'capabilities_unavailable'
  fileBasenameCapability = false
  fileBasenamePrefixCapability = false
  filePathPrefixCapability = false
  symbolNamePrefixCapability = false
  symbolNameSubstringCapability = false
  symbolNameQualifiedCapability = false
  symbolLocationCapability = false
  symbolDetailsCapability = false
  refsExactPathCapability = false
  fileBlameCapability = null
  fileDiffCapability = null
  fileDiffPair = null
  fileFindCapability = false
  syncBasenameModeOptions()
  try {
    const caps = await api<CapabilitiesResponse>('/api/v1/capabilities')
    fileHistoryCapability = caps.features?.file_history === true
    fileHistoryPagesCapability = caps.features?.file_history_pages === true
    const mountHistoryFeature = caps.features?.mount_file_history === true
    const mountHistoryEndpoint =
      Array.isArray(caps.endpoints) &&
      caps.endpoints.includes('/api/v1/file/mount-history')
    mountFileHistoryCapability = mountHistoryFeature && mountHistoryEndpoint
    mountFileHistoryCapabilityIssue = mountFileHistoryCapability
      ? null
      : !mountHistoryFeature
        ? 'features.mount_file_history_not_advertised'
        : 'endpoints_missing_mount_history'
    const mountBlameFeature = caps.features?.mount_file_blame === true
    const mountBlameEndpoint =
      Array.isArray(caps.endpoints) &&
      caps.endpoints.includes('/api/v1/file/mount-blame')
    mountFileBlameCapability = mountBlameFeature && mountBlameEndpoint
    mountFileBlameCapabilityIssue = mountFileBlameCapability
      ? null
      : !mountBlameFeature
        ? 'features.mount_file_blame_not_advertised'
        : 'endpoints_missing_mount_blame'
    const mountDiff = parseMountFileDiffCapability(caps)
    mountFileDiffCapability = mountDiff.pair !== null
    mountFileDiffCapabilityIssue = mountDiff.issue
    mountFileDiffPair = mountDiff.pair
    directoryHistoryCapability = caps.features?.directory_history === true
    directoryHistoryPagesCapability =
      caps.features?.directory_history_pages === true
    treeDescendantCapability =
      caps.features?.tree_descendant_top_k === true
    relationshipsCapability = caps.features?.relationships === true
    const relationshipNeighborhoodCap =
      parseRelationshipNeighborhoodCapability(caps)
    relationshipNeighborhoodCapability =
      relationshipNeighborhoodCap.available
    relationshipNeighborhoodCapabilityIssue = relationshipNeighborhoodCap.issue
    fileBasenameCapability = caps.features?.file_basename_top_k === true
    fileBasenamePrefixCapability = caps.features?.file_basename_prefix_top_k === true
    filePathPrefixCapability =
      Array.isArray(caps.endpoints) &&
      caps.endpoints.includes('/api/v1/files/prefix')
    const literalCap = parseLiteralFulltextCursorCapability(caps)
    literalPagedCapability = literalCap.available
    literalPagedCapabilityIssue = literalCap.issue
    symbolNamePrefixCapability = caps.features?.symbol_name_prefix_top_k === true
    symbolNameSubstringCapability =
      caps.features?.symbol_name_substring_top_k === true
    symbolNameQualifiedCapability =
      caps.features?.symbol_name_qualified_top_k === true
    symbolLocationCapability = caps.features?.symbol_location_by_id === true
    symbolDetailsCapability =
      Array.isArray(caps.endpoints) &&
      caps.endpoints.includes('/api/v1/symbols/details')
    refsExactPathCapability = caps.features?.refs_exact_path === true
    fileBlameCapability = caps.features?.file_blame === true
    fileDiffCapability = caps.features?.file_diff === true
    fileDiffPair = parseFileDiffPair(caps)
    fileFindCapability = caps.features?.file_literal_find === true
    syncBasenameModeOptions()
    if (caps.features?.tree_direct_children_pagination === true) {
      directoryPaginationMode = 'paged'
      const max = caps.limits?.tree_page_size_max
      if (typeof max === 'number' && Number.isFinite(max) && max >= 1) {
        directoryPageSizeMax = Math.max(1, Math.min(DIRECTORY_PAGE_SIZE, Math.floor(max)))
      }
    } else {
      // Missing or false feature field: old backend. Keep the legacy
      // no-limit path, but the directory view marks it as possibly incomplete.
      directoryPaginationMode = 'legacy'
    }
    syncRelationshipNeighborhoodEntryCapability()
  } catch (e) {
    if (e instanceof ApiError && e.status === 404) {
      fileHistoryCapability = false
      fileHistoryPagesCapability = false
      mountFileHistoryCapability = false
      mountFileHistoryCapabilityIssue = 'capabilities_unavailable'
      mountFileBlameCapability = false
      mountFileBlameCapabilityIssue = 'capabilities_unavailable'
      mountFileDiffCapability = false
      mountFileDiffCapabilityIssue = 'capabilities_unavailable'
      mountFileDiffPair = null
      directoryHistoryCapability = false
      directoryHistoryPagesCapability = false
      treeDescendantCapability = false
      relationshipsCapability = false
      relationshipNeighborhoodCapability = false
      relationshipNeighborhoodCapabilityIssue = 'capabilities_unavailable'
      fileBasenameCapability = false
      fileBasenamePrefixCapability = false
      filePathPrefixCapability = false
      literalPagedCapability = false
      literalPagedCapabilityIssue = 'capabilities_unavailable'
      symbolNamePrefixCapability = false
      symbolNameSubstringCapability = false
      symbolNameQualifiedCapability = false
      symbolLocationCapability = false
      symbolDetailsCapability = false
      refsExactPathCapability = false
      fileBlameCapability = false
      fileDiffCapability = false
      fileDiffPair = null
      fileFindCapability = false
      directoryPaginationMode = 'legacy'
      syncBasenameModeOptions()
      syncRelationshipNeighborhoodEntryCapability()
      return
    }
    // Transient failure (5xx/network/parse): never silently downgrade to the
    // unbounded legacy directory request; expose an explicit retryable error.
    fileHistoryPagesCapability = false
    mountFileHistoryCapability = false
    mountFileHistoryCapabilityIssue = 'capabilities_unavailable'
    mountFileBlameCapability = false
    mountFileBlameCapabilityIssue = 'capabilities_unavailable'
    mountFileDiffCapability = false
    mountFileDiffCapabilityIssue = 'capabilities_unavailable'
    mountFileDiffPair = null
    directoryHistoryCapability = false
    directoryHistoryPagesCapability = false
    treeDescendantCapability = false
    relationshipsCapability = false
    relationshipNeighborhoodCapability = false
    relationshipNeighborhoodCapabilityIssue = 'capabilities_unavailable'
    fileBasenameCapability = false
    fileBasenamePrefixCapability = false
    filePathPrefixCapability = false
    literalPagedCapability = false
    literalPagedCapabilityIssue = 'capabilities_unavailable'
    symbolNamePrefixCapability = false
    symbolNameSubstringCapability = false
    symbolNameQualifiedCapability = false
    symbolLocationCapability = false
    symbolDetailsCapability = false
    refsExactPathCapability = false
    fileDiffCapability = false
    fileDiffPair = null
    fileFindCapability = false
    directoryPaginationMode = 'error'
    directoryCapabilityError = String(e)
    syncBasenameModeOptions()
  }
  syncRelationshipNeighborhoodEntryCapability()
}

/** Expose Exact filename / Filename prefix mode entries only when their own
 * capability bit (`file_basename_top_k` / `file_basename_prefix_top_k`) is
 * true, and Path prefix only when capabilities.endpoints includes the #74
 * route; direct deep links remain recognized and show an explicit unavailable
 * state without requests or fallback. */
function syncBasenameModeOptions() {
  if (searchModePathPrefixEl) {
    searchModePathPrefixEl.disabled = !filePathPrefixCapability
    searchModePathPrefixEl.hidden = !filePathPrefixCapability
  }
  if (searchModeBasenameEl) {
    searchModeBasenameEl.disabled = !fileBasenameCapability
    searchModeBasenameEl.hidden = !fileBasenameCapability
  }
  if (searchModeBasenamePrefixEl) {
    searchModeBasenamePrefixEl.disabled = !fileBasenamePrefixCapability
    searchModeBasenamePrefixEl.hidden = !fileBasenamePrefixCapability
  }
  if (searchModeSymbolPrefixEl) {
    const available = symbolNamePrefixModeAvailable()
    searchModeSymbolPrefixEl.disabled = !available
    searchModeSymbolPrefixEl.hidden = !available
  }
  if (searchModeSymbolSubstringEl) {
    const available = symbolNameSubstringModeAvailable()
    searchModeSymbolSubstringEl.disabled = !available
    searchModeSymbolSubstringEl.hidden = !available
  }
  if (searchModeSymbolQualifiedEl) {
    const available = symbolNameQualifiedModeAvailable()
    searchModeSymbolQualifiedEl.disabled = !available
    searchModeSymbolQualifiedEl.hidden = !available
  }
  if (searchModeLiteralPagedEl) {
    searchModeLiteralPagedEl.disabled = !literalPagedCapability
    searchModeLiteralPagedEl.hidden = !literalPagedCapability
  }
  syncSymbolQualifiedContainerInput()
  syncLiteralPagedUi()
}

function syncSymbolQualifiedContainerInput() {
  const active =
    normalizeSearchMode(searchModeEl.value) === 'symbol-qualified' &&
    symbolNameQualifiedModeAvailable()
  qualifiedContainerInput.hidden = !active
  qualifiedContainerInput.disabled = !active
  if (!active) qualifiedContainerImeComposing = false
}

function syncLiteralPagedUi() {
  const active =
    normalizeSearchMode(searchModeEl.value) === 'literal-paged' &&
    literalPagedCapability
  if (literalPageLimitWrapEl) literalPageLimitWrapEl.hidden = !active
  if (!active) setLiteralPageLimitError(null)
}

function setLiteralPageLimitError(message: string | null) {
  if (literalPageLimitErrorEl) {
    literalPageLimitErrorEl.hidden = message === null
    literalPageLimitErrorEl.textContent = message ?? ''
  }
  if (literalPageLimitInputEl) {
    if (message === null) {
      literalPageLimitInputEl.removeAttribute('aria-invalid')
    } else {
      literalPageLimitInputEl.setAttribute('aria-invalid', 'true')
    }
  }
}

function readLiteralPageLimitInput():
  | { ok: true; limit: number }
  | { ok: false; message: string } {
  const raw = literalPageLimitInputEl?.value ?? String(LITERAL_PAGED_DEFAULT_LIMIT)
  if (!/^[1-9][0-9]*$/.test(raw)) {
    return {
      ok: false,
      message: `Page limit must be a whole number between 1 and ${LITERAL_PAGED_MAX_LIMIT}; received ${JSON.stringify(raw)}.`,
    }
  }
  const value = Number(raw)
  if (
    !Number.isSafeInteger(value) ||
    value < 1 ||
    value > LITERAL_PAGED_MAX_LIMIT
  ) {
    return {
      ok: false,
      message: `Page limit must be a whole number between 1 and ${LITERAL_PAGED_MAX_LIMIT}; received ${JSON.stringify(raw)}.`,
    }
  }
  return { ok: true, limit: value }
}

/** Absolute source line (0-based) of the first line in the editor. */
let currentStartLine = 0
/** Exclusive 0-based end line of the currently loaded file window. */
let currentEndLine = 0
/** 1-based last real Git line number in the loaded window. The file API's
 * trailing empty split entry for a final newline is not a Git line. */
let currentBlameEndLine = 0
/** True only when the loaded file window reaches the file API's terminal
 * split entry so currentBlameEndLine is the exact Git blame physical upper
 * bound (trailing synthetic empty excluded, 0 for an empty file). When false,
 * line currentTotalLines is unproven (real no-LF last line or synthetic). */
let currentBlameTailKnown = false
let currentTotalLines = 0
/** Bumped for every view intent: file, search, welcome, or history restore.
 * Stale file/search responses must never commit UI or write a URL. */
let viewEpoch = 0
/** Bumped for every symbol/include/refs intent; stale detail responses are dropped. */
let detailEpoch = 0
/** Search result batch token. Unlike viewEpoch, starting a file open does NOT
 * invalidate the still-visible current result batch: rows remain interactive
 * so the latest navigation intent (same batch B after slow A) can win.
 * A new search or leaving the results view bumps this token. */
let resultBatch = 0
/** Explicit keyboard-origin intent for opening a displayed result row. Only
 * this path may hand focus to the editor after a successful commit. */
interface KeyboardOpenIntent {
  row: HTMLButtonElement
  token: number
}
let pendingKeyboardIntent: KeyboardOpenIntent | null = null
let focusIntentSeq = 0
/** Search input IME composition state; programmatic focus must not disturb
 * active composition or move its selection. */
let searchImeComposing = false
/** The qualified container input owns an independent composition lifecycle;
 * it must never rely on `searchImeComposing` from the name input. */
let qualifiedContainerImeComposing = false
type SpanState = 'unavailable' | 'partial' | 'complete'
/** Complete blocks undecorated clicks; partial keeps the fallback. */
let spanState: SpanState = 'unavailable'

/** Fallback window for files larger than the server's bounded file page. */
const WINDOW_BEFORE = 200
const WINDOW_SIZE = 1000
/** Server MAX_FILE_LINES. Small/medium files load fully from line 0. */
const FULL_FILE_WINDOW = 5000

// The gutter renders absolute source line numbers for the loaded window.
let gutterOffset = 0

const langCompartment = new Compartment()

const setXrefSpans = StateEffect.define<DecorationSet>()
const xrefSpansField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(value, tr) {
    for (const effect of tr.effects) {
      if (effect.is(setXrefSpans)) return effect.value
    }
    return value.map(tr.changes)
  },
  provide: (field) => EditorView.decorations.from(field),
})

/** Explicit #156 literal-find highlight; only applied after verifying the
 * returned coordinates still contain the literal needle in the loaded
 * window (never clamped to an unrelated glyph or faked for stale windows). */
const setFileFindHighlight = StateEffect.define<DecorationSet>()
const fileFindHighlightField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(value, tr) {
    for (const effect of tr.effects) {
      if (effect.is(setFileFindHighlight)) return effect.value
    }
    return value.map(tr.changes)
  },
  provide: (field) => EditorView.decorations.from(field),
})

function langExt(lang: string | null): Extension {
  switch (lang) {
    case 'c':
    case 'c++':
      return cpp()
    case 'java':
    case 'kotlin':
      return java()
    case 'python':
      return python()
    case 'javascript':
      return javascript()
    case 'typescript':
      return javascript({ typescript: true })
    case 'tsx':
      return javascript({ typescript: true, jsx: true })
    case 'rust':
      return rust()
    default:
      return []
  }
}

const view = new EditorView({
  state: EditorState.create({
    doc: '',
    extensions: [
      // API lines are LF-delimited; a bare CR must not become an extra line.
      EditorState.lineSeparator.of('\n'),
      lineNumbers({ formatNumber: (n) => String(n + gutterOffset) }),
      highlightActiveLineGutter(),
      highlightActiveLine(),
      drawSelection(),
      // The editor is a snapshot viewer, not an editor: displayed positions
      // must never drift from the indexed source coordinates.
      EditorState.readOnly.of(true),
      EditorView.editable.of(false),
      // A read-only CodeMirror content element is not keyboard-focusable by
      // default; make it a real focus target for keyboard result navigation
      // while preserving contenteditable="false"/readOnly.
      EditorView.contentAttributes.of({
        tabindex: '0',
        'aria-label': 'Source code viewer',
      }),
      keymap.of(defaultKeymap),
      syntaxHighlighting(defaultHighlightStyle, { fallback: true }),
      EditorView.theme({
        '&': { color: '#1f2328', backgroundColor: '#ffffff' },
        '.cm-content': { caretColor: '#1f2328' },
        '.cm-scroller': { color: '#1f2328' },
        '.cm-gutters': {
          backgroundColor: '#f6f8fa',
          color: '#6e7781',
          borderRight: '1px solid #d0d7de',
        },
        // CodeMirror paints selection in a negative-z layer below line
        // backgrounds. An opaque active-line background would hide
        // intra-line/double-click selection; keep the gutter as the marker.
        '.cm-activeLine': { backgroundColor: 'transparent' },
        // The clicked/cursor line number must be unmistakable even in a long gutter.
        '.cm-activeLineGutter': {
          backgroundColor: '#b6d7ff',
          color: '#0550ae',
          fontWeight: '700',
          boxShadow: 'inset 3px 0 0 #0969da',
        },
        '&.cm-focused .cm-selectionBackground, .cm-selectionBackground, .cm-content ::selection':
          { backgroundColor: '#b6d7ff !important', color: '#1f2328 !important' },
        '.cm-cursor': { borderLeftColor: '#1f2328' },
      }),
      langCompartment.of([]),
      xrefSpansField,
      fileFindHighlightField,
      EditorView.domEventHandlers({
        click: (event, v) => {
          const includeEl =
            event.target instanceof Element
              ? event.target.closest('.xref-include')
              : null
          if (includeEl && currentPath) {
            const target = includeEl.getAttribute('data-include-target')
            const includeLine = Number(includeEl.getAttribute('data-include-line'))
            const quoted = includeEl.getAttribute('data-include-quoted') === '1'
            if (target && Number.isFinite(includeLine)) {
              event.preventDefault()
              event.stopPropagation()
              void openInclude(target, includeLine, quoted)
              return true
            }
          }
          // Partial evidence is deliberately inert: even a truncated page
          // must not fall back to point navigation from an unverified span.
          const partialEl =
            event.target instanceof Element
              ? event.target.closest('.xref-partial')
              : null
          if (partialEl) {
            event.preventDefault()
            event.stopPropagation()
            const reason =
              partialEl.getAttribute('data-partial-reason') ??
              'evidence is partial; retry or use point lookup'
            appendFilebarNote(`partial evidence: ${reason}`)
            return true
          }
          // Once spans are complete, only decorated symbols are links.
          // Partial/failed spans keep the old fallback.
          const targetEl =
            event.target instanceof Element
              ? event.target.closest('.xref-symbol')
              : null
          if (spanState === 'complete' && !targetEl) return false
          const pos = v.posAtCoords({ x: event.clientX, y: event.clientY })
          if (pos == null || !currentPath) return false
          let clickPos = pos
          if (targetEl) {
            const from = Number(targetEl.getAttribute('data-xref-from'))
            const to = Number(targetEl.getAttribute('data-xref-to'))
            if (Number.isFinite(from) && Number.isFinite(to) && to > from) {
              if (clickPos >= to) clickPos = to - 1
              else if (clickPos < from) clickPos = from
            }
          }
          const line = v.state.doc.lineAt(clickPos)
          // Absolute 0-based line and UTF-16 character.
          void showXref(
            currentStartLine + line.number - 1,
            clickPos - line.from,
            viewEpoch,
            true,
          )
          return false
        },
      }),
    ],
  }),
  parent: editorEl,
})

// Gutter clicks are outside CodeMirror's content DOM, so register them on
// the editor root. This makes absolute line numbers real navigation links.
view.dom.addEventListener('click', (event) => {
  if (!(event.target instanceof Element) || !currentPath) return
  const gutter = event.target.closest(
    '.cm-lineNumbers .cm-gutterElement',
  )
  if (!gutter) return
  const line1 = Number(gutter.textContent?.trim())
  if (!Number.isInteger(line1) || line1 <= 0) return
  event.preventDefault()
  event.stopPropagation()
  scrollToAbsolute(line1 - 1, true)
  recordState(fileUrlState(currentPath, line1), 'push')
})

// Debug handle for UI automation (harmless in production).
;(window as unknown as { __xrefView?: EditorView }).__xrefView = view

// ---------------------------------------------------------------------------
// Views
// ---------------------------------------------------------------------------

function show(which: 'welcome' | 'results' | 'editor') {
  if (which !== 'results') resultBatch += 1
  if (which !== 'editor') {
    currentFilePin = null
    invalidateFileFindForNavigation()
  }
  welcomeEl.hidden = which !== 'welcome'
  resultsEl.hidden = which !== 'results'
  editorEl.hidden = which !== 'editor'
  filebarEl.hidden = which !== 'editor'
  symbolLocationContextEl.hidden =
    which !== 'editor' || activeSymbolLocationContext === null
  outlineEl.hidden = which !== 'editor'
  syncMountSelectorUi()
}

// ---------------------------------------------------------------------------
// Search
// ---------------------------------------------------------------------------

type SearchMode =
  | 'full'
  | 'defs'
  | 'symbol'
  | 'file'
  | 'path-prefix'
  | 'basename'
  | 'basename-prefix'
  | 'symbol-prefix'
  | 'symbol-substring'
  | 'symbol-qualified'
  | 'literal-paged'
type FileBasenameMode = 'basename' | 'basename-prefix'

function isFileBasenameMode(mode: SearchMode): mode is FileBasenameMode {
  return mode === 'basename' || mode === 'basename-prefix'
}

function isPathPrefixMode(mode: SearchMode): boolean {
  return mode === 'path-prefix'
}

function isLiteralSearchMode(mode: SearchMode): boolean {
  return (
    isFileBasenameMode(mode) ||
    isPathPrefixMode(mode) ||
    mode === 'symbol-prefix' ||
    mode === 'symbol-substring' ||
    mode === 'symbol-qualified' ||
    mode === 'literal-paged'
  )
}

function isPinnedSearchMode(mode: SearchMode): boolean {
  return isLiteralSearchMode(mode)
}

/** Exact filename, filename-prefix, raw path-prefix and symbol-name prefix
 * modes keep the query literally (including leading/trailing spaces, case,
 * composed/decomposed Unicode and `%`, `_`, `*`); other modes keep their
 * existing trim behavior. */
function searchQueryForMode(raw: string, mode: SearchMode): string {
  return isLiteralSearchMode(mode) ? raw : raw.trim()
}

function showBasenameModeUnavailable(mode: FileBasenameMode) {
  const isPrefix = mode === 'basename-prefix'
  currentPath = null
  clearXref()
  clearSpanDecorations()
  show('results')
  resultsEl.replaceChildren()
  const box = el(
    'div',
    isPrefix
      ? 'basename-unavailable basename-prefix-unavailable'
      : 'basename-unavailable',
  )
  box.setAttribute('role', 'alert')
  box.appendChild(
    el(
      'div',
      'error',
      isPrefix
        ? 'Filename prefix search is unavailable on this server.'
        : 'Exact filename search is unavailable on this server.',
    ),
  )
  box.appendChild(
    el(
      'div',
      'basename-unavailable-note',
      `The server does not advertise ${
        isPrefix
          ? 'features.file_basename_prefix_top_k'
          : 'features.file_basename_top_k'
      }; no fallback to full-text or file-path substring search was performed.`,
    ),
  )
  resultsEl.appendChild(box)
}

function showPathPrefixModeUnavailable() {
  currentPath = null
  clearXref()
  clearSpanDecorations()
  show('results')
  resultsEl.replaceChildren()
  const box = el(
    'div',
    'basename-unavailable path-prefix-unavailable',
  )
  box.setAttribute('role', 'alert')
  box.appendChild(
    el(
      'div',
      'error',
      'Path prefix search is unavailable on this server.',
    ),
  )
  box.appendChild(
    el(
      'div',
      'basename-unavailable-note path-prefix-unavailable-note',
      'The server does not advertise GET /api/v1/files/prefix in capabilities.endpoints; no fallback to File path substring search was performed.',
    ),
  )
  resultsEl.appendChild(box)
}

function showSymbolPrefixModeUnavailable() {
  currentPath = null
  clearXref()
  clearSpanDecorations()
  show('results')
  resultsEl.replaceChildren()
  const box = el(
    'div',
    'basename-unavailable symbol-prefix-unavailable',
  )
  box.setAttribute('role', 'alert')
  box.appendChild(
    el(
      'div',
      'error',
      'Symbol name prefix search is unavailable on this server.',
    ),
  )
  box.appendChild(
    el(
      'div',
      'basename-unavailable-note symbol-prefix-unavailable-note',
      'The server does not advertise both features.symbol_name_prefix_top_k and features.symbol_location_by_id; no fallback to full-text, symbol substring, or file-path search was performed.',
    ),
  )
  resultsEl.appendChild(box)
}

function showSymbolSubstringModeUnavailable() {
  currentPath = null
  clearXref()
  clearSpanDecorations()
  show('results')
  resultsEl.replaceChildren()
  const box = el(
    'div',
    'basename-unavailable symbol-substring-unavailable',
  )
  box.setAttribute('role', 'alert')
  box.appendChild(
    el(
      'div',
      'error',
      'Symbol substring search is unavailable on this server.',
    ),
  )
  box.appendChild(
    el(
      'div',
      'basename-unavailable-note symbol-substring-unavailable-note',
      'The server does not advertise both features.symbol_name_substring_top_k (enabled via --symbol-name-substring) and features.symbol_location_by_id; no fallback to full-text, symbol name prefix, or file-path search was performed.',
    ),
  )
  resultsEl.appendChild(box)
}

function showSymbolQualifiedModeUnavailable() {
  currentPath = null
  clearXref()
  clearSpanDecorations()
  show('results')
  resultsEl.replaceChildren()
  activeSymbolQualifiedCandidates = null
  const box = el(
    'div',
    'basename-unavailable symbol-qualified-unavailable',
  )
  box.setAttribute('role', 'alert')
  box.appendChild(
    el('div', 'error', 'Qualified symbol search is unavailable on this server.'),
  )
  box.appendChild(
    el(
      'div',
      'basename-unavailable-note symbol-qualified-unavailable-note',
      'The server does not advertise both features.symbol_name_qualified_top_k (enabled via --symbol-name-qualified) and features.symbol_location_by_id; no fallback to full-text, symbol substring, symbol name prefix, or file-path search was performed.',
    ),
  )
  resultsEl.appendChild(box)
}

function prepareLiteralPagedBlockedState(
  query: string,
  opts: { bumpEpoch?: boolean } = {},
) {
  invalidateLiteralPagedSearch()
  if (opts.bumpEpoch !== false) {
    ++searchRequestSeq
    ++viewEpoch
    ++detailEpoch
  }
  searchMode = 'literal-paged'
  searchModeEl.value = 'literal-paged'
  syncSymbolQualifiedContainerInput()
  syncMountSelectorUi()
  searchInput.value = query
  searchQuery = query
  searchContainer = ''
  searchMount = null
  searchPin = snapshotId
  searchOffset = 0
  searchShown = 0
  searchPending = null
  resultFocusIndex = 0
  resultBatch += 1
  currentPath = null
  clearXref()
  clearSpanDecorations()
  restoreNormalStats()
  show('results')
  resultsEl.replaceChildren()
  syncLiteralPagedUi()
}

function showLiteralPagedModeUnavailable(
  query = '',
  opts: { bumpEpoch?: boolean } = {},
) {
  prepareLiteralPagedBlockedState(query, opts)
  const issue = literalPagedCapabilityIssue ?? 'capabilities_unavailable'
  const box = el(
    'div',
    'literal-paged-unavailable basename-unavailable',
  )
  box.setAttribute('role', 'alert')
  box.dataset.capabilityIssue = issue
  box.appendChild(
    el(
      'div',
      'error',
      'Literal (paged) search is unavailable on this server.',
    ),
  )
  const note =
    issue === 'capabilities_unavailable'
      ? 'Capabilities could not be verified (the capabilities request failed or was unavailable). No fallback to Full, legacy search or another snapshot was performed.'
      : `The server does not advertise the complete literal_fulltext_cursor capability contract (issue: ${issue}). No fallback to Full, legacy search or another snapshot was performed.`
  box.appendChild(el('div', 'basename-unavailable-note', note))
  resultsEl.replaceChildren(box)
}

function renderLiteralPagedMountBlockBox(query: string): HTMLElement {
  const pending = pendingMountScope
  const unresolved = unresolvedMountScope
  const mount =
    pending?.mount ?? unresolved?.mount ?? selectedMount ?? ''
  const mountState =
    pending !== null
      ? 'pending'
      : unresolved !== null
        ? 'unresolved'
        : 'selected'
  const box = el(
    'div',
    'literal-paged-mount-block search-mount-unavailable',
  )
  box.setAttribute('role', 'alert')
  box.dataset.mountState = mountState
  box.dataset.requestedMount = mount
  box.dataset.requestedPin =
    pending?.pin ?? unresolved?.pin ?? snapshotId
  box.appendChild(
    el(
      'div',
      'error',
      `Literal (paged) searches the full fixed snapshot and does not support mount scope (${mountState} mount ${JSON.stringify(mount)}).`,
    ),
  )
  box.appendChild(
    el(
      'div',
      'literal-paged-mount-block-note search-mount-unavailable-note',
      'No request was sent and no unscoped result was substituted for a scoped search. Your Full-text scope intent was preserved. Explicitly clear the selected mount or cancel the pending/unresolved scope before searching the full snapshot.',
    ),
  )
  const clear = el(
    'button',
    'file-link literal-paged-mount-clear search-mount-unavailable-clear',
    'Clear Full mount scope and search full snapshot',
  )
  clear.type = 'button'
  let clearing = false
  clear.onclick = () => {
    if (clearing || !clear.isConnected) return
    clearing = true
    clear.setAttribute('aria-disabled', 'true')
    invalidatePendingMountScope()
    invalidateUnresolvedMountScope()
    invalidateLiteralPagedUrlPinPrompt()
    selectedMount = null
    syncMountSelectorUi()
    if (!snapshotId) {
      showSnapshotError(new SnapshotError('snapshot not initialized'))
      return
    }
    void runSearch(query, true, 'literal-paged')
  }
  box.appendChild(clear)
  return box
}

function showLiteralPagedMountBlocked(
  query: string,
  opts: { bumpEpoch?: boolean } = {},
) {
  prepareLiteralPagedBlockedState(query, opts)
  resultsEl.replaceChildren(renderLiteralPagedMountBlockBox(query))
}

interface LiteralPagedUrlPinPrompt {
  token: number
  query: string
  reason: 'missing' | 'empty'
  urlState: UrlState
  mountPresent: boolean
}

let literalPagedUrlPinPrompt: LiteralPagedUrlPinPrompt | null = null
let literalPagedUrlPinPromptToken = 0

function invalidateLiteralPagedUrlPinPrompt() {
  literalPagedUrlPinPromptToken += 1
  literalPagedUrlPinPrompt = null
}

function setLiteralPagedUrlPinPrompt(input: {
  query: string
  reason: 'missing' | 'empty'
  urlState: UrlState
  mountPresent: boolean
}): LiteralPagedUrlPinPrompt {
  const token = ++literalPagedUrlPinPromptToken
  const prompt: LiteralPagedUrlPinPrompt = {
    token,
    query: input.query,
    reason: input.reason,
    urlState: input.urlState,
    mountPresent: input.mountPresent,
  }
  literalPagedUrlPinPrompt = prompt
  return prompt
}

function showLiteralPagedPinRequiredPrompt(
  prompt: LiteralPagedUrlPinPrompt,
  opts: { bumpEpoch?: boolean } = {},
) {
  prepareLiteralPagedBlockedState(prompt.query, opts)
  const box = el(
    'div',
    'literal-paged-pin-required basename-unavailable',
  )
  box.setAttribute('role', 'alert')
  box.dataset.pinReason = prompt.reason
  box.appendChild(
    el(
      'div',
      'error',
      prompt.reason === 'empty'
        ? 'Literal (paged) URL has an empty snapshot_id pin.'
        : 'Literal (paged) URL is missing the explicit snapshot_id pin.',
    ),
  )
  box.appendChild(
    el(
      'div',
      'basename-unavailable-note literal-paged-pin-required-note',
      'No search request was sent and the loaded snapshot was not selected automatically (no CURRENT fallback). Enter, refresh and Back/Forward keep this prompt. Choose the loaded snapshot explicitly below or open a URL with an exact snapshot_id pin.',
    ),
  )
  const useLoaded = el(
    'button',
    'file-link literal-paged-use-loaded-pin',
    snapshotId
      ? `Search loaded snapshot ${snapshotId} explicitly`
      : 'Search loaded snapshot explicitly',
  )
  useLoaded.type = 'button'
  let applying = false
  useLoaded.onclick = () => {
    if (applying || !useLoaded.isConnected) return
    if (literalPagedUrlPinPrompt?.token !== prompt.token) return
    if (!snapshotId) {
      showSnapshotError(new SnapshotError('snapshot not initialized'))
      return
    }
    applying = true
    useLoaded.setAttribute('aria-disabled', 'true')
    invalidateLiteralPagedUrlPinPrompt()
    const explicitState: UrlState = {
      ...prompt.urlState,
      q: prompt.query,
      mode: 'literal-paged',
      snapshot: snapshotId,
      snapshotPresent: true,
    }
    if (prompt.urlState.mount !== undefined) {
      // Preserve the explicit mount intent: write the exact pin, then run the
      // same literal URL restore so the mount block (not an unscoped search)
      // remains the next visible state.
      recordState(explicitState, 'push')
      void applyUrlState(explicitState, { restoreSearchFocus: false })
      return
    }
    if (!prompt.query) {
      recordState(explicitState, 'push')
      currentPath = null
      clearXref()
      clearSpanDecorations()
      show('welcome')
      resultsEl.replaceChildren()
      syncMountSelectorUi()
      return
    }
    // runSearch records the captured exact pin in URL/history (push) and
    // sends this valid first page exactly once.
    void runSearch(prompt.query, true, 'literal-paged')
  }
  box.appendChild(useLoaded)
  resultsEl.replaceChildren(box)
}

function showLiteralPagedLimitError(message: string, query: string) {
  prepareLiteralPagedBlockedState(query)
  setLiteralPageLimitError(message)
  const box = el(
    'div',
    'literal-paged-error literal-paged-limit-error error',
  )
  box.setAttribute('role', 'alert')
  box.dataset.httpStatus = '0'
  box.dataset.errorCode = 'invalid_page_limit'
  box.textContent =
    `Invalid page limit: ${message} No request was sent and no fallback was performed.`
  resultsEl.replaceChildren(box)
}

function renderLiteralPagedModeError(error: unknown, pin: string) {
  const status =
    error instanceof SnapshotError
      ? 409
      : error instanceof ApiError
        ? error.status
        : 0
  const code =
    error instanceof SnapshotError
      ? error.code || 'snapshot_mismatch'
      : error instanceof ApiError
        ? error.code || 'http_error'
        : 'network_error'
  const message = error instanceof Error ? error.message : String(error)
  const box = el('div', 'literal-paged-error error')
  box.setAttribute('role', 'alert')
  box.dataset.httpStatus = String(status)
  box.dataset.errorCode = code
  if (status === 400) {
    box.textContent = `Invalid Literal (paged) query (400 ${code}): ${message}. No fallback to Full or /api/v1/search was performed.`
  } else if (status === 409) {
    box.textContent =
      `Snapshot mismatch (409 ${code}): ${message}. ` +
      `No fallback to CURRENT or another snapshot was performed (requested pin ${pin}).`
  } else if (status === 502) {
    box.textContent =
      `Literal (paged) response rejected (502 ${code}): ${message}. ` +
      'No rows were committed and no fallback was performed.'
  } else if (status === 503) {
    box.textContent =
      `Literal (paged) search temporarily unavailable (503 ${code}): ${message}. ` +
      'Retry manually; no automatic retry or fallback was performed.'
  } else if (status === 504) {
    box.textContent =
      `Literal (paged) search deadline exceeded (504 ${code}): ${message}. ` +
      'No partial page or fallback was committed.'
  } else {
    box.textContent =
      `Literal (paged) search failed (${status || 'network'} ${code}): ${message}. ` +
      'No fallback to Full, /api/v1/search or another snapshot was performed.'
  }
  resultsEl.replaceChildren(box)
}

function renderSymbolQualifiedModeError(error: unknown, pin: string) {
  const status =
    error instanceof SnapshotError
      ? 409
      : error instanceof ApiError
        ? error.status
        : 0
  const code =
    error instanceof SnapshotError
      ? error.code || 'snapshot_mismatch'
      : error instanceof ApiError
        ? error.code || 'http_error'
        : 'network_error'
  const message = error instanceof Error ? error.message : String(error)
  const box = el('div', 'symbol-qualified-error error')
  box.dataset.httpStatus = String(status)
  box.dataset.errorCode = code
  if (status === 400) {
    box.textContent = `Invalid qualified symbol query (400 ${code}): ${message}`
  } else if (status === 409) {
    box.textContent =
      `Snapshot mismatch (409 ${code}): ${message}. ` +
      `No fallback to the current snapshot was performed (requested pin ${pin}).`
  } else if (status === 503) {
    box.textContent = `Qualified symbol search temporarily unavailable (503 ${code}): ${message}. Retry after a short wait; this is not a no-match result.`
  } else {
    box.textContent = `Qualified symbol search failed (${status || 'network'} ${code}): ${message}`
  }
  resultsEl.replaceChildren(box)
}

function renderSymbolPrefixModeError(error: unknown, pin: string) {
  const status =
    error instanceof SnapshotError
      ? 409
      : error instanceof ApiError
        ? error.status
        : 0
  const code =
    error instanceof SnapshotError
      ? error.code || 'snapshot_mismatch'
      : error instanceof ApiError
        ? error.code || 'http_error'
        : 'network_error'
  const message = error instanceof Error ? error.message : String(error)
  const box = el('div', 'symbol-prefix-error error')
  box.dataset.httpStatus = String(status)
  box.dataset.errorCode = code
  if (status === 400) {
    box.textContent = `Invalid symbol name prefix (400 ${code}): ${message}`
  } else if (status === 409) {
    box.textContent =
      `Snapshot mismatch (409 ${code}): ${message}. ` +
      `No fallback to the current snapshot was performed (requested pin ${pin}).`
  } else {
    box.textContent = `Symbol name prefix search failed (${status || 'network'} ${code}): ${message}`
  }
  resultsEl.replaceChildren(box)
}

function renderSymbolSubstringModeError(error: unknown, pin: string) {
  const status =
    error instanceof SnapshotError
      ? 409
      : error instanceof ApiError
        ? error.status
        : 0
  const code =
    error instanceof SnapshotError
      ? error.code || 'snapshot_mismatch'
      : error instanceof ApiError
        ? error.code || 'http_error'
        : 'network_error'
  const message = error instanceof Error ? error.message : String(error)
  const box = el('div', 'symbol-substring-error error')
  box.dataset.httpStatus = String(status)
  box.dataset.errorCode = code
  if (status === 400) {
    box.textContent = `Invalid symbol name substring (400 ${code}): ${message}`
  } else if (status === 409) {
    box.textContent =
      `Snapshot mismatch (409 ${code}): ${message}. ` +
      `No fallback to the current snapshot was performed (requested pin ${pin}).`
  } else if (status === 503) {
    box.textContent = `Symbol substring search temporarily unavailable (503 ${code}): ${message}. Retry after a short wait; this is not a no-match result.`
  } else {
    box.textContent = `Symbol substring search failed (${status || 'network'} ${code}): ${message}`
  }
  resultsEl.replaceChildren(box)
}

function renderPathPrefixModeError(error: unknown, pin: string) {
  const status =
    error instanceof SnapshotError
      ? 409
      : error instanceof ApiError
        ? error.status
        : 0
  const code =
    error instanceof SnapshotError
      ? error.code || 'snapshot_mismatch'
      : error instanceof ApiError
        ? error.code || 'http_error'
        : 'network_error'
  const message = error instanceof Error ? error.message : String(error)
  const box = el('div', 'path-prefix-error error')
  box.dataset.httpStatus = String(status)
  box.dataset.errorCode = code
  if (status === 400) {
    box.textContent = `Invalid path prefix (400 ${code}): ${message}`
  } else if (status === 409) {
    box.textContent =
      `Snapshot mismatch (409 ${code}): ${message}. ` +
      `No fallback to the current snapshot was performed (requested pin ${pin}).`
  } else {
    box.textContent = `Path prefix search failed (${status || 'network'} ${code}): ${message}`
  }
  resultsEl.replaceChildren(box)
}

function renderBasenameModeError(
  error: unknown,
  pin: string,
  mode: FileBasenameMode,
) {
  const isPrefix = mode === 'basename-prefix'
  const status =
    error instanceof SnapshotError
      ? 409
      : error instanceof ApiError
        ? error.status
        : 0
  const code =
    error instanceof SnapshotError
      ? error.code || 'snapshot_mismatch'
      : error instanceof ApiError
        ? error.code || 'http_error'
        : 'network_error'
  const message = error instanceof Error ? error.message : String(error)
  const box = el(
    'div',
    isPrefix ? 'basename-error basename-prefix-error error' : 'basename-error error',
  )
  box.dataset.httpStatus = String(status)
  box.dataset.errorCode = code
  if (status === 400) {
    box.textContent = `${isPrefix ? 'Invalid filename prefix' : 'Invalid exact filename'} (400 ${code}): ${message}`
  } else if (status === 409) {
    box.textContent =
      `Snapshot mismatch (409 ${code}): ${message}. ` +
      `No fallback to the current snapshot was performed (requested pin ${pin}).`
  } else {
    box.textContent = `${isPrefix ? 'Filename prefix search failed' : 'Exact filename search failed'} (${status || 'network'} ${code}): ${message}`
  }
  resultsEl.replaceChildren(box)
}

async function runSearch(
  q: string,
  record = true,
  mode: SearchMode = searchMode,
  opts: { restoreSearchFocus?: boolean } = {},
) {
  mode = normalizeSearchMode(mode)
  const query = searchQueryForMode(q, mode)
  const requestContainer = mode === 'symbol-qualified' ? qualifiedContainerInput.value : ''
  const requestMount =
    mode === 'full'
      ? selectedMount
      : mode === 'basename'
        ? selectedBasenameMount
        : null
  let requestLimit = LITERAL_PAGED_DEFAULT_LIMIT
  if (mode === 'full' && pendingMountScope !== null) {
    // A scoped Full URL is still being verified against the pinned workspace
    // catalog. Full submit/Enter/retry/auto triggers must neither drop the
    // requested scope into All mounts nor issue an unscoped request.
    preservePendingMountScopeOnFullAttempt()
    return
  }
  if (mode === 'full' && unresolvedMountScope !== null) {
    // An unresolved scoped restore is never equivalent to explicit All
    // mounts. Any Full submit/Enter/retry/auto trigger preserves the prompt
    // and URL and sends zero unscoped (or other) search requests.
    preserveUnresolvedMountScopeOnFullAttempt()
    return
  }
  if (mode === 'basename' && pendingBasenameMountScope !== null) {
    // A scoped basename URL is still awaiting pinned catalog verification:
    // Enter/submit/retry must preserve its literal intent and issue zero
    // unscoped or extra basename requests.
    preservePendingBasenameMountScopeOnBasenameAttempt()
    return
  }
  if (mode === 'basename' && unresolvedBasenameMountScope !== null) {
    // Unresolved is never explicit All mounts. Preserve the prompt/URL and
    // issue zero basename requests until an explicit clear or mount choice.
    preserveUnresolvedBasenameMountScopeOnBasenameAttempt()
    return
  }
  if (!query) return
  if (mode === 'symbol-qualified' && requestContainer === '') return
  if (isPinnedSearchMode(mode) && !viewPinnedSnapshotMatchesLoaded()) {
    // Pinned search modes (exact filename, filename prefix, raw path prefix)
    // must respect the current view's pinned snapshot. When history restored
    // an unavailable old pin (or the view pin differs from the loaded pin),
    // keep the existing unavailable prompt, URL and history intact; an Enter
    // on the same query never implicitly migrates to the loaded snapshot.
    return
  }
  if (!snapshotId) {
    showSnapshotError(new SnapshotError('snapshot not initialized'))
    return
  }
  if (mode === 'literal-paged') {
    if (literalPagedUrlPinPrompt !== null) {
      // A missing/empty-pin Literal URL restore is not a manual new search:
      // Enter and other triggers must not implicitly bind the loaded snapshot.
      showLiteralPagedPinRequiredPrompt(literalPagedUrlPinPrompt)
      return
    }
    if (!literalPagedCapability) {
      showLiteralPagedModeUnavailable(query)
      return
    }
    if (
      selectedMount !== null ||
      pendingMountScope !== null ||
      unresolvedMountScope !== null
    ) {
      // Literal (paged) never sends mount and never silently widens scope:
      // preserve the Full scope intent and require an explicit clear/cancel.
      showLiteralPagedMountBlocked(query)
      return
    }
    const limitCheck = readLiteralPageLimitInput()
    if (!limitCheck.ok) {
      showLiteralPagedLimitError(limitCheck.message, query)
      return
    }
    requestLimit = limitCheck.limit
    if (literalPageLimitInputEl) {
      literalPageLimitInputEl.value = String(requestLimit)
    }
    setLiteralPageLimitError(null)
  }
  if ((mode === 'full' || mode === 'basename') && requestMount !== null) {
    const catalog = mountCatalogForCurrentSnapshot()
    if (!catalog) {
      resetSearchRequestStateForScopeChange()
      if (mode === 'full') {
        showMountScopeUnavailable({
          q: query,
          mount: requestMount,
          pin: snapshotId,
          reason: 'snapshot has no readable mount catalog; mount filtering is unavailable',
        })
      } else {
        showBasenameMountScopeUnavailable({
          q: query,
          mount: requestMount,
          pin: snapshotId,
          reason: 'snapshot has no readable mount catalog; mount filtering is unavailable',
        })
      }
      return
    }
    if (!catalog.mounts.some((option) => option.mount === requestMount)) {
      resetSearchRequestStateForScopeChange()
      if (mode === 'full') {
        showMountScopeUnavailable({
          q: query,
          mount: requestMount,
          pin: snapshotId,
          reason: `mount ${JSON.stringify(requestMount)} is not in the captured workspace mount catalog (or captured selection) for this snapshot`,
        })
      } else {
        showBasenameMountScopeUnavailable({
          q: query,
          mount: requestMount,
          pin: snapshotId,
          reason: `mount ${JSON.stringify(requestMount)} is not in the captured workspace mount catalog (or captured selection) for this snapshot`,
        })
      }
      return
    }
  }
  const requestPin = snapshotId
  if (mode === 'full') {
    // Start/reuse the pinned workspace discovery for every Full search. This
    // is fire-and-forget: unscoped search never waits for it and a late result
    // only updates the selector, never results/history/URL.
    void ensureWorkspaceMountCatalog(requestPin)
  }
  const requestId = ++searchRequestSeq
  invalidatePathPrefixSearch()
  invalidateLiteralPagedSearch()
  invalidateSymbolPrefixLocation()
  restoreNormalStats()
  searchMode = mode
  searchModeEl.value = mode
  syncSymbolQualifiedContainerInput()
  syncMountSelectorUi()
  const epoch = ++viewEpoch
  // A search is a new view intent: any in-flight file or xref response from
  // the previous view must not commit UI or rewrite the URL.
  ++detailEpoch
  searchQuery = query
  searchContainer = requestContainer
  searchMount = requestMount
  searchPin = requestPin
  searchLimit = requestLimit
  searchOffset = 0
  searchShown = 0
  resultFocusIndex = 0
  resultBatch += 1
  searchPending = null
  searchInput.value = query
  if (record) {
    // Explicit pinned searches (exact filename, filename prefix, raw path
    // prefix) record the pin captured before the request so copied/reloaded/
    // Back history entries cannot silently fall back to a different loaded
    // snapshot. Existing Full/File/etc. history semantics stay unpinned. A
    // scoped Full search additionally records the exact mount and exact pin.
    recordState(
      mode === 'symbol-qualified'
        ? { q: query, mode, container: requestContainer, snapshot: requestPin }
        : mode === 'basename' && requestMount !== null
          ? { q: query, mode, mount: requestMount, snapshot: requestPin }
          : isPinnedSearchMode(mode)
            ? { q: query, mode, snapshot: requestPin }
            : mode === 'full' && requestMount !== null
              ? { q: query, mode, mount: requestMount, snapshot: requestPin }
              : { q: query, mode },
      'push',
    )
  }
  currentPath = null
  currentEndLine = 0
  currentBlameTailKnown = false
  clearXref()
  clearSpanDecorations()
  show('results')
  if (mode === 'basename' && !fileBasenameCapability) {
    showBasenameModeUnavailable(mode)
    return
  }
  if (mode === 'basename-prefix' && !fileBasenamePrefixCapability) {
    showBasenameModeUnavailable(mode)
    return
  }
  if (mode === 'path-prefix' && !filePathPrefixCapability) {
    showPathPrefixModeUnavailable()
    return
  }
  if (mode === 'symbol-prefix' && !symbolNamePrefixModeAvailable()) {
    showSymbolPrefixModeUnavailable()
    return
  }
  if (mode === 'symbol-substring' && !symbolNameSubstringModeAvailable()) {
    showSymbolSubstringModeUnavailable()
    return
  }
  if (mode === 'symbol-qualified' && !symbolNameQualifiedModeAvailable()) {
    showSymbolQualifiedModeUnavailable()
    return
  }
  if (mode === 'basename' && fileBasenameCapability) {
    // Fire-and-forget pinned workspace discovery for All-mounts basename
    // searches too; scoped searches already verified/require this catalog.
    void ensureWorkspaceMountCatalog(requestPin)
  }
  const loadingPlaceholder = el('div', 'loading', 'Searching…')
  loadingPlaceholder.setAttribute('role', 'status')
  resultsEl.replaceChildren(loadingPlaceholder)
  // Path prefix first-page cancellation is independent of the rendered
  // continuation state: mode switches with an empty draft do not call
  // runSearch, so this token/stale guard plus invalidatePathPrefixSearch()
  // must drop the late response and clear the Searching… placeholder.
  const pathPrefixFirstPage =
    mode === 'path-prefix'
      ? {
          requestId,
          epoch,
          query,
          pin: requestPin,
          placeholder: loadingPlaceholder,
        }
      : null
  if (pathPrefixFirstPage) activePathPrefixFirstPage = pathPrefixFirstPage
  // Symbol-prefix first-page cancellation is independent of the selected
  // candidate location: empty-draft mode switches do not call runSearch, so
  // this token must be invalidated on leaving the mode and checked by
  // isStale to drop late candidates/errors without reviving on return.
  const symbolPrefixFirstPage =
    mode === 'symbol-prefix'
      ? {
          requestId,
          epoch,
          query,
          pin: requestPin,
          placeholder: loadingPlaceholder,
        }
      : null
  if (symbolPrefixFirstPage) activeSymbolPrefixFirstPage = symbolPrefixFirstPage
  const symbolSubstringFirstPage =
    mode === 'symbol-substring'
      ? {
          requestId,
          epoch,
          query,
          pin: requestPin,
          placeholder: loadingPlaceholder,
        }
      : null
  if (symbolSubstringFirstPage) {
    activeSymbolSubstringFirstPage = symbolSubstringFirstPage
  }
  const symbolQualifiedFirstPage =
    mode === 'symbol-qualified'
      ? {
          token: symbolQualifiedRequestSeq,
          query,
          container: requestContainer,
          pin: requestPin,
          placeholder: loadingPlaceholder,
        }
      : null
  if (symbolQualifiedFirstPage) activeSymbolQualifiedFirstPage = symbolQualifiedFirstPage
  const literalPagedFirstPage =
    mode === 'literal-paged'
      ? {
          requestId,
          epoch,
          query,
          pin: requestPin,
          limit: requestLimit,
          placeholder: loadingPlaceholder,
        }
      : null
  if (literalPagedFirstPage) {
    activeLiteralPagedFirstPage = literalPagedFirstPage
  }
  const isStale = () =>
    epoch !== viewEpoch ||
    requestId !== searchRequestSeq ||
    searchMode !== mode ||
    searchQuery !== query ||
    searchContainer !== requestContainer ||
    searchMount !== requestMount ||
    searchPin !== requestPin ||
    searchLimit !== requestLimit ||
    snapshotId !== requestPin ||
    (pathPrefixFirstPage !== null &&
      activePathPrefixFirstPage !== pathPrefixFirstPage) ||
    (symbolPrefixFirstPage !== null &&
      activeSymbolPrefixFirstPage !== symbolPrefixFirstPage) ||
    (symbolSubstringFirstPage !== null &&
      activeSymbolSubstringFirstPage !== symbolSubstringFirstPage) ||
    (symbolQualifiedFirstPage !== null &&
      activeSymbolQualifiedFirstPage !== symbolQualifiedFirstPage) ||
    (literalPagedFirstPage !== null &&
      activeLiteralPagedFirstPage !== literalPagedFirstPage)
  try {
    let page: SearchPage
    if (mode === 'literal-paged') {
      if (requestMount !== null) {
        throw new ApiError(
          'Literal (paged) search must never send mount scope',
          502,
          'literal_paged_mount_unsupported',
        )
      }
      const literalRes = await fetchLiteralPagedPage(
        query,
        requestLimit,
        requestPin,
        null,
        new Set<string>(),
      )
      page = { kind: 'literal-paged', res: literalRes }
    } else {
      page = await fetchSearchPage(
        mode,
        query,
        0,
        requestPin,
        requestContainer,
        requestMount,
      )
    }
    if (isStale()) return
    if (page.kind === 'literal-paged') {
      renderLiteralPagedFirstPage(page.res, query, requestPin, requestLimit)
    } else {
      renderSearchPage(mode, page, false)
    }
    if (opts.restoreSearchFocus) restoreSearchFocus(epoch)
  } catch (e) {
    if (isStale()) return
    if (mode === 'literal-paged') {
      renderLiteralPagedModeError(e, requestPin)
      if (isSnapshotError(e)) showSnapshotError(e)
      return
    }
    if (mode === 'full' && requestMount !== null) {
      if (isSearchScopeEvidenceError(e)) {
        resultsEl.replaceChildren(
          makeScopedScopeEvidenceErrorBox({
            error: e,
            query,
            mount: requestMount,
            pin: requestPin,
            continuation: false,
          }),
        )
        return
      }
      if (
        isScopedMountSnapshotError(e) ||
        isScopedMountApiError(e)
      ) {
        if (isScopedMountUnresolvedError(e)) {
          setUnresolvedMountScope({
            mount: requestMount,
            pin: requestPin,
            query,
            reason: `scoped search failed: ${e instanceof Error ? e.message : String(e)}`,
            urlState: {
              q: query,
              mode: 'full',
              mount: requestMount,
              snapshot: requestPin,
            },
          })
        }
        resultsEl.replaceChildren(makeScopedSearchErrorBox(e, query, requestMount))
        return
      }
      if (isSnapshotError(e)) {
        // Stale snapshot / 409 snapshot_mismatch keeps existing global behavior.
        showSnapshotError(e)
        return
      }
      // Busy/network/other API errors keep the existing inline error behavior.
      resultsEl.replaceChildren(el('div', 'error', String(e)))
      return
    }
    if (mode === 'basename' && requestMount !== null) {
      if (isSnapshotError(e)) {
        if (isScopedBasenameMountSnapshotError(e)) {
          setUnresolvedBasenameMountScope({
            mount: requestMount,
            pin: requestPin,
            query,
            reason: `scoped exact filename search failed: ${e instanceof Error ? e.message : String(e)}`,
            urlState: {
              q: query,
              mode: 'basename',
              mount: requestMount,
              snapshot: requestPin,
            },
          })
          resultsEl.replaceChildren(
            makeScopedBasenameErrorBox(e, query, requestMount),
          )
          return
        }
        resultsEl.replaceChildren(
          makeScopedBasenameErrorBox(e, query, requestMount),
        )
        showSnapshotError(e)
        return
      }
      if (e instanceof ApiError && e.status === 404) {
        setUnresolvedBasenameMountScope({
          mount: requestMount,
          pin: requestPin,
          query,
          reason: `scoped exact filename search failed: ${e.message}`,
          urlState: {
            q: query,
            mode: 'basename',
            mount: requestMount,
            snapshot: requestPin,
          },
        })
      }
      resultsEl.replaceChildren(
        makeScopedBasenameErrorBox(e, query, requestMount),
      )
      return
    }
    if (mode === 'path-prefix') {
      renderPathPrefixModeError(e, requestPin)
      if (isSnapshotError(e)) showSnapshotError(e)
      return
    }
    if (mode === 'symbol-prefix') {
      renderSymbolPrefixModeError(e, requestPin)
      if (isSnapshotError(e)) showSnapshotError(e)
      return
    }
    if (mode === 'symbol-substring') {
      renderSymbolSubstringModeError(e, requestPin)
      if (isSnapshotError(e)) showSnapshotError(e)
      return
    }
    if (mode === 'symbol-qualified') {
      renderSymbolQualifiedModeError(e, requestPin)
      if (isSnapshotError(e)) showSnapshotError(e)
      return
    }
    if (isFileBasenameMode(mode)) {
      renderBasenameModeError(e, requestPin, mode)
      if (isSnapshotError(e)) showSnapshotError(e)
      return
    }
    if (isSnapshotError(e)) {
      showSnapshotError(e)
      return
    }
    resultsEl.replaceChildren(el('div', 'error', String(e)))
  } finally {
    if (
      pathPrefixFirstPage !== null &&
      activePathPrefixFirstPage === pathPrefixFirstPage
    ) {
      activePathPrefixFirstPage = null
    }
    if (
      symbolPrefixFirstPage !== null &&
      activeSymbolPrefixFirstPage === symbolPrefixFirstPage
    ) {
      activeSymbolPrefixFirstPage = null
    }
    if (
      symbolSubstringFirstPage !== null &&
      activeSymbolSubstringFirstPage === symbolSubstringFirstPage
    ) {
      activeSymbolSubstringFirstPage = null
    }
    if (
      symbolQualifiedFirstPage !== null &&
      activeSymbolQualifiedFirstPage === symbolQualifiedFirstPage
    ) {
      activeSymbolQualifiedFirstPage = null
    }
    if (
      literalPagedFirstPage !== null &&
      activeLiteralPagedFirstPage === literalPagedFirstPage
    ) {
      activeLiteralPagedFirstPage = null
    }
  }
}

type OffsetSearchPage =
  | { kind: 'full'; res: SearchResponse; scopeEvidence?: ScopedFullSearchEvidence }
  | { kind: 'symbols'; res: SymbolSearchResponse }
  | { kind: 'files'; res: FileSearchResponse }
type SearchPage =
  | OffsetSearchPage
  | { kind: 'literal-paged'; res: LiteralPagedResponse }
  | { kind: 'path-prefix'; res: FilePathPrefixResponse }
  | { kind: 'basename'; res: FileBasenameResponse }
  | { kind: 'basename-mount'; res: FileBasenameMountResponse }
  | { kind: 'basename-prefix'; res: FileBasenamePrefixResponse }
  | { kind: 'symbol-prefix'; res: SymbolNamePrefixResponse }
  | { kind: 'symbol-substring'; res: SymbolNameSubstringResponse }
  | { kind: 'symbol-qualified'; res: SymbolNameQualifiedResponse }

let searchQuery = ''
let searchContainer = ''
/** Exact mount selector captured for the current committed Full search
 * session (null for All mounts / unscoped requests). */
let searchMount: string | null = null
/** Exact snapshot pin captured for the current committed search session;
 * Load more reuses it instead of re-reading a later global snapshot. */
let searchPin = ''
let searchLimit = LITERAL_PAGED_DEFAULT_LIMIT
let searchOffset = 0
let searchShown = 0
let searchRequestSeq = 0
let resultFocusIndex = 0

// ---------------------------------------------------------------------------
// Full-text exact mount selector (#275; thin UI over existing workspace/search)
// ---------------------------------------------------------------------------

interface MountOption {
  mount: string
  name: string
}

interface MountCatalogRepository {
  mount: string
  name: string
  revision?: string
  revisionStatus?: string
  dirty?: boolean | null
  files?: number
  observedHead?: string | null
  reason?: string
  sourceRevision?: unknown
}

type MountCatalogKind = 'mounted' | 'single-repo' | 'invalid' | 'unknown'

interface WorkspaceMountCatalogState {
  pin: string
  status: 'loading' | 'available' | 'unavailable'
  kind: MountCatalogKind
  mounts: MountOption[]
  repositories: MountCatalogRepository[]
  /** Captured explicit selection mount list when the snapshot was indexed
   * with an explicit subset, otherwise null. Strictly UTF-8 byte sorted. */
  selectedMounts?: string[] | null
  reason: string
}

type ParsedMountCatalog =
  | {
      status: 'available'
      kind: 'mounted'
      mounts: MountOption[]
      repositories: MountCatalogRepository[]
      selectedMounts: string[] | null
      reason: ''
    }
  | {
      status: 'unavailable'
      kind: Exclude<MountCatalogKind, 'mounted'>
      mounts: []
      repositories: []
      selectedMounts?: null
      reason: string
    }

let selectedMount: string | null = null
let workspaceMountCatalog: WorkspaceMountCatalogState = {
  pin: '',
  status: 'unavailable',
  kind: 'unknown',
  mounts: [],
  repositories: [],
  reason: 'workspace mount discovery has not run',
}
let workspaceMountCatalogSeq = 0
let workspaceMountCatalogRequestedPin = ''
let workspaceMountCatalogPromise: Promise<WorkspaceMountCatalogState> | null = null

/** Independent unresolved scoped Full-search intent. A failed scoped restore
 * (missing/old pin, empty/unknown/uncaptured mount, unavailable/unsupported
 * catalog, or a scoped catalog error) is NOT the same as the user explicitly
 * choosing All mounts (`selectedMount === null`). While this intent is active,
 * normal Full submit/Enter/retry/auto triggers preserve the prompt and URL and
 * send zero unscoped search requests; only an explicit clear / "Search all
 * mounts (unscoped)" action or choosing a verified catalog mount resolves or
 * replaces it. */
interface UnresolvedMountScope {
  token: number
  /** Requested literal mount selector (may be empty for a malformed URL). */
  mount: string
  /** Requested exact snapshot pin, or null when the URL omitted it. */
  pin: string | null
  /** Requested Full query associated with the unresolved scope. */
  query: string
  reason: string
  /** Exact scoped URL state to restore when returning to Full from another view. */
  urlState: UrlState
}
let unresolvedMountScope: UnresolvedMountScope | null = null
let unresolvedMountScopeToken = 0

/** Pending scoped Full-text URL intent while its exact workspace catalog is
 * still being verified asynchronously. Established synchronously before the
 * first await (bootstrap/applyUrlState), it is distinct from verified
 * `selectedMount`, explicit All mounts (`selectedMount === null`), and
 * unresolved failure. Full submit/Enter/retry/auto/Load more attempts while
 * pending keep the URL/scope and send zero requests; completion atomically
 * converts to a verified mount (running exactly one scoped search) or
 * unresolved prompt. Token + navigation epoch prevent late catalog responses
 * from overwriting a newer view/mode/history/clear/mount choice. */
interface PendingMountScope {
  token: number
  mount: string
  pin: string | null
  query: string
  urlState: UrlState
  navigationEpoch: number
}
let pendingMountScope: PendingMountScope | null = null
let pendingMountScopeToken = 0

function invalidatePendingMountScope(): void {
  pendingMountScopeToken += 1
  pendingMountScope = null
}

function setPendingMountScope(input: {
  mount: string
  pin: string | null
  query: string
  urlState: UrlState
  navigationEpoch: number
}): PendingMountScope {
  invalidateUnresolvedMountScope()
  const token = ++pendingMountScopeToken
  const state: PendingMountScope = {
    token,
    mount: input.mount,
    pin: input.pin,
    query: input.query,
    urlState: input.urlState,
    navigationEpoch: input.navigationEpoch,
  }
  pendingMountScope = state
  syncMountSelectorUi()
  return state
}

function invalidateUnresolvedMountScope(): void {
  unresolvedMountScopeToken += 1
  unresolvedMountScope = null
}

function setUnresolvedMountScope(input: {
  mount: string
  pin: string | null
  query: string
  reason: string
  urlState?: UrlState
}): UnresolvedMountScope {
  invalidatePendingMountScope()
  const token = ++unresolvedMountScopeToken
  const urlState: UrlState =
    input.urlState ?? {
      q: input.query,
      mode: 'full',
      ...(input.pin !== null ? { snapshot: input.pin } : {}),
      mount: input.mount,
    }
  const state: UnresolvedMountScope = {
    token,
    mount: input.mount,
    pin: input.pin,
    query: input.query,
    reason: input.reason,
    urlState,
  }
  unresolvedMountScope = state
  return state
}

/** Independent #302 exact-basename mount scope state. It never shares the
 * Full-text selected/pending/unresolved variables so a basename scope cannot
 * leak into Full/other modes and Full cannot leak into exact filename search.
 * Same four states: explicit All mounts (null), pending catalog verification,
 * verified catalog selection, and unresolved literal intent. */
let selectedBasenameMount: string | null = null

interface PendingBasenameMountScope {
  token: number
  mount: string
  pin: string | null
  query: string
  urlState: UrlState
  navigationEpoch: number
}
let pendingBasenameMountScope: PendingBasenameMountScope | null = null
let pendingBasenameMountScopeToken = 0

function invalidatePendingBasenameMountScope(): void {
  pendingBasenameMountScopeToken += 1
  pendingBasenameMountScope = null
}

function setPendingBasenameMountScope(input: {
  mount: string
  pin: string | null
  query: string
  urlState: UrlState
  navigationEpoch: number
}): PendingBasenameMountScope {
  invalidateUnresolvedBasenameMountScope()
  const token = ++pendingBasenameMountScopeToken
  const state: PendingBasenameMountScope = {
    token,
    mount: input.mount,
    pin: input.pin,
    query: input.query,
    urlState: input.urlState,
    navigationEpoch: input.navigationEpoch,
  }
  pendingBasenameMountScope = state
  syncMountSelectorUi()
  return state
}

interface UnresolvedBasenameMountScope {
  token: number
  mount: string
  pin: string | null
  query: string
  reason: string
  urlState: UrlState
}
let unresolvedBasenameMountScope: UnresolvedBasenameMountScope | null = null
let unresolvedBasenameMountScopeToken = 0

function invalidateUnresolvedBasenameMountScope(): void {
  unresolvedBasenameMountScopeToken += 1
  unresolvedBasenameMountScope = null
}

function setUnresolvedBasenameMountScope(input: {
  mount: string
  pin: string | null
  query: string
  reason: string
  urlState?: UrlState
}): UnresolvedBasenameMountScope {
  invalidatePendingBasenameMountScope()
  const token = ++unresolvedBasenameMountScopeToken
  const urlState: UrlState =
    input.urlState ?? {
      q: input.query,
      mode: 'basename',
      ...(input.pin !== null ? { snapshot: input.pin } : {}),
      mount: input.mount,
    }
  const state: UnresolvedBasenameMountScope = {
    token,
    mount: input.mount,
    pin: input.pin,
    query: input.query,
    reason: input.reason,
    urlState,
  }
  unresolvedBasenameMountScope = state
  return state
}

const mountPathEncoder = new TextEncoder()

/** Same canonical workspace-relative mount path rules as #272/#273: non-empty,
 * <=4096 UTF-8 bytes, no NUL/control chars, no backslash, relative, normalized
 * without empty/./.. segments and no colon. Never trims or rewrites case. */
function canonicalMountPathError(mount: string): string | null {
  if (mount.length === 0) return 'mount is empty'
  if (mountPathEncoder.encode(mount).length > 4096) return 'mount exceeds 4096 bytes'
  if (mount.includes('\0') || /[\u0000-\u001f\u007f-\u009f]/.test(mount)) {
    return 'mount contains control characters'
  }
  if (mount.includes('\\')) return 'mount uses backslash'
  if (mount.startsWith('/')) return 'mount is absolute'
  if (
    mount
      .split('/')
      .some((part) => part.length === 0 || part === '.' || part === '..')
  ) {
    return 'mount is not normalized'
  }
  if (mount.includes(':')) return 'mount contains colon'
  return null
}

function parseWorkspaceMountCatalogResponse(
  payload: unknown,
  expectedPin: string,
): ParsedMountCatalog {
  if (!payload || typeof payload !== 'object') {
    return {
      status: 'unavailable',
      kind: 'invalid',
      mounts: [],
      repositories: [],
      reason: 'workspace response is not readable; no mount catalog is available',
    }
  }
  const obj = payload as Record<string, unknown>
  if (obj.snapshot_id !== expectedPin || obj.generation !== expectedPin) {
    return {
      status: 'unavailable',
      kind: 'invalid',
      mounts: [],
      repositories: [],
      reason: 'workspace response snapshot_id/generation did not literally match the pinned snapshot',
    }
  }
  if (!Array.isArray(obj.repositories)) {
    return {
      status: 'unavailable',
      kind: 'invalid',
      mounts: [],
      repositories: [],
      reason: 'workspace response has no readable repositories[] mount catalog',
    }
  }
  if (obj.repositories.length === 0) {
    return {
      status: 'unavailable',
      kind: 'single-repo',
      mounts: [],
      repositories: [],
      reason:
        'snapshot has no mount catalog (single-repository/legacy/unknown workspace); mount filtering is unavailable',
    }
  }
  const mountless = obj.repositories.every((entry) => {
    if (!entry || typeof entry !== 'object') return false
    const rawMount = (entry as Record<string, unknown>).mount
    return rawMount === null || rawMount === undefined
  })
  if (mountless) {
    return {
      status: 'unavailable',
      kind: 'single-repo',
      mounts: [],
      repositories: [],
      reason:
        'snapshot has no mount catalog with canonical literal mount paths (legacy/unknown workspace); mount filtering is unavailable',
    }
  }
  const mounts: MountOption[] = []
  const repositories: MountCatalogRepository[] = []
  const seen = new Set<string>()
  for (const entry of obj.repositories) {
    if (!entry || typeof entry !== 'object') {
      return {
        status: 'unavailable',
        kind: 'invalid',
        mounts: [],
        repositories: [],
        reason: 'workspace repositories[] entry is malformed; mount filtering is unavailable',
      }
    }
    const repo = entry as Record<string, unknown>
    if (typeof repo.mount !== 'string') {
      return {
        status: 'unavailable',
        kind: 'invalid',
        mounts: [],
        repositories: [],
        reason:
          'snapshot has no mount catalog with canonical literal mount paths (legacy/unknown workspace); mount filtering is unavailable',
      }
    }
    const mountError = canonicalMountPathError(repo.mount)
    if (mountError) {
      return {
        status: 'unavailable',
        kind: 'invalid',
        mounts: [],
        repositories: [],
        reason: `workspace repositories[] has a non-canonical mount (${mountError}); mount filtering is unavailable`,
      }
    }
    if (seen.has(repo.mount)) {
      return {
        status: 'unavailable',
        kind: 'invalid',
        mounts: [],
        repositories: [],
        reason: 'workspace repositories[] contains duplicate mounts; mount filtering is unavailable',
      }
    }
    seen.add(repo.mount)
    const name =
      typeof repo.name === 'string' && repo.name.length > 0 ? repo.name : ''
    mounts.push({ mount: repo.mount, name })
    const repository: MountCatalogRepository = { mount: repo.mount, name }
    if (typeof repo.revision === 'string' && repo.revision.length > 0) {
      repository.revision = repo.revision
    }
    if (
      repo.revision_status === 'clean' ||
      repo.revision_status === 'dirty' ||
      repo.revision_status === 'unknown'
    ) {
      repository.revisionStatus = repo.revision_status
    }
    if (repo.dirty === true || repo.dirty === false || repo.dirty === null) {
      repository.dirty = repo.dirty
    }
    if (typeof repo.files === 'number') {
      repository.files = repo.files
    }
    if (
      Object.prototype.hasOwnProperty.call(repo, 'observed_head') &&
      (repo.observed_head === null || typeof repo.observed_head === 'string')
    ) {
      repository.observedHead = repo.observed_head
    }
    if (typeof repo.reason === 'string') {
      repository.reason = repo.reason
    }
    if (Object.prototype.hasOwnProperty.call(repo, 'source_revision')) {
      repository.sourceRevision = repo.source_revision
    }
    repositories.push(repository)
  }
  const selection = obj.selection
  if (selection !== null && selection !== undefined) {
    if (!selection || typeof selection !== 'object') {
      return {
        status: 'unavailable',
        kind: 'invalid',
        mounts: [],
        repositories: [],
        reason: 'workspace selection metadata is malformed; mount filtering is unavailable',
      }
    }
    const sel = selection as Record<string, unknown>
    const selectedRaw = sel.selected_mounts
    const capturedFiles = sel.captured_files
    if (
      sel.schema_version !== 1 ||
      sel.kind !== 'openxref-manifest-mount-subset' ||
      sel.mode !== 'explicit_mounts' ||
      !Array.isArray(selectedRaw) ||
      selectedRaw.length === 0 ||
      typeof capturedFiles !== 'number' ||
      !Number.isSafeInteger(capturedFiles) ||
      capturedFiles < 0
    ) {
      return {
        status: 'unavailable',
        kind: 'invalid',
        mounts: [],
        repositories: [],
        reason: 'workspace mount selection metadata is unsupported; mount filtering is unavailable',
      }
    }
    const selectedMounts: string[] = []
    for (const raw of selectedRaw) {
      if (typeof raw !== 'string' || canonicalMountPathError(raw) !== null) {
        return {
          status: 'unavailable',
          kind: 'invalid',
          mounts: [],
          repositories: [],
          reason: 'workspace mount selection contains an invalid mount; mount filtering is unavailable',
        }
      }
      selectedMounts.push(raw)
    }
    // Validate the captured selection order with the backend's exact UTF-8
    // byte lexicographic order (not JS UTF-16 code units, which reorder BMP
    // private-use U+E000 relative to supplementary U+10000). Reject non-
    // increasing/duplicate payloads instead of sorting or rewriting them.
    const selectedMountBytes = selectedMounts.map((mount) =>
      mountPathEncoder.encode(mount),
    )
    for (let i = 1; i < selectedMounts.length; i += 1) {
      if (
        compareUtf8Bytes(selectedMountBytes[i - 1], selectedMountBytes[i]) >= 0
      ) {
        return {
          status: 'unavailable',
          kind: 'invalid',
          mounts: [],
          repositories: [],
          reason: 'workspace mount selection is not strictly sorted/unique; mount filtering is unavailable',
        }
      }
    }
    if (
      selectedMounts.length !== mounts.length ||
      selectedMounts.some((mount, index) => mount !== mounts[index].mount)
    ) {
      return {
        status: 'unavailable',
        kind: 'invalid',
        mounts: [],
        repositories: [],
        reason:
          'workspace mount selection does not match captured repositories; mount filtering is unavailable',
      }
    }
    // Captured selection only: never offer a mount outside selected_mounts.
    const selectedSet = new Set(selectedMounts)
    return {
      status: 'available',
      kind: 'mounted',
      mounts: mounts.filter((option) => selectedSet.has(option.mount)),
      repositories: repositories.filter((entry) => selectedSet.has(entry.mount)),
      selectedMounts: [...selectedMounts],
      reason: '',
    }
  }
  return {
    status: 'available',
    kind: 'mounted',
    mounts,
    repositories,
    selectedMounts: null,
    reason: '',
  }
}

function resetWorkspaceMountDiscovery() {
  workspaceMountCatalogSeq += 1
  workspaceMountCatalog = {
    pin: '',
    status: 'unavailable',
    kind: 'unknown',
    mounts: [],
    repositories: [],
    reason: 'workspace mount discovery has not run',
  }
  workspaceMountCatalogPromise = null
  workspaceMountCatalogRequestedPin = ''
  syncMountSelectorUi()
}

/** Discover the optional exact mount catalog for the fixed loaded snapshot via
 * the existing GET /api/v1/workspace?snapshot_id=<pin> route. Failure, legacy,
 * single-repo, malformed or stale responses only hide the selector; existing
 * unscoped search is never blocked or failed. */
function ensureWorkspaceMountCatalog(
  pin: string,
): Promise<WorkspaceMountCatalogState> {
  if (!pin) {
    return Promise.resolve({
      pin: '',
      status: 'unavailable',
      kind: 'unknown',
      mounts: [],
      repositories: [],
      reason: 'no fixed snapshot available for mount discovery',
    })
  }
  if (workspaceMountCatalog.pin === pin && workspaceMountCatalog.status !== 'loading') {
    return Promise.resolve(workspaceMountCatalog)
  }
  if (
    workspaceMountCatalogRequestedPin === pin &&
    workspaceMountCatalogPromise !== null
  ) {
    return workspaceMountCatalogPromise
  }
  const seq = ++workspaceMountCatalogSeq
  workspaceMountCatalogRequestedPin = pin
  workspaceMountCatalog = {
    pin,
    status: 'loading',
    kind: 'unknown',
    mounts: [],
    repositories: [],
    reason: 'discovering workspace mount catalog',
  }
  syncMountSelectorUi()
  const promise = (async (): Promise<WorkspaceMountCatalogState> => {
    let next: WorkspaceMountCatalogState
    try {
      const payload = await api<WorkspaceIdentityResponse>(
        `/api/v1/workspace?snapshot_id=${qs(pin)}`,
        { expectedSnapshot: pin },
      )
      const parsed = parseWorkspaceMountCatalogResponse(payload, pin)
      next = {
        pin,
        status: parsed.status,
        kind: parsed.kind,
        mounts: parsed.mounts,
        repositories: parsed.repositories,
        selectedMounts: parsed.selectedMounts ?? null,
        reason: parsed.reason,
      }
    } catch (error) {
      const suffix =
        error instanceof SnapshotError
          ? error.code || 'snapshot_mismatch'
          : 'workspace_unavailable'
      next = {
        pin,
        status: 'unavailable',
        kind: 'unknown',
        mounts: [],
        repositories: [],
        reason: `workspace mount catalog discovery failed (${suffix})`,
      }
    }
    if (
      seq !== workspaceMountCatalogSeq ||
      workspaceMountCatalogRequestedPin !== pin ||
      snapshotId !== pin
    ) {
      // A late response from an older pin/discovery can never change the
      // current selector, scope, search results or URL.
      return {
        pin,
        status: 'unavailable',
        kind: 'unknown',
        mounts: [],
        repositories: [],
        reason: 'stale workspace mount discovery response ignored',
      }
    }
    workspaceMountCatalog = next
    workspaceMountCatalogPromise = null
    syncMountSelectorUi()
    return next
  })()
  workspaceMountCatalogPromise = promise
  return promise
}

function mountCatalogForCurrentSnapshot(): WorkspaceMountCatalogState | null {
  if (
    !snapshotId ||
    workspaceMountCatalog.pin !== snapshotId ||
    workspaceMountCatalog.status !== 'available'
  ) {
    return null
  }
  return workspaceMountCatalog
}

function syncMountSelectorUi() {
  const catalog = mountCatalogForCurrentSnapshot()
  const mode = normalizeSearchMode(searchModeEl.value)
  const modeAllowsMount =
    mode === 'full' || (mode === 'basename' && fileBasenameCapability)
  const pendingForMode =
    mode === 'full'
      ? pendingMountScope !== null
      : mode === 'basename'
        ? pendingBasenameMountScope !== null
        : false
  const showingResultsOrWelcome =
    editorEl.hidden && (resultsEl.hidden ? !welcomeEl.hidden : true)
  const inDirectory =
    new URLSearchParams(location.search).has('dir') ||
    (!resultsEl.hidden && resultsEl.querySelector('.dirbar') !== null)
  const show =
    catalog !== null &&
    modeAllowsMount &&
    showingResultsOrWelcome &&
    !inDirectory &&
    !viewPinnedSnapshotUnavailable &&
    !snapshotErrorShown &&
    !pendingForMode
  const selectedForMode =
    mode === 'basename' ? selectedBasenameMount : selectedMount
  if (searchMountWrapEl) searchMountWrapEl.hidden = !show
  if (searchMountEl) {
    searchMountEl.setAttribute(
      'aria-label',
      mode === 'basename'
        ? 'Exact filename mount scope'
        : 'Full-text mount scope',
    )
    if (!catalog) {
      if (searchMountEl.dataset.catalogSignature !== undefined) {
        searchMountEl.replaceChildren()
        delete searchMountEl.dataset.catalogSignature
      }
    } else {
      const signature = JSON.stringify(
        catalog.mounts.map((option) => [option.mount, option.name]),
      )
      if (searchMountEl.dataset.catalogSignature !== signature) {
        const options: HTMLOptionElement[] = []
        const all = document.createElement('option')
        all.value = ''
        all.textContent = 'All mounts'
        options.push(all)
        for (const option of catalog.mounts) {
          const elOption = document.createElement('option')
          elOption.value = option.mount
          elOption.textContent = option.name
            ? `${option.mount} — ${option.name}`
            : option.mount
          options.push(elOption)
        }
        searchMountEl.replaceChildren(...options)
        searchMountEl.dataset.catalogSignature = signature
      }
      const selectionValid =
        selectedForMode !== null &&
        catalog.mounts.some((option) => option.mount === selectedForMode)
      searchMountEl.value = selectionValid ? (selectedForMode ?? '') : ''
    }
    searchMountEl.hidden = !show
  }
  const clearVisible =
    show &&
    catalog !== null &&
    selectedForMode !== null &&
    catalog.mounts.some((option) => option.mount === selectedForMode)
  if (searchMountClearEl) searchMountClearEl.hidden = !clearVisible
  syncLiteralPagedUi()
}

function resetSearchRequestStateForScopeChange() {
  searchRequestSeq += 1
  viewEpoch += 1
  detailEpoch += 1
  searchPending = null
  searchOffset = 0
  searchShown = 0
}

function prepareMountScopeUnavailableState(q: string) {
  selectedMount = null
  searchMode = 'full'
  searchModeEl.value = 'full'
  syncSymbolQualifiedContainerInput()
  searchInput.value = q
  searchQuery = q
  searchContainer = ''
  searchMount = null
  searchPin = snapshotId
  searchOffset = 0
  searchShown = 0
  searchPending = null
  currentPath = null
  viewPinnedSnapshotId = snapshotId || null
  viewPinnedSnapshotUnavailable = false
  restoreNormalStats()
  clearXref()
  clearSpanDecorations()
  syncMountSelectorUi()
}

function showMountScopeUnavailable(options: {
  q: string
  mount: string
  pin: string | null
  reason: string
  urlState?: UrlState
}) {
  const unresolved = setUnresolvedMountScope({
    mount: options.mount,
    pin: options.pin,
    query: options.q,
    reason: options.reason,
    urlState: options.urlState,
  })
  prepareMountScopeUnavailableState(options.q)
  show('results')
  resultsEl.replaceChildren()
  const box = el('div', 'search-mount-unavailable')
  box.setAttribute('role', 'alert')
  const pinLabel = options.pin === null ? '(missing snapshot_id)' : options.pin
  box.appendChild(
    el(
      'div',
      'error',
      `Mount scope ${JSON.stringify(options.mount)} cannot be restored for snapshot ${pinLabel}: ${options.reason}.`,
    ),
  )
  box.appendChild(
    el(
      'div',
      'search-mount-unavailable-note',
      'No unscoped fallback was performed. Choose Search all mounts (unscoped) to run this query without a mount selector.',
    ),
  )
  const clear = el(
    'button',
    'file-link search-mount-unavailable-clear',
    'Search all mounts (unscoped)',
  )
  clear.type = 'button'
  clear.onclick = () => {
    if (unresolvedMountScope?.token !== unresolved.token) return
    invalidatePendingMountScope()
    invalidateUnresolvedMountScope()
    selectedMount = null
    syncMountSelectorUi()
    if (snapshotId) {
      if (options.q) {
        void runSearch(options.q, true, 'full')
      } else {
        invalidateAllSearchUiForScopeChange()
        recordState({}, 'push')
        currentPath = null
        clearXref()
        clearSpanDecorations()
        show('welcome')
        resultsEl.replaceChildren()
        syncMountSelectorUi()
      }
    } else {
      const params = new URLSearchParams()
      if (options.q) params.set('q', options.q)
      const suffix = params.toString()
      location.assign(`${location.pathname}${suffix ? `?${suffix}` : ''}`)
    }
  }
  box.appendChild(clear)
  resultsEl.appendChild(box)
}

function showPendingMountScopePlaceholder() {
  currentPath = null
  clearXref()
  clearSpanDecorations()
  show('results')
  const placeholder = el(
    'div',
    'loading search-mount-pending',
    'Verifying mount scope…',
  )
  placeholder.setAttribute('role', 'status')
  resultsEl.replaceChildren(placeholder)
  syncMountSelectorUi()
}

/** Verify one pending scoped Full URL against the pinned workspace catalog.
 * Completion is atomic only while its token, snapshot pin and navigation epoch
 * are still current: success converts to a verified mount and runs exactly one
 * scoped Full search; failure converts to the unresolved prompt. A stale late
 * catalog response never mutates a newer intent. */
async function completePendingMountScope(
  pending: PendingMountScope,
  opts: { restoreSearchFocus?: boolean; literalRestore?: boolean } = {},
) {
  const catalog = await ensureWorkspaceMountCatalog(snapshotId)
  if (
    pending.navigationEpoch !== viewEpoch ||
    pending.pin === null ||
    pending.pin !== snapshotId ||
    pendingMountScope?.token !== pending.token
  ) {
    return
  }
  const literalModeActive =
    opts.literalRestore === true &&
    normalizeSearchMode(searchModeEl.value) === 'literal-paged'
  const failPendingMount = (reason: string) => {
    if (opts.literalRestore) {
      if (literalModeActive) {
        selectedMount = null
        setUnresolvedMountScope({
          mount: pending.mount,
          pin: pending.pin,
          query: pending.query,
          reason,
          urlState: { ...pending.urlState, mode: 'literal-paged' },
        })
        syncMountSelectorUi()
        resultsEl.replaceChildren(
          renderLiteralPagedMountBlockBox(pending.query),
        )
        return
      }
      const fullUrlState: UrlState = {
        q: pending.query,
        mode: 'full',
        ...(pending.pin !== null ? { snapshot: pending.pin } : {}),
        mount: pending.mount,
      }
      recordState(fullUrlState, 'push')
      viewPinnedSnapshotUnavailable = false
      restoreNormalStats()
      searchMode = 'full'
      searchModeEl.value = 'full'
      syncSymbolQualifiedContainerInput()
      searchInput.value = pending.query
      searchQuery = pending.query
      searchContainer = ''
      searchMount = null
      searchPin = snapshotId
      searchOffset = 0
      searchShown = 0
      searchPending = null
      showMountScopeUnavailable({
        q: pending.query,
        mount: pending.mount,
        pin: pending.pin,
        reason,
        urlState: fullUrlState,
      })
      return
    }
    showMountScopeUnavailable({
      q: pending.query,
      mount: pending.mount,
      pin: pending.pin,
      reason,
      urlState: pending.urlState,
    })
  }
  if (catalog.status !== 'available') {
    failPendingMount(
      catalog.reason ||
        'snapshot has no mount catalog for this workspace; mount filtering is unavailable',
    )
    return
  }
  if (!catalog.mounts.some((option) => option.mount === pending.mount)) {
    failPendingMount(
      `mount ${JSON.stringify(pending.mount)} is not in the captured workspace mount catalog (or captured selection) for this snapshot`,
    )
    return
  }
  invalidatePendingMountScope()
  selectedMount = pending.mount
  syncMountSelectorUi()
  if (opts.literalRestore) {
    if (literalModeActive) {
      // Literal (paged) never searches with a mount: keep the mount block as
      // the selected (verified) prompt and send zero literal/search GET until
      // the user explicitly clears scope or switches to Full.
      resultsEl.replaceChildren(
        renderLiteralPagedMountBlockBox(pending.query),
      )
      syncMountSelectorUi()
      return
    }
    // User selected Full while the literal URL mount was still verifying:
    // restore the verified Full scoped search and write the exact Full URL.
    if (!pending.query) {
      recordState(
        {
          mode: 'full',
          mount: pending.mount,
          ...(pending.pin !== null ? { snapshot: pending.pin } : {}),
        },
        'push',
      )
      searchMode = 'full'
      searchModeEl.value = 'full'
      syncSymbolQualifiedContainerInput()
      searchInput.value = ''
      searchQuery = ''
      currentPath = null
      clearXref()
      clearSpanDecorations()
      show('welcome')
      resultsEl.replaceChildren()
      syncMountSelectorUi()
      return
    }
    await runSearch(pending.query, true, 'full', {
      restoreSearchFocus: opts.restoreSearchFocus === true,
    })
    return
  }
  if (!pending.query) {
    currentPath = null
    clearXref()
    clearSpanDecorations()
    show('welcome')
    resultsEl.replaceChildren()
    syncMountSelectorUi()
    return
  }
  await runSearch(pending.query, false, 'full', {
    restoreSearchFocus: opts.restoreSearchFocus === true,
  })
}

/** Keep a pending scoped intent when Full is attempted before verification
 * finishes. On the same navigation it just blocks (URL/scope/placeholder remain
 * untouched, zero requests). Returning to Full from another view/mode restores
 * the exact pending scoped URL/query and re-arms verification on the current
 * epoch, still issuing no request until the catalog is resolved. */
function preservePendingMountScopeOnFullAttempt() {
  const pending = pendingMountScope
  if (!pending) return
  if (pending.navigationEpoch === viewEpoch) {
    // Same pending navigation is still awaiting its catalog verification:
    // keep the URL/placeholder/input state untouched and issue no request.
    return
  }
  const literalOrigin = pending.urlState.mode === 'literal-paged'
  const restoredUrlState: UrlState = literalOrigin
    ? {
        q: pending.query,
        mode: 'full',
        ...(pending.pin !== null ? { snapshot: pending.pin } : {}),
        mount: pending.mount,
      }
    : pending.urlState
  recordState(restoredUrlState, 'push')
  viewPinnedSnapshotId = snapshotId || null
  viewPinnedSnapshotUnavailable = false
  restoreNormalStats()
  searchMode = 'full'
  searchModeEl.value = 'full'
  syncSymbolQualifiedContainerInput()
  searchInput.value = pending.query
  searchQuery = pending.query
  searchContainer = ''
  searchMount = null
  searchPin = snapshotId
  searchOffset = 0
  searchShown = 0
  searchPending = null
  const resumed = setPendingMountScope({
    mount: pending.mount,
    pin: snapshotId || null,
    query: pending.query,
    urlState: restoredUrlState,
    navigationEpoch: viewEpoch,
  })
  showPendingMountScopePlaceholder()
  void completePendingMountScope(resumed)
}

/** Preserve an unresolved scoped intent when a Full search is attempted. If
 * the explicit prompt/error is already visible, leave DOM and URL untouched
 * (zero requests). If the user returns to Full from another view/mode, restore
 * the exact scoped URL and prompt without issuing any search request. */
function preserveUnresolvedMountScopeOnFullAttempt() {
  const unresolved = unresolvedMountScope
  if (!unresolved) return
  if (unresolved.urlState.mode === 'literal-paged') {
    const fullUrlState: UrlState = {
      q: unresolved.query,
      mode: 'full',
      ...(unresolved.pin !== null ? { snapshot: unresolved.pin } : {}),
      mount: unresolved.mount,
    }
    recordState(fullUrlState, 'push')
    viewPinnedSnapshotUnavailable = false
    restoreNormalStats()
    searchMode = 'full'
    searchModeEl.value = 'full'
    syncSymbolQualifiedContainerInput()
    searchInput.value = unresolved.query
    searchQuery = unresolved.query
    searchContainer = ''
    searchMount = null
    searchPin = snapshotId
    searchOffset = 0
    searchShown = 0
    searchPending = null
    showMountScopeUnavailable({
      q: unresolved.query,
      mount: unresolved.mount,
      pin: unresolved.pin,
      reason: unresolved.reason,
      urlState: fullUrlState,
    })
    return
  }
  const promptAlreadyVisible =
    !resultsEl.hidden &&
    resultsEl.querySelector('.search-mount-unavailable, .search-mount-error') !==
      null
  if (promptAlreadyVisible) return
  recordState(unresolved.urlState, 'push')
  showMountScopeUnavailable({
    q: unresolved.query,
    mount: unresolved.mount,
    pin: unresolved.pin,
    reason: unresolved.reason,
    urlState: unresolved.urlState,
  })
}

function isScopedMountApiError(error: unknown): boolean {
  if (!(error instanceof ApiError)) return false
  return error.status === 400 || error.status === 404
}

function isScopedMountSnapshotError(error: unknown): boolean {
  return (
    error instanceof SnapshotError &&
    (error.code === 'mount_search_catalog_unavailable' ||
      error.code === 'mount_search_catalog_unsupported')
  )
}

/** Failures that mean the selected/requested mount scope itself cannot be
 * satisfied (not a retryable busy/network or malformed-query error). These
 * become unresolved scoped intent; 400 is left as a normal scoped error so a
 * bad query stays fixable without clearing the verified mount. */
function isScopedMountUnresolvedError(error: unknown): boolean {
  return (
    isScopedMountSnapshotError(error) ||
    (error instanceof ApiError && error.status === 404)
  )
}

function makeScopedSearchErrorBox(
  error: unknown,
  query: string,
  mount: string,
): HTMLElement {
  const status =
    error instanceof SnapshotError
      ? 409
      : error instanceof ApiError
        ? error.status
        : 0
  const code =
    error instanceof SnapshotError
      ? error.code || 'snapshot_mismatch'
      : error instanceof ApiError
        ? error.code || 'http_error'
        : 'network_error'
  const message = error instanceof Error ? error.message : String(error)
  const box = el('div', 'search-mount-error error')
  box.setAttribute('role', 'alert')
  box.dataset.httpStatus = String(status)
  box.dataset.errorCode = code
  box.appendChild(
    el(
      'div',
      'search-mount-error-message',
      `Scoped full-text search failed (${status || 'network'} ${code}): ${message}. No unscoped fallback was performed; clear the mount scope to search all mounts explicitly.`,
    ),
  )
  const clear = el('button', 'file-link search-mount-error-clear', 'Clear mount scope')
  clear.type = 'button'
  clear.onclick = () => {
    invalidatePendingMountScope()
    invalidateUnresolvedMountScope()
    selectedMount = null
    syncMountSelectorUi()
    void runSearch(query, true, 'full')
  }
  box.appendChild(clear)
  void mount
  return box
}

function isSearchScopeEvidenceError(error: unknown): error is ApiError {
  return (
    error instanceof ApiError &&
    error.code === 'search_scope_evidence_unavailable'
  )
}

/** Typed failure for a missing/invalid #309 scope-evidence response. It never
 * commits the unverified page and never falls back to All mounts; the user
 * keeps the exact pin/mount/query and can explicitly retry or clear scope. */
function makeScopedScopeEvidenceErrorBox(options: {
  error: ApiError
  query: string
  mount: string
  pin: string
  continuation: boolean
}): HTMLElement {
  const { error, query, mount, pin, continuation } = options
  const box = el(
    'div',
    'search-scope-evidence-error search-scope-evidence-unavailable search-mount-error error',
  )
  box.setAttribute('role', 'alert')
  box.dataset.httpStatus = String(error.status)
  box.dataset.errorCode = error.code
  box.dataset.requestedMount = mount
  box.dataset.requestedPin = pin
  box.dataset.requestedQuery = query
  box.dataset.scopeEvidence = 'unavailable'
  box.dataset.failureKind = continuation ? 'continuation' : 'first-page'
  if (continuation) box.classList.add('search-scope-evidence-continuation')
  const message = continuation
    ? `Typed scope evidence unavailable (${error.status} ${error.code}): ${error.message}. ` +
      `Load more for mount ${JSON.stringify(mount)} at the verified offset was rejected; no rows were appended and the verified hit count, offset and Load more state were preserved. ` +
      `Requested pin ${JSON.stringify(pin)} and query ${JSON.stringify(query)} were preserved. ` +
      'Retry this scoped continuation or clear the mount scope explicitly. No unscoped fallback was performed.'
    : `Typed scope evidence unavailable (${error.status} ${error.code}): ${error.message}. ` +
      'This explicit-mount Full search page was rejected; no rows, counts, offset, Load more, scoped empty or complete state were committed. ' +
      `Requested pin ${JSON.stringify(pin)}, mount ${JSON.stringify(mount)} and query ${JSON.stringify(query)} were preserved. ` +
      'Retry the same scoped request or clear the mount scope explicitly. No unscoped fallback was performed.'
  box.appendChild(el('div', 'search-scope-evidence-error-message', message))
  const retry = el(
    'button',
    'file-link search-scope-evidence-retry search-scope-evidence-error-retry',
    continuation ? 'Retry scoped Load more' : 'Retry scoped search',
  )
  retry.type = 'button'
  retry.onclick = () => {
    if (
      searchMode !== 'full' ||
      searchMount !== mount ||
      searchPin !== pin ||
      searchQuery !== query
    ) {
      return
    }
    if (continuation) {
      clearScopedContinuationEvidenceError()
      void loadMoreSearch()
    } else {
      void runSearch(query, false, 'full')
    }
  }
  box.appendChild(retry)
  const clear = el(
    'button',
    'file-link search-scope-evidence-clear search-scope-evidence-error-clear search-mount-error-clear',
    'Clear mount scope',
  )
  clear.type = 'button'
  clear.onclick = () => {
    if (searchMode !== 'full' || searchMount !== mount || searchPin !== pin) {
      return
    }
    invalidatePendingMountScope()
    invalidateUnresolvedMountScope()
    selectedMount = null
    syncMountSelectorUi()
    if (snapshotId) void runSearch(query, true, 'full')
  }
  box.appendChild(clear)
  return box
}

function clearScopedContinuationEvidenceError() {
  for (const node of Array.from(
    resultsEl.querySelectorAll('.search-scope-evidence-continuation'),
  )) {
    node.remove()
  }
}

function invalidateAllSearchUiForScopeChange() {
  resetSearchRequestStateForScopeChange()
  invalidatePathPrefixSearch()
  invalidateLiteralPagedSearch()
  invalidateSymbolPrefixLocation()
  invalidateBasenamePrefixSuggestions()
  invalidatePathPrefixSuggestions()
  invalidateSymbolPrefixSuggestions()
}

function userSelectMount(next: string | null) {
  const mode = normalizeSearchMode(searchModeEl.value)
  if (mode !== 'full') {
    // The selector is hidden outside Full mode; never send mount from another
    // search mode. Keep the explicit Full selection for a later visible return.
    selectedMount = next
    syncMountSelectorUi()
    return
  }
  const catalog = mountCatalogForCurrentSnapshot()
  if (next !== null && (!catalog || !catalog.mounts.some((option) => option.mount === next))) {
    syncMountSelectorUi()
    return
  }
  // An explicit verified mount choice (valid catalog mount) or explicit clear
  // to All mounts is what resolves an unresolved failed scope or replaces a
  // pending scoped URL; a rejected choice above never clears either intent.
  const pendingBefore = pendingMountScope
  const hadUnresolvedPrompt =
    (pendingBefore !== null || unresolvedMountScope !== null) &&
    resultsEl.querySelector('.search-mount-unavailable, .search-mount-error') !==
      null
  invalidatePendingMountScope()
  invalidateUnresolvedMountScope()
  selectedMount = next
  syncMountSelectorUi()
  const q = searchQuery || pendingBefore?.query || ''
  if (q) {
    // A new scope is a new search session: runSearch resets offset/results and
    // invalidates pending first-page and Load more requests synchronously.
    void runSearch(q, true, 'full')
  } else {
    invalidateAllSearchUiForScopeChange()
    if (!resultsEl.hidden && editorEl.hidden) {
      if (hadUnresolvedPrompt) {
        recordState({}, 'push')
        currentPath = null
        clearXref()
        clearSpanDecorations()
        show('welcome')
        syncMountSelectorUi()
      } else {
        resultsEl.replaceChildren()
      }
    }
  }
}

function appendMountModeIgnoredNote(mount: string, mode: SearchMode) {
  if (resultsEl.hidden) return
  const note = el(
    'div',
    'search-mount-mode-note',
    `Mount scope ${JSON.stringify(mount)} only applies to Full search; this ${mode} search ran unscoped.`,
  )
  note.setAttribute('role', 'status')
  const meta = resultsEl.querySelector('.meta')
  if (meta && meta.parentElement === resultsEl) {
    resultsEl.insertBefore(note, meta.nextSibling)
  } else {
    resultsEl.insertBefore(note, resultsEl.firstChild)
  }
}

// ---------------------------------------------------------------------------
// Exact-basename explicit mount scope (#302; thin UI over #300/#278)
// ---------------------------------------------------------------------------

const basenameMountTextEncoder = new TextEncoder()

/** Reject lone surrogate code units; Python/SQLite/Rust text is valid UTF-8. */
function isUtf8EncodableText(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const unit = value.charCodeAt(i)
    if (unit >= 0xd800 && unit <= 0xdbff) {
      const next = value.charCodeAt(i + 1)
      if (!(next >= 0xdc00 && next <= 0xdfff)) return false
      i += 1
    } else if (unit >= 0xdc00 && unit <= 0xdfff) {
      return false
    }
  }
  return true
}

function compareUtf8Strings(a: string, b: string): number {
  return compareUtf8Bytes(
    basenameMountTextEncoder.encode(a),
    basenameMountTextEncoder.encode(b),
  )
}

function mountIdentityBinarySearchProbes(
  sortedMounts: string[],
  target: string,
): number {
  const targetBytes = basenameMountTextEncoder.encode(target)
  let lo = 0
  let hi = sortedMounts.length
  let probes = 0
  while (lo < hi) {
    const mid = lo + Math.floor((hi - lo) / 2)
    probes += 1
    const currentBytes = basenameMountTextEncoder.encode(sortedMounts[mid])
    const cmp = compareUtf8Bytes(currentBytes, targetBytes)
    if (cmp < 0) lo = mid + 1
    else if (cmp > 0) hi = mid
    else return probes
  }
  return probes
}

function basenameMountResponseError(detail: string): ApiError {
  return new ApiError(
    `Explicit mount exact filename response is invalid/unavailable: ${detail}. ` +
      'No unscoped fallback, fabricated rows, reorder or retry was performed.',
    502,
    'basename_mount_response_mismatch',
  )
}

function basenameMountOwner(
  path: string,
  mounts: MountOption[],
): string | null {
  let owner: string | null = null
  let ownerBytes = -1
  for (const option of mounts) {
    if (path !== option.mount && !path.startsWith(`${option.mount}/`)) continue
    const size = basenameMountTextEncoder.encode(option.mount).length
    if (size > ownerBytes) {
      owner = option.mount
      ownerBytes = size
    }
  }
  return owner
}

function validateFileBasenameMountResponse(
  payload: unknown,
  ctx: {
    requestPin: string
    mount: string
    basename: string
    expectedLimit: number
    catalog: WorkspaceMountCatalogState | null
  },
): FileBasenameMountResponse {
  const fail = (detail: string): never => {
    throw basenameMountResponseError(detail)
  }
  if (!payload || typeof payload !== 'object' || Array.isArray(payload)) {
    fail('response is not a JSON object')
  }
  const obj = payload as Record<string, unknown>
  const topFields = [
    'snapshot_id',
    'mount',
    'basename',
    'limit',
    'files',
    'truncated',
    'work',
  ]
  const topKeys = Object.keys(obj)
  if (
    topKeys.length !== topFields.length ||
    topFields.some((key) => !Object.prototype.hasOwnProperty.call(obj, key))
  ) {
    fail(
      'response does not have the closed seven-field explicit-mount shape; an unscoped five-field response is not accepted for an explicit mount request',
    )
  }
  const snapshot = obj.snapshot_id
  if (typeof snapshot !== 'string' || snapshot.length === 0) {
    fail('snapshot_id is not a non-empty string')
  }
  if (!isUtf8EncodableText(snapshot as string)) {
    fail('snapshot_id is not valid UTF-8 text')
  }
  if (
    snapshot === '.' ||
    snapshot === '..' ||
    (snapshot as string).includes('/') ||
    (snapshot as string).includes('\\') ||
    (snapshot as string).includes(':') ||
    (snapshot as string).includes('\0')
  ) {
    fail('snapshot_id is not a safe generation component')
  }
  if (snapshot !== ctx.requestPin) {
    fail('snapshot_id echo does not equal the captured request pin')
  }
  const mount = obj.mount
  if (typeof mount !== 'string') fail('mount echo is not a string')
  if (!isUtf8EncodableText(mount as string)) {
    fail('mount echo is not valid UTF-8 text')
  }
  const mountError = canonicalMountPathError(mount as string)
  if (mountError !== null) {
    fail(`mount echo is not a canonical literal mount (${mountError})`)
  }
  if (mount !== ctx.mount) {
    fail('mount echo does not literally equal the requested mount')
  }
  const basename = obj.basename
  if (typeof basename !== 'string' || basename.length === 0) {
    fail('basename echo is not a non-empty string')
  }
  if (!isUtf8EncodableText(basename as string)) {
    fail('basename echo is not valid UTF-8 text')
  }
  const basenameBytes = basenameMountTextEncoder.encode(basename as string)
  if (basenameBytes.length > 4096) {
    fail('basename echo exceeds 4096 UTF-8 bytes')
  }
  if (
    (basename as string).includes('/') ||
    (basename as string).includes('\\') ||
    (basename as string).includes('\0')
  ) {
    fail('basename echo contains a path separator or NUL')
  }
  if (basename !== ctx.basename) {
    fail('basename echo does not literally equal the requested basename')
  }
  const limit = obj.limit
  if (
    typeof limit !== 'number' ||
    !Number.isInteger(limit) ||
    limit < 1 ||
    limit > 100 ||
    limit !== ctx.expectedLimit
  ) {
    fail('limit is not the requested effective integer 1..100')
  }
  const catalog = ctx.catalog
  if (
    !catalog ||
    catalog.status !== 'available' ||
    catalog.pin !== ctx.requestPin
  ) {
    fail('no verified pinned workspace mount catalog is available for the response')
  }
  if (!catalog!.mounts.some((option) => option.mount === ctx.mount)) {
    fail('requested mount is not in the verified workspace catalog/selection')
  }
  const rawFiles = obj.files
  if (!Array.isArray(rawFiles)) fail('files is not an array')
  const files = rawFiles as unknown[]
  if (files.length > 100 || files.length > (limit as number)) {
    fail('files length exceeds the requested limit')
  }
  const fileFields = ['path', 'lang', 'size', 'mtime']
  const validatedFiles: FileHit[] = []
  let previousPathBytes: Uint8Array | null = null
  for (let index = 0; index < files.length; index += 1) {
    const entry = files[index]
    if (!entry || typeof entry !== 'object' || Array.isArray(entry)) {
      fail(`files[${index}] is not an object`)
    }
    const row = entry as Record<string, unknown>
    const keys = Object.keys(row)
    if (
      keys.length !== fileFields.length ||
      fileFields.some((key) => !Object.prototype.hasOwnProperty.call(row, key))
    ) {
      fail(`files[${index}] does not have the closed path/lang/size/mtime fields`)
    }
    const pathValue = row.path
    if (typeof pathValue !== 'string' || !isUtf8EncodableText(pathValue)) {
      fail(`files[${index}].path is not UTF-8 text`)
    }
    const langValue = row.lang
    if (typeof langValue !== 'string' || !isUtf8EncodableText(langValue)) {
      fail(`files[${index}].lang is not a UTF-8 string`)
    }
    const pathBytes = basenameMountTextEncoder.encode(pathValue as string)
    const finalSlash = pathBytes.lastIndexOf(0x2f)
    const finalSegment =
      finalSlash >= 0 ? pathBytes.slice(finalSlash + 1) : pathBytes
    if (
      finalSegment.length !== basenameBytes.length ||
      compareUtf8Bytes(finalSegment, basenameBytes) !== 0
    ) {
      fail(
        `files[${index}].path final segment does not literally equal the echoed basename`,
      )
    }
    if (
      previousPathBytes !== null &&
      compareUtf8Bytes(previousPathBytes, pathBytes) > 0
    ) {
      fail(
        `files[${index}] breaks nondecreasing full-path UTF-8 byte order`,
      )
    }
    previousPathBytes = pathBytes
    if (basenameMountOwner(pathValue as string, catalog!.mounts) !== ctx.mount) {
      fail(
        `files[${index}].path is not owned by the requested mount at a segment boundary`,
      )
    }
    const size = row.size
    if (
      typeof size !== 'number' ||
      !Number.isFinite(size) ||
      !Number.isInteger(size) ||
      size < 0
    ) {
      fail(`files[${index}].size is not a non-negative integer`)
    }
    const mtime = row.mtime
    if (
      typeof mtime !== 'number' ||
      !Number.isFinite(mtime) ||
      !Number.isInteger(mtime)
    ) {
      fail(`files[${index}].mtime is not an integer`)
    }
    validatedFiles.push({
      path: pathValue as string,
      lang: langValue as string,
      size: size as number,
      mtime: mtime as number,
    })
  }
  const truncated = obj.truncated
  if (typeof truncated !== 'boolean') fail('truncated is not boolean')
  if (truncated && files.length !== limit) {
    fail('truncated=true requires files length equal to limit')
  }
  const rawWork = obj.work
  if (!rawWork || typeof rawWork !== 'object' || Array.isArray(rawWork)) {
    fail('work is not an object')
  }
  const work = rawWork as Record<string, unknown>
  const workFields = [
    'algorithm',
    'selector_validation_probes',
    'mount_scope_lookups',
    'bucket_lookups',
    'ownership_checks',
    'candidate_entries_accessed',
    'path_comparisons',
    'entries_returned',
  ]
  const workKeys = Object.keys(work)
  if (
    workKeys.length !== workFields.length ||
    workFields.some((key) => !Object.prototype.hasOwnProperty.call(work, key))
  ) {
    fail('work does not have the closed eight-field shape')
  }
  if (work.algorithm !== 'sorted_basename_mount_bucket_lookup') {
    fail('work.algorithm is not the fixed scoped basename algorithm')
  }
  if (work.mount_scope_lookups !== 1) {
    fail('work.mount_scope_lookups must be 1')
  }
  if (work.bucket_lookups !== 1) {
    fail('work.bucket_lookups must be 1')
  }
  if (work.ownership_checks !== 0) {
    fail('work.ownership_checks must be 0')
  }
  if (work.path_comparisons !== 0) {
    fail('work.path_comparisons must be 0')
  }
  const probes = work.selector_validation_probes
  if (
    typeof probes !== 'number' ||
    !Number.isSafeInteger(probes) ||
    probes < 1
  ) {
    fail('work.selector_validation_probes is not a positive safe integer')
  }
  const sortedCatalogMounts = catalog!.mounts
    .map((option) => option.mount)
    .sort(compareUtf8Strings)
  const expectedProbes =
    mountIdentityBinarySearchProbes(sortedCatalogMounts, ctx.mount) +
    (catalog!.selectedMounts
      ? mountIdentityBinarySearchProbes(
          [...catalog!.selectedMounts],
          ctx.mount,
        )
      : 0)
  if (probes !== expectedProbes) {
    fail(
      `work.selector_validation_probes does not match the independent catalog/selection binary-search probe oracle (${String(expectedProbes)})`,
    )
  }
  const candidate = work.candidate_entries_accessed
  if (
    typeof candidate !== 'number' ||
    !Number.isSafeInteger(candidate) ||
    candidate < 0 ||
    candidate > (limit as number) + 1
  ) {
    fail('work.candidate_entries_accessed is not a bounded non-negative integer')
  }
  const expectedAccessed = truncated
    ? (limit as number) + 1
    : validatedFiles.length
  if (candidate !== expectedAccessed) {
    fail(
      'work.candidate_entries_accessed is inconsistent with truncated/entries_returned',
    )
  }
  const returned = work.entries_returned
  if (
    typeof returned !== 'number' ||
    !Number.isSafeInteger(returned) ||
    returned < 0 ||
    returned !== validatedFiles.length
  ) {
    fail('work.entries_returned does not equal files length')
  }
  return {
    snapshot_id: snapshot as string,
    mount: mount as string,
    basename: basename as string,
    limit: limit as number,
    files: validatedFiles,
    truncated: truncated as boolean,
    work: {
      algorithm: 'sorted_basename_mount_bucket_lookup',
      selector_validation_probes: probes as number,
      mount_scope_lookups: 1,
      bucket_lookups: 1,
      ownership_checks: 0,
      candidate_entries_accessed: candidate as number,
      path_comparisons: 0,
      entries_returned: returned as number,
    },
  }
}

function isScopedBasenameMountSnapshotError(error: unknown): boolean {
  return (
    error instanceof SnapshotError &&
    (error.code === 'mount_search_catalog_unavailable' ||
      error.code === 'mount_search_catalog_unsupported')
  )
}

function makeScopedBasenameErrorBox(
  error: unknown,
  query: string,
  mount: string,
): HTMLElement {
  const status =
    error instanceof SnapshotError
      ? 409
      : error instanceof ApiError
        ? error.status
        : 0
  const code =
    error instanceof SnapshotError
      ? error.code || 'snapshot_mismatch'
      : error instanceof ApiError
        ? error.code || 'http_error'
        : 'network_error'
  const message = error instanceof Error ? error.message : String(error)
  const box = el('div', 'basename-mount-error error')
  box.setAttribute('role', 'alert')
  box.dataset.httpStatus = String(status)
  box.dataset.errorCode = code
  box.dataset.requestedMount = mount
  box.appendChild(
    el(
      'div',
      'basename-mount-error-message',
      code === 'basename_mount_response_mismatch'
        ? `Scoped exact filename response for mount ${JSON.stringify(mount)} is unavailable/invalid (${status} ${code}): ${message} This server may not support explicit mount on GET /api/v1/files/basename. No unscoped fallback was performed and no row was rendered; clear the mount scope explicitly to search all mounts.`
        : `Scoped exact filename search failed (${status || 'network'} ${code}): ${message}. No unscoped fallback was performed; clear the mount scope to search all mounts explicitly.`,
    ),
  )
  const clear = el(
    'button',
    'file-link basename-mount-error-clear',
    'Clear mount scope',
  )
  clear.type = 'button'
  clear.onclick = () => {
    invalidatePendingBasenameMountScope()
    invalidateUnresolvedBasenameMountScope()
    selectedBasenameMount = null
    syncMountSelectorUi()
    if (query) void runSearch(query, true, 'basename')
  }
  box.appendChild(clear)
  return box
}

function prepareBasenameMountScopeUnavailableState(q: string) {
  selectedBasenameMount = null
  searchMode = 'basename'
  searchModeEl.value = 'basename'
  syncSymbolQualifiedContainerInput()
  searchInput.value = q
  searchQuery = q
  searchContainer = ''
  searchMount = null
  searchPin = snapshotId
  searchOffset = 0
  searchShown = 0
  searchPending = null
  currentPath = null
  viewPinnedSnapshotId = snapshotId || null
  viewPinnedSnapshotUnavailable = false
  restoreNormalStats()
  clearXref()
  clearSpanDecorations()
  syncMountSelectorUi()
}

function showBasenameMountScopeUnavailable(options: {
  q: string
  mount: string
  pin: string | null
  reason: string
  urlState?: UrlState
}) {
  const unresolved = setUnresolvedBasenameMountScope({
    mount: options.mount,
    pin: options.pin,
    query: options.q,
    reason: options.reason,
    urlState: options.urlState,
  })
  prepareBasenameMountScopeUnavailableState(options.q)
  show('results')
  resultsEl.replaceChildren()
  const box = el('div', 'basename-mount-unavailable')
  box.setAttribute('role', 'alert')
  box.dataset.requestedMount = options.mount
  box.dataset.requestedPin = options.pin ?? ''
  const pinLabel =
    options.pin === null ? '(missing snapshot_id)' : options.pin
  box.appendChild(
    el(
      'div',
      'error',
      `Exact filename mount scope ${JSON.stringify(options.mount)} cannot be restored for snapshot ${pinLabel}: ${options.reason}.`,
    ),
  )
  box.appendChild(
    el(
      'div',
      'basename-mount-unavailable-note',
      'No unscoped fallback was performed. Choose Search all mounts (unscoped) to run this exact filename query without a mount selector.',
    ),
  )
  const clear = el(
    'button',
    'file-link basename-mount-unavailable-clear',
    'Search all mounts (unscoped)',
  )
  clear.type = 'button'
  clear.onclick = () => {
    if (unresolvedBasenameMountScope?.token !== unresolved.token) return
    invalidatePendingBasenameMountScope()
    invalidateUnresolvedBasenameMountScope()
    selectedBasenameMount = null
    syncMountSelectorUi()
    if (snapshotId) {
      if (options.q) {
        void runSearch(options.q, true, 'basename')
      } else {
        invalidateAllSearchUiForScopeChange()
        recordState({}, 'push')
        currentPath = null
        clearXref()
        clearSpanDecorations()
        show('welcome')
        resultsEl.replaceChildren()
        syncMountSelectorUi()
      }
    } else {
      const params = new URLSearchParams()
      if (options.q) {
        params.set('q', options.q)
        params.set('mode', 'basename')
      }
      const suffix = params.toString()
      location.assign(`${location.pathname}${suffix ? `?${suffix}` : ''}`)
    }
  }
  box.appendChild(clear)
  resultsEl.appendChild(box)
}

function showPendingBasenameMountScopePlaceholder() {
  currentPath = null
  clearXref()
  clearSpanDecorations()
  show('results')
  const placeholder = el(
    'div',
    'loading search-mount-pending basename-mount-pending',
    'Verifying mount scope…',
  )
  placeholder.setAttribute('role', 'status')
  resultsEl.replaceChildren(placeholder)
  syncMountSelectorUi()
}

async function completePendingBasenameMountScope(
  pending: PendingBasenameMountScope,
  opts: { restoreSearchFocus?: boolean } = {},
) {
  const catalog = await ensureWorkspaceMountCatalog(snapshotId)
  if (
    pending.navigationEpoch !== viewEpoch ||
    pendingBasenameMountScope?.token !== pending.token
  ) {
    return
  }
  if (!fileBasenameCapability) {
    invalidatePendingBasenameMountScope()
    selectedBasenameMount = null
    showBasenameModeUnavailable('basename')
    return
  }
  if (pending.pin === null) {
    showBasenameMountScopeUnavailable({
      q: pending.query,
      mount: pending.mount,
      pin: null,
      reason: 'scoped exact filename URL is missing the exact snapshot_id pin',
      urlState: pending.urlState,
    })
    return
  }
  if (pending.pin !== snapshotId) {
    showBasenameMountScopeUnavailable({
      q: pending.query,
      mount: pending.mount,
      pin: pending.pin,
      reason: `pinned snapshot ${pending.pin} does not match the loaded snapshot ${snapshotId || '(none)'}`,
      urlState: pending.urlState,
    })
    return
  }
  if (catalog.status !== 'available') {
    showBasenameMountScopeUnavailable({
      q: pending.query,
      mount: pending.mount,
      pin: pending.pin,
      reason:
        catalog.reason ||
        'snapshot has no mount catalog for this workspace; mount filtering is unavailable',
      urlState: pending.urlState,
    })
    return
  }
  if (!catalog.mounts.some((option) => option.mount === pending.mount)) {
    showBasenameMountScopeUnavailable({
      q: pending.query,
      mount: pending.mount,
      pin: pending.pin,
      reason: `mount ${JSON.stringify(pending.mount)} is not in the captured workspace mount catalog (or captured selection) for this snapshot`,
      urlState: pending.urlState,
    })
    return
  }
  invalidatePendingBasenameMountScope()
  selectedBasenameMount = pending.mount
  syncMountSelectorUi()
  if (!pending.query) {
    currentPath = null
    clearXref()
    clearSpanDecorations()
    show('welcome')
    resultsEl.replaceChildren()
    syncMountSelectorUi()
    return
  }
  await runSearch(pending.query, false, 'basename', {
    restoreSearchFocus: opts.restoreSearchFocus === true,
  })
}

function preservePendingBasenameMountScopeOnBasenameAttempt() {
  const pending = pendingBasenameMountScope
  if (!pending) return
  if (pending.navigationEpoch === viewEpoch) return
  recordState(pending.urlState, 'push')
  viewPinnedSnapshotId = snapshotId || null
  viewPinnedSnapshotUnavailable = false
  restoreNormalStats()
  searchMode = 'basename'
  searchModeEl.value = 'basename'
  syncSymbolQualifiedContainerInput()
  searchInput.value = pending.query
  searchQuery = pending.query
  searchContainer = ''
  searchMount = null
  searchPin = snapshotId
  searchOffset = 0
  searchShown = 0
  searchPending = null
  const resumed = setPendingBasenameMountScope({
    mount: pending.mount,
    pin: pending.pin,
    query: pending.query,
    urlState: pending.urlState,
    navigationEpoch: viewEpoch,
  })
  showPendingBasenameMountScopePlaceholder()
  void completePendingBasenameMountScope(resumed)
}

function preserveUnresolvedBasenameMountScopeOnBasenameAttempt() {
  const unresolved = unresolvedBasenameMountScope
  if (!unresolved) return
  const promptAlreadyVisible =
    !resultsEl.hidden &&
    resultsEl.querySelector(
      '.basename-mount-unavailable, .basename-mount-error',
    ) !== null
  if (promptAlreadyVisible) return
  recordState(unresolved.urlState, 'push')
  showBasenameMountScopeUnavailable({
    q: unresolved.query,
    mount: unresolved.mount,
    pin: unresolved.pin,
    reason: unresolved.reason,
    urlState: unresolved.urlState,
  })
}

function userSelectBasenameMount(next: string | null) {
  const mode = normalizeSearchMode(searchModeEl.value)
  if (mode !== 'basename') {
    selectedBasenameMount = next
    syncMountSelectorUi()
    return
  }
  const catalog = mountCatalogForCurrentSnapshot()
  if (
    next !== null &&
    (!catalog || !catalog.mounts.some((option) => option.mount === next))
  ) {
    syncMountSelectorUi()
    return
  }
  const pendingBefore = pendingBasenameMountScope
  const unresolvedBefore = unresolvedBasenameMountScope
  const currentParams = new URLSearchParams(location.search)
  const currentUrlScoped =
    currentParams.has('mount') &&
    normalizeSearchMode(currentParams.get('mode')) === 'basename'
  const hadUnresolvedPrompt =
    (pendingBefore !== null || unresolvedBefore !== null) &&
    resultsEl.querySelector(
      '.basename-mount-unavailable, .basename-mount-error',
    ) !== null
  invalidatePendingBasenameMountScope()
  invalidateUnresolvedBasenameMountScope()
  selectedBasenameMount = next
  syncMountSelectorUi()
  const q =
    pendingBefore?.query ?? (searchMode === 'basename' ? searchQuery : '')
  if (
    !q &&
    next !== null &&
    (pendingBefore !== null ||
      unresolvedBefore !== null ||
      currentUrlScoped)
  ) {
    // Empty-query scope replacement (#302 P2): explicitly choosing a verified
    // non-empty mount while restoring/replacing an existing scoped URL (or an
    // unresolved/pending literal intent) must atomically record the new literal
    // mount + exact pin, never leave the old URL to resurrect on reload and
    // never clear an unresolved prompt into an unscoped welcome. No basename
    // request is sent before the user submits a query.
    // An existing pending/unresolved literal intent owns its exact pin status,
    // including an explicit missing pin (null): never synthesize the loaded
    // snapshot id for a URL that omitted snapshot_id. Only a verified scoped
    // URL without an active intent reads its literal snapshot_id parameter.
    const requestedPin =
      pendingBefore !== null || unresolvedBefore !== null
        ? (pendingBefore?.pin ?? unresolvedBefore?.pin ?? null)
        : currentParams.get('snapshot_id') || null
    const replacementUrlState: UrlState = {
      mode: 'basename',
      mount: next,
      ...(requestedPin ? { snapshot: requestedPin } : {}),
    }
    if (requestedPin !== null && requestedPin === snapshotId && catalog) {
      invalidateAllSearchUiForScopeChange()
      searchMode = 'basename'
      searchModeEl.value = 'basename'
      syncSymbolQualifiedContainerInput()
      searchInput.value = ''
      searchQuery = ''
      searchContainer = ''
      searchMount = null
      searchPin = snapshotId
      searchOffset = 0
      searchShown = 0
      searchPending = null
      recordState(replacementUrlState, 'push')
      currentPath = null
      clearXref()
      clearSpanDecorations()
      show('welcome')
      resultsEl.replaceChildren()
      syncMountSelectorUi()
      return
    }
    // Exact pin is still missing or unavailable: keep the new literal mount and
    // existing exact pin intent (including absence of snapshot_id) in the
    // URL/reason and keep the explicit unresolved state rather than silently
    // synthesizing the loaded snapshot or degrading to unscoped.
    recordState(replacementUrlState, 'push')
    showBasenameMountScopeUnavailable({
      q: '',
      mount: next,
      pin: requestedPin,
      reason:
        requestedPin === null
          ? 'scoped exact filename URL is missing the exact snapshot_id pin'
          : `pinned snapshot ${requestedPin} does not match the loaded snapshot ${snapshotId || '(none)'}`,
      urlState: replacementUrlState,
    })
    return
  }
  if (q) {
    void runSearch(q, true, 'basename')
  } else {
    invalidateAllSearchUiForScopeChange()
    const clearingScopedUrl =
      next === null &&
      currentUrlScoped
    // Empty-query verified scoped URLs hide/welcome results; clearing scope
    // must still remove stale mount from the URL instead of leaving reload to
    // resurrect the old scope. Unresolved empty-clears keep pure `/` welcome.
    if (hadUnresolvedPrompt || clearingScopedUrl) {
      recordState({}, 'push')
      currentPath = null
      clearXref()
      clearSpanDecorations()
      show('welcome')
      resultsEl.replaceChildren()
      syncMountSelectorUi()
    } else if (!resultsEl.hidden && editorEl.hidden) {
      resultsEl.replaceChildren()
    }
  }
}

// ---------------------------------------------------------------------------
// Filename prefix input suggestions (#97)
// ---------------------------------------------------------------------------

const BASENAME_PREFIX_SUGGESTION_DEBOUNCE_MS = 250
const BASENAME_PREFIX_SUGGESTION_LIMIT = 8
const BASENAME_PREFIX_SUGGESTION_MAX_BYTES = 4096
const suggestionTextEncoder = new TextEncoder()

let basenamePrefixSuggestionTimer: number | null = null
let basenamePrefixSuggestionSeq = 0
let basenamePrefixSuggestionItems: FileHit[] = []
let basenamePrefixSuggestionActive = -1
let basenamePrefixSuggestionPin: string | null = null

function isValidBasenamePrefixSuggestion(prefix: string): boolean {
  return (
    prefix.length > 0 &&
    !prefix.includes('/') &&
    !prefix.includes('\\') &&
    !prefix.includes('\0') &&
    suggestionTextEncoder.encode(prefix).length <=
      BASENAME_PREFIX_SUGGESTION_MAX_BYTES
  )
}

function clearBasenamePrefixSuggestionView() {
  basenamePrefixSuggestionItems = []
  basenamePrefixSuggestionActive = -1
  basenamePrefixSuggestionPin = null
  basenamePrefixSuggestionsEl.replaceChildren()
  basenamePrefixSuggestionsEl.hidden = true
  searchInput.setAttribute('aria-expanded', 'false')
  searchInput.removeAttribute('aria-activedescendant')
}

/** Withdraw pending/in-flight suggestions without touching the committed
 * search view, URL, history or epoch counters. */
function invalidateBasenamePrefixSuggestions() {
  basenamePrefixSuggestionSeq += 1
  if (basenamePrefixSuggestionTimer !== null) {
    window.clearTimeout(basenamePrefixSuggestionTimer)
    basenamePrefixSuggestionTimer = null
  }
  clearBasenamePrefixSuggestionView()
}

function viewPinnedSnapshotMatchesLoaded(): boolean {
  if (viewPinnedSnapshotUnavailable || !snapshotId) return false
  return viewPinnedSnapshotId === null || viewPinnedSnapshotId === snapshotId
}

function effectiveViewPinnedSnapshot(): string | null {
  return viewPinnedSnapshotMatchesLoaded() ? snapshotId : null
}

function suggestionEligible(prefix: string, pin: string): boolean {
  return (
    fileBasenamePrefixCapability &&
    normalizeSearchMode(searchModeEl.value) === 'basename-prefix' &&
    document.activeElement === searchInput &&
    !searchImeComposing &&
    pin.length > 0 &&
    snapshotId === pin &&
    effectiveViewPinnedSnapshot() === pin &&
    !snapshotErrorShown &&
    isValidBasenamePrefixSuggestion(prefix)
  )
}

function scheduleBasenamePrefixSuggestions() {
  invalidateBasenamePrefixSuggestions()
  const prefix = searchInput.value
  const pin = snapshotId
  if (!suggestionEligible(prefix, pin)) return
  const seq = basenamePrefixSuggestionSeq
  basenamePrefixSuggestionTimer = window.setTimeout(() => {
    basenamePrefixSuggestionTimer = null
    if (seq !== basenamePrefixSuggestionSeq) return
    if (!suggestionEligible(prefix, pin)) return
    void fetchBasenamePrefixSuggestions(prefix, pin, seq)
  }, BASENAME_PREFIX_SUGGESTION_DEBOUNCE_MS)
}

function setBasenamePrefixSuggestionActive(index: number) {
  const count = basenamePrefixSuggestionItems.length
  const next =
    count === 0 ? -1 : Math.max(-1, Math.min(count - 1, index))
  basenamePrefixSuggestionActive = next
  const rows = Array.from(
    basenamePrefixSuggestionsEl.querySelectorAll<HTMLButtonElement>(
      '.basename-prefix-suggestion',
    ),
  )
  rows.forEach((row, rowIndex) => {
    const active = rowIndex === next
    row.classList.toggle('active', active)
    row.setAttribute('aria-selected', active ? 'true' : 'false')
  })
  if (next >= 0 && rows[next]) {
    searchInput.setAttribute('aria-activedescendant', rows[next].id)
    rows[next].scrollIntoView({ block: 'nearest' })
  } else {
    searchInput.removeAttribute('aria-activedescendant')
  }
}

function selectBasenamePrefixSuggestion(index: number) {
  const item = basenamePrefixSuggestionItems[index]
  const pin = basenamePrefixSuggestionPin
  if (!item || !pin) return
  invalidateBasenamePrefixSuggestions()
  void openFile(item.path, undefined, undefined, { snapshot: pin })
}

function renderBasenamePrefixSuggestions(res: FileBasenamePrefixResponse) {
  clearBasenamePrefixSuggestionView()
  if (res.files.length === 0) return
  basenamePrefixSuggestionItems = res.files
  basenamePrefixSuggestionPin = res.snapshot_id
  res.files.forEach((file, index) => {
    const row = el('button', 'basename-prefix-suggestion')
    row.type = 'button'
    row.tabIndex = -1
    row.id = `basename-prefix-suggestion-${index}`
    row.setAttribute('role', 'option')
    row.setAttribute('aria-selected', 'false')
    row.dataset.path = file.path
    row.append(
      el('span', 'ln', file.lang ?? 'file'),
      el('span', 'tx', file.path),
    )
    row.addEventListener('mousedown', (event) => event.preventDefault())
    row.onclick = () => selectBasenamePrefixSuggestion(index)
    basenamePrefixSuggestionsEl.appendChild(row)
  })
  basenamePrefixSuggestionsEl.hidden = false
  searchInput.setAttribute('aria-expanded', 'true')
}

function showBasenamePrefixSuggestionError(error: unknown) {
  clearBasenamePrefixSuggestionView()
  const status =
    error instanceof SnapshotError
      ? 409
      : error instanceof ApiError
        ? error.status
        : 0
  const code =
    error instanceof SnapshotError
      ? error.code || 'snapshot_mismatch'
      : error instanceof ApiError
        ? error.code || 'http_error'
        : 'network_error'
  const box = el('div', 'basename-prefix-suggestion-error error')
  box.dataset.httpStatus = String(status)
  box.dataset.errorCode = code
  box.setAttribute('role', 'status')
  box.textContent =
    status === 409
      ? `Filename prefix suggestions failed (409 ${code}); no snapshot fallback was attempted.`
      : `Filename prefix suggestions failed (${status || 'network'} ${code}).`
  basenamePrefixSuggestionsEl.replaceChildren(box)
  basenamePrefixSuggestionsEl.hidden = false
  searchInput.setAttribute('aria-expanded', 'true')
}

async function fetchBasenamePrefixSuggestions(
  prefix: string,
  pin: string,
  seq: number,
) {
  try {
    const res = await api<FileBasenamePrefixResponse>(
      `/api/v1/files/basename-prefix?snapshot_id=${qs(pin)}&prefix=${qs(prefix)}&limit=${BASENAME_PREFIX_SUGGESTION_LIMIT}`,
      { expectedSnapshot: pin },
    )
    if (seq !== basenamePrefixSuggestionSeq) return
    if (!suggestionEligible(prefix, pin)) return
    renderBasenamePrefixSuggestions(res)
  } catch (e) {
    if (seq !== basenamePrefixSuggestionSeq) return
    if (!suggestionEligible(prefix, pin)) return
    showBasenamePrefixSuggestionError(e)
  }
}

// ---------------------------------------------------------------------------
// Path prefix input suggestions (#100)
// ---------------------------------------------------------------------------

const PATH_PREFIX_SUGGESTION_DEBOUNCE_MS = 250
const PATH_PREFIX_SUGGESTION_LIMIT = 8
const PATH_PREFIX_SUGGESTION_MAX_BYTES = 4096

let pathPrefixSuggestionTimer: number | null = null
let pathPrefixSuggestionSeq = 0
let pathPrefixSuggestionItems: FileHit[] = []
let pathPrefixSuggestionActive = -1
let pathPrefixSuggestionPin: string | null = null

function isValidPathPrefixSuggestion(prefix: string): boolean {
  if (prefix.length === 0) return false
  if (
    suggestionTextEncoder.encode(prefix).length >
    PATH_PREFIX_SUGGESTION_MAX_BYTES
  ) {
    return false
  }
  try {
    encodeURIComponent(prefix)
  } catch {
    return false
  }
  return true
}

function clearPathPrefixSuggestionView() {
  pathPrefixSuggestionItems = []
  pathPrefixSuggestionActive = -1
  pathPrefixSuggestionPin = null
  pathPrefixSuggestionsEl.replaceChildren()
  pathPrefixSuggestionsEl.hidden = true
  searchInput.setAttribute('aria-expanded', 'false')
  searchInput.removeAttribute('aria-activedescendant')
}

/** Withdraw pending/in-flight Path prefix suggestions without touching the
 * committed search view, URL, history, epochs or #99 continuation state. */
function invalidatePathPrefixSuggestions() {
  pathPrefixSuggestionSeq += 1
  if (pathPrefixSuggestionTimer !== null) {
    window.clearTimeout(pathPrefixSuggestionTimer)
    pathPrefixSuggestionTimer = null
  }
  clearPathPrefixSuggestionView()
}

function pathPrefixSuggestionEligible(
  prefix: string,
  pin: string,
  epoch: number = viewEpoch,
): boolean {
  return (
    filePathPrefixCapability &&
    normalizeSearchMode(searchModeEl.value) === 'path-prefix' &&
    document.activeElement === searchInput &&
    !searchImeComposing &&
    epoch === viewEpoch &&
    pin.length > 0 &&
    snapshotId === pin &&
    effectiveViewPinnedSnapshot() === pin &&
    !snapshotErrorShown &&
    isValidPathPrefixSuggestion(prefix)
  )
}

function schedulePathPrefixSuggestions() {
  invalidatePathPrefixSuggestions()
  const prefix = searchInput.value
  const pin = snapshotId
  const epoch = viewEpoch
  if (!pathPrefixSuggestionEligible(prefix, pin, epoch)) return
  const seq = pathPrefixSuggestionSeq
  pathPrefixSuggestionTimer = window.setTimeout(() => {
    pathPrefixSuggestionTimer = null
    if (seq !== pathPrefixSuggestionSeq) return
    if (!pathPrefixSuggestionEligible(prefix, pin, epoch)) return
    void fetchPathPrefixSuggestions(prefix, pin, seq, epoch)
  }, PATH_PREFIX_SUGGESTION_DEBOUNCE_MS)
}

function setPathPrefixSuggestionActive(index: number) {
  const count = pathPrefixSuggestionItems.length
  const next =
    count === 0 ? -1 : Math.max(-1, Math.min(count - 1, index))
  pathPrefixSuggestionActive = next
  const rows = Array.from(
    pathPrefixSuggestionsEl.querySelectorAll<HTMLButtonElement>(
      '.path-prefix-suggestion',
    ),
  )
  rows.forEach((row, rowIndex) => {
    const active = rowIndex === next
    row.classList.toggle('active', active)
    row.setAttribute('aria-selected', active ? 'true' : 'false')
  })
  if (next >= 0 && rows[next]) {
    searchInput.setAttribute('aria-activedescendant', rows[next].id)
    rows[next].scrollIntoView({ block: 'nearest' })
  } else {
    searchInput.removeAttribute('aria-activedescendant')
  }
}

function selectPathPrefixSuggestion(index: number) {
  const item = pathPrefixSuggestionItems[index]
  const pin = pathPrefixSuggestionPin
  if (!item || !pin) return
  invalidatePathPrefixSuggestions()
  void openFile(item.path, undefined, undefined, { snapshot: pin })
}

function renderPathPrefixSuggestions(res: FilePathPrefixResponse) {
  clearPathPrefixSuggestionView()
  const files = res.files.slice(0, PATH_PREFIX_SUGGESTION_LIMIT)
  if (files.length === 0) return
  pathPrefixSuggestionItems = files
  pathPrefixSuggestionPin = res.snapshot_id
  files.forEach((file, index) => {
    const row = el('button', 'path-prefix-suggestion')
    row.type = 'button'
    row.tabIndex = -1
    row.id = `path-prefix-suggestion-${index}`
    row.setAttribute('role', 'option')
    row.setAttribute('aria-selected', 'false')
    row.dataset.path = file.path
    row.append(
      el('span', 'ln', file.lang ?? 'file'),
      el('span', 'tx', file.path),
    )
    row.addEventListener('mousedown', (event) => event.preventDefault())
    row.onclick = () => selectPathPrefixSuggestion(index)
    pathPrefixSuggestionsEl.appendChild(row)
  })
  pathPrefixSuggestionsEl.hidden = false
  searchInput.setAttribute('aria-expanded', 'true')
}

function showPathPrefixSuggestionError(error: unknown) {
  clearPathPrefixSuggestionView()
  const status =
    error instanceof SnapshotError
      ? 409
      : error instanceof ApiError
        ? error.status
        : 0
  const code =
    error instanceof SnapshotError
      ? error.code || 'snapshot_mismatch'
      : error instanceof ApiError
        ? error.code || 'http_error'
        : 'network_error'
  const box = el('div', 'path-prefix-suggestion-error error')
  box.dataset.httpStatus = String(status)
  box.dataset.errorCode = code
  box.setAttribute('role', 'status')
  box.textContent =
    status === 409
      ? `Path prefix suggestions failed (409 ${code}); no snapshot fallback was attempted.`
      : `Path prefix suggestions failed (${status || 'network'} ${code}).`
  pathPrefixSuggestionsEl.replaceChildren(box)
  pathPrefixSuggestionsEl.hidden = false
  searchInput.setAttribute('aria-expanded', 'true')
}

async function fetchPathPrefixSuggestions(
  prefix: string,
  pin: string,
  seq: number,
  epoch: number,
) {
  try {
    // Exactly #74's three suggestion parameters: snapshot_id, literal prefix
    // and limit=8. No cursor continuation is ever requested for suggestions.
    const res = await api<FilePathPrefixResponse>(
      `/api/v1/files/prefix?snapshot_id=${qs(pin)}&prefix=${qs(prefix)}&limit=${PATH_PREFIX_SUGGESTION_LIMIT}`,
      { expectedSnapshot: pin },
    )
    if (seq !== pathPrefixSuggestionSeq) return
    if (!pathPrefixSuggestionEligible(prefix, pin, epoch)) return
    renderPathPrefixSuggestions(res)
  } catch (e) {
    if (seq !== pathPrefixSuggestionSeq) return
    if (!pathPrefixSuggestionEligible(prefix, pin, epoch)) return
    showPathPrefixSuggestionError(e)
  }
}

// ---------------------------------------------------------------------------
// Symbol name prefix input suggestions (#107)
// ---------------------------------------------------------------------------

const SYMBOL_PREFIX_SUGGESTION_DEBOUNCE_MS = 250
const SYMBOL_PREFIX_SUGGESTION_LIMIT = 8
const SYMBOL_PREFIX_SUGGESTION_MAX_BYTES = 4096

let symbolPrefixSuggestionTimer: number | null = null
let symbolPrefixSuggestionSeq = 0
let symbolPrefixSuggestionResponse: SymbolNamePrefixResponse | null = null
let symbolPrefixSuggestionItems: SymbolNamePrefixEntry[] = []
let symbolPrefixSuggestionActive = -1
let symbolPrefixSuggestionPin: string | null = null

function isValidSymbolPrefixSuggestion(prefix: string): boolean {
  if (prefix.length === 0 || prefix.includes('\0')) return false
  if (
    suggestionTextEncoder.encode(prefix).length >
    SYMBOL_PREFIX_SUGGESTION_MAX_BYTES
  ) {
    return false
  }
  try {
    encodeURIComponent(prefix)
  } catch {
    return false
  }
  return true
}

function clearSymbolPrefixSuggestionView() {
  symbolPrefixSuggestionResponse = null
  symbolPrefixSuggestionItems = []
  symbolPrefixSuggestionActive = -1
  symbolPrefixSuggestionPin = null
  symbolPrefixSuggestionsEl.replaceChildren()
  symbolPrefixSuggestionsEl.hidden = true
  searchInput.setAttribute('aria-expanded', 'false')
  searchInput.removeAttribute('aria-activedescendant')
}

/** Withdraw pending/in-flight symbol-name prefix suggestions without touching
 * the committed search view, URL, history, epochs or candidate results. */
function invalidateSymbolPrefixSuggestions() {
  symbolPrefixSuggestionSeq += 1
  if (symbolPrefixSuggestionTimer !== null) {
    window.clearTimeout(symbolPrefixSuggestionTimer)
    symbolPrefixSuggestionTimer = null
  }
  clearSymbolPrefixSuggestionView()
}

function symbolPrefixSuggestionEligible(
  prefix: string,
  pin: string,
  epoch: number = viewEpoch,
): boolean {
  return (
    symbolNamePrefixModeAvailable() &&
    normalizeSearchMode(searchModeEl.value) === 'symbol-prefix' &&
    document.activeElement === searchInput &&
    !searchImeComposing &&
    epoch === viewEpoch &&
    pin.length > 0 &&
    snapshotId === pin &&
    viewPinnedSnapshotMatchesLoaded() &&
    effectiveViewPinnedSnapshot() === pin &&
    !snapshotErrorShown &&
    isValidSymbolPrefixSuggestion(prefix)
  )
}

function scheduleSymbolPrefixSuggestions() {
  invalidateSymbolPrefixSuggestions()
  const prefix = searchInput.value
  const pin = snapshotId
  const epoch = viewEpoch
  if (!pin || !symbolPrefixSuggestionEligible(prefix, pin, epoch)) return
  const seq = symbolPrefixSuggestionSeq
  symbolPrefixSuggestionTimer = window.setTimeout(() => {
    symbolPrefixSuggestionTimer = null
    if (seq !== symbolPrefixSuggestionSeq) return
    if (!symbolPrefixSuggestionEligible(prefix, pin, epoch)) return
    void fetchSymbolPrefixSuggestions(prefix, pin, seq, epoch)
  }, SYMBOL_PREFIX_SUGGESTION_DEBOUNCE_MS)
}

function setSymbolPrefixSuggestionActive(index: number) {
  const count = symbolPrefixSuggestionItems.length
  const next =
    count === 0 ? -1 : Math.max(-1, Math.min(count - 1, index))
  symbolPrefixSuggestionActive = next
  const rows = Array.from(
    symbolPrefixSuggestionsEl.querySelectorAll<HTMLButtonElement>(
      '.symbol-prefix-suggestion',
    ),
  )
  rows.forEach((row, rowIndex) => {
    const active = rowIndex === next
    row.classList.toggle('active', active)
    row.setAttribute('aria-selected', active ? 'true' : 'false')
  })
  if (next >= 0 && rows[next]) {
    searchInput.setAttribute('aria-activedescendant', rows[next].id)
    rows[next].scrollIntoView({ block: 'nearest' })
  } else {
    searchInput.removeAttribute('aria-activedescendant')
  }
}

function renderSymbolPrefixSuggestions(res: SymbolNamePrefixResponse) {
  clearSymbolPrefixSuggestionView()
  const entries = res.entries.slice(0, SYMBOL_PREFIX_SUGGESTION_LIMIT)
  if (entries.length === 0) return
  symbolPrefixSuggestionResponse = res
  symbolPrefixSuggestionItems = entries
  symbolPrefixSuggestionPin = res.snapshot_id
  entries.forEach((entry, index) => {
    const row = el('button', 'symbol-prefix-suggestion')
    row.type = 'button'
    row.tabIndex = -1
    row.id = `symbol-prefix-suggestion-${index}`
    row.setAttribute('role', 'option')
    row.setAttribute('aria-selected', 'false')
    row.dataset.symbolId = String(entry.symbol_id)
    row.dataset.snapshotId = res.snapshot_id
    row.dataset.name = entry.name
    row.dataset.scheme = entry.scheme
    row.dataset.kind = entry.kind
    row.dataset.lang = entry.lang
    row.dataset.container = entry.container ?? ''
    row.setAttribute(
      'aria-label',
      symbolCandidateLocateLabel(entry, res),
    )
    row.append(
      el('span', 'ln', entry.kind),
      el(
        'span',
        'tx',
        `${entry.name} · lang ${entry.lang || '—'} · ${entry.scheme} · container ${entry.container ?? '—'}`,
      ),
    )
    row.addEventListener('mousedown', (event) => event.preventDefault())
    row.onclick = () => selectSymbolPrefixSuggestion(index)
    symbolPrefixSuggestionsEl.appendChild(row)
  })
  if (res.truncated || res.entries.length > SYMBOL_PREFIX_SUGGESTION_LIMIT) {
    const notice = el(
      'div',
      'symbol-prefix-suggestion-truncated',
      `More symbols match this prefix; showing the first ${SYMBOL_PREFIX_SUGGESTION_LIMIT} in API order. Refine the input to narrow the matches; no Load more or pagination.`,
    )
    notice.setAttribute('role', 'status')
    symbolPrefixSuggestionsEl.appendChild(notice)
  }
  symbolPrefixSuggestionsEl.hidden = false
  searchInput.setAttribute('aria-expanded', 'true')
}

function showSymbolPrefixSuggestionError(error: unknown) {
  clearSymbolPrefixSuggestionView()
  const status =
    error instanceof SnapshotError
      ? 409
      : error instanceof ApiError
        ? error.status
        : 0
  const code =
    error instanceof SnapshotError
      ? error.code || 'snapshot_mismatch'
      : error instanceof ApiError
        ? error.code || 'http_error'
        : 'network_error'
  const box = el('div', 'symbol-prefix-suggestion-error error')
  box.dataset.httpStatus = String(status)
  box.dataset.errorCode = code
  box.setAttribute('role', 'status')
  box.textContent =
    status === 409
      ? `Symbol name prefix suggestions failed (409 ${code}); no snapshot fallback was attempted.`
      : `Symbol name prefix suggestions failed (${status || 'network'} ${code}).`
  symbolPrefixSuggestionsEl.replaceChildren(box)
  symbolPrefixSuggestionsEl.hidden = false
  searchInput.setAttribute('aria-expanded', 'true')
}

async function fetchSymbolPrefixSuggestions(
  prefix: string,
  pin: string,
  seq: number,
  epoch: number,
) {
  try {
    // Exactly #103's three suggestion parameters: snapshot_id, literal
    // prefix and limit=8 (explicit submit remains limit-less).
    const res = await api<SymbolNamePrefixResponse>(
      `/api/v1/symbols/name-prefix?snapshot_id=${qs(pin)}&prefix=${qs(prefix)}&limit=${SYMBOL_PREFIX_SUGGESTION_LIMIT}`,
      { expectedSnapshot: pin },
    )
    if (seq !== symbolPrefixSuggestionSeq) return
    if (!symbolPrefixSuggestionEligible(prefix, pin, epoch)) return
    renderSymbolPrefixSuggestions(res)
  } catch (e) {
    if (seq !== symbolPrefixSuggestionSeq) return
    if (!symbolPrefixSuggestionEligible(prefix, pin, epoch)) return
    showSymbolPrefixSuggestionError(e)
  }
}

function selectSymbolPrefixSuggestion(index: number) {
  const res = symbolPrefixSuggestionResponse
  const entry = symbolPrefixSuggestionItems[index]
  const row = symbolPrefixSuggestionsEl.querySelector<HTMLButtonElement>(
    `#symbol-prefix-suggestion-${index}`,
  )
  if (!res || !entry || !row) return
  const pin = res.snapshot_id
  const epoch = viewEpoch
  const detail = detailEpoch
  const searchSeq = searchRequestSeq
  const seq = symbolPrefixSuggestionSeq
  const baseCurrent = () =>
    symbolNamePrefixModeAvailable() &&
    symbolPrefixSuggestionResponse === res &&
    symbolPrefixSuggestionSeq === seq &&
    symbolPrefixSuggestionItems.includes(entry) &&
    symbolPrefixSuggestionPin === pin &&
    normalizeSearchMode(searchModeEl.value) === 'symbol-prefix' &&
    searchInput.value === res.prefix &&
    snapshotId === pin &&
    viewPinnedSnapshotMatchesLoaded() &&
    effectiveViewPinnedSnapshot() === pin &&
    !snapshotErrorShown &&
    epoch === viewEpoch &&
    detail === detailEpoch &&
    searchSeq === searchRequestSeq &&
    !symbolPrefixSuggestionsEl.hidden
  if (!baseCurrent()) return
  void runSymbolLocationSelection(
    entry,
    res,
    row,
    null,
    'suggestion',
    baseCurrent,
    symbolPrefixSuggestionsEl,
  )
}

function restoreSearchFocus(epoch: number) {
  if (epoch !== viewEpoch || searchImeComposing) return
  const active = document.activeElement
  if (active === searchInput) return
  // Only hand focus back when the user has not moved focus elsewhere while
  // the search was in flight (body/documentElement/null are the neutral state).
  if (
    active !== null &&
    active !== document.body &&
    active !== document.documentElement
  ) {
    return
  }
  searchInput.focus()
  const end = searchInput.value.length
  searchInput.setSelectionRange(end, end)
}

function currentResultRows(): HTMLButtonElement[] {
  if (resultsEl.hidden) return []
  return Array.from(resultsEl.querySelectorAll<HTMLButtonElement>('.hit')).filter(
    (row) => row.isConnected && !row.disabled,
  )
}

function isCurrentResultRow(row: HTMLButtonElement): boolean {
  return (
    row.isConnected &&
    resultsEl.contains(row) &&
    !resultsEl.hidden &&
    row.dataset.resultBatch === String(resultBatch)
  )
}

function registerResultRow(
  row: HTMLButtonElement,
  label: string,
  action: (intent: KeyboardOpenIntent | null) => unknown,
) {
  row.dataset.resultBatch = String(resultBatch)
  row.setAttribute('aria-label', label)
  row.onclick = () => {
    // Consume the explicit keyboard intent synchronously; mouse clicks never
    // set it, and a keyboard intent belongs only to this exact row.
    const intent = pendingKeyboardIntent
    pendingKeyboardIntent = null
    if (!isCurrentResultRow(row)) return
    void action(intent && intent.row === row ? intent : null)
  }
}

function scopedSearchEvidenceError(detail: string): ApiError {
  return new ApiError(
    `Explicit mount full-text search response does not provide valid scope evidence: ${detail}. ` +
      'No unscoped fallback, fabricated mount, browser post-filter or unverified row was accepted.',
    502,
    'search_scope_evidence_unavailable',
  )
}

function scopedMountOwner(
  path: string,
  mounts: MountOption[],
): string | null {
  let owner: string | null = null
  let ownerBytes = -1
  for (const option of mounts) {
    if (path !== option.mount && !path.startsWith(`${option.mount}/`)) continue
    const size = mountPathEncoder.encode(option.mount).length
    if (size > ownerBytes) {
      owner = option.mount
      ownerBytes = size
    }
  }
  return owner
}

/** #313 fail-closed #309 nine-field scope-evidence validation for Web Full
 * search. Mirrors the client-provable #310 constraints plus longest mount
 * ownership when the existing pinned catalog is available; it never issues a
 * probe, re-scans or post-filters hits. */
function validateScopedSearchResponse(
  payload: unknown,
  ctx: {
    requestPin: string
    mount: string
    requestedOffset: number
    expectedLimit: number
    catalog: WorkspaceMountCatalogState | null
  },
): { res: SearchResponse; scopeEvidence: ScopedFullSearchEvidence } {
  const fail = (detail: string): never => {
    throw scopedSearchEvidenceError(detail)
  }
  if (!payload || typeof payload !== 'object' || Array.isArray(payload)) {
    fail('response is not a JSON object')
  }
  const obj = payload as Record<string, unknown>
  const topFields = [
    'snapshot_id',
    'mount',
    'hits',
    'next_offset',
    'complete',
    'truncated',
    'candidate_files',
    'scanned_files',
    'full_scan',
  ]
  const topKeys = Object.keys(obj)
  if (
    topKeys.length !== topFields.length ||
    topFields.some((key) => !Object.prototype.hasOwnProperty.call(obj, key))
  ) {
    fail(
      'response does not have the closed nine-field explicit-mount shape; an old eight-field or extra/missing-field response is not accepted',
    )
  }
  const snapshot = obj.snapshot_id
  if (typeof snapshot !== 'string' || snapshot.length === 0) {
    fail('snapshot_id is not a non-empty string')
  }
  if (!isUtf8EncodableText(snapshot as string)) {
    fail('snapshot_id is not valid UTF-8 text')
  }
  if (snapshot !== ctx.requestPin) {
    fail('snapshot_id echo does not equal the captured request pin')
  }
  const mount = obj.mount
  if (typeof mount !== 'string' || mount.length === 0) {
    fail('mount evidence is missing/not a non-empty string')
  }
  if (!isUtf8EncodableText(mount as string)) {
    fail('mount evidence is not valid UTF-8 text')
  }
  const mountError = canonicalMountPathError(mount as string)
  if (mountError !== null) {
    fail(`mount evidence is not a canonical literal mount (${mountError})`)
  }
  if (mount !== ctx.mount) {
    fail('mount evidence does not literally equal the requested mount')
  }
  const catalog = ctx.catalog
  if (catalog) {
    if (!catalog.mounts.some((option) => option.mount === ctx.mount)) {
      fail('requested mount is not in the verified workspace catalog/selection')
    }
  }
  const rawHits = obj.hits
  if (!Array.isArray(rawHits)) fail('hits is not an array')
  const hits = rawHits as unknown[]
  if (hits.length > ctx.expectedLimit) {
    fail(
      `hits length ${hits.length} exceeds the requested page limit ${ctx.expectedLimit}`,
    )
  }
  const hitFields = [
    'path',
    'kind',
    'text',
    'start_byte',
    'end_byte',
    'start_line',
    'start_character',
    'end_line',
    'end_character',
    'highlight_start',
    'highlight_end',
  ]
  const validatedHits: SearchHit[] = []
  for (let index = 0; index < hits.length; index += 1) {
    const entry = hits[index]
    if (!entry || typeof entry !== 'object' || Array.isArray(entry)) {
      fail(`hits[${index}] is not an object`)
    }
    const row = entry as Record<string, unknown>
    const keys = Object.keys(row)
    if (
      keys.length !== hitFields.length ||
      hitFields.some((key) => !Object.prototype.hasOwnProperty.call(row, key))
    ) {
      fail(`hits[${index}] does not have the closed eleven-field hit shape`)
    }
    const pathValue = row.path
    if (typeof pathValue !== 'string' || !isUtf8EncodableText(pathValue)) {
      fail(`hits[${index}].path is not a UTF-8 string`)
    }
    if (
      pathValue !== mount &&
      !(pathValue as string).startsWith(`${mount as string}/`)
    ) {
      fail(
        `hits[${index}].path is not under the echoed mount at a '/' segment boundary`,
      )
    }
    if (catalog && scopedMountOwner(pathValue as string, catalog.mounts) !== mount) {
      fail(
        `hits[${index}].path is not longest-owned by the requested mount in the verified catalog`,
      )
    }
    const kindValue = row.kind
    if (typeof kindValue !== 'string' || !isUtf8EncodableText(kindValue)) {
      fail(`hits[${index}].kind is not a UTF-8 string`)
    }
    const textValue = row.text
    if (typeof textValue !== 'string' || !isUtf8EncodableText(textValue)) {
      fail(`hits[${index}].text is not a UTF-8 string`)
    }
    const numericFields = [
      'start_byte',
      'end_byte',
      'start_line',
      'start_character',
      'end_line',
      'end_character',
    ] as const
    for (const field of numericFields) {
      const value = row[field]
      if (
        typeof value !== 'number' ||
        !Number.isSafeInteger(value) ||
        value < 0
      ) {
        fail(`hits[${index}].${field} is not a non-negative integer`)
      }
    }
    for (const field of ['highlight_start', 'highlight_end'] as const) {
      const value = row[field]
      if (
        value !== null &&
        (typeof value !== 'number' ||
          !Number.isSafeInteger(value) ||
          value < 0)
      ) {
        fail(`hits[${index}].${field} is not null or a non-negative integer`)
      }
    }
    validatedHits.push({
      path: pathValue as string,
      kind: kindValue as string,
      text: textValue as string,
      start_line: row.start_line as number,
      start_character: row.start_character as number,
      end_line: row.end_line as number,
      end_character: row.end_character as number,
      highlight_start: row.highlight_start as number | null,
      highlight_end: row.highlight_end as number | null,
    })
  }
  const complete = obj.complete
  if (typeof complete !== 'boolean') fail('complete is not a boolean')
  const truncated = obj.truncated
  if (typeof truncated !== 'boolean') fail('truncated is not a boolean')
  const nextOffsetRaw = obj.next_offset
  let nextOffset: number | null = null
  if (nextOffsetRaw !== null) {
    if (
      typeof nextOffsetRaw === 'number' &&
      Number.isSafeInteger(nextOffsetRaw) &&
      nextOffsetRaw >= 0
    ) {
      nextOffset = nextOffsetRaw
    } else {
      fail('next_offset is not null or a non-negative integer')
    }
  }
  const candidateFiles = obj.candidate_files
  if (
    typeof candidateFiles !== 'number' ||
    !Number.isSafeInteger(candidateFiles) ||
    candidateFiles < 0
  ) {
    fail('candidate_files is not a non-negative integer')
  }
  const scannedFiles = obj.scanned_files
  if (
    typeof scannedFiles !== 'number' ||
    !Number.isSafeInteger(scannedFiles) ||
    scannedFiles < 0
  ) {
    fail('scanned_files is not a non-negative integer')
  }
  const fullScan = obj.full_scan
  if (typeof fullScan !== 'boolean') fail('full_scan is not a boolean')
  if ((scannedFiles as number) > (candidateFiles as number)) {
    fail('scanned_files exceeds candidate_files')
  }
  if (validatedHits.length > 0 && scannedFiles === 0) {
    fail('non-empty hits require scanned_files > 0')
  }
  if (complete === true && (truncated === true || nextOffset !== null)) {
    fail('complete=true requires truncated=false and next_offset=null')
  }
  if (truncated === true && complete === true) {
    fail('truncated=true requires complete=false')
  }
  if (nextOffset !== null) {
    if (complete === true) {
      fail('numeric next_offset requires complete=false')
    }
    if (nextOffset > 10000) {
      fail('numeric next_offset exceeds 10000')
    }
    if (validatedHits.length === 0) {
      fail('empty hits cannot carry a numeric next_offset')
    }
    if (nextOffset !== ctx.requestedOffset + validatedHits.length) {
      fail(
        `numeric next_offset must equal requested offset ${ctx.requestedOffset} plus hits length ${validatedHits.length}`,
      )
    }
  }
  if (ctx.requestedOffset < 0 || !Number.isSafeInteger(ctx.requestedOffset)) {
    fail('requested offset is not a non-negative integer')
  }
  return {
    res: {
      snapshot_id: snapshot as string,
      hits: validatedHits,
      next_offset: nextOffset,
      complete: complete as boolean,
      truncated: truncated as boolean,
      candidate_files: candidateFiles as number,
      scanned_files: scannedFiles as number,
      full_scan: fullScan as boolean,
    },
    scopeEvidence: {
      mount: mount as string,
      snapshot_id: snapshot as string,
    },
  }
}

async function fetchSearchPage(
  mode: SearchMode,
  query: string,
  offset: number,
  requestPin: string = snapshotId,
  container: string = searchContainer,
  mount: string | null = null,
): Promise<SearchPage> {
  if (mode === 'literal-paged') {
    throw new Error(
      'Literal (paged) search must use the dedicated /api/v1/search/literal continuation path',
    )
  }
  if (mode === 'path-prefix') {
    if (!requestPin) throw new SnapshotError('snapshot not initialized')
    // Exactly the two #74 first-page parameters: snapshot_id + raw once-
    // encoded prefix, using the server default page size (no limit/cursor).
    const res = await api<FilePathPrefixResponse>(
      `/api/v1/files/prefix?snapshot_id=${qs(requestPin)}&prefix=${qs(query)}`,
      { expectedSnapshot: requestPin },
    )
    return { kind: 'path-prefix', res }
  }
  if (mode === 'basename') {
    if (!requestPin) throw new SnapshotError('snapshot not initialized')
    if (mount !== null) {
      // #300 explicit optional selector on the existing #87 route: add ONLY
      // raw once-encodeURIComponent mount plus the exact captured pin. No
      // limit/offset/path/prefix/cursor/budget or extra search requests.
      const catalog = mountCatalogForCurrentSnapshot()
      // Validate the closed seven-field scoped payload (including literal
      // snapshot_id echo == captured pin) atomically below instead of letting
      // the generic response-pin check preempt scoped shape validation.
      const raw = await api<unknown>(
        `/api/v1/files/basename?snapshot_id=${qs(requestPin)}&basename=${qs(query)}&mount=${qs(mount)}`,
        { requireSnapshot: false },
      )
      const res = validateFileBasenameMountResponse(raw, {
        requestPin,
        mount,
        basename: query,
        expectedLimit: 20,
        catalog,
      })
      return { kind: 'basename-mount', res }
    }
    // Exactly the two #87 whitelist parameters: no limit/offset/path/prefix/
    // cursor/budget fields; basename is encoded exactly once via qs().
    const res = await api<FileBasenameResponse>(
      `/api/v1/files/basename?snapshot_id=${qs(requestPin)}&basename=${qs(query)}`,
      { expectedSnapshot: requestPin },
    )
    return { kind: 'basename', res }
  }
  if (mode === 'basename-prefix') {
    if (!requestPin) throw new SnapshotError('snapshot not initialized')
    // Exactly the two #90 whitelist parameters: snapshot_id + prefix, no
    // limit/offset/basename/path/cursor/budget; prefix encoded exactly once.
    const res = await api<FileBasenamePrefixResponse>(
      `/api/v1/files/basename-prefix?snapshot_id=${qs(requestPin)}&prefix=${qs(query)}`,
      { expectedSnapshot: requestPin },
    )
    return { kind: 'basename-prefix', res }
  }
  if (mode === 'symbol-prefix') {
    if (!requestPin) throw new SnapshotError('snapshot not initialized')
    // Exactly the two #103 explicit-submit parameters: snapshot_id + literal
    // once-encoded prefix, using the server default K (no limit/offset/etc.).
    const res = await api<SymbolNamePrefixResponse>(
      `/api/v1/symbols/name-prefix?snapshot_id=${qs(requestPin)}&prefix=${qs(query)}`,
      { expectedSnapshot: requestPin },
    )
    return { kind: 'symbol-prefix', res }
  }
  if (mode === 'symbol-substring') {
    if (!requestPin) throw new SnapshotError('snapshot not initialized')
    // Exactly the two #109 explicit-submit parameters: snapshot_id + literal
    // once-encoded substring, using the server default K (no limit/offset/etc.).
    const res = await api<SymbolNameSubstringResponse>(
      `/api/v1/symbols/name-substring?snapshot_id=${qs(requestPin)}&substring=${qs(query)}`,
      { expectedSnapshot: requestPin },
    )
    if (
      res.outcome !== 'complete' &&
      res.outcome !== 'truncated' &&
      res.outcome !== 'budget_exhausted'
    ) {
      throw new ApiError(
        'symbol substring response has an unsupported outcome',
        502,
        'symbol_substring_invalid',
      )
    }
    return { kind: 'symbol-substring', res }
  }
  if (mode === 'symbol-qualified') {
    if (!requestPin) throw new SnapshotError('snapshot not initialized')
    // Exactly the three #119 explicit-submit parameters: snapshot_id + literal
    // once-encoded container + literal once-encoded name (no limit/offset).
    const res = await api<SymbolNameQualifiedResponse>(
      `/api/v1/symbols/name-qualified?snapshot_id=${qs(requestPin)}&container=${qs(container)}&name=${qs(query)}`,
      { expectedSnapshot: requestPin },
    )
    if (
      res.outcome !== 'complete' &&
      res.outcome !== 'truncated' &&
      res.outcome !== 'budget_exhausted' &&
      res.outcome !== 'missing_qualification_metadata'
    ) {
      throw new ApiError(
        'qualified symbol response has an unsupported outcome',
        502,
        'symbol_qualified_invalid',
      )
    }
    if (res.container !== container || res.name !== query) {
      throw new ApiError(
        'qualified symbol response echo does not match the request',
        502,
        'symbol_qualified_invalid',
      )
    }
    return { kind: 'symbol-qualified', res }
  }
  const pin = requestPin ? `&snapshot_id=${qs(requestPin)}` : ''
  if (mode === 'full' && mount !== null) {
    if (!requestPin) throw new SnapshotError('snapshot not initialized')
    // #313: append the literal opt-in scope_evidence=1 after the original
    // q/limit/offset/pin/mount request shape. Every explicit mount Full GET
    // (first page and Load more) must carry evaluator-resolved nine-field
    // evidence and is validated fail-closed before anything is committed.
    let raw: unknown
    try {
      raw = await api<unknown>(
        `/api/v1/search?q=${qs(query)}&limit=100&offset=${offset}${pin}&mount=${qs(mount)}&scope_evidence=1`,
        { requireSnapshot: false },
      )
    } catch (e) {
      if (e instanceof SyntaxError) {
        throw scopedSearchEvidenceError('response body is not valid JSON')
      }
      throw e
    }
    const catalog = mountCatalogForCurrentSnapshot()
    const validated = validateScopedSearchResponse(raw, {
      requestPin,
      mount,
      requestedOffset: offset,
      expectedLimit: 100,
      catalog:
        catalog && catalog.pin === requestPin && catalog.status === 'available'
          ? catalog
          : null,
    })
    return {
      kind: 'full',
      res: validated.res,
      scopeEvidence: validated.scopeEvidence,
    }
  }
  if (mode === 'defs' || mode === 'symbol') {
    const role = mode === 'defs' ? '&role=definition' : ''
    const res = await api<SymbolSearchResponse>(
      `/api/v1/symbols?name=${qs(query)}&limit=100&offset=${offset}${role}${pin}`,
      { expectedSnapshot: requestPin },
    )
    return { kind: 'symbols', res }
  }
  if (mode === 'file') {
    const res = await api<FileSearchResponse>(
      `/api/v1/files?path=${qs(query)}&limit=100&offset=${offset}${pin}`,
      { expectedSnapshot: requestPin },
    )
    return { kind: 'files', res }
  }
  // Only Full-text search supports the exact mount selector. Other modes
  // always send the legacy request shape with no mount parameter.
  const mountParam =
    mode === 'full' && mount !== null ? `&mount=${qs(mount)}` : ''
  const res = await api<SearchResponse>(
    `/api/v1/search?q=${qs(query)}&limit=100&offset=${offset}${pin}${mountParam}`,
    { expectedSnapshot: requestPin },
  )
  return { kind: 'full', res }
}

let searchPending: {
  query: string
  mode: SearchMode
  offset: number
  pin: string
  mount: string | null
} | null = null

async function loadMoreSearch() {
  if (!searchQuery || !snapshotId) return
  const query = searchQuery
  const mode = searchMode
  if (mode === 'literal-paged') {
    // Literal (paged) owns its manual cursor Next page control; never fall
    // through to the legacy offset /api/v1/search request path.
    return
  }
  const offset = searchOffset
  const requestPin = searchPin || snapshotId
  const requestMount = mode === 'full' ? searchMount : null
  if (snapshotId !== requestPin) return
  if (mode === 'full' && requestMount !== selectedMount) return
  if (mode === 'full' && pendingMountScope !== null) {
    preservePendingMountScopeOnFullAttempt()
    return
  }
  if (mode === 'full' && unresolvedMountScope !== null) {
    preserveUnresolvedMountScopeOnFullAttempt()
    return
  }
  // Explicit filename/prefix responses, Path prefix first page and symbol
  // name prefix candidates have no Load more/pagination in this UI.
  if (
    isFileBasenameMode(mode) ||
    isPathPrefixMode(mode) ||
    mode === 'symbol-prefix' ||
    mode === 'symbol-substring' ||
    mode === 'symbol-qualified'
  ) {
    return
  }
  if (
    searchPending &&
    searchPending.query === query &&
    searchPending.mode === mode &&
    searchPending.offset === offset &&
    searchPending.pin === requestPin &&
    searchPending.mount === requestMount
  ) {
    return
  }
  const pending = {
    query,
    mode,
    offset,
    pin: requestPin,
    mount: requestMount,
  }
  searchPending = pending
  const epoch = viewEpoch
  const searchSeq = searchRequestSeq
  const button = resultsEl.querySelector<HTMLButtonElement>('.search-more')
  if (button) {
    button.disabled = true
    button.textContent = 'Loading…'
  }
  clearScopedContinuationEvidenceError()
  try {
    const res = await fetchSearchPage(
      mode,
      query,
      offset,
      requestPin,
      searchContainer,
      requestMount,
    )
    if (
      epoch !== viewEpoch ||
      searchSeq !== searchRequestSeq ||
      searchQuery !== query ||
      searchMode !== mode ||
      searchOffset !== offset ||
      searchPin !== requestPin ||
      searchMount !== requestMount ||
      (mode === 'full' && selectedMount !== requestMount) ||
      snapshotId !== requestPin
    ) {
      return
    }
    renderSearchPage(mode, res, true)
  } catch (e) {
    if (
      epoch !== viewEpoch ||
      searchSeq !== searchRequestSeq ||
      searchQuery !== query ||
      searchMode !== mode ||
      searchOffset !== offset ||
      snapshotId !== requestPin ||
      searchPin !== requestPin ||
      searchMount !== requestMount ||
      (mode === 'full' && selectedMount !== requestMount)
    ) {
      return
    }
    if (mode === 'full' && requestMount !== null) {
      if (isSearchScopeEvidenceError(e)) {
        const box = makeScopedScopeEvidenceErrorBox({
          error: e,
          query,
          mount: requestMount,
          pin: requestPin,
          continuation: true,
        })
        const more = resultsEl.querySelector('.search-more')
        if (more && more.parentElement === resultsEl) {
          resultsEl.insertBefore(box, more)
        } else {
          resultsEl.appendChild(box)
        }
        return
      }
      if (isScopedMountSnapshotError(e) || isScopedMountApiError(e)) {
        if (isScopedMountUnresolvedError(e)) {
          setUnresolvedMountScope({
            mount: requestMount,
            pin: requestPin,
            query,
            reason: `scoped search failed: ${e instanceof Error ? e.message : String(e)}`,
            urlState: {
              q: query,
              mode: 'full',
              mount: requestMount,
              snapshot: requestPin,
            },
          })
        }
        resultsEl.appendChild(makeScopedSearchErrorBox(e, query, requestMount))
        return
      }
      if (isSnapshotError(e)) {
        showSnapshotError(e)
        return
      }
      resultsEl.appendChild(el('div', 'error', `Load more failed: ${String(e)}`))
      return
    }
    if (isSnapshotError(e)) {
      showSnapshotError(e)
      return
    }
    resultsEl.appendChild(el('div', 'error', `Load more failed: ${String(e)}`))
  } finally {
    if (searchPending === pending) searchPending = null
    if (button?.isConnected) {
      button.disabled = false
      button.textContent = 'Load more'
    }
  }
}

function doSearch() {
  const mode = normalizeSearchMode(searchModeEl.value)
  const q = searchQueryForMode(searchInput.value, mode)
  if (q) void runSearch(q, true, mode)
}

function searchMeta(text: string, append: boolean) {
  let meta = resultsEl.querySelector('.meta') as HTMLElement | null
  if (!meta || !append) {
    meta = el('div', 'meta')
    resultsEl.insertBefore(meta, resultsEl.firstChild)
  }
  meta.textContent = text
}

function finishSearchPage(nextOffset: number | null, append: boolean) {
  const oldMore = resultsEl.querySelector('.search-more')
  if (oldMore) oldMore.remove()
  searchOffset = nextOffset ?? searchOffset
  if (nextOffset != null) {
    const more = el('button', 'file-link search-more', 'Load more')
    more.onclick = () => void loadMoreSearch()
    resultsEl.appendChild(more)
  }
  if (searchShown === 0 && append) {
    resultsEl.appendChild(el('div', 'loading', 'No matches.'))
  }
}

function highlightRange(
  text: string,
  start: number | null | undefined,
  end: number | null | undefined,
): DocumentFragment {
  const fragment = document.createDocumentFragment()
  if (
    start == null ||
    end == null ||
    start < 0 ||
    end > text.length ||
    start >= end
  ) {
    fragment.appendChild(document.createTextNode(text))
    return fragment
  }
  if (start > 0) {
    fragment.appendChild(document.createTextNode(text.slice(0, start)))
  }
  const mark = document.createElement('mark')
  mark.textContent = text.slice(start, end)
  fragment.appendChild(mark)
  if (end < text.length) {
    fragment.appendChild(document.createTextNode(text.slice(end)))
  }
  return fragment
}

function searchPageCursor(
  page: OffsetSearchPage,
): { next: number | null; complete: boolean } {
  if (page.kind === 'full') {
    return { next: page.res.next_offset, complete: page.res.complete }
  }
  return { next: page.res.next_offset, complete: page.res.complete }
}

function renderSearchPage(mode: SearchMode, page: SearchPage, append: boolean) {
  if (page.kind === 'literal-paged') return
  if (page.kind === 'path-prefix') {
    // Manual Path prefix continuation is handled by loadMorePathPrefix, which
    // appends without clearing existing rows; renderSearchPage only renders
    // the fresh first-page response.
    if (append) return
    resultFocusIndex = 0
    resultsEl.replaceChildren()
    renderPathPrefixResults(page.res)
    return
  }
  if (
    page.kind === 'basename' ||
    page.kind === 'basename-mount' ||
    page.kind === 'basename-prefix'
  ) {
    if (!append) {
      resultFocusIndex = 0
      resultsEl.replaceChildren()
    }
    if (page.kind === 'basename') renderBasenameResults(page.res)
    else if (page.kind === 'basename-mount') renderBasenameMountResults(page.res)
    else renderBasenamePrefixResults(page.res)
    return
  }
  if (page.kind === 'symbol-prefix') {
    if (append) return
    resultFocusIndex = 0
    resultsEl.replaceChildren()
    renderSymbolPrefixResults(page.res)
    return
  }
  if (page.kind === 'symbol-substring') {
    if (append) return
    resultFocusIndex = 0
    resultsEl.replaceChildren()
    renderSymbolSubstringResults(page.res)
    return
  }
  if (page.kind === 'symbol-qualified') {
    if (append) return
    resultFocusIndex = 0
    resultsEl.replaceChildren()
    renderSymbolQualifiedResults(page.res)
    return
  }
  const cursor = searchPageCursor(page)
  const offset = append ? searchOffset : 0
  if (
    (cursor.next != null &&
      (!Number.isSafeInteger(cursor.next) || cursor.next <= offset)) ||
    (cursor.complete && cursor.next != null)
  ) {
    resultsEl.querySelector('.search-more')?.remove()
    if (!append) resultsEl.replaceChildren()
    resultsEl.appendChild(
      el('div', 'error', 'Search pagination is inconsistent; keeping the results already shown.'),
    )
    return
  }
  if (!append) {
    resultFocusIndex = 0
    resultsEl.replaceChildren()
  }
  if (page.kind === 'full') {
    renderFullResults(page.res, append, page.scopeEvidence)
  } else if (page.kind === 'symbols') {
    renderSymbolResults(page.res, append)
  } else {
    renderFileResults(page.res, append)
  }
}

function paginationNote(complete: boolean, nextOffset: number | null): string {
  if (complete) return ''
  return nextOffset == null
    ? ' · result limit reached; narrow the query'
    : ' · more available'
}

type CursorPageFailureReason =
  | 'loop'
  | 'missing_cursor'
  | 'complete_with_next'
  | 'offset_regression'

type CursorPageCheck =
  | { ok: true; nextCursor: string | null; next: string | number | null }
  | { ok: false; reason: CursorPageFailureReason }

interface CursorGuardState {
  consumed: Set<string>
  cursorMode: boolean
  offset: number
}

function parseNextCursor(value: unknown): string | null {
  return typeof value === 'string' && value.length > 0 ? value : null
}

/** Shared cursor/offset continuation guard used by the refs panel and
 * directory pagination. Rejects repeated/looping/non-advancing cursors,
 * missing mid-stream cursors, complete pages that still carry continuation,
 * and backward offset cursors; keeps the caller's already shown rows intact. */
function validateCursorPage(
  state: CursorGuardState,
  page: { complete: boolean; next_cursor?: unknown; next_offset?: number | null },
  options: { cursorOnly: boolean; requestedCursor: string | null },
): CursorPageCheck {
  const nextCursor = parseNextCursor(page.next_cursor)
  const nextOffset = typeof page.next_offset === 'number' ? page.next_offset : null
  const next = options.cursorOnly ? nextCursor : nextCursor ?? nextOffset
  if (
    nextCursor != null &&
    (nextCursor === options.requestedCursor || state.consumed.has(nextCursor))
  ) {
    return { ok: false, reason: 'loop' }
  }
  if (
    (options.cursorOnly || state.cursorMode) &&
    !page.complete &&
    nextCursor == null
  ) {
    return { ok: false, reason: 'missing_cursor' }
  }
  if (
    !options.cursorOnly &&
    !state.cursorMode &&
    nextCursor == null &&
    nextOffset != null &&
    (!Number.isSafeInteger(nextOffset) || nextOffset <= state.offset)
  ) {
    return { ok: false, reason: 'offset_regression' }
  }
  if (page.complete && next != null) {
    return { ok: false, reason: 'complete_with_next' }
  }
  return { ok: true, nextCursor, next }
}

function directoryCursorErrorMessage(reason: CursorPageFailureReason): string {
  switch (reason) {
    case 'loop':
      return 'Directory cursor did not advance or repeated an earlier page; keeping the entries already shown. You can retry.'
    case 'missing_cursor':
      return 'Directory pagination is incomplete (server reported more entries without a next cursor); keeping the entries already shown. You can retry.'
    case 'complete_with_next':
      return 'Directory pagination is inconsistent (a complete page still returned a cursor); keeping the entries already shown. You can retry.'
    case 'offset_regression':
      return 'Directory pagination offset did not advance; keeping the entries already shown. You can retry.'
  }
}

function updateScopedSearchNotices(
  evidence: ScopedFullSearchEvidence,
  res: SearchResponse,
) {
  const mount = evidence.mount
  const meta = resultsEl.querySelector('.meta')
  let scope = resultsEl.querySelector<HTMLElement>('.search-scope')
  if (!scope) {
    scope = el('div', 'search-scope')
    scope.setAttribute('role', 'status')
    resultsEl.insertBefore(
      scope,
      meta && meta.parentElement === resultsEl ? meta.nextSibling : resultsEl.firstChild,
    )
  }
  scope.dataset.mount = mount
  scope.dataset.snapshot = evidence.snapshot_id
  scope.textContent =
    `Full-text scope: ${mount} · only captured files owned by this exact mount were searched; no other mounts were queried or post-filtered.`
  let partial = resultsEl.querySelector<HTMLElement>('.search-scope-partial')
  const partialNow = res.truncated || !res.complete
  if (partialNow) {
    if (!partial) {
      partial = el('div', 'search-scope-partial')
      partial.setAttribute('role', 'status')
      resultsEl.insertBefore(partial, scope.nextSibling)
    }
    partial.classList.toggle('search-scope-truncated', res.truncated)
    let text = res.truncated
      ? `Scoped result is truncated (partial): showing ${searchShown} hits in mount ${mount}; this is not a complete hit total.`
      : searchShown === 0
        ? `Scoped result is partial: showing 0 hits in mount ${mount}; this is not a complete hit total and match existence is unknown.`
        : `Scoped result is partial: showing ${searchShown} hits in mount ${mount}; more matches exist in this mount.`
    if (res.next_offset != null) {
      text += ' More scoped matches can be loaded with Load more.'
    } else if (searchShown === 0) {
      text += ' No Load more is available for this partial search.'
    } else {
      text += ' No Load more is available for the remaining matches.'
    }
    partial.textContent = text
  } else if (partial) {
    partial.remove()
  }
}

function renderFullResults(
  res: SearchResponse,
  append: boolean,
  scopeEvidence?: ScopedFullSearchEvidence,
) {
  searchShown += res.hits.length
  const moreNote = paginationNote(res.complete, res.next_offset)
  searchMeta(
    `${searchShown} shown · ${res.candidate_files} candidates, ${res.scanned_files} scanned` +
      `${res.full_scan ? ' (full scan)' : ''}${res.truncated ? ' (truncated)' : ''}` +
      `${moreNote} · ${res.snapshot_id}`,
    append,
  )
  if (scopeEvidence) {
    updateScopedSearchNotices(scopeEvidence, res)
  }
  const groups = new Map<string, SearchHit[]>()
  for (const h of res.hits) {
    const arr = groups.get(h.path) ?? []
    arr.push(h)
    groups.set(h.path, arr)
  }
  const existing = new Map<string, HTMLElement>()
  if (append) {
    for (const group of resultsEl.querySelectorAll<HTMLElement>('.group[data-path]')) {
      if (group.dataset.path) existing.set(group.dataset.path, group)
    }
  }
  let currentDir = ''
  for (const [path, hits] of groups) {
    let group = existing.get(path)
    if (!group) {
      const dir = path.includes('/') ? path.slice(0, path.lastIndexOf('/')) : '.'
      if (dir !== currentDir) {
        resultsEl.appendChild(el('div', 'search-dir', dir))
        currentDir = dir
      }
      group = el('div', 'group')
      group.dataset.path = path
      const title = el('button', 'file-link', path)
      title.onclick = () => void openFile(path)
      group.appendChild(title)
      resultsEl.appendChild(group)
    }
    for (const h of hits) {
      const row = el('button', 'hit')
      const text = el('span', 'tx')
      text.appendChild(highlightRange(h.text, h.highlight_start, h.highlight_end))
      row.append(el('span', 'ln', String(h.start_line + 1)), text)
      registerResultRow(
        row,
        `Open ${path} line ${h.start_line + 1} column ${h.start_character + 1}: ${h.text.trim()}`,
        (intent) =>
          openFile(path, h.start_line, h.start_character, {
            focusOnCommitted: intent,
          }),
      )
      group.appendChild(row)
    }
  }
  if (res.hits.length === 0 && searchShown === 0) {
    if (scopeEvidence) {
      const mount = scopeEvidence.mount
      const completeEmpty = res.complete && !res.truncated
      const continuationNote =
        res.next_offset != null
          ? `A verified continuation offset (${res.next_offset}) is available via Load more.`
          : 'No verified continuation offset is available (no Load more is offered for this page).'
      const emptyText = completeEmpty
        ? `No matches in mount ${mount}. This is not a complete workspace no-match; only mount ${mount} was searched and no fallback to All mounts was performed.`
        : `No matches shown in this partial scoped result for mount ${mount}; match existence is unknown and this is not a complete search. ${continuationNote} Only mount ${mount} was searched and no fallback to All mounts was performed.`
      const empty = el('div', 'loading search-scope-empty', emptyText)
      empty.setAttribute('role', 'status')
      resultsEl.appendChild(empty)
    } else {
      resultsEl.appendChild(el('div', 'loading', 'No matches.'))
    }
  }
  finishSearchPage(res.next_offset, append)
}

function renderSymbolResults(res: SymbolSearchResponse, append: boolean) {
  searchShown += res.symbols.length
  searchMeta(
    `${searchShown} symbols${paginationNote(res.complete, res.next_offset)} · ${res.snapshot_id}`,
    append,
  )
  for (const symbol of res.symbols) {
    const row = el('button', 'hit symbol-hit')
    row.append(
      el('span', 'ln', symbol.kind),
      el('span', 'tx', `${symbol.name} · ${symbol.path}:${symbol.start_line + 1}:${symbol.start_character + 1} · ${symbol.role}`),
    )
    registerResultRow(
      row,
      `Open ${symbol.path} line ${symbol.start_line + 1} column ${symbol.start_character + 1}: ${symbol.name} (${symbol.kind}, ${symbol.role})`,
      (intent) =>
        openFile(symbol.path, symbol.start_line, symbol.start_character, {
          focusOnCommitted: intent,
        }),
    )
    resultsEl.appendChild(row)
  }
  if (res.symbols.length === 0 && searchShown === 0) {
    resultsEl.appendChild(el('div', 'loading', 'No symbols.'))
  }
  finishSearchPage(res.next_offset, append)
}

function renderFileResults(res: FileSearchResponse, append: boolean) {
  searchShown += res.files.length
  searchMeta(
    `${searchShown} files${paginationNote(res.complete, res.next_offset)} · ${res.snapshot_id}`,
    append,
  )
  for (const file of res.files) {
    const row = el('button', 'hit file-hit')
    row.append(
      el('span', 'ln', file.lang ?? 'file'),
      el('span', 'tx', file.path),
    )
    registerResultRow(row, `Open file ${file.path}`, (intent) =>
      openFile(file.path, undefined, undefined, { focusOnCommitted: intent }),
    )
    resultsEl.appendChild(row)
  }
  if (res.files.length === 0 && searchShown === 0) {
    resultsEl.appendChild(el('div', 'loading', 'No files.'))
  }
  finishSearchPage(res.next_offset, append)
}

function renderBasenameResults(res: FileBasenameResponse) {
  searchShown = res.files.length
  // No next_offset/complete/Load more exists for #87. Order is exactly the
  // API's full-path byte order; rows show complete paths to disambiguate
  // duplicate basenames.
  searchMeta(
    `Exact filename · ${res.files.length} files` +
      `${res.truncated ? ` · truncated at ${res.limit}` : ''} · ${res.snapshot_id}`,
    false,
  )
  for (const file of res.files) {
    const row = el('button', 'hit file-hit basename-hit')
    row.append(
      el('span', 'ln', file.lang ?? 'file'),
      el('span', 'tx', file.path),
    )
    registerResultRow(row, `Open file ${file.path}`, (intent) =>
      openFile(file.path, undefined, undefined, {
        focusOnCommitted: intent,
        // Open with the pin from this exact response, never a fallback to
        // CURRENT or whatever pin may be current later.
        snapshot: res.snapshot_id,
      }),
    )
    resultsEl.appendChild(row)
  }
  if (res.truncated) {
    const notice = el(
      'div',
      'basename-truncated',
      `Truncated: showing the first ${res.limit} exact matches. More files share this exact filename; this mode has no Load more or pagination.`,
    )
    notice.setAttribute('role', 'status')
    resultsEl.appendChild(notice)
  }
  if (res.files.length === 0) {
    resultsEl.appendChild(
      el('div', 'loading', 'No files with this exact filename.'),
    )
  }
}

function renderBasenameMountResults(res: FileBasenameMountResponse) {
  // Validated before this function is called: the closed seven-field response
  // is bound to the requested exact mount, captured pin, literal basename,
  // known catalog ownership boundary, strict UTF-8 path order and #278 work
  // counters (including selector_validation_probes). Rows are rendered only
  // from that verified payload; no local sort/filter/paging/fabrication.
  searchShown = res.files.length
  const verifiedPin = res.snapshot_id
  const verifiedMount = res.mount
  searchMeta(
    `Exact filename · ${res.files.length} files` +
      `${res.truncated ? ` · truncated at ${res.limit}` : ''}` +
      ` · mount ${res.mount} · ${res.snapshot_id}`,
    false,
  )
  const scope = el('div', 'basename-scope')
  scope.setAttribute('role', 'status')
  scope.dataset.mount = verifiedMount
  scope.dataset.snapshot = verifiedPin
  scope.textContent =
    `Exact filename scope: ${verifiedMount} · only captured files owned by this exact mount were matched; no other mounts were queried or post-filtered.`
  const meta = resultsEl.querySelector('.meta')
  resultsEl.insertBefore(
    scope,
    meta && meta.parentElement === resultsEl ? meta.nextSibling : resultsEl.firstChild,
  )
  for (const file of res.files) {
    const row = el('button', 'hit file-hit basename-hit basename-mount-hit')
    row.dataset.mount = verifiedMount
    row.dataset.snapshot = verifiedPin
    row.append(
      el('span', 'ln', file.lang ?? 'file'),
      el('span', 'tx', file.path),
    )
    registerResultRow(row, `Open file ${file.path}`, (intent) => {
      if (
        searchMode !== 'basename' ||
        searchMount !== verifiedMount ||
        searchPin !== verifiedPin
      ) {
        return
      }
      return openFile(file.path, undefined, undefined, {
        focusOnCommitted: intent,
        // Open with the verified response pin/scope from this exact payload.
        snapshot: verifiedPin,
      })
    })
    resultsEl.appendChild(row)
  }
  if (res.truncated) {
    const notice = el(
      'div',
      'basename-truncated basename-mount-truncated',
      `Truncated: showing the first ${res.limit} exact matches in mount ${res.mount}. More files share this exact filename in this mount; this mode has no Load more or pagination.`,
    )
    notice.setAttribute('role', 'status')
    resultsEl.appendChild(notice)
  }
  if (res.files.length === 0) {
    const empty = el(
      'div',
      'loading basename-scope-empty basename-mount-empty',
      `No files with this exact filename in mount ${res.mount}. This is not a complete workspace no-match; only mount ${res.mount} was searched and no fallback to All mounts was performed.`,
    )
    empty.setAttribute('role', 'status')
    resultsEl.appendChild(empty)
  }
}

function renderBasenamePrefixResults(res: FileBasenamePrefixResponse) {
  searchShown = res.files.length
  // No next_offset/complete/Load more exists for #90. Order is exactly the
  // API's basename-then-path byte order; rows show complete paths to
  // disambiguate duplicate basenames.
  searchMeta(
    `Filename prefix · ${res.files.length} files` +
      `${res.truncated ? ` · truncated at ${res.limit}` : ''} · ${res.snapshot_id}`,
    false,
  )
  for (const file of res.files) {
    const row = el('button', 'hit file-hit basename-prefix-hit')
    row.append(
      el('span', 'ln', file.lang ?? 'file'),
      el('span', 'tx', file.path),
    )
    registerResultRow(row, `Open file ${file.path}`, (intent) =>
      openFile(file.path, undefined, undefined, {
        focusOnCommitted: intent,
        // Open with the pin from this filename-prefix response, never a
        // fallback to CURRENT or whatever pin may be current later.
        snapshot: res.snapshot_id,
      }),
    )
    resultsEl.appendChild(row)
  }
  if (res.truncated) {
    const notice = el(
      'div',
      'basename-truncated basename-prefix-truncated',
      `Truncated: showing the first ${res.limit} matching files. More files start with this filename prefix; this mode has no Load more or pagination.`,
    )
    notice.setAttribute('role', 'status')
    resultsEl.appendChild(notice)
  }
  if (res.files.length === 0) {
    resultsEl.appendChild(
      el(
        'div',
        'loading basename-prefix-empty',
        'No files with this filename prefix.',
      ),
    )
  }
}

const SYMBOL_DETAILS_DEFAULT_LOCATION_LIMIT = 20
const SYMBOL_DETAILS_DEFAULT_MAX_OUTPUT_BYTES = 262144
const SYMBOL_DETAILS_DEFAULT_MAX_SOURCE_READ_BYTES = 8388608

function symbolDetailsIsRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function symbolDetailsClosedKeys(
  value: Record<string, unknown>,
  keys: readonly string[],
  label: string,
) {
  const actual = Object.keys(value)
  if (
    actual.length !== keys.length ||
    keys.some((key) => !Object.prototype.hasOwnProperty.call(value, key))
  ) {
    throw new ApiError(
      `symbol details ${label} does not have the closed required field set`,
      502,
      'symbol_details_response_mismatch',
    )
  }
}

function symbolDetailsString(
  value: Record<string, unknown>,
  key: string,
  label: string,
): string {
  const field = value[key]
  if (typeof field !== 'string') {
    throw new ApiError(
      `symbol details ${label}.${key} is not a string`,
      502,
      'symbol_details_response_mismatch',
    )
  }
  return field
}

function symbolDetailsNullableString(
  value: Record<string, unknown>,
  key: string,
  label: string,
): string | null {
  const field = value[key]
  if (field !== null && typeof field !== 'string') {
    throw new ApiError(
      `symbol details ${label}.${key} is neither string nor null`,
      502,
      'symbol_details_response_mismatch',
    )
  }
  return field
}

function symbolDetailsBoolean(
  value: Record<string, unknown>,
  key: string,
  label: string,
): boolean {
  const field = value[key]
  if (typeof field !== 'boolean') {
    throw new ApiError(
      `symbol details ${label}.${key} is not a boolean`,
      502,
      'symbol_details_response_mismatch',
    )
  }
  return field
}

function symbolDetailsSafeInteger(
  value: unknown,
  label: string,
  min: number,
  max: number,
): number {
  if (
    typeof value !== 'number' ||
    !Number.isSafeInteger(value) ||
    value < min ||
    value > max
  ) {
    throw new ApiError(
      `symbol details ${label} is not an exactly representable integer in range`,
      502,
      'symbol_details_response_mismatch',
    )
  }
  return value
}

function symbolDetailsU32(value: unknown, label: string, min = 0): number {
  return symbolDetailsSafeInteger(value, label, min, 4294967295)
}

function validateSymbolDetailsResponse(
  raw: unknown,
  expectedPin: string,
  expectedSymbolId: number,
): SymbolDetailsResponse {
  if (!symbolDetailsIsRecord(raw)) {
    throw new ApiError(
      'symbol details response is not a JSON object',
      502,
      'symbol_details_response_mismatch',
    )
  }
  symbolDetailsClosedKeys(
    raw,
    [
      'snapshot_id',
      'symbol_id',
      'scheme',
      'key',
      'raw_symbol',
      'lang',
      'name',
      'kind',
      'container',
      'signature',
      'params',
      'scope',
      'origin',
      'confidence',
      'is_local',
      'internal_linkage',
      'locations',
      'locations_status',
      'partial',
      'work',
      'output_bytes',
      'location_limit',
      'max_output_bytes',
      'max_source_read_bytes',
    ],
    'response',
  )
  const snapshotId = symbolDetailsString(raw, 'snapshot_id', 'response')
  if (snapshotId !== expectedPin) {
    throw new SnapshotError('index snapshot changed; reload required')
  }
  const symbolId = symbolDetailsSafeInteger(
    raw.symbol_id,
    'response.symbol_id',
    1,
    Number.MAX_SAFE_INTEGER,
  )
  if (symbolId !== expectedSymbolId) {
    throw new ApiError(
      'symbol details response symbol_id does not match the selected candidate',
      502,
      'symbol_details_response_mismatch',
    )
  }
  const scheme = symbolDetailsString(raw, 'scheme', 'response')
  const key = symbolDetailsString(raw, 'key', 'response')
  const rawSymbol = symbolDetailsNullableString(raw, 'raw_symbol', 'response')
  const lang = symbolDetailsString(raw, 'lang', 'response')
  const name = symbolDetailsString(raw, 'name', 'response')
  const kind = symbolDetailsString(raw, 'kind', 'response')
  const container = symbolDetailsNullableString(raw, 'container', 'response')
  const signature = symbolDetailsNullableString(raw, 'signature', 'response')
  const params = symbolDetailsNullableString(raw, 'params', 'response')
  const scope = symbolDetailsNullableString(raw, 'scope', 'response')
  const origin = symbolDetailsString(raw, 'origin', 'response')
  const confidence = symbolDetailsString(raw, 'confidence', 'response')
  const isLocal = symbolDetailsBoolean(raw, 'is_local', 'response')
  const internalLinkage = symbolDetailsBoolean(
    raw,
    'internal_linkage',
    'response',
  )
  const locationLimit = symbolDetailsSafeInteger(
    raw.location_limit,
    'response.location_limit',
    1,
    100,
  )
  if (locationLimit !== SYMBOL_DETAILS_DEFAULT_LOCATION_LIMIT) {
    throw new ApiError(
      'symbol details response echoed an unexpected location_limit',
      502,
      'symbol_details_response_mismatch',
    )
  }
  const maxOutputBytes = symbolDetailsSafeInteger(
    raw.max_output_bytes,
    'response.max_output_bytes',
    1,
    262144,
  )
  if (maxOutputBytes !== SYMBOL_DETAILS_DEFAULT_MAX_OUTPUT_BYTES) {
    throw new ApiError(
      'symbol details response echoed an unexpected max_output_bytes',
      502,
      'symbol_details_response_mismatch',
    )
  }
  const maxSourceReadBytes = symbolDetailsSafeInteger(
    raw.max_source_read_bytes,
    'response.max_source_read_bytes',
    1,
    67108864,
  )
  if (maxSourceReadBytes !== SYMBOL_DETAILS_DEFAULT_MAX_SOURCE_READ_BYTES) {
    throw new ApiError(
      'symbol details response echoed an unexpected max_source_read_bytes',
      502,
      'symbol_details_response_mismatch',
    )
  }
  const outputBytes = symbolDetailsSafeInteger(
    raw.output_bytes,
    'response.output_bytes',
    0,
    262144,
  )
  if (outputBytes > maxOutputBytes) {
    throw new ApiError(
      'symbol details output_bytes exceeds max_output_bytes',
      502,
      'symbol_details_response_mismatch',
    )
  }
  if (!Array.isArray(raw.locations)) {
    throw new ApiError(
      'symbol details response.locations is not an array',
      502,
      'symbol_details_response_mismatch',
    )
  }
  if (raw.locations.length > locationLimit) {
    throw new ApiError(
      'symbol details response.locations exceeds location_limit',
      502,
      'symbol_details_response_mismatch',
    )
  }
  const locations: SymbolDetailsLocation[] = []
  let previousLocationId: number | null = null
  for (let index = 0; index < raw.locations.length; index += 1) {
    const item = raw.locations[index]
    const label = `locations[${index}]`
    if (!symbolDetailsIsRecord(item)) {
      throw new ApiError(
        `symbol details ${label} is not an object`,
        502,
        'symbol_details_response_mismatch',
      )
    }
    symbolDetailsClosedKeys(
      item,
      [
        'location_id',
        'file_id',
        'path',
        'role',
        'origin',
        'confidence',
        'start_byte',
        'end_byte',
        'line',
        'col',
        'end_line',
        'end_col',
      ],
      label,
    )
    const locationId = symbolDetailsSafeInteger(
      item.location_id,
      `${label}.location_id`,
      Number.MIN_SAFE_INTEGER,
      Number.MAX_SAFE_INTEGER,
    )
    if (previousLocationId !== null && locationId <= previousLocationId) {
      throw new ApiError(
        `symbol details ${label}.location_id is not strictly ascending`,
        502,
        'symbol_details_response_mismatch',
      )
    }
    previousLocationId = locationId
    const fileId = symbolDetailsSafeInteger(
      item.file_id,
      `${label}.file_id`,
      Number.MIN_SAFE_INTEGER,
      Number.MAX_SAFE_INTEGER,
    )
    const locationPath = symbolDetailsString(item, 'path', label)
    const role = symbolDetailsString(item, 'role', label)
    const locationOrigin = symbolDetailsString(item, 'origin', label)
    const locationConfidence = symbolDetailsString(item, 'confidence', label)
    if (locationPath.length === 0 || role.length === 0) {
      throw new ApiError(
        `symbol details ${label}.path/role is empty`,
        502,
        'symbol_details_response_mismatch',
      )
    }
    const startByte = symbolDetailsU32(item.start_byte, `${label}.start_byte`)
    const endByte = symbolDetailsU32(item.end_byte, `${label}.end_byte`)
    if (startByte >= endByte) {
      throw new ApiError(
        `symbol details ${label} start_byte is not less than end_byte`,
        502,
        'symbol_details_response_mismatch',
      )
    }
    const line = symbolDetailsU32(item.line, `${label}.line`, 1)
    const col = symbolDetailsU32(item.col, `${label}.col`, 1)
    const endLine = symbolDetailsU32(item.end_line, `${label}.end_line`, 1)
    const endCol = symbolDetailsU32(item.end_col, `${label}.end_col`, 1)
    if (endLine < line || (endLine === line && endCol <= col)) {
      throw new ApiError(
        `symbol details ${label} has inconsistent line/col ordering`,
        502,
        'symbol_details_response_mismatch',
      )
    }
    const span = endByte - startByte
    if (
      startByte < (line - 1) + (col - 1) ||
      (line === 1 && col !== Math.min(startByte + 1, 4294967295)) ||
      endByte < (endLine - 1) + (endCol - 1) ||
      (endLine === 1 && endCol !== Math.min(endByte + 1, 4294967295)) ||
      (endLine === line
        ? endCol !== Math.min(col + span, 4294967295)
        : span < (endLine - line) + (endCol - 1))
    ) {
      throw new ApiError(
        `symbol details ${label} byte/line/col arithmetic is inconsistent`,
        502,
        'symbol_details_response_mismatch',
      )
    }
    locations.push({
      location_id: locationId,
      file_id: fileId,
      path: locationPath,
      role,
      origin: locationOrigin,
      confidence: locationConfidence,
      start_byte: startByte,
      end_byte: endByte,
      line,
      col,
      end_line: endLine,
      end_col: endCol,
    })
  }
  const locationsStatus = symbolDetailsString(raw, 'locations_status', 'response')
  if (
    locationsStatus !== 'located' &&
    locationsStatus !== 'no_stored_locations' &&
    locationsStatus !== 'no_readable_location'
  ) {
    throw new ApiError(
      'symbol details response.locations_status is not a supported value',
      502,
      'symbol_details_response_mismatch',
    )
  }
  if (
    (locationsStatus === 'located' && locations.length === 0) ||
    (locationsStatus !== 'located' && locations.length > 0)
  ) {
    throw new ApiError(
      'symbol details response.locations_status conflicts with locations length',
      502,
      'symbol_details_response_mismatch',
    )
  }
  if (!symbolDetailsIsRecord(raw.work)) {
    throw new ApiError(
      'symbol details response.work is not an object',
      502,
      'symbol_details_response_mismatch',
    )
  }
  symbolDetailsClosedKeys(
    raw.work,
    [
      'algorithm',
      'symbol_rows_accessed',
      'location_rows_accessed',
      'candidate_rows_read',
      'invalid_location_rows_skipped',
      'locations_returned',
      'has_more_location_rows',
      'line_indexes_built',
      'line_index_bytes_scanned',
      'sqlite_vm_steps',
      'output_bytes',
    ],
    'work',
  )
  const algorithm = symbolDetailsString(raw.work, 'algorithm', 'work')
  if (algorithm !== 'sqlite_symbol_details_locations_index') {
    throw new ApiError(
      'symbol details response.work.algorithm is unsupported',
      502,
      'symbol_details_response_mismatch',
    )
  }
  const symbolRowsAccessed = symbolDetailsSafeInteger(
    raw.work.symbol_rows_accessed,
    'work.symbol_rows_accessed',
    0,
    1,
  )
  if (symbolRowsAccessed !== 1) {
    throw new ApiError(
      'symbol details response.work.symbol_rows_accessed is not 1',
      502,
      'symbol_details_response_mismatch',
    )
  }
  const locationRowsAccessed = symbolDetailsSafeInteger(
    raw.work.location_rows_accessed,
    'work.location_rows_accessed',
    0,
    100,
  )
  if (locationRowsAccessed > locationLimit) {
    throw new ApiError(
      'symbol details response.work.location_rows_accessed exceeds location_limit',
      502,
      'symbol_details_response_mismatch',
    )
  }
  const candidateRowsRead = symbolDetailsSafeInteger(
    raw.work.candidate_rows_read,
    'work.candidate_rows_read',
    0,
    101,
  )
  const invalidRowsSkipped = symbolDetailsSafeInteger(
    raw.work.invalid_location_rows_skipped,
    'work.invalid_location_rows_skipped',
    0,
    100,
  )
  if (invalidRowsSkipped > locationRowsAccessed) {
    throw new ApiError(
      'symbol details response.work.invalid_location_rows_skipped exceeds accessed',
      502,
      'symbol_details_response_mismatch',
    )
  }
  const locationsReturned = symbolDetailsSafeInteger(
    raw.work.locations_returned,
    'work.locations_returned',
    0,
    100,
  )
  if (locationsReturned !== locations.length) {
    throw new ApiError(
      'symbol details response.work.locations_returned does not equal locations length',
      502,
      'symbol_details_response_mismatch',
    )
  }
  const hasMore = symbolDetailsBoolean(
    raw.work,
    'has_more_location_rows',
    'work',
  )
  if (candidateRowsRead !== locationRowsAccessed + (hasMore ? 1 : 0)) {
    throw new ApiError(
      'symbol details response.work.candidate_rows_read conflicts with accessed/has_more',
      502,
      'symbol_details_response_mismatch',
    )
  }
  if (hasMore && locationRowsAccessed !== locationLimit) {
    throw new ApiError(
      'symbol details response.work.has_more_location_rows requires accessed == location_limit',
      502,
      'symbol_details_response_mismatch',
    )
  }
  if (locations.length + invalidRowsSkipped > locationRowsAccessed) {
    throw new ApiError(
      'symbol details response returned + invalid rows exceed accessed rows',
      502,
      'symbol_details_response_mismatch',
    )
  }
  const lineIndexesBuilt = symbolDetailsSafeInteger(
    raw.work.line_indexes_built,
    'work.line_indexes_built',
    0,
    100,
  )
  const lineIndexBytesScanned = symbolDetailsSafeInteger(
    raw.work.line_index_bytes_scanned,
    'work.line_index_bytes_scanned',
    0,
    67108864,
  )
  if (lineIndexBytesScanned > maxSourceReadBytes) {
    throw new ApiError(
      'symbol details response.work.line_index_bytes_scanned exceeds max_source_read_bytes',
      502,
      'symbol_details_response_mismatch',
    )
  }
  if ((lineIndexesBuilt === 0) !== (lineIndexBytesScanned === 0)) {
    throw new ApiError(
      'symbol details response line_indexes_built and line_index_bytes_scanned must both be zero or both positive',
      502,
      'symbol_details_response_mismatch',
    )
  }
  const sqliteVmSteps = symbolDetailsSafeInteger(
    raw.work.sqlite_vm_steps,
    'work.sqlite_vm_steps',
    0,
    Number.MAX_SAFE_INTEGER,
  )
  if (sqliteVmSteps <= 0) {
    throw new ApiError(
      'symbol details response.work.sqlite_vm_steps must be positive',
      502,
      'symbol_details_response_mismatch',
    )
  }
  const workOutputBytes = symbolDetailsSafeInteger(
    raw.work.output_bytes,
    'work.output_bytes',
    0,
    262144,
  )
  if (workOutputBytes !== outputBytes) {
    throw new ApiError(
      'symbol details response.work.output_bytes does not equal top-level output_bytes',
      502,
      'symbol_details_response_mismatch',
    )
  }
  let partial: SymbolDetailsPartial | null = null
  if (raw.partial !== null) {
    if (!symbolDetailsIsRecord(raw.partial)) {
      throw new ApiError(
        'symbol details response.partial is neither object nor null',
        502,
        'symbol_details_response_mismatch',
      )
    }
    symbolDetailsClosedKeys(
      raw.partial,
      [
        'reason',
        'location_rows_accessed',
        'invalid_location_rows_skipped',
        'locations_returned',
        'has_more_location_rows',
      ],
      'partial',
    )
    const reason = symbolDetailsString(raw.partial, 'reason', 'partial')
    if (
      reason !== 'location_limit' &&
      reason !== 'output_byte_budget' &&
      reason !== 'source_read_budget' &&
      reason !== 'invalid_location_rows'
    ) {
      throw new ApiError(
        'symbol details response.partial.reason is not a supported value',
        502,
        'symbol_details_response_mismatch',
      )
    }
    const partialAccessed = symbolDetailsSafeInteger(
      raw.partial.location_rows_accessed,
      'partial.location_rows_accessed',
      0,
      100,
    )
    const partialInvalid = symbolDetailsSafeInteger(
      raw.partial.invalid_location_rows_skipped,
      'partial.invalid_location_rows_skipped',
      0,
      100,
    )
    const partialReturned = symbolDetailsSafeInteger(
      raw.partial.locations_returned,
      'partial.locations_returned',
      0,
      100,
    )
    const partialHasMore = symbolDetailsBoolean(
      raw.partial,
      'has_more_location_rows',
      'partial',
    )
    if (
      partialAccessed !== locationRowsAccessed ||
      partialInvalid !== invalidRowsSkipped ||
      partialReturned !== locationsReturned ||
      partialHasMore !== hasMore
    ) {
      throw new ApiError(
        'symbol details response.partial counters disagree with work',
        502,
        'symbol_details_response_mismatch',
      )
    }
    if (reason === 'location_limit') {
      if (
        !partialHasMore ||
        partialAccessed !== locationLimit ||
        candidateRowsRead !== locationLimit + 1 ||
        locations.length + invalidRowsSkipped !== locationRowsAccessed
      ) {
        throw new ApiError(
          'symbol details location_limit partial conflicts with accessed/candidate/attribution',
          502,
          'symbol_details_response_mismatch',
        )
      }
    } else if (reason === 'output_byte_budget' || reason === 'source_read_budget') {
      if (
        partialHasMore ||
        locations.length >= locationLimit ||
        locations.length + invalidRowsSkipped !== locationRowsAccessed - 1
      ) {
        throw new ApiError(
          'symbol details early-budget partial conflicts with attribution/has_more/location_limit',
          502,
          'symbol_details_response_mismatch',
        )
      }
    } else if (
      reason === 'invalid_location_rows' &&
      (partialHasMore ||
        partialInvalid === 0 ||
        locations.length + invalidRowsSkipped !== locationRowsAccessed)
    ) {
      throw new ApiError(
        'symbol details invalid_location_rows partial conflicts with attribution/has_more',
        502,
        'symbol_details_response_mismatch',
      )
    }
    partial = {
      reason,
      location_rows_accessed: partialAccessed,
      invalid_location_rows_skipped: partialInvalid,
      locations_returned: partialReturned,
      has_more_location_rows: partialHasMore,
    }
  } else if (
    invalidRowsSkipped !== 0 ||
    hasMore ||
    locations.length !== locationRowsAccessed
  ) {
    throw new ApiError(
      'symbol details response.partial is null despite skipped/more rows or unattributed access',
      502,
      'symbol_details_response_mismatch',
    )
  }
  if (locationsStatus === 'no_stored_locations') {
    if (
      locationRowsAccessed !== 0 ||
      candidateRowsRead !== 0 ||
      invalidRowsSkipped !== 0 ||
      locationsReturned !== 0 ||
      partial !== null ||
      lineIndexesBuilt !== 0 ||
      lineIndexBytesScanned !== 0
    ) {
      throw new ApiError(
        'symbol details no_stored_locations counters conflict with empty access',
        502,
        'symbol_details_response_mismatch',
      )
    }
  }
  if (locationsStatus === 'no_readable_location' && locationRowsAccessed <= 0) {
    throw new ApiError(
      'symbol details no_readable_location requires accessed location rows',
      502,
      'symbol_details_response_mismatch',
    )
  }
  const returnedMaxEndByFile = new Map<number, number>()
  for (const location of locations) {
    const prior = returnedMaxEndByFile.get(location.file_id)
    if (prior === undefined || location.end_byte > prior) {
      returnedMaxEndByFile.set(location.file_id, location.end_byte)
    }
  }
  const distinctReturnedFiles = returnedMaxEndByFile.size
  if (lineIndexesBuilt < distinctReturnedFiles) {
    throw new ApiError(
      'symbol details response line_indexes_built is below distinct returned file_ids',
      502,
      'symbol_details_response_mismatch',
    )
  }
  let requiredScannedBytes = 0
  for (const maxEnd of returnedMaxEndByFile.values()) {
    requiredScannedBytes += maxEnd
  }
  if (lineIndexBytesScanned < requiredScannedBytes) {
    throw new ApiError(
      'symbol details response line_index_bytes_scanned is below returned file evidence',
      502,
      'symbol_details_response_mismatch',
    )
  }
  const budgetStoppedNewFile =
    partial?.reason === 'output_byte_budget' ? 1 : 0
  const maxAttributableBuilt =
    distinctReturnedFiles + invalidRowsSkipped + budgetStoppedNewFile
  if (lineIndexesBuilt > maxAttributableBuilt) {
    throw new ApiError(
      'symbol details response line_indexes_built exceeds attributable file_ids',
      502,
      'symbol_details_response_mismatch',
    )
  }
  const coreProjection = {
    snapshot_id: snapshotId,
    symbol_id: symbolId,
    scheme,
    key,
    raw_symbol: rawSymbol,
    lang,
    name,
    kind,
    container,
    signature,
    params,
    scope,
    origin,
    confidence,
    is_local: isLocal,
    internal_linkage: internalLinkage,
    locations: locations.map((location) => ({
      location_id: location.location_id,
      file_id: location.file_id,
      path: location.path,
      role: location.role,
      origin: location.origin,
      confidence: location.confidence,
      start_byte: location.start_byte,
      end_byte: location.end_byte,
      line: location.line,
      col: location.col,
      end_line: location.end_line,
      end_col: location.end_col,
    })),
  }
  const expectedCoreBytes = new TextEncoder().encode(
    JSON.stringify(coreProjection),
  ).length
  if (outputBytes !== expectedCoreBytes) {
    throw new ApiError(
      'symbol details response.output_bytes does not equal exact compact core UTF-8 JSON bytes',
      502,
      'symbol_details_response_mismatch',
    )
  }
  return {
    snapshot_id: snapshotId,
    symbol_id: symbolId,
    scheme,
    key,
    raw_symbol: rawSymbol,
    lang,
    name,
    kind,
    container,
    signature,
    params,
    scope,
    origin,
    confidence,
    is_local: isLocal,
    internal_linkage: internalLinkage,
    locations,
    locations_status: locationsStatus,
    partial,
    work: {
      algorithm,
      symbol_rows_accessed: symbolRowsAccessed,
      location_rows_accessed: locationRowsAccessed,
      candidate_rows_read: candidateRowsRead,
      invalid_location_rows_skipped: invalidRowsSkipped,
      locations_returned: locationsReturned,
      has_more_location_rows: hasMore,
      line_indexes_built: lineIndexesBuilt,
      line_index_bytes_scanned: lineIndexBytesScanned,
      sqlite_vm_steps: sqliteVmSteps,
      output_bytes: workOutputBytes,
    },
    output_bytes: outputBytes,
    location_limit: locationLimit,
    max_output_bytes: maxOutputBytes,
    max_source_read_bytes: maxSourceReadBytes,
  }
}

function symbolDetailsField(
  container: HTMLElement,
  className: string,
  label: string,
  value: string | number | boolean | null,
): HTMLElement {
  const row = el('div', `symbol-details-field ${className}`)
  row.dataset.field = className
  const dt = el('dt', 'symbol-details-label', label)
  const dd = el('dd', 'symbol-details-value')
  if (value === null) {
    dd.textContent = 'null'
    dd.classList.add('symbol-details-null')
    dd.dataset.null = 'true'
  } else {
    dd.textContent = String(value)
  }
  row.append(dt, dd)
  container.appendChild(row)
  return row
}

function renderSymbolDetailsSuccess(
  panel: HTMLElement,
  body: HTMLElement,
  details: SymbolDetailsResponse,
) {
  panel.dataset.state = details.locations_status
  panel.dataset.locationsStatus = details.locations_status
  panel.dataset.partialReason = details.partial?.reason ?? ''
  panel.dataset.partial = details.partial === null ? 'false' : 'true'
  panel.dataset.outputBytes = String(details.output_bytes)
  const content = document.createDocumentFragment()
  const summary = el(
    'div',
    'symbol-details-summary',
    `Selected symbol ${details.name} · symbol ${details.symbol_id} · snapshot ${details.snapshot_id}`,
  )
  content.appendChild(summary)
  const status = el('section', 'symbol-details-status')
  status.dataset.locationsStatus = details.locations_status
  status.appendChild(
    el(
      'div',
      'symbol-details-status-heading',
      `locations_status: ${details.locations_status}`,
    ),
  )
  status.appendChild(
    el(
      'div',
      'symbol-details-status-detail',
      details.locations_status === 'located'
        ? 'At least one validated location was returned. Returned locations are bounded and are not a complete definitions/declarations claim.'
        : details.locations_status === 'no_stored_locations'
          ? 'The known symbol handle has no stored locations in this snapshot. Returned locations are empty; this is distinct from an unknown-symbol 404.'
          : 'Candidate location rows were accessed, but none were readable as a valid location. Returned locations are empty; this is distinct from no_stored_locations and from an unknown-symbol 404.',
    ),
  )
  content.appendChild(status)

  const metadata = el('dl', 'symbol-details-metadata')
  symbolDetailsField(metadata, 'symbol-details-snapshot-id', 'snapshot_id', details.snapshot_id)
  symbolDetailsField(metadata, 'symbol-details-symbol-id', 'symbol_id', details.symbol_id)
  symbolDetailsField(metadata, 'symbol-details-scheme', 'scheme', details.scheme)
  symbolDetailsField(metadata, 'symbol-details-key', 'key', details.key)
  symbolDetailsField(metadata, 'symbol-details-raw-symbol', 'raw_symbol (nullable)', details.raw_symbol)
  symbolDetailsField(metadata, 'symbol-details-lang', 'lang', details.lang)
  symbolDetailsField(metadata, 'symbol-details-name', 'name', details.name)
  symbolDetailsField(metadata, 'symbol-details-kind', 'kind', details.kind)
  symbolDetailsField(metadata, 'symbol-details-container', 'container (nullable)', details.container)
  symbolDetailsField(metadata, 'symbol-details-signature', 'signature (nullable)', details.signature)
  symbolDetailsField(metadata, 'symbol-details-params', 'params (nullable)', details.params)
  symbolDetailsField(metadata, 'symbol-details-scope', 'scope (nullable)', details.scope)
  symbolDetailsField(metadata, 'symbol-details-symbol-origin', 'origin (symbol row)', details.origin)
  symbolDetailsField(metadata, 'symbol-details-symbol-confidence', 'confidence (symbol row)', details.confidence)
  symbolDetailsField(metadata, 'symbol-details-is-local', 'is_local', details.is_local)
  symbolDetailsField(metadata, 'symbol-details-internal-linkage', 'internal_linkage', details.internal_linkage)
  content.appendChild(metadata)

  const locationsSection = el('section', 'symbol-details-locations')
  locationsSection.appendChild(el('div', 'symbol-details-locations-heading', 'Locations'))
  locationsSection.appendChild(
    el(
      'p',
      'symbol-details-coordinate-note',
      'Each location row is rendered separately in raw location_id order; same-coordinate rows with different role/origin/confidence are not merged. line/col are 1-based line and 1-based UTF-8 byte column values (not UTF-16); start_byte/end_byte are stored 0-based UTF-8 half-open byte offsets shown only as facts, with no inferred UTF-16 selection.',
    ),
  )
  if (details.locations.length === 0) {
    locationsSection.appendChild(
      el(
        'div',
        'symbol-details-locations-empty',
        `Returned locations: 0 (${details.locations_status}).`,
      ),
    )
  } else {
    const list = el('ol', 'symbol-details-location-list')
    details.locations.forEach((location, index) => {
      const item = el('li', 'symbol-details-location')
      item.dataset.locationId = String(location.location_id)
      item.dataset.role = location.role
      item.dataset.origin = location.origin
      item.dataset.confidence = location.confidence
      item.appendChild(
        el(
          'div',
          'symbol-details-location-heading',
          `Location ${index + 1} of ${details.locations.length} returned (location_id ${location.location_id})`,
        ),
      )
      const dl = el('dl', 'symbol-details-location-fields')
      symbolDetailsField(dl, 'symbol-details-location-id', 'location_id', location.location_id)
      symbolDetailsField(dl, 'symbol-details-file-id', 'file_id', location.file_id)
      symbolDetailsField(dl, 'symbol-details-location-path', 'path', location.path)
      symbolDetailsField(dl, 'symbol-details-location-role', 'role (raw location role)', location.role)
      symbolDetailsField(dl, 'symbol-details-location-origin', 'origin (raw location origin)', location.origin)
      symbolDetailsField(dl, 'symbol-details-location-confidence', 'confidence (raw location confidence)', location.confidence)
      symbolDetailsField(dl, 'symbol-details-start-byte', 'start_byte (0-based UTF-8 byte offset, half-open)', location.start_byte)
      symbolDetailsField(dl, 'symbol-details-end-byte', 'end_byte (0-based UTF-8 byte offset, half-open)', location.end_byte)
      symbolDetailsField(dl, 'symbol-details-line', 'line (1-based)', location.line)
      symbolDetailsField(dl, 'symbol-details-col', 'col (1-based UTF-8 byte column, not UTF-16)', location.col)
      symbolDetailsField(dl, 'symbol-details-end-line', 'end_line (1-based)', location.end_line)
      symbolDetailsField(dl, 'symbol-details-end-col', 'end_col (1-based UTF-8 byte column, not UTF-16)', location.end_col)
      item.appendChild(dl)
      list.appendChild(item)
    })
    locationsSection.appendChild(list)
  }
  content.appendChild(locationsSection)

  const partialSection = el('section', 'symbol-details-partial')
  partialSection.dataset.partialReason = details.partial?.reason ?? 'none'
  partialSection.appendChild(
    el(
      'div',
      'symbol-details-bounded',
      `Bounded returned: ${details.locations.length} location(s); location_limit ${details.location_limit}. No exact total is supplied; this response is not a complete definitions/declarations claim and has no automatic pagination.`,
    ),
  )
  if (details.partial === null) {
    partialSection.appendChild(
      el(
        'div',
        'symbol-details-partial-none',
        'partial: null (no partial reason within the inspected bounded window)',
      ),
    )
  } else {
    partialSection.appendChild(
      el(
        'div',
        'symbol-details-partial-heading',
        `partial.reason: ${details.partial.reason}`,
      ),
    )
    const partialFields = el('dl', 'symbol-details-partial-fields')
    symbolDetailsField(partialFields, 'symbol-details-partial-location-rows-accessed', 'partial.location_rows_accessed', details.partial.location_rows_accessed)
    symbolDetailsField(partialFields, 'symbol-details-partial-invalid-location-rows-skipped', 'partial.invalid_location_rows_skipped', details.partial.invalid_location_rows_skipped)
    symbolDetailsField(partialFields, 'symbol-details-partial-locations-returned', 'partial.locations_returned', details.partial.locations_returned)
    symbolDetailsField(partialFields, 'symbol-details-partial-has-more-location-rows', 'partial.has_more_location_rows', details.partial.has_more_location_rows)
    partialSection.appendChild(partialFields)
    const explanation =
      details.partial.reason === 'location_limit'
        ? 'location_limit: bounded at location_limit with at least one more raw location row observed; the tail total is unknown.'
        : details.partial.reason === 'output_byte_budget'
          ? 'output_byte_budget: the next whole valid location would exceed max_output_bytes and was omitted whole, never truncated.'
          : details.partial.reason === 'source_read_budget'
            ? 'source_read_budget: the next pinned file line-start index would exceed max_source_read_bytes; the list is partial and bounded.'
            : 'invalid_location_rows: the inspected window completed with invalid/unreadable location rows skipped; returned rows are incomplete.'
    partialSection.appendChild(el('div', 'symbol-details-partial-explanation', explanation))
  }
  content.appendChild(partialSection)

  const workSection = el('section', 'symbol-details-work')
  workSection.appendChild(el('div', 'symbol-details-work-heading', 'work (measured bounded counters)'))
  const workDl = el('dl', 'symbol-details-work-fields')
  symbolDetailsField(workDl, 'symbol-details-work-algorithm', 'work.algorithm', details.work.algorithm)
  symbolDetailsField(workDl, 'symbol-details-work-symbol-rows-accessed', 'work.symbol_rows_accessed', details.work.symbol_rows_accessed)
  symbolDetailsField(workDl, 'symbol-details-work-location-rows-accessed', 'work.location_rows_accessed (accessed)', details.work.location_rows_accessed)
  symbolDetailsField(workDl, 'symbol-details-work-candidate-rows-read', 'work.candidate_rows_read', details.work.candidate_rows_read)
  symbolDetailsField(workDl, 'symbol-details-work-invalid-location-rows-skipped', 'work.invalid_location_rows_skipped', details.work.invalid_location_rows_skipped)
  symbolDetailsField(workDl, 'symbol-details-work-locations-returned', 'work.locations_returned', details.work.locations_returned)
  symbolDetailsField(workDl, 'symbol-details-work-has-more-location-rows', 'work.has_more_location_rows', details.work.has_more_location_rows)
  symbolDetailsField(workDl, 'symbol-details-work-line-indexes-built', 'work.line_indexes_built', details.work.line_indexes_built)
  symbolDetailsField(workDl, 'symbol-details-work-line-index-bytes-scanned', 'work.line_index_bytes_scanned', details.work.line_index_bytes_scanned)
  symbolDetailsField(workDl, 'symbol-details-work-sqlite-vm-steps', 'work.sqlite_vm_steps', details.work.sqlite_vm_steps)
  symbolDetailsField(workDl, 'symbol-details-output-bytes', 'output_bytes (compact core JSON UTF-8 bytes; not HTTP body bytes)', details.output_bytes)
  workSection.appendChild(workDl)
  content.appendChild(workSection)

  const optionsSection = el('section', 'symbol-details-options')
  optionsSection.appendChild(el('div', 'symbol-details-options-heading', 'Effective bounded options'))
  const optionsDl = el('dl', 'symbol-details-options-fields')
  symbolDetailsField(optionsDl, 'symbol-details-location-limit', 'location_limit', details.location_limit)
  symbolDetailsField(optionsDl, 'symbol-details-max-output-bytes', 'max_output_bytes', details.max_output_bytes)
  symbolDetailsField(optionsDl, 'symbol-details-max-source-read-bytes', 'max_source_read_bytes', details.max_source_read_bytes)
  optionsSection.appendChild(optionsDl)
  content.appendChild(optionsSection)

  body.replaceChildren(content)
}

function renderSymbolDetailsError(
  panel: HTMLElement,
  body: HTMLElement,
  error: unknown,
  entry: SymbolCandidateIdentity,
  res: SymbolCandidateResponse,
  panelState: 'error' | 'unavailable' = 'error',
) {
  panel.dataset.state = panelState
  const status =
    error instanceof SnapshotError
      ? 409
      : error instanceof ApiError
        ? error.status
        : 0
  const code =
    error instanceof SnapshotError
      ? error.code || 'snapshot_mismatch'
      : error instanceof ApiError
        ? error.code || 'http_error'
        : 'network_error'
  const message = error instanceof Error ? error.message : String(error)
  const box = el(
    'div',
    `symbol-details-error ${panelState === 'unavailable' ? 'symbol-details-unavailable' : ''}`,
  )
  box.setAttribute('role', 'alert')
  box.dataset.httpStatus = String(status)
  box.dataset.errorCode = code
  box.dataset.snapshotId = res.snapshot_id
  box.dataset.symbolId = String(entry.symbol_id)
  if (panelState === 'unavailable') {
    box.textContent =
      'Symbol details are unavailable on this server: capabilities.endpoints does not advertise GET /api/v1/symbols/details. No request was sent, no capability was guessed, and no fallback symbol or current-snapshot lookup was performed.'
  } else if (status === 409) {
    box.classList.add('symbol-details-snapshot-mismatch')
    box.textContent =
      `Snapshot mismatch (409 ${code}): ${message}. ` +
      `No fallback to the current snapshot was performed (requested pin ${res.snapshot_id}). The candidate list is preserved.`
  } else if (status === 404 && code === 'not_found') {
    box.classList.add('symbol-details-not-found')
    box.textContent =
      `Symbol not found (404 ${code}): ${message}. ` +
      `The handle is unknown in snapshot ${res.snapshot_id}; the candidate list is preserved and no name or current-snapshot fallback was performed.`
  } else if (code === 'invalid_symbol_id') {
    box.classList.add('symbol-details-invalid-symbol-id')
    box.textContent =
      `Symbol details unavailable (400 ${code}): ${message}. ` +
      'No request was sent and no rounded or synthetic handle was rendered.'
  } else if (code === 'symbol_details_response_mismatch') {
    box.classList.add('symbol-details-response-mismatch')
    box.textContent =
      `Symbol details response rejected (502 ${code}): ${message}. ` +
      'Nothing was rendered as success; no fallback to another symbol or snapshot was performed.'
  } else {
    box.classList.add('symbol-details-typed-error')
    box.textContent =
      `Symbol details failed (${status || 'network'} ${code}): ${message}. ` +
      (status === 503
        ? 'The server is temporarily busy; this is not an unknown-symbol or empty-location result.'
        : 'Typed backend failure; the candidate list is preserved and no fallback was performed.')
  }
  body.replaceChildren(box)
}

function invalidateSymbolDetailsPanel() {
  symbolDetailsRequestSeq += 1
  activeSymbolDetailsRequest = null
  const state = currentSymbolDetailsPanel
  currentSymbolDetailsPanel = null
  if (!state) return
  if (state.button.isConnected) {
    state.button.removeAttribute('aria-busy')
    state.button.setAttribute('aria-expanded', 'false')
    state.button.removeAttribute('aria-controls')
  }
  state.panel.remove()
}

function closeSymbolDetailsPanel(panel?: HTMLElement) {
  const state = currentSymbolDetailsPanel
  if (!state) return
  if (panel && state.panel !== panel) return
  const restoreFocus = state.panel.contains(document.activeElement)
  const trigger = state.button
  invalidateSymbolDetailsPanel()
  if (restoreFocus && trigger.isConnected) trigger.focus()
}

function createSymbolDetailsPanel(
  entry: SymbolCandidateIdentity,
  res: SymbolCandidateResponse,
  button: HTMLButtonElement,
): { panel: HTMLElement; body: HTMLElement; close: HTMLButtonElement } {
  const panel = el('section', 'symbol-details-panel')
  panel.id = 'symbol-details-panel'
  panel.tabIndex = -1
  panel.setAttribute('role', 'region')
  panel.setAttribute('aria-label', `Symbol details for ${entry.name}`)
  panel.dataset.snapshotId = res.snapshot_id
  panel.dataset.symbolId = String(entry.symbol_id)
  panel.dataset.state = 'loading'
  const header = el('div', 'symbol-details-header')
  header.appendChild(
    el('strong', 'symbol-details-title', `Symbol details: ${entry.name}`),
  )
  const close = el('button', 'symbol-details-close', 'Close details')
  close.type = 'button'
  close.setAttribute('aria-label', `Close symbol details for ${entry.name}`)
  header.appendChild(close)
  const body = el('div', 'symbol-details-body')
  panel.append(header, body)
  resultsEl.appendChild(panel)
  button.setAttribute('aria-expanded', 'true')
  button.setAttribute('aria-controls', panel.id)
  currentSymbolDetailsPanel = {
    panel,
    button,
    snapshotId: res.snapshot_id,
    symbolId: entry.symbol_id,
    state: 'loading',
  }
  close.onclick = () => closeSymbolDetailsPanel(panel)
  close.focus({ preventScroll: true })
  return { panel, body, close }
}

function symbolCandidateLocateLabel(
  entry: SymbolCandidateIdentity,
  res: SymbolCandidateResponse,
): string {
  if (!Number.isSafeInteger(entry.symbol_id) || entry.symbol_id <= 0) {
    return `Candidate ${entry.name} (${entry.kind}, lang ${entry.lang || 'none'}, ${entry.scheme}, container ${entry.container ?? 'none'}) in snapshot ${res.snapshot_id}: symbol id is not an exactly representable positive safe integer; locating and details are unavailable without rounding`
  }
  return `Locate ${entry.name} (${entry.kind}, lang ${entry.lang || 'none'}, ${entry.scheme}, container ${entry.container ?? 'none'}, symbol ${entry.symbol_id}) in snapshot ${res.snapshot_id}`
}

function createSymbolDetailsButton(
  entry: SymbolCandidateIdentity,
  res: SymbolCandidateResponse,
  row: HTMLButtonElement,
  current: () => boolean,
  gridRow: number,
): HTMLButtonElement {
  const button = el('button', 'symbol-details-open', 'Details')
  button.type = 'button'
  button.dataset.symbolId = String(entry.symbol_id)
  button.dataset.snapshotId = res.snapshot_id
  button.dataset.name = entry.name
  button.dataset.resultBatch = String(resultBatch)
  button.style.gridRow = String(gridRow)
  button.style.gridColumn = '2'
  button.setAttribute('aria-expanded', 'false')
  const exactHandle =
    Number.isSafeInteger(entry.symbol_id) && entry.symbol_id > 0
  if (!exactHandle) {
    button.dataset.unrepresentable = 'true'
    button.setAttribute(
      'aria-label',
      `Details unavailable for ${entry.name} in snapshot ${res.snapshot_id}: symbol id is not an exactly representable positive safe integer`,
    )
  } else {
    button.setAttribute(
      'aria-label',
      `Show symbol details for ${entry.name} (${entry.kind}, lang ${entry.lang || 'none'}, ${entry.scheme}, container ${entry.container ?? 'none'}, symbol ${entry.symbol_id}) in snapshot ${res.snapshot_id}`,
    )
  }
  button.onclick = () => {
    void openSymbolDetails(entry, res, row, button, current)
  }
  return button
}

async function openSymbolDetails(
  entry: SymbolCandidateIdentity,
  res: SymbolCandidateResponse,
  row: HTMLButtonElement,
  button: HTMLButtonElement,
  current: () => boolean,
) {
  const pin = res.snapshot_id
  const symbolId = entry.symbol_id
  if (
    !current() ||
    !button.isConnected ||
    !resultsEl.contains(button) ||
    resultsEl.hidden ||
    button.dataset.resultBatch !== String(resultBatch) ||
    !isCurrentResultRow(row) ||
    row.dataset.resultBatch !== String(resultBatch)
  ) {
    return
  }
  const pending = activeSymbolDetailsRequest
  if (
    pending &&
    pending.seq === symbolDetailsRequestSeq &&
    pending.snapshotId === pin &&
    pending.symbolId === symbolId &&
    pending.button === button &&
    pending.row === row
  ) {
    return
  }
  const existing = currentSymbolDetailsPanel
  if (
    existing &&
    existing.panel.isConnected &&
    existing.panel.parentElement === resultsEl &&
    existing.button === button &&
    existing.snapshotId === pin &&
    existing.symbolId === symbolId &&
    (existing.state === 'loading' || existing.state === 'loaded')
  ) {
    existing.panel.querySelector<HTMLButtonElement>('.symbol-details-close')?.focus({ preventScroll: true })
    return
  }
  invalidateSymbolDetailsPanel()
  const { panel, body } = createSymbolDetailsPanel(entry, res, button)
  if (!Number.isSafeInteger(symbolId) || symbolId <= 0) {
    const error = new ApiError(
      'candidate symbol id is not a positive safe integer and cannot be requested without rounding',
      400,
      'invalid_symbol_id',
    )
    renderSymbolDetailsError(panel, body, error, entry, res)
    currentSymbolDetailsPanel = { panel, button, snapshotId: pin, symbolId, state: 'error' }
    return
  }
  if (!symbolDetailsCapability) {
    renderSymbolDetailsError(
      panel,
      body,
      new ApiError('capability unavailable', 0, 'symbol_details_unavailable'),
      entry,
      res,
      'unavailable',
    )
    currentSymbolDetailsPanel = { panel, button, snapshotId: pin, symbolId, state: 'unavailable' }
    return
  }
  if (
    !snapshotId ||
    snapshotId !== pin ||
    !viewPinnedSnapshotMatchesLoaded() ||
    effectiveViewPinnedSnapshot() !== pin ||
    snapshotErrorShown
  ) {
    const error = new SnapshotError(
      'fixed snapshot is unavailable or does not match the selected candidate',
    )
    renderSymbolDetailsError(panel, body, error, entry, res)
    currentSymbolDetailsPanel = { panel, button, snapshotId: pin, symbolId, state: 'error' }
    return
  }
  const loading = el(
    'div',
    'symbol-details-loading loading',
    `Loading details for ${entry.name} (symbol ${symbolId}) in snapshot ${pin}…`,
  )
  loading.setAttribute('role', 'status')
  loading.dataset.snapshotId = pin
  loading.dataset.symbolId = String(symbolId)
  body.replaceChildren(loading)
  const req = {
    seq: ++symbolDetailsRequestSeq,
    snapshotId: pin,
    symbolId,
    button,
    row,
    panel,
  }
  activeSymbolDetailsRequest = req
  button.setAttribute('aria-busy', 'true')
  const isCurrent = () =>
    req.seq === symbolDetailsRequestSeq &&
    activeSymbolDetailsRequest === req &&
    currentSymbolDetailsPanel?.panel === panel &&
    panel.isConnected &&
    panel.parentElement === resultsEl &&
    !resultsEl.hidden &&
    button.isConnected &&
    resultsEl.contains(button) &&
    !snapshotErrorShown &&
    current()
  try {
    const raw = await api<unknown>(
      `/api/v1/symbols/details?snapshot_id=${qs(pin)}&symbol_id=${String(symbolId)}`,
      { expectedSnapshot: pin },
    )
    if (!isCurrent()) return
    const details = validateSymbolDetailsResponse(raw, pin, symbolId)
    if (
      details.name !== entry.name ||
      details.scheme !== entry.scheme ||
      details.kind !== entry.kind ||
      details.lang !== entry.lang ||
      details.container !== entry.container
    ) {
      throw new ApiError(
        'symbol details metadata identity does not match the selected candidate',
        502,
        'symbol_details_response_mismatch',
      )
    }
    if (!isCurrent()) return
    renderSymbolDetailsSuccess(panel, body, details)
    currentSymbolDetailsPanel = { panel, button, snapshotId: pin, symbolId, state: 'loaded' }
  } catch (e) {
    if (!isCurrent()) return
    renderSymbolDetailsError(panel, body, e, entry, res)
    currentSymbolDetailsPanel = { panel, button, snapshotId: pin, symbolId, state: 'error' }
  } finally {
    if (activeSymbolDetailsRequest === req) {
      activeSymbolDetailsRequest = null
      if (button.isConnected) button.removeAttribute('aria-busy')
    }
  }
}

function clearSymbolLocationMessagesIn(container: HTMLElement) {
  for (const node of Array.from(
    container.querySelectorAll('.symbol-location-message'),
  )) {
    node.remove()
  }
}

function clearSymbolLocationMessage() {
  clearSymbolLocationMessagesIn(resultsEl)
}

/** Cancel a symbol-prefix first-page request still showing its Searching…
 * placeholder when leaving the mode (including empty-draft switches that do
 * not call runSearch). A fresh explicit submit is required to revive it. */
function cancelPendingSymbolPrefixFirstPage() {
  const pending = activeSymbolPrefixFirstPage
  if (!pending) return
  activeSymbolPrefixFirstPage = null
  if (pending.placeholder.parentElement !== resultsEl) return
  const inactive = el(
    'div',
    'path-prefix-inactive symbol-prefix-inactive',
    'This Symbol name prefix search is no longer active. Submit a new Symbol name prefix search to continue.',
  )
  inactive.setAttribute('role', 'status')
  pending.placeholder.replaceWith(inactive)
}

/** Cancel a symbol-substring first-page request still showing its Searching…
 * placeholder when leaving the mode (including empty-draft switches that do
 * not call runSearch). A fresh explicit submit is required to revive it. */
function cancelPendingSymbolSubstringFirstPage() {
  const pending = activeSymbolSubstringFirstPage
  if (!pending) return
  activeSymbolSubstringFirstPage = null
  if (pending.placeholder.parentElement !== resultsEl) return
  const inactive = el(
    'div',
    'path-prefix-inactive symbol-substring-inactive',
    'This Symbol substring search is no longer active. Submit a new Symbol substring search to continue.',
  )
  inactive.setAttribute('role', 'status')
  pending.placeholder.replaceWith(inactive)
}

/** Invalidate any in-flight symbol-prefix/substring first-page or location
 * lookup and clear the transient location message without touching other
 * modes' committed views/requests, URL/history, stats or view/search/detail
 * epochs. */
function cleanupSymbolLocationRequest(
  request: NonNullable<typeof activeSymbolLocationRequest>,
) {
  request.loading?.remove()
  if (request.row.isConnected) {
    request.row.removeAttribute('aria-busy')
  }
}

function cancelPendingSymbolQualifiedFirstPage() {
  const pending = activeSymbolQualifiedFirstPage
  if (!pending) return
  activeSymbolQualifiedFirstPage = null
  if (pending.placeholder.parentElement !== resultsEl) return
  const inactive = el(
    'div',
    'path-prefix-inactive symbol-qualified-inactive',
    'This Qualified symbol search is no longer active. Submit a new Qualified symbol search to continue.',
  )
  inactive.setAttribute('role', 'status')
  pending.placeholder.replaceWith(inactive)
}

function invalidateSymbolQualifiedSearch() {
  cancelPendingSymbolQualifiedFirstPage()
  symbolQualifiedRequestSeq += 1
  activeSymbolQualifiedCandidates = null
}

/** Leaving Qualified with no submittable draft must not leave stale rendered
 * qualified result rows interactive (or keep the stale Qualified meta). Only
 * replace already-rendered qualified results with an explicit inactive prompt;
 * other modes' results are never touched and no search is re-run. */
function deactivateRenderedSymbolQualifiedResults() {
  const rendered = resultsEl.querySelector(
    '.symbol-qualified-hit, .symbol-qualified-truncated, .symbol-qualified-budget, .symbol-qualified-missing, .symbol-qualified-empty, .symbol-qualified-error',
  )
  if (!rendered) return
  const inactive = el(
    'div',
    'path-prefix-inactive symbol-qualified-inactive',
    'This Qualified symbol search is no longer active. Submit a new Qualified symbol search to continue.',
  )
  inactive.setAttribute('role', 'status')
  resultsEl.replaceChildren(inactive)
}

function invalidateSymbolPrefixLocation() {
  const pending = activeSymbolLocationRequest
  if (pending) {
    cleanupSymbolLocationRequest(pending)
    activeSymbolLocationRequest = null
  }
  cancelPendingSymbolPrefixFirstPage()
  cancelPendingSymbolSubstringFirstPage()
  invalidateSymbolQualifiedSearch()
  invalidateSymbolDetailsPanel()
  symbolLocationRequestSeq += 1
  activeSymbolPrefixCandidates = null
  activeSymbolSubstringCandidates = null
  activeSymbolQualifiedCandidates = null
  clearSymbolLocationMessage()
}

function renderSymbolPrefixResults(res: SymbolNamePrefixResponse) {
  searchShown = res.entries.length
  activeSymbolPrefixCandidates = {
    response: res,
    searchSeq: searchRequestSeq,
    epoch: viewEpoch,
    detail: detailEpoch,
    snapshotId,
  }
  // No next_offset/complete/Load more exists for #103 candidates. Render in
  // API order without merging same-name identities; selecting a candidate is
  // the only action that requests #105.
  searchMeta(
    `Symbol name prefix · ${res.entries.length} symbols` +
      `${res.truncated ? ` · truncated at ${res.limit}` : ''} · ${res.snapshot_id}`,
    false,
  )
  const source = activeSymbolPrefixCandidates
  const current = () =>
    activeSymbolPrefixCandidates === source &&
    source !== null &&
    source.response === res &&
    source.searchSeq === searchRequestSeq &&
    source.epoch === viewEpoch &&
    source.detail === detailEpoch &&
    source.snapshotId === res.snapshot_id &&
    searchMode === 'symbol-prefix' &&
    searchQuery === res.prefix &&
    snapshotId === res.snapshot_id &&
    viewPinnedSnapshotMatchesLoaded() &&
    !resultsEl.hidden &&
    !snapshotErrorShown
  if (res.entries.length > 0) {
    const grid = el('div', 'symbol-candidate-grid')
    const rows: HTMLButtonElement[] = []
    res.entries.forEach((entry, index) => {
      const row = el('button', 'hit symbol-prefix-hit')
      row.type = 'button'
      row.style.gridRow = String(index + 1)
      row.style.gridColumn = '1'
      row.dataset.symbolId = String(entry.symbol_id)
      row.dataset.snapshotId = res.snapshot_id
      row.dataset.name = entry.name
      row.dataset.scheme = entry.scheme
      row.dataset.kind = entry.kind
      row.dataset.lang = entry.lang
      row.dataset.container = entry.container ?? ''
      row.append(
        el('span', 'ln', entry.kind),
        el(
          'span',
          'tx',
          `${entry.name} · lang ${entry.lang || '—'} · ${entry.scheme} · container ${entry.container ?? '—'}`,
        ),
      )
      registerResultRow(
        row,
        symbolCandidateLocateLabel(entry, res),
        (intent) =>
          selectSymbolPrefixCandidate(entry, res, row, intent),
      )
      rows.push(row)
      grid.appendChild(row)
    })
    res.entries.forEach((entry, index) => {
      grid.appendChild(
        createSymbolDetailsButton(entry, res, rows[index], current, index + 1),
      )
    })
    resultsEl.appendChild(grid)
  }
  if (res.truncated) {
    const notice = el(
      'div',
      'basename-truncated symbol-prefix-truncated',
      `Truncated: showing the first ${res.limit} symbol name matches. More symbols share this name prefix; this mode has no Load more or pagination.`,
    )
    notice.setAttribute('role', 'status')
    resultsEl.appendChild(notice)
  }
  if (res.entries.length === 0) {
    resultsEl.appendChild(
      el(
        'div',
        'loading symbol-prefix-empty',
        'No symbols with this name prefix.',
      ),
    )
  }
}

function renderSymbolSubstringResults(res: SymbolNameSubstringResponse) {
  searchShown = res.entries.length
  activeSymbolSubstringCandidates = {
    response: res,
    searchSeq: searchRequestSeq,
    epoch: viewEpoch,
    detail: detailEpoch,
    snapshotId,
  }
  const outcomeSuffix =
    res.outcome === 'truncated'
      ? ` · truncated at ${res.limit}`
      : res.outcome === 'budget_exhausted'
        ? ' · scan budget exhausted'
        : ''
  searchMeta(
    `Symbol substring · ${res.entries.length} symbols${outcomeSuffix} · ${res.snapshot_id}`,
    false,
  )
  const source = activeSymbolSubstringCandidates
  const current = () =>
    activeSymbolSubstringCandidates === source &&
    source !== null &&
    source.response === res &&
    source.searchSeq === searchRequestSeq &&
    source.epoch === viewEpoch &&
    source.detail === detailEpoch &&
    source.snapshotId === res.snapshot_id &&
    searchMode === 'symbol-substring' &&
    searchQuery === res.substring &&
    snapshotId === res.snapshot_id &&
    viewPinnedSnapshotMatchesLoaded() &&
    !resultsEl.hidden &&
    !snapshotErrorShown
  if (res.entries.length > 0) {
    const grid = el('div', 'symbol-candidate-grid')
    const rows: HTMLButtonElement[] = []
    res.entries.forEach((entry, index) => {
      const row = el('button', 'hit symbol-substring-hit')
      row.type = 'button'
      row.style.gridRow = String(index + 1)
      row.style.gridColumn = '1'
      row.dataset.symbolId = String(entry.symbol_id)
      row.dataset.snapshotId = res.snapshot_id
      row.dataset.name = entry.name
      row.dataset.scheme = entry.scheme
      row.dataset.kind = entry.kind
      row.dataset.lang = entry.lang
      row.dataset.container = entry.container ?? ''
      row.append(
        el('span', 'ln', entry.kind),
        el(
          'span',
          'tx',
          `${entry.name} · lang ${entry.lang || '—'} · ${entry.scheme} · container ${entry.container ?? '—'}`,
        ),
      )
      registerResultRow(
        row,
        symbolCandidateLocateLabel(entry, res),
        (intent) =>
          selectSymbolSubstringCandidate(entry, res, row, intent),
      )
      rows.push(row)
      grid.appendChild(row)
    })
    res.entries.forEach((entry, index) => {
      grid.appendChild(
        createSymbolDetailsButton(entry, res, rows[index], current, index + 1),
      )
    })
    resultsEl.appendChild(grid)
  }
  if (res.outcome === 'truncated') {
    const notice = el(
      'div',
      'basename-truncated symbol-substring-truncated',
      `Truncated: showing the first ${res.limit} symbol name matches. More symbols match this name substring; this mode has no Load more or pagination.`,
    )
    notice.setAttribute('role', 'status')
    resultsEl.appendChild(notice)
  } else if (res.outcome === 'budget_exhausted') {
    // Explicit partial state: even with zero entries this is NOT "no such
    // symbol". Keep any entries already shown and make no false completeness
    // or pagination promise.
    const notice = el(
      'div',
      'basename-truncated symbol-substring-budget',
      'Scan budget exhausted: more matches may still exist. This is a partial result, not a no-match answer; no automatic rescan, no Load more, and no pagination was performed, and this mode does not claim full-index coverage.',
    )
    notice.setAttribute('role', 'status')
    resultsEl.appendChild(notice)
  } else if (res.entries.length === 0) {
    // Only `complete` with zero entries is a genuine no-match answer.
    resultsEl.appendChild(
      el(
        'div',
        'loading symbol-substring-empty',
        'No symbols match this name substring.',
      ),
    )
  }
}

function renderSymbolQualifiedResults(res: SymbolNameQualifiedResponse) {
  searchShown = res.entries.length
  activeSymbolQualifiedCandidates = {
    response: res,
    token: symbolQualifiedRequestSeq,
    snapshotId: res.snapshot_id,
    container: res.container,
    name: res.name,
  }
  const outcomeSuffix =
    res.outcome === 'truncated'
      ? ` · truncated at ${res.limit}`
      : res.outcome === 'budget_exhausted'
        ? ' · scan budget exhausted · after 4096 unknown'
        : res.outcome === 'missing_qualification_metadata'
          ? ' · missing qualification metadata'
          : ''
  searchMeta(
    `Qualified symbol · ${res.entries.length} symbols${outcomeSuffix} · ${res.snapshot_id}`,
    false,
  )
  const source = activeSymbolQualifiedCandidates
  const current = () =>
    activeSymbolQualifiedCandidates === source &&
    source !== null &&
    source.response === res &&
    source.token === symbolQualifiedRequestSeq &&
    source.snapshotId === res.snapshot_id &&
    source.container === res.container &&
    source.name === res.name &&
    searchMode === 'symbol-qualified' &&
    searchQuery === res.name &&
    searchContainer === res.container &&
    snapshotId === res.snapshot_id &&
    viewPinnedSnapshotMatchesLoaded() &&
    !resultsEl.hidden &&
    !snapshotErrorShown
  if (res.entries.length > 0) {
    const grid = el('div', 'symbol-candidate-grid')
    const rows: HTMLButtonElement[] = []
    res.entries.forEach((entry, index) => {
      const row = el('button', 'hit symbol-qualified-hit')
      row.type = 'button'
      row.style.gridRow = String(index + 1)
      row.style.gridColumn = '1'
      row.dataset.symbolId = String(entry.symbol_id)
      row.dataset.snapshotId = res.snapshot_id
      row.dataset.name = entry.name
      row.dataset.scheme = entry.scheme
      row.dataset.kind = entry.kind
      row.dataset.lang = entry.lang
      row.dataset.container = entry.container ?? ''
      row.append(
        el('span', 'ln', entry.kind),
        el(
          'span',
          'tx',
          `${entry.name} · lang ${entry.lang || '—'} · ${entry.scheme} · container ${entry.container ?? '—'}`,
        ),
      )
      registerResultRow(
        row,
        symbolCandidateLocateLabel(entry, res),
        (intent) => selectSymbolQualifiedCandidate(entry, res, row, intent),
      )
      rows.push(row)
      grid.appendChild(row)
    })
    res.entries.forEach((entry, index) => {
      grid.appendChild(
        createSymbolDetailsButton(entry, res, rows[index], current, index + 1),
      )
    })
    resultsEl.appendChild(grid)
  }
  if (res.outcome === 'truncated') {
    const notice = el(
      'div',
      'basename-truncated symbol-qualified-truncated',
      `Truncated: showing the first ${res.limit} exact container and name symbol matches. More symbol identities match this container and name; this mode has no Load more or pagination.`,
    )
    notice.setAttribute('role', 'status')
    resultsEl.appendChild(notice)
  } else if (res.outcome === 'budget_exhausted') {
    const notice = el(
      'div',
      'basename-truncated symbol-qualified-budget',
      'Scan budget exhausted after 4096 same-name symbol rows: matches after 4096 are unknown and more may still exist. This is a partial result, not a no-match answer; no automatic rescan, no Load more, and no pagination was performed, and this mode does not claim full-index coverage.',
    )
    notice.setAttribute('role', 'status')
    resultsEl.appendChild(notice)
  } else if (res.outcome === 'missing_qualification_metadata') {
    const notice = el(
      'div',
      'basename-truncated symbol-qualified-missing',
      'Qualification metadata missing: some same-name symbols have no stored container metadata (NULL/empty or unsupported language/source) and cannot be matched by this qualified query. This is not a complete no-match answer; no name-only fallback was performed.',
    )
    notice.setAttribute('role', 'status')
    resultsEl.appendChild(notice)
  } else if (res.entries.length === 0) {
    resultsEl.appendChild(
      el('div', 'loading symbol-qualified-empty', 'No symbols match this container and name.'),
    )
  }
}

function renderSymbolLocationNoReadable(
  entry: SymbolCandidateIdentity,
  res: SymbolCandidateResponse,
  symbolId: number,
  target: HTMLElement = resultsEl,
) {
  clearSymbolLocationMessagesIn(target)
  const suggestionClass =
    target !== resultsEl
      ? ' symbol-prefix-suggestion-status symbol-prefix-suggestion-no-readable'
      : ''
  const box = el(
    'div',
    `symbol-location-message symbol-location-no-readable${suggestionClass}`,
  )
  box.setAttribute('role', 'status')
  box.dataset.locationStatus = 'no_readable_location'
  box.dataset.snapshotId = res.snapshot_id
  box.dataset.symbolId = String(symbolId)
  box.textContent =
    `No readable location for ${entry.name} (${entry.kind}, lang ${entry.lang || 'none'}, ${entry.scheme}, container ${entry.container ?? 'none'}, symbol ${symbolId}) in snapshot ${res.snapshot_id}. ` +
    'The symbol identity exists but this snapshot has no readable source location for it. The candidate list is preserved; choose another candidate or submit a new search. No fallback to the current snapshot, old symbol search, or same-name matching was performed.'
  target.appendChild(box)
}

function renderSymbolLocationError(
  error: unknown,
  entry: SymbolCandidateIdentity,
  res: SymbolCandidateResponse,
  symbolId: number,
  stage: 'location' | 'file' = 'location',
  target: HTMLElement = resultsEl,
) {
  clearSymbolLocationMessagesIn(target)
  const status =
    error instanceof SnapshotError
      ? 409
      : error instanceof ApiError
        ? error.status
        : 0
  const code =
    error instanceof SnapshotError
      ? error.code || 'snapshot_mismatch'
      : error instanceof ApiError
        ? error.code || 'http_error'
        : 'network_error'
  const message = error instanceof Error ? error.message : String(error)
  const kindClass =
    status === 404
      ? 'symbol-location-not-found'
      : status === 409
        ? 'symbol-location-snapshot-mismatch'
        : 'symbol-location-failed'
  const stageClass =
    stage === 'file' ? ' symbol-location-file-error' : ''
  const suggestionClass =
    target !== resultsEl ? ' symbol-prefix-suggestion-status' : ''
  const box = el(
    'div',
    `symbol-location-message symbol-location-error ${kindClass}${stageClass}${suggestionClass}`,
  )
  box.setAttribute('role', 'alert')
  box.dataset.locationStatus = 'error'
  box.dataset.failureStage = stage
  box.dataset.httpStatus = String(status)
  box.dataset.errorCode = code
  box.dataset.snapshotId = res.snapshot_id
  box.dataset.symbolId = String(symbolId)
  box.dataset.symbolName = entry.name
  if (status === 409) {
    box.textContent =
      `Snapshot mismatch (409 ${code}): ${message}. ` +
      `No fallback to the current snapshot was performed (requested pin ${res.snapshot_id}). The candidate list is preserved.`
  } else if (stage === 'file') {
    box.textContent =
      `Symbol file open failed (${status || 'network'} ${code}): ${message}. ` +
      'The candidate list is preserved; retry or choose another candidate. No fallback to the current snapshot, old symbol search, or same-name matching was performed.'
  } else if (status === 404) {
    box.textContent =
      `Symbol location not found (404 ${code}): ${message}. ` +
      'The candidate list is preserved; no fallback to the current snapshot, old symbol search, or same-name matching was performed.'
  } else {
    box.textContent =
      `Symbol location failed (${status || 'network'} ${code}): ${message}. ` +
      'The candidate list is preserved; no fallback to the current snapshot, old symbol search, or same-name matching was performed.'
  }
  target.appendChild(box)
}

async function selectSymbolPrefixCandidate(
  entry: SymbolNamePrefixEntry,
  res: SymbolNamePrefixResponse,
  row: HTMLButtonElement,
  intent: KeyboardOpenIntent | null,
) {
  const pin = res.snapshot_id
  const source = activeSymbolPrefixCandidates
  if (!source || source.response !== res) return
  if (
    !row.isConnected ||
    !resultsEl.contains(row) ||
    resultsEl.hidden ||
    !isCurrentResultRow(row)
  ) {
    return
  }
  const epoch = viewEpoch
  const detail = detailEpoch
  const searchSeq = searchRequestSeq
  if (
    searchMode !== 'symbol-prefix' ||
    searchQuery !== res.prefix ||
    snapshotId !== pin ||
    !viewPinnedSnapshotMatchesLoaded() ||
    source.epoch !== epoch ||
    source.detail !== detail ||
    source.searchSeq !== searchSeq ||
    source.snapshotId !== pin
  ) {
    return
  }
  await runSymbolLocationSelection(
    entry,
    res,
    row,
    intent,
    'results',
    () =>
      activeSymbolPrefixCandidates === source &&
      source.response === res &&
      epoch === viewEpoch &&
      detail === detailEpoch &&
      searchSeq === searchRequestSeq &&
      searchMode === 'symbol-prefix' &&
      searchQuery === res.prefix &&
      snapshotId === pin &&
      viewPinnedSnapshotMatchesLoaded() &&
      !resultsEl.hidden &&
      isCurrentResultRow(row) &&
      row.dataset.resultBatch === String(resultBatch),
    resultsEl,
  )
}

async function selectSymbolSubstringCandidate(
  entry: SymbolNameSubstringEntry,
  res: SymbolNameSubstringResponse,
  row: HTMLButtonElement,
  intent: KeyboardOpenIntent | null,
) {
  const pin = res.snapshot_id
  const source = activeSymbolSubstringCandidates
  if (!source || source.response !== res) return
  if (
    !row.isConnected ||
    !resultsEl.contains(row) ||
    resultsEl.hidden ||
    !isCurrentResultRow(row)
  ) {
    return
  }
  const epoch = viewEpoch
  const detail = detailEpoch
  const searchSeq = searchRequestSeq
  if (
    searchMode !== 'symbol-substring' ||
    searchQuery !== res.substring ||
    snapshotId !== pin ||
    !viewPinnedSnapshotMatchesLoaded() ||
    source.epoch !== epoch ||
    source.detail !== detail ||
    source.searchSeq !== searchSeq ||
    source.snapshotId !== pin
  ) {
    return
  }
  await runSymbolLocationSelection(
    entry,
    res,
    row,
    intent,
    'results',
    () =>
      activeSymbolSubstringCandidates === source &&
      source.response === res &&
      epoch === viewEpoch &&
      detail === detailEpoch &&
      searchSeq === searchRequestSeq &&
      searchMode === 'symbol-substring' &&
      searchQuery === res.substring &&
      snapshotId === pin &&
      viewPinnedSnapshotMatchesLoaded() &&
      !resultsEl.hidden &&
      isCurrentResultRow(row) &&
      row.dataset.resultBatch === String(resultBatch),
    resultsEl,
  )
}

async function selectSymbolQualifiedCandidate(
  entry: SymbolNameQualifiedEntry,
  res: SymbolNameQualifiedResponse,
  row: HTMLButtonElement,
  intent: KeyboardOpenIntent | null,
) {
  const pin = res.snapshot_id
  const source = activeSymbolQualifiedCandidates
  if (!source || source.response !== res) return
  if (!row.isConnected || !resultsEl.contains(row) || resultsEl.hidden || !isCurrentResultRow(row)) return
  const current = () =>
    activeSymbolQualifiedCandidates === source &&
    source.response === res &&
    source.token === symbolQualifiedRequestSeq &&
    searchMode === 'symbol-qualified' &&
    searchQuery === res.name &&
    searchContainer === res.container &&
    snapshotId === pin &&
    viewPinnedSnapshotMatchesLoaded() &&
    !resultsEl.hidden &&
    isCurrentResultRow(row) &&
    row.dataset.resultBatch === String(resultBatch)
  if (!current()) return
  await runSymbolLocationSelection(entry, res, row, intent, 'results', current, resultsEl)
}

async function runSymbolLocationSelection(
  entry: SymbolCandidateIdentity,
  res: SymbolCandidateResponse,
  row: HTMLButtonElement,
  intent: KeyboardOpenIntent | null,
  sourceKind: 'results' | 'suggestion',
  baseCurrent: () => boolean,
  messageTarget: HTMLElement,
) {
  const pin = res.snapshot_id
  const symbolId = entry.symbol_id
  if (!baseCurrent()) return
  if (!Number.isSafeInteger(symbolId) || symbolId <= 0) {
    renderSymbolLocationError(
      new ApiError('candidate symbol id is missing or invalid', 400, 'invalid_symbol_id'),
      entry,
      res,
      symbolId,
      'location',
      messageTarget,
    )
    return
  }
  // Repeated activation of the same still-in-flight selection does not issue
  // a duplicate #105 request. A different candidate or a later retry does.
  const pending = activeSymbolLocationRequest
  if (
    pending &&
    pending.seq === symbolLocationRequestSeq &&
    pending.kind === sourceKind &&
    pending.snapshotId === pin &&
    pending.symbolId === symbolId &&
    pending.row === row
  ) {
    return
  }
  const seq = ++symbolLocationRequestSeq
  // Taking over a pending selection from either entry point (manual result
  // row or suggestion row) must release the previous request instance's own
  // loading node and row busy state, since each entry has a different
  // messageTarget container.
  const previous = activeSymbolLocationRequest
  if (previous) cleanupSymbolLocationRequest(previous)
  const request = {
    seq,
    kind: sourceKind,
    snapshotId: pin,
    symbolId,
    row,
    loading: null as HTMLElement | null,
  }
  activeSymbolLocationRequest = request
  clearSymbolLocationMessagesIn(messageTarget)
  row.setAttribute('aria-busy', 'true')
  const isSuggestion = sourceKind === 'suggestion'
  const loading = el(
    'div',
    isSuggestion
      ? 'symbol-location-message symbol-location-loading loading symbol-prefix-suggestion-status symbol-prefix-suggestion-loading'
      : 'symbol-location-message symbol-location-loading loading',
    `Locating ${entry.name} in snapshot ${pin}…`,
  )
  loading.setAttribute('role', 'status')
  loading.dataset.snapshotId = pin
  loading.dataset.symbolId = String(symbolId)
  if (isSuggestion) loading.dataset.suggestionStatus = 'loading'
  request.loading = loading
  messageTarget.appendChild(loading)
  const isCurrent = () =>
    seq === symbolLocationRequestSeq &&
    activeSymbolLocationRequest === request &&
    baseCurrent() &&
    !messageTarget.hidden &&
    row.isConnected &&
    messageTarget.contains(row)
  try {
    // Exactly the candidate's original snapshot_id + decimal symbol_id.
    const locationRes = await api<SymbolLocationResponse>(
      `/api/v1/symbols/location?snapshot_id=${qs(pin)}&symbol_id=${String(symbolId)}`,
      { expectedSnapshot: pin },
    )
    if (!isCurrent()) return
    if (
      locationRes.symbol_id !== symbolId ||
      locationRes.snapshot_id !== pin ||
      locationRes.name !== entry.name ||
      locationRes.scheme !== entry.scheme ||
      locationRes.kind !== entry.kind ||
      locationRes.lang !== entry.lang ||
      locationRes.container !== entry.container
    ) {
      throw new ApiError(
        'symbol location response did not match the selected candidate',
        502,
        'symbol_location_mismatch',
      )
    }
    if (locationRes.status === 'no_readable_location') {
      renderSymbolLocationNoReadable(entry, res, symbolId, messageTarget)
      return
    }
    if (locationRes.status !== 'located' || !locationRes.location) {
      throw new ApiError(
        'symbol location response has an unsupported status or missing location',
        502,
        'symbol_location_invalid',
      )
    }
    const loc = locationRes.location
    if (
      typeof loc.path !== 'string' ||
      loc.path.length === 0 ||
      typeof loc.role !== 'string' ||
      loc.role.length === 0 ||
      !Number.isSafeInteger(loc.line) ||
      loc.line < 1
    ) {
      throw new ApiError(
        'symbol location response has invalid path/role/line fields',
        502,
        'symbol_location_invalid',
      )
    }
    const context: SymbolLocationContext = {
      snapshotId: pin,
      symbolId,
      name: entry.name,
      scheme: entry.scheme,
      kind: entry.kind,
      lang: entry.lang,
      container: entry.container,
      role: loc.role,
      line: loc.line,
      path: loc.path,
    }
    // Reuse the existing fixed-snapshot file view, opening the returned
    // 1-based line as the existing 0-based editor target. No char/UTF-16
    // conversion and no byte-column highlight are performed. This entry
    // defers view commit until the file fetch succeeds so a failed file read
    // keeps the candidate list/retry available; ordinary openFile behavior
    // is unchanged.
    const opened = await openFile(loc.path, loc.line - 1, undefined, {
      snapshot: pin,
      focusOnCommitted: intent,
      symbolLocation: context,
      deferViewCommit: true,
      isStillCurrent: isCurrent,
    })
    if (opened.status === 'failed') {
      if (!isCurrent()) return
      renderSymbolLocationError(
        opened.error,
        entry,
        res,
        symbolId,
        'file',
        messageTarget,
      )
      if (isSnapshotError(opened.error)) {
        showSnapshotError(opened.error, isSuggestion)
      }
    }
  } catch (e) {
    if (!isCurrent()) return
    renderSymbolLocationError(e, entry, res, symbolId, 'location', messageTarget)
    if (isSnapshotError(e)) showSnapshotError(e, isSuggestion)
  } finally {
    // Every request removes only the loading node it created. Its row busy is
    // cleared only while this exact request instance is still the active one,
    // so a late finally can never clear a newer request's busy state on the
    // same row (or touch a newer request's loading node).
    request.loading?.remove()
    if (activeSymbolLocationRequest === request) {
      activeSymbolLocationRequest = null
      if (row.isConnected) row.removeAttribute('aria-busy')
    }
  }
}

interface PathPrefixFirstPageRequest {
  requestId: number
  epoch: number
  query: string
  pin: string
  placeholder: HTMLDivElement
}

let activePathPrefixFirstPage: PathPrefixFirstPageRequest | null = null

interface PathPrefixSearchState {
  prefix: string
  /** Pin captured from the first-page response; every continuation uses it. */
  requestPin: string
  epoch: number
  searchSeq: number
  session: number
  nextCursor: string | null
  consumedCursors: Set<string>
  loading: boolean
  /** A 409 snapshot mismatch means this pin can no longer continue; keep the
   * rows/button focus but make zero further requests on the old pin. */
  pinUnavailable: boolean
  loadedFiles: number
  tailEl: HTMLDivElement
  moreButton: HTMLButtonElement | null
  endEl: HTMLDivElement | null
  errorEl: HTMLDivElement | null
}

let pathPrefixState: PathPrefixSearchState | null = null
let pathPrefixSessionSeq = 0
let pathPrefixRequestSeq = 0

/** Retire the visible Path prefix continuation controls when a view intent
 * invalidates the session, even when the caller keeps the old result DOM
 * (e.g. an empty-draft mode switch). The button never stays clickable-but-
 * silent, Loading… is removed, and focus moves to an explicit status when it
 * was on the removed button instead of falling to <body>. */
function retirePathPrefixView(state: PathPrefixSearchState) {
  state.loading = false
  if (state.tailEl.parentElement !== resultsEl) return
  const button = state.moreButton
  const buttonHadFocus =
    button !== null && document.activeElement === button
  if (state.errorEl) {
    state.errorEl.remove()
    state.errorEl = null
  }
  if (state.nextCursor !== null) {
    searchMeta(
      `Path prefix · ${state.loadedFiles} files · search inactive · ${state.requestPin}`,
      true,
    )
  }
  if (state.nextCursor !== null || buttonHadFocus) {
    const inactive = el(
      'div',
      'path-prefix-inactive',
      'This Path prefix result is no longer active for Load more. Submit a new Path prefix search to continue.',
    )
    inactive.setAttribute('role', 'status')
    inactive.tabIndex = -1
    state.tailEl.appendChild(inactive)
    if (buttonHadFocus) inactive.focus({ preventScroll: true })
  }
  if (button) button.remove()
  state.moreButton = null
}

/** Cancel a first-page Path prefix request still showing its Searching…
 * placeholder, replacing it with an explicit inactive status. This is
 * independent of PathPrefixSearchState, which does not exist until the first
 * page is rendered. */
function cancelPendingPathPrefixFirstPage() {
  const pending = activePathPrefixFirstPage
  if (!pending) return
  activePathPrefixFirstPage = null
  if (pending.placeholder.parentElement !== resultsEl) return
  const inactive = el(
    'div',
    'path-prefix-inactive',
    'This Path prefix search is no longer active. Submit a new Path prefix search to continue.',
  )
  inactive.setAttribute('role', 'status')
  inactive.tabIndex = -1
  pending.placeholder.replaceWith(inactive)
}

/** Invalidate the in-memory Path prefix first-page/continuation request.
 * Cursors never enter URL/history; a new view intent starts a fresh session
 * and late first-page or Load more responses cannot commit/append to the new
 * view. Other search modes' in-flight requests are untouched. */
function invalidatePathPrefixSearch() {
  pathPrefixSessionSeq += 1
  pathPrefixRequestSeq += 1
  cancelPendingPathPrefixFirstPage()
  const state = pathPrefixState
  pathPrefixState = null
  if (state) retirePathPrefixView(state)
}

function pathPrefixMeta(state: PathPrefixSearchState): string {
  return (
    `Path prefix · ${state.loadedFiles} files` +
    `${state.nextCursor !== null ? ' · more available' : ' · no more matches'}` +
    ` · ${state.requestPin}`
  )
}

function updatePathPrefixMeta(state: PathPrefixSearchState) {
  searchShown = state.loadedFiles
  // append=true reuses the existing meta element when present and creates it
  // on the first page; append=false would insert a second .meta element.
  searchMeta(pathPrefixMeta(state), true)
}

function appendPathPrefixRows(
  state: PathPrefixSearchState,
  files: FileHit[],
) {
  for (const file of files) {
    const row = el('button', 'hit file-hit path-prefix-hit')
    row.type = 'button'
    row.append(
      el('span', 'ln', file.lang ?? 'file'),
      el('span', 'tx', file.path),
    )
    registerResultRow(row, `Open file ${file.path}`, (intent) =>
      openFile(file.path, undefined, undefined, {
        focusOnCommitted: intent,
        // Open with the pin from this exact path-prefix response, never a
        // fallback to CURRENT or another loaded snapshot.
        snapshot: state.requestPin,
      }),
    )
    resultsEl.insertBefore(row, state.tailEl)
    state.loadedFiles += 1
  }
  searchShown = state.loadedFiles
}

function clearPathPrefixMoreError(state: PathPrefixSearchState) {
  if (state.errorEl) {
    state.errorEl.remove()
    state.errorEl = null
  }
}

function showPathPrefixMoreError(
  state: PathPrefixSearchState,
  text: string,
  details?: { status: number; code: string },
) {
  let box = state.errorEl
  if (!box) {
    box = el('div', 'path-prefix-more-error error')
    box.setAttribute('role', 'alert')
    state.errorEl = box
    state.tailEl.appendChild(box)
  }
  box.textContent = text
  if (details) {
    box.dataset.httpStatus = String(details.status)
    box.dataset.errorCode = details.code
  } else {
    delete box.dataset.httpStatus
    delete box.dataset.errorCode
  }
}

function pathPrefixCursorErrorMessage(
  reason: CursorPageFailureReason,
): string {
  switch (reason) {
    case 'loop':
      return 'Load more failed: the returned cursor repeated or did not advance; keeping the results already shown. This is not treated as the last page.'
    case 'missing_cursor':
      return 'Load more failed: pagination is incomplete (more files were reported without a next cursor); keeping the results already shown. This is not treated as the last page.'
    case 'complete_with_next':
      return 'Load more failed: pagination is inconsistent (a complete page still returned a cursor); keeping the results already shown. This is not treated as the last page.'
    case 'offset_regression':
      return 'Load more failed: pagination did not advance; keeping the results already shown. This is not treated as the last page.'
  }
}

function showPathPrefixMoreErrorFromError(
  state: PathPrefixSearchState,
  error: unknown,
) {
  const status =
    error instanceof SnapshotError
      ? 409
      : error instanceof ApiError
        ? error.status
        : 0
  const code =
    error instanceof SnapshotError
      ? error.code || 'snapshot_mismatch'
      : error instanceof ApiError
        ? error.code || 'http_error'
        : 'network_error'
  const message = error instanceof Error ? error.message : String(error)
  let text: string
  if (status === 409) {
    text =
      `Load more failed (409 ${code}): ${message}. ` +
      `No fallback to the current snapshot was performed (requested pin ${state.requestPin}). ` +
      'Keeping the results already shown.'
  } else if (status === 400) {
    text =
      `Load more failed (400 ${code}): ${message}. ` +
      'Keeping the results already shown; retry manually or submit a new search.'
  } else {
    text = `Load more failed (${status || 'network'} ${code}): ${message}. Keeping the results already shown.`
  }
  showPathPrefixMoreError(state, text, { status, code })
}

function setPathPrefixMoreIdle(state: PathPrefixSearchState) {
  const button = state.moreButton
  if (!button) return
  button.setAttribute('aria-disabled', 'false')
  button.setAttribute('aria-busy', 'false')
  button.textContent = state.errorEl ? 'Retry load more' : 'Load more'
}

function showPathPrefixTerminal(
  state: PathPrefixSearchState,
  handOffFocus: boolean,
) {
  const button = state.moreButton
  const buttonHadFocus = button !== null && document.activeElement === button
  if (!state.endEl) {
    const end = el('div', 'path-prefix-end', 'No more matches.')
    end.setAttribute('role', 'status')
    end.tabIndex = -1
    state.endEl = end
    state.tailEl.appendChild(end)
  }
  if (handOffFocus && buttonHadFocus) {
    state.endEl.focus({ preventScroll: true })
  }
  if (button) {
    button.remove()
    state.moreButton = null
  }
}

function renderPathPrefixTail(
  state: PathPrefixSearchState,
  handOffFocus: boolean,
) {
  if (state.nextCursor !== null) {
    if (!state.moreButton) {
      const button = el('button', 'file-link path-prefix-more', 'Load more')
      button.type = 'button'
      button.setAttribute('aria-label', 'Load more path prefix results')
      button.setAttribute('aria-disabled', 'false')
      button.setAttribute('aria-busy', 'false')
      button.onclick = () => void loadMorePathPrefix()
      state.moreButton = button
      state.tailEl.appendChild(button)
    }
    if (state.endEl) {
      state.endEl.remove()
      state.endEl = null
    }
    return
  }
  showPathPrefixTerminal(state, handOffFocus)
}

function renderPathPrefixResults(res: FilePathPrefixResponse) {
  const state: PathPrefixSearchState = {
    prefix: searchQuery,
    requestPin: res.snapshot_id,
    epoch: viewEpoch,
    searchSeq: searchRequestSeq,
    session: ++pathPrefixSessionSeq,
    nextCursor: parseNextCursor(res.next_cursor),
    consumedCursors: new Set(),
    loading: false,
    pinUnavailable: false,
    loadedFiles: 0,
    tailEl: el('div', 'path-prefix-tail'),
    moreButton: null,
    endEl: null,
    errorEl: null,
  }
  pathPrefixState = state
  resultsEl.appendChild(state.tailEl)
  appendPathPrefixRows(state, res.files)
  updatePathPrefixMeta(state)
  if (res.files.length === 0) {
    const empty = el(
      'div',
      'loading path-prefix-empty',
      'No files with this path prefix.',
    )
    resultsEl.insertBefore(empty, state.tailEl)
  }
  renderPathPrefixTail(state, false)
}

function isCurrentPathPrefixState(
  state: PathPrefixSearchState,
  requestSeq: number,
): boolean {
  return (
    pathPrefixState === state &&
    state.session === pathPrefixSessionSeq &&
    state.epoch === viewEpoch &&
    state.searchSeq === searchRequestSeq &&
    requestSeq === pathPrefixRequestSeq &&
    searchMode === 'path-prefix' &&
    searchQuery === state.prefix &&
    snapshotId === state.requestPin &&
    viewPinnedSnapshotMatchesLoaded()
  )
}

async function loadMorePathPrefix() {
  const state = pathPrefixState
  if (!state || state.loading || state.pinUnavailable) return
  if (!state.nextCursor || state.consumedCursors.has(state.nextCursor)) return
  if (
    state.epoch !== viewEpoch ||
    state.searchSeq !== searchRequestSeq ||
    state.session !== pathPrefixSessionSeq ||
    searchMode !== 'path-prefix' ||
    searchQuery !== state.prefix ||
    snapshotId !== state.requestPin ||
    !viewPinnedSnapshotMatchesLoaded()
  ) {
    return
  }
  const cursor = state.nextCursor
  const prefix = state.prefix
  const pin = state.requestPin
  const requestSeq = ++pathPrefixRequestSeq
  state.loading = true
  clearPathPrefixMoreError(state)
  const button = state.moreButton
  if (button) {
    // Keep the button focusable; loading + aria-disabled reject duplicates
    // without dropping keyboard focus to <body>.
    button.setAttribute('aria-disabled', 'true')
    button.setAttribute('aria-busy', 'true')
    button.textContent = 'Loading…'
  }
  try {
    // Continuation keeps only #74's snapshot_id + original literal prefix +
    // the fixed in-memory cursor, with the server default page size.
    const res = await api<FilePathPrefixResponse>(
      `/api/v1/files/prefix?snapshot_id=${qs(pin)}&prefix=${qs(prefix)}&cursor=${qs(cursor)}`,
      { expectedSnapshot: pin },
    )
    if (!isCurrentPathPrefixState(state, requestSeq)) return
    const validation = validateCursorPage(
      { consumed: state.consumedCursors, cursorMode: true, offset: 0 },
      {
        complete: res.complete === true,
        next_cursor: res.next_cursor,
        next_offset: null,
      },
      { cursorOnly: true, requestedCursor: cursor },
    )
    if (!validation.ok) {
      state.loading = false
      showPathPrefixMoreError(
        state,
        pathPrefixCursorErrorMessage(validation.reason),
      )
      setPathPrefixMoreIdle(state)
      return
    }
    state.loading = false
    state.consumedCursors.add(cursor)
    state.nextCursor = validation.nextCursor
    appendPathPrefixRows(state, res.files)
    updatePathPrefixMeta(state)
    if (state.nextCursor !== null) {
      setPathPrefixMoreIdle(state)
    } else {
      renderPathPrefixTail(state, true)
    }
  } catch (e) {
    if (!isCurrentPathPrefixState(state, requestSeq)) return
    state.loading = false
    showPathPrefixMoreErrorFromError(state, e)
    setPathPrefixMoreIdle(state)
    if (isSnapshotError(e)) {
      state.pinUnavailable = true
      if (state.moreButton) {
        state.moreButton.setAttribute('aria-disabled', 'true')
        state.moreButton.textContent = 'Reload required'
      }
      showSnapshotError(e)
    }
  }
}

// ---------------------------------------------------------------------------
// Explicit fixed-snapshot Literal (paged) search (#317)
// ---------------------------------------------------------------------------

interface LiteralPagedFirstPageRequest {
  requestId: number
  epoch: number
  query: string
  pin: string
  limit: number
  placeholder: HTMLDivElement
}

let activeLiteralPagedFirstPage: LiteralPagedFirstPageRequest | null = null

interface LiteralPagedSearchState {
  query: string
  pin: string
  limit: number
  page: number
  returnedTotal: number
  currentHits: number
  nextCursor: string | null
  outcome: LiteralPagedResponse['outcome']
  budgetReason: LiteralPagedResponse['budget_exhausted_reason']
  consumedCursors: Set<string>
  loading: boolean
  pinUnavailable: boolean
  epoch: number
  searchSeq: number
  session: number
  metaEl: HTMLDivElement
  contentEl: HTMLDivElement
  tailEl: HTMLDivElement
  moreButton: HTMLButtonElement | null
  errorEl: HTMLDivElement | null
  terminalEl: HTMLElement | null
}

let literalPagedState: LiteralPagedSearchState | null = null
let literalPagedSessionSeq = 0
let literalPagedRequestSeq = 0

function cancelPendingLiteralPagedFirstPage() {
  const pending = activeLiteralPagedFirstPage
  if (!pending) return
  activeLiteralPagedFirstPage = null
  if (pending.placeholder.parentElement !== resultsEl) return
  const inactive = el(
    'div',
    'literal-paged-inactive',
    'This Literal (paged) search is no longer active. Submit a new Literal (paged) search to continue.',
  )
  inactive.setAttribute('role', 'status')
  inactive.tabIndex = -1
  pending.placeholder.replaceWith(inactive)
}

function retireLiteralPagedView(state: LiteralPagedSearchState) {
  state.loading = false
  if (state.contentEl.parentElement !== resultsEl) return
  const button = state.moreButton
  const buttonHadFocus = button !== null && document.activeElement === button
  if (state.errorEl) {
    state.errorEl.remove()
    state.errorEl = null
  }
  state.metaEl.dataset.active = 'false'
  state.metaEl.textContent =
    `Literal (paged) · page ${state.page} · ${state.currentHits} hits shown · ` +
    `${state.returnedTotal} returned across manual pages (not a total) · ` +
    `limit ${state.limit} · search inactive · ${state.pin}`
  if (state.nextCursor !== null || buttonHadFocus) {
    const inactive = el(
      'div',
      'literal-paged-inactive',
      'This Literal (paged) result is no longer active for Next page. Submit a new Literal (paged) search to continue.',
    )
    inactive.setAttribute('role', 'status')
    inactive.tabIndex = -1
    state.tailEl.appendChild(inactive)
    if (buttonHadFocus) inactive.focus({ preventScroll: true })
  }
  if (button) button.remove()
  state.moreButton = null
}

function invalidateLiteralPagedSearch() {
  literalPagedSessionSeq += 1
  literalPagedRequestSeq += 1
  cancelPendingLiteralPagedFirstPage()
  const state = literalPagedState
  literalPagedState = null
  if (state) retireLiteralPagedView(state)
}

async function fetchLiteralPagedPage(
  query: string,
  limit: number,
  pin: string,
  cursor: string | null,
  consumedCursors: ReadonlySet<string>,
): Promise<LiteralPagedResponse> {
  if (!pin) throw new SnapshotError('snapshot not initialized')
  let url =
    `${LITERAL_PAGED_ENDPOINT}?snapshot_id=${qs(pin)}&q=${qs(query)}&limit=${limit}`
  if (cursor !== null) url += `&cursor=${qs(cursor)}`
  let raw: unknown
  try {
    raw = await api<unknown>(url, { requireSnapshot: false })
  } catch (error) {
    if (error instanceof SyntaxError) {
      throw new ApiError(
        'Literal (paged) response is not valid JSON',
        502,
        'literal_paged_invalid_json',
      )
    }
    throw error
  }
  try {
    return validateLiteralPagedResponse(raw, {
      snapshotId: pin,
      limit,
      requestedCursor: cursor,
      consumedCursors,
    })
  } catch (error) {
    if (error instanceof LiteralPagedResponseError) {
      if (error.code === 'snapshot_mismatch') {
        throw new SnapshotError(error.message, 409, 'snapshot_mismatch')
      }
      throw new ApiError(
        error.message,
        502,
        'literal_paged_response_mismatch',
      )
    }
    throw error
  }
}

function updateLiteralPagedMeta(state: LiteralPagedSearchState) {
  const outcomeLabel =
    state.outcome === 'budget_exhausted' && state.budgetReason !== null
      ? `budget_exhausted (${state.budgetReason})`
      : state.outcome
  state.metaEl.dataset.page = String(state.page)
  state.metaEl.dataset.shown = String(state.currentHits)
  state.metaEl.dataset.returned = String(state.returnedTotal)
  state.metaEl.dataset.limit = String(state.limit)
  state.metaEl.dataset.pin = state.pin
  state.metaEl.dataset.outcome = state.outcome
  state.metaEl.dataset.active = 'true'
  state.metaEl.textContent =
    `Literal (paged) · page ${state.page} · ${state.currentHits} hits shown · ` +
    `${state.returnedTotal} returned across manual pages (not a total) · ` +
    `limit ${state.limit} · outcome ${outcomeLabel} · ${state.pin}`
  searchShown = state.currentHits
}

function clearLiteralPagedError(state: LiteralPagedSearchState) {
  if (state.errorEl) {
    state.errorEl.remove()
    state.errorEl = null
  }
}

function clearLiteralPagedTerminal(state: LiteralPagedSearchState) {
  if (state.terminalEl) {
    state.terminalEl.remove()
    state.terminalEl = null
  }
}

function appendLiteralPagedHitRows(
  state: LiteralPagedSearchState,
  hits: LiteralPagedHit[],
) {
  const groups = new Map<string, LiteralPagedHit[]>()
  for (const hit of hits) {
    const list = groups.get(hit.path) ?? []
    list.push(hit)
    groups.set(hit.path, list)
  }
  let currentDir = ''
  for (const [path, pathHits] of groups) {
    const dir = path.includes('/') ? path.slice(0, path.lastIndexOf('/')) : '.'
    if (dir !== currentDir) {
      state.contentEl.appendChild(el('div', 'search-dir', dir))
      currentDir = dir
    }
    const group = el('div', 'group literal-paged-group')
    group.dataset.path = path
    const title = el('button', 'file-link literal-paged-file', path)
    title.type = 'button'
    title.onclick = () =>
      void openFile(path, undefined, undefined, { snapshot: state.pin })
    group.appendChild(title)
    for (const hit of pathHits) {
      const row = el('button', 'hit literal-paged-hit')
      row.type = 'button'
      row.dataset.path = hit.path
      row.dataset.line = String(hit.line)
      row.dataset.byteCol = String(hit.col)
      row.dataset.startByte = String(hit.start_byte)
      row.dataset.endByte = String(hit.end_byte)
      row.title =
        `${hit.path}:${hit.line} (1-based line, 1-based UTF-8 byte column ${hit.col})`
      const text = el('span', 'tx')
      // highlight_start/highlight_end are 0-based half-open UTF-16 code-unit
      // offsets relative to the snippet; JS string indices are UTF-16 units.
      text.appendChild(highlightRange(hit.text, hit.highlight_start, hit.highlight_end))
      row.append(el('span', 'ln', String(hit.line)), text)
      // openFile expects a 0-based line and UTF-16 character. The raw `col`
      // here is 1-based UTF-8 bytes, so never pass it as a UTF-16 column;
      // open the exact fixed snapshot line instead.
      registerResultRow(
        row,
        `Open ${hit.path} line ${hit.line}, UTF-8 byte column ${hit.col}: ${hit.text.trim()}`,
        (intent) =>
          openFile(hit.path, hit.line - 1, undefined, {
            focusOnCommitted: intent,
            snapshot: state.pin,
          }),
      )
      group.appendChild(row)
    }
    state.contentEl.appendChild(group)
  }
}

function renderLiteralPagedContent(
  state: LiteralPagedSearchState,
  res: LiteralPagedResponse,
) {
  state.contentEl.replaceChildren()
  state.contentEl.dataset.page = String(state.page)
  state.contentEl.dataset.outcome = res.outcome
  if (
    res.outcome === 'budget_exhausted' &&
    res.budget_exhausted_reason !== null &&
    res.hits.length > 0
  ) {
    const partial = el(
      'div',
      'literal-paged-partial',
      `Partial page (budget_exhausted: ${res.budget_exhausted_reason}): the fixed server per-page budget stopped this page before exhaustion. ` +
        `${res.hits.length} hits returned on this page; more can be requested manually with Next page. This is not a complete result or total.`,
    )
    partial.setAttribute('role', 'status')
    state.contentEl.appendChild(partial)
  }
  if (
    res.outcome === 'exhausted' &&
    res.global_no_match
  ) {
    const empty = el(
      'div',
      'literal-paged-empty',
      'No matches in this fixed snapshot: first-page exhausted response proves a global no-match for this literal query.',
    )
    empty.setAttribute('role', 'status')
    empty.tabIndex = -1
    state.contentEl.appendChild(empty)
  }
  if (res.hits.length > 0) appendLiteralPagedHitRows(state, res.hits)
}

function renderLiteralPagedTail(
  state: LiteralPagedSearchState,
  res: LiteralPagedResponse,
) {
  const previousButton = state.moreButton
  const buttonHadFocus =
    previousButton !== null && document.activeElement === previousButton
  clearLiteralPagedError(state)
  clearLiteralPagedTerminal(state)
  if (res.next_cursor !== null) {
    if (!state.moreButton) {
      const button = el('button', 'file-link literal-paged-more', 'Next page')
      button.type = 'button'
      button.setAttribute('aria-disabled', 'false')
      button.setAttribute('aria-busy', 'false')
      button.onclick = () => void loadNextLiteralPagedPage()
      state.moreButton = button
      state.tailEl.appendChild(button)
    }
    const button = state.moreButton
    button.setAttribute('aria-disabled', 'false')
    button.setAttribute('aria-busy', 'false')
    button.textContent = 'Next page'
    button.setAttribute(
      'aria-label',
      `Next page of Literal (paged) search results (page ${state.page + 1})`,
    )
    return
  }
  if (state.moreButton) {
    state.moreButton.remove()
    state.moreButton = null
  }
  let terminal: HTMLElement | null = null
  if (res.outcome === 'exhausted' && res.hits.length === 0) {
    if (res.continuation) {
      terminal = el(
        'div',
        'literal-paged-tail-empty',
        `Empty exhausted continuation tail: no hits remain after this cursor (page ${state.page}). This does not prove a global no-match.`,
      )
    }
  } else if (res.outcome === 'exhausted') {
    terminal = el(
      'div',
      'literal-paged-end',
      `End of results for this fixed snapshot (page ${state.page}, outcome exhausted); no next page cursor. ${state.returnedTotal} hits returned across manual pages (not a total).`,
    )
  } else if (res.outcome === 'budget_exhausted') {
    const reason = res.budget_exhausted_reason ?? state.budgetReason ?? 'unknown'
    terminal = el(
      'div',
      'literal-paged-budget-zero',
      `Terminal budget_exhausted (${reason}) with 0 hits and no next cursor (page ${state.page}). ` +
        'This is not a no-match result and does not prove the fixed search has no matches; the fixed server per-page budget ended this request. Do not loop-retry the same request or cursor.',
    )
  }
  if (terminal) {
    terminal.setAttribute('role', 'status')
    terminal.tabIndex = -1
    state.terminalEl = terminal
    state.tailEl.appendChild(terminal)
    if (buttonHadFocus) terminal.focus({ preventScroll: true })
  } else if (buttonHadFocus) {
    const empty = state.contentEl.querySelector<HTMLElement>(
      '.literal-paged-empty',
    )
    if (empty) {
      empty.tabIndex = -1
      empty.focus({ preventScroll: true })
    }
  }
}

function applyLiteralPagedPage(
  state: LiteralPagedSearchState,
  res: LiteralPagedResponse,
) {
  state.page += 1
  state.currentHits = res.hits.length
  state.returnedTotal += res.hits.length
  state.nextCursor = res.next_cursor
  state.outcome = res.outcome
  state.budgetReason = res.budget_exhausted_reason
  resultFocusIndex = 0
  renderLiteralPagedContent(state, res)
  renderLiteralPagedTail(state, res)
  updateLiteralPagedMeta(state)
}

function renderLiteralPagedFirstPage(
  res: LiteralPagedResponse,
  query: string,
  pin: string,
  limit: number,
) {
  const meta = el('div', 'meta literal-paged-meta')
  const content = el('div', 'literal-paged-content')
  const tail = el('div', 'literal-paged-tail')
  const state: LiteralPagedSearchState = {
    query,
    pin,
    limit,
    page: 0,
    returnedTotal: 0,
    currentHits: 0,
    nextCursor: null,
    outcome: 'exhausted',
    budgetReason: null,
    consumedCursors: new Set<string>(),
    loading: false,
    pinUnavailable: false,
    epoch: viewEpoch,
    searchSeq: searchRequestSeq,
    session: ++literalPagedSessionSeq,
    metaEl: meta,
    contentEl: content,
    tailEl: tail,
    moreButton: null,
    errorEl: null,
    terminalEl: null,
  }
  literalPagedState = state
  resultsEl.replaceChildren(meta, content, tail)
  applyLiteralPagedPage(state, res)
}

function literalPagedContextCurrent(state: LiteralPagedSearchState): boolean {
  return (
    literalPagedState === state &&
    state.session === literalPagedSessionSeq &&
    state.epoch === viewEpoch &&
    state.searchSeq === searchRequestSeq &&
    searchMode === 'literal-paged' &&
    normalizeSearchMode(searchModeEl.value) === 'literal-paged' &&
    searchQuery === state.query &&
    searchPin === state.pin &&
    searchLimit === state.limit &&
    snapshotId === state.pin &&
    viewPinnedSnapshotMatchesLoaded() &&
    literalPagedCapability &&
    selectedMount === null &&
    pendingMountScope === null &&
    unresolvedMountScope === null &&
    searchInput.value === state.query &&
    (literalPageLimitInputEl === null ||
      literalPageLimitInputEl.value === String(state.limit))
  )
}

function isCurrentLiteralPagedState(
  state: LiteralPagedSearchState,
  requestSeq: number,
): boolean {
  return (
    literalPagedContextCurrent(state) &&
    requestSeq === literalPagedRequestSeq
  )
}

function showLiteralPagedNextError(
  state: LiteralPagedSearchState,
  error: unknown,
) {
  const status =
    error instanceof SnapshotError
      ? 409
      : error instanceof ApiError
        ? error.status
        : 0
  const code =
    error instanceof SnapshotError
      ? error.code || 'snapshot_mismatch'
      : error instanceof ApiError
        ? error.code || 'http_error'
        : 'network_error'
  const message = error instanceof Error ? error.message : String(error)
  let text: string
  if (code === 'literal_paged_response_mismatch') {
    text =
      `Next page rejected (502 ${code}): ${message}. ` +
      `Keeping page ${state.page} displayed; this is not page ${state.page + 1}, the cursor was not advanced, and no fallback or automatic retry was performed.`
  } else if (status === 409) {
    text =
      `Next page failed (409 ${code}): ${message}. ` +
      `No fallback to CURRENT or another snapshot was performed (requested pin ${state.pin}). ` +
      `Keeping page ${state.page} displayed; this is not page ${state.page + 1}.`
  } else if (status === 400) {
    text =
      `Next page rejected (400 ${code}): ${message}. ` +
      `Keeping page ${state.page} displayed; the cursor was not advanced and no automatic retry or fallback was performed.`
  } else if (status === 503) {
    text =
      `Next page temporarily unavailable (503 ${code}): ${message}. ` +
      `Keeping page ${state.page} displayed; retry manually, no automatic retry or fallback was performed.`
  } else {
    text =
      `Next page failed (${status || 'network'} ${code}): ${message}. ` +
      `Keeping page ${state.page} displayed; this is not page ${state.page + 1}, and no fallback was performed.`
  }
  let box = state.errorEl
  if (!box) {
    box = el('div', 'literal-paged-error literal-paged-next-error error')
    state.errorEl = box
  }
  box.setAttribute('role', 'alert')
  box.dataset.httpStatus = String(status)
  box.dataset.errorCode = code
  box.textContent = text
  if (!box.parentElement) {
    if (state.moreButton && state.moreButton.parentElement === state.tailEl) {
      state.tailEl.insertBefore(box, state.moreButton)
    } else {
      state.tailEl.appendChild(box)
    }
  }
}

function setLiteralPagedNextIdle(state: LiteralPagedSearchState) {
  const button = state.moreButton
  if (!button) return
  button.setAttribute('aria-busy', 'false')
  if (state.pinUnavailable) {
    button.setAttribute('aria-disabled', 'true')
    button.textContent = 'Reload required'
    return
  }
  button.setAttribute('aria-disabled', 'false')
  const retry = state.errorEl !== null
  button.textContent = retry ? 'Retry next page' : 'Next page'
  button.setAttribute(
    'aria-label',
    retry
      ? `Retry next page of Literal (paged) search results (page ${state.page + 1})`
      : `Next page of Literal (paged) search results (page ${state.page + 1})`,
  )
}

async function loadNextLiteralPagedPage() {
  const state = literalPagedState
  if (!state || state.loading || state.pinUnavailable) return
  if (state.nextCursor === null) return
  if (!literalPagedContextCurrent(state)) return
  if (state.consumedCursors.has(state.nextCursor)) {
    showLiteralPagedNextError(
      state,
      new ApiError(
        'literal search next_cursor repeated an earlier consumed cursor',
        502,
        'literal_paged_response_mismatch',
      ),
    )
    setLiteralPagedNextIdle(state)
    return
  }
  const cursor = state.nextCursor
  const query = state.query
  const pin = state.pin
  const limit = state.limit
  const requestSeq = ++literalPagedRequestSeq
  state.loading = true
  clearLiteralPagedError(state)
  const button = state.moreButton
  if (button) {
    // Keep the native button focusable; aria-disabled rejects duplicate
    // activation without dropping keyboard focus to <body>.
    button.setAttribute('aria-disabled', 'true')
    button.setAttribute('aria-busy', 'true')
    button.textContent = 'Loading…'
  }
  try {
    const res = await fetchLiteralPagedPage(
      query,
      limit,
      pin,
      cursor,
      state.consumedCursors,
    )
    if (!isCurrentLiteralPagedState(state, requestSeq)) return
    state.loading = false
    state.consumedCursors.add(cursor)
    applyLiteralPagedPage(state, res)
  } catch (error) {
    if (!isCurrentLiteralPagedState(state, requestSeq)) return
    state.loading = false
    showLiteralPagedNextError(state, error)
    if (isSnapshotError(error)) state.pinUnavailable = true
    setLiteralPagedNextIdle(state)
    if (isSnapshotError(error)) showSnapshotError(error)
  }
}

function formatBytes(size: number | null | undefined): string {
  if (size == null) return ''
  if (size < 1024) return `${size} B`
  if (size < 1024 * 1024) return `${(size / 1024).toFixed(1)} KB`
  return `${(size / (1024 * 1024)).toFixed(1)} MB`
}

function formatMtime(ms: number | null | undefined): string {
  if (ms == null || ms <= 0) return ''
  return new Date(ms).toISOString().slice(0, 10)
}

function directoryBar(path: string) {
  const bar = el('div', 'dirbar')
  const home = el('button', 'file-link', 'Home')
  home.onclick = () => void showDirectory('', true)
  bar.appendChild(home)
  const parts = path.split('/').filter(Boolean)
  let prefix = ''
  for (const part of parts) {
    prefix = prefix ? `${prefix}/${part}` : part
    bar.appendChild(document.createTextNode('/'))
    const button = el('button', 'file-link', part)
    const target = prefix
    button.onclick = () => void showDirectory(target, true)
    bar.appendChild(button)
  }
  return bar
}

async function showDirectory(path: string, record = true) {
  if (!snapshotId) {
    showSnapshotError(new SnapshotError('snapshot not initialized'))
    return
  }
  restoreNormalStats()
  const epoch = ++viewEpoch
  ++detailEpoch
  invalidatePathPrefixSearch()
  invalidateLiteralPagedSearch()
  currentPath = null
  currentEndLine = 0
  currentBlameTailKnown = false
  clearXref()
  clearSpanDecorations()
  show('results')
  if (record) recordState({ dir: path }, 'push')
  resultsEl.replaceChildren(el('div', 'loading', 'Loading directory…'))
  if (directoryPaginationMode === 'unknown') {
    await loadDirectoryPaginationCapability()
    if (epoch !== viewEpoch) return
  }
  if (directoryPaginationMode === 'error') {
    resultsEl.replaceChildren()
    resultsEl.appendChild(directoryBar(path))
    const box = el('div', 'dir-capability-error')
    box.appendChild(
      el(
        'div',
        'error',
        `Directory pagination capability check failed: ${directoryCapabilityError ?? 'unknown error'}`,
      ),
    )
    const retry = el('button', 'file-link dir-capability-retry', 'Retry')
    retry.type = 'button'
    retry.onclick = () => {
      if (epoch !== viewEpoch) return
      retry.disabled = true
      retry.textContent = 'Retrying…'
      void (async () => {
        await loadDirectoryPaginationCapability()
        if (epoch !== viewEpoch) return
        void showDirectory(path, false)
      })()
    }
    box.appendChild(retry)
    resultsEl.appendChild(box)
    return
  }
  const paginate = directoryPaginationMode === 'paged'
  const pageSize = Math.max(1, Math.min(DIRECTORY_PAGE_SIZE, directoryPageSizeMax))
  const rowLimit = directoryRowLimit()
  const treeUrl = (limit?: number, cursor?: string): string => {
    let url = `/api/v1/tree?path=${qs(path)}&depth=1`
    if (limit !== undefined) url += `&limit=${limit}`
    if (cursor) url += `&cursor=${qs(cursor)}`
    return url
  }
  try {
    const res = await api<TreeResponse>(paginate ? treeUrl(pageSize) : treeUrl())
    if (epoch !== viewEpoch) return
    resultsEl.replaceChildren()
    resultsEl.appendChild(directoryBar(path))
    appendDirectoryHistoryEntry(path, epoch, resultsEl)
    appendTreeDescendantEntry(path, epoch, resultsEl)
    if (!paginate) {
      const note = el(
        'div',
        'dir-legacy-note',
        'Directory pagination is unavailable; running in compatibility mode with an unpaginated response; results may be incomplete.',
      )
      note.setAttribute('role', 'status')
      resultsEl.appendChild(note)
    }
    const table = el('div', 'dir-table')
    resultsEl.appendChild(table)
    const capNote = el('div', 'dir-more-cap')
    capNote.hidden = true
    capNote.setAttribute('role', 'status')
    resultsEl.appendChild(capNote)
    const consumedCursors = new Set<string>()
    const seenEntryKeys = new Set<string>()
    let renderedRows = 0
    const appendEntries = (
      entries: TreeEntry[],
    ): { appended: HTMLButtonElement[]; dropped: number } => {
      const appended: HTMLButtonElement[] = []
      let dropped = 0
      for (const entry of entries) {
        // Stable row identity includes the kind: legal same-path different
        // kind entries are distinct, only identical repeated rows are skipped.
        const key = `${entry.dir ? 'dir' : 'file'}\n${entry.path}`
        if (seenEntryKeys.has(key)) continue
        if (renderedRows >= rowLimit) {
          dropped += 1
          continue
        }
        seenEntryKeys.add(key)
        const row = el('button', entry.dir ? 'dir-row dir-link' : 'dir-row file-link')
        const name = el('span', 'dir-name', entry.path.split('/').pop() ?? entry.path)
        const meta = el(
          'span',
          'dir-meta',
          entry.dir
            ? 'directory'
            : `${entry.lang ?? 'file'} · ${formatBytes(entry.size)} · ${formatMtime(entry.mtime)}`,
        )
        row.append(name, meta)
        row.onclick = () => {
          if (epoch !== viewEpoch) return
          if (entry.dir) void showDirectory(entry.path, true)
          else void openFile(entry.path)
        }
        table.appendChild(row)
        appended.push(row)
        renderedRows += 1
      }
      return { appended, dropped }
    }
    const showCapNotice = () => {
      capNote.hidden = false
      capNote.textContent = `Loaded ${renderedRows} entries (limit ${rowLimit} reached); narrow the directory or use search to find more.`
    }
    const initialResult = appendEntries(res.entries)
    const initialValidation = paginate
      ? validateCursorPage(
          { consumed: consumedCursors, cursorMode: true, offset: 0 },
          {
            complete: res.complete === true,
            next_cursor: res.next_cursor,
            next_offset: null,
          },
          { cursorOnly: true, requestedCursor: null },
        )
      : null
    if (initialValidation && !initialValidation.ok) {
      const error = el(
        'div',
        'error dir-more-error',
        directoryCursorErrorMessage(initialValidation.reason),
      )
      const retry = el('button', 'file-link dir-more', 'Retry load more')
      retry.type = 'button'
      retry.onclick = () => {
        if (epoch === viewEpoch) void showDirectory(path, false)
      }
      resultsEl.appendChild(retry)
      resultsEl.appendChild(error)
      return
    }
    const initialNextCursor =
      initialValidation?.ok && res.complete === false
        ? initialValidation.nextCursor
        : null
    let cursor: string | null = initialNextCursor
    const capStopped =
      renderedRows >= rowLimit &&
      (initialResult.dropped > 0 || (paginate && cursor !== null))
    if (capStopped) {
      cursor = null
      showCapNotice()
    }
    let loadingMore = false
    const moreError = el('div', 'error dir-more-error')
    moreError.hidden = true
    const moreButton = el('button', 'file-link dir-more', 'Load more')
    moreButton.type = 'button'
    const hasMore = cursor !== null && !capStopped
    if (renderedRows === 0 && !hasMore && !capStopped) {
      table.appendChild(el('div', 'loading', 'Empty directory.'))
    }
    if (hasMore) {
      resultsEl.appendChild(moreButton)
      resultsEl.appendChild(moreError)
    }
    // Disabling a focused button drops focus to <body> in Chromium, and
    // removing the final-page button leaves sequential focus pointing at the
    // next tabbable (the xref resizer). Park focus on a directory row while a
    // page is in flight and, if we still own focus when it finishes, hand it
    // to an explicit directory control before the button is removed.
    const directoryFocusParkingTarget = (): HTMLElement => {
      const rows = table.querySelectorAll<HTMLButtonElement>('.dir-row')
      const lastRow = rows.length > 0 ? rows[rows.length - 1] : null
      if (lastRow) return lastRow
      const home = resultsEl.querySelector<HTMLButtonElement>('.dirbar .file-link')
      if (home) return home
      resultsEl.tabIndex = -1
      return resultsEl
    }
    const handOffFinalPageFocus = (appended: HTMLButtonElement[]) => {
      const firstNew = appended.find((row) => row.isConnected && !row.disabled)
      if (
        firstNew &&
        firstNew.nextElementSibling?.classList.contains('dir-row')
      ) {
        firstNew.focus()
        return
      }
      const rows = table.querySelectorAll<HTMLButtonElement>('.dir-row')
      const firstRow = rows.length > 0 ? rows[0] : null
      if (
        firstRow &&
        firstRow.nextElementSibling?.classList.contains('dir-row')
      ) {
        firstRow.focus()
        return
      }
      // No row has a following Tab stop (0 or 1 rendered rows): focus the
      // results container (tabindex=-1) so the next Tab enters the directory
      // controls instead of jumping to #xref-resizer.
      resultsEl.tabIndex = -1
      resultsEl.focus()
    }
    const loadMore = async () => {
      if (!paginate || loadingMore || !cursor || epoch !== viewEpoch) return
      const requestedCursor = cursor
      loadingMore = true
      const hadFocus = document.activeElement === moreButton
      let parkedFocus: HTMLElement | null = null
      if (hadFocus) {
        parkedFocus = directoryFocusParkingTarget()
        parkedFocus.focus()
      }
      const ownsFocus = () =>
        parkedFocus !== null && document.activeElement === parkedFocus
      moreButton.disabled = true
      moreButton.textContent = 'Loading…'
      moreError.hidden = true
      moreError.textContent = ''
      try {
        const next = await api<TreeResponse>(treeUrl(pageSize, requestedCursor))
        if (epoch !== viewEpoch) return
        const validation = validateCursorPage(
          { consumed: consumedCursors, cursorMode: true, offset: 0 },
          {
            complete: next.complete === true,
            next_cursor: next.next_cursor,
            next_offset: null,
          },
          { cursorOnly: true, requestedCursor },
        )
        if (!validation.ok) {
          moreButton.disabled = false
          moreButton.textContent = 'Retry load more'
          moreError.hidden = false
          moreError.textContent = directoryCursorErrorMessage(validation.reason)
          if (ownsFocus()) moreButton.focus()
          return
        }
        consumedCursors.add(requestedCursor)
        const appendedResult = appendEntries(next.entries)
        const nextCursor = validation.nextCursor
        const nextCapStopped =
          renderedRows >= rowLimit &&
          (appendedResult.dropped > 0 || nextCursor !== null)
        if (nextCapStopped) {
          cursor = null
          showCapNotice()
          if (ownsFocus()) handOffFinalPageFocus(appendedResult.appended)
          moreButton.remove()
          moreError.remove()
          return
        }
        cursor = nextCursor
        if (cursor === null) {
          if (ownsFocus()) handOffFinalPageFocus(appendedResult.appended)
          moreButton.remove()
          moreError.remove()
        } else {
          moreButton.disabled = false
          moreButton.textContent = 'Load more'
          if (ownsFocus()) moreButton.focus()
        }
      } catch (e) {
        if (epoch !== viewEpoch) return
        if (isSnapshotError(e)) {
          moreButton.disabled = true
          moreButton.textContent = 'Reload required'
          showSnapshotError(e)
          return
        }
        moreButton.disabled = false
        moreButton.textContent = 'Retry load more'
        moreError.hidden = false
        moreError.textContent = `Failed to load more: ${String(e)}`
        if (ownsFocus()) moreButton.focus()
      } finally {
        loadingMore = false
      }
    }
    moreButton.onclick = () => void loadMore()
  } catch (e) {
    if (epoch !== viewEpoch) return
    if (isSnapshotError(e)) {
      showSnapshotError(e)
      return
    }
    resultsEl.replaceChildren(el('div', 'error', String(e)))
  }
}

function appendFilebarNote(note: string) {
  const meta = filebarEl.querySelector('.filebar-meta')
  if (meta) meta.textContent = `${meta.textContent} · ${note}`
}

async function loadOutline(path: string, epoch: number, pin: string = snapshotId) {
  outlineListEl.replaceChildren(el('div', 'loading', 'Loading outline…'))
  try {
    const res = await api<{ snapshot_id: string; symbols: FileSymbol[]; truncated: boolean }>(
      `/api/v1/file/symbols?path=${qs(path)}&limit=2000&include_variables=false&include_fields=false` +
        (pin ? `&snapshot_id=${qs(pin)}` : ''),
      { path, expectedSnapshot: pin },
    )
    if (epoch !== viewEpoch || currentPath !== path) return
    // Defensive: an older server may still return variables or fields.
    // Outline is for navigation; members would bury functions and types.
    const symbols = res.symbols.filter(
      (symbol) => symbol.kind !== 'variable' && symbol.kind !== 'field',
    )
    outlineListEl.replaceChildren()
    if (symbols.length === 0) {
      outlineListEl.appendChild(el('div', 'outline-empty', 'No symbols in this file.'))
      return
    }
    for (const symbol of symbols) {
      const row = el('button', 'outline-row')
      row.append(
        el('span', 'outline-line', String(symbol.start_line + 1)),
        el('span', 'outline-kind', symbol.kind),
        el('span', 'outline-name', symbol.name),
      )
      row.onclick = () => {
        if (epoch !== viewEpoch || currentPath !== path) return
        if (selectCommitted(path, symbol.start_line, symbol.start_character)) return
        void openFile(path, symbol.start_line, undefined, {
          recordChar: symbol.start_character,
        })
      }
      outlineListEl.appendChild(row)
    }
    if (res.truncated) {
      outlineListEl.appendChild(
        el('div', 'outline-empty', 'Outline truncated; use search for the rest.'),
      )
    }
  } catch (e) {
    if (epoch === viewEpoch && currentPath === path) {
      if (isSnapshotError(e)) {
        showSnapshotError(e)
        return
      }
      outlineListEl.replaceChildren(el('div', 'error', `Outline failed: ${String(e)}`))
    }
  }
}

function renderSymbolLocationContext(ctx: SymbolLocationContext | null) {
  activeSymbolLocationContext = ctx
  symbolLocationContextEl.replaceChildren()
  if (!ctx) {
    delete symbolLocationContextEl.dataset.snapshotId
    delete symbolLocationContextEl.dataset.symbolId
    delete symbolLocationContextEl.dataset.symbolRole
    delete symbolLocationContextEl.dataset.line
    delete symbolLocationContextEl.dataset.path
    symbolLocationContextEl.hidden = true
    return
  }
  symbolLocationContextEl.dataset.snapshotId = ctx.snapshotId
  symbolLocationContextEl.dataset.symbolId = String(ctx.symbolId)
  symbolLocationContextEl.dataset.symbolRole = ctx.role
  symbolLocationContextEl.dataset.line = String(ctx.line)
  symbolLocationContextEl.dataset.path = ctx.path
  symbolLocationContextEl.append(
    el('span', 'symbol-location-label', 'Selected symbol: '),
    el('span', 'symbol-location-name', ctx.name),
    el('span', 'symbol-location-role-label', ' · role '),
    el('span', 'symbol-location-role', ctx.role),
    el(
      'span',
      'symbol-location-meta',
      ` · ${ctx.kind} · lang ${ctx.lang || '—'} · ${ctx.scheme} · container ${ctx.container ?? '—'} · line ${ctx.line} · symbol ${ctx.symbolId} · snapshot ${ctx.snapshotId}`,
    ),
  )
  symbolLocationContextEl.hidden = editorEl.hidden
}

function mountDiffEntryAvailable(path: string): boolean {
  const pair = mountFileDiffPair
  if (mountFileDiffCapability !== true || !pair) return false
  if (!path || !path.includes('/') || mountBlameLiteralPathIssue(path) !== null) return false
  if (!snapshotId || currentFilePin !== snapshotId) return false
  return snapshotId === pair.newSnapshotId && currentFilePin === pair.newSnapshotId
}

function renderFilebar(path: string, start: number, end: number, total: number) {
  filebarEl.replaceChildren()
  const parts = path.split('/').filter(Boolean)
  let prefix = ''
  for (const part of parts) {
    prefix = prefix ? `${prefix}/${part}` : part
    const button = el('button', 'file-link', part)
    const target = prefix
    button.onclick = () => {
      const dir = target === path ? path.split('/').slice(0, -1).join('/') : target
      void showDirectory(dir, true)
    }
    filebarEl.appendChild(button)
    filebarEl.appendChild(document.createTextNode('/'))
  }
  filebarEl.appendChild(
    el('span', 'filebar-meta', `lines ${start + 1}–${end} of ${total}`),
  )
  const canFind = fileFindEntryAvailable() && currentPath === path
  if (!canFind && (fileFindPanelOpen || fileFindState)) {
    invalidateFileFindForNavigation()
  }
  if (canFind) {
    const find = el('button', 'file-link file-find-open', 'Find in file')
    find.type = 'button'
    find.title = 'Find literal text across the entire pinned file'
    find.setAttribute('aria-label', `Find literal text in ${path}`)
    find.setAttribute('aria-expanded', String(fileFindPanelOpen))
    find.setAttribute('aria-controls', 'file-find')
    find.onclick = () => openOrFocusFileFindPanel()
    filebarEl.appendChild(find)
  }
  const history = el('button', 'file-link file-history-open', 'File history')
  history.type = 'button'
  history.title = 'Show history for this path at the pinned snapshot'
  history.setAttribute('aria-label', `Show file history for ${path}`)
  history.onclick = () => void openFileHistory()
  filebarEl.appendChild(history)
  const mountHistory = el('button', 'file-link mount-history-open', 'Mount history')
  mountHistory.type = 'button'
  mountHistory.title =
    'Show opt-in fixed-snapshot mount history for this path (requires --mount-history-root)'
  mountHistory.setAttribute('aria-label', `Show mount file history for ${path}`)
  mountHistory.onclick = () => void openMountFileHistory()
  filebarEl.appendChild(mountHistory)
  const mountBlame = el('button', 'file-link mount-blame-open', 'Mount blame')
  mountBlame.type = 'button'
  mountBlame.title =
    'Show opt-in fixed-snapshot mount line attribution for a bounded range (requires --mount-blame-root)'
  mountBlame.setAttribute('aria-label', `Show mount file blame for ${path}`)
  mountBlame.onclick = () => void openMountFileBlame()
  filebarEl.appendChild(mountBlame)
  if (mountDiffEntryAvailable(path)) {
    const mountDiff = el('button', 'file-link mount-diff-open', 'Mount diff')
    mountDiff.type = 'button'
    mountDiff.title =
      'Show the fixed-pair single-authorized mount file diff for this workspace path'
    mountDiff.setAttribute('aria-label', `Show mount file diff for ${path}`)
    mountDiff.onclick = () => void openMountFileDiff()
    filebarEl.appendChild(mountDiff)
  }
  const blame = el('button', 'file-link file-blame-open', 'File blame')
  blame.type = 'button'
  blame.title = 'Show line attribution for the loaded lines at the pinned snapshot'
  blame.setAttribute('aria-label', `Show file blame for ${path}`)
  blame.onclick = () => void openFileBlame()
  filebarEl.appendChild(blame)
  const diff = el('button', 'file-link file-diff-open', 'File diff')
  diff.type = 'button'
  diff.title = 'Show the fixed-snapshot old→new text diff for this path'
  diff.setAttribute('aria-label', `Show file diff for ${path}`)
  diff.onclick = () => void openFileDiff()
  filebarEl.appendChild(diff)
  const permalink = document.createElement('a')
  permalink.className = 'file-link file-permalink'
  permalink.textContent = 'Copy permalink'
  permalink.title = 'Copy a snapshot-pinned link to this file and line'
  permalink.setAttribute('aria-label', 'Copy snapshot permalink for this file and line')
  permalink.href = buildFilePermalink(path, 1)
  permalink.addEventListener('click', (event) => {
    event.preventDefault()
    const url = currentFilePermalink()
    permalink.href = url
    void copyTextToClipboard(url).then((copied) => {
      if (!filePermalinkStatusEl) return
      filePermalinkStatusEl.textContent = copied ? 'Copied' : 'Copy failed'
      filePermalinkStatusEl.classList.toggle('error', !copied)
    })
  })
  filebarEl.appendChild(permalink)
  const permalinkStatus = el('span', 'file-permalink-status', '')
  permalinkStatus.setAttribute('role', 'status')
  filebarEl.appendChild(permalinkStatus)
  filePermalinkEl = permalink
  filePermalinkStatusEl = permalinkStatus
}

function clearSpanDecorations() {
  spanState = 'unavailable'
  view.dispatch({ effects: setXrefSpans.of(Decoration.none) })
}

function applySpanDecorations(
  spans: XrefSpan[],
  includes: IncludeSpan[],
  fileStartLine: number,
  epoch: number,
  spansTruncated: boolean,
) {
  if (epoch !== viewEpoch) return
  const doc = view.state.doc
  const marks: Array<{
    from: number
    to: number
    cls: string
    attrs: Record<string, string>
  }> = []

  const addRange = (
    startLineAbs: number,
    startChar: number,
    endLineAbs: number,
    endChar: number,
    cls: string,
    attrs: Record<string, string>,
  ) => {
    const relStart = startLineAbs - fileStartLine
    const relEnd = endLineAbs - fileStartLine
    if (relEnd < 0 || relStart >= doc.lines) return
    const startLine = doc.line(Math.max(0, relStart) + 1)
    const endLine = doc.line(Math.min(doc.lines - 1, relEnd) + 1)
    const from =
      relStart < 0
        ? startLine.from
        : Math.min(startLine.from + startChar, startLine.to)
    const to =
      relEnd >= doc.lines
        ? endLine.to
        : Math.min(endLine.from + endChar, endLine.to)
    if (to <= from) return
    // The click handler clamps to these exact decoration bounds. Without
    // them a click on the right half of the last glyph resolves to the
    // half-open end boundary and may hit the wrong symbol.
    attrs['data-xref-from'] = String(from)
    attrs['data-xref-to'] = String(to)
    marks.push({ from, to, cls, attrs })
  }

  for (const span of spans) {
    const title = [
      `${span.kind} ${span.name}`,
      span.status,
      span.role,
      span.origins.length ? span.origins.join('+') : '',
      span.confidence ?? '',
      span.confidence_scope === 'import' ? 'import evidence' : '',
      span.incomplete ? 'incomplete evidence' : '',
      span.primary_is_final === false ? 'partial primary' : '',
      span.candidates_truncated ? 'candidate list truncated' : '',
    ]
      .filter(Boolean)
      .join(' · ')
    const attrs: Record<string, string> = { title }
    const clickable =
      (span.status === 'resolved' || span.status === 'ambiguous') &&
      span.primary_is_final !== false
    if (!clickable) attrs.title += ' · not clickable'
    if (clickable && span.symbol_id != null) {
      attrs['data-symbol-id'] = String(span.symbol_id)
    }
    if (span.primary_is_final === false) {
      attrs['data-partial-reason'] =
        span.partial_reason ?? 'evidence is partial; use point lookup'
    }
    const cls = [
      clickable ? 'xref-symbol' : '',
      `xref-${span.status}`,
      span.primary_is_final === false ? 'xref-partial' : '',
    ]
      .filter(Boolean)
      .join(' ')
    addRange(
      span.start_line,
      span.start_character,
      span.end_line,
      span.end_character,
      cls,
      attrs,
    )
  }

  for (const inc of includes) {
    addRange(
      inc.start_line,
      inc.start_character,
      inc.end_line,
      inc.end_character,
      'xref-include',
      {
        title: `include ${inc.target}`,
        'data-include-target': inc.target,
        'data-include-line': String(inc.start_line),
        'data-include-quoted': inc.quoted ? '1' : '0',
      },
    )
  }

  marks.sort((a, b) => a.from - b.from || a.to - b.to)
  const builder = new RangeSetBuilder<Decoration>()
  for (const mark of marks) {
    builder.add(
      mark.from,
      mark.to,
      Decoration.mark({ class: mark.cls, attributes: mark.attrs }),
    )
  }
  view.dispatch({ effects: setXrefSpans.of(builder.finish()) })
  // Only span-evidence truncation invalidates the complete click guard.
  // Includes truncation never widens the point-query fallback.
  spanState = spansTruncated ? 'partial' : 'complete'
}

async function loadSpans(
  path: string,
  start: number,
  end: number,
  epoch: number,
  pin: string = snapshotId,
) {
  try {
    const res = await api<XrefSpansResponse>(
      `/api/v1/xref/spans?path=${qs(path)}&start_line=${start}&end_line=${end}` +
        (pin ? `&snapshot_id=${qs(pin)}` : ''),
      { path, window: { start, end }, expectedSnapshot: pin },
    )
    if (epoch !== viewEpoch || currentPath !== path) return
    const spansTruncated = res.spans_truncated === true
    applySpanDecorations(res.spans, res.includes ?? [], start, epoch, spansTruncated)
    if (spansTruncated) {
      appendFilebarNote('symbols truncated')
    }
    if (res.includes_truncated === true) {
      appendFilebarNote('includes truncated (some include links omitted)')
    }
    if (res.spans.some((span) => span.candidates_truncated)) {
      appendFilebarNote('some candidate lists truncated')
    }
  } catch (e) {
    // Decorations are an enhancement: keep the old click fallback usable.
    if (epoch === viewEpoch) {
      if (isSnapshotError(e)) showSnapshotError(e)
      spanState = 'unavailable'
      view.dispatch({ effects: setXrefSpans.of(Decoration.none) })
    }
  }
}

async function openInclude(target: string, line0: number, quoted: boolean) {
  if (!currentPath) return
  const epoch = viewEpoch
  dismissFileHistoryPanel()
  dismissFileBlamePanel()
  dismissFileDiffPanel()
  dismissMountFileBlamePanel()
  dismissMountFileDiffPanel()
  invalidateRelationshipsPanel()
  invalidateRefPreviewPanel()
  // Include resolution is a detail intent: a later symbol click, include
  // click, or navigation must invalidate this response.
  const detail = ++detailEpoch
  xrefEl.replaceChildren(el('div', 'loading', 'Resolving include…'))
  xrefEl.scrollTop = 0
  try {
    const res = await api<IncludeResponse>(
      `/api/v1/include?path=${qs(currentPath)}&line=${line0}&target=${qs(target)}&quoted=${quoted ? 'true' : 'false'}` +
        (snapshotId ? `&snapshot_id=${qs(snapshotId)}` : ''),
    )
    if (epoch !== viewEpoch || detail !== detailEpoch || fileHistoryPanel || fileBlamePanel || fileDiffPanel || mountBlamePanel || mountDiffPanel) return
    if (res.status === 'resolved' && !res.truncated && res.targets.length === 1) {
      await openFile(res.targets[0].path)
      return
    }
    xrefEl.replaceChildren()
    const head = el('div', 'xref-def')
    const status = el('div', `xref-status status-${res.status}`)
    status.textContent = `INCLUDE · ${res.status.toUpperCase()}`
    head.appendChild(status)
    head.appendChild(el('div', 'xref-name', target))
    if (res.targets.length === 0) {
      head.appendChild(el('div', 'xref-empty', 'Include target not found in this snapshot.'))
    } else {
      head.appendChild(el('div', 'xref-title', `Choose a target (${res.targets.length})`))
      if (res.truncated) {
        head.appendChild(
          el('div', 'xref-empty', 'More candidates were truncated; refine the include path.'),
        )
      }
      for (const t of res.targets) {
        const button = el('button', 'xref-target')
        button.append(
          el('span', 'xref-name', t.path),
          el('span', 'xref-target-loc', 'include target'),
        )
        button.onclick = () => {
          if (detail === detailEpoch) void openFile(t.path)
        }
        head.appendChild(button)
      }
    }
    xrefEl.appendChild(head)
  } catch (e) {
    if (epoch === viewEpoch && detail === detailEpoch && !fileHistoryPanel && !fileBlamePanel && !fileDiffPanel && !mountBlamePanel && !mountDiffPanel) {
      if (isSnapshotError(e)) {
        showSnapshotError(e)
        return
      }
      xrefEl.replaceChildren(el('div', 'error', String(e)))
    }
  }
}

type OpenFileResult =
  | { status: 'committed'; fileEpoch: number; detailEpoch: number }
  | { status: 'superseded' }
  | { status: 'failed'; error?: unknown }

interface OpenFileOptions {
  recordHistory?: boolean
  /** Character to put in the URL when the caller does not open an xref panel. */
  recordChar?: number
  /** Explicit keyboard result-row intent that may hand focus to the editor
   * only when this open wins and commits successfully. */
  focusOnCommitted?: KeyboardOpenIntent | null
  /** Pin captured from the result response (exact filename or filename
   * prefix mode). When omitted, the existing loaded-snapshot pin is used. */
  snapshot?: string
  /** Fixed-snapshot selected-symbol context (#106) to display in the file
   * view; omitted/undefined for every pre-existing file open path. */
  symbolLocation?: SymbolLocationContext
  /** #106 selected-symbol entry: fetch the file without mutating the current
   * view until success. Failures return the error to the caller and leave the
   * candidate view intact; ordinary file opens keep their existing behavior. */
  deferViewCommit?: boolean
  /** Additional ownership check for deferred opens (symbol entry token,
   * candidate view, query/mode/pin/row state) evaluated before commit/failure. */
  isStillCurrent?: () => boolean
}

// ---------------------------------------------------------------------------
// #156 fixed-snapshot whole-file literal find (in the open file view)
// ---------------------------------------------------------------------------

class FileFindHttpError extends Error {
  readonly status: number
  readonly code: string
  constructor(message: string, status: number, code: string) {
    super(message)
    this.name = 'FileFindHttpError'
    this.status = status
    this.code = code
  }
}

function fileFindEntryAvailable(): boolean {
  return (
    !snapshotErrorShown &&
    fileFindCapability &&
    currentPath !== null &&
    currentFilePin !== null &&
    snapshotId !== '' &&
    currentFilePin === snapshotId
  )
}

function syncFileFindEntryButtons(): void {
  for (const button of Array.from(
    filebarEl.querySelectorAll<HTMLButtonElement>('.file-find-open'),
  )) {
    button.setAttribute('aria-expanded', String(fileFindPanelOpen))
  }
}

function clearFileFindHighlight(): void {
  view.dispatch({ effects: setFileFindHighlight.of(Decoration.none) })
}

function clearFileFindNavigationNote(): void {
  if (fileFindNoteEl) {
    fileFindNoteEl.hidden = true
    fileFindNoteEl.textContent = ''
  }
}

function setFileFindNavigationNote(message: string): void {
  if (!fileFindNoteEl) return
  fileFindNoteEl.hidden = false
  fileFindNoteEl.textContent = message
}

function syncFileFindLayout(): void {
  viewerEl.dataset.fileFindOpen = fileFindPanelOpen ? 'true' : 'false'
}

function invalidateFileFindForNavigation(
  opts: { keepEntry?: boolean } = {},
): void {
  fileFindToken += 1
  fileFindNavigationToken += 1
  fileFindState = null
  if (fileFindPanelOpen) {
    fileFindPanelOpen = false
    fileFindEl.hidden = true
    fileFindEl.replaceChildren()
    fileFindInputEl = null
    fileFindStatusEl = null
    fileFindResultsEl = null
    fileFindNoteEl = null
  }
  syncFileFindLayout()
  delete fileFindEl.dataset.state
  delete fileFindEl.dataset.outcome
  delete fileFindEl.dataset.count
  delete fileFindEl.dataset.snapshotId
  delete fileFindEl.dataset.path
  delete fileFindEl.dataset.needle
  clearFileFindHighlight()
  if (opts.keepEntry) {
    syncFileFindEntryButtons()
    return
  }
  for (const button of Array.from(
    filebarEl.querySelectorAll<HTMLButtonElement>('.file-find-open'),
  )) {
    button.remove()
  }
}

function closeFileFindPanel(returnFocus: boolean): void {
  const wasOpen = fileFindPanelOpen
  fileFindToken += 1
  fileFindNavigationToken += 1
  fileFindState = null
  fileFindPanelOpen = false
  syncFileFindLayout()
  clearFileFindHighlight()
  fileFindEl.hidden = true
  fileFindEl.replaceChildren()
  fileFindInputEl = null
  fileFindStatusEl = null
  fileFindResultsEl = null
  fileFindNoteEl = null
  delete fileFindEl.dataset.state
  delete fileFindEl.dataset.outcome
  delete fileFindEl.dataset.count
  delete fileFindEl.dataset.snapshotId
  delete fileFindEl.dataset.path
  delete fileFindEl.dataset.needle
  syncFileFindEntryButtons()
  if (returnFocus && wasOpen) {
    const entry = filebarEl.querySelector<HTMLButtonElement>('.file-find-open')
    if (entry && !entry.disabled) entry.focus()
  }
}

function buildFileFindPanel(): void {
  fileFindEl.replaceChildren()
  const head = el('div', 'file-find-head')
  head.appendChild(el('div', 'file-find-title', 'Find in file'))
  head.appendChild(
    el(
      'span',
      'file-find-scope',
      'Literal, case-sensitive search across the entire pinned file',
    ),
  )
  const close = el('button', 'file-find-close', 'Close')
  close.type = 'button'
  close.setAttribute('aria-label', 'Close find in file')
  close.onclick = () => closeFileFindPanel(true)
  head.appendChild(close)
  fileFindEl.appendChild(head)

  const form = el('form', 'file-find-form')
  const input = el('input', 'file-find-input') as HTMLInputElement
  input.type = 'text'
  input.autocomplete = 'off'
  input.spellcheck = false
  input.setAttribute('aria-label', 'Literal text to find in file')
  input.placeholder = 'Literal text (single line, no trim)'
  const submit = el('button', 'file-find-submit', 'Find') as HTMLButtonElement
  submit.type = 'submit'
  form.append(input, submit)
  form.addEventListener('submit', (event) => {
    event.preventDefault()
    submitFileFind()
  })
  input.addEventListener('input', () => resetFileFindResultsForInputChange())
  fileFindEl.appendChild(form)

  const status = el('div', 'file-find-status', 'Press Enter to search the pinned file.')
  status.setAttribute('role', 'status')
  status.setAttribute('aria-live', 'polite')
  const results = el('div', 'file-find-results')
  const note = el('div', 'file-find-note')
  note.hidden = true
  fileFindEl.append(status, results, note)
  if (!fileFindEscapeListenerBound) {
    fileFindEscapeListenerBound = true
    fileFindEl.addEventListener('keydown', (event) => {
      if (event.key === 'Escape') {
        event.preventDefault()
        event.stopPropagation()
        closeFileFindPanel(true)
      }
    })
  }
  fileFindInputEl = input
  fileFindStatusEl = status
  fileFindResultsEl = results
  fileFindNoteEl = note
}

function openOrFocusFileFindPanel(): void {
  if (!fileFindEntryAvailable()) return
  if (!fileFindPanelOpen) {
    fileFindPanelOpen = true
    fileFindEl.hidden = false
    syncFileFindLayout()
    if (!fileFindEl.querySelector('.file-find-form')) buildFileFindPanel()
    delete fileFindEl.dataset.state
    delete fileFindEl.dataset.outcome
    delete fileFindEl.dataset.count
    fileFindEl.dataset.snapshotId = currentFilePin ?? ''
    fileFindEl.dataset.path = currentPath ?? ''
    syncFileFindEntryButtons()
  }
  fileFindInputEl?.focus()
}

function resetFileFindResultsForInputChange(): void {
  fileFindToken += 1
  fileFindNavigationToken += 1
  fileFindState = null
  clearFileFindHighlight()
  delete fileFindEl.dataset.outcome
  delete fileFindEl.dataset.count
  fileFindEl.dataset.state = 'idle'
  if (fileFindResultsEl) fileFindResultsEl.replaceChildren()
  clearFileFindNavigationNote()
  if (fileFindStatusEl) {
    fileFindStatusEl.className = 'file-find-status'
    fileFindStatusEl.removeAttribute('aria-busy')
    fileFindStatusEl.removeAttribute('data-outcome')
    fileFindStatusEl.textContent = 'Press Enter to search the pinned file.'
  }
}

function fileFindUtf8Length(value: string): number {
  return new TextEncoder().encode(value).length
}

function validateFileFindLiteral(value: string): string | null {
  if (value.includes('\u0000') || value.includes('\r') || value.includes('\n')) {
    return 'literal must be a single line without NUL, CR or LF'
  }
  if (fileFindUtf8Length(value) > 4096) {
    return 'literal exceeds 4096 UTF-8 bytes'
  }
  return null
}

function applyFileFindError(
  state: FileFindState,
  kind: string,
  httpStatus: number | undefined,
  code: string | undefined,
  message: string,
): void {
  state.phase = 'error'
  state.errorKind = kind
  state.errorCode = code
  state.httpStatus = httpStatus
  state.entries = []
  state.activeIndex = null
  state.outcome = undefined
  fileFindEl.dataset.state = 'error'
  delete fileFindEl.dataset.outcome
  delete fileFindEl.dataset.count
  clearFileFindNavigationNote()
  if (fileFindResultsEl) fileFindResultsEl.replaceChildren()
  if (fileFindStatusEl) {
    fileFindStatusEl.className = 'file-find-status'
    fileFindStatusEl.removeAttribute('aria-busy')
    fileFindStatusEl.removeAttribute('data-outcome')
    const errorEl = el('div', 'file-find-error', message)
    errorEl.setAttribute('role', 'alert')
    errorEl.dataset.errorKind = kind
    if (code !== undefined) errorEl.dataset.errorCode = code
    if (httpStatus !== undefined) errorEl.dataset.httpStatus = String(httpStatus)
    fileFindStatusEl.replaceChildren(errorEl)
  }
}

function parseFileFindResponse(
  raw: unknown,
  pin: string,
  path: string,
  needle: string,
):
  | { response: FileFindResponse }
  | { errorKind: 'snapshot_mismatch' | 'invalid_response'; message: string } {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    return {
      errorKind: 'invalid_response',
      message: 'Find response was not a JSON object; no results are shown.',
    }
  }
  const body = raw as Record<string, unknown>
  if (body.snapshot_id !== pin) {
    return {
      errorKind: 'snapshot_mismatch',
      message:
        'Find response snapshot_id does not match the pinned file snapshot; no results are shown and no fallback or re-pin was attempted.',
    }
  }
  const keys = Object.keys(body).sort()
  if (
    keys.join(',') !==
      'entries,limit,needle,outcome,path,snapshot_id,work' ||
    body.path !== path ||
    body.needle !== needle ||
    body.limit !== 20 ||
    (body.outcome !== 'complete' &&
      body.outcome !== 'truncated' &&
      body.outcome !== 'budget_exhausted') ||
    !Array.isArray(body.entries) ||
    body.entries.length > 20
  ) {
    return {
      errorKind: 'invalid_response',
      message:
        'Find response did not match the requested pin/path/needle/limit/outcome contract; no results are shown.',
    }
  }
  const needleUtf16 = needle.length
  const needleBytes = fileFindUtf8Length(needle)
  const entries: FileFindEntry[] = []
  for (const rawEntry of body.entries) {
    if (!rawEntry || typeof rawEntry !== 'object' || Array.isArray(rawEntry)) {
      return { errorKind: 'invalid_response', message: 'Find response entry is not an object.' }
    }
    const entry = rawEntry as Record<string, unknown>
    const entryKeys = Object.keys(entry).sort().join(',')
    if (entryKeys !== 'byte_end,byte_start,character,end_character,end_line,line') {
      return { errorKind: 'invalid_response', message: 'Find response entry fields are invalid.' }
    }
    const values = [
      entry.line,
      entry.character,
      entry.end_line,
      entry.end_character,
      entry.byte_start,
      entry.byte_end,
    ]
    if (
      values.some((value) => typeof value !== 'number' || !Number.isInteger(value) || value < 0) ||
      entry.end_line !== entry.line ||
      (entry.end_character as number) < (entry.character as number) ||
      (entry.byte_end as number) < (entry.byte_start as number) ||
      (entry.end_character as number) - (entry.character as number) !== needleUtf16 ||
      (entry.byte_end as number) - (entry.byte_start as number) !== needleBytes
    ) {
      return {
        errorKind: 'invalid_response',
        message: 'Find response entry coordinates are invalid for the literal needle.',
      }
    }
    entries.push({
      line: entry.line as number,
      character: entry.character as number,
      end_line: entry.end_line as number,
      end_character: entry.end_character as number,
      byte_start: entry.byte_start as number,
      byte_end: entry.byte_end as number,
    })
  }
  if (body.outcome === 'truncated' && entries.length !== 20) {
    return {
      errorKind: 'invalid_response',
      message: 'Truncated find response must contain the default Top-K entries.',
    }
  }
  const rawWork = body.work
  if (!rawWork || typeof rawWork !== 'object' || Array.isArray(rawWork)) {
    return { errorKind: 'invalid_response', message: 'Find response work accounting is missing.' }
  }
  const work = rawWork as Record<string, unknown>
  const workKeys = Object.keys(work).sort().join(',')
  if (
    workKeys !==
      'algorithm,bytes_read,bytes_scanned,entries_returned,files_read,files_scanned,matches_seen,scan_budget_bytes' ||
    typeof work.algorithm !== 'string' ||
    work.algorithm.length === 0 ||
    work.scan_budget_bytes !== 8388608 ||
    work.entries_returned !== entries.length ||
    work.files_read !== 1 ||
    work.files_scanned !== 1
  ) {
    return { errorKind: 'invalid_response', message: 'Find response work accounting is invalid.' }
  }
  for (const key of [
    'bytes_read',
    'bytes_scanned',
    'matches_seen',
    'entries_returned',
  ] as const) {
    const value = work[key]
    if (typeof value !== 'number' || !Number.isInteger(value) || value < 0) {
      return { errorKind: 'invalid_response', message: 'Find response work counters are invalid.' }
    }
  }
  if (
    (work.bytes_scanned as number) > (work.bytes_read as number) ||
    (work.bytes_read as number) > 8388608 ||
    (work.matches_seen as number) < entries.length ||
    (body.outcome === 'truncated' && (work.matches_seen as number) !== 21) ||
    (body.outcome === 'complete' && (work.matches_seen as number) !== entries.length)
  ) {
    return { errorKind: 'invalid_response', message: 'Find response work counters are inconsistent.' }
  }
  return {
    response: {
      snapshot_id: pin,
      path,
      needle,
      limit: 20,
      entries,
      outcome: body.outcome as FileLiteralOutcome,
      work: work as unknown as FileFindWork,
    },
  }
}

function renderFileFindSuccess(state: FileFindState, response: FileFindResponse): void {
  state.phase = 'success'
  state.outcome = response.outcome
  state.entries = response.entries
  state.activeIndex = null
  const entries = response.entries
  const count = entries.length
  fileFindEl.dataset.state = 'success'
  fileFindEl.dataset.outcome = response.outcome
  fileFindEl.dataset.count = String(count)
  clearFileFindNavigationNote()
  if (fileFindStatusEl) {
    fileFindStatusEl.className =
      `file-find-status file-find-outcome file-find-outcome-${response.outcome}`
    fileFindStatusEl.removeAttribute('aria-busy')
    fileFindStatusEl.dataset.outcome = response.outcome
    let summary: string
    if (response.outcome === 'complete') {
      summary = `complete · ${count} match${count === 1 ? '' : 'es'} returned from the entirely scanned pinned file`
    } else if (response.outcome === 'truncated') {
      summary = `truncated · first ${count} matches returned; more matches exist (not all results)`
    } else if (count === 0) {
      summary = 'budget_exhausted · partial result — no matches in the scanned prefix; results may exist beyond the fixed 8 MiB scan budget (not a no-match answer)'
    } else {
      summary = `budget_exhausted · partial results — ${count} match${count === 1 ? '' : 'es'} returned; more matches may exist beyond the fixed 8 MiB scan budget`
    }
    fileFindStatusEl.textContent = summary
  }
  if (!fileFindResultsEl) return
  fileFindResultsEl.replaceChildren()
  if (response.outcome === 'complete' && count === 0) {
    fileFindResultsEl.appendChild(
      el('div', 'file-find-empty', 'No literal matches in the pinned file.'),
    )
  }
  if (response.outcome === 'budget_exhausted' && count === 0) {
    fileFindResultsEl.appendChild(
      el(
        'div',
        'file-find-partial-empty',
        'No matches in the scanned prefix; this is a partial result, not a no-match answer.',
      ),
    )
  }
  entries.forEach((entry, index) => {
    const row = el('button', 'file-find-hit') as HTMLButtonElement
    row.type = 'button'
    row.dataset.index = String(index)
    row.dataset.snapshotId = state.snapshotId
    row.dataset.path = state.path
    row.dataset.needle = state.needle
    row.dataset.line = String(entry.line)
    row.dataset.character = String(entry.character)
    row.dataset.endLine = String(entry.end_line)
    row.dataset.endCharacter = String(entry.end_character)
    row.dataset.byteStart = String(entry.byte_start)
    row.dataset.byteEnd = String(entry.byte_end)
    row.textContent = `Line ${entry.line + 1} · UTF-16 ${entry.character}–${entry.end_character} · bytes ${entry.byte_start}–${entry.byte_end}`
    row.setAttribute(
      'aria-label',
      `Match ${index + 1} of ${count} at line ${entry.line + 1}, UTF-16 character ${entry.character} to ${entry.end_character}`,
    )
    row.onclick = () => void selectFileFindResult(index, row, state.token)
    fileFindResultsEl!.appendChild(row)
  })
}

function fileFindRequestStillCurrent(
  token: number,
  state: FileFindState,
  pin: string,
  path: string,
): boolean {
  // Query ownership is independent from the transient same-file window reload
  // fields (currentPath/currentFilePin are nulled while an openFile fetch is
  // in flight). Different file/search/mode/Back/snapshot invalidation clears
  // fileFindState and bumps fileFindToken, while same-file window replacement
  // preserves this identity so a valid fixed-pin/path/query response is
  // rendered/kept rather than silently dropped while leaving loading forever.
  return (
    fileFindPanelOpen &&
    fileFindState === state &&
    fileFindToken === token &&
    state.token === token &&
    state.path === path &&
    state.snapshotId === pin &&
    snapshotId === pin
  )
}

async function requestFileFind(
  pin: string,
  path: string,
  needle: string,
): Promise<unknown> {
  const url =
    `${API_BASE}/api/v1/file/find?snapshot_id=${qs(pin)}` +
    `&path=${qs(path)}&needle=${qs(needle)}`
  const response = await fetch(url)
  let body: unknown = null
  try {
    body = await response.json()
  } catch {
    body = null
  }
  if (!response.ok) {
    const object =
      body && typeof body === 'object' && !Array.isArray(body)
        ? (body as { error?: unknown; code?: unknown })
        : {}
    const message =
      typeof object.error === 'string' && object.error.length > 0
        ? object.error
        : `HTTP ${response.status}`
    const code =
      typeof object.code === 'string' && object.code.length > 0
        ? object.code
        : 'http_error'
    throw new FileFindHttpError(message, response.status, code)
  }
  return body
}

function submitFileFind(): void {
  if (!fileFindPanelOpen) return
  const value = fileFindInputEl?.value ?? ''
  fileFindToken += 1
  fileFindNavigationToken += 1
  const token = fileFindToken
  fileFindState = null
  clearFileFindHighlight()
  clearFileFindNavigationNote()
  if (fileFindResultsEl) fileFindResultsEl.replaceChildren()
  delete fileFindEl.dataset.outcome
  delete fileFindEl.dataset.count
  if (fileFindStatusEl) {
    fileFindStatusEl.className = 'file-find-status'
    fileFindStatusEl.removeAttribute('aria-busy')
    fileFindStatusEl.removeAttribute('data-outcome')
    fileFindStatusEl.textContent = ''
  }
  if (!fileFindEntryAvailable()) {
    const state: FileFindState = {
      token,
      snapshotId: currentFilePin ?? '',
      path: currentPath ?? '',
      needle: value,
      phase: 'error',
      entries: [],
      activeIndex: null,
    }
    fileFindState = state
    fileFindEl.dataset.state = 'error'
    applyFileFindError(
      state,
      'unavailable',
      undefined,
      'file_find_unavailable',
      'Find in file is unavailable without capabilities.features.file_literal_find and a valid fixed snapshot pin; no request was sent.',
    )
    return
  }
  if (value.length === 0) {
    fileFindState = null
    fileFindEl.dataset.state = 'idle'
    if (fileFindStatusEl) {
      fileFindStatusEl.textContent = 'Enter a non-empty single-line literal to find.'
    }
    return
  }
  const invalidReason = validateFileFindLiteral(value)
  if (invalidReason) {
    const state: FileFindState = {
      token,
      snapshotId: currentFilePin ?? '',
      path: currentPath ?? '',
      needle: value,
      phase: 'error',
      entries: [],
      activeIndex: null,
    }
    fileFindState = state
    fileFindEl.dataset.state = 'error'
    applyFileFindError(
      state,
      'invalid_input',
      undefined,
      'invalid_input',
      `Invalid literal: ${invalidReason}. No request was sent.`,
    )
    return
  }
  const pin = currentFilePin as string
  const path = currentPath as string
  const needle = value
  const state: FileFindState = {
    token,
    snapshotId: pin,
    path,
    needle,
    phase: 'loading',
    entries: [],
    activeIndex: null,
  }
  fileFindState = state
  fileFindEl.dataset.state = 'loading'
  fileFindEl.dataset.snapshotId = pin
  fileFindEl.dataset.path = path
  fileFindEl.dataset.needle = needle
  if (fileFindStatusEl) {
    fileFindStatusEl.className = 'file-find-status file-find-loading'
    fileFindStatusEl.removeAttribute('data-outcome')
    fileFindStatusEl.setAttribute('aria-busy', 'true')
    fileFindStatusEl.textContent = 'Searching the entire pinned file…'
  }
  void (async () => {
    try {
      const raw = await requestFileFind(pin, path, needle)
      if (!fileFindRequestStillCurrent(token, state, pin, path)) return
      const parsed = parseFileFindResponse(raw, pin, path, needle)
      if ('errorKind' in parsed) {
        applyFileFindError(
          state,
          parsed.errorKind,
          undefined,
          parsed.errorKind,
          parsed.message,
        )
        return
      }
      renderFileFindSuccess(state, parsed.response)
    } catch (error) {
      if (!fileFindRequestStillCurrent(token, state, pin, path)) return
      if (error instanceof FileFindHttpError) {
        if (error.status === 409 && error.code === 'file_content_unavailable') {
          applyFileFindError(
            state,
            'content_unavailable',
            409,
            error.code,
            `File content is unavailable for exact literal search (${error.message}). This is not a no-match result.`,
          )
        } else if (error.status === 409 && error.code === 'snapshot_mismatch') {
          applyFileFindError(
            state,
            'snapshot_mismatch',
            409,
            error.code,
            `Snapshot mismatch (${error.message}). No fallback, retry or re-pin was attempted.`,
          )
        } else if (error.status === 409) {
          applyFileFindError(
            state,
            'conflict',
            409,
            error.code,
            `File find conflict (${error.code}): ${error.message}. No fallback was attempted.`,
          )
        } else if (error.status === 404) {
          applyFileFindError(
            state,
            'not_found',
            404,
            error.code,
            `File not found in the pinned snapshot (${error.message}). No fallback to another file or snapshot was attempted.`,
          )
        } else if (error.status === 400) {
          applyFileFindError(
            state,
            'bad_request',
            400,
            error.code,
            `Invalid find request (${error.message}).`,
          )
        } else if (error.status === 500) {
          applyFileFindError(
            state,
            'internal',
            500,
            error.code,
            `File find failed (${error.message}).`,
          )
        } else {
          applyFileFindError(
            state,
            'http_error',
            error.status,
            error.code,
            `File find failed with HTTP ${error.status} (${error.message}).`,
          )
        }
      } else {
        applyFileFindError(
          state,
          'network_error',
          undefined,
          undefined,
          `File find failed: ${String(error)}. The file view and URL were left unchanged.`,
        )
      }
    }
  })()
}

function locateFileFindMatch(
  entry: FileFindEntry,
  needle: string,
): { from: number; to: number } | null {
  if (
    !currentPath ||
    !currentFilePin ||
    !snapshotId ||
    currentFilePin !== snapshotId
  ) {
    return null
  }
  if (entry.end_line !== entry.line) return null
  const relative = entry.line - currentStartLine
  if (
    !Number.isInteger(relative) ||
    relative < 0 ||
    relative >= view.state.doc.lines
  ) {
    return null
  }
  const line = view.state.doc.line(relative + 1)
  if (
    !Number.isInteger(entry.character) ||
    !Number.isInteger(entry.end_character) ||
    entry.character < 0 ||
    entry.end_character > line.text.length ||
    entry.character >= entry.end_character
  ) {
    return null
  }
  // UTF-16 code-unit offsets match JS string indices and CodeMirror doc
  // positions. Verify the literal bytes/units at the returned coordinates
  // actually equal the needle before drawing any highlight (never silently
  // clamp to an unrelated glyph or claim a stale window's match).
  if (line.text.slice(entry.character, entry.end_character) !== needle) {
    return null
  }
  return {
    from: line.from + entry.character,
    to: line.from + entry.end_character,
  }
}

function applyFileFindHighlight(
  entry: FileFindEntry,
  needle: string,
  opts: { scroll?: boolean } = {},
): boolean {
  const located = locateFileFindMatch(entry, needle)
  if (!located) {
    clearFileFindHighlight()
    return false
  }
  view.dispatch({
    effects: setFileFindHighlight.of(
      Decoration.set([
        Decoration.mark({ class: 'file-find-match' }).range(
          located.from,
          located.to,
        ),
      ]),
    ),
  })
  if (opts.scroll !== false) {
    view.dispatch({
      effects: EditorView.scrollIntoView(located.from, { y: 'center' }),
    })
  }
  return true
}

function reapplyActiveFileFindHighlight(): void {
  const state = fileFindState
  if (
    !fileFindPanelOpen ||
    !state ||
    state.phase !== 'success' ||
    state.activeIndex === null
  ) {
    return
  }
  const entry = state.entries[state.activeIndex]
  if (!entry) return
  // Passive decoration only: a non-Find navigation (same-file window reload,
  // Outline jump, scroll etc.) must keep its own selection/scroll/focus.
  applyFileFindHighlight(entry, state.needle, { scroll: false })
}

async function selectFileFindResult(
  index: number,
  row: HTMLButtonElement,
  token: number,
): Promise<void> {
  const state = fileFindState
  if (
    !state ||
    state.phase !== 'success' ||
    !fileFindPanelOpen ||
    fileFindToken !== token ||
    state.token !== token
  ) {
    return
  }
  if (
    state.path !== currentPath ||
    state.snapshotId !== currentFilePin ||
    state.snapshotId !== snapshotId
  ) {
    return
  }
  const entry = state.entries[index]
  if (!entry) return
  const navigationToken = ++fileFindNavigationToken
  // Every explicit Find selection/current-window jump is a reading intent: it
  // cancels any older pending deferred file open (Find or symbol location).
  viewNavigationSeq += 1
  clearFileFindHighlight()
  state.activeIndex = index
  if (fileFindResultsEl) {
    for (const button of Array.from(
      fileFindResultsEl.querySelectorAll<HTMLButtonElement>('.file-find-hit'),
    )) {
      const active = button === row
      button.classList.toggle('file-find-hit-active', active)
      if (active) button.setAttribute('aria-current', 'true')
      else button.removeAttribute('aria-current')
    }
  }
  clearFileFindNavigationNote()
  const pin = state.snapshotId
  const path = state.path
  const needle = state.needle
  const stateToken = token
  if (locateFileFindMatch(entry, needle)) {
    if (
      fileFindState !== state ||
      fileFindToken !== stateToken ||
      fileFindNavigationToken !== navigationToken
    ) {
      return
    }
    applyFileFindHighlight(entry, needle)
    return
  }
  // The target line is already loaded in the current window but the literal
  // at the returned coordinates did not match. Do not reload the same window
  // (which would rewrite the URL) or fabricate a highlight: report the
  // mismatch in the Find panel and leave the view untouched.
  const relativeWindowLine = entry.line - currentStartLine
  if (
    Number.isInteger(relativeWindowLine) &&
    relativeWindowLine >= 0 &&
    relativeWindowLine < view.state.doc.lines
  ) {
    setFileFindNavigationNote(
      'The returned coordinates did not match the literal text in the loaded window; no highlight was applied.',
    )
    return
  }
  const stillCurrent = (): boolean =>
    fileFindPanelOpen &&
    fileFindState === state &&
    fileFindToken === stateToken &&
    state.token === stateToken &&
    fileFindNavigationToken === navigationToken &&
    currentPath === path &&
    currentFilePin === pin &&
    snapshotId === pin
  const opened = await openFile(path, entry.line, undefined, {
    snapshot: pin,
    deferViewCommit: true,
    isStillCurrent: stillCurrent,
    recordHistory: false,
  })
  if (!stillCurrent()) return
  if (opened.status === 'committed') {
    if (
      fileFindState !== state ||
      state.token !== stateToken ||
      state.activeIndex !== index
    ) {
      return
    }
    if (!applyFileFindHighlight(entry, needle)) {
      setFileFindNavigationNote(
        'Loaded the target window, but the returned coordinates did not match the literal text in it; no highlight was applied.',
      )
    }
  } else if (opened.status === 'failed') {
    setFileFindNavigationNote(
      `Could not load the target window (${String(opened.error ?? 'error')}); no highlight was applied. The current file view was left unchanged.`,
    )
  }
}

/**
 * Open a file. With a target line, load a bounded window around it and
 * remember its absolute start; without one, start at the beginning.
 */
async function openFile(
  path: string,
  targetLine0?: number,
  targetChar?: number,
  opts: OpenFileOptions = {},
): Promise<OpenFileResult> {
  const requestedPin = opts.snapshot ?? snapshotId
  if (!requestedPin) {
    showSnapshotError(new SnapshotError('snapshot not initialized'))
    return { status: 'failed' }
  }
  // Every openFile (same-file Outline/permalink/reload or cross-file) is a new
  // reading navigation intent. Older deferred commits must verify ownership.
  const navigationSeq = ++viewNavigationSeq
  const deferred = opts.deferViewCommit === true
  const sameFileForFind =
    currentPath === path &&
    currentFilePin === requestedPin &&
    fileFindState !== null &&
    fileFindState.path === path &&
    fileFindState.snapshotId === requestedPin
  let epoch = viewEpoch
  let detail = detailEpoch
  if (!deferred) {
    if (!sameFileForFind) invalidateFileFindForNavigation()
    else clearFileFindHighlight()
    restoreNormalStats()
    epoch = ++viewEpoch
    detail = ++detailEpoch
    invalidatePathPrefixSearch()
    invalidateLiteralPagedSearch()
    // Old content may still be on screen until the new file arrives; it must
    // not accept clicks that would use the new request's coordinates.
    currentPath = null
    currentFilePin = null
    currentEndLine = 0
    currentBlameTailKnown = false
    clearXref()
    clearSpanDecorations()
  }
  try {
    const fetchFile = async (start: number, end: number) => {
      const res = await api<FileResponse>(
        `/api/v1/file?path=${qs(path)}&start_line=${start}&end_line=${end}` +
          `&snapshot_id=${qs(requestedPin)}`,
        {
          path,
          window: { start, end },
          expectedSnapshot: requestedPin,
        },
      )
      if (res.lines.length !== res.end_line - res.start_line) {
        throw new SnapshotError('file response line count does not match its window')
      }
      return res
    }

    // Load the whole bounded file page first. The old line-200 window made
    // every deep link hide all preceding lines with no way to reach them.
    let res = await fetchFile(0, FULL_FILE_WINDOW)
    let targetLine = targetLine0
    if (targetLine !== undefined) {
      if (targetLine >= res.total_lines) {
        // A stale/short file or an oversized URL must clamp, not reload the
        // same invalid window forever.
        targetLine = Math.max(0, res.total_lines - 1)
      }
      // Clamp first, then load exactly one bounded window covering the target.
      // Large-file deep links must not first commit a window that cannot
      // contain the clamped line and then reopen it.
      if (targetLine >= res.end_line && res.end_line < res.total_lines) {
        const start = Math.max(0, targetLine - WINDOW_BEFORE)
        res = await fetchFile(start, start + WINDOW_SIZE)
        if (targetLine >= res.total_lines) {
          targetLine = Math.max(0, res.total_lines - 1)
        }
      }
    }
    if (deferred) {
      if (navigationSeq !== viewNavigationSeq || epoch !== viewEpoch) {
        return { status: 'superseded' }
      }
      if (!(opts.isStillCurrent?.() ?? false)) return { status: 'superseded' }
      if (!sameFileForFind) invalidateFileFindForNavigation()
      else clearFileFindHighlight()
      // Selected-symbol file opens commit the view only after the file fetch
      // succeeds; failures leave the candidate list, row state, URL/history,
      // stats and candidate ownership untouched.
      restoreNormalStats()
      epoch = ++viewEpoch
      detail = ++detailEpoch
      invalidatePathPrefixSearch()
      invalidateLiteralPagedSearch()
      currentPath = null
      currentFilePin = null
      currentEndLine = 0
      currentBlameTailKnown = false
      clearXref()
      clearSpanDecorations()
    } else if (epoch !== viewEpoch) {
      return { status: 'superseded' }
    }
    // Evaluate focus handoff before show('editor') hides #results (which
    // would otherwise blur the origin row and change activeElement). Only
    // the explicit keyboard result intent, still focused on its current-batch
    // row, and still the winning epoch may focus the editor.
    const focusRow = opts.focusOnCommitted?.row ?? null
    const shouldFocusEditor =
      focusRow !== null &&
      epoch === viewEpoch &&
      focusRow.isConnected &&
      resultsEl.contains(focusRow) &&
      !resultsEl.hidden &&
      focusRow.dataset.resultBatch === String(resultBatch) &&
      document.activeElement === focusRow
    currentPath = path
    currentFilePin = requestedPin
    currentStartLine = res.start_line
    currentEndLine = res.end_line
    const reachedFileSplitEnd = res.end_line === res.total_lines
    const trailingSyntheticEmpty =
      reachedFileSplitEnd &&
      res.lines.length > 0 &&
      res.lines[res.lines.length - 1] === ''
    currentBlameEndLine = trailingSyntheticEmpty ? res.end_line - 1 : res.end_line
    currentBlameTailKnown = reachedFileSplitEnd
    currentTotalLines = res.total_lines
    gutterOffset = res.start_line
    show('editor')
    renderFilebar(path, res.start_line, res.end_line, res.total_lines)
    renderSymbolLocationContext(opts.symbolLocation ?? null)
    void loadOutline(path, epoch, requestedPin)
    view.dispatch({
      changes: {
        from: 0,
        to: view.state.doc.length,
        insert: res.lines
          .map((line) => line.replace(/\r+$/, ''))
          .join('\n'),
      },
      effects: [
        langCompartment.reconfigure(langExt(res.lang)),
        setFileFindHighlight.of(Decoration.none),
      ],
    })
    const urlChar = opts.recordChar ?? targetChar
    const state = fileUrlState(
      path,
      (targetLine !== undefined ? targetLine : 0) + 1,
      urlChar !== undefined ? urlChar + 1 : undefined,
      requestedPin,
    )
    if (opts.recordHistory !== false) {
      recordState(state, 'push')
    } else {
      // Normalize refresh/history URLs in place: non-integer values are
      // dropped, an out-of-range line is clamped to the current EOF.
      recordState(state, 'replace')
    }
    if (targetLine !== undefined) {
      scrollToAbsolute(targetLine)
      if (targetChar !== undefined) {
        void showXref(targetLine, targetChar, epoch, false)
      }
    }
    if (sameFileForFind && fileFindPanelOpen) reapplyActiveFileFindHighlight()
    if (shouldFocusEditor) view.focus()
    void loadSpans(path, res.start_line, res.end_line, epoch, requestedPin)
    return { status: 'committed', fileEpoch: epoch, detailEpoch: detail }
  } catch (e) {
    if (deferred) {
      if (navigationSeq !== viewNavigationSeq || epoch !== viewEpoch) {
        return { status: 'superseded' }
      }
      if (!(opts.isStillCurrent?.() ?? false)) return { status: 'superseded' }
      return { status: 'failed', error: e }
    }
    if (epoch !== viewEpoch) return { status: 'superseded' }
    if (isSnapshotError(e)) {
      showSnapshotError(e)
      return { status: 'failed' }
    }
    resultsEl.replaceChildren(el('div', 'error', String(e)))
    show('results')
    return { status: 'failed' }
  }
}

/** Scroll to an absolute 0-based source line, reopening the window if needed. */
function scrollToAbsolute(line0: number, smooth = false) {
  if (line0 < 0 || line0 >= currentTotalLines) return
  const rel1 = line0 - currentStartLine + 1
  if (rel1 < 1 || rel1 > view.state.doc.lines) {
    // Outside the loaded window: reload centered on the target.
    if (currentPath) void openFile(currentPath, line0, undefined, { recordHistory: false })
    return
  }
  const l = view.state.doc.line(rel1)
  if (smooth) {
    const coords = view.coordsAtPos(l.from)
    if (coords) {
      view.dispatch({ selection: { anchor: l.from } })
      const scroller = view.scrollDOM
      const rect = scroller.getBoundingClientRect()
      const delta = (coords.top + coords.bottom) / 2 - (rect.top + rect.height / 2)
      scroller.scrollTo({
        top: Math.max(0, scroller.scrollTop + delta),
        behavior: 'smooth',
      })
      return
    }
  }
  view.dispatch({
    selection: { anchor: l.from },
    effects: EditorView.scrollIntoView(l.from, { y: 'center' }),
  })
}

// ---------------------------------------------------------------------------
// Cross references
// ---------------------------------------------------------------------------

function invalidateTreeDescendantPanel() {
  treeDescendantToken += 1
  treeDescendantPanel = null
  if (xrefEl.querySelector('.tree-descendant-panel')) {
    xrefEl.replaceChildren(el('div', 'xref-empty', 'Cross references appear here.'))
    xrefEl.scrollTop = 0
  }
}

function invalidateRelationshipsPanel() {
  relationshipsToken += 1
  relationshipsPanel = null
  const panel = xrefEl.querySelector<HTMLElement>('.xref-relationships-panel')
  if (panel) panel.remove()
  // Navigation/panel swaps that close single-hop evidence also close the
  // independent #297 neighborhood panel; each keeps its own token/state.
  invalidateRelationshipNeighborhoodPanel()
}

/** A discarded relationship response must release the local panel identity
 * even if its DOM was detached by a path that did not explicitly invalidate. */
function clearStaleRelationshipsRequest(state: RelationshipsPanelState) {
  if (
    relationshipsPanel?.token === state.token &&
    relationshipsPanel.panel === state.panel
  ) {
    relationshipsToken += 1
    relationshipsPanel = null
  }
}

/** Independent #297 panel invalidation. It never mutates #129 state or the
 * rendered file/symbol head and does not increment view/detail epochs. */
function invalidateRelationshipNeighborhoodPanel() {
  relationshipNeighborhoodToken += 1
  relationshipNeighborhoodPanel = null
  const panel = xrefEl.querySelector<HTMLElement>(
    '.xref-neighborhood-panel',
  )
  if (panel) panel.remove()
}

/** A discarded neighborhood response must release its local panel identity
 * even if the DOM was detached without an explicit invalidation path. */
function clearStaleRelationshipNeighborhoodRequest(
  state: RelationshipNeighborhoodPanelState,
) {
  if (
    relationshipNeighborhoodPanel?.token === state.token &&
    relationshipNeighborhoodPanel.panel === state.panel
  ) {
    relationshipNeighborhoodToken += 1
    relationshipNeighborhoodPanel = null
  }
}

function invalidateRefPreviewPanel() {
  refPreviewToken += 1
  refPreviewPanel = null
  const panel = xrefEl.querySelector<HTMLElement>(
    '.xref-source-preview-panel, .xref-ref-preview-panel, .xref-location-preview-panel',
  )
  if (panel) panel.remove()
}

function sourcePreviewPrefix(kind: SourcePreviewKind): string {
  return kind === 'definition'
    ? 'xref-location-preview'
    : 'xref-ref-preview'
}

function sourcePreviewClasses(
  kind: SourcePreviewKind,
  suffix: string,
): string {
  return `${sourcePreviewPrefix(kind)}-${suffix} xref-source-preview-${suffix}`
}

function locationPreviewKey(
  symbolId: number,
  loc: TargetLocation,
  role: string,
): string {
  return [
    symbolId,
    loc.path,
    loc.start_line,
    loc.start_character,
    loc.end_line,
    loc.end_character,
    role,
  ].join('\n')
}

function previewStartLabel(kind: SourcePreviewKind, role: string): string {
  if (kind === 'reference') return 'reference start'
  return `${role || 'location'} start`
}

function previewStartLineLabel(kind: SourcePreviewKind, role: string): string {
  if (kind === 'reference') return 'Reference start line'
  const name = role || 'location'
  return `${name.charAt(0).toUpperCase()}${name.slice(1)} start line`
}

function clearStaleRefPreviewRequest(state: RefPreviewState) {
  if (
    refPreviewPanel?.token === state.token &&
    refPreviewPanel.panel === state.panel
  ) {
    refPreviewToken += 1
    refPreviewPanel = null
  }
}

function referenceOccurrenceKey(r: RefLocation): string {
  return typeof r.start_byte === 'number' && typeof r.end_byte === 'number'
    ? `${r.path}\n${r.start_byte}\n${r.end_byte}`
    : `${r.path}\n${r.start_line}\n${r.start_character}\n${r.end_line}\n${r.end_character}`
}

/** A discarded directory-history page response must release its in-flight
 * flags even when the panel was already detached/replaced. Keeping a local
 * session state clean prevents unrelated right-panel swaps from leaving a
 * permanent inFlight/restarting guard. */
function clearStaleDirectoryHistoryPageSession(
  session: DirectoryHistoryPageSession,
) {
  session.inFlight = false
  session.restarting = false
}

/** A right-panel replacement supersedes an open/pending directory-history
 * panel without touching viewEpoch/detailEpoch or search state. */
function dismissDirectoryHistoryPanel() {
  if (!directoryHistoryPanel && !activeDirectoryHistoryPageSession) return
  directoryHistoryToken += 1
  directoryHistoryPanel = null
  directoryHistoryPageToken += 1
  const active = activeDirectoryHistoryPageSession
  activeDirectoryHistoryPageSession = null
  if (active) clearStaleDirectoryHistoryPageSession(active)
}

function clearXref() {
  invalidateBasenamePrefixSuggestions()
  invalidatePathPrefixSuggestions()
  invalidateSymbolPrefixSuggestions()
  invalidateSymbolPrefixLocation()
  invalidateTreeDescendantPanel()
  invalidateRelationshipsPanel()
  invalidateRefPreviewPanel()
  fileHistoryToken += 1
  fileHistoryPanel = null
  fileHistoryPageToken += 1
  activeFileHistoryPageSession = null
  cancelFileHistoryVersionVerification()
  fileBlameToken += 1
  fileBlamePanel = null
  mountBlameToken += 1
  mountBlamePanel = null
  mountDiffToken += 1
  mountDiffPanel = null
  fileDiffToken += 1
  fileDiffPanel = null
  directoryHistoryToken += 1
  directoryHistoryPanel = null
  directoryHistoryPageToken += 1
  activeDirectoryHistoryPageSession = null
  xrefEl.replaceChildren(el('div', 'xref-empty', 'Cross references appear here.'))
  xrefEl.scrollTop = 0
}

/** A symbol/include panel action supersedes an open history panel without
 * touching the file view or incrementing viewEpoch/detailEpoch. */
function dismissFileHistoryPanel() {
  if (!fileHistoryPanel) return
  fileHistoryToken += 1
  fileHistoryPanel = null
  fileHistoryPageToken += 1
  activeFileHistoryPageSession = null
  cancelFileHistoryVersionVerification()
}

/** A symbol/include or history panel action supersedes an open blame panel
 * without touching the file view or incrementing viewEpoch/detailEpoch. */
function dismissFileBlamePanel() {
  if (!fileBlamePanel) return
  fileBlameToken += 1
  fileBlamePanel = null
}

/** A symbol/include/history/blame/diff action supersedes an open mount-blame
 * panel without touching the file view or incrementing viewEpoch/detailEpoch. */
function dismissMountFileBlamePanel() {
  if (!mountBlamePanel) return
  mountBlameToken += 1
  mountBlamePanel = null
}

/** A symbol/include/history/blame/diff action supersedes an open mount-diff
 * panel without touching the file view or incrementing viewEpoch/detailEpoch. */
function dismissMountFileDiffPanel() {
  if (!mountDiffPanel) return
  mountDiffToken += 1
  mountDiffPanel = null
}

/** A symbol/include/history/blame action supersedes an open diff panel
 * without touching the file view or incrementing viewEpoch/detailEpoch. */
function dismissFileDiffPanel() {
  if (!fileDiffPanel) return
  fileDiffToken += 1
  fileDiffPanel = null
}

/** Format a signed i64 Unix-seconds history timestamp. Use ISO when the
 * value is a valid JS Date instant; otherwise return the raw Unix-seconds
 * value (preferring the exact JSON decimal token when available) instead of
 * throwing RangeError or silently presenting an approximate date. */
function formatHistoryTime(seconds: number, rawSeconds?: string): string {
  if (Number.isFinite(seconds)) {
    const ms = seconds * 1000
    if (Number.isFinite(ms) && Math.abs(ms) <= 8_640_000_000_000_000) {
      const date = new Date(ms)
      if (!Number.isNaN(date.getTime())) {
        try {
          return date.toISOString()
        } catch {
          // Out of Date range: fall through to the raw Unix-seconds display.
        }
      }
    }
  }
  const raw = rawSeconds ?? String(seconds)
  if (rawSeconds !== undefined) return `${raw} (Unix seconds)`
  if (!Number.isFinite(seconds) || !Number.isSafeInteger(seconds)) {
    return `${raw} (Unix seconds; outside JS safe integer precision)`
  }
  return `${raw} (Unix seconds)`
}

function historyPanelHeader(onClose: () => void): HTMLElement {
  const head = el('div', 'file-history-head')
  head.appendChild(el('div', 'file-history-title', 'File history'))
  const close = el('button', 'file-history-close', 'Close')
  close.type = 'button'
  close.setAttribute('aria-label', 'Close file history panel')
  close.onclick = onClose
  head.appendChild(close)
  return head
}

function renderFileHistoryUnavailable(
  panel: HTMLElement,
  code: string,
  message: string,
  title = 'File history unavailable',
) {
  const body = el('div', 'file-history-body')
  const box = el(
    'div',
    code === 'snapshot_mismatch'
      ? 'file-history-error file-history-snapshot-mismatch'
      : 'file-history-error file-history-unavailable',
    `${title} (${code}): ${message}`,
  )
  box.dataset.errorCode = code
  box.setAttribute('role', 'alert')
  body.appendChild(box)
  panel.appendChild(body)
}

function renderFileHistoryError(panel: HTMLElement, error: unknown) {
  if (error instanceof SnapshotError) {
    renderFileHistoryUnavailable(
      panel,
      error.code,
      error.message,
      error.code === 'snapshot_mismatch'
        ? 'Snapshot mismatch'
        : 'File history unavailable',
    )
    return
  }
  const code = error instanceof ApiError ? error.code || `http_${error.status}` : 'request_failed'
  const message = error instanceof ApiError ? `HTTP ${error.status}: ${error.message}` : String(error)
  const body = el('div', 'file-history-body')
  const box = el('div', 'file-history-error', `File history failed (${code}): ${message}`)
  box.dataset.errorCode = code
  box.setAttribute('role', 'alert')
  body.appendChild(box)
  panel.appendChild(body)
}

function isCompleteGitOid(value: unknown): value is string {
  return (
    typeof value === 'string' &&
    (value.length === 40 || value.length === 64) &&
    /^[0-9a-fA-F]+$/.test(value)
  )
}

/** Strict actual clean Git capture provenance check for #255. Only the
 * shared #190/#192 normalized `schema_version:1, kind:git, status:clean`
 * block with consistent capture evidence is accepted; declared revision
 * overrides, dirty/unknown blocks, builder metadata and catalog status are
 * never evidence. */
const CLEAN_SOURCE_KEYS = [
  'schema_version',
  'kind',
  'status',
  'commit',
  'observed_head',
  'dirty',
  'reason',
  'capture',
] as const
const CLEAN_CAPTURE_KEYS = [
  'captured_files',
  'matched_head_blobs',
  'modified_in_index_count',
  'modified_in_index',
  'modified_in_index_truncated',
  'untracked_in_index_count',
  'untracked_in_index',
  'untracked_in_index_truncated',
  'worktree_dirty_count',
  'worktree_dirty_sample',
  'worktree_dirty_sample_truncated',
  'head_before',
  'head_after',
  'head_changed_during_capture',
  'worktree_changed_during_capture',
  'source_fingerprint',
] as const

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

function verifiedCleanGitSourceRevision(
  value: unknown,
): { commit: string } | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null
  const source = value as Record<string, unknown>
  if (
    !hasExactKeys(source, CLEAN_SOURCE_KEYS) ||
    source.schema_version !== 1 ||
    source.kind !== 'git' ||
    source.status !== 'clean' ||
    typeof source.reason !== 'string' ||
    source.reason.length === 0
  ) {
    return null
  }
  const commit = source.commit
  if (!isCompleteGitOid(commit)) return null
  if (source.observed_head !== commit || source.dirty !== false) return null
  const captureValue = source.capture
  if (
    !captureValue ||
    typeof captureValue !== 'object' ||
    Array.isArray(captureValue)
  ) {
    return null
  }
  const capture = captureValue as Record<string, unknown>
  if (
    !hasExactKeys(capture, CLEAN_CAPTURE_KEYS) ||
    capture.head_before !== commit ||
    capture.head_after !== commit ||
    capture.head_changed_during_capture !== false ||
    capture.worktree_changed_during_capture !== false ||
    typeof capture.source_fingerprint !== 'string' ||
    !/^[0-9a-f]{64}$/.test(capture.source_fingerprint)
  ) {
    return null
  }
  const captured = capture.captured_files
  if (
    typeof captured !== 'number' ||
    !Number.isSafeInteger(captured) ||
    captured < 1 ||
    capture.matched_head_blobs !== captured ||
    capture.modified_in_index_count !== 0 ||
    capture.modified_in_index_truncated !== false ||
    capture.untracked_in_index_count !== 0 ||
    capture.untracked_in_index_truncated !== false ||
    capture.worktree_dirty_count !== 0 ||
    capture.worktree_dirty_sample_truncated !== false ||
    !Array.isArray(capture.modified_in_index) ||
    capture.modified_in_index.length !== 0 ||
    !Array.isArray(capture.untracked_in_index) ||
    capture.untracked_in_index.length !== 0 ||
    !Array.isArray(capture.worktree_dirty_sample) ||
    capture.worktree_dirty_sample.length !== 0
  ) {
    return null
  }
  return { commit }
}

/** Strict mounted-catalog clean proof for the #279 mount-history entry.
 * Reuses the same #190/#192 full clean Git capture validator as #255 and
 * additionally requires the flat repository projection to agree with the
 * nested captured source_revision (status/revision/observed_head/dirty/reason
 * and captured_files == files). This helper is only used for provenance
 * gating before a mount-history request; Full-search mount selection keeps
 * its existing catalog behavior unchanged. */
function verifiedCleanMountCatalogRepositoryCommit(
  repository: MountCatalogRepository,
): string | null {
  const source = verifiedCleanGitSourceRevision(repository.sourceRevision)
  if (!source) return null
  const sourceRecord = repository.sourceRevision as Record<string, unknown>
  const capture = sourceRecord.capture as Record<string, unknown>
  const revision = repository.revision
  if (
    repository.revisionStatus !== 'clean' ||
    !isFullLowercaseGitOid(revision) ||
    revision !== source.commit ||
    repository.observedHead !== source.commit ||
    repository.dirty !== false ||
    typeof repository.reason !== 'string' ||
    repository.reason.length === 0 ||
    repository.reason !== sourceRecord.reason ||
    repository.files !== capture.captured_files
  ) {
    return null
  }
  return source.commit
}

class HistoryVersionFetchError extends Error {
  readonly status: number
  readonly code: string
  constructor(message: string, status: number, code: string) {
    super(message)
    this.name = 'HistoryVersionFetchError'
    this.status = status
    this.code = code
  }
}

function isAbortFailure(error: unknown): boolean {
  return (
    (error instanceof DOMException && error.name === 'AbortError') ||
    (error instanceof Error && error.name === 'AbortError')
  )
}

async function fetchHistoryVersionJson<T>(
  url: string,
  signal: AbortSignal,
): Promise<T> {
  const response = await fetch(`${API_BASE}${url}`, { signal })
  let payload: unknown = null
  try {
    payload = await response.json()
  } catch {
    payload = null
  }
  if (!response.ok) {
    const body =
      payload && typeof payload === 'object' && !Array.isArray(payload)
        ? (payload as Record<string, unknown>)
        : null
    const code =
      typeof body?.code === 'string' && body.code.length > 0
        ? body.code
        : `http_${response.status}`
    const message =
      typeof body?.error === 'string' && body.error.length > 0
        ? body.error
        : response.statusText || `HTTP ${response.status}`
    throw new HistoryVersionFetchError(message, response.status, code)
  }
  if (!payload || typeof payload !== 'object' || Array.isArray(payload)) {
    throw new Error('response is not a JSON object')
  }
  return payload as T
}

function historyVersionIssue(
  code: string,
  title: string,
  message: string,
  stage: FileHistoryVersionStage,
  httpStatus?: number,
  serverCode?: string,
): FileHistoryVersionIssue {
  return { code, title, message, stage, httpStatus, serverCode }
}

function historyVersionFetchIssue(
  error: unknown,
  stage: 'workspace' | 'file',
): FileHistoryVersionIssue {
  if (error instanceof HistoryVersionFetchError) {
    if (error.status === 409 && error.code === 'snapshot_mismatch') {
      return historyVersionIssue(
        'snapshot_mismatch',
        'Pinned snapshot unavailable',
        `candidate snapshot does not match a serviceable fixed snapshot (${error.message}); no fallback to the current snapshot was performed.`,
        stage,
        error.status,
        error.code,
      )
    }
    if (stage === 'file' && error.status === 404 && error.code === 'not_found') {
      return historyVersionIssue(
        'file_not_found',
        'Pinned file unavailable',
        `the literal history path was not captured at this snapshot (${error.message}); no path guessing or fallback was performed.`,
        stage,
        error.status,
        error.code,
      )
    }
    return historyVersionIssue(
      stage === 'workspace' ? 'workspace_unavailable' : 'file_unavailable',
      stage === 'workspace' ? 'Workspace unavailable' : 'Pinned file unavailable',
      `HTTP ${error.status}: ${error.message}`,
      stage,
      error.status,
      error.code,
    )
  }
  return historyVersionIssue(
    stage === 'workspace' ? 'workspace_unavailable' : 'file_unavailable',
    stage === 'workspace' ? 'Workspace unavailable' : 'Pinned file unavailable',
    String(error),
    stage,
  )
}

function restoreHistoryVersionButton(ui: FileHistoryVersionRowUi) {
  ui.button.textContent = 'Verify pinned version'
  ui.button.setAttribute(
    'aria-label',
    `Verify pinned file version for commit ${ui.entry.commit}`,
  )
  ui.button.setAttribute('aria-busy', 'false')
  ui.button.setAttribute('aria-disabled', 'false')
}

function clearHistoryVersionOutput(ui: FileHistoryVersionRowUi) {
  ui.status.replaceChildren()
  delete ui.status.dataset.versionState
  delete ui.status.dataset.candidatePin
  delete ui.status.dataset.errorCode
  delete ui.status.dataset.stage
  delete ui.status.dataset.httpStatus
  delete ui.status.dataset.serverCode
}

function cancelFileHistoryVersionVerification() {
  fileHistoryVersionSeq += 1
  const active = activeFileHistoryVersionRequest
  activeFileHistoryVersionRequest = null
  if (active) {
    active.abort.abort()
    active.reset()
  }
}

function renderHistoryVersionIssue(
  ui: FileHistoryVersionRowUi,
  issue: FileHistoryVersionIssue,
  candidatePin?: string,
) {
  clearHistoryVersionOutput(ui)
  ui.status.dataset.versionState = 'unavailable'
  if (candidatePin !== undefined) ui.status.dataset.candidatePin = candidatePin
  ui.status.dataset.errorCode = issue.code
  ui.status.dataset.stage = issue.stage
  if (issue.httpStatus !== undefined) {
    ui.status.dataset.httpStatus = String(issue.httpStatus)
  }
  if (issue.serverCode !== undefined) {
    ui.status.dataset.serverCode = issue.serverCode
  }
  const box = el(
    'div',
    'file-history-version-error file-history-version-unavailable',
    `${issue.title} (${issue.code}): ${issue.message}`,
  )
  box.dataset.errorCode = issue.code
  box.dataset.stage = issue.stage
  if (issue.httpStatus !== undefined) {
    box.dataset.httpStatus = String(issue.httpStatus)
  }
  if (issue.serverCode !== undefined) {
    box.dataset.serverCode = issue.serverCode
  }
  box.setAttribute('role', 'alert')
  ui.status.appendChild(box)
  restoreHistoryVersionButton(ui)
}

function buildHistoryVersionLink(
  path: string,
  pin: string,
  origin: string,
  basePath: string,
): string {
  const url = new URL(`${origin}${basePath}`)
  const params = new URLSearchParams()
  params.set('path', path)
  params.set('snapshot_id', pin)
  url.search = params.toString()
  url.hash = ''
  return url.toString()
}

function renderHistoryVersionReady(
  ui: FileHistoryVersionRowUi,
  href: string,
  pin: string,
) {
  clearHistoryVersionOutput(ui)
  ui.status.dataset.versionState = 'ready'
  ui.status.dataset.candidatePin = pin
  const link = el(
    'a',
    'file-link file-history-version-link',
    'Open pinned version',
  )
  link.href = href
  link.dataset.snapshotId = pin
  link.dataset.path = ui.ctx.path
  link.dataset.commit = ui.entry.commit
  link.setAttribute(
    'aria-label',
    `Open pinned file version of ${ui.ctx.path} in snapshot ${pin} at commit ${ui.entry.commit}`,
  )
  const copy = el(
    'button',
    'file-link file-history-version-copy',
    'Copy link',
  )
  copy.type = 'button'
  copy.setAttribute(
    'aria-label',
    `Copy pinned file link for ${ui.ctx.path} in snapshot ${pin} at commit ${ui.entry.commit}`,
  )
  const copyStatus = el('span', 'file-history-version-copy-status', '')
  copyStatus.setAttribute('role', 'status')
  copy.onclick = () => {
    void copyTextToClipboard(href).then((ok) => {
      copyStatus.textContent = ok ? 'Copied' : 'Copy failed'
      copyStatus.classList.toggle('error', !ok)
    })
  }
  ui.status.replaceChildren(link, copy, copyStatus)
  restoreHistoryVersionButton(ui)
}

async function verifyHistoryVersionRow(ui: FileHistoryVersionRowUi) {
  if (!ui.ctx.isCurrent() || !ui.row.isConnected) return
  const active = activeFileHistoryVersionRequest
  if (active && active.row === ui.row) return
  if (active) {
    fileHistoryVersionSeq += 1
    active.abort.abort()
    activeFileHistoryVersionRequest = null
    active.reset()
  }
  clearHistoryVersionOutput(ui)
  restoreHistoryVersionButton(ui)
  if (!isCompleteGitOid(ui.entry.commit)) {
    renderHistoryVersionIssue(
      ui,
      historyVersionIssue(
        'invalid_history_commit',
        'Pinned version unavailable',
        'the selected history commit is not a complete 40/64-hex Git OID; no request was sent.',
        'local',
      ),
    )
    return
  }
  const typed = ui.input.value
  const candidatePin =
    typed === '' ? (ui.isCurrentRow ? ui.ctx.snapshot : '') : typed
  if (candidatePin === '') {
    renderHistoryVersionIssue(
      ui,
      historyVersionIssue(
        'candidate_pin_required',
        'Pinned version unavailable',
        'enter a known candidate snapshot ID for this earlier commit; no request was sent.',
        'local',
      ),
    )
    return
  }
  if (!ui.ctx.path || !ui.ctx.snapshot) {
    renderHistoryVersionIssue(
      ui,
      historyVersionIssue(
        'invalid_history_context',
        'Pinned version unavailable',
        'the rendered history path or fixed snapshot is unavailable; no request was sent.',
        'local',
      ),
      candidatePin,
    )
    return
  }
  const seq = ++fileHistoryVersionSeq
  const abort = new AbortController()
  activeFileHistoryVersionRequest = {
    seq,
    abort,
    row: ui.row,
    reset: () => {
      if (ui.row.isConnected) {
        clearHistoryVersionOutput(ui)
        restoreHistoryVersionButton(ui)
      }
    },
  }
  ui.button.setAttribute('aria-busy', 'true')
  ui.button.setAttribute('aria-disabled', 'true')
  ui.button.textContent = 'Verifying…'
  ui.button.setAttribute(
    'aria-label',
    `Verifying pinned file version for commit ${ui.entry.commit}`,
  )
  ui.status.dataset.versionState = 'checking'
  ui.status.dataset.candidatePin = candidatePin
  ui.status.replaceChildren(
    el(
      'div',
      'file-history-version-checking',
      `Checking workspace provenance for snapshot ${candidatePin}…`,
    ),
  )
  const stillCurrent = () =>
    activeFileHistoryVersionRequest?.seq === seq &&
    fileHistoryVersionSeq === seq &&
    ui.row.isConnected &&
    ui.ctx.isCurrent()
  let stage: 'workspace' | 'file' = 'workspace'
  try {
    const workspace = await fetchHistoryVersionJson<WorkspaceIdentityResponse>(
      `/api/v1/workspace?snapshot_id=${qs(candidatePin)}`,
      abort.signal,
    )
    if (!stillCurrent()) return
    if (
      workspace.snapshot_id !== candidatePin ||
      workspace.generation !== candidatePin
    ) {
      activeFileHistoryVersionRequest = null
      renderHistoryVersionIssue(
        ui,
        historyVersionIssue(
          'workspace_snapshot_mismatch',
          'Pinned version unavailable',
          'workspace response snapshot_id/generation did not literally match the candidate snapshot; no link was generated.',
          'workspace',
          200,
        ),
        candidatePin,
      )
      return
    }
    const revision = verifiedCleanGitSourceRevision(workspace.source_revision)
    const singleRootWorkspace =
      Array.isArray(workspace.repositories) &&
      workspace.repositories.length === 0 &&
      workspace.selection === null
    if (!revision || !singleRootWorkspace) {
      activeFileHistoryVersionRequest = null
      renderHistoryVersionIssue(
        ui,
        historyVersionIssue(
          'workspace_provenance_unavailable',
          'Pinned version unavailable',
          !revision
            ? 'workspace response has no actual clean Git capture provenance; declared overrides, dirty/unknown status and builder metadata are not evidence.'
            : 'workspace response is not a single-root Git workspace; cross-mount repositories/selection are not guessed.',
          'workspace',
          200,
        ),
        candidatePin,
      )
      return
    }
    if (revision.commit !== ui.entry.commit) {
      activeFileHistoryVersionRequest = null
      renderHistoryVersionIssue(
        ui,
        historyVersionIssue(
          'revision_mismatch',
          'Pinned version unavailable',
          `clean Git source revision ${revision.commit} of snapshot does not match history commit ${ui.entry.commit}; no fallback or link was generated.`,
          'workspace',
          200,
        ),
        candidatePin,
      )
      return
    }
    stage = 'file'
    ui.status.replaceChildren(
      el(
        'div',
        'file-history-version-checking',
        `Checking literal path at snapshot ${candidatePin}…`,
      ),
    )
    const fileIdentity =
      await fetchHistoryVersionJson<PinnedFileIdentityResponse>(
        `/api/v1/file?path=${qs(ui.ctx.path)}&start_line=0&end_line=1&snapshot_id=${qs(candidatePin)}`,
        abort.signal,
      )
    if (!stillCurrent()) return
    const fileOk =
      fileIdentity.snapshot_id === candidatePin &&
      fileIdentity.path === ui.ctx.path &&
      fileIdentity.start_line === 0 &&
      typeof fileIdentity.end_line === 'number' &&
      Number.isInteger(fileIdentity.end_line) &&
      fileIdentity.end_line >= 0 &&
      fileIdentity.end_line <= 1 &&
      Array.isArray(fileIdentity.lines) &&
      fileIdentity.lines.length === fileIdentity.end_line &&
      fileIdentity.lines.every((line) => typeof line === 'string')
    if (!fileOk) {
      activeFileHistoryVersionRequest = null
      renderHistoryVersionIssue(
        ui,
        historyVersionIssue(
          'file_response_mismatch',
          'Pinned version unavailable',
          'bounded file response did not literally match the history path and candidate snapshot; no fallback was performed.',
          'file',
          200,
        ),
        candidatePin,
      )
      return
    }
    const href = buildHistoryVersionLink(
      ui.ctx.path,
      candidatePin,
      ui.ctx.baseOrigin,
      ui.ctx.basePath,
    )
    activeFileHistoryVersionRequest = null
    renderHistoryVersionReady(ui, href, candidatePin)
  } catch (error) {
    if (!stillCurrent()) return
    if (isAbortFailure(error)) return
    activeFileHistoryVersionRequest = null
    renderHistoryVersionIssue(
      ui,
      historyVersionFetchIssue(error, stage),
      candidatePin,
    )
  }
}

function createHistoryVersionControl(
  entry: FileHistoryEntry,
  ctx: FileHistoryVersionContext,
  row: HTMLElement,
): HTMLElement {
  const isCurrentRow = entry.commit === ctx.recordedCommit
  const container = el('div', 'file-history-entry-version')
  container.dataset.currentRow = String(isCurrentRow)
  const controls = el('div', 'file-history-version-controls')
  const label = el('label', 'file-history-version-pin-label')
  label.appendChild(
    el(
      'span',
      'file-history-version-pin-caption',
      isCurrentRow ? 'Candidate snapshot (optional)' : 'Candidate snapshot',
    ),
  )
  const input = el('input', 'file-history-version-pin')
  input.type = 'text'
  input.autocomplete = 'off'
  input.spellcheck = false
  historyVersionFieldSeq += 1
  input.id = `file-history-version-pin-${historyVersionFieldSeq}`
  input.setAttribute(
    'aria-label',
    `Candidate snapshot ID for commit ${entry.commit}`,
  )
  input.placeholder = isCurrentRow
    ? `pinned snapshot ${ctx.snapshot}`
    : 'known candidate snapshot ID'
  label.appendChild(input)
  controls.appendChild(label)
  const button = el(
    'button',
    'file-link file-history-version-verify',
    'Verify pinned version',
  )
  button.type = 'button'
  button.setAttribute(
    'aria-label',
    `Verify pinned file version for commit ${entry.commit}`,
  )
  controls.appendChild(button)
  container.appendChild(controls)
  container.appendChild(
    el(
      'div',
      'file-history-version-hint',
      isCurrentRow
        ? `Current recorded commit; leave empty to verify pinned snapshot ${ctx.snapshot}, or enter a known candidate snapshot ID.`
        : 'Earlier commit; enter a known candidate snapshot ID to verify; no snapshot is guessed.',
    ),
  )
  const status = el('div', 'file-history-version-status')
  status.setAttribute('role', 'status')
  status.setAttribute('aria-live', 'polite')
  container.appendChild(status)
  const ui: FileHistoryVersionRowUi = {
    row,
    entry,
    ctx,
    isCurrentRow,
    input,
    button,
    status,
  }
  button.onclick = () => void verifyHistoryVersionRow(ui)
  input.addEventListener('keydown', (event) => {
    if (event.isComposing || event.keyCode === 229) return
    if (event.key === 'Enter') {
      event.preventDefault()
      void verifyHistoryVersionRow(ui)
    }
  })
  input.addEventListener('input', () => {
    const active = activeFileHistoryVersionRequest
    if (active && active.row === row) {
      cancelFileHistoryVersionVerification()
    }
    clearHistoryVersionOutput(ui)
    restoreHistoryVersionButton(ui)
  })
  return container
}

function renderFileHistory(
  panel: HTMLElement,
  res: FileHistoryResponse,
  versionContext: FileHistoryVersionContext,
) {
  const body = el('div', 'file-history-body')
  body.dataset.snapshotId = res.snapshot_id
  body.dataset.path = res.path
  body.dataset.recordedCommit = res.recorded_commit
  body.dataset.complete = String(res.complete)
  body.dataset.truncated = String(res.truncated)
  body.dataset.renamesFollowed = String(res.renames_followed)
  body.appendChild(
    el(
      'div',
      'file-history-subject',
      `Recorded commit ${res.recorded_commit} · snapshot ${res.snapshot_id}`,
    ),
  )
  body.appendChild(el('div', 'file-history-path', res.path))
  body.appendChild(
    el(
      'div',
      'file-history-range',
      `Entries ${res.entries.length} · commits scanned ${res.commits_scanned} · output ${res.output_bytes} bytes · limit ${res.limit} · max commits scanned ${res.max_commits_scanned} · max output bytes ${res.max_output_bytes}`,
    ),
  )
  if (!res.complete) {
    const reasons = res.incomplete_reasons
    const capReasons = new Set([
      'limit_reached',
      'commit_scan_limit_reached',
      'output_byte_limit_reached',
    ])
    const capped = res.truncated || reasons.some((reason) => capReasons.has(reason))
    const shallow = res.shallow || reasons.includes('shallow_repository')
    const otherReasons = reasons.filter(
      (reason) => !capReasons.has(reason) && reason !== 'shallow_repository',
    )
    const details: string[] = []
    if (capped) details.push('results were cut off by a scan/entry/output cap')
    if (shallow) {
      details.push(
        'the repository is a shallow clone, so history may be incomplete',
      )
    }
    if (otherReasons.length > 0 || (!capped && !shallow)) {
      details.push('the result is incomplete')
    }
    const partial = el(
      'div',
      'file-history-partial',
      `Partial history (${reasons.join(', ') || 'incomplete'}): ${details.join('; ')}; this is not complete and no pagination is available.`,
    )
    partial.dataset.complete = 'false'
    partial.dataset.incompleteReasons = res.incomplete_reasons.join(',')
    partial.setAttribute('role', 'status')
    body.appendChild(partial)
  } else {
    body.appendChild(
      el(
        'div',
        'file-history-complete',
        `Complete within the returned bounds (${res.entries.length} entries).`,
      ),
    )
  }
  body.appendChild(
    el(
      'div',
      'file-history-rename-note',
      `${res.rename_boundary_note || 'File history follows this literal repo-relative path only; renames are not followed.'}`,
    ),
  )
  if (res.entries.length === 0) {
    body.appendChild(
      el(
        'div',
        'file-history-empty',
        'No file history entries for this path in the pinned snapshot.',
      ),
    )
  } else {
    const list = el('div', 'file-history-entries')
    for (const entry of res.entries) {
      list.appendChild(renderFileHistoryEntryRow(entry, versionContext))
    }
    body.appendChild(list)
  }
  panel.appendChild(body)
}

function renderFileHistoryEntryRow(
  entry: FileHistoryEntry,
  versionContext: FileHistoryVersionContext,
): HTMLElement {
  const row = el('div', 'file-history-entry')
  row.dataset.commit = entry.commit
  row.dataset.parents = entry.parents.join(',')
  row.dataset.authorName = entry.author_name
  row.dataset.authorEmail = entry.author_email
  row.dataset.authorTime = String(entry.author_time)
  row.dataset.committerTime = String(entry.committer_time)
  row.dataset.subject = entry.subject
  const top = el('div', 'file-history-entry-top')
  top.appendChild(el('span', 'file-history-commit', entry.commit))
  top.appendChild(el('span', 'file-history-entry-subject', entry.subject))
  row.appendChild(top)
  row.appendChild(
    el(
      'div',
      'file-history-entry-meta',
      `${entry.author_name} <${entry.author_email}> · author ${formatHistoryTime(entry.author_time)} · commit ${formatHistoryTime(entry.committer_time)}`,
    ),
  )
  row.appendChild(createHistoryVersionControl(entry, versionContext, row))
  return row
}

/** Match the backend directory-tree identity: trim only leading/trailing
 * slashes (all of them), never whitespace, percent escapes or other path
 * bytes; the user-visible URL keeps its original `dir` spelling. */
function directoryHistoryPath(path: string): string {
  return path.replace(/^\/+|\/+$/g, '')
}

function appendDirectoryHistoryEntry(
  path: string,
  epoch: number,
  container: HTMLElement,
) {
  const directoryPath = directoryHistoryPath(path)
  if (!directoryPath || directoryHistoryCapability !== true) return
  const actions = el('div', 'dir-actions')
  const open = el('button', 'file-link directory-history-open', 'Directory history')
  open.type = 'button'
  open.title = 'Show first-parent history for this directory at the pinned snapshot'
  open.setAttribute('aria-label', `Show directory history for ${directoryPath}`)
  open.onclick = () => {
    if (epoch !== viewEpoch || currentPath !== null || !snapshotId) return
    void openDirectoryHistory(directoryPath, open)
  }
  actions.appendChild(open)
  container.appendChild(actions)
}

function appendTreeDescendantEntry(
  path: string,
  epoch: number,
  container: HTMLElement,
) {
  const actions =
    container.querySelector<HTMLElement>(':scope > .dir-actions') ??
    (() => {
      const created = el('div', 'dir-actions')
      container.appendChild(created)
      return created
    })()
  if (treeDescendantCapability !== true) {
    const unavailable = el(
      'div',
      'tree-descendant-unavailable',
      'Recursive descendant directory search is unavailable on this server: features.tree_descendant_top_k is not advertised; no fallback was performed.',
    )
    unavailable.setAttribute('role', 'status')
    actions.appendChild(unavailable)
    return
  }
  const directoryPath = directoryHistoryPath(path)
  const open = el(
    'button',
    'file-link tree-descendant-open',
    'Find descendant directories',
  )
  open.type = 'button'
  open.title =
    'Show Top-K descendant directories for this directory at the pinned snapshot'
  open.setAttribute(
    'aria-label',
    `Find descendant directories under ${directoryPath || 'root'}`,
  )
  open.onclick = () => {
    if (epoch !== viewEpoch || currentPath !== null || !snapshotId) return
    void openTreeDescendants(directoryPath, open)
  }
  actions.appendChild(open)
}

function validateTreeDescendantsResponse(
  res: TreeDescendantResponse,
  directory: string,
  snapshot: string,
) {
  if (!res || typeof res !== 'object') {
    throw new Error('descendant directory response is not an object')
  }
  if (res.snapshot_id !== snapshot) {
    throw new SnapshotError(
      `descendant directory response snapshot_id ${String(res.snapshot_id)} does not match pinned snapshot ${snapshot}`,
      409,
      'snapshot_mismatch',
    )
  }
  if (res.directory !== directory) {
    throw new Error(
      `descendant directory response directory ${String(res.directory)} does not match requested directory ${directory || '(root)'}`,
    )
  }
  if (!Array.isArray(res.entries)) {
    throw new Error('descendant directory response has no entries array')
  }
  if (
    typeof res.truncated !== 'boolean' ||
    typeof res.limit !== 'number' ||
    !Number.isFinite(res.limit)
  ) {
    throw new Error(
      'descendant directory response has invalid truncated/limit fields',
    )
  }
  for (const entry of res.entries) {
    if (!entry || typeof entry.path !== 'string' || entry.path.length === 0) {
      throw new Error('descendant directory response has an invalid entry')
    }
  }
}

function renderTreeDescendants(
  panel: HTMLElement,
  res: TreeDescendantResponse,
  isCurrent: () => boolean,
) {
  const meta = panel.querySelector<HTMLElement>('.tree-descendant-meta')
  if (meta) {
    meta.textContent = `Pinned snapshot ${res.snapshot_id} · directory ${res.directory || '/'} · Top-K limit ${res.limit}`
  }
  const body = el('div', 'tree-descendant-body')
  if (res.entries.length === 0 && !res.truncated) {
    body.appendChild(
      el('div', 'loading tree-descendant-empty', 'No descendant directories.'),
    )
  } else {
    const list = el('div', 'tree-descendant-list')
    for (const item of res.entries) {
      const row = el('button', 'tree-descendant-entry')
      row.type = 'button'
      row.textContent = item.path
      row.dataset.path = item.path
      row.dataset.snapshotId = res.snapshot_id
      row.setAttribute(
        'aria-label',
        `Open descendant directory ${item.path} in snapshot ${res.snapshot_id}`,
      )
      row.onclick = () => {
        if (!isCurrent()) return
        void showDirectory(item.path, true)
      }
      list.appendChild(row)
    }
    body.appendChild(list)
    if (res.truncated) {
      const notice = el(
        'div',
        'basename-truncated tree-descendant-truncated',
        `Truncated: showing the first ${res.limit} descendant directories. More descendant directories exist; this view has no Load more or pagination and does not infer a total.`,
      )
      notice.setAttribute('role', 'status')
      body.appendChild(notice)
    }
  }
  panel.appendChild(body)
}

function renderTreeDescendantError(
  panel: HTMLElement,
  error: unknown,
  snapshot: string,
  directoryPath: string,
  entry: HTMLButtonElement,
) {
  let code = 'request_failed'
  let status: number | null = null
  let title = 'Descendant directories request failed'
  let message = String(error)
  if (error instanceof SnapshotError) {
    code = error.code || 'snapshot_mismatch'
    status = error.status
    title = code === 'snapshot_mismatch' ? 'Snapshot mismatch' : 'Descendant directories request rejected'
    message = error.message
    if (code === 'snapshot_mismatch') {
      message = `${message}. No fallback to the current snapshot was performed (requested pin ${snapshot}).`
    }
  } else if (error instanceof ApiError) {
    code = error.code || `http_${error.status}`
    status = error.status
    title =
      error.status >= 500
        ? 'Descendant directories request failed'
        : 'Descendant directories request rejected'
    message = `HTTP ${error.status}: ${error.message}`
  }
  const body = el('div', 'tree-descendant-body')
  const box = el(
    'div',
    code === 'snapshot_mismatch'
      ? 'tree-descendant-error tree-descendant-snapshot-mismatch'
      : status === 404
        ? 'tree-descendant-error tree-descendant-unavailable'
        : 'tree-descendant-error',
    `${title} (${code}): ${message}`,
  )
  box.dataset.errorCode = code
  if (status !== null) box.dataset.httpStatus = String(status)
  box.setAttribute('role', 'alert')
  body.appendChild(box)
  const retry = el('button', 'file-link tree-descendant-retry', 'Retry')
  retry.type = 'button'
  retry.onclick = () => {
    if (!entry.isConnected) return
    void openTreeDescendants(directoryPath, entry)
  }
  body.appendChild(retry)
  panel.appendChild(body)
}

async function openTreeDescendants(
  directoryPath: string,
  entry: HTMLButtonElement,
) {
  if (
    treeDescendantCapability !== true ||
    !snapshotId ||
    currentPath !== null ||
    directoryPath !== directoryHistoryPath(directoryPath)
  ) {
    return
  }
  // Replacing the right panel supersedes any open/pending directory-history
  // panel and its page session so a discarded history response can never
  // revive rows or leave inFlight/restarting stuck.
  dismissDirectoryHistoryPanel()
  invalidateRelationshipsPanel()
  invalidateRefPreviewPanel()
  const snapshot = snapshotId
  const epoch = viewEpoch
  const detail = detailEpoch
  const token = ++treeDescendantToken
  treeDescendantPanel = { token, directory: directoryPath, snapshot, epoch, detail }
  const panel = el('div', 'tree-descendant-panel')
  panel.dataset.directory = directoryPath
  panel.dataset.snapshotId = snapshot
  panel.setAttribute('role', 'region')
  panel.setAttribute('aria-label', 'Descendant directories')
  const close = () => {
    if (treeDescendantPanel?.token !== token) return
    treeDescendantToken += 1
    treeDescendantPanel = null
    xrefEl.replaceChildren(
      el('div', 'xref-empty', 'Cross references appear here.'),
    )
    xrefEl.scrollTop = 0
    if (epoch === viewEpoch && entry.isConnected) entry.focus()
  }
  const head = el('div', 'tree-descendant-head')
  head.appendChild(el('div', 'tree-descendant-title', 'Descendant directories'))
  const closeButton = el('button', 'tree-descendant-close', 'Close')
  closeButton.type = 'button'
  closeButton.setAttribute('aria-label', 'Close descendant directories panel')
  closeButton.onclick = close
  head.appendChild(closeButton)
  panel.appendChild(head)
  panel.appendChild(
    el(
      'div',
      'tree-descendant-meta',
      `Pinned snapshot ${snapshot} · directory ${directoryPath || '/'}`,
    ),
  )
  const loading = el(
    'div',
    'loading tree-descendant-loading',
    'Loading descendant directories…',
  )
  panel.appendChild(loading)
  xrefEl.replaceChildren(panel)
  xrefEl.scrollTop = 0
  const isCurrent = () =>
    treeDescendantToken === token &&
    treeDescendantPanel?.token === token &&
    epoch === viewEpoch &&
    detail === detailEpoch &&
    snapshotId === snapshot &&
    currentPath === null &&
    panel.isConnected
  try {
    const url = `/api/v1/tree/descendants?snapshot_id=${qs(snapshot)}&directory=${qs(directoryPath)}`
    const res = await api<TreeDescendantResponse>(url, {
      requireSnapshot: false,
    })
    if (!isCurrent()) return
    validateTreeDescendantsResponse(res, directoryPath, snapshot)
    loading.remove()
    renderTreeDescendants(panel, res, isCurrent)
  } catch (e) {
    if (!isCurrent()) return
    loading.remove()
    renderTreeDescendantError(panel, e, snapshot, directoryPath, entry)
  }
}

function validateDirectoryHistoryResponse(
  res: DirectoryHistoryResponse,
  path: string,
  snapshot: string,
): void {
  if (!res || res.snapshot_id !== snapshot || res.path !== path) {
    throw new SnapshotError(
      'directory history response does not match the rendered directory/snapshot',
      409,
      'snapshot_mismatch',
    )
  }
  if (!Array.isArray(res.entries)) {
    throw new Error('directory history response has no entries array')
  }
}

function renderDirectoryHistoryPartial(
  res: DirectoryHistoryResponse,
): HTMLElement {
  const reasons = Array.isArray(res.incomplete_reasons)
    ? res.incomplete_reasons
    : []
  const scan = reasons.includes('commit_scan_limit_reached')
  const output = reasons.includes('output_byte_limit_reached')
  const shallow = res.shallow === true || reasons.includes('shallow_repository')
  const otherReasons = reasons.filter(
    (reason) =>
      reason !== 'commit_scan_limit_reached' &&
      reason !== 'output_byte_limit_reached' &&
      reason !== 'shallow_repository',
  )
  const block = el(
    'div',
    'directory-history-partial',
    `Partial directory history (${reasons.join(', ') || 'incomplete'}): this is not complete.`,
  )
  block.dataset.complete = 'false'
  block.dataset.incompleteReasons = reasons.join(',')
  block.dataset.truncated = String(res.truncated)
  block.dataset.shallow = String(res.shallow)
  block.setAttribute('role', 'status')
  if (scan) {
    block.appendChild(
      el(
        'div',
        'directory-history-partial-scan',
        'Scan cap (commit_scan_limit_reached): not all commits were checked.',
      ),
    )
  }
  if (output) {
    block.appendChild(
      el(
        'div',
        'directory-history-partial-output directory-history-partial-bytes',
        'Output byte cap (output_byte_limit_reached): output was truncated.',
      ),
    )
  }
  if (shallow) {
    block.appendChild(
      el(
        'div',
        'directory-history-partial-shallow',
        'Shallow clone (shallow_repository): history may be incomplete.',
      ),
    )
  }
  if (otherReasons.length > 0) {
    block.appendChild(
      el(
        'div',
        'directory-history-partial-other',
        `Other incomplete reason: ${otherReasons.join(', ')}`,
      ),
    )
  } else if (res.truncated && !scan && !output) {
    block.appendChild(
      el(
        'div',
        'directory-history-partial-other',
        'Output was truncated by a server cap.',
      ),
    )
  }
  return block
}

function renderDirectoryHistoryEntry(entry: FileHistoryEntry): HTMLElement {
  const row = el('div', 'directory-history-entry')
  row.dataset.commit = entry.commit
  row.dataset.parents = entry.parents.join(',')
  row.dataset.authorName = entry.author_name
  row.dataset.authorEmail = entry.author_email
  row.dataset.authorTime = String(entry.author_time)
  row.dataset.committerTime = String(entry.committer_time)
  row.dataset.subject = entry.subject
  const top = el('div', 'directory-history-entry-top')
  top.appendChild(el('span', 'directory-history-commit', entry.commit))
  top.appendChild(
    el('span', 'directory-history-entry-subject', entry.subject),
  )
  row.appendChild(top)
  row.appendChild(
    el(
      'div',
      'directory-history-entry-meta',
      `${entry.author_name} <${entry.author_email}> · author ${formatHistoryTime(entry.author_time)} · commit ${formatHistoryTime(entry.committer_time)}`,
    ),
  )
  return row
}

function renderDirectoryHistory(
  panel: HTMLElement,
  res: DirectoryHistoryResponse,
) {
  const body = el('div', 'directory-history-body')
  body.dataset.snapshotId = res.snapshot_id
  body.dataset.path = res.path
  body.dataset.recordedCommit = res.recorded_commit
  body.dataset.complete = String(res.complete)
  body.dataset.truncated = String(res.truncated)
  body.dataset.shallow = String(res.shallow)
  body.dataset.hasNext = String(res.has_next)
  body.dataset.rangeExhausted = String(res.range_exhausted)
  body.dataset.renamesFollowed = String(res.renames_followed)
  body.appendChild(
    el(
      'div',
      'directory-history-recorded',
      `Recorded commit ${res.recorded_commit} · snapshot ${res.snapshot_id}`,
    ),
  )
  body.appendChild(el('div', 'directory-history-path', res.path))
  body.appendChild(
    el(
      'div',
      'directory-history-range',
      `Entries ${res.entries.length} · commits scanned ${res.commits_scanned} · output ${res.output_bytes} bytes · max commits scanned ${res.max_commits_scanned} · max output bytes ${res.max_output_bytes}`,
    ),
  )
  if (!res.complete) {
    body.appendChild(renderDirectoryHistoryPartial(res))
  } else {
    body.appendChild(
      el(
        'div',
        'directory-history-complete',
        `Complete within the returned bounds (${res.entries.length} entries).`,
      ),
    )
  }
  if (res.has_next) {
    body.appendChild(
      el(
        'div',
        'directory-history-has-next',
        'More commits remain uninspected within the returned bounds (has_next=true); this view does not provide pagination.',
      ),
    )
  }
  body.appendChild(
    el(
      'div',
      'directory-history-rename-note',
      res.rename_boundary_note ||
        'Directory history follows this literal repo-relative directory path only; directory renames are not followed.',
    ),
  )
  if (res.entries.length === 0) {
    if (res.complete) {
      body.appendChild(
        el(
          'div',
          'directory-history-empty',
          'No directory history entries for this directory in the pinned snapshot.',
        ),
      )
    } else {
      body.appendChild(
        el(
          'div',
          'directory-history-empty-partial',
          'No entries were returned in this partial result; this is not a complete empty history.',
        ),
      )
    }
  } else {
    const list = el('div', 'directory-history-entries')
    for (const entry of res.entries) {
      list.appendChild(renderDirectoryHistoryEntry(entry))
    }
    body.appendChild(list)
  }
  panel.appendChild(body)
}

function renderDirectoryHistoryError(
  panel: HTMLElement,
  error: unknown,
  snapshot: string,
) {
  let code = 'request_failed'
  let status: number | null = null
  let title = 'Directory history failed'
  let message = String(error)
  if (error instanceof SnapshotError) {
    code = error.code || 'snapshot_mismatch'
    status = error.status
    const titles: Record<string, string> = {
      snapshot_mismatch: 'Snapshot mismatch',
      history_object_missing: 'History object missing',
      snapshot_revision_unavailable: 'Snapshot revision unavailable',
      history_repository_unavailable: 'History repository unavailable',
      history_repository_unsupported: 'History repository unsupported',
    }
    title = titles[code] ?? 'Directory history unavailable'
    message = error.message
    if (code === 'snapshot_mismatch') {
      message =
        `${message}. No fallback to the current snapshot was performed (requested pin ${snapshot}).`
    }
  } else if (error instanceof ApiError) {
    code = error.code || `http_${error.status}`
    status = error.status
    title =
      error.status === 404
        ? 'Directory unavailable'
        : error.status >= 500
          ? 'Directory history failed'
          : 'Directory history request rejected'
    if (code === 'history_object_missing') title = 'History object missing'
    if (code === 'snapshot_revision_unavailable') title = 'Snapshot revision unavailable'
    message = `HTTP ${error.status}: ${error.message}`
  }
  const body = el('div', 'directory-history-body')
  const box = el(
    'div',
    code === 'snapshot_mismatch'
      ? 'directory-history-error directory-history-snapshot-mismatch'
      : status === 404 || code === 'history_object_missing'
        ? 'directory-history-error directory-history-unavailable'
        : 'directory-history-error',
    `${title} (${code}): ${message}`,
  )
  box.dataset.errorCode = code
  if (status !== null) box.dataset.httpStatus = String(status)
  box.setAttribute('role', 'alert')
  body.appendChild(box)
  panel.appendChild(body)
}

async function openDirectoryHistory(
  path: string,
  entry: HTMLButtonElement,
) {
  const directoryPath = directoryHistoryPath(path)
  const snapshot = snapshotId
  if (!directoryPath || !snapshot || directoryHistoryCapability !== true) return
  if (currentPath !== null) return
  // Opening directory history supersedes any open/pending descendant panel,
  // dropping its token/panel state and stale late responses.
  invalidateTreeDescendantPanel()
  invalidateRelationshipsPanel()
  invalidateRefPreviewPanel()
  const epoch = viewEpoch
  const detail = detailEpoch
  const activeLoadingSession = activeDirectoryHistoryPageSession
  const activeLoading =
    activeLoadingSession !== null &&
    activeLoadingSession.panel.isConnected &&
    activeLoadingSession.panelToken === directoryHistoryPanel?.token &&
    (activeLoadingSession.inFlight || activeLoadingSession.restarting)
  if (
    directoryHistoryPanel &&
    directoryHistoryPanel.path === directoryPath &&
    directoryHistoryPanel.snapshot === snapshot &&
    directoryHistoryPanel.epoch === epoch &&
    directoryHistoryPanel.detail === detail &&
    directoryHistoryPanel.token === directoryHistoryToken &&
    (xrefEl.querySelector(
      '.directory-history-panel .directory-history-loading',
    ) ||
      activeLoading)
  ) {
    return
  }
  const activePaged = activeDirectoryHistoryPageSession
  if (
    directoryHistoryPanel &&
    directoryHistoryPanel.path === directoryPath &&
    directoryHistoryPanel.snapshot === snapshot &&
    directoryHistoryPanel.epoch === epoch &&
    directoryHistoryPanel.detail === detail &&
    directoryHistoryPanel.token === directoryHistoryToken &&
    activePaged &&
    activePaged.panelToken === directoryHistoryPanel.token &&
    activePaged.pagesLoaded > 0 &&
    activePaged.bodyEl?.isConnected &&
    isDirectoryHistoryPageSessionCurrent(activePaged) &&
    !activePaged.inFlight &&
    !activePaged.restarting
  ) {
    // A successfully loaded idle paged panel is reused in place: keep the
    // panel, rows, progress and in-memory continuation token with zero new
    // requests. Hand focus to the focusable panel only when activation came
    // from the entry or neutral body state; never steal user-moved focus.
    const active = document.activeElement
    const neutral =
      active === null ||
      active === document.body ||
      active === document.documentElement
    if (active === entry || neutral) {
      activePaged.panel.tabIndex = -1
      activePaged.panel.focus({ preventScroll: true })
    }
    return
  }
  const token = ++directoryHistoryToken
  directoryHistoryPanel = { token, path: directoryPath, snapshot, epoch, detail }
  const panel = el('div', 'directory-history-panel')
  panel.dataset.path = directoryPath
  panel.dataset.snapshotId = snapshot
  panel.setAttribute('role', 'region')
  panel.setAttribute('aria-label', 'Directory history')
  const close = () => {
    if (directoryHistoryPanel?.token !== token) return
    directoryHistoryToken += 1
    directoryHistoryPanel = null
    directoryHistoryPageToken += 1
    const active = activeDirectoryHistoryPageSession
    activeDirectoryHistoryPageSession = null
    if (active) clearStaleDirectoryHistoryPageSession(active)
    xrefEl.replaceChildren(
      el('div', 'xref-empty', 'Cross references appear here.'),
    )
    xrefEl.scrollTop = 0
    if (epoch === viewEpoch && entry.isConnected) entry.focus()
  }
  const head = el('div', 'directory-history-head')
  head.appendChild(el('div', 'directory-history-title', 'Directory history'))
  const closeButton = el('button', 'directory-history-close', 'Close')
  closeButton.type = 'button'
  closeButton.setAttribute('aria-label', 'Close directory history panel')
  closeButton.onclick = close
  head.appendChild(closeButton)
  panel.appendChild(head)
  panel.appendChild(
    el(
      'div',
      'directory-history-meta',
      `Pinned snapshot ${snapshot} · directory ${directoryPath}`,
    ),
  )
  const loading = el(
    'div',
    'loading directory-history-loading',
    'Loading directory history…',
  )
  panel.appendChild(loading)
  xrefEl.replaceChildren(panel)
  xrefEl.scrollTop = 0
  if (canUseDirectoryHistoryPages(directoryPath, snapshot)) {
    void openPagedDirectoryHistory(
      panel,
      loading,
      directoryPath,
      snapshot,
      epoch,
      detail,
      token,
      entry,
    )
    return
  }
  const isCurrent = () =>
    directoryHistoryToken === token &&
    directoryHistoryPanel?.token === token &&
    epoch === viewEpoch &&
    detail === detailEpoch &&
    snapshotId === snapshot &&
    currentPath === null &&
    panel.isConnected
  try {
    // Exactly snapshot_id + path, encoded once; budgets are intentionally
    // omitted so the server uses the library defaults, and no other query
    // parameters are ever sent.
    const res = await api<DirectoryHistoryResponse>(
      `/api/v1/directory/history?snapshot_id=${qs(snapshot)}&path=${qs(directoryPath)}`,
      { requireSnapshot: false, path: directoryPath },
    )
    if (!isCurrent()) return
    validateDirectoryHistoryResponse(res, directoryPath, snapshot)
    loading.remove()
    renderDirectoryHistory(panel, res)
  } catch (e) {
    if (!isCurrent()) return
    loading.remove()
    renderDirectoryHistoryError(panel, e, snapshot)
  }
}

function canUseDirectoryHistoryPages(path: string, snapshot: string): boolean {
  return (
    directoryHistoryPagesCapability === true &&
    directoryHistoryCapability === true &&
    path.length > 0 &&
    path === directoryHistoryPath(path) &&
    snapshot.length > 0 &&
    snapshot === snapshotId &&
    currentPath === null
  )
}

function isDirectoryHistoryPageSessionCurrent(
  session: DirectoryHistoryPageSession,
): boolean {
  return (
    directoryHistoryPagesCapability === true &&
    directoryHistoryCapability === true &&
    session.identity === directoryHistoryPageToken &&
    activeDirectoryHistoryPageSession === session &&
    directoryHistoryPanel?.token === session.panelToken &&
    directoryHistoryPanel.path === session.path &&
    directoryHistoryPanel.snapshot === session.snapshot &&
    session.epoch === viewEpoch &&
    session.detail === detailEpoch &&
    currentPath === null &&
    snapshotId === session.snapshot &&
    session.panel.isConnected
  )
}

function validateDirectoryHistoryPageResponse(
  res: DirectoryHistoryPageResponse,
  path: string,
  snapshot: string,
): void {
  if (!res || res.snapshot_id !== snapshot || res.path !== path) {
    throw new SnapshotError(
      'directory history page response does not match the rendered directory/snapshot',
      409,
      'snapshot_mismatch',
    )
  }
  if (!Array.isArray(res.entries)) {
    throw new Error('directory history page response has no entries array')
  }
  if (
    res.has_next === true &&
    (typeof res.next_page_token !== 'string' ||
      res.next_page_token.length === 0)
  ) {
    throw new Error(
      'directory history page response has_next without next_page_token',
    )
  }
}

function directoryHistoryPageErrorDetails(
  error: unknown,
  snapshot: string,
): { code: string; title: string; message: string; status: number | null } {
  if (error instanceof SnapshotError) {
    const code = error.code || 'snapshot_mismatch'
    const titles: Record<string, string> = {
      snapshot_mismatch: 'Snapshot mismatch',
      directory_history_pages_unavailable: 'Paged directory history unavailable',
      directory_history_page_conflict: 'Directory history page position conflict',
      directory_history_page_mismatch: 'Directory history page token mismatch',
      history_object_missing: 'History object missing',
      snapshot_revision_unavailable: 'Snapshot revision unavailable',
      history_repository_unavailable: 'History repository unavailable',
      history_repository_unsupported: 'History repository unsupported',
    }
    let message = error.message
    if (code === 'snapshot_mismatch') {
      message =
        `${message}. No fallback to the current snapshot was performed (requested pin ${snapshot}).`
    }
    return {
      code,
      title: titles[code] ?? 'Directory history request conflict',
      message,
      status: error.status,
    }
  }
  if (error instanceof ApiError) {
    const code = error.code || `http_${error.status}`
    const titles: Record<string, string> = {
      invalid_page_token: 'Invalid directory history page token',
      directory_history_page_unavailable: 'Directory history page unavailable',
      directory_history_page_conflict: 'Directory history page position conflict',
      directory_history_page_mismatch: 'Directory history page token mismatch',
      directory_history_pages_unavailable: 'Paged directory history unavailable',
      directory_history_pages_capacity_reached:
        'Directory history page capacity reached',
      snapshot_mismatch: 'Snapshot mismatch',
      not_found: 'Directory unavailable',
      history_object_missing: 'History object missing',
      snapshot_revision_unavailable: 'Snapshot revision unavailable',
      history_repository_unavailable: 'History repository unavailable',
      history_repository_unsupported: 'History repository unsupported',
    }
    return {
      code,
      title:
        titles[code] ??
        (error.status >= 500
          ? 'Directory history request failed'
          : error.status === 404
            ? 'Directory unavailable'
            : 'Directory history request rejected'),
      message: `HTTP ${error.status}: ${error.message}`,
      status: error.status,
    }
  }
  return {
    code: 'request_failed',
    title: 'Directory history request failed',
    message: String(error),
    status: null,
  }
}

function focusDirectoryHistoryFallback(session: DirectoryHistoryPageSession) {
  if (session.statusEl?.isConnected) {
    session.statusEl.tabIndex = -1
    session.statusEl.focus({ preventScroll: true })
    return
  }
  if (session.panel.isConnected) {
    session.panel.tabIndex = -1
    session.panel.focus({ preventScroll: true })
  }
}

function buildPagedDirectoryHistoryBody(
  panel: HTMLElement,
  res: DirectoryHistoryPageResponse,
  session: DirectoryHistoryPageSession,
  replaceExisting = false,
) {
  const body = el('div', 'directory-history-body')
  const range = el('div', 'directory-history-range', '')
  const status = el('div', 'directory-history-status')
  const list = el('div', 'directory-history-entries')
  const controls = el('div', 'directory-history-controls')
  body.appendChild(
    el(
      'div',
      'directory-history-recorded',
      `Recorded commit ${res.recorded_commit} · snapshot ${res.snapshot_id}`,
    ),
  )
  body.appendChild(el('div', 'directory-history-path', res.path))
  body.appendChild(range)
  body.appendChild(status)
  body.appendChild(
    el(
      'div',
      'directory-history-rename-note',
      res.rename_boundary_note ||
        'Directory history follows this literal repo-relative directory path only; directory renames are not followed.',
    ),
  )
  body.appendChild(list)
  body.appendChild(controls)
  if (replaceExisting && session.bodyEl?.isConnected) {
    session.bodyEl.replaceWith(body)
  } else {
    panel.appendChild(body)
  }
  session.bodyEl = body
  session.rangeEl = range
  session.statusEl = status
  session.listEl = list
  session.controlsEl = controls
}

function appendPagedDirectoryHistoryEntries(
  session: DirectoryHistoryPageSession,
  entries: FileHistoryEntry[],
) {
  if (!session.listEl) return
  for (const entry of entries) {
    session.listEl.appendChild(renderDirectoryHistoryEntry(entry))
  }
}

function renderPagedDirectoryHistoryStatus(
  session: DirectoryHistoryPageSession,
  res: DirectoryHistoryPageResponse,
) {
  const status = session.statusEl
  if (!status) return
  status.replaceChildren()
  const reasons = Array.isArray(res.incomplete_reasons)
    ? res.incomplete_reasons
    : []
  const showPartial =
    res.truncated === true ||
    res.shallow === true ||
    reasons.length > 0 ||
    (res.complete === false && res.has_next !== true)
  if (showPartial) status.appendChild(renderDirectoryHistoryPartial(res))
  if (res.has_next === true) {
    status.appendChild(
      el(
        'div',
        'directory-history-more-status',
        'More directory history entries are available.',
      ),
    )
  } else if (res.complete === true && !showPartial) {
    status.appendChild(
      el(
        'div',
        'directory-history-complete',
        `Complete — all directory history entries for the pinned snapshot were loaded (${session.entries.length} entries across ${session.pagesLoaded} page${session.pagesLoaded === 1 ? '' : 's'}).`,
      ),
    )
  } else {
    status.appendChild(
      el(
        'div',
        'directory-history-terminal-partial',
        'No more pages are available; this directory history is partial (not complete).',
      ),
    )
  }
  if (res.entries.length === 0) {
    status.appendChild(
      el(
        'div',
        'directory-history-page-empty',
        session.entries.length === 0
          ? 'This page returned no directory history entries.'
          : 'This page returned no additional directory history entries.',
      ),
    )
  }
  if (session.entries.length === 0) {
    if (
      res.complete === true &&
      res.has_next !== true &&
      !showPartial
    ) {
      status.appendChild(
        el(
          'div',
          'directory-history-empty',
          'No directory history entries for this directory in the pinned snapshot.',
        ),
      )
    } else {
      status.appendChild(
        el(
          'div',
          'directory-history-empty-partial',
          'No entries were returned in this partial result; this is not a complete empty history.',
        ),
      )
    }
  }
}

function updatePagedDirectoryHistoryView(
  session: DirectoryHistoryPageSession,
  res: DirectoryHistoryPageResponse,
) {
  const body = session.bodyEl
  if (
    !body ||
    !session.rangeEl ||
    !session.statusEl ||
    !session.controlsEl
  ) {
    return
  }
  const focusWasOnMore =
    document.activeElement instanceof HTMLElement &&
    document.activeElement.classList.contains('directory-history-more')
  const reasons = Array.isArray(res.incomplete_reasons)
    ? res.incomplete_reasons
    : []
  body.dataset.snapshotId = res.snapshot_id
  body.dataset.path = res.path
  body.dataset.recordedCommit = res.recorded_commit
  body.dataset.complete = String(res.complete)
  body.dataset.truncated = String(res.truncated)
  body.dataset.shallow = String(res.shallow)
  body.dataset.hasNext = String(res.has_next)
  body.dataset.rangeExhausted = String(res.range_exhausted)
  body.dataset.renamesFollowed = String(res.renames_followed)
  body.dataset.pagesLoaded = String(session.pagesLoaded)
  body.dataset.pageSize = String(res.page_size)
  body.dataset.incompleteReasons = reasons.join(',')
  delete body.dataset.error
  delete body.dataset.errorCode
  delete body.dataset.restarting
  session.rangeEl.textContent =
    `Entries ${session.entries.length} (${session.pagesLoaded} page${session.pagesLoaded === 1 ? '' : 's'})` +
    ` · commits scanned ${res.commits_scanned} · output ${res.output_bytes} bytes` +
    ` · page size ${res.page_size}` +
    ` · max commits scanned ${res.max_commits_scanned}` +
    ` · max output bytes ${res.max_output_bytes}`
  renderPagedDirectoryHistoryStatus(session, res)
  session.controlsEl.replaceChildren()
  let newMore: HTMLButtonElement | null = null
  if (
    !session.failed &&
    !session.restarting &&
    res.has_next === true &&
    typeof session.nextToken === 'string' &&
    session.nextToken.length > 0
  ) {
    const more = el('button', 'file-link directory-history-more', 'Load more')
    more.type = 'button'
    more.setAttribute('aria-label', 'Load more directory history entries')
    more.setAttribute('aria-disabled', 'false')
    more.setAttribute('aria-busy', 'false')
    more.onclick = () => void loadMoreDirectoryHistory(session)
    session.controlsEl.appendChild(more)
    newMore = more
  }
  if (focusWasOnMore) {
    if (newMore) newMore.focus({ preventScroll: true })
    else focusDirectoryHistoryFallback(session)
  }
}

function renderPagedDirectoryHistoryError(
  session: DirectoryHistoryPageSession,
  error: unknown,
) {
  const active = document.activeElement
  const focusWasOperational =
    active instanceof HTMLElement &&
    session.panel.contains(active) &&
    ((session.controlsEl?.contains(active) ?? false) ||
      (session.statusEl?.contains(active) ?? false) ||
      active === session.statusEl ||
      active === session.controlsEl)
  session.failed = true
  session.nextToken = null
  session.inFlight = false
  session.restarting = false
  const details = directoryHistoryPageErrorDetails(error, session.snapshot)
  const status = session.statusEl
  const controls = session.controlsEl
  if (!status || !controls) return
  const box = el(
    'div',
    'directory-history-error directory-history-page-error',
    `${details.title} (${details.code}): ${details.message}`,
  )
  box.dataset.errorCode = details.code
  if (details.status !== null) {
    box.dataset.httpStatus = String(details.status)
  }
  box.setAttribute('role', 'alert')
  status.replaceChildren(box)
  const reload = el(
    'button',
    'file-link directory-history-reload',
    'Reload directory history',
  )
  reload.type = 'button'
  reload.title = 'Start again from the first directory history page'
  reload.setAttribute('aria-label', 'Reload directory history from the first page')
  reload.setAttribute('aria-disabled', 'false')
  reload.onclick = () => {
    if (
      isDirectoryHistoryPageSessionCurrent(session) &&
      !session.restarting
    ) {
      void restartPagedDirectoryHistory(session)
    }
  }
  controls.replaceChildren(reload)
  if (session.bodyEl) {
    session.bodyEl.dataset.errorCode = details.code
    session.bodyEl.dataset.error = 'true'
    delete session.bodyEl.dataset.restarting
  }
  if (focusWasOperational && isDirectoryHistoryPageSessionCurrent(session)) {
    reload.focus({ preventScroll: true })
  }
}

async function restartPagedDirectoryHistory(
  session: DirectoryHistoryPageSession,
) {
  if (!isDirectoryHistoryPageSessionCurrent(session) || session.restarting) {
    return
  }
  const active = document.activeElement
  const focusWasOperational =
    active instanceof HTMLElement &&
    session.panel.contains(active) &&
    ((session.controlsEl?.contains(active) ?? false) ||
      (session.statusEl?.contains(active) ?? false) ||
      active === session.statusEl ||
      active === session.controlsEl)
  const identity = ++directoryHistoryPageToken
  session.identity = identity
  session.restarting = true
  session.failed = false
  session.nextToken = null
  session.inFlight = false
  if (session.bodyEl) {
    delete session.bodyEl.dataset.error
    delete session.bodyEl.dataset.errorCode
    session.bodyEl.dataset.restarting = 'true'
  }
  session.statusEl?.replaceChildren(
    el(
      'div',
      'loading directory-history-reloading',
      'Reloading directory history…',
    ),
  )
  session.controlsEl?.replaceChildren()
  if (focusWasOperational) focusDirectoryHistoryFallback(session)
  try {
    // Explicit reload starts a fresh first page with the fixed original pin;
    // it never retries/consumes the old opaque token or falls back to CURRENT.
    const res = await api<DirectoryHistoryPageResponse>(
      `/api/v1/directory/history/pages?snapshot_id=${qs(session.snapshot)}&path=${qs(session.path)}`,
      { requireSnapshot: false, path: session.path },
    )
    if (
      !isDirectoryHistoryPageSessionCurrent(session) ||
      session.identity !== identity
    ) {
      clearStaleDirectoryHistoryPageSession(session)
      return
    }
    validateDirectoryHistoryPageResponse(res, session.path, session.snapshot)
    const activeNow = document.activeElement
    const keepFocus =
      activeNow instanceof HTMLElement &&
      session.panel.contains(activeNow) &&
      ((session.statusEl?.contains(activeNow) ?? false) ||
        (session.controlsEl?.contains(activeNow) ?? false) ||
        activeNow === session.statusEl ||
        activeNow === session.controlsEl)
    session.restarting = false
    session.failed = false
    session.inFlight = false
    session.entries = [...res.entries]
    session.pagesLoaded = 1
    session.nextToken = res.has_next === true ? res.next_page_token : null
    buildPagedDirectoryHistoryBody(session.panel, res, session, true)
    appendPagedDirectoryHistoryEntries(session, res.entries)
    updatePagedDirectoryHistoryView(session, res)
    if (keepFocus) {
      const more =
        session.controlsEl?.querySelector<HTMLButtonElement>(
          '.directory-history-more',
        )
      if (more) more.focus({ preventScroll: true })
      else focusDirectoryHistoryFallback(session)
    }
  } catch (e) {
    if (
      !isDirectoryHistoryPageSessionCurrent(session) ||
      session.identity !== identity
    ) {
      clearStaleDirectoryHistoryPageSession(session)
      return
    }
    renderPagedDirectoryHistoryError(session, e)
  }
}

async function loadMoreDirectoryHistory(
  session: DirectoryHistoryPageSession,
) {
  if (!isDirectoryHistoryPageSessionCurrent(session)) return
  if (session.inFlight || session.failed || session.restarting) return
  const token = session.nextToken
  if (typeof token !== 'string' || token.length === 0) return
  if (!canUseDirectoryHistoryPages(session.path, session.snapshot)) return
  const identity = session.identity
  session.inFlight = true
  const button =
    session.controlsEl?.querySelector<HTMLButtonElement>(
      '.directory-history-more',
    )
  if (button) {
    // Keep the button focusable; inFlight + aria-disabled reject duplicate
    // clicks/Enter without dropping keyboard focus to <body>.
    button.setAttribute('aria-disabled', 'true')
    button.setAttribute('aria-busy', 'true')
    button.textContent = 'Loading more…'
  }
  try {
    // #96 continuation requests accept ONLY page_token; requireSnapshot=false
    // prevents api() from auto-appending snapshot_id/path/page_size.
    const res = await api<DirectoryHistoryPageResponse>(
      `/api/v1/directory/history/pages?page_token=${qs(token)}`,
      { requireSnapshot: false, path: session.path },
    )
    if (
      !isDirectoryHistoryPageSessionCurrent(session) ||
      session.identity !== identity ||
      session.nextToken !== token
    ) {
      clearStaleDirectoryHistoryPageSession(session)
      return
    }
    validateDirectoryHistoryPageResponse(res, session.path, session.snapshot)
    session.inFlight = false
    session.pagesLoaded += 1
    session.entries.push(...res.entries)
    session.nextToken = res.has_next === true ? res.next_page_token : null
    appendPagedDirectoryHistoryEntries(session, res.entries)
    updatePagedDirectoryHistoryView(session, res)
  } catch (e) {
    if (
      !isDirectoryHistoryPageSessionCurrent(session) ||
      session.identity !== identity
    ) {
      clearStaleDirectoryHistoryPageSession(session)
      return
    }
    renderPagedDirectoryHistoryError(session, e)
  }
}

async function openPagedDirectoryHistory(
  panel: HTMLElement,
  loading: HTMLElement,
  path: string,
  snapshot: string,
  epoch: number,
  detail: number,
  panelToken: number,
  entry: HTMLButtonElement,
) {
  const identity = ++directoryHistoryPageToken
  const session: DirectoryHistoryPageSession = {
    identity,
    panelToken,
    path,
    snapshot,
    epoch,
    detail,
    nextToken: null,
    inFlight: true,
    restarting: false,
    failed: false,
    entries: [],
    pagesLoaded: 0,
    panel,
    bodyEl: null,
    rangeEl: null,
    statusEl: null,
    listEl: null,
    controlsEl: null,
  }
  activeDirectoryHistoryPageSession = session
  try {
    // #96 first request: exactly snapshot_id + normalized literal path
    // (page_size omitted to use server default); no fallback to #94 one-shot.
    const res = await api<DirectoryHistoryPageResponse>(
      `/api/v1/directory/history/pages?snapshot_id=${qs(snapshot)}&path=${qs(path)}`,
      { requireSnapshot: false, path },
    )
    if (!isDirectoryHistoryPageSessionCurrent(session)) {
      clearStaleDirectoryHistoryPageSession(session)
      return
    }
    validateDirectoryHistoryPageResponse(res, path, snapshot)
    loading.remove()
    session.inFlight = false
    session.pagesLoaded = 1
    session.entries = [...res.entries]
    session.nextToken = res.has_next === true ? res.next_page_token : null
    buildPagedDirectoryHistoryBody(panel, res, session)
    appendPagedDirectoryHistoryEntries(session, res.entries)
    updatePagedDirectoryHistoryView(session, res)
  } catch (e) {
    if (!isDirectoryHistoryPageSessionCurrent(session)) {
      clearStaleDirectoryHistoryPageSession(session)
      return
    }
    loading.remove()
    session.inFlight = false
    activeDirectoryHistoryPageSession = null
    directoryHistoryPageToken += 1
    renderDirectoryHistoryError(panel, e, snapshot)
    // Only a first-page failure panel (no successfully loaded rows) gets an
    // explicit retry entry; #94's one-shot behavior is unchanged.
    const body = panel.querySelector<HTMLElement>('.directory-history-body')
    if (body) {
      const retry = el(
        'button',
        'file-link directory-history-retry',
        'Retry directory history',
      )
      retry.type = 'button'
      retry.setAttribute(
        'aria-label',
        'Retry loading directory history from the first page',
      )
      retry.onclick = () => {
        if (panel.isConnected) void openDirectoryHistory(path, entry)
      }
      body.appendChild(retry)
    }
  }
}

function canUseFileHistoryPages(path: string, snapshot: string): boolean {
  return (
    fileHistoryPagesCapability === true &&
    snapshot.length > 0 &&
    snapshot === snapshotId &&
    currentPath === path
  )
}

function isFileHistoryPageSessionCurrent(
  session: FileHistoryPageSession,
): boolean {
  return (
    fileHistoryPagesCapability === true &&
    session.identity === fileHistoryPageToken &&
    activeFileHistoryPageSession === session &&
    fileHistoryPanel?.token === session.panelToken &&
    session.epoch === viewEpoch &&
    session.detail === detailEpoch &&
    currentPath === session.path &&
    snapshotId === session.snapshot &&
    session.panel.isConnected
  )
}

function validateFileHistoryPageResponse(
  res: FileHistoryPageResponse,
  path: string,
  snapshot: string,
): void {
  if (!res || res.snapshot_id !== snapshot || res.path !== path) {
    throw new SnapshotError(
      'history page response does not match the rendered path/snapshot',
      409,
      'snapshot_mismatch',
    )
  }
  if (!Array.isArray(res.entries)) {
    throw new Error('history page response has no entries array')
  }
  if (res.has_next === true) {
    if (typeof res.next_page_token !== 'string' || res.next_page_token.length === 0) {
      throw new Error('history page response has_next without next_page_token')
    }
  }
}

function historyPageErrorDetails(error: unknown): {
  code: string
  title: string
  message: string
} {
  if (error instanceof SnapshotError) {
    const code = error.code || 'snapshot_mismatch'
    const titles: Record<string, string> = {
      snapshot_mismatch: 'Snapshot mismatch',
      file_history_page_conflict: 'History page position conflict',
      file_history_page_mismatch: 'History page token mismatch',
      file_history_pages_unavailable: 'Paged history unavailable',
    }
    return {
      code,
      title: titles[code] ?? 'History request conflict',
      message: error.message,
    }
  }
  if (error instanceof ApiError) {
    const code = error.code || `http_${error.status}`
    const titles: Record<string, string> = {
      invalid_page_token: 'Invalid history page token',
      file_history_page_unavailable: 'History page unavailable',
      file_history_page_conflict: 'History page position conflict',
      file_history_page_mismatch: 'History page token mismatch',
      file_history_pages_unavailable: 'Paged history unavailable',
      snapshot_mismatch: 'Snapshot mismatch',
    }
    return {
      code,
      title:
        titles[code] ??
        (error.status >= 500 ? 'History request failed' : 'History request rejected'),
      message: `HTTP ${error.status}: ${error.message}`,
    }
  }
  return {
    code: 'request_failed',
    title: 'History request failed',
    message: String(error),
  }
}

function focusHistoryPanelFallback(session: FileHistoryPageSession) {
  const status = session.statusEl
  if (status?.isConnected) {
    status.tabIndex = -1
    status.focus({ preventScroll: true })
    return
  }
  if (session.panel.isConnected) {
    session.panel.tabIndex = -1
    session.panel.focus({ preventScroll: true })
  }
}

function ensurePagedHistoryErrorShell(session: FileHistoryPageSession) {
  if (
    session.body?.isConnected &&
    session.statusEl &&
    session.listEl &&
    session.controlsEl
  ) {
    return
  }
  const body = el('div', 'file-history-body')
  body.dataset.snapshotId = session.snapshot
  body.dataset.path = session.path
  body.dataset.error = 'true'
  body.appendChild(el('div', 'file-history-path', session.path))
  const status = el('div', 'file-history-status')
  const list = el('div', 'file-history-entries')
  const controls = el('div', 'file-history-controls')
  body.appendChild(status)
  body.appendChild(list)
  body.appendChild(controls)
  if (session.body?.isConnected) session.body.replaceWith(body)
  else session.panel.appendChild(body)
  session.body = body
  session.rangeEl = null
  session.statusEl = status
  session.listEl = list
  session.controlsEl = controls
}

function buildPagedHistoryBody(
  panel: HTMLElement,
  res: FileHistoryPageResponse,
  session: FileHistoryPageSession,
  replaceExisting = false,
) {
  const body = el('div', 'file-history-body')
  const range = el('div', 'file-history-range', '')
  const status = el('div', 'file-history-status')
  const list = el('div', 'file-history-entries')
  const controls = el('div', 'file-history-controls')
  body.appendChild(
    el(
      'div',
      'file-history-subject',
      `Recorded commit ${res.recorded_commit} · snapshot ${res.snapshot_id}`,
    ),
  )
  body.appendChild(el('div', 'file-history-path', res.path))
  body.appendChild(range)
  body.appendChild(status)
  body.appendChild(
    el(
      'div',
      'file-history-rename-note',
      `${res.rename_boundary_note || 'File history follows this literal repo-relative path only; renames are not followed.'}`,
    ),
  )
  body.appendChild(list)
  body.appendChild(controls)
  if (replaceExisting && session.body?.isConnected) {
    session.body.replaceWith(body)
  } else {
    panel.appendChild(body)
  }
  session.body = body
  session.rangeEl = range
  session.statusEl = status
  session.listEl = list
  session.controlsEl = controls
}

function pagedHistoryVersionContext(
  session: FileHistoryPageSession,
  recordedCommit: string,
): FileHistoryVersionContext {
  const identity = session.identity
  const baseOrigin = location.origin
  const basePath = location.pathname
  return {
    path: session.path,
    snapshot: session.snapshot,
    recordedCommit,
    baseOrigin,
    basePath,
    isCurrent: () =>
      session.identity === identity &&
      isFileHistoryPageSessionCurrent(session) &&
      location.origin === baseOrigin &&
      location.pathname === basePath,
  }
}

function appendPagedHistoryEntries(
  session: FileHistoryPageSession,
  entries: FileHistoryEntry[],
  recordedCommit: string,
) {
  if (!session.listEl) return
  const ctx = pagedHistoryVersionContext(session, recordedCommit)
  for (const entry of entries) {
    session.listEl.appendChild(renderFileHistoryEntryRow(entry, ctx))
  }
}

function historyPartialBlock(res: FileHistoryPageResponse): HTMLElement | null {
  const reasons = Array.isArray(res.incomplete_reasons)
    ? res.incomplete_reasons
    : []
  const scan = reasons.includes('commit_scan_limit_reached')
  const bytes = reasons.includes('output_byte_limit_reached')
  const shallow = res.shallow === true || reasons.includes('shallow_repository')
  const otherReasons = reasons.filter(
    (reason) =>
      reason !== 'commit_scan_limit_reached' &&
      reason !== 'output_byte_limit_reached' &&
      reason !== 'shallow_repository',
  )
  if (!res.truncated && !res.shallow && reasons.length === 0) return null
  const block = el(
    'div',
    'file-history-partial',
    `Partial history (${reasons.join(', ') || 'incomplete'}): this is not complete.`,
  )
  block.dataset.complete = 'false'
  block.dataset.incompleteReasons = reasons.join(',')
  block.dataset.truncated = String(res.truncated)
  block.dataset.shallow = String(res.shallow)
  block.setAttribute('role', 'status')
  if (scan) {
    block.appendChild(
      el(
        'div',
        'file-history-partial-scan',
        'Scan cap (commit_scan_limit_reached): not all commits were checked.',
      ),
    )
  }
  if (bytes) {
    block.appendChild(
      el(
        'div',
        'file-history-partial-bytes',
        'Output byte cap (output_byte_limit_reached): output was truncated.',
      ),
    )
  }
  if (shallow) {
    block.appendChild(
      el(
        'div',
        'file-history-partial-shallow',
        'Shallow clone (shallow_repository): history may be incomplete.',
      ),
    )
  }
  if (otherReasons.length > 0) {
    block.appendChild(
      el(
        'div',
        'file-history-partial-other',
        `Other incomplete reason: ${otherReasons.join(', ')}`,
      ),
    )
  } else if (res.truncated && !scan && !bytes) {
    block.appendChild(
      el(
        'div',
        'file-history-partial-other',
        'Output was truncated by a server cap.',
      ),
    )
  }
  return block
}

function updatePagedHistoryView(
  session: FileHistoryPageSession,
  res: FileHistoryPageResponse,
) {
  const body = session.body
  if (!body || !session.rangeEl || !session.statusEl || !session.controlsEl) return
  const focusWasOnMore =
    document.activeElement instanceof HTMLElement &&
    document.activeElement.classList.contains('file-history-more')
  body.dataset.snapshotId = res.snapshot_id
  body.dataset.path = res.path
  body.dataset.recordedCommit = res.recorded_commit
  body.dataset.complete = String(res.complete)
  body.dataset.truncated = String(res.truncated)
  body.dataset.shallow = String(res.shallow)
  body.dataset.hasNext = String(res.has_next)
  body.dataset.rangeExhausted = String(res.range_exhausted)
  body.dataset.renamesFollowed = String(res.renames_followed)
  body.dataset.pagesLoaded = String(session.pagesLoaded)
  session.rangeEl.textContent =
    `Entries ${session.entries.length} (${session.pagesLoaded} page${session.pagesLoaded === 1 ? '' : 's'})` +
    ` · commits scanned ${res.commits_scanned} · output ${res.output_bytes} bytes` +
    ` · page size ${res.page_size} · max commits scanned ${res.max_commits_scanned}` +
    ` · max output bytes ${res.max_output_bytes}`

  const status = session.statusEl
  status.replaceChildren()
  if (session.entries.length === 0) {
    status.appendChild(
      el(
        'div',
        'file-history-empty',
        'No file history entries for this path in the pinned snapshot.',
      ),
    )
  }
  if (res.entries.length === 0) {
    status.appendChild(
      el(
        'div',
        'file-history-page-empty',
        session.entries.length === 0
          ? 'This page returned no history entries.'
          : 'This page returned no additional entries.',
      ),
    )
  }
  const partial = historyPartialBlock(res)
  if (partial) status.appendChild(partial)
  if (res.complete === true && res.has_next !== true) {
    status.appendChild(
      el(
        'div',
        'file-history-complete',
        `Complete — all history entries for the pinned snapshot were loaded (${session.entries.length} entries across ${session.pagesLoaded} page${session.pagesLoaded === 1 ? '' : 's'}).`,
      ),
    )
  } else if (res.has_next === true && !partial) {
    status.appendChild(
      el('div', 'file-history-more-status', 'More history entries are available.'),
    )
  }

  session.controlsEl.replaceChildren()
  let newMore: HTMLButtonElement | null = null
  if (
    !session.failed &&
    !session.restarting &&
    res.has_next === true &&
    typeof res.next_page_token === 'string' &&
    res.next_page_token.length > 0
  ) {
    const more = el(
      'button',
      'file-link file-history-more',
      'Load more',
    )
    more.type = 'button'
    more.setAttribute('aria-label', 'Load more file history entries')
    more.setAttribute('aria-disabled', 'false')
    more.setAttribute('aria-busy', 'false')
    more.onclick = () => void loadMoreFileHistory(session)
    session.controlsEl.appendChild(more)
    newMore = more
  }
  if (focusWasOnMore) {
    if (newMore) newMore.focus({ preventScroll: true })
    else focusHistoryPanelFallback(session)
  }
}

function renderPagedHistoryError(
  session: FileHistoryPageSession,
  error: unknown,
) {
  const details = historyPageErrorDetails(error)
  const active = document.activeElement
  const focusWasOperational =
    active instanceof HTMLElement &&
    session.panel.contains(active) &&
    ((session.controlsEl?.contains(active) ?? false) ||
      (session.statusEl?.contains(active) ?? false))
  session.failed = true
  session.nextToken = null
  session.inFlight = false
  session.restarting = false
  cancelFileHistoryVersionVerification()
  ensurePagedHistoryErrorShell(session)
  const box = el(
    'div',
    'file-history-error file-history-page-error',
    `${details.title} (${details.code}): ${details.message}`,
  )
  box.dataset.errorCode = details.code
  box.setAttribute('role', 'alert')
  const restart = el('button', 'file-link file-history-restart', 'Restart history')
  restart.type = 'button'
  restart.title = 'Start again from the first history page'
  restart.setAttribute('aria-label', 'Restart file history from the first page')
  restart.onclick = () => {
    if (!isFileHistoryPageSessionCurrent(session)) return
    void restartPagedFileHistory(session)
  }
  session.statusEl!.replaceChildren(box)
  session.controlsEl!.replaceChildren(restart)
  if (session.body) {
    session.body.dataset.errorCode = details.code
    session.body.dataset.error = 'true'
    delete session.body.dataset.restarting
  }
  if (focusWasOperational && isFileHistoryPageSessionCurrent(session)) {
    restart.focus({ preventScroll: true })
  }
}

async function restartPagedFileHistory(session: FileHistoryPageSession) {
  if (!isFileHistoryPageSessionCurrent(session) || session.restarting) return
  if (!canUseFileHistoryPages(session.path, session.snapshot)) return
  ensurePagedHistoryErrorShell(session)
  const active = document.activeElement
  const focusWasOperational =
    active instanceof HTMLElement &&
    session.panel.contains(active) &&
    ((session.controlsEl?.contains(active) ?? false) ||
      (session.statusEl?.contains(active) ?? false))
  // A fresh in-panel session identity invalidates any old continuation/error
  // while the still-readable old entries stay on screen.
  cancelFileHistoryVersionVerification()
  const identity = ++fileHistoryPageToken
  session.identity = identity
  session.restarting = true
  session.failed = false
  session.nextToken = null
  session.inFlight = false
  if (session.body) {
    session.body.dataset.restarting = 'true'
    delete session.body.dataset.error
    delete session.body.dataset.errorCode
  }
  session.statusEl!.replaceChildren(
    el(
      'div',
      'loading file-history-restart-loading',
      'Reloading history from the first page…',
    ),
  )
  session.controlsEl!.replaceChildren()
  if (focusWasOperational) focusHistoryPanelFallback(session)
  try {
    const res = await api<FileHistoryPageResponse>(
      `/api/v1/file/history/pages?snapshot_id=${qs(session.snapshot)}&path=${qs(session.path)}`,
      { requireSnapshot: false, path: session.path },
    )
    if (!isFileHistoryPageSessionCurrent(session) || session.identity !== identity) {
      return
    }
    validateFileHistoryPageResponse(res, session.path, session.snapshot)
    const activeNow = document.activeElement
    const keepFocus =
      activeNow instanceof HTMLElement &&
      session.panel.contains(activeNow) &&
      ((session.controlsEl?.contains(activeNow) ?? false) ||
        (session.statusEl?.contains(activeNow) ?? false))
    session.restarting = false
    session.failed = false
    session.inFlight = false
    session.pagesLoaded = 1
    session.entries = [...res.entries]
    session.nextToken = res.has_next === true ? res.next_page_token : null
    buildPagedHistoryBody(session.panel, res, session, true)
    appendPagedHistoryEntries(session, res.entries, res.recorded_commit)
    updatePagedHistoryView(session, res)
    if (keepFocus) {
      const more =
        session.controlsEl?.querySelector<HTMLButtonElement>('.file-history-more')
      if (more) more.focus({ preventScroll: true })
      else focusHistoryPanelFallback(session)
    }
  } catch (e) {
    if (!isFileHistoryPageSessionCurrent(session) || session.identity !== identity) {
      return
    }
    renderPagedHistoryError(session, e)
  }
}

async function loadMoreFileHistory(session: FileHistoryPageSession) {
  if (!isFileHistoryPageSessionCurrent(session)) return
  if (session.inFlight || session.failed || session.restarting) return
  const token = session.nextToken
  if (typeof token !== 'string' || token.length === 0) return
  if (!canUseFileHistoryPages(session.path, session.snapshot)) return
  const identity = session.identity
  session.inFlight = true
  const button =
    session.controlsEl?.querySelector<HTMLButtonElement>('.file-history-more')
  if (button) {
    // Keep the button focusable; inFlight + aria-disabled reject duplicates
    // without dropping keyboard focus to <body>.
    button.setAttribute('aria-disabled', 'true')
    button.setAttribute('aria-busy', 'true')
    button.textContent = 'Loading more…'
  }
  try {
    // #84 continuation requests accept ONLY page_token; requireSnapshot=false
    // prevents api() from auto-appending snapshot_id.
    const res = await api<FileHistoryPageResponse>(
      `/api/v1/file/history/pages?page_token=${qs(token)}`,
      { requireSnapshot: false, path: session.path },
    )
    if (
      !isFileHistoryPageSessionCurrent(session) ||
      session.identity !== identity ||
      session.nextToken !== token
    ) {
      return
    }
    validateFileHistoryPageResponse(res, session.path, session.snapshot)
    session.inFlight = false
    session.pagesLoaded += 1
    session.entries.push(...res.entries)
    session.nextToken = res.has_next === true ? res.next_page_token : null
    appendPagedHistoryEntries(session, res.entries, res.recorded_commit)
    updatePagedHistoryView(session, res)
  } catch (e) {
    if (
      !isFileHistoryPageSessionCurrent(session) ||
      session.identity !== identity
    ) {
      return
    }
    renderPagedHistoryError(session, e)
  }
}

async function openPagedFileHistory(
  panel: HTMLElement,
  loading: HTMLElement,
  path: string,
  snapshot: string,
  epoch: number,
  detail: number,
  panelToken: number,
) {
  const identity = ++fileHistoryPageToken
  const session: FileHistoryPageSession = {
    identity,
    panelToken,
    path,
    snapshot,
    epoch,
    detail,
    nextToken: null,
    inFlight: true,
    restarting: false,
    failed: false,
    entries: [],
    pagesLoaded: 0,
    panel,
    body: null,
    rangeEl: null,
    statusEl: null,
    listEl: null,
    controlsEl: null,
  }
  activeFileHistoryPageSession = session
  try {
    // #84 first request: exactly snapshot_id and path (page_size omitted to
    // use the server default); requireSnapshot=false keeps api() from adding
    // a duplicate snapshot_id or enforcing its own snapshot check.
    const res = await api<FileHistoryPageResponse>(
      `/api/v1/file/history/pages?snapshot_id=${qs(snapshot)}&path=${qs(path)}`,
      { requireSnapshot: false, path },
    )
    if (!isFileHistoryPageSessionCurrent(session)) return
    validateFileHistoryPageResponse(res, path, snapshot)
    loading.remove()
    session.inFlight = false
    session.pagesLoaded = 1
    session.entries = [...res.entries]
    session.nextToken = res.has_next === true ? res.next_page_token : null
    buildPagedHistoryBody(panel, res, session)
    appendPagedHistoryEntries(session, res.entries, res.recorded_commit)
    updatePagedHistoryView(session, res)
  } catch (e) {
    if (!isFileHistoryPageSessionCurrent(session)) return
    loading.remove()
    renderPagedHistoryError(session, e)
  }
}

class MountHistoryValidationError extends Error {
  readonly detailCode: string
  constructor(detailCode: string, message: string) {
    super(message)
    this.name = 'MountHistoryValidationError'
    this.detailCode = detailCode
  }
}

function isFullLowercaseGitOid(value: unknown): value is string {
  return (
    typeof value === 'string' &&
    /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/.test(value)
  )
}

/** #287 fail-closed ambiguity check mirroring the #261/#281 backend overlap
 * rule: duplicate, nested or overlapping mount identities cannot be owned
 * unambiguously, so no mount-blame request is issued from such a catalog. */
function mountCatalogAmbiguousOwnership(
  mounts: MountOption[],
): { left: string; right: string } | null {
  for (let i = 0; i < mounts.length; i += 1) {
    const left = mounts[i].mount
    for (let j = i + 1; j < mounts.length; j += 1) {
      const right = mounts[j].mount
      if (
        left === right ||
        left.startsWith(`${right}/`) ||
        right.startsWith(`${left}/`)
      ) {
        return { left, right }
      }
    }
  }
  return null
}

function mountHistoryOwnerForPath(
  path: string,
  mounts: MountOption[],
): MountOption | null {
  let best: MountOption | null = null
  for (const option of mounts) {
    if (
      path.startsWith(`${option.mount}/`) &&
      (best === null || option.mount.length > best.mount.length)
    ) {
      best = option
    }
  }
  return best
}

interface MountHistoryExpectedIdentity {
  snapshot: string
  mount: string
  projectName: string
  recordedCommit: string
  workspacePath: string
  repoRelativePath: string
}

const MOUNT_HISTORY_RESPONSE_KEYS = [
  'snapshot_id',
  'mount',
  'project_name',
  'recorded_commit',
  'workspace_path',
  'repo_relative_path',
  'limit',
  'max_commits_scanned',
  'max_output_bytes',
  'entries',
  'commits_scanned',
  'output_bytes',
  'complete',
  'truncated',
  'shallow',
  'renames_followed',
  'rename_boundary_note',
  'incomplete_reasons',
] as const

const MOUNT_HISTORY_ENTRY_KEYS = [
  'commit',
  'parents',
  'author_name',
  'author_email',
  'author_time',
  'committer_time',
  'subject',
] as const

const MOUNT_HISTORY_LIMIT_DEFAULT = 20
const MOUNT_HISTORY_MAX_COMMITS_SCANNED_DEFAULT = 256
const MOUNT_HISTORY_MAX_OUTPUT_BYTES_DEFAULT = 262144
const MOUNT_HISTORY_RENAME_BOUNDARY_NOTE =
  'file history is for this literal repo-relative path only; renames are not followed, so earlier commits may exist under a different path'
const MOUNT_HISTORY_REASON_ORDER = [
  'limit_reached',
  'commit_scan_limit_reached',
  'output_byte_limit_reached',
  'shallow_repository',
] as const
const MOUNT_HISTORY_REASONS = new Set<string>(MOUNT_HISTORY_REASON_ORDER)
const MOUNT_HISTORY_TRUNCATED_REASONS = new Set([
  'limit_reached',
  'commit_scan_limit_reached',
  'output_byte_limit_reached',
])
const MOUNT_HISTORY_I64_MIN = -9223372036854775808n
const MOUNT_HISTORY_I64_MAX = 9223372036854775807n
const MOUNT_HISTORY_I64_MIN_NUMBER = -9223372036854775808
const MOUNT_HISTORY_I64_MAX_NUMBER_CEILING = 9223372036854775808
const mountHistoryJsonEncoder = new TextEncoder()

interface MountHistoryRawTimeToken {
  author_time: string
  committer_time: string
}

const mountHistoryRawTimeTokens = new WeakMap<
  FileHistoryEntry,
  MountHistoryRawTimeToken
>()

/** Losslessly locate JSON number tokens by JSON pointer in a successful
 * response text. JSON.parse rounds signed i64 extremes (and arbitrary i64
 * values above 2^53) to IEEE doubles, so exact i64 range, serde_json compact
 * byte sums and raw Unix-seconds display use the original decimal token. */
function scanJsonNumberTokens(text: string): Map<string, string> | null {
  let pos = 0
  const numbers = new Map<string, string>()
  const skipWhitespace = () => {
    while (pos < text.length) {
      const code = text.charCodeAt(pos)
      if (code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0d) {
        pos += 1
      } else {
        break
      }
    }
  }
  const scanString = (): string => {
    if (text[pos] !== '"') throw new Error('expected JSON string')
    const start = pos
    pos += 1
    while (pos < text.length) {
      const ch = text[pos]
      if (ch === '\\') {
        pos += 2
        continue
      }
      if (ch === '"') {
        pos += 1
        const decoded: unknown = JSON.parse(text.slice(start, pos))
        if (typeof decoded !== 'string') throw new Error('invalid JSON string')
        return decoded
      }
      pos += 1
    }
    throw new Error('unterminated JSON string')
  }
  const escapePointer = (key: string) =>
    key.replace(/~/g, '~0').replace(/\//g, '~1')
  const scanValue = (pointer: string, depth: number): void => {
    if (depth > 64) throw new Error('JSON nesting too deep')
    skipWhitespace()
    const ch = text[pos]
    if (ch === '{') {
      pos += 1
      skipWhitespace()
      if (text[pos] === '}') {
        pos += 1
        return
      }
      for (;;) {
        skipWhitespace()
        const key = scanString()
        skipWhitespace()
        if (text[pos] !== ':') throw new Error('expected JSON colon')
        pos += 1
        scanValue(`${pointer}/${escapePointer(key)}`, depth + 1)
        skipWhitespace()
        if (text[pos] === ',') {
          pos += 1
          continue
        }
        if (text[pos] === '}') {
          pos += 1
          return
        }
        throw new Error('expected JSON object delimiter')
      }
    }
    if (ch === '[') {
      pos += 1
      skipWhitespace()
      if (text[pos] === ']') {
        pos += 1
        return
      }
      let index = 0
      for (;;) {
        scanValue(`${pointer}/${index}`, depth + 1)
        index += 1
        skipWhitespace()
        if (text[pos] === ',') {
          pos += 1
          continue
        }
        if (text[pos] === ']') {
          pos += 1
          return
        }
        throw new Error('expected JSON array delimiter')
      }
    }
    if (ch === '"') {
      scanString()
      return
    }
    if (ch === 't' && text.slice(pos, pos + 4) === 'true') {
      pos += 4
      return
    }
    if (ch === 'f' && text.slice(pos, pos + 5) === 'false') {
      pos += 5
      return
    }
    if (ch === 'n' && text.slice(pos, pos + 4) === 'null') {
      pos += 4
      return
    }
    const match = /^-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?/.exec(
      text.slice(pos),
    )
    if (!match) throw new Error('unexpected JSON token')
    numbers.set(pointer, match[0])
    pos += match[0].length
  }
  try {
    scanValue('', 0)
    skipWhitespace()
    if (pos !== text.length) return null
    return numbers
  } catch {
    return null
  }
}

/** Match Rust serde_json's compact string escaping byte-for-byte. */
function serdeJsonHistoryStringLiteral(value: string): string {
  let out = '"'
  for (let index = 0; index < value.length; index += 1) {
    const ch = value[index]
    const code = value.charCodeAt(index)
    if (ch === '"') out += '\\"'
    else if (ch === '\\') out += '\\\\'
    else if (ch === '\b') out += '\\b'
    else if (ch === '\f') out += '\\f'
    else if (ch === '\n') out += '\\n'
    else if (ch === '\r') out += '\\r'
    else if (ch === '\t') out += '\\t'
    else if (code < 0x20) out += `\\u${code.toString(16).padStart(4, '0')}`
    else out += ch
  }
  return `${out}"`
}

function serdeHistoryEntryByteLength(
  entry: Record<string, unknown>,
  authorTimeRaw: string,
  committerTimeRaw: string,
): number {
  const parents = entry.parents as string[]
  const literal =
    `{"commit":${serdeJsonHistoryStringLiteral(entry.commit as string)},` +
    `"parents":[${parents.map(serdeJsonHistoryStringLiteral).join(',')}],` +
    `"author_name":${serdeJsonHistoryStringLiteral(entry.author_name as string)},` +
    `"author_email":${serdeJsonHistoryStringLiteral(entry.author_email as string)},` +
    `"author_time":${authorTimeRaw},` +
    `"committer_time":${committerTimeRaw},` +
    `"subject":${serdeJsonHistoryStringLiteral(entry.subject as string)}}`
  return mountHistoryJsonEncoder.encode(literal).length
}

function validateMountHistoryTimeToken(
  value: unknown,
  rawToken: string | undefined,
  hasRawText: boolean,
  label: string,
): { raw: string; exact: boolean } {
  if (
    typeof value !== 'number' ||
    !Number.isFinite(value) ||
    !Number.isInteger(value)
  ) {
    throw new MountHistoryValidationError(
      'entries_invalid',
      `${label} must be a signed i64 integer Unix-seconds value`,
    )
  }
  if (hasRawText) {
    if (rawToken === undefined) {
      throw new MountHistoryValidationError(
        'entries_invalid',
        `${label} has no exact JSON integer token`,
      )
    }
    if (!/^-?(?:0|[1-9][0-9]*)$/.test(rawToken)) {
      throw new MountHistoryValidationError(
        'entries_invalid',
        `${label} must be a canonical JSON integer without fraction/exponent`,
      )
    }
    const exact = BigInt(rawToken)
    if (exact < MOUNT_HISTORY_I64_MIN || exact > MOUNT_HISTORY_I64_MAX) {
      throw new MountHistoryValidationError(
        'entries_invalid',
        `${label} is outside signed i64 bounds`,
      )
    }
    return { raw: rawToken, exact: true }
  }
  if (Number.isSafeInteger(value)) {
    return { raw: String(value), exact: true }
  }
  if (
    value < MOUNT_HISTORY_I64_MIN_NUMBER ||
    value > MOUNT_HISTORY_I64_MAX_NUMBER_CEILING
  ) {
    throw new MountHistoryValidationError(
      'entries_invalid',
      `${label} is outside signed i64 bounds`,
    )
  }
  return { raw: String(value), exact: false }
}

function validateMountHistoryResponse(
  raw: unknown,
  expected: MountHistoryExpectedIdentity,
  rawText?: string,
): MountFileHistoryResponse {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    throw new MountHistoryValidationError(
      'malformed_success',
      'mount-history response is not a JSON object',
    )
  }
  const obj = raw as Record<string, unknown>
  const keys = Object.keys(obj)
  if (
    keys.length !== MOUNT_HISTORY_RESPONSE_KEYS.length ||
    MOUNT_HISTORY_RESPONSE_KEYS.some(
      (key) => !Object.prototype.hasOwnProperty.call(obj, key),
    ) ||
    keys.some(
      (key) => !(MOUNT_HISTORY_RESPONSE_KEYS as readonly string[]).includes(key),
    )
  ) {
    throw new MountHistoryValidationError(
      'malformed_success',
      'mount-history response fields do not match the closed 18-field contract',
    )
  }
  if (
    typeof obj.snapshot_id !== 'string' ||
    obj.snapshot_id !== expected.snapshot
  ) {
    throw new MountHistoryValidationError(
      'snapshot_id_mismatch',
      `response snapshot_id ${JSON.stringify(obj.snapshot_id)} does not match pinned snapshot ${expected.snapshot}`,
    )
  }
  if (typeof obj.mount !== 'string' || obj.mount !== expected.mount) {
    throw new MountHistoryValidationError(
      'mount_mismatch',
      `response mount ${JSON.stringify(obj.mount)} does not match longest verified mount ownership ${expected.mount}`,
    )
  }
  if (
    typeof obj.project_name !== 'string' ||
    obj.project_name !== expected.projectName
  ) {
    throw new MountHistoryValidationError(
      'project_name_mismatch',
      `response project_name ${JSON.stringify(obj.project_name)} does not match verified catalog project ${expected.projectName}`,
    )
  }
  if (
    !isFullLowercaseGitOid(obj.recorded_commit) ||
    obj.recorded_commit !== expected.recordedCommit
  ) {
    throw new MountHistoryValidationError(
      'recorded_commit_mismatch',
      `response recorded_commit ${JSON.stringify(obj.recorded_commit)} does not match verified clean catalog commit ${expected.recordedCommit}`,
    )
  }
  if (
    typeof obj.workspace_path !== 'string' ||
    obj.workspace_path !== expected.workspacePath
  ) {
    throw new MountHistoryValidationError(
      'workspace_path_mismatch',
      `response workspace_path ${JSON.stringify(obj.workspace_path)} does not match requested literal path ${expected.workspacePath}`,
    )
  }
  if (
    typeof obj.repo_relative_path !== 'string' ||
    obj.repo_relative_path !== expected.repoRelativePath
  ) {
    throw new MountHistoryValidationError(
      'repo_relative_path_mismatch',
      `response repo_relative_path ${JSON.stringify(obj.repo_relative_path)} does not match derived mount-relative path ${expected.repoRelativePath}`,
    )
  }
  const limit = obj.limit
  const maxCommitsScanned = obj.max_commits_scanned
  const maxOutputBytes = obj.max_output_bytes
  const commitsScanned = obj.commits_scanned
  const outputBytes = obj.output_bytes
  if (
    typeof limit !== 'number' ||
    !Number.isInteger(limit) ||
    limit < 1 ||
    limit > 100 ||
    typeof maxCommitsScanned !== 'number' ||
    !Number.isInteger(maxCommitsScanned) ||
    maxCommitsScanned < 1 ||
    maxCommitsScanned > 4096 ||
    typeof maxOutputBytes !== 'number' ||
    !Number.isInteger(maxOutputBytes) ||
    maxOutputBytes < 1 ||
    maxOutputBytes > 1048576 ||
    typeof commitsScanned !== 'number' ||
    !Number.isInteger(commitsScanned) ||
    commitsScanned < 1 ||
    commitsScanned > maxCommitsScanned ||
    typeof outputBytes !== 'number' ||
    !Number.isInteger(outputBytes) ||
    outputBytes < 0 ||
    outputBytes > maxOutputBytes
  ) {
    throw new MountHistoryValidationError(
      'numeric_fields_invalid',
      'mount-history response numeric bounds are malformed',
    )
  }
  if (
    limit !== MOUNT_HISTORY_LIMIT_DEFAULT ||
    maxCommitsScanned !== MOUNT_HISTORY_MAX_COMMITS_SCANNED_DEFAULT ||
    maxOutputBytes !== MOUNT_HISTORY_MAX_OUTPUT_BYTES_DEFAULT
  ) {
    throw new MountHistoryValidationError(
      'numeric_fields_invalid',
      `mount-history response must echo the request defaults (limit=${MOUNT_HISTORY_LIMIT_DEFAULT}, max_commits_scanned=${MOUNT_HISTORY_MAX_COMMITS_SCANNED_DEFAULT}, max_output_bytes=${MOUNT_HISTORY_MAX_OUTPUT_BYTES_DEFAULT})`,
    )
  }
  if (
    typeof obj.complete !== 'boolean' ||
    typeof obj.truncated !== 'boolean' ||
    typeof obj.shallow !== 'boolean' ||
    obj.renames_followed !== false ||
    obj.rename_boundary_note !== MOUNT_HISTORY_RENAME_BOUNDARY_NOTE ||
    !Array.isArray(obj.incomplete_reasons)
  ) {
    throw new MountHistoryValidationError(
      'flags_invalid',
      'mount-history response flags/rename note/incomplete_reasons are malformed',
    )
  }
  const reasons: string[] = []
  for (const reason of obj.incomplete_reasons) {
    if (
      typeof reason !== 'string' ||
      !MOUNT_HISTORY_REASONS.has(reason) ||
      reasons.includes(reason)
    ) {
      throw new MountHistoryValidationError(
        'flags_invalid',
        'mount-history response has an invalid/duplicate incomplete reason',
      )
    }
    reasons.push(reason)
  }
  const orderedReasons = MOUNT_HISTORY_REASON_ORDER.filter((reason) =>
    reasons.includes(reason),
  )
  if (
    reasons.length !== orderedReasons.length ||
    reasons.some((reason, index) => reason !== orderedReasons[index])
  ) {
    throw new MountHistoryValidationError(
      'flags_invalid',
      `mount-history response incomplete_reasons must follow production order ${MOUNT_HISTORY_REASON_ORDER.join(',')}`,
    )
  }
  const truncatedByReason = reasons.some((reason) =>
    MOUNT_HISTORY_TRUNCATED_REASONS.has(reason),
  )
  if (
    obj.complete !== (reasons.length === 0) ||
    (reasons.includes('limit_reached') &&
      reasons.includes('commit_scan_limit_reached')) ||
    obj.truncated !== truncatedByReason ||
    obj.shallow !== reasons.includes('shallow_repository')
  ) {
    throw new MountHistoryValidationError(
      'flags_invalid',
      'mount-history response complete/truncated/shallow flags disagree with incomplete_reasons',
    )
  }
  const entriesValue = obj.entries
  if (!Array.isArray(entriesValue)) {
    throw new MountHistoryValidationError(
      'entries_invalid',
      'mount-history response has no entries array',
    )
  }
  const entries = entriesValue as unknown[]
  if (entries.length > limit || entries.length > commitsScanned) {
    throw new MountHistoryValidationError(
      'entries_invalid',
      'mount-history response entries exceed limit/commits_scanned',
    )
  }
  const hasLimitReached = reasons.includes('limit_reached')
  const hasScanCap = reasons.includes('commit_scan_limit_reached')
  const hasOutputCap = reasons.includes('output_byte_limit_reached')
  if (hasLimitReached) {
    if (commitsScanned < limit + 1) {
      throw new MountHistoryValidationError(
        'flags_invalid',
        `mount-history limit_reached requires commits_scanned >= limit+1 (${limit + 1}), got ${commitsScanned}`,
      )
    }
    if (!hasOutputCap && entries.length !== limit) {
      throw new MountHistoryValidationError(
        'flags_invalid',
        `mount-history limit_reached without output cap requires entries length == limit (${limit}), got ${entries.length}`,
      )
    }
  }
  if (hasScanCap && commitsScanned !== maxCommitsScanned) {
    throw new MountHistoryValidationError(
      'flags_invalid',
      `mount-history commit_scan_limit_reached requires commits_scanned == max_commits_scanned (${maxCommitsScanned}), got ${commitsScanned}`,
    )
  }
  const maxReturnableEntries = Math.min(limit, commitsScanned)
  if (hasOutputCap && entries.length >= maxReturnableEntries) {
    throw new MountHistoryValidationError(
      'flags_invalid',
      `mount-history output_byte_limit_reached requires entries length < min(limit=${limit}, commits_scanned=${commitsScanned}) (${maxReturnableEntries}), got ${entries.length}`,
    )
  }
  const rawNumberTokens =
    rawText !== undefined ? scanJsonNumberTokens(rawText) : null
  if (rawText !== undefined && rawNumberTokens === null) {
    throw new MountHistoryValidationError(
      'malformed_success',
      'mount-history JSON response could not be scanned for exact integer tokens',
    )
  }
  const seenEntryCommits = new Set<string>()
  const rawTimesByEntry: MountHistoryRawTimeToken[] = []
  let outputBytesComputable = true
  let computedOutputBytes = 0
  for (let entryIndex = 0; entryIndex < entries.length; entryIndex += 1) {
    const rawEntry = entries[entryIndex]
    if (
      !rawEntry ||
      typeof rawEntry !== 'object' ||
      Array.isArray(rawEntry)
    ) {
      throw new MountHistoryValidationError(
        'entries_invalid',
        'mount-history response entry is not an object',
      )
    }
    const entry = rawEntry as Record<string, unknown>
    const entryKeys = Object.keys(entry)
    if (
      entryKeys.length !== MOUNT_HISTORY_ENTRY_KEYS.length ||
      MOUNT_HISTORY_ENTRY_KEYS.some(
        (key) => !Object.prototype.hasOwnProperty.call(entry, key),
      ) ||
      entryKeys.some(
        (key) =>
          !(MOUNT_HISTORY_ENTRY_KEYS as readonly string[]).includes(key),
      )
    ) {
      throw new MountHistoryValidationError(
        'entries_invalid',
        'mount-history response entry fields do not match the closed seven-field contract',
      )
    }
    if (
      !isFullLowercaseGitOid(entry.commit) ||
      !Array.isArray(entry.parents) ||
      !entry.parents.every((parent) => isFullLowercaseGitOid(parent)) ||
      typeof entry.author_name !== 'string' ||
      typeof entry.author_email !== 'string' ||
      typeof entry.subject !== 'string'
    ) {
      throw new MountHistoryValidationError(
        'entries_invalid',
        'mount-history response entry values are malformed',
      )
    }
    const commit = entry.commit
    if (seenEntryCommits.has(commit)) {
      throw new MountHistoryValidationError(
        'entries_invalid',
        `mount-history entry commit ${commit} duplicates an earlier entry identity`,
      )
    }
    seenEntryCommits.add(commit)
    const authorTime = validateMountHistoryTimeToken(
      entry.author_time,
      rawNumberTokens?.get(`/entries/${entryIndex}/author_time`),
      rawNumberTokens !== null,
      `entries[${entryIndex}].author_time`,
    )
    const committerTime = validateMountHistoryTimeToken(
      entry.committer_time,
      rawNumberTokens?.get(`/entries/${entryIndex}/committer_time`),
      rawNumberTokens !== null,
      `entries[${entryIndex}].committer_time`,
    )
    rawTimesByEntry.push({
      author_time: authorTime.raw,
      committer_time: committerTime.raw,
    })
    if (authorTime.exact && committerTime.exact) {
      computedOutputBytes += serdeHistoryEntryByteLength(
        entry,
        authorTime.raw,
        committerTime.raw,
      )
    } else {
      outputBytesComputable = false
    }
  }
  if (outputBytesComputable) {
    if (outputBytes !== computedOutputBytes) {
      throw new MountHistoryValidationError(
        'output_bytes_mismatch',
        `mount-history output_bytes ${outputBytes} != exact serde_json compact entry sum ${computedOutputBytes}`,
      )
    }
  } else if (entries.length === 0 && outputBytes !== 0) {
    throw new MountHistoryValidationError(
      'output_bytes_mismatch',
      `mount-history output_bytes ${outputBytes} must be 0 for empty entries`,
    )
  }
  const response = obj as unknown as MountFileHistoryResponse
  for (let index = 0; index < response.entries.length; index += 1) {
    mountHistoryRawTimeTokens.set(response.entries[index], rawTimesByEntry[index])
  }
  return response
}

interface MountHistoryFetchResult {
  status: number
  contentType: string
  body: unknown
  rawText: string
  jsonParsed: boolean
  htmlLike: boolean
  parseError: string | null
}

async function fetchMountHistoryResponse(
  url: string,
): Promise<MountHistoryFetchResult> {
  const response = await fetch(`${API_BASE}${url}`, {
    method: 'GET',
    headers: { Accept: 'application/json' },
  })
  const text = await response.text()
  const contentType = response.headers.get('content-type') ?? ''
  let body: unknown = null
  let jsonParsed = false
  let parseError: string | null = null
  if (text.trim().length > 0) {
    try {
      const parsed: unknown = JSON.parse(text)
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
        body = parsed
        jsonParsed = true
      } else {
        parseError = 'JSON payload is not an object'
      }
    } catch (error) {
      parseError = error instanceof Error ? error.message : String(error)
    }
  } else {
    parseError = 'empty response body'
  }
  const trimmed = text.trimStart().toLowerCase()
  const htmlLike =
    contentType.toLowerCase().includes('text/html') ||
    trimmed.startsWith('<!doctype html') ||
    trimmed.startsWith('<html')
  return {
    status: response.status,
    contentType,
    body,
    rawText: text,
    jsonParsed,
    htmlLike,
    parseError,
  }
}

function renderMountHistoryErrorState(
  panel: HTMLElement,
  options: {
    className: string
    kind: string
    code: string
    title: string
    message: string
    status?: number
    detailCode?: string
  },
): void {
  const body = el('div', 'file-history-body mount-history-body')
  const box = el(
    'div',
    `file-history-error mount-history-error-box ${options.className}`,
    `${options.title} (${options.code}): ${options.message}`,
  )
  box.dataset.errorCode = options.code
  box.dataset.errorKind = options.kind
  if (options.status !== undefined) {
    box.dataset.httpStatus = String(options.status)
  }
  if (options.detailCode) {
    box.dataset.detailCode = options.detailCode
  }
  box.setAttribute('role', 'alert')
  body.appendChild(box)
  panel.appendChild(body)
}

function renderMountHistoryNotConfigured(panel: HTMLElement): void {
  const issue =
    mountFileHistoryCapabilityIssue ?? 'features.mount_file_history_not_advertised'
  renderMountHistoryErrorState(panel, {
    className: 'mount-history-not-configured',
    kind: 'authorization_not_configured',
    code: 'mount_file_history_not_configured',
    title: 'Mount file history not configured',
    message:
      `authorization is not configured on this server: capabilities do not advertise the opt-in mount_file_history route (${issue}); no fallback to single-repository file history was performed. The file remains readable.`,
  })
}

function renderMountHistoryProvenanceUnavailable(
  panel: HTMLElement,
  message: string,
  detailCode: string,
): void {
  renderMountHistoryErrorState(panel, {
    className: 'mount-history-provenance-unavailable',
    kind: 'provenance_unconfirmed',
    code: 'mount_history_provenance_unconfirmed',
    title: 'Mount history provenance could not be confirmed',
    message: `${message}; no fallback to single-repository file history was performed. The file remains readable.`,
    detailCode,
  })
}

function renderMountHistoryHtmlFallback(
  panel: HTMLElement,
  status: number,
  contentType: string,
): void {
  renderMountHistoryErrorState(panel, {
    className: 'mount-history-html-fallback',
    kind: 'html_fallback',
    code: 'mount_history_html_fallback',
    title: 'Mount file history unavailable (HTML/SPA fallback)',
    message:
      `HTTP ${status} returned HTML/non-JSON (${contentType || 'no JSON content-type'}) instead of a typed mount-history response (unregistered route or static SPA fallback); no fallback to single-repository file history was performed. The file remains readable.`,
    status,
  })
}

function renderMountHistoryTypedError(
  panel: HTMLElement,
  status: number,
  code: string,
  message: string,
): void {
  const titles: Record<string, string> = {
    snapshot_mismatch: 'Mount file history snapshot mismatch',
    mount_file_authorization_unavailable:
      'Mount file history authorization unavailable',
    mount_file_history_unavailable: 'Mount file history unavailable',
    mount_file_provenance_unavailable:
      'Mount file history provenance unavailable',
    mount_file_uncaptured: 'Mount file history path not captured',
    not_found: 'Mount file history path unavailable',
    snapshot_revision_unavailable: 'Mount file history revision unavailable',
    history_repository_unavailable: 'Mount file history repository unavailable',
    history_repository_unsupported: 'Mount file history repository unsupported',
    history_object_missing: 'Mount file history object missing',
    history_git_unsupported: 'Mount file history Git unsupported',
    internal: 'Mount file history internal error',
    busy: 'Mount file history busy',
    network_error: 'Mount file history request failed',
  }
  const title =
    titles[code] ??
    (status >= 500
      ? 'Mount file history failed'
      : 'Mount file history typed error')
  const detail =
    status > 0 ? `HTTP ${status}: ${message}` : message
  renderMountHistoryErrorState(panel, {
    className:
      code === 'snapshot_mismatch'
        ? 'mount-history-typed-error mount-history-snapshot-mismatch'
        : 'mount-history-typed-error',
    kind: status > 0 ? 'typed_error' : 'request_failed',
    code,
    title,
    message:
      `${detail}; no fallback to ${code === 'snapshot_mismatch' ? 'the current snapshot or ' : ''}single-repository file history was performed. The file remains readable.`,
    ...(status > 0 ? { status } : {}),
  })
}

function renderMountHistoryEntryRow(entry: FileHistoryEntry): HTMLElement {
  const rawTimes = mountHistoryRawTimeTokens.get(entry)
  const row = el('div', 'mount-history-entry')
  row.dataset.commit = entry.commit
  row.dataset.parents = entry.parents.join(',')
  row.dataset.authorName = entry.author_name
  row.dataset.authorEmail = entry.author_email
  row.dataset.authorTime = rawTimes?.author_time ?? String(entry.author_time)
  row.dataset.committerTime =
    rawTimes?.committer_time ?? String(entry.committer_time)
  row.dataset.subject = entry.subject
  const top = el('div', 'mount-history-entry-top')
  top.appendChild(el('span', 'mount-history-commit', entry.commit))
  top.appendChild(el('span', 'mount-history-entry-subject', entry.subject))
  row.appendChild(top)
  row.appendChild(
    el(
      'div',
      'mount-history-entry-meta',
      `${entry.author_name} <${entry.author_email}> · author ${formatHistoryTime(entry.author_time, rawTimes?.author_time)} · commit ${formatHistoryTime(entry.committer_time, rawTimes?.committer_time)}`,
    ),
  )
  return row
}

function renderMountHistory(
  panel: HTMLElement,
  res: MountFileHistoryResponse,
): void {
  const body = el('div', 'file-history-body mount-history-body')
  body.dataset.snapshotId = res.snapshot_id
  body.dataset.mount = res.mount
  body.dataset.projectName = res.project_name
  body.dataset.recordedCommit = res.recorded_commit
  body.dataset.workspacePath = res.workspace_path
  body.dataset.repoRelativePath = res.repo_relative_path
  body.dataset.complete = String(res.complete)
  body.dataset.truncated = String(res.truncated)
  body.dataset.shallow = String(res.shallow)
  body.dataset.renamesFollowed = String(res.renames_followed)
  body.dataset.incompleteReasons = res.incomplete_reasons.join(',')
  panel.dataset.mount = res.mount
  panel.dataset.workspacePath = res.workspace_path
  body.appendChild(
    el(
      'div',
      'file-history-subject mount-history-subject',
      `Mount ${res.mount} · project ${res.project_name} · recorded commit ${res.recorded_commit} · snapshot ${res.snapshot_id}`,
    ),
  )
  body.appendChild(
    el(
      'div',
      'file-history-path mount-history-workspace-path',
      `Workspace path: ${res.workspace_path}`,
    ),
  )
  body.appendChild(
    el('div', 'mount-history-mount', `Mount: ${res.mount}`),
  )
  body.appendChild(
    el(
      'div',
      'mount-history-repo-relative-path',
      `Repo-relative path: ${res.repo_relative_path}`,
    ),
  )
  body.appendChild(
    el('div', 'mount-history-project', `Project: ${res.project_name}`),
  )
  body.appendChild(
    el(
      'div',
      'mount-history-recorded-commit',
      `Recorded commit: ${res.recorded_commit}`,
    ),
  )
  body.appendChild(
    el(
      'div',
      'file-history-range mount-history-range',
      `Entries ${res.entries.length} · commits scanned ${res.commits_scanned} · output ${res.output_bytes} bytes · limit ${res.limit} · max commits scanned ${res.max_commits_scanned} · max output bytes ${res.max_output_bytes} · no pagination`,
    ),
  )
  if (!res.complete) {
    const reasons = res.incomplete_reasons
    const truncated = res.truncated || reasons.some((reason) => MOUNT_HISTORY_TRUNCATED_REASONS.has(reason))
    const shallow = res.shallow || reasons.includes('shallow_repository')
    const otherReasons = reasons.filter(
      (reason) =>
        !MOUNT_HISTORY_TRUNCATED_REASONS.has(reason) &&
        reason !== 'shallow_repository',
    )
    const partial = el(
      'div',
      'file-history-partial mount-history-partial',
      `Partial mount history (${reasons.join(', ') || 'incomplete'}): this is not complete and no pagination is available.`,
    )
    partial.dataset.complete = 'false'
    partial.dataset.incompleteReasons = reasons.join(',')
    partial.dataset.truncated = String(res.truncated)
    partial.dataset.shallow = String(res.shallow)
    partial.setAttribute('role', 'status')
    partial.appendChild(
      el(
        'div',
        'mount-history-partial-reasons',
        `Incomplete reasons: ${reasons.join(', ') || 'incomplete'}`,
      ),
    )
    if (truncated) {
      partial.appendChild(
        el(
          'div',
          'mount-history-partial-truncated',
          'Truncated by a limit/commit-scan/output cap: results were cut off and are not complete.',
        ),
      )
    }
    if (shallow) {
      partial.appendChild(
        el(
          'div',
          'mount-history-partial-shallow',
          'Shallow clone: the repository is shallow, so mount history may be incomplete.',
        ),
      )
    }
    if (otherReasons.length > 0) {
      partial.appendChild(
        el(
          'div',
          'mount-history-partial-other',
          `Other incomplete reason: ${otherReasons.join(', ')}`,
        ),
      )
    }
    body.appendChild(partial)
  } else {
    body.appendChild(
      el(
        'div',
        'file-history-complete mount-history-complete',
        `Complete within the returned bounds (${res.entries.length} entries).`,
      ),
    )
  }
  body.appendChild(
    el(
      'div',
      'file-history-rename-note mount-history-rename-note',
      `${res.rename_boundary_note || 'Mount history is for this literal repo-relative path only; renames are not followed.'} (renames_followed=false)`,
    ),
  )
  if (res.entries.length === 0) {
    if (res.complete) {
      body.appendChild(
        el(
          'div',
          'file-history-empty mount-history-empty',
          'No mount file history entries for this path in the pinned snapshot.',
        ),
      )
    } else {
      body.appendChild(
        el(
          'div',
          'mount-history-empty-partial',
          'No entries were returned in this partial mount history; this is not a complete empty history.',
        ),
      )
    }
  } else {
    const list = el('div', 'mount-history-entries')
    for (const entry of res.entries) {
      list.appendChild(renderMountHistoryEntryRow(entry))
    }
    body.appendChild(list)
  }
  panel.appendChild(body)
}

async function openMountFileHistory() {
  const path = currentPath
  const snapshot = snapshotId
  if (!path || !snapshot) return
  invalidateRelationshipsPanel()
  invalidateRefPreviewPanel()
  const epoch = viewEpoch
  const detail = detailEpoch
  if (
    fileHistoryPanel &&
    fileHistoryPanel.path === path &&
    fileHistoryPanel.snapshot === snapshot &&
    fileHistoryPanel.epoch === epoch &&
    fileHistoryPanel.detail === detail &&
    xrefEl.querySelector('.mount-history-panel .mount-history-loading')
  ) {
    return
  }
  dismissFileBlamePanel()
  dismissFileDiffPanel()
  dismissMountFileBlamePanel()
  dismissMountFileDiffPanel()
  cancelFileHistoryVersionVerification()
  const token = ++fileHistoryToken
  fileHistoryPageToken += 1
  activeFileHistoryPageSession = null
  fileHistoryPanel = { token, path, snapshot, epoch, detail }
  const panel = el('div', 'file-history-panel mount-history-panel')
  panel.dataset.path = path
  panel.dataset.snapshotId = snapshot
  panel.dataset.mode = 'mount'
  panel.setAttribute('role', 'region')
  panel.setAttribute('aria-label', 'Mount file history')
  const close = () => {
    if (fileHistoryPanel?.token !== token) return
    fileHistoryToken += 1
    fileHistoryPanel = null
    fileHistoryPageToken += 1
    activeFileHistoryPageSession = null
    clearXref()
  }
  const head = el('div', 'file-history-head mount-history-head')
  head.appendChild(el('div', 'file-history-title mount-history-title', 'Mount file history'))
  const closeButton = el('button', 'file-history-close mount-history-close', 'Close')
  closeButton.type = 'button'
  closeButton.setAttribute('aria-label', 'Close mount file history panel')
  closeButton.onclick = close
  head.appendChild(closeButton)
  panel.appendChild(head)
  panel.appendChild(
    el(
      'div',
      'file-history-meta mount-history-meta',
      `Pinned snapshot ${snapshot} · workspace path ${path}`,
    ),
  )
  const loading = el(
    'div',
    'loading file-history-loading mount-history-loading',
    'Loading mount file history…',
  )
  panel.appendChild(loading)
  xrefEl.replaceChildren(panel)
  xrefEl.scrollTop = 0
  const isCurrent = () =>
    fileHistoryPanel?.token === token &&
    token === fileHistoryToken &&
    epoch === viewEpoch &&
    detail === detailEpoch &&
    currentPath === path &&
    snapshotId === snapshot &&
    panel.isConnected
  try {
    const catalog = await ensureWorkspaceMountCatalog(snapshot)
    if (!isCurrent()) return
    if (catalog.status !== 'available' || catalog.kind !== 'mounted') {
      loading.remove()
      if (catalog.kind === 'single-repo') {
        renderMountHistoryProvenanceUnavailable(
          panel,
          'the verified workspace catalog has no captured mounts (single-repository/legacy workspace); mount ownership cannot be confirmed',
          'workspace_not_mounted',
        )
      } else {
        renderMountHistoryProvenanceUnavailable(
          panel,
          `the fixed snapshot workspace mount catalog could not be verified (${catalog.reason})`,
          'workspace_catalog_unverified',
        )
      }
      return
    }
    if (!mountFileHistoryCapability) {
      loading.remove()
      renderMountHistoryNotConfigured(panel)
      return
    }
    const ownerOption = mountHistoryOwnerForPath(path, catalog.mounts)
    if (!ownerOption) {
      loading.remove()
      renderMountHistoryProvenanceUnavailable(
        panel,
        `workspace path ${JSON.stringify(path)} is not owned by any captured mount in the verified catalog (exact longest segment-boundary ownership)`,
        'no_mount_owner',
      )
      return
    }
    const owner = catalog.repositories.find(
      (entry) => entry.mount === ownerOption.mount,
    )
    if (!owner || !owner.name) {
      loading.remove()
      renderMountHistoryProvenanceUnavailable(
        panel,
        `the verified catalog has no project identity for mount ${ownerOption.mount}`,
        'mount_project_unconfirmed',
      )
      return
    }
    const recordedCommit = verifiedCleanMountCatalogRepositoryCommit(owner)
    if (!recordedCommit) {
      loading.remove()
      renderMountHistoryProvenanceUnavailable(
        panel,
        `captured mount ${ownerOption.mount} has no verified clean recorded commit with consistent captured provenance in the catalog (revision_status=${owner.revisionStatus ?? 'unknown'}, revision=${owner.revision ?? 'unknown'})`,
        'catalog_commit_unconfirmed',
      )
      return
    }
    const repoRelative = path.slice(owner.mount.length + 1)
    if (!repoRelative) {
      loading.remove()
      renderMountHistoryProvenanceUnavailable(
        panel,
        `workspace path ${JSON.stringify(path)} does not contain a repo-relative file path under mount ${owner.mount}`,
        'path_not_file_under_mount',
      )
      return
    }
    const expected: MountHistoryExpectedIdentity = {
      snapshot,
      mount: owner.mount,
      projectName: owner.name,
      recordedCommit,
      workspacePath: path,
      repoRelativePath: repoRelative,
    }
    let fetched: MountHistoryFetchResult
    try {
      fetched = await fetchMountHistoryResponse(
        `/api/v1/file/mount-history?snapshot_id=${qs(snapshot)}&path=${qs(path)}`,
      )
    } catch (error) {
      if (!isCurrent()) return
      loading.remove()
      renderMountHistoryTypedError(
        panel,
        0,
        'network_error',
        error instanceof Error ? error.message : String(error),
      )
      return
    }
    if (!isCurrent()) return
    loading.remove()
    if (fetched.htmlLike) {
      renderMountHistoryHtmlFallback(panel, fetched.status, fetched.contentType)
      return
    }
    if (!fetched.jsonParsed) {
      if (fetched.status >= 200 && fetched.status < 300) {
        renderMountHistoryProvenanceUnavailable(
          panel,
          `the HTTP ${fetched.status} mount-history response was not valid JSON (${fetched.parseError ?? 'non-object body'})`,
          'malformed_success',
        )
      } else {
        renderMountHistoryHtmlFallback(
          panel,
          fetched.status,
          fetched.contentType,
        )
      }
      return
    }
    if (fetched.status < 200 || fetched.status >= 300) {
      const errorBody = fetched.body as Record<string, unknown>
      const code =
        typeof errorBody.code === 'string' && errorBody.code.length > 0
          ? errorBody.code
          : `http_${fetched.status}`
      const message =
        typeof errorBody.error === 'string' && errorBody.error.length > 0
          ? errorBody.error
          : `HTTP ${fetched.status}`
      renderMountHistoryTypedError(panel, fetched.status, code, message)
      return
    }
    try {
      const res = validateMountHistoryResponse(
        fetched.body,
        expected,
        fetched.rawText,
      )
      renderMountHistory(panel, res)
    } catch (error) {
      if (error instanceof MountHistoryValidationError) {
        renderMountHistoryProvenanceUnavailable(
          panel,
          `the mount-history response was rejected (${error.message})`,
          error.detailCode,
        )
      } else {
        renderMountHistoryProvenanceUnavailable(
          panel,
          `the mount-history response could not be validated (${String(error)})`,
          'malformed_success',
        )
      }
    }
  } catch (error) {
    if (!isCurrent()) return
    loading.remove()
    renderMountHistoryProvenanceUnavailable(
      panel,
      `mount history could not be verified (${String(error)})`,
      'provenance_failed',
    )
  }
}

const MOUNT_BLAME_RESPONSE_KEYS = [
  'snapshot_id',
  'mount',
  'project_name',
  'recorded_commit',
  'workspace_path',
  'repo_relative_path',
  'start_line',
  'end_line',
  'max_lines',
  'max_output_bytes',
  'timeout_ms',
  'lines',
  'output_bytes',
  'complete',
  'truncated',
  'shallow',
  'moves_copies_followed',
  'attribution_note',
  'incomplete_reasons',
] as const

const MOUNT_BLAME_LINE_KEYS = [
  'line_number',
  'commit',
  'source_path',
  'original_line',
] as const

const MOUNT_BLAME_ATTRIBUTION_NOTE =
  'default git blame semantics for the pinned commit and literal path; no -M/-C move/copy detection; porcelain commit, filename and original line are returned verbatim, so source_path is not normalized to the requested path'
const MOUNT_BLAME_REASONS = [
  'output_byte_limit_reached',
  'timeout_reached',
  'shallow_repository',
] as const
const MOUNT_BLAME_REASON_SET = new Set<string>(MOUNT_BLAME_REASONS)

class MountBlameValidationError extends Error {
  readonly detailCode: string
  constructor(detailCode: string, message: string) {
    super(message)
    this.name = 'MountBlameValidationError'
    this.detailCode = detailCode
  }
}

interface MountBlameExpectedIdentity {
  snapshot: string
  mount: string
  projectName: string
  recordedCommit: string
  workspacePath: string
  repoRelativePath: string
  startLine: number
  endLine: number
}

function mountBlameProjectNameIssue(name: string): string | null {
  if (!name) return 'project name is empty'
  if (/[\u0000-\u001f\u007f-\u009f]/.test(name)) {
    return 'project name contains control characters'
  }
  if (name.startsWith('/') || name.startsWith('\\')) {
    return 'project name has an absolute-path shape'
  }
  if (/^[A-Za-z]:/.test(name)) {
    return 'project name has a Windows drive prefix'
  }
  return null
}

function mountBlameLiteralPathIssue(path: string): string | null {
  if (!path) return 'path is empty'
  if (mountPathEncoder.encode(path).length > 4096) {
    return 'path exceeds 4096 UTF-8 bytes'
  }
  if (/[\u0000-\u001f\u007f-\u009f]/.test(path)) {
    return 'path contains NUL/control characters'
  }
  if (path.includes('\\')) return 'path uses backslash'
  if (path.startsWith('/')) return 'path is absolute'
  if (
    path
      .split('/')
      .some((part) => part.length === 0 || part === '.' || part === '..')
  ) {
    return 'path is not normalized'
  }
  return null
}

function isSafePositiveLine(value: unknown): value is number {
  return (
    typeof value === 'number' && Number.isSafeInteger(value) && value >= 1
  )
}

function isSafeNonNegativeInteger(value: unknown): value is number {
  return (
    typeof value === 'number' && Number.isSafeInteger(value) && value >= 0
  )
}

function validateMountBlameRangeInputs(
  rawStart: string,
  rawEnd: string,
  totalLines: number,
  blameMaxLine: number,
):
  | { ok: true; start: number; end: number }
  | { ok: false; detailCode: string; message: string } {
  const parseDigits = (raw: string): number | null => {
    if (!raw || !/^[0-9]+$/.test(raw)) return null
    const value = Number(raw)
    if (!Number.isSafeInteger(value)) return null
    return value
  }
  const start = parseDigits(rawStart)
  if (start === null) {
    return {
      ok: false,
      detailCode: 'invalid',
      message: `start line ${JSON.stringify(rawStart)} must be a positive decimal integer`,
    }
  }
  const end = parseDigits(rawEnd)
  if (end === null) {
    return {
      ok: false,
      detailCode: 'invalid',
      message: `end line ${JSON.stringify(rawEnd)} must be a positive decimal integer`,
    }
  }
  if (start < 1 || end < 1) {
    return {
      ok: false,
      detailCode: 'out_of_range',
      message: `line numbers must be positive (got ${start}–${end})`,
    }
  }
  if (end < start) {
    return {
      ok: false,
      detailCode: 'order',
      message: `end line ${end} must be greater than or equal to start line ${start}`,
    }
  }
  if (end - start + 1 > MOUNT_BLAME_MAX_LINES) {
    return {
      ok: false,
      detailCode: 'too_large',
      message: `range ${start}–${end} spans ${end - start + 1} lines, exceeding the fixed server cap max_lines=${MOUNT_BLAME_MAX_LINES}; no request was sent`,
    }
  }
  if (start > blameMaxLine || end > blameMaxLine) {
    const limitDescription =
      blameMaxLine === 0
        ? 'the file has 0 Git blameable physical lines (a trailing empty split entry for a final newline is not a Git line)'
        : blameMaxLine < totalLines
          ? `range ${start}–${end} must stay within verified Git blame physical lines 1–${blameMaxLine} (file API split total ${totalLines}; line ${totalLines} is a trailing synthetic empty entry or an unverified terminal entry)`
          : `range ${start}–${end} must stay within verified Git blame physical lines 1–${blameMaxLine}`
    return {
      ok: false,
      detailCode: 'out_of_bounds',
      message: limitDescription,
    }
  }
  return { ok: true, start, end }
}

function mountBlameDefaultRange(
  loadedStart: number,
  loadedEnd: number,
  totalLines: number,
): { start: number; end: number } | null {
  if (
    !Number.isSafeInteger(totalLines) ||
    totalLines < 1 ||
    !Number.isSafeInteger(loadedStart) ||
    !Number.isSafeInteger(loadedEnd) ||
    loadedStart < 1 ||
    loadedEnd < loadedStart ||
    loadedStart > totalLines
  ) {
    return null
  }
  const start = loadedStart
  const end = Math.min(
    loadedEnd,
    totalLines,
    start + MOUNT_BLAME_MAX_LINES - 1,
  )
  if (end < start) return null
  return { start, end }
}

function validateMountBlameResponse(
  raw: unknown,
  expected: MountBlameExpectedIdentity,
): MountFileBlameResponse {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    throw new MountBlameValidationError(
      'malformed_success',
      'mount-blame response is not a JSON object',
    )
  }
  const obj = raw as Record<string, unknown>
  const keys = Object.keys(obj)
  if (
    keys.length !== MOUNT_BLAME_RESPONSE_KEYS.length ||
    MOUNT_BLAME_RESPONSE_KEYS.some(
      (key) => !Object.prototype.hasOwnProperty.call(obj, key),
    ) ||
    keys.some(
      (key) =>
        !(MOUNT_BLAME_RESPONSE_KEYS as readonly string[]).includes(key),
    )
  ) {
    throw new MountBlameValidationError(
      'malformed_success',
      'mount-blame response fields do not match the closed 19-field contract',
    )
  }
  if (typeof obj.snapshot_id !== 'string' || !obj.snapshot_id) {
    throw new MountBlameValidationError(
      'malformed_success',
      'mount-blame snapshot_id must be a non-empty string',
    )
  }
  if (obj.snapshot_id !== expected.snapshot) {
    throw new MountBlameValidationError(
      'snapshot_id_mismatch',
      'mount-blame response snapshot_id does not match the pinned snapshot',
    )
  }
  if (
    typeof obj.mount !== 'string' ||
    canonicalMountPathError(obj.mount) !== null ||
    obj.mount.includes(':')
  ) {
    throw new MountBlameValidationError(
      'malformed_success',
      'mount-blame mount is not a canonical workspace-relative mount identity',
    )
  }
  if (obj.mount !== expected.mount) {
    throw new MountBlameValidationError(
      'mount_mismatch',
      `mount-blame response mount ${JSON.stringify(obj.mount)} does not match expected ${JSON.stringify(expected.mount)}`,
    )
  }
  if (typeof obj.project_name !== 'string' || !obj.project_name) {
    throw new MountBlameValidationError(
      'malformed_success',
      'mount-blame project_name must be a non-empty string',
    )
  }
  if (obj.project_name !== expected.projectName) {
    throw new MountBlameValidationError(
      'project_name_mismatch',
      'mount-blame response project_name does not match the verified catalog project',
    )
  }
  if (mountBlameProjectNameIssue(obj.project_name) !== null) {
    throw new MountBlameValidationError(
      'malformed_success',
      'mount-blame project_name has an invalid absolute/control shape',
    )
  }
  if (
    !isFullLowercaseGitOid(obj.recorded_commit) ||
    obj.recorded_commit !== expected.recordedCommit
  ) {
    throw new MountBlameValidationError(
      'recorded_commit_mismatch',
      'mount-blame response recorded_commit does not match the verified clean catalog commit',
    )
  }
  if (
    typeof obj.workspace_path !== 'string' ||
    mountBlameLiteralPathIssue(obj.workspace_path) !== null ||
    obj.workspace_path !== expected.workspacePath
  ) {
    throw new MountBlameValidationError(
      'workspace_path_mismatch',
      'mount-blame response workspace_path does not match the requested literal path',
    )
  }
  if (
    typeof obj.repo_relative_path !== 'string' ||
    mountBlameLiteralPathIssue(obj.repo_relative_path) !== null ||
    obj.repo_relative_path !== expected.repoRelativePath
  ) {
    throw new MountBlameValidationError(
      'repo_relative_path_mismatch',
      'mount-blame response repo_relative_path does not match the exact mount-relative suffix',
    )
  }
  if (obj.workspace_path !== `${obj.mount}/${obj.repo_relative_path}`) {
    throw new MountBlameValidationError(
      'workspace_path_mismatch',
      'mount-blame workspace_path must equal mount + "/" + repo_relative_path',
    )
  }
  if (
    !isSafePositiveLine(obj.start_line) ||
    !isSafePositiveLine(obj.end_line)
  ) {
    throw new MountBlameValidationError(
      'range_mismatch',
      'mount-blame start_line/end_line must be positive integers',
    )
  }
  if (
    obj.start_line !== expected.startLine ||
    obj.end_line !== expected.endLine
  ) {
    throw new MountBlameValidationError(
      'range_mismatch',
      'mount-blame response range does not match the requested start_line/end_line',
    )
  }
  const requestedLines = obj.end_line - obj.start_line + 1
  if (requestedLines < 1 || requestedLines > MOUNT_BLAME_MAX_LINES) {
    throw new MountBlameValidationError(
      'range_mismatch',
      'mount-blame requested range exceeds the bounded max_lines contract',
    )
  }
  if (
    obj.max_lines !== MOUNT_BLAME_MAX_LINES ||
    obj.max_output_bytes !== MOUNT_BLAME_MAX_OUTPUT_BYTES ||
    obj.timeout_ms !== MOUNT_BLAME_TIMEOUT_MS
  ) {
    throw new MountBlameValidationError(
      'budget_invalid',
      `mount-blame fixed budgets must be max_lines=${MOUNT_BLAME_MAX_LINES}, max_output_bytes=${MOUNT_BLAME_MAX_OUTPUT_BYTES}, timeout_ms=${MOUNT_BLAME_TIMEOUT_MS}`,
    )
  }
  if (
    obj.moves_copies_followed !== false ||
    obj.attribution_note !== MOUNT_BLAME_ATTRIBUTION_NOTE
  ) {
    throw new MountBlameValidationError(
      'flags_invalid',
      'mount-blame moves_copies_followed/attribution_note do not match the fixed production contract',
    )
  }
  const lines = obj.lines
  if (
    !Array.isArray(lines) ||
    lines.length > MOUNT_BLAME_MAX_LINES ||
    lines.length > requestedLines
  ) {
    throw new MountBlameValidationError(
      'lines_invalid',
      'mount-blame lines must be an array bounded by the requested range',
    )
  }
  for (let index = 0; index < lines.length; index += 1) {
    const lineValue = lines[index]
    if (
      !lineValue ||
      typeof lineValue !== 'object' ||
      Array.isArray(lineValue)
    ) {
      throw new MountBlameValidationError(
        'lines_invalid',
        `mount-blame lines[${index}] must be an object`,
      )
    }
    const line = lineValue as Record<string, unknown>
    const lineKeys = Object.keys(line)
    if (
      lineKeys.length !== MOUNT_BLAME_LINE_KEYS.length ||
      MOUNT_BLAME_LINE_KEYS.some(
        (key) => !Object.prototype.hasOwnProperty.call(line, key),
      ) ||
      lineKeys.some(
        (key) => !(MOUNT_BLAME_LINE_KEYS as readonly string[]).includes(key),
      )
    ) {
      throw new MountBlameValidationError(
        'lines_invalid',
        `mount-blame lines[${index}] fields do not match the closed four-field contract`,
      )
    }
    if (
      !isSafePositiveLine(line.line_number) ||
      line.line_number !== obj.start_line + index ||
      line.line_number > obj.end_line
    ) {
      throw new MountBlameValidationError(
        'lines_invalid',
        `mount-blame lines[${index}].line_number must be consecutive from start_line`,
      )
    }
    if (!isFullLowercaseGitOid(line.commit)) {
      throw new MountBlameValidationError(
        'lines_invalid',
        `mount-blame lines[${index}].commit must be a full lowercase 40/64-hex OID`,
      )
    }
    if (typeof line.source_path !== 'string') {
      throw new MountBlameValidationError(
        'lines_invalid',
        `mount-blame lines[${index}].source_path must be a string`,
      )
    }
    if (!isSafePositiveLine(line.original_line)) {
      throw new MountBlameValidationError(
        'lines_invalid',
        `mount-blame lines[${index}].original_line must be a positive integer`,
      )
    }
  }
  if (
    typeof obj.complete !== 'boolean' ||
    typeof obj.truncated !== 'boolean' ||
    typeof obj.shallow !== 'boolean'
  ) {
    throw new MountBlameValidationError(
      'flags_invalid',
      'mount-blame complete/truncated/shallow must be boolean',
    )
  }
  const reasons = obj.incomplete_reasons
  if (!Array.isArray(reasons) || reasons.length > MOUNT_BLAME_REASONS.length) {
    throw new MountBlameValidationError(
      'flags_invalid',
      'mount-blame incomplete_reasons must be a bounded array',
    )
  }
  for (const reason of reasons) {
    if (typeof reason !== 'string' || !MOUNT_BLAME_REASON_SET.has(reason)) {
      throw new MountBlameValidationError(
        'flags_invalid',
        'mount-blame incomplete_reasons contains an unknown reason',
      )
    }
  }
  if (new Set(reasons).size !== reasons.length) {
    throw new MountBlameValidationError(
      'flags_invalid',
      'mount-blame incomplete_reasons contains duplicates',
    )
  }
  const orderedReasons = MOUNT_BLAME_REASONS.filter((reason) =>
    reasons.includes(reason),
  )
  if (
    reasons.length !== orderedReasons.length ||
    reasons.some((reason, index) => reason !== orderedReasons[index])
  ) {
    throw new MountBlameValidationError(
      'flags_invalid',
      'mount-blame incomplete_reasons must follow production push order',
    )
  }
  const hasOutputLimit = reasons.includes('output_byte_limit_reached')
  const hasTimeout = reasons.includes('timeout_reached')
  const hasShallow = reasons.includes('shallow_repository')
  if (obj.truncated !== (hasOutputLimit || hasTimeout)) {
    throw new MountBlameValidationError(
      'flags_invalid',
      'mount-blame truncated must equal the presence of output/timeout reasons',
    )
  }
  if (obj.shallow !== hasShallow) {
    throw new MountBlameValidationError(
      'flags_invalid',
      'mount-blame shallow must equal the presence of shallow_repository',
    )
  }
  if (obj.complete !== (reasons.length === 0)) {
    throw new MountBlameValidationError(
      'flags_invalid',
      'mount-blame complete must equal an empty incomplete_reasons list',
    )
  }
  if (!obj.truncated && lines.length !== requestedLines) {
    throw new MountBlameValidationError(
      'lines_invalid',
      `mount-blame non-truncated responses must cover exactly ${requestedLines} lines`,
    )
  }
  if (
    !isSafeNonNegativeInteger(obj.output_bytes) ||
    obj.output_bytes > MOUNT_BLAME_MAX_OUTPUT_BYTES
  ) {
    throw new MountBlameValidationError(
      'output_bytes_invalid',
      'mount-blame output_bytes must be a bounded non-negative integer',
    )
  }
  let minimumOutputBytes = 0
  for (const rawLine of lines) {
    const line = rawLine as Record<string, unknown>
    minimumOutputBytes +=
      String(line.commit).length +
      String(line.original_line).length +
      String(line.line_number).length +
      15
  }
  if (obj.output_bytes < minimumOutputBytes) {
    throw new MountBlameValidationError(
      'output_bytes_invalid',
      'mount-blame output_bytes cannot contain the returned complete porcelain records',
    )
  }
  if (hasOutputLimit) {
    const allowed = hasTimeout
      ? [0, MOUNT_BLAME_MAX_OUTPUT_BYTES]
      : [MOUNT_BLAME_MAX_OUTPUT_BYTES]
    if (!allowed.includes(obj.output_bytes)) {
      throw new MountBlameValidationError(
        'output_bytes_invalid',
        'mount-blame output_byte_limit_reached requires the fixed cap (or a cleared timeout prefix)',
      )
    }
  }
  return obj as unknown as MountFileBlameResponse
}

async function fetchMountBlameResponse(
  url: string,
): Promise<MountHistoryFetchResult> {
  const response = await fetch(`${API_BASE}${url}`, {
    method: 'GET',
    headers: { Accept: 'application/json' },
  })
  const text = await response.text()
  const contentType = response.headers.get('content-type') ?? ''
  let body: unknown = null
  let jsonParsed = false
  let parseError: string | null = null
  if (text.trim().length > 0) {
    try {
      const parsed: unknown = JSON.parse(text)
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
        body = parsed
        jsonParsed = true
      } else {
        parseError = 'JSON payload is not an object'
      }
    } catch (error) {
      parseError = error instanceof Error ? error.message : String(error)
    }
  } else {
    parseError = 'empty response body'
  }
  const trimmed = text.trimStart().toLowerCase()
  const htmlLike =
    contentType.toLowerCase().includes('text/html') ||
    trimmed.startsWith('<!doctype html') ||
    trimmed.startsWith('<html')
  return {
    status: response.status,
    contentType,
    body,
    rawText: text,
    jsonParsed,
    htmlLike,
    parseError,
  }
}

function renderMountBlameErrorState(
  target: HTMLElement,
  options: {
    className: string
    kind: string
    code: string
    title: string
    message: string
    status?: number
    detailCode?: string
  },
): void {
  if (target.classList.contains('mount-blame-results')) {
    target.replaceChildren()
  }
  const body = el('div', 'file-history-body mount-blame-body')
  const box = el(
    'div',
    `file-history-error mount-blame-error-box ${options.className}`,
    `${options.title} (${options.code}): ${options.message}`,
  )
  box.dataset.errorCode = options.code
  box.dataset.errorKind = options.kind
  if (options.status !== undefined) {
    box.dataset.httpStatus = String(options.status)
  }
  if (options.detailCode) {
    box.dataset.detailCode = options.detailCode
  }
  box.setAttribute('role', 'alert')
  body.appendChild(box)
  target.appendChild(body)
}

function renderMountBlameNotConfigured(target: HTMLElement): void {
  const issue =
    mountFileBlameCapabilityIssue ??
    'features.mount_file_blame_not_advertised'
  renderMountBlameErrorState(target, {
    className: 'mount-blame-not-configured',
    kind: 'authorization_not_configured',
    code: 'mount_file_blame_not_configured',
    title: 'Mount file blame not configured',
    message: `authorization is not configured on this server: capabilities do not advertise the opt-in mount_file_blame route (${issue}); no fallback to single-repository file blame was performed. The file remains readable.`,
  })
}

function renderMountBlameProvenanceUnavailable(
  target: HTMLElement,
  message: string,
  detailCode: string,
): void {
  renderMountBlameErrorState(target, {
    className: 'mount-blame-provenance-unavailable',
    kind: 'provenance_unconfirmed',
    code: 'mount_blame_provenance_unconfirmed',
    title: 'Mount blame provenance could not be confirmed',
    message: `${message}; no fallback to single-repository file blame was performed. The file remains readable.`,
    detailCode,
  })
}

function renderMountBlameHtmlFallback(
  target: HTMLElement,
  status: number,
  contentType: string,
): void {
  renderMountBlameErrorState(target, {
    className: 'mount-blame-html-fallback',
    kind: 'html_fallback',
    code: 'mount_blame_html_fallback',
    title: 'Mount file blame unavailable (HTML/SPA fallback)',
    message: `HTTP ${status} returned HTML/non-JSON (${contentType || 'no JSON content-type'}) instead of a typed mount-blame response (unregistered route or static SPA fallback); no fallback to single-repository file blame was performed. The file remains readable.`,
    status,
  })
}

function renderMountBlameTypedError(
  target: HTMLElement,
  status: number,
  code: string,
  message: string,
): void {
  const titles: Record<string, string> = {
    snapshot_mismatch: 'Mount file blame snapshot mismatch',
    mount_file_authorization_unavailable:
      'Mount file blame authorization unavailable',
    mount_file_provenance_unavailable:
      'Mount file blame provenance unavailable',
    mount_file_uncaptured: 'Mount file blame path not captured',
    not_found: 'Mount file blame path unavailable',
    snapshot_revision_unavailable: 'Mount file blame revision unavailable',
    history_repository_unavailable: 'Mount file blame repository unavailable',
    history_repository_unsupported: 'Mount file blame repository unsupported',
    history_object_missing: 'Mount file blame object missing',
    history_git_unsupported: 'Mount file blame Git unsupported',
    bad_request: 'Invalid mount blame request',
    internal: 'Mount file blame internal error',
    busy: 'Mount file blame busy',
    network_error: 'Mount file blame request failed',
  }
  const title =
    titles[code] ??
    (status >= 500 ? 'Mount file blame failed' : 'Mount file blame typed error')
  const detail = status > 0 ? `HTTP ${status}: ${message}` : message
  renderMountBlameErrorState(target, {
    className:
      code === 'snapshot_mismatch'
        ? 'mount-blame-typed-error mount-blame-snapshot-mismatch'
        : 'mount-blame-typed-error',
    kind: status > 0 ? 'typed_error' : 'request_failed',
    code,
    title,
    message: `${detail}; no fallback to ${code === 'snapshot_mismatch' ? 'the current snapshot or ' : ''}single-repository file blame was performed. The file remains readable.`,
    ...(status > 0 ? { status } : {}),
  })
}

function mountBlameStateIsCurrent(state: MountBlamePanelState): boolean {
  return (
    mountBlamePanel === state &&
    state.token === mountBlameToken &&
    state.epoch === viewEpoch &&
    state.detail === detailEpoch &&
    currentPath === state.path &&
    snapshotId === state.snapshot &&
    currentFilePin === state.snapshot &&
    currentStartLine + 1 === state.loadedStart &&
    Math.min(currentBlameEndLine, currentTotalLines) === state.loadedEnd &&
    currentTotalLines === state.totalLines &&
    currentBlameTailKnown === state.blameTailKnown &&
    state.panel.isConnected
  )
}

function clearMountBlameRangeError(state: MountBlamePanelState): void {
  if (!state.rangeError) return
  state.rangeError.hidden = true
  state.rangeError.replaceChildren()
  delete state.rangeError.dataset.errorCode
  delete state.rangeError.dataset.errorKind
  delete state.rangeError.dataset.detailCode
}

function renderMountBlameRangeError(
  state: MountBlamePanelState,
  detailCode: string,
  message: string,
): void {
  if (!state.rangeError) return
  state.rangeError.hidden = false
  state.rangeError.dataset.errorCode = 'mount_blame_invalid_range'
  state.rangeError.dataset.errorKind = 'invalid_range'
  state.rangeError.dataset.detailCode = detailCode
  state.rangeError.replaceChildren(
    el(
      'div',
      '',
      `Invalid mount blame range (${detailCode}): ${message}. No request was sent.`,
    ),
  )
  state.rangeError.setAttribute('role', 'alert')
}

function buildMountBlameForm(state: MountBlamePanelState): HTMLFormElement {
  const form = el('form', 'mount-blame-form')
  form.noValidate = true
  form.setAttribute('aria-label', 'Mount blame line range selection')
  const startLabel = el('label', 'mount-blame-range-field')
  startLabel.appendChild(document.createTextNode('Start line'))
  const startInput = el('input', 'mount-blame-start')
  startInput.type = 'text'
  startInput.inputMode = 'numeric'
  startInput.autocomplete = 'off'
  startInput.spellcheck = false
  startInput.setAttribute('aria-label', 'Mount blame start line')
  startLabel.appendChild(startInput)
  const endLabel = el('label', 'mount-blame-range-field')
  endLabel.appendChild(document.createTextNode('End line'))
  const endInput = el('input', 'mount-blame-end')
  endInput.type = 'text'
  endInput.inputMode = 'numeric'
  endInput.autocomplete = 'off'
  endInput.spellcheck = false
  endInput.setAttribute('aria-label', 'Mount blame end line')
  endLabel.appendChild(endInput)
  const submit = el('button', 'file-link mount-blame-submit', 'Show mount blame')
  submit.type = 'submit'
  submit.setAttribute('aria-label', 'Show mount blame for selected line range')
  const physicalHint =
    state.blameMaxLine === 0
      ? '0 verified Git blameable physical lines'
      : `verified Git blame physical lines 1–${state.blameMaxLine}`
  const terminalHint = state.blameTailKnown
    ? ''
    : `; file API line ${state.totalLines} is unverified until a terminal window proves whether it is a real no-final-LF line or a trailing synthetic empty entry`
  const hint = el(
    'div',
    'mount-blame-range-hint',
    `Loaded fixed-snapshot file window lines ${state.loadedStart}–${state.loadedEnd} (${state.totalLines} file API split total; ${physicalHint}${terminalHint}) · range max ${MOUNT_BLAME_MAX_LINES} lines · fixed server max_output_bytes=${MOUNT_BLAME_MAX_OUTPUT_BYTES} / timeout_ms=${MOUNT_BLAME_TIMEOUT_MS} · no full-file scan or pagination.`,
  )
  const rangeError = el(
    'div',
    'mount-blame-range-error mount-blame-invalid-range',
  )
  rangeError.hidden = true
  rangeError.setAttribute('role', 'alert')
  form.append(startLabel, endLabel, submit, hint, rangeError)
  state.form = form
  state.startInput = startInput
  state.endInput = endInput
  state.rangeError = rangeError
  form.addEventListener('submit', (event) => {
    event.preventDefault()
    if (!mountBlameStateIsCurrent(state)) return
    void submitMountBlameRange(
      state,
      state.startInput?.value ?? '',
      state.endInput?.value ?? '',
    )
  })
  return form
}

function mountBlameLocationTarget(state: MountBlamePanelState): HTMLElement {
  if (!state.results) {
    state.results = el('div', 'mount-blame-results')
    state.panel.appendChild(state.results)
  }
  return state.results
}

async function submitMountBlameRange(
  state: MountBlamePanelState,
  rawStart: string,
  rawEnd: string,
): Promise<void> {
  if (!mountBlameStateIsCurrent(state)) return
  const parsed = validateMountBlameRangeInputs(
    rawStart,
    rawEnd,
    state.totalLines,
    state.blameMaxLine,
  )
  if (!parsed.ok) {
    // Invalidate any in-flight request and clear results so a stale response
    // cannot look like it answered the invalid range.
    state.requestSeq += 1
    state.inFlightRange = null
    clearMountBlameRangeError(state)
    renderMountBlameRangeError(state, parsed.detailCode, parsed.message)
    if (state.results) state.results.replaceChildren()
    return
  }
  if (
    state.inFlightRange &&
    state.inFlightRange.start === parsed.start &&
    state.inFlightRange.end === parsed.end
  ) {
    return
  }
  const requestSeq = ++state.requestSeq
  const start = parsed.start
  const end = parsed.end
  state.startLine = start
  state.endLine = end
  state.inFlightRange = { start, end }
  state.panel.dataset.startLine = String(start)
  state.panel.dataset.endLine = String(end)
  clearMountBlameRangeError(state)
  const results = mountBlameLocationTarget(state)
  results.replaceChildren(
    el(
      'div',
      'loading file-history-loading mount-blame-loading',
      'Loading mount blame…',
    ),
  )
  const expected: MountBlameExpectedIdentity = {
    snapshot: state.snapshot,
    mount: state.mount,
    projectName: state.projectName,
    recordedCommit: state.recordedCommit,
    workspacePath: state.workspacePath,
    repoRelativePath: state.repoRelativePath,
    startLine: start,
    endLine: end,
  }
  const url = `/api/v1/file/mount-blame?snapshot_id=${qs(expected.snapshot)}&path=${qs(expected.workspacePath)}&start_line=${start}&end_line=${end}`
  const currentRequest = () =>
    mountBlameStateIsCurrent(state) &&
    state.requestSeq === requestSeq &&
    state.startLine === start &&
    state.endLine === end
  try {
    const fetched = await fetchMountBlameResponse(url)
    if (!currentRequest()) return
    if (
      state.inFlightRange?.start === start &&
      state.inFlightRange?.end === end
    ) {
      state.inFlightRange = null
    }
    if (fetched.htmlLike) {
      renderMountBlameHtmlFallback(
        mountBlameLocationTarget(state),
        fetched.status,
        fetched.contentType,
      )
      return
    }
    if (!fetched.jsonParsed) {
      if (fetched.status >= 200 && fetched.status < 300) {
        renderMountBlameProvenanceUnavailable(
          mountBlameLocationTarget(state),
          `the HTTP ${fetched.status} mount-blame response was not valid JSON (${fetched.parseError ?? 'non-object body'})`,
          'malformed_success',
        )
      } else {
        renderMountBlameHtmlFallback(
          mountBlameLocationTarget(state),
          fetched.status,
          fetched.contentType,
        )
      }
      return
    }
    if (fetched.status < 200 || fetched.status >= 300) {
      const errorBody = fetched.body as Record<string, unknown>
      const code =
        typeof errorBody.code === 'string' && errorBody.code.length > 0
          ? errorBody.code
          : `http_${fetched.status}`
      const message =
        typeof errorBody.error === 'string' && errorBody.error.length > 0
          ? errorBody.error
          : `HTTP ${fetched.status}`
      renderMountBlameTypedError(
        mountBlameLocationTarget(state),
        fetched.status,
        code,
        message,
      )
      return
    }
    try {
      const res = validateMountBlameResponse(fetched.body, expected)
      renderMountBlameSuccess(state, res)
    } catch (error) {
      if (error instanceof MountBlameValidationError) {
        renderMountBlameProvenanceUnavailable(
          mountBlameLocationTarget(state),
          `the mount-blame response was rejected (${error.message})`,
          error.detailCode,
        )
      } else {
        renderMountBlameProvenanceUnavailable(
          mountBlameLocationTarget(state),
          `the mount-blame response could not be validated (${String(error)})`,
          'malformed_success',
        )
      }
    }
  } catch (error) {
    if (!currentRequest()) return
    if (
      state.inFlightRange?.start === start &&
      state.inFlightRange?.end === end
    ) {
      state.inFlightRange = null
    }
    renderMountBlameTypedError(
      mountBlameLocationTarget(state),
      0,
      'network_error',
      error instanceof Error ? error.message : String(error),
    )
  }
}

function renderMountBlameSuccess(
  panelState: MountBlamePanelState,
  res: MountFileBlameResponse,
): void {
  panelState.panel.dataset.mount = res.mount
  panelState.panel.dataset.workspacePath = res.workspace_path
  panelState.panel.dataset.startLine = String(res.start_line)
  panelState.panel.dataset.endLine = String(res.end_line)
  const body = el('div', 'file-history-body mount-blame-body')
  body.dataset.snapshotId = res.snapshot_id
  body.dataset.mount = res.mount
  body.dataset.projectName = res.project_name
  body.dataset.recordedCommit = res.recorded_commit
  body.dataset.workspacePath = res.workspace_path
  body.dataset.repoRelativePath = res.repo_relative_path
  body.dataset.startLine = String(res.start_line)
  body.dataset.endLine = String(res.end_line)
  body.dataset.loadedStartLine = String(panelState.loadedStart)
  body.dataset.loadedEndLine = String(panelState.loadedEnd)
  body.dataset.maxLines = String(res.max_lines)
  body.dataset.maxOutputBytes = String(res.max_output_bytes)
  body.dataset.timeoutMs = String(res.timeout_ms)
  body.dataset.outputBytes = String(res.output_bytes)
  body.dataset.complete = String(res.complete)
  body.dataset.truncated = String(res.truncated)
  body.dataset.shallow = String(res.shallow)
  body.dataset.movesCopiesFollowed = String(res.moves_copies_followed)
  body.dataset.incompleteReasons = res.incomplete_reasons.join(',')
  body.appendChild(
    el(
      'div',
      'file-history-subject mount-blame-subject',
      `Mount ${res.mount} · project ${res.project_name} · recorded commit ${res.recorded_commit} · snapshot ${res.snapshot_id}`,
    ),
  )
  body.appendChild(
    el(
      'div',
      'file-history-path mount-blame-workspace-path',
      `Workspace path: ${res.workspace_path}`,
    ),
  )
  body.appendChild(el('div', 'mount-blame-mount', `Mount: ${res.mount}`))
  body.appendChild(
    el(
      'div',
      'mount-blame-repo-relative-path',
      `Repo-relative path: ${res.repo_relative_path}`,
    ),
  )
  body.appendChild(
    el('div', 'mount-blame-project', `Project: ${res.project_name}`),
  )
  body.appendChild(
    el(
      'div',
      'mount-blame-recorded-commit',
      `Recorded commit: ${res.recorded_commit}`,
    ),
  )
  body.appendChild(
    el(
      'div',
      'file-history-range mount-blame-range',
      `Loaded window lines ${panelState.loadedStart}–${panelState.loadedEnd} · blame request lines ${res.start_line}–${res.end_line} · returned ${res.lines.length} lines · max ${res.max_lines} lines · max ${res.max_output_bytes} output bytes · timeout ${res.timeout_ms} ms · no full-file scan or pagination.`,
    ),
  )
  if (
    !res.complete ||
    res.truncated ||
    res.shallow ||
    res.incomplete_reasons.length > 0
  ) {
    const reasons = res.incomplete_reasons
    const capReasons = new Set(['output_byte_limit_reached', 'timeout_reached'])
    const cap = res.truncated || reasons.some((reason) => capReasons.has(reason))
    const shallow = res.shallow || reasons.includes('shallow_repository')
    const otherReasons = reasons.filter(
      (reason) =>
        !capReasons.has(reason) && reason !== 'shallow_repository',
    )
    const partial = el(
      'div',
      'file-history-partial mount-blame-partial',
      `Partial mount blame (${reasons.join(', ') || 'incomplete'}): this is not complete and no pagination is available.`,
    )
    partial.dataset.complete = 'false'
    partial.dataset.incompleteReasons = reasons.join(',')
    partial.dataset.truncated = String(res.truncated)
    partial.dataset.shallow = String(res.shallow)
    partial.setAttribute('role', 'status')
    partial.appendChild(
      el(
        'div',
        'mount-blame-partial-reasons',
        `Incomplete reasons: ${reasons.join(', ') || 'incomplete'}`,
      ),
    )
    if (cap) {
      partial.appendChild(
        el(
          'div',
          'mount-blame-partial-cap',
          `Results were cut off by the fixed output/time cap (${reasons.filter((reason) => capReasons.has(reason)).join(', ') || 'budget incomplete'}); this is not complete and no pagination is available.`,
        ),
      )
    }
    if (shallow) {
      partial.appendChild(
        el(
          'div',
          'mount-blame-partial-shallow',
          'This is a shallow clone: line attribution may be incomplete; this is not complete.',
        ),
      )
    }
    if (otherReasons.length > 0 || (!cap && !shallow)) {
      partial.appendChild(
        el(
          'div',
          'mount-blame-partial-other',
          'The result is incomplete; this is not complete and no pagination is available.',
        ),
      )
    }
    body.appendChild(partial)
  } else {
    body.appendChild(
      el(
        'div',
        'file-history-complete mount-blame-complete',
        `Complete within the returned bounds (${res.lines.length} lines).`,
      ),
    )
  }
  body.appendChild(
    el(
      'div',
      'file-history-rename-note mount-blame-note',
      res.attribution_note,
    ),
  )
  const renamed = res.lines.find(
    (line) => line.source_path !== res.repo_relative_path,
  )
  if (renamed) {
    body.appendChild(
      el(
        'div',
        'file-history-rename-note mount-blame-rename-note',
        `Rename evidence from raw Git porcelain: source_path ${JSON.stringify(renamed.source_path)} is repo-internal and may differ from the requested path ${JSON.stringify(res.repo_relative_path)}; it is shown verbatim, not rewritten to the workspace path, and implies no permalink or new-version jump.`,
      ),
    )
  }
  if (res.lines.length === 0) {
    body.appendChild(
      el(
        'div',
        res.complete
          ? 'file-blame-empty mount-blame-empty'
          : 'mount-blame-empty-partial',
        res.complete
          ? 'No attribution lines returned for this range.'
          : 'No complete attribution lines were returned before the cutoff; this is not a complete blame result.',
      ),
    )
  } else {
    const list = el('div', 'mount-blame-lines')
    for (const line of res.lines) {
      const row = el('div', 'file-blame-line mount-blame-line')
      row.dataset.lineNumber = String(line.line_number)
      row.dataset.commit = line.commit
      row.dataset.sourcePath = line.source_path
      row.dataset.originalLine = String(line.original_line)
      row.appendChild(
        el(
          'span',
          'file-blame-line-number mount-blame-line-number',
          String(line.line_number),
        ),
      )
      row.appendChild(
        el('span', 'file-blame-line-commit mount-blame-line-commit', line.commit),
      )
      row.appendChild(
        el(
          'span',
          'file-blame-line-source mount-blame-line-source',
          line.source_path,
        ),
      )
      row.appendChild(
        el(
          'span',
          'file-blame-line-original mount-blame-line-original',
          `original line ${line.original_line}`,
        ),
      )
      list.appendChild(row)
    }
    body.appendChild(list)
  }
  mountBlameLocationTarget(panelState).replaceChildren(body)
}

async function openMountFileBlame() {
  const path = currentPath
  const snapshot = snapshotId
  if (!path || !snapshot) return
  const epoch = viewEpoch
  const detail = detailEpoch
  if (
    mountBlamePanel &&
    mountBlamePanel.path === path &&
    mountBlamePanel.snapshot === snapshot &&
    mountBlamePanel.epoch === epoch &&
    mountBlamePanel.detail === detail &&
    mountBlamePanel.panel.isConnected
  ) {
    return
  }
  invalidateRelationshipsPanel()
  invalidateRefPreviewPanel()
  dismissFileHistoryPanel()
  dismissFileBlamePanel()
  dismissFileDiffPanel()
  dismissMountFileDiffPanel()
  cancelFileHistoryVersionVerification()
  const token = ++mountBlameToken
  const loadedStart = currentStartLine + 1
  const loadedEnd = Math.min(currentBlameEndLine, currentTotalLines)
  const totalLines = currentTotalLines
  const blameTailKnown = currentBlameTailKnown
  const blameMaxLine = blameTailKnown
    ? Math.max(0, loadedEnd)
    : Math.max(0, totalLines - 1)
  const panel = el('div', 'file-history-panel mount-blame-panel')
  panel.dataset.path = path
  panel.dataset.snapshotId = snapshot
  panel.setAttribute('role', 'region')
  panel.setAttribute('aria-label', 'Mount file blame')
  const state: MountBlamePanelState = {
    token,
    path,
    snapshot,
    epoch,
    detail,
    loadedStart,
    loadedEnd,
    totalLines,
    blameTailKnown,
    blameMaxLine,
    mount: '',
    projectName: '',
    recordedCommit: '',
    workspacePath: path,
    repoRelativePath: '',
    startLine: 0,
    endLine: 0,
    panel,
    form: null,
    startInput: null,
    endInput: null,
    rangeError: null,
    results: null,
    requestSeq: 0,
    inFlightRange: null,
  }
  mountBlamePanel = state
  const close = () => {
    if (mountBlamePanel?.token !== token) return
    mountBlameToken += 1
    mountBlamePanel = null
    clearXref()
  }
  const head = el('div', 'file-history-head mount-blame-head')
  head.appendChild(
    el('div', 'file-history-title mount-blame-title', 'Mount file blame'),
  )
  const closeButton = el(
    'button',
    'file-history-close mount-blame-close',
    'Close',
  )
  closeButton.type = 'button'
  closeButton.setAttribute('aria-label', 'Close mount file blame panel')
  closeButton.onclick = close
  head.appendChild(closeButton)
  panel.appendChild(head)
  panel.appendChild(
    el(
      'div',
      'file-history-meta mount-blame-meta',
      `Pinned snapshot ${snapshot} · workspace path ${path}`,
    ),
  )
  const loading = el(
    'div',
    'loading file-history-loading mount-blame-loading',
    'Loading mount blame…',
  )
  panel.appendChild(loading)
  xrefEl.replaceChildren(panel)
  xrefEl.scrollTop = 0
  const isCurrent = () => mountBlameStateIsCurrent(state)
  try {
    if (!mountFileBlameCapability) {
      if (!isCurrent()) return
      loading.remove()
      renderMountBlameNotConfigured(panel)
      return
    }
    const catalog = await ensureWorkspaceMountCatalog(snapshot)
    if (!isCurrent()) return
    if (catalog.status !== 'available' || catalog.kind !== 'mounted') {
      loading.remove()
      if (catalog.kind === 'single-repo') {
        renderMountBlameProvenanceUnavailable(
          panel,
          'the verified workspace catalog has no captured mounts (single-repository/legacy workspace); mount ownership cannot be confirmed',
          'workspace_not_mounted',
        )
      } else {
        renderMountBlameProvenanceUnavailable(
          panel,
          `the fixed snapshot workspace mount catalog could not be verified (${catalog.reason})`,
          'workspace_catalog_unverified',
        )
      }
      return
    }
    const ambiguousMounts = mountCatalogAmbiguousOwnership(catalog.mounts)
    if (ambiguousMounts) {
      loading.remove()
      renderMountBlameProvenanceUnavailable(
        panel,
        `the verified workspace catalog contains duplicate/nested/overlapping mounts ${JSON.stringify(ambiguousMounts.left)} and ${JSON.stringify(ambiguousMounts.right)}; mount ownership is ambiguous and no blame request was sent`,
        'ambiguous_mount_ownership',
      )
      return
    }
    const ownerOption = mountHistoryOwnerForPath(path, catalog.mounts)
    if (!ownerOption) {
      loading.remove()
      renderMountBlameProvenanceUnavailable(
        panel,
        `workspace path ${JSON.stringify(path)} is not owned by any captured mount in the verified catalog (exact longest segment-boundary ownership)`,
        'no_mount_owner',
      )
      return
    }
    const owner = catalog.repositories.find(
      (entry) => entry.mount === ownerOption.mount,
    )
    if (!owner || !owner.name) {
      loading.remove()
      renderMountBlameProvenanceUnavailable(
        panel,
        `the verified catalog has no project identity for mount ${ownerOption.mount}`,
        'mount_project_unconfirmed',
      )
      return
    }
    const projectIssue = mountBlameProjectNameIssue(owner.name)
    if (projectIssue) {
      loading.remove()
      renderMountBlameProvenanceUnavailable(
        panel,
        `the verified catalog project identity for mount ${ownerOption.mount} is invalid (${projectIssue})`,
        'mount_project_unconfirmed',
      )
      return
    }
    const recordedCommit = verifiedCleanMountCatalogRepositoryCommit(owner)
    if (!recordedCommit) {
      loading.remove()
      renderMountBlameProvenanceUnavailable(
        panel,
        `captured mount ${ownerOption.mount} has no verified clean recorded commit with consistent captured provenance in the catalog (revision_status=${owner.revisionStatus ?? 'unknown'}, revision=${owner.revision ?? 'unknown'})`,
        'catalog_commit_unconfirmed',
      )
      return
    }
    const pathIssue = mountBlameLiteralPathIssue(path)
    if (pathIssue) {
      loading.remove()
      renderMountBlameProvenanceUnavailable(
        panel,
        `workspace path ${JSON.stringify(path)} is not a normalized fixed-snapshot path (${pathIssue})`,
        'invalid_workspace_path',
      )
      return
    }
    const repoRelative = path.slice(ownerOption.mount.length + 1)
    const repoIssue = mountBlameLiteralPathIssue(repoRelative)
    if (!repoRelative || repoIssue) {
      loading.remove()
      renderMountBlameProvenanceUnavailable(
        panel,
        `workspace path ${JSON.stringify(path)} does not contain a normalized repo-relative file path under mount ${ownerOption.mount}`,
        'path_not_file_under_mount',
      )
      return
    }
    state.mount = ownerOption.mount
    state.projectName = owner.name
    state.recordedCommit = recordedCommit
    state.workspacePath = path
    state.repoRelativePath = repoRelative
    loading.remove()
    const form = buildMountBlameForm(state)
    const results = el('div', 'mount-blame-results')
    state.results = results
    panel.appendChild(form)
    panel.appendChild(results)
    const defaultRange = mountBlameDefaultRange(loadedStart, loadedEnd, totalLines)
    // When no valid loaded fixed-snapshot line window exists (e.g. an empty or
    // not-yet-loaded file), keep the derived start/end so local range
    // validation fails closed without fabricating a 1..totalLines request.
    const initialStart = String(
      defaultRange?.start ??
        (Number.isSafeInteger(loadedStart) && loadedStart >= 1 ? loadedStart : 1),
    )
    const initialEnd = String(
      defaultRange?.end ??
        (Number.isSafeInteger(loadedEnd) ? Math.max(0, loadedEnd) : 0),
    )
    state.startInput!.value = initialStart
    state.endInput!.value = initialEnd
    await submitMountBlameRange(state, initialStart, initialEnd)
  } catch (error) {
    if (!isCurrent()) return
    loading.remove()
    renderMountBlameProvenanceUnavailable(
      panel,
      `mount blame could not be verified (${String(error)})`,
      'provenance_failed',
    )
  }
}

async function openFileHistory() {
  const path = currentPath
  const snapshot = snapshotId
  if (!path || !snapshot) return
  invalidateRelationshipsPanel()
  invalidateRefPreviewPanel()
  const epoch = viewEpoch
  const detail = detailEpoch
  if (
    fileHistoryPanel &&
    fileHistoryPanel.path === path &&
    fileHistoryPanel.snapshot === snapshot &&
    fileHistoryPanel.epoch === epoch &&
    fileHistoryPanel.detail === detail &&
    (xrefEl.querySelector(
      '.file-history-panel:not(.mount-history-panel) .file-history-loading',
    ) ||
      activeFileHistoryPageSession?.inFlight ||
      activeFileHistoryPageSession?.restarting)
  ) {
    return
  }
  dismissFileBlamePanel()
  dismissFileDiffPanel()
  dismissMountFileBlamePanel()
  dismissMountFileDiffPanel()
  cancelFileHistoryVersionVerification()
  const token = ++fileHistoryToken
  fileHistoryPageToken += 1
  activeFileHistoryPageSession = null
  fileHistoryPanel = { token, path, snapshot, epoch, detail }
  const panel = el('div', 'file-history-panel')
  panel.dataset.path = path
  panel.dataset.snapshotId = snapshot
  panel.setAttribute('role', 'region')
  panel.setAttribute('aria-label', 'File history')
  const close = () => {
    if (fileHistoryPanel?.token !== token) return
    fileHistoryToken += 1
    fileHistoryPanel = null
    fileHistoryPageToken += 1
    activeFileHistoryPageSession = null
    clearXref()
  }
  panel.appendChild(historyPanelHeader(close))
  panel.appendChild(
    el(
      'div',
      'file-history-meta',
      `Pinned snapshot ${snapshot} · path ${path}`,
    ),
  )
  const loading = el('div', 'loading file-history-loading', 'Loading file history…')
  panel.appendChild(loading)
  xrefEl.replaceChildren(panel)
  xrefEl.scrollTop = 0
  if (canUseFileHistoryPages(path, snapshot)) {
    void openPagedFileHistory(panel, loading, path, snapshot, epoch, detail, token)
    return
  }
  const baseOrigin = location.origin
  const basePath = location.pathname
  const isCurrent = () =>
    fileHistoryPanel?.token === token &&
    token === fileHistoryToken &&
    epoch === viewEpoch &&
    detail === detailEpoch &&
    currentPath === path &&
    snapshotId === snapshot &&
    panel.isConnected &&
    location.origin === baseOrigin &&
    location.pathname === basePath
  if (fileHistoryCapability === false) {
    loading.remove()
    renderFileHistoryUnavailable(
      panel,
      'history_capability_unavailable',
      'this server does not advertise file_history support; the file remains readable.',
    )
    return
  }
  try {
    const res = await api<FileHistoryResponse>(
      `/api/v1/file/history?path=${qs(path)}&snapshot_id=${qs(snapshot)}`,
      { path },
    )
    if (!isCurrent()) return
    if (res.snapshot_id !== snapshot || res.path !== path) {
      throw new SnapshotError(
        'history response does not match the rendered path/snapshot',
        409,
        'snapshot_mismatch',
      )
    }
    loading.remove()
    const versionContext: FileHistoryVersionContext = {
      path,
      snapshot,
      recordedCommit: res.recorded_commit,
      baseOrigin,
      basePath,
      isCurrent,
    }
    renderFileHistory(panel, res, versionContext)
  } catch (e) {
    if (!isCurrent()) return
    loading.remove()
    renderFileHistoryError(panel, e)
  }
}

interface BlameRequestContext {
  path: string
  snapshot: string
  startLine: number
  endLine: number
  loadedStart1: number
  loadedEnd1: number
}

function currentBlameContext(): BlameRequestContext | null {
  const path = currentPath
  const snapshot = snapshotId
  if (!path || !snapshot) return null
  if (
    !Number.isFinite(currentStartLine) ||
    !Number.isFinite(currentEndLine) ||
    !Number.isFinite(currentTotalLines)
  ) {
    return null
  }
  const loadedStart1 = currentStartLine + 1
  const loadedEnd1 = Math.min(currentBlameEndLine, currentTotalLines)
  if (
    currentStartLine < 0 ||
    currentEndLine <= currentStartLine ||
    currentBlameEndLine < loadedStart1 ||
    loadedEnd1 < loadedStart1
  ) {
    return null
  }
  const startLine = loadedStart1
  const endLine = Math.min(loadedEnd1, startLine + FILE_BLAME_MAX_LINES - 1)
  if (endLine < startLine || endLine - startLine + 1 > FILE_BLAME_MAX_LINES) {
    return null
  }
  return { path, snapshot, startLine, endLine, loadedStart1, loadedEnd1 }
}

function blamePanelHeader(onClose: () => void): HTMLElement {
  const head = el('div', 'file-blame-head')
  head.appendChild(el('div', 'file-blame-title', 'File blame'))
  const close = el('button', 'file-blame-close', 'Close')
  close.type = 'button'
  close.setAttribute('aria-label', 'Close file blame panel')
  close.onclick = onClose
  head.appendChild(close)
  return head
}

function renderFileBlameUnavailable(
  panel: HTMLElement,
  code: string,
  message: string,
  title = 'File blame unavailable',
) {
  const body = el('div', 'file-blame-body')
  const mismatch = code === 'snapshot_mismatch'
  const box = el(
    'div',
    mismatch
      ? 'file-blame-error file-blame-snapshot-mismatch'
      : 'file-blame-error file-blame-unavailable',
    `${title} (${code}): ${message}`,
  )
  box.dataset.errorCode = code
  box.setAttribute('role', 'alert')
  body.appendChild(box)
  panel.appendChild(body)
}

function renderFileBlameError(panel: HTMLElement, error: unknown) {
  if (error instanceof SnapshotError) {
    renderFileBlameUnavailable(
      panel,
      error.code,
      error.message,
      error.code === 'snapshot_mismatch' ? 'Snapshot mismatch' : 'File blame unavailable',
    )
    return
  }
  const code = error instanceof ApiError ? error.code || `http_${error.status}` : 'request_failed'
  const message = error instanceof ApiError ? `HTTP ${error.status}: ${error.message}` : String(error)
  renderFileBlameUnavailable(
    panel,
    code,
    message,
    code === 'snapshot_mismatch' ? 'Snapshot mismatch' : 'File blame unavailable',
  )
}

function renderFileBlame(
  panel: HTMLElement,
  res: FileBlameResponse,
  context: BlameRequestContext,
) {
  const body = el('div', 'file-blame-body')
  body.dataset.snapshotId = res.snapshot_id
  body.dataset.path = res.path
  body.dataset.recordedCommit = res.recorded_commit
  body.dataset.startLine = String(res.start_line)
  body.dataset.endLine = String(res.end_line)
  body.dataset.loadedStartLine = String(context.loadedStart1)
  body.dataset.loadedEndLine = String(context.loadedEnd1)
  body.dataset.complete = String(res.complete)
  body.dataset.truncated = String(res.truncated)
  body.dataset.shallow = String(res.shallow)
  body.dataset.movesCopiesFollowed = String(res.moves_copies_followed)
  body.appendChild(
    el(
      'div',
      'file-blame-subject',
      `Recorded commit ${res.recorded_commit} · snapshot ${res.snapshot_id}`,
    ),
  )
  body.appendChild(el('div', 'file-blame-path', res.path))
  body.appendChild(
    el(
      'div',
      'file-blame-range',
      `Loaded window lines ${context.loadedStart1}–${context.loadedEnd1} · blame request lines ${res.start_line}–${res.end_line} · returned ${res.lines.length} lines (max ${res.max_lines}; no full-file scan or pagination).`,
    ),
  )
  if (!res.complete) {
    const reasons = res.incomplete_reasons ?? []
    const capReasons = new Set(['output_byte_limit_reached', 'timeout_reached'])
    const cap = res.truncated || reasons.some((reason) => capReasons.has(reason))
    const shallow = res.shallow || reasons.includes('shallow_repository')
    const otherReasons = reasons.filter(
      (reason) => !capReasons.has(reason) && reason !== 'shallow_repository',
    )
    const partial = el('div', 'file-blame-partial')
    partial.dataset.complete = 'false'
    partial.dataset.incompleteReasons = reasons.join(',')
    partial.setAttribute('role', 'status')
    partial.appendChild(
      el(
        'div',
        'file-blame-partial-reasons',
        `Partial blame (${reasons.join(', ') || 'incomplete'}):`,
      ),
    )
    if (cap) {
      partial.appendChild(
        el(
          'div',
          'file-blame-partial-cap',
          'results were cut off by an output/time cap; this is not complete and no pagination is available.',
        ),
      )
    }
    if (shallow) {
      partial.appendChild(
        el(
          'div',
          'file-blame-partial-shallow',
          'the repository is a shallow clone, so line attribution may be incomplete; this is not complete.',
        ),
      )
    }
    if (otherReasons.length > 0 || (!cap && !shallow)) {
      partial.appendChild(
        el(
          'div',
          'file-blame-partial-other',
          'the result is incomplete; this is not complete and no pagination is available.',
        ),
      )
    }
    body.appendChild(partial)
  } else {
    body.appendChild(
      el(
        'div',
        'file-blame-complete',
        `Complete within the returned bounds (${res.lines.length} lines).`,
      ),
    )
  }
  body.appendChild(
    el(
      'div',
      'file-blame-note',
      res.attribution_note ||
        'Default Git blame semantics; no -M/-C move/copy detection; source paths are shown verbatim.',
    ),
  )
  if (res.lines.length === 0) {
    body.appendChild(
      el(
        'div',
        'file-blame-empty',
        res.complete
          ? 'No attribution lines returned for this range.'
          : 'No complete attribution lines were returned before the cutoff.',
      ),
    )
  } else {
    const list = el('div', 'file-blame-lines')
    for (const line of res.lines) {
      const row = el('div', 'file-blame-line')
      row.dataset.lineNumber = String(line.line_number)
      row.dataset.commit = line.commit
      row.dataset.sourcePath = line.source_path
      row.dataset.originalLine = String(line.original_line)
      row.appendChild(
        el('span', 'file-blame-line-number', String(line.line_number)),
      )
      row.appendChild(el('span', 'file-blame-line-commit', line.commit))
      row.appendChild(el('span', 'file-blame-line-source', line.source_path))
      row.appendChild(
        el(
          'span',
          'file-blame-line-original',
          `original line ${line.original_line}`,
        ),
      )
      list.appendChild(row)
    }
    body.appendChild(list)
  }
  panel.appendChild(body)
}

async function openFileBlame() {
  dismissFileHistoryPanel()
  dismissFileDiffPanel()
  dismissMountFileBlamePanel()
  dismissMountFileDiffPanel()
  invalidateRelationshipsPanel()
  invalidateRefPreviewPanel()
  const path = currentPath
  const snapshot = snapshotId
  const context = path && snapshot ? currentBlameContext() : null
  const epoch = viewEpoch
  const detail = detailEpoch
  const token = ++fileBlameToken
  const panel = el('div', 'file-blame-panel')
  panel.setAttribute('role', 'region')
  panel.setAttribute('aria-label', 'File blame')
  if (!context) {
    fileBlamePanel = {
      token,
      path: path ?? '',
      snapshot: snapshot ?? '',
      startLine: 0,
      endLine: 0,
      loadedStart: currentStartLine,
      loadedEnd: currentEndLine,
      epoch,
      detail,
    }
    panel.dataset.path = path ?? ''
    panel.dataset.snapshotId = snapshot ?? ''
    const close = () => {
      if (fileBlamePanel?.token !== token) return
      fileBlameToken += 1
      fileBlamePanel = null
      clearXref()
    }
    panel.appendChild(blamePanelHeader(close))
    renderFileBlameUnavailable(
      panel,
      'blame_invalid_range',
      'no pinned snapshot, rendered path, or loaded line range is available for blame; no request was sent.',
    )
    xrefEl.replaceChildren(panel)
    xrefEl.scrollTop = 0
    return
  }
  const loadedStart0 = currentStartLine
  const loadedEnd0 = currentEndLine
  const loadedBlameEnd0 = currentBlameEndLine
  fileBlamePanel = {
    token,
    path: context.path,
    snapshot: context.snapshot,
    startLine: context.startLine,
    endLine: context.endLine,
    loadedStart: loadedStart0,
    loadedEnd: loadedEnd0,
    epoch,
    detail,
  }
  panel.dataset.path = context.path
  panel.dataset.snapshotId = context.snapshot
  panel.dataset.startLine = String(context.startLine)
  panel.dataset.endLine = String(context.endLine)
  panel.dataset.loadedStartLine = String(context.loadedStart1)
  panel.dataset.loadedEndLine = String(context.loadedEnd1)
  const close = () => {
    if (fileBlamePanel?.token !== token) return
    fileBlameToken += 1
    fileBlamePanel = null
    clearXref()
  }
  panel.appendChild(blamePanelHeader(close))
  panel.appendChild(
    el(
      'div',
      'file-blame-meta',
      `Pinned snapshot ${context.snapshot} · path ${context.path}`,
    ),
  )
  panel.appendChild(
    el(
      'div',
      'file-blame-request-range',
      `Loaded window lines ${context.loadedStart1}–${context.loadedEnd1}; fetching blame for lines ${context.startLine}–${context.endLine} (max ${FILE_BLAME_MAX_LINES} loaded lines; no full-file scan or pagination).`,
    ),
  )
  const loading = el('div', 'loading file-blame-loading', 'Loading line attribution…')
  panel.appendChild(loading)
  xrefEl.replaceChildren(panel)
  xrefEl.scrollTop = 0
  const isCurrent = () =>
    fileBlamePanel?.token === token &&
    token === fileBlameToken &&
    epoch === viewEpoch &&
    detail === detailEpoch &&
    currentPath === context.path &&
    snapshotId === context.snapshot &&
    currentStartLine === loadedStart0 &&
    currentEndLine === loadedEnd0 &&
    currentBlameEndLine === loadedBlameEnd0 &&
    panel.isConnected
  if (fileBlameCapability === false) {
    loading.remove()
    renderFileBlameUnavailable(
      panel,
      'blame_capability_unavailable',
      'this server does not advertise file_blame support; the file remains readable.',
    )
    return
  }
  try {
    const res = await api<FileBlameResponse>(
      `/api/v1/file/blame?snapshot_id=${qs(context.snapshot)}&path=${qs(context.path)}&start_line=${context.startLine}&end_line=${context.endLine}`,
      { path: context.path },
    )
    if (!isCurrent()) return
    if (
      res.snapshot_id !== context.snapshot ||
      res.path !== context.path ||
      res.start_line !== context.startLine ||
      res.end_line !== context.endLine
    ) {
      throw new SnapshotError(
        'blame response does not match the rendered path/snapshot/range',
        409,
        'snapshot_mismatch',
      )
    }
    loading.remove()
    renderFileBlame(panel, res, context)
  } catch (e) {
    if (!isCurrent()) return
    loading.remove()
    renderFileBlameError(panel, e)
  }
}

function diffPanelHeader(onClose: () => void): HTMLElement {
  const head = el('div', 'file-diff-head')
  head.appendChild(el('div', 'file-diff-title', 'File diff'))
  const close = el('button', 'file-diff-close', 'Close')
  close.type = 'button'
  close.setAttribute('aria-label', 'Close file diff panel')
  close.onclick = onClose
  head.appendChild(close)
  return head
}

function fileDiffErrorTitle(code: string): string {
  switch (code) {
    case 'snapshot_mismatch':
      return 'Snapshot mismatch'
    case 'file_diff_unavailable':
      return 'File diff unavailable'
    case 'file_diff_repository_identity_mismatch':
    case 'repository_identity_mismatch':
      return 'Repository identity mismatch'
    case 'file_diff_unsupported_change':
    case 'unsupported_change':
      return 'Unsupported change'
    case 'file_diff_non_text_blob':
    case 'non_text_blob':
      return 'Non-text file'
    case 'file_diff_input_too_large':
    case 'input_too_large':
      return 'File too large'
    case 'history_repository_unsupported':
      return 'Unsupported repository configuration'
    case 'history_repository_unavailable':
      return 'Repository unavailable'
    case 'history_object_missing':
      return 'Git object missing'
    case 'snapshot_revision_unavailable':
      return 'Snapshot revision unavailable'
    case 'history_git_unsupported':
      return 'Git version unsupported'
    case 'bad_request':
      return 'Invalid diff request'
    default:
      return 'File diff unavailable'
  }
}

function renderFileDiffUnavailable(
  panel: HTMLElement,
  code: string,
  message: string,
  title = fileDiffErrorTitle(code),
) {
  const body = el('div', 'file-diff-body')
  const box = el(
    'div',
    code === 'snapshot_mismatch'
      ? 'file-diff-error file-diff-snapshot-mismatch'
      : 'file-diff-error file-diff-unavailable',
    `${title} (${code}): ${message}`,
  )
  box.dataset.errorCode = code
  box.setAttribute('role', 'alert')
  body.appendChild(box)
  panel.appendChild(body)
}

function renderFileDiffError(panel: HTMLElement, error: unknown) {
  if (error instanceof SnapshotError) {
    const code = error.code || 'snapshot_mismatch'
    renderFileDiffUnavailable(panel, code, error.message, fileDiffErrorTitle(code))
    return
  }
  const code = error instanceof ApiError ? error.code || `http_${error.status}` : 'request_failed'
  const message =
    error instanceof ApiError
      ? `HTTP ${error.status}: ${error.message}`
      : String(error)
  renderFileDiffUnavailable(panel, code, message, fileDiffErrorTitle(code))
}

function renderFileDiffHunk(hunk: FileDiffHunk): HTMLElement {
  const box = el('div', 'file-diff-hunk')
  box.dataset.oldStart = String(hunk.old_start)
  box.dataset.oldLines = String(hunk.old_lines)
  box.dataset.newStart = String(hunk.new_start)
  box.dataset.newLines = String(hunk.new_lines)
  box.appendChild(el('div', 'file-diff-hunk-header', hunk.header))
  const lines = el('div', 'file-diff-lines')
  for (const line of hunk.lines) {
    const kind =
      line.kind === 'context' ||
      line.kind === 'deletion' ||
      line.kind === 'addition' ||
      line.kind === 'no_newline'
        ? line.kind
        : 'unknown'
    const row = el(
      'div',
      `file-diff-line file-diff-line-${kind.replace(/_/g, '-')}`,
    )
    row.dataset.kind = line.kind
    row.dataset.oldLine = line.old_line == null ? '' : String(line.old_line)
    row.dataset.newLine = line.new_line == null ? '' : String(line.new_line)
    const marker =
      kind === 'addition'
        ? '+'
        : kind === 'deletion'
          ? '-'
          : kind === 'no_newline'
            ? '\\'
            : kind === 'context'
              ? ' '
              : '?'
    row.appendChild(
      el('span', 'file-diff-line-old', line.old_line == null ? '' : String(line.old_line)),
    )
    row.appendChild(
      el('span', 'file-diff-line-new', line.new_line == null ? '' : String(line.new_line)),
    )
    row.appendChild(el('span', 'file-diff-line-marker', marker))
    row.appendChild(el('span', 'file-diff-line-text', line.text))
    lines.appendChild(row)
  }
  box.appendChild(lines)
  return box
}

function renderFileDiff(panel: HTMLElement, res: FileDiffResponse) {
  const body = el('div', 'file-diff-body')
  body.dataset.oldSnapshotId = res.old_snapshot_id
  body.dataset.newSnapshotId = res.new_snapshot_id
  body.dataset.path = res.path
  body.dataset.oldCommit = res.old_commit
  body.dataset.newCommit = res.new_commit
  body.dataset.oldBlob = res.old_blob
  body.dataset.newBlob = res.new_blob
  body.dataset.sameBlob = String(res.same_blob)
  body.dataset.contextLines = String(res.context_lines)
  body.dataset.maxOutputBytes = String(res.max_output_bytes)
  body.dataset.maxLines = String(res.max_lines)
  body.dataset.timeoutMs = String(res.timeout_ms)
  body.dataset.outputBytes = String(res.output_bytes)
  body.dataset.lineCount = String(res.line_count)
  body.dataset.complete = String(res.complete)
  body.dataset.truncated = String(res.truncated)
  body.dataset.shallow = String(res.shallow)
  const reasons = res.incomplete_reasons ?? []
  body.dataset.incompleteReasons = reasons.join(',')
  body.appendChild(
    el(
      'div',
      'file-diff-direction',
      `old snapshot ${res.old_snapshot_id} (${res.old_commit}) → new snapshot ${res.new_snapshot_id} (${res.new_commit})`,
    ),
  )
  body.appendChild(el('div', 'file-diff-path', res.path))
  body.appendChild(
    el(
      'div',
      'file-diff-meta',
      `Fixed server budget: ${res.context_lines}-line context · max ${res.max_output_bytes} output bytes · max ${res.max_lines} lines · ${res.timeout_ms} ms timeout.`,
    ),
  )
  const capReasons = new Set([
    'output_byte_limit_reached',
    'line_limit_reached',
    'timeout_reached',
  ])
  const incomplete = !res.complete || res.truncated || res.shallow || reasons.length > 0
  if (incomplete) {
    const cap = res.truncated || reasons.some((reason) => capReasons.has(reason))
    const shallow = res.shallow || reasons.includes('shallow_repository')
    const otherReasons = reasons.filter(
      (reason) => !capReasons.has(reason) && reason !== 'shallow_repository',
    )
    const partial = el('div', 'file-diff-partial')
    partial.dataset.complete = 'false'
    partial.dataset.incompleteReasons = reasons.join(',')
    partial.setAttribute('role', 'status')
    partial.appendChild(
      el(
        'div',
        'file-diff-partial-reasons',
        `Partial diff (${reasons.join(', ') || 'incomplete'}):`,
      ),
    )
    if (cap) {
      partial.appendChild(
        el(
          'div',
          'file-diff-partial-cap',
          `results were cut off or incomplete under the fixed output/line/time budget (${reasons.filter((reason) => capReasons.has(reason)).join(', ') || 'budget incomplete'}); this is not complete, only complete hunks were returned, and no pagination is available.`,
        ),
      )
    }
    if (shallow) {
      partial.appendChild(
        el(
          'div',
          'file-diff-partial-shallow',
          'the repository is a shallow clone, so diff completeness may be affected; this is not complete.',
        ),
      )
    }
    if (otherReasons.length > 0 || (!cap && !shallow)) {
      partial.appendChild(
        el(
          'div',
          'file-diff-partial-other',
          'the result is incomplete; this is not complete and no pagination is available.',
        ),
      )
    }
    body.appendChild(partial)
  } else {
    body.appendChild(
      el(
        'div',
        'file-diff-complete',
        `Complete within the fixed server bounds (${res.hunks.length} hunks).`,
      ),
    )
  }
  if (res.same_blob) {
    body.appendChild(
      el(
        'div',
        'file-diff-same-blob',
        'Same blob at old and new snapshots: no text differences.',
      ),
    )
  } else if (res.hunks.length === 0) {
    body.appendChild(
      el(
        'div',
        'file-diff-empty',
        incomplete
          ? 'No complete hunks were returned before the cutoff; this is not a complete diff.'
          : 'No hunks were returned for this path.',
      ),
    )
  } else {
    const hunks = el('div', 'file-diff-hunks')
    for (const hunk of res.hunks) {
      hunks.appendChild(renderFileDiffHunk(hunk))
    }
    body.appendChild(hunks)
  }
  body.appendChild(
    el(
      'div',
      'file-diff-note',
      res.diff_note ||
        'Fixed server-side single-file text diff; external diff and textconv are disabled.',
    ),
  )
  panel.appendChild(body)
}


// ---------------------------------------------------------------------------
// #295 fixed multi-mount pair file diff panel
// ---------------------------------------------------------------------------

const MOUNT_DIFF_FIELDS = [
  'old_snapshot_id',
  'new_snapshot_id',
  'mount',
  'project_name',
  'old_recorded_commit',
  'new_recorded_commit',
  'workspace_path',
  'repo_relative_path',
  'path',
  'old_commit',
  'new_commit',
  'old_blob',
  'new_blob',
  'same_blob',
  'context_lines',
  'max_output_bytes',
  'max_lines',
  'timeout_ms',
  'hunks',
  'output_bytes',
  'line_count',
  'complete',
  'truncated',
  'shallow',
  'diff_note',
  'incomplete_reasons',
] as const
const MOUNT_DIFF_HUNK_FIELDS = [
  'old_start',
  'old_lines',
  'new_start',
  'new_lines',
  'header',
  'lines',
] as const
const MOUNT_DIFF_LINE_FIELDS = [
  'kind',
  'old_line',
  'new_line',
  'text',
] as const
const MOUNT_DIFF_CONTEXT_LINES = 3
const MOUNT_DIFF_DEFAULT_OUTPUT_BYTES = 262144
const MOUNT_DIFF_DEFAULT_MAX_LINES = 2000
const MOUNT_DIFF_DEFAULT_TIMEOUT_MS = 5000
const MOUNT_DIFF_MAX_LINE_NUMBER = 4 * 1024 * 1024
const MOUNT_DIFF_NO_NEWLINE_TEXT = 'No newline at end of file'
const MOUNT_DIFF_NOTE =
  'bounded same-repository same-path text diff for two clean pinned commits; ' +
  'fixed 3-line context, myers algorithm, external diff and textconv disabled; ' +
  'only same-mode regular UTF-8 non-NUL blobs; no ' +
  'renames/moves/copies/additions/deletions/mode changes; same blob yields no ' +
  'hunks; shallow is explicit incomplete'
const MOUNT_DIFF_REASONS = [
  'output_byte_limit_reached',
  'line_limit_reached',
  'timeout_reached',
  'shallow_repository',
] as const
type MountDiffLineKind = 'context' | 'deletion' | 'addition' | 'no_newline'
interface MountDiffLine {
  kind: MountDiffLineKind
  old_line: number | null
  new_line: number | null
  text: string
}
interface MountDiffHunk {
  old_start: number
  old_lines: number
  new_start: number
  new_lines: number
  header: string
  lines: MountDiffLine[]
}
interface MountDiffResponse {
  old_snapshot_id: string
  new_snapshot_id: string
  mount: string
  project_name: string
  old_recorded_commit: string
  new_recorded_commit: string
  workspace_path: string
  repo_relative_path: string
  path: string
  old_commit: string
  new_commit: string
  old_blob: string
  new_blob: string
  same_blob: boolean
  context_lines: number
  max_output_bytes: number
  max_lines: number
  timeout_ms: number
  hunks: MountDiffHunk[]
  output_bytes: number
  line_count: number
  complete: boolean
  truncated: boolean
  shallow: boolean
  diff_note: string
  incomplete_reasons: string[]
}
interface MountDiffExpected {
  snapshot: string
  oldSnapshotId: string
  newSnapshotId: string
  mount: string
  projectName: string
  recordedCommit: string
  workspacePath: string
  repoRelativePath: string
}

class MountDiffValidationError extends Error {
  detailCode: string
  constructor(detailCode: string, message: string) {
    super(message)
    this.name = 'MountDiffValidationError'
    this.detailCode = detailCode
  }
}

function mountDiffFail(detailCode: string, message: string): never {
  throw new MountDiffValidationError(detailCode, message)
}

function mountDiffUtf8Length(value: string): number {
  return new TextEncoder().encode(value).length
}

function mountDiffIsControlText(value: string): boolean {
  return /[\u0000-\u001f\u007f-\u009f]/.test(value)
}

function mountDiffCheckRelativePath(value: unknown, label: string): string {
  if (typeof value !== 'string' || !value) {
    mountDiffFail('malformed_success', `${label} must be a non-empty string`)
  }
  if (mountDiffUtf8Length(value) > 4096) {
    mountDiffFail('malformed_success', `${label} exceeds 4096 UTF-8 bytes`)
  }
  if (value.includes('\0') || mountDiffIsControlText(value)) {
    mountDiffFail('malformed_success', `${label} contains control characters`)
  }
  if (value.includes('\\')) {
    mountDiffFail('malformed_success', `${label} contains backslash`)
  }
  if (value.startsWith('/') || value.endsWith('/')) {
    mountDiffFail('malformed_success', `${label} is absolute or has trailing slash`)
  }
  if (
    value
      .split('/')
      .some((part) => part.length === 0 || part === '.' || part === '..')
  ) {
    mountDiffFail('malformed_success', `${label} is not normalized`)
  }
  return value
}

function mountDiffCheckMount(value: unknown): string {
  if (typeof value !== 'string' || !value) {
    mountDiffFail('malformed_success', 'mount must be a non-empty string')
  }
  const issue = canonicalMountPathError(value)
  if (issue) mountDiffFail('malformed_success', `mount is invalid: ${issue}`)
  return value
}

function mountDiffCheckProjectName(value: unknown): string {
  if (typeof value !== 'string' || !value) {
    mountDiffFail('malformed_success', 'project_name must be a non-empty string')
  }
  if (mountDiffUtf8Length(value) > 4096) {
    mountDiffFail('malformed_success', 'project_name exceeds 4096 UTF-8 bytes')
  }
  if (value.includes('\0') || value.includes('\\') || mountDiffIsControlText(value)) {
    mountDiffFail('malformed_success', 'project_name contains forbidden path/control bytes')
  }
  if (
    value.startsWith('/') ||
    /^[A-Za-z]:/.test(value) ||
    value === '.' ||
    value === '..'
  ) {
    mountDiffFail('malformed_success', 'project_name has absolute-path shape')
  }
  return value
}

function mountDiffRequireU64(value: unknown, label: string, minimum = 0): number {
  if (
    typeof value !== 'number' ||
    !Number.isSafeInteger(value) ||
    value < minimum ||
    value < 0
  ) {
    mountDiffFail('malformed_success', `${label} must be a bounded non-negative integer`)
  }
  return value
}

function mountDiffRequireNullableLine(value: unknown, label: string): number | null {
  if (value === null) return null
  const line = mountDiffRequireU64(value, label, 1)
  if (line > MOUNT_DIFF_MAX_LINE_NUMBER) {
    mountDiffFail('lines_invalid', `${label} exceeds the 4 MiB input line bound`)
  }
  return line
}

function mountDiffParseHunkHeader(header: unknown): [number, number, number, number, string] {
  if (typeof header !== 'string') {
    mountDiffFail('hunks_invalid', 'hunk header must be a string')
  }
  if (header.includes('\n')) {
    mountDiffFail('hunks_invalid', 'hunk header must not contain LF')
  }
  const match = /^@@ -([0-9]+)(?:,([0-9]+))? \+([0-9]+)(?:,([0-9]+))? @@(.*)$/.exec(header)
  if (!match) {
    mountDiffFail('hunks_invalid', `invalid file diff hunk header: ${header}`)
  }
  const parseNum = (raw: string | undefined, label: string, fallback?: number): number => {
    if (raw === undefined && fallback !== undefined) return fallback
    const digits = raw ?? ''
    if (!/^[0-9]+$/.test(digits)) {
      mountDiffFail('hunks_invalid', `invalid hunk header ${label}`)
    }
    const parsed = Number(digits)
    if (!Number.isSafeInteger(parsed) || parsed < 0) {
      mountDiffFail('hunks_invalid', `hunk header ${label} exceeds integer range`)
    }
    return parsed
  }
  const oldStart = parseNum(match[1], 'old_start')
  const oldLines = parseNum(match[2], 'old_lines', 1)
  const newStart = parseNum(match[3], 'new_start')
  const newLines = parseNum(match[4], 'new_lines', 1)
  if ((oldLines > 0 && oldStart === 0) || (newLines > 0 && newStart === 0)) {
    mountDiffFail('hunks_invalid', 'hunk header uses start 0 with positive count')
  }
  return [oldStart, oldLines, newStart, newLines, match[5]]
}

function validateMountFileDiffResponse(
  raw: unknown,
  expected: MountDiffExpected,
): MountDiffResponse {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    mountDiffFail('malformed_success', 'mount-diff response is not an object')
  }
  const obj = raw as Record<string, unknown>
  if (!hasExactKeys(obj, MOUNT_DIFF_FIELDS)) {
    mountDiffFail('malformed_success', 'mount-diff response fields do not match the closed 26-field contract')
  }
  const oldSnapshotId = obj.old_snapshot_id
  const newSnapshotId = obj.new_snapshot_id
  for (const [name, value] of [
    ['old_snapshot_id', oldSnapshotId],
    ['new_snapshot_id', newSnapshotId],
  ] as const) {
    if (
      typeof value !== 'string' ||
      !value ||
      value.includes('\r') ||
      value.includes('\n')
    ) {
      mountDiffFail('malformed_success', `${name} must be a non-empty string without CR/LF`)
    }
  }
  if (expected.newSnapshotId !== expected.snapshot) {
    mountDiffFail('provenance_invalid', 'requested pair new snapshot does not match the loaded snapshot')
  }
  if (oldSnapshotId !== expected.oldSnapshotId || newSnapshotId !== expected.newSnapshotId) {
    mountDiffFail('snapshot_id_mismatch', 'mount-diff response snapshot pair does not match the configured pair')
  }
  const mount = mountDiffCheckMount(obj.mount)
  if (mount !== expected.mount) {
    mountDiffFail('mount_mismatch', 'mount-diff response mount does not match the verified owner')
  }
  const projectName = mountDiffCheckProjectName(obj.project_name)
  if (projectName !== expected.projectName) {
    mountDiffFail('project_name_mismatch', 'mount-diff response project_name does not match the verified catalog')
  }
  const oldRecordedCommit = obj.old_recorded_commit
  const newRecordedCommit = obj.new_recorded_commit
  if (
    !isFullLowercaseGitOid(oldRecordedCommit) ||
    !isFullLowercaseGitOid(newRecordedCommit)
  ) {
    mountDiffFail('recorded_commit_mismatch', 'mount-diff recorded commits must be lowercase full 40/64-hex OIDs')
  }
  if (newRecordedCommit !== expected.recordedCommit) {
    mountDiffFail('recorded_commit_mismatch', 'mount-diff new_recorded_commit does not match the verified clean catalog commit')
  }
  if (oldSnapshotId === newSnapshotId && oldRecordedCommit !== newRecordedCommit) {
    mountDiffFail('recorded_commit_mismatch', 'A=A mount-diff requires equal old/new recorded commits')
  }
  const workspacePath = mountDiffCheckRelativePath(obj.workspace_path, 'workspace_path')
  const repoRelativePath = mountDiffCheckRelativePath(obj.repo_relative_path, 'repo_relative_path')
  const path = mountDiffCheckRelativePath(obj.path, 'path')
  if (repoRelativePath !== expected.repoRelativePath) {
    mountDiffFail('repo_relative_path_mismatch', 'mount-diff repo_relative_path does not match the verified path suffix')
  }
  if (path !== repoRelativePath) {
    mountDiffFail('path_mismatch', 'mount-diff path must equal repo_relative_path')
  }
  if (workspacePath !== `${mount}/${repoRelativePath}`) {
    mountDiffFail('workspace_path_mismatch', 'mount-diff workspace_path must equal mount + "/" + repo_relative_path')
  }
  if (workspacePath !== expected.workspacePath) {
    mountDiffFail('workspace_path_mismatch', 'mount-diff workspace_path does not match the requested literal path')
  }
  const oldCommit = obj.old_commit
  const newCommit = obj.new_commit
  const oldBlob = obj.old_blob
  const newBlob = obj.new_blob
  for (const [name, value] of [
    ['old_commit', oldCommit],
    ['new_commit', newCommit],
    ['old_blob', oldBlob],
    ['new_blob', newBlob],
  ] as const) {
    if (!isFullLowercaseGitOid(value)) {
      mountDiffFail('commit_mismatch', `mount-diff ${name} must be a lowercase full 40/64-hex OID`)
    }
  }
  if (oldCommit !== oldRecordedCommit || newCommit !== newRecordedCommit) {
    mountDiffFail('commit_mismatch', 'mount-diff diff commits must equal the recorded commits')
  }
  const oldBlobStr = oldBlob as string
  const newBlobStr = newBlob as string
  if (oldSnapshotId === newSnapshotId && oldCommit !== newCommit) {
    mountDiffFail('commit_mismatch', 'A=A mount-diff requires equal old_commit/new_commit')
  }
  if (oldCommit === newCommit && oldBlobStr !== newBlobStr) {
    mountDiffFail('blob_mismatch', 'equal commits require equal old_blob/new_blob for the same path')
  }
  const derivedSameBlob = oldBlobStr === newBlobStr
  if (typeof obj.same_blob !== 'boolean' || obj.same_blob !== derivedSameBlob) {
    mountDiffFail('same_blob_invalid', 'mount-diff same_blob must equal (old_blob == new_blob)')
  }
  for (const field of [
    'context_lines',
    'max_output_bytes',
    'max_lines',
    'timeout_ms',
  ] as const) {
    if (typeof obj[field] !== 'number' || !Number.isSafeInteger(obj[field])) {
      mountDiffFail('budget_invalid', `mount-diff ${field} must be an integer`)
    }
  }
  if (obj.context_lines !== MOUNT_DIFF_CONTEXT_LINES) {
    mountDiffFail('budget_invalid', `mount-diff context_lines must be ${MOUNT_DIFF_CONTEXT_LINES}`)
  }
  if (obj.max_output_bytes !== MOUNT_DIFF_DEFAULT_OUTPUT_BYTES) {
    mountDiffFail('budget_invalid', 'mount-diff max_output_bytes must echo the fixed request default')
  }
  if (obj.max_lines !== MOUNT_DIFF_DEFAULT_MAX_LINES) {
    mountDiffFail('budget_invalid', 'mount-diff max_lines must echo the fixed request default')
  }
  if (obj.timeout_ms !== MOUNT_DIFF_DEFAULT_TIMEOUT_MS) {
    mountDiffFail('budget_invalid', 'mount-diff timeout_ms must echo the fixed request default')
  }
  if (obj.diff_note !== MOUNT_DIFF_NOTE) {
    mountDiffFail('diff_note_invalid', 'mount-diff diff_note does not match the fixed production note')
  }
  if (!Array.isArray(obj.hunks)) {
    mountDiffFail('hunks_invalid', 'mount-diff hunks must be an array')
  }
  const hunksRaw = obj.hunks
  if (hunksRaw.length > MOUNT_DIFF_DEFAULT_MAX_LINES) {
    mountDiffFail('hunks_invalid', 'mount-diff hunks exceed max_lines')
  }
  const parsedHunks: MountDiffHunk[] = []
  let lineCountSum = 0
  let returnedMinRawBytes = 0
  let oldEofLine: number | null = null
  let newEofLine: number | null = null
  let previousHunk: [number, number, number, number] | null = null
  for (let hunkIndex = 0; hunkIndex < hunksRaw.length; hunkIndex += 1) {
    const rawHunk = hunksRaw[hunkIndex]
    if (!rawHunk || typeof rawHunk !== 'object' || Array.isArray(rawHunk)) {
      mountDiffFail('hunks_invalid', `hunks[${hunkIndex}] must be an object`)
    }
    const hunk = rawHunk as Record<string, unknown>
    if (!hasExactKeys(hunk, MOUNT_DIFF_HUNK_FIELDS)) {
      mountDiffFail('hunks_invalid', `hunks[${hunkIndex}] fields do not match the closed six-field contract`)
    }
    const oldStart = mountDiffRequireU64(hunk.old_start, `hunks[${hunkIndex}].old_start`)
    const oldLines = mountDiffRequireU64(hunk.old_lines, `hunks[${hunkIndex}].old_lines`)
    const newStart = mountDiffRequireU64(hunk.new_start, `hunks[${hunkIndex}].new_start`)
    const newLines = mountDiffRequireU64(hunk.new_lines, `hunks[${hunkIndex}].new_lines`)
    const parsed = mountDiffParseHunkHeader(hunk.header)
    if (
      parsed[0] !== oldStart ||
      parsed[1] !== oldLines ||
      parsed[2] !== newStart ||
      parsed[3] !== newLines
    ) {
      mountDiffFail('hunks_invalid', `hunks[${hunkIndex}].header numeric ranges do not match hunk fields`)
    }
    if (
      oldLines > MOUNT_DIFF_DEFAULT_MAX_LINES ||
      newLines > MOUNT_DIFF_DEFAULT_MAX_LINES
    ) {
      mountDiffFail('hunks_invalid', `hunks[${hunkIndex}] header counts exceed max_lines`)
    }
    if (
      oldStart > MOUNT_DIFF_MAX_LINE_NUMBER ||
      newStart > MOUNT_DIFF_MAX_LINE_NUMBER
    ) {
      mountDiffFail('hunks_invalid', `hunks[${hunkIndex}] start exceeds 4 MiB input line bound`)
    }
    if (
      oldLines > 0 &&
      oldStart + oldLines - 1 > MOUNT_DIFF_MAX_LINE_NUMBER
    ) {
      mountDiffFail('hunks_invalid', `hunks[${hunkIndex}] old range exceeds 4 MiB input line bound`)
    }
    if (
      newLines > 0 &&
      newStart + newLines - 1 > MOUNT_DIFF_MAX_LINE_NUMBER
    ) {
      mountDiffFail('hunks_invalid', `hunks[${hunkIndex}] new range exceeds 4 MiB input line bound`)
    }
    const oldOffset = oldStart - (oldLines > 0 ? 1 : 0)
    const newOffset = newStart - (newLines > 0 ? 1 : 0)
    if (previousHunk === null) {
      if (oldOffset !== newOffset) {
        mountDiffFail('hunks_invalid', 'first hunk old/new offsets differ')
      }
    } else {
      const [prevOldStart, prevOldLines, prevNewStart, prevNewLines] = previousHunk
      const prevOldOffset = prevOldStart - (prevOldLines > 0 ? 1 : 0)
      const prevNewOffset = prevNewStart - (prevNewLines > 0 ? 1 : 0)
      const oldGap = oldOffset - (prevOldOffset + prevOldLines)
      const newGap = newOffset - (prevNewOffset + prevNewLines)
      if (oldGap < 0 || newGap < 0 || oldGap !== newGap) {
        mountDiffFail('hunks_invalid', `hunks[${hunkIndex}] changed unchanged-gap lengths differ`)
      }
    }
    if (oldEofLine !== null && (oldLines !== 0 || oldStart !== oldEofLine)) {
      mountDiffFail('hunks_invalid', `hunks[${hunkIndex}] old side after EOF marker must anchor at EOF line`)
    }
    if (newEofLine !== null && (newLines !== 0 || newStart !== newEofLine)) {
      mountDiffFail('hunks_invalid', `hunks[${hunkIndex}] new side after EOF marker must anchor at EOF line`)
    }
    previousHunk = [oldStart, oldLines, newStart, newLines]
    returnedMinRawBytes += mountDiffUtf8Length(String(hunk.header)) + 1
    if (!Array.isArray(hunk.lines)) {
      mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines must be an array`)
    }
    const linesRaw = hunk.lines
    if (linesRaw.length === 0) {
      mountDiffFail('hunks_invalid', `hunks[${hunkIndex}].lines must not be empty`)
    }
    if (linesRaw.length > MOUNT_DIFF_DEFAULT_MAX_LINES) {
      mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines exceed max_lines`)
    }
    let oldCursor: number = oldLines > 0 ? oldStart : 0
    let newCursor: number = newLines > 0 ? newStart : 0
    let oldSeen = 0
    let newSeen = 0
    let lastKind: MountDiffLineKind | null = null
    let lastCanMarkOld = false
    let lastCanMarkNew = false
    let lastOldLine: number | null = null
    let lastNewLine: number | null = null
    let hasChange = false
    const parsedLines: MountDiffLine[] = []
    for (let lineIndex = 0; lineIndex < linesRaw.length; lineIndex += 1) {
      const rawLine = linesRaw[lineIndex]
      if (!rawLine || typeof rawLine !== 'object' || Array.isArray(rawLine)) {
        mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}] must be an object`)
      }
      const line = rawLine as Record<string, unknown>
      if (!hasExactKeys(line, MOUNT_DIFF_LINE_FIELDS)) {
        mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}] fields mismatch`)
      }
      const kind = line.kind
      if (
        kind !== 'context' &&
        kind !== 'deletion' &&
        kind !== 'addition' &&
        kind !== 'no_newline'
      ) {
        mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}].kind is invalid`)
      }
      const oldLine = mountDiffRequireNullableLine(
        line.old_line,
        `hunks[${hunkIndex}].lines[${lineIndex}].old_line`,
      )
      const newLine = mountDiffRequireNullableLine(
        line.new_line,
        `hunks[${hunkIndex}].lines[${lineIndex}].new_line`,
      )
      if (typeof line.text !== 'string') {
        mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}].text must be a string`)
      }
      const text = line.text
      if (text.includes('\n') || text.includes('\0')) {
        mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}].text contains LF/NUL`)
      }
      if (kind === 'context') {
        if (oldEofLine !== null || newEofLine !== null) {
          mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}] context consumes a side marked EOF`)
        }
        if (oldLine === null || newLine === null) {
          mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}] context requires both line numbers`)
        }
        if (oldSeen >= oldLines || newSeen >= newLines) {
          mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}] exceeds hunk counts`)
        }
        if (oldLine !== oldCursor || newLine !== newCursor) {
          mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}] context coordinates mismatch`)
        }
        oldSeen += 1
        newSeen += 1
        oldCursor += 1
        newCursor += 1
        lastKind = 'context'
        lastOldLine = oldLine
        lastNewLine = newLine
        lastCanMarkOld = oldSeen === oldLines
        lastCanMarkNew = newSeen === newLines
      } else if (kind === 'deletion') {
        if (oldEofLine !== null) {
          mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}] deletion consumes old side marked EOF`)
        }
        hasChange = true
        if (oldLine === null || newLine !== null) {
          mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}] deletion requires old_line and new_line=null`)
        }
        if (oldSeen >= oldLines) {
          mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}] deletion exceeds old_lines`)
        }
        if (oldLine !== oldCursor) {
          mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}] deletion old line mismatch`)
        }
        oldSeen += 1
        oldCursor += 1
        lastKind = 'deletion'
        lastOldLine = oldLine
        lastCanMarkOld = oldSeen === oldLines
        lastCanMarkNew = false
      } else if (kind === 'addition') {
        if (newEofLine !== null) {
          mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}] addition consumes new side marked EOF`)
        }
        hasChange = true
        if (oldLine !== null || newLine === null) {
          mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}] addition requires old_line=null and new_line`)
        }
        if (newSeen >= newLines) {
          mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}] addition exceeds new_lines`)
        }
        if (newLine !== newCursor) {
          mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}] addition new line mismatch`)
        }
        newSeen += 1
        newCursor += 1
        lastKind = 'addition'
        lastNewLine = newLine
        lastCanMarkOld = false
        lastCanMarkNew = newSeen === newLines
      } else {
        if (oldLine !== null || newLine !== null) {
          mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}] no_newline requires null line numbers`)
        }
        if (text !== MOUNT_DIFF_NO_NEWLINE_TEXT) {
          mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}] no_newline text mismatch`)
        }
        if (
          lastKind !== null &&
          (lastKind === 'context' ||
            lastKind === 'deletion' ||
            lastKind === 'addition') &&
          (lastCanMarkOld || lastCanMarkNew)
        ) {
          if (lastKind === 'context' && !(lastCanMarkOld && lastCanMarkNew)) {
            mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}] no_newline after context requires both EOF sides`)
          }
        } else {
          mountDiffFail('lines_invalid', `hunks[${hunkIndex}].lines[${lineIndex}] no_newline must immediately follow an EOF-reaching content line`)
        }
        if (lastKind === 'context') {
          oldEofLine = lastOldLine
          newEofLine = lastNewLine
        } else if (lastKind === 'deletion') {
          oldEofLine = lastOldLine
        } else {
          newEofLine = lastNewLine
        }
        lastKind = 'no_newline'
        lastCanMarkOld = false
        lastCanMarkNew = false
      }
      returnedMinRawBytes += mountDiffUtf8Length(text) + (kind === 'no_newline' ? 3 : 2)
      parsedLines.push({ kind, old_line: oldLine, new_line: newLine, text })
    }
    if (!hasChange) {
      mountDiffFail('hunks_invalid', `hunks[${hunkIndex}] contains no deletion/addition`)
    }
    if (oldSeen !== oldLines || newSeen !== newLines) {
      mountDiffFail('hunks_invalid', `hunks[${hunkIndex}] consumed lines do not match header counts`)
    }
    lineCountSum += parsedLines.length
    parsedHunks.push({
      old_start: oldStart,
      old_lines: oldLines,
      new_start: newStart,
      new_lines: newLines,
      header: String(hunk.header),
      lines: parsedLines,
    })
  }
  const outputBytes = mountDiffRequireU64(obj.output_bytes, 'output_bytes')
  if (outputBytes > MOUNT_DIFF_DEFAULT_OUTPUT_BYTES) {
    mountDiffFail('output_bytes_invalid', 'mount-diff output_bytes exceeds max_output_bytes')
  }
  const lineCount = mountDiffRequireU64(obj.line_count, 'line_count')
  if (lineCount > MOUNT_DIFF_DEFAULT_MAX_LINES) {
    mountDiffFail('output_bytes_invalid', 'mount-diff line_count exceeds max_lines')
  }
  if (lineCount !== lineCountSum) {
    mountDiffFail('output_bytes_invalid', 'mount-diff line_count does not equal returned hunk lines')
  }
  if (outputBytes < returnedMinRawBytes) {
    mountDiffFail('output_bytes_invalid', 'mount-diff output_bytes is below the returned hunk raw lower bound')
  }
  if (hunksRaw.length > 0 && outputBytes === 0) {
    mountDiffFail('output_bytes_invalid', 'mount-diff non-empty hunks require positive output_bytes')
  }
  if (outputBytes === 0 && (hunksRaw.length > 0 || lineCount !== 0)) {
    mountDiffFail('output_bytes_invalid', 'mount-diff output_bytes=0 requires empty hunks and line_count=0')
  }
  if (
    typeof obj.complete !== 'boolean' ||
    typeof obj.truncated !== 'boolean' ||
    typeof obj.shallow !== 'boolean'
  ) {
    mountDiffFail('flags_invalid', 'mount-diff complete/truncated/shallow must be booleans')
  }
  if (!Array.isArray(obj.incomplete_reasons)) {
    mountDiffFail('reasons_invalid', 'mount-diff incomplete_reasons must be an array')
  }
  const reasons = obj.incomplete_reasons
  if (reasons.length > MOUNT_DIFF_REASONS.length) {
    mountDiffFail('reasons_invalid', 'mount-diff incomplete_reasons is too long')
  }
  const reasonSet = new Set<string>()
  for (const reason of reasons) {
    if (
      typeof reason !== 'string' ||
      !(MOUNT_DIFF_REASONS as readonly string[]).includes(reason)
    ) {
      mountDiffFail('reasons_invalid', 'mount-diff incomplete_reasons contains an unknown reason')
    }
    if (reasonSet.has(reason)) {
      mountDiffFail('reasons_invalid', 'mount-diff incomplete_reasons contains duplicates')
    }
    reasonSet.add(reason)
  }
  const orderedReasons = MOUNT_DIFF_REASONS.filter((reason) => reasonSet.has(reason))
  if (
    reasons.length !== orderedReasons.length ||
    reasons.some((reason, index) => reason !== orderedReasons[index])
  ) {
    mountDiffFail('reasons_invalid', 'mount-diff incomplete_reasons must follow fixed production order')
  }
  const hasOutput = reasonSet.has('output_byte_limit_reached')
  const hasLine = reasonSet.has('line_limit_reached')
  const hasTimeout = reasonSet.has('timeout_reached')
  const hasShallow = reasonSet.has('shallow_repository')
  if (obj.complete !== (reasons.length === 0)) {
    mountDiffFail('flags_invalid', 'mount-diff complete must equal incomplete_reasons empty')
  }
  if (obj.truncated !== (hasOutput || hasLine || hasTimeout)) {
    mountDiffFail('flags_invalid', 'mount-diff truncated must equal presence of cap reasons')
  }
  if (obj.shallow !== hasShallow) {
    mountDiffFail('flags_invalid', 'mount-diff shallow must equal presence of shallow_repository')
  }
  if (hasOutput && !hasTimeout && outputBytes !== MOUNT_DIFF_DEFAULT_OUTPUT_BYTES) {
    mountDiffFail('output_bytes_invalid', 'mount-diff output_byte_limit_reached requires output_bytes == max_output_bytes')
  }
  if (
    hasOutput &&
    hasTimeout &&
    outputBytes !== 0 &&
    outputBytes !== MOUNT_DIFF_DEFAULT_OUTPUT_BYTES
  ) {
    mountDiffFail('output_bytes_invalid', 'mount-diff output/timeout cap requires output_bytes 0 or max_output_bytes')
  }
  if (hasLine && outputBytes === 0) {
    mountDiffFail('output_bytes_invalid', 'mount-diff line_limit_reached requires positive output_bytes')
  }
  if (hasLine) {
    const lineLimitMinBytes =
      returnedMinRawBytes + 2 * (MOUNT_DIFF_DEFAULT_MAX_LINES + 1 - lineCount)
    if (outputBytes < lineLimitMinBytes) {
      mountDiffFail('output_bytes_invalid', 'mount-diff line_limit_reached output_bytes below minimum raw bound')
    }
  }
  if ((hasOutput || hasTimeout) && outputBytes === 0) {
    if (hunksRaw.length > 0 || lineCount !== 0 || hasLine) {
      mountDiffFail('output_bytes_invalid', 'mount-diff zero-byte output/timeout prefix cannot contain hunks or line_limit_reached')
    }
  }
  if (obj.same_blob) {
    if (hunksRaw.length > 0 || lineCount !== 0 || outputBytes !== 0 || obj.truncated) {
      mountDiffFail('same_blob_invalid', 'same_blob=true requires hunks=[], line_count=0, output_bytes=0 and truncated=false')
    }
    if (
      reasons.length !== 0 &&
      !(reasons.length === 1 && reasons[0] === 'shallow_repository')
    ) {
      mountDiffFail('reasons_invalid', 'same_blob=true allows only no reason or shallow_repository')
    }
  } else {
    if (
      hunksRaw.length === 0 &&
      !(hasOutput || hasLine || hasTimeout)
    ) {
      mountDiffFail('hunks_invalid', 'same_blob=false with empty hunks requires a cap reason')
    }
    if (obj.complete && (hunksRaw.length === 0 || outputBytes === 0)) {
      mountDiffFail('hunks_invalid', 'complete differing-blob diff requires a hunk and positive output_bytes')
    }
  }
  const passedHunks: MountDiffHunk[] = parsedHunks.map((hunk, index) => ({
    old_start: hunk.old_start,
    old_lines: hunk.old_lines,
    new_start: hunk.new_start,
    new_lines: hunk.new_lines,
    header: String((hunksRaw[index] as Record<string, unknown>).header),
    lines: hunk.lines,
  }))
  const finalReasons = orderedReasons.slice()
  return {
    old_snapshot_id: oldSnapshotId,
    new_snapshot_id: newSnapshotId,
    mount,
    project_name: projectName,
    old_recorded_commit: oldRecordedCommit,
    new_recorded_commit: newRecordedCommit,
    workspace_path: workspacePath,
    repo_relative_path: repoRelativePath,
    path,
    old_commit: oldCommit as string,
    new_commit: newCommit as string,
    old_blob: oldBlobStr,
    new_blob: newBlobStr,
    same_blob: obj.same_blob,
    context_lines: obj.context_lines,
    max_output_bytes: obj.max_output_bytes,
    max_lines: obj.max_lines,
    timeout_ms: obj.timeout_ms,
    hunks: passedHunks,
    output_bytes: outputBytes,
    line_count: lineCount,
    complete: obj.complete,
    truncated: obj.truncated,
    shallow: obj.shallow,
    diff_note: obj.diff_note,
    incomplete_reasons: finalReasons,
  }
}

async function fetchMountDiffResponse(url: string): Promise<MountHistoryFetchResult> {
  const response = await fetch(`${API_BASE}${url}`, {
    method: 'GET',
    headers: { Accept: 'application/json' },
  })
  const text = await response.text()
  const contentType = response.headers.get('content-type') ?? ''
  let body: unknown = null
  let jsonParsed = false
  let parseError: string | null = null
  if (text.trim().length > 0) {
    try {
      const parsed: unknown = JSON.parse(text)
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
        body = parsed
        jsonParsed = true
      } else {
        parseError = 'JSON payload is not an object'
      }
    } catch (error) {
      parseError = error instanceof Error ? error.message : String(error)
    }
  } else {
    parseError = 'empty response body'
  }
  const trimmed = text.trimStart().toLowerCase()
  const htmlLike =
    contentType.toLowerCase().includes('text/html') ||
    trimmed.startsWith('<!doctype html') ||
    trimmed.startsWith('<html')
  return {
    status: response.status,
    contentType,
    body,
    rawText: text,
    jsonParsed,
    htmlLike,
    parseError,
  }
}

function renderMountDiffErrorState(
  target: HTMLElement,
  options: {
    className: string
    kind: string
    code: string
    title: string
    message: string
    status?: number
    detailCode?: string
  },
): void {
  const body = el('div', 'file-history-body mount-diff-body')
  const box = el(
    'div',
    `file-history-error mount-diff-error-box ${options.className}`,
    `${options.title} (${options.code}): ${options.message}`,
  )
  box.dataset.errorCode = options.code
  box.dataset.errorKind = options.kind
  if (options.status !== undefined) {
    box.dataset.httpStatus = String(options.status)
  }
  if (options.detailCode) {
    box.dataset.detailCode = options.detailCode
  }
  box.setAttribute('role', 'alert')
  body.appendChild(box)
  target.appendChild(body)
}

function renderMountDiffProvenanceUnavailable(
  target: HTMLElement,
  message: string,
  detailCode: string,
): void {
  renderMountDiffErrorState(target, {
    className: 'mount-diff-provenance-unavailable',
    kind: 'provenance_unconfirmed',
    code: 'mount_diff_provenance_unconfirmed',
    title: 'Mount file diff provenance could not be confirmed',
    message: `${message}; no fallback to single-repository file diff was performed. The file remains readable.`,
    detailCode,
  })
}

function renderMountDiffHtmlFallback(
  target: HTMLElement,
  status: number,
  contentType: string,
): void {
  renderMountDiffErrorState(target, {
    className: 'mount-diff-html-fallback',
    kind: 'html_fallback',
    code: 'mount_diff_html_fallback',
    title: 'Mount file diff unavailable (HTML/SPA fallback)',
    message: `HTTP ${status} returned HTML/non-JSON (${contentType || 'no JSON content-type'}) instead of a typed mount-diff response (unregistered route or static SPA fallback); no fallback to single-repository file diff was performed. The file remains readable.`,
    status,
  })
}

function renderMountDiffTypedError(
  target: HTMLElement,
  status: number,
  code: string,
  message: string,
): void {
  const titles: Record<string, string> = {
    snapshot_mismatch: 'Mount file diff snapshot mismatch',
    mount_file_authorization_unavailable: 'Mount file diff authorization unavailable',
    mount_file_provenance_unavailable: 'Mount file diff provenance unavailable',
    mount_file_uncaptured: 'Mount file diff path not captured',
    not_found: 'Mount file diff path unavailable',
    snapshot_revision_unavailable: 'Mount file diff revision unavailable',
    file_diff_repository_identity_mismatch: 'Mount file diff repository identity mismatch',
    file_diff_unsupported_change: 'Mount file diff unsupported change',
    file_diff_non_text_blob: 'Mount file diff non-text blob',
    file_diff_input_too_large: 'Mount file diff input too large',
    history_repository_unavailable: 'Mount file diff repository unavailable',
    history_repository_unsupported: 'Mount file diff repository unsupported',
    history_object_missing: 'Mount file diff object missing',
    history_git_unsupported: 'Mount file diff Git unsupported',
    bad_request: 'Invalid mount diff request',
    internal: 'Mount file diff internal error',
    busy: 'Mount file diff busy',
    network_error: 'Mount file diff request failed',
  }
  const title =
    titles[code] ??
    (status >= 500 ? 'Mount file diff failed' : 'Mount file diff typed error')
  const detail = status > 0 ? `HTTP ${status}: ${message}` : message
  const className =
    code === 'snapshot_mismatch'
      ? 'mount-diff-typed-error mount-diff-snapshot-mismatch'
      : code === 'busy'
        ? 'mount-diff-typed-error mount-diff-busy'
        : 'mount-diff-typed-error'
  renderMountDiffErrorState(target, {
    className,
    kind: status > 0 ? 'typed_error' : 'request_failed',
    code,
    title,
    message: `${detail}; no fallback to ${code === 'snapshot_mismatch' ? 'the current snapshot or ' : ''}single-repository file diff was performed. The file remains readable.`,
    ...(status > 0 ? { status } : {}),
  })
}

function mountDiffStateIsCurrent(state: MountDiffPanelState): boolean {
  return (
    mountDiffPanel === state &&
    state.token === mountDiffToken &&
    state.epoch === viewEpoch &&
    state.detail === detailEpoch &&
    currentPath === state.path &&
    snapshotId === state.snapshot &&
    currentFilePin === state.snapshot &&
    mountFileDiffCapability === true &&
    mountFileDiffPair?.oldSnapshotId === state.oldPin &&
    mountFileDiffPair?.newSnapshotId === state.newPin &&
    state.panel.isConnected
  )
}

function renderMountDiffHunk(hunk: MountDiffHunk): HTMLElement {
  const box = el('div', 'mount-diff-hunk')
  box.dataset.oldStart = String(hunk.old_start)
  box.dataset.oldLines = String(hunk.old_lines)
  box.dataset.newStart = String(hunk.new_start)
  box.dataset.newLines = String(hunk.new_lines)
  box.appendChild(el('div', 'mount-diff-hunk-header', hunk.header))
  const lines = el('div', 'mount-diff-lines')
  const markers: Record<MountDiffLineKind, string> = {
    context: ' ',
    deletion: '-',
    addition: '+',
    no_newline: '\\',
  }
  for (const line of hunk.lines) {
    const row = el('div', `mount-diff-line mount-diff-line-${line.kind}`)
    row.dataset.kind = line.kind
    if (line.old_line !== null) row.dataset.oldLine = String(line.old_line)
    if (line.new_line !== null) row.dataset.newLine = String(line.new_line)
    row.appendChild(
      el('span', 'mount-diff-line-old', line.old_line === null ? '' : String(line.old_line)),
    )
    row.appendChild(
      el('span', 'mount-diff-line-new', line.new_line === null ? '' : String(line.new_line)),
    )
    row.appendChild(el('span', 'mount-diff-line-marker', markers[line.kind]))
    row.appendChild(el('span', 'mount-diff-line-text', line.text))
    lines.appendChild(row)
  }
  box.appendChild(lines)
  return box
}

function renderMountDiff(panel: HTMLElement, res: MountDiffResponse): void {
  const body = el('div', 'mount-diff-body')
  body.dataset.oldSnapshotId = res.old_snapshot_id
  body.dataset.newSnapshotId = res.new_snapshot_id
  body.dataset.mount = res.mount
  body.dataset.projectName = res.project_name
  body.dataset.oldRecordedCommit = res.old_recorded_commit
  body.dataset.newRecordedCommit = res.new_recorded_commit
  body.dataset.workspacePath = res.workspace_path
  body.dataset.repoRelativePath = res.repo_relative_path
  body.dataset.path = res.path
  body.dataset.oldCommit = res.old_commit
  body.dataset.newCommit = res.new_commit
  body.dataset.oldBlob = res.old_blob
  body.dataset.newBlob = res.new_blob
  body.dataset.sameBlob = String(res.same_blob)
  body.dataset.contextLines = String(res.context_lines)
  body.dataset.maxOutputBytes = String(res.max_output_bytes)
  body.dataset.maxLines = String(res.max_lines)
  body.dataset.timeoutMs = String(res.timeout_ms)
  body.dataset.outputBytes = String(res.output_bytes)
  body.dataset.lineCount = String(res.line_count)
  body.dataset.complete = String(res.complete)
  body.dataset.truncated = String(res.truncated)
  body.dataset.shallow = String(res.shallow)
  body.dataset.incompleteReasons = res.incomplete_reasons.join(',')
  panel.dataset.path = res.workspace_path
  panel.dataset.snapshotId = res.new_snapshot_id
  panel.dataset.oldSnapshotId = res.old_snapshot_id
  panel.dataset.newSnapshotId = res.new_snapshot_id
  panel.dataset.mount = res.mount
  panel.dataset.projectName = res.project_name
  panel.dataset.workspacePath = res.workspace_path
  panel.dataset.repoRelativePath = res.repo_relative_path
  panel.dataset.oldRecordedCommit = res.old_recorded_commit
  panel.dataset.newRecordedCommit = res.new_recorded_commit
  panel.dataset.oldCommit = res.old_commit
  panel.dataset.newCommit = res.new_commit
  panel.dataset.oldBlob = res.old_blob
  panel.dataset.newBlob = res.new_blob
  panel.dataset.sameBlob = String(res.same_blob)
  panel.dataset.complete = String(res.complete)
  panel.dataset.truncated = String(res.truncated)
  panel.dataset.shallow = String(res.shallow)
  panel.dataset.outputBytes = String(res.output_bytes)
  panel.dataset.lineCount = String(res.line_count)
  panel.dataset.incompleteReasons = res.incomplete_reasons.join(',')
  body.appendChild(
    el(
      'div',
      'file-diff-direction mount-diff-direction',
      `old snapshot ${res.old_snapshot_id} (${res.old_commit}) → new snapshot ${res.new_snapshot_id} (${res.new_commit})`,
    ),
  )
  body.appendChild(el('div', 'mount-diff-mount', `Mount: ${res.mount}`))
  body.appendChild(el('div', 'mount-diff-project', `Project: ${res.project_name}`))
  body.appendChild(
    el('div', 'mount-diff-workspace-path', `Workspace path: ${res.workspace_path}`),
  )
  body.appendChild(
    el('div', 'mount-diff-repo-relative-path', `Repo-relative path: ${res.repo_relative_path}`),
  )
  body.appendChild(
    el(
      'div',
      'mount-diff-recorded-commit',
      `Recorded commits: old ${res.old_recorded_commit} → new ${res.new_recorded_commit}`,
    ),
  )
  body.appendChild(
    el(
      'div',
      'file-diff-meta mount-diff-meta',
      `same_blob ${res.same_blob} · output_bytes ${res.output_bytes} / ${res.max_output_bytes} · lines ${res.line_count} / ${res.max_lines} · context ${res.context_lines} · timeout ${res.timeout_ms}ms`,
    ),
  )
  const incomplete =
    !res.complete ||
    res.truncated ||
    res.shallow ||
    res.incomplete_reasons.length > 0
  if (incomplete) {
    const partial = el(
      'div',
      'file-history-partial mount-diff-partial',
      `Incomplete mount diff · complete=${res.complete} truncated=${res.truncated} shallow=${res.shallow} · output_bytes=${res.output_bytes}/${res.max_output_bytes} · line_count=${res.line_count}/${res.max_lines}`,
    )
    partial.dataset.complete = String(res.complete)
    partial.dataset.truncated = String(res.truncated)
    partial.dataset.shallow = String(res.shallow)
    partial.dataset.incompleteReasons = res.incomplete_reasons.join(',')
    const reasonsEl = el('div', 'mount-diff-partial-reasons')
    for (const reason of res.incomplete_reasons) {
      const label = el('span', `mount-diff-partial-reason mount-diff-partial-${reason}`, reason)
      reasonsEl.appendChild(label)
    }
    partial.appendChild(reasonsEl)
    if (res.incomplete_reasons.includes('shallow_repository')) {
      partial.appendChild(
        el('div', 'mount-diff-partial-shallow', 'Shallow repository: history depth is explicitly incomplete.'),
      )
    }
    const capReasons = res.incomplete_reasons.filter((reason) =>
      reason === 'output_byte_limit_reached' ||
      reason === 'line_limit_reached' ||
      reason === 'timeout_reached',
    )
    if (capReasons.length > 0) {
      partial.appendChild(
        el('div', 'mount-diff-partial-cap', `Cap reached: ${capReasons.join(', ')}`),
      )
    }
    const otherReasons = res.incomplete_reasons.filter((reason) =>
      ![
        'output_byte_limit_reached',
        'line_limit_reached',
        'timeout_reached',
        'shallow_repository',
      ].includes(reason),
    )
    if (otherReasons.length > 0) {
      partial.appendChild(
        el('div', 'mount-diff-partial-other', `Other incomplete reasons: ${otherReasons.join(', ')}`),
      )
    }
    body.appendChild(partial)
  } else {
    body.appendChild(
      el(
        'div',
        'file-history-complete mount-diff-complete',
        `Complete mount diff · output_bytes=${res.output_bytes}/${res.max_output_bytes} · line_count=${res.line_count}/${res.max_lines}`,
      ),
    )
  }
  if (res.same_blob) {
    const same = el(
      'div',
      'mount-diff-same-blob',
      'Same blob: old and new commits contain the same file content; no textual hunks.',
    )
    same.dataset.sameBlob = 'true'
    body.appendChild(same)
  } else if (res.hunks.length === 0) {
    const emptyClass = incomplete
      ? 'mount-diff-empty-partial'
      : 'mount-diff-empty'
    body.appendChild(
      el(
        'div',
        emptyClass,
        incomplete
          ? 'No complete hunks were returned before the bounded cutoff; this is not a complete diff.'
          : 'No hunks were returned for this path.',
      ),
    )
  } else {
    const hunks = el('div', 'mount-diff-hunks')
    for (const hunk of res.hunks) hunks.appendChild(renderMountDiffHunk(hunk))
    body.appendChild(hunks)
  }
  body.appendChild(el('div', 'mount-diff-note', res.diff_note))
  panel.appendChild(body)
}

async function openMountFileDiff() {
  const path = currentPath
  const snapshot = snapshotId
  const filePin = currentFilePin
  if (!path || !snapshot) return
  const epoch = viewEpoch
  const detail = detailEpoch
  if (
    mountDiffPanel &&
    mountDiffPanel.path === path &&
    mountDiffPanel.snapshot === snapshot &&
    mountDiffPanel.epoch === epoch &&
    mountDiffPanel.detail === detail &&
    mountDiffPanel.panel.isConnected
  ) {
    return
  }
  invalidateRelationshipsPanel()
  invalidateRefPreviewPanel()
  dismissFileHistoryPanel()
  dismissFileBlamePanel()
  dismissFileDiffPanel()
  dismissMountFileBlamePanel()
  cancelFileHistoryVersionVerification()
  const token = ++mountDiffToken
  const pair = mountFileDiffPair
  const panel = el('div', 'file-history-panel mount-diff-panel')
  panel.dataset.path = path
  panel.dataset.snapshotId = snapshot
  panel.setAttribute('role', 'region')
  panel.setAttribute('aria-label', 'Mount file diff')
  const close = () => {
    if (mountDiffPanel?.token !== token) return
    mountDiffToken += 1
    mountDiffPanel = null
    clearXref()
  }
  const head = el('div', 'file-history-head mount-diff-head')
  head.appendChild(
    el('div', 'file-history-title mount-diff-title', 'Mount file diff'),
  )
  const closeButton = el(
    'button',
    'file-history-close mount-diff-close',
    'Close',
  )
  closeButton.type = 'button'
  closeButton.setAttribute('aria-label', 'Close mount file diff panel')
  closeButton.onclick = close
  head.appendChild(closeButton)
  panel.appendChild(head)
  panel.appendChild(
    el(
      'div',
      'file-history-meta mount-diff-panel-meta',
      `Pinned snapshot ${snapshot} · workspace path ${path}`,
    ),
  )
  const loading = el(
    'div',
    'loading file-history-loading mount-diff-loading',
    'Loading mount file diff…',
  )
  panel.appendChild(loading)
  xrefEl.replaceChildren(panel)
  xrefEl.scrollTop = 0

  const state: MountDiffPanelState = {
    token,
    path,
    snapshot,
    oldPin: pair?.oldSnapshotId ?? '',
    newPin: pair?.newSnapshotId ?? '',
    epoch,
    detail,
    panel,
    mount: '',
    projectName: '',
    recordedCommit: '',
    workspacePath: path,
    repoRelativePath: '',
  }
  mountDiffPanel = state
  const isCurrent = () => mountDiffStateIsCurrent(state)

  if (
    mountFileDiffCapability !== true ||
    !pair ||
    pair.newSnapshotId !== snapshot ||
    filePin !== snapshot ||
    mountBlameLiteralPathIssue(path) !== null
  ) {
    loading.remove()
    const issue =
      mountFileDiffCapabilityIssue ??
      (!pair || pair.newSnapshotId !== snapshot || filePin !== snapshot
        ? 'mount_file_diff_pair_or_file_pin_unverified'
        : 'invalid_workspace_path')
    renderMountDiffErrorState(panel, {
      className: 'mount-diff-not-configured',
      kind: 'authorization_not_configured',
      code: 'mount_file_diff_not_configured',
      title: 'Mount file diff unavailable',
      message: `the fixed mount_file_diff capability/pair does not match this verified file view (${issue}); no request was sent and the file remains readable.`,
    })
    return
  }
  state.oldPin = pair.oldSnapshotId
  state.newPin = pair.newSnapshotId
  panel.dataset.oldSnapshotId = pair.oldSnapshotId
  panel.dataset.newSnapshotId = pair.newSnapshotId
  try {
    const catalog = await ensureWorkspaceMountCatalog(snapshot)
    if (!isCurrent()) return
    if (catalog.status !== 'available' || catalog.kind !== 'mounted') {
      loading.remove()
      if (catalog.kind === 'single-repo') {
        renderMountDiffProvenanceUnavailable(
          panel,
          'the verified workspace catalog has no captured mounts (single-repository/legacy workspace); mount ownership cannot be confirmed',
          'workspace_not_mounted',
        )
      } else {
        renderMountDiffProvenanceUnavailable(
          panel,
          `the fixed snapshot workspace mount catalog could not be verified (${catalog.reason})`,
          'workspace_catalog_unverified',
        )
      }
      return
    }
    const ambiguousMounts = mountCatalogAmbiguousOwnership(catalog.mounts)
    if (ambiguousMounts) {
      loading.remove()
      renderMountDiffProvenanceUnavailable(
        panel,
        `the verified workspace catalog contains duplicate/nested/overlapping mounts ${JSON.stringify(ambiguousMounts.left)} and ${JSON.stringify(ambiguousMounts.right)}; mount ownership is ambiguous and no diff request was sent`,
        'ambiguous_mount_ownership',
      )
      return
    }
    const ownerOption = mountHistoryOwnerForPath(path, catalog.mounts)
    if (!ownerOption) {
      loading.remove()
      renderMountDiffProvenanceUnavailable(
        panel,
        `workspace path ${JSON.stringify(path)} is not owned by any captured mount in the verified catalog (exact longest segment-boundary ownership)`,
        'no_mount_owner',
      )
      return
    }
    const owner = catalog.repositories.find(
      (entry) => entry.mount === ownerOption.mount,
    )
    if (!owner || !owner.name) {
      loading.remove()
      renderMountDiffProvenanceUnavailable(
        panel,
        `the verified catalog has no project identity for mount ${ownerOption.mount}`,
        'mount_project_unconfirmed',
      )
      return
    }
    let projectIssue: string | null = null
    try {
      mountDiffCheckProjectName(owner.name)
    } catch (error) {
      projectIssue =
        error instanceof Error ? error.message : String(error)
    }
    if (projectIssue) {
      loading.remove()
      renderMountDiffProvenanceUnavailable(
        panel,
        `the verified catalog project identity for mount ${ownerOption.mount} is invalid (${projectIssue})`,
        'mount_project_unconfirmed',
      )
      return
    }
    const recordedCommit = verifiedCleanMountCatalogRepositoryCommit(owner)
    if (!recordedCommit) {
      loading.remove()
      renderMountDiffProvenanceUnavailable(
        panel,
        `captured mount ${ownerOption.mount} has no verified clean recorded commit with consistent captured provenance in the catalog (revision_status=${owner.revisionStatus ?? 'unknown'}, revision=${owner.revision ?? 'unknown'})`,
        'catalog_commit_unconfirmed',
      )
      return
    }
    const repoRelative = path.slice(ownerOption.mount.length + 1)
    if (!repoRelative || mountBlameLiteralPathIssue(repoRelative) !== null) {
      loading.remove()
      renderMountDiffProvenanceUnavailable(
        panel,
        `workspace path ${JSON.stringify(path)} does not contain a normalized repo-relative file path under mount ${ownerOption.mount}`,
        'path_not_file_under_mount',
      )
      return
    }
    state.mount = ownerOption.mount
    state.projectName = owner.name
    state.recordedCommit = recordedCommit
    state.workspacePath = path
    state.repoRelativePath = repoRelative
    if (!isCurrent()) return
    const expected: MountDiffExpected = {
      snapshot,
      oldSnapshotId: pair.oldSnapshotId,
      newSnapshotId: pair.newSnapshotId,
      mount: ownerOption.mount,
      projectName: owner.name,
      recordedCommit,
      workspacePath: path,
      repoRelativePath: repoRelative,
    }
    const url =
      `/api/v1/file/mount-diff?old_snapshot_id=${qs(pair.oldSnapshotId)}` +
      `&new_snapshot_id=${qs(pair.newSnapshotId)}&path=${qs(path)}`
    let fetched: MountHistoryFetchResult
    try {
      fetched = await fetchMountDiffResponse(url)
    } catch (error) {
      if (!isCurrent()) return
      loading.remove()
      const message = error instanceof Error ? error.message : String(error)
      renderMountDiffTypedError(panel, 0, 'network_error', message)
      return
    }
    if (!isCurrent()) return
    loading.remove()
    if (fetched.htmlLike) {
      renderMountDiffHtmlFallback(panel, fetched.status, fetched.contentType)
      return
    }
    if (!fetched.jsonParsed) {
      if (fetched.status >= 200 && fetched.status < 300) {
        renderMountDiffProvenanceUnavailable(
          panel,
          `the HTTP ${fetched.status} mount-diff response was not valid JSON (${fetched.parseError ?? 'non-object body'})`,
          'malformed_success',
        )
      } else {
        renderMountDiffHtmlFallback(panel, fetched.status, fetched.contentType)
      }
      return
    }
    if (fetched.status < 200 || fetched.status >= 300) {
      const errorBody = fetched.body as Record<string, unknown>
      const code =
        typeof errorBody.code === 'string' && errorBody.code.length > 0
          ? errorBody.code
          : `http_${fetched.status}`
      const message =
        typeof errorBody.error === 'string' && errorBody.error.length > 0
          ? errorBody.error
          : `HTTP ${fetched.status}`
      renderMountDiffTypedError(panel, fetched.status, code, message)
      return
    }
    try {
      const res = validateMountFileDiffResponse(fetched.body, expected)
      if (!isCurrent()) return
      renderMountDiff(panel, res)
    } catch (error) {
      if (!isCurrent()) return
      if (error instanceof MountDiffValidationError) {
        renderMountDiffProvenanceUnavailable(
          panel,
          `the mount-diff response was rejected (${error.message})`,
          error.detailCode,
        )
      } else {
        renderMountDiffProvenanceUnavailable(
          panel,
          `the mount-diff response could not be validated (${String(error)})`,
          'validation_failed',
        )
      }
    }
  } catch (error) {
    if (!isCurrent()) return
    loading.remove()
    renderMountDiffProvenanceUnavailable(
      panel,
      `mount diff could not be verified (${String(error)})`,
      'provenance_failed',
    )
  }
}

async function openFileDiff() {
  dismissFileHistoryPanel()
  dismissFileBlamePanel()
  dismissMountFileBlamePanel()
  dismissMountFileDiffPanel()
  invalidateRelationshipsPanel()
  invalidateRefPreviewPanel()
  const path = currentPath
  const snapshot = snapshotId
  const pair = fileDiffPair
  const epoch = viewEpoch
  const detail = detailEpoch
  const token = ++fileDiffToken
  const panel = el('div', 'file-diff-panel')
  panel.setAttribute('role', 'region')
  panel.setAttribute('aria-label', 'File diff')
  panel.dataset.path = path ?? ''
  panel.dataset.snapshotId = snapshot ?? ''
  if (pair) {
    panel.dataset.oldSnapshotId = pair.oldSnapshotId
    panel.dataset.newSnapshotId = pair.newSnapshotId
  }
  fileDiffPanel = {
    token,
    path: path ?? '',
    snapshot: snapshot ?? '',
    oldPin: pair?.oldSnapshotId ?? '',
    newPin: pair?.newSnapshotId ?? '',
    epoch,
    detail,
  }
  const close = () => {
    if (fileDiffPanel?.token !== token) return
    fileDiffToken += 1
    fileDiffPanel = null
    clearXref()
  }
  const showPanel = () => {
    xrefEl.replaceChildren(panel)
    xrefEl.scrollTop = 0
  }
  if (!path || !snapshot) {
    panel.appendChild(diffPanelHeader(close))
    renderFileDiffUnavailable(
      panel,
      'diff_invalid_context',
      'no pinned snapshot or rendered path is available for diff; no request was sent.',
      'File diff unavailable',
    )
    showPanel()
    return
  }
  if (fileDiffCapability !== true || !pair) {
    panel.appendChild(diffPanelHeader(close))
    renderFileDiffUnavailable(
      panel,
      'diff_capability_unavailable',
      'this server does not advertise a fixed file_diff snapshot pair; no request was sent and the file remains readable.',
      'File diff unavailable',
    )
    showPanel()
    return
  }
  if (snapshot !== pair.newSnapshotId) {
    panel.appendChild(diffPanelHeader(close))
    renderFileDiffUnavailable(
      panel,
      'diff_snapshot_not_pair_new',
      `loaded snapshot ${snapshot} is not the configured diff pair new snapshot ${pair.newSnapshotId}; no request was sent.`,
      'File diff unavailable',
    )
    showPanel()
    return
  }
  const oldPin = pair.oldSnapshotId
  const newPin = pair.newSnapshotId
  fileDiffPanel = {
    token,
    path,
    snapshot,
    oldPin,
    newPin,
    epoch,
    detail,
  }
  panel.dataset.oldSnapshotId = oldPin
  panel.dataset.newSnapshotId = newPin
  panel.appendChild(diffPanelHeader(close))
  panel.appendChild(
    el(
      'div',
      'file-diff-meta',
      `old snapshot ${oldPin} → new snapshot ${newPin} · path ${path} · fixed server budget`,
    ),
  )
  const loading = el('div', 'loading file-diff-loading', 'Loading file diff…')
  panel.appendChild(loading)
  showPanel()
  const isCurrent = () =>
    fileDiffPanel?.token === token &&
    token === fileDiffToken &&
    epoch === viewEpoch &&
    detail === detailEpoch &&
    currentPath === path &&
    snapshotId === snapshot &&
    fileDiffPair?.oldSnapshotId === oldPin &&
    fileDiffPair?.newSnapshotId === newPin &&
    panel.isConnected
  try {
    // requireSnapshot=false keeps the request to exactly these three query
    // parameters; the fixed pair supplies both pins and the response has no
    // single snapshot_id for api()'s default pin check.
    const res = await api<FileDiffResponse>(
      `/api/v1/file/diff?old_snapshot_id=${qs(oldPin)}&new_snapshot_id=${qs(newPin)}&path=${qs(path)}`,
      { requireSnapshot: false, path },
    )
    if (!isCurrent()) return
    if (
      res.old_snapshot_id !== oldPin ||
      res.new_snapshot_id !== newPin ||
      res.path !== path
    ) {
      throw new SnapshotError(
        'diff response does not match the rendered path/snapshot pair',
        409,
        'snapshot_mismatch',
      )
    }
    loading.remove()
    renderFileDiff(panel, res)
  } catch (e) {
    if (!isCurrent()) return
    loading.remove()
    renderFileDiffError(panel, e)
  }
}

function appendRelationshipsEntry(
  container: HTMLElement,
  symbolId: number,
  detail: number,
) {
  const entry = el('div', 'xref-relationships-entry')
  entry.dataset.symbolId = String(symbolId)
  if (relationshipsCapability !== true) {
    const unavailable = el(
      'div',
      'xref-relationships-unavailable',
      'Stored SCIP relationships are unavailable on this server: features.relationships is not advertised; no fallback was performed.',
    )
    unavailable.setAttribute('role', 'status')
    entry.appendChild(unavailable)
    container.appendChild(entry)
    return
  }
  entry.appendChild(
    el('div', 'xref-relationships-title', 'Stored SCIP relationships'),
  )
  entry.appendChild(
    el(
      'div',
      'xref-relationships-note',
      'Stored SCIP relationships are raw stored SCIP producer evidence; not inferred callers/callees.',
    ),
  )
  const controls = el('div', 'xref-relationships-controls')
  const label = el('label', 'xref-relationships-direction-label')
  label.appendChild(document.createTextNode('Direction '))
  const select = document.createElement('select')
  select.className = 'xref-relationships-direction'
  select.setAttribute('aria-label', 'Relationship direction')
  for (const direction of ['outgoing', 'incoming'] as const) {
    const option = document.createElement('option')
    option.value = direction
    option.textContent =
      direction === 'outgoing' ? 'Outgoing' : 'Incoming'
    option.selected = direction === 'outgoing'
    select.appendChild(option)
  }
  label.appendChild(select)
  controls.appendChild(label)
  const open = el(
    'button',
    'file-link xref-relationships-open',
    'Stored SCIP relationships',
  )
  open.type = 'button'
  open.dataset.symbolId = String(symbolId)
  open.title =
    'Show bounded one-hop stored SCIP producer relationship evidence at the pinned snapshot'
  open.setAttribute(
    'aria-label',
    `Stored SCIP relationships for symbol ${symbolId}`,
  )
  open.onclick = () => {
    if (
      detail !== detailEpoch ||
      currentPath === null ||
      !snapshotId ||
      relationshipsCapability !== true
    ) {
      return
    }
    const direction = select.value === 'incoming' ? 'incoming' : 'outgoing'
    void openRelationshipsPanel(symbolId, direction, open, detail)
  }
  controls.appendChild(open)
  entry.appendChild(controls)
  container.appendChild(entry)
}

function validateRelationshipsResponse(
  res: RelationshipsResponse,
  symbolId: number,
  snapshot: string,
  direction: 'incoming' | 'outgoing',
) {
  if (!res || typeof res !== 'object') {
    throw new Error('stored relationships response is not an object')
  }
  if (res.snapshot_id !== snapshot) {
    throw new SnapshotError(
      `stored relationships response snapshot_id ${String(res.snapshot_id)} does not match pinned snapshot ${snapshot}`,
      409,
      'snapshot_mismatch',
    )
  }
  if (res.symbol_id !== symbolId) {
    throw new Error(
      `stored relationships response symbol_id ${String(res.symbol_id)} does not match requested symbol ${symbolId}`,
    )
  }
  if (res.direction !== direction) {
    throw new Error(
      `stored relationships response direction ${String(res.direction)} does not match requested direction ${direction}`,
    )
  }
  if (
    res.origin !== null &&
    typeof res.origin !== 'string'
  ) {
    throw new Error('stored relationships response has invalid origin')
  }
  if (
    typeof res.limit !== 'number' ||
    !Number.isFinite(res.limit) ||
    res.limit < 1 ||
    typeof res.truncated !== 'boolean'
  ) {
    throw new Error(
      'stored relationships response has invalid limit/truncated fields',
    )
  }
  if (!Array.isArray(res.edges)) {
    throw new Error('stored relationships response has no edges array')
  }
  for (const edge of res.edges) {
    if (!edge || typeof edge !== 'object') {
      throw new Error('stored relationships response has an invalid edge')
    }
    const valid =
      typeof edge.relationship_id === 'number' &&
      Number.isFinite(edge.relationship_id) &&
      typeof edge.origin === 'string' &&
      typeof edge.source_symbol === 'string' &&
      typeof edge.target_symbol === 'string' &&
      typeof edge.source_symbol_id === 'number' &&
      Number.isFinite(edge.source_symbol_id) &&
      typeof edge.target_symbol_id === 'number' &&
      Number.isFinite(edge.target_symbol_id) &&
      (edge.source_file_id === null ||
        (typeof edge.source_file_id === 'number' &&
          Number.isFinite(edge.source_file_id))) &&
      (edge.source_file === null || typeof edge.source_file === 'string') &&
      typeof edge.is_reference === 'boolean' &&
      typeof edge.is_implementation === 'boolean' &&
      typeof edge.is_type_definition === 'boolean' &&
      typeof edge.is_definition === 'boolean'
    if (!valid) {
      throw new Error('stored relationships response has an invalid edge')
    }
  }
}

function renderRelationshipEdge(edge: RelationshipEdge): HTMLElement {
  const row = el('div', 'xref-relationships-edge')
  row.dataset.relationshipId = String(edge.relationship_id)
  row.dataset.origin = edge.origin
  row.dataset.sourceSymbolId = String(edge.source_symbol_id)
  row.dataset.targetSymbolId = String(edge.target_symbol_id)
  row.dataset.sourceFileId =
    edge.source_file_id === null ? '' : String(edge.source_file_id)
  row.dataset.sourceFile = edge.source_file ?? ''
  row.dataset.isReference = String(edge.is_reference)
  row.dataset.isImplementation = String(edge.is_implementation)
  row.dataset.isTypeDefinition = String(edge.is_type_definition)
  row.dataset.isDefinition = String(edge.is_definition)
  const main = el('div', 'xref-relationships-edge-main')
  main.appendChild(
    el('span', 'xref-relationships-origin', `origin ${edge.origin}`),
  )
  main.appendChild(
    el('span', 'xref-relationships-source', edge.source_symbol),
  )
  main.appendChild(el('span', 'xref-relationships-arrow', '→'))
  main.appendChild(
    el('span', 'xref-relationships-target', edge.target_symbol),
  )
  row.appendChild(main)
  row.appendChild(
    el(
      'div',
      'xref-relationships-edge-meta',
      `relationship_id: ${edge.relationship_id} · source_file: ${edge.source_file === null ? 'null' : edge.source_file} · source_file_id: ${edge.source_file_id === null ? 'null' : edge.source_file_id} · source_symbol_id: ${edge.source_symbol_id} · target_symbol_id: ${edge.target_symbol_id}`,
    ),
  )
  const flags = el('div', 'xref-relationships-flags')
  for (const [name, value] of [
    ['is_reference', edge.is_reference],
    ['is_implementation', edge.is_implementation],
    ['is_type_definition', edge.is_type_definition],
    ['is_definition', edge.is_definition],
  ] as const) {
    const flag = el(
      'span',
      'xref-relationships-flag',
      `${name}: ${String(value)}`,
    )
    flag.dataset.flag = name
    flag.dataset.value = String(value)
    flags.appendChild(flag)
  }
  row.appendChild(flags)
  return row
}

function renderRelationshipsResult(
  panel: HTMLElement,
  res: RelationshipsResponse,
) {
  const body = el('div', 'xref-relationships-result')
  body.dataset.snapshotId = res.snapshot_id
  body.dataset.symbolId = String(res.symbol_id)
  body.dataset.direction = res.direction
  body.dataset.limit = String(res.limit)
  body.dataset.truncated = String(res.truncated)
  const meta = panel.querySelector<HTMLElement>('.xref-relationships-meta')
  if (meta) {
    meta.textContent =
      `Pinned snapshot ${res.snapshot_id} · symbol ${res.symbol_id} · direction ${res.direction} · limit ${res.limit}` +
      (res.origin === null ? ' · all origins' : ` · origin ${res.origin}`)
  }
  if (res.edges.length === 0 && !res.truncated) {
    const empty = el(
      'div',
      'xref-relationships-empty',
      'No stored SCIP relationships for this symbol and direction in the pinned snapshot.',
    )
    empty.setAttribute('role', 'status')
    body.appendChild(empty)
  } else {
    const list = el('div', 'xref-relationships-list')
    for (const edge of res.edges) {
      list.appendChild(renderRelationshipEdge(edge))
    }
    body.appendChild(list)
    if (res.truncated) {
      const notice = el(
        'div',
        'xref-relationships-truncated',
        `Truncated: showing the first ${res.limit} stored relationship edges. More stored SCIP relationships exist; this view has no Load more, pagination and does not infer a total.`,
      )
      notice.setAttribute('role', 'status')
      body.appendChild(notice)
    }
  }
  panel.appendChild(body)
}

function renderRelationshipsError(
  panel: HTMLElement,
  error: unknown,
  state: RelationshipsPanelState,
) {
  let code = 'request_failed'
  let status: number | null = null
  let title = 'Stored SCIP relationships request failed'
  let message = String(error)
  let snapshotMismatch = false
  let notFound = false
  if (error instanceof SnapshotError) {
    code = error.code || 'snapshot_mismatch'
    status = error.status
    snapshotMismatch = code === 'snapshot_mismatch'
    title = snapshotMismatch
      ? 'Snapshot mismatch'
      : 'Stored SCIP relationships request rejected'
    message = error.message
    if (snapshotMismatch) {
      message = `${message}. No fallback to the current snapshot was performed (requested pin ${state.snapshot}).`
    }
  } else if (error instanceof ApiError) {
    code = error.code || `http_${error.status}`
    status = error.status
    notFound = error.status === 404 && code === 'not_found'
    title = notFound
      ? 'Unknown symbol handle'
      : error.status >= 500
        ? 'Stored SCIP relationships request failed'
        : 'Stored SCIP relationships request rejected'
    message = `HTTP ${error.status}: ${error.message}`
  }
  const body = el('div', 'xref-relationships-result')
  const classes = ['xref-relationships-error']
  if (snapshotMismatch) classes.push('xref-relationships-snapshot-mismatch')
  if (notFound) classes.push('xref-relationships-not-found')
  const box = el(
    'div',
    classes.join(' '),
    `${title} (${code}): ${message}`,
  )
  box.dataset.errorCode = code
  if (status !== null) box.dataset.httpStatus = String(status)
  box.setAttribute('role', 'alert')
  body.appendChild(box)
  const retry = el('button', 'file-link xref-relationships-retry', 'Retry')
  retry.type = 'button'
  retry.setAttribute('aria-label', 'Retry stored SCIP relationships with the same pin, symbol and direction')
  retry.onclick = () => {
    if (
      relationshipsPanel?.token !== state.token ||
      relationshipsPanel.panel !== state.panel ||
      !state.panel.isConnected ||
      relationshipsCapability !== true ||
      state.detail !== detailEpoch ||
      state.epoch !== viewEpoch ||
      snapshotId !== state.snapshot ||
      currentPath !== state.path
    ) {
      return
    }
    void requestRelationshipsPanel(state)
  }
  body.appendChild(retry)
  panel.appendChild(body)
}

async function requestRelationshipsPanel(state: RelationshipsPanelState) {
  const { token, panel, symbolId, snapshot, direction, epoch, detail, path } =
    state
  const isCurrent = () =>
    relationshipsToken === token &&
    relationshipsPanel?.token === token &&
    relationshipsPanel.panel === panel &&
    epoch === viewEpoch &&
    detail === detailEpoch &&
    snapshotId === snapshot &&
    currentPath === path &&
    panel.isConnected
  panel.querySelector('.xref-relationships-result')?.remove()
  const oldLoading = panel.querySelector('.xref-relationships-loading')
  if (oldLoading) oldLoading.remove()
  const loading = el(
    'div',
    'loading xref-relationships-loading',
    'Loading stored SCIP relationships…',
  )
  panel.appendChild(loading)
  try {
    const url =
      `/api/v1/relationships?snapshot_id=${qs(snapshot)}` +
      `&symbol_id=${String(symbolId)}&direction=${qs(direction)}`
    const res = await api<RelationshipsResponse>(url, {
      requireSnapshot: false,
    })
    if (!isCurrent()) {
      clearStaleRelationshipsRequest(state)
      return
    }
    validateRelationshipsResponse(res, symbolId, snapshot, direction)
    loading.remove()
    renderRelationshipsResult(panel, res)
  } catch (e) {
    if (!isCurrent()) {
      clearStaleRelationshipsRequest(state)
      return
    }
    loading.remove()
    renderRelationshipsError(panel, e, state)
  }
}

async function openRelationshipsPanel(
  symbolId: number,
  direction: 'incoming' | 'outgoing',
  entryButton: HTMLButtonElement,
  detail: number,
) {
  if (
    relationshipsCapability !== true ||
    !snapshotId ||
    currentPath === null ||
    detail !== detailEpoch
  ) {
    return
  }
  invalidateRefPreviewPanel()
  invalidateRelationshipNeighborhoodPanel()
  const snapshot = snapshotId
  const path = currentPath
  const epoch = viewEpoch
  const token = ++relationshipsToken
  xrefEl.querySelector('.xref-relationships-panel')?.remove()
  const panel = el('div', 'xref-relationships-panel')
  panel.dataset.symbolId = String(symbolId)
  panel.dataset.snapshotId = snapshot
  panel.dataset.direction = direction
  panel.setAttribute('role', 'region')
  panel.setAttribute('aria-label', 'Stored SCIP relationships')
  const state: RelationshipsPanelState = {
    token,
    symbolId,
    snapshot,
    direction,
    epoch,
    detail,
    path,
    entry: entryButton,
    panel,
  }
  relationshipsPanel = state
  const head = el('div', 'xref-relationships-head')
  head.appendChild(
    el(
      'div',
      'xref-relationships-title',
      `Stored SCIP relationships · ${direction}`,
    ),
  )
  const closeButton = el('button', 'xref-relationships-close', 'Close')
  closeButton.type = 'button'
  closeButton.setAttribute(
    'aria-label',
    'Close stored SCIP relationships panel',
  )
  closeButton.onclick = () => {
    if (relationshipsPanel?.token !== token) return
    relationshipsToken += 1
    relationshipsPanel = null
    panel.remove()
    if (epoch === viewEpoch && entryButton.isConnected) entryButton.focus()
  }
  head.appendChild(closeButton)
  panel.appendChild(head)
  panel.appendChild(
    el(
      'div',
      'xref-relationships-note',
      'Stored SCIP relationships are raw stored SCIP producer evidence; not inferred callers/callees.',
    ),
  )
  panel.appendChild(
    el(
      'div',
      'xref-relationships-meta',
      `Pinned snapshot ${snapshot} · symbol ${symbolId} · direction ${direction}`,
    ),
  )
  xrefEl.appendChild(panel)
  await requestRelationshipsPanel(state)
}

// ---------------------------------------------------------------------------
// #297 Bounded raw SCIP relationship neighborhood (independent from #129)
// ---------------------------------------------------------------------------

let relationshipNeighborhoodOriginListSeq = 0

class RelationshipNeighborhoodRequestError extends Error {
  readonly status: number
  readonly code: string
  readonly retryable: boolean
  readonly kind: 'http' | 'network' | 'non_json' | 'response_mismatch'

  constructor(
    status: number,
    code: string,
    message: string,
    retryable: boolean,
    kind: 'http' | 'network' | 'non_json' | 'response_mismatch',
  ) {
    super(message)
    this.name = 'RelationshipNeighborhoodRequestError'
    this.status = status
    this.code = code
    this.retryable = retryable
    this.kind = kind
  }
}

function buildRelationshipNeighborhoodEntry(
  symbolId: number,
  detail: number,
): HTMLElement {
  const entry = el('div', 'xref-neighborhood-entry')
  entry.dataset.symbolId = String(symbolId)
  if (relationshipNeighborhoodCapability !== true) {
    const issue =
      relationshipNeighborhoodCapabilityIssue ?? 'capabilities_unavailable'
    const unavailable = el(
      'div',
      'xref-neighborhood-unavailable',
      `Bounded raw SCIP relationship neighborhood is unavailable on this server (${issue}): the independent features.relationship_neighborhood capability, endpoint and bounded limits were not all verified; no request was sent and no fallback to single-hop relationships or another origin was performed.`,
    )
    unavailable.dataset.capabilityIssue = issue
    unavailable.setAttribute('role', 'status')
    entry.appendChild(unavailable)
    return entry
  }
  entry.appendChild(
    el(
      'div',
      'xref-neighborhood-title',
      'Bounded raw SCIP relationship neighborhood',
    ),
  )
  entry.appendChild(
    el(
      'div',
      'xref-neighborhood-note',
      'Bounded raw stored SCIP producer evidence in one explicit origin; not a complete call graph and not inferred callers/callees/transitive edges. Nodes are shown in BFS discovery order and raw edges keep their stored source→target orientation.',
    ),
  )
  if (!Number.isSafeInteger(symbolId) || symbolId <= 0) {
    const invalid = el(
      'div',
      'xref-neighborhood-invalid-symbol',
      `Relationship neighborhood unavailable (invalid_symbol_id): the selected symbol id (${String(symbolId)}) is not an exactly representable positive JavaScript safe integer, so a strict positive i64 request cannot be formed. No request was sent, no rounded handle was substituted, and no snapshot/origin fallback was performed.`,
    )
    invalid.dataset.errorCode = 'invalid_symbol_id'
    invalid.setAttribute('role', 'alert')
    entry.appendChild(invalid)
    return entry
  }

  const knownOrigins = knownOriginsForSnapshot(snapshotId || '')
  const controls = el('div', 'xref-neighborhood-controls')
  const directionLabel = el('label', 'xref-neighborhood-direction-label')
  directionLabel.appendChild(
    document.createTextNode('Direction '),
  )
  const directionSelect = document.createElement('select')
  directionSelect.className = 'xref-neighborhood-direction'
  directionSelect.setAttribute('aria-label', 'Relationship neighborhood direction')
  for (const direction of ['outgoing', 'incoming'] as const) {
    const option = document.createElement('option')
    option.value = direction
    option.textContent = direction === 'outgoing' ? 'Outgoing' : 'Incoming'
    option.selected = direction === 'outgoing'
    directionSelect.appendChild(option)
  }
  directionLabel.appendChild(directionSelect)
  controls.appendChild(directionLabel)

  const depthLabel = el('label', 'xref-neighborhood-depth-label')
  depthLabel.appendChild(document.createTextNode('Depth '))
  const depthSelect = document.createElement('select')
  depthSelect.className = 'xref-neighborhood-depth'
  depthSelect.setAttribute('aria-label', 'Relationship neighborhood depth')
  for (const depth of [1, 2] as const) {
    const option = document.createElement('option')
    option.value = String(depth)
    option.textContent = `Depth ${depth}`
    option.selected = depth === RELATIONSHIP_NEIGHBORHOOD_DEFAULT_DEPTH
    depthSelect.appendChild(option)
  }
  depthLabel.appendChild(depthSelect)
  controls.appendChild(depthLabel)
  entry.appendChild(controls)

  const originLabel = el('label', 'xref-neighborhood-origin-label')
  originLabel.appendChild(document.createTextNode('Origin (raw, required) '))
  const originListId = `xref-neighborhood-origin-list-${++relationshipNeighborhoodOriginListSeq}`
  const originInput = document.createElement('input')
  originInput.type = 'text'
  originInput.className = 'xref-neighborhood-origin-input'
  originInput.setAttribute('aria-label', 'Explicit raw relationship neighborhood origin')
  originInput.placeholder = 'explicit origin (not all/default; raw)'
  originInput.autocomplete = 'off'
  originInput.spellcheck = false
  originInput.setAttribute('list', originListId)
  originInput.value = knownOrigins[0] ?? 'l1'
  originLabel.appendChild(originInput)
  const originList = document.createElement('datalist')
  originList.id = originListId
  originList.className = 'xref-neighborhood-origin-list'
  for (const origin of knownOrigins) {
    const option = document.createElement('option')
    option.value = origin
    option.textContent = origin === 'l1' ? 'l1 (baseline L1)' : origin
    originList.appendChild(option)
  }
  entry.appendChild(originLabel)
  entry.appendChild(originList)
  entry.appendChild(
    el(
      'div',
      'xref-neighborhood-origin-note',
      'Known origins come from the verified pinned snapshot stats coverage plus baseline l1; a different literal origin may be entered as raw text. The origin is sent once encoded without trimming, all-origin merging, or substitution; empty/NUL origins are rejected locally with zero requests.',
    ),
  )

  let inputError: HTMLElement | null = null
  const clearInputError = () => {
    if (inputError) {
      inputError.remove()
      inputError = null
    }
  }
  const showInputError = (code: string, message: string) => {
    clearInputError()
    inputError = el('div', 'xref-neighborhood-input-error', message)
    inputError.dataset.errorCode = code
    inputError.setAttribute('role', 'alert')
    entry.appendChild(inputError)
  }
  const invalidateOwnedPanelOnControlChange = () => {
    clearInputError()
    if (entry.isConnected && relationshipNeighborhoodPanel !== null) {
      invalidateRelationshipNeighborhoodPanel()
    }
  }
  directionSelect.addEventListener('change', invalidateOwnedPanelOnControlChange)
  depthSelect.addEventListener('change', invalidateOwnedPanelOnControlChange)
  originInput.addEventListener('input', invalidateOwnedPanelOnControlChange)
  originInput.addEventListener('change', invalidateOwnedPanelOnControlChange)

  const open = el(
    'button',
    'file-link xref-neighborhood-open',
    'Relationship neighborhood',
  )
  open.type = 'button'
  open.dataset.symbolId = String(symbolId)
  open.title =
    'Show a bounded raw stored SCIP relationship neighborhood in one explicit origin at the pinned snapshot'
  open.setAttribute(
    'aria-label',
    `Bounded raw SCIP relationship neighborhood for symbol ${symbolId}`,
  )
  open.onclick = () => {
    if (
      detail !== detailEpoch ||
      currentPath === null ||
      !snapshotId ||
      !entry.isConnected ||
      relationshipNeighborhoodCapability !== true
    ) {
      return
    }
    const direction: RelationshipNeighborhoodDirection =
      directionSelect.value === 'incoming' ? 'incoming' : 'outgoing'
    const depth: 1 | 2 = depthSelect.value === '2' ? 2 : 1
    const rawOrigin = originInput.value
    if (rawOrigin.length === 0) {
      if (relationshipNeighborhoodPanel !== null) {
        invalidateRelationshipNeighborhoodPanel()
      }
      showInputError(
        'invalid_origin',
        'Explicit origin is required and must be non-empty raw text; no all/default origin was substituted and no request was sent.',
      )
      return
    }
    if (rawOrigin.includes('\0')) {
      if (relationshipNeighborhoodPanel !== null) {
        invalidateRelationshipNeighborhoodPanel()
      }
      showInputError(
        'invalid_origin',
        'Explicit origin must be NUL-free raw text; no origin substitution was performed and no request was sent.',
      )
      return
    }
    clearInputError()
    void openRelationshipNeighborhoodPanel(
      symbolId,
      direction,
      rawOrigin,
      depth,
      open,
      detail,
    )
  }
  controls.appendChild(open)
  entry.appendChild(controls)
  return entry
}

function appendRelationshipNeighborhoodEntry(
  container: HTMLElement,
  symbolId: number,
  detail: number,
) {
  container.appendChild(buildRelationshipNeighborhoodEntry(symbolId, detail))
}

/** Capability rediscovery can change availability while an xref entry is still
 * visible (e.g. sidebar capability retry). Rebuild the entry in place so loss
 * renders explicit unavailable with no actionable button and recovery restores
 * explicit controls, without reviving any open panel or issuing requests. */
function syncRelationshipNeighborhoodEntryCapability() {
  for (const entry of Array.from(
    xrefEl.querySelectorAll<HTMLElement>('.xref-neighborhood-entry'),
  )) {
    if (!entry.isConnected || !entry.parentElement) continue
    const symbolId = Number(entry.dataset.symbolId)
    entry.replaceWith(buildRelationshipNeighborhoodEntry(symbolId, detailEpoch))
  }
}

function renderRelationshipNeighborhoodEdge(
  edge: RelationshipNeighborhoodEdge,
  response: RelationshipNeighborhoodResponse,
): HTMLElement {
  const row = el('div', 'xref-neighborhood-edge')
  row.dataset.relationshipId = String(edge.relationship_id)
  row.dataset.origin = edge.origin
  row.dataset.sourceSymbol = edge.source_symbol
  row.dataset.targetSymbol = edge.target_symbol
  row.dataset.sourceSymbolId = String(edge.source_symbol_id)
  row.dataset.targetSymbolId = String(edge.target_symbol_id)
  row.dataset.sourceFileId = String(edge.source_file_id)
  row.dataset.sourceFile = edge.source_file ?? ''
  row.dataset.isReference = String(edge.is_reference)
  row.dataset.isImplementation = String(edge.is_implementation)
  row.dataset.isTypeDefinition = String(edge.is_type_definition)
  row.dataset.isDefinition = String(edge.is_definition)
  row.dataset.rawDirection = 'source->target'
  row.dataset.queryDirection = response.direction
  const main = el('div', 'xref-neighborhood-edge-main')
  main.appendChild(
    el('span', 'xref-neighborhood-edge-origin', `origin ${edge.origin}`),
  )
  main.appendChild(
    el('span', 'xref-neighborhood-edge-source', edge.source_symbol),
  )
  main.appendChild(el('span', 'xref-neighborhood-edge-arrow', '→'))
  main.appendChild(
    el('span', 'xref-neighborhood-edge-target', edge.target_symbol),
  )
  row.appendChild(main)
  row.appendChild(
    el(
      'div',
      'xref-neighborhood-edge-orientation',
      `raw stored edge orientation: source → target (unchanged by ${response.direction} query)`,
    ),
  )
  row.appendChild(
    el(
      'div',
      'xref-neighborhood-edge-meta',
      `relationship_id: ${edge.relationship_id} · origin: ${edge.origin} · source_symbol_id: ${edge.source_symbol_id} · target_symbol_id: ${edge.target_symbol_id} · source_file_id: ${edge.source_file_id} · source_file: ${edge.source_file === null ? 'null' : edge.source_file}`,
    ),
  )
  const flags = el('div', 'xref-neighborhood-flags')
  for (const [name, value] of [
    ['is_reference', edge.is_reference],
    ['is_implementation', edge.is_implementation],
    ['is_type_definition', edge.is_type_definition],
    ['is_definition', edge.is_definition],
  ] as const) {
    const flag = el(
      'span',
      'xref-neighborhood-flag',
      `${name}: ${String(value)}`,
    )
    flag.dataset.flag = name
    flag.dataset.value = String(value)
    flags.appendChild(flag)
  }
  row.appendChild(flags)
  return row
}

function relationshipNeighborhoodPartialDetail(
  response: RelationshipNeighborhoodResponse,
): string {
  const partial = response.partial
  if (partial === null) return ''
  if (partial.reason === 'node_budget') {
    return `Node budget max_nodes=${response.max_nodes} reached before adding the next candidate node. Returned ${response.nodes.length} node(s) / ${response.edges.length} raw edge(s) are a bounded prefix; unreturned relationships are unknown and are not claimed absent.`
  }
  if (partial.reason === 'edge_budget') {
    return `Edge budget max_edges=${response.max_edges} reached after returning ${response.edges.length} raw edge(s), with one unevaluated lookahead row. Returned edges are a bounded prefix; unreturned relationships are unknown and are not claimed absent.`
  }
  return `Output byte budget max_output_bytes=${response.max_output_bytes} reached at ${response.output_bytes} core byte(s) before adding the next candidate edge. Returned data is a bounded prefix; unreturned relationships are unknown and are not claimed absent.`
}

function renderRelationshipNeighborhoodResult(
  panel: HTMLElement,
  response: RelationshipNeighborhoodResponse,
) {
  const meta = panel.querySelector<HTMLElement>('.xref-neighborhood-meta')
  if (meta) {
    meta.textContent =
      `Pinned snapshot ${response.snapshot_id} · root symbol ${response.root_symbol_id} · origin ${response.origin} · direction ${response.direction} · depth ${response.depth} · max_nodes ${response.max_nodes} · max_edges ${response.max_edges} · max_output_bytes ${response.max_output_bytes}`
  }
  const body = el('div', 'xref-neighborhood-result')
  body.dataset.state = 'success'
  body.dataset.snapshotId = response.snapshot_id
  body.dataset.rootSymbolId = String(response.root_symbol_id)
  body.dataset.origin = response.origin
  body.dataset.direction = response.direction
  body.dataset.depth = String(response.depth)
  body.dataset.maxNodes = String(response.max_nodes)
  body.dataset.maxEdges = String(response.max_edges)
  body.dataset.maxOutputBytes = String(response.max_output_bytes)
  body.dataset.outputBytes = String(response.output_bytes)
  body.dataset.nodeCount = String(response.nodes.length)
  body.dataset.edgeCount = String(response.edges.length)
  body.dataset.partial = response.partial === null ? 'false' : 'true'
  body.dataset.partialReason = response.partial?.reason ?? 'none'
  body.dataset.complete = response.partial === null ? 'true' : 'false'
  body.dataset.rootOnly = String(
    response.nodes.length === 1 &&
      response.nodes[0].symbol_id === response.root_symbol_id &&
      response.nodes[0].depth === 0 &&
      response.edges.length === 0,
  )

  body.appendChild(
    el(
      'div',
      'xref-neighborhood-summary',
      `Bounded raw SCIP relationship evidence · snapshot ${response.snapshot_id} · root ${response.root_symbol_id} at depth 0 · origin ${response.origin} · direction ${response.direction} · depth ${response.depth} · ${response.nodes.length} node(s) · ${response.edges.length} raw edge(s) · ${response.partial === null ? 'complete' : `partial (${response.partial.reason})`} · output_bytes ${response.output_bytes} / max_output_bytes ${response.max_output_bytes}`,
    ),
  )
  body.appendChild(
    el(
      'div',
      'xref-neighborhood-inference-note',
      'This is raw stored SCIP producer evidence only, not a complete call graph and not inferred callers/callees/transitive edges. No source location, span, source jump, or cross-origin merge is claimed or rendered.',
    ),
  )

  if (response.partial === null && response.edges.length === 0) {
    const empty = el(
      'div',
      'xref-neighborhood-empty',
      response.nodes.length === 1
        ? `Complete zero-edge result: no stored ${response.direction} SCIP relationships for root symbol ${response.root_symbol_id} in origin ${response.origin} (root-only node at depth 0, 0 raw edges). An unknown origin or an origin with no stored edges also returns this complete root-only result; it is not a budget partial and not an error.`
        : `Complete zero-edge result in origin ${response.origin}: no raw edges were returned (${response.nodes.length} node(s)). This is not a budget partial.`,
    )
    empty.dataset.state = 'complete_zero_edges'
    empty.setAttribute('role', 'status')
    body.appendChild(empty)
  }

  if (response.partial !== null) {
    const partial = el('section', 'xref-neighborhood-partial')
    partial.dataset.state = 'bounded_partial'
    partial.dataset.reason = response.partial.reason
    partial.dataset.expandedNodes = String(response.partial.expanded_nodes)
    partial.dataset.unexpandedNodes = String(response.partial.unexpanded_nodes)
    partial.setAttribute('role', 'status')
    partial.appendChild(
      el(
        'div',
        'xref-neighborhood-partial-title',
        `Bounded partial (${response.partial.reason}) — not a complete result`,
      ),
    )
    partial.appendChild(
      el(
        'div',
        'xref-neighborhood-partial-detail',
        relationshipNeighborhoodPartialDetail(response),
      ),
    )
    partial.appendChild(
      el(
        'div',
        'xref-neighborhood-partial-counters',
        `partial.expanded_nodes: ${response.partial.expanded_nodes} · partial.unexpanded_nodes: ${response.partial.unexpanded_nodes} · work.expanded_nodes: ${response.work.expanded_nodes} · work.unexpanded_nodes: ${response.work.unexpanded_nodes}`,
      ),
    )
    if (
      response.nodes.length === 1 &&
      response.edges.length === 0
    ) {
      const rootOnly = el(
        'div',
        'xref-neighborhood-root-only-partial',
        `Bounded root-only partial: only root symbol ${response.root_symbol_id} at depth 0 is returned and ${response.partial.reason} stopped expansion (0 raw edges returned). This is NOT a complete zero-edge result and is distinct from an unknown-origin complete root-only result.`,
      )
      rootOnly.dataset.reason = response.partial.reason
      partial.appendChild(rootOnly)
    }
    body.appendChild(partial)
  } else {
    const complete = el(
      'div',
      'xref-neighborhood-complete',
      response.edges.length === 0
        ? `Complete bounded search for the requested scope (origin ${response.origin}, direction ${response.direction}, depth ${response.depth}) with zero raw edges; still not a complete call graph.`
        : `Complete bounded search for the requested scope (origin ${response.origin}, direction ${response.direction}, depth ${response.depth}) with ${response.nodes.length} node(s) and ${response.edges.length} raw edge(s); still not a complete call graph.`,
    )
    complete.dataset.state = 'complete'
    complete.setAttribute('role', 'status')
    body.appendChild(complete)
  }

  const nodesSection = el('section', 'xref-neighborhood-nodes-section')
  nodesSection.appendChild(
    el(
      'div',
      'xref-neighborhood-nodes-heading',
      `Nodes (${response.nodes.length}) · BFS discovery order · root first at depth 0`,
    ),
  )
  const nodeList = el('ol', 'xref-neighborhood-nodes')
  response.nodes.forEach((node, index) => {
    const isRoot =
      index === 0 &&
      node.symbol_id === response.root_symbol_id &&
      node.depth === 0
    const row = el('li', 'xref-neighborhood-node')
    row.dataset.symbolId = String(node.symbol_id)
    row.dataset.depth = String(node.depth)
    row.dataset.root = String(isRoot)
    row.textContent = isRoot
      ? `root · symbol ${node.symbol_id} · depth ${node.depth}`
      : `symbol ${node.symbol_id} · depth ${node.depth}`
    nodeList.appendChild(row)
  })
  nodesSection.appendChild(nodeList)
  body.appendChild(nodesSection)

  const edgesSection = el('section', 'xref-neighborhood-edges-section')
  edgesSection.appendChild(
    el(
      'div',
      'xref-neighborhood-edges-heading',
      `Raw edges (${response.edges.length}) · original source→target orientation preserved · ${response.direction} query`,
    ),
  )
  if (response.edges.length === 0) {
    const edgeEmpty = el(
      'div',
      response.partial === null
        ? 'xref-neighborhood-edges-empty'
        : 'xref-neighborhood-edges-empty xref-neighborhood-edges-empty-partial',
      response.partial === null
        ? 'No raw edges returned for this complete zero-edge result.'
        : 'No raw edges were returned before the budget partial; this empty prefix does not claim relationships are absent.',
    )
    edgeEmpty.dataset.partial = String(response.partial !== null)
    edgesSection.appendChild(edgeEmpty)
  } else {
    const edgeList = el('div', 'xref-neighborhood-edges')
    for (const edge of response.edges) {
      edgeList.appendChild(
        renderRelationshipNeighborhoodEdge(edge, response),
      )
    }
    edgesSection.appendChild(edgeList)
  }
  body.appendChild(edgesSection)

  const workSection = el('section', 'xref-neighborhood-work')
  workSection.dataset.algorithm = response.work.algorithm
  workSection.appendChild(
    el('div', 'xref-neighborhood-work-heading', 'Measured BFS work'),
  )
  const workFields: Array<
    [keyof RelationshipNeighborhoodResponse['work'], string | number]
  > = [
    ['algorithm', response.work.algorithm],
    ['expanded_nodes', response.work.expanded_nodes],
    ['unexpanded_nodes', response.work.unexpanded_nodes],
    ['adjacency_queries', response.work.adjacency_queries],
    ['candidate_rows_read', response.work.candidate_rows_read],
    ['candidate_rows_evaluated', response.work.candidate_rows_evaluated],
    ['sqlite_vm_steps', response.work.sqlite_vm_steps],
  ]
  for (const [field, value] of workFields) {
    const row = el(
      'div',
      `xref-neighborhood-work-field xref-neighborhood-work-${field}`,
      `${field}: ${value}`,
    )
    row.dataset.field = field
    row.dataset.value = String(value)
    workSection.appendChild(row)
  }
  workSection.appendChild(
    el(
      'div',
      'xref-neighborhood-work-note',
      'work.expanded_nodes/unexpanded_nodes echo the partial counters when partial is present; adjacency_queries, candidate_rows_read/evaluated and sqlite_vm_steps are measured BFS/SQLite work. Counts are bounded observations, not a total, and partial/work fields are rendered separately from the edge list.',
    ),
  )
  body.appendChild(workSection)

  const budgets = el(
    'section',
    'xref-neighborhood-budgets',
    `output_bytes: ${response.output_bytes} · max_output_bytes: ${response.max_output_bytes} · max_nodes: ${response.max_nodes} · max_edges: ${response.max_edges}`,
  )
  budgets.dataset.outputBytes = String(response.output_bytes)
  budgets.dataset.maxOutputBytes = String(response.max_output_bytes)
  budgets.dataset.maxNodes = String(response.max_nodes)
  budgets.dataset.maxEdges = String(response.max_edges)
  body.appendChild(budgets)

  panel.appendChild(body)
}

function renderRelationshipNeighborhoodError(
  panel: HTMLElement,
  error: unknown,
  state: RelationshipNeighborhoodPanelState,
) {
  let status = 0
  let code = 'request_failed'
  let retryable = false
  let kind: RelationshipNeighborhoodRequestError['kind'] = 'network'
  let message = error instanceof Error ? error.message : String(error)
  if (error instanceof RelationshipNeighborhoodRequestError) {
    status = error.status
    code = error.code
    retryable = error.retryable
    kind = error.kind
    message = error.message
  }
  let title = 'Relationship neighborhood request failed'
  let detail = 'No fallback, re-pin, or automatic retry was performed; the current file and symbol view are preserved.'
  const classes = ['xref-neighborhood-error']
  if (kind === 'non_json') {
    const htmlFallback = code === 'relationship_neighborhood_html_fallback'
    code = code || 'relationship_neighborhood_non_json'
    title = htmlFallback
      ? 'HTML fallback rejected'
      : 'Non-JSON response rejected'
    detail =
      'Nothing was rendered as success; no fallback, re-pin, or cross-origin substitution was performed and the current file and symbol view are preserved.'
    classes.push(
      htmlFallback
        ? 'xref-neighborhood-html-fallback'
        : 'xref-neighborhood-non-json',
    )
  } else if (kind === 'response_mismatch') {
    code = code || 'relationship_neighborhood_response_mismatch'
    title = 'Response rejected'
    detail =
      'The response violated the closed 13-field/semantic contract; nothing was rendered as success, no edge/node was invented or dropped, and the current file and symbol view are preserved.'
    classes.push('xref-neighborhood-response-mismatch')
  } else if (code === 'snapshot_mismatch') {
    status = 409
    title = 'Snapshot mismatch'
    detail = `No fallback to the current snapshot was performed (requested pin ${state.snapshot}); the current file and symbol view are preserved.`
    classes.push('xref-neighborhood-snapshot-mismatch')
  } else if (code === 'relationship_origin_index_missing') {
    status = 409
    title = 'Relationship origin index unavailable'
    detail =
      'The pinned snapshot lacks the required origin index; no slow scan, empty success, or fallback to another origin/snapshot was performed. The current file and symbol view are preserved.'
    classes.push('xref-neighborhood-origin-index-missing')
  } else if (status === 404 && code === 'not_found') {
    title = 'Unknown symbol handle'
    detail = `The handle is unknown in snapshot ${state.snapshot}; no name/current-snapshot fallback was performed and the current file and symbol view are preserved.`
    classes.push('xref-neighborhood-not-found')
  } else if (status === 400) {
    title = 'Request rejected'
    detail =
      'The typed request was rejected without clamping or substitution; the current file and symbol view are preserved.'
    classes.push('xref-neighborhood-bad-request')
  } else if (status === 503 || code === 'busy') {
    title = 'Server busy'
    detail =
      'The server is temporarily busy (retryable=true); this is not an empty or complete result. The current file and symbol view are preserved.'
    classes.push('xref-neighborhood-busy')
  } else if (status >= 500) {
    classes.push('xref-neighborhood-typed-error')
  } else if (kind === 'network') {
    title = 'Relationship neighborhood network error'
    classes.push('xref-neighborhood-network-error')
  }
  const body = el('div', 'xref-neighborhood-result')
  body.dataset.state = 'error'
  body.dataset.snapshotId = state.snapshot
  body.dataset.symbolId = String(state.symbolId)
  body.dataset.origin = state.origin
  body.dataset.direction = state.direction
  body.dataset.depth = String(state.depth)
  body.dataset.errorCode = code
  const box = el(
    'div',
    classes.join(' '),
    `${title} (${status || 'network'} ${code}): ${message}. ${detail}`,
  )
  box.dataset.errorCode = code
  box.dataset.httpStatus = String(status)
  box.dataset.retryable = String(retryable)
  box.dataset.symbolId = String(state.symbolId)
  box.dataset.snapshotId = state.snapshot
  box.dataset.origin = state.origin
  box.dataset.direction = state.direction
  box.dataset.depth = String(state.depth)
  box.setAttribute('role', 'alert')
  body.appendChild(box)
  const retry = el(
    'button',
    'file-link xref-neighborhood-retry',
    'Retry',
  )
  retry.type = 'button'
  retry.setAttribute(
    'aria-label',
    'Retry bounded relationship neighborhood with the same pin, symbol, origin, direction and depth',
  )
  retry.onclick = () => {
    if (
      relationshipNeighborhoodPanel?.token !== state.token ||
      relationshipNeighborhoodPanel.panel !== state.panel ||
      !state.panel.isConnected ||
      relationshipNeighborhoodCapability !== true ||
      state.detail !== detailEpoch ||
      state.epoch !== viewEpoch ||
      snapshotId !== state.snapshot ||
      currentPath !== state.path ||
      relationshipNeighborhoodPanel.symbolId !== state.symbolId ||
      relationshipNeighborhoodPanel.origin !== state.origin ||
      relationshipNeighborhoodPanel.direction !== state.direction ||
      relationshipNeighborhoodPanel.depth !== state.depth
    ) {
      return
    }
    void requestRelationshipNeighborhoodPanel(state)
  }
  body.appendChild(retry)
  panel.appendChild(body)
}

interface RelationshipNeighborhoodFetchResult {
  status: number
  contentType: string
  body: unknown
  jsonParsed: boolean
  htmlLike: boolean
  parseError: string | null
}

async function fetchRelationshipNeighborhoodResponse(
  url: string,
): Promise<RelationshipNeighborhoodFetchResult> {
  let response: Response
  try {
    response = await fetch(`${API_BASE}${url}`, {
      method: 'GET',
      headers: { Accept: 'application/json' },
    })
  } catch (error) {
    throw new RelationshipNeighborhoodRequestError(
      0,
      'network_error',
      error instanceof Error ? error.message : String(error),
      false,
      'network',
    )
  }
  const text = await response.text()
  const contentType = response.headers.get('content-type') ?? ''
  let body: unknown = null
  let jsonParsed = false
  let parseError: string | null = null
  if (text.trim().length > 0) {
    try {
      body = JSON.parse(text) as unknown
      jsonParsed = true
    } catch (error) {
      parseError = error instanceof Error ? error.message : String(error)
    }
  } else {
    parseError = 'empty response body'
  }
  const trimmed = text.trimStart().toLowerCase()
  const htmlLike =
    contentType.toLowerCase().includes('text/html') ||
    trimmed.startsWith('<!doctype html') ||
    trimmed.startsWith('<html')
  return {
    status: response.status,
    contentType,
    body,
    jsonParsed,
    htmlLike,
    parseError,
  }
}

async function requestRelationshipNeighborhoodPanel(
  state: RelationshipNeighborhoodPanelState,
) {
  const {
    token,
    panel,
    symbolId,
    snapshot,
    origin,
    direction,
    depth,
    epoch,
    detail,
    path,
  } = state
  const isCurrent = () =>
    relationshipNeighborhoodToken === token &&
    relationshipNeighborhoodPanel?.token === token &&
    relationshipNeighborhoodPanel.panel === panel &&
    relationshipNeighborhoodPanel.symbolId === symbolId &&
    relationshipNeighborhoodPanel.origin === origin &&
    relationshipNeighborhoodPanel.direction === direction &&
    relationshipNeighborhoodPanel.depth === depth &&
    epoch === viewEpoch &&
    detail === detailEpoch &&
    snapshotId === snapshot &&
    currentPath === path &&
    relationshipNeighborhoodCapability === true &&
    panel.isConnected
  panel.querySelector('.xref-neighborhood-result')?.remove()
  const oldLoading = panel.querySelector('.xref-neighborhood-loading')
  if (oldLoading) oldLoading.remove()
  const loading = el(
    'div',
    'loading xref-neighborhood-loading',
    'Loading bounded relationship neighborhood…',
  )
  panel.appendChild(loading)
  try {
    const url =
      `/api/v1/symbols/relationship-neighborhood?snapshot_id=${qs(snapshot)}` +
      `&symbol_id=${String(symbolId)}&origin=${qs(origin)}` +
      `&direction=${qs(direction)}&depth=${String(depth)}`
    const fetched = await fetchRelationshipNeighborhoodResponse(url)
    if (!isCurrent()) {
      clearStaleRelationshipNeighborhoodRequest(state)
      return
    }
    loading.remove()
    if (!fetched.jsonParsed) {
      const nonJsonCode = fetched.htmlLike
        ? 'relationship_neighborhood_html_fallback'
        : fetched.status >= 200 && fetched.status < 300
          ? 'relationship_neighborhood_non_json'
          : `http_${fetched.status}`
      renderRelationshipNeighborhoodError(
        panel,
        new RelationshipNeighborhoodRequestError(
          fetched.status,
          nonJsonCode,
          fetched.htmlLike
            ? `expected JSON but received HTML (HTTP ${fetched.status}, ${fetched.contentType || 'unknown content type'})`
            : `expected JSON response (HTTP ${fetched.status}, ${fetched.parseError ?? 'invalid JSON'})`,
          false,
          'non_json',
        ),
        state,
      )
      return
    }
    if (fetched.status < 200 || fetched.status >= 300) {
      const errorBody =
        fetched.body !== null &&
        typeof fetched.body === 'object' &&
        !Array.isArray(fetched.body)
          ? (fetched.body as Record<string, unknown>)
          : null
      const responseCode =
        errorBody && typeof errorBody.code === 'string' && errorBody.code.length > 0
          ? errorBody.code
          : `http_${fetched.status}`
      const responseMessage =
        errorBody && typeof errorBody.error === 'string' && errorBody.error.length > 0
          ? errorBody.error
          : `HTTP ${fetched.status}`
      const responseRetryable =
        errorBody && typeof errorBody.retryable === 'boolean'
          ? errorBody.retryable
          : fetched.status === 503
      renderRelationshipNeighborhoodError(
        panel,
        new RelationshipNeighborhoodRequestError(
          fetched.status,
          responseCode,
          responseMessage,
          responseRetryable,
          'http',
        ),
        state,
      )
      return
    }
    try {
      const validated = validateRelationshipNeighborhoodResponse(fetched.body, {
        snapshotId: snapshot,
        symbolId,
        origin,
        direction,
        depth,
        maxNodes: RELATIONSHIP_NEIGHBORHOOD_MAX_NODES,
        maxEdges: RELATIONSHIP_NEIGHBORHOOD_MAX_EDGES,
        maxOutputBytes: RELATIONSHIP_NEIGHBORHOOD_MAX_OUTPUT_BYTES,
      })
      if (!isCurrent()) {
        clearStaleRelationshipNeighborhoodRequest(state)
        return
      }
      renderRelationshipNeighborhoodResult(panel, validated)
    } catch (error) {
      if (!isCurrent()) {
        clearStaleRelationshipNeighborhoodRequest(state)
        return
      }
      if (error instanceof RelationshipNeighborhoodResponseError) {
        const mismatchCode =
          error.code === 'snapshot_mismatch'
            ? 'snapshot_mismatch'
            : 'relationship_neighborhood_response_mismatch'
        renderRelationshipNeighborhoodError(
          panel,
          new RelationshipNeighborhoodRequestError(
            error.code === 'snapshot_mismatch' ? 409 : 502,
            mismatchCode,
            error.message,
            false,
            error.code === 'snapshot_mismatch' ? 'http' : 'response_mismatch',
          ),
          state,
        )
      } else {
        renderRelationshipNeighborhoodError(
          panel,
          new RelationshipNeighborhoodRequestError(
            502,
            'relationship_neighborhood_response_mismatch',
            error instanceof Error ? error.message : String(error),
            false,
            'response_mismatch',
          ),
          state,
        )
      }
    }
  } catch (error) {
    if (!isCurrent()) {
      clearStaleRelationshipNeighborhoodRequest(state)
      return
    }
    loading.remove()
    renderRelationshipNeighborhoodError(panel, error, state)
  }
}

async function openRelationshipNeighborhoodPanel(
  symbolId: number,
  direction: RelationshipNeighborhoodDirection,
  origin: string,
  depth: 1 | 2,
  entryButton: HTMLButtonElement,
  detail: number,
) {
  if (
    relationshipNeighborhoodCapability !== true ||
    !Number.isSafeInteger(symbolId) ||
    symbolId <= 0 ||
    !snapshotId ||
    currentPath === null ||
    origin.length === 0 ||
    origin.includes('\0') ||
    (direction !== 'incoming' && direction !== 'outgoing') ||
    (depth !== 1 && depth !== 2) ||
    detail !== detailEpoch
  ) {
    return
  }
  // Duplicate explicit clicks for the same still-connected panel identity are
  // deduped: one panel consumes exactly one GET. Changing a control, closing,
  // or navigating away invalidates the panel, so a later explicit open gets a
  // fresh identity/token and exactly one new request.
  if (
    relationshipNeighborhoodPanel &&
    relationshipNeighborhoodPanel.panel.isConnected &&
    relationshipNeighborhoodPanel.symbolId === symbolId &&
    relationshipNeighborhoodPanel.snapshot === snapshotId &&
    relationshipNeighborhoodPanel.origin === origin &&
    relationshipNeighborhoodPanel.direction === direction &&
    relationshipNeighborhoodPanel.depth === depth &&
    relationshipNeighborhoodPanel.epoch === viewEpoch &&
    relationshipNeighborhoodPanel.detail === detail &&
    relationshipNeighborhoodPanel.path === currentPath
  ) {
    return
  }
  // Opening this panel supersedes single-hop/other previews; both relationship
  // panels remain mutually exclusive while preserving independent ownership.
  invalidateRefPreviewPanel()
  invalidateRelationshipsPanel()
  const snapshot = snapshotId
  const path = currentPath
  const epoch = viewEpoch
  const token = ++relationshipNeighborhoodToken
  xrefEl.querySelector('.xref-neighborhood-panel')?.remove()
  const panel = el('div', 'xref-neighborhood-panel')
  panel.dataset.symbolId = String(symbolId)
  panel.dataset.snapshotId = snapshot
  panel.dataset.origin = origin
  panel.dataset.direction = direction
  panel.dataset.depth = String(depth)
  panel.setAttribute('role', 'region')
  panel.setAttribute('aria-label', 'Bounded raw SCIP relationship neighborhood')
  const state: RelationshipNeighborhoodPanelState = {
    token,
    symbolId,
    snapshot,
    origin,
    direction,
    depth,
    epoch,
    detail,
    path,
    entry: entryButton,
    panel,
  }
  relationshipNeighborhoodPanel = state
  const head = el('div', 'xref-neighborhood-head')
  head.appendChild(
    el(
      'div',
      'xref-neighborhood-panel-title',
      `Bounded raw SCIP relationship neighborhood · ${direction} · depth ${depth}`,
    ),
  )
  const closeButton = el('button', 'xref-neighborhood-close', 'Close')
  closeButton.type = 'button'
  closeButton.setAttribute(
    'aria-label',
    'Close bounded relationship neighborhood panel',
  )
  closeButton.onclick = () => {
    if (relationshipNeighborhoodPanel?.token !== token) return
    relationshipNeighborhoodToken += 1
    relationshipNeighborhoodPanel = null
    panel.remove()
    if (epoch === viewEpoch && entryButton.isConnected) entryButton.focus()
  }
  head.appendChild(closeButton)
  panel.appendChild(head)
  panel.appendChild(
    el(
      'div',
      'xref-neighborhood-note',
      'Bounded raw stored SCIP producer evidence in one explicit origin; not a complete call graph and not inferred callers/callees/transitive edges. Edges keep stored source→target orientation and no nodes/edges are invented or dropped.',
    ),
  )
  panel.appendChild(
    el(
      'div',
      'xref-neighborhood-meta',
      `Pinned snapshot ${snapshot} · root symbol ${symbolId} · origin ${origin} · direction ${direction} · depth ${depth} · max_nodes ${RELATIONSHIP_NEIGHBORHOOD_MAX_NODES} · max_edges ${RELATIONSHIP_NEIGHBORHOOD_MAX_EDGES} · max_output_bytes ${RELATIONSHIP_NEIGHBORHOOD_MAX_OUTPUT_BYTES}`,
    ),
  )
  xrefEl.appendChild(panel)
  await requestRelationshipNeighborhoodPanel(state)
}

function makeRefPreviewRetry(state: RefPreviewState): HTMLButtonElement {
  const retry = el(
    'button',
    `file-link ${sourcePreviewClasses(state.kind, 'retry')}`,
    'Retry',
  )
  retry.type = 'button'
  retry.setAttribute(
    'aria-label',
    state.kind === 'definition'
      ? 'Retry source preview with the same pinned location'
      : 'Retry reference preview with the same pinned row',
  )
  retry.onclick = () => {
    if (
      refPreviewPanel?.token !== state.token ||
      refPreviewPanel.panel !== state.panel ||
      !state.panel.isConnected ||
      state.epoch !== viewEpoch ||
      state.detail !== detailEpoch ||
      snapshotId !== state.snapshot ||
      currentPath !== state.contextPath ||
      !state.anchorEl.isConnected
    ) {
      return
    }
    void requestRefPreview(state)
  }
  return retry
}

function renderRefPreviewOutOfRange(
  panel: HTMLElement,
  res: FileResponse,
  state: RefPreviewState,
) {
  const body = el('div', sourcePreviewClasses(state.kind, 'result'))
  const box = el(
    'div',
    `${sourcePreviewClasses(state.kind, 'error')} ${sourcePreviewClasses(state.kind, 'out-of-range')}`,
    `${previewStartLineLabel(state.kind, state.role)} ${state.line0 + 1} is unavailable in the returned preview window (lines ${res.start_line + 1}–${res.start_line + res.lines.length} of ${res.total_lines}).`,
  )
  box.dataset.errorCode = 'out_of_range'
  box.setAttribute('role', 'alert')
  body.appendChild(box)
  body.appendChild(makeRefPreviewRetry(state))
  panel.appendChild(body)
}

function renderRefPreviewError(
  panel: HTMLElement,
  error: unknown,
  state: RefPreviewState,
) {
  const previewNoun = state.kind === 'definition' ? 'Source' : 'Reference'
  let code = 'request_failed'
  let status: number | null = null
  let title = `${previewNoun} preview failed`
  let message = String(error)
  let snapshotMismatch = false
  let notFound = false
  let unavailable = false
  if (error instanceof SnapshotError) {
    code = error.code || 'snapshot_mismatch'
    status = error.status
    snapshotMismatch = code === 'snapshot_mismatch'
    title = snapshotMismatch
      ? 'Snapshot mismatch'
      : `${previewNoun} preview request rejected`
    message = error.message
    if (snapshotMismatch) {
      message = `${message}. No fallback to the current snapshot was performed (requested pin ${state.snapshot}).`
    }
  } else if (error instanceof ApiError) {
    code = error.code || `http_${error.status}`
    status = error.status
    notFound = error.status === 404 && code === 'not_found'
    unavailable = error.status === 400
    title = notFound
      ? `${previewNoun} preview file unavailable`
      : error.status >= 500
        ? `${previewNoun} preview failed`
        : `${previewNoun} preview unavailable`
    message = `HTTP ${error.status}: ${error.message}`
  }
  const body = el('div', sourcePreviewClasses(state.kind, 'result'))
  const classes = [sourcePreviewClasses(state.kind, 'error')]
  if (snapshotMismatch) {
    classes.push(sourcePreviewClasses(state.kind, 'snapshot-mismatch'))
  }
  if (notFound) classes.push(sourcePreviewClasses(state.kind, 'not-found'))
  if (unavailable) classes.push(sourcePreviewClasses(state.kind, 'unavailable'))
  const box = el(
    'div',
    classes.join(' '),
    `${title} (${code}): ${message}`,
  )
  box.dataset.errorCode = code
  if (status !== null) box.dataset.httpStatus = String(status)
  box.setAttribute('role', 'alert')
  body.appendChild(box)
  body.appendChild(makeRefPreviewRetry(state))
  panel.appendChild(body)
}

function truncateRefPreviewUtf8(
  encoder: TextEncoder,
  text: string,
  maxBytes: number,
): { text: string; bytes: number; truncated: boolean } {
  let out = ''
  let bytes = 0
  for (const ch of text) {
    const size = encoder.encode(ch).length
    if (bytes + size > maxBytes) {
      return { text: out, bytes, truncated: true }
    }
    out += ch
    bytes += size
  }
  return { text: out, bytes, truncated: false }
}

function formatRefPreviewLineRanges(numbers: number[]): string {
  if (numbers.length === 0) return 'none'
  const ranges: string[] = []
  let start = numbers[0]
  let previous = numbers[0]
  for (let index = 1; index < numbers.length; index += 1) {
    const value = numbers[index]
    if (value === previous + 1) {
      previous = value
      continue
    }
    ranges.push(start === previous ? String(start) : `${start}–${previous}`)
    start = value
    previous = value
  }
  ranges.push(start === previous ? String(start) : `${start}–${previous}`)
  return ranges.join(', ')
}

function renderRefPreview(
  panel: HTMLElement,
  res: FileResponse,
  state: RefPreviewState,
) {
  const containsRefLine =
    state.line0 >= res.start_line &&
    state.line0 < res.start_line + res.lines.length
  if (!containsRefLine) {
    renderRefPreviewOutOfRange(panel, res, state)
    return
  }
  const encoder = new TextEncoder()
  const lineBytes = (text: string) => encoder.encode(text).length
  interface RenderedRefPreviewLine {
    lineNo: number
    text: string
    refStart: boolean
    partial: boolean
  }
  const renderedByLine = new Map<number, RenderedRefPreviewLine>()
  const omitted: number[] = []
  const refText = res.lines[state.line0 - res.start_line]
  let usedBytes = 0
  let refPartial = false
  if (lineBytes(refText) > MAX_REF_PREVIEW_BYTES) {
    // Reserve the display budget for the location/reference start line first
    // so an overlong context line (before or after) can never hide it.
    const cut = truncateRefPreviewUtf8(
      encoder,
      refText,
      MAX_REF_PREVIEW_BYTES,
    )
    usedBytes = cut.bytes
    refPartial = true
    renderedByLine.set(state.line0, {
      lineNo: state.line0,
      text: cut.text,
      refStart: true,
      partial: true,
    })
  } else {
    usedBytes = lineBytes(refText)
    renderedByLine.set(state.line0, {
      lineNo: state.line0,
      text: refText,
      refStart: true,
      partial: false,
    })
  }
  if (refPartial) {
    for (
      let lineNo = res.start_line;
      lineNo < res.start_line + res.lines.length;
      lineNo += 1
    ) {
      if (lineNo !== state.line0) omitted.push(lineNo)
    }
  } else {
    // Spend the remaining budget on nearby context (closest before/after
    // first), then render every retained line in ascending real line order.
    const contextOrder: number[] = []
    for (let distance = 1; distance <= 2; distance += 1) {
      const before = state.line0 - distance
      const after = state.line0 + distance
      if (before >= res.start_line) contextOrder.push(before)
      if (after >= res.start_line && after < res.start_line + res.lines.length) {
        contextOrder.push(after)
      }
    }
    for (
      let lineNo = res.start_line;
      lineNo < res.start_line + res.lines.length;
      lineNo += 1
    ) {
      if (lineNo !== state.line0 && !contextOrder.includes(lineNo)) {
        contextOrder.push(lineNo)
      }
    }
    for (const lineNo of contextOrder) {
      const sourceLine = res.lines[lineNo - res.start_line]
      // One newline byte joins each additional displayed line to the result.
      const available = MAX_REF_PREVIEW_BYTES - usedBytes - 1
      if (available <= 0) {
        omitted.push(lineNo)
        continue
      }
      const fullBytes = lineBytes(sourceLine)
      if (fullBytes <= available) {
        renderedByLine.set(lineNo, {
          lineNo,
          text: sourceLine,
          refStart: false,
          partial: false,
        })
        usedBytes += 1 + fullBytes
      } else {
        const cut = truncateRefPreviewUtf8(encoder, sourceLine, available)
        if (cut.bytes === 0) {
          omitted.push(lineNo)
          continue
        }
        renderedByLine.set(lineNo, {
          lineNo,
          text: cut.text,
          refStart: false,
          partial: true,
        })
        usedBytes += 1 + cut.bytes
      }
    }
  }
  omitted.sort((left, right) => left - right)
  const lines = [...renderedByLine.values()].sort(
    (left, right) => left.lineNo - right.lineNo,
  )
  const truncated = lines.some((line) => line.partial) || omitted.length > 0
  const meta = panel.querySelector<HTMLElement>('.xref-source-preview-meta')
  if (meta) {
    const startText =
      state.kind === 'definition'
        ? `${state.role || 'location'} start line ${state.line0 + 1} · symbol ${state.symbolId}`
        : `reference start line ${state.line0 + 1}`
    meta.textContent =
      `Pinned snapshot ${res.snapshot_id} · ${res.path} · ${startText}` +
      ` · displayed lines ${formatRefPreviewLineRanges(
        lines.map((line) => line.lineNo + 1),
      )}`
  }
  const body = el('div', sourcePreviewClasses(state.kind, 'result'))
  body.dataset.previewKind = state.kind
  body.dataset.snapshotId = res.snapshot_id
  body.dataset.path = res.path
  body.dataset.truncated = String(truncated)
  if (state.kind === 'definition') {
    body.dataset.symbolId = String(state.symbolId)
    body.dataset.locationRole = state.role
    body.dataset.locationStartLine = String(state.line0)
    body.dataset.locationStartCharacter = String(state.character)
    body.dataset.locationEndLine = String(state.endLine)
    body.dataset.locationEndCharacter = String(state.endCharacter)
    body.dataset.locationKey = state.occurrenceKey
  } else {
    body.dataset.referenceLine = String(state.line0)
    body.dataset.occurrenceKey = state.occurrenceKey
  }
  const linesEl = el('div', sourcePreviewClasses(state.kind, 'lines'))
  for (const line of lines) {
    const classes = [sourcePreviewClasses(state.kind, 'line')]
    if (line.refStart) classes.push(sourcePreviewClasses(state.kind, 'start'))
    if (line.partial) {
      classes.push(sourcePreviewClasses(state.kind, 'line-partial'))
    }
    const row = el('div', classes.join(' '))
    row.dataset.lineNumber = String(line.lineNo + 1)
    row.dataset.previewKind = state.kind
    if (state.kind === 'definition') {
      row.dataset.locationStart = String(line.refStart)
    } else {
      row.dataset.referenceStart = String(line.refStart)
    }
    row.dataset.partial = String(line.partial)
    const no = el(
      'span',
      sourcePreviewClasses(state.kind, 'line-no'),
      String(line.lineNo + 1),
    )
    const text = el('span', sourcePreviewClasses(state.kind, 'line-text'))
    text.textContent = line.text
    row.appendChild(no)
    row.appendChild(text)
    if (line.refStart) {
      row.appendChild(
        el(
          'span',
          sourcePreviewClasses(state.kind, 'marker'),
          previewStartLabel(state.kind, state.role),
        ),
      )
    }
    if (line.partial) {
      row.appendChild(
        el(
          'span',
          sourcePreviewClasses(state.kind, 'line-partial-marker'),
          'line truncated',
        ),
      )
    }
    linesEl.appendChild(row)
  }
  body.appendChild(linesEl)
  if (truncated) {
    const notice = el(
      'div',
      sourcePreviewClasses(state.kind, 'truncated'),
      `Preview truncated at ${MAX_REF_PREVIEW_BYTES} UTF-8 bytes for display (not full text; this is not a network response byte limit).`,
    )
    notice.setAttribute('role', 'status')
    body.appendChild(notice)
  }
  if (omitted.length > 0) {
    const omittedNotice = el(
      'div',
      sourcePreviewClasses(state.kind, 'omitted'),
      `Omitted context lines: ${omitted.map((lineNo) => lineNo + 1).join(', ')} (not displayed within the ${MAX_REF_PREVIEW_BYTES}-byte preview budget).`,
    )
    omittedNotice.setAttribute('role', 'status')
    body.appendChild(omittedNotice)
  }
  panel.appendChild(body)
}

async function requestRefPreview(state: RefPreviewState) {
  const {
    token,
    kind,
    panel,
    snapshot,
    refPath,
    line0,
    epoch,
    detail,
    contextPath,
    anchorEl,
  } = state
  const isCurrent = () =>
    refPreviewToken === token &&
    refPreviewPanel?.token === token &&
    refPreviewPanel.panel === panel &&
    epoch === viewEpoch &&
    detail === detailEpoch &&
    snapshotId === snapshot &&
    currentPath === contextPath &&
    anchorEl.isConnected &&
    panel.isConnected
  // Removing a focused error/retry result must not drop keyboard focus to
  // <body>; keep it on the preview's close control while loading/retrying.
  const hadFocusInsidePanel = panel.contains(document.activeElement)
  panel.querySelector('.xref-source-preview-result')?.remove()
  const oldLoading = panel.querySelector('.xref-source-preview-loading')
  if (oldLoading) oldLoading.remove()
  if (hadFocusInsidePanel) {
    panel.querySelector<HTMLButtonElement>('.xref-source-preview-close')?.focus()
  }
  const loading = el(
    'div',
    `loading ${sourcePreviewClasses(kind, 'loading')}`,
    kind === 'definition'
      ? 'Loading source preview…'
      : 'Loading reference preview…',
  )
  loading.setAttribute('role', 'status')
  panel.appendChild(loading)
  const windowStart = Math.max(0, line0 - 2)
  const windowEnd = line0 + 3
  try {
    const url =
      `/api/v1/file?path=${qs(refPath)}` +
      `&start_line=${windowStart}&end_line=${windowEnd}&snapshot_id=${qs(snapshot)}`
    const res = await api<FileResponse>(url, { requireSnapshot: false })
    if (!isCurrent()) {
      clearStaleRefPreviewRequest(state)
      return
    }
    const previewWord = kind === 'definition' ? 'source' : 'reference'
    if (res.snapshot_id !== snapshot) {
      throw new SnapshotError(
        `${previewWord} preview response snapshot_id ${String(res.snapshot_id)} does not match pinned snapshot ${snapshot}`,
        409,
        'snapshot_mismatch',
      )
    }
    if (res.path !== refPath) {
      throw new Error(
        `${previewWord} preview response path ${String(res.path)} does not match requested path ${refPath}`,
      )
    }
    if (
      res.start_line !== windowStart ||
      typeof res.end_line !== 'number' ||
      res.end_line < res.start_line ||
      res.end_line > windowEnd ||
      !Array.isArray(res.lines) ||
      res.lines.some((line) => typeof line !== 'string') ||
      res.lines.length !== res.end_line - res.start_line ||
      res.lines.length > 5
    ) {
      throw new Error(`${previewWord} preview response has an invalid line window`)
    }
    loading.remove()
    renderRefPreview(panel, res, state)
  } catch (e) {
    if (!isCurrent()) {
      clearStaleRefPreviewRequest(state)
      return
    }
    loading.remove()
    renderRefPreviewError(panel, e, state)
  }
}

async function openSourcePreview(
  kind: SourcePreviewKind,
  snapshot: string,
  path: string,
  line0: number,
  character: number,
  endLine: number,
  endCharacter: number,
  role: string,
  symbolId: number,
  occurrenceKey: string,
  detail: number,
  entry: HTMLButtonElement,
  anchor: HTMLElement,
  focusOnOpen = false,
) {
  if (
    !snapshot ||
    currentPath === null ||
    detail !== detailEpoch ||
    !anchor.isConnected ||
    !entry.isConnected
  ) {
    return
  }
  const contextPath = currentPath
  const epoch = viewEpoch
  const token = ++refPreviewToken
  xrefEl.querySelector('.xref-source-preview-panel')?.remove()
  const panel = el('div', sourcePreviewClasses(kind, 'panel'))
  panel.dataset.previewKind = kind
  panel.dataset.snapshotId = snapshot
  panel.dataset.path = path
  if (kind === 'definition') {
    panel.dataset.symbolId = String(symbolId)
    panel.dataset.locationRole = role
    panel.dataset.locationStartLine = String(line0)
    panel.dataset.locationStartCharacter = String(character)
    panel.dataset.locationEndLine = String(endLine)
    panel.dataset.locationEndCharacter = String(endCharacter)
    panel.dataset.locationKey = occurrenceKey
  } else {
    panel.dataset.referenceLine = String(line0)
    panel.dataset.referenceCharacter = String(character)
    panel.dataset.occurrenceKey = occurrenceKey
  }
  panel.setAttribute('role', 'region')
  panel.setAttribute(
    'aria-label',
    kind === 'definition' ? 'Location source preview' : 'Reference source preview',
  )
  const state: RefPreviewState = {
    token,
    kind,
    snapshot,
    refPath: path,
    line0,
    character,
    endLine,
    endCharacter,
    role,
    occurrenceKey,
    symbolId,
    epoch,
    detail,
    contextPath,
    entry,
    anchorEl: anchor,
    panel,
  }
  refPreviewPanel = state
  const head = el('div', sourcePreviewClasses(kind, 'head'))
  head.appendChild(
    el(
      'div',
      sourcePreviewClasses(kind, 'title'),
      kind === 'definition'
        ? `Source preview · ${path}:${line0 + 1} (${role})`
        : `Reference preview · ${path}:${line0 + 1}`,
    ),
  )
  const closeButton = el('button', sourcePreviewClasses(kind, 'close'), 'Close')
  closeButton.type = 'button'
  closeButton.setAttribute(
    'aria-label',
    kind === 'definition' ? 'Close source preview' : 'Close reference preview',
  )
  closeButton.onclick = () => {
    if (refPreviewPanel?.token !== token) return
    const hadFocusInside = panel.contains(document.activeElement)
    refPreviewToken += 1
    refPreviewPanel = null
    panel.remove()
    if (
      entry.isConnected &&
      (hadFocusInside || document.activeElement === document.body)
    ) {
      entry.focus()
    }
  }
  head.appendChild(closeButton)
  panel.appendChild(head)
  const startText =
    kind === 'definition'
      ? `${role || 'location'} start line ${line0 + 1} · symbol ${symbolId}`
      : `reference start line ${line0 + 1}`
  panel.appendChild(
    el(
      'div',
      sourcePreviewClasses(kind, 'meta'),
      `Pinned snapshot ${snapshot} · ${path} · ${startText}`,
    ),
  )
  const initialLoading = el(
    'div',
    `loading ${sourcePreviewClasses(kind, 'loading')}`,
    kind === 'definition'
      ? 'Loading source preview…'
      : 'Loading reference preview…',
  )
  initialLoading.setAttribute('role', 'status')
  panel.appendChild(initialLoading)
  xrefEl.appendChild(panel)
  if (focusOnOpen) closeButton.focus()
  await requestRefPreview(state)
}

async function openRefPreview(
  ref: RefLocation,
  symbolId: number,
  detail: number,
  entry: HTMLButtonElement,
  refsBox: HTMLElement,
  focusOnOpen = false,
) {
  await openSourcePreview(
    'reference',
    snapshotId,
    ref.path,
    ref.start_line,
    ref.start_character,
    ref.end_line,
    ref.end_character,
    'reference',
    symbolId,
    referenceOccurrenceKey(ref),
    detail,
    entry,
    refsBox,
    focusOnOpen,
  )
}

function openLocationPreview(
  target: Target,
  loc: TargetLocation,
  role: string,
  detail: number,
  entry: HTMLButtonElement,
  anchor: HTMLElement,
  focusOnOpen = false,
) {
  void openSourcePreview(
    'definition',
    snapshotId,
    loc.path,
    loc.start_line,
    loc.start_character,
    loc.end_line,
    loc.end_character,
    role,
    target.symbol_id,
    locationPreviewKey(target.symbol_id, loc, role),
    detail,
    entry,
    anchor,
    focusOnOpen,
  )
}

/** Independent explicit Preview entry for one concrete xref location. It
 * captures the pinned snapshot only when activated; rendering the location
 * row itself never prefetches source. */
function makeLocationPreviewButton(
  target: Target,
  loc: TargetLocation,
  role: string,
  detail: number,
  anchor: HTMLElement,
): HTMLButtonElement {
  const button = el(
    'button',
    `file-link ${sourcePreviewClasses('definition', 'open')}`,
    'Preview',
  )
  button.type = 'button'
  button.dataset.symbolId = String(target.symbol_id)
  button.dataset.locationPath = loc.path
  button.dataset.locationStartLine = String(loc.start_line)
  button.dataset.locationStartCharacter = String(loc.start_character)
  button.dataset.locationEndLine = String(loc.end_line)
  button.dataset.locationEndCharacter = String(loc.end_character)
  button.dataset.locationRole = role
  button.setAttribute(
    'aria-label',
    `Preview source at ${loc.path} line ${loc.start_line + 1} in pinned snapshot`,
  )
  button.onclick = (event) => {
    if (
      detail !== detailEpoch ||
      !anchor.isConnected ||
      !button.isConnected
    ) {
      return
    }
    openLocationPreview(
      target,
      loc,
      role,
      detail,
      button,
      anchor,
      event.detail === 0,
    )
  }
  return button
}

async function showXref(
  line0: number,
  char0: number,
  epoch = viewEpoch,
  autoNavigate = false,
) {
  if (!currentPath || epoch !== viewEpoch) return
  dismissFileHistoryPanel()
  dismissFileBlamePanel()
  dismissFileDiffPanel()
  dismissMountFileBlamePanel()
  dismissMountFileDiffPanel()
  invalidateRelationshipsPanel()
  invalidateRefPreviewPanel()
  const detail = ++detailEpoch
  const resolving = el('div', 'loading', 'Resolving…')
  resolving.setAttribute('role', 'status')
  xrefEl.replaceChildren(resolving)
  xrefEl.scrollTop = 0
  try {
    const res = await api<XrefResponse>(
      `/api/v1/xref?path=${qs(currentPath)}&line=${line0}&character=${char0}` +
        (snapshotId ? `&snapshot_id=${qs(snapshotId)}` : ''),
    )
    if (epoch !== viewEpoch || detail !== detailEpoch || fileHistoryPanel || fileBlamePanel || fileDiffPanel || mountBlamePanel || mountDiffPanel) return
    const target = res.targets.find(
      (candidate) => candidate.symbol_id === res.primary_symbol_id,
    )
    if (
      autoNavigate &&
      res.status === 'resolved' &&
      res.primary_symbol_id != null &&
      target &&
      target.definition != null
    ) {
      await navigateToTarget(target, `${target.kind} ${target.name}`, detail)
      return
    }
    renderXref(res, detail)
  } catch (e) {
    if (detail === detailEpoch && !fileHistoryPanel && !fileBlamePanel && !fileDiffPanel && !mountBlamePanel && !mountDiffPanel) {
      if (isSnapshotError(e)) {
        showSnapshotError(e)
        return
      }
      xrefEl.replaceChildren(el('div', 'error', String(e)))
    }
  }
}

/** All known locations for one target, including declarations. Older mocks
 * only provide `definition`/`definitions`; fall back to those without
 * duplicating the current location. */
function targetLocations(target: Target): TargetLocation[] {
  const out: TargetLocation[] = []
  const seen = new Set<string>()
  const add = (loc: TargetLocation | null | undefined, role: string) => {
    if (!loc) return
    const key = [
      loc.path,
      loc.start_line,
      loc.start_character,
      loc.end_line,
      loc.end_character,
    ].join('\n')
    if (seen.has(key)) return
    seen.add(key)
    out.push({ ...loc, role: loc.role ?? role })
  }
  for (const loc of target.locations ?? []) add(loc, 'location')
  for (const loc of target.definitions ?? []) add(loc, 'definition')
  add(target.definition, 'definition')
  add(target.location, target.role)
  return out
}

function locationKey(loc: TargetLocation): string {
  return [
    loc.path,
    loc.start_line,
    loc.start_character,
    loc.end_line,
    loc.end_character,
  ].join('\n')
}

function renderLocationHead(
  target: Target,
  loc: TargetLocation,
  title: string,
  detail: number,
) {
  invalidateRelationshipsPanel()
  invalidateRefPreviewPanel()
  xrefEl.replaceChildren()
  xrefEl.scrollTop = 0
  const head = el('div', 'xref-def')
  const status = el('div', 'xref-status status-resolved')
  status.textContent =
    `RESOLVED · ${loc.role ?? target.role}` +
    (target.confidence === 'exact' ? ' · exact' : ' · heuristic')
  head.appendChild(status)
  head.appendChild(el('div', 'xref-name', title || `${target.kind} ${target.name}`))
  const current = el(
    'button',
    'xref-loc',
    `${loc.path}:${loc.start_line + 1}:${loc.start_character + 1}`,
  )
  current.onclick = () => void navigateToLocation(target, loc, title, detail)
  const currentRow = el('div', 'xref-loc-row')
  currentRow.appendChild(current)
  currentRow.appendChild(
    makeLocationPreviewButton(
      target,
      loc,
      loc.role ?? target.role,
      detail,
      head,
    ),
  )
  head.appendChild(currentRow)

  const currentKey = locationKey(loc)
  const others = targetLocations(target).filter(
    (candidate) => locationKey(candidate) !== currentKey,
  )
  if (others.length > 0) {
    head.appendChild(
      el('div', 'xref-target-loc', `All locations (${others.length + 1})`),
    )
    for (const other of others) {
      const otherRole = other.role ?? target.role
      const button = el('button', 'xref-target xref-location')
      button.append(
        el('span', 'xref-name', other.path),
        el(
          'span',
          'xref-target-loc',
          `${other.start_line + 1}:${other.start_character + 1} · ${other.role ?? 'location'}`,
        ),
      )
      button.onclick = () => {
        void navigateToLocation(
          { ...target, role: otherRole },
          other,
          title,
          detail,
        )
      }
      const row = el('div', 'xref-location-row')
      row.appendChild(button)
      row.appendChild(
        makeLocationPreviewButton(target, other, otherRole, detail, head),
      )
      head.appendChild(row)
    }
    const searchAll = el('button', 'file-link xref-search-occurrences', 'Search all occurrences')
    searchAll.onclick = () => {
      searchInput.value = target.name
      void runSearch(target.name, true, 'full', { restoreSearchFocus: true })
    }
    head.appendChild(searchAll)
  }
  appendRelationshipsEntry(head, target.symbol_id, detail)
  appendRelationshipNeighborhoodEntry(head, target.symbol_id, detail)
  xrefEl.appendChild(head)
}

async function navigateToLocation(
  target: Target,
  loc: TargetLocation,
  title: string,
  detail: number,
) {
  if (detail !== detailEpoch) return
  if (currentPath === loc.path && inCommittedWindow(loc.path, loc.start_line)) {
    if (!selectCommitted(loc.path, loc.start_line, loc.start_character)) return
    clearXref()
    renderLocationHead(target, loc, title, detail)
    void loadRefs(target.symbol_id, title, detail)
    return
  }
  const opened = await openFile(loc.path, loc.start_line, undefined, {
    recordChar: loc.start_character,
  })
  if (opened.status !== 'committed') return
  if (
    currentPath !== loc.path ||
    opened.fileEpoch !== viewEpoch ||
    opened.detailEpoch !== detailEpoch
  ) {
    return
  }
  renderLocationHead(target, loc, title, opened.detailEpoch)
  void loadRefs(target.symbol_id, title, opened.detailEpoch)
}

function renderDefinitionHead(target: Target, title: string, detail: number) {
  if (target.definition) renderLocationHead(target, target.definition, title, detail)
}

function renderDefinitionChoices(target: Target, title: string, detail: number) {
  if (detail !== detailEpoch) return
  invalidateRelationshipsPanel()
  invalidateRefPreviewPanel()
  xrefEl.replaceChildren()
  xrefEl.scrollTop = 0
  const head = el('div', 'xref-def')
  const status = el('div', 'xref-status status-resolved')
  status.textContent = 'RESOLVED · choose a definition'
  head.appendChild(status)
  head.appendChild(el('div', 'xref-name', title || `${target.kind} ${target.name}`))
  for (const definition of target.definitions ?? []) {
    const definitionRole = definition.role ?? 'definition'
    const button = el('button', 'xref-target')
    button.append(
      el('span', 'xref-name', definition.path),
      el(
        'span',
        'xref-target-loc',
        `${definition.start_line + 1}:${definition.start_character + 1}`,
      ),
    )
    button.onclick = () => {
      void navigateToLocation(target, definition, title, detail)
    }
    const row = el('div', 'xref-location-row')
    row.appendChild(button)
    row.appendChild(
      makeLocationPreviewButton(
        target,
        definition,
        definitionRole,
        detail,
        head,
      ),
    )
    head.appendChild(row)
  }
  appendRelationshipsEntry(head, target.symbol_id, detail)
  appendRelationshipNeighborhoodEntry(head, target.symbol_id, detail)
  xrefEl.appendChild(head)
}

function renderDeclarationHead(target: Target, title: string, detail: number) {
  if (target.location) renderLocationHead(target, target.location, title, detail)
}

async function navigateToDeclaration(target: Target, title: string, detail: number) {
  const loc = target.location
  if (detail !== detailEpoch || !loc) return
  await navigateToLocation(
    { ...target, role: 'declaration' },
    { ...loc, role: loc.role ?? 'declaration' },
    title,
    detail,
  )
}

function inCommittedWindow(path: string, line0: number): boolean {
  return (
    currentPath === path &&
    line0 >= currentStartLine &&
    line0 < currentStartLine + view.state.doc.lines
  )
}

/** Scroll/select inside the already committed document and update the URL. */
function selectCommitted(path: string, line0: number, char0: number): boolean {
  if (!inCommittedWindow(path, line0)) return false
  // An explicit in-window reading navigation (Outline row, symbol target, ref
  // click) cancels any older pending deferred Find/symbol jump ownership.
  viewNavigationSeq += 1
  const line = view.state.doc.line(line0 - currentStartLine + 1)
  const pos = Math.min(line.from + char0, line.to)
  view.dispatch({
    selection: { anchor: pos },
    effects: EditorView.scrollIntoView(pos, { y: 'center' }),
  })
  recordState(fileUrlState(path, line0 + 1, char0 + 1), 'push')
  return true
}

async function navigateToTarget(target: Target, title: string, detail: number) {
  if (detail !== detailEpoch || !target.definition) {
    if (detail === detailEpoch && (target.definitions?.length ?? 0) > 1) {
      renderDefinitionChoices(target, title, detail)
    }
    return
  }
  await navigateToLocation(target, target.definition, title, detail)
}

function renderXref(res: XrefResponse, detail: number) {
  invalidateRelationshipsPanel()
  invalidateRefPreviewPanel()
  xrefEl.replaceChildren()
  xrefEl.scrollTop = 0
  const head = el('div', 'xref-def')
  const status = el('div', `xref-status status-${res.status}`)
  status.textContent =
    res.status.toUpperCase() +
    (res.via_reference ? ' · via reference' : '') +
    (res.candidates_truncated ? ' · candidates truncated' : '')
  head.appendChild(status)

  if (res.targets.length === 0) {
    xrefEl.appendChild(head)
    xrefEl.appendChild(
      el('div', 'xref-empty', 'No definition or candidate at this position.'),
    )
    return
  }

  // Ambiguous: the user picks a target; we never pick the first one silently.
  if (res.status === 'ambiguous') {
    head.appendChild(el('div', 'xref-title', `Choose a target (${res.targets.length})`))
    for (const t of res.targets) {
      const b = el('button', 'xref-target')
      const loc = t.definition
        ? `${t.definition.path}:${t.definition.start_line + 1}:${t.definition.start_character + 1} · definition`
        : t.location
          ? `${t.location.path}:${t.location.start_line + 1}:${t.location.start_character + 1} · ${t.role} (declaration)`
          : `external · ${t.scheme}:${t.raw_symbol}`
      b.append(
        el('span', 'xref-name', `${t.kind} ${t.name}`),
        el('span', 'xref-target-loc', loc),
      )
      const label = `${t.kind} ${t.name}`
      b.onclick = () => {
        if (t.definition) void navigateToTarget(t, label, detail)
        else if ((t.definitions?.length ?? 0) > 1) {
          renderDefinitionChoices(t, label, detail)
        } else if (t.location) {
          void navigateToDeclaration(t, label, detail)
        } else {
          if (detail !== detailEpoch) return
          invalidateRelationshipsPanel()
          invalidateRefPreviewPanel()
          xrefEl.replaceChildren()
          appendRelationshipsEntry(xrefEl, t.symbol_id, detail)
          appendRelationshipNeighborhoodEntry(xrefEl, t.symbol_id, detail)
          void loadRefs(t.symbol_id, label, detail)
        }
      }
      head.appendChild(b)
    }
    xrefEl.appendChild(head)
    return
  }

  const t = res.targets.find((candidate) => candidate.symbol_id === res.primary_symbol_id)
  if (!t) {
    head.appendChild(el('div', 'xref-title', 'Primary target unavailable'))
    head.appendChild(
      el(
        'div',
        'xref-empty',
        'The backend did not return the declared primary target; refusing to guess from display order.',
      ),
    )
    xrefEl.appendChild(head)
    return
  }
  if ((t.definitions?.length ?? 0) > 1) {
    renderDefinitionChoices(t, `${t.kind} ${t.name}`, detail)
    return
  }
  head.append(el('div', 'xref-name', `${t.kind} ${t.name}`))
  const targetLocation = t.definition
  if (targetLocation) {
    const loc = el('button', 'xref-loc', `${targetLocation.path}:${targetLocation.start_line + 1}:${targetLocation.start_character + 1}`)
    loc.onclick = () => void navigateToTarget(t, `${t.kind} ${t.name}`, detail)
    const row = el('div', 'xref-loc-row')
    row.appendChild(loc)
    row.appendChild(
      makeLocationPreviewButton(
        t,
        targetLocation,
        targetLocation.role ?? 'definition',
        detail,
        head,
      ),
    )
    head.appendChild(row)
  } else if (t.location) {
    head.appendChild(
      el('div', 'xref-target-loc', 'No definition in this snapshot; declaration available:'),
    )
    const loc = el(
      'button',
      'xref-loc',
      `${t.location.path}:${t.location.start_line + 1}:${t.location.start_character + 1}`,
    )
    loc.onclick = () => void navigateToDeclaration(t, `${t.kind} ${t.name}`, detail)
    const row = el('div', 'xref-loc-row')
    row.appendChild(loc)
    // This branch is the explicit "no definition; declaration available"
    // fallback. Never let a contradictory/missing stored role label it as a
    // definition in the preview marker or meta.
    const declarationRole =
      t.location.role && t.location.role !== 'definition'
        ? t.location.role
        : 'declaration'
    row.appendChild(
      makeLocationPreviewButton(
        t,
        t.location,
        declarationRole,
        detail,
        head,
      ),
    )
    head.appendChild(row)
  } else {
    head.appendChild(el('div', 'xref-target-loc', `external · ${t.scheme}:${t.raw_symbol}`))
  }
  appendRelationshipsEntry(head, t.symbol_id, detail)
  appendRelationshipNeighborhoodEntry(head, t.symbol_id, detail)
  xrefEl.appendChild(head)
  if (res.refs_for != null) void loadRefs(res.refs_for, '', detail)
}

type RefsFilterOrigin = string | null

interface RefsPageRequest {
  generation: number
  origin: RefsFilterOrigin
  exactPath: string | null
  offset: number
  cursor: string | null
  cursorMode: boolean
  append: boolean
}

interface RefsViewState {
  generation: number
  origin: RefsFilterOrigin
  exactPath: string | null
  offset: number
  cursor: string | null
  cursorMode: boolean
  consumedCursors: Set<string>
  seenOccurrences: Set<string>
  shown: number
  /** Cumulative returned-row evidence completeness for all accepted pages in
   * this filter generation; once false/missing it stays false until a new
   * filter intent creates a fresh generation. */
  rowsEvidenceComplete: boolean
  rowsEvidencePartialReason: string | null
  loading: boolean
}

interface RefsErrorInfo {
  message: string
  status: number | null
  code: string
  kind: string
}

function refsErrorInfo(
  error: unknown,
  origin: RefsFilterOrigin,
  exactPath: string | null = null,
): RefsErrorInfo {
  const filterSuffix =
    (origin == null ? '' : ` Requested origin filter: ${origin}.`) +
    (exactPath == null
      ? ''
      : ` Requested exact path filter (literal): ${JSON.stringify(exactPath)}.`)
  const exactUnavailableSuffix =
    exactPath == null
      ? ''
      : ' No implicit rebuild or fallback to unfiltered references was performed.'
  if (error instanceof SnapshotError) {
    if (error.code === 'refs_exact_path_unavailable') {
      return {
        status: error.status || 409,
        code: error.code,
        kind: 'refs_exact_path_unavailable',
        message:
          `Exact path references unavailable (409 ${error.code}): ${error.message}.` +
          exactUnavailableSuffix +
          filterSuffix,
      }
    }
    return {
      status: error.status || 409,
      code: error.code || 'snapshot_mismatch',
      kind: 'snapshot_mismatch',
      message:
        `Snapshot mismatch (${error.status || 409} ${error.code || 'snapshot_mismatch'}): ` +
        `${error.message}. No fallback to the current snapshot or default view was performed.` +
        filterSuffix,
    }
  }
  if (error instanceof ApiError) {
    const code = error.code || `http_${error.status}`
    if (error.status === 400) {
      return {
        status: 400,
        code,
        kind: 'bad_request',
        message: `References request rejected (HTTP 400 ${code}): ${error.message}. No fallback to the default view was performed.${filterSuffix}`,
      }
    }
    if (error.status === 409 && code === 'refs_exact_path_unavailable') {
      return {
        status: 409,
        code,
        kind: 'refs_exact_path_unavailable',
        message:
          `Exact path references unavailable (409 ${code}): ${error.message}.` +
          exactUnavailableSuffix +
          filterSuffix,
      }
    }
    if (error.status === 409) {
      return {
        status: 409,
        code,
        kind: 'snapshot_mismatch',
        message: `Snapshot mismatch (409 ${code}): ${error.message}. No fallback to the current snapshot or default view was performed.${filterSuffix}`,
      }
    }
    if (error.status === 503) {
      return {
        status: 503,
        code,
        kind: 'busy',
        message: `References service busy (HTTP 503 ${code}): ${error.message}. Retry the same captured filter request; no automatic retry or fallback was performed.${filterSuffix}`,
      }
    }
    return {
      status: error.status,
      code,
      kind: error.status >= 500 ? 'server_error' : 'request_failed',
      message: `Loading references failed (HTTP ${error.status} ${code}): ${error.message}${filterSuffix}`,
    }
  }
  return {
    status: null,
    code: 'request_failed',
    kind: 'request_failed',
    message: `Loading references failed: ${String(error)}${filterSuffix}`,
  }
}

interface RefOriginEvidenceInfo {
  requestedOrigin: RefsFilterOrigin
  origins: string[]
  evidenceEntries: unknown[] | null
  untargetedOrigins: string[]
  originsFieldMissingOrEmpty: boolean
  evidenceMissingOrEmpty: boolean
  evidenceFieldMalformed: boolean
  originsMalformedCount: number
  evidenceMalformedCount: number
  evidenceOriginsNotListed: boolean
  originsTruncated: boolean
  evidencePartial: boolean
  untargetedOriginsTruncated: boolean
  primaryIsFinal: boolean | null
  primaryConflict: boolean | null
  candidatesTruncated: boolean | null
  evidenceIncomplete: boolean
  l1Fallback: boolean
  l1FallbackIncomplete: boolean
  partialReasons: string[]
  originState: string
}

interface RefStringListInfo {
  items: string[]
  missingOrEmpty: boolean
  malformedCount: number
}

function refStringListInfo(value: unknown): RefStringListInfo {
  if (!Array.isArray(value)) {
    const missingOrEmpty = value === undefined || value === null
    return {
      items: [],
      missingOrEmpty,
      malformedCount: missingOrEmpty ? 0 : 1,
    }
  }
  const items: string[] = []
  const seen = new Set<string>()
  let malformedCount = 0
  for (const item of value) {
    if (typeof item === 'string' && item.length > 0) {
      if (!seen.has(item)) {
        seen.add(item)
        items.push(item)
      }
    } else {
      malformedCount += 1
    }
  }
  return {
    items,
    missingOrEmpty: value.length === 0,
    malformedCount,
  }
}

function refStringList(value: unknown): string[] {
  return refStringListInfo(value).items
}

function refEvidenceOrigin(entry: unknown): string | null {
  if (
    typeof entry !== 'object' ||
    entry === null ||
    Array.isArray(entry)
  ) {
    return null
  }
  const origin = (entry as Record<string, unknown>).origin
  return typeof origin === 'string' && origin.length > 0 ? origin : null
}

function refFlagOrNull(value: unknown): boolean | null {
  if (value === true) return true
  if (value === false) return false
  return null
}

function refFlagText(value: boolean | null): string {
  return value === null ? 'unknown' : value ? 'true' : 'false'
}

function refFieldText(value: unknown): string {
  if (value === undefined) return 'unknown'
  if (value === null) return 'null'
  if (typeof value === 'string') return value
  if (
    typeof value === 'number' ||
    typeof value === 'boolean' ||
    typeof value === 'bigint'
  ) {
    return String(value)
  }
  return 'unknown'
}

function refOriginEvidenceInfo(
  ref: RefLocation,
  requestedOrigin: RefsFilterOrigin,
): RefOriginEvidenceInfo {
  const originsInfo = refStringListInfo(ref.origins)
  const directOrigins = originsInfo.items
  const originsFieldMissingOrEmpty = originsInfo.missingOrEmpty
  const originsMalformedCount = originsInfo.malformedCount
  const evidenceEntries = Array.isArray(ref.evidence) ? ref.evidence : null
  const evidenceFieldMalformed =
    ref.evidence !== undefined &&
    ref.evidence !== null &&
    !Array.isArray(ref.evidence)
  const evidenceMissingOrEmpty =
    ref.evidence === undefined ||
    ref.evidence === null ||
    (Array.isArray(ref.evidence) && ref.evidence.length === 0)
  let evidenceMalformedCount = evidenceFieldMalformed ? 1 : 0
  const evidenceOrigins: string[] = []
  const seenEvidenceOrigins = new Set<string>()
  for (const entry of evidenceEntries ?? []) {
    const origin = refEvidenceOrigin(entry)
    if (origin === null) {
      evidenceMalformedCount += 1
      continue
    }
    if (!seenEvidenceOrigins.has(origin)) {
      seenEvidenceOrigins.add(origin)
      evidenceOrigins.push(origin)
    }
  }
  const originsTruncatedFlag = refFlagOrNull(ref.origins_truncated)
  const evidencePartialFlag = refFlagOrNull(ref.evidence_partial)
  const untargetedTruncatedFlag = refFlagOrNull(
    ref.untargeted_origins_truncated,
  )
  const primaryIsFinal = refFlagOrNull(ref.primary_is_final)
  const primaryConflict = refFlagOrNull(ref.primary_conflict)
  const candidatesTruncated = refFlagOrNull(ref.candidates_truncated)
  const originsTruncated = originsTruncatedFlag === true
  const evidencePartial = evidencePartialFlag === true
  const untargetedOriginsTruncated = untargetedTruncatedFlag === true
  const evidenceOriginsNotListed =
    directOrigins.length > 0 &&
    !originsTruncated &&
    evidenceOrigins.some((origin) => !directOrigins.includes(origin))
  // Known origins are the union of declared origins and explicit evidence
  // origins; a non-empty declared list must never hide another producer shown
  // by evidence[].
  const origins: string[] = []
  const seenOrigins = new Set<string>()
  for (const origin of [...directOrigins, ...evidenceOrigins]) {
    if (!seenOrigins.has(origin)) {
      seenOrigins.add(origin)
      origins.push(origin)
    }
  }
  const evidenceIncomplete =
    originsTruncated ||
    evidencePartial ||
    untargetedOriginsTruncated ||
    primaryIsFinal === false ||
    originsFieldMissingOrEmpty ||
    evidenceMissingOrEmpty ||
    originsMalformedCount > 0 ||
    evidenceMalformedCount > 0 ||
    evidenceOriginsNotListed
  const onlyKnownL1 =
    origins.length === 1 &&
    origins[0] === 'l1' &&
    !origins.some((origin) => origin !== 'l1')
  const l1Fallback =
    requestedOrigin != null &&
    requestedOrigin !== 'l1' &&
    onlyKnownL1
  const l1FallbackIncomplete = l1Fallback && evidenceIncomplete
  const partialReasons: string[] = []
  if (originsTruncated) partialReasons.push('origins_truncated=true')
  if (evidencePartial) partialReasons.push('evidence_partial=true')
  if (untargetedOriginsTruncated) {
    partialReasons.push('untargeted_origins_truncated=true')
  }
  if (primaryIsFinal === false) partialReasons.push('primary_is_final=false')
  if (originsFieldMissingOrEmpty) partialReasons.push('origins[] missing/empty')
  if (evidenceMissingOrEmpty) partialReasons.push('evidence[] missing/empty')
  if (originsMalformedCount > 0) {
    partialReasons.push('origins[] malformed entries')
  }
  if (evidenceMalformedCount > 0) {
    partialReasons.push('evidence[] malformed entries')
  }
  if (evidenceOriginsNotListed) {
    partialReasons.push('evidence origin(s) not listed in origins[]')
  }
  const originState =
    origins.length === 0
      ? 'unknown'
      : l1FallbackIncomplete
        ? 'l1_fallback_partial'
        : l1Fallback
          ? 'l1_fallback_only'
          : evidenceIncomplete
            ? 'known_partial'
            : 'known'
  return {
    requestedOrigin,
    origins,
    evidenceEntries,
    untargetedOrigins: refStringList(ref.untargeted_origins),
    originsFieldMissingOrEmpty,
    evidenceMissingOrEmpty,
    evidenceFieldMalformed,
    originsMalformedCount,
    evidenceMalformedCount,
    evidenceOriginsNotListed,
    originsTruncated,
    evidencePartial,
    untargetedOriginsTruncated,
    primaryIsFinal,
    primaryConflict,
    candidatesTruncated,
    evidenceIncomplete,
    l1Fallback,
    l1FallbackIncomplete,
    partialReasons,
    originState,
  }
}

function buildRefEvidenceDetailsBody(
  ref: RefLocation,
  info: RefOriginEvidenceInfo,
): HTMLElement {
  const detailBody = el('div', 'xref-ref-evidence-body')
  const originsDetail = el('div', 'xref-ref-evidence-line')
  originsDetail.append('Known origins: ')
  if (info.origins.length > 0) {
    info.origins.forEach((origin, index) => {
      if (index > 0) originsDetail.append(' · ')
      const value = el('span', 'xref-ref-evidence-origin', origin)
      value.dataset.origin = origin
      originsDetail.appendChild(value)
    })
  } else {
    originsDetail.append('unknown')
  }
  detailBody.appendChild(originsDetail)
  detailBody.appendChild(
    el(
      'div',
      'xref-ref-evidence-line',
      `evidence[]: ${
        info.evidenceEntries === null
          ? info.evidenceFieldMalformed
            ? 'unknown (malformed)'
            : 'unknown (missing)'
          : info.evidenceEntries.length === 0
            ? 'unknown (empty)'
            : `${info.evidenceEntries.length} entries`
      }`,
    ),
  )
  if (info.evidenceEntries !== null) {
    info.evidenceEntries.forEach((entry, index) => {
      const item = el('div', 'xref-ref-evidence-item')
      if (
        typeof entry === 'object' &&
        entry !== null &&
        !Array.isArray(entry)
      ) {
        const record = entry as Record<string, unknown>
        const origin = refEvidenceOrigin(entry)
        if (origin !== null) item.dataset.evidenceOrigin = origin
        item.textContent =
          `[${index + 1}] origin: ${refFieldText(record.origin)}` +
          (origin === null ? ' (malformed)' : '') +
          ` · relation: ${refFieldText(record.relation)}` +
          ` · status: ${refFieldText(record.status)}` +
          ` · confidence: ${refFieldText(record.confidence)}` +
          ` · confidence_scope: ${refFieldText(record.confidence_scope)}` +
          ` · target: ${refFieldText(record.target_symbol_id)}` +
          ` · raw target: ${refFieldText(record.raw_target_symbol_id)}` +
          ` · rank: ${refFieldText(record.rank)}` +
          ` · via_alias: ${refFieldText(record.via_alias)}`
      } else {
        item.textContent = `[${index + 1}] evidence entry unknown/malformed`
      }
      detailBody.appendChild(item)
    })
  }
  if (info.originsMalformedCount > 0 || info.evidenceMalformedCount > 0) {
    detailBody.appendChild(
      el(
        'div',
        'xref-ref-evidence-line xref-ref-evidence-malformed',
        `malformed entries: origins[]=${info.originsMalformedCount}` +
          ` · evidence[]=${info.evidenceMalformedCount}`,
      ),
    )
  }
  if (info.evidenceOriginsNotListed) {
    detailBody.appendChild(
      el(
        'div',
        'xref-ref-evidence-line xref-ref-evidence-inconsistent',
        'inconsistent: evidence origin(s) not listed in origins[]',
      ),
    )
  }
  const untargetedLine = el('div', 'xref-ref-evidence-line')
  untargetedLine.append('Untargeted origins: ')
  if (info.untargetedOrigins.length > 0) {
    info.untargetedOrigins.forEach((origin, index) => {
      if (index > 0) untargetedLine.append(' · ')
      const value = el('span', 'xref-ref-evidence-untargeted-origin', origin)
      value.dataset.origin = origin
      untargetedLine.appendChild(value)
    })
  } else {
    untargetedLine.append('unknown')
  }
  if (info.untargetedOriginsTruncated) {
    untargetedLine.append(' (truncated; not exhaustive)')
  }
  detailBody.appendChild(untargetedLine)
  detailBody.appendChild(
    el(
      'div',
      'xref-ref-evidence-line',
      `flags: evidence_partial=${refFlagText(refFlagOrNull(ref.evidence_partial))}` +
        ` · origins_truncated=${refFlagText(refFlagOrNull(ref.origins_truncated))}` +
        ` · untargeted_origins_truncated=${refFlagText(refFlagOrNull(ref.untargeted_origins_truncated))}` +
        ` · primary_is_final=${refFlagText(info.primaryIsFinal)}` +
        ` · primary_conflict=${refFlagText(info.primaryConflict)}` +
        ` · candidates_truncated=${refFlagText(info.candidatesTruncated)}`,
    ),
  )
  if (typeof ref.partial_reason === 'string' && ref.partial_reason.length > 0) {
    detailBody.appendChild(
      el(
        'div',
        'xref-ref-evidence-line xref-ref-evidence-partial-reason',
        `partial_reason: ${ref.partial_reason}`,
      ),
    )
  }
  detailBody.appendChild(
    el(
      'div',
      'xref-ref-evidence-line xref-ref-evidence-note',
      'Missing or empty fields are unknown; origin/evidence data may not be exhaustive.',
    ),
  )
  return detailBody
}

function buildRefOriginEvidenceBlock(
  ref: RefLocation,
  requestedOrigin: RefsFilterOrigin,
): HTMLElement {
  const info = refOriginEvidenceInfo(ref, requestedOrigin)
  const block = el('div', 'xref-ref-origin-block')
  block.dataset.originState = info.originState
  block.dataset.filterOrigin = requestedOrigin ?? ''
  const originsLine = el('div', 'xref-ref-origins')
  originsLine.dataset.originState = info.originState
  originsLine.appendChild(el('span', 'xref-ref-origin-label', 'Origins: '))
  if (info.origins.length > 0) {
    for (const origin of info.origins) {
      const chip = el('span', 'xref-ref-origin-chip', origin)
      chip.dataset.origin = origin
      originsLine.appendChild(chip)
    }
  } else {
    originsLine.appendChild(
      el(
        'span',
        'xref-ref-origin-unknown',
        info.originsMalformedCount > 0 || info.evidenceMalformedCount > 0
          ? 'unknown (response field missing, empty or malformed; not exhaustive)'
          : 'unknown (response field missing or empty; not exhaustive)',
      ),
    )
  }
  if (info.l1Fallback) {
    const fallback = el(
      'span',
      'xref-ref-origin-fallback',
      info.l1FallbackIncomplete
        ? 'L1 fallback · known l1, full origin evidence unknown'
        : `L1 fallback · only l1 evidence (requested origin: ${requestedOrigin})`,
    )
    fallback.dataset.fallbackKind = info.l1FallbackIncomplete
      ? 'partial'
      : 'only-l1'
    originsLine.appendChild(fallback)
  }
  if (info.evidenceIncomplete && info.origins.length > 0) {
    const partialText = info.l1FallbackIncomplete
      ? `Origin evidence incomplete (${info.partialReasons.join(', ')}); known l1, full origins unknown`
      : `Origin evidence incomplete (${info.partialReasons.join(', ')}); known origins may not be exhaustive`
    originsLine.appendChild(el('span', 'xref-ref-origin-partial', partialText))
  }
  block.appendChild(originsLine)

  const details = el('details', 'xref-ref-evidence')
  details.dataset.originState = info.originState
  const summary = el('summary', 'xref-ref-evidence-summary', 'Evidence')
  details.appendChild(summary)
  // Keep collapsed rows lightweight (deep refs lists can contain >10k rows):
  // build the raw evidence body only when the user expands this row.
  let detailBody: HTMLElement | null = null
  const ensureDetailBody = () => {
    if (detailBody !== null) return
    detailBody = buildRefEvidenceDetailsBody(ref, info)
    details.appendChild(detailBody)
  }
  details.addEventListener('toggle', () => {
    if (details.open) ensureDetailBody()
  })
  summary.addEventListener('click', () => {
    queueMicrotask(() => {
      if (details.open) ensureDetailBody()
    })
  })
  block.appendChild(details)
  return block
}

async function loadRefs(symbolId: number, title: string, detail = detailEpoch) {
  if (detail !== detailEpoch) return
  invalidateRelationshipsPanel()
  invalidateRefPreviewPanel()
  const pinnedSnapshot = snapshotId
  const requestEpoch = viewEpoch
  const box = el('div', 'xref-refs')
  box.dataset.symbolId = String(symbolId)
  box.dataset.snapshotId = pinnedSnapshot
  const head = el('div', 'xref-title', title || 'References')
  const knownOrigins = knownOriginsForSnapshot(pinnedSnapshot)
  const hasCoverageMetadata =
    snapshotCoverageOrigins.snapshot === pinnedSnapshot &&
    snapshotCoverageOrigins.origins.length > 0
  const filterBox = el('div', 'xref-refs-filter')
  const originLabel = el('label', 'xref-refs-origin-label')
  originLabel.append('Reference origin filter ')
  const originSelect = el('select', 'xref-refs-origin-select')
  originSelect.setAttribute('aria-label', 'Reference origin filter')
  const defaultOption = el('option')
  defaultOption.value = ''
  defaultOption.textContent = 'Default merged view (all origins)'
  originSelect.appendChild(defaultOption)
  for (const origin of knownOrigins) {
    const option = el('option')
    option.value = origin
    option.textContent =
      origin === 'l1' ? 'Origin: l1 (baseline L1)' : `Origin: ${origin}`
    originSelect.appendChild(option)
  }
  originLabel.appendChild(originSelect)
  filterBox.appendChild(originLabel)
  const applyButton = el(
    'button',
    'file-link xref-refs-origin-apply',
    'Apply origin filter',
  )
  applyButton.type = 'button'
  applyButton.setAttribute('aria-label', 'Apply reference origin filter')
  filterBox.appendChild(applyButton)
  filterBox.appendChild(
    el(
      'div',
      'xref-refs-origin-note',
      hasCoverageMetadata
        ? 'Known origins for this pinned snapshot come from stats coverage plus baseline l1; this list is not a complete producer inventory.'
        : 'Known origins for this pinned snapshot: baseline l1 only (no stats coverage origins advertised); this list is not a complete producer inventory.',
    ),
  )
  const pathLabel = el('label', 'xref-refs-path-label')
  pathLabel.append('Exact file path (literal) ')
  const pathInput = document.createElement('input')
  pathInput.type = 'text'
  pathInput.className = 'xref-refs-path-input'
  pathInput.id = `xref-refs-path-${symbolId}-${Math.random().toString(36).slice(2, 8)}`
  pathInput.setAttribute('aria-label', 'Exact reference file path')
  pathInput.placeholder = 'src/file.c (literal; not trimmed)'
  pathInput.autocomplete = 'off'
  pathInput.spellcheck = false
  pathLabel.appendChild(pathInput)
  const pathApplyButton = el(
    'button',
    'file-link xref-refs-path-apply',
    'Apply exact path',
  )
  pathApplyButton.type = 'button'
  pathApplyButton.setAttribute('aria-label', 'Apply exact reference path filter')
  const pathClearButton = el(
    'button',
    'file-link xref-refs-path-clear',
    'Clear exact path',
  )
  pathClearButton.type = 'button'
  pathClearButton.setAttribute('aria-label', 'Clear exact reference path filter')
  const pathActions = el('div', 'xref-refs-path-actions')
  pathActions.append(pathApplyButton, pathClearButton)
  const pathNote = el(
    'div',
    'xref-refs-path-note',
    refsExactPathCapability
      ? 'Literal index-relative path sent as typed (no trim, case or NFC/NFD normalization). Empty or whitespace-only values are rejected; use Clear exact path to remove the filter.'
      : 'Exact path filter unavailable on this server: features.refs_exact_path is not advertised; no request is sent and no fallback is performed.',
  )
  pathNote.dataset.capability = refsExactPathCapability ? 'available' : 'unavailable'
  filterBox.appendChild(pathLabel)
  filterBox.appendChild(pathActions)
  filterBox.appendChild(pathNote)
  const currentFilter = el('div', 'xref-refs-filter-current')
  currentFilter.setAttribute('role', 'status')
  filterBox.appendChild(currentFilter)
  const jumpPaginationButton = el(
    'button',
    'file-link xref-refs-jump-pagination',
    'Jump to pagination',
  )
  jumpPaginationButton.type = 'button'
  jumpPaginationButton.setAttribute(
    'aria-label',
    'Jump to references pagination control',
  )
  const jumpFirstButton = el(
    'button',
    'file-link xref-refs-jump-first',
    'First reference row',
  )
  jumpFirstButton.type = 'button'
  jumpFirstButton.setAttribute('aria-label', 'Jump to first reference row')
  const jumpControls = el('div', 'xref-refs-jump-controls')
  jumpControls.setAttribute('role', 'group')
  jumpControls.setAttribute('aria-label', 'Reference list navigation')
  jumpControls.append(jumpPaginationButton, jumpFirstButton)
  filterBox.appendChild(jumpControls)
  const paginationStatus = el('div', 'xref-refs-pagination-status')
  paginationStatus.setAttribute('role', 'status')
  paginationStatus.tabIndex = -1
  paginationStatus.id = `xref-refs-pagination-status-${symbolId}-${Math.random().toString(36).slice(2, 8)}`
  jumpPaginationButton.setAttribute('aria-describedby', paginationStatus.id)
  const jumpHeaderButton = el(
    'button',
    'file-link xref-refs-jump-header',
    'Back to references header',
  )
  jumpHeaderButton.type = 'button'
  jumpHeaderButton.setAttribute('aria-label', 'Back to references header')
  const paginationFooter = el('div', 'xref-refs-pagination-footer')
  paginationFooter.setAttribute('role', 'group')
  paginationFooter.setAttribute('aria-label', 'References pagination')
  paginationFooter.append(paginationStatus, jumpHeaderButton)
  const body = el('div', 'xref-refs-body')
  box.append(filterBox, head, body, paginationFooter)
  xrefEl.appendChild(box)

  let generationSeq = 0
  let activeView: RefsViewState | null = null
  let errorEl: HTMLElement | null = null
  let pathImeComposing = false
  const setPaginationState = (state: string, text: string) => {
    paginationStatus.dataset.paginationState = state
    paginationStatus.textContent = text
  }
  setPaginationState(
    'loading',
    'References pagination: loading references…',
  )
  const clearError = () => {
    errorEl?.remove()
    errorEl = null
  }
  const isCurrentView = (generation: number) =>
    detail === detailEpoch &&
    requestEpoch === viewEpoch &&
    box.isConnected &&
    activeView?.generation === generation
  const filterModeLabel = (
    origin: RefsFilterOrigin,
    exactPath: string | null,
  ) =>
    exactPath == null
      ? origin == null
        ? 'default'
        : 'origin'
      : origin == null
        ? 'exact_path'
        : 'origin_exact_path'
  const setFilterPresentation = (
    origin: RefsFilterOrigin,
    exactPath: string | null,
  ) => {
    const mode = filterModeLabel(origin, exactPath)
    box.dataset.filterMode = mode
    currentFilter.dataset.filterMode = mode
    if (origin == null) delete box.dataset.filterOrigin
    else box.dataset.filterOrigin = origin
    if (origin == null) delete currentFilter.dataset.filterOrigin
    else currentFilter.dataset.filterOrigin = origin
    if (exactPath == null) {
      delete box.dataset.filterExactPath
      delete currentFilter.dataset.filterExactPath
    } else {
      box.dataset.filterExactPath = exactPath
      currentFilter.dataset.filterExactPath = exactPath
    }
    const originText =
      origin == null
        ? 'Default merged view (all origins)'
        : `origin ${origin}`
    const pathText =
      exactPath == null ? '' : ` · exact path ${JSON.stringify(exactPath)}`
    currentFilter.textContent =
      `Current filter: ${originText}${pathText}`
    pathClearButton.disabled = exactPath == null
  }
  const showError = (info: RefsErrorInfo, retrySpec: RefsPageRequest | null) => {
    clearError()
    const err = el('div', 'error xref-refs-error', info.message)
    err.setAttribute('role', 'alert')
    err.dataset.errorKind = info.kind
    err.dataset.errorCode = info.code
    if (info.status != null) err.dataset.httpStatus = String(info.status)
    const origin =
      retrySpec != null ? retrySpec.origin : (activeView?.origin ?? null)
    const exactPath =
      retrySpec != null
        ? retrySpec.exactPath
        : (activeView?.exactPath ?? null)
    err.dataset.filterMode = filterModeLabel(origin, exactPath)
    if (origin != null) err.dataset.filterOrigin = origin
    if (exactPath != null) err.dataset.filterExactPath = exactPath
    if (retrySpec != null) {
      const retry = el('button', 'file-link xref-refs-retry', 'Retry')
      retry.type = 'button'
      retry.onclick = () => {
        if (!isCurrentView(retrySpec.generation)) return
        if (activeView?.loading) return
        if (document.activeElement === retry) {
          if (retrySpec.exactPath != null) pathApplyButton.focus()
          else applyButton.focus()
        }
        void execute(retrySpec)
      }
      err.appendChild(retry)
    }
    if (retrySpec != null) {
      setPaginationState(
        'error',
        'References pagination: request failed; retry is available.',
      )
    } else {
      setPaginationState(
        'error',
        'References pagination: error shown; no pagination retry available.',
      )
    }
    body.appendChild(err)
    errorEl = err
  }
  // Focus-only list shortcuts: they never trigger requests or change results.
  jumpPaginationButton.onclick = () => {
    if (detail !== detailEpoch || requestEpoch !== viewEpoch) return
    if (!box.isConnected) return
    if (activeView?.loading) {
      jumpPaginationButton.focus()
      return
    }
    const retry = body.querySelector<HTMLButtonElement>('.xref-refs-retry')
    if (retry && retry.isConnected && !retry.disabled) {
      retry.focus()
      return
    }
    const more = body.querySelector<HTMLButtonElement>('.xref-refs-more')
    if (
      more &&
      more.isConnected &&
      !more.disabled &&
      more.getAttribute('aria-disabled') !== 'true'
    ) {
      more.focus()
      return
    }
    const state = paginationStatus.dataset.paginationState
    if (
      state === 'terminal' ||
      state === 'limit' ||
      state === 'empty' ||
      state === 'error'
    ) {
      paginationStatus.focus()
      return
    }
    jumpPaginationButton.focus()
  }
  jumpFirstButton.onclick = () => {
    if (detail !== detailEpoch || requestEpoch !== viewEpoch) return
    if (!box.isConnected) return
    const firstRow = body.querySelector<HTMLButtonElement>(
      '.xref-ref-row .xref-ref',
    )
    if (firstRow && firstRow.isConnected && !firstRow.disabled) {
      firstRow.focus()
      return
    }
    jumpFirstButton.focus()
  }
  jumpHeaderButton.onclick = () => {
    if (detail !== detailEpoch || requestEpoch !== viewEpoch) return
    if (!box.isConnected) return
    jumpPaginationButton.focus()
  }
  const buildUrl = (spec: RefsPageRequest) => {
    if (spec.exactPath != null) {
      let url =
        `/api/v1/refs?symbol_id=${symbolId}&limit=200` +
        `&snapshot_id=${qs(pinnedSnapshot)}` +
        `&exact_path=${qs(spec.exactPath)}`
      if (spec.origin != null) url += `&origin=${qs(spec.origin)}`
      if (spec.cursor != null) url += `&cursor=${qs(spec.cursor)}`
      return url
    }
    const pageParam =
      spec.cursor != null
        ? `cursor=${qs(spec.cursor)}`
        : `offset=${spec.offset}`
    let url = `/api/v1/refs?symbol_id=${symbolId}&limit=200&${pageParam}`
    if (spec.origin != null) url += `&origin=${qs(spec.origin)}`
    if (pinnedSnapshot) url += `&snapshot_id=${qs(pinnedSnapshot)}`
    return url
  }
  const makeSpec = (
    view: RefsViewState,
    append: boolean,
  ): RefsPageRequest => ({
    generation: view.generation,
    origin: view.origin,
    exactPath: view.exactPath,
    offset: view.offset,
    cursor: view.cursor,
    cursorMode: view.cursorMode,
    append,
  })
  const loadingText = (spec: RefsPageRequest) => {
    if (spec.exactPath != null) {
      return (
        `Loading references for exact path ${JSON.stringify(spec.exactPath)}` +
        `${spec.origin == null ? '' : ` and origin ${spec.origin}`}…`
      )
    }
    return spec.origin == null
      ? 'Loading references…'
      : `Loading references for origin ${spec.origin}…`
  }
  const showProtocolError = (
    message: string,
    code: string,
    focusedMore: HTMLButtonElement | null,
  ) => {
    body.querySelector('.loading')?.remove()
    const hadMoreFocus =
      focusedMore != null && document.activeElement === focusedMore
    focusedMore?.remove()
    showError(
      {
        message,
        status: null,
        code,
        kind: 'protocol',
      },
      null,
    )
    if (hadMoreFocus && paginationStatus.isConnected) {
      paginationStatus.focus()
    }
  }
  const execute = async (spec: RefsPageRequest) => {
    const view = activeView
    if (
      !view ||
      view.generation !== spec.generation ||
      detail !== detailEpoch ||
      requestEpoch !== viewEpoch ||
      !box.isConnected
    ) {
      return
    }
    if (view.loading) return
    if (spec.cursor != null && view.consumedCursors.has(spec.cursor)) {
      showProtocolError(
        'Reference cursor loop detected; keeping the results already shown.',
        'cursor_loop',
        body.querySelector<HTMLButtonElement>('.xref-refs-more'),
      )
      return
    }
    invalidateRefPreviewPanel()
    view.loading = true
    clearError()
    setPaginationState(
      'loading',
      spec.append
        ? 'References pagination: loading the next page…'
        : 'References pagination: loading references…',
    )
    body.querySelector('.loading')?.remove()
    const oldMore = body.querySelector<HTMLButtonElement>('.xref-refs-more')
    if (oldMore) {
      oldMore.setAttribute('aria-disabled', 'true')
      oldMore.setAttribute('aria-busy', 'true')
      oldMore.textContent = 'Loading…'
    }
    if (!spec.append && body.querySelector('.loading') == null) {
      const loading = el('div', 'loading', loadingText(spec))
      loading.setAttribute('role', 'status')
      body.appendChild(loading)
    }
    try {
      const res = await api<RefsResponse>(buildUrl(spec), {
        expectedSnapshot: pinnedSnapshot,
      })
      if (!isCurrentView(spec.generation)) return
      if (spec.exactPath != null) {
        if (
          typeof res.exact_path !== 'string' ||
          res.exact_path !== spec.exactPath
        ) {
          showProtocolError(
            'Exact path response did not echo the requested literal exact_path; keeping the results already shown.',
            'exact_path_mismatch',
            oldMore,
          )
          return
        }
        if (
          typeof res.terminal !== 'boolean' ||
          typeof res.complete !== 'boolean' ||
          res.terminal !== res.complete
        ) {
          showProtocolError(
            'Exact path response is missing consistent terminal/complete flags; keeping the results already shown.',
            'exact_terminal_invalid',
            oldMore,
          )
          return
        }
      }
      const validation = validateCursorPage(
        {
          consumed: view.consumedCursors,
          cursorMode: view.cursorMode,
          offset: view.offset,
        },
        res,
        {
          cursorOnly: spec.exactPath != null,
          requestedCursor: spec.cursor,
        },
      )
      if (!validation.ok) {
        showProtocolError(
          validation.reason === 'loop' ||
            validation.reason === 'missing_cursor'
            ? 'Reference cursor protocol is inconsistent; keeping the results already shown.'
            : 'Reference pagination is inconsistent; keeping the results already shown.',
          'pagination_inconsistent',
          oldMore,
        )
        return
      }
      const nextCursor = validation.nextCursor
      const next = validation.next
      const newKeys = res.references.map(referenceOccurrenceKey)
      if (
        new Set(newKeys).size !== newKeys.length ||
        newKeys.some((key) => view.seenOccurrences.has(key))
      ) {
        showProtocolError(
          'Reference pagination repeated an occurrence; keeping the results already shown.',
          'duplicate_occurrence',
          oldMore,
        )
        return
      }
      if (spec.exactPath != null) {
        const pageRowsEvidenceComplete = res.evidence_complete === true
        if (!pageRowsEvidenceComplete) {
          view.rowsEvidenceComplete = false
          if (
            view.rowsEvidencePartialReason == null &&
            typeof res.partial_reason === 'string' &&
            res.partial_reason.length > 0
          ) {
            view.rowsEvidencePartialReason = res.partial_reason
          }
        }
      }
      if (spec.cursor != null) view.consumedCursors.add(spec.cursor)
      body.querySelector('.loading')?.remove()
      const oldMoreHadFocus =
        oldMore != null && document.activeElement === oldMore
      oldMore?.remove()
      if (!spec.append) body.replaceChildren()
      for (const old of body.querySelectorAll(
        '.xref-empty, .xref-refs-partial-note, .xref-refs-enumeration-status',
      )) {
        old.remove()
      }
      view.shown += res.references.length
      for (const key of newKeys) view.seenOccurrences.add(key)
      head.textContent = `${title || 'References'} (${view.shown}${res.complete ? '' : '+'})`
      for (const r of res.references) {
        const refRow = el('div', 'xref-ref-row')
        const b = el('button', 'xref-ref')
        b.append(
          el(
            'span',
            'xref-ref-loc',
            `${r.path}:${r.start_line + 1}:${r.start_character + 1}`,
          ),
          el(
            'span',
            'xref-ref-kind',
            `${r.kind}${r.status ? ` · ${r.status}` : ''}${r.confidence ? ` · ${r.confidence}` : ''}${r.confidence_scope === 'import' ? ' · import' : ''}`,
          ),
        )
        if (
          r.evidence_partial ||
          r.origins_truncated ||
          r.untargeted_origins_truncated
        ) {
          b.appendChild(
            el(
              'span',
              'xref-ref-partial',
              r.partial_reason ?? 'partial evidence',
            ),
          )
        }
        b.onclick = () => {
          if (detail !== detailEpoch) return
          if (selectCommitted(r.path, r.start_line, r.start_character)) return
          void openFile(r.path, r.start_line, undefined, {
            recordChar: r.start_character,
          })
        }
        const preview = el(
          'button',
          'file-link xref-ref-preview-open',
          'Preview',
        )
        preview.type = 'button'
        preview.dataset.refPath = r.path
        preview.dataset.refLine = String(r.start_line)
        preview.dataset.refCharacter = String(r.start_character)
        preview.dataset.occurrenceKey = referenceOccurrenceKey(r)
        preview.setAttribute(
          'aria-label',
          `Preview source at ${r.path} line ${r.start_line + 1} in pinned snapshot`,
        )
        preview.onclick = (event) => {
          if (detail !== detailEpoch || !box.isConnected) return
          void openRefPreview(
            r,
            symbolId,
            detail,
            preview,
            box,
            event.detail === 0,
          )
        }
        const rowMain = el('div', 'xref-ref-row-main')
        rowMain.append(b, preview)
        refRow.appendChild(rowMain)
        refRow.appendChild(buildRefOriginEvidenceBlock(r, spec.origin))
        body.appendChild(refRow)
      }
      if (res.references.length === 0 && view.shown === 0) {
        if (spec.exactPath != null) {
          const scope = `exact path ${JSON.stringify(spec.exactPath)}${spec.origin == null ? '' : ` with origin ${spec.origin}`}`
          if (res.complete === true) {
            const empty = el(
              'div',
              'xref-empty xref-refs-empty',
              `No semantic references visible for ${scope} in this pinned snapshot. This is a complete empty result; no fallback and no live worktree or HEAD read was performed.`,
            )
            empty.dataset.filterExactPath = spec.exactPath
            if (spec.origin != null) empty.dataset.filterOrigin = spec.origin
            body.appendChild(empty)
          } else {
            const empty = el(
              'div',
              'xref-empty xref-refs-partial-empty',
              `No references returned on this page for ${scope}; the result is incomplete, not a complete empty result.`,
            )
            empty.dataset.filterExactPath = spec.exactPath
            if (spec.origin != null) empty.dataset.filterOrigin = spec.origin
            body.appendChild(empty)
          }
        } else if (spec.origin == null) {
          body.appendChild(
            el(
              'div',
              'xref-empty',
              'No semantic references found. Text mentions are not counted as references.',
            ),
          )
        } else if (res.complete) {
          const empty = el(
            'div',
            'xref-empty xref-refs-empty',
            `No semantic references visible for origin ${spec.origin} in this pinned snapshot. This is a complete empty result; no fallback to the default view was performed.`,
          )
          empty.dataset.filterOrigin = spec.origin
          body.appendChild(empty)
        } else {
          const empty = el(
            'div',
            'xref-empty xref-refs-partial-empty',
            `No references returned on this page for origin ${spec.origin}; the result is incomplete, not a complete empty result.`,
          )
          empty.dataset.filterOrigin = spec.origin
          body.appendChild(empty)
        }
      }
      if (spec.exactPath != null) {
        const enumerationComplete =
          res.complete === true && res.terminal === true
        const rowsEvidenceComplete = view.rowsEvidenceComplete
        const enumerationStatus = el(
          'div',
          'xref-refs-enumeration-status',
          `Occurrence enumeration: ${enumerationComplete ? 'complete' : 'not complete'}` +
            ` · returned-row evidence: ${rowsEvidenceComplete ? 'complete' : 'partial or unknown'}` +
            `${typeof res.partial_reason === 'string' && res.partial_reason.length > 0 ? ` · ${res.partial_reason}` : ''}`,
        )
        enumerationStatus.setAttribute('role', 'status')
        enumerationStatus.dataset.enumerationComplete = String(enumerationComplete)
        enumerationStatus.dataset.evidenceComplete = String(rowsEvidenceComplete)
        enumerationStatus.dataset.filterExactPath = spec.exactPath
        if (spec.origin != null) {
          enumerationStatus.dataset.filterOrigin = spec.origin
        }
        body.appendChild(enumerationStatus)
        if (!rowsEvidenceComplete) {
          const partialNote = el(
            'div',
            'xref-refs-partial-note',
            `Partial evidence for returned rows${spec.origin == null ? '' : ` for origin ${spec.origin}`}: ${view.rowsEvidencePartialReason ?? res.partial_reason ?? 'evidence_complete is false or missing; returned-row evidence is incomplete.'}`,
          )
          partialNote.setAttribute('role', 'status')
          partialNote.dataset.filterExactPath = spec.exactPath
          if (spec.origin != null) {
            partialNote.dataset.filterOrigin = spec.origin
          }
          body.appendChild(partialNote)
        }
      } else {
        const pagePartial =
          res.evidence_budget_reached === true ||
          res.evidence_complete === false ||
          (typeof res.partial_reason === 'string' &&
            res.partial_reason.length > 0)
        if (pagePartial) {
          const partialNote = el(
            'div',
            'xref-refs-partial-note',
            `Partial evidence${spec.origin == null ? '' : ` for origin ${spec.origin}`}: ${res.partial_reason ?? 'some evidence is incomplete; this page is not a complete evidence result.'}`,
          )
          partialNote.setAttribute('role', 'status')
          body.appendChild(partialNote)
        }
      }
      if (next != null) {
        const more = el(
          'button',
          'file-link xref-refs-more',
          'Load more references',
        )
        more.type = 'button'
        more.dataset.filterMode = filterModeLabel(spec.origin, spec.exactPath)
        if (spec.origin != null) more.dataset.filterOrigin = spec.origin
        if (spec.exactPath != null) {
          more.dataset.filterExactPath = spec.exactPath
        }
        more.onclick = () => {
          const current = activeView
          if (
            !current ||
            current.generation !== spec.generation ||
            current.loading
          ) {
            return
          }
          void execute(makeSpec(current, true))
        }
        body.appendChild(more)
        if (oldMoreHadFocus) more.focus()
      } else if (!res.complete) {
        body.appendChild(
          el(
            'div',
            'xref-empty',
            spec.exactPath != null
              ? `Reference limit reached for exact path ${JSON.stringify(spec.exactPath)}; select a narrower symbol.`
              : spec.origin == null
                ? 'Reference limit reached; select a narrower symbol.'
                : `Reference limit reached for origin ${spec.origin}; select a narrower symbol.`,
          ),
        )
        if (oldMoreHadFocus) {
          ;(spec.exactPath != null ? pathApplyButton : applyButton).focus()
        }
      } else if (oldMoreHadFocus) {
        ;(spec.exactPath != null ? pathApplyButton : applyButton).focus()
      }
      if (next != null) {
        setPaginationState(
          'more',
          'References pagination: more references available.',
        )
      } else if (!res.complete) {
        setPaginationState(
          'limit',
          'References pagination: reference limit reached; no continuation available.',
        )
      } else if (res.references.length === 0 && view.shown === 0) {
        setPaginationState(
          'empty',
          'References pagination: no references returned.',
        )
      } else {
        setPaginationState(
          'terminal',
          'References pagination: terminal page loaded; no more references.',
        )
      }
      if (nextCursor != null) {
        view.cursorMode = true
        view.cursor = nextCursor
      } else if (view.cursorMode) {
        view.cursor = null
      } else if (typeof next === 'number') {
        view.offset = next
      }
    } catch (e) {
      if (!isCurrentView(spec.generation)) return
      body.querySelector('.loading')?.remove()
      if (
        isSnapshotError(e) &&
        !(
          e instanceof SnapshotError &&
          e.code === 'refs_exact_path_unavailable'
        )
      ) {
        showSnapshotError(e)
      }
      showError(refsErrorInfo(e, spec.origin, spec.exactPath), spec)
    } finally {
      view.loading = false
      if (oldMore?.isConnected && isCurrentView(spec.generation)) {
        oldMore.removeAttribute('aria-disabled')
        oldMore.removeAttribute('aria-busy')
        oldMore.textContent = 'Load more references'
      }
    }
  }
  const switchFilter = (
    nextOrigin: RefsFilterOrigin,
    nextExactPath: string | null,
  ): Promise<void> => {
    const nextGeneration = ++generationSeq
    const view: RefsViewState = {
      generation: nextGeneration,
      origin: nextOrigin,
      exactPath: nextExactPath,
      offset: 0,
      cursor: null,
      cursorMode: false,
      consumedCursors: new Set(),
      seenOccurrences: new Set(),
      shown: 0,
      rowsEvidenceComplete: true,
      rowsEvidencePartialReason: null,
      loading: false,
    }
    activeView = view
    const previewHadFocus = !!(
      refPreviewPanel?.panel &&
      refPreviewPanel.panel.contains(document.activeElement)
    )
    invalidateRefPreviewPanel()
    body.replaceChildren()
    clearError()
    head.textContent = title || 'References'
    originSelect.value = nextOrigin ?? ''
    pathInput.value = nextExactPath ?? ''
    setFilterPresentation(nextOrigin, nextExactPath)
    setPaginationState(
      'loading',
      'References pagination: loading references…',
    )
    const spec = makeSpec(view, false)
    const loading = el('div', 'loading', loadingText(spec))
    loading.setAttribute('role', 'status')
    body.appendChild(loading)
    const applyFocus =
      nextExactPath != null ? pathApplyButton : applyButton
    if (previewHadFocus && applyFocus.isConnected) applyFocus.focus()
    return execute(spec)
  }

  const applyExactPath = () => {
    if (detail !== detailEpoch || requestEpoch !== viewEpoch) return
    if (!box.isConnected) return
    const raw = pathInput.value
    if (raw.length === 0 || raw.trim().length === 0) {
      showError(
        {
          message:
            'Exact path must not be empty or whitespace-only; no request was sent and the current filter is unchanged. Use Clear exact path to remove an applied filter.',
          status: null,
          code: 'empty_exact_path',
          kind: 'bad_request',
        },
        null,
      )
      pathInput.focus()
      return
    }
    if (!refsExactPathCapability) {
      showError(
        {
          message:
            'Exact path references are unavailable on this server: features.refs_exact_path is not advertised; no request was sent and no fallback to unfiltered references was performed.',
          status: null,
          code: 'refs_exact_path_unavailable',
          kind: 'refs_exact_path_unavailable',
        },
        null,
      )
      pathApplyButton.focus()
      return
    }
    if (!pinnedSnapshot) {
      showError(
        {
          message:
            'Exact path filter requires a fixed snapshot pin; no request was sent and no fallback was performed.',
          status: null,
          code: 'snapshot_unavailable',
          kind: 'bad_request',
        },
        null,
      )
      return
    }
    void switchFilter(activeView?.origin ?? null, raw)
  }

  pathApplyButton.onclick = applyExactPath
  pathClearButton.onclick = () => {
    if (detail !== detailEpoch || requestEpoch !== viewEpoch) return
    if (!box.isConnected) return
    const hadFocus = document.activeElement === pathClearButton
    pathInput.value = ''
    if (activeView?.exactPath != null) {
      void switchFilter(activeView.origin, null)
      // Disabling the focused Clear button must not drop focus to <body>.
      if (hadFocus && pathApplyButton.isConnected) pathApplyButton.focus()
    } else {
      clearError()
      setFilterPresentation(activeView?.origin ?? null, null)
      pathApplyButton.focus()
    }
  }
  pathInput.addEventListener('compositionstart', () => {
    pathImeComposing = true
  })
  pathInput.addEventListener('compositionend', () => {
    pathImeComposing = false
  })
  pathInput.addEventListener('keydown', (event) => {
    if (pathImeComposing || event.isComposing || event.keyCode === 229) return
    if (event.key === 'Enter') {
      event.preventDefault()
      applyExactPath()
    }
  })

  applyButton.onclick = () => {
    if (detail !== detailEpoch || requestEpoch !== viewEpoch) return
    if (!box.isConnected) return
    const selected = originSelect.value
    const appliedExactPath = activeView?.exactPath ?? null
    if (selected === '') {
      void switchFilter(null, appliedExactPath)
      return
    }
    if (!knownOrigins.includes(selected)) {
      const previewHadFocus = !!(
        refPreviewPanel?.panel &&
        refPreviewPanel.panel.contains(document.activeElement)
      )
      invalidateRefPreviewPanel()
      showError(
        {
          message: `Origin filter request rejected: origin ${selected} is not a known origin in this pinned snapshot; no request was sent and no fallback to the default view was performed.`,
          status: null,
          code: 'unknown_origin',
          kind: 'unknown_origin',
        },
        null,
      )
      if (previewHadFocus && applyButton.isConnected) applyButton.focus()
      return
    }
    void switchFilter(selected, appliedExactPath)
  }
  await switchFilter(null, null)
}

// ---------------------------------------------------------------------------
// File tree (capability-gated fixed-snapshot direct-children paging)
// ---------------------------------------------------------------------------

type SidebarTreeMode = 'paged' | 'legacy'
interface SidebarTreeContext {
  epoch: number
  base: string
  pin: string
  mode: SidebarTreeMode
  pageSize: number
}
interface SidebarEntryOrder {
  dir: boolean
  pathBytes: Uint8Array
}
interface SidebarDirState {
  context: SidebarTreeContext
  path: string
  container: HTMLElement
  parentRow: HTMLElement | null
  tail: HTMLElement
  loaded: boolean
  loading: boolean
  loadingMore: boolean
  hasInitialError: boolean
  cursor: string | null
  consumedCursors: Set<string>
  requestSeq: number
  lastEntry: SidebarEntryOrder | null
  entryCount: number
  hadContinuation: boolean
  moreButton: HTMLButtonElement | null
  moreErrorEl: HTMLElement | null
}

const SIDEBAR_UTF8 = new TextEncoder()

function markSidebarTreeControlStale(button: HTMLButtonElement) {
  button.removeAttribute('aria-busy')
  button.setAttribute('aria-disabled', 'true')
  button.textContent = 'Reload required'
}

function invalidateSidebarTreeRequests() {
  sidebarTreeEpoch += 1
  for (const button of Array.from(
    document.querySelectorAll<HTMLButtonElement>(
      '#tree .tree-more, #tree .tree-retry, #tree .tree-capability-retry',
    ),
  )) {
    if (!button.isConnected) continue
    markSidebarTreeControlStale(button)
  }
}

function compareUtf8Bytes(a: Uint8Array, b: Uint8Array): number {
  const n = Math.min(a.length, b.length)
  for (let i = 0; i < n; i += 1) {
    if (a[i] !== b[i]) return a[i] - b[i]
  }
  return a.length - b.length
}

function compareSidebarEntryOrder(
  a: SidebarEntryOrder,
  b: SidebarEntryOrder,
): number {
  if (a.dir !== b.dir) return a.dir ? -1 : 1
  return compareUtf8Bytes(a.pathBytes, b.pathBytes)
}

function sidebarEntryOrder(entry: TreeEntry): SidebarEntryOrder {
  return { dir: entry.dir, pathBytes: SIDEBAR_UTF8.encode(entry.path) }
}

function makeSidebarDirState(
  context: SidebarTreeContext,
  path: string,
  container: HTMLElement,
  parentRow: HTMLElement | null = null,
): SidebarDirState {
  const tail = el('div', 'tree-tail')
  container.appendChild(tail)
  return {
    context,
    path,
    container,
    parentRow,
    tail,
    loaded: false,
    loading: false,
    loadingMore: false,
    hasInitialError: false,
    cursor: null,
    consumedCursors: new Set<string>(),
    requestSeq: 0,
    lastEntry: null,
    entryCount: 0,
    hadContinuation: false,
    moreButton: null,
    moreErrorEl: null,
  }
}

function sidebarStateCurrent(
  state: SidebarDirState,
  requestToken?: number,
): boolean {
  return (
    state.context.epoch === sidebarTreeEpoch &&
    state.context.base === API_BASE &&
    state.context.pin === snapshotId &&
    state.container.isConnected &&
    (requestToken === undefined || state.requestSeq === requestToken)
  )
}

function focusSidebarFallback(state: SidebarDirState) {
  const row = state.parentRow
  if (row && row.isConnected) {
    row.tabIndex = -1
    row.focus()
    return
  }
  if (state.container.isConnected) {
    state.container.tabIndex = -1
    state.container.focus()
  }
}

function isValidSidebarDirectChild(parent: string, child: string): boolean {
  if (typeof child !== 'string' || child.length === 0 || child.includes('\0')) {
    return false
  }
  if (parent === '') return !child.includes('/')
  if (child === parent || !child.startsWith(`${parent}/`)) return false
  const rest = child.slice(parent.length + 1)
  return rest.length > 0 && !rest.includes('/')
}

function sidebarEntryValidationError(
  parent: string,
  rawEntry: unknown,
): string | null {
  if (!rawEntry || typeof rawEntry !== 'object') return 'entry is not an object'
  const entry = rawEntry as Record<string, unknown>
  if (
    typeof entry.path !== 'string' ||
    !isValidSidebarDirectChild(parent, entry.path)
  ) {
    return `entry path ${JSON.stringify(entry.path)} is not a direct child of ${JSON.stringify(parent)}`
  }
  if (typeof entry.dir !== 'boolean') {
    return `entry ${JSON.stringify(entry.path)} has an invalid dir kind`
  }
  if (
    entry.lang !== undefined &&
    entry.lang !== null &&
    typeof entry.lang !== 'string'
  ) {
    return `entry ${JSON.stringify(entry.path)} has an invalid lang`
  }
  if (
    entry.size !== undefined &&
    entry.size !== null &&
    (typeof entry.size !== 'number' ||
      !Number.isFinite(entry.size) ||
      entry.size < 0)
  ) {
    return `entry ${JSON.stringify(entry.path)} has an invalid size`
  }
  if (
    entry.mtime !== undefined &&
    entry.mtime !== null &&
    (typeof entry.mtime !== 'number' || !Number.isFinite(entry.mtime))
  ) {
    return `entry ${JSON.stringify(entry.path)} has an invalid mtime`
  }
  if (
    entry.dir === true &&
    ((entry.lang !== undefined && entry.lang !== null) ||
      (entry.size !== undefined && entry.size !== null) ||
      (entry.mtime !== undefined && entry.mtime !== null))
  ) {
    return `directory entry ${JSON.stringify(entry.path)} has file metadata`
  }
  return null
}

type SidebarLegacyValidation =
  | { ok: true; entries: TreeEntry[] }
  | { ok: false; message: string }

function validateSidebarLegacyResponse(
  state: SidebarDirState,
  res: TreeResponse,
): SidebarLegacyValidation {
  const raw = res as unknown as Record<string, unknown>
  if (!Array.isArray(raw.entries)) {
    return { ok: false, message: 'response entries is not an array' }
  }
  for (const entry of raw.entries) {
    const error = sidebarEntryValidationError(state.path, entry)
    if (error) return { ok: false, message: error }
  }
  return { ok: true, entries: raw.entries as TreeEntry[] }
}

type SidebarPagedValidation =
  | {
      ok: true
      entries: TreeEntry[]
      nextCursor: string | null
      lastEntry: SidebarEntryOrder | null
    }
  | { ok: false; message: string }

function validateSidebarPagedResponse(
  state: SidebarDirState,
  res: TreeResponse,
  requestedCursor: string | null,
): SidebarPagedValidation {
  const raw = res as unknown as Record<string, unknown>
  if (!Array.isArray(raw.entries)) {
    return { ok: false, message: 'response entries is not an array' }
  }
  if (raw.entries.length > state.context.pageSize) {
    return {
      ok: false,
      message: `page returned ${raw.entries.length} entries, exceeding the request limit ${state.context.pageSize}; keeping the entries already shown. You can retry.`,
    }
  }
  if (typeof raw.complete !== 'boolean') {
    return {
      ok: false,
      message: 'paged directory response is missing boolean complete',
    }
  }
  const hasNextCursorField = Object.prototype.hasOwnProperty.call(
    raw,
    'next_cursor',
  )
  const nextRaw = raw.next_cursor
  if (
    !hasNextCursorField ||
    (nextRaw !== null &&
      (typeof nextRaw !== 'string' || nextRaw.length === 0))
  ) {
    return {
      ok: false,
      message: 'paged directory response has an invalid next_cursor',
    }
  }
  const complete = raw.complete as boolean
  if (complete && nextRaw !== null) {
    return {
      ok: false,
      message:
        'Directory pagination is inconsistent (a complete page still returned a cursor); keeping the entries already shown. You can retry.',
    }
  }
  if (!complete && nextRaw === null) {
    return {
      ok: false,
      message:
        'Directory pagination is incomplete (server reported more entries without a next cursor); keeping the entries already shown. You can retry.',
    }
  }
  if (!complete && raw.entries.length === 0) {
    return {
      ok: false,
      message:
        'Directory pagination is inconsistent (a non-terminal page returned no entries); keeping the entries already shown. You can retry.',
    }
  }
  if (
    requestedCursor !== null &&
    state.consumedCursors.has(requestedCursor)
  ) {
    return {
      ok: false,
      message: directoryCursorErrorMessage('loop'),
    }
  }
  const guard = validateCursorPage(
    { consumed: state.consumedCursors, cursorMode: true, offset: 0 },
    {
      complete,
      next_cursor: nextRaw,
      next_offset: null,
    },
    { cursorOnly: true, requestedCursor },
  )
  if (!guard.ok) {
    return { ok: false, message: directoryCursorErrorMessage(guard.reason) }
  }
  const wireEntries: Array<{ entry: TreeEntry; order: SidebarEntryOrder }> = []
  for (const rawEntry of raw.entries) {
    const error = sidebarEntryValidationError(state.path, rawEntry)
    if (error) {
      return {
        ok: false,
        message: `Directory response is invalid (${error}); keeping the entries already shown. You can retry.`,
      }
    }
    const entry = rawEntry as TreeEntry
    wireEntries.push({ entry, order: sidebarEntryOrder(entry) })
  }
  // Validate the server wire order as received: directories first, then files,
  // each by full path UTF-8 bytes (dir before file for the legal same-path
  // metadata boundary). Never sort malformed pages into shape.
  let previous = state.lastEntry
  const entries: TreeEntry[] = []
  for (const item of wireEntries) {
    if (previous) {
      const relation = compareSidebarEntryOrder(previous, item.order)
      if (relation === 0) {
        return {
          ok: false,
          message:
            'Directory pagination repeated an entry (duplicate path/kind); keeping the entries already shown. You can retry.',
        }
      }
      if (relation > 0) {
        return {
          ok: false,
          message:
            'Directory pagination entries are not in stable directory-first/path-byte order; keeping the entries already shown. You can retry.',
        }
      }
    }
    previous = item.order
    entries.push(item.entry)
  }
  return {
    ok: true,
    entries,
    nextCursor: complete ? null : (nextRaw as string),
    lastEntry: previous,
  }
}

function appendSidebarEntries(state: SidebarDirState, entries: TreeEntry[]) {
  for (const entry of entries) {
    const row = el('div', entry.dir ? 'tree-dir' : 'tree-file')
    row.textContent = entry.path.split('/').pop() ?? entry.path
    row.dataset.treePath = entry.path
    if (entry.dir) {
      const children = el('div', 'tree-children')
      children.hidden = true
      children.dataset.treePath = entry.path
      const childState = makeSidebarDirState(
        state.context,
        entry.path,
        children,
        row,
      )
      row.setAttribute('aria-expanded', 'false')
      row.onclick = () => {
        const opening = children.hidden
        children.hidden = !opening
        row.classList.toggle('open', !children.hidden)
        row.setAttribute('aria-expanded', String(!children.hidden))
        if (
          opening &&
          !childState.loaded &&
          !childState.loading &&
          !childState.hasInitialError
        ) {
          void loadSidebarFirstPage(childState)
        }
      }
      state.container.insertBefore(row, state.tail)
      state.container.insertBefore(children, state.tail)
    } else {
      row.onclick = () => void openFile(entry.path)
      state.container.insertBefore(row, state.tail)
    }
  }
}

function renderSidebarFirstPageError(
  state: SidebarDirState,
  message: string,
  restoreFocus: boolean,
) {
  state.hasInitialError = true
  state.tail.replaceChildren()
  const error = el('div', 'error tree-error', message)
  error.setAttribute('role', 'alert')
  const retry = el('button', 'file-link tree-retry', 'Retry')
  retry.type = 'button'
  retry.onclick = () => {
    if (!sidebarStateCurrent(state)) {
      markSidebarTreeControlStale(retry)
      const scopedError = state.tail.querySelector('.tree-error')
      if (scopedError) {
        scopedError.textContent = 'Snapshot changed; reload required.'
      }
      return
    }
    if (state.loading || state.loadingMore || state.loaded) return
    void loadSidebarFirstPage(state)
  }
  state.tail.append(error, retry)
  if (restoreFocus) retry.focus()
}

function renderSidebarInitialControls(
  state: SidebarDirState,
  restoreFocus: boolean,
) {
  state.tail.replaceChildren()
  state.moreButton = null
  state.moreErrorEl = null
  const loadingHadFocus = restoreFocus
  if (state.context.mode !== 'paged') {
    if (loadingHadFocus) focusSidebarFallback(state)
    return
  }
  if (state.cursor !== null) {
    const button = el('button', 'file-link tree-more', 'Load more')
    button.type = 'button'
    button.dataset.treePath = state.path
    button.setAttribute(
      'aria-label',
      `Load more entries in ${state.path || 'root directory'}`,
    )
    const error = el('div', 'error tree-more-error')
    error.hidden = true
    error.setAttribute('role', 'alert')
    button.onclick = () => void loadSidebarMore(state)
    state.moreButton = button
    state.moreErrorEl = error
    state.tail.append(button, error)
    if (loadingHadFocus) button.focus()
    return
  }
  if (state.entryCount === 0) {
    const empty = el('div', 'tree-more-status tree-empty', 'Empty directory.')
    empty.setAttribute('role', 'status')
    state.tail.appendChild(empty)
    if (loadingHadFocus) {
      empty.tabIndex = -1
      empty.focus()
    }
    return
  }
  if (loadingHadFocus) focusSidebarFallback(state)
}

async function loadSidebarFirstPage(
  state: SidebarDirState,
  initialFocus = false,
) {
  if (!sidebarStateCurrent(state)) return
  if (state.loaded || state.loading || state.loadingMore) return
  const token = ++state.requestSeq
  state.loading = true
  state.hasInitialError = false
  const restoreFocus =
    initialFocus ||
    (document.activeElement instanceof HTMLElement &&
      state.tail.contains(document.activeElement))
  state.tail.replaceChildren()
  const loading = el('div', 'loading tree-loading', 'Loading…')
  loading.setAttribute('role', 'status')
  state.tail.appendChild(loading)
  if (restoreFocus) {
    loading.tabIndex = -1
    loading.focus()
  }
  try {
    let res: TreeResponse
    if (state.context.mode === 'legacy') {
      res = await api<TreeResponse>(
        `/api/v1/tree?path=${qs(state.path)}&depth=1`,
        { expectedSnapshot: state.context.pin },
      )
    } else {
      res = await api<TreeResponse>(
        `/api/v1/tree?path=${qs(state.path)}&depth=1&limit=${state.context.pageSize}`,
        { expectedSnapshot: state.context.pin },
      )
    }
    if (!sidebarStateCurrent(state, token)) return
    const loadingHadFocus = document.activeElement === loading
    if (state.context.mode === 'legacy') {
      const validation = validateSidebarLegacyResponse(state, res)
      if (!validation.ok) {
        renderSidebarFirstPageError(
          state,
          `Directory response is invalid: ${validation.message}`,
          loadingHadFocus,
        )
        return
      }
      loading.remove()
      appendSidebarEntries(state, validation.entries)
      state.entryCount = validation.entries.length
      state.loaded = true
      if (loadingHadFocus) focusSidebarFallback(state)
      return
    }
    const validation = validateSidebarPagedResponse(state, res, null)
    if (!validation.ok) {
      renderSidebarFirstPageError(
        state,
        `Directory response is invalid: ${validation.message}`,
        loadingHadFocus,
      )
      return
    }
    loading.remove()
    appendSidebarEntries(state, validation.entries)
    state.entryCount = validation.entries.length
    state.lastEntry = validation.lastEntry
    state.loaded = true
    state.cursor = validation.nextCursor
    if (state.cursor !== null) state.hadContinuation = true
    renderSidebarInitialControls(state, loadingHadFocus)
  } catch (e) {
    if (!sidebarStateCurrent(state, token)) return
    const loadingHadFocus = document.activeElement === loading
    if (isSnapshotError(e)) {
      state.hasInitialError = true
      state.tail.replaceChildren()
      const error = el(
        'div',
        'error tree-error',
        'Snapshot changed; reload required.',
      )
      error.setAttribute('role', 'alert')
      state.tail.appendChild(error)
      if (loadingHadFocus) {
        error.tabIndex = -1
        error.focus()
      }
      showSnapshotError(e, false, { invalidateSidebarTree: true })
      return
    }
    renderSidebarFirstPageError(
      state,
      `Failed to load directory: ${String(e)}`,
      loadingHadFocus,
    )
  } finally {
    if (state.requestSeq === token) state.loading = false
  }
}

async function loadSidebarMore(state: SidebarDirState) {
  if (state.context.mode !== 'paged') return
  const button = state.moreButton
  if (!button || !button.isConnected) return
  if (!sidebarStateCurrent(state)) {
    markSidebarTreeControlStale(button)
    if (state.moreErrorEl) {
      state.moreErrorEl.hidden = false
      state.moreErrorEl.textContent = 'Snapshot changed; reload required.'
    }
    return
  }
  if (state.loadingMore || state.loading || !state.loaded) return
  const requestedCursor = state.cursor
  if (!requestedCursor) return
  if (button.getAttribute('aria-disabled') === 'true') return
  const token = ++state.requestSeq
  state.loadingMore = true
  button.setAttribute('aria-disabled', 'true')
  button.setAttribute('aria-busy', 'true')
  button.textContent = 'Loading…'
  if (state.moreErrorEl) {
    state.moreErrorEl.hidden = true
    state.moreErrorEl.textContent = ''
  }
  try {
    const res = await api<TreeResponse>(
      `/api/v1/tree?path=${qs(state.path)}&depth=1&limit=${state.context.pageSize}&cursor=${qs(requestedCursor)}`,
      { expectedSnapshot: state.context.pin },
    )
    if (!sidebarStateCurrent(state, token)) return
    const validation = validateSidebarPagedResponse(
      state,
      res,
      requestedCursor,
    )
    if (!validation.ok) {
      if (!button.isConnected) return
      button.removeAttribute('aria-busy')
      button.removeAttribute('aria-disabled')
      button.textContent = 'Retry load more'
      if (state.moreErrorEl) {
        state.moreErrorEl.hidden = false
        state.moreErrorEl.textContent = validation.message
      }
      return
    }
    appendSidebarEntries(state, validation.entries)
    state.entryCount += validation.entries.length
    state.lastEntry = validation.lastEntry
    state.consumedCursors.add(requestedCursor)
    state.hadContinuation = true
    state.cursor = validation.nextCursor
    const ownsFocus = document.activeElement === button
    if (state.cursor === null) {
      button.remove()
      if (state.moreErrorEl) {
        state.moreErrorEl.remove()
        state.moreErrorEl = null
      }
      state.moreButton = null
      const status = el(
        'div',
        'tree-more-status tree-complete',
        `All entries loaded (${state.entryCount}).`,
      )
      status.setAttribute('role', 'status')
      status.dataset.treePath = state.path
      state.tail.appendChild(status)
      if (ownsFocus) {
        status.tabIndex = -1
        status.focus()
      }
      return
    }
    button.removeAttribute('aria-busy')
    button.removeAttribute('aria-disabled')
    button.textContent = 'Load more'
  } catch (e) {
    if (!sidebarStateCurrent(state, token)) return
    if (!button.isConnected) return
    if (isSnapshotError(e)) {
      button.removeAttribute('aria-busy')
      button.setAttribute('aria-disabled', 'true')
      button.textContent = 'Reload required'
      if (state.moreErrorEl) {
        state.moreErrorEl.hidden = false
        state.moreErrorEl.textContent = 'Snapshot changed; reload required.'
      }
      showSnapshotError(e, false, { invalidateSidebarTree: true })
      return
    }
    button.removeAttribute('aria-busy')
    button.removeAttribute('aria-disabled')
    button.textContent = 'Retry load more'
    if (state.moreErrorEl) {
      state.moreErrorEl.hidden = false
      state.moreErrorEl.textContent = `Failed to load more: ${String(e)}`
    }
  } finally {
    if (state.requestSeq === token) state.loadingMore = false
  }
}

function renderSidebarCapabilityError(
  container: HTMLElement,
  epoch: number,
  focusRetry = false,
) {
  container.replaceChildren()
  const box = el('div', 'tree-capability-error')
  const error = el(
    'div',
    'error',
    `Directory pagination capability check failed: ${directoryCapabilityError ?? 'unknown error'}`,
  )
  error.setAttribute('role', 'alert')
  const retry = el('button', 'file-link tree-capability-retry', 'Retry')
  retry.type = 'button'
  let retrying = false
  retry.onclick = () => {
    if (epoch !== sidebarTreeEpoch) {
      markSidebarTreeControlStale(retry)
      const scopedError = box.querySelector('.error')
      if (scopedError) {
        scopedError.textContent = 'Snapshot changed; reload required.'
      }
      return
    }
    if (retrying) return
    retrying = true
    retry.setAttribute('aria-disabled', 'true')
    retry.setAttribute('aria-busy', 'true')
    retry.textContent = 'Retrying…'
    void (async () => {
      await loadDirectoryPaginationCapability()
      if (epoch !== sidebarTreeEpoch) return
      // Capability-return ownership: only transfer focus if the user has not
      // moved it away from this retry control while the capability request
      // was in flight. The tree-start path then re-checks focus ownership
      // through its loading/retry control so a later user move is respected.
      const ownsFocus =
        retry.isConnected && document.activeElement === retry
      await startSidebarTree(container, { transferFocus: ownsFocus })
    })()
  }
  box.append(error, retry)
  container.appendChild(box)
  if (focusRetry) retry.focus()
}

async function startSidebarTree(
  container: HTMLElement,
  options: { transferFocus?: boolean } = {},
) {
  const epoch = ++sidebarTreeEpoch
  const transferFocus = options.transferFocus === true
  container.replaceChildren()
  if (!snapshotId) {
    showSnapshotError(new SnapshotError('snapshot not initialized'), false, {
      invalidateSidebarTree: true,
    })
    return
  }
  if (directoryPaginationMode === 'unknown') {
    await loadDirectoryPaginationCapability()
    if (epoch !== sidebarTreeEpoch) return
  }
  if (directoryPaginationMode === 'error') {
    renderSidebarCapabilityError(container, epoch, transferFocus)
    return
  }
  const pin = snapshotId
  if (!pin) {
    showSnapshotError(new SnapshotError('snapshot not initialized'), false, {
      invalidateSidebarTree: true,
    })
    return
  }
  const mode: SidebarTreeMode =
    directoryPaginationMode === 'paged' ? 'paged' : 'legacy'
  const pageSize = Math.max(
    1,
    Math.min(DIRECTORY_PAGE_SIZE, directoryPageSizeMax),
  )
  const context: SidebarTreeContext = {
    epoch,
    base: API_BASE,
    pin,
    mode,
    pageSize,
  }
  if (mode === 'legacy') {
    const note = el(
      'div',
      'tree-legacy-note',
      'Directory pagination is unavailable; running in compatibility mode with an unpaginated response; results may be incomplete.',
    )
    note.setAttribute('role', 'status')
    container.appendChild(note)
  }
  const rootState = makeSidebarDirState(context, '', container)
  await loadSidebarFirstPage(rootState, transferFocus)
}

async function loadTree(container: HTMLElement, _path = '') {
  await startSidebarTree(container)
}

// ---------------------------------------------------------------------------
// Init
// ---------------------------------------------------------------------------

async function restoreLiteralPagedUrlState(
  state: UrlState,
  q: string,
  navigationEpoch: number,
  opts: { restoreSearchFocus?: boolean } = {},
): Promise<boolean> {
  if (!literalPagedCapability) {
    showLiteralPagedModeUnavailable(q, { bumpEpoch: false })
    return true
  }
  const rawSnapshot = state.snapshot
  if (!rawSnapshot) {
    const reason: 'missing' | 'empty' =
      state.snapshotPresent === true || typeof state.snapshot === 'string'
        ? 'empty'
        : 'missing'
    if (state.mount !== undefined) {
      selectedMount = null
      setUnresolvedMountScope({
        mount: state.mount,
        pin: null,
        query: q,
        reason:
          reason === 'empty'
            ? 'Literal (paged) URL has an empty snapshot_id pin'
            : 'Literal (paged) URL is missing the explicit snapshot_id pin',
        urlState: { ...state, mode: 'literal-paged' },
      })
      syncMountSelectorUi()
    }
    const prompt = setLiteralPagedUrlPinPrompt({
      query: q,
      reason,
      urlState: { ...state, mode: 'literal-paged' },
      mountPresent: state.mount !== undefined,
    })
    showLiteralPagedPinRequiredPrompt(prompt, { bumpEpoch: false })
    return true
  }
  // A non-empty explicit pin was already checked against snapshotId by the
  // pinned-snapshot mismatch gate before this handler runs.
  if (state.mount !== undefined) {
    prepareLiteralPagedBlockedState(q, { bumpEpoch: false })
    selectedMount = null
    invalidateUnresolvedMountScope()
    invalidatePendingMountScope()
    syncMountSelectorUi()
    if (state.mount === '') {
      setUnresolvedMountScope({
        mount: '',
        pin: rawSnapshot,
        query: q,
        reason: 'mount selector is empty',
        urlState: { ...state, mode: 'literal-paged' },
      })
      resultsEl.replaceChildren(renderLiteralPagedMountBlockBox(q))
      syncMountSelectorUi()
      return true
    }
    const pending = setPendingMountScope({
      mount: state.mount,
      pin: rawSnapshot,
      query: q,
      urlState: { ...state, mode: 'literal-paged' },
      navigationEpoch,
    })
    resultsEl.replaceChildren(renderLiteralPagedMountBlockBox(q))
    syncMountSelectorUi()
    await completePendingMountScope(pending, {
      literalRestore: true,
      restoreSearchFocus: opts.restoreSearchFocus === true,
    })
    return true
  }
  return false
}

async function applyUrlState(
  state = readUrlState(),
  opts: { restoreSearchFocus?: boolean } = {},
) {
  // History restoration is a view intent too: an in-flight file/search from
  // the previous entry must not commit after the user goes back/forward.
  // Recording is controlled by the caller (`recordHistory: false` /
  // `record: false`), not by a global suppression that would also drop a
  // user's new search/file while a slow restore is still pending.
  currentFilePin = null
  invalidateFileFindForNavigation()
  invalidateBasenamePrefixSuggestions()
  invalidatePathPrefixSuggestions()
  invalidateSymbolPrefixSuggestions()
  ++viewEpoch
  ++detailEpoch
  searchPending = null
  const navigationEpoch = viewEpoch
  invalidateLiteralPagedUrlPinPrompt()
  invalidatePathPrefixSearch()
  invalidateLiteralPagedSearch()
  invalidateSymbolPrefixLocation()
  invalidateTreeDescendantPanel()
  invalidateRelationshipsPanel()
  invalidateRefPreviewPanel()
  const mode = normalizeSearchMode(state.mode)
  const q = searchQueryForMode(state.q ?? '', mode)
  searchInput.value = q
  qualifiedContainerInput.value = state.container ?? ''
  if (mode === 'symbol-qualified') {
    searchModeEl.value = mode
    syncSymbolQualifiedContainerInput()
  }
  if (mode === 'literal-paged') {
    searchModeEl.value = mode
    syncSymbolQualifiedContainerInput()
    syncLiteralPagedUi()
  }
  // A scoped exact-basename URL is its own navigation intent. Clear stale
  // basename pending/unresolved tokens in every non-scoped-basename branch so
  // an old intent cannot hang or revive through history/welcome navigation.
  // In-memory verified basename scope survives other-mode navigation only for
  // an explicit return to basename mode (unless this URL is unscoped basename
  // or a pure welcome).
  const scopedBasenameRestore =
    mode === 'basename' && state.mount !== undefined
  if (!scopedBasenameRestore) {
    invalidatePendingBasenameMountScope()
    invalidateUnresolvedBasenameMountScope()
    if (
      mode === 'basename' ||
      (mode === 'full' &&
        !state.path &&
        state.dir === undefined &&
        !q &&
        state.mount === undefined)
    ) {
      selectedBasenameMount = null
    }
  }
  // A scoped Full-text URL (`mount` + exact `snapshot_id`) is restored only
  // after literal snapshot catalog validation. Missing pin, mismatched pin,
  // no/unsupported catalog, or a mount outside the captured selection renders
  // an explicit prompt with zero search requests; the user must actively choose
  // the unscoped action. No silent fallback happens.
  if (mode === 'full' && state.mount !== undefined) {
    searchModeEl.value = 'full'
    // A new scoped URL navigation replaces any previous pending/unresolved
    // intent; the new pending intent is established synchronously below before
    // the first await (or immediately becomes unresolved on sync validation).
    invalidatePendingMountScope()
    invalidateUnresolvedMountScope()
    const requestedMount = state.mount
    const scopedUrlState: UrlState = { ...state, mode: 'full' }
    if (state.snapshot && state.snapshot !== snapshotId) {
      showMountScopeUnavailable({
        q,
        mount: requestedMount,
        pin: state.snapshot,
        reason: `pinned snapshot ${state.snapshot} does not match the loaded snapshot ${snapshotId || '(none)'}`,
        urlState: scopedUrlState,
      })
      return
    }
    if (!state.snapshot) {
      showMountScopeUnavailable({
        q,
        mount: requestedMount,
        pin: null,
        reason: 'scoped Full-text URL is missing the exact snapshot_id pin',
        urlState: scopedUrlState,
      })
      return
    }
    if (!requestedMount) {
      showMountScopeUnavailable({
        q,
        mount: requestedMount,
        pin: state.snapshot,
        reason: 'mount selector is empty',
        urlState: scopedUrlState,
      })
      return
    }
    viewPinnedSnapshotId = state.snapshot
    viewPinnedSnapshotUnavailable = false
    restoreNormalStats()
    const pending = setPendingMountScope({
      mount: requestedMount,
      pin: state.snapshot,
      query: q,
      urlState: scopedUrlState,
      navigationEpoch,
    })
    showPendingMountScopePlaceholder()
    await completePendingMountScope(pending, {
      restoreSearchFocus: opts.restoreSearchFocus === true,
    })
    return
  }
  // A scoped exact-basename URL (`mount` + exact `snapshot_id`) mirrors the
  // #275 pending/unresolved lifecycle independently of Full: same literal
  // pin/catalog/selection validation, synchronous pending intent before the
  // first await, zero unscoped/extra requests while unresolved, explicit
  // mount-clear action only.
  if (mode === 'basename' && state.mount !== undefined) {
    searchModeEl.value = 'basename'
    invalidatePendingBasenameMountScope()
    invalidateUnresolvedBasenameMountScope()
    const requestedMount = state.mount
    const scopedUrlState: UrlState = { ...state, mode: 'basename' }
    if (!fileBasenameCapability) {
      selectedBasenameMount = null
      if (q) {
        await runSearch(q, false, 'basename')
      } else {
        currentPath = null
        clearXref()
        clearSpanDecorations()
        showBasenameModeUnavailable('basename')
      }
      return
    }
    if (state.snapshot && state.snapshot !== snapshotId) {
      showBasenameMountScopeUnavailable({
        q,
        mount: requestedMount,
        pin: state.snapshot,
        reason: `pinned snapshot ${state.snapshot} does not match the loaded snapshot ${snapshotId || '(none)'}`,
        urlState: scopedUrlState,
      })
      return
    }
    if (!state.snapshot) {
      showBasenameMountScopeUnavailable({
        q,
        mount: requestedMount,
        pin: null,
        reason: 'scoped exact filename URL is missing the exact snapshot_id pin',
        urlState: scopedUrlState,
      })
      return
    }
    if (!requestedMount) {
      showBasenameMountScopeUnavailable({
        q,
        mount: requestedMount,
        pin: state.snapshot,
        reason: 'mount selector is empty',
        urlState: scopedUrlState,
      })
      return
    }
    viewPinnedSnapshotId = state.snapshot
    viewPinnedSnapshotUnavailable = false
    restoreNormalStats()
    const pending = setPendingBasenameMountScope({
      mount: requestedMount,
      pin: state.snapshot,
      query: q,
      urlState: scopedUrlState,
      navigationEpoch,
    })
    showPendingBasenameMountScopePlaceholder()
    await completePendingBasenameMountScope(pending, {
      restoreSearchFocus: opts.restoreSearchFocus === true,
    })
    return
  }
  // Explicit navigation to a pure Full welcome URL (no file/dir, no query,
  // no mount) ends any prior scoped intent: stale pending verification or
  // unresolved prompt must not revive an old mount scope on the next search.
  // In-app File->Full mode switching does not go through applyUrlState, so its
  // retained verified scope is unaffected.
  const pureFullWelcome =
    mode === 'full' &&
    !state.path &&
    state.dir === undefined &&
    !q &&
    state.mount === undefined
  if (pureFullWelcome) {
    invalidatePendingMountScope()
    invalidateUnresolvedMountScope()
    invalidatePendingBasenameMountScope()
    invalidateUnresolvedBasenameMountScope()
    selectedMount = null
    selectedBasenameMount = null
    searchQuery = ''
    searchContainer = ''
    searchMount = null
    searchPin = snapshotId
    searchOffset = 0
    searchShown = 0
    searchPending = null
    resultFocusIndex = 0
  }
  // History restoration must obey the same no-fallback contract as initial
  // bootstrap: a pinned URL that does not match the loaded snapshot never
  // opens the current version and never rewrites the URL.
  if (state.snapshot && state.snapshot !== snapshotId) {
    showPinnedSnapshotUnavailable(state.snapshot, snapshotId)
    return
  }
  viewPinnedSnapshotId = state.snapshot ?? null
  viewPinnedSnapshotUnavailable = false
  restoreNormalStats()
  if (
    mode === 'literal-paged' &&
    !state.path &&
    state.dir === undefined &&
    (q || state.mount !== undefined)
  ) {
    if (await restoreLiteralPagedUrlState(state, q, navigationEpoch, opts)) {
      return
    }
  }
  if (state.path) {
    const line0 = state.line !== undefined ? state.line - 1 : undefined
    const char0 = state.char !== undefined ? state.char - 1 : undefined
    await openFile(state.path, line0, char0, { recordHistory: false })
  } else if (state.dir !== undefined) {
    await showDirectory(state.dir, false)
  } else if (q) {
    if (mode === 'full') {
      // An explicit unscoped Full URL entry is not an unresolved/pending scope.
      invalidatePendingMountScope()
      invalidateUnresolvedMountScope()
      selectedMount = null
      syncMountSelectorUi()
      if (snapshotId) void ensureWorkspaceMountCatalog(snapshotId)
    }
    if (mode === 'basename') {
      // Explicit unscoped Exact filename URL = All mounts, never stale scope.
      invalidatePendingBasenameMountScope()
      invalidateUnresolvedBasenameMountScope()
      selectedBasenameMount = null
      syncMountSelectorUi()
    }
    const restoreEpochBeforeSearch = viewEpoch
    await runSearch(q, false, mode, {
      restoreSearchFocus: opts.restoreSearchFocus === true,
    })
    // runSearch increments viewEpoch synchronously once for its intent; if a
    // newer view intent superseded that restore, never annotate its results.
    if (viewEpoch !== restoreEpochBeforeSearch + 1) return
    if (mode !== 'full' && state.mount !== undefined) {
      appendMountModeIgnoredNote(state.mount, mode)
    }
  } else {
    if (mode === 'literal-paged' && !literalPagedCapability) {
      showLiteralPagedModeUnavailable('')
      return
    }
    invalidatePendingBasenameMountScope()
    invalidateUnresolvedBasenameMountScope()
    selectedBasenameMount = null
    if (mode === 'full') {
      invalidatePendingMountScope()
      invalidateUnresolvedMountScope()
      selectedMount = null
      if (snapshotId) void ensureWorkspaceMountCatalog(snapshotId)
    }
    currentPath = null
    clearXref()
    clearSpanDecorations()
    show('welcome')
    resultsEl.replaceChildren()
    syncMountSelectorUi()
  }
}

window.addEventListener('popstate', () => {
  if (!snapshotId) return
  void applyUrlState(readUrlState(), { restoreSearchFocus: true })
})

qualifiedContainerInput.addEventListener('compositionstart', () => {
  qualifiedContainerImeComposing = true
})
qualifiedContainerInput.addEventListener('compositionend', () => {
  qualifiedContainerImeComposing = false
})
qualifiedContainerInput.addEventListener('keydown', (e) => {
  if (qualifiedContainerImeComposing || e.isComposing || e.keyCode === 229) {
    return
  }
  if (e.key === 'Enter') {
    e.preventDefault()
    void doSearch()
  }
})

searchInput.addEventListener('compositionstart', () => {
  searchImeComposing = true
  invalidateBasenamePrefixSuggestions()
  invalidatePathPrefixSuggestions()
  invalidateSymbolPrefixSuggestions()
})
searchInput.addEventListener('compositionend', () => {
  searchImeComposing = false
  scheduleBasenamePrefixSuggestions()
  schedulePathPrefixSuggestions()
  scheduleSymbolPrefixSuggestions()
})
searchInput.addEventListener('input', (event) => {
  if (normalizeSearchMode(searchModeEl.value) === 'literal-paged') {
    const activeQuery =
      literalPagedState?.query ?? activeLiteralPagedFirstPage?.query
    if (activeQuery !== undefined && searchInput.value !== activeQuery) {
      // A changed raw q immediately retires the old continuation session and
      // drops stale first/next-page responses; the old rows stay visibly
      // inactive until an explicit new submit.
      invalidateLiteralPagedSearch()
    }
  }
  const composing = (event as InputEvent).isComposing === true
  if (composing || searchImeComposing) {
    invalidateBasenamePrefixSuggestions()
    invalidatePathPrefixSuggestions()
    invalidateSymbolPrefixSuggestions()
    return
  }
  scheduleBasenamePrefixSuggestions()
  schedulePathPrefixSuggestions()
  scheduleSymbolPrefixSuggestions()
})
searchFieldEl.addEventListener('focusout', (event) => {
  const next = event.relatedTarget
  if (
    next instanceof Node &&
    (basenamePrefixSuggestionsEl.contains(next) ||
      pathPrefixSuggestionsEl.contains(next) ||
      symbolPrefixSuggestionsEl.contains(next))
  ) {
    return
  }
  invalidateBasenamePrefixSuggestions()
  invalidatePathPrefixSuggestions()
  invalidateSymbolPrefixSuggestions()
})

searchInput.addEventListener('keydown', (e) => {
  // Never intercept Enter/Escape/Arrow keys while an IME composition is active
  // (including candidate-window keys reported as keyCode 229, or synthetic
  // events that omit isComposing while compositionstart is still active).
  if (searchImeComposing || e.isComposing || e.keyCode === 229) return
  const noModifier = !e.altKey && !e.ctrlKey && !e.metaKey
  // The initial Enter that selected a suggestion owns its repeat keydowns;
  // suggestions are cleared synchronously, so repeats must not fall through
  // to doSearch and override the pending file open.
  if (!e.repeat) suggestionEnterConsumed = false
  if (e.key === 'Enter' && e.repeat && suggestionEnterConsumed) {
    e.preventDefault()
    return
  }
  if (!basenamePrefixSuggestionsEl.hidden) {
    if (e.key === 'Escape') {
      e.preventDefault()
      invalidateBasenamePrefixSuggestions()
      return
    }
    if (
      noModifier &&
      (e.key === 'ArrowDown' || e.key === 'ArrowUp') &&
      basenamePrefixSuggestionItems.length > 0
    ) {
      e.preventDefault()
      setBasenamePrefixSuggestionActive(
        e.key === 'ArrowDown'
          ? basenamePrefixSuggestionActive + 1
          : basenamePrefixSuggestionActive - 1,
      )
      return
    }
    if (
      noModifier &&
      e.key === 'Enter' &&
      basenamePrefixSuggestionActive >= 0 &&
      basenamePrefixSuggestionItems.length > 0
    ) {
      e.preventDefault()
      suggestionEnterConsumed = true
      selectBasenamePrefixSuggestion(basenamePrefixSuggestionActive)
      return
    }
  }
  if (!pathPrefixSuggestionsEl.hidden) {
    if (e.key === 'Escape') {
      e.preventDefault()
      invalidatePathPrefixSuggestions()
      return
    }
    if (
      noModifier &&
      (e.key === 'ArrowDown' || e.key === 'ArrowUp') &&
      pathPrefixSuggestionItems.length > 0
    ) {
      e.preventDefault()
      setPathPrefixSuggestionActive(
        e.key === 'ArrowDown'
          ? pathPrefixSuggestionActive + 1
          : pathPrefixSuggestionActive - 1,
      )
      return
    }
    if (
      noModifier &&
      e.key === 'Enter' &&
      pathPrefixSuggestionActive >= 0 &&
      pathPrefixSuggestionItems.length > 0
    ) {
      e.preventDefault()
      suggestionEnterConsumed = true
      selectPathPrefixSuggestion(pathPrefixSuggestionActive)
      return
    }
  }
  if (!symbolPrefixSuggestionsEl.hidden) {
    if (e.key === 'Escape') {
      e.preventDefault()
      invalidateSymbolPrefixSuggestions()
      return
    }
    if (
      noModifier &&
      (e.key === 'ArrowDown' || e.key === 'ArrowUp') &&
      symbolPrefixSuggestionItems.length > 0
    ) {
      e.preventDefault()
      setSymbolPrefixSuggestionActive(
        e.key === 'ArrowDown'
          ? symbolPrefixSuggestionActive + 1
          : symbolPrefixSuggestionActive - 1,
      )
      return
    }
    if (
      noModifier &&
      e.key === 'Enter' &&
      symbolPrefixSuggestionActive >= 0 &&
      symbolPrefixSuggestionItems.length > 0
    ) {
      e.preventDefault()
      suggestionEnterConsumed = true
      selectSymbolPrefixSuggestion(symbolPrefixSuggestionActive)
      return
    }
  }
  if (e.key === 'Enter') {
    void doSearch()
    return
  }
  if (e.key === 'ArrowDown' && noModifier) {
    const rows = currentResultRows()
    if (rows.length > 0) {
      e.preventDefault()
      const target = rows[Math.min(Math.max(resultFocusIndex, 0), rows.length - 1)]
      target.focus()
      target.scrollIntoView({ block: 'nearest' })
    }
    return
  }
  if (e.key === 'Escape') {
    searchInput.value = ''
    searchInput.blur()
  }
})

window.addEventListener('keyup', (event) => {
  if (event.key === 'Enter') suggestionEnterConsumed = false
})

resultsEl.addEventListener('focusin', (event) => {
  const target =
    event.target instanceof HTMLElement
      ? event.target.closest<HTMLButtonElement>('.hit')
      : null
  if (!target || !isCurrentResultRow(target)) return
  const index = currentResultRows().indexOf(target)
  if (index >= 0) resultFocusIndex = index
})

resultsEl.addEventListener('keydown', (event) => {
  // Result navigation is scoped to the results region, never to the editor
  // or search input, and is disabled during IME composition.
  if (searchImeComposing || event.isComposing || event.keyCode === 229) return
  if (event.altKey || event.ctrlKey || event.metaKey) return
  const target =
    event.target instanceof HTMLElement
      ? event.target.closest<HTMLButtonElement>('.hit')
      : null
  if (!target || !isCurrentResultRow(target)) return
  const rows = currentResultRows()
  const index = rows.indexOf(target)
  if (index < 0) return
  if (
    event.key === 'ArrowDown' ||
    event.key === 'ArrowUp' ||
    event.key === 'Home' ||
    event.key === 'End'
  ) {
    let next = index
    if (event.key === 'ArrowDown') next = Math.min(rows.length - 1, index + 1)
    else if (event.key === 'ArrowUp') next = Math.max(0, index - 1)
    else if (event.key === 'Home') next = 0
    else if (event.key === 'End') next = rows.length - 1
    event.preventDefault()
    resultFocusIndex = next
    rows[next].focus()
    rows[next].scrollIntoView({ block: 'nearest' })
    return
  }
  if (event.key === 'Enter') {
    event.preventDefault()
    resultFocusIndex = index
    pendingKeyboardIntent = { row: target, token: ++focusIntentSeq }
    target.click()
    return
  }
  if (event.key === 'Escape') {
    event.preventDefault()
    resultFocusIndex = index
    if (!searchInput.value && searchQuery) searchInput.value = searchQuery
    searchInput.focus()
    const end = searchInput.value.length
    searchInput.setSelectionRange(end, end)
  }
})

literalPageLimitInputEl?.addEventListener('input', () => {
  if (normalizeSearchMode(searchModeEl.value) !== 'literal-paged') return
  setLiteralPageLimitError(null)
  const activeLimit =
    literalPagedState?.limit ?? activeLiteralPagedFirstPage?.limit
  if (
    activeLimit !== undefined &&
    literalPageLimitInputEl.value !== String(activeLimit)
  ) {
    invalidateLiteralPagedSearch()
  }
})

literalPageLimitInputEl?.addEventListener('keydown', (event) => {
  if (event.key === 'Enter') {
    event.preventDefault()
    void doSearch()
  }
})

searchModeEl.addEventListener('change', () => {
  // A search-mode change is a new view intent even when the draft is empty
  // (early return below): old file-find results/highlights must not linger,
  // while the Find in file entry stays available for the current file view.
  invalidateFileFindForNavigation({ keepEntry: true })
  invalidateBasenamePrefixSuggestions()
  invalidatePathPrefixSuggestions()
  invalidateSymbolPrefixSuggestions()
  invalidatePathPrefixSearch()
  invalidateLiteralPagedSearch()
  invalidateSymbolPrefixLocation()
  const mode = normalizeSearchMode(searchModeEl.value)
  // An empty-draft mode change is not a committed search intent: the old
  // committed searchMode/query/pagination (and any in-flight Full search)
  // stays intact until the user explicitly submits a query in that mode.
  // A pending scoped verification however must not overwrite the user's new
  // mode choice when it resolves late; invalidate its navigation epoch while
  // preserving the pending intent for an explicit return to Full.
  if (
    (mode !== 'full' && pendingMountScope !== null) ||
    (mode !== 'basename' && pendingBasenameMountScope !== null)
  ) {
    ++viewEpoch
    ++detailEpoch
  }
  syncSymbolQualifiedContainerInput()
  if (mode === 'full' && pendingMountScope !== null) {
    // Returning to Full while a scoped URL is still pending keeps the pending
    // intent (restoring its exact URL/scope if we left Full) with zero requests
    // until the pinned catalog verifies.
    preservePendingMountScopeOnFullAttempt()
    return
  }
  if (mode === 'full' && unresolvedMountScope !== null) {
    // Returning to Full must not turn an unresolved scoped restore into an
    // unscoped All-mounts search; restore the prompt/URL with zero requests.
    preserveUnresolvedMountScopeOnFullAttempt()
    return
  }
  if (mode === 'basename' && pendingBasenameMountScope !== null) {
    // Returning to Exact filename while a scoped URL is still pending keeps
    // its literal mount/pin/URL intent with zero requests until verification.
    preservePendingBasenameMountScopeOnBasenameAttempt()
    return
  }
  if (mode === 'basename' && unresolvedBasenameMountScope !== null) {
    // Returning to Exact filename must never degrade unresolved scope to All
    // mounts; restore the prompt/URL with zero requests.
    preserveUnresolvedBasenameMountScopeOnBasenameAttempt()
    return
  }
  if (mode === 'full' && snapshotId) {
    void ensureWorkspaceMountCatalog(snapshotId)
  }
  if (mode === 'basename' && fileBasenameCapability && snapshotId) {
    void ensureWorkspaceMountCatalog(snapshotId)
  }
  syncMountSelectorUi()
  const q = searchQueryForMode(searchInput.value, mode)
  if (!q) {
    deactivateRenderedSymbolQualifiedResults()
    syncMountSelectorUi()
    return
  }
  void runSearch(q, true, mode)
})

searchMountEl?.addEventListener('change', () => {
  const value = searchMountEl.value
  const next = value === '' ? null : value
  if (normalizeSearchMode(searchModeEl.value) === 'basename') {
    userSelectBasenameMount(next)
  } else {
    userSelectMount(next)
  }
})

searchMountClearEl?.addEventListener('click', () => {
  if (normalizeSearchMode(searchModeEl.value) === 'basename') {
    userSelectBasenameMount(null)
  } else {
    userSelectMount(null)
  }
})

async function bootstrap() {
  clearXref()
  snapshotErrorShown = false
  snapshotCoverageOrigins = { snapshot: '', origins: [] }
  selectedMount = null
  selectedBasenameMount = null
  invalidatePendingMountScope()
  invalidateUnresolvedMountScope()
  invalidatePendingBasenameMountScope()
  invalidateUnresolvedBasenameMountScope()
  resetWorkspaceMountDiscovery()
  statsEl.textContent = 'Loading index…'
  const initial = readUrlState()
  const initialMode = normalizeSearchMode(initial.mode)
  const initialShowsFileOrDir =
    Boolean(initial.path) || initial.dir !== undefined
  // Establish the requested scoped Full/Exact-filename intent synchronously
  // before the first await (stats/tree/workspace); an early submit must never
  // become an unscoped request while the fixed snapshot is still loading.
  if (initialMode === 'full' && initial.mount !== undefined) {
    setPendingMountScope({
      mount: initial.mount,
      pin: initial.snapshot ?? null,
      query: searchQueryForMode(initial.q ?? '', 'full'),
      urlState: { ...initial, mode: 'full' },
      navigationEpoch: viewEpoch,
    })
  }
  if (initialMode === 'basename' && initial.mount !== undefined) {
    // Expose the URL's requested mode before stats/tree awaits so an early
    // Enter uses Exact filename and is gated by the pending basename intent
    // rather than falling through to Full.
    searchModeEl.value = 'basename'
    setPendingBasenameMountScope({
      mount: initial.mount,
      pin: initial.snapshot ?? null,
      query: searchQueryForMode(initial.q ?? '', 'basename'),
      urlState: { ...initial, mode: 'basename' },
      navigationEpoch: viewEpoch,
    })
  }
  // An explicit raw URL pin asks for that exact fixed snapshot's stats; a
  // single-generation/retained server returns 409 unless it can serve that
  // pin. Never retry unpinned/CURRENT or initialize from another snapshot's
  // stats. Without an explicit pin, keep the default bootstrap behavior.
  const statsUrl = initial.snapshot
    ? `/api/v1/stats?snapshot_id=${encodeURIComponent(initial.snapshot)}`
    : '/api/v1/stats'
  let stats: Stats
  try {
    stats = await api<Stats>(statsUrl, { requireSnapshot: false })
  } catch (e) {
    if (initial.snapshot && e instanceof SnapshotError && e.status === 409) {
      snapshotId = ''
      const current = pinnedSnapshotCurrentFromConflict(e)
      if (
        initial.mount !== undefined &&
        normalizeSearchMode(initial.mode) === 'full'
      ) {
        statsEl.textContent = current
          ? `Pinned snapshot unavailable · server currently serves ${current}`
          : 'Pinned snapshot unavailable · no fallback to the loaded snapshot'
        showMountScopeUnavailable({
          q: searchQueryForMode(initial.q ?? '', 'full'),
          mount: initial.mount,
          pin: initial.snapshot,
          reason: `pinned snapshot ${initial.snapshot} is unavailable on this loaded server${
            current ? ` (currently serving ${current})` : ''
          }`,
          urlState: { ...initial, mode: 'full' },
        })
        return
      }
      if (
        initial.mount !== undefined &&
        normalizeSearchMode(initial.mode) === 'basename'
      ) {
        statsEl.textContent = current
          ? `Pinned snapshot unavailable · server currently serves ${current}`
          : 'Pinned snapshot unavailable · no fallback to the loaded snapshot'
        showBasenameMountScopeUnavailable({
          q: searchQueryForMode(initial.q ?? '', 'basename'),
          mount: initial.mount,
          pin: initial.snapshot,
          reason: `pinned snapshot ${initial.snapshot} is unavailable on this loaded server${
            current ? ` (currently serving ${current})` : ''
          }`,
          urlState: { ...initial, mode: 'basename' },
        })
        return
      }
      showPinnedSnapshotUnavailable(
        initial.snapshot,
        pinnedSnapshotCurrentFromConflict(e),
      )
      return
    }
    statsEl.replaceChildren(
      el('span', 'error', `Index unavailable: ${String(e)}`),
    )
    const retry = el('button', 'file-link', 'Retry')
    retry.onclick = () => void bootstrap()
    statsEl.appendChild(retry)
    invalidateSidebarTreeRequests()
    treeEl.replaceChildren()
    return
  }
  if (initial.snapshot) {
    const echoed =
      typeof stats.snapshot_id === 'string' &&
      stats.snapshot_id.length > 0 &&
      typeof stats.generation === 'string' &&
      stats.snapshot_id === initial.snapshot &&
      stats.generation === initial.snapshot
    if (!echoed) {
      snapshotId = ''
      const current =
        typeof stats.snapshot_id === 'string' && stats.snapshot_id.length > 0
          ? stats.snapshot_id
          : typeof stats.generation === 'string' && stats.generation.length > 0
            ? stats.generation
            : null
      if (
        initial.mount !== undefined &&
        normalizeSearchMode(initial.mode) === 'full'
      ) {
        statsEl.textContent = current
          ? `Pinned snapshot unavailable · server currently serves ${current}`
          : 'Pinned snapshot unavailable · no fallback to the loaded snapshot'
        showMountScopeUnavailable({
          q: searchQueryForMode(initial.q ?? '', 'full'),
          mount: initial.mount,
          pin: initial.snapshot,
          reason: `pinned snapshot ${initial.snapshot} is unavailable on this loaded server${
            current ? ` (currently serving ${current})` : ''
          }`,
          urlState: { ...initial, mode: 'full' },
        })
        return
      }
      if (
        initial.mount !== undefined &&
        normalizeSearchMode(initial.mode) === 'basename'
      ) {
        statsEl.textContent = current
          ? `Pinned snapshot unavailable · server currently serves ${current}`
          : 'Pinned snapshot unavailable · no fallback to the loaded snapshot'
        showBasenameMountScopeUnavailable({
          q: searchQueryForMode(initial.q ?? '', 'basename'),
          mount: initial.mount,
          pin: initial.snapshot,
          reason: `pinned snapshot ${initial.snapshot} is unavailable on this loaded server${
            current ? ` (currently serving ${current})` : ''
          }`,
          urlState: { ...initial, mode: 'basename' },
        })
        return
      }
      showPinnedSnapshotUnavailable(initial.snapshot, current)
      return
    }
  } else if (!stats.snapshot_id) {
    showSnapshotError(new SnapshotError('index returned an empty snapshot id'), false, {
      invalidateSidebarTree: true,
    })
    return
  }
  snapshotId = stats.snapshot_id
  const coverageOrigins = new Set<string>()
  if (stats.coverage && Array.isArray(stats.coverage.by_origin)) {
    for (const row of stats.coverage.by_origin) {
      if (
        row &&
        typeof row.origin === 'string' &&
        row.origin.length > 0
      ) {
        coverageOrigins.add(row.origin)
      }
    }
  }
  snapshotCoverageOrigins = {
    snapshot: stats.snapshot_id,
    origins: [...coverageOrigins],
  }
  viewPinnedSnapshotId = initial.snapshot ?? null
  viewPinnedSnapshotUnavailable = false
  // Discover optional Full-text mount filtering early for Full/search-root
  // views. File/directory permalinks do not trigger workspace discovery until
  // a Full search is actually used, preserving existing permalink behavior.
  if (!initialShowsFileOrDir && initialMode === 'full' && snapshotId) {
    void ensureWorkspaceMountCatalog(snapshotId)
  }
  await loadDirectoryPaginationCapability()
  if (
    !initialShowsFileOrDir &&
    initialMode === 'basename' &&
    fileBasenameCapability &&
    snapshotId
  ) {
    void ensureWorkspaceMountCatalog(snapshotId)
  }
  let text = `${stats.indexed_files} files · ${stats.symbols} symbols · ${stats.refs} refs · ${stats.generation}`
  if (stats.coverage) {
    const covered = stats.coverage.by_origin
      .filter((c) => c.state === 'covered')
      .reduce((n, c) => n + c.count, 0)
    text += ` · L2 ${covered} covered, ${stats.coverage.uncovered_snapshot_files} uncovered`
    if (stats.coverage.skipped_scip_documents > 0) {
      text += `, ${stats.coverage.skipped_scip_documents} SCIP skipped`
    }
  }
  statsEl.textContent = text
  statsEl.textContent += ` · build ${BUILD_LABEL}`
  normalStatsText = statsEl.textContent
  try {
    await loadTree(treeEl, '')
  } catch (e) {
    treeEl.appendChild(el('div', 'error', String(e)))
  }
  if (
    initial.q ||
    initial.path ||
    initial.dir !== undefined ||
    (initialMode === 'full' && initial.mount !== undefined) ||
    (initialMode === 'basename' && initial.mount !== undefined) ||
    (initialMode === 'literal-paged' && initial.mount !== undefined)
  ) {
    // Scoped Full/Exact-filename URLs enter synchronous validation/pending
    // completion even when q is empty; never clear the URL meanwhile.
    await applyUrlState(initial)
  } else {
    invalidatePendingMountScope()
    invalidateUnresolvedMountScope()
    invalidatePendingBasenameMountScope()
    invalidateUnresolvedBasenameMountScope()
    selectedMount = null
    selectedBasenameMount = null
    searchQuery = ''
    searchContainer = ''
    searchMount = null
    searchOffset = 0
    searchShown = 0
    searchPending = null
    resultsEl.replaceChildren()
    history.replaceState({}, '', location.pathname)
  }
}

void bootstrap()
