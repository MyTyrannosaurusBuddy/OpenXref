import { expect, test } from '@playwright/test'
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
  repo: string,
  staticDir: string,
  oldDiff: string | null,
): Promise<{ child: ChildProcess; url: string; logs: () => string }> {
  const port = await freePort()
  let output = ''
  const args = [
    'serve',
    '-i',
    index,
    '--root',
    repo,
    '--static-dir',
    staticDir,
    '-p',
    String(port),
    '--bind',
    '127.0.0.1',
  ]
  if (oldDiff) args.push('--file-diff-old-snapshot', oldDiff)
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
        if (body.ready === true) {
          return { child, url, logs: () => output }
        }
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
interface DiffResponse {
  old_snapshot_id: string
  new_snapshot_id: string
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

const FILE = 'src/中文 空格%字面 file.c'
const STABLE = 'src/stable.txt'
const ONLY_B = 'src/only-in-b.txt'
const CONTENT_A = [
  'int value = 1;',
  'const char *marker = "old <tag> & quote";',
  'int keep2 = 3;',
  'int third = 3;',
  'int fourth = 4;',
  'int fifth = 5;',
  'int sixth = 6;',
  'int seventh = 7;',
  'int eighth = 8;',
  'int ninth = 9;',
  'int tenth = 10;',
  'int eleventh = 11;',
  '',
].join('\n')
const CONTENT_B = [
  'int value = 1;',
  'const char *marker = "new <img src=x onerror=alert(1)> & quote";',
  'int keep2 = 3;',
  'int third = 3;',
  'int fourth = 4;',
  'int fifth = 5;',
  'int sixth = 6;',
  'int seventh = 7;',
  'int eighth = 8;',
  'int ninth = 9;',
  'int tenth = 10;',
  'int eleventh = 111;',
  'int twelfth = 12;',
  '',
].join('\n')

async function diffHttp(
  serverUrl: string,
  oldPin: string,
  newPin: string,
  filePath: string,
): Promise<{ status: number; body: DiffResponse }> {
  const response = await fetch(
    `${serverUrl}/api/v1/file/diff?old_snapshot_id=${oldPin}&new_snapshot_id=${newPin}&path=${encodeURIComponent(filePath)}`,
  )
  const body = (await response.json()) as DiffResponse
  return { status: response.status, body }
}

async function comparePanelToHttp(
  page: import('@playwright/test').Page,
  http: DiffResponse,
) {
  const panel = page.locator('.file-diff-panel')
  await expect(panel).toBeVisible()
  const body = page.locator('.file-diff-body')
  await expect(body).toHaveAttribute('data-old-snapshot-id', http.old_snapshot_id)
  await expect(body).toHaveAttribute('data-new-snapshot-id', http.new_snapshot_id)
  await expect(body).toHaveAttribute('data-path', http.path)
  await expect(body).toHaveAttribute('data-old-commit', http.old_commit)
  await expect(body).toHaveAttribute('data-new-commit', http.new_commit)
  await expect(body).toHaveAttribute('data-old-blob', http.old_blob)
  await expect(body).toHaveAttribute('data-new-blob', http.new_blob)
  await expect(body).toHaveAttribute('data-same-blob', String(http.same_blob))
  await expect(body).toHaveAttribute('data-complete', String(http.complete))
  await expect(body).toHaveAttribute('data-truncated', String(http.truncated))
  await expect(body).toHaveAttribute('data-shallow', String(http.shallow))
  await expect(body).toHaveAttribute('data-context-lines', String(http.context_lines))
  await expect(body).toHaveAttribute('data-max-output-bytes', String(http.max_output_bytes))
  await expect(body).toHaveAttribute('data-max-lines', String(http.max_lines))
  await expect(body).toHaveAttribute('data-timeout-ms', String(http.timeout_ms))
  await expect(body).toHaveAttribute('data-output-bytes', String(http.output_bytes))
  await expect(body).toHaveAttribute('data-line-count', String(http.line_count))
  await expect(body).toHaveAttribute(
    'data-incomplete-reasons',
    http.incomplete_reasons.join(','),
  )
  await expect(page.locator('.file-diff-direction')).toContainText(
    `old snapshot ${http.old_snapshot_id}`,
  )
  await expect(page.locator('.file-diff-direction')).toContainText(
    `new snapshot ${http.new_snapshot_id}`,
  )
  await expect(page.locator('.file-diff-direction')).toContainText(http.old_commit)
  await expect(page.locator('.file-diff-direction')).toContainText(http.new_commit)
  await expect(page.locator('.file-diff-path')).toHaveText(http.path)
  const hunkEls = page.locator('.file-diff-hunk')
  await expect(hunkEls).toHaveCount(http.hunks.length)
  for (let h = 0; h < http.hunks.length; h += 1) {
    const hunk = http.hunks[h]
    const hunkEl = hunkEls.nth(h)
    await expect(hunkEl).toHaveAttribute('data-old-start', String(hunk.old_start))
    await expect(hunkEl).toHaveAttribute('data-old-lines', String(hunk.old_lines))
    await expect(hunkEl).toHaveAttribute('data-new-start', String(hunk.new_start))
    await expect(hunkEl).toHaveAttribute('data-new-lines', String(hunk.new_lines))
    await expect(hunkEl.locator('.file-diff-hunk-header')).toHaveText(hunk.header)
    const rows = hunkEl.locator('.file-diff-line')
    await expect(rows).toHaveCount(hunk.lines.length)
    for (let i = 0; i < hunk.lines.length; i += 1) {
      const line = hunk.lines[i]
      const row = rows.nth(i)
      await expect(row).toHaveAttribute('data-kind', line.kind)
      await expect(row).toHaveAttribute(
        'data-old-line',
        line.old_line == null ? '' : String(line.old_line),
      )
      await expect(row).toHaveAttribute(
        'data-new-line',
        line.new_line == null ? '' : String(line.new_line),
      )
      await expect(row.locator('.file-diff-line-old')).toHaveText(
        line.old_line == null ? '' : String(line.old_line),
      )
      await expect(row.locator('.file-diff-line-new')).toHaveText(
        line.new_line == null ? '' : String(line.new_line),
      )
      const marker =
        line.kind === 'addition'
          ? '+'
          : line.kind === 'deletion'
            ? '-'
            : line.kind === 'no_newline'
              ? '\\'
              : ' '
      await expect(row.locator('.file-diff-line-marker')).toHaveText(marker)
      await expect(row.locator('.file-diff-line-text')).toHaveText(line.text)
    }
  }
}

test.describe.serial('real-server file diff', () => {
  let tempRoot = ''
  let repo = ''
  let index = ''
  let staticDir = ''
  let binary = ''
  let genA = ''
  let genB = ''
  let commitA = ''
  let commitB = ''
  let serverEnabled:
    | { child: ChildProcess; url: string; logs: () => string }
    | undefined
  let serverDisabled:
    | { child: ChildProcess; url: string; logs: () => string }
    | undefined

  test.beforeAll(async () => {
    binary = binaryPath()
    staticDir = path.join(repoRoot(), 'web', 'dist')
    if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
      throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
    }
    tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-file-diff-real-'))
    repo = path.join(tempRoot, 'repo')
    index = path.join(tempRoot, 'index')
    fs.mkdirSync(repo, { recursive: true })
    git(repo, ['init', '-q'])
    git(repo, ['config', 'user.name', 'Diff Tester'])
    git(repo, ['config', 'user.email', 'diff-tester@example.test'])
    git(repo, ['config', 'core.autocrlf', 'false'])
    git(repo, ['config', 'commit.gpgsign', 'false'])
    fs.mkdirSync(path.join(repo, 'src'), { recursive: true })
    fs.writeFileSync(path.join(repo, FILE), CONTENT_A, 'utf8')
    fs.writeFileSync(path.join(repo, STABLE), 'same old\nsame second\n', 'utf8')
    git(repo, ['add', '.'])
    git(repo, ['commit', '-q', '-m', 'pinned diff A'])
    commitA = git(repo, ['rev-parse', 'HEAD'])
    runChecked(binary, ['index', repo, '-o', index])
    genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

    fs.writeFileSync(path.join(repo, FILE), CONTENT_B, 'utf8')
    fs.writeFileSync(path.join(repo, ONLY_B), 'only in new snapshot\n', 'utf8')
    git(repo, ['add', '.'])
    git(repo, ['commit', '-q', '-m', 'pinned diff B'])
    commitB = git(repo, ['rev-parse', 'HEAD'])
    runChecked(binary, ['index', repo, '-o', index])
    genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
    expect(genA).not.toBe(genB)
    expect(commitA).not.toBe(commitB)

    // Dirty worktree must not affect pinned file content or pinned A->B diff.
    fs.writeFileSync(path.join(repo, FILE), 'DIRTY WORKTREE MUST NOT APPEAR\n', 'utf8')
    fs.writeFileSync(path.join(repo, 'untracked-dirty.txt'), 'untracked\n', 'utf8')

    serverEnabled = await startServer(binary, index, repo, staticDir, genA)
    serverDisabled = await startServer(binary, index, repo, staticDir, null)
  })

  test.afterAll(async () => {
    await stopServer(serverEnabled?.child)
    await stopServer(serverDisabled?.child)
    if (tempRoot) fs.rmSync(tempRoot, { recursive: true, force: true })
  })

  test('enabled pair click sends exactly one three-parameter request and DOM matches same-pair HTTP', async ({
    page,
  }) => {
    expect(serverEnabled).toBeDefined()
    const requests: string[] = []
    page.on('request', (request) => {
      if (request.url().includes('/api/v1/file/diff')) requests.push(request.url())
    })
    await page.goto(
      `${serverEnabled!.url}/?path=${encodeURIComponent(FILE)}&line=1&snapshot_id=${genB}`,
    )
    await expect(page.locator('#filebar')).toContainText('中文 空格%字面 file.c')
    await expect(page.locator('.cm-content')).toContainText('int twelfth = 12;')
    await expect(page.locator('.cm-content')).not.toContainText('DIRTY WORKTREE')
    const openedUrl = page.url()
    expect(requests).toHaveLength(0)

    await page.locator('.file-diff-open').click()
    await expect(page.locator('.file-diff-panel')).toBeVisible()
    await expect(page.locator('.file-diff-loading')).toHaveCount(0)
    expect(requests).toHaveLength(1)
    const requestUrl = new URL(requests[0])
    expect(requestUrl.pathname).toContain('/api/v1/file/diff')
    expect([...requestUrl.searchParams.keys()].sort()).toEqual([
      'new_snapshot_id',
      'old_snapshot_id',
      'path',
    ])
    expect(requestUrl.searchParams.get('old_snapshot_id')).toBe(genA)
    expect(requestUrl.searchParams.get('new_snapshot_id')).toBe(genB)
    expect(requestUrl.searchParams.get('path')).toBe(FILE)

    const http = await diffHttp(serverEnabled!.url, genA, genB, FILE)
    expect(http.status).toBe(200)
    expect(http.body.old_snapshot_id).toBe(genA)
    expect(http.body.new_snapshot_id).toBe(genB)
    expect(http.body.old_commit).toBe(commitA)
    expect(http.body.new_commit).toBe(commitB)
    expect(http.body.path).toBe(FILE)
    expect(http.body.complete).toBe(true)
    expect(http.body.truncated).toBe(false)
    expect(http.body.shallow).toBe(false)
    expect(http.body.same_blob).toBe(false)
    expect(http.body.hunks.length).toBeGreaterThanOrEqual(2)
    await comparePanelToHttp(page, http.body)
    await expect(page.locator('.file-diff-partial')).toHaveCount(0)
    await expect(page.locator('.file-diff-complete')).toBeVisible()
    // Source-like text with '<', '&' and an img tag is rendered as plain text.
    await expect(page.locator('.file-diff-panel')).toContainText(
      '<img src=x onerror=alert(1)> & quote',
    )
    await expect(page.locator('.file-diff-panel img')).toHaveCount(0)
    await expect(page.locator('.file-diff-panel script')).toHaveCount(0)
    await expect(page.locator('.file-diff-panel')).not.toContainText('DIRTY WORKTREE')
    expect(page.url()).toBe(openedUrl)
    await expect(page.locator('.cm-content')).toContainText('int twelfth = 12;')
    await expect(page.locator('#filebar')).toContainText('中文 空格%字面 file.c')

    // Existing history and blame panels still work and mutually exclude diff.
    await page.locator('.file-history-open').click()
    await expect(page.locator('.file-history-panel')).toBeVisible()
    await expect(page.locator('.file-diff-panel')).toHaveCount(0)
    await expect(page.locator('.file-history-entry')).not.toHaveCount(0)
    await page.locator('.file-blame-open').click()
    await expect(page.locator('.file-blame-panel')).toBeVisible()
    await expect(page.locator('.file-history-panel')).toHaveCount(0)
    await expect(page.locator('.file-blame-line')).not.toHaveCount(0)
    await page.locator('.file-diff-open').click()
    await expect(page.locator('.file-diff-panel')).toBeVisible()
    await expect(page.locator('.file-blame-panel')).toHaveCount(0)
    await page.locator('.file-diff-close').click()
    await expect(page.locator('.file-diff-panel')).toHaveCount(0)
    await expect(page.locator('.xref-empty')).toContainText('Cross references appear here')
    expect(page.url()).toBe(openedUrl)
    expect(requests).toHaveLength(2) // one initial click + one re-open after blame
  })

  test('same blob, typed 409 unsupported change, and real shallow partial are rendered honestly', async ({
    page,
  }) => {
    expect(serverEnabled).toBeDefined()
    const requests: string[] = []
    page.on('request', (request) => {
      if (request.url().includes('/api/v1/file/diff')) requests.push(request.url())
    })

    // Same blob across A/B is explicit no-text-diff, not an empty error.
    await page.goto(
      `${serverEnabled!.url}/?path=${encodeURIComponent(STABLE)}&line=1&snapshot_id=${genB}`,
    )
    await expect(page.locator('#filebar')).toContainText('stable.txt')
    expect(requests).toHaveLength(0)
    await page.locator('.file-diff-open').click()
    await expect(page.locator('.file-diff-same-blob')).toBeVisible()
    const sameHttp = await diffHttp(serverEnabled!.url, genA, genB, STABLE)
    expect(sameHttp.status).toBe(200)
    expect(sameHttp.body.same_blob).toBe(true)
    expect(sameHttp.body.hunks).toEqual([])
    await comparePanelToHttp(page, sameHttp.body)
    await expect(page.locator('.file-diff-complete')).toBeVisible()
    await expect(page.locator('.file-diff-hunks')).toHaveCount(0)
    await expect(page.locator('.file-diff-partial')).toHaveCount(0)
    expect(requests).toHaveLength(1)
    await page.locator('.file-diff-close').click()

    // Addition in the new snapshot is a typed 409 unsupported change.
    await page.goto(
      `${serverEnabled!.url}/?path=${encodeURIComponent(ONLY_B)}&line=1&snapshot_id=${genB}`,
    )
    await expect(page.locator('#filebar')).toContainText('only-in-b.txt')
    await page.locator('.file-diff-open').click()
    const errorBox = page.locator('.file-diff-error')
    await expect(errorBox).toBeVisible()
    await expect(errorBox).toHaveAttribute('data-error-code', 'file_diff_unsupported_change')
    await expect(errorBox).toContainText('Unsupported change')
    await expect(page.locator('.file-diff-hunks')).toHaveCount(0)
    await expect(page.locator('.file-diff-complete')).toHaveCount(0)
    await expect(page.locator('.file-diff-partial')).toHaveCount(0)
    await expect(page.locator('.file-diff-same-blob')).toHaveCount(0)
    const unsupportedHttp = await diffHttp(serverEnabled!.url, genA, genB, ONLY_B)
    expect(unsupportedHttp.status).toBe(409)
    expect(requests).toHaveLength(2)

    // Real shallow repository: 200 partial with shallow_repository, retained
    // hunks, never complete.
    fs.writeFileSync(path.join(repo, '.git', 'shallow'), `${commitB}\n`, 'utf8')
    await page.goto(
      `${serverEnabled!.url}/?path=${encodeURIComponent(FILE)}&line=1&snapshot_id=${genB}`,
    )
    await expect(page.locator('#filebar')).toContainText('中文 空格%字面 file.c')
    await page.locator('.file-diff-open').click()
    await expect(page.locator('.file-diff-partial')).toBeVisible()
    const shallowHttp = await diffHttp(serverEnabled!.url, genA, genB, FILE)
    expect(shallowHttp.status).toBe(200)
    expect(shallowHttp.body.shallow).toBe(true)
    expect(shallowHttp.body.complete).toBe(false)
    expect(shallowHttp.body.truncated).toBe(false)
    expect(shallowHttp.body.incomplete_reasons).toEqual(['shallow_repository'])
    expect(shallowHttp.body.hunks.length).toBeGreaterThan(0)
    await comparePanelToHttp(page, shallowHttp.body)
    await expect(page.locator('.file-diff-partial-shallow')).toContainText('shallow clone')
    await expect(page.locator('.file-diff-partial-cap')).toHaveCount(0)
    await expect(page.locator('.file-diff-complete')).toHaveCount(0)
    await expect(page.locator('.file-diff-hunk')).not.toHaveCount(0)
    expect(requests).toHaveLength(3)
  })

  test('unconfigured server sends no diff request and keeps file readable', async ({
    page,
  }) => {
    expect(serverDisabled).toBeDefined()
    let diffRequests = 0
    page.on('request', (request) => {
      if (request.url().includes('/api/v1/file/diff')) diffRequests += 1
    })
    await page.goto(
      `${serverDisabled!.url}/?path=${encodeURIComponent(FILE)}&line=1&snapshot_id=${genB}`,
    )
    await expect(page.locator('#filebar')).toContainText('中文 空格%字面 file.c')
    await expect(page.locator('.cm-content')).toContainText('int twelfth = 12;')
    const openedUrl = page.url()
    await page.locator('.file-diff-open').click()
    const unavailable = page.locator('.file-diff-unavailable')
    await expect(unavailable).toBeVisible()
    await expect(unavailable).toHaveAttribute('data-error-code', 'diff_capability_unavailable')
    expect(diffRequests).toBe(0)
    await expect(page.locator('.file-diff-hunks')).toHaveCount(0)
    await expect(page.locator('.file-diff-complete')).toHaveCount(0)
    await expect(page.locator('.cm-content')).toContainText('int twelfth = 12;')
    expect(page.url()).toBe(openedUrl)

    const caps = (await (await fetch(`${serverDisabled!.url}/api/v1/capabilities`)).json()) as {
      features?: { file_diff?: boolean }
      file_diff_pair?: unknown
    }
    expect(caps.features?.file_diff).toBe(false)
    expect(caps.file_diff_pair).toBeUndefined()
  })
})
