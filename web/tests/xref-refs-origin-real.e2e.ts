import { expect, test, type Page } from '@playwright/test'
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

function makeGate() {
  let release!: () => void
  let markStarted!: () => void
  const promise = new Promise<void>((resolve) => {
    release = resolve
  })
  const started = new Promise<void>((resolve) => {
    markStarted = resolve
  })
  return { promise, started, release, markStarted }
}

const ORIGIN_A = 'origin A 空格+%中文'
const ORIGIN_B = 'origin B'
const NOISE_COUNT = 512

function genFiles(label: 'A' | 'B'): Record<string, string> {
  const base = label === 'A' ? 4 : 14
  const files: Record<string, string> = {}
  files['src/defs.h'] = 'int target_fn(int x);\n'
  files['src/defs.c'] =
    `#include "defs.h"\n` +
    `int target_fn(int x) { return x + ${base}; } // GEN ${label} defs\n`
  const aMany: string[] = []
  for (let i = 0; i < 205; i += 1) {
    aMany.push(
      `int a_${i}(void) { return target_fn(${base + i}); } // GEN ${label} A\n`,
    )
  }
  files['src/a_many.c'] = aMany.join('')
  const bMany: string[] = []
  for (let i = 0; i < 12; i += 1) {
    bMany.push(
      `int b_${i}(void) { return target_fn(${base + 100 + i}); } // GEN ${label} B\n`,
    )
  }
  files['src/b_many.c'] = bMany.join('')
  const shared: string[] = []
  for (let i = 0; i < 3; i += 1) {
    shared.push(
      `int s_${i}(void) { return target_fn(${base + 200 + i}); } // GEN ${label} S\n`,
    )
  }
  files['src/shared.c'] = shared.join('')
  files['src/l1_only.c'] =
    `int l0(void) { return target_fn(${base + 300}); } // GEN ${label} L1\n` +
    `int l1(void) { return target_fn(${base + 301}); } // GEN ${label} L1\n`
  files['src/partial.c'] =
    `int p0(void) { return target_fn(${base + 400}); } // GEN ${label} P\n`
  files['src/switch.c'] =
    `int alpha_fn(void) { return ${label === 'A' ? 1 : 11}; } // GEN ${label} switch\n` +
    `int beta_fn(void) { return ${label === 'A' ? 2 : 12}; } // GEN ${label} switch\n`
  return files
}

function varint(value: number | bigint): Buffer {
  let v = typeof value === 'bigint' ? value : BigInt(value)
  const out: number[] = []
  do {
    let byte = Number(v & 0x7fn)
    v >>= 7n
    if (v > 0n) byte |= 0x80
    out.push(byte)
  } while (v > 0n)
  return Buffer.from(out)
}

function pbTag(field: number, wire: number): Buffer {
  return varint((field << 3) | wire)
}

function pbBytes(field: number, value: Buffer): Buffer {
  return Buffer.concat([pbTag(field, 2), varint(value.length), value])
}

function pbString(field: number, value: string): Buffer {
  return pbBytes(field, Buffer.from(value, 'utf8'))
}

function pbInt(field: number, value: number): Buffer {
  return Buffer.concat([pbTag(field, 0), varint(value)])
}

function pbPackedInts(field: number, values: number[]): Buffer {
  return pbBytes(field, Buffer.concat(values.map((value) => varint(value))))
}

function occurrence(
  line0: number,
  startColumn: number,
  endColumn: number,
  symbol: string,
  roleBits = 0,
): Buffer {
  return Buffer.concat([
    pbPackedInts(1, [line0, startColumn, endColumn]),
    pbString(2, symbol),
    pbInt(3, roleBits),
  ])
}

function lineOccurrence(
  content: string,
  line0: number,
  needle: string,
  symbol: string,
  roleBits = 0,
): Buffer {
  const lines = content.split('\n')
  const column = lines[line0].indexOf(needle)
  expect(column, `missing ${needle} on line ${line0}`).toBeGreaterThanOrEqual(0)
  return occurrence(line0, column, column + needle.length, symbol, roleBits)
}

function scipDocument(relPath: string, occurrences: Buffer[]): Buffer {
  return Buffer.concat([
    pbString(1, relPath),
    ...occurrences.map((occ) => pbBytes(2, occ)),
    pbString(4, 'cpp'),
    pbInt(6, 1),
  ])
}

function writeScipFixture(
  repo: string,
  files: Record<string, string>,
  which: 'A' | 'B',
  out: string,
) {
  const target = 'cxx . . . target_fn().'
  const docs: Buffer[] = []
  docs.push(
    scipDocument('src/defs.c', [
      lineOccurrence(files['src/defs.c'], 1, 'target_fn', target, 1),
    ]),
  )
  if (which === 'A') {
    const aLines = files['src/a_many.c'].split('\n').filter(Boolean)
    docs.push(
      scipDocument(
        'src/a_many.c',
        aLines.map((_, i) =>
          lineOccurrence(files['src/a_many.c'], i, 'target_fn', target, 0),
        ),
      ),
    )
    docs.push(scipDocument('src/b_many.c', []))
    const sLines = files['src/shared.c'].split('\n').filter(Boolean)
    docs.push(
      scipDocument(
        'src/shared.c',
        sLines.map((_, i) =>
          lineOccurrence(files['src/shared.c'], i, 'target_fn', target, 0),
        ),
      ),
    )
    const partialOccurrences = [
      lineOccurrence(files['src/partial.c'], 0, 'target_fn', target, 0),
    ]
    for (let i = 0; i < NOISE_COUNT; i += 1) {
      partialOccurrences.push(
        lineOccurrence(
          files['src/partial.c'],
          0,
          'target_fn',
          `cxx . . . noise${i}#`,
          0,
        ),
      )
    }
    docs.push(scipDocument('src/partial.c', partialOccurrences))
  } else {
    const bLines = files['src/b_many.c'].split('\n').filter(Boolean)
    docs.push(
      scipDocument(
        'src/b_many.c',
        bLines.map((_, i) =>
          lineOccurrence(files['src/b_many.c'], i, 'target_fn', target, 0),
        ),
      ),
    )
    docs.push(scipDocument('src/a_many.c', []))
    const sLines = files['src/shared.c'].split('\n').filter(Boolean)
    docs.push(
      scipDocument(
        'src/shared.c',
        sLines.map((_, i) =>
          lineOccurrence(files['src/shared.c'], i, 'target_fn', target, 0),
        ),
      ),
    )
  }
  const metadata = pbString(3, repo)
  const index = Buffer.concat([
    pbBytes(1, metadata),
    ...docs.map((doc) => pbBytes(2, doc)),
  ])
  fs.writeFileSync(out, index)
}

function stripOriginPostings(index: string, snapshot: string) {
  const db = new DatabaseSync(
    path.join(index, 'generations', snapshot, 'index.sqlite'),
  )
  try {
    db.exec(
      'DROP TABLE IF EXISTS ref_origin_occurrence_keys;' +
        " DELETE FROM meta WHERE key='ref_origin_occurrence_keys';" +
        ' PRAGMA wal_checkpoint(TRUNCATE);',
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
  legacyIndex: string
  genA: string
  genB: string
  commitA: string
  commitB: string
} {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-refs-origin-real-'))
  const repo = path.join(root, 'repo')
  const indexA = path.join(root, 'index-a')
  const indexB = path.join(root, 'index-b')
  const legacyIndex = path.join(root, 'legacy-index-a')
  fs.mkdirSync(repo, { recursive: true })
  git(repo, ['init', '-q'])
  git(repo, ['config', 'user.email', 'xref-refs-origin-real@example.test'])
  git(repo, ['config', 'user.name', 'Xref Refs Origin Real Test'])
  git(repo, ['config', 'core.autocrlf', 'false'])
  git(repo, ['config', 'commit.gpgsign', 'false'])
  const filesA = genFiles('A')
  for (const [rel, content] of Object.entries(filesA)) write(repo, rel, content)
  commitAll(repo, 'generation A')
  const commitA = git(repo, ['rev-parse', 'HEAD'])
  runChecked(binary, ['index', repo, '-o', indexA])
  const scipA = path.join(root, 'scip-A')
  const scipB = path.join(root, 'scip-B')
  writeScipFixture(repo, filesA, 'A', scipA)
  writeScipFixture(repo, filesA, 'B', scipB)
  runChecked(binary, ['import-scip', scipA, '-i', indexA, '--origin', ORIGIN_A])
  runChecked(binary, ['import-scip', scipB, '-i', indexA, '--origin', ORIGIN_B])
  const genA = fs.readFileSync(path.join(indexA, 'CURRENT'), 'utf8').trim()
  fs.cpSync(indexA, legacyIndex, { recursive: true })
  stripOriginPostings(legacyIndex, genA)

  const filesB = genFiles('B')
  for (const [rel, content] of Object.entries(filesB)) write(repo, rel, content)
  commitAll(repo, 'generation B')
  const commitB = git(repo, ['rev-parse', 'HEAD'])
  runChecked(binary, ['index', repo, '-o', indexB])
  writeScipFixture(repo, filesB, 'A', scipA)
  writeScipFixture(repo, filesB, 'B', scipB)
  runChecked(binary, ['import-scip', scipA, '-i', indexB, '--origin', ORIGIN_A])
  runChecked(binary, ['import-scip', scipB, '-i', indexB, '--origin', ORIGIN_B])
  const genB = fs.readFileSync(path.join(indexB, 'CURRENT'), 'utf8').trim()
  expect(genA).not.toBe(genB)

  // Dirty live worktree must never leak into either pinned snapshot.
  write(
    repo,
    'src/defs.c',
    `#include "defs.h"\nint target_fn(int x) { return 999; } // DIRTY LIVE ONLY\n`,
  )
  write(
    repo,
    'src/a_many.c',
    `int a_0(void) { return target_fn(999); } // DIRTY LIVE ONLY\n`,
  )
  return {
    root,
    repo,
    indexA,
    indexB,
    legacyIndex,
    genA,
    genB,
    commitA,
    commitB,
  }
}

interface RefEvidence {
  origin: string
  target_symbol_id: number
  raw_target_symbol_id: number
  rank: number
  confidence: string
  confidence_scope?: string | null
  status: string
  relation: string
  via_alias: boolean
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
  origins?: string[]
  evidence?: RefEvidence[]
  primary_conflict?: boolean
  primary_is_final?: boolean
  untargeted_origins?: string[]
  evidence_partial?: boolean
  partial_reason?: string | null
  origins_truncated?: boolean
  untargeted_origins_truncated?: boolean
}

interface RefsPage {
  snapshot_id: string
  requested_symbol_id?: number
  references: RefLocation[]
  next_offset: number | null
  next_cursor?: string | null
  complete: boolean
  evidence_budget_reached?: boolean
  evidence_complete?: boolean
  partial_reason?: string | null
}

interface Oracle {
  pages: RefsPage[]
  references: RefLocation[]
}

async function directSymbolId(
  server: Server,
  snapshot: string,
): Promise<number> {
  const response = await fetch(
    `${server.url}/api/v1/xref?path=src%2Fdefs.c&line=1&character=5&snapshot_id=${encodeURIComponent(snapshot)}`,
  )
  expect(response.status).toBe(200)
  const body = (await response.json()) as { primary_symbol_id?: number }
  expect(typeof body.primary_symbol_id).toBe('number')
  return body.primary_symbol_id as number
}

async function fetchRefsPages(
  server: Server,
  snapshot: string,
  symbolId: number,
  origin: string | null,
): Promise<Oracle> {
  const pages: RefsPage[] = []
  let cursor: string | null = null
  let offset = 0
  for (let attempt = 0; attempt < 20; attempt += 1) {
    const pageParam =
      cursor != null ? `cursor=${encodeURIComponent(cursor)}` : `offset=${offset}`
    let url =
      `${server.url}/api/v1/refs?symbol_id=${symbolId}&limit=200&${pageParam}`
    if (origin !== null) url += `&origin=${encodeURIComponent(origin)}`
    url += `&snapshot_id=${encodeURIComponent(snapshot)}`
    const response = await fetch(url)
    expect(response.status, `GET ${url}`).toBe(200)
    const page = (await response.json()) as RefsPage
    pages.push(page)
    if (page.next_cursor != null) {
      cursor = page.next_cursor
      offset = 0
    } else {
      break
    }
  }
  return { pages, references: pages.flatMap((page) => page.references) }
}

async function knownOrigins(server: Server, snapshot: string): Promise<string[]> {
  const response = await fetch(`${server.url}/api/v1/stats`)
  expect(response.status).toBe(200)
  const stats = (await response.json()) as {
    snapshot_id: string
    coverage?: { by_origin: { origin: string; state: string; count: number }[] }
  }
  expect(stats.snapshot_id).toBe(snapshot)
  const origins = new Set<string>()
  for (const row of stats.coverage?.by_origin ?? []) {
    if (typeof row.origin === 'string' && row.origin.length > 0) {
      origins.add(row.origin)
    }
  }
  origins.add('l1')
  return [...origins].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0))
}

function occurrenceKey(ref: RefLocation): string {
  return typeof ref.start_byte === 'number' && typeof ref.end_byte === 'number'
    ? `${ref.path}\n${ref.start_byte}\n${ref.end_byte}`
    : `${ref.path}\n${ref.start_line}\n${ref.start_character}\n${ref.end_line}\n${ref.end_character}`
}

function expectedRow(ref: RefLocation) {
  return {
    loc: `${ref.path}:${ref.start_line + 1}:${ref.start_character + 1}`,
    kind:
      `${ref.kind}${ref.status ? ` · ${ref.status}` : ''}` +
      `${ref.confidence ? ` · ${ref.confidence}` : ''}` +
      `${ref.confidence_scope === 'import' ? ' · import' : ''}`,
    partial:
      ref.evidence_partial ||
      ref.origins_truncated ||
      ref.untargeted_origins_truncated
        ? (ref.partial_reason ?? 'partial evidence')
        : null,
    refPath: ref.path,
    refLine: String(ref.start_line),
    refCharacter: String(ref.start_character),
    occurrenceKey: occurrenceKey(ref),
  }
}

async function renderedRows(page: Page) {
  return page.locator('.xref-ref-row').evaluateAll((rows) =>
    rows.map((row) => {
      const loc = row.querySelector('.xref-ref-loc')?.textContent ?? ''
      const kind = row.querySelector('.xref-ref-kind')?.textContent ?? ''
      const partial =
        row.querySelector('.xref-ref-partial')?.textContent ?? null
      const preview = row.querySelector(
        '.xref-ref-preview-open',
      ) as HTMLElement | null
      return {
        loc,
        kind,
        partial,
        refPath: preview?.dataset.refPath ?? null,
        refLine: preview?.dataset.refLine ?? null,
        refCharacter: preview?.dataset.refCharacter ?? null,
        occurrenceKey: preview?.dataset.occurrenceKey ?? null,
      }
    }),
  )
}

async function assertRenderedRowsMatch(page: Page, oracle: RefLocation[]) {
  await expect(page.locator('.xref-ref-row')).toHaveCount(oracle.length)
  expect(await renderedRows(page)).toEqual(oracle.map(expectedRow))
}

function expectedEvidenceSummary(
  ref: RefLocation,
  requestedOrigin: string | null,
) {
  const rawOrigins: unknown = ref.origins
  const rawOriginsList = Array.isArray(rawOrigins) ? rawOrigins : []
  const directOrigins: string[] = []
  for (const item of rawOriginsList) {
    if (
      typeof item === 'string' &&
      item.length > 0 &&
      !directOrigins.includes(item)
    ) {
      directOrigins.push(item)
    }
  }
  const originsMalformedCount = !Array.isArray(rawOrigins)
    ? rawOrigins === undefined || rawOrigins === null
      ? 0
      : 1
    : rawOriginsList.filter(
        (item) => typeof item !== 'string' || item.length === 0,
      ).length
  const originsMissingOrEmpty = Array.isArray(rawOrigins)
    ? rawOriginsList.length === 0
    : rawOrigins === undefined || rawOrigins === null
  const rawEvidence: unknown = ref.evidence
  const evidenceEntries = Array.isArray(rawEvidence) ? rawEvidence : null
  const evidenceFieldMalformed =
    rawEvidence !== undefined &&
    rawEvidence !== null &&
    !Array.isArray(rawEvidence)
  const evidenceMissingOrEmpty =
    rawEvidence === undefined ||
    rawEvidence === null ||
    (Array.isArray(rawEvidence) && rawEvidence.length === 0)
  let evidenceMalformedCount = evidenceFieldMalformed ? 1 : 0
  const evidenceOrigins: string[] = []
  for (const entry of evidenceEntries ?? []) {
    const origin =
      typeof entry === 'object' &&
      entry !== null &&
      !Array.isArray(entry)
        ? (entry as RefEvidence).origin
        : undefined
    if (typeof origin !== 'string' || origin.length === 0) {
      evidenceMalformedCount += 1
      continue
    }
    if (!evidenceOrigins.includes(origin)) {
      evidenceOrigins.push(origin)
    }
  }
  const origins = [...new Set([...directOrigins, ...evidenceOrigins])]
  const evidenceOriginsNotListed =
    directOrigins.length > 0 &&
    ref.origins_truncated !== true &&
    evidenceOrigins.some((origin) => !directOrigins.includes(origin))
  const incomplete =
    ref.origins_truncated === true ||
    ref.evidence_partial === true ||
    ref.untargeted_origins_truncated === true ||
    ref.primary_is_final === false ||
    originsMissingOrEmpty ||
    evidenceMissingOrEmpty ||
    originsMalformedCount > 0 ||
    evidenceMalformedCount > 0 ||
    evidenceOriginsNotListed
  const fallback =
    requestedOrigin != null &&
    requestedOrigin !== 'l1' &&
    origins.length === 1 &&
    origins[0] === 'l1'
  const fallbackKind = fallback ? (incomplete ? 'partial' : 'only-l1') : null
  const reasons: string[] = []
  if (ref.origins_truncated === true) reasons.push('origins_truncated=true')
  if (ref.evidence_partial === true) reasons.push('evidence_partial=true')
  if (ref.untargeted_origins_truncated === true) {
    reasons.push('untargeted_origins_truncated=true')
  }
  if (ref.primary_is_final === false) reasons.push('primary_is_final=false')
  if (originsMissingOrEmpty) reasons.push('origins[] missing/empty')
  if (evidenceMissingOrEmpty) reasons.push('evidence[] missing/empty')
  if (originsMalformedCount > 0) reasons.push('origins[] malformed entries')
  if (evidenceMalformedCount > 0) reasons.push('evidence[] malformed entries')
  if (evidenceOriginsNotListed) {
    reasons.push('evidence origin(s) not listed in origins[]')
  }
  const state =
    origins.length === 0
      ? 'unknown'
      : fallback && incomplete
        ? 'l1_fallback_partial'
        : fallback
          ? 'l1_fallback_only'
          : incomplete
            ? 'known_partial'
            : 'known'
  return {
    filterOrigin: requestedOrigin ?? '',
    state,
    chips: origins,
    fallbackKind,
    fallbackText: fallback
      ? incomplete
        ? 'L1 fallback · known l1, full origin evidence unknown'
        : `L1 fallback · only l1 evidence (requested origin: ${requestedOrigin})`
      : null,
    originPartialText:
      incomplete && origins.length > 0
        ? fallback && incomplete
          ? `Origin evidence incomplete (${reasons.join(', ')}); known l1, full origins unknown`
          : `Origin evidence incomplete (${reasons.join(', ')}); known origins may not be exhaustive`
        : null,
    rowPartialText:
      ref.evidence_partial ||
      ref.origins_truncated ||
      ref.untargeted_origins_truncated
        ? (ref.partial_reason ?? 'partial evidence')
        : null,
  }
}

async function renderedEvidenceSummaries(page: Page) {
  return page.locator('.xref-ref-row').evaluateAll((rows) =>
    rows.map((row) => {
      const block = row.querySelector(
        '.xref-ref-origin-block',
      ) as HTMLElement | null
      const fallback = row.querySelector(
        '.xref-ref-origin-fallback',
      ) as HTMLElement | null
      const originPartial = row.querySelector('.xref-ref-origin-partial')
      const rowPartial = row.querySelector('.xref-ref-partial')
      return {
        filterOrigin: block?.dataset.filterOrigin ?? '',
        state: block?.dataset.originState ?? '',
        chips: Array.from(row.querySelectorAll('.xref-ref-origin-chip')).map(
          (el) => el.textContent ?? '',
        ),
        fallbackKind: fallback?.dataset.fallbackKind ?? null,
        fallbackText: fallback?.textContent ?? null,
        originPartialText: originPartial?.textContent ?? null,
        rowPartialText: rowPartial?.textContent ?? null,
      }
    }),
  )
}

async function assertRenderedEvidenceMatches(
  page: Page,
  refs: RefLocation[],
  requestedOrigin: string | null,
) {
  await expect(page.locator('.xref-ref-row')).toHaveCount(refs.length)
  expect(await renderedEvidenceSummaries(page)).toEqual(
    refs.map((ref) => expectedEvidenceSummary(ref, requestedOrigin)),
  )
}

async function assertPartialNote(page: Page, pageOracle: RefsPage) {
  const expected =
    pageOracle.evidence_budget_reached === true ||
    pageOracle.evidence_complete === false ||
    (typeof pageOracle.partial_reason === 'string' &&
      pageOracle.partial_reason.length > 0)
  const note = page.locator('.xref-refs-partial-note')
  if (!expected) {
    await expect(note).toHaveCount(0)
    return
  }
  await expect(note).toBeVisible()
  if (pageOracle.partial_reason) {
    await expect(note).toContainText(pageOracle.partial_reason)
  } else {
    await expect(note).toContainText('Partial evidence')
  }
}

function previewRequestLog(page: Page): URL[] {
  const requests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (!url.pathname.endsWith('/api/v1/file')) return
    const start = Number(url.searchParams.get('start_line'))
    const end = Number(url.searchParams.get('end_line'))
    // Source preview asks for at most a 5-line window; the initial file open
    // asks for the large committed window (e.g. 5000 lines).
    if (Number.isFinite(start) && Number.isFinite(end) && end - start <= 5) {
      requests.push(url)
    }
  })
  return requests
}

async function openTargetXref(
  page: Page,
  server: Server,
  snapshot: string,
  expectedSymbolId: number,
) {
  await page.goto(
    `${server.url}/?path=src/defs.c&line=2&snapshot_id=${encodeURIComponent(snapshot)}`,
  )
  await expect(page.locator('#filebar')).toContainText('src/defs.c')
  const symbol = page
    .locator('.xref-symbol')
    .filter({ hasText: 'target_fn' })
    .first()
  await expect(symbol).toBeVisible()
  await symbol.click()
  await expect(page.locator('.xref-ref-row').first()).toBeVisible()
  await expect(page.locator('.xref-refs')).toHaveCount(1)
  await expect(page.locator('.xref-refs')).toHaveAttribute(
    'data-symbol-id',
    String(expectedSymbolId),
  )
  await expect(page.locator('.xref-refs')).toHaveAttribute(
    'data-snapshot-id',
    snapshot,
  )
}

async function applyOrigin(page: Page, origin: string | null) {
  const select = page.locator('.xref-refs-origin-select')
  await select.selectOption(origin === null ? '' : { value: origin })
  await page.locator('.xref-refs-origin-apply').click()
}

function refsRequestLog(page: Page): URL[] {
  const requests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.endsWith('/api/v1/refs')) requests.push(url)
  })
  return requests
}

let binary = ''
let fixtureRoot = ''
let repo = ''
let indexA = ''
let indexB = ''
let legacyIndex = ''
let genA = ''
let genB = ''
let commitA = ''
let commitB = ''
let symbolA = 0
let symbolB = 0
let symbolLegacy = 0
let serverA: Server | undefined
let serverB: Server | undefined
let serverLegacy: Server | undefined
let oracleDefaultA: Oracle
let oracleAA: Oracle
let oracleBA: Oracle
let oracleL1A: Oracle
let originsA: string[] = []

test.describe.configure({ mode: 'serial' })

test.beforeAll(async () => {
  binary = binaryPath()
  const staticDir = path.join(repoRoot(), 'web', 'dist')
  if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
    throw new Error(
      `missing built web UI at ${staticDir}; run npm run build in web/ first`,
    )
  }
  const fixture = makeFixture(binary)
  fixtureRoot = fixture.root
  repo = fixture.repo
  indexA = fixture.indexA
  indexB = fixture.indexB
  legacyIndex = fixture.legacyIndex
  genA = fixture.genA
  genB = fixture.genB
  commitA = fixture.commitA
  commitB = fixture.commitB
  expect(commitA).not.toBe(commitB)
  serverA = await startServer(binary, indexA, repo, genA, staticDir)
  serverB = await startServer(binary, indexB, repo, genB, staticDir)
  serverLegacy = await startServer(
    binary,
    legacyIndex,
    repo,
    genA,
    staticDir,
  )
  symbolA = await directSymbolId(serverA, genA)
  symbolB = await directSymbolId(serverB, genB)
  symbolLegacy = await directSymbolId(serverLegacy, genA)
  expect(symbolLegacy).toBe(symbolA)
  originsA = await knownOrigins(serverA, genA)
  expect(originsA).toEqual(
    [ORIGIN_A, ORIGIN_B, 'l1'].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0)),
  )
  oracleDefaultA = await fetchRefsPages(serverA!, genA, symbolA, null)
  oracleAA = await fetchRefsPages(serverA!, genA, symbolA, ORIGIN_A)
  oracleBA = await fetchRefsPages(serverA!, genA, symbolA, ORIGIN_B)
  oracleL1A = await fetchRefsPages(serverA!, genA, symbolA, 'l1')
})

test.afterAll(async () => {
  await stopServer(serverA)
  await stopServer(serverB)
  await stopServer(serverLegacy)
  if (fixtureRoot) {
    fs.rmSync(fixtureRoot, {
      recursive: true,
      force: true,
      maxRetries: 10,
      retryDelay: 100,
    })
  }
})

test('real-server fixed-pin default and every known origin match full HTTP pages, order/range/evidence/partial, encoding once and reset on switch', async ({
  page,
}) => {
  expect(oracleDefaultA.pages).toHaveLength(2)
  expect(oracleDefaultA.references).toHaveLength(223)
  expect(oracleAA.pages).toHaveLength(2)
  expect(oracleAA.references).toHaveLength(211)
  expect(oracleBA.pages).toHaveLength(1)
  expect(oracleBA.references).toHaveLength(18)
  expect(oracleL1A.pages).toHaveLength(2)
  expect(oracleL1A.references).toHaveLength(223)
  for (const oracle of [oracleDefaultA, oracleAA, oracleL1A]) {
    expect(oracle.pages[0].references).toHaveLength(200)
    expect(oracle.pages[0].complete).toBe(false)
    expect(typeof oracle.pages[0].next_cursor).toBe('string')
    expect(oracle.pages[1].complete).toBe(true)
  }
  const defaultShared = oracleDefaultA.references.find(
    (ref) => ref.path === 'src/shared.c' && ref.start_line === 0,
  )!
  expect(defaultShared.origins).toEqual([ORIGIN_A, ORIGIN_B])
  expect(defaultShared.evidence?.map((e) => e.origin)).toEqual([
    ORIGIN_A,
    ORIGIN_B,
  ])
  const aShared = oracleAA.references.find(
    (ref) => ref.path === 'src/shared.c' && ref.start_line === 0,
  )!
  expect(aShared.origins).toEqual([ORIGIN_A])
  expect(aShared.evidence?.map((e) => e.origin)).toEqual([ORIGIN_A])
  const bShared = oracleBA.references.find(
    (ref) => ref.path === 'src/shared.c' && ref.start_line === 0,
  )!
  expect(bShared.origins).toEqual([ORIGIN_B])
  expect(bShared.evidence?.map((e) => e.origin)).toEqual([ORIGIN_B])
  const l1Shared = oracleL1A.references.find(
    (ref) => ref.path === 'src/shared.c' && ref.start_line === 0,
  )!
  expect(l1Shared.origins).toEqual(['l1'])
  expect(l1Shared.evidence?.map((e) => e.origin)).toEqual(['l1'])
  const defaultPartial = oracleDefaultA.references.find(
    (ref) => ref.path === 'src/partial.c',
  )!
  expect(defaultPartial.evidence_partial).toBe(true)
  expect(defaultPartial.primary_is_final).toBe(false)
  expect(defaultPartial.partial_reason).toContain(
    'occurrence evidence budget reached',
  )
  expect(defaultPartial.origins).toEqual([ORIGIN_A])
  const aPartial = oracleAA.references.find(
    (ref) => ref.path === 'src/partial.c',
  )!
  expect(aPartial.evidence_partial).toBe(true)
  expect(oracleAA.pages[1].evidence_budget_reached).toBe(true)
  expect(oracleAA.pages[1].evidence_complete).toBe(false)
  expect(oracleBA.references.every((ref) => !ref.evidence_partial)).toBe(true)
  expect(oracleL1A.references.every((ref) => !ref.evidence_partial)).toBe(true)
  expect(
    oracleAA.references.some((ref) => ref.path === 'src/b_many.c'),
  ).toBe(false)
  expect(
    oracleBA.references.some((ref) => ref.path === 'src/a_many.c'),
  ).toBe(false)
  expect(
    oracleDefaultA.references.some((ref) => ref.path === 'src/a_many.c'),
  ).toBe(true)
  expect(
    oracleDefaultA.references.some((ref) => ref.path === 'src/b_many.c'),
  ).toBe(true)

  const refsRequests = refsRequestLog(page)
  const previews = previewRequestLog(page)
  await openTargetXref(page, serverA!, genA, symbolA)
  await assertRenderedRowsMatch(
    page,
    oracleDefaultA.pages[0].references,
  )
  await assertPartialNote(page, oracleDefaultA.pages[0])
  expect(refsRequests).toHaveLength(1)
  const initialRequest = refsRequests[0]
  expect(initialRequest.searchParams.get('symbol_id')).toBe(String(symbolA))
  expect(initialRequest.searchParams.get('limit')).toBe('200')
  expect(initialRequest.searchParams.get('offset')).toBe('0')
  expect(initialRequest.searchParams.get('snapshot_id')).toBe(genA)
  expect(initialRequest.searchParams.get('origin')).toBeNull()
  expect(initialRequest.searchParams.get('cursor')).toBeNull()
  const optionValues = await page
    .locator('.xref-refs-origin-select option')
    .evaluateAll((options) =>
      options.map((option) => (option as HTMLOptionElement).value),
    )
  expect(optionValues).toEqual(['', ...originsA])
  await expect(page.locator('.xref-refs-origin-note')).toContainText(
    'stats coverage plus baseline l1',
  )
  await expect(page.locator('.xref-refs-origin-note')).toContainText(
    'not a complete producer inventory',
  )
  await expect(page.locator('.xref-refs-filter-current')).toContainText(
    'Default merged view (all origins)',
  )
  await expect(page.locator('.cm-content')).toContainText('GEN A defs')
  await expect(page.locator('.cm-content')).not.toContainText('GEN B')
  await expect(page.locator('.cm-content')).not.toContainText('DIRTY LIVE')
  const urlBefore = page.url()
  const historyBefore = await page.evaluate(() => history.length)
  const filebarBefore = (await page.locator('#filebar').textContent()) ?? ''
  const editorBefore = (await page.locator('.cm-content').textContent()) ?? ''
  const assertNoSideEffects = async () => {
    expect(page.url()).toBe(urlBefore)
    expect(await page.evaluate(() => history.length)).toBe(historyBefore)
    expect(await page.locator('#filebar').textContent()).toBe(filebarBefore)
    expect(await page.locator('.cm-content').textContent()).toBe(editorBefore)
  }

  // Default Load more traverses page 2 (cursor) and exposes the real partial
  // evidence occurrence, while keeping the fixed pin/symbol and row order.
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-ref-row')).toHaveCount(223)
  await assertRenderedRowsMatch(page, oracleDefaultA.references)
  await assertPartialNote(page, oracleDefaultA.pages[1])
  await expect(page.locator('.xref-refs .xref-title')).toContainText('(223)')
  await expect(page.locator('.xref-refs-more')).toHaveCount(0)
  const defaultMore = refsRequests[refsRequests.length - 1]
  expect(defaultMore.searchParams.get('origin')).toBeNull()
  expect(defaultMore.searchParams.get('cursor')).toBe(
    oracleDefaultA.pages[0].next_cursor,
  )
  expect(defaultMore.searchParams.get('offset')).toBeNull()
  expect(defaultMore.searchParams.get('limit')).toBe('200')
  expect(defaultMore.searchParams.get('symbol_id')).toBe(String(symbolA))
  expect(defaultMore.searchParams.get('snapshot_id')).toBe(genA)

  // Explicit origin rows still preview from the same fixed pin/snapshot and
  // never read the dirty live worktree.
  const partialIndex = oracleDefaultA.references.findIndex(
    (ref) => ref.path === 'src/partial.c',
  )
  await page
    .locator('.xref-ref-preview-open')
    .nth(partialIndex)
    .click()
  await expect(page.locator('.xref-ref-preview-panel')).toBeVisible()
  await expect(page.locator('.xref-ref-preview-panel')).toContainText(
    'GEN A P',
  )
  await expect(page.locator('.xref-ref-preview-panel')).not.toContainText(
    'DIRTY LIVE',
  )
  expect(previews).toHaveLength(1)
  expect(previews[0].searchParams.get('snapshot_id')).toBe(genA)
  await assertNoSideEffects()

  const oracles: Array<[string | null, Oracle]> = [
    [ORIGIN_A, oracleAA],
    [ORIGIN_B, oracleBA],
    ['l1', oracleL1A],
  ]
  for (const [origin, oracle] of oracles) {
    await applyOrigin(page, origin)
    await expect(page.locator('.xref-ref-row')).toHaveCount(
      oracle.pages[0].references.length,
    )
    await assertRenderedRowsMatch(page, oracle.pages[0].references)
    await assertPartialNote(page, oracle.pages[0])
    await expect(page.locator('.xref-refs-filter-current')).toContainText(
      `origin ${origin}`,
    )
    await expect(page.locator('.xref-refs')).toHaveAttribute(
      'data-filter-mode',
      'origin',
    )
    await expect(page.locator('.xref-refs')).toHaveAttribute(
      'data-filter-origin',
      origin!,
    )
    await expect(page.locator('.xref-refs-origin-apply')).toBeFocused()
    const firstRequest = refsRequests[refsRequests.length - 1]
    expect(firstRequest.searchParams.get('origin')).toBe(origin)
    expect(firstRequest.searchParams.get('offset')).toBe('0')
    expect(firstRequest.searchParams.get('cursor')).toBeNull()
    expect(firstRequest.searchParams.get('limit')).toBe('200')
    expect(firstRequest.searchParams.get('symbol_id')).toBe(String(symbolA))
    expect(firstRequest.searchParams.get('snapshot_id')).toBe(genA)
    expect(firstRequest.search).toContain(
      `origin=${encodeURIComponent(origin!)}`,
    )
    expect(firstRequest.search.split('origin=').length - 1).toBe(1)
    const doubleEncoded = encodeURIComponent(encodeURIComponent(origin!))
    if (doubleEncoded !== encodeURIComponent(origin!)) {
      expect(firstRequest.search).not.toContain(`origin=${doubleEncoded}`)
    }
    await expect(page.locator('.xref-refs-origin-select')).toHaveValue(
      origin!,
    )
    if (oracle.pages.length > 1) {
      await expect(page.locator('.xref-refs-more')).toBeVisible()
      await page.locator('.xref-refs-more').click()
      await expect(page.locator('.xref-ref-row')).toHaveCount(
        oracle.references.length,
      )
      await assertRenderedRowsMatch(page, oracle.references)
      await assertPartialNote(page, oracle.pages[oracle.pages.length - 1])
      await expect(page.locator('.xref-refs .xref-title')).toContainText(
        `(${oracle.references.length})`,
      )
      await expect(page.locator('.xref-refs-more')).toHaveCount(0)
      const continuation = refsRequests[refsRequests.length - 1]
      expect(continuation.searchParams.get('origin')).toBe(origin)
      expect(continuation.searchParams.get('cursor')).toBe(
        oracle.pages[0].next_cursor,
      )
      expect(continuation.searchParams.get('offset')).toBeNull()
      expect(continuation.searchParams.get('limit')).toBe('200')
      expect(continuation.searchParams.get('symbol_id')).toBe(
        String(symbolA),
      )
      expect(continuation.searchParams.get('snapshot_id')).toBe(genA)
    } else {
      await expect(page.locator('.xref-refs .xref-title')).toContainText(
        `(${oracle.references.length})`,
      )
      await expect(page.locator('.xref-refs-more')).toHaveCount(0)
    }
    await assertNoSideEffects()
  }

  // Switch back to Default: fresh independent first page, no reused cursor
  // or old origin rows; same initial URL as the original default entry.
  await applyOrigin(page, null)
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await assertRenderedRowsMatch(page, oracleDefaultA.pages[0].references)
  await assertPartialNote(page, oracleDefaultA.pages[0])
  await expect(page.locator('.xref-refs-filter-current')).toContainText(
    'Default merged view (all origins)',
  )
  await expect(page.locator('.xref-refs')).toHaveAttribute(
    'data-filter-mode',
    'default',
  )
  expect(
    await page.locator('.xref-refs').getAttribute('data-filter-origin'),
  ).toBeNull()
  const defaultAgain = refsRequests[refsRequests.length - 1]
  expect(defaultAgain.toString()).toBe(initialRequest.toString())
  expect(defaultAgain.searchParams.get('origin')).toBeNull()
  expect(defaultAgain.searchParams.get('offset')).toBe('0')
  expect(defaultAgain.searchParams.get('cursor')).toBeNull()
  await assertNoSideEffects()
  expect(
    refsRequests.filter((url) => url.searchParams.get('origin') === null),
  ).toHaveLength(3)
  expect(
    refsRequests.filter((url) => url.searchParams.get('origin') === ORIGIN_A),
  ).toHaveLength(2)
  expect(
    refsRequests.filter((url) => url.searchParams.get('origin') === ORIGIN_B),
  ).toHaveLength(1)
  expect(
    refsRequests.filter((url) => url.searchParams.get('origin') === 'l1'),
  ).toHaveLength(2)

  // Original ref navigation still works and keeps the fixed snapshot pin.
  expect(partialIndex).toBeGreaterThanOrEqual(0)
  const firstRef = oracleDefaultA.references[0]
  expect(await page.locator('.xref-ref-loc').first().textContent()).toBe(
    expectedRow(firstRef).loc,
  )
  await page.locator('.xref-ref').first().click()
  await expect(page.locator('#filebar')).toContainText(firstRef.path)
  await expect(page.locator('.cm-content')).toContainText('GEN A A')
  const navigated = new URL(page.url())
  expect(navigated.searchParams.get('path')).toBe(firstRef.path)
  expect(navigated.searchParams.get('line')).toBe(
    String(firstRef.start_line + 1),
  )
  expect(navigated.searchParams.get('snapshot_id')).toBe(genA)
})

test('real-server generation B pin, dirty isolation, real wrong-pin 409 and cross-origin cursor 400, and legacy index HTTP/UI compatibility', async ({
  page,
}) => {
  const oracleDefaultB = await fetchRefsPages(
    serverB!,
    genB,
    symbolB,
    null,
  )
  const oracleAB = await fetchRefsPages(serverB!, genB, symbolB, ORIGIN_A)
  expect(oracleDefaultB.references).toHaveLength(223)
  expect(oracleAB.references).toHaveLength(211)
  expect(
    oracleDefaultB.references.every(
      (ref) =>
        !ref.path.includes('DIRTY') &&
        !(ref.partial_reason ?? '').includes('DIRTY'),
    ),
  ).toBe(true)

  const refsRequests = refsRequestLog(page)
  const previews = previewRequestLog(page)
  await openTargetXref(page, serverB!, genB, symbolB)
  await assertRenderedRowsMatch(
    page,
    oracleDefaultB.pages[0].references,
  )
  await expect(page.locator('.cm-content')).toContainText('GEN B defs')
  await expect(page.locator('.cm-content')).not.toContainText('GEN A')
  await expect(page.locator('.cm-content')).not.toContainText('DIRTY LIVE')
  expect(refsRequests[0].searchParams.get('snapshot_id')).toBe(genB)

  await applyOrigin(page, ORIGIN_A)
  await assertRenderedRowsMatch(page, oracleAB.pages[0].references)
  await expect(page.locator('.xref-refs-filter-current')).toContainText(
    `origin ${ORIGIN_A}`,
  )
  await expect(page.locator('.xref-refs-more')).toBeVisible()
  const firstBRequest = refsRequests[refsRequests.length - 1]
  expect(firstBRequest.searchParams.get('snapshot_id')).toBe(genB)
  expect(firstBRequest.searchParams.get('origin')).toBe(ORIGIN_A)
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-ref-row')).toHaveCount(211)
  await assertRenderedRowsMatch(page, oracleAB.references)
  await assertPartialNote(page, oracleAB.pages[1])
  const secondRequest = refsRequests[refsRequests.length - 1]
  expect(secondRequest.searchParams.get('cursor')).toBe(
    oracleAB.pages[0].next_cursor,
  )
  expect(secondRequest.searchParams.get('origin')).toBe(ORIGIN_A)
  expect(secondRequest.searchParams.get('snapshot_id')).toBe(genB)

  // Preview on generation B comes from real pinned B content, never A/dirty.
  const firstA = oracleAB.references[0]
  await page.locator('.xref-ref-preview-open').first().click()
  await expect(page.locator('.xref-ref-preview-panel')).toBeVisible()
  await expect(page.locator('.xref-ref-preview-panel')).toContainText(
    'GEN B A',
  )
  await expect(page.locator('.xref-ref-preview-panel')).not.toContainText(
    'GEN A',
  )
  await expect(page.locator('.xref-ref-preview-panel')).not.toContainText(
    'DIRTY LIVE',
  )
  expect(previews).toHaveLength(1)
  expect(previews[0].searchParams.get('snapshot_id')).toBe(genB)
  expect(previews[0].searchParams.get('path')).toBe(firstA.path)

  // Direct real HTTP: wrong pin is a real 409 snapshot_mismatch; a cursor is
  // bound to the same symbol/origin query and cross-origin reuse is 400.
  const wrongPin = await fetch(
    `${serverB!.url}/api/v1/refs?symbol_id=${symbolB}&limit=200&offset=0&origin=${encodeURIComponent(ORIGIN_A)}&snapshot_id=${encodeURIComponent(genA)}`,
  )
  expect(wrongPin.status).toBe(409)
  const wrongPinBody = (await wrongPin.json()) as { code?: string }
  expect(wrongPinBody.code).toBe('snapshot_mismatch')
  const cursor = oracleAB.pages[0].next_cursor
  expect(typeof cursor).toBe('string')
  const crossOrigin = await fetch(
    `${serverB!.url}/api/v1/refs?symbol_id=${symbolB}&limit=200&cursor=${encodeURIComponent(cursor!)}&origin=${encodeURIComponent(ORIGIN_B)}&snapshot_id=${encodeURIComponent(genB)}`,
  )
  expect(crossOrigin.status).toBe(400)
  const crossBody = (await crossOrigin.json()) as {
    code?: string
    error?: string
  }
  expect(crossBody.code).toBe('bad_request')
  expect(crossBody.error).toContain('cursor does not belong to this symbol/origin query')
  const sameOrigin = await fetch(
    `${serverB!.url}/api/v1/refs?symbol_id=${symbolB}&limit=200&cursor=${encodeURIComponent(cursor!)}&origin=${encodeURIComponent(ORIGIN_A)}&snapshot_id=${encodeURIComponent(genB)}`,
  )
  expect(sameOrigin.status).toBe(200)

  // Old generation pin on server B is explicitly unavailable with zero refs
  // requests (no CURRENT/live fallback).
  const countBeforeOldPin = refsRequests.length
  await page.goto(
    `${serverB!.url}/?path=src/defs.c&line=2&snapshot_id=${encodeURIComponent(genA)}`,
  )
  await expect(page.locator('.snapshot-unavailable')).toBeVisible()
  await expect(page.locator('.snapshot-unavailable')).toContainText(
    'No fallback to the current snapshot',
  )
  await page.waitForTimeout(150)
  expect(refsRequests).toHaveLength(countBeforeOldPin)

  // Legacy format-22 snapshot without ref_origin_occurrence_keys marker/table
  // serves the same default/origin pages through existing HTTP fallback.
  const oracleDefaultLegacy = await fetchRefsPages(
    serverLegacy!,
    genA,
    symbolLegacy,
    null,
  )
  const oracleALegacy = await fetchRefsPages(
    serverLegacy!,
    genA,
    symbolLegacy,
    ORIGIN_A,
  )
  const oracleBLegacy = await fetchRefsPages(
    serverLegacy!,
    genA,
    symbolLegacy,
    ORIGIN_B,
  )
  const oracleL1Legacy = await fetchRefsPages(
    serverLegacy!,
    genA,
    symbolLegacy,
    'l1',
  )
  expect(oracleDefaultLegacy).toEqual(oracleDefaultA)
  expect(oracleALegacy).toEqual(oracleAA)
  expect(oracleBLegacy).toEqual(oracleBA)
  expect(oracleL1Legacy).toEqual(oracleL1A)

  const legacyRequests = refsRequestLog(page)
  await openTargetXref(page, serverLegacy!, genA, symbolLegacy)
  await assertRenderedRowsMatch(
    page,
    oracleALegacy.pages[0].references,
  )
  await applyOrigin(page, ORIGIN_A)
  await assertRenderedRowsMatch(page, oracleALegacy.pages[0].references)
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-ref-row')).toHaveCount(211)
  await assertRenderedRowsMatch(page, oracleALegacy.references)
  await assertPartialNote(page, oracleALegacy.pages[1])
  expect(
    legacyRequests.some(
      (url) => url.searchParams.get('origin') === ORIGIN_A,
    ),
  ).toBe(true)
  await applyOrigin(page, ORIGIN_B)
  await assertRenderedRowsMatch(page, oracleBLegacy.references)
  await applyOrigin(page, 'l1')
  await assertRenderedRowsMatch(page, oracleL1Legacy.pages[0].references)
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-ref-row')).toHaveCount(223)
  await assertRenderedRowsMatch(page, oracleL1Legacy.references)
})

test('real-server real HTTP 200/error obtained then delayed across A→B→Default, old Load more and preview are dropped without reviving stale UI', async ({
  page,
}) => {
  const refsRequests = refsRequestLog(page)
  await openTargetXref(page, serverA!, genA, symbolA)
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await expect(page.locator('.xref-refs')).toHaveCount(1)

  // Keep the #129 relationships panel open across filter changes.
  await page.locator('.xref-relationships-open').click()
  await expect(page.locator('.xref-relationships-panel')).toBeVisible()

  const gateA200 = makeGate()
  const gateAChain = makeGate()
  const gateBChain = makeGate()
  const gateALoadMore = makeGate()
  const gateAError = makeGate()
  const gatePreview = makeGate()
  let holdA200 = true
  let holdAChain = false
  let holdBChain = false
  let holdALoadMore = false
  let holdAError = false
  await page.route('**/api/v1/refs**', async (route) => {
    const url = new URL(route.request().url())
    if (!url.pathname.endsWith('/api/v1/refs')) {
      await route.continue()
      return
    }
    const origin = url.searchParams.get('origin')
    const cursor = url.searchParams.get('cursor')
    if (origin === ORIGIN_A && cursor === null && holdA200) {
      holdA200 = false
      const response = await route.fetch()
      expect(response.status()).toBe(200)
      gateA200.markStarted()
      await gateA200.promise
      await route.fulfill({ response })
      return
    }
    if (origin === ORIGIN_A && cursor === null && holdAChain) {
      holdAChain = false
      const response = await route.fetch()
      expect(response.status()).toBe(200)
      gateAChain.markStarted()
      await gateAChain.promise
      await route.fulfill({ response })
      return
    }
    if (origin === ORIGIN_B && cursor === null && holdBChain) {
      holdBChain = false
      const response = await route.fetch()
      expect(response.status()).toBe(200)
      gateBChain.markStarted()
      await gateBChain.promise
      await route.fulfill({ response })
      return
    }
    if (origin === ORIGIN_A && cursor !== null && holdALoadMore) {
      holdALoadMore = false
      const response = await route.fetch()
      expect(response.status()).toBe(200)
      gateALoadMore.markStarted()
      await gateALoadMore.promise
      await route.fulfill({ response })
      return
    }
    if (origin === ORIGIN_A && cursor === null && holdAError) {
      holdAError = false
      const wrong = new URL(url.toString())
      wrong.searchParams.set('snapshot_id', genB)
      const response = await route.fetch({ url: wrong.toString() })
      expect(response.status()).toBe(409)
      gateAError.markStarted()
      await gateAError.promise
      await route.fulfill({ response })
      return
    }
    await route.continue()
  })
  await page.route('**/api/v1/file**', async (route) => {
    const url = new URL(route.request().url())
    if (!url.pathname.endsWith('/api/v1/file')) {
      await route.continue()
      return
    }
    if (url.searchParams.get('path') === 'src/b_many.c') {
      const response = await route.fetch()
      expect(response.status()).toBe(200)
      gatePreview.markStarted()
      await gatePreview.promise
      await route.fulfill({ response })
      return
    }
    await route.continue()
  })

  // A is held after the real server 200 was already obtained; B and Default
  // render meanwhile, and releasing A cannot overwrite the newer list.
  await applyOrigin(page, ORIGIN_A)
  await gateA200.started
  await expect(page.locator('.xref-refs .loading')).toBeVisible()
  await applyOrigin(page, ORIGIN_B)
  await expect(page.locator('.xref-ref-row')).toHaveCount(18)
  await assertRenderedRowsMatch(page, oracleBA.references)
  await expect(page.locator('.xref-refs-filter-current')).toContainText(
    `origin ${ORIGIN_B}`,
  )
  gateA200.release()
  await page.waitForTimeout(200)
  await expect(page.locator('.xref-ref-row')).toHaveCount(18)
  await assertRenderedRowsMatch(page, oracleBA.references)
  await expect(page.locator('.xref-refs-filter-current')).toContainText(
    `origin ${ORIGIN_B}`,
  )
  await expect(page.locator('#xref')).not.toContainText('src/a_many.c')

  // A and B are both loading with real 200s already obtained; switching to
  // Default while loading wins and releasing both cannot overwrite it.
  holdAChain = true
  holdBChain = true
  await applyOrigin(page, ORIGIN_A)
  await gateAChain.started
  await applyOrigin(page, ORIGIN_B)
  await gateBChain.started
  await expect(page.locator('.xref-refs .loading')).toBeVisible()
  await applyOrigin(page, null)
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await assertRenderedRowsMatch(page, oracleDefaultA.pages[0].references)
  await expect(page.locator('.xref-refs-filter-current')).toContainText(
    'Default merged view (all origins)',
  )
  gateAChain.release()
  gateBChain.release()
  await page.waitForTimeout(200)
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await assertRenderedRowsMatch(page, oracleDefaultA.pages[0].references)
  await expect(page.locator('#xref')).not.toContainText('src/b_many.c')
  await expect(page.locator('.xref-refs-filter-current')).toContainText(
    'Default merged view (all origins)',
  )
  await expect(page.locator('.xref-relationships-panel')).toBeVisible()

  // A real server 409 error is obtained and then delayed while B wins; its
  // late error must not replace B rows, show A's error, or flip the filter.
  holdAError = true
  await applyOrigin(page, ORIGIN_A)
  await gateAError.started
  await applyOrigin(page, ORIGIN_B)
  await expect(page.locator('.xref-ref-row')).toHaveCount(18)
  await assertRenderedRowsMatch(page, oracleBA.references)
  gateAError.release()
  await page.waitForTimeout(200)
  await expect(page.locator('.xref-ref-row')).toHaveCount(18)
  await assertRenderedRowsMatch(page, oracleBA.references)
  await expect(page.locator('.xref-refs .xref-refs-error')).toHaveCount(0)
  await expect(page.locator('.xref-refs-filter-current')).toContainText(
    `origin ${ORIGIN_B}`,
  )

  // Old A Load more real 200 is obtained then delayed; switching to B removes
  // the old Load more and the late page cannot append A rows or revive it.
  await applyOrigin(page, ORIGIN_A)
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await expect(page.locator('.xref-refs-more')).toBeVisible()
  holdALoadMore = true
  await page.locator('.xref-refs-more').click()
  await gateALoadMore.started
  await expect(page.locator('.xref-refs-more')).toHaveAttribute(
    'aria-disabled',
    'true',
  )
  await applyOrigin(page, ORIGIN_B)
  await expect(page.locator('.xref-ref-row')).toHaveCount(18)
  await expect(page.locator('.xref-refs-more')).toHaveCount(0)
  gateALoadMore.release()
  await page.waitForTimeout(200)
  await expect(page.locator('.xref-ref-row')).toHaveCount(18)
  await assertRenderedRowsMatch(page, oracleBA.references)
  await expect(page.locator('.xref-refs-more')).toHaveCount(0)
  await expect(page.locator('#xref')).not.toContainText('src/a_many.c')
  await expect(page.locator('.xref-refs-filter-current')).toContainText(
    `origin ${ORIGIN_B}`,
  )

  // Pending preview real 200 is obtained then delayed; switching filter
  // invalidates it and its late content never revives the preview panel.
  await page.locator('.xref-ref-preview-open').first().click()
  await gatePreview.started
  await expect(page.locator('.xref-ref-preview-loading')).toBeVisible()
  await applyOrigin(page, null)
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  gatePreview.release()
  await page.waitForTimeout(200)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)
  await expect(page.locator('body')).not.toContainText('GEN A B')
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await assertRenderedRowsMatch(page, oracleDefaultA.pages[0].references)
  await expect(page.locator('.xref-relationships-panel')).toBeVisible()
  expect(
    refsRequests.filter((url) => url.searchParams.get('origin') === null),
  ).toHaveLength(3)
})

test('real-server origin filter retry uses the captured real request, recovers after real 409, and works again across symbol/file/Back-Forward with clear focus', async ({
  page,
}) => {
  const refsRequests = refsRequestLog(page)
  await openTargetXref(page, serverA!, genA, symbolA)
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  const urlBefore = page.url()
  const historyBefore = await page.evaluate(() => history.length)
  const filebarBefore = (await page.locator('#filebar').textContent()) ?? ''
  const editorBefore = (await page.locator('.cm-content').textContent()) ?? ''

  let failFirstA = true
  await page.route('**/api/v1/refs**', async (route) => {
    const url = new URL(route.request().url())
    if (
      url.pathname.endsWith('/api/v1/refs') &&
      url.searchParams.get('origin') === ORIGIN_A &&
      url.searchParams.get('cursor') === null &&
      failFirstA
    ) {
      failFirstA = false
      const wrong = new URL(url.toString())
      wrong.searchParams.set('snapshot_id', genB)
      const response = await route.fetch({ url: wrong.toString() })
      expect(response.status()).toBe(409)
      await route.fulfill({ response })
      return
    }
    await route.continue()
  })

  await page.locator('.xref-refs-origin-select').selectOption({
    value: ORIGIN_A,
  })
  await page.locator('.xref-refs-origin-apply').click()
  const error = page.locator('.xref-refs .xref-refs-error')
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toHaveAttribute('data-error-kind', 'snapshot_mismatch')
  await expect(error).toContainText('Snapshot mismatch (409 snapshot_mismatch)')
  await expect(error).toContainText('No fallback to the current snapshot')
  await expect(page.locator('.xref-refs-filter-current')).toContainText(
    `origin ${ORIGIN_A}`,
  )
  await expect(page.locator('.xref-ref-row')).toHaveCount(0)
  await expect(page.locator('.xref-refs .loading')).toHaveCount(0)
  const failedRequest = refsRequests[refsRequests.length - 1]
  expect(failedRequest.searchParams.get('origin')).toBe(ORIGIN_A)
  expect(failedRequest.searchParams.get('offset')).toBe('0')
  expect(failedRequest.searchParams.get('limit')).toBe('200')
  expect(failedRequest.searchParams.get('symbol_id')).toBe(String(symbolA))
  expect(failedRequest.searchParams.get('snapshot_id')).toBe(genA)
  expect(failedRequest.searchParams.get('cursor')).toBeNull()
  // The intercepted route rewrote snapshot_id only after the browser request;
  // retry must send the same captured origin/filter request from the UI.
  const retry = page.locator('.xref-refs-retry')
  await retry.focus()
  await expect(retry).toBeFocused()
  await retry.click()
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await assertRenderedRowsMatch(page, oracleAA.pages[0].references)
  await expect(page.locator('.xref-refs-origin-apply')).toBeFocused()
  await expect(page.locator('.xref-refs-filter-current')).toContainText(
    `origin ${ORIGIN_A}`,
  )
  const retriedRequest = refsRequests[refsRequests.length - 1]
  expect(retriedRequest.toString()).toBe(failedRequest.toString())
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)
  expect(await page.locator('#filebar').textContent()).toBe(filebarBefore)
  expect(await page.locator('.cm-content').textContent()).toBe(editorBefore)

  // Load more uses real cursor on the same pin/symbol/origin, matches page 2
  // including partial evidence, and hands focus to the connected Apply entry.
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-ref-row')).toHaveCount(211)
  await assertRenderedRowsMatch(page, oracleAA.references)
  await assertPartialNote(page, oracleAA.pages[1])
  await expect(page.locator('.xref-refs .xref-title')).toContainText('(211)')
  await expect(page.locator('.xref-refs-more')).toHaveCount(0)
  await expect(page.locator('.xref-refs-origin-apply')).toBeFocused()
  const moreRequest = refsRequests[refsRequests.length - 1]
  expect(moreRequest.searchParams.get('cursor')).toBe(
    oracleAA.pages[0].next_cursor,
  )
  expect(moreRequest.searchParams.get('origin')).toBe(ORIGIN_A)
  expect(moreRequest.searchParams.get('offset')).toBeNull()
  expect(moreRequest.searchParams.get('snapshot_id')).toBe(genA)

  // Switch B -> A again to prove repeated switching/loading works after
  // errors and retries, then reset to default first page.
  await applyOrigin(page, ORIGIN_B)
  await expect(page.locator('.xref-ref-row')).toHaveCount(18)
  await assertRenderedRowsMatch(page, oracleBA.references)
  await expect(page.locator('.xref-refs-origin-select')).toHaveValue(ORIGIN_B)
  await applyOrigin(page, ORIGIN_A)
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await assertRenderedRowsMatch(page, oracleAA.pages[0].references)
  await expect(page.locator('.xref-refs-more')).toBeVisible()
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-ref-row')).toHaveCount(211)

  // Switch file while an origin request is pending: opening shared.c clears
  // the xref detail; the late A response cannot revive rows/loading there.
  const gateFile = makeGate()
  let holdFileOrigin = true
  await page.unroute('**/api/v1/refs**')
  await page.route('**/api/v1/refs**', async (route) => {
    const url = new URL(route.request().url())
    if (
      url.pathname.endsWith('/api/v1/refs') &&
      url.searchParams.get('origin') === ORIGIN_A &&
      url.searchParams.get('cursor') === null &&
      holdFileOrigin
    ) {
      holdFileOrigin = false
      const response = await route.fetch()
      expect(response.status()).toBe(200)
      gateFile.markStarted()
      await gateFile.promise
      await route.fulfill({ response })
      return
    }
    await route.continue()
  })
  await applyOrigin(page, ORIGIN_A)
  await gateFile.started
  await expect(page.locator('.xref-refs .loading')).toBeVisible()
  await page.locator('.tree-dir').filter({ hasText: 'src' }).click()
  await page
    .locator('.tree-file')
    .filter({ hasText: 'shared.c' })
    .click()
  await expect(page.locator('#filebar')).toContainText('src/shared.c')
  await expect(page.locator('.cm-content')).toContainText('GEN A S')
  gateFile.release()
  await page.waitForTimeout(200)
  await expect(page.locator('#filebar')).toContainText('src/shared.c')
  await expect(page.locator('.cm-content')).toContainText('GEN A S')
  await expect(page.locator('.xref-ref-row')).toHaveCount(0)
  await expect(page.locator('.xref-refs .loading')).toHaveCount(0)
  await expect(page.locator('.xref-refs')).toHaveCount(0)

  // Switch symbol: start from a fresh page on switch.c with two symbols,
  // hold an origin request for beta, switch symbol to alpha via Back while it
  // is pending, and ensure the stale response cannot relabel or fill alpha's
  // default refs. Forward recovers and a new filter still works.
  await page.unroute('**/api/v1/refs**')
  await page.goto(
    `${serverA!.url}/?path=src/switch.c&line=1&snapshot_id=${encodeURIComponent(genA)}`,
  )
  await expect(page.locator('#filebar')).toContainText('src/switch.c')
  await expect(page.locator('.xref-symbol').filter({ hasText: 'alpha_fn' }).first()).toBeVisible()
  await page
    .locator('.xref-symbol')
    .filter({ hasText: 'alpha_fn' })
    .first()
    .click()
  await expect(page.locator('.xref-refs')).toBeVisible()
  await expect(page.locator('.xref-refs-origin-select')).toBeVisible()
  const alphaSymbol = Number(
    await page.locator('.xref-refs').getAttribute('data-symbol-id'),
  )
  await expect(page.locator('.xref-refs-filter-current')).toContainText(
    'Default merged view (all origins)',
  )
  await page
    .locator('.xref-symbol')
    .filter({ hasText: 'beta_fn' })
    .first()
    .click()
  await expect(page.locator('.xref-refs')).toBeVisible()
  const betaSymbol = Number(
    await page.locator('.xref-refs').getAttribute('data-symbol-id'),
  )
  expect(betaSymbol).not.toBe(alphaSymbol)
  await expect(page.locator('.xref-refs-filter-current')).toContainText(
    'Default merged view (all origins)',
  )

  const gateSymbol = makeGate()
  let holdSymbolOrigin = true
  await page.route('**/api/v1/refs**', async (route) => {
    const url = new URL(route.request().url())
    if (
      url.pathname.endsWith('/api/v1/refs') &&
      url.searchParams.get('origin') === ORIGIN_A &&
      url.searchParams.get('symbol_id') === String(betaSymbol) &&
      holdSymbolOrigin
    ) {
      holdSymbolOrigin = false
      const response = await route.fetch()
      expect(response.status()).toBe(200)
      gateSymbol.markStarted()
      await gateSymbol.promise
      await route.fulfill({ response })
      return
    }
    await route.continue()
  })
  await page.locator('.xref-refs-origin-select').selectOption({
    value: ORIGIN_A,
  })
  await page.locator('.xref-refs-origin-apply').click()
  await gateSymbol.started
  await expect(page.locator('.xref-refs .loading')).toBeVisible()

  // Back restores the alpha symbol URL/default refs; the pending beta origin
  // response cannot overwrite or relabel it.
  await page.goBack()
  await expect(page.locator('.xref-refs')).toBeVisible()
  await expect(page.locator('.xref-refs')).toHaveAttribute(
    'data-symbol-id',
    String(alphaSymbol),
  )
  await expect(page.locator('.xref-refs-filter-current')).toContainText(
    'Default merged view (all origins)',
  )
  gateSymbol.release()
  await page.waitForTimeout(200)
  await expect(page.locator('.xref-refs')).toHaveAttribute(
    'data-symbol-id',
    String(alphaSymbol),
  )
  await expect(page.locator('.xref-refs-filter-current')).toContainText(
    'Default merged view (all origins)',
  )
  await expect(page.locator('.xref-refs')).toHaveAttribute(
    'data-filter-mode',
    'default',
  )
  await expect(page.locator('.xref-refs .xref-refs-error')).toHaveCount(0)

  // Forward restores beta and a fresh explicit origin Apply still works.
  await page.goForward()
  await expect(page.locator('.xref-refs')).toHaveAttribute(
    'data-symbol-id',
    String(betaSymbol),
  )
  await expect(page.locator('.xref-refs-filter-current')).toContainText(
    'Default merged view (all origins)',
  )
  await page.locator('.xref-refs-origin-select').selectOption({
    value: ORIGIN_B,
  })
  await page.locator('.xref-refs-origin-apply').click()
  await expect(page.locator('.xref-refs-filter-current')).toContainText(
    `origin ${ORIGIN_B}`,
  )
  await expect(
    page.locator('.xref-refs .xref-refs-empty'),
  ).toContainText('complete empty result')
  await expect(page.locator('.xref-refs-origin-apply')).toBeFocused()
})

test('real-server per-row origin evidence matches HTTP oracle for default/A/B/l1 full pages with fallback/partial, safe raw text, preview and zero extra requests', async ({
  page,
}) => {
  const allRequests: string[] = []
  const refsRequests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    allRequests.push(url.toString())
    if (url.pathname.endsWith('/api/v1/refs')) refsRequests.push(url)
  })
  await openTargetXref(page, serverA!, genA, symbolA)
  await assertRenderedEvidenceMatches(
    page,
    oracleDefaultA.pages[0].references,
    null,
  )
  expect(await page.locator('.xref-ref-origin-fallback').count()).toBe(0)
  const urlBefore = page.url()
  const historyBefore = await page.evaluate(() => history.length)
  const editorBefore = (await page.locator('.cm-content').textContent()) ?? ''
  const allBeforeExpand = allRequests.length
  const refsBeforeExpand = refsRequests.length
  const firstRow = page.locator('.xref-ref-row').first()
  await expect(firstRow.locator('.xref-ref-origin-chip')).toHaveText([
    ORIGIN_A,
  ])
  await firstRow.locator('.xref-ref-evidence summary').click()
  await expect(firstRow.locator('.xref-ref-evidence')).toHaveAttribute(
    'open',
    '',
  )
  await expect(firstRow.locator('.xref-ref-evidence-item')).toHaveCount(1)
  await expect(firstRow.locator('.xref-ref-evidence-item')).toContainText(
    `origin: ${ORIGIN_A}`,
  )
  await firstRow.locator('.xref-ref-evidence summary').click()
  await page.waitForTimeout(100)
  expect(allRequests.length).toBe(allBeforeExpand)
  expect(refsRequests.length).toBe(refsBeforeExpand)
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)
  expect(await page.locator('.cm-content').textContent()).toBe(editorBefore)

  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-ref-row')).toHaveCount(223)
  await assertRenderedEvidenceMatches(page, oracleDefaultA.references, null)
  await expect(page.locator('.xref-ref-origin-fallback')).toHaveCount(0)
  const sharedIndex = oracleDefaultA.references.findIndex(
    (ref) => ref.path === 'src/shared.c' && ref.start_line === 0,
  )
  const sharedRow = page.locator('.xref-ref-row').nth(sharedIndex)
  await expect(sharedRow.locator('.xref-ref-origin-chip')).toHaveText([
    ORIGIN_A,
    ORIGIN_B,
  ])
  await sharedRow.locator('.xref-ref-evidence summary').click()
  await expect(sharedRow.locator('.xref-ref-evidence-item')).toHaveCount(2)
  await expect(
    sharedRow.locator('.xref-ref-evidence-item').nth(0),
  ).toContainText(`origin: ${ORIGIN_A}`)
  await expect(
    sharedRow.locator('.xref-ref-evidence-item').nth(1),
  ).toContainText(`origin: ${ORIGIN_B}`)
  await expect(sharedRow.locator('img, script')).toHaveCount(0)
  const partialIndexDefault = oracleDefaultA.references.findIndex(
    (ref) => ref.path === 'src/partial.c',
  )
  const partialRow = page.locator('.xref-ref-row').nth(partialIndexDefault)
  await expect(partialRow.locator('.xref-ref-origin-chip')).toHaveText([
    ORIGIN_A,
  ])
  await expect(partialRow.locator('.xref-ref-origin-fallback')).toHaveCount(0)
  await expect(partialRow.locator('.xref-ref-origin-partial')).toContainText(
    'evidence_partial=true',
  )
  await expect(partialRow.locator('.xref-ref-origin-partial')).toContainText(
    'primary_is_final=false',
  )
  const allBeforePartialExpand = allRequests.length
  const refsBeforePartialExpand = refsRequests.length
  await partialRow.locator('.xref-ref-evidence summary').click()
  await expect(partialRow.locator('.xref-ref-evidence-body')).toContainText(
    'evidence_partial=true',
  )
  await expect(partialRow.locator('.xref-ref-evidence-body')).toContainText(
    'primary_is_final=false',
  )
  await expect(partialRow.locator('.xref-ref-evidence-body')).toContainText(
    'occurrence evidence budget reached',
  )
  await page.waitForTimeout(100)
  expect(allRequests.length).toBe(allBeforePartialExpand)
  expect(refsRequests.length).toBe(refsBeforePartialExpand)

  await applyOrigin(page, ORIGIN_A)
  await assertRenderedEvidenceMatches(
    page,
    oracleAA.pages[0].references,
    ORIGIN_A,
  )
  await expect(page.locator('.xref-ref-origin-fallback')).toHaveCount(0)
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-ref-row')).toHaveCount(211)
  await assertRenderedEvidenceMatches(page, oracleAA.references, ORIGIN_A)
  const fallbackRowsA = oracleAA.references.filter(
    (ref) =>
      Array.isArray(ref.origins) &&
      ref.origins.length === 1 &&
      ref.origins[0] === 'l1',
  )
  expect(fallbackRowsA.length).toBeGreaterThan(0)
  const fallbackMarkersA = page.locator('.xref-ref-origin-fallback')
  await expect(fallbackMarkersA).toHaveCount(fallbackRowsA.length)
  for (let i = 0; i < fallbackRowsA.length; i += 1) {
    await expect(fallbackMarkersA.nth(i)).toContainText('L1 fallback')
    await expect(fallbackMarkersA.nth(i)).toContainText('only l1 evidence')
    await expect(fallbackMarkersA.nth(i)).toContainText(
      `requested origin: ${ORIGIN_A}`,
    )
    await expect(fallbackMarkersA.nth(i)).not.toContainText(
      'full origin evidence unknown',
    )
  }
  const partialIndexA = oracleAA.references.findIndex(
    (ref) => ref.path === 'src/partial.c',
  )
  const partialA = page.locator('.xref-ref-row').nth(partialIndexA)
  await expect(partialA.locator('.xref-ref-origin-chip')).toHaveText([
    ORIGIN_A,
  ])
  await expect(partialA.locator('.xref-ref-origin-fallback')).toHaveCount(0)
  await expect(partialA.locator('.xref-ref-origin-partial')).toContainText(
    'evidence_partial=true',
  )
  const fallbackIndexA = oracleAA.references.findIndex(
    (ref) => ref.path === 'src/l1_only.c',
  )
  const fallbackRowA = page.locator('.xref-ref-row').nth(fallbackIndexA)
  await expect(fallbackRowA.locator('.xref-ref-origin-chip')).toHaveText([
    'l1',
  ])
  const allBeforeFallbackExpand = allRequests.length
  const refsBeforeFallbackExpand = refsRequests.length
  await fallbackRowA.locator('.xref-ref-evidence summary').click()
  await expect(fallbackRowA.locator('.xref-ref-evidence-body')).toContainText(
    'Known origins: l1',
  )
  await expect(fallbackRowA.locator('.xref-ref-evidence-body')).toContainText(
    'evidence_partial=false',
  )
  await page.waitForTimeout(100)
  expect(allRequests.length).toBe(allBeforeFallbackExpand)
  expect(refsRequests.length).toBe(refsBeforeFallbackExpand)

  await applyOrigin(page, ORIGIN_B)
  await assertRenderedEvidenceMatches(page, oracleBA.references, ORIGIN_B)
  const fallbackRowsB = oracleBA.references.filter(
    (ref) =>
      Array.isArray(ref.origins) &&
      ref.origins.length === 1 &&
      ref.origins[0] === 'l1',
  )
  expect(fallbackRowsB.length).toBeGreaterThan(0)
  await expect(page.locator('.xref-ref-origin-fallback')).toHaveCount(
    fallbackRowsB.length,
  )
  await expect(page.locator('.xref-ref-origin-fallback').first()).toContainText(
    `requested origin: ${ORIGIN_B}`,
  )
  await expect(page.locator('.xref-refs-more')).toHaveCount(0)

  await applyOrigin(page, 'l1')
  await assertRenderedEvidenceMatches(
    page,
    oracleL1A.pages[0].references,
    'l1',
  )
  await expect(page.locator('.xref-ref-origin-fallback')).toHaveCount(0)
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-ref-row')).toHaveCount(223)
  await assertRenderedEvidenceMatches(page, oracleL1A.references, 'l1')
  await expect(page.locator('.xref-ref-origin-fallback')).toHaveCount(0)

  await applyOrigin(page, null)
  await assertRenderedEvidenceMatches(
    page,
    oracleDefaultA.pages[0].references,
    null,
  )
  const refsBeforePreview = refsRequests.length
  await page.locator('.xref-ref-preview-open').first().click()
  await expect(page.locator('.xref-ref-preview-panel')).toContainText(
    'GEN A A',
  )
  expect(refsRequests.length).toBe(refsBeforePreview)
  const allBeforeDetails = allRequests.length
  await page.locator('.xref-ref-evidence summary').first().click()
  await page.waitForTimeout(100)
  expect(refsRequests.length).toBe(refsBeforePreview)
  expect(allRequests.length).toBe(allBeforeDetails)
  await expect(page.locator('.xref-ref-preview-panel')).toContainText(
    'GEN A A',
  )

  const firstRef = oracleDefaultA.references[0]
  await page.locator('.xref-ref').first().click()
  await expect(page.locator('#filebar')).toContainText(firstRef.path)
  const navigated = new URL(page.url())
  expect(navigated.searchParams.get('path')).toBe(firstRef.path)
  expect(navigated.searchParams.get('snapshot_id')).toBe(genA)
  expect(navigated.searchParams.get('line')).toBe(
    String(firstRef.start_line + 1),
  )
  expect(refsRequests).toHaveLength(8)
})
