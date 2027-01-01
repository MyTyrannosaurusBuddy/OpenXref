import { expect, test, type Page } from '@playwright/test'
import { spawn, spawnSync, type ChildProcess } from 'node:child_process'
import fs from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'

// Issue #302 real Git A/B + actual TCP `xref serve` + real Chromium acceptance
// for Web exact-basename explicit mount selection. Every response used by the
// real flows comes from the real Rust HTTP server over local TCP; fixture
// rows/sizes are compared against raw `git ls-tree`/`git show`. Controlled
// Playwright route wrappers are explicitly labeled where used to simulate old
// servers or network latency; no whole-tree or Android17 performance claim is
// made (Android17 #280 remains blocked).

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
    path.join(
      root,
      'target',
      'release',
      process.platform === 'win32' ? 'xref.exe' : 'xref',
    ),
    path.join(
      root,
      'target',
      'debug',
      process.platform === 'win32' ? 'xref.exe' : 'xref',
    ),
  ].filter((value): value is string => Boolean(value))
  for (const candidate of candidates) {
    if (fs.existsSync(candidate)) return candidate
  }
  throw new Error(
    `xref binary not found; set XREF_BIN (tried ${candidates.join(', ')})`,
  )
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

function write(repo: string, rel: string, content: string) {
  const file = path.join(repo, rel)
  fs.mkdirSync(path.dirname(file), { recursive: true })
  fs.writeFileSync(file, content, 'utf8')
}

function commitAll(repo: string, message: string, timestamp?: string): string {
  git(repo, ['add', '-A'])
  if (timestamp) {
    const result = spawnSync(
      'git',
      ['-C', repo, 'commit', '-q', '-m', message],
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
      throw new Error(`git commit failed: ${result.stderr}`)
    }
  } else {
    git(repo, ['commit', '-q', '-m', message])
  }
  return git(repo, ['rev-parse', 'HEAD'])
}

function initGitMount(
  root: string,
  mount: string,
  branch: string,
  files: Record<string, string>,
  message: string,
  timestamp?: string,
): string {
  const mountDir = path.join(root, mount)
  fs.mkdirSync(mountDir, { recursive: true })
  for (const [rel, content] of Object.entries(files)) write(mountDir, rel, content)
  git(mountDir, ['init', '-q'])
  git(mountDir, ['config', 'user.email', 'web-basename-mount@example.test'])
  git(mountDir, ['config', 'user.name', 'Web Basename Mount Test'])
  git(mountDir, ['config', 'core.autocrlf', 'false'])
  git(mountDir, ['config', 'commit.gpgsign', 'false'])
  git(mountDir, ['symbolic-ref', 'HEAD', `refs/heads/${branch}`])
  return commitAll(mountDir, message, timestamp)
}

function initPlainGitRepo(
  root: string,
  files: Record<string, string>,
  message: string,
  timestamp: string,
): string {
  fs.mkdirSync(root, { recursive: true })
  for (const [rel, content] of Object.entries(files)) write(root, rel, content)
  git(root, ['init', '-q'])
  git(root, ['config', 'user.email', 'web-basename-mount@example.test'])
  git(root, ['config', 'user.name', 'Web Basename Mount Test'])
  git(root, ['config', 'core.autocrlf', 'false'])
  git(root, ['config', 'commit.gpgsign', 'false'])
  return commitAll(root, message, timestamp)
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
  repo: string,
  snapshot: string,
  staticDir: string,
): Promise<Server> {
  const port = await freePort()
  let output = ''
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

const MOUNT_PARENT = 'a'
const MOUNT_NESTED = 'a/tools'
const MOUNT_SIBLING = 'a2'
const MOUNT_OTHER = 'b'
const MOUNT_NO_GIT = 'vendor dir+50% 空格'
const MOUNT_UNICODE = 'z target+100% 中文 %2B 空格'
const UNICODE_BMP_MOUNT = 'z\uE000'
const UNICODE_SUPPLEMENTARY_MOUNT = 'z\u{10000}'
const ALL_MOUNTS = [
  MOUNT_PARENT,
  MOUNT_NESTED,
  MOUNT_SIBLING,
  MOUNT_OTHER,
  MOUNT_NO_GIT,
  MOUNT_UNICODE,
]
const PROJECT_NAME = 'shared/project'
const LITERAL = '重复 文件%_名.c'
const DUPLICATE_BASENAME = 'dup.c'

function compareUtf8(a: string, b: string): number {
  return Buffer.compare(Buffer.from(a, 'utf8'), Buffer.from(b, 'utf8'))
}

function ownerOf(pathValue: string): string | null {
  const matches = ALL_MOUNTS.filter(
    (mount) => pathValue === mount || pathValue.startsWith(`${mount}/`),
  )
  matches.sort((a, b) => b.length - a.length)
  return matches[0] ?? null
}

function binarySearchProbes(sortedMounts: string[], target: string): number {
  let lo = 0
  let hi = sortedMounts.length
  let probes = 0
  while (lo < hi) {
    const mid = lo + Math.floor((hi - lo) / 2)
    probes += 1
    const current = sortedMounts[mid]
    if (current < target) lo = mid + 1
    else if (current > target) hi = mid
    else return probes
  }
  return probes
}

function dupFiles(prefix: string, count = 25): Record<string, string> {
  const files: Record<string, string> = {}
  for (let i = 0; i < count; i += 1) {
    files[`d${String(i).padStart(2, '0')}/${DUPLICATE_BASENAME}`] =
      `int dup_${prefix}_${String(i).padStart(2, '0')} = ${i}; /* ${prefix}_dup_marker */\n`
  }
  return files
}

function exactFiles(basename: string, count: number): Record<string, string> {
  const files: Record<string, string> = {}
  for (let i = 0; i < count; i += 1) {
    files[`${basename}/d${String(i).padStart(2, '0')}/${basename}`] =
      `int exact_${basename}_${i} = ${i};\n`
  }
  return files
}

interface FileHit {
  path: string
  lang: string
  size: number
  mtime: number
}

interface BasenameResponse {
  snapshot_id: string
  basename: string
  limit: number
  files: FileHit[]
  truncated: boolean
  mount?: string
  work?: Record<string, unknown>
}

async function httpBasename(
  serverUrl: string,
  snapshot: string,
  basename: string,
  mount?: string,
): Promise<{ status: number; body: BasenameResponse }> {
  const url =
    `${serverUrl}/api/v1/files/basename?snapshot_id=${encodeURIComponent(snapshot)}&basename=${encodeURIComponent(basename)}` +
    (mount !== undefined ? `&mount=${encodeURIComponent(mount)}` : '')
  const response = await fetch(url)
  return {
    status: response.status,
    body: (await response.json()) as BasenameResponse,
  }
}

interface RawGitRow {
  path: string
  size: number
}

function rawGitRows(mountDir: string, commit: string, mount: string): RawGitRow[] {
  const output = git(mountDir, [
    '-c',
    'core.quotepath=false',
    'ls-tree',
    '-r',
    '--long',
    '--full-tree',
    commit,
  ])
  const rows: RawGitRow[] = []
  for (const line of output.split(/\r?\n/)) {
    if (!line) continue
    const tab = line.indexOf('\t')
    if (tab < 0) continue
    const meta = line.slice(0, tab).trim().split(/\s+/)
    const rel = line.slice(tab + 1)
    const size = Number(meta[3])
    rows.push({ path: `${mount}/${rel}`, size })
  }
  rows.sort((a, b) => compareUtf8(a.path, b.path))
  return rows
}

function rawBasenameRows(
  mountDir: string,
  commit: string,
  mount: string,
  basename: string,
): RawGitRow[] {
  return rawGitRows(mountDir, commit, mount).filter(
    (row) => row.path.split('/').pop() === basename,
  )
}

interface FixtureState {
  tempRoot: string
  repo: string
  index: string
  subsetIndex: string
  plainRoot: string
  plainIndex: string
  unicodeSubsetRepo: string
  unicodeSubsetIndex: string
  genA: string
  genB: string
  genSubset: string
  genPlain: string
  genUnicodeSubset: string
  targetCommitA: string
  targetCommitB: string
  parentCommit: string
  nestedCommit: string
}

function buildFixture(binary: string): FixtureState {
  const tempRoot = fs.mkdtempSync(
    path.join(os.tmpdir(), 'openxref-web-basename-mount-real-'),
  )
  const repo = path.join(tempRoot, 'repo')
  const index = path.join(tempRoot, 'index')
  fs.mkdirSync(repo, { recursive: true })
  fs.mkdirSync(path.join(repo, '.repo'), { recursive: true })
  write(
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
  const parentFiles = {
    ...dupFiles('parent'),
    'src/shared.c':
      'int shared_parent(void) { return 11; } /* parent_marker shared_marker */\n',
    [LITERAL]: 'int literal_parent(void) { return 1; }\n',
    'src/full_scope.c':
      'int full_scope_parent(void) { return 1; } /* parent_scope_marker */\n',
  }
  const parentInitial = initGitMount(
    repo,
    MOUNT_PARENT,
    'actual-a',
    parentFiles,
    'parent initial',
    '1700000100',
  )
  const nestedFiles = {
    ...dupFiles('nested'),
    'src/shared.c':
      'int shared_nested(void) { return 21; } /* nested_marker shared_marker */\n',
    'src/full_scope.c':
      'int full_scope_nested(void) { return 2; } /* nested_scope_marker */\n',
  }
  const nestedCommit = initGitMount(
    repo,
    MOUNT_NESTED,
    'actual-tools',
    nestedFiles,
    'nested initial',
    '1700000101',
  )
  git(path.join(repo, MOUNT_PARENT), ['add', 'tools'])
  const parentCommit = commitAll(
    path.join(repo, MOUNT_PARENT),
    'record nested gitlink',
    '1700000102',
  )
  void parentInitial
  initGitMount(
    repo,
    MOUNT_SIBLING,
    'actual-a2',
    {
      ...dupFiles('sibling', 3),
      'src/shared.c':
        'int shared_sibling(void) { return 31; } /* sibling_marker shared_marker */\n',
      'src/near.c': 'int near_sibling = 1; /* near_only */\n',
    },
    'sibling initial',
    '1700000103',
  )
  initGitMount(
    repo,
    MOUNT_OTHER,
    'actual-b',
    {
      ...dupFiles('other', 3),
      'src/shared.c':
        'int shared_other(void) { return 41; } /* other_marker shared_marker */\n',
      'src/full_scope.c':
        'int full_scope_other(void) { return 4; } /* other_scope_marker */\n',
    },
    'other initial',
    '1700000104',
  )
  const targetFilesA = {
    ...dupFiles('target'),
    ...exactFiles('exact19.c', 19),
    ...exactFiles('exact20.c', 20),
    ...exactFiles('exact21.c', 21),
    'src/shared.c':
      'int shared_target(void) { return 51; } /* target_marker shared_marker */\n',
    'src/target_only.c':
      'int target_only_A(void) { return 101; } /* target_only_A_marker */\n',
    'src/removed_in_b.c': 'int removed_in_b(void) { return 102; }\n',
    [LITERAL]: 'int literal_target(void) { return 2; }\n',
    'lit/café.c': 'int nfc_target(void) { return 3; }\n',
    'lit/cafe\u0301.c': 'int nfd_target(void) { return 4; }\n',
    'lit/space name+plus%2B.c': 'int space_plus_target(void) { return 5; }\n',
    'src/full_scope.c':
      'int full_scope_target(void) { return 5; } /* target_scope_marker */\n',
  }
  const targetCommitA = initGitMount(
    repo,
    MOUNT_UNICODE,
    'actual-target',
    targetFilesA,
    'target initial A',
    '1700000105',
  )
  write(
    repo,
    `${MOUNT_NO_GIT}/src/shared.c`,
    'int shared_no_git(void) { return 61; } /* no_git_marker shared_marker */\n',
  )
  write(repo, `${MOUNT_NO_GIT}/d00/${DUPLICATE_BASENAME}`, 'int nogit_dup;\n')
  write(repo, `${MOUNT_NO_GIT}/src/no_git_only.c`, 'int no_git_only;\n')
  write(repo, 'loose.c', 'int loose_root(void) { return 62; }\n')

  runChecked(binary, ['index', repo, '-o', index])
  const genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

  const targetDir = path.join(repo, MOUNT_UNICODE)
  write(
    targetDir,
    'src/target_only.c',
    'int target_only_B(void) { return 201; } /* target_only_B_marker extra bytes */\n',
  )
  write(targetDir, 'src/b_only.c', 'int b_only(void) { return 202; }\n')
  fs.rmSync(path.join(targetDir, 'src/removed_in_b.c'))
  const targetCommitB = commitAll(targetDir, 'target generation B', '1700000300')
  runChecked(binary, ['index', repo, '-o', index])
  const genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
  expect(genB).not.toBe(genA)

  // Fixed subset generation (nested + special target) before live dirt.
  const subsetIndex = path.join(tempRoot, 'index-subset')
  runChecked(binary, [
    'index',
    repo,
    '-o',
    subsetIndex,
    '--mount',
    MOUNT_NESTED,
    '--mount',
    MOUNT_UNICODE,
  ])
  const genSubset = fs
    .readFileSync(path.join(subsetIndex, 'CURRENT'), 'utf8')
    .trim()

  // Plain single-repository snapshot (legacy/plain workspace, no mount catalog).
  const plainRoot = path.join(tempRoot, 'plain')
  initPlainGitRepo(
    plainRoot,
    {
      'src/main.c': 'int plain_main(void) { return 1; } /* plain_marker */\n',
      'src/plain_extra.c': 'int plain_extra(void) { return 2; }\n',
    },
    'plain initial',
    '1700000400',
  )
  const plainIndex = path.join(tempRoot, 'index-plain')
  runChecked(binary, ['index', plainRoot, '-o', plainIndex])
  const genPlain = fs
    .readFileSync(path.join(plainIndex, 'CURRENT'), 'utf8')
    .trim()

  // Unicode BMP U+E000 before supplementary U+10000 (UTF-8 byte order).
  const unicodeSubsetRepo = path.join(tempRoot, 'unicode-subset-repo')
  write(
    unicodeSubsetRepo,
    '.repo/manifest.xml',
    [
      '<manifest>',
      `  <project name="${PROJECT_NAME}" path="${UNICODE_BMP_MOUNT}" revision="declared/bmp"/>`,
      `  <project name="${PROJECT_NAME}" path="${UNICODE_SUPPLEMENTARY_MOUNT}" revision="declared/supp"/>`,
      '</manifest>',
      '',
    ].join('\n'),
  )
  initGitMount(
    unicodeSubsetRepo,
    UNICODE_BMP_MOUNT,
    'actual-bmp',
    {
      'src/uni.c': 'int bmp_only(void) { return 1; }\n',
      'd00/dup.c': 'int bmp_dup0;\n',
      'd01/dup.c': 'int bmp_dup1;\n',
    },
    'bmp unicode mount',
    '1700000500',
  )
  initGitMount(
    unicodeSubsetRepo,
    UNICODE_SUPPLEMENTARY_MOUNT,
    'actual-supp',
    {
      'src/uni.c': 'int supp_only(void) { return 2; }\n',
      'd00/dup.c': 'int supp_dup0;\n',
      'd01/dup.c': 'int supp_dup1;\n',
    },
    'supplementary unicode mount',
    '1700000501',
  )
  const unicodeSubsetIndex = path.join(tempRoot, 'index-unicode-subset')
  runChecked(binary, [
    'index',
    unicodeSubsetRepo,
    '-o',
    unicodeSubsetIndex,
    '--mount',
    UNICODE_BMP_MOUNT,
    '--mount',
    UNICODE_SUPPLEMENTARY_MOUNT,
  ])
  const genUnicodeSubset = fs
    .readFileSync(path.join(unicodeSubsetIndex, 'CURRENT'), 'utf8')
    .trim()

  // Dirty live worktree after all fixed generations: must never leak.
  write(targetDir, 'src/dirty_only.c', 'int dirty_only(void) { return 999; }\n')
  write(
    targetDir,
    'src/target_only.c',
    'int target_only_DIRTY_WORKTREE_should_not_be_served(void) { return 999; }\n',
  )

  return {
    tempRoot,
    repo,
    index,
    subsetIndex,
    plainRoot,
    plainIndex,
    unicodeSubsetRepo,
    unicodeSubsetIndex,
    genA,
    genB,
    genSubset,
    genPlain,
    genUnicodeSubset,
    targetCommitA,
    targetCommitB,
    parentCommit,
    nestedCommit,
  }
}

interface ApiRecord {
  url: URL
  rawUrl: string
}

function recordApiRequests(page: Page): ApiRecord[] {
  const out: ApiRecord[] = []
  page.on('request', (request) => {
    const rawUrl = request.url()
    const url = new URL(rawUrl)
    const p = url.pathname.replace(/^\/openxref/, '')
    if (!p.startsWith('/api/v1/')) return
    out.push({ url, rawUrl })
  })
  return out
}

function apiPath(record: ApiRecord): string {
  return record.url.pathname.replace(/^\/openxref/, '')
}

function recordsOf(records: ApiRecord[], pathValue: string): ApiRecord[] {
  return records.filter((record) => apiPath(record) === pathValue)
}

function deferredGate(): { promise: Promise<void>; release: () => void } {
  let release!: () => void
  const promise = new Promise<void>((resolve) => {
    release = resolve
  })
  return { promise, release }
}

test.describe.serial('real Git/TCP/Chromium Web exact-basename explicit mount selector (#302)', () => {
  let fixture: FixtureState
  let binary = ''
  let staticDir = ''
  let serverA: Server | undefined
  let serverB: Server | undefined
  let serverSubset: Server | undefined
  let serverPlain: Server | undefined
  let serverUnicodeSubset: Server | undefined
  let serverUnsupported: Server | undefined

  test.beforeAll(async () => {
    binary = binaryPath()
    staticDir = path.join(repoRoot(), 'web', 'dist')
    if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
      throw new Error(
        `missing built web UI at ${staticDir}; run npm run build in web/ first`,
      )
    }
    fixture = buildFixture(binary)
    const unsupportedIndex = path.join(fixture.tempRoot, 'index-unsupported')
    fs.cpSync(fixture.index, unsupportedIndex, { recursive: true })
    const manifestPath = path.join(
      unsupportedIndex,
      'generations',
      fixture.genB,
      'manifest.json',
    )
    const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8')) as {
      workspace_repositories: Record<string, unknown>
    }
    manifest.workspace_repositories.unexpected_internal_field = true
    fs.writeFileSync(manifestPath, JSON.stringify(manifest, null, 2), 'utf8')
    serverA = await startServer(
      binary,
      fixture.index,
      fixture.repo,
      fixture.genA,
      staticDir,
    )
    serverB = await startServer(
      binary,
      fixture.index,
      fixture.repo,
      fixture.genB,
      staticDir,
    )
    serverSubset = await startServer(
      binary,
      fixture.subsetIndex,
      fixture.repo,
      fixture.genSubset,
      staticDir,
    )
    serverPlain = await startServer(
      binary,
      fixture.plainIndex,
      fixture.plainRoot,
      fixture.genPlain,
      staticDir,
    )
    serverUnicodeSubset = await startServer(
      binary,
      fixture.unicodeSubsetIndex,
      fixture.unicodeSubsetRepo,
      fixture.genUnicodeSubset,
      staticDir,
    )
    serverUnsupported = await startServer(
      binary,
      unsupportedIndex,
      fixture.repo,
      fixture.genB,
      staticDir,
    )
  })

  test.afterAll(async () => {
    await stopServer(serverA?.child)
    await stopServer(serverB?.child)
    await stopServer(serverSubset?.child)
    await stopServer(serverPlain?.child)
    await stopServer(serverUnicodeSubset?.child)
    await stopServer(serverUnsupported?.child)
    if (fixture?.tempRoot) {
      fs.rmSync(fixture.tempRoot, { recursive: true, force: true })
    }
  })

  test('real multi-mount HTTP/UI oracle: global K pressure, scoped K/truncation/no-hit, literal encoding, click/keyboard/URL/Back and dirty pin isolation', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    expect(serverB).toBeDefined()
    const targetDir = path.join(fixture.repo, MOUNT_UNICODE)

    // Independent HTTP 7-field responses + raw Git path/size oracle.
    const global = await httpBasename(serverB!.url, fixture.genB, DUPLICATE_BASENAME)
    expect(global.status).toBe(200)
    expect(Object.keys(global.body).sort()).toEqual([
      'basename',
      'files',
      'limit',
      'snapshot_id',
      'truncated',
    ])
    expect(global.body.files).toHaveLength(20)
    expect(global.body.files.every((file) => ownerOf(file.path) === MOUNT_PARENT)).toBe(
      true,
    )

    const scoped = await httpBasename(
      serverB!.url,
      fixture.genB,
      DUPLICATE_BASENAME,
      MOUNT_UNICODE,
    )
    expect(scoped.status).toBe(200)
    expect(Object.keys(scoped.body).sort()).toEqual([
      'basename',
      'files',
      'limit',
      'mount',
      'snapshot_id',
      'truncated',
      'work',
    ])
    expect(scoped.body.snapshot_id).toBe(fixture.genB)
    expect(scoped.body.mount).toBe(MOUNT_UNICODE)
    expect(scoped.body.basename).toBe(DUPLICATE_BASENAME)
    expect(scoped.body.limit).toBe(20)
    expect(scoped.body.files).toHaveLength(20)
    expect(scoped.body.truncated).toBe(true)
    const expectedProbes = binarySearchProbes(
      [...ALL_MOUNTS].sort(compareUtf8),
      MOUNT_UNICODE,
    )
    expect(expectedProbes).toBeGreaterThan(0)
    expect(scoped.body.work).toEqual({
      algorithm: 'sorted_basename_mount_bucket_lookup',
      selector_validation_probes: expectedProbes,
      mount_scope_lookups: 1,
      bucket_lookups: 1,
      ownership_checks: 0,
      candidate_entries_accessed: 21,
      path_comparisons: 0,
      entries_returned: 20,
    })
    const rawDupB = rawBasenameRows(
      targetDir,
      fixture.targetCommitB,
      MOUNT_UNICODE,
      DUPLICATE_BASENAME,
    )
    expect(rawDupB).toHaveLength(25)
    expect(
      scoped.body.files.map((file) => ({ path: file.path, size: file.size })),
    ).toEqual(rawDupB.slice(0, 20))
    expect(scoped.body.files.every((file) => ownerOf(file.path) === MOUNT_UNICODE)).toBe(
      true,
    )
    expect(scoped.body.files.every((file) => typeof file.lang === 'string')).toBe(
      true,
    )

    // Exact K / K+1 / K-1 / no-hit semantics and probes preserved.
    for (const [basename, count, truncated, accessed] of [
      ['exact19.c', 19, false, 19],
      ['exact20.c', 20, false, 20],
      ['exact21.c', 20, true, 21],
    ] as const) {
      const response = await httpBasename(
        serverB!.url,
        fixture.genB,
        basename,
        MOUNT_UNICODE,
      )
      expect(response.status).toBe(200)
      expect(response.body.files).toHaveLength(count)
      expect(response.body.truncated).toBe(truncated)
      expect(response.body.work?.candidate_entries_accessed).toBe(accessed)
      expect(response.body.work?.entries_returned).toBe(count)
      expect(response.body.work?.selector_validation_probes).toBe(expectedProbes)
      const raw = rawBasenameRows(
        targetDir,
        fixture.targetCommitB,
        MOUNT_UNICODE,
        basename,
      )
      expect(
        response.body.files.map((file) => ({ path: file.path, size: file.size })),
      ).toEqual(raw.slice(0, count))
    }
    const noHit = await httpBasename(
      serverB!.url,
      fixture.genB,
      'no_such_basename.c',
      MOUNT_UNICODE,
    )
    expect(noHit.status).toBe(200)
    expect(noHit.body.files).toEqual([])
    expect(noHit.body.truncated).toBe(false)
    expect(noHit.body.work).toMatchObject({
      selector_validation_probes: expectedProbes,
      candidate_entries_accessed: 0,
      entries_returned: 0,
    })

    // Real literal Unicode/space/%/_/NFC/NFD and special mount encoding over
    // actual HTTP matches raw Git sizes.
    for (const [basename, rel] of [
      [LITERAL, LITERAL],
      ['café.c', 'lit/café.c'],
      ['cafe\u0301.c', 'lit/cafe\u0301.c'],
      ['space name+plus%2B.c', 'lit/space name+plus%2B.c'],
    ] as const) {
      const response = await httpBasename(
        serverB!.url,
        fixture.genB,
        basename,
        MOUNT_UNICODE,
      )
      expect(response.status).toBe(200)
      expect(response.body.mount).toBe(MOUNT_UNICODE)
      expect(response.body.basename).toBe(basename)
      expect(response.body.files.map((file) => file.path)).toEqual([
        `${MOUNT_UNICODE}/${rel}`,
      ])
      const raw = rawBasenameRows(
        targetDir,
        fixture.targetCommitB,
        MOUNT_UNICODE,
        basename,
      )
      expect(response.body.files[0].size).toBe(raw[0].size)
    }
    const noGit = await httpBasename(
      serverB!.url,
      fixture.genB,
      'shared.c',
      MOUNT_NO_GIT,
    )
    expect(noGit.status).toBe(200)
    expect(noGit.body.files.map((file) => file.path)).toEqual([
      `${MOUNT_NO_GIT}/src/shared.c`,
    ])

    // Browser real TCP + Chromium flows.
    const records = recordApiRequests(page)
    await page.goto(
      `${serverB!.url}/?q=${encodeURIComponent(DUPLICATE_BASENAME)}&mode=basename`,
    )
    await expect(page.locator('#search-mode')).toHaveValue('basename')
    await expect(page.locator('.basename-hit')).toHaveCount(20)
    await expect(page.locator('.basename-hit .tx')).toHaveText(
      global.body.files.map((file) => file.path),
    )
    await expect(page.locator('.basename-scope')).toHaveCount(0)
    await expect(page.locator('#search-mount')).toBeVisible()
    let basenameReqs = recordsOf(records, '/api/v1/files/basename')
    expect(basenameReqs).toHaveLength(1)
    expect([...basenameReqs[0].url.searchParams.keys()].sort()).toEqual([
      'basename',
      'snapshot_id',
    ])
    expect(basenameReqs[0].url.searchParams.has('mount')).toBe(false)

    // Explicit mount selection: global K was filled by a, scoped target still
    // returns its full real Top-K with exact mount/pin and once encoding.
    await page.locator('#search-mount').selectOption(MOUNT_UNICODE)
    await expect(page.locator('.basename-hit .tx')).toHaveText(
      scoped.body.files.map((file) => file.path),
    )
    await expect(page.locator('.basename-scope')).toContainText(
      `Exact filename scope: ${MOUNT_UNICODE}`,
    )
    await expect(page.locator('.basename-scope')).toHaveAttribute(
      'data-mount',
      MOUNT_UNICODE,
    )
    await expect(page.locator('.basename-truncated')).toBeVisible()
    await expect(page.locator('.basename-truncated')).toContainText(
      'no Load more',
    )
    await expect(page.locator('.search-more')).toHaveCount(0)
    basenameReqs = recordsOf(records, '/api/v1/files/basename')
    expect(basenameReqs).toHaveLength(2)
    const scopedReq = basenameReqs[1]
    expect([...scopedReq.url.searchParams.keys()].sort()).toEqual([
      'basename',
      'mount',
      'snapshot_id',
    ])
    expect(scopedReq.url.searchParams.get('mount')).toBe(MOUNT_UNICODE)
    expect(scopedReq.url.searchParams.get('snapshot_id')).toBe(fixture.genB)
    expect(scopedReq.url.searchParams.get('basename')).toBe(DUPLICATE_BASENAME)
    expect(scopedReq.rawUrl).toContain(
      `mount=${encodeURIComponent(MOUNT_UNICODE)}`,
    )
    expect(scopedReq.rawUrl).not.toContain(
      encodeURIComponent(encodeURIComponent(MOUNT_UNICODE)),
    )
    let pageUrl = new URL(page.url())
    expect(pageUrl.searchParams.get('q')).toBe(DUPLICATE_BASENAME)
    expect(pageUrl.searchParams.get('mode')).toBe('basename')
    expect(pageUrl.searchParams.get('mount')).toBe(MOUNT_UNICODE)
    expect(pageUrl.searchParams.get('snapshot_id')).toBe(fixture.genB)
    // No request ever carried cookies or extra search requests.
    expect(
      basenameReqs.every((req) => req.url.searchParams.has('basename')),
    ).toBe(true)
    expect(recordsOf(records, '/api/v1/search')).toHaveLength(0)

    // Keyboard ArrowDown/Tab/Enter opens the verified row with response pin;
    // Back restores the verified scoped URL/results, click opens too.
    await page.locator('#search').focus()
    await page.keyboard.press('ArrowDown')
    await expect(page.locator('.basename-hit').nth(0)).toBeFocused()
    await page.keyboard.press('Tab')
    await expect(page.locator('.basename-hit').nth(1)).toBeFocused()
    await page.keyboard.press('Enter')
    await expect(page.locator('#filebar')).toContainText(
      scoped.body.files[1].path,
    )
    await expect(page.locator('#editor')).toBeVisible()
    const openedPath = scoped.body.files[1].path
    expect(
      recordsOf(records, '/api/v1/file').some(
        (req) =>
          req.url.searchParams.get('path') === openedPath &&
          req.url.searchParams.get('snapshot_id') === fixture.genB,
      ),
    ).toBe(true)
    await page.goBack()
    await expect(page.locator('.basename-hit .tx')).toHaveText(
      scoped.body.files.map((file) => file.path),
    )
    await expect(page.locator('.basename-scope')).toContainText(MOUNT_UNICODE)
    await expect
      .poll(() => recordsOf(records, '/api/v1/files/basename').length)
      .toBe(3)
    expect(
      recordsOf(records, '/api/v1/files/basename')
        .at(-1)!
        .url.searchParams.get('mount'),
    ).toBe(MOUNT_UNICODE)
    pageUrl = new URL(page.url())
    expect(pageUrl.searchParams.get('mount')).toBe(MOUNT_UNICODE)
    expect(pageUrl.searchParams.get('snapshot_id')).toBe(fixture.genB)
    await page.locator('.basename-hit').first().click()
    await expect(page.locator('#filebar')).toContainText(scoped.body.files[0].path)
    await page.goBack()
    await expect(page.locator('.basename-hit .tx')).toHaveText(
      scoped.body.files.map((file) => file.path),
    )

    // Literal Unicode/space/%/_/NFC/NFD in scoped UI: send literal basename
    // once encoded with mount unchanged and exact pin.
    for (const [basename, expectedPath] of [
      [LITERAL, `${MOUNT_UNICODE}/${LITERAL}`],
      ['café.c', `${MOUNT_UNICODE}/lit/café.c`],
      ['cafe\u0301.c', `${MOUNT_UNICODE}/lit/cafe\u0301.c`],
      ['space name+plus%2B.c', `${MOUNT_UNICODE}/lit/space name+plus%2B.c`],
    ] as const) {
      await page.locator('#search').fill(basename)
      await page.locator('#search').press('Enter')
      await expect(page.locator('.basename-hit .tx')).toHaveText([expectedPath])
      const req = recordsOf(records, '/api/v1/files/basename').at(-1)!
      expect(req.url.searchParams.get('basename')).toBe(basename)
      expect(req.url.searchParams.get('mount')).toBe(MOUNT_UNICODE)
      expect(req.url.searchParams.get('snapshot_id')).toBe(fixture.genB)
      expect(req.rawUrl).toContain(
        `basename=${encodeURIComponent(basename)}&mount=${encodeURIComponent(MOUNT_UNICODE)}`,
      )
      expect(req.rawUrl).not.toContain('%2525')
    }

    // Literal K/truncation/no-hit through UI.
    await page.locator('#search').fill('exact20.c')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.basename-hit')).toHaveCount(20)
    await expect(page.locator('.basename-truncated')).toHaveCount(0)
    await page.locator('#search').fill('exact21.c')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.basename-hit')).toHaveCount(20)
    await expect(page.locator('.basename-truncated')).toBeVisible()
    await page.locator('#search').fill('no_such_basename.c')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.basename-hit')).toHaveCount(0)
    await expect(page.locator('.basename-mount-empty')).toContainText(
      `in mount ${MOUNT_UNICODE}`,
    )
    await expect(page.locator('.basename-mount-empty')).toContainText(
      'not a complete workspace no-match',
    )

    // Dirty live worktree never leaks into the fixed generation.
    await page.goto(
      `${serverB!.url}/?q=dirty_only.c&mode=basename&snapshot_id=${encodeURIComponent(fixture.genB)}&mount=${encodeURIComponent(MOUNT_UNICODE)}`,
    )
    await expect(page.locator('.basename-hit')).toHaveCount(0)
    await expect(page.locator('.basename-mount-empty')).toContainText(
      MOUNT_UNICODE,
    )
    const dirtyHttp = await httpBasename(
      serverB!.url,
      fixture.genB,
      'dirty_only.c',
      MOUNT_UNICODE,
    )
    expect(dirtyHttp.status).toBe(200)
    expect(dirtyHttp.body.files).toEqual([])
    // Captured B size still matches raw Git B, not the dirty worktree file.
    const targetBHttp = await httpBasename(
      serverB!.url,
      fixture.genB,
      'target_only.c',
      MOUNT_UNICODE,
    )
    const rawB = rawBasenameRows(
      targetDir,
      fixture.targetCommitB,
      MOUNT_UNICODE,
      'target_only.c',
    )
    expect(targetBHttp.body.files[0].size).toBe(rawB[0].size)

    // A/B fixed pin isolation and unavailable old pin fail closed with zero
    // scoped basename requests until explicit action.
    const httpA = await httpBasename(
      serverA!.url,
      fixture.genA,
      'removed_in_b.c',
      MOUNT_UNICODE,
    )
    expect(httpA.status).toBe(200)
    expect(httpA.body.files.map((file) => file.path)).toEqual([
      `${MOUNT_UNICODE}/src/removed_in_b.c`,
    ])
    const removedOnB = await httpBasename(
      serverB!.url,
      fixture.genB,
      'removed_in_b.c',
      MOUNT_UNICODE,
    )
    expect(removedOnB.body.files).toEqual([])
    await page.goto(
      `${serverA!.url}/?q=removed_in_b.c&mode=basename&snapshot_id=${encodeURIComponent(fixture.genA)}&mount=${encodeURIComponent(MOUNT_UNICODE)}`,
    )
    await expect(page.locator('.basename-hit .tx')).toHaveText([
      `${MOUNT_UNICODE}/src/removed_in_b.c`,
    ])
    await expect(page.locator('.basename-scope')).toContainText(MOUNT_UNICODE)
    const oldPinPage = await page.context().newPage()
    const oldPinRecords = recordApiRequests(oldPinPage)
    await oldPinPage.goto(
      `${serverB!.url}/?q=target_only.c&mode=basename&snapshot_id=${encodeURIComponent(fixture.genA)}&mount=${encodeURIComponent(MOUNT_UNICODE)}`,
    )
    const prompt = oldPinPage.locator('.basename-mount-unavailable')
    await expect(prompt).toBeVisible()
    await expect(prompt).toContainText(fixture.genA)
    await expect(prompt).toContainText(fixture.genB)
    await expect(oldPinPage.locator('#stats')).toContainText(
      'Pinned snapshot unavailable',
    )
    await oldPinPage.waitForTimeout(150)
    expect(recordsOf(oldPinRecords, '/api/v1/files/basename')).toHaveLength(0)
    await oldPinPage.locator('#search').focus()
    await oldPinPage.locator('#search').press('Enter')
    await oldPinPage.waitForTimeout(120)
    expect(recordsOf(oldPinRecords, '/api/v1/files/basename')).toHaveLength(0)
    await expect(oldPinPage.locator('.basename-hit')).toHaveCount(0)
    expect(new URL(oldPinPage.url()).searchParams.get('mount')).toBe(
      MOUNT_UNICODE,
    )
    expect(new URL(oldPinPage.url()).searchParams.get('snapshot_id')).toBe(
      fixture.genA,
    )
    await oldPinPage.close()
  })

  test('real subset/Unicode-subset/plain/unsupported servers validate catalog+selection and fail closed with explicit lifecycle', async ({
    page,
  }) => {
    expect(serverSubset).toBeDefined()
    expect(serverUnicodeSubset).toBeDefined()
    expect(serverPlain).toBeDefined()
    expect(serverUnsupported).toBeDefined()

    // Subset server: only captured mounts offered; nested scoped search works
    // with real double selector probes; uncaptured parent fails closed.
    const wsSubset = (await (
      await fetch(
        `${serverSubset!.url}/api/v1/workspace?snapshot_id=${encodeURIComponent(fixture.genSubset)}`,
      )
    ).json()) as {
      snapshot_id: string
      repositories: Array<{ mount: string }>
      selection: { selected_mounts: string[] } | null
    }
    expect(wsSubset.selection?.selected_mounts).toEqual([
      MOUNT_NESTED,
      MOUNT_UNICODE,
    ])
    expect(wsSubset.repositories.map((repo) => repo.mount)).toEqual([
      MOUNT_NESTED,
      MOUNT_UNICODE,
    ])
    const subsetRecords = recordApiRequests(page)
    await page.goto(
      `${serverSubset!.url}/?q=${encodeURIComponent(DUPLICATE_BASENAME)}&mode=basename&snapshot_id=${encodeURIComponent(fixture.genSubset)}&mount=${encodeURIComponent(MOUNT_NESTED)}`,
    )
    await expect(page.locator('#search-mode')).toHaveValue('basename')
    await expect(page.locator('.basename-scope')).toContainText(MOUNT_NESTED)
    await expect(page.locator('.basename-hit')).toHaveCount(20)
    await expect(page.locator('.basename-truncated')).toBeVisible()
    const subsetReq = recordsOf(subsetRecords, '/api/v1/files/basename').at(-1)!
    expect(subsetReq.url.searchParams.get('mount')).toBe(MOUNT_NESTED)
    expect(subsetReq.url.searchParams.get('snapshot_id')).toBe(
      fixture.genSubset,
    )
    const subsetMountsSorted = [MOUNT_NESTED, MOUNT_UNICODE].sort(compareUtf8)
    const subsetProbes =
      binarySearchProbes(subsetMountsSorted, MOUNT_NESTED) * 2
    const subsetHttp = await httpBasename(
      serverSubset!.url,
      fixture.genSubset,
      DUPLICATE_BASENAME,
      MOUNT_NESTED,
    )
    expect(subsetHttp.body.work?.selector_validation_probes).toBe(
      subsetProbes,
    )
    expect(subsetHttp.body.work?.selector_validation_probes).toBeGreaterThan(0)
    const optionValues = await page
      .locator('#search-mount option')
      .evaluateAll((els) =>
        (els as HTMLOptionElement[]).map((el) => el.value),
      )
    expect(optionValues).toEqual(['', MOUNT_NESTED, MOUNT_UNICODE])

    // Uncaptured mount in real subset => explicit unresolved, zero requests.
    const uncaptured = await page.context().newPage()
    const uncapturedRecords = recordApiRequests(uncaptured)
    await uncaptured.goto(
      `${serverSubset!.url}/?q=${encodeURIComponent(DUPLICATE_BASENAME)}&mode=basename&snapshot_id=${encodeURIComponent(fixture.genSubset)}&mount=${encodeURIComponent(MOUNT_PARENT)}`,
    )
    const subsetPrompt = uncaptured.locator('.basename-mount-unavailable')
    await expect(subsetPrompt).toBeVisible()
    await expect(subsetPrompt).toContainText('not in the captured')
    await uncaptured.waitForTimeout(120)
    expect(recordsOf(uncapturedRecords, '/api/v1/files/basename')).toHaveLength(0)
    await uncaptured.locator('#search').focus()
    await uncaptured.locator('#search').press('Enter')
    await uncaptured.waitForTimeout(120)
    expect(recordsOf(uncapturedRecords, '/api/v1/files/basename')).toHaveLength(0)
    await subsetPrompt.locator('.basename-mount-unavailable-clear').click()
    await expect(uncaptured.locator('.basename-hit')).toHaveCount(20)
    await expect(uncaptured.locator('.basename-scope')).toHaveCount(0)
    const clearedReqs = recordsOf(uncapturedRecords, '/api/v1/files/basename')
    expect(clearedReqs).toHaveLength(1)
    expect(clearedReqs[0].url.searchParams.has('mount')).toBe(false)
    expect(clearedReqs[0].url.searchParams.get('snapshot_id')).toBe(
      fixture.genSubset,
    )
    await uncaptured.close()

    // Unicode subset: UTF-8 byte order mount options and scoped URLs work.
    const unicodePage = await page.context().newPage()
    const unicodeRecords = recordApiRequests(unicodePage)
    await unicodePage.goto(`${serverUnicodeSubset!.url}/`)
    await expect(unicodePage.locator('#search-mode-basename')).toBeEnabled()
    await unicodePage.selectOption('#search-mode', 'basename')
    await expect(unicodePage.locator('#search-mount-wrap')).toBeVisible()
    const unicodeOptions = await unicodePage
      .locator('#search-mount option')
      .evaluateAll((els) =>
        (els as HTMLOptionElement[]).map((el) => el.value),
      )
    expect(unicodeOptions).toEqual([
      '',
      UNICODE_BMP_MOUNT,
      UNICODE_SUPPLEMENTARY_MOUNT,
    ])
    expect(encodeURIComponent(UNICODE_BMP_MOUNT)).toBe('z%EE%80%80')
    expect(encodeURIComponent(UNICODE_SUPPLEMENTARY_MOUNT)).toBe(
      'z%F0%90%80%80',
    )
    for (const mount of [UNICODE_BMP_MOUNT, UNICODE_SUPPLEMENTARY_MOUNT]) {
      const http = await httpBasename(
        serverUnicodeSubset!.url,
        fixture.genUnicodeSubset,
        'uni.c',
        mount,
      )
      expect(http.status).toBe(200)
      expect(http.body.mount).toBe(mount)
      expect(http.body.files.map((file) => file.path)).toEqual([
        `${mount}/src/uni.c`,
      ])
      await unicodePage.goto(
        `${serverUnicodeSubset!.url}/?q=uni.c&mode=basename&snapshot_id=${encodeURIComponent(fixture.genUnicodeSubset)}&mount=${encodeURIComponent(mount)}`,
      )
      await expect(unicodePage.locator('.basename-hit .tx')).toHaveText([
        `${mount}/src/uni.c`,
      ])
      await expect(unicodePage.locator('.basename-scope')).toContainText(mount)
      const req = recordsOf(unicodeRecords, '/api/v1/files/basename').at(-1)!
      expect(req.rawUrl).toContain(`mount=${encodeURIComponent(mount)}`)
      expect(req.url.searchParams.get('mount')).toBe(mount)
      expect(req.url.searchParams.get('snapshot_id')).toBe(
        fixture.genUnicodeSubset,
      )
    }
    await unicodePage.close()

    // Plain single-repo server: no mount catalog; scoped URL unresolved with
    // zero basename requests; explicit clear sends one unscoped 5-field request.
    const plainRecords = recordApiRequests(page)
    await page.goto(`${serverPlain!.url}/`)
    await expect(page.locator('#search-mode-basename')).toBeEnabled()
    await page.selectOption('#search-mode', 'basename')
    await expect(page.locator('#search-mount-wrap')).toBeHidden()
    await page.locator('#search').fill('main.c')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.basename-hit .tx')).toHaveText(['src/main.c'])
    await expect(page.locator('.basename-scope')).toHaveCount(0)
    let plainReqs = recordsOf(plainRecords, '/api/v1/files/basename')
    expect(plainReqs).toHaveLength(1)
    expect([...plainReqs[0].url.searchParams.keys()].sort()).toEqual([
      'basename',
      'snapshot_id',
    ])
    await page.goto(
      `${serverPlain!.url}/?q=main.c&mode=basename&snapshot_id=${encodeURIComponent(fixture.genPlain)}&mount=a`,
    )
    const plainPrompt = page.locator('.basename-mount-unavailable')
    await expect(plainPrompt).toBeVisible()
    await expect(plainPrompt).toContainText('no mount catalog')
    await expect(page.locator('#search-mount-wrap')).toBeHidden()
    const plainBefore = recordsOf(plainRecords, '/api/v1/files/basename').length
    await page.locator('#search').focus()
    await page.locator('#search').press('Enter')
    await page.waitForTimeout(120)
    expect(recordsOf(plainRecords, '/api/v1/files/basename')).toHaveLength(
      plainBefore,
    )
    await plainPrompt.locator('.basename-mount-unavailable-clear').click()
    await expect(page.locator('.basename-hit .tx')).toHaveText(['src/main.c'])
    const plainCleared = recordsOf(plainRecords, '/api/v1/files/basename')
    expect(plainCleared).toHaveLength(plainBefore + 1)
    expect(plainCleared.at(-1)!.url.searchParams.has('mount')).toBe(false)

    // Unsupported catalog manifest: workspace exposes mounts, scoped request
    // returns real 409 catalog error; zero fallback until explicit clear.
    const unsupportedRecords = recordApiRequests(page)
    await page.goto(
      `${serverUnsupported!.url}/?q=shared.c&mode=basename&snapshot_id=${encodeURIComponent(fixture.genB)}&mount=${encodeURIComponent(MOUNT_UNICODE)}`,
    )
    const errorBox = page.locator('.basename-mount-error')
    await expect(errorBox).toBeVisible()
    await expect(errorBox).toHaveAttribute('data-http-status', '409')
    await expect(errorBox).toHaveAttribute(
      'data-error-code',
      'mount_search_catalog_unsupported',
    )
    await expect(page.locator('.basename-hit')).toHaveCount(0)
    const unsupportedBefore = recordsOf(
      unsupportedRecords,
      '/api/v1/files/basename',
    ).length
    expect(unsupportedBefore).toBe(1)
    await page.locator('#search').focus()
    await page.locator('#search').press('Enter')
    await page.waitForTimeout(120)
    expect(
      recordsOf(unsupportedRecords, '/api/v1/files/basename'),
    ).toHaveLength(unsupportedBefore)
    await expect(errorBox).toBeVisible()
    await errorBox.locator('.basename-mount-error-clear').click()
    await expect(page.locator('.basename-hit')).toHaveCount(6)
    await expect(page.locator('.basename-hit .tx').last()).toHaveText(
      `${MOUNT_UNICODE}/src/shared.c`,
    )
    await expect(page.locator('.basename-scope')).toHaveCount(0)
    const unsupportedCleared = recordsOf(
      unsupportedRecords,
      '/api/v1/files/basename',
    )
    expect(unsupportedCleared).toHaveLength(unsupportedBefore + 1)
    expect(unsupportedCleared.at(-1)!.url.searchParams.has('mount')).toBe(false)
    expect(recordsOf(unsupportedRecords, '/api/v1/search')).toHaveLength(0)
    expect(recordsOf(unsupportedRecords, '/api/v1/files')).toHaveLength(0)
  })

  test('real TCP pending catalog gate and delayed real scoped responses cannot overwrite newer intent and send zero accidental unscoped requests', async ({
    page,
  }) => {
    // Controlled latency wrapper around the REAL workspace response (real TCP
    // payload; only timing is controlled) to observe the pending state.
    const gate = deferredGate()
    let holdWorkspace = true
    await page.route('**/api/v1/workspace**', async (route) => {
      if (!holdWorkspace) {
        await route.continue()
        return
      }
      holdWorkspace = false
      const response = await route.fetch()
      await gate.promise
      await route.fulfill({ response })
    })
    const records = recordApiRequests(page)
    const scopedUrl = `${serverB!.url}/?q=${encodeURIComponent(DUPLICATE_BASENAME)}&mode=basename&snapshot_id=${encodeURIComponent(fixture.genB)}&mount=${encodeURIComponent(MOUNT_UNICODE)}`
    const workspaceStarted = page.waitForRequest((request) => {
      const url = new URL(request.url())
      return url.pathname.replace(/^\/openxref/, '') === '/api/v1/workspace'
    })
    await page.goto(scopedUrl)
    await workspaceStarted
    await expect(page.locator('.basename-mount-pending')).toBeVisible()
    await expect(page.locator('#search')).toHaveValue(DUPLICATE_BASENAME)
    await expect(page.locator('#search-mode')).toHaveValue('basename')
    const urlBefore = page.url()
    await page.waitForTimeout(120)
    expect(recordsOf(records, '/api/v1/files/basename')).toHaveLength(0)
    await page.locator('#search').focus()
    await page.locator('#search').press('Enter')
    await page.waitForTimeout(120)
    expect(recordsOf(records, '/api/v1/files/basename')).toHaveLength(0)
    expect(page.url()).toBe(urlBefore)
    await page.locator('#search').fill('changed_draft.c')
    await page.locator('#search').press('Enter')
    await page.waitForTimeout(120)
    expect(recordsOf(records, '/api/v1/files/basename')).toHaveLength(0)
    expect(page.url()).toBe(urlBefore)

    // Switch mode away while pending: File sends only unscoped File request;
    // releasing real workspace late cannot overwrite File.
    await page.locator('#search').fill('shared.c')
    await page.selectOption('#search-mode', 'file')
    await expect(page.locator('.file-hit').first()).toBeVisible()
    expect(recordsOf(records, '/api/v1/files/basename')).toHaveLength(0)
    const fileReq = recordsOf(records, '/api/v1/files').at(-1)!
    expect(fileReq.url.searchParams.has('mount')).toBe(false)
    gate.release()
    await page.waitForTimeout(150)
    await expect(page.locator('.file-hit').first()).toBeVisible()
    expect(new URL(page.url()).searchParams.get('mode')).toBe('file')
    expect(recordsOf(records, '/api/v1/files/basename')).toHaveLength(0)

    // Explicit return to basename resumes pending verified intent and runs
    // exactly one real scoped request.
    await page.selectOption('#search-mode', 'basename')
    await expect(page.locator('.basename-hit')).toHaveCount(20)
    await expect(page.locator('.basename-scope')).toContainText(MOUNT_UNICODE)
    const scopedReqs = recordsOf(records, '/api/v1/files/basename')
    expect(scopedReqs).toHaveLength(1)
    expect(scopedReqs[0].url.searchParams.get('mount')).toBe(MOUNT_UNICODE)
    expect(scopedReqs[0].url.searchParams.get('snapshot_id')).toBe(fixture.genB)
    expect(scopedReqs[0].url.searchParams.get('basename')).toBe(
      DUPLICATE_BASENAME,
    )
    const restoredUrl = new URL(page.url())
    expect(restoredUrl.searchParams.get('mount')).toBe(MOUNT_UNICODE)
    expect(restoredUrl.searchParams.get('snapshot_id')).toBe(fixture.genB)

    // Controlled latency around a REAL scoped response: newer query wins and
    // old release cannot overwrite it.
    const slowGate = deferredGate()
    let holdSlow = true
    let slowStartedResolve: () => void = () => {}
    const slowSeen = new Promise<void>((resolve) => {
      slowStartedResolve = resolve
    })
    await page.route('**/api/v1/files/basename**', async (route) => {
      const url = new URL(route.request().url())
      if (
        holdSlow &&
        url.searchParams.get('mount') === MOUNT_UNICODE &&
        url.searchParams.get('basename') === 'slow_real.c'
      ) {
        holdSlow = false
        const response = await route.fetch()
        slowStartedResolve()
        await slowGate.promise
        await route.fulfill({ response })
        return
      }
      await route.continue()
    })
    await page.locator('#search').fill('slow_real.c')
    await page.locator('#search').press('Enter')
    await slowSeen
    await page.locator('#search').fill('shared.c')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.basename-hit .tx')).toHaveText([
      `${MOUNT_UNICODE}/src/shared.c`,
    ])
    slowGate.release()
    await page.waitForTimeout(150)
    await expect(page.locator('.basename-hit .tx')).toHaveText([
      `${MOUNT_UNICODE}/src/shared.c`,
    ])
    expect(new URL(page.url()).searchParams.get('q')).toBe('shared.c')
    expect(new URL(page.url()).searchParams.get('mount')).toBe(MOUNT_UNICODE)

    // Controlled latency on a real scoped response followed by opening a file
    // from the tree: late release cannot overwrite the file view.
    const slowFileGate = deferredGate()
    let holdSlowFile = true
    let slowFileResolve: () => void = () => {}
    const slowFileSeen = new Promise<void>((resolve) => {
      slowFileResolve = resolve
    })
    await page.route('**/api/v1/files/basename**', async (route) => {
      const url = new URL(route.request().url())
      if (
        holdSlowFile &&
        url.searchParams.get('mount') === MOUNT_UNICODE &&
        url.searchParams.get('basename') === 'late_file.c'
      ) {
        holdSlowFile = false
        const response = await route.fetch()
        slowFileResolve()
        await slowFileGate.promise
        await route.fulfill({ response })
        return
      }
      await route.continue()
    })
    await page.locator('#search').fill('late_file.c')
    await page.locator('#search').press('Enter')
    await slowFileSeen
    await page.locator('.tree-file', { hasText: 'loose.c' }).click()
    await expect(page.locator('#filebar')).toContainText('loose.c')
    await expect(page.locator('#editor')).toBeVisible()
    slowFileGate.release()
    await page.waitForTimeout(150)
    await expect(page.locator('#filebar')).toContainText('loose.c')
    await expect(page.locator('#results')).toBeHidden()
    expect(new URL(page.url()).searchParams.get('path')).toBe('loose.c')
  })

  test('controlled old-server wrappers over real TCP: legacy 400 and unscoped 5-field shape are explicit errors with no fallback until explicit clear', async ({
    page,
  }) => {
    // Clearly separated controlled mock: only the scoped request wrapper is
    // mocked; every unscoped response and all other endpoints come from real
    // serverB over TCP. This simulates an old server that rejects `mount` (400)
    // or ignores it and returns the original 5-field unscoped envelope.
    const records = recordApiRequests(page)
    let legacyShapeMode: '400' | '5field' = '5field'
    await page.route('**/api/v1/files/basename**', async (route) => {
      const url = new URL(route.request().url())
      if (!url.searchParams.has('mount')) {
        await route.continue()
        return
      }
      if (legacyShapeMode === '400') {
        await route.fulfill({
          status: 400,
          contentType: 'application/json',
          body: JSON.stringify({
            error: 'unknown query parameter mount',
            code: 'bad_request',
          }),
        })
        return
      }
      const unscopedUrl = new URL(route.request().url())
      unscopedUrl.searchParams.delete('mount')
      const response = await route.fetch({ url: unscopedUrl.toString() })
      await route.fulfill({ response })
    })
    await page.goto(
      `${serverB!.url}/?q=shared.c&mode=basename&snapshot_id=${encodeURIComponent(fixture.genB)}&mount=${encodeURIComponent(MOUNT_UNICODE)}`,
    )
    const shapeError = page.locator('.basename-mount-error')
    await expect(shapeError).toBeVisible()
    await expect(shapeError).toHaveAttribute('data-http-status', '502')
    await expect(shapeError).toHaveAttribute(
      'data-error-code',
      'basename_mount_response_mismatch',
    )
    await expect(shapeError).toContainText('may not support explicit mount')
    await expect(shapeError).toContainText('No unscoped fallback')
    await expect(page.locator('.basename-hit')).toHaveCount(0)
    const beforeRetry = recordsOf(records, '/api/v1/files/basename').length
    expect(beforeRetry).toBe(1)
    await page.locator('#search').focus()
    await page.locator('#search').press('Enter')
    await expect
      .poll(() => recordsOf(records, '/api/v1/files/basename').length)
      .toBe(beforeRetry + 1)
    expect(
      recordsOf(records, '/api/v1/files/basename')
        .at(-1)!
        .url.searchParams.has('mount'),
    ).toBe(true)
    await expect(page.locator('.basename-hit')).toHaveCount(0)
    await page.locator('.basename-mount-error-clear').click()
    await expect(page.locator('.basename-hit')).toHaveCount(6)
    await expect(page.locator('.basename-hit .tx').last()).toHaveText(
      `${MOUNT_UNICODE}/src/shared.c`,
    )
    await expect(page.locator('.basename-scope')).toHaveCount(0)
    const cleared = recordsOf(records, '/api/v1/files/basename')
    expect(cleared).toHaveLength(beforeRetry + 2)
    expect(cleared.at(-1)!.url.searchParams.has('mount')).toBe(false)
    expect(new URL(page.url()).searchParams.has('mount')).toBe(false)

    // Legacy 400 rejection is also explicit, keeps scope/URL, never silently
    // falls back on Enter; only explicit clear runs real unscoped once.
    legacyShapeMode = '400'
    await page.goto(
      `${serverB!.url}/?q=café.c&mode=basename&snapshot_id=${encodeURIComponent(fixture.genB)}&mount=${encodeURIComponent(MOUNT_UNICODE)}`,
    )
    const error400 = page.locator('.basename-mount-error')
    await expect(error400).toBeVisible()
    await expect(error400).toHaveAttribute('data-http-status', '400')
    await expect(error400).toHaveAttribute('data-error-code', 'bad_request')
    await expect(error400).toContainText('No unscoped fallback')
    await expect(page.locator('.basename-hit')).toHaveCount(0)
    const scopedCount400 = recordsOf(records, '/api/v1/files/basename').length
    await page.locator('#search').focus()
    await page.locator('#search').press('Enter')
    await expect
      .poll(() => recordsOf(records, '/api/v1/files/basename').length)
      .toBe(scopedCount400 + 1)
    expect(
      recordsOf(records, '/api/v1/files/basename')
        .at(-1)!
        .url.searchParams.get('mount'),
    ).toBe(MOUNT_UNICODE)
    await page.locator('.basename-mount-error-clear').click()
    await expect(page.locator('.basename-hit .tx')).toHaveText([
      `${MOUNT_UNICODE}/lit/café.c`,
    ])
    expect(
      recordsOf(records, '/api/v1/files/basename')
        .at(-1)!
        .url.searchParams.has('mount'),
    ).toBe(false)
  })

  test('real regression: unscoped exact basename remains 5-field, Full keeps independent mount scope, and prefix/path File modes never send basename scope', async ({
    page,
  }) => {
    const records = recordApiRequests(page)
    const global = await httpBasename(
      serverB!.url,
      fixture.genB,
      'shared.c',
    )
    expect(global.status).toBe(200)
    expect(global.body.files).toHaveLength(6)
    await page.goto(
      `${serverB!.url}/?q=shared.c&mode=basename`,
    )
    await expect(page.locator('.basename-hit')).toHaveCount(6)
    await expect(page.locator('.basename-hit .tx')).toHaveText(
      global.body.files.map((file) => file.path),
    )
    await expect(page.locator('.basename-scope')).toHaveCount(0)
    await expect(page.locator('#search-mount')).toHaveValue('')
    let reqs = recordsOf(records, '/api/v1/files/basename')
    expect(reqs).toHaveLength(1)
    expect([...reqs[0].url.searchParams.keys()].sort()).toEqual([
      'basename',
      'snapshot_id',
    ])

    // Scoped basename, then Full mode with its own independent scope.
    await page.locator('#search-mount').selectOption(MOUNT_UNICODE)
    await expect(page.locator('.basename-hit .tx')).toHaveText([
      `${MOUNT_UNICODE}/src/shared.c`,
    ])
    await page.selectOption('#search-mode', 'full')
    await expect(page.locator('#search-mount')).toHaveValue('')
    await page.locator('#search').fill('parent_scope_marker')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.hit .tx')).toContainText('parent_scope_marker')
    await expect(page.locator('.search-scope')).toHaveCount(0)
    let searchReqs = recordsOf(records, '/api/v1/search')
    expect([...searchReqs.at(-1)!.url.searchParams.keys()].sort()).toEqual([
      'limit',
      'offset',
      'q',
      'snapshot_id',
    ])
    await page.locator('#search-mount').selectOption(MOUNT_PARENT)
    await expect(page.locator('.search-scope')).toContainText(
      `Full-text scope: ${MOUNT_PARENT}`,
    )
    await expect(page.locator('.hit .tx')).toContainText('parent_scope_marker')
    searchReqs = recordsOf(records, '/api/v1/search')
    expect(searchReqs.at(-1)!.url.searchParams.get('mount')).toBe(MOUNT_PARENT)
    expect(
      searchReqs.at(-1)!.url.searchParams.get('snapshot_id'),
    ).toBe(fixture.genB)

    // Basename-prefix mode (prefix File mode) sends no mount and hides selector.
    await page.selectOption('#search-mode', 'basename-prefix')
    await expect(page.locator('#search-mount-wrap')).toBeHidden()
    await page.locator('#search').fill('target_')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.basename-prefix-hit .tx')).toHaveText([
      `${MOUNT_UNICODE}/src/target_only.c`,
    ])
    await expect(page.locator('.basename-scope')).toHaveCount(0)
    const prefixReq = recordsOf(records, '/api/v1/files/basename-prefix').at(-1)!
    expect([...prefixReq.url.searchParams.keys()].sort()).toEqual([
      'prefix',
      'snapshot_id',
    ])
    expect(prefixReq.url.searchParams.has('mount')).toBe(false)

    // Path-prefix mode sends no mount and hides selector.
    await page.selectOption('#search-mode', 'path-prefix')
    await expect(page.locator('#search-mount-wrap')).toBeHidden()
    await page.locator('#search').fill(`${MOUNT_UNICODE}/src/`)
    await page.locator('#search').press('Enter')
    await expect(page.locator('.path-prefix-hit').first()).toBeVisible()
    const pathPrefixReq = recordsOf(records, '/api/v1/files/prefix').at(-1)!
    expect([...pathPrefixReq.url.searchParams.keys()].sort()).toEqual([
      'prefix',
      'snapshot_id',
    ])
    expect(pathPrefixReq.url.searchParams.has('mount')).toBe(false)

    // File path substring mode still uses legacy offset paging with no mount.
    await page.selectOption('#search-mode', 'file')
    await expect(page.locator('#search-mount-wrap')).toBeHidden()
    await page.locator('#search').fill('src/shared.c')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.file-hit').first()).toBeVisible()
    const fileReq = recordsOf(records, '/api/v1/files').at(-1)!
    expect([...fileReq.url.searchParams.keys()].sort()).toEqual([
      'limit',
      'offset',
      'path',
      'snapshot_id',
    ])
    expect(fileReq.url.searchParams.has('mount')).toBe(false)

    // Explicit return to basename restores its in-memory independent scope.
    await page.selectOption('#search-mode', 'basename')
    await page.locator('#search').fill('shared.c')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.basename-hit .tx')).toHaveText([
      `${MOUNT_UNICODE}/src/shared.c`,
    ])
    await expect(page.locator('.basename-scope')).toContainText(MOUNT_UNICODE)
    reqs = recordsOf(records, '/api/v1/files/basename')
    expect(reqs.at(-1)!.url.searchParams.get('mount')).toBe(MOUNT_UNICODE)
    expect(new URL(page.url()).searchParams.get('mount')).toBe(MOUNT_UNICODE)
  })

  test('empty-query scoped URL replacement records new literal mount + exact pin and survives reload from verified and unresolved prompts (#302 P2)', async ({
    page,
  }) => {
    // Real Git/TCP: start from an empty-query verified scoped URL for mount a,
    // select mount b explicitly (zero basename request), reload, then submit
    // shared.c; the single scoped request and rendered path must be mount b,
    // not the previous mount resurrected from the stale URL.
    const records = recordApiRequests(page)
    await page.goto(
      `${serverB!.url}/?mode=basename&snapshot_id=${encodeURIComponent(fixture.genB)}&mount=${encodeURIComponent(MOUNT_PARENT)}`,
    )
    await expect(page.locator('#search-mount')).toHaveValue(MOUNT_PARENT)
    await expect(page.locator('#search')).toHaveValue('')
    expect(recordsOf(records, '/api/v1/files/basename')).toHaveLength(0)
    await page.locator('#search-mount').selectOption(MOUNT_OTHER)
    await expect(page.locator('#search-mount')).toHaveValue(MOUNT_OTHER)
    await page.waitForTimeout(120)
    expect(recordsOf(records, '/api/v1/files/basename')).toHaveLength(0)
    let replaced = new URL(page.url())
    expect(replaced.searchParams.get('mode')).toBe('basename')
    expect(replaced.searchParams.get('snapshot_id')).toBe(fixture.genB)
    expect(replaced.searchParams.get('mount')).toBe(MOUNT_OTHER)
    expect(replaced.searchParams.has('q')).toBe(false)
    await page.reload()
    await expect(page.locator('#search-mount')).toHaveValue(MOUNT_OTHER)
    expect(new URL(page.url()).searchParams.get('mount')).toBe(MOUNT_OTHER)
    await page.locator('#search').fill('shared.c')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.basename-hit .tx')).toHaveText([
      `${MOUNT_OTHER}/src/shared.c`,
    ])
    let sent = recordsOf(records, '/api/v1/files/basename')
    expect(sent).toHaveLength(1)
    expect(sent[0].url.searchParams.get('mount')).toBe(MOUNT_OTHER)
    expect(sent[0].url.searchParams.get('snapshot_id')).toBe(fixture.genB)
    expect(sent[0].url.searchParams.get('basename')).toBe('shared.c')

    // Empty-query unresolved prompt (uncaptured mount): selecting a valid
    // mount replaces the prompt and persists the new literal mount + exact pin;
    // reload then submits scoped to the replacement, never unscoped.
    const beforeUnresolved = sent.length
    await page.goto(
      `${serverB!.url}/?mode=basename&snapshot_id=${encodeURIComponent(fixture.genB)}&mount=not-captured`,
    )
    await expect(page.locator('.basename-mount-unavailable')).toBeVisible()
    await expect(page.locator('#search-mount')).toHaveValue('')
    await page.locator('#search-mount').selectOption(MOUNT_NESTED)
    await expect(page.locator('.basename-mount-unavailable')).toHaveCount(0)
    await expect(page.locator('#search-mount')).toHaveValue(MOUNT_NESTED)
    await page.waitForTimeout(120)
    expect(recordsOf(records, '/api/v1/files/basename')).toHaveLength(
      beforeUnresolved,
    )
    replaced = new URL(page.url())
    expect(replaced.searchParams.get('mode')).toBe('basename')
    expect(replaced.searchParams.get('snapshot_id')).toBe(fixture.genB)
    expect(replaced.searchParams.get('mount')).toBe(MOUNT_NESTED)
    expect(replaced.searchParams.has('q')).toBe(false)
    await page.reload()
    await expect(page.locator('#search-mount')).toHaveValue(MOUNT_NESTED)
    await page.locator('#search').fill('shared.c')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.basename-hit .tx')).toHaveText([
      `${MOUNT_NESTED}/src/shared.c`,
    ])
    sent = recordsOf(records, '/api/v1/files/basename')
    expect(sent).toHaveLength(beforeUnresolved + 1)
    expect(sent.at(-1)!.url.searchParams.get('mount')).toBe(MOUNT_NESTED)
    expect(sent.at(-1)!.url.searchParams.get('snapshot_id')).toBe(fixture.genB)
    expect(sent.at(-1)!.url.searchParams.get('basename')).toBe('shared.c')

    // Missing exact pin must stay fail-closed through an explicit mount
    // replacement: only the literal mount changes, snapshot_id is not
    // synthesized, the unresolved prompt remains, reload preserves the
    // missing pin intent, and Enter/submit sends zero basename requests.
    const beforeMissingPin = sent.length
    await page.goto(
      `${serverB!.url}/?mode=basename&mount=${encodeURIComponent(MOUNT_PARENT)}`,
    )
    const missingPinPrompt = page.locator('.basename-mount-unavailable')
    await expect(missingPinPrompt).toBeVisible()
    await expect(missingPinPrompt).toContainText('snapshot_id')
    await expect(page.locator('#search-mount')).toBeVisible()
    await page.locator('#search-mount').selectOption(MOUNT_OTHER)
    await expect(missingPinPrompt).toBeVisible()
    await expect(missingPinPrompt).toContainText('snapshot_id')
    await page.waitForTimeout(120)
    expect(recordsOf(records, '/api/v1/files/basename')).toHaveLength(
      beforeMissingPin,
    )
    replaced = new URL(page.url())
    expect(replaced.searchParams.get('mode')).toBe('basename')
    expect(replaced.searchParams.get('mount')).toBe(MOUNT_OTHER)
    expect(replaced.searchParams.has('snapshot_id')).toBe(false)
    expect(replaced.searchParams.has('q')).toBe(false)
    await page.reload()
    await expect(page.locator('.basename-mount-unavailable')).toBeVisible()
    await expect(page.locator('.basename-mount-unavailable')).toContainText(
      'snapshot_id',
    )
    expect(new URL(page.url()).searchParams.get('mount')).toBe(MOUNT_OTHER)
    expect(new URL(page.url()).searchParams.has('snapshot_id')).toBe(false)
    await page.locator('#search').fill('shared.c')
    await page.locator('#search').press('Enter')
    await page.waitForTimeout(120)
    expect(recordsOf(records, '/api/v1/files/basename')).toHaveLength(
      beforeMissingPin,
    )
    await expect(page.locator('.basename-hit')).toHaveCount(0)
  })
})
