import { expect, test, type Page } from '@playwright/test'
import { spawn, spawnSync, type ChildProcess } from 'node:child_process'
import fs from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'

// Issue #295 real #294 xref serve + loopback TCP + Chromium coverage for the
// fixed multi-mount pair file diff panel.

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

function runChecked(command: string, args: string[], cwd?: string, encoding = 'utf8'): Buffer | string {
  const result = spawnSync(command, args, {
    cwd,
    encoding: encoding as 'utf8',
    timeout: 180_000,
    maxBuffer: 64 * 1024 * 1024,
  })
  if (result.status !== 0) {
    throw new Error(
      `${command} ${args.join(' ')} failed (${result.status}):\nstdout:\n${String(result.stdout)}\nstderr:\n${String(result.stderr)}`,
    )
  }
  return result.stdout as Buffer | string
}

function git(repo: string, args: string[]): string {
  return String(runChecked('git', ['-C', repo, ...args])).trim()
}

function gitBytes(repo: string, args: string[]): Buffer {
  return runChecked('git', ['-C', repo, ...args], undefined, 'buffer') as Buffer
}

function writeText(root: string, rel: string, content: string) {
  const full = path.join(root, rel)
  fs.mkdirSync(path.dirname(full), { recursive: true })
  fs.writeFileSync(full, content, 'utf8')
}

function writeBytes(root: string, rel: string, content: Buffer) {
  const full = path.join(root, rel)
  fs.mkdirSync(path.dirname(full), { recursive: true })
  fs.writeFileSync(full, content)
}

function initRepo(root: string) {
  fs.mkdirSync(root, { recursive: true })
  git(root, ['init', '-q'])
  git(root, ['config', 'user.name', 'Mount Diff Tester'])
  git(root, ['config', 'user.email', 'mount-diff-tester@example.test'])
  git(root, ['config', 'core.autocrlf', 'false'])
  git(root, ['config', 'core.safecrlf', 'false'])
  git(root, ['config', 'core.precomposeunicode', 'false'])
  git(root, ['config', 'core.ignorecase', 'false'])
  git(root, ['config', 'core.quotepath', 'false'])
  git(root, ['config', 'commit.gpgsign', 'false'])
}

function commitAll(root: string, message: string): string {
  git(root, ['add', '-A'])
  git(root, ['commit', '-q', '-m', message])
  return git(root, ['rev-parse', 'HEAD'])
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

async function startServer(
  binary: string,
  index: string,
  staticDir: string,
  extraArgs: string[],
): Promise<{ child: ChildProcess; url: string; logs: () => string }> {
  const port = await freePort()
  let output = ''
  const args = [
    'serve',
    '-i',
    index,
    '--static-dir',
    staticDir,
    '-p',
    String(port),
    '--bind',
    '127.0.0.1',
    ...extraArgs,
  ]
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

const SAME_PATH = 'src/same.c'
const SPECIAL_PATH = 'src/中文 空格+%2B.c'
const CRLF_PATH = 'src/crlf 行.c'
const NOLF_PATH = 'src/no-final-lf.c'
const SAME_BLOB_PATH = 'src/same-blob.c'
const PARTIAL_PATH = 'src/partial.c'
const MODE_ONLY_PATH = 'src/mode-only.c'
const MISSING_OBJECT_PATH = 'src/missing-object.c'

interface DiffLine {
  kind: string
  old_line: number | null
  new_line: number | null
  text: string
}
interface DiffHunk {
  old_start: number
  old_lines: number
  new_start: number
  new_lines: number
  header: string
  lines: DiffLine[]
}
interface MountDiffResponse {
  old_snapshot_id: string
  new_snapshot_id: string
  mount: string
  project_name: string
  old_recorded_commit: string
  new_recorded_commit: string
  workspace_path: string
  repo_relative_path: string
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
  hunks: DiffHunk[]
  output_bytes: number
  line_count: number
  complete: boolean
  truncated: boolean
  shallow: boolean
  diff_note: string
  incomplete_reasons: string[]
}

interface FixtureState {
  tempRoot: string
  repo: string
  index: string
  genA: string
  genB: string
  oneA: string
  oneB: string
  twoA: string
  twoB: string
}

function buildFixture(binary: string): FixtureState {
  const tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-web-mount-diff-real-'))
  const repo = path.join(tempRoot, 'workspace')
  const index = path.join(tempRoot, 'index')
  fs.mkdirSync(path.join(repo, '.repo'), { recursive: true })
  writeText(
    repo,
    '.repo/manifest.xml',
    [
      '<manifest>',
      '  <project name="shared/project" path="a" revision="declared/a"/>',
      '  <project name="shared/project" path="a2" revision="declared/a2"/>',
      '</manifest>',
      '',
    ].join('\n'),
  )
  const aDir = path.join(repo, 'a')
  initRepo(aDir)
  writeText(
    aDir,
    SAME_PATH,
    'int shared(void) { return 1; }\nconst char *marker = "old <tag> & quote";\nint tail(void) { return 3; }\nint fourth(void) { return 4; }\n',
  )
  writeText(
    aDir,
    SPECIAL_PATH,
    'int 中文函数(void) { return 1; }\nint special_tail(void) { return 2; }\n',
  )
  writeBytes(
    aDir,
    CRLF_PATH,
    Buffer.from('line one\r\nline two\r\nlast line without lf', 'utf8'),
  )
  writeText(aDir, NOLF_PATH, 'line one\nline two')
  writeText(aDir, SAME_BLOB_PATH, 'same content one\nsame content two\n')
  writeText(
    aDir,
    PARTIAL_PATH,
    Array.from({ length: 1000 }, (_, i) => `line ${i} ${'A'.repeat(180)}`).join('\n') + '\n',
  )
  writeText(aDir, MODE_ONLY_PATH, 'int mode_only(void) { return 1; }\n')
  writeText(aDir, MISSING_OBJECT_PATH, 'int missing_object(void) { return 1; }\n')
  const oneA = commitAll(aDir, 'mount a A')

  const a2Dir = path.join(repo, 'a2')
  initRepo(a2Dir)
  writeText(
    a2Dir,
    SAME_PATH,
    'int a2_shared(void) { return 21; }\nint a2_alpha(void) { return 22; }\n',
  )
  writeText(a2Dir, SAME_BLOB_PATH, 'same content one\nsame content two\n')
  const twoA = commitAll(a2Dir, 'mount a2 A')

  runChecked(binary, ['index', repo, '-o', index])
  const genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

  writeText(
    aDir,
    SAME_PATH,
    'int shared(void) { return 1; }\nconst char *marker = "new <img src=x onerror=alert(1)> & quote";\nint tail(void) { return 3; }\nint fourth(void) { return 44; }\n',
  )
  writeText(
    aDir,
    SPECIAL_PATH,
    'int 中文函数(void) { return 11; }\nint special_tail(void) { return 22; }\n',
  )
  writeBytes(
    aDir,
    CRLF_PATH,
    Buffer.from('line one\r\nline two edited\r\nlast line without lf', 'utf8'),
  )
  writeText(aDir, NOLF_PATH, 'line one\nline two changed')
  writeText(
    aDir,
    PARTIAL_PATH,
    Array.from({ length: 1000 }, (_, i) => `line ${i} ${'B'.repeat(180)}`).join('\n') + '\n',
  )
  writeText(aDir, MISSING_OBJECT_PATH, 'int missing_object(void) { return 2; }\n')
  if (process.platform !== 'win32') {
    // Keep the worktree/index mode in sync on real-filemode platforms so
    // generation B captures a clean mount; update-index alone leaves the
    // worktree 100644 and makes B capture dirty on Linux/macOS.
    fs.chmodSync(path.join(aDir, MODE_ONLY_PATH), 0o755)
  }
  git(aDir, ['add', '-A'])
  git(aDir, ['update-index', '--chmod=+x', MODE_ONLY_PATH])
  git(aDir, ['commit', '-q', '-m', 'mount a B'])
  const oneB = git(aDir, ['rev-parse', 'HEAD'])

  writeText(
    a2Dir,
    SAME_PATH,
    'int a2_shared(void) { return 21; }\nint a2_alpha(void) { return 23; }\nint a2_gamma(void) { return 24; }\n',
  )
  const twoB = commitAll(a2Dir, 'mount a2 B')

  runChecked(binary, ['index', repo, '-o', index])
  const genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
  expect(genA).not.toBe(genB)

  // Live C commit + dirty worktree after fixed generations A/B exist.
  writeText(aDir, SAME_PATH, 'int live_c(void) { return 999; }\n')
  commitAll(aDir, 'mount a live C')
  writeText(aDir, SAME_PATH, 'DIRTY LIVE WORKTREE MUST NOT APPEAR\n')
  writeText(aDir, 'src/untracked-live.c', 'untracked live\n')

  // Remove the loose new-side blob for MISSING_OBJECT_PATH after all Git
  // commits and fixed generations A/B are captured.
  const missingBlob = git(aDir, ['rev-parse', `${oneB}:${MISSING_OBJECT_PATH}`])
  const objectPath = path.join(
    aDir,
    '.git',
    'objects',
    missingBlob.slice(0, 2),
    missingBlob.slice(2),
  )
  expect(fs.existsSync(objectPath)).toBe(true)
  fs.unlinkSync(objectPath)

  return {
    tempRoot,
    repo,
    index,
    genA,
    genB,
    oneA,
    oneB,
    twoA,
    twoB,
  }
}

function recordApiRequests(page: Page) {
  const records: Array<{ url: URL; rawUrl: string; method: string }> = []
  page.on('request', (request) => {
    const rawUrl = request.url()
    const url = new URL(rawUrl)
    const p = url.pathname.replace(/^\/openxref/, '')
    if (!p.startsWith('/api/v1/')) return
    records.push({ url, rawUrl, method: request.method() })
  })
  return records
}

function apiPath(record: { url: URL }): string {
  return record.url.pathname.replace(/^\/openxref/, '')
}

function requestsTo(records: Array<{ url: URL }>, pathName: string) {
  return records.filter((record) => apiPath(record) === pathName)
}

async function mountDiffHttp(
  serverUrl: string,
  oldPin: string,
  newPin: string,
  workspacePath: string,
): Promise<{ status: number; body: MountDiffResponse & Record<string, unknown> }> {
  const response = await fetch(
    `${serverUrl}/api/v1/file/mount-diff?old_snapshot_id=${encodeURIComponent(oldPin)}&new_snapshot_id=${encodeURIComponent(newPin)}&path=${encodeURIComponent(workspacePath)}`,
  )
  const body = (await response.json()) as MountDiffResponse & Record<string, unknown>
  return { status: response.status, body }
}

async function openFileView(
  page: Page,
  serverUrl: string,
  workspacePath: string,
  pin: string,
) {
  await page.goto(
    `${serverUrl}/?path=${encodeURIComponent(workspacePath)}&line=1&snapshot_id=${encodeURIComponent(pin)}`,
  )
  await expect(page.locator('#filebar')).toContainText(workspacePath.split('/').pop() ?? workspacePath)
  await expect(page.locator('.cm-content')).not.toHaveText('')
}

async function comparePanelToHttp(page: Page, http: MountDiffResponse) {
  const panel = page.locator('.mount-diff-panel')
  await expect(panel).toBeVisible()
  await expect(panel).toHaveAttribute('data-mount', http.mount)
  await expect(panel).toHaveAttribute('data-project-name', http.project_name)
  await expect(panel).toHaveAttribute('data-old-snapshot-id', http.old_snapshot_id)
  await expect(panel).toHaveAttribute('data-new-snapshot-id', http.new_snapshot_id)
  await expect(panel).toHaveAttribute('data-workspace-path', http.workspace_path)
  await expect(panel).toHaveAttribute('data-repo-relative-path', http.repo_relative_path)
  const body = page.locator('.mount-diff-body')
  await expect(body).toHaveAttribute('data-old-recorded-commit', http.old_recorded_commit)
  await expect(body).toHaveAttribute('data-new-recorded-commit', http.new_recorded_commit)
  await expect(body).toHaveAttribute('data-path', http.path)
  await expect(body).toHaveAttribute('data-old-commit', http.old_commit)
  await expect(body).toHaveAttribute('data-new-commit', http.new_commit)
  await expect(body).toHaveAttribute('data-old-blob', http.old_blob)
  await expect(body).toHaveAttribute('data-new-blob', http.new_blob)
  await expect(body).toHaveAttribute('data-same-blob', String(http.same_blob))
  await expect(body).toHaveAttribute('data-context-lines', String(http.context_lines))
  await expect(body).toHaveAttribute('data-max-output-bytes', String(http.max_output_bytes))
  await expect(body).toHaveAttribute('data-max-lines', String(http.max_lines))
  await expect(body).toHaveAttribute('data-timeout-ms', String(http.timeout_ms))
  await expect(body).toHaveAttribute('data-output-bytes', String(http.output_bytes))
  await expect(body).toHaveAttribute('data-line-count', String(http.line_count))
  await expect(body).toHaveAttribute('data-complete', String(http.complete))
  await expect(body).toHaveAttribute('data-truncated', String(http.truncated))
  await expect(body).toHaveAttribute('data-shallow', String(http.shallow))
  await expect(body).toHaveAttribute(
    'data-incomplete-reasons',
    http.incomplete_reasons.join(','),
  )
  const text = await panel.innerText()
  expect(text).toContain(`Mount: ${http.mount}`)
  expect(text).toContain(`Project: ${http.project_name}`)
  expect(text).toContain(`Workspace path: ${http.workspace_path}`)
  expect(text).toContain(`Repo-relative path: ${http.repo_relative_path}`)
  expect(text).toContain(http.old_recorded_commit)
  expect(text).toContain(http.new_recorded_commit)
  const hunkEls = page.locator('.mount-diff-hunk')
  await expect(hunkEls).toHaveCount(http.hunks.length)
  for (let h = 0; h < http.hunks.length; h += 1) {
    const hunk = http.hunks[h]
    const hunkEl = hunkEls.nth(h)
    await expect(hunkEl).toHaveAttribute('data-old-start', String(hunk.old_start))
    await expect(hunkEl).toHaveAttribute('data-old-lines', String(hunk.old_lines))
    await expect(hunkEl).toHaveAttribute('data-new-start', String(hunk.new_start))
    await expect(hunkEl).toHaveAttribute('data-new-lines', String(hunk.new_lines))
    await expect(hunkEl.locator('.mount-diff-hunk-header')).toHaveText(hunk.header)
    const rows = hunkEl.locator('.mount-diff-line')
    await expect(rows).toHaveCount(hunk.lines.length)
    for (let i = 0; i < hunk.lines.length; i += 1) {
      const line = hunk.lines[i]
      const row = rows.nth(i)
      await expect(row).toHaveAttribute('data-kind', line.kind)
      if (line.old_line === null) {
        await expect(row).not.toHaveAttribute('data-old-line', /.+/)
      } else {
        await expect(row).toHaveAttribute('data-old-line', String(line.old_line))
      }
      if (line.new_line === null) {
        await expect(row).not.toHaveAttribute('data-new-line', /.+/)
      } else {
        await expect(row).toHaveAttribute('data-new-line', String(line.new_line))
      }
      const marker =
        line.kind === 'addition'
          ? '+'
          : line.kind === 'deletion'
            ? '-'
            : line.kind === 'no_newline'
              ? '\\'
              : ' '
      await expect(row.locator('.mount-diff-line-marker')).toHaveText(marker)
      expect(await row.locator('.mount-diff-line-text').textContent()).toBe(line.text)
    }
  }
  if (http.same_blob) {
    await expect(page.locator('.mount-diff-same-blob')).toHaveCount(1)
    await expect(page.locator('.mount-diff-hunks')).toHaveCount(0)
  }
  if (!http.complete || http.truncated || http.shallow || http.incomplete_reasons.length > 0) {
    await expect(page.locator('.mount-diff-partial')).toHaveCount(1)
    await expect(page.locator('.mount-diff-complete')).toHaveCount(0)
  } else {
    await expect(page.locator('.mount-diff-partial')).toHaveCount(0)
    await expect(page.locator('.mount-diff-complete')).toHaveCount(1)
  }
}

function rawDiffOracle(
  repo: string,
  oldCommit: string,
  newCommit: string,
  relPath: string,
): Buffer {
  return gitBytes(repo, [
    '-c',
    'core.quotepath=false',
    'diff',
    '--no-ext-diff',
    '--no-textconv',
    '--no-color',
    '--no-renames',
    '--src-prefix=a/',
    '--dst-prefix=b/',
    '-U3',
    '--diff-algorithm=myers',
    oldCommit,
    newCommit,
    '--',
    relPath,
  ])
}

test.describe.serial('real CLI/TCP/Chromium Web mount file diff (#295)', () => {
  let tempRoot = ''
  let repo = ''
  let fx: FixtureState | undefined
  let staticDir = ''
  let binary = ''
  let serverAB:
    | { child: ChildProcess; url: string; logs: () => string }
    | undefined
  let serverAA:
    | { child: ChildProcess; url: string; logs: () => string }
    | undefined
  let serverDefault:
    | { child: ChildProcess; url: string; logs: () => string }
    | undefined
  let serverBadAuth:
    | { child: ChildProcess; url: string; logs: () => string }
    | undefined

  test.beforeAll(async () => {
    binary = binaryPath()
    staticDir = path.join(repoRoot(), 'web', 'dist')
    if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
      throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
    }
    fx = buildFixture(binary)
    tempRoot = fx.tempRoot
    repo = fx.repo
    const aRoot = path.join(repo, 'a')
    const a2Root = path.join(repo, 'a2')
    const roots = ['--mount-diff-root', `a=${aRoot}`, '--mount-diff-root', `a2=${a2Root}`]
    serverAB = await startServer(binary, fx.index, staticDir, [
      '--snapshot',
      fx.genB,
      '--mount-diff-old-snapshot',
      fx.genA,
      ...roots,
    ])
    serverAA = await startServer(binary, fx.index, staticDir, [
      '--snapshot',
      fx.genA,
      '--mount-diff-old-snapshot',
      fx.genA,
      ...roots,
    ])
    serverDefault = await startServer(binary, fx.index, staticDir, [
      '--snapshot',
      fx.genB,
    ])
    serverBadAuth = await startServer(binary, fx.index, staticDir, [
      '--snapshot',
      fx.genB,
      '--mount-diff-old-snapshot',
      fx.genA,
      '--mount-diff-root',
      `a=${a2Root}`,
      '--mount-diff-root',
      `a2=${aRoot}`,
    ])
  })

  test.afterAll(async () => {
    await stopServer(serverAB?.child)
    await stopServer(serverAA?.child)
    await stopServer(serverDefault?.child)
    await stopServer(serverBadAuth?.child)
    if (tempRoot) fs.rmSync(tempRoot, { recursive: true, force: true })
  })

  test('real A->B panel matches HTTP and raw Git oracle across adjacent mounts, special paths, same blob, partial and real 409s', async ({
    page,
  }) => {
    test.setTimeout(240_000)
    expect(fx).toBeDefined()
    expect(serverAB).toBeDefined()
    const requests = recordApiRequests(page)
    const open = async (workspacePath: string) => {
      await openFileView(page, serverAB!.url, workspacePath, fx!.genB)
    }
    const clickAndCompare = async (
      workspacePath: string,
      opts: { expectErrorCode?: string } = {},
    ) => {
      requests.length = 0
      const before = mountDiffRequests(requests)
      expect(before).toHaveLength(0)
      await page.locator('.mount-diff-open').click()
      if (opts.expectErrorCode) {
        const errorBox = page.locator('.mount-diff-typed-error')
        await expect(errorBox).toHaveCount(1)
        await expect(errorBox).toHaveAttribute('data-error-code', opts.expectErrorCode)
        await expect(page.locator('.mount-diff-complete')).toHaveCount(0)
        await expect(page.locator('.mount-diff-same-blob')).toHaveCount(0)
        await expect(page.locator('.cm-content')).not.toHaveText('')
        const diffReqs = mountDiffRequests(requests)
        expect(diffReqs).toHaveLength(1)
        const reqUrl = diffReqs[0].url
        expect([...reqUrl.searchParams.keys()].sort()).toEqual([
          'new_snapshot_id',
          'old_snapshot_id',
          'path',
        ])
        expect(reqUrl.searchParams.get('old_snapshot_id')).toBe(fx!.genA)
        expect(reqUrl.searchParams.get('new_snapshot_id')).toBe(fx!.genB)
        expect(reqUrl.searchParams.get('path')).toBe(workspacePath)
        return
      }
      await expect(page.locator('.mount-diff-loading')).toHaveCount(0)
      const http = await mountDiffHttp(serverAB!.url, fx!.genA, fx!.genB, workspacePath)
      expect(http.status).toBe(200)
      const diffReqs = mountDiffRequests(requests)
      expect(diffReqs).toHaveLength(1)
      const reqUrl = diffReqs[0].url
      expect([...reqUrl.searchParams.keys()].sort()).toEqual([
        'new_snapshot_id',
        'old_snapshot_id',
        'path',
      ])
      expect(reqUrl.searchParams.get('old_snapshot_id')).toBe(fx!.genA)
      expect(reqUrl.searchParams.get('new_snapshot_id')).toBe(fx!.genB)
      expect(reqUrl.searchParams.get('path')).toBe(workspacePath)
      expect(requestsTo(requests, '/api/v1/file/diff')).toHaveLength(0)
      expect(requestsTo(requests, '/api/v1/file/mount-history')).toHaveLength(0)
      expect(requestsTo(requests, '/api/v1/file/mount-blame')).toHaveLength(0)
      await comparePanelToHttp(page, http.body)
    }
    const mountDiffRequests = (records: Array<{ url: URL }>) =>
      requestsTo(records, '/api/v1/file/mount-diff')

    // Normal changed file in mount a.
    await open(SAME_PATH.replace('src/', 'a/src/'))
    await clickAndCompare('a/src/same.c')
    expect(repo).toBeTruthy()
    const httpSame = await mountDiffHttp(
      serverAB!.url,
      fx!.genA,
      fx!.genB,
      'a/src/same.c',
    )
    expect(httpSame.body.mount).toBe('a')
    expect(httpSame.body.project_name).toBe('shared/project')
    expect(httpSame.body.old_commit).toBe(fx!.oneA)
    expect(httpSame.body.new_commit).toBe(fx!.oneB)
    expect(httpSame.body.old_blob).toBe(
      git(path.join(repo, 'a'), ['rev-parse', `${fx!.oneA}:src/same.c`]),
    )
    expect(httpSame.body.new_blob).toBe(
      git(path.join(repo, 'a'), ['rev-parse', `${fx!.oneB}:src/same.c`]),
    )
    const rawSame = rawDiffOracle(
      path.join(repo, 'a'),
      fx!.oneA,
      fx!.oneB,
      'src/same.c',
    )
    expect(httpSame.body.output_bytes).toBe(rawSame.length)
    await expect(page.locator('.mount-diff-panel')).toContainText(
      '<img src=x onerror=alert(1)> & quote',
    )
    await expect(page.locator('.mount-diff-panel img')).toHaveCount(0)
    await expect(page.locator('.mount-diff-panel script')).toHaveCount(0)
    await expect(page.locator('.mount-diff-panel')).not.toContainText('DIRTY LIVE')
    await page.locator('.mount-diff-close').click()
    await expect(page.locator('.mount-diff-panel')).toHaveCount(0)
    await expect(page.locator('.xref-empty')).toBeVisible()

    // Adjacent same-project mount a2 stays distinct (no cross-mount guess).
    await open('a2/src/same.c')
    await clickAndCompare('a2/src/same.c')
    const httpA2 = await mountDiffHttp(serverAB!.url, fx!.genA, fx!.genB, 'a2/src/same.c')
    expect(httpA2.body.mount).toBe('a2')
    expect(httpA2.body.project_name).toBe('shared/project')
    expect(httpA2.body.old_commit).toBe(fx!.twoA)
    expect(httpA2.body.new_commit).toBe(fx!.twoB)
    const rawA2 = rawDiffOracle(
      path.join(repo, 'a2'),
      fx!.twoA,
      fx!.twoB,
      'src/same.c',
    )
    expect(httpA2.body.output_bytes).toBe(rawA2.length)

    // Unicode/space/+/literal %2B path, CRLF and no-final-LF paths.
    for (const rel of [SPECIAL_PATH, CRLF_PATH, NOLF_PATH]) {
      const workspacePath = `a/${rel}`
      await open(workspacePath)
      await clickAndCompare(workspacePath)
      const http = await mountDiffHttp(serverAB!.url, fx!.genA, fx!.genB, workspacePath)
      const raw = rawDiffOracle(path.join(repo, 'a'), fx!.oneA, fx!.oneB, rel)
      expect(http.body.output_bytes, rel).toBe(raw.length)
      if (rel === CRLF_PATH || rel === NOLF_PATH) {
        expect(http.body.hunks.length, rel).toBeGreaterThan(0)
        const hasLineEnding = http.body.hunks.some((hunk) =>
          hunk.lines.some((line) => line.text.includes('\r') || line.kind === 'no_newline'),
        )
        expect(hasLineEnding || rel === NOLF_PATH, rel).toBe(true)
      }
      await page.locator('.mount-diff-close').click()
    }

    // Same blob across A/B is explicit same_blob, never an empty complete diff.
    await open(`a/${SAME_BLOB_PATH}`)
    await clickAndCompare(`a/${SAME_BLOB_PATH}`)
    const httpSameBlob = await mountDiffHttp(
      serverAB!.url,
      fx!.genA,
      fx!.genB,
      `a/${SAME_BLOB_PATH}`,
    )
    expect(httpSameBlob.body.same_blob).toBe(true)
    expect(httpSameBlob.body.hunks).toEqual([])
    expect(httpSameBlob.body.output_bytes).toBe(0)
    await expect(page.locator('.mount-diff-same-blob')).toBeVisible()
    await page.locator('.mount-diff-close').click()

    // Real bounded output/line cap partial from a large real Git diff.
    await open(`a/${PARTIAL_PATH}`)
    await clickAndCompare(`a/${PARTIAL_PATH}`)
    const httpPartial = await mountDiffHttp(
      serverAB!.url,
      fx!.genA,
      fx!.genB,
      `a/${PARTIAL_PATH}`,
    )
    expect(httpPartial.body.complete).toBe(false)
    expect(httpPartial.body.truncated).toBe(true)
    expect(httpPartial.body.incomplete_reasons.length).toBeGreaterThan(0)
    await expect(page.locator('.mount-diff-partial')).toBeVisible()
    await expect(page.locator('.mount-diff-complete')).toHaveCount(0)
    await page.locator('.mount-diff-close').click()

    // Real mode-only change and real missing-object 409 typed errors.
    await open(`a/${MODE_ONLY_PATH}`)
    await clickAndCompare(`a/${MODE_ONLY_PATH}`, {
      expectErrorCode: 'file_diff_unsupported_change',
    })
    const modeHttp = await mountDiffHttp(
      serverAB!.url,
      fx!.genA,
      fx!.genB,
      `a/${MODE_ONLY_PATH}`,
    )
    expect(modeHttp.status).toBe(409)
    await page.locator('.mount-diff-close').click()

    await open(`a/${MISSING_OBJECT_PATH}`)
    await clickAndCompare(`a/${MISSING_OBJECT_PATH}`, {
      expectErrorCode: 'history_object_missing',
    })
    const missingHttp = await mountDiffHttp(
      serverAB!.url,
      fx!.genA,
      fx!.genB,
      `a/${MISSING_OBJECT_PATH}`,
    )
    expect(missingHttp.status).toBe(409)
  })

  test('real A=A same blob, wrong authorized root 409 and default no-capability zero calls', async ({
    page,
  }) => {
    test.setTimeout(240_000)
    expect(fx).toBeDefined()
    expect(serverAA).toBeDefined()
    expect(serverDefault).toBeDefined()
    expect(serverBadAuth).toBeDefined()
    const requests = recordApiRequests(page)
    const mountReqs = () => requestsTo(requests, '/api/v1/file/mount-diff')

    // A=A fixed pair capability is allowed and renders same_blob.
    requests.length = 0
    await openFileView(page, serverAA!.url, `a/${SAME_PATH}`, fx!.genA)
    await expect(page.locator('.mount-diff-open')).toHaveCount(1)
    expect(mountReqs()).toHaveLength(0)
    await page.locator('.mount-diff-open').click()
    await expect(page.locator('.mount-diff-loading')).toHaveCount(0)
    await expect(page.locator('.mount-diff-body')).toHaveCount(1)
    const httpAA = await mountDiffHttp(
      serverAA!.url,
      fx!.genA,
      fx!.genA,
      `a/${SAME_PATH}`,
    )
    expect(httpAA.status).toBe(200)
    expect(httpAA.body.same_blob).toBe(true)
    expect(httpAA.body.old_snapshot_id).toBe(fx!.genA)
    expect(httpAA.body.new_snapshot_id).toBe(fx!.genA)
    await comparePanelToHttp(page, httpAA.body)
    await expect(page.locator('.mount-diff-same-blob')).toBeVisible()
    await expect(page.locator('.mount-diff-hunks')).toHaveCount(0)
    expect(mountReqs()).toHaveLength(1)
    expect(mountReqs()[0].url.searchParams.get('old_snapshot_id')).toBe(fx!.genA)
    expect(mountReqs()[0].url.searchParams.get('new_snapshot_id')).toBe(fx!.genA)
    await page.locator('.mount-diff-close').click()

    // Wrong authorization mapping fails closed typed 409 before Git.
    await openFileView(page, serverBadAuth!.url, `a/${SAME_PATH}`, fx!.genB)
    await page.locator('.mount-diff-open').click()
    const authError = page.locator('.mount-diff-typed-error')
    await expect(authError).toHaveCount(1)
    await expect(authError).toHaveAttribute(
      'data-error-code',
      'mount_file_authorization_unavailable',
    )
    const badAuthHttp = await mountDiffHttp(
      serverBadAuth!.url,
      fx!.genA,
      fx!.genB,
      `a/${SAME_PATH}`,
    )
    expect(badAuthHttp.status).toBe(409)

    // Default no-flag serve: no mount-diff entry advertised, zero requests.
    requests.length = 0
    await openFileView(page, serverDefault!.url, `a/${SAME_PATH}`, fx!.genB)
    await expect(page.locator('.mount-diff-open')).toHaveCount(0)
    expect(mountReqs()).toHaveLength(0)
    expect(requestsTo(requests, '/api/v1/workspace')).toHaveLength(0)
    await expect(page.locator('.cm-content')).toContainText('shared')
    const caps = (await (
      await fetch(`${serverDefault!.url}/api/v1/capabilities`)
    ).json()) as {
      features?: { mount_file_diff?: boolean }
      endpoints?: string[]
      mount_file_diff_pair?: unknown
    }
    expect(caps.features?.mount_file_diff).toBeUndefined()
    expect(caps.endpoints ?? []).not.toContain('/api/v1/file/mount-diff')
    expect(caps.mount_file_diff_pair).toBeUndefined()
  })

  test('controlled busy and forged success mocks remain fail-closed and keep the file readable', async ({
    page,
  }) => {
    expect(fx).toBeDefined()
    expect(serverAB).toBeDefined()
    const requests = recordApiRequests(page)
    const mountReqs = () => requestsTo(requests, '/api/v1/file/mount-diff')
    requests.length = 0
    await openFileView(page, serverAB!.url, `a/${SAME_PATH}`, fx!.genB)
    await page.route('**/api/v1/file/mount-diff*', async (route) => {
      await route.fulfill({
        status: 503,
        contentType: 'application/json',
        body: JSON.stringify({ code: 'busy', error: 'busy queue timeout', retryable: true }),
      })
    })
    await page.locator('.mount-diff-open').click()
    const busy = page.locator('.mount-diff-typed-error.mount-diff-busy')
    await expect(busy).toHaveCount(1)
    await expect(busy).toHaveAttribute('data-error-code', 'busy')
    await expect(busy).toHaveAttribute('data-http-status', '503')
    expect(mountReqs()).toHaveLength(1)
    await expect(page.locator('.cm-content')).toContainText('shared')
    await page.unroute('**/api/v1/file/mount-diff*')
    await page.locator('.mount-diff-close').click()

    // Controlled forged success: take the real HTTP response and add a hidden
    // root field; the strict closed validator must reject it as provenance.
    const real = await mountDiffHttp(serverAB!.url, fx!.genA, fx!.genB, `a/${SAME_PATH}`)
    expect(real.status).toBe(200)
    const forged = { ...real.body, root: '/tmp/secret' }
    requests.length = 0
    await openFileView(page, serverAB!.url, `a/${SAME_PATH}`, fx!.genB)
    await page.route('**/api/v1/file/mount-diff*', async (route) => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(forged),
      })
    })
    await page.locator('.mount-diff-open').click()
    const provenance = page.locator('.mount-diff-provenance-unavailable')
    await expect(provenance).toHaveCount(1)
    await expect(provenance).toHaveAttribute('data-detail-code', 'malformed_success')
    await expect(page.locator('.mount-diff-hunk')).toHaveCount(0)
    await expect(page.locator('.cm-content')).toContainText('shared')
    await page.unroute('**/api/v1/file/mount-diff*')
  })
})
