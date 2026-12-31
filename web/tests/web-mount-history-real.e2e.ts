import { expect, test, type Locator, type Page, type Route } from '@playwright/test'
import { spawn, spawnSync, type ChildProcess } from 'node:child_process'
import fs from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'

// Issue #279 real Git/TCP/Chromium acceptance for the Web mount file history
// panel. Every HTTP response comes from the real Rust server over loopback
// TCP; fixture Git histories and returned entries are compared with independent
// raw `git log`/blob oracles.

const PROJECT_NAME = 'shared/project'
const MOUNT_A = 'a'
const MOUNT_A2 = 'a2'
const MOUNT_ACOPY = 'a-copy'
const MOUNT_B = 'b'
const MOUNT_NFC = 'z\u00e9'
const MOUNT_NFD = 'ze\u0301'
const MOUNT_SPECIAL = 'space +100% %2B'
const MOUNT_MANY = 'many'
const MOUNT_SHALLOW = 'shallow'
const MOUNT_HUGE = 'huge'
const MOUNT_EXTREME = 'extreme'
const ALL_MOUNTS = [
  MOUNT_A,
  MOUNT_A2,
  MOUNT_ACOPY,
  MOUNT_B,
  MOUNT_NFC,
  MOUNT_NFD,
  MOUNT_SPECIAL,
  MOUNT_MANY,
  MOUNT_SHALLOW,
  MOUNT_HUGE,
  MOUNT_EXTREME,
]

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

function gitWithInput(repo: string, args: string[], input: string): string {
  const result = spawnSync('git', ['-C', repo, ...args], {
    encoding: 'utf8',
    timeout: 60_000,
    maxBuffer: 64 * 1024 * 1024,
    input,
  })
  if (result.status !== 0) {
    throw new Error(
      `git -C ${repo} ${args.join(' ')} failed (${result.status}): ${result.stderr}`,
    )
  }
  return (result.stdout ?? '').trim()
}

function write(root: string, rel: string, content: string) {
  const file = path.join(root, rel)
  fs.mkdirSync(path.dirname(file), { recursive: true })
  fs.writeFileSync(file, content, 'utf8')
}

function initRepo(root: string) {
  fs.mkdirSync(root, { recursive: true })
  git(root, ['init', '-q'])
  git(root, ['config', 'user.email', 'web-mount-history@example.test'])
  git(root, ['config', 'user.name', 'Web Mount History Test'])
  git(root, ['config', 'core.autocrlf', 'false'])
  git(root, ['config', 'commit.gpgsign', 'false'])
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

function commitWithMessageFile(
  repo: string,
  messageFile: string,
  timestamp: string,
): string {
  git(repo, ['add', '-A'])
  git(repo, ['commit', '-q', '-F', messageFile], {
    GIT_AUTHOR_DATE: `${timestamp} +0000`,
    GIT_COMMITTER_DATE: `${timestamp} +0000`,
  })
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
  genOverlap: string
  overlapRepo: string
  overlapIndex: string
  commitsA: Record<string, string>
  commitsB: Record<string, string>
  commitA3: string
  commitBGen: string
  extremeCommit: string
}

interface EntryOracle {
  commit: string
  parents: string
  author_name: string
  author_email: string
  author_time: string
  committer_time: string
  subject: string
}

function gitBlob(repo: string, commit: string, relPath: string): string {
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
  return (result.stdout ?? '').trim()
}

function gitLogOracle(
  repo: string,
  commit: string,
  relPath: string,
  maxEntries = 100,
): EntryOracle[] {
  const args = [
    '-C',
    repo,
    '-c',
    'core.quotepath=false',
    'log',
    `--format=%H%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%ct%x1f%s`,
    '-n',
    String(maxEntries),
    commit,
    '--',
    relPath,
  ]
  const output = runChecked('git', args)
  if (!output) return []
  return output.split(/\r?\n/).map((line) => {
    const [commitId, parents, author_name, author_email, author_time, committer_time, ...rest] =
      line.split('\x1f')
    return {
      commit: commitId,
      parents,
      author_name,
      author_email,
      author_time,
      committer_time,
      subject: rest.join('\x1f'),
    }
  })
}

function buildFixture(binary: string): FixtureState {
  const tempRoot = fs.mkdtempSync(
    path.join(os.tmpdir(), 'openxref-web-mount-history-real-'),
  )
  const repo = path.join(tempRoot, 'workspace')
  const index = path.join(tempRoot, 'index')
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

  const commitsA: Record<string, string> = {}

  // Mount a: parent/child commits on src/same.c plus second.c at HEAD.
  const aDir = path.join(repo, MOUNT_A)
  initRepo(aDir)
  write(aDir, 'src/same.c', 'int a_shared(void) { return 1; } /* a1 */\n')
  commitsA[MOUNT_A] = commitAll(aDir, 'a commit one', '1700010001')
  write(aDir, 'src/same.c', 'int a_shared(void) { return 2; } /* a2 */\n')
  commitsA[MOUNT_A] = commitAll(aDir, 'a commit two', '1700010002')
  write(aDir, 'src/same.c', 'int a_shared(void) { return 3; } /* a3 */\n')
  write(aDir, 'src/second.c', 'int a_second(void) { return 31; }\n')
  commitsA[MOUNT_A] = commitAll(aDir, 'a commit three near neighbor', '1700010003')
  const commitA3 = commitsA[MOUNT_A]

  // a-copy: copy of the same Git repository at the exact same OID as mount a
  // (same OID, other mount) with an identical clean working tree.
  const aCopyDir = path.join(repo, MOUNT_ACOPY)
  fs.cpSync(aDir, aCopyDir, { recursive: true })
  expect(git(aCopyDir, ['rev-parse', 'HEAD'])).toBe(commitA3)
  expect(git(aCopyDir, ['status', '--porcelain'])).toBe('')
  commitsA[MOUNT_ACOPY] = commitA3

  // a2: near-neighbor mount with same project/name/path but different commits.
  const a2Dir = path.join(repo, MOUNT_A2)
  initRepo(a2Dir)
  write(a2Dir, 'src/same.c', 'int a2(void) { return 21; }\n')
  commitsA[MOUNT_A2] = commitAll(a2Dir, 'a2 first', '1700020001')
  write(a2Dir, 'src/same.c', 'int a2(void) { return 22; }\n')
  commitsA[MOUNT_A2] = commitAll(a2Dir, 'a2 second', '1700020002')

  // b: same project/name/path; omitted from bad-auth mapping.
  const bDir = path.join(repo, MOUNT_B)
  initRepo(bDir)
  write(bDir, 'src/same.c', 'int b_only(void) { return 41; }\n')
  commitsA[MOUNT_B] = commitAll(bDir, 'b first', '1700030001')

  // NFC/NFD mounts: visually identical but distinct literal mount identities.
  for (const [mount, label, value, timestamp] of [
    [MOUNT_NFC, 'nfc', 61, '1700040001'],
    [MOUNT_NFD, 'nfd', 71, '1700040002'],
  ] as const) {
    const dir = path.join(repo, mount)
    initRepo(dir)
    write(dir, 'src/same.c', `int ${label}_shared(void) { return ${value}; }\n`)
    commitsA[mount] = commitAll(dir, `${label} first`, timestamp)
  }

  // Space/+ /literal %2B mount.
  const specialDir = path.join(repo, MOUNT_SPECIAL)
  initRepo(specialDir)
  write(specialDir, 'src/same.c', 'int special(void) { return 81; }\n')
  commitsA[MOUNT_SPECIAL] = commitAll(specialDir, 'special first', '1700050001')

  // many: 22 touching commits -> default limit 20 partial real response.
  const manyDir = path.join(repo, MOUNT_MANY)
  initRepo(manyDir)
  for (let i = 1; i <= 22; i += 1) {
    write(manyDir, 'src/same.c', `int many(void) { return ${i}; }\n`)
    commitsA[MOUNT_MANY] = commitAll(
      manyDir,
      `many commit ${String(i).padStart(2, '0')}`,
      String(1700060000 + i),
    )
  }

  // shallow: real shallow marker -> shallow partial (not truncated cap).
  const shallowDir = path.join(repo, MOUNT_SHALLOW)
  initRepo(shallowDir)
  write(shallowDir, 'src/same.c', 'int shallow_one(void) { return 1; }\n')
  commitAll(shallowDir, 'shallow first', '1700070001')
  write(shallowDir, 'src/same.c', 'int shallow_two(void) { return 2; }\n')
  commitsA[MOUNT_SHALLOW] = commitAll(shallowDir, 'shallow second', '1700070002')
  fs.writeFileSync(
    path.join(shallowDir, '.git', 'shallow'),
    `${commitsA[MOUNT_SHALLOW]}\n`,
    'utf8',
  )

  // huge: oversized commit subject makes the first entry exceed the default
  // output cap, producing a real empty partial (output_byte_limit_reached).
  const hugeDir = path.join(repo, MOUNT_HUGE)
  initRepo(hugeDir)
  write(hugeDir, 'src/same.c', 'int huge(void) { return 91; }\n')
  const hugeMessageFile = path.join(tempRoot, 'huge-message.txt')
  fs.writeFileSync(
    hugeMessageFile,
    `${'H'.repeat(280_000)}\n\nbody\n`,
    'utf8',
  )
  commitsA[MOUNT_HUGE] = commitWithMessageFile(
    hugeDir,
    hugeMessageFile,
    '1700080001',
  )

  // extreme: raw Git commit with a legal signed i64 author timestamp outside
  // JS Date's representable range (8640000000001 seconds) and an ordinary
  // committer timestamp, so the browser must not throw RangeError or reject
  // valid i64 history as provenance-unconfirmed.
  const extremeDir = path.join(repo, MOUNT_EXTREME)
  initRepo(extremeDir)
  write(extremeDir, 'src/same.c', 'int extreme(void) { return 101; }\n')
  git(extremeDir, ['add', 'src/same.c'])
  const extremeTree = git(extremeDir, ['write-tree'])
  const extremeRawCommit = [
    `tree ${extremeTree}`,
    'author Web Mount History Test <web-mount-history@example.test> 8640000000001 +0000',
    'committer Web Mount History Test <web-mount-history@example.test> 1700000000 +0000',
    '',
    'extreme signed i64 author timestamp',
    '',
  ].join('\n')
  const extremeCommit = gitWithInput(extremeDir, ['hash-object', '-t', 'commit', '-w', '--stdin'], extremeRawCommit)
  const extremeHeadRef = git(extremeDir, ['symbolic-ref', 'HEAD'])
  git(extremeDir, ['update-ref', extremeHeadRef, extremeCommit])
  expect(git(extremeDir, ['rev-parse', 'HEAD'])).toBe(extremeCommit)
  expect(git(extremeDir, ['status', '--porcelain'])).toBe('')
  expect(git(extremeDir, ['log', '--format=%H %at %ct', '-n', '1'])).toBe(
    `${extremeCommit} 8640000000001 1700000000`,
  )
  commitsA[MOUNT_EXTREME] = extremeCommit

  runChecked(binary, ['index', repo, '-o', index])
  const genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

  // Generation B changes mount a only.
  write(aDir, 'src/same.c', 'int a_shared(void) { return 4; } /* genB */\n')
  const commitBGen = commitAll(aDir, 'a generation B', '1700090001')
  runChecked(binary, ['index', repo, '-o', index])
  const genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
  expect(genB).not.toBe(genA)

  // Dirty generation: uncommitted worktree change in mount a.
  write(aDir, 'src/same.c', 'int dirty_worktree(void) { return 999; }\n')
  runChecked(binary, ['index', repo, '-o', index])
  const genDirty = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
  expect(genDirty).not.toBe(genB)

  const commitsB: Record<string, string> = {
    ...commitsA,
    [MOUNT_A]: commitBGen,
  }

  // Separate nested/overlapping workspace: backend rejects overlap fail-closed.
  const overlapRepo = path.join(tempRoot, 'overlap-workspace')
  const overlapIndex = path.join(tempRoot, 'overlap-index')
  write(
    overlapRepo,
    '.repo/manifest.xml',
    [
      '<manifest>',
      `  <project name="${PROJECT_NAME}" path="nested" revision="declared/nested"/>`,
      `  <project name="${PROJECT_NAME}" path="nested/child" revision="declared/child"/>`,
      '</manifest>',
      '',
    ].join('\n'),
  )
  const nestedDir = path.join(overlapRepo, 'nested')
  initRepo(nestedDir)
  write(nestedDir, 'src/same.c', 'int nested_outer(void) { return 1; }\n')
  commitAll(nestedDir, 'nested outer initial', '1700100001')
  const childDir = path.join(nestedDir, 'child')
  initRepo(childDir)
  write(childDir, 'src/same.c', 'int nested_child(void) { return 2; }\n')
  commitAll(childDir, 'nested child initial', '1700100002')
  git(nestedDir, ['add', 'child'])
  commitAll(nestedDir, 'nested record child gitlink', '1700100003')
  runChecked(binary, ['index', overlapRepo, '-o', overlapIndex])
  const genOverlap = fs
    .readFileSync(path.join(overlapIndex, 'CURRENT'), 'utf8')
    .trim()

  return {
    tempRoot,
    repo,
    index,
    genA,
    genB,
    genDirty,
    genOverlap,
    overlapRepo,
    overlapIndex,
    commitsA,
    commitsB,
    commitA3,
    commitBGen,
    extremeCommit,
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

function mountHistoryRecords(records: ApiRecord[]): ApiRecord[] {
  return records.filter((record) => apiPath(record) === '/api/v1/file/mount-history')
}

function singleHistoryRecords(records: ApiRecord[]): ApiRecord[] {
  return records.filter(
    (record) =>
      apiPath(record) === '/api/v1/file/history' ||
      apiPath(record) === '/api/v1/file/history/pages',
  )
}

function mountArgs(repo: string, mounts: string[]): string[] {
  const args: string[] = []
  for (const mount of mounts) {
    args.push('--mount-history-root', `${mount}=${path.join(repo, mount)}`)
  }
  return args
}

async function openFileView(
  page: Page,
  serverUrl: string,
  snapshot: string,
  workspacePath: string,
): Promise<void> {
  const url = new URL(`${serverUrl}/`)
  url.searchParams.set('path', workspacePath)
  url.searchParams.set('line', '1')
  url.searchParams.set('snapshot_id', snapshot)
  await page.goto(url.toString())
  await expect(page.locator('#filebar')).toContainText(
    workspacePath.split('/').pop() ?? workspacePath,
  )
  await expect(page.locator('.cm-content')).toContainText('int ')
}

function entriesFromDom(rows: Locator) {
  return rows.evaluateAll((els) =>
    els.map((row) => {
      const el = row as HTMLElement
      return {
        commit: el.dataset.commit ?? '',
        parents: el.dataset.parents ?? '',
        author_name: el.dataset.authorName ?? '',
        author_email: el.dataset.authorEmail ?? '',
        author_time: el.dataset.authorTime ?? '',
        committer_time: el.dataset.committerTime ?? '',
        subject: el.dataset.subject ?? '',
      }
    }),
  )
}

async function expectDomMatchesOracle(
  page: Page,
  oracle: EntryOracle[],
): Promise<void> {
  const rows = page.locator('.mount-history-entry')
  await expect(rows).toHaveCount(oracle.length)
  const actual = await entriesFromDom(rows)
  expect(actual).toEqual(oracle)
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

test.describe.serial('real Git/TCP/Chromium Web mount file history (#279)', () => {
  let fixture: FixtureState
  let binary = ''
  let staticDir = ''
  let serverA: Server | undefined
  let serverB: Server | undefined
  let serverDirty: Server | undefined
  let serverBadAuth: Server | undefined
  let serverDefault: Server | undefined
  let serverOverlap: Server | undefined

  test.beforeAll(async () => {
    binary = binaryPath()
    staticDir = path.join(repoRoot(), 'web', 'dist')
    if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
      throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
    }
    fixture = buildFixture(binary)
    serverA = await startServer(
      binary,
      fixture.index,
      staticDir,
      fixture.genA,
      mountArgs(fixture.repo, ALL_MOUNTS),
    )
    serverB = await startServer(
      binary,
      fixture.index,
      staticDir,
      fixture.genB,
      mountArgs(fixture.repo, ALL_MOUNTS),
    )
    serverDirty = await startServer(
      binary,
      fixture.index,
      staticDir,
      fixture.genDirty,
      mountArgs(fixture.repo, ALL_MOUNTS),
    )
    const badAuthArgs = mountArgs(
      fixture.repo,
      ALL_MOUNTS.filter((mount) => mount !== MOUNT_B && mount !== MOUNT_ACOPY),
    )
    // Wrong-root same-OID authorization control: a-copy points at a's root.
    badAuthArgs.push(
      '--mount-history-root',
      `${MOUNT_ACOPY}=${path.join(fixture.repo, MOUNT_A)}`,
    )
    serverBadAuth = await startServer(
      binary,
      fixture.index,
      staticDir,
      fixture.genA,
      badAuthArgs,
    )
    serverDefault = await startServer(
      binary,
      fixture.index,
      staticDir,
      fixture.genA,
      [],
    )
    serverOverlap = await startServer(
      binary,
      fixture.overlapIndex,
      staticDir,
      fixture.genOverlap,
      mountArgs(fixture.overlapRepo, ['nested', 'nested/child']),
    )
  })

  test.afterAll(async () => {
    for (const server of [
      serverA,
      serverB,
      serverDirty,
      serverBadAuth,
      serverDefault,
      serverOverlap,
    ]) {
      await stopServer(server?.child)
    }
    if (fixture?.tempRoot) {
      fs.rmSync(fixture.tempRoot, { recursive: true, force: true })
    }
  })

  test('real opt-in capabilities/workspace and raw Git log oracle across same-name, same-OID, near-neighbor, NFC/NFD and space/+/% mounts', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    const server = serverA!
    const requests = recordApiRequests(page)

    // Real capability discovery is present only because --mount-history-root
    // registered the route; no configured absolute root leaks to HTTP.
    const capsResp = await fetch(`${server.url}/api/v1/capabilities`)
    expect(capsResp.status).toBe(200)
    const capsText = await capsResp.text()
    const caps = JSON.parse(capsText) as {
      endpoints: string[]
      features: Record<string, unknown>
      limits: Record<string, unknown>
    }
    expect(caps.features.mount_file_history).toBe(true)
    expect(caps.endpoints).toContain('/api/v1/file/mount-history')
    expect(Object.keys(caps.limits)).toHaveLength(76)
    expect(capsText).not.toContain(fixture.repo)
    expect(capsText).not.toContain(fixture.index)
    expect(capsText).not.toContain(fixture.tempRoot)

    const wsResp = await fetch(
      `${server.url}/api/v1/workspace?snapshot_id=${encodeURIComponent(fixture.genA)}`,
    )
    expect(wsResp.status).toBe(200)
    const wsText = await wsResp.text()
    const ws = JSON.parse(wsText) as {
      repositories: Array<{
        name: string
        mount: string
        files: number
        revision: string
        revision_status: string
        observed_head: string
        dirty: boolean | null
        reason: string
        revision_override: unknown
        source_revision: {
          schema_version: number
          kind: string
          status: string
          commit: string
          observed_head: string
          dirty: boolean | null
          reason: string
          capture: {
            captured_files: number
            matched_head_blobs: number
            worktree_dirty_count: number
            worktree_dirty_sample: unknown[]
            head_before: string
            head_after: string
            head_changed_during_capture: boolean
            worktree_changed_during_capture: boolean
            source_fingerprint: string
          }
        }
      }>
    }
    expect(wsText).not.toContain(fixture.repo)
    expect(wsText).not.toContain(fixture.tempRoot)
    expect(new Set(ws.repositories.map((repo) => repo.name))).toEqual(new Set([PROJECT_NAME]))
    expect(ws.repositories.map((repo) => repo.mount)).toEqual(
      expect.arrayContaining(ALL_MOUNTS),
    )
    // Real backend clean captured workspace provenance positive control used
    // by the stricter #279 mount-history catalog gate.
    const wsOwnerA = ws.repositories.find((repo) => repo.mount === MOUNT_A)
    expect(wsOwnerA).toBeDefined()
    expect(wsOwnerA!.revision_status).toBe('clean')
    expect(wsOwnerA!.revision).toBe(fixture.commitA3)
    expect(wsOwnerA!.observed_head).toBe(fixture.commitA3)
    expect(wsOwnerA!.dirty).toBe(false)
    expect(wsOwnerA!.revision_override).toBeNull()
    expect(typeof wsOwnerA!.reason).toBe('string')
    expect(wsOwnerA!.reason.length).toBeGreaterThan(0)
    expect(wsOwnerA!.source_revision.schema_version).toBe(1)
    expect(wsOwnerA!.source_revision.kind).toBe('git')
    expect(wsOwnerA!.source_revision.status).toBe('clean')
    expect(wsOwnerA!.source_revision.commit).toBe(fixture.commitA3)
    expect(wsOwnerA!.source_revision.observed_head).toBe(fixture.commitA3)
    expect(wsOwnerA!.source_revision.dirty).toBe(false)
    expect(wsOwnerA!.source_revision.reason).toBe(wsOwnerA!.reason)
    expect(wsOwnerA!.source_revision.capture.captured_files).toBe(wsOwnerA!.files)
    expect(wsOwnerA!.source_revision.capture.matched_head_blobs).toBe(
      wsOwnerA!.files,
    )
    expect(wsOwnerA!.source_revision.capture.worktree_dirty_count).toBe(0)
    expect(wsOwnerA!.source_revision.capture.worktree_dirty_sample).toEqual([])
    expect(wsOwnerA!.source_revision.capture.head_before).toBe(fixture.commitA3)
    expect(wsOwnerA!.source_revision.capture.head_after).toBe(fixture.commitA3)
    expect(wsOwnerA!.source_revision.capture.head_changed_during_capture).toBe(false)
    expect(wsOwnerA!.source_revision.capture.worktree_changed_during_capture).toBe(false)
    expect(wsOwnerA!.source_revision.capture.source_fingerprint).toMatch(/^[0-9a-f]{64}$/)

    const cases: Array<{
      workspacePath: string
      mount: string
      root: string
      recordedCommit: string
      rel: string
    }> = [
      {
        workspacePath: `${MOUNT_A}/src/same.c`,
        mount: MOUNT_A,
        root: path.join(fixture.repo, MOUNT_A),
        recordedCommit: fixture.commitA3,
        rel: 'src/same.c',
      },
      {
        workspacePath: `${MOUNT_A}/src/second.c`,
        mount: MOUNT_A,
        root: path.join(fixture.repo, MOUNT_A),
        recordedCommit: fixture.commitA3,
        rel: 'src/second.c',
      },
      {
        workspacePath: `${MOUNT_ACOPY}/src/same.c`,
        mount: MOUNT_ACOPY,
        root: path.join(fixture.repo, MOUNT_ACOPY),
        recordedCommit: fixture.commitA3,
        rel: 'src/same.c',
      },
      {
        workspacePath: `${MOUNT_A2}/src/same.c`,
        mount: MOUNT_A2,
        root: path.join(fixture.repo, MOUNT_A2),
        recordedCommit: fixture.commitsA[MOUNT_A2],
        rel: 'src/same.c',
      },
      {
        workspacePath: `${MOUNT_NFC}/src/same.c`,
        mount: MOUNT_NFC,
        root: path.join(fixture.repo, MOUNT_NFC),
        recordedCommit: fixture.commitsA[MOUNT_NFC],
        rel: 'src/same.c',
      },
      {
        workspacePath: `${MOUNT_NFD}/src/same.c`,
        mount: MOUNT_NFD,
        root: path.join(fixture.repo, MOUNT_NFD),
        recordedCommit: fixture.commitsA[MOUNT_NFD],
        rel: 'src/same.c',
      },
      {
        workspacePath: `${MOUNT_SPECIAL}/src/same.c`,
        mount: MOUNT_SPECIAL,
        root: path.join(fixture.repo, MOUNT_SPECIAL),
        recordedCommit: fixture.commitsA[MOUNT_SPECIAL],
        rel: 'src/same.c',
      },
    ]

    for (const c of cases) {
      const beforeMount = mountHistoryRecords(requests).length
      const beforeSingle = singleHistoryRecords(requests).length
      await openFileView(page, server.url, fixture.genA, c.workspacePath)
      await page.locator('.mount-history-open').click()
      const panel = page.locator('.mount-history-panel')
      await expect(panel).toBeVisible()
      await expect(panel.locator('.mount-history-workspace-path')).toContainText(
        c.workspacePath,
      )
      await expect(panel.locator('.mount-history-mount')).toHaveText(
        `Mount: ${c.mount}`,
      )
      await expect(panel.locator('.mount-history-repo-relative-path')).toHaveText(
        `Repo-relative path: ${c.rel}`,
      )
      await expect(panel.locator('.mount-history-project')).toHaveText(
        `Project: ${PROJECT_NAME}`,
      )
      await expect(panel.locator('.mount-history-recorded-commit')).toHaveText(
        `Recorded commit: ${c.recordedCommit}`,
      )
      const oracle = gitLogOracle(c.root, c.recordedCommit, c.rel, 20)
      await expectDomMatchesOracle(page, oracle)
      await expect(panel.locator('.file-history-version-verify')).toHaveCount(0)
      await expect(panel.locator('button', { hasText: /load more/i })).toHaveCount(0)
      await expect(panel.locator('.mount-history-rename-note')).toContainText(
        'renames are not followed',
      )
      // Raw Git blob oracle for the rendered file view remains independent.
      const blobOracle = gitBlob(c.root, c.recordedCommit, c.rel)
      await expect(page.locator('.cm-content')).toContainText(blobOracle)

      expect(mountHistoryRecords(requests)).toHaveLength(beforeMount + 1)
      const req = mountHistoryRecords(requests)[beforeMount]
      expect(req.method).toBe('GET')
      expect(req.postData).toBeNull()
      expect([...req.url.searchParams.keys()].sort()).toEqual([
        'path',
        'snapshot_id',
      ])
      expect(req.url.searchParams.get('snapshot_id')).toBe(fixture.genA)
      expect(req.url.searchParams.get('path')).toBe(c.workspacePath)
      expect(req.rawUrl).not.toContain(encodeURIComponent(fixture.repo))
      expect(singleHistoryRecords(requests)).toHaveLength(beforeSingle)
      await page.locator('.mount-history-close').click()
      await expect(page.locator('.mount-history-panel')).toHaveCount(0)
    }

    // a-copy shares the exact same recorded commit OID as mount a but keeps a
    // distinct mount identity; a has a different commit than near-neighbor a2.
    expect(fixture.commitsA[MOUNT_ACOPY]).toBe(fixture.commitsA[MOUNT_A])
    expect(fixture.commitsA[MOUNT_A]).not.toBe(fixture.commitsA[MOUNT_A2])

    // No request for this page ever used a query param other than the strict
    // mount-history contract, nor fell back to ordinary file history.
    for (const record of mountHistoryRecords(requests)) {
      expect([...record.url.searchParams.keys()].sort()).toEqual([
        'path',
        'snapshot_id',
      ])
    }
    expect(
      mountHistoryRecords(requests).some((record) =>
        record.rawUrl.includes(fixture.repo),
      ),
    ).toBe(false)
    expect(singleHistoryRecords(requests)).toHaveLength(0)
  })

  test('real partial/limit, shallow and empty-output-cap states render without treating incomplete as complete empty', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    const server = serverA!
    const requests = recordApiRequests(page)

    // many: 22 commits -> default limit 20 partial with limit_reached.
    await openFileView(page, server.url, fixture.genA, `${MOUNT_MANY}/src/same.c`)
    await page.locator('.mount-history-open').click()
    const manyPartial = page.locator('.mount-history-partial')
    await expect(manyPartial).toBeVisible()
    await expect(manyPartial).toHaveAttribute('data-complete', 'false')
    await expect(manyPartial).toHaveAttribute(
      'data-incomplete-reasons',
      'limit_reached',
    )
    await expect(manyPartial.locator('.mount-history-partial-truncated')).toBeVisible()
    await expect(manyPartial.locator('.mount-history-partial-shallow')).toHaveCount(0)
    await expect(page.locator('.mount-history-complete')).toHaveCount(0)
    await expect(page.locator('.mount-history-entry')).toHaveCount(20)
    const manyOracle = gitLogOracle(
      path.join(fixture.repo, MOUNT_MANY),
      fixture.commitsA[MOUNT_MANY],
      'src/same.c',
      20,
    )
    await expectDomMatchesOracle(page, manyOracle)

    // shallow: real .git/shallow boundary.
    await openFileView(page, server.url, fixture.genA, `${MOUNT_SHALLOW}/src/same.c`)
    await page.locator('.mount-history-open').click()
    const shallowPartial = page.locator('.mount-history-partial')
    await expect(shallowPartial).toBeVisible()
    await expect(shallowPartial).toHaveAttribute(
      'data-incomplete-reasons',
      'shallow_repository',
    )
    await expect(shallowPartial).toHaveAttribute('data-shallow', 'true')
    await expect(shallowPartial).toHaveAttribute('data-truncated', 'false')
    await expect(shallowPartial.locator('.mount-history-partial-shallow')).toBeVisible()
    await expect(shallowPartial.locator('.mount-history-partial-truncated')).toHaveCount(0)
    await expect(page.locator('.mount-history-complete')).toHaveCount(0)

    // huge: first entry exceeds 262144-byte default cap -> empty partial.
    await openFileView(page, server.url, fixture.genA, `${MOUNT_HUGE}/src/same.c`)
    await page.locator('.mount-history-open').click()
    await expect(page.locator('.mount-history-empty-partial')).toBeVisible()
    await expect(page.locator('.mount-history-empty-partial')).toContainText(
      'not a complete empty history',
    )
    await expect(page.locator('.mount-history-partial')).toHaveAttribute(
      'data-incomplete-reasons',
      'output_byte_limit_reached',
    )
    await expect(page.locator('.mount-history-empty')).toHaveCount(0)
    await expect(page.locator('.mount-history-entry')).toHaveCount(0)
    await expect(page.locator('.mount-history-complete')).toHaveCount(0)

    expect(mountHistoryRecords(requests)).toHaveLength(3)
    expect(singleHistoryRecords(requests)).toHaveLength(0)
  })

  test('real missing capability/default static HTML, unauthorized/wrong-root mounts and nested overlap fail closed without fallback', async ({
    page,
  }) => {
    expect(serverDefault).toBeDefined()
    expect(serverBadAuth).toBeDefined()
    expect(serverOverlap).toBeDefined()
    const defaultServer = serverDefault!
    const badAuthServer = serverBadAuth!
    const overlapServer = serverOverlap!

    // Default server without --mount-history-root does not advertise the
    // capability and serves real SPA HTML for the unregistered route.
    const defaultCaps = (await (
      await fetch(`${defaultServer.url}/api/v1/capabilities`)
    ).json()) as { features: Record<string, unknown>; endpoints: string[] }
    expect(defaultCaps.features.mount_file_history).toBeUndefined()
    expect(defaultCaps.endpoints).not.toContain('/api/v1/file/mount-history')
    const defaultHistoryResp = await fetch(
      `${defaultServer.url}/api/v1/file/mount-history?snapshot_id=${encodeURIComponent(fixture.genA)}&path=${encodeURIComponent(`${MOUNT_A}/src/same.c`)}`,
    )
    expect(defaultHistoryResp.status).toBe(200)
    expect(defaultHistoryResp.headers.get('content-type') ?? '').toContain('text/html')
    const defaultHtml = await defaultHistoryResp.text()
    expect(defaultHtml).toContain('<!doctype html>')
    expect(defaultHtml).not.toContain('recorded_commit')

    // Missing capability on mounted workspace: explicit not-configured state,
    // zero mount-history requests and zero fallback to single file history.
    const requestsDefault = recordApiRequests(page)
    await openFileView(
      page,
      defaultServer.url,
      fixture.genA,
      `${MOUNT_A}/src/same.c`,
    )
    await page.locator('.mount-history-open').click()
    const notConfigured = page.locator('.mount-history-not-configured')
    await expect(notConfigured).toBeVisible()
    await expect(notConfigured).toHaveAttribute(
      'data-error-kind',
      'authorization_not_configured',
    )
    await expect(notConfigured).toContainText('no fallback to single-repository')
    expect(mountHistoryRecords(requestsDefault)).toHaveLength(0)
    expect(singleHistoryRecords(requestsDefault)).toHaveLength(0)
    await expect(page.locator('.cm-content')).toContainText('int ')

    // Real HTML SPA fallback delivered to the browser on an opt-in server
    // (using the real default server's HTML response, no fabricated payload):
    // Web classifies it explicitly and never calls /api/v1/file/history.
    await page.route('**/api/v1/file/mount-history**', async (route) => {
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
    const requestsHtml = recordApiRequests(page)
    await openFileView(
      page,
      serverA!.url,
      fixture.genA,
      `${MOUNT_A}/src/same.c`,
    )
    await page.locator('.mount-history-open').click()
    const htmlFallback = page.locator('.mount-history-html-fallback')
    await expect(htmlFallback).toBeVisible()
    await expect(htmlFallback).toHaveAttribute('data-error-kind', 'html_fallback')
    await expect(htmlFallback).toHaveAttribute('data-http-status', '200')
    await expect(htmlFallback).toContainText('HTML/SPA fallback')
    expect(mountHistoryRecords(requestsHtml)).toHaveLength(1)
    expect(singleHistoryRecords(requestsHtml)).toHaveLength(0)
    await expect(page.locator('.cm-content')).toContainText('int ')
    await page.unroute('**/api/v1/file/mount-history**')

    // Unauthorized mount and wrong-root same-OID mount are real typed 409s.
    for (const [workspacePath, pathName] of [
      [`${MOUNT_B}/src/same.c`, 'b unauthorized'],
      [`${MOUNT_ACOPY}/src/same.c`, 'a-copy wrong root same OID'],
    ] as const) {
      const rawResp = await fetch(
        `${badAuthServer.url}/api/v1/file/mount-history?snapshot_id=${encodeURIComponent(fixture.genA)}&path=${encodeURIComponent(workspacePath)}`,
      )
      expect(rawResp.status, pathName).toBe(409)
      const rawBody = (await rawResp.json()) as { code: string }
      expect(rawBody.code).toBe('mount_file_authorization_unavailable')
      const requests = recordApiRequests(page)
      await openFileView(page, badAuthServer.url, fixture.genA, workspacePath)
      await page.locator('.mount-history-open').click()
      const error = page.locator('.mount-history-typed-error')
      await expect(error).toBeVisible()
      await expect(error).toHaveAttribute('data-error-code', 'mount_file_authorization_unavailable')
      await expect(error).toHaveAttribute('data-http-status', '409')
      await expect(error).toContainText('no fallback to')
      expect(mountHistoryRecords(requests)).toHaveLength(1)
      expect(singleHistoryRecords(requests)).toHaveLength(0)
      await expect(page.locator('.cm-content')).toContainText('int ')
    }

    // Nested/overlapping workspace catalog: Web uses longest ownership for the
    // request, server fails closed typed, Web never falls back.
    const overlapRequests = recordApiRequests(page)
    await openFileView(
      page,
      overlapServer.url,
      fixture.genOverlap,
      'nested/child/src/same.c',
    )
    await page.locator('.mount-history-open').click()
    const overlapError = page.locator('.mount-history-typed-error')
    await expect(overlapError).toBeVisible()
    await expect(overlapError).toHaveAttribute(
      'data-error-code',
      'mount_file_provenance_unavailable',
    )
    const overlapReq = mountHistoryRecords(overlapRequests)
    expect(overlapReq).toHaveLength(1)
    expect(overlapReq[0].url.searchParams.get('path')).toBe(
      'nested/child/src/same.c',
    )
    expect(singleHistoryRecords(overlapRequests)).toHaveLength(0)
  })

  test('real generation B, old-pin typed 409, dirty provenance and stale/target request audit', async ({
    page,
  }) => {
    expect(serverB).toBeDefined()
    expect(serverDirty).toBeDefined()
    const server = serverB!
    const dirtyServer = serverDirty!

    // Generation B positive: recorded commit and entries match B's raw oracle.
    const requestsB = recordApiRequests(page)
    await openFileView(page, server.url, fixture.genB, `${MOUNT_A}/src/same.c`)
    await page.locator('.mount-history-open').click()
    await expect(page.locator('.mount-history-recorded-commit')).toHaveText(
      `Recorded commit: ${fixture.commitBGen}`,
    )
    const oracleB = gitLogOracle(
      path.join(fixture.repo, MOUNT_A),
      fixture.commitBGen,
      'src/same.c',
      20,
    )
    await expectDomMatchesOracle(page, oracleB)
    expect(oracleB[0].subject).toBe('a generation B')
    expect(mountHistoryRecords(requestsB)).toHaveLength(1)
    expect(singleHistoryRecords(requestsB)).toHaveLength(0)

    // Real old-pin 409 envelope from server B delivered to the browser.
    const oldPinResp = await fetch(
      `${server.url}/api/v1/file/mount-history?snapshot_id=${encodeURIComponent(fixture.genA)}&path=${encodeURIComponent(`${MOUNT_A}/src/same.c`)}`,
    )
    expect(oldPinResp.status).toBe(409)
    const oldPinText = await oldPinResp.text()
    const oldPinJson = JSON.parse(oldPinText) as { code: string; retryable: boolean }
    expect(oldPinJson.code).toBe('snapshot_mismatch')
    expect(oldPinJson.retryable).toBe(false)
    await page.route('**/api/v1/file/mount-history**', async (route) => {
      await route.fulfill({
        status: 409,
        contentType: 'application/json',
        body: oldPinText,
      })
    })
    const oldPinRequests = recordApiRequests(page)
    await openFileView(page, server.url, fixture.genB, `${MOUNT_A}/src/same.c`)
    await page.locator('.mount-history-open').click()
    const oldPinError = page.locator('.mount-history-typed-error.mount-history-snapshot-mismatch')
    await expect(oldPinError).toBeVisible()
    await expect(oldPinError).toHaveAttribute('data-error-code', 'snapshot_mismatch')
    await expect(oldPinError).toHaveAttribute('data-http-status', '409')
    await expect(oldPinError).toContainText('no fallback to the current snapshot or single-repository')
    expect(mountHistoryRecords(oldPinRequests)).toHaveLength(1)
    expect(singleHistoryRecords(oldPinRequests)).toHaveLength(0)
    await page.unroute('**/api/v1/file/mount-history**')

    // Dirty generation: real server mount-history rejects typed if called, and
    // the Web catalog blocks locally as provenance-unconfirmed with zero
    // mount-history/file-history requests.
    const dirtyRaw = await fetch(
      `${dirtyServer.url}/api/v1/file/mount-history?snapshot_id=${encodeURIComponent(fixture.genDirty)}&path=${encodeURIComponent(`${MOUNT_A}/src/same.c`)}`,
    )
    expect(dirtyRaw.status).toBe(409)
    expect(((await dirtyRaw.json()) as { code: string }).code).toBe(
      'mount_file_provenance_unavailable',
    )
    const dirtyRequests = recordApiRequests(page)
    await openFileView(page, dirtyServer.url, fixture.genDirty, `${MOUNT_A}/src/same.c`)
    const dirtyWorkspace = (await (
      await fetch(
        `${dirtyServer.url}/api/v1/workspace?snapshot_id=${encodeURIComponent(fixture.genDirty)}`,
      )
    ).json()) as {
      repositories: Array<{ mount: string; revision_status: string }>
    }
    expect(
      dirtyWorkspace.repositories.find((repo) => repo.mount === MOUNT_A)
        ?.revision_status,
    ).toBe('dirty')
    await page.locator('.mount-history-open').click()
    const provenance = page.locator('.mount-history-provenance-unavailable')
    await expect(provenance).toBeVisible()
    await expect(provenance).toHaveAttribute('data-detail-code', 'catalog_commit_unconfirmed')
    expect(mountHistoryRecords(dirtyRequests)).toHaveLength(0)
    expect(singleHistoryRecords(dirtyRequests)).toHaveLength(0)
    await expect(page.locator('.cm-content')).toContainText('int ')

    // Real delayed fetch/fulfill across normal file switch/close/Back/Forward.
    const gateRequests = recordApiRequests(page)
    const gates = new Map<string, ReturnType<typeof deferredGate>>()
    let holdPath: string | null = null
    const pathA = `${MOUNT_A}/src/same.c`
    const pathB = `${MOUNT_A}/src/second.c`
    await page.route('**/api/v1/file/mount-history**', async (route) => {
      const url = new URL(route.request().url())
      const requestedPath = url.searchParams.get('path') ?? ''
      const response = await route.fetch()
      if (holdPath === requestedPath) {
        const gate = gates.get(requestedPath)
        if (gate) {
          gate.markStarted()
          await gate.promise
        }
      }
      await route.fulfill({ response })
    })
    await openFileView(page, server.url, fixture.genB, pathA)
    const gateA = deferredGate()
    gates.set(pathA, gateA)
    holdPath = pathA
    await page.locator('.mount-history-open').click()
    await expect(page.locator('.mount-history-loading')).toBeVisible()
    await gateA.started
    await page.locator('#filebar .file-link', { hasText: 'src' }).click()
    await expect(page.locator('.dir-row', { hasText: 'second.c' })).toBeVisible()
    await page.locator('.dir-row', { hasText: 'second.c' }).click()
    await expect(page.locator('#filebar')).toContainText('second.c')
    await expect(page.locator('.cm-content')).toContainText('a_second')
    const urlB = page.url()
    gateA.release()
    await page.waitForTimeout(150)
    await expect(page.locator('.mount-history-panel')).toHaveCount(0)
    await expect(page.locator('.mount-history-entry')).toHaveCount(0)
    expect(page.url()).toBe(urlB)
    expect(mountHistoryRecords(gateRequests)).toHaveLength(1)
    holdPath = null
    await page.goBack()
    await expect(page.locator('.dir-row', { hasText: 'second.c' })).toBeVisible()
    await page.goBack()
    await expect(page.locator('#filebar')).toContainText('same.c')
    const beforeOpen = mountHistoryRecords(gateRequests).length
    await page.locator('.mount-history-open').click()
    await expect(page.locator('.mount-history-entry')).toHaveCount(4)
    expect(mountHistoryRecords(gateRequests)).toHaveLength(beforeOpen + 1)
    const freshUrl = page.url()
    // Back closes the panel; Forward returns to the file without reviving it.
    await page.goBack()
    await expect(page.locator('.mount-history-panel')).toHaveCount(0)
    await page.goForward()
    await expect(page.locator('#filebar')).toContainText('same.c')
    await expect(page.locator('.mount-history-panel')).toHaveCount(0)
    expect(page.url()).toBe(freshUrl)
    // Close a pending panel: next request is gated, close, release, no revive.
    await page.unroute('**/api/v1/file/mount-history**')
    await page.route('**/api/v1/file/mount-history**', async (route) => {
      const url = new URL(route.request().url())
      const requestedPath = url.searchParams.get('path') ?? ''
      const response = await route.fetch()
      if (holdPath === requestedPath) {
        const gate = gates.get(requestedPath)
        if (gate) {
          gate.markStarted()
          await gate.promise
        }
      }
      await route.fulfill({ response })
    })
    const gateClose = deferredGate()
    gates.set(pathA, gateClose)
    holdPath = pathA
    await page.locator('.mount-history-open').click()
    await expect(page.locator('.mount-history-loading')).toBeVisible()
    await gateClose.started
    await page.locator('.mount-history-close').click()
    await expect(page.locator('.mount-history-panel')).toHaveCount(0)
    gateClose.release()
    await page.waitForTimeout(150)
    await expect(page.locator('.mount-history-panel')).toHaveCount(0)
    await expect(page.locator('.mount-history-entry')).toHaveCount(0)
    await expect(page.locator('.cm-content')).toContainText('a_shared')
    expect(singleHistoryRecords(gateRequests)).toHaveLength(0)
    await page.unroute('**/api/v1/file/mount-history**')
  })

  test('real signed i64 out-of-Date author timestamp renders raw Unix seconds without provenance failure', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    const server = serverA!
    const workspacePath = `${MOUNT_EXTREME}/src/same.c`
    const root = path.join(fixture.repo, MOUNT_EXTREME)
    const commit = fixture.extremeCommit
    expect(commit).toBe(fixture.commitsA[MOUNT_EXTREME])
    const rawGitOracle = git(root, [
      'log',
      '--format=%H%x1f%at%x1f%ct',
      '-n',
      '1',
      commit,
      '--',
      'src/same.c',
    ])
    expect(rawGitOracle).toBe(
      `${commit}\x1f8640000000001\x1f1700000000`,
    )

    // Independent real TCP HTTP control: the backend accepts and returns the
    // signed i64 author timestamp (not a typed error) with exact raw integer.
    const rawResp = await fetch(
      `${server.url}/api/v1/file/mount-history?snapshot_id=${encodeURIComponent(fixture.genA)}&path=${encodeURIComponent(workspacePath)}`,
    )
    expect(rawResp.status).toBe(200)
    const rawText = await rawResp.text()
    expect(rawText).toContain('"author_time":8640000000001')
    expect(rawText).toContain('"committer_time":1700000000')
    const rawBody = JSON.parse(rawText) as {
      snapshot_id: string
      mount: string
      recorded_commit: string
      complete: boolean
      truncated: boolean
      shallow: boolean
      entries: Array<{
        commit: string
        author_time: number
        committer_time: number
      }>
    }
    expect(rawBody.snapshot_id).toBe(fixture.genA)
    expect(rawBody.mount).toBe(MOUNT_EXTREME)
    expect(rawBody.recorded_commit).toBe(commit)
    expect(rawBody.complete).toBe(true)
    expect(rawBody.truncated).toBe(false)
    expect(rawBody.shallow).toBe(false)
    expect(rawBody.entries).toHaveLength(1)
    expect(rawBody.entries[0].commit).toBe(commit)
    expect(rawBody.entries[0].author_time).toBe(8640000000001)
    expect(rawBody.entries[0].committer_time).toBe(1700000000)

    const requests = recordApiRequests(page)
    await openFileView(page, server.url, fixture.genA, workspacePath)
    await page.locator('.mount-history-open').click()
    const panel = page.locator('.mount-history-panel')
    await expect(panel).toBeVisible()
    await expect(panel.locator('.mount-history-provenance-unavailable')).toHaveCount(0)
    await expect(panel.locator('.mount-history-complete')).toBeVisible()
    await expect(panel.locator('.mount-history-complete')).toContainText(
      'Complete within the returned bounds (1 entries).',
    )
    const row = panel.locator('.mount-history-entry')
    await expect(row).toHaveCount(1)
    await expect(row).toHaveAttribute('data-commit', commit)
    await expect(row).toHaveAttribute('data-author-time', '8640000000001')
    await expect(row).toHaveAttribute('data-committer-time', '1700000000')
    await expect(row.locator('.mount-history-entry-meta')).toContainText(
      '8640000000001 (Unix seconds)',
    )
    await expect(row.locator('.mount-history-entry-meta')).toContainText(
      '2023-11-14T22:13:20.000Z',
    )
    await expect(row.locator('.mount-history-entry-meta')).not.toContainText(
      'RangeError',
    )
    const oracle = gitLogOracle(root, commit, 'src/same.c', 20)
    expect(oracle).toHaveLength(1)
    expect(oracle[0].author_time).toBe('8640000000001')
    expect(oracle[0].committer_time).toBe('1700000000')
    await expectDomMatchesOracle(page, oracle)

    expect(mountHistoryRecords(requests)).toHaveLength(1)
    const req = mountHistoryRecords(requests)[0]
    expect(req.method).toBe('GET')
    expect(req.postData).toBeNull()
    expect([...req.url.searchParams.keys()].sort()).toEqual([
      'path',
      'snapshot_id',
    ])
    expect(req.url.searchParams.get('snapshot_id')).toBe(fixture.genA)
    expect(req.url.searchParams.get('path')).toBe(workspacePath)
    expect(singleHistoryRecords(requests)).toHaveLength(0)
    await expect(page.locator('.cm-content')).toContainText('int extreme')
  })

  test('real invalid pin/path/mount/commit or malformed success mutations are rejected without fallback', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    const server = serverA!
    const pathA = `${MOUNT_A}/src/same.c`
    const mutations: Array<{
      name: string
      detail: string
      mutate: (body: Record<string, unknown>) => void
    }> = [
      {
        name: 'pin',
        detail: 'snapshot_id_mismatch',
        mutate: (body) => {
          body.snapshot_id = 'other-snapshot'
        },
      },
      {
        name: 'workspace-path',
        detail: 'workspace_path_mismatch',
        mutate: (body) => {
          body.workspace_path = `${MOUNT_A}/src/other.c`
        },
      },
      {
        name: 'repo-path',
        detail: 'repo_relative_path_mismatch',
        mutate: (body) => {
          body.repo_relative_path = 'src/other.c'
        },
      },
      {
        name: 'mount',
        detail: 'mount_mismatch',
        mutate: (body) => {
          body.mount = MOUNT_A2
          body.recorded_commit = fixture.commitsA[MOUNT_A2]
        },
      },
      {
        name: 'commit',
        detail: 'recorded_commit_mismatch',
        mutate: (body) => {
          body.recorded_commit = fixture.commitsA[MOUNT_A2]
        },
      },
      {
        name: 'malformed-success',
        detail: 'flags_invalid',
        mutate: (body) => {
          body.renames_followed = true
        },
      },
    ]
    for (const mutation of mutations) {
      await page.route('**/api/v1/file/mount-history**', async (route) => {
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
      const requests = recordApiRequests(page)
      await openFileView(page, server.url, fixture.genA, pathA)
      await page.locator('.mount-history-open').click()
      const error = page.locator('.mount-history-provenance-unavailable')
      await expect(error, mutation.name).toBeVisible()
      await expect(error, mutation.name).toHaveAttribute(
        'data-detail-code',
        mutation.detail,
      )
      await expect(page.locator('.mount-history-entries')).toHaveCount(0)
      expect(mountHistoryRecords(requests)).toHaveLength(1)
      expect(singleHistoryRecords(requests)).toHaveLength(0)
      await expect(page.locator('.cm-content')).toContainText('int ')
      await page.unroute('**/api/v1/file/mount-history**')
    }
  })
})
