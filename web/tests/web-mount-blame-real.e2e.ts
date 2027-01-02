import { expect, test, type Locator, type Page } from '@playwright/test'
import { spawn, spawnSync, type ChildProcess } from 'node:child_process'
import fs from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'

// Issue #287 real Git/TCP/Chromium acceptance for the Web fixed-snapshot
// single-authorized-mount bounded line-range blame panel. Every HTTP response
// comes from the real Rust server over loopback TCP; blame rows are compared
// with an independent raw `git blame --line-porcelain` oracle.

const PROJECT_NAME = 'shared/project'
const MOUNT_A = 'a'
const MOUNT_A2 = 'a2'
const MOUNT_B = 'b'
const MOUNT_SPECIAL = 'special +%'
const MOUNT_BIG = 'big'
const MOUNT_SHALLOW = 'shallow'
const MOUNT_UNSUPPORTED = 'unsupported'
const ALL_MOUNTS = [
  MOUNT_A,
  MOUNT_A2,
  MOUNT_B,
  MOUNT_SPECIAL,
  MOUNT_BIG,
  MOUNT_SHALLOW,
  MOUNT_UNSUPPORTED,
]
const BLAME_MOUNTS = [
  MOUNT_A,
  MOUNT_A2,
  MOUNT_SPECIAL,
  MOUNT_BIG,
  MOUNT_SHALLOW,
  MOUNT_UNSUPPORTED,
]
const HISTORY_MOUNTS = [MOUNT_A, MOUNT_B]
const SAME_PATH = 'src/same.c'
const SECOND_PATH = 'src/second.c'
const SPECIAL_PATH = 'src/中文 空格+%2B.c'
const CRLF_PATH = 'src/crlf.c'
const RENAME_OLD = 'src/old name.c'
const RENAME_NEW = 'src/new name.c'
const MANY_PATH = 'src/many.c'
const BIG_PATH = 'src/lines.c'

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

function runChecked(command: string, args: string[], cwd?: string): string {
  const result = spawnSync(command, args, {
    cwd,
    encoding: 'utf8',
    timeout: 120_000,
    maxBuffer: 64 * 1024 * 1024,
  })
  if (result.status !== 0) {
    throw new Error(
      `${command} ${args.join(' ')} failed (${result.status}):\nstdout:\n${result.stdout}\nstderr:\n${result.stderr}`,
    )
  }
  return (result.stdout ?? '').trim()
}

function git(repo: string, args: string[]): string {
  const result = spawnSync('git', ['-C', repo, ...args], {
    encoding: 'utf8',
    timeout: 60_000,
    maxBuffer: 64 * 1024 * 1024,
  })
  if (result.status !== 0) {
    throw new Error(
      `git -C ${repo} ${args.join(' ')} failed (${result.status}): ${result.stderr}`,
    )
  }
  return (result.stdout ?? '').trim()
}

function writeText(root: string, rel: string, content: string) {
  const file = path.join(root, rel)
  fs.mkdirSync(path.dirname(file), { recursive: true })
  fs.writeFileSync(file, content, 'utf8')
}

function writeBytes(root: string, rel: string, content: Buffer) {
  const file = path.join(root, rel)
  fs.mkdirSync(path.dirname(file), { recursive: true })
  fs.writeFileSync(file, content)
}

function initRepo(root: string) {
  fs.mkdirSync(root, { recursive: true })
  git(root, ['init', '-q'])
  git(root, ['config', 'user.email', 'web-mount-blame@example.test'])
  git(root, ['config', 'user.name', 'Web Mount Blame Test'])
  git(root, ['config', 'core.autocrlf', 'false'])
  git(root, ['config', 'core.precomposeunicode', 'false'])
  git(root, ['config', 'core.ignorecase', 'false'])
  git(root, ['config', 'core.quotepath', 'false'])
  git(root, ['config', 'commit.gpgsign', 'false'])
}

function commitAll(repo: string, message: string, timestamp?: string): string {
  git(repo, ['add', '-A'])
  if (timestamp) {
    const result = spawnSync('git', ['-C', repo, 'commit', '-q', '-m', message], {
      encoding: 'utf8',
      timeout: 60_000,
      env: {
        ...process.env,
        GIT_AUTHOR_DATE: `${timestamp} +0000`,
        GIT_COMMITTER_DATE: `${timestamp} +0000`,
      },
    })
    if (result.status !== 0) {
      throw new Error(`git commit failed: ${result.stderr}`)
    }
  } else {
    git(repo, ['commit', '-q', '-m', message])
  }
  return git(repo, ['rev-parse', 'HEAD'])
}

function commitWithMessageFile(
  repo: string,
  messageFile: string,
  timestamp: string,
): string {
  git(repo, ['add', '-A'])
  const result = spawnSync(
    'git',
    ['-C', repo, 'commit', '-q', '-F', messageFile],
    {
      encoding: 'utf8',
      timeout: 60_000,
      env: {
        ...process.env,
        GIT_AUTHOR_DATE: `${timestamp} +0000`,
        GIT_COMMITTER_DATE: `${timestamp} +0000`,
      },
    },
  )
  if (result.status !== 0) {
    throw new Error(`git commit -F failed: ${result.stderr}`)
  }
  return git(repo, ['rev-parse', 'HEAD'])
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
  port: number
  logs: () => string
}

async function startServer(
  binary: string,
  index: string,
  staticDir: string,
  snapshot: string,
  extraArgs: string[] = [],
): Promise<Server> {
  const port = await freePort()
  let output = ''
  const child = spawn(
    binary,
    [
      'serve',
      '-i',
      index,
      '--snapshot',
      snapshot,
      '--static-dir',
      staticDir,
      '-p',
      String(port),
      '--bind',
      '127.0.0.1',
      ...extraArgs,
    ],
    { stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true },
  )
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
      throw new Error(
        `xref serve exited before healthy (${child.exitCode}):\n${output}`,
      )
    }
    try {
      const response = await fetch(`${url}/api/v1/health`)
      if (response.ok) {
        const body = (await response.json()) as { ready?: boolean }
        if (body.ready === true) return { child, url, port, logs: () => output }
      }
    } catch {
      // Not listening yet.
    }
    if (Date.now() > deadline) {
      child.kill()
      throw new Error(`xref serve did not become healthy:\n${output}`)
    }
    await new Promise((resolve) => setTimeout(resolve, 100))
  }
}

async function stopServer(child: ChildProcess | undefined) {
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

interface FixtureState {
  tempRoot: string
  repo: string
  index: string
  genA: string
  genB: string
  genDirty: string
  commitA: string
  commitA2: string
  commitB: string
  commitC: string
  commitSpecial: string
  commitBig: string
  commitShallow: string
  commitUnsupported: string
  commitBHistory: string
}

function blameMountRoot(repo: string, mount: string): string {
  return path.join(repo, mount)
}

function blameArgs(repo: string, mounts: string[]): string[] {
  const args: string[] = []
  for (const mount of mounts) {
    args.push('--mount-blame-root', `${mount}=${blameMountRoot(repo, mount)}`)
  }
  return args
}

function historyArgs(repo: string, mounts: string[]): string[] {
  const args: string[] = []
  for (const mount of mounts) {
    args.push('--mount-history-root', `${mount}=${blameMountRoot(repo, mount)}`)
  }
  return args
}

function buildFixture(binary: string): FixtureState {
  const tempRoot = fs.mkdtempSync(
    path.join(os.tmpdir(), 'openxref-web-mount-blame-real-'),
  )
  const repo = path.join(tempRoot, 'workspace')
  const index = path.join(tempRoot, 'index')
  fs.mkdirSync(path.join(repo, '.repo'), { recursive: true })
  writeText(
    repo,
    '.repo/manifest.xml',
    [
      '<manifest>',
      ...ALL_MOUNTS.map(
        (mount) =>
          `  <project name="${PROJECT_NAME}" path="${mount}" revision="declared/${mount}"/>`,
      ),
      '</manifest>',
      '',
    ].join('\n'),
  )

  // Mount a: multi-commit base for ordinary blame, CRLF/no-final-LF, rename
  // and a 250-line bounded-range control.
  const aDir = path.join(repo, MOUNT_A)
  initRepo(aDir)
  writeText(
    aDir,
    SAME_PATH,
    'int a_shared(void) { return 1; }\nint a_alpha(void) { return 10; }\nint a_beta(void) { return 100; }\n',
  )
  writeText(aDir, SECOND_PATH, 'int a_second(void) { return 31; }\n')
  writeBytes(
    aDir,
    CRLF_PATH,
    Buffer.from('line one\r\nline two\r\nlast line without lf', 'utf8'),
  )
  writeText(
    aDir,
    RENAME_OLD,
    'int renamed_kept(void) { return 1; }\nint renamed_edit(void) { return 2; }\n',
  )
  commitAll(aDir, 'a base commit', '1700010001')
  writeText(
    aDir,
    SAME_PATH,
    'int a_shared(void) { return 1; }\nint a_alpha(void) { return 11; }\nint a_beta(void) { return 100; }\nint a_gamma(void) { return 1000; }\n',
  )
  writeBytes(
    aDir,
    CRLF_PATH,
    Buffer.from('line one\r\nline two edited\r\nlast line without lf', 'utf8'),
  )
  commitAll(aDir, 'a second commit', '1700010002')
  writeText(
    aDir,
    MANY_PATH,
    Array.from(
      { length: 250 },
      (_, index) => `int many_line_${index + 1}(void) { return ${index + 1}; }`,
    ).join('\n') + '\n',
  )
  const commitA = commitAll(aDir, 'a many lines commit', '1700010003')

  // Adjacent same-project / same-file mount a2 with a distinct commit.
  const a2Dir = path.join(repo, MOUNT_A2)
  initRepo(a2Dir)
  writeText(
    a2Dir,
    SAME_PATH,
    'int a2_shared(void) { return 21; }\nint a2_alpha(void) { return 22; }\n',
  )
  const commitA2 = commitAll(a2Dir, 'a2 first commit', '1700020001')

  // special +% mount with Unicode, space, literal '+', literal '%2B' path.
  const specialDir = path.join(repo, MOUNT_SPECIAL)
  initRepo(specialDir)
  writeText(
    specialDir,
    SPECIAL_PATH,
    'int special_unicode(void) { return 81; }\nint special_中文(void) { return 82; }\n',
  )
  const commitSpecial = commitAll(specialDir, 'special first commit', '1700030001')

  // big: oversized commit summary makes a 200-line blame exceed the fixed
  // 262144-byte output cap, returning a real truncated partial response.
  const bigDir = path.join(repo, MOUNT_BIG)
  initRepo(bigDir)
  writeText(
    bigDir,
    BIG_PATH,
    Array.from(
      { length: 220 },
      (_, index) => `int big_line_${index + 1}(void) { return ${index + 1}; }`,
    ).join('\n') + '\n',
  )
  const bigMessageFile = path.join(tempRoot, 'big-message.txt')
  fs.writeFileSync(bigMessageFile, `${'H'.repeat(3000)}\n`, 'utf8')
  const commitBig = commitWithMessageFile(bigDir, bigMessageFile, '1700040001')

  // shallow: real .git/shallow marker -> complete=false, truncated=false,
  // shallow=true with shallow_repository reason.
  const shallowDir = path.join(repo, MOUNT_SHALLOW)
  initRepo(shallowDir)
  writeText(
    shallowDir,
    SAME_PATH,
    'int shallow_one(void) { return 91; }\nint shallow_two(void) { return 92; }\n',
  )
  const commitShallow = commitAll(shallowDir, 'shallow first commit', '1700050001')
  fs.writeFileSync(
    path.join(shallowDir, '.git', 'shallow'),
    `${commitShallow}\n`,
    'utf8',
  )

  // unsupported: clean captured repository rejected by fault injection as a
  // partial/promisor clone at the typed blame boundary.
  const unsupportedDir = path.join(repo, MOUNT_UNSUPPORTED)
  initRepo(unsupportedDir)
  writeText(
    unsupportedDir,
    SAME_PATH,
    'int unsupported_one(void) { return 101; }\nint unsupported_two(void) { return 102; }\n',
  )
  const commitUnsupported = commitAll(
    unsupportedDir,
    'unsupported first commit',
    '1700060001',
  )
  git(unsupportedDir, ['config', 'remote.origin.promisor', 'true'])

  // b: same project/name/path, authorized for history only on the dual server.
  const bDir = path.join(repo, MOUNT_B)
  initRepo(bDir)
  writeText(
    bDir,
    SAME_PATH,
    'int b_history_only(void) { return 111; }\nint b_second(void) { return 112; }\n',
  )
  const commitBHistory = commitAll(bDir, 'b first commit', '1700070001')

  runChecked(binary, ['index', repo, '-o', index])
  const genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

  // Generation B: same.c advances and old name.c is renamed to new name.c
  // with a line edit, so raw porcelain source_path preserves old-name evidence.
  writeText(
    aDir,
    SAME_PATH,
    'int a_shared_b(void) { return 1; }\nint a_alpha_b(void) { return 12; }\nint a_beta_b(void) { return 100; }\nint a_gamma_b(void) { return 2000; }\n',
  )
  git(aDir, ['mv', RENAME_OLD, RENAME_NEW])
  writeText(
    aDir,
    RENAME_NEW,
    'int renamed_kept(void) { return 1; }\nint renamed_edit(void) { return 3; }\n',
  )
  const commitB = commitAll(aDir, 'a generation B', '1700080001')
  runChecked(binary, ['index', repo, '-o', index])
  const genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
  expect(genB).not.toBe(genA)

  // Live C commit plus dirty worktree after publishing fixed A/B generations.
  writeText(
    aDir,
    SAME_PATH,
    'int a_live_c(void) { return 999; }\n',
  )
  const commitC = commitAll(aDir, 'a live C head', '1700090001')
  writeText(aDir, SAME_PATH, 'DIRTY LIVE WORKTREE MUST NOT APPEAR\n')
  writeText(aDir, 'src/untracked-live.c', 'untracked live\n')
  runChecked(binary, ['index', repo, '-o', index])
  const genDirty = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
  expect(genDirty).not.toBe(genB)

  return {
    tempRoot,
    repo,
    index,
    genA,
    genB,
    genDirty,
    commitA,
    commitA2,
    commitB,
    commitC,
    commitSpecial,
    commitBig,
    commitShallow,
    commitUnsupported,
    commitBHistory,
  }
}

interface ApiRecord {
  url: URL
  rawUrl: string
  method: string
  postData: string | null
}

function recordApiRequests(page: Page): ApiRecord[] {
  const out: ApiRecord[] = []
  page.on('request', (request) => {
    const rawUrl = request.url()
    const url = new URL(rawUrl)
    const p = url.pathname.replace(/^\/openxref/, '')
    if (!p.startsWith('/api/v1/')) return
    out.push({
      url,
      rawUrl,
      method: request.method(),
      postData: request.postData(),
    })
  })
  return out
}

function apiPath(record: ApiRecord): string {
  return record.url.pathname.replace(/^\/openxref/, '')
}

function mountBlameRecords(records: ApiRecord[]): ApiRecord[] {
  return records.filter(
    (record) => apiPath(record) === '/api/v1/file/mount-blame',
  )
}

function singleBlameRecords(records: ApiRecord[]): ApiRecord[] {
  return records.filter((record) => apiPath(record) === '/api/v1/file/blame')
}

function mountHistoryRecords(records: ApiRecord[]): ApiRecord[] {
  return records.filter(
    (record) => apiPath(record) === '/api/v1/file/mount-history',
  )
}

async function openFileView(
  page: Page,
  serverUrl: string,
  snapshot: string,
  workspacePath: string,
  contentNeedle = 'int ',
): Promise<void> {
  const url = new URL(`${serverUrl}/`)
  url.searchParams.set('path', workspacePath)
  url.searchParams.set('line', '1')
  url.searchParams.set('snapshot_id', snapshot)
  await page.goto(url.toString())
  await expect(page.locator('#filebar')).toContainText(
    workspacePath.split('/').pop() ?? workspacePath,
  )
  await expect(page.locator('.cm-content')).toContainText(contentNeedle)
}

interface BlameOracleLine {
  line_number: number
  commit: string
  source_path: string
  original_line: number
}

function blameOracle(
  repo: string,
  commit: string,
  relPath: string,
  start: number,
  end: number,
): BlameOracleLine[] {
  const result = spawnSync(
    'git',
    [
      '-C',
      repo,
      '-c',
      'core.quotePath=false',
      'blame',
      '--line-porcelain',
      '-L',
      `${start},${end}`,
      commit,
      '--',
      relPath,
    ],
    {
      encoding: 'utf8',
      timeout: 60_000,
      maxBuffer: 64 * 1024 * 1024,
    },
  )
  if (result.status !== 0) {
    throw new Error(`git blame oracle failed: ${result.stderr}`)
  }
  const lines: BlameOracleLine[] = []
  let pending:
    | { commit: string; original: number; lineNumber: number; source?: string }
    | null = null
  for (const rawLine of (result.stdout ?? '').split(/\r?\n/)) {
    if (rawLine.startsWith('\t')) {
      if (!pending) throw new Error('oracle content line without header')
      if (pending.source === undefined) {
        throw new Error('oracle content line without filename')
      }
      lines.push({
        line_number: pending.lineNumber,
        commit: pending.commit,
        source_path: pending.source,
        original_line: pending.original,
      })
      pending = null
      continue
    }
    if (!pending) {
      const fields = rawLine.split(' ')
      if (
        fields.length >= 3 &&
        /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/.test(fields[0]) &&
        /^\d+$/.test(fields[1]) &&
        /^\d+$/.test(fields[2])
      ) {
        pending = {
          commit: fields[0],
          original: Number(fields[1]),
          lineNumber: Number(fields[2]),
        }
      }
      continue
    }
    if (rawLine.startsWith('filename ')) {
      pending.source = rawLine.slice('filename '.length)
    }
  }
  return lines
}

async function rowsFromDom(
  rows: Locator,
): Promise<BlameOracleLine[]> {
  return rows.evaluateAll((elements) =>
    elements.map((element) => {
      const row = element as HTMLElement
      return {
        line_number: Number(row.dataset.lineNumber),
        commit: row.dataset.commit ?? '',
        source_path: row.dataset.sourcePath ?? '',
        original_line: Number(row.dataset.originalLine),
      }
    }),
  )
}

async function expectRowsMatchOracle(
  rows: Locator,
  oracle: BlameOracleLine[],
): Promise<void> {
  await expect(rows).toHaveCount(oracle.length)
  expect(await rowsFromDom(rows)).toEqual(oracle)
}

function assertNoHostPathLeak(value: unknown, fixture: FixtureState): void {
  const forbidden = [
    fixture.tempRoot,
    fixture.tempRoot.replace(/\\/g, '/'),
    fixture.repo,
    fixture.repo.replace(/\\/g, '/'),
    fixture.index,
    fixture.index.replace(/\\/g, '/'),
  ]
  const strings: string[] = []
  const collect = (input: unknown) => {
    if (typeof input === 'string') {
      strings.push(input)
    } else if (Array.isArray(input)) {
      input.forEach(collect)
    } else if (input && typeof input === 'object') {
      Object.values(input).forEach(collect)
    }
  }
  collect(value)
  for (const text of strings) {
    for (const leak of forbidden) {
      expect(text).not.toContain(leak)
    }
  }
}

function assertNoHostPathLeakText(raw: string, fixture: FixtureState): void {
  const escapedRoot = JSON.stringify(fixture.tempRoot).slice(1, -1)
  const escapedRepo = JSON.stringify(fixture.repo).slice(1, -1)
  const escapedIndex = JSON.stringify(fixture.index).slice(1, -1)
  for (const leak of [escapedRoot, escapedRepo, escapedIndex]) {
    expect(raw).not.toContain(leak)
  }
}

function deferredGate() {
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

function assertStrictMountBlameQuery(
  record: ApiRecord,
  fixture: FixtureState,
  snapshot: string,
  workspacePath: string,
  start: number,
  end: number,
): void {
  expect(record.method).toBe('GET')
  expect(record.postData).toBeNull()
  expect([...record.url.searchParams.keys()].sort()).toEqual([
    'end_line',
    'path',
    'snapshot_id',
    'start_line',
  ])
  expect(record.url.searchParams.get('snapshot_id')).toBe(snapshot)
  expect(record.url.searchParams.get('path')).toBe(workspacePath)
  expect(record.url.searchParams.get('start_line')).toBe(String(start))
  expect(record.url.searchParams.get('end_line')).toBe(String(end))
  for (const forbidden of [
    'mount',
    'repo_relative_path',
    'root',
    'project',
    'commit',
    'revision',
    'origin',
    'limit',
    'max_lines',
    'max_output_bytes',
    'timeout_ms',
    'cursor',
    'offset',
    'page',
  ]) {
    expect(record.url.searchParams.has(forbidden)).toBe(false)
  }
  assertNoHostPathLeakText(record.rawUrl, fixture)
}

test.describe.serial('real Git/TCP/Chromium Web mount file blame (#287)', () => {
  let fixture: FixtureState
  let binary = ''
  let staticDir = ''
  let serverA: Server | undefined
  let serverB: Server | undefined
  let serverDirty: Server | undefined
  let serverDefault: Server | undefined
  let serverHistoryOnly: Server | undefined
  let serverBoth: Server | undefined

  test.beforeAll(async () => {
    binary = binaryPath()
    staticDir = path.join(repoRoot(), 'web', 'dist')
    if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
      throw new Error(
        `missing built web UI at ${staticDir}; run npm run build in web/ first`,
      )
    }
    fixture = buildFixture(binary)
    serverA = await startServer(
      binary,
      fixture.index,
      staticDir,
      fixture.genA,
      blameArgs(fixture.repo, BLAME_MOUNTS),
    )
    serverB = await startServer(
      binary,
      fixture.index,
      staticDir,
      fixture.genB,
      blameArgs(fixture.repo, BLAME_MOUNTS),
    )
    serverDirty = await startServer(
      binary,
      fixture.index,
      staticDir,
      fixture.genDirty,
      blameArgs(fixture.repo, [MOUNT_A]),
    )
    serverDefault = await startServer(
      binary,
      fixture.index,
      staticDir,
      fixture.genA,
      [],
    )
    serverHistoryOnly = await startServer(
      binary,
      fixture.index,
      staticDir,
      fixture.genA,
      historyArgs(fixture.repo, [MOUNT_A]),
    )
    serverBoth = await startServer(
      binary,
      fixture.index,
      staticDir,
      fixture.genA,
      [
        ...historyArgs(fixture.repo, HISTORY_MOUNTS),
        ...blameArgs(
          fixture.repo,
          BLAME_MOUNTS,
        ),
      ],
    )
  })

  test.afterAll(async () => {
    for (const server of [
      serverA,
      serverB,
      serverDirty,
      serverDefault,
      serverHistoryOnly,
      serverBoth,
    ]) {
      await stopServer(server?.child)
    }
    if (fixture?.tempRoot) {
      fs.rmSync(fixture.tempRoot, { recursive: true, force: true })
    }
  })

  test('real opt-in capabilities and raw git blame oracle across same-name, adjacent a/a2, Unicode/space/+/%2B and CRLF/no-final-LF', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    const server = serverA!
    const requests = recordApiRequests(page)

    const capsResp = await fetch(`${server.url}/api/v1/capabilities`)
    expect(capsResp.status).toBe(200)
    const capsText = await capsResp.text()
    const caps = JSON.parse(capsText) as {
      endpoints: string[]
      features: Record<string, unknown>
      limits: Record<string, unknown>
    }
    expect(caps.features.mount_file_blame).toBe(true)
    expect(caps.features.mount_file_history).toBeUndefined()
    expect(caps.endpoints).toContain('/api/v1/file/mount-blame')
    expect(caps.endpoints).not.toContain('/api/v1/file/mount-history')
    expect(caps.features.file_blame).toBe(true)
    expect(Object.keys(caps.limits)).toHaveLength(76)
    expect(caps.limits.blame_max_lines).toBe(200)
    expect(caps.limits.blame_max_output_bytes).toBe(262144)
    expect(caps.limits.blame_timeout_ms).toBe(5000)
    expect(capsText).not.toContain(fixture.repo)
    expect(capsText).not.toContain(fixture.index)
    expect(capsText).not.toContain(fixture.tempRoot)

    // Blame-only server leaves history route unregistered and static HTML
    // served there (capabilities do not advertise mount history).
    const historyFallback = await fetch(
      `${server.url}/api/v1/file/mount-history?snapshot_id=${encodeURIComponent(fixture.genA)}&path=${encodeURIComponent(`${MOUNT_A}/${SAME_PATH}`)}`,
    )
    expect(historyFallback.status).toBe(200)
    expect(historyFallback.headers.get('content-type') ?? '').toContain(
      'text/html',
    )
    expect(await historyFallback.text()).toContain('<!doctype html>')

    const wsResp = await fetch(
      `${server.url}/api/v1/workspace?snapshot_id=${encodeURIComponent(fixture.genA)}`,
    )
    expect(wsResp.status).toBe(200)
    const wsText = await wsResp.text()
    assertNoHostPathLeakText(wsText, fixture)
    const ws = JSON.parse(wsText) as {
      repositories: Array<{
        name: string
        mount: string
        revision_status: string
        revision: string
        dirty: boolean | null
      }>
    }
    for (const mount of BLAME_MOUNTS) {
      const owner = ws.repositories.find((entry) => entry.mount === mount)
      expect(owner, mount).toBeDefined()
      expect(owner!.name).toBe(PROJECT_NAME)
      expect(owner!.revision_status).toBe('clean')
      expect(owner!.dirty).toBe(false)
    }

    const cases: Array<{
      workspacePath: string
      mount: string
      repoRootPath: string
      rel: string
      recordedCommit: string
      start: number
      end: number
      contentNeedle: string
    }> = [
      {
        workspacePath: `${MOUNT_A}/${SAME_PATH}`,
        mount: MOUNT_A,
        repoRootPath: path.join(fixture.repo, MOUNT_A),
        rel: SAME_PATH,
        recordedCommit: fixture.commitA,
        start: 1,
        end: 4,
        contentNeedle: 'a_shared',
      },
      {
        workspacePath: `${MOUNT_A2}/${SAME_PATH}`,
        mount: MOUNT_A2,
        repoRootPath: path.join(fixture.repo, MOUNT_A2),
        rel: SAME_PATH,
        recordedCommit: fixture.commitA2,
        start: 1,
        end: 2,
        contentNeedle: 'a2_shared',
      },
      {
        workspacePath: `${MOUNT_SPECIAL}/${SPECIAL_PATH}`,
        mount: MOUNT_SPECIAL,
        repoRootPath: path.join(fixture.repo, MOUNT_SPECIAL),
        rel: SPECIAL_PATH,
        recordedCommit: fixture.commitSpecial,
        start: 1,
        end: 2,
        contentNeedle: 'special_unicode',
      },
      {
        workspacePath: `${MOUNT_A}/${CRLF_PATH}`,
        mount: MOUNT_A,
        repoRootPath: path.join(fixture.repo, MOUNT_A),
        rel: CRLF_PATH,
        recordedCommit: fixture.commitA,
        start: 1,
        end: 3,
        contentNeedle: 'line one',
      },
    ]

    for (const c of cases) {
      const beforeMount = mountBlameRecords(requests).length
      const beforeSingle = singleBlameRecords(requests).length
      await openFileView(
        page,
        server.url,
        fixture.genA,
        c.workspacePath,
        c.contentNeedle,
      )
      const urlBefore = page.url()
      await page.locator('.mount-blame-open').click()
      const panel = page.locator('.mount-blame-panel')
      await expect(panel).toBeVisible()
      await expect(panel.locator('.mount-blame-title')).toHaveText(
        'Mount file blame',
      )
      await expect(panel.locator('.mount-blame-subject')).toContainText(
        `Mount ${c.mount}`,
      )
      await expect(panel.locator('.mount-blame-subject')).toContainText(
        `project ${PROJECT_NAME}`,
      )
      await expect(panel.locator('.mount-blame-subject')).toContainText(
        `recorded commit ${c.recordedCommit}`,
      )
      await expect(panel.locator('.mount-blame-workspace-path')).toContainText(
        c.workspacePath,
      )
      await expect(panel.locator('.mount-blame-mount')).toHaveText(
        `Mount: ${c.mount}`,
      )
      await expect(
        panel.locator('.mount-blame-repo-relative-path'),
      ).toHaveText(`Repo-relative path: ${c.rel}`)
      await expect(panel.locator('.mount-blame-project')).toHaveText(
        `Project: ${PROJECT_NAME}`,
      )
      await expect(panel.locator('.mount-blame-recorded-commit')).toHaveText(
        `Recorded commit: ${c.recordedCommit}`,
      )
      await expect(panel.locator('.mount-blame-range')).toContainText(
        `blame request lines ${c.start}–${c.end}`,
      )
      await expect(panel.locator('.mount-blame-range')).toContainText(
        'max 200 lines',
      )
      await expect(panel.locator('.mount-blame-range')).toContainText(
        'no full-file scan or pagination',
      )
      await expect(panel.locator('.mount-blame-complete')).toContainText(
        `Complete within the returned bounds (${c.end - c.start + 1} lines)`,
      )
      await expect(panel.locator('.mount-blame-partial')).toHaveCount(0)
      await expect(panel.locator('.mount-blame-note')).toContainText('no -M/-C')
      await expect(panel.locator('.mount-blame-note')).toContainText(
        'source_path',
      )
      const oracle = blameOracle(
        c.repoRootPath,
        c.recordedCommit,
        c.rel,
        c.start,
        c.end,
      )
      const rows = panel.locator('.mount-blame-line')
      await expectRowsMatchOracle(rows, oracle)
      for (let index = 0; index < oracle.length; index += 1) {
        const row = rows.nth(index)
        const expected = oracle[index]
        await expect(row.locator('.mount-blame-line-number')).toHaveText(
          String(expected.line_number),
        )
        await expect(row.locator('.mount-blame-line-commit')).toHaveText(
          expected.commit,
        )
        await expect(row.locator('.mount-blame-line-source')).toHaveText(
          expected.source_path,
        )
        await expect(row.locator('.mount-blame-line-original')).toContainText(
          `original line ${expected.original_line}`,
        )
        await expect(row.locator('a, button')).toHaveCount(0)
      }
      expect(
        oracle.every((line) => !line.source_path.startsWith(`${c.mount}/`)),
      ).toBe(true)
      await expect(panel.locator('a')).toHaveCount(0)
      await expect(
        panel.locator('button', { hasText: /load more|next/i }),
      ).toHaveCount(0)

      const records = mountBlameRecords(requests)
      expect(records).toHaveLength(beforeMount + 1)
      const req = records[beforeMount]
      assertStrictMountBlameQuery(
        req,
        fixture,
        fixture.genA,
        c.workspacePath,
        c.start,
        c.end,
      )
      if (c.mount === MOUNT_SPECIAL) {
        // Literal '+' -> %2B, literal "%2B" -> %252B, space -> %20, UTF-8
        // encoded exactly once, no double-encoding or plus-as-space.
        expect(req.rawUrl).toContain(
          'special%20%2B%25%2Fsrc%2F%E4%B8%AD%E6%96%87%20%E7%A9%BA%E6%A0%BC%2B%252B.c',
        )
        expect(req.rawUrl).not.toContain('%25E4')
      }
      expect(singleBlameRecords(requests)).toHaveLength(beforeSingle)
      if (c.rel === CRLF_PATH) {
        // CRLF/no-final-LF final line is a real physical Git line: explicit
        // 3..3 is accepted and matches the raw porcelain oracle.
        await panel.locator('.mount-blame-start').fill('3')
        await panel.locator('.mount-blame-end').fill('3')
        await panel.locator('.mount-blame-submit').click()
        await expect(rows).toHaveCount(1)
        await expect(rows.first()).toHaveAttribute('data-line-number', '3')
        await expectRowsMatchOracle(
          rows,
          blameOracle(c.repoRootPath, c.recordedCommit, c.rel, 3, 3),
        )
        const noLfRecords = mountBlameRecords(requests)
        expect(noLfRecords).toHaveLength(beforeMount + 2)
        assertStrictMountBlameQuery(
          noLfRecords[beforeMount + 1],
          fixture,
          fixture.genA,
          c.workspacePath,
          3,
          3,
        )
      }
      expect(page.url()).toBe(urlBefore)
      await expect(page.locator('.cm-content')).toContainText(c.contentNeedle)
      await page.locator('.mount-blame-close').click()
      await expect(page.locator('.mount-blame-panel')).toHaveCount(0)
      await expect(page.locator('.xref-empty')).toContainText(
        'Cross references appear here',
      )
      expect(page.url()).toBe(urlBefore)
    }

    // Same file name under adjacent mounts a and a2 must never impersonate one
    // another: distinct mount/commit/line attribution and oracle parity.
    expect(fixture.commitA).not.toBe(fixture.commitA2)
    expect(singleBlameRecords(requests)).toHaveLength(0)
    for (const record of mountBlameRecords(requests)) {
      expect([...record.url.searchParams.keys()].sort()).toEqual([
        'end_line',
        'path',
        'snapshot_id',
        'start_line',
      ])
    }
  })

  test('real K/bytes/partial/shallow controls render honest bounded and incomplete states', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    const server = serverA!
    const requests = recordApiRequests(page)

    // K control: 250-line file defaults to the loaded window capped at 200
    // lines; >200 is a local typed range error with zero request; explicit
    // 51..250 is allowed and returns exactly 200 lines.
    await openFileView(
      page,
      server.url,
      fixture.genA,
      `${MOUNT_A}/${MANY_PATH}`,
      'many_line_1',
    )
    await page.locator('.mount-blame-open').click()
    const rows = page.locator('.mount-blame-line')
    await expect(rows).toHaveCount(200)
    await expect(page.locator('.mount-blame-start')).toHaveValue('1')
    await expect(page.locator('.mount-blame-end')).toHaveValue('200')
    await expect(page.locator('.mount-blame-complete')).toContainText(
      'Complete within the returned bounds (200 lines)',
    )
    await expectRowsMatchOracle(
      rows,
      blameOracle(
        path.join(fixture.repo, MOUNT_A),
        fixture.commitA,
        MANY_PATH,
        1,
        200,
      ),
    )
    expect(mountBlameRecords(requests)).toHaveLength(1)
    assertStrictMountBlameQuery(
      mountBlameRecords(requests)[0],
      fixture,
      fixture.genA,
      `${MOUNT_A}/${MANY_PATH}`,
      1,
      200,
    )
    await page.locator('.mount-blame-start').fill('1')
    await page.locator('.mount-blame-end').fill('201')
    await page.locator('.mount-blame-submit').click()
    const rangeError = page.locator('.mount-blame-range-error')
    await expect(rangeError).toBeVisible()
    await expect(rangeError).toHaveAttribute(
      'data-error-code',
      'mount_blame_invalid_range',
    )
    await expect(rangeError).toHaveAttribute('data-detail-code', 'too_large')
    await expect(rows).toHaveCount(0)
    expect(mountBlameRecords(requests)).toHaveLength(1)
    await page.locator('.mount-blame-start').fill('51')
    await page.locator('.mount-blame-end').fill('250')
    await page.locator('.mount-blame-submit').click()
    await expect(rows).toHaveCount(200)
    await expect(rows.first()).toHaveAttribute('data-line-number', '51')
    await expect(rows.last()).toHaveAttribute('data-line-number', '250')
    await expect(page.locator('.mount-blame-range')).toContainText(
      'blame request lines 51–250',
    )
    await expect(page.locator('.mount-blame-complete')).toContainText(
      'Complete within the returned bounds (200 lines)',
    )
    await expectRowsMatchOracle(
      rows,
      blameOracle(
        path.join(fixture.repo, MOUNT_A),
        fixture.commitA,
        MANY_PATH,
        51,
        250,
      ),
    )
    expect(mountBlameRecords(requests)).toHaveLength(2)
    assertStrictMountBlameQuery(
      mountBlameRecords(requests)[1],
      fixture,
      fixture.genA,
      `${MOUNT_A}/${MANY_PATH}`,
      51,
      250,
    )
    // MANY_PATH ends with a final LF, so /api/v1/file total_lines=251 includes
    // a synthetic trailing empty split entry. The final phantom 251..251 and
    // 250..251 ranges must fail closed locally with zero mount-blame request;
    // the real physical last line 250..250 still works and matches the oracle.
    await page.locator('.mount-blame-start').fill('251')
    await page.locator('.mount-blame-end').fill('251')
    await page.locator('.mount-blame-submit').click()
    await expect(rangeError).toBeVisible()
    await expect(rangeError).toHaveAttribute(
      'data-error-code',
      'mount_blame_invalid_range',
    )
    await expect(rangeError).toHaveAttribute('data-detail-code', 'out_of_bounds')
    await expect(rangeError).toContainText(
      'verified Git blame physical lines 1–250',
    )
    await expect(rows).toHaveCount(0)
    expect(mountBlameRecords(requests)).toHaveLength(2)
    await page.locator('.mount-blame-start').fill('250')
    await page.locator('.mount-blame-end').fill('251')
    await page.locator('.mount-blame-submit').click()
    await expect(rangeError).toBeVisible()
    await expect(rangeError).toHaveAttribute('data-detail-code', 'out_of_bounds')
    await expect(rows).toHaveCount(0)
    expect(mountBlameRecords(requests)).toHaveLength(2)
    await page.locator('.mount-blame-start').fill('250')
    await page.locator('.mount-blame-end').fill('250')
    await page.locator('.mount-blame-submit').click()
    await expect(rows).toHaveCount(1)
    await expect(rows.first()).toHaveAttribute('data-line-number', '250')
    await expectRowsMatchOracle(
      rows,
      blameOracle(
        path.join(fixture.repo, MOUNT_A),
        fixture.commitA,
        MANY_PATH,
        250,
        250,
      ),
    )
    expect(mountBlameRecords(requests)).toHaveLength(3)
    assertStrictMountBlameQuery(
      mountBlameRecords(requests)[2],
      fixture,
      fixture.genA,
      `${MOUNT_A}/${MANY_PATH}`,
      250,
      250,
    )
    expect(singleBlameRecords(requests)).toHaveLength(0)

    // Byte cap partial: real server returns complete=false/truncated=true with
    // output_byte_limit_reached and output_bytes == 262144; Web never paints it
    // as complete or empty and renders only returned rows (prefix oracle).
    const rawBig = await fetch(
      `${server.url}/api/v1/file/mount-blame?snapshot_id=${encodeURIComponent(fixture.genA)}&path=${encodeURIComponent(`${MOUNT_BIG}/${BIG_PATH}`)}&start_line=1&end_line=200`,
    )
    expect(rawBig.status).toBe(200)
    const rawBigText = await rawBig.text()
    assertNoHostPathLeakText(rawBigText, fixture)
    const rawBigBody = JSON.parse(rawBigText) as {
      complete: boolean
      truncated: boolean
      shallow: boolean
      output_bytes: number
      moves_copies_followed: boolean
      attribution_note: string
      incomplete_reasons: string[]
      lines: BlameOracleLine[]
    }
    expect(Object.keys(rawBigBody)).toHaveLength(19)
    expect(rawBigBody.complete).toBe(false)
    expect(rawBigBody.truncated).toBe(true)
    expect(rawBigBody.shallow).toBe(false)
    expect(rawBigBody.output_bytes).toBe(262144)
    expect(rawBigBody.moves_copies_followed).toBe(false)
    expect(rawBigBody.attribution_note).toContain('no -M/-C')
    expect(rawBigBody.incomplete_reasons).toEqual([
      'output_byte_limit_reached',
    ])
    expect(rawBigBody.lines.length).toBeGreaterThan(0)
    expect(rawBigBody.lines.length).toBeLessThan(200)

    await openFileView(
      page,
      server.url,
      fixture.genA,
      `${MOUNT_BIG}/${BIG_PATH}`,
      'big_line_1',
    )
    await page.locator('.mount-blame-open').click()
    const partial = page.locator('.mount-blame-partial')
    await expect(partial).toBeVisible()
    await expect(partial).toHaveAttribute('data-complete', 'false')
    await expect(partial).toHaveAttribute('data-truncated', 'true')
    await expect(partial).toHaveAttribute('data-shallow', 'false')
    await expect(partial).toHaveAttribute(
      'data-incomplete-reasons',
      'output_byte_limit_reached',
    )
    await expect(partial.locator('.mount-blame-partial-cap')).toContainText(
      'output/time cap',
    )
    await expect(partial.locator('.mount-blame-partial-cap')).toContainText(
      'not complete',
    )
    await expect(page.locator('.mount-blame-complete')).toHaveCount(0)
    await expect(page.locator('.mount-blame-body')).toHaveAttribute(
      'data-output-bytes',
      '262144',
    )
    const bigRows = page.locator('.mount-blame-line')
    const bigCount = await bigRows.count()
    expect(bigCount).toBeGreaterThan(0)
    expect(bigCount).toBeLessThan(200)
    const bigOracle = blameOracle(
      path.join(fixture.repo, MOUNT_BIG),
      fixture.commitBig,
      BIG_PATH,
      1,
      200,
    )
    await expectRowsMatchOracle(bigRows, bigOracle.slice(0, bigCount))
    expect(mountBlameRecords(requests)).toHaveLength(4)
    assertStrictMountBlameQuery(
      mountBlameRecords(requests)[3],
      fixture,
      fixture.genA,
      `${MOUNT_BIG}/${BIG_PATH}`,
      1,
      200,
    )

    // Real shallow repository: complete=false shallow=true truncated=false
    // reason shallow_repository; not painted with a cap or complete label.
    const shallowWorkspacePath = `${MOUNT_SHALLOW}/${SAME_PATH}`
    const rawShallow = await fetch(
      `${server.url}/api/v1/file/mount-blame?snapshot_id=${encodeURIComponent(fixture.genA)}&path=${encodeURIComponent(shallowWorkspacePath)}&start_line=1&end_line=2`,
    )
    expect(rawShallow.status).toBe(200)
    const rawShallowText = await rawShallow.text()
    assertNoHostPathLeakText(rawShallowText, fixture)
    const rawShallowBody = JSON.parse(rawShallowText) as {
      complete: boolean
      truncated: boolean
      shallow: boolean
      incomplete_reasons: string[]
    }
    expect(rawShallowBody.complete).toBe(false)
    expect(rawShallowBody.truncated).toBe(false)
    expect(rawShallowBody.shallow).toBe(true)
    expect(rawShallowBody.incomplete_reasons).toEqual(['shallow_repository'])

    await openFileView(
      page,
      server.url,
      fixture.genA,
      shallowWorkspacePath,
      'shallow_one',
    )
    await page.locator('.mount-blame-open').click()
    const shallowPartial = page.locator('.mount-blame-partial')
    await expect(shallowPartial).toBeVisible()
    await expect(shallowPartial).toHaveAttribute('data-complete', 'false')
    await expect(shallowPartial).toHaveAttribute('data-truncated', 'false')
    await expect(shallowPartial).toHaveAttribute('data-shallow', 'true')
    await expect(shallowPartial).toHaveAttribute(
      'data-incomplete-reasons',
      'shallow_repository',
    )
    await expect(
      shallowPartial.locator('.mount-blame-partial-cap'),
    ).toHaveCount(0)
    await expect(
      shallowPartial.locator('.mount-blame-partial-shallow'),
    ).toContainText('shallow clone')
    await expect(page.locator('.mount-blame-complete')).toHaveCount(0)
    await expectRowsMatchOracle(
      page.locator('.mount-blame-line'),
      blameOracle(
        path.join(fixture.repo, MOUNT_SHALLOW),
        fixture.commitShallow,
        SAME_PATH,
        1,
        2,
      ),
    )
    expect(mountBlameRecords(requests)).toHaveLength(5)
    assertStrictMountBlameQuery(
      mountBlameRecords(requests)[4],
      fixture,
      fixture.genA,
      shallowWorkspacePath,
      1,
      2,
    )
    expect(singleBlameRecords(requests)).toHaveLength(0)
  })

  test('real unconfigured/history-only/blame-only/dual-grant modes, unsupported/dirty/old-pin/HTML typed failures', async ({
    page,
  }) => {
    expect(serverDefault).toBeDefined()
    expect(serverHistoryOnly).toBeDefined()
    expect(serverA).toBeDefined()
    expect(serverBoth).toBeDefined()
    expect(serverDirty).toBeDefined()
    expect(serverB).toBeDefined()
    const defaultServer = serverDefault!
    const historyOnlyServer = serverHistoryOnly!
    const blameOnlyServer = serverA!
    const bothServer = serverBoth!
    const dirtyServer = serverDirty!
    const genBServer = serverB!

    // Default (no --mount-blame-root): capabilities unchanged and route is a
    // real static SPA HTML fallback, not typed JSON.
    const defaultCaps = (await (
      await fetch(`${defaultServer.url}/api/v1/capabilities`)
    ).json()) as {
      endpoints: string[]
      features: Record<string, unknown>
      limits: Record<string, unknown>
    }
    expect(defaultCaps.features.mount_file_blame).toBeUndefined()
    expect(defaultCaps.endpoints).not.toContain('/api/v1/file/mount-blame')
    expect(defaultCaps.endpoints).toHaveLength(37)
    expect(Object.keys(defaultCaps.features)).toHaveLength(35)
    expect(Object.keys(defaultCaps.limits)).toHaveLength(76)
    const defaultRaw = await fetch(
      `${defaultServer.url}/api/v1/file/mount-blame?snapshot_id=${encodeURIComponent(fixture.genA)}&path=${encodeURIComponent(`${MOUNT_A}/${SAME_PATH}`)}&start_line=1&end_line=2`,
    )
    expect(defaultRaw.status).toBe(200)
    expect(defaultRaw.headers.get('content-type') ?? '').toContain('text/html')
    const defaultHtml = await defaultRaw.text()
    expect(defaultHtml).toContain('<!doctype html>')
    expect(defaultHtml).not.toContain('recorded_commit')

    const defaultRequests = recordApiRequests(page)
    await openFileView(
      page,
      defaultServer.url,
      fixture.genA,
      `${MOUNT_A}/${SAME_PATH}`,
      'a_shared',
    )
    await page.locator('.mount-blame-open').click()
    const notConfigured = page.locator('.mount-blame-not-configured')
    await expect(notConfigured).toBeVisible()
    await expect(notConfigured).toHaveAttribute(
      'data-error-kind',
      'authorization_not_configured',
    )
    await expect(notConfigured).toHaveAttribute(
      'data-error-code',
      'mount_file_blame_not_configured',
    )
    await expect(notConfigured).toContainText(
      'authorization is not configured',
    )
    await expect(notConfigured).toContainText('no fallback to single-repository')
    await expect(page.locator('.mount-blame-line')).toHaveCount(0)
    expect(mountBlameRecords(defaultRequests)).toHaveLength(0)
    expect(singleBlameRecords(defaultRequests)).toHaveLength(0)
    await expect(page.locator('.cm-content')).toContainText('a_shared')

    // History-only: mount history capability/route is independent and never
    // authorizes or advertises mount blame.
    const historyCapsText = await (
      await fetch(`${historyOnlyServer.url}/api/v1/capabilities`)
    ).text()
    assertNoHostPathLeakText(historyCapsText, fixture)
    const historyCaps = JSON.parse(historyCapsText) as {
      endpoints: string[]
      features: Record<string, unknown>
    }
    expect(historyCaps.features.mount_file_history).toBe(true)
    expect(historyCaps.features.mount_file_blame).toBeUndefined()
    expect(historyCaps.endpoints).toContain('/api/v1/file/mount-history')
    expect(historyCaps.endpoints).not.toContain('/api/v1/file/mount-blame')
    const historyOnlyBlameRaw = await fetch(
      `${historyOnlyServer.url}/api/v1/file/mount-blame?snapshot_id=${encodeURIComponent(fixture.genA)}&path=${encodeURIComponent(`${MOUNT_A}/${SAME_PATH}`)}&start_line=1&end_line=2`,
    )
    expect(historyOnlyBlameRaw.status).toBe(200)
    expect(historyOnlyBlameRaw.headers.get('content-type') ?? '').toContain(
      'text/html',
    )
    const historyOnlyRequests = recordApiRequests(page)
    await openFileView(
      page,
      historyOnlyServer.url,
      fixture.genA,
      `${MOUNT_A}/${SAME_PATH}`,
      'a_shared',
    )
    await page.locator('.mount-blame-open').click()
    const historyOnlyNotConfigured = page.locator(
      '.mount-blame-not-configured',
    )
    await expect(historyOnlyNotConfigured).toBeVisible()
    await expect(historyOnlyNotConfigured).toContainText(
      'features.mount_file_blame_not_advertised',
    )
    expect(mountBlameRecords(historyOnlyRequests)).toHaveLength(0)
    expect(singleBlameRecords(historyOnlyRequests)).toHaveLength(0)
    await expect(page.locator('.cm-content')).toContainText('a_shared')

    // Dual grants with different mount sets: mount b is history-authorized
    // only, mount a2 is blame-authorized only, mount a is authorized for both.
    const bothCapsText = await (
      await fetch(`${bothServer.url}/api/v1/capabilities`)
    ).text()
    assertNoHostPathLeakText(bothCapsText, fixture)
    const bothCaps = JSON.parse(bothCapsText) as {
      endpoints: string[]
      features: Record<string, unknown>
      limits: Record<string, unknown>
    }
    expect(bothCaps.features.mount_file_blame).toBe(true)
    expect(bothCaps.features.mount_file_history).toBe(true)
    expect(bothCaps.endpoints).toContain('/api/v1/file/mount-blame')
    expect(bothCaps.endpoints).toContain('/api/v1/file/mount-history')
    expect(bothCaps.endpoints).toHaveLength(39)
    expect(Object.keys(bothCaps.features)).toHaveLength(37)
    expect(Object.keys(bothCaps.limits)).toHaveLength(76)
    expect(bothCaps.limits).toEqual(defaultCaps.limits)
    const bothBlame = (workspacePath: string) =>
      fetch(
        `${bothServer.url}/api/v1/file/mount-blame?snapshot_id=${encodeURIComponent(fixture.genA)}&path=${encodeURIComponent(workspacePath)}&start_line=1&end_line=2`,
      )
    const bothHistory = (workspacePath: string) =>
      fetch(
        `${bothServer.url}/api/v1/file/mount-history?snapshot_id=${encodeURIComponent(fixture.genA)}&path=${encodeURIComponent(workspacePath)}`,
      )
    const historyOnlyBlame = await bothBlame(`${MOUNT_B}/${SAME_PATH}`)
    expect(historyOnlyBlame.status).toBe(409)
    const historyOnlyBlameText = await historyOnlyBlame.text()
    assertNoHostPathLeakText(historyOnlyBlameText, fixture)
    const historyOnlyBlameJson = JSON.parse(historyOnlyBlameText) as {
      code: string
      retryable: boolean
    }
    expect(historyOnlyBlameJson.code).toBe(
      'mount_file_authorization_unavailable',
    )
    expect(historyOnlyBlameJson.retryable).toBe(false)
    expect((await bothHistory(`${MOUNT_B}/${SAME_PATH}`)).status).toBe(200)
    const blameOnlyHistory = await bothHistory(`${MOUNT_A2}/${SAME_PATH}`)
    expect(blameOnlyHistory.status).toBe(409)
    expect(
      ((await blameOnlyHistory.json()) as { code: string }).code,
    ).toBe('mount_file_authorization_unavailable')
    expect((await bothBlame(`${MOUNT_A2}/${SAME_PATH}`)).status).toBe(200)
    expect((await bothBlame(`${MOUNT_A}/${SAME_PATH}`)).status).toBe(200)

    const bothRequests = recordApiRequests(page)
    await openFileView(
      page,
      bothServer.url,
      fixture.genA,
      `${MOUNT_B}/${SAME_PATH}`,
      'b_history_only',
    )
    await page.locator('.mount-blame-open').click()
    const authError = page.locator('.mount-blame-typed-error')
    await expect(authError).toBeVisible()
    await expect(authError).toHaveAttribute(
      'data-error-code',
      'mount_file_authorization_unavailable',
    )
    await expect(authError).toHaveAttribute('data-http-status', '409')
    await expect(authError).toContainText('no fallback to')
    expect(mountBlameRecords(bothRequests)).toHaveLength(1)
    expect(singleBlameRecords(bothRequests)).toHaveLength(0)
    expect(await authError.textContent()).not.toContain(fixture.tempRoot)
    await expect(page.locator('.cm-content')).toContainText('b_history_only')

    // Positive control on the dual server: shared mount a works.
    await openFileView(
      page,
      bothServer.url,
      fixture.genA,
      `${MOUNT_A}/${SAME_PATH}`,
      'a_shared',
    )
    await page.locator('.mount-blame-open').click()
    await expect(page.locator('.mount-blame-line')).toHaveCount(4)
    await expect(page.locator('.mount-blame-complete')).toBeVisible()
    expect(singleBlameRecords(bothRequests)).toHaveLength(0)

    // Real HTML SPA fallback delivered to the browser by forwarding the
    // default server's actual HTML response; Web never falls back.
    await page.route('**/api/v1/file/mount-blame**', async (route) => {
      const url = new URL(route.request().url())
      const realDefault = await fetch(
        `${defaultServer.url}${url.pathname.replace(/^\/openxref/, '')}${url.search}`,
      )
      await route.fulfill({
        status: realDefault.status,
        contentType:
          realDefault.headers.get('content-type') ?? 'text/html; charset=utf-8',
        body: await realDefault.text(),
      })
    })
    const htmlRequests = recordApiRequests(page)
    await openFileView(
      page,
      blameOnlyServer.url,
      fixture.genA,
      `${MOUNT_A}/${SAME_PATH}`,
      'a_shared',
    )
    await page.locator('.mount-blame-open').click()
    const htmlFallback = page.locator('.mount-blame-html-fallback')
    await expect(htmlFallback).toBeVisible()
    await expect(htmlFallback).toHaveAttribute(
      'data-error-kind',
      'html_fallback',
    )
    await expect(htmlFallback).toHaveAttribute('data-http-status', '200')
    await expect(htmlFallback).toContainText('HTML/SPA fallback')
    await expect(htmlFallback).toContainText('no fallback to')
    expect(mountBlameRecords(htmlRequests)).toHaveLength(1)
    expect(singleBlameRecords(htmlRequests)).toHaveLength(0)
    await expect(page.locator('.cm-content')).toContainText('a_shared')
    await page.unroute('**/api/v1/file/mount-blame**')

    // Unsupported repository (real captured clean mount with promisor config)
    // returns sanitized typed 409 history_repository_unsupported.
    const unsupportedPath = `${MOUNT_UNSUPPORTED}/${SAME_PATH}`
    const unsupportedRaw = await fetch(
      `${blameOnlyServer.url}/api/v1/file/mount-blame?snapshot_id=${encodeURIComponent(fixture.genA)}&path=${encodeURIComponent(unsupportedPath)}&start_line=1&end_line=2`,
    )
    expect(unsupportedRaw.status).toBe(409)
    const unsupportedRawText = await unsupportedRaw.text()
    assertNoHostPathLeakText(unsupportedRawText, fixture)
    const unsupportedJson = JSON.parse(unsupportedRawText) as {
      code: string
      retryable: boolean
    }
    expect(unsupportedJson.code).toBe('history_repository_unsupported')
    expect(unsupportedJson.retryable).toBe(false)
    const unsupportedRequests = recordApiRequests(page)
    await openFileView(
      page,
      blameOnlyServer.url,
      fixture.genA,
      unsupportedPath,
      'unsupported_one',
    )
    await page.locator('.mount-blame-open').click()
    const unsupportedError = page.locator('.mount-blame-typed-error')
    await expect(unsupportedError).toBeVisible()
    await expect(unsupportedError).toHaveAttribute(
      'data-error-code',
      'history_repository_unsupported',
    )
    await expect(unsupportedError).toHaveAttribute('data-http-status', '409')
    await expect(unsupportedError).toContainText('no fallback to')
    expect(mountBlameRecords(unsupportedRequests)).toHaveLength(1)
    expect(singleBlameRecords(unsupportedRequests)).toHaveLength(0)
    expect(await unsupportedError.textContent()).not.toContain(
      fixture.tempRoot,
    )
    await expect(page.locator('.mount-blame-line')).toHaveCount(0)

    // Dirty generation C: real server rejects typed if called; Web catalog
    // gate blocks locally with zero mount-blame requests.
    const dirtyWorkspace = (await (
      await fetch(
        `${dirtyServer.url}/api/v1/workspace?snapshot_id=${encodeURIComponent(fixture.genDirty)}`,
      )
    ).json()) as {
      repositories: Array<{ mount: string; revision_status: string }>
    }
    expect(
      dirtyWorkspace.repositories.find((entry) => entry.mount === MOUNT_A)
        ?.revision_status,
    ).toBe('dirty')
    const dirtyRaw = await fetch(
      `${dirtyServer.url}/api/v1/file/mount-blame?snapshot_id=${encodeURIComponent(fixture.genDirty)}&path=${encodeURIComponent(`${MOUNT_A}/${SAME_PATH}`)}&start_line=1&end_line=2`,
    )
    expect(dirtyRaw.status).toBe(409)
    const dirtyRawText = await dirtyRaw.text()
    assertNoHostPathLeakText(dirtyRawText, fixture)
    expect(((JSON.parse(dirtyRawText) as { code: string }).code)).toBe(
      'mount_file_provenance_unavailable',
    )
    const dirtyRequests = recordApiRequests(page)
    await openFileView(
      page,
      dirtyServer.url,
      fixture.genDirty,
      `${MOUNT_A}/${SAME_PATH}`,
      'DIRTY LIVE WORKTREE MUST NOT APPEAR',
    )
    await page.locator('.mount-blame-open').click()
    const dirtyError = page.locator('.mount-blame-provenance-unavailable')
    await expect(dirtyError).toBeVisible()
    await expect(dirtyError).toHaveAttribute(
      'data-error-code',
      'mount_blame_provenance_unconfirmed',
    )
    await expect(dirtyError).toHaveAttribute(
      'data-detail-code',
      'catalog_commit_unconfirmed',
    )
    await expect(dirtyError).toContainText('no fallback to single-repository')
    expect(mountBlameRecords(dirtyRequests)).toHaveLength(0)
    expect(singleBlameRecords(dirtyRequests)).toHaveLength(0)
    await expect(page.locator('.cm-content')).toContainText(
      'DIRTY LIVE WORKTREE MUST NOT APPEAR',
    )

    // Old pin on server B: capture the real typed 409 envelope over TCP and
    // deliver it to the browser (which requested with B's own retained pin).
    const oldPinRaw = await fetch(
      `${genBServer.url}/api/v1/file/mount-blame?snapshot_id=${encodeURIComponent(fixture.genA)}&path=${encodeURIComponent(`${MOUNT_A}/${SAME_PATH}`)}&start_line=1&end_line=2`,
    )
    expect(oldPinRaw.status).toBe(409)
    const oldPinText = await oldPinRaw.text()
    assertNoHostPathLeakText(oldPinText, fixture)
    const oldPinJson = JSON.parse(oldPinText) as {
      code: string
      retryable: boolean
    }
    expect(oldPinJson.code).toBe('snapshot_mismatch')
    expect(oldPinJson.retryable).toBe(false)
    await page.route('**/api/v1/file/mount-blame**', async (route) => {
      await route.fulfill({
        status: 409,
        contentType: 'application/json',
        body: oldPinText,
      })
    })
    const oldPinRequests = recordApiRequests(page)
    await openFileView(
      page,
      genBServer.url,
      fixture.genB,
      `${MOUNT_A}/${SAME_PATH}`,
      'a_shared_b',
    )
    await page.locator('.mount-blame-open').click()
    const oldPinError = page.locator(
      '.mount-blame-typed-error.mount-blame-snapshot-mismatch',
    )
    await expect(oldPinError).toBeVisible()
    await expect(oldPinError).toHaveAttribute('data-error-code', 'snapshot_mismatch')
    await expect(oldPinError).toHaveAttribute('data-http-status', '409')
    await expect(oldPinError).toContainText(
      'no fallback to the current snapshot or single-repository',
    )
    expect(mountBlameRecords(oldPinRequests)).toHaveLength(1)
    expect(singleBlameRecords(oldPinRequests)).toHaveLength(0)
    await expect(page.locator('.mount-blame-line')).toHaveCount(0)
    await page.unroute('**/api/v1/file/mount-blame**')
  })

  test('real fixed A/B pins, rename evidence, malformed success rejection and delayed TCP response races', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    expect(serverB).toBeDefined()
    expect(serverBoth).toBeDefined()
    const serverAInst = serverA!
    const serverBInst = serverB!

    // Live repo advanced to C and dirtied after A/B were published; retained
    // fixed snapshots must not drift to live HEAD/worktree.
    expect(git(path.join(fixture.repo, MOUNT_A), ['rev-parse', 'HEAD'])).toBe(
      fixture.commitC,
    )
    expect(fixture.commitC).not.toBe(fixture.commitB)
    expect(
      git(path.join(fixture.repo, MOUNT_A), ['status', '--porcelain']),
    ).not.toBe('')

    // Fixed generation A remains intact and oracle-exact.
    const requestsA = recordApiRequests(page)
    await openFileView(
      page,
      serverAInst.url,
      fixture.genA,
      `${MOUNT_A}/${SAME_PATH}`,
      'a_shared',
    )
    await page.locator('.mount-blame-open').click()
    await expect(page.locator('.mount-blame-recorded-commit')).toHaveText(
      `Recorded commit: ${fixture.commitA}`,
    )
    const rowsA = page.locator('.mount-blame-line')
    await expectRowsMatchOracle(
      rowsA,
      blameOracle(
        path.join(fixture.repo, MOUNT_A),
        fixture.commitA,
        SAME_PATH,
        1,
        4,
      ),
    )
    await expect(page.locator('.cm-content')).not.toContainText(
      'DIRTY LIVE WORKTREE MUST NOT APPEAR',
    )
    expect(mountBlameRecords(requestsA)).toHaveLength(1)
    assertStrictMountBlameQuery(
      mountBlameRecords(requestsA)[0],
      fixture,
      fixture.genA,
      `${MOUNT_A}/${SAME_PATH}`,
      1,
      4,
    )

    // Fixed generation B: rename evidence preserves raw old source_path and
    // presents no fabricated workspace path/permalink/new-version link.
    const requestsB = recordApiRequests(page)
    await openFileView(
      page,
      serverBInst.url,
      fixture.genB,
      `${MOUNT_A}/${RENAME_NEW}`,
      'renamed_kept',
    )
    await page.locator('.mount-blame-open').click()
    const panelB = page.locator('.mount-blame-panel')
    await expect(panelB.locator('.mount-blame-recorded-commit')).toHaveText(
      `Recorded commit: ${fixture.commitB}`,
    )
    const renameOracle = blameOracle(
      path.join(fixture.repo, MOUNT_A),
      fixture.commitB,
      RENAME_NEW,
      1,
      2,
    )
    expect(renameOracle.some((line) => line.source_path === RENAME_OLD)).toBe(
      true,
    )
    await expectRowsMatchOracle(
      panelB.locator('.mount-blame-line'),
      renameOracle,
    )
    await expect(panelB.locator('.mount-blame-rename-note')).toBeVisible()
    await expect(panelB.locator('.mount-blame-rename-note')).toContainText(
      RENAME_OLD,
    )
    await expect(
      panelB.locator('.mount-blame-line-source').first(),
    ).toHaveText(RENAME_OLD)
    await expect(
      panelB.locator('.mount-blame-line-source').first(),
    ).not.toContainText(`${MOUNT_A}/`)
    await expect(panelB.locator('a')).toHaveCount(0)
    await expect(
      panelB.locator('.mount-blame-line a, .mount-blame-line button'),
    ).toHaveCount(0)
    expect(mountBlameRecords(requestsB)).toHaveLength(1)
    assertStrictMountBlameQuery(
      mountBlameRecords(requestsB)[0],
      fixture,
      fixture.genB,
      `${MOUNT_A}/${RENAME_NEW}`,
      1,
      2,
    )
    expect(singleBlameRecords(requestsB)).toHaveLength(0)

    // Malformed/mismatched real 200 success responses are rejected before
    // display with typed provenance detail codes and no fallback.
    const mutations: Array<{
      name: string
      detail: string
      mutate: (body: Record<string, unknown>) => void
    }> = [
      {
        name: 'snapshot_id',
        detail: 'snapshot_id_mismatch',
        mutate: (body) => {
          body.snapshot_id = 'other-snapshot'
        },
      },
      {
        name: 'mount',
        detail: 'mount_mismatch',
        mutate: (body) => {
          body.mount = MOUNT_A2
          body.recorded_commit = fixture.commitA2
        },
      },
      {
        name: 'project_name',
        detail: 'project_name_mismatch',
        mutate: (body) => {
          body.project_name = 'other/project'
        },
      },
      {
        name: 'workspace_path',
        detail: 'workspace_path_mismatch',
        mutate: (body) => {
          body.workspace_path = `${MOUNT_A}/src/other.c`
        },
      },
      {
        name: 'range',
        detail: 'range_mismatch',
        mutate: (body) => {
          body.start_line = 2
        },
      },
      {
        name: 'budget',
        detail: 'budget_invalid',
        mutate: (body) => {
          body.max_lines = 100
        },
      },
      {
        name: 'line-commit',
        detail: 'lines_invalid',
        mutate: (body) => {
          const lines = body.lines as Array<Record<string, unknown>>
          lines[0].commit = 'ABC'
        },
      },
      {
        name: 'output-bytes',
        detail: 'output_bytes_invalid',
        mutate: (body) => {
          body.output_bytes = 1
        },
      },
      {
        name: 'flags',
        detail: 'flags_invalid',
        mutate: (body) => {
          body.complete = true
          body.truncated = true
          body.incomplete_reasons = ['output_byte_limit_reached']
          body.output_bytes = 262144
        },
      },
      {
        name: 'attribution-note',
        detail: 'flags_invalid',
        mutate: (body) => {
          body.attribution_note = 'invented note'
        },
      },
      {
        name: 'extra-field',
        detail: 'malformed_success',
        mutate: (body) => {
          body.extra = 1
        },
      },
      {
        name: 'missing-field',
        detail: 'malformed_success',
        mutate: (body) => {
          delete body.recorded_commit
        },
      },
    ]
    for (const mutation of mutations) {
      await page.route('**/api/v1/file/mount-blame**', async (route) => {
        const response = await route.fetch()
        expect(response.status()).toBe(200)
        const body = (await response.json()) as Record<string, unknown>
        mutation.mutate(body)
        await route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify(body),
        })
      })
      const mutationRequests = recordApiRequests(page)
      await openFileView(
        page,
        serverAInst.url,
        fixture.genA,
        `${MOUNT_A}/${SAME_PATH}`,
        'a_shared',
      )
      await page.locator('.mount-blame-open').click()
      const error = page.locator('.mount-blame-provenance-unavailable')
      await expect(error, mutation.name).toBeVisible()
      await expect(error, mutation.name).toHaveAttribute(
        'data-detail-code',
        mutation.detail,
      )
      await expect(error, mutation.name).toHaveAttribute(
        'data-error-code',
        'mount_blame_provenance_unconfirmed',
      )
      await expect(page.locator('.mount-blame-line')).toHaveCount(0)
      await expect(page.locator('.mount-blame-complete')).toHaveCount(0)
      await expect(page.locator('.mount-blame-partial')).toHaveCount(0)
      expect(mountBlameRecords(mutationRequests)).toHaveLength(1)
      expect(singleBlameRecords(mutationRequests)).toHaveLength(0)
      await expect(page.locator('.cm-content')).toContainText('a_shared')
      await page.unroute('**/api/v1/file/mount-blame**')
    }

    // Delayed real TCP responses: stale file-switch/duplicate click, close,
    // same-name different-mount switch, and same-file range race.
    const gateRequests = recordApiRequests(page)
    const gates = new Map<string, ReturnType<typeof deferredGate>>()
    let holdPath: string | null = null
    let holdRange: string | null = null
    const routeHandler = async (route: import('@playwright/test').Route) => {
      const url = new URL(route.request().url())
      const requestedPath = url.searchParams.get('path') ?? ''
      const range = `${url.searchParams.get('start_line')}-${url.searchParams.get('end_line')}`
      const response = await route.fetch()
      const gate =
        holdPath === requestedPath &&
        (holdRange === null || holdRange === range)
          ? gates.get(`${requestedPath}:${range}`) ?? gates.get(requestedPath)
          : undefined
      if (gate) {
        gate.markStarted()
        await gate.promise
      }
      await route.fulfill({ response })
    }
    await page.route('**/api/v1/file/mount-blame**', routeHandler)

    const pathA = `${MOUNT_A}/${SAME_PATH}`
    const pathSecond = `${MOUNT_A}/${SECOND_PATH}`
    await openFileView(
      page,
      serverAInst.url,
      fixture.genA,
      pathA,
      'a_shared',
    )
    const gateA = deferredGate()
    gates.set(pathA, gateA)
    holdPath = pathA
    const beforeA = mountBlameRecords(gateRequests).length
    await page.locator('.mount-blame-open').click()
    await expect(page.locator('.mount-blame-loading')).toBeVisible()
    await gateA.started
    // Duplicate click while the same panel is loading sends no second request.
    await page.locator('.mount-blame-open').click()
    expect(mountBlameRecords(gateRequests)).toHaveLength(beforeA + 1)
    await page.locator('#filebar .file-link', { hasText: 'src' }).click()
    await expect(page.locator('.dir-row', { hasText: 'second.c' })).toBeVisible()
    await page.locator('.dir-row', { hasText: 'second.c' }).click()
    await expect(page.locator('#filebar')).toContainText('second.c')
    await expect(page.locator('.cm-content')).toContainText('a_second')
    const urlB = page.url()
    gateA.release()
    await page.waitForTimeout(150)
    await expect(page.locator('.mount-blame-panel')).toHaveCount(0)
    await expect(page.locator('.mount-blame-line')).toHaveCount(0)
    expect(page.url()).toBe(urlB)
    await expect(page.locator('.cm-content')).toContainText('a_second')
    expect(mountBlameRecords(gateRequests)).toHaveLength(beforeA + 1)

    // Back to A and open fresh; close while next request is pending does not
    // revive the panel when the late response arrives.
    holdPath = null
    await page.goBack()
    await expect(page.locator('.dir-row', { hasText: 'second.c' })).toBeVisible()
    await page.goBack()
    await expect(page.locator('#filebar')).toContainText('same.c')
    await page.locator('.mount-blame-open').click()
    await expect(page.locator('.mount-blame-line')).toHaveCount(4)
    const beforeClose = mountBlameRecords(gateRequests).length
    await page.locator('.mount-blame-close').click()
    await expect(page.locator('.mount-blame-panel')).toHaveCount(0)
    const gateClose = deferredGate()
    gates.set(pathA, gateClose)
    holdPath = pathA
    await page.locator('.mount-blame-open').click()
    await expect(page.locator('.mount-blame-loading')).toBeVisible()
    await gateClose.started
    await page.locator('.mount-blame-close').click()
    await expect(page.locator('.mount-blame-panel')).toHaveCount(0)
    gateClose.release()
    await page.waitForTimeout(150)
    await expect(page.locator('.mount-blame-panel')).toHaveCount(0)
    await expect(page.locator('.mount-blame-line')).toHaveCount(0)
    await expect(page.locator('.xref-empty')).toContainText(
      'Cross references appear here',
    )
    expect(mountBlameRecords(gateRequests)).toHaveLength(beforeClose + 1)

    // Same basename in a different mount: delayed a2/src/same.c must not
    // overwrite a/src/same.c reached through the normal sidebar tree.
    holdPath = null
    gates.clear()
    const pathA2 = `${MOUNT_A2}/${SAME_PATH}`
    await openFileView(
      page,
      serverAInst.url,
      fixture.genA,
      pathA2,
      'a2_shared',
    )
    const gateA2 = deferredGate()
    gates.set(pathA2, gateA2)
    holdPath = pathA2
    const beforeA2 = mountBlameRecords(gateRequests).length
    await page.locator('.mount-blame-open').click()
    await expect(page.locator('.mount-blame-loading')).toBeVisible()
    await gateA2.started
    await expect(
      page.locator('.tree-dir[data-tree-path="a"]'),
    ).toBeVisible()
    await page.locator('.tree-dir[data-tree-path="a"]').click()
    await expect(
      page.locator('.tree-dir[data-tree-path="a/src"]'),
    ).toBeVisible()
    await page.locator('.tree-dir[data-tree-path="a/src"]').click()
    await expect(
      page.locator('.tree-file[data-tree-path="a/src/same.c"]'),
    ).toBeVisible()
    await page.locator('.tree-file[data-tree-path="a/src/same.c"]').click()
    await expect(page.locator('#filebar')).toContainText('same.c')
    await expect(page.locator('.cm-content')).toContainText('a_shared')
    const urlAfterSwitch = page.url()
    gateA2.release()
    await page.waitForTimeout(150)
    await expect(page.locator('.mount-blame-panel')).toHaveCount(0)
    await expect(page.locator('.mount-blame-line')).toHaveCount(0)
    expect(page.url()).toBe(urlAfterSwitch)
    await expect(page.locator('.cm-content')).toContainText('a_shared')
    expect(mountBlameRecords(gateRequests)).toHaveLength(beforeA2 + 1)

    // Same-file range race: delay 2..4, submit 1..3, release old response.
    holdPath = null
    gates.clear()
    await openFileView(
      page,
      serverAInst.url,
      fixture.genA,
      pathA,
      'a_shared',
    )
    const gateRange = deferredGate()
    gates.set(`${pathA}:2-4`, gateRange)
    holdPath = pathA
    holdRange = '2-4'
    const beforeRange = mountBlameRecords(gateRequests).length
    await page.locator('.mount-blame-open').click()
    await expect(page.locator('.mount-blame-line')).toHaveCount(4)
    await page.locator('.mount-blame-start').fill('2')
    await page.locator('.mount-blame-end').fill('4')
    await page.locator('.mount-blame-submit').click()
    await expect(page.locator('.mount-blame-loading')).toBeVisible()
    await gateRange.started
    await page.locator('.mount-blame-start').fill('1')
    await page.locator('.mount-blame-end').fill('3')
    await page.locator('.mount-blame-submit').click()
    await expect(page.locator('.mount-blame-line')).toHaveCount(3)
    await expect(page.locator('.mount-blame-line').first()).toHaveAttribute(
      'data-line-number',
      '1',
    )
    await expect(page.locator('.mount-blame-range')).toContainText(
      'blame request lines 1–3',
    )
    gateRange.release()
    await page.waitForTimeout(150)
    await expect(page.locator('.mount-blame-line')).toHaveCount(3)
    await expect(page.locator('.mount-blame-line').first()).toHaveAttribute(
      'data-line-number',
      '1',
    )
    await expect(page.locator('.mount-blame-range')).toContainText(
      'blame request lines 1–3',
    )
    expect(mountBlameRecords(gateRequests)).toHaveLength(beforeRange + 3)
    const rangeRecords = mountBlameRecords(gateRequests).slice(beforeRange)
    expect(
      rangeRecords.map((record) => [
        record.url.searchParams.get('start_line'),
        record.url.searchParams.get('end_line'),
      ]),
    ).toEqual([
      ['1', '4'],
      ['2', '4'],
      ['1', '3'],
    ])
    await expect(page.locator('.cm-content')).toContainText('a_shared')
  })
})
