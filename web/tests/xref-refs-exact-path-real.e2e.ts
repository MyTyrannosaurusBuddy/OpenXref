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
  ].filter((v): v is string => Boolean(v))
  for (const c of candidates) if (fs.existsSync(c)) return c
  throw new Error(`xref binary not found; set XREF_BIN (tried ${candidates.join(', ')})`)
}
function runChecked(command: string, args: string[], cwd?: string) {
  const result = spawnSync(command, args, { cwd, encoding: 'utf8', timeout: 120_000 })
  if (result.status !== 0) {
    throw new Error(`${command} ${args.join(' ')} failed (${result.status}):\n${result.stdout}\n${result.stderr}`)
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
interface Server { child: ChildProcess; url: string; logs: () => string }
async function startServer(binary: string, index: string, repo: string, snapshot: string, staticDir: string): Promise<Server> {
  const port = await freePort()
  const args = ['serve', '-i', index, '--root', repo, '--snapshot', snapshot, '--static-dir', staticDir, '-p', String(port), '--bind', '127.0.0.1']
  let output = ''
  const child = spawn(binary, args, { stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true })
  child.stdout?.on('data', (chunk) => { output += String(chunk) })
  child.stderr?.on('data', (chunk) => { output += String(chunk) })
  const url = `http://127.0.0.1:${port}`
  const deadline = Date.now() + 20_000
  for (;;) {
    if (child.exitCode != null) throw new Error(`xref serve exited before healthy (${child.exitCode}):\n${output}`)
    try {
      const r = await fetch(`${url}/api/v1/health`)
      if (r.ok && ((await r.json()) as { ready?: boolean }).ready === true) return { child, url, logs: () => output }
    } catch {}
    if (Date.now() > deadline) { child.kill(); throw new Error(`xref serve did not become healthy:\n${output}`) }
    await new Promise((resolve) => setTimeout(resolve, 100))
  }
}
async function stopServer(server: Server | undefined) {
  const child = server?.child
  if (!child || child.exitCode != null) return
  child.kill()
  await new Promise<void>((resolve) => {
    const timer = setTimeout(() => { child.kill('SIGKILL'); resolve() }, 3000)
    child.once('exit', () => { clearTimeout(timer); resolve() })
  })
}
function pbVarint(value: number | bigint): Buffer {
  let v = typeof value === 'bigint' ? value : BigInt(value)
  const out: number[] = []
  do { let b = Number(v & 0x7fn); v >>= 7n; if (v > 0n) b |= 0x80; out.push(b) } while (v > 0n)
  return Buffer.from(out)
}
function pbTag(field: number, wire: number): Buffer { return pbVarint((field << 3) | wire) }
function pbBytes(field: number, value: Buffer): Buffer { return Buffer.concat([pbTag(field, 2), pbVarint(value.length), value]) }
function pbString(field: number, value: string): Buffer { return pbBytes(field, Buffer.from(value, 'utf8')) }
function pbInt(field: number, value: number): Buffer { return Buffer.concat([pbTag(field, 0), pbVarint(value)]) }
function pbPackedInts(field: number, values: number[]): Buffer { return pbBytes(field, Buffer.concat(values.map((v) => pbVarint(v)))) }
function occurrence(line0: number, startColumn: number, endColumn: number, symbol: string, roleBits = 0): Buffer {
  return Buffer.concat([pbPackedInts(1, [line0, startColumn, endColumn]), pbString(2, symbol), pbInt(3, roleBits)])
}
function lineOccurrence(content: string, line0: number, needle: string, symbol: string, roleBits = 0): Buffer {
  const lines = content.split('\n')
  const column = lines[line0].indexOf(needle)
  expect(column, `missing ${needle} on line ${line0}`).toBeGreaterThanOrEqual(0)
  return occurrence(line0, column, column + needle.length, symbol, roleBits)
}
function scipDocument(relPath: string, occurrences: Buffer[]): Buffer {
  return Buffer.concat([pbString(1, relPath), ...occurrences.map((o) => pbBytes(2, o)), pbString(4, 'cpp'), pbInt(6, 1)])
}
function writeScip(repo: string, files: Record<string, string>, which: 'A' | 'B', out: string) {
  const target = 'cxx . . . target_fn().'
  const docs: Buffer[] = []
  const doc = (rel: string, occurrences: Buffer[]) => docs.push(scipDocument(rel, occurrences))
  doc('src/defs.c', [lineOccurrence(files['src/defs.c'], 1, 'target_fn', target, 1)])
  const targetLines = (rel: string) => {
    const out: Buffer[] = []
    files[rel].split('\n').forEach((line, i) => {
      if (line.includes('target_fn')) out.push(lineOccurrence(files[rel], i, 'target_fn', target, 0))
    })
    return out
  }
  if (which === 'A') {
    const many = targetLines('src/a_many.c')
    // Put >512 SCIP target occurrences on the first target_fn occurrence so
    // page 1 (200 rows) has evidence_partial/evidence_complete=false while the
    // final page (5 rows) is complete, reproducing the #144 P2 cumulative
    // evidence status case on a real 205-row exact path.
    for (let i = 0; i < 512; i += 1) {
      many.push(lineOccurrence(files['src/a_many.c'], 0, 'target_fn', `cxx . . . many_noise${i}#`, 0))
    }
    doc('src/a_many.c', many)
    doc('src/a_many.c.extra.c', targetLines('src/a_many.c.extra.c'))
    doc('src/Case.c', targetLines('src/Case.c'))
    doc('src/with space+100%.c', targetLines('src/with space+100%.c'))
    doc('src/caf\u00e9.c', targetLines('src/caf\u00e9.c'))
    doc('src/nfd/cafe\u0301.c', targetLines('src/nfd/cafe\u0301.c'))
    const partial = [lineOccurrence(files['src/partial.c'], 0, 'target_fn', target, 0)]
    for (let i = 0; i < 512; i += 1) {
      partial.push(lineOccurrence(files['src/partial.c'], 0, 'target_fn', `cxx . . . noise${i}#`, 0))
    }
    doc('src/partial.c', partial)
  } else {
    doc('src/b_many.c', [])
    doc('src/l1_fallback.c', [occurrence(0, 4, 9, 'cxx . . . outer_ctx#', 1)])
  }
  const metadata = pbString(3, repo)
  fs.writeFileSync(out, Buffer.concat([pbBytes(1, metadata), ...docs.map((d) => pbBytes(2, d))]))
}
function stripOriginPostings(index: string, snapshot: string) {
  const db = new DatabaseSync(path.join(index, 'generations', snapshot, 'index.sqlite'))
  try {
    db.exec("DROP TABLE IF EXISTS ref_origin_occurrence_keys; DELETE FROM meta WHERE key='ref_origin_occurrence_keys'; PRAGMA wal_checkpoint(TRUNCATE);")
  } finally { db.close() }
}
function genFiles(label: 'A' | 'B'): Record<string, string> {
  const base = label === 'A' ? 4 : 14
  const dir: Record<string, string> = {}
  dir['src/defs.h'] = 'int target_fn(int x);\n'
  dir['src/defs.c'] = `#include "defs.h"\nint target_fn(int x) { return x + ${base}; }\n`
  const many: string[] = []
  for (let i = 0; i < 205; i += 1) many.push(`int m_${i}(void) { return target_fn(${base + i}); }\n`)
  dir['src/a_many.c'] = many.join('')
  dir['src/a_many.c.extra.c'] = `int extra(void) { return target_fn(${base + 500}); }\n`
  dir['src/b_many.c'] = `int b0(void) { return ${base}; }\n`
  dir['src/Case.c'] = `int case_fn(void) { return target_fn(${base + 600}); }\n`
  dir['src/with space+100%.c'] = `int weird(void) { return target_fn(${base + 601}); }\n`
  dir['src/caf\u00e9.c'] = `int nfc(void) { return target_fn(${base + 602}); }\n`
  dir['src/nfd/cafe\u0301.c'] = `int nfd(void) { return target_fn(${base + 603}); }\n`
  dir['src/l1_fallback.c'] = `int fallback(void) { return target_fn(${base + 604}); }\n`
  dir['src/partial.c'] = `int p0(void) { return target_fn(${base + 700}); }\n`
  return dir
}
function makeFixture(binary: string) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-refs-exact-real-'))
  const repo = path.join(root, 'repo')
  const indexA = path.join(root, 'index-a')
  const indexB = path.join(root, 'index-b')
  const legacyIndex = path.join(root, 'legacy-index-b')
  fs.mkdirSync(repo, { recursive: true })
  git(repo, ['init', '-q'])
  git(repo, ['config', 'user.email', 'xref-exact-real@example.test'])
  git(repo, ['config', 'user.name', 'Xref Exact Real Test'])
  git(repo, ['config', 'core.autocrlf', 'false'])
  git(repo, ['config', 'commit.gpgsign', 'false'])
  const filesA = genFiles('A')
  for (const [rel, content] of Object.entries(filesA)) write(repo, rel, content)
  commitAll(repo, 'generation A')
  runChecked(binary, ['index', repo, '-o', indexA])
  const scipA = path.join(root, 'scip-A')
  const scipB = path.join(root, 'scip-B')
  writeScip(repo, filesA, 'A', scipA)
  writeScip(repo, filesA, 'B', scipB)
  runChecked(binary, ['import-scip', scipA, '-i', indexA, '--origin', 'ctx-a'])
  runChecked(binary, ['import-scip', scipB, '-i', indexA, '--origin', 'ctx-b'])
  const genA = fs.readFileSync(path.join(indexA, 'CURRENT'), 'utf8').trim()

  const filesB = genFiles('B')
  for (const [rel, content] of Object.entries(filesB)) write(repo, rel, content)
  commitAll(repo, 'generation B')
  runChecked(binary, ['index', repo, '-o', indexB])
  writeScip(repo, filesB, 'A', scipA)
  writeScip(repo, filesB, 'B', scipB)
  runChecked(binary, ['import-scip', scipA, '-i', indexB, '--origin', 'ctx-a'])
  runChecked(binary, ['import-scip', scipB, '-i', indexB, '--origin', 'ctx-b'])
  const genB = fs.readFileSync(path.join(indexB, 'CURRENT'), 'utf8').trim()
  expect(genA).not.toBe(genB)
  fs.cpSync(indexB, legacyIndex, { recursive: true })
  stripOriginPostings(legacyIndex, genB)
  // Dirty live worktree after indexing must never affect pinned snapshot reads.
  write(repo, 'src/defs.c', `#include "defs.h"\nint target_fn(int x) { return 999; } // DIRTY LIVE ONLY\n`)
  write(repo, 'src/a_many.c', `int dirty_live(void) { return target_fn(999); }\n`)
  return { root, repo, indexA, indexB, legacyIndex, genA, genB }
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
  evidence?: unknown[]
  primary_conflict?: boolean
  primary_is_final?: boolean
  evidence_partial?: boolean
  partial_reason?: string | null
  origins_truncated?: boolean
  untargeted_origins_truncated?: boolean
}
interface RefsPage {
  snapshot_id: string
  requested_symbol_id?: number
  exact_path?: string
  origin?: string | null
  references: RefLocation[]
  next_offset: number | null
  next_cursor?: string | null
  terminal?: boolean
  complete: boolean
  evidence_budget_reached?: boolean
  evidence_complete?: boolean
  partial_reason?: string | null
  work?: { posting_rows?: number }
}
function occurrenceKey(ref: RefLocation): string {
  return typeof ref.start_byte === 'number' && typeof ref.end_byte === 'number'
    ? `${ref.path}\n${ref.start_byte}\n${ref.end_byte}`
    : `${ref.path}\n${ref.start_line}\n${ref.start_character}\n${ref.end_line}\n${ref.end_character}`
}
function expectedRow(ref: RefLocation) {
  return {
    loc: `${ref.path}:${ref.start_line + 1}:${ref.start_character + 1}`,
    kind: `${ref.kind}${ref.status ? ` · ${ref.status}` : ''}${ref.confidence ? ` · ${ref.confidence}` : ''}${ref.confidence_scope === 'import' ? ' · import' : ''}`,
    partial: ref.evidence_partial || ref.origins_truncated || ref.untargeted_origins_truncated ? (ref.partial_reason ?? 'partial evidence') : null,
    refPath: ref.path,
    refLine: String(ref.start_line),
    refCharacter: String(ref.start_character),
    occurrenceKey: occurrenceKey(ref),
  }
}
async function renderedRows(page: Page) {
  return page.locator('.xref-ref-row').evaluateAll((rows) =>
    rows.map((row) => {
      const preview = row.querySelector('.xref-ref-preview-open') as HTMLElement | null
      return {
        loc: row.querySelector('.xref-ref-loc')?.textContent ?? '',
        kind: row.querySelector('.xref-ref-kind')?.textContent ?? '',
        partial: row.querySelector('.xref-ref-partial')?.textContent ?? null,
        refPath: preview?.dataset.refPath ?? null,
        refLine: preview?.dataset.refLine ?? null,
        refCharacter: preview?.dataset.refCharacter ?? null,
        occurrenceKey: preview?.dataset.occurrenceKey ?? null,
      }
    }),
  )
}
async function assertRows(page: Page, refs: RefLocation[]) {
  await expect(page.locator('.xref-ref-row')).toHaveCount(refs.length)
  expect(await renderedRows(page)).toEqual(refs.map(expectedRow))
}
async function directSymbolId(server: Server, snapshot: string): Promise<number> {
  const r = await fetch(`${server.url}/api/v1/xref?path=src%2Fdefs.c&line=1&character=5&snapshot_id=${encodeURIComponent(snapshot)}`)
  expect(r.status).toBe(200)
  const body = (await r.json()) as { primary_symbol_id?: number }
  expect(typeof body.primary_symbol_id).toBe('number')
  return body.primary_symbol_id as number
}
async function fetchExactOracle(server: Server, snapshot: string, symbolId: number, exactPath: string, origin: string | null): Promise<{ pages: RefsPage[]; references: RefLocation[] }> {
  const pages: RefsPage[] = []
  let cursor: string | null = null
  for (let attempt = 0; attempt < 20; attempt += 1) {
    let url = `${server.url}/api/v1/refs?symbol_id=${symbolId}&limit=200&snapshot_id=${encodeURIComponent(snapshot)}&exact_path=${encodeURIComponent(exactPath)}`
    if (origin != null) url += `&origin=${encodeURIComponent(origin)}`
    if (cursor != null) url += `&cursor=${encodeURIComponent(cursor)}`
    const r = await fetch(url)
    expect(r.status, url).toBe(200)
    const page = (await r.json()) as RefsPage
    expect(page.exact_path).toBe(exactPath)
    pages.push(page)
    if (page.next_cursor != null) cursor = page.next_cursor
    else break
  }
  return { pages, references: pages.flatMap((p) => p.references) }
}
async function openSymbol(page: Page, server: Server, snapshot: string, symbolId: number) {
  await page.goto(`${server.url}/?path=src/defs.c&line=2&snapshot_id=${encodeURIComponent(snapshot)}`)
  await expect(page.locator('#filebar')).toContainText('src/defs.c')
  const symbol = page.locator('.xref-symbol').filter({ hasText: 'target_fn' }).first()
  await expect(symbol).toBeVisible()
  await symbol.click()
  await expect(page.locator('.xref-refs')).toHaveCount(1)
  await expect(page.locator('.xref-refs')).toHaveAttribute('data-symbol-id', String(symbolId))
  await expect(page.locator('.xref-ref-row').first()).toBeVisible()
}
async function applyExactPath(page: Page, value: string) {
  const input = page.locator('.xref-refs-path-input')
  await input.fill(value)
  await page.locator('.xref-refs-path-apply').click()
}
async function applyOrigin(page: Page, origin: string | null) {
  await page.locator('.xref-refs-origin-select').selectOption(origin === null ? '' : { value: origin })
  await page.locator('.xref-refs-origin-apply').click()
}
function refsLog(page: Page): URL[] {
  const urls: URL[] = []
  page.on('request', (req) => {
    const url = new URL(req.url())
    if (url.pathname.endsWith('/api/v1/refs')) urls.push(url)
  })
  return urls
}

let binary = ''
let repo = ''
let indexA = ''
let indexB = ''
let legacyIndex = ''
let genA = ''
let genB = ''
let symbolA = 0
let symbolB = 0
let serverA: Server | undefined
let serverB: Server | undefined
let serverLegacy: Server | undefined

test.describe.configure({ mode: 'serial' })
test.beforeAll(async () => {
  binary = binaryPath()
  const staticDir = path.join(repoRoot(), 'web', 'dist')
  if (!fs.existsSync(path.join(staticDir, 'index.html'))) throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
  const fixture = makeFixture(binary)
  repo = fixture.repo
  indexA = fixture.indexA
  indexB = fixture.indexB
  legacyIndex = fixture.legacyIndex
  genA = fixture.genA
  genB = fixture.genB
  serverA = await startServer(binary, indexA, repo, genA, staticDir)
  serverB = await startServer(binary, indexB, repo, genB, staticDir)
  serverLegacy = await startServer(binary, legacyIndex, repo, genB, staticDir)
  symbolA = await directSymbolId(serverA, genA)
  symbolB = await directSymbolId(serverB, genB)
})
test.afterAll(async () => {
  await stopServer(serverA)
  await stopServer(serverB)
  await stopServer(serverLegacy)
})

test('real Git A/B two-origin SCIP exact path literal pages, origin/L1 fallback, partial, clear, dirty isolation and legacy typed error match HTTP oracle', async ({ page }) => {
  const requests = refsLog(page)
  await openSymbol(page, serverB!, genB, symbolB)

  // Literal weird / prefix / case / NFC/NFD paths; every request carries the
  // fixed pin and exact_path, never offset or an unfiltered fallback.
  for (const literalPath of [
    'src/a_many.c.extra.c',
    'src/Case.c',
    'src/with space+100%.c',
    'src/caf\u00e9.c',
    'src/nfd/cafe\u0301.c',
    'src/l1_fallback.c',
  ]) {
    await applyExactPath(page, literalPath)
    const oracle = await fetchExactOracle(serverB!, genB, symbolB, literalPath, null)
    await expect(page.locator('.xref-refs-filter-current')).toContainText(literalPath)
    await expect(page.locator('.xref-refs')).toHaveAttribute('data-filter-exact-path', literalPath)
    const req = requests[requests.length - 1]
    expect(req.searchParams.get('exact_path')).toBe(literalPath)
    expect(req.searchParams.get('snapshot_id')).toBe(genB)
    expect(req.searchParams.get('offset')).toBeNull()
    expect(req.searchParams.get('cursor')).toBeNull()
    await assertRows(page, oracle.references)
  }
  for (const noHitPath of ['src/case.c', 'src/a_many', 'src/missing.c']) {
    await applyExactPath(page, noHitPath)
    const oracle = await fetchExactOracle(serverB!, genB, symbolB, noHitPath, null)
    expect(oracle.references).toHaveLength(0)
    await expect(page.locator('.xref-refs-empty')).toContainText('complete empty')
    await expect(page.locator('.xref-refs')).toHaveAttribute('data-filter-mode', 'exact_path')
    await assertRows(page, [])
  }

  // At least two pages + terminal for literal path with 205 occurrences.
  await applyExactPath(page, 'src/a_many.c')
  const manyOracle = await fetchExactOracle(serverB!, genB, symbolB, 'src/a_many.c', null)
  expect(manyOracle.pages.length).toBeGreaterThanOrEqual(2)
  expect(manyOracle.pages[0].references).toHaveLength(200)
  await assertRows(page, manyOracle.pages[0].references)
  await expect(page.locator('.xref-refs-more')).toBeVisible()
  await expect(page.locator('.xref-refs-enumeration-status')).toHaveAttribute('data-enumeration-complete', 'false')
  const moreReqBefore = requests.length
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-ref-row')).toHaveCount(manyOracle.references.length)
  expect(requests.length).toBe(moreReqBefore + 1)
  const moreReq = requests[requests.length - 1]
  expect(moreReq.searchParams.get('exact_path')).toBe('src/a_many.c')
  expect(moreReq.searchParams.get('snapshot_id')).toBe(genB)
  expect(moreReq.searchParams.get('cursor')).toBe(manyOracle.pages[0].next_cursor)
  expect(moreReq.searchParams.get('offset')).toBeNull()
  await expect(page.locator('.xref-refs-more')).toHaveCount(0)
  await expect(page.locator('.xref-refs-enumeration-status')).toHaveAttribute('data-enumeration-complete', 'true')
  await expect(page.locator('.xref-refs-enumeration-status')).toHaveAttribute('data-evidence-complete', 'false')
  await expect(page.locator('.xref-refs-enumeration-status')).toContainText('Occurrence enumeration: complete')
  await expect(page.locator('.xref-refs-enumeration-status')).toContainText('returned-row evidence: partial or unknown')
  await expect(page.locator('.xref-refs-partial-note')).toBeVisible()
  await expect(page.locator('.xref-ref-partial')).toHaveCount(1)
  expect(await renderedRows(page)).toEqual(
    [...manyOracle.pages[0].references, ...manyOracle.pages[1].references].map(expectedRow),
  )
  // Switching to a fully complete exact path resets accumulated evidence state.
  await applyExactPath(page, 'src/a_many.c.extra.c')
  const completeOracle = await fetchExactOracle(serverB!, genB, symbolB, 'src/a_many.c.extra.c', null)
  await assertRows(page, completeOracle.references)
  await expect(page.locator('.xref-refs-enumeration-status')).toHaveAttribute('data-enumeration-complete', 'true')
  await expect(page.locator('.xref-refs-enumeration-status')).toHaveAttribute('data-evidence-complete', 'true')
  await expect(page.locator('.xref-refs-partial-note')).toHaveCount(0)
  await expect(page.locator('.xref-ref-partial')).toHaveCount(0)

  // L1 fallback: default/ctx-b empty, ctx-a shows L1 fallback rows matching oracle.
  await applyExactPath(page, 'src/l1_fallback.c')
  await applyOrigin(page, 'ctx-a')
  const fallbackOracle = await fetchExactOracle(serverB!, genB, symbolB, 'src/l1_fallback.c', 'ctx-a')
  expect(fallbackOracle.references.length).toBeGreaterThan(0)
  const fallbackReq = requests[requests.length - 1]
  expect(fallbackReq.searchParams.get('exact_path')).toBe('src/l1_fallback.c')
  expect(fallbackReq.searchParams.get('origin')).toBe('ctx-a')
  expect(fallbackReq.searchParams.get('snapshot_id')).toBe(genB)
  await assertRows(page, fallbackOracle.references)
  await expect(page.locator('.xref-ref-origin-fallback').first()).toContainText('L1 fallback')
  await applyOrigin(page, 'ctx-b')
  const hiddenOracle = await fetchExactOracle(serverB!, genB, symbolB, 'src/l1_fallback.c', 'ctx-b')
  expect(hiddenOracle.references).toHaveLength(0)
  await expect(page.locator('.xref-refs-empty')).toContainText('complete empty')
  await assertRows(page, [])

  // Partial occurrence evidence vs enumeration completeness.
  await applyOrigin(page, 'ctx-a')
  await applyExactPath(page, 'src/partial.c')
  const partialOracle = await fetchExactOracle(serverB!, genB, symbolB, 'src/partial.c', 'ctx-a')
  expect(partialOracle.references.length).toBeGreaterThan(0)
  await assertRows(page, partialOracle.references)
  await expect(page.locator('.xref-refs-enumeration-status')).toHaveAttribute('data-evidence-complete', 'false')
  await expect(page.locator('.xref-refs-partial-note')).toBeVisible()
  await expect(page.locator('.xref-ref-partial')).toHaveCount(1)
  await expect(page.locator('.xref-ref-partial').first()).toContainText('evidence')

  // Explicit clear restores old unfiltered protocol while keeping origin; no
  // exact_path/cursor leak and live dirty worktree never leaks into pinned rows.
  await page.locator('.xref-refs-path-clear').click()
  await expect(page.locator('.xref-refs')).toHaveAttribute('data-filter-mode', 'origin')
  await expect(page.locator('.xref-refs-filter-current')).not.toContainText('exact path')
  const clearReq = requests[requests.length - 1]
  expect(clearReq.searchParams.get('exact_path')).toBeNull()
  expect(clearReq.searchParams.get('origin')).toBe('ctx-a')
  expect(clearReq.searchParams.get('offset')).toBe('0')
  expect(clearReq.searchParams.get('cursor')).toBeNull()
  await expect(page.locator('.xref-refs-enumeration-status')).toHaveCount(0)
  await expect(page.locator('.xref-refs-path-input')).toHaveValue('')

  // No fallback request without exact_path while exact mode is applied.
  const countBefore = requests.length
  await applyExactPath(page, 'src/a_many.c')
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  const exactModeRequests = requests.slice(countBefore)
  expect(exactModeRequests.length).toBe(1)
  expect(exactModeRequests[0].searchParams.get('exact_path')).toBe('src/a_many.c')
  expect(exactModeRequests[0].searchParams.get('snapshot_id')).toBe(genB)
  const dirtyOracle = await fetchExactOracle(serverB!, genB, symbolB, 'src/a_many.c', 'ctx-a')
  expect(await renderedRows(page)).toEqual(dirtyOracle.pages[0].references.slice(0, 200).map(expectedRow))

  // Real wrong pin against the real server is typed 409 snapshot_mismatch.
  const wrongPinResp = await fetch(
    `${serverB!.url}/api/v1/refs?symbol_id=${symbolB}&limit=200&snapshot_id=${encodeURIComponent(genA)}&exact_path=${encodeURIComponent('src/a_many.c')}`,
  )
  expect(wrongPinResp.status).toBe(409)
  expect(((await wrongPinResp.json()) as { code?: string }).code).toBe('snapshot_mismatch')
})

test('real legacy missing-origin-postings server shows typed exact path UI error without fallback', async ({ page }) => {
  await openSymbol(page, serverLegacy!, genB, symbolB)
  await applyExactPath(page, 'src/a_many.c')
  await applyOrigin(page, 'ctx-a')
  const error = page.locator('.xref-refs-error')
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toHaveAttribute('data-error-code', 'refs_exact_path_unavailable')
  await expect(error).toHaveAttribute('data-error-kind', 'refs_exact_path_unavailable')
  await expect(error).toContainText('Exact path references unavailable')
  await expect(error).toContainText('No implicit rebuild or fallback')
  await expect(page.locator('.xref-ref-row')).toHaveCount(0)
  await expect(page.locator('.xref-refs-filter-current')).toContainText('src/a_many.c')
  await expect(page.locator('.xref-refs-filter-current')).toContainText('origin ctx-a')
})
