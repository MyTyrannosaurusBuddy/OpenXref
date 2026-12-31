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

function runChecked(command: string, args: string[], cwd?: string, env?: NodeJS.ProcessEnv) {
  const result = spawnSync(command, args, {
    cwd,
    env: { ...process.env, ...env },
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

function git(repo: string, args: string[], env?: NodeJS.ProcessEnv): string {
  return runChecked('git', ['-C', repo, ...args], undefined, env)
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
  snapshot: string,
  staticDir: string,
): Promise<{ child: ChildProcess; url: string; logs: () => string }> {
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

interface BlameLine {
  line_number: number
  commit: string
  source_path: string
  original_line: number
}
interface BlameResponse {
  snapshot_id: string
  recorded_commit: string
  path: string
  start_line: number
  end_line: number
  max_lines: number
  lines: BlameLine[]
  complete: boolean
  truncated: boolean
  shallow: boolean
  moves_copies_followed: boolean
  incomplete_reasons: string[]
}

const FILE = 'src/中文 归属 file.c'
const CONTENT_A = 'int value = 1;\nint second = 2;\nint third = 3;\n'
const CONTENT_B =
  'int value = 1;\nint second = 22;\nint third = 3;\nint fourth = 4;\n'
const CONTENT_C = 'int value = 1;\nint second = 22;\nint third = 333;\nint fourth = 4;\n'

async function blameHttp(
  serverUrl: string,
  snapshot: string,
  startLine: number,
  endLine: number,
): Promise<BlameResponse> {
  const response = await fetch(
    `${serverUrl}/api/v1/file/blame?snapshot_id=${snapshot}&path=${encodeURIComponent(FILE)}&start_line=${startLine}&end_line=${endLine}`,
  )
  expect(response.status).toBe(200)
  return (await response.json()) as BlameResponse
}

async function comparePanelToHttp(
  page: import('@playwright/test').Page,
  serverUrl: string,
  snapshot: string,
  expectedComplete: boolean,
) {
  const panel = page.locator('.file-blame-panel')
  await expect(panel).toBeVisible()
  const body = page.locator('.file-blame-body')
  const startLine = Number(await body.getAttribute('data-start-line'))
  const endLine = Number(await body.getAttribute('data-end-line'))
  expect(startLine).toBeGreaterThanOrEqual(1)
  expect(endLine).toBeGreaterThanOrEqual(startLine)
  expect(endLine - startLine + 1).toBeLessThanOrEqual(200)
  const http = await blameHttp(serverUrl, snapshot, startLine, endLine)
  expect(http.snapshot_id).toBe(snapshot)
  expect(http.path).toBe(FILE)
  expect(http.complete).toBe(expectedComplete)
  expect(http.moves_copies_followed).toBe(false)
  await expect(page.locator('.file-blame-range')).toContainText(
    `Loaded window lines ${startLine}–${endLine}`,
  )
  await expect(page.locator('.file-blame-range')).toContainText(
    `blame request lines ${startLine}–${endLine}`,
  )
  await expect(page.locator('.file-blame-subject')).toContainText(
    `Recorded commit ${http.recorded_commit}`,
  )
  const rows = page.locator('.file-blame-line')
  await expect(rows).toHaveCount(http.lines.length)
  for (let i = 0; i < http.lines.length; i += 1) {
    const line = http.lines[i]
    const row = rows.nth(i)
    await expect(row).toHaveAttribute('data-line-number', String(line.line_number))
    await expect(row).toHaveAttribute('data-commit', line.commit)
    await expect(row).toHaveAttribute('data-source-path', line.source_path)
    await expect(row).toHaveAttribute('data-original-line', String(line.original_line))
    await expect(row.locator('.file-blame-line-number')).toHaveText(String(line.line_number))
    await expect(row.locator('.file-blame-line-commit')).toHaveText(line.commit)
    await expect(row.locator('.file-blame-line-source')).toHaveText(line.source_path)
    await expect(row.locator('.file-blame-line-original')).toContainText(
      `original line ${line.original_line}`,
    )
  }
  return http
}

test.describe.serial('real-server file blame', () => {
  let tempRoot = ''
  let repo = ''
  let index = ''
  let staticDir = ''
  let binary = ''
  let genA = ''
  let genB = ''
  let commitOne = ''
  let commitTwo = ''
  let commitThree = ''
  let serverA: { child: ChildProcess; url: string; logs: () => string } | undefined
  let serverB: { child: ChildProcess; url: string; logs: () => string } | undefined

  test.beforeAll(async () => {
    binary = binaryPath()
    staticDir = path.join(repoRoot(), 'web', 'dist')
    if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
      throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
    }
    tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-file-blame-real-'))
    repo = path.join(tempRoot, 'repo')
    index = path.join(tempRoot, 'index')
    fs.mkdirSync(repo, { recursive: true })
    git(repo, ['init', '-q'])
    git(repo, ['config', 'user.name', 'Blame Tester'])
    git(repo, ['config', 'user.email', 'blame-tester@example.test'])
    fs.mkdirSync(path.join(repo, 'src'), { recursive: true })
    fs.writeFileSync(path.join(repo, FILE), CONTENT_A, 'utf8')
    git(repo, ['add', '.'])
    git(repo, ['commit', '-q', '-m', 'initial pinned blame commit'])
    commitOne = git(repo, ['rev-parse', 'HEAD'])
    runChecked(binary, ['index', repo, '-o', index])
    genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

    fs.writeFileSync(path.join(repo, FILE), CONTENT_B, 'utf8')
    git(repo, ['add', '.'])
    git(repo, ['commit', '-q', '-m', 'second pinned blame commit'])
    commitTwo = git(repo, ['rev-parse', 'HEAD'])
    runChecked(binary, ['index', repo, '-o', index])
    genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
    expect(genA).not.toBe(genB)
    expect(commitOne).not.toBe(commitTwo)

    // Unpinned C plus live dirty worktree/untracked file after both pins.
    fs.writeFileSync(path.join(repo, FILE), CONTENT_C, 'utf8')
    git(repo, ['add', '.'])
    git(repo, ['commit', '-q', '-m', 'unpinned commit must not change A or B'])
    commitThree = git(repo, ['rev-parse', 'HEAD'])
    expect(commitThree).not.toBe(commitTwo)
    fs.writeFileSync(path.join(repo, FILE), 'DIRTY WORKTREE MUST NOT APPEAR\n', 'utf8')
    fs.writeFileSync(path.join(repo, 'untracked-dirty.txt'), 'untracked\n', 'utf8')

    serverA = await startServer(binary, index, repo, genA, staticDir)
    serverB = await startServer(binary, index, repo, genB, staticDir)
  })

  test.afterAll(async () => {
    await stopServer(serverA?.child)
    await stopServer(serverB?.child)
    if (tempRoot) fs.rmSync(tempRoot, { recursive: true, force: true })
  })

  test('old pinned A shows commit 1 attribution matching same-pin HTTP and ignoring C/dirty', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    expect(serverB).toBeDefined()
    // Independently compare raw HTTP A/B before browser interaction.
    const httpA = await blameHttp(serverA!.url, genA, 1, 3)
    expect(httpA.snapshot_id).toBe(genA)
    expect(httpA.recorded_commit).toBe(commitOne)
    expect(httpA.path).toBe(FILE)
    expect(httpA.lines).toHaveLength(3)
    expect(httpA.lines.map((line) => line.commit)).toEqual([
      commitOne,
      commitOne,
      commitOne,
    ])
    expect(httpA.lines.map((line) => line.source_path)).toEqual([FILE, FILE, FILE])
    expect(httpA.lines.map((line) => line.line_number)).toEqual([1, 2, 3])
    expect(httpA.complete).toBe(true)
    expect(httpA.moves_copies_followed).toBe(false)
    const httpB = await blameHttp(serverB!.url, genB, 1, 4)
    expect(httpB.snapshot_id).toBe(genB)
    expect(httpB.recorded_commit).toBe(commitTwo)
    expect(httpB.lines.map((line) => line.commit)).toEqual([
      commitOne,
      commitTwo,
      commitOne,
      commitTwo,
    ])

    const pinnedUrl = `${serverA!.url}/?path=${encodeURIComponent(FILE)}&line=1&snapshot_id=${genA}`
    await page.goto(pinnedUrl)
    await expect(page.locator('#filebar')).toContainText('中文 归属 file.c')
    await expect(page.locator('.cm-content')).toContainText('int value = 1;')
    const openedUrl = page.url()
    expect(new URL(openedUrl).searchParams.get('snapshot_id')).toBe(genA)
    expect(new URL(openedUrl).searchParams.get('path')).toBe(FILE)
    await expect(page.locator('.cm-content')).not.toContainText('int version')
    await expect(page.locator('.cm-content')).not.toContainText('DIRTY WORKTREE')
    await page.locator('.file-blame-open').click()
    const before = await comparePanelToHttp(page, serverA!.url, genA, true)
    expect(before.lines.map((line) => line.commit)).toEqual([
      commitOne,
      commitOne,
      commitOne,
    ])
    expect(before.lines.every((line) => line.commit !== commitTwo)).toBe(true)
    expect(before.lines.every((line) => line.commit !== commitThree)).toBe(true)
    expect(page.url()).toBe(openedUrl)
    await expect(page.locator('.file-blame-partial')).toHaveCount(0)
    await expect(page.locator('.cm-content')).toContainText('int third = 3;')
    await expect(page.locator('#filebar')).toContainText('中文 归属 file.c')

    // Worktree dirtiness and unpinned C still do not affect the pinned A view.
    fs.writeFileSync(path.join(repo, FILE), 'DIRTY AGAIN MUST NOT APPEAR\n', 'utf8')
    const httpAgain = await blameHttp(serverA!.url, genA, 1, 3)
    expect(httpAgain).toEqual(httpA)
    await page.reload()
    await expect(page.locator('#filebar')).toContainText('中文 归属 file.c')
    await expect(page.locator('.cm-content')).toContainText('int value = 1;')
    await expect(page.locator('.cm-content')).not.toContainText('DIRTY AGAIN')
    await page.locator('.file-blame-open').click()
    const after = await comparePanelToHttp(page, serverA!.url, genA, true)
    expect(after).toEqual(before)
    expect(page.url()).toBe(openedUrl)
  })

  test('newer pinned B shows mixed per-line commits matching same-pin HTTP', async ({
    page,
  }) => {
    expect(serverB).toBeDefined()
    const pinnedUrl = `${serverB!.url}/?path=${encodeURIComponent(FILE)}&line=2&snapshot_id=${genB}`
    await page.goto(pinnedUrl)
    await expect(page.locator('#filebar')).toContainText('中文 归属 file.c')
    await expect(page.locator('.cm-content')).toContainText('int second = 22;')
    const openedUrl = page.url()
    expect(new URL(openedUrl).searchParams.get('snapshot_id')).toBe(genB)
    expect(new URL(openedUrl).searchParams.get('path')).toBe(FILE)
    await page.locator('.file-blame-open').click()
    const http = await comparePanelToHttp(page, serverB!.url, genB, true)
    expect(http.recorded_commit).toBe(commitTwo)
    expect(http.lines.map((line) => line.commit)).toEqual([
      commitOne,
      commitTwo,
      commitOne,
      commitTwo,
    ])
    expect(http.lines[1].commit).toBe(commitTwo)
    expect(http.lines[1].original_line).toBe(2)
    await expect(page.locator('.cm-content')).not.toContainText('DIRTY WORKTREE')
    expect(page.url()).toBe(openedUrl)
  })
})
