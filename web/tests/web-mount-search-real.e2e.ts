import { expect, test, type Page } from '@playwright/test'
import { spawn, spawnSync, type ChildProcess } from 'node:child_process'
import fs from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'

// Issue #275 real Git A/B + actual TCP `xref serve` + real Chromium acceptance
// for Web Full-text exact mount selection. This is NOT the hermetic mock suite;
// every response comes from the real Rust HTTP server over local TCP, and the
// fixture content is verified against independent raw `git show` blobs.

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

function git(repo: string, args: string[], env: Record<string, string> = {}): string {
  const result = spawnSync('git', ['-C', repo, ...args], {
    encoding: 'utf8',
    timeout: 60_000,
    maxBuffer: 64 * 1024 * 1024,
    env: { ...process.env, ...env },
  })
  if (result.status !== 0) {
    throw new Error(
      `git -C ${repo} ${args.join(' ')} failed (${result.status}): ${result.stderr}`,
    )
  }
  return (result.stdout ?? '').trim()
}

function gitBlob(repo: string, commit: string, relPath: string): string | null {
  const probe = spawnSync(
    'git',
    ['-C', repo, '-c', 'core.quotepath=false', 'cat-file', '-e', `${commit}:${relPath}`],
    { encoding: 'utf8', timeout: 30_000 },
  )
  if (probe.status !== 0) return null
  const result = spawnSync('git', ['-C', repo, 'show', `${commit}:${relPath}`], {
    encoding: 'utf8',
    timeout: 30_000,
    maxBuffer: 16 * 1024 * 1024,
  })
  if (result.status !== 0) {
    throw new Error(
      `git show ${commit}:${relPath} failed (${result.status}): ${result.stderr}`,
    )
  }
  return result.stdout
}

function write(repo: string, rel: string, content: string) {
  const file = path.join(repo, rel)
  fs.mkdirSync(path.dirname(file), { recursive: true })
  fs.writeFileSync(file, content, 'utf8')
}

function commitAll(repo: string, message: string, timestamp?: string): string {
  git(repo, ['add', '-A'])
  if (timestamp) {
    git(repo, ['commit', '-q', '-m', message], {
      GIT_AUTHOR_DATE: `${timestamp} +0000`,
      GIT_COMMITTER_DATE: `${timestamp} +0000`,
    })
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
  git(mountDir, ['config', 'user.email', 'web-mount@example.test'])
  git(mountDir, ['config', 'user.name', 'Web Mount Search Test'])
  git(mountDir, ['config', 'core.autocrlf', 'false'])
  git(mountDir, ['config', 'commit.gpgsign', 'false'])
  git(mountDir, ['symbolic-ref', 'HEAD', `refs/heads/${branch}`])
  return commitAll(mountDir, message, timestamp)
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
      throw new Error(`xref serve exited before healthy (${child.exitCode}):\n${output}`)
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
const MOUNT_NFD = 'ze\u0301'
const MOUNT_NFC = 'z\u00e9'
const UNICODE_BMP_MOUNT = 'z\uE000'
const UNICODE_SUPPLEMENTARY_MOUNT = 'z\u{10000}'
const ALL_MOUNTS = [
  MOUNT_PARENT,
  MOUNT_NESTED,
  MOUNT_SIBLING,
  MOUNT_OTHER,
  MOUNT_NO_GIT,
  MOUNT_UNICODE,
  MOUNT_NFD,
  MOUNT_NFC,
]
const MOUNT_UNICODE_ENCODED = encodeURIComponent(MOUNT_UNICODE)
const PROJECT_NAME = 'shared/project'

const PARENT_SAME =
  'int mount_a(void) { return 11; } /* shared_needle */\nint mount_a_two(void) { return 12; } /* shared_needle */\n'
const PARENT_SIBLING_PREFIX =
  'int mount_a_tools2(void) { return 15; } /* shared_needle */\n'
const PARENT_PRESSURE =
  Array.from(
    { length: 130 },
    (_, i) => `int pressure_a_${String(i).padStart(3, '0')} = ${i}; /* scope_pressure */`,
  ).join('\n') + '\n'
const NESTED_SAME =
  'int mount_nested(void) { return 21; } /* shared_needle */\n'
const SIBLING_SAME =
  'int mount_a2(void) { return 31; } /* shared_needle */\n'
const SIBLING_NEAR = 'int near_sibling = 1; /* near_only */\n'
const OTHER_SAME = 'int mount_b(void) { return 41; } /* shared_needle */\n'
const NOGIT_SAME = 'int mount_nogit(void) { return 51; } /* shared_needle */\n'
const TARGET_A_SAME =
  '/* TARGET_A_MARKER shared_needle_alpha 1 */\nint target_a_one(void) { return 101; } /* shared_needle_beta 2 */\nint target_a_two(void) { return 102; } /* shared_needle_alpha 3 shared_needle_beta 4 */\nint target_a_three(void) { return 103; } /* shared_needle_gamma 5 */\nint target_a_four(void) { return 104; } /* shared_needle_omega 6 */\n'
const TARGET_A_SECOND =
  'int target_second(void) { return 201; } /* shared_needle_second 7 */\n'
const TARGET_A_CRLF =
  '标题 😀 shared_needle 中文\r\n第二行 😀😀 shared_needle end\r\nſhared_needle tail\r\n'
const TARGET_A_FOLD = 'ſhared_needle\n'
const TARGET_MANY =
  Array.from(
    { length: 130 },
    (_, i) => `int page_line_${String(i).padStart(3, '0')} = ${i}; /* page_needle */`,
  ).join('\n') + '\n'
const TARGET_A_PRESSURE = 'int target_pressure(void) { return 1; } /* scope_pressure */\n'
const TARGET_B_SAME =
  '/* TARGET_B_MARKER shared_needle_delta 7 */\nint target_b_one(void) { return 301; } /* shared_needle_epsilon 8 */\n'
const TARGET_B_ONLY =
  'int target_b_only(void) { return 302; } /* shared_needle_zeta 9 */\n'
const TARGET_B_CRLF =
  '标题 😀 shared_needle B 中文\r\n第二行 😀😀 shared_needle end B\r\nſhared_needle tail B\r\n'
const TARGET_B_PRESSURE = 'int target_pressure_B(void) { return 2; } /* scope_pressure */\n'
const TARGET_DENSE_500 =
  Array.from(
    { length: 500 },
    (_, i) => `int dense_500_line_${String(i).padStart(3, '0')} = ${i}; /* dense500_needle */`,
  ).join('\n') + '\n'
const TARGET_DENSE_501 =
  Array.from(
    { length: 501 },
    (_, i) => `int dense_501_line_${String(i).padStart(3, '0')} = ${i}; /* dense501_needle */`,
  ).join('\n') + '\n'
const NFC_ONLY_NEEDLE = 'nfc_scope_needle'
const NFD_ONLY_NEEDLE = 'nfd_scope_needle'
const DIRTY_LIVE_NEEDLE = 'dirty_live_scope_needle'
const NFC_MOUNT_SAME = `int nfc_mount(void) { return 71; } /* ${NFC_ONLY_NEEDLE} */\n`
const NFD_MOUNT_SAME = `int nfd_mount(void) { return 72; } /* ${NFD_ONLY_NEEDLE} */\n`

const PARENT_FILES = {
  'src/same.c': PARENT_SAME,
  'tools2/sibling_prefix.c': PARENT_SIBLING_PREFIX,
  'src/pressure.c': PARENT_PRESSURE,
}
const TARGET_FILES_A = {
  'src/same.c': TARGET_A_SAME,
  'src/second.c': TARGET_A_SECOND,
  'src/crlf_unicode.txt': TARGET_A_CRLF,
  'src/fold_only.txt': TARGET_A_FOLD,
  'src/many.c': TARGET_MANY,
  'src/pressure_target.c': TARGET_A_PRESSURE,
  'src/dense500.txt': TARGET_DENSE_500,
  'src/dense501.txt': TARGET_DENSE_501,
}
const TARGET_FILES_B = {
  ...TARGET_FILES_A,
  'src/same.c': TARGET_B_SAME,
  'src/crlf_unicode.txt': TARGET_B_CRLF,
  'src/pressure_target.c': TARGET_B_PRESSURE,
  'src/b_only.c': TARGET_B_ONLY,
}

const MOUNT_REL_FILES: Record<string, string[]> = {
  [MOUNT_PARENT]: ['src/same.c', 'tools2/sibling_prefix.c', 'src/pressure.c'],
  [MOUNT_NESTED]: ['src/same.c'],
  [MOUNT_SIBLING]: ['src/same.c', 'src/near.c'],
  [MOUNT_OTHER]: ['src/same.c'],
  [MOUNT_UNICODE]: [
    'src/same.c',
    'src/second.c',
    'src/crlf_unicode.txt',
    'src/fold_only.txt',
    'src/many.c',
    'src/pressure_target.c',
    'src/b_only.c',
    'src/dense500.txt',
    'src/dense501.txt',
  ],
  [MOUNT_NFD]: ['src/same.c'],
  [MOUNT_NFC]: ['src/same.c'],
}

interface BlobEntry {
  path: string
  content: string
}

interface OracleHit {
  path: string
  startLine: number
  startChar: number
  text: string
}

function compareUtf8(left: string, right: string): number {
  return Buffer.compare(Buffer.from(left, 'utf8'), Buffer.from(right, 'utf8'))
}

function mountOwner(pathValue: string): string | null {
  const matches = ALL_MOUNTS.filter(
    (mount) => pathValue === mount || pathValue.startsWith(`${mount}/`),
  )
  matches.sort((a, b) => b.length - a.length)
  return matches[0] ?? null
}

function literalOracle(
  blobs: BlobEntry[],
  literal: string,
  mount: string | null,
): OracleHit[] {
  const hits: OracleHit[] = []
  for (const blob of blobs) {
    if (mount !== null && mountOwner(blob.path) !== mount) continue
    const lines = blob.content.split(/\r\n|\r|\n/)
    for (let lineIndex = 0; lineIndex < lines.length; lineIndex += 1) {
      const line = lines[lineIndex]
      let from = 0
      for (;;) {
        const found = line.indexOf(literal, from)
        if (found < 0) break
        hits.push({
          path: blob.path,
          startLine: lineIndex,
          startChar: found,
          text: line,
        })
        from = found + literal.length
      }
    }
  }
  hits.sort(
    (a, b) =>
      compareUtf8(a.path, b.path) ||
      a.startLine - b.startLine ||
      a.startChar - b.startChar,
  )
  return hits
}

async function domHitRows(page: Page): Promise<OracleHit[]> {
  return page.locator('.group[data-path]').evaluateAll((groups) =>
    groups.flatMap((group) => {
      const pathValue = (group as HTMLElement).dataset.path ?? ''
      return Array.from(group.querySelectorAll('.hit')).map((row) => ({
        path: pathValue,
        startLine: Number(row.querySelector('.ln')?.textContent ?? '0') - 1,
        startChar: -1,
        text: row.querySelector('.tx')?.textContent ?? '',
      }))
    }),
  )
}

function expectRowsMatchOracle(rows: OracleHit[], oracle: OracleHit[]) {
  expect(rows.map((row) => [row.path, row.startLine, row.text])).toEqual(
    oracle.map((hit) => [hit.path, hit.startLine, hit.text]),
  )
}

interface ApiRecord {
  url: URL
  rawUrl: string
  cookie: string | undefined
}

function recordApiRequests(page: Page): ApiRecord[] {
  const out: ApiRecord[] = []
  page.on('request', (request) => {
    const rawUrl = request.url()
    const url = new URL(rawUrl)
    const p = url.pathname.replace(/^\/openxref/, '')
    if (!p.startsWith('/api/v1/')) return
    out.push({ url, rawUrl, cookie: request.headers()['cookie'] })
  })
  return out
}

function apiPath(record: ApiRecord): string {
  return record.url.pathname.replace(/^\/openxref/, '')
}

function searchRecords(records: ApiRecord[]): ApiRecord[] {
  return records.filter((record) => apiPath(record) === '/api/v1/search')
}

interface FixtureState {
  tempRoot: string
  repo: string
  index: string
  genA: string
  genB: string
  genSubset: string
  genPlain: string
  unicodeSubsetRepo: string
  unicodeSubsetIndex: string
  genUnicodeSubset: string
  commitsA: Record<string, string>
  commitsB: Record<string, string>
  blobsA: BlobEntry[]
  blobsB: BlobEntry[]
}

function buildFixture(binary: string): FixtureState {
  const tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-web-mount-search-real-'))
  const repo = path.join(tempRoot, 'repo')
  const index = path.join(tempRoot, 'index')
  fs.mkdirSync(repo, { recursive: true })
  fs.mkdirSync(path.join(repo, '.repo'), { recursive: true })
  const manifest = [
    '<manifest>',
    ...ALL_MOUNTS.map(
      (mount) =>
        `  <project name="${PROJECT_NAME}" path="${mount}" revision="declared/${mount}"/>`,
    ),
    '</manifest>',
    '',
  ].join('\n')
  write(repo, '.repo/manifest.xml', manifest)

  // Parent initial commit, then nested mount, then parent records gitlink so
  // nested ownership is exercised by the real indexer.
  const parentDir = path.join(repo, MOUNT_PARENT)
  initGitMount(
    repo,
    MOUNT_PARENT,
    'actual-a',
    {
      'src/same.c': PARENT_SAME,
      'tools2/sibling_prefix.c': PARENT_SIBLING_PREFIX,
    },
    'parent initial',
    '1700000100',
  )
  const nestedCommitA = initGitMount(
    repo,
    MOUNT_NESTED,
    'actual-tools',
    { 'src/same.c': NESTED_SAME },
    'nested initial',
    '1700000101',
  )
  write(parentDir, 'src/pressure.c', PARENT_PRESSURE)
  git(parentDir, ['add', 'tools'])
  const parentCommitA = commitAll(parentDir, 'record nested tools gitlink and pressure', '1700000102')
  const siblingCommitA = initGitMount(
    repo,
    MOUNT_SIBLING,
    'actual-a2',
    { 'src/same.c': SIBLING_SAME, 'src/near.c': SIBLING_NEAR },
    'sibling initial',
    '1700000103',
  )
  const otherCommitA = initGitMount(
    repo,
    MOUNT_OTHER,
    'actual-b',
    { 'src/same.c': OTHER_SAME },
    'other initial',
    '1700000104',
  )
  const targetCommitA = initGitMount(
    repo,
    MOUNT_UNICODE,
    'actual-target',
    TARGET_FILES_A,
    'target initial',
    '1700000105',
  )
  const nfdCommitA = initGitMount(
    repo,
    MOUNT_NFD,
    'actual-nfd',
    { 'src/same.c': NFD_MOUNT_SAME },
    'NFD literal mount initial',
    '1700000106',
  )
  const nfcCommitA = initGitMount(
    repo,
    MOUNT_NFC,
    'actual-nfc',
    { 'src/same.c': NFC_MOUNT_SAME },
    'NFC literal mount initial',
    '1700000107',
  )
  write(repo, `${MOUNT_NO_GIT}/src/same.c`, NOGIT_SAME)
  write(repo, 'loose.c', 'int loose(void) { return 61; } /* shared_needle */\n')

  runChecked(binary, ['index', repo, '-o', index])
  const genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

  // Generation B changes only the target mount (content + new file).
  const targetDir = path.join(repo, MOUNT_UNICODE)
  for (const [rel, content] of Object.entries(TARGET_FILES_B)) write(targetDir, rel, content)
  const targetCommitB = commitAll(targetDir, 'target B', '1700000300')
  runChecked(binary, ['index', repo, '-o', index])
  const genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
  expect(genB).not.toBe(genA)

  // Explicit captured subset generation: only nested + special target mounts.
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
  const genSubset = fs.readFileSync(path.join(subsetIndex, 'CURRENT'), 'utf8').trim()

  // Plain single-repo snapshot (no .repo manifest / mount catalog).
  const plainRoot = path.join(tempRoot, 'plain')
  write(plainRoot, 'src/main.c', 'int helper(void) { return 1; } /* plain_needle */\n')
  git(plainRoot, ['init', '-q'])
  git(plainRoot, ['config', 'user.email', 'web-mount@example.test'])
  git(plainRoot, ['config', 'user.name', 'Web Mount Search Test'])
  git(plainRoot, ['config', 'core.autocrlf', 'false'])
  git(plainRoot, ['config', 'commit.gpgsign', 'false'])
  commitAll(plainRoot, 'plain initial', '1700000400')
  const plainIndex = path.join(tempRoot, 'index-plain')
  runChecked(binary, ['index', plainRoot, '-o', plainIndex])
  const genPlain = fs.readFileSync(path.join(plainIndex, 'CURRENT'), 'utf8').trim()

  // Unicode subset sorting fixture: BMP private-use U+E000 (UTF-8 EE 80 80)
  // sorts before supplementary U+10000 (UTF-8 F0 90 80 80), opposite to JS
  // UTF-16 code-unit order. Same project name across both mounts; real CLI
  // --mount selection captures only those two.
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
    { 'src/only.c': 'int bmp_only(void) { return 1; } /* narrow_needle */\n' },
    'bmp unicode mount',
    '1700000500',
  )
  initGitMount(
    unicodeSubsetRepo,
    UNICODE_SUPPLEMENTARY_MOUNT,
    'actual-supp',
    { 'src/only.c': 'int supp_only(void) { return 2; } /* narrow_needle */\n' },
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

  // Dirty live worktree after all index generations were captured: fixed A/B
  // searches must keep serving signed snapshot content and never index this
  // post-capture modification.
  write(
    path.join(repo, MOUNT_NFD),
    'src/same.c',
    `${NFD_MOUNT_SAME}/* ${DIRTY_LIVE_NEEDLE} */\n`,
  )

  const commitsA: Record<string, string> = {
    [MOUNT_PARENT]: parentCommitA,
    [MOUNT_NESTED]: nestedCommitA,
    [MOUNT_SIBLING]: siblingCommitA,
    [MOUNT_OTHER]: otherCommitA,
    [MOUNT_UNICODE]: targetCommitA,
    [MOUNT_NFD]: nfdCommitA,
    [MOUNT_NFC]: nfcCommitA,
  }
  const commitsB: Record<string, string> = {
    ...commitsA,
    [MOUNT_UNICODE]: targetCommitB,
  }

  const blobsFor = (commits: Record<string, string>): BlobEntry[] => {
    const out: BlobEntry[] = []
    for (const mount of ALL_MOUNTS) {
      if (mount === MOUNT_NO_GIT) {
        out.push({ path: `${MOUNT_NO_GIT}/src/same.c`, content: NOGIT_SAME })
        continue
      }
      const mountDir = path.join(repo, mount)
      const commit = commits[mount]
      for (const rel of MOUNT_REL_FILES[mount]) {
        const content = gitBlob(mountDir, commit, rel)
        if (content !== null) out.push({ path: `${mount}/${rel}`, content })
      }
    }
    out.push({
      path: 'loose.c',
      content: 'int loose(void) { return 61; } /* shared_needle */\n',
    })
    out.sort((a, b) => compareUtf8(a.path, b.path))
    return out
  }

  return {
    tempRoot,
    repo,
    index,
    genA,
    genB,
    genSubset,
    genPlain,
    unicodeSubsetRepo,
    unicodeSubsetIndex,
    genUnicodeSubset,
    commitsA,
    commitsB,
    blobsA: blobsFor(commitsA),
    blobsB: blobsFor(commitsB),
  }
}

test.describe.serial('real Git/TCP/Chromium Web Full-text mount selector (#275)', () => {
  let fixture: FixtureState
  let binary = ''
  let staticDir = ''
  let serverA: Server | undefined
  let serverB: Server | undefined
  let serverSubset: Server | undefined
  let serverUnsupported: Server | undefined
  let serverPlain: Server | undefined
  let serverUnicodeSubset: Server | undefined

  test.beforeAll(async () => {
    binary = binaryPath()
    staticDir = path.join(repoRoot(), 'web', 'dist')
    if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
      throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
    }
    fixture = buildFixture(binary)
    // Unsupported catalog: copy B index and add an unexpected manifest field
    // inside workspace_repositories (workspace still lists mounts, scoped
    // search must fail closed with 409 mount_search_catalog_unsupported).
    // Copy before starting any server so Windows reader-lease files are not open.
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
    // Server A serves fixed generation A; server B serves fixed generation B.
    serverA = await startServer(binary, fixture.index, fixture.repo, fixture.genA, staticDir)
    serverB = await startServer(binary, fixture.index, fixture.repo, fixture.genB, staticDir)
    serverSubset = await startServer(
      binary,
      path.join(fixture.tempRoot, 'index-subset'),
      fixture.repo,
      fixture.genSubset,
      staticDir,
    )
    serverUnsupported = await startServer(
      binary,
      unsupportedIndex,
      fixture.repo,
      fixture.genB,
      staticDir,
    )
    serverPlain = await startServer(
      binary,
      path.join(fixture.tempRoot, 'index-plain'),
      path.join(fixture.tempRoot, 'plain'),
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
  })

  test.afterAll(async () => {
    await stopServer(serverA?.child)
    await stopServer(serverB?.child)
    await stopServer(serverSubset?.child)
    await stopServer(serverUnsupported?.child)
    await stopServer(serverPlain?.child)
    await stopServer(serverUnicodeSubset?.child)
    if (fixture?.tempRoot) fs.rmSync(fixture.tempRoot, { recursive: true, force: true })
  })

  test('discovers real workspace mounts, scopes fixed A/B oracle, global top-K pressure, Load more and click coordinates over real TCP', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    expect(serverB).toBeDefined()
    const server = serverB!

    // Independent workspace oracle over real TCP.
    const wsResp = await fetch(
      `${server.url}/api/v1/workspace?snapshot_id=${encodeURIComponent(fixture.genB)}`,
    )
    expect(wsResp.status).toBe(200)
    const wsBody = (await wsResp.json()) as {
      snapshot_id: string
      generation: string
      repositories: Array<{ name: string; mount: string | null }>
      selection: unknown
    }
    expect(wsBody.snapshot_id).toBe(fixture.genB)
    expect(wsBody.generation).toBe(fixture.genB)
    expect(wsBody.selection).toBeNull()
    expect(wsBody.repositories.map((repo) => repo.mount)).toEqual(ALL_MOUNTS)
    expect(new Set(wsBody.repositories.map((repo) => repo.name))).toEqual(
      new Set([PROJECT_NAME]),
    )

    const requests = recordApiRequests(page)
    await page.goto(`${server.url}/`)
    await expect(page.locator('#stats')).toContainText(fixture.genB)
    await expect(page.locator('#search-mount-wrap')).toBeVisible()
    const options = await page
      .locator('#search-mount option')
      .evaluateAll((els) =>
        els.map((el) => ({
          value: (el as HTMLOptionElement).value,
          text: (el.textContent ?? '').trim(),
        })),
      )
    expect(options.map((option) => option.value)).toEqual(['', ...ALL_MOUNTS])
    expect(options[0].text).toBe('All mounts')
    // Same project name is disambiguated by literal mount path; special mounts
    // are displayed verbatim.
    for (const option of options.slice(1)) {
      expect(option.text).toContain(option.value)
      expect(option.text).toContain(PROJECT_NAME)
    }
    expect(new Set(options.slice(1).map((option) => option.text)).size).toBe(
      ALL_MOUNTS.length,
    )

    // Unscoped global top-K pressure: 130 matching lines in mount `a/src/pressure.c`
    // fill the first 100 global hits before the target mount's real hit is ever
    // reached by an unscoped (post-filter) request. Default All mounts sends no
    // mount parameter and renders the raw global top-K rows.
    await page.locator('#search').fill('scope_pressure')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.hit')).toHaveCount(100)
    const unscopedRows = await domHitRows(page)
    expect(unscopedRows).toHaveLength(100)
    expect(unscopedRows.every((row) => row.path === 'a/src/pressure.c')).toBe(true)
    await expect(page.locator('.search-more')).toBeVisible()
    const unscopedReq = searchRecords(requests).at(-1)!
    expect(unscopedReq.url.searchParams.has('mount')).toBe(false)
    expect([...unscopedReq.url.searchParams.keys()].sort()).toEqual([
      'limit',
      'offset',
      'q',
      'snapshot_id',
    ])
    expect(unscopedReq.url.searchParams.get('snapshot_id')).toBe(fixture.genB)
    expect(unscopedReq.cookie).toBeUndefined()
    expect(new URL(page.url()).searchParams.has('mount')).toBe(false)

    // Explicit target mount: real server returns the target mount's real hit
    // even though unscoped top-K was completely occupied by mount `a`.
    await page.locator('#search-mount').selectOption(MOUNT_UNICODE)
    await expect(page.locator('.hit')).toHaveCount(1)
    await expect(page.locator('.search-scope')).toContainText(`Full-text scope: ${MOUNT_UNICODE}`)
    await expect(page.locator('.group[data-path] .file-link')).toHaveText([
      `${MOUNT_UNICODE}/src/pressure_target.c`,
    ])
    await expect(page.locator('.search-scope-empty')).toHaveCount(0)
    const scopedPressureReq = searchRecords(requests).at(-1)!
    expect(scopedPressureReq.url.searchParams.get('mount')).toBe(MOUNT_UNICODE)
    expect(scopedPressureReq.url.searchParams.get('snapshot_id')).toBe(fixture.genB)
    expect(scopedPressureReq.url.searchParams.get('scope_evidence')).toBe('1')
    expect(scopedPressureReq.url.searchParams.get('q')).toBe('scope_pressure')
    expect(scopedPressureReq.url.searchParams.get('offset')).toBe('0')
    expect(scopedPressureReq.url.searchParams.get('limit')).toBe('100')
    // Exact once-encoding of spaces, Unicode, `+`, literal `%` and literal `%2B`.
    expect(MOUNT_UNICODE_ENCODED).toBe(
      'z%20target%2B100%25%20%E4%B8%AD%E6%96%87%20%252B%20%E7%A9%BA%E6%A0%BC',
    )
    expect(scopedPressureReq.rawUrl).toContain(`mount=${MOUNT_UNICODE_ENCODED}`)
    expect(scopedPressureReq.rawUrl).not.toContain('%2520')
    expect(scopedPressureReq.rawUrl).not.toContain('%25252B')
    expect(scopedPressureReq.cookie).toBeUndefined()
    expect(await page.context().cookies()).toEqual([])
    const scopedUrl = new URL(page.url())
    expect(scopedUrl.searchParams.get('mount')).toBe(MOUNT_UNICODE)
    expect(scopedUrl.searchParams.get('snapshot_id')).toBe(fixture.genB)
    expect(scopedUrl.searchParams.get('q')).toBe('scope_pressure')
    expect(scopedUrl.searchParams.has('mode')).toBe(false)

    // Fixed pin A vs B scoped `case:yes shared_needle` vs independent raw Git
    // blob oracle (including CRLF Unicode/emoji coordinates).
    const oracleA = literalOracle(fixture.blobsA, 'shared_needle', MOUNT_UNICODE)
    const oracleB = literalOracle(fixture.blobsB, 'shared_needle', MOUNT_UNICODE)
    expect(oracleA.length).toBeGreaterThan(0)
    expect(oracleA.some((hit) => hit.text.includes('TARGET_A_MARKER'))).toBe(true)
    expect(oracleB.some((hit) => hit.text.includes('TARGET_B_MARKER'))).toBe(true)
    expect(oracleB.some((hit) => hit.text.includes('TARGET_A_MARKER'))).toBe(false)

    await page.goto(`${serverA!.url}/?q=${encodeURIComponent('case:yes shared_needle')}&mount=${encodeURIComponent(MOUNT_UNICODE)}&snapshot_id=${encodeURIComponent(fixture.genA)}`)
    await expect(page.locator('#search')).toHaveValue('case:yes shared_needle')
    await expect(page.locator('#search-mount')).toHaveValue(MOUNT_UNICODE)
    await expect(page.locator('#search-mode')).toHaveValue('full')
    await expect(page.locator('.search-scope')).toContainText(MOUNT_UNICODE)
    await expect(page.locator('.hit')).toHaveCount(oracleA.length)
    expectRowsMatchOracle(await domHitRows(page), oracleA)
    await expect(page.locator('#results')).toContainText('TARGET_A_MARKER')
    const reqA = searchRecords(requests).at(-1)!
    expect(reqA.url.searchParams.get('mount')).toBe(MOUNT_UNICODE)
    expect(reqA.url.searchParams.get('snapshot_id')).toBe(fixture.genA)
    expect(reqA.url.searchParams.get('q')).toBe('case:yes shared_needle')
    expect(reqA.rawUrl).toContain(`mount=${MOUNT_UNICODE_ENCODED}`)
    // Browser storage/cookies cannot select or pin another snapshot.
    expect(await page.context().cookies()).toEqual([])

    // Fixed B pinned deep link on server B compares against B's raw Git blobs.
    await page.goto(`${server.url}/?q=${encodeURIComponent('case:yes shared_needle')}&mount=${encodeURIComponent(MOUNT_UNICODE)}&snapshot_id=${encodeURIComponent(fixture.genB)}`)
    await expect(page.locator('.search-scope')).toContainText(MOUNT_UNICODE)
    await expect(page.locator('.hit')).toHaveCount(oracleB.length)
    expectRowsMatchOracle(await domHitRows(page), oracleB)
    await expect(page.locator('#results')).toContainText('TARGET_B_MARKER')
    await expect(page.locator('#results')).not.toContainText('TARGET_A_MARKER')

    // Click the Unicode/CRLF row: URL line/char must equal raw Git UTF-16
    // coordinates, file fetch must be pinned to B and the viewer must show the
    // exact raw blob line.
    const crlfPath = `${MOUNT_UNICODE}/src/crlf_unicode.txt`
    const crlfOracleHit = oracleB.find(
      (hit) => hit.path === crlfPath && hit.startLine === 1,
    )
    expect(crlfOracleHit).toBeDefined()
    const crlfGroup = page.locator(`.group[data-path="${crlfPath}"]`)
    await expect(crlfGroup).toHaveCount(1)
    const crlfRowIndex = oracleB
      .filter((hit) => hit.path === crlfPath)
      .findIndex((hit) => hit.startLine === 1)
    expect(crlfRowIndex).toBeGreaterThanOrEqual(0)
    await crlfGroup.locator('.hit').nth(crlfRowIndex).click()
    await expect(page.locator('#filebar')).toContainText('crlf_unicode.txt')
    await expect(page.locator('.cm-content')).toContainText('第二行 😀😀 shared_needle end B')
    const openedUrl = new URL(page.url())
    expect(openedUrl.searchParams.get('path')).toBe(crlfPath)
    expect(openedUrl.searchParams.get('line')).toBe(String(crlfOracleHit!.startLine + 1))
    expect(openedUrl.searchParams.get('char')).toBe(String(crlfOracleHit!.startChar + 1))
    expect(openedUrl.searchParams.get('snapshot_id')).toBe(fixture.genB)
    const openFileReq = requests
      .filter((record) => apiPath(record) === '/api/v1/file')
      .at(-1)!
    expect(openFileReq.url.searchParams.get('path')).toBe(crlfPath)
    expect(openFileReq.url.searchParams.get('snapshot_id')).toBe(fixture.genB)
    expect(openFileReq.url.searchParams.has('mount')).toBe(false)
    const rawBlobLine = gitBlob(
      path.join(fixture.repo, MOUNT_UNICODE),
      fixture.commitsB[MOUNT_UNICODE],
      'src/crlf_unicode.txt',
    )!.split(/\r\n|\r|\n/)[1]
    expect(rawBlobLine).toBe('第二行 😀😀 shared_needle end B')

    // Browser Back returns to the scoped B search URL and restores exact scope.
    await page.goBack()
    await expect(page.locator('.search-scope')).toContainText(MOUNT_UNICODE)
    await expect(page.locator('#search-mount')).toHaveValue(MOUNT_UNICODE)
    await expect(page.locator('.hit')).toHaveCount(oracleB.length)
    expectRowsMatchOracle(await domHitRows(page), oracleB)
    const backReq = searchRecords(requests).at(-1)!
    expect(backReq.url.searchParams.get('mount')).toBe(MOUNT_UNICODE)
    expect(backReq.url.searchParams.get('snapshot_id')).toBe(fixture.genB)

    // Scoped pagination: 130 target hits -> 100 first page + explicit 30-row
    // Load more; every row equals the independent raw Git oracle and both
    // requests reuse the same pin/query/mode/mount.
    const pageOracle = literalOracle(fixture.blobsB, 'page_needle', MOUNT_UNICODE)
    expect(pageOracle).toHaveLength(130)
    await page.locator('#search').fill('page_needle')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.hit')).toHaveCount(100)
    await expect(page.locator('.search-more')).toBeVisible()
    await expect(page.locator('.search-scope')).toContainText(MOUNT_UNICODE)
    const firstPageReq = searchRecords(requests).at(-1)!
    expect(firstPageReq.url.searchParams.get('offset')).toBe('0')
    expect(firstPageReq.url.searchParams.get('limit')).toBe('100')
    expect(firstPageReq.url.searchParams.get('mount')).toBe(MOUNT_UNICODE)
    expect(firstPageReq.url.searchParams.get('snapshot_id')).toBe(fixture.genB)
    expect(firstPageReq.url.searchParams.get('q')).toBe('page_needle')
    const firstPageRows = await domHitRows(page)
    expectRowsMatchOracle(firstPageRows, pageOracle.slice(0, 100))
    await page.locator('.search-more').click()
    await expect(page.locator('.hit')).toHaveCount(130)
    await expect(page.locator('.search-more')).toHaveCount(0)
    const continuationReq = searchRecords(requests).at(-1)!
    expect([...continuationReq.url.searchParams.keys()].sort()).toEqual([
      'limit',
      'mount',
      'offset',
      'q',
      'scope_evidence',
      'snapshot_id',
    ])
    expect(continuationReq.url.searchParams.get('scope_evidence')).toBe('1')
    expect(continuationReq.url.searchParams.get('offset')).toBe('100')
    expect(continuationReq.url.searchParams.get('limit')).toBe('100')
    expect(continuationReq.url.searchParams.get('mount')).toBe(MOUNT_UNICODE)
    expect(continuationReq.url.searchParams.get('snapshot_id')).toBe(fixture.genB)
    expect(continuationReq.url.searchParams.get('q')).toBe('page_needle')
    expect(continuationReq.rawUrl).toContain(`mount=${MOUNT_UNICODE_ENCODED}`)
    expectRowsMatchOracle(await domHitRows(page), pageOracle)

    // Other search modes send no mount, hide the Full selector, show no scope
    // banner and do not issue a hidden /search request.
    const searchCountBeforeFile = searchRecords(requests).length
    await page.locator('#search').fill('src')
    await page.locator('#search-mode').selectOption('file')
    await expect(page.locator('.file-hit .tx').first()).toBeVisible()
    await expect(page.locator('#search-mount-wrap')).toBeHidden()
    await expect(page.locator('.search-scope')).toHaveCount(0)
    const fileReq = requests
      .filter((record) => apiPath(record) === '/api/v1/files')
      .at(-1)!
    expect(fileReq.url.searchParams.has('mount')).toBe(false)
    expect(fileReq.url.searchParams.get('snapshot_id')).toBe(fixture.genB)
    expect(searchRecords(requests)).toHaveLength(searchCountBeforeFile)
    const fileModeUrl = new URL(page.url())
    expect(fileModeUrl.searchParams.get('mode')).toBe('file')
    expect(fileModeUrl.searchParams.has('mount')).toBe(false)
    // Browser Back restores scoped Full; Forward returns to unscoped File.
    await page.goBack()
    await expect(page.locator('.search-scope')).toContainText(MOUNT_UNICODE)
    await expect(page.locator('#search-mount')).toHaveValue(MOUNT_UNICODE)
    // History restores only the scoped first page (Load more is in-memory,
    // never persisted in URL/history), still with the exact mount + pin.
    await expect(page.locator('.hit')).toHaveCount(100)
    await expect(page.locator('.search-more')).toBeVisible()
    const restoredReq = searchRecords(requests).at(-1)!
    expect(restoredReq.url.searchParams.get('mount')).toBe(MOUNT_UNICODE)
    expect(restoredReq.url.searchParams.get('snapshot_id')).toBe(fixture.genB)
    await page.goForward()
    await expect(page.locator('#search-mount-wrap')).toBeHidden()
    await expect(page.locator('.search-scope')).toHaveCount(0)
    expect(new URL(page.url()).searchParams.get('mode')).toBe('file')
    expect(new URL(page.url()).searchParams.has('mount')).toBe(false)

    // Explicit clear scope control returns to All mounts unscoped.
    await page.goBack()
    await expect(page.locator('.search-scope')).toContainText(MOUNT_UNICODE)
    await expect(page.locator('#search-mount-clear')).toBeVisible()
    const beforeClear = searchRecords(requests).length
    await page.locator('#search-mount-clear').click()
    await expect(page.locator('.search-scope')).toHaveCount(0)
    await expect(page.locator('#search-mount')).toHaveValue('')
    await expect(page.locator('#search-mount-clear')).toBeHidden()
    expect(searchRecords(requests)).toHaveLength(beforeClear + 1)
    const clearedReq = searchRecords(requests).at(-1)!
    expect(clearedReq.url.searchParams.has('mount')).toBe(false)
    expect(clearedReq.url.searchParams.get('snapshot_id')).toBe(fixture.genB)
    const clearedUrl = new URL(page.url())
    expect(clearedUrl.searchParams.get('q')).toBe('page_needle')
    expect(clearedUrl.searchParams.has('mount')).toBe(false)
    expect(clearedUrl.searchParams.has('snapshot_id')).toBe(false)

    // Cross-snapshot audit: no browser request on B ever used A's pin, and no
    // non-search API ever carried a mount parameter. No cookies were sent.
    const bRequests = requests.filter((record) => record.rawUrl.startsWith(server.url))
    expect(
      bRequests.some((record) => record.url.searchParams.get('snapshot_id') === fixture.genA),
    ).toBe(false)
    for (const record of bRequests) {
      expect(record.cookie).toBeUndefined()
      if (apiPath(record) !== '/api/v1/search') {
        expect(record.url.searchParams.has('mount')).toBe(false)
      }
    }
    const workspaceReq = bRequests.find((record) => apiPath(record) === '/api/v1/workspace')
    expect(workspaceReq).toBeDefined()
    expect([...workspaceReq!.url.searchParams.keys()].sort()).toEqual(['snapshot_id'])
    expect(workspaceReq!.url.searchParams.get('snapshot_id')).toBe(fixture.genB)
  })

  test('real TCP browser late discovery, pending first page and pending Load more responses cannot pollute the new scope', async ({
    page,
  }) => {
    expect(serverB).toBeDefined()
    const server = serverB!
    const requests = recordApiRequests(page)

    // Hold the real workspace response until the unscoped search has completed.
    let releaseWorkspace!: () => void
    const workspaceGate = new Promise<void>((resolve) => {
      releaseWorkspace = resolve
    })
    let workspaceHeld = true
    await page.route('**/api/v1/workspace**', async (route) => {
      if (!workspaceHeld) {
        await route.continue()
        return
      }
      const response = await route.fetch()
      await workspaceGate
      await route.fulfill({ response })
    })

    await page.goto(`${server.url}/`)
    await expect(page.locator('#stats')).toContainText(fixture.genB)
    await expect(page.locator('#search-mount-wrap')).toBeHidden()
    await page.locator('#search').fill('scope_pressure')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.hit')).toHaveCount(100)
    const resultsBefore = await page.locator('#results').innerText()
    const urlBefore = page.url()
    const searchCountBeforeDiscovery = searchRecords(requests).length
    expect(searchCountBeforeDiscovery).toBe(1)
    expect(searchRecords(requests)[0].url.searchParams.has('mount')).toBe(false)

    workspaceHeld = false
    releaseWorkspace()
    await expect(page.locator('#search-mount-wrap')).toBeVisible()
    await expect(page.locator('#search-mount option')).toHaveCount(1 + ALL_MOUNTS.length)
    await page.waitForTimeout(150)
    // Late workspace only reveals the selector; no rerun/URL/results changes.
    expect(searchRecords(requests)).toHaveLength(searchCountBeforeDiscovery)
    expect(page.url()).toBe(urlBefore)
    expect(await page.locator('#results').innerText()).toBe(resultsBefore)
    await expect(page.locator('.search-scope')).toHaveCount(0)

    // Out-of-order first page: hold mount a; switch to mount b; late a drops.
    let releaseFirst!: () => void
    const firstGate = new Promise<void>((resolve) => {
      releaseFirst = resolve
    })
    let releaseContinuation!: () => void
    const continuationGate = new Promise<void>((resolve) => {
      releaseContinuation = resolve
    })
    let firstHeld = true
    await page.route('**/api/v1/search**', async (route) => {
      const url = new URL(route.request().url())
      const mount = url.searchParams.get('mount')
      const offset = url.searchParams.get('offset') ?? '0'
      if (firstHeld && mount === MOUNT_PARENT && offset === '0') {
        const response = await route.fetch()
        await firstGate
        await route.fulfill({ response })
        return
      }
      if (!firstHeld && mount === MOUNT_UNICODE && offset === '100') {
        const response = await route.fetch()
        await continuationGate
        await route.fulfill({ response })
        return
      }
      await route.continue()
    })
    await page.locator('#search-mount').selectOption(MOUNT_PARENT)
    await expect.poll(() => searchRecords(requests).length).toBe(searchCountBeforeDiscovery + 1)
    await page.locator('#search-mount').selectOption(MOUNT_OTHER)
    await expect(page.locator('.search-scope')).toContainText(`Full-text scope: ${MOUNT_OTHER}`)
    await expect(page.locator('.search-scope-empty')).toBeVisible()
    await expect(page.locator('.hit')).toHaveCount(0)
    await expect(page.locator('#search-mount')).toHaveValue(MOUNT_OTHER)
    const scopeUrl = new URL(page.url())
    expect(scopeUrl.searchParams.get('mount')).toBe(MOUNT_OTHER)
    expect(scopeUrl.searchParams.get('snapshot_id')).toBe(fixture.genB)
    // Release late mount-a top-K response; scope b remains empty/selected.
    firstHeld = false
    releaseFirst()
    await page.waitForTimeout(200)
    await expect(page.locator('.search-scope')).toContainText(`Full-text scope: ${MOUNT_OTHER}`)
    await expect(page.locator('.search-scope-empty')).toBeVisible()
    await expect(page.locator('.hit')).toHaveCount(0)
    expect(new URL(page.url()).searchParams.get('mount')).toBe(MOUNT_OTHER)
    const firstPageRequests = searchRecords(requests)
    expect(firstPageRequests.at(-2)!.url.searchParams.get('mount')).toBe(MOUNT_PARENT)
    expect(firstPageRequests.at(-1)!.url.searchParams.get('mount')).toBe(MOUNT_OTHER)
    expect(firstPageRequests.every((r) => r.url.searchParams.get('snapshot_id') === fixture.genB)).toBe(
      true,
    )

    // Pending Load more: target mount page 1 (100 rows), hold target offset 100,
    // switch to mount b, release late continuation; b empty scope stays clean.
    await page.locator('#search-mount').selectOption(MOUNT_UNICODE)
    await expect(page.locator('.search-scope')).toContainText(MOUNT_UNICODE)
    await page.locator('#search').fill('page_needle')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.hit')).toHaveCount(100)
    await expect(page.locator('.search-more')).toBeVisible()
    await page.locator('.search-more').click()
    await expect(page.locator('.search-more')).toHaveText('Loading…')
    await expect
      .poll(() =>
        searchRecords(requests).some(
          (r) =>
            r.url.searchParams.get('mount') === MOUNT_UNICODE &&
            r.url.searchParams.get('offset') === '100',
        ),
      )
      .toBe(true)
    await page.locator('#search-mount').selectOption(MOUNT_OTHER)
    await expect(page.locator('.search-scope')).toContainText(`Full-text scope: ${MOUNT_OTHER}`)
    await expect(page.locator('.search-scope-empty')).toBeVisible()
    await expect(page.locator('.hit')).toHaveCount(0)
    releaseContinuation()
    await page.waitForTimeout(200)
    await expect(page.locator('.search-scope')).toContainText(`Full-text scope: ${MOUNT_OTHER}`)
    await expect(page.locator('.search-scope-empty')).toBeVisible()
    await expect(page.locator('.hit')).toHaveCount(0)
    await expect(page.locator('.search-more')).toHaveCount(0)
    const finalUrl = new URL(page.url())
    expect(finalUrl.searchParams.get('mount')).toBe(MOUNT_OTHER)
    expect(finalUrl.searchParams.get('snapshot_id')).toBe(fixture.genB)
    expect(finalUrl.searchParams.get('q')).toBe('page_needle')
    // No implicit unscoped fallback after either switch.
    const allSearch = searchRecords(requests)
    expect(allSearch.filter((r) => !r.url.searchParams.has('mount'))).toHaveLength(1)
    const scopedSearches = allSearch.filter((r) => r.url.searchParams.has('mount'))
    expect(scopedSearches.every((r) => r.url.searchParams.get('snapshot_id') === fixture.genB)).toBe(
      true,
    )
    expect(
      scopedSearches.some(
        (r) =>
          r.url.searchParams.get('mount') === MOUNT_UNICODE &&
          r.url.searchParams.get('offset') === '100',
      ),
    ).toBe(true)
    expect(
      scopedSearches.some(
        (r) =>
          r.url.searchParams.get('mount') === MOUNT_OTHER &&
          r.url.searchParams.get('q') === 'page_needle' &&
          r.url.searchParams.get('offset') === '0',
      ),
    ).toBe(true)
    expect(allSearch.every((r) => r.cookie === undefined)).toBe(true)
  })

  test('real subset server only offers captured selection, validates unselected scoped URL and continues unscoped only on explicit action', async ({
    page,
  }) => {
    expect(serverSubset).toBeDefined()
    const server = serverSubset!
    const wsResp = await fetch(
      `${server.url}/api/v1/workspace?snapshot_id=${encodeURIComponent(fixture.genSubset)}`,
    )
    expect(wsResp.status).toBe(200)
    const wsBody = (await wsResp.json()) as {
      snapshot_id: string
      repositories: Array<{ mount: string | null }>
      selection: { selected_mounts: string[] } | null
    }
    expect(wsBody.snapshot_id).toBe(fixture.genSubset)
    expect(wsBody.selection?.selected_mounts).toEqual([MOUNT_NESTED, MOUNT_UNICODE])
    expect(wsBody.repositories.map((repo) => repo.mount)).toEqual([
      MOUNT_NESTED,
      MOUNT_UNICODE,
    ])

    const requests = recordApiRequests(page)
    await page.goto(`${server.url}/`)
    await expect(page.locator('#stats')).toContainText(fixture.genSubset)
    await expect(page.locator('#search-mount-wrap')).toBeVisible()
    const optionValues = await page
      .locator('#search-mount option')
      .evaluateAll((els) => els.map((el) => (el as HTMLOptionElement).value))
    expect(optionValues).toEqual(['', MOUNT_NESTED, MOUNT_UNICODE])
    expect(optionValues).not.toContain(MOUNT_PARENT)
    expect(optionValues).not.toContain(MOUNT_SIBLING)
    expect(optionValues).not.toContain(MOUNT_OTHER)

    const oracleNested = literalOracle(fixture.blobsB, 'shared_needle', MOUNT_NESTED)
    const oracleTarget = literalOracle(fixture.blobsB, 'shared_needle', MOUNT_UNICODE)
    await page.locator('#search').fill('case:yes shared_needle')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.hit')).toHaveCount(
      oracleNested.length + oracleTarget.length,
    )
    await page.locator('#search-mount').selectOption(MOUNT_NESTED)
    await expect(page.locator('.search-scope')).toContainText(MOUNT_NESTED)
    await expect(page.locator('.hit')).toHaveCount(oracleNested.length)
    expectRowsMatchOracle(await domHitRows(page), oracleNested)
    const scopedReq = searchRecords(requests).at(-1)!
    expect(scopedReq.url.searchParams.get('mount')).toBe(MOUNT_NESTED)
    expect(scopedReq.url.searchParams.get('snapshot_id')).toBe(fixture.genSubset)
    expect(scopedReq.url.searchParams.get('scope_evidence')).toBe('1')
    const workspaceReqs = requests.filter((r) => apiPath(r) === '/api/v1/workspace')
    expect(workspaceReqs).toHaveLength(1)
    expect(workspaceReqs[0].url.searchParams.get('snapshot_id')).toBe(fixture.genSubset)

    // Positive control: after a valid scoped scope is recovered, explicit
    // Enter keeps the exact mount/pin and never becomes an unscoped request.
    const beforeRecoveredSubmit = searchRecords(requests).length
    await page.locator('#search').focus()
    await page.locator('#search').press('Enter')
    await expect(page.locator('.hit')).toHaveCount(oracleNested.length)
    expect(searchRecords(requests)).toHaveLength(beforeRecoveredSubmit + 1)
    const recoveredSubmit = searchRecords(requests).at(-1)!
    expect(recoveredSubmit.url.searchParams.get('mount')).toBe(MOUNT_NESTED)
    expect(recoveredSubmit.url.searchParams.get('snapshot_id')).toBe(fixture.genSubset)
    expect(new URL(page.url()).searchParams.get('mount')).toBe(MOUNT_NESTED)

    // Crafted URL selecting an uncaptured mount is validated against the
    // captured selection; zero scoped/unscoped search request is sent until
    // the user explicitly chooses the unscoped action. Pressing Enter on the
    // unresolved Full query (including after editing the draft) must preserve
    // the prompt/URL and must not silently become an unscoped search.
    const freshPage = await page.context().newPage()
    const freshRequests = recordApiRequests(freshPage)
    await freshPage.goto(
      `${server.url}/?q=${encodeURIComponent('shared_needle')}&mount=${encodeURIComponent(MOUNT_PARENT)}&snapshot_id=${encodeURIComponent(fixture.genSubset)}`,
    )
    const freshPrompt = freshPage.locator('.search-mount-unavailable')
    await expect(freshPrompt).toBeVisible()
    await expect(freshPrompt).toContainText('No unscoped fallback')
    await freshPage.waitForTimeout(150)
    expect(searchRecords(freshRequests)).toHaveLength(0)
    const freshUrlBefore = freshPage.url()
    const freshPromptText = await freshPrompt.innerText()
    await freshPage.locator('#search').focus()
    await freshPage.locator('#search').press('Enter')
    await freshPage.waitForTimeout(200)
    expect(searchRecords(freshRequests)).toHaveLength(0)
    expect(freshPage.url()).toBe(freshUrlBefore)
    await expect(freshPrompt).toBeVisible()
    expect(await freshPrompt.innerText()).toBe(freshPromptText)
    await expect(freshPage.locator('.hit')).toHaveCount(0)
    await freshPage.locator('#search').fill('changed draft')
    await freshPage.locator('#search').press('Enter')
    await freshPage.waitForTimeout(200)
    expect(searchRecords(freshRequests)).toHaveLength(0)
    expect(freshPage.url()).toBe(freshUrlBefore)
    await expect(freshPrompt).toBeVisible()
    expect(await freshPrompt.innerText()).toBe(freshPromptText)
    await freshPrompt.locator('.search-mount-unavailable-clear').click()
    await expect(freshPage.locator('.hit').first()).toBeVisible()
    const fallback = searchRecords(freshRequests)
    expect(fallback).toHaveLength(1)
    expect(fallback[0].url.searchParams.has('mount')).toBe(false)
    expect(fallback[0].url.searchParams.get('snapshot_id')).toBe(fixture.genSubset)
    const afterUnscoped = new URL(freshPage.url())
    expect(afterUnscoped.searchParams.has('mount')).toBe(false)
    expect(afterUnscoped.searchParams.has('snapshot_id')).toBe(false)
    await freshPage.waitForTimeout(150)
    expect(searchRecords(freshRequests)).toHaveLength(1)
    await freshPage.close()

    // Missing exact snapshot pin on a real scoped URL: Enter preserves prompt
    // and URL with zero requests; explicit clear sends one unscoped request.
    const missingPinPage = await page.context().newPage()
    const missingPinRequests = recordApiRequests(missingPinPage)
    await missingPinPage.goto(
      `${server.url}/?q=${encodeURIComponent('shared_needle')}&mount=${encodeURIComponent(MOUNT_NESTED)}`,
    )
    const missingPrompt = missingPinPage.locator('.search-mount-unavailable')
    await expect(missingPrompt).toBeVisible()
    await expect(missingPrompt).toContainText('snapshot_id')
    await missingPinPage.waitForTimeout(150)
    expect(searchRecords(missingPinRequests)).toHaveLength(0)
    const missingUrl = missingPinPage.url()
    await missingPinPage.locator('#search').focus()
    await missingPinPage.locator('#search').press('Enter')
    await missingPinPage.waitForTimeout(200)
    expect(searchRecords(missingPinRequests)).toHaveLength(0)
    expect(missingPinPage.url()).toBe(missingUrl)
    await expect(missingPrompt).toBeVisible()
    await missingPrompt.locator('.search-mount-unavailable-clear').click()
    await expect(missingPinPage.locator('.hit').first()).toBeVisible()
    expect(searchRecords(missingPinRequests)).toHaveLength(1)
    expect(searchRecords(missingPinRequests)[0].url.searchParams.has('mount')).toBe(false)
    expect(searchRecords(missingPinRequests)[0].url.searchParams.get('snapshot_id')).toBe(
      fixture.genSubset,
    )
    const missingAfter = new URL(missingPinPage.url())
    expect(missingAfter.searchParams.has('mount')).toBe(false)
    expect(missingAfter.searchParams.has('snapshot_id')).toBe(false)
    await missingPinPage.close()
  })

  test('real Unicode subset fixture (BMP U+E000 before supplementary U+10000) restores both scoped URLs and rejects unsorted/duplicate workspace payloads', async ({
    page,
  }) => {
    expect(serverUnicodeSubset).toBeDefined()
    const server = serverUnicodeSubset!
    const expectedOrder = [UNICODE_BMP_MOUNT, UNICODE_SUPPLEMENTARY_MOUNT]
    expect(UNICODE_BMP_MOUNT < UNICODE_SUPPLEMENTARY_MOUNT).toBe(false)
    expect(
      Buffer.compare(
        Buffer.from(UNICODE_BMP_MOUNT, 'utf8'),
        Buffer.from(UNICODE_SUPPLEMENTARY_MOUNT, 'utf8'),
      ),
    ).toBeLessThan(0)
    expect(encodeURIComponent(UNICODE_SUPPLEMENTARY_MOUNT)).toBe('z%F0%90%80%80')
    expect(encodeURIComponent(UNICODE_BMP_MOUNT)).toBe('z%EE%80%80')

    // Real Rust HTTP workspace response order is UTF-8 byte order.
    const wsResp = await fetch(
      `${server.url}/api/v1/workspace?snapshot_id=${encodeURIComponent(fixture.genUnicodeSubset)}`,
    )
    expect(wsResp.status).toBe(200)
    const wsBody = (await wsResp.json()) as {
      snapshot_id: string
      generation: string
      repositories: Array<{ name: string; mount: string | null }>
      selection: {
        schema_version: number
        kind: string
        mode: string
        selected_mounts: string[]
        captured_files: number
      } | null
    }
    expect(wsBody.snapshot_id).toBe(fixture.genUnicodeSubset)
    expect(wsBody.generation).toBe(fixture.genUnicodeSubset)
    expect(wsBody.repositories.map((repo) => repo.mount)).toEqual(expectedOrder)
    expect(new Set(wsBody.repositories.map((repo) => repo.name))).toEqual(
      new Set([PROJECT_NAME]),
    )
    expect(wsBody.selection?.schema_version).toBe(1)
    expect(wsBody.selection?.kind).toBe('openxref-manifest-mount-subset')
    expect(wsBody.selection?.mode).toBe('explicit_mounts')
    expect(wsBody.selection?.selected_mounts).toEqual(expectedOrder)
    expect(wsBody.selection?.captured_files).toBe(2)

    // Each fixed mount returns only its own scoped hit over real TCP.
    for (const mount of expectedOrder) {
      const resp = await fetch(
        `${server.url}/api/v1/search?q=narrow_needle&snapshot_id=${encodeURIComponent(fixture.genUnicodeSubset)}&mount=${encodeURIComponent(mount)}`,
      )
      expect(resp.status).toBe(200)
      const body = (await resp.json()) as {
        snapshot_id: string
        hits: Array<{ path: string; text: string }>
      }
      expect(body.snapshot_id).toBe(fixture.genUnicodeSubset)
      expect(body.hits).toHaveLength(1)
      if (mount === UNICODE_BMP_MOUNT) {
        expect(body.hits[0].path).toBe(`${UNICODE_BMP_MOUNT}/src/only.c`)
        expect(body.hits[0].text).toContain('bmp_only')
      } else {
        expect(body.hits[0].path).toBe(`${UNICODE_SUPPLEMENTARY_MOUNT}/src/only.c`)
        expect(body.hits[0].text).toContain('supp_only')
      }
    }

    const requests = recordApiRequests(page)
    await page.goto(`${server.url}/`)
    await expect(page.locator('#stats')).toContainText(fixture.genUnicodeSubset)
    await expect(page.locator('#search-mount-wrap')).toBeVisible()
    const optionValues = await page
      .locator('#search-mount option')
      .evaluateAll((els) => els.map((el) => (el as HTMLOptionElement).value))
    expect(optionValues).toEqual(['', ...expectedOrder])

    // Both legal scoped URLs restore and search only their own result.
    for (const mount of expectedOrder) {
      const scopedUrl = new URL(`${server.url}/`)
      scopedUrl.searchParams.set('q', 'narrow_needle')
      scopedUrl.searchParams.set('mount', mount)
      scopedUrl.searchParams.set('snapshot_id', fixture.genUnicodeSubset)
      await page.goto(scopedUrl.toString())
      await expect(page.locator('.search-scope')).toContainText(`Full-text scope: ${mount}`)
      await expect(page.locator('.search-scope-empty')).toHaveCount(0)
      const expectedPath = `${mount}/src/only.c`
      await expect(page.locator('.group[data-path] .file-link')).toHaveText([expectedPath])
      const req = searchRecords(requests).at(-1)!
      expect(req.url.searchParams.get('mount')).toBe(mount)
      expect(req.url.searchParams.get('snapshot_id')).toBe(fixture.genUnicodeSubset)
      expect(req.rawUrl).toContain(`mount=${encodeURIComponent(mount)}`)
      expect(new URL(page.url()).searchParams.get('mount')).toBe(mount)
      await expect(page.locator('#results')).toContainText(
        mount === UNICODE_BMP_MOUNT ? 'bmp_only' : 'supp_only',
      )
    }

    // Negative controls: mutate the real workspace payload to unsorted and
    // duplicate selection metadata. The Web parser must reject it (not reorder
    // or rewrite the payload), keep zero search requests, and block Enter until
    // explicit unscoped action.
    let mutateMode: 'unsorted' | 'duplicate' = 'unsorted'
    await page.route('**/api/v1/workspace**', async (route) => {
      const payload = structuredClone(wsBody) as unknown as {
        selected_mounts?: unknown
        selection: Record<string, unknown> | null
        repositories: Array<Record<string, unknown>>
      }
      const mutatedSelection = structuredClone(
        payload.selection ?? {},
      ) as Record<string, unknown>
      if (mutateMode === 'unsorted') {
        mutatedSelection.selected_mounts = [
          UNICODE_SUPPLEMENTARY_MOUNT,
          UNICODE_BMP_MOUNT,
        ]
        payload.repositories = [payload.repositories[1], payload.repositories[0]]
      } else {
        mutatedSelection.selected_mounts = [UNICODE_BMP_MOUNT, UNICODE_BMP_MOUNT]
        payload.repositories = [payload.repositories[0]]
        mutatedSelection.captured_files = 1
      }
      const response = await route.fetch()
      expect(response.status()).toBe(200)
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          ...(await response.json()),
          selection: mutatedSelection,
          repositories: payload.repositories,
        }),
      })
    })
    for (const mode of ['unsorted', 'duplicate'] as const) {
      mutateMode = mode
      await page.goto(`${server.url}/`)
      await expect(page.locator('#stats')).toContainText(fixture.genUnicodeSubset)
      await expect(page.locator('#search-mount-wrap')).toBeHidden()
      await expect(page.locator('#search-mount option')).toHaveCount(0)
      const scopedUrl = new URL(`${server.url}/`)
      scopedUrl.searchParams.set('q', 'narrow_needle')
      scopedUrl.searchParams.set('mount', UNICODE_SUPPLEMENTARY_MOUNT)
      scopedUrl.searchParams.set('snapshot_id', fixture.genUnicodeSubset)
      const before = searchRecords(requests).length
      await page.goto(scopedUrl.toString())
      const prompt = page.locator('.search-mount-unavailable')
      await expect(prompt).toBeVisible()
      await expect(prompt).toContainText('strictly sorted')
      const promptUrl = page.url()
      const promptText = await prompt.innerText()
      await page.locator('#search').focus()
      await page.locator('#search').press('Enter')
      await page.waitForTimeout(200)
      expect(searchRecords(requests)).toHaveLength(before)
      expect(page.url()).toBe(promptUrl)
      await expect(prompt).toBeVisible()
      expect(await prompt.innerText()).toBe(promptText)
      await prompt.locator('.search-mount-unavailable-clear').click()
      await expect(page.locator('.hit').first()).toBeVisible()
      expect(searchRecords(requests)).toHaveLength(before + 1)
      const fallback = searchRecords(requests).at(-1)!
      expect(fallback.url.searchParams.has('mount')).toBe(false)
      expect(fallback.url.searchParams.get('snapshot_id')).toBe(fixture.genUnicodeSubset)
    }
  })

  test('real plain/unsupported/wrong-pin servers fail closed with no mount request or implicit fallback', async ({
    page,
  }) => {
    expect(serverPlain).toBeDefined()
    expect(serverUnsupported).toBeDefined()
    expect(serverB).toBeDefined()

    // Plain single-repo server: no mount catalog -> selector hidden, unscoped
    // search works; scoped URL prompts and sends zero search requests.
    const plainRequests = recordApiRequests(page)
    await page.goto(`${serverPlain!.url}/`)
    await expect(page.locator('#stats')).toContainText(fixture.genPlain)
    await page.waitForTimeout(150)
    await expect(page.locator('#search-mount-wrap')).toBeHidden()
    await expect(page.locator('#search-mount option')).toHaveCount(0)
    await page.locator('#search').fill('plain_needle')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.hit .tx')).toContainText('plain_needle')
    const plainSearch = searchRecords(plainRequests)
    expect(plainSearch).toHaveLength(1)
    expect(plainSearch[0].url.searchParams.has('mount')).toBe(false)
    expect(plainSearch[0].url.searchParams.get('snapshot_id')).toBe(fixture.genPlain)

    const plainPage = await page.context().newPage()
    const plainScopedRequests = recordApiRequests(plainPage)
    await plainPage.goto(
      `${serverPlain!.url}/?q=plain_needle&mount=${encodeURIComponent(MOUNT_PARENT)}&snapshot_id=${encodeURIComponent(fixture.genPlain)}`,
    )
    const plainPrompt = plainPage.locator('.search-mount-unavailable')
    await expect(plainPrompt).toBeVisible()
    await expect(plainPrompt).toContainText('no mount catalog')
    const plainPromptUrl = plainPage.url()
    await plainPage.waitForTimeout(150)
    expect(searchRecords(plainScopedRequests)).toHaveLength(0)
    await plainPage.locator('#search').focus()
    await plainPage.locator('#search').press('Enter')
    await plainPage.waitForTimeout(200)
    expect(searchRecords(plainScopedRequests)).toHaveLength(0)
    expect(plainPage.url()).toBe(plainPromptUrl)
    await expect(plainPrompt).toBeVisible()
    await plainPrompt.locator('.search-mount-unavailable-clear').click()
    await expect(plainPage.locator('.hit .tx')).toContainText('plain_needle')
    expect(searchRecords(plainScopedRequests)).toHaveLength(1)
    expect(searchRecords(plainScopedRequests)[0].url.searchParams.has('mount')).toBe(false)
    await plainPage.close()

    // Unsupported catalog manifest: workspace still exposes options, but the
    // real scoped search 409 mount_search_catalog_unsupported is an explicit
    // scoped error (no unscoped fallback, no global snapshot-changed claim);
    // clear scope explicitly sends unscoped search.
    const unsupportedRequests = recordApiRequests(page)
    await page.goto(`${serverUnsupported!.url}/`)
    await expect(page.locator('#stats')).toContainText(fixture.genB)
    await expect(page.locator('#search-mount-wrap')).toBeVisible()
    await expect(page.locator('#search-mount option')).toHaveCount(1 + ALL_MOUNTS.length)
    await page.locator('#search').fill('case:yes shared_needle')
    await page.locator('#search').press('Enter')
    await expect(page.locator('.hit').first()).toBeVisible()
    await page.locator('#search-mount').selectOption(MOUNT_NESTED)
    const scopedError = page.locator('.search-mount-error')
    await expect(scopedError).toBeVisible()
    await expect(scopedError).toHaveAttribute('data-http-status', '409')
    await expect(scopedError).toHaveAttribute(
      'data-error-code',
      'mount_search_catalog_unsupported',
    )
    await expect(scopedError).toContainText('No unscoped fallback')
    await expect(page.locator('#stats')).not.toContainText('snapshot changed')
    const unsupportedSearch = searchRecords(unsupportedRequests)
    expect(unsupportedSearch).toHaveLength(2)
    expect(unsupportedSearch[0].url.searchParams.has('mount')).toBe(false)
    expect(unsupportedSearch[1].url.searchParams.get('mount')).toBe(MOUNT_NESTED)
    expect(unsupportedSearch[1].url.searchParams.get('snapshot_id')).toBe(fixture.genB)
    await page.waitForTimeout(150)
    expect(searchRecords(unsupportedRequests)).toHaveLength(2)
    const unsupportedErrorUrl = page.url()
    const unsupportedErrorText = await scopedError.innerText()
    await page.locator('#search').focus()
    await page.locator('#search').press('Enter')
    await page.waitForTimeout(200)
    // Unresolved scoped catalog error: Enter preserves error/URL and sends zero
    // scoped or unscoped requests.
    expect(searchRecords(unsupportedRequests)).toHaveLength(2)
    expect(page.url()).toBe(unsupportedErrorUrl)
    await expect(scopedError).toBeVisible()
    expect(await scopedError.innerText()).toBe(unsupportedErrorText)
    await page.locator('.search-mount-error-clear').click()
    await expect(page.locator('.hit').first()).toBeVisible()
    await expect(page.locator('.search-mount-error')).toHaveCount(0)
    const unsupportedCleared = searchRecords(unsupportedRequests)
    expect(unsupportedCleared).toHaveLength(3)
    expect(unsupportedCleared[2].url.searchParams.has('mount')).toBe(false)
    expect(unsupportedCleared[2].url.searchParams.get('snapshot_id')).toBe(fixture.genB)

    // Wrong pinned snapshot on server B: URL from A's generation must not send
    // scoped or unscoped search or silently fall back; explicit unscoped action
    // reloads the CURRENT served generation (B) with no mount parameter.
    const wrongPinPage = await page.context().newPage()
    const wrongPinRequests = recordApiRequests(wrongPinPage)
    await wrongPinPage.goto(
      `${serverB!.url}/?q=${encodeURIComponent('case:yes shared_needle')}&mount=${encodeURIComponent(MOUNT_UNICODE)}&snapshot_id=${encodeURIComponent(fixture.genA)}`,
    )
    const wrongPinPrompt = wrongPinPage.locator('.search-mount-unavailable')
    await expect(wrongPinPrompt).toBeVisible()
    await expect(wrongPinPrompt).toContainText(fixture.genA)
    await expect(wrongPinPrompt).toContainText('No unscoped fallback')
    const wrongPinUrl = wrongPinPage.url()
    await wrongPinPage.waitForTimeout(150)
    expect(searchRecords(wrongPinRequests)).toHaveLength(0)
    await wrongPinPage.locator('#search').focus()
    await wrongPinPage.locator('#search').press('Enter')
    await wrongPinPage.waitForTimeout(200)
    expect(searchRecords(wrongPinRequests)).toHaveLength(0)
    expect(wrongPinPage.url()).toBe(wrongPinUrl)
    await expect(wrongPinPrompt).toBeVisible()
    await wrongPinPrompt.locator('.search-mount-unavailable-clear').click()
    await expect(wrongPinPage.locator('.search-scope')).toHaveCount(0)
    await expect(wrongPinPage.locator('.hit').first()).toBeVisible()
    await expect(wrongPinPage.locator('#results')).toContainText('TARGET_B_MARKER')
    const wrongPinSearch = searchRecords(wrongPinRequests)
    expect(wrongPinSearch).toHaveLength(1)
    expect(wrongPinSearch[0].url.searchParams.has('mount')).toBe(false)
    expect(wrongPinSearch[0].url.searchParams.get('snapshot_id')).toBe(fixture.genB)
    const wrongAfter = new URL(wrongPinPage.url())
    expect(wrongAfter.searchParams.has('mount')).toBe(false)
    expect(wrongAfter.searchParams.has('snapshot_id')).toBe(false)
    expect(
      searchRecords(wrongPinRequests).some(
        (r) => r.url.searchParams.get('snapshot_id') === fixture.genA,
      ),
    ).toBe(false)
    for (const record of wrongPinRequests) {
      if (apiPath(record) !== '/api/v1/search') {
        expect(record.url.searchParams.has('mount')).toBe(false)
      }
    }
    await wrongPinPage.close()
  })

  test('real TCP gated workspace discovery keeps pending scoped intent across Enter/draft/mode/Back-Forward without unscoped fallback', async ({
    page,
  }) => {
    expect(serverUnicodeSubset).toBeDefined()
    const server = serverUnicodeSubset!
    const gen = fixture.genUnicodeSubset
    const bmpUrl = (): URL => {
      const url = new URL(`${server.url}/`)
      url.searchParams.set('q', 'narrow_needle')
      url.searchParams.set('mode', 'full')
      url.searchParams.set('mount', UNICODE_BMP_MOUNT)
      url.searchParams.set('snapshot_id', gen)
      return url
    }
    const suppUrl = (): URL => {
      const url = new URL(`${server.url}/`)
      url.searchParams.set('q', 'narrow_needle')
      url.searchParams.set('mode', 'full')
      url.searchParams.set('mount', UNICODE_SUPPLEMENTARY_MOUNT)
      url.searchParams.set('snapshot_id', gen)
      return url
    }
    const unknownUrl = (): URL => {
      const url = new URL(`${server.url}/`)
      url.searchParams.set('q', 'narrow_needle')
      url.searchParams.set('mode', 'full')
      url.searchParams.set('mount', 'not-captured')
      url.searchParams.set('snapshot_id', gen)
      return url
    }
    const installRealWorkspaceGate = async (
      targetPage: Page,
    ): Promise<{
      release: () => void
      fetched: Promise<void>
      requests: ApiRecord[]
    }> => {
      let release!: () => void
      const gate = new Promise<void>((resolve) => {
        release = resolve
      })
      let markFetched!: () => void
      const fetched = new Promise<void>((resolve) => {
        markFetched = resolve
      })
      await targetPage.route('**/api/v1/workspace**', async (route) => {
        // Fetch the REAL workspace response over TCP, then delay only the
        // browser-visible fulfillment; payload is never forged or modified.
        const response = await route.fetch()
        expect(response.status()).toBe(200)
        markFetched()
        await gate
        await route.fulfill({ response })
      })
      return { release, fetched, requests: recordApiRequests(targetPage) }
    }

    // Legal supplementary mount scoped URL: original Enter and edited-draft
    // Enter while the real workspace response is held issue zero searches and
    // preserve URL/pin; release runs exactly one verified scoped search.
    const legalPage = await page.context().newPage()
    const legalGate = await installRealWorkspaceGate(legalPage)
    const legalStarted = legalPage.goto(suppUrl().toString())
    await legalGate.fetched
    await legalStarted
    await expect(legalPage.locator('#search')).toHaveValue('narrow_needle')
    const legalUrlBefore = legalPage.url()
    await legalPage.waitForTimeout(150)
    expect(searchRecords(legalGate.requests)).toHaveLength(0)
    await expect(legalPage.locator('.hit')).toHaveCount(0)
    await legalPage.locator('#search').focus()
    await legalPage.locator('#search').press('Enter')
    await legalPage.waitForTimeout(200)
    expect(searchRecords(legalGate.requests)).toHaveLength(0)
    expect(legalPage.url()).toBe(legalUrlBefore)
    await expect(legalPage.locator('#search')).toHaveValue('narrow_needle')
    await legalPage.locator('#search').fill('changed draft')
    await legalPage.locator('#search').press('Enter')
    await legalPage.waitForTimeout(200)
    expect(searchRecords(legalGate.requests)).toHaveLength(0)
    expect(legalPage.url()).toBe(legalUrlBefore)
    await expect(legalPage.locator('.hit')).toHaveCount(0)

    legalGate.release()
    await expect(legalPage.locator('.search-scope')).toContainText(
      `Full-text scope: ${UNICODE_SUPPLEMENTARY_MOUNT}`,
    )
    await expect(legalPage.locator('.group[data-path] .file-link')).toHaveText([
      `${UNICODE_SUPPLEMENTARY_MOUNT}/src/only.c`,
    ])
    await expect(legalPage.locator('#results')).toContainText('supp_only')
    await expect(legalPage.locator('#results')).not.toContainText('bmp_only')
    await expect.poll(() => searchRecords(legalGate.requests).length).toBe(1)
    const legalReq = searchRecords(legalGate.requests)[0]
    expect(legalReq.url.searchParams.get('mount')).toBe(UNICODE_SUPPLEMENTARY_MOUNT)
    expect(legalReq.url.searchParams.get('snapshot_id')).toBe(gen)
    expect(legalReq.url.searchParams.get('scope_evidence')).toBe('1')
    expect(legalReq.url.searchParams.get('q')).toBe('narrow_needle')
    expect(legalReq.url.searchParams.get('offset')).toBe('0')
    expect(legalReq.url.searchParams.get('limit')).toBe('100')
    expect(legalReq.cookie).toBeUndefined()
    expect(legalReq.rawUrl).toContain(
      `mount=${encodeURIComponent(UNICODE_SUPPLEMENTARY_MOUNT)}`,
    )
    await expect(legalPage.locator('#search')).toHaveValue('narrow_needle')
    const legalAfter = new URL(legalPage.url())
    expect(legalAfter.searchParams.get('mount')).toBe(UNICODE_SUPPLEMENTARY_MOUNT)
    expect(legalAfter.searchParams.get('snapshot_id')).toBe(gen)
    expect(legalAfter.searchParams.get('q')).toBe('narrow_needle')
    await legalPage.close()

    // Unknown/uncaptured scoped URL during the same real gate window: Enter and
    // draft Enter issue zero unscoped searches; release yields unresolved
    // prompt with URL/pin preserved; Enter stays blocked; explicit clear sends
    // exactly one unscoped request and renders both mounts' hits.
    const unknownPage = await page.context().newPage()
    const unknownGate = await installRealWorkspaceGate(unknownPage)
    const unknownStarted = unknownPage.goto(unknownUrl().toString())
    await unknownGate.fetched
    await unknownStarted
    await expect(unknownPage.locator('#search')).toHaveValue('narrow_needle')
    const unknownUrlBefore = unknownPage.url()
    await unknownPage.waitForTimeout(150)
    expect(searchRecords(unknownGate.requests)).toHaveLength(0)
    await unknownPage.locator('#search').focus()
    await unknownPage.locator('#search').press('Enter')
    await unknownPage.waitForTimeout(200)
    expect(searchRecords(unknownGate.requests)).toHaveLength(0)
    expect(unknownPage.url()).toBe(unknownUrlBefore)
    await unknownPage.locator('#search').fill('changed draft')
    await unknownPage.locator('#search').press('Enter')
    await unknownPage.waitForTimeout(200)
    expect(searchRecords(unknownGate.requests)).toHaveLength(0)
    expect(unknownPage.url()).toBe(unknownUrlBefore)

    unknownGate.release()
    const unknownPrompt = unknownPage.locator('.search-mount-unavailable')
    await expect(unknownPrompt).toBeVisible()
    await expect(unknownPrompt).toContainText('not-captured')
    await expect(unknownPage.locator('.hit')).toHaveCount(0)
    await unknownPage.waitForTimeout(200)
    expect(searchRecords(unknownGate.requests)).toHaveLength(0)
    expect(unknownPage.url()).toBe(unknownUrlBefore)
    await unknownPage.locator('#search').focus()
    await unknownPage.locator('#search').press('Enter')
    await unknownPage.waitForTimeout(200)
    expect(searchRecords(unknownGate.requests)).toHaveLength(0)
    expect(unknownPage.url()).toBe(unknownUrlBefore)
    await expect(unknownPrompt).toBeVisible()
    await unknownPrompt.locator('.search-mount-unavailable-clear').click()
    await expect(unknownPage.locator('.hit')).toHaveCount(2)
    await expect(unknownPage.locator('#results')).toContainText('bmp_only')
    await expect(unknownPage.locator('#results')).toContainText('supp_only')
    const unknownSearch = searchRecords(unknownGate.requests)
    expect(unknownSearch).toHaveLength(1)
    expect(unknownSearch[0].url.searchParams.has('mount')).toBe(false)
    expect(unknownSearch[0].url.searchParams.get('snapshot_id')).toBe(gen)
    expect(unknownSearch[0].url.searchParams.get('q')).toBe('narrow_needle')
    const unknownAfter = new URL(unknownPage.url())
    expect(unknownAfter.searchParams.get('q')).toBe('narrow_needle')
    expect(unknownAfter.searchParams.has('mount')).toBe(false)
    expect(unknownAfter.searchParams.has('snapshot_id')).toBe(false)
    await unknownPage.waitForTimeout(150)
    expect(searchRecords(unknownGate.requests)).toHaveLength(1)
    await unknownPage.close()

    // Mode switch while pending: File view runs explicitly unscoped with no
    // /search; late catalog release cannot overwrite File; returning to Full
    // resumes the pending scope and executes exactly one verified scoped search.
    const modePage = await page.context().newPage()
    const modeGate = await installRealWorkspaceGate(modePage)
    const modeStarted = modePage.goto(bmpUrl().toString())
    await modeGate.fetched
    await modeStarted
    await expect(modePage.locator('#search')).toHaveValue('narrow_needle')
    await modePage.locator('#search-mode').selectOption('file')
    await expect(modePage.locator('#results')).toContainText('No files.')
    expect(searchRecords(modeGate.requests)).toHaveLength(0)
    const fileModeUrl = new URL(modePage.url())
    expect(fileModeUrl.searchParams.get('mode')).toBe('file')
    expect(fileModeUrl.searchParams.has('mount')).toBe(false)
    modeGate.release()
    await modePage.waitForTimeout(250)
    expect(modePage.url()).toBe(fileModeUrl.toString())
    expect(searchRecords(modeGate.requests)).toHaveLength(0)
    await expect(modePage.locator('.search-scope')).toHaveCount(0)
    await expect(modePage.locator('#results')).toContainText('No files.')

    await modePage.locator('#search-mode').selectOption('full')
    await expect(modePage.locator('.search-scope')).toContainText(
      `Full-text scope: ${UNICODE_BMP_MOUNT}`,
    )
    await expect(modePage.locator('.group[data-path] .file-link')).toHaveText([
      `${UNICODE_BMP_MOUNT}/src/only.c`,
    ])
    await expect(modePage.locator('#results')).toContainText('bmp_only')
    await expect(modePage.locator('#results')).not.toContainText('supp_only')
    await expect.poll(() => searchRecords(modeGate.requests).length).toBe(1)
    const modeReq = searchRecords(modeGate.requests)[0]
    expect(modeReq.url.searchParams.get('mount')).toBe(UNICODE_BMP_MOUNT)
    expect(modeReq.url.searchParams.get('snapshot_id')).toBe(gen)
    expect(modeReq.url.searchParams.get('q')).toBe('narrow_needle')
    expect(modeReq.cookie).toBeUndefined()
    expect(new URL(modePage.url()).searchParams.get('mount')).toBe(
      UNICODE_BMP_MOUNT,
    )
    expect(new URL(modePage.url()).searchParams.get('snapshot_id')).toBe(gen)
    await modePage.close()

    // Unscoped Full page with late workspace discovery still searches All
    // mounts normally. A same-document history entry to a scoped URL creates a
    // pending intent; browser Back returns to the explicit unscoped URL and
    // stale catalog release cannot overwrite it; browser Forward then verifies
    // the scoped URL and runs one verified scoped request.
    const historyPage = await page.context().newPage()
    const historyGate = await installRealWorkspaceGate(historyPage)
    const historyStarted = historyPage.goto(
      `${server.url}/?q=${encodeURIComponent('narrow_needle')}`,
    )
    await historyGate.fetched
    await historyStarted
    await expect(historyPage.locator('.hit')).toHaveCount(2)
    await expect(historyPage.locator('#results')).toContainText('bmp_only')
    await expect(historyPage.locator('#results')).toContainText('supp_only')
    await expect(historyPage.locator('#search-mount-wrap')).toBeHidden()
    expect(searchRecords(historyGate.requests)).toHaveLength(1)
    expect(searchRecords(historyGate.requests)[0].url.searchParams.has('mount')).toBe(false)
    const scopedEntry = suppUrl()
    await historyPage.evaluate((nextUrl) => {
      history.pushState({}, '', nextUrl)
      window.dispatchEvent(new PopStateEvent('popstate'))
    }, `${scopedEntry.pathname}${scopedEntry.search}`)
    await expect(historyPage.locator('#search')).toHaveValue('narrow_needle')
    await historyPage.waitForTimeout(150)
    expect(searchRecords(historyGate.requests)).toHaveLength(1)
    await historyPage.locator('#search').focus()
    await historyPage.locator('#search').press('Enter')
    await historyPage.waitForTimeout(200)
    expect(searchRecords(historyGate.requests)).toHaveLength(1)

    await historyPage.goBack()
    await expect(historyPage.locator('.hit')).toHaveCount(2)
    await expect(historyPage.locator('.search-scope')).toHaveCount(0)
    const backUrl = new URL(historyPage.url())
    expect(backUrl.searchParams.get('q')).toBe('narrow_needle')
    expect(backUrl.searchParams.has('mount')).toBe(false)
    await expect.poll(() => searchRecords(historyGate.requests).length).toBe(2)
    expect(searchRecords(historyGate.requests)[1].url.searchParams.has('mount')).toBe(false)

    historyGate.release()
    await historyPage.waitForTimeout(250)
    expect(new URL(historyPage.url()).searchParams.has('mount')).toBe(false)
    await expect(historyPage.locator('.hit')).toHaveCount(2)
    await expect(historyPage.locator('.search-scope')).toHaveCount(0)
    expect(searchRecords(historyGate.requests)).toHaveLength(2)

    await historyPage.goForward()
    await expect(historyPage.locator('.search-scope')).toContainText(
      `Full-text scope: ${UNICODE_SUPPLEMENTARY_MOUNT}`,
    )
    await expect(historyPage.locator('.group[data-path] .file-link')).toHaveText([
      `${UNICODE_SUPPLEMENTARY_MOUNT}/src/only.c`,
    ])
    await expect(historyPage.locator('#results')).toContainText('supp_only')
    await expect(historyPage.locator('#results')).not.toContainText('bmp_only')
    await expect.poll(() => searchRecords(historyGate.requests).length).toBe(3)
    const forwardReq = searchRecords(historyGate.requests)[2]
    expect(forwardReq.url.searchParams.get('mount')).toBe(
      UNICODE_SUPPLEMENTARY_MOUNT,
    )
    expect(forwardReq.url.searchParams.get('snapshot_id')).toBe(gen)
    expect(new URL(historyPage.url()).searchParams.get('mount')).toBe(
      UNICODE_SUPPLEMENTARY_MOUNT,
    )
    await historyPage.close()
  })

  test('real empty Full URL scope lifecycle: Back to pure welcome clears stale pending, empty-query scoped URLs verify or explain before first search', async ({
    page,
  }) => {
    expect(serverUnicodeSubset).toBeDefined()
    const server = serverUnicodeSubset!
    const gen = fixture.genUnicodeSubset
    const installToggleWorkspaceGate = async (
      targetPage: Page,
    ): Promise<{
      requests: ApiRecord[]
      arm: () => { fetched: Promise<void>; release: () => void }
    }> => {
      let holdWorkspace = false
      let gate: Promise<void> | null = null
      let releaseGate: (() => void) | null = null
      let markFetched: (() => void) | null = null
      await targetPage.route('**/api/v1/workspace**', async (route) => {
        const response = await route.fetch()
        expect(response.status()).toBe(200)
        if (holdWorkspace && markFetched) {
          const mark = markFetched
          markFetched = null
          mark()
        }
        if (holdWorkspace && gate) await gate
        await route.fulfill({ response })
      })
      return {
        requests: recordApiRequests(targetPage),
        arm: () => {
          holdWorkspace = true
          let release!: () => void
          gate = new Promise<void>((resolve) => {
            release = resolve
          })
          let mark!: () => void
          const fetched = new Promise<void>((resolve) => {
            mark = resolve
          })
          markFetched = mark
          return {
            fetched,
            release: () => {
              holdWorkspace = false
              release()
            },
          }
        },
      }
    }

    // Normal UI flow on `/`: select the supplementary mount with empty query,
    // search needle -> scoped result. Reload that scoped URL while its real
    // workspace response is gated, wait for pending, then browser Back to the
    // previous empty `/` entry. A new query on that welcome page is All mounts
    // and the stale pending release must not revive the old scope.
    const page1 = await page.context().newPage()
    const p1 = await installToggleWorkspaceGate(page1)
    await page1.goto(`${server.url}/`)
    await expect(page1.locator('#search-mount-wrap')).toBeVisible()
    await page1.locator('#search-mount').selectOption(UNICODE_SUPPLEMENTARY_MOUNT)
    await expect(page1.locator('#search')).toHaveValue('')
    const rootUrl = page1.url()
    expect(new URL(rootUrl).searchParams.has('mount')).toBe(false)
    expect(new URL(rootUrl).searchParams.has('q')).toBe(false)
    expect(searchRecords(p1.requests)).toHaveLength(0)
    await page1.locator('#search').fill('narrow_needle')
    await page1.locator('#search').press('Enter')
    await expect(page1.locator('.search-scope')).toContainText(
      `Full-text scope: ${UNICODE_SUPPLEMENTARY_MOUNT}`,
    )
    await expect(page1.locator('.group[data-path] .file-link')).toHaveText([
      `${UNICODE_SUPPLEMENTARY_MOUNT}/src/only.c`,
    ])
    await expect(page1.locator('#results')).toContainText('supp_only')
    await expect(page1.locator('#results')).not.toContainText('bmp_only')
    await expect.poll(() => searchRecords(p1.requests).length).toBe(1)
    expect(searchRecords(p1.requests)[0].url.searchParams.get('mount')).toBe(
      UNICODE_SUPPLEMENTARY_MOUNT,
    )
    expect(new URL(page1.url()).searchParams.get('mount')).toBe(
      UNICODE_SUPPLEMENTARY_MOUNT,
    )

    const p1Gate = p1.arm()
    await page1.reload()
    await p1Gate.fetched
    await expect(page1.locator('.search-mount-pending')).toBeVisible()
    await expect(page1.locator('#search')).toHaveValue('narrow_needle')
    expect(searchRecords(p1.requests)).toHaveLength(1)

    await page1.goBack()
    await expect(page1.locator('#search')).toHaveValue('')
    await expect(page1.locator('#welcome')).toBeVisible()
    await expect(page1.locator('.search-mount-pending')).toHaveCount(0)
    expect(new URL(page1.url()).searchParams.size).toBe(0)
    expect(searchRecords(p1.requests)).toHaveLength(1)

    // First query while the stale catalog gate is still held is normal All
    // mounts.
    await page1.locator('#search').fill('narrow_needle')
    await page1.locator('#search').press('Enter')
    await expect(page1.locator('.hit')).toHaveCount(2)
    await expect(page1.locator('#results')).toContainText('bmp_only')
    await expect(page1.locator('#results')).toContainText('supp_only')
    await expect(page1.locator('.search-scope')).toHaveCount(0)
    await expect(page1.locator('.search-mount-pending')).toHaveCount(0)
    await expect.poll(() => searchRecords(p1.requests).length).toBe(2)
    const p1Unscoped = searchRecords(p1.requests)[1]
    expect(p1Unscoped.url.searchParams.has('mount')).toBe(false)
    expect(p1Unscoped.url.searchParams.get('snapshot_id')).toBe(gen)
    expect(p1Unscoped.url.searchParams.get('q')).toBe('narrow_needle')
    const p1After = new URL(page1.url())
    expect(p1After.searchParams.get('q')).toBe('narrow_needle')
    expect(p1After.searchParams.has('mount')).toBe(false)
    expect(p1After.searchParams.has('snapshot_id')).toBe(false)

    // Releasing the stale reload verification must not push the old scoped URL
    // or replace the unscoped results.
    p1Gate.release()
    await page1.waitForTimeout(250)
    expect(searchRecords(p1.requests)).toHaveLength(2)
    expect(new URL(page1.url()).searchParams.get('q')).toBe('narrow_needle')
    expect(new URL(page1.url()).searchParams.has('mount')).toBe(false)
    await expect(page1.locator('.hit')).toHaveCount(2)
    await expect(page1.locator('.search-scope')).toHaveCount(0)
    await expect(page1.locator('.search-mount-pending')).toHaveCount(0)
    await page1.close()

    // Empty-query legal scoped URL: bootstrap must keep URL/pending placeholder
    // and complete verification; first user query runs scoped for that mount.
    const legalPage = await page.context().newPage()
    const legal = await installToggleWorkspaceGate(legalPage)
    const legalGate = legal.arm()
    const legalUrl = new URL(`${server.url}/`)
    legalUrl.searchParams.set('mode', 'full')
    legalUrl.searchParams.set('snapshot_id', gen)
    legalUrl.searchParams.set('mount', UNICODE_SUPPLEMENTARY_MOUNT)
    const legalStarted = legalPage.goto(legalUrl.toString())
    await legalGate.fetched
    await legalStarted
    await expect(legalPage.locator('.search-mount-pending')).toBeVisible()
    await expect(legalPage.locator('#search')).toHaveValue('')
    const legalPendingUrl = new URL(legalPage.url())
    expect(legalPendingUrl.searchParams.get('mode')).toBe('full')
    expect(legalPendingUrl.searchParams.get('snapshot_id')).toBe(gen)
    expect(legalPendingUrl.searchParams.get('mount')).toBe(
      UNICODE_SUPPLEMENTARY_MOUNT,
    )
    expect(legalPendingUrl.searchParams.has('q')).toBe(false)
    expect(searchRecords(legal.requests)).toHaveLength(0)

    legalGate.release()
    await expect(legalPage.locator('.search-mount-pending')).toHaveCount(0)
    await expect(legalPage.locator('#search-mount-wrap')).toBeVisible()
    await expect(legalPage.locator('#search-mount')).toHaveValue(
      UNICODE_SUPPLEMENTARY_MOUNT,
    )
    const legalVerifiedUrl = new URL(legalPage.url())
    expect(legalVerifiedUrl.searchParams.get('mode')).toBe('full')
    expect(legalVerifiedUrl.searchParams.get('snapshot_id')).toBe(gen)
    expect(legalVerifiedUrl.searchParams.get('mount')).toBe(
      UNICODE_SUPPLEMENTARY_MOUNT,
    )
    expect(legalVerifiedUrl.searchParams.has('q')).toBe(false)
    expect(searchRecords(legal.requests)).toHaveLength(0)

    await legalPage.locator('#search').fill('narrow_needle')
    await legalPage.locator('#search').press('Enter')
    await expect(legalPage.locator('.search-scope')).toContainText(
      `Full-text scope: ${UNICODE_SUPPLEMENTARY_MOUNT}`,
    )
    await expect(legalPage.locator('.group[data-path] .file-link')).toHaveText([
      `${UNICODE_SUPPLEMENTARY_MOUNT}/src/only.c`,
    ])
    await expect(legalPage.locator('#results')).toContainText('supp_only')
    await expect(legalPage.locator('#results')).not.toContainText('bmp_only')
    await expect.poll(() => searchRecords(legal.requests).length).toBe(1)
    const legalSearch = searchRecords(legal.requests)[0]
    expect(legalSearch.url.searchParams.get('mount')).toBe(
      UNICODE_SUPPLEMENTARY_MOUNT,
    )
    expect(legalSearch.url.searchParams.get('snapshot_id')).toBe(gen)
    expect(legalSearch.url.searchParams.get('q')).toBe('narrow_needle')
    const legalFinalUrl = new URL(legalPage.url())
    expect(legalFinalUrl.searchParams.get('q')).toBe('narrow_needle')
    expect(legalFinalUrl.searchParams.get('mount')).toBe(
      UNICODE_SUPPLEMENTARY_MOUNT,
    )
    expect(legalFinalUrl.searchParams.get('snapshot_id')).toBe(gen)
    await legalPage.close()

    // Empty-query invalid scoped URLs (unknown, empty, missing pin, wrong pin)
    // reach an interactive unresolved prompt; Enter is blocked and explicit
    // clear returns to ordinary `/` where the first query is unscoped.
    const badPage = await page.context().newPage()
    const badRequests = recordApiRequests(badPage)
    const badCases: Array<{
      name: string
      build: (url: URL) => void
      expected: string
    }> = [
      {
        name: 'unknown',
        build: (url) => {
          url.searchParams.set('mode', 'full')
          url.searchParams.set('snapshot_id', gen)
          url.searchParams.set('mount', 'not-captured')
        },
        expected: 'not-captured',
      },
      {
        name: 'empty',
        build: (url) => {
          url.searchParams.set('mode', 'full')
          url.searchParams.set('snapshot_id', gen)
          url.searchParams.set('mount', '')
        },
        expected: 'empty',
      },
      {
        name: 'missing-pin',
        build: (url) => {
          url.searchParams.set('mode', 'full')
          url.searchParams.set('mount', UNICODE_SUPPLEMENTARY_MOUNT)
        },
        expected: 'snapshot_id',
      },
      {
        name: 'wrong-pin',
        build: (url) => {
          url.searchParams.set('mode', 'full')
          url.searchParams.set('snapshot_id', 'old-pin-empty-query')
          url.searchParams.set('mount', UNICODE_SUPPLEMENTARY_MOUNT)
        },
        expected: 'old-pin-empty-query',
      },
    ]
    for (const c of badCases) {
      const before = searchRecords(badRequests).length
      const url = new URL(`${server.url}/`)
      c.build(url)
      await badPage.goto(url.toString())
      const prompt = badPage.locator('.search-mount-unavailable')
      await expect(prompt).toBeVisible()
      await expect(prompt).toContainText(c.expected)
      const promptUrl = badPage.url()
      const promptParams = new URL(promptUrl).searchParams
      if (c.name === 'empty') {
        expect(promptParams.get('mount')).toBe('')
      } else {
        expect(promptParams.get('mount')).not.toBeNull()
      }
      await badPage.waitForTimeout(150)
      expect(searchRecords(badRequests)).toHaveLength(before)
      await badPage.locator('#search').fill('narrow_needle')
      await badPage.locator('#search').press('Enter')
      await badPage.waitForTimeout(200)
      expect(searchRecords(badRequests)).toHaveLength(before)
      expect(badPage.url()).toBe(promptUrl)
      await expect(prompt).toBeVisible()

      await prompt.locator('.search-mount-unavailable-clear').click()
      await expect.poll(() => new URL(badPage.url()).searchParams.size).toBe(0)
      await expect(badPage.locator('#stats')).toContainText('2 files')
      await expect(badPage.locator('.search-mount-unavailable')).toHaveCount(0)
      await badPage.locator('#search').fill('narrow_needle')
      await badPage.locator('#search').press('Enter')
      await expect(badPage.locator('.hit')).toHaveCount(2)
      await expect(badPage.locator('#results')).toContainText('bmp_only')
      await expect(badPage.locator('#results')).toContainText('supp_only')
      await expect(badPage.locator('.search-scope')).toHaveCount(0)
      await expect.poll(() => searchRecords(badRequests).length).toBe(before + 1)
      const unscoped = searchRecords(badRequests)[before]
      expect(unscoped.url.searchParams.has('mount')).toBe(false)
      expect(unscoped.url.searchParams.get('snapshot_id')).toBe(gen)
      expect(unscoped.url.searchParams.get('q')).toBe('narrow_needle')
      const after = new URL(badPage.url())
      expect(after.searchParams.get('q')).toBe('narrow_needle')
      expect(after.searchParams.has('mount')).toBe(false)
      expect(after.searchParams.has('snapshot_id')).toBe(false)
      expect(after.searchParams.size).toBe(1)
    }
    await badPage.close()
  })

  test('real scope_evidence=1 first page and continuation match direct GET and every scoped page carries evidence while All mounts stays legacy', async ({
    page,
  }) => {
    expect(serverB).toBeDefined()
    const server = serverB!
    const requests = recordApiRequests(page)
    const direct = async (q: string, offset: number) => {
      const response = await fetch(
        `${server.url}/api/v1/search?q=${encodeURIComponent(q)}&limit=100&offset=${offset}&snapshot_id=${encodeURIComponent(fixture.genB)}&mount=${encodeURIComponent(MOUNT_UNICODE)}&scope_evidence=1`,
      )
      expect(response.status).toBe(200)
      return (await response.json()) as {
        snapshot_id: string
        mount: string
        hits: Array<{ path: string; start_line: number; text: string }>
        next_offset: number | null
        complete: boolean
        truncated: boolean
      }
    }

    // All mounts keeps the exact legacy unscoped request shape across pages.
    await page.goto(`${server.url}/?q=page_needle`)
    await expect(page.locator('.hit')).toHaveCount(100)
    await expect(page.locator('.search-more')).toBeVisible()
    await expect(page.locator('.search-scope')).toHaveCount(0)
    let search = searchRecords(requests)
    expect(search).toHaveLength(1)
    expect([...search[0].url.searchParams.keys()].sort()).toEqual([
      'limit',
      'offset',
      'q',
      'snapshot_id',
    ])
    expect(search[0].url.searchParams.has('mount')).toBe(false)
    expect(search[0].url.searchParams.has('scope_evidence')).toBe(false)
    await page.locator('.search-more').click()
    await expect(page.locator('.hit')).toHaveCount(130)
    await expect(page.locator('.search-more')).toHaveCount(0)
    await expect(page.locator('.search-scope')).toHaveCount(0)
    search = searchRecords(requests)
    expect(search).toHaveLength(2)
    for (const [index, record] of search.entries()) {
      expect([...record.url.searchParams.keys()].sort()).toEqual([
        'limit',
        'offset',
        'q',
        'snapshot_id',
      ])
      expect(record.url.searchParams.has('mount')).toBe(false)
      expect(record.url.searchParams.has('scope_evidence')).toBe(false)
      expect(record.url.searchParams.get('offset')).toBe(String(index * 100))
      expect(record.url.searchParams.get('snapshot_id')).toBe(fixture.genB)
      expect(record.url.searchParams.get('q')).toBe('page_needle')
    }
    const unscopedUrl = new URL(page.url())
    expect(unscopedUrl.searchParams.get('q')).toBe('page_needle')
    expect(unscopedUrl.searchParams.has('mount')).toBe(false)

    // Explicit mount selection: first page has real evaluator scope evidence
    // and is field/oracle equal to direct GET scope_evidence=1.
    await page.locator('#search-mount').selectOption(MOUNT_UNICODE)
    await expect(page.locator('.search-scope')).toContainText(
      `Full-text scope: ${MOUNT_UNICODE}`,
    )
    await expect(page.locator('.search-scope')).toHaveAttribute('data-snapshot', fixture.genB)
    await expect(page.locator('.hit')).toHaveCount(100)
    const scopedUrl = page.url()
    const scopedFirstReq = searchRecords(requests).at(-1)!
    expect([...scopedFirstReq.url.searchParams.keys()].sort()).toEqual([
      'limit',
      'mount',
      'offset',
      'q',
      'scope_evidence',
      'snapshot_id',
    ])
    expect(scopedFirstReq.url.searchParams.get('scope_evidence')).toBe('1')
    expect(scopedFirstReq.url.searchParams.get('mount')).toBe(MOUNT_UNICODE)
    expect(scopedFirstReq.url.searchParams.get('snapshot_id')).toBe(fixture.genB)
    expect(scopedFirstReq.url.searchParams.get('q')).toBe('page_needle')
    expect(scopedFirstReq.url.searchParams.get('offset')).toBe('0')
    expect(scopedFirstReq.url.searchParams.get('limit')).toBe('100')
    expect(scopedFirstReq.rawUrl).toContain(`mount=${MOUNT_UNICODE_ENCODED}`)
    expect(scopedFirstReq.rawUrl).toContain('scope_evidence=1')
    const directFirst = await direct('page_needle', 0)
    expect(directFirst.snapshot_id).toBe(fixture.genB)
    expect(directFirst.mount).toBe(MOUNT_UNICODE)
    expect(directFirst.hits).toHaveLength(100)
    expect(directFirst.next_offset).toBe(100)
    const directFirstRows = directFirst.hits.map((h) => ({
      path: h.path,
      startLine: h.start_line,
      startChar: -1,
      text: h.text,
    }))
    expectRowsMatchOracle(await domHitRows(page), directFirstRows)

    // Real scoped continuation also matches same-pin/mount/q/offset GET
    // scope_evidence=1 and keeps the exact URL/pin/mount.
    await page.locator('.search-more').click()
    await expect(page.locator('.hit')).toHaveCount(130)
    await expect(page.locator('.search-more')).toHaveCount(0)
    await expect(page.locator('.search-scope-partial')).toHaveCount(0)
    expect(page.url()).toBe(scopedUrl)
    const scopedContinuationReq = searchRecords(requests).at(-1)!
    expect([...scopedContinuationReq.url.searchParams.keys()].sort()).toEqual([
      'limit',
      'mount',
      'offset',
      'q',
      'scope_evidence',
      'snapshot_id',
    ])
    expect(scopedContinuationReq.url.searchParams.get('scope_evidence')).toBe('1')
    expect(scopedContinuationReq.url.searchParams.get('mount')).toBe(MOUNT_UNICODE)
    expect(scopedContinuationReq.url.searchParams.get('snapshot_id')).toBe(fixture.genB)
    expect(scopedContinuationReq.url.searchParams.get('q')).toBe('page_needle')
    expect(scopedContinuationReq.url.searchParams.get('offset')).toBe('100')
    expect(scopedContinuationReq.url.searchParams.get('limit')).toBe('100')
    const directSecond = await direct('page_needle', 100)
    expect(directSecond.snapshot_id).toBe(fixture.genB)
    expect(directSecond.mount).toBe(MOUNT_UNICODE)
    expect(directSecond.hits).toHaveLength(30)
    expect(directSecond.next_offset).toBeNull()
    expect(directSecond.complete).toBe(true)
    const directSecondRows = directSecond.hits.map((h) => ({
      path: h.path,
      startLine: h.start_line,
      startChar: -1,
      text: h.text,
    }))
    expectRowsMatchOracle(await domHitRows(page), [
      ...directFirstRows,
      ...directSecondRows,
    ])
    const allSearch = searchRecords(requests)
    expect(allSearch).toHaveLength(4)
    const scoped = allSearch.filter((record) => record.url.searchParams.has('mount'))
    const unscoped = allSearch.filter((record) => !record.url.searchParams.has('mount'))
    expect(scoped).toHaveLength(2)
    expect(unscoped).toHaveLength(2)
    expect(
      scoped.every(
        (record) =>
          record.url.searchParams.get('scope_evidence') === '1' &&
          record.url.searchParams.get('mount') === MOUNT_UNICODE &&
          record.url.searchParams.get('snapshot_id') === fixture.genB &&
          record.url.searchParams.get('q') === 'page_needle',
      ),
    ).toBe(true)
    expect(
      unscoped.every(
        (record) =>
          !record.url.searchParams.has('scope_evidence') &&
          record.url.searchParams.get('snapshot_id') === fixture.genB &&
          record.url.searchParams.get('q') === 'page_needle',
      ),
    ).toBe(true)
  })

  test('real explicit old 8-field wire fixture with correct scoped filtering is rejected for normal and empty pages', async ({
    page,
  }) => {
    expect(serverB).toBeDefined()
    const server = serverB!
    const requests = recordApiRequests(page)
    let stripMount = true
    let strippedScoped = 0
    await page.route('**/api/v1/search**', async (route) => {
      const url = new URL(route.request().url())
      if (!url.searchParams.has('mount')) {
        await route.continue()
        return
      }
      // The real Rust backend filters correctly and returns #309 nine-field
      // evidence; strip only `mount` to emulate the exact old 8-field wire
      // shape without reading/restoring any sensitive old history/binary.
      const response = await route.fetch()
      expect(response.status()).toBe(200)
      const payload = (await response.json()) as Record<string, unknown>
      if (stripMount) {
        expect(payload.mount).toBe(url.searchParams.get('mount'))
        delete payload.mount
        strippedScoped += 1
      }
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(payload),
      })
    })
    const scopedUrl = (q: string) => {
      const url = new URL(`${server.url}/`)
      url.searchParams.set('q', q)
      url.searchParams.set('mount', MOUNT_UNICODE)
      url.searchParams.set('snapshot_id', fixture.genB)
      return url
    }
    const normal = scopedUrl('case:yes shared_needle')
    await page.goto(normal.toString())
    const box = page.locator('.search-scope-evidence-error')
    await expect(box).toBeVisible()
    await expect(box).toHaveAttribute('role', 'alert')
    await expect(box).toHaveAttribute('data-error-code', 'search_scope_evidence_unavailable')
    await expect(box).toHaveAttribute('data-http-status', '502')
    await expect(box).toContainText('scope evidence')
    await expect(box).toContainText('No unscoped fallback')
    await expect(page.locator('.hit')).toHaveCount(0)
    await expect(page.locator('.meta')).toHaveCount(0)
    await expect(page.locator('.search-scope')).toHaveCount(0)
    await expect(page.locator('.search-scope-empty')).toHaveCount(0)
    await expect(page.locator('.search-scope-partial')).toHaveCount(0)
    await expect(page.locator('.search-more')).toHaveCount(0)
    await expect(page.locator('#search')).toHaveValue('case:yes shared_needle')
    await expect(page.locator('#search-mount')).toHaveValue(MOUNT_UNICODE)
    const normalUrl = page.url()
    expect(new URL(normalUrl).searchParams.get('q')).toBe('case:yes shared_needle')
    expect(new URL(normalUrl).searchParams.get('mount')).toBe(MOUNT_UNICODE)
    expect(new URL(normalUrl).searchParams.get('snapshot_id')).toBe(fixture.genB)
    await page.waitForTimeout(150)
    let search = searchRecords(requests)
    expect(search).toHaveLength(1)
    expect(search[0].url.searchParams.has('mount')).toBe(true)
    expect(search[0].url.searchParams.get('scope_evidence')).toBe('1')
    expect(search[0].url.searchParams.get('snapshot_id')).toBe(fixture.genB)
    expect(search[0].url.searchParams.get('q')).toBe('case:yes shared_needle')
    expect(search[0].url.searchParams.get('offset')).toBe('0')
    expect(search[0].url.searchParams.get('limit')).toBe('100')
    expect(strippedScoped).toBe(1)

    // Explicit retry allows the same real scoped request to succeed once real
    // nine-field evidence is returned; no unscoped fallback is issued.
    stripMount = false
    await box.locator('.search-scope-evidence-retry').click()
    await expect(page.locator('.search-scope')).toContainText(
      `Full-text scope: ${MOUNT_UNICODE}`,
    )
    await expect(page.locator('.hit').first()).toBeVisible()
    await expect(box).toHaveCount(0)
    expect(page.url()).toBe(normalUrl)
    search = searchRecords(requests)
    expect(search).toHaveLength(2)
    for (const record of search) {
      expect(record.url.searchParams.get('scope_evidence')).toBe('1')
      expect(record.url.searchParams.get('mount')).toBe(MOUNT_UNICODE)
      expect(record.url.searchParams.get('snapshot_id')).toBe(fixture.genB)
      expect(record.url.searchParams.get('q')).toBe('case:yes shared_needle')
      expect(record.url.searchParams.get('offset')).toBe('0')
    }

    // Empty scoped response in old 8-field shape is also rejected, never
    // rendered as scoped empty/no matches.
    stripMount = true
    const empty = scopedUrl('case:yes no_such_old_wire_needle_xyz')
    await page.goto(empty.toString())
    await expect(box).toBeVisible()
    await expect(box).toContainText('scope evidence')
    await expect(box).toContainText('No unscoped fallback')
    await expect(page.locator('.hit')).toHaveCount(0)
    await expect(page.locator('.search-scope')).toHaveCount(0)
    await expect(page.locator('.search-scope-empty')).toHaveCount(0)
    await expect(page.locator('.search-scope-partial')).toHaveCount(0)
    await expect(page.locator('.meta')).toHaveCount(0)
    await expect(page.locator('#results')).not.toContainText('No matches')
    const emptyUrl = page.url()
    expect(new URL(emptyUrl).searchParams.get('mount')).toBe(MOUNT_UNICODE)
    expect(new URL(emptyUrl).searchParams.get('q')).toBe('case:yes no_such_old_wire_needle_xyz')
    await page.waitForTimeout(150)
    search = searchRecords(requests)
    expect(search).toHaveLength(3)
    const emptyReq = search.at(-1)!
    expect(emptyReq.url.searchParams.get('scope_evidence')).toBe('1')
    expect(emptyReq.url.searchParams.get('mount')).toBe(MOUNT_UNICODE)
    expect(emptyReq.url.searchParams.get('snapshot_id')).toBe(fixture.genB)
    expect(emptyReq.url.searchParams.get('q')).toBe('case:yes no_such_old_wire_needle_xyz')
    expect(strippedScoped).toBe(2)

    // Explicit clear is the only path to one unscoped request and clears URL/scope.
    const beforeClear = searchRecords(requests).length
    await box.locator('.search-scope-evidence-clear').click()
    await expect(box).toHaveCount(0)
    await expect(page.locator('.search-scope')).toHaveCount(0)
    await expect.poll(() => searchRecords(requests).length).toBe(beforeClear + 1)
    const clearedReq = searchRecords(requests).at(-1)!
    expect(clearedReq.url.searchParams.has('mount')).toBe(false)
    expect(clearedReq.url.searchParams.has('scope_evidence')).toBe(false)
    expect(clearedReq.url.searchParams.get('snapshot_id')).toBe(fixture.genB)
    expect(clearedReq.url.searchParams.get('q')).toBe('case:yes no_such_old_wire_needle_xyz')
    const clearedUrl = new URL(page.url())
    expect(clearedUrl.searchParams.get('q')).toBe('case:yes no_such_old_wire_needle_xyz')
    expect(clearedUrl.searchParams.has('mount')).toBe(false)
    expect(clearedUrl.searchParams.has('snapshot_id')).toBe(false)
    await expect(page.locator('#search-mount')).toHaveValue('')
  })

  test('real 500/501 per-file cap tail distinguishes complete vs truncated empty pages with no continuation and per-page evidence', async ({
    page,
  }) => {
    expect(serverB).toBeDefined()
    const server = serverB!
    const direct = async (q: string, offset: number) => {
      const response = await fetch(
        `${server.url}/api/v1/search?q=${encodeURIComponent(q)}&limit=100&offset=${offset}&snapshot_id=${encodeURIComponent(fixture.genB)}&mount=${encodeURIComponent(MOUNT_UNICODE)}&scope_evidence=1`,
      )
      expect(response.status).toBe(200)
      return (await response.json()) as {
        snapshot_id: string
        mount: string
        hits: Array<{ path: string; start_line: number; text: string }>
        next_offset: number | null
        complete: boolean
        truncated: boolean
      }
    }
    const tail500 = await direct('dense500_needle', 500)
    expect(tail500.snapshot_id).toBe(fixture.genB)
    expect(tail500.mount).toBe(MOUNT_UNICODE)
    expect(tail500.hits).toEqual([])
    expect(tail500.complete).toBe(true)
    expect(tail500.truncated).toBe(false)
    expect(tail500.next_offset).toBeNull()
    const tail501 = await direct('dense501_needle', 500)
    expect(tail501.snapshot_id).toBe(fixture.genB)
    expect(tail501.mount).toBe(MOUNT_UNICODE)
    expect(tail501.hits).toEqual([])
    expect(tail501.complete).toBe(false)
    expect(tail501.truncated).toBe(true)
    expect(tail501.next_offset).toBeNull()
    const last500 = await direct('dense500_needle', 400)
    expect(last500.hits).toHaveLength(100)
    expect(last500.complete).toBe(true)
    expect(last500.truncated).toBe(false)
    expect(last500.next_offset).toBeNull()
    const last501 = await direct('dense501_needle', 400)
    expect(last501.hits).toHaveLength(100)
    expect(last501.complete).toBe(false)
    expect(last501.truncated).toBe(true)
    expect(last501.next_offset).toBeNull()

    const requests = recordApiRequests(page)
    const scopedUrl = (q: string) => {
      const url = new URL(`${server.url}/`)
      url.searchParams.set('q', q)
      url.searchParams.set('mount', MOUNT_UNICODE)
      url.searchParams.set('snapshot_id', fixture.genB)
      return url
    }
    const runPaged = async (
      q: string,
      finalComplete: boolean,
    ) => {
      await page.goto(scopedUrl(q).toString())
      await expect(page.locator('.hit')).toHaveCount(100)
      for (const count of [200, 300, 400, 500]) {
        await expect(page.locator('.search-more')).toBeEnabled()
        await page.locator('.search-more').click()
        await expect(page.locator('.hit')).toHaveCount(count)
      }
      await expect(page.locator('.search-more')).toHaveCount(0)
      await expect(page.locator('.search-scope')).toContainText(
        `Full-text scope: ${MOUNT_UNICODE}`,
      )
      if (finalComplete) {
        await expect(page.locator('.search-scope-partial')).toHaveCount(0)
      } else {
        await expect(
          page.locator('.search-scope-partial.search-scope-truncated'),
        ).toBeVisible()
        await expect(page.locator('.search-scope-partial')).toContainText(
          'No Load more',
        )
        await expect(page.locator('.meta')).toContainText('(truncated)')
      }
      const rows = await domHitRows(page)
      expect(rows).toHaveLength(500)
      const scoped = searchRecords(requests).filter(
        (record) => record.url.searchParams.get('q') === q,
      )
      expect(scoped).toHaveLength(5)
      expect(
        scoped.map((record) => record.url.searchParams.get('offset')),
      ).toEqual(['0', '100', '200', '300', '400'])
      for (const record of scoped) {
        expect([...record.url.searchParams.keys()].sort()).toEqual([
          'limit',
          'mount',
          'offset',
          'q',
          'scope_evidence',
          'snapshot_id',
        ])
        expect(record.url.searchParams.get('scope_evidence')).toBe('1')
        expect(record.url.searchParams.get('mount')).toBe(MOUNT_UNICODE)
        expect(record.url.searchParams.get('snapshot_id')).toBe(fixture.genB)
        expect(record.url.searchParams.get('limit')).toBe('100')
      }
      return rows
    }
    const rows500 = await runPaged('dense500_needle', true)
    const rows501 = await runPaged('dense501_needle', false)
    expectRowsMatchOracle(
      rows500.slice(-100),
      last500.hits.map((h) => ({
        path: h.path,
        startLine: h.start_line,
        startChar: -1,
        text: h.text,
      })),
    )
    expectRowsMatchOracle(
      rows501.slice(-100),
      last501.hits.map((h) => ({
        path: h.path,
        startLine: h.start_line,
        startChar: -1,
        text: h.text,
      })),
    )
    expect(searchRecords(requests).filter((record) => !record.url.searchParams.has('mount'))).toHaveLength(0)
  })

  test('real NFC/NFD literal mounts stay distinct and dirty live worktree never leaks into pinned scoped evidence', async ({
    page,
  }) => {
    expect(serverB).toBeDefined()
    const server = serverB!
    const direct = async (q: string, mount: string) => {
      const response = await fetch(
        `${server.url}/api/v1/search?q=${encodeURIComponent(q)}&limit=100&offset=0&snapshot_id=${encodeURIComponent(fixture.genB)}&mount=${encodeURIComponent(mount)}&scope_evidence=1`,
      )
      expect(response.status).toBe(200)
      return (await response.json()) as {
        snapshot_id: string
        mount: string
        hits: Array<{ path: string; start_line: number; text: string }>
        next_offset: number | null
        complete: boolean
        truncated: boolean
      }
    }
    expect(MOUNT_NFC).not.toBe(MOUNT_NFD)
    expect(encodeURIComponent(MOUNT_NFC)).toBe('z%C3%A9')
    expect(encodeURIComponent(MOUNT_NFD)).toBe('ze%CC%81')
    expect(encodeURIComponent(MOUNT_NFC)).not.toBe(encodeURIComponent(MOUNT_NFD))
    const directNfc = await direct(NFC_ONLY_NEEDLE, MOUNT_NFC)
    expect(directNfc.snapshot_id).toBe(fixture.genB)
    expect(directNfc.mount).toBe(MOUNT_NFC)
    expect(directNfc.hits.map((hit) => hit.path)).toEqual([
      `${MOUNT_NFC}/src/same.c`,
    ])
    const directNfd = await direct(NFD_ONLY_NEEDLE, MOUNT_NFD)
    expect(directNfd.snapshot_id).toBe(fixture.genB)
    expect(directNfd.mount).toBe(MOUNT_NFD)
    expect(directNfd.hits.map((hit) => hit.path)).toEqual([
      `${MOUNT_NFD}/src/same.c`,
    ])
    const crossNfcNeedleOnNfd = await direct(NFC_ONLY_NEEDLE, MOUNT_NFD)
    expect(crossNfcNeedleOnNfd.mount).toBe(MOUNT_NFD)
    expect(crossNfcNeedleOnNfd.hits).toEqual([])
    expect(crossNfcNeedleOnNfd.complete).toBe(true)
    expect(crossNfcNeedleOnNfd.truncated).toBe(false)
    const crossNfdNeedleOnNfc = await direct(NFD_ONLY_NEEDLE, MOUNT_NFC)
    expect(crossNfdNeedleOnNfc.mount).toBe(MOUNT_NFC)
    expect(crossNfdNeedleOnNfc.hits).toEqual([])
    expect(literalOracle(fixture.blobsB, DIRTY_LIVE_NEEDLE, MOUNT_NFD)).toEqual([])

    const requests = recordApiRequests(page)
    const scopedUrl = (q: string, mount: string) => {
      const url = new URL(`${server.url}/`)
      url.searchParams.set('q', q)
      url.searchParams.set('mount', mount)
      url.searchParams.set('snapshot_id', fixture.genB)
      return url
    }
    await page.goto(
      scopedUrl(NFC_ONLY_NEEDLE, MOUNT_NFC).toString(),
    )
    const nfcOracle = literalOracle(fixture.blobsB, NFC_ONLY_NEEDLE, MOUNT_NFC)
    await expect(page.locator('.hit .tx')).toHaveText(
      nfcOracle.map((hit) => hit.text),
    )
    await expect(page.locator('.group[data-path]')).toHaveAttribute(
      'data-path',
      `${MOUNT_NFC}/src/same.c`,
    )
    await expect(page.locator('.search-scope')).toHaveAttribute(
      'data-mount',
      MOUNT_NFC,
    )
    await expect(page.locator('.search-scope')).toHaveAttribute(
      'data-snapshot',
      fixture.genB,
    )
    await expect(page.locator('.search-scope')).toContainText(
      `Full-text scope: ${MOUNT_NFC}`,
    )
    let recorded = searchRecords(requests).at(-1)!
    expect(recorded.url.searchParams.get('mount')).toBe(MOUNT_NFC)
    expect(recorded.rawUrl).toContain(`mount=${encodeURIComponent(MOUNT_NFC)}`)
    expect(recorded.url.searchParams.get('scope_evidence')).toBe('1')
    expect(recorded.url.searchParams.get('snapshot_id')).toBe(fixture.genB)

    await page.goto(
      scopedUrl(NFD_ONLY_NEEDLE, MOUNT_NFD).toString(),
    )
    const nfdOracle = literalOracle(fixture.blobsB, NFD_ONLY_NEEDLE, MOUNT_NFD)
    await expect(page.locator('.hit .tx')).toHaveText(
      nfdOracle.map((hit) => hit.text),
    )
    await expect(page.locator('.group[data-path]')).toHaveAttribute(
      'data-path',
      `${MOUNT_NFD}/src/same.c`,
    )
    await expect(page.locator('.search-scope')).toHaveAttribute(
      'data-mount',
      MOUNT_NFD,
    )
    await expect(page.locator('.search-scope')).toContainText(
      `Full-text scope: ${MOUNT_NFD}`,
    )
    recorded = searchRecords(requests).at(-1)!
    expect(recorded.url.searchParams.get('mount')).toBe(MOUNT_NFD)
    expect(recorded.rawUrl).toContain(`mount=${encodeURIComponent(MOUNT_NFD)}`)
    expect(recorded.rawUrl).not.toContain(`mount=${encodeURIComponent(MOUNT_NFC)}`)
    expect(recorded.url.searchParams.get('scope_evidence')).toBe('1')
    expect(recorded.url.searchParams.get('snapshot_id')).toBe(fixture.genB)

    // The post-capture dirty live edit is never searched; the empty pinned
    // scoped page is rendered only from validated nine-field evidence.
    await page.goto(
      scopedUrl(DIRTY_LIVE_NEEDLE, MOUNT_NFD).toString(),
    )
    await expect(page.locator('.hit')).toHaveCount(0)
    await expect(page.locator('.search-scope')).toHaveAttribute(
      'data-mount',
      MOUNT_NFD,
    )
    await expect(page.locator('.search-scope-empty')).toContainText(
      `No matches in mount ${MOUNT_NFD}`,
    )
    await expect(page.locator('.search-scope-empty')).toContainText(
      'not a complete workspace no-match',
    )
    recorded = searchRecords(requests).at(-1)!
    expect(recorded.url.searchParams.get('mount')).toBe(MOUNT_NFD)
    expect(recorded.url.searchParams.get('scope_evidence')).toBe('1')
    expect(recorded.url.searchParams.get('snapshot_id')).toBe(fixture.genB)
    const all = searchRecords(requests)
    expect(all).toHaveLength(3)
    expect(
      all.every(
        (record) =>
          record.url.searchParams.get('scope_evidence') === '1' &&
          record.url.searchParams.get('snapshot_id') === fixture.genB,
      ),
    ).toBe(true)
    expect(all.filter((record) => !record.url.searchParams.has('mount'))).toHaveLength(0)
  })
})
