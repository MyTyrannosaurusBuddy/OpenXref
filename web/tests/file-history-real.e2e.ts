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

interface HistoryEntry {
  commit: string
  parents: string[]
  author_name: string
  author_email: string
  author_time: number
  committer_time: number
  subject: string
}
interface HistoryResponse {
  snapshot_id: string
  recorded_commit: string
  path: string
  entries: HistoryEntry[]
  complete: boolean
  renames_followed: boolean
  rename_boundary_note: string
}

const FILE_ONE = 'src/中文 历史 file.c'
const FILE_TWO = 'src/other file.c'

test.describe.serial('real-server file history', () => {
  let tempRoot = ''
  let repo = ''
  let index = ''
  let staticDir = ''
  let binary = ''
  let genA = ''
  let genB = ''
  let commitOne = ''
  let commitTwo = ''
  let serverA: { child: ChildProcess; url: string; logs: () => string } | undefined
  let serverB: { child: ChildProcess; url: string; logs: () => string } | undefined

  test.beforeAll(async () => {
    binary = binaryPath()
    staticDir = path.join(repoRoot(), 'web', 'dist')
    if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
      throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
    }
    tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-file-history-real-'))
    repo = path.join(tempRoot, 'repo')
    index = path.join(tempRoot, 'index')
    fs.mkdirSync(repo, { recursive: true })
    git(repo, ['init', '-q'])
    git(repo, ['config', 'user.name', 'History Tester'])
    git(repo, ['config', 'user.email', 'history-tester@example.test'])
    fs.mkdirSync(path.join(repo, 'src'), { recursive: true })
    fs.writeFileSync(path.join(repo, FILE_ONE), 'int version = 1;\n', 'utf8')
    fs.writeFileSync(path.join(repo, FILE_TWO), 'int other = 1;\n', 'utf8')
    git(repo, ['add', '.'])
    git(repo, ['commit', '-q', '-m', 'initial commit with unicode path'], undefined, {
      GIT_AUTHOR_DATE: '2026-01-01T00:00:00Z',
      GIT_COMMITTER_DATE: '2026-01-01T00:00:00Z',
    })
    commitOne = git(repo, ['rev-parse', 'HEAD'])
    runChecked(binary, ['index', repo, '-o', index])
    genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

    fs.writeFileSync(path.join(repo, FILE_ONE), 'int version = 2;\n', 'utf8')
    git(repo, ['add', '.'])
    git(repo, ['commit', '-q', '-m', 'second commit must not leak into old pin'], undefined, {
      GIT_AUTHOR_DATE: '2026-01-02T00:00:00Z',
      GIT_COMMITTER_DATE: '2026-01-02T00:00:00Z',
    })
    commitTwo = git(repo, ['rev-parse', 'HEAD'])
    runChecked(binary, ['index', repo, '-o', index])
    genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
    expect(genA).not.toBe(genB)
    expect(commitOne).not.toBe(commitTwo)
    expect(fs.existsSync(path.join(index, 'generations', genA))).toBe(true)
    expect(fs.existsSync(path.join(index, 'generations', genB))).toBe(true)

    serverA = await startServer(binary, index, repo, genA, staticDir)
    serverB = await startServer(binary, index, repo, genB, staticDir)
  })

  test.afterAll(async () => {
    await stopServer(serverA?.child)
    await stopServer(serverB?.child)
    if (tempRoot) fs.rmSync(tempRoot, { recursive: true, force: true })
  })

  test('old pinned A generation shows only its recorded history and matches HTTP item-by-item', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    expect(serverB).toBeDefined()
    const historyAUrl = `${serverA!.url}/api/v1/file/history?path=${encodeURIComponent(FILE_ONE)}&snapshot_id=${genA}`
    const responseA = await fetch(historyAUrl)
    expect(responseA.status).toBe(200)
    const historyA = (await responseA.json()) as HistoryResponse
    expect(historyA.snapshot_id).toBe(genA)
    expect(historyA.path).toBe(FILE_ONE)
    expect(historyA.recorded_commit).toBe(commitOne)
    expect(historyA.entries).toHaveLength(1)
    expect(historyA.entries[0].commit).toBe(commitOne)
    expect(historyA.entries[0].subject).toBe('initial commit with unicode path')
    expect(historyA.complete).toBe(true)
    expect(historyA.renames_followed).toBe(false)
    expect(historyA.rename_boundary_note).toContain('renames are not followed')

    // Generation B really exists and has the newer commit; old pin A must not
    // include it or working-tree/current content.
    const responseB = await fetch(
      `${serverB!.url}/api/v1/file/history?path=${encodeURIComponent(FILE_ONE)}&snapshot_id=${genB}`,
    )
    expect(responseB.status).toBe(200)
    const historyB = (await responseB.json()) as HistoryResponse
    expect(historyB.snapshot_id).toBe(genB)
    expect(historyB.recorded_commit).toBe(commitTwo)
    expect(historyB.entries.map((entry) => entry.commit)).toEqual([commitTwo, commitOne])
    expect(historyB.entries[0].subject).toBe('second commit must not leak into old pin')

    await page.goto(
      `${serverA!.url}/?path=${encodeURIComponent(FILE_ONE)}&line=1&snapshot_id=${genA}`,
    )
    await expect(page.locator('#filebar')).toContainText('中文 历史 file.c')
    await expect(page.locator('.cm-content')).toContainText('int version = 1;')
    await expect(page.locator('.cm-content')).not.toContainText('int version = 2;')
    const pinnedUrl = page.url()
    expect(new URL(pinnedUrl).searchParams.get('snapshot_id')).toBe(genA)

    await page.locator('.file-history-open').click()
    await expect(page.locator('.file-history-panel')).toBeVisible()
    await expect(page.locator('.file-history-subject')).toContainText(
      `Recorded commit ${commitOne}`,
    )
    await expect(page.locator('.file-history-subject')).toContainText(`snapshot ${genA}`)
    await expect(page.locator('.file-history-path')).toHaveText(FILE_ONE)
    await expect(page.locator('.file-history-rename-note')).toContainText(
      historyA.rename_boundary_note,
    )
    const rows = page.locator('.file-history-entry')
    await expect(rows).toHaveCount(historyA.entries.length)
    for (let i = 0; i < historyA.entries.length; i += 1) {
      const entry = historyA.entries[i]
      const row = rows.nth(i)
      await expect(row).toHaveAttribute('data-commit', entry.commit)
      await expect(row).toHaveAttribute('data-parents', entry.parents.join(','))
      await expect(row).toHaveAttribute('data-author-name', entry.author_name)
      await expect(row).toHaveAttribute('data-author-email', entry.author_email)
      await expect(row).toHaveAttribute('data-author-time', String(entry.author_time))
      await expect(row).toHaveAttribute('data-committer-time', String(entry.committer_time))
      await expect(row).toHaveAttribute('data-subject', entry.subject)
      await expect(row).toContainText(entry.commit)
      await expect(row).toContainText(entry.subject)
    }
    await expect(page.locator('.file-history-panel')).not.toContainText(commitTwo)
    await expect(page.locator('.file-history-panel')).not.toContainText(
      'second commit must not leak into old pin',
    )
    await expect(page.locator('.file-history-panel button', { hasText: /load more/i })).toHaveCount(0)
    await expect(page.locator('.cm-content')).toContainText('int version = 1;')
    await expect(page.locator('#filebar')).toContainText('中文 历史 file.c')
    expect(page.url()).toBe(pinnedUrl)
  })

  test('delayed real history response cannot overwrite another pinned path or Back restore', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    await page.goto(
      `${serverA!.url}/?path=${encodeURIComponent(FILE_ONE)}&line=1&snapshot_id=${genA}`,
    )
    await expect(page.locator('#filebar')).toContainText('中文 历史 file.c')
    await expect(page.locator('.cm-content')).toContainText('int version = 1;')
    let releaseHistory!: () => void
    const gate = new Promise<void>((resolve) => {
      releaseHistory = resolve
    })
    let historyStarted!: () => void
    const started = new Promise<void>((resolve) => {
      historyStarted = resolve
    })
    let holdFirst = true
    await page.route('**/api/v1/file/history**', async (route) => {
      if (holdFirst) {
        holdFirst = false
        const response = await route.fetch()
        historyStarted()
        await gate
        await route.fulfill({ response })
        return
      }
      await route.continue()
    })
    await page.locator('.file-history-open').click()
    await expect(page.locator('.file-history-loading')).toBeVisible()
    await started

    // Same pinned snapshot, different path, while A's real HTTP response is held.
    await page.locator('#filebar .file-link', { hasText: 'src' }).click()
    await expect(page.locator('.dir-row', { hasText: 'other file.c' })).toBeVisible()
    await page.locator('.dir-row', { hasText: 'other file.c' }).click()
    await expect(page.locator('#filebar')).toContainText('other file.c')
    await expect(page.locator('.cm-content')).toContainText('int other = 1;')
    const otherUrl = page.url()
    expect(new URL(otherUrl).searchParams.get('path')).toBe(FILE_TWO)
    expect(new URL(otherUrl).searchParams.get('snapshot_id')).toBe(genA)

    releaseHistory()
    await page.waitForTimeout(150)
    await expect(page.locator('.file-history-panel')).toHaveCount(0)
    await expect(page.locator('.file-history-entry')).toHaveCount(0)
    await expect(page.locator('.xref-empty')).toContainText('Cross references appear here')
    await expect(page.locator('#filebar')).toContainText('other file.c')
    await expect(page.locator('.cm-content')).toContainText('int other = 1;')
    expect(page.url()).toBe(otherUrl)

    // Back returns to directory, then the original fixed pinned file link.
    await page.goBack()
    await expect(page.locator('.dir-row', { hasText: '中文 历史 file.c' })).toBeVisible()
    await page.goBack()
    await expect(page.locator('#filebar')).toContainText('中文 历史 file.c')
    await expect(page.locator('.cm-content')).toContainText('int version = 1;')
    const backUrl = new URL(page.url())
    expect(backUrl.searchParams.get('path')).toBe(FILE_ONE)
    expect(backUrl.searchParams.get('snapshot_id')).toBe(genA)
  })

  test('closing a pending real history panel stays closed after the response is released', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    await page.goto(
      `${serverA!.url}/?path=${encodeURIComponent(FILE_ONE)}&line=1&snapshot_id=${genA}`,
    )
    await expect(page.locator('#filebar')).toContainText('中文 历史 file.c')
    const beforeUrl = page.url()
    let releaseHistory!: () => void
    const gate = new Promise<void>((resolve) => {
      releaseHistory = resolve
    })
    let historyStarted!: () => void
    const started = new Promise<void>((resolve) => {
      historyStarted = resolve
    })
    await page.route('**/api/v1/file/history**', async (route) => {
      const response = await route.fetch()
      historyStarted()
      await gate
      await route.fulfill({ response })
    })
    await page.locator('.file-history-open').click()
    await expect(page.locator('.file-history-loading')).toBeVisible()
    await started
    await page.locator('.file-history-close').click()
    await expect(page.locator('.file-history-panel')).toHaveCount(0)
    await expect(page.locator('.xref-empty')).toContainText('Cross references appear here')
    releaseHistory()
    await page.waitForTimeout(150)
    await expect(page.locator('.file-history-panel')).toHaveCount(0)
    await expect(page.locator('.file-history-entry')).toHaveCount(0)
    await expect(page.locator('.xref-empty')).toContainText('Cross references appear here')
    await expect(page.locator('#filebar')).toContainText('中文 历史 file.c')
    await expect(page.locator('.cm-content')).toContainText('int version = 1;')
    expect(page.url()).toBe(beforeUrl)
  })
})
