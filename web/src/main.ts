import { EditorView, lineNumbers, highlightActiveLine, highlightActiveLineGutter, drawSelection, dropCursor, keymap } from '@codemirror/view'
import { Compartment, EditorState } from '@codemirror/state'
import { history, defaultKeymap, historyKeymap } from '@codemirror/commands'
import { oneDark } from '@codemirror/theme-one-dark'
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
interface TargetLocation {
  path: string
  start_line: number
  start_character: number
  end_line: number
  end_character: number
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
  /** Set when an L1 target was promoted to its proven SCIP alias. */
  via?: string | null
  /** Contexts supporting this target (ref origins / definition origins). */
  origins?: string[]
}
interface XrefResponse {
  snapshot_id: string
  status: 'resolved' | 'ambiguous' | 'unresolved' | 'unsupported'
  targets: Target[]
  refs_for: number | null
  refs_endpoint: string
  via_reference: boolean
  candidate_count: number | null
  candidates_truncated: boolean
}
interface RefLocation {
  path: string
  kind: string
  status: string
  confidence: string | null
  start_line: number
  start_character: number
  end_line: number
  end_character: number
}
interface RefsResponse {
  snapshot_id: string
  references: RefLocation[]
  next_offset: number | null
  complete: boolean
}
interface TreeEntry {
  path: string
  dir: boolean
  lang: string | null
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

async function api<T>(url: string): Promise<T> {
  const r = await fetch(`${API_BASE}${url}`)
  if (!r.ok) {
    const body = await r.json().catch(() => ({ error: r.statusText }))
    throw new Error(body.error || r.statusText)
  }
  return r.json() as Promise<T>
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
// State
// ---------------------------------------------------------------------------

const searchInput = document.getElementById('search') as HTMLInputElement
const statsEl = document.getElementById('stats') as HTMLDivElement
const treeEl = document.getElementById('tree') as HTMLElement
const resultsEl = document.getElementById('results') as HTMLDivElement
const editorEl = document.getElementById('editor') as HTMLDivElement
const filebarEl = document.getElementById('filebar') as HTMLDivElement
const welcomeEl = document.getElementById('welcome') as HTMLDivElement
const xrefEl = document.getElementById('xref') as HTMLElement

let snapshotId = ''
let currentPath: string | null = null
/** Absolute source line (0-based) of the first line in the editor. */
let currentStartLine = 0
let currentTotalLines = 0

/** Lines loaded before/after a target line. */
const WINDOW_BEFORE = 200
const WINDOW_SIZE = 1000

// The gutter renders absolute source line numbers for the loaded window.
let gutterOffset = 0

const langCompartment = new Compartment()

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
    case 'typescript':
      return javascript({ typescript: lang === 'typescript' })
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
      lineNumbers({ formatNumber: (n) => String(n + gutterOffset) }),
      highlightActiveLineGutter(),
      highlightActiveLine(),
      drawSelection(),
      dropCursor(),
      history(),
      keymap.of([...defaultKeymap, ...historyKeymap]),
      oneDark,
      langCompartment.of([]),
      EditorView.domEventHandlers({
        click: (event, v) => {
          const pos = v.posAtCoords({ x: event.clientX, y: event.clientY })
          if (pos == null || !currentPath) return false
          const line = v.state.doc.lineAt(pos)
          // Absolute 0-based line and UTF-16 character.
          void showXref(currentStartLine + line.number - 1, pos - line.from)
          return false
        },
      }),
    ],
  }),
  parent: editorEl,
})

// Debug handle for UI automation (harmless in production).
;(window as unknown as { __xrefView?: EditorView }).__xrefView = view

// ---------------------------------------------------------------------------
// Views
// ---------------------------------------------------------------------------

function show(which: 'welcome' | 'results' | 'editor') {
  welcomeEl.hidden = which !== 'welcome'
  resultsEl.hidden = which !== 'results'
  editorEl.hidden = which !== 'editor'
  filebarEl.hidden = which !== 'editor'
}

// ---------------------------------------------------------------------------
// Search
// ---------------------------------------------------------------------------

async function doSearch() {
  const q = searchInput.value.trim()
  if (!q) return
  show('results')
  resultsEl.replaceChildren(el('div', 'loading', 'Searching…'))
  try {
    const res = await api<SearchResponse>(
      `/api/v1/search?q=${qs(q)}&limit=500${snapshotId ? `&snapshot_id=${qs(snapshotId)}` : ''}`,
    )
    renderResults(res)
  } catch (e) {
    resultsEl.replaceChildren(el('div', 'error', String(e)))
  }
}

function renderResults(res: SearchResponse) {
  resultsEl.replaceChildren()
  const meta = el('div', 'meta')
  meta.textContent =
    `${res.hits.length} hits · ${res.candidate_files} candidates, ${res.scanned_files} scanned` +
    `${res.full_scan ? ' (full scan)' : ''}${res.truncated ? ' (truncated)' : ''}` +
    `${res.complete ? '' : ' · incomplete'} · ${res.snapshot_id}`
  resultsEl.appendChild(meta)

  const groups = new Map<string, SearchHit[]>()
  for (const h of res.hits) {
    const arr = groups.get(h.path) ?? []
    arr.push(h)
    groups.set(h.path, arr)
  }
  for (const [path, hits] of groups) {
    const group = el('div', 'group')
    const title = el('button', 'file-link', path)
    title.onclick = () => void openFile(path)
    group.appendChild(title)
    for (const h of hits) {
      const row = el('button', 'hit')
      row.append(el('span', 'ln', String(h.start_line + 1)), el('span', 'tx', h.text))
      row.onclick = () => void openFile(path, h.start_line, h.start_character)
      group.appendChild(row)
    }
    resultsEl.appendChild(group)
  }
  if (res.hits.length === 0) {
    resultsEl.appendChild(el('div', 'loading', 'No matches.'))
  }
}

// ---------------------------------------------------------------------------
// File viewer (bounded window around the target line)
// ---------------------------------------------------------------------------

/**
 * Open a file. With a target line, load a bounded window around it and
 * remember its absolute start; without one, start at the beginning.
 */
async function openFile(path: string, targetLine0?: number, targetChar?: number) {
  try {
    const start = targetLine0 !== undefined ? Math.max(0, targetLine0 - WINDOW_BEFORE) : 0
    const end = start + WINDOW_SIZE
    const res = await api<FileResponse>(
      `/api/v1/file?path=${qs(path)}&start_line=${start}&end_line=${end}` +
        (snapshotId ? `&snapshot_id=${qs(snapshotId)}` : ''),
    )
    currentPath = path
    currentStartLine = res.start_line
    currentTotalLines = res.total_lines
    gutterOffset = res.start_line
    show('editor')
    filebarEl.textContent =
      `${path} · lines ${res.start_line + 1}–${res.end_line} of ${res.total_lines}`
    view.dispatch({
      changes: { from: 0, to: view.state.doc.length, insert: res.lines.join('\n') },
      effects: langCompartment.reconfigure(langExt(res.lang)),
    })
    if (targetLine0 !== undefined) {
      scrollToAbsolute(targetLine0)
      if (targetChar !== undefined) void showXref(targetLine0, targetChar)
    }
    clearXref()
  } catch (e) {
    resultsEl.replaceChildren(el('div', 'error', String(e)))
    show('results')
  }
}

/** Scroll to an absolute 0-based source line, reopening the window if needed. */
function scrollToAbsolute(line0: number) {
  const rel1 = line0 - currentStartLine + 1
  if (rel1 < 1 || rel1 > view.state.doc.lines) {
    // Outside the loaded window: reload centered on the target.
    if (currentPath) void openFile(currentPath, line0)
    return
  }
  const l = view.state.doc.line(rel1)
  view.dispatch({
    selection: { anchor: l.from },
    effects: EditorView.scrollIntoView(l.from, { y: 'center' }),
  })
}

// ---------------------------------------------------------------------------
// Cross references
// ---------------------------------------------------------------------------

function clearXref() {
  xrefEl.replaceChildren(el('div', 'xref-empty', 'Cross references appear here.'))
}

async function showXref(line0: number, char0: number) {
  if (!currentPath) return
  xrefEl.replaceChildren(el('div', 'loading', 'Resolving…'))
  try {
    const res = await api<XrefResponse>(
      `/api/v1/xref?path=${qs(currentPath)}&line=${line0}&character=${char0}` +
        (snapshotId ? `&snapshot_id=${qs(snapshotId)}` : ''),
    )
    renderXref(res)
  } catch (e) {
    xrefEl.replaceChildren(el('div', 'error', String(e)))
  }
}

function renderXref(res: XrefResponse) {
  xrefEl.replaceChildren()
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
      const loc = t.location
        ? `${t.location.path}:${t.location.start_line + 1}:${t.location.start_character + 1} · ${t.role}`
        : `external · ${t.scheme}:${t.raw_symbol}`
      b.append(
        el('span', 'xref-name', `${t.kind} ${t.name}`),
        el('span', 'xref-target-loc', loc),
      )
      b.onclick = () => void loadRefs(t.symbol_id, `${t.kind} ${t.name}`)
      head.appendChild(b)
    }
    xrefEl.appendChild(head)
    return
  }

  const t = res.targets[0]
  head.append(el('div', 'xref-name', `${t.kind} ${t.name}`))
  if (t.location) {
    const loc = el('button', 'xref-loc', `${t.location.path}:${t.location.start_line + 1}:${t.location.start_character + 1}`)
    loc.onclick = () => void openFile(t.location!.path, t.location!.start_line)
    head.appendChild(loc)
  } else {
    head.appendChild(el('div', 'xref-target-loc', `external · ${t.scheme}:${t.raw_symbol}`))
  }
  xrefEl.appendChild(head)
  if (res.refs_for != null) void loadRefs(res.refs_for, '')
}

async function loadRefs(symbolId: number, title: string) {
  const box = el('div', 'xref-refs')
  box.appendChild(el('div', 'xref-title', title || 'References'))
  box.appendChild(el('div', 'loading', 'Loading references…'))
  xrefEl.appendChild(box)
  try {
    const res = await api<RefsResponse>(
      `/api/v1/refs?symbol_id=${symbolId}&limit=200` +
        (snapshotId ? `&snapshot_id=${qs(snapshotId)}` : ''),
    )
    box.replaceChildren(el('div', 'xref-title', `${title || 'References'} (${res.references.length})`))
    if (res.references.length === 0) {
      box.appendChild(el('div', 'xref-empty', 'No references found.'))
    }
    for (const r of res.references) {
      const b = el('button', 'xref-ref')
      b.append(
        el('span', 'xref-ref-loc', `${r.path}:${r.start_line + 1}:${r.start_character + 1}`),
        el('span', 'xref-ref-kind', `${r.kind}${r.status ? ` · ${r.status}` : ''}${r.confidence ? ` · ${r.confidence}` : ''}`),
      )
      b.onclick = () => void openFile(r.path, r.start_line)
      box.appendChild(b)
    }
    if (!res.complete) box.appendChild(el('div', 'xref-empty', 'More references available.'))
  } catch (e) {
    box.replaceChildren(el('div', 'error', String(e)))
  }
}

// ---------------------------------------------------------------------------
// File tree
// ---------------------------------------------------------------------------

async function loadTree(container: HTMLElement, path: string) {
  const res = await api<{ entries: TreeEntry[] }>(
    `/api/v1/tree?path=${qs(path)}&depth=1`,
  )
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

searchInput.addEventListener('keydown', (e) => {
  if (e.key === 'Enter') void doSearch()
  if (e.key === 'Escape') {
    searchInput.value = ''
    searchInput.blur()
  }
})

void (async () => {
  clearXref()
  try {
    const stats = await api<Stats>('/api/v1/stats')
    snapshotId = stats.snapshot_id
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
  } catch {
    statsEl.textContent = 'no index'
  }
  try {
    await loadTree(treeEl, '')
  } catch (e) {
    treeEl.appendChild(el('div', 'error', String(e)))
  }
})()
