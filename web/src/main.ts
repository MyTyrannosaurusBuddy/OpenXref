import { basicSetup, EditorView } from 'codemirror'
import './style.css'
import { Compartment, EditorState } from '@codemirror/state'
import { oneDark } from '@codemirror/theme-one-dark'
import { cpp } from '@codemirror/lang-cpp'
import { java } from '@codemirror/lang-java'
import { python } from '@codemirror/lang-python'
import { javascript } from '@codemirror/lang-javascript'
import { rust } from '@codemirror/lang-rust'
import type { Extension } from '@codemirror/state'

// ---------------------------------------------------------------------------
// API types
// ---------------------------------------------------------------------------

interface SearchHit {
  path: string
  line: number
  col: number
  text: string
  kind: string
}
interface SearchResponse {
  hits: SearchHit[]
  total_hits: number
  files_matched: number
  candidate_files: number
  scanned_files: number
  truncated: boolean
  full_scan: boolean
  degraded: boolean
  generation: string
}
interface Sym {
  id: number
  name: string
  kind: string
  line: number
  col: number
  end_line: number
  end_col: number
}
interface Ref extends Sym {
  status: string
  target: number | null
}
interface FileResponse {
  path: string
  lang: string | null
  content: string
  symbols: Sym[]
  refs: Ref[]
}
interface XrefSymbol extends Sym {
  path: string
}
interface XrefLocation {
  path: string
  line: number
  col: number
  end_line: number
  end_col: number
  kind: string
  confidence: string | null
}
interface XrefResponse {
  definition: XrefSymbol | null
  references: XrefLocation[]
  via_reference: boolean
}
interface TreeEntry {
  path: string
  dir: boolean
  lang: string | null
}
interface Stats {
  generation: string
  files: number
  symbols: number
  refs: number
  indexed_files: number
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

async function api<T>(url: string): Promise<T> {
  const r = await fetch(url)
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

const encoder = new TextEncoder()

/** 1-based byte column for a UTF-16 offset within a line. */
function byteCol(line: string, utf16Offset: number): number {
  return encoder.encode(line.slice(0, utf16Offset)).length + 1
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

const searchInput = document.getElementById('search') as HTMLInputElement
const statsEl = document.getElementById('stats') as HTMLDivElement
const treeEl = document.getElementById('tree') as HTMLElement
const viewerEl = document.getElementById('viewer') as HTMLElement
const resultsEl = document.getElementById('results') as HTMLDivElement
const editorEl = document.getElementById('editor') as HTMLDivElement
const welcomeEl = document.getElementById('welcome') as HTMLDivElement
const xrefEl = document.getElementById('xref') as HTMLElement

let currentPath: string | null = null
let currentFile: FileResponse | null = null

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
      basicSetup,
      oneDark,
      langCompartment.of([]),
      EditorView.domEventHandlers({
        click: (event, v) => {
          const pos = v.posAtCoords({ x: event.clientX, y: event.clientY })
          if (pos == null || !currentPath) return false
          const line = v.state.doc.lineAt(pos)
          void showXref(line.number, byteCol(line.text, pos - line.from))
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
      `/api/search?q=${encodeURIComponent(q)}&limit=500`,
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
    `${res.hits.length} hits in ${res.files_matched} files · ` +
    `${res.candidate_files} candidates, ${res.scanned_files} scanned` +
    `${res.full_scan ? ' (full scan)' : ''}${res.truncated ? ' (truncated)' : ''}` +
    `${res.degraded ? ' (degraded: unsupported regex)' : ''} · ${res.generation}`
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
      row.append(el('span', 'ln', String(h.line)), el('span', 'tx', h.text))
      row.onclick = () => void openFile(path, h.line)
      group.appendChild(row)
    }
    resultsEl.appendChild(group)
  }
  if (res.hits.length === 0) {
    resultsEl.appendChild(el('div', 'loading', 'No matches.'))
  }
}

// ---------------------------------------------------------------------------
// File viewer
// ---------------------------------------------------------------------------

async function openFile(path: string, line?: number) {
  try {
    const res = await api<FileResponse>(`/api/file?path=${encodeURIComponent(path)}`)
    currentPath = path
    currentFile = res
    show('editor')
    view.dispatch({
      changes: { from: 0, to: view.state.doc.length, insert: res.content },
      effects: langCompartment.reconfigure(langExt(res.lang)),
    })
    if (line) scrollToLine(line)
    clearXref()
  } catch (e) {
    resultsEl.replaceChildren(el('div', 'error', String(e)))
    show('results')
  }
}

function scrollToLine(line: number) {
  if (line < 1 || line > view.state.doc.lines) return
  const l = view.state.doc.line(line)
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

async function showXref(line: number, col: number) {
  if (!currentPath) return
  try {
    const res = await api<XrefResponse>(
      `/api/xref?path=${encodeURIComponent(currentPath)}&line=${line}&col=${col}`,
    )
    renderXref(res, line, col)
  } catch (e) {
    xrefEl.replaceChildren(el('div', 'error', String(e)))
  }
}

function renderXref(res: XrefResponse, line: number, col: number) {
  xrefEl.replaceChildren()
  if (!res.definition) {
    xrefEl.appendChild(
      el('div', 'xref-empty', `No definition or resolved reference at ${line}:${col}.`),
    )
    return
  }
  const d = res.definition
  const head = el('div', 'xref-def')
  head.append(
    el('div', 'xref-kind', `${d.kind}${res.via_reference ? ' · via reference' : ''}`),
    el('div', 'xref-name', d.name),
  )
  const loc = el('button', 'xref-loc', `${d.path}:${d.line}:${d.col}`)
  loc.onclick = () => void openFile(d.path, d.line)
  head.appendChild(loc)
  xrefEl.appendChild(head)

  xrefEl.appendChild(el('div', 'xref-title', `References (${res.references.length})`))
  if (res.references.length === 0) {
    xrefEl.appendChild(el('div', 'xref-empty', 'No references found.'))
  }
  for (const r of res.references) {
    const b = el('button', 'xref-ref')
    b.append(
      el('span', 'xref-ref-loc', `${r.path}:${r.line}:${r.col}`),
      el('span', 'xref-ref-kind', `${r.kind}${r.confidence ? ` · ${r.confidence}` : ''}`),
    )
    b.onclick = () => void openFile(r.path, r.line)
    xrefEl.appendChild(b)
  }
}

// ---------------------------------------------------------------------------
// File tree
// ---------------------------------------------------------------------------

async function loadTree(container: HTMLElement, path: string) {
  const res = await api<{ entries: TreeEntry[] }>(
    `/api/tree?path=${encodeURIComponent(path)}&depth=1`,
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
    const stats = await api<Stats>('/api/stats')
    statsEl.textContent =
      `${stats.indexed_files} files · ${stats.symbols} symbols · ${stats.refs} refs · ${stats.generation}`
  } catch {
    statsEl.textContent = 'no index'
  }
  try {
    await loadTree(treeEl, '')
  } catch (e) {
    treeEl.appendChild(el('div', 'error', String(e)))
  }
})()
