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
  limits?: { tree_page_size_max?: number }
  features?: {
    tree_direct_children_pagination?: boolean
    tree_descendant_top_k?: boolean
    file_history?: boolean
    file_history_pages?: boolean
    directory_history?: boolean
    directory_history_pages?: boolean
    /** #129 stored SCIP single-hop relationship browsing capability. */
    relationships?: boolean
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
  }
  file_diff_pair?: {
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
function showPinnedSnapshotUnavailable(pinned: string, current: string) {
  invalidateBasenamePrefixSuggestions()
  invalidatePathPrefixSuggestions()
  invalidateSymbolPrefixSuggestions()
  invalidatePathPrefixSearch()
  viewPinnedSnapshotId = pinned
  viewPinnedSnapshotUnavailable = true
  statsEl.textContent = `Pinned snapshot unavailable · server currently serves ${current}`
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
      `Pinned snapshot ${pinned} is unavailable. This server only serves the currently loaded snapshot ${current}; this permalink cannot open the original snapshot.`,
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

function restoreNormalStats() {
  if (!snapshotErrorShown && normalStatsText) {
    statsEl.textContent = normalStatsText
  }
}

function showSnapshotError(
  error: unknown,
  preserveSymbolSuggestions = false,
) {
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
  /** Literal container input for qualified symbol history entries. */
  container?: string
}

function normalizeSearchMode(value: string | null | undefined): SearchMode {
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
    container: params.has('container') ? params.get('container') ?? '' : undefined,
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
  const suffix = params.toString()
  const url = `${location.pathname}${suffix ? `?${suffix}` : ''}`
  if (mode === 'replace') history.replaceState(state, '', url)
  else history.pushState(state, '', url)
  syncFilePermalink(state)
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
const qualifiedContainerInput = document.getElementById(
  'symbol-qualified-container',
) as HTMLInputElement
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
/** Symbol-name prefix mode (#106) requires both #103 candidates and #105
 * single-identity location lookup; neither feature degrades to another mode. */
let symbolNamePrefixCapability = false
/** Symbol-substring mode (#110) requires both #109 substring candidates
 * (default disabled) and #105 single-identity location lookup for selecting a
 * candidate; missing capabilities never render as an empty result. */
let symbolNameSubstringCapability = false
let symbolNameQualifiedCapability = false
let symbolLocationCapability = false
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
/** Directory page size when the backend advertises #38 pagination. */
const DIRECTORY_PAGE_SIZE = 50
/** Hard client cap on rendered directory rows; reaching it stops pagination. */
const DIRECTORY_ROW_LIMIT = 1000
type DirectoryPaginationMode = 'unknown' | 'paged' | 'legacy' | 'error'
let directoryPaginationMode: DirectoryPaginationMode = 'unknown'
let directoryPageSizeMax = DIRECTORY_PAGE_SIZE
let directoryCapabilityError: string | null = null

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

async function loadDirectoryPaginationCapability() {
  directoryPaginationMode = 'unknown'
  directoryPageSizeMax = DIRECTORY_PAGE_SIZE
  directoryCapabilityError = null
  fileHistoryCapability = null
  fileHistoryPagesCapability = null
  directoryHistoryCapability = false
  directoryHistoryPagesCapability = false
  treeDescendantCapability = false
  relationshipsCapability = false
  fileBasenameCapability = false
  fileBasenamePrefixCapability = false
  filePathPrefixCapability = false
  symbolNamePrefixCapability = false
  symbolNameSubstringCapability = false
  symbolNameQualifiedCapability = false
  symbolLocationCapability = false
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
    directoryHistoryCapability = caps.features?.directory_history === true
    directoryHistoryPagesCapability =
      caps.features?.directory_history_pages === true
    treeDescendantCapability =
      caps.features?.tree_descendant_top_k === true
    relationshipsCapability = caps.features?.relationships === true
    fileBasenameCapability = caps.features?.file_basename_top_k === true
    fileBasenamePrefixCapability = caps.features?.file_basename_prefix_top_k === true
    filePathPrefixCapability =
      Array.isArray(caps.endpoints) &&
      caps.endpoints.includes('/api/v1/files/prefix')
    symbolNamePrefixCapability = caps.features?.symbol_name_prefix_top_k === true
    symbolNameSubstringCapability =
      caps.features?.symbol_name_substring_top_k === true
    symbolNameQualifiedCapability =
      caps.features?.symbol_name_qualified_top_k === true
    symbolLocationCapability = caps.features?.symbol_location_by_id === true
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
  } catch (e) {
    if (e instanceof ApiError && e.status === 404) {
      fileHistoryCapability = false
      fileHistoryPagesCapability = false
      directoryHistoryCapability = false
      directoryHistoryPagesCapability = false
      treeDescendantCapability = false
      relationshipsCapability = false
      fileBasenameCapability = false
      fileBasenamePrefixCapability = false
      filePathPrefixCapability = false
      symbolNamePrefixCapability = false
      symbolNameSubstringCapability = false
      symbolNameQualifiedCapability = false
      symbolLocationCapability = false
      refsExactPathCapability = false
      fileBlameCapability = false
      fileDiffCapability = false
      fileDiffPair = null
      fileFindCapability = false
      directoryPaginationMode = 'legacy'
      syncBasenameModeOptions()
      return
    }
    // Transient failure (5xx/network/parse): never silently downgrade to the
    // unbounded legacy directory request; expose an explicit retryable error.
    fileHistoryPagesCapability = false
    directoryHistoryCapability = false
    directoryHistoryPagesCapability = false
    treeDescendantCapability = false
    relationshipsCapability = false
    fileBasenameCapability = false
    fileBasenamePrefixCapability = false
    filePathPrefixCapability = false
    symbolNamePrefixCapability = false
    symbolNameSubstringCapability = false
    symbolNameQualifiedCapability = false
    symbolLocationCapability = false
    refsExactPathCapability = false
    fileDiffCapability = false
    fileDiffPair = null
    fileFindCapability = false
    directoryPaginationMode = 'error'
    directoryCapabilityError = String(e)
    syncBasenameModeOptions()
  }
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
  syncSymbolQualifiedContainerInput()
}

function syncSymbolQualifiedContainerInput() {
  const active =
    normalizeSearchMode(searchModeEl.value) === 'symbol-qualified' &&
    symbolNameQualifiedModeAvailable()
  qualifiedContainerInput.hidden = !active
  qualifiedContainerInput.disabled = !active
  if (!active) qualifiedContainerImeComposing = false
}

/** Absolute source line (0-based) of the first line in the editor. */
let currentStartLine = 0
/** Exclusive 0-based end line of the currently loaded file window. */
let currentEndLine = 0
/** 1-based last real Git line number in the loaded window. The file API's
 * trailing empty split entry for a final newline is not a Git line. */
let currentBlameEndLine = 0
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
    mode === 'symbol-qualified'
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
  if (!query) return
  const requestContainer = mode === 'symbol-qualified' ? qualifiedContainerInput.value : ''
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
  const requestPin = snapshotId
  const requestId = ++searchRequestSeq
  invalidatePathPrefixSearch()
  invalidateSymbolPrefixLocation()
  restoreNormalStats()
  searchMode = mode
  searchModeEl.value = mode
  syncSymbolQualifiedContainerInput()
  const epoch = ++viewEpoch
  // A search is a new view intent: any in-flight file or xref response from
  // the previous view must not commit UI or rewrite the URL.
  ++detailEpoch
  searchQuery = query
  searchContainer = requestContainer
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
    // snapshot. Existing Full/File/etc. history semantics stay unpinned.
    recordState(
      mode === 'symbol-qualified'
        ? { q: query, mode, container: requestContainer, snapshot: requestPin }
        : isPinnedSearchMode(mode)
          ? { q: query, mode, snapshot: requestPin }
          : { q: query, mode },
      'push',
    )
  }
  currentPath = null
  currentEndLine = 0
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
  const isStale = () =>
    epoch !== viewEpoch ||
    requestId !== searchRequestSeq ||
    searchMode !== mode ||
    searchQuery !== query ||
    searchContainer !== requestContainer ||
    snapshotId !== requestPin ||
    (pathPrefixFirstPage !== null &&
      activePathPrefixFirstPage !== pathPrefixFirstPage) ||
    (symbolPrefixFirstPage !== null &&
      activeSymbolPrefixFirstPage !== symbolPrefixFirstPage) ||
    (symbolSubstringFirstPage !== null &&
      activeSymbolSubstringFirstPage !== symbolSubstringFirstPage) ||
    (symbolQualifiedFirstPage !== null &&
      activeSymbolQualifiedFirstPage !== symbolQualifiedFirstPage)
  try {
    const res = await fetchSearchPage(mode, query, 0, requestPin, requestContainer)
    if (isStale()) return
    renderSearchPage(mode, res, false)
    if (opts.restoreSearchFocus) restoreSearchFocus(epoch)
  } catch (e) {
    if (isStale()) return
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
  }
}

type OffsetSearchPage =
  | { kind: 'full'; res: SearchResponse }
  | { kind: 'symbols'; res: SymbolSearchResponse }
  | { kind: 'files'; res: FileSearchResponse }
type SearchPage =
  | OffsetSearchPage
  | { kind: 'path-prefix'; res: FilePathPrefixResponse }
  | { kind: 'basename'; res: FileBasenameResponse }
  | { kind: 'basename-prefix'; res: FileBasenamePrefixResponse }
  | { kind: 'symbol-prefix'; res: SymbolNamePrefixResponse }
  | { kind: 'symbol-substring'; res: SymbolNameSubstringResponse }
  | { kind: 'symbol-qualified'; res: SymbolNameQualifiedResponse }

let searchQuery = ''
let searchContainer = ''
let searchOffset = 0
let searchShown = 0
let searchRequestSeq = 0
let resultFocusIndex = 0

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
      `Locate ${entry.name} (${entry.kind}, lang ${entry.lang || 'none'}, ${entry.scheme}, container ${entry.container ?? 'none'}, symbol ${entry.symbol_id}) in snapshot ${res.snapshot_id}`,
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

async function fetchSearchPage(
  mode: SearchMode,
  query: string,
  offset: number,
  requestPin: string = snapshotId,
  container: string = searchContainer,
): Promise<SearchPage> {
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
  const res = await api<SearchResponse>(
    `/api/v1/search?q=${qs(query)}&limit=100&offset=${offset}${pin}`,
    { expectedSnapshot: requestPin },
  )
  return { kind: 'full', res }
}

let searchPending: {
  query: string
  mode: SearchMode
  offset: number
} | null = null

async function loadMoreSearch() {
  if (!searchQuery || !snapshotId) return
  const query = searchQuery
  const mode = searchMode
  const offset = searchOffset
  const requestPin = snapshotId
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
    searchPending.offset === offset
  ) {
    return
  }
  const pending = { query, mode, offset }
  searchPending = pending
  const epoch = viewEpoch
  const button = resultsEl.querySelector<HTMLButtonElement>('.search-more')
  if (button) {
    button.disabled = true
    button.textContent = 'Loading…'
  }
  try {
    const res = await fetchSearchPage(mode, query, offset, requestPin)
    if (
      epoch !== viewEpoch ||
      searchQuery !== query ||
      searchMode !== mode ||
      searchOffset !== offset ||
      snapshotId !== requestPin
    ) {
      return
    }
    renderSearchPage(mode, res, true)
  } catch (e) {
    if (epoch !== viewEpoch || snapshotId !== requestPin) return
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
  if (page.kind === 'basename' || page.kind === 'basename-prefix') {
    if (!append) {
      resultFocusIndex = 0
      resultsEl.replaceChildren()
    }
    if (page.kind === 'basename') renderBasenameResults(page.res)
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
    renderFullResults(page.res, append)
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

function renderFullResults(res: SearchResponse, append: boolean) {
  searchShown += res.hits.length
  const moreNote = paginationNote(res.complete, res.next_offset)
  searchMeta(
    `${searchShown} shown · ${res.candidate_files} candidates, ${res.scanned_files} scanned` +
      `${res.full_scan ? ' (full scan)' : ''}${res.truncated ? ' (truncated)' : ''}` +
      `${moreNote} · ${res.snapshot_id}`,
    append,
  )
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
    resultsEl.appendChild(el('div', 'loading', 'No matches.'))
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
  for (const entry of res.entries) {
    const row = el('button', 'hit symbol-prefix-hit')
    row.type = 'button'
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
      `Locate ${entry.name} (${entry.kind}, lang ${entry.lang || 'none'}, ${entry.scheme}, container ${entry.container ?? 'none'}, symbol ${entry.symbol_id}) in snapshot ${res.snapshot_id}`,
      (intent) =>
        selectSymbolPrefixCandidate(entry, res, row, intent),
    )
    resultsEl.appendChild(row)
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
  for (const entry of res.entries) {
    const row = el('button', 'hit symbol-substring-hit')
    row.type = 'button'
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
      `Locate ${entry.name} (${entry.kind}, lang ${entry.lang || 'none'}, ${entry.scheme}, container ${entry.container ?? 'none'}, symbol ${entry.symbol_id}) in snapshot ${res.snapshot_id}`,
      (intent) =>
        selectSymbolSubstringCandidate(entry, res, row, intent),
    )
    resultsEl.appendChild(row)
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
  for (const entry of res.entries) {
    const row = el('button', 'hit symbol-qualified-hit')
    row.type = 'button'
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
      `Locate ${entry.name} (${entry.kind}, lang ${entry.lang || 'none'}, ${entry.scheme}, container ${entry.container ?? 'none'}, symbol ${entry.symbol_id}) in snapshot ${res.snapshot_id}`,
      (intent) => selectSymbolQualifiedCandidate(entry, res, row, intent),
    )
    resultsEl.appendChild(row)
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
  currentPath = null
  currentEndLine = 0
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
    if (epoch !== viewEpoch || detail !== detailEpoch || fileHistoryPanel || fileBlamePanel || fileDiffPanel) return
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
    if (epoch === viewEpoch && detail === detailEpoch && !fileHistoryPanel && !fileBlamePanel && !fileDiffPanel) {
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
    // Old content may still be on screen until the new file arrives; it must
    // not accept clicks that would use the new request's coordinates.
    currentPath = null
    currentFilePin = null
    currentEndLine = 0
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
      currentPath = null
      currentFilePin = null
      currentEndLine = 0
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
    const trailingSyntheticEmpty =
      res.end_line === res.total_lines &&
      res.lines.length > 0 &&
      res.lines[res.lines.length - 1] === ''
    currentBlameEndLine = trailingSyntheticEmpty ? res.end_line - 1 : res.end_line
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
  fileBlameToken += 1
  fileBlamePanel = null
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
}

/** A symbol/include or history panel action supersedes an open blame panel
 * without touching the file view or incrementing viewEpoch/detailEpoch. */
function dismissFileBlamePanel() {
  if (!fileBlamePanel) return
  fileBlameToken += 1
  fileBlamePanel = null
}

/** A symbol/include/history/blame action supersedes an open diff panel
 * without touching the file view or incrementing viewEpoch/detailEpoch. */
function dismissFileDiffPanel() {
  if (!fileDiffPanel) return
  fileDiffToken += 1
  fileDiffPanel = null
}

function formatHistoryTime(seconds: number): string {
  if (!Number.isFinite(seconds)) return String(seconds)
  return new Date(seconds * 1000).toISOString()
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

function renderFileHistory(panel: HTMLElement, res: FileHistoryResponse) {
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
    for (const entry of res.entries) list.appendChild(renderFileHistoryEntryRow(entry))
    body.appendChild(list)
  }
  panel.appendChild(body)
}

function renderFileHistoryEntryRow(entry: FileHistoryEntry): HTMLElement {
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

function appendPagedHistoryEntries(
  session: FileHistoryPageSession,
  entries: FileHistoryEntry[],
) {
  if (!session.listEl) return
  for (const entry of entries) {
    session.listEl.appendChild(renderFileHistoryEntryRow(entry))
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
    appendPagedHistoryEntries(session, res.entries)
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
    appendPagedHistoryEntries(session, res.entries)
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
    appendPagedHistoryEntries(session, res.entries)
    updatePagedHistoryView(session, res)
  } catch (e) {
    if (!isFileHistoryPageSessionCurrent(session)) return
    loading.remove()
    renderPagedHistoryError(session, e)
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
    (xrefEl.querySelector('.file-history-panel .file-history-loading') ||
      activeFileHistoryPageSession?.inFlight ||
      activeFileHistoryPageSession?.restarting)
  ) {
    return
  }
  dismissFileBlamePanel()
  dismissFileDiffPanel()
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
  const isCurrent = () =>
    fileHistoryPanel?.token === token &&
    token === fileHistoryToken &&
    epoch === viewEpoch &&
    detail === detailEpoch &&
    currentPath === path &&
    snapshotId === snapshot &&
    panel.isConnected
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
    renderFileHistory(panel, res)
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

async function openFileDiff() {
  dismissFileHistoryPanel()
  dismissFileBlamePanel()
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
    if (epoch !== viewEpoch || detail !== detailEpoch || fileHistoryPanel || fileBlamePanel || fileDiffPanel) return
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
    if (detail === detailEpoch && !fileHistoryPanel && !fileBlamePanel && !fileDiffPanel) {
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
// File tree
// ---------------------------------------------------------------------------

async function loadTree(container: HTMLElement, path: string) {
  let res: { entries: TreeEntry[] }
  try {
    res = await api<{ entries: TreeEntry[] }>(
      `/api/v1/tree?path=${qs(path)}&depth=1`,
    )
  } catch (e) {
    if (isSnapshotError(e)) {
      showSnapshotError(e)
      return
    }
    container.appendChild(el('div', 'error', String(e)))
    return
  }
  for (const entry of res.entries) {
    const row = el('div', entry.dir ? 'tree-dir' : 'tree-file')
    row.textContent = entry.path.split('/').pop() ?? entry.path
    if (entry.dir) {
      const children = el('div', 'tree-children')
      children.hidden = true
      row.onclick = () => {
        if (children.hidden && children.childElementCount === 0) {
          void loadTree(children, entry.path)
        }
        children.hidden = !children.hidden
        row.classList.toggle('open', !children.hidden)
      }
      container.append(row, children)
    } else {
      row.onclick = () => void openFile(entry.path)
      container.appendChild(row)
    }
  }
}

// ---------------------------------------------------------------------------
// Init
// ---------------------------------------------------------------------------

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
  invalidatePathPrefixSearch()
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
  if (state.path) {
    const line0 = state.line !== undefined ? state.line - 1 : undefined
    const char0 = state.char !== undefined ? state.char - 1 : undefined
    await openFile(state.path, line0, char0, { recordHistory: false })
  } else if (state.dir !== undefined) {
    await showDirectory(state.dir, false)
  } else if (q) {
    await runSearch(q, false, mode, {
      restoreSearchFocus: opts.restoreSearchFocus === true,
    })
  } else {
    currentPath = null
    clearXref()
    clearSpanDecorations()
    show('welcome')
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

searchModeEl.addEventListener('change', () => {
  // A search-mode change is a new view intent even when the draft is empty
  // (early return below): old file-find results/highlights must not linger,
  // while the Find in file entry stays available for the current file view.
  invalidateFileFindForNavigation({ keepEntry: true })
  invalidateBasenamePrefixSuggestions()
  invalidatePathPrefixSuggestions()
  invalidateSymbolPrefixSuggestions()
  invalidatePathPrefixSearch()
  invalidateSymbolPrefixLocation()
  const mode = normalizeSearchMode(searchModeEl.value)
  syncSymbolQualifiedContainerInput()
  const q = searchQueryForMode(searchInput.value, mode)
  if (!q) {
    deactivateRenderedSymbolQualifiedResults()
    return
  }
  void runSearch(q, true, mode)
})

async function bootstrap() {
  clearXref()
  snapshotErrorShown = false
  snapshotCoverageOrigins = { snapshot: '', origins: [] }
  statsEl.textContent = 'Loading index…'
  let stats: Stats
  try {
    stats = await api<Stats>('/api/v1/stats', { requireSnapshot: false })
  } catch (e) {
    statsEl.replaceChildren(
      el('span', 'error', `Index unavailable: ${String(e)}`),
    )
    const retry = el('button', 'file-link', 'Retry')
    retry.onclick = () => void bootstrap()
    statsEl.appendChild(retry)
    treeEl.replaceChildren()
    return
  }
  if (!stats.snapshot_id) {
    showSnapshotError(new SnapshotError('index returned an empty snapshot id'))
    return
  }
  const initial = readUrlState()
  if (initial.snapshot && initial.snapshot !== stats.snapshot_id) {
    snapshotId = ''
    showPinnedSnapshotUnavailable(initial.snapshot, stats.snapshot_id)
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
  await loadDirectoryPaginationCapability()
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
  if (initial.q || initial.path || initial.dir !== undefined) {
    await applyUrlState(initial)
  } else {
    history.replaceState({}, '', location.pathname)
  }
}

void bootstrap()
