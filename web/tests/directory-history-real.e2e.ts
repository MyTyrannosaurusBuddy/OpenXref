import { expect, test, type Page } from '@playwright/test'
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

interface Server {
  child: ChildProcess
  url: string
  logs: () => string
}

async function startServer(
  binary: string,
  index: string,
  repo: string,
  snapshot: string | null,
  staticDir: string,
): Promise<Server> {
  const port = await freePort()
  const args = ['serve', '-i', index, '--root', repo, '--static-dir', staticDir]
  if (snapshot) args.push('--snapshot', snapshot)
  args.push('-p', String(port), '--bind', '127.0.0.1')
  let output = ''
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

interface DirectoryHistoryEntry {
  commit: string
  parents: string[]
  author_name: string
  author_email: string
  author_time: number
  committer_time: number
  subject: string
}
interface DirectoryHistoryPayload {
  snapshot_id: string
  recorded_commit: string
  path: string
  max_commits_scanned: number
  max_output_bytes: number
  entries: DirectoryHistoryEntry[]
  commits_scanned: number
  output_bytes: number
  has_next: boolean
  range_exhausted: boolean
  complete: boolean
  truncated: boolean
  shallow: boolean
  renames_followed: boolean
  rename_boundary_note: string
  incomplete_reasons: string[]
}

const TARGET = 'src/中文 空格%目录'
const SIBLING = 'src/中文 空格%目录_extra'

async function prefixHistoryJson(
  serverUrl: string,
  snapshot: string,
  directory: string,
): Promise<DirectoryHistoryPayload> {
  const response = await fetch(
    `${serverUrl}/api/v1/directory/history?snapshot_id=${encodeURIComponent(snapshot)}&path=${encodeURIComponent(directory)}`,
  )
  expect(response.status).toBe(200)
  const body = (await response.json()) as DirectoryHistoryPayload & {
    root?: unknown
    next_page_token?: unknown
    cursor?: unknown
  }
  expect(body.root).toBeUndefined()
  expect(body.next_page_token).toBeUndefined()
  expect(body.cursor).toBeUndefined()
  expect(body.snapshot_id).toBe(snapshot)
  expect(body.path).toBe(directory)
  return body
}

async function expectPanelMatchesJson(
  page: Page,
  json: DirectoryHistoryPayload,
) {
  const panel = page.locator('.directory-history-panel')
  await expect(panel).toBeVisible()
  const body = page.locator('.directory-history-body')
  await expect(body).toHaveAttribute('data-snapshot-id', json.snapshot_id)
  await expect(body).toHaveAttribute('data-path', json.path)
  await expect(body).toHaveAttribute('data-recorded-commit', json.recorded_commit)
  await expect(body).toHaveAttribute('data-complete', String(json.complete))
  await expect(body).toHaveAttribute('data-truncated', String(json.truncated))
  await expect(body).toHaveAttribute('data-shallow', String(json.shallow))
  await expect(body).toHaveAttribute('data-has-next', String(json.has_next))
  await expect(body).toHaveAttribute(
    'data-range-exhausted',
    String(json.range_exhausted),
  )
  await expect(body).toHaveAttribute(
    'data-renames-followed',
    String(json.renames_followed),
  )
  await expect(page.locator('.directory-history-recorded')).toContainText(
    json.recorded_commit,
  )
  await expect(page.locator('.directory-history-recorded')).toContainText(
    json.snapshot_id,
  )
  await expect(page.locator('.directory-history-path')).toHaveText(json.path)
  await expect(page.locator('.directory-history-range')).toContainText(
    `Entries ${json.entries.length}`,
  )
  await expect(page.locator('.directory-history-range')).toContainText(
    `commits scanned ${json.commits_scanned}`,
  )
  await expect(page.locator('.directory-history-range')).toContainText(
    `output ${json.output_bytes} bytes`,
  )
  await expect(page.locator('.directory-history-range')).toContainText(
    `max commits scanned ${json.max_commits_scanned}`,
  )
  await expect(page.locator('.directory-history-range')).toContainText(
    `max output bytes ${json.max_output_bytes}`,
  )
  await expect(page.locator('.directory-history-rename-note')).toContainText(
    json.rename_boundary_note,
  )
  const rows = page.locator('.directory-history-entry')
  await expect(rows).toHaveCount(json.entries.length)
  for (let i = 0; i < json.entries.length; i += 1) {
    const entry = json.entries[i]
    const row = rows.nth(i)
    await expect(row).toHaveAttribute('data-commit', entry.commit)
    await expect(row).toHaveAttribute('data-parents', entry.parents.join(','))
    await expect(row).toHaveAttribute('data-author-name', entry.author_name)
    await expect(row).toHaveAttribute('data-author-email', entry.author_email)
    await expect(row).toHaveAttribute('data-author-time', String(entry.author_time))
    await expect(row).toHaveAttribute(
      'data-committer-time',
      String(entry.committer_time),
    )
    await expect(row).toHaveAttribute('data-subject', entry.subject)
    await expect(row.locator('.directory-history-commit')).toHaveText(entry.commit)
    await expect(row.locator('.directory-history-entry-subject')).toHaveText(
      entry.subject,
    )
    await expect(row.locator('.directory-history-entry-meta')).toContainText(
      entry.author_email,
    )
  }
  if (json.complete) {
    await expect(page.locator('.directory-history-complete')).toBeVisible()
    await expect(page.locator('.directory-history-partial')).toHaveCount(0)
    if (json.entries.length === 0) {
      await expect(page.locator('.directory-history-empty')).toBeVisible()
    } else {
      await expect(page.locator('.directory-history-empty')).toHaveCount(0)
    }
    await expect(page.locator('.directory-history-empty-partial')).toHaveCount(0)
  } else {
    await expect(page.locator('.directory-history-complete')).toHaveCount(0)
    await expect(page.locator('.directory-history-partial')).toBeVisible()
    await expect(page.locator('.directory-history-empty')).toHaveCount(0)
    if (json.entries.length === 0) {
      await expect(page.locator('.directory-history-empty-partial')).toBeVisible()
    } else {
      await expect(page.locator('.directory-history-empty-partial')).toHaveCount(0)
    }
  }
  await expect(
    page.locator('.directory-history-panel button', { hasText: /load more/i }),
  ).toHaveCount(0)
  await expect(page.locator('.directory-history-panel .search-more')).toHaveCount(0)
  await expect(page.locator('.directory-history-panel .dir-more')).toHaveCount(0)
  // The panel must never expose a local absolute repo path.
  expect(await panel.textContent()).not.toMatch(
    /[A-Za-z]:[\\/]|openxref-directory-history-real/,
  )
}

function directoryHistoryRequestUrls(page: Page): URL[] {
  const urls: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.endsWith('/api/v1/directory/history')) urls.push(url)
  })
  return urls
}

test.describe.serial('real-server directory history panel', () => {
  let tempRoot = ''
  let repo = ''
  let index = ''
  let staticDir = ''
  let binary = ''
  let genA = ''
  let genB = ''
  let genC = ''
  let commitMerge = ''
  let commitDelete = ''
  let commitRecreate = ''
  let commitC = ''
  let serverA: Server | undefined
  let serverB: Server | undefined

  test.beforeAll(async () => {
    binary = binaryPath()
    staticDir = path.join(repoRoot(), 'web', 'dist')
    if (!fs.existsSync(path.join(staticDir, 'index.html'))) {
      throw new Error(`missing built web UI at ${staticDir}; run npm run build in web/ first`)
    }
    tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'openxref-directory-history-real-'))
    repo = path.join(tempRoot, 'repo')
    index = path.join(tempRoot, 'index')
    fs.mkdirSync(repo, { recursive: true })
    git(repo, ['init', '-q'])
    git(repo, ['config', 'user.name', 'Directory History Browser Tester'])
    git(repo, ['config', 'user.email', 'directory-history-real@example.test'])
    git(repo, ['config', 'core.autocrlf', 'false'])
    git(repo, ['config', 'commit.gpgsign', 'false'])
    const write = (rel: string, content: string) => {
      const file = path.join(repo, rel)
      fs.mkdirSync(path.dirname(file), { recursive: true })
      fs.writeFileSync(file, content, 'utf8')
    }
    const commit = (message: string) => {
      git(repo, ['add', '-A'])
      git(repo, ['commit', '-q', '-m', message])
      return git(repo, ['rev-parse', 'HEAD'])
    }
    write(`${TARGET}/deep/a.txt`, 'a0\n')
    write(`${SIBLING}/noise.txt`, 'n0\n')
    write('src/other file.c', 'int other = 0;\n')
    for (let i = 0; i < 60; i += 1) {
      write(`many/f${String(i).padStart(2, '0')}.c`, `int many_${i};\n`)
    }
    commit('root add target sibling other and many files')

    write(`${TARGET}/deep/a.txt`, 'a1\n')
    commit('edit target nested')
    runChecked(binary, ['index', repo, '-o', index])
    genA = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

    write(`${SIBLING}/noise.txt`, 'n1\n')
    commit('edit sibling prefix only')
    const mainBranch = git(repo, ['rev-parse', '--abbrev-ref', 'HEAD'])
    git(repo, ['checkout', '-q', '-b', 'feature_target'])
    write(`${TARGET}/feature.txt`, 'feature\n')
    commit('side branch adds target file')
    git(repo, ['checkout', '-q', mainBranch])
    write('src/other file.c', 'int other = 1;\n')
    commit('main edits other before merge')
    git(repo, ['merge', '--no-ff', '-q', 'feature_target', '-m', 'merge target change'])
    commitMerge = git(repo, ['rev-parse', 'HEAD'])
    runChecked(binary, ['index', repo, '-o', index])
    genB = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()

    git(repo, ['rm', '-r', '-q', '--', TARGET])
    commitDelete = commit('delete target directory')
    write(`${TARGET}/new.txt`, 'new\n')
    commitRecreate = commit('recreate target directory')
    write('src/other file.c', 'int other = 2;\n')
    commitC = commit('edit unrelated after recreate')
    runChecked(binary, ['index', repo, '-o', index])
    genC = fs.readFileSync(path.join(index, 'CURRENT'), 'utf8').trim()
    expect(new Set([genA, genB, genC]).size).toBe(3)

    // Dirty worktree after pinned C must never leak into A/B/C results.
    write(`${TARGET}/dirty.txt`, 'dirty\n')
    write('untracked.txt', 'untracked\n')
    expect(git(repo, ['rev-parse', 'HEAD'])).toBe(commitC)

    serverA = await startServer(binary, index, repo, genA, staticDir)
    serverB = await startServer(binary, index, repo, genB, staticDir)
  })

  test.afterAll(async () => {
    await stopServer(serverA)
    await stopServer(serverB)
    if (tempRoot) fs.rmSync(tempRoot, { recursive: true, force: true })
  })

  test('retained A/B DOM rows match same-pin #93 JSON item by item and later C/dirty never leak', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    expect(serverB).toBeDefined()
    const jsonA = await prefixHistoryJson(serverA!.url, genA, TARGET)
    const jsonB = await prefixHistoryJson(serverB!.url, genB, TARGET)
    expect(jsonA.entries.length).toBe(2)
    expect(jsonB.entries.length).toBe(3)
    expect(jsonB.entries[0].commit).toBe(commitMerge)
    expect(jsonA.entries.map((e) => e.commit)).not.toContain(commitMerge)
    for (const json of [jsonA, jsonB]) {
      expect(json.entries.map((e) => e.commit)).not.toContain(commitDelete)
      expect(json.entries.map((e) => e.commit)).not.toContain(commitRecreate)
      expect(json.entries.map((e) => e.commit)).not.toContain(commitC)
      expect(json.entries.every((e) => e.subject !== 'root add target sibling other and many files' || e.parents.length === 0)).toBe(true)
      expect(JSON.stringify(json)).not.toContain('dirty.txt')
      expect(JSON.stringify(json)).not.toContain('untracked.txt')
    }

    const requestsA = directoryHistoryRequestUrls(page)
    await page.goto(`${serverA!.url}/?dir=${encodeURIComponent(TARGET)}`)
    await expect(page.locator('.dir-row').first()).toBeVisible()
    await expect(page.locator('.directory-history-open')).toBeVisible()
    expect(requestsA).toHaveLength(0)
    await page.locator('#search').focus()
    await page.waitForTimeout(120)
    expect(requestsA).toHaveLength(0)

    const urlBefore = page.url()
    await page.locator('.directory-history-open').click()
    await expectPanelMatchesJson(page, jsonA)
    expect(requestsA).toHaveLength(1)
    expect([...requestsA[0].searchParams.keys()].sort()).toEqual([
      'path',
      'snapshot_id',
    ])
    expect(requestsA[0].searchParams.get('snapshot_id')).toBe(genA)
    expect(requestsA[0].searchParams.get('path')).toBe(TARGET)
    expect(requestsA[0].searchParams.get('limit')).toBeNull()
    expect(requestsA[0].searchParams.get('cursor')).toBeNull()
    expect(requestsA[0].toString()).toContain(
      `path=${encodeURIComponent(TARGET)}`,
    )
    expect(requestsA[0].toString()).not.toContain(`path=${encodeURIComponent(encodeURIComponent(TARGET))}`)
    const panelTextA = await page.locator('.directory-history-panel').textContent()
    expect(panelTextA).not.toContain(commitDelete)
    expect(panelTextA).not.toContain(commitRecreate)
    expect(panelTextA).not.toContain(commitC)
    await page.locator('.directory-history-close').click()
    await expect(page.locator('.directory-history-panel')).toHaveCount(0)
    await expect(page.locator('.directory-history-open')).toBeFocused()
    await expect(page.locator('.dir-row').first()).toBeVisible()
    expect(page.url()).toBe(urlBefore)

    const requestsB = directoryHistoryRequestUrls(page)
    await page.goto(`${serverB!.url}/?dir=${encodeURIComponent(TARGET)}`)
    await expect(page.locator('.dir-row').first()).toBeVisible()
    await expect(page.locator('.directory-history-open')).toBeVisible()
    await page.locator('.directory-history-open').click()
    await expectPanelMatchesJson(page, jsonB)
    expect(requestsB).toHaveLength(1)
    expect(requestsB[0].searchParams.get('snapshot_id')).toBe(genB)
    expect(requestsB[0].searchParams.get('path')).toBe(TARGET)
    expect(requestsB[0].searchParams.get('limit')).toBeNull()
    expect(requestsB[0].searchParams.get('max_commits_scanned')).toBeNull()
    expect(requestsB[0].searchParams.get('max_output_bytes')).toBeNull()
    expect(requestsB[0].toString()).toContain(
      `path=${encodeURIComponent(TARGET)}`,
    )
    const panelTextB = await page.locator('.directory-history-panel').textContent()
    expect(panelTextB).not.toContain(commitDelete)
    expect(panelTextB).not.toContain(commitRecreate)
    expect(panelTextB).not.toContain(commitC)
    await expect(page.locator('.directory-history-panel')).not.toContainText(
      'dirty.txt',
    )
    await page.locator('.directory-history-close').click()

    // Directory-tree slash aliases derive the same canonical directory
    // identity while preserving the raw user URL; "/" remains root with no
    // entry and zero requests.
    const requestsBeforeAliases = requestsB.length
    for (const rawDir of [`/${TARGET}`, `${TARGET}/`, `//${TARGET}//`]) {
      await page.goto(`${serverB!.url}/?dir=${encodeURIComponent(rawDir)}`)
      await expect(page.locator('.dir-row').first()).toBeVisible()
      await expect(page.locator('.directory-history-open')).toBeVisible()
      const beforeAlias = page.url()
      expect(new URL(beforeAlias).searchParams.get('dir')).toBe(rawDir)
      const countBefore = requestsB.length
      await page.locator('.directory-history-open').click()
      await expectPanelMatchesJson(page, jsonB)
      expect(requestsB).toHaveLength(countBefore + 1)
      const sentAlias = requestsB.at(-1)!
      expect(sentAlias.searchParams.get('snapshot_id')).toBe(genB)
      expect(sentAlias.searchParams.get('path')).toBe(TARGET)
      expect(sentAlias.searchParams.get('path')).not.toContain('//')
      expect(sentAlias.searchParams.get('path')).not.toMatch(/^\//)
      expect(page.url()).toBe(beforeAlias)
      await page.locator('.directory-history-close').click()
      expect(page.url()).toBe(beforeAlias)
    }
    const requestsBeforeSlashRoot = requestsB.length
    await page.goto(`${serverB!.url}/?dir=%2F`)
    await expect(page.locator('.dir-row').first()).toBeVisible()
    await expect(page.locator('.directory-history-open')).toHaveCount(0)
    await page.waitForTimeout(120)
    expect(requestsB).toHaveLength(requestsBeforeSlashRoot)
    expect(requestsBeforeAliases).toBeLessThan(requestsB.length)
  })

  test('simulated shallow, scan/output partials, empty partial, errors and zero-request capability/root controls', async ({
    page,
  }) => {
    expect(serverA).toBeDefined()
    const baseJson = await prefixHistoryJson(serverA!.url, genA, TARGET)
    const entry = baseJson.entries[0]
    let mode:
      | 'combined'
      | 'scan'
      | 'output'
      | 'shallow'
      | 'not_found'
      | 'missing'
      | 'mismatch'
      | 'wrong_pin' = 'combined'
    const payload = () => {
      const base = {
        snapshot_id: genA,
        recorded_commit: baseJson.recorded_commit,
        path: TARGET,
        max_commits_scanned: 256,
        max_output_bytes: 262144,
        entries: [entry],
        commits_scanned: 2,
        output_bytes: 120,
        has_next: false,
        range_exhausted: true,
        complete: true,
        truncated: false,
        shallow: false,
        renames_followed: false,
        rename_boundary_note: baseJson.rename_boundary_note,
        incomplete_reasons: [],
      }
      if (mode === 'combined') {
        return {
          ...base,
          entries: [],
          commits_scanned: 1,
          output_bytes: 0,
          complete: false,
          truncated: true,
          shallow: true,
          has_next: true,
          range_exhausted: false,
          incomplete_reasons: [
            'commit_scan_limit_reached',
            'output_byte_limit_reached',
            'shallow_repository',
          ],
        }
      }
      if (mode === 'scan') {
        return {
          ...base,
          complete: false,
          truncated: true,
          has_next: false,
          range_exhausted: false,
          incomplete_reasons: ['commit_scan_limit_reached'],
        }
      }
      if (mode === 'output') {
        return {
          ...base,
          entries: [],
          output_bytes: 0,
          complete: false,
          truncated: true,
          has_next: true,
          range_exhausted: false,
          incomplete_reasons: ['output_byte_limit_reached'],
        }
      }
      if (mode === 'shallow') {
        return {
          ...base,
          entries: [],
          complete: false,
          truncated: false,
          shallow: true,
          has_next: false,
          range_exhausted: true,
          incomplete_reasons: ['shallow_repository'],
        }
      }
      return base
    }
    const requests = directoryHistoryRequestUrls(page)
    await page.route('**/api/v1/directory/history**', async (route) => {
      if (mode === 'not_found') {
        await route.fulfill({
          status: 404,
          json: {
            error: `directory ${TARGET} does not exist in the recorded commit tree`,
            code: 'not_found',
          },
        })
        return
      }
      if (mode === 'missing') {
        await route.fulfill({
          status: 409,
          json: {
            error: 'git object deadbeef is missing or unreadable: missing tree',
            code: 'history_object_missing',
          },
        })
        return
      }
      if (mode === 'wrong_pin') {
        await route.fulfill({
          status: 409,
          json: {
            error: `snapshot old-pin is not the loaded snapshot ${genA}`,
            code: 'snapshot_mismatch',
          },
        })
        return
      }
      if (mode === 'mismatch') {
        await route.fulfill({
          json: { ...payload(), path: 'src/wrong-directory' },
        })
        return
      }
      await route.fulfill({ json: payload() })
    })
    await page.goto(`${serverA!.url}/?dir=${encodeURIComponent(TARGET)}`)
    await expect(page.locator('.dir-row').first()).toBeVisible()
    await expect(page.locator('.directory-history-open')).toBeVisible()
    expect(requests).toHaveLength(0)

    // Combined shallow+scan+output with empty entries is a partial, never
    // "no history"; all three reasons remain individually visible.
    await page.locator('.directory-history-open').click()
    await expect(page.locator('.directory-history-partial-scan')).toContainText(
      'commit_scan_limit_reached',
    )
    await expect(page.locator('.directory-history-partial-output')).toContainText(
      'output_byte_limit_reached',
    )
    await expect(page.locator('.directory-history-partial-shallow')).toContainText(
      'shallow_repository',
    )
    await expect(page.locator('.directory-history-empty')).toHaveCount(0)
    await expect(page.locator('.directory-history-empty-partial')).toContainText(
      'not a complete empty history',
    )
    await expect(page.locator('.directory-history-complete')).toHaveCount(0)
    await expect(page.locator('.directory-history-has-next')).toContainText(
      'has_next=true',
    )
    await expect(
      page.locator('.directory-history-panel button', { hasText: /load more/i }),
    ).toHaveCount(0)
    await expect(page.locator('.dir-row').first()).toBeVisible()

    await page.locator('.directory-history-close').click()
    mode = 'scan'
    await page.locator('.directory-history-open').click()
    await expectPanelMatchesJson(page, payload() as DirectoryHistoryPayload)
    await expect(page.locator('.directory-history-partial-scan')).toBeVisible()
    await expect(page.locator('.directory-history-partial-output')).toHaveCount(0)
    await expect(page.locator('.directory-history-partial-shallow')).toHaveCount(0)

    await page.locator('.directory-history-close').click()
    mode = 'output'
    await page.locator('.directory-history-open').click()
    await expectPanelMatchesJson(page, payload() as DirectoryHistoryPayload)
    await expect(page.locator('.directory-history-partial-output')).toBeVisible()
    await expect(page.locator('.directory-history-partial-scan')).toHaveCount(0)
    await expect(page.locator('.directory-history-empty')).toHaveCount(0)
    await expect(page.locator('.directory-history-empty-partial')).toBeVisible()

    await page.locator('.directory-history-close').click()
    mode = 'shallow'
    await page.locator('.directory-history-open').click()
    await expectPanelMatchesJson(page, payload() as DirectoryHistoryPayload)
    await expect(page.locator('.directory-history-partial-shallow')).toBeVisible()
    await expect(page.locator('.directory-history-partial-scan')).toHaveCount(0)
    await expect(page.locator('.directory-history-partial-output')).toHaveCount(0)
    await expect(page.locator('.directory-history-empty')).toHaveCount(0)
    await expect(page.locator('.directory-history-empty-partial')).toBeVisible()

    const rowsBeforeErrors = await page.locator('.dir-row').count()
    await page.locator('.directory-history-close').click()
    mode = 'not_found'
    await page.locator('.directory-history-open').click()
    let error = page.locator('.directory-history-error')
    await expect(error).toHaveAttribute('data-error-code', 'not_found')
    await expect(error).toHaveAttribute('data-http-status', '404')
    await expect(error).toContainText('Directory unavailable (not_found)')
    await expect(error).toContainText('does not exist')
    await expect(page.locator('.dir-row')).toHaveCount(rowsBeforeErrors)

    await page.locator('.directory-history-close').click()
    mode = 'missing'
    await page.locator('.directory-history-open').click()
    error = page.locator('.directory-history-error')
    await expect(error).toHaveAttribute('data-error-code', 'history_object_missing')
    await expect(error).toContainText('History object missing')
    await expect(error).toContainText('missing tree')
    await expect(page.locator('.dir-row')).toHaveCount(rowsBeforeErrors)

    await page.locator('.directory-history-close').click()
    mode = 'mismatch'
    await page.locator('.directory-history-open').click()
    error = page.locator('.directory-history-error')
    await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
    await expect(error).toContainText('Snapshot mismatch (snapshot_mismatch)')
    await expect(error).toContainText('No fallback to the current snapshot')
    await expect(error).toContainText(genA)
    await expect(page.locator('.directory-history-entry')).toHaveCount(0)
    await expect(page.locator('.dir-row')).toHaveCount(rowsBeforeErrors)

    await page.locator('.directory-history-close').click()
    mode = 'wrong_pin'
    await page.locator('.directory-history-open').click()
    error = page.locator('.directory-history-error')
    await expect(error).toHaveAttribute('data-error-code', 'snapshot_mismatch')
    await expect(error).toContainText('old-pin is not the loaded snapshot')
    await expect(error).toContainText('No fallback to the current snapshot')
    await expect(page.locator('.dir-row')).toHaveCount(rowsBeforeErrors)
    await page.locator('.directory-history-close').click()
    await expect(page.locator('.directory-history-open')).toBeFocused()

    // Root directory has no entry and browsing/paginating/focusing never
    // issues a directory-history request.
    const requestsBeforeRoot = requests.length
    await page.goto(`${serverA!.url}/?dir=`)
    await expect(page.locator('.dir-row').first()).toBeVisible()
    await expect(page.locator('.directory-history-open')).toHaveCount(0)
    await page.locator('.dir-row', { hasText: 'src' }).click()
    await expect(page.locator('.dir-row').first()).toBeVisible()
    await expect(page.locator('.directory-history-open')).toBeVisible()
    await page.locator('#search').focus()
    await page.waitForTimeout(120)
    expect(requests.length).toBe(requestsBeforeRoot)

    // Capability missing hides the entry and sends zero directory-history
    // requests for deep links and browsing.
    await page.route('**/api/v1/capabilities**', async (route) => {
      const response = await route.fetch()
      const body = (await response.json()) as { features?: Record<string, unknown> }
      if (body.features) delete body.features.directory_history
      await route.fulfill({ response, json: body })
    })
    const capRequests = directoryHistoryRequestUrls(page)
    await page.goto(`${serverA!.url}/?dir=${encodeURIComponent(TARGET)}`)
    await expect(page.locator('.dir-row').first()).toBeVisible()
    await expect(page.locator('.directory-history-open')).toHaveCount(0)
    await page.locator('#search').focus()
    await page.waitForTimeout(120)
    expect(capRequests).toHaveLength(0)
  })

  test('delayed responses do not overwrite close, directory switch, file open or Back/Forward or steal focus', async ({
    page,
  }) => {
    expect(serverB).toBeDefined()
    let armHold = false
    let releaseHold: () => void = () => {}
    let markStarted: () => void = () => {}
    let gate: Promise<void> = Promise.resolve()
    let started: Promise<void> = Promise.resolve()
    const armResponseHold = () => {
      armHold = true
      gate = new Promise<void>((resolve) => {
        releaseHold = resolve
      })
      started = new Promise<void>((resolve) => {
        markStarted = resolve
      })
      return started
    }
    await page.route('**/api/v1/directory/history**', async (route) => {
      const url = new URL(route.request().url())
      const snapshot = url.searchParams.get('snapshot_id') ?? genB
      const directory = url.searchParams.get('path') ?? ''
      if (armHold) {
        armHold = false
        const held = gate
        markStarted()
        await held
      }
      await route.fulfill({
        json: {
          snapshot_id: snapshot,
          recorded_commit: commitMerge,
          path: directory,
          max_commits_scanned: 256,
          max_output_bytes: 262144,
          entries: [
            {
              commit: 'late-commit',
              parents: [],
              author_name: 'Late Author',
              author_email: 'late@example.test',
              author_time: 1700000001,
              committer_time: 1700000002,
              subject: `Late history for ${directory}`,
            },
          ],
          commits_scanned: 1,
          output_bytes: 128,
          has_next: false,
          range_exhausted: true,
          complete: true,
          truncated: false,
          shallow: false,
          renames_followed: false,
          rename_boundary_note:
            'directory history is for this literal repo-relative directory path only; directory renames are not followed',
          incomplete_reasons: [],
        },
      })
    })

    // 1) Close while pending: late response is ignored, focus returns to entry.
    await page.goto(`${serverB!.url}/?dir=${encodeURIComponent(TARGET)}`)
    await expect(page.locator('.dir-row').first()).toBeVisible()
    const closeStarted = armResponseHold()
    await page.locator('.directory-history-open').click()
    await closeStarted
    await expect(page.locator('.directory-history-loading')).toBeVisible()
    await page.locator('.directory-history-close').click()
    await expect(page.locator('.directory-history-panel')).toHaveCount(0)
    await expect(page.locator('.directory-history-open')).toBeFocused()
    releaseHold()
    await page.waitForTimeout(150)
    await expect(page.locator('.directory-history-panel')).toHaveCount(0)
    await expect(page.locator('.directory-history-entry')).toHaveCount(0)
    await expect(page.locator('.directory-history-open')).toBeFocused()
    expect(new URL(page.url()).searchParams.get('dir')).toBe(TARGET)
    await expect(page.locator('.dir-row').first()).toBeVisible()

    // 2) Switch directory while pending: old response cannot replace new view,
    // URL, or focus.
    const requests = directoryHistoryRequestUrls(page)
    await page.goto(`${serverB!.url}/?dir=src`)
    await expect(page.locator('.directory-history-open')).toBeVisible()
    const switchStarted = armResponseHold()
    await page.locator('.directory-history-open').click()
    await switchStarted
    await page
      .locator('.dir-row', { hasText: '中文 空格%目录' })
      .filter({ hasNotText: '_extra' })
      .click()
    await expect(page.locator('.dir-row').first()).toBeVisible()
    expect(new URL(page.url()).searchParams.get('dir')).toBe(TARGET)
    await page.locator('#search').focus()
    releaseHold()
    await page.waitForTimeout(150)
    expect(new URL(page.url()).searchParams.get('dir')).toBe(TARGET)
    await expect(page.locator('.directory-history-panel')).toHaveCount(0)
    await expect(page.locator('.directory-history-entry')).toHaveCount(0)
    await expect(page.locator('.dir-row').first()).toBeVisible()
    await expect(page.locator('#search')).toBeFocused()

    // 3) Open a file while pending: file view/URL remain, old panel dropped,
    // focus not stolen.
    await page.goto(`${serverB!.url}/?dir=many`)
    await expect(page.locator('.dir-row').first()).toBeVisible()
    const fileStarted = armResponseHold()
    await page.locator('.directory-history-open').click()
    await fileStarted
    await page.locator('.dir-row', { hasText: 'f00.c' }).click()
    await expect(page.locator('#filebar')).toContainText('f00.c')
    await expect(page.locator('#editor')).toBeVisible()
    await page.locator('#search').focus()
    releaseHold()
    await page.waitForTimeout(150)
    await expect(page.locator('#filebar')).toContainText('f00.c')
    await expect(page.locator('#editor')).toBeVisible()
    await expect(page.locator('#results')).toBeHidden()
    await expect(page.locator('.directory-history-panel')).toHaveCount(0)
    await expect(page.locator('#search')).toBeFocused()
    expect(new URL(page.url()).searchParams.get('path')).toBe('many/f00.c')

    // 4) Back/Forward to the directory while pending: old response cannot
    // overwrite the restored view, URL, or focus.
    await page.goto(`${serverB!.url}/?dir=`)
    await expect(page.locator('.dir-row').first()).toBeVisible()
    await page.locator('.dir-row', { hasText: 'src' }).click()
    await expect(page.locator('.directory-history-open')).toBeVisible()
    const backStarted = armResponseHold()
    await page.locator('.directory-history-open').click()
    await backStarted
    await page.goBack()
    await expect(page.locator('.dir-row').first()).toBeVisible()
    await expect(page.locator('.directory-history-open')).toHaveCount(0)
    await page.goForward()
    await expect(page.locator('.directory-history-open')).toBeVisible()
    await page.locator('#search').focus()
    releaseHold()
    await page.waitForTimeout(150)
    expect(new URL(page.url()).searchParams.get('dir')).toBe('src')
    await expect(page.locator('.directory-history-panel')).toHaveCount(0)
    await expect(page.locator('.directory-history-entry')).toHaveCount(0)
    await expect(page.locator('#search')).toBeFocused()
    expect(requests.length).toBeGreaterThanOrEqual(3)
  })

  test('existing file history and directory pagination remain working smoke controls', async ({
    page,
  }) => {
    expect(serverB).toBeDefined()
    const requests = directoryHistoryRequestUrls(page)
    await page.goto(`${serverB!.url}/?dir=many`)
    await expect(page.locator('.dir-row')).toHaveCount(50)
    await expect(page.locator('.dir-more')).toBeVisible()
    await expect(page.locator('.directory-history-open')).toBeVisible()
    await page.locator('.dir-more').click()
    await expect(page.locator('.dir-row')).toHaveCount(60)
    await expect(page.locator('.dir-more')).toHaveCount(0)
    await expect(page.locator('.directory-history-open')).toBeVisible()
    expect(requests).toHaveLength(0)
    expect(new URL(page.url()).searchParams.get('dir')).toBe('many')

    await page.locator('.dir-row', { hasText: 'f00.c' }).click()
    await expect(page.locator('#filebar')).toContainText('f00.c')
    await expect(page.locator('.file-history-open')).toBeVisible()
    await page.locator('.file-history-open').click()
    await expect(page.locator('.file-history-panel')).toBeVisible()
    await expect(page.locator('.file-history-panel')).toContainText('File history')
    await expect(page.locator('.file-history-panel')).not.toContainText(
      'File history failed',
    )
    await expect(page.locator('.file-history-panel')).not.toContainText(
      'unavailable',
    )
    expect(requests).toHaveLength(0)
    // Close file history and ensure the directory is still navigable.
    await page.locator('.file-history-close').click()
    await page.locator('#filebar .file-link', { hasText: 'many' }).click()
    // Returning to the directory starts at the bounded first page again; the
    // explicit Load more control remains available.
    await expect(page.locator('.dir-row')).toHaveCount(50)
    await expect(page.locator('.dir-more')).toBeVisible()
    await expect(page.locator('.directory-history-open')).toBeVisible()
    await expect(page.locator('#results')).toBeVisible()
  })
})
