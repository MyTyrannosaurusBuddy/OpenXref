import { expect, test, type Page, type Route } from '@playwright/test'
import { spawn, spawnSync, type ChildProcess } from 'node:child_process'
import fs from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'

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
    timeout: 180_000,
  })
  if (result.status !== 0) {
    throw new Error(
      `${command} ${args.join(' ')} failed (${result.status}):\nstdout:\n${result.stdout}\nstderr:\n${result.stderr}`,
    )
  }
  return (result.stdout ?? '').trim()
}

function git(repo: string, args: string[]): string {
  return runChecked('git', ['-C', repo, ...args])
}

function gitBlob(repo: string, commit: string, relPath: string): string {
  const result = spawnSync('git', ['-C', repo, 'show', `${commit}:${relPath}`], {
    timeout: 180_000,
    maxBuffer: 64 * 1024 * 1024,
  })
  if (result.status !== 0) {
    throw new Error(
      `git show ${commit}:${relPath} failed (${result.status}):\n${result.stderr?.toString('utf8')}`,
    )
  }
  return result.stdout.toString('utf8')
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
  const child = spawn(
    binary,
    [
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
    ],
    { stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true },
  )
  let output = ''
  child.stdout?.on('data', (chunk) => {
    output += String(chunk)
  })
  child.stderr?.on('data', (chunk) => {
    output += String(chunk)
  })
  const url = `http://127.0.0.1:${port}`
  const deadline = Date.now() + 25_000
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

interface TargetLocation {
  path: string
  role?: string
  start_line: number
  start_character: number
  end_line: number
  end_character: number
  start_byte?: number
  end_byte?: number
}

interface XrefTarget {
  symbol_id: number
  name: string
  kind: string
  role: string
  scheme: string
  raw_symbol: string
  location: TargetLocation | null
  definition: TargetLocation | null
  definitions: TargetLocation[]
  locations: TargetLocation[]
}

interface XrefResult {
  snapshot_id: string
  status: string
  primary_symbol_id: number | null
  targets: XrefTarget[]
}

interface FileWindowResponse {
  snapshot_id: string
  path: string
  lang: string | null
  encoding: string
  start_line: number
  end_line: number
  total_lines: number
  lines: string[]
}

interface PreviewRequest {
  raw: string
  url: URL
}

const weirdPath = 'src/中文 空格+%字面.c'
const longEmojiCount = 2200

function genFiles(label: 'A' | 'B'): Record<string, string> {
  const base = label === 'A' ? 10 : 20
  const files: Record<string, string> = {}
  files['src/defs.h'] = 'int target_fn(int x);\n'
  files['src/defs.c'] =
    '#include "defs.h"\n' +
    `int target_fn(int x) { return x + ${label === 'A' ? 4 : 14}; } // GEN ${label} defs\n`
  files['src/first.c'] =
    `int first_fn(void) { return ${label === 'A' ? 1 : 11}; } // GEN ${label} first\n`
  files['src/last.c'] =
    `// last file ${label}\n` +
    `int middle_fn(void) { return ${label === 'A' ? 2 : 12}; }\n` +
    `int last_fn(void) { return ${label === 'A' ? 3 : 13}; }`
  files[weirdPath] =
    `/* 中文 😀 GEN ${label} */\r\n` +
    `\t  int before = ${label === 'A' ? 1 : 2};  \r\n` +
    `int crlf_fn(void) { return ${base + 2}; } // GEN ${label} crlf 中文 😀\r\n` +
    `  spaces <img src=x> & tab\tGEN ${label}\r\n` +
    `// boundary line 5 ${label}\r\n` +
    `// tail beyond 5-line window ${label}\r\n`
  files['src/long_before.c'] =
    `// ${'😀'.repeat(longEmojiCount)} BEFORE_${label}_END\n` +
    `// before line 2 ${label}\n` +
    `int long_before_fn(void) { return ${base + 3}; } // GEN ${label} before\n` +
    `// after line 4 ${label}\n` +
    `// after line 5 ${label}\n`
  files['src/long_self.c'] =
    `// before self line 1 ${label}\n` +
    `int long_self_fn(void) { return ${base + 4}; } // ${'😀'.repeat(longEmojiCount)} SELF_${label}_END\n` +
    `// after self line 3 ${label}\n`
  files['src/long_after.c'] =
    `int long_after_fn(void) { return ${base + 5}; } // GEN ${label} after\n` +
    `// ${'B'.repeat(9000)} AFTER_${label}_END\n` +
    `// line 3 ${label}\n`
  files['src/same_a.c'] =
    `int same_name(void) { return ${label === 'A' ? 5 : 15}; } // GEN ${label} same_a\n`
  files['src/same_b.c'] =
    `int same_name(void) { return ${label === 'A' ? 6 : 16}; } // GEN ${label} same_b\n`
  files['src/two_symbols.c'] =
    `int alpha_fn(void) { return ${label === 'A' ? 7 : 17}; }\n` +
    `int beta_fn(void) { return ${label === 'A' ? 8 : 18}; }\n`
  files['src/multi_a.c'] =
    `int shared_multi(void) { return ${label === 'A' ? 21 : 31}; } // GEN ${label} multi_a\n`
  files['src/multi_b.c'] =
    `int shared_multi(void) { return ${label === 'A' ? 22 : 32}; } // GEN ${label} multi_b\n`
  files['src/decl_only.h'] = 'int decl_only_fn(int x);\n'
  files['src/ext_use.c'] = 'void ext_use(void) { External; }\n'
  files['src/errors.c'] =
    `// error preview line 1 ${label}\n` +
    `// error preview line 2 ${label}\n` +
    `// error preview line 3 ${label}\n` +
    `int error_fn(void) { return ${label === 'A' ? 41 : 51}; } // GEN ${label} errors\n` +
    `// error preview line 5 ${label}\n` +
    `// error preview line 6 ${label}\n` +
    `// error preview line 7 ${label}\n`
  const many: string[] = []
  for (let i = 0; i < 205; i += 1) {
    many.push(
      `int many_${String(i + 1).padStart(3, '0')}(void) { return target_fn(${base + 100 + i}); } // ${label}\n`,
    )
  }
  files['src/refs_many.c'] = many.join('')
  return files
}

// Minimal real SCIP protobuf encoding for the generated fixture: one global
// symbol defined in two files (explicit multi-definition selection) and one
// external reference with no local location.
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

function scipDocument(
  relPath: string,
  content: string,
  symbol: string,
  needle: string,
  roleBits: number,
): Buffer {
  const index = content.indexOf(needle)
  expect(index, `missing ${needle} in ${relPath}`).toBeGreaterThanOrEqual(0)
  const before = content.slice(0, index)
  const line = before.split('\n').length - 1
  const lineStart = before.lastIndexOf('\n') + 1
  const startColumn = index - lineStart
  const occurrence = Buffer.concat([
    pbPackedInts(1, [line, startColumn, startColumn + needle.length]),
    pbString(2, symbol),
    pbInt(3, roleBits),
  ])
  return Buffer.concat([
    pbString(1, relPath),
    pbBytes(2, occurrence),
    pbString(4, 'cpp'),
    pbInt(6, 1),
  ])
}

function writeScipFixture(repoRootPath: string, files: Record<string, string>, out: string) {
  const shared = 'cxx . . . Shared#'
  const external = 'cxx . . . External#'
  const metadata = Buffer.concat([pbString(3, repoRootPath)])
  const docs = [
    scipDocument('src/multi_a.c', files['src/multi_a.c'], shared, 'shared_multi', 1),
    scipDocument('src/multi_b.c', files['src/multi_b.c'], shared, 'shared_multi', 1),
    scipDocument('src/ext_use.c', files['src/ext_use.c'], external, 'External', 0),
  ]
  const index = Buffer.concat([
    pbBytes(1, metadata),
    ...docs.map((doc) => pbBytes(2, doc)),
  ])
  fs.writeFileSync(out, index)
}

function makeFixture(binary: string): {
  root: string
  repo: string
  indexA: string
  indexB: string
  genA: string
  genB: string
  commitA: string
  commitB: string
} {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-definition-preview-real-'))
  const repo = path.join(root, 'repo')
  const indexA = path.join(root, 'index-a')
  const indexB = path.join(root, 'index-b')
  fs.mkdirSync(repo, { recursive: true })
  git(repo, ['init', '-q'])
  git(repo, ['config', 'user.email', 'xref-definition-preview-real@example.test'])
  git(repo, ['config', 'user.name', 'Xref Definition Preview Real Test'])
  git(repo, ['config', 'core.autocrlf', 'false'])
  git(repo, ['config', 'commit.gpgsign', 'false'])
  const filesA = genFiles('A')
  for (const [rel, content] of Object.entries(filesA)) write(repo, rel, content)
  commitAll(repo, 'generation A')
  const commitA = git(repo, ['rev-parse', 'HEAD'])
  runChecked(binary, ['index', repo, '-o', indexA])
  const scipA = path.join(root, 'relative-multi-a.scip')
  writeScipFixture(repo, filesA, scipA)
  runChecked(binary, ['import-scip', scipA, '-i', indexA, '--origin', 'real-multi'])
  const genA = fs.readFileSync(path.join(indexA, 'CURRENT'), 'utf8').trim()

  const filesB = genFiles('B')
  for (const [rel, content] of Object.entries(filesB)) write(repo, rel, content)
  commitAll(repo, 'generation B')
  const commitB = git(repo, ['rev-parse', 'HEAD'])
  runChecked(binary, ['index', repo, '-o', indexB])
  const scipB = path.join(root, 'relative-multi-b.scip')
  writeScipFixture(repo, filesB, scipB)
  runChecked(binary, ['import-scip', scipB, '-i', indexB, '--origin', 'real-multi'])
  const genB = fs.readFileSync(path.join(indexB, 'CURRENT'), 'utf8').trim()
  expect(genA).not.toBe(genB)

  // Dirty live working tree must never leak into either pinned snapshot.
  write(
    repo,
    'src/defs.c',
    '#include "defs.h"\nint target_fn(int x) { return 999; } // DIRTY LIVE ONLY\n',
  )
  write(
    repo,
    weirdPath,
    '/* DIRTY LIVE 中文 */\r\nint crlf_fn(void) { return 999; } // DIRTY LIVE ONLY\r\n',
  )
  write(
    repo,
    'src/same_a.c',
    'int same_name(void) { return 999; } // DIRTY LIVE ONLY\n',
  )
  write(
    repo,
    'src/multi_a.c',
    'int shared_multi(void) { return 999; } // DIRTY LIVE ONLY\n',
  )
  return { root, repo, indexA, indexB, genA, genB, commitA, commitB }
}

async function directXrefAt(
  server: Server,
  snapshot: string,
  pathName: string,
  line0: number,
  character: number,
): Promise<XrefResult> {
  const response = await fetch(
    `${server.url}/api/v1/xref?path=${encodeURIComponent(pathName)}&line=${line0}&character=${character}&snapshot_id=${encodeURIComponent(snapshot)}`,
  )
  expect(response.status).toBe(200)
  return (await response.json()) as XrefResult
}

function primaryTarget(result: XrefResult): XrefTarget {
  expect(result.primary_symbol_id).not.toBeNull()
  const target = result.targets.find(
    (candidate) => candidate.symbol_id === result.primary_symbol_id,
  )
  expect(target).toBeTruthy()
  return target!
}

async function directWindowOracle(
  server: Server,
  snapshot: string,
  commit: string,
  repo: string,
  filePath: string,
  line0: number,
): Promise<FileWindowResponse> {
  const start = Math.max(0, line0 - 2)
  const end = line0 + 3
  const response = await fetch(
    `${server.url}/api/v1/file?path=${encodeURIComponent(filePath)}&start_line=${start}&end_line=${end}&snapshot_id=${encodeURIComponent(snapshot)}`,
  )
  expect(response.status).toBe(200)
  const oracle = (await response.json()) as FileWindowResponse
  expect(oracle.snapshot_id).toBe(snapshot)
  expect(oracle.path).toBe(filePath)
  expect(oracle.start_line).toBe(start)
  const blobLines = gitBlob(repo, commit, filePath).split('\n')
  const expectedEnd = Math.min(end, blobLines.length)
  expect(oracle.total_lines).toBe(blobLines.length)
  expect(oracle.end_line).toBe(expectedEnd)
  expect(oracle.lines).toEqual(blobLines.slice(start, expectedEnd))
  return oracle
}

function previewRequestLog(page: Page): PreviewRequest[] {
  const requests: PreviewRequest[] = []
  page.on('request', (request) => {
    const raw = request.url()
    const url = new URL(raw)
    if (url.pathname.endsWith('/api/v1/file')) requests.push({ raw, url })
  })
  return requests
}

function assertSinglePreviewRequest(
  request: PreviewRequest | undefined,
  snapshot: string,
  filePath: string,
  start: number,
  end: number,
) {
  expect(request, 'missing preview request').toBeTruthy()
  const url = request!.url
  expect([...url.searchParams.keys()].sort()).toEqual([
    'end_line',
    'path',
    'snapshot_id',
    'start_line',
  ])
  expect(url.searchParams.get('path')).toBe(filePath)
  expect(url.searchParams.get('snapshot_id')).toBe(snapshot)
  expect(url.searchParams.get('start_line')).toBe(String(start))
  expect(url.searchParams.get('end_line')).toBe(String(end))
  expect(request!.raw).toContain(`path=${encodeURIComponent(filePath)}`)
}

async function openFileAt(
  page: Page,
  server: Server,
  snapshot: string,
  pathName: string,
  line0: number,
) {
  await page.goto(
    `${server.url}/?path=${encodeURIComponent(pathName)}&line=${line0 + 1}&snapshot_id=${encodeURIComponent(snapshot)}`,
  )
  await expect(page.locator('#filebar')).toContainText(pathName.split('/').pop()!)
  await expect(page.locator('.xref-symbol').first()).toBeVisible()
}

async function clickSymbol(page: Page, text: string) {
  const symbol = page.locator('.xref-symbol').filter({ hasText: text }).first()
  await symbol.scrollIntoViewIfNeeded()
  await symbol.click()
}

async function assertDefinitionPreviewButton(
  page: Page,
  loc: TargetLocation,
  symbolId: number,
  role: string,
  selector = '.xref-location-preview-open',
) {
  const matching = page.locator(
    `${selector}[data-symbol-id="${symbolId}"][data-location-path="${loc.path}"][data-location-start-line="${loc.start_line}"][data-location-start-character="${loc.start_character}"][data-location-end-line="${loc.end_line}"][data-location-end-character="${loc.end_character}"][data-location-role="${role}"]`,
  )
  await expect(matching).toHaveCount(1)
  await expect(matching).toBeVisible()
}

async function assertRenderedDefinitionPreview(
  page: Page,
  oracle: FileWindowResponse,
  loc: TargetLocation,
  symbolId: number,
  role: string,
) {
  const panel = page.locator('.xref-location-preview-panel')
  await expect(panel).toHaveCount(1)
  await expect(panel).toBeVisible()
  await expect(panel).toHaveClass(/xref-source-preview-panel/)
  await expect(panel).toHaveAttribute('data-preview-kind', 'definition')
  await expect(panel).toHaveAttribute('data-snapshot-id', oracle.snapshot_id)
  await expect(panel).toHaveAttribute('data-path', oracle.path)
  await expect(panel).toHaveAttribute('data-symbol-id', String(symbolId))
  await expect(panel).toHaveAttribute('data-location-role', role)
  await expect(panel).toHaveAttribute(
    'data-location-start-line',
    String(loc.start_line),
  )
  await expect(panel).toHaveAttribute(
    'data-location-start-character',
    String(loc.start_character),
  )
  await expect(panel).toHaveAttribute(
    'data-location-end-line',
    String(loc.end_line),
  )
  await expect(panel).toHaveAttribute(
    'data-location-end-character',
    String(loc.end_character),
  )
  const meta = panel.locator('.xref-location-preview-meta')
  await expect(meta).toContainText(oracle.snapshot_id)
  await expect(meta).toContainText(oracle.path)
  await expect(meta).toContainText(
    `${role} start line ${loc.start_line + 1} · symbol ${symbolId}`,
  )
  const rows = panel.locator('.xref-location-preview-line')
  await expect(rows).toHaveCount(oracle.lines.length)
  for (let i = 0; i < oracle.lines.length; i += 1) {
    const row = rows.nth(i)
    await expect(row.locator('.xref-location-preview-line-no')).toHaveText(
      String(oracle.start_line + i + 1),
    )
    expect(
      await row.locator('.xref-location-preview-line-text').evaluate(
        (el) => el.textContent ?? '',
      ),
    ).toBe(oracle.lines[i])
  }
  const startRow = panel.locator('.xref-location-preview-start')
  if (
    loc.start_line >= oracle.start_line &&
    loc.start_line < oracle.start_line + oracle.lines.length
  ) {
    await expect(startRow).toHaveCount(1)
    await expect(startRow).toHaveAttribute(
      'data-line-number',
      String(loc.start_line + 1),
    )
    await expect(startRow).toContainText(`${role} start`)
  }
  await expect(panel.locator('.xref-location-preview-error')).toHaveCount(0)
  await expect(panel.locator('img')).toHaveCount(0)
  return panel
}

let binary = ''
let fixtureRoot = ''
let repo = ''
let indexA = ''
let indexB = ''
let genA = ''
let genB = ''
let commitA = ''
let commitB = ''
let serverA: Server | undefined
let serverB: Server | undefined

test.describe.configure({ mode: 'serial' })

test.beforeAll(async () => {
  binary = binaryPath()
  const staticDir = path.join(repoRoot(), 'web', 'dist')
  if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
    throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
  }
  const fixture = makeFixture(binary)
  fixtureRoot = fixture.root
  repo = fixture.repo
  indexA = fixture.indexA
  indexB = fixture.indexB
  genA = fixture.genA
  genB = fixture.genB
  commitA = fixture.commitA
  commitB = fixture.commitB
  serverA = await startServer(binary, indexA, repo, genA, staticDir)
  serverB = await startServer(binary, indexB, repo, genB, staticDir)
})

test.afterAll(async () => {
  await stopServer(serverA)
  await stopServer(serverB)
  if (fixtureRoot) {
    fs.rmSync(fixtureRoot, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 })
  }
})

test('real-server fixed-pin definition preview matches HTTP oracle and Git blob across roles, A/B, first/last/CRLF, long lines and refs paging', async ({
  page,
}) => {
  const previews = previewRequestLog(page)
  const xrefA = await directXrefAt(serverA!, genA, 'src/defs.c', 1, 5)
  const targetA = primaryTarget(xrefA)
  expect(targetA.definition?.role).toBe('definition')
  expect(targetA.definition?.path).toBe('src/defs.c')
  const declarationA = targetA.locations.find(
    (loc) => loc.path === 'src/defs.h' && loc.role === 'declaration',
  )
  expect(declarationA).toBeTruthy()

  await openFileAt(page, serverA!, genA, 'src/defs.c', 1)
  await clickSymbol(page, 'target_fn')
  await expect(page.locator('#xref')).toContainText('RESOLVED · definition')
  await expect(page.locator('.xref-ref-row')).toHaveCount(200)
  await expect(page.locator('.xref-refs-more')).toBeVisible()
  previews.length = 0
  const refsA = await fetch(
    `${serverA!.url}/api/v1/refs?symbol_id=${targetA.symbol_id}&limit=500&offset=0&snapshot_id=${encodeURIComponent(genA)}`,
  ).then((r) => r.json() as Promise<{ references: Array<{ path: string; start_line: number }>; complete: boolean }>)
  expect(refsA.complete).toBe(true)
  expect(refsA.references).toHaveLength(205)
  const currentPreview = page.locator(
    '.xref-loc-row .xref-location-preview-open',
  )
  await assertDefinitionPreviewButton(
    page,
    targetA.definition!,
    targetA.symbol_id,
    'definition',
    '.xref-loc-row .xref-location-preview-open',
  )
  await expect(
    page.locator(
      `.xref-location-preview-open[data-location-path="src/defs.h"][data-location-start-line="0"][data-location-role="declaration"]`,
    ),
  ).toHaveCount(1)
  previews.length = 0
  await page.waitForTimeout(150)
  expect(previews).toHaveLength(0)

  const urlBefore = page.url()
  const historyBefore = await page.evaluate(() => history.length)
  const filebarBefore = (await page.locator('#filebar').textContent()) ?? ''
  const editorBefore = (await page.locator('.cm-content').textContent()) ?? ''
  const refPathsBefore = await page.locator('.xref-ref-loc').allTextContents()
  expect(editorBefore).toContain('GEN A defs')

  const assertUntouched = async () => {
    expect(page.url()).toBe(urlBefore)
    expect(await page.evaluate(() => history.length)).toBe(historyBefore)
    expect(await page.locator('#filebar').textContent()).toBe(filebarBefore)
    expect(await page.locator('.cm-content').textContent()).toBe(editorBefore)
    expect(await page.locator('.xref-ref-loc').allTextContents()).toEqual(
      refPathsBefore,
    )
  }

  // Current definition location: exact [0,3) window, raw HTTP + Git blob A,
  // role/range identity, marker and real line numbers.
  await currentPreview.focus()
  await page.keyboard.press('Enter')
  const oracleDefsA = await directWindowOracle(
    serverA!,
    genA,
    commitA,
    repo,
    'src/defs.c',
    1,
  )
  expect(oracleDefsA.lines).toHaveLength(3)
  expect(oracleDefsA.lines.join('\n')).toContain('GEN A defs')
  expect(oracleDefsA.lines.join('\n')).not.toContain('GEN B')
  expect(oracleDefsA.lines.join('\n')).not.toContain('DIRTY LIVE')
  await expect.poll(() => previews.length).toBe(1)
  assertSinglePreviewRequest(previews[0], genA, 'src/defs.c', 0, 4)
  await assertRenderedDefinitionPreview(
    page,
    oracleDefsA,
    targetA.definition!,
    targetA.symbol_id,
    'definition',
  )
  await expect(page.locator('.xref-location-preview-meta')).toContainText(
    'displayed lines 1–3',
  )
  await assertUntouched()

  // Other concrete location (header declaration): role stays declaration, not
  // definition, and still uses the pinned A blob.
  const declarationPreview = page.locator(
    '.xref-location-preview-open[data-location-path="src/defs.h"]',
  )
  await declarationPreview.click()
  const oracleDeclA = await directWindowOracle(
    serverA!,
    genA,
    commitA,
    repo,
    'src/defs.h',
    0,
  )
  await expect.poll(() => previews.length).toBe(2)
  assertSinglePreviewRequest(previews[1], genA, 'src/defs.h', 0, 3)
  const declPanel = await assertRenderedDefinitionPreview(
    page,
    oracleDeclA,
    declarationA!,
    targetA.symbol_id,
    'declaration',
  )
  await expect(declPanel.locator('.xref-location-preview-start')).toContainText(
    'declaration start',
  )
  await expect(declPanel).not.toContainText('definition start')
  await assertUntouched()

  // Reopening and closing while focus moved elsewhere must not steal focus.
  await page.locator('.xref-location-preview-close').click()
  await expect(declarationPreview).toBeFocused()
  await currentPreview.click()
  await expect(page.locator('.xref-location-preview-panel')).toHaveCount(1)
  await page.locator('#search').focus()
  await page
    .locator('.xref-location-preview-close')
    .evaluate((el: HTMLButtonElement) => el.click())
  await expect(page.locator('.xref-location-preview-panel')).toHaveCount(0)
  await expect(page.locator('#search')).toBeFocused()

  // Loading the next reference page closes the preview without reordering or
  // losing the already loaded rows (existing #130/#129 behavior preserved).
  await currentPreview.click()
  await expect(page.locator('.xref-location-preview-panel')).toHaveCount(1)
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-ref-row')).toHaveCount(205)
  await expect(page.locator('.xref-location-preview-panel')).toHaveCount(0)
  const refOrder = await page
    .locator('.xref-ref-row .xref-ref .xref-ref-loc')
    .allTextContents()
  expect(
    refOrder.map((text) => text.split(':')[0]),
  ).toEqual(refsA.references.map((ref) => ref.path))
  await page.waitForTimeout(120)
  expect(previews).toHaveLength(4)
  expect(page.url()).toBe(urlBefore)
  expect(await page.evaluate(() => history.length)).toBe(historyBefore)
  expect(await page.locator('#filebar').textContent()).toBe(filebarBefore)
  expect(await page.locator('.cm-content').textContent()).toBe(editorBefore)

  // Generation B on server B: same symbol name/path, different fixed pin and
  // Git blob; never shows A or dirty live content.
  const xrefB = await directXrefAt(serverB!, genB, 'src/defs.c', 1, 5)
  expect(xrefB.snapshot_id).toBe(genB)
  const targetB = primaryTarget(xrefB)
  await openFileAt(page, serverB!, genB, 'src/defs.c', 1)
  await clickSymbol(page, 'target_fn')
  await expect(page.locator('#xref')).toContainText('RESOLVED · definition')
  previews.length = 0
  await page.locator('.xref-loc-row .xref-location-preview-open').click()
  const oracleDefsB = await directWindowOracle(
    serverB!,
    genB,
    commitB,
    repo,
    'src/defs.c',
    1,
  )
  expect(oracleDefsB.lines.join('\n')).toContain('GEN B defs')
  expect(oracleDefsB.lines.join('\n')).not.toContain('GEN A')
  await expect.poll(() => previews.length).toBe(1)
  assertSinglePreviewRequest(previews[0], genB, 'src/defs.c', 0, 4)
  await assertRenderedDefinitionPreview(
    page,
    oracleDefsB,
    targetB.definition!,
    targetB.symbol_id,
    'definition',
  )
  await expect(page.locator('.xref-location-preview-panel')).not.toContainText(
    'DIRTY LIVE',
  )

  // Same-name symbols in different files keep their own concrete locations.
  for (const [filePath, line0, needle] of [
    ['src/same_a.c', 0, 'same_name'],
    ['src/same_b.c', 0, 'same_name'],
  ] as const) {
    const direct = await directXrefAt(serverA!, genA, filePath, line0, 4)
    const target = primaryTarget(direct)
    await openFileAt(page, serverA!, genA, filePath, line0)
    await clickSymbol(page, needle)
    await expect(page.locator('#xref')).toContainText('RESOLVED · definition')
    await expect(page.locator('.xref-loc-row .xref-loc')).toContainText(filePath)
    previews.length = 0
    await page.locator('.xref-loc-row .xref-location-preview-open').click()
    const oracle = await directWindowOracle(
      serverA!,
      genA,
      commitA,
      repo,
      filePath,
      line0,
    )
    await expect.poll(() => previews.length).toBe(1)
    assertSinglePreviewRequest(previews[0], genA, filePath, 0, 3)
    await assertRenderedDefinitionPreview(
      page,
      oracle,
      target.definition!,
      target.symbol_id,
      'definition',
    )
  }

  // First line + EOF clamp on first.c.
  const firstTarget = primaryTarget(
    await directXrefAt(serverA!, genA, 'src/first.c', 0, 4),
  )
  await openFileAt(page, serverA!, genA, 'src/first.c', 0)
  await clickSymbol(page, 'first_fn')
  previews.length = 0
  await page.locator('.xref-loc-row .xref-location-preview-open').click()
  const oracleFirst = await directWindowOracle(
    serverA!,
    genA,
    commitA,
    repo,
    'src/first.c',
    0,
  )
  expect(oracleFirst.start_line).toBe(0)
  expect(oracleFirst.end_line).toBe(2)
  expect(oracleFirst.lines).toHaveLength(2)
  await expect.poll(() => previews.length).toBe(1)
  assertSinglePreviewRequest(previews[0], genA, 'src/first.c', 0, 3)
  await assertRenderedDefinitionPreview(
    page,
    oracleFirst,
    firstTarget.definition!,
    firstTarget.symbol_id,
    'definition',
  )

  // Last line of a no-trailing-newline file: requested end=5 clamps at EOF.
  const lastTarget = primaryTarget(
    await directXrefAt(serverA!, genA, 'src/last.c', 2, 4),
  )
  await openFileAt(page, serverA!, genA, 'src/last.c', 2)
  await clickSymbol(page, 'last_fn')
  previews.length = 0
  await page.locator('.xref-loc-row .xref-location-preview-open').click()
  const oracleLast = await directWindowOracle(
    serverA!,
    genA,
    commitA,
    repo,
    'src/last.c',
    2,
  )
  expect(oracleLast.lines).toHaveLength(3)
  await expect.poll(() => previews.length).toBe(1)
  assertSinglePreviewRequest(previews[0], genA, 'src/last.c', 0, 5)
  await assertRenderedDefinitionPreview(
    page,
    oracleLast,
    lastTarget.definition!,
    lastTarget.symbol_id,
    'definition',
  )
  await expect(page.locator('.xref-location-preview-line').last()).toHaveClass(
    /xref-location-preview-start/,
  )

  // Weird path with spaces/CJK/literal +%, CRLF raw text, tabs and HTML-like
  // text: path and pin encoded once, exact Git blob bytes.
  const crlfTarget = primaryTarget(
    await directXrefAt(serverA!, genA, weirdPath, 2, 4),
  )
  await openFileAt(page, serverA!, genA, weirdPath, 2)
  await clickSymbol(page, 'crlf_fn')
  previews.length = 0
  await page.locator('.xref-loc-row .xref-location-preview-open').click()
  const oracleCrlf = await directWindowOracle(
    serverA!,
    genA,
    commitA,
    repo,
    weirdPath,
    2,
  )
  expect(oracleCrlf.lines).toHaveLength(5)
  expect(oracleCrlf.lines.every((line) => line.endsWith('\r'))).toBe(true)
  expect(oracleCrlf.lines.join('\n')).toContain('中文 😀')
  expect(oracleCrlf.lines.join('\n')).not.toContain('GEN B')
  await expect.poll(() => previews.length).toBe(1)
  assertSinglePreviewRequest(previews[0], genA, weirdPath, 0, 5)
  expect(previews[0].raw).toContain(
    'path=src%2F%E4%B8%AD%E6%96%87%20%E7%A9%BA%E6%A0%BC%2B%25%E5%AD%97%E9%9D%A2.c',
  )
  const crlfPanel = await assertRenderedDefinitionPreview(
    page,
    oracleCrlf,
    crlfTarget.definition!,
    crlfTarget.symbol_id,
    'definition',
  )
  await expect(crlfPanel).toContainText('<img src=x> & tab')
  await expect(crlfPanel.locator('img')).toHaveCount(0)

  // Long lines before / on / after the target line with the shared 8 KiB
  // display budget, partial and omitted markers and real displayed ranges.
  const longCases = [
    {
      filePath: 'src/long_before.c',
      line0: 2,
      symbol: 'long_before_fn',
      needle: 'after line 4',
      notText: 'after line 5',
      displayed: 'displayed lines 1–4',
    },
    {
      filePath: 'src/long_self.c',
      line0: 1,
      symbol: 'long_self_fn',
      needle: 'int long_self_fn',
      notText: 'SELF_A_END',
      displayed: 'displayed lines 2',
    },
    {
      filePath: 'src/long_after.c',
      line0: 0,
      symbol: 'long_after_fn',
      needle: 'GEN A after',
      notText: 'AFTER_A_END',
      displayed: 'displayed lines 1–2',
    },
  ] as const
  for (const item of longCases) {
    const direct = await directXrefAt(
      serverA!,
      genA,
      item.filePath,
      item.line0,
      4,
    )
    const target = primaryTarget(direct)
    await openFileAt(page, serverA!, genA, item.filePath, item.line0)
    await clickSymbol(page, item.symbol)
    previews.length = 0
    await page.locator('.xref-loc-row .xref-location-preview-open').click()
    const oracle = await directWindowOracle(
      serverA!,
      genA,
      commitA,
      repo,
      item.filePath,
      item.line0,
    )
    await expect.poll(() => previews.length).toBe(1)
    assertSinglePreviewRequest(
      previews[0],
      genA,
      item.filePath,
      Math.max(0, item.line0 - 2),
      item.line0 + 3,
    )
    const panel = page.locator('.xref-location-preview-panel')
    await expect(panel).toBeVisible()
    await expect(panel).toHaveAttribute('data-symbol-id', String(target.symbol_id))
    await expect(panel).toHaveAttribute('data-location-role', 'definition')
    await expect(panel.locator('.xref-location-preview-truncated')).toContainText(
      '8192',
    )
    await expect(panel.locator('.xref-location-preview-truncated')).toContainText(
      'not full text',
    )
    await expect(panel.locator('.xref-location-preview-truncated')).toContainText(
      'not a network response byte limit',
    )
    await expect(panel.locator('.xref-location-preview-line-partial')).not.toHaveCount(
      0,
    )
    await expect(panel.locator('.xref-location-preview-omitted')).toBeVisible()
    await expect(panel.locator('.xref-location-preview-meta')).toContainText(
      item.displayed,
    )
    await expect(panel.locator('.xref-location-preview-start')).toHaveCount(1)
    await expect(panel.locator('.xref-location-preview-start')).toContainText(
      'definition start',
    )
    await expect(panel).toContainText(item.needle)
    await expect(panel).not.toContainText(item.notText)
    const displayed = await panel
      .locator('.xref-location-preview-line-text')
      .evaluateAll((els) => els.map((el) => el.textContent ?? ''))
    expect(
      Buffer.byteLength(displayed.join('\n'), 'utf8'),
    ).toBeLessThanOrEqual(8 * 1024)
    expect(displayed.join('\n')).not.toContain('\uFFFD')
    // Every displayed text line is a prefix (or full line) of the real Git
    // blob line at its real line number.
    const blobLines = gitBlob(repo, commitA, item.filePath).split('\n')
    const rowNumbers = await panel
      .locator('.xref-location-preview-line-no')
      .allTextContents()
    for (let i = 0; i < displayed.length; i += 1) {
      const source = blobLines[Number(rowNumbers[i]) - 1]
      expect(source.startsWith(displayed[i])).toBe(true)
      void oracle
    }
  }
})

test('real-server explicit multi-definition choices, declaration-only roles and external no-preview', async ({
  page,
}) => {
  const previews = previewRequestLog(page)
  const multiDirectA = await directXrefAt(serverA!, genA, 'src/multi_a.c', 0, 4)
  const multiTargetA = primaryTarget(multiDirectA)
  expect(multiTargetA.definition).toBeNull()
  expect(multiTargetA.definitions).toHaveLength(2)
  expect(multiTargetA.definitions.map((loc) => loc.path)).toEqual([
    'src/multi_a.c',
    'src/multi_b.c',
  ])
  expect(multiTargetA.definitions.every((loc) => loc.role === 'definition')).toBe(
    true,
  )
  await openFileAt(page, serverA!, genA, 'src/multi_a.c', 0)
  await page.locator('.xref-symbol').first().click()
  await expect(page.locator('#xref')).toContainText('choose a definition')
  await expect(page.locator('.xref-target')).toHaveCount(2)
  await expect(page.locator('.xref-location-preview-open')).toHaveCount(2)
  expect(page.url()).toContain('src%2Fmulti_a.c')
  previews.length = 0
  await page.waitForTimeout(150)
  expect(previews).toHaveLength(0)
  for (const loc of multiTargetA.definitions) {
    const button = page.locator(
      `.xref-location-preview-open[data-location-path="${loc.path}"]`,
    )
    await expect(button).toHaveCount(1)
    await expect(button).toHaveAttribute(
      'data-symbol-id',
      String(multiTargetA.symbol_id),
    )
    await expect(button).toHaveAttribute(
      'data-location-start-line',
      String(loc.start_line),
    )
    await expect(button).toHaveAttribute(
      'data-location-start-character',
      String(loc.start_character),
    )
    await expect(button).toHaveAttribute(
      'data-location-end-line',
      String(loc.end_line),
    )
    await expect(button).toHaveAttribute(
      'data-location-end-character',
      String(loc.end_character),
    )
    await expect(button).toHaveAttribute('data-location-role', 'definition')
  }
  // Explicit candidate B preview; no implicit selection/navigation occurred.
  const defB = multiTargetA.definitions.find((loc) => loc.path === 'src/multi_b.c')!
  await page
    .locator('.xref-location-preview-open[data-location-path="src/multi_b.c"]')
    .click()
  const oracleMultiB = await directWindowOracle(
    serverA!,
    genA,
    commitA,
    repo,
    'src/multi_b.c',
    0,
  )
  expect(oracleMultiB.lines.join('\n')).toContain('GEN A multi_b')
  expect(oracleMultiB.lines.join('\n')).not.toContain('GEN B')
  await expect.poll(() => previews.length).toBe(1)
  assertSinglePreviewRequest(previews[0], genA, 'src/multi_b.c', 0, 3)
  await assertRenderedDefinitionPreview(
    page,
    oracleMultiB,
    defB,
    multiTargetA.symbol_id,
    'definition',
  )
  await page.locator('.xref-location-preview-close').click()
  // Original explicit definition choice still navigates.
  await page.locator('#xref .xref-target').first().click()
  await expect(page.locator('#xref')).toContainText('RESOLVED · definition')
  await expect(page.locator('#xref')).toContainText('All locations')
  const defA = multiTargetA.definitions.find((loc) => loc.path === 'src/multi_a.c')!
  await expect(page.locator('.xref-loc-row .xref-loc')).toContainText(
    'src/multi_a.c',
  )
  await assertDefinitionPreviewButton(
    page,
    defA,
    multiTargetA.symbol_id,
    'definition',
    '.xref-loc-row .xref-location-preview-open',
  )

  // Generation B multi definitions still present with distinct pin/content.
  const multiDirectB = await directXrefAt(serverB!, genB, 'src/multi_a.c', 0, 4)
  expect(multiDirectB.snapshot_id).toBe(genB)
  const multiTargetB = primaryTarget(multiDirectB)
  expect(multiTargetB.definitions).toHaveLength(2)
  await openFileAt(page, serverB!, genB, 'src/multi_a.c', 0)
  await page.locator('.xref-symbol').first().click()
  await expect(page.locator('#xref')).toContainText('choose a definition')
  previews.length = 0
  const defBB = multiTargetB.definitions.find((loc) => loc.path === 'src/multi_b.c')!
  await page
    .locator('.xref-location-preview-open[data-location-path="src/multi_b.c"]')
    .click()
  const oracleMultiBGenB = await directWindowOracle(
    serverB!,
    genB,
    commitB,
    repo,
    'src/multi_b.c',
    0,
  )
  expect(oracleMultiBGenB.lines.join('\n')).toContain('GEN B multi_b')
  await expect.poll(() => previews.length).toBe(1)
  assertSinglePreviewRequest(previews[0], genB, 'src/multi_b.c', 0, 3)
  await assertRenderedDefinitionPreview(
    page,
    oracleMultiBGenB,
    defBB,
    multiTargetB.symbol_id,
    'definition',
  )
  await expect(page.locator('.xref-location-preview-panel')).not.toContainText(
    'DIRTY LIVE',
  )

  // Declaration-only target stays role=declaration and never claims definition.
  const declDirect = await directXrefAt(serverA!, genA, 'src/decl_only.h', 0, 4)
  const declTarget = primaryTarget(declDirect)
  expect(declTarget.definition).toBeNull()
  expect(declTarget.definitions).toEqual([])
  expect(declTarget.role).toBe('declaration')
  expect(declTarget.location?.path).toBe('src/decl_only.h')
  expect(declTarget.locations[0]?.role).toBe('declaration')
  await openFileAt(page, serverA!, genA, 'src/decl_only.h', 0)
  await page.locator('.xref-symbol').first().click()
  await expect(page.locator('#xref')).toContainText(
    'No definition in this snapshot; declaration available:',
  )
  await expect(page.locator('.xref-location-preview-open')).toHaveCount(1)
  await expect(page.locator('.xref-location-preview-open')).toHaveAttribute(
    'data-location-role',
    'declaration',
  )
  previews.length = 0
  await page.locator('.xref-location-preview-open').click()
  const oracleDecl = await directWindowOracle(
    serverA!,
    genA,
    commitA,
    repo,
    'src/decl_only.h',
    0,
  )
  await expect.poll(() => previews.length).toBe(1)
  assertSinglePreviewRequest(previews[0], genA, 'src/decl_only.h', 0, 3)
  const declPanel = await assertRenderedDefinitionPreview(
    page,
    oracleDecl,
    declTarget.location!,
    declTarget.symbol_id,
    'declaration',
  )
  await expect(declPanel).not.toContainText('definition start')
  await page.locator('.xref-location-preview-close').click()
  // Original location button still navigates to the declaration location head.
  await page.locator('.xref-loc-row .xref-loc').click()
  await expect(page.locator('#xref')).toContainText('RESOLVED · declaration')

  // Real SCIP external reference has no readable location and emits no preview.
  await openFileAt(page, serverA!, genA, 'src/ext_use.c', 0)
  await page.locator('.xref-symbol').first().click()
  await expect(page.locator('#xref')).toContainText('external')
  await expect(page.locator('.xref-location-preview-open')).toHaveCount(0)
  previews.length = 0
  await page.waitForTimeout(150)
  expect(previews).toHaveLength(0)
})

test('real-server definition preview errors and delayed real HTTP responses keep ownership and focus', async ({
  page,
}) => {
  const previews = previewRequestLog(page)
  const xrefA = await directXrefAt(serverA!, genA, 'src/defs.c', 1, 5)
  const targetDefs = primaryTarget(xrefA)
  const declarationA = targetDefs.locations.find(
    (loc) => loc.path === 'src/defs.h' && loc.role === 'declaration',
  )!
  const errorDirect = await directXrefAt(serverA!, genA, 'src/errors.c', 3, 4)
  const errorTarget = primaryTarget(errorDirect)

  // Error responses are driven through the browser, mixing real server
  // requests (wrong pin, wrong path, 404, retry) with explicit 400/500 status.
  type RouteMode =
    | { kind: 'wrong-pin' }
    | { kind: 'wrong-path' }
    | { kind: 'not-found' }
    | { kind: 'bad-request' }
    | { kind: 'server-error' }
    | { kind: 'out-of-range' }
    | { kind: 'pass' }
  let routeMode: RouteMode = { kind: 'pass' }
  let serverErrorCount = 0
  await page.route('**/api/v1/file?**', async (route) => {
    const url = new URL(route.request().url())
    const pathName = url.searchParams.get('path') ?? ''
    if (pathName !== 'src/errors.c') {
      await route.continue()
      return
    }
    if (routeMode.kind === 'pass') {
      await route.continue()
      return
    }
    if (routeMode.kind === 'wrong-pin') {
      const real = await fetch(
        `${serverA!.url}/api/v1/file?path=${encodeURIComponent('src/errors.c')}&start_line=1&end_line=6&snapshot_id=${encodeURIComponent(genB)}`,
      )
      expect(real.status).toBe(409)
      const body = await real.text()
      await route.fulfill({ status: real.status, contentType: 'application/json', body })
      return
    }
    if (routeMode.kind === 'wrong-path') {
      const real = await fetch(
        `${serverA!.url}/api/v1/file?path=${encodeURIComponent('src/defs.c')}&start_line=1&end_line=6&snapshot_id=${encodeURIComponent(genA)}`,
      )
      expect(real.status).toBe(200)
      await route.fulfill({ status: 200, json: await real.json() })
      return
    }
    if (routeMode.kind === 'not-found') {
      const real = await fetch(
        `${serverA!.url}/api/v1/file?path=${encodeURIComponent('src/missing.c')}&start_line=1&end_line=6&snapshot_id=${encodeURIComponent(genA)}`,
      )
      expect(real.status).toBe(404)
      await route.fulfill({ status: 404, json: await real.json() })
      return
    }
    if (routeMode.kind === 'bad-request') {
      await route.fulfill({
        status: 400,
        json: { error: 'invalid line range: start=10, total=2', code: 'bad_request' },
      })
      return
    }
    if (routeMode.kind === 'server-error') {
      serverErrorCount += 1
      await route.fulfill({
        status: 500,
        json: { error: 'preview backend down', code: 'internal' },
      })
      return
    }
    if (routeMode.kind === 'out-of-range') {
      const oracle = await directWindowOracle(
        serverA!,
        genA,
        commitA,
        repo,
        'src/errors.c',
        3,
      )
      await route.fulfill({
        status: 200,
        json: {
          ...oracle,
          end_line: oracle.start_line + 1,
          lines: [oracle.lines[0]],
        },
      })
      return
    }
    await route.continue()
  })

  await openFileAt(page, serverA!, genA, 'src/errors.c', 3)
  await clickSymbol(page, 'error_fn')
  await expect(page.locator('#xref')).toContainText('RESOLVED · definition')
  const currentPreview = page.locator(
    '.xref-loc-row .xref-location-preview-open',
  )
  await expect(currentPreview).toHaveCount(1)
  previews.length = 0
  await page.waitForTimeout(120)
  expect(previews).toHaveLength(0)
  const error = page.locator('.xref-location-preview-error')

  // Real 409 response from another pin: explicit mismatch, no fallback, retry
  // uses the same captured pin/path/range and recovers from the real server.
  routeMode = { kind: 'wrong-pin' }
  await currentPreview.click()
  await expect(error).toHaveClass(/xref-location-preview-snapshot-mismatch/)
  await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
  await expect(error).toHaveAttribute('data-http-status', '409')
  await expect(error).toContainText('No fallback to the current snapshot was performed')
  await expect(error).toContainText(genA)
  await expect(page.locator('.xref-location-preview-line')).toHaveCount(0)
  routeMode = { kind: 'pass' }
  await page.locator('.xref-location-preview-retry').click()
  const oracleErrors = await directWindowOracle(
    serverA!,
    genA,
    commitA,
    repo,
    'src/errors.c',
    3,
  )
  await expect.poll(() => previews.length).toBe(2)
  expect(previews[0].url.toString()).toBe(previews[1].url.toString())
  assertSinglePreviewRequest(previews[1], genA, 'src/errors.c', 1, 6)
  await assertRenderedDefinitionPreview(
    page,
    oracleErrors,
    errorTarget.definition!,
    errorTarget.symbol_id,
    'definition',
  )

  // 200 with a different real path: explicit path mismatch, no line rows.
  routeMode = { kind: 'wrong-path' }
  await currentPreview.click()
  await expect(error).toBeVisible()
  await expect(error).toHaveAttribute('data-error-code', 'request_failed')
  await expect(error).toContainText('does not match requested path')
  await expect(page.locator('.xref-location-preview-line')).toHaveCount(0)
  routeMode = { kind: 'pass' }
  await page.locator('.xref-location-preview-retry').click()
  await expect(page.locator('.xref-location-preview-line')).toHaveCount(5)
  await page.locator('.xref-location-preview-close').click()

  // Real 404 file-not-found: explicit error, not empty success.
  routeMode = { kind: 'not-found' }
  await currentPreview.click()
  await expect(error).toHaveClass(/xref-location-preview-not-found/)
  await expect(error).toHaveAttribute('data-error-code', 'not_found')
  await expect(error).toHaveAttribute('data-http-status', '404')
  await expect(page.locator('.xref-location-preview-line')).toHaveCount(0)
  routeMode = { kind: 'pass' }
  await page.locator('.xref-location-preview-retry').click()
  await expect(page.locator('.xref-location-preview-line')).toHaveCount(5)
  await page.locator('.xref-location-preview-close').click()

  // 400 unavailable/out-of-range response.
  routeMode = { kind: 'bad-request' }
  await currentPreview.click()
  await expect(error).toHaveClass(/xref-location-preview-unavailable/)
  await expect(error).toHaveAttribute('data-error-code', 'bad_request')
  await expect(error).toHaveAttribute('data-http-status', '400')
  await expect(page.locator('.xref-location-preview-line')).toHaveCount(0)
  routeMode = { kind: 'pass' }
  await page.locator('.xref-location-preview-close').click()

  // 500 transient error recovers only on explicit retry with the same request.
  routeMode = { kind: 'server-error' }
  await currentPreview.click()
  await expect(error).toHaveAttribute('data-error-code', 'internal')
  await expect(error).toHaveAttribute('data-http-status', '500')
  await expect(page.locator('.xref-location-preview-line')).toHaveCount(0)
  expect(serverErrorCount).toBe(1)
  routeMode = { kind: 'pass' }
  const beforeRetry = previews.length
  await page.locator('.xref-location-preview-retry').click()
  await expect(page.locator('.xref-location-preview-line')).toHaveCount(5)
  await expect.poll(() => previews.length).toBe(beforeRetry + 1)
  expect(previews[beforeRetry - 1].url.toString()).toBe(
    previews[beforeRetry].url.toString(),
  )
  await page.locator('.xref-location-preview-close').click()

  // 200 window missing the target start line is an explicit out-of-range error.
  routeMode = { kind: 'out-of-range' }
  await currentPreview.click()
  await expect(error).toHaveClass(/xref-location-preview-out-of-range/)
  await expect(error).toHaveAttribute('data-error-code', 'out_of_range')
  await expect(error).toContainText('Definition start line 4')
  await expect(page.locator('.xref-location-preview-line')).toHaveCount(0)
  routeMode = { kind: 'pass' }
  await page.locator('.xref-location-preview-close').click()
  await page.unroute('**/api/v1/file?**')

  // Delayed real HTTP 200: real request completes first, delivery is held.
  const gates = new Map<string, ReturnType<typeof makeGate>>()
  const gateKey = (pathName: string, start: number, end: number) =>
    `${pathName}\n${start}\n${end}`
  await page.route('**/api/v1/file?**', async (route) => {
    const url = new URL(route.request().url())
    const pathName = url.searchParams.get('path') ?? ''
    const start = Number(url.searchParams.get('start_line'))
    const end = Number(url.searchParams.get('end_line'))
    const gate = gates.get(gateKey(pathName, start, end))
    if (!gate) {
      await route.continue()
      return
    }
    gates.delete(gateKey(pathName, start, end))
    const response = await route.fetch()
    gate.markStarted()
    await gate.promise
    await route.fulfill({ response })
  })

  // Open the target_fn location head with both concrete locations and refs.
  await openFileAt(page, serverA!, genA, 'src/defs.c', 1)
  await clickSymbol(page, 'target_fn')
  await expect(page.locator('#xref')).toContainText('RESOLVED · definition')
  await expect(page.locator('.xref-ref-row').first()).toBeVisible()
  previews.length = 0
  const definitionPreview = page.locator(
    '.xref-loc-row .xref-location-preview-open',
  )
  const declarationPreview = page.locator(
    '.xref-location-preview-open[data-location-path="src/defs.h"]',
  )
  // Ensure references remain in order through preview and Load more.
  const refFirstBefore = await page.locator('.xref-ref-loc').allTextContents()
  const panel = page.locator('.xref-location-preview-panel')

  // Pending definition -> other concrete location wins; late defs dropped.
  const gateDef = makeGate()
  gates.set(gateKey('src/defs.c', 0, 4), gateDef)
  await definitionPreview.click()
  await gateDef.started
  await expect(page.locator('.xref-location-preview-loading')).toBeVisible()
  await declarationPreview.click()
  await expect(panel).toContainText('src/defs.h')
  gateDef.release()
  await page.waitForTimeout(180)
  await expect(panel).toHaveCount(1)
  await expect(panel).toContainText('src/defs.h')
  await expect(panel).not.toContainText('target_fn(int x) { return x + 4; }')

  // Pending other location -> reference preview wins; late declaration dropped.
  const refsFirstPath = (
    await page.locator('.xref-ref-row .xref-ref .xref-ref-loc').first().textContent()
  )!
  const refPath = refsFirstPath.split(':')[0]
  const refLine0 = Number(refsFirstPath.split(':')[1]) - 1
  const refWindowStart = Math.max(0, refLine0 - 2)
  const refWindowEnd = refLine0 + 3
  const gateDecl = makeGate()
  gates.set(gateKey('src/defs.h', 0, 3), gateDecl)
  await declarationPreview.click()
  await gateDecl.started
  await page.locator('.xref-ref-preview-open').first().click()
  const refOracle = await directWindowOracle(
    serverA!,
    genA,
    commitA,
    repo,
    refPath,
    refLine0,
  )
  await expect(page.locator('.xref-ref-preview-panel')).toContainText(refPath)
  gateDecl.release()
  await page.waitForTimeout(180)
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(1)
  await expect(page.locator('.xref-ref-preview-panel')).toContainText(refOracle.lines[0])
  await expect(panel).toHaveCount(0)
  await page.locator('.xref-ref-preview-close').click()

  // Pending reference -> definition wins; late reference cannot revive.
  const gateRef = makeGate()
  gates.set(gateKey(refPath, refWindowStart, refWindowEnd), gateRef)
  await page.locator('.xref-ref-preview-open').first().click()
  await gateRef.started
  await expect(page.locator('.xref-ref-preview-loading')).toBeVisible()
  await definitionPreview.click()
  await expect(panel).toContainText('src/defs.c')
  gateRef.release()
  await page.waitForTimeout(180)
  await expect(panel).toHaveCount(1)
  await expect(panel).toContainText('src/defs.c')
  await expect(page.locator('.xref-ref-preview-panel')).toHaveCount(0)

  // Close pending: response dropped, focus returns to connected entry.
  const gateClose = makeGate()
  gates.set(gateKey('src/defs.c', 0, 4), gateClose)
  await definitionPreview.click()
  await gateClose.started
  await expect(page.locator('.xref-location-preview-loading')).toBeVisible()
  await page.locator('.xref-location-preview-close').click()
  await expect(panel).toHaveCount(0)
  await expect(definitionPreview).toBeFocused()
  gateClose.release()
  await page.waitForTimeout(180)
  await expect(panel).toHaveCount(0)
  await expect(page.locator('.xref-location-preview-line')).toHaveCount(0)

  // Relationships panel replaces the right column and drops the pending
  // preview; closing relationships leaves the entry usable.
  await expect(page.locator('.xref-relationships-open')).toBeVisible()
  const gateRel = makeGate()
  gates.set(gateKey('src/defs.h', 0, 3), gateRel)
  await declarationPreview.click()
  await gateRel.started
  await page.locator('.xref-relationships-open').click()
  await expect(page.locator('.xref-relationships-panel')).toBeVisible()
  await expect(panel).toHaveCount(0)
  gateRel.release()
  await page.waitForTimeout(180)
  await expect(panel).toHaveCount(0)
  await page.locator('.xref-relationships-close').click()
  await expect(page.locator('.xref-relationships-panel')).toHaveCount(0)
  await page.locator('.xref-refs-more').click()
  await expect(page.locator('.xref-ref-row')).toHaveCount(205)
  const refFirstAfter = await page.locator('.xref-ref-loc').allTextContents()
  expect(refFirstAfter.slice(0, 200)).toEqual(refFirstBefore)
  previews.length = 0
  await definitionPreview.click()
  await expect.poll(() => previews.length).toBe(1)
  await expect(panel).toContainText('src/defs.c')
  await expect(panel.locator('.xref-location-preview-line')).toHaveCount(3)

  // File history panel (real Git history) drops a pending preview; closing
  // history clears the xref column, and a fresh explicit preview still works.
  await expect(page.locator('.file-history-open')).toBeVisible()
  const gateHist = makeGate()
  gates.set(gateKey('src/defs.c', 0, 4), gateHist)
  await definitionPreview.click()
  await gateHist.started
  await page.locator('.file-history-open').click()
  await expect(page.locator('.file-history-panel')).toBeVisible()
  await expect(panel).toHaveCount(0)
  gateHist.release()
  await page.waitForTimeout(180)
  await expect(panel).toHaveCount(0)
  await page.locator('.file-history-close').click()
  await expect(page.locator('.file-history-panel')).toHaveCount(0)

  // Back/Forward and symbol switch drop pending previews; fresh explicit
  // preview on both symbols works with real HTTP.
  await openFileAt(page, serverA!, genA, 'src/two_symbols.c', 0)
  await clickSymbol(page, 'alpha_fn')
  await expect(page.locator('#xref')).toContainText('RESOLVED · definition')
  const alphaPreview = page.locator(
    '.xref-loc-row .xref-location-preview-open',
  )
  const gateAlpha = makeGate()
  gates.set(gateKey('src/two_symbols.c', 0, 3), gateAlpha)
  await alphaPreview.click()
  await gateAlpha.started
  await clickSymbol(page, 'beta_fn')
  await expect(page.locator('#xref')).toContainText('beta_fn')
  await expect(panel).toHaveCount(0)
  gateAlpha.release()
  await page.waitForTimeout(180)
  await expect(panel).toHaveCount(0)
  await expect(page.locator('.xref-location-preview-line')).toHaveCount(0)
  const betaPreview = page.locator(
    '.xref-loc-row .xref-location-preview-open',
  )
  await betaPreview.click()
  await expect(panel).toContainText('beta_fn')
  await expect(panel.locator('.xref-location-preview-line')).toHaveCount(3)
  await page.locator('.xref-location-preview-close').click()

  const gateBack = makeGate()
  gates.set(gateKey('src/two_symbols.c', 0, 4), gateBack)
  await betaPreview.click()
  await gateBack.started
  await expect(page.locator('.xref-location-preview-loading')).toBeVisible()
  await page.goBack()
  await expect(page.locator('.xref-location-preview-panel')).toHaveCount(0)
  gateBack.release()
  await page.waitForTimeout(180)
  await expect(page.locator('.xref-location-preview-panel')).toHaveCount(0)
  await page.goForward()
  await expect(page.locator('#filebar')).toContainText('two_symbols.c')
  await expect(page.locator('.xref-symbol').first()).toBeVisible()
  await clickSymbol(page, 'beta_fn')
  await expect(page.locator('#xref')).toContainText('beta_fn')
  await page.locator('.xref-loc-row .xref-location-preview-open').click()
  await expect(page.locator('.xref-location-preview-panel')).toContainText(
    'beta_fn',
  )
  await expect(page.locator('.xref-location-preview-line')).toHaveCount(3)
  await page.unroute('**/api/v1/file?**')
})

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
